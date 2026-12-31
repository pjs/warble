// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who this device belongs to, and how the keys behind that are kept.

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::{Key, Public, Seed, Use};
use warble_crypto::identity::{Master, Person, device_id};
use warble_crypto::mls::MemberKey;
use warble_crypto::vault::{self, Cost, Locked};
use warble_crypto::{Hash, pack, random, seal, unpack};
use warble_net::Finder;
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::room::Me;
use warble_sync::store::Store;

use crate::api::{Opens, Safe};
use crate::{Fail, Res};

/// Says that a device belongs to a person, without saying where it can be found.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Badge {
    pub person: Hash,
    pub key: Public,
}

/// What this device knows of itself. It needs no lock.
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub person: Person,
    pub device: Seed,
    /// The key that signs in the encryption groups. They only know this one, so it stays the same.
    member: Vec<u8>,
    pub address: [u8; 32],
    pub card: Signed<DeviceCard>,
    pub badge: Signed<Badge>,
    /// The public half of the key that opens the copy friends hold.
    pub copy: Vec<u8>,
    /// The group of this person's own devices.
    pub own: Hash,
    /// Whose bot this is, if it is one.
    pub bot: Option<Hash>,
}

/// The keys that are behind the identity lock.
#[derive(Clone, Serialize, Deserialize)]
pub struct Secrets {
    pub identity: Seed,
    pub backup: [u8; 32],
    /// Only until the 24 words are written down.
    pub master: Option<Master>,
}

impl Drop for Secrets {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.backup.zeroize();
    }
}

impl Secrets {
    pub fn of(m: &Master, keep: bool) -> Self {
        Self { identity: m.identity(), backup: m.backup(), master: keep.then(|| m.clone()) }
    }

    pub fn key(&self) -> Key {
        Key::from_seed(&self.identity)
    }
}

/// How they are kept.
#[derive(Serialize, Deserialize)]
pub enum Kept {
    Open(Secrets),
    Passphrase(Locked),
    System(Vec<u8>),
}

const ABOUT: &[u8] = b"warble identity lock";

impl Kept {
    pub fn lock(s: &Secrets, with: Option<&Opens>) -> Res<Self> {
        Ok(match with {
            None => Self::Open(s.clone()),
            Some(Opens::Passphrase(p)) => Self::Passphrase(vault::lock(p, ABOUT, &pack(s), Cost::STANDARD)?),
            Some(Opens::System(k)) => Self::System(seal::seal(k, ABOUT, &pack(s))),
        })
    }

    pub fn open(&self, with: Option<&Opens>) -> Option<Secrets> {
        match (self, with) {
            (Self::Open(s), _) => Some(s.clone()),
            (Self::Passphrase(l), Some(Opens::Passphrase(p))) => unpack(&vault::unlock(p, ABOUT, l).ok()?).ok(),
            (Self::System(b), Some(Opens::System(k))) => unpack(&seal::open(k, ABOUT, b).ok()?).ok(),
            _ => None,
        }
    }

    pub fn safe(&self) -> Safe {
        match self {
            Self::Open(s) if s.master.is_some() => Safe::Unsaved,
            Self::Open(_) => Safe::Open,
            Self::Passphrase(_) => Safe::Passphrase,
            Self::System(_) => Safe::System,
        }
    }
}

/// The key for things that only this device may open.
pub fn inbox(device: &Seed) -> seal::Box {
    seal::Box::from_seed(warble_crypto::derive(&device.0, b"", "warble inbox"))
}

/// What a device finds others by in the DHT. Whoever takes its place needs it, too, because others leave their records for
/// the old device until they know the new one.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    /// The secret half of its address key.
    pub address: [u8; 32],
    pub finder: Finder,
}

/// What a device is called, and what it runs on.
#[derive(Clone, Debug)]
pub struct Machine {
    pub name: String,
    pub system: String,
}

impl Account {
    /// A new device of a person.
    pub fn new(person: Person, identity: &Key, copy: Vec<u8>, now: i64) -> Self {
        let device = Seed::new();
        let key = Key::from_seed(&device);
        let address: [u8; 32] = random();
        let card = DeviceCard {
            person: person.id(),
            key: key.public().clone(),
            address: warble_net::address_of(&address),
            inbox: inbox(&device).public(),
            // Every room gets the card, and what someone calls their computer is nobody's business there. Their own
            // devices tell each other.
            name: String::new(),
            system: String::new(),
            made: now,
            version: 0,
        };
        let badge = Badge { person: person.id(), key: key.public().clone() };
        Self {
            card: Signed::new(identity, Use::Device, card),
            badge: Signed::new(identity, Use::Device, badge),
            person,
            member: pack(&MemberKey::new(device_id(key.public()), &key)),
            device,
            address,
            copy,
            own: Hash::ZERO,
            bot: None,
        }
    }

    pub fn me(&self) -> Res<Me> {
        let key = Key::from_seed(&self.device);
        Ok(Me {
            person: self.person.clone(),
            id: self.person.id(),
            device: device_id(key.public()),
            member: unpack(&self.member).map_err(|_| "the keys of this device are damaged")?,
            key,
            card: self.card.clone(),
        })
    }

    /// What this device finds others by.
    pub fn trace(&self) -> Trace {
        Trace { address: self.address, finder: Finder::new(&self.device.0, &self.card.what.inbox) }
    }

    pub fn load(store: &Store) -> Res<Option<Self>> {
        Ok(store.get("account")?)
    }

    pub fn save(&self, store: &Store) -> Res {
        Ok(store.set("account", self)?)
    }
}

pub fn keep(store: &Store, k: &Kept) -> Res {
    Ok(store.set("kept", k)?)
}

pub fn kept(store: &Store) -> Res<Kept> {
    store.get("kept")?.ok_or_else(|| Fail::from("the keys of this person are missing"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every member of a room gets the card of each device in it.
    #[test]
    fn a_card_says_nothing_about_the_computer() {
        let m = Master::new();
        let a = Account::new(m.person(), &Secrets::of(&m, false).key(), m.copy().public(), 1);
        assert_eq!((a.card.what.name.as_str(), a.card.what.system.as_str()), ("", ""));
    }
}
