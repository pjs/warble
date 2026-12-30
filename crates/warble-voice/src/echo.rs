// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finds out whether the microphone hears the speakers at all.
//!
//! What takes the echo out has to guess what is echo and what is the voice. With a headset there is none, but it needs a
//! while to notice, and until then, and at times after, it swallows words that are said while someone else talks. So its
//! work is left out as soon as it is certain that nothing comes back.
//!
//! That shows in the pauses of the voice. If the speakers were loud a moment ago and the microphone hears no more than
//! its own hiss, then there is no way from the one to the other that takes this long. Once this was seen for every delay
//! that there can be, there is no echo. Nothing is concluded from a loud microphone, because that may be the voice.

use std::collections::VecDeque;
use std::f32::consts::TAU;

use crate::codec::RATE;

/// Loudness is compared over this many units, 20 ms. Even a word has pauses of that length.
const WINDOW: usize = 2;
/// The delays that are looked at, in windows. Speakers without a cable can take a third of a second.
const LAGS: usize = 20;
/// How many windows with loud speakers it takes to look back. That is a sentence or two.
const LOOK: u32 = 50;
/// No microphone is quieter than this, as a power. Some headsets send nothing at all between words.
const HISS: f32 = 1e-8;
/// What is quieter than this from the speakers says nothing.
const LOUD: f32 = 1e-4;

/// How loud something is without its low part. Small speakers don't play that, and rooms hum with it.
#[derive(Default)]
struct Power {
    was: [f32; 2],
    is: [f32; 2],
}

impl Power {
    fn of(&mut self, unit: &[f32]) -> f32 {
        const KEEP: f32 = 1.0 - TAU * 300.0 / RATE as f32;
        let mut sum = 0.0;
        for s in unit {
            let mut x = *s;
            for (was, is) in self.was.iter_mut().zip(&mut self.is) {
                *is = KEEP * (*is + x - *was);
                (*was, x) = (x, *is);
            }
            sum += x * x;
        }
        sum / unit.len().max(1) as f32
    }
}

pub struct Echo {
    powers: [Power; 2],
    /// The power of what the speakers played in the last windows, the newest first.
    played: VecDeque<f32>,
    /// The windows that aren't full yet, and how much is in them.
    playing: (f32, usize),
    hearing: (f32, usize),
    /// How loud the speakers get.
    top: f32,
    /// What the microphone hears when nobody talks and nothing plays.
    hiss: Option<f32>,
    /// The most that can come back with each delay, as a share of the power, now and in the time before.
    most: [[f32; LAGS]; 2],
    loud: u32,
    /// How often in a row it looked like something might come back with this delay.
    doubts: [u32; LAGS],
    none: bool,
}

impl Default for Echo {
    fn default() -> Self {
        Self {
            powers: Default::default(),
            played: VecDeque::from([0.0; LAGS + 2]),
            playing: (0.0, 0),
            hearing: (0.0, 0),
            top: 0.0,
            hiss: None,
            most: [[f32::MAX; LAGS]; 2],
            loud: 0,
            doubts: [0; LAGS],
            none: false,
        }
    }
}

impl Echo {
    /// It is certain that nothing of what the speakers play comes back.
    pub fn is_none(&self) -> bool {
        self.none
    }

    /// Something else plays from now on, so what was found out doesn't hold any more.
    pub fn start_over(&mut self) {
        *self = Self { hiss: self.hiss, ..Self::default() };
    }

    /// The speakers play a unit.
    pub fn plays(&mut self, unit: &[f32]) {
        self.playing.0 += self.powers[0].of(unit);
        self.playing.1 += 1;
    }

    /// The microphone hears a unit.
    pub fn hears(&mut self, unit: &[f32]) {
        self.hearing.0 += self.powers[1].of(unit);
        self.hearing.1 += 1;
        if self.hearing.1 < WINDOW {
            return;
        }
        let heard = std::mem::take(&mut self.hearing).0 / WINDOW as f32;
        // The two don't run in step, so this one can have a unit more or less.
        let (sum, n) = std::mem::take(&mut self.playing);
        self.played.pop_back();
        self.played.push_front(sum / n.max(1) as f32);
        self.look(heard);
    }

    fn look(&mut self, heard: f32) {
        // The two aren't in step to the millisecond, so what counts has to be there for a window before and after, too.
        let steady: [f32; LAGS] =
            std::array::from_fn(|i| self.played.range(i..i + 3).copied().fold(f32::MAX, f32::min));
        self.top = steady[0].max(self.top * 0.9998);
        if self.played.iter().all(|p| *p <= self.top * 0.001) {
            // It may get louder around here, but only slowly, so that a voice doesn't count.
            self.hiss = Some(self.hiss.map_or(heard, |h| heard.min(h * 1.001)).max(HISS));
        }
        let Some(hiss) = self.hiss else { return };
        if self.top < LOUD {
            return;
        }
        for (most, p) in self.most[0].iter_mut().zip(&steady) {
            if *p >= (self.top * 0.05).max(LOUD) {
                *most = most.min((heard - hiss).max(hiss * 0.3) / p);
            }
        }
        self.loud += u32::from(steady[0] >= (self.top * 0.05).max(LOUD));
        // How loud it could come back at worst, compared with the hiss.
        let worst = |most: f32| most * self.top / hiss;
        let [now, before] = &self.most;
        if now.iter().zip(before).all(|(a, b)| worst(a.min(*b)) <= 2.0) {
            self.none = true;
        }
        if self.loud < LOOK {
            return;
        }
        for (n, most) in self.doubts.iter_mut().zip(now) {
            *n = if worst(*most) > 40.0 { *n + 1 } else { 0 };
        }
        // Someone who never stops to breathe looks like an echo for a while, but not with every delay.
        if self.doubts.iter().filter(|n| **n >= 2).count() >= LAGS / 2 || self.doubts.iter().any(|n| *n >= 4) {
            (self.none, self.doubts) = (false, [0; LAGS]);
        }
        self.most = [[f32::MAX; LAGS], self.most[0]];
        self.loud = 0;
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::codec::UNIT;

    /// Something with the ups and downs of a voice: syllables, stops between them, and pauses to breathe.
    pub fn talk(seed: u32, units: usize) -> Vec<f32> {
        let mut x = seed;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as f32 / u32::MAX as f32
        };
        let mut out: Vec<f32> = vec![];
        let mut said = 0;
        while out.len() < units * UNIT {
            let (n, loud) = (4800 + (next() * 7200.0) as usize, 0.1 + next() * 0.4);
            for i in 0..n {
                let bow = (std::f32::consts::PI * i as f32 / n as f32).sin().sqrt();
                out.push((next() - 0.5) * loud * bow);
            }
            said += 1;
            let pause = if said % 12 == 0 { 24_000.0 } else { 1500.0 + next() * 4000.0 };
            out.extend(std::iter::repeat_n(0.0, pause as usize));
        }
        out.truncate(units * UNIT);
        out
    }

    /// Goes through a minute with this much of an echo from a moment on, and says when there was certainly none.
    fn minute(voice: bool, share: f32, from: usize) -> Vec<bool> {
        const LATE: usize = 60 * RATE as usize / 1000;
        let (far, near, hiss) = (talk(7, 6000), talk(99, 6000), talk(3, 6000));
        let mut e = Echo::default();
        let mut held = 0;
        (0..6000)
            .map(|i| {
                // The speakers get their sound in fits and starts.
                held += 1;
                if !matches!(i % 23, 3 | 7 | 8 | 15) {
                    for j in i + 1 - held..=i {
                        let quiet = j < 100;
                        let unit: Vec<f32> =
                            far[j * UNIT..(j + 1) * UNIT].iter().map(|s| if quiet { 0.0 } else { *s }).collect();
                        e.plays(&unit);
                    }
                    held = 0;
                }
                let hears = |k: usize| {
                    let echo = if i >= from && k >= LATE + 100 * UNIT { far[k - LATE] * share } else { 0.0 };
                    let own = if voice && i >= 200 { near[k] } else { 0.0 };
                    own + echo + (hiss[(k * 7) % hiss.len()] + hiss[(k * 3) % hiss.len()]) * 0.001
                };
                e.hears(&(i * UNIT..(i + 1) * UNIT).map(hears).collect::<Vec<_>>());
                e.is_none()
            })
            .collect()
    }

    #[test]
    fn a_headset_is_noticed_and_stays_noticed() {
        for voice in [false, true] {
            let got = minute(voice, 0.0, 0);
            let first = got.iter().position(|n| *n).expect("nothing comes back");
            assert!(first < 1000, "it took {first} units");
            assert!(got[first..].iter().all(|n| *n));
        }
    }

    #[test]
    fn speakers_are_never_taken_for_a_headset() {
        for voice in [false, true] {
            for share in [0.03, 0.3, 1.0] {
                assert!(minute(voice, share, 0).iter().all(|n| !n), "{share} {voice}");
            }
        }
    }

    #[test]
    fn a_headset_that_is_pulled_out_is_noticed() {
        for voice in [false, true] {
            let got = minute(voice, 0.3, 2000);
            assert!(got[1999]);
            let end = got.iter().rposition(|n| *n).unwrap();
            assert!(end < 3500, "it took {} units", end - 2000);
        }
    }
}
