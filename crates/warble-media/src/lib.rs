// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Opens pictures, sounds and clips from other people.
//!
//! Whoever sends a file decides what is in it, and a decoder that trips over a booby-trapped one could hand over the
//! whole PC. So every file is opened by a copy of Warble that the system has locked down: it sees no files, no network
//! and no keys, and gives back only finished pixels and sound.

mod clip;
mod helper;
mod host;
#[doc(hidden)]
pub mod lock;
mod notes;
mod wire;

/// Where `fuzz/` puts its junk in.
#[cfg(fuzzing)]
pub mod junk {
    pub fn file(b: &[u8]) {
        crate::helper::junk(b);
    }
}

use std::io;

pub use clip::{Clip, Speaker};
pub use helper::run as helper;
pub use host::Opener;

/// The first argument that makes a copy of Warble the helper.
pub const HELPER: &str = "--open-files";

/// Something whose bytes the helper may ask for.
pub trait Source: Send + Sync {
    fn size(&self) -> u64;
    /// Fills as much of `to` as there is from `at` on.
    fn read_at(&self, at: u64, to: &mut [u8]) -> io::Result<usize>;
}

impl Source for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, at: u64, to: &mut [u8]) -> io::Result<usize> {
        let from = self.get(usize::try_from(at).unwrap_or(usize::MAX)..).unwrap_or_default();
        let n = from.len().min(to.len());
        to[..n].copy_from_slice(&from[..n]);
        Ok(n)
    }
}

/// A picture with four bytes a pixel, red first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// How long it shows before the next one, in milliseconds, if the picture moves.
    pub ms: u32,
}

/// What a file turned out to be.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum What {
    /// Nothing that can be shown.
    #[default]
    Other,
    /// Its size, and how many frames it has.
    Picture {
        width: u32,
        height: u32,
        frames: u32,
    },
    Sound {
        ms: u32,
    },
    /// Its size and length, and a small JPEG of an early moment.
    Clip {
        width: u32,
        height: u32,
        ms: u32,
        still: Vec<u8>,
    },
}

/// Why a file didn't open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fail {
    /// It has more pixels than was allowed.
    Huge,
    /// It isn't what it claims to be, or this build can't read it.
    Broken,
    /// The helper stopped.
    Gone,
}

/// The most pixels a picture may have before someone has to ask for it.
pub const MOST_PIXELS: u64 = 50_000_000;

/// The most bytes that the small pictures in one message may have together. A message with a long text still fits then.
pub const STILL: usize = 40_000;
