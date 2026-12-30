// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The keys of a call, between simulated PCs.

use std::collections::BTreeSet;

use warble_crypto::hybrid::{Key, Seed, Use};
use warble_crypto::identity::Master;
use warble_crypto::mls::MemberKey;
use warble_crypto::{Hash, random};
use warble_sync::call::{Call, CallCx, CallMsg, CallOut};
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::members::{List, Member, Role};
use warble_sync::room::Me;

struct World {
    now: i64,
    /// How far the clock of each one is off.
    off: Vec<i64>,
    pcs: Vec<Me>,
    list: List,
    calls: Vec<Option<Call>>,
    cut: BTreeSet<(usize, usize)>,
    wire: Vec<(i64, usize, usize, Hash, CallMsg)>,
}

fn me() -> Me {
    let master = Master::new();
    let (person, key) = (master.person(), Key::from_seed(&Seed::new()));
    let card = DeviceCard {
        person: person.id(),
        key: key.public().clone(),
        address: random(),
        inbox: vec![],
        name: String::new(),
        system: String::new(),
        made: 0,
        version: 0,
    };
    let card = Signed::new(&Key::from_seed(&master.identity()), Use::Device, card);
    let device = card.what.id();
    Me { id: person.id(), device, member: MemberKey::new(device, &key), key, card, person }
}

impl World {
    fn new(n: usize) -> Self {
        let pcs: Vec<Me> = (0..n).map(|_| me()).collect();
        let mut list = List::default();
        for p in &pcs {
            let m = Member {
                person: p.person.clone().into(),
                role: Role::Member,
                bot: None,
                devices: [(p.device, p.card.what.clone())].into(),
                from: 0,
                joined: 0,
                by: p.id,
            };
            list.members.insert(p.id, m);
        }
        Self {
            now: 1000,
            off: vec![0; n],
            pcs,
            list,
            calls: (0..n).map(|_| None).collect(),
            cut: BTreeSet::new(),
            wire: vec![],
        }
    }

    fn cx(&self, i: usize) -> CallCx<'_> {
        CallCx { me: &self.pcs[i], list: &self.list, now: self.now + self.off[i] }
    }

    fn start(&mut self, i: usize) {
        self.calls[i] = Some(Call::start(self.cx(i)).unwrap());
    }

    fn join(&mut self, i: usize, by: usize) {
        let id = self.calls[by].as_ref().unwrap().id;
        self.calls[i] = Some(Call::join(self.cx(i), id).unwrap());
    }

    fn run(&mut self, ms: i64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 20;
            let (now, later): (Vec<_>, Vec<_>) =
                std::mem::take(&mut self.wire).into_iter().partition(|m| m.0 <= self.now);
            self.wire = later;
            for (_, from, to, id, m) in now {
                if self.cut.contains(&(from.min(to), from.max(to))) {
                    continue;
                }
                if let Some(mut c) = self.calls[to].take() {
                    if c.id == id {
                        c.receive(self.cx(to), m).unwrap();
                    }
                    self.calls[to] = Some(c);
                }
            }
            for i in 0..self.pcs.len() {
                let Some(mut c) = self.calls[i].take() else { continue };
                c.tick(self.cx(i)).unwrap();
                for o in c.take() {
                    let CallOut::Send(to, m) = o else { continue };
                    for j in (0..self.pcs.len()).filter(|j| *j != i) {
                        let there = |j: usize| !self.cut.contains(&(i.min(j), i.max(j)));
                        let direct = to.and_then(|d| (0..self.pcs.len()).find(|k| self.pcs[*k].device == d));
                        if direct.is_none_or(|k| k == j || !there(k)) {
                            self.wire.push((self.now + 20, i, j, c.id, m.clone()));
                        }
                    }
                }
                self.calls[i] = Some(c);
            }
        }
    }

    fn agree(&self, who: &[usize]) {
        let all: BTreeSet<Hash> = who.iter().map(|i| self.pcs[*i].device).collect();
        let key = |i: usize| self.calls[i].as_ref().unwrap().media().unwrap().1;
        for &i in who {
            let c = self.calls[i].as_ref().unwrap();
            assert_eq!(c.who().iter().copied().collect::<BTreeSet<_>>(), all, "{i} sees someone else");
            assert_eq!(key(i).key, key(who[0]).key, "{i} has another key");
        }
    }
}

#[test]
fn people_come_and_go() {
    let mut w = World::new(4);
    w.start(0);
    w.run(100);
    for i in 1..4 {
        w.join(i, 0);
        w.run(500);
    }
    w.agree(&[0, 1, 2, 3]);
    let old = w.calls[1].as_ref().unwrap().media().unwrap().1;
    // The one who started it leaves, and the next in line changes the keys.
    let mut c = w.calls[0].take().unwrap();
    c.leave(w.cx(0));
    for o in c.take() {
        if let CallOut::Send(None, m) = o {
            (1..4).for_each(|j| w.wire.push((w.now, 0, j, c.id, m.clone())));
        }
    }
    w.run(2000);
    w.agree(&[1, 2, 3]);
    assert_ne!(old.key, w.calls[1].as_ref().unwrap().media().unwrap().1.key);
}

#[test]
fn clocks_may_differ() {
    let mut w = World::new(3);
    w.off = vec![60_000, -90_000, 0];
    w.start(0);
    w.run(100);
    w.join(1, 0);
    w.run(500);
    w.agree(&[0, 1]);
    w.join(2, 0);
    w.run(500);
    w.agree(&[0, 1, 2]);
}

#[test]
fn someone_who_crashes_drops_out() {
    let mut w = World::new(3);
    w.start(0);
    w.join(1, 0);
    w.join(2, 0);
    w.run(1000);
    w.agree(&[0, 1, 2]);
    w.calls[0] = None;
    w.run(5000);
    assert!(w.calls[1].as_ref().unwrap().is_quiet(&w.pcs[0].device, w.now), "shown as reconnecting");
    w.run(8000);
    w.agree(&[1, 2]);
}

#[test]
fn a_split_call_comes_together() {
    let mut w = World::new(5);
    w.start(0);
    (1..5).for_each(|i| w.join(i, 0));
    w.run(1500);
    w.agree(&[0, 1, 2, 3, 4]);
    for a in [0, 1] {
        for b in [2, 3, 4] {
            w.cut.insert((a, b));
        }
    }
    w.run(15_000);
    w.agree(&[0, 1]);
    w.agree(&[2, 3, 4]);
    w.cut.clear();
    w.run(10_000);
    w.agree(&[0, 1, 2, 3, 4]);
}

#[test]
fn a_missing_link_does_not_matter() {
    let mut w = World::new(3);
    w.cut.insert((0, 2));
    w.start(0);
    w.join(1, 0);
    w.run(500);
    w.join(2, 1);
    w.run(15_000);
    w.agree(&[0, 1, 2]);
}

#[test]
fn strangers_stay_out() {
    let mut w = World::new(3);
    let out = w.pcs[2].id;
    w.list.members.remove(&out);
    w.start(0);
    w.join(1, 0);
    w.join(2, 0);
    w.run(3000);
    w.agree(&[0, 1]);
    assert!(!w.calls[2].as_ref().unwrap().is_in());
}

/// The call seems to go on, but whoever was in it has just lost the network.
#[test]
fn nobody_lets_them_in() {
    let mut w = World::new(4);
    w.start(0);
    w.join(1, 0);
    w.run(500);
    w.agree(&[0, 1]);
    for a in [0, 1] {
        for b in [2, 3] {
            w.cut.insert((a, b));
        }
    }
    (2..4).for_each(|i| w.join(i, 0));
    w.run(9000);
    assert!(!w.calls[2].as_ref().unwrap().is_in(), "they may still answer");
    w.run(8000);
    w.agree(&[2, 3]);
    w.cut.clear();
    w.run(10_000);
    w.agree(&[0, 1, 2, 3]);
}
