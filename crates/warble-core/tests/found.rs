// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use warble_core::{Cmd, Event};
use warble_net::pretend::{only_dht, set_shut};

/// People who find each other over the DHT and nothing else. This is alone in its file because nobody in the same program
/// has another way after this.
#[test]
fn found_in_the_dht() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    let [mut alice, mut bob, mut carol] = ["Alice", "Bob", "Carol"].map(Pc::person_outside);
    let lounge = alice.make_room("Lounge");
    let l = alice.invite(lounge, true);
    bob.join(&l);
    let porch = alice.make_room("Porch");
    let l = alice.invite(porch, true);
    // As if Alice's router let nobody in. There is no relay either, so her PC has to call Carol.
    set_shut(true);
    carol.join(&l);
    set_shut(false);

    // Both are at a new place, and nobody could tell them.
    let (a, b) = (alice.off(), bob.off());
    let (mut alice, mut bob) = (Pc::moved(&a.0, a.1), Pc::moved(&b.0, b.1));
    alice.until("she has the room", |p| p.rooms.contains_key(&lounge));
    alice.say(lounge, "I moved");
    bob.reads(lounge, "I moved");
    let id = alice.id();
    carol.until("she sees her", |p| p.people.get(&id).is_some_and(|p| p.online));

    // Alice changes the address of her PC while Bob is away, and he moves, too.
    let b = bob.off();
    alice.send(Cmd::NewAddress);
    let a = alice.off();
    let mut alice = Pc::moved(&a.0, a.1);
    alice.until("she has the room", |p| p.rooms.contains_key(&lounge));
    alice.say(lounge, "I have a new address");
    let mut bob = Pc::moved(&b.0, b.1);
    bob.within(60, "he hears of it", |p| p.msg(lounge, "I have a new address").is_some());

    // Alice loses her PC. Bob has a copy of what she needs, also of what came right before she closed Warble the last
    // time, but he doesn't know Carol.
    alice.send(Cmd::Words);
    let words = alice.hear("24 words", |e| match e {
        Event::Words(w) => Some(w.join(" ")),
        _ => None,
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    drop(alice.off());
    let c = carol.off();
    let mut carol = Pc::moved(&c.0, c.1);
    let mut new = Pc::moved("New PC", common::folder("New PC"));
    new.until("nobody is here", |p| p.fresh);
    new.send(Cmd::Recover(common::secret(&words)));
    new.until("it is her again", |p| p.me.as_ref().is_some_and(|m| m.id == id));
    let l = bob.invite(lounge, true);
    new.send(Cmd::Join { link: l, name: None });
    new.until("the first room is back", |p| p.rooms.get(&lounge).is_some_and(|r| r.ready));
    new.within(90, "she finds Carol, too", |p| p.rooms.get(&porch).is_some_and(|r| r.ready));
    new.say(porch, "same me");
    assert_eq!(carol.reads(porch, "same me").who, id);
}
