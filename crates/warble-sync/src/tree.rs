// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The public keys of a big group, for someone who is let in.
//!
//! They are nearly all of a welcome, about 14 kB for each device, and they are the same for everyone in the group. So the
//! welcome comes without them. It names each of them by its hash, and the newcomer asks those who are in the group for
//! them, each for other ones. Whoever was in the group before has most of them already. What is wrong is noticed at once,
//! and the welcome itself vouches for all of them together.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use warble_crypto::Hash;

/// One place in the tree. Empty if nobody is there.
pub type Node = Arc<[u8]>;

/// How much one request asks for, about, and how many of them can be on their way to one device.
const REQUEST: usize = 24_000;
const AHEAD: usize = 2;
/// At least so many are on their way in all, however few there are to ask.
const IN_ALL: usize = 12;
/// It is worth it if someone can ask so many.
pub const ENOUGH: usize = 3;
/// About how large a device's place is, and one that only stands for those below it.
const LEAF: usize = 13_600;
const INNER: usize = 2000;
/// So many are asked at the same time.
const ASKED: usize = 12;
/// How long someone has for the next part, beyond what the line takes.
const PATIENCE: i64 = 4000;
/// Once all is asked for, the last of it is asked of others as well if it takes longer than this.
const HURRY: i64 = 2500;
/// How long it may take in all, and how long without anything new.
const LASTS: i64 = 3 * 60_000;
const STANDS: i64 = 20_000;
/// For how long someone waits for one that gets on before they ask to be let in again.
const WAITS: i64 = 45_000;
/// The most places that are asked for and given at once, and how large one can be.
const AT_ONCE: usize = 64;
const LARGEST: usize = 64 << 10;
/// A tree can have so many places, also in a smaller room.
pub const PLACES: usize = 1 << 12;
/// So many welcomes are loaded at the same time.
const MOST: usize = 8;
/// So many times the whole tree is given to the same device in the time that it is kept.
const TIMES: usize = 2;
const SMALL: usize = 1 << 20;
/// For how long it is kept for newcomers.
const KEPT: i64 = 2 * 60_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Tree {
    /// This device can do this.
    Can,
    /// A welcome without the tree, and the hash of each place in it, zero where it is empty. With it come those that are
    /// new with this change of the keys, because hardly anyone else has them yet.
    Welcome {
        line: Vec<(Hash, Vec<Hash>)>,
        bytes: Vec<u8>,
        names: Vec<Hash>,
        new: Vec<Vec<u8>>,
    },
    Ask {
        number: u32,
        names: Vec<Hash>,
    },
    /// Those of them that are here, for the request with this number.
    Nodes {
        number: u32,
        nodes: Vec<Vec<u8>>,
    },
}

pub fn name(node: &[u8]) -> Hash {
    if node.is_empty() { Hash::ZERO } else { Hash::of("warble tree node", &[node]) }
}

/// What others may ask for: the trees of the last while, by the hash of each place.
#[derive(Default)]
pub struct Pool {
    nodes: HashMap<Hash, (Node, i64)>,
    /// How large the last tree is.
    size: usize,
    /// Who got how much since when.
    given: HashMap<Hash, (i64, usize)>,
    /// The one whose tree came last.
    pub epoch: Hash,
}

impl Pool {
    /// Takes in a tree, and gives the names of its places and what wasn't here before.
    pub fn keep(&mut self, epoch: Hash, tree: Vec<Vec<u8>>, now: i64) -> (Vec<Hash>, Vec<Vec<u8>>) {
        self.epoch = epoch;
        self.size = tree.iter().map(Vec::len).sum();
        let (mut names, mut new) = (vec![], vec![]);
        for n in tree {
            let h = name(&n);
            names.push(h);
            if h == Hash::ZERO {
                continue;
            }
            if let Some((_, at)) = self.nodes.get_mut(&h) {
                *at = now;
            } else {
                self.nodes.insert(h, (n.as_slice().into(), now));
                new.push(n);
            }
        }
        (names, new)
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn tidy(&mut self, now: i64) {
        self.nodes.retain(|_, (_, at)| now - *at < KEPT);
        self.given.retain(|_, (since, _)| now - *since < KEPT);
        if self.nodes.is_empty() {
            self.epoch = Hash::ZERO;
        }
    }

    /// What is here of what a device asks for. Nobody needs the whole of it many times over, so then they get nothing.
    pub fn give(&mut self, to: Hash, names: &[Hash], now: i64) -> Vec<Vec<u8>> {
        let (_, size) = self.given.entry(to).or_insert((now, 0));
        let mut out = vec![];
        for (n, _) in names.iter().take(AT_ONCE).filter_map(|h| self.nodes.get(h)) {
            if *size + n.len() > TIMES * self.size.max(SMALL) {
                break;
            }
            *size += n.len();
            out.push(n.to_vec());
        }
        out
    }
}

/// Part of a tree that someone was asked for.
struct Part {
    number: u32,
    /// Who sent the welcome that it is for.
    of: Hash,
    names: Vec<Hash>,
}

/// Someone who was asked.
struct Giver {
    /// The earliest first.
    asked: Vec<Part>,
    /// When the next answer could be on its way at the earliest.
    since: i64,
    lacks: HashSet<Hash>,
}

/// A welcome whose tree isn't complete yet.
struct Loading {
    /// Who sent the welcome.
    from: Hash,
    line: Line,
    bytes: Vec<u8>,
    names: Vec<Hash>,
    /// What is still missing, and whether it is for a device.
    lacks: Vec<(Hash, bool)>,
    /// They had nothing of what they were asked for.
    vain: HashSet<Hash>,
    /// When something last came, or everyone was asked anew.
    moved: i64,
    /// When something last came that was missing.
    came: i64,
    began: i64,
    /// When the first welcome came from the same device.
    since: i64,
}

impl Loading {
    /// Whether it isn't worth waiting for any longer. Whoever sent the welcome may have named what nobody has.
    fn is_over(&self, now: i64) -> bool {
        now - self.began > LASTS || now - self.came > STANDS
    }

    /// Whether nothing has come for so long that whoever sent the welcome has to help.
    fn is_slow(&self, now: i64) -> bool {
        now - self.came > STANDS / 3
    }
}

pub type Line = Vec<(Hash, Vec<Hash>)>;

/// The welcomes whose trees are on their way, one from each device. Any of them may be wrong, and that is only known once
/// all of it is here. So none keeps another from getting on.
#[derive(Default)]
pub struct Loads {
    all: Vec<Loading>,
    /// What has come for any of them.
    nodes: HashMap<Hash, Node>,
    givers: HashMap<Hash, Giver>,
    /// Who didn't answer.
    silent: HashSet<Hash>,
    /// Whose welcome led to nothing. What they send next comes after all others.
    failed: HashSet<Hash>,
    number: u32,
}

impl Loads {
    /// Starts with what is here already. `most` is how many places the tree can have.
    pub fn add(
        &mut self,
        from: Hash,
        (line, bytes, names): (Line, Vec<u8>, Vec<Hash>),
        here: impl Iterator<Item = Vec<u8>>,
        most: usize,
        now: i64,
    ) {
        if names.len() > most || line.is_empty() {
            return;
        }
        let old = self.all.iter().position(|l| l.from == from).map(|i| self.all.remove(i));
        if self.all.len() == MOST {
            let Some(i) = self.all.iter().position(|l| self.failed.contains(&l.from)) else { return };
            self.all.remove(i);
        }
        self.all.push(Loading {
            from,
            line,
            bytes,
            names,
            lacks: vec![],
            vain: HashSet::new(),
            moved: now,
            came: old.as_ref().map_or(now, |o| o.came),
            began: now,
            since: old.as_ref().map_or(now, |o| o.since),
        });
        self.nodes.extend(here.map(|n| (name(&n), n.into())));
        self.nodes.insert(Hash::ZERO, [].into());
        self.tidy();
        if let Some(l) = self.all.last_mut() {
            let missing = l.names.iter().enumerate().filter(|(_, h)| !self.nodes.contains_key(h));
            let mut seen = HashSet::new();
            l.lacks = missing.filter(|(_, h)| seen.insert(**h)).map(|(i, h)| (*h, i % 2 == 0)).collect();
        }
    }

    /// Forgets what none of them needs.
    fn tidy(&mut self) {
        let wanted: HashSet<&Hash> = self.all.iter().flat_map(|l| &l.names).collect();
        self.nodes.retain(|h, _| wanted.contains(h));
        if self.all.is_empty() {
            self.givers.clear();
            self.silent.clear();
        }
    }

    /// This device is in the group now, so only some welcomes can still be of use.
    pub fn keep(&mut self, of_use: impl Fn(&Line) -> bool) {
        self.all.retain(|l| of_use(&l.line));
        self.failed.clear();
        self.tidy();
    }

    /// Whether one is getting on well enough that there is no need to ask for another.
    pub fn is_near(&self, now: i64) -> bool {
        self.all.iter().any(|l| !self.failed.contains(&l.from) && now - l.since < WAITS)
    }

    /// The welcome of this device led to nothing.
    pub fn fail(&mut self, from: Hash) {
        self.failed.insert(from);
    }

    /// Takes out one that is complete.
    pub fn whole(&mut self) -> Option<(Hash, Line, Vec<u8>, Vec<Node>)> {
        let i = self.all.iter().position(|l| l.lacks.is_empty())?;
        let l = self.all.remove(i);
        let tree = l.names.iter().map(|h| self.nodes.get(h).cloned()).collect::<Option<_>>();
        self.tidy();
        Some((l.from, l.line, l.bytes, tree?))
    }

    pub fn take(&mut self, from: Hash, number: u32, nodes: Vec<Vec<u8>>, now: i64) {
        let Some(g) = self.givers.get_mut(&from) else { return };
        let Some(i) = g.asked.iter().position(|p| p.number == number) else { return };
        let part = g.asked.remove(i);
        g.since = now;
        let mut came = HashSet::new();
        for n in nodes.into_iter().filter(|n| n.len() <= LARGEST) {
            let h = name(&n);
            if part.names.contains(&h) {
                came.insert(h);
                self.nodes.insert(h, n.into());
            }
        }
        g.lacks.extend(part.names.iter().filter(|h| !came.contains(h)));
        for l in &mut self.all {
            let before = l.lacks.len();
            l.lacks.retain(|(h, _)| !came.contains(h));
            if l.lacks.len() < before {
                (l.moved, l.came) = (now, now);
            }
            if came.is_empty() && l.from == part.of {
                l.vain.insert(from);
            }
        }
    }

    pub fn gone(&mut self, device: &Hash) {
        self.givers.remove(device);
        self.silent.remove(device);
        for l in &mut self.all {
            l.vain.remove(device);
        }
    }

    /// Whom to ask for what now. `can` are those who may have it, the nearest first, each with how long the line to them
    /// takes.
    pub fn ask(&mut self, can: &[(Hash, i64)], now: i64) -> Vec<(Hash, u32, Vec<Hash>)> {
        let over: Vec<Hash> = self.all.iter().filter(|l| l.is_over(now)).map(|l| l.from).collect();
        if !over.is_empty() {
            self.all.retain(|l| !over.contains(&l.from));
            self.failed.extend(over);
            self.tidy();
        }
        for (d, lag) in can {
            if self.givers.get(d).is_some_and(|g| !g.asked.is_empty() && now - g.since > PATIENCE + 3 * lag) {
                self.givers.remove(d);
                self.silent.insert(*d);
            }
        }
        let on_its_way = |g: &HashMap<Hash, Giver>, late: bool| -> HashSet<Hash> {
            let g = g.values().filter(|g| !late || now - g.since > HURRY);
            g.flat_map(|g| g.asked.iter().flat_map(|p| &p.names)).copied().collect()
        };
        let (mut asked, late) = (on_its_way(&self.givers, false), on_its_way(&self.givers, true));
        for l in &mut self.all {
            if now - l.moved >= PATIENCE && !l.lacks.iter().any(|(h, _)| asked.contains(h)) {
                // Nobody is left who could have the rest, so they all get another chance.
                l.moved = now;
                l.vain.clear();
                self.silent.clear();
                for g in self.givers.values_mut() {
                    g.lacks.retain(|h| !l.lacks.iter().any(|(x, _)| x == h));
                }
            }
        }
        // The good ones take turns.
        let (mut order, last): (Vec<usize>, Vec<usize>) =
            (0..self.all.len()).partition(|i| !self.failed.contains(&self.all[*i].from));
        let (mut out, mut twice) = (vec![], HashSet::new());
        let ahead = AHEAD.max(IN_ALL / can.len().max(1));
        for _ in 0..ahead {
            for (d, _) in can.iter().filter(|(d, _)| !self.silent.contains(d)).take(ASKED) {
                let new = || Giver { asked: vec![], since: now, lacks: HashSet::new() };
                let g = self.givers.entry(*d).or_insert_with(new);
                if g.asked.len() >= ahead {
                    continue;
                }
                for i in order.iter().chain(&last).copied() {
                    let l = &self.all[i];
                    // Whoever made the change is busy sending it to the others.
                    if l.vain.contains(d) || *d == l.from && can.len() > 2 && !l.is_slow(now) {
                        continue;
                    }
                    let (mut names, mut size) = (vec![], 0);
                    let mut pick = |from: &dyn Fn(&Hash) -> bool| {
                        for (h, leaf) in &l.lacks {
                            if size >= REQUEST || names.len() >= AT_ONCE {
                                break;
                            }
                            if from(h) && !g.lacks.contains(h) {
                                size += if *leaf { LEAF } else { INNER };
                                names.push(*h);
                            }
                        }
                    };
                    pick(&|h| !asked.contains(h));
                    if g.asked.is_empty() && l.lacks.iter().all(|(h, _)| asked.contains(h)) {
                        pick(&|h| late.contains(h) && !twice.contains(h));
                        twice.extend(names.iter().copied());
                    }
                    if names.is_empty() {
                        continue;
                    }
                    if g.asked.is_empty() {
                        g.since = now;
                    }
                    self.number = self.number.wrapping_add(1);
                    asked.extend(names.iter().copied());
                    g.asked.push(Part { number: self.number, of: l.from, names: names.clone() });
                    out.push((*d, self.number, names));
                    if let Some(at) = order.iter().position(|o| *o == i) {
                        order.remove(at);
                        order.push(i);
                    }
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Someone asked twice, and two changes let them in, one after the other. The first welcome is complete, and they wait
    /// for the second.
    #[test]
    fn a_later_welcome_stays() {
        let (a, b, c) = (Hash([1; 48]), Hash([2; 48]), Hash([3; 48]));
        let mut l = Loads::default();
        let node = || vec![7; 100];
        l.add(a, (vec![(c, vec![]), (b, vec![])], vec![2], vec![name(&[8])]), [].into_iter(), PLACES, 0);
        l.add(c, (vec![(b, vec![])], vec![1], vec![name(&node())]), [node()].into_iter(), PLACES, 0);
        assert_eq!(l.whole().unwrap().2, [1]);
        l.keep(|line| line.iter().skip(1).any(|(e, _)| *e == b));
        assert!(l.whole().is_none());
        let ask = l.ask(&[(a, 0)], 0);
        l.take(a, ask[0].1, vec![vec![8]], 10);
        assert_eq!(l.whole().unwrap().2, [2]);
    }
}
