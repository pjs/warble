// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::time::Duration;

use common::Pc;
use warble_core::api::{Cmd, RoomSet};
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_public, set_slow};

/// Someone who was let in by one member while another one had closed the room, and was turned away later, had its secret for
/// a while. That doesn't tell them anything that happens there afterwards. This is alone in its file like the other test of
/// those secrets.
#[test]
fn whoever_was_turned_away_learns_nothing_more() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    set_slow(10_000_000);
    let relay = rt.block_on(MemberRelay::start(0)).unwrap();
    set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let [mut olive, mut ben, mut xen, mut zoe] = ["Olive", "Ben", "Xen", "Zoe"].map(Pc::person_outside);
    let room = olive.make_room("Lounge");
    let l = olive.invite(room, true);
    ben.join(&l);
    olive.until("he is there", |p| p.rooms[&room].members.len() == 2);
    std::thread::sleep(Duration::from_secs(3));

    // Each of them is there alone for a while.
    let b = ben.off();
    olive.send(Cmd::Room { room, what: RoomSet::Approve(true) });
    olive.until("she asks before anyone joins", |p| p.rooms[&room].settings.approve);
    let o = olive.off();
    let mut ben = Pc::moved(&b.0, b.1);
    ben.until("he is back", |p| p.rooms.contains_key(&room));
    let l = ben.invite(room, true);
    xen.join(&l);
    let x = xen.id();
    std::thread::sleep(Duration::from_secs(3));
    let xen = xen.off();

    let mut olive = Pc::moved(&o.0, o.1);
    olive.within(60, "she hears of it", |p| {
        p.rooms.get(&room).is_some_and(|r| r.waiting.iter().any(|w| w.0 == x))
    });
    olive.send(Cmd::LetIn { room, who: x, yes: false });
    olive.until("he is turned away", |p| p.rooms[&room].waiting.is_empty());
    let b = ben.off();
    let l = olive.invite(room, true);
    zoe.send(Cmd::Join { link: l, name: None });
    let z = zoe.id();
    olive.until("she asks", |p| p.rooms[&room].waiting.iter().any(|w| w.0 == z));
    olive.send(Cmd::LetIn { room, who: z, yes: true });
    zoe.within(60, "she is in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));

    let mut xen = Pc::moved(&xen.0, xen.1);
    xen.until("he still has it", |p| p.rooms.contains_key(&room));
    let end = std::time::Instant::now() + Duration::from_secs(25);
    while std::time::Instant::now() < end {
        xen.see();
        let knows = |p: &Pc| p.rooms.get(&room).is_some_and(|r| r.members.iter().any(|m| m.0 == z));
        assert!(!knows(&xen), "he hears who came later");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(b);
}
