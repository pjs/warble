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
    let mut laptop = laptop.again();
    laptop.until("it still does", knows);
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
