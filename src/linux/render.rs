//! Draws the ring into a pixmap in software (tiny-skia for shapes, ab_glyph for the labels).
//! Same design and numbers as the Windows overlay in `win/overlay.rs`.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, VariableFont, point};
use std::f32::consts::FRAC_PI_4;
use std::path::PathBuf;
use std::process::Command;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, Point, SpreadMode,
    Stroke, Transform,
};

use crate::anim::{Anim, shortest_turn};
use crate::config::{DEAD_ZONE_PX, action};
use crate::direction::Direction;

// Sizes in logical pixels (multiplied by the output's scale).
const OUTER_RADIUS: f32 = 95.0;
const LABEL_RADIUS: f32 = 64.0;
const HIGHLIGHT_RADIUS: f32 = 27.0;
const FONT_SIZE: f32 = 11.0;
const SHADOW: f32 = 8.0;
const OPEN_FROM_SCALE: f32 = 0.92;

const DISC_TOP: [f32; 4] = [0.23, 0.23, 0.24, 0.95];
const DISC_BOTTOM: [f32; 4] = [0.13, 0.13, 0.14, 0.95];
const RIM_DARK: [f32; 4] = [0.0, 0.0, 0.0, 0.55];
const RIM_LIGHT: [f32; 4] = [1.0, 1.0, 1.0, 0.12];
const DIVIDER: [f32; 4] = [1.0, 1.0, 1.0, 0.07];
const CENTER_FILL: [f32; 4] = [0.0, 0.0, 0.0, 0.18];
const CENTER_EDGE: [f32; 4] = [1.0, 1.0, 1.0, 0.14];
const BUBBLE: [f32; 4] = [0.38, 0.38, 0.40, 1.0];
const BUBBLE_EDGE: [f32; 4] = [1.0, 1.0, 1.0, 0.22];
const LABEL: [f32; 4] = [0.74, 0.74, 0.76, 1.0];
const LABEL_ACTIVE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const SHADOW_LAYER: [f32; 4] = [0.0, 0.0, 0.0, 0.05];

/// Side of the square pixmap the ring is drawn into, in buffer pixels.
pub fn ring_size(scale: f32) -> u32 {
    ((OUTER_RADIUS + SHADOW + 4.0) * 2.0 * scale).ceil() as u32
}

/// Draws the whole ring, centered in `p`, at `k` buffer pixels per logical pixel.
pub fn draw(p: &mut Pixmap, k: f32, anim: &Anim, font: Option<&FontVec>) {
    p.fill(Color::TRANSPARENT);
    let c = p.width() as f32 / 2.0;
    let grow = OPEN_FROM_SCALE + (1.0 - OPEN_FROM_SCALE) * anim.open;
    let t = Transform::from_row(grow, 0.0, 0.0, grow, c - grow * c, c - grow * c);
    let at = |angle: f32, radius: f32| (c + radius * angle.cos(), c - radius * angle.sin());

    // Soft shadow: stacked faint circles, offset slightly down.
    for i in 1..=4 {
        let r = (OUTER_RADIUS + i as f32 * SHADOW / 4.0) * k;
        fill_circle(p, c, c + 2.0 * k, r, &solid(SHADOW_LAYER, 1.0), t);
    }

    let outer = OUTER_RADIUS * k;
    let disc = Paint {
        anti_alias: true,
        shader: LinearGradient::new(
            Point::from_xy(c, c - outer),
            Point::from_xy(c, c + outer),
            vec![
                GradientStop::new(0.0, color(DISC_TOP, 1.0)),
                GradientStop::new(1.0, color(DISC_BOTTOM, 1.0)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .expect("valid gradient"),
        ..Paint::default()
    };
    fill_circle(p, c, c, outer, &disc, t);

    // Faint dividers between the eight slices.
    let dead_zone = DEAD_ZONE_PX as f32 * k;
    for i in 0..8 {
        let a = (i as f32 + 0.5) * FRAC_PI_4;
        line(
            p,
            at(a, dead_zone + 8.0 * k),
            at(a, outer - 10.0 * k),
            DIVIDER,
            k,
            t,
        );
    }

    // Releasing inside this ring cancels.
    fill_circle(p, c, c, dead_zone, &solid(CENTER_FILL, 1.0), t);
    stroke_circle(p, c, c, dead_zone, CENTER_EDGE, 1.0, k, t);

    // The bubble glides between slices and fades at the center.
    if anim.glow > 0.0 {
        let (bx, by) = at(anim.angle, LABEL_RADIUS * k);
        let r = HIGHLIGHT_RADIUS * k;
        fill_circle(p, bx, by, r, &solid(BUBBLE, anim.glow), t);
        stroke_circle(p, bx, by, r, BUBBLE_EDGE, anim.glow, k, t);
    }

    if let Some(font) = font {
        for dir in Direction::ALL {
            // Labels brighten as the bubble passes over them.
            let near = 1.0 - (shortest_turn(anim.angle, dir.angle()).abs() / FRAC_PI_4);
            let weight = anim.glow * near.max(0.0);
            let (x, y) = at(dir.angle(), LABEL_RADIUS * k);
            // Text isn't drawn through `t`, so apply the open-grow by hand.
            let (x, y) = (c + (x - c) * grow, c + (y - c) * grow);
            let rgba = mix(LABEL, LABEL_ACTIVE, weight);
            text(p, font, action(dir).label, x, y, FONT_SIZE * k * grow, rgba);
        }
    }

    // Bevelled rim: dark outer line, light hairline just inside.
    stroke_circle(p, c, c, outer, RIM_DARK, 1.0, 1.5 * k, t);
    stroke_circle(p, c, c, outer - 1.5 * k, RIM_LIGHT, 1.0, k, t);
}

/// Copies `src` (premultiplied RGBA) into an ARGB8888 shm buffer (premultiplied BGRA bytes) at
/// (x0, y0), scaling every pixel by `alpha`. Every pixel of the rectangle is written, so stale
/// frames in a reused buffer are fully covered. Returns the rectangle written, clipped to the
/// buffer, as (x, y, width, height).
pub fn blit(
    dst: &mut [u8],
    dst_w: i32,
    dst_h: i32,
    src: &Pixmap,
    x0: i32,
    y0: i32,
    alpha: f32,
) -> (i32, i32, i32, i32) {
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let (left, top) = (x0.max(0), y0.max(0));
    let (right, bottom) = ((x0 + sw).min(dst_w), (y0 + sh).min(dst_h));
    if right <= left || bottom <= top {
        return (0, 0, 0, 0);
    }
    let a = (alpha.clamp(0.0, 1.0) * 256.0) as u32;
    let data = src.data();
    for y in top..bottom {
        let s_row = ((y - y0) * sw) as usize * 4;
        let d_row = (y * dst_w) as usize * 4;
        for x in left..right {
            let s = s_row + (x - x0) as usize * 4;
            let d = d_row + x as usize * 4;
            let px = |i: usize| ((data[s + i] as u32 * a) >> 8) as u8;
            dst[d] = px(2);
            dst[d + 1] = px(1);
            dst[d + 2] = px(0);
            dst[d + 3] = px(3);
        }
    }
    (left, top, right - left, bottom - top)
}

/// Finds and loads a UI font through fontconfig, falling back to common paths.
/// Returns the font and where it came from, or a description of what failed.
pub fn load_font() -> Result<(FontVec, String), String> {
    let mut tried = Vec::new();
    let mut candidates: Vec<(PathBuf, u32)> = Vec::new();
    for pattern in ["sans-serif:semibold", "sans-serif"] {
        match Command::new("fc-match")
            .args(["-f", "%{file}\n%{index}", pattern])
            .output()
        {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                let mut lines = text.lines();
                if let Some(file) = lines.next().filter(|f| !f.is_empty()) {
                    let index = lines
                        .next()
                        .and_then(|i| i.trim().parse().ok())
                        .unwrap_or(0);
                    candidates.push((file.into(), index));
                } else {
                    tried.push(format!("fc-match {pattern}: no result"));
                }
            }
            Err(e) => tried.push(format!("fc-match: {e}")),
        }
    }
    for path in [
        "/usr/share/fonts/noto/NotoSans-SemiBold.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    ] {
        candidates.push((path.into(), 0));
    }
    for (path, index) in candidates {
        match std::fs::read(&path) {
            Ok(bytes) => match FontVec::try_from_vec_and_index(bytes, index) {
                Ok(mut font) => {
                    // Variable fonts: ask for semibold, like the Windows build's Segoe UI.
                    let weighted = font.set_variation(b"wght", 600.0);
                    let note = if weighted {
                        " (variable, wght=600)"
                    } else {
                        ""
                    };
                    return Ok((font, format!("{}#{index}{note}", path.display())));
                }
                Err(e) => tried.push(format!("{}: {e}", path.display())),
            },
            Err(e) => tried.push(format!("{}: {e}", path.display())),
        }
    }
    Err(tried.join("; "))
}

fn text(p: &mut Pixmap, font: &FontVec, s: &str, cx: f32, cy: f32, em: f32, rgba: [f32; 4]) {
    // PxScale is the font's ascent-to-descent height; convert from em size like DirectWrite uses.
    let units = font.units_per_em().unwrap_or(1000.0);
    let scale = PxScale::from(em * font.height_unscaled() / units);
    let scaled = font.as_scaled(scale);

    let mut glyphs = Vec::new();
    let mut width = 0.0;
    let mut prev = None;
    for ch in s.chars() {
        let id = font.glyph_id(ch);
        if let Some(prev) = prev {
            width += scaled.kern(prev, id);
        }
        glyphs.push((id, width));
        width += scaled.h_advance(id);
        prev = Some(id);
    }
    let x0 = cx - width / 2.0;
    let baseline = cy + (scaled.ascent() + scaled.descent()) / 2.0;

    let (w, h) = (p.width() as i32, p.height() as i32);
    let data = p.data_mut();
    for (id, x) in glyphs {
        let glyph = id.with_scale_and_position(scale, point(x0 + x, baseline));
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outline.px_bounds();
        outline.draw(|gx, gy, coverage| {
            let x = bounds.min.x as i32 + gx as i32;
            let y = bounds.min.y as i32 + gy as i32;
            if x < 0 || y < 0 || x >= w || y >= h {
                return;
            }
            let i = (y * w + x) as usize * 4;
            let a = rgba[3] * coverage.min(1.0);
            for ch in 0..3 {
                let v = rgba[ch] * a * 255.0 + data[i + ch] as f32 * (1.0 - a);
                data[i + ch] = v.round().min(255.0) as u8;
            }
            let v = a * 255.0 + data[i + 3] as f32 * (1.0 - a);
            data[i + 3] = v.round().min(255.0) as u8;
        });
    }
}

fn fill_circle(p: &mut Pixmap, x: f32, y: f32, r: f32, paint: &Paint, t: Transform) {
    if let Some(path) = PathBuilder::from_circle(x, y, r) {
        p.fill_path(&path, paint, FillRule::Winding, t, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_circle(
    p: &mut Pixmap,
    x: f32,
    y: f32,
    r: f32,
    rgba: [f32; 4],
    opacity: f32,
    width: f32,
    t: Transform,
) {
    if let Some(path) = PathBuilder::from_circle(x, y, r) {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        p.stroke_path(&path, &solid(rgba, opacity), &stroke, t, None);
    }
}

fn line(p: &mut Pixmap, a: (f32, f32), b: (f32, f32), rgba: [f32; 4], width: f32, t: Transform) {
    let mut pb = PathBuilder::new();
    pb.move_to(a.0, a.1);
    pb.line_to(b.0, b.1);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        p.stroke_path(&path, &solid(rgba, 1.0), &stroke, t, None);
    }
}

fn solid(rgba: [f32; 4], opacity: f32) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(color(rgba, opacity));
    paint.anti_alias = true;
    paint
}

fn color([r, g, b, a]: [f32; 4], opacity: f32) -> Color {
    Color::from_rgba(r, g, b, (a * opacity).clamp(0.0, 1.0)).unwrap_or(Color::TRANSPARENT)
}

fn mix(from: [f32; 4], to: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t)
}
