// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a person's identity key signs: their devices, and their bots.

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::{Key, Public, Signature, Use, address_of, check_address, sign_address};
use warble_crypto::identity::{Person, device_id, key_print};
use warble_crypto::{Hash, Result, pack};

/// Something with a signature under it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Signed<T> {
    pub what: T,
    pub sig: Signature,
}

impl<T: Serialize> Signed<T> {
    pub fn new(key: &Key, purpose: Use, what: T) -> Self {
        let sig = key.sign(purpose, &pack(&what));
        Self { what, sig }
    }

    pub fn check(&self, key: &Public, purpose: Use) -> Result<()> {
        key.check(purpose, &pack(&self.what), &self.sig)
    }
}

/// One of a person's devices.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceCard {
    pub person: Hash,
    pub key: Public,
    /// Where the device is found on the network.
    pub address: [u8; 32],
    /// By the address key, under the device's id. Otherwise, someone could name the address of another device, and nobody
    /// would find that one any more.
    pub there: Vec<u8>,
    /// An ML-KEM-1024 key, for things only this device may open.
    pub inbox: Vec<u8>,
    pub made: i64,
    /// Goes up when the device takes a new address. The highest counts.
    pub version: u32,
}

impl DeviceCard {
    pub fn id(&self) -> Hash {
        device_id(&self.person, &key_print(&self.key))
    }

    /// The card of a device that is found with the key made from the secret `address`.
    pub fn new(person: Hash, key: Public, address: &[u8; 32], inbox: Vec<u8>, made: i64) -> Self {
        let mut c = Self { person, key, address: [0; 32], there: vec![], inbox, made, version: 0 };
        c.move_to(address);
        c
    }

    /// Takes a new address. The secret half of its key proves that it is this device's own.
    pub fn move_to(&mut self, address: &[u8; 32]) {
        self.address = address_of(address);
        self.there = sign_address(address, Use::Address, &self.id().0);
    }
}

/// A person takes one of their devices back.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceGone {
    pub person: Hash,
    /// The [`key_print`] of the device. Together with the person it names one of their own devices, and never someone
    /// else's.
    pub key: Hash,
    /// When. A negative one says that the device wasn't taken away, but goes on with a new key.
    pub made: i64,
}

impl DeviceGone {
    pub fn of(card: &DeviceCard, made: i64) -> Self {
        Self { person: card.person, key: key_print(&card.key), made }
    }

    pub fn device(&self) -> Hash {
        device_id(&self.person, &self.key)
    }
}

/// A person vouches for a bot. A bot has keys of its own, and never gets more than its owner has.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BotCard {
    pub owner: Hash,
    pub bot: Hash,
    pub made: i64,
}

/// Checks a device card against the person it names.
pub fn check_device(person: &Person, card: &Signed<DeviceCard>) -> bool {
    card.what.person == person.id()
        && check_address(&card.what.address, Use::Address, &card.what.id().0, &card.what.there).is_ok()
        && card.check(&person.identity, Use::Device).is_ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use warble_crypto::random;

    use super::*;

    /// The card of a new device, for tests.
    pub(crate) fn card(person: &Person, key: &Key, made: i64) -> DeviceCard {
        DeviceCard::new(person.id(), key.public().clone(), &random(), vec![], made)
    }
}
