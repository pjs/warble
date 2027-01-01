// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Leaving a room while nobody is there to hear it. What was said and the keys go from this device at once. Only the changes
//! of the member list stay until one of the others knows that this person has left, or they would take them for a member
//! forever. With them go the names that the room had and who let in whom.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::debug;
use warble_crypto::Hash;
use warble_sync::cards::DeviceCard;
use warble_sync::members::{Members, Role, SignedChange};
use warble_sync::room::Msg;

use crate::Res;
use crate::node::{Node, clock};
use crate::wire::Wire;

/// How long this device waits for someone to hear it.
const WAITS: i64 = 7 * 86_400_000;
/// Besides those who run the room, this many of the others are called, the ones who were there last. Whoever leaves may want
/// to get away from someone, and everyone who is called sees that this person is online.
const CALLED: usize = 3;
/// Before it says the same to the same device again.
const AGAIN: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
pub struct Bye {
    /// The change with which this person left.
    left: Hash,
    until: i64,
    /// The devices that are called.
    pub cards: Vec<DeviceCard>,
    /// Whether the room allowed the public relays.
    pub public: bool,
    #[serde(skip)]
    said: HashMap<Hash, Instant>,
}

fn name(room: &Hash) -> String {
    format!("bye {}", room.hex())
}

fn list(room: &Hash) -> String {
    format!("goodbye list {}", room.hex())
}

impl Node {
    pub fn load_byes(&mut self) -> Res {
        for (k, b) in self.store.all::<Bye>("bye ")? {
            if let Some(id) = Hash::from_hex(&k["bye ".len()..]) {
                self.byes.insert(id, b);
            }
        }
        Ok(())
    }

    /// The room is about to go from this device. Notes what the others have to hear if none of them has yet.
    pub fn say_bye(&mut self, room: &Hash) -> Res {
        let Some(p) = self.places.get(room).filter(|p| p.is_room()) else { return Ok(()) };
        let (m, l) = (p.room.members(), p.room.list());
        let Some(left) =
            l.ends.get(&self.me.device).filter(|_| l.gone.get(&self.me.id).is_some_and(|g| g.by == self.me.id))
        else {
            return Ok(());
        };
        let others = || l.devices().filter(|(_, c)| c.person != self.me.id);
        if others().next().is_none() || others().any(|(d, _)| p.room.knows_all(d)) {
            return Ok(());
        }
        let public = l.settings.relays;
        let runs = |c: &DeviceCard| l.role(&c.person).is_some_and(|r| r >= Role::Admin);
        let mut rest: Vec<Hash> = others().filter(|(_, c)| !runs(c)).map(|(_, c)| c.person).collect();
        rest.sort_by_cached_key(|w| (std::cmp::Reverse(self.last_seen(w)), *w));
        rest.dedup();
        rest.truncate(CALLED);
        let cards = others().filter(|(_, c)| runs(c) || rest.contains(&c.person)).map(|(_, c)| c.clone()).collect();
        let b = Bye { left: *left, until: clock() + WAITS, cards, public, said: HashMap::new() };
        self.store.set(&list(room), &m.missing(&[]))?;
        self.store.set(&name(room), &b)?;
        self.byes.insert(*room, b);
        self.dirty.peers = true;
        Ok(())
    }

    /// Someone has heard it, or this person is in the room again.
    pub fn no_bye(&mut self, room: &Hash) -> Res {
        if self.byes.remove(room).is_some() {
            self.store.unset(&name(room))?;
            self.store.unset(&list(room))?;
            self.dirty.peers = true;
        }
        Ok(())
    }

    /// Under what names all of it is in the database.
    pub fn noted_byes(&self) -> Vec<String> {
        self.byes.keys().flat_map(|r| [name(r), list(r)]).collect()
    }

    pub fn old_byes(&mut self) -> Res {
        let old: Vec<Hash> = self.byes.iter().filter(|(_, b)| b.until < clock()).map(|(r, _)| *r).collect();
        old.iter().try_for_each(|r| self.no_bye(r))
    }

    /// Someone talks about a room that this person has left. Gives whether they were told so, or know it.
    pub fn on_bye(&mut self, d: &Hash, room: &Hash, msg: &Msg) -> Res<bool> {
        let Some(b) = self.byes.get_mut(room).filter(|b| b.cards.iter().any(|c| c.id() == *d)) else {
            return Ok(false);
        };
        let Msg::Hello(h) = msg else { return Ok(true) };
        // Whoever is out hears nothing later than that from anyone, so this is what they name once they know it.
        if h.heads.contains(&b.left) {
            debug!("{} knows that this person has left", d.short());
            self.no_bye(room)?;
            return Ok(true);
        }
        if b.said.get(d).is_some_and(|t| t.elapsed() < AGAIN) {
            return Ok(true);
        }
        b.said.insert(*d, Instant::now());
        let mut m = Members::default();
        m.add_all(self.store.get::<Vec<SignedChange>>(&list(room))?.unwrap_or_default());
        for part in m.pieces(&h.heads, 50) {
            self.send(d, &Wire::Room { room: *room, msg: Msg::Changes(part.into()) });
        }
        Ok(true)
    }
}
