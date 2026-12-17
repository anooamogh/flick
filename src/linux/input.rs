//! Raw input. Each mouse is grabbed (so the desktop stops reading it directly) and mirrored by a
//! virtual clone that we re-emit its events through, minus the right-button presses the tracker
//! swallows. Shortcut chords go out through a separate virtual keyboard.
//!
//! If flick exits or crashes, the kernel drops the grab and the clones, and the real mice work
//! as normal again.

use evdev::raw_stream::RawDevice;
use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, BusType, EventType, InputEvent, InputId, KeyCode, RelativeAxisCode};
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
/// Time for the compositor to pick up a new virtual device before the real one goes quiet.
const CLONE_SETTLE: Duration = Duration::from_millis(150);

pub struct Mouse {
    pub path: PathBuf,
    pub name: String,
    /// The clone's /dev/input node, for the log.
    pub clone_node: String,
    dev: RawDevice,
    clone: VirtualDevice,
    /// Events read since the last SYN_REPORT.
    pending: Vec<InputEvent>,
    /// After SYN_DROPPED, events up to the next SYN_REPORT are incomplete and get thrown away.
    dropping: bool,
    emit_errors: u32,
}

impl Mouse {
    /// Clones the device, then grabs it. Nothing is grabbed if anything fails.
    pub fn grab(path: PathBuf, mut dev: RawDevice) -> io::Result<Mouse> {
        let name = dev.name().unwrap_or("unnamed mouse").to_string();
        // Same name and ids as the real mouse, so desktop per-device settings (speed, acceleration,
        // scroll direction) keep applying to it.
        let mut builder = VirtualDevice::builder()?
            .name(&name)
            .input_id(dev.input_id())
            .with_properties(dev.properties())?;
        if let Some(keys) = dev.supported_keys() {
            builder = builder.with_keys(keys)?;
        }
        if let Some(axes) = dev.supported_relative_axes() {
            builder = builder.with_relative_axes(axes)?;
        }
        if let Some(misc) = dev.misc_properties() {
            builder = builder.with_msc(misc)?;
        }
        let mut clone = builder.build()?;
        let clone_node = clone
            .enumerate_dev_nodes_blocking()
            .ok()
            .and_then(|mut nodes| nodes.next())
            .and_then(Result::ok)
            .map_or_else(|| "?".into(), |p| p.display().to_string());

        std::thread::sleep(CLONE_SETTLE);
        dev.grab()?;
        set_nonblocking(&dev)?;
        Ok(Mouse {
            path,
            name,
            clone_node,
            dev,
            clone,
            pending: Vec::new(),
            dropping: false,
            emit_errors: 0,
        })
    }

    /// A second handle on the device, for the event loop to watch.
    pub fn dup_fd(&self) -> io::Result<OwnedFd> {
        self.dev.as_fd().try_clone_to_owned()
    }

    /// Reads everything available, as complete frames (the events up to each SYN_REPORT, without
    /// it). An error means the device is gone.
    pub fn read_frames(&mut self) -> io::Result<Vec<Vec<InputEvent>>> {
        let mut frames = Vec::new();
        loop {
            let events = match self.dev.fetch_events() {
                Ok(events) => events,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            };
            let mut any = false;
            for event in events {
                any = true;
                if event.event_type() != EventType::SYNCHRONIZATION {
                    self.pending.push(event);
                } else if event.code() == SYN_DROPPED {
                    log!("'{}': kernel dropped events (SYN_DROPPED)", self.name);
                    self.pending.clear();
                    self.dropping = true;
                } else if event.code() == SYN_REPORT {
                    let frame = std::mem::take(&mut self.pending);
                    if !std::mem::take(&mut self.dropping) {
                        frames.push(frame);
                    }
                }
            }
            if !any {
                break;
            }
        }
        Ok(frames)
    }

    /// Sends one frame through the clone (a SYN_REPORT is added).
    pub fn emit(&mut self, events: &[InputEvent]) {
        if let Err(e) = self.clone.emit(events) {
            self.emit_errors += 1;
            if self.emit_errors <= 5 {
                log!("'{}': failed to forward events: {e}", self.name);
            }
        }
    }

    /// Presses and releases the right button, to replay a click we swallowed.
    pub fn click_right(&mut self) {
        self.emit(&[key(KeyCode::BTN_RIGHT.0, 1)]);
        self.emit(&[key(KeyCode::BTN_RIGHT.0, 0)]);
    }

    /// Moves the pointer one unit and back, so the compositor re-checks what's under it.
    pub fn nudge(&mut self) {
        let x = RelativeAxisCode::REL_X.0;
        self.emit(&[InputEvent::new(EventType::RELATIVE.0, x, 1)]);
        self.emit(&[InputEvent::new(EventType::RELATIVE.0, x, -1)]);
    }
}

/// Why a device isn't a mouse we should take over, or None if it is.
pub fn skip_reason(dev: &RawDevice) -> Option<&'static str> {
    if !dev
        .supported_keys()
        .is_some_and(|k| k.contains(KeyCode::BTN_RIGHT))
    {
        return Some("no right button");
    }
    if !dev
        .supported_relative_axes()
        .is_some_and(|r| r.contains(RelativeAxisCode::REL_X) && r.contains(RelativeAxisCode::REL_Y))
    {
        return Some("not a relative pointer (touchpad, touchscreen or tablet)");
    }
    if dev
        .supported_absolute_axes()
        .is_some_and(|a| a.iter().next().is_some())
    {
        return Some("also has absolute axes (not cloned, to be safe)");
    }
    None
}

/// One line about a device, for the log.
pub fn describe(dev: &RawDevice) -> String {
    let id = dev.input_id();
    let buttons: Vec<String> = dev.supported_keys().map_or_else(Vec::new, |keys| {
        keys.iter()
            .filter(|k| (0x110..=0x117).contains(&k.0))
            .map(|k| format!("{k:?}"))
            .collect()
    });
    let rel: Vec<String> = dev.supported_relative_axes().map_or_else(Vec::new, |axes| {
        axes.iter().map(|a| format!("{a:?}")).collect()
    });
    let abs = dev
        .supported_absolute_axes()
        .map_or(0, |a| a.iter().count());
    let keys = dev.supported_keys().map_or(0, |k| k.iter().count());
    format!(
        "'{}' bus={:?} id={:04x}:{:04x} phys={} buttons=[{}] rel=[{}] abs={} keys={}",
        dev.name().unwrap_or("?"),
        id.bus_type(),
        id.vendor(),
        id.product(),
        dev.physical_path().unwrap_or("-"),
        buttons.join(" "),
        rel.join(" "),
        abs,
        keys,
    )
}

/// True for uinput devices (ours, or another tool's), which we must never grab.
pub fn is_virtual(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let sys = Path::new("/sys/class/input").join(name).join("device");
    std::fs::canonicalize(sys).is_ok_and(|p| p.to_string_lossy().contains("/devices/virtual/"))
}

/// The /dev/input/event* nodes, sorted.
pub fn event_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/input")
        .map(|dir| {
            dir.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("event"))
                })
                .collect()
        })
        .unwrap_or_default();
    nodes.sort();
    nodes
}

pub struct Keyboard {
    dev: VirtualDevice,
    pub node: String,
}

impl Keyboard {
    pub fn new() -> io::Result<Keyboard> {
        let mut keys = AttributeSet::<KeyCode>::new();
        // The main block (letters, digits, modifiers) and the arrow keys.
        for code in (1..=88).chain(103..=108) {
            keys.insert(KeyCode(code));
        }
        let mut dev = VirtualDevice::builder()?
            .name("Flick virtual keyboard")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0, 0, 1))
            .with_keys(&keys)?
            .build()?;
        let node = dev
            .enumerate_dev_nodes_blocking()
            .ok()
            .and_then(|mut nodes| nodes.next())
            .and_then(Result::ok)
            .map_or_else(|| "?".into(), |p| p.display().to_string());
        Ok(Keyboard { dev, node })
    }

    /// Presses the keys in order, then releases them in reverse.
    pub fn chord(&mut self, codes: &[u16]) -> io::Result<()> {
        for &code in codes {
            self.dev.emit(&[key(code, 1)])?;
        }
        for &code in codes.iter().rev() {
            self.dev.emit(&[key(code, 0)])?;
        }
        Ok(())
    }
}

/// The evdev code for a letter on a US QWERTY layout, for when the real layout is unknown.
pub fn qwerty(letter: char) -> u16 {
    let k = match letter {
        'a' => KeyCode::KEY_A,
        'c' => KeyCode::KEY_C,
        'v' => KeyCode::KEY_V,
        'x' => KeyCode::KEY_X,
        'z' => KeyCode::KEY_Z,
        _ => KeyCode::KEY_RESERVED,
    };
    k.0
}

pub fn key(code: u16, value: i32) -> InputEvent {
    InputEvent::new(EventType::KEY.0, code, value)
}

fn set_nonblocking(dev: &RawDevice) -> io::Result<()> {
    let fd = dev.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
