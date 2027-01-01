// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Measures how long the database takes for a room with a long history: `history <file> [messages]`. The file is made
//! if it isn't there, and can be used again.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use warble_crypto::Hash;
use warble_sync::log::{Item, Link, Moment, What, body_hash, write_body};
use warble_sync::store::Store;

const WORDS: [&str; 24] = [
    "bridge", "tower", "soup", "map", "camp", "later", "same", "time", "tomorrow", "harbor", "ramps", "gone", "north",
    "door", "chest", "maps", "stream", "sound", "wait", "sure", "again", "nice", "round", "late",
];
const YEAR: i64 = 365 * 24 * 3_600_000;
const NOW: i64 = 1_790_000_000_000;

fn item(room: u8, place: u64, ms: i64, what: &What) -> Item {
    let body = write_body(what);
    let link = Link {
        room: Hash([room; 48]),
        by: Hash([(place % 100) as u8; 48]),
        place,
        prev: Hash::ZERO,
        epoch: Hash::ZERO,
        at: Moment { ms, tick: 0 },
        ahead: 0,
        body: body_hash(&body),
    };
    Item { link, body: Some(Arc::new(body)) }
}

fn text(i: u64) -> String {
    let count = 3 + i * 7 % 20;
    let word = |k: u64| WORDS[((i * 31 + k * k * 17 + i / 7 * k) % 24) as usize];
    let mut t: Vec<&str> = (0..count).map(word).collect();
    if i % 5000 == 77 {
        t.push("lighthouse");
    }
    t.join(" ")
}

fn fill(s: &Store, count: u64) {
    for r in 0..60u8 {
        let n = s.add_room(&Hash([r; 48])).unwrap();
        let count = if r == 0 { count } else { count / 100 };
        s.together::<_, warble_sync::store::StoreError>(|| {
            for i in 0..count {
                let ms = NOW - 3 * YEAR + (3 * YEAR / count as i64) * i as i64;
                let it = item(r, i, ms, &What::text(&text(i)));
                s.save_op(n, &it, ms, true, true)?;
                if i % 6 == 0 {
                    let on = it.link.hash();
                    let react = What::React { of: on, emoji: "👍".into(), on: true };
                    s.save_op(n, &item(r, count + i, ms + 1000, &react), ms, true, true)?;
                }
            }
            Ok(())
        })
        .unwrap();
    }
}

fn time<T>(name: &str, mut f: impl FnMut() -> T) -> T {
    let mut all = vec![];
    let mut out = None;
    for _ in 0..5 {
        let t = Instant::now();
        out = Some(f());
        all.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!("{name:<36} first {:8.2} ms, then {:8.2} ms", all[0], all[1..].iter().copied().fold(f64::MAX, f64::min));
    out.unwrap()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("a file");
    let count = args.next().map_or(100_000, |c| c.parse().expect("a number"));
    let new = !Path::new(&path).exists();
    let t = Instant::now();
    let s = Store::open(Path::new(&path), &[7; 32]).unwrap();
    println!("opened in {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    if new {
        let t = Instant::now();
        fill(&s, count);
        println!("filled in {:.1} s", t.elapsed().as_secs_f64());
    }
    let end = (Moment { ms: i64::MAX, tick: u32::MAX }, Hash([255; 48]));
    let newest = time("the newest 60", || s.before(1, end, NOW, 60).unwrap());
    let mut at = newest.last().map(|o| (o.link.at, o.hash)).unwrap();
    time("60 before those", || s.before(1, at, NOW, 60).unwrap());
    at.0.ms = NOW - 2 * YEAR;
    time("60 from two years ago", || s.before(1, at, NOW, 60).unwrap());
    time("60 after that", || s.after(1, at, NOW, 60).unwrap());
    time("what changed 180 messages", || {
        for o in newest.iter().cycle().take(180) {
            s.about(1, &o.hash).unwrap();
        }
    });
    for words in ["b", "bridge", "bridge tower", "lighthouse", "nothing like it"] {
        let hits = time(&format!("search “{words}”"), || s.search(words, None, NOW, 200).unwrap());
        println!("    {} hits", hits.len());
    }
    time("search one room for “lighthouse”", || s.search("lighthouse", Some(1), NOW, 200).unwrap());
}
