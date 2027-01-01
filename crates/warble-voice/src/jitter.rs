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
/// What was heard right before the first word goes out together with it. This many units at the most are late for no other
/// reason, and come this close together, in milliseconds.
const OPENING: u32 = 3;
const TOGETHER: f64 = 5.0;
/// How long nothing may be missing until it isn't expected any more, in milliseconds.
const CLEAN: f64 = 20_000.0;
/// How much longer than it has to a sound may wait before a part of a unit is left out, in milliseconds.
const SPARE: f64 = 2.0;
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
    /// How late the slowest of them was, compared with the quickest.
    slowest: f64,
    /// When they last began to talk: the first unit of it, and the time and the unit after the last packet of the opening.
    opening: Option<(u32, f64, u32)>,
    /// Units in a row for which there was nothing.
    empty: u32,
    ended: bool,
    /// Whether the newest packet that came says that silence follows.
    over: bool,
    level: Level,
    /// The unit after the newest one that came, and when one was last skipped before it.
    newest: u32,
    skipped: f64,
    health: Health,
    loud: f32,
    /// How many samples the speakers take right now.
    want: usize,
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
            slowest: 0.0,
            opening: None,
            empty: 0,
            ended: true,
            over: true,
            level: Level::Full,
            newest: 0,
            skipped: f64::NEG_INFINITY,
            health: Health::default(),
            loud: 0.0,
            want: 0,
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
            self.over = true;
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
        match self.opening {
            Some((first, last, then)) if seq == then && seq <= first + OPENING && now - last < TOGETHER => {
                // The one before had to wait for the first word, which says nothing about the line.
                self.transit.pop_back();
                self.opening = Some((first, now, seq + units as u32));
            }
            _ => self.opening = (self.over && seq >= self.newest).then_some((seq, now, seq + units as u32)),
        }
        if seq >= self.newest {
            self.over = head & END != 0;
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
        let slow = all[(all.len() - 1) * 985 / 1000];
        self.slowest = all[all.len() - 1] - self.base;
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
        self.want = out.len();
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
                let whole = self.dec.decode(&q.data, &mut fresh).is_ok();
                self.go_on(q.units, q.end);
                if whole {
                    let most = self.too_much(now, fresh.len(), 0.0);
                    squeeze(&mut fresh, most.min(UNIT), 0.5);
                }
            } else {
                // Less than a unit can go as well, but only what even the slowest packet wouldn't have needed.
                let most = self.too_much(now, fresh.len(), (self.slowest - self.wait).max(0.0));
                squeeze(&mut fresh, most, 0.8);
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

    /// How many samples of each side can go when `fresh` follows what is decoded already. The speakers take a lot at once,
    /// so they need the next unit when they begin to take, not when it is heard. It has to have come by then, also if it
    /// takes `longer` than most.
    fn too_much(&self, now: f64, fresh: usize, longer: f64) -> usize {
        let Some(next) = self.next else { return 0 };
        let want = (self.want / STEREO).max(1);
        let began = now - (self.pcm.len() / STEREO) as f64 / 48.0;
        let until = (self.due(next) + longer + SPARE - began) * 48.0;
        let takes = (until / want as f64).ceil().max(1.0) as usize;
        ((self.pcm.len() + fresh) / STEREO).saturating_sub(takes * want)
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

/// Leaves out one wave of a voice, where it repeats itself the most. It is never longer than `most` samples,
/// and nothing happens if no wave is at least this much like the next, from 0 to 1.
fn squeeze(pcm: &mut Vec<f32>, most: usize, same: f32) {
    let frames = pcm.len() / STEREO;
    const FADE: usize = 240;
    const LEAST: usize = 120;
    let lags = LEAST..most.min(UNIT).min(frames.saturating_sub(FADE));
    if lags.is_empty() {
        return;
    }
    let mono: Vec<f32> = pcm.chunks_exact(STEREO).map(|c| c[0] + c[1]).collect();
    let power = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
    let start = power(&mono[..FADE]);
    let alike = |lag: usize| {
        let there = &mono[lag..lag + FADE];
        let sum: f32 = mono[..FADE].iter().zip(there).map(|(a, b)| a * b).sum();
        sum / (start * power(there)).sqrt().max(1e-9)
    };
    let rough = lags.clone().step_by(4).max_by(|a, b| alike(*a).total_cmp(&alike(*b))).unwrap_or(lags.start);
    let near = rough.saturating_sub(3).max(lags.start)..(rough + 4).min(lags.end);
    let lag = near.max_by(|a, b| alike(*a).total_cmp(&alike(*b))).unwrap_or(rough);
    let quiet = start < FADE as f32 * 1e-5;
    if !quiet && alike(lag) < same {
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

    /// Words of half a second over a good line, each with three units from before it that come all at once. The speakers
    /// take this many bits of 2.5 ms together. Says how late it was heard in the middle of the words, sorted, how many
    /// times something had to be made up, and how long the sound waits at the end.
    fn words(bits: u32) -> (Vec<f64>, u32, f64) {
        let pcm = hum(4000, 1);
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let mut b = Incoming::new().unwrap();
        let (mut behind, mut made_up, mut held, mut way) = (vec![], 0, vec![], VecDeque::new());
        for (i, c) in pcm.chunks(UNIT).enumerate() {
            let (i, at) = (i as u32, i % 100);
            let now = f64::from(i) * 10.0 + 20.0;
            if at < 50 {
                let mut p = vec![wrap(Level::Full, at == 49)];
                e.encode(c, &mut p).unwrap();
                held.push((i, p));
            }
            if at >= 3 {
                // No line is quite even, so a packet comes now before the speakers ask and now after.
                way.extend(held.drain(..).map(|(n, p)| (now + f64::from(i * 7 % 10) * 0.1, n, p)));
            }
            for j in (0..4).filter(|j| j % bits == 0) {
                let now = now + 0.5 + f64::from(j) * 2.5;
                while let Some((at, n, p)) = way.pop_front_if(|w| w.0 <= now) {
                    b.put(n, &p, at);
                }
                let mut out = vec![0.0; 240 * bits as usize];
                let on = b.take(&mut out, now);
                made_up += u32::from(b.empty > 0);
                if on
                    && (30..45).contains(&at)
                    && let Some(n) = b.next
                {
                    behind.push(now - 20.0 - f64::from(n) * 10.0 + (b.pcm.len() + out.len()) as f64 / 96.0);
                }
            }
        }
        behind.sort_by(f64::total_cmp);
        (behind, made_up, b.wait())
    }

    #[test]
    fn what_was_held_back_for_the_first_word_is_not_late() {
        // The mixer takes 2.5 ms at a time, but it has to work with a whole unit as well.
        for (bits, most) in [(1, 8.5), (4, 13.0)] {
            let (behind, made_up, wait) = words(bits);
            assert!(wait <= 3.0, "{wait} ms");
            let late = behind[behind.len() * 9 / 10];
            println!("{bits} bits: {late} ms, {made_up} made up");
            assert!(behind.len() > 500 && late < most, "{late} ms with {bits} bits");
            assert_eq!(made_up, 0, "with {bits} bits");
        }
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
}
