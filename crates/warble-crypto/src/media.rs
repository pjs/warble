// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Voice and video frames, encrypted with SFrame (RFC 9605) following its MLS profile.
//!
//! Each call has its own encryption group, and the base key comes from that group's exporter. A stream starts with a
//! random 40-bit context, which gives it a key of its own, so a restarted stream never repeats a key and a counter.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use sframe::CipherSuite;
use sframe::frame::{EncryptedFrameView, MediaFrameView, MonotonicCounter};
use sframe::key::{DecryptionKey, EncryptionKey};
use sframe::mls::{MlsKeyId, MlsKeyIdBitRange};
use zeroize::Zeroizing;

use crate::{Error, Result, random};

const SUITE: CipherSuite = CipherSuite::AesGcm256Sha512;
/// A stream takes a new context after this many frames.
const FRAMES: u64 = 1 << 24;
/// How long the keys from before a change still count, so no word is cut off.
const GRACE: Duration = Duration::from_secs(2);

pub const LABEL: &str = "SFrame 1.0 Base Key";

fn bits() -> MlsKeyIdBitRange {
    // 8 bits of the epoch, 16 of the member's index, and the other 40 for the context.
    MlsKeyIdBitRange::new(8, 16)
}

/// The key of one epoch of a call.
#[derive(Clone)]
pub struct Base {
    pub epoch: u64,
    pub key: Zeroizing<[u8; 32]>,
}

/// Encrypts one stream of this device.
pub struct Sender {
    base: Base,
    me: u32,
    key: EncryptionKey,
    count: MonotonicCounter,
    sent: u64,
}

impl Sender {
    pub fn new(base: Base, me: u32) -> Result<Self> {
        let context = u64::from_be_bytes(random()) >> 24;
        let id = MlsKeyId::try_new(context, base.epoch, me, bits()).map_err(|_| Error::Damaged)?;
        let key = EncryptionKey::derive_from(SUITE, id, base.key.as_slice()).map_err(|_| Error::Damaged)?;
        Ok(Self { base, me, key, count: MonotonicCounter::default(), sent: 0 })
    }

    /// Moves on to the keys of a new epoch.
    pub fn rekey(&mut self, base: Base) -> Result<()> {
        *self = Self::new(base, self.me)?;
        Ok(())
    }

    pub fn seal(&mut self, frame: &[u8]) -> Result<Vec<u8>> {
        if self.sent == FRAMES {
            self.rekey(self.base.clone())?;
        }
        self.sent += 1;
        let mut out = Vec::with_capacity(frame.len() + 28);
        let f = MediaFrameView::try_new(&mut self.count, frame).map_err(|_| Error::Damaged)?;
        f.encrypt_into(&self.key, &mut out).map_err(|_| Error::Damaged)?;
        Ok(out)
    }
}

/// Decrypts everything the others in a call send.
#[derive(Default)]
pub struct Receiver {
    epochs: Vec<(Base, Option<Instant>)>,
    keys: HashMap<u64, DecryptionKey>,
}

/// What a frame turned out to be.
#[derive(Debug, Eq, PartialEq)]
pub struct Opened {
    /// The sender's place in the call's group.
    pub from: u32,
    /// Which of the sender's streams it is, for this run of it.
    pub stream: u64,
    pub count: u64,
    pub frame: Vec<u8>,
}

impl Receiver {
    /// Takes the keys of a new epoch. The ones before it count for two seconds more.
    pub fn rekey(&mut self, base: Base, now: Instant) {
        self.sweep(now);
        for (_, until) in &mut self.epochs {
            until.get_or_insert(now + GRACE);
        }
        self.epochs.push((base, None));
    }

    fn sweep(&mut self, now: Instant) {
        self.epochs.retain(|(_, until)| until.is_none_or(|t| t > now));
        let live: Vec<u64> = self.epochs.iter().map(|(b, _)| b.epoch & 0xff).collect();
        self.keys.retain(|id, _| live.contains(&(id & 0xff)));
    }

    pub fn open(&mut self, sealed: &[u8], now: Instant) -> Result<Opened> {
        if self.epochs.iter().any(|(_, until)| until.is_some_and(|t| t <= now)) {
            self.sweep(now);
        }
        let f = EncryptedFrameView::try_new(sealed).map_err(|_| Error::Damaged)?;
        let (raw, count) = (f.header().key_id(), f.header().counter());
        let id = MlsKeyId::from_key_id(raw, bits());
        let known = self.keys.contains_key(&raw);
        if !known {
            let (base, _) =
                self.epochs.iter().rev().find(|(b, _)| b.epoch & 0xff == id.epoch_lsb()).ok_or(Error::OtherEpoch)?;
            let key = DecryptionKey::derive_from(SUITE, id, base.key.as_slice()).map_err(|_| Error::Damaged)?;
            self.keys.insert(raw, key);
        }
        let opened = f.decrypt(&self.keys[&raw]).map_err(|_| Error::Forged);
        // Whoever sends rubbish under ever new key names must not fill the table.
        if opened.is_err() && !known {
            self.keys.remove(&raw);
        }
        let frame = opened?.payload().to_vec();
        Ok(Opened { from: id.member_index() as u32, stream: id.context_id(), count, frame })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(epoch: u64) -> Base {
        Base { epoch, key: Zeroizing::new([epoch as u8; 32]) }
    }

    #[test]
    fn frames_go_through() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(300), 5).unwrap(), Receiver::default());
        r.rekey(base(300), now);
        for n in 0..3 {
            let sealed = s.seal(b"voice").unwrap();
            assert!(sealed.len() <= 5 + 28);
            let o = r.open(&sealed, now).unwrap();
            assert_eq!((o.from, o.count, o.frame.as_slice()), (5, n, &b"voice"[..]));
        }
        let mut bad = s.seal(b"voice").unwrap();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(r.open(&bad, now), Err(Error::Forged));
        assert_eq!(r.open(&[], now), Err(Error::Damaged));
    }

    #[test]
    fn old_keys_stop_after_two_seconds() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(1), 0).unwrap(), Receiver::default());
        r.rekey(base(1), now);
        r.rekey(base(2), now);
        let old = s.seal(b"a").unwrap();
        assert!(r.open(&old, now + Duration::from_secs(1)).is_ok());
        assert_eq!(r.open(&s.seal(b"b").unwrap(), now + Duration::from_secs(3)), Err(Error::OtherEpoch));
        s.rekey(base(2)).unwrap();
        assert!(r.open(&s.seal(b"c").unwrap(), now + Duration::from_secs(3)).is_ok());
    }

    #[test]
    fn each_stream_has_its_own_key() {
        let (mut a, mut b) = (Sender::new(base(1), 0).unwrap(), Sender::new(base(1), 0).unwrap());
        assert_ne!(a.seal(b"same").unwrap(), b.seal(b"same").unwrap());
    }
}
