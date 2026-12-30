// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a person's identity key signs: their devices, and their bots.

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::{Key, Public, Signature, Use};
use warble_crypto::identity::{Person, device_id};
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
    /// An ML-KEM-1024 key, for things only this device may open.
    pub inbox: Vec<u8>,
    pub name: String,
    pub system: String,
    pub made: i64,
    /// Goes up when the device takes a new address. The highest counts.
    pub version: u32,
}

impl DeviceCard {
    pub fn id(&self) -> Hash {
        device_id(&self.key)
    }
}

/// A person takes one of their devices back.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceGone {
    pub person: Hash,
    pub device: Hash,
    pub made: i64,
    /// The device itself goes on with a new key, so another copy of its files may do the same.
    pub moved: bool,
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
        && card.what.name.len() <= 200
        && card.what.system.len() <= 200
        && card.check(&person.identity, Use::Device).is_ok()
}
