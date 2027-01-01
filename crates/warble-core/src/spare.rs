// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Lets files take the whole line, without being in anyone's way: little of them waits in this program, and while a stream
//! goes out, they only get what it leaves.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use warble_crypto::Hash;
use warble_net::{Link, Net};

use crate::media::Hub;

/// This much of a file may always wait in this program.
const LITTLE: u64 = 1 << 20;
/// How many seconds of what the line takes may wait.
const AHEAD: f64 = 0.1;
/// How much longer packets may take than usual while a stream goes out. After that, files take less.
const LATE: Duration = Duration::from_millis(15);
/// On some lines packets take longer now and then without any files. That much counts as usual at most, and is measured anew
/// after a while.
const SHAKES: Duration = Duration::from_millis(100);
const SHAKES_FOR: Duration = Duration::from_secs(20);
/// What files get next to a stream at first, in bytes each second.
const FIRST: f64 = 60_000.0;
/// So much later than the way back takes, it shows that something gets late.
const SHOWS: Duration = Duration::from_millis(30);
/// So much more may wait on the line, at the most, before it shows that files take too much.
const OVER: Duration = Duration::from_millis(20);
/// After this long without files, nobody knows any more how much a stream leaves.
const OLD: Duration = Duration::from_secs(2);

/// How much later the voices of a call may get for most others before files wait.
const VOICES_LATE: Duration = Duration::from_millis(60);
/// Files don't wait longer than this for it each time, because the line may just have become a longer one.
const PATIENCE: Duration = Duration::from_secs(1);

/// How much of a file waits in this program until the line takes it. For all files together it is never more than the line
/// takes within moments. So they take little memory, leave room for messages, and stop soon when something else needs the
/// line.
pub struct Ahead {
    link: Link,
    waits: Waits,
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.link.files().fetch_sub(1, Ordering::Relaxed);
    }
}

impl Ahead {
    pub fn new(link: Link) -> Self {
        link.files().fetch_add(1, Ordering::Relaxed);
        let waits = Waits { bytes: 0, sent: link.sent(), rate: 0.0, looked: Instant::now() };
        Self { link, waits }
    }

    /// Waits until so many more bytes may be given to the line.
    pub async fn room(&mut self, more: usize) {
        while !self.waits.take(more as u64, self.link.sent(), self.files(), Instant::now()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Ahead {
    fn files(&self) -> u64 {
        self.link.files().load(Ordering::Relaxed).max(1) as u64
    }
}

struct Waits {
    bytes: u64,
    /// What had gone out over the link at the last look.
    sent: u64,
    /// How much goes out each second, lately.
    rate: f64,
    looked: Instant,
}

impl Waits {
    /// Whether there is room for more, which then counts as waiting. All `files` get the same part of the line.
    fn take(&mut self, more: u64, sent: u64, files: u64, now: Instant) -> bool {
        let time = now.duration_since(self.looked);
        if time > Duration::from_millis(1) {
            let new = sent.saturating_sub(self.sent);
            self.bytes = self.bytes.saturating_sub(new / files);
            self.rate += (new as f64 / time.as_secs_f64() - self.rate) * (time.as_secs_f64() * 10.0).min(1.0);
            (self.sent, self.looked) = (sent, now);
        }
        let room = self.bytes < LITTLE.max((self.rate * AHEAD) as u64) / files;
        if room {
            self.bytes += more;
        }
        room
    }
}

/// What all files together get of the line while a stream goes out as well. It begins with little, and takes more as long
/// as nothing gets later by it. How much more depends on how soon it would show: on a short way it is up to speed within
/// moments, and on a long one it has to feel its way, or voices would wait behind what is already out.
pub struct Spare {
    /// Bytes each second.
    rate: f64,
    /// When the next bytes may go out.
    next: Instant,
    looked: Instant,
    /// How many went out since then.
    went: f64,
    /// The rate at which something last got late.
    full: f64,
    /// Whether something was late at the last look.
    late: bool,
    /// When something last went out, and when it last took less.
    gave: Instant,
    cut: Instant,
    /// How late packets are without files, and when that was measured.
    usual: Duration,
    measured: Instant,
    /// The least that they were late since the files wait.
    least: Duration,
}

impl Spare {
    /// When so many bytes may go out, as packets are this late now. Nobody knows yet while that is too much.
    fn slot(&mut self, bytes: usize, delay: Duration, rtt: Duration, now: Instant) -> Option<Instant> {
        if now.duration_since(self.measured) > SHAKES_FOR {
            self.usual = Duration::ZERO;
        }
        let late = delay > self.usual + LATE;
        let time = now.duration_since(self.looked);
        let look = rtt + SHOWS;
        let more = 1.0 + OVER.as_secs_f64() / look.as_secs_f64();
        if time > OLD {
            (self.rate, self.looked, self.went, self.full, self.late) = (FIRST, now, 0.0, 0.0, false);
        } else if late {
            // Voices come first, so files wait until nothing is late any more. Only a little goes out now and then, because
            // the line may just have become a longer one.
            if !self.late && now.duration_since(self.cut) > look {
                self.cut = now;
                // Late at less than the last time means that the line got slower, and nobody knows by how much.
                let slower = self.rate < self.full * 0.95;
                let less = if slower { 0.4 } else { 1.0 / (more * more) };
                self.full = self.rate;
                self.rate = (self.rate * less).max(FIRST / 4.0);
            }
            self.least = if self.late { self.least.min(delay) } else { delay };
            (self.looked, self.went, self.late) = (now, 0.0, true);
            if now.duration_since(self.gave) < PATIENCE {
                return None;
            }
            // Nothing came of waiting, so it isn't because of the files.
            (self.usual, self.measured) = (self.least.min(SHAKES), now);
        } else if time > look {
            let all_used = self.went > self.rate * time.as_secs_f64() / 2.0;
            (self.looked, self.went) = (now, 0.0);
            if all_used {
                // Around where it got late the last time, it goes slowly.
                let near = self.full * 0.8..self.full * 1.5;
                self.rate *= if near.contains(&self.rate) { 1.0 + (more - 1.0) / 4.0 } else { more };
            }
        }
        // Whoever comes a little late may catch up on it, but not on a wait that let the voices through.
        let behind = if self.late { Duration::ZERO } else { Duration::from_millis(20) };
        self.late = late;
        self.went += bytes as f64;
        let at = self.next.max(now - behind);
        self.next = at + Duration::from_secs_f64(bytes as f64 / self.rate);
        self.gave = at.max(now);
        Some(at)
    }
}

impl Default for Spare {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            rate: FIRST,
            next: now,
            looked: now,
            went: 0.0,
            full: 0.0,
            late: false,
            gave: now,
            cut: now,
            usual: Duration::ZERO,
            measured: now,
            least: Duration::MAX,
        }
    }
}

impl Hub {
    /// Waits while most others in the call hear this device late, because that is this device's own line. A file to `to`
    /// shows itself what it does to the way there, unless they pretend that it always took that long.
    pub async fn beside_voices(&self, net: &Net, to: &Hash) {
        let end = Instant::now() + PATIENCE;
        while self.is_busy() && Instant::now() < end {
            let late: Vec<bool> = self
                .speaks_to()
                .iter()
                .filter(|d| *d != to)
                .filter_map(|d| net.link(d))
                .map(|l| l.delay() > VOICES_LATE)
                .collect();
            if late.iter().filter(|l| **l).count() * 2 <= late.len() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until so many bytes of a file may go out over `link` next to the streams. Without one, that is now.
    pub async fn beside_streams(&self, net: &Net, link: Option<&Link>, bytes: usize) {
        let to = self.streams_to();
        if to.is_empty() {
            return;
        }
        let links: Vec<Link> = to.iter().filter_map(|d| net.link(d)).collect();
        let since = Instant::now();
        let at = loop {
            // What is given to a line while it holds back would go out all at once afterwards, in front of the voices. Only
            // the line of this file counts, or one bad line would hold up the files to everyone.
            if link.is_some_and(Link::holds) && since.elapsed() < PATIENCE {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            let delay = links.iter().map(Link::delay).max().unwrap_or_default();
            let rtt = links.iter().map(Link::rtt).max().unwrap_or_default();
            let at = self.spare.lock().expect("nobody panics here").slot(bytes, delay, rtt, Instant::now());
            if let Some(at) = at {
                break at;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        tokio::time::sleep_until(at.into()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What went out within so many seconds, on a line that has room for this much next to a stream.
    fn goes(s: &mut Spare, from: &mut Instant, secs: u64, room: f64) -> f64 {
        let (end, begun) = (*from + Duration::from_secs(secs), *from);
        let mut bytes = 0.0;
        while *from < end {
            let late = if s.rate > room && !s.late { LATE * 2 } else { Duration::ZERO };
            match s.slot(4096, late, Duration::from_millis(30), *from) {
                Some(at) => (*from, bytes) = (at.max(*from), bytes + 4096.0),
                None => *from += Duration::from_millis(10),
            }
        }
        bytes / from.duration_since(begun).as_secs_f64()
    }

    #[test]
    fn files_get_what_a_stream_leaves() {
        let (mut s, mut now) = (Spare::default(), Instant::now());
        goes(&mut s, &mut now, 5, 1e6);
        let most = goes(&mut s, &mut now, 20, 1e6);
        assert!((0.5e6..1.1e6).contains(&most), "{most}");
        // Less is left now, and that shows soon.
        goes(&mut s, &mut now, 2, 1e5);
        let less = goes(&mut s, &mut now, 10, 1e5);
        assert!((0.4e5..1.2e5).contains(&less), "{less}");
        // After a pause it begins with little again.
        now += Duration::from_secs(10);
        s.slot(4096, Duration::ZERO, Duration::ZERO, now);
        assert_eq!(s.rate, FIRST);
        // On a fast line a file is up to speed within moments.
        let end = now + Duration::from_millis(600);
        while now < end {
            now = s.slot(4096, Duration::ZERO, Duration::from_millis(1), now).unwrap().max(now);
        }
        assert!(s.rate > 1e8, "{}", s.rate);
    }

    #[test]
    fn little_of_a_file_waits_here() {
        let now = Instant::now();
        let mut w = Waits { bytes: 0, sent: 0, rate: 0.0, looked: now };
        let fill = |w: &mut Waits, sent, files, now| {
            (0..1000).take_while(|_| w.take(65536, sent, files, now)).count() as u64 * 65536
        };
        assert_eq!(fill(&mut w, 0, 1, now), LITTLE);
        // Sixteen files together don't get more.
        let mut one = Waits { bytes: 0, sent: 0, rate: 0.0, looked: now };
        assert_eq!(fill(&mut one, 0, 16, now), LITTLE / 16);
        // A line that takes 50 MB each second gets 5 MB ahead.
        let mut sent = 0;
        for n in 1..200 {
            sent += 500_000;
            fill(&mut w, sent, 1, now + Duration::from_millis(10 * n));
        }
        assert!((4_500_000..5_500_000).contains(&w.bytes), "{}", w.bytes);
    }

    /// What a file beside a stream does to the voices within half a minute. The line takes this many bytes each second, or
    /// half of it after ten seconds, and the way there and back takes `way` seconds, and up to `shakes` more. Gives back
    /// how long something waited on the line at most, for how long that was more than 50 ms, and which part the file got of
    /// what the stream leaves.
    fn beside(line: f64, slows: bool, stream: f64, way: f64, shakes: f64) -> (f64, f64, f64) {
        const STEP: f64 = 0.001;
        let begun = Instant::now();
        let after = |t| begun + Duration::from_secs_f64(t);
        let mut s = Spare { looked: begun, next: begun, gave: begun, cut: begun, ..Spare::default() };
        // What waits on the line in bytes, how long the last answers say that it waits, and when the next piece goes out.
        let (mut queue, mut smooth, mut next) = (0.0_f64, 0.0_f64, 0.0);
        let mut answers = std::collections::VecDeque::from(vec![0.0; (way / STEP) as usize + 1]);
        let (mut most, mut late, mut file, mut free) = (0.0_f64, 0.0, 0.0, 0.0);
        for n in 0..30_000 {
            let t = f64::from(n) * STEP;
            let line = if slows && t > 10.0 { line / 2.0 } else { line };
            while next <= t {
                let rtt = Duration::from_secs_f64(way + smooth);
                let at = s.slot(4096, Duration::from_secs_f64(smooth), rtt, after(t));
                let Some(at) = at else {
                    next = t + 0.01;
                    break;
                };
                next = at.saturating_duration_since(begun).as_secs_f64();
                queue += 4096.0;
                file += 4096.0;
            }
            queue = (queue + (stream - line) * STEP).max(0.0);
            free += (line - stream) * STEP;
            answers.push_back(queue / line);
            // An eighth of each answer counts, and one comes every 4 ms.
            let shake = f64::from(n * 7919 % 1000) / 1000.0 * shakes;
            smooth += (answers.pop_front().unwrap() + shake - smooth) / 32.0;
            most = most.max(queue / line);
            late += if queue / line > 0.05 { STEP } else { 0.0 };
        }
        (most, late, file / free)
    }

    #[test]
    fn a_file_beside_a_stream_makes_no_voice_late() {
        for way in [0.001, 0.005, 0.03, 0.1, 0.2] {
            for (line, stream) in
                [(2.5e5, 1e5), (1.25e6, 6e5), (1.25e6, 1e6), (1.25e6, 1.2e6), (2.5e6, 1e6), (5e6, 1e6), (1.25e8, 1e6)]
            {
                let (most, late, part) = beside(line, false, stream, way, 0.0);
                assert_eq!(late, 0.0, "{most} s at {line}, {stream}, {way}");
                // Feeling its way to a fast line that is a long one takes most of that time.
                assert!(part > if line > 1e8 && way > 0.1 { 0.25 } else { 0.5 }, "{part} at {line}, {stream}, {way}");
            }
            // Nobody can know at once that a line got slower.
            let (most, late, part) = beside(5e6, true, 1e6, way, 0.0);
            assert!(late < 0.3 && part > 0.4, "{most} s, {late} s, {part} at {way}");
            // Some lines shake without any files.
            for shakes in [0.02, 0.05, 0.08, 0.15] {
                let (most, late, part) = beside(2.5e6, false, 1e6, way, shakes);
                assert_eq!(late, 0.0, "{most} s at {way}, {shakes}");
                assert!(part > 0.35, "{part} at {way}, {shakes}");
            }
        }
    }
}
