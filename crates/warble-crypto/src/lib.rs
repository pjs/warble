// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everything secret in Warble: a person's keys, what they sign, and how rooms, calls and files are encrypted.
//!
//! Nothing here is new cryptography. Each part is a published standard from an established library, and this crate only
//! puts them together: hybrid signatures (ECDSA P-384 with ML-DSA-87), MLS for groups (RFC 9420), SFrame for media
//! (RFC 9605), AES-256-GCM for files, and Argon2id for passphrases.

pub mod codes;
pub mod file;
pub mod hybrid;
pub mod identity;
pub mod media;
pub mod mls;
pub mod pair;
pub mod release;
pub mod seal;
mod storage;
pub mod vault;

use std::fmt;

use aws_lc_rs::digest;
use aws_lc_rs::rand::SecureRandom;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("a signature or a seal does not check out")]
    Forged,
    #[error("the data is damaged or in another format")]
    Damaged,
    #[error("the group does not allow this change: {0}")]
    Refused(&'static str),
    #[error("this message belongs to another epoch")]
    OtherEpoch,
    #[error("the encryption group failed: {0}")]
    Group(String),
    #[error("the last change to the group is not saved")]
    Unsaved,
    #[error("the words are not a recovery code")]
    Words,
    #[error("the passphrase is too weak")]
    Weak,
}

pub type Result<T> = std::result::Result<T, Error>;

/// A SHA-384 hash.
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Hash(pub [u8; 48]);

impl Hash {
    pub const ZERO: Self = Self([0; 48]);

    /// Hashes the parts under a label that names what the hash is for. Lengths go in, so no two lists of parts collide.
    pub fn of(label: &str, parts: &[&[u8]]) -> Self {
        let mut c = digest::Context::new(&digest::SHA384);
        c.update(&(label.len() as u64).to_be_bytes());
        c.update(label.as_bytes());
        for p in parts {
            c.update(&(p.len() as u64).to_be_bytes());
            c.update(p);
        }
        Self::take(&c.finish())
    }

    fn take(d: &digest::Digest) -> Self {
        let mut out = [0; 48];
        out.copy_from_slice(d.as_ref());
        Self(out)
    }

    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 96 || !s.is_ascii() {
            return None;
        }
        let mut out = [0; 48];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(out))
    }

    /// The first bytes, enough to tell things apart in a log.
    pub fn short(&self) -> String {
        hex(&self.0[..4])
    }
}

impl Default for Hash {
    fn default() -> Self {
        Self::ZERO
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.short())
    }
}

impl AsRef<[u8]> for Hash {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Serialize for Hash {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        bytes::serialize(&self.0, s)
    }
}

impl<'de> Deserialize<'de> for Hash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        bytes::deserialize(d).map(Self)
    }
}

/// Fixed-size byte arrays as plain bytes, whatever their length.
pub mod bytes {
    use serde::de::{Error, SeqAccess, Visitor};

    pub fn serialize<S: serde::Serializer, const N: usize>(v: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>, const N: usize>(d: D) -> Result<[u8; N], D::Error> {
        struct V<const N: usize>;
        impl<'de, const N: usize> Visitor<'de> for V<N> {
            type Value = [u8; N];
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{N} bytes")
            }
            fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<[u8; N], E> {
                v.try_into().map_err(|_| E::invalid_length(v.len(), &self))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<[u8; N], A::Error> {
                let mut out = [0; N];
                for (i, b) in out.iter_mut().enumerate() {
                    *b = a.next_element()?.ok_or_else(|| A::Error::invalid_length(i, &self))?;
                }
                Ok(out)
            }
        }
        d.deserialize_bytes(V::<N>)
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Random bytes from the operating system's generator.
pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    aws_lc_rs::rand::SystemRandom::new().fill(&mut out).expect("the system's random generator works");
    out
}

/// HKDF-SHA-512 (RFC 5869).
pub fn derive<const N: usize>(secret: &[u8], salt: &[u8], label: &str) -> [u8; N] {
    use aws_lc_rs::hkdf;
    struct Len(usize);
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            self.0
        }
    }
    let key = hkdf::Salt::new(hkdf::HKDF_SHA512, salt).extract(secret);
    let mut out = [0; N];
    key.expand(&[label.as_bytes()], Len(N)).and_then(|o| o.fill(&mut out)).expect("the output is short");
    out
}

/// Writes something down in Warble's compact format.
pub fn pack<T: Serialize>(v: &T) -> Vec<u8> {
    postcard::to_stdvec(v).expect("plain data can always be written")
}

/// Reads something that another device wrote, which can have a newer version. Whatever comes after what this version knows
/// is left alone.
///
/// The format has no names for its fields, so a field that is added to something makes it unreadable for every other
/// version. What a newer version has to add to a message goes behind the whole message instead: it is packed on its own and
/// read with [`unpack_start`]. A new kind of message goes at the end of its enum. Both together have to stay below the
/// size that is taken for that message.
///
/// A signature that is a field of the message says nothing about what is behind it. There only the connection, or whatever
/// the whole message is sealed or hashed with, covers it. And a device that packs something anew before it passes it on
/// leaves out what it doesn't know.
pub fn unpack_open<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<T> {
    unpack_start(b).map(|(v, _)| v)
}

/// The same, together with what comes after it. In a message from an older version there is nothing.
pub fn unpack_start<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<(T, &[u8])> {
    postcard::take_from_bytes(b).map_err(|_| Error::Damaged)
}

/// Reads back what this device wrote, or what was signed as it is. Anything left over at the end is a mistake.
pub fn unpack<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<T> {
    match postcard::take_from_bytes(b) {
        Ok((v, [])) => Ok(v),
        _ => Err(Error::Damaged),
    }
}
