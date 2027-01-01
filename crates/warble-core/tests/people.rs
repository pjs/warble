// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{Pc, config, link};
use warble_core::api::{Attach, Linking, Notice, Opens, Pick, Safe, Showing, Wait};
use warble_core::{Cmd, Config, Core, Event, Fail};
use warble_crypto::hybrid::{Key, Public, Seed, Signature, Use};
use warble_crypto::identity::{Master, Person};
use warble_crypto::{Hash, pack, seal};
use warble_net::Here;
use warble_net::pretend::set_cut;
use warble_sync::cards::{DeviceCard, DeviceGone, Signed};
use warble_sync::log::{FileKind, Moment, What};
use warble_sync::members::{Act, Members};
use warble_sync::store::{Op, OpKind, Store};

fn open(dir: &std::path::Path) -> Store {
    Store::open(&dir.join("warble.db"), &[7; 32]).unwrap()
}

#[test]
fn two_people_talk() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    alice.say(room, "anyone here?");
    alice.reads(room, "anyone here?");
    let link = alice.invite(room, true);
    assert_eq!(bob.join(&link), room);
    bob.reads(room, "anyone here?");
    bob.say(room, "hi!");
    alice.reads(room, "hi!");
    bob.until("he knows who made the room", |p| {
        p.people.get(&alice.id()).is_some_and(|a| a.name == "Alice" && a.online)
    });
    alice.until("she knows who came", |p| p.people.get(&bob.id()).is_some_and(|b| b.name == "Bob" && b.online));

    // Both close the app and come back.
    let mut bob = bob.again();
    bob.until("his room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 2));
    bob.say(room, "back again");
    alice.reads(room, "back again");
}

#[test]
fn a_message_request() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    alice.send(Cmd::MyLink);
    let link = alice.hear("her link", |e| match e {
        Event::DmLink(l) => l.clone(),
        _ => None,
    });
    bob.send(Cmd::ReadDmLink(link.clone()));
    let info = bob.hear("whose link it is", |e| match e {
        Event::DmInfo(Ok(i)) => Some(i.clone()),
        _ => None,
    });
    assert_eq!(info.who, alice.id());
    bob.send(Cmd::Knock { link, text: "hello from Bob".into() });
    alice.until("the request comes", |p| p.requests.iter().any(|r| r.text == "hello from Bob" && r.name == "Bob"));
    bob.until("it says that she was asked", |p| p.people.get(&alice.id()).is_some_and(|a| a.asked));
    alice.send(Cmd::Request { who: bob.id(), yes: true });
    alice.reads(bob.id(), "hello from Bob");
    alice.until("no request is left", |p| p.requests.is_empty());
    bob.until("she has accepted", |p| p.people.get(&alice.id()).is_some_and(|a| !a.asked && a.name == "Alice"));
    alice.say(bob.id(), "hi Bob");
    bob.reads(alice.id(), "hi Bob");
}

/// Two people have each other's links and write at nearly the same time, before either has heard of the other.
#[test]
fn both_write_first() {
    common::log();
    for wait in [false, true] {
        let mut all = [Pc::person("Alice"), Pc::person("Bob")];
        let ids = [all[1].id(), all[0].id()];
        let links = all.each_mut().map(|p| {
            p.send(Cmd::MyLink);
            p.hear("the link", |e| match e {
                Event::DmLink(l) => l.clone(),
                _ => None,
            })
        });
        let [a, b] = &mut all;
        a.send(Cmd::Knock { link: links[1].clone(), text: "cross by Alice".into() });
        if wait {
            b.until("the request comes", |p| !p.requests.is_empty());
        } else {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        b.send(Cmd::Knock { link: links[0].clone(), text: "cross by Bob".into() });
        let both = |p: &Pc, who| ["cross by Alice", "cross by Bob"].iter().all(|t| p.msg(who, t).is_some());
        for (p, who) in all.iter_mut().zip(ids) {
            p.until("both messages are there", |p| both(p, who) && p.requests.is_empty());
            p.until("nobody waits for an answer", |p| p.people.get(&who).is_some_and(|x| !x.asked));
        }
        // Each of them once, and in the order in which they were written.
        for (p, who) in all.iter_mut().zip(ids) {
            p.say(who, &format!("{who:?}"));
        }
        for (p, who) in all.iter_mut().zip(ids) {
            let theirs = format!("{:?}", if who == ids[0] { ids[1] } else { ids[0] });
            p.reads(who, &theirs);
            assert!(both(p, who), "{wait}: something is gone again");
            let texts: Vec<_> =
                p.chats[&who].msgs.iter().filter(|m| m.text.contains("cross")).map(|m| &*m.text).collect();
            assert_eq!(texts, ["cross by Alice", "cross by Bob"]);
        }
        for (p, who) in all.into_iter().zip(ids) {
            let mut p = p.again();
            p.until("both are still there", |p| both(p, who) && p.requests.is_empty());
        }
    }
}

#[test]
fn what_a_request_said_keeps_its_time_and_place() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    alice.send(Cmd::MyLink);
    let link = alice.hear("her link", |e| match e {
        Event::DmLink(l) => l.clone(),
        _ => None,
    });
    bob.send(Cmd::Knock { link, text: "hello from Bob".into() });
    bob.say(alice.id(), "it is about the trip");
    let first = bob.reads(alice.id(), "hello from Bob").at;
    let second = bob.reads(alice.id(), "it is about the trip").at;
    alice.until("both came", |p| p.requests.iter().any(|r| r.text == "hello from Bob\n\nit is about the trip"));
    let known = alice.id();
    // Still there after a restart, before anything has been answered.
    let mut bob = bob.again();
    bob.until("he waits for her", |p| p.people.get(&known).is_some_and(|a| a.asked && a.name == "Alice"));
    assert_eq!(bob.reads(known, "hello from Bob").at, first);
    assert_eq!(bob.reads(known, "it is about the trip").at, second);
    // She answers before he hears that she has accepted.
    let (name, dir) = bob.off();
    alice.send(Cmd::Request { who: alice.requests[0].who, yes: true });
    let who = alice.requests[0].who;
    alice.say(who, "welcome");
    alice.reads(who, "welcome");
    let mut bob = Pc::at(&name, dir);
    for (p, chat) in [(&mut bob, known), (&mut alice, who)] {
        p.until("all of it is there", |p| {
            p.msg(chat, "hello from Bob").is_some()
                && p.msg(chat, "it is about the trip").is_some()
                && p.msg(chat, "welcome").is_some()
        });
        let all: Vec<_> = p.chats[&chat].msgs.iter().map(|m| (m.text.as_str(), m.at)).collect();
        assert_eq!(all[..2], [("hello from Bob", first), ("it is about the trip", second)], "{all:?}");
        assert_eq!(all[2].0, "welcome", "{all:?}");
    }
    // She has read it all before, and that counts on a device that comes later, too.
    assert_eq!(alice.chats[&who].unread, 0);
    let mut laptop = self::link(&mut alice, "Laptop");
    laptop.reads(who, "welcome");
    laptop.reads(who, "hello from Bob");
    laptop.until("nothing is new there", |p| p.chats[&who].unread == 0);
    bob.say(known, "hello from Bob");
    alice.until("a new message is new", |p| p.chats[&who].unread == 1);
    laptop.until("there as well", |p| p.chats[&who].unread == 1);
}

#[test]
fn a_direct_message_from_a_room() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    bob.join(&link);
    bob.until("she is online", |p| p.people.get(&alice.id()).is_some_and(|a| a.online));
    bob.send(Cmd::Direct(alice.id()));
    bob.say(alice.id(), "psst");
    alice.until("it comes in", |p| p.msg(bob.id(), "psst").is_some() || !p.requests.is_empty());
    if !alice.requests.is_empty() {
        alice.send(Cmd::Request { who: bob.id(), yes: true });
    }
    alice.reads(bob.id(), "psst");
    alice.say(bob.id(), "what?");
    bob.reads(alice.id(), "what?");
}

#[test]
fn other_digits_link_nothing() {
    common::log();
    let mut old = Pc::person("Alice");
    let mut new = Pc::new("Laptop");
    new.until("nobody is here", |p| p.fresh);
    old.send(Cmd::LinkOther);
    let words = old.hear("a code", |e| match e {
        Event::Linking(Linking::Code { words, .. }) => Some(words.join(" ")),
        _ => None,
    });
    new.send(Cmd::LinkHere(words));
    let digits = new.hear("six digits", |e| match e {
        Event::Linking(Linking::Show(d)) => Some(d.clone()),
        _ => None,
    });
    old.hear("the other device is there", |e| matches!(e, Event::Linking(Linking::Digits)).then_some(()));
    let first = if digits.starts_with('1') { "2" } else { "1" };
    old.send(Cmd::LinkDigits(format!("{first}{}", &digits[1..])));
    old.hear("they aren't the ones", |e| matches!(e, Event::Linking(Linking::Wrong)).then_some(()));
    new.hear("both say so", |e| matches!(e, Event::Linking(Linking::Unlike)).then_some(()));
    assert_eq!(old.me.as_ref().unwrap().devices.len(), 1);
}

#[test]
fn a_second_device() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    alice.say(room, "before the laptop");
    let l = alice.invite(room, true);
    bob.join(&l);
    bob.say(room, "read on the PC");
    alice.reads(room, "read on the PC");
    alice.until("it is new", |p| p.chats[&room].unread == 1);
    alice.send(Cmd::Look(Some(room)));
    alice.until("she read it", |p| p.chats[&room].unread == 0);
    alice.send(Cmd::Look(None));
    let files = |p: &Pc| std::fs::read_dir(p.dir.join("files")).map_or(0, |d| d.flatten().count());
    let attach = |p: &Pc, name: &str| {
        let path = p.dir.join(name);
        std::fs::write(&path, format!("a few words in {name}")).unwrap();
        vec![Attach { path, name: name.into(), kind: FileKind::Other }]
    };
    let list = attach(&alice, "list.txt");
    alice.send(Cmd::Say { chat: room, text: "a list".into(), re: None, files: list, post: 0 });
    alice.reads(room, "a list");
    let mut laptop = link(&mut alice, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.reads(room, "before the laptop");
    laptop.until("the file from before is there, too", |p| files(p) == 1);
    laptop.reads(room, "read on the PC");
    laptop.until("nothing is new there either", |p| p.chats[&room].unread == 0);
    laptop.say(room, "from the laptop");
    let m = bob.reads(room, "from the laptop");
    assert_eq!(m.who, alice.id());
    alice.reads(room, "from the laptop");
    assert_eq!(alice.chats[&room].unread, 0, "nobody has to read what they wrote themselves");
    bob.say(room, "to both");
    laptop.reads(room, "to both");
    alice.reads(room, "to both");

    // Direct messages are on both, too.
    laptop.until("he is online", |p| p.people.get(&bob.id()).is_some_and(|b| b.online));
    laptop.send(Cmd::Direct(bob.id()));
    laptop.say(bob.id(), "just us");
    bob.until("it comes in", |p| p.msg(alice.id(), "just us").is_some() || !p.requests.is_empty());
    if !bob.requests.is_empty() {
        bob.send(Cmd::Request { who: alice.id(), yes: true });
    }
    bob.reads(alice.id(), "just us");
    alice.reads(bob.id(), "just us");
    assert_eq!(alice.chats[&bob.id()].unread, 0);

    // One is taken off the list again.
    let notes = attach(&laptop, "notes.txt");
    laptop.send(Cmd::Say { chat: room, text: "for later".into(), re: None, files: notes, post: 0 });
    laptop.reads(room, "for later");
    assert_eq!(files(&laptop), 2);
    alice.until("what the laptop sent comes to the PC", |p| files(p) == 2);
    // What was being written there goes as well, also if it is said once more while the laptop is signed out.
    let write = |p: &Pc, text: &str| {
        for chat in [room, bob.id()] {
            p.send(Cmd::Draft { chat, text: text.into(), re: None });
        }
    };
    write(&laptop, "never sent");
    laptop.send(Cmd::Still(vec![1, 2, 3]));
    let gone = laptop.me.as_ref().unwrap().device;
    laptop.fresh = false;
    alice.send(Cmd::RemoveDevice(gone));
    laptop.hear("it is signed out", |e| matches!(e, Event::TakenOff).then_some(()));
    write(&laptop, "never sent either");
    laptop.until("nothing of it stays there", |p| p.fresh && files(p) == 0);
    alice.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    alice.say(room, "without the laptop");
    bob.reads(room, "without the laptop");
    // What may be left of its data somewhere can't be opened any more, and it goes on with a new key.
    // Opening one that isn't there yet would make it with the wrong key.
    let made = |p: &Pc| std::fs::metadata(p.dir.join("warble.db")).is_ok_and(|m| m.len() > 0);
    laptop.until("there is a new database", |p| made(p));
    let opens = |k: &[u8; 32]| warble_core::look::changes(&laptop.dir, k);
    assert!(matches!(opens(&[7; 32]), Err(Fail::Key)));
    assert!(opens(&common::key(&laptop.dir)).is_ok());
    let (name, dir) = laptop.off();
    let store = Store::open(&dir.join("warble.db"), &common::key(&dir)).unwrap();
    // The first two say which kinds of messages are known and how the search works, and are written whenever a
    // database is opened.
    assert_eq!(store.names().unwrap(), ["kinds", "plainer words", "port"]);
    assert!(store.drafts().unwrap().is_empty() && store.rooms().unwrap().is_empty());
    drop(store);
    let mut laptop = Pc::at(&name, dir);
    laptop.until("nobody is here", |p| p.fresh);
    laptop.send(Cmd::Finish { name: "Dora".into(), face: Pick::Letter });
    laptop.until("there is someone new", |p| p.me.as_ref().is_some_and(|m| m.name == "Dora"));
    let dora = laptop.id();
    let mut laptop = laptop.again();
    laptop.until("she is still there", |p| p.me.is_some());
    assert_eq!(laptop.id(), dora);
}

/// Someone puts the data of another account in the place of this one's while Warble runs. Signing out then deletes none of
/// it, not even a file that both accounts have. What belongs to this account goes once its folder is back.
#[cfg(unix)]
#[test]
fn signing_out_leaves_the_files_of_others_alone() {
    let mut alice = Pc::person("Alice");
    let room = alice.make_room("Lounge");
    let mut laptop = link(&mut alice, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let names = |dir: &std::path::Path| {
        let mut all: Vec<_> = std::fs::read_dir(dir.join("files")).unwrap().map(|f| f.unwrap().file_name()).collect();
        all.sort();
        all
    };
    let path = laptop.dir.join("notes.txt");
    std::fs::write(&path, "notes").unwrap();
    let a = Attach { path, name: "notes.txt".into(), kind: FileKind::Other };
    laptop.send(Cmd::Say { chat: room, text: "for later".into(), re: None, files: vec![a], post: 0 });
    laptop.reads(room, "for later");
    let own = names(&laptop.dir);
    assert_eq!(own.len(), 1);

    let (_, theirs) = Pc::person("Bob").off();
    std::fs::write(theirs.join("files").join("ab".repeat(32)), "a file").unwrap();
    std::fs::copy(laptop.dir.join("files").join(&own[0]), theirs.join("files").join(&own[0])).unwrap();
    let before = names(&theirs);
    let (place, aside) = (laptop.dir.clone(), common::folder("aside"));
    std::fs::rename(&place, &aside).unwrap();
    std::fs::rename(&theirs, &place).unwrap();
    laptop.fresh = false;
    alice.send(Cmd::RemoveDevice(laptop.me.as_ref().unwrap().device));
    laptop.hear("it is signed out", |e| matches!(e, Event::TakenOff).then_some(()));
    laptop.until("nobody is here", |p| p.fresh);
    let (name, _) = laptop.off();
    assert_eq!(names(&place), before);

    std::fs::remove_dir_all(&place).unwrap();
    std::fs::rename(&aside, &place).unwrap();
    assert_eq!(names(&place), own);
    let mut laptop = Pc::at(&name, place);
    laptop.until("nobody is here", |p| p.fresh);
    assert!(names(&laptop.dir).is_empty());
}

/// Whoever can't read what was said before they came gets the names from the one who let them in. A second device gets
/// them from the first.
#[test]
fn a_second_device_knows_the_names() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    alice.say(room, "not for newcomers");
    let l = alice.invite(room, false);
    bob.join(&l);
    let knows = |p: &Pc| p.people.get(&alice.id()).is_some_and(|a| a.name == "Alice");
    bob.until("he knows her", knows);
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.until("it knows her too", knows);
    // Only the first one can show his recovery code, and the laptop doesn't claim that he has it.
    let me = |p: &Pc| p.me.as_ref().map(|m| (m.safe == Safe::Unsaved, m.code_saved));
    assert_eq!((me(&bob), me(&laptop)), (Some((true, false)), Some((false, false))));
    bob.send(Cmd::WordsSaved(None));
    laptop.until("it knows that he has it now", |p| me(p) == Some((false, true)));
    let mut laptop = laptop.again();
    laptop.until("it still does", knows);
}

/// Whoever turned a call down on one device didn't miss it on another one that was off.
#[test]
fn a_call_turned_down_on_another_device() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    let (a, b) = (alice.id(), bob.id());
    alice.until("he is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    alice.send(Cmd::Direct(b));
    alice.say(b, "got a minute?");
    bob.until("it comes in", |p| p.msg(a, "got a minute?").is_some() || !p.requests.is_empty());
    if !bob.requests.is_empty() {
        bob.send(Cmd::Request { who: a, yes: true });
    }
    bob.reads(a, "got a minute?");
    let mut laptop = link(&mut bob, "Laptop");
    laptop.reads(a, "got a minute?");
    let laptop = laptop.off();
    let calls = |p: &Pc| -> Vec<Notice> { p.chats[&a].msgs.iter().filter_map(|m| m.notice.clone()).collect() };
    let turned_down = |p: &Pc| calls(p).iter().filter(|n| matches!(n, Notice::TurnedDown { .. })).count();
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    bob.send(Cmd::PickUp { who: a, yes: false });
    alice.hear("he doesn't want to", |e| matches!(e, Event::Missed { out: true, .. }).then_some(()));
    bob.until("the chat says so", |p| turned_down(p) == 1);
    alice.say(b, "later then");
    bob.reads(a, "later then");
    let mut laptop = Pc::at(&laptop.0, laptop.1);
    laptop.reads(a, "later then");
    laptop.until("it says so too", |p| turned_down(p) == 1);
    assert!(!calls(&laptop).iter().any(|n| matches!(n, Notice::Call { .. } | Notice::HungUp { .. })));
}

/// A call between two goes on when one of them takes it over on another device, and it is over soon after that device was
/// taken off.
#[test]
fn a_call_moves_to_another_device() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    let (a, b) = (alice.id(), bob.id());
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it knows Alice", |p| p.people.get(&a).is_some_and(|a| a.online));
    alice.until("Bob is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    alice.send(Cmd::Call(b));
    for p in [&mut bob, &mut laptop] {
        p.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    }
    bob.send(Cmd::PickUp { who: a, yes: true });
    bob.hear("Bob is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    laptop.hear("it rings no more", |e| matches!(e, Event::Ringing { on: false, .. }).then_some(()));
    std::thread::sleep(std::time::Duration::from_secs(2));
    alice.see();
    laptop.send(Cmd::Call(a));
    laptop.hear("it is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    bob.hear("the first device hears where the call is now", |e| matches!(e, Event::InCallOn(_)).then_some(()));
    bob.hear("it isn't here any more", |e| matches!(e, Event::InCall(None)).then_some(()));
    std::thread::sleep(std::time::Duration::from_secs(3));
    let over = |e: &Event| matches!(e, Event::InCall(None) | Event::Ringing { on: true, .. });
    for p in [&mut alice, &mut laptop] {
        p.see();
        assert!(!p.rest.iter().any(over), "{} is still in the call", p.name);
    }
    let gone = laptop.me.as_ref().unwrap().devices.iter().find(|d| d.name == "Laptop's PC").unwrap().id;
    let start = std::time::Instant::now();
    bob.send(Cmd::RemoveDevice(gone));
    alice.hear("nobody is left in it", |e| matches!(e, Event::InCall(None)).then_some(()));
    assert!(start.elapsed().as_secs() < 15, "{:?}", start.elapsed());
}

/// When someone answers on two devices at once, the call goes on with one of them, and the other one knows it at once.
#[test]
fn a_call_answered_on_two_devices() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    let (a, b) = (alice.id(), bob.id());
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it knows Alice", |p| p.people.get(&a).is_some_and(|a| a.online));
    alice.until("Bob is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    let sleep = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    let is_in = |p: &mut Pc| {
        p.see();
        let last = |e: &Event| if let Event::InCall(c) = e { Some(c.is_some()) } else { None };
        p.rest.iter().rev().find_map(last).unwrap_or_default()
    };
    for wait in [0, 0, 5, 30, 200, 1000] {
        for p in [&mut alice, &mut bob, &mut laptop] {
            p.see();
            p.rest.clear();
        }
        alice.send(Cmd::Call(b));
        for p in [&mut bob, &mut laptop] {
            p.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
        }
        bob.send(Cmd::PickUp { who: a, yes: true });
        sleep(wait);
        laptop.send(Cmd::Call(a));
        sleep(1500);
        for _ in 0..25 {
            let (one, other) = (is_in(&mut bob), is_in(&mut laptop));
            assert!(one != other, "after {wait} ms, he is in it with {}", if one { "both" } else { "none" });
            assert!(is_in(&mut alice), "after {wait} ms, it is over for her");
            sleep(100);
        }
        alice.send(Cmd::LeaveVoice);
        for p in [&mut bob, &mut laptop] {
            p.until("it is over", |p| {
                let last = |e: &Event| if let Event::InCall(c) = e { Some(c.is_some()) } else { None };
                !p.rest.iter().rev().find_map(last).unwrap_or_default()
            });
        }
        sleep(1500);
    }
}

/// "Answer" is pressed on two devices at nearly the same moment. One of them goes into the call, and the other one learns
/// within a second that it doesn't, also if it heard of the first one just before.
#[test]
fn two_devices_answer_at_the_same_instant() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    let (a, b) = (alice.id(), bob.id());
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it knows Alice", |p| p.people.get(&a).is_some_and(|a| a.online));
    alice.until("Bob is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    let sleep = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    // What the device shows: it is in the call as soon as "Answer" was pressed, until it hears something else.
    let shows = |p: &mut Pc| {
        p.see();
        let last = |e: &Event| match e {
            Event::InCall(c) => Some(c.is_some()),
            Event::CallGone(_) => Some(false),
            _ => None,
        };
        p.rest.iter().rev().find_map(last).unwrap_or(true)
    };
    for wait in [0, 1, 2, 3, 5, 10, 20, 50] {
        alice.send(Cmd::Call(b));
        for p in [&mut bob, &mut laptop] {
            p.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
            p.rest.clear();
        }
        bob.send(Cmd::PickUp { who: a, yes: true });
        sleep(wait);
        laptop.send(Cmd::PickUp { who: a, yes: true });
        sleep(1000);
        for _ in 0..10 {
            let (one, other) = (shows(&mut bob), shows(&mut laptop));
            assert!(one != other, "after {wait} ms, {} of them shows the call", if one { "each" } else { "none" });
            sleep(100);
        }
        let out = if shows(&mut bob) { &laptop } else { &bob };
        assert!(out.rest.iter().any(|e| matches!(e, Event::InCallOn(_))), "after {wait} ms, it doesn't say where");
        alice.send(Cmd::LeaveVoice);
        for p in [&mut bob, &mut laptop] {
            p.until("it is over", |p| {
                let last = |e: &Event| match e {
                    Event::InCall(c) => Some(c.is_some()),
                    Event::CallGone(_) => Some(false),
                    _ => None,
                };
                !p.rest.iter().rev().find_map(last).unwrap_or(true)
            });
        }
        sleep(1500);
    }
}

/// A device that only shows a stream isn't in the way of the one that someone talks on.
#[test]
fn watching_on_one_device_and_talking_on_another() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, false);
    bob.join(&l);
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let (a, b) = (alice.id(), bob.id());
    alice.send(Cmd::Voice { room, side: String::new() });
    alice.send(Cmd::Show(Some(Showing { layers: vec![(960, 540, 30, 1500)], ..Showing::default() })));
    laptop.until("it sees the stream", |p| {
        p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == a && t.shows.is_some())
    });
    laptop.send(Cmd::Watch { who: a, level: 0, plays: 0, on: true });
    alice.until("someone watches", |p| p.core.media().watched()[0].on);
    bob.send(Cmd::Voice { room, side: String::new() });
    let talks = |p: &Pc| {
        let all = &p.rooms[&room].voice;
        all.iter().flat_map(|(_, t)| t).any(|t| t.who == b && !t.watching && t.watches.contains(&a))
    };
    for p in [&mut alice, &mut bob, &mut laptop] {
        p.until("he talks and watches", talks);
    }
    std::thread::sleep(std::time::Duration::from_secs(3));
    for p in [&mut alice, &mut bob, &mut laptop] {
        p.see();
        assert!(talks(p), "{} sees that it stays like that", p.name);
    }
    assert!(alice.core.media().watched()[0].on);
    // On the other hand, he talks on one of them at a time.
    laptop.send(Cmd::Voice { room, side: String::new() });
    let on = bob.hear("he hears where he is now", |e| if let Event::InCallOn(d) = e { Some(*d) } else { None });
    assert_eq!(bob.me.as_ref().unwrap().devices.iter().find(|d| d.id == on).unwrap().name, "Laptop's PC");
    bob.hear("he isn't in voice here any more", |e| matches!(e, Event::InCall(None)).then_some(()));
    alice.until("he is there once", |p| p.rooms[&room].voice.iter().flat_map(|(_, t)| t).count() == 2);
}

/// The key that a person's devices share, as it is in their files.
fn ring(dir: &std::path::Path) -> Option<Vec<u8>> {
    let s = open(dir);
    let kept = s.rooms().unwrap().into_iter().flat_map(|(n, _)| s.of_kind(n, OpKind::Keep).unwrap());
    let one = |o: Op| match o.what {
        Some(What::Keep { name, value }) if name == "ring" => Some((o.link.at, value)),
        _ => None,
    };
    let copied = s.all::<(Moment, Option<Vec<u8>>)>("copied ").unwrap().into_iter();
    let all = kept.filter_map(one).chain(copied.filter(|(name, _)| name.ends_with("ring")).map(|(_, v)| v));
    all.max_by_key(|(at, _)| *at).and_then(|(_, v)| v)
}

/// Whoever has a stolen device knows that key, and could read the copies that friends hold.
#[test]
fn a_reset_changes_the_key_of_the_copies() {
    common::log();
    let wait = || std::thread::sleep(std::time::Duration::from_secs(5));
    let mut bob = Pc::person("Bob");
    bob.make_room("Lounge");
    wait();
    bob.until("his devices have a key", |p| ring(&p.dir).is_some());
    let (name, dir) = bob.off();
    let before = ring(&dir).expect("there is one");
    let mut bob = Pc::at(&name, dir);
    bob.until("he is back", |p| p.me.is_some());
    bob.send(Cmd::Words);
    let code = bob.hear("24 words", |e| if let Event::Words(w) = e { Some(w.join(" ")) } else { None });
    let old = bob.id();
    bob.send(Cmd::NewIdentity(common::secret(&code)));
    bob.until("he is someone new with his name", |p| p.me.as_ref().is_some_and(|m| m.id != old && m.name == "Bob"));
    wait();
    let (_, dir) = bob.off();
    let after = ring(&dir).expect("there is another");
    assert!(before != after);
}

/// Whoever was removed and comes back brings their other devices along.
#[test]
fn coming_back_with_two_devices() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.say(room, "one");
    alice.reads(room, "one");
    for by in ["Alice", "Bob"] {
        if by == "Alice" {
            alice.send(Cmd::Remove { room, who: vec![bob.id()], since: None });
        } else {
            bob.send(Cmd::LeaveRoom { room, delete: true });
        }
        alice.until("he is out", |p| p.rooms[&room].members.len() == 1);
        std::thread::sleep(std::time::Duration::from_secs(1));
        let l = alice.invite(room, true);
        bob.send(Cmd::Join { link: l, name: None });
        // Someone who was removed has to be let in.
        if by == "Alice" {
            alice.until("he asks", |p| !p.rooms[&room].waiting.is_empty());
            alice.send(Cmd::LetIn { room, who: bob.id(), yes: true });
        }
        // What is written on the other one at once waits until that is let in as well.
        laptop.until("it hears of it", |p| p.rooms.get(&room).is_some_and(|r| r.out.is_none() && r.members.len() == 2));
        laptop.say(room, &format!("early after {by}"));
        alice.reads(room, &format!("early after {by}"));
        bob.until("he is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 2));
        for (p, text) in [(&laptop, "from the laptop"), (&bob, "from the PC")] {
            std::thread::sleep(std::time::Duration::from_secs(3));
            p.say(room, &format!("{text} after {by}"));
        }
        for p in [&mut alice, &mut bob, &mut laptop] {
            p.reads(room, &format!("from the PC after {by}"));
            p.reads(room, &format!("from the laptop after {by}"));
        }
    }
}

/// Deleting a room means on every device of that person, as the app says.
#[test]
fn deleting_a_room_on_all_devices() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let mut laptop = link(&mut bob, "Laptop");
    for keep in [true, false] {
        let room = alice.make_room("Lounge");
        let l = alice.invite(room, true);
        bob.join(&l);
        alice.say(room, "hello");
        for p in [&mut bob, &mut laptop] {
            p.reads(room, "hello");
        }
        bob.send(Cmd::LeaveRoom { room, delete: !keep });
        alice.until("he is out", |p| p.rooms[&room].members.len() == 1);
        if keep {
            for p in [&mut bob, &mut laptop] {
                p.until("he is out here", |p| p.rooms[&room].out.is_some());
                p.reads(room, "hello");
            }
            bob.send(Cmd::DeleteRoom(room));
        }
        for p in [&mut bob, &mut laptop] {
            p.until("the room is gone", |p| !p.rooms.contains_key(&room));
        }
        alice.reads(room, "hello");
    }
}

/// A device that was off while its person left a room still has it, and doesn't bring it back to the others.
#[test]
fn a_deleted_room_stays_away() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let mut laptop = link(&mut bob, "Laptop");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let (name, dir) = laptop.off();
    bob.send(Cmd::LeaveRoom { room, delete: true });
    alice.until("he is out", |p| p.rooms[&room].members.len() == 1);
    bob.until("the room is gone", |p| !p.rooms.contains_key(&room));
    // Nobody else can tell the laptop.
    alice.off();
    let mut laptop = Pc::at(&name, dir);
    laptop.until("it starts", |p| p.me.is_some());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while std::time::Instant::now() < end {
        for p in [&mut bob, &mut laptop] {
            p.see();
        }
        assert!(!bob.rooms.contains_key(&room), "it is back");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!laptop.rooms.contains_key(&room), "it is still there");
}

#[test]
fn coming_back_with_the_words() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    alice.say(room, "an old message");
    let l = alice.invite(room, true);
    bob.join(&l);
    bob.reads(room, "an old message");
    alice.send(Cmd::Words);
    let words = alice.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    alice.send(Cmd::WordsSaved(Some(Opens::Passphrase(common::secret("a long enough passphrase")))));
    alice.until("they are saved", |p| p.me.as_ref().unwrap().safe != Safe::Unsaved);
    let id = alice.id();
    std::thread::sleep(std::time::Duration::from_secs(8));
    drop(alice);

    let mut back = Pc::new("Alice");
    back.until("nobody is here", |p| p.fresh);
    back.send(Cmd::Recover(common::secret(&words)));
    back.until("it is her again", |p| p.me.as_ref().is_some_and(|m| m.id == id));
    // Nobody online knows where the new PC is, so someone has to give it a way in.
    let l = bob.invite(room, true);
    back.send(Cmd::Join { link: l, name: None });
    back.until("the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    back.reads(room, "an old message");
    back.say(room, "new PC, same me");
    let m = bob.reads(room, "new PC, same me");
    assert_eq!(m.who, id);
}

/// The recovery code brings back who someone is, but not what they are called. The first chat that comes back tells.
#[test]
fn a_name_comes_back_with_the_first_chat() {
    common::log();
    let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    alice.send(Cmd::MyLink);
    let link = alice.hear("her link", |e| match e {
        Event::DmLink(l) => l.clone(),
        _ => None,
    });
    let (her, him) = (alice.id(), bob.id());
    bob.send(Cmd::Knock { link: link.clone(), text: "hello from Bob".into() });
    alice.until("the request comes", |p| p.requests.iter().any(|r| r.text == "hello from Bob"));
    alice.send(Cmd::Request { who: him, yes: true });
    alice.say(him, "hi Bob");
    bob.reads(her, "hi Bob");
    let words = words(&mut bob);
    bob.off();

    let mut back = Pc::new("New PC");
    back.until("nobody is here", |p| p.fresh);
    back.send(Cmd::Recover(common::secret(&words)));
    back.until("it is him again", |p| p.me.as_ref().is_some_and(|m| m.id == him));
    assert_eq!(back.me.as_ref().unwrap().name, "");
    back.send(Cmd::Knock { link, text: "it is me".into() });
    alice.reads(him, "it is me");
    back.until("he has his name", |p| p.me.as_ref().unwrap().name == "Bob");
    // He is still called that after a restart, and what he says now counts more.
    let mut back = back.again();
    back.until("it starts", |p| p.me.as_ref().is_some_and(|m| m.name == "Bob"));
    back.send(Cmd::Name("Rob".into()));
    back.until("he has the new one", |p| p.me.as_ref().unwrap().name == "Rob");
    alice.until("she sees it", |p| p.people.get(&him).is_some_and(|b| b.name == "Rob"));
}

/// With nothing but the recovery code, someone joins one room again, and all the others follow by themselves.
#[test]
fn every_room_comes_back_with_the_words() {
    common::log();
    let [mut alice, mut bob, mut carol] = ["Alice", "Bob", "Carol"].map(Pc::person);
    let [lounge, porch, yard, den] = ["Lounge", "Porch", "Yard", "Den"].map(|n| alice.make_room(n));
    for room in [lounge, porch, yard] {
        bob.join(&alice.invite(room, true));
    }
    // Someone who has left a room doesn't get it back.
    alice.send(Cmd::LeaveRoom { room: yard, delete: true });
    alice.until("she is out", |p| !p.rooms.contains_key(&yard));
    let (words, id) = (words(&mut alice), alice.id());
    // What friends hold is written right after the start, and then at most every 30 seconds. Nothing but Carol's coming
    // changes it after that.
    let mut alice = alice.again();
    std::thread::sleep(std::time::Duration::from_secs(4));
    carol.join(&alice.invite(den, true));
    std::thread::sleep(std::time::Duration::from_secs(33));
    drop(alice.off());

    let mut new = come_back(&words, id, lounge, &mut bob);
    // Bob is linked to the new device already, and Carol has never seen it.
    new.until("the other room with Bob is back", |p| p.rooms.get(&porch).is_some_and(|r| r.ready));
    new.until("the one with Carol, too", |p| p.rooms.get(&den).is_some_and(|r| r.ready));
    for (friend, room) in [(&mut bob, porch), (&mut carol, den)] {
        new.say(room, "same me");
        assert_eq!(friend.reads(room, "same me").who, id);
    }
    assert!(!new.rooms.contains_key(&yard));
}

/// The first friend to answer was removed from one of the rooms while they were away, and doesn't know it. What they do
/// there doesn't count, so the new device has to find someone else.
#[test]
fn back_through_someone_who_was_removed() {
    common::log();
    let [mut alice, mut bob, mut mallory] = ["Alice", "Bob", "Mallory"].map(Pc::person);
    let [lounge, den] = ["Lounge", "Den"].map(|n| alice.make_room(n));
    mallory.join(&alice.invite(lounge, true));
    mallory.join(&alice.invite(den, true));
    bob.join(&alice.invite(den, true));
    let (words, id, m) = (words(&mut alice), alice.id(), mallory.id());
    let friends = [bob.id(), m];
    // What friends hold is written anew at most every 30 seconds, but always after the start.
    let mut alice = alice.again();
    alice.until("both are there", |p| friends.iter().all(|f| p.people.get(f).is_some_and(|f| f.online)));
    std::thread::sleep(std::time::Duration::from_secs(4));
    let mallory = mallory.off();
    alice.send(Cmd::Remove { room: den, who: vec![m], since: None });
    bob.until("she is out", |p| p.rooms[&den].members.len() == 2);
    drop(alice.off());
    let bob = bob.off();

    let mut mallory = Pc::at(&mallory.0, mallory.1);
    mallory.until("she has the room", |p| p.rooms.get(&lounge).is_some_and(|r| r.ready));
    let mut new = come_back(&words, id, lounge, &mut mallory);
    new.until("the other room is back", |p| p.rooms.contains_key(&den));
    let mut bob = Pc::at(&bob.0, bob.1);
    // The next time that everyone is asked can be a minute away.
    new.within(90, "she hears who is out", |p| p.rooms.get(&den).is_some_and(|r| r.ready && r.members.len() == 2));
    // For a moment she is on nobody's list, and can't write.
    for _ in 0..30 {
        new.say(den, "without her");
        std::thread::sleep(std::time::Duration::from_secs(1));
        bob.see();
        if bob.msg(den, "without her").is_some() {
            break;
        }
    }
    assert_eq!(bob.reads(den, "without her").who, id);
    mallory.see();
    assert!(mallory.msg(den, "without her").is_none());
}

/// The first friend to answer is out of one of the rooms by then. Someone who is still in it has to put the device back.
#[test]
fn back_past_someone_who_is_out() {
    common::log();
    let [mut alice, mut cy, mut bill] = ["Alice", "Cy", "Bill"].map(Pc::person);
    let (lounge, yard) = (alice.make_room("Lounge"), cy.make_room("Yard"));
    bill.join(&alice.invite(lounge, true));
    bill.join(&cy.invite(yard, true));
    alice.join(&cy.invite(yard, true));
    // Alice and Cy share another room, so they get a link even if he doesn't know that she is back in this one.
    let shed = alice.make_room("Shed");
    cy.join(&alice.invite(shed, true));
    let (words, id, b) = (words(&mut alice), alice.id(), bill.id());
    std::thread::sleep(std::time::Duration::from_secs(33));
    drop(alice.off());
    cy.send(Cmd::Remove { room: yard, who: vec![b], since: None });
    bill.until("he hears it", |p| p.rooms.get(&yard).is_some_and(|r| r.out.is_some()));
    let cy = cy.off();

    let new = come_back(&words, id, lounge, &mut bill);
    // Long enough for him to answer.
    std::thread::sleep(std::time::Duration::from_secs(3));
    new.say(yard, "too early");
    drop(bill.off());
    // With a new start, no try from before she was in goes on.
    let new = new.off();
    let mut cy = Pc::at(&cy.0, cy.1);
    let mut new = Pc::at(&new.0, new.1);
    let ready = |p: &Pc, r: &Hash| p.rooms.get(r).is_some_and(|r| r.ready && r.members.len() == 2);
    new.within(90, "both are back", |p| ready(p, &yard) && ready(p, &shed));
    new.say(yard, "from her");
    cy.say(yard, "from him");
    assert_eq!(cy.reads(yard, "from her").who, id);
    new.reads(yard, "from him");
}

/// Two devices that don't reach each other, and each removes the other one. Whichever was removed first has to go, and
/// the other one stays with all that it has, also for those who heard the later removal first.
#[test]
fn two_devices_remove_each_other() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    bob.join(&alice.invite(room, true));
    let (mut laptop, mut tower) = (link(&mut alice, "Laptop"), link(&mut alice, "Tower"));
    for p in [&mut laptop, &mut tower] {
        p.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
        p.until("it knows the others", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 3));
    }
    laptop.say(room, "one");
    for p in [&mut alice, &mut bob, &mut tower] {
        p.reads(room, "one");
    }
    let device = |p: &Pc| p.me.as_ref().unwrap().device;
    let (here, gone, others) = (device(&alice), device(&laptop), [device(&laptop), device(&tower), device(&bob)]);
    others.iter().for_each(|d| set_cut(here, *d, true));
    alice.until("nobody is there", |p| {
        !p.people[&bob.id()].online && p.me.iter().flat_map(|m| &m.devices).all(|d| d.here || !d.online)
    });
    alice.send(Cmd::RemoveDevice(gone));
    alice.until("the laptop is out", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 2));
    laptop.send(Cmd::RemoveDevice(here));
    for p in [&mut laptop, &mut tower] {
        p.until("the PC is out", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 2));
    }
    laptop.say(room, "two");
    bob.reads(room, "two");
    (alice.fresh, laptop.fresh, tower.fresh) = (false, false, false);
    others.iter().for_each(|d| set_cut(here, *d, false));
    laptop.until("it is signed out", |p| p.fresh);
    for p in [&mut alice, &mut tower] {
        p.until("two are left", |p| {
            let names: Vec<_> = p.me.iter().flat_map(|m| &m.devices).map(|d| d.name.as_str()).collect();
            names.len() == 2 && !names.contains(&"Laptop")
        });
    }
    for (p, text) in [(&alice, "three"), (&tower, "four"), (&bob, "five")] {
        p.say(room, text);
    }
    for p in [&mut alice, &mut tower, &mut bob] {
        for t in ["three", "four", "five"] {
            p.reads(room, t);
        }
    }
    assert!(!alice.fresh && !tower.fresh);
}

/// A lost PC comes back after its person went on with the recovery code on a new one and took it off the list. The new
/// device has a list of its own that never had the lost one on it.
#[test]
fn a_lost_device_stays_out() {
    common::log();
    let (mut lost, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = lost.make_room("Lounge");
    let l = lost.invite(room, true);
    bob.join(&l);
    let (words, id, device) = (words(&mut lost), lost.id(), lost.me.as_ref().unwrap().device);
    let (name, dir) = lost.off();

    let mut new = come_back(&words, id, room, &mut bob);
    new.until("both are there", |p| p.me.as_ref().unwrap().devices.len() == 2);
    new.send(Cmd::RemoveDevice(device));
    new.until("only the new one is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    let later = new.make_room("Made later");
    let mut lost = Pc::at(&name, dir);
    lost.until("it is signed out", |p| p.fresh);
    assert!(!lost.rooms.contains_key(&later));
    std::thread::sleep(std::time::Duration::from_secs(5));
    new.say(room, "still me");
    bob.reads(room, "still me");
    assert_eq!(new.me.as_ref().unwrap().devices.len(), 1);
}

/// The same, but the lost PC first meets another device of the same person that hasn't heard of any of this.
#[test]
fn a_lost_device_beside_one_that_does_not_know() {
    common::log();
    let (mut lost, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = lost.make_room("Lounge");
    let l = lost.invite(room, true);
    bob.join(&l);
    let mut laptop = link(&mut lost, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.say(room, "from the laptop");
    lost.reads(room, "from the laptop");
    let (words, id, device) = (words(&mut lost), lost.id(), lost.me.as_ref().unwrap().device);
    let (lost, laptop) = (lost.off(), laptop.off());

    let mut new = come_back(&words, id, room, &mut bob);
    new.until("all three are there", |p| p.me.as_ref().unwrap().devices.len() == 3);
    new.send(Cmd::RemoveDevice(device));
    new.until("the lost one is off", |p| p.me.as_ref().unwrap().devices.len() == 2);
    let gone = |n: &Notice| matches!(n, Notice::DeviceGone { .. });
    bob.until("he knows, too", |p| p.chats[&room].msgs.iter().any(|m| m.notice.as_ref().is_some_and(gone)));
    let (new, bob) = (new.off(), bob.off());

    let (mut lost, mut laptop) = (Pc::at(&lost.0, lost.1), Pc::at(&laptop.0, laptop.1));
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.say(room, "nobody else is here");
    lost.reads(room, "nobody else is here");

    let mut bob = Pc::at(&bob.0, bob.1);
    let mut new = Pc::at(&new.0, new.1);
    lost.until("it is signed out", |p| p.fresh);
    let all = |p: &Pc| p.me.as_ref().is_some_and(|m| m.devices.len() == 2 && m.devices.iter().all(|d| d.id != device));
    laptop.until("the lost one is off", all);
    new.until("the two know each other", all);
    let later = new.make_room("Made later");
    laptop.until("it has the new room", |p| p.rooms.get(&later).is_some_and(|r| r.ready));
    laptop.say(room, "both are left");
    bob.reads(room, "both are left");
    new.reads(room, "both are left");
    assert!(all(&new) && all(&laptop));
}

/// A device that was taken off stays out of the rooms its person came into afterwards, too.
#[test]
fn a_lost_device_stays_out_of_later_rooms() {
    common::log();
    let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let laptop = link(&mut alice, "Laptop");
    let device = laptop.me.as_ref().unwrap().device;
    let laptop = laptop.off();
    alice.send(Cmd::RemoveDevice(device));
    alice.until("only one is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    let den = bob.make_room("Den");
    alice.join(&bob.invite(den, true));
    alice.say(den, "here");
    bob.reads(den, "here");
    std::thread::sleep(std::time::Duration::from_secs(2));
    drop(alice.off());

    let mut laptop = Pc::at(&laptop.0, laptop.1);
    laptop.until("it is itself", |p| p.me.is_some());
    laptop.send(Cmd::Join { link: bob.invite(den, true), name: None });
    std::thread::sleep(std::time::Duration::from_secs(12));
    bob.say(den, "not for the laptop");
    std::thread::sleep(std::time::Duration::from_secs(3));
    laptop.see();
    assert!(!laptop.rooms.get(&den).is_some_and(|r| r.ready));
    assert!(laptop.msg(den, "not for the laptop").is_none());
}

/// The backup is older than the move of a friend to another PC, so neither the new device nor the friend can find each
/// other. Only the lost PC knows both, and it is still online.
#[test]
fn a_lost_device_that_is_still_online() {
    common::log();
    let (mut lost, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = bob.make_room("Lounge");
    lost.join(&bob.invite(room, true));
    let (alice, him) = (lost.id(), bob.id());
    lost.until("he is online", |p| p.people.get(&him).is_some_and(|b| b.online));
    lost.send(Cmd::Direct(him));
    lost.say(him, "before");
    bob.until("it comes in", |p| p.msg(alice, "before").is_some() || !p.requests.is_empty());
    if !bob.requests.is_empty() {
        bob.send(Cmd::Request { who: alice, yes: true });
    }
    bob.reads(alice, "before");
    let (_, device) = (words(&mut lost), lost.me.as_ref().unwrap().device);
    let file = std::env::temp_dir().join(format!("warble-backup-{:x}", common::rand()));
    lost.send(Cmd::Export { path: file.clone(), history: true, pass: Some(common::secret("a long enough one")) });
    lost.hear("it is written", |e| matches!(e, Event::Exported(Ok(()))).then_some(()));

    let old = bob.me.as_ref().unwrap().device;
    let mut moved = link(&mut bob, "His new PC");
    moved.until("it has the chat", |p| p.msg(alice, "before").is_some());
    moved.say(alice, "from the new PC");
    lost.reads(him, "from the new PC");
    drop(bob);
    moved.send(Cmd::RemoveDevice(old));
    moved.until("the old one is off", |p| p.me.as_ref().unwrap().devices.len() == 1);

    let mut new = Pc::new("Her new PC");
    new.until("nobody is here", |p| p.fresh);
    new.send(Cmd::Restore { path: file.clone(), secret: common::secret("a long enough one") });
    new.until("it is her again", |p| p.me.as_ref().is_some_and(|m| m.id == alice));
    new.until("both are there", |p| p.me.as_ref().unwrap().devices.len() == 2);
    new.send(Cmd::RemoveDevice(device));
    lost.until("it is signed out", |p| p.fresh);
    new.say(him, "found you");
    moved.reads(alice, "found you");
    new.until("only the new one is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    let _ = std::fs::remove_file(file);
}

fn words(p: &mut Pc) -> String {
    p.send(Cmd::Words);
    let words = p.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    p.send(Cmd::WordsSaved(None));
    words
}

/// Someone signs in on a new PC with nothing but the recovery code.
fn come_back(words: &str, id: Hash, room: Hash, friend: &mut Pc) -> Pc {
    let mut new = Pc::new("New PC");
    new.until("nobody is here", |p| p.fresh);
    new.send(Cmd::Recover(common::secret(words)));
    new.until("it is the same person", |p| p.me.as_ref().is_some_and(|m| m.id == id));
    new.send(Cmd::Join { link: friend.invite(room, true), name: None });
    new.until("the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    new
}

/// The parts of an account and of a copy that friends hold, in the order they are stored.
type Account = (Person, Seed, Vec<u8>, [u8; 32], Card, Signed<(Hash, Public)>, Vec<u8>, Hash, Option<Hash>);
type Copy = (Hash, u64, Card, Signature, (Vec<u8>, Vec<u8>, Vec<u8>));
type Card = Signed<DeviceCard>;

/// A copy of someone's lists as a changed app could write it on one of their devices.
fn forged(by: &Account, number: u64, keeps: Vec<(String, Moment, Option<Vec<u8>>)>) -> Copy {
    let (who, k) = (by.0.id(), [5; 32]);
    let record = (keeps, Vec::<Hash>::new(), Vec::<(DeviceCard, Here)>::new());
    let body = seal::seal(&k, &who.0, &[&[1][..], &pack(&record)].concat());
    let sealed = (vec![], seal::seal_to(&by.6, &who.0, &k).unwrap(), body);
    let print = pack(&(who, number, Hash::of("warble copy", &[&sealed.0, &sealed.1, &sealed.2])));
    (who, number, by.4.clone(), Key::from_seed(&by.1).sign(Use::Record, &print), sealed)
}

/// A copy is large, so friends get a new one only when something in it is new.
#[test]
fn friends_keep_the_copy_they_have() {
    common::log();
    let [mut alice, mut bob, carol] = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = alice.make_room("Lounge");
    bob.join(&alice.invite(room, true));
    let (id, friend, blocked) = (alice.id(), bob.id(), carol.id());
    let pause = || std::thread::sleep(std::time::Duration::from_secs(5));
    let held = |bob: Pc| {
        let (name, dir) = bob.off();
        let c: Copy = open(&dir).get(&format!("copy {} new", id.hex())).unwrap().expect("he holds one");
        (c.1, Pc::at(&name, dir))
    };
    let start = |p: Pc| {
        let mut p = p.again();
        p.until("he is there", |p| p.people.get(&friend).is_some_and(|b| b.online));
        pause();
        p
    };
    let mut alice = start(alice);
    alice.within(60, "he holds a copy", |_| number_held(&bob.dir, &id) > 0);
    let (first, bob) = held(bob);
    bob.say(room, "something to read");
    let mut alice = start(alice);
    alice.reads(room, "something to read");
    alice.send(Cmd::Look(Some(room)));
    pause();
    let alice = start(alice);
    let (second, bob) = held(bob);
    assert_eq!(first, second, "nothing that matters changed");

    let alice = start(alice);
    alice.send(Cmd::Block { who: blocked, yes: true });
    pause();
    let _alice = start(alice);
    assert!(held(bob).0 > second, "she blocked someone");
}

/// The number that a copy of someone's lists gets at this moment, which is its date.
fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as u64
}

/// The number of the newest copy of someone's lists that a friend holds.
fn number_held(dir: &std::path::Path, who: &Hash) -> u64 {
    type Sealed = (Vec<u8>, Vec<u8>, Vec<u8>);
    type Held = (Hash, u64, Signed<DeviceCard>, Signature, Sealed);
    open(dir).get::<Held>(&format!("copy {} new", who.hex())).unwrap().map_or(0, |c| c.1)
}

/// The first friend to answer was away for long and holds an old copy. The newer one still counts when it comes, even if
/// the key for a person's devices is another one by then.
#[test]
fn a_newer_copy_comes_after_an_old_one() {
    common::log();
    let [mut alice, mut bob, mut carol, mut dave] = ["Alice", "Bob", "Carol", "Dave"].map(Pc::person);
    let room = alice.make_room("Lounge");
    for p in [&mut bob, &mut carol, &mut dave] {
        p.join(&alice.invite(room, true));
    }
    let (words, id) = (words(&mut alice), alice.id());
    let (friend, blocked) = (bob.id(), dave.id());
    let before = now();
    let laptop = link(&mut alice, "Laptop");
    let device = laptop.me.as_ref().unwrap().device;
    drop(laptop.off());
    let mut alice = alice.again();
    alice.until("he is there", |p| p.people.get(&friend).is_some_and(|b| b.online));
    std::thread::sleep(std::time::Duration::from_secs(5));
    alice.within(60, "he holds a copy", |_| number_held(&bob.dir, &id) > before);
    let bob = bob.off();

    // This one may have to wait for half a minute after the one before.
    let removed = now();
    alice.send(Cmd::RemoveDevice(device));
    alice.until("only one is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    alice.within(60, "she holds a copy with the new key", |_| number_held(&carol.dir, &id) > removed);
    let before = now();
    alice.send(Cmd::Block { who: blocked, yes: true });
    alice.until("he is blocked", |p| p.people.get(&blocked).is_some_and(|c| c.blocked));
    let mut alice = alice.again();
    alice.until("she holds the newest copy", |_| number_held(&carol.dir, &id) > before);
    drop(alice.off());
    let carol = carol.off();

    let mut bob = Pc::at(&bob.0, bob.1);
    let mut new = come_back(&words, id, room, &mut bob);
    std::thread::sleep(std::time::Duration::from_secs(4));
    new.see();
    assert!(!new.people.get(&blocked).is_some_and(|c| c.blocked), "his copy is from before");
    // Longer than it takes until the copies are looked at again.
    std::thread::sleep(std::time::Duration::from_secs(62));
    let _carol = Pc::at(&carol.0, carol.1);
    new.within(60, "he is blocked again", |p| p.people.get(&blocked).is_some_and(|c| c.blocked));
}

/// Whoever has a stolen device that was removed can still write a copy for the recovery code, with a higher number than
/// the real one, and a friend's app may hand it over.
#[test]
fn a_removed_device_writes_no_lists_for_the_recovery_code() {
    common::log();
    let [mut alice, mut bob, mut carol] = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = alice.make_room("Lounge");
    for p in [&mut bob, &mut carol] {
        p.join(&alice.invite(room, true));
    }
    let stolen = link(&mut alice, "Laptop");
    let device = stolen.me.as_ref().unwrap().device;
    let (_, dir) = stolen.off();
    let thief: Account = open(&dir).get("account").unwrap().unwrap();
    alice.send(Cmd::RemoveDevice(device));
    alice.until("only one is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    let (id, blocked, friend) = (alice.id(), carol.id(), bob.id());
    let before = now();
    alice.send(Cmd::Block { who: blocked, yes: true });
    alice.until("she is blocked", |p| p.people.get(&blocked).is_some_and(|c| c.blocked));
    let words = words(&mut alice);
    // What friends hold is written right after the start.
    let mut alice = alice.again();
    alice.until("he is there", |p| p.people.get(&friend).is_some_and(|b| b.online));
    std::thread::sleep(std::time::Duration::from_secs(5));
    alice.within(60, "he holds a copy that says so", |_| number_held(&bob.dir, &id) > before);
    drop(alice.off());

    let (name, dir) = bob.off();
    let s = open(&dir);
    let slot = |n: &str| format!("copy {} {n}", id.hex());
    let real: Copy = s.get(&slot("new")).unwrap().expect("he holds one");
    let later = Moment { ms: real.1 as i64 + 60_000, tick: 0 };
    let keep = |name: String, value: Vec<u8>| (name, later, Some(value));
    let keeps = vec![
        keep("me".into(), pack(&("Thief", warble_sync::members::Icon::Letter))),
        keep(format!("block/{}", friend.hex()), pack(&true)),
    ];
    s.set(&slot("new"), &forged(&thief, real.1 + 1000, keeps.clone())).unwrap();
    // With a number from far ahead, no other copy would ever count again.
    s.set(&slot("m0"), &forged(&thief, u64::MAX, keeps.clone())).unwrap();

    s.set(&slot("m1"), &real).unwrap();
    // With the identity key, a thief can also sign a device that no room has ever heard of.
    let key = Key::from_seed(&Master::from_words(&words).unwrap().identity());
    let mut unknown = thief.clone();
    unknown.1 = Seed([9; 32]);
    unknown.4.what.key = Key::from_seed(&unknown.1).public().clone();
    unknown.4 = Signed::new(&key, Use::Device, unknown.4.what);
    s.set(&slot("m2"), &forged(&unknown, real.1 + 2000, keeps)).unwrap();
    drop(s);

    let mut bob = Pc::at(&name, dir);
    bob.until("the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let mut new = come_back(&words, id, room, &mut bob);
    new.until("she has her name", |p| p.me.as_ref().unwrap().name == "Alice");
    new.until("she still blocks the same", |p| p.people.get(&blocked).is_some_and(|c| c.blocked));
    std::thread::sleep(std::time::Duration::from_secs(3));
    new.see();
    assert_eq!(new.me.as_ref().unwrap().name, "Alice");
    assert!(!new.people[&friend].blocked);
}

/// Whoever has a stolen device can let it go on with a new key, and date that as they like. Once the new one is removed, the
/// old key writes no copies either.
#[test]
fn the_old_key_of_a_removed_device_writes_no_lists_for_the_recovery_code() {
    common::log();
    let [mut alice, mut bob, mut carol] = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = alice.make_room("Lounge");
    for p in [&mut bob, &mut carol] {
        p.join(&alice.invite(room, true));
    }
    let laptop = link(&mut alice, "Laptop");
    let (id, blocked, friend) = (alice.id(), carol.id(), bob.id());
    let before = now();
    alice.send(Cmd::Block { who: blocked, yes: true });
    alice.until("she is blocked", |p| p.people.get(&blocked).is_some_and(|c| c.blocked));
    let words = words(&mut alice);
    let mut alice = alice.again();
    alice.until("he is there", |p| p.people.get(&friend).is_some_and(|b| b.online));
    std::thread::sleep(std::time::Duration::from_secs(5));
    alice.within(60, "he holds a copy that says so", |_| number_held(&bob.dir, &id) > before);
    let account = |p: Pc| -> Account { open(&p.off().1).get("account").unwrap().unwrap() };
    let (old, pc) = (account(laptop), account(alice));
    let (name, dir) = bob.off();

    // What the others hear of it: the laptop goes on with a new key next year, and then that one is removed today.
    let identity = Key::from_seed(&Master::from_words(&words).unwrap().identity());
    let mut card = old.4.what.clone();
    card.key = Key::from_seed(&Seed([9; 32])).public().clone();
    let s = open(&dir);
    let (n, _) = s.rooms().unwrap().into_iter().find(|(_, r)| *r == room).unwrap();
    let mut list = Members::default();
    list.add_all(s.changes(n).unwrap().0);
    let real: Copy = s.get(&format!("copy {} new", id.hex())).unwrap().expect("he holds one");
    let now = real.1 as i64 + 1000;
    let later = now + 365 * 86_400_000;
    let gone = |card: &DeviceCard, made| Signed::new(&identity, Use::Gone, DeviceGone::of(card, made));
    let mut act = |by: &Account, at, act| {
        let c = list.change(&Key::from_seed(&by.1), by.4.what.id(), Hash::ZERO, at, act);
        list.add_all(vec![c.clone()]);
        s.save_change(n, &c).unwrap();
    };
    act(&old, now, Act::Device(Box::new(Signed::new(&identity, Use::Device, card.clone()))));
    act(&old, later, Act::DeviceGone { card: gone(&old.4.what, -later), last: None });
    act(&pc, now, Act::DeviceGone { card: gone(&card, now), last: None });
    let off = |c: &DeviceCard| list.list().off.get(&c.id()).map(|o| o.moved);
    assert_eq!((off(&old.4.what), off(&card)), (Some(true), Some(false)));
    let at = Moment { ms: now + 60_000, tick: 0 };
    let keeps = vec![
        ("me".to_owned(), at, Some(pack(&("Another", warble_sync::members::Icon::Letter)))),
        (format!("block/{}", friend.hex()), at, Some(pack(&true))),
    ];
    s.set(&format!("copy {} m0", id.hex()), &real).unwrap();
    s.set(&format!("copy {} new", id.hex()), &forged(&old, now as u64 + 1000, keeps)).unwrap();
    drop(s);

    let mut bob = Pc::at(&name, dir);
    bob.until("the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    let mut new = come_back(&words, id, room, &mut bob);
    new.until("she still blocks the same", |p| p.people.get(&blocked).is_some_and(|c| c.blocked));
    std::thread::sleep(std::time::Duration::from_secs(3));
    new.see();
    assert_eq!(new.me.as_ref().unwrap().name, "Alice");
    assert!(!new.people[&friend].blocked);
}

/// A new recovery code is no way around a block.
#[test]
fn a_block_outlives_a_new_recovery_code() {
    common::log();
    let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    bob.join(&link);
    let old = bob.id();
    alice.until("he is there", |p| p.people.get(&old).is_some_and(|b| b.name == "Bob"));
    alice.send(Cmd::Block { who: old, yes: true });
    assert_eq!(alice.people[&old].stream, None);
    alice.send(Cmd::Volume { who: old, percent: 40 });
    alice.send(Cmd::StreamVolume { who: old, percent: 30 });
    alice.until("he is blocked", |p| {
        let b = &p.people[&old];
        b.blocked && b.volume == 40 && b.stream == Some(30)
    });
    let code = words(&mut bob);
    bob.send(Cmd::NewIdentity(common::secret(&code)));
    let bobs = |p: &Pc| p.people.iter().find(|(w, b)| **w != old && b.name == "Bob").map(|(w, b)| (*w, b.clone()));
    alice.until("he still is", |p| bobs(p).is_some_and(|(_, b)| b.blocked && b.volume == 40 && b.stream == Some(30)));
    let new = bobs(&alice).unwrap().0;
    alice.send(Cmd::Block { who: new, yes: false });
    alice.until("he may write again", |p| !p.people[&new].blocked);
    let mut alice = alice.again();
    alice
        .until("that stays so", |p| p.people.get(&new).is_some_and(|b| b.online && !b.blocked && b.stream == Some(30)));
}

/// The chat with someone goes on when they take a new identity, for both of them.
#[test]
fn a_chat_outlives_a_new_recovery_code() {
    common::log();
    for hers in [false, true] {
        let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
        let room = alice.make_room("Lounge");
        let link = alice.invite(room, false);
        bob.join(&link);
        let (a, old) = (alice.id(), bob.id());
        alice.until("he is there", |p| p.people.get(&old).is_some_and(|b| b.name == "Bob" && b.online));
        bob.until("she is there", |p| p.people.get(&a).is_some_and(|b| b.name == "Alice" && b.online));
        // Either of them began the chat.
        if hers {
            alice.say(old, "hello")
        } else {
            bob.say(a, "hello")
        }
        alice.reads(old, "hello");
        bob.reads(a, "hello");
        let code = words(&mut bob);
        bob.send(Cmd::NewIdentity(common::secret(&code)));
        while bob.id() == old {
            assert_eq!(bob.rooms[&room].out, None, "his room looks as if he had been taken out");
            std::thread::sleep(std::time::Duration::from_millis(10));
            bob.see();
        }
        bob.hear("the new words", |e| matches!(e, Event::Words(_)).then_some(()));
        // They are shown right away, which asks for them again.
        bob.send(Cmd::Words);
        bob.hear("the new words again", |e| matches!(e, Event::Words(_)).then_some(()));
        let new = alice.hear("he is someone new", |e| match e {
            Event::Renewed { old: o, new } if *o == old => Some(*new),
            _ => None,
        });
        bob.until("he is that", |p| p.id() == new);
        alice.until("the chat is with him now", |p| p.people.get(&new).is_some_and(|b| b.name == "Bob" && b.online));
        alice.say(new, "still you?");
        assert_eq!(bob.reads(a, "still you?").who, a);
        bob.reads(a, "hello");
        bob.say(a, "yes");
        assert_eq!(alice.reads(new, "yes").who, new);
        alice.reads(new, "hello");
        bob.see();
        assert!(!bob.chats.contains_key(&old) && !bob.chats.contains_key(&new), "nobody has a chat with themselves");
    }
}

/// Whatever the chat says about someone from before a new recovery code, or before several, is about who they are now.
#[test]
fn the_chat_knows_someone_after_two_new_codes() {
    common::log();
    let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
    let room = bob.make_room("Lounge");
    alice.join(&bob.invite(room, true));
    let first = bob.id();
    for _ in 0..2 {
        let (old, code) = (bob.id(), words(&mut bob));
        bob.send(Cmd::NewIdentity(common::secret(&code)));
        bob.until("he is someone new", |p| p.me.as_ref().is_some_and(|m| m.id != old));
        bob.until("he has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    }
    assert_ne!(bob.id(), first);
    let (a, b) = (alice.id(), bob.id());
    for p in [&mut alice, &mut bob] {
        p.until("every line is about who he is now", |p| {
            let Some(c) = p.chats.get(&room) else { return false };
            let made = Notice::Made { by: b };
            let came = Notice::Joined { who: a, by: b, like: None, open: true };
            let reset = Notice::Reset { who: b };
            c.msgs.iter().filter_map(|m| m.notice.clone()).eq([made, came, reset.clone(), reset])
        });
    }
    assert!(!bob.rest.iter().any(|e| matches!(e, Event::Refused(_))));
}

/// After a new recovery code this person is still in every room, whatever their other device does in that moment. That
/// one is signed out, because it may be the stolen one.
#[test]
fn a_new_recovery_code_keeps_the_rooms() {
    common::log();
    for away in [false, true, false, true] {
        let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
        let shared = alice.make_room("Lounge");
        bob.join(&alice.invite(shared, true));
        let more = ["Den", "Attic", "Shed"].map(|n| bob.make_room(n));
        let mut stolen = link(&mut bob, "Laptop");
        let rooms = [shared, more[0], more[1], more[2]];
        stolen.until("it has the rooms", |p| rooms.iter().all(|r| p.rooms.get(r).is_some_and(|r| r.ready)));
        // Without the DHT it only finds someone whom it was linked to before.
        let her = alice.id();
        stolen.until("it has met her", |p| p.people.get(&her).is_some_and(|a| a.online));
        let (old, code) = (bob.id(), words(&mut bob));
        let (mut stolen, off) = if away { (None, Some(stolen.off())) } else { (Some(stolen), None) };
        bob.send(Cmd::NewIdentity(common::secret(&code)));
        bob.until("he is someone new", |p| p.me.as_ref().is_some_and(|m| m.id != old));
        let new = bob.id();
        alice.until("she knows", |p| p.rooms[&shared].members.iter().any(|m| m.0 == new));
        let mut stolen = stolen.take().unwrap_or_else(|| off.map(|(name, dir)| Pc::at(&name, dir)).unwrap());
        stolen.until("it is signed out", |p| p.fresh);
        assert!(stolen.rest.iter().any(|e| matches!(e, Event::WasReset)));
        let mut bob = bob.again();
        bob.until("he has the rooms", |p| rooms.iter().all(|r| p.rooms.get(r).is_some_and(|r| r.ready)));
        assert_eq!((bob.id(), bob.me.as_ref().unwrap().devices.len()), (new, 1));
        for r in rooms {
            bob.say(r, "still here");
            bob.reads(r, "still here");
        }
        alice.reads(shared, "still here");
        alice.say(shared, "good");
        bob.reads(shared, "good");
    }
}

/// An old copy of the files is put back, for example with a disk image. The others know messages that this device doesn't
/// have any more, so it goes on with a new key, as the same person, and nothing else is lost.
#[test]
fn an_old_copy_of_the_files() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    bob.say(room, "before the copy");
    alice.reads(room, "before the copy");
    let (id, device) = (bob.id(), bob.me.as_ref().unwrap().device);
    let (name, dir) = bob.off();
    let old = common::folder("old copy");
    common::copy(&dir, &old);
    let mut bob = Pc::at(&name, dir);
    bob.until("his room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    bob.say(room, "after the copy");
    alice.reads(room, "after the copy");
    drop(bob);

    let mut bob = Pc::at(&name, old);
    bob.until("he has a new key", |p| p.me.as_ref().is_some_and(|m| m.device != device));
    assert_eq!((bob.id(), bob.fresh), (id, false));
    bob.until("only that one is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    bob.reads(room, "before the copy");
    bob.reads(room, "after the copy");
    bob.say(room, "with the new key");
    alice.reads(room, "with the new key");
    alice.say(room, "welcome back");
    bob.reads(room, "welcome back");
    assert!(!bob.rest.iter().any(|e| matches!(e, Event::TakenOff)));
}

/// The same, but something is written before anyone is there who knows more. It takes the place of what the others have.
#[test]
fn an_old_copy_that_goes_on_alone() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    bob.say(room, "on Monday");
    alice.reads(room, "on Monday");
    let device = bob.me.as_ref().unwrap().device;
    let (name, dir) = bob.off();
    let old = common::folder("old copy");
    common::copy(&dir, &old);
    let mut bob = Pc::at(&name, dir);
    bob.until("his room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    for text in ["on Tuesday", "again on Tuesday"] {
        bob.say(room, text);
        alice.reads(room, text);
    }
    drop(bob);
    let (her, home) = alice.off();

    let mut bob = Pc::at(&name, old);
    bob.until("his room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    bob.say(room, "on Wednesday, alone");
    bob.reads(room, "on Wednesday, alone");
    let mut alice = Pc::at(&her, home);
    bob.until("he has a new key", |p| p.me.as_ref().is_some_and(|m| m.device != device));
    bob.say(room, "with the new key");
    let all = ["on Monday", "on Tuesday", "again on Tuesday", "on Wednesday, alone", "with the new key"];
    for text in all {
        alice.reads(room, text);
        bob.reads(room, text);
    }
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    for text in all {
        laptop.reads(room, text);
    }
}

/// The same with another device of the same person, which goes on as if nothing had happened.
#[test]
fn an_old_copy_beside_another_device() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    bob.say(room, "before the copy");
    laptop.reads(room, "before the copy");
    alice.reads(room, "before the copy");
    let (device, other) = (bob.me.as_ref().unwrap().device, laptop.me.as_ref().unwrap().device);
    let (name, dir) = bob.off();
    let old = common::folder("old copy");
    common::copy(&dir, &old);
    let mut bob = Pc::at(&name, dir);
    bob.until("his room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    bob.say(room, "after the copy");
    alice.reads(room, "after the copy");
    laptop.reads(room, "after the copy");
    drop(bob);

    let mut bob = Pc::at(&name, old);
    bob.until("he has a new key", |p| p.me.as_ref().is_some_and(|m| m.device != device));
    let mut want = [bob.me.as_ref().unwrap().device, other];
    want.sort();
    for p in [&mut bob, &mut laptop] {
        p.until("the old key is off the list", |p| {
            let mut all: Vec<_> = p.me.as_ref().unwrap().devices.iter().map(|d| d.id).collect();
            all.sort();
            all == want
        });
    }
    bob.reads(room, "after the copy");
    bob.say(room, "with the new key");
    laptop.say(room, "from the laptop");
    for p in [&mut alice, &mut bob, &mut laptop] {
        p.reads(room, "with the new key");
        p.reads(room, "from the laptop");
    }
    for p in [&bob, &laptop] {
        assert!(!p.rest.iter().any(|e| matches!(e, Event::TakenOff)));
    }
}

/// Two copies run at the same time, as when a whole virtual machine was cloned. Both say something in the same place.
#[test]
fn two_copies_at_once() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    bob.say(room, "before the copy");
    alice.reads(room, "before the copy");
    let (id, old) = (bob.id(), bob.me.as_ref().unwrap().device);
    let (name, dir) = bob.off();
    let twin = common::folder("twin");
    common::copy(&dir, &twin);
    let mut twins = [Pc::at(&name, dir), Pc::at("Twin", twin)];
    for (p, text) in twins.iter_mut().zip(["one", "two"]) {
        p.until("the room is back", |p| p.rooms.contains_key(&room));
        p.say(room, text);
    }
    for p in &mut twins {
        p.until("it has a key of its own", |p| p.me.as_ref().is_some_and(|m| m.id == id && m.device != old));
    }
    assert_ne!(twins[0].me.as_ref().unwrap().device, twins[1].me.as_ref().unwrap().device);
    for (p, text) in twins.iter_mut().zip(["three", "four"]) {
        p.until("it is in the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
        p.say(room, text);
        alice.reads(room, text);
    }
    let [mut a, mut b] = twins;
    for p in [&mut a, &mut b] {
        p.until("they know each other", |p| p.me.as_ref().is_some_and(|m| m.devices.len() == 2));
    }
    a.reads(room, "four");
    b.reads(room, "three");
    alice.say(room, "to both of you");
    for p in [&mut a, &mut b] {
        p.reads(room, "to both of you");
        assert!(!p.rest.iter().any(|e| matches!(e, Event::TakenOff)));
    }

    // The list of devices tells which of them are on.
    let other = |p: &Pc, on: bool| p.me.as_ref().is_some_and(|m| m.devices.iter().any(|d| !d.here && d.online == on));
    a.until("the other one is on", |p| other(p, true));
    b.off();
    a.until("the other one is off", |p| other(p, false));
}

/// Someone changes the address of their device while a friend is away and nobody else is there who could tell them.
#[test]
fn a_new_address_while_a_friend_is_away() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    bob.join(&alice.invite(room, true));
    bob.until("he sees her", |p| p.people.get(&alice.id()).is_some_and(|a| a.online));
    let (name, dir) = bob.off();
    // Twice, because he only knows the first one.
    for _ in 0..2 {
        alice.send(Cmd::NewAddress);
        alice = alice.again();
    }
    alice.say(room, "I have a new address");
    let mut bob = Pc::at(&name, dir);
    bob.reads(room, "I have a new address");
    bob.say(room, "found you");
    alice.reads(room, "found you");
    // From now on he knows the new one.
    let mut bob = bob.again();
    bob.until("he sees her again", |p| p.people.get(&alice.id()).is_some_and(|a| a.online));
    std::thread::sleep(std::time::Duration::from_secs(2));
    let mut alice = alice.again();
    alice.until("she sees him", |p| p.people.get(&bob.id()).is_some_and(|b| b.online));
}

/// Two friends both change the address of their device while the other one is away, so neither knows where the other is.
/// Any new invite brings them together again, whether the one who opens it left the room in between or not.
#[test]
fn both_have_a_new_address() {
    common::log();
    for leaves in [false, true] {
        let (mut tess, mut tom) = (Pc::person("Tess"), Pc::person("Tom"));
        let (hers, his) = (tess.id(), tom.id());
        let room = tess.make_room("Lounge");
        tom.join(&tess.invite(room, true));
        tom.until("he sees her", |p| p.people.get(&hers).is_some_and(|a| a.online));
        let (tom_is, his_dir) = tom.off();
        tess.send(Cmd::NewAddress);
        let (tess_is, her_dir) = tess.again().off();
        let mut tom = Pc::at(&tom_is, his_dir);
        tom.until("he has the room", |p| p.rooms.contains_key(&room));
        tom.send(Cmd::NewAddress);
        let mut tom = tom.again();
        tom.until("he has the room", |p| p.rooms.contains_key(&room));
        if leaves {
            tom.send(Cmd::LeaveRoom { room, delete: false });
            tom.until("he is out", |p| p.rooms[&room].out.is_some());
        }
        let mut tess = Pc::at(&tess_is, her_dir);
        tess.until("she has the room", |p| p.rooms.contains_key(&room));
        let link = tess.invite(room, true);
        tom.send(Cmd::Join { link, name: None });
        tom.hear("he is in", |e| matches!(e, Event::Joining(_, warble_core::api::Joining::In(_))).then_some(()));
        tom.until("he sees her", |p| {
            p.rooms.get(&room).is_some_and(|r| r.out.is_none()) && p.people.get(&hers).is_some_and(|a| a.online)
        });
        tess.until("she sees him", |p| p.people.get(&his).is_some_and(|a| a.online));
        tess.say(room, "there you are");
        tom.reads(room, "there you are");
        tom.say(room, "found you");
        tess.reads(room, "found you");
    }
}

/// The same without an invite: every few minutes the two meet where only they can, until one has found the other.
#[test]
fn both_have_a_new_address_and_no_invite() {
    common::log();
    warble_net::pretend::meet_soon();
    let (mut tess, mut tom) = (Pc::person("Tess"), Pc::person("Tom"));
    let (hers, his) = (tess.id(), tom.id());
    let room = tess.make_room("Lounge");
    tom.join(&tess.invite(room, true));
    tom.until("he sees her", |p| p.people.get(&hers).is_some_and(|a| a.online));
    let (tom_is, his_dir) = tom.off();
    // He only knows the first of hers.
    for _ in 0..2 {
        tess.send(Cmd::NewAddress);
        tess = tess.again();
    }
    let (tess_is, her_dir) = tess.off();
    let mut tom = Pc::at(&tom_is, his_dir);
    tom.until("he has the room", |p| p.rooms.contains_key(&room));
    tom.send(Cmd::NewAddress);
    let mut tom = tom.again();
    let mut tess = Pc::at(&tess_is, her_dir);
    tom.until("he sees her again", |p| p.people.get(&hers).is_some_and(|a| a.online));
    tess.until("she sees him again", |p| p.people.get(&his).is_some_and(|a| a.online));
    tess.say(room, "there you are");
    tom.reads(room, "there you are");
    // From now on they know the new ones, and call each other as usual.
    let (mut tess, mut tom) = (tess.again(), tom.again());
    tom.until("he sees her once more", |p| p.people.get(&hers).is_some_and(|a| a.online));
    tess.until("she sees him once more", |p| p.people.get(&his).is_some_and(|a| a.online));
    tom.say(room, "found you");
    tess.reads(room, "found you");
}

/// He opens an invite to a room that he is in while nobody else is there, and leaves before anyone answers. What looks for
/// the others then must not ask to let him in again.
#[test]
fn whoever_leaves_stays_out_while_it_looks() {
    common::log();
    let (mut tess, mut tom) = (Pc::person("Tess"), Pc::person("Tom"));
    let hers = tess.id();
    let room = tess.make_room("Lounge");
    tom.join(&tess.invite(room, true));
    tom.until("he sees her", |p| p.people.get(&hers).is_some_and(|a| a.online));
    // By now one of the doors in her invites is his.
    let link = tess.invite(room, true);
    let (tess_is, her_dir) = tess.off();
    tom.until("she is gone", |p| p.people.get(&hers).is_some_and(|a| !a.online));
    tom.send(Cmd::LookIn(link));
    std::thread::sleep(std::time::Duration::from_secs(1));
    tom.send(Cmd::LeaveRoom { room, delete: false });
    tom.until("he is out", |p| p.rooms[&room].out.is_some());
    let mut tess = Pc::at(&tess_is, her_dir);
    tess.until("she has the room", |p| p.rooms.contains_key(&room));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < end {
        tom.see();
        assert!(tom.rooms[&room].out.is_some(), "he is back in");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// He was removed while he was away, and both have a new address. At the door he hears of it, and waits to be let in.
#[test]
fn whoever_was_removed_hears_it_at_the_door() {
    common::log();
    let (mut tess, mut tom) = (Pc::person("Tess"), Pc::person("Tom"));
    let (hers, his) = (tess.id(), tom.id());
    let room = tess.make_room("Lounge");
    tom.join(&tess.invite(room, true));
    tom.until("he sees her", |p| p.people.get(&hers).is_some_and(|a| a.online));
    let (tom_is, his_dir) = tom.off();
    tess.send(Cmd::Remove { room, who: vec![his], since: None });
    tess.until("he is out", |p| p.rooms[&room].members.len() == 1);
    tess.send(Cmd::NewAddress);
    let (tess_is, her_dir) = tess.again().off();
    let mut tom = Pc::at(&tom_is, his_dir);
    tom.until("he has the room", |p| p.rooms.contains_key(&room));
    tom.send(Cmd::NewAddress);
    let mut tom = tom.again();
    tom.until("he has the room", |p| p.rooms.get(&room).is_some_and(|r| r.out.is_none()));
    let mut tess = Pc::at(&tess_is, her_dir);
    tess.until("she has the room", |p| p.rooms.contains_key(&room));
    tom.send(Cmd::LookIn(tess.invite(room, true)));
    tom.hear("he waits", |e| matches!(e, Event::Joining(_, warble_core::api::Joining::Waiting { .. })).then_some(()));
    tom.until("he knows that he was removed", |p| p.rooms[&room].out == Some(hers));
    tess.until("she hears that he wants to come back", |p| p.rooms[&room].waiting.iter().any(|w| w.0 == his));
    tess.send(Cmd::LetIn { room, who: his, yes: true });
    tom.hear("he is in", |e| matches!(e, Event::Joining(_, warble_core::api::Joining::In(_))).then_some(()));
    tess.say(room, "welcome back");
    tom.reads(room, "welcome back");
}

/// What he wrote while he was alone hasn't reached anyone when he leaves, or hears that he was removed. Once he is back, he
/// still has it, and it doesn't look as if anyone had got it.
#[test]
fn what_nobody_got_is_still_there_after_coming_back() {
    common::log();
    for (leaves, moved) in [(true, false), (true, true), (false, false)] {
        let (mut tess, mut tom) = (Pc::person("Tess"), Pc::person("Tom"));
        let (hers, his) = (tess.id(), tom.id());
        let room = tess.make_room("Lounge");
        tom.join(&tess.invite(room, true));
        tom.until("he sees her", |p| p.people.get(&hers).is_some_and(|a| a.online));
        tom.say(room, "she gets this");
        tess.reads(room, "she gets this");
        let (tom_is, his_dir) = tom.off();
        let link = tess.invite(room, true);
        if !leaves {
            tess.send(Cmd::Remove { room, who: vec![his], since: None });
            tess.until("he is out", |p| p.rooms[&room].members.len() == 1);
        }
        if moved {
            tess.send(Cmd::NewAddress);
            tess = tess.again();
        }
        let (tess_is, her_dir) = tess.off();
        let mut tom = Pc::at(&tom_is, his_dir);
        tom.until("he has the room", |p| p.rooms.contains_key(&room));
        if moved {
            tom.send(Cmd::NewAddress);
            tom = tom.again();
            tom.until("he has the room", |p| p.rooms.contains_key(&room));
        }
        tom.say(room, "one");
        tom.say(room, "two");
        for t in ["one", "two"] {
            tom.reads(room, t);
        }
        if leaves {
            tom.send(Cmd::LeaveRoom { room, delete: false });
            tom.until("he is out", |p| p.rooms[&room].out.is_some());
        }
        let mut tess = Pc::at(&tess_is, her_dir);
        tess.until("she has the room", |p| p.rooms.contains_key(&room));
        if leaves {
            tom.join(&if moved { tess.invite(room, true) } else { link });
        } else {
            tom.until("he is out", |p| p.rooms[&room].out.is_some());
            tom.send(Cmd::Join { link: tess.invite(room, true), name: None });
            tess.until("he waits", |p| p.rooms[&room].waiting.iter().any(|w| w.0 == his));
            tess.send(Cmd::LetIn { room, who: his, yes: true });
        }
        tom.until("he is back", |p| p.rooms.get(&room).is_some_and(|r| r.out.is_none()));
        tess.say(room, "welcome back");
        tom.reads(room, "welcome back");
        std::thread::sleep(std::time::Duration::from_secs(2));
        tom.see();
        tess.see();
        for restarted in [false, true] {
            if restarted {
                tom = tom.again();
                tom.reads(room, "welcome back");
            }
            let at = |p: &Pc, t: &str| p.msg(room, t).map(|m| m.wait);
            assert_eq!(at(&tom, "she gets this"), Some(None));
            for t in ["one", "two"] {
                // She gets what he said before he left, and nothing that he said after she had removed him.
                // Both share the line that says so.
                let lost = !leaves && t == "two";
                assert_eq!(at(&tom, t), Some(lost.then_some(Wait::Never)), "{t}, {leaves} {moved}");
                assert_eq!(at(&tess, t), leaves.then_some(None), "{t}, {leaves} {moved}");
            }
        }
    }
}

/// Someone who is blocked and shares no room sees this person offline, all the time.
#[test]
fn blocked_people_see_nobody() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let (a, b) = (alice.id(), bob.id());
    alice.send(Cmd::MyLink);
    let link = alice.hear("her link", |e| match e {
        Event::DmLink(l) => l.clone(),
        _ => None,
    });
    bob.send(Cmd::Knock { link, text: "hi".into() });
    alice.until("the request comes", |p| !p.requests.is_empty());
    alice.send(Cmd::Request { who: b, yes: true });
    alice.reads(b, "hi");
    bob.until("he sees her", |p| p.people.get(&a).is_some_and(|a| a.online));
    alice.send(Cmd::Block { who: b, yes: true });
    bob.until("she is gone", |p| p.people.get(&a).is_some_and(|a| !a.online));
    stays_offline(&mut bob, a);
    bob.say(a, "are you there?");
    alice.send(Cmd::Block { who: b, yes: false });
    alice.reads(b, "are you there?");

    // They have a room, too. Once he is removed from it, he sees her no more often than before.
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    bob.join(&link);
    alice.until("he is in", |p| p.rooms[&room].members.len() == 2);
    alice.send(Cmd::Block { who: b, yes: true });
    alice.send(Cmd::Remove { room, who: vec![b], since: None });
    bob.until("she is gone again", |p| !p.people[&a].online);
    let _alice = alice.again();
    stays_offline(&mut bob, a);
}

fn stays_offline(p: &mut Pc, who: warble_crypto::Hash) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < end {
        p.see();
        assert!(!p.people[&who].online, "they see them");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Someone takes a new recovery code while the only friend who shares a room with them is away. The friend knows them only
/// under the keys that they had before the first of these changes.
#[test]
fn a_new_recovery_code_while_a_friend_is_away() {
    common::log();
    for changes in ["code", "code code", "address code", "code address"] {
        let mut alice = Pc::person("Alice");
        let mut bob = Pc::person("Bob");
        let (first, his) = (alice.id(), bob.id());
        let room = alice.make_room("Lounge");
        bob.join(&alice.invite(room, true));
        bob.until("he sees her", |p| p.people.get(&first).is_some_and(|a| a.online));
        bob.send(Cmd::Direct(first));
        bob.say(first, "psst");
        alice.until("it comes in", |p| p.msg(his, "psst").is_some() || !p.requests.is_empty());
        alice.send(Cmd::Request { who: his, yes: true });
        alice.reads(his, "psst");
        alice.say(his, "what?");
        bob.reads(first, "what?");
        let (name, dir) = bob.off();
        for c in changes.split(' ') {
            if c == "address" {
                alice.send(Cmd::NewAddress);
                alice = alice.again();
                alice.until("she is back", |p| p.me.is_some());
                continue;
            }
            let (old, code) = (alice.id(), words(&mut alice));
            alice.send(Cmd::NewIdentity(common::secret(&code)));
            alice.until("she is someone new", |p| p.me.as_ref().is_some_and(|m| m.id != old));
        }
        let new = alice.id();
        alice.say(room, "I have a new code");
        alice.say(his, "and here");
        let mut bob = Pc::at(&name, dir);
        bob.reads(room, "I have a new code");
        assert!(bob.rooms[&room].members.iter().any(|m| m.0 == new), "{changes}");
        bob.reads(new, "and here");
        bob.say(room, "found you");
        bob.say(new, "good");
        alice.reads(room, "found you");
        alice.reads(his, "good");
        // From now on he knows the new keys.
        let mut bob = bob.again();
        bob.until("he sees her again", |p| p.people.get(&new).is_some_and(|a| a.online));
    }
}

/// Two people take new recovery codes while the third is away, who is the only one left with the keys of the room.
#[test]
fn two_new_recovery_codes_while_a_friend_is_away() {
    common::log();
    let [mut alice, mut bob, mut carol] = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = alice.make_room("Lounge");
    bob.join(&alice.invite(room, true));
    carol.join(&alice.invite(room, true));
    for p in [&mut alice, &mut bob, &mut carol] {
        p.until("everyone is here", |p| p.people.values().filter(|p| p.online).count() == 3);
    }
    let (name, dir) = bob.off();
    for p in [&mut alice, &mut carol] {
        let (old, code) = (p.id(), words(p));
        p.send(Cmd::NewIdentity(common::secret(&code)));
        p.until("they are someone new", |p| p.me.as_ref().is_some_and(|m| m.id != old));
    }
    alice.say(room, "from Alice");
    carol.say(room, "from Carol");
    let mut bob = Pc::at(&name, dir);
    bob.reads(room, "from Alice");
    bob.reads(room, "from Carol");
    bob.say(room, "found you both");
    alice.reads(room, "found you both");
    carol.reads(room, "found you both");
    alice.reads(room, "from Carol");
}

/// Someone resets their identity while a friend is away, and the friend leaves the room and joins again before either has
/// let the other in. Then nobody has the keys any more.
#[test]
fn a_friend_joins_again_after_a_new_recovery_code() {
    common::log();
    for (delete, history) in [(false, true), (true, true), (false, false)] {
        let (mut alice, mut bob) = (Pc::person("Alice"), Pc::person("Bob"));
        let first = alice.id();
        let room = alice.make_room("Attic");
        bob.join(&alice.invite(room, true));
        alice.say(room, "hello");
        bob.reads(room, "hello");
        bob.say(room, "hi");
        alice.reads(room, "hi");
        let (name, dir) = bob.off();
        let code = words(&mut alice);
        alice.send(Cmd::NewIdentity(common::secret(&code)));
        alice.until("she is someone new", |p| p.me.as_ref().is_some_and(|m| m.id != first));
        alice.say(room, "I have a new code");
        let mut bob = Pc::at(&name, dir);
        bob.until("he is back", |p| p.rooms.contains_key(&room));
        bob.say(room, "anyone?");
        bob.send(Cmd::LeaveRoom { room, delete });
        bob.until("he left", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
        let l = alice.invite(room, history);
        bob.send(Cmd::Join { link: l, name: None });
        bob.until("he is in", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.out.is_none()));
        alice.say(room, "welcome back");
        bob.say(room, "thanks");
        bob.reads(room, "welcome back");
        alice.reads(room, "thanks");
    }
}

/// How many notes for a person's other devices say how far they have read.
fn marks(p: &Pc) -> usize {
    let s = Store::open(&p.dir.join("warble.db"), &[7; 32]).unwrap();
    let all = s.rooms().unwrap().into_iter().flat_map(|(n, _)| {
        let notes = s.of_kind(n, OpKind::Keep).unwrap();
        notes.into_iter().chain(s.of_kind(n, OpKind::Other).unwrap()).collect::<Vec<_>>()
    });
    all.filter(|o| matches!(&o.what, Some(What::Keep { name, .. }) if name.starts_with("read/"))).count()
}

/// A while of reading leaves one note and not one for each message, and a device that comes later still hears of it.
#[test]
fn reading_leaves_few_notes() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let invite = alice.invite(room, true);
    bob.join(&invite);
    bob.send(Cmd::Look(Some(room)));
    for i in 0..8 {
        alice.say(room, &format!("number {i}"));
        bob.reads(room, &format!("number {i}"));
    }
    bob.until("it is read", |p| p.chats[&room].unread == 0);
    assert_eq!(marks(&bob), 0, "nobody has to know yet");
    // It is told once he looks away.
    bob.send(Cmd::Look(None));
    bob.within(10, "it is noted", |p| marks(p) == 1);
    let mut laptop = link(&mut bob, "Laptop");
    laptop.until("everything is there, and read", |p| {
        p.msg(room, "number 7").is_some() && p.chats.get(&room).is_some_and(|c| c.unread == 0)
    });
    // While both are there, the other one hears of it within a moment.
    bob.send(Cmd::Look(Some(room)));
    alice.say(room, "one more");
    bob.reads(room, "one more");
    laptop.reads(room, "one more");
    laptop.within(10, "it is read there, too", |p| p.chats[&room].unread == 0);
    // What was read right before the end isn't lost either.
    alice.say(room, "the last one");
    bob.reads(room, "the last one");
    laptop.reads(room, "the last one");
    drop(bob.off());
    laptop.within(10, "the last one is read, too", |p| p.chats[&room].unread == 0);
}

/// Whoever opens Warble again with a chat in view sees where the new messages begin, although they come in only then.
#[test]
fn what_came_while_away_is_new() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let invite = alice.invite(room, true);
    bob.join(&invite);
    bob.send(Cmd::Look(Some(room)));
    alice.say(room, "before");
    bob.reads(room, "before");
    let (name, dir) = bob.off();
    for i in 0..5 {
        alice.say(room, &format!("number {i}"));
    }
    alice.reads(room, "number 4");
    let mut bob = Pc::at(&name, dir);
    bob.send(Cmd::Look(Some(room)));
    bob.until("all are new", |p| p.chats.get(&room).is_some_and(|c| c.new.is_some_and(|(_, n)| n == 5)));
    let first = bob.reads(room, "number 0").id;
    assert_eq!(bob.chats[&room].new, Some((first, 5)));
    assert_eq!(bob.chats[&room].late, None);
    // What is said from now on isn't counted, because he is there to see it.
    alice.say(room, "welcome back");
    bob.reads(room, "welcome back");
    assert_eq!(bob.chats[&room].new, Some((first, 5)));
}

/// A device that was linked from another one has the secret of its address. Once it is taken off, the other one goes on
/// under a new address, and friends find it there.
#[test]
fn a_lost_laptop_knows_no_address() {
    common::log();
    let [mut alice, mut bob] = ["Alice", "Bob"].map(Pc::person);
    let room = alice.make_room("Lounge");
    bob.join(&alice.invite(room, true));
    let laptop = link(&mut alice, "Laptop");
    let lost = laptop.me.as_ref().unwrap().device;
    drop(laptop.off());
    alice.send(Cmd::RemoveDevice(lost));
    alice.until("it is off", |p| p.me.as_ref().unwrap().devices.len() == 1);
    std::thread::sleep(std::time::Duration::from_secs(6));
    alice.say(room, "it was stolen");
    bob.reads(room, "it was stolen");
    let (name, dir) = alice.off();
    let traced: Option<Vec<(Hash, i64)>> =
        Store::open(&dir.join("warble.db"), &[7; 32]).unwrap().get("gave trace").unwrap();
    assert_eq!(traced, Some(vec![]));
    let alice = Pc::at(&name, dir);
    alice.say(room, "I moved");
    bob.reads(room, "I moved");
}

/// Someone leaves a room and deletes it while the others are away. They hear of it once both are there, also if the app was
/// closed in between, and then nobody holds on to the other.
#[test]
fn leaving_while_everyone_is_away() {
    common::log();
    for keep in [false, true] {
        let [mut alice, mut bob, mut carol] = ["Alice", "Bob", "Carol"].map(Pc::person);
        let room = alice.make_room("Lounge");
        let link = alice.invite(room, false);
        bob.join(&link);
        carol.join(&link);
        bob.until("all are there", |p| p.rooms[&room].members.len() == 3);
        alice.until("all are there", |p| p.rooms[&room].members.len() == 3);
        let (b, c) = (bob.off(), carol.off());
        alice.until("they are gone", |p| p.people.values().filter(|x| x.online).count() <= 1);
        alice.send(Cmd::LeaveRoom { room, delete: !keep });
        if keep {
            alice.until("she is out", |p| p.rooms[&room].out.is_some());
            alice.send(Cmd::DeleteRoom(room));
        }
        alice.until("the room is gone", |p| !p.rooms.contains_key(&room));
        std::thread::sleep(std::time::Duration::from_secs(1));
        let alice = alice.again();
        let mut bob = Pc::at(&b.0, b.1);
        bob.until("she is out", |p| p.rooms.get(&room).is_some_and(|r| r.members.len() == 2));
        std::thread::sleep(std::time::Duration::from_secs(1));
        drop(alice.again().off());
        let mut carol = Pc::at(&c.0, c.1);
        carol.until("she hears it from him", |p| p.rooms.get(&room).is_some_and(|r| r.members.len() == 2));
        bob.say(room, "just us");
        carol.reads(room, "just us");
    }
}

/// Someone moves to a new computer while all of their friends are away, and never turns the old one on again. It makes no
/// difference whether they take it off their list.
#[test]
fn a_new_computer_while_everyone_is_away() {
    common::log();
    for taken_off in [false, true] {
        let [mut alice, mut bob] = ["Alice", "Bob"].map(Pc::person);
        let room = alice.make_room("Lounge");
        bob.join(&alice.invite(room, true));
        bob.say(room, "see you later");
        alice.reads(room, "see you later");
        let away = bob.off();
        let mut new = link(&mut alice, "New");
        new.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
        new.reads(room, "see you later");
        let old = alice.me.as_ref().unwrap().device;
        drop(alice.off());
        if taken_off {
            new.send(Cmd::RemoveDevice(old));
            new.until("the old one is off", |p| p.me.as_ref().unwrap().devices.len() == 1);
        }
        new.say(room, "I have a new computer");
        let mut bob = Pc::at(&away.0, away.1);
        bob.within(90, "he hears from the new one", |p| p.msg(room, "I have a new computer").is_some());
        bob.say(room, "nice");
        new.reads(room, "nice");
    }
}

/// The chat that shows first has the line above its new messages from the beginning, and nothing counts as read before
/// someone looks at it.
#[test]
fn the_first_picture_knows_what_is_new() {
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let invite = alice.invite(room, true);
    bob.join(&invite);
    bob.send(Cmd::Look(Some(room)));
    alice.say(room, "before");
    bob.reads(room, "before");
    bob.send(Cmd::Look(None));
    for i in 0..3 {
        alice.say(room, &format!("number {i}"));
    }
    let first = bob.reads(room, "number 0").id;
    bob.reads(room, "number 2");
    bob.until("nobody has looked", |p| p.chats[&room].unread == 3);
    let (_, dir) = bob.off();
    for _ in 0..2 {
        let (core, mut events) = Core::start(Config { first: Some(room), ..config(dir.clone(), "Bob") }).unwrap();
        let chat = loop {
            if let Event::Chat(c) = events.blocking_recv().expect("it goes on") {
                break c;
            }
        };
        assert_eq!((chat.id, chat.new, chat.late, chat.unread), (room, Some((first, 3)), None, 3));
        core.close();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Everything that the sidebar shows is there before the first picture, also of the chats that come after it.
#[test]
fn the_first_picture_has_the_whole_sidebar() {
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let (lounge, games) = (alice.make_room("Lounge"), alice.make_room("Games"));
    for r in [lounge, games] {
        let invite = alice.invite(r, true);
        bob.join(&invite);
    }
    let (a, b) = (alice.id(), bob.id());
    bob.send(Cmd::Look(Some(lounge)));
    alice.until("he is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    alice.send(Cmd::Direct(b));
    alice.say(b, "psst");
    bob.until("it comes in", |p| p.msg(a, "psst").is_some() || !p.requests.is_empty());
    if !bob.requests.is_empty() {
        bob.send(Cmd::Request { who: a, yes: true });
    }
    bob.reads(a, "psst");
    alice.say(games, "one");
    alice.say(games, "@Bob two");
    bob.reads(games, "@Bob two");
    bob.until("nobody has looked", |p| p.chats[&games].unread == 2);
    let (_, dir) = bob.off();
    let (core, mut events) = Core::start(Config { first: Some(lounge), ..config(dir.clone(), "Bob") }).unwrap();
    let (mut heads, mut loaded, mut chats) = (vec![], false, BTreeMap::new());
    while chats.len() < 3 {
        match events.blocking_recv().expect("it goes on") {
            Event::Heads(all) => {
                assert!(!loaded);
                heads = all;
            }
            Event::Loaded => loaded = true,
            Event::Chat(c) => drop(chats.insert(c.id, c)),
            _ => {}
        }
    }
    core.close();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(heads.iter().map(|h| h.id).collect::<BTreeSet<_>>(), [games, a].into());
    for h in heads {
        let c = &chats[&h.id];
        assert_eq!((h.unread, h.at), (c.unread, c.at));
        assert_eq!(h.last, (h.id == a).then(|| c.msgs.last().unwrap().at));
    }
    assert_eq!((chats[&games].unread, chats[&a].unread), (2, 1));
}
