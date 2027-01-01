// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What two devices share besides their address keys, so that the names and keys of what they leave in the DHT for each
//! other don't rest on a curve alone.
//!
//! No post-quantum key exchange works without sending something, so something is sent once. Over their link, the device
//! that looks for records gives the other one a tag to leave them under. It makes all its tags from one secret of its
//! own, so it never has to remember any, and a device that takes its place needs only that secret.
//!
//! Two devices that were never linked have no tags yet. Until then they use what is in both their cards, which only the
//! members of their rooms get to see.

use serde::{Deserialize, Serialize};
use warble_crypto::{Hash, derive};

/// What a device needs, apart from its address key, to find what others leave for it. It is as secret as that key.
#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Finder {
    /// All its tags come from this.
    secret: [u8; 32],
    /// Stands for its card.
    card: [u8; 32],
}

impl Finder {
    /// From the seed of a device, and the key on its card that things are sealed to.
    pub fn new(seed: &[u8; 32], inbox: &[u8]) -> Self {
        Self { secret: derive(seed, b"", "warble finder"), card: card(inbox) }
    }

    /// The tag for a device, which leaves its records under it.
    pub fn tag(&self, device: &Hash) -> [u8; 32] {
        derive(&self.secret, &device.0, "warble finder tag")
    }

    /// What it shares with a device. `got` is the tag that the other one gave, and `known` says whether the other one has
    /// said that it has the one from here.
    pub fn ties(&self, device: &Hash, inbox: &[u8], got: Option<[u8; 32]>, known: bool) -> Ties {
        let mut both = [self.card, card(inbox)];
        both.sort_unstable();
        Ties { cards: derive(&both.concat(), b"", "warble two cards"), given: self.tag(device), known, got }
    }
}

fn card(inbox: &[u8]) -> [u8; 32] {
    derive(inbox, b"", "warble card in the dht")
}

/// What this device shares with another one.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Ties {
    cards: [u8; 32],
    given: [u8; 32],
    known: bool,
    got: Option<[u8; 32]>,
}

impl std::fmt::Debug for Ties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ties(known: {}, got: {})", self.known, self.got.is_some())
    }
}

impl Ties {
    /// What both of them know in any case, also under keys that they had before.
    pub(crate) fn both(self) -> [u8; 32] {
        self.cards
    }

    /// What this device leaves records for the other one under.
    pub(crate) fn to_leave(self) -> [u8; 32] {
        self.got.unwrap_or(self.cards)
    }

    /// What it looks for the other one's records under. Once the other one has the tag, nothing under the cards counts any
    /// more, or it would still be as good as before to whoever knows both cards.
    pub(crate) fn to_look(self) -> Vec<[u8; 32]> {
        if self.known { vec![self.given] } else { vec![self.given, self.cards] }
    }
}

#[cfg(test)]
mod tests {
    use warble_crypto::random;

    use super::*;

    #[test]
    fn both_sides_agree() {
        let (sa, sb): ([u8; 32], [u8; 32]) = (random(), random());
        let (da, db) = (Hash([1; 48]), Hash([2; 48]));
        let (a, b) = (Finder::new(&sa, b"inbox a"), Finder::new(&sb, b"inbox b"));
        let first = (a.ties(&db, b"inbox b", None, false), b.ties(&da, b"inbox a", None, false));
        assert!(first.0.to_look().contains(&first.1.to_leave()) && first.1.to_look().contains(&first.0.to_leave()));
        // A has given its tag, and B hasn't yet.
        let b_has = b.ties(&da, b"inbox a", Some(a.tag(&db)), false);
        assert!(first.0.to_look().contains(&b_has.to_leave()));
        let a_knows = a.ties(&db, b"inbox b", None, true);
        assert_eq!(a_knows.to_look(), [b_has.to_leave()]);
        assert!(!a_knows.to_look().contains(&first.1.to_leave()), "the cards no longer count");
        assert_ne!(a.tag(&db), a.tag(&da));
    }
}
