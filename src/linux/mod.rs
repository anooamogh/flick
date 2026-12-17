//! Everything that talks to Linux lives here: evdev/uinput for input, Wayland for the ring.
//! The logic in `tracker`, `direction`, `anim` and `xkb` does not.

#[macro_use]
mod log;
pub mod app;
mod input;
mod overlay;
mod render;
