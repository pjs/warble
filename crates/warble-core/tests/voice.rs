// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Pc;
use warble_core::api::{Notice, Showing};
use warble_core::media::{Frame, Kind, Sink};
use warble_core::{Cmd, Event};
use warble_crypto::Hash;

/// Remembers what was heard.
#[derive(Default)]
struct Ear {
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

    fn call(&self, _: &[Hash]) {}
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

fn in_voice(p: &mut Pc, room: Hash, side: &str, who: &[Hash]) {
    p.until("they are in voice", |p| {
        let v = &p.rooms[&room].voice;
        let here: Vec<Hash> = v.iter().filter(|(s, _)| s == side).flat_map(|(_, t)| t.iter().map(|t| t.who)).collect();
        who.iter().all(|w| here.contains(w)) && here.len() == who.len()
    });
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

    // Alice shows her screen, and only Bob watches.
    let layers = vec![(1920, 1080, 60, 8000), (960, 540, 30, 1500)];
    let s = Showing { title: "Editor".into(), quality: "1080p60".into(), sound: true, layers, ..Showing::default() };
    alice.send(Cmd::Show(Some(s.clone())));
    bob.until("he sees that she shows something", |p| {
        p.rooms[&room].voice.iter().flat_map(|(_, t)| t).any(|t| t.who == a && t.shows.as_ref() == Some(&s))
    });
    assert!(alice.core.media().watched().iter().all(|w| !w.0));
    bob.send(Cmd::Watch { who: a, level: 1, on: true });
    alice.until("he watches", |p| p.core.media().watched()[1].0);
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
    let (ea, eb) = (ear(&alice), ear(&bob));
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { who, on: true } if *who == a).then_some(()));
    bob.send(Cmd::PickUp { who: a, yes: true });
    bob.hear("he is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    std::thread::sleep(Duration::from_secs(2));
    assert!(speak(&alice, Kind::Voice, &[&eb])[0] > 90);
    assert!(speak(&bob, Kind::Voice, &[&ea])[0] > 90);
    alice.send(Cmd::LeaveVoice);
    bob.hear("it is over", |e| matches!(e, Event::InCall(None)).then_some(()));
    bob.until("the chat says how long it took", |p| {
        let call = |n: &Notice| matches!(n, Notice::Call { who, ms: Some(ms) } if *who == a && *ms > 3000);
        p.chats[&a].msgs.iter().any(|m| m.notice.as_ref().is_some_and(call))
    });

    // This time nobody answers.
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    bob.send(Cmd::PickUp { who: a, yes: false });
    alice.hear("he doesn't want to", |e| matches!(e, Event::Missed { out: true, .. }).then_some(()));

    // And this time she is blocked while it rings.
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
    bob.send(Cmd::Block { who: a, yes: true });
    bob.hear("it is quiet", |e| matches!(e, Event::Ringing { on: false, .. }).then_some(()));
}
