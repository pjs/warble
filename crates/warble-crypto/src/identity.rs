// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A person's own keys. All of them come from one master seed, which is what the 24 words of the recovery code hold.
//!
//! - The identity key adds and removes the person's devices and bots.
//! - The recovery key signs two things only: retiring the identity, and handing over a room.
//! - The copy key opens the small encrypted record that friends keep for the person.
//! - The backup key locks backup files.

use std::fmt;

use serde::{Deserialize, Serialize};
use slh_dsa::{Sha2_256s, Signature as HashSignature, SigningKey, VerifyingKey};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::hybrid::{Key, Public, Seed, Signature, Use};
use crate::{Error, Hash, Result, derive, random, seal};

const RECOVERY: &[u8] = b"warble 1 recovery";

/// The 256 bits everything else comes from.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Master(#[serde(with = "crate::bytes")] [u8; 32]);

impl Master {
    pub fn new() -> Self {
        Self(random())
    }

    /// The recovery code: 24 words from the BIP-39 list.
    pub fn words(&self) -> Vec<&'static str> {
        bip39::Mnemonic::from_entropy(&self.0).expect("32 bytes make 24 words").words().collect()
    }

    /// Reads a recovery code. The last word carries a checksum, so a typing mistake is noticed.
    pub fn from_words(text: &str) -> Result<Self> {
        let text = Zeroizing::new(text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
        let m = bip39::Mnemonic::parse_normalized(&text).map_err(|_| Error::Words)?;
        let mut e = m.to_entropy();
        let seed = <[u8; 32]>::try_from(e.as_slice()).map_err(|_| Error::Words)?;
        e.zeroize();
        Ok(Self(seed))
    }

    pub fn identity(&self) -> Seed {
        Seed(derive(&self.0, b"", "warble identity key"))
    }

    pub fn recovery(&self) -> Recovery {
        Recovery::from_seed(&derive(&self.0, b"", "warble recovery key"))
    }

    pub fn copy(&self) -> seal::Box {
        seal::Box::from_seed(*self.copy_seed())
    }

    /// What the copy key is made from, for a device that still waits for the copy it opens.
    pub fn copy_seed(&self) -> Zeroizing<[u8; 64]> {
        Zeroizing::new(derive(&self.0, b"", "warble copy key"))
    }

    pub fn backup(&self) -> [u8; 32] {
        derive(&self.0, b"", "warble backup key")
    }

    /// The public side of all of it.
    pub fn person(&self) -> Person {
        Person { identity: Key::from_seed(&self.identity()).public().clone(), recovery: self.recovery().public }
    }
}

impl Default for Master {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Master {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Master(…)")
    }
}

/// The words a recovery code can have, for completing them as they are typed.
pub fn word_list() -> &'static [&'static str; 2048] {
    bip39::Language::English.word_list()
}

/// The recovery key: a hybrid key, and a third that rests on hash functions alone.
pub struct Recovery {
    key: Key,
    hash: SigningKey<Sha2_256s>,
    public: RecoveryPublic,
}

impl Recovery {
    fn from_seed(seed: &[u8; 32]) -> Self {
        let key = Key::from_seed(&Seed(derive(seed, b"", "warble recovery hybrid")));
        let mut parts: [u8; 96] = derive(seed, b"", "warble slh-dsa-sha2-256s");
        let hash = SigningKey::<Sha2_256s>::slh_keygen_internal(&parts[..32], &parts[32..64], &parts[64..]);
        parts.zeroize();
        let public = RecoveryPublic { hybrid: key.public().clone(), hash: hash.as_ref().to_vec() };
        Self { key, hash, public }
    }

    pub fn sign(&self, what: Use, data: &[u8]) -> RecoverySignature {
        let r: [u8; 32] = random();
        let hash = self.hash.try_sign_with_context(&labelled(what, data), RECOVERY, Some(&r));
        RecoverySignature { hybrid: self.key.sign(what, data), hash: hash.expect("the context is short").to_vec() }
    }
}

fn labelled(what: Use, data: &[u8]) -> Vec<u8> {
    let c = what.context();
    [&[c.len() as u8], c, data].concat()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecoveryPublic {
    hybrid: Public,
    hash: Vec<u8>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecoverySignature {
    hybrid: Signature,
    hash: Vec<u8>,
}

impl fmt::Debug for RecoverySignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoverySignature")
    }
}

impl RecoveryPublic {
    pub fn check(&self, what: Use, data: &[u8], s: &RecoverySignature) -> Result<()> {
        self.hybrid.check(what, data, &s.hybrid)?;
        let key = VerifyingKey::<Sha2_256s>::try_from(self.hash.as_slice()).map_err(|_| Error::Damaged)?;
        let sig = HashSignature::<Sha2_256s>::try_from(s.hash.as_slice()).map_err(|_| Error::Damaged)?;
        key.try_verify_with_context(&labelled(what, data), RECOVERY, &sig).map_err(|_| Error::Forged)
    }
}

/// Who someone is: their two public keys. The recovery key is part of it, so nobody can put their own in its place.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub identity: Public,
    pub recovery: RecoveryPublic,
}

impl Person {
    /// The fingerprint that stands for this person everywhere.
    pub fn id(&self) -> Hash {
        Hash::of("warble person", &[&self.identity.bytes(), &self.recovery.hybrid.bytes(), &self.recovery.hash])
    }
}

/// The hash of a device's public key.
pub fn key_print(key: &Public) -> Hash {
    Hash::of("warble device key", &[&key.bytes()])
}

/// A device is known by whose it is and by its key, together. So nobody can say that someone else's device is theirs: with
/// another person it is another device, and one that nobody can use.
pub fn device_id(person: &Hash, key: &Hash) -> Hash {
    Hash::of("warble device", &[&person.0, &key.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_bring_everything_back() {
        let m = Master::new();
        let words = m.words();
        assert_eq!(words.len(), 24);
        let back = Master::from_words(&format!("  {}\n", words.join("  ").to_uppercase())).unwrap();
        assert_eq!(back.0, m.0);
        assert_eq!(back.identity().0, m.identity().0);
        assert_eq!(Master::from_words(&words[..12].join(" ")).err(), Some(Error::Words));
        let mut swapped = words.clone();
        swapped[3] = if words[3] == "zoo" { "abandon" } else { "zoo" };
        swapped[4] = if words[4] == "zoo" { "abandon" } else { "zoo" };
        // One typing mistake in 256 slips past the checksum, but never brings back the same keys.
        assert!(Master::from_words(&swapped.join(" ")).map_or(true, |b| b.0 != m.0));
    }

    #[test]
    fn recovery_needs_all_three_signatures() {
        let m = Master(core::array::from_fn(|i| i as u8));
        let (key, person) = (m.recovery(), m.person());
        let s = key.sign(Use::Reset, b"new identity");
        assert_eq!(person.recovery.check(Use::Reset, b"new identity", &s), Ok(()));
        assert!(person.recovery.check(Use::Handover, b"new identity", &s).is_err());
        let mut broken = s.clone();
        broken.hash[100] ^= 1;
        assert_eq!(person.recovery.check(Use::Reset, b"new identity", &broken), Err(Error::Forged));
        let other = Master([9; 32]).recovery().sign(Use::Reset, b"new identity");
        let mixed = RecoverySignature { hybrid: other.hybrid, hash: s.hash };
        assert_eq!(person.recovery.check(Use::Reset, b"new identity", &mixed), Err(Error::Forged));
    }

    #[test]
    fn the_fingerprint_covers_both_keys() {
        let (a, b) = (Master([1; 32]).person(), Master([2; 32]).person());
        let mixed = Person { identity: a.identity.clone(), recovery: b.recovery.clone() };
        assert_ne!(a.id(), b.id());
        assert_ne!(mixed.id(), a.id());
    }
}
