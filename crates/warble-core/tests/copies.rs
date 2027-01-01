// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Something outside Warble copies its data, puts an old copy back or moves it: a cloned disk, a virtual machine that was
//! set back, a system backup, or a folder that is kept in step between two computers.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Pc, link};
use warble_core::api::Notice;
use warble_core::{Cmd, Event};
use warble_crypto::Hash;
use warble_sync::members::Role;
use warble_sync::store::Store;

fn device(p: &Pc) -> Hash {
    p.me.as_ref().unwrap().device
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// What a room looks like to one of them, a line for each thing. Nothing in it may depend on who looks.
fn looks(p: &Pc, room: Hash) -> Vec<String> {
    let (Some(r), Some(c)) = (p.rooms.get(&room), p.chats.get(&room)) else { return vec!["no room".into()] };
    let s = &r.settings;
    let name = |h: &Hash| p.people.get(h).map_or(format!("{h:?}"), |x| x.name.clone());
    let mut members: Vec<_> = r.members.iter().map(|(w, role)| format!("member {w:?} {role:?}")).collect();
    members.sort();
    let mut nicks: Vec<_> = r.nicks.iter().map(|(w, n, i)| format!("nick {w:?} {n:?} {i:?}")).collect();
    nicks.sort();
    let mut emoji: Vec<_> = r.emoji.iter().map(|(n, f, by)| format!("emoji {n} {:?} {by:?}", f.id)).collect();
    emoji.sort();
    let mut invites: Vec<_> =
        r.invites.iter().map(|i| format!("invite {:?} by {:?} used {}", i.id, i.by, i.used)).collect();
    invites.sort();
    let mut all = vec![format!("settings {s:?}"), format!("ready {} out {:?}", r.ready, r.out)];
    all.extend(members.into_iter().chain(nicks).chain(emoji).chain(invites));
    for m in &c.msgs {
        let notice = match &m.notice {
            Some(Notice::Named { .. } | Notice::TwoWays { .. }) => continue,
            Some(Notice::Joined { who, by, open, .. }) => format!("joined {who:?} by {by:?} open {open}"),
            Some(Notice::Removed { who, by, cleared, .. }) => {
                let mut who = who.clone();
                who.sort();
                format!("removed {who:?} by {by:?} {cleared}")
            }
            Some(n) => format!("{n:?}"),
            None => String::new(),
        };
        let files: Vec<_> = m.files.iter().map(|(f, _)| (&f.name, f.size)).collect();
        let about = format!("edited {} re {:?} {files:?} {:?}", m.edited, m.re, m.reactions);
        all.push(format!("msg {:?} {} {:?} {notice} {about}", m.id, name(&m.who), m.text));
    }
    all
}

/// Waits until the room looks the same to all of them, and stays like that.
#[track_caller]
fn same(what: &str, all: &mut [&mut Pc], room: Hash) {
    let (start, mut since) = (Instant::now(), Instant::now());
    loop {
        all.iter_mut().for_each(|p| drop(p.see()));
        let views: Vec<_> = all.iter().map(|p| looks(p, room)).collect();
        if views.iter().any(|v| *v != views[0]) {
            since = Instant::now();
            if start.elapsed() > Duration::from_secs(25) {
                for (p, v) in all.iter().zip(&views).skip(1) {
                    let (a, b): (BTreeSet<_>, BTreeSet<_>) = (views[0].iter().collect(), v.iter().collect());
                    eprintln!("==== {what}: {} against {}", all[0].name, p.name);
                    a.difference(&b).for_each(|l| eprintln!("  - {l}"));
                    b.difference(&a).for_each(|l| eprintln!("  + {l}"));
                    if a == b && views[0] != *v {
                        eprintln!("  the same lines in another order");
                        views[0].iter().zip(v).filter(|(x, y)| x != y).for_each(|(x, y)| eprintln!("  {x}\n    {y}"));
                    }
                }
                panic!("{what}: the copies differ");
            }
        } else if since.elapsed() > Duration::from_secs(2) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A copy of a folder, as a tool would take it that knows nothing of Warble.
fn copied(dir: &Path) -> PathBuf {
    let to = common::folder("copy");
    common::copy(dir, &to);
    to
}

fn open(name: &str, dir: PathBuf, room: Hash) -> Pc {
    let mut p = Pc::at(name, dir);
    p.until("the room is back", |p| p.rooms.contains_key(&room));
    p
}

#[track_caller]
fn in_order(p: &mut Pc, room: Hash) {
    p.until("the room has keys", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.out.is_none()));
}

/// Nobody sees anything twice.
#[track_caller]
fn once(p: &Pc, room: Hash) {
    let mut seen = BTreeSet::new();
    for m in &p.chats[&room].msgs {
        assert!(m.notice.is_some() || seen.insert(m.text.clone()), "{} sees {:?} twice", p.name, m.text);
    }
}

fn pair() -> (Pc, Pc, Hash) {
    common::log();
    let (mut ann, mut ben) = (Pc::person("Ann"), Pc::person("Ben"));
    let room = ann.make_room("Lounge");
    let l = ann.invite(room, true);
    ben.join(&l);
    ben.say(room, "first");
    ann.reads(room, "first");
    (ann, ben, room)
}

/// A cloned computer whose owner only reads on both. Nothing that they do gives the copy away.
#[test]
fn two_copies_that_only_read() {
    let (mut ann, ben, room) = pair();
    let (name, dir) = ben.off();
    let twin = copied(&dir);
    let (mut a, mut b) = (open(&name, dir, room), open("Twin", twin, room));
    for i in 0..12 {
        pause(1000);
        ann.say(room, &format!("to both {i}"));
    }
    pause(3000);
    for p in [&mut a, &mut b] {
        p.see();
    }
    a.reads(room, "to both 11");
    b.reads(room, "to both 11");
    in_order(&mut a, room);
    in_order(&mut b, room);
    a.say(room, "from a");
    b.say(room, "from b");
    for p in [&mut a, &mut b, &mut ann] {
        p.reads(room, "from a");
        p.reads(room, "from b");
        once(p, room);
    }
    same("after both", &mut [&mut ann, &mut a, &mut b], room);
}

/// A computer that is set back to the same state at every start, as in a school. Each time something is written before
/// anyone is there.
#[test]
fn set_back_every_day() {
    let (ann, ben, room) = pair();
    let (name, dir) = ben.off();
    let state = copied(&dir);
    let (her, home) = ann.off();
    let mut ann_dir = home;
    for day in 0..12 {
        let mut ben = open(&name, copied(&state), room);
        ben.say(room, &format!("day {day} alone"));
        ben.reads(room, &format!("day {day} alone"));
        pause(300);
        let mut ann = open(&her, std::mem::take(&mut ann_dir), room);
        ann.reads(room, &format!("day {day} alone"));
        let t = Instant::now();
        in_order(&mut ben, room);
        ben.until("new key", |p| day == 0 || p.me.as_ref().is_some_and(|m| m.devices.iter().any(|d| d.here)));
        // He keeps trying, as people do.
        let text = format!("day {day} together");
        while ann.msg(room, &text).is_none() {
            assert!(t.elapsed() < Duration::from_secs(40), "day {day}: it never gets there");
            if ben.msg(room, &text).is_none() {
                ben.say(room, &text);
            }
            for _ in 0..20 {
                pause(50);
                ann.see();
                ben.see();
            }
        }
        for d in 0..=day {
            for what in ["alone", "together"] {
                for p in [&mut ann, &mut ben] {
                    p.reads(room, &format!("day {d} {what}"));
                }
            }
        }
        same(&format!("day {day}"), &mut [&mut ann, &mut ben], room);
        drop(ben);
        ann_dir = ann.off().1;
    }
}

/// Someone with as many devices as they can have: one of them is set back, and has to take a new key.
#[test]
fn one_of_ten_is_set_back() {
    let (mut ann, mut ben, room) = pair();
    let mut all: Vec<Pc> = (0..9).map(|i| link(&mut ben, &format!("Laptop {i}"))).collect();
    all.iter_mut().for_each(|p| in_order(p, room));
    pause(1000);
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    ben.say(room, "later");
    ann.reads(room, "later");
    let was = device(&ben);
    drop(ben);
    let mut ben = open(&name, old, room);
    ben.until("a new key", |p| p.me.as_ref().is_some_and(|m| m.device != was && m.devices.len() == 10));
    in_order(&mut ben, room);
    ben.say(room, "one of ten");
    ann.reads(room, "one of ten");
    for p in &mut all {
        p.reads(room, "one of ten");
        p.until("ten devices", |p| p.me.as_ref().unwrap().devices.len() == 10);
    }
    same("ten", &mut [&mut ann, &mut ben], room);
}

/// The owner's computer is set back to before they removed someone, made someone an admin and let someone in.
#[test]
fn an_owner_is_set_back() {
    let (mut ann, mut ben, room) = pair();
    let mut cleo = Pc::person("Cleo");
    let l = ann.invite(room, true);
    cleo.join(&l);
    for p in [&mut ann, &mut ben] {
        p.until("Cleo is in", |p| p.rooms[&room].members.len() == 3);
    }
    let (name, dir) = ann.off();
    let old = copied(&dir);
    let mut ann = open(&name, dir, room);
    in_order(&mut ann, room);
    ann.send(Cmd::Remove { room, who: vec![cleo.id()], since: None });
    ben.until("Cleo is out", |p| p.rooms[&room].members.len() == 2);
    cleo.until("she is out", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
    ann.send(Cmd::SetRole { room, who: ben.id(), role: Role::Admin });
    ben.until("he is an admin", |p| p.rooms[&room].members.contains(&(p.id(), Role::Admin)));
    let mut dov = Pc::person("Dov");
    dov.join(&ann.invite(room, true));
    ann.say(room, "after");
    ben.reads(room, "after");
    dov.reads(room, "after");
    drop(ann);
    // Cleo is there as well, and only Ann's old copy still thinks that she belongs.
    let mut ann = open(&name, old, room);
    ann.say(room, "set back");
    ben.reads(room, "set back");
    dov.reads(room, "set back");
    ann.reads(room, "after");
    pause(3000);
    in_order(&mut ann, room);
    ann.say(room, "only for three");
    ben.reads(room, "only for three");
    dov.reads(room, "only for three");
    same("owner", &mut [&mut ann, &mut ben, &mut dov], room);
    pause(1000);
    cleo.see();
    assert!(cleo.msg(room, "only for three").is_none() && cleo.msg(room, "after").is_none());
    once(&ann, room);
}

/// What was deleted stays deleted when an old copy still has it.
#[test]
fn deleted_before_it_was_set_back() {
    let (mut ann, mut ben, room) = pair();
    ben.say(room, "a secret");
    ben.say(room, "a mistake");
    ann.reads(room, "a secret");
    ann.reads(room, "a mistake");
    ben.reads(room, "a mistake");
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    let m = ben.reads(room, "a secret").id;
    ben.send(Cmd::Delete { chat: room, msg: m });
    let m = ben.reads(room, "a mistake").id;
    ben.send(Cmd::Edit { chat: room, msg: m, text: "put right".into() });
    ann.until("it is gone", |p| p.msg(room, "a secret").is_none() && p.msg(room, "put right").is_some());
    drop(ben);
    let mut ben = open(&name, old, room);
    ben.until("it is gone here as well", |p| p.msg(room, "a secret").is_none() && p.msg(room, "put right").is_some());
    in_order(&mut ben, room);
    ben.say(room, "last");
    ann.reads(room, "last");
    same("deleted", &mut [&mut ann, &mut ben], room);
}

/// What someone did after the copy that only friends and the copy of the lists can tell: another room, and a block.
#[test]
fn a_room_and_a_block_after_the_copy() {
    let (mut ann, ben, room) = pair();
    let mut cleo = Pc::person("Cleo");
    cleo.join(&ann.invite(room, true));
    // By now his friends hold a first copy of his lists.
    pause(2500);
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    let den = ann.make_room("Den");
    ben.join(&ann.invite(den, true));
    ben.say(den, "in the den");
    ann.reads(den, "in the den");
    ben.send(Cmd::Block { who: cleo.id(), yes: true });
    let hers = cleo.id();
    ben.until("she is blocked", |p| p.people.get(&hers).is_some_and(|x| x.blocked));
    ben.send(Cmd::Name("Benny".into()));
    // The copy of his lists goes out every 30 seconds at most.
    pause(33_000);
    ben.say(room, "later");
    ann.reads(room, "later");
    drop(ben);
    let mut ben = open(&name, old, room);
    ben.reads(room, "later");
    in_order(&mut ben, room);
    pause(20_000);
    ben.see();
    let blocked = ben.people.get(&hers).is_some_and(|x| x.blocked);
    let back = ben.rooms.get(&den).map(|r| (r.ready, r.out));
    assert!(blocked && back.is_some_and(|b| b.0));
    ben.reads(den, "in the den");
    ben.say(den, "back in the den");
    ann.reads(den, "back in the den");
    assert_eq!(ben.me.as_ref().unwrap().name, "Benny");
    same("den", &mut [&mut ann, &mut ben], den);
}

/// Nothing was written after the copy, but others came and went, so the keys of the room are others.
#[test]
fn set_back_to_old_keys() {
    let (mut ann, ben, room) = pair();
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    for n in ["Cleo", "Dov", "Eva", "Finn", "Gus"] {
        let mut x = Pc::person(n);
        x.join(&ann.invite(room, true));
        x.until("Ben is known", |p| p.rooms[&room].members.len() >= 3);
        x.send(Cmd::LeaveRoom { room, delete: true });
        ann.until("out again", |p| p.rooms[&room].members.len() == 2);
    }
    ben.until("two are left", |p| p.rooms[&room].members.len() == 2);
    ann.say(room, "new keys");
    ben.reads(room, "new keys");
    drop(ben);
    let mut ben = open(&name, old, room);
    ben.reads(room, "new keys");
    in_order(&mut ben, room);
    ben.say(room, "here");
    ann.reads(room, "here");
    ann.say(room, "good");
    ben.reads(room, "good");
    same("keys", &mut [&mut ann, &mut ben], room);
}

/// They left the room after the copy was made.
#[test]
fn left_before_it_was_set_back() {
    for delete in [false, true] {
        let (mut ann, ben, room) = pair();
        let (name, dir) = ben.off();
        let old = copied(&dir);
        let mut ben = open(&name, dir, room);
        in_order(&mut ben, room);
        ben.send(Cmd::LeaveRoom { room, delete });
        ann.until("he is out", |p| p.rooms[&room].members.len() == 1);
        ben.off();
        let mut ben = open(&name, old, room);
        ben.say(room, "am I here");
        ben.until("he is out as well", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
        let l = ann.invite(room, true);
        ben.join(&l);
        ben.say(room, "back");
        ann.reads(room, "back");
        ann.say(room, "hello");
        ben.reads(room, "hello");
        same("left", &mut [&mut ann, &mut ben], room);
    }
}

/// Two copies ran at once, and then the old backup is put back in place of one of them.
#[test]
fn set_back_after_two_copies() {
    let (mut ann, ben, room) = pair();
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    for i in 0..3 {
        ben.say(room, &format!("later {i}"));
        ann.reads(room, &format!("later {i}"));
    }
    let (_, dir) = ben.off();
    let second = copied(&dir);
    let (mut a, mut b) = (open(&name, dir, room), open("Twin", second, room));
    a.say(room, "from first");
    b.say(room, "from second");
    for p in [&mut ann, &mut a, &mut b] {
        p.reads(room, "from first");
        p.reads(room, "from second");
    }
    a.off();
    b.off();
    let mut ben = open(&name, old, room);
    for t in ["later 0", "later 2", "from first", "from second"] {
        ben.reads(room, t);
    }
    in_order(&mut ben, room);
    ben.say(room, "after all");
    ann.reads(room, "after all");
    same("2803", &mut [&mut ann, &mut ben], room);
}

/// With the keys locked by a passphrase, a copy can't get itself a new key until someone unlocks them.
#[test]
fn set_back_with_a_lock() {
    use warble_core::api::Opens;
    let (mut ann, ben, room) = pair();
    let open_it = || Opens::Passphrase(common::secret("a long enough passphrase"));
    ben.send(Cmd::WordsSaved(Some(open_it())));
    pause(4000);
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    ben.say(room, "later");
    ann.reads(room, "later");
    drop(ben);
    let mut ben = open(&name, old, room);
    ben.hear("it asks for the passphrase", |e| matches!(e, Event::NeedsLock).then_some(()));
    ben.say(room, "while locked");
    pause(2000);
    ben.see();
    ann.see();
    let was = device(&ben);
    ben.send(Cmd::Unlock(open_it()));
    ben.until("a new key", |p| device(p) != was);
    in_order(&mut ben, room);
    ben.say(room, "unlocked");
    ann.reads(room, "unlocked");
    ben.reads(room, "later");
    same("lock", &mut [&mut ann, &mut ben], room);
}

/// A folder is copied while Warble runs, one file after the other.
#[test]
fn copied_while_it_runs() {
    let (mut ann, ben, room) = pair();
    // All of him may still be in the second file, and a copy that lost that is beyond repair.
    let (name, dir) = ben.off();
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    let mut copies = vec![];
    // Whether the two files of a copy still fit is a matter of luck, so there are more of them until one is torn.
    let mut torn = false;
    let (mut last, mut said) = (String::new(), 0);
    for i in 0..30 {
        if i >= 6 && torn {
            break;
        }
        for k in 0..8 {
            ben.say(room, &format!("while {i} {k}"));
        }
        // The database first and its second file a moment later, or the other way round.
        let to = common::folder("live");
        std::fs::create_dir_all(&to).unwrap();
        let mut two = ["warble.db", "warble.db-wal"];
        if i % 2 == 1 {
            two.reverse();
        }
        for (k, f) in two.into_iter().enumerate() {
            std::fs::copy(ben.dir.join(f), to.join(f)).unwrap();
            pause(150);
            // In most of them, the second file goes into the first one in between, which also puts that in a new order,
            // and then a new second file begins.
            if k == 0 && !(4..6).contains(&i) {
                let s = Store::open(&ben.dir.join("warble.db"), &common::key(&ben.dir)).unwrap();
                s.shrink().unwrap();
                drop(s);
                let wal = std::fs::metadata(ben.dir.join("warble.db-wal")).unwrap().len();
                println!("copy {i}: {} first, the second file now has {wal} bytes", two[0]);
                for n in 0..8 {
                    ben.say(room, &format!("between {i} {n}"));
                }
            }
        }
        let look = copied(&to);
        torn |= Store::mend(&look.join("warble.db"), &common::key(&look), "account").is_ok_and(|t| t);
        // Only those from the beginning, and the first one that is torn, have to go on.
        if i < 6 || torn {
            copies.push(to);
        }
        last = format!("while {i} 7");
        said += 16;
    }
    // Nobody's messages show faster than one a second for long, and it takes more of them until a copy is torn on some
    // computers than on others.
    ann.within(90 + said, "the last one", |p| p.msg(room, &last).is_some());
    drop(ben);
    let mut mended = 0;
    for (i, c) in copies.into_iter().enumerate() {
        let mut ben = open("Ben", c, room);
        let kept = ben.dir.join("warble.db-wal-kept").exists();
        println!("copy {i}: mended {kept}");
        mended += usize::from(kept);
        ben.reads(room, &last);
        in_order(&mut ben, room);
        ben.say(room, &format!("copy {i}"));
        ann.reads(room, &format!("copy {i}"));
        same("live", &mut [&mut ann, &mut ben], room);
        once(&ben, room);
    }
    assert!(mended > 0, "none of the copies was torn");
}

/// The copy was taken at the very moment when the device had its new key and was about to begin again with that. It is put
/// back once that key has been in use.
#[test]
fn copied_as_it_begins_again() {
    let (mut ann, ben, room) = pair();
    let (name, dir) = ben.off();
    let old = copied(&dir);
    let mut ben = open(&name, dir, room);
    in_order(&mut ben, room);
    ben.say(room, "later");
    ann.reads(room, "later");
    let was = device(&ben);
    drop(ben);
    let mut ben = open(&name, old, room);
    let begins = |c: &PathBuf| {
        let s = Store::open(&c.join("warble.db"), &common::key(c)).ok()?;
        s.get::<bool>("begin again").ok().flatten().filter(|b| *b)
    };
    let end = Instant::now() + Duration::from_secs(40);
    let copy = loop {
        assert!(Instant::now() < end, "it never begins again");
        let c = common::folder("moment");
        std::fs::create_dir_all(&c).unwrap();
        let done = ["warble.db", "warble.db-wal"].map(|f| std::fs::copy(ben.dir.join(f), c.join(f)).is_ok());
        let look = copied(&c);
        if done == [true; 2] && begins(&look).is_some() {
            break c;
        }
        pause(20);
    };
    ben.until("a new key", |p| p.me.as_ref().is_some_and(|m| m.device != was));
    in_order(&mut ben, room);
    let new = device(&ben);
    ben.say(room, "with the new key");
    ann.reads(room, "with the new key");
    drop(ben);
    let mut ben = open(&name, copy, room);
    ben.say(room, "set back again");
    ann.reads(room, "set back again");
    ben.reads(room, "with the new key");
    ben.until("another key", |p| p.me.as_ref().is_some_and(|m| m.device != new && m.device != was));
    in_order(&mut ben, room);
    ben.say(room, "and on");
    ann.reads(room, "and on");
    same("begins", &mut [&mut ann, &mut ben], room);
    once(&ann, room);
}

/// A direct message and a laptop: one of the two devices is set back.
#[test]
fn a_laptop_is_set_back() {
    let (mut ann, mut ben, room) = pair();
    let laptop = link(&mut ben, "Laptop");
    let mut laptop = laptop;
    in_order(&mut laptop, room);
    let (name, dir) = laptop.off();
    let old = copied(&dir);
    let mut laptop = open(&name, dir, room);
    in_order(&mut laptop, room);
    let her = ann.id();
    laptop.send(Cmd::Direct(her));
    laptop.say(her, "just us");
    let him = ben.id();
    ann.until("a request or a chat", |p| p.chats.contains_key(&him) || !p.requests.is_empty());
    ann.send(Cmd::Request { who: him, yes: true });
    ann.reads(him, "just us");
    ann.say(him, "yes");
    laptop.reads(her, "yes");
    ben.reads(her, "yes");
    drop(laptop);
    let mut laptop = open(&name, old, room);
    laptop.reads(her, "yes");
    laptop.say(her, "set back");
    ann.reads(him, "set back");
    ben.reads(her, "set back");
    laptop.say(room, "here too");
    ann.reads(room, "here too");
    same("laptop", &mut [&mut ann, &mut ben, &mut laptop], room);
    ben.until("two devices", |p| p.me.as_ref().unwrap().devices.len() == 2);
}
