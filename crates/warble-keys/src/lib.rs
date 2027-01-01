// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Shortcuts that work in any app, even in a game: keys, mouse buttons and controller buttons.
//!
//! Windows and X11 tell every program about every key. Warble listens only while you are in voice, compares each key
//! with the few shortcuts it was given, and forgets it. On Wayland the desktop itself watches the keys and only says
//! that a shortcut was used. On macOS a shortcut with modifiers works the same way, and a single key asks for leave.

mod combo;
#[cfg(windows)]
pub mod helper;
#[cfg(feature = "app")]
mod keys;
#[cfg(all(feature = "app", target_os = "macos"))]
mod mac;
#[cfg(all(feature = "app", target_os = "linux"))]
mod portal;
#[cfg(windows)]
pub mod raw;
#[cfg(all(feature = "app", target_os = "linux"))]
mod x11;

pub use combo::{Combo, Watch};

/// Whether the desktop gives out the shortcuts itself, as on Wayland. It takes keys of the keyboard only.
pub fn by_desktop() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty())
}

#[cfg(feature = "app")]
pub use keys::{Heard, Help, Keys};
#[cfg(all(feature = "app", windows))]
pub use raw::is_admin;
