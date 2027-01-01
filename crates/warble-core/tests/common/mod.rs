// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A few people with a PC each, all inside one test.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;
use warble_core::api::{ChatView, Joining, Linking, MeView, MsgView, PersonView, Pick, Reach, RequestView, RoomView};
use warble_core::bots::Tell;
use warble_core::{Cmd, Config, Core, Event, Machine};
use warble_crypto::Hash;
use zeroize::Zeroizing;

/// What `see` calls news about the time to someone and back.
pub const DELAY: &str = "the time to a person";

/// One PC, and what its window would show.
pub struct Pc {
    pub name: String,
    pub core: Core,
    events: UnboundedReceiver<Event>,
    pub dir: PathBuf,
    pub fresh: bool,
    pub stopped: bool,
    pub me: Option<MeView>,
    pub people: BTreeMap<Hash, PersonView>,
    pub rooms: BTreeMap<Hash, RoomView>,
    pub chats: BTreeMap<Hash, ChatView>,
    pub requests: Vec<RequestView>,
    /// How many new messages a chat showed at most.
    pub most_new: BTreeMap<Hash, u32>,
    /// Everything else, newest last.
    pub rest: Vec<Event>,
}

pub fn folder(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("warble-{}-{name}-{:x}", std::process::id(), rand()))
}

/// Copies a folder with everything in it. A database that is open has a file in which SQLite only keeps its locks and an
/// index. Windows lets nobody read that one meanwhile, and SQLite makes it anew.
pub fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        if f.file_name().to_string_lossy().ends_with("-shm") {
            continue;
        }
        let to = to.join(f.file_name());
        if f.file_type().unwrap().is_dir() {
            copy(&f.path(), &to);
        } else {
            std::fs::copy(f.path(), to).unwrap();
        }
    }
}

/// The key of a folder, which changes when its device is signed out.
pub fn key(dir: &Path) -> [u8; 32] {
    std::fs::read(dir.join("key")).map_or([7; 32], |k| k.try_into().unwrap())
}

pub fn config(dir: PathBuf, name: &str) -> Config {
    let place = dir.join("key");
    Config {
        bots: dir.join("bots-here"),
        key: key(&dir),
        new_key: Some(Arc::new(move || {
            let k = warble_crypto::random::<32>();
            std::fs::write(&place, k).ok().map(|()| k)
        })),
        dir,
        machine: Machine { name: format!("{name}'s PC"), system: "Linux".into() },
        outside: false,
        crowd: warble_core::CROWD,
        spare: warble_core::SPARE,
        port: 0,
        beside: false,
        program: None,
        first: None,
        build: "test".into(),
    }
}

impl Pc {
    pub fn new(name: &str) -> Self {
        Self::at(name, folder(name))
    }

    pub fn at(name: &str, dir: PathBuf) -> Self {
        Self::with(name, config(dir, name))
    }

    pub fn with(name: &str, c: Config) -> Self {
        let dir = c.dir.clone();
        let (core, events) = Core::start(c).expect("it starts");
        Self {
            name: name.into(),
            core,
            events,
            dir,
            fresh: false,
            stopped: false,
            me: None,
            people: BTreeMap::new(),
            rooms: BTreeMap::new(),
            chats: BTreeMap::new(),
            requests: vec![],
            most_new: BTreeMap::new(),
            rest: vec![],
        }
    }

    pub fn person(name: &str) -> Self {
        Self::new(name).set_up()
    }

    /// Someone for whom three people are already a crowd.
    pub fn person_in_crowd(name: &str) -> Self {
        Self::with(name, Config { crowd: 2, ..config(folder(name), name) }).set_up()
    }

    /// Someone whom other programs can find too.
    pub fn person_outside(name: &str) -> Self {
        Self::with(name, Config { outside: true, ..config(folder(name), name) }).set_up()
    }

    /// The same, back at another port, where nobody has seen them yet.
    pub fn moved(name: &str, dir: PathBuf) -> Self {
        let port = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
        Self::with(name, Config { outside: true, port, ..config(dir, name) })
    }

    pub fn set_up(mut self) -> Self {
        self.until("nobody is here", |p| p.fresh);
        self.send(Cmd::Finish { name: self.name.clone(), face: Pick::Letter });
        self.until("there is someone", |p| p.me.as_ref().is_some_and(|m| m.name == p.name));
        self
    }

    /// Closes the app and opens it again.
    pub fn again(mut self) -> Self {
        self.send(Cmd::Stop);
        self.until("it stops", |p| p.stopped);
        let (name, dir) = (self.name.clone(), std::mem::take(&mut self.dir));
        drop(self);
        Self::at(&name, dir)
    }

    /// Closes the app, and gives back where its things are.
    pub fn off(mut self) -> (String, PathBuf) {
        self.send(Cmd::Stop);
        self.until("it stops", |p| p.stopped);
        (self.name.clone(), std::mem::take(&mut self.dir))
    }

    pub fn send(&self, c: Cmd) {
        self.core.send(c);
    }

    pub fn id(&self) -> Hash {
        self.me.as_ref().expect("signed in").id
    }

    fn take(&mut self, e: Event) {
        match e {
            Event::Fresh => self.fresh = true,
            Event::Stopped => self.stopped = true,
            Event::Me(m) => self.me = Some(*m),
            Event::Person(p) => {
                self.people.insert(p.id, *p);
            }
            Event::Room(r) => {
                self.rooms.insert(r.id, *r);
            }
            Event::RoomGone(r) => {
                self.rooms.remove(&r);
            }
            Event::Chat(c) => {
                let most = self.most_new.entry(c.id).or_default();
                *most = c.unread.max(*most);
                self.chats.insert(c.id, *c);
            }
            Event::Requests(r) => self.requests = r,
            e => {
                if let Event::Refused(why) = &e {
                    eprintln!("{}: refused: {why}", self.name);
                }
                self.rest.push(e);
            }
        }
    }

    /// Whether only the time to them and back has changed. It does by itself on a busy computer.
    fn is_only_slower(&self, new: &PersonView) -> bool {
        let Some(old) = self.people.get(&new.id) else { return false };
        match (old.reach, new.reach) {
            (Reach::Linked(a, _), Reach::Linked(b, _)) => {
                a == b && PersonView { reach: old.reach, ..new.clone() } == *old
            }
            _ => false,
        }
    }

    /// Takes in what has happened, and says how much that was.
    pub fn see(&mut self) -> Vec<&'static str> {
        let mut all = vec![];
        while let Ok(e) = self.events.try_recv() {
            all.push(match &e {
                Event::Me(_) => "me",
                Event::Person(p) if self.is_only_slower(p) => DELAY,
                Event::Person(_) => "a person",
                Event::Room(_) => "a room",
                Event::Chat(_) => "a chat",
                Event::Requests(_) => "the requests",
                _ => "something else",
            });
            self.take(e);
        }
        all
    }

    #[track_caller]
    pub fn until(&mut self, what: &str, ok: impl Fn(&Self) -> bool) {
        self.within(30, what, ok);
    }

    #[track_caller]
    pub fn within(&mut self, secs: u64, what: &str, ok: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            self.see();
            if ok(self) {
                return;
            }
            if Instant::now() > end {
                self.print();
                panic!("{} waited in vain: {what}", self.name);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for one of the other events, and forgets everything before it.
    #[track_caller]
    pub fn hear<T>(&mut self, what: &str, f: impl Fn(&Event) -> Option<T>) -> T {
        self.until(what, |p| p.rest.iter().any(|e| f(e).is_some()));
        let i = self.rest.iter().position(|e| f(e).is_some()).expect("it was there a moment ago");
        let out = f(&self.rest[i]).expect("the same");
        self.rest.drain(..=i);
        out
    }

    pub fn print(&self) {
        eprintln!("---- {}", self.name);
        for e in &self.rest {
            match e {
                Event::Joining(_, j) => eprintln!("joining: {j:?}"),
                Event::Bots(Tell::Log(l)) => eprintln!("log: {l}"),
                _ => {}
            }
        }
        let bots = self.rest.iter().rev().find_map(|e| if let Event::Bots(Tell::List(l)) = e { Some(l) } else { None });
        for b in bots.into_iter().flatten() {
            eprintln!("bot {:?} on {} {:?}", b.name, b.on, b.broken);
            b.log.iter().for_each(|(_, l)| eprintln!("    {l}"));
        }
        for (id, r) in &self.rooms {
            let ready = if r.ready { "" } else { ", no keys" };
            eprintln!("room {id:?} {:?}{ready}: {} members, out {:?}", r.settings.name, r.members.len(), r.out);
            for (side, all) in &r.voice {
                let who: Vec<_> = all.iter().map(|t| (t.who, t.quiet, t.watching)).collect();
                eprintln!("    in voice {side:?}: {who:?}");
            }
        }
        for p in self.people.values() {
            eprintln!("person {:?} {:?} online {} {:?} asked {}", p.id, p.name, p.online, p.reach, p.asked);
        }
        for (id, c) in &self.chats {
            eprintln!("chat {id:?} unread {}", c.unread);
            for m in &c.msgs {
                eprintln!("    {:?} {:?} {:?} {:?}", m.who, m.text, m.wait, m.notice);
            }
        }
    }

    // ---- things people do ----

    pub fn make_room(&mut self, name: &str) -> Hash {
        self.send(Cmd::MakeRoom { name: name.into(), icon: Pick::Letter });
        self.until("the room is there", |p| p.rooms.values().any(|r| r.settings.name == name && r.ready));
        *self.rooms.iter().find(|(_, r)| r.settings.name == name).expect("it is there").0
    }

    pub fn invite(&mut self, room: Hash, history: bool) -> String {
        self.send(Cmd::Invite { room, history });
        self.hear("a link", |e| match e {
            Event::InviteLink { room: r, link, .. } if *r == room => Some(link.clone()),
            _ => None,
        })
    }

    pub fn join(&mut self, link: &str) -> Hash {
        self.send(Cmd::Join { link: link.into(), name: None });
        let id = self.hear("they are in", |e| match e {
            Event::Joining(_, Joining::In(id)) => Some(*id),
            _ => None,
        });
        self.until("the room has keys", |p| p.rooms.get(&id).is_some_and(|r| r.ready));
        id
    }

    pub fn say(&self, chat: Hash, text: &str) {
        self.send(Cmd::Say { chat, text: text.into(), re: None, files: vec![], post: 0 });
    }

    pub fn msg(&self, chat: Hash, text: &str) -> Option<&MsgView> {
        self.chats.get(&chat)?.msgs.iter().find(|m| m.text == text)
    }

    #[track_caller]
    pub fn reads(&mut self, chat: Hash, text: &str) -> MsgView {
        self.until(&format!("reads {text:?}"), |p| p.msg(chat, text).is_some());
        self.msg(chat, text).expect("it is there").clone()
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        self.core.close();
        if !self.dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Signs a new device in with the code that another one shows.
pub fn link(old: &mut Pc, name: &str) -> Pc {
    let mut new = Pc::new(name);
    new.until("nobody is here", |p| p.fresh);
    let all = old.me.as_ref().unwrap().devices.len() + 1;
    old.send(Cmd::LinkOther);
    let words = old.hear("a code", |e| match e {
        Event::Linking(Linking::Code { words, .. }) => Some(words.join(" ")),
        _ => None,
    });
    new.send(Cmd::LinkHere(words));
    let digits = new.hear("six digits", |e| match e {
        Event::Linking(Linking::Show(d)) => Some(d.clone()),
        _ => None,
    });
    old.hear("the other device is there", |e| matches!(e, Event::Linking(Linking::Digits)).then_some(()));
    old.send(Cmd::LinkDigits(digits));
    let its = format!("{name}'s PC");
    old.hear("it is linked", |e| matches!(e, Event::Linking(Linking::Done(n)) if *n == its).then_some(()));
    let id = old.id();
    new.until("it is the same person", |p| p.me.as_ref().is_some_and(|m| m.id == id && m.devices.len() == all));
    // Only a person's own devices know what each of them is called.
    for p in [&mut new, old] {
        p.until("each has its name", |p| {
            let l = &p.me.as_ref().unwrap().devices;
            l.iter().all(|d| d.name.ends_with("'s PC") && d.system == "Linux") && l.iter().any(|d| d.name == its)
        });
    }
    new
}

pub fn rand() -> u64 {
    u64::from_le_bytes(warble_crypto::random())
}

pub fn secret(s: &str) -> Zeroizing<String> {
    Zeroizing::new(s.to_owned())
}

/// Shows what the cores write to their logs, if asked for with `WARBLE_LOG`. On GitHub it is always there for a test that
/// failed, since some only do so once in a long while.
pub fn log() {
    let usual = || std::env::var("CI").map(|_| "warble_core=debug,warble_net=debug".into());
    if let Ok(f) = std::env::var("WARBLE_LOG").or_else(|_| usual()) {
        let _ = tracing_subscriber::fmt().with_env_filter(f).with_test_writer().try_init();
    }
}
