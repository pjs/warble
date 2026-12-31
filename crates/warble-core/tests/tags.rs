// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::path::Path;
use std::time::Duration;

use common::Pc;
use warble_core::{Cmd, Event};
use warble_crypto::Hash;
use warble_net::pretend::only_dht;
use warble_sync::store::Store;

fn open(dir: &Path) -> Store {
    Store::open(&dir.join("warble.db"), &[7; 32]).unwrap()
}

/// How many tags of others a folder holds, and from how many it knows that they have the one from here.
fn tags(dir: &Path) -> (usize, usize) {
    let names = open(dir).names().unwrap();
    let count = |with: &str| names.iter().filter(|n| n.starts_with(with)).count();
    (count("tag "), count("has tag "))
}

/// Both close Warble and come back at new places, where nothing but the DHT leads them to each other.
fn move_both(a: Pc, b: Pc, room: Hash, text: &str) -> (Pc, Pc) {
    let (a, b) = (a.off(), b.off());
    meet(a, b, room, text)
}

fn meet(a: (String, std::path::PathBuf), b: (String, std::path::PathBuf), room: Hash, text: &str) -> (Pc, Pc) {
    let (mut a, mut b) = (Pc::moved(&a.0, a.1), Pc::moved(&b.0, b.1));
    a.until("the room is there", |p| p.rooms.contains_key(&room));
    b.until("the room is there", |p| p.rooms.contains_key(&room));
    a.say(room, text);
    b.reads(room, text);
    // What they give each other on a link takes a moment.
    std::thread::sleep(Duration::from_secs(1));
    (a, b)
}

/// Two people find each other in the DHT whatever has become of what their devices gave each other. This is alone in its
/// file because nobody in the same program has another way after this.
#[test]
fn found_with_and_without_tags() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    let [mut alice, mut bob] = ["Alice", "Bob"].map(Pc::person_outside);
    let room = alice.make_room("Lounge");
    let l = alice.invite(room, true);
    bob.join(&l);
    alice.say(room, "hello");
    bob.reads(room, "hello");
    std::thread::sleep(Duration::from_secs(1));
    let device = bob.me.as_ref().unwrap().device;
    let (a, b) = (alice.off(), bob.off());
    assert_eq!((tags(&a.1), tags(&b.1)), ((1, 1), (1, 1)));

    // Bob loses the tag he has from Alice, who thinks that he has it. The next link brings it back.
    let s = open(&b.1);
    for n in s.names().unwrap().iter().filter(|n| n.starts_with("tag ")) {
        s.unset(n).unwrap();
    }
    drop(s);
    assert_eq!(tags(&b.1), (0, 1));
    let old = common::folder("old copy");
    common::copy(&b.1, &old);
    let (mut alice, bob) = meet(a, b, room, "without a tag");
    bob.say(room, "after the copy");
    alice.reads(room, "after the copy");
    let (a, b) = (alice.off(), bob.off());
    assert_eq!(tags(&b.1), (1, 1));

    // An old copy of Bob's files is put back, so his device goes on with a new key. What was given to the old one no longer
    // counts, for either of them.
    let (alice, mut bob) = (Pc::moved(&a.0, a.1), Pc::moved(&b.0, old));
    bob.within(60, "he has a new key", |p| p.me.as_ref().is_some_and(|m| m.device != device));
    alice.say(room, "with a new key");
    bob.reads(room, "with a new key");
    std::thread::sleep(Duration::from_secs(1));
    let (mut alice, mut bob) = move_both(alice, bob, room, "both moved");

    // Bob is removed and comes back with the same device.
    alice.send(Cmd::Remove { room, who: vec![bob.id()], since: None });
    alice.until("he is out", |p| p.rooms[&room].members.len() == 1);
    std::thread::sleep(Duration::from_secs(1));
    let l = alice.invite(room, true);
    bob.send(Cmd::Join { link: l, name: None });
    alice.until("he asks", |p| !p.rooms[&room].waiting.is_empty());
    alice.send(Cmd::LetIn { room, who: bob.id(), yes: true });
    bob.until("he is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 2));
    let (mut alice, bob) = move_both(alice, bob, room, "back again");

    // Alice takes a new recovery code while Bob is away. What he left for her is still for the device that she had before.
    let (b, first) = (bob.off(), alice.id());
    alice.send(Cmd::Words);
    let code = alice.hear("24 words", |e| if let Event::Words(w) = e { Some(w.join(" ")) } else { None });
    alice.send(Cmd::NewIdentity(common::secret(&code)));
    alice.until("she is someone new", |p| p.me.as_ref().is_some_and(|m| m.id != first && m.name == "Alice"));
    let (alice, bob) = meet(alice.off(), b, room, "I have a new code");
    move_both(alice, bob, room, "and now without the old one");
}
