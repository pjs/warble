// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Locking things behind a passphrase with Argon2id (RFC 9106).

use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Result, random, seal};

/// How much work it takes to try a passphrase. It is saved beside what it locks, so it can grow later.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    /// Memory in KiB.
    pub memory: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl Cost {
    /// About a second on an ordinary PC, and never less than this for a passphrase someone chose.
    pub const STANDARD: Self = Self { memory: 256 * 1024, passes: 3, lanes: 4 };
    /// A file that asks for more than this is refused, so it can't freeze the PC.
    const MOST: Self = Self { memory: 2 * 1024 * 1024, passes: 16, lanes: 16 };
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Locked {
    cost: Cost,
    #[serde(with = "crate::bytes")]
    salt: [u8; 32],
    sealed: Vec<u8>,
}

/// The key a passphrase makes.
pub fn stretch(passphrase: &str, salt: &[u8; 32], cost: Cost) -> Result<Zeroizing<[u8; 32]>> {
    let most = Cost::MOST;
    if cost.memory > most.memory || cost.passes > most.passes || cost.lanes > most.lanes {
        return Err(Error::Damaged);
    }
    let params = Params::new(cost.memory, cost.passes, cost.lanes, Some(32)).map_err(|_| Error::Damaged)?;
    let mut out = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, out.as_mut())
        .map_err(|_| Error::Damaged)?;
    Ok(out)
}

pub fn lock(passphrase: &str, about: &[u8], secret: &[u8], cost: Cost) -> Result<Locked> {
    let salt = random();
    let k = stretch(passphrase, &salt, cost)?;
    Ok(Locked { cost, salt, sealed: seal::seal(&k, about, secret) })
}

/// Opens it again. A wrong passphrase is [`Error::Forged`].
pub fn unlock(passphrase: &str, about: &[u8], locked: &Locked) -> Result<Zeroizing<Vec<u8>>> {
    let k = stretch(passphrase, &locked.salt, locked.cost)?;
    seal::open(&k, about, &locked.sealed).map(Zeroizing::new)
}

/// A passphrase worth suggesting: six words from the recovery code's list, 66 bits.
pub fn suggestion() -> String {
    let list = crate::identity::word_list();
    let mut r: [u8; 12] = random();
    let words: Vec<_> =
        r.as_chunks::<2>().0.iter().map(|b| list[usize::from(u16::from_be_bytes([b[0], b[1]])) % list.len()]).collect();
    r.zeroize();
    words.join(" ")
}

/// Whether a passphrase is too easy to guess. It counts how many different characters there are and how long it is, and
/// knows the usual bad ones.
pub fn weak(p: &str) -> bool {
    const COMMON: [&str; 12] = [
        "password", "passwort", "123456", "qwerty", "letmein", "iloveyou", "warble", "abc123", "admin", "welcome",
        "dragon", "monkey",
    ];
    let low = p.to_lowercase();
    let rest = COMMON.iter().fold(low, |s, w| s.replace(w, ""));
    let mut seen: Vec<char> = rest.chars().collect();
    seen.sort_unstable();
    seen.dedup();
    rest.chars().count() < 10 || seen.len() < 6
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Cost = Cost { memory: 64, passes: 1, lanes: 1 };

    #[test]
    fn only_the_right_passphrase_opens_it() {
        let l = lock("correct horse battery", b"identity", b"secret", QUICK).unwrap();
        assert_eq!(unlock("correct horse battery", b"identity", &l).unwrap().as_slice(), b"secret");
        assert_eq!(unlock("correct horse", b"identity", &l).err(), Some(Error::Forged));
        let greedy = Locked { cost: Cost { memory: u32::MAX, ..QUICK }, ..l };
        assert_eq!(unlock("correct horse battery", b"identity", &greedy).err(), Some(Error::Damaged));
    }

    #[test]
    fn weak_passphrases_are_noticed() {
        assert!(weak("password123") && weak("short") && weak("aaaaaaaaaaaaaaaa"));
        assert!(!weak(&suggestion()) && !weak("my cat sleeps all day"));
        assert_eq!(suggestion().split(' ').count(), 6);
    }

    #[test]
    fn matches_the_rfc() {
        // RFC 9106, section 5.3.
        let params = argon2::ParamsBuilder::new()
            .m_cost(32)
            .t_cost(3)
            .p_cost(4)
            .data(argon2::AssociatedData::new(&[4; 12]).unwrap())
            .build()
            .unwrap();
        let a = Argon2::new_with_secret(&[3; 8], Algorithm::Argon2id, Version::V0x13, params).unwrap();
        let mut out = [0; 32];
        a.hash_password_into(&[1; 32], &[2; 16], &mut out).unwrap();
        assert_eq!(crate::hex(&out), "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659");
    }
}
