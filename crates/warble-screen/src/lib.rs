// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Shows a game, a window or a screen to the others in a call, and plays what they show.

mod av1;
pub mod code;
pub mod picture;
pub mod play;
pub mod share;

#[cfg(feature = "capture")]
pub mod find;
#[cfg(feature = "capture")]
mod sys;

#[cfg(feature = "capture")]
pub use find::{Found, Kind, What};
pub use picture::{Picture, Shot};
pub use play::Player;
pub use share::{Asked, Curtain, Line, Look, News, Packet, Quality, Share, Shown};
#[cfg(all(windows, feature = "capture"))]
pub use sys::has_media_foundation;

/// What can go wrong, in words for the log.
pub type Res<T> = Result<T, String>;

pub(crate) fn say<E: std::fmt::Display>(what: &'static str) -> impl Fn(E) -> String {
    move |e| format!("{what}: {e}")
}
