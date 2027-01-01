// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The tags that devices leave their records in the DHT under. [`warble_net::Ties`] tells what they are for.
//!
//! Everything here is kept under the id that this device has at the time. It may get a new one and keep its database, and
//! then the others know it as another device, for which nothing from before counts.

use std::collections::{HashMap, HashSet};

use warble_crypto::Hash;
use warble_net::Ties;
use warble_sync::cards::DeviceCard;
use warble_sync::store::Store;

use crate::node::Node;
use crate::own::hash;
use crate::wire::Wire;
use crate::{Fail, Res};

/// What this device and others gave each other so far.
#[derive(Default)]
pub struct Tags {
    /// The tags that others gave this device.
    got: HashMap<Hash, [u8; 32]>,
    /// Those who said that they have the one from here.
    known: HashSet<Hash>,
}

fn got(me: &Hash, of: &str) -> String {
    format!("tag {} {of}", me.hex())
}

fn known(me: &Hash, by: &str) -> String {
    format!("has tag {} {by}", me.hex())
}

impl Tags {
    pub fn load(store: &Store, me: &Hash) -> Res<Self> {
        let whose = |n: &str| hash(n.rsplit_once(' ')?.1);
        let all = store.all::<[u8; 32]>(&got(me, ""))?;
        let theirs = store.all::<bool>(&known(me, ""))?;
        Ok(Self {
            got: all.into_iter().filter_map(|(n, t)| Some((whose(&n)?, t))).collect(),
            known: theirs.into_iter().filter_map(|(n, _)| whose(&n)).collect(),
        })
    }
}

impl Node {
    /// What this device shares with another one for finding each other.
    pub fn ties(&self, d: &Hash, card: &DeviceCard) -> Ties {
        let got = self.tags.got.get(d).copied();
        self.account.trace().finder.ties(d, &card.inbox, got, self.tags.known.contains(d))
    }

    /// Whether another device has said that it has the tag from this one, back when this one was `me`.
    pub fn gave_tag(&self, me: &Hash, d: &Hash) -> bool {
        self.store.get(&known(me, &d.hex())).ok().flatten().unwrap_or(false)
    }

    /// Whether this device leaves records for that one, and looks for its records. Nobody else gets a tag.
    fn looks_for(&self, d: &Hash) -> bool {
        self.known.get(d).is_some_and(|k| k.dial)
    }

    /// Gives a device its tag. It gets it with every link, in case it has lost what it had.
    pub fn give_tag(&self, d: &Hash) {
        if self.looks_for(d) {
            self.send(d, &Wire::Tag(self.account.trace().finder.tag(d)));
        }
    }

    pub fn on_tag(&mut self, d: &Hash, tag: [u8; 32]) -> Res {
        if !self.looks_for(d) {
            return Ok(());
        }
        if self.tags.got.get(d) != Some(&tag) {
            self.store.set(&got(&self.me.device, &d.hex()), &tag)?;
            self.tags.got.insert(*d, tag);
            self.dirty.peers = true;
        }
        // Only once it is stored. The other device no longer looks anywhere else after this.
        self.send(d, &Wire::HasTag);
        Ok(())
    }

    pub fn on_has_tag(&mut self, d: &Hash) -> Res {
        if self.looks_for(d) && !self.tags.known.contains(d) {
            self.store.set(&known(&self.me.device, &d.hex()), &true)?;
            self.tags.known.insert(*d);
            self.dirty.peers = true;
        }
        Ok::<_, Fail>(())
    }
}
