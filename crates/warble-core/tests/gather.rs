// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use common::Pc;
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_public, set_slow};

/// Two members of a room who were never there at the same time find each other while everyone else is away, although one of
/// them has never heard of the other. This is alone in its file because everyone in the same program uses this relay as the
/// public one.
#[test]
fn members_who_never_met_find_each_other() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    set_slow(10_000_000);
    let relay = rt.block_on(MemberRelay::start(0)).unwrap();
    set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let [mut owner, mut bob, mut carol] = ["Olive", "Bob", "Carol"].map(Pc::person_outside);
    let room = owner.make_room("Lounge");
    let l = owner.invite(room, true);
    let pause = || std::thread::sleep(std::time::Duration::from_secs(3));
    bob.join(&l);
    pause();
    let b = bob.off();
    let l = owner.invite(room, true);
    carol.join(&l);
    pause();
    let c = carol.off();
    drop(owner.off());

    let [mut bob, mut carol] = [b, c].map(|(name, dir)| Pc::moved(&name, dir));
    let (b, c) = {
        bob.until("he is back", |p| p.rooms.contains_key(&room));
        carol.until("she is back", |p| p.rooms.contains_key(&room));
        (bob.id(), carol.id())
    };
    assert!(!bob.people.contains_key(&c));
    bob.within(60, "he sees her", |p| p.people.get(&c).is_some_and(|p| p.online));
    carol.within(60, "she sees him", |p| p.people.get(&b).is_some_and(|p| p.online));
    carol.say(room, "So you are here, too");
    bob.reads(room, "So you are here, too");
    bob.say(room, "I always was");
    carol.reads(room, "I always was");
}
