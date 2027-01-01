// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The names the screens use for people, rooms, chats and messages, and the hashes behind them.

use std::collections::HashSet;

use warble_crypto::Hash;

use crate::app::dm;
use crate::model::{Id, ME};

/// Knows who you are and which chats are rooms.
#[derive(Clone, Debug, Default)]
pub struct Ids {
    pub me: Option<Hash>,
    pub rooms: HashSet<Hash>,
}

impl Ids {
    pub fn person(&self, h: &Hash) -> Id {
        if Some(h) == self.me.as_ref() { ME.into() } else { h.hex().into() }
    }

    pub fn people<'a>(&self, l: impl IntoIterator<Item = &'a Hash>) -> Vec<Id> {
        l.into_iter().map(|h| self.person(h)).collect()
    }

    /// The core names a conversation with one person after that person.
    pub fn chat(&self, h: &Hash) -> Id {
        if self.rooms.contains(h) { h.hex().into() } else { dm(&h.hex()) }
    }

    /// A room has this name already while someone is still on the way in, when `chat` doesn't know yet that it is one.
    pub fn room(h: &Hash) -> Id {
        h.hex().into()
    }

    pub fn hash(&self, id: &str) -> Option<Hash> {
        if id == ME { self.me } else { Hash::from_hex(id.strip_prefix('@').unwrap_or(id)) }
    }

    pub fn hashes(&self, l: &[Id]) -> Vec<Hash> {
        l.iter().filter_map(|i| self.hash(i)).collect()
    }
}

/// Short ids that aren't hashes of the usual length.
pub fn hex(b: &[u8]) -> Id {
    b.iter().map(|b| format!("{b:02x}")).collect::<String>().into()
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b: Vec<u8> = (0..s.len() / 2).map_while(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()).collect();
    b.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lead_back() {
        let (me, room, bob) = (Hash([1; 48]), Hash([2; 48]), Hash([3; 48]));
        let ids = Ids { me: Some(me), rooms: [room].into() };
        assert_eq!(&*ids.person(&me), ME);
        for (id, h) in [(ids.person(&me), me), (ids.person(&bob), bob), (ids.chat(&room), room), (ids.chat(&bob), bob)]
        {
            assert_eq!(ids.hash(&id), Some(h), "{id}");
        }
        // Whoever joins a room waits for it under the name that it has once they are in.
        assert_eq!((Ids::room(&room), Ids::default().hash(&Ids::room(&room))), (ids.chat(&room), Some(room)));
        assert!(ids.chat(&bob).starts_with('@') && !ids.chat(&room).starts_with('@'));
        assert_eq!(unhex::<3>(&hex(&[1, 255, 16])), Some([1, 255, 16]));
        assert_eq!(unhex::<3>("01zz10"), None);
    }
}
