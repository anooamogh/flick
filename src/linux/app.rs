//! Startup, the event loop, and the glue between the mice, the tracker, and the effects.
//!
//! Everything runs on one thread in a calloop event loop: mouse fds, the Wayland connection and
//! timers. Mouse events are forwarded as soon as they're read; drawing happens on a frame timer.

use evdev::KeyCode;
use evdev::raw_stream::RawDevice;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle, WEnum};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::input::{self, Keyboard, Mouse};
use super::overlay::Overlay;
use super::render;
use crate::config::{self, DEAD_ZONE_PX, Key, MENU_DELAY_MS};
use crate::direction::Direction;
use crate::tracker::{Effect, Event, Outcome, Point, Tracker};
use crate::xkb::{self, Keymap};

const FRAME: Duration = Duration::from_millis(8);
/// How often /dev/input is checked for mice plugged in (or reconnected) after startup.
const RESCAN: Duration = Duration::from_secs(2);
/// If no pointer-enter has come this long after the ring opens, wiggle the pointer to get one.
const NUDGE_AFTER: Duration = Duration::from_millis(80);
const GIVE_UP_AFTER: Duration = Duration::from_millis(500);

pub struct App {
    handle: LoopHandle<'static, App>,
    tracker: Tracker,
    /// Sum of all relative mouse motion, in raw device units. Only differences matter.
    pos: Point,
    press: Option<Press>,
    mice: HashMap<u64, Mouse>,
    next_mouse_id: u64,
    /// The last /dev/input listing, so rescans only do work when it changes.
    listing: Vec<PathBuf>,
    /// Devices already looked at (path → name), so each decision is logged once.
    seen: HashMap<PathBuf, String>,
    keyboard: Keyboard,
    menu_timer: Option<RegistrationToken>,
    frame_timer: Option<RegistrationToken>,
    wl: Option<Wl>,
    /// Mouse frames forwarded since the last gesture, for the log.
    forwarded: u64,
}

/// The press in progress, for logging and for knowing which mouse to replay a click on.
struct Press {
    mouse: u64,
    origin: Point,
    start: Instant,
    max_dist: f32,
    menu_shown: bool,
}

struct Wl {
    qh: QueueHandle<App>,
    registry: RegistryState,
    seat: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    layer_shell: Option<LayerShell>,
    cursor_shape: Option<CursorShapeManager>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keymap: Option<Keymap>,
    overlay: Overlay,
}

pub fn run() {
    let log_path = super::log::init();
    log!("==================================================================");
    log!(
        "flick {} (linux) starting, pid {}",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
    match &log_path {
        Some(path) => log!("logging to {}", path.display()),
        None => log!("couldn't open ~/flick-log.txt, logging to the terminal only"),
    }
    log_system_info();

    // One instance per user: a second one would find the mice already grabbed.
    let lock_name = format!("flick-gesture-menu-{}", unsafe { libc::getuid() });
    let _lock = match single_instance(&lock_name) {
        Ok(lock) => lock,
        Err(e) => {
            log!("flick is already running ({e}). Exiting.");
            return;
        }
    };

    let keyboard = match Keyboard::new() {
        Ok(k) => {
            log!("virtual keyboard created at {}", k.node);
            k
        }
        Err(e) => {
            log!("FATAL: can't create virtual devices through /dev/uinput: {e}");
            log!("Run setup.sh (once, it asks for your password), then start flick again.");
            return;
        }
    };

    let mut event_loop: EventLoop<App> = match EventLoop::try_new() {
        Ok(l) => l,
        Err(e) => {
            log!("FATAL: couldn't create the event loop: {e}");
            return;
        }
    };
    let handle = event_loop.handle();
    let wl = connect_wayland(&handle);

    let mut app = App {
        handle: handle.clone(),
        tracker: Tracker::new(DEAD_ZONE_PX),
        pos: Point { x: 0, y: 0 },
        press: None,
        mice: HashMap::new(),
        next_mouse_id: 0,
        listing: Vec::new(),
        seen: HashMap::new(),
        keyboard,
        menu_timer: None,
        frame_timer: None,
        wl,
        forwarded: 0,
    };

    log!("scanning /dev/input for mice...");
    app.scan_mice();
    if app.mice.is_empty() {
        log!("WARNING: no mouse grabbed. Flick does nothing until one is plugged in.");
        log!("If 'permission denied' appears above, run setup.sh and start flick again.");
    }
    let rescan = handle.insert_source(Timer::from_duration(RESCAN), |_, _, app: &mut App| {
        app.scan_mice();
        TimeoutAction::ToDuration(RESCAN)
    });
    if let Err(e) = rescan {
        log!("couldn't start the hotplug rescan timer: {e}");
    }

    log!(
        "ready. Quick right-click = normal click; hold right and flick = shortcut; hold {}ms = ring. Ctrl+C here to quit.",
        MENU_DELAY_MS
    );
    if let Err(e) = event_loop.run(None, &mut app, |_| {}) {
        log!("FATAL: event loop failed: {e}");
    }
}

impl App {
    /// Looks for new mice when /dev/input changes, and grabs the ones we should.
    fn scan_mice(&mut self) {
        let listing = input::event_nodes();
        if listing == self.listing {
            return;
        }
        self.listing = listing.clone();
        let grabbed: HashSet<PathBuf> = self.mice.values().map(|m| m.path.clone()).collect();
        for path in listing {
            if grabbed.contains(&path) {
                continue;
            }
            if input::is_virtual(&path) {
                if self
                    .seen
                    .insert(path.clone(), "<virtual>".into())
                    .as_deref()
                    != Some("<virtual>")
                {
                    log!(
                        "{}: virtual device (ours or another tool's), skipped",
                        path.display()
                    );
                }
                continue;
            }
            let dev = match RawDevice::open(&path) {
                Ok(dev) => dev,
                Err(e) => {
                    let key = format!("<error {:?}>", e.kind());
                    if self.seen.insert(path.clone(), key.clone()) != Some(key) {
                        log!("{}: can't open: {e}", path.display());
                    }
                    continue;
                }
            };
            let name = dev.name().unwrap_or("?").to_string();
            if self.seen.get(&path) == Some(&name) {
                continue;
            }
            self.seen.insert(path.clone(), name);
            log!("{}: {}", path.display(), input::describe(&dev));
            if let Some(reason) = input::skip_reason(&dev) {
                log!("  -> skipped: {reason}");
                continue;
            }
            match Mouse::grab(path, dev) {
                Ok(mouse) => {
                    log!("  -> GRABBED, clone at {}", mouse.clone_node);
                    self.add_mouse(mouse);
                }
                Err(e) => {
                    log!("  -> could not take over: {e} (left alone, it keeps working normally)")
                }
            }
        }
    }

    fn add_mouse(&mut self, mouse: Mouse) {
        let id = self.next_mouse_id;
        self.next_mouse_id += 1;
        // The source gets its own copy of the fd; the device itself stays in `mice`.
        let fd = match mouse.dup_fd() {
            Ok(fd) => fd,
            Err(e) => {
                log!("'{}': couldn't watch it: {e}", mouse.name);
                return;
            }
        };
        let source = Generic::new(fd, Interest::READ, Mode::Level);
        let watched = self
            .handle
            .insert_source(source, move |_, _, app: &mut App| {
                Ok(if app.on_mouse_readable(id) {
                    PostAction::Continue
                } else {
                    PostAction::Remove
                })
            });
        match watched {
            Ok(_) => {
                self.mice.insert(id, mouse);
            }
            Err(e) => log!("'{}': couldn't watch it: {e}", mouse.name),
        }
    }

    /// Returns false once the mouse is gone.
    fn on_mouse_readable(&mut self, id: u64) -> bool {
        let Some(mouse) = self.mice.get_mut(&id) else {
            return false;
        };
        match mouse.read_frames() {
            Ok(frames) => {
                for frame in frames {
                    self.handle_frame(id, frame);
                }
                true
            }
            Err(e) => {
                let mouse = self.mice.remove(&id);
                let name = mouse.as_ref().map_or("?", |m| m.name.as_str());
                log!("'{name}' disconnected ({e}); its clone is removed");
                if let Some(mouse) = &mouse {
                    self.seen.remove(&mouse.path);
                }
                if self.press.as_ref().is_some_and(|p| p.mouse == id) {
                    log!("  it was mid-gesture; gesture dropped");
                    self.tracker.reset();
                    self.press = None;
                    self.cancel_menu_timer();
                    self.hide_ring();
                }
                false
            }
        }
    }

    /// One frame of events from a mouse: feed the tracker, forward everything not swallowed.
    fn handle_frame(&mut self, id: u64, frame: Vec<evdev::InputEvent>) {
        let mut out = Vec::with_capacity(frame.len());
        let mut moved = false;
        let mut right = None;
        for event in frame {
            match (event.event_type(), event.code()) {
                (evdev::EventType::RELATIVE, 0) => {
                    self.pos.x = self.pos.x.wrapping_add(event.value());
                    moved = true;
                }
                (evdev::EventType::RELATIVE, 1) => {
                    self.pos.y = self.pos.y.wrapping_add(event.value());
                    moved = true;
                }
                (evdev::EventType::KEY, code)
                    if code == KeyCode::BTN_RIGHT.0 && event.value() != 2 =>
                {
                    right = Some(event);
                    continue; // forwarded below, unless swallowed
                }
                _ => {}
            }
            out.push(event);
        }

        let mut effects = Vec::new();
        if moved {
            effects.extend(self.tracker.handle(Event::Move(self.pos)).effect);
            if let Some(press) = &mut self.press {
                let (dx, dy) = (self.pos.x - press.origin.x, self.pos.y - press.origin.y);
                press.max_dist = press.max_dist.max((dx as f32).hypot(dy as f32));
            }
        }
        if let Some(event) = right {
            let ev = if event.value() == 1 {
                Event::RightDown(self.pos)
            } else {
                Event::RightUp(self.pos)
            };
            let response = self.tracker.handle(ev);
            if !response.swallow {
                out.push(event);
            }
            effects.extend(response.effect);
        }
        if !out.is_empty()
            && let Some(mouse) = self.mice.get_mut(&id)
        {
            mouse.emit(&out);
            self.forwarded += 1;
        }
        for effect in effects {
            if effect == Effect::Pressed {
                self.press = Some(Press {
                    mouse: id,
                    origin: self.pos,
                    start: Instant::now(),
                    max_dist: 0.0,
                    menu_shown: false,
                });
            }
            self.run_effect(effect);
        }
    }

    fn run_effect(&mut self, effect: Effect) {
        match effect {
            Effect::Pressed => {
                let name = self
                    .press
                    .as_ref()
                    .and_then(|p| self.mice.get(&p.mouse))
                    .map_or("?", |m| m.name.as_str());
                log!(
                    "press: right button down on '{name}' (swallowed; {} mouse frames forwarded since last gesture)",
                    self.forwarded
                );
                self.forwarded = 0;
                self.start_menu_timer();
            }
            Effect::ShowMenu { highlight, .. } => {
                let held = self.press.as_mut().map_or(0, |p| {
                    p.menu_shown = true;
                    p.start.elapsed().as_millis()
                });
                log!("menu: opening after {held}ms, highlight {highlight:?}");
                self.show_ring(highlight);
            }
            Effect::Highlight(highlight) => {
                log!("menu: highlight {highlight:?}");
                if let Some(wl) = &mut self.wl {
                    wl.overlay.set_highlight(highlight);
                }
                self.animate();
            }
            Effect::Finish(outcome) => {
                self.cancel_menu_timer();
                self.hide_ring();
                let press = self.press.take();
                if let Some(p) = &press {
                    let (dx, dy) = (self.pos.x - p.origin.x, self.pos.y - p.origin.y);
                    log!(
                        "release: {outcome:?} after {}ms, moved ({dx}, {dy}) = {:.0} units (max {:.0}, dead zone {}), menu {}",
                        p.start.elapsed().as_millis(),
                        (dx as f32).hypot(dy as f32),
                        p.max_dist,
                        DEAD_ZONE_PX,
                        if p.menu_shown {
                            "was open"
                        } else {
                            "never opened"
                        }
                    );
                }
                match outcome {
                    Outcome::Click => match press.and_then(|p| self.mice.get_mut(&p.mouse)) {
                        Some(mouse) => {
                            mouse.click_right();
                            log!("  replayed right-click on '{}'", mouse.name);
                        }
                        None => log!("  couldn't replay the click: mouse is gone"),
                    },
                    Outcome::Cancel => log!("  cancelled, nothing sent"),
                    Outcome::Fire(dir) => self.fire(dir),
                }
            }
        }
    }

    fn fire(&mut self, dir: Direction) {
        let action = config::action(dir);
        let mut codes = Vec::new();
        let mut parts = Vec::new();
        for &key in action.keys {
            let (code, how) = self.resolve(key);
            codes.push(code);
            parts.push(format!("{key:?}=code {code}{how}"));
        }
        match self.keyboard.chord(&codes) {
            Ok(()) => log!("  fired {} ({dir:?}): {}", action.label, parts.join(", ")),
            Err(e) => log!("  FAILED to send {} ({dir:?}): {e}", action.label),
        }
    }

    /// The evdev code to press for a key, and a note on how a letter was looked up.
    fn resolve(&self, key: Key) -> (u16, &'static str) {
        let fixed = match key {
            Key::Ctrl => KeyCode::KEY_LEFTCTRL,
            Key::Shift => KeyCode::KEY_LEFTSHIFT,
            Key::Alt => KeyCode::KEY_LEFTALT,
            Key::Left => KeyCode::KEY_LEFT,
            Key::Right => KeyCode::KEY_RIGHT,
            Key::Letter(c) => {
                let from_layout = self
                    .wl
                    .as_ref()
                    .and_then(|wl| wl.keymap.as_ref())
                    .and_then(|keymap| keymap.letter(0, c));
                return match from_layout {
                    Some(code) => (code, " (from keyboard layout)"),
                    None => (input::qwerty(c), " (QWERTY fallback: layout unknown)"),
                };
            }
        };
        (fixed.0, "")
    }

    fn start_menu_timer(&mut self) {
        self.cancel_menu_timer();
        let delay = Duration::from_millis(MENU_DELAY_MS as u64);
        let timer =
            self.handle
                .insert_source(Timer::from_duration(delay), |_, _, app: &mut App| {
                    app.menu_timer = None;
                    let response = app.tracker.handle(Event::MenuDelayElapsed);
                    if let Some(effect) = response.effect {
                        app.run_effect(effect);
                    }
                    TimeoutAction::Drop
                });
        match timer {
            Ok(token) => self.menu_timer = Some(token),
            Err(e) => log!("couldn't start the menu timer: {e}"),
        }
    }

    fn cancel_menu_timer(&mut self) {
        if let Some(token) = self.menu_timer.take() {
            self.handle.remove(token);
        }
    }

    fn show_ring(&mut self, highlight: Option<Direction>) {
        let Some(wl) = &mut self.wl else {
            log!("  (no Wayland connection: flicks work, but there's no ring to show)");
            return;
        };
        let Some(layer_shell) = &wl.layer_shell else {
            log!("  (compositor has no layer-shell: flicks work, but there's no ring to show)");
            return;
        };
        wl.overlay
            .show(&wl.compositor, layer_shell, &wl.outputs, &wl.qh, highlight);
        for (after, give_up) in [(NUDGE_AFTER, false), (GIVE_UP_AFTER, true)] {
            let _ = self.handle.insert_source(
                Timer::from_duration(after),
                move |_, _, app: &mut App| {
                    app.check_placement(after, give_up);
                    TimeoutAction::Drop
                },
            );
        }
    }

    /// The ring opened but the compositor hasn't said where the pointer is yet.
    fn check_placement(&mut self, after: Duration, give_up: bool) {
        if !self
            .wl
            .as_ref()
            .is_some_and(|wl| wl.overlay.waiting_for_pointer())
        {
            return;
        }
        if give_up {
            log!(
                "overlay: WARNING still no pointer-enter {}ms after opening; ring appears once the pointer moves",
                after.as_millis()
            );
            return;
        }
        let mouse = self
            .press
            .as_ref()
            .and_then(|p| self.mice.get_mut(&p.mouse));
        if let Some(mouse) = mouse {
            log!(
                "overlay: no pointer-enter after {}ms, nudging the pointer to prompt one",
                after.as_millis()
            );
            mouse.nudge();
        }
    }

    fn hide_ring(&mut self) {
        if let Some(wl) = &mut self.wl {
            wl.overlay.hide(&wl.compositor);
        }
        self.animate();
    }

    /// Makes sure frames run while the overlay has something to animate.
    fn animate(&mut self) {
        let active = self.wl.as_ref().is_some_and(|wl| wl.overlay.is_animating());
        if !active || self.frame_timer.is_some() {
            return;
        }
        let timer =
            self.handle
                .insert_source(Timer::from_duration(FRAME), |_, _, app: &mut App| {
                    let more = app.wl.as_mut().is_some_and(|wl| wl.overlay.tick());
                    if more {
                        TimeoutAction::ToDuration(FRAME)
                    } else {
                        app.frame_timer = None;
                        TimeoutAction::Drop
                    }
                });
        match timer {
            Ok(token) => self.frame_timer = Some(token),
            Err(e) => log!("couldn't start the frame timer: {e}"),
        }
    }

    fn wl(&mut self) -> &mut Wl {
        self.wl
            .as_mut()
            .expect("Wayland handlers only run with a connection")
    }
}

fn connect_wayland(handle: &LoopHandle<'static, App>) -> Option<Wl> {
    let conn = match Connection::connect_to_env() {
        Ok(conn) => conn,
        Err(e) => {
            log!("no Wayland connection ({e}): flicks will work, but no ring and QWERTY letters");
            return None;
        }
    };
    let (globals, queue) = match registry_queue_init::<App>(&conn) {
        Ok(x) => x,
        Err(e) => {
            log!("Wayland registry failed ({e}): flicks will work, but no ring");
            return None;
        }
    };
    let qh = queue.handle();
    let list: Vec<String> = globals.contents().with_list(|list| {
        list.iter()
            .map(|g| format!("{} v{}", g.interface, g.version))
            .collect()
    });
    log!("wayland globals: {}", list.join(", "));

    let compositor = match CompositorState::bind(&globals, &qh) {
        Ok(c) => c,
        Err(e) => {
            log!("wl_compositor missing ({e}): no ring");
            return None;
        }
    };
    let shm = match Shm::bind(&globals, &qh) {
        Ok(s) => s,
        Err(e) => {
            log!("wl_shm missing ({e}): no ring");
            return None;
        }
    };
    let layer_shell = match LayerShell::bind(&globals, &qh) {
        Ok(l) => {
            log!("layer-shell: available (ring can be drawn)");
            Some(l)
        }
        Err(e) => {
            log!("layer-shell: NOT available ({e}): flicks work, but no ring");
            None
        }
    };
    let cursor_shape = CursorShapeManager::bind(&globals, &qh).ok();
    log!(
        "cursor-shape: {}",
        if cursor_shape.is_some() {
            "available"
        } else {
            "not available (cursor over the ring is up to the compositor)"
        }
    );

    let font = match render::load_font() {
        Ok((font, from)) => {
            log!("font: {from}");
            Some(font)
        }
        Err(tried) => {
            log!("font: NONE found, ring will have no labels. Tried: {tried}");
            None
        }
    };

    let wl = Wl {
        qh: qh.clone(),
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor,
        shm,
        layer_shell,
        cursor_shape,
        shape_device: None,
        pointer: None,
        keyboard: None,
        keymap: None,
        overlay: Overlay::new(font),
    };
    if let Err(e) = WaylandSource::new(conn, queue).insert(handle.clone()) {
        log!("couldn't add Wayland to the event loop: {e}");
        return None;
    }
    Some(wl)
}

fn single_instance(name: &str) -> std::io::Result<std::os::unix::net::UnixListener> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
    std::os::unix::net::UnixListener::bind_addr(&addr)
}

fn log_system_info() {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let os = read("/etc/os-release")
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_else(|| "?".into());
    log!(
        "system: {os}, kernel {}, arch {}",
        read("/proc/sys/kernel/osrelease").trim(),
        std::env::consts::ARCH
    );
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "-".into());
    let set = |k: &str| {
        if std::env::var_os(k).is_some() {
            "yes"
        } else {
            "no"
        }
    };
    log!(
        "session: XDG_SESSION_TYPE={} XDG_CURRENT_DESKTOP={} DESKTOP_SESSION={} WAYLAND_DISPLAY={} hyprland={} sway={} kde={}",
        env("XDG_SESSION_TYPE"),
        env("XDG_CURRENT_DESKTOP"),
        env("DESKTOP_SESSION"),
        env("WAYLAND_DISPLAY"),
        set("HYPRLAND_INSTANCE_SIGNATURE"),
        set("SWAYSOCK"),
        set("KDE_FULL_SESSION"),
    );
    let groups = read("/proc/self/status")
        .lines()
        .find_map(|l| l.strip_prefix("Groups:").map(|g| g.trim().to_string()))
        .unwrap_or_default();
    log!("uid {} groups [{groups}]", unsafe { libc::getuid() });
    let access = |path: &str| {
        let c = std::ffi::CString::new(path).unwrap();
        let rw = unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::W_OK) } == 0;
        let exists = std::path::Path::new(path).exists();
        match (exists, rw) {
            (false, _) => "missing",
            (true, true) => "read+write OK",
            (true, false) => "NO ACCESS",
        }
    };
    log!("/dev/uinput: {}", access("/dev/uinput"));
    log!(
        "settings: menu delay {}ms, dead zone {} raw mouse units",
        MENU_DELAY_MS,
        DEAD_ZONE_PX
    );
}

// ---- Wayland handlers ----

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.wl().outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        log_output(self, "new", &output);
    }

    fn update_output(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        log_output(self, "updated", &output);
    }

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        log!("output removed: {}", output.id());
    }
}

fn log_output(app: &mut App, what: &str, output: &wl_output::WlOutput) {
    let Some(info) = app.wl().outputs.info(output) else {
        return;
    };
    log!(
        "output {what}: {} '{}' logical {:?} at {:?}, scale {}, mode {:?}",
        info.name.as_deref().unwrap_or("?"),
        info.description.as_deref().unwrap_or(""),
        info.logical_size,
        info.logical_position,
        info.scale_factor,
        info.modes
            .iter()
            .find(|m| m.current)
            .map(|m| (m.dimensions, m.refresh_rate)),
    );
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.wl().seat
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        let wl = self.wl();
        if capability == Capability::Pointer && wl.pointer.is_none() {
            match wl.seat.get_pointer(qh, &seat) {
                Ok(pointer) => wl.pointer = Some(pointer),
                Err(e) => log!("couldn't get the Wayland pointer: {e}"),
            }
        }
        if capability == Capability::Keyboard && wl.keyboard.is_none() {
            // Only for the keymap the compositor sends right away; we never take keyboard focus.
            wl.keyboard = Some(seat.get_keyboard(qh, KeymapReader));
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        let wl = self.wl();
        if capability == Capability::Pointer {
            if let Some(pointer) = wl.pointer.take() {
                pointer.release();
            }
            wl.shape_device = None;
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = wl.keyboard.take()
        {
            keyboard.release();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let offset = self.press.as_ref().map_or((0, 0), |p| {
            (self.pos.x - p.origin.x, self.pos.y - p.origin.y)
        });
        let mut placed = false;
        for event in events {
            if let PointerEventKind::Enter { serial } = event.kind {
                let wl = self.wl();
                if wl
                    .overlay
                    .pointer_enter(&event.surface, event.position, offset)
                {
                    placed = true;
                    // Keep a normal arrow over the ring instead of whatever the compositor picks.
                    if let Some(manager) = &wl.cursor_shape {
                        let device = wl
                            .shape_device
                            .get_or_insert_with(|| manager.get_shape_device(pointer, qh));
                        device.set_shape(serial, Shape::Default);
                    }
                }
            }
        }
        if placed {
            self.animate();
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.wl().shm
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.wl().overlay.closed(layer);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let wl = self.wl();
        wl.overlay.configure(layer, configure.new_size, &wl.shm);
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.wl().registry
    }
    registry_handlers![OutputState, SeatState];
}

/// Reads the keymap the compositor sends when we bind the keyboard, to map letters to keys.
pub struct KeymapReader;

impl Dispatch2<wl_keyboard::WlKeyboard, App> for KeymapReader {
    fn event(
        &self,
        app: &mut App,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        let wl_keyboard::Event::Keymap { format, fd, size } = event else {
            return;
        };
        if format != WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
            log!("keymap: unexpected format {format:?}; letters use QWERTY");
            return;
        }
        let text = match read_keymap(fd, size as usize) {
            Ok(text) => text,
            Err(e) => {
                log!("keymap: couldn't read it ({e}); letters use QWERTY");
                return;
            }
        };
        let keymap = xkb::parse(&text);
        let letters: Vec<String> = ['a', 'c', 'v', 'x', 'z']
            .iter()
            .map(|&c| match keymap.letter(0, c) {
                Some(code) => format!("{c}={code}"),
                None => format!("{c}=?"),
            })
            .collect();
        log!(
            "keymap: '{}', {} bytes, {} layout group(s), letters {}",
            keymap.layout,
            text.len(),
            keymap.group_count(),
            letters.join(" ")
        );
        if keymap.group_count() > 1 {
            log!("keymap: several layouts configured; flick types letters as in the first one");
        }
        app.wl().keymap = Some(keymap);
    }
}

fn read_keymap(fd: OwnedFd, size: usize) -> std::io::Result<String> {
    // The compositor may share one fd between clients, so map it rather than read (no offset).
    unsafe {
        let ptr = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd.as_fd().as_raw_fd(),
            0,
        );
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let bytes = std::slice::from_raw_parts(ptr as *const u8, size);
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(size);
        let text = String::from_utf8_lossy(&bytes[..end]).into_owned();
        libc::munmap(ptr, size);
        Ok(text)
    }
}

delegate_registry!(App);
delegate_dispatch2!(App);
