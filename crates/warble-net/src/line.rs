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
/// How long something may wait on the line.
const QUEUE: Duration = Duration::from_millis(25);
/// How much longer it may be on a line where packets take now longer and now shorter by themselves.
const QUEUE_MORE: Duration = Duration::from_millis(60);
/// How long the shortest time that an answer took counts, at least. Ways change, and then a short one is no measure.
const FRESH: Duration = Duration::from_secs(10);
/// After this long without more to send than the line takes, nobody knows any more how much it takes.
const REST: Duration = Duration::from_secs(1);
/// How long the line is shared in the usual way until holding back is tried again.
const SHARED: Duration = Duration::from_secs(20);
/// A line that takes less than this, in bytes each second, needs a good while to get rid of a queue of this device's own.
const SLOW: u64 = 50_000;
/// So many looks in a row have to show a long queue before it must be someone else's.
const ROUNDS: u32 = 3;
/// A line that loses a smaller part than this isn't full, only bad.
const LOST: f32 = 0.03;

/// When a line is dead, soon as much is on its way as may be, and then nothing more goes out, not even the word that
/// something came. The library itself only tries after longer and longer breaks. So when nothing was confirmed or sent for
/// this long, a single packet may go anyway. It is a little less than the time between two looks of a link.
const KNOCK: Duration = Duration::from_millis(600);
/// Once something is confirmed after such a break, next to nothing may be on its way at first. When both ends have a lot
/// to send, each then waits for the other one's word, which may not go out either. So for a while it takes only this long.
const SOON: Duration = Duration::from_millis(100);
const AFTER: Duration = Duration::from_secs(2);

/// Makes one for each way to another device. It holds whether this device is in a call.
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
    /// When the last packet went out, when the last one was confirmed, and how long that took.
    went: Instant,
    heard: Instant,
    took: Duration,
    /// When something was confirmed again after a break.
    back: Option<Instant>,
}

impl Line {
    fn new(usual: Box<dyn Controller>, in_call: Arc<AtomicBool>, now: Instant, mtu: u16) -> Self {
        Self {
            usual,
            most: None,
            shared: None,
            in_call,
            mtu,
            cut: now,
            looked: now,
            least: None,
            short: [None; 2],
            turn: now,
            waits: Duration::ZERO,
            shakes: Duration::ZERO,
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
            went: now,
            heard: now,
            took: Duration::ZERO,
            back: None,
        }
    }

    /// Whether a packet may go out although as much is on its way as may be.
    fn knocks(&self, now: Instant) -> bool {
        let best = self.short.iter().flatten().min().copied().unwrap_or(KNOCK);
        let apart = match self.back {
            Some(b) if now.saturating_duration_since(b) < AFTER => (best * 2).clamp(SOON, KNOCK),
            _ => KNOCK.max(self.took * 2),
        };
        now.saturating_duration_since(self.went.max(self.heard)) >= apart
    }

    /// How many bytes may be on their way.
    fn room(&self) -> u64 {
        if let Some((c, _)) = &self.shared {
            return c.window();
        }
        let usual = self.usual.window();
        self.most.map_or(usual, |m| m.min(usual))
    }

    /// An answer came to something that was sent back then, while there was more to send than may be on its way, or not.
    fn answered(&mut self, now: Instant, sent: Instant, full: bool) {
        let took = now.saturating_duration_since(sent);
        if full {
            self.busy = now;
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
        if now.saturating_duration_since(self.busy) > REST && !self.begins() {
            self.begin_again(now);
        }
        let best = self.short.iter().flatten().min().copied().unwrap_or(least);
        let waits = least.saturating_sub(best);
        let rate = self.rate();
        // Where packets take now longer and now shorter by themselves, that is no queue. What changes because more or less
        // is on its way now doesn't count.
        let own = rate.map_or(waits, |r| time(self.room(), if full { r.min(lately) } else { r }).saturating_sub(best));
        let shakes = waits.abs_diff(self.waits).min(waits.abs_diff(own));
        (self.shakes, self.waits) = (self.shakes * 15 / 16 + shakes / 16, waits);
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
        c.initial_window(self.room().max(10 * u64::from(self.mtu)));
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
        self.went = now;
        self.each().for_each(|c| c.on_packet_sent(now, bytes, number));
    }

    fn on_cwnd_limited(&mut self) {
        self.each().for_each(|c| c.on_cwnd_limited());
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, number: u64, idle: bool, rtt: &RttEstimator) {
        self.each().for_each(|c| c.on_ack(now, sent, bytes, number, idle, rtt));
        self.arrived += bytes;
        self.answered(now, sent, !idle);
        if now.saturating_duration_since(self.heard) >= KNOCK {
            self.back = Some(now);
        }
        (self.heard, self.took) = (now, now.saturating_duration_since(sent).min(KNOCK));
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
        if self.knocks(Instant::now()) { u64::MAX / 2 } else { self.room() }
    }

    fn metrics(&self) -> ControllerMetrics {
        if let Some((c, _)) = &self.shared {
            return c.metrics();
        }
        let mut m = self.usual.metrics();
        m.congestion_window = self.room();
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
    use std::sync::atomic::AtomicU64;

    use tokio::net::UdpSocket;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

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
            let own = Duration::from_secs_f64(self.line.room() as f64 / self.rate as f64);
            own.max(self.way).min(self.way + Duration::from_millis(300)) + self.others
        }

        /// Goes on for a while, and says how long the last answer took.
        fn go(&mut self, secs: u64) -> Duration {
            let end = self.now + Duration::from_secs(secs);
            while self.now < end {
                let took = self.takes();
                self.now += took / 4;
                self.line.arrived += self.line.room().min(amount(self.rate, took)) / 4;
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
            assert!(p.line.room() >= amount(rate, p.way), "{} at {rate}", p.line.room());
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
        assert!(p.line.room() > amount(p.rate, p.way), "{}", p.line.room());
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
        assert!(p.line.room() < 4 * LEAST, "{}", p.line.room());
        p.others = Duration::ZERO;
        p.go(60);
        assert!(p.line.room() < 3 * LEAST, "it grows and grows: {}", p.line.room());
        // This queue doesn't get any shorter, whatever this device does.
        let mut p = begin();
        p.others = Duration::from_millis(300);
        p.go(9);
        assert!(p.line.room() > 2 * LEAST, "{}", p.line.room());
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
        assert!(line.room() >= 12_000);
    }

    /// Hands on packets to a port and back, but none while the line is dead. Gives its own port.
    async fn line(to: u16, dead: Arc<AtomicBool>) -> u16 {
        let (near, far) =
            (UdpSocket::bind(("127.0.0.1", 0)).await.unwrap(), UdpSocket::bind(("127.0.0.1", 0)).await.unwrap());
        far.connect(("127.0.0.1", to)).await.unwrap();
        let port = near.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut a, mut b, mut who) = (vec![0; 65_535], vec![0; 65_535], None);
            loop {
                tokio::select! {
                    Ok((n, from)) = near.recv_from(&mut a) => {
                        who = Some(from);
                        if !dead.load(Ordering::Relaxed) {
                            let _ = far.send(&a[..n]).await;
                        }
                    }
                    Ok(n) = far.recv(&mut b) => {
                        if let Some(w) = who && !dead.load(Ordering::Relaxed) {
                            let _ = near.send_to(&b[..n], w).await;
                        }
                    }
                }
            }
        });
        port
    }

    /// Two ends of a link that share the line like this, with a dead line between them if it is told so.
    async fn two(dead: Arc<AtomicBool>) -> ([noq::Endpoint; 2], [noq::Connection; 2]) {
        let own = rcgen::generate_simple_self_signed(vec!["there".into()]).unwrap();
        let (cert, key) = (own.cert.der().clone(), own.signing_key.serialize_der());
        let mut transport = noq::TransportConfig::default();
        transport.congestion_controller_factory(Arc::new(Short::default()));
        // The library tries more often when a link ends this soon, as the ones here do.
        transport.max_idle_timeout(Some(Duration::from_secs(12).try_into().unwrap()));
        let transport = Arc::new(transport);
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(key).into())
            .unwrap();
        let mut server =
            noq::ServerConfig::with_crypto(Arc::new(noq::crypto::rustls::QuicServerConfig::try_from(tls).unwrap()));
        server.transport_config(transport.clone());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).unwrap();
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut client =
            noq::ClientConfig::new(Arc::new(noq::crypto::rustls::QuicClientConfig::try_from(tls).unwrap()));
        client.transport_config(transport);
        let here = || (std::net::Ipv4Addr::LOCALHOST, 0).into();
        let (a, b) = (noq::Endpoint::client(here()).unwrap(), noq::Endpoint::server(server, here()).unwrap());
        let port = line(b.local_addr().unwrap().port(), dead).await;
        let call = a.connect_with(client, (std::net::Ipv4Addr::LOCALHOST, port).into(), "there").unwrap();
        let (x, y) = tokio::join!(call, async { b.accept().await.unwrap().await.unwrap() });
        ([a, b], [x.unwrap(), y])
    }

    /// Both ends have a lot to send when the line goes dead, so neither may send any more. Once it is back, everything goes
    /// on soon, and not only when the library tries again after one of its long breaks. Until then hardly anything goes out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_line_goes_on_soon_after_it_is_back() {
        let dead = Arc::new(AtomicBool::new(false));
        let (_ends, both) = two(dead.clone()).await;
        let came = [(); 2].map(|()| Arc::new(AtomicU64::new(0)));
        for (i, c) in both.iter().enumerate() {
            let (out, into, there) = (c.clone(), c.clone(), came[i].clone());
            tokio::spawn(async move {
                let mut s = out.open_uni().await.unwrap();
                // A short break lasts much longer on Windows, and as much has to go out there.
                let mut last = Instant::now();
                while s.write_all(&vec![7; 1000 * last.elapsed().as_millis().clamp(1, 20) as usize]).await.is_ok() {
                    last = Instant::now();
                    tokio::time::sleep(MS).await;
                }
            });
            tokio::spawn(async move {
                let (mut s, mut b) = (into.accept_uni().await.unwrap(), vec![0; 64 << 10]);
                while let Ok(Some(n)) = s.read(&mut b).await {
                    there.fetch_add(n as u64, Ordering::Relaxed);
                }
            });
            // Both talk.
            let c = c.clone();
            tokio::spawn(async move {
                while c.send_datagram(bytes::Bytes::from_static(&[7; 100])).is_ok() {
                    tokio::time::sleep(MS * 20).await;
                }
            });
        }
        let counts = || came.each_ref().map(|c| c.load(Ordering::Relaxed));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(counts().iter().all(|n| *n > 100_000), "{:?}", counts());

        dead.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let sent = || both.each_ref().map(|c| c.stats().udp_tx.datagrams);
        let before = sent();
        // By itself, the library would try shortly before this is over, and then only 3 seconds later.
        tokio::time::sleep(MS * 5300).await;
        let more = [sent()[0] - before[0], sent()[1] - before[1]];
        let had = counts();
        dead.store(false, Ordering::Relaxed);
        let back = Instant::now();
        while counts().iter().zip(had).any(|(n, h)| *n < h + 20_000) {
            assert!(back.elapsed() < Duration::from_secs(2), "nothing goes on, {had:?} {:?}", counts());
            tokio::time::sleep(MS * 10).await;
        }
        println!("went on after {:?}, {more:?} packets while it was dead", back.elapsed());
        assert!(more.iter().all(|n| *n <= 12), "{more:?} packets on a dead line");
    }
}
