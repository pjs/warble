// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A hash that takes far less time than the usual one. It is only for keys that nobody else can choose, or where two that
//! meet do no harm, because it doesn't stand up to someone who looks for such keys.

use std::hash::{BuildHasherDefault, Hasher};

pub type Map<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<Quick>>;

#[derive(Clone, Copy)]
pub struct Quick(u64);

impl Default for Quick {
    fn default() -> Self {
        Self(0x243F_6A88_85A3_08D3)
    }
}

impl Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(last) ^ (rest.len() as u64) << 56);
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.write_u64(v.into());
    }

    fn write_u16(&mut self, v: u16) {
        self.write_u64(v.into());
    }

    fn write_u32(&mut self, v: u32) {
        self.write_u64(v.into());
    }

    fn write_u64(&mut self, v: u64) {
        // Both halves of the product, so that every bit of what goes in reaches all of what comes out.
        let wide = u128::from(self.0 ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835);
        self.0 = (wide as u64) ^ ((wide >> 64) as u64);
    }

    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::hash::Hash;

    use super::*;

    fn of(what: impl Hash) -> u64 {
        let mut h = Quick::default();
        what.hash(&mut h);
        h.finish()
    }

    #[test]
    fn keys_that_are_nearly_the_same_stay_apart() {
        let mut all: HashSet<u64> = (0..50_000u64).map(of).collect();
        all.extend((0..50_000u32).map(|i| of((7u64, i))));
        all.extend((0..50_000).map(|i| of(format!("message {i}"))));
        assert_eq!(all.len(), 150_000);
        assert_ne!(of("ab\0"), of("ab"));
        let low: HashSet<u64> = (0..4096u64).map(|i| of(i << 40) & 0xFFFF).collect();
        assert!(low.len() > 3700, "{}", low.len());
    }
}
