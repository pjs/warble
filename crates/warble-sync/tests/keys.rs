// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The keys of a room on the disk: they change with every message, so writing them has to be cheap, and a crash at any
//! moment has to leave either the old ones or the new ones.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use warble_crypto::hybrid::{Key, Public, Seed};
use warble_crypto::identity::{device_id, key_print};
use warble_crypto::mls::{Group, MemberKey, Ticket};
use warble_crypto::{Error, Hash, hex, pack, unpack};
use warble_sync::store::Store;

const KEY: [u8; 32] = [7; 32];
const PRINT: Hash = Hash([1; 48]);

struct Pc {
    key: MemberKey,
    group: Group,
}

impl Pc {
    fn say(&mut self, text: &str) -> Vec<u8> {
        self.group.seal(&self.key, b"", text.as_bytes()).unwrap()
    }
}

fn id(k: &Key) -> Hash {
    device_id(&Hash::ZERO, &key_print(k.public()))
}

/// As many devices in one group, the first of them alone at first and each of the others let in by the one before.
fn room(n: u8) -> Vec<Pc> {
    let keys: Vec<_> = (0..n).map(|i| Key::from_seed(&Seed([i + 1; 32]))).collect();
    let ids: HashMap<Hash, Public> = keys.iter().map(|k| (id(k), k.public().clone())).collect();
    let devices = |d: &Hash| ids.get(d).cloned();
    let mut all: Vec<Pc> = vec![];
    for k in &keys {
        let key = MemberKey::new(id(k), k);
        let Some(last) = all.last_mut() else {
            let group = Group::create(&key, b"room", Some(&PRINT)).unwrap();
            all.push(Pc { key, group });
            continue;
        };
        let t = Ticket::new(&key).unwrap();
        let made = last.group.change(&last.key, &[t.package().to_vec()], &[], Some(&PRINT)).unwrap();
        last.group.keep().unwrap();
        let group = Group::join(b"room", t, &made.welcome.unwrap(), &devices, |_, _| Ok(())).unwrap();
        let before = all.len() - 1;
        for p in &mut all[..before] {
            let staged = p.group.read_commit(&made.commit, &devices).unwrap();
            p.group.apply(staged).unwrap();
        }
        all.push(Pc { key, group });
    }
    all
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("warble-keys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The database without anything that Warble does around it.
fn raw(d: &Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(d.join("a.db")).unwrap();
    c.pragma_update(None, "key", format!("x'{}'", hex(&KEY))).unwrap();
    c
}

fn save(s: &Store, room: i64, g: &mut Group) {
    s.save_group(room, &g.changes().unwrap()).unwrap();
    g.saved();
}

fn written(db: &Path) -> u64 {
    std::fs::metadata(db.with_extension("db-wal")).map_or(0, |m| m.len())
}

#[test]
fn a_message_writes_little() {
    let d = dir("little");
    let mut all = room(10);
    let mut me = all.remove(0).group;
    let db = d.join("a.db");
    let s = Store::open(&db, &KEY).unwrap();
    let n = s.add_room(&PRINT).unwrap();
    save(&s, n, &mut me);
    let whole: usize = me.state().values().map(Vec::len).sum();
    let mut last = vec![];
    for round in 0..3 {
        for p in &mut all {
            last = p.say("hello");
            let before = written(&db);
            me.open(&last).unwrap();
            save(&s, n, &mut me);
            let now = written(&db).saturating_sub(before);
            assert!(now < 150_000, "{now} of {whole} bytes in round {round}");
        }
    }
    assert_eq!(s.group(n).unwrap(), me.state());
    drop(s);
    // Another start of the program goes on right there.
    let mut again = Group::load(b"room", Store::open(&db, &KEY).unwrap().group(n).unwrap()).unwrap();
    assert!(again.open(&last).is_err());
    let next = all[3].say("next");
    assert_eq!(again.open(&next).unwrap().text, b"next");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_full_disk_keeps_the_old_keys() {
    let d = dir("full");
    let mut all = room(10);
    let mut me = all.remove(0).group;
    let s = Store::open(&d.join("a.db"), &KEY).unwrap();
    let n = s.add_room(&PRINT).unwrap();
    save(&s, n, &mut me);
    s.set_full(true).unwrap();
    let mut last = me.state();
    for i in 0..100 {
        let m = all[i % 9].say("hello");
        me.open(&m).unwrap();
        // Some still fit where others were taken away.
        if s.save_group(n, &me.changes().unwrap()).is_err() {
            break;
        }
        me.saved();
        last = me.state();
    }
    s.set_full(false).unwrap();
    // The old ones are all there, and what could be written now doesn't go with them.
    assert!(last != me.state() && s.group(n).unwrap() == last);
    let m = all[0].say("hello again");
    assert!(matches!(me.open(&m), Err(Error::Unsaved)) && matches!(me.changes(), Err(Error::Unsaved)));
    let mut me = Group::load(b"room", last).unwrap();
    me.open(&m).unwrap();
    save(&s, n, &mut me);
    assert!(s.group(n).unwrap() == me.state());
    let _ = std::fs::remove_dir_all(d);
}

/// Without one of its pieces, a value is of no use. The keys count as lost then, instead of being half there.
#[test]
fn a_lost_piece_loses_the_keys() {
    let d = dir("lost");
    let mut me = room(10).remove(0).group;
    let s = Store::open(&d.join("a.db"), &KEY).unwrap();
    let n = s.add_room(&PRINT).unwrap();
    save(&s, n, &mut me);
    let c = raw(&d);
    let names: Vec<Vec<u8>> = {
        let mut q = c.prepare("SELECT name FROM mls WHERE substr(name, 1, 1) = x'00'").unwrap();
        q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert!(names.len() > 20);
    for name in names {
        let value: Vec<u8> = c.query_row("SELECT value FROM mls WHERE name = ?", [&name], |r| r.get(0)).unwrap();
        c.execute("DELETE FROM mls WHERE name = ?", [&name]).unwrap();
        assert!(s.group(n).unwrap().is_empty());
        c.execute("INSERT INTO mls VALUES (?, ?, ?)", (n, &name, value)).unwrap();
    }
    assert!(s.group(n).unwrap() == me.state());
    let _ = std::fs::remove_dir_all(d);
}

/// The database writes into a second file first. Keys that were used are gone from there as well once it is quiet.
#[test]
fn used_keys_go_away() {
    let d = dir("used");
    let mut all = room(4);
    let mut me = all.remove(0).group;
    let s = Store::open(&d.join("a.db"), &KEY).unwrap();
    let n = s.add_room(&PRINT).unwrap();
    save(&s, n, &mut me);
    s.forget(Duration::from_secs(60)).unwrap();
    assert!(written(&d.join("a.db")) > 0);
    s.forget(Duration::ZERO).unwrap();
    assert_eq!(written(&d.join("a.db")), 0);
    me.open(&all[0].say("hello")).unwrap();
    save(&s, n, &mut me);
    assert!(written(&d.join("a.db")) > 0);
    assert!(s.group(n).unwrap() == me.state());
    let _ = std::fs::remove_dir_all(d);
}

/// Reads messages and keeps the keys until someone kills it. Only the test below calls it, in a process of its own.
#[test]
fn reads_until_it_is_killed() {
    let Ok(d) = std::env::var("WARBLE_READS") else { return };
    let d = PathBuf::from(d);
    let s = Store::open(&d.join("a.db"), &KEY).unwrap();
    let mut me = Group::load(b"room", s.group(1).unwrap()).unwrap();
    let from: usize = std::env::var("WARBLE_FROM").unwrap().parse().unwrap();
    let all: Vec<Vec<u8>> = unpack(&std::fs::read(d.join("messages")).unwrap()).unwrap();
    for (i, m) in all.iter().enumerate().skip(from) {
        me.open(m).unwrap();
        save(&s, 1, &mut me);
        println!("read {i}");
    }
}

#[test]
fn a_crash_at_any_moment() {
    let d = dir("crash");
    let mut all = room(10);
    let me = all.remove(0).group;
    assert_eq!(Store::open(&d.join("a.db"), &KEY).unwrap().add_room(&PRINT).unwrap(), 1);
    // As an older version left it: every value whole.
    let old = raw(&d);
    for (name, value) in me.state() {
        old.execute("INSERT INTO mls VALUES (1, ?, ?)", (name, value)).unwrap();
    }
    drop(old);
    let messages: Vec<Vec<u8>> = (0..600).map(|i| all[i % 9].say(&i.to_string())).collect();
    std::fs::write(d.join("messages"), pack(&messages)).unwrap();
    let mut next = 0;
    for round in 0u64..12 {
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["reads_until_it_is_killed", "--exact", "--nocapture"])
            .envs([("WARBLE_READS", d.to_str().unwrap()), ("WARBLE_FROM", &next.to_string())])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(c.stdout.take().unwrap()).lines();
        let read = |l: String| l.split_once("read ").map(|(_, n)| n.parse::<usize>().unwrap());
        // Let it get going, and then end it somewhere in the middle of its work.
        let first = out.by_ref().map_while(Result::ok).find_map(read).unwrap();
        assert_eq!(first, next);
        std::thread::sleep(Duration::from_micros(round * 7_919 % 40_000));
        c.kill().unwrap();
        let last = out.map_while(Result::ok).filter_map(read).last().unwrap_or(first);
        c.wait().unwrap();
        let s = Store::open(&d.join("a.db"), &KEY).unwrap();
        let mut g = Group::load(b"room", s.group(1).unwrap()).unwrap();
        // What it said it had read is on the disk. The one after that may be too.
        for m in &messages[next..=last] {
            assert!(g.open(m).is_err());
        }
        next = last + 1;
        if messages.get(next).is_some_and(|m| g.open(m).is_err()) {
            next += 1;
        }
        // A fast computer may get through all of them before the last round.
        if next == messages.len() {
            break;
        }
    }
    assert!(next >= 12);
    let _ = std::fs::remove_dir_all(d);
}

/// A disk that fails for a moment, such as one on the network, is not to keep Warble from saving until it is restarted.
#[test]
fn a_read_that_failed_once_is_over_when_opened_anew() {
    let dir = std::env::temp_dir().join(format!("warble-reopen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.db");
    let s = Store::open(&path, &[7; 32]).unwrap();
    for n in 0..200 {
        s.set(&format!("name {n}"), &vec![n as u8; 2000]).unwrap();
    }
    s.shrink().unwrap();
    drop(s);
    let good = std::fs::read(&path).unwrap();
    let mut s = Store::open(&path, &[7; 32]).unwrap();
    // Everything after the first pages can't be read, and then it can again.
    let bad: Vec<u8> = good.iter().enumerate().map(|(i, b)| if i < good.len() / 2 { *b } else { !b }).collect();
    write_over(&path, &bad);
    assert!((0..200).any(|n| s.get::<Vec<u8>>(&format!("name {n}")).is_err()));
    write_over(&path, &good);
    assert!(s.set("new", &1).is_err(), "if this works by itself now, nothing has to be opened anew");
    s.reopen().unwrap();
    s.set("new", &1).unwrap();
    for n in 0..200 {
        assert_eq!(s.get(&format!("name {n}")).unwrap(), Some(vec![n as u8; 2000]));
    }
    // One that is gone isn't made anew, because an empty one would take its place.
    drop(s);
    let mut s = Store::open(&dir.join("b.db"), &[7; 32]).unwrap();
    if std::fs::remove_file(dir.join("b.db")).is_ok() {
        assert!(s.reopen().is_err());
        assert!(!dir.join("b.db").exists());
    }
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Changes what is in a file while something has it open.
fn write_over(path: &std::path::Path, b: &[u8]) {
    use std::io::Write;
    std::fs::File::options().write(true).open(path).unwrap().write_all(b).unwrap();
}
