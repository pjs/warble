// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::time::Duration;

use common::Pc;
use tokio::runtime::Runtime;
use warble_core::Cmd;
use warble_core::api::RoomSet;
use warble_core::links::RoomLink;
use warble_net::{knock_early, pretend::only_dht};

/// Whoever has an invite finds the inviter's PC with it, but not once it was turned off. Nobody has a relay here, so whoever
/// is found shows their address. This is alone in its file because nobody in the same program has another way than the
/// DHT after this.
#[test]
fn an_invite_that_is_off_shows_no_address() {
    common::log();
    let rt = Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    let is_found = |door| rt.block_on(knock_early(&door, true, Duration::from_secs(5))).is_ok();
    // It takes a moment until a door is open or shut.
    let turns = |door, yes: bool| {
        (0..12).any(|_| {
            std::thread::sleep(Duration::from_millis(500));
            is_found(door) == yes
        })
    };

    let mut alice = Pc::person_outside("Alice");
    let (with, without) = (alice.make_room("With relays"), alice.make_room("Without"));
    alice.send(Cmd::Room { room: without, what: RoomSet::Relays(false) });
    alice.until("it has none", |p| !p.rooms[&without].settings.relays);
    let links = [with, without].map(|r| RoomLink::read(&alice.invite(r, false)).unwrap());
    assert_eq!(links.each_ref().map(|l| l.no_public), [false, true], "whoever knocks knows whether to try the relays");
    let doors = links.map(|l| l.leads()[0]);
    for d in doors {
        assert!(turns(d, true), "a link that is on leads to her");
    }
    for r in [with, without] {
        alice.until("the invite is there", |p| !p.rooms[&r].invites.is_empty());
        for i in alice.rooms[&r].invites.clone() {
            alice.send(Cmd::TurnOff { room: r, invite: i.id });
        }
        alice.until("it is off", |p| p.rooms[&r].invites.is_empty());
    }
    for d in doors {
        assert!(turns(d, false), "a link that is off still leads to her");
    }
    // Nor when she comes back, long enough for a door to be found.
    let a = alice.off();
    let mut alice = Pc::moved(&a.0, a.1);
    alice.until("she has the rooms", |p| p.rooms.contains_key(&with) && p.rooms.contains_key(&without));
    let on = RoomLink::read(&alice.invite(without, false)).unwrap().leads()[0];
    assert!(turns(on, true), "a new link leads to her");
    for d in doors {
        assert!(!is_found(d), "a link that is off leads to her again");
    }
}
