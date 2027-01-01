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

use crate::{Error, Hash, Result, derive, pack, random};

const SUITE: CipherSuite = CipherSuite::AesGcm256Sha512;
/// A stream takes a new context after this many frames.
const FRAMES: u64 = 1 << 24;
/// How long the keys from before a change still count, so no word is cut off. When it only lets people in, some may speak
/// with those keys for a while longer, until everyone has the new ones.
const GRACE: Duration = Duration::from_secs(30);
const GRACE_OUT: Duration = Duration::from_secs(4);

pub const LABEL: &str = "SFrame 1.0 Base Key";
/// What a room's group gives for voices between two of its devices.
pub const BETWEEN: &str = "warble voices between two";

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

/// The key for the voice of one device for another one, as long as they don't share the keys of their call. It takes both a
/// secret that only the two ends of their own link know and one that only the room knows in this epoch. The rest of the
/// room lacks the first, and whoever could break the link's encryption lacks the second. For a moment after someone was
/// taken out of the room they still know the second, so then only the first keeps them out.
///
/// The same link in the same epoch gives the same key again, which is fine because each [`Sender`] has a random context.
pub fn between(link: &[u8; 32], (epoch, room): (&Hash, &[u8; 32]), call: &Hash, from: &Hash, to: &Hash) -> Base {
    let about = pack(&(epoch, call, from, to));
    let both = Zeroizing::new([*link, *room].concat());
    Base { epoch: u64::from(epoch.0[0]), key: Zeroizing::new(derive(&both, &about, BETWEEN)) }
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

/// The keys of one epoch, and who was in the call then.
struct Epoch {
    number: u64,
    base: Base,
    at: HashMap<u32, Hash>,
    until: Option<Instant>,
}

/// Decrypts everything the others in a call send.
#[derive(Default)]
pub struct Receiver {
    epochs: Vec<Epoch>,
    /// How many there have been. Two can have the same number in the call when two devices changed the keys at once.
    count: u64,
    /// The key of each stream, with the epoch it belongs to.
    keys: HashMap<u64, (u64, DecryptionKey)>,
}

/// What a frame turned out to be.
#[derive(Debug, Eq, PartialEq)]
pub struct Opened {
    pub from: Hash,
    /// Which of the sender's streams it is, for this run of it.
    pub stream: u64,
    pub count: u64,
    pub frame: Vec<u8>,
}

impl Receiver {
    /// Opens what one other device says under any of these keys. All of them count until there is a new receiver.
    pub fn of(from: Hash, keys: impl IntoIterator<Item = Base>) -> Self {
        let mut r = Self::default();
        for base in keys {
            r.count += 1;
            r.epochs.push(Epoch { number: r.count, base, at: HashMap::from([(0, from)]), until: None });
        }
        r
    }

    /// Takes the keys of a new epoch and who has which place in it. The ones before it count for a few seconds more, which
    /// are fewer if someone was `removed`.
    pub fn rekey(&mut self, base: Base, at: HashMap<u32, Hash>, removed: bool, now: Instant) {
        self.sweep(now);
        let last = now + if removed { GRACE_OUT } else { GRACE };
        for e in &mut self.epochs {
            e.until = Some(e.until.map_or(last, |t| t.min(last)));
        }
        self.count += 1;
        self.epochs.push(Epoch { number: self.count, base, at, until: None });
    }

    /// Someone who had earlier keys was removed, which only turned out after the keys changed. So those don't count for long
    /// any more either.
    pub fn cut(&mut self, is_out: impl Fn(&Hash) -> bool, now: Instant) {
        let last = now + GRACE_OUT;
        for e in &mut self.epochs {
            if e.until.is_some_and(|t| t > last) && e.at.values().any(&is_out) {
                e.until = Some(last);
            }
        }
    }

    fn sweep(&mut self, now: Instant) {
        self.epochs.retain(|e| e.until.is_none_or(|t| t > now));
        let live: Vec<u64> = self.epochs.iter().map(|e| e.number).collect();
        self.keys.retain(|_, (n, _)| live.contains(n));
    }

    pub fn open(&mut self, sealed: &[u8], now: Instant) -> Result<Opened> {
        if self.epochs.iter().any(|e| e.until.is_some_and(|t| t <= now)) {
            self.sweep(now);
        }
        let f = EncryptedFrameView::try_new(sealed).map_err(|_| Error::Damaged)?;
        let (raw, count) = (f.header().key_id(), f.header().counter());
        let id = MlsKeyId::from_key_id(raw, bits());
        let opened = |e: &Epoch, frame: Vec<u8>| {
            let from = *e.at.get(&(id.member_index() as u32)).ok_or(Error::Forged)?;
            Ok(Opened { from, stream: id.context_id(), count, frame })
        };
        if let Some((n, key)) = self.keys.get(&raw) {
            let frame = f.decrypt(key).map_err(|_| Error::Forged)?.payload().to_vec();
            return opened(self.epochs.iter().find(|e| e.number == *n).ok_or(Error::OtherEpoch)?, frame);
        }
        let mut last = Error::OtherEpoch;
        for e in self.epochs.iter().rev().filter(|e| e.base.epoch & 0xff == id.epoch_lsb()) {
            let key = DecryptionKey::derive_from(SUITE, id, e.base.key.as_slice()).map_err(|_| Error::Damaged)?;
            // Whoever sends rubbish under ever new key names must not fill the table.
            let Ok(frame) = f.decrypt(&key) else {
                last = Error::Forged;
                continue;
            };
            let frame = frame.payload().to_vec();
            self.keys.insert(raw, (e.number, key));
            return opened(e, frame);
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(epoch: u64) -> Base {
        Base { epoch, key: Zeroizing::new([epoch as u8; 32]) }
    }

    fn who(n: u8) -> HashMap<u32, Hash> {
        (0..8).map(|i| (i, Hash([n + i as u8; 48]))).collect()
    }

    #[test]
    fn frames_go_through() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(300), 5).unwrap(), Receiver::default());
        r.rekey(base(300), who(0), false, now);
        for n in 0..3 {
            let sealed = s.seal(b"voice").unwrap();
            assert!(sealed.len() <= 5 + 28);
            let o = r.open(&sealed, now).unwrap();
            assert_eq!((o.from, o.count, o.frame.as_slice()), (Hash([5; 48]), n, &b"voice"[..]));
        }
        let mut bad = s.seal(b"voice").unwrap();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(r.open(&bad, now), Err(Error::Forged));
        assert_eq!(r.open(&[], now), Err(Error::Damaged));
    }

    #[test]
    fn old_keys_stop_after_a_few_seconds() {
        let now = Instant::now();
        let after = |s: u64| now + Duration::from_secs(s);
        for (out, last) in [(false, 29), (true, 3)] {
            let (mut s, mut r) = (Sender::new(base(1), 0).unwrap(), Receiver::default());
            r.rekey(base(1), who(0), false, now);
            r.rekey(base(2), who(0), out, now);
            assert!(r.open(&s.seal(b"a").unwrap(), after(last)).is_ok());
            assert_eq!(r.open(&s.seal(b"b").unwrap(), after(last + 2)), Err(Error::OtherEpoch));
            s.rekey(base(2)).unwrap();
            assert!(r.open(&s.seal(b"c").unwrap(), after(last + 2)).is_ok());
        }
        // Once someone is out, whatever they had a key for is over soon, too, however many came in just before.
        let mut before = [1, 2].map(|e| Sender::new(base(e), 0).unwrap());
        let mut r = Receiver::default();
        r.rekey(base(1), who(0), false, now);
        r.rekey(base(2), who(0), false, now);
        r.rekey(base(3), who(0), false, now);
        r.rekey(base(4), who(0), true, after(1));
        r.rekey(base(5), who(0), false, after(2));
        for s in &mut before {
            assert!(r.open(&s.seal(b"a").unwrap(), after(4)).is_ok());
        }
        for s in &mut before {
            assert_eq!(r.open(&s.seal(b"b").unwrap(), after(6)), Err(Error::OtherEpoch));
        }
    }

    /// The new keys can be here before the change of the member list that they are for.
    #[test]
    fn a_removal_that_comes_late_ends_the_old_keys() {
        let now = Instant::now();
        let after = |s: u64| now + Duration::from_secs(s);
        let mut s = [1, 2].map(|e| Sender::new(base(e), 0).unwrap());
        let mut r = Receiver::default();
        r.rekey(base(1), who(0), false, now);
        r.rekey(base(2), who(20), false, now);
        r.rekey(base(3), who(20), false, now);
        r.cut(|d| *d == Hash([1; 48]), after(2));
        r.cut(|d| *d == Hash([1; 48]), after(5));
        assert!(r.open(&s[0].seal(b"a").unwrap(), after(5)).is_ok());
        assert_eq!(r.open(&s[0].seal(b"b").unwrap(), after(7)), Err(Error::OtherEpoch));
        // Nobody was removed who had these.
        assert!(r.open(&s[1].seal(b"c").unwrap(), after(29)).is_ok());
    }

    /// Two devices changed the keys at once, so there are two epochs with the same number for a moment.
    #[test]
    fn each_epoch_knows_who_was_in_it() {
        let now = Instant::now();
        let other = Base { epoch: 1, key: Zeroizing::new([9; 32]) };
        let (mut a, mut b) = (Sender::new(base(1), 2).unwrap(), Sender::new(other.clone(), 2).unwrap());
        let mut r = Receiver::default();
        r.rekey(base(1), who(0), false, now);
        r.rekey(other, who(10), false, now);
        for _ in 0..2 {
            assert_eq!(r.open(&a.seal(b"a").unwrap(), now).unwrap().from, Hash([2; 48]));
            assert_eq!(r.open(&b.seal(b"b").unwrap(), now).unwrap().from, Hash([12; 48]));
        }
        let later = now + Duration::from_secs(31);
        assert!(r.open(&a.seal(b"a").unwrap(), later).is_err());
        assert!(r.open(&b.seal(b"b").unwrap(), later).is_ok());
    }

    #[test]
    fn a_key_between_two_is_for_nothing_else() {
        let [link, room, epoch, call, a, b] = [1, 2, 3, 4, 5, 6];
        let key = |link: u8, (epoch, room): (u8, u8), call: u8, from: u8, to: u8| {
            let h = |n: u8| Hash([n; 48]);
            between(&[link; 32], (&h(epoch), &[room; 32]), &h(call), &h(from), &h(to))
        };
        let right = key(link, (epoch, room), call, a, b);
        assert_eq!(right.key, key(link, (epoch, room), call, a, b).key);
        let others = [
            key(9, (epoch, room), call, a, b),
            key(link, (epoch, 9), call, a, b),
            key(link, (9, room), call, a, b),
            key(link, (epoch, room), 9, a, b),
            key(link, (epoch, room), call, 9, b),
            key(link, (epoch, room), call, a, 9),
            // The other way round.
            key(link, (epoch, room), call, b, a),
        ];
        let now = Instant::now();
        let sealed = Sender::new(right.clone(), 0).unwrap().seal(b"voice").unwrap();
        for k in &others {
            assert!(Receiver::of(Hash([a; 48]), [k.clone()]).open(&sealed, now).is_err());
        }
        let mut r = Receiver::of(Hash([a; 48]), others.into_iter().chain([right.clone()]));
        assert_eq!(r.open(&sealed, now).unwrap().from, Hash([a; 48]));
        // Someone who comes back over the same link has the same key once more, but not for the same frames.
        assert_ne!(Sender::new(right, 0).unwrap().seal(b"voice").unwrap(), sealed);
    }

    #[test]
    fn each_stream_has_its_own_key() {
        let (mut a, mut b) = (Sender::new(base(1), 0).unwrap(), Sender::new(base(1), 0).unwrap());
        assert_ne!(a.seal(b"same").unwrap(), b.seal(b"same").unwrap());
    }
}
