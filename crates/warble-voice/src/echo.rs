// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finds out whether the microphone hears the speakers at all.
//!
//! What takes the echo out has to guess what is echo and what is the voice. With a headset there is none, but it needs a
//! while to notice, and until then, and at times after, it swallows words that are said while someone else talks. So its
//! work is left out as soon as it is certain that nothing comes back, and before that as long as nothing points to an echo.
//!
//! Two things tell. The first is the pauses of the voice: if the speakers were loud a moment ago and the microphone hears
//! no more than its own hiss, then there is no way from the one to the other that takes this long. The second is what the
//! microphone hears: if that has the same sound in it as the speakers had a moment ago, always equally late, then it is
//! an echo, also under a voice and when it is quiet. Two voices are never alike for long.

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

use crate::codec::{RATE, UNIT};

/// Loudness is compared over this many units, 20 ms. Even a word has pauses of that length.
const WINDOW: usize = 2;
/// The delays that are looked at, in windows. Speakers without a cable can take a third of a second.
const LAGS: usize = 20;
/// No microphone is quieter than this, as a power.
const HISS: f32 = 1e-8;
/// The microphone sends nothing at all, because it is off or something shuts it between words. That is like nothing else.
const OFF: f32 = 1e-9;
/// What is quieter than this from the speakers says nothing.
const LOUD: f32 = 1e-6;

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
    /// The most that can come back with each delay, as a share of the power.
    most: [f32; LAGS],
    alike: Alike,
    /// There was an echo before, so the pauses alone don't prove that there is none.
    was: bool,
    none: bool,
    /// Something points to an echo, though it isn't certain yet.
    maybe: bool,
    /// The speakers have played something.
    plays: bool,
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
            most: [f32::MAX; LAGS],
            alike: Alike::new(),
            was: false,
            none: false,
            maybe: false,
            plays: false,
        }
    }
}

impl Echo {
    /// It is certain that nothing of what the speakers play comes back.
    pub fn is_none(&self) -> bool {
        self.none
    }

    /// What the microphone hears can stay as it is: nothing comes back, or nothing has pointed to it so far. An echo does
    /// that within a tenth of a second or two, and until it is certain that there is none, words would go missing.
    pub fn is_clean(&self) -> bool {
        self.none || self.plays && !self.was && !self.maybe
    }

    /// Something else plays from now on, so what was found out doesn't hold any more.
    pub fn start_over(&mut self) {
        *self = Self { hiss: self.hiss, ..Self::default() };
    }

    /// The speakers play a unit.
    pub fn plays(&mut self, unit: &[f32]) {
        let loud = self.powers[0].of(unit);
        self.plays |= loud > LOUD;
        self.playing.0 += loud;
        self.playing.1 += 1;
        self.alike.played.extend(unit);
    }

    /// The microphone hears a unit.
    pub fn hears(&mut self, unit: &[f32]) {
        self.alike.heard.extend(unit);
        self.alike.work();
        if self.alike.is_there() {
            (self.none, self.was) = (false, true);
            self.alike.forget();
        } else if self.alike.is_nowhere() {
            self.none = true;
        }
        self.maybe = self.alike.may_be_there(self.maybe);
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
        for (most, p) in self.most.iter_mut().zip(&steady) {
            if *p >= (self.top * 0.05).max(LOUD) {
                *most = most.min((heard - hiss).max(hiss * 0.3) / p);
            }
        }
        // How loud it could come back at worst, compared with the hiss.
        if !self.was && self.most.iter().all(|m| m * self.top / hiss <= 2.0) && self.alike.is_quiet() {
            self.none = true;
        }
    }
}

/// How much sound is compared at once, 43 ms. Half of it is new each time.
const FRAME: usize = 2048;
const STEP: usize = FRAME / 2;
/// The part of the spectrum that any speaker plays and any microphone hears, from 300 Hz to 4 kHz.
const LOW: usize = 13;
const BINS: usize = 160;
/// The way back from the spectrum has this many places, 8 samples apart.
const BACK: usize = 256;
/// The places before and after the middle that count. The next step has the others.
const SIDE: usize = 80;
const PLACES: usize = 2 * SIDE;
/// The delays, in steps. Together that is a bit more than 0.4 s.
const STEPS: usize = 20;
/// The two streams are this many samples apart at the start, because one of them may be late.
const AHEAD: usize = 2 * UNIT;
/// How far one may be ahead of the other, in samples, before they are put side by side again.
const APART: usize = 10 * UNIT;
/// How much of what was found stays with each step: a second and a half for what is there, and ten for what isn't.
const SHORT: f32 = 0.986;
const LONG: f32 = 0.998;

/// How much louder than its hiss the microphone has to hear something, so that it counts.
const REST: f32 = 8.0;
/// How alike the two are when it is clearly there, where 1 is the same.
const CLEAR: f32 = 0.25;
/// How many steps lie between two times that count, a sixth of a second.
const GAP: u32 = 8;
/// It has to count three times within a second and a half, or this share of all steps.
const TIMES: f32 = 2.6;
const SHARE: f32 = 0.04;
/// How far above chance something is that is certainly there, and that might be.
const SURE: f32 = 6.5;
const MAYBE: f32 = 5.5;

/// What was found for the delays of one step.
struct Found {
    /// How alike the two were at each place, one after the other summed up, for the short and the long time.
    sums: [[Complex32; PLACES]; 2],
    /// How often it was clearly there, and at which step the last time. One tone that both hold by chance counts once.
    hits: [f32; PLACES],
    last: [u32; PLACES],
    /// How much went into it, and what chance alone would make of that.
    count: [f32; 2],
    chance: [f32; 2],
}

/// Looks for what the speakers played in what the microphone hears.
struct Alike {
    played: VecDeque<f32>,
    heard: VecDeque<f32>,
    window: Vec<f32>,
    there: Arc<dyn Fft<f32>>,
    back: Arc<dyn Fft<f32>>,
    /// What was played in the last steps, the newest first, each frequency as strong as the others, and how loud it was.
    past: VecDeque<([Complex32; BINS], f32)>,
    /// How loud the speakers get.
    top: f32,
    /// How loud each frequency is that the microphone hears, and when nobody talks.
    now: [f32; BINS],
    hiss: Option<[f32; BINS]>,
    steps: u32,
    found: Vec<Found>,
}

/// Each frequency with its neighbours, so that the notes of a voice stand out no more than they do.
fn smooth(x: &[Complex32; BINS]) -> [f32; BINS] {
    let p = x.map(|c| c.norm_sqr());
    std::array::from_fn(|i| {
        let near = &p[i.saturating_sub(3)..(i + 4).min(BINS)];
        near.iter().sum::<f32>() / near.len() as f32
    })
}

impl Alike {
    fn new() -> Self {
        let window = (0..FRAME).map(|i| 0.5 - 0.5 * (TAU * i as f32 / FRAME as f32).cos()).collect();
        let nothing = || Found {
            sums: [[Complex32::ZERO; PLACES]; 2],
            hits: [0.0; PLACES],
            last: [0; PLACES],
            count: [0.0; 2],
            chance: [0.0; 2],
        };
        let mut plan = FftPlanner::new();
        Self {
            played: VecDeque::from([0.0; AHEAD]),
            heard: VecDeque::new(),
            window,
            there: plan.plan_fft_forward(FRAME),
            back: plan.plan_fft_inverse(BACK),
            past: VecDeque::from([([Complex32::ZERO; BINS], 0.0); STEPS]),
            top: 0.0,
            now: [0.0; BINS],
            hiss: None,
            steps: GAP,
            found: (0..STEPS).map(|_| nothing()).collect(),
        }
    }

    /// What was found doesn't count any more.
    fn forget(&mut self) {
        for f in &mut self.found {
            f.sums = [[Complex32::ZERO; PLACES]; 2];
            (f.hits, f.count, f.chance) = ([0.0; PLACES], [0.0; 2], [0.0; 2]);
        }
    }

    fn work(&mut self) {
        // Nothing came to the speakers for a while, or the microphone stood still.
        if self.heard.len() > self.played.len() + APART {
            self.played.resize(self.heard.len(), 0.0);
        }
        if self.played.len() > self.heard.len() + APART + AHEAD {
            self.played.drain(..self.played.len() - self.heard.len() - AHEAD);
        }
        while self.played.len() >= FRAME && self.heard.len() >= FRAME {
            self.step();
            self.played.drain(..STEP);
            self.heard.drain(..STEP);
        }
    }

    fn spectrum(&self, sound: &VecDeque<f32>) -> ([Complex32; BINS], f32) {
        let mut x: Vec<Complex32> = sound.iter().zip(&self.window).map(|(s, w)| (s * w).into()).collect();
        self.there.process(&mut x);
        let part: [Complex32; BINS] = std::array::from_fn(|i| x[LOW + i]);
        // As a power of the sound, as if all of it was in this part.
        let loud = part.iter().map(|c| c.norm_sqr()).sum::<f32>() * 2.0 / (0.375 * (FRAME * FRAME) as f32);
        (part, loud)
    }

    fn step(&mut self) {
        self.steps += 1;
        let (mut x, loud) = self.spectrum(&self.played);
        self.top = loud.max(self.top * 0.9995);
        let p = smooth(&x);
        let least = p.iter().copied().fold(0.0, f32::max) * 1e-3;
        x.iter_mut().zip(p).for_each(|(x, p)| *x /= (p + least).sqrt().max(1e-12));
        self.past.pop_back();
        self.past.push_front((x, loud));

        let (mut y, heard) = self.spectrum(&self.heard);
        if heard < OFF {
            return;
        }
        let p = smooth(&y);
        self.now.iter_mut().zip(p).for_each(|(n, p)| *n += (p - *n) * if *n == 0.0 { 1.0 } else { 0.3 });
        let hiss = self.hiss.get_or_insert(self.now);
        const LEAST: f32 = 3e-8 * 0.375 * FRAME as f32;
        for ((y, p), (h, n)) in y.iter_mut().zip(p).zip(hiss.iter_mut().zip(self.now)) {
            *h = n.min(*h * 1.003).max(LEAST);
            *y /= (p + *h * REST).sqrt();
        }
        for (f, (x, loud)) in self.found.iter_mut().zip(&self.past) {
            if *loud < (self.top * 0.01).max(LOUD) {
                continue;
            }
            let mut c = [Complex32::ZERO; BACK];
            c.iter_mut().zip(x.iter().zip(&y)).for_each(|(c, (x, y))| *c = x.conj() * y);
            self.back.process(&mut c);
            let at = |i: usize| c[(i + BACK - SIDE) % BACK] / BINS as f32;
            for (k, keep) in [SHORT, LONG].into_iter().enumerate() {
                f.sums[k].iter_mut().enumerate().for_each(|(i, s)| *s = *s * keep + at(i));
                f.count[k] = f.count[k] * keep + 1.0;
                f.chance[k] = f.chance[k] * keep * keep + 1.0 / BINS as f32;
            }
            for (i, h) in f.hits.iter_mut().enumerate() {
                let (s, c) = (f.sums[0][i], at(i));
                let hit = c.re * s.re + c.im * s.im > CLEAR * s.norm() && self.steps - f.last[i] >= GAP;
                *h = *h * SHORT + f32::from(hit);
                if hit {
                    f.last[i] = self.steps;
                }
            }
        }
    }

    /// The most that is there of any delay, where chance alone makes 1.
    fn best(f: &Found, k: usize) -> f32 {
        let most = f.sums[k].iter().map(Complex32::norm_sqr).fold(0.0, f32::max);
        (most / f.chance[k].max(1e-9)).sqrt()
    }

    /// It comes back, and louder than the hiss.
    fn is_there(&self) -> bool {
        self.found.iter().any(|f| {
            let (times, least) = ((f.count[0] * SHARE).max(TIMES), f.chance[0] * SURE * SURE);
            f.hits.iter().zip(&f.sums[0]).any(|(h, s)| *h >= times && s.norm_sqr() > least)
        })
    }

    /// It points to an echo. Once it does, that holds until it's clearly less.
    fn may_be_there(&self, was: bool) -> bool {
        let least = if was { MAYBE } else { SURE };
        self.found.iter().any(|f| Self::best(f, 0) > least)
    }

    /// Nothing has pointed to it for at least a second.
    fn is_quiet(&self) -> bool {
        self.found.iter().all(|f| f.count[0] >= 30.0 && Self::best(f, 0) < MAYBE)
    }

    /// Nothing has pointed to it for so long that there can't be any.
    fn is_nowhere(&self) -> bool {
        self.found.iter().all(|f| f.count[1] >= 120.0 && Self::best(f, 1) < MAYBE) && self.is_quiet()
    }
}

#[cfg(test)]
pub mod tests {
    use std::ops::Range;

    use super::*;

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

    /// Goes through a minute with this much of an echo from a moment on, and says when there was certainly none. The
    /// microphone may be off for a while.
    fn minute(voice: bool, share: f32, from: usize, off: Range<usize>) -> Vec<bool> {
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
                    if off.contains(&i) {
                        return 0.0;
                    }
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
            let got = minute(voice, 0.0, 0, 0..0);
            let first = got.iter().position(|n| *n).expect("nothing comes back");
            assert!(first < 1000, "it took {first} units");
            assert!(got[first..].iter().all(|n| *n));
        }
    }

    #[test]
    fn speakers_are_never_taken_for_a_headset() {
        for voice in [false, true] {
            for share in [0.01, 0.1, 1.0] {
                assert!(minute(voice, share, 0, 0..0).iter().all(|n| !n), "{share} {voice}");
            }
            // The microphone has a switch of its own.
            assert!(minute(voice, 0.05, 0, 1500..3500).iter().all(|n| !n), "{voice}");
        }
    }

    #[test]
    fn a_headset_that_is_pulled_out_is_noticed() {
        for voice in [false, true] {
            let got = minute(voice, 0.3, 2000, 0..0);
            assert!(got[1999]);
            let end = got.iter().rposition(|n| *n).unwrap();
            assert!(end < 2300, "it took {} units", end - 2000);
        }
    }
}
