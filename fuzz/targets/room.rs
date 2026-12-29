// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What another member of a room sends. It is signed and encrypted, but the member may have changed their app.

#![no_main]

use std::cell::RefCell;

use libfuzzer_sys::fuzz_target;
use warble_crypto::hybrid::{Key, Seed, Use};
use warble_crypto::identity::Master;
use warble_crypto::mls::MemberKey;
use warble_crypto::{Hash, unpack};
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::members::Kind;
use warble_sync::room::{Cx, Me, Msg, Room};
use warble_sync::store::Store;

const START: i64 = 1_800_000_000_000;

struct Pc {
    me: Me,
    store: Store,
}

fn pc() -> Pc {
    let master = Master::new();
    let person = master.person();
    let key = Key::from_seed(&Seed::new());
    let card = DeviceCard {
        person: person.id(),
        key: key.public().clone(),
        address: [7; 32],
        inbox: vec![],
        name: "PC".into(),
        system: "Linux".into(),
        made: START,
        version: 0,
    };
    let card = Signed::new(&Key::from_seed(&master.identity()), Use::Device, card);
    let device = card.what.id();
    let me = Me { id: person.id(), device, member: MemberKey::new(device, &key), key, card, person };
    let store = Store::in_memory().unwrap();
    Pc { me, store }
}

/// How many rooms a device makes before a new one takes its place. They all stay in its store, which is in memory.
const ROOMS: u32 = 10_000;

thread_local! {
    static PC: RefCell<(Pc, u32)> = RefCell::new((pc(), 0));
}

fuzz_target!(|b: &[u8]| {
    let Ok(list) = unpack::<Vec<(bool, Msg)>>(b) else { return };
    PC.with_borrow_mut(|(p, rooms)| {
        *rooms += 1;
        if *rooms > ROOMS {
            (*p, *rooms) = (pc(), 1);
        }
        let mut now = START;
        let mut room = Room::create(Cx { store: &p.store, me: &p.me, now }, Kind::Room).unwrap();
        let other = Hash::of("another device", &[]);
        room.link_up(Cx { store: &p.store, me: &p.me, now }, other);
        for (own, m) in list {
            now += 1000;
            let cx = Cx { store: &p.store, me: &p.me, now };
            let _ = room.receive(cx, if own { p.me.device } else { other }, m);
            let _ = room.tick(cx);
            room.take();
        }
    });
});
