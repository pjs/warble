// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who is in which room. Someone can be in a thousand of them, and then going through all of them for every message and
//! every person takes longer than everything else.

use std::cell::Ref;
use std::collections::HashMap;

use warble_crypto::Hash;
use warble_sync::members::Kind;
use warble_sync::room;

use crate::node::Node;

/// Everything that the lists of all rooms say about someone, found by who it is about. The rooms come in the order that
/// they have everywhere.
#[derive(Default)]
pub struct Who {
    /// What it was worked out from: the count of changes to any list, and how many rooms there were.
    of: Option<(u64, usize)>,
    people: HashMap<Hash, Vec<Hash>>,
    devices: HashMap<Hash, Vec<Hash>>,
    directs: HashMap<Hash, Vec<Hash>>,
    owners: HashMap<Hash, Hash>,
}

impl Who {
    /// The rooms and chats that someone is a member of.
    pub fn rooms(&self, person: &Hash) -> &[Hash] {
        self.people.get(person).map_or(&[], |l| l)
    }

    /// The rooms and chats where a device belongs to a member.
    pub fn device(&self, device: &Hash) -> &[Hash] {
        self.devices.get(device).map_or(&[], |l| l)
    }

    /// The direct messages with someone.
    pub fn directs(&self, person: &Hash) -> &[Hash] {
        self.directs.get(person).map_or(&[], |l| l)
    }

    /// Whose bot this is, if it is one and is in any room.
    pub fn owner(&self, bot: &Hash) -> Option<Hash> {
        self.owners.get(bot).copied()
    }
}

impl Node {
    pub fn who(&self) -> Ref<'_, Who> {
        let now = Some((room::changes(), self.places.len()));
        if self.who.borrow().of != now {
            let mut all = Who { of: now, ..Who::default() };
            for (id, p) in &self.places {
                let l = p.room.list();
                for (who, m) in &l.members {
                    all.people.entry(*who).or_default().push(*id);
                    for d in m.devices.keys() {
                        all.devices.entry(*d).or_default().push(*id);
                    }
                    if let Some(b) = &m.bot {
                        all.owners.entry(*who).or_insert(b.owner);
                    }
                }
                if matches!(p.kind, Kind::Direct(_))
                    && let Some(w) = p.with(&self.me.id)
                {
                    all.directs.entry(w).or_default().push(*id);
                }
            }
            *self.who.borrow_mut() = all;
        }
        self.who.borrow()
    }

    /// Whether two devices have a room or a chat in common.
    pub fn belong(&self, a: &Hash, b: &Hash) -> bool {
        let who = self.who();
        let (a, b) = (who.device(a), who.device(b));
        let (few, many) = if a.len() <= b.len() { (a, b) } else { (b, a) };
        few.iter().any(|r| many.binary_search(r).is_ok())
    }

    /// Whether any device that is linked has a link to this one, in a room that they are in.
    pub fn is_with_others(&self, device: &Hash) -> bool {
        self.who().device(device).iter().any(|r| self.places[r].room.between(device).next().is_some())
    }
}
