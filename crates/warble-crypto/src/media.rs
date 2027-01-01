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

/// How far behind the newest frame of a stream a late one may still arrive, counted in frames. One sender counts
/// all its levels and padded copies together, so a loud stream reaches several hundred frames a second; this window
/// is wide enough to hold more than a second of the fastest stream, so a frame sent again after loss or coming by a
/// slower path through a host is still let in. A whole picture usually spans many such frames.
const WINDOW: u64 = 1024;
const WORDS: usize = (WINDOW / 64) as usize;

/// How many streams are remembered at once. Each device in a call has a few that go on.
const STREAMS: usize = 4096;

/// Which frames of one stream have already played, so none plays twice. It keeps the highest count seen and a
/// bitmap of the `WINDOW` counts just below it. A count already in it, or further back than the window, is old and
/// is turned away; jumping back in time therefore never makes old speech or an old picture play again. A restarted
/// stream and a new epoch each get their own key, and so their own fresh record, so coming back after a pause works.
#[derive(Clone)]
struct Seen {
    top: u64,
    below: [u64; WORDS],
}

impl Seen {
    fn new(count: u64) -> Self {
        Self { top: count, below: [0; WORDS] }
    }

    /// Whether the count `back` frames below the top is already marked. `back` is in `1..=WINDOW`.
    fn has(&self, back: u64) -> bool {
        let i = (back - 1) as usize;
        self.below[i / 64] & (1 << (i % 64)) != 0
    }

    /// Marks the count `back` frames below the top. `back` is in `1..=WINDOW`.
    fn set(&mut self, back: u64) {
        let i = (back - 1) as usize;
        self.below[i / 64] |= 1 << (i % 64);
    }

    /// Slides the whole bitmap up by `step`, so the old top lands `step` below the new one.
    fn slide(&mut self, step: u64) {
        // A jump of exactly WINDOW lands the old top at `back == WINDOW`, which is still inside the window, so it must be
        // marked. Only a jump past WINDOW leaves the old top too far back to keep (and `set(step)` would be out of range).
        if step > WINDOW {
            self.below = [0; WORDS];
            return;
        }
        let (words, bits) = ((step / 64) as usize, (step % 64) as usize);
        if words > 0 {
            for i in (0..WORDS).rev() {
                self.below[i] = if i >= words { self.below[i - words] } else { 0 };
            }
        }
        if bits > 0 {
            for i in (0..WORDS).rev() {
                let lo = if i >= 1 { self.below[i - 1] >> (64 - bits) } else { 0 };
                self.below[i] = (self.below[i] << bits) | lo;
            }
        }
        self.set(step); // the old top is now `step` below the new one
    }

    /// Whether `count` was here before, or is older than the window. Notes nothing.
    fn knows(&self, count: u64) -> bool {
        let back = self.top.saturating_sub(count);
        count <= self.top && (back == 0 || back > WINDOW || self.has(back))
    }

    /// Notes that `count` arrived and says whether it may play: not seen before, and not older than the window.
    fn fresh(&mut self, count: u64) -> bool {
        if count > self.top {
            self.slide(count - self.top);
            self.top = count;
            true
        } else if count == self.top {
            false
        } else {
            let back = self.top - count;
            if back > WINDOW || self.has(back) {
                return false;
            }
            self.set(back);
            true
        }
    }
}

/// Decrypts everything the others in a call send.
#[derive(Default)]
pub struct Receiver {
    epochs: Vec<Epoch>,
    /// How many there have been. Two can have the same number in the call when two devices changed the keys at once.
    count: u64,
    /// The key of each stream, with the epoch it belongs to and when it was last used.
    keys: HashMap<u64, (u64, DecryptionKey, u64)>,
    /// How many frames were opened, which is the clock for that.
    opened: u64,
    /// Which frames of each stream have already played. Kept apart from opening, which only reads a frame and may be
    /// done more than once for the same sealed bytes when a host works out whom to pass them on to.
    seen: HashMap<u64, Seen>,
    /// Which frames of each stream have already been passed on to each receiver. Separate from `seen` (which is about
    /// playing here), and per receiver, so the same piece still reaches every viewer once while a repeat to the same
    /// receiver is dropped. Keyed by (key_id, receiver).
    passed: HashMap<(u64, u64), Seen>,
}

/// What a frame turned out to be.
#[derive(Debug, Eq, PartialEq)]
pub struct Opened {
    pub from: Hash,
    /// Which of the sender's streams it is, for this run of it.
    pub stream: u64,
    pub count: u64,
    pub frame: Vec<u8>,
    /// The full key name the frame came under, for telling the play record which stream it belongs to.
    pub key_id: u64,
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
        self.keys.retain(|_, (n, ..)| live.contains(n));
        self.seen.retain(|raw, _| self.keys.contains_key(raw));
        self.passed.retain(|(raw, _), _| self.keys.contains_key(raw));
    }

    /// Notes that the frame `count` of the stream named `key_id` is about to play, and says whether it may: a frame
    /// already played, or older than the window, is turned away. Opening a frame never touches this, so a host may
    /// open the same sealed bytes many times to route them; only the one device that plays a frame calls this.
    pub fn fresh(&mut self, key_id: u64, count: u64) -> bool {
        match self.seen.get_mut(&key_id) {
            Some(s) => s.fresh(count),
            None => {
                self.seen.insert(key_id, Seen::new(count));
                true
            }
        }
    }

    /// Whether frame `count` of stream `key_id` was passed on to receiver `to` before, or is older than the window.
    /// Notes nothing, so that a frame that isn't passed on after all doesn't count as one that was.
    pub fn was_passed(&self, key_id: u64, count: u64, to: u64) -> bool {
        self.passed.get(&(key_id, to)).is_some_and(|s| s.knows(count))
    }

    /// Notes that frame `count` of stream `key_id` is passed on to receiver `to`, and says whether it is
    /// new to that receiver. A repeat already relayed to them, or one older than the window, returns false, so a member
    /// can't make a relay forward the same piece over and over. Like `fresh`, but per receiver, so the piece still
    /// reaches every viewer once.
    pub fn passed(&mut self, key_id: u64, count: u64, to: u64) -> bool {
        match self.passed.get_mut(&(key_id, to)) {
            Some(s) => s.fresh(count),
            None => {
                self.passed.insert((key_id, to), Seen::new(count));
                true
            }
        }
    }

    /// Lets go of the streams that weren't used for longest once there are too many. Anyone in the call can begin as many
    /// as they like, but hardly has more than a few that go on.
    fn make_room(&mut self) {
        if self.keys.len() < STREAMS {
            return;
        }
        let mut used: Vec<u64> = self.keys.values().map(|k| k.2).collect();
        used.sort_unstable();
        let least = used[STREAMS / 4];
        self.keys.retain(|_, k| k.2 > least);
        self.seen.retain(|raw, _| self.keys.contains_key(raw));
        self.passed.retain(|(raw, _), _| self.keys.contains_key(raw));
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
            Ok(Opened { from, stream: id.context_id(), count, frame, key_id: raw })
        };
        self.opened += 1;
        if let Some((n, key, used)) = self.keys.get_mut(&raw) {
            let frame = f.decrypt(&*key).map_err(|_| Error::Forged)?.payload().to_vec();
            *used = self.opened;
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
            let o = opened(e, frame.payload().to_vec());
            let number = e.number;
            self.make_room();
            self.keys.insert(raw, (number, key, self.opened));
            return o;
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

    /// 762: a piece is passed on to each receiver once, but a repeat to the same receiver is refused, so a member
    /// can't make a relay forward the same piece over and over. Passing on never touches playing here.
    #[test]
    fn a_repeat_is_passed_on_once_per_receiver() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(1), 0).unwrap(), Receiver::default());
        r.rekey(base(1), who(0), false, now);
        let o = r.open(&s.seal(b"pic").unwrap(), now).unwrap();
        let (a, b) = (0xAAu64, 0xBBu64); // two receivers
        assert!(r.passed(o.key_id, o.count, a) && r.passed(o.key_id, o.count, b), "it reaches each one once");
        assert!(!r.passed(o.key_id, o.count, a) && !r.passed(o.key_id, o.count, b), "a repeat to either is refused");
        let o2 = r.open(&s.seal(b"pic2").unwrap(), now).unwrap();
        assert!(r.passed(o2.key_id, o2.count, a), "a different frame still goes on");
        assert!(r.fresh(o.key_id, o.count), "passing on doesn't consume the play record");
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

    /// Opens a frame and then asks whether it may play, the way a device that plays it does.
    fn play(r: &mut Receiver, sealed: &[u8], now: Instant) -> bool {
        let o = r.open(sealed, now).unwrap();
        r.fresh(o.key_id, o.count)
    }

    #[test]
    fn old_speech_never_plays_again() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(300), 5).unwrap(), Receiver::default());
        r.rekey(base(300), who(0), false, now);
        // Someone on the way keeps copies of the sealed frames.
        let kept: Vec<Vec<u8>> = (0..5).map(|_| s.seal(b"voice").unwrap()).collect();
        for sealed in &kept {
            assert!(play(&mut r, sealed, now));
        }
        // Opening one again must still work (a host does, to route it), but playing it back is turned away.
        for sealed in &kept {
            assert!(r.open(sealed, now).is_ok(), "opening for routing must keep working");
            assert!(!play(&mut r, sealed, now));
            assert!(!play(&mut r, sealed, now + Duration::from_secs(600)));
        }
        // A frame that is only a little behind and was never heard still gets in, but only once.
        let late: Vec<Vec<u8>> = (0..3).map(|_| s.seal(b"late").unwrap()).collect();
        assert!(play(&mut r, &late[2], now));
        assert!(play(&mut r, &late[0], now));
        assert!(!play(&mut r, &late[0], now));
        // A restart of the sender (a new stream) and a new epoch each start afresh, so those still work.
        s.rekey(base(300)).unwrap();
        assert!(play(&mut r, &s.seal(b"again").unwrap(), now));
    }

    #[test]
    fn a_host_may_open_a_piece_again_to_route_it() {
        // 753: a host opens the same sealed piece once for each batch of viewers it passes it on to. Opening must
        // always say whose it is, even when the piece was opened before, so those later viewers are not cut off.
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(9), 3).unwrap(), Receiver::default());
        r.rekey(base(9), who(0), false, now);
        let sealed = s.seal(b"hi").unwrap();
        for _ in 0..200 {
            assert_eq!(r.open(&sealed, now).unwrap().from, Hash([3; 48]), "a repeated open must still name the sender");
        }
        // The device that actually plays it still hears it once and no more.
        assert!(play(&mut r, &sealed, now));
        assert!(!play(&mut r, &sealed, now));
    }

    #[test]
    fn a_late_key_picture_is_not_refused() {
        // 754: a key picture on its own QUIC stream can arrive well after many small frames that overtook it. With a
        // wide enough window it still plays.
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(11), 1).unwrap(), Receiver::default());
        r.rekey(base(11), who(0), false, now);
        let key_picture = s.seal(b"key").unwrap();
        for _ in 0..200 {
            assert!(play(&mut r, &s.seal(b"small").unwrap(), now));
        }
        assert!(play(&mut r, &key_picture, now), "a key picture 200 frames behind was wrongly refused");
    }

    #[test]
    fn reordering_within_the_window_loses_nothing_and_a_refusal_is_its_own() {
        let now = Instant::now();
        let make = |n: u32| {
            let (mut s, mut r) = (Sender::new(base(7), 0).unwrap(), Receiver::default());
            r.rekey(base(7), who(0), false, now);
            let frames: Vec<Vec<u8>> = (0..n).map(|_| s.seal(b"v").unwrap()).collect();
            (frames, r)
        };
        // Frames shuffled within the window all still get through: the first 60 arrive newest-first, the rest in order.
        let (frames, mut r) = make(100);
        for i in (0..60).rev() {
            assert!(play(&mut r, &frames[i], now), "an in-window reordered frame was dropped at {i}");
        }
        for frame in &frames[60..] {
            assert!(play(&mut r, frame, now));
        }
        // Turning one frame away never costs another: a frame past the window is refused, but newer and in-window
        // ones on either side of it still play.
        let (frames, mut r) = make(1200);
        assert!(play(&mut r, &frames[1100], now));
        assert!(!play(&mut r, &frames[0], now)); // more than WINDOW behind the top: too old
        assert!(play(&mut r, &frames[1101], now));
        assert!(play(&mut r, &frames[1099], now));
    }

    #[test]
    fn a_frame_plays_once_within_the_window() {
        let mut seen = Seen::new(5000);
        assert!(!seen.fresh(5000)); // the top itself has already played
        assert!(seen.fresh(5001)); // the next one
        assert!(!seen.fresh(5001)); // never twice
        assert!(seen.fresh(4500)); // 501 behind, within the window and not yet heard: let in
        assert!(!seen.fresh(4500)); // but only once
        assert!(!seen.fresh(3000)); // more than WINDOW (1024) behind the top: turned away
        assert!(seen.fresh(4000)); // 1001 behind is still within the window
        assert!(seen.fresh(100_000)); // a big jump forward, e.g. back from a pause
        assert!(!seen.fresh(5001)); // everything from before the jump is now too old
    }

    /// 787: a jump of exactly WINDOW lands the old top at `back == WINDOW`, still inside the window, so it must not be
    /// able to play a second time. A jump one further puts it out of the window (and must not panic).
    #[test]
    fn a_jump_of_exactly_the_window_keeps_the_old_top() {
        let mut seen = Seen::new(5000);
        assert!(seen.fresh(5000 + WINDOW));
        assert!(!seen.fresh(5000), "the old top is exactly WINDOW back, still in the window, and must not replay");

        let mut seen = Seen::new(5000);
        assert!(seen.fresh(5000 + WINDOW + 1));
        assert!(!seen.fresh(5000)); // now past the window
    }

    /// 787: `Seen` agrees with a plain set of what is still within the window, across 900,000 random jumps. The bug it
    /// guards (an early `step >= WINDOW`) showed up only at a distance of exactly 1,024.
    #[test]
    fn seen_matches_a_plain_set_over_many_steps() {
        use std::collections::HashSet;
        let mut seen = Seen::new(0);
        let mut played: HashSet<u64> = HashSet::from([0]);
        let mut top = 0u64;
        let mut x = 0x2545_F491_4F6C_DD1Du64; // xorshift64, deterministic
        for _ in 0..900_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let delta = (x % (WINDOW + 8)) as i64 - (WINDOW as i64 / 2 + 4);
            let count = (top as i64 + delta).max(0) as u64;
            let fresh_plain = if count > top {
                true
            } else if count == top {
                false
            } else {
                top - count <= WINDOW && !played.contains(&count)
            };
            assert_eq!(seen.fresh(count), fresh_plain, "count {count}, top {top}");
            if fresh_plain {
                played.insert(count);
            }
            top = top.max(count);
        }
    }

    /// Someone who was without a network for a moment or for minutes, or who starts over, is no repeat.
    #[test]
    fn whoever_comes_back_is_heard_at_once() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(1), 0).unwrap(), Receiver::default());
        r.rekey(base(1), who(0), false, now);
        assert!(play(&mut r, &s.seal(b"a").unwrap(), now));
        // They talk on, and nothing of it gets here.
        for lost in [1, 500, WINDOW - 1, WINDOW, WINDOW + 1, 30_000] {
            (0..lost).for_each(|_| drop(s.seal(b"lost").unwrap()));
            assert!(play(&mut r, &s.seal(b"back").unwrap(), now), "{lost}");
            assert!(play(&mut r, &s.seal(b"and on").unwrap(), now), "{lost}");
        }
        // Whoever starts over counts from the beginning, with the same keys or with new ones.
        let mut again = Sender::new(base(1), 0).unwrap();
        assert!((0..3).all(|_| play(&mut r, &again.seal(b"again").unwrap(), now)));
        r.rekey(base(2), who(0), false, now);
        again.rekey(base(2)).unwrap();
        assert!((0..3).all(|_| play(&mut r, &again.seal(b"new keys").unwrap(), now)));
    }

    /// Someone begins ever new streams. They take no more and more room, and nobody else's stream starts over for that.
    #[test]
    fn many_streams_take_little_room() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(1), 0).unwrap(), Receiver::default());
        r.rekey(base(1), who(0), false, now);
        let first = s.seal(b"first").unwrap();
        assert!(play(&mut r, &first, now));
        for n in 0..3 * STREAMS {
            let o = r.open(&Sender::new(base(1), 1).unwrap().seal(b"junk").unwrap(), now).unwrap();
            assert!(r.fresh(o.key_id, o.count) && r.passed(o.key_id, o.count, 1));
            if n % 100 == 0 {
                assert!(play(&mut r, &s.seal(b"on").unwrap(), now));
            }
        }
        assert!(r.keys.len() <= STREAMS && r.seen.len() <= STREAMS && r.passed.len() <= STREAMS);
        assert!(!play(&mut r, &first, now), "what played before is still known");
    }

    /// Asking whether a piece was passed on takes nothing, so one that is refused for another reason can come again.
    #[test]
    fn to_ask_takes_no_number() {
        let now = Instant::now();
        let (mut s, mut r) = (Sender::new(base(1), 0).unwrap(), Receiver::default());
        r.rekey(base(1), who(0), false, now);
        let mut all: Vec<Opened> = (0..3000).map(|_| r.open(&s.seal(b"x").unwrap(), now).unwrap()).collect();
        for o in [all.remove(5), all.remove(2000), all.remove(2500)] {
            assert!(!r.was_passed(o.key_id, o.count, 1) && !r.was_passed(o.key_id, o.count, 1));
            assert!(r.passed(o.key_id, o.count, 1) && r.was_passed(o.key_id, o.count, 1));
            assert!(!r.was_passed(o.key_id, o.count, 2));
        }
        assert!(r.was_passed(all[0].key_id, all[0].count, 1), "it is older than what is remembered");
    }
}
