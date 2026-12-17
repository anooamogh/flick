//! The ring on Wayland. Wayland won't tell a client where the pointer is, so when the menu opens
//! we put a transparent full-screen layer-shell surface on every output. The compositor then
//! sends a pointer-enter at the cursor position on whichever one the cursor is over, and the ring
//! is drawn there. The surfaces are destroyed once the ring has faded out (they stop taking
//! pointer input as soon as the fade starts), so nothing covers the screen the rest of the time.

use ab_glyph::FontVec;
use smithay_client_toolkit::compositor::{CompositorState, Region};
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::reexports::client::QueueHandle;
use smithay_client_toolkit::reexports::client::protocol::{wl_shm, wl_surface::WlSurface};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerSurface,
};
use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

use super::app::App;
use super::render;
use crate::anim::Anim;
use crate::direction::Direction;

/// Most buffers per surface; if the compositor holds them all, the frame is skipped.
const MAX_BUFFERS: usize = 3;

pub struct Overlay {
    surfaces: Vec<RingSurface>,
    anim: Option<Anim>,
    /// Which surface the ring is on and its center there, in logical pixels.
    placed: Option<(usize, f32, f32)>,
    last_frame: Instant,
    shown_at: Instant,
    font: Option<FontVec>,
    /// The ring is drawn here, then copied into the shm buffer. Rebuilt when the scale changes.
    pixmap: Option<(i32, Pixmap)>,
    stats: Stats,
}

struct RingSurface {
    layer: LayerSurface,
    output: String,
    scale: i32,
    /// Logical size from the compositor's configure.
    size: (u32, u32),
    pool: Option<SlotPool>,
    buffers: Vec<Buffer>,
}

#[derive(Default)]
struct Stats {
    frames: u32,
    skipped: u32,
    render: Duration,
    worst: Duration,
}

impl Overlay {
    pub fn new(font: Option<FontVec>) -> Self {
        Overlay {
            surfaces: Vec::new(),
            anim: None,
            placed: None,
            last_frame: Instant::now(),
            shown_at: Instant::now(),
            font,
            pixmap: None,
            stats: Stats::default(),
        }
    }

    /// Opens the ring: one transparent surface per output, waiting for configure and pointer-enter.
    pub fn show(
        &mut self,
        compositor: &CompositorState,
        layer_shell: &LayerShell,
        outputs: &OutputState,
        qh: &QueueHandle<App>,
        highlight: Option<Direction>,
    ) {
        self.destroy();
        for output in outputs.outputs() {
            let info = outputs.info(&output);
            let scale = info.as_ref().map_or(1, |i| i.scale_factor).max(1);
            let name = info
                .and_then(|i| i.name)
                .unwrap_or_else(|| "unnamed output".into());
            let surface = compositor.create_surface(qh);
            let layer = layer_shell.create_layer_surface(
                qh,
                surface,
                Layer::Overlay,
                Some("flick"),
                Some(&output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_exclusive_zone(-1); // cover panels too, so coordinates are output-relative
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.set_size(0, 0);
            layer.wl_surface().set_buffer_scale(scale);
            layer.commit();
            self.surfaces.push(RingSurface {
                layer,
                output: name,
                scale,
                size: (0, 0),
                pool: None,
                buffers: Vec::new(),
            });
        }
        if self.surfaces.is_empty() {
            log!("overlay: no outputs known, can't show the ring");
            return;
        }
        self.anim = Some(Anim::opening(highlight));
        self.shown_at = Instant::now();
        self.stats = Stats::default();
    }

    /// First configure of a surface: give it a fully transparent buffer so it gets mapped.
    pub fn configure(&mut self, layer: &LayerSurface, size: (u32, u32), shm: &Shm) {
        let since = self.since_shown();
        let Some(s) = self.surfaces.iter_mut().find(|s| &s.layer == layer) else {
            return;
        };
        if s.pool.is_some() {
            if s.size != size {
                log!(
                    "overlay: {} reconfigured to {}x{} (ignored)",
                    s.output,
                    size.0,
                    size.1
                );
            }
            return;
        }
        log!(
            "overlay: surface on {} configured {}x{} scale {} (+{since}ms)",
            s.output,
            size.0,
            size.1,
            s.scale
        );
        if size.0 == 0 || size.1 == 0 {
            log!("overlay: compositor gave a zero size; this surface stays unmapped");
            return;
        }
        s.size = size;
        let (w, h) = (size.0 as i32 * s.scale, size.1 as i32 * s.scale);
        let mut pool = match SlotPool::new((w * h * 4) as usize, shm) {
            Ok(pool) => pool,
            Err(e) => {
                log!("overlay: couldn't create shm pool: {e}");
                return;
            }
        };
        // A fresh pool is zero-filled: fully transparent.
        match pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) {
            Ok((buffer, _)) => {
                let surface = s.layer.wl_surface();
                if let Err(e) = buffer.attach_to(surface) {
                    log!("overlay: attach failed: {e:?}");
                }
                surface.damage_buffer(0, 0, w, h);
                s.layer.commit();
                s.buffers.push(buffer);
            }
            Err(e) => log!("overlay: couldn't create buffer: {e}"),
        }
        s.pool = Some(pool);
    }

    /// The compositor says the pointer is on `surface` at `pos`. `offset` is how far the mouse has
    /// moved since the press (raw units, close to logical pixels), so the ring is centered where
    /// the press happened. Returns true if this placed the ring.
    pub fn pointer_enter(
        &mut self,
        surface: &WlSurface,
        pos: (f64, f64),
        offset: (i32, i32),
    ) -> bool {
        if self.anim.is_none() || self.placed.is_some() {
            return false;
        }
        let Some(index) = self
            .surfaces
            .iter()
            .position(|s| s.layer.wl_surface() == surface)
        else {
            return false;
        };
        let s = &self.surfaces[index];
        let x = (pos.0 as f32 - offset.0 as f32).clamp(0.0, s.size.0 as f32);
        let y = (pos.1 as f32 - offset.1 as f32).clamp(0.0, s.size.1 as f32);
        log!(
            "overlay: pointer entered on {} at ({:.0}, {:.0}), mouse moved ({}, {}) since press, ring at ({x:.0}, {y:.0}) (+{}ms)",
            s.output,
            pos.0,
            pos.1,
            offset.0,
            offset.1,
            self.since_shown()
        );
        self.placed = Some((index, x, y));
        self.last_frame = Instant::now();
        true
    }

    pub fn set_highlight(&mut self, highlight: Option<Direction>) {
        if let Some(anim) = &mut self.anim {
            anim.set_highlight(highlight);
        }
    }

    /// Starts the fade-out and stops taking pointer input right away.
    pub fn hide(&mut self, compositor: &CompositorState) {
        let Some(anim) = &mut self.anim else {
            return;
        };
        if self.placed.is_none() {
            log!(
                "overlay: closed before the pointer entered (+{}ms)",
                self.since_shown()
            );
            self.destroy();
            return;
        }
        anim.close();
        match Region::new(compositor) {
            Ok(empty) => {
                for s in &self.surfaces {
                    s.layer
                        .wl_surface()
                        .set_input_region(Some(empty.wl_region()));
                    s.layer.commit();
                }
            }
            Err(e) => {
                log!("overlay: couldn't make an empty input region ({e}), closing at once");
                self.destroy();
            }
        }
    }

    /// The compositor closed one of our surfaces (output unplugged, etc).
    pub fn closed(&mut self, layer: &LayerSurface) {
        if self.surfaces.iter().any(|s| &s.layer == layer) {
            log!("overlay: compositor closed a surface; closing the ring");
            self.destroy();
        }
    }

    /// Surfaces are up but no pointer-enter has arrived yet.
    pub fn waiting_for_pointer(&self) -> bool {
        self.anim.is_some() && self.placed.is_none()
    }

    /// True while there's a placed ring to animate.
    pub fn is_animating(&self) -> bool {
        self.anim.is_some() && self.placed.is_some()
    }

    /// Advances one frame. Returns true while there's more animation to run.
    pub fn tick(&mut self) -> bool {
        let (Some(anim), Some(_)) = (&mut self.anim, self.placed) else {
            return false;
        };
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;
        anim.step(dt);
        if anim.closed() {
            self.destroy();
            return false;
        }
        let settled = anim.settled();
        self.render();
        !settled
    }

    fn render(&mut self) {
        let (Some(anim), Some((index, cx, cy))) = (&self.anim, self.placed) else {
            return;
        };
        let started = Instant::now();
        let s = &mut self.surfaces[index];
        let Some(pool) = s.pool.as_mut() else {
            return;
        };
        let k = s.scale;
        if self.pixmap.as_ref().is_none_or(|(scale, _)| *scale != k) {
            let side = render::ring_size(k as f32);
            self.pixmap = Pixmap::new(side, side).map(|p| (k, p));
        }
        let Some((_, pixmap)) = self.pixmap.as_mut() else {
            return;
        };
        render::draw(pixmap, k as f32, anim, self.font.as_ref());

        let (w, h) = (s.size.0 as i32 * k, s.size.1 as i32 * k);
        let mut free = None;
        for (i, buffer) in s.buffers.iter().enumerate() {
            if buffer.canvas(pool).is_some() {
                free = Some(i);
                break;
            }
        }
        if free.is_none() && s.buffers.len() < MAX_BUFFERS {
            // New slots come from fresh (zeroed) pool space, since buffers are never freed mid-show.
            match pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) {
                Ok((buffer, _)) => {
                    s.buffers.push(buffer);
                    free = Some(s.buffers.len() - 1);
                }
                Err(e) => log!("overlay: couldn't create buffer: {e}"),
            }
        }
        let Some(i) = free else {
            self.stats.skipped += 1;
            return;
        };
        let buffer = &s.buffers[i];
        let Some(canvas) = buffer.canvas(pool) else {
            return;
        };
        let side = pixmap.width() as i32;
        let x0 = (cx * k as f32).round() as i32 - side / 2;
        let y0 = (cy * k as f32).round() as i32 - side / 2;
        let (rx, ry, rw, rh) = render::blit(canvas, w, h, pixmap, x0, y0, anim.open);

        let surface = s.layer.wl_surface();
        if let Err(e) = buffer.attach_to(surface) {
            log!("overlay: attach failed: {e:?}");
            return;
        }
        surface.damage_buffer(rx, ry, rw, rh);
        s.layer.commit();

        let took = started.elapsed();
        self.stats.frames += 1;
        self.stats.render += took;
        self.stats.worst = self.stats.worst.max(took);
    }

    fn destroy(&mut self) {
        if self.anim.is_some() && self.stats.frames > 0 {
            let st = &self.stats;
            log!(
                "overlay: ring closed after {}ms: {} frames, render avg {:.2}ms worst {:.2}ms, {} skipped (compositor held all buffers)",
                self.since_shown(),
                st.frames,
                st.render.as_secs_f64() * 1000.0 / st.frames as f64,
                st.worst.as_secs_f64() * 1000.0,
                st.skipped
            );
        }
        self.surfaces.clear();
        self.anim = None;
        self.placed = None;
    }

    fn since_shown(&self) -> u128 {
        self.shown_at.elapsed().as_millis()
    }
}
