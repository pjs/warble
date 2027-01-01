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
use warble_net::pretend::{set_cut, set_delay, set_far, set_held, set_old, set_silent, set_small};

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

/// Speaks for two seconds, and returns how much of it each of the others heard. A busy computer may sleep for much longer
/// than it is told to, so what is late then goes out at once.
fn speak(from: &Pc, kind: Kind, to: &[&Arc<Ear>]) -> Vec<usize> {
    let d = device(from);
    to.iter().for_each(|e| e.sounds.lock().unwrap().clear());
    let start = Instant::now();
    for seq in 0..100u32 {
        for (level, on) in from.core.media().wanted(kind).into_iter().enumerate() {
            if on {
                from.core.media().send_sound(kind, level as u8, seq, format!("sound {seq}").as_bytes());
            }
        }
        let next = start + Duration::from_millis(20) * (seq + 1);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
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

/// Waits until everyone with ears is in the same call and someone hosts it, who may also be a member outside of it, and
/// until that has been so for a while. Each of them starts a call of their own when they all come at once, and it takes a
/// moment until those are one.
#[track_caller]
fn settled(all: &[Pc], ears: &[Arc<Ear>]) {
    let (start, mut since) = (Instant::now(), Instant::now());
    while since.elapsed() < Duration::from_secs(3) {
        let hosts = all.iter().filter(|p| p.core.media().is_host()).count();
        let sizes: Vec<usize> = ears.iter().map(|e| e.call.lock().unwrap().len()).collect();
        if hosts != 1 || sizes.iter().any(|n| *n != ears.len()) {
            assert!(start.elapsed() < Duration::from_secs(20), "{hosts} host, and {sizes:?} are in their calls");
            since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Carol's Warble is one version behind, and the others give her the keys the way she knows.
#[test]
fn someone_with_the_version_before() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol"].map(Pc::person);
    set_old(device(&all[2]));
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ears = all.each_ref().map(ear);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    let ids = all.each_ref().map(Pc::id);
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    // Without the keys of the call, Carol is heard by nobody.
    all[0].until("they all have the keys", |_| ears.iter().all(|e| e.call.lock().unwrap().len() == 3));
    std::thread::sleep(Duration::from_secs(2));
    for from in 0..3 {
        let others: Vec<&Arc<Ear>> = (0..3).filter(|i| *i != from).map(|i| &ears[i]).collect();
        let heard = speak(&all[from], Kind::Voice, &others);
        assert!(heard.iter().all(|n| *n > 90), "{heard:?} of 100 from {from}");
        // Otherwise only the keys between two of them are there.
        assert_eq!(ears[from].call.lock().unwrap().len(), 3);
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

/// The keys of the call never get to anyone. Voices go straight from one to the other all the same, but only to those who
/// may hear them, and not for long.
#[test]
fn voices_without_the_keys() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    let lose = |all: &[Pc; 3], yes| {
        for (x, y) in [(0, 1), (1, 2), (2, 0)] {
            set_small(device(&all[x]), device(&all[y]), yes);
        }
    };
    let others = |i: usize| [&ears[(i + 1) % 3], &ears[(i + 2) % 3]];
    lose(&all, true);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    let start = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    for (i, p) in all.iter().enumerate() {
        let heard = speak(p, Kind::Voice, &others(i));
        assert!(heard.iter().all(|n| (91..=100).contains(n)), "{heard:?} of 100 from {i}");
    }

    // Whoever is deaf gets nothing.
    all[1].send(Cmd::Mute { mic: true, sound: true });
    all[0].until("he is deaf", |p| p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == ids[1] && t.deaf));
    std::thread::sleep(Duration::from_millis(500));
    let heard = speak(&all[0], Kind::Voice, &others(0));
    assert!(heard[0] == 0 && heard[1] > 90, "{heard:?} of 100");
    all[1].send(Cmd::Mute { mic: false, sound: false });
    all[0].until("he hears", |p| p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == ids[1] && !t.deaf));

    // Whoever is removed hears nothing any more, and isn't heard either.
    all[0].send(Cmd::Remove { room, who: vec![ids[1]], since: None });
    for i in [0, 2] {
        all[i].until("he is out", |p| p.rooms[&room].members.iter().all(|m| m.0 != ids[1]));
    }
    std::thread::sleep(Duration::from_millis(100));
    for i in [0, 2] {
        let heard = speak(&all[i], Kind::Voice, &others(i));
        let him = i / 2;
        assert!(heard[him] == 0 && heard[1 - him] > 90, "{heard:?} of 100 from {i}");
    }
    assert_eq!(speak(&all[1], Kind::Voice, &others(1)), [0, 0]);

    // Something must be wrong when it takes this long, and nobody should hear them forever without the keys.
    std::thread::sleep(Duration::from_secs(75).saturating_sub(start.elapsed()));
    let heard = speak(&all[0], Kind::Voice, &others(0));
    assert_eq!(heard, [0, 0]);
    lose(&all, false);
    all[0].until("they have the keys", |_| ears[0].call.lock().unwrap().len() == 2);
    std::thread::sleep(Duration::from_secs(3));
    let heard = speak(&all[0], Kind::Voice, &others(0));
    assert!(heard[0] == 0 && heard[1] > 90, "{heard:?} of 100");
}

/// Dan is removed in the middle of the call, and on a slow line it takes a while until everyone has the new keys. The others
/// go on hearing each other all the same, and as soon as they know that he is out, nobody hears him and he hears nobody.
#[test]
fn someone_is_removed_while_everyone_talks() {
    goes_out_while_everyone_talks(true);
}

/// The same when he only leaves the call. Whoever made the new keys has to hear the others with the ones before until they
/// all have them, however long that takes.
#[test]
fn someone_leaves_while_everyone_talks() {
    goes_out_while_everyone_talks(false);
}

fn goes_out_while_everyone_talks(removed: bool) {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dan"].map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    let four = || ears.iter().all(|e| e.call.lock().unwrap().len() == 4);
    all[0].until("they all have the keys", |_| four());
    std::thread::sleep(Duration::from_secs(4));

    let devices = all.each_ref().map(device);
    let hold = |yes| devices.iter().for_each(|d| set_held(*d, yes));
    hold(true);
    let held = Instant::now();
    if removed {
        all[0].send(Cmd::Remove { room, who: vec![ids[3]], since: None });
        for p in &mut all[..3] {
            p.until("he is out", |p| p.rooms[&room].members.iter().all(|m| m.0 != ids[3]));
        }
    } else {
        all[3].send(Cmd::LeaveVoice);
        for p in &mut all[..3] {
            in_voice(p, room, "", &ids[..3]);
        }
    }
    std::thread::sleep(Duration::from_millis(100));
    // Everyone speaks at once, for as long as the keys took at worst.
    let speaks = || {
        let heard = |x: usize| {
            let to = [0, 1, 2, 3].into_iter().filter(|y| *y != x).map(|y| &ears[y]).collect::<Vec<_>>();
            speak(&all[x], Kind::Voice, &to)
        };
        std::thread::scope(|s| {
            let heard = &heard;
            [0, 1, 2, 3].map(|x| s.spawn(move || heard(x))).map(|t| t.join().unwrap())
        })
    };
    let well = |all: &[Vec<usize>; 4], when: &str| {
        let good = all[..3].iter().all(|h| h[..2].iter().all(|n| *n > 90) && h[2] == 0) && all[3] == [0, 0, 0];
        assert!(good, "{when}: {all:?} of 100");
    };
    // After a minute without the keys, they would go on in another way.
    for n in 0..7 {
        if n == 0 || held.elapsed() < Duration::from_secs(45) {
            well(&speaks(), &format!("without the keys, {n}"));
        }
    }
    hold(false);
    for n in 0..3 {
        well(&speaks(), &format!("when the keys come, {n}"));
    }
    all[0].until("they all have the new keys", |_| ears[..3].iter().all(|e| e.call.lock().unwrap().len() == 3));
}

/// Only those in the call are told the title of what is shown. The rest of the room sees what stands in its place.
#[test]
fn a_title_stays_in_the_call() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol"].map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let [mut alice, mut bob, mut carol] = all;
    let (a, b) = (alice.id(), bob.id());
    [&alice, &bob].iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "", &[a, b]);
    }
    let layers = vec![(960, 540, 30, 1500)];
    let (title, plain) = ("My secret plan".into(), "Window".into());
    alice.send(Cmd::Show(Some(Showing { title, plain, layers, ..Showing::default() })));
    bob.until("he sees the title", |p| titles(p, room) == ["My secret plan"]);
    carol.until("she sees that something is shown", |p| !titles(p, room).is_empty());
    assert_eq!(titles(&carol, room), ["Window"]);
    // Once she comes in, she is told, too.
    carol.send(Cmd::Watch { who: a, level: 0, plays: 0, on: true });
    carol.until("she sees the title", |p| titles(p, room) == ["My secret plan"]);
    // Outside again, she goes by what the room is told.
    carol.send(Cmd::Watch { who: a, level: 0, plays: 0, on: false });
    carol.until("she no longer sees it", |p| titles(p, room) == ["Window"]);
}

/// What is shown here, as someone sees it.
fn titles(p: &Pc, room: Hash) -> Vec<String> {
    let all = p.rooms[&room].voice.iter().flat_map(|(_, t)| t);
    all.filter_map(|t| t.shows.as_ref()).map(|s| s.title.clone()).collect()
}

/// Two in a room of this size are in a call and never get a link to each other. The others pass on what they say.
fn a_title_without_a_link(size: usize) {
    common::log();
    let mut all: Vec<Pc> = (0..size).map(|n| Pc::person(&format!("P{n}"))).collect();
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let (a, b) = (size - 2, size - 1);
    set_cut(device(&all[a]), device(&all[b]), true);
    let ids = [all[a].id(), all[b].id()];
    for n in [a, b] {
        all[n].send(Cmd::Voice { room, side: String::new() });
    }
    for p in &mut all {
        in_voice(p, room, "", &ids);
    }
    let layers = vec![(960, 540, 30, 1500)];
    // Something without a title comes last. Nothing may be left of the one before.
    for (title, plain) in [("My secret plan", "Window"), ("Another plan", "Window"), ("", "Screen")] {
        let (title, plain) = (title.to_owned(), plain.to_owned());
        let s = Showing { title: title.clone(), plain: plain.clone(), layers: layers.clone(), ..Showing::default() };
        all[a].send(Cmd::Show(Some(s)));
        let seen = if title.is_empty() { &plain } else { &title }.clone();
        all[b].until("they see the title", |p| titles(p, room) == [seen.as_str()]);
        for p in &mut all[..a] {
            p.until("they see that something is shown", |p| titles(p, room) == [plain.as_str()]);
        }
    }
    set_cut(device(&all[a]), device(&all[b]), false);
}

#[test]
fn a_title_that_others_pass_on() {
    a_title_without_a_link(3);
}

#[test]
fn a_title_in_a_big_room() {
    a_title_without_a_link(14);
}

/// A member who is in neither side can't rename one, so they can't draw people together by renaming a side they
/// have no part in. When someone who is in the side renames it, everyone in it moves together and is told.
#[test]
fn only_someone_in_a_side_may_rename_it() {
    common::log();
    let mut alice = Pc::person("Alice");
    let mut bob = Pc::person("Bob");
    let mut carol = Pc::person("Carol");
    let room = alice.make_room("Lounge");
    let link = alice.invite(room, false);
    bob.join(&link);
    carol.join(&link);
    let (a, b, c) = (alice.id(), bob.id(), carol.id());
    // Alice and Bob share one side; Carol stays in the main room.
    alice.send(Cmd::Voice { room, side: "Private".into() });
    bob.send(Cmd::Voice { room, side: "Private".into() });
    carol.send(Cmd::Voice { room, side: String::new() });
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Private", &[a, b]);
        in_voice(p, room, "", &[c]);
    }

    // Carol, in neither side, tries to rename Alice and Bob's side. It is ignored everywhere.
    carol.send(Cmd::RenameSide { room, side: "Private".into(), name: "Studio".into() });
    std::thread::sleep(Duration::from_secs(2));
    assert!(!alice.rest.iter().any(|e| matches!(e, Event::Moved { .. })), "an outsider's rename must not move anyone");
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Private", &[a, b]);
    }

    // Bob, who is in the side, renames it. Alice moves with him and is told who did it.
    bob.send(Cmd::RenameSide { room, side: "Private".into(), name: "Studio".into() });
    alice.hear("she learns the side was renamed", |e| {
        matches!(e, Event::Moved { by, side } if *by == b && side == "Studio").then_some(())
    });
    for p in [&mut alice, &mut bob, &mut carol] {
        in_voice(p, room, "Studio", &[a, b]);
    }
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
        p.rooms[&room]
            .voice
            .iter()
            .flat_map(|(_, t)| t)
            .any(|t| t.who == ids[x] && t.shows.is_some() && !t.far && !t.unfit)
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

/// Someone comes into a call that one member hosts. Those inside don't miss anything because of that, and whoever is new
/// hears them right away. For a moment a voice may come twice, straight and through the host, and has the same number then.
#[test]
fn into_a_crowd() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dave", "Erin"].map(Pc::person_in_crowd);
    let room = all[0].make_room("Hall");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    all[..4].iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids[..4]));
    settled(&all, &ears[..4]);
    let host = all.iter().position(|p| p.core.media().is_host()).unwrap();
    let from = (host + 1) % 4;
    let speaker = &all[from];
    let mut came = 0;
    for seq in 0..400u32 {
        if seq == 50 {
            all[4].send(Cmd::Voice { room, side: String::new() });
        }
        for (level, on) in speaker.core.media().wanted(Kind::Voice).into_iter().enumerate() {
            if on {
                speaker.core.media().send_sound(Kind::Voice, level as u8, seq, format!("sound {seq}").as_bytes());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        if came == 0 && !ears[4].sounds.lock().unwrap().is_empty() {
            came = seq;
        }
    }
    std::thread::sleep(Duration::from_millis(200));
    let d = device(speaker);
    for (i, e) in ears.iter().enumerate().filter(|(i, _)| *i != from) {
        let s = e.sounds.lock().unwrap();
        let heard = &s[&(d, Kind::Voice as u8)];
        assert!(heard.iter().all(|(n, b)| *b == format!("sound {n}").as_bytes()));
        let mut n: Vec<u32> = heard.iter().map(|(n, _)| *n).collect();
        n.sort_unstable();
        n.dedup();
        println!("{i} heard {} from {}, and {} twice", n.len(), n[0], heard.len() - n.len());
        let all = if i == 4 { 400 - came as usize } else { 400 };
        assert!(n.len() * 100 > all * 97, "{i} heard {} of {all}", n.len());
    }
    assert!((50..100).contains(&came), "the first sound came after {} ms", (came - 50) * 20);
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
    // For Carol, it is her own line. The others don't seem to have left, also once the links are given up.
    let lost = |p: &Pc| {
        let here = p.rooms[&room].voice.iter().flat_map(|(_, l)| l);
        here.filter(|t| t.quiet).count() == 2
            && ids[..2].iter().all(|w| matches!(p.people[w].reach, Reach::Lost | Reach::Not))
    };
    all[2].until("she reaches nobody", lost);
    all[..2].iter_mut().for_each(|p| in_voice(p, room, "", &ids[..2]));
    // What others said before counts for 65 seconds otherwise.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(70) {
        std::thread::sleep(Duration::from_millis(100));
        all[2].until("they are still there", lost);
    }
    [a, b].iter().for_each(|d| set_cut(*d, c, false));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    all[2].until("she hears them again", |p| p.rooms[&room].voice.iter().flat_map(|(_, l)| l).all(|t| !t.quiet));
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
    // They all joined at the same moment. Until their calls are one, not everyone has the keys that the pictures come with.
    let until = Instant::now() + Duration::from_secs(20);
    while ears.iter().enumerate().any(|(i, e)| i != 1 && e.frames.lock().unwrap().is_empty()) {
        assert!(Instant::now() < until, "someone sees nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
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
    // The pictures soon come with new keys. Whoever gets those later than the others sees nothing until then.
    let (start, seen) = (Instant::now(), |i: usize| ears[i].frames.lock().unwrap().len());
    while start.elapsed() < Duration::from_secs(1) || (0..7).any(|i| i != 1 && i != out && seen(i) <= 15) {
        assert!(!all.iter().any(|p| p.core.media().helped().contains(&devices[out])), "someone still passes it on");
        assert_eq!(seen(out), 0, "{} still sees it", all[out].name);
        let all: Vec<usize> = (0..7).map(seen).collect();
        assert!(start.elapsed() < Duration::from_secs(15), "it doesn't go on for everyone: {all:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    shows.join().unwrap();
    assert_eq!(seen(out), 0, "{} still sees it", all[out].name);
}

/// One of them passes the call on and is removed from the room, before they can hear of it themselves. The others share
/// another room with them, so the links stay. They go on without them at once.
#[test]
fn whoever_passes_it_on_is_removed() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dan"].map(Pc::person_in_crowd);
    let room = all[0].make_room("Hall");
    let other = all[0].make_room("Yard");
    for r in [room, other] {
        let link = all[0].invite(r, false);
        for p in &mut all[1..] {
            p.join(&link);
        }
    }
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    // The owner can't be removed, so one of the others has to be there first.
    all[1..].iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids[1..]));
    all[0].until("one of them passes it on", |_| ears[1..].iter().all(|e| e.call.lock().unwrap().len() == 3));
    all[0].send(Cmd::Voice { room, side: String::new() });
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
    settled(&all, &ears);
    // Now and then the owner takes over while they all come in. Once they are out for a moment, someone else does it.
    let media = all.each_ref().map(|p| p.core.media().clone());
    while media[0].is_host() {
        all[0].send(Cmd::LeaveVoice);
        all.iter_mut().for_each(|p| in_voice(p, room, "", &ids[1..]));
        all[0].until("someone else passes it on", |_| media[1..].iter().any(|m| m.is_host()));
        all[0].send(Cmd::Voice { room, side: String::new() });
        all.iter_mut().for_each(|p| in_voice(p, room, "", &ids));
        settled(&all, &ears);
    }
    let host = media.iter().position(|m| m.is_host()).unwrap();
    let devices = all.each_ref().map(device);
    let left: Vec<usize> = (0..4).filter(|i| *i != host).collect();
    left.iter().for_each(|i| set_silent(devices[*i], devices[host], true));
    all[0].send(Cmd::Remove { room, who: vec![ids[host]], since: None });
    for i in &left {
        all[*i].until("they are out", |p| p.rooms[&room].members.iter().all(|m| m.0 != ids[host]));
        let (media, known) = (all[*i].core.media().clone(), Instant::now());
        while media.speaks_to().contains(&devices[host]) {
            assert!(known.elapsed() < Duration::from_millis(300), "voices still go to them");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    all[0].until("they have new keys", |_| left.iter().all(|i| ears[*i].call.lock().unwrap().len() == 3));
    let heard = speak(&all[left[0]], Kind::Voice, &[&ears[left[1]], &ears[left[2]], &ears[host]]);
    assert!(heard[..2].iter().all(|n| *n > 90) && heard[2] == 0, "{heard:?} of 100");
}

/// Two people in a call have no line to each other, so someone in the room passes their voices on. Once that one is removed,
/// someone else does, even though the links to them stay because of another room.
#[test]
fn whoever_is_between_two_is_removed() {
    common::log();
    let mut all = ["Alice", "Bob", "Carol", "Dan"].map(Pc::person);
    let room = all[0].make_room("Hall");
    let other = all[0].make_room("Yard");
    for r in [room, other] {
        let link = all[0].invite(r, false);
        for p in &mut all[1..] {
            p.join(&link);
        }
    }
    let ids = all.each_ref().map(Pc::id);
    let devices = all.each_ref().map(device);
    let ears = all.each_ref().map(ear);
    set_cut(devices[0], devices[1], true);
    all[..2].iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    all.iter_mut().for_each(|p| in_voice(p, room, "", &ids[..2]));
    let by = |p: &Pc| (2..4).find(|i| p.core.media().speaks_to().contains(&devices[*i]));
    all[0].until("someone passes it on", |p| by(p).is_some());
    all[0].until("they hear each other", |_| ears[..2].iter().all(|e| e.call.lock().unwrap().len() == 2));
    let out = by(&all[0]).unwrap();
    // Their app doesn't say that it has no links in this room any more.
    (0..2).for_each(|i| set_silent(devices[i], devices[out], true));
    all[0].send(Cmd::Remove { room, who: vec![ids[out]], since: None });
    for p in &mut all[..2] {
        p.until("they are out", |p| p.rooms[&room].members.iter().all(|m| m.0 != ids[out]));
        let (media, known) = (p.core.media().clone(), Instant::now());
        while media.speaks_to().contains(&devices[out]) {
            assert!(known.elapsed() < Duration::from_millis(500), "voices still go to them");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    std::thread::sleep(Duration::from_secs(2));
    let heard = speak(&all[0], Kind::Voice, &[&ears[1]]);
    assert!(heard[0] > 90, "{heard:?} of 100");
    set_cut(devices[0], devices[1], false);
}
