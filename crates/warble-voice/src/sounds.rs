// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The short sounds of the app. They are struck notes, worked out here instead of being recordings.

use crate::dsp::strike;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sound {
    /// Someone came into voice, or you did.
    Join,
    Leave,
    /// The connection is gone.
    Lost,
    /// Someone moved you to another side room.
    Moved,
    Mute,
    Unmute,
    Deafen,
    Undeafen,
    Message,
    /// Someone calls you.
    Ring,
    /// You call someone.
    Calling,
    /// You talk, but the microphone is off.
    Muted,
}

const C5: f32 = 523.25;
const D5: f32 = 587.33;
const E5: f32 = 659.26;
const G5: f32 = 783.99;
const A5: f32 = 880.0;
const C6: f32 = 1046.5;
const G4: f32 = 392.0;
const A4: f32 = 440.0;

impl Sound {
    fn notes(self) -> &'static [(f32, f32)] {
        match self {
            Self::Join => &[(0.0, G5), (0.09, C6)],
            Self::Leave => &[(0.0, C6), (0.09, G5)],
            Self::Lost => &[(0.0, E5), (0.12, C5), (0.24, G4)],
            Self::Moved => &[(0.0, D5), (0.07, G5), (0.14, D5)],
            Self::Mute => &[(0.0, A4)],
            Self::Unmute => &[(0.0, A5)],
            Self::Deafen => &[(0.0, A4), (0.07, G4)],
            Self::Undeafen => &[(0.0, G5), (0.07, A5)],
            Self::Message => &[(0.0, E5), (0.08, A5)],
            Self::Ring => &[(0.0, G5), (0.14, C6), (0.28, G5), (0.42, C6)],
            Self::Calling => &[(0.0, C5), (0.35, C5)],
            Self::Muted => &[(0.0, G4), (0.12, G4)],
        }
    }

    /// How long until it starts again, for those that go on until someone answers, in seconds.
    pub fn again(self) -> Option<f32> {
        match self {
            Self::Ring => Some(2.0),
            Self::Calling => Some(2.6),
            _ => None,
        }
    }

    pub fn pcm(self) -> Vec<f32> {
        let mut out = vec![];
        for (at, hz) in self.notes() {
            strike(&mut out, *at, *hz, 0.35);
        }
        out
    }
}
