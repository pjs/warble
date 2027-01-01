// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Warble's sound.
//!
//! What a microphone hears is cleaned, encoded and handed to a [`Line`]. What the others send goes through a jitter
//! buffer for each of them, which makes up for what is late or lost, and into one mix. A bot uses the same parts without
//! a microphone or speakers.

#[cfg(feature = "devices")]
mod card;
pub mod codec;
mod dsp;
#[cfg(feature = "devices")]
mod duck;
#[cfg(feature = "devices")]
mod echo;
#[cfg(feature = "devices")]
mod engine;
pub mod jitter;
#[cfg(feature = "devices")]
mod mic;
mod mix;
#[cfg(feature = "devices")]
mod near;
mod send;
#[cfg(feature = "devices")]
mod sounds;

pub use codec::{Level, RATE, Sort, UNIT};
pub use dsp::{Resampler, meter};
#[cfg(feature = "devices")]
pub use engine::{News, Settings, Voice};
#[cfg(feature = "devices")]
pub use mic::{Cleanup, Gate, Mic};
pub use mix::{Feed, Mixer};
pub use send::{From, Kind, Line, Sender};
#[cfg(feature = "devices")]
pub use sounds::Sound;
