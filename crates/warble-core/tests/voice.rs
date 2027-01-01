// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Pc;
use warble_core::api::{Notice, Reach, Showing};
use warble_core::media::{Frame, Kind, Sink};
use warble_core::{Cmd, Event, Helping};
use warble_crypto::Hash;
use warble_net::pretend::{set_cut, set_delay, set_far};

/// Remembers what was heard.
#[derive(Default)]
struct Ear {
    /// Who has the keys of the call.
    call: Mutex<Vec<Hash>>,
    sounds: Mutex<BTreeMap<(Hash, u8), Vec<(u32, Vec<u8>)>>>,
    frames: Mutex<Vec<Frame>>,
}

impl Sink for Ear {
    fn sound(&self, from: &Hash, kind: Kind, _: u8, seq: u32, data: &[u8]) {
        self.sounds.lock().unwrap().entry((*from, kind as u8)).or_default().push((seq, data.to_vec()));
    }

    fn video(&self, _: &Hash, f: Frame) {
        self.frames.lock().unwrap().push(f);
    }

    fn call(&self, who: &[Hash]) {
        *self.call.lock().unwrap() = who.to_vec();
    }
}

fn ear(p: &Pc) -> Arc<Ear> {
    let e = Arc::new(Ear::default());
    p.core.media().listen(Some(e.clone()));
    e
}

fn device(p: &Pc) -> Hash {
    p.me.as_ref().unwrap().device
}

/// Speaks for two seconds, and returns how much of it each of the others heard.
fn speak(from: &Pc, kind: Kind, to: &[&Arc<Ear>]) -> Vec<usize> {
    let d = device(from);
    to.iter().for_each(|e| e.sounds.lock().unwrap().clear());
    for seq in 0..100u32 {
        for (level, on) in from.core.media().wanted(kind).into_iter().enumerate() {
            if on {
                from.core.media().send_sound(kind, level as u8, seq, format!("sound {seq}").as_bytes());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    let good = |e: &&Arc<Ear>| {
        let s = e.sounds.lock().unwrap();
        s.get(&(d, kind as u8)).map_or(0, |v| v.iter().filter(|(n, b)| *b == format!("sound {n}").as_bytes()).count())
    };
    to.iter().map(good).collect()
}

#[track_caller]
fn in_voice(p: &mut Pc, room: Hash, side: &str, who: &[Hash]) {
    p.until("they are in voice", |p| {
        let v = &p.rooms[&room].voice;
        let here: Vec<Hash> = v.iter().filter(|(s, _)| s == side).flat_map(|(_, t)| t.iter().map(|t| t.who)).collect();
        who.iter().all(|w| here.contains(w)) && here.len() == who.len()
    });
}

/// Waits until everyone is in the same call and one of them hosts it, and until that has been so for a while. Each of
/// them starts a call of their own when they all come at once, and it takes a moment until those are one.
#[track_caller]
fn settled(all: &[Pc], ears: &[Arc<Ear>]) {
    let (start, mut since) = (Instant::now(), Instant::now());
    while since.elapsed() < Duration::from_secs(3) {
        let hosts = all.iter().filter(|p| p.core.media().is_host()).count();
        let sizes: Vec<usize> = ears.iter().map(|e| e.call.lock().unwrap().len()).collect();
        if hosts != 1 || sizes.iter().any(|n| *n != all.len()) {
            assert!(start.elapsed() < Duration::from_secs(20), "{hosts} host, and {sizes:?} are in their calls");
            since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn three_in_voice() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let mut carol = Pc::person("Carol");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    bob.join(&link);
    carol.join(&link);
    let (a, b, c) = (alice.id(), bob.id(), carol.id());
    let (ea, eb, ec) = (ear(&alice), ear(&bob), ear(&carol));
    for p in [&alice, &bob, &carol] {
        p.send(Cmd::Voice { room, side: String::new() });
    }
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "", &[a, b, c]);
    }
    std::thread::sleep(Duration::from_secs(2));
    let heard = speak(&alice, Kind::Voice, &[&eb, &ec]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");

    // Carol goes to a side room. From there only what she says to the room is heard.
    carol.send(Cmd::Voice { room, side: "Quiet corner".into() });
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Quiet corner", &[c]);
        in_voice(p, room, "", &[a, b]);
    }
    std::thread::sleep(Duration::from_secs(1));
    let heard = speak(&alice, Kind::Voice, &[&eb, &ec]);
    assert!(heard[0] > 90 && heard[1] == 0, "{heard:?} of 100");
    let heard = speak(&carol, Kind::Voice, &[&ea, &eb]);
    assert_eq!(heard, [0, 0]);
    let heard = speak(&carol, Kind::Room, &[&ea, &eb]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");
    // Whoever is in the side room with her hears both.
    bob.send(Cmd::Voice { room, side: "Quiet corner".into() });
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Quiet corner", &[b, c]);
    }
    std::thread::sleep(Duration::from_secs(1));
    for (kind, main) in [(Kind::Voice, false), (Kind::Room, true)] {
        let heard = speak(&carol, kind, &[&ea, &eb]);
        assert!((heard[0] > 90) == main && heard[1] > 90, "{heard:?} of 100");
    }
    // Both give it another name at the same moment, and they still are in the same one after that.
    let rename = |p: &Pc, side: &str, name: &str| {
        p.send(Cmd::RenameSide { room, side: side.into(), name: name.into() });
    };
    rename(&bob, "Quiet corner", "Reading");
    rename(&carol, "Quiet corner", "Music");
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Music", &[b, c]);
    }
    rename(&bob, "Music", "Quiet corner");
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Quiet corner", &[b, c]);
    }
    bob.send(Cmd::Voice { room, side: String::new() });
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "", &[a, b]);
    }

    // Alice shows her screen, and only Bob watches.
    let layers = vec![(1920, 1080, 60, 8000), (960, 540, 30, 1500)];
    let s = Showing { title: "Editor".into(), quality: "1080p60".into(), sound: true, layers, ..Showing::default() };
    alice.send(Cmd::Show(Some(s.clone())));
    bob.until("he sees that she shows something", |p| {
        p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == a && t.shows.as_ref() == Some(&s))
    });
    assert!(alice.core.media().watched().iter().all(|w| !w.on));
    bob.send(Cmd::Watch { who: a, level: 1, plays: 0, on: true });
    alice.until("he watches", |p| p.core.media().watched()[1].on);
    let picture: Vec<u8> = (0..200_000u32).map(|i| (i * 7) as u8).collect();
    for seq in 0..60 {
        let f = Frame { level: 1, seq, key: seq == 0, codec: 0, size: (960, 540), at: seq * 33, data: picture.clone() };
        alice.core.media().send_video(&f);
        std::thread::sleep(Duration::from_millis(33));
    }
    std::thread::sleep(Duration::from_millis(500));
    let f = eb.frames.lock().unwrap();
    assert!(f.len() > 50, "{} of 60 pictures", f.len());
    assert!(f.iter().all(|f| f.data == picture));
    assert!(ec.frames.lock().unwrap().is_empty());
}

/// One member sends everything to everyone, and it is still only heard by those who are meant to.
#[test]
fn a_crowd() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dave"].map(Pc::person_in_crowd);
    let room = all[0].make_room("Hall");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    settled(&all, &ears);
    // Whoever hosts, the test needs to know who the others are.
    let host = all.iter().position(|p| p.core.media().is_host()).unwrap();
    let [x, y, z] = [1, 2, 3].map(|n| (host + n) % 4);
    let heard = speak(&all[x], Kind::Voice, &[&ears[host], &ears[y], &ears[z]]);
    assert!(heard.iter().all(|n| (91..=100).contains(n)), "{heard:?} of 100");
    let heard = speak(&all[host], Kind::Voice, &[&ears[x], &ears[y], &ears[z]]);
    assert!(heard.iter().all(|n| (91..=100).contains(n)), "{heard:?} of 100");

    // One goes to a side room, and one of the others shows something that only one of them watches.
    all[z].send(Cmd::Voice { room, side: "Quiet corner".into() });
    all.iter_mut().for_each(|p| in_voice(p, room, "Quiet corner", &[ids[z]]));
    let layers = vec![(1920, 1080, 60, 8000), (960, 540, 30, 1500)];
    all[x].send(Cmd::Show(Some(Showing { title: "Editor".into(), sound: true, layers, ..Showing::default() })));
    all[y].until("they see that something is shown", |p| {
        p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == ids[x] && t.shows.is_some() && !t.far)
    });
    all[y].send(Cmd::Watch { who: ids[x], level: 0, plays: 1, on: true });
    all[x].until("someone watches", |p| {
        let w = p.core.media().watched();
        w[0].on && w[0].plays == 1 && !w[1].on
    });
    std::thread::sleep(Duration::from_secs(1));
    let others = [&ears[host], &ears[y], &ears[z]];
    let heard = speak(&all[x], Kind::Voice, &others);
    assert!(heard[..2].iter().all(|n| *n > 90) && heard[2] == 0, "{heard:?} of 100");
    let heard = speak(&all[z], Kind::Voice, &[&ears[host], &ears[x], &ears[y]]);
    assert_eq!(heard, [0; 3]);
    let heard = speak(&all[z], Kind::Room, &[&ears[host], &ears[x], &ears[y]]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");
    let heard = speak(&all[x], Kind::Sound, &others);
    assert!(heard[0] == 0 && heard[1] > 90 && heard[2] == 0, "{heard:?} of 100");
    for seq in 0..30 {
        let f = Frame { level: 0, seq, key: seq == 0, codec: 2, size: (96, 54), at: seq * 33, data: vec![7; 50_000] };
        all[x].core.media().send_video(&f);
        std::thread::sleep(Duration::from_millis(33));
    }
    std::thread::sleep(Duration::from_millis(500));
    let got = others.map(|e| e.frames.lock().unwrap().len());
    assert!(got[0] == 0 && got[1] > 25 && got[2] == 0, "{got:?} of 30 pictures");
}

/// Shows something small for a second. Returns how many of 30 pictures each of the others saw.
fn show(from: &Pc, first: u32, to: &[&Arc<Ear>]) -> Vec<usize> {
    to.iter().for_each(|e| e.frames.lock().unwrap().clear());
    for seq in first..first + 30 {
        let f = Frame { level: 0, seq, key: seq == first, codec: 0, size: (96, 54), at: seq * 33, data: vec![7; 5000] };
        from.core.media().send_video(&f);
        std::thread::sleep(Duration::from_millis(33));
    }
    std::thread::sleep(Duration::from_millis(500));
    to.iter().map(|e| e.frames.lock().unwrap().len()).collect()
}

/// Nothing of a stream goes over a public relay, also not when someone else passes it on, and whoever watches is told.
fn far_from(all: &mut [Pc; 3], room: Hash, [x, by, y]: [usize; 3]) {
    let (who, [dx, db, dy]) = (all[x].id(), [x, by, y].map(|i| device(&all[i])));
    let e = ear(&all[y]);
    let layers = vec![(960, 540, 30, 1500)];
    all[x].send(Cmd::Show(Some(Showing { title: "Editor".into(), sound: true, layers, ..Showing::default() })));
    let far = |all: &mut [Pc; 3], yes: bool| {
        all[y].until("they are told how far it is", |p| {
            p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == who && t.shows.is_some() && t.far == yes)
        });
    };
    set_far(dx, dy, true);
    far(all, false);
    all[y].send(Cmd::Watch { who, level: 0, plays: 0, on: true });
    all[x].until("someone watches", |p| p.core.media().watched()[0].on);
    std::thread::sleep(Duration::from_secs(5));
    assert!(speak(&all[x], Kind::Voice, &[&e])[0] > 90);
    let heard = speak(&all[x], Kind::Sound, &[&e]);
    assert!(heard[0] > 90, "{heard:?} of 100");
    let seen = show(&all[x], 0, &[&e]);
    assert!(seen[0] > 25, "{seen:?} of 30");

    // From one moment to the next, a public relay is part of that way, too.
    set_far(db, dy, true);
    let heard = speak(&all[x], Kind::Sound, &[&e]);
    assert_eq!(heard, [0]);
    assert_eq!(show(&all[x], 30, &[&e]), [0]);
    far(all, true);
    all[x].until("nobody gets it", |p| !p.core.media().watched()[0].on);
    assert!(speak(&all[x], Kind::Voice, &[&e])[0] > 90);

    // And it is gone again.
    set_far(db, dy, false);
    far(all, false);
    all[x].until("someone watches", |p| p.core.media().watched()[0].on);
    let heard = speak(&all[x], Kind::Sound, &[&e]);
    assert!(heard[0] > 90, "{heard:?} of 100");
}

fn three_with_streams(new: fn(&str) -> Pc) -> ([Pc; 3], Hash) {
    common::log();
    let mut all = ["Alice", "Bob", "Carol"].map(new);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    (all, room)
}

#[test]
fn a_stream_that_someone_passes_on() {
    let (mut all, room) = three_with_streams(Pc::person);
    far_from(&mut all, room, [0, 1, 2]);
}

#[test]
fn a_stream_that_the_host_passes_on() {
    let (mut all, room) = three_with_streams(Pc::person_in_crowd);
    let until = Instant::now() + Duration::from_secs(20);
    while all.iter().filter(|p| p.core.media().is_host()).count() != 1 {
        assert!(Instant::now() < until, "nobody hosts, or several do");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(3));
    let host = all.iter().position(|p| p.core.media().is_host()).unwrap();
    far_from(&mut all, room, [(host + 1) % 3, host, (host + 2) % 3]);
}

/// Packets suddenly take longer, and it stays like that. That alone says nothing about how much fits through.
#[test]
fn a_way_that_gets_longer() {
    let (mut all, room) = three_with_streams(Pc::person);
    let (a, e) = (all[0].id(), ear(&all[2]));
    let layers = vec![(960, 540, 30, 1500)];
    all[0].send(Cmd::Show(Some(Showing { title: "Editor".into(), layers, ..Showing::default() })));
    all[2].until("she sees that something is shown", |p| {
        p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == a && t.shows.is_some())
    });
    all[2].send(Cmd::Watch { who: a, level: 0, plays: 0, on: true });
    all[0].until("someone watches", |p| p.core.media().watched()[0].on);
    std::thread::sleep(Duration::from_secs(1));
    assert!(show(&all[0], 0, &[&e])[0] > 25);
    set_delay(device(&all[0]), device(&all[2]), Duration::from_millis(300));
    let seen = show(&all[0], 30, &[&e]);
    assert!(seen[0] > 0, "it waits for room, but not for long");
    let seen = show(&all[0], 60, &[&e]);
    assert!(seen[0] > 25, "{seen:?} of 30");
}

/// Someone is gone for long enough that the others change the keys, and comes back without having noticed.
#[test]
fn a_cut() {
    let (mut all, room) = three_with_streams(Pc::person);
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    let [a, b, c] = all.each_ref().map(device);
    [a, b].iter().for_each(|d| set_cut(*d, c, true));
    all[..2].iter_mut().for_each(|p| in_voice(p, room, "", &ids[..2]));
    in_voice(&mut all[2], room, "", &ids[2..]);
    [a, b].iter().for_each(|d| set_cut(*d, c, false));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    std::thread::sleep(Duration::from_secs(1));
    let heard = speak(&all[2], Kind::Voice, &[&ears[0], &ears[1]]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");
    let heard = speak(&all[0], Kind::Voice, &[&ears[1], &ears[2]]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");
}

/// She sees that they are in voice, but loses them before they can let her into the call.
#[test]
fn a_cut_on_the_way_in() {
    let mut all = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    let [a, b, c] = all.each_ref().map(device);
    all[..2].iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids[..2]));
    [a, b].iter().for_each(|d| set_cut(*d, c, true));
    all[2].until("she lost them", |p| ids[..2].iter().all(|w| !matches!(p.people[w].reach, Reach::Linked(..))));
    all[2].send(Cmd::Voice { room, side: String::new() });
    in_voice(&mut all[2], room, "", &ids[2..]);
    [a, b].iter().for_each(|d| set_cut(*d, c, false));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
}

/// Waits until exactly one of them passes the call on, and says which one.
fn host(all: &[Pc; 3], what: &str, ok: &dyn Fn(usize) -> bool) -> usize {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let hosts: Vec<usize> = (0..3).filter(|i| all[*i].core.media().is_host()).collect();
        if hosts.len() == 1 && ok(hosts[0]) {
            return hosts[0];
        }
        assert!(Instant::now() < until, "{what}: {hosts:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One good way out of two isn't enough if someone else has two.
#[test]
fn a_host_that_gets_through_to_fewer() {
    let (all, _) = three_with_streams(Pc::person_in_crowd);
    let first = host(&all, "one of them hosts", &|_| true);
    let [x, y] = [1, 2].map(|n| (first + n) % 3);
    set_delay(device(&all[first]), device(&all[x]), Duration::from_millis(300));
    host(&all, "the one with two good ways hosts", &|h| h == y);
    std::thread::sleep(Duration::from_secs(3));
    host(&all, "it stays like that", &|h| h == y);
    let ears = all.each_ref().map(ear);
    let heard = speak(&all[x], Kind::Voice, &[&ears[first], &ears[y]]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");
}

/// Whoever passes everything on gets a poor line, so someone else takes over.
#[test]
fn a_host_with_a_poor_line() {
    let (all, _) = three_with_streams(Pc::person_in_crowd);
    let first = host(&all, "one of them hosts", &|_| true);
    let [x, y] = [1, 2].map(|n| (first + n) % 3);
    let ears = all.each_ref().map(ear);
    for i in [x, y] {
        set_delay(device(&all[first]), device(&all[i]), Duration::from_millis(300));
    }
    host(&all, "someone else hosts", &|h| h != first);
    std::thread::sleep(Duration::from_secs(1));
    let heard = speak(&all[x], Kind::Voice, &[&ears[first], &ears[y]]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100");
}

/// Whoever passes everything on gives others only a little of their upload, so someone else takes over. When nobody gives
/// more, the voices still get through.
#[test]
fn a_host_with_a_limit() {
    let (all, _) = three_with_streams(Pc::person_in_crowd);
    let first = host(&all, "one of them hosts", &|_| true);
    let limit = |i: usize| all[i].send(Cmd::Helps(Helping { forward: true, most: 100 }));
    limit(first);
    let next = host(&all, "someone else hosts", &|h| h != first);
    (0..3).filter(|i| *i != first).for_each(limit);
    std::thread::sleep(Duration::from_secs(8));
    let last = host(&all, "one of them still hosts", &|_| true);
    let [x, y] = [1, 2].map(|n| (last + n) % 3);
    let ears = all.each_ref().map(ear);
    let heard = speak(&all[x], Kind::Voice, &[&ears[last], &ears[y]]);
    assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100, first {first}, then {next}, then {last}");
}

/// Someone calls without ever having written, so the chat between the two begins with the call.
#[test]
fn a_first_call() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, true);
    bob.join(&link);
    let (a, b) = (alice.id(), bob.id());
    alice.until("he is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    alice.send(Cmd::Call(b));
    let start = std::time::Instant::now();
    bob.hear("it rings", |e| matches!(e, Event::Ringing { who, on: true } if *who == a).then_some(()));
    assert!(start.elapsed() < Duration::from_secs(5), "it took {:?}", start.elapsed());
    bob.send(Cmd::PickUp { who: a, yes: true });
    bob.hear("he is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    let (ea, eb) = (ear(&alice), ear(&bob));
    std::thread::sleep(Duration::from_secs(2));
    assert!(speak(&alice, Kind::Voice, &[&eb])[0] > 90);
    assert!(speak(&bob, Kind::Voice, &[&ea])[0] > 90);
}

#[test]
fn a_call() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, true);
    bob.join(&link);
    let (a, b) = (alice.id(), bob.id());
    alice.until("he is online", |p| p.people.get(&b).is_some_and(|b| b.online));
    alice.send(Cmd::Direct(b));
    alice.say(b, "got a minute?");
    bob.until("it comes in", |p| p.msg(a, "got a minute?").is_some() || !p.requests.is_empty());
    if !bob.requests.is_empty() {
        bob.send(Cmd::Request { who: a, yes: true });
    }
    bob.reads(a, "got a minute?");
    let unread = bob.chats[&a].unread;
    let (ea, eb) = (ear(&alice), ear(&bob));
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { who, on: true } if *who == a).then_some(()));
    bob.send(Cmd::PickUp { who: a, yes: true });
    bob.hear("he is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    std::thread::sleep(Duration::from_secs(2));
    assert!(speak(&alice, Kind::Voice, &[&eb])[0] > 90);
    assert!(speak(&bob, Kind::Voice, &[&ea])[0] > 90);
    alice.send(Cmd::LeaveVoice);
    // She calls again at once, before he can say that he is out of it, too.
    alice.send(Cmd::Call(b));
    bob.hear("it is over", |e| matches!(e, Event::InCall(None)).then_some(()));
    bob.until("the chat says how long it took", |p| {
        let call = |n: &Notice| matches!(n, Notice::Call { who, ms: Some(ms) } if *who == a && *ms > 3000);
        p.chats[&a].msgs.iter().any(|m| m.notice.as_ref().is_some_and(call))
    });
    assert_eq!(bob.chats[&a].unread, unread, "he was in it");

    // This time nobody answers.
    bob.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    bob.send(Cmd::PickUp { who: a, yes: false });
    alice.hear("he doesn't want to", |e| matches!(e, Event::Missed { out: true, .. }).then_some(()));
    // He knows about it, so nothing tells him that he missed a call.
    let declined = |n: &Notice| matches!(n, Notice::TurnedDown { who } if *who == a);
    bob.until("the chat says so", |p| p.chats[&a].msgs.iter().any(|m| m.notice.as_ref().is_some_and(declined)));
    assert_eq!(bob.chats[&a].unread, unread, "there is nothing new in it for him");
    assert!(!bob.rest.iter().any(|e| matches!(e, Event::Missed { .. })), "he turned it down himself");

    // This time she hangs up again before he can answer.
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    alice.send(Cmd::LeaveVoice);
    bob.hear("it was a missed call", |e| matches!(e, Event::Missed { out: false, .. }).then_some(()));
    for p in [&mut alice, &mut bob] {
        let other = if p.id() == a { b } else { a };
        p.until("the chat says so", |p| {
            let hung_up = |n: &Notice| matches!(n, Notice::HungUp { who } if *who == a);
            p.chats[&other].msgs.iter().any(|m| m.notice.as_ref().is_some_and(hung_up))
        });
    }

    // And this time she is blocked while it rings.
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    bob.send(Cmd::Block { who: a, yes: true });
    bob.hear("it is quiet", |e| matches!(e, Event::Ringing { on: false, .. }).then_some(()));
    // Nothing tells him about her calls any more.
    alice.send(Cmd::LeaveVoice);
    alice.send(Cmd::Call(b));
    std::thread::sleep(Duration::from_secs(1));
    alice.send(Cmd::LeaveVoice);
    std::thread::sleep(Duration::from_secs(1));
    bob.see();
    let about = |e: &Event| matches!(e, Event::Missed { .. } | Event::Ringing { on: true, .. });
    assert!(!bob.rest.iter().any(about), "she is blocked");
}

/// Waits until every one of them has the keys of the same call, and says how long that took.
#[track_caller]
fn together(ears: &[Arc<Ear>]) -> Duration {
    let start = Instant::now();
    loop {
        let sizes: Vec<usize> = ears.iter().map(|e| e.call.lock().unwrap().len()).collect();
        if sizes.iter().all(|n| *n == ears.len()) {
            return start.elapsed();
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{sizes:?} are in their calls");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Everyone presses the button at the same moment, so each of them starts a call. Right after one of them lost the power,
/// the others still take them for being in voice, and what they come to is a call without anyone in it.
#[test]
fn everyone_at_once() {
    common::log();
    let mut all: Vec<Pc> = ["Alice", "Bob", "Carol", "Dave", "Eve", "Finn"].map(Pc::person).into();
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids: Vec<Hash> = all.iter().map(Pc::id).collect();
    for p in &mut all {
        p.until("everyone is there", |p| ids.iter().all(|w| p.people.get(w).is_some_and(|w| w.online)));
    }
    for round in 0..3 {
        let ears: Vec<Arc<Ear>> = all.iter().map(ear).collect();
        all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
        let took = together(&ears);
        // It takes well under a second on a computer that has nothing else to do.
        assert!(took < Duration::from_secs(7), "round {round} took {took:?}");
        let dead = all.pop().unwrap();
        all.iter().for_each(|p| set_cut(device(&dead), device(p), true));
        all.iter().for_each(|p| p.send(Cmd::LeaveVoice));
        drop(dead);
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Two are in voice when one computer after the other goes off. Someone who isn't in the call sees that, too.
#[test]
fn nobody_is_left_behind_in_voice() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dave"].map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    let on = all.each_ref().map(device);
    all[..2].iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids[..2]));
    for (off, left) in [(1, &ids[..1]), (0, &ids[..0])] {
        (0..4).filter(|i| *i != off).for_each(|i| set_cut(on[off], on[i], true));
        all[2..].iter_mut().for_each(|p| in_voice(p, room, "", left));
    }
}

/// More people watch than the one who shares can send it to, so they pass it on to each other. One of those who got it
/// that way is removed from the room, and gets nothing from anyone after that.
#[test]
fn removed_while_someone_passes_it_on() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dan", "Eve", "Finn", "Gwen"].map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    let ears = all.each_ref().map(ear);
    let devices = all.each_ref().map(device);
    // Three of these fill the line that a new device is taken to have.
    let layers = vec![(960, 540, 30, 4000)];
    all[1].send(Cmd::Show(Some(Showing { title: "Editor".into(), layers, ..Showing::default() })));
    let who = ids[1];
    for p in all.iter_mut().filter(|p| p.id() != who) {
        p.until("something is shown", |p| {
            p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == who && t.shows.is_some())
        });
        p.send(Cmd::Watch { who, level: 0, plays: 0, on: true });
    }
    let (core, stop) = (all[1].core.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let on = stop.clone();
    let shows = std::thread::spawn(move || {
        let mut seq = 0;
        while !on.load(std::sync::atomic::Ordering::Relaxed) {
            let w = core.media().watched()[0];
            let key = seq == 0 || w.key;
            let f = Frame { level: 0, seq, key, codec: 0, size: (96, 54), at: seq * 33, data: vec![7; 5000] };
            core.media().send_video(&f);
            seq += u32::from(w.on);
            std::thread::sleep(Duration::from_millis(33));
        }
    });
    let until = Instant::now() + Duration::from_secs(20);
    let out = loop {
        let helped: Vec<Hash> = all.iter().flat_map(|p| p.core.media().helped()).collect();
        // The first one removes them, so it has to be someone else.
        if let Some(i) = (2..7).find(|i| helped.contains(&devices[*i])) {
            break i;
        }
        assert!(Instant::now() < until, "nobody passes it on");
        std::thread::sleep(Duration::from_millis(10));
    };
    all[0].send(Cmd::Remove { room, who: vec![ids[out]], since: None });
    let left: Vec<Hash> = ids.iter().copied().filter(|d| *d != ids[out]).collect();
    all.iter_mut().enumerate().filter(|(i, _)| *i != out).for_each(|(_, p)| in_voice(p, room, "", &left));
    // What was on its way counts for a second.
    std::thread::sleep(Duration::from_millis(1200));
    ears.iter().for_each(|e| e.frames.lock().unwrap().clear());
    for _ in 0..20 {
        assert!(!all.iter().any(|p| p.core.media().helped().contains(&devices[out])), "someone still passes it on");
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    shows.join().unwrap();
    for (i, e) in ears.iter().enumerate().filter(|(i, _)| *i != 1) {
        let n = e.frames.lock().unwrap().len();
        assert!(if i == out { n == 0 } else { n > 15 }, "{n} pictures for {}", all[i].name);
    }
}
