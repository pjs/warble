// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The public keys of a big group, for someone who is let in.
//!
//! They are nearly all of a welcome, about 14 kB for each device, and they are the same for everyone in the group. So the
//! welcome comes without them. It names each of them by its hash, and the newcomer asks those who are in the group for
//! them, each for other ones. Whoever was in the group before has most of them already. What is wrong is noticed at once,
//! and the welcome itself vouches for all of them together.

use std::collections::{HashMap, HashSet, VecDeque};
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
/// The most places that are asked for and given at once, and that a tree can have.
const AT_ONCE: usize = 64;
const PLACES: usize = 1 << 14;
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
    Ask(Vec<Hash>),
    /// Those of them that are here.
    Nodes(Vec<Vec<u8>>),
}

pub fn name(node: &[u8]) -> Hash {
    if node.is_empty() { Hash::ZERO } else { Hash::of("warble tree node", &[node]) }
}

/// What others may ask for: the trees of the last while, by the hash of each place.
#[derive(Default)]
pub struct Pool {
    nodes: HashMap<Hash, (Node, i64)>,
    /// The one whose tree came last.
    pub epoch: Hash,
}

impl Pool {
    /// Takes in a tree, and gives the names of its places and what wasn't here before.
    pub fn keep(&mut self, epoch: Hash, tree: Vec<Vec<u8>>, now: i64) -> (Vec<Hash>, Vec<Vec<u8>>) {
        self.epoch = epoch;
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
        if self.nodes.is_empty() {
            self.epoch = Hash::ZERO;
        }
    }

    /// An answer to [`Tree::Ask`].
    pub fn give(&self, names: &[Hash]) -> Tree {
        Tree::Nodes(names.iter().take(AT_ONCE).filter_map(|h| Some(self.nodes.get(h)?.0.to_vec())).collect())
    }
}

/// Someone who was asked.
struct Giver {
    /// What they were asked for, earliest first.
    asked: VecDeque<Vec<Hash>>,
    /// When the next answer could be on its way at the earliest.
    since: i64,
    lacks: HashSet<Hash>,
}

/// A welcome whose tree isn't complete yet.
pub struct Loading {
    /// Who sent the welcome.
    pub from: Hash,
    pub line: Vec<(Hash, Vec<Hash>)>,
    pub bytes: Vec<u8>,
    names: Vec<Hash>,
    nodes: HashMap<Hash, Node>,
    /// What is still missing, and whether it is for a device.
    lacks: Vec<(Hash, bool)>,
    givers: HashMap<Hash, Giver>,
    /// They had nothing of what they were asked for, or didn't answer.
    vain: HashSet<Hash>,
    /// When something last came, or everyone was asked anew.
    moved: i64,
    /// When something last came that was missing.
    came: i64,
    since: i64,
}

impl Loading {
    /// Starts with what is here already.
    pub fn new(
        from: Hash,
        line: Vec<(Hash, Vec<Hash>)>,
        bytes: Vec<u8>,
        names: Vec<Hash>,
        mut here: HashMap<Hash, Node>,
        now: i64,
    ) -> Option<Self> {
        if names.len() > PLACES || line.is_empty() {
            return None;
        }
        let wanted: HashSet<&Hash> = names.iter().collect();
        here.retain(|h, _| wanted.contains(h));
        here.insert(Hash::ZERO, [].into());
        let lacks = names.iter().enumerate().filter(|(_, h)| !here.contains_key(h)).map(|(i, h)| (*h, i % 2 == 0));
        let lacks = lacks.collect();
        let (givers, vain) = (HashMap::new(), HashSet::new());
        Some(Self { from, line, bytes, names, nodes: here, lacks, givers, vain, moved: now, came: now, since: now })
    }

    /// What has come so far.
    pub fn here(&self) -> impl Iterator<Item = (Hash, Node)> {
        self.nodes.iter().map(|(h, n)| (*h, n.clone()))
    }

    /// Whether it isn't worth waiting for any longer. Whoever sent the welcome may have named what nobody has.
    pub fn is_over(&self, now: i64) -> bool {
        now - self.since > LASTS || now - self.came > STANDS
    }

    /// Whether nothing has come for so long that whoever sent the welcome has to help.
    pub fn is_slow(&self, now: i64) -> bool {
        now - self.came > STANDS / 3
    }

    /// The whole tree, once it is complete.
    pub fn whole(&self) -> Option<Vec<Node>> {
        self.names.iter().map(|h| self.nodes.get(h).cloned()).collect()
    }

    pub fn take(&mut self, from: Hash, nodes: Vec<Vec<u8>>, now: i64) {
        let Some(g) = self.givers.get_mut(&from) else { return };
        let Some(asked) = g.asked.pop_front() else { return };
        g.since = now;
        let mut came = HashSet::new();
        for n in nodes {
            let h = name(&n);
            if asked.contains(&h) {
                came.insert(h);
                self.nodes.insert(h, n.into());
                (self.moved, self.came) = (now, now);
            }
        }
        self.lacks.retain(|(h, _)| !came.contains(h));
        if came.is_empty() {
            self.givers.remove(&from);
            self.vain.insert(from);
        } else {
            g.lacks.extend(asked.into_iter().filter(|h| !came.contains(h)));
        }
    }

    pub fn gone(&mut self, device: &Hash) {
        self.givers.remove(device);
        self.vain.remove(device);
    }

    /// Whom to ask for what now. `can` are those who may have it, the nearest first, each with how long the line to them
    /// takes.
    pub fn ask(&mut self, can: &[(Hash, i64)], now: i64) -> Vec<(Hash, Vec<Hash>)> {
        for (d, lag) in can {
            if self.givers.get(d).is_some_and(|g| !g.asked.is_empty() && now - g.since > PATIENCE + 3 * lag) {
                self.givers.remove(d);
                self.vain.insert(*d);
            }
        }
        if self.givers.values().all(|g| g.asked.is_empty()) && now - self.moved >= PATIENCE {
            // Nobody is left who could have the rest, so they all get another chance.
            self.vain.clear();
            self.givers.clear();
            self.moved = now;
        }
        let asked: HashSet<Hash> = self.givers.values().flat_map(|g| g.asked.iter().flatten()).copied().collect();
        let late = |g: &&Giver| now - g.since > HURRY;
        let late: HashSet<Hash> =
            self.givers.values().filter(late).flat_map(|g| g.asked.iter().flatten()).copied().collect();
        let mut open: Vec<(Hash, bool)> = self.lacks.iter().filter(|(h, _)| !asked.contains(h)).copied().collect();
        let (mut out, mut twice) = (vec![], HashSet::new());
        let ahead = AHEAD.max(IN_ALL / can.len().max(1));
        for _ in 0..ahead {
            for (d, _) in can.iter().filter(|(d, _)| !self.vain.contains(d)).take(ASKED) {
                if open.is_empty() {
                    if late.is_empty() || self.givers.get(d).is_some_and(|g| !g.asked.is_empty()) {
                        continue;
                    }
                    let again = self.lacks.iter().filter(|(h, _)| late.contains(h) && !twice.contains(h));
                    open.extend(again);
                    twice.extend(open.iter().map(|(h, _)| *h));
                }
                let new = || Giver { asked: VecDeque::new(), since: now, lacks: HashSet::new() };
                let g = self.givers.entry(*d).or_insert_with(new);
                if g.asked.len() >= ahead {
                    continue;
                }
                let (mut names, mut size) = (vec![], 0);
                open.retain(|(h, leaf)| {
                    let take = size < REQUEST && names.len() < AT_ONCE && !g.lacks.contains(h);
                    if take {
                        size += if *leaf { LEAF } else { INNER };
                        names.push(*h);
                    }
                    !take
                });
                if names.is_empty() {
                    continue;
                }
                if g.asked.is_empty() {
                    g.since = now;
                }
                g.asked.push_back(names.clone());
                out.push((*d, names));
            }
        }
        out
    }
}
