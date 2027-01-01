// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The numbers people read to each other: the room code, safety numbers, and the six digits that link a device.

use aws_lc_rs::digest;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{Error, Hash, Result, derive, random};

/// Groups of five digits from a hash. Hashing many times makes it dear to search for a near match, as Signal does.
fn digits(label: &str, data: &[u8], groups: usize) -> String {
    let mut h = Hash::of(label, &[data]).0.to_vec();
    for _ in 0..5200 {
        let mut c = digest::Context::new(&digest::SHA512);
        c.update(&h);
        c.update(data);
        h = c.finish().as_ref().to_vec();
    }
    let groups: Vec<String> = h
        .as_chunks::<5>()
        .0
        .iter()
        .take(groups)
        .map(|c| format!("{:05}", c.iter().fold(0u64, |n, b| n << 8 | u64::from(*b)) % 100_000))
        .collect();
    groups.join(" ")
}

/// The 30 digits everyone in a room sees alike, from the group's epoch authenticator.
pub fn room_code(authenticator: &[u8]) -> String {
    digits("warble room code", authenticator, 6)
}

/// The 60 digits two people compare. Each person has a half of their own, and the lower one goes first, so both see the
/// same number.
pub fn safety_number(a: &Hash, b: &Hash) -> String {
    let (a, b) = (digits("warble safety number", &a.0, 6), digits("warble safety number", &b.0, 6));
    if a <= b { format!("{a} {b}") } else { format!("{b} {a}") }
}

/// The letters and digits of a bot's code. None of them is easily taken for another.
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// What a link code holds: 128 bits as 12 words, or 256 bits in a QR code.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct LinkSecret(Vec<u8>);

impl LinkSecret {
    /// For a QR code.
    pub fn long() -> Self {
        Self(random::<32>().to_vec())
    }

    /// For typing. Each of the 12 words adds 11 bits. The last four check the others, so that most wrong words are found
    /// before anyone looks for the other device.
    pub fn short() -> Self {
        let b: [u8; 16] = random();
        Self([&b[..], &[Self::check(&b)]].concat())
    }

    fn check(b: &[u8]) -> u8 {
        Hash::of("warble link words", &[b]).0[0] & 0xf0
    }

    pub fn words(&self) -> Vec<&'static str> {
        let list = crate::identity::word_list();
        let bit = |n: usize| self.0.get(n / 8).is_some_and(|b| b >> (7 - n % 8) & 1 == 1);
        let word = |w: usize| (0..11).fold(0, |n, i| n << 1 | usize::from(bit(w * 11 + i)));
        (0..self.0.len() * 8 / 11).map(|w| list[word(w)]).collect()
    }

    pub fn from_words(text: &str) -> Result<Self> {
        let list = crate::identity::word_list();
        let mut out = [0u8; 17];
        let mut n = 0;
        for w in text.split_whitespace() {
            let i = list.binary_search(&w.to_lowercase().as_str()).map_err(|_| Error::Words)?;
            for b in (0..11).rev() {
                if n >= 132 {
                    return Err(Error::Words);
                }
                out[n / 8] |= ((i >> b & 1) as u8) << (7 - n % 8);
                n += 1;
            }
        }
        let right = n == 132 && out[16] == Self::check(&out[..16]);
        if right { Ok(Self(out.to_vec())) } else { Err(Error::Words) }
    }

    /// For a bot on another computer, which may have nothing but a line to type in: a code such as `K7QM-4TXR-9WBN`. It
    /// has only 60 bits, so trying one takes as much work as trying a passphrase.
    pub fn typed() -> Result<(Self, String)> {
        let r: [u8; 12] = random();
        let c: Vec<u8> = r.iter().map(|b| LETTERS[usize::from(b % 32)]).collect();
        let code = c.chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-");
        Ok((Self::from_code(&code)?, code))
    }

    /// The letters of such a code, if it is one. Spaces and small letters are fine, and look-alikes are put right.
    fn letters(text: &str) -> Option<String> {
        let c: String = text
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                c => c,
            })
            .collect();
        (c.len() == 12 && c.bytes().all(|b| LETTERS.contains(&b))).then_some(c)
    }

    pub fn is_code(text: &str) -> bool {
        Self::letters(text).is_some()
    }

    pub fn from_code(text: &str) -> Result<Self> {
        let c = Self::letters(text).ok_or(Error::Words)?;
        // Everyone who has the code has to get the same secret, and there is nothing else to tell apart.
        let k = crate::vault::stretch(&c, b"warble bot code warble bot code ", crate::vault::Cost::STANDARD)?;
        Ok(Self(k.to_vec()))
    }

    pub fn from_bytes(b: &[u8]) -> Self {
        Self(b.to_vec())
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// The seed of the one-off address both devices meet at.
    pub fn address(&self) -> [u8; 32] {
        derive(&self.0, b"", "warble link address")
    }

    /// What both devices have to know to find each other, besides that address.
    pub fn word(&self) -> [u8; 32] {
        derive(&self.0, b"", "warble link word")
    }

    pub fn key(&self) -> [u8; 32] {
        derive(&self.0, b"", "warble link key")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_look_right() {
        let code = room_code(b"epoch");
        assert_eq!(code.len(), 35);
        assert!(code.split(' ').all(|g| g.len() == 5 && g.bytes().all(|b| b.is_ascii_digit())));
        assert_ne!(code, room_code(b"other epoch"));
        let (a, b) = (Hash([1; 48]), Hash([2; 48]));
        assert_eq!(safety_number(&a, &b), safety_number(&b, &a));
        assert_eq!(safety_number(&a, &b).split(' ').count(), 12);
    }

    #[test]
    fn link_words_go_both_ways() {
        let mut missed = 0;
        for i in 0..200 {
            let s = LinkSecret::short();
            let mut words = s.words();
            assert_eq!(words.len(), 12);
            assert_eq!(LinkSecret::from_words(&words.join(" ")).unwrap().0, s.0);
            let other = LinkSecret::short().words()[0];
            let was = std::mem::replace(&mut words[i % 12], other);
            missed += usize::from(was != other && LinkSecret::from_words(&words.join(" ")).is_ok());
        }
        assert!(missed < 40, "{missed} of 200 wrong words weren't found");
        assert!(LinkSecret::from_words("abandon ability").is_err());
        assert!(LinkSecret::from_words(&["abandon"; 13].join(" ")).is_err());
        assert!(LinkSecret::from_words(&["warble"; 12].join(" ")).is_err());
    }

    #[test]
    fn a_code_to_type() {
        let (s, code) = LinkSecret::typed().unwrap();
        assert_eq!(code.len(), 14);
        assert!(LinkSecret::is_code(&code));
        assert_eq!(LinkSecret::from_code(&code.to_lowercase().replace('-', " ")).unwrap().0, s.0);
        assert!(LinkSecret::is_code("K7QM-4TXR-9WBN") && LinkSecret::is_code("O7qm4txr9wbL"));
        assert!(!LinkSecret::is_code("K7QM-4TXR-9WB") && !LinkSecret::is_code("K7QM-4TXR-9WBU"));
    }
}
