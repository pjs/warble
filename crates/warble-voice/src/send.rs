// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! From sound to packets. Each level is encoded once, and only while someone listens at it.

use crate::codec::{Encoder, LEVELS, Level, Sort, UNIT};
use crate::jitter::wrap;

/// What the sound is for.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Kind {
    Voice,
    /// From a side room to the room itself.
    Room,
    /// The sound of what someone shows.
    Screen,
}

/// The name of a device, as the core has it.
pub type From = [u8; 48];

/// The way to the others in the call.
pub trait Line: Send + Sync {
    /// Which levels someone needs right now.
    fn wanted(&self, kind: Kind) -> [bool; 3];
    fn send(&self, kind: Kind, level: Level, seq: u32, packet: &[u8]);
    /// How loud someone is to be here, where 1 changes nothing. The sound card asks, so it must not wait for anything:
    /// without an answer, it stays as it was.
    fn gain(&self, from: &From, kind: Kind) -> Option<f32>;
}

struct One {
    enc: Encoder,
    /// What doesn't fill a packet yet, and the unit it began with.
    pcm: Vec<f32>,
    start: u32,
}

/// Encodes one sound for everyone who listens.
pub struct Sender {
    kind: Kind,
    sort: Sort,
    channels: usize,
    rate: u32,
    levels: [Option<One>; 3],
    live: bool,
}

impl Sender {
    pub fn new(kind: Kind, sort: Sort, channels: usize, rate: u32) -> Self {
        Self { kind, sort, channels, rate, levels: [None, None, None], live: false }
    }

    /// Changes what the room allows, in kbps, and how many channels come in.
    pub fn set(&mut self, channels: usize, rate: u32) {
        if (self.channels, self.rate) != (channels, rate) {
            (self.channels, self.rate) = (channels, rate);
            self.levels = [None, None, None];
        }
    }

    /// Whether the last thing it sent said that more is coming.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// Sends one unit. `last` says that silence follows.
    pub fn push(&mut self, line: &dyn Line, seq: u32, pcm: &[f32], last: bool) {
        assert_eq!(pcm.len(), UNIT * self.channels);
        self.live = !last;
        let wanted = line.wanted(self.kind);
        for ((level, slot), wanted) in LEVELS.into_iter().zip(&mut self.levels).zip(wanted) {
            if !wanted {
                *slot = None;
                continue;
            }
            if slot.is_none() {
                match Encoder::new(level, self.sort, self.channels, self.rate) {
                    Ok(enc) => *slot = Some(One { enc, pcm: vec![], start: seq }),
                    Err(e) => tracing::warn!("no encoder: {e}"),
                }
            }
            let Some(o) = slot else { continue };
            if o.pcm.is_empty() {
                o.start = seq;
            }
            o.pcm.extend_from_slice(pcm);
            let full = o.enc.takes();
            if last {
                o.pcm.resize(full, 0.0);
            }
            if o.pcm.len() < full {
                continue;
            }
            let mut packet = vec![wrap(level, last)];
            if o.enc.encode(&o.pcm, &mut packet).is_ok() {
                line.send(self.kind, level, o.start, &packet);
            }
            o.pcm.clear();
        }
    }
}
