// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Fills lines without making everything on them late.
//!
//! Most lines hold on to what they can't send at once, some of them for seconds. The usual ways to share a line fill it
//! up to the brim, so that every voice has to queue behind a file, and the oldest of them also slows down a lot for every
//! lost packet, of which a wireless line loses some all the time. So this goes by how much really arrives, and lets only
//! little wait on the line: once answers take a good deal longer than they could, it sends less. What waits then waits in
//! this program, where voices go first.
//!
//! When someone else keeps the line full all the same, holding back only means that they get everything. Then this shares
//! the line in the usual way for a while, unless this device is in a call.

use std::any::Any;
use std::iter::once;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use iroh::endpoint::RttEstimator;
use noq::congestion::{Bbr3Config, Controller, ControllerFactory, ControllerMetrics, CubicConfig};

/// This much may always be on its way, or nobody would notice when a line gets better.
const LEAST: u64 = 4 * 1200;
/// A few packets.
const FEW: u64 = 3 * 1200;
/// This much may always go out, in bytes each second. It is enough for a voice, which holding back wouldn't bring any sooner.
const VOICE: u64 = 12_000;
/// Packets may always go out this fast, in bytes each second. Whoever only speaks and answers sends so little that the line
/// seems to take no more than that, and then every answer and every voice would have to wait for the one before. On a line
/// that takes less, it is enough that only little may be on its way.
const EASY: u64 = 125_000;
/// How long something may wait on the line.
const QUEUE: Duration = Duration::from_millis(25);
/// How much longer it may be on a line where packets take now longer and now shorter by themselves.
const QUEUE_MORE: Duration = Duration::from_millis(60);
/// As long as next to nothing waits on the line, this much more may begin to wait there within a round trip.
const TRIES: Duration = Duration::from_millis(8);
/// But never try with more than this part on top of what the line seems to take.
const TRIES_MOST: f64 = 0.5;
/// How long the shortest time that an answer took counts, at least. Ways change, and then a short one is no measure.
const FRESH: Duration = Duration::from_secs(10);
/// After this long without more to send than the line takes, nobody knows any more how much it takes.
const REST: Duration = Duration::from_secs(1);
/// That also holds after so many round trips. On a short line they are over within moments, and then it would seem to take
/// no more than a voice needs. The next big packet would hold up all voices behind it.
const RESTS: u32 = 40;
/// A line that held something back a moment ago still does. Answers come this often, even on a slow one.
const HOLDS: Duration = Duration::from_millis(30);
/// How long the line is shared in the usual way until holding back is tried again.
const SHARED: Duration = Duration::from_secs(20);
/// A line that takes less than this, in bytes each second, needs a good while to get rid of a queue of this device's own.
const SLOW: u64 = 50_000;
/// So many looks in a row have to show a long queue before it must be someone else's.
const ROUNDS: u32 = 3;
/// A line that loses a smaller part than this isn't full, only bad.
const LOST: f32 = 0.03;

/// Makes one for each way to another device. It knows whether this device is in a call.
#[derive(Debug, Default)]
pub struct Short(pub Arc<AtomicBool>);

impl ControllerFactory for Short {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        let usual = Arc::new(Bbr3Config::default()).build(now, mtu);
        Box::new(Line::new(usual, self.0.clone(), now, mtu))
    }
}

#[derive(Debug)]
struct Line {
    /// Works out how much the line takes.
    usual: Box<dyn Controller>,
    /// No more than this may be on its way, so that little waits.
    most: Option<u64>,
    /// Shares the line with someone else who keeps it full, until then.
    shared: Option<(Box<dyn Controller>, Instant)>,
    in_call: Arc<AtomicBool>,
    /// When something last had to wait, because less may be on its way than the line has room for.
    full: Option<Instant>,
    mtu: u16,
    /// What was sent before this says nothing about what is on its way now.
    cut: Instant,
    /// When it last looked at how long answers take, and the shortest one since.
    looked: Instant,
    least: Option<Duration>,
    /// The shortest time that an answer took lately, and before that.
    short: [Option<Duration>; 2],
    turn: Instant,
    /// How much longer answers took at the last look than they could, and how much that changes from look to look.
    waits: Duration,
    shakes: Duration,
    /// How much more than the line seems to take it may try, as a part of that.
    tries: f64,
    /// The most that the line took since answers began to take too long, in bytes each second, and how many looks ago that
    /// was.
    held: (u64, u32),
    /// What the line took right after that.
    takes: u64,
    /// The longest wait since then.
    worst: Duration,
    /// Since when answers have taken about the same time although it holds back, and how long that was.
    vain: (Instant, Duration),
    /// The rate when it last took a long queue on a slow line for someone else's.
    gave: u64,
    /// When there was last more to send than the line took.
    busy: Instant,
    /// How many bytes have arrived so far, now and at the last few looks.
    arrived: u64,
    before: [(Instant, u64); 4],
    /// How many packets were sent and lost lately.
    sent: f32,
    lost: f32,
}

impl Line {
    fn new(usual: Box<dyn Controller>, in_call: Arc<AtomicBool>, now: Instant, mtu: u16) -> Self {
        Self {
            usual,
            most: None,
            shared: None,
            in_call,
            full: None,
            mtu,
            cut: now,
            looked: now,
            least: None,
            short: [None; 2],
            turn: now,
            waits: Duration::ZERO,
            shakes: Duration::ZERO,
            tries: 0.0,
            held: (0, 0),
            takes: 0,
            worst: Duration::ZERO,
            vain: (now, Duration::ZERO),
            gave: 0,
            busy: now,
            arrived: 0,
            before: [(now, 0); 4],
            sent: 0.0,
            lost: 0.0,
        }
    }

    /// An answer came to something that was sent back then, while there was more to send than may be on its way, or not.
    fn answered(&mut self, now: Instant, sent: Instant, full: bool) {
        let took = now.saturating_duration_since(sent);
        if full {
            self.busy = now;
            // Less may be on its way than the line has room for within a round trip, so what comes now piles up here.
            let best = self.short.iter().flatten().min();
            if self.rate().zip(best).is_some_and(|(rate, best)| self.window() < amount(rate, *best)) {
                self.full = Some(now);
            }
        }
        if now.saturating_duration_since(self.turn) > FRESH {
            (self.short, self.turn) = ([None, self.short[0]], now);
        }
        self.short[0] = Some(self.short[0].map_or(took, |s| s.min(took)));
        if sent < self.cut {
            return;
        }
        let least = self.least.map_or(took, |l| l.min(took));
        self.least = Some(least);
        if now.saturating_duration_since(self.looked) >= took / 4 {
            (self.looked, self.least) = (now, None);
            self.look(now, least, full);
        }
    }

    /// Works out how much may be on its way, a few times in each round trip. `least` is the shortest time that an answer
    /// took since the last look.
    fn look(&mut self, now: Instant, least: Duration, full: bool) {
        // Half of it is forgotten after four looks.
        (self.sent, self.lost) = (self.sent * 0.84, self.lost * 0.84);
        // That is about the last round trip.
        let (then, had) = self.before[0];
        let lately =
            ((self.arrived - had) as f64 / now.saturating_duration_since(then).as_secs_f64().max(0.001)) as u64;
        self.before.rotate_left(1);
        self.before[3] = (now, self.arrived);
        let best = self.short.iter().flatten().min().copied().unwrap_or(least);
        if now.saturating_duration_since(self.busy) > REST.min(best * RESTS) && !self.begins() {
            self.begin_again(now);
        }
        let waits = least.saturating_sub(best);
        let rate = self.rate();
        // Where packets take now longer and now shorter by themselves, that is no queue. What changes because more or less
        // is on its way now doesn't count.
        let own =
            rate.map_or(waits, |r| time(self.window(), if full { r.min(lately) } else { r }).saturating_sub(best));
        let shakes = waits.abs_diff(self.waits).min(waits.abs_diff(own));
        (self.shakes, self.waits) = (self.shakes * 15 / 16 + shakes / 16, waits);
        self.tries = match waits < TRIES {
            true => (TRIES.as_secs_f64() / least.as_secs_f64().max(0.001)).min(TRIES_MOST),
            false => 0.0,
        };
        let queue = QUEUE + (self.shakes * 4).min(QUEUE_MORE);
        if self.shared.as_ref().is_some_and(|(_, until)| now < *until) && !self.in_call() {
            return;
        }
        self.shared = None;
        // What it remembers can be far too much, when the line was fast for a moment or has just become slow. While there
        // is enough to send, what arrives says it better, with a little more in case there is room.
        let rate = rate.map(|r| if full { r.min(lately.saturating_mul(5) / 4) } else { r });
        if waits <= queue {
            self.held = (0, 0);
            let keeps = self.most.is_some() && full;
            self.most = rate.filter(|_| keeps).map(|r| fills(r, best + queue).max(floor(least)));
            return;
        }
        let Some(rate) = rate else { return };
        let (at_first, looks) = (self.held.0.max(rate), self.held.1);
        // Once it holds back, less arrives because less is sent. So only the first round trip says what the line takes.
        if looks <= ROUNDS {
            self.takes = rate;
        }
        let rate = self.takes;
        self.held = (at_first, looks + 1);
        self.worst = if looks == 0 { waits } else { self.worst.max(waits) };
        if looks == 0 || least < self.vain.1 * 9 / 10 || least > self.vain.1 * 3 / 2 {
            self.vain = (now, least);
        }
        if let Some(had) = self.most.filter(|_| looks >= ROUNDS && full) {
            // What this has on its way itself doesn't take that long, so the rest of the queue isn't its own.
            let (own, slow) = (time(had, at_first).max(best), at_first <= SLOW);
            let still = now.saturating_duration_since(self.vain.0);
            // A queue of its own, on a line that has just become slow, gets a lot shorter meanwhile.
            let others = !slow && still > least * 2 && waits * 2 > self.worst;
            if others && least > own * 2 + queue && !self.in_call() {
                self.share(now, (amount(at_first, least) / 2).max(had));
                return;
            }
            // On a slow line that only shows after a while. If this got no more of it the last time, then that is all the
            // line takes, and the queue is its own.
            let vain = still > REST + least * 4 && rate > self.gave * 3 / 2;
            if slow && vain || others && least > own + queue {
                if slow {
                    self.gave = rate;
                }
                // The way got longer, or someone else will always be in front.
                (self.short, self.turn, self.held) = ([Some(least), None], now, (0, 0));
                self.hold(now, fills(rate, least + queue / 2).max(floor(least)));
                return;
            }
        }
        self.hold(now, fills(rate, best + queue / 2).max(floor(least)));
    }

    /// Lets only this much be on its way.
    fn hold(&mut self, now: Instant, most: u64) {
        (self.most, self.cut) = (Some(most), now);
    }

    fn share(&mut self, now: Instant, window: u64) {
        let mut c = CubicConfig::default();
        c.initial_window(window);
        self.shared = Some((Arc::new(c).build(now, self.mtu), now + SHARED));
        (self.most, self.held) = (None, (0, 0));
    }

    /// What it knew about the line came from the little that there was to send. A stream or a file that begins now would
    /// have to get by with that for a while.
    fn begin_again(&mut self, now: Instant) {
        let mut c = Bbr3Config::default();
        c.initial_window(self.window().max(10 * u64::from(self.mtu)));
        self.usual = Arc::new(c).build(now, self.mtu);
        (self.most, self.gave) = (None, 0);
    }

    /// How much the line takes, in bytes each second.
    fn rate(&self) -> Option<u64> {
        self.usual.metrics().bandwidth_estimate.map(|bits| bits / 8)
    }

    /// Whether it still tries out how much the line takes. Until then it sends much faster than what arrives.
    fn begins(&self) -> bool {
        self.usual.metrics().pacing_rate.zip(self.rate()).is_none_or(|(out, rate)| out > rate * 2)
    }

    fn in_call(&self) -> bool {
        self.in_call.load(Ordering::Relaxed)
    }

    fn each(&mut self) -> impl Iterator<Item = &mut Box<dyn Controller>> {
        self.shared.iter_mut().map(|(c, _)| c).chain(once(&mut self.usual))
    }
}

/// Whether a line holds something back right now. Whatever is given to it meanwhile goes out all at once later.
pub fn holds(line: Box<dyn Controller>) -> bool {
    line.into_any().downcast::<Line>().is_ok_and(|l| l.full.is_some_and(|t| t.elapsed() < HOLDS))
}

/// The least that has to be on its way when answers take this long.
fn floor(took: Duration) -> u64 {
    LEAST.max(amount(VOICE, took))
}

/// How much may be on its way when little is to wait on the line. Answers come for a few packets at once. Without room for
/// those, a slow line would seem slower and slower.
fn fills(rate: u64, time: Duration) -> u64 {
    amount(rate, time) + FEW
}

/// How much goes over a line in this time.
fn amount(rate: u64, time: Duration) -> u64 {
    (rate as f64 * time.as_secs_f64()) as u64
}

/// How long a line takes for this much. One that takes nothing takes a minute, which is as good as forever.
fn time(bytes: u64, rate: u64) -> Duration {
    Duration::from_secs_f64((bytes as f64 / rate.max(1) as f64).min(60.0))
}

impl Controller for Line {
    fn on_sent(&mut self, now: Instant, bytes: u64, last: u64) {
        self.each().for_each(|c| c.on_sent(now, bytes, last));
    }

    fn on_packet_sent(&mut self, now: Instant, bytes: u16, number: u64) {
        self.sent += 1.0;
        self.each().for_each(|c| c.on_packet_sent(now, bytes, number));
    }

    fn on_cwnd_limited(&mut self) {
        self.each().for_each(|c| c.on_cwnd_limited());
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, number: u64, idle: bool, rtt: &RttEstimator) {
        self.each().for_each(|c| c.on_ack(now, sent, bytes, number, idle, rtt));
        self.arrived += bytes;
        self.answered(now, sent, !idle);
    }

    fn on_end_acks(&mut self, now: Instant, on_their_way: u64, idle: bool, last: Option<u64>) {
        self.each().for_each(|c| c.on_end_acks(now, on_their_way, idle, last));
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, lasting: bool, ecn: bool, lost: u64, last: u64) {
        self.each().for_each(|c| c.on_congestion_event(now, sent, lasting, ecn, lost, last));
    }

    fn on_packet_lost(&mut self, bytes: u16, number: u64, now: Instant) {
        self.lost += 1.0;
        // A few get lost on many lines, full or not.
        if self.lost >= 3.0 && self.lost > self.sent * LOST {
            self.usual.on_packet_lost(bytes, number, now);
        }
    }

    fn on_spurious_congestion_event(&mut self) {
        self.each().for_each(|c| c.on_spurious_congestion_event());
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.mtu = mtu;
        self.each().for_each(|c| c.on_mtu_update(mtu));
    }

    fn on_ack_frequency_update(&mut self, every: u64, most: Duration) {
        self.each().for_each(|c| c.on_ack_frequency_update(every, most));
    }

    fn window(&self) -> u64 {
        if let Some((c, _)) = &self.shared {
            return c.window();
        }
        let usual = self.usual.window();
        self.most.map_or(usual, |m| m.min(usual))
    }

    fn metrics(&self) -> ControllerMetrics {
        if let Some((c, _)) = &self.shared {
            return c.metrics();
        }
        let mut m = self.usual.metrics();
        m.congestion_window = self.window();
        // A stream sends less than the line takes, so after a while the line seems to take no more than that. Then every
        // bigger picture would have to wait here, although the line is free. Once something waits on the line, the usual
        // pace stands, which is slower now and then to get rid of that.
        let more = self.rate().filter(|_| self.tries > 0.0).map_or(0, |r| (r as f64 * (1.0 + self.tries)) as u64);
        m.pacing_rate = m.pacing_rate.map(|p| p.max(more).max(EASY));
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        let shared = self.shared.as_ref().map(|(c, until)| (c.clone_box(), *until));
        Box::new(Self { usual: self.usual.clone_box(), shared, in_call: self.in_call.clone(), ..*self })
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

    /// Says what the line takes, as the test wants it.
    #[derive(Clone, Debug)]
    struct Told(u64, Arc<AtomicBool>);

    impl Controller for Told {
        fn on_packet_lost(&mut self, _: u16, _: u64, _: Instant) {
            self.1.store(true, Ordering::Relaxed);
        }
        fn on_congestion_event(&mut self, _: Instant, _: Instant, _: bool, _: bool, _: u64, _: u64) {}
        fn on_mtu_update(&mut self, _: u16) {}
        fn window(&self) -> u64 {
            1 << 30
        }
        fn metrics(&self) -> ControllerMetrics {
            let mut m = ControllerMetrics::default();
            (m.congestion_window, m.pacing_rate, m.bandwidth_estimate) = (1 << 30, Some(self.0), Some(self.0 * 8));
            m
        }
        fn clone_box(&self) -> Box<dyn Controller> {
            Box::new(self.clone())
        }
        fn initial_window(&self) -> u64 {
            1 << 30
        }
        fn into_any(self: Box<Self>) -> Box<dyn Any> {
            self
        }
    }

    /// A line that takes `rate` bytes each second, and answers after `way` and whatever waits on it.
    struct Pretend {
        line: Line,
        now: Instant,
        rate: u64,
        way: Duration,
        /// What someone else keeps waiting on it, as time.
        others: Duration,
    }

    impl Pretend {
        fn new(rate: u64, way: u64, in_call: bool) -> Self {
            let now = Instant::now();
            let usual = Box::new(Told(rate, Arc::default()));
            let line = Line::new(usual, Arc::new(in_call.into()), now, 1200);
            Self { line, now, rate, way: Duration::from_millis(way), others: Duration::ZERO }
        }

        /// How long an answer takes while as much as allowed is on its way, but never more than the line holds.
        fn takes(&self) -> Duration {
            let own = Duration::from_secs_f64(self.line.window() as f64 / self.rate as f64);
            own.max(self.way).min(self.way + Duration::from_millis(300)) + self.others
        }

        /// Goes on for a while, and says how long the last answer took.
        fn go(&mut self, secs: u64) -> Duration {
            let end = self.now + Duration::from_secs(secs);
            while self.now < end {
                let took = self.takes();
                self.now += took / 4;
                self.line.arrived += self.line.window().min(amount(self.rate, took)) / 4;
                self.line.answered(self.now, self.now - took, true);
            }
            self.takes()
        }
    }

    #[test]
    fn little_waits_on_a_full_line() {
        for (rate, way) in [(1_250_000, 20), (5_000_000, 40), (12_500_000, 120)] {
            let mut p = Pretend::new(rate, way, true);
            p.line.answered(p.now + p.way, p.now, true);
            let waits = p.go(9).saturating_sub(p.way);
            assert!(waits <= QUEUE + Duration::from_millis(5), "{waits:?} at {rate}");
            // It never leaves the line empty either.
            assert!(p.line.window() >= amount(rate, p.way), "{} at {rate}", p.line.window());
        }
    }

    #[test]
    fn someone_else_on_the_line_gets_no_more_than_a_share() {
        let begin = |in_call| {
            let mut p = Pretend::new(5_000_000, 20, in_call);
            p.line.answered(p.now + p.way, p.now, true);
            p.go(2);
            p.others = Duration::from_millis(200);
            p.go(4);
            p
        };
        assert!(begin(false).line.shared.is_some(), "it holds back for nothing");
        let mut p = begin(true);
        assert!(p.line.shared.is_none(), "a voice would be late");
        // It takes the longer way for what it is, and doesn't go down to nothing.
        assert!(p.line.window() > amount(p.rate, p.way), "{}", p.line.window());
        // A call that begins later ends the sharing.
        p = begin(false);
        p.line.in_call.store(true, Ordering::Relaxed);
        p.go(1);
        assert!(p.line.shared.is_none());
    }

    #[test]
    fn a_slow_line_gets_rid_of_its_own_queue_first() {
        let begin = || {
            let mut p = Pretend::new(SLOW / 2, 20, true);
            p.line.answered(p.now + p.way, p.now, true);
            p
        };
        let mut p = begin();
        p.others = Duration::from_secs(1);
        p.go(4);
        assert!(p.line.window() < 4 * LEAST, "{}", p.line.window());
        p.others = Duration::ZERO;
        p.go(60);
        assert!(p.line.window() < 3 * LEAST, "it grows and grows: {}", p.line.window());
        // This queue doesn't get any shorter, whatever this device does.
        let mut p = begin();
        p.others = Duration::from_millis(300);
        p.go(9);
        assert!(p.line.window() > 2 * LEAST, "{}", p.line.window());
    }

    /// A stream that sends less than the line takes doesn't show how much that is.
    #[test]
    fn a_free_line_lets_big_pictures_out_at_once() {
        for (way, more) in [(20, 1.3), (200, 1.03)] {
            let mut p = Pretend::new(1_000_000, way, true);
            p.line.answered(p.now + p.way, p.now, false);
            p.line.look(p.now + p.way, p.way, true);
            assert!(p.line.tries >= more - 1.0 && p.line.tries <= TRIES_MOST, "{} at {way}", p.line.tries);
            // Once something waits, it goes no faster than the line.
            p.line.look(p.now + p.way, p.way + 2 * TRIES, true);
            assert_eq!(p.line.tries, 0.0);
        }
    }

    /// The line says what it takes in bits, and how fast packets go out is in bytes.
    #[test]
    fn packets_never_go_out_much_faster_than_the_line_takes() {
        let mut p = Pretend::new(1_000_000, 20, true);
        p.line.answered(p.now + p.way, p.now, false);
        let usual = p.line.usual.metrics().pacing_rate.unwrap();
        for (waits, most) in [(Duration::ZERO, 1_500_000), (2 * TRIES, usual)] {
            p.line.look(p.now + p.way, p.way + waits, true);
            let out = p.line.metrics().pacing_rate.unwrap();
            assert!(out <= most, "{out} bytes each second on a line that takes 1000000, with {waits:?} waiting");
        }
    }

    /// Whoever only listens and speaks shows next to nothing of what the line takes.
    #[test]
    fn answers_never_wait_for_each_other() {
        let mut p = Pretend::new(8_000, 20, true);
        for waits in [Duration::ZERO, 2 * TRIES] {
            p.line.look(p.now + p.way, p.way + waits, false);
            assert_eq!(p.line.metrics().pacing_rate, Some(EASY));
        }
    }

    /// What is given to a line that holds back goes out all at once afterwards.
    #[test]
    fn it_tells_when_it_holds_back() {
        let now = Instant::now();
        let sent = now - Duration::from_millis(20);
        let mut line = Line::new(Box::new(Told(1_000_000, Arc::default())), Arc::default(), now, 1200);
        line.answered(now, sent, false);
        line.answered(now, sent, true);
        // A file keeps any line full, and that alone is no reason to wait.
        assert!(!holds(line.clone_box()));
        line.hold(now, 10_000);
        line.answered(now, sent, true);
        assert!(holds(line.clone_box()));
    }

    /// Whoever takes its own queue for someone else's makes it as long as the line lets it.
    #[test]
    fn a_line_that_gets_slow_is_still_its_own() {
        for (before, then) in [(10_000_000, 1_000_000), (10_000_000, 500_000), (1_250_000, 125_000)] {
            let mut p = Pretend::new(before, 20, false);
            p.line.answered(p.now + p.way, p.now, true);
            p.go(1);
            // It still remembers what the line took before.
            p.rate = then;
            p.go(3);
            assert!(p.line.shared.is_none(), "at {then}");
            let waits = p.takes() - p.way;
            let few = time(2 * FEW, then);
            assert!(waits < QUEUE + QUEUE_MORE + few, "{waits:?} at {then}");
        }
    }

    #[test]
    fn a_few_lost_packets_are_no_full_line() {
        let told = Arc::new(AtomicBool::new(false));
        let now = Instant::now();
        let mut line = Line::new(Box::new(Told(1_000_000, told.clone())), Arc::default(), now, 1200);
        let mut number = 0;
        let mut lose = |one_in: u64, line: &mut Line| {
            for _ in 0..2000 {
                number += 1;
                line.on_packet_sent(now, 1200, number);
                if number.is_multiple_of(one_in) {
                    line.on_packet_lost(1200, number, now);
                }
            }
        };
        lose(100, &mut line);
        assert!(!told.load(Ordering::Relaxed));
        lose(10, &mut line);
        assert!(told.load(Ordering::Relaxed));
    }

    #[test]
    fn a_line_that_rested_is_tried_again() {
        let now = Instant::now();
        let mut line = Line::new(Box::new(Told(10_000, Arc::default())), Arc::default(), now, 1200);
        let way = Duration::from_millis(20);
        let begun = |l: &Line| l.rate() != Some(10_000);
        // Voices alone never fill it.
        let mut at = now;
        for _ in 0..40 {
            line.answered(at + way, at, false);
            at += way;
        }
        assert!(!begun(&line), "not yet");
        for _ in 0..40 {
            line.answered(at + way, at, false);
            at += way;
        }
        assert!(begun(&line));
        assert!(line.window() >= 12_000);
    }

    /// Otherwise the first big message after a pause would hold up the voices behind it.
    #[test]
    fn a_voice_alone_does_not_say_what_a_short_line_takes() {
        let now = Instant::now();
        let mut line = Line::new(Box::new(Told(14_000, Arc::default())), Arc::default(), now, 1200);
        let way = Duration::from_millis(1);
        line.answered(now + way, now, true);
        for n in 1..6 {
            let at = now + Duration::from_millis(20 * n);
            line.answered(at + way, at, false);
        }
        let pace = line.metrics().pacing_rate.unwrap();
        assert!(pace > 1_000_000, "{pace} bytes each second");
    }
}
