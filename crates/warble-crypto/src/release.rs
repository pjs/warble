// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Checks the signatures on releases. Each has two, ML-DSA-87 and SLH-DSA-SHA2-256s, and both have to be right, so a
//! flaw in either kind alone forges nothing. Neither rests on a curve.
//!
//! Releases are signed with the `openssl` program, on a machine that runs none of Warble's code. So keys come as PEM
//! files the way it writes them, and nothing here can sign.

use std::fmt;

use data_encoding::BASE64;
use libcrux_ml_dsa::ml_dsa_87 as mldsa;
use slh_dsa::{Sha2_256s, Signature as HashSignature, VerifyingKey};

use crate::hybrid::{LATTICE_KEY, LATTICE_SIGNATURE};
use crate::{Error, Result};

const HASH_KEY: usize = 64;
const HASH_SIGNATURE: usize = 29_792;

/// How long the two signatures are together.
pub const SIGNATURE: usize = LATTICE_SIGNATURE + HASH_SIGNATURE;

/// How a public key starts in the format of RFC 5280, up to the key itself: its length, the number that names the
/// algorithm (2.16.840.1.101.3.4.3.19 and .24) and the length of the key.
const LATTICE_HEAD: [u8; 22] = [
    0x30, 0x82, 0x0a, 0x32, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13, 0x03, 0x82,
    0x0a, 0x21, 0x00,
];
const HASH_HEAD: [u8; 18] =
    [0x30, 0x50, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x18, 0x03, 0x41, 0x00];

/// The public half of a pair of keys that signs releases.
#[derive(Clone, PartialEq)]
pub struct ReleaseKey {
    lattice: Box<[u8; LATTICE_KEY]>,
    hash: [u8; HASH_KEY],
}

impl fmt::Debug for ReleaseKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReleaseKey({})", crate::hex(&self.hash[..4]))
    }
}

impl ReleaseKey {
    /// Reads the two public keys from a PEM file. The one for ML-DSA comes first.
    pub fn from_pem(text: &str) -> Result<Self> {
        let mut parts = vec![];
        let mut open: Option<String> = None;
        for l in text.lines().map(str::trim) {
            match (l, &mut open) {
                ("-----BEGIN PUBLIC KEY-----", None) => open = Some(String::new()),
                ("-----END PUBLIC KEY-----", Some(_)) => {
                    let b = open.take().unwrap_or_default();
                    parts.push(BASE64.decode(b.as_bytes()).map_err(|_| Error::Damaged)?);
                }
                (l, Some(b)) => b.push_str(l),
                _ => {}
            }
        }
        let [lattice, hash] = parts.as_slice() else { return Err(Error::Damaged) };
        let lattice = lattice.strip_prefix(&LATTICE_HEAD).ok_or(Error::Damaged)?;
        let hash = hash.strip_prefix(&HASH_HEAD).ok_or(Error::Damaged)?;
        Ok(Self {
            lattice: Box::new(lattice.try_into().map_err(|_| Error::Damaged)?),
            hash: hash.try_into().map_err(|_| Error::Damaged)?,
        })
    }

    /// Checks both signatures. `what` says what was signed, so that one kind of file never passes for another.
    pub fn check(&self, what: &str, data: &[u8], signature: &[u8]) -> Result<()> {
        let (lattice, hash) = signature.split_at_checked(LATTICE_SIGNATURE).ok_or(Error::Damaged)?;
        let lattice: [u8; LATTICE_SIGNATURE] = lattice.try_into().map_err(|_| Error::Damaged)?;
        let hash = HashSignature::<Sha2_256s>::try_from(hash).map_err(|_| Error::Damaged)?;
        let key = mldsa::MLDSA87VerificationKey::new(*self.lattice);
        mldsa::verify(&key, data, what.as_bytes(), &mldsa::MLDSA87Signature::new(lattice))
            .map_err(|_| Error::Forged)?;
        let key = VerifyingKey::<Sha2_256s>::try_from(self.hash.as_slice()).map_err(|_| Error::Damaged)?;
        key.try_verify_with_context(data, what.as_bytes(), &hash).map_err(|_| Error::Forged)
    }
}
