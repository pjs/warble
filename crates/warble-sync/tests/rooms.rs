// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Rooms on several simulated PCs that come and go. There is no network here: a list of links says who can reach whom,
//! and messages take a moment to arrive.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use warble_crypto::hybrid::{Key, Seed, Single, Use};
use warble_crypto::identity::{Master, Person};
use warble_crypto::mls::MemberKey;
use warble_crypto::{Hash, pack, random, unpack};
use warble_sync::cards::{DeviceCard, DeviceGone, Signed};
use warble_sync::log::{Moment, Named, Profile, What};
use warble_sync::members::{
    Act, Change, Icon, InviteCard, Joining, Kind, Last, Role, Setting, SignedChange, joining, resetting,
};
use warble_sync::room::{self, Cx, Event, Me, Msg, Out, Package, Room, RoomError, To};
use warble_sync::store::{CHECKED, Store};
use warble_sync::tree::{self, Tree};

const START: i64 = 1_800_000_000_000;

struct Pc {
    name: &'static str,
    me: Me,
    master: Master,
    store: Store,
    room: Option<Room>,
    events: Vec<Event>,
    /// How far its clock is ahead.
    off: i64,
}

fn device(master: &Master, person: &Person) -> Me {
    let key = Key::from_seed(&Seed::new());
    let card = DeviceCard::new(person.id(), key.public().clone(), &random(), vec![], START);
    let card = Signed::new(&Key::from_seed(&master.identity()), Use::Device, card);
    let device = card.what.id();
    Me { id: person.id(), device, member: MemberKey::new(device, &key), key, card, person: person.clone() }
}

impl Pc {
    fn new(name: &'static str) -> Self {
        let master = Master::new();
        let person = master.person();
        let me = device(&master, &person);
        Self { name, me, master, store: Store::in_memory().unwrap(), room: None, events: vec![], off: 0 }
    }

    /// Another PC of the same person.
    fn other(&self, name: &'static str) -> Self {
        let me = device(&self.master, &self.me.person);
        Self {
            name,
            me,
            master: self.master.clone(),
            store: Store::in_memory().unwrap(),
            room: None,
            events: vec![],
            off: 0,
        }
    }
}

struct World {
    now: i64,
    pcs: Vec<Pc>,
    links: BTreeSet<(usize, usize)>,
    wire: VecDeque<(i64, usize, usize, Msg)>,
    sent: usize,
    /// How many member changes were sent, however many went in one message.
    changes: usize,
    /// Links are slow, each in its own way, which changes with this number.
    slow: usize,
    /// How many bytes a second leave each PC, as through a public relay, or 0 for as many as there are.
    rate: usize,
    /// Until when each PC still sends what it has to.
    busy: Vec<i64>,
    /// How much of each kind was sent.
    bytes: BTreeMap<String, (usize, usize)>,
    /// How many messages and bytes went out of each PC in each second.
    loads: BTreeMap<(usize, i64), [usize; 2]>,
    /// What happens to the welcomes that one PC gets.
    welcomes: Option<(usize, Welcomes)>,
    /// Its links stay up, but it does nothing.
    hung: Option<usize>,
    /// They have the first version, which knows neither links that begin with a mark nor a hash of the last messages. It
    /// doesn't hand things on either.
    old: Vec<usize>,
    /// They keep for themselves what they were to hand on.
    lazy: Vec<usize>,
    /// This one can't read changes that say [`NEW`], as if they were of a kind that it doesn't know.
    cuts: Option<usize>,
}

const NEW: u16 = 999;

#[derive(Clone, Copy)]
enum Welcomes {
    /// It has a version of Warble that reads the member list in another way.
    ReadApart,
    Lost,
}

impl World {
    /// A room made by the first, with everyone else let in and all links up.
    fn room(names: &[&'static str]) -> Self {
        let pcs = names.iter().map(|n| Pc::new(n)).collect();
        let mut w = Self {
            now: START,
            pcs,
            links: BTreeSet::new(),
            wire: VecDeque::new(),
            sent: 0,
            changes: 0,
            slow: 0,
            rate: 0,
            busy: vec![],
            bytes: BTreeMap::new(),
            loads: BTreeMap::new(),
            welcomes: None,
            hung: None,
            old: vec![],
            lazy: vec![],
            cuts: None,
        };
        let p = &mut w.pcs[0];
        p.room = Some(Room::create(Cx { store: &p.store, me: &p.me, now: START, tick: START }, Kind::Room).unwrap());
        for i in 1..names.len() {
            w.join(i, 0);
            for j in 0..i {
                w.connect(i, j);
            }
            w.run(1500);
        }
        w.agree(&(0..names.len()).collect::<Vec<_>>());
        w
    }

    fn with<T>(&mut self, i: usize, f: impl FnOnce(&mut Room, Cx) -> T) -> T {
        let p = &mut self.pcs[i];
        let cx = Cx { store: &p.store, me: &p.me, now: self.now + p.off, tick: self.now };
        let r = f(p.room.as_mut().unwrap(), cx);
        self.gather(i);
        r
    }

    fn gather(&mut self, i: usize) {
        let out = self.pcs[i].room.as_mut().map(Room::take).unwrap_or_default();
        for o in out {
            match o {
                Out::Event(e) => self.pcs[i].events.push(e),
                Out::Ahead(to, mut m) => {
                    let Some(j) = (0..self.pcs.len()).find(|j| self.pcs[*j].me.device == to) else { continue };
                    self.cut_new(j, &mut m);
                    if self.linked(i, j) {
                        let takes = (warble_crypto::pack(&m).len() * 1000).checked_div(self.rate).unwrap_or(0);
                        let at = self.now + 20 + takes as i64;
                        let place = self.wire.partition_point(|m| m.0 <= at);
                        self.wire.insert(place, (at, i, j, m));
                    }
                }
                Out::Send(to, m) => {
                    let to: Vec<usize> = match to {
                        To::One(d) => (0..self.pcs.len()).filter(|j| self.pcs[*j].me.device == d).collect(),
                        To::All => (0..self.pcs.len()).filter(|j| self.linked(i, *j)).collect(),
                    };
                    for j in to {
                        if !self.linked(i, j) {
                            continue;
                        }
                        self.sent += 1;
                        if let Msg::Changes(c) = &m {
                            self.changes += c.list.len();
                        }
                        // Everything crosses the wire as bytes, as it would for real.
                        let b = warble_crypto::pack(&m);
                        let load = self.loads.entry((i, self.now / 1000)).or_default();
                        *load = [load[0] + 1, load[1] + b.len()];
                        let mut m = warble_crypto::unpack(&b).unwrap();
                        self.cut_new(j, &mut m);
                        if let (Msg::Welcome { line, .. }, Some((_, how))) =
                            (&mut m, self.welcomes.filter(|w| w.0 == j))
                        {
                            match how {
                                Welcomes::ReadApart => line[0].1 = vec![self.pcs[i].room.as_ref().unwrap().id],
                                Welcomes::Lost => continue,
                            }
                        }
                        if let (Msg::Pass { to, .. }, true) = (&mut m, self.lazy.contains(&j)) {
                            to.clear();
                        }
                        if self.old.contains(&i) || self.old.contains(&j) {
                            match &mut m {
                                Msg::Pass { .. } => panic!("the first version doesn't know that"),
                                Msg::Welcome { to, .. } => assert_ne!(*to, Hash::ZERO, "nor who that is for"),
                                Msg::Hello(h) => {
                                    assert_ne!(h.links.first(), Some(&Hash::ZERO), "only what changed");
                                    h.links.retain(|d| *d != Hash([1; 48]) && *d != Hash([2; 48]));
                                }
                                Msg::History { bytes, .. } => {
                                    let k = self.pcs[i].room.as_ref().unwrap().secret("warble history").unwrap();
                                    let h = warble_crypto::seal::open(&k, &self.pcs[j].me.device.0, bytes).unwrap();
                                    assert!(h[0] < 4, "a message that the first version doesn't know");
                                }
                                _ => {}
                            }
                        }
                        let lag = if self.slow > 0 { (i * 31 + j * 17 + i * j * self.slow) * 97 % 400 } else { 0 };
                        let mut at = self.now + 20 + lag as i64;
                        if let Some(takes) = (b.len() * 1000).checked_div(self.rate) {
                            self.busy.resize(self.pcs.len(), 0);
                            self.busy[i] = self.busy[i].max(self.now) + takes as i64;
                            at += self.busy[i] - self.now;
                            let kind = format!("{m:?}").split(['(', ' ']).next().unwrap().to_owned();
                            let e = self.bytes.entry(kind).or_default();
                            *e = (e.0 + 1, e.1 + b.len());
                        }
                        let place = self.wire.partition_point(|m| m.0 <= at);
                        self.wire.insert(place, (at, i, j, m));
                    }
                }
            }
        }
    }

    fn cut_new(&self, to: usize, m: &mut Msg) {
        if self.cuts == Some(to)
            && let Msg::Changes(c) = m
            && let Some(i) = c.list.iter().position(|c| matches!(c.change.act, Act::Later { kind: NEW, .. }))
        {
            c.list.truncate(i);
            c.cut = true;
        }
    }

    fn linked(&self, a: usize, b: usize) -> bool {
        self.links.contains(&(a.min(b), a.max(b)))
    }

    fn connect(&mut self, a: usize, b: usize) {
        if !self.links.insert((a.min(b), a.max(b))) {
            return;
        }
        for (x, y) in [(a, b), (b, a)] {
            let d = self.pcs[y].me.device;
            self.with(x, |r, cx| r.link_up(cx, d));
        }
    }

    fn cut(&mut self, a: usize, b: usize) {
        if !self.links.remove(&(a.min(b), a.max(b))) {
            return;
        }
        self.wire.retain(|(_, x, y, _)| (*x, *y) != (a, b) && (*x, *y) != (b, a));
        for (x, y) in [(a, b), (b, a)] {
            let d = self.pcs[y].me.device;
            self.with(x, |r, cx| r.link_down(cx, &d));
        }
    }

    /// Only the PCs in one group can reach each other.
    fn groups(&mut self, groups: &[&[usize]]) {
        for a in 0..self.pcs.len() {
            for b in 0..a {
                let together = groups.iter().any(|g| g.contains(&a) && g.contains(&b));
                if together { self.connect(a, b) } else { self.cut(a, b) }
            }
        }
    }

    fn run(&mut self, ms: i64) {
        let end = self.now + ms;
        while self.now < end {
            while self.wire.front().is_some_and(|m| m.0 <= self.now) {
                let (_, from, to, m) = self.wire.pop_front().unwrap();
                if self.hung == Some(to) || self.hung == Some(from) || self.pcs[to].room.is_none() {
                    continue;
                }
                let d = self.pcs[from].me.device;
                self.with(to, |r, cx| r.receive(cx, d, m)).unwrap();
            }
            for i in 0..self.pcs.len() {
                if self.pcs[i].room.is_some() && self.hung != Some(i) {
                    self.with(i, |r, cx| r.tick(cx)).unwrap();
                }
            }
            self.now += 20;
        }
    }

    fn show(&self, when: &str) {
        println!("{when} at {}", self.now - START);
        for p in &self.pcs {
            if let Some(r) = &p.room {
                println!("  {:12} {}", p.name, r.trace());
            }
        }
    }

    fn act(&mut self, i: usize, act: Act) {
        let name = self.pcs[i].name;
        self.with(i, |r, cx| r.act(cx, act)).unwrap_or_else(|e| panic!("{name}: {e}"));
    }

    fn say(&mut self, i: usize, text: &str) -> Hash {
        self.with(i, |r, cx| r.say(cx, &What::text(text))).unwrap()
    }

    fn invite(&mut self, by: usize, history: bool) -> (Hash, Single) {
        let key = Single::from_seed(&random());
        let until = self.now + self.pcs[by].off.max(0) + 7 * 86_400_000;
        let card = InviteCard { key: key.public().to_vec(), answer: vec![], until, history, once: false };
        let id = card.id();
        self.act(by, Act::Invite(card));
        (id, key)
    }

    /// `who` comes in through a fresh invite of `by`.
    fn join(&mut self, who: usize, by: usize) {
        let i = self.invite(by, false);
        self.join_with(who, by, &i);
    }

    fn join_with(&mut self, who: usize, by: usize, invite: &(Hash, Single)) {
        self.let_in(who, by, invite);
        self.learn(who, by);
        self.connect(who, by);
    }

    /// `by` has someone on the list, and they don't know it yet.
    fn let_in(&mut self, who: usize, by: usize, (invite, key): &(Hash, Single)) {
        let room = self.pcs[by].room.as_ref().unwrap().id;
        let me = &self.pcs[who].me;
        let said = joining(&room, invite, &me.id, &me.device, self.now);
        let j = Joining {
            person: me.person.clone(),
            device: me.card.clone(),
            invite: *invite,
            made: self.now,
            ticket: key.sign(Use::Join, &said),
            consent: me.key.sign(Use::Join, &said),
        };
        self.act(by, Act::Join(Box::new(j)));
    }

    /// Hands `who` the changes `by` has.
    fn learn(&mut self, who: usize, by: usize) {
        let changes = self.pcs[by].room.as_ref().unwrap().members().missing(&[]);
        let p = &mut self.pcs[who];
        if p.room.is_none() {
            let cx = Cx { store: &p.store, me: &p.me, now: self.now + p.off, tick: self.now };
            p.room = Some(Room::enter(cx, changes).unwrap());
        }
    }

    fn texts(&self, i: usize) -> Vec<String> {
        let p = &self.pcs[i];
        let now = self.now + p.off;
        let all = p.store.after(p.room.as_ref().unwrap().n, (Moment::default(), Hash::ZERO), now, 100_000);
        let text = |o: warble_sync::store::Op| match o.what {
            Some(What::Say { text, .. }) => Some(text),
            _ => None,
        };
        all.unwrap().into_iter().filter_map(text).collect()
    }

    /// Everyone here has the same keys, the same list and the same messages.
    fn agree(&self, who: &[usize]) {
        let first = self.pcs[who[0]].room.as_ref().unwrap();
        for &i in who {
            let (r, name) = (self.pcs[i].room.as_ref().unwrap(), self.pcs[i].name);
            assert!(r.is_in(), "{name} is not in");
            assert_eq!(r.list().fingerprint(), first.list().fingerprint(), "{name} has another list");
            assert_eq!(r.epoch(), first.epoch(), "{name} is in another epoch");
            assert_eq!(r.code(), first.code());
        }
        let group: BTreeSet<Hash> = (0..64).filter_map(|n| first.at(n)).collect();
        let list: BTreeSet<Hash> = first.list().devices().map(|(d, _)| *d).collect();
        assert_eq!(group, list, "the keys and the list name other devices");
    }

    fn agree_on(&self, who: &[usize], texts: &[&str]) {
        self.agree(who);
        for &i in who {
            assert_eq!(self.texts(i), texts, "{}", self.pcs[i].name);
        }
    }

    fn id(&self, i: usize) -> Hash {
        self.pcs[i].me.id
    }

    fn role(&self, seen_by: usize, who: usize) -> Option<Role> {
        self.pcs[seen_by].room.as_ref().unwrap().list().role(&self.id(who))
    }

    fn remove(&mut self, by: usize, who: usize) {
        let who = vec![self.id(who)];
        let last = self.pcs[by].room.as_ref().unwrap().last_of(&self.pcs[by].me, &who);
        self.act(by, Act::Remove { who, last, since: None });
    }

    fn remove_and_clear(&mut self, by: usize, who: usize) {
        let who = vec![self.id(who)];
        let last = self.pcs[by].room.as_ref().unwrap().last_of(&self.pcs[by].me, &who);
        self.act(by, Act::Remove { who, last, since: Some(0) });
    }

    fn saw(&mut self, i: usize, e: &Event) -> bool {
        self.pcs[i].events.contains(e)
    }
}

#[test]
fn everyone_gets_every_message() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.say(0, "hi");
    w.run(100);
    w.say(1, "hello");
    w.say(2, "hey");
    w.run(500);
    w.agree(&[0, 1, 2]);
    assert_eq!(w.texts(0).len(), 3);
    assert_eq!(w.texts(0), w.texts(1));
    assert_eq!(w.texts(0), w.texts(2));
    // Nobody sends anything twice when everyone is linked to everyone.
    let before = w.sent;
    w.say(0, "once");
    w.run(200);
    assert_eq!(w.sent - before, 4, "two copies and two answers");
}

#[test]
fn a_room_that_moved_on_stands_still() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.say(0, "before");
    w.run(3000);
    w.act(0, Act::Formats(vec![1, u16::MAX]));
    w.act(0, Act::Format(u16::MAX));
    w.run(3000);
    let epoch = w.with(1, |r, _| r.epoch());
    for i in 0..2 {
        assert!(w.with(i, |r, cx| r.say(cx, &What::text("after"))).is_err());
        w.with(i, |r, cx| r.renew(cx)).unwrap();
    }
    w.run(40_000);
    assert_eq!(w.with(1, |r, _| r.epoch()), epoch, "nobody changes keys that the others left behind");
    assert_eq!(w.texts(1), ["before"]);
    // Leaving still works.
    w.act(1, Act::Leave);
    w.run(3000);
    assert_eq!(w.role(0, 1), None);
}

/// A later version should never send anything that an earlier one can't read, but one that does has to be noticed.
#[test]
fn changes_that_can_not_be_read_are_noticed() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dan"]);
    w.cuts = Some(1);
    let needs = |w: &mut World| w.with(1, |r, _| r.newer().is_some());
    // Only one person sends such a thing, and that could be anything.
    w.groups(&[&[0, 1, 2], &[1, 3]]);
    w.act(3, Act::Later { kind: NEW, what: vec![] });
    w.run(5000);
    assert!(!needs(&mut w), "one person is enough to worry everyone");
    // Nobody else is here who could tell.
    w.groups(&[&[1, 3]]);
    w.run(5000);
    assert!(needs(&mut w));
    w.groups(&[&[0, 1, 2]]);
    w.run(5000);
    assert!(!needs(&mut w));
    // By now, everyone else has it.
    w.groups(&[&[0, 2, 3]]);
    w.run(5000);
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(5000);
    assert!(needs(&mut w));
    // After the update, it goes on.
    w.groups(&[&[0, 2, 3]]);
    w.cuts = None;
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(10_000);
    assert!(!needs(&mut w));
    w.agree(&[0, 1, 2, 3]);
}

#[test]
fn a_change_that_can_not_be_read_stops_the_room_until_it_comes_again() {
    let mut w = World::room(&["Ana", "Ben", "Cleo"]);
    w.groups(&[&[0, 1]]);
    w.remove(0, 2);
    w.run(12_000);
    let dir = std::env::temp_dir().join(format!("warble-unread-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.db");
    let cleo = w.pcs[2].me.id;
    let p = &mut w.pcs[1];
    p.store.copy_to(&Store::open(&path, &[0; 32]).unwrap(), true).unwrap();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.pragma_update(None, "key", format!("x'{}'", "00".repeat(32))).unwrap();
        let last = "UPDATE change SET data = x'ff' WHERE rowid = (SELECT max(rowid) FROM change)";
        assert_eq!(db.execute(last, []).unwrap(), 1);
    }
    p.store = Store::open(&path, &[0; 32]).unwrap();
    let (n, id) = (p.room.as_ref().unwrap().n, p.room.as_ref().unwrap().id);
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    w.groups(&[]);
    assert!(w.with(1, |r, _| r.list().role(&cleo).is_some() && r.has_moved()), "it doesn't know who is out");
    let epoch = w.with(1, |r, _| r.epoch());
    assert!(w.with(1, |r, cx| r.say(cx, &What::text("secret"))).is_err());
    w.run(40_000);
    assert_eq!(w.with(1, |r, _| r.epoch()), epoch);
    w.groups(&[&[0, 1]]);
    w.run(3000);
    assert!(w.with(1, |r, _| r.list().role(&cleo).is_none() && !r.has_moved()), "Ana still has it");
    w.say(1, "again");
    w.run(1000);
    assert_eq!(w.texts(0), ["again"]);
    drop(w);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn messages_reach_people_through_others() {
    let mut w = World::room(&["Carol", "Bob", "Alice", "Dave"]);
    // A chain: Carol - Bob - Alice - Dave.
    w.groups(&[&[0, 1], &[1, 2], &[2, 3]]);
    w.run(2000);
    let h = w.say(0, "pass it on");
    w.run(1000);
    w.agree_on(&[0, 1, 2, 3], &["pass it on"]);
    assert!(w.saw(0, &Event::Reached(vec![h])));
}

#[test]
fn friends_at_different_times() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.groups(&[]);
    let h = w.say(0, "anyone?");
    w.run(1000);
    assert!(!w.saw(0, &Event::Reached(vec![h])), "nobody has it yet");
    // Carol meets Bob, leaves, and only then Bob meets Alice.
    w.groups(&[&[0, 1]]);
    w.run(1000);
    assert!(w.saw(0, &Event::Reached(vec![h])));
    w.groups(&[&[1, 2]]);
    w.run(1000);
    w.say(2, "me");
    w.run(500);
    w.groups(&[&[0, 1]]);
    w.run(1000);
    w.agree_on(&[0, 1, 2], &["anyone?", "me"]);
}

#[test]
fn a_long_absence_is_caught_up() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.groups(&[&[0, 1]]);
    for n in 0..300 {
        w.say(n % 2, &format!("message {n}"));
        w.run(1200);
    }
    // The keys change too while Alice is away.
    w.act(0, Act::Role { who: w.id(1), role: Role::Admin });
    w.run(1000);
    w.act(0, Act::Role { who: w.id(1), role: Role::Member });
    w.run(1000);
    w.groups(&[&[1, 2]]);
    w.run(3000);
    w.agree(&[0, 1, 2]);
    assert_eq!(w.texts(2).len(), 300);
    assert_eq!(w.texts(2), w.texts(0));
}

#[test]
fn two_changes_at_the_same_moment() {
    let mut w = World::room(&["Carol", "Bob", "Alice", "Dave", "Erin"]);
    // Cut the room in two, let each half change something, and join them before anyone settles in.
    w.act(0, Act::Role { who: w.id(1), role: Role::Admin });
    w.run(12_000);
    w.groups(&[&[0, 2], &[1, 3, 4]]);
    w.run(100);
    w.act(0, Act::Role { who: w.id(2), role: Role::Admin });
    w.act(1, Act::Role { who: w.id(3), role: Role::Admin });
    w.run(1000);
    assert_ne!(w.pcs[0].room.as_ref().unwrap().epoch(), w.pcs[1].room.as_ref().unwrap().epoch());
    w.groups(&[&[0, 1, 2, 3, 4]]);
    w.run(20_000);
    w.agree(&[0, 1, 2, 3, 4]);
    assert_eq!((w.role(4, 2), w.role(4, 3)), (Some(Role::Admin), Some(Role::Admin)), "both changes stand");
}

#[test]
fn a_long_split_mends() {
    let mut w = World::room(&["Carol", "Bob", "Alice", "Dave"]);
    w.pcs.push(Pc::new("Erin"));
    w.pcs.push(Pc::new("Frank"));
    w.run(15_000);
    // One half lets Erin in on Monday, the other lets Frank in on Tuesday.
    w.groups(&[&[0, 1], &[2, 3]]);
    w.join(4, 0);
    w.connect(4, 1);
    w.run(20_000);
    w.say(0, "Monday");
    w.run(100);
    w.say(4, "I am new");
    w.run(86_400);
    w.join(5, 2);
    w.connect(5, 3);
    w.run(20_000);
    w.say(3, "Tuesday");
    w.run(100);
    w.say(5, "so am I");
    w.run(20_000);
    w.agree(&[0, 1, 4]);
    w.agree(&[2, 3, 5]);
    // Now Bob meets Alice.
    w.connect(1, 2);
    w.run(40_000);
    w.agree(&[0, 1, 2, 3, 4, 5]);
    let texts = ["Monday", "I am new", "Tuesday", "so am I"];
    // The two newcomers see only what came after them.
    for i in 0..4 {
        assert_eq!(w.texts(i), texts, "{}", w.pcs[i].name);
    }
    assert_eq!(w.texts(5), ["Tuesday", "so am I"]);
}

#[test]
fn a_removed_member_gets_nothing_new() {
    let mut w = World::room(&["Carol", "Bob", "Mallory"]);
    w.say(2, "before");
    w.run(15_000);
    w.remove(0, 2);
    w.run(1000);
    w.say(0, "just us");
    w.run(2000);
    w.agree_on(&[0, 1], &["before", "just us"]);
    assert_eq!(w.texts(2), ["before"]);
    assert!(w.saw(2, &Event::Out));
    let r = w.with(2, |r, cx| r.say(cx, &What::text("still here")));
    assert!(r.is_err());
}

#[test]
fn a_removed_member_never_hears_who_comes_later() {
    let mut w = World::room(&["Carol", "Bob", "Mallory"]);
    let knows = |w: &World, i: usize, who: usize| {
        w.pcs[i].room.as_ref().unwrap().members().device(&w.pcs[who].me.device).is_some()
    };
    for name in ["Dave", "Eve", "Frank"] {
        w.pcs.push(Pc::new(name));
    }
    // Mallory is away when it happens, and hears it from someone who was away as well.
    w.groups(&[&[0]]);
    w.remove(0, 2);
    w.run(1000);
    w.join(3, 0);
    w.run(15_000);
    w.groups(&[&[0, 1, 3]]);
    w.run(15_000);
    w.agree(&[0, 1, 3]);
    assert_eq!(w.role(2, 2), Some(Role::Member));
    w.connect(1, 2);
    w.run(5000);
    assert!(w.saw(2, &Event::Out));
    assert!(!knows(&w, 2, 3), "Dave came later");
    // Not while they are linked, either.
    w.join(4, 0);
    w.run(15_000);
    assert!(knows(&w, 1, 4) && !knows(&w, 2, 4), "Eve came later");
    w.agree(&[0, 1, 3, 4]);

    // Let back in, they hear it all.
    w.join(2, 1);
    w.run(5000);
    assert!(!knows(&w, 2, 3), "nobody has said yes yet");
    w.act(0, Act::LetIn { who: w.id(2), yes: true });
    w.run(15_000);
    w.agree(&[0, 1, 2, 3, 4]);
    assert!(knows(&w, 2, 3) && knows(&w, 2, 4));
}

/// Zoe was removed from a room with a long list of changes, and is in another one with the same people, so the links between
/// them stay. They don't tell her what goes on in this one, and she doesn't send them all that she knows of it.
#[test]
fn whoever_is_out_and_the_others_leave_each_other_alone() {
    let mut w = World::room(&["Ana", "Ben", "Zoe"]);
    for i in 0..170 {
        w.act(0, Act::Set(Setting::Name(format!("name {i}"))));
        if i % 10 == 0 {
            w.run(100);
        }
    }
    w.run(3000);
    w.remove(0, 2);
    w.run(3000);
    w.groups(&[&[0, 1]]);
    w.act(0, Act::Set(Setting::Name("without her".into())));
    w.run(3000);
    let knows = |w: &World, h: &Hash| w.pcs[2].room.as_ref().unwrap().members().has(h);
    (w.changes, w.rate) = (0, 1 << 30);
    w.connect(0, 2);
    w.connect(1, 2);
    w.run(5000);
    assert_eq!(w.changes, 0, "nobody lacks any");
    // Nothing that happens there gets to her, not even that it does.
    w.act(0, Act::Set(Setting::Name("still without her".into())));
    w.say(0, "just us");
    for _ in 0..250 {
        assert!(w.wire.iter().all(|(_, _, to, m)| *to != 2 || !matches!(m, Msg::Hello(_) | Msg::Changes(_))));
        w.run(20);
    }
    let heads = w.pcs[0].room.as_ref().unwrap().members().heads();
    assert!(!heads.iter().any(|h| knows(&w, h)));
    // With a new invite she is back, once Ana agrees.
    w.join(2, 1);
    w.run(5000);
    w.act(0, Act::LetIn { who: w.id(2), yes: true });
    w.run(15_000);
    w.agree(&[0, 1, 2]);
}

/// Ben's PC takes nothing in, but goes on answering. Ana doesn't send him the same all the time.
#[test]
fn nobody_gets_the_same_changes_without_end() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.cut(0, 1);
    for i in 0..170 {
        w.act(0, Act::Set(Setting::Name(format!("name {i}"))));
    }
    let (ana, ben) = (w.pcs[0].me.device, w.pcs[1].me.device);
    w.changes = 0;
    w.connect(0, 1);
    let hello = w.wire.iter().find_map(|(_, from, _, m)| match m {
        Msg::Hello(h) if *from == 1 => Some(h.clone()),
        _ => None,
    });
    let mut again = Msg::Hello(hello.unwrap());
    if let Msg::Hello(h) = &mut again {
        h.first = false;
    }
    let (start, end, mut late) = (w.now, w.now + 60_000, vec![]);
    while w.now < end {
        // For a while he says where he is again and again, and he is slow, so that there is always something on its way.
        let since = w.now - start;
        if since < 3000 && since % 60 == 0 {
            let hello: Msg = warble_crypto::unpack(&warble_crypto::pack(&again)).unwrap();
            w.with(0, |r, cx| r.receive(cx, ben, hello)).unwrap();
        }
        while w.wire.front().is_some_and(|m| m.0 <= w.now) {
            let (at, from, to, m) = w.wire.pop_front().unwrap();
            if to == 1 && since % 200 != 0 {
                late.push((at, from, to, m));
            } else if to == 0 {
                w.with(0, |r, cx| r.receive(cx, ben, m)).unwrap();
            } else if !matches!(m, Msg::Changes(_)) {
                w.with(1, |r, cx| r.receive(cx, ana, m)).unwrap();
            }
        }
        late.drain(..).rev().for_each(|m| w.wire.push_front(m));
        for i in 0..2 {
            w.with(i, |r, cx| r.tick(cx)).unwrap();
        }
        w.now += 20;
    }
    assert!(w.changes < 8 * 170, "{} changes", w.changes);
    // It takes them in again, and doesn't wait long for them.
    w.changes = 0;
    w.cut(0, 1);
    w.connect(0, 1);
    w.run(3000);
    w.agree(&[0, 1]);
}

/// Whoever comes in through someone who was already removed hears why they have to wait, and no more.
#[test]
fn nobody_hears_more_through_someone_new() {
    let mut w = World::room(&["Carol", "Bob", "Mallory"]);
    for name in ["Eve", "Dave"] {
        w.pcs.push(Pc::new(name));
    }
    w.groups(&[&[0, 1]]);
    w.remove(0, 2);
    w.run(15_000);
    // Mallory hasn't heard of it yet and lets Eve in, and then Dave joins the others.
    w.join(3, 2);
    w.join(4, 0);
    w.run(15_000);
    w.connect(1, 3);
    w.run(15_000);
    let eve = w.pcs[3].room.as_ref().unwrap();
    assert!(eve.list().waiting.contains_key(&w.id(3)), "she knows that she has to wait");
    assert!(eve.members().device(&w.pcs[4].me.device).is_none(), "Dave is none of her business yet");
    w.act(0, Act::LetIn { who: w.id(3), yes: true });
    w.run(20_000);
    w.agree(&[0, 1, 3, 4]);
}

/// Mallory was removed. With three more identities of her own and a changed app, she wants to hear what came later.
#[test]
fn nobody_who_is_out_opens_later_changes() {
    let mut w = World::room(&["Carol", "Bob", "Mallory"]);
    for name in ["Dave", "Erin", "Xena", "Fay"] {
        w.pcs.push(Pc::new(name));
    }
    let room = w.pcs[0].room.as_ref().unwrap().id;
    let (old, old_key) = w.invite(2, false);
    w.run(3000);
    let then = w.pcs[2].room.as_ref().unwrap().members().heads();
    w.groups(&[&[0, 1]]);
    w.remove(0, 2);
    w.run(3000);
    w.join(3, 0);
    w.run(15_000);
    let dave = w.pcs[3].me.device;
    let knows = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().members().device(&dave).is_some();
    assert!(knows(&w, 1) && !knows(&w, 2));

    let time = w.now;
    let make = |w: &World, i: usize, after: Vec<Hash>, act: Act| {
        let me = &w.pcs[i].me;
        let c =
            Change { room, by: me.device, after, epoch: Hash::ZERO, time, ahead: 0, past: vec![], salt: random(), act };
        SignedChange::new(&me.key, c)
    };
    let joins = |w: &World, i: usize, invite: Hash, key: &Single| {
        let me = &w.pcs[i].me;
        let said = joining(&room, &invite, &me.id, &me.device, time);
        Act::Join(Box::new(Joining {
            person: me.person.clone(),
            device: me.card.clone(),
            invite,
            made: time,
            ticket: key.sign(Use::Join, &said),
            consent: me.key.sign(Use::Join, &said),
        }))
    };
    // From how the room was then, she lets in Erin, who makes a link and lets in Xena.
    let erin = make(&w, 2, then, joins(&w, 4, old, &old_key));
    let key = Single::from_seed(&random());
    let until = time + 86_400_000;
    let card = InviteCard { key: key.public().to_vec(), answer: vec![], until, history: false, once: false };
    let id = card.id();
    let link = make(&w, 4, vec![erin.id()], Act::Invite(card));
    let xena = make(&w, 4, vec![link.id()], joins(&w, 5, id, &key));
    let mut hers = w.pcs[2].room.as_ref().unwrap().members().missing(&[]);
    hers.extend([erin, link, xena.clone()]);
    let p = &mut w.pcs[5];
    p.room = Some(Room::enter(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, hers).unwrap());
    w.connect(1, 5);
    w.run(4000);
    assert!(w.pcs[1].room.as_ref().unwrap().list().waiting.contains_key(&w.id(5)));
    assert!(!knows(&w, 5));
    // Bob's Hello names the latest changes. Erin says that she let someone in after those, through the same link.
    let mut after = w.pcs[1].room.as_ref().unwrap().members().heads();
    after.push(xena.id());
    after.sort();
    after.dedup();
    let fay = make(&w, 4, after, joins(&w, 6, id, &key));
    let d = w.pcs[5].me.device;
    w.with(1, |r, cx| r.receive(cx, d, Msg::Changes(vec![fay.clone()].into()))).unwrap();
    assert!(w.pcs[1].room.as_ref().unwrap().members().has(&fay.id()));
    w.run(4000);
    assert!(!knows(&w, 5), "Dave is none of her business");
}

/// Bob is removed while he and Carl, whom he let in, are elsewhere. Carl lets in Dora there.
#[test]
fn everyone_down_the_line_hears_why_they_are_out() {
    let mut w = World::room(&["Ana", "Bob"]);
    for name in ["Carl", "Dora"] {
        w.pcs.push(Pc::new(name));
    }
    w.groups(&[&[0], &[1]]);
    w.remove(0, 1);
    w.join(2, 1);
    w.run(5000);
    w.join(3, 2);
    w.connect(3, 1);
    w.run(15_000);
    let is_in = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().is_member(&w.pcs[i].me);
    assert!(is_in(&w, 1) && is_in(&w, 2) && is_in(&w, 3));
    // Each of them meets Ana alone.
    for i in [3, 2, 1] {
        w.groups(&[&[0, i]]);
        w.run(15_000);
        assert!(!is_in(&w, i), "{} hears it", w.pcs[i].name);
    }
}

/// Bob lets Carl in while Ana, elsewhere, turns on that newcomers wait, or fills the room. Carl lets Eve in there, too.
#[test]
fn a_newcomer_hears_that_the_room_decided_otherwise() {
    for full in [false, true] {
        let mut w = World::room(&["Ana", "Bob"]);
        for name in ["Carl", "Dave", "Eve"] {
            w.pcs.push(Pc::new(name));
        }
        w.groups(&[&[0], &[1]]);
        if full {
            w.act(0, Act::Set(Setting::Limit(3)));
            w.join(3, 0);
        } else {
            w.act(0, Act::Set(Setting::Approve(true)));
        }
        w.run(2000);
        w.join(2, 1);
        w.run(2000);
        w.join(4, 2);
        w.connect(4, 1);
        w.run(15_000);
        // What Ana does after that has nothing to do with it.
        w.act(0, Act::Set(Setting::Name("Later".into())));
        w.run(2000);
        let has = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().is_member(&w.pcs[i].me);
        let name = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().list().settings.name.clone();
        assert!(has(&w, 2) && has(&w, 4));
        w.connect(0, 1);
        w.run(15_000);
        assert_eq!(name(&w, 1), "Later");
        for i in [2, 4] {
            assert_eq!(w.role(1, i), None);
            assert!(!has(&w, i), "{} hears that they aren't in, full: {full}", w.pcs[i].name);
            assert_ne!(name(&w, i), "Later");
        }
    }
}

#[test]
fn a_removed_member_cannot_use_a_split() {
    let mut w = World::room(&["Carol", "Bob", "Mallory", "Dave"]);
    w.pcs.push(Pc::new("Eve"));
    w.act(0, Act::Role { who: w.id(1), role: Role::Admin });
    w.run(15_000);
    // Mallory keeps Dave and lets Eve in, while Bob removes Mallory on the other side.
    w.groups(&[&[0, 1], &[2, 3]]);
    w.remove(1, 2);
    w.join(4, 2);
    w.connect(4, 3);
    w.run(20_000);
    w.say(1, "secret plans");
    w.say(3, "where is everyone");
    w.say(2, "with me");
    w.run(1000);
    // Mallory comes near the others first, and learns nothing.
    w.connect(1, 2);
    w.run(20_000);
    assert!(!w.texts(2).contains(&"secret plans".to_owned()));
    w.connect(1, 3);
    w.connect(1, 4);
    w.run(30_000);
    w.agree(&[0, 1, 3]);
    let list = w.pcs[0].room.as_ref().unwrap().list().clone();
    assert!(list.waiting.contains_key(&w.id(4)), "Eve waits for someone's yes");
    assert!(!w.texts(4).contains(&"secret plans".to_owned()));
    assert!(w.texts(0).contains(&"where is everyone".to_owned()), "Dave's words are not lost");
    assert!(!w.texts(0).contains(&"with me".to_owned()), "Mallory's don't count after the removal");
}

/// Two people who each had keys of their own meet everyone else. One of them asks the other for the keys at first, who has
/// none that count either. Both get them from the others then, and that question must not take them away again later.
#[test]
fn nobody_loses_the_keys_to_an_old_question() {
    // It is as old when it comes from a clock that is ahead.
    for (wait, off) in [0, 60, 100, 140].into_iter().flat_map(|w| [(w, 0), (w, 5000)]) {
        let mut w = World::room(&["Carol", "Bob", "Alice", "Dave", "Erin"]);
        w.pcs[3].off = off;
        w.pcs[4].off = off;
        w.run(12_000);
        w.groups(&[&[0, 1, 2]]);
        for i in [0, 3, 4] {
            w.with(i, |r, cx| r.renew(cx)).unwrap();
        }
        w.run(20_000);
        w.connect(3, 4);
        w.run(wait);
        w.groups(&[&[0, 1, 2, 3, 4]]);
        w.run(15_000);
        w.agree(&[0, 1, 2, 3, 4]);
        let count = w.pcs[0].room.as_ref().unwrap().count();
        w.run(80_000);
        w.agree(&[0, 1, 2, 3, 4]);
        assert_eq!(w.pcs[0].room.as_ref().unwrap().count(), count, "after {wait} ms the keys changed for nothing");
    }
}

#[test]
fn a_second_device_and_its_removal() {
    let mut w = World::room(&["Carol", "Bob"]);
    let laptop = w.pcs[1].other("Bob's laptop");
    w.pcs.push(laptop);
    w.say(1, "from the PC");
    w.run(500);
    let card = Box::new(w.pcs[2].me.card.clone());
    w.act(1, Act::Device(card));
    w.learn(2, 1);
    w.connect(2, 1);
    w.connect(2, 0);
    w.run(2000);
    w.agree_on(&[0, 1, 2], &["from the PC"]);
    w.say(2, "from the laptop");
    w.run(500);
    let gone = DeviceGone::of(&w.pcs[1].me.card.what, w.now);
    let card = Signed::new(&Key::from_seed(&w.pcs[1].master.identity()), Use::Gone, gone);
    let last = w.pcs[2]
        .room
        .as_ref()
        .unwrap()
        .last_of(&w.pcs[2].me, &[w.id(1)])
        .into_iter()
        .find(|l| l.device == w.pcs[1].me.device);
    w.act(2, Act::DeviceGone { card, last });
    w.run(15_000);
    w.say(0, "bye PC");
    w.run(500);
    w.agree_on(&[0, 2], &["from the PC", "from the laptop", "bye PC"]);
    assert_eq!(w.texts(1).len(), 2);
}

/// Two devices of one person name them anew in the same millisecond. Everyone ends up with the same name, whichever they
/// heard first.
#[test]
fn two_names_at_the_same_moment() {
    let mut w = World::room(&["Alice", "Bob"]);
    let laptop = w.pcs[1].other("Bob's laptop");
    w.pcs.push(laptop);
    let card = Box::new(w.pcs[2].me.card.clone());
    w.act(1, Act::Device(card));
    w.learn(2, 1);
    w.connect(2, 1);
    w.connect(2, 0);
    w.run(2000);
    for round in 0..4 {
        for (i, name) in [(1, format!("PC {round}")), (2, format!("laptop {round}"))] {
            let p = Profile { name, face: Icon::Letter, nick: true };
            w.with(i, |r, cx| r.introduce(cx, p).unwrap());
        }
        w.run(2000);
        let bob = w.id(1);
        let names = [0, 1, 2].map(|i| w.pcs[i].room.as_ref().unwrap().nick(&bob).unwrap().name.clone());
        assert!(names[0].ends_with(&round.to_string()) && names.iter().all(|n| *n == names[0]), "{names:?}");
    }
}

/// Whoever deletes a room keeps the links, but what still comes for it leads nowhere, also the questions. Right after,
/// they come back with their other PC, which still waits for the answers.
#[test]
fn coming_right_back_brings_the_other_pc_along() {
    let mut w = World::room(&["Alice", "Bob"]);
    let laptop = w.pcs[1].other("Bob's laptop");
    w.pcs.push(laptop);
    // An old card doesn't bring a device back.
    let card = |w: &World| {
        let made = w.now;
        let card = DeviceCard { made, ..w.pcs[2].me.card.what.clone() };
        Box::new(Signed::new(&Key::from_seed(&w.pcs[1].master.identity()), Use::Device, card))
    };
    w.act(1, Act::Device(card(&w)));
    w.learn(2, 1);
    w.connect(2, 1);
    w.connect(2, 0);
    w.run(30_000);
    for pause in [60, 200, 500, 1000, 2000] {
        w.act(1, Act::Leave);
        w.run(40);
        w.pcs[1].room = None;
        w.pcs[1].store = Store::in_memory().unwrap();
        w.run(pause);
        w.join(1, 0);
        for j in [0, 2] {
            let d = w.pcs[j].me.device;
            w.with(1, |r, cx| r.link_up(cx, d));
        }
        w.act(1, Act::Device(card(&w)));
        w.run(8000);
        w.show(&format!("back after {pause}"));
        w.agree(&[0, 1, 2]);
    }
}

/// Someone asks for the keys and leaves again before they are there. When they come right back, nothing they have opens what
/// they asked for before, so only the new question counts.
#[test]
fn leaving_before_the_keys_are_there() {
    // Alice gathers what is asked for a moment, and the new question comes right after it.
    for (stay, way) in (40..200).step_by(40).flat_map(|s| (150..200).step_by(10).map(move |w| (s, w))) {
        let mut w = World::room(&["Alice", "Bob"]);
        w.run(30_000);
        for (way, stay) in [(0, stay), (way, 8000)] {
            w.act(1, Act::Leave);
            w.run(500);
            w.cut(1, 0);
            w.pcs[1].room = None;
            w.pcs[1].store = Store::in_memory().unwrap();
            w.run(300);
            let invite = w.invite(0, false);
            w.let_in(1, 0, &invite);
            w.run(way);
            w.learn(1, 0);
            w.connect(1, 0);
            w.run(stay);
        }
        w.show(&format!("back after a stay of {stay}, with {way} on the way"));
        w.agree(&[0, 1]);
    }
}

/// Someone leaves and comes back while their other PC is off. That one still has the keys from before, which lead nowhere
/// by now, so it lets nobody in with them and waits to be let in itself.
#[test]
fn keys_from_before_someone_left_lead_nowhere() {
    for (apart, hears) in [(0, false), (500, false), (500, true), (3000, true)] {
        let mut w = World::room(&["Alice", "Bob"]);
        let laptop = w.pcs[1].other("Bob's laptop");
        w.pcs.push(laptop);
        let card = Box::new(w.pcs[2].me.card.clone());
        w.act(1, Act::Device(card));
        w.learn(2, 1);
        w.connect(2, 1);
        w.connect(2, 0);
        w.run(30_000);
        w.agree(&[0, 1, 2]);
        w.groups(&[&[0, 1]]);
        w.act(1, Act::Leave);
        w.run(5000);
        w.pcs[1].room = None;
        w.pcs[1].store = Store::in_memory().unwrap();
        if hears {
            // It learns that they left before it learns that they are back.
            w.connect(2, 0);
            w.run(100);
            w.cut(2, 0);
        }
        w.join(1, 0);
        w.cut(1, 0);
        w.now += 1;
        let card = DeviceCard { made: w.now, ..w.pcs[2].me.card.what.clone() };
        let card = Signed::new(&Key::from_seed(&w.pcs[1].master.identity()), Use::Device, card);
        w.act(1, Act::Device(Box::new(card)));
        // The two are linked first.
        w.connect(1, 2);
        w.run(apart);
        w.connect(1, 0);
        w.connect(2, 0);
        w.run(1000);
        w.say(0, "welcome back");
        w.say(1, "thanks");
        w.say(2, "from the laptop");
        w.run(4000);
        w.show(&format!("apart for {apart}, hears {hears}"));
        for i in 0..3 {
            let texts = w.texts(i);
            assert!(
                ["welcome back", "thanks", "from the laptop"].iter().all(|t| texts.contains(&(*t).to_owned())),
                "{texts:?}"
            );
        }
        w.agree(&[0, 1, 2]);
    }
}

/// Everyone was taken out and let back in since the keys were made, so nobody has any that count. They go on with the
/// old ones once they are all there.
#[test]
fn a_room_goes_on_when_everyone_was_out() {
    let mut w = World::room(&["Alice", "Bob"]);
    w.run(20_000);
    w.agree(&[0, 1]);
    // It all happens before anyone gets to change the keys.
    for (who, by) in [(0, 1), (1, 0)] {
        w.act(who, Act::Leave);
        w.run(40);
        w.join(who, by);
        w.run(40);
    }
    assert!((0..2).all(|i| !w.with(i, |r, _| r.is_in())));
    w.run(10_000);
    w.say(0, "still here");
    w.say(1, "me too");
    w.run(2000);
    w.agree(&[0, 1]);
}

#[test]
fn a_stolen_pc_is_shut_out_by_a_reset() {
    let mut w = World::room(&["Carol", "Bob"]);
    w.say(0, "mine");
    w.run(500);
    let new = Pc::new("Carol again");
    let (old, id) = (w.id(0), new.me.id);
    let sig = w.pcs[0].master.recovery().sign(Use::Reset, &resetting(&old, &id));
    let reset = warble_sync::members::Reset { old, new: new.me.person.clone(), sig };
    let yes = Box::new(Key::from_seed(&new.master.identity()).sign(Use::Reset, &resetting(&old, &id)));
    let act = Act::Reset { reset: Box::new(reset), device: Box::new(new.me.card.clone()), yes };
    w.pcs.push(new);
    w.learn(2, 1);
    w.with(2, |r, cx| r.act(cx, act)).unwrap();
    w.connect(2, 1);
    w.run(15_000);
    w.say(1, "is it you?");
    w.run(1000);
    w.agree(&[1, 2]);
    assert_eq!(w.role(1, 2), Some(Role::Owner));
    assert_eq!(w.texts(2), ["mine", "is it you?"]);
    assert_eq!(w.texts(0), ["mine"], "the thief gets nothing new");
}

#[test]
fn history_is_unlocked_with_one_click() {
    let mut w = World::room(&["Carol", "Bob"]);
    w.say(0, "long ago");
    w.run(100);
    w.say(1, "ages ago");
    w.run(1000);
    w.pcs.push(Pc::new("Alice"));
    w.join(2, 1);
    w.connect(2, 0);
    w.run(2000);
    w.say(0, "welcome");
    w.run(1000);
    assert_eq!(w.texts(2), ["welcome"]);
    w.act(1, Act::Unlock { who: w.id(2), from: 0 });
    w.run(500);
    w.with(2, |r, cx| r.look_back(cx)).unwrap();
    w.run(3000);
    // Bob joined before anything was said, so he can give all of it.
    w.agree_on(&[0, 1, 2], &["long ago", "ages ago", "welcome"]);
}

#[test]
fn newcomers_get_what_is_said_while_they_are_away() {
    let mut w = World::room(&["Carol", "Bob"]);
    w.say(0, "long ago");
    w.run(1000);
    w.pcs.push(Pc::new("Alice"));
    w.join(2, 0);
    w.run(2000);
    // Until now, nothing that Carol said is for Alice.
    assert!(w.texts(2).is_empty());
    w.groups(&[&[0, 1]]);
    w.say(0, "for all of you");
    w.run(1000);
    w.groups(&[&[1, 2]]);
    w.run(2000);
    assert_eq!(w.texts(2), ["for all of you"]);
    w.groups(&[&[0, 1, 2]]);
    w.say(0, "welcome back");
    w.run(1000);
    assert_eq!(w.texts(2), ["for all of you", "welcome back"]);
}

#[test]
fn deletes_reach_those_who_were_away() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.groups(&[&[0, 1]]);
    let oops = w.say(1, "oops");
    w.say(1, "fine");
    w.run(500);
    let r = w.with(0, |r, cx| r.say(cx, &What::Delete { of: vec![oops] }));
    r.unwrap();
    w.run(500);
    w.groups(&[&[1, 2]]);
    w.run(2000);
    w.agree_on(&[0, 1, 2], &["fine"]);
    // Bob is no admin, so he can't delete what Carol said.
    let mine = w.say(0, "Carol's");
    w.groups(&[&[0, 1, 2]]);
    w.run(1000);
    w.with(1, |r, cx| r.say(cx, &What::Delete { of: vec![mine] })).unwrap();
    w.run(1000);
    w.agree_on(&[0, 1, 2], &["fine", "Carol's"]);
}

#[test]
fn a_restart_loses_nothing() {
    let mut w = World::room(&["Carol", "Bob"]);
    w.say(0, "one");
    w.run(12_000);
    w.groups(&[]);
    w.say(1, "two");
    let p = &mut w.pcs[1];
    let (n, id) = (p.room.as_ref().unwrap().n, p.room.as_ref().unwrap().id);
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    w.connect(0, 1);
    w.run(1000);
    w.say(1, "three");
    w.run(500);
    w.agree_on(&[0, 1], &["one", "two", "three"]);
}

/// What was checked at one start isn't checked at the next one, but only if it is still the same, byte for byte.
#[test]
fn a_changed_signature_is_noticed_at_the_start() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.run(12_000);
    let p = &w.pcs[1];
    let id = p.room.as_ref().unwrap().id;
    // The rooms of a database, and what to remember.
    let open = |s: &Store, build: &str| {
        let cx = Cx { store: s, me: &p.me, now: w.now, tick: w.now };
        let (mut all, checked) = Room::open_all(cx, s.rooms().unwrap(), build);
        (all.remove(0).1, checked)
    };
    let rows = |s: &Store| s.change_rows(s.rooms().unwrap()[0].0).unwrap();
    // The same database, with other changes in it.
    let with = |rows: &[Vec<u8>], old: &Store| {
        let s = Store::in_memory().unwrap();
        let n = s.add_room(&id).unwrap();
        rows.iter().for_each(|r| s.save_change(n, &unpack(r).unwrap()).unwrap());
        if let Some(c) = old.get::<Vec<room::Checked>>(CHECKED).unwrap() {
            s.set(CHECKED, &c).unwrap();
        }
        s
    };
    let (all, none) = (rows(&p.store), Store::in_memory().unwrap());
    let s = with(&all, &none);
    let (room, checked) = open(&s, "one");
    assert_eq!(room.unwrap().members().len(), all.len());
    let checked = checked.unwrap();
    assert_eq!(checked.len(), 1);
    s.set(CHECKED, &checked).unwrap();
    assert_eq!(open(&s, "one").1, None, "nothing new");
    assert_eq!(open(&s, "").1, None, "nothing is remembered without a name");
    assert!(open(&s, "two").1.is_some_and(|c| c != checked), "another build checks it again");
    // The signature is the last thing in each of them.
    let flip = |i: usize| {
        let mut all = all.clone();
        *all[i].last_mut().unwrap() ^= 1;
        all
    };
    for i in 1..all.len() {
        let (room, checked) = open(&with(&flip(i), &s), "one");
        assert!(room.unwrap().members().len() < all.len(), "change {i}");
        assert_eq!(checked, Some(vec![]));
    }
    // With only the first ones checked, the others are checked now, and then all are remembered.
    let few = with(&all[..2], &none);
    few.set(CHECKED, &open(&few, "one").1.unwrap()).unwrap();
    assert_eq!(open(&with(&all, &few), "one").1, Some(checked));
    let last = all.len() - 1;
    let (room, now) = open(&with(&flip(last), &few), "one");
    assert!(room.unwrap().members().len() < all.len());
    assert_eq!(now, Some(vec![]));
}

#[test]
fn an_old_disk_image_is_noticed() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.run(12_000);
    // Bob's PC goes back to before he said "two", then says something else in its place.
    let copy = Store::in_memory().unwrap();
    w.say(1, "one");
    w.run(500);
    let p = &w.pcs[1];
    p.store.copy_to(&copy, true).unwrap();
    w.say(1, "two");
    w.run(500);
    let (n, id) = (w.pcs[1].room.as_ref().unwrap().n, w.pcs[1].room.as_ref().unwrap().id);
    w.groups(&[&[0, 2]]);
    let p = &mut w.pcs[1];
    p.store = copy;
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    p.events.clear();
    w.groups(&[&[0, 1, 2]]);
    w.run(2000);
    assert!(w.saw(1, &Event::SetBack), "the others have newer messages of this device");
    assert_eq!(w.texts(1), ["one", "two"], "and hand them back");
}

/// Bob writes something, puts an older copy of the data back and writes something else before the others are there.
#[test]
fn whoever_writes_on_an_old_disk_image_gets_everything_back() {
    for (before, after) in [(2, 1), (1, 1), (3, 2), (1, 3), (120, 2)] {
        // Alice is away until Bob is, so that she only hears of it from Carol. Dave comes back to Alice alone.
        let mut w = World::room(&["Carol", "Bob", "Alice", "Dave"]);
        w.run(12_000);
        w.say(1, "one");
        w.run(500);
        let copy = Store::in_memory().unwrap();
        w.pcs[1].store.copy_to(&copy, true).unwrap();
        let again = Store::in_memory().unwrap();
        copy.copy_to(&again, true).unwrap();
        w.groups(&[&[0, 1]]);
        for i in 0..before {
            w.say(1, &format!("before {i}"));
        }
        w.run(2000);
        w.groups(&[]);
        let (n, id) = (w.pcs[1].room.as_ref().unwrap().n, w.pcs[1].room.as_ref().unwrap().id);
        let p = &mut w.pcs[1];
        p.store = copy;
        p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
        for i in 0..after {
            w.say(1, &format!("after {i}"));
        }
        w.run(500);
        w.groups(&[&[0, 1]]);
        // What has just been said shows no faster than someone types.
        w.run(150_000);
        assert!(w.saw(1, &Event::Clash(w.pcs[1].me.device)));
        let all: Vec<_> = ["one".to_owned()]
            .into_iter()
            .chain((0..before).map(|i| format!("before {i}")))
            .chain((0..after).map(|i| format!("after {i}")))
            .collect();
        w.groups(&[&[0, 2]]);
        w.run(150_000);
        w.groups(&[&[2, 3]]);
        w.run(150_000);
        // Erin is new, and Bob's old copy is put back once more. Neither meets anyone who wrote on it or was there.
        let i = w.invite(3, true);
        w.pcs.push(Pc::new("Erin"));
        w.join_with(4, 3, &i);
        w.run(150_000);
        let p = &mut w.pcs[1];
        p.store = again;
        p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
        w.groups(&[&[1, 3]]);
        w.run(150_000);
        for i in 0..5 {
            let lacks: Vec<_> = all.iter().filter(|t| !w.texts(i).contains(t)).collect();
            assert!(lacks.is_empty(), "{before} before, {after} after: {} lacks {lacks:?}", w.pcs[i].name);
        }
    }
}

#[test]
fn a_chain_that_goes_two_ways_stops() {
    let mut w = World::room(&["Carol", "Mallory", "Alice"]);
    w.run(12_000);
    w.say(1, "one");
    w.run(500);
    let copy = Store::in_memory().unwrap();
    w.pcs[1].store.copy_to(&copy, true).unwrap();
    w.groups(&[&[0, 1]]);
    w.say(1, "yes");
    w.run(500);
    w.groups(&[]);
    let (n, id) = (w.pcs[1].room.as_ref().unwrap().n, w.pcs[1].room.as_ref().unwrap().id);
    let p = &mut w.pcs[1];
    p.store = copy;
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    w.groups(&[&[1, 2]]);
    w.say(1, "no");
    w.run(500);
    w.groups(&[&[0, 2]]);
    w.run(2000);
    let d = w.pcs[1].me.device;
    for i in [0, 2] {
        assert!(w.saw(i, &Event::Clash(d)), "{} noticed", w.pcs[i].name);
        assert_eq!(BTreeSet::from_iter(w.texts(i)), BTreeSet::from(["one", "yes", "no"].map(str::to_owned)));
    }
}

/// History comes in pieces, the newest first. The older ones may not queue up behind it as if they had just been typed.
/// A clock that is ahead for a while neither hides what came in the meantime nor goes on dating messages.
#[test]
fn a_clock_that_was_ahead_hides_nothing() {
    const HOUR: i64 = 3_600_000;
    let mut w = World::room(&["Kit", "Lou"]);
    w.say(0, "one");
    w.run(1000);
    w.pcs[1].off = 3 * HOUR;
    w.say(1, "two");
    w.run(1000);
    w.say(0, "three");
    w.run(1000);
    w.agree_on(&[0, 1], &["one", "two", "three"]);
    w.pcs[1].off = 48 * HOUR;
    w.say(0, "four");
    w.run(1000);
    w.say(1, "in two days");
    w.run(1000);
    assert_eq!(w.texts(0), ["one", "two", "three", "four"]);
    assert_eq!(w.texts(1), ["one", "two", "three", "four", "in two days"]);

    // The clock is right again. What Lou said for the day after tomorrow stays on their own screen.
    w.pcs[1].off = 0;
    w.with(1, |r, cx| r.clock_went_back(cx)).unwrap();
    assert_eq!(w.texts(1), ["one", "two", "three", "four", "in two days"]);
    w.say(0, "five");
    w.run(1000);
    w.say(1, "six");
    w.run(1000);
    assert_eq!(w.texts(0), ["one", "two", "three", "four", "five", "six"]);
    assert_eq!(w.texts(1), ["one", "two", "three", "four", "five", "six", "in two days"]);
    for p in &w.pcs {
        let all = p.store.after(p.room.as_ref().unwrap().n, (Moment::default(), Hash::ZERO), w.now, 100).unwrap();
        assert!(all.iter().all(|o| o.shows <= w.now && o.link.at.ms < w.now + 3 * HOUR || o.shows < o.link.at.ms));
    }

    // The same if Warble was closed when it was put right.
    w.pcs[1].off = 5 * HOUR;
    w.say(1, "seven");
    w.run(1000);
    w.say(0, "eight");
    w.run(1000);
    let p = &mut w.pcs[1];
    p.off = 0;
    let (n, id) = p.room.as_ref().map(|r| (r.n, r.id)).unwrap();
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    assert_eq!(w.texts(1)[6..], ["seven", "eight", "in two days"]);
}

/// A computer whose clock is hours off, as when another system on it takes the same clock for local time, gets the keys like
/// any other. That stays so when the clock is put right a moment after, or goes wrong later.
#[test]
fn someone_whose_clock_is_wrong_gets_the_keys() {
    const HOUR: i64 = 3_600_000;
    for off in [-30, -5, -1, 1, 5, 20] {
        for then in [off, 0, -off] {
            let mut w = World::room(&["Carol", "Bob"]);
            w.pcs.push(Pc::new("Alice"));
            w.pcs[2].off = off * HOUR;
            w.join(2, 0);
            w.connect(2, 1);
            // Her clock is set again before she has the keys, while she waits for them, or once she has them.
            let wait = [0, 300, 3000][(off + then).rem_euclid(3) as usize];
            w.run(wait);
            w.pcs[2].off = then * HOUR;
            if then < off {
                w.with(2, |r, cx| r.clock_went_back(cx)).unwrap();
            }
            w.run(15_000);
            let what = format!("first {off} h, after {wait} ms {then} h");
            assert!(w.pcs[2].room.as_ref().unwrap().is_in(), "{what}: she is not in");
            w.agree(&[0, 1, 2]);
            // She may need them once more, and by then the others' clocks were set, too.
            w.pcs[0].off = off * HOUR;
            w.with(2, |r, cx| r.begin_again(cx)).unwrap();
            w.run(30_000);
            assert!(w.pcs[2].room.as_ref().unwrap().is_in(), "{what}: she is not in again");
            w.agree(&[0, 1, 2]);
        }
    }
}

/// While someone's clock is ahead, everything is dated after it. A newcomer still gets nothing from before they came.
#[test]
fn a_clock_that_is_ahead_shows_newcomers_nothing_old() {
    for approve in [false, true] {
        let mut w = World::room(&["Carol", "Bob"]);
        w.act(0, Act::Set(Setting::Approve(approve)));
        w.pcs[1].off = 20 * 3_600_000;
        w.say(1, "my clock is wrong");
        w.run(1000);
        w.say(0, "a secret");
        w.run(1000);
        w.pcs.push(Pc::new("Alice"));
        w.join(2, 0);
        w.run(1000);
        if approve {
            w.act(0, Act::LetIn { who: w.id(2), yes: true });
        }
        w.connect(2, 1);
        w.run(2000);
        w.groups(&[&[0, 1]]);
        w.say(0, "for all of you");
        w.run(1000);
        w.groups(&[&[0, 1, 2]]);
        w.run(2000);
        w.say(1, "welcome");
        w.run(3000);
        w.agree(&[0, 1, 2]);
        assert_eq!(w.texts(2), ["for all of you", "welcome"]);
    }
}

/// Someone whose clock is wrong by days or years makes a room. Whatever the others say there gets to them, and once the
/// clock is right, whatever they say gets to the others, also after a while without a link.
#[test]
fn a_room_made_by_a_clock_that_is_far_off_loses_nothing() {
    const DAY: i64 = 86_400_000;
    for days in [-730, -3, 3, 8, 730] {
        for (closed, quiet) in [(false, false), (false, true), (true, false), (true, true)] {
            let what = format!("{days} days, closed: {closed}, quiet: {quiet}");
            let mut w = World::room(&["Eve"]);
            w.pcs[0].off = days * DAY;
            let p = &mut w.pcs[0];
            let cx = Cx { store: &p.store, me: &p.me, now: w.now + p.off, tick: w.now };
            p.room = Some(Room::create(cx, Kind::Room).unwrap());
            w.say(0, "nobody else is here yet");
            w.pcs.push(Pc::new("Dan"));
            w.pcs.push(Pc::new("Fay"));
            w.run(1000);
            w.join(1, 0);
            w.run(3000);
            w.say(1, "Dan, live");
            w.run(1000);
            w.cut(0, 1);
            w.say(1, "Dan, apart");
            if !quiet {
                w.say(0, "Eve, apart");
            }
            w.run(1000);
            w.connect(0, 1);
            w.run(3000);
            let has = |w: &World, i: usize, x: &str| w.texts(i).iter().any(|t| t == x);
            for text in ["Dan, live", "Dan, apart"] {
                assert!(has(&w, 0, text) || days < 0, "{what}: Eve lacks {text}");
            }
            w.cut(0, 1);
            w.pcs[0].off = 0;
            if closed {
                let p = &mut w.pcs[0];
                let (n, id) = p.room.as_ref().map(|r| (r.n, r.id)).unwrap();
                p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
            } else if days > 0 {
                w.with(0, |r, cx| r.clock_went_back(cx)).unwrap();
            }
            w.say(0, "Eve, put right");
            w.say(1, "Dan, still apart");
            w.run(1000);
            w.connect(0, 1);
            w.run(3000);
            // Nobody who comes now gets what was said before.
            w.join(2, 0);
            w.run(3000);
            w.cut(0, 2);
            w.say(0, "Eve, to both");
            w.run(1000);
            w.connect(0, 2);
            w.run(3000);
            for i in [0, 1] {
                for text in ["Dan, live", "Dan, apart", "Eve, put right", "Dan, still apart", "Eve, to both"] {
                    assert!(has(&w, i, text), "{what}: {} lacks {text}", w.pcs[i].name);
                }
            }
            assert!(!has(&w, 1, "nobody else is here yet"), "{what}");
            assert_eq!(w.texts(2), ["Eve, to both"], "{what}");
        }
    }
}

/// Someone whose clock was far ahead lets a newcomer in, and only hears later what somebody else, whose clock was just as
/// far ahead, had said before that. The newcomer doesn't get it, but does get what that person says from then on.
#[test]
fn nobody_gets_the_past_through_a_clock_that_was_far_ahead() {
    const DAY: i64 = 86_400_000;
    for (days, closed) in [(3, false), (3, true), (730, false), (730, true)] {
        let what = format!("{days} days, closed: {closed}");
        let mut w = World::room(&["Eve"]);
        let p = &mut w.pcs[0];
        p.off = days * DAY;
        let cx = Cx { store: &p.store, me: &p.me, now: w.now + p.off, tick: w.now };
        p.room = Some(Room::create(cx, Kind::Room).unwrap());
        for name in ["Carl", "Gil", "Dan"] {
            w.pcs.push(Pc::new(name));
        }
        w.pcs[1].off = days * DAY + 1000;
        w.run(1000);
        w.join(1, 0);
        w.run(1000);
        w.join(2, 0);
        w.run(3000);
        w.say(1, "Carl, known");
        w.run(1000);
        for i in [1, 2] {
            w.cut(i, 0);
        }
        w.cut(1, 2);
        w.say(1, "Carl, before Dan");
        w.say(2, "Gil, before Dan");
        w.run(1000);
        w.join(3, 0);
        for i in [1, 2] {
            w.cut(i, 3);
        }
        w.run(3000);
        w.cut(3, 0);
        for i in [0, 1] {
            w.pcs[i].off = 0;
        }
        if closed {
            let p = &mut w.pcs[0];
            let (n, id) = p.room.as_ref().map(|r| (r.n, r.id)).unwrap();
            p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
        } else {
            w.with(0, |r, cx| r.clock_went_back(cx)).unwrap();
        }
        w.run(100_000);
        for i in [1, 2] {
            w.connect(i, 0);
        }
        w.run(3000);
        let (eve, carl) = (&w.pcs[0], &w.pcs[1].me.device);
        let has =
            |o: warble_sync::store::Op| matches!(o.what, Some(What::Say { text, .. }) if text == "Carl, before Dan");
        let all = eve.store.said_by(eve.room.as_ref().unwrap().n, &[*carl], 0, i64::MAX).unwrap();
        assert!(all.into_iter().any(has), "{what}");
        w.with(1, |r, cx| r.clock_went_back(cx)).unwrap();
        w.say(1, "Carl, later");
        w.say(2, "Gil, later");
        w.run(1000);
        for i in [1, 2] {
            w.cut(i, 0);
        }
        w.connect(3, 0);
        w.run(3000);
        let mut has = all_texts(&w, 3);
        has.sort();
        assert_eq!(has, ["Carl, later", "Gil, later"], "{what}");
    }
}

/// Someone whose clock was days off for a while still has a past for those who weren't there.
#[test]
fn a_clock_that_was_wrong_keeps_nobody_from_the_past() {
    const HOUR: i64 = 3_600_000;
    let mut w = World::room(&["Rhea", "Sol", "Tess"]);
    w.groups(&[&[0, 1]]);
    for (off, text) in [(0, "one"), (48, "two"), (0, "three"), (-72, "four"), (48, "five"), (0, "six")] {
        w.pcs[1].off = off * HOUR;
        w.say(1, text);
        w.run(60_000);
    }
    w.connect(2, 0);
    w.run(3000);
    // What is dated for the day after tomorrow waits until tomorrow, for everyone.
    for i in [0, 2] {
        assert_eq!(w.texts(i), ["four", "one", "three", "six"]);
    }
    w.now += 48 * HOUR;
    w.run(1000);
    for i in [0, 2] {
        assert_eq!(w.texts(i), ["four", "one", "three", "six", "two", "five"]);
    }
}

/// Everyone's messages are dated after those of someone whose clock is ahead, but they say when they were written. So
/// they show the right time also where they arrive much later.
#[test]
fn a_wrong_clock_changes_the_time_of_nobody_else() {
    const HOUR: i64 = 3_600_000;
    for off in [3, 20, 48] {
        let mut w = World::room(&["Rhea", "Sol", "Tess"]);
        w.groups(&[&[0, 1]]);
        let mut said = vec![];
        for (i, off, text) in
            [(0, 0, "one"), (1, off, "two"), (0, 0, "three"), (1, 0, "four"), (0, 0, "five"), (0, 0, "six")]
        {
            w.pcs[1].off = off * HOUR;
            w.say(i, text);
            said.push((text.to_owned(), w.now));
            w.run(10 * 60_000);
        }
        w.run(2 * HOUR);
        w.connect(2, 0);
        w.run(3000);
        for i in [0, 2] {
            let p = &w.pcs[i];
            let all = p.store.after(p.room.as_ref().unwrap().n, (Moment::default(), Hash::ZERO), w.now, 100).unwrap();
            let mut times = vec![];
            for o in &all {
                if let Some(What::Say { text, .. }) = &o.what {
                    times.push((text.clone(), o.link.said().min(o.shows)));
                }
            }
            for (text, time) in &said {
                let Some((_, t)) = times.iter().find(|(t, _)| t == text) else {
                    assert!(text == "two" && off == 48, "{off}: {text} is missing");
                    continue;
                };
                // Whoever comes later can't know by how much Sol's clock was wrong.
                assert!((t - time).abs() < 5000 || text == "two" && i == 2, "{off}: {text} is off by {}", t - time);
            }
        }
    }
}

/// What someone said until they were removed goes with them, even if their clock was ahead.
#[test]
fn a_removal_clears_what_is_dated_ahead() {
    let mut w = World::room(&["Carol", "Bob", "Mallory"]);
    w.say(0, "hello");
    w.run(1000);
    let since = w.now;
    w.pcs[2].off = 20 * 3_600_000;
    w.say(2, "junk");
    w.say(2, "more junk");
    w.run(2000);
    assert_eq!(w.texts(1).len(), 3);
    let who = vec![w.id(2)];
    let last = w.pcs[0].room.as_ref().unwrap().last_of(&w.pcs[0].me, &who);
    w.act(0, Act::Remove { who, last, since: Some(since) });
    w.run(2000);
    w.agree_on(&[0, 1], &["hello"]);
}

#[test]
fn a_long_history_shows_at_once() {
    let mut w = World::room(&["Carol", "Bob"]);
    w.pcs.push(Pc::new("Alice"));
    w.act(0, Act::Set(Setting::History(true)));
    let long = "x".repeat(4000);
    let said: Vec<String> = (0..300).map(|n| format!("{n} {long}")).collect();
    for t in &said {
        w.say(0, t);
        w.now += 1100;
    }
    w.run(1000);
    let i = w.invite(0, true);
    w.join_with(2, 0, &i);
    w.connect(2, 1);
    w.run(5000);
    let got: Vec<String> = w.texts(2).iter().map(|t| t[..4].trim_end_matches(['x', ' ']).to_owned()).collect();
    let all: Vec<String> = (0..300).map(|n| n.to_string()).collect();
    assert_eq!(got, all);
}

/// Behind a slow line, whoever comes back sees the newest messages soon, and doesn't have to wait for the older ones first.
#[test]
fn the_newest_messages_come_first_over_a_slow_line() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.groups(&[&[0, 1]]);
    let long = "x".repeat(1000);
    for n in 0..300 {
        w.say(0, &format!("{n} {long}"));
        w.now += 1100;
    }
    w.run(1000);
    w.rate = 65_000;
    w.groups(&[&[0, 1, 2]]);
    let start = w.now;
    while !w.texts(2).iter().any(|t| t.starts_with("299 ")) {
        w.run(20);
        assert!(w.now - start < 20_000, "the newest one never comes");
    }
    let (after, many) = (w.now - start, w.texts(2).len());
    assert!(after < 2000, "the newest one comes after {after} ms");
    assert!((10..300).contains(&many), "{many} come with it");
    w.run(60_000);
    assert_eq!(w.texts(2), w.texts(0));
}

/// Whoever is removed may say something before they hear of it. If the same device comes back later, that is a piece of its
/// chain that never counts, and nobody may ask for it over and over.
#[test]
fn what_was_said_after_a_removal_is_not_asked_for_forever() {
    let mut w = World::room(&["Carol", "Bob", "Dice"]);
    w.say(2, "before");
    w.run(12_000);
    w.groups(&[&[0, 1]]);
    w.remove(0, 2);
    w.run(1000);
    w.say(2, "too late");
    w.say(2, "really");
    w.run(12_000);
    w.join(2, 0);
    w.act(0, Act::LetIn { who: w.id(2), yes: true });
    w.groups(&[&[0, 1, 2]]);
    w.run(12_000);
    let sent = w.sent;
    w.run(5000);
    assert!(w.sent - sent < 60, "{} messages in 5 seconds in which nobody says anything", w.sent - sent);
    w.say(2, "back again");
    w.run(1000);
    w.agree(&[0, 1, 2]);
    for i in [0, 1] {
        assert_eq!(w.texts(i), ["before", "back again"], "{}", w.pcs[i].name);
    }
    let sent = w.sent;
    w.run(5000);
    assert!(w.sent - sent < 60, "{} messages in 5 seconds after that", w.sent - sent);
}

/// The same for whoever is linked to the removed device and doesn't take what it said after that, and for a chain that went
/// two ways.
#[test]
fn what_does_not_count_is_not_asked_for_forever() {
    let mut w = World::room(&["Carol", "Mallory", "Alice"]);
    w.run(12_000);
    w.say(1, "one");
    w.run(500);
    let copy = Store::in_memory().unwrap();
    w.pcs[1].store.copy_to(&copy, true).unwrap();
    w.groups(&[&[0, 1]]);
    w.say(1, "yes");
    w.say(1, "yes yes");
    w.run(500);
    w.groups(&[]);
    let (n, id) = (w.pcs[1].room.as_ref().unwrap().n, w.pcs[1].room.as_ref().unwrap().id);
    let p = &mut w.pcs[1];
    p.store = copy;
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    w.groups(&[&[1, 2]]);
    for t in ["no", "no no", "never"] {
        w.say(1, t);
    }
    w.run(500);
    w.groups(&[&[0, 1, 2]]);
    w.run(12_000);
    let sent = w.sent;
    w.run(5000);
    assert!(w.sent - sent < 60, "{} messages in 5 seconds in which nobody says anything", w.sent - sent);
}

/// A random schedule: six people who meet in changing groups, talk, change roles and remove someone. It always ends with
/// everyone together, and everyone who is left then has the same room.
fn schedule(seed: u64) {
    let mut rng = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut roll = move |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 20) as usize % n
    };
    let mut w = World::room(&["Carol", "Bob", "Alice", "Dave", "Erin", "Frank"]);
    w.act(0, Act::Role { who: w.id(1), role: Role::Admin });
    w.run(12_000);
    let inside = |w: &World, by: usize, who: usize| w.role(by, who).is_some();
    let mut said = 0;
    for step in 0..14 {
        // Everyone lands in one of three places, and not everyone there finds everyone else.
        let mut places: [Vec<usize>; 3] = Default::default();
        for i in 0..6 {
            places[roll(3)].push(i);
        }
        let groups: Vec<&[usize]> = places.iter().map(Vec::as_slice).collect();
        w.groups(&groups);
        for p in &places {
            if p.len() > 3 {
                w.cut(p[0], p[p.len() - 1]);
            }
        }
        w.run(500 + roll(3) as i64 * 8000);
        let i = roll(6);
        if inside(&w, i, i) && i < 2 {
            w.say(i, &format!("{} {step}", w.pcs[i].name));
            said += 1;
        }
        let who = 2 + roll(4);
        match roll(6) {
            0 | 1 => {
                let new = if w.role(0, who) == Some(Role::Admin) { Role::Member } else { Role::Admin };
                if inside(&w, 0, who) {
                    w.act(0, Act::Role { who: w.id(who), role: new });
                }
            }
            2 => w.act(1, Act::Set(Setting::Limit(50 + step))),
            3 if w.role(1, who) == Some(Role::Member) => w.remove(1, who),
            4 => {
                // Someone lets in a stranger, who may have to wait if a split is mended.
                let by = roll(6);
                if inside(&w, by, by) && w.pcs.len() < 9 {
                    let n = w.pcs.len();
                    w.pcs.push(Pc::new(["Grace", "Heidi", "Ivan"][n - 6]));
                    w.join(n, by);
                }
            }
            _ => {}
        }
        w.run(300);
    }
    let all: Vec<usize> = (0..w.pcs.len()).collect();
    w.groups(&[&all]);
    w.run(90_000);
    let left: Vec<usize> = all.iter().copied().filter(|i| inside(&w, 0, *i)).collect();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.agree(&left))).is_err() {
        w.show(&format!("seed {seed}"));
        w.run(60_000);
        w.show("a minute later");
        panic!("seed {seed}");
    }
    assert_eq!(w.texts(0).len(), said, "seed {seed}");
    for i in left.into_iter().filter(|i| *i < 6) {
        assert_eq!(w.texts(i), w.texts(0), "seed {seed}, {}", w.pcs[i].name);
    }
}

/// Runs a few schedules, or as many as `SEEDS` says, from `FROM` on. The keys differ each time, so a seed only fixes who
/// does what when.
fn schedules(part: u64) {
    let number = |name, or| std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(or);
    let (n, from) = (number("SEEDS", 8), number("FROM", 0));
    let failed: Vec<u64> = (from..from + n)
        .filter(|s| s % 4 == part)
        .filter(|s| std::panic::catch_unwind(|| schedule(*s)).is_err())
        .collect();
    assert!(failed.is_empty(), "these ended up different: {failed:?}");
}

#[test]
fn staggered_schedules_end_up_the_same_1() {
    schedules(0);
}

#[test]
fn staggered_schedules_end_up_the_same_2() {
    schedules(1);
}

#[test]
fn staggered_schedules_end_up_the_same_3() {
    schedules(2);
}

#[test]
fn staggered_schedules_end_up_the_same_4() {
    schedules(3);
}

impl World {
    /// Whoever `who` has among those with the keys.
    fn holders(&self, who: usize) -> BTreeSet<Hash> {
        let r = self.pcs[who].room.as_ref().unwrap();
        (0..64).filter_map(|n| r.at(n)).collect()
    }
}

/// Someone gave way to another part of a split room before they had heard of every note, but their own part goes on. The
/// others count them as one of those with the keys, so they have to go on with them by themselves.
#[test]
fn whoever_gave_way_too_early_goes_on() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
    w.groups(&[&[0, 1, 2]]);
    w.with(3, |r, _| r.give_way());
    w.say(0, "meanwhile");
    w.with(1, |r, cx| r.renew(cx)).unwrap();
    w.run(3000);
    assert!(!w.pcs[3].room.as_ref().unwrap().is_in());
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(5000);
    w.agree_on(&[0, 1, 2, 3], &["meanwhile"]);
}

/// The same, but someone was removed meanwhile. They get nothing from whoever goes on with the keys from before that.
#[test]
fn whoever_goes_on_does_not_bring_back_someone_removed() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
    w.groups(&[&[0, 1], &[2, 3]]);
    w.with(3, |r, _| r.give_way());
    w.remove(0, 2);
    w.run(12_000);
    let (old, cleo) = (w.pcs[3].room.as_ref().unwrap().epoch(), w.pcs[2].me.device);
    assert!(!w.holders(0).contains(&cleo));
    // Dave still has a link to Cleo when he hears of it.
    w.groups(&[&[0, 1, 3]]);
    w.connect(2, 3);
    let mut said = 0;
    for _ in 0..500 {
        w.run(20);
        let knows = w.role(3, 2).is_none();
        if knows && said < 3 {
            w.say(3, &format!("secret {said}"));
            said += 1;
        }
        assert!(!w.holders(0).contains(&cleo) && !w.holders(1).contains(&cleo), "Cleo came back");
    }
    assert_eq!(said, 3);
    w.agree(&[0, 1, 3]);
    assert_ne!(w.pcs[3].room.as_ref().unwrap().epoch(), old);
    assert_eq!(w.texts(0).len(), 3);
    assert!(w.texts(2).is_empty(), "Cleo got {:?}", w.texts(2));
}

/// Someone was removed and let in again after they gave way. Their keys from before the removal never count again.
#[test]
fn keys_from_before_a_removal_stay_given_up() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
    w.groups(&[&[0, 1, 2]]);
    let old = w.pcs[3].room.as_ref().unwrap().epoch();
    w.remove(0, 3);
    w.run(12_000);
    w.with(3, |r, _| r.give_way());
    w.join(3, 0);
    w.act(0, Act::LetIn { who: w.id(3), yes: true });
    w.groups(&[&[0, 1, 2, 3]]);
    for _ in 0..1000 {
        let r = w.pcs[3].room.as_ref().unwrap();
        assert!(!r.is_in() || r.epoch() != old, "Dave went on with keys from before");
        w.run(20);
    }
    w.agree(&[0, 1, 2, 3]);
}

/// What comes while the disk is full isn't stored, and has to be asked for again once there is room.
#[test]
fn what_came_while_the_disk_was_full_comes_back() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.say(0, "before");
    w.run(3000);
    room::has_failed();
    w.pcs[1].store.set_full(true).unwrap();
    // Each is larger than a page, so none of them fits.
    let long: Vec<String> = (0..4).map(|n| format!("{n} {}", "word ".repeat(4000))).collect();
    let mut failed = 0;
    for (n, text) in long.iter().enumerate() {
        w.say(0, text);
        w.now += 20;
        while let Some((_, from, to, m)) = w.wire.pop_front() {
            let d = w.pcs[from].me.device;
            if w.with(to, |r, cx| r.receive(cx, d, m)).is_err() {
                failed += 1;
                assert!(room::has_failed());
                if n % 2 == 0 {
                    w.with(to, |r, cx| r.read_again(cx)).unwrap();
                }
            }
        }
        assert!(w.with(1, |r, cx| r.say(cx, &What::text("mine ".repeat(4000)))).is_err() && room::has_failed());
        w.with(1, |r, cx| r.read_again(cx)).unwrap();
    }
    assert!(failed >= 4, "{failed}");
    assert_eq!(w.texts(1), ["before"]);
    w.pcs[1].store.set_full(false).unwrap();
    w.say(0, "after");
    w.say(1, "I was full");
    w.run(40_000);
    assert_eq!(w.texts(0).len(), 7);
    assert_eq!(w.texts(1), w.texts(0));
}

/// A change of the keys can't be stored, but what comes right after it could be. On the disk, that would be keys which
/// go with nothing, so nothing is written until the room was read again.
#[test]
fn keys_that_could_not_be_stored_rest() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.say(0, "before");
    w.run(3000);
    room::has_failed();
    let epoch = w.with(1, |r, _| r.epoch());
    w.pcs[1].store.set_full(true).unwrap();
    assert!(w.with(1, |r, cx| r.renew(cx)).is_err() && room::has_failed());
    assert_ne!(w.with(1, |r, _| r.epoch()), epoch, "it stopped before it changed anything");
    w.pcs[1].store.set_full(false).unwrap();
    let saved = |w: &World| w.pcs[1].store.group(w.pcs[1].room.as_ref().unwrap().n).unwrap();
    let was = saved(&w);
    assert!(matches!(w.with(1, |r, cx| r.say(cx, &What::text("too early"))), Err(RoomError::Rests)));
    w.now += 20;
    let ana = w.pcs[0].me.device;
    w.say(0, "hello");
    while let Some((_, _, to, m)) = w.wire.pop_front() {
        let _ = w.with(to, |r, cx| r.receive(cx, ana, m));
    }
    assert!(saved(&w) == was, "half of the new keys were stored");
    w.with(1, |r, cx| r.read_again(cx)).unwrap();
    assert_eq!(w.with(1, |r, _| r.epoch()), epoch);
    w.run(40_000);
    w.say(1, "I was full");
    w.run(3000);
    w.agree_on(&[0, 1], &["before", "hello", "I was full"]);
}

/// Ben can't store what Ana says. If he took it for stored, he would tell Cy that he has it and then never ask again.
#[test]
fn nobody_hears_of_what_could_not_be_stored() {
    let mut w = World::room(&["Ana", "Ben", "Cy"]);
    w.run(3000);
    w.cut(0, 2);
    w.cut(1, 2);
    w.run(3000);
    room::has_failed();
    // There could be space inside the file otherwise.
    w.pcs[1].store.shrink().unwrap();
    w.pcs[1].store.set_full(true).unwrap();
    w.say(0, &"word ".repeat(4000));
    w.now += 20;
    let ana = w.pcs[0].me.device;
    while let Some((_, _, to, m)) = w.wire.pop_front() {
        let _ = w.with(to, |r, cx| r.receive(cx, ana, m));
    }
    assert!(room::has_failed() && w.pcs[1].room.as_ref().unwrap().rests());
    w.pcs[1].store.set_full(false).unwrap();
    w.connect(1, 2);
    w.run(900);
    assert_eq!(w.texts(2).len(), 0);
    w.with(1, |r, cx| r.read_again(cx)).unwrap();
    w.run(40_000);
    assert_eq!((w.texts(1).len(), w.texts(2).len()), (1, 1));
}

/// A room whose keys are gone begins again, or stays as it was until there is space on the disk for that.
#[test]
fn a_room_begins_again_or_not_at_all() {
    let mut w = World::room(&["Ana"]);
    let n = w.pcs[0].room.as_ref().unwrap().n;
    // As after a backup came back.
    w.pcs[0].store.clear_group(n).unwrap();
    w.pcs[0].store.shrink().unwrap();
    w.with(0, |r, cx| r.read_again(cx)).unwrap();
    w.pcs[0].store.set_full(true).unwrap();
    assert!(w.with(0, |r, cx| r.begin_again(cx)).is_err());
    w.pcs[0].store.set_full(false).unwrap();
    assert!(!w.with(0, |r, _| r.is_in()) && w.pcs[0].store.group(n).unwrap().is_empty());
    w.with(0, |r, cx| r.read_again(cx).and_then(|()| r.begin_again(cx))).unwrap();
    assert!(w.with(0, |r, _| r.is_in()) && !w.pcs[0].store.group(n).unwrap().is_empty());
}

/// Someone floods the room, is removed with all of it, and let in again. What they say then shows at once.
#[test]
fn whoever_comes_back_after_a_flood_is_heard() {
    let mut w = World::room(&["Ana", "Ben", "Cy"]);
    for n in 0..300 {
        w.say(1, &n.to_string());
        w.run(20);
    }
    w.run(1000);
    assert!(w.texts(0).len() < 40, "{} of them show already", w.texts(0).len());
    let who = vec![w.id(1)];
    let last = w.pcs[0].room.as_ref().unwrap().last_of(&w.pcs[0].me, &who);
    w.act(0, Act::Remove { who, last, since: Some(START) });
    w.run(3000);
    w.join(1, 0);
    // Whoever was removed waits until someone says yes.
    w.act(0, Act::LetIn { who: w.id(1), yes: true });
    w.run(3000);
    w.say(1, "sorry");
    w.run(1000);
    for i in [0, 2] {
        assert_eq!(w.texts(i), ["sorry"], "{}", w.pcs[i].name);
    }
}

/// Everyone who is here lets go of the keys, as after new recovery codes, so nobody can let anyone in. Those who are here go
/// on with new keys, and whoever still has the old ones finds back to them.
#[test]
fn a_room_that_nobody_has_the_keys_of() {
    for away in [false, true] {
        for slow in 0..4 {
            let mut w = World::room(&["Ana", "Ben", "Cy"]);
            w.slow = slow;
            w.say(0, "before");
            w.run(3000);
            if away {
                w.cut(0, 2);
                w.cut(1, 2);
            }
            for i in 0..if away { 2 } else { 3 } {
                w.with(i, |r, cx| r.begin_again(cx)).unwrap();
            }
            w.run(1000);
            w.say(1, "with no keys");
            let is_in = |w: &mut World, i: usize| w.with(i, |r, _| r.is_in());
            w.run(if away { 40_000 } else { 25_000 });
            assert_eq!((is_in(&mut w, 0), is_in(&mut w, 1)), (!away, !away), "slow {slow}");
            if away {
                // Someone who isn't here may have the keys, so it takes longer until they do without them.
                w.run(50_000);
                assert!(is_in(&mut w, 0) && is_in(&mut w, 1), "slow {slow}");
                w.say(0, "with new keys");
                w.say(2, "with old keys");
                w.run(5000);
                w.connect(0, 2);
                w.run(60_000);
            }
            w.say(2, "after");
            w.run(5000);
            w.agree(&[0, 1, 2]);
            let mut texts = vec!["after", "before", "with no keys"];
            if away {
                texts.extend(["with new keys", "with old keys"]);
                texts.sort_unstable();
            }
            for i in 0..3 {
                let mut got = w.texts(i);
                got.sort();
                assert_eq!(got, texts, "{i}, slow {slow}");
            }
        }
    }
}

/// Ana took a new recovery code while Ben was away, and calls him as the device that she had before. He says nothing about
/// the room's keys to that one, but that doesn't mean that he has none.
#[test]
fn whoever_talks_to_the_old_device_may_have_the_keys() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.run(3000);
    w.cut(0, 1);
    for i in [0, 1] {
        w.with(i, |r, cx| r.begin_again(cx)).unwrap();
    }
    w.connect(0, 1);
    let ben = w.pcs[1].me.device;
    w.with(0, |r, _| r.knows_former(&ben));
    w.run(8000);
    assert!(!w.with(0, |r, _| r.is_in()));
    // Now he knows her as who she is, and says the same.
    w.cut(0, 1);
    w.connect(0, 1);
    w.run(8000);
    assert!(w.with(0, |r, _| r.is_in()) && w.with(1, |r, _| r.is_in()));
}

/// Ben asks for the keys, and then his Warble starts anew. What he asked with is gone, so an answer to that is of no use to
/// him, and he gets another one soon.
#[test]
fn whoever_starts_anew_while_waiting_for_the_keys() {
    for gone in [0, 150] {
        for after in (0..=600).step_by(60) {
            for new in [false, true] {
                let mut w = World::room(&["Ana", "Cy"]);
                w.pcs.push(Pc::new("Ben"));
                w.join(2, 0);
                w.connect(2, 1);
                if !new {
                    w.run(3000);
                    w.with(2, |r, cx| r.begin_again(cx)).unwrap();
                }
                w.run(after);
                w.groups(&[&[0, 1]]);
                w.run(gone);
                let p = &mut w.pcs[2];
                let (n, id) = p.room.as_ref().map(|r| (r.n, r.id)).unwrap();
                p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
                w.groups(&[&[0, 1, 2]]);
                w.run(8000);
                let what = format!("gone for {gone} ms after {after} ms, new: {new}");
                assert!(w.with(2, |r, _| r.is_in()), "{what}");
                w.agree(&[0, 1, 2]);
            }
        }
    }
}

/// The same, but he never lets the new one in, and the link comes and goes. That can't hold up the room forever.
#[test]
fn whoever_talks_to_the_old_device_for_too_long() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.run(3000);
    w.cut(0, 1);
    for i in [0, 1] {
        w.with(i, |r, cx| r.begin_again(cx)).unwrap();
    }
    for minute in 0..7 {
        w.connect(0, 1);
        for (i, other) in [(0, 1), (1, 0)] {
            let d = w.pcs[other].me.device;
            w.with(i, |r, _| r.knows_former(&d));
        }
        w.run(50_000);
        assert_eq!(w.with(0, |r, _| r.is_in()), minute > 4, "minute {minute}");
        w.cut(0, 1);
        w.run(10_000);
    }
}

/// He was gone for long, and she is still waiting. Once he is back, she gives him the same time again.
#[test]
fn whoever_talks_to_the_old_device_after_a_long_time() {
    let mut w = World::room(&["Ana", "Ben"]);
    w.run(3000);
    w.cut(0, 1);
    for i in [0, 1] {
        w.with(i, |r, cx| r.begin_again(cx)).unwrap();
    }
    for _ in 0..2 {
        w.connect(0, 1);
        for (i, other) in [(0, 1), (1, 0)] {
            let d = w.pcs[other].me.device;
            w.with(i, |r, _| r.knows_former(&d));
        }
        w.run(200_000);
        assert!(!w.with(0, |r, _| r.is_in()));
        w.cut(0, 1);
        w.run(700_000);
        assert!(!w.with(0, |r, _| r.is_in()), "nobody is here to talk to");
    }
}

/// Someone is removed. Over a slow line, the others hear of it long before they have everything that was ahead of it.
#[test]
fn a_removal_goes_ahead_of_everything_else() {
    let mut w = World::room(&["Ana", "Ben", "Cy", "Dan"]);
    w.run(20_000);
    w.rate = 10_000;
    w.with(0, |r, cx| r.renew(cx)).unwrap();
    w.run(100);
    w.remove(0, 3);
    let removal = w.with(0, |r, _| r.members().heads());
    let (from, queue) = (w.now, w.busy[0] - w.now);
    let knows = |w: &World, i: usize| removal.iter().all(|h| w.pcs[i].room.as_ref().unwrap().members().has(h));
    while !(1..3).all(|i| knows(&w, i)) {
        w.run(20);
        assert!(w.now - from < 60_000, "they never hear of it");
    }
    let took = w.now - from;
    assert!(queue > 3000 && took < 2500 && took < queue / 2, "{took} ms, and {queue} ms were ahead of it");
    w.run(60_000);
    w.agree(&[0, 1, 2]);
}

/// Ben missed that Cy was removed, and both have no keys any more. They may begin with new ones, but once Ben hears of the
/// removal, Cy reads nothing more.
#[test]
fn new_keys_are_not_for_whoever_was_removed() {
    for slow in 0..4 {
        let mut w = World::room(&["Ana", "Ben", "Cy"]);
        w.slow = slow;
        w.run(3000);
        w.cut(0, 1);
        w.cut(0, 2);
        w.remove(0, 2);
        for i in [1, 2] {
            w.with(i, |r, cx| r.begin_again(cx)).unwrap();
        }
        w.run(90_000);
        assert!(w.with(1, |r, _| r.is_in()) && w.with(2, |r, _| r.is_in()), "slow {slow}");
        w.say(1, "to both");
        w.run(3000);
        assert!(w.texts(2).contains(&"to both".into()), "slow {slow}");
        w.connect(0, 1);
        w.run(20_000);
        w.say(1, "without Cy");
        w.run(5000);
        w.agree(&[0, 1]);
        assert!(w.texts(0).contains(&"without Cy".into()), "slow {slow}");
        assert!(!w.texts(2).contains(&"without Cy".into()), "slow {slow}");
    }
}

/// Ben, Cy and Di lack the same of what Ana said, and ask each other for it before they ask her.
#[test]
fn whoever_lacks_it_too_says_so() {
    let mut w = World::room(&["Ana", "Ben", "Cy", "Di"]);
    w.run(3000);
    w.slow = 3;
    for n in 0..8 {
        w.say(0, &format!("m{n}"));
        if n != 1 {
            w.wire.retain(|(_, from, ..)| *from != 0);
        }
        w.run(100);
    }
    w.run(10_000);
    assert_eq!((1..4).map(|i| w.texts(i).len()).collect::<Vec<_>>(), [8, 8, 8]);
}

/// Disks fill up and get space again at any moment, while people talk and change their keys.
#[test]
fn disks_come_and_go() {
    for seed in 0..3u64 {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut dice = move |m: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) % m
        };
        let mut w = World::room(&["Ana", "Ben", "Cy", "Di"]);
        w.slow = seed as usize;
        room::has_failed();
        // When each disk has space again, and when each room is to be read again.
        let (mut full, mut due) = ([None; 4], [None; 4]);
        let (end, mut fails) = (w.now + 20_000, 0);
        while w.now < end + 60_000 {
            let calm = w.now >= end;
            for i in 0..4 {
                if full[i].is_some_and(|t| t <= w.now || calm) {
                    full[i] = None;
                    w.pcs[i].store.set_full(false).unwrap();
                } else if !calm && full[i].is_none() && dice(150) == 0 {
                    full[i] = Some(w.now + 20 + dice(2500) as i64);
                    w.pcs[i].store.set_full(true).unwrap();
                }
            }
            let mut look = |w: &World, i: usize| {
                if room::has_failed() {
                    fails += 1;
                    due[i].get_or_insert(w.now + 1000);
                }
            };
            while w.wire.front().is_some_and(|m| m.0 <= w.now) {
                let (_, from, to, m) = w.wire.pop_front().unwrap();
                let d = w.pcs[from].me.device;
                let _ = w.with(to, |r, cx| r.receive(cx, d, m));
                look(&w, to);
            }
            for i in 0..4 {
                let _ = w.with(i, |r, cx| r.tick(cx));
                if !calm && dice(40) == 0 {
                    let text = format!("{} {}", w.now, "word ".repeat(dice(30) as usize));
                    let _ = w.with(i, |r, cx| r.say(cx, &What::text(&text)));
                }
                if !calm && dice(120) == 0 {
                    let _ = w.with(i, |r, cx| r.renew(cx));
                }
                look(&w, i);
            }
            for (i, d) in due.iter_mut().enumerate() {
                if d.is_some_and(|t| t <= w.now) {
                    *d = w.with(i, |r, cx| r.read_again(cx)).is_err().then_some(w.now + 1000);
                    room::has_failed();
                }
            }
            w.now += 20;
        }
        assert!(fails > 20, "{fails}");
        w.agree(&[0, 1, 2, 3]);
        assert!((1..4).all(|i| w.texts(i) == w.texts(0)), "seed {seed}");
    }
}

/// An older version could store a chain that claims messages which never were.
#[test]
fn a_chain_that_claims_too_much_is_mended() {
    let mut w = World::room(&["Ana", "Ben"]);
    let said: Vec<Hash> = (0..6)
        .map(|n| {
            let h = w.say(0, &format!("message {n}"));
            w.run(100);
            h
        })
        .collect();
    w.run(1000);
    let ana = w.pcs[0].me.device;
    for lost in [&said[2..4], &said[4..]] {
        let p = &mut w.pcs[1];
        let r = p.room.as_mut().unwrap();
        lost.iter().for_each(|h| p.store.lose(r.n, h).unwrap());
        assert_eq!(p.store.mended(r.n, &p.store.chains(r.n).unwrap()).unwrap().len(), 1);
        r.read_again(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }).unwrap();
        assert_eq!(p.store.mended(r.n, &p.store.chains(r.n).unwrap()).unwrap().len(), 0);
        assert_eq!(w.texts(1).len(), 4);
        w.run(40_000);
        assert_eq!(
            w.texts(1),
            w.texts(0),
            "{:?}",
            w.pcs[1].store.chains(w.pcs[1].room.as_ref().unwrap().n).unwrap()[&ana]
        );
    }
}

/// In a big room, not everyone is linked with everyone. A newcomer gets the keys at once anyway.
#[test]
fn newcomers_of_a_big_room_are_let_in_at_once() {
    const NAMES: [&str; 14] = ["P0", "P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8", "P9", "P10", "P11", "P12", "P13"];
    let mut w = World::room(&NAMES[..2]);
    w.slow = 3;
    for (i, name) in NAMES.iter().enumerate().skip(2) {
        w.pcs.push(Pc::new(name));
        w.join(i, (i - 1).saturating_sub(i % 3));
        (1..=4.min(i)).for_each(|back| w.connect(i, i - back));
        w.run(3000);
        assert!(w.pcs[i].room.as_ref().unwrap().is_in(), "{name} waits");
    }
}

/// Whoever is asked for the keys may leave that to someone who doesn't know yet that anyone waits.
#[test]
fn a_newcomer_does_not_wait_for_a_link_that_just_came_up() {
    for ms in [40, 100, 160, 240] {
        let mut w = World::room(&["Carol", "Bob"]);
        w.cut(0, 1);
        w.pcs.push(Pc::new("Alice"));
        w.join(2, 1);
        w.run(ms);
        w.connect(0, 1);
        w.run(3000);
        assert!(w.pcs[2].room.as_ref().unwrap().is_in(), "after {ms} ms");
    }
}

/// Whoever lets someone in may greet them before they have the room, and then nothing of that gets there.
#[test]
fn a_newcomer_is_greeted_again_once_they_have_the_room() {
    let mut w = World::room(&["Alice"]);
    w.pcs.push(Pc::new("Bob"));
    let i = w.invite(0, false);
    w.let_in(1, 0, &i);
    let (alice, bob) = (w.pcs[0].me.device, w.pcs[1].me.device);
    w.with(0, |r, cx| r.link_up(cx, bob));
    // By then she has new keys and nothing more to say.
    w.run(8000);
    w.with(0, |r, _| r.is_unknown_to(&bob));
    w.links.insert((0, 1));
    w.learn(1, 0);
    w.with(1, |r, cx| r.link_up(cx, alice));
    w.run(3000);
    assert!(w.pcs[1].room.as_ref().unwrap().is_in(), "Bob waits");
}

/// Someone who was removed and still has a link can't fill the room's list, or keep the others from changing it.
#[test]
fn nobody_who_was_removed_stops_a_room() {
    let mut w = World::room(&["Ana", "Ben", "Xen"]);
    w.run(2000);
    let heads = w.pcs[0].room.as_ref().unwrap().members().heads();
    let size = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().members().len();
    let junk = |w: &World, n: i64| -> Vec<SignedChange> {
        let (me, room) = (&w.pcs[2].me, w.pcs[0].room.as_ref().unwrap().id);
        let one = |i| {
            let act = Act::Formats(vec![1]);
            let (after, time) = (heads.clone(), w.now + i);
            Change { room, by: me.device, after, epoch: Hash::ZERO, time, ahead: 0, past: vec![], salt: random(), act }
        };
        (0..n).map(|i| SignedChange::new(&me.key, one(i))).collect()
    };
    let d = w.pcs[2].me.device;
    // Also while they are still in the room, only a few stay of those that start from the same point.
    for part in junk(&w, 150).chunks(50) {
        let part = part.to_vec();
        w.with(0, |r, cx| r.receive(cx, d, Msg::Changes(part.into()))).unwrap();
    }
    w.run(5000);
    assert_eq!(size(&w, 0), size(&w, 1));
    assert!(size(&w, 1) < 30, "{}", size(&w, 1));
    w.remove(0, 2);
    w.run(3000);
    assert!(w.role(0, 2).is_none());
    let before = size(&w, 0);
    for one in junk(&w, 100) {
        w.with(0, |r, cx| r.receive(cx, d, Msg::Changes(vec![one].into()))).unwrap();
    }
    w.run(3000);
    assert!(size(&w, 0) - before < 70, "{} more", size(&w, 0) - before);
    w.act(0, Act::Set(Setting::Name("new".into())));
    w.run(5000);
    for p in &w.pcs[..2] {
        assert_eq!(p.room.as_ref().unwrap().list().settings.name, "new", "{}", p.name);
    }
    w.agree(&[0, 1]);
    w.say(0, "still here");
    w.run(2000);
    w.agree(&[0, 1]);
}

/// Changes that start from an old point make everyone work out the list again. Someone who sends many of them can't keep
/// the others busy, or keep them from hearing of a removal and letting someone in.
#[test]
fn nobody_keeps_the_others_busy_with_changes() {
    let mut w = World::room(&["Ana", "Ben", "Xen"]);
    w.pcs.push(Pc::new("Cleo"));
    let old = w.pcs[0].room.as_ref().unwrap().members().heads();
    for _ in 0..150 {
        w.act(0, Act::Formats(vec![1]));
    }
    w.run(5000);
    w.agree(&[0, 1, 2]);
    let (room, d) = (w.pcs[0].room.as_ref().unwrap().id, w.pcs[2].me.device);
    let work = |w: &World| w.pcs[1].room.as_ref().unwrap().members().work();
    // Each comes after the one before and another change of Ana's.
    let all = w.pcs[0].room.as_ref().unwrap().members().missing(&old);
    let (mut last, mut junk) = (old[0], vec![]);
    for (i, c) in all.iter().take(140).enumerate() {
        let (me, act) = (&w.pcs[2].me, Act::Formats(vec![1]));
        let (after, time) = (vec![last, c.id()], w.now + i as i64);
        let c =
            Change { room, by: me.device, after, epoch: Hash::ZERO, time, ahead: 0, past: vec![], salt: random(), act };
        junk.push(SignedChange::new(&me.key, c));
        last = junk[i].id();
    }
    let start = work(&w);
    let mut most = 0;
    for (i, one) in junk.into_iter().enumerate() {
        w.with(1, |r, cx| r.receive(cx, d, Msg::Changes(vec![one].into()))).unwrap();
        if i == 30 {
            // Someone who isn't on the list can't have much kept for them meanwhile, and only what a newcomer sends.
            let out = Pc::new("Out").me;
            let waiting = |w: &World| {
                let t = w.pcs[1].room.as_ref().unwrap().trace();
                t.rsplit(' ').next().unwrap().parse::<usize>().unwrap()
            };
            w.with(1, |r, cx| r.link_up(cx, out.device));
            let before = waiting(&w);
            assert!(before > 0, "the list rests");
            for n in 0..6 {
                let what = Package { room, device: out.device, time: w.now + n, package: vec![0; 300_000] };
                let p = Signed::new(&out.key, Use::Package, what);
                w.with(1, |r, cx| r.receive(cx, out.device, Msg::Package(Box::new(p)))).unwrap();
                w.with(1, |r, cx| r.receive(cx, out.device, Msg::Notes(vec![]))).unwrap();
            }
            assert_eq!(waiting(&w) - before, 3, "up to a megabyte");
        }
        if i == 60 {
            w.join(3, 0);
            w.connect(1, 3);
        }
        w.run(20);
        most = most.max(work(&w) - start);
    }
    // Without a limit it is more than 60,000.
    assert!(most < 30_000, "went through {most} changes");
    assert!(w.pcs[1].room.as_ref().unwrap().list().device(&w.pcs[3].me.device).is_some(), "Cleo is in");
    w.remove(0, 2);
    w.run(2000);
    assert_eq!(w.role(1, 2), None, "Ben heard of it");
    w.run(20_000);
    w.agree(&[0, 1, 3]);
    w.say(3, "hi");
    w.run(2000);
    assert!(w.texts(1).contains(&"hi".to_owned()));
}

/// Changes with a wrong signature are refused, but only after it was checked. That counts, so they don't keep anyone busy
/// either. Honest ones of someone who was away for long don't count, however many there are.
#[test]
fn false_signatures_count_as_work() {
    let mut w = World::room(&["Ana", "Ben", "Xen"]);
    w.groups(&[&[0], &[1, 2]]);
    for _ in 0..400 {
        w.act(0, Act::Formats(vec![1]));
    }
    let from = w.now;
    w.connect(0, 1);
    while w.pcs[1].room.as_ref().unwrap().members().heads() != w.pcs[0].room.as_ref().unwrap().members().heads() {
        w.run(20);
        assert!(w.now < from + 1000, "400 honest ones take longer than they have to");
    }
    w.run(3000);
    let (r, d) = (w.pcs[1].room.as_ref().unwrap(), w.pcs[2].me.device);
    let (room, after, time) = (r.id, r.members().heads(), w.now);
    let wrong = Key::from_seed(&Seed::new());
    let act = Act::Formats(vec![1]);
    let c = Change { room, by: d, after, epoch: Hash::ZERO, time, ahead: 0, past: vec![], salt: random(), act };
    let one = SignedChange::new(&wrong, c);
    let work = |w: &World| w.pcs[1].room.as_ref().unwrap().members().work();
    let before = work(&w);
    for _ in 0..40 {
        w.with(1, |r, cx| r.receive(cx, d, Msg::Changes(vec![one.clone(); 400].into()))).unwrap();
        w.run(50);
    }
    // Each is as much as 25 that are gone through, and there were 16,000.
    let checked = (work(&w) - before) / 25;
    assert!((64..1000).contains(&checked), "checked {checked}");
    w.act(0, Act::Set(Setting::Name("new".into())));
    w.run(3000);
    assert_eq!(w.pcs[1].room.as_ref().unwrap().list().settings.name, "new");
}

/// Someone resets their identity on a new PC that hears of the room from `by`.
fn reset(w: &mut World, who: usize, by: usize) -> usize {
    let new = Pc::new("Someone again");
    let (old, id) = (w.id(who), new.me.id);
    let sig = w.pcs[who].master.recovery().sign(Use::Reset, &resetting(&old, &id));
    let reset = warble_sync::members::Reset { old, new: new.me.person.clone(), sig };
    let yes = Box::new(Key::from_seed(&new.master.identity()).sign(Use::Reset, &resetting(&old, &id)));
    let act = Act::Reset { reset: Box::new(reset), device: Box::new(new.me.card.clone()), yes };
    w.pcs.push(new);
    let n = w.pcs.len() - 1;
    w.learn(n, by);
    w.with(n, |r, cx| r.act(cx, act)).unwrap();
    n
}

/// In a quiet room, a few people confirm a reset. That someone left is not confirmed, because a thief with their device can
/// say so, too.
#[test]
fn a_few_confirm_a_reset() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dan", "Eve", "Fay"]);
    w.act(0, Act::Role { who: w.id(1), role: Role::Admin });
    w.act(0, Act::Role { who: w.id(2), role: Role::Admin });
    w.run(5000);
    let size = |w: &World| w.pcs[0].room.as_ref().unwrap().members().len();
    let before = size(&w);
    w.act(1, Act::Leave);
    w.run(20_000);
    assert_eq!(size(&w), before + 1, "nobody confirms it");
    w.groups(&[&[0, 3, 4, 5]]);
    let new = reset(&mut w, 2, 0);
    w.groups(&[&[0, 3, 4, 5, new]]);
    w.run(20_000);
    assert_eq!(size(&w), before + 5, "three confirm it");
    w.agree(&[0, 3, 4, 5, new]);
}

/// A thief has the unlocked device of an admin, who resets their identity. The thief goes round those who were away and
/// haven't heard, one by one, and leaves there. They don't help the thief by doing what the app does by itself.
#[test]
fn a_thief_who_goes_round_wins_nobody() {
    for (informed, away) in [(3, 4), (0, 1)] {
        let mut names = vec!["Olga", "Cleo"];
        names.extend(["In1", "In2", "In3"].iter().take(informed));
        names.extend(["Aw1", "Aw2", "Aw3", "Aw4"].iter().take(away));
        let mut w = World::room(&names);
        w.act(0, Act::Role { who: w.id(1), role: Role::Admin });
        w.run(5000);
        w.groups(&[]);
        w.run(1000);
        let new = reset(&mut w, 1, 0);
        let mut here = vec![new];
        // If nobody else has heard of it, the new PC is alone for now.
        if informed > 0 {
            here.extend((0..2 + informed).filter(|i| *i != 1));
        }
        w.groups(&[&here]);
        w.run(30_000);

        let heads = w.pcs[1].room.as_ref().unwrap().members().heads();
        w.act(1, Act::Set(Setting::Name("stolen".into())));
        w.act(1, Act::Leave);
        let theirs = w.pcs[1].room.as_ref().unwrap().members().missing(&heads);
        let d = w.pcs[1].me.device;
        for a in 2 + informed..2 + informed + away {
            let theirs = Msg::Changes(theirs.clone().into());
            w.with(a, |r, cx| {
                r.link_up(cx, d);
                r.receive(cx, d, theirs)
            })
            .unwrap();
        }
        w.run(30_000);
        let all: Vec<usize> = (0..w.pcs.len()).filter(|i| *i != 1).collect();
        w.groups(&[&all]);
        w.run(60_000);
        for i in &all {
            assert!(w.role(*i, new).is_some(), "{i}, with {informed} who knew and {away} who didn't");
            assert_ne!(w.pcs[*i].room.as_ref().unwrap().list().settings.name, "stolen");
        }
        w.agree(&all);
    }
}

/// Time goes by, and everyone in the list looks every half an hour whether their keys are old. Gives back how often each
/// gave itself new ones.
fn days(w: &mut World, half_days: i64, who: &[usize]) -> Vec<usize> {
    let mut times = vec![0; w.pcs.len()];
    for _ in 0..half_days * 24 {
        w.now += 29 * 60_000;
        w.run(1000);
        for &i in who {
            times[i] += usize::from(w.with(i, |r, cx| r.renew_if_due(cx)).unwrap());
        }
        w.run(1000);
    }
    times
}

/// Each device gives itself new keys about once a week, without anyone doing anything.
#[test]
fn old_keys_are_renewed() {
    let mut w = World::room(&["Ana", "Ben", "Cleo"]);
    let times = days(&mut w, 6, &[0, 1, 2]);
    assert!(times.iter().all(|t| *t <= 1), "{times:?} within three days");
    let more = days(&mut w, 36, &[0, 1, 2]);
    let all: Vec<usize> = times.iter().zip(more).map(|(a, b)| a + b).collect();
    assert!(all.iter().all(|t| (2..=6).contains(t)), "{all:?} within three weeks");
    w.agree(&[0, 1, 2]);
    // One who is alone doesn't do it, and does once they are back, but not at once.
    w.groups(&[&[0, 1]]);
    assert_eq!(days(&mut w, 24, &[2])[2], 0, "alone");
    w.groups(&[&[0, 1, 2]]);
    w.run(4 * 60_000);
    assert!(!w.with(2, |r, cx| r.renew_if_due(cx)).unwrap(), "right after the others are back");
    assert_eq!(days(&mut w, 1, &[2])[2], 1, "soon after");
    w.agree(&[0, 1, 2]);
    w.say(2, "still here");
    w.run(2000);
    w.agree_on(&[0, 1, 2], &["still here"]);
}

/// Someone sleeps while many join and leave, and writes something without a link. When they are back, only a plain member is
/// there. They get in, and everyone has every message.
#[test]
fn back_after_many_came_and_went() {
    const NEW: [&str; 15] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o"];
    let mut w = World::room(&["Owner", "Ben", "Sleeper"]);
    w.run(10_000);
    w.groups(&[&[0, 1]]);
    w.say(2, "from the sleeper");
    let mut all = vec!["from the sleeper".to_owned()];
    for (n, name) in NEW.into_iter().enumerate() {
        w.pcs.push(Pc::new(name));
        let i = w.pcs.len() - 1;
        w.join(i, 0);
        w.connect(1, i);
        w.run(3000);
        for by in [1, i] {
            let text = format!("{n} from {by}");
            w.say(by, &text);
            all.push(text);
        }
        w.run(1000);
        w.remove(0, i);
        w.run(2000);
        w.cut(0, i);
        w.cut(1, i);
    }
    w.run(5000);
    w.agree(&[0, 1]);
    let missed: usize = {
        let r = w.pcs[1].room.as_ref().unwrap();
        let p = &w.pcs[1].store;
        let line = p.line(r.n, &r.epoch().unwrap(), 200).unwrap();
        line.iter().filter_map(|e| p.epoch(r.n, e).unwrap()?.commit).map(|b| b.len()).sum()
    };
    (w.rate, w.busy) = (200_000, vec![w.now; w.pcs.len()]);
    w.groups(&[&[1, 2]]);
    w.pcs[2].events.clear();
    let from = w.now;
    all.sort();
    let has = |w: &World, i: usize| {
        let mut t = w.texts(i);
        t.sort();
        t
    };
    while w.now < from + 120_000 && (has(&w, 2) != all || has(&w, 1) != all) {
        w.run(100);
    }
    assert!(missed > 300_000, "{missed} bytes are little enough to be handed over");
    assert!(w.bytes.contains_key("Welcome"), "let in anew");
    assert!(w.now - from < 15_000, "{} ms", w.now - from);
    assert_eq!((has(&w, 1), has(&w, 2)), (all.clone(), all));
    w.agree(&[1, 2]);
}

/// Nobody can keep the others from it by never being quiet or by changing the keys all the time.
#[test]
fn old_keys_are_renewed_in_a_busy_room() {
    let mut w = World::room(&["Ana", "Ben", "Xen"]);
    w.now += 12 * 86_400_000;
    w.run(20_000);
    let (mut took, mut n) = (None, 0);
    while took.is_none() && n < 2 * 60 * 4 {
        n += 1;
        w.now += 29_000;
        w.say(2, "again");
        // Nobody has said that they have these keys when Ben looks.
        w.with(2, |r, cx| r.renew(cx)).unwrap();
        w.run(40);
        took = w.with(1, |r, cx| r.renew_if_due(cx)).unwrap().then_some(n);
        w.run(960);
        took = took.or_else(|| w.with(1, |r, cx| r.renew_if_due(cx)).unwrap().then_some(n));
    }
    let minutes = took.expect("it happens in the end") / 2;
    assert!((175..200).contains(&minutes), "{minutes} minutes");
    w.run(10_000);
    w.agree(&[0, 1, 2]);
}

/// Two do it in the same moment, and in a split room one in each half. Whoever loses does it again.
#[test]
fn keys_that_are_renewed_at_once() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dan"]);
    w.run(10_000);
    for i in [1, 2] {
        w.with(i, |r, cx| r.renew(cx)).unwrap();
    }
    w.say(1, "one");
    w.say(2, "two");
    w.run(15_000);
    w.agree(&[0, 1, 2, 3]);
    let again = days(&mut w, 1, &[1, 2]);
    assert_eq!(again.iter().sum::<usize>(), 1, "only the one whose keys didn't count: {again:?}");
    w.groups(&[&[0, 1], &[2, 3]]);
    w.run(2000);
    for i in [1, 3] {
        w.with(i, |r, cx| r.renew(cx)).unwrap();
        w.say(i, ["", "three", "", "four"][i]);
    }
    w.run(60_000);
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(60_000);
    w.agree(&[0, 1, 2, 3]);
    for i in 0..4 {
        let mut all = w.texts(i);
        all.sort();
        assert_eq!(all, ["four", "one", "three", "two"], "{}", w.pcs[i].name);
    }
}

/// Mallory, a plain member or someone who only waits, says that Ana's PC is Mallory's.
#[test]
fn nobody_takes_the_device_of_another() {
    for waits in [false, true] {
        let mut w = World::room(&["Ana", "Bob"]);
        w.pcs.push(Pc::new("Mallory"));
        if waits {
            w.act(0, Act::Set(Setting::Approve(true)));
        }
        w.join(2, 0);
        w.connect(1, 2);
        w.run(3000);
        let (id, ana) = (w.id(2), w.pcs[0].me.device);
        let r = w.pcs[1].room.as_ref().unwrap();
        let (room, after) = (r.id, r.members().heads());
        let mut stolen = w.pcs[0].me.card.what.clone();
        (stolen.person, stolen.version) = (id, 1);
        // The second one has an address of Mallory's own.
        let mut own = stolen.clone();
        own.move_to(&random());
        for card in [stolen, own] {
            let m = &w.pcs[2];
            let card = Signed::new(&Key::from_seed(&m.master.identity()), Use::Device, card);
            let c = Change {
                room,
                by: m.me.device,
                after: after.clone(),
                epoch: Hash::ZERO,
                time: w.now,
                ahead: 0,
                past: vec![],
                salt: random(),
                act: Act::Device(Box::new(card)),
            };
            let (c, d) = (SignedChange::new(&m.me.key, c), m.me.device);
            let _ = w.with(1, |r, cx| r.receive(cx, d, Msg::Changes(vec![c].into())));
        }
        w.run(5000);
        for i in [0, 1] {
            let l = w.pcs[i].room.as_ref().unwrap().list();
            assert_eq!(l.members[&w.id(0)].devices.keys().collect::<Vec<_>>(), [&ana]);
            assert_eq!(l.role(&w.id(0)), Some(Role::Owner));
        }
        w.say(0, "still here");
        w.run(2000);
        assert!(w.texts(1).contains(&"still here".to_owned()));
        if !waits {
            w.remove(0, 2);
            w.run(3000);
            assert!(!w.pcs[1].room.as_ref().unwrap().list().members.contains_key(&id));
        }
        w.agree(&[0, 1]);
    }
}

/// Every member still has the request to join of someone who left. It doesn't bring them back.
#[test]
fn whoever_left_stays_away() {
    let mut w = World::room(&["Ana", "Bob", "Mallory"]);
    w.pcs.push(Pc::new("Carol"));
    let link = w.invite(0, false);
    w.join_with(3, 0, &link);
    for i in [1, 2] {
        w.connect(3, i);
    }
    w.run(5000);
    let c = w.id(3);
    let asks = |c: &SignedChange, who: Hash| match &c.change.act {
        Act::Join(j) if j.person.id() == who => Some(j.clone()),
        _ => None,
    };
    let all = w.pcs[2].room.as_ref().unwrap().members().missing(&[]);
    let old = all.iter().find_map(|x| asks(x, c)).unwrap();
    w.act(3, Act::Leave);
    w.run(5000);
    let there = |w: &World| w.pcs[1].room.as_ref().unwrap().list().members.contains_key(&c);
    assert!(!there(&w));
    for i in 0..3 {
        w.cut(3, i);
    }
    w.run(60_000);
    let _ = w.with(2, |r, cx| r.act(cx, Act::Join(old)));
    w.run(5000);
    assert!(!there(&w));
    // Whoever wants to come back does, through the same link.
    w.join_with(3, 1, &link);
    w.run(5000);
    assert!(there(&w));
}

/// Sol's clock was days ahead once. What was said until then isn't for those who come in later, whatever its date says.
#[test]
fn a_clock_that_was_wrong_gives_newcomers_nothing_old() {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    for slow in [false, true] {
        let mut w = World::room(&["Ana", "Sol", "Rhea"]);
        for name in ["Zed", "Yan"] {
            w.pcs.push(Pc::new(name));
        }
        if slow {
            // The clock of whoever lets them in is a little behind.
            w.pcs[0].off = -4000;
        }
        w.say(1, "old 1");
        w.run(2000);
        w.pcs[1].off = 2 * DAY;
        w.say(1, "old 2");
        w.run(2000);
        w.pcs[1].off = 0;
        for i in 3..6 {
            w.say(1, &format!("old {i}"));
            w.say(2, &format!("old too {i}"));
            w.run(1000);
        }
        w.join(3, 0);
        w.groups(&[&[0, 1, 2, 3]]);
        w.run(10_000);
        for (i, what) in [(0, "new from Ana"), (1, "new from Sol"), (2, "new from Rhea"), (3, "new from Zed")] {
            w.say(i, what);
            w.run(1000);
        }
        w.run(10_000);
        // Sol said the last thing before Yan comes, and only Rhea is there to tell.
        w.pcs[1].off = 2 * DAY;
        w.say(1, "old for Yan");
        w.pcs[1].off = 0;
        w.run(2000);
        w.join(4, 2);
        w.run(10_000);
        w.say(1, "new for Yan");
        w.run(10_000);
        let all = |i: usize| {
            // Everything that is stored, also what only shows later.
            let p = &w.pcs[i];
            let n = p.room.as_ref().unwrap().n;
            let ops = p.store.after(n, (Moment::default(), Hash::ZERO), i64::MAX, 100_000).unwrap();
            let text = |o: warble_sync::store::Op| match o.what {
                Some(What::Say { text, .. }) => Some(text),
                _ => None,
            };
            ops.into_iter().filter_map(text).collect::<BTreeSet<String>>()
        };
        let zed = all(3);
        let old: Vec<_> = zed.iter().filter(|t| t.starts_with("old") && *t != "old for Yan").collect();
        assert!(old.is_empty(), "slow {slow}: Zed has {old:?}");
        for what in ["new from Ana", "new from Sol", "new from Rhea", "new from Zed", "old for Yan", "new for Yan"] {
            assert!(zed.contains(what), "slow {slow}: Zed lacks {what}");
        }
        assert_eq!(all(4), ["new for Yan".to_owned()].into(), "slow {slow}");
        assert_eq!(all(0).len(), 14, "those who were there have everything");
        assert_eq!(all(0), all(2));
    }
}

/// The clock of someone was ahead for a moment, and then someone new comes, who may see everything or not. What is said next
/// stands below the line that says so.
#[test]
fn what_is_said_after_someone_came_is_dated_later() {
    for history in [false, true] {
        let mut w = World::room(&["Ana", "Sol"]);
        w.pcs.push(Pc::new("Zed"));
        w.pcs[1].off = 20 * 60 * 60 * 1000;
        w.say(1, "ahead");
        w.pcs[1].off = 0;
        w.run(2000);
        let invite = w.invite(0, history);
        w.join_with(2, 0, &invite);
        w.run(10_000);
        for i in 0..3 {
            w.say(i, "after");
            w.run(1000);
        }
        let r = w.pcs[0].room.as_ref().unwrap();
        let came = r.members().list().events.iter().map(|e| e.time).max().unwrap();
        let ops = w.pcs[0].store.after(r.n, (Moment { ms: came, tick: u32::MAX }, Hash::ZERO), i64::MAX, 100).unwrap();
        let said = ops.iter().filter(|o| matches!(&o.what, Some(What::Say { text, .. }) if text == "after")).count();
        assert_eq!(said, 3, "history: {history}");
    }
}

/// Everyone who comes back has other keys, and they only reach each other through a relay that takes so many bytes a
/// second from each. Says after how many seconds they are together, how much was sent until it was quiet, and how much in
/// the minute after that.
fn come_together(people: usize, rate: usize) -> (i64, usize, usize) {
    const NAMES: [&str; 7] = ["Rhea", "Sol", "Tess", "Uma", "Vic", "Wren", "Xia"];
    // Two more are not there, as in most rooms.
    let mut w = World::room(&NAMES[..people + 2]);
    // There were many keys before.
    for i in 0..30 {
        w.with(i % (people + 2), |r, cx| r.renew(cx)).unwrap();
        w.run(200);
    }
    w.run(12_000);
    w.groups(&[]);
    for i in 0..people {
        w.with(i, |r, cx| r.renew(cx)).unwrap();
    }
    w.run(15_000);
    (w.rate, w.busy) = (rate, vec![w.now; people + 2]);
    let from = w.now;
    w.groups(&[&(0..people).collect::<Vec<_>>()]);
    for i in 0..people {
        w.say(i, &format!("from {i}"));
    }
    let there = |w: &World| (0..people).all(|i| w.texts(i).len() == people);
    while !there(&w) && w.now < from + 20 * 60 * 1000 {
        w.run(1000);
    }
    let took = w.now - from;
    let sent = |w: &mut World| std::mem::take(&mut w.bytes).values().map(|b| b.1).sum();
    w.run(60_000);
    let first = sent(&mut w);
    w.run(60_000);
    w.agree(&(0..people).collect::<Vec<_>>());
    (took / 1000, first, sent(&mut w))
}

/// Five people come into a new room within seconds, and each says something.
#[test]
fn a_slow_relay_lets_many_in_at_once() {
    let mut w = World::room(&["Nia"]);
    (w.rate, w.busy) = (55_000, vec![w.now; 6]);
    for (n, i) in ["Quin", "Rob", "Sia", "Tom", "Uli"].into_iter().zip(1..) {
        w.pcs.push(Pc::new(n));
        w.join(i, 0);
        w.connect(i, 0);
        w.run(1500);
    }
    // They find each other a bit later than the one who invited them.
    for i in 1..6 {
        (1..i).for_each(|j| w.connect(i, j));
        w.run(500);
    }
    w.run(5000);
    let from = w.now;
    for i in 0..6 {
        w.say(i, &format!("from {i}"));
    }
    while (0..6).any(|i| w.texts(i).len() < 6) && w.now < from + 5 * 60 * 1000 {
        w.run(1000);
    }
    let took = (w.now - from) / 1000;
    assert!(took < 60, "{took} s");
    w.agree(&[0, 1, 2, 3, 4, 5]);
}

/// The keys changed so often that handing over all the changes would be more than letting someone in anew. Nobody keeps
/// them all either.
#[test]
fn whoever_is_far_behind_is_let_in_anew() {
    let mut w = World::room(&["Alice", "Bob", "Carol"]);
    w.groups(&[&[0, 1]]);
    let mut epochs = vec![];
    for i in 0..60 {
        w.with(i % 2, |r, cx| r.renew(cx)).unwrap();
        w.run(200);
        epochs.push(w.pcs[0].room.as_ref().unwrap().epoch().unwrap());
    }
    w.say(0, "a lot has changed");
    w.run(2000);
    w.sent = 0;
    (w.rate, w.busy) = (10_000_000, vec![w.now; 3]);
    w.groups(&[&[0, 1, 2]]);
    w.run(20_000);
    w.agree_on(&[0, 1, 2], &["a lot has changed"]);
    let sent: usize = w.bytes.values().map(|b| b.1).sum();
    assert!(sent < 1_000_000, "{sent} bytes: {:?}", w.bytes);
    let kept = |w: &World| {
        let p = &w.pcs[0];
        let n = p.room.as_ref().unwrap().n;
        let all = epochs.iter().filter_map(|e| p.store.epoch(n, e).unwrap()?.commit);
        all.map(|b| b.len()).sum::<usize>()
    };
    let all = kept(&w);
    assert!((300_000..1_800_000).contains(&all), "{all} bytes of old changes");
}

/// A device that can't come in asks again and again. The keys change for everyone each time, so that has to become rare.
fn can_not_come_in(how: Welcomes) {
    let mut w = World::room(&["Alice", "Bob", "Carol", "Dave"]);
    w.groups(&[&[0, 1, 2]]);
    for i in 0..50 {
        w.with(i % 3, |r, cx| r.renew(cx)).unwrap();
        w.run(200);
    }
    w.welcomes = Some((3, how));
    w.groups(&[&[0, 1, 2, 3]]);
    let (mut epoch, mut changes) = (None, 0);
    let mut run = |w: &mut World, minutes: i64| {
        changes = 0;
        for _ in 0..minutes * 60 {
            w.run(1000);
            let e = w.pcs[0].room.as_ref().unwrap().epoch();
            changes += usize::from(e != epoch);
            epoch = e;
        }
        changes
    };
    let (first, later) = (run(&mut w, 30), run(&mut w, 30));
    assert!(first <= 9 && later <= 3, "the keys changed {first} times in half an hour, then {later} times");
    w.agree(&[0, 1, 2]);
    let [r, other] = [3, 0].map(|i| w.pcs[i].room.as_ref().unwrap());
    assert_ne!(r.epoch(), other.epoch());
    let apart = r.is_apart();
    assert_eq!(apart, matches!(how, Welcomes::ReadApart));
    assert_eq!(w.saw(3, &Event::Apart), apart);
    // Dave updates Warble, or the others do.
    w.welcomes = None;
    w.groups(&[&[0, 1, 2]]);
    if apart {
        let p = &mut w.pcs[3];
        let (n, id) = (p.room.as_ref().unwrap().n, p.room.as_ref().unwrap().id);
        p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    }
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(80_000);
    w.agree(&[0, 1, 2, 3]);
}

#[test]
fn whoever_reads_the_list_apart_changes_the_keys_rarely() {
    can_not_come_in(Welcomes::ReadApart);
}

#[test]
fn whoever_never_gets_an_answer_changes_the_keys_rarely() {
    can_not_come_in(Welcomes::Lost);
}

/// The answer to someone who asks for the keys can come long after they asked anew, and has to count.
#[test]
fn a_slow_relay_brings_everyone_together() {
    let (took, sent, then) = come_together(5, 55_000);
    assert!(took < 30 && sent < 2_500_000 && then < 200_000, "{took} s, {sent} bytes, then {then}");
}

/// Everything takes so long here that whoever is next in line could take the one before it for gone.
#[test]
fn a_very_slow_relay_brings_everyone_together() {
    let (took, sent, then) = come_together(5, 12_000);
    assert!(took < 150 && sent < 2_500_000 && then < 200_000, "{took} s, {sent} bytes, then {then}");
}

/// Mallory lets Bob in and says that Alice had said a lot already, so that Bob never gets what comes next.
#[test]
fn nobody_can_hide_what_someone_says_next() {
    let mut w = World::room(&["Alice", "Mallory"]);
    let bob = Pc::new("Bob");
    w.pcs.push(bob);
    let (invite, key) = w.invite(1, false);
    w.run(2000);
    let room = w.pcs[1].room.as_ref().unwrap().id;
    let me = &w.pcs[2].me;
    let said = joining(&room, &invite, &me.id, &me.device, w.now);
    let j = Joining {
        person: me.person.clone(),
        device: me.card.clone(),
        invite,
        made: w.now,
        ticket: key.sign(Use::Join, &said),
        consent: me.key.sign(Use::Join, &said),
    };
    let (alice, mallory) = (w.pcs[0].me.device, w.pcs[1].me.device);
    let r = w.pcs[1].room.as_ref().unwrap();
    let change = |place, act| {
        let c = Change {
            room,
            by: mallory,
            after: r.members().heads(),
            epoch: r.epoch().unwrap(),
            time: w.now,
            ahead: 0,
            past: vec![Last { device: alice, place, hash: Hash::ZERO }],
            salt: random(),
            act,
        };
        SignedChange::new(&w.pcs[1].me.key, c)
    };
    // It says nothing in a change that lets nobody in.
    let (other, join) = (change(5000, Act::Formats(vec![1])), change(5000, Act::Join(Box::new(j.clone()))));
    let endless = change(u64::MAX, Act::Join(Box::new(j)));
    for (to, from) in [(0, mallory), (1, alice)] {
        for (c, counts) in [(&other, true), (&endless, false), (&join, true)] {
            w.with(to, |r, cx| r.receive(cx, from, Msg::Changes(vec![c.clone()].into()))).unwrap();
            assert_eq!(w.pcs[to].room.as_ref().unwrap().members().has(&c.id()), counts);
        }
    }
    w.learn(2, 0);
    w.connect(2, 0);
    w.connect(2, 1);
    w.run(20_000);
    w.agree(&[0, 1, 2]);
    w.say(0, "live");
    w.run(1000);
    w.cut(2, 0);
    w.cut(2, 1);
    w.run(1000);
    w.say(0, "while Bob was away");
    w.run(1000);
    w.connect(2, 0);
    w.connect(2, 1);
    // For a while, that could still be on its way to Alice and Mallory.
    w.run(12 * 60_000);
    assert_eq!(w.texts(2), ["live", "while Bob was away"]);
}

/// Someone kept a package that Bob's PC signed and never got an answer to. Nothing but its date tells that it is old, as the
/// dates inside it aren't looked at.
#[test]
fn an_old_package_adds_nobody() {
    const MINUTE: i64 = 60_000;
    let mut w = World::room(&["Alice", "Bob"]);
    w.hung = Some(1);
    w.run(12 * MINUTE);
    for (age, adds) in [(11 * MINUTE, false), (9 * MINUTE, true)] {
        let r = w.pcs[0].room.as_ref().unwrap();
        let (id, before) = (r.id, r.epoch());
        let me = &w.pcs[1].me;
        let package = warble_crypto::mls::Ticket::new(&me.member).unwrap().package().to_vec();
        let what = room::Package { room: id, device: me.device, time: w.now - age, package };
        let (d, package) = (me.device, Signed::new(&me.key, Use::Package, what));
        w.with(0, |r, cx| r.receive(cx, d, Msg::Package(Box::new(package)))).unwrap();
        w.run(15_000);
        let after = w.pcs[0].room.as_ref().unwrap().epoch();
        assert_eq!(after != before, adds, "{} minutes old", age / MINUTE);
    }
}

/// Mallory asks for the keys again and again, says each time that they came, and changes something small in between.
#[test]
fn small_changes_dont_get_anyone_more_keys() {
    let mut w = World::room(&["Alice", "Bob", "Mallory"]);
    w.hung = Some(2);
    w.pcs[0].events.clear();
    let d = w.pcs[2].me.device;
    for _ in 0..60 {
        w.act(2, Act::Formats(vec![1]));
        let known = w.pcs[0].room.as_ref().unwrap().members().heads();
        let new = w.pcs[2].room.as_ref().unwrap().members().missing(&known);
        let me = &w.pcs[2].me;
        let package = warble_crypto::mls::Ticket::new(&me.member).unwrap().package().to_vec();
        let what = room::Package { room: w.pcs[0].room.as_ref().unwrap().id, device: d, time: w.now, package };
        let package = Signed::new(&me.key, Use::Package, what);
        for i in [0, 1] {
            w.with(i, |r, cx| r.receive(cx, d, Msg::Changes(new.clone().into()))).unwrap();
            w.with(i, |r, cx| r.receive(cx, d, Msg::Package(Box::new(package.clone())))).unwrap();
        }
        w.run(5000);
        for i in [0, 1] {
            let r = w.pcs[i].room.as_ref().unwrap();
            let (heads, line) = (r.members().heads(), r.epoch().into_iter().collect());
            let h = room::Hello { heads, line, ..Default::default() };
            w.with(i, |r, cx| r.receive(cx, d, Msg::Hello(h))).unwrap();
        }
        w.run(5000);
    }
    let n = w.pcs[0].events.iter().filter(|e| **e == Event::Epoch).count();
    assert!(n <= 6, "{n} changes of the keys in ten minutes");
}

/// Until someone who was removed is out of the keys, nobody can say anything. So that doesn't wait for a PC that hangs.
#[test]
fn a_removal_doesnt_wait_for_whoever_hangs() {
    let mut w = World::room(&["Olga", "Alice", "Bob", "Carol"]);
    let who = w.id(1);
    w.act(0, Act::Role { who, role: Role::Admin });
    w.run(20_000);
    w.agree(&[0, 1, 2, 3]);
    w.hung = Some(0);
    w.run(2000);
    w.remove(1, 3);
    w.run(35_000);
    w.say(1, "without Carol");
    w.run(1000);
    assert_eq!(w.texts(2), ["without Carol"]);
}

/// The same when someone says that the others missed a change of the keys, once or again and again.
#[test]
fn a_removal_doesnt_wait_for_what_someone_makes_up() {
    for again in [false, true] {
        let mut w = World::room(&["Alice", "Bob", "Carol", "Mallory"]);
        w.run(20_000);
        w.hung = Some(3);
        let d = w.pcs[3].me.device;
        let claim = |w: &mut World, ahead: bool| {
            for i in [0, 1] {
                let r = w.pcs[i].room.as_ref().unwrap();
                let made_up = ahead.then(|| Hash::of("made up", &[]));
                let line = made_up.into_iter().chain(r.epoch()).collect();
                let h = room::Hello { heads: r.members().heads(), line, ..Default::default() };
                w.with(i, |r, cx| r.receive(cx, d, Msg::Hello(h))).unwrap();
            }
        };
        claim(&mut w, true);
        w.run(1000);
        w.remove(0, 2);
        for _ in 0..35 {
            if again {
                claim(&mut w, false);
                w.run(200);
                claim(&mut w, true);
            }
            w.run(1000);
        }
        w.say(0, "without Carol");
        w.run(1000);
        assert_eq!(w.texts(1), ["without Carol"]);
    }
}

/// Whoever lets someone in gives that a date far ahead. The others go by when it came, and by what was there then, or
/// nobody would hand the newcomer anything until that day.
#[test]
fn a_date_far_ahead_keeps_nothing_from_a_newcomer() {
    for days in [2i64, 365] {
        let mut w = World::room(&["Alice", "Mallory", "Carol"]);
        w.pcs.push(Pc::new("Bob"));
        for (i, text) in ["Alice, before", "Mallory, before", "Carol, before"].into_iter().enumerate() {
            w.say(i, text);
            w.run(1000);
        }
        let (invite, key) = w.invite(1, false);
        w.run(2000);
        let room = w.pcs[1].room.as_ref().unwrap().id;
        let me = &w.pcs[3].me;
        let said = joining(&room, &invite, &me.id, &me.device, w.now);
        let j = Joining {
            person: me.person.clone(),
            device: me.card.clone(),
            invite,
            made: w.now,
            ticket: key.sign(Use::Join, &said),
            consent: me.key.sign(Use::Join, &said),
        };
        let (alice, mallory) = (w.pcs[0].me.device, w.pcs[1].me.device);
        let r = w.pcs[1].room.as_ref().unwrap();
        let c = Change {
            room,
            by: mallory,
            after: r.members().heads(),
            epoch: r.epoch().unwrap(),
            time: w.now + days * 86_400_000,
            ahead: 0,
            past: vec![],
            salt: random(),
            act: Act::Join(Box::new(j)),
        };
        let c = SignedChange::new(&w.pcs[1].me.key, c);
        for (to, from) in [(0, mallory), (1, alice)] {
            w.with(to, |r, cx| r.receive(cx, from, Msg::Changes(vec![c.clone()].into()))).unwrap();
        }
        w.learn(3, 0);
        (0..3).for_each(|i| w.connect(3, i));
        w.run(20_000);
        w.say(0, "live");
        w.run(1000);
        (0..3).for_each(|i| w.cut(3, i));
        w.run(1000);
        w.say(0, "Alice, while Bob was away");
        w.say(2, "Carol, while Bob was away");
        w.run(1000);
        // It is still known after everyone has started again.
        for i in 0..3 {
            w.with(i, |r, cx| r.read_again(cx)).unwrap();
        }
        (0..3).for_each(|i| w.connect(3, i));
        w.run(30_000);
        let mut got = w.texts(3);
        got.sort();
        assert_eq!(got, ["Alice, while Bob was away", "Carol, while Bob was away", "live"], "{days}");
        w.say(3, "Bob, too");
        w.run(1000);
        assert!((0..3).all(|i| w.texts(i).len() == 7), "{days}");
    }
}

/// Several people come into a new room one right after the other, through a relay that takes only half a megabit each
/// second from everyone. What one of them missed is still on its way when the next one says that they don't have it. To
/// be let in once more would cost all of them a change of the keys.
#[test]
fn newcomers_over_a_slow_line_are_let_in_once() {
    for (n, apart) in [(4, 1500), (5, 0), (5, 700), (5, 1500), (5, 3000), (7, 2000)] {
        let mut w = World::room(&["Ada"]);
        w.pcs.extend((1..n).map(|_| Pc::new("Ben")));
        w.rate = 65_000;
        let start = w.now;
        for i in 1..n {
            w.join(i, 0);
            for j in 1..i {
                w.connect(i, j);
            }
            w.run(apart);
        }
        let key = |w: &World, i: usize| w.pcs[i].room.as_ref().and_then(|r| r.is_in().then(|| r.epoch()).flatten());
        let mut same = 0;
        while same < 250 {
            assert!(w.now - start < 120_000, "{n} of them, {apart} apart: they never have the same keys");
            w.run(20);
            let first = key(&w, 0);
            same = if first.is_some() && (1..n).all(|i| key(&w, i) == first) { same + 1 } else { 0 };
        }
        let all: usize = w.bytes.values().map(|(_, b)| b).sum();
        let welcomes = w.bytes["Welcome"].0;
        println!("{n} of them, {apart} apart: {} ms, {} kB, {:?}", w.now - start - 5000, all / 1000, w.bytes);
        assert!(welcomes < n, "{n} of them, {apart} apart: let in {welcomes} times");
    }
}

impl World {
    /// The signals on the line get there now, and everything else half a second later.
    fn signals_first(&mut self) {
        for m in &mut self.wire {
            m.0 = if matches!(m.3, Msg::Blip { .. }) { self.now } else { self.now + 500 };
        }
        self.wire.make_contiguous().sort_by_key(|m| m.0);
    }

    fn signals(&self, i: usize) -> Vec<&[u8]> {
        fn of(e: &Event) -> Option<&[u8]> {
            if let Event::Signal { bytes, .. } = e { Some(bytes) } else { None }
        }
        self.pcs[i].events.iter().filter_map(of).collect()
    }
}

/// Who is in voice is said with the room's keys and not said again before long, so it can't get lost when they change.
#[test]
fn signals_count_while_the_keys_change() {
    let mut w = World::room(&["Ada", "Ben", "Cem"]);
    // Ada has new keys, and what Ben said with the old ones is still on its way.
    w.with(1, |r, cx| r.signal(cx, b"old keys".to_vec(), false)).unwrap();
    w.with(0, |r, cx| r.renew(cx)).unwrap();
    w.run(1000);
    assert_eq!(w.signals(0), [b"old keys"]);
    // Ada says something with keys that nobody else has yet.
    w.with(0, |r, cx| r.renew(cx)).unwrap();
    w.with(0, |r, cx| r.signal(cx, b"new keys".to_vec(), false)).unwrap();
    w.signals_first();
    w.run(300);
    assert_eq!((w.signals(1), w.signals(2)), (vec![], vec![&b"old keys"[..]]));
    w.run(1000);
    for i in [1, 2] {
        assert_eq!(w.signals(i).last(), Some(&&b"new keys"[..]));
    }
}

/// Someone who was taken out still has the old keys, and could speak for everyone with them.
#[test]
fn signals_with_the_keys_of_someone_removed_do_not_count() {
    let mut w = World::room(&["Ada", "Ben", "Cem"]);
    w.with(1, |r, cx| r.signal(cx, b"from before".to_vec(), false)).unwrap();
    let late = w.wire.iter().find(|m| m.2 == 0 && matches!(m.3, Msg::Blip { .. })).unwrap().clone();
    w.wire.retain(|m| !matches!(m.3, Msg::Blip { .. }));
    w.remove(0, 2);
    w.run(2000);
    w.wire.push_front((w.now, late.1, late.2, late.3));
    w.run(1000);
    assert!(w.signals(0).is_empty());
}

/// Gil was let in by Carl, apart from Eve, by a clock further ahead, and spoke before Dan came.
#[test]
fn a_later_date_does_not_make_someone_come_later() {
    const DAY: i64 = 86_400_000;
    let mut w = World::room(&["Eve"]);
    let p = &mut w.pcs[0];
    p.off = 3 * DAY;
    let cx = Cx { store: &p.store, me: &p.me, now: w.now + p.off, tick: w.now };
    p.room = Some(Room::create(cx, Kind::Room).unwrap());
    for name in ["Carl", "Gil", "Dan"] {
        w.pcs.push(Pc::new(name));
    }
    w.pcs[1].off = 3 * DAY + 20 * 3_600_000;
    w.run(1000);
    w.join(1, 0);
    w.run(3000);
    w.cut(0, 1);
    w.join(2, 1);
    w.run(3000);
    w.say(2, "Gil, before Dan");
    w.run(60_000);
    w.join(3, 0);
    for i in [1, 2] {
        w.cut(i, 3);
    }
    w.run(3000);
    w.cut(3, 0);
    for i in [0, 1] {
        w.pcs[i].off = 0;
        w.with(i, |r, cx| r.clock_went_back(cx)).unwrap();
    }
    w.run(100_000);
    for i in [1, 2] {
        w.connect(i, 0);
    }
    w.run(60_000);
    assert_eq!(all_texts(&w, 0), ["Gil, before Dan"]);
    for i in [1, 2] {
        w.cut(i, 0);
    }
    w.connect(3, 0);
    w.run(60_000);
    assert!(all_texts(&w, 3).is_empty());
}

/// Eve's clock was put right in two steps, and Dan came between them.
#[test]
fn a_clock_put_right_in_two_steps_shows_nobody_the_past() {
    const DAY: i64 = 86_400_000;
    for late in [false, true] {
        let mut w = World::room(&["Eve"]);
        let p = &mut w.pcs[0];
        p.off = 730 * DAY;
        let cx = Cx { store: &p.store, me: &p.me, now: w.now + p.off, tick: w.now };
        p.room = Some(Room::create(cx, Kind::Room).unwrap());
        w.pcs.push(Pc::new("Dan"));
        w.say(0, "Eve, before Dan");
        w.run(1000);
        w.pcs[0].off = 5 * DAY;
        w.with(0, |r, cx| r.clock_went_back(cx)).unwrap();
        w.run(1000);
        w.join(1, 0);
        if late {
            w.run(3000);
        }
        w.cut(0, 1);
        w.run(1000);
        w.pcs[0].off = 0;
        w.with(0, |r, cx| r.clock_went_back(cx)).unwrap();
        w.say(0, "Eve, after");
        w.run(1000);
        w.connect(0, 1);
        w.run(100_000);
        assert_eq!(all_texts(&w, 1), ["Eve, after"], "late: {late}");
    }
}

/// Also what is dated ahead and doesn't show yet.
fn all_texts(w: &World, i: usize) -> Vec<String> {
    let p = &w.pcs[i];
    let who: Vec<Hash> = w.pcs.iter().map(|p| p.me.device).collect();
    let all = p.store.said_by(p.room.as_ref().unwrap().n, &who, 0, i64::MAX).unwrap();
    all.into_iter()
        .filter_map(|o| match o.what {
            Some(What::Say { text, .. }) => Some(text),
            _ => None,
        })
        .collect()
}

/// Everyone hears that someone new is there from whoever let them in. Until then, what the newcomer has looks strange, but
/// that is no reason to send them, or each other, everything there is.
#[test]
fn nobody_sends_the_whole_list_because_of_someone_new() {
    let names = ["Ana", "Ben", "Cy", "Di", "Eli", "Flo", "Gus", "New"];
    let mut w = World::room(&names[..7]);
    w.pcs.push(Pc::new(names[7]));
    w.run(15_000);
    let before = w.changes;
    w.join(7, 0);
    // The line of whoever let them in is busy, so they meet the others first.
    w.wire.iter_mut().filter(|m| m.1 == 0 && m.2 != 7).for_each(|m| m.0 += 300);
    w.wire.make_contiguous().sort_by_key(|m| m.0);
    for i in 1..7 {
        w.connect(7, i);
    }
    w.run(1000);
    w.agree(&(0..8).collect::<Vec<_>>());
    w.run(20_000);
    // The invite and the join, a few times each. Everything there is would be 14 changes for each of them.
    assert!(w.changes - before <= 40, "{} changes", w.changes - before);
}

/// Two halves of a room have each changed something, so neither knows the latest changes of the other.
#[test]
fn halves_with_changes_of_their_own_tell_each_other() {
    let mut w = World::room(&["Ana", "Ben", "Cy", "Di"]);
    let who = w.id(1);
    w.act(0, Act::Role { who, role: Role::Admin });
    w.run(15_000);
    for (a, b) in [(0, 1), (0, 3), (2, 1), (2, 3)] {
        w.cut(a, b);
    }
    w.act(0, Act::Set(Setting::Name("Here".into())));
    let who = w.id(3);
    w.act(1, Act::Role { who, role: Role::Admin });
    w.run(5000);
    for (a, b) in [(0, 1), (0, 3), (2, 1), (2, 3)] {
        w.connect(a, b);
    }
    w.run(30_000);
    w.agree(&[0, 1, 2, 3]);
}

/// In a big room, everyone only says a hash of what is there. Whoever lacks something still gets it, soon and from someone.
#[test]
fn what_got_lost_in_a_big_room_comes_back() {
    let names: Vec<&'static str> = (0..20).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names);
    for i in 0..20 {
        w.say(i, &format!("I am {i}"));
        w.run(50);
    }
    w.run(40_000);
    let calm = w.sent;
    w.run(60_000);
    // Twice in a minute, to everyone.
    assert!(w.sent - calm <= 20 * 19 * 2 + 40, "{} messages", w.sent - calm);
    w.say(3, "lost");
    w.wire.retain(|m| m.2 != 5 && m.2 != 6);
    for i in 0..19 {
        w.cut(19, i);
    }
    w.run(35_000);
    for i in 0..19 {
        assert!(w.texts(i).contains(&"lost".into()), "{i}");
        assert_eq!(w.texts(i).len(), 21, "{i}");
    }
    w.say(4, "while away");
    w.run(1000);
    for i in 0..19 {
        w.connect(19, i);
    }
    w.run(1000);
    assert_eq!(w.texts(19).len(), 22);
    w.run(2000);
    // Everyone still knows who is linked to whom, although they only say what changed.
    for i in 0..20 {
        for j in (0..20).filter(|j| *j != i) {
            let d = w.pcs[j].me.device;
            assert_eq!(w.pcs[i].room.as_ref().unwrap().between(&d).count(), 18, "{i} about {j}");
        }
    }
}

/// Whoever still has the first version gets everything, too, and tells the others everything.
#[test]
fn old_and_new_versions_share_a_big_room() {
    let names: Vec<&'static str> = (0..20).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names);
    for i in 0..20 {
        w.say(i, &format!("I am {i}"));
        w.run(50);
    }
    w.run(20_000);
    // Four of them start again with the old one.
    let all = |old: bool| (0..20).filter(move |i| (*i >= 16) == old);
    let apart = |w: &mut World| all(true).for_each(|i| (0..20).filter(|j| *j != i).for_each(|j| w.cut(i, j)));
    let together = |w: &mut World| all(true).for_each(|i| (0..20).filter(|j| *j != i).for_each(|j| w.connect(i, j)));
    apart(&mut w);
    w.old = all(true).collect();
    together(&mut w);
    w.run(5000);
    apart(&mut w);
    for i in 0..5 {
        w.say(i, &format!("while away {i}"));
        w.run(500);
    }
    w.say(17, "written alone");
    w.run(5000);
    together(&mut w);
    w.run(3000);
    for i in 0..20 {
        assert_eq!(w.texts(i).len(), 26, "{i}");
    }
    // They know who is linked to whom, also when a link is lost.
    w.cut(3, 4);
    w.run(20_000);
    let d = w.pcs[4].me.device;
    for i in (0..20).filter(|i| *i != 4) {
        let by: Vec<Hash> = w.pcs[i].room.as_ref().unwrap().between(&d).copied().collect();
        assert!(!by.contains(&w.pcs[3].me.device), "{i}");
        assert_eq!(by.len(), if i == 3 { 18 } else { 17 }, "{i}");
    }
}

/// Everyone joined while only the first was there, so they know little of each other. Then all come online within a second.
/// Nobody splits off, nobody is left behind, and nobody sends the same as everyone else.
fn come_online(n: usize, slow: usize, old: Vec<usize>, lazy: Vec<usize>) {
    let names: Vec<&'static str> = (0..n).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names[..1]);
    w.pcs.extend(names[1..].iter().map(|x| Pc::new(x)));
    (w.slow, w.old, w.lazy) = (slow, old, lazy);
    let i = w.invite(0, false);
    for k in 1..n {
        w.join_with(k, 0, &i);
        w.run(1500);
        assert!(w.pcs[k].room.as_ref().unwrap().is_in());
        w.cut(k, 0);
    }
    w.run(120_000);
    w.changes = 0;
    for step in 0..20 {
        for (a, b) in (0..n).flat_map(|a| (0..a).map(move |b| (a, b))) {
            if (a * 13 + b * 29 + slow) % 20 == step {
                w.connect(a, b);
            }
        }
        w.run(50);
    }
    w.say(n / 2, "right away");
    // What isn't handed on has to be asked for once more.
    w.run(if w.lazy.is_empty() { 24_000 } else { 60_000 });
    w.say(n - 1, "a little later");
    w.run(if w.lazy.is_empty() { 1500 } else { 8000 });
    let all: Vec<usize> = (0..n).collect();
    w.agree(&all);
    for i in 0..n {
        let texts = w.texts(i);
        assert!(["right away", "a little later"].iter().all(|t| texts.contains(&t.to_string())), "{i}: {texts:?}");
    }
    // Each of them lacked those that came after them.
    let least = n * (n - 1) / 2;
    assert!(w.changes < 3 * least, "{} changes were sent, and {least} would do", w.changes);
}

#[test]
fn everyone_comes_online_at_once() {
    for slow in 1..4 {
        come_online(14, slow, vec![], vec![]);
    }
}

#[test]
fn a_big_room_comes_online_at_once() {
    come_online(32, 1, vec![], vec![]);
}

#[test]
fn everyone_comes_online_with_old_versions_among_them() {
    come_online(18, 2, vec![3, 9, 15], vec![]);
}

#[test]
fn everyone_comes_online_and_some_hand_nothing_on() {
    come_online(18, 3, vec![], vec![2, 7, 11]);
}

/// In a big room a few hand on what is large. If they don't, the others still hear of a removal and get the new keys.
#[test]
fn nobody_has_to_rely_on_those_who_hand_things_on() {
    let names: Vec<&'static str> = (0..24).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names);
    w.run(20_000);
    w.lazy = (1..23).collect();
    w.remove(0, 23);
    w.run(200);
    w.say(0, "without them");
    w.run(15_000);
    let all: Vec<usize> = (0..23).collect();
    w.agree(&all);
    for i in 0..23 {
        assert!(w.texts(i).contains(&"without them".into()), "{i}");
    }
    assert!(!w.texts(23).contains(&"without them".into()));
}

/// Whoever is to hand something on only does so once, and not whatever they are told.
#[test]
fn nothing_is_handed_on_in_circles() {
    let names: Vec<&'static str> = (0..12).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names);
    w.run(10_000);
    let to: Vec<Hash> = w.pcs.iter().map(|p| p.me.device).collect();
    let one = Msg::Pass { to: to.clone(), msg: Box::new(Msg::Echo(false)) };
    let two = Msg::Pass { to: to.clone(), msg: Box::new(Msg::Pass { to, msg: Box::new(Msg::Changes(vec![].into())) }) };
    let from = w.pcs[1].me.device;
    for m in [one, two] {
        let sent = w.sent;
        w.with(2, |r, cx| r.receive(cx, from, m)).unwrap();
        assert_eq!(w.sent, sent);
    }
}

/// A member whose app says all the time that it has other messages, and never which ones, doesn't keep anyone from getting
/// theirs from the others.
#[test]
fn nobody_keeps_the_others_from_being_asked() {
    let names: Vec<&'static str> = (0..18).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names);
    for i in 0..18 {
        w.say(i, &format!("I am {i}"));
        w.run(50);
    }
    w.run(20_000);
    let away = 17;
    for i in 0..17 {
        w.cut(away, i);
    }
    w.run(2000);
    w.say(3, "while away");
    w.run(1000);
    // The one who would be asked first, as the lowest name among equals.
    let bad = (0..17).filter(|i| *i != 3).min_by_key(|i| w.pcs[*i].me.device).unwrap();
    for i in 0..17 {
        w.connect(away, i);
    }
    for n in 0..200u8 {
        // Each time something else, and no answer to any question.
        w.wire.retain(|m| (m.1, m.2) != (away, bad) || !matches!(m.3, Msg::History { .. }));
        let (r, to) = (w.pcs[bad].room.as_ref().unwrap(), w.pcs[away].me.device);
        let sum = (4u8, Hash::of("something else", &[&[n]]));
        let bytes = warble_crypto::seal::seal(&r.secret("warble history").unwrap(), &to.0, &warble_crypto::pack(&sum));
        w.wire.push_front((w.now, bad, away, Msg::History { epoch: r.epoch().unwrap(), bytes }));
        if n % 40 == 39 {
            w.cut(away, bad);
            w.connect(away, bad);
        }
        w.run(20);
    }
    assert!(w.texts(away).contains(&"while away".into()));
}

/// Also what is dated ahead and doesn't show yet.
fn all_texts(w: &World, i: usize) -> Vec<String> {
    let p = &w.pcs[i];
    let who: Vec<Hash> = w.pcs.iter().map(|p| p.me.device).collect();
    let all = p.store.said_by(p.room.as_ref().unwrap().n, &who, 0, i64::MAX).unwrap();
    all.into_iter()
        .filter_map(|o| match o.what {
            Some(What::Say { text, .. }) => Some(text),
            _ => None,
        })
        .collect()
}

fn put_back(w: &mut World, i: usize, copy: Store) {
    let (n, id) = w.pcs[i].room.as_ref().map(|r| (r.n, r.id)).unwrap();
    let p = &mut w.pcs[i];
    p.store = copy;
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
}

/// Dan comes after Bob said something, and only then Bob goes on from an older copy.
#[test]
fn a_second_way_shows_no_newcomer_the_past() {
    let mut w = World::room(&["Carol", "Bob"]);
    w.run(12_000);
    w.say(1, "one");
    w.run(500);
    let copy = Store::in_memory().unwrap();
    w.pcs[1].store.copy_to(&copy, true).unwrap();
    for i in 0..3 {
        w.say(1, &format!("before Dan {i}"));
    }
    w.run(2000);
    w.groups(&[]);
    w.pcs.push(Pc::new("Dan"));
    w.join(2, 0);
    w.cut(0, 2);
    w.run(20_000);
    put_back(&mut w, 1, copy);
    w.say(1, "after Dan");
    w.run(500);
    w.connect(0, 1);
    w.run(60_000);
    assert!(all_texts(&w, 0).contains(&"after Dan".to_owned()));
    w.connect(0, 2);
    w.run(60_000);
    assert!(!all_texts(&w, 2).iter().any(|t| t.starts_with("before")), "{:?}", all_texts(&w, 2));
}

/// Mallory is removed and goes another way after that. Alice hasn't heard of the removal and lacks the first way.
#[test]
fn whoever_was_removed_goes_no_second_way() {
    let mut w = World::room(&["Carol", "Mallory", "Alice"]);
    w.run(12_000);
    w.say(1, "one");
    w.run(500);
    let copy = Store::in_memory().unwrap();
    w.pcs[1].store.copy_to(&copy, true).unwrap();
    w.groups(&[&[0, 1]]);
    for i in 0..20 {
        w.say(1, &format!("way A {i}"));
    }
    w.run(3000);
    w.groups(&[]);
    w.remove(0, 1);
    w.run(20_000);
    put_back(&mut w, 1, copy);
    w.run(10_000);
    for i in 0..15 {
        w.say(1, &format!("after removal {i}"));
    }
    w.groups(&[&[1, 2]]);
    w.run(30_000);
    w.groups(&[&[0, 2]]);
    w.run(60_000);
    assert!(!all_texts(&w, 0).iter().any(|t| t.starts_with("after")), "{:?}", all_texts(&w, 0));
}

/// Bob goes on with a new key, and everything from the old one still counts. That ends when he is removed.
#[test]
fn a_removal_also_ends_a_key_that_was_given_up() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    let new = w.pcs[1].other("Bob with a new key");
    w.pcs.push(new);
    w.say(1, "one");
    w.run(500);
    let old = w.pcs[1].me.device;
    let card = Box::new(w.pcs[3].me.card.clone());
    w.act(1, Act::Device(card));
    let gone = DeviceGone::of(&w.pcs[1].me.card.what, -w.now);
    let card = Signed::new(&Key::from_seed(&w.pcs[1].master.identity()), Use::Gone, gone);
    w.act(1, Act::DeviceGone { card, last: None });
    w.run(2000);
    let end = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().list().last[&old].0;
    assert_eq!((end(&w, 0), end(&w, 2)), (u64::MAX, u64::MAX));
    w.remove(0, 1);
    w.run(2000);
    assert_eq!((end(&w, 0), end(&w, 2)), (1, 1));
}

/// Also keys given up one after the other, and one that Bob never said anything with.
#[test]
fn a_removal_names_every_key_that_was_given_up() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    for (i, name) in ["second", "third"].into_iter().enumerate() {
        let new = w.pcs[1].other(name);
        w.pcs.push(new);
        let card = Box::new(w.pcs[3 + i].me.card.clone());
        w.act(1, Act::Device(card));
    }
    w.say(1, "one");
    w.run(2000);
    let old = [w.pcs[1].me.card.clone(), w.pcs[3].me.card.clone()];
    for c in &old {
        let gone = DeviceGone::of(&c.what, -w.now);
        let card = Signed::new(&Key::from_seed(&w.pcs[1].master.identity()), Use::Gone, gone);
        w.act(0, Act::DeviceGone { card, last: None });
    }
    w.run(2000);
    // Dora can't tell whether there is something that she never got.
    w.pcs.push(Pc::new("Dora"));
    w.join(5, 0);
    w.run(3000);
    let named = |w: &World, i: usize| {
        let pc = &w.pcs[i];
        pc.room.as_ref().unwrap().last_of(&pc.me, &[w.id(1)]).iter().map(|l| l.device).collect::<Vec<_>>()
    };
    assert!(named(&w, 0).contains(&old[1].what.id()));
    assert!(!named(&w, 5).contains(&old[1].what.id()));
    w.remove(0, 1);
    w.run(2000);
    for i in [0, 2] {
        let list = w.pcs[i].room.as_ref().unwrap().list();
        for c in &old {
            assert_eq!(list.last[&c.what.id()].0, 1);
        }
    }
}

/// Someone closed Warble right after they came in, and never got the keys. Nobody else waits for them.
#[test]
fn nobody_waits_for_whoever_never_got_the_keys() {
    let mut w = World::room(&["Alice", "Bob"]);
    w.pcs.push(Pc::new("Carol"));
    let i = w.invite(0, false);
    w.let_in(2, 0, &i);
    w.run(60_000);
    w.groups(&[]);
    w.run(60_000);
    w.connect(0, 1);
    w.pcs.push(Pc::new("Dave"));
    w.join(3, 0);
    w.run(3000);
    assert!(w.pcs[3].room.as_ref().unwrap().is_in());
}

/// Nobody hands on a message that doesn't open, and only a little of what can't be checked.
#[test]
fn junk_isnt_handed_on() {
    let names: Vec<&'static str> = (0..24).map(|i| &*format!("P{i}").leak()).collect();
    let mut w = World::room(&names);
    w.run(20_000);
    w.rate = 1 << 30;
    let to: Vec<Hash> = w.pcs.iter().map(|p| p.me.device).collect();
    let (by, now) = (to[1], w.pcs[1].room.as_ref().unwrap().epoch().unwrap());
    let mut spread = |m: &dyn Fn(u8) -> Msg| {
        w.bytes.clear();
        for n in 0..10 {
            let m = Msg::Pass { to: to.clone(), msg: Box::new(m(n)) };
            w.with(2, |r, cx| r.receive(cx, by, m)).unwrap();
        }
        w.run(5000);
        w.bytes.values().map(|b| b.1).sum::<usize>() >> 20
    };
    for epoch in [now, Hash::of("no epoch", &[])] {
        assert_eq!(spread(&|n| Msg::Live { epoch, by, bytes: vec![n; 1 << 20] }), 0);
    }
    let all = spread(&|n| Msg::Welcome { to: Hash::ZERO, line: vec![], bytes: vec![n; 1 << 20] });
    assert!(all <= 80, "{all} of 220 MB");
}

/// What is dated far ahead waits until its day comes, also beside a chain.
#[test]
fn a_second_way_that_is_far_ahead_waits() {
    let mut w = World::room(&["Carol", "Mallory"]);
    w.run(12_000);
    w.say(1, "one");
    w.run(500);
    let copy = Store::in_memory().unwrap();
    w.pcs[1].store.copy_to(&copy, true).unwrap();
    w.say(1, "way A");
    w.run(2000);
    w.groups(&[]);
    w.pcs[1].off = 400 * 86_400_000;
    put_back(&mut w, 1, copy);
    w.say(1, "far 0");
    w.say(1, "far 1");
    w.say(1, "far 2");
    w.run(500);
    w.groups(&[&[0, 1]]);
    w.run(60_000);
    assert!(all_texts(&w, 0).contains(&"far 1".to_owned()));
    assert!(!w.texts(0).iter().any(|t| *t == "far 1" || *t == "far 2"), "{:?}", w.texts(0));
}

/// The second way comes in several pieces.
#[test]
fn a_long_second_way_comes_whole() {
    for (before, after) in [(5, 1000), (1000, 5), (1000, 1000)] {
        let mut w = World::room(&["Carol", "Bob"]);
        w.run(12_000);
        w.say(1, "one");
        w.run(500);
        let copy = Store::in_memory().unwrap();
        w.pcs[1].store.copy_to(&copy, true).unwrap();
        for i in 0..before {
            w.say(1, &format!("before {i}"));
        }
        w.run(2000);
        w.groups(&[]);
        put_back(&mut w, 1, copy);
        for i in 0..after {
            w.say(1, &format!("after {i}"));
        }
        w.groups(&[&[0, 1]]);
        w.run(120_000);
        for i in [0, 1] {
            let has = all_texts(&w, i);
            let all = (0..before).map(|i| format!("before {i}")).chain((0..after).map(|i| format!("after {i}")));
            let lacks: Vec<_> = all.filter(|t| !has.contains(t)).collect();
            let some = &lacks[..lacks.len().min(6)];
            assert!(lacks.is_empty(), "{before} before, {after} after: {} lacks {some:?}", w.pcs[i].name);
        }
    }
}
/// Whether a text is anywhere in someone's database, also as an edit.
fn has_text(w: &World, i: usize, text: &str) -> bool {
    let (p, devices) = (&w.pcs[i], w.pcs.iter().map(|p| p.me.device).collect::<Vec<_>>());
    let all = p.store.said_by(p.room.as_ref().unwrap().n, &devices, 0, i64::MAX).unwrap();
    all.iter().any(|o| format!("{:?}", o.what).contains(text))
}

fn delete(w: &mut World, i: usize, of: Hash) {
    w.with(i, |r, cx| r.say(cx, &What::Delete { of: vec![of] })).unwrap();
}

/// Carol runs the room, Bob is an admin, Alice writes, and Dora is away while it is deleted.
fn with_an_admin() -> World {
    let mut w = World::room(&["Carol", "Bob", "Alice", "Dora"]);
    let bob = w.id(1);
    w.act(0, Act::Role { who: bob, role: Role::Admin });
    w.run(12_000);
    w
}

#[test]
fn what_an_admin_deleted_stays_deleted_when_they_are_none_any_more() {
    for how in ["still", "demoted", "removed", "left", "two at once"] {
        let mut w = with_an_admin();
        let bad = w.say(2, "bad");
        w.say(2, "fine");
        w.run(1000);
        w.groups(&[&[0, 1, 2]]);
        delete(&mut w, 1, bad);
        w.run(1000);
        let bob = w.id(1);
        match how {
            "demoted" => w.act(0, Act::Role { who: bob, role: Role::Member }),
            "removed" => w.remove(0, 1),
            "left" => w.act(1, Act::Leave),
            "two at once" => {
                w.groups(&[&[0, 2]]);
                w.act(0, Act::Role { who: bob, role: Role::Member });
                w.run(500);
                w.groups(&[&[0, 1, 2]]);
            }
            _ => {}
        }
        w.run(15_000);
        // Dora hears of it from Alice alone.
        w.groups(&[&[2, 3]]);
        w.run(15_000);
        for i in [0, 2, 3] {
            assert_eq!(w.texts(i), ["fine"], "{how}: {}", w.pcs[i].name);
            assert!(!has_text(&w, i, "bad"), "{how}: {}", w.pcs[i].name);
        }
        let again = w.pcs[0].store.of_kind(w.pcs[0].room.as_ref().unwrap().n, warble_sync::store::OpKind::Other);
        let n = again.unwrap().iter().filter(|o| matches!(o.what, Some(What::Delete { .. }))).count();
        assert_eq!(n, if how == "still" { 1 } else { 2 }, "{how}: once more at most");
    }
}

#[test]
fn whoever_is_no_admin_any_more_deletes_nothing() {
    let mut w = with_an_admin();
    let fine = w.say(2, "fine");
    w.run(1000);
    // Bob doesn't know yet that he is none.
    w.groups(&[&[0, 2, 3]]);
    let bob = w.id(1);
    w.act(0, Act::Role { who: bob, role: Role::Member });
    w.run(1000);
    delete(&mut w, 1, fine);
    w.run(500);
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(15_000);
    for i in [0, 2, 3] {
        assert_eq!(w.texts(i), ["fine"], "{}", w.pcs[i].name);
    }
}

#[test]
fn what_an_admin_deletes_before_others_know_them_as_one() {
    let mut w = World::room(&["Carol", "Bob", "Alice"]);
    w.run(12_000);
    let bad = w.say(2, "bad");
    w.run(1000);
    delete(&mut w, 1, bad);
    w.run(1000);
    w.agree_on(&[0, 1, 2], &["bad"]);
    let bob = w.id(1);
    w.act(0, Act::Role { who: bob, role: Role::Admin });
    w.run(1000);
    w.agree_on(&[0, 1, 2], &[]);
}

#[test]
fn an_edit_goes_with_its_message() {
    for admin in [false, true] {
        let mut w = with_an_admin();
        let first = w.say(2, "one");
        let edit = What::Edit { of: first, text: "a secret".into() };
        w.with(2, |r, cx| r.say(cx, &edit)).unwrap();
        w.say(2, "fine");
        w.run(1000);
        assert!(has_text(&w, 1, "a secret"));
        w.groups(&[&[0, 1, 2]]);
        delete(&mut w, if admin { 1 } else { 2 }, first);
        w.run(1000);
        w.groups(&[&[2, 3], &[0, 1]]);
        w.run(2000);
        // An edit that someone made before they heard of it.
        w.groups(&[&[0, 1, 2, 3]]);
        w.run(2000);
        w.agree_on(&[0, 1, 2, 3], &["fine"]);
        for i in 0..4 {
            assert!(!has_text(&w, i, "a secret"), "{} keeps the edit", w.pcs[i].name);
            let p = &w.pcs[i];
            assert_eq!(p.store.holes(p.room.as_ref().unwrap().n, 10).unwrap(), [], "and asks for nothing");
        }
    }
}

#[test]
fn an_edit_that_comes_after_the_delete_is_not_kept() {
    // Alice edits on one PC while she deletes the message on the other.
    let mut w = World::room(&["Carol", "Alice"]);
    let laptop = w.pcs[1].other("Alice's laptop");
    let card = Box::new(laptop.me.card.clone());
    w.pcs.push(laptop);
    w.act(1, Act::Device(card));
    w.learn(2, 1);
    w.connect(2, 1);
    w.connect(2, 0);
    w.run(15_000);
    let first = w.say(1, "one");
    w.run(1000);
    w.groups(&[&[0, 2]]);
    delete(&mut w, 2, first);
    w.with(1, |r, cx| r.say(cx, &What::Edit { of: first, text: "a secret".into() })).unwrap();
    w.run(1000);
    w.groups(&[&[0, 1, 2]]);
    w.run(2000);
    w.agree_on(&[0, 1, 2], &[]);
    for i in 0..3 {
        assert!(!has_text(&w, i, "a secret"), "{}", w.pcs[i].name);
    }
}

#[test]
fn a_delete_reaches_those_who_come_or_go_around_it() {
    let mut w = World::room(&["Carol", "Alice", "Bob"]);
    w.run(12_000);
    let old = w.say(1, "old");
    w.run(500);
    // Someone gets the history, and it is deleted before they have the keys.
    w.pcs.push(Pc::new("Dora"));
    let invite = w.invite(0, true);
    w.join_with(3, 0, &invite);
    delete(&mut w, 1, old);
    w.connect(3, 1);
    w.run(15_000);
    w.agree_on(&[0, 1, 2, 3], &[]);
    // It is deleted right after someone was removed, by one who doesn't know of that yet.
    let bad = w.say(1, "bad");
    w.run(1000);
    w.groups(&[&[0, 2, 3]]);
    w.remove(0, 2);
    delete(&mut w, 1, bad);
    w.run(500);
    w.groups(&[&[0, 1, 3]]);
    w.run(15_000);
    w.agree_on(&[0, 1, 3], &[]);
}

/// Dora's PC was off when Bob lost his role, and hears of it only after what he has deleted since.
#[test]
fn nobody_gets_their_deletes_repeated_who_was_no_admin() {
    for (removed, leaves, later) in [
        (false, false, 0),
        (true, false, 0),
        (false, true, 0),
        (true, true, 0),
        (false, true, 60_000),
        (true, true, 60_000),
    ] {
        let mut w = with_an_admin();
        let dora = w.id(3);
        w.act(0, Act::Role { who: dora, role: Role::Admin });
        w.run(1000);
        let fine = w.say(2, "fine");
        w.run(1000);
        w.groups(&[&[0, 2]]);
        let bob = w.id(1);
        if removed {
            w.remove(0, 1);
        } else {
            w.act(0, Act::Role { who: bob, role: Role::Member });
        }
        w.run(1000);
        delete(&mut w, 1, fine);
        w.groups(&[&[0, 2], &[1, 3]]);
        w.run(3000);
        assert!(w.texts(3).is_empty(), "for all that Dora knows, he may");
        if leaves {
            w.act(1, Act::Leave);
            w.run(3000);
        }
        w.run(later);
        w.groups(&[&[0, 2, 3]]);
        w.run(20_000);
        for i in [0, 2] {
            assert_eq!(w.texts(i), ["fine"], "removed {removed}, leaves {leaves}: {}", w.pcs[i].name);
        }
    }
}

/// What has to be done after someone left isn't forgotten when Warble ends before it is done.
#[test]
fn what_someone_deleted_who_left_stays_deleted_after_a_restart() {
    let mut w = with_an_admin();
    let dora = w.id(3);
    w.act(0, Act::Role { who: dora, role: Role::Admin });
    w.run(1000);
    let bad = w.say(2, "bad");
    w.run(1000);
    // Alice is away. Dora hears that Bob left, but meets no other admin until she has started again.
    w.groups(&[&[0, 1, 3]]);
    delete(&mut w, 1, bad);
    w.run(1000);
    w.groups(&[&[1, 3]]);
    w.act(1, Act::Leave);
    w.run(1000);
    w.groups(&[]);
    let p = &mut w.pcs[3];
    let (n, id) = p.room.as_ref().map(|r| (r.n, r.id)).unwrap();
    p.room = Some(Room::open(Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now }, n, id).unwrap());
    w.groups(&[&[0, 3]]);
    w.run(15_000);
    w.groups(&[&[2, 3]]);
    w.run(15_000);
    for i in [0, 2, 3] {
        assert!(w.texts(i).is_empty(), "{}", w.pcs[i].name);
        let p = &w.pcs[i];
        let note = p.store.room_get::<(Vec<Hash>, Vec<Hash>)>(p.room.as_ref().unwrap().n, "settle deletes").unwrap();
        assert_eq!(note, None, "nothing is left to do");
    }
}

/// Dee asks for the keys, and everyone she asks goes away before they can answer. That says nothing about the next one, so
/// she doesn't wait for minutes when the answer of that one gets lost.
#[test]
fn whoever_was_passed_by_asks_again_soon() {
    let mut w = World::room(&["Ana", "Ben", "Cy", "Dee"]);
    w.groups(&[&[0, 1, 2]]);
    for i in 0..50 {
        w.with(i % 3, |r, cx| r.renew(cx)).unwrap();
        w.run(200);
    }
    w.welcomes = Some((3, Welcomes::Lost));
    let asks = |w: &mut World| {
        for _ in 0..3000 {
            if w.wire.iter().any(|m| m.1 == 3 && matches!(m.3, Msg::Package(_))) {
                return;
            }
            w.run(20);
        }
        panic!("she asks nobody");
    };
    for i in 0..6 {
        w.connect(3, i % 3);
        asks(&mut w);
        w.cut(3, i % 3);
        w.run(1000);
    }
    w.groups(&[&[0, 1, 2, 3]]);
    asks(&mut w);
    w.run(5000);
    w.welcomes = None;
    w.run(45_000);
    w.agree(&[0, 1, 2, 3]);
}

#[test]
fn a_search_goes_by_the_newest_text() {
    let mut w = World::room(&["Carol", "Alice", "Bob"]);
    let h = w.say(1, "the dragon sleeps");
    w.run(1000);
    w.groups(&[&[0, 1]]);
    for text in ["the lion sleeps", "the unicorn **sle**eps"] {
        w.with(1, |r, cx| r.say(cx, &What::Edit { of: h, text: text.into() })).unwrap();
        w.run(500);
    }
    // An edit by someone else counts for nothing.
    w.with(0, |r, cx| r.say(cx, &What::Edit { of: h, text: "a toad".into() })).unwrap();
    w.groups(&[&[0, 1, 2]]);
    w.run(2000);
    for p in &w.pcs {
        let finds = |t: &str| p.store.search(t, None, w.now + 10_000, 10).unwrap().len();
        assert_eq!(["unicorn sleeps", "lion", "dragon", "toad"].map(finds), [1, 0, 0, 0], "{}", p.name);
    }
}

/// The news of a removal gets to people at different moments. Whoever has it first isn't sent the whole list by everyone who
/// doesn't know yet what they are talking about.
#[test]
fn a_removal_sends_only_the_removal() {
    for slow in 1..6 {
        let mut w = World::room(&["Ann", "Ben", "Cid", "Dan", "Eve"]);
        w.slow = slow;
        w.run(10_000);
        let before = w.changes;
        w.remove(0, 4);
        w.run(10_000);
        w.agree(&[0, 1, 2, 3]);
        // One for each of the others, and a few of them may get it twice.
        assert!(w.changes - before <= 8, "{} changes with {slow}", w.changes - before);
    }
}

/// Zoe says something in one half of a room while the other half removes her. The one half keeps it and the other never gets
/// it, but they don't compare all of their last messages again and again because of that.
#[test]
fn a_removal_in_a_split_room_doesnt_leave_them_comparing() {
    let names: Vec<&'static str> = (0..20).map(|i| &*format!("P{i}").leak()).collect();
    let mut w = World::room(&names);
    let zoe = 19;
    for i in 0..20 {
        w.say(i, "to all");
        w.run(500);
    }
    let (here, there): (Vec<usize>, Vec<usize>) = ((0..10).collect(), (10..20).collect());
    w.groups(&[&here, &there]);
    w.say(zoe, "to one half");
    w.remove(0, zoe);
    w.run(10_000);
    let all: Vec<usize> = (0..zoe).collect();
    w.groups(&[&all]);
    w.run(120_000);
    w.with(0, |r, cx| r.say(cx, &What::text("hello"))).unwrap();
    w.run(120_000);
    assert_ne!(w.texts(0), w.texts(10));
    w.rate = 1 << 30;
    w.bytes.clear();
    for i in 0..4 {
        w.say(i, "more");
        w.run(35_000);
    }
    let sent = w.bytes["History"].1;
    assert!(sent < 600_000, "{sent} bytes");
}

#[test]
fn a_calm_room_sends_little() {
    let mut w = World::room(&["Ana", "Ben", "Cleo"]);
    w.say(0, "hi");
    w.run(300_000);
    let before = w.sent;
    w.run(960_000);
    // Each tells the two others what is here every four minutes, instead of every 30 seconds.
    assert!(w.sent - before <= 60, "{} messages", w.sent - before);
    // Something that got lost on the way still comes soon after it was said.
    w.say(1, "lost");
    w.wire.clear();
    w.run(35_000);
    w.agree_on(&[0, 1, 2], &["hi", "lost"]);
}

/// In a big room only some say that they have the newest keys. If hardly anyone is there, it mustn't happen that none of them
/// does, and that someone who was alone wins over all of them.
#[test]
fn few_who_are_there_win_over_one_who_was_cut_off() {
    let n = 42;
    let names: Vec<&'static str> = (0..n).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names[..1]);
    w.pcs.extend(names[1..].iter().map(|x| Pc::new(x)));
    let invite = w.invite(0, false);
    (1..n).for_each(|i| w.join_with(i, 0, &invite));
    w.run(5000);
    w.agree(&(0..n).collect::<Vec<_>>());
    w.groups(&[]);
    w.run(2000);
    // The turns come from the new keys, so these are as unlucky as it gets: none of the few is among the first 32, and the
    // one who is alone is.
    let turn = |w: &World, e: Hash, i: usize| {
        let of = |j: usize| Hash::of("warble note turn", &[&e.0, &w.pcs[j].me.device.0]);
        (0..n).filter(|j| of(*j) < of(i)).count()
    };
    let (mut few, mut alone) = (vec![], None);
    for i in 1..n {
        w.with(i, |r, cx| r.renew(cx)).unwrap();
        let e = w.pcs[i].room.as_ref().unwrap().epoch().unwrap();
        if turn(&w, e, i) < 32 {
            alone = alone.or(Some(i));
        } else if few.is_empty() {
            few = (i + 1..n).rev().filter(|j| turn(&w, e, *j) >= 32).take(4).collect();
            few.push(i);
        }
        if alone.is_some() && !few.is_empty() {
            break;
        }
    }
    let alone = alone.unwrap();
    assert!(few.len() > 2 && !few.contains(&alone));
    // Not everything comes at once.
    w.slow = 7;
    w.groups(&[&few]);
    w.run(40_000);
    w.agree(&few);
    let mut both = few.clone();
    both.push(alone);
    w.groups(&[&both]);
    for _ in 0..200 {
        w.run(200);
        let lost = few.iter().find(|i| !w.pcs[**i].room.as_ref().unwrap().is_in());
        assert!(lost.is_none(), "{lost:?} gave way to someone who was alone");
    }
    w.agree(&both);
}

/// Whoever is in a big room pays little for those who join, and nothing for being there. These limits are what a computer on
/// an ordinary Wi-Fi bears beside everything else, so a change that needs more needs another idea.
#[test]
fn newcomers_cost_a_big_room_little() {
    let (n, more) = (40, 8);
    let names: Vec<&'static str> = (0..n + 1 + more).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names[..1]);
    w.pcs.extend(names[1..].iter().map(|x| Pc::new(x)));
    let invite = w.invite(0, false);
    (1..n).for_each(|i| w.join_with(i, 0, &invite));
    w.run(5000);
    (1..n).for_each(|i| (1..i).for_each(|j| w.connect(i, j)));
    w.run(60_000);
    w.agree(&(0..n).collect::<Vec<_>>());
    (w.slow, w.rate) = (1, 2_500_000);

    // How many messages went out for each link and direction, how many of all bytes for each PC, and the most messages that
    // went out of one of them in a second.
    let load = |w: &mut World| {
        let (pcs, loads) = (w.pcs.iter().filter(|p| p.room.is_some()).count(), std::mem::take(&mut w.loads));
        let all = |at: usize| loads.values().map(|l| l[at]).sum::<usize>();
        (all(0) as f64 / (pcs * (pcs - 1)) as f64, all(1) / pcs, loads.values().map(|l| l[0]).max().unwrap_or(0))
    };
    w.loads.clear();
    w.run(30_000);
    let rest = load(&mut w);
    assert!(rest.0 < 1.5 && rest.1 < 20_000, "{rest:?} while nothing happens");

    let join = |w: &mut World, i: usize| {
        w.join_with(i, 0, &invite);
        for j in 1..i {
            w.connect(i, j);
            w.run(20);
        }
    };
    join(&mut w, n);
    w.run(3000);
    w.agree(&(0..=n).collect::<Vec<_>>());
    w.run(25_000);
    let one = load(&mut w);
    assert!(one.0 < 8.0 && one.1 < 450_000 && one.2 < 4 * n, "{one:?} for one newcomer");

    for i in n + 1..n + 1 + more {
        join(&mut w, i);
        w.run(1500);
    }
    w.run(4000);
    w.agree(&(0..n + 1 + more).collect::<Vec<_>>());
    // They come so fast that one hello does for several of them.
    let many = load(&mut w);
    assert!(many.0 < 30.0 && many.1 < 1_700_000 && many.2 < 8 * n, "{many:?} for {more} newcomers");
}

/// Someone heard that another one joined, but went offline before the keys changed for it. Once back, they don't change the
/// keys by themselves while nobody is there who could say that the others went on long ago.
#[test]
fn whoever_comes_back_first_doesnt_split_the_room() {
    let mut w = World::room(&["Ana", "Ben", "Cleo"]);
    w.pcs.push(Pc::new("Dan"));
    let epoch = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().epoch();
    let invite = w.invite(0, false);
    w.groups(&[&[0, 1, 2]]);
    w.run(2000);
    let before = epoch(&w, 2);
    w.join_with(3, 0, &invite);
    while w.pcs[2].room.as_ref().unwrap().members().list().devices().count() < 4 {
        w.run(20);
    }
    w.groups(&[&[0, 1, 3]]);
    assert_eq!(epoch(&w, 2), before);
    w.run(200_000);
    assert_ne!(epoch(&w, 0), before);
    assert_eq!(epoch(&w, 2), before, "Cleo changed the keys alone");
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(10_000);
    w.agree(&[0, 1, 2, 3]);
}

/// Each of them joined while only the owner was online, so most of them lack a lot. Then all of them start at once.
#[test]
fn a_room_that_never_met_comes_online_at_once() {
    let n = 24;
    let names: Vec<&'static str> = (0..n).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names[..1]);
    w.pcs.extend(names[1..].iter().map(|x| Pc::new(x)));
    let invite = w.invite(0, false);
    for i in 1..n {
        w.join_with(i, 0, &invite);
        w.run(1000);
        w.cut(i, 0);
    }
    w.run(20_000);
    (w.slow, w.rate) = (1, 2_500_000);
    for i in 0..n {
        (0..i).for_each(|j| w.connect(i, j));
        w.run(100);
    }
    w.run(25_000);
    w.agree(&(0..n).collect::<Vec<_>>());
}

/// The keys of the owner's half change so often that no epoch lasts long there. It still counts as the owner's.
#[test]
fn a_busy_half_still_has_its_owner() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dan", "Eve"]);
    w.groups(&[&[0, 1], &[2, 3, 4]]);
    w.with(2, |r, cx| r.renew(cx)).unwrap();
    for _ in 0..10 {
        w.with(0, |r, cx| r.renew(cx)).unwrap();
        w.run(6000);
    }
    w.groups(&[&[0, 1, 2, 3, 4]]);
    for _ in 0..100 {
        w.run(200);
        assert!(w.pcs[0].room.as_ref().unwrap().is_in(), "the owner gave way");
    }
    w.agree(&[0, 1, 2, 3, 4]);
}

/// A room has split, and nothing happens in it. The two halves still find together soon after they meet.
#[test]
fn a_calm_room_that_has_split_doesnt_stay_like_that() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dan"]);
    w.groups(&[&[0, 1], &[2, 3]]);
    w.with(0, |r, cx| r.renew(cx)).unwrap();
    w.with(2, |r, cx| r.renew(cx)).unwrap();
    w.run(1_200_000);
    let epoch = |w: &World, i: usize| w.pcs[i].room.as_ref().unwrap().epoch();
    assert_ne!(epoch(&w, 0), epoch(&w, 2));
    w.groups(&[&[0, 1, 2, 3]]);
    // Whatever they say at first is lost.
    w.wire.clear();
    w.run(75_000);
    w.agree(&[0, 1, 2, 3]);
}

/// Lets a new person in at the door of `by`, and gives their number, the request for the keys, and the list they got.
fn at_the_door(w: &mut World, name: &'static str, by: usize) -> (usize, room::Request, Vec<SignedChange>) {
    w.pcs.push(Pc::new(name));
    let who = w.pcs.len() - 1;
    let i = w.invite(by, false);
    w.let_in(who, by, &i);
    let (id, now) = (w.pcs[by].room.as_ref().unwrap().id, w.now);
    let r = room::Request::new(&w.pcs[who].me, id, now).unwrap();
    let (device, package) = (w.pcs[who].me.device, r.package.clone());
    let list = w.pcs[by].room.as_ref().unwrap().members().missing(&[]);
    assert!(w.with(by, |r, cx| r.at_door(cx, device, package)));
    (who, r, list)
}

fn keys_for(w: &mut World, by: usize, who: usize) -> Option<room::Keys> {
    let d = w.pcs[who].me.device;
    w.pcs[by].events.iter().find_map(|e| if let Event::Keys(to, k) = e { (*to == d).then(|| k.clone()) } else { None })
}

fn go_in(w: &mut World, who: usize, r: room::Request, list: Vec<SignedChange>) {
    let p = &mut w.pcs[who];
    let cx = Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now };
    p.room = Some(Room::enter(cx, list).unwrap());
    w.with(who, |room, cx| room.asked_at_door(cx, r));
}

fn epochs(w: &World, i: usize) -> usize {
    w.pcs[i].events.iter().filter(|e| **e == Event::Epoch).count()
}

/// Someone who comes into a room of twenty at the door of one who doesn't change the keys gets them there. They cross only
/// the line between the two members, and the keys change once, although it takes a while until the list is there.
#[test]
fn the_keys_come_through_the_door() {
    let names: Vec<&'static str> = (0..20).map(|i| &*format!("P{i}").leak()).collect();
    let mut w = World::room(&names);
    w.run(5000);
    let was = epochs(&w, 0);
    (w.rate, w.bytes) = (1 << 30, BTreeMap::new());
    let (who, r, list) = at_the_door(&mut w, "Nina", 19);
    let has = w.pcs[19].room.as_ref().unwrap().members().heads();
    // The room goes on meanwhile.
    w.act(0, Act::Set(Setting::Name("while she waits".into())));
    w.run(3000);
    let keys = keys_for(&mut w, 19, who).expect("they came to the door");
    assert_eq!(w.bytes.get("Welcome").map(|b| b.0), Some(1), "nobody else has to carry them: {:?}", w.bytes);
    assert_eq!(w.bytes.get("Pass").map_or(0, |b| b.0 / 1000), 0);
    w.run(20_000);
    go_in(&mut w, who, r, list);
    let more = w.pcs[19].room.as_ref().unwrap().members().missing(&has);
    w.with(who, |r, cx| r.learn(cx, more)).unwrap();
    w.with(who, |r, cx| r.from_door(cx, Some(keys))).unwrap();
    assert!(w.with(who, |r, _| r.is_in()), "she can read at once");
    (0..20).for_each(|i| w.connect(i, who));
    w.run(20_000);
    w.agree(&(0..21).collect::<Vec<_>>());
    assert_eq!(epochs(&w, 0) - was, 1);
}

/// Their first links stand before the keys have changed. The request from the door still counts, and there is no other.
#[test]
fn links_may_come_before_the_keys_from_the_door() {
    for (door, slow) in [(0, 0), (2, 0), (2, 5)] {
        let mut w = World::room(&["Ana", "Ben", "Cem"]);
        w.run(5000);
        (w.slow, w.rate, w.bytes) = (slow, 1 << 30, BTreeMap::new());
        let was = epochs(&w, 0);
        let (who, r, list) = at_the_door(&mut w, "Nina", door);
        go_in(&mut w, who, r, list);
        (0..3).for_each(|i| w.connect(i, who));
        w.run(5000);
        let keys = keys_for(&mut w, door, who).expect("they came to the door");
        w.with(who, |r, cx| r.from_door(cx, Some(keys))).unwrap();
        w.run(10_000);
        w.agree(&[0, 1, 2, 3]);
        assert_eq!(epochs(&w, 0) - was, 1);
        assert_eq!(w.bytes.get("Welcome").map_or(0, |b| b.0), usize::from(door != 0));
    }
}

/// The door closes before the keys are there, so they come over a link. And nobody can ask in the name of someone else.
#[test]
fn without_keys_from_the_door() {
    let mut w = World::room(&["Ana", "Ben", "Cem"]);
    let (who, r, list) = at_the_door(&mut w, "Nina", 2);
    let (nina, package) = (w.pcs[who].me.device, r.package.clone());
    w.with(2, |r, _| r.left_door(&nina));
    w.run(5000);
    assert!(keys_for(&mut w, 2, who).is_none());
    go_in(&mut w, who, r, list);
    (0..3).for_each(|i| w.connect(i, who));
    w.with(who, |r, cx| r.from_door(cx, None)).unwrap();
    w.run(10_000);
    w.agree(&[0, 1, 2, 3]);

    let (was, ben) = (epochs(&w, 0), w.pcs[1].me.device);
    assert!(!w.with(2, |r, cx| r.at_door(cx, ben, package)));
    let own = room::Request::new(&w.pcs[1].me, w.pcs[2].room.as_ref().unwrap().id, w.now).unwrap().package;
    assert!(!w.with(2, |r, cx| r.at_door(cx, nina, own)));
    w.run(5000);
    assert_eq!(epochs(&w, 0), was);
}

/// Whoever came in at a door and then lost their data isn't taken for someone who got the keys there.
#[test]
fn lost_data_after_a_door() {
    for (door, later) in [(false, 120_000), (true, 5_000), (true, 120_000)] {
        let mut w = World::room(&["Ana", "Ben", "Cem", "Dan"]);
        w.run(5000);
        let who = if door {
            let (who, r, list) = at_the_door(&mut w, "Nina", 2);
            go_in(&mut w, who, r, list);
            w.run(5000);
            let keys = keys_for(&mut w, 2, who).unwrap();
            w.with(who, |r, cx| r.from_door(cx, Some(keys))).unwrap();
            let nina = w.pcs[who].me.device;
            w.with(2, |r, _| r.left_door(&nina));
            who
        } else {
            w.pcs.push(Pc::new("Nina"));
            w.join(4, 2);
            4
        };
        (0..4).for_each(|i| w.connect(i, who));
        w.run(later);
        // Nina lost her data, and now only Dan reaches her, and only Cem reaches Dan.
        (0..4).for_each(|i| w.cut(i, who));
        (0..2).for_each(|i| w.cut(i, 3));
        w.cut(1, 2);
        w.run(20_000);
        let list = w.pcs[3].room.as_ref().unwrap().members().missing(&[]);
        let p = &mut w.pcs[who];
        p.store = Store::in_memory().unwrap();
        let cx = Cx { store: &p.store, me: &p.me, now: w.now, tick: w.now };
        p.room = Some(Room::enter(cx, list).unwrap());
        w.connect(3, who);
        let from = w.now;
        while !w.with(who, |r, _| r.is_in()) && w.now - from < 600_000 {
            w.run(500);
        }
        let took = w.now - from;
        assert!(took < 120_000, "at a door: {door}, {later} ms later: it took {took} ms");
    }
}

/// Zoe was removed and came back. What she says while one of the others is away has to get to them afterwards.
#[test]
fn whoever_was_let_back_in_is_heard_by_those_who_were_away() {
    let names: Vec<&'static str> = (0..20).map(|i| &*format!("P{i}").leak()).collect();
    let mut w = World::room(&names);
    let zoe = 19;
    for i in 0..20 {
        w.say(i, "to all");
        w.run(500);
    }
    w.remove(0, zoe);
    w.run(10_000);
    w.join(zoe, 0);
    w.run(5000);
    w.act(0, Act::LetIn { who: w.id(zoe), yes: true });
    w.run(60_000);
    let all: Vec<usize> = (0..20).collect();
    w.groups(&[&all]);
    w.run(60_000);
    let most: Vec<usize> = all.iter().copied().filter(|i| *i != 5).collect();
    w.groups(&[&most, &[5]]);
    w.run(5_000);
    w.say(zoe, "I am back");
    w.run(60_000);
    w.groups(&[&all]);
    w.run(60_000);
    assert!(w.texts(5).iter().any(|t| t == "I am back"));
}

/// A room of 30 of whom ten are online, with little room on their lines. Then someone comes in, and `hinder` may change or drop
/// what is on its way. Gives how long they took, and how many bytes the one who let them in sent them.
fn comes_into_a_big_room(hinder: impl Fn(&World, usize, usize, Msg) -> Option<Msg>) -> (World, i64, usize) {
    comes_in_while(hinder, |_| vec![])
}

/// The same while someone who is there sends more, every 3 s.
fn comes_in_while(
    hinder: impl Fn(&World, usize, usize, Msg) -> Option<Msg>,
    more: impl Fn(i64) -> Vec<Msg>,
) -> (World, i64, usize) {
    let (n, here) = (30, 10);
    let names: Vec<&'static str> = (0..=n).map(|i| &*Box::leak(format!("P{i}").into_boxed_str())).collect();
    let mut w = World::room(&names[..1]);
    w.pcs.extend(names[1..].iter().map(|x| Pc::new(x)));
    let invite = w.invite(0, false);
    (1..n).for_each(|i| w.join_with(i, 0, &invite));
    w.run(5000);
    (here..n).for_each(|i| w.cut(i, 0));
    (1..here).for_each(|i| (1..i).for_each(|j| w.connect(i, j)));
    w.run(60_000);
    (w.slow, w.rate) = (1, 47_000);
    w.join_with(n, 0, &invite);
    (1..here).for_each(|i| w.connect(n, i));
    let (start, mut large) = (w.now, 0);
    while !w.pcs[n].room.as_ref().unwrap().is_in() {
        assert!(w.now - start < 120_000, "never got in");
        // Each is looked at once, when it is about to arrive.
        let due = w.wire.iter().take_while(|m| m.0 <= w.now).count();
        let soon: Vec<_> = w.wire.drain(..due).collect();
        for (at, from, to, m) in soon.into_iter().rev() {
            if from == 0 && to == n {
                large += pack(&m).len();
            }
            if let Some(m) = hinder(&w, from, to, m) {
                w.wire.push_front((at, from, to, m));
            }
        }
        if (w.now - start) % 3000 == 1000 {
            let at = w.now;
            more(at - start).into_iter().for_each(|m| w.wire.push_front((at, 5, n, m)));
        }
        w.run(20);
    }
    let took = w.now - start;
    w.hung = None;
    w.say(n, "here I am");
    w.run(40_000);
    w.agree(&(0..here).chain([n]).collect::<Vec<_>>());
    assert!(w.texts(3).contains(&"here I am".to_owned()));
    (w, took, large)
}

/// The keys of everyone are most of what a newcomer needs, and they come from all who are there.
#[test]
fn everyone_helps_a_newcomer_into_a_big_room() {
    let (_, took, large) = comes_into_a_big_room(|_, _, _, m| Some(m));
    assert!(took < 14_000 && large < 130_000, "{took} ms, {large} bytes from one of them");
}

/// Two of them send something else than they were asked for, and one says nothing.
#[test]
fn wrong_keys_dont_keep_a_newcomer_out() {
    let (_, took, _) = comes_into_a_big_room(|_, from, _, m| match m {
        Msg::Tree(_) if from == 2 || from == 3 => {
            let mut b = pack(&m);
            if b.len() > 5000 {
                let middle = b.len() / 3;
                b[middle] ^= 1;
            }
            unpack(&b).ok()
        }
        Msg::Tree(_) if from == 4 && pack(&m).len() > 5000 => None,
        m => Some(m),
    });
    assert!(took < 25_000, "{took} ms");
}

/// A welcome can name keys that nobody has, or be wrong as a whole. Each one only counts for itself, so the right one gets
/// there beside them, and hardly later.
#[test]
fn welcomes_that_lead_nowhere_hold_up_nobody() {
    let welcome = |names| {
        let line = vec![(Hash(random()), vec![])];
        vec![Msg::Tree(Tree::Welcome { line, bytes: vec![1], names, new: vec![] })]
    };
    for names in [0, 1, 2000] {
        let more = |_| welcome((0..names).map(|_| Hash(random())).collect());
        let (_, took, _) = comes_in_while(|_, _, _, m| Some(m), more);
        assert!(took < 16_000, "{took} ms with {names}");
    }
    // Here something that is missing comes every now and then, so it looks as if it got on.
    let all: Vec<Vec<u8>> = (0..40).map(|i| vec![i; 100]).collect();
    let more = |t: i64| {
        let new = all[..(t / 3000) as usize + 1].to_vec();
        let (line, names) = (vec![(Hash(random()), vec![])], all.iter().map(|n| tree::name(n)).collect());
        vec![Msg::Tree(Tree::Welcome { line, bytes: vec![1], names, new })]
    };
    let (_, took, _) = comes_in_while(|_, _, _, m| Some(m), more);
    assert!(took < 16_000, "{took} ms");
}

/// Versions from before don't know of it. With them, the keys come with the welcome, as they always did.
#[test]
fn older_versions_still_let_newcomers_into_a_big_room() {
    comes_into_a_big_room(|_, _, _, m| (!matches!(m, Msg::Tree(_))).then_some(m));
    // Some of them know it, but not the one who lets them in, or the other way round.
    comes_into_a_big_room(|_, from, to, m| (from % 2 == 1 && to > 1 || !matches!(m, Msg::Tree(_))).then_some(m));
    comes_into_a_big_room(|_, from, to, m| (from % 2 == 0 && to % 2 == 0 || !matches!(m, Msg::Tree(_))).then_some(m));
}

/// Whoever let them in goes offline right after that. The others have all the rest.
#[test]
fn a_newcomer_gets_in_without_whoever_let_them_in() {
    let gone = Cell::new(false);
    let (_, took, _) = comes_into_a_big_room(|_, from, to, m| {
        let was = gone.get();
        // The change of the keys has to reach someone.
        if from == 0 && to == 30 && matches!(m, Msg::Tree(_)) && pack(&m).len() > 5000 {
            gone.set(true);
        }
        (!was || to != 30 && from != 30 || from != 0 && to != 0).then_some(m)
    });
    assert!(took < 25_000, "{took} ms");
}

/// An old copy of Bob's files is put back again and again. Each time it takes a new key, and knows of none of those before.
/// Devices that are left behind are taken off, but their places only come free for who knows that. So whoever hears of the
/// new key from the old one adds it once more, unless Bob has taken a device off since.
#[test]
fn an_old_copy_goes_on_with_a_new_key_many_times() {
    for stolen in [false, true] {
        let mut w = World::room(&["Alice", "Bob"]);
        let (bob, old) = (w.id(1), w.pcs[1].me.device);
        let key = Key::from_seed(&w.pcs[1].master.identity());
        let base = w.pcs[0].room.as_ref().unwrap().members().heads();
        let off = |c: &DeviceCard, made: i64| Signed::new(&key, Use::Gone, DeviceGone::of(c, made));
        let has = |w: &World, d: &Hash| {
            let list = w.pcs[0].room.as_ref().unwrap().list();
            (list.members[&bob].devices.contains_key(d), list.members[&bob].devices.len())
        };
        w.hung = Some(1);
        let mut cards: Vec<Signed<DeviceCard>> = vec![];
        for i in 0..14 {
            w.run(1000);
            let new = w.pcs[1].other("Bob with a new key").me.card;
            let change = |w: &World, after: Vec<Hash>, act: Act| {
                let room = w.pcs[0].room.as_ref().unwrap().members().room();
                let (epoch, time) = (Hash::ZERO, w.now);
                let c = Change { room, by: old, after, epoch, time, ahead: 0, past: vec![], salt: random(), act };
                SignedChange::new(&w.pcs[1].me.key, c)
            };
            let adds = change(&w, base.clone(), Act::Device(Box::new(new.clone())));
            let gone = Act::DeviceGone { card: off(&w.pcs[1].me.card.what, -w.now), last: None };
            let goes = change(&w, vec![adds.id()], gone);
            w.with(0, |r, cx| r.receive(cx, old, Msg::Changes(vec![adds, goes].into())).unwrap());
            let d = new.what.id();
            if stolen && i == 13 {
                assert!(!has(&w, &d).0, "whoever has the old key brings nobody in any more");
                break;
            }
            let (is_in, all) = has(&w, &d);
            assert!(is_in && all <= 9, "{i}: {is_in}, {all} devices");
            cards.push(new);
            // The new one sees to it that there is a place for the next.
            if all >= 9 {
                let first = cards.remove(0);
                let card = off(&first.what, -w.now);
                w.act(0, Act::DeviceGone { card, last: None });
            }
            if stolen && i == 12 {
                let card = off(&cards.pop().unwrap().what, w.now);
                w.act(0, Act::DeviceGone { card, last: None });
            }
        }
    }
}

/// Cleo removes Dave and clears what Dave said, while Ana takes away Cleo's rights. Nobody was removed in the end, so what
/// Dave said is there again for everyone, also for those who heard Cleo first, and after a restart.
#[test]
fn what_was_cleared_for_nothing_comes_back() {
    for restarts in [false, true] {
        let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
        w.act(0, Act::Role { who: w.id(2), role: Role::Admin });
        let m = w.say(3, "holiday photos");
        w.say(3, "deleted anyway");
        w.run(5000);
        w.groups(&[&[1, 2, 3], &[0]]);
        w.with(1, |r, cx| r.say(cx, &What::React { of: m, emoji: "x".into(), on: true })).unwrap();
        w.run(1000);
        w.remove_and_clear(2, 3);
        w.act(0, Act::Role { who: w.id(2), role: Role::Member });
        w.run(5000);
        assert!(w.texts(1).is_empty() && w.texts(2).is_empty(), "it is gone at once");
        let copy = Store::in_memory().unwrap();
        w.pcs[1].store.copy_to(&copy, true).unwrap();
        let n = w.pcs[1].room.as_ref().unwrap().n;
        assert!(copy.is_hidden(n, &m).unwrap() && !copy.is_set_aside(n, &m).unwrap(), "no copy has the text");
        if restarts {
            w.with(1, |r, cx| r.read_again(cx)).unwrap();
        }
        w.groups(&[&[0, 1, 2, 3]]);
        w.run(60_000);
        for i in 0..4 {
            assert_eq!(w.texts(i), ["holiday photos", "deleted anyway"], "{}", w.pcs[i].name);
            let r = w.pcs[i].room.as_ref().unwrap();
            assert_eq!(
                w.pcs[i].store.about(r.n, &m).unwrap().len(),
                1,
                "the reaction as well, restarts {restarts}, {}",
                w.pcs[i].name
            );
        }
    }
}

/// Two admins remove Dave at the same time, and one of them clears what he said. That counts, whichever goes first, and
/// once everyone knows, nothing of it is left.
#[test]
fn whoever_clears_is_heard_beside_another_removal() {
    for (first, second) in [(0, 2), (2, 0)] {
        for clears in [0, 2] {
            let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
            w.act(0, Act::Role { who: w.id(2), role: Role::Admin });
            let m = w.say(3, "spam");
            w.say(1, "hello");
            w.run(5000);
            w.groups(&[&[0, 1], &[2, 3]]);
            for by in [first, second] {
                if by == clears {
                    w.remove_and_clear(by, 3)
                } else {
                    w.remove(by, 3)
                }
                w.run(1500);
            }
            w.groups(&[&[0, 1, 2]]);
            w.run(60_000);
            w.agree_on(&[0, 1, 2], &["hello"]);
            for p in &w.pcs[..3] {
                let n = p.room.as_ref().unwrap().n;
                assert!(!p.store.is_set_aside(n, &m).unwrap(), "{} still has it", p.name);
            }
        }
    }
}

/// While someone is away, what was cleared stays hidden, for a month at most.
#[test]
fn what_was_cleared_is_wiped_after_a_month() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
    let m = w.say(3, "spam");
    w.run(5000);
    w.groups(&[&[0, 1, 3]]);
    w.remove_and_clear(0, 3);
    w.run(20_000);
    let kept = |w: &World| w.pcs[1].store.is_set_aside(w.pcs[1].room.as_ref().unwrap().n, &m).unwrap();
    assert!(w.texts(1).is_empty() && kept(&w), "Cleo doesn't know yet");
    w.now += 31 * 86_400_000;
    w.run(5000);
    assert!(w.texts(1).is_empty() && !kept(&w));
}

/// What someone deletes by itself while it is hidden stays deleted if the removal comes to nothing.
#[test]
fn what_was_deleted_while_it_was_hidden_stays_gone() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
    w.act(0, Act::Role { who: w.id(2), role: Role::Admin });
    let m = w.say(3, "spam");
    w.say(3, "not so bad");
    w.run(5000);
    w.groups(&[&[1, 2], &[0, 3]]);
    w.remove_and_clear(2, 3);
    w.act(0, Act::Role { who: w.id(2), role: Role::Member });
    w.with(3, |r, cx| r.say(cx, &What::Delete { of: vec![m] })).unwrap();
    w.run(5000);
    w.groups(&[&[0, 1, 2, 3]]);
    w.run(60_000);
    for i in 0..4 {
        assert_eq!(w.texts(i), ["not so bad"], "{}", w.pcs[i].name);
    }
}

/// Cleo has something by Dave that nobody else got before Dave was removed and cleared. It comes here hidden, and nothing
/// of it stays either.
#[test]
fn what_comes_after_it_was_cleared_is_wiped_too() {
    let mut w = World::room(&["Ana", "Ben", "Cleo", "Dave"]);
    w.groups(&[&[2, 3], &[0, 1]]);
    let m = w.say(3, "spam");
    w.run(3000);
    w.say(3, "more spam");
    w.groups(&[&[0, 3]]);
    w.run(5000);
    w.groups(&[&[0, 1]]);
    w.remove_and_clear(0, 3);
    w.run(5000);
    w.groups(&[&[0, 1, 2]]);
    w.run(60_000);
    for p in &w.pcs[..3] {
        let n = p.room.as_ref().unwrap().n;
        let left = p.store.hidden(n).unwrap().iter().any(|(h, _)| p.store.is_set_aside(n, h).unwrap());
        assert!(!left && p.store.op(n, &m).unwrap().is_none_or(|o| o.what.is_none()), "{}", p.name);
    }
}
/// Someone came and went while a friend was away, and told nobody but those who let them in what they are called. Whoever
/// was in the room then learns it, and who comes later doesn't.
#[test]
fn the_name_of_someone_who_left_goes_to_those_who_were_there() {
    for cleared in [false, true] {
        let mut w = World::room(&["Ana", "Ben"]);
        w.cut(0, 1);
        let cy = w.pcs.len();
        w.pcs.push(Pc::new("Cy"));
        w.join(cy, 0);
        w.run(5000);
        let room = w.pcs[0].room.as_ref().unwrap().id;
        let named = |w: &World, name: &str, ms: i64| {
            let profile = Profile { name: name.into(), face: Icon::Letter, nick: false };
            let me = &w.pcs[cy].me;
            Signed::new(&me.key, Use::Name, Named { room, by: me.device, at: Moment { ms, tick: 0 }, profile })
        };
        let name = named(&w, "Cy", w.now);
        w.with(0, |r, cx| r.take_names(cx, vec![name.clone()])).unwrap();
        w.run(1000);
        if cleared {
            w.remove_and_clear(0, cy)
        } else {
            w.remove(0, cy)
        }
        w.cut(0, cy);
        w.run(5000);
        w.connect(0, 1);
        w.run(5000);
        let dee = w.pcs.len();
        w.pcs.push(Pc::new("Dee"));
        w.join(dee, 0);
        w.run(5000);

        let (ana, ben, late) = (w.pcs[0].me.device, w.pcs[1].me.device, w.pcs[dee].me.device);
        // What Ana says to someone that she knows, and what they ask her for then.
        let offer = |w: &mut World, to: usize, d: &Hash| {
            let known = w.with(0, |r, cx| r.known_names(cx.me, d, false));
            let lacks = w.with(to, |r, _| r.lacks_names(&known).0);
            w.with(0, |r, cx| r.names_for(cx.me, d, &lacks.into_iter().collect()))
        };
        let names = offer(&mut w, 1, &ben);
        assert_eq!(names.iter().map(|n| n.what.profile.name.as_str()).collect::<Vec<_>>(), ["Cy"]);
        w.with(1, |r, cx| r.take_names(cx, names)).unwrap();
        let both = [(0, ben), (1, ana)].map(|(i, d)| w.with(i, |r, cx| r.known_names(cx.me, &d, false)));
        assert_eq!(both[0], both[1], "they agree, so neither asks again");
        assert!(offer(&mut w, 1, &ben).is_empty());
        assert!(offer(&mut w, dee, &late).is_empty(), "they were gone before");

        // What they call themselves after that is nobody's business here.
        let later = named(&w, "Somebody else", w.now + 2 * 60 * 60 * 1000);
        w.with(0, |r, cx| r.take_names(cx, vec![later])).unwrap();
        assert!(w.with(0, |r, cx| r.known_names(cx.me, &ben, false)).is_empty());
    }
}
