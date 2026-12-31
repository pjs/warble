// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::time::Duration;

use common::Pc;
use tokio::runtime::Runtime;
use warble_core::Cmd;
use warble_core::api::RoomSet;
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_public, set_slow};

/// Two rooms have relays of their own that are down. The members of one still find each other, over a public relay where
/// none of them has been before. The other room has the public relays turned off, so its members don't go there. This is
/// alone in its file because nobody in the same program has another way after this.
#[test]
fn rooms_whose_relay_is_down() {
    common::log();
    let rt = Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    set_slow(1 << 30);
    let public = || {
        let r = rt.block_on(MemberRelay::start(0)).unwrap();
        set_public(r.specs([[127, 0, 0, 1].into()]).remove(0));
        r
    };
    let first = public();
    let [mut alice, mut bob, mut carol, mut dave] = ["Alice", "Bob", "Carol", "Dave"].map(Pc::person_outside);
    let room = |a: &mut Pc, b: &mut Pc, relays| {
        let room = a.make_room("Lounge");
        let l = a.invite(room, false);
        b.join(&l);
        a.send(Cmd::Room { room, what: RoomSet::Relays(relays) });
        a.send(Cmd::Room { room, what: RoomSet::Relay("https://127.0.0.1:1".into()) });
        b.until("they hear of the relay", |p| {
            let s = &p.rooms[&room].settings;
            !s.relay.is_empty() && s.relays == relays
        });
        room
    };
    let with = room(&mut alice, &mut bob, true);
    let without = room(&mut carol, &mut dave, false);
    let all = [alice, bob, carol, dave].map(Pc::off);
    rt.block_on(first.stop());

    let _second = public();
    let [alice, mut bob, carol, mut dave] = all.map(|(name, dir)| Pc::moved(&name, dir));
    alice.say(with, "it's down");
    carol.say(without, "it's down");
    bob.within(60, "he reads it", |p| p.msg(with, "it's down").is_some());
    std::thread::sleep(Duration::from_secs(20));
    dave.see();
    assert!(dave.msg(without, "it's down").is_none(), "they went to a public relay");
}
