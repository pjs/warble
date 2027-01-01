// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Streams with pieces that are missing, late, doubled or wrong, and people in a call whose app doesn't play by the rules.

use warble_crypto::random;

use super::*;
use crate::spread::Seat;
use crate::wire::Want;

fn who(i: u8) -> Hash {
    Hash([i; 48])
}

fn frame(seq: u32, key: bool, len: usize) -> Frame {
    Frame { seq, key, at: seq.wrapping_mul(16), codec: H264, size: (1280, 720), data: vec![7; len], ..Frame::default() }
}

/// A device in a call with a friend, and what the friend seals with.
fn call() -> (Hub, Sender) {
    let hub = Hub::default();
    let base = Base { epoch: 1, key: random::<32>().into() };
    hub.set_call(who(9), 0, base.clone(), HashMap::from([(0, who(1)), (1, who(2))]), false, false);
    (hub, Sender::new(base, 1).unwrap())
}

/// Most pictures of a screen that hardly changes are tiny, and their numbers get large after a while.
#[test]
fn small_pictures_are_shown_after_a_while() {
    let (hub, mut friend) = call();
    for (seq, len) in [(0, 20), (59, 30), (5000, 40), (40_000, 900), (65_535, 60), (u32::MAX, 1)] {
        let o = hub.open(&friend.seal(&frame(seq, false, len).write()).unwrap()).unwrap();
        assert!(hub.may_show(&o), "number {seq} with {len} bytes");
    }
}

/// A picture is missing, and very many come right behind it, as after a moment without a line.
#[test]
fn a_crowd_behind_a_gap() {
    let now = Instant::now();
    let mut o = Order::default();
    assert_eq!(o.take(frame(1, true, 10), now).0.len(), 1);
    for seq in 3..200 {
        o.take(frame(seq, false, 10), now);
    }
    // Either the missing one still helps, or a new start is asked for.
    let (out, asked) = o.take(frame(2, false, 10), now);
    let later = now + Duration::from_millis(500);
    let asks = (200..230).any(|seq| o.take(frame(seq, false, 10), later).1);
    assert!(!out.is_empty() || asked || asks, "it stands still for good");
}

/// More of them than anyone waits for: it gives up, asks for a new start, and goes on with that.
#[test]
fn a_gap_that_never_closes() {
    let now = Instant::now();
    let mut o = Order::default();
    o.take(frame(1, true, 10), now);
    let asks = (3..1000).filter(|seq| o.take(frame(*seq, false, 10), now).1).count();
    assert_eq!(asks, 1);
    assert_eq!(o.take(frame(1000, true, 10), now).0.len(), 1);
    assert_eq!(o.take(frame(1001, false, 10), now).0.len(), 1);
}

/// Each picture comes up to three times, in any order within a few, and some never do. What is shown goes up by one, and
/// starts over only with a whole one.
#[test]
fn doubled_swapped_and_lost() {
    for dice in 0..200u64 {
        let mut x = dice.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roll = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut all = vec![];
        for seq in 0..600u32 {
            for _ in 0..[0, 1, 1, 1, 1, 1, 1, 1, 2, 3][roll(10) as usize] {
                all.push((u64::from(seq) * 16 + roll(90), seq));
            }
        }
        all.sort_unstable();
        // Nothing holds back a whole one that came, whatever is missing before it.
        let least = all.iter().map(|(_, seq)| *seq).filter(|s| s % 30 == 0).max().unwrap();
        let (start, mut o, mut last, mut shown) = (Instant::now(), Order::default(), None::<u32>, 0);
        for (at, seq) in all {
            let (out, _) = o.take(frame(seq, seq % 30 == 0, 10), start + Duration::from_millis(at));
            for f in out {
                assert!(last.is_none_or(|l| f.seq == l + 1 || f.key && f.seq > l), "{last:?} and then {}", f.seq);
                (last, shown) = (Some(f.seq), shown + 1);
            }
        }
        assert!(shown > 50 && last.is_some_and(|l| l >= least), "{shown} were shown, up to {last:?} of {least}");
    }
}

#[test]
fn what_waits_has_a_limit() {
    let now = Instant::now();
    let mut o = Order::default();
    o.take(frame(1, true, 10), now);
    for seq in 3..100 {
        o.take(frame(seq, false, 4 << 20), now);
    }
    let held: usize = o.early.values().map(|f| f.data.len()).sum();
    assert!(held <= 32 << 20, "{} MB wait", held >> 20);
}

#[test]
fn numbers_at_their_end() {
    let now = Instant::now();
    let mut o = Order::default();
    for f in [frame(u32::MAX, true, 1), frame(0, false, 1), frame(u32::MAX, false, 1), frame(3, true, 1)] {
        o.take(f, now);
    }
}

/// Reads something of this size from a device, and gives how much was taken.
async fn read(all: &Arc<Coming>, from: u8, len: usize) -> Option<(Bytes, Room)> {
    all.read(who(from), &mut std::io::Cursor::new(vec![7; len])).await
}

#[tokio::test]
async fn what_comes_in_has_a_limit() {
    let all = Arc::new(Coming::default());
    let used = || all.0.lock().unwrap().values().sum::<usize>();
    for len in [0, 1, 16 << 10, (16 << 10) + 1, 300_000, PICTURE] {
        let (b, room) = read(&all, 1, len).await.unwrap();
        assert!(b.len() == len && room.bytes >= len && used() == room.bytes);
    }
    assert!(read(&all, 1, PICTURE + 1).await.is_none());
    assert_eq!(used(), 0, "nothing stays behind");
    // One device can only have so many under way, and the others still get through.
    let mut held = vec![];
    while let Some(x) = read(&all, 1, 4 << 20).await {
        held.push(x);
    }
    assert!(held.len() >= 6 && used() <= COMING[0], "{} of them, {} bytes", held.len(), used());
    assert!(read(&all, 2, 4 << 20).await.is_some());
    // All of them together have a limit as well.
    for from in 2..50 {
        while let Some(x) = read(&all, from, 4 << 20).await {
            held.push(x);
        }
    }
    assert!(used() <= COMING[1], "{} bytes", used());
    drop(held);
    assert!(all.0.lock().unwrap().is_empty());
}

/// Whoever has no other way to someone sends whatever they like through this device.
#[test]
fn what_is_carried_has_a_limit() {
    let start = Instant::now();
    let sent = |most: Option<u32>, kbps: u32, streams: u8| {
        let mut p = Passing::new(50_000, start);
        let each = (kbps * 125 / 50) as usize;
        let mut sum = 0;
        for t in 0..500 {
            let now = start + Duration::from_millis(t * 20);
            for i in 0..streams {
                sum += if p.carries((tag(&who(i)), who(99)), each, most, now) { each } else { 0 };
            }
        }
        sum * 8 / 10_000
    };
    // A good stream goes through, and a flood doesn't.
    assert_eq!(sent(None, 30_000, 1), 30_000);
    assert!(sent(None, 500_000, 1) < 61_000, "{}", sent(None, 500_000, 1));
    // The limit that is set holds for all of it.
    assert_eq!(sent(Some(10_000), 8000, 1), 8000);
    for n in [1, 5] {
        assert!(sent(Some(10_000), 8000 * 5 / u32::from(n), n) < 12_500, "{}", sent(Some(10_000), 40_000, n));
    }
    let hub = Hub::default();
    assert!(hub.carries((tag(&who(1)), who(2)), 1000));
    hub.set_helps(false, None);
    assert!(!hub.carries((tag(&who(1)), who(2)), 1000), "this device doesn't help");
}

/// How many whole pictures a stream has to send in a minute when one of ten who watch does this every 50 ms.
fn keys(f: impl Fn(&mut Spread, &Tag, Instant)) -> usize {
    let start = Instant::now();
    let want = Want { level: 0, plays: 1 };
    let seats: BTreeMap<_, _> = (1..=10).map(|i| (who(i), Seat { want, via: None, helps: true })).collect();
    let mut s = Spread::new(who(0), 100_000, start);
    s.set(&seats, &[8000, 3000, 700], start);
    let (mut n, mut worst) = ([0; LEVELS], 0);
    for t in 0..60_000 / 50 {
        let now = start + Duration::from_millis(t * 50);
        s.look(now);
        for level in 0..LEVELS as u8 {
            if let Some((key, _)) = s.wants(level, now) {
                n[usize::from(level)] += usize::from(key);
                s.picture(level, key, (t * 50) as u32, now);
            }
        }
        f(&mut s, &tag(&who(3)), now);
        worst = worst.max(n.iter().sum());
    }
    println!("{n:?}");
    worst
}

#[test]
fn nobody_gets_whole_pictures_without_end() {
    let asks = keys(|s, t, now| s.broken(t, now));
    let nothing = keys(|s, t, now| s.nothing(t, None, now));
    let old = keys(|s, t, now| s.nothing(t, Some(0), now));
    println!("asked {asks}, nothing {nothing}, old {old}");
    assert!(asks.max(nothing).max(old) <= 35, "{asks}, {nothing} and {old} in a minute");
}
