// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Files, encrypted in pieces of 1 MiB with a random key per file.
//!
//! Each piece carries its number and whether it is the last, so none can be moved, repeated or cut off. The nonce is
//! that same number, which is safe because every file has a key of its own.

use std::io::{self, Read, Write};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

use crate::{Error, Result, random};

pub const PIECE: usize = 1024 * 1024;
const TAG: usize = 16;
/// The size of a piece once it is encrypted.
pub const SEALED_PIECE: usize = PIECE + TAG;

pub fn new_key() -> [u8; 32] {
    random()
}

/// How long a file of this size is once it is encrypted. An empty file still has one piece.
pub fn sealed_size(plain: u64) -> u64 {
    plain + plain.div_ceil(PIECE as u64).max(1) * TAG as u64
}

pub fn plain_size(sealed: u64) -> Option<u64> {
    let n = sealed.div_ceil(SEALED_PIECE as u64).max(1);
    sealed.checked_sub(n * TAG as u64)
}

fn nonce(n: u64, last: bool) -> Nonce {
    let mut b = [0; 12];
    b[0] = u8::from(last);
    b[4..].copy_from_slice(&n.to_be_bytes());
    Nonce::assume_unique_for_key(b)
}

/// Encrypts and decrypts the pieces of one file.
pub struct Pieces(LessSafeKey);

impl Pieces {
    pub fn new(key: &[u8; 32]) -> Self {
        Self(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("the key has the right length")))
    }

    pub fn seal(&self, n: u64, last: bool, piece: &mut Vec<u8>) {
        self.0.seal_in_place_append_tag(nonce(n, last), Aad::empty(), piece).expect("a piece is short");
    }

    pub fn open(&self, n: u64, last: bool, piece: &mut Vec<u8>) -> Result<()> {
        let len = self.0.open_in_place(nonce(n, last), Aad::empty(), piece).map_err(|_| Error::Forged)?.len();
        piece.truncate(len);
        Ok(())
    }
}

fn fill(from: &mut impl Read, buf: &mut Vec<u8>, size: usize) -> io::Result<()> {
    buf.clear();
    from.by_ref().take(size as u64).read_to_end(buf)?;
    Ok(())
}

/// Reads `size` bytes in pieces and hands over each with its number and whether it is the last.
fn pieces(
    from: &mut impl Read,
    size: usize,
    mut each: impl FnMut(u64, bool, &mut Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let (mut now, mut next) = (Vec::with_capacity(SEALED_PIECE), Vec::with_capacity(SEALED_PIECE));
    fill(from, &mut now, size)?;
    for n in 0.. {
        fill(from, &mut next, size)?;
        each(n, next.is_empty(), &mut now)?;
        if next.is_empty() {
            break;
        }
        std::mem::swap(&mut now, &mut next);
    }
    Ok(())
}

pub fn seal(key: &[u8; 32], mut from: impl Read, mut to: impl Write) -> io::Result<()> {
    let k = Pieces::new(key);
    pieces(&mut from, PIECE, |n, last, p| {
        k.seal(n, last, p);
        to.write_all(p)
    })
}

pub fn open(key: &[u8; 32], mut from: impl Read, mut to: impl Write) -> io::Result<()> {
    let k = Pieces::new(key);
    pieces(&mut from, SEALED_PIECE, |n, last, p| {
        k.open(n, last, p).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        to.write_all(p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there_and_back(size: usize) {
        let plain: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let key = new_key();
        let (mut sealed, mut out) = (vec![], vec![]);
        seal(&key, plain.as_slice(), &mut sealed).unwrap();
        assert_eq!(sealed.len() as u64, sealed_size(size as u64));
        assert_eq!(plain_size(sealed.len() as u64), Some(size as u64));
        open(&key, sealed.as_slice(), &mut out).unwrap();
        assert!(out == plain);
    }

    #[test]
    fn every_size_comes_back() {
        for n in [0, 1, PIECE - 1, PIECE, PIECE + 1, PIECE * 2, PIECE * 2 + 77] {
            there_and_back(n);
        }
    }

    #[test]
    fn pieces_cannot_be_moved_or_cut() {
        let key = new_key();
        let mut sealed = vec![];
        seal(&key, vec![5u8; PIECE * 2 + 9].as_slice(), &mut sealed).unwrap();
        let bad = |b: &[u8]| open(&key, b, io::sink()).is_err();
        assert!(bad(&sealed[..SEALED_PIECE * 2]));
        assert!(bad(&sealed[SEALED_PIECE..]));
        let mut swapped = sealed.clone();
        swapped[..SEALED_PIECE * 2].rotate_left(SEALED_PIECE);
        assert!(bad(&swapped));
    }
}
