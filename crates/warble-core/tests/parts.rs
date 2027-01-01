// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::time::{Duration, Instant};

use common::Pc;
use warble_core::Cmd;
use warble_core::api::{Event, Joining, RoomSet};
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_apart, set_public, set_shut, set_slow};

/// How much of the room has come, each time that was said.
fn steps(p: &Pc) -> Vec<u8> {
    let percent = |e: &Event| if let Event::Joining(_, Joining::Getting(n)) = e { Some(*n) } else { None };
    p.rest.iter().filter_map(percent).collect()
}

/// A room with a long past comes in parts from everyone the invite names, over a relay that lets each of them send only a
/// quarter of a megabyte a second. Whoever stops in the middle gets the rest later, even with an invite that works once.
/// This is alone in its file because nobody in the same program has another way after this.
#[test]
fn a_big_room_comes_from_several_people() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    set_slow(250_000);
    let relay = rt.block_on(MemberRelay::start(0)).unwrap();
    set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let mut all = ["Alice", "Bob", "Carol", "Dave"].map(Pc::person_outside);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    let is_in = |p: &Pc| p.rooms.get(&room).is_some_and(|r| r.ready);
    for p in &mut all[1..] {
        p.send(Cmd::Join { link: link.clone(), name: None });
        p.within(60, "they are in the room", is_in);
    }
    // Each new name is a signed change of five kilobytes.
    let last = 200;
    for i in 0..=last {
        all[0].send(Cmd::Room { room, what: RoomSet::Name(format!("Lounge {i}")) });
    }
    let named = |p: &Pc| p.rooms[&room].settings.name == format!("Lounge {last}");
    for p in &mut all {
        p.within(90, "they have all of it", named);
    }

    // From here on, whoever comes gets everything over the relay.
    set_shut(true);
    let link = all[1].invite(room, true);
    let mut erin = Pc::person_outside("Erin");
    let begun = Instant::now();
    erin.send(Cmd::Join { link, name: None });
    erin.within(60, "she is in", |p| p.rooms.contains_key(&room));
    let took = begun.elapsed();
    assert!(named(&erin));
    let s = steps(&erin);
    println!("in after {took:?}, with {s:?}");
    assert!(s.is_sorted() && s.len() > 2 && s.last() == Some(&100));

    let link = all[1].invite(room, true);
    let mut frank = Pc::person_outside("Frank");
    frank.send(Cmd::Join { link, name: None });
    frank.within(60, "it begins", |p| !steps(p).is_empty());
    let (name, dir) = frank.off();
    std::thread::sleep(Duration::from_secs(1));
    let mut frank = Pc::moved(&name, dir);
    frank.within(60, "he is in", |p| p.rooms.contains_key(&room));
    assert!(named(&frank));

    // The same goes for someone who stops it and uses the same link again. If the inviter called her, all of it would be
    // here before she can.
    set_apart(true);
    let link = all[1].invite(room, true);
    let mut grace = Pc::person_outside("Grace");
    grace.send(Cmd::Join { link: link.clone(), name: None });
    grace.within(60, "it begins", |p| !steps(p).is_empty());
    grace.send(Cmd::StopJoining(room));
    std::thread::sleep(Duration::from_secs(3));
    grace.see();
    assert!(!grace.rooms.contains_key(&room), "she stopped it");
    grace.send(Cmd::Join { link, name: None });
    grace.within(60, "she is in", |p| p.rooms.contains_key(&room));
    assert!(named(&grace));

    // An invite can name only those who came early, and here they are all away. But whoever lets someone in also tells them
    // who is near, so the rest comes from there.
    let gone: Vec<Pc> = all.into_iter().chain([erin]).collect();
    let away: Vec<_> = gone.iter().map(Pc::id).collect();
    gone.into_iter().for_each(|p| drop(p.off()));
    let alone = |p: &Pc| away.iter().all(|a| p.people.get(a).is_none_or(|a| !a.online));
    grace.within(60, "only the two are there", |p| alone(p) && p.people.get(&frank.id()).is_some_and(|f| f.online));
    let link = grace.invite(room, true);
    frank.within(60, "he knows the invite", |p| p.rooms[&room].invites.iter().any(|i| i.by == grace.id()));
    let mut heidi = Pc::person_outside("Heidi");
    heidi.send(Cmd::Join { link, name: None });
    heidi.within(60, "it begins", |p| !steps(p).is_empty());
    grace.off();
    heidi.within(30, "she is in", |p| p.rooms.contains_key(&room));
    assert!(named(&heidi));
}
