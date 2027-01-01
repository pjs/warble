// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Notices when it is quicker to begin a link again than to wait for the one there is.
//!
//! When a line is dead for some seconds, or a device goes over to another network, two things go wrong. As long as a link
//! stands, iroh sends everything for that device over the route it chose last, even a new call, and only gives it up after
//! many seconds. And what was on its way over a route that it gave up is only sent again when the last trace of that route is
//! gone. How long this takes depends on how late the last answers over it were: after a gap it can be half a minute, in
//! which the link looks fine and no message gets through, because they arrive in order. A new link takes a moment.

use std::time::Duration;

use iroh::endpoint::Connection;
use tokio::sync::Notify;
use tokio::time::{Instant, timeout_at};

/// Whoever is there confirms what came within moments. Short gaps mend themselves.
const LONG: Duration = Duration::from_secs(5);
/// On a line that takes very little, everything waits behind something else. So it is given this many times as long as an
/// answer takes there, too.
const SLOW: u32 = 10;
/// A link that has just begun isn't given up for another one.
const YOUNG: Duration = Duration::from_secs(15);
/// Each time that a new link didn't help, the next one gets twice as long, so that it can't go on like that forever. This is
/// how often that is done: the longest time is 4 minutes.
const TWICE: u32 = 4;
/// With more links than this, they don't all begin again at the same moment, but one after the other.
const FEW: usize = 8;
const EACH: Duration = Duration::from_millis(25);

/// How long a link is given at least, after this many of them in a row that didn't help.
pub fn young(vain: u32) -> Duration {
    YOUNG * 2u32.pow(vain.min(TWICE))
}

/// How many links in a row didn't help, now that one of this age is given up. One that was fine for a long time before
/// that did help.
pub fn vain(before: u32, age: Duration) -> u32 {
    if age < young(before) * 2 { (before + 1).min(TWICE) } else { 0 }
}

/// Waits until something that was sent isn't confirmed for too long. `wrote` tells when there was something, `takes` how
/// long an answer usually takes, and `young` how long the link is given at least.
///
/// The library doesn't say what became of a message. So an empty stream follows it, which goes the same way at the same time,
/// and that one tells when it has arrived. The other side takes no notice of it, in any version. It goes ahead of everything
/// that still waits here, since the keys of a large room can take a minute on a slow line, while nothing is stuck.
pub async fn is_stuck(conn: &Connection, wrote: &Notify, takes: impl Fn() -> Duration, young: Duration) {
    let began = Instant::now();
    loop {
        wrote.notified().await;
        let long = LONG + SLOW * takes();
        let there = async {
            let mut s = conn.open_uni().await.ok()?;
            let _ = s.set_priority(crate::net::FIRST);
            s.finish().ok()?;
            s.stopped().await.ok()
        };
        if timeout_at((Instant::now() + long).max(began + young), there).await.is_err() {
            return;
        }
    }
}

/// How long to wait before a link begins again, with this many of them. `chance` is any number.
pub fn pause(links: usize, chance: u64) -> Duration {
    let all = if links > FEW { EACH * u32::try_from(links).unwrap_or(u32::MAX) } else { Duration::ZERO };
    Duration::from_millis(chance % (all.as_millis() as u64 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_where_a_new_link_doesnt_help_is_left_alone() {
        let (mut n, mut all) = (0, vec![]);
        for _ in 0..8 {
            all.push(young(n).as_secs());
            n = vain(n, young(n));
        }
        assert_eq!(all, [15, 30, 60, 120, 240, 240, 240, 240]);
        // Whoever has a gap now and then gets a new link just as soon each time.
        assert_eq!(vain(0, Duration::from_secs(40)), 0);
        assert_eq!(vain(3, Duration::from_secs(600)), 0);
    }

    #[test]
    fn many_links_dont_begin_at_the_same_moment() {
        assert_eq!(pause(FEW, u64::MAX), Duration::ZERO);
        let all: Vec<_> = (0..200u64).map(|n| pause(200, n.wrapping_mul(0x9e37_79b9_7f4a_7c15))).collect();
        assert!(all.iter().all(|p| *p <= Duration::from_secs(5)));
        for from in 0..5 {
            let part = Duration::from_secs(from)..Duration::from_secs(from + 1);
            assert!(all.iter().filter(|p| part.contains(*p)).count() < 80, "{all:?}");
        }
    }
}
