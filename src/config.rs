//! Hardcoded settings (v1 has no settings file).

use crate::direction::Direction;
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_A, VK_C, VK_CONTROL, VK_LEFT, VK_MENU, VK_RIGHT, VK_V, VK_X, VK_Y, VK_Z,
};

/// Tray icon, rendered from this emoji at startup.
#[cfg(windows)]
pub const TRAY_EMOJI: &str = "🪄";

/// Hold this long without releasing and the menu appears.
pub const MENU_DELAY_MS: u32 = 250;

/// Movement (physical pixels) needed before a flick counts as a direction.
pub const DEAD_ZONE_PX: i32 = 30;

/// While one of these programs is the foreground window, the mouse hook is removed entirely.
/// Matched case-insensitively against the executable's file name.
#[cfg(windows)]
pub const EXCLUDED_PROCESSES: &[&str] = &[
    "League of Legends.exe", // the game, not LeagueClient.exe / LeagueClientUx.exe
    "EtG.exe",               // Enter the Gungeon
    "Wow.exe",               // World of Warcraft (retail)
    "WowClassic.exe",        // World of Warcraft Classic
    "WowB.exe",              // WoW beta
    "WowT.exe",              // WoW PTR
];

#[cfg(windows)]
pub struct Action {
    pub label: &'static str,
    pub modifier: VIRTUAL_KEY,
    pub key: VIRTUAL_KEY,
}

#[cfg(windows)]
pub fn action(dir: Direction) -> Action {
    let (label, modifier, key) = match dir {
        Direction::Up => ("Select All", VK_CONTROL, VK_A),
        Direction::UpRight => ("Redo", VK_CONTROL, VK_Y),
        Direction::Right => ("Next", VK_MENU, VK_RIGHT), // browser forward
        Direction::DownRight => ("Copy", VK_CONTROL, VK_C),
        Direction::Down => ("Paste", VK_CONTROL, VK_V),
        Direction::DownLeft => ("Cut", VK_CONTROL, VK_X),
        Direction::Left => ("Prev", VK_MENU, VK_LEFT), // browser back
        Direction::UpLeft => ("Undo", VK_CONTROL, VK_Z),
    };
    Action {
        label,
        modifier,
        key,
    }
}

/// A key by meaning. Letters are looked up in the active keyboard layout (so Ctrl+Z is still
/// Undo on a German QWERTZ keyboard); the rest are fixed keys.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Ctrl,
    Shift,
    Alt,
    Left,
    Right,
    Letter(char),
}

#[cfg(target_os = "linux")]
pub struct Action {
    pub label: &'static str,
    /// Pressed in order, released in reverse.
    pub keys: &'static [Key],
}

#[cfg(target_os = "linux")]
pub fn action(dir: Direction) -> Action {
    use Key::*;
    let (label, keys): (_, &'static [Key]) = match dir {
        Direction::Up => ("Select All", &[Ctrl, Letter('a')]),
        Direction::UpRight => ("Redo", &[Ctrl, Shift, Letter('z')]), // Ctrl+Y isn't Redo in most Linux apps
        Direction::Right => ("Next", &[Alt, Right]),                 // browser forward
        Direction::DownRight => ("Copy", &[Ctrl, Letter('c')]),
        Direction::Down => ("Paste", &[Ctrl, Letter('v')]),
        Direction::DownLeft => ("Cut", &[Ctrl, Letter('x')]),
        Direction::Left => ("Prev", &[Alt, Left]), // browser back
        Direction::UpLeft => ("Undo", &[Ctrl, Letter('z')]),
    };
    Action { label, keys }
}
