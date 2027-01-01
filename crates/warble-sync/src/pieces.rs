// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeps big values in pieces, so that a small change writes little.
//!
//! The keys of a room change with every message. With them stand the names and public keys of everyone who was there
//! lately, which is nearly a megabyte with ten devices and doesn't change at all. So such a value is cut into pieces, and
//! only those that are new are written. Where to cut depends only on the few letters before the cut, so a change moves the
//! cuts beside it and no others.

use std::collections::HashSet;
use std::sync::LazyLock;

use rusqlite::{Connection, OptionalExtension, params};
use warble_crypto::mls::State;

/// Anything smaller stays whole.
const BIG: usize = 16 << 10;
const LEAST: usize = 2 << 10;
const MOST: usize = 64 << 10;
/// A cut is where these bits of the sum are zero. With 13 of them, a piece has about 10 KB.
const CUT: u64 = ((1 << 13) - 1) << 51;

/// The first byte of what isn't a value as OpenMLS wrote it. Those are JSON, and their names begin with a word.
const MARK: u8 = 0;
const NAME: usize = 20;

type Result<T> = rusqlite::Result<T>;

/// A number for each byte that has nothing to do with the others.
static NUMBERS: LazyLock<[u64; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let h = blake3::derive_key("warble 2026 cuts between pieces", &[i as u8]);
        u64::from_le_bytes(std::array::from_fn(|i| h[i]))
    })
});

fn cut(value: &[u8]) -> Vec<&[u8]> {
    let numbers = &*NUMBERS;
    let (mut out, mut rest) = (Vec::with_capacity(value.len() / LEAST), value);
    while rest.len() > LEAST {
        let mut sum = 0u64;
        // The sum forgets a byte after 64 others.
        let at = rest[LEAST - 64..].iter().take(MOST - LEAST + 64).enumerate().position(|(i, b)| {
            sum = (sum << 1).wrapping_add(numbers[usize::from(*b)]);
            i >= 64 && sum & CUT == 0
        });
        let end = at.map_or(rest.len().min(MOST), |i| LEAST - 64 + i + 1);
        let (piece, more) = rest.split_at(end);
        out.push(piece);
        rest = more;
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// A piece is named by what is in it, and by the value that it belongs to, so that no two values share one.
fn name(of: &[u8], piece: &[u8]) -> [u8; NAME + 1] {
    let mut h = blake3::Hasher::new_derive_key("warble 2026 piece of a value");
    h.update(&(of.len() as u64).to_le_bytes()).update(of).update(piece);
    let mut out = [MARK; NAME + 1];
    h.finalize_xof().fill(&mut out[1..]);
    out
}

/// The names of the pieces, if this is a list of them.
fn list(value: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let (mark, names) = value.split_first()?;
    (*mark == MARK).then(|| names.chunks_exact(NAME))
}

/// The pieces that a value has now.
fn pieces(db: &Connection, room: i64, of: &[u8]) -> Result<HashSet<Vec<u8>>> {
    // The first byte says whether there is a list, so that a big value from an older version isn't read for nothing.
    let mut q =
        db.prepare_cached("SELECT value FROM mls WHERE room = ? AND name = ? AND substr(value, 1, 1) = x'00'")?;
    let v: Option<Vec<u8>> = q.query_row(params![room, of], |r| r.get(0)).optional()?;
    Ok(v.as_deref().and_then(list).into_iter().flatten().map(<[u8]>::to_vec).collect())
}

fn drop_pieces(db: &Connection, room: i64, old: &HashSet<Vec<u8>>) -> Result<()> {
    let mut q = db.prepare_cached("DELETE FROM mls WHERE room = ? AND name = ?")?;
    for p in old {
        q.execute(params![room, [&[MARK], &p[..]].concat()])?;
    }
    Ok(())
}

/// Writes a value, or takes it away. This has to happen in one go with everything else that belongs to it.
pub(crate) fn save(db: &Connection, room: i64, of: &[u8], value: Option<&[u8]>) -> Result<()> {
    let mut old = pieces(db, room, of)?;
    let Some(value) = value else {
        db.prepare_cached("DELETE FROM mls WHERE room = ? AND name = ?")?.execute(params![room, of])?;
        return drop_pieces(db, room, &old);
    };
    let mut add = db.prepare_cached("REPLACE INTO mls VALUES (?, ?, ?)")?;
    if value.len() <= BIG {
        add.execute(params![room, of, value])?;
        return drop_pieces(db, room, &old);
    }
    let mut names = vec![MARK];
    let mut here: HashSet<Vec<u8>> = HashSet::new();
    for piece in cut(value) {
        let n = name(of, piece);
        names.extend(&n[1..]);
        if here.insert(n[1..].to_vec()) && !old.remove(&n[1..]) {
            add.execute(params![room, &n[..], piece])?;
        }
    }
    add.execute(params![room, of, names])?;
    drop_pieces(db, room, &old)
}

/// All values of a room, or none if a piece is missing. The keys are lost then, and the others let this device in anew.
pub(crate) fn load(db: &Connection, room: i64) -> Result<State> {
    let mut q = db.prepare_cached("SELECT name, value FROM mls WHERE room = ?")?;
    let rows = q.query_map([room], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<(Vec<u8>, Vec<u8>)>>>()?;
    let (pieces, mut all): (State, State) = rows.into_iter().partition(|(n, _)| n.first() == Some(&MARK));
    for value in all.values_mut() {
        let Some(names) = list(value) else { continue };
        let whole = names.map(|n| Some(&pieces.get(&[&[MARK], n].concat())?[..])).collect::<Option<Vec<_>>>();
        let Some(whole) = whole else {
            tracing::error!("a part of the keys of a room is missing");
            return Ok(State::new());
        };
        *value = whole.concat();
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text like the values that OpenMLS writes: numbers without a pattern, and the same few words again and again.
    fn text(seed: u8, len: usize) -> Vec<u8> {
        let mut r = blake3::Hasher::new().update(&[seed]).finalize_xof();
        let mut out = String::new();
        let mut key = [0; 48];
        while out.len() < len {
            r.fill(&mut key);
            out += &format!("{{\"secret\":{{\"vec\":{key:?}}},\"past\":[null,null,null,null]}},");
        }
        out.truncate(len);
        out.into_bytes()
    }

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE mls (room INTEGER, name BLOB, value BLOB, PRIMARY KEY (room, name))").unwrap();
        db
    }

    fn rows(db: &Connection) -> i64 {
        db.query_row("SELECT count(*) FROM mls", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn pieces_make_the_whole() {
        for len in [0, 1, LEAST - 1, LEAST, LEAST + 1, MOST, MOST + 1, 700_000] {
            let t = text(1, len);
            let c = cut(&t);
            assert_eq!(c.concat(), t);
            let whole = c.split_last().map_or(&[][..], |(_, w)| w);
            assert!(whole.iter().all(|p| p.len() > LEAST && p.len() <= MOST));
            assert!(c.iter().all(|p| !p.is_empty()));
        }
        // Where nothing changes for long, there is no good place, and a cut comes anyway.
        assert_eq!(cut(&vec![b'0'; 3 * MOST]).len(), 3);
        let t = text(2, 4 << 20);
        let average = t.len() / cut(&t).len();
        assert!((6 << 10..16 << 10).contains(&average), "{average}");
    }

    #[test]
    fn a_small_change_writes_little() {
        let was = text(3, 800_000);
        let old: HashSet<_> = cut(&was).into_iter().collect();
        for at in (0..was.len() - 200).step_by(9_973) {
            for (out, new) in [(60, &b"1,2,3"[..]), (0, b"something new"), (5, b"abcde"), (170, b"")] {
                let mut now = was.clone();
                now.splice(at..at + out, new.iter().copied());
                let new: Vec<_> = cut(&now).into_iter().filter(|p| !old.contains(p)).collect();
                assert!(new.len() <= 6, "{} pieces at {at}", new.len());
            }
        }
    }

    #[test]
    fn what_is_saved_comes_back() {
        let db = db();
        // As older versions wrote it.
        let (a, b) = (text(4, 300_000), text(5, 40_000));
        db.execute("INSERT INTO mls VALUES (1, x'61', ?)", [&a]).unwrap();
        db.execute("INSERT INTO mls VALUES (2, x'61', ?)", [&b]).unwrap();
        db.execute("INSERT INTO mls VALUES (1, CAST('small' AS BLOB), x'7b7d')", []).unwrap();
        let get = |room, of: &str| load(&db, room).unwrap().remove(of.as_bytes());
        assert_eq!((get(1, "a"), get(2, "a")), (Some(a.clone()), Some(b.clone())));
        // The same text in two values, and twice in one.
        let twice = [&a[..], &a[..]].concat();
        for of in [&b"a"[..], b"b"] {
            save(&db, 1, of, Some(&twice)).unwrap();
        }
        assert_eq!((get(1, "a"), get(1, "b"), get(2, "a")), (Some(twice.clone()), Some(twice.clone()), Some(b)));
        let many = rows(&db);
        assert!(many > 20);
        save(&db, 1, b"a", Some(&a)).unwrap();
        assert!(rows(&db) <= many);
        assert_eq!((get(1, "a"), get(1, "b")), (Some(a.clone()), Some(twice)));
        // Nothing stays behind.
        save(&db, 1, b"b", None).unwrap();
        assert_eq!(get(1, "b"), None);
        save(&db, 1, b"a", Some(b"[1]")).unwrap();
        assert_eq!((get(1, "a"), get(1, "small").is_some()), (Some(b"[1]".to_vec()), true));
        assert_eq!(rows(&db), 3);
        save(&db, 1, b"a", None).unwrap();
        save(&db, 1, b"never", None).unwrap();
        assert_eq!(rows(&db), 2);
        // Without one piece the others are of no use.
        save(&db, 1, b"a", Some(&a)).unwrap();
        db.execute("DELETE FROM mls WHERE name = (SELECT max(name) FROM mls WHERE substr(name, 1, 1) = x'00')", [])
            .unwrap();
        assert_eq!((load(&db, 1).unwrap().len(), get(2, "a").is_some()), (0, true));
    }
}
