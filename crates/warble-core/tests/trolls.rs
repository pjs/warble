// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! People who behave badly with the normal app, and the people who run the room.

mod common;

use std::time::Duration;

use common::Pc;
use warble_core::api::{Notice, Opens, Pick};
use warble_core::{Cmd, Event};
use warble_crypto::Hash;
use warble_sync::members::Role;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn group<const N: usize>(names: [&str; N]) -> ([Pc; N], Hash) {
    common::log();
    let mut all = names.map(Pc::person);
    let room = all[0].make_room("Lounge");
    let plain = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.join(&plain);
    }
    let ids: Vec<_> = all.iter().map(Pc::id).collect();
    for p in &mut all {
        let me = p.id();
        p.until("everyone is here", |p| {
            ids.iter().all(|w| *w == me || p.people.get(w).is_some_and(|x| x.online && !x.name.is_empty()))
        });
    }
    (all, room)
}

fn told(p: &Pc) -> usize {
    p.rest.iter().filter(|e| matches!(e, Event::Told(_))).count()
}

fn said_by(p: &Pc, room: Hash, who: Hash) -> usize {
    p.chats[&room].msgs.iter().filter(|m| m.who == who && m.notice.is_none()).count()
}

/// A new name is something that someone says, too. Whoever blocked them doesn't see it.
#[test]
fn blocked_people_say_nothing_with_their_name() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
    let [ann, ben, cleo] = &mut all;
    let b = ben.id();
    ann.send(Cmd::Block { who: b, yes: true });
    ann.until("he is blocked", |p| p.people[&b].blocked);
    ben.send(Cmd::Nick { room, name: "Ann is ugly".into(), face: Pick::Same });
    let line = |p: &Pc| p.chats[&room].msgs.iter().any(|m| matches!(m.notice, Some(Notice::Named { .. })));
    cleo.until("there is a line", line);
    ann.until("the name is there", |p| p.rooms[&room].nicks.iter().any(|n| n.1 == "Ann is ugly"));
    pause(500);
    ann.see();
    assert!(!line(ann));
    ann.send(Cmd::Block { who: b, yes: false });
    ann.until("there is a line", line);
}

/// Ten strangers come with a leaked link. They go in one step with all they said, and the link is of no use any more.
#[test]
fn a_raid() {
    let (mut all, room) = group(["Ann", "Cleo"]);
    let [ann, cleo] = &mut all;
    let link = ann.invite(room, false);
    let mut bad: Vec<Pc> = (0..10).map(|i| Pc::person(&format!("Guest {i}"))).collect();
    bad.iter().for_each(|p| p.send(Cmd::Join { link: link.clone(), name: None }));
    for p in &mut bad {
        p.until("they are in", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
        (0..5).for_each(|i| p.say(room, &format!("raid {i}")));
    }
    let who: Vec<Hash> = bad.iter().map(Pc::id).collect();
    ann.until("they are noisy", |p| who.iter().all(|w| said_by(p, room, *w) > 0));
    ann.send(Cmd::Remove { room, who: who.clone(), since: Some(0) });
    for p in [&mut *ann, &mut *cleo] {
        p.until("two are left", |p| p.rooms[&room].members.len() == 2);
        p.until("nothing of it is left", |p| who.iter().all(|w| said_by(p, room, *w) == 0));
    }
    ann.say(room, "only us");
    cleo.reads(room, "only us");
    let new = Pc::person("Guest 10");
    new.send(Cmd::Join { link, name: None });
    pause(3000);
    for p in &mut bad {
        p.see();
        assert!(p.rooms[&room].out.is_some() && p.msg(room, "only us").is_none());
    }
    ann.see();
    assert!(ann.rooms[&room].members.len() == 2 && ann.rooms[&room].waiting.is_empty());
}

/// An owner offers the room to someone and leaves before they have said yes. They can still take it.
#[test]
fn offered_and_left() {
    #[derive(PartialEq)]
    enum Then {
        Accept,
        BackFirst,
        BackLater,
    }
    for then in [Then::Accept, Then::BackFirst, Then::BackLater] {
        let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
        let [ann, ben, cleo] = &mut all;
        let (a, b) = (ann.id(), ben.id());
        ann.send(Cmd::Words);
        let words = ann.hear("words", |e| if let Event::Words(w) = e { Some(w.join(" ")) } else { None });
        ann.send(Cmd::WordsSaved(Some(Opens::Passphrase("long enough pass".to_owned().into()))));
        ann.send(Cmd::HandOver { room, who: b, words: words.into() });
        ben.until("she offers it", |p| p.rooms[&room].offer == Some(a));
        ann.send(Cmd::LeaveRoom { room, delete: false });
        for p in [&mut *ben, &mut *cleo] {
            p.until("she left", |p| p.rooms[&room].members.len() == 2);
        }
        assert_eq!(ben.rooms[&room].offer, Some(a));
        let back = |ann: &mut Pc, ben: &mut Pc| {
            let link = ben.invite(room, false);
            ann.send(Cmd::Join { link, name: None });
            ann.until("she is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.out.is_none()));
        };
        if then == Then::BackFirst {
            back(ann, ben);
            ben.until("she owns it", |p| p.rooms[&room].members.contains(&(a, Role::Owner)));
        }
        ben.send(Cmd::TakeOver { room, yes: true });
        for p in [&mut *ben, &mut *cleo] {
            p.until("he owns it", |p| p.rooms[&room].members.contains(&(b, Role::Owner)));
        }
        if then == Then::BackLater {
            back(ann, ben);
        }
        let hers = match then {
            Then::Accept => None,
            Then::BackFirst => Some(Role::Admin),
            Then::BackLater => Some(Role::Member),
        };
        for p in [&mut *ben, &mut *cleo] {
            p.until("she is what she should be", |p| {
                p.rooms[&room].members.iter().find(|m| m.0 == a).map(|m| m.1) == hers
            });
            assert_eq!(p.rooms[&room].members.iter().filter(|m| m.1 == Role::Owner).count(), 1);
        }
        ben.send(Cmd::SetRole { room, who: cleo.id(), role: Role::Admin });
        cleo.until("he has a say", |p| p.rooms[&room].members.contains(&(p.id(), Role::Admin)));
    }
}
