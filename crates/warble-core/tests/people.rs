// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use warble_core::api::{Linking, Opens, Safe};
use warble_core::{Cmd, Event};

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
        Event::DmLink(l) => Some(l.clone()),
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

/// Signs a new device in with the code that another one shows.
fn link(old: &mut Pc, name: &str) -> Pc {
    let mut new = Pc::new(name);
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
    old.send(Cmd::LinkDigits(digits));
    old.hear("it is linked", |e| matches!(e, Event::Linking(Linking::Done(_))).then_some(()));
    let id = old.id();
    new.until("it is the same person", |p| p.me.as_ref().is_some_and(|m| m.id == id && m.devices.len() == 2));
    new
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
    let mut laptop = link(&mut alice, "Laptop");
    laptop.until("it has the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.reads(room, "before the laptop");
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
    let gone = laptop.me.as_ref().unwrap().device;
    alice.send(Cmd::RemoveDevice(gone));
    alice.until("one device is left", |p| p.me.as_ref().unwrap().devices.len() == 1);
    laptop.until("it is signed out", |p| p.fresh);
    alice.say(room, "without the laptop");
    bob.reads(room, "without the laptop");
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
    back.send(Cmd::Join { link: l });
    back.until("the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    back.reads(room, "an old message");
    back.say(room, "new PC, same me");
    let m = bob.reads(room, "new PC, same me");
    assert_eq!(m.who, id);
}
