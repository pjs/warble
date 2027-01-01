// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeps lines short of the point where everything on them is late.
//!
//! Most lines hold on to what they can't send at once, some of them for seconds. The usual way to share a line only slows
//! down when something is lost, so a file, or the keys of a room, would fill it up to the brim, and every voice would have
//! to queue behind that. So this also slows down when answers take a good deal longer than they could. What waits then
//! waits in this program, where voices go first.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::RttEstimator;
use noq::congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig};

/// How long something may wait on the line.
const QUEUE: Duration = Duration::from_millis(120);
/// This many bytes may always be on their way, and at least what a voice needs each second.
const LEAST: u64 = 4 * 1200;
const VOICE: f64 = 16_000.0;
/// How long the shortest time that an answer took counts. The way to the other side may have changed since.
const FRESH: Duration = Duration::from_secs(60);
/// When it is someone else who fills the line, slowing down doesn't help. Then it isn't tried again for this long.
const VAIN: Duration = Duration::from_secs(10);
/// After this long with the least there is, it tries whether more makes things any later.
const LONG: Duration = Duration::from_secs(20);

/// Makes a [`Line`] for every way to another device.
#[derive(Debug, Default)]
pub struct Short;

impl ControllerFactory for Short {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        let usual = Arc::new(CubicConfig::default()).build(now, mtu);
        Box::new(Line {
            usual,
            most: None,
            cut: now,
            round: now,
            least: None,
            short: [None; 2],
            turn: now,
            tried: None,
            rest: now,
            low: None,
            more: None,
        })
    }
}

#[derive(Debug)]
struct Line {
    /// What shares the line in the usual way.
    usual: Box<dyn Controller>,
    /// How many bytes may be on their way at most, when that is less than usual.
    most: Option<u64>,
    /// When that went down the last time. Only what was sent since then tells what it did.
    cut: Instant,
    /// The shortest time that an answer took in this round, which began then.
    round: Instant,
    least: Option<Duration>,
    /// The shortest time that an answer took at all, in this stretch of time and in the one before.
    short: [Option<Duration>; 2],
    turn: Instant,
    /// How many bytes were on their way when it began to go down, and how long something waited at most since then. What
    /// was sent before still adds to that for a while.
    tried: Option<(u64, Duration)>,
    /// It doesn't go down before this.
    rest: Instant,
    /// Since when it has been at the least there is.
    low: Option<Instant>,
    /// How long something waited before it tried with twice as much, and how many rounds of that are over.
    more: Option<(Duration, u8)>,
}

impl Line {
    /// Something that was sent then has been answered now.
    fn answered(&mut self, now: Instant, sent: Instant, all_used: bool) {
        let took = now.saturating_duration_since(sent);
        if now.saturating_duration_since(self.turn) > FRESH {
            (self.short, self.turn) = ([None, self.short[0]], now);
        }
        self.short[0] = Some(self.short[0].map_or(took, |s| s.min(took)));
        if sent < self.cut {
            return;
        }
        let least = self.least.map_or(took, |l| l.min(took));
        self.least = Some(least);
        if now.saturating_duration_since(self.round) < took {
            return;
        }
        (self.round, self.least) = (now, None);
        let best = self.short.iter().flatten().min().copied().unwrap_or(least);
        let waits = least.saturating_sub(best);
        if waits <= QUEUE {
            (self.tried, self.low, self.more) = (None, None, None);
            if all_used {
                // The usual way may be about to double what is on its way, again and again, so this goes on to hold it.
                self.most = self.most.map(|m| (m + m / 8 + 1200).min(self.usual.window()));
            }
            return;
        }
        if now < self.rest {
            return;
        }
        let had = self.window();
        // It goes no further down than this, which is more when answers take long.
        let floor = LEAST.max((VOICE * least.as_secs_f64()) as u64);
        match self.more {
            // What was sent first didn't have to wait behind the rest yet, and the round after that still has some of it.
            Some((w, n)) if n < 2 => {
                self.more = Some((w, n + 1));
                return;
            }
            // Twice as much changes nothing, so it is someone else who fills the line.
            Some((w, _)) if waits < w * 3 / 2 => {
                (self.most, self.tried, self.low, self.more, self.rest) = (None, None, None, None, now + VAIN);
                return;
            }
            Some(_) => (self.low, self.more) = (None, None),
            None if had > floor + floor / 4 => self.low = None,
            None => {
                let low = *self.low.get_or_insert(now);
                if all_used && now.saturating_duration_since(low) > LONG {
                    (self.most, self.more, self.cut) = (Some(2 * had), Some((waits, 0)), now);
                    return;
                }
            }
        }
        let (at_first, waited) = self.tried.map_or((had, waits), |(h, w)| (h, w.max(waits)));
        self.tried = Some((at_first, waited));
        if had <= at_first / 4 && waits > waited * 2 / 3 {
            (self.most, self.tried, self.rest) = (None, None, now + VAIN);
            return;
        }
        let share = (best + QUEUE / 2).as_secs_f64() / least.as_secs_f64();
        self.most = Some(((had as f64 * share.max(0.5)) as u64).max(floor));
        self.cut = now;
    }
}

impl Controller for Line {
    fn on_sent(&mut self, now: Instant, bytes: u64, last: u64) {
        self.usual.on_sent(now, bytes, last);
    }

    fn on_packet_sent(&mut self, now: Instant, bytes: u16, number: u64) {
        self.usual.on_packet_sent(now, bytes, number);
    }

    fn on_cwnd_limited(&mut self) {
        self.usual.on_cwnd_limited();
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, number: u64, idle: bool, rtt: &RttEstimator) {
        self.usual.on_ack(now, sent, bytes, number, idle, rtt);
        self.answered(now, sent, !idle);
    }

    fn on_end_acks(&mut self, now: Instant, on_their_way: u64, idle: bool, last: Option<u64>) {
        self.usual.on_end_acks(now, on_their_way, idle, last);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, lasting: bool, ecn: bool, lost: u64, last: u64) {
        self.usual.on_congestion_event(now, sent, lasting, ecn, lost, last);
    }

    fn on_packet_lost(&mut self, lost: u16, number: u64, now: Instant) {
        self.usual.on_packet_lost(lost, number, now);
    }

    fn on_spurious_congestion_event(&mut self) {
        self.usual.on_spurious_congestion_event();
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.usual.on_mtu_update(mtu);
    }

    fn on_ack_frequency_update(&mut self, every: u64, most: Duration) {
        self.usual.on_ack_frequency_update(every, most);
    }

    fn window(&self) -> u64 {
        let usual = self.usual.window();
        self.most.map_or(usual, |m| m.min(usual))
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = self.usual.metrics();
        m.congestion_window = self.window();
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self { usual: self.usual.clone_box(), ..*self })
    }

    fn initial_window(&self) -> u64 {
        self.usual.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// A line that had 48,000 bytes on their way at most. The first answers took 10 ms, and then each round took so long.
    fn after(rounds: &[u32]) -> (Line, Instant) {
        let mut now = Instant::now();
        let mut usual = CubicConfig::default();
        usual.initial_window(48_000);
        let mut l = Line {
            usual: Arc::new(usual).build(now, 1200),
            most: None,
            cut: now,
            round: now,
            least: None,
            short: [None; 2],
            turn: now,
            tried: None,
            rest: now,
            low: None,
            more: None,
        };
        for took in [10, 10].iter().chain(rounds) {
            now += MS * *took;
            l.answered(now, now - MS * *took, true);
        }
        (l, now)
    }

    #[test]
    fn what_it_sent_before_still_adds_to_the_wait() {
        // At first everything gets even later. Then it helps to go down, though not at once.
        let (l, now) = after(&[330, 1000, 500, 450, 400, 400]);
        assert!(l.rest < now && l.window() < 12_000, "{l:?}");
    }

    /// A single long wait at the beginning must not hold it down for good.
    #[test]
    fn someone_else_fills_the_line_after_a_peak() {
        let mut rounds = vec![2000];
        rounds.extend([330; 80]);
        let (l, now) = after(&rounds);
        assert!(l.rest > now && l.window() == 48_000, "{l:?}");
    }

    #[test]
    fn someone_else_fills_the_line() {
        let (l, now) = after(&[400; 7]);
        assert!(l.rest > now && l.window() == 48_000, "{l:?}");
    }

    #[test]
    fn it_goes_up_slowly_after_that() {
        let (mut l, mut now) = after(&[400, 400]);
        let low = l.window();
        assert!(low < 24_000);
        let mut before = low;
        for _ in 0..40 {
            now += MS * 10;
            l.answered(now, now - MS * 10, true);
            assert!(l.window() <= before + before / 8 + 1200);
            before = l.window();
        }
        assert_eq!(before, 48_000);
        assert!(l.most.is_some());
    }
}
