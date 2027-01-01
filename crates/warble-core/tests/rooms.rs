// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::collections::BTreeSet;

use common::{Pc, config};
use warble_core::api::{Attach, Have, Joining, MsgView, Notice, Opens, Pick, Reach, RoomSet, Safe, Tell, Wait};
use warble_core::links::RoomLink;
use warble_core::{Cmd, Config, Core, Event};
use warble_crypto::Hash;
use warble_net::pretend::{set_cut, set_delay};
use warble_sync::log::{FileKind, What};
use warble_sync::members::Role;
use warble_sync::store::{OpKind, Store, StoreError};

fn two(history: bool) -> (Pc, Pc, Hash) {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, history);
    bob.join(&link);
    alice.until("he is online", |p| p.people.get(&bob.id()).is_some_and(|b| b.online));
    bob.until("she is online", |p| p.people.get(&alice.id()).is_some_and(|a| a.online));
    (alice, bob, room)
}

#[test]
fn what_people_do_with_messages() {
    let (mut alice, mut bob, room) = two(true);
    alice.say(room, "helo");
    let m = bob.reads(room, "helo").id;
    alice.reads(room, "helo");
    alice.send(Cmd::Edit { chat: room, msg: m, text: "hello".into() });
    assert!(bob.reads(room, "hello").edited);
    bob.send(Cmd::React { chat: room, msg: m, emoji: "👋".into(), yes: true });
    let who = bob.id();
    alice.until("he waves", |p| p.msg(room, "hello").is_some_and(|m| m.reactions == [("👋".to_owned(), vec![who])]));
    bob.send(Cmd::Say { chat: room, text: "hi yourself".into(), re: Some(m), files: vec![], post: 0 });
    assert_eq!(alice.reads(room, "hi yourself").re, Some(m));
    // Nobody may change what someone else said.
    bob.send(Cmd::Edit { chat: room, msg: m, text: "I am silly".into() });
    bob.send(Cmd::Delete { chat: room, msg: m });
    bob.say(room, "tried it");
    alice.reads(room, "tried it");
    assert!(alice.msg(room, "hello").is_some());
    alice.send(Cmd::Delete { chat: room, msg: m });
    bob.until("it is gone", |p| p.chats[&room].msgs.iter().all(|x| x.id != m));
    bob.send(Cmd::Search { text: "yourself".into(), chat: None });
    let n = bob.hear("what was found", |e| match e {
        Event::Found { hits, .. } => Some(hits.len()),
        _ => None,
    });
    assert_eq!(n, 1);
}

/// A picture that was deleted by mistake comes back for everyone, and the same way for nobody twice.
#[test]
fn a_deleted_emoji_comes_back() {
    let (mut alice, mut bob, room) = two(true);
    let has = |p: &Pc| p.rooms.get(&room).is_some_and(|r| r.emoji.iter().any(|(n, ..)| n == "owl"));
    alice.send(Cmd::AddEmoji { room, name: "owl".into(), png: b"a picture".to_vec() });
    bob.until("he has the owl", |p| has(p));
    alice.send(Cmd::DeleteEmoji { room, name: "owl".into() });
    bob.until("the owl is gone", |p| !has(p));
    alice.send(Cmd::RestoreEmoji { room, name: "owl".into() });
    bob.until("the owl is back", |p| has(p));
    alice.until("for her too", |p| has(p));
}

/// Closed in the middle of a backup, Warble had left a copy of all it knows, which no one could open any more.
#[test]
fn nothing_stays_of_an_interrupted_backup() {
    common::log();
    let alice = Pc::person("Alice");
    let left = ["backup-0123456789abcdef.tmp", "backup-0123456789abcdef.tmp-wal", "restore-0123456789abcdef.tmp"];
    for name in left {
        std::fs::write(alice.dir.join(name), "half").unwrap();
    }
    std::fs::write(alice.dir.join("backup-of-mine"), "whole").unwrap();
    let mut alice = alice.again();
    alice.until("she is back", |p| p.me.is_some());
    assert!(left.iter().all(|n| !alice.dir.join(n).exists()));
    assert!(alice.dir.join("backup-of-mine").exists());
}

/// Two are deleted in a row, and the first one should come back.
#[test]
fn each_deleted_emoji_can_come_back() {
    let (mut alice, mut bob, room) = two(true);
    let has = |p: &Pc, name: &str| p.rooms.get(&room).is_some_and(|r| r.emoji.iter().any(|(n, ..)| n == name));
    for name in ["owl", "fox"] {
        alice.send(Cmd::AddEmoji { room, name: name.into(), png: name.as_bytes().to_vec() });
        alice.until("it is there", |p| has(p, name));
    }
    for name in ["owl", "fox"] {
        alice.send(Cmd::DeleteEmoji { room, name: name.into() });
    }
    bob.until("both are gone", |p| !has(p, "owl") && !has(p, "fox"));
    alice.send(Cmd::RestoreEmoji { room, name: "owl".into() });
    bob.until("the owl is back", |p| has(p, "owl") && !has(p, "fox"));
}

#[test]
fn what_nobody_gets_waits_for_nobody() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    alice.say(room, "just me");
    alice.reads(room, "just me");
    let link = alice.invite(room, false);
    bob.join(&link);
    // Long enough for a message to say what it waits for.
    std::thread::sleep(std::time::Duration::from_secs(4));
    alice.see();
    assert_eq!(alice.reads(room, "just me").wait, None);
    assert!(bob.msg(room, "just me").is_none());
}

#[test]
fn asking_for_an_invite_again_makes_no_other() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lounge");
    let secret = |l: &str| RoomLink::read(l).map(|l| l.secret).unwrap();
    let first = secret(&alice.invite(room, false));
    assert_eq!(secret(&alice.invite(room, false)), first);
    assert_ne!(secret(&alice.invite(room, true)), first);
    let mut alice = alice.again();
    assert_eq!(secret(&alice.invite(room, false)), first);
    alice.until("two invites", |p| p.rooms[&room].invites.len() == 2);
    let old: Vec<_> = alice.rooms[&room].invites.iter().filter(|i| !i.history).map(|i| i.id).collect();
    alice.send(Cmd::TurnOff { room, invite: old[0] });
    alice.until("it is off", |p| p.rooms[&room].invites.len() == 1);
    assert_ne!(secret(&alice.invite(room, false)), first);
}

#[test]
fn both_find_each_other_again() {
    let (alice, bob, room) = two(false);
    let (a, b) = (alice.id(), bob.id());
    let (mut alice, mut bob) = (alice.again(), bob.again());
    alice.until("he is back", |p| p.people.get(&b).is_some_and(|b| b.online));
    bob.until("she is back", |p| p.people.get(&a).is_some_and(|a| a.online));
    alice.say(room, "still there?");
    bob.reads(room, "still there?");
    bob.say(room, "of course");
    alice.reads(room, "of course");
}

#[test]
fn newcomers_learn_the_names() {
    let (mut alice, bob, room) = two(false);
    let link = alice.invite(room, false);
    let who = bob.id();
    drop(bob);
    alice.until("he is gone", |p| !p.people[&who].online);
    let mut carol = Pc::person("Carol");
    carol.join(&link);
    let named = |p: &Pc, who: &Hash, name: &str| p.people.get(who).is_some_and(|x| x.name == name);
    carol.until("she knows them both", |p| named(p, &alice.id(), "Alice") && named(p, &who, "Bob"));
    alice.send(Cmd::Nick { room, name: "Captain".into(), face: Pick::Same });
    // Right after a start, the people can be there a moment before the room is.
    let nick = |p: &Pc, who: &Hash, name: &str| {
        p.rooms.get(&room).is_some_and(|r| r.nicks.iter().any(|(w, n, _)| w == who && n == name))
    };
    carol.until("she has another name here", |p| nick(p, &alice.id(), "Captain"));
    let mut carol = carol.again();
    carol.until("she still knows", |p| named(p, &who, "Bob") && nick(p, &alice.id(), "Captain"));
}

/// A newcomer gives their name at the door. Whoever wasn't linked at that moment learns it, too.
#[test]
fn the_absent_learn_who_came() {
    let (mut alice, bob, room) = two(false);
    let link = alice.invite(room, false);
    let who = bob.id();
    let (name, home) = bob.off();
    alice.until("he is gone", |p| !p.people[&who].online);
    // Three come at the same moment, so nobody is linked to all others when they come in.
    let mut new = ["Carol", "Dave", "Erin"].map(Pc::person);
    for p in &new {
        p.send(Cmd::Join { link: link.clone(), name: None });
    }
    let ids: Vec<_> = new.iter().map(Pc::id).collect();
    let named = |p: &Pc, who: &Hash, name: &str| p.people.get(who).is_some_and(|x| x.name == name);
    let all = |p: &Pc| ids.iter().zip(["Carol", "Dave", "Erin"]).all(|(w, n)| named(p, w, n));
    for p in new.iter_mut().chain([&mut alice]) {
        p.until("they know each other", all);
    }
    // Bob comes back when they have gone again.
    for p in new {
        let _ = std::fs::remove_dir_all(p.off().1);
    }
    alice.until("they are gone", |p| ids.iter().all(|w| !p.people[w].online));
    let mut bob = Pc::at(&name, home);
    bob.until("he knows them all", all);
}

/// Someone who waits can't say anything in the room yet, so the others hand their name on.
/// Some came and went while a friend was away. Who they were stays in the chat, also if they took back what they said. Whoever
/// comes in after that isn't told of them.
#[test]
fn the_absent_learn_who_came_and_went() {
    let (mut alice, bob, room) = two(false);
    let link = alice.invite(room, false);
    let who = bob.id();
    let (name, home) = bob.off();
    alice.until("he is gone", |p| !p.people[&who].online);
    let mut ids = vec![];
    for (n, says, delete) in [("Carol", false, true), ("Dave", true, true), ("Erin", true, false)] {
        let mut p = Pc::person(n);
        p.join(&link);
        if says {
            p.say(room, n);
            alice.reads(room, n);
        }
        alice.until("the name is there", |a| a.people.get(&p.id()).is_some_and(|x| x.name == n));
        p.send(Cmd::LeaveRoom { room, delete });
        alice.until("out again", |a| a.rooms[&room].members.len() == 2);
        ids.push((p.id(), n));
    }
    let knows = |p: &Pc, (w, n): &(Hash, &str)| p.people.get(w).is_some_and(|x| x.name == *n);
    let mut bob = Pc::at(&name, home);
    bob.until("he knows who was there", |p| ids.iter().all(|x| knows(p, x)));
    let mut finn = Pc::person("Finn");
    finn.join(&link);
    finn.until("he knows who is there", |p| p.people.get(&who).is_some_and(|b| b.name == "Bob"));
    std::thread::sleep(std::time::Duration::from_secs(2));
    finn.see();
    assert!(!ids.iter().any(|x| knows(&finn, x)), "they were gone before he came");
}

#[test]
fn the_absent_learn_who_waits() {
    let (alice, mut bob, room) = two(false);
    alice.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    alice.send(Cmd::SetRole { room, who: bob.id(), role: Role::Admin });
    let b = bob.id();
    bob.until("he may let others in", |p| {
        p.rooms[&room].settings.approve && p.rooms[&room].members.contains(&(b, Role::Admin))
    });
    let link = bob.invite(room, false);
    let (name, home) = alice.off();
    let carol = Pc::person("Carol");
    carol.send(Cmd::Join { link, name: Some("Caz".into()) });
    let c = carol.id();
    let asks = |p: &Pc| p.rooms.get(&room).is_some_and(|r| r.waiting.iter().any(|w| w.0 == c));
    let named = |p: &Pc| p.rooms[&room].nicks.iter().any(|(w, n, _)| *w == c && n == "Caz");
    bob.until("she asks", |p| asks(p) && named(p));
    let _ = std::fs::remove_dir_all(carol.off().1);
    let mut alice = Pc::at(&name, home);
    alice.until("she sees who it is", |p| asks(p) && named(p));
}

/// Someone who came in while a friend was out can't read what that friend said before, so they are told again.
#[test]
fn whoever_comes_back_says_their_name_again() {
    let (mut alice, mut bob, room) = two(false);
    let (link, back) = (alice.invite(room, false), alice.invite(room, true));
    bob.send(Cmd::Nick { room, name: "Bobby".into(), face: Pick::Same });
    let b = bob.id();
    let named = |p: &Pc| p.rooms[&room].nicks.iter().any(|(w, n, _)| *w == b && n == "Bobby");
    alice.until("he has another name here", named);
    bob.send(Cmd::LeaveRoom { room, delete: false });
    alice.until("he is gone", |p| p.rooms[&room].members.len() == 1);
    let mut carol = Pc::person("Carol");
    carol.join(&link);
    bob.join(&back);
    carol.until("she sees him", |p| p.rooms[&room].members.len() == 3);
    carol.until("she knows his name here", named);
}

#[test]
fn files_go_around() {
    let (alice, mut bob, room) = two(true);
    let dir = std::env::temp_dir().join(format!("warble-files-{:x}", common::rand()));
    std::fs::create_dir_all(&dir).unwrap();
    let data: Vec<u8> = (0..3_000_000u32).flat_map(|i| (i.wrapping_mul(2_654_435_761)).to_le_bytes()).collect();
    std::fs::write(dir.join("notes.txt"), &data).unwrap();
    let a = Attach { path: dir.join("notes.txt"), name: "notes.txt".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "for you".into(), re: None, files: vec![a], post: 0 });
    let m = bob.reads(room, "for you");
    let f = m.files[0].0.clone();
    assert_eq!((f.name.as_str(), f.size), ("notes.txt", data.len() as u64));
    bob.send(Cmd::SaveFile { chat: room, file: f.id, to: dir.join("got.txt") });
    let to = bob.hear("it is saved", |e| match e {
        Event::File { id, saved: Some(p) } if *id == f.id => Some(p.clone()),
        _ => None,
    });
    assert!(std::fs::read(to).unwrap() == data);
    bob.until("it is here", |p| matches!(p.msg(room, "for you"), Some(m) if m.files[0].1 == Have::Here));

    // Someone who comes later gets it from Bob, because Alice is gone.
    let link = bob.invite(room, true);
    let (_, home) = alice.off();
    let mut carol = Pc::person("Carol");
    carol.join(&link);
    carol.reads(room, "for you");
    carol.send(Cmd::SaveFile { chat: room, file: f.id, to: dir.join("again.txt") });
    let to = carol.hear("it is saved", |e| match e {
        Event::File { id, saved: Some(p) } if *id == f.id => Some(p.clone()),
        _ => None,
    });
    assert!(std::fs::read(to).unwrap() == data);
    let _ = std::fs::remove_dir_all(home);
    let _ = std::fs::remove_dir_all(dir);
}

/// More people want a file than get it from one device at the same time, so the others get it from the first of them. Someone
/// who comes later gets it, too.
#[test]
fn a_file_for_many() {
    let mut all: Vec<Pc> = ["Alice", "Bob", "Carol", "Dave", "Erin", "Frank", "Grace"].map(Pc::person).into();
    let room = all[0].make_room("Friday");
    for i in 1..all.len() {
        let link = all[0].invite(room, false);
        all[i].join(&link);
    }
    let dir = common::folder("many");
    std::fs::create_dir_all(&dir).unwrap();
    let was: Vec<u8> = (0..3_000_000u32).map(|i| (i / 7) as u8).collect();
    std::fs::write(dir.join("a.bin"), &was).unwrap();
    let a = Attach { path: dir.join("a.bin"), name: "a.bin".into(), kind: FileKind::Other };
    all[0].send(Cmd::Say { chat: room, text: "for all".into(), re: None, files: vec![a], post: 0 });
    for p in &mut all[1..] {
        p.within(30, "it is here", |p| matches!(p.msg(room, "for all"), Some(m) if m.files[0].1 == Have::Here));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Where Warble may not write, that isn't the sender's fault. The person hears of it, and the file comes once it works.
#[test]
fn a_file_that_cannot_be_saved() {
    let (alice, mut bob, room) = two(true);
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "notes").unwrap();
    // A file stands where the folder should be, which stops even an administrator.
    let (files, aside) = (bob.dir.join("files"), bob.dir.join("aside"));
    std::fs::rename(&files, &aside).unwrap();
    std::fs::write(&files, "").unwrap();
    let a = Attach { path: dir.join("notes.txt"), name: "notes.txt".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "for you".into(), re: None, files: vec![a], post: 0 });
    bob.reads(room, "for you");
    bob.hear("nothing can be saved", |e| matches!(e, Event::CantSave(true)).then_some(()));
    bob.until("she still has it", |p| matches!(p.msg(room, "for you"), Some(m) if m.files[0].1 == Have::There));
    std::fs::remove_file(&files).unwrap();
    std::fs::rename(&aside, &files).unwrap();
    bob.hear("it works again", |e| matches!(e, Event::CantSave(false)).then_some(()));
    bob.until("it is here", |p| matches!(p.msg(room, "for you"), Some(m) if m.files[0].1 == Have::Here));
    let _ = std::fs::remove_dir_all(dir);
}

/// What is in a message box while nothing can be saved is saved once that works, also when Warble ends right after it.
#[test]
fn a_text_that_cannot_be_saved() {
    let mut bob = Pc::person("Bob");
    let room = bob.make_room("Lounge");
    for text in ["waits for a while", "waits until the end"] {
        // As long as someone else writes to it, nobody can. That is refused just like writing to a full disk.
        let other = Store::open(&bob.dir.join("warble.db"), &[7; 32]).unwrap();
        other
            .together(|| {
                other.set("busy", &true)?;
                bob.send(Cmd::Draft { chat: room, text: text.into(), re: None });
                bob.hear("nothing can be saved", |e| matches!(e, Event::CantSave(true)).then_some(()));
                Ok::<_, StoreError>(())
            })
            .unwrap();
        if text == "waits for a while" {
            bob.hear("it works again", |e| matches!(e, Event::CantSave(false)).then_some(()));
        }
        drop(other);
        bob = bob.again();
        bob.until("the text is there", |p| p.chats.get(&room).is_some_and(|c| c.draft == text));
    }
}

/// Once it is sent, it doesn't come back into the box, although it waited there while nothing could be saved.
#[test]
fn a_text_that_was_sent_after_all() {
    let mut bob = Pc::person("Bob");
    let room = bob.make_room("Lounge");
    let other = Store::open(&bob.dir.join("warble.db"), &[7; 32]).unwrap();
    other
        .together(|| {
            other.set("busy", &true)?;
            bob.send(Cmd::Draft { chat: room, text: "hello".into(), re: None });
            bob.hear("nothing can be saved", |e| matches!(e, Event::CantSave(true)).then_some(()));
            Ok::<_, StoreError>(())
        })
        .unwrap();
    bob.say(room, "hello");
    bob.reads(room, "hello");
    drop(other);
    let mut bob = bob.again();
    bob.until("the chat is there", |p| p.chats.contains_key(&room));
    bob.reads(room, "hello");
    assert_eq!(bob.chats[&room].draft, "");
}

/// A file never takes the space that the messages need. It waits, and comes by itself once there is enough.
#[test]
fn a_file_that_does_not_fit() {
    let (alice, bob, room) = two(true);
    let (name, home) = bob.off();
    let full = Config { spare: u64::MAX, ..common::config(home, &name) };
    let mut bob = Pc::with(&name, full);
    bob.until("they see each other", |p| p.people.get(&alice.id()).is_some_and(|a| a.online));
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("film.bin"), vec![1; 3_000_000]).unwrap();
    let a = Attach { path: dir.join("film.bin"), name: "film.bin".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "for you".into(), re: None, files: vec![a], post: 0 });
    bob.reads(room, "for you");
    std::thread::sleep(std::time::Duration::from_secs(1));
    alice.say(room, "and some words");
    bob.reads(room, "and some words");
    let have = |p: &Pc| p.msg(room, "for you").map(|m| m.files[0].1);
    assert_eq!(have(&bob), Some(Have::There));
    assert_eq!(size(&bob.dir.join("files")), 0);
    let file = bob.msg(room, "for you").unwrap().files[0].0.id;
    bob.send(Cmd::GetFile { chat: room, file });
    bob.hear("why not", |e| matches!(e, Event::Refused(w) if w.contains("enough free space")).then_some(()));
    let mut bob = bob.again();
    bob.until("it is here", |p| have(p) == Some(Have::Here));
    let _ = std::fs::remove_dir_all(dir);
}

/// Programs that clean up take files, and disks damage them. Whoever wants one then gets it again from the others.
#[test]
fn a_file_that_is_gone_from_the_disk() {
    let (alice, mut bob, room) = two(true);
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "notes").unwrap();
    let a = Attach { path: dir.join("notes.txt"), name: "notes.txt".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "for you".into(), re: None, files: vec![a], post: 0 });
    let have = |p: &Pc| p.msg(room, "for you").map(|m| m.files[0].1);
    bob.until("it is here", |p| have(p) == Some(Have::Here));
    let f = bob.msg(room, "for you").unwrap().files[0].0.clone();
    let here = |p: &Pc| std::fs::read_dir(p.dir.join("files")).unwrap().next().unwrap().unwrap().path();
    for (n, harm) in ["gone", "damaged"].into_iter().enumerate() {
        match harm {
            "gone" => std::fs::remove_file(here(&bob)).unwrap(),
            _ => std::fs::write(here(&bob), "something else").unwrap(),
        }
        let to = dir.join(format!("got {n}.txt"));
        bob.send(Cmd::SaveFile { chat: room, file: f.id, to: to.clone() });
        bob.hear("it is saved", |e| matches!(e, Event::File { saved: Some(_), .. }).then_some(()));
        assert_eq!(std::fs::read(to).unwrap(), b"notes", "{harm}");
    }
    // It is noticed at the start as well.
    std::fs::remove_file(here(&bob)).unwrap();
    let mut bob = bob.again();
    bob.until("she still has it", |p| have(p) == Some(Have::There));
    bob.send(Cmd::GetFile { chat: room, file: f.id });
    bob.until("it is here", |p| have(p) == Some(Have::Here));
    let _ = std::fs::remove_dir_all(dir);
}

/// What was being encrypted when the program was ended doesn't stay on the disk for good.
#[test]
fn half_a_copy_of_a_file_goes_away() {
    let bob = Pc::person("Bob");
    let (name, home) = bob.off();
    let half = home.join("files").join("0123456789abcdef.new");
    std::fs::write(&half, "half of something").unwrap();
    let bob = Pc::at(&name, home);
    assert!(!half.exists());
    drop(bob);
}

/// A power cut can leave an empty database behind. Nobody signed out, so the files stay for when a copy of it comes back.
#[test]
fn an_empty_database_costs_no_files() {
    let (name, home) = Pc::person("Bob").off();
    let (db, whole) = (home.join("warble.db"), home.join("whole.db"));
    let file = home.join("files").join("ab".repeat(32));
    std::fs::write(&file, "a file").unwrap();
    std::fs::rename(&db, &whole).unwrap();
    std::fs::write(&db, "").unwrap();
    let mut bob = Pc::at(&name, home);
    bob.until("nobody is here", |p| p.fresh);
    let mut bob = bob.again();
    bob.until("nobody is here", |p| p.fresh);
    assert!(file.exists());
}

/// Someone moves the data away while Warble runs. Everything would go to a file that is gone with the next start.
#[cfg(unix)]
#[test]
fn a_data_folder_that_goes_away() {
    let mut bob = Pc::person("Bob");
    let room = bob.make_room("Lounge");
    // It looks once a minute, and right after this is set.
    let look = || Cmd::Space { most: None, daily: 1, each: 1 };
    bob.send(look());
    bob.say(room, "all is well");
    bob.reads(room, "all is well");
    assert!(!bob.rest.iter().any(|e| matches!(e, Event::CantSave(_))));
    let aside = common::folder("aside");
    for replaced in [false, true] {
        std::fs::rename(&bob.dir, &aside).unwrap();
        if replaced {
            common::copy(&aside, &bob.dir);
        }
        bob.send(look());
        bob.hear("nothing can be saved", |e| matches!(e, Event::CantSave(true)).then_some(()));
        // Nor does it say that it works again, although writing to the file does.
        std::thread::sleep(std::time::Duration::from_secs(11));
        bob.see();
        assert!(!bob.rest.iter().any(|e| matches!(e, Event::CantSave(_))));
        let _ = std::fs::remove_dir_all(&bob.dir);
        std::fs::rename(&aside, &bob.dir).unwrap();
        bob.hear("it works again", |e| matches!(e, Event::CantSave(false)).then_some(()));
    }
}

/// How many bytes a folder takes.
fn size(d: &std::path::Path) -> u64 {
    std::fs::read_dir(d).map_or(0, |all| {
        all.flatten()
            .map(|f| if f.path().is_dir() { size(&f.path()) } else { f.metadata().map_or(0, |m| m.len()) })
            .sum()
    })
}

/// Someone changes their mind while a large file comes. What came of it goes, and they can still get it later.
#[test]
fn a_download_that_is_stopped() {
    let (alice, mut bob, room) = two(true);
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("film.bin");
    std::fs::File::create(&path).unwrap().set_len(100_000_000).unwrap();
    let a = Attach { path, name: "film.bin".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "big".into(), re: None, files: vec![a], post: 0 });
    let have = |p: &Pc| p.msg(room, "big").map(|m| m.files[0].1);
    bob.until("she has it", |p| have(p) == Some(Have::There));
    let file = bob.msg(room, "big").unwrap().files[0].0.id;
    bob.send(Cmd::GetFile { chat: room, file });
    bob.until("it comes", |p| matches!(have(p), Some(Have::Coming(_, part)) if part > 0.0));
    bob.send(Cmd::StopFile(file));
    bob.until("it doesn't any more", |p| have(p) == Some(Have::There));
    std::thread::sleep(std::time::Duration::from_secs(1));
    bob.see();
    assert_eq!(have(&bob), Some(Have::There));
    assert!(size(&bob.dir.join("files")) < 1_000_000, "{} bytes are left", size(&bob.dir.join("files")));
    bob.send(Cmd::GetFile { chat: room, file });
    bob.within(90, "it is here after all", |p| have(p) == Some(Have::Here));
    let _ = std::fs::remove_dir_all(dir);
}

/// Warble was closed right after all of a file had come. It doesn't come once more, unless it is broken, and then soon.
#[test]
fn a_file_that_came_before() {
    for broken in [false, true] {
        let (alice, mut bob, room) = two(true);
        let dir = common::folder("sent");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("film.bin");
        std::fs::File::create(&path).unwrap().set_len(30_000_000).unwrap();
        let a = Attach { path, name: "film.bin".into(), kind: FileKind::Other };
        alice.send(Cmd::Say { chat: room, text: "big".into(), re: None, files: vec![a], post: 0 });
        let have = |p: &Pc| p.msg(room, "big").map(|m| m.files[0].1);
        bob.until("she has it", |p| have(p) == Some(Have::There));
        let file = bob.msg(room, "big").unwrap().files[0].0.id;
        let sealed = std::fs::read_dir(alice.dir.join("files")).unwrap().flatten().map(|f| f.path());
        let sealed = sealed.max_by_key(|f| f.metadata().unwrap().len()).unwrap();
        let mut bytes = std::fs::read(&sealed).unwrap();
        if broken {
            bytes[5_000_000] ^= 1;
        } else {
            // She couldn't send it any more.
            std::fs::remove_file(&sealed).unwrap();
        }
        let part = sealed.file_name().unwrap().to_str().unwrap().to_owned() + ".part";
        std::fs::write(bob.dir.join("files").join(part), bytes).unwrap();
        bob.send(Cmd::GetFile { chat: room, file });
        bob.within(20, "it is here", |p| have(p) == Some(Have::Here));
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Whoever doesn't have a file is asked less and less often. That holds neither for someone who has it and comes online,
/// nor once the file is clicked.
#[test]
fn a_missing_file_is_asked_for_at_once() {
    let (mut alice, mut bob, room) = two(true);
    let mut carol = Pc::person("Carol");
    let link = alice.invite(room, true);
    carol.join(&link);
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    let send = |alice: &Pc, name: &str| {
        let path = dir.join(format!("{name}.bin"));
        // Too large to come by itself.
        std::fs::File::create(&path).unwrap().set_len(27_000_000 + name.len() as u64).unwrap();
        let a = Attach { path, name: format!("{name}.bin"), kind: FileKind::Other };
        alice.send(Cmd::Say { chat: room, text: name.into(), re: None, files: vec![a], post: 0 });
    };
    let have = |p: &Pc, name: &str| p.msg(room, name).map(|m| m.files[0].1);
    send(&alice, "film");
    send(&alice, "another");
    for p in [&mut bob, &mut carol] {
        p.until("the messages are there", |p| ["film", "another"].map(|f| have(p, f)) == [Some(Have::There); 2]);
    }
    let id = |p: &Pc, name: &str| p.msg(room, name).unwrap().files[0].0.id;
    let (film, another) = (id(&bob, "film"), id(&bob, "another"));

    // Only Alice has it, and she isn't here.
    let (name, folder) = alice.off();
    bob.until("she is gone", |p| p.rooms[&room].ready && have(p, "film").is_some());
    bob.send(Cmd::GetFile { chat: room, file: film });
    bob.until("nobody here has it", |p| have(p, "film") == Some(Have::Nowhere));
    let alice = Pc::at(&name, folder);
    bob.within(20, "it comes with her", |p| have(p, "film") == Some(Have::Here));

    // She doesn't find it on her disk, and then it is back.
    let place = alice.dir.join("files").join(warble_crypto::hex(&another));
    let aside = dir.join("aside");
    std::fs::rename(&place, &aside).unwrap();
    bob.send(Cmd::GetFile { chat: room, file: another });
    bob.until("nobody has this one", |p| have(p, "another") == Some(Have::Nowhere));
    std::fs::rename(&aside, &place).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    bob.see();
    assert_eq!(have(&bob, "another"), Some(Have::Nowhere), "nobody is asked all the time");
    bob.send(Cmd::GetFile { chat: room, file: another });
    bob.within(10, "it comes when it is clicked", |p| have(p, "another") == Some(Have::Here));
    let _ = std::fs::remove_dir_all(dir);
}

/// A limit takes files off this disk only while someone else has them, because they couldn't be loaded again otherwise.
#[test]
fn the_last_copy_of_a_file_stays() {
    let (mut alice, mut bob, room) = two(true);
    let link = alice.invite(room, true);
    let mut carol = Pc::person("Carol");
    carol.join(&link);
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    let files = ["one", "two"].map(|n| {
        let path = dir.join(n).with_extension("txt");
        std::fs::write(&path, n.repeat(100_000)).unwrap();
        (n, Attach { path, name: format!("{n}.txt"), kind: FileKind::Other })
    });
    for (text, file) in files {
        alice.send(Cmd::Say { chat: room, text: text.into(), re: None, files: vec![file], post: 0 });
    }
    let have = |p: &Pc, text: &str| p.msg(room, text).map(|m| m.files[0].1);
    for p in [&mut bob, &mut carol] {
        p.until("both are here", |p| ["one", "two"].iter().all(|t| have(p, t) == Some(Have::Here)));
    }
    // Alice sent them and keeps them, so Bob can clear his and get them back.
    let limit = |most| Cmd::Space { most, daily: u64::MAX, each: 1 << 20 };
    bob.send(limit(Some(0)));
    bob.until("both are cleared", |p| ["one", "two"].iter().all(|t| have(p, t) == Some(Have::There)));
    bob.send(limit(None));
    for text in ["one", "two"] {
        let file = bob.msg(room, text).unwrap().files[0].0.id;
        bob.send(Cmd::GetFile { chat: room, file });
        bob.until("it is back", |p| have(p, text) == Some(Have::Here));
    }
    // Without her, one of the other two keeps them, even if both want the space at the same moment.
    let (_, home) = alice.off();
    std::thread::sleep(std::time::Duration::from_secs(2));
    bob.send(limit(Some(0)));
    carol.send(limit(Some(0)));
    std::thread::sleep(std::time::Duration::from_secs(5));
    bob.see();
    carol.see();
    for text in ["one", "two"] {
        let all = [have(&bob, text), have(&carol, text)];
        assert_eq!(all.iter().filter(|h| **h == Some(Have::Here)).count(), 1, "{text}: {all:?}");
    }
    // Whoever is left alone with a file keeps it.
    let (mut last, home2) =
        if have(&bob, "one") == Some(Have::Here) { (bob, carol.off().1) } else { (carol, bob.off().1) };
    last.send(limit(Some(0)));
    std::thread::sleep(std::time::Duration::from_secs(3));
    last.see();
    assert_eq!([have(&last, "one"), have(&last, "two")], [Some(Have::Here); 2]);
    for d in [home, home2, dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn deleted_files_leave_the_disk() {
    let (alice, mut bob, room) = two(true);
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    let files = ["one", "two"].map(|n| {
        let path = dir.join(n).with_extension("txt");
        std::fs::write(&path, n.repeat(2_000_000)).unwrap();
        (n, Attach { path, name: format!("{n}.txt"), kind: FileKind::Other })
    });
    for (text, file) in files {
        alice.send(Cmd::Say { chat: room, text: text.into(), re: None, files: vec![file], post: 0 });
        bob.until("it is here", |p| p.msg(room, text).is_some_and(|m| m.files[0].1 == Have::Here));
    }
    let both = |a: &Pc, b: &Pc| (size(&a.dir) / 1_000_000, size(&b.dir) / 1_000_000);
    assert!(both(&alice, &bob).0 >= 12 && both(&alice, &bob).1 >= 12);
    let msg = |p: &Pc, text: &str| p.msg(room, text).map(|m| m.id);
    alice.send(Cmd::Delete { chat: room, msg: msg(&bob, "one").unwrap() });
    bob.until("it is gone", |p| msg(p, "one").is_none());
    std::thread::sleep(std::time::Duration::from_secs(1));
    let left = both(&alice, &bob);
    assert!((6..12).contains(&left.0) && (6..12).contains(&left.1), "{left:?} MB are left");
    // The same after a new start.
    let (alice, mut bob) = (alice.again(), bob.again());
    bob.until("it is still here", |p| p.msg(room, "two").is_some_and(|m| m.files[0].1 == Have::Here));
    alice.send(Cmd::Delete { chat: room, msg: msg(&bob, "two").unwrap() });
    bob.within(60, "it is gone", |p| msg(p, "two").is_none());
    std::thread::sleep(std::time::Duration::from_secs(1));
    let left = both(&alice, &bob);
    assert!(left.0 < 6 && left.1 < 6, "{left:?} MB are left");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn asking_to_come_in() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let mut carol = Pc::person("Carol");
    let room = alice.make_room("Lounge");
    let first = alice.invite(room, false);
    carol.join(&first);
    alice.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    alice.until("it is set", |p| p.rooms[&room].settings.approve);
    let link = alice.invite(room, false);
    alice.say(room, "from before");
    alice.reads(room, "from before");
    let b = bob.id();
    let asks = |p: &Pc| p.rooms[&room].waiting.iter().any(|w| w.0 == b);
    bob.send(Cmd::Join { link: link.clone(), name: Some("Bobby Lounge".into()) });
    alice.until("he asks", asks);
    // Everyone who may decide about him sees who he is, by the name that he wants to have here.
    for p in [&mut alice, &mut carol] {
        p.until("he has a name", |p| p.rooms[&room].nicks.iter().any(|n| n.0 == b && n.1 == "Bobby Lounge"));
    }
    bob.hear("he waits", |e| {
        matches!(e, Event::Joining(_, Joining::Waiting { names, .. }) if names == &["Alice"]).then_some(())
    });
    bob.send(Cmd::StopJoining(room));
    alice.until("he changed his mind", |p| !asks(p));
    bob.send(Cmd::Join { link, name: None });
    alice.until("he asks again", asks);
    bob.see();
    assert!(bob.rooms.get(&room).is_none_or(|r| !r.ready), "nobody let him in yet");
    alice.send(Cmd::LetIn { room, who: bob.id(), yes: true });
    bob.until("he is in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    alice.say(room, "welcome");
    bob.reads(room, "welcome");
    assert!(bob.msg(room, "from before").is_none(), "this was before his time");
    alice.send(Cmd::ShareHistory { room, who: bob.id(), from: 0 });
    bob.reads(room, "from before");
}

/// The link names the doors of others in the room, too. Someone who left still has the key to theirs.
#[test]
fn whoever_left_turns_no_invite_off() {
    common::log();
    let [mut ana, mut eli, mut pia, mut cem] = ["Ana", "Eli", "Pia", "Cem"].map(Pc::person);
    let room = ana.make_room("Lounge");
    let link = ana.invite(room, false);
    eli.join(&link);
    pia.join(&link);
    // Each hands out keys to doors of its own first.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let doors = |l: &str| RoomLink::read(l).unwrap().doors.len();
    assert_eq!((doors(&link), doors(&ana.invite(room, false))), (1, 3), "the new one names who has come since");
    // Ana was here before him, so it takes a moment until he knows a door of hers, too.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let link = loop {
        let link = eli.invite(room, false);
        if doors(&link) == 3 {
            break link;
        }
        assert!(std::time::Instant::now() < end, "it names only {}", doors(&link));
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    std::thread::sleep(std::time::Duration::from_secs(1));
    pia.send(Cmd::LeaveRoom { room, delete: false });
    eli.until("she is out", |p| p.rooms[&room].members.len() == 2);
    // She knows the doors of the others, too, so none of the old ones is left.
    let [old, new] = [&link, &eli.invite(room, false)].map(|l| RoomLink::read(l).unwrap().doors);
    assert_eq!(new.iter().filter(|d| old.contains(d)).count(), 0, "a new one doesn't name Pia");
    cem.join(&link);
    pia.send(Cmd::Join { link, name: None });
    pia.until("she is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 4));
}

/// Every link names others in the room, also those who were there first, but none by a door that someone knows who was
/// taken out.
#[test]
fn links_name_who_is_there() {
    common::log();
    let [mut ana, mut eli, mut rem] = ["Ana", "Eli", "Rem"].map(Pc::person);
    let room = ana.make_room("Lounge");
    let link = ana.invite(room, false);
    rem.join(&link);
    eli.join(&link);
    let doors = |p: &mut Pc| RoomLink::read(&p.invite(room, false)).unwrap().doors;
    let names = |p: &mut Pc, all: usize| {
        let there = (0..60).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            doors(p).len() == all
        });
        assert!(there, "{} doesn't name everyone", p.name);
    };
    names(&mut eli, 3);
    names(&mut rem, 3);
    ana.send(Cmd::Remove { room, who: vec![rem.id()], since: None });
    for p in [&mut ana, &mut eli] {
        p.until("he is out", |p| p.rooms[&room].members.len() == 2);
    }
    assert_eq!(doors(&mut ana).len(), 1, "he knows every other door so far");
    names(&mut ana, 2);
    names(&mut eli, 2);
    let (_, dir) = rem.off();
    let store = Store::open(&dir.join("warble.db"), &[7; 32]).unwrap();
    let all = store.rooms().unwrap().into_iter().flat_map(|(n, _)| store.of_kind(n, OpKind::Other).unwrap());
    let knows: Vec<_> = all
        .flat_map(|o| match o.what {
            Some(What::Spares(l) | What::InviteKeys { contacts: l, .. }) => l,
            _ => vec![],
        })
        .map(|c| c.address)
        .collect();
    assert!(!knows.is_empty());
    assert!([&mut ana, &mut eli].into_iter().flat_map(doors).all(|d| !knows.contains(&d)), "he knows a new door");
}

/// An invite that was opened before there was anyone is still there after a restart, until it is used or dismissed.
#[test]
fn an_invite_outlasts_the_setup() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    let held =
        |p: &mut Pc| p.hear("the invite is there", |e| if let Event::Invited(l) = e { Some(l.clone()) } else { None });

    let mut bob = Pc::new("Bob");
    bob.until("nobody is here", |p| p.fresh);
    bob.send(Cmd::HoldInvite(Some(link.clone())));
    let mut bob = bob.again();
    assert_eq!(held(&mut bob), link);
    bob.until("nobody is here", |p| p.fresh);
    bob.send(Cmd::Finish { name: "Bob".into(), face: Pick::Letter });
    bob.until("there is someone", |p| p.me.is_some());
    let mut bob = bob.again();
    assert_eq!(held(&mut bob), link, "it hasn't been used yet");
    bob.join(&link);
    let mut bob = bob.again();
    bob.until("the room is there", |p| p.rooms.contains_key(&room));
    std::thread::sleep(std::time::Duration::from_millis(500));
    bob.see();
    assert!(!bob.rest.iter().any(|e| matches!(e, Event::Invited(_))), "it is used up");
}

/// An invite with the history works only once, so it is off as soon as someone has asked with it.
#[test]
fn whoever_waits_gets_in_with_an_invite_that_is_off() {
    common::log();
    let [mut alice, mut bob] = ["Alice", "Bob"].map(Pc::person);
    let room = alice.make_room("Lounge");
    alice.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    alice.until("it is set", |p| p.rooms[&room].settings.approve);
    let link = alice.invite(room, true);
    let b = bob.id();
    let asks = |p: &Pc| p.rooms[&room].waiting.iter().any(|w| w.0 == b);
    let waits =
        |p: &mut Pc| p.hear("he waits", |e| matches!(e, Event::Joining(_, Joining::Waiting { .. })).then_some(()));
    bob.send(Cmd::Join { link: link.clone(), name: None });
    alice.until("he asks", asks);
    waits(&mut bob);
    let mut bob = bob.again();
    bob.hear("he knows that he asked", |e| {
        matches!(e, Event::Joining(_, Joining::Looking { asked: true, .. })).then_some(())
    });
    waits(&mut bob);
    bob.send(Cmd::StopJoining(room));
    alice.until("he changed his mind", |p| !asks(p));

    // Now that he doesn't wait any more, the invite is off for him, too. He asks with a new one, and is let in while he
    // is away.
    bob.send(Cmd::Join { link: link.clone(), name: None });
    bob.hear("it is off", |e| matches!(e, Event::Joining(_, Joining::Off)).then_some(()));
    let link = alice.invite(room, true);
    bob.send(Cmd::Join { link, name: None });
    alice.until("he asks again", asks);
    let b = bob.off();
    alice.send(Cmd::LetIn { room, who: alice.rooms[&room].waiting[0].0, yes: true });
    let mut bob = Pc::at(&b.0, b.1);
    bob.until("he is in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
}

/// Every invite goes on by itself, also after a restart, whatever becomes of the others.
#[test]
fn several_invites_at_once() {
    common::log();
    let [mut alice, mut carol, mut erin, mut bob] = ["Alice", "Carol", "Erin", "Bob"].map(Pc::person);
    let (lounge, den, attic) = (alice.make_room("Lounge"), carol.make_room("Den"), erin.make_room("Attic"));
    alice.send(Cmd::Room { room: lounge, what: RoomSet::Approve(true) });
    alice.until("it is set", |p| p.rooms[&lounge].settings.approve);
    let links = [alice.invite(lounge, false), carol.invite(den, false), erin.invite(attic, false)];
    let (carol, erin) = (carol.off(), erin.off());
    let b = bob.id();
    let asks = |p: &Pc| p.rooms[&lounge].waiting.iter().any(|w| w.0 == b);

    // Alice has to let him in, and nobody is there in the other two.
    bob.send(Cmd::Join { link: links[0].clone(), name: None });
    alice.until("he asks", asks);
    bob.hear("he knows that he asked", |e| matches!(e, Event::Joining(_, Joining::Waiting { .. })).then_some(()));
    bob.send(Cmd::Join { link: links[1].clone(), name: Some("Bobby Den".into()) });
    bob.send(Cmd::Join { link: links[2].clone(), name: None });
    let mut bob = bob.again();
    for (room, called, before) in [(lounge, "Lounge", true), (den, "Den", false), (attic, "Attic", false)] {
        bob.hear("it goes on", |e| match e {
            Event::Joining(r, Joining::Looking { name, asked }) if *r == room => {
                assert_eq!((name.as_str(), *asked), (called, before));
                Some(())
            }
            _ => None,
        });
    }
    assert!(asks(&alice), "she still has his request");

    // He gives up on one of them. The others don't notice.
    bob.send(Cmd::StopJoining(attic));
    let mut carol = Pc::at(&carol.0, carol.1);
    bob.until("he is in the den", |p| p.rooms.get(&den).is_some_and(|r| r.ready));
    carol.until("he has the name he chose", |p| p.rooms[&den].nicks.iter().any(|n| n.0 == b && n.1 == "Bobby Den"));
    alice.see();
    assert!(asks(&alice), "she still has his request");
    alice.send(Cmd::LetIn { room: lounge, who: b, yes: true });
    bob.until("he is in the lounge", |p| p.rooms.get(&lounge).is_some_and(|r| r.ready));
    assert!(!alice.rooms[&lounge].nicks.iter().any(|n| n.0 == b), "that name was for the den");

    let mut erin = Pc::at(&erin.0, erin.1);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < end {
        bob.see();
        erin.see();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!bob.rooms.contains_key(&attic), "he didn't want that one any more");
}

/// The keys of each room come right away, however many rooms someone waits for.
#[test]
fn let_in_to_two_rooms_at_once() {
    common::log();
    let [mut alice, mut carol, mut bob] = ["Alice", "Carol", "Bob"].map(Pc::person);
    let b = bob.id();
    let rooms = [alice.make_room("Lounge"), carol.make_room("Den")];
    for (p, room) in [&mut alice, &mut carol].into_iter().zip(rooms) {
        p.send(Cmd::Room { room, what: RoomSet::Approve(true) });
        p.until("it is set", |p| p.rooms[&room].settings.approve);
        let link = p.invite(room, false);
        bob.send(Cmd::Join { link, name: None });
        p.until("he asks", |p| p.rooms[&room].waiting.iter().any(|w| w.0 == b));
    }
    for (p, room) in [&alice, &carol].into_iter().zip(rooms) {
        p.send(Cmd::LetIn { room, who: b, yes: true });
        bob.until("he is in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    }
}

/// Versions before this one kept a single invite, in a place of its own.
#[test]
fn an_invite_from_an_older_version_goes_on() {
    common::log();
    let (mut alice, bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let den = alice.make_room("Den");
    let link = alice.invite(den, false);
    let b = bob.id();
    let (name, dir) = bob.off();
    {
        let s = Store::open(&dir.join("warble.db"), &[7; 32]).unwrap();
        s.set("joining", &link).unwrap();
        s.set("joining since", &1i64).unwrap();
        s.set("joining as", &Some("Bobby")).unwrap();
    }
    let mut bob = Pc::at(&name, dir);
    bob.until("he is in", |p| p.rooms.get(&den).is_some_and(|r| r.ready));
    alice.until("he has the name he chose", |p| p.rooms[&den].nicks.iter().any(|n| n.0 == b && n.1 == "Bobby"));
    let (_, dir) = bob.off();
    let s = Store::open(&dir.join("warble.db"), &[7; 32]).unwrap();
    assert!(!s.names().unwrap().iter().any(|n| n.starts_with("joining") && n != "joining let in"));
}

/// Each open door costs a connection, so only the last few invites that were used up still say so. One that still works is
/// open, however old it is.
#[test]
fn doors_of_spent_invites() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lounge");
    // Dora was turned away while she was offline.
    alice.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    alice.until("it is set", |p| p.rooms[&room].settings.approve);
    let mut dora = Pc::person("Dora");
    dora.send(Cmd::Join { link: alice.invite(room, true), name: None });
    alice.until("she asks", |p| !p.rooms[&room].waiting.is_empty());
    dora.hear("she waits", |e| matches!(e, Event::Joining(_, Joining::Waiting { .. })).then_some(()));
    let dora = dora.off();
    alice.send(Cmd::LetIn { room, who: alice.rooms[&room].waiting[0].0, yes: false });
    alice.send(Cmd::Room { room, what: RoomSet::Approve(false) });
    alice.until("it is set", |p| p.rooms[&room].waiting.is_empty() && !p.rooms[&room].settings.approve);

    let good = alice.invite(room, false);
    let mut spent = vec![];
    for i in 0..5 {
        let link = alice.invite(room, true);
        let mut p = Pc::person(&format!("Guest {i}"));
        p.join(&link);
        p.until("they are in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
        let _ = std::fs::remove_dir_all(p.off().1);
        spent.push(link);
    }
    // Until now, the door of the first one could still have an answer to give.
    let mut alice = alice.again();
    alice.until("she is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let mut bob = Pc::person("Bob");
    bob.send(Cmd::Join { link: spent[4].clone(), name: None });
    bob.hear("it is off", |e| matches!(e, Event::Joining(_, Joining::Off)).then_some(()));
    bob.rest.clear();
    bob.send(Cmd::Join { link: spent[0].clone(), name: None });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while std::time::Instant::now() < end {
        bob.see();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!bob.rest.iter().any(|e| matches!(e, Event::Joining(_, Joining::Off))), "its door is shut");
    bob.send(Cmd::StopJoining(room));
    bob.join(&good);
    let mut dora = Pc::at(&dora.0, dora.1);
    dora.hear("she was turned away", |e| matches!(e, Event::Joining(_, Joining::Refused)).then_some(()));
}

/// Whoever is turned away while they are gone hears it when they are back, and doesn't ask once more by themselves.
#[test]
fn turned_away_while_gone() {
    common::log();
    let [mut alice, mut bob] = ["Alice", "Bob"].map(Pc::person);
    let room = alice.make_room("Lounge");
    alice.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    alice.until("it is set", |p| p.rooms[&room].settings.approve);
    let link = alice.invite(room, false);
    let b = bob.id();
    let asks = |p: &Pc| p.rooms[&room].waiting.iter().any(|w| w.0 == b);
    let refused = |p: &mut Pc| p.hear("no", |e| matches!(e, Event::Joining(_, Joining::Refused)).then_some(()));
    bob.send(Cmd::Join { link: link.clone(), name: None });
    alice.until("he asks", asks);
    bob.hear("he waits", |e| matches!(e, Event::Joining(_, Joining::Waiting { .. })).then_some(()));
    let away = bob.off();
    alice.send(Cmd::LetIn { room, who: b, yes: false });
    alice.until("he doesn't wait any more", |p| !asks(p));
    let mut bob = Pc::at(&away.0, away.1);
    refused(&mut bob);
    alice.see();
    assert!(!asks(&alice), "nobody has to say no to the same request twice");

    // He may still ask anew, and hears a no at once while he is there.
    bob.send(Cmd::Join { link, name: None });
    alice.until("he asks again", asks);
    alice.send(Cmd::LetIn { room, who: b, yes: false });
    refused(&mut bob);
}

#[test]
fn taking_someone_out() {
    let (mut alice, mut bob, room) = two(true);
    let mut carol = Pc::person("Carol");
    let link = bob.invite(room, true);
    carol.join(&link);
    carol.send(Cmd::Nick { room, name: "Caz".into(), face: Pick::Same });
    let (c, b) = (carol.id(), bob.id());
    let named = |p: &Pc| p.rooms[&room].nicks.iter().any(|(w, n, _)| *w == c && n == "Caz");
    alice.until("she has a name here", named);
    carol.say(room, "spam");
    alice.reads(room, "spam");
    bob.reads(room, "spam");
    alice.send(Cmd::SetRole { room, who: bob.id(), role: Role::Admin });
    bob.until("he is an admin", |p| p.rooms[&room].members.contains(&(p.id(), Role::Admin)));
    bob.send(Cmd::Remove { room, who: vec![carol.id()], since: Some(0) });
    alice.until("she is out", |p| p.rooms[&room].members.len() == 2);
    alice.until("what she said is gone", |p| p.msg(room, "spam").is_none());
    assert!(named(&alice), "she keeps her name in what is about her");
    alice.until("it says so", |p| {
        let say = |n: &Notice| matches!(n, Notice::Removed { who, by, .. } if *who == [c] && *by == b);
        p.chats[&room].msgs.iter().any(|m| m.notice.as_ref().is_some_and(say))
    });
    carol.until("she knows", |p| p.rooms.get(&room).is_none_or(|r| r.out == Some(b)));
    alice.say(room, "just the two of us");
    bob.reads(room, "just the two of us");
    std::thread::sleep(std::time::Duration::from_secs(1));
    carol.see();
    assert!(carol.msg(room, "just the two of us").is_none());
    carol.send(Cmd::Join { link, name: None });
    std::thread::sleep(std::time::Duration::from_secs(3));
    alice.see();
    assert_eq!(alice.rooms[&room].members.len(), 2, "her link doesn't work any more");
}

#[test]
fn the_owner_goes() {
    let (mut alice, mut bob, room) = two(true);
    bob.send(Cmd::Room { room, what: RoomSet::Name("Mine".into()) });
    alice.send(Cmd::Room { room, what: RoomSet::Name("Ours".into()) });
    bob.until("only hers counts", |p| p.rooms[&room].settings.name == "Ours");
    alice.send(Cmd::Words);
    let words = alice.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    alice.send(Cmd::HandOver { room, who: bob.id(), words: common::secret(&words.replacen(' ', " not ", 1)) });
    alice.hear("the words are wrong", |e| matches!(e, Event::Offered(false)).then_some(()));
    alice.send(Cmd::HandOver { room, who: bob.id(), words: common::secret(&words) });
    alice.hear("they are right", |e| matches!(e, Event::Offered(true)).then_some(()));
    bob.until("it is offered", |p| p.rooms[&room].offer.is_some());
    alice.until("she sees that he has to answer", |p| p.rooms[&room].offered == Some(bob.id()));
    alice.send(Cmd::TakeOver { room, yes: false });
    bob.until("she took it back", |p| p.rooms[&room].offer.is_none());
    alice.send(Cmd::HandOver { room, who: bob.id(), words: common::secret(&words) });
    bob.until("it is offered again", |p| p.rooms[&room].offer.is_some());
    // While nobody else is there, he may have accepted long ago, so it can't be taken back.
    let b = bob.id();
    let (name, dir) = bob.off();
    alice.until("he is away", |p| !p.people[&b].online);
    alice.send(Cmd::TakeOver { room, yes: false });
    alice.hear("she can't know", |e| matches!(e, Event::Refused(..)).then_some(()));
    let mut bob = Pc::at(&name, dir);
    bob.until("it is still offered", |p| p.rooms.get(&room).is_some_and(|r| r.offer.is_some()));
    bob.send(Cmd::TakeOver { room, yes: true });
    alice.until("it is his", |p| p.rooms[&room].members.contains(&(b, Role::Owner)));
    alice.send(Cmd::LeaveRoom { room, delete: true });
    alice.until("she is out", |p| !p.rooms.contains_key(&room));
    bob.until("he is alone", |p| p.rooms[&room].members.len() == 1);
    bob.say(room, "quiet here");
    bob.reads(room, "quiet here");
    bob.send(Cmd::DeleteRoom(room));
    bob.until("it is gone", |p| !p.rooms.contains_key(&room));
}

/// What counts for all rooms also counts for those someone is already in, until they choose something for one of them.
#[test]
fn what_counts_where_nothing_was_chosen() {
    use warble_core::api::Tell;
    let mut alice = Pc::person("Alice");
    let [one, two] = ["One", "Two"].map(|n| alice.make_room(n));
    let is = |p: &Pc, r: &Hash, what, muted| p.rooms[r].tell == what && p.rooms[r].muted == muted;
    assert!(is(&alice, &one, Tell::Mentions, false));
    alice.send(Cmd::Notify { room: two, what: Tell::Mentions });
    alice.send(Cmd::Usually(Tell::Nothing));
    alice.until("it counts for the first", |p| is(p, &one, Tell::Nothing, false));
    assert!(is(&alice, &two, Tell::Mentions, false), "what was chosen for a room stays");
    alice.send(Cmd::Notify { room: two, what: Tell::Nothing });
    alice.until("the second is muted", |p| is(p, &two, Tell::Nothing, true));
    alice.send(Cmd::Usually(Tell::All));
    alice.until("the first follows", |p| is(p, &one, Tell::All, false));
    assert!(is(&alice, &two, Tell::Nothing, true));
}

#[test]
fn a_backup_file() {
    let (mut alice, mut bob, room) = two(true);
    alice.say(room, "keep this");
    bob.reads(room, "keep this");
    alice.reads(room, "keep this");
    alice.send(Cmd::Words);
    let words = alice.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    alice.send(Cmd::WordsSaved(Some(Opens::Passphrase(common::secret("a long enough passphrase")))));
    alice.until("they are saved", |p| p.me.as_ref().unwrap().safe == Safe::Passphrase);
    let file = std::env::temp_dir().join(format!("warble-backup-{:x}", common::rand()));
    alice.send(Cmd::Export { path: file.clone(), history: true, pass: None });
    alice.hear("she has to open the lock first", |e| matches!(e, Event::NeedsLock).then_some(()));
    alice.send(Cmd::Unlock(Opens::Passphrase(common::secret("a long enough passphrase"))));
    alice.hear("it is open", |e| matches!(e, Event::Unlocked(true)).then_some(()));
    alice.send(Cmd::Export { path: file.clone(), history: true, pass: None });
    assert!(alice.hear("it is written", |e| match e {
        Event::Exported(r) => Some(r.is_ok()),
        _ => None,
    }));
    let id = alice.id();
    drop(alice);

    let mut back = Pc::new("Alice");
    back.until("nobody is here", |p| p.fresh);
    back.send(Cmd::Restore { path: file.clone(), secret: common::secret("not these words") });
    assert!(!back.hear("it says no", |e| match e {
        Event::Restored(r) => Some(r.is_ok()),
        _ => None,
    }));
    back.send(Cmd::Restore { path: file.clone(), secret: common::secret(&words) });
    back.until("it is her again", |p| p.me.as_ref().is_some_and(|m| m.id == id && m.code_saved));
    back.reads(room, "keep this");
    back.until("she is back in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    back.say(room, "from the new PC");
    assert_eq!(bob.reads(room, "from the new PC").who, id);
    let _ = std::fs::remove_file(file);
}

/// An old backup still opens after its person has reset their identity, and nobody knows that one any more.
#[test]
fn a_backup_from_before_a_reset() {
    let (mut alice, mut bob, room) = two(true);
    alice.say(room, "before");
    bob.reads(room, "before");
    alice.send(Cmd::Words);
    let words = alice.hear("24 words", |e| if let Event::Words(w) = e { Some(w.join(" ")) } else { None });
    alice.send(Cmd::WordsSaved(None));
    alice.until("they are saved", |p| p.me.as_ref().unwrap().code_saved);
    let file = std::env::temp_dir().join(format!("warble-backup-{:x}", common::rand()));
    alice.send(Cmd::Export { path: file.clone(), history: true, pass: None });
    alice.hear("it is written", |e| matches!(e, Event::Exported(Ok(()))).then_some(()));
    let old = alice.id();
    alice.send(Cmd::NewIdentity(common::secret(&words)));
    alice.until("she is someone new", |p| p.me.as_ref().is_some_and(|m| m.id != old));
    let new = alice.id();
    bob.until("he knows", |p| p.rooms[&room].members.iter().any(|m| m.0 == new));

    let mut back = Pc::new("Alice");
    back.until("nobody is here", |p| p.fresh);
    back.send(Cmd::Restore { path: file.clone(), secret: common::secret(&words) });
    back.hear("she reset it", |e| matches!(e, Event::WasReset).then_some(()));
    back.until("it is signed out", |p| p.fresh);
    alice.say(room, "after");
    bob.reads(room, "after");
    let _ = std::fs::remove_file(file);
}

#[test]
fn a_backup_file_while_signed_in() {
    let restored = |e: &Event| match e {
        Event::Restored(r) => Some(*r),
        _ => None,
    };
    let (mut alice, mut bob, room) = two(true);
    alice.say(room, "keep this");
    alice.say(room, "not this");
    let gone = alice.reads(room, "not this").id;
    bob.reads(room, "not this");
    alice.send(Cmd::Words);
    let words = alice.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    let file = std::env::temp_dir().join(format!("warble-backup-{:x}", common::rand()));
    let export = || Cmd::Export { path: file.clone(), history: true, pass: Some(common::secret("a long enough one")) };
    // The file doesn't hold the words, so nobody would have them once this PC is gone.
    alice.send(export());
    alice.hear("she has to save the words first", |e| matches!(e, Event::Refused(_)).then_some(()));
    assert!(!alice.me.as_ref().unwrap().code_saved);
    alice.send(Cmd::WordsSaved(None));
    alice.until("they are saved", |p| p.me.as_ref().unwrap().code_saved);
    // A backup that can't be written says why, and leaves nothing behind.
    let nowhere = std::env::temp_dir().join(format!("warble-nowhere-{:x}", common::rand())).join("backup");
    alice.send(Cmd::Export { path: nowhere, history: true, pass: Some(common::secret("a long enough one")) });
    let why = alice.hear("it can't be written", |e| match e {
        Event::Exported(Err(why)) => Some(why.clone()),
        _ => None,
    });
    assert!(why.contains("os error"), "{why}");
    alice.send(export());
    alice.hear("it is written", |e| matches!(e, Event::Exported(Ok(()))).then_some(()));
    let open = |s: &str| Cmd::Restore { path: file.clone(), secret: common::secret(s) };

    // Where nothing is missing, nothing changes.
    alice.send(Cmd::Delete { chat: room, msg: gone });
    bob.until("it is gone", |p| p.msg(room, "not this").is_none());
    alice.send(open("something else"));
    assert_eq!(alice.hear("it says no", restored), Err("secret"));
    bob.send(open("a long enough one"));
    assert_eq!(bob.hear("it is not his", restored), Err("person"));
    alice.send(open("a long enough one"));
    assert_eq!(alice.hear("it is open", restored), Ok(()));
    alice.until("he is online again", |p| p.people.get(&bob.id()).is_some_and(|b| b.online));
    alice.say(room, "after the backup");
    bob.reads(room, "after the backup");
    alice.reads(room, "keep this");
    assert!(alice.msg(room, "not this").is_none());
    let id = alice.id();
    drop(alice);

    // The recovery code alone brings no rooms back. The file does that later.
    let mut back = Pc::new("Alice");
    back.until("nobody is here", |p| p.fresh);
    back.send(Cmd::Recover(common::secret(&words)));
    back.until("it is her again", |p| p.me.as_ref().is_some_and(|m| m.id == id));
    back.until("she has the words, or she wouldn't be here", |p| p.me.as_ref().unwrap().code_saved);
    assert!(back.rooms.is_empty());
    back.send(open("a long enough one"));
    back.until("she is back in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    back.reads(room, "keep this");
    back.reads(room, "after the backup");
    back.say(room, "from the new PC");
    assert_eq!(bob.reads(room, "from the new PC").who, id);
    back.until("what was deleted stays gone", |p| p.msg(room, "not this").is_none());
    let _ = std::fs::remove_file(file);
}

#[test]
fn what_the_chat_says_about_the_room() {
    let (mut alice, mut bob, room) = two(true);
    let (a, b) = (alice.id(), bob.id());
    let all = |p: &Pc| {
        let notices = p.chats[&room].msgs.iter().filter_map(|m| m.notice.clone());
        let made = Notice::Made { by: a };
        let came = Notice::Joined { who: b, by: a, like: None, open: true };
        notices.eq([made, came])
    };
    alice.until("she sees how it went", all);
    bob.until("he sees it too", all);
    let link = alice.invite(room, false);
    let mut carol = Pc::person("Carol");
    carol.join(&link);
    let c = carol.id();
    for p in [&mut alice, &mut bob] {
        p.until("they see that she came", |p| {
            let came = |n: &Notice| matches!(n, Notice::Joined { who, by, .. } if *who == c && *by == a);
            let n: Vec<_> = p.chats[&room].msgs.iter().filter_map(|m| m.notice.clone()).collect();
            n.len() == 3 && came(&n[2])
        });
    }
}

/// What doesn't fit into one message goes out in the ones after it, in the same order.
#[test]
fn many_files_at_once() {
    let (alice, mut bob, room) = two(true);
    let files = (0..120).map(|n| {
        let path = alice.dir.join(format!("many {n}"));
        std::fs::write(&path, format!("this is {n}")).unwrap();
        Attach { path, name: format!("{n}.txt"), kind: FileKind::Other }
    });
    alice.send(Cmd::Say { chat: room, text: "all of them".into(), re: None, files: files.collect(), post: 0 });
    let names = |p: &Pc| -> Vec<(String, usize)> {
        let all = p.chats[&room].msgs.iter().filter(|m| !m.files.is_empty());
        all.map(|m| (m.text.clone(), m.files.len())).collect()
    };
    bob.until("all of them are there", |p| names(p).iter().map(|(_, n)| n).sum::<usize>() == 120);
    assert_eq!(names(&bob), [("all of them".to_owned(), 50), (String::new(), 50), (String::new(), 20)]);
    let all = bob.chats[&room].msgs.iter().flat_map(|m| m.files.iter().map(|f| f.0.name.clone()));
    assert!(all.eq((0..120).map(|n| format!("{n}.txt"))));
}

#[test]
fn leaving_and_coming_back() {
    let (mut alice, mut bob, room) = two(true);
    bob.say(room, "one");
    bob.say(room, "two");
    alice.reads(room, "two");
    let device = bob.me.as_ref().unwrap().device;
    bob.send(Cmd::LeaveRoom { room, delete: true });
    alice.until("he is gone", |p| !p.rooms[&room].members.iter().any(|(w, _)| *w == bob.id()));
    bob.until("the room is gone", |p| !p.rooms.contains_key(&room));
    // What can't be said goes back to where it was written.
    let unsaid = |e: &Event| matches!(e, Event::Unsaid { chat, .. } if *chat == room).then_some(());
    bob.say(room, "too late");
    bob.hear("it isn't said", unsaid);
    let link = alice.invite(room, true);
    bob.join(&link);
    let gone = Attach { path: bob.dir.join("nothing here"), name: "it.txt".into(), kind: FileKind::Other };
    bob.send(Cmd::Say { chat: room, text: "look".into(), re: None, files: vec![gone], post: 0 });
    let gone = |n: &str| Attach { path: bob.dir.join(format!("no {n}")), name: n.into(), kind: FileKind::Other };
    let (one, two) = (vec![gone("it.txt")], vec![gone("a"), gone("b")]);
    bob.send(Cmd::Say { chat: room, text: "look".into(), re: None, files: one, post: 0 });
    bob.hear("nor is a file that isn't there", unsaid);
    bob.hear("which one it was", |e| matches!(e, Event::Unread { name, .. } if name == "it.txt").then_some(()));
    bob.send(Cmd::Say { chat: room, text: "look".into(), re: None, files: two, post: 0 });
    bob.hear("nor are two", unsaid);
    bob.hear("which ones", |e| matches!(e, Event::Gone(names) if *names == ["a", "b"]).then_some(()));
    bob.say(room, "three");
    alice.reads(room, "three");
    alice.say(room, "four");
    bob.reads(room, "four");
    // What he said before is there again, and he didn't need a new key for that.
    bob.reads(room, "one");
    assert_eq!(bob.me.as_ref().unwrap().device, device);
}

/// The app hears by number what became of each message, because what it says can be changed on the way, and two messages
/// can say the same.
#[test]
fn each_message_is_answered_by_its_number() {
    let (mut alice, _bob, room) = two(true);
    let path = alice.dir.join("here.txt");
    std::fs::write(&path, "here").unwrap();
    let here = Attach { path, name: "here.txt".into(), kind: FileKind::Other };
    let gone = Attach { path: alice.dir.join("nothing here"), name: "it.txt".into(), kind: FileKind::Other };
    let say = |p: &Pc, text: &str, files: Vec<Attach>, post: u64| {
        p.send(Cmd::Say { chat: room, text: text.into(), re: None, files, post });
    };
    say(&alice, "one\n\n\n\n\n\n\n\ntwo", vec![], 1);
    say(&alice, "", vec![here], 2);
    say(&alice, "", vec![gone], 3);
    let mut all = vec![];
    while all.len() < 3 {
        all.push(alice.hear("what became of it", |e| match e {
            Event::Sent { post, .. } => Some((true, *post)),
            Event::Unsaid { post, .. } => Some((false, Some(*post))),
            _ => None,
        }));
    }
    all.sort_by_key(|(_, post)| *post);
    assert_eq!(all, [(true, Some(1)), (true, Some(2)), (false, Some(3))]);
}

/// Showing a chat takes work, so that only happens when there is something to show.
#[test]
fn a_room_where_nothing_happens_rests() {
    let (mut alice, mut bob, room) = two(true);
    alice.send(Cmd::Look(Some(room)));
    bob.say(room, "good night");
    alice.reads(room, "good night");
    // The chat is looked at again a few seconds after the last message, and the seconds last longer where the timers of
    // the system are coarse, as on Windows.
    std::thread::sleep(std::time::Duration::from_secs(12));
    for p in [&mut alice, &mut bob] {
        p.see();
    }
    std::thread::sleep(std::time::Duration::from_secs(9));
    // Only the time it takes to the other one changes by itself.
    let device = |p: &Pc| p.me.as_ref().unwrap().device;
    set_delay(device(&alice), device(&bob), std::time::Duration::from_millis(80));
    std::thread::sleep(std::time::Duration::from_secs(3));
    for p in [&mut alice, &mut bob] {
        let mut all = p.see();
        assert!(all.contains(&common::DELAY));
        all.retain(|e| *e != common::DELAY);
        assert_eq!(all, [""; 0], "what {} shows anew", p.name);
    }
    bob.say(room, "still here");
    alice.reads(room, "still here");
}

/// Anyone can take any name. Whoever had it first in the room is the real one, also after leaving and coming back.
#[test]
fn the_one_who_copies_a_name_is_marked() {
    let (mut alice, mut bob, room) = two(true);
    let mut carol = Pc::person("Carol");
    carol.join(&alice.invite(room, true));
    let (b, c) = (bob.id(), carol.id());
    for p in [&mut alice, &mut bob] {
        p.until("she is there", |p| p.people.get(&c).is_some_and(|c| c.name == "Carol"));
    }
    bob.send(Cmd::LeaveRoom { room, delete: false });
    alice.until("he is gone", |p| !p.rooms[&room].members.iter().any(|(w, _)| *w == b));
    let link = alice.invite(room, true);
    bob.join(&link);
    alice.until("he is back", |p| p.rooms[&room].members.iter().any(|(w, _)| *w == b));
    let nick = |name: &str| Cmd::Nick { room, name: name.into(), face: Pick::Same };
    let named = |p: &Pc| {
        let all = p.chats.get(&room).into_iter().flat_map(|c| &c.msgs);
        let names = |m: &MsgView| match &m.notice {
            Some(Notice::Named { who, old, new }) => Some((*who, old.clone(), new.clone())),
            _ => None,
        };
        all.filter_map(names).collect::<Vec<_>>()
    };
    let line = |old: &str, new: &str| [(c, old.to_owned(), new.to_owned())];
    alice.send(Cmd::Look(Some(room)));
    carol.send(nick("B0b"));
    alice.until("she is marked", |p| p.people[&c].fresh && named(p) == line("Carol", "B0b"));
    assert!(!alice.people[&b].fresh, "and not the one who had the name first");
    bob.until("he knows it too", |p| p.people[&c].fresh);
    let mut alice = alice.again();
    alice.send(Cmd::Look(Some(room)));
    alice.until("that stays", |p| p.people.get(&c).is_some_and(|c| c.fresh) && named(p) == line("Carol", "B0b"));
    assert!(!alice.people[&b].fresh);
    // Alice says that it is fine, and that stays. It says nothing about the next name.
    alice.send(Cmd::SameName(c));
    alice.until("the mark is gone", |p| !p.people[&c].fresh);
    let mut alice = alice.again();
    alice.until("she knows", |p| p.people.get(&c).is_some_and(|c| c.name == "Carol" && c.online));
    assert!(!alice.people[&c].fresh, "and it stays gone");
    assert!(bob.people[&c].fresh, "it is only for her");
    carol.send(nick("Alice"));
    alice.until("another name is marked again", |p| p.people[&c].fresh);
    // Nobody passes for the owner.
    carol.send(nick("Alice"));
    bob.until("she is still marked", |p| p.people[&c].fresh && named(p) == line("Carol", "Alice"));
    assert!(!bob.people[&alice.id()].fresh);
    carol.send(nick("Carol"));
    bob.until("she has her own name again", |p| !p.people[&c].fresh && named(p).is_empty());
}

/// A chat that was opened at an early message has a way back to the newest ones, and goes on from there.
/// Someone who reads what was said long ago still gets to know that there is something new.
#[test]
fn new_ones_while_reading_early_ones() {
    let (mut alice, bob, room) = two(true);
    for i in 1..=150 {
        alice.say(room, &format!("message {i}"));
    }
    alice.reads(room, "message 150");
    alice.send(Cmd::Look(Some(room)));
    alice.send(Cmd::Older(room));
    alice.send(Cmd::Older(room));
    let early = alice.reads(room, "message 5").id;
    alice.send(Cmd::Around { chat: room, msg: early });
    alice.until("it is there", |p| !p.chats[&room].newest);
    assert!(!alice.chats[&room].came);
    bob.say(room, "are you there?");
    alice.until("something new came", |p| p.chats[&room].came);
    assert!(alice.msg(room, "are you there?").is_none());
    alice.send(Cmd::Newest(room));
    alice.reads(room, "are you there?");
    assert!(!alice.chats[&room].came);

    // The same while another window is in front of it.
    alice.send(Cmd::Around { chat: room, msg: early });
    alice.until("it is there again", |p| !p.chats[&room].newest);
    alice.send(Cmd::Look(None));
    // What comes while she still looks counts as read, so she has to be through with that first.
    alice.send(Cmd::Search { text: "message 5".into(), chat: Some(room) });
    alice.hear("what was found", |e| matches!(e, Event::Found { .. }).then_some(()));
    bob.say(room, "hello?");
    alice.until("he wrote", |p| p.chats[&room].unread > 0);
    alice.send(Cmd::Look(Some(room)));
    alice.until("she sees that there is something new", |p| p.chats[&room].came);
}

#[test]
fn from_an_early_message_to_the_newest() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lounge");
    for i in 1..=200 {
        alice.say(room, &format!("message {i}"));
    }
    alice.reads(room, "message 200");
    for _ in 0..3 {
        alice.send(Cmd::Older(room));
    }
    let early = alice.reads(room, "message 25").id;
    let all = |p: &Pc| -> Vec<String> {
        p.chats[&room].msgs.iter().filter(|m| m.notice.is_none()).map(|m| m.text.clone()).collect()
    };
    alice.send(Cmd::Newest(room));
    alice.until("only the newest are shown", |p| all(p).first().is_some_and(|t| t == "message 141"));
    // The ones around it are shown, however many were before.
    alice.send(Cmd::Around { chat: room, msg: early });
    alice.until("it is there", |p| p.msg(room, "message 25").is_some());
    assert_eq!((all(&alice).len(), alice.chats[&room].newest), (84, false));
    alice.send(Cmd::Newer(room));
    alice.until("the next ones come", |p| p.msg(room, "message 144").is_some());
    assert!(!alice.chats[&room].newest);
    alice.send(Cmd::Newer(room));
    alice.until("the newest come", |p| p.chats[&room].newest);
    // The first ones are far away by now.
    let said: Vec<String> = (24..=200).map(|i| format!("message {i}")).collect();
    assert_eq!(all(&alice), said, "also those of the same millisecond are in order");
    // From here on, new ones show as always.
    for i in 201..=300 {
        alice.send(Cmd::Draft { chat: room, text: String::new(), re: None });
        alice.say(room, &format!("message {i}"));
    }
    alice.reads(room, "message 300");
    alice.send(Cmd::Around { chat: room, msg: early });
    alice.until("it is there again", |p| p.msg(room, "message 25").is_some());
    alice.send(Cmd::Newest(room));
    alice.until("the newest are back", |p| p.chats[&room].newest && p.msg(room, "message 300").is_some());
    // Close to the end, both are on the screen together.
    let late = alice.reads(room, "message 280").id;
    alice.send(Cmd::Around { chat: room, msg: late });
    alice.until("it goes on to the end", |p| p.chats[&room].newest && p.msg(room, "message 220").is_some());
}

/// However far someone scrolls, only the part around them is loaded, and nothing is left out on the way.
#[test]
fn from_one_end_of_a_long_chat_to_the_other() {
    common::log();
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lounge");
    for i in 1..=700 {
        alice.say(room, &format!("{i}"));
    }
    alice.reads(room, "700");
    let all = |p: &Pc| -> Vec<u32> { p.chats[&room].msgs.iter().filter_map(|m| m.text.parse().ok()).collect() };
    for up in [true, false] {
        let mut was = all(&alice);
        while if up { was[0] > 1 } else { was[was.len() - 1] < 700 } {
            alice.send(if up { Cmd::Older(room) } else { Cmd::Newer(room) });
            alice.until("more of it comes", |p| all(p) != was);
            let now = all(&alice);
            assert!(now.windows(2).all(|w| w[0] + 1 == w[1]) && now.len() <= 180, "{now:?}");
            // What is on the screen is far from the end that went.
            let on = if up { was[0]..=was[0] + 50 } else { was[was.len() - 1] - 50..=was[was.len() - 1] };
            assert!(on.into_iter().all(|i| now.contains(&i)), "{was:?} {now:?}");
            was = now;
        }
        assert_eq!(alice.chats[&room].newest, !up);
    }
    alice.say(room, "701");
    alice.reads(room, "701");
}

/// Alice turns on that newcomers wait while Bob is away, and Bob lets Carol in while Alice is.
#[test]
fn a_newcomer_hears_that_they_have_to_wait() {
    common::log();
    let (mut alice, mut bob, mut carol) = (Pc::person("Alice"), Pc::person("Bob"), Pc::person("Carol"));
    let room = alice.make_room("Den");
    bob.join(&alice.invite(room, false));
    let (bobs, bob_dir) = bob.off();
    alice.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    alice.until("it is on", |p| p.rooms[&room].settings.approve);
    let (alices, alice_dir) = alice.off();
    let mut bob = Pc::at(&bobs, bob_dir);
    bob.until("he is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    carol.join(&bob.invite(room, false));
    let id = carol.id();
    let inside = move |p: &Pc| p.rooms[&room].members.iter().any(|m| m.0 == id);
    assert!(inside(&carol));
    let mut alice = Pc::at(&alices, alice_dir);
    bob.until("Bob hears it", |p| p.rooms[&room].settings.approve && !inside(p));
    alice.until("Carol waits", |p| p.rooms.get(&room).is_some_and(|r| r.waiting.len() == 1));
    carol.until("she hears it", |p| !inside(p));
}

/// What developers see of a folder without any network.
#[test]
fn a_look_into_a_folder() {
    let (mut a, mut b) = (Pc::person("Ada"), Pc::person("Ben"));
    let room = a.make_room("Den");
    b.join(&a.invite(room, false));
    a.say(room, "hello");
    b.reads(room, "hello");
    let (_, dir) = b.off();
    let theirs = warble_core::look::changes(&a.off().1, &[7; 32]).unwrap();
    let seen = warble_core::look::look(&dir, &[7; 32], Some(&theirs)).unwrap();
    for s in ["Den", "Ada: owner", "Ben: member", "in it", " 0 can't be read", "they agree", "2 members"] {
        assert!(seen.contains(s), "{s} is missing in {seen}");
    }
}

#[test]
fn nothing_goes_on_telling_what_was_deleted() {
    let (mut alice, mut bob, room) = two(true);
    alice.say(room, "@Bob the code is 1234");
    let m = bob.hear("what she said", |e| match e {
        Event::Told(t) if t.text == "@Bob the code is 1234" => Some(t.msg),
        _ => None,
    });
    alice.reads(room, "@Bob the code is 1234");
    alice.send(Cmd::Edit { chat: room, msg: m, text: "@Bob the code is secret".into() });
    let new = bob.hear("what it says now", |e| match e {
        Event::Retold { msg, text } if *msg == m => Some(text.clone()),
        _ => None,
    });
    assert_eq!(new, "@Bob the code is secret");
    alice.send(Cmd::Delete { chat: room, msg: m });
    bob.hear("that it is gone", |e| matches!(e, Event::Untold(l) if l.contains(&m)).then_some(()));
}

#[test]
fn someone_who_is_named_after_many_messages_hears_of_it() {
    let (alice, mut bob, room) = two(true);
    bob.send(Cmd::Notify { room, what: Tell::All });
    bob.until("he wants to hear of everything", |p| p.rooms[&room].tell == Tell::All);
    for n in 0..13 {
        alice.say(room, &format!("quick {n}"));
    }
    alice.say(room, "@Bob look at this");
    let told = |p: &Pc, s: &str| -> Vec<bool> {
        let all = p.rest.iter().filter_map(|e| if let Event::Told(t) = e { Some(t) } else { None });
        all.filter(|t| t.text.contains(s)).map(|t| t.at_you).collect()
    };
    bob.until("he hears that she named him", |p| told(p, "look at this") == [true]);
    // The others that had to wait are for nobody in particular, so they don't call anyone away.
    let quick = told(&bob, "quick").len();
    assert!(quick > 0 && quick < 13, "{quick}");
}

/// Someone who comes back into a room that is still here can hear from the others that they are in before the door that
/// they knocked on has answered. If they leave again right then, the answer comes too late to count.
#[test]
fn leaving_before_the_door_answers() {
    common::log();
    let (mut ana, mut bob) = (Pc::person("Ana"), Pc::person("Bob"));
    let shed = ana.make_room("Shed");
    bob.join(&ana.invite(shed, true));
    let him = bob.id();
    let den = ana.make_room("Den");
    let link = ana.invite(den, false);
    bob.join(&link);
    let out = |p: &Pc| p.rooms.get(&den).is_none_or(|r| r.out.is_some());
    for n in 0..4 {
        bob.send(Cmd::LeaveRoom { room: den, delete: false });
        bob.until("he is out", out);
        ana.until("she sees it", |p| p.rooms[&den].members.iter().all(|m| m.0 != him));
        bob.send(Cmd::Join { link: link.clone(), name: None });
        bob.until("he is in again", |p| !out(p));
        bob.send(Cmd::LeaveRoom { room: den, delete: n % 2 == 1 });
        bob.until("he is out again", out);
        for _ in 0..100 {
            bob.see();
            assert!(out(&bob), "he stays out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        ana.until("she sees that, too", |p| p.rooms[&den].members.iter().all(|m| m.0 != him));
        bob.send(Cmd::Join { link: link.clone(), name: None });
        bob.until("he is back", |p| !out(p));
    }
    // Whichever was faster, the window hears each time that nothing is going on any more.
    bob.until("every way in has ended", |p| {
        let count =
            |f: fn(&Joining) -> bool| p.rest.iter().filter(|e| matches!(e, Event::Joining(_, j) if f(j))).count();
        count(|j| matches!(j, Joining::Looking { .. })) == count(|j| matches!(j, Joining::In(_) | Joining::Left))
    });
}

/// Someone leaves while nobody else is there to hear it, and comes back by the invite. Whoever lets them in may still take
/// them for a member. They are only told that they are in once they are.
#[test]
fn coming_back_before_anyone_knows() {
    common::log();
    let (mut ana, mut bob) = (Pc::person("Ana"), Pc::person("Bob"));
    let den = ana.make_room("Den");
    let link = ana.invite(den, false);
    bob.join(&link);
    let him = bob.id();
    for _ in 0..2 {
        let (name, dir) = ana.off();
        bob.send(Cmd::LeaveRoom { room: den, delete: false });
        bob.until("he is out", |p| p.rooms[&den].out.is_some());
        bob.see();
        bob.rest.clear();
        bob.send(Cmd::Join { link: link.clone(), name: None });
        ana = Pc::at(&name, dir);
        bob.hear("he is in", |e| matches!(e, Event::Joining(_, Joining::In(_))).then_some(()));
        bob.until("he is really in", |p| p.rooms[&den].out.is_none());
        ana.until("she sees him", |p| p.rooms.get(&den).is_some_and(|r| r.members.iter().any(|m| m.0 == him)));
        std::thread::sleep(std::time::Duration::from_secs(2));
        bob.see();
        assert!(bob.rooms[&den].out.is_none(), "he stays in");
    }
}

/// The picture for the next start is there once, and only if nothing can have changed since.
#[test]
fn a_picture_for_the_next_start_counts_once() {
    let mut ada = Pc::person("Ada");
    let room = ada.make_room("One");
    ada.say(room, "hi");
    ada.reads(room, "hi");
    let (_, dir) = ada.off();
    // What a start finds, before it ends with another picture or without one.
    let run = |leaves: Option<&[u8]>| {
        let (core, mut events) = Core::start(config(dir.clone(), "Ada")).unwrap();
        let mut found = None;
        while found.is_none() {
            if matches!(events.blocking_recv().expect("it goes on"), Event::Loaded) {
                found = Some(core.still());
            }
        }
        if let Some(s) = leaves {
            core.send(Cmd::Still(s.to_vec()));
        }
        core.close();
        found.flatten()
    };
    let big: Vec<u8> = (0..700_000u32).map(|n| (n % 253) as u8).collect();
    assert_eq!(run(Some(&big)), None);
    assert_eq!(run(None), Some(big));
    assert_eq!(run(None), None);
    // An older version leaves it where it is, but not the time of its own end.
    run(Some(&[1, 2, 3]));
    let store = Store::open(&dir.join("warble.db"), &[7; 32]).unwrap();
    let was = store.get::<i64>("clock").unwrap().unwrap();
    store.set("clock", &(was + 1)).unwrap();
    drop(store);
    assert_eq!(run(None), None);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The window shows up as soon as it knows the rooms and the chat that was open last.
#[test]
fn the_start_tells_of_the_open_chat_first() {
    let mut ada = Pc::person("Ada");
    let rooms: Vec<Hash> = ["One", "Two", "Three"].iter().map(|n| ada.make_room(n)).collect();
    for r in &rooms {
        ada.say(*r, "hi");
        ada.reads(*r, "hi");
    }
    let (_, dir) = ada.off();
    for first in &rooms {
        let c = Config { first: Some(*first), ..config(dir.clone(), "Ada") };
        let (core, mut events) = Core::start(c).unwrap();
        let (mut before, mut chats, mut codes) = (None, vec![], BTreeSet::new());
        let mut known = BTreeSet::new();
        while chats.len() < 3 || codes.len() < 3 {
            match events.blocking_recv().expect("it goes on") {
                Event::Room(r) => {
                    known.insert(r.id);
                    codes.extend(r.code.is_some().then_some(r.id));
                }
                Event::Chat(c) => chats.push(c.id),
                Event::Loaded => before = Some((known.len(), chats.clone())),
                _ => {}
            }
        }
        assert_eq!(before, Some((3, vec![*first])));
        core.close();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Everything that is left in someone's database of what was said, and the files they have. They have to be off.
fn what_is_left(dir: &std::path::Path) -> (String, u64) {
    let s = Store::open(&dir.join("warble.db"), &[7; 32]).unwrap();
    let mut all = String::new();
    for (n, _) in s.rooms().unwrap() {
        let devices: Vec<_> = s.chains(n).unwrap().into_keys().collect();
        for o in s.said_by(n, &devices, 0, i64::MAX).unwrap() {
            all += &format!("{:?}\n", o.what);
        }
    }
    (all, size(&dir.join("files")))
}

/// An admin deletes a message with a file, an edit, a reply and a reaction from their second device, and isn't an admin any
/// more when someone comes back who was away all the while.
#[test]
fn a_deleted_message_is_gone_everywhere() {
    let (mut alice, mut bob, room) = two(true);
    let b = bob.id();
    let mut dora = Pc::person("Dora");
    dora.join(&alice.invite(room, true));
    let mut carol = Pc::person("Carol");
    carol.join(&alice.invite(room, true));
    alice.send(Cmd::SetRole { room, who: b, role: Role::Admin });
    let mut laptop = common::link(&mut bob, "Laptop");
    laptop.until("he is an admin there", |p| {
        p.rooms.get(&room).is_some_and(|r| r.members.contains(&(b, Role::Admin)) && r.members.len() == 4)
    });

    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "n".repeat(50_000)).unwrap();
    let a = Attach { path: dir.join("notes.txt"), name: "notes.txt".into(), kind: FileKind::Other };
    dora.send(Cmd::Say { chat: room, text: "first words".into(), re: None, files: vec![a], post: 0 });
    let m = dora.reads(room, "first words").id;
    alice.reads(room, "first words");
    dora.send(Cmd::Edit { chat: room, msg: m, text: "second words".into() });
    alice.reads(room, "second words");
    alice.send(Cmd::React { chat: room, msg: m, emoji: "👋".into(), yes: true });
    alice.send(Cmd::Say { chat: room, text: "an answer".into(), re: Some(m), files: vec![], post: 0 });
    for p in [&mut alice, &mut bob, &mut laptop, &mut dora, &mut carol] {
        assert_eq!(p.reads(room, "an answer").re, Some(m));
        p.until("all of it is here", |p| {
            p.msg(room, "second words").is_some_and(|m| m.reactions.len() == 1 && m.files[0].1 == Have::Here)
        });
    }
    let (name, home) = carol.off();
    assert!(what_is_left(&home).0.contains("second words"), "the check finds what is there");

    laptop.send(Cmd::Delete { chat: room, msg: m });
    let gone = |p: &Pc| p.chats[&room].msgs.iter().all(|x| x.id != m);
    for p in [&mut alice, &mut bob, &mut laptop, &mut dora] {
        p.until("it is gone", gone);
    }
    alice.send(Cmd::SetRole { room, who: b, role: Role::Member });
    for p in [&mut alice, &mut bob, &mut laptop, &mut dora] {
        p.until("he is no admin", |p| p.rooms[&room].members.contains(&(b, Role::Member)));
    }
    let (_, home_b) = bob.off();
    let (_, home_l) = laptop.off();
    let (_, home_a) = alice.off();

    let mut carol = Pc::at(&name, home);
    carol.until("it is gone", |p| p.chats.get(&room).is_some_and(|c| !c.msgs.is_empty()) && gone(p));
    assert!(carol.msg(room, "an answer").is_some());
    for p in [&mut carol, &mut dora] {
        for text in ["first", "second", "notes"] {
            p.send(Cmd::Search { text: text.into(), chat: None });
            let n = p.hear("what was found", |e| match e {
                Event::Found { hits, text: t, .. } if t == text => Some(hits.len()),
                _ => None,
            });
            assert_eq!(n, 0, "{} finds {text}", p.name);
        }
    }
    let homes = [home_a, home_b, home_l, carol.off().1, dora.off().1];
    for home in homes {
        let (said, files) = what_is_left(&home);
        assert!(said.contains("an answer"));
        assert!(!said.contains("words") && !said.contains("notes"), "{}: {said}", home.display());
        assert_eq!(files, 0, "{}", home.display());
        let _ = std::fs::remove_dir_all(home);
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A change that adds someone's name reaches them once, while the message is unread.
#[test]
fn a_name_that_is_added_later() {
    let (mut alice, mut bob, room) = two(true);
    let edit = |alice: &mut Pc, was: &str, now: &str| {
        let msg = alice.reads(room, was).id;
        alice.send(Cmd::Edit { chat: room, msg, text: now.into() });
        alice.reads(room, now);
    };
    alice.say(room, "come here");
    bob.reads(room, "come here");
    assert_eq!(bob.chats[&room].at, 0);
    edit(&mut alice, "come here", "@bob, come here");
    bob.hear("she names him", |e| matches!(e, Event::Told(t) if t.text == "@bob, come here" && t.at_you).then_some(()));
    bob.until("it counts", |p| p.chats[&room].at == 1 && p.chats[&room].unread == 1);
    // It named him before, so nothing is new about it.
    bob.rest.clear();
    edit(&mut alice, "@bob, come here", "@bob, come here now");
    // Once he has read it, a change calls nobody.
    alice.say(room, "read this");
    bob.reads(room, "read this");
    bob.send(Cmd::Look(Some(room)));
    bob.until("he has read it", |p| p.chats[&room].unread == 0);
    bob.send(Cmd::Look(None));
    edit(&mut alice, "read this", "@Bob, read this");
    bob.reads(room, "@Bob, read this");
    // More than ten things within ten seconds would be too much at once to call him again.
    std::thread::sleep(std::time::Duration::from_secs(10));
    alice.say(room, "`@Bob` is code");
    alice.say(room, "@Bob, the end");
    let texts = |p: &Pc| -> Vec<String> {
        p.rest.iter().filter_map(|e| if let Event::Told(t) = e { Some(t.text.clone()) } else { None }).collect()
    };
    bob.until("the last one", |p| texts(p).contains(&"@Bob, the end".to_owned()));
    assert_eq!(texts(&bob), ["@Bob, the end"]);
}

/// How many new messages there are, and how many of them are for one person, stays right whatever happens to them.
#[test]
fn new_messages_are_counted() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    alice.say(room, "hello");
    let hello = bob.reads(room, "hello").id;
    let counts = |p: &mut Pc, new: u32, at: u32| {
        let what = format!("{new} are new, {at} of them for her");
        p.until(&what, |p| p.chats.get(&room).is_some_and(|c| (c.unread, c.at) == (new, at)));
    };
    for text in ["one", "@alice two", "@everyone three", "for @Ally"] {
        bob.say(room, text);
    }
    counts(&mut alice, 4, 2);
    bob.send(Cmd::Say { chat: room, text: "hello yourself".into(), re: Some(hello), files: vec![], post: 0 });
    counts(&mut alice, 5, 3);
    let two = bob.reads(room, "@alice two").id;
    bob.send(Cmd::Delete { chat: room, msg: two });
    counts(&mut alice, 4, 2);
    alice.send(Cmd::Name("Ally".into()));
    counts(&mut alice, 4, 3);
    let (name, dir) = alice.off();
    let mut alice = Pc::at(&name, dir);
    counts(&mut alice, 4, 3);
    alice.send(Cmd::Look(Some(room)));
    counts(&mut alice, 0, 0);
}

/// Two admins who don't hear of each other decide differently about someone who waits. Once they do, that person is in the
/// room if the room says so, and nowhere else, also if they were away when it was decided.
fn one_says_yes_and_one_says_no(no_first: bool, away: bool) {
    common::log();
    let [mut ann, mut ben, mut cleo, mut dov] = ["Ann", "Ben", "Cleo", "Dov"].map(Pc::person);
    let room = ann.make_room("Lounge");
    let link = ann.invite(room, false);
    for p in [&mut ben, &mut cleo] {
        p.join(&link);
        let who = p.id();
        ann.until("they are in", |p| p.rooms[&room].members.iter().any(|m| m.0 == who));
        ann.send(Cmd::SetRole { room, who, role: Role::Admin });
        p.until("an admin", |p| p.rooms.get(&room).is_some_and(|r| r.members.contains(&(who, Role::Admin))));
    }
    ann.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    ann.until("it is set", |p| p.rooms[&room].settings.approve);
    let device = |p: &Pc| p.me.as_ref().unwrap().device;
    let (b, others) = (device(&ben), [device(&ann), device(&cleo)]);
    dov.send(Cmd::Join { link, name: None });
    let who = dov.id();
    for p in [&mut ann, &mut ben, &mut cleo] {
        p.until("he asks", |p| p.rooms[&room].waiting.iter().any(|w| w.0 == who));
    }
    others.iter().for_each(|o| set_cut(b, *o, true));
    let far = [ann.id(), cleo.id()];
    ben.until("they are gone", |p| far.iter().all(|w| !matches!(p.people[w].reach, Reach::Linked(..))));
    let knows = |p: &mut Pc, yes: bool| {
        p.send(Cmd::LetIn { room, who, yes });
        p.until("it is said", |p| p.rooms[&room].waiting.is_empty());
    };
    let pause = || std::thread::sleep(std::time::Duration::from_millis(300));
    if no_first {
        knows(&mut cleo, false);
        pause();
        knows(&mut ben, true);
    } else {
        knows(&mut ben, true);
        pause();
        knows(&mut cleo, false);
    }
    dov.hear("an answer", |e| matches!(e, Event::Joining(_, Joining::In(_) | Joining::Refused)).then_some(()));
    let inside = |p: &Pc| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.iter().any(|m| m.0 == who));
    let meet = || others.iter().for_each(|o| set_cut(b, *o, false));
    let agree = |p: &mut Pc| p.within(30, "the earlier one counts", |p| inside(p) != no_first);
    if away {
        let gone = dov.off();
        meet();
        [&mut ann, &mut ben, &mut cleo].into_iter().for_each(agree);
        dov = Pc::at(&gone.0, gone.1);
    } else {
        meet();
    }
    [&mut dov, &mut ann, &mut ben, &mut cleo].into_iter().for_each(agree);
    if no_first {
        ann.say(room, "only for us");
        ben.reads(room, "only for us");
        dov.see();
        assert!(dov.msg(room, "only for us").is_none());
    }
}

#[test]
fn a_yes_before_a_no() {
    one_says_yes_and_one_says_no(false, false);
}

#[test]
fn a_no_before_a_yes() {
    one_says_yes_and_one_says_no(true, false);
}

#[test]
fn a_yes_before_a_no_while_away() {
    one_says_yes_and_one_says_no(false, true);
}

#[test]
fn a_no_before_a_yes_while_away() {
    one_says_yes_and_one_says_no(true, true);
}

/// Someone reads the start of a young room while it grows past what is loaded at first. Nothing above them goes away.
#[test]
fn the_start_stays_while_someone_reads_it() {
    let (mut alice, bob, room) = two(true);
    for i in 1..=57 {
        alice.say(room, &format!("message {i}"));
    }
    alice.reads(room, "message 57");
    alice.send(Cmd::Look(Some(room)));
    alice.send(Cmd::Stay(Some(room)));
    for i in 1..=6 {
        bob.say(room, &format!("answer {i}"));
        alice.reads(room, &format!("answer {i}"));
        assert!(alice.msg(room, "message 1").is_some() && !alice.chats[&room].more, "answer {i}");
    }
    // Back at the end, only the newest stay.
    alice.send(Cmd::Stay(None));
    alice.send(Cmd::Newest(room));
    alice.until("the start goes", |p| p.chats[&room].more && p.msg(room, "message 1").is_none());
}

/// Friends show what someone writes very fast only bit by bit. Whoever wrote it sees what they can't see yet, all of it
/// comes in the end, and in order.
#[test]
fn what_friends_hold_back_waits_here_too() {
    let (mut alice, mut bob, room) = two(true);
    bob.until("a quiet start", |p| p.rooms.contains_key(&room));
    for i in 1..=14 {
        alice.say(room, &format!("fast {i}"));
    }
    bob.reads(room, "fast 5");
    assert!(bob.msg(room, "fast 14").is_none());
    let slowed = |p: &Pc| p.chats[&room].msgs.iter().any(|m| m.wait == Some(Wait::Slowed));
    alice.until("she sees that the last ones wait", slowed);
    assert_eq!(alice.chats[&room].waiting, 0, "they are with Bob already, so she may quit");
    bob.within(20, "all of it comes", |p| p.msg(room, "fast 14").is_some());
    let said: Vec<String> =
        bob.chats[&room].msgs.iter().filter_map(|m| m.text.strip_prefix("fast ").map(Into::into)).collect();
    assert_eq!(said, (1..=14).map(|i| i.to_string()).collect::<Vec<_>>());
    alice.within(10, "nothing waits any more", |p| p.chats[&room].msgs.iter().all(|m| m.wait.is_none()));
}

/// Whoever wants to quit gets to know how many messages nobody else has yet.
#[test]
fn messages_that_wait_are_counted() {
    let (mut alice, bob, room) = two(true);
    let gone = bob.off();
    for t in ["one", "two", "three"] {
        alice.say(room, t);
    }
    alice.until("all three wait", |p| p.chats[&room].waiting == 3);
    let _bob = Pc::moved(&gone.0, gone.1);
    alice.within(60, "nothing waits", |p| p.chats[&room].waiting == 0);
}

/// What can't go out any more isn't counted: in a room this person has left, or for someone they have blocked.
#[test]
fn messages_that_cannot_go_out_are_not_counted() {
    let (mut alice, mut bob, room) = two(true);
    let (a, b) = (alice.id(), bob.id());
    alice.say(b, "hello");
    bob.reads(a, "hello");
    let gone = bob.off();
    alice.say(room, "to the room");
    alice.say(b, "to you");
    let waiting = |p: &Pc| (p.chats[&room].waiting, p.chats[&b].waiting);
    let never = |p: &Pc, c: Hash, t: &str| p.msg(c, t).is_some_and(|m| m.wait == Some(Wait::Never));
    alice.until("both wait", |p| waiting(p) == (1, 1));
    alice.send(Cmd::LeaveRoom { room, delete: false });
    alice.until("only the other waits", |p| waiting(p) == (0, 1) && never(p, room, "to the room"));
    alice.send(Cmd::Block { who: b, yes: true });
    alice.until("nothing waits", |p| waiting(p) == (0, 0) && never(p, b, "to you"));
    // It goes out after all once they aren't blocked any more.
    alice.send(Cmd::Block { who: b, yes: false });
    alice.until("it waits again", |p| waiting(p) == (0, 1) && !never(p, b, "to you"));
    let mut bob = Pc::moved(&gone.0, gone.1);
    bob.within(60, "he gets it", |p| p.msg(a, "to you").is_some());
    alice.within(60, "nothing waits any more", |p| waiting(p) == (0, 0));
}

/// An answer shows what it answers, however long ago that was.
#[test]
fn an_answer_to_an_old_message() {
    let (alice, mut bob, room) = two(true);
    alice.say(room, "the question");
    let old = bob.reads(room, "the question").id;
    for i in 1..=90 {
        bob.say(room, &format!("message {i}"));
    }
    bob.reads(room, "message 90");
    bob.send(Cmd::Newest(room));
    bob.until("it is out of the list", |p| p.msg(room, "the question").is_none());
    let say = Cmd::Say { chat: room, text: "the answer".into(), re: Some(old), files: vec![], post: 0 };
    bob.send(say);
    let quoted = |p: &Pc| p.chats[&room].quoted.iter().map(|m| (m.who, m.text.clone())).collect::<Vec<_>>();
    bob.until("it shows", |p| quoted(p).len() == 1);
    assert_eq!(quoted(&bob), [(alice.id(), "the question".to_owned())]);
    alice.send(Cmd::Edit { chat: room, msg: old, text: "changed".into() });
    bob.until("the change shows there, too", |p| quoted(p).first().is_some_and(|q| q.1 == "changed"));
    alice.send(Cmd::Delete { chat: room, msg: old });
    bob.until("nothing is left of it", |p| quoted(p).is_empty());
}

/// The same for a room that this person was removed from while they were away.
#[test]
fn messages_from_before_a_removal_are_not_counted() {
    let (mut alice, mut bob, room) = two(true);
    let b = bob.id();
    let gone = alice.off();
    bob.say(room, "too late");
    bob.until("it waits", |p| p.chats[&room].waiting == 1);
    let bob = bob.off();
    alice = Pc::moved(&gone.0, gone.1);
    alice.until("she has the room", |p| p.rooms.contains_key(&room));
    alice.send(Cmd::Remove { room, who: vec![b], since: None });
    alice.until("he is out", |p| p.rooms[&room].members.len() == 1);
    let mut bob = Pc::moved(&bob.0, bob.1);
    bob.within(60, "he hears it", |p| p.rooms.get(&room).is_some_and(|r| r.out.is_some()));
    bob.until("nothing waits", |p| p.chats.get(&room).is_some_and(|c| c.waiting == 0));
    assert_eq!(bob.reads(room, "too late").wait, Some(Wait::Never));
    alice.see();
    assert!(alice.msg(room, "too late").is_none());
}
