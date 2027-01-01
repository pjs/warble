// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The keys of a call, between simulated PCs.

use std::collections::{BTreeSet, HashMap, HashSet};

use warble_crypto::hybrid::{Key, Seed, Use};
use warble_crypto::identity::Master;
use warble_crypto::mls::MemberKey;
use warble_crypto::{Hash, pack, random};
use warble_sync::call::{Call, CallCx, CallMsg, CallOut};
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::members::{List, Member, Role, Since};
use warble_sync::room::Me;

struct World {
    now: i64,
    /// How far the clock of each one is off.
    off: Vec<i64>,
    /// The last moment that the last call of each one knew.
    until: Vec<i64>,
    pcs: Vec<Me>,
    list: List,
    /// The list of those who don't know yet what changed in it.
    behind: HashMap<usize, List>,
    calls: Vec<Option<Call>>,
    cut: BTreeSet<(usize, usize)>,
    /// Those that stand still. The others only see that nothing comes from there.
    hung: BTreeSet<usize>,
    /// How much longer everything takes from and to each one.
    slow: Vec<i64>,
    /// How many bytes everyone's line takes in a millisecond, and until when what they sent keeps it busy.
    rate: Option<i64>,
    busy: Vec<i64>,
    /// Nothing big gets anywhere before this moment.
    held: i64,
    /// How many bytes went out.
    bytes: usize,
    wire: Vec<(i64, usize, usize, Hash, CallMsg)>,
    /// The key that each one speaks with, and all that they have had.
    speaks: Vec<Option<[u8; 32]>>,
    /// The last key that each one got, which it may not speak with yet.
    next: Vec<Option<[u8; 32]>>,
    knows: Vec<HashSet<[u8; 32]>>,
}

fn me() -> Me {
    let master = Master::new();
    let (person, key) = (master.person(), Key::from_seed(&Seed::new()));
    let card = DeviceCard::new(person.id(), key.public().clone(), &random(), vec![], 0);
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
                from: Since::default(),
                joined: Since::default(),
                by: p.id,
                invite: None,
            };
            list.members.insert(p.id, m);
        }
        Self {
            now: 1000,
            off: vec![0; n],
            until: vec![0; n],
            pcs,
            list,
            behind: HashMap::new(),
            calls: (0..n).map(|_| None).collect(),
            cut: BTreeSet::new(),
            hung: BTreeSet::new(),
            slow: vec![0; n],
            rate: None,
            busy: vec![0; n],
            held: 0,
            bytes: 0,
            wire: vec![],
            speaks: vec![None; n],
            next: vec![None; n],
            knows: vec![HashSet::new(); n],
        }
    }

    fn cx(&self, i: usize) -> CallCx<'_> {
        CallCx { me: &self.pcs[i], list: self.behind.get(&i).unwrap_or(&self.list), now: self.now + self.off[i] }
    }

    fn start(&mut self, i: usize) {
        self.calls[i] = Some(Call::start(self.cx(i)).unwrap());
    }

    /// The same for a call that comes after another one.
    fn cx_after(&self, i: usize) -> CallCx<'_> {
        let cx = self.cx(i);
        CallCx { now: cx.now.max(self.until[i]), ..cx }
    }

    fn join(&mut self, i: usize, by: usize) {
        let id = self.calls[by].as_ref().unwrap().id;
        let wait = 1000 + 2 * (self.slow[i] + self.slow.iter().max().unwrap());
        let first = self.calls[by].as_ref().unwrap().who().first().copied();
        self.calls[i] = Some(Call::join(self.cx_after(i), id, wait, first).unwrap());
    }

    /// Puts a message on the line. The small ones don't wait for the big ones.
    fn put(&mut self, i: usize, j: usize, call: Hash, m: &CallMsg) {
        let mut at = self.now;
        let size = pack(m).len();
        self.bytes += size;
        if let Some(rate) = self.rate.filter(|_| m.is_big()) {
            self.busy[i] = self.busy[i].max(self.now) + size as i64 / rate;
            at = self.busy[i];
        }
        if m.is_big() {
            at = at.max(self.held);
        }
        self.wire.push((at + 20 + self.slow[i] + self.slow[j], i, j, call, m.clone()));
    }

    /// Says goodbye.
    fn leave(&mut self, i: usize) {
        let mut c = self.calls[i].take().unwrap();
        c.leave(self.cx(i));
        self.until[i] = c.time();
        for m in c.take().into_iter().filter_map(|o| if let CallOut::Send(_, m) = o { Some(m) } else { None }) {
            for j in (0..self.pcs.len()).filter(|j| *j != i) {
                self.put(i, j, c.id, &m);
            }
        }
    }

    /// All lines work again, and new links begin over those that were cut.
    fn back(&mut self) {
        for (a, b) in std::mem::take(&mut self.cut) {
            for (i, j) in [(a, b), (b, a)] {
                let device = self.pcs[j].device;
                if let Some(c) = &mut self.calls[i] {
                    c.linked(&device);
                }
            }
        }
    }

    fn run(&mut self, ms: i64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 20;
            let (now, later): (Vec<_>, Vec<_>) =
                std::mem::take(&mut self.wire).into_iter().partition(|m| m.0 <= self.now);
            self.wire = later;
            for (_, from, to, id, m) in now {
                if self.cut.contains(&(from.min(to), from.max(to))) || self.hung.contains(&to) {
                    continue;
                }
                if let Some(mut c) = self.calls[to].take() {
                    if c.id == id {
                        c.receive(self.cx(to), &self.pcs[from].device, m).unwrap();
                        // Another message right after this one may change them again.
                        self.knows[to].extend(c.media().map(|m| *m.1.key));
                    }
                    self.calls[to] = Some(c);
                }
            }
            for i in (0..self.pcs.len()).filter(|i| !self.hung.contains(i)).collect::<Vec<_>>() {
                let Some(mut c) = self.calls[i].take() else { continue };
                if self.rate.is_some() {
                    c.set_late(HashMap::new(), self.pcs.iter().map(|p| p.device).collect());
                }
                c.tick(self.cx(i)).unwrap();
                for o in c.take() {
                    let key = c.media().map(|m| *m.1.key);
                    if matches!(o, CallOut::Keys { .. }) {
                        self.knows[i].extend(key);
                        self.next[i] = key;
                    }
                    if matches!(o, CallOut::Speak | CallOut::Keys { wait: false, .. }) {
                        self.speaks[i] = self.next[i];
                    }
                    let (to, m) = match o {
                        CallOut::Send(to, m) => (to.map(|d| vec![d]), m),
                        CallOut::Share(to, m) => (Some(to), m),
                        // Here everyone is told of what changed the keys, as by someone who isn't sure of a link.
                        CallOut::Pass(m) => match &m {
                            CallMsg::Commit { count, .. } => (None, CallMsg::Has(m.name(), *count)),
                            CallMsg::Welcome { to, .. } => (Some(to.clone()), m),
                            CallMsg::Package(_) => continue,
                            _ => (None, m),
                        },
                        _ => continue,
                    };
                    let there = |j: usize| !self.cut.contains(&(i.min(j), i.max(j)));
                    let place = |d: &Hash| self.pcs.iter().position(|p| p.device == *d);
                    let to: Option<Vec<usize>> = to.map(|t| t.iter().filter_map(place).collect());
                    // For someone without a link, the others pass it on.
                    let all = to.as_ref().is_none_or(|t| t.iter().any(|k| !there(*k)));
                    for j in (0..self.pcs.len()).filter(|j| *j != i) {
                        if all || to.as_ref().is_some_and(|t| t.contains(&j)) {
                            self.put(i, j, c.id, &m);
                        }
                    }
                }
                self.calls[i] = Some(c);
            }
            self.check_who_hears();
        }
    }

    /// Nobody takes someone for having keys that they never had. They would hear nothing until they get others.
    fn check_who_hears(&self) {
        let calls = || self.calls.iter().enumerate().filter_map(|(i, c)| Some((i, c.as_ref()?)));
        for (i, c) in calls() {
            for (j, _) in calls().filter(|(j, x)| *j != i && x.id == c.id && c.hears(&self.pcs[*j].device)) {
                let has = self.speaks[i].is_some_and(|k| self.knows[j].contains(&k));
                assert!(has, "{i} speaks with keys that {j} never had, at {}", self.now);
            }
        }
    }

    /// What is wrong if not everyone has the same keys and sees the same people.
    fn apart(&self, who: &[usize]) -> Option<String> {
        let all: BTreeSet<Hash> = who.iter().map(|i| self.pcs[*i].device).collect();
        let key = |i: usize| self.calls[i].as_ref().unwrap().media().map(|m| m.1.key);
        who.iter().find_map(|&i| {
            let c = self.calls[i].as_ref().unwrap();
            if c.who().iter().copied().collect::<BTreeSet<_>>() != all {
                Some(format!("{i} sees someone else"))
            } else if key(i).is_none() || key(i) != key(who[0]) {
                Some(format!("{i} has another key"))
            } else {
                None
            }
        })
    }

    #[track_caller]
    fn agree(&self, who: &[usize]) {
        assert_eq!(self.apart(who), None);
    }

    /// How long it takes until they agree and nothing changes any more. A question that was asked twice changes the keys
    /// once more.
    #[track_caller]
    fn time_to_settle(&mut self, who: &[usize], about: &str) -> i64 {
        let (start, mut fine) = (self.now, 0);
        while fine < 100 {
            self.run(20);
            let apart = self.apart(who);
            fine = if apart.is_none() { fine + 1 } else { 0 };
            assert!(self.now - start < 20_000, "{apart:?} at {start} with {:?}: {about}", self.slow);
        }
        self.now - start - 2000
    }

    /// How long it takes until they agree, and stay that way.
    #[track_caller]
    fn time_to_agree(&mut self, who: &[usize]) -> i64 {
        let start = self.now;
        while let Some(e) = self.apart(who) {
            assert!(self.now - start < 20_000, "{e} after 20 seconds");
            self.run(20);
        }
        let took = self.now - start;
        for _ in 0..50 {
            self.run(200);
            self.agree(who);
        }
        took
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
    // They may open a call of their own under the same name, but nobody has its keys.
    let key = |i: usize| w.calls[i].as_ref().unwrap().media().map(|m| m.1.key);
    assert!(key(0).is_some() && key(0) != key(2));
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
    w.run(900);
    assert!(!w.calls[2].as_ref().unwrap().is_in(), "they may still answer");
    w.run(1600);
    w.agree(&[2, 3]);
    w.cut.clear();
    w.run(10_000);
    w.agree(&[0, 1, 2, 3]);
}

/// The line to whoever came first is so slow that the next one lets people in too, at the same moment.
#[test]
fn two_change_the_keys_at_once() {
    for (slow, apart) in [(1100, 0), (1100, 300), (1500, 0), (1500, 700), (2000, 300), (2600, 1300)] {
        let mut w = World::new(5);
        w.start(0);
        w.join(1, 0);
        w.join(2, 0);
        w.run(1000);
        w.agree(&[0, 1, 2]);
        w.slow[0] = slow;
        w.run(3000);
        w.join(3, 0);
        w.run(apart);
        w.join(4, 0);
        let took = w.time_to_agree(&[0, 1, 2, 3, 4]);
        println!("{slow} {apart}: {took}");
        // There and back once, and not much more.
        assert!(took <= 2 * slow + apart + 400, "with {slow} and {apart} it took {took}");
    }
}

/// The answer to a question comes when the next one has been asked already.
#[test]
fn a_late_welcome_counts() {
    for slow in [1800, 2900] {
        let mut w = World::new(2);
        w.slow[0] = slow;
        w.start(0);
        w.run(100);
        w.join(1, 0);
        let start = w.now;
        while w.apart(&[0, 1]).is_some() {
            w.run(20);
            assert!(w.now - start <= 2 * slow + 200, "with {slow} it took too long");
        }
        // It had asked more than once, so the keys change a few times more.
        w.run(4 * slow);
        for _ in 0..50 {
            w.run(200);
            w.agree(&[0, 1]);
        }
    }
}

/// Everyone comes at some moment, over lines of any speed, and they all end up in the same call.
#[test]
fn any_moment_and_any_line() {
    for _ in 0..std::env::var("WARBLE_RUNS").map_or(5, |n| n.parse().unwrap()) {
        let mut w = World::new(6);
        let any = |to: i64| i64::from(u32::from_be_bytes(random())) % to;
        w.slow = (0..6).map(|_| if any(3) == 0 { any(1500) } else { any(100) }).collect();
        w.start(0);
        let mut waits: Vec<i64> = (1..6).map(|_| any(4000)).collect();
        waits.sort_unstable();
        for (i, t) in waits.iter().enumerate() {
            w.run(t - i.checked_sub(1).map_or(0, |b| waits[b]));
            w.join(i + 1, 0);
        }
        let about = format!("{waits:?}");
        println!("took {} with {:?} and {about}", w.time_to_settle(&[0, 1, 2, 3, 4, 5], &about), w.slow);
    }
}

/// Someone's program was killed, and the others still take them for being in a call. Whoever asks to come into it finds
/// each other instead of waiting for an answer.
#[test]
fn a_call_that_nobody_is_in() {
    for n in 1..=6 {
        let mut w = World::new(7);
        w.start(6);
        for i in 0..n {
            w.join(i, 6);
        }
        w.calls[6] = None;
        let all: Vec<usize> = (0..n).collect();
        let took = w.time_to_agree(&all);
        assert!(took < 2500, "{n} of them took {took} ms");
    }
    // They needn't come at the same moment.
    let mut w = World::new(5);
    w.start(4);
    for i in 0..4 {
        w.join(i, 4);
        w.calls[4] = None;
        if i < 3 {
            w.run(700);
            w.calls[4] = Some(Call::start(w.cx(4)).unwrap());
            w.calls[4].as_mut().unwrap().id = w.calls[0].as_ref().unwrap().id;
        }
    }
    let took = w.time_to_agree(&[0, 1, 2, 3]);
    assert!(took < 2500, "it took {took} ms");
}

/// People come, go and come back at any moment, over lines of any speed.
#[test]
fn they_come_and_go_at_any_moment() {
    for _ in 0..std::env::var("WARBLE_RUNS").map_or(5, |n| n.parse().unwrap()) {
        let mut w = World::new(6);
        let any = |to: i64| i64::from(u32::from_be_bytes(random())) % to;
        w.slow = (0..6).map(|_| if any(3) == 0 { any(1500) } else { any(60) }).collect();
        w.start(0);
        w.run(100);
        let mut log = vec![];
        for _ in 0..14 {
            let i = 1 + any(5) as usize;
            match &w.calls[i] {
                None => {
                    log.push(format!("{i} comes at {}", w.now));
                    w.join(i, 0);
                }
                Some(_) if any(2) == 0 => {
                    log.push(format!("{i} goes at {}", w.now));
                    w.leave(i);
                }
                Some(_) => {}
            }
            w.run(any(1500));
        }
        let who: Vec<usize> = (0..6).filter(|i| w.calls[*i].is_some()).collect();
        let about = format!("{log:?}");
        println!("took {} with {:?}: {about}", w.time_to_settle(&who, &about), w.slow);
    }
}

/// Someone's second question is answered in the same change that takes others out.
#[test]
fn a_second_answer_while_others_leave() {
    for at in (3000..5000).step_by(300) {
        let mut w = World::new(5);
        w.start(0);
        (2..5).for_each(|i| w.join(i, 0));
        w.run(1000);
        w.agree(&[0, 2, 3, 4]);
        w.slow[1] = 1800;
        let id = w.calls[0].as_ref().unwrap().id;
        // How long the line is, it doesn't know.
        w.calls[1] = Some(Call::join(w.cx(1), id, 1000, None).unwrap());
        w.run(at);
        w.leave(3);
        w.leave(4);
        let took = w.time_to_settle(&[0, 1, 2], "");
        assert!(took < 8000, "it took {took} ms after {at}");
    }
}

/// Someone comes and goes again, and a newcomer hears of the second before the first, because the one who tells of the
/// first has a slow line.
#[test]
fn a_goodbye_overtakes_the_question() {
    let mut w = World::new(6);
    w.slow = vec![1156, 1327, 35, 55, 51, 37];
    w.start(0);
    let events = [
        (1100, 3, true),
        (1380, 2, true),
        (1580, 3, false),
        (2220, 5, true),
        (3720, 3, true),
        (3940, 1, true),
        (5120, 3, false),
        (6460, 5, false),
        (6620, 5, true),
        (7220, 5, false),
        (7420, 4, true),
    ];
    for (at, i, comes) in events {
        w.run(at - w.now);
        if comes { w.join(i, 0) } else { w.leave(i) }
    }
    let took = w.time_to_settle(&[0, 1, 2, 4], "");
    assert!(took < 6000, "it took {took} ms");
}

/// Something goes wrong only at these moments and with lines like these.
#[test]
fn slow_lines_and_many_changes() {
    let mut w = World::new(6);
    w.slow = vec![1291, 15, 48, 1419, 797, 426];
    w.start(0);
    let events = [
        (1100, 1, true),
        (1980, 5, true),
        (2480, 2, true),
        (2720, 4, true),
        (3080, 1, false),
        (3840, 3, true),
        (5100, 1, true),
        (5940, 5, false),
        (6940, 1, false),
        (7660, 4, false),
        (8480, 1, true),
        (10300, 5, true),
    ];
    for (at, i, comes) in events {
        w.run(at - w.now);
        if comes { w.join(i, 0) } else { w.leave(i) }
    }
    w.run(11600 - w.now);
    w.time_to_settle(&[0, 1, 2, 3, 5], "");
}

/// Everyone's line takes no more than a public relay lets through. A call has to come together there without filling the
/// lines for long, and then rest.
#[test]
fn a_slow_line_brings_everyone_together() {
    for (n, apart) in [(2, 0), (3, 0), (5, 0), (5, 100), (5, 700), (5, 3000), (8, 50), (8, 1000), (12, 30)] {
        let mut w = World::new(n);
        w.rate = Some(60);
        w.start(0);
        let start = w.now;
        for i in 1..n {
            w.join(i, 0);
            w.run(apart);
        }
        let came = w.now;
        let all: Vec<usize> = (0..n).collect();
        let took = w.time_to_agree(&all);
        let kb = w.bytes / 1000;
        println!("{n} of them, {apart} apart: {took} ms after {} and {kb} kB", came - start);
        assert!(took < 2000 + 1200 * n as i64, "{n} of them, {apart} apart: {took} ms");
        assert!(kb < 300 * n * n, "{n} of them, {apart} apart: {kb} kB");
    }
}

/// The clock of a PC is set back while it is in a call, as the network does it.
#[test]
fn a_clock_that_is_set_back_puts_nobody_out() {
    for step in [2000, 12_000, 28_000, 40_000, 7_200_000] {
        let mut w = World::new(3);
        w.start(0);
        w.run(100);
        w.join(1, 0);
        w.run(500);
        w.join(2, 0);
        w.run(20_000);
        w.agree(&[0, 1, 2]);
        w.off[2] -= step;
        let key = |w: &World| w.calls[0].as_ref().unwrap().media().unwrap().1.key;
        let before = key(&w);
        for _ in 0..600 {
            w.run(100);
            w.agree(&[0, 1, 2]);
        }
        assert_eq!(key(&w), before, "{step}");
    }
}

/// The clock of a PC was behind and is put right while it is in a call.
#[test]
fn a_clock_that_is_set_forward_puts_nobody_out() {
    for step in [2000, 8000, 20_000, 3_600_000, 86_400_000] {
        let mut w = World::new(3);
        w.start(0);
        w.join(1, 0);
        w.join(2, 0);
        w.run(20_000);
        w.agree(&[0, 1, 2]);
        let key = |w: &World| w.calls[0].as_ref().unwrap().media().unwrap().1.key;
        let before = key(&w);
        w.off[2] += step;
        for _ in 0..600 {
            w.run(100);
            w.agree(&[0, 1, 2]);
        }
        assert_eq!(key(&w), before, "{step}");
        w.leave(2);
        w.run(2000);
        w.join(2, 0);
        w.run(2500);
        w.agree(&[0, 1, 2]);
    }
}

/// The line of one of them is dead for some seconds. However long that takes, everyone hears everyone soon after, even if
/// the links don't come back at the same moment.
#[test]
fn a_line_that_was_dead_for_a_while() {
    let mut all = vec![];
    for long in (6000..17_000).step_by(500) {
        for who in [0, 2] {
            for later in [0, 400, 1000] {
                let mut w = World::new(3);
                w.start(0);
                w.join(1, 0);
                w.join(2, 0);
                w.run(20_000 + long % 1500);
                let others: Vec<usize> = (0..3).filter(|i| *i != who).collect();
                let cut = |i: usize| (who.min(i), who.max(i));
                w.cut = others.iter().map(|i| cut(*i)).collect();
                w.run(long);
                w.cut = [cut(others[0])].into();
                w.back();
                w.cut = [cut(others[1])].into();
                w.run(later);
                w.back();
                let took = w.time_to_settle(&[0, 1, 2], "after a dead line");
                all.push((took, long, who, later));
            }
        }
    }
    all.sort_unstable();
    all.reverse();
    println!("{:?}", &all[..40]);
    assert!(all[0].0 < 3000);
}

/// Someone is let in, but the answer goes over a link that is dead already. They get it as soon as there is a new one.
#[test]
fn an_answer_that_was_lost_comes_over_the_next_link() {
    for lost in [200, 1000, 2500, 5200, 5400, 5600] {
        let mut w = World::new(4);
        w.start(0);
        w.join(1, 0);
        w.join(2, 0);
        w.run(20_000);
        w.join(3, 0);
        let start = w.now;
        while w.now - start < lost {
            w.run(20);
            w.wire.retain(|(_, _, to, _, m)| *to != 3 || !matches!(m, CallMsg::Welcome { .. }));
        }
        for i in 0..3 {
            w.cut.insert((i, 3));
        }
        w.back();
        let took = w.time_to_agree(&[0, 1, 2, 3]);
        assert!(took < 600, "after {lost} ms: {took} ms");
    }
}

/// A link alone keeps nobody in who says nothing, however often it begins.
#[test]
fn a_link_is_no_sign_of_life() {
    let mut w = World::new(3);
    w.start(0);
    w.join(1, 0);
    w.join(2, 0);
    w.run(20_000);
    w.hung.insert(2);
    let device = w.pcs[2].device;
    for _ in 0..14 {
        for i in [0, 1] {
            w.calls[i].as_mut().unwrap().linked(&device);
        }
        w.run(1000);
    }
    w.agree(&[0, 1]);
}

/// Someone is removed from the room while their line is dead. They don't get back into the keys when it works again, whether
/// they know of it or not.
#[test]
fn nobody_who_was_removed_comes_back_with_their_line() {
    for knows in [false, true] {
        for long in (6000..16_000).step_by(1000) {
            let mut w = World::new(3);
            w.start(0);
            w.join(1, 0);
            w.join(2, 0);
            w.run(20_000);
            w.cut = [(0, 2), (1, 2)].into();
            w.run(long / 2);
            if !knows {
                w.behind.insert(2, w.list.clone());
            }
            let removed = w.pcs[2].id;
            w.list.members.remove(&removed);
            w.run(long / 2);
            w.back();
            w.run(1500);
            for _ in 0..100 {
                w.agree(&[0, 1]);
                let key = *w.calls[0].as_ref().unwrap().media().unwrap().1.key;
                assert!(!w.knows[2].contains(&key), "back after {long} ms");
                w.run(200);
            }
        }
    }
}

/// A PC sleeps for a while in a call. The others go on without it, and it comes back in by itself.
#[test]
fn someone_who_slept_comes_back() {
    for long in [4000, 15_000, 600_000] {
        for who in [0, 2] {
            let mut w = World::new(3);
            w.start(0);
            w.join(1, 0);
            w.join(2, 0);
            w.run(20_000);
            let call = w.calls[who].take();
            w.run(long);
            w.calls[who] = call;
            let took = w.time_to_agree(&[0, 1, 2]);
            assert!(took < 6000, "{who} after {long} ms: {took} ms");
        }
    }
}

/// Those who went on hear each other all the while. They don't leave their keys for those of whoever slept, who still thinks
/// that everyone is in there.
#[test]
fn nobody_else_notices_when_someone_wakes() {
    for long in [12_000, 25_000, 600_000] {
        for who in [0, 2, 4] {
            let mut w = World::new(5);
            w.start(0);
            for i in 1..5 {
                w.join(i, 0);
                w.run(500);
            }
            w.run(20_000);
            let others: Vec<usize> = (0..5).filter(|i| *i != who).collect();
            let call = w.calls[who].take();
            w.run(long);
            w.calls[who] = call;
            let start = w.now;
            while w.now - start < 20_000 {
                w.run(100);
                if w.now - start >= 3000 {
                    w.agree(&[0, 1, 2, 3, 4]);
                }
                for i in &others {
                    assert!(w.calls[*i].as_ref().unwrap().is_in(), "{who} after {long} ms puts {i} out");
                }
            }
        }
    }
}

/// The same, but then they leave and come back. The others must not take that for a question from before.
#[test]
fn back_in_after_the_clock_was_set_back() {
    for step in [0, 10_000, 28_000, 7_200_000] {
        for stay in [1000, 20_000] {
            let mut w = World::new(3);
            w.start(0);
            w.run(100);
            w.join(1, 0);
            w.run(500);
            w.join(2, 0);
            w.run(20_000);
            w.off[2] -= step;
            w.run(stay);
            w.leave(2);
            w.run(2000);
            w.join(2, 0);
            w.run(2500);
            w.agree(&[0, 1, 2]);
            for _ in 0..600 {
                w.run(100);
                w.agree(&[0, 1, 2]);
            }
        }
    }
}

/// Mallory is in the room but not in the call, and says all the time that someone is about to change the keys.
fn with_mallory(goes: impl Fn(&mut World)) {
    let mut w = World::new(5);
    w.start(0);
    w.run(100);
    for i in 1..4 {
        w.join(i, 0);
        w.run(500);
    }
    w.run(10_000);
    w.agree(&[0, 1, 2, 3]);
    let mallory = w.pcs[4].device;
    for n in 0..11u64 {
        for i in 0..3 {
            let mut c = w.calls[i].take().unwrap();
            for count in 0..12 {
                let new = Hash::of("new", &[&n.to_be_bytes()]);
                let m = CallMsg::Soon { by: w.pcs[1].device, count, adds: vec![new], takes: u32::MAX };
                c.receive(w.cx(i), &mallory, m).unwrap();
            }
            w.calls[i] = Some(c);
        }
        if n == 0 {
            goes(&mut w);
        }
        w.run(200);
    }
    w.agree(&[0, 1, 2]);
}

#[test]
fn nobody_keeps_someone_in_who_was_removed() {
    with_mallory(|w| {
        let id = w.pcs[3].id;
        w.list.members.remove(&id);
    });
}

#[test]
fn nobody_keeps_someone_in_who_said_goodbye() {
    with_mallory(|w| w.leave(3));
}

/// Someone is removed from the room while they come into the call. Those who hear of that first still take the change that
/// lets them in, as the next one builds on it, and whoever comes in at the same moment gets in as well.
#[test]
fn someone_is_removed_while_they_come_in() {
    for after in (0..4000).step_by(200) {
        for two in [false, true] {
            let mut w = World::new(5);
            w.rate = Some(60);
            w.start(0);
            w.join(1, 0);
            w.join(2, 0);
            w.time_to_agree(&[0, 1, 2]);
            w.join(3, 0);
            if two {
                w.join(4, 0);
            }
            w.run(after);
            let id = w.pcs[3].id;
            w.list.members.remove(&id);
            w.calls[3] = None;
            let took = w.time_to_agree(if two { &[0, 1, 2, 4] } else { &[0, 1, 2] });
            assert!(took < 7000, "{took} ms when it was {after} ms after they asked, two: {two}");
        }
    }
}

/// Whoever lets others into the call is removed from the room at that moment. Some have the answer already, and to others it
/// never comes. They don't wait for it, but ask the others.
#[test]
fn whoever_lets_them_in_is_removed() {
    let mut worst = 0;
    for after in (0..400).step_by(20) {
        let mut w = World::new(5);
        w.slow[4] = 100;
        w.start(0);
        (1..5).for_each(|i| w.join(i, 0));
        w.run(after);
        let id = w.pcs[0].id;
        w.list.members.remove(&id);
        w.calls[0] = None;
        w.cut.extend((1..5).map(|i| (0, i)));
        let took = w.time_to_agree(&[1, 2, 3, 4]);
        println!("{took} ms when it was {after} ms after they asked");
        worst = worst.max(took);
    }
    assert!(worst < 3500, "{worst} ms");
}

/// Someone is removed from the room while they are in the call, and the keys change before the others hear of the removal.
/// Whoever is taken out asks to come in again at once, and someone who doesn't know better may let them in.
#[test]
fn someone_is_removed_before_the_others_hear_of_it() {
    // The one who has let in everyone so far does it, or someone else.
    for (by, later) in [0, 2].into_iter().flat_map(|by| [0, 200, 600, 1000, 2000, 3000].map(|l| (by, l))) {
        let about = format!("{by} removes them, and the others hear of it after {later} ms");
        let mut w = World::new(4);
        w.rate = Some(60);
        w.start(0);
        for i in 1..4 {
            w.join(i, 0);
            w.run(700);
        }
        w.time_to_agree(&[0, 1, 2, 3]);
        let had = w.knows[0].len();
        w.behind = (0..4).filter(|i| *i != by).map(|i| (i, w.list.clone())).collect();
        let id = w.pcs[3].id;
        w.list.members.remove(&id);
        w.cut.insert((by, 3));
        w.run(later);
        // Now they know as well, and nobody has a link to the one who was removed any more.
        (0..3).for_each(|i| _ = w.behind.remove(&i));
        w.cut.extend([(0, 3), (1, 3), (2, 3)]);
        let took = w.time_to_agree(&[0, 1, 2]);
        let changes = w.knows[0].len() - had;
        println!("{about}: {took} ms, {changes} changes");
        assert!(took < 5000, "{took} ms: {about}");
        assert!(changes < 4, "{changes} changes: {about}");
        assert!(!w.knows[3].contains(&w.speaks[0].unwrap()), "they have the last key: {about}");
        assert!((1..3).all(|i| w.speaks[i] == w.speaks[0]));
    }
}

/// The new keys get stuck for longer than anyone waits for them, so everyone makes their own, and some give theirs up again.
/// Whoever was outside meanwhile didn't note who was still there, and must not take that for silence.
#[test]
fn nobody_is_put_out_after_a_long_wait_for_the_keys() {
    for held in (4000..24_000).step_by(500) {
        let mut w = World::new(4);
        w.start(0);
        for i in 1..4 {
            w.join(i, 0);
            w.run(700);
        }
        w.time_to_agree(&[0, 1, 2, 3]);
        let id = w.pcs[3].id;
        w.list.members.remove(&id);
        w.cut.extend([(0, 3), (1, 3), (2, 3)]);
        w.held = w.now + held;
        w.run(held);
        let took = w.time_to_agree(&[0, 1, 2]);
        println!("held {held}: {took} ms");
        assert!(took < 2500, "{took} ms after {held}");
    }
}

/// To someone who has no keys yet, a voice is only noise that keeps the keys from getting there.
#[test]
fn everyone_knows_who_waits_for_the_keys() {
    let mut w = World::new(5);
    w.rate = Some(60);
    w.start(0);
    w.join(1, 0);
    w.join(2, 0);
    w.time_to_agree(&[0, 1, 2]);
    w.join(3, 0);
    w.join(4, 1);
    let mut waited = 0;
    for _ in 0..500 {
        w.run(20);
        for new in [3, 4] {
            let (d, has) = (w.pcs[new].device, w.calls[new].as_ref().unwrap().is_in());
            for c in w.calls[..3].iter().flatten().filter(|c| c.who().contains(&d)) {
                assert!(has || c.is_coming(&d), "a voice goes to someone without keys at {}", w.now);
                waited += i32::from(!has);
            }
        }
    }
    assert!(waited > 0);
    w.agree(&[0, 1, 2, 3, 4]);
    for c in w.calls.iter().flatten() {
        assert!(w.pcs.iter().all(|p| !c.is_coming(&p.device)));
    }
}

/// Someone comes back over a line that is nearly full of voices, or two do, one soon after the other. The keys get around
/// slowly then, and until everyone has them, the others go on hearing each other with those from before.
#[test]
fn nobody_is_lost_while_someone_comes_in() {
    // Warble gives the keys 30 bytes a millisecond over such a line.
    for (rate, ways) in [(30, 4), (22, 2), (15, 1)] {
        for two in [None, Some(3000), Some(500), Some(6000)].into_iter().take(ways) {
            let n = 6;
            let mut w = World::new(n);
            w.rate = Some(rate);
            w.slow = vec![150; n];
            w.start(0);
            for i in 1..n {
                w.join(i, 0);
                w.run(700);
            }
            w.run(50_000);
            w.agree(&[0, 1, 2, 3, 4, 5]);
            w.leave(5);
            w.leave(4);
            w.run(30_000);
            w.agree(&[0, 1, 2, 3]);
            let start = w.now;
            w.join(4, 0);
            let (mut all, old) = (None, w.speaks[0]);
            while w.now - start < 40_000 {
                if two.is_some_and(|t| w.now - start == t) {
                    w.join(5, 0);
                }
                w.run(20);
                for i in 0..4 {
                    for j in (0..4).filter(|j| *j != i) {
                        let k = w.speaks[j].unwrap();
                        assert!(w.knows[i].contains(&k), "{i} lost {j} after {} ms, {rate}, {two:?}", w.now - start);
                    }
                }
                if all.is_none() && w.speaks[..4].iter().all(|k| *k != old) {
                    all = Some(w.now - start);
                }
            }
            println!("at {rate} bytes a millisecond and {two:?}: the new keys count after {all:?} ms");
            assert!(all.is_some_and(|t| t < 25_000));
            w.agree(if two.is_some() { &[0, 1, 2, 3, 4, 5] } else { &[0, 1, 2, 3, 4] });
        }
    }
}

/// One of them hangs, someone else is removed from the room, and not everyone knows that at once. All of it goes over a
/// line that is nearly full of voices. The others mustn't lose each other for long.
#[test]
fn two_drop_out_over_a_full_line() {
    let n = 5;
    for after in [0, 2000, 10_000, 11_500] {
        let mut w = World::new(n);
        w.rate = Some(15);
        w.slow = vec![300; n];
        w.start(0);
        for i in 1..n {
            w.join(i, 0);
            w.run(700);
        }
        w.run(40_000);
        w.agree(&[0, 1, 2, 3, 4]);
        w.hung.insert(0);
        w.run(after);
        w.behind = (0..n).map(|i| (i, w.list.clone())).collect();
        let removed = w.pcs[4].id;
        w.list.members.remove(&removed);
        let rest = [1, 2, 3];
        let (start, mut lost, mut last) = (w.now, 0, 0);
        while w.now - start < 30_000 {
            for (k, i) in rest.iter().enumerate() {
                if w.now - start >= 1500 * k as i64 {
                    w.behind.remove(i);
                }
            }
            w.run(20);
            let hears = |i: usize, j: usize| w.speaks[j].is_some_and(|k| w.knows[i].contains(&k));
            if rest.iter().any(|i| rest.iter().any(|j| i != j && !hears(*i, *j))) {
                lost += 20;
            }
            if w.apart(&rest).is_some() {
                last = w.now - start;
            }
        }
        println!("removed {after} ms after the other hung: {lost} ms without someone, at rest after {last} ms");
        assert!(lost < 8000 && last < 20_000, "removed after {after} ms: {lost} ms lost, at rest after {last} ms");
    }
}

/// The last one in the chain gets every change late. That is no reason to ask the others to be let in again, which would
/// change the keys once more, and so on without an end.
#[test]
fn many_on_a_full_line_come_to_rest() {
    let mut w = World::new(7);
    w.rate = Some(30);
    w.slow = vec![150; 7];
    w.start(0);
    for i in 1..7 {
        w.join(i, 0);
        w.run(700);
    }
    while w.apart(&[0, 1, 2, 3, 4, 5, 6]).is_some() && w.now < 60_000 {
        w.run(20);
    }
    println!("seven are together after {} ms", w.now);
    // Someone who asked twice may come in anew once more.
    w.run(20_000);
    let keys = w.speaks.clone();
    w.run(30_000);
    w.agree(&[0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(w.speaks, keys, "the keys changed for no reason");
}

/// Someone's goodbye comes back to them after they have come in again, and must not go on to a newcomer who doesn't know
/// when that was.
#[test]
fn a_goodbye_comes_back() {
    let mut w = World::new(6);
    w.slow = vec![31, 269, 482, 430, 44, 1354];
    w.start(0);
    let events = [
        (1100, 2, true),
        (1360, 5, true),
        (1560, 4, true),
        (1840, 3, true),
        (2480, 5, false),
        (3100, 5, true),
        (3220, 5, false),
        (3500, 5, true),
        (4680, 4, false),
        (6200, 1, true),
        (8300, 4, true),
    ];
    for (at, i, comes) in events {
        w.run(at - w.now);
        if comes { w.join(i, 0) } else { w.leave(i) }
    }
    w.run(200);
    let took = w.time_to_settle(&[0, 1, 2, 3, 4, 5], "");
    assert!(took < 3000, "it took {took} ms");
}

/// The goodbye from the time before gets to a newcomer, who has only seen them since they are back.
#[test]
fn a_goodbye_comes_too_late() {
    let mut w = World::new(3);
    w.start(0);
    w.join(1, 0);
    w.run(5000);
    let time = w.now;
    w.leave(1);
    w.run(100);
    w.join(1, 0);
    w.run(5000);
    w.join(2, 0);
    w.run(5000);
    w.leave(0);
    w.run(5000);
    w.agree(&[1, 2]);
    let c = w.calls[2].as_ref().unwrap();
    let (id, before) = (c.id, c.media().map(|m| *m.1.key));
    for n in 1..10 {
        w.put(1, 2, id, &CallMsg::Bye { by: w.pcs[1].device, time: time - n });
        w.run(1700);
        w.agree(&[1, 2]);
        let now = w.calls[2].as_ref().unwrap().media().map(|m| *m.1.key);
        assert!(now == before, "nobody was taken out, so the keys are the same");
    }
}

/// Someone who stood still for a while, and is far away, still sees the larger call when they are back. The others don't
/// follow them there.
#[test]
fn nobody_goes_back_to_the_one_who_stood_still() {
    for slow in [0, 300, 700, 1400] {
        let mut w = World::new(5);
        w.slow[4] = slow;
        w.start(0);
        (1..5).for_each(|i| w.join(i, 0));
        w.run(9000);
        w.agree(&[0, 1, 2, 3, 4]);
        w.hung.insert(4);
        w.run(12_000 + 2 * slow);
        w.agree(&[0, 1, 2, 3]);
        w.hung.remove(&4);
        let start = w.now;
        let mut back = None;
        while w.now - start < 20_000 {
            w.run(20);
            let inside = |c: &Option<Call>| c.as_ref().is_some_and(Call::is_in);
            assert!(w.calls[..4].iter().all(inside), "someone is out of it, with {slow}");
            let fine = w.apart(&[0, 1, 2, 3, 4]).is_none();
            back = if fine { back.or(Some(w.now - start)) } else { None };
        }
        println!("back after {back:?} with {slow}");
        assert!(back.is_some_and(|t| t < 6000 + 6 * slow), "back after {back:?} with {slow}");
    }
}

/// Someone comes and goes again within a second, over a line that takes longer than that, while others change the keys.
#[test]
fn back_before_the_goodbye_is_through() {
    let mut w = World::new(6);
    w.slow = vec![4, 50, 802, 232, 1335, 1209];
    w.start(0);
    let events = [
        (1100, 5, true),
        (1120, 2, true),
        (1480, 4, true),
        (1580, 5, false),
        (1840, 2, false),
        (1920, 5, true),
        (2760, 1, true),
        (3680, 1, false),
        (4180, 4, false),
        (5600, 1, true),
        (5940, 4, true),
        (6660, 2, true),
        (7160, 4, false),
    ];
    for (at, i, comes) in events {
        w.run(at - w.now);
        if comes { w.join(i, 0) } else { w.leave(i) }
    }
    w.run(8660 - w.now);
    let took = w.time_to_settle(&[0, 1, 2, 5], "");
    assert!(took < 8000, "it took {took} ms");
}

/// Two calls in which someone hears a goodbye from before they came themselves, of someone who is back by now.
#[test]
fn a_goodbye_from_before_takes_nobody_out() {
    type Case<'a> = (Vec<i64>, &'a [(i64, usize, bool)], i64, &'a [usize]);
    let cases: [Case; 2] = [
        (
            vec![20, 41, 46, 418, 938, 229],
            &[
                (1100, 4, true),
                (3140, 2, true),
                (4700, 3, true),
                (5520, 5, true),
                (7140, 3, false),
                (8300, 2, false),
                (9060, 4, false),
                (10_020, 4, true),
                (11_700, 1, true),
                (12_020, 3, true),
            ],
            12_980,
            &[0, 1, 3, 4, 5],
        ),
        (
            vec![36, 974, 16, 30, 915, 48],
            &[
                (1100, 4, true),
                (1880, 5, true),
                (2060, 3, true),
                (2920, 2, true),
                (2940, 2, false),
                (5100, 4, false),
                (6340, 4, true),
                (7700, 2, true),
                (8500, 1, true),
                (9620, 5, false),
            ],
            12_380,
            &[0, 1, 2, 3, 4],
        ),
    ];
    for (slow, events, end, all) in cases {
        let mut w = World::new(6);
        w.slow = slow;
        w.start(0);
        for &(at, i, comes) in events {
            w.run(at - w.now);
            if comes { w.join(i, 0) } else { w.leave(i) }
        }
        w.run(end - w.now);
        let took = w.time_to_settle(all, "");
        println!("took {took} ms");
        assert!(took < 4000, "it took {took} ms");
    }
}

/// Someone in the room makes up people who are about to let others in. Whoever waits doesn't ask anew for each of them.
#[test]
fn false_promises_keep_nobody_out() {
    let mut w = World::new(4);
    w.start(0);
    (1..3).for_each(|i| w.join(i, 0));
    w.run(8000);
    w.slow[3] = 150;
    w.join(3, 0);
    let (to, from) = (w.pcs[3].device, w.pcs[1].device);
    for n in 0..100u32 {
        let mut c = w.calls[3].take().unwrap();
        let by = Hash::of("nobody", &[&n.to_le_bytes()]);
        c.receive(w.cx(3), &from, CallMsg::Soon { by, count: 5, adds: vec![to], takes: 0 }).unwrap();
        w.calls[3] = Some(c);
        w.run(20);
    }
    w.agree(&[0, 1, 2, 3]);
}

/// Whoever let everyone in is removed, and two of the others open the call anew at the same moment. Everyone goes to the
/// same one of the two.
#[test]
fn two_that_open_it_anew_become_one() {
    for _ in 0..5 {
        // The one with the slow line is the first to open it, and the next one doesn't hear of that in time.
        let mut w = loop {
            let w = World::new(5);
            let mut order: Vec<usize> = (1..5).collect();
            order.sort_by_key(|i| w.pcs[*i].device);
            if order[..2] == [4, 2] {
                break w;
            }
        };
        w.slow[4] = 100;
        w.start(0);
        (1..5).for_each(|i| w.join(i, 0));
        let id = w.pcs[0].id;
        w.list.members.remove(&id);
        w.calls[0] = None;
        w.cut.extend((1..5).map(|i| (0, i)));
        let took = w.time_to_agree(&[1, 2, 3, 4]);
        println!("took {took}");
        assert!(took < 4000, "{took} ms");
    }
}
