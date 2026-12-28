// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What two devices prove to each other when a link opens. Every proof covers a value that only this one connection has
//! (the TLS exporter), so it can't be replayed on another.

use aws_lc_rs::{constant_time, hmac};
use zeroize::Zeroizing;

use crate::hybrid::{Key, Public, Signature, Use};
use crate::{Error, Hash, Result, derive, random};

/// Which end of the connection someone is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    /// Opened the connection.
    Caller,
    /// Answered it.
    Answerer,
}

impl Side {
    pub fn other(self) -> Self {
        match self {
            Self::Caller => Self::Answerer,
            Self::Answerer => Self::Caller,
        }
    }

    fn name(self) -> &'static [u8] {
        match self {
            Self::Caller => b"caller",
            Self::Answerer => b"answerer",
        }
    }
}

/// A connection's own value, as TLS exports it.
pub type Exporter = [u8; 32];

fn statement(exporter: &Exporter, side: Side) -> Vec<u8> {
    [exporter.as_slice(), side.name()].concat()
}

/// Signs this connection with the device's key.
pub fn prove(key: &Key, exporter: &Exporter, side: Side) -> Signature {
    key.sign(Use::Link, &statement(exporter, side))
}

/// Checks what the other side sent. `side` is theirs.
pub fn check(public: &Public, exporter: &Exporter, side: Side, s: &Signature) -> Result<()> {
    public.check(Use::Link, &statement(exporter, side), s)
}

/// Linking a device to a person's others.
///
/// Both devices know the secret from the code. Each locks in a random value before it sees the other's, and the new one
/// shows six digits worked out from both values and this connection. Someone who saw the code and connected first gets
/// other digits, whatever they try.
pub struct Linking {
    key: hmac::Key,
    secret: Zeroizing<[u8; 32]>,
    exporter: Exporter,
    side: Side,
    mine: [u8; 32],
}

impl Linking {
    pub fn new(secret: [u8; 32], exporter: Exporter, side: Side) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA512, &secret);
        Self { key, secret: Zeroizing::new(secret), exporter, side, mine: random() }
    }

    fn mac(&self, side: Side, locked: &Hash) -> Vec<u8> {
        let mut c = hmac::Context::with_key(&self.key);
        c.update(b"warble 1 linking");
        c.update(&statement(&self.exporter, side));
        c.update(&locked.0);
        c.sign().as_ref().to_vec()
    }

    fn lock_in(value: &[u8; 32], side: Side) -> Hash {
        Hash::of("warble linking value", &[side.name(), value])
    }

    /// The first message: proof of knowing the secret, and the random value locked in.
    pub fn hello(&self) -> (Hash, Vec<u8>) {
        let locked = Self::lock_in(&self.mine, self.side);
        let mac = self.mac(self.side, &locked);
        (locked, mac)
    }

    /// Checks the other side's first message. Only then may [`Linking::reveal`] be sent.
    pub fn check_hello(&self, locked: &Hash, mac: &[u8]) -> Result<()> {
        constant_time::verify_slices_are_equal(&self.mac(self.side.other(), locked), mac).map_err(|_| Error::Forged)
    }

    pub fn reveal(&self) -> [u8; 32] {
        self.mine
    }

    /// Takes the other side's value and gives the six digits and the key the identity travels under.
    pub fn finish(self, locked: &Hash, theirs: &[u8; 32]) -> Result<(String, [u8; 32])> {
        if Self::lock_in(theirs, self.side.other()) != *locked {
            return Err(Error::Forged);
        }
        let (a, b) = match self.side {
            Side::Caller => (&self.mine, theirs),
            Side::Answerer => (theirs, &self.mine),
        };
        let salt = [a.as_slice(), b.as_slice(), self.exporter.as_slice()].concat();
        let n: [u8; 8] = derive(self.secret.as_slice(), &salt, "warble linking digits");
        let digits = format!("{:06}", u64::from_be_bytes(n) % 1_000_000);
        Ok((digits, derive(self.secret.as_slice(), &salt, "warble linking key")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hybrid::Seed;

    #[test]
    fn a_proof_counts_for_one_side_of_one_link() {
        let k = Key::from_seed(&Seed::new());
        let s = prove(&k, &[1; 32], Side::Caller);
        assert_eq!(check(k.public(), &[1; 32], Side::Caller, &s), Ok(()));
        assert!(check(k.public(), &[1; 32], Side::Answerer, &s).is_err());
        assert!(check(k.public(), &[2; 32], Side::Caller, &s).is_err());
    }

    #[test]
    fn linking_agrees_on_digits() {
        let a = Linking::new([7; 32], [1; 32], Side::Answerer);
        let b = Linking::new([7; 32], [1; 32], Side::Caller);
        let ((la, ma), (lb, mb)) = (a.hello(), b.hello());
        a.check_hello(&lb, &mb).unwrap();
        b.check_hello(&la, &ma).unwrap();
        assert!(a.check_hello(&la, &ma).is_err(), "my own proof sent back to me");
        let (ra, rb) = (a.reveal(), b.reveal());
        let (da, ka) = a.finish(&lb, &rb).unwrap();
        let (db, kb) = b.finish(&la, &ra).unwrap();
        assert_eq!((da.len(), &da, ka), (6, &db, kb));
    }

    #[test]
    fn linking_notices_a_changed_value() {
        let a = Linking::new([7; 32], [1; 32], Side::Answerer);
        let b = Linking::new([7; 32], [1; 32], Side::Caller);
        let (lb, _) = b.hello();
        assert_eq!(a.finish(&lb, &[0; 32]).err(), Some(Error::Forged));
        let other = Linking::new([8; 32], [1; 32], Side::Caller);
        let (l, m) = other.hello();
        assert_eq!(b.check_hello(&l, &m), Err(Error::Forged));
    }
}
