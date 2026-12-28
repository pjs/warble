// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! AES-256-GCM for small things, and sealing to a public key with ML-KEM-1024.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use libcrux_ml_kem::mlkem1024;
use zeroize::Zeroize;

use crate::{Error, Result, derive, random};

fn key(k: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("the key has the right length"))
}

/// Encrypts with a random nonce, which goes in front.
pub fn seal(k: &[u8; 32], about: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE_LEN] = random();
    let mut out = Vec::with_capacity(NONCE_LEN + plain.len() + 16);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(plain);
    let tag = key(k)
        .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(about), &mut out[NONCE_LEN..])
        .expect("the text is not that long");
    out.extend_from_slice(tag.as_ref());
    out
}

pub fn open(k: &[u8; 32], about: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    let (nonce, text) = sealed.split_at_checked(NONCE_LEN).ok_or(Error::Damaged)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::Damaged)?;
    let mut text = text.to_vec();
    let n = key(k).open_in_place(nonce, Aad::from(about), &mut text).map_err(|_| Error::Forged)?.len();
    text.truncate(n);
    Ok(text)
}

/// Encrypts with a nonce the caller counts, for a key that is used for one thing only.
pub fn seal_at(k: &[u8; 32], count: u64, about: &[u8], plain: &mut Vec<u8>) {
    key(k).seal_in_place_append_tag(counted(count), Aad::from(about), plain).expect("the text is not that long");
}

pub fn open_at(k: &[u8; 32], count: u64, about: &[u8], sealed: &mut Vec<u8>) -> Result<()> {
    let n = key(k).open_in_place(counted(count), Aad::from(about), sealed).map_err(|_| Error::Forged)?.len();
    sealed.truncate(n);
    Ok(())
}

fn counted(count: u64) -> Nonce {
    let mut n = [0; NONCE_LEN];
    n[4..].copy_from_slice(&count.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

/// A key others can seal things to. Only the private half opens them.
pub struct Box {
    pair: mlkem1024::MlKem1024KeyPair,
}

impl Box {
    pub fn from_seed(seed: [u8; 64]) -> Self {
        Self { pair: mlkem1024::generate_key_pair(seed) }
    }

    pub fn public(&self) -> Vec<u8> {
        self.pair.pk().to_vec()
    }

    pub fn open(&self, about: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        let (c, rest) = sealed.split_at_checked(mlkem1024::MlKem1024Ciphertext::len()).ok_or(Error::Damaged)?;
        let c = mlkem1024::MlKem1024Ciphertext::try_from(c).map_err(|_| Error::Damaged)?;
        let mut shared = mlkem1024::decapsulate(self.pair.private_key(), &c);
        let mut k: [u8; 32] = derive(&shared, c.as_ref(), "warble sealed box");
        shared.zeroize();
        let out = open(&k, about, rest);
        k.zeroize();
        out
    }
}

/// Seals something so that only whoever holds the private half can open it.
pub fn seal_to(public: &[u8], about: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let public = mlkem1024::MlKem1024PublicKey::try_from(public).map_err(|_| Error::Damaged)?;
    if !mlkem1024::validate_public_key(&public) {
        return Err(Error::Damaged);
    }
    let (c, mut shared) = mlkem1024::encapsulate(&public, random());
    let mut k: [u8; 32] = derive(&shared, c.as_ref(), "warble sealed box");
    shared.zeroize();
    let mut out = c.as_ref().to_vec();
    out.extend_from_slice(&seal(&k, about, plain));
    k.zeroize();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens() {
        let k = random();
        let s = seal(&k, b"room", b"hello");
        assert_eq!(open(&k, b"room", &s).as_deref(), Ok(&b"hello"[..]));
        assert_eq!(open(&k, b"moor", &s), Err(Error::Forged));
        assert_eq!(open(&k, b"room", &s[..8]), Err(Error::Damaged));
        let mut b = b"frame".to_vec();
        seal_at(&k, 9, b"", &mut b);
        assert_eq!(open_at(&k, 8, b"", &mut b.clone()), Err(Error::Forged));
        assert_eq!(open_at(&k, 9, b"", &mut b), Ok(()));
        assert_eq!(b, b"frame");
    }

    #[test]
    fn seals_to_a_public_key() {
        let b = Box::from_seed(random());
        let s = seal_to(&b.public(), b"copy", b"my rooms").unwrap();
        assert_eq!(b.open(b"copy", &s).as_deref(), Ok(&b"my rooms"[..]));
        assert!(Box::from_seed(random()).open(b"copy", &s).is_err());
        assert_eq!(seal_to(&[0; 7], b"", b""), Err(Error::Damaged));
    }
}
