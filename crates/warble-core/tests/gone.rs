// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What happens to calls, streams and files when a computer goes off, a line is cut or someone is removed in the middle
//! of them.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Pc;
use warble_core::api::{Attach, Have, Reach, Showing, Talker};
use warble_core::media::{Frame, Kind, Sink};
use warble_core::{Cmd, Event};
use warble_crypto::Hash;
use warble_net::pretend::{set_cut, set_silent};
use warble_sync::log::FileKind;

/// Notes when something was heard, and from whom.
#[derive(Default)]
struct Ear {
    call: Mutex<usize>,
    heard: Mutex<Vec<(Instant, Hash)>>,
}

impl Sink for Ear {
    fn sound(&self, from: &Hash, _: Kind, _: u8, _: u32, _: &[u8]) {
        self.heard.lock().unwrap().push((Instant::now(), *from));
    }

    fn video(&self, _: &Hash, _: Frame) {}

    fn call(&self, who: &[Hash]) {
        *self.call.lock().unwrap() = who.len();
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

fn talks(p: &Pc, room: Hash, who: Hash) -> Option<&Talker> {
    p.rooms[&room].voice.iter().flat_map(|(_, t)| t).find(|t| t.who == who)
}

/// Everyone in one room, where each sees that the others are online.
fn together<const N: usize>(mut all: [Pc; N]) -> ([Pc; N], Hash) {
    common::log();
    let room = all[0].make_room("Lounge");
    // One that gives the history along works only once.
    let link = all[0].invite(room, N == 2);
    for p in &mut all[1..] {
        p.join(&link);
    }
    let ids = all.each_ref().map(Pc::id);
    for p in &mut all {
        p.until("everyone is there", |p| ids.iter().all(|w| *w == p.id() || p.people.get(w).is_some_and(|w| w.online)));
    }
    (all, room)
}

/// The power goes out at the other end of a call between two. Nobody says goodbye, and the call ends by itself.
#[test]
fn a_call_ends_when_the_other_computer_goes_off() {
    let ([mut alice, mut bob], _) = together(["Alice", "Bob"].map(Pc::person));
    let (a, b) = (alice.id(), bob.id());
    alice.send(Cmd::Call(b));
    bob.hear("it rings", |e| matches!(e, Event::Ringing { who, on: true } if *who == a).then_some(()));
    bob.send(Cmd::PickUp { who: a, yes: true });
    bob.hear("he is in", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    std::thread::sleep(Duration::from_secs(2));
    alice.see();
    alice.rest.clear();
    set_cut(device(&alice), device(&bob), true);
    alice.within(100, "it is over", |p| p.rest.iter().any(|e| matches!(e, Event::InCall(None))));
}

/// Nothing comes back from the other one in voice any more. Once they are out of the list, nothing says any more that there is a good
/// way to them, although the link isn't given up yet. The card of a call goes by that.
#[test]
fn nobody_is_reached_over_a_silent_line() {
    let ([mut alice, mut bob], room) = together(["Alice", "Bob"].map(Pc::person));
    let b = bob.id();
    for p in [&mut alice, &mut bob] {
        p.send(Cmd::Voice { room, side: String::new() });
    }
    let linked = |p: &Pc| matches!(p.people[&b].reach, Reach::Linked(..));
    alice.until("they are together", |p| talks(p, room, b).is_some() && linked(p));
    std::thread::sleep(Duration::from_secs(2));
    set_silent(device(&alice), device(&bob), true);
    // She reaches nobody in the call any more, so it may be her own line. He stays in the list as someone who is lost.
    alice.until("he is lost", |p| talks(p, room, b).is_some_and(|t| t.quiet) && !linked(p));
}

/// One member passes a large call on for the others, and their computer goes off. The others hear each other again after
/// a moment.
#[test]
fn whoever_passes_a_call_on_goes_off() {
    let (all, room) = together(["Alice", "Bob", "Carol", "Dave"].map(Pc::person_in_crowd));
    let ears = all.each_ref().map(ear);
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    let (start, mut since) = (Instant::now(), Instant::now());
    let hosts = || (0..4).filter(|i| all[*i].core.media().is_host()).collect::<Vec<_>>();
    while since.elapsed() < Duration::from_secs(3) {
        if hosts().len() != 1 || ears.iter().any(|e| *e.call.lock().unwrap() != 4) {
            assert!(start.elapsed() < Duration::from_secs(25), "{:?} pass it on", hosts());
            since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let host = hosts()[0];
    let rest: Vec<usize> = (0..4).filter(|i| *i != host).collect();
    let off = Instant::now();
    rest.iter().for_each(|i| set_cut(device(&all[host]), device(&all[*i]), true));
    for seq in 0..500u32 {
        for i in &rest {
            let m = all[*i].core.media();
            for (level, on) in m.wanted(Kind::Voice).into_iter().enumerate() {
                if on {
                    m.send_sound(Kind::Voice, level as u8, seq, b"a word");
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    for to in &rest {
        let heard = ears[*to].heard.lock().unwrap();
        for from in rest.iter().filter(|i| *i != to) {
            let d = device(&all[*from]);
            let times: Vec<_> = heard.iter().filter(|(at, w)| *w == d && *at > off).map(|(at, _)| *at - off).collect();
            let all = [Duration::ZERO].into_iter().chain(times.iter().copied()).collect::<Vec<_>>();
            let silent = all.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(Duration::MAX);
            eprintln!("{to} didn't hear {from} for {silent:.1?}");
            // It takes up to two seconds on a computer that has nothing else to do.
            assert!(silent < Duration::from_secs(5), "{to} didn't hear {from} for {silent:.1?}");
            assert!(times.last().is_some_and(|t| *t > Duration::from_secs(9)), "{to} hears {from} in the end");
        }
    }
}

/// The others see who is muted, and so they do in the next call, also after Warble was closed in between.
#[test]
fn everyone_sees_who_is_muted() {
    let ([alice, mut bob], room) = together(["Alice", "Bob"].map(Pc::person));
    let a = alice.id();
    let voice = |p: &Pc, on: bool| p.send(if on { Cmd::Voice { room, side: String::new() } } else { Cmd::LeaveVoice });
    let sees = |p: &mut Pc, mute: bool, deaf: bool| {
        p.until("he sees how she is", |p| talks(p, room, a).is_some_and(|t| (t.mute, t.deaf) == (mute, deaf)));
    };
    voice(&bob, true);
    alice.send(Cmd::Mute { mic: true, sound: false });
    voice(&alice, true);
    sees(&mut bob, true, false);
    alice.send(Cmd::Mute { mic: true, sound: true });
    sees(&mut bob, true, true);
    voice(&alice, false);
    bob.until("she is out of it", |p| talks(p, room, a).is_none());
    voice(&alice, true);
    sees(&mut bob, true, true);
    alice.send(Cmd::Mute { mic: false, sound: false });
    sees(&mut bob, false, false);
}

/// How loud someone is for this person, and whether they hear them at all, stays like that.
#[test]
fn how_loud_someone_is_stays_after_a_restart() {
    let ([alice, mut bob], _) = together(["Alice", "Bob"].map(Pc::person));
    let (who, d) = (alice.id(), device(&alice));
    // Asked again a few times, because the answer may have to wait for others who are at it.
    let is_at = |p: &Pc, gain: &str| {
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            format!("{:?}", p.core.media().gain(&d)).contains(gain)
        })
    };
    bob.send(Cmd::Volume { who, percent: 40 });
    bob.until("it is set", |p| p.people[&who].volume == 40);
    assert!(is_at(&bob, "0.4"));
    let mut bob = bob.again();
    bob.until("it still is", |p| p.people.get(&who).is_some_and(|w| w.volume == 40 && !w.hush));
    assert!(is_at(&bob, "0.4"));
    bob.send(Cmd::Hush { who, yes: true });
    bob.until("she is muted", |p| p.people[&who].hush);
    let mut bob = bob.again();
    bob.until("she still is", |p| p.people.get(&who).is_some_and(|w| w.volume == 40 && w.hush));
    assert!(is_at(&bob, "0.0"));
}

/// Whoever is removed while they watch a stream hears that they are out, and not that something went wrong as well.
#[test]
fn removed_while_watching() {
    let ([mut alice, mut bob], room) = together(["Alice", "Bob"].map(Pc::person));
    let (a, b) = (alice.id(), bob.id());
    alice.send(Cmd::Voice { room, side: String::new() });
    let layers = vec![(960, 540, 30, 1500)];
    alice.send(Cmd::Show(Some(Showing { title: "Editor".into(), layers, ..Showing::default() })));
    bob.until("something is shown", |p| talks(p, room, a).is_some_and(|t| t.shows.is_some()));
    let watch = || Cmd::Watch { who: a, level: 0, plays: 0, on: true };
    bob.send(watch());
    alice.until("he watches", |p| p.core.media().watched()[0].on);
    bob.see();
    bob.rest.clear();
    alice.send(Cmd::Remove { room, who: vec![b], since: None });
    bob.until("he is out", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
    // His window may only notice a moment later that the stream is gone.
    bob.send(watch());
    std::thread::sleep(Duration::from_secs(2));
    bob.see();
    let refused = |e: &Event| matches!(e, Event::Refused(_));
    assert!(!bob.rest.iter().any(refused));
    alice.until("nobody watches", |p| !p.core.media().watched()[0].on);
}

/// Bob gets a large file from Alice, and one of them closes Warble in the middle of it. When they are back, the rest is
/// added to what is there already.
fn close_halfway(sender: bool) {
    let ([mut alice, mut bob], room) = together(["Alice", "Bob"].map(Pc::person));
    let dir = common::folder("sent");
    std::fs::create_dir_all(&dir).unwrap();
    let data: Vec<u8> = (0..40_000_000u32).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
    let path = dir.join("film.bin");
    std::fs::write(&path, &data).unwrap();
    let a = Attach { path, name: "film.bin".into(), kind: FileKind::Other };
    alice.send(Cmd::Say { chat: room, text: "big".into(), re: None, files: vec![a], post: 0 });
    let have = |p: &Pc| Some(p.chats.get(&room)?.msgs.iter().find(|m| m.text == "big")?.files[0].1);
    bob.until("she has it", |p| have(p) == Some(Have::There));
    let file = bob.msg(room, "big").unwrap().files[0].0.id;
    // What has come of it, as it lies on the disk.
    let half = bob.dir.join("files").join(format!("{}.part", data_encoding::HEXLOWER.encode(&file)));
    let size = || half.metadata().map_or(0, |m| m.len());
    bob.send(Cmd::GetFile { chat: room, file });
    bob.until("some of it came", |_| size() > 5_000_000);
    let was;
    if sender {
        let (name, home) = alice.off();
        bob.until("it doesn't come any more", |p| !matches!(have(p), Some(Have::Coming(..))));
        was = size();
        alice = Pc::at(&name, home);
    } else {
        let (name, home) = bob.off();
        was = size();
        bob = Pc::at(&name, home);
    }
    assert!((5_000_000..data.len() as u64).contains(&was), "{was} bytes came");
    let least = std::cell::Cell::new(was);
    bob.within(90, "all of it is here", |p| {
        if let Ok(m) = half.metadata() {
            least.set(least.get().min(m.len()));
        }
        have(p) == Some(Have::Here)
    });
    // Only whole pieces count, so a little may come again.
    assert!(least.get() + 1_000_000 > was, "{was} bytes were there, and {} of them stayed", least.get());
    bob.send(Cmd::SaveFile { chat: room, file, to: dir.join("got.bin") });
    let to = bob.hear("it is saved", |e| match e {
        Event::File { id, saved: Some(p) } if *id == file => Some(p.clone()),
        _ => None,
    });
    assert!(std::fs::read(to).unwrap() == data);
    drop(alice);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_download_goes_on_after_its_sender_was_away() {
    close_halfway(true);
}

#[test]
fn a_download_goes_on_after_a_restart() {
    close_halfway(false);
}
