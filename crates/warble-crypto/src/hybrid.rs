// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Signatures made of two: ECDSA P-384 and ML-DSA-87. One counts only if both check out, so a flaw in either alone
//! forges nothing.
//!
//! The two are bound together the way the IETF's composite ML-DSA draft does it (draft-ietf-lamps-pq-composite-sigs,
//! `id-MLDSA87-ECDSA-P384-SHA512`). The only difference is that the P-384 half is written as 96 fixed bytes.

use std::fmt;

use aws_lc_rs::signature::{self, EcdsaKeyPair, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use aws_lc_rs::{digest, rand};
use libcrux_ml_dsa::ml_dsa_87 as mldsa;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{Error, Result, derive, random};

const PREFIX: &[u8] = b"CompositeAlgorithmSignatures2025";
const LABEL: &[u8] = b"COMPSIG-MLDSA87-ECDSA-P384-SHA512";

pub const LATTICE_KEY: usize = 2592;
pub const LATTICE_SIGNATURE: usize = 4627;
const CURVE_KEY: usize = 97;
const CURVE_SIGNATURE: usize = 96;

/// What a signature is for. It goes into every signature, so one made for one purpose never counts for another.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Use {
    /// The person signs one of their devices.
    Device,
    /// The person takes one of their devices back.
    Gone,
    /// The person signs that a key is theirs, for someone who isn't in a room with them.
    Badge,
    /// The key that a device is found by signs whose it is.
    Address,
    /// The person signs one of their bots.
    Bot,
    /// The recovery key retires an identity and names the next one.
    Reset,
    /// The recovery key hands a room over.
    Handover,
    /// A device signs what it adds to a room.
    Operation,
    /// A device signs that it was in an epoch.
    Epoch,
    /// A device proves itself on a new link.
    Link,
    /// A device vouches for its key in an encryption group.
    Member,
    /// The room proves itself to a newcomer.
    Answer,
    /// A newcomer asks to join.
    Join,
    /// A person signs the copy of their own list that friends keep.
    Record,
    /// Someone signs a message request.
    Request,
    /// A bot says whose it is.
    Machine,
    /// A device asks for a fresh welcome into a group.
    Package,
    /// A device signs the name and picture its person goes by.
    Name,
}

impl Use {
    pub(crate) fn context(self) -> &'static [u8] {
        match self {
            Self::Device => b"warble 1 device",
            Self::Gone => b"warble 1 gone",
            Self::Badge => b"warble 1 badge",
            Self::Address => b"warble 1 address",
            Self::Bot => b"warble 1 bot",
            Self::Reset => b"warble 1 reset",
            Self::Handover => b"warble 1 handover",
            Self::Operation => b"warble 1 operation",
            Self::Epoch => b"warble 1 epoch",
            Self::Link => b"warble 1 link",
            Self::Member => b"warble 1 member",
            Self::Answer => b"warble 1 answer",
            Self::Join => b"warble 1 join",
            Self::Record => b"warble 1 record",
            Self::Request => b"warble 1 request",
            Self::Machine => b"warble 1 machine",
            Self::Package => b"warble 1 package",
            Self::Name => b"warble 1 name",
        }
    }
}

/// What both halves sign.
fn message(what: Use, data: &[u8]) -> Vec<u8> {
    let context = what.context();
    let hash = digest::digest(&digest::SHA512, data);
    let mut m = Vec::with_capacity(PREFIX.len() + LABEL.len() + 1 + context.len() + 64);
    m.extend_from_slice(PREFIX);
    m.extend_from_slice(LABEL);
    m.push(context.len() as u8);
    m.extend_from_slice(context);
    m.extend_from_slice(hash.as_ref());
    m
}

/// The 32 bytes both private keys are made from. This is what is stored.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Seed(#[serde(with = "crate::bytes")] pub [u8; 32]);

impl Seed {
    pub fn new() -> Self {
        Self(random())
    }
}

impl Default for Seed {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Seed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Seed(…)")
    }
}

/// A private key pair, ready to sign.
pub struct Key {
    curve: EcdsaKeyPair,
    lattice: mldsa::MLDSA87SigningKey,
    public: Public,
}

impl Key {
    pub fn from_seed(seed: &Seed) -> Self {
        let mut d: [u8; 32] = derive(&seed.0, b"", "warble ml-dsa-87");
        let pair = mldsa::generate_key_pair(d);
        d.zeroize();
        let curve = curve_key(seed);
        let mut key = [0; CURVE_KEY];
        key.copy_from_slice(curve.public_key().as_ref());
        let public = Public { curve: key, lattice: Box::new(*pair.verification_key.as_ref()) };
        Self { curve, lattice: pair.signing_key, public }
    }

    pub fn public(&self) -> &Public {
        &self.public
    }

    pub fn sign(&self, what: Use, data: &[u8]) -> Signature {
        let m = message(what, data);
        let lattice = mldsa::sign(&self.lattice, &m, LABEL, random()).expect("the context is short");
        let curve = self.curve.sign(&rand::SystemRandom::new(), &m).expect("the key is valid");
        let mut short = [0; CURVE_SIGNATURE];
        short.copy_from_slice(curve.as_ref());
        Signature { curve: short, lattice: Box::new(*lattice.as_ref()) }
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(…)")
    }
}

/// The curve's key is a number below the curve's order. Nearly every string of 48 bytes is one, and the next is tried if
/// not.
fn curve_key(seed: &Seed) -> EcdsaKeyPair {
    for n in 0..=u8::MAX {
        let mut d: [u8; 48] = derive(&seed.0, &[n], "warble p-384");
        // The private key alone, as RFC 5915 writes it, with the name of the curve.
        let mut der = vec![0x30, 0x3e, 0x02, 0x01, 0x01, 0x04, 0x30];
        der.extend_from_slice(&d);
        der.extend_from_slice(&[0xa0, 0x07, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22]);
        d.zeroize();
        let key = EcdsaKeyPair::from_private_key_der(&signature::ECDSA_P384_SHA384_FIXED_SIGNING, &der);
        der.zeroize();
        if let Ok(k) = key {
            return k;
        }
    }
    unreachable!("256 random numbers in a row are out of range")
}

#[derive(Clone, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Public {
    #[serde(with = "crate::bytes")]
    curve: [u8; CURVE_KEY],
    #[serde(with = "boxed")]
    lattice: Box<[u8; LATTICE_KEY]>,
}

impl Public {
    pub fn check(&self, what: Use, data: &[u8], s: &Signature) -> Result<()> {
        let m = message(what, data);
        let key = mldsa::MLDSA87VerificationKey::new(*self.lattice);
        let lattice = mldsa::verify(&key, &m, LABEL, &mldsa::MLDSA87Signature::new(*s.lattice)).is_ok();
        let curve =
            UnparsedPublicKey::new(&signature::ECDSA_P384_SHA384_FIXED, &self.curve).verify(&m, &s.curve).is_ok();
        if lattice && curve { Ok(()) } else { Err(Error::Forged) }
    }

    /// Both halves in a row, for hashing.
    pub fn bytes(&self) -> Vec<u8> {
        [self.curve.as_slice(), self.lattice.as_slice()].concat()
    }
}

impl fmt::Debug for Public {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Public({})", crate::hex(&self.curve[1..5]))
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    #[serde(with = "crate::bytes")]
    curve: [u8; CURVE_SIGNATURE],
    #[serde(with = "boxed")]
    lattice: Box<[u8; LATTICE_SIGNATURE]>,
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signature")
    }
}

/// Large arrays, kept off the stack.
mod boxed {
    pub fn serialize<S: serde::Serializer, const N: usize>(v: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
        crate::bytes::serialize(v, s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>, const N: usize>(d: D) -> Result<Box<[u8; N]>, D::Error> {
        crate::bytes::deserialize(d).map(Box::new)
    }
}

/// A key made only of ML-DSA-87, for the short-lived keys of an invite.
pub struct Single {
    secret: mldsa::MLDSA87SigningKey,
    public: Vec<u8>,
}

impl Single {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let pair = mldsa::generate_key_pair(*seed);
        Self { secret: pair.signing_key, public: pair.verification_key.as_ref().to_vec() }
    }

    pub fn public(&self) -> &[u8] {
        &self.public
    }

    pub fn sign(&self, what: Use, data: &[u8]) -> Vec<u8> {
        mldsa::sign(&self.secret, data, what.context(), random()).expect("the context is short").as_ref().to_vec()
    }
}

/// Checks a signature by a [`Single`] key.
pub fn check_single(public: &[u8], what: Use, data: &[u8], signature: &[u8]) -> Result<()> {
    let key: [u8; LATTICE_KEY] = public.try_into().map_err(|_| Error::Damaged)?;
    let sig: [u8; LATTICE_SIGNATURE] = signature.try_into().map_err(|_| Error::Damaged)?;
    let (key, sig) = (mldsa::MLDSA87VerificationKey::new(key), mldsa::MLDSA87Signature::new(sig));
    mldsa::verify(&key, data, what.context(), &sig).map_err(|_| Error::Forged)
}

/// Signs with the key that a device is found by on the network. That one is Ed25519 and nothing else, so it only says
/// where a device is and never who it is.
pub fn sign_address(secret: &[u8; 32], what: Use, data: &[u8]) -> Vec<u8> {
    let key = Ed25519KeyPair::from_seed_unchecked(secret).expect("every 32 bytes are a key");
    key.sign(&message(what, data)).as_ref().to_vec()
}

/// The public half of an address key.
pub fn address_of(secret: &[u8; 32]) -> [u8; 32] {
    let key = Ed25519KeyPair::from_seed_unchecked(secret).expect("every 32 bytes are a key");
    key.public_key().as_ref().try_into().expect("they are 32 bytes long")
}

pub fn check_address(public: &[u8; 32], what: Use, data: &[u8], signature: &[u8]) -> Result<()> {
    let key = UnparsedPublicKey::new(&signature::ED25519, public);
    key.verify(&message(what, data), signature).map_err(|_| Error::Forged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_says_whose_it_is() {
        let secret = [7; 32];
        let public = address_of(&secret);
        let s = sign_address(&secret, Use::Address, b"me");
        assert_eq!(check_address(&public, Use::Address, b"me", &s), Ok(()));
        assert_eq!(check_address(&public, Use::Address, b"you", &s), Err(Error::Forged));
        assert_eq!(check_address(&public, Use::Device, b"me", &s), Err(Error::Forged));
        assert_eq!(check_address(&[1; 32], Use::Address, b"me", &s), Err(Error::Forged));
    }

    #[test]
    fn both_halves_must_check_out() {
        let key = Key::from_seed(&Seed([7; 32]));
        let s = key.sign(Use::Operation, b"hello");
        assert_eq!(key.public().check(Use::Operation, b"hello", &s), Ok(()));
        assert_eq!(key.public().check(Use::Operation, b"hullo", &s), Err(Error::Forged));
        assert_eq!(key.public().check(Use::Reset, b"hello", &s), Err(Error::Forged));

        let other = key.sign(Use::Operation, b"other");
        let mixed = Signature { curve: other.curve, lattice: s.lattice.clone() };
        assert!(key.public().check(Use::Operation, b"hello", &mixed).is_err());
        let mixed = Signature { curve: s.curve, lattice: other.lattice.clone() };
        assert!(key.public().check(Use::Operation, b"hello", &mixed).is_err());
    }

    #[test]
    fn a_seed_always_makes_the_same_key() {
        let (a, b) = (Key::from_seed(&Seed([1; 32])), Key::from_seed(&Seed([1; 32])));
        assert_eq!(a.public(), b.public());
        assert_ne!(a.public(), Key::from_seed(&Seed([2; 32])).public());
        let packed = crate::pack(a.public());
        assert_eq!(crate::unpack::<Public>(&packed).as_ref(), Ok(b.public()));
    }

    #[test]
    fn single_keys_sign() {
        let k = Single::from_seed(&[3; 32]);
        let s = k.sign(Use::Join, b"let me in");
        assert_eq!(check_single(k.public(), Use::Join, b"let me in", &s), Ok(()));
        assert_eq!(check_single(k.public(), Use::Answer, b"let me in", &s), Err(Error::Forged));
    }
}
