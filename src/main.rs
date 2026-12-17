// Release builds run as a tray app with no console window; debug builds keep the console for eprintln!.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod config;
mod direction;
#[cfg(target_os = "linux")]
mod linux;
mod tracker;
#[cfg(windows)]
mod win;
#[cfg(any(target_os = "linux", test))]
mod xkb;

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    win::app::run()
}

#[cfg(target_os = "linux")]
fn main() {
    linux::app::run()
}
