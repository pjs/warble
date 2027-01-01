// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The part that differs from system to system. Each has `list`, `start`, `allowed` and `system_picks`, and may have
//! an `encoder` that uses the graphics card.

#[cfg(target_os = "linux")]
mod gnome;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod pipes;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(windows)]
mod media;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod toolbox;
#[cfg(target_os = "macos")]
pub use mac::*;
