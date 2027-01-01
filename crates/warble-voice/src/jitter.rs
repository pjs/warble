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
/// After so many packets that came even later, the line is slower from now on.
const SLOWER: usize = 5;
/// How long everyone waits at least, in milliseconds.
const LEAST: f64 = 2.0;
/// What was heard right before the first word goes out together with it. This many units at the most are late for no other
/// reason, and come this close together, in milliseconds.
const OPENING: u32 = 3;
const TOGETHER: f64 = 5.0;
/// How long nothing may be missing until it isn't expected any more, in milliseconds.
const CLEAN: f64 = 20_000.0;
/// How much longer than it has to a sound may wait before a part of a unit is left out, in milliseconds.
const SPARE: f64 = 1.0;
/// How many packets wait at the most, while the speakers stand still.
const MOST_EARLY: usize = 300;
/// For how many units to come it has to fit together with what the speakers take at once.
const AHEAD: u32 = 100;
/// What could have been heard so many milliseconds ago is left out, and all up to what could have been this long ago.
const OLD: f64 = 400.0;
/// How many units the line may hold up so that all of them are still heard.
const BEHIND: u32 = 100;
const OLD_ENOUGH: f64 = 10.0;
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
    /// When it came.
    at: f64,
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
    /// How many in a row came later than anybody waits.
    behind: usize,
    /// How late nearly all of them were at the most, and the slowest, compared with the quickest.
    slow: f64,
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
    /// How many samples of each side are asked for at once, when that was, and how it goes on from there.
    bit: usize,
    began: f64,
    /// When the speakers last took something, and whether they stood still until now.
    took: f64,
    stood: bool,
    turn: Turn,
}

/// The speakers take a lot at once, and right after that all of it is mixed anew, in bits. So those bits belong to
/// different times, but what is in them has to have come at the same one. This says where among them a bit is, in samples
/// of each side.
#[derive(Clone, Copy, Debug)]
pub struct Turn {
    /// How much the speakers take at once.
    pub takes: f64,
    /// How much of what they take next is mixed already. From `takes` on, a bit is only mixed after they took that.
    pub done: f64,
    /// How many milliseconds later than usual it is mixed. The next turns won't be.
    pub late: f64,
}

impl Turn {
    /// For one who asks for all of it at once.
    pub fn whole(takes: usize) -> Self {
        Self { takes: takes as f64, done: 0.0, late: 0.0 }
    }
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
            behind: 0,
            wait: 0.0,
            slow: 0.0,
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
            bit: UNIT,
            began: 0.0,
            took: 0.0,
            stood: false,
            turn: Turn::whole(UNIT),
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
                self.behind = self.behind.saturating_sub(1);
                self.opening = Some((first, now, seq + units as u32));
            }
            _ => self.opening = (self.over && seq >= self.newest).then_some((seq, now, seq + units as u32)),
        }
        if seq >= self.newest {
            self.over = head & END != 0;
        }
        self.newest = self.newest.max(seq + units as u32);
        self.transit.push_back(late);
        // No wait is long enough for these, so it's no use to compare them with how quick the line was before. Everything
        // would count as late, and would be squeezed until nothing is left to bridge the smallest delay.
        self.behind = if late - self.base > MOST && self.transit.len() > 1 { self.behind + 1 } else { 0 };
        if self.behind == SLOWER {
            self.transit.drain(..self.transit.len().saturating_sub(SLOWER));
            self.behind = 0;
        }
        if self.transit.len() > SAMPLES {
            self.transit.pop_front();
        }
        self.measure(now);
        self.health.came += units as u32;
        let p = Packet { data: data.to_vec(), units: units as u32, end: head & END != 0, at: now };
        self.early.insert(seq, p);
        if self.early.len() > MOST_EARLY {
            self.early.pop_first();
            // It has to go on with what is left. Otherwise it would make up one unit after the other for what is gone,
            // while each new packet pushes out one more.
            if let (Some(n), Some((first, _))) = (self.next, self.early.first_key_value())
                && *first > n
            {
                self.health.lost += first - n;
                self.next = Some(*first);
            }
        }
    }

    fn measure(&mut self, now: f64) {
        let mut all: Vec<f64> = self.transit.iter().copied().collect();
        all.sort_by(f64::total_cmp);
        self.base = all[0];
        self.slow = all[(all.len() - 1) * 985 / 1000] - self.base;
        self.slowest = all[all.len() - 1] - self.base;
        // Repair data comes with the packets after, so there has to be time for one of those. The small ones also go over
        // relays, where nothing gets lost and there is nothing to wait for.
        let repair = match self.level {
            Level::Full => 0.0,
            Level::Protected => 10.0,
            Level::Light if now - self.skipped > CLEAN => 0.0,
            Level::Light => 40.0,
        };
        self.wait = (self.slow + repair).clamp(LEAST, MOST);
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
        self.take_in(Turn::whole(out.len() / STEREO), out, now)
    }

    /// The same for one bit of a turn. `now` is when it is mixed, not when it is heard.
    pub fn take_in(&mut self, turn: Turn, out: &mut [f32], now: f64) -> bool {
        (self.bit, self.began, self.turn) = ((out.len() / STEREO).max(1), now - turn.late, turn);
        self.stood = now - std::mem::replace(&mut self.took, now) > OLD;
        while self.pcm.len() < out.len() {
            if !self.step() {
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
    fn step(&mut self) -> bool {
        let next = match self.next {
            Some(n) => n,
            None => {
                let Some(first) = self.early.keys().next().copied() else { return false };
                // On an even line the least wait is more than it needs, so the first word may use most of it.
                if self.needed(first, -0.75 * (LEAST - self.slow).max(0.0)) > (self.pcm.len() / STEREO) as i64 {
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
        let Some(next) = self.leave_behind(next) else {
            self.ended = true;
            return false;
        };
        let mut fresh = vec![];
        if let Some(p) = self.early.remove(&next) {
            if self.dec.decode(&p.data, &mut fresh).is_err() {
                fresh.resize(p.units as usize * UNIT * STEREO, 0.0);
            }
            self.go_on(p.units, p.end);
            // The sound has waited longer than it needs to.
            if self.too_much(fresh.len(), 0.0) >= UNIT / 2
                && let Some(q) = self.next.and_then(|n| self.early.remove(&n))
            {
                let whole = self.dec.decode(&q.data, &mut fresh).is_ok();
                self.go_on(q.units, q.end);
                if whole {
                    let most = self.too_much(fresh.len(), 0.0);
                    let same = alike(self.too_late(fresh.len(), 0.0)).min(0.5);
                    squeeze(&mut fresh, most.min(UNIT), same);
                }
            } else {
                // Less than a unit can go as well, but only what even the slowest packet wouldn't have needed.
                let most = self.too_much(fresh.len(), (self.slowest - self.wait).max(0.0));
                let same = alike(self.too_late(fresh.len(), 0.0));
                squeeze(&mut fresh, most, same);
            }
        } else if self.ended {
            self.next = None;
            return self.step();
        } else {
            return self.fill_gap(next);
        }
        self.pcm.extend(fresh);
        true
    }

    /// After the speakers stood still, nobody wants to hear all that was said meanwhile. Goes on with what is said now,
    /// or with nothing. What the line held up for a moment is heard in full and caught up, but not if it is too much: in a
    /// talk, it is worse to be seconds behind than to miss what is old.
    fn leave_behind(&mut self, next: u32) -> Option<u32> {
        if !std::mem::take(&mut self.stood) {
            let wait = (self.wait / 10.0).ceil() as u32;
            // Not the newest that ever came, because someone with another microphone counts from the beginning.
            let newest = self.early.last_key_value().map_or(next, |(seq, p)| seq + p.units);
            if newest.saturating_sub(next) <= BEHIND + wait {
                return Some(next);
            }
            let to = newest - wait - 1;
            self.early = self.early.split_off(&to);
            self.pcm.clear();
            self.next = self.early.keys().next().copied().or(Some(to));
            return self.next;
        }
        let waited = |seq: u32, p: &Packet| self.began - self.due(seq).max(p.at);
        if self.early.first_key_value().is_none_or(|(seq, p)| waited(*seq, p) < OLD) {
            return Some(next);
        }
        let now = self.early.iter().find(|(seq, p)| waited(**seq, p) <= OLD_ENOUGH).map(|(seq, _)| *seq);
        self.early = now.map_or_else(BTreeMap::new, |n| self.early.split_off(&n));
        self.pcm.clear();
        self.next = now;
        now
    }

    /// How many samples of each side can go when `fresh` follows what is decoded already, so that all that comes after is
    /// still there in time, also if it takes `longer` than most.
    fn too_much(&self, fresh: usize, longer: f64) -> usize {
        let there = (self.pcm.len() + fresh) / STEREO;
        self.too_late(fresh, longer).min(there)
    }

    /// The same, but with all that waits to be decoded.
    fn too_late(&self, fresh: usize, longer: f64) -> usize {
        let Some(next) = self.next else { return 0 };
        let there = (self.pcm.len() + fresh) / STEREO;
        (there as i64 - self.needed(next, longer + SPARE)).max(0) as usize
    }

    /// How many samples of each side have to come before the unit `next`, counted from the bit that is mixed now. Less than
    /// none means that the sound is late. It and
    /// those after it have to be here when the bit they begin in is mixed, and have `spare` milliseconds left then.
    fn needed(&self, next: u32, spare: f64) -> i64 {
        let Turn { takes, done, .. } = self.turn;
        let bit = self.bit as f64;
        let first = (self.due(next) + spare - self.began) * 48.0;
        let unit = UNIT as f64;
        let before = (0..AHEAD).map(|k| {
            let k = f64::from(k) * unit;
            let turns = ((first + k) / takes).ceil();
            ((turns * takes - done) / bit).ceil() * bit - k
        });
        before.fold(f64::MIN, f64::max) as i64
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

/// How much two waves have to be alike, from 0 to 1, so that one can go when the sound is `late` by so many
/// samples. Noise never repeats
/// itself, so the later it is, the less matters that.
fn alike(late: usize) -> f32 {
    (1.0 - late as f32 / (4 * UNIT) as f32).clamp(0.0, 0.8)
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
    use crate::card::{Beat, Takes};
    use crate::codec::tests::{hum, power};
    use crate::codec::{Encoder, RATE, Sort};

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
    fn voices_come_back_after_the_speakers_stood_still() {
        let pcm = hum(100, 1);
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let mut packets = vec![];
        for c in pcm.chunks(UNIT) {
            let mut p = vec![wrap(Level::Full, false)];
            e.encode(c, &mut p).unwrap();
            packets.push(p);
        }
        for still in [100, 290, 301, 305, 320, 329, 331, 1000] {
            let mut b = Incoming::new().unwrap();
            let mut heard = vec![];
            // Someone talks all the time, without a single pause.
            for i in 0..3000 {
                let now = f64::from(i) * 10.0;
                b.put(i, &packets[i as usize % 100], now);
                let mut out = [0.0; UNIT * 2];
                if !(200..200 + still).contains(&i) {
                    b.take(&mut out, now);
                }
                if i >= 2000 {
                    heard.extend(out);
                }
            }
            let r = power(&heard) / power(&hum(1000, 2));
            assert!(r > 0.5, "after {still} units, it is {r} as loud");
        }
    }

    #[test]
    fn nothing_old_is_heard_after_the_speakers_stood_still() {
        let pcm = hum(100, 1);
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let mut pack = |c: &[f32], end| {
            let mut p = vec![wrap(Level::Full, end)];
            e.encode(c, &mut p).unwrap();
            p
        };
        let packets: Vec<_> = pcm.chunks(UNIT).map(|c| pack(c, false)).collect();
        let last = pack(&pcm[..UNIT], true);
        // They talk on, or stop while the speakers stand still.
        for stops in [u32::MAX, 400] {
            let mut b = Incoming::new().unwrap();
            for i in 0..1000 {
                let now = f64::from(i) * 10.0;
                if i <= stops {
                    b.put(i, if i == stops { &last } else { &packets[i as usize % 100] }, now);
                }
                if (200..500).contains(&i) {
                    continue;
                }
                let on = b.take(&mut [0.0; UNIT * 2], now);
                if i >= 501 {
                    assert_eq!(on, stops > 1000, "at {i}");
                    let late = i - b.next.unwrap_or(i);
                    assert!(late < 5, "{late} units late at {i}");
                }
            }
        }
    }

    #[test]
    fn a_computer_that_stood_still_goes_on_with_what_is_said_now() {
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let mut p = vec![wrap(Level::Full, false)];
        e.encode(&hum(1, 1), &mut p).unwrap();
        // The system keeps all of what comes meanwhile for the app, or only the first of it.
        for (still, kept) in [(200, 200), (310, 310), (500, 500), (500, 120), (2000, 400)] {
            for (before, apart) in [(true, 1000), (false, 1000), (false, 20)] {
                let (mut b, mut waits) = (Incoming::new().unwrap(), VecDeque::new());
                let end = 600 + still;
                for i in 0..end + 1000 {
                    let now = f64::from(i) * 10.0;
                    if !(600 + kept..end).contains(&i) {
                        waits.push_back(i);
                    }
                    if (600..end).contains(&i) {
                        continue;
                    }
                    if before && i == end {
                        b.take(&mut [0.0; UNIT * 2], now);
                    }
                    // It works off the pile at once or in a few steps.
                    for n in waits.drain(..waits.len().min(apart)) {
                        b.put(n, &p, now);
                    }
                    b.take(&mut [0.0; UNIT * 2], now);
                    let most = match i.saturating_sub(end) {
                        0..40 => continue,
                        // The last of a pile that comes in steps is short enough to be heard.
                        40..600 if apart < still as usize => 100,
                        40..600 => 35,
                        _ => 5,
                    };
                    let late = i - b.next.unwrap_or(0).min(i);
                    assert!(
                        i < end || late <= most,
                        "{late} units late at {i} after {still}, {kept} kept, {apart}, {before}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_short_stop_of_the_line_is_heard_and_a_long_one_is_not() {
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let mut p = vec![wrap(Level::Full, false)];
        e.encode(&hum(1, 1), &mut p).unwrap();
        for held in [30, 50, 100, 150, 300, 1000, 3000] {
            let (mut b, mut was, mut skipped) = (Incoming::new().unwrap(), 0, 0);
            let end = 200 + held;
            for i in 0..end + 1000 {
                let now = f64::from(i) * 10.0;
                // All of it comes at once after that.
                match i {
                    _ if (200..end).contains(&i) => {}
                    _ if i == end => (200..=i).for_each(|n| b.put(n, &p, now)),
                    _ => b.put(i, &p, now),
                }
                b.take(&mut [0.0; UNIT * 2], now);
                let Some(n) = b.next else { continue };
                skipped += n.saturating_sub(was + 2);
                was = n;
                // In a talk it is worse to be late than to miss something.
                let most = match i.saturating_sub(end) {
                    0..600 if held <= 100 => 110,
                    0..600 => 30,
                    _ => 5,
                };
                assert!(i < end || i - n.min(i) <= most, "{} units late at {i} after {held}", i - n);
            }
            assert!(if held <= 100 { skipped == 0 } else { skipped < held }, "{skipped} skipped after {held}");
        }
    }

    #[test]
    fn nothing_that_is_sent_breaks_it() {
        let packets: Vec<_> = crate::codec::LEVELS
            .iter()
            .flat_map(|l| [false, true].map(|end| (l, end)))
            .map(|(level, end)| {
                let mut p = vec![wrap(*level, end)];
                let mut e = Encoder::new(*level, Sort::Speech, 1, 128).unwrap();
                e.encode(&hum(level.units(), 1), &mut p).unwrap();
                p
            })
            .collect();
        // Two openings right after one another, while the line got slower.
        let mut b = Incoming::new().unwrap();
        b.put(0, &packets[1], 0.0);
        for (i, end) in [false, false, false, true, false, false, false, true, false].into_iter().enumerate() {
            b.put(1 + i as u32, &packets[usize::from(end)], 400.0 + i as f64 * 2.0);
        }
        let mut dice = Dice(5);
        for run in 0..400 {
            let (mut b, mut now, mut seq) = (Incoming::new().unwrap(), 0.0, 0u32);
            for _ in 0..60 {
                let roll = (dice.roll() * 20.0) as u32;
                now += [0.0, 0.3, 2.0, 2.0, 10.0, 10.0, 40.0, 400.0][(dice.roll() * 8.0) as usize];
                seq = match roll {
                    0 => (dice.roll() * f64::from(u32::MAX)) as u32,
                    1 => 0,
                    2 => seq.saturating_sub((dice.roll() * 50.0) as u32),
                    3 => seq.saturating_add((dice.roll() * 400.0) as u32),
                    4 => seq,
                    _ => seq.saturating_add(1),
                };
                b.put(seq, &packets[(dice.roll() * packets.len() as f64) as usize], now);
                if run % 2 == 0 && roll % 3 > 0 {
                    b.take(&mut [0.0; 240], now);
                }
                assert!((0.0..=MOST).contains(&b.wait()));
            }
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

    /// The microphone is a little quicker than the speakers, so all the time something has to be left out.
    #[test]
    fn what_never_repeats_itself_is_not_late_either() {
        let mut dice = Dice(5);
        let noise: Vec<f32> = (0..RATE * 3).map(|_| dice.roll() as f32 * 0.4 - 0.2).collect();
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let pack = |c: &[f32]| {
            let mut p = vec![wrap(Level::Full, false)];
            e.encode(c, &mut p).unwrap();
            p
        };
        let packets: Vec<_> = noise.chunks(UNIT).map(pack).collect();
        let mut b = Incoming::new().unwrap();
        let said = |n: u32| f64::from(n) * 9.98;
        let (mut n, mut most, mut heard, mut out) = (0, 0f64, vec![], [0.0; UNIT * 2]);
        for i in 0..12_000 {
            let now = f64::from(i) * 10.0;
            while said(n) <= now {
                b.put(n, &packets[n as usize % packets.len()], said(n));
                n += 1;
            }
            b.take(&mut out, now);
            heard.extend(out);
            most = most.max(now - said(b.next.unwrap_or(0)) + b.pcm.len() as f64 / 96.0);
        }
        assert!(most < 50.0, "it came {most} ms late");
        // No dip is left where something went.
        let loud: Vec<f32> = heard[9600..].chunks(480).map(power).collect();
        let usual = loud.iter().sum::<f32>() / loud.len() as f32;
        let least = loud.iter().copied().fold(f32::MAX, f32::min);
        assert!(least > usual * 0.2, "it is {} as loud at one place", least / usual);
    }

    /// The microphone stood still, or the way to here got longer, so from then on everything comes that much later.
    #[test]
    fn what_comes_later_from_now_on_is_whole() {
        let pcm = hum(100, 1);
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let pack = |c: &[f32]| {
            let mut p = vec![wrap(Level::Full, false)];
            e.encode(c, &mut p).unwrap();
            p
        };
        let packets: Vec<_> = pcm.chunks(UNIT).map(pack).collect();
        for later in [5, 20, 40, 100, 300, 490] {
            for (shaky, phase) in [0.0, 3.0].into_iter().flat_map(|s| (0..8).map(move |p| (s, f64::from(p) * 1.3))) {
                let (mut b, mut dice, mut way) = (Incoming::new().unwrap(), Dice(3), VecDeque::new());
                let (mut made_up, mut late) = (0, 0.0);
                for i in 0..1200 + later {
                    let now = f64::from(i) * 10.0;
                    if !(500..500 + later).contains(&i) {
                        let n = if i < 500 { i } else { i - later };
                        way.push_back((now + dice.roll() * shaky, n));
                    }
                    for bit in 0..4 {
                        // The speakers take a whole unit at once.
                        let now = now + phase;
                        let turn = Turn { takes: 480.0, done: f64::from(bit) * 120.0, late: 0.0 };
                        while let Some((at, n)) = way.pop_front_if(|w| w.0 <= now) {
                            b.put(n, &packets[n as usize % 100], at);
                        }
                        let was = b.empty;
                        b.take_in(turn, &mut [0.0; 240], now);
                        if i >= 500 + later {
                            made_up += u32::from(b.empty > was);
                            late = now - f64::from(b.next.unwrap_or(0) + later) * 10.0 + b.pcm.len() as f64 / 96.0;
                        }
                    }
                }
                assert!(
                    made_up <= 5 && late < 25.0,
                    "{made_up} made up, {late} ms late, after {later} with {shaky}, {phase}"
                );
            }
        }
    }

    /// How the speakers take sound.
    struct Device {
        takes: usize,
        /// The first time it takes more.
        first: usize,
        /// Now and then it takes twice as much.
        double: bool,
        /// Now and then it is late, and the next time it isn't, so that both come close together.
        uneven: bool,
        /// Each so many times it takes nothing, and twice as much the next time. Windows does that when it asks a little
        /// before it has room.
        skips: usize,
    }

    /// Someone talks without a pause for 10 s, over a line that is uneven by up to this many milliseconds. Returns how many
    /// bits have something made up in them, and how late they are heard at the end, in milliseconds.
    fn on(d: &Device, packets: &[Vec<u8>], begin: f64, shaky: f64) -> (u32, f64) {
        let mut b = Incoming::new().unwrap();
        let (mut dice, mut takes, mut beat) = (Dice(7), Takes::new(128), Beat::new(RATE, 60));
        let mut way: Vec<_> = (0..1000u32).map(|i| (f64::from(i) * 10.0 + 100.0 + dice.roll() * shaky, i)).collect();
        way.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut way = way.into_iter().peekable();
        let (mut ready, mut taken, mut made_up, mut late) = (0usize, 0, 0, 0.0);
        for i in 0.. {
            if d.skips > 0 && i > 0 && i % d.skips == 0 {
                taken += d.takes;
                continue;
            }
            let n = match i {
                _ if d.skips > 0 && i > 1 && i % d.skips == 1 => d.takes * 2,
                0 => d.first,
                _ if d.double && i % 7 == 3 => d.takes * 2,
                _ => d.takes,
            };
            let behind = if d.uneven && dice.roll() < 0.06 { 4.0 + dice.roll() * 5.6 } else { dice.roll() * 0.3 };
            let now = begin + taken as f64 / 48.0 + behind;
            if now > 9_900.0 {
                break;
            }
            // What it takes more the first time lasts it all along.
            taken += if i == 0 || d.skips > 0 { d.takes } else { n };
            while let Some((at, seq)) = way.next_if(|w| w.0 <= now) {
                b.put(seq, &packets[seq as usize % packets.len()], at);
            }
            ready = ready.saturating_sub(n);
            let asked = takes.takes(n);
            while let Some(turn) = beat.turn(ready, asked, n, now) {
                let was = b.empty;
                b.take_in(turn, &mut [0.0; 240], now);
                made_up += u32::from(b.empty > was);
                beat.mixed(120);
                ready += 120;
                late = now - 100.0 - f64::from(b.next.unwrap_or(0)) * 10.0 + (b.pcm.len() / 2 + ready) as f64 / 48.0;
            }
        }
        (made_up, late)
    }

    #[test]
    fn nothing_is_made_up_whatever_the_speakers_take_at_once() {
        let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
        let pack = |c: &[f32]| {
            let mut p = vec![wrap(Level::Full, false)];
            e.encode(c, &mut p).unwrap();
            p
        };
        let packets: Vec<_> = hum(100, 1).chunks(UNIT).map(pack).collect();
        let plain = |takes| Device { takes, first: takes, double: false, uneven: false, skips: 0 };
        let all = [
            (plain(128), 12.0),
            (plain(441), 20.0),
            (plain(480), 17.0),
            (Device { first: 1440, uneven: true, ..plain(480) }, 20.0),
            (Device { double: true, ..plain(480) }, 35.0),
            (Device { skips: 4, ..plain(480) }, 30.0),
            (Device { skips: 4, first: 1056, ..plain(480) }, 30.0),
            (Device { skips: 37, ..plain(480) }, 30.0),
            (Device { uneven: true, ..plain(512) }, 22.0),
            (plain(960), 27.0),
            (plain(1056), 32.0),
        ];
        std::thread::scope(|s| {
            for (d, most) in &all {
                let packets = &packets;
                s.spawn(move || {
                    // How the beat of the speakers lies to the one of the packets is decided when they begin.
                    for begin in 0..7 {
                        for shaky in [0.0, 2.0] {
                            let (made_up, late) = on(d, packets, 1.05 + f64::from(begin) * 1.5, shaky);
                            let Device { takes, first, double, uneven, skips } = d;
                            let what =
                                format!("{takes}, {first} first, double {double}, uneven {uneven}, skips {skips}, {begin}, {shaky}");
                            // Before a line is known to be uneven, one unit may come too late. And when more has to be kept ready
                            // all of a sudden, that much is missing once.
                            assert!(made_up <= u32::from(shaky > 0.0) + u32::from(d.skips > 7), "{made_up} made up with {what}");
                            assert!(late < *most, "{late} ms with {what}");
                        }
                    }
                });
            }
        });
    }
}
