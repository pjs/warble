// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Lets files take the whole line, without being in anyone's way: little of them waits in this program, and while a stream
//! goes out, they only get what it leaves.

use std::time::{Duration, Instant};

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
/// How often that is looked at.
const LOOK: Duration = Duration::from_millis(100);
/// After this long without files, nobody knows any more how much a stream leaves.
const OLD: Duration = Duration::from_secs(2);

/// How much of a file waits in this program until the line takes it. It is never more than the line takes within moments,
/// so that a file takes little memory, and stops soon when something else needs the line.
pub struct Ahead {
    link: Link,
    waits: Waits,
}

impl Ahead {
    pub fn new(link: Link) -> Self {
        let waits = Waits { bytes: 0, sent: link.sent(), rate: 0.0, looked: Instant::now() };
        Self { link, waits }
    }

    /// Waits until so many more bytes may be given to the line.
    pub async fn room(&mut self, more: usize) {
        while !self.waits.take(more as u64, self.link.sent(), Instant::now()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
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
    /// Whether there is room for more, which then counts as waiting.
    fn take(&mut self, more: u64, sent: u64, now: Instant) -> bool {
        let time = now.duration_since(self.looked);
        if time > Duration::from_millis(1) {
            let new = sent.saturating_sub(self.sent);
            self.bytes = self.bytes.saturating_sub(new);
            self.rate += (new as f64 / time.as_secs_f64() - self.rate) * (time.as_secs_f64() * 10.0).min(1.0);
            (self.sent, self.looked) = (sent, now);
        }
        let room = self.bytes < LITTLE.max((self.rate * AHEAD) as u64);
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
}

impl Spare {
    /// When so many bytes may go out.
    fn slot(&mut self, bytes: usize, late: bool, now: Instant) -> Instant {
        let time = now.duration_since(self.looked);
        if time > OLD {
            (self.rate, self.looked, self.went) = (FIRST, now, 0.0);
        } else if time > LOOK {
            let all_used = self.went > self.rate * time.as_secs_f64() / 2.0;
            (self.looked, self.went) = (now, 0.0);
            if late {
                self.rate = (self.rate * 0.6).max(FIRST / 4.0);
                self.next = self.next.max(now + LOOK / 2);
            } else if all_used {
                self.rate *= 1.15;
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
        Self { rate: FIRST, next: now, looked: now, went: 0.0 }
    }
}

impl Hub {
    /// Waits until so many bytes of a file may go out next to the streams. Without one, that is now.
    pub async fn beside_streams(&self, net: &Net, bytes: usize) {
        let to = self.streams_to();
        if to.is_empty() {
            return;
        }
        let late = to.iter().filter_map(|d| net.link(d)).any(|l| l.delay() > LATE);
        let at = self.spare.lock().expect("nobody panics here").slot(bytes, late, Instant::now());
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
            *from = s.slot(4096, late, *from).max(*from);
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
        s.slot(4096, false, now);
        assert_eq!(s.rate, FIRST);
    }

    #[test]
    fn little_of_a_file_waits_here() {
        let now = Instant::now();
        let mut w = Waits { bytes: 0, sent: 0, rate: 0.0, looked: now };
        let fill = |w: &mut Waits, sent, now| (0..1000).take_while(|_| w.take(65536, sent, now)).count() as u64 * 65536;
        assert_eq!(fill(&mut w, 0, now), LITTLE);
        // A line that takes 50 MB each second gets 5 MB ahead.
        let mut sent = 0;
        for n in 1..200 {
            sent += 500_000;
            fill(&mut w, sent, now + Duration::from_millis(10 * n));
        }
        assert!((4_500_000..5_500_000).contains(&w.bytes), "{}", w.bytes);
    }
}
