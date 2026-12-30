// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Pc;
use warble_core::Cmd;
use warble_core::media::{Frame, Kind, Sink};
use warble_crypto::Hash;
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_public, set_slow};

/// When something was heard, and how long after it was said.
struct Ear {
    begun: Instant,
    heard: Mutex<Vec<(Instant, Duration)>>,
}

impl Sink for Ear {
    fn sound(&self, _: &Hash, _: Kind, _: u8, _: u32, data: &[u8]) {
        if let Some(at) = data.get(1..9) {
            let said = self.begun + Duration::from_millis(u64::from_le_bytes(at.try_into().unwrap()));
            self.heard.lock().unwrap().push((Instant::now(), said.elapsed()));
        }
    }

    fn video(&self, _: &Hash, _: Frame) {}

    fn call(&self, _: &[Hash]) {}
}

/// Talks for a while, with packets as big as those of a real voice.
fn talk(who: &[&Pc], begun: Instant, long: Duration) {
    let start = Instant::now();
    for unit in 0u32.. {
        std::thread::sleep((start + Duration::from_millis(10) * unit).saturating_duration_since(Instant::now()));
        if start.elapsed() > long {
            return;
        }
        let now = begun.elapsed().as_millis() as u64;
        for p in who {
            for (level, on) in p.core.media().wanted(Kind::Voice).into_iter().enumerate() {
                let (units, size) = [(1, 160), (1, 200), (4, 195)][level];
                if on && unit.is_multiple_of(units) {
                    let mut data = vec![0; size];
                    data[1..9].copy_from_slice(&now.to_le_bytes());
                    p.core.media().send_sound(Kind::Voice, level as u8, (now / 10) as u32, &data);
                }
            }
        }
    }
}

/// Five people come into voice at once, and there is nothing between them but a relay that takes only one megabit each
/// second from everyone. Changing the keys fills the line. That has to end, and not make the others change them again.
/// This is alone in its file because nobody in the same program has another way after this.
#[test]
fn a_call_through_a_slow_relay() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    set_slow(125_000);
    let relay = rt.block_on(MemberRelay::start(0)).unwrap();
    set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let mut all = ["Alice", "Bob", "Carol", "Dave", "Erin"].map(Pc::person_outside);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.send(Cmd::Join { link: link.clone(), name: None });
        p.within(60, "they are in the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    }
    let begun = Instant::now();
    let ears = all.each_ref().map(|p| {
        let e = Arc::new(Ear { begun, heard: Mutex::default() });
        p.core.media().listen(Some(e.clone()));
        e
    });
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    for p in &mut all {
        p.within(60, "they are in voice", |p| p.rooms[&room].voice.iter().flat_map(|(_, t)| t).count() == 5);
    }
    talk(&[&all[0], &all[1]], begun, Duration::from_secs(25));
    let last = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
    for (i, e) in ears.iter().enumerate() {
        let late: Vec<_> = e.heard.lock().unwrap().iter().filter(|(at, _)| *at > last).map(|(_, late)| *late).collect();
        let want = if i < 2 { 125 } else { 250 };
        let most = late.iter().max().copied().unwrap_or_default();
        println!("{} heard {} of {want}, at most {most:?} late", all[i].name, late.len());
        assert!(late.len() > want * 9 / 10 && most < Duration::from_millis(400));
    }
    // Once nobody says anything, next to nothing is on the line.
    std::thread::sleep(Duration::from_secs(1));
    let was = relay.carried();
    std::thread::sleep(Duration::from_secs(5));
    let kbps = (relay.carried() - was) * 8 / 5000;
    println!("{kbps} kbit/s while it is quiet");
    assert!(kbps < 400, "{kbps} kbit/s");
}
