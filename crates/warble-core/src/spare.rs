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
/// What files get next to a stream at first, in bytes each second.
const FIRST: f64 = 60_000.0;
/// How often that is looked at, at most and at least. In between it is a few round trips, after which it shows.
const LOOK: [Duration; 2] = [Duration::from_millis(20), Duration::from_millis(100)];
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
/// as nothing gets later by it.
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
}

impl Spare {
    /// When so many bytes may go out.
    fn slot(&mut self, bytes: usize, late: bool, rtt: Duration, now: Instant) -> Instant {
        let time = now.duration_since(self.looked);
        let look = (rtt * 4).clamp(LOOK[0], LOOK[1]);
        if time > OLD {
            (self.rate, self.looked, self.went, self.full) = (FIRST, now, 0.0, 0.0);
        } else if time > look {
            let all_used = self.went > self.rate * time.as_secs_f64() / 2.0;
            (self.looked, self.went) = (now, 0.0);
            if late {
                self.full = self.rate;
                self.rate = (self.rate * 0.6).max(FIRST / 4.0);
                self.next = self.next.max(now + look / 2);
            } else if all_used {
                // Far from where it got late, there is no need to feel the way.
                let near = self.full * 0.5..self.full * 1.5;
                self.rate *= if near.contains(&self.rate) { 1.15 } else { 2.0 };
            }
        }
        self.went += bytes as f64;
        // Whoever comes a little late may catch up on it.
        let at = self.next.max(now - Duration::from_millis(20));
        self.next = at + Duration::from_secs_f64(bytes as f64 / self.rate);
        at
    }
}

impl Default for Spare {
    fn default() -> Self {
        let now = Instant::now();
        Self { rate: FIRST, next: now, looked: now, went: 0.0, full: 0.0 }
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

    /// Waits until so many bytes of a file may go out next to the streams. Without one, that is now.
    pub async fn beside_streams(&self, net: &Net, bytes: usize) {
        let to = self.streams_to();
        if to.is_empty() {
            return;
        }
        let links: Vec<Link> = to.iter().filter_map(|d| net.link(d)).collect();
        let late = links.iter().any(|l| l.delay() > LATE);
        let rtt = links.iter().map(Link::rtt).max().unwrap_or_default();
        let at = self.spare.lock().expect("nobody panics here").slot(bytes, late, rtt, Instant::now());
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
            let late = s.rate > room;
            *from = s.slot(4096, late, Duration::from_millis(30), *from).max(*from);
            bytes += 4096.0;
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
        s.slot(4096, false, Duration::ZERO, now);
        assert_eq!(s.rate, FIRST);
        // On a fast line a file is up to speed within moments.
        let end = now + Duration::from_millis(600);
        while now < end {
            now = s.slot(4096, false, Duration::from_millis(1), now).max(now);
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
}
