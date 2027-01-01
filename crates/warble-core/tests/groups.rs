// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a group of friends does with Warble over an evening and over weeks. After each story, all copies are compared.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use common::{Pc, link};
use std::sync::Arc;

use warble_core::api::{Attach, Have, Joining, Notice, Opens, Pick, Reach, RoomSet, Showing, Tell};
use warble_core::{Cmd, Event};
use warble_crypto::Hash;
use warble_net::pretend::set_cut;
use warble_sync::log::FileKind;
use warble_sync::members::Role;

fn device(p: &Pc) -> Hash {
    p.me.as_ref().unwrap().device
}

/// What a room looks like to one of them, a line for each thing. Nothing in it may depend on who looks.
fn looks(p: &Pc, room: Hash) -> Vec<String> {
    let (Some(r), Some(c)) = (p.rooms.get(&room), p.chats.get(&room)) else { return vec!["no room".into()] };
    let s = &r.settings;
    let name = |h: &Hash| p.people.get(h).map_or(format!("{h:?}"), |x| x.name.clone());
    let mut members: Vec<_> = r.members.iter().map(|(w, role)| format!("member {w:?} {role:?}")).collect();
    members.sort();
    let mut nicks: Vec<_> = r.nicks.iter().map(|(w, n, i)| format!("nick {w:?} {n:?} {i:?}")).collect();
    nicks.sort();
    let mut emoji: Vec<_> = r.emoji.iter().map(|(n, f, by)| format!("emoji {n} {:?} {by:?}", f.id)).collect();
    emoji.sort();
    let mut invites: Vec<_> =
        r.invites.iter().map(|i| format!("invite {:?} by {:?} used {}", i.id, i.by, i.used)).collect();
    invites.sort();
    let mut all = vec![format!("settings {s:?}"), format!("ready {} out {:?}", r.ready, r.out)];
    all.extend(members.into_iter().chain(nicks).chain(emoji).chain(invites));
    for m in &c.msgs {
        let notice = match &m.notice {
            Some(Notice::Named { .. }) => continue,
            Some(Notice::Joined { who, by, open, .. }) => format!("joined {who:?} by {by:?} open {open}"),
            Some(Notice::Removed { who, by, cleared, .. }) => {
                let mut who = who.clone();
                who.sort();
                format!("removed {who:?} by {by:?} {cleared}")
            }
            Some(n) => format!("{n:?}"),
            None => String::new(),
        };
        let files: Vec<_> = m.files.iter().map(|(f, _)| (&f.name, f.size)).collect();
        let about = format!("edited {} re {:?} {files:?} {:?}", m.edited, m.re, m.reactions);
        all.push(format!("msg {:?} {} {:?} {notice} {about}", m.id, name(&m.who), m.text));
    }
    all
}

/// Waits until the room looks the same to all of them, and stays like that.
#[track_caller]
fn same(what: &str, all: &mut [&mut Pc], room: Hash) {
    let (start, mut since) = (Instant::now(), Instant::now());
    loop {
        all.iter_mut().for_each(|p| drop(p.see()));
        let views: Vec<_> = all.iter().map(|p| looks(p, room)).collect();
        if views.iter().any(|v| *v != views[0]) {
            since = Instant::now();
            if start.elapsed() > Duration::from_secs(25) {
                for (p, v) in all.iter().zip(&views).skip(1) {
                    let (a, b): (BTreeSet<_>, BTreeSet<_>) = (views[0].iter().collect(), v.iter().collect());
                    eprintln!("==== {what}: {} against {}", all[0].name, p.name);
                    a.difference(&b).for_each(|l| eprintln!("  - {l}"));
                    b.difference(&a).for_each(|l| eprintln!("  + {l}"));
                    if a == b && views[0] != *v {
                        eprintln!("  the same lines in another order");
                        views[0].iter().zip(v).filter(|(x, y)| x != y).for_each(|(x, y)| eprintln!("  {x}\n    {y}"));
                    }
                }
                panic!("{what}: the copies differ");
            }
        } else if since.elapsed() > Duration::from_secs(2) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A room with everyone in it who is named. The first one owns it.
fn group<const N: usize>(names: [&str; N]) -> ([Pc; N], Hash) {
    common::log();
    let mut all = names.map(Pc::person);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, true);
    let plain = all[0].invite(room, false);
    drop(link);
    for p in &mut all[1..] {
        p.join(&plain);
    }
    meet(&mut all);
    (all, room)
}

/// Waits until they are all online for each other.
#[track_caller]
fn meet(all: &mut [Pc]) {
    let ids: Vec<_> = all.iter().map(Pc::id).collect();
    for p in all {
        let me = p.id();
        p.until("everyone is here", |p| {
            ids.iter().all(|w| *w == me || p.people.get(w).is_some_and(|x| x.online && !x.name.is_empty()))
        });
    }
}

/// Nobody of one half hears the other half any more, or they do again.
fn split(a: &[&Pc], b: &[&Pc], yes: bool) {
    for x in a {
        for y in b {
            set_cut(device(x), device(y), yes);
        }
    }
}

/// Splits them and waits until no link between the two halves is left.
#[track_caller]
fn apart(a: &mut [&mut Pc], b: &mut [&mut Pc]) {
    for x in a.iter() {
        for y in b.iter() {
            set_cut(device(x), device(y), true);
        }
    }
    let ids = |l: &[&mut Pc]| l.iter().map(|p| p.id()).collect::<Vec<_>>();
    let (x, y) = (ids(a), ids(b));
    let gone = |p: &mut Pc, far: &[Hash]| {
        p.until("the others are gone", |p| far.iter().all(|w| !matches!(p.people[w].reach, Reach::Linked(..))));
    };
    a.iter_mut().for_each(|p| gone(p, &y));
    b.iter_mut().for_each(|p| gone(p, &x));
}

fn admin(all: &mut [Pc], room: Hash, i: usize) {
    let who = all[i].id();
    all[0].send(Cmd::SetRole { room, who, role: Role::Admin });
    for p in all {
        p.until("there is an admin", |p| p.rooms[&room].members.contains(&(who, Role::Admin)));
    }
}

fn file(p: &Pc, name: &str, text: &str) -> Attach {
    let path = p.dir.join(name);
    std::fs::write(&path, text).unwrap();
    Attach { path, name: name.into(), kind: FileKind::Other }
}

fn told(p: &Pc, chat: Hash) -> Vec<(String, bool)> {
    let of = |e: &Event| match e {
        Event::Told(t) if t.chat == chat => Some((t.text.clone(), t.at_you)),
        _ => None,
    };
    p.rest.iter().filter_map(of).collect()
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn refs(all: &mut [Pc]) -> Vec<&mut Pc> {
    all.iter_mut().collect()
}

// ---- stories ----

#[test]
fn an_evening() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov", "Eva", "Fay"]);
    let ids = all.each_ref().map(Pc::id);
    all[0].say(room, "who plays tonight?");
    let first = all[1].reads(room, "who plays tonight?").id;
    all[1].send(Cmd::Say { chat: room, text: "me, and @Cleo".into(), re: Some(first), files: vec![], post: 0 });
    all[2].reads(room, "me, and @Cleo");
    for p in &mut all {
        p.reads(room, "me, and @Cleo");
    }
    for (i, e) in [(1, "👍"), (2, "👍"), (3, "🎲"), (4, "👍")] {
        all[i].send(Cmd::React { chat: room, msg: first, emoji: e.into(), yes: true });
    }
    let map = file(&all[3], "map.txt", "a map");
    all[3].send(Cmd::Say { chat: room, text: "the map".into(), re: None, files: vec![map], post: 0 });
    all[4].reads(room, "the map");
    all[4].say(room, "nice mpa");
    let typo = all[5].reads(room, "nice mpa").id;
    all[4].send(Cmd::Edit { chat: room, msg: typo, text: "nice map".into() });
    all[5].send(Cmd::Nick { room, name: "Fee".into(), face: Pick::Preset("fox".into()) });
    all[0].send(Cmd::Room { room, what: RoomSet::Name("Game night".into()) });
    for (i, name) in [(0, "wave"), (2, "dice")] {
        let png = include_bytes!("../../../apps/desktop/assets/demo/camp.webp").to_vec();
        all[i].send(Cmd::AddEmoji { room, name: name.into(), png });
    }
    same("after chatting", &mut refs(&mut all), room);
    for (i, p) in all.iter().enumerate() {
        let c = &p.chats[&room];
        let others = c.msgs.iter().filter(|m| m.notice.is_none() && m.who != p.id()).count();
        assert_eq!(c.unread as usize, others, "{} has to read what the others wrote", p.name);
        assert_eq!(c.at, u32::from(i == 2 || i == 0), "{} was named or answered", p.name);
        let told = told(p, room);
        assert_eq!(told.len(), usize::from(i == 2 || i == 0), "{}: {told:?}", p.name);
    }
    // Eva leaves, Fay is removed, and both are asked to come back.
    all[4].send(Cmd::LeaveRoom { room, delete: false });
    all[0].send(Cmd::Remove { room, who: vec![ids[5]], since: None });
    for p in &mut all[..4] {
        p.until("four are left", |p| p.rooms[&room].members.len() == 4);
    }
    all[1].say(room, "only four of us");
    same("with four", &mut refs(&mut all[..4]), room);
    for p in &mut all[4..] {
        p.until("they are out", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
        assert!(p.msg(room, "only four of us").is_none());
    }
    for i in [4, 5] {
        let link = all[0].invite(room, true);
        all[i].send(Cmd::Join { link, name: None });
        if i == 5 {
            // Whoever was removed has to be let in.
            all[0].until("she asks", |p| !p.rooms[&room].waiting.is_empty());
            all[0].send(Cmd::LetIn { room, who: ids[i], yes: true });
        }
        all[i].until("they are in", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.out.is_none()));
        all[i].reads(room, "only four of us");
    }
    all[5].say(room, "back!");
    all.iter_mut().for_each(|p| drop(p.reads(room, "back!")));
    same("all six again", &mut refs(&mut all), room);
    let before = looks(&all[0], room);
    let unread: Vec<_> = all.iter().map(|p| p.chats[&room].unread).collect();
    let mut all = all.map(Pc::again);
    for p in &mut all {
        p.until("the room is there", |p| p.rooms.get(&room).is_some_and(|r| r.ready) && p.chats.contains_key(&room));
    }
    meet(&mut all);
    same("after a restart of everyone", &mut refs(&mut all), room);
    assert_eq!(looks(&all[0], room), before);
    assert_eq!(all.iter().map(|p| p.chats[&room].unread).collect::<Vec<_>>(), unread);
}

/// Two do something at the same moment, first while they are linked and then while the room is in two halves.
fn clash(what: &str, set: impl Fn(&mut [Pc; 4], Hash) -> Hash, act: impl Fn(&[Pc; 4], Hash, Hash)) {
    for apart in [false, true] {
        let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov"]);
        admin(&mut all, room, 1);
        admin(&mut all, room, 2);
        let m = set(&mut all, room);
        same("before", &mut refs(&mut all), room);
        if apart {
            let [a, b, c, d] = &mut all;
            self::apart(&mut [a, b], &mut [c, d]);
        }
        act(&all, room, m);
        pause(1500);
        if apart {
            split(&[&all[0], &all[1]], &[&all[2], &all[3]], false);
        }
        pause(1000);
        all.iter_mut().for_each(|p| drop(p.see()));
        let mut left: Vec<&mut Pc> =
            all.iter_mut().filter(|p| p.rooms.get(&room).is_some_and(|r| r.out.is_none())).collect();
        if apart {
            // It takes a while until they try each other again.
            let end = Instant::now() + Duration::from_secs(40);
            while Instant::now() < end {
                left.iter_mut().for_each(|p| drop(p.see()));
                let v: Vec<_> = left.iter().map(|p| looks(p, room)).collect();
                if v.iter().all(|x| *x == v[0]) {
                    break;
                }
                pause(100);
            }
            left.retain(|p| p.rooms.get(&room).is_some_and(|r| r.out.is_none()));
        }
        same(&format!("{what}, apart {apart}"), &mut left, room);
        let last = left.last().unwrap();
        last.say(room, "does it still work?");
        left.iter_mut().for_each(|p| drop(p.reads(room, "does it still work?")));
        same(&format!("{what}, apart {apart}, later"), &mut left, room);
    }
}

fn hello(all: &mut [Pc; 4], room: Hash) -> Hash {
    all[1].say(room, "hello");
    all.iter_mut().map(|p| p.reads(room, "hello").id).last().unwrap()
}

#[test]
fn edit_and_delete() {
    clash("edit and react and answer and delete", hello, |all, room, m| {
        all[2].send(Cmd::React { chat: room, msg: m, emoji: "👍".into(), yes: true });
        all[3].send(Cmd::Say { chat: room, text: "an answer".into(), re: Some(m), files: vec![], post: 0 });
        all[1].send(Cmd::Edit { chat: room, msg: m, text: "hullo".into() });
        all[1].send(Cmd::Delete { chat: room, msg: m });
    });
}

#[test]
fn all_react() {
    clash("all react", hello, |all, room, m| {
        for e in ["👍", "🎉", "👍"] {
            for (i, p) in all.iter().enumerate() {
                p.send(Cmd::React { chat: room, msg: m, emoji: e.into(), yes: i % 2 == 0 || e != "🎉" });
            }
        }
    });
}

#[test]
fn all_rename() {
    clash("all rename", hello, |all, room, _| {
        for (i, p) in all.iter().enumerate() {
            p.send(Cmd::Room { room, what: RoomSet::Name(format!("Name {i}")) });
            p.send(Cmd::Room { room, what: RoomSet::Icon(Pick::Preset(format!("icon{i}"))) });
            p.send(Cmd::Nick { room, name: "Same".into(), face: Pick::Same });
        }
    });
}

#[test]
fn owner_and_admin_remove() {
    clash("the owner removes an admin who removes someone", hello, |all, room, _| {
        all[2].send(Cmd::Remove { room, who: vec![all[3].id()], since: Some(0) });
        all[2].say(room, "I rule");
        all[0].send(Cmd::Remove { room, who: vec![all[2].id()], since: None });
        all[3].say(room, "what is going on?");
    });
}

#[test]
fn two_remove_one() {
    clash("two remove the same one", hello, |all, room, _| {
        all[1].send(Cmd::Remove { room, who: vec![all[3].id()], since: None });
        all[2].send(Cmd::Remove { room, who: vec![all[3].id()], since: Some(0) });
        all[3].say(room, "me?");
        all[3].send(Cmd::Nick { room, name: "Ghost".into(), face: Pick::Same });
    });
}

#[test]
fn promoted_and_removed() {
    clash("promoted and removed", hello, |all, room, _| {
        all[1].send(Cmd::SetRole { room, who: all[3].id(), role: Role::Admin });
        all[2].send(Cmd::Remove { room, who: vec![all[3].id()], since: None });
    });
}

#[test]
fn history_opens_for_two() {
    clash(
        "history is shared by two",
        |all, room| {
            all[0].send(Cmd::Room { room, what: RoomSet::History(false) });
            hello(all, room)
        },
        |all, room, _| {
            all[0].send(Cmd::Room { room, what: RoomSet::History(true) });
            for p in &all[..3] {
                p.send(Cmd::ShareHistory { room, who: all[3].id(), from: 0 });
            }
        },
    );
}

#[test]
fn rights_go_while_used() {
    clash("rights go while they are used", hello, |all, room, _| {
        all[0].send(Cmd::SetRole { room, who: all[2].id(), role: Role::Member });
        all[2].send(Cmd::Room { room, what: RoomSet::Name("Mine now".into()) });
        all[2].send(Cmd::Remove { room, who: vec![all[3].id()], since: Some(0) });
        all[2].send(Cmd::SetRole { room, who: all[3].id(), role: Role::Admin });
    });
}

#[test]
fn removed_while_leaving() {
    clash("removed while leaving and writing", hello, |all, room, _| {
        all[3].say(room, "I am off");
        all[3].send(Cmd::LeaveRoom { room, delete: false });
        all[1].send(Cmd::Remove { room, who: vec![all[3].id()], since: Some(0) });
        all[2].send(Cmd::Remove { room, who: vec![all[3].id()], since: None });
        all[0].say(room, "bye");
    });
}

#[test]
fn the_same_emoji() {
    clash("the same emoji", hello, |all, room, m| {
        for p in &all[..3] {
            let png = format!("picture of {}", p.name).into_bytes();
            p.send(Cmd::AddEmoji { room, name: "wave".into(), png });
        }
        all[1].send(Cmd::DeleteEmoji { room, name: "wave".into() });
        all[3].send(Cmd::React { chat: room, msg: m, emoji: ":wave:".into(), yes: true });
    });
}

/// Two come with two invites at the same moment, and only one place is left.
#[test]
fn the_last_place() {
    let (mut all, room) = group(["Ann", "Ben"]);
    all[0].send(Cmd::Room { room, what: RoomSet::Limit(3) });
    for p in &mut all {
        p.until("the limit is there", |p| p.rooms[&room].settings.limit == 3);
    }
    let links = [all[0].invite(room, false), all[1].invite(room, false)];
    let mut new = ["Cleo", "Dov"].map(Pc::person);
    for (p, l) in new.iter().zip(&links) {
        p.send(Cmd::Join { link: l.clone(), name: None });
    }
    pause(6000);
    for p in new.iter_mut().chain(&mut all) {
        p.see();
    }
    let [a, b] = &mut all;
    let mut ins: Vec<&mut Pc> =
        new.iter_mut().filter(|p| p.rooms.get(&room).is_some_and(|r| r.out.is_none() && r.ready)).collect();
    ins.push(a);
    ins.push(b);
    assert_eq!(ins.len(), 3);
    for p in &ins {
        assert_eq!(p.rooms[&room].members.len(), 3);
    }
}

/// Two admins decide differently about someone who waits.
#[test]
fn yes_and_no() {
    for apart in [false, true] {
        let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
        admin(&mut all, room, 1);
        admin(&mut all, room, 2);
        all[0].send(Cmd::Room { room, what: RoomSet::Approve(true) });
        let link = all[0].invite(room, false);
        let mut dov = Pc::person("Dov");
        dov.send(Cmd::Join { link, name: None });
        for p in &mut all {
            p.until("he asks", |p| p.rooms[&room].waiting.len() == 1);
        }
        if apart {
            let [a, b, c] = &mut all;
            self::apart(&mut [b], &mut [a, c]);
        }
        let who = dov.id();
        all[1].send(Cmd::LetIn { room, who, yes: true });
        all[2].send(Cmd::LetIn { room, who, yes: false });
        pause(2000);
        if apart {
            split(&[&all[1]], &[&all[2], &all[0]], false);
            pause(20000);
        }
        pause(3000);
        for p in all.iter_mut().chain([&mut dov]) {
            p.see();
        }
        let inside = all[0].rooms[&room].members.len() == 4;
        assert_eq!(dov.rooms.get(&room).is_some_and(|r| r.ready && r.out.is_none()), inside);
        let mut ins = refs(&mut all);
        if inside {
            ins.push(&mut dov);
        }
        for p in &ins {
            assert_eq!(p.rooms[&room].members.len(), 3 + usize::from(inside), "{}", p.name);
        }
        if !inside {
            same("without him", &mut ins, room);
        }
    }
}

/// Both devices of one person edit, delete and react at the same moment.
#[test]
fn two_devices_at_once() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
    let mut laptop = link(&mut all[0], "Laptop");
    laptop.until("it has it", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    for round in 0..3 {
        let text = format!("round {round}");
        all[0].say(room, &text);
        let m = laptop.reads(room, &text).id;
        all.iter_mut().for_each(|p| drop(p.reads(room, &text)));
        if round == 2 {
            split(&[&laptop], &all.iter().collect::<Vec<_>>(), true);
            pause(5000);
        }
        for (i, p) in [&all[0], &laptop].into_iter().enumerate() {
            p.send(Cmd::Edit { chat: room, msg: m, text: format!("{text} by {i}") });
            p.send(Cmd::React { chat: room, msg: m, emoji: "👍".into(), yes: i == 0 });
            p.send(Cmd::Nick { room, name: format!("Ann {round}{i}"), face: Pick::Same });
            p.send(Cmd::Notify { room, what: if i == 0 { Tell::All } else { Tell::Nothing } });
            p.send(Cmd::Status { text: format!("status {round}{i}"), until: None });
        }
        if round == 2 {
            pause(1500);
            split(&[&laptop], &all.iter().collect::<Vec<_>>(), false);
            let end = Instant::now() + Duration::from_secs(40);
            while looks(&laptop, room) != looks(&all[0], room) && Instant::now() < end {
                laptop.see();
                all[0].see();
                pause(100);
            }
        }
        let [a, b, c] = &mut all;
        same(&text, &mut [a, b, c, &mut laptop], room);
        // What only the two of them know takes its own way, so it may come later than what everyone sees.
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            all[0].see();
            laptop.see();
            let (x, y) = (&all[0].rooms[&room], &laptop.rooms[&room]);
            if (x.tell, x.muted) == (y.tell, y.muted) {
                break;
            }
            assert!(Instant::now() < end, "{text}: {:?} against {:?}", (x.tell, x.muted), (y.tell, y.muted));
            pause(50);
        }
    }
}

/// Someone joins while another one leaves and a third is removed, all at the same moment.
#[test]
fn coming_and_going_at_once() {
    for _ in 0..3 {
        let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov", "Eva"]);
        admin(&mut all, room, 1);
        let (c, d) = (all[2].id(), all[3].id());
        let l = all[1].invite(room, false);
        let fay = Pc::person("Fay");
        fay.send(Cmd::Join { link: l, name: None });
        all[2].send(Cmd::LeaveRoom { room, delete: false });
        all[1].send(Cmd::Remove { room, who: vec![all[3].id()], since: None });
        all[4].say(room, "busy here");
        all[0].send(Cmd::Room { room, what: RoomSet::Name("Busy".into()) });
        // A removal turns off every invite that the removed person knew. Whoever was faster, a new one works.
        let mut fay = fay;
        all[1].until("one left and one was removed", |p| {
            [&c, &d].iter().all(|w| p.rooms[&room].members.iter().all(|m| m.0 != **w))
        });
        pause(1000);
        fay.see();
        if !fay.rooms.contains_key(&room) {
            let l = all[1].invite(room, false);
            fay.send(Cmd::Join { link: l, name: None });
        }
        fay.until("she is in", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 4));
        fay.say(room, "hi all");
        let [a, b, c, d, e] = &mut all;
        for p in [&mut *a, &mut *b, &mut *e] {
            p.reads(room, "hi all");
        }
        same("those who stay", &mut [a, b, e], room);
        pause(500);
        for p in [c, d] {
            p.see();
            assert!(p.msg(room, "hi all").is_none(), "{} is out", p.name);
            assert!(p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
        }
    }
}

// ---- voice ----

#[derive(Default)]
struct Ear {
    heard: std::sync::Mutex<BTreeMap<Hash, usize>>,
    frames: std::sync::Mutex<usize>,
}

impl warble_core::media::Sink for Ear {
    fn sound(&self, from: &Hash, _: warble_core::media::Kind, _: u8, _: u32, _: &[u8]) {
        *self.heard.lock().unwrap().entry(*from).or_default() += 1;
    }

    fn video(&self, _: &Hash, _: warble_core::media::Frame) {
        *self.frames.lock().unwrap() += 1;
    }

    fn call(&self, _: &[Hash]) {}
}

fn ear(p: &Pc) -> Arc<Ear> {
    let e = Arc::new(Ear::default());
    p.core.media().listen(Some(e.clone()));
    e
}

/// All of them speak for a second. Returns whom each of them heard, by the number in the list.
fn speak(all: &[&Pc], ears: &[Arc<Ear>]) -> Vec<Vec<usize>> {
    use warble_core::media::Kind;
    ears.iter().for_each(|e| e.heard.lock().unwrap().clear());
    for seq in 0..50u32 {
        for p in all {
            for (level, on) in p.core.media().wanted(Kind::Voice).into_iter().enumerate() {
                if on {
                    p.core.media().send_sound(Kind::Voice, level as u8, seq, b"sound");
                }
            }
        }
        pause(20);
    }
    pause(200);
    let on: Vec<Hash> = all.iter().map(|p| device(p)).collect();
    let heard = |e: &Arc<Ear>| {
        let h = e.heard.lock().unwrap();
        (0..on.len()).filter(|i| h.get(&on[*i]).is_some_and(|n| *n > 40)).collect()
    };
    ears.iter().map(heard).collect()
}

fn voices(p: &Pc, room: Hash) -> Vec<String> {
    let mut all = vec![];
    for (side, who) in &p.rooms[&room].voice {
        for t in who {
            let shows = t.shows.as_ref().map(|s| &s.title);
            let mut w = t.watches.clone();
            w.sort();
            all.push(format!("{side:?} {:?} mute {} deaf {} {shows:?} {w:?} {}", t.who, t.mute, t.deaf, t.watching));
        }
    }
    all.sort();
    all
}

#[track_caller]
fn same_voice(what: &str, all: &mut [&mut Pc], room: Hash, n: usize) {
    let (start, mut since) = (Instant::now(), Instant::now());
    while since.elapsed() < Duration::from_millis(1500) {
        all.iter_mut().for_each(|p| drop(p.see()));
        let v: Vec<_> = all.iter().map(|p| voices(p, room)).collect();
        if v.iter().any(|x| *x != v[0] || x.len() != n) {
            since = Instant::now();
            if start.elapsed() > Duration::from_secs(25) {
                all.iter().zip(&v).for_each(|(p, v)| eprintln!("{}: {v:#?}", p.name));
                panic!("{what}: voice differs, or not {n} are in it");
            }
        }
        pause(50);
    }
}

/// An evening in voice: everyone talks, goes to side rooms, shows something, and some are removed or leave.
#[test]
fn an_evening_in_voice() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov", "Eva"]);
    admin(&mut all, room, 1);
    let ids = all.each_ref().map(Pc::id);
    let ears = all.each_ref().map(ear);
    let voice = |p: &Pc, side: &str| p.send(Cmd::Voice { room, side: side.into() });
    all.iter().for_each(|p| voice(p, ""));
    same_voice("all in", &mut refs(&mut all), room, 5);
    pause(1000);
    let everyone = |n: usize| (0..n).map(|i| (0..n).filter(|j| *j != i).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(speak(&all.iter().collect::<Vec<_>>(), &ears), everyone(5));

    // Two are moved by an admin at the same moment as one of them goes elsewhere by themselves, and a third mutes.
    all[1].send(Cmd::Move { room, who: ids[3], side: "Team".into() });
    all[1].send(Cmd::Move { room, who: ids[4], side: "Team".into() });
    voice(&all[3], "Else");
    all[2].send(Cmd::Mute { mic: true, sound: false });
    same_voice("moved", &mut refs(&mut all), room, 5);
    all.iter().for_each(|p| voice(p, "Team"));
    all[2].send(Cmd::Mute { mic: false, sound: false });
    same_voice("all in the team", &mut refs(&mut all), room, 5);
    pause(1000);
    assert_eq!(speak(&all.iter().collect::<Vec<_>>(), &ears), everyone(5));

    // All show something at once and watch each other.
    let layers = vec![(960, 540, 30, 1500)];
    for p in &all {
        p.send(Cmd::Show(Some(Showing {
            title: format!("by {}", p.name),
            layers: layers.clone(),
            ..Showing::default()
        })));
    }
    for p in &mut all {
        p.until("all show", |p| {
            p.rooms[&room].voice.iter().flat_map(|(_, t)| t).filter(|t| t.shows.is_some()).count() == 5
        });
    }
    for (i, p) in all.iter().enumerate() {
        for who in ids.iter().filter(|w| **w != ids[i]) {
            p.send(Cmd::Watch { who: *who, level: 0, plays: 0, on: true });
        }
    }
    same_voice("all watch all", &mut refs(&mut all), room, 5);
    for seq in 0..30 {
        for p in &all {
            p.core.media().send_video(&warble_core::media::Frame {
                level: 0,
                seq,
                key: seq == 0,
                codec: 0,
                size: (96, 54),
                at: seq * 33,
                data: vec![7; 3000],
            });
        }
        pause(33);
    }
    pause(500);
    let frames: Vec<usize> = ears.iter().map(|e| *e.frames.lock().unwrap()).collect();
    assert!(frames.iter().all(|n| *n > 90), "{frames:?}");

    // The owner removes one who shows something while another one leaves the room and a third stops showing.
    all[0].send(Cmd::Remove { room, who: vec![ids[4]], since: None });
    all[3].send(Cmd::LeaveRoom { room, delete: true });
    all[2].send(Cmd::Show(None));
    let [a, b, c, d, e] = &mut all;
    same_voice("three are left", &mut [a, b, c], room, 3);
    same("three are left", &mut [a, b, c], room);
    for p in [d, e] {
        p.until("they are out", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
        p.hear("out of voice", |e| matches!(e, Event::InCall(None)).then_some(()));
    }
    assert_eq!(speak(&all.iter().collect::<Vec<_>>(), &ears), [vec![1, 2], vec![0, 2], vec![0, 1], vec![], vec![]]);

    // One closes the app in the middle of it, the others hang up, and someone comes in at that very moment.
    let (ben, dir) = {
        let [_, b, ..] = all.each_mut();
        std::mem::replace(b, Pc::new("nobody")).off()
    };
    all[0].send(Cmd::LeaveVoice);
    let mut ben = Pc::at(&ben, dir);
    ben.until("he is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    all[2].send(Cmd::LeaveVoice);
    voice(&ben, "");
    let [a, _, c, ..] = &mut all;
    same_voice("only he", &mut [a, c, &mut ben], room, 1);
    voice(a, "");
    same_voice("two", &mut [a, c, &mut ben], room, 2);
}

/// Two call each other at the same moment, and a third one calls one of them meanwhile.
#[test]
fn calls_that_cross() {
    let (mut all, _) = group(["Ann", "Ben", "Cleo"]);
    let ids = all.each_ref().map(Pc::id);
    for round in 0..3 {
        all.iter_mut().for_each(|p| p.rest.clear());
        all[0].send(Cmd::Call(ids[1]));
        all[1].send(Cmd::Call(ids[0]));
        pause(4000);
        let ears = [ear(&all[0]), ear(&all[1])];
        assert_eq!(speak(&[&all[0], &all[1]], &ears), [vec![1], vec![0]], "round {round}: they hear each other");
        // Now a third one calls.
        all[2].send(Cmd::Call(ids[0]));
        all[0].hear("it rings", |e| matches!(e, Event::Ringing { who, on: true } if *who == ids[2]).then_some(()));
        all[0].send(Cmd::PickUp { who: ids[2], yes: false });
        all[2].hear("no", |e| matches!(e, Event::Missed { out: true, .. }).then_some(()));
        assert_eq!(speak(&[&all[0], &all[1]], &ears), [vec![1], vec![0]], "round {round}: they still do");
        // Both hang up at the same moment.
        all[0].send(Cmd::LeaveVoice);
        all[1].send(Cmd::LeaveVoice);
        pause(2500);
        let mut views = vec![];
        for (p, other) in all.iter_mut().zip([ids[1], ids[0]]) {
            p.see();
            let notices: Vec<_> =
                p.chats[&other].msgs.iter().filter_map(|m| m.notice.as_ref().map(|n| format!("{n:?}"))).collect();
            assert_eq!(p.chats[&other].unread, 0, "{} was in that call", p.name);
            views.push(notices);
        }
        assert_eq!(views[0], views[1]);
        assert_eq!(views[0].len(), round + 1, "one line for each call");
    }
}

/// Someone answers in the moment in which the caller hangs up.
#[test]
fn answering_while_it_ends() {
    let (mut all, _) = group(["Ann", "Ben"]);
    let ids = all.each_ref().map(Pc::id);
    for round in 0..6u64 {
        all.iter_mut().for_each(|p| p.rest.clear());
        all[0].send(Cmd::Call(ids[1]));
        all[1].hear("it rings", |e| matches!(e, Event::Ringing { on: true, .. }).then_some(()));
        all[1].send(Cmd::PickUp { who: ids[0], yes: true });
        pause(round * 15);
        all[0].send(Cmd::LeaveVoice);
        all[1].hear("he is out of it", |e| matches!(e, Event::InCall(None)).then_some(()));
        pause(1500);
        let mut views = vec![];
        for (p, other) in all.iter_mut().zip([ids[1], ids[0]]) {
            p.see();
            let c = &p.chats[&other];
            let n: Vec<_> = c.msgs.iter().filter_map(|m| m.notice.as_ref().map(|n| format!("{n:?}"))).collect();
            views.push(n);
        }
        assert_eq!(views[0], views[1]);
        assert_eq!(views[0].len(), round as usize + 1);
    }
}

// ---- people ----

/// What a blocked person writes in a room, and what they do there, doesn't reach whoever blocked them.
#[test]
fn blocked_in_a_room() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
    let [a, b, _] = all.each_ref().map(Pc::id);
    all[0].send(Cmd::Notify { room, what: Tell::All });
    all[0].send(Cmd::Block { who: b, yes: true });
    all[0].until("he is blocked", |p| p.people[&b].blocked);
    all[0].say(room, "hello");
    let m = all[1].reads(room, "hello").id;
    all[1].send(Cmd::React { chat: room, msg: m, emoji: "👎".into(), yes: true });
    all[1].send(Cmd::Say { chat: room, text: "@Ann you there?".into(), re: Some(m), files: vec![], post: 0 });
    all[1].send(Cmd::Call(a));
    let theirs = all[2].reads(room, "@Ann you there?").id;
    all[2].send(Cmd::Say { chat: room, text: "she can't hear you".into(), re: Some(theirs), files: vec![], post: 0 });
    all[0].reads(room, "she can't hear you");
    pause(2000);
    all[0].see();
    assert!(all[0].msg(room, "@Ann you there?").is_none());
    assert_eq!(all[0].chats[&room].unread, 1);
    assert_eq!(all[0].chats[&room].at, 0);
    assert_eq!(told(&all[0], room).len(), 1);
    assert!(all[0].msg(room, "hello").unwrap().reactions.is_empty());
    assert!(!all[0].rest.iter().any(|e| matches!(e, Event::Ringing { on: true, .. } | Event::Missed { .. })));
    all[0].send(Cmd::Search { text: "you there".into(), chat: None });
    let hits = all[0].hear("found", |e| if let Event::Found { hits, .. } = e { Some(hits.len()) } else { None });
    assert_eq!(hits, 0);
    all[1].send(Cmd::LeaveVoice);
    all[0].send(Cmd::Block { who: b, yes: false });
    all[0].reads(room, "@Ann you there?");
    same("nobody is blocked", &mut refs(&mut all), room);
}

/// Several rooms with some of the same people: nothing of one shows in another.
#[test]
fn rooms_stay_apart() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov"]);
    let ids = all.each_ref().map(Pc::id);
    let secret = all[1].make_room("Surprise party");
    let l = all[1].invite(secret, false);
    all[2].join(&l);
    all[1].send(Cmd::Nick { room: secret, name: "Planner".into(), face: Pick::Same });
    all[1].say(secret, "for Ann on Friday");
    all[2].reads(secret, "for Ann on Friday");
    let f = file(&all[1], "plan.txt", "cake");
    all[1].send(Cmd::Say { chat: secret, text: "the plan".into(), re: None, files: vec![f], post: 0 });
    all[2].reads(secret, "the plan");
    for p in [&all[1], &all[2]] {
        p.send(Cmd::Voice { room: secret, side: String::new() });
    }
    all[1].until("both", |p| p.rooms[&secret].voice.iter().map(|v| v.1.len()).sum::<usize>() == 2);
    all[1].say(ids[2], "just between us");
    all[2].reads(ids[1], "just between us");
    pause(2000);
    for i in [0, 3] {
        let p = &mut all[i];
        p.see();
        assert!(!p.rooms.contains_key(&secret) && p.chats.len() == 1, "{:?}", p.chats.keys());
        assert!(p.rooms[&room].voice.iter().all(|v| v.1.is_empty()), "nobody is in voice here");
        assert_eq!(p.people[&ids[1]].name, "Ben");
        p.send(Cmd::Search { text: "a".into(), chat: None });
        let hits = p.hear("found", |e| if let Event::Found { hits, .. } = e { Some(hits.len()) } else { None });
        assert_eq!(hits, 0);
    }
    // Someone else with the same rights elsewhere can't do anything here.
    let m = all[1].msg(secret, "for Ann on Friday").unwrap().id;
    all[0].send(Cmd::React { chat: secret, msg: m, emoji: "👀".into(), yes: true });
    all[0].send(Cmd::Delete { chat: secret, msg: m });
    all[0].say(secret, "found it");
    pause(1000);
    let [_, b, c, _] = &mut all;
    same("the secret room", &mut [b, c], secret);
    assert!(b.msg(secret, "found it").is_none());
    same("the other one", &mut refs(&mut all), room);
}

// ---- weeks ----

/// Ben is away for weeks. Meanwhile people come and go, and nearly everything about the room changes.
#[test]
fn weeks_away() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov"]);
    let b = all[1].id();
    for (i, t) in ["day one", "me too", "three"].into_iter().enumerate() {
        all[i].say(room, t);
    }
    let gone = all[3].reads(room, "three").id;
    let old = all[2].invite(room, false);
    same("day one", &mut refs(&mut all), room);
    all[1].send(Cmd::Look(Some(room)));
    all[1].until("he read it", |p| p.chats[&room].unread == 0);
    let [a, ben, c, d] = all;
    let (name, dir) = ben.off();
    let mut all = [a, c, d];
    let mut said = 0;
    let mut eva = None;
    for week in 0..5 {
        all.iter().for_each(|p| p.send(Cmd::Woke));
        for day in 0..30 {
            all[day % 3].say(room, &format!("week {week} no {day}"));
            said += 1;
        }
        all[2].reads(room, &format!("week {week} no 29"));
        // Everyone restarts once a week.
        all = all.map(Pc::again);
        for p in &mut all {
            p.until("the room is there", |p| {
                p.rooms.get(&room).is_some_and(|r| r.ready) && p.chats.contains_key(&room)
            });
        }
        meet(&mut all);
        match week {
            0 => all[0].send(Cmd::Room { room, what: RoomSet::Name("Renamed".into()) }),
            1 => {
                all[1].send(Cmd::Delete { chat: room, msg: gone });
                let mut p = Pc::person("Eva");
                p.send(Cmd::Join { link: old.clone(), name: None });
                let e = p.hear("the invite", |e| match e {
                    Event::Joining(_, j @ (Joining::In(_) | Joining::Expired | Joining::Off)) => Some(j.clone()),
                    _ => None,
                });
                if !matches!(e, Joining::In(_)) {
                    let l = all[0].invite(room, true);
                    p.join(&l);
                }
                p.say(room, "Eva is here");
                all[0].reads(room, "Eva is here");
                said += 1;
                eva = Some(p);
            }
            2 => all[0].send(Cmd::SetRole { room, who: all[1].id(), role: Role::Admin }),
            3 => {
                let who = all[2].id();
                all[0].send(Cmd::Remove { room, who: vec![who], since: None });
                all[2].until("out", |p| p.rooms.get(&room).is_none_or(|r| r.out.is_some()));
                let l = all[0].invite(room, true);
                all[2].send(Cmd::Join { link: l, name: None });
                all[0].until("asks", |p| !p.rooms[&room].waiting.is_empty());
                all[0].send(Cmd::LetIn { room, who, yes: true });
                all[2].until("back", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.out.is_none()));
            }
            _ => {}
        }
        pause(500);
    }
    all[0].say(room, "@Ben where are you?");
    let mut ben = Pc::at(&name, dir);
    ben.within(60, "he is back", |p| p.msg(room, "@Ben where are you?").is_some());
    ben.until("he has the room", |p| p.rooms[&room].settings.name == "Renamed" && p.rooms[&room].members.len() == 5);
    let mut eva = eva.unwrap();
    for p in all.iter_mut().chain([&mut ben, &mut eva]) {
        p.send(Cmd::Look(None));
        // All of them show the same part of it.
        p.send(Cmd::Newest(room));
        for _ in 0..3 {
            p.send(Cmd::Older(room));
        }
    }
    pause(1500);
    ben.until("all of it is new", |p| p.chats[&room].unread == said + 1);
    assert_eq!(ben.chats[&room].at, 1);
    let [a, c, d] = &mut all;
    same("after weeks", &mut [a, c, &mut ben], room);
    // Removed and back: the history is the same, too.
    same("after weeks, with the others", &mut [a, d, &mut ben], room);
    ben.say(room, "back from the sea");
    for p in [&mut *a, &mut *c, &mut *d, &mut eva] {
        assert_eq!(p.reads(room, "back from the sea").who, b);
    }
}

// ---- a new computer ----

fn words(p: &mut Pc) -> String {
    p.send(Cmd::Words);
    let w = p.hear("24 words", |e| if let Event::Words(w) = e { Some(w.join(" ")) } else { None });
    p.send(Cmd::WordsSaved(Some(Opens::Passphrase(common::secret("a long enough passphrase")))));
    w
}

/// Ann's computer breaks. She comes back on a new one with the words, and has the same rooms, chats, names and rights.
#[test]
fn a_new_computer() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
    let ids = all.each_ref().map(Pc::id);
    admin(&mut all, room, 1);
    let second = all[1].make_room("Second");
    let l = all[1].invite(second, false);
    all[0].join(&l);
    all[0].say(room, "from the old one");
    let m = all[2].reads(room, "from the old one").id;
    all[0].say(ids[2], "a direct one");
    all[2].reads(ids[0], "a direct one");
    let f = file(&all[0], "photo.txt", "a photo");
    all[0].send(Cmd::Say { chat: room, text: "a photo".into(), re: None, files: vec![f], post: 0 });
    all[1].until("it is there", |p| p.msg(room, "a photo").is_some_and(|m| m.files[0].1 == Have::Here));
    all[0].send(Cmd::Nick { room, name: "Annie".into(), face: Pick::Same });
    all[0].send(Cmd::Notify { room: second, what: Tell::Nothing });
    all[0].send(Cmd::Block { who: ids[1], yes: true });
    let w = words(&mut all[0]);
    // Friends get what this device knows at most every 30 seconds.
    pause(33_000);
    let [a, mut b, mut c] = all;
    drop(a);
    b.say(room, "where is she?");
    c.reads(room, "where is she?");
    let mut ann = Pc::new("New PC");
    ann.until("nobody is here", |p| p.fresh);
    ann.send(Cmd::Recover(common::secret(&w)));
    ann.until("it is her", |p| p.me.as_ref().is_some_and(|m| m.id == ids[0]));
    ann.send(Cmd::Join { link: b.invite(room, true), name: None });
    ann.until("the room is back", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    ann.within(60, "the second one, too", |p| p.rooms.get(&second).is_some_and(|r| r.ready));
    ann.within(60, "and the direct chat", |p| p.msg(ids[2], "a direct one").is_some());
    ann.until("she is the owner", |p| p.rooms[&room].members.contains(&(ids[0], Role::Owner)));
    ann.until("what she chose", |p| p.rooms[&second].muted && p.people.get(&ids[1]).is_some_and(|b| b.blocked));
    ann.send(Cmd::Block { who: ids[1], yes: false });
    ann.reads(room, "where is she?");
    ann.until("the photo is there", |p| p.msg(room, "a photo").is_some_and(|m| m.files[0].1 == Have::Here));
    same("on the new one", &mut [&mut ann, &mut b, &mut c], room);
    // What she wrote on the old one is still hers.
    ann.send(Cmd::Edit { chat: room, msg: m, text: "from the old one, edited".into() });
    c.reads(room, "from the old one, edited");
    ann.send(Cmd::Delete { chat: room, msg: m });
    c.until("gone", |p| p.msg(room, "from the old one, edited").is_none());
    ann.send(Cmd::Room { room, what: RoomSet::Name("Hers".into()) });
    same("she still has her rights", &mut [&mut ann, &mut b, &mut c], room);
}

fn owners(p: &Pc, room: Hash) -> Vec<Hash> {
    p.rooms[&room].members.iter().filter(|m| m.1 == Role::Owner).map(|m| m.0).collect()
}

/// The room changes hands while something else happens.
#[test]
fn handing_over_at_the_same_moment() {
    for (what, cut) in [("taken back", true), ("removed", false), ("leaves", false), ("two at once", true)] {
        let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov"]);
        admin(&mut all, room, 1);
        admin(&mut all, room, 2);
        let w = words(&mut all[0]);
        let (b, c) = (all[1].id(), all[2].id());
        all[0].send(Cmd::HandOver { room, who: b, words: common::secret(&w) });
        all[1].until("it is offered", |p| p.rooms[&room].offer.is_some());
        if cut {
            let [a, b, c, d] = &mut all;
            apart(&mut [a, c], &mut [b, d]);
        }
        all[1].send(Cmd::TakeOver { room, yes: true });
        match what {
            "taken back" => all[0].send(Cmd::TakeOver { room, yes: false }),
            "removed" => all[0].send(Cmd::Remove { room, who: vec![b], since: None }),
            "leaves" => all[0].send(Cmd::LeaveRoom { room, delete: false }),
            _ => all[0].send(Cmd::HandOver { room, who: c, words: common::secret(&w) }),
        }
        pause(2000);
        if cut {
            split(&[&all[0], &all[2]], &[&all[1], &all[3]], false);
            pause(20_000);
        }
        pause(2000);
        all.iter_mut().for_each(|p| drop(p.see()));
        let mut ins: Vec<&mut Pc> =
            all.iter_mut().filter(|p| p.rooms.get(&room).is_some_and(|r| r.out.is_none())).collect();
        let o: Vec<_> = ins.iter().map(|p| owners(p, room)).collect();
        same(&format!("{what}, cut {cut}"), &mut ins, room);
        assert!(o.iter().all(|x| x.len() <= 1));
        ins[0].say(room, "still works");
        ins.iter_mut().for_each(|p| drop(p.reads(room, "still works")));
    }
}

/// What newcomers see, and what they don't.
#[test]
fn newcomers_and_history() {
    let (mut all, room) = group(["Ann", "Ben"]);
    all[0].say(room, "the secret is 1234");
    all[1].say(room, "a harmless one");
    let secret = all[1].reads(room, "the secret is 1234").id;
    let harmless = all[0].reads(room, "a harmless one").id;
    let f = file(&all[0], "old.txt", "old");
    all[0].send(Cmd::Say { chat: room, text: "an old file".into(), re: None, files: vec![f], post: 0 });
    all[1].reads(room, "an old file");
    let l = all[0].invite(room, false);
    let mut cleo = Pc::person("Cleo");
    cleo.join(&l);
    // What is done to old messages afterwards.
    all[1].send(Cmd::Say { chat: room, text: "about that".into(), re: Some(secret), files: vec![], post: 0 });
    all[1].send(Cmd::React { chat: room, msg: secret, emoji: "👍".into(), yes: true });
    all[0].send(Cmd::Edit { chat: room, msg: secret, text: "the secret is 5678".into() });
    all[1].send(Cmd::Edit { chat: room, msg: harmless, text: "a harmless one, edited".into() });
    all[0].reads(room, "a harmless one, edited");
    cleo.reads(room, "about that");
    pause(2000);
    cleo.see();
    let texts: Vec<_> = cleo.chats[&room].msgs.iter().filter(|m| m.notice.is_none()).map(|m| m.text.clone()).collect();
    assert_eq!(texts, ["about that"]);
    assert_eq!(cleo.chats[&room].unread, 1);
    cleo.send(Cmd::Search { text: "secret".into(), chat: None });
    assert_eq!(cleo.hear("found", |e| if let Event::Found { hits, .. } = e { Some(hits.len()) } else { None }), 0);
    assert!(!cleo.rest.iter().any(|e| matches!(e, Event::Retold { .. })), "she hears what an old message says now");
    // Now she is shown everything.
    all[1].send(Cmd::ShareHistory { room, who: cleo.id(), from: 0 });
    cleo.reads(room, "the secret is 5678");
    let [a, b] = &mut all;
    same("with history", &mut [a, b, &mut cleo], room);
    cleo.until("the old file", |p| p.msg(room, "an old file").is_some_and(|m| m.files[0].1 == Have::Here));
}

/// Who is told about what, in rooms where they chose something else.
#[test]
fn who_is_told() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov"]);
    for (p, what) in all[1..].iter().zip([Tell::All, Tell::Mentions, Tell::Nothing]) {
        p.send(Cmd::Notify { room, what });
    }
    all[2].send(Cmd::Nick { room, name: "Kiki".into(), face: Pick::Same });
    all[2].say(room, "from Cleo");
    let m = all[0].reads(room, "from Cleo").id;
    all.iter_mut().for_each(|p| drop(p.reads(room, "from Cleo")));
    pause(500);
    all[0].say(room, "plain");
    all[0].say(room, "hi @everyone");
    all[0].say(room, "hey @kiki!");
    all[0].say(room, "hey @Cleo.");
    all[0].say(room, "mail me at x@cleo.com or @Cleopatra");
    all[0].send(Cmd::Say { chat: room, text: "an answer".into(), re: Some(m), files: vec![], post: 0 });
    let gone = "@everyone oops";
    all[0].say(room, gone);
    all.iter_mut().for_each(|p| drop(p.reads(room, gone)));
    let id = all[0].msg(room, gone).unwrap().id;
    all[0].send(Cmd::Delete { chat: room, msg: id });
    for p in &mut all {
        p.until("it is gone", |p| p.msg(room, gone).is_none());
    }
    pause(1000);
    all.iter_mut().for_each(|p| drop(p.see()));
    for p in &all[1..3] {
        assert!(p.rest.iter().any(|e| matches!(e, Event::Untold(l) if l.contains(&id))), "{} takes it back", p.name);
    }
    assert_eq!(told(&all[1], room).len(), 8);
    let c: Vec<_> = told(&all[2], room).into_iter().map(|t| t.0).collect();
    assert_eq!(c, ["hi @everyone", "hey @kiki!", "hey @Cleo.", "an answer", gone]);
    assert!(told(&all[3], room).is_empty());
    assert_eq!((all[2].chats[&room].unread, all[2].chats[&room].at), (6, 4));
    assert_eq!((all[3].chats[&room].unread, all[3].chats[&room].at), (7, 1));
}

/// Files that everyone wants at once, from someone who goes in the middle of it.
#[test]
fn files_while_people_go() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov", "Eva"]);
    let path = all[0].dir.join("film.bin");
    let data: Vec<u8> = (0..15_000_000u32).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect();
    std::fs::write(&path, &data).unwrap();
    let film = Attach { path, name: "film.bin".into(), kind: FileKind::Other };
    all[0].send(Cmd::Say { chat: room, text: "film".into(), re: None, files: vec![film], post: 0 });
    let have = |p: &Pc| p.msg(room, "film").map(|m| m.files[0].1);
    for p in &mut all[1..] {
        p.within(60, "she has it", |p| have(p).is_some());
        let id = p.msg(room, "film").unwrap().files[0].0.id;
        p.send(Cmd::GetFile { chat: room, file: id });
    }
    all[1].within(90, "one has all of it", |p| have(p) == Some(Have::Here));
    // The one who sent it is gone, and one of those who still load it is removed.
    let dov = all[3].id();
    let [a, mut b, mut c, mut d, mut e] = all;
    a.send(Cmd::Remove { room, who: vec![dov], since: None });
    b.until("Dov is out", |p| p.rooms[&room].members.len() == 4);
    let (name, dir) = a.off();
    for p in [&mut c, &mut e] {
        p.within(90, "it comes from another one", |p| have(p) == Some(Have::Here));
        let id = p.msg(room, "film").unwrap().files[0].0.id;
        let to = p.dir.join("saved.bin");
        p.send(Cmd::SaveFile { chat: room, file: id, to: to.clone() });
        p.hear("saved", |e| matches!(e, Event::File { saved: Some(_), .. }).then_some(()));
        assert!(std::fs::read(to).unwrap() == data);
    }
    d.see();
    // She deletes it when she is back, and everyone's copy goes.
    let mut a = Pc::at(&name, dir);
    let id = a.reads(room, "film").id;
    a.send(Cmd::Delete { chat: room, msg: id });
    for p in [&mut a, &mut b, &mut c, &mut e] {
        p.within(60, "gone", |p| p.msg(room, "film").is_none() && p.chats.contains_key(&room));
    }
    pause(1500);
    for p in [&a, &b, &c, &e] {
        let n = std::fs::read_dir(p.dir.join("files"))
            .map_or(0, |d| d.flatten().map(|f| f.metadata().map_or(0, |m| m.len())).sum::<u64>());
        assert!(n < 1_000_000, "{} still has {n} bytes", p.name);
    }
    same("after the film", &mut [&mut a, &mut b, &mut c, &mut e], room);
}

/// Six come in with one link at the same moment, while the room changes.
#[test]
fn six_join_at_once() {
    let (mut all, room) = group(["Ann", "Ben"]);
    let l = all[0].invite(room, false);
    let mut new = ["Cleo", "Dov", "Eva", "Fay", "Gil", "Hal"].map(Pc::person);
    for (i, p) in new.iter().enumerate() {
        p.send(Cmd::Join { link: l.clone(), name: (i % 2 == 0).then(|| format!("{} the guest", p.name)) });
        all[i % 2].say(room, &format!("number {i}"));
    }
    all[0].send(Cmd::Room { room, what: RoomSet::Name("Party".into()) });
    for p in &mut new {
        p.until("in", |p| p.rooms.get(&room).is_some_and(|r| r.ready && r.members.len() == 8));
        p.say(room, &format!("{} is here", p.name));
    }
    for p in all.iter_mut().chain(&mut new) {
        for n in ["Cleo", "Dov", "Eva", "Fay", "Gil", "Hal"] {
            p.reads(room, &format!("{n} is here"));
        }
    }
    // They don't all see what was said while they came in, but everything after that in the same order.
    let end = |p: &Pc| -> Vec<String> {
        p.chats[&room].msgs.iter().filter(|m| m.text.ends_with("is here")).map(|m| m.text.clone()).collect()
    };
    pause(1500);
    all.iter_mut().chain(&mut new).for_each(|p| drop(p.see()));
    let first = end(&all[0]);
    for p in all.iter().chain(&new) {
        assert_eq!(end(p), first, "{}", p.name);
        let nicks = p.rooms[&room].nicks.iter().filter(|n| n.1.ends_with("the guest")).count();
        assert_eq!(nicks, 3, "{} knows what they are called here", p.name);
        assert!(p.people.values().filter(|x| !x.name.is_empty()).count() >= 7, "{}", p.name);
    }
}

/// One device leaves a room while the other one writes in it, and while both are in voice.
#[test]
fn leaving_on_one_of_two_devices() {
    let (mut all, room) = group(["Ann", "Ben", "Cleo"]);
    let mut laptop = link(&mut all[1], "Laptop");
    laptop.until("it has it", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    laptop.send(Cmd::Voice { room, side: String::new() });
    laptop.hear("in voice", |e| matches!(e, Event::InCall(Some(_))).then_some(()));
    laptop.say(room, "one");
    all[1].send(Cmd::LeaveRoom { room, delete: true });
    laptop.say(room, "two");
    for p in [&mut laptop, &mut all[1]] {
        p.until("the room is gone", |p| !p.rooms.contains_key(&room));
    }
    laptop.hear("out of voice", |e| matches!(e, Event::InCall(None)).then_some(()));
    let [a, _, c] = &mut all;
    for p in [&mut *a, &mut *c] {
        p.until("two are left", |p| p.rooms[&room].members.len() == 2);
        p.until("nobody is in voice", |p| p.rooms[&room].voice.iter().all(|v| v.1.is_empty()));
    }
    same("without him", &mut [a, c], room);
}

/// Two friends who have never written to each other call each other at the same moment. Both come into the same call.
#[test]
fn a_first_call_from_both_sides() {
    for wait in [0, 0, 15] {
        let (mut all, _) = group(["Ann", "Ben"]);
        let ids = all.each_ref().map(Pc::id);
        let ears = [ear(&all[0]), ear(&all[1])];
        all[0].send(Cmd::Call(ids[1]));
        pause(wait);
        all[1].send(Cmd::Call(ids[0]));
        let start = Instant::now();
        while speak(&[&all[0], &all[1]], &ears) != [vec![1], vec![0]] {
            assert!(start.elapsed() < Duration::from_secs(15), "{wait} ms apart, they never hear each other");
        }
        // Longer than it takes until it would ring after all.
        pause(9000);
        assert_eq!(speak(&[&all[0], &all[1]], &ears), [vec![1], vec![0]]);
        for p in &mut all {
            p.see();
            let rings = |e: &Event| if let Event::Ringing { on, .. } = e { Some(*on) } else { None };
            assert_ne!(p.rest.iter().rev().find_map(rings), Some(true), "it still rings for {}", p.name);
            let over = |e: &Event| matches!(e, Event::InCall(None) | Event::Missed { .. });
            assert!(!p.rest.iter().any(over), "{} hears that a call is over", p.name);
        }
        all[0].send(Cmd::LeaveVoice);
        all[1].hear("it is over", |e| matches!(e, Event::InCall(None)).then_some(()));
        for (p, other) in all.iter_mut().zip([ids[1], ids[0]]) {
            let lines =
                |p: &Pc| -> Vec<Notice> { p.chats[&other].msgs.iter().filter_map(|m| m.notice.clone()).collect() };
            p.until("the chat says how long it was", |p| matches!(lines(p)[..], [Notice::Call { ms: Some(_), .. }]));
            assert_eq!(p.chats[&other].unread, 0);
        }
    }
}

// ---- many days ----

/// Numbers that look random and are the same for the same start.
struct Dice(u64);

impl Dice {
    fn to(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

enum Who {
    On(Box<Pc>),
    Off(String, std::path::PathBuf),
}

impl Who {
    fn pc(&mut self) -> Option<&mut Pc> {
        if let Who::On(p) = self { Some(p) } else { None }
    }
}

/// An invite, unless this person hears in this moment that they were removed themselves.
fn invited(p: &mut Pc, room: Hash, history: bool) -> Option<String> {
    p.rest.clear();
    p.send(Cmd::Invite { room, history });
    let link = |p: &Pc| {
        p.rest.iter().find_map(|e| match e {
            Event::InviteLink { room: r, link, .. } if *r == room => Some(link.clone()),
            _ => None,
        })
    };
    p.until("a link, or they are out", |p| link(p).is_some() || !is_in(p, room));
    link(p)
}

fn is_in(p: &Pc, room: Hash) -> bool {
    p.rooms.get(&room).is_some_and(|r| r.out.is_none() && r.ready)
}

/// What everyone sees who was there, from the moment on when the last of them came.
fn shared(p: &Pc, room: Hash, from: i64) -> Vec<String> {
    let r = &p.rooms[&room];
    let mut all = vec![format!("{:?}", r.settings)];
    let mut list: Vec<_> = r.members.iter().map(|m| format!("member {m:?}")).collect();
    list.extend(r.nicks.iter().filter(|n| r.members.iter().any(|m| m.0 == n.0)).map(|n| format!("nick {n:?}")));
    list.extend(r.emoji.iter().map(|e| format!("emoji {e:?}")));
    list.sort();
    all.extend(list);
    for m in p.chats[&room].msgs.iter().filter(|m| m.at > from && m.notice.is_none()) {
        let files: Vec<_> = m.files.iter().map(|f| &f.0.name).collect();
        all.push(format!(
            "msg {:?} {:?} {:?} {} {:?} {files:?} {:?}",
            m.id, m.who, m.text, m.edited, m.re, m.reactions
        ));
    }
    all
}

fn days(people: usize, days: usize, seed: u64) {
    common::log();
    let mut dice = Dice(seed);
    eprintln!("{people} people, {days} days, seed {seed}");
    let mut all: Vec<Who> = vec![];
    let mut first = Pc::person("P0");
    let room = first.make_room("Group");
    let l = first.invite(room, false);
    let mut ids = vec![first.id()];
    for i in 1..people {
        let mut p = Pc::person(&format!("P{i}"));
        p.join(&l);
        ids.push(p.id());
        all.push(Who::On(Box::new(p)));
    }
    // Two of them have a second device.
    for i in 0..2 {
        let old = if i == 0 { &mut first } else { all[0].pc().unwrap() };
        let mut p = link(old, &format!("P{i} laptop"));
        p.until("the room is there", |p| is_in(p, room));
        ids.push(p.id());
        all.push(Who::On(Box::new(p)));
    }
    all.insert(0, Who::On(Box::new(first)));
    // The ids are in the order of the list: the devices at its end belong to the first two.
    let n = all.len();
    let (mut said, mut done) = (0, BTreeMap::<&str, usize>::new());
    for day in 0..days {
        for _ in 0..5 {
            // Some go, some come back.
            for w in &mut all {
                match w {
                    Who::On(_) if dice.to(4) == 0 => {
                        let Who::On(p) = std::mem::replace(w, Who::Off(String::new(), Default::default())) else {
                            continue;
                        };
                        let (name, dir) = p.off();
                        *w = Who::Off(name, dir);
                    }
                    Who::Off(name, dir) if dice.to(2) == 0 => *w = Who::On(Box::new(Pc::at(name, dir.clone()))),
                    Who::On(p) => p.send(Cmd::Woke),
                    Who::Off(..) => {}
                }
            }
            pause(1500);
            all.iter_mut().filter_map(Who::pc).for_each(|p| drop(p.see()));
            // One who may is removing someone, and whoever is out asks to come back.
            if dice.to(3) == 0 {
                let (i, j) = (dice.to(n), ids[dice.to(people - 1) + 1]);
                if let Some(p) = all[i].pc().filter(|p| is_in(p, room) && p.id() != j) {
                    p.send(Cmd::Remove { room, who: vec![j], since: None });
                    *done.entry("removal").or_default() += 1;
                    pause(700);
                }
            }
            let out: Vec<usize> = (0..n)
                .filter(|i| {
                    all[*i].pc().is_some_and(|p| {
                        p.me.is_some() && !is_in(p, room) && p.rooms.get(&room).is_none_or(|r| r.out.is_some())
                    })
                })
                .collect();
            for i in out {
                let j = dice.to(n);
                let Some(p) = all[j].pc().filter(|p| is_in(p, room)) else { continue };
                let Some(l) = invited(p, room, dice.to(2) == 0) else { continue };
                all[i].pc().unwrap().send(Cmd::Join { link: l, name: None });
                *done.entry("coming back").or_default() += 1;
            }
            for _ in 0..people * 3 {
                let i = dice.to(n);
                let who = ids[dice.to(people)];
                let Some(p) = all[i].pc() else { continue };
                p.see();
                if !is_in(p, room) || !p.chats.contains_key(&room) {
                    continue;
                }
                let waiting: Vec<Hash> = p.rooms[&room].waiting.iter().map(|w| w.0).collect();
                for w in waiting {
                    p.send(Cmd::LetIn { room, who: w, yes: true });
                }
                let msgs: Vec<_> =
                    p.chats[&room].msgs.iter().rev().filter(|m| m.notice.is_none()).take(12).cloned().collect();
                let any = (!msgs.is_empty()).then(|| msgs[dice.to(msgs.len().max(1))].id);
                let own = msgs.iter().find(|m| m.who == p.id()).map(|m| m.id);
                let text = format!("day {day} no {said}");
                let what = match dice.to(40) {
                    0..14 => {
                        said += 1;
                        p.send(Cmd::Say { chat: room, text, re: None, files: vec![], post: 0 });
                        "message"
                    }
                    14..18 => {
                        said += 1;
                        p.send(Cmd::Say {
                            chat: room,
                            text: format!("@everyone {text}"),
                            re: any,
                            files: vec![],
                            post: 0,
                        });
                        "answer"
                    }
                    18..24 => {
                        let Some(msg) = any else { continue };
                        let emoji = ["👍", "🎉", "😂"][dice.to(3)].into();
                        p.send(Cmd::React { chat: room, msg, emoji, yes: dice.to(4) > 0 });
                        "reaction"
                    }
                    24..27 => {
                        let Some(msg) = own else { continue };
                        p.send(Cmd::Edit { chat: room, msg, text: format!("{text}, edited") });
                        "edit"
                    }
                    27 => {
                        let Some(msg) = own else { continue };
                        p.send(Cmd::Delete { chat: room, msg });
                        "delete"
                    }
                    28 => {
                        said += 1;
                        let f = file(p, &format!("{said}.txt"), &text);
                        p.send(Cmd::Say { chat: room, text, re: None, files: vec![f], post: 0 });
                        "file"
                    }
                    29 => {
                        p.send(Cmd::Nick { room, name: format!("{} {day}", p.name), face: Pick::Same });
                        "name"
                    }
                    30 => {
                        let what = match dice.to(4) {
                            0 => RoomSet::Name(format!("Group {day}")),
                            1 => RoomSet::Rate(64 + dice.to(64) as u32),
                            2 => RoomSet::Approve(dice.to(2) == 0),
                            _ => RoomSet::Icon(Pick::Preset(format!("icon{}", dice.to(5)))),
                        };
                        p.send(Cmd::Room { room, what });
                        "setting"
                    }
                    31 => {
                        p.send(Cmd::SetRole {
                            room,
                            who,
                            role: if dice.to(3) > 0 { Role::Admin } else { Role::Member },
                        });
                        "role"
                    }
                    32 => {
                        let name = format!("e{}", dice.to(4));
                        if dice.to(3) == 0 {
                            p.send(Cmd::DeleteEmoji { room, name });
                        } else {
                            p.send(Cmd::AddEmoji { room, name, png: text.into_bytes() });
                        }
                        "emoji"
                    }
                    33..35 => {
                        p.send(Cmd::Voice { room, side: ["", "", "Games"][dice.to(3)].into() });
                        "voice"
                    }
                    35 => {
                        p.send(Cmd::LeaveVoice);
                        "hanging up"
                    }
                    36 | 37 => {
                        if who == p.id() || !p.rooms[&room].members.iter().any(|m| m.0 == who) {
                            continue;
                        }
                        p.say(who, &format!("direct {text}"));
                        "direct message"
                    }
                    38 => {
                        p.send(Cmd::Look(Some(room)));
                        p.send(Cmd::Look(None));
                        "reading"
                    }
                    _ if dice.to(6) == 0 && p.id() != ids[0] => {
                        p.send(Cmd::LeaveRoom { room, delete: dice.to(2) == 0 });
                        "leaving"
                    }
                    _ => continue,
                };
                *done.entry(what).or_default() += 1;
                pause(dice.to(40) as u64);
            }
        }
        // In the evening everyone is there, and all copies are compared.
        for w in &mut all {
            if let Who::Off(name, dir) = w {
                *w = Who::On(Box::new(Pc::at(name, dir.clone())));
            }
        }
        for p in all.iter_mut().filter_map(Who::pc) {
            p.send(Cmd::LeaveVoice);
            p.send(Cmd::Newest(room));
            p.send(Cmd::Older(room));
            p.send(Cmd::Older(room));
        }
        let (start, mut since) = (Instant::now(), Instant::now());
        loop {
            all.iter_mut().filter_map(Who::pc).for_each(|p| drop(p.see()));
            let ins: Vec<&Pc> = all
                .iter_mut()
                .filter_map(Who::pc)
                .map(|p| &*p)
                .filter(|p| is_in(p, room) && p.chats.contains_key(&room))
                .collect();
            // Nobody has all of it on the screen, and who came back may not have what was said meanwhile.
            let from = ins
                .iter()
                .map(|p| p.rooms[&room].since.max(p.chats[&room].msgs.first().map_or(0, |m| m.at)))
                .max()
                .unwrap()
                + 1;
            let views: Vec<_> = ins.iter().map(|p| shared(p, room, from)).collect();
            let members = ins[0].rooms[&room].members.len();
            let here: BTreeSet<Hash> = ins.iter().map(|p| p.id()).collect();
            let quiet = ins.iter().all(|p| p.rooms[&room].voice.iter().all(|v| v.1.is_empty()));
            let (same, full) = (views.iter().all(|v| *v == views[0]), here.len() == members);
            if same && full && quiet {
                if since.elapsed() > Duration::from_secs(2) {
                    break;
                }
            } else {
                since = Instant::now();
                if start.elapsed() > Duration::from_secs(60) {
                    for (p, v) in ins.iter().zip(&views) {
                        let (a, b): (BTreeSet<_>, BTreeSet<_>) = (views[0].iter().collect(), v.iter().collect());
                        let more = if a == b && *v != views[0] { ", in another order" } else { "" };
                        eprintln!(
                            "==== {} against {}, {} members{more}, voice {:?}",
                            ins[0].name,
                            p.name,
                            p.rooms[&room].members.len(),
                            voices(p, room)
                        );
                        a.difference(&b).for_each(|l| eprintln!("  - {l}"));
                        b.difference(&a).for_each(|l| eprintln!("  + {l}"));
                    }
                    panic!("day {day}: same {same}, all members there {full}, nobody in voice {quiet}");
                }
            }
            pause(100);
        }
        // Everyone reads all of it, and nobody has anything new left in the morning.
        for p in all.iter_mut().filter_map(Who::pc).filter(|p| is_in(p, room)) {
            p.send(Cmd::Look(Some(room)));
            p.until("all of it is read", |p| p.chats[&room].unread == 0);
            p.send(Cmd::Look(None));
        }
    }
}

/// Five friends over a few days, with everything they do, and some of them always away.
#[test]
fn days_of_five() {
    days(5, 3, seed(1));
}

#[test]
#[ignore = "takes long"]
fn days_of_twelve() {
    days(12, 4, seed(2));
}

/// Another start gives other days.
fn seed(usual: u64) -> u64 {
    std::env::var("WARBLE_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(usual)
}

// ---- what a removal clears is the same for everyone ----

fn has(p: &mut Pc, room: Hash, text: &str) -> bool {
    p.see();
    p.msg(room, text).is_some()
}

/// Waits until everyone shows it or nobody does, as it has to be.
fn all_have(what: &str, all: &mut [&mut Pc], room: Hash, text: &str, yes: bool) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let v: Vec<_> = all.iter_mut().map(|p| (p.name.clone(), has(p, room, text))).collect();
        if v.iter().all(|x| x.1 == yes) {
            return;
        }
        assert!(Instant::now() < end, "{what}: {text:?} has to be there: {yes}, but {v:?}");
        pause(100);
    }
}

fn two_admins(text: &str) -> ([Pc; 4], Hash) {
    let (mut all, room) = group(["Ann", "Ben", "Cleo", "Dov"]);
    admin(&mut all, room, 1);
    admin(&mut all, room, 2);
    all[3].say(room, text);
    all.iter_mut().for_each(|p| drop(p.reads(room, text)));
    (all, room)
}

/// Two admins remove someone at the same moment, and one of them clears what they said. It is cleared for everyone.
#[test]
fn two_remove_and_one_clears() {
    for clears_first in [false, true] {
        let (mut all, room) = two_admins("spam");
        let who = vec![all[3].id()];
        let clear = Cmd::Remove { room, who: who.clone(), since: Some(0) };
        let plain = Cmd::Remove { room, who, since: None };
        if clears_first {
            all[1].send(clear);
            all[2].send(plain);
        } else {
            all[2].send(plain);
            all[1].send(clear);
        }
        pause(3000);
        let [a, b, c, _] = &mut all;
        all_have(&format!("clears first {clears_first}"), &mut [a, b, c], room, "spam", false);
    }
}

/// An admin wants to remove someone and clear what they said, but another one has just removed them. It is cleared all the
/// same.
#[test]
fn clears_what_someone_said_who_is_out_already() {
    let (mut all, room) = two_admins("spam");
    let who = all[3].id();
    all[2].send(Cmd::Remove { room, who: vec![who], since: None });
    for p in &mut all[..3] {
        p.until("he is out", |p| p.rooms[&room].members.len() == 3);
    }
    all[0].say(room, "no more of that");
    all[1].send(Cmd::Remove { room, who: vec![who], since: Some(0) });
    let [a, b, c, _] = &mut all;
    all_have("cleared later", &mut [a, b, c], room, "spam", false);
    all_have("cleared later", &mut [a, b, c], room, "no more of that", true);
}

/// The same while the room is in two halves, in both orders.
#[test]
fn two_remove_and_one_clears_apart() {
    for first in [1, 2] {
        let (mut all, room) = two_admins("spam");
        {
            let [a, b, c, d] = &mut all;
            apart(&mut [a, b], &mut [c, d]);
        }
        let who = all[3].id();
        for i in [first, 3 - first] {
            all[i].send(Cmd::Remove { room, who: vec![who], since: (i == 1).then_some(0) });
            pause(1500);
        }
        split(&[&all[0], &all[1]], &[&all[2], &all[3]], false);
        pause(15_000);
        let [a, b, c, _] = &mut all;
        all_have(&format!("{first} is first"), &mut [a, b, c], room, "spam", false);
    }
}

/// An admin removes someone with all they said, and the owner takes that admin's rights away before hearing of it. So
/// nobody was removed, and what they said is there for everyone again.
#[test]
fn what_was_cleared_for_nothing_comes_back() {
    let (mut all, room) = two_admins("holiday photos");
    {
        let [a, b, c, d] = &mut all;
        apart(&mut [a], &mut [b, c, d]);
    }
    let (c, d) = (all[2].id(), all[3].id());
    all[2].send(Cmd::Remove { room, who: vec![d], since: Some(0) });
    all[0].send(Cmd::SetRole { room, who: c, role: Role::Member });
    pause(3000);
    split(&[&all[0]], &[&all[1], &all[2], &all[3]], false);
    for p in &mut all {
        p.within(60, "nobody was removed", |p| {
            let m = &p.rooms[&room].members;
            m.len() == 4 && m.iter().any(|m| m.0 == c && m.1 == Role::Member)
        });
    }
    all_have("the removal came to nothing", &mut refs(&mut all), room, "holiday photos", true);
}
