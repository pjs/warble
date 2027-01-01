// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What one person sends, put back in order and into an even flow.
//!
//! Every packet says at which time it belongs, so the buffer knows how late each one is compared with the quickest. It
//! waits only as long as nearly all of them need. If it waited longer than it has to, it leaves out single waves of the
//! voice until it has caught up, which nobody hears.

use std::collections::{BTreeMap, VecDeque};

use crate::codec::{Decoder, Level, UNIT};

/// The first byte of what travels: whether the speaker stops after this packet, and how good it is.
const END: u8 = 1;
/// How many arrivals the wait is worked out from, about four seconds of talking.
const SAMPLES: usize = 400;
/// Nobody waits longer than this for a late packet, in milliseconds.
const MOST: f64 = 250.0;
/// How long nothing may be missing until it isn't expected any more, in milliseconds.
const CLEAN: f64 = 20_000.0;
const STEREO: usize = 2;

/// Puts the byte in front that every packet starts with.
pub fn wrap(level: Level, end: bool) -> u8 {
    (u8::from(end) * END) | ((level as u8) << 1)
}

/// Whether a packet says that silence follows.
pub fn ends(packet: &[u8]) -> bool {
    packet.first().is_some_and(|b| b & END != 0)
}

struct Packet {
    data: Vec<u8>,
    units: u32,
    end: bool,
}

/// How a sound has been arriving, for whoever sends it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Health {
    /// Units that came.
    pub came: u32,
    /// Units that never did, or came too late.
    pub lost: u32,
}

pub struct Incoming {
    dec: Decoder,
    early: BTreeMap<u32, Packet>,
    /// The unit that is played next, or nothing while they are silent.
    next: Option<u32>,
    /// Decoded, but not played yet.
    pcm: VecDeque<f32>,
    /// How many milliseconds after its own time each packet came.
    transit: VecDeque<f64>,
    base: f64,
    wait: f64,
    /// Units in a row for which there was nothing.
    empty: u32,
    ended: bool,
    level: Level,
    /// The unit after the newest one that came, and when one was last skipped before it.
    newest: u32,
    skipped: f64,
    health: Health,
    loud: f32,
}

impl Incoming {
    pub fn new() -> Option<Self> {
        Some(Self {
            dec: Decoder::new().ok()?,
            early: BTreeMap::new(),
            next: None,
            pcm: VecDeque::new(),
            transit: VecDeque::new(),
            base: 0.0,
            wait: 0.0,
            empty: 0,
            ended: true,
            level: Level::Full,
            newest: 0,
            skipped: f64::NEG_INFINITY,
            health: Health::default(),
            loud: 0.0,
        })
    }

    /// Takes a packet that came at `now`, in milliseconds.
    pub fn put(&mut self, seq: u32, data: &[u8], now: f64) {
        let Some((head, data)) = data.split_first() else { return };
        let Some(units) = Decoder::units(data) else { return };
        // Nobody talks long enough to get to the last numbers, and there has to be one after each.
        if seq > u32::MAX / 2 {
            return;
        }
        // Someone who starts over after a long time, or with a new device, counts from the beginning.
        let late = now - f64::from(seq) * 10.0;
        if self.transit.back().is_some_and(|t| (t - late).abs() > 5000.0) {
            self.transit.clear();
            self.early.clear();
            self.next = None;
            self.newest = 0;
        }
        if self.next.is_some_and(|n| seq < n) {
            return;
        }
        self.level = match (head >> 1) & 3 {
            0 => Level::Full,
            1 => Level::Protected,
            _ => Level::Light,
        };
        if self.next.is_some() && seq > self.newest {
            self.skipped = now;
        }
        self.newest = self.newest.max(seq + units as u32);
        self.transit.push_back(late);
        if self.transit.len() > SAMPLES {
            self.transit.pop_front();
        }
        self.measure(now);
        self.health.came += units as u32;
        let p = Packet { data: data.to_vec(), units: units as u32, end: head & END != 0 };
        self.early.insert(seq, p);
        while self.early.len() > 300 {
            self.early.pop_first();
        }
    }

    fn measure(&mut self, now: f64) {
        let mut all: Vec<f64> = self.transit.iter().copied().collect();
        all.sort_by(f64::total_cmp);
        self.base = all[0];
        let slow = all[(all.len() - 1) * 97 / 100];
        // Repair data comes with the packets after, so there has to be time for one of those. The small ones also go over
        // relays, where nothing gets lost and there is nothing to wait for.
        let repair = match self.level {
            Level::Full => 0.0,
            Level::Protected => 10.0,
            Level::Light if now - self.skipped > CLEAN => 0.0,
            Level::Light => 40.0,
        };
        self.wait = (slow - self.base + repair).clamp(2.0, MOST);
    }

    /// How long a sound waits here, in milliseconds.
    pub fn wait(&self) -> f64 {
        self.wait
    }

    /// What came and what got lost since the last time someone asked.
    pub fn health(&mut self) -> Health {
        std::mem::take(&mut self.health)
    }

    /// How loud they are right now, from 0 to 1.
    pub fn loud(&self) -> f32 {
        self.loud
    }

    /// Whether there is something to hear, now or in a moment.
    pub fn is_live(&self) -> bool {
        self.next.is_some() || !self.early.is_empty() || !self.pcm.is_empty()
    }

    /// Fills `out` with stereo sound for the time `now`. Gives `false` if it is silent.
    pub fn take(&mut self, out: &mut [f32], now: f64) -> bool {
        while self.pcm.len() < out.len() {
            if !self.step(now + self.pcm.len() as f64 / (STEREO * 48) as f64) {
                break;
            }
        }
        let n = self.pcm.len().min(out.len());
        for (o, s) in out.iter_mut().zip(self.pcm.drain(..n)) {
            *o = s;
        }
        out[n..].fill(0.0);
        let peak = out[..n].iter().fold(0f32, |m, s| m.max(s.abs()));
        self.loud = peak.max(self.loud * 0.9);
        if n == 0 {
            self.loud = 0.0;
        }
        n > 0
    }

    /// When a unit should be heard.
    fn due(&self, seq: u32) -> f64 {
        self.base + f64::from(seq) * 10.0 + self.wait
    }

    /// Makes the next bit of sound. Gives `false` if there is nothing to make.
    fn step(&mut self, now: f64) -> bool {
        let next = match self.next {
            Some(n) => n,
            None => {
                let Some(first) = self.early.keys().next().copied() else { return false };
                if now < self.due(first) {
                    return false;
                }
                (self.ended, self.empty) = (false, 0);
                self.next = Some(first);
                first
            }
        };
        while let Some(e) = self.early.first_entry() {
            if *e.key() >= next {
                break;
            }
            e.remove();
        }
        let mut fresh = vec![];
        if let Some(p) = self.early.remove(&next) {
            if self.dec.decode(&p.data, &mut fresh).is_err() {
                fresh.resize(p.units as usize * UNIT * STEREO, 0.0);
            }
            self.go_on(p.units, p.end);
            // The sound has waited longer than it needs to.
            let ahead = now - self.due(next);
            if ahead > 12.0
                && let Some(q) = self.next.and_then(|n| self.early.remove(&n))
            {
                if self.dec.decode(&q.data, &mut fresh).is_ok() {
                    squeeze(&mut fresh);
                }
                self.go_on(q.units, q.end);
            }
        } else if self.ended {
            self.next = None;
            return self.step(now);
        } else {
            return self.fill_gap(next);
        }
        self.pcm.extend(fresh);
        true
    }

    fn go_on(&mut self, units: u32, end: bool) {
        self.next = self.next.map(|n| n + units);
        self.empty = 0;
        self.ended = end;
    }

    /// A packet is missing.
    fn fill_gap(&mut self, next: u32) -> bool {
        let mut fresh = vec![];
        let later = self.early.iter().next().map(|(s, p)| (*s - next, p.units, p.data.clone()));
        let (mut units, mut lost) = (1, true);
        match later {
            Some((gap, own, data)) if gap == own && self.dec.before(&data, &mut fresh).unwrap_or(false) => units = own,
            Some((gap, _, data)) => {
                if self.dec.read_repair(&data) >= gap as usize {
                    let _ = self.dec.repair(gap as usize, &mut fresh);
                } else if gap > 30 {
                    // Too much is gone to make it up.
                    self.next = Some(next + gap);
                    self.health.lost += gap;
                    return true;
                }
            }
            None => {
                // It may only be late. If it is, everything after it waits a little longer.
                (units, lost) = (0, false);
                self.empty += 1;
                if self.empty > 12 {
                    self.next = None;
                    self.ended = true;
                    return false;
                }
            }
        }
        if fresh.is_empty() && self.dec.conceal(&mut fresh).is_err() {
            fresh.resize(UNIT * STEREO, 0.0);
        }
        if lost {
            self.health.lost += units;
        }
        self.next = Some(next + units);
        self.pcm.extend(fresh);
        true
    }
}

/// Leaves out one wave of a voice, where it repeats itself the most.
fn squeeze(pcm: &mut Vec<f32>) {
    let frames = pcm.len() / STEREO;
    const FADE: usize = 240;
    const LAGS: std::ops::Range<usize> = 120..UNIT;
    if frames < LAGS.end + FADE {
        return;
    }
    let mono: Vec<f32> = pcm.chunks_exact(STEREO).map(|c| c[0] + c[1]).collect();
    let power = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
    let start = power(&mono[..FADE]);
    let alike = |lag: usize| {
        let there = &mono[lag..lag + FADE];
        let same: f32 = mono[..FADE].iter().zip(there).map(|(a, b)| a * b).sum();
        same / (start * power(there)).sqrt().max(1e-9)
    };
    let rough = LAGS.step_by(4).max_by(|a, b| alike(*a).total_cmp(&alike(*b))).unwrap_or(LAGS.start);
    let near = rough.saturating_sub(3).max(LAGS.start)..(rough + 4).min(LAGS.end);
    let lag = near.max_by(|a, b| alike(*a).total_cmp(&alike(*b))).unwrap_or(rough);
    let quiet = start < FADE as f32 * 1e-5;
    if !quiet && alike(lag) < 0.5 {
        return;
    }
    for i in 0..FADE {
        let f = i as f32 / FADE as f32;
        for c in 0..STEREO {
            pcm[i * STEREO + c] = pcm[i * STEREO + c] * (1.0 - f) + pcm[(i + lag) * STEREO + c] * f;
        }
    }
    pcm.drain(FADE * STEREO..(FADE + lag) * STEREO);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::tests::{hum, power};
    use crate::codec::{Encoder, Sort};

    /// A few random numbers that are the same every time.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as f64 / (1u64 << 31) as f64
        }
    }

    struct Run {
        heard: Vec<f32>,
        lost: u32,
        /// How long after it was said the last thing was heard.
        delay: f64,
    }

    /// Sends ten seconds of talking over a line that is late by up to `jitter` ms and loses this share of the packets.
    fn call(level: Level, jitter: f64, loss: f64) -> Run {
        let pcm = hum(1000, 1);
        let mut e = Encoder::new(level, Sort::Speech, 1, 128).unwrap();
        let mut dice = Dice(7);
        let mut sent = vec![];
        let step = level.units() as u32;
        let all = 1000 / step;
        for (i, c) in pcm.chunks(e.takes()).enumerate() {
            let i = i as u32;
            let mut p = vec![wrap(level, i + 1 == all)];
            e.encode(c, &mut p).unwrap();
            if dice.roll() >= loss || i + 1 == all {
                let ready = f64::from((i + 1) * step) * 10.0;
                sent.push((ready + 30.0 + dice.roll() * jitter, 1000 + i * step, p));
            }
        }
        sent.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut sent = sent.into_iter().peekable();
        let mut b = Incoming::new().unwrap();
        let (mut heard, mut end) = (vec![], 0.0);
        for i in 0..4400 {
            let now = f64::from(i) * 2.5;
            while sent.peek().is_some_and(|s| s.0 <= now) {
                let (_, seq, p) = sent.next().unwrap();
                b.put(seq, &p, now);
            }
            let mut out = [0.0; 240];
            if b.take(&mut out, now) {
                heard.extend(out);
                end = now + 2.5;
            }
        }
        Run { heard, lost: b.health().lost, delay: end - 10_000.0 }
    }

    #[test]
    fn a_clean_line_adds_almost_nothing() {
        let r = call(Level::Full, 0.0, 0.0);
        assert_eq!(r.lost, 0);
        // The line takes 30 ms, and the last packet takes 10 ms to play.
        assert!(r.delay <= 30.0 + 10.0 + 5.0, "{} ms", r.delay);
        let whole = r.heard.len() as f64 / 960.0;
        assert!((whole - 1000.0).abs() <= 1.0, "{whole} units");
        // The small packets don't wait for repair data while nothing is lost.
        let r = call(Level::Light, 0.0, 0.0);
        assert!(r.delay <= 30.0 + 40.0 + 5.0, "{} ms", r.delay);
    }

    #[test]
    fn numbers_nobody_gets_to_are_ignored() {
        let mut p = vec![wrap(Level::Full, false)];
        Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap().encode(&hum(1, 1), &mut p).unwrap();
        let mut b = Incoming::new().unwrap();
        b.put(u32::MAX, &p, 0.0);
        assert!(!b.is_live());
        b.put(5, &p, 0.0);
        assert!(b.is_live());
    }

    #[test]
    fn whoever_starts_over_is_heard_again() {
        let mut p = vec![wrap(Level::Full, false)];
        Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap().encode(&hum(1, 1), &mut p).unwrap();
        let mut b = Incoming::new().unwrap();
        b.put(5000, &p, 0.0);
        b.put(5001, &p, 10.0);
        b.next = Some(5002);
        b.early.clear();
        b.put(4990, &p, 20.0);
        assert!(b.early.is_empty(), "this one is only late");
        b.put(1, &p, 6000.0);
        assert!(b.early.contains_key(&1));
    }

    #[test]
    fn a_shaky_line_waits_as_long_as_it_must() {
        for level in crate::codec::LEVELS {
            let r = call(level, 40.0, 0.0);
            assert!(r.lost < 40, "{level:?} lost {}", r.lost);
            let packet = level.units() as f64 * 10.0;
            assert!(r.delay < 30.0 + 40.0 + packet + 15.0, "{level:?} {} ms", r.delay);
            assert!((0.5..1.4).contains(&(power(&r.heard) / power(&hum(1000, 2)))));
        }
    }

    #[test]
    fn lost_packets_are_made_up() {
        for level in [Level::Protected, Level::Light] {
            let r = call(level, 10.0, 0.2);
            assert!(r.lost > 100, "{level:?} noticed {}", r.lost);
            let whole = r.heard.len() as f64 / 960.0;
            assert!((960.0..1040.0).contains(&whole), "{level:?} {whole} units");
            let ratio = power(&r.heard) / power(&hum(1000, 2));
            assert!((0.6..1.4).contains(&ratio), "{level:?} is {ratio} as loud");
        }
    }

    /// Talks without a pause while the clocks of the two sound cards differ by so many millionths. Gives the time from the
    /// microphone to the ear in milliseconds, as it was at most in the first and in the last minute, and how many units
    /// were made up.
    fn long_call(hours: f64, apart: f64, pcm: &[f32]) -> (f64, f64, u32) {
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let sounds: Vec<Vec<u8>> = (pcm.chunks_exact(e.takes()))
            .map(|c| {
                let mut p = vec![wrap(Level::Full, false)];
                e.encode(c, &mut p).unwrap();
                p
            })
            .collect();
        let (mut b, mut dice) = (Incoming::new().unwrap(), Dice(3));
        let (mut first, mut last, mut out) = (0f64, 0f64, [0.0; 960]);
        let said = |n: u32| f64::from(n + 1) * 10.0 * (1.0 + apart / 1e6);
        let (mut n, mut comes) = (0u32, 30.0);
        let all = (hours * 360_000.0) as u32;
        for i in 0..all {
            let now = f64::from(i) * 10.0;
            while comes <= now {
                b.put(n, &sounds[n as usize % sounds.len()], now);
                n += 1;
                comes = said(n) + 20.0 + dice.roll() * 10.0;
            }
            b.take(&mut out, now);
            if let Some(next) = b.next {
                let late = now - said(next) + b.pcm.len() as f64 / 96.0;
                if (1000..6000).contains(&i) {
                    first = first.max(late);
                } else if i + 6000 > all {
                    last = last.max(late);
                }
            }
        }
        (first, last, b.health().lost)
    }

    /// Two sound cards never agree on how long a second is. After hours of it, everyone is still heard at once.
    #[test]
    #[ignore = "steady noise still falls behind"]
    fn a_long_call_stays_quick() {
        let mut dice = Dice(5);
        let noise: Vec<f32> = (0..48_000 * 5).map(|_| dice.roll() as f32 * 0.4 - 0.2).collect();
        // Chords of a few notes, each for half a second, and a drum now and then.
        let mut notes = vec![];
        let music: Vec<f32> = (0..48_000 * 5)
            .map(|i| {
                if i % 24_000 == 0 {
                    notes = (0..6).map(|_| 110.0 * 2f64.powf((dice.roll() * 48.0).floor() / 12.0)).collect();
                }
                let t = f64::from(i) / 48_000.0;
                let tones: f64 = notes.iter().map(|f| (t * f * std::f64::consts::TAU).sin() * 0.06).sum();
                (tones + (dice.roll() - 0.5) * 0.3 * (-f64::from(i % 12_000) / 1500.0).exp()) as f32
            })
            .collect();
        let hours = std::env::var("WARBLE_HOURS").ok().and_then(|h| h.parse().ok()).unwrap_or(0.5);
        for (what, pcm) in [("voice", hum(500, 1)), ("music", music), ("noise", noise)] {
            for apart in [300.0, -300.0] {
                let (first, last, lost) = long_call(hours, apart, &pcm);
                eprintln!("{what} {apart}: {first:.0} ms, then {last:.0} ms, {lost} lost");
                assert!(last < first + 40.0, "{what} with clocks {apart} apart: {first} ms, then {last} ms");
            }
        }
    }
}
