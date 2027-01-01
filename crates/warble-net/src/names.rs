// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How members find each other in the DHT without anyone else being able to.
//!
//! Two devices that know each other's address keys share a secret that they work out from them. Something that needs no
//! curve goes into it, too, which [`crate::ties`] tells more about. A device leaves a record for each device it looks
//! for, encrypted with that secret, under a name that only those two can work out and that changes every day. Once a
//! device looks for another one no longer, it leaves nothing for it, and nobody else's records change.
//!
//! Clocks can be wrong, so a device that isn't found under today's name is looked for under those of the days around it.
//!
//! A door is found the same way by whoever has what leads to it, which is in the link or comes from the code. For
//! everyone else, also for the nodes that hold its record, neither the name nor the record says anything about its key.
//!
//! A name is the address key times a number from the secret, as onion services do it. So only the device itself can sign
//! for it, and nobody can tell which key it belongs to, or that two names belong to the same one.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use curve25519_dalek::Scalar;
use curve25519_dalek::traits::IsIdentity;
use ed25519_dalek::VerifyingKey;
use ed25519_dalek::hazmat::{ExpandedSecretKey, raw_sign};
use futures_util::stream::{self, BoxStream, StreamExt};
use iroh::address_lookup::{AddressLookup, EndpointData, EndpointInfo, Error, Item};
use iroh::{Endpoint, EndpointId};
use n0_mainline::MutableItem;
use sha2::Sha512;
use tokio::sync::{Notify, OnceCell, mpsc};
use tokio::task::JoinSet;
use tracing::debug;
use warble_crypto::{derive, pack, seal, unpack_open};

use crate::dht::{Dht, NotLeft, Turn};
use crate::net::EVERYWHERE;
use crate::{Here, RelaySpec, Ties};

pub(crate) const DAY: u64 = 86_400;
/// Nodes forget a record after two hours.
const AGAIN: Duration = Duration::from_secs(60 * 60);
/// How many days a clock may be wrong by.
pub(crate) const DAYS: u64 = 7;
/// How often to look at another day once all of them had their turn.
const ASIDE: Duration = Duration::from_secs(10 * 60);
/// A name that was asked for this lately isn't asked for again. Several calls to the same device can begin in a row.
const LATELY: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(4) };
/// How long to wait after a record couldn't be left.
const LATER: Duration = Duration::from_secs(60);
/// How long the first records wait for an address that leads here from outside. One that doesn't helps nobody, and
/// everyone would need another one right after it.
const USEFUL: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 3 });
/// How many records are on their way at once.
const AT_ONCE: usize = 8;
/// The same for those whose turn comes later, because there are many of them.
const LATER_AT_ONCE: usize = 2;
/// Those only get theirs once this device's own addresses have stayed the same for this long. Right after a start they
/// change a few times, and each time everyone needs a new one.
const CALM: Duration = Duration::from_secs(10);
/// If the addresses never stay the same for that long, they get theirs after this time anyway.
const RESTLESS: Duration = Duration::from_secs(60);
/// And then each of them gets a new one only this often.
const SELDOM: Duration = Duration::from_secs(5 * 60);
/// All records are this long, so that none of them tells how many addresses are in it. It has to fit in one packet.
const LENGTH: usize = 512;
const ABOUT: &[u8] = b"warble record in the DHT";

/// The other days to look at, one after the other. The one that is nearer in time comes first.
fn aside(at: Duration, turn: u64) -> u64 {
    let day = at.as_secs() / DAY;
    let (far, near) = (turn / 2 % DAYS + 1, turn.is_multiple_of(2));
    if near == (at.as_secs() % DAY < DAY / 2) { day.saturating_sub(far) } else { day + far }
}

/// Whether the day has just changed, or is about to.
fn is_midnight(at: Duration) -> bool {
    let s = at.as_secs() % DAY;
    s < ASIDE.as_secs() || s > DAY - ASIDE.as_secs()
}

/// What two devices share because each knows the other's address key.
#[derive(Clone, Copy)]
pub(crate) struct Pair([u8; 32]);

impl Pair {
    /// From one device's secret half and the other one's public half.
    pub fn new(secret: &[u8; 32], other: &[u8; 32]) -> Option<Self> {
        let mine = ed25519_dalek::SigningKey::from_bytes(secret);
        let theirs = VerifyingKey::from_bytes(other).ok()?.to_edwards();
        let point = (theirs * ExpandedSecretKey::from(secret).scalar).mul_by_cofactor();
        if point.is_identity() {
            return None;
        }
        let mut both = [mine.verifying_key().to_bytes(), *other];
        both.sort_unstable();
        Some(Self(derive(point.compress().as_bytes(), &both.concat(), "warble pair of devices")))
    }

    /// The same with something else that both know. Whoever is to work out what comes from it needs both.
    pub fn with(&self, more: &[u8; 32]) -> Self {
        Self(derive(&[self.0, *more].concat(), b"", "warble pair of devices with ties"))
    }

    /// What everyone shares who knows what leads to a door.
    fn door(key: &[u8; 32], word: &[u8; 32]) -> Self {
        Self(derive(&[*key, *word].concat(), b"", "warble door in the dht"))
    }

    fn blind(&self, whose: &[u8; 32], day: u64) -> Scalar {
        let wide = derive(&self.0, &[whose, &day.to_be_bytes()[..]].concat(), "warble name in the dht");
        Scalar::from_bytes_mod_order_wide(&wide)
    }

    /// The name one of the two goes by for the other on a day.
    fn name(&self, whose: &[u8; 32], day: u64) -> Option<[u8; 32]> {
        let key = VerifyingKey::from_bytes(whose).ok()?.to_edwards();
        Some((key * self.blind(whose, day)).compress().to_bytes())
    }

    /// What the record under that name is encrypted with.
    fn key(&self, whose: &[u8; 32], day: u64) -> [u8; 32] {
        derive(&self.0, &[whose, &day.to_be_bytes()[..]].concat(), "warble record in the dht")
    }

    /// The secret half of the key that one of the two uses to come to the other one's front door, when the other one
    /// doesn't know its real one.
    pub fn caller(&self, whose: &[u8; 32]) -> [u8; 32] {
        derive(&self.0, whose, "warble caller")
    }

    /// The secret half of the key, and the word, of a door where the two meet at a moment, in milliseconds since 1970.
    pub fn meeting(&self, moment: u64) -> ([u8; 32], [u8; 32]) {
        let of = |what: &str| derive(&self.0, &moment.to_be_bytes(), what);
        (of("warble door of a meeting"), of("warble word of a meeting"))
    }

    /// What someone who came to a door seals a note with that only the door may read.
    pub fn note(&self) -> [u8; 32] {
        derive(&self.0, b"", "warble note at a door")
    }

    /// A record of the device with this secret half, for the other one.
    fn write(&self, secret: &[u8; 32], day: u64, seq: i64, here: &Here) -> Option<MutableItem> {
        let whose = crate::address_of(secret);
        let own = ExpandedSecretKey::from(secret);
        let blind = self.blind(&whose, day);
        let key = ExpandedSecretKey {
            scalar: own.scalar * blind,
            hash_prefix: derive(&own.hash_prefix, blind.as_bytes(), "warble name in the dht"),
        };
        let name = VerifyingKey::from_bytes(&self.name(&whose, day)?).ok()?;
        let mut here = here.clone();
        let mut plain = pack(&here);
        // More than fits is rare. The first ones are the best.
        while plain.len() > LENGTH - 2 {
            if here.direct.pop().is_none() {
                here.relays.pop()?;
            }
            plain = pack(&here);
        }
        let mut full = (plain.len() as u16).to_be_bytes().to_vec();
        full.append(&mut plain);
        full.resize(LENGTH, 0);
        let value = seal::seal(&self.key(&whose, day), ABOUT, &full);
        let mut signed = format!("3:seqi{seq}e1:v{}:", value.len()).into_bytes();
        signed.extend_from_slice(&value);
        let sig = raw_sign::<Sha512>(&key, &signed, &name);
        Some(MutableItem::new_signed_unchecked(name.to_bytes(), sig.to_bytes(), &value, seq, None))
    }

    /// Reads what the other one left.
    fn read(&self, whose: &[u8; 32], day: u64, value: &[u8]) -> Option<Here> {
        let full = seal::open(&self.key(whose, day), ABOUT, value).ok()?;
        let (n, rest) = full.split_first_chunk()?;
        unpack_open(rest.get(..u16::from_be_bytes(*n) as usize)?).ok()
    }
}

/// The way into the DHT. One is enough for this device and all its doors, and it ends with the last of them.
#[derive(Clone, Default)]
pub(crate) struct Way(Arc<OnceCell<Dht>>);

impl Way {
    /// It, if it was found already.
    pub fn now(&self) -> Option<Dht> {
        self.0.get().cloned()
    }

    /// Finds it.
    pub async fn join(self, ep: Endpoint, names: Names) {
        let new = || async {
            #[cfg(feature = "pretend")]
            if let Some(nodes) = crate::pretend::dht() {
                return Dht::new(nodes);
            }
            Dht::new(crate::dht::HOSTS.map(String::from).to_vec())
        };
        match self.0.get_or_try_init(new).await {
            Ok(dht) => {
                names.join(dht.clone());
                if let Ok(l) = ep.address_lookup() {
                    l.add(names);
                }
            }
            Err(e) => tracing::warn!("the DHT can't be used: {e}"),
        }
    }
}

/// Whose names these are.
enum For {
    /// Those of a device, for others that it knows.
    Device,
    /// Those of a door, or of someone who looks for one. The record holds IP addresses only if it is `direct`. The word is
    /// that of the [`crate::Lead`].
    Door { word: [u8; 32], direct: bool },
}

struct Shared {
    of: For,
    secret: [u8; 32],
    dht: OnceLock<Dht>,
    /// Who wants to know where others are that started at the same moment.
    news: OnceLock<mpsc::Sender<([u8; 32], Here)>>,
    /// Where this device is, how often that has changed, and when it last did.
    here: Mutex<(Here, u64, Option<Instant>)>,
    changed: Notify,
    looks: Mutex<HashMap<[u8; 32], Looks>>,
    door: Mutex<Known>,
    /// What this device shares with others besides the address keys, by theirs.
    ties: Mutex<HashMap<[u8; 32], Ties>>,
    /// Those who don't hurry, because they are some of very many.
    later: Mutex<HashSet<[u8; 32]>>,
    /// Those who may not be called over a public relay, whatever their record says.
    straight: Mutex<HashSet<[u8; 32]>>,
    /// How many seconds a test has set the clock forward.
    #[cfg(test)]
    ahead: std::sync::atomic::AtomicI64,
}

/// What someone who comes to a door knows about it.
#[derive(Default)]
struct Known {
    /// The link says where it is.
    is_shown: bool,
    /// The last record that was found: its number, the day it was under, and what it says.
    found: Option<(i64, u64, Here)>,
    /// All days were looked at once.
    is_tried: bool,
}

/// How a device was looked for so far.
#[derive(Default)]
struct Looks {
    last: Option<Instant>,
    aside: Option<Instant>,
    turns: u64,
    /// How far their clock was off when something was found under the name of another day.
    off: Option<i64>,
    /// The number of the newest record, and how often that was found.
    found: (i64, usize),
    /// When each name was last asked for.
    asked: HashMap<[u8; 32], Instant>,
}

impl Looks {
    /// The days whose names are looked up now. Today's always is.
    ///
    /// Few clocks are wrong, so for someone who is one of many another day is only looked at now and then.
    fn days(&mut self, at: Duration, now: Instant, later: bool) -> Vec<u64> {
        // They were linked in the meantime, or this PC was asleep, so everything may be different. One of many is looked
        // for so rarely that it says nothing, and would only ever get the first of those days.
        if !later && self.last.is_none_or(|t| now - t > ASIDE) {
            self.turns = 0;
        }
        if later && self.aside.is_none() {
            self.aside = Some(now);
        }
        self.last = Some(now);
        let day = at.as_secs() / DAY;
        let mut all = vec![day];
        all.extend(self.off.and_then(|o| day.checked_add_signed(o)));
        if is_midnight(at) {
            all.push(aside(at, 0));
        }
        if self.turns < 2 * DAYS && !later || self.aside.is_none_or(|t| now - t > ASIDE) {
            all.push(aside(at, self.turns));
            self.turns += 1;
            self.aside = Some(now);
        }
        all.sort_unstable();
        all.dedup();
        all
    }
}

/// The part of the DHT that this device uses.
#[derive(Clone)]
pub(crate) struct Names(Arc<Shared>);

impl std::fmt::Debug for Names {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Names")
    }
}

/// What was left for another device, and when.
struct Left {
    at: Duration,
    change: u64,
    under: Option<[u8; 32]>,
    done: bool,
}

impl Left {
    /// Whether it is still good. This goes by the clock of the system, which also counts while the PC sleeps.
    fn is_good(&self, now: Duration, change: u64, under: Option<[u8; 32]>) -> bool {
        self.change == change
            && self.under == under
            && self.at.as_secs() / DAY == now.as_secs() / DAY
            && now.checked_sub(self.at).is_some_and(|t| t < if self.done { AGAIN } else { LATER })
    }

    /// Whether it was left so lately that a changed address is no reason for a new one yet.
    fn is_fresh(&self, now: Duration, age: Duration) -> bool {
        now.checked_sub(self.at).is_some_and(|t| t < if self.done { age } else { age.min(LATER) })
    }
}

/// Since when the addresses of this device keep changing.
#[derive(Default)]
struct Moves(Option<Instant>);

impl Moves {
    /// How old a record for one of many has to be before a changed address is a reason for a new one, or nothing if they
    /// have to wait. Also how long it is until that may be different. The last change was at `last`.
    fn look(&mut self, last: Option<Instant>, now: Instant) -> (Option<Duration>, Duration) {
        let left = last.map_or(Duration::ZERO, |t| CALM.saturating_sub(now - t));
        if left.is_zero() {
            self.0 = None;
            return (Some(Duration::ZERO), left);
        }
        let more = RESTLESS.saturating_sub(now - *self.0.get_or_insert(now));
        if more.is_zero() { (Some(SELDOM), left) } else { (None, left.min(more)) }
    }
}

/// Leaves a record in the DHT. The highest number wins there.
async fn leave(dht: &Dht, turn: Turn, pair: &Pair, secret: &[u8; 32], day: u64, seq: i64, here: &Here) -> Option<()> {
    let name = pair.name(&crate::address_of(secret), day)?;
    put(dht, turn, &name, seq, |seq| pair.write(secret, day, seq, here)).await
}

/// Puts something under a name, with this number or a higher one if it takes that.
pub(crate) async fn put(
    dht: &Dht,
    turn: Turn,
    name: &[u8; 32],
    seq: i64,
    write: impl Fn(i64) -> Option<MutableItem>,
) -> Option<()> {
    let r = dht.put(write(seq)?, turn).await;
    let r = match r {
        // The clock was set back, or this device had a record there before it was started again.
        Err(NotLeft::Old) => {
            let all = dht.get(name, turn).await?;
            let old = all.map(|i| i.seq()).fold(seq, |a, b| std::future::ready(a.max(b))).await;
            dht.put(write(old.checked_add(1)?)?, turn).await
        }
        r => r,
    };
    r.inspect_err(|e| debug!("a record couldn't be left in the DHT: {e:?}")).ok()
}

impl Names {
    pub fn new(secret: [u8; 32]) -> Self {
        Self::with(For::Device, secret)
    }

    pub fn door(secret: [u8; 32], word: [u8; 32], direct: bool) -> Self {
        Self::with(For::Door { word, direct }, secret)
    }

    fn with(of: For, secret: [u8; 32]) -> Self {
        Self(Arc::new(Shared {
            of,
            secret,
            dht: OnceLock::new(),
            news: OnceLock::new(),
            here: Mutex::default(),
            changed: Notify::new(),
            looks: Mutex::default(),
            door: Mutex::default(),
            ties: Mutex::default(),
            later: Mutex::default(),
            straight: Mutex::default(),
            #[cfg(test)]
            ahead: Default::default(),
        }))
    }

    /// Uses the way into the DHT that this device already has, if it does.
    pub fn share(&self, other: &Self) {
        if let Some(d) = other.0.dht.get() {
            let _ = self.0.dht.set(d.clone());
        }
    }

    /// Says which devices there are and what is shared with each. No others are looked for, and nothing is left for them.
    pub fn set_ties(&self, all: HashMap<[u8; 32], Ties>) {
        *self.0.ties.lock().expect("nobody panics here") = all;
        self.wake();
    }

    /// Says who doesn't hurry.
    pub fn set_later(&self, all: Vec<[u8; 32]>) {
        *self.0.later.lock().expect("nobody panics here") = all.into_iter().collect();
    }

    /// Says who may not be called over a public relay.
    pub fn set_straight(&self, all: HashSet<[u8; 32]>) {
        *self.0.straight.lock().expect("nobody panics here") = all;
    }

    fn is_later(&self, other: &[u8; 32]) -> bool {
        self.0.later.lock().expect("nobody panics here").contains(other)
    }

    fn ties(&self, other: &[u8; 32]) -> Option<Ties> {
        self.0.ties.lock().expect("nobody panics here").get(other).copied()
    }

    /// What a record for another device is left under.
    fn to_leave(&self, other: &[u8; 32]) -> Option<Pair> {
        match self.0.of {
            For::Device => Some(Pair::new(&self.0.secret, other)?.with(&self.ties(other)?.to_leave())),
            For::Door { word, .. } => Some(Pair::door(other, &word)),
        }
    }

    /// What those of another device may be under.
    fn to_look(&self, other: &[u8; 32]) -> Option<Vec<Pair>> {
        match self.0.of {
            For::Device => {
                let (pair, ties) = (Pair::new(&self.0.secret, other)?, self.ties(other)?);
                Some(ties.to_look().iter().map(|t| pair.with(t)).collect())
            }
            For::Door { word, .. } => Some(vec![Pair::door(other, &word)]),
        }
    }

    /// The way into the DHT, once there is one.
    pub fn dht(&self) -> Option<Dht> {
        self.0.dht.get().cloned()
    }

    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.0.door.lock().expect("nobody panics here")
    }

    /// Says that the link to a door has an address in it.
    pub fn is_shown(&self) {
        self.known().is_shown = true;
    }

    /// The day at a door that shows where it is, by its own clock if that is known. None for one that doesn't.
    pub fn day_at_door(&self) -> Option<u64> {
        let k = self.known();
        match &k.found {
            Some((_, day, here)) => (!here.direct.is_empty()).then_some(*day),
            None => k.is_shown.then(|| self.now().as_secs() / DAY),
        }
    }

    /// The day by this device's clock, and the one next to it when that has just begun or is about to.
    pub fn today(&self) -> Vec<u64> {
        let now = self.now();
        let mut all = vec![now.as_secs() / DAY];
        all.extend(is_midnight(now).then(|| aside(now, 0)));
        all
    }

    pub fn now(&self) -> Duration {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        #[cfg(test)]
        let now = Duration::from_micros(
            (now.as_micros() as i64 + self.0.ahead.load(std::sync::atomic::Ordering::Relaxed) * 1_000_000) as u64,
        );
        now
    }

    fn looks(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], Looks>> {
        self.0.looks.lock().expect("nobody panics here")
    }

    /// From here on there is a way into the DHT.
    pub fn join(&self, dht: Dht) {
        let _ = self.0.dht.set(dht);
        self.wake();
    }

    /// Who needs a record may have changed.
    pub fn wake(&self) {
        self.0.changed.notify_one();
    }

    /// Where this device is, as it says in its records.
    pub fn here(&self) -> Here {
        self.0.here.lock().expect("nobody panics here").0.clone()
    }

    fn publish_at(&self, here: Here) {
        let mut old = self.0.here.lock().expect("nobody panics here");
        if old.0 != here {
            *old = (here, old.1 + 1, Some(Instant::now()));
            drop(old);
            self.wake();
        }
    }

    /// Leaves records for all devices that `wanted` names, for as long as this runs. Those that come first get theirs
    /// first. Those of a door don't wait for anyone's turn while it `is_new_door`.
    pub async fn publish(self, wanted: impl Fn() -> Vec<[u8; 32]>, is_new_door: impl Fn() -> bool) {
        let mut left: HashMap<[u8; 32], Left> = HashMap::new();
        let mut going: JoinSet<([u8; 32], bool)> = JoinSet::new();
        let mut busy: Vec<[u8; 32]> = vec![];
        let mut seq = 0;
        let mut clock = tokio::time::interval(LATER);
        let mut moves = Moves::default();
        let mut first: Option<Instant> = None;
        loop {
            let (here, change, last) = self.0.here.lock().expect("nobody panics here").clone();
            let (age, mut calm) = moves.look(last, Instant::now());
            let is_door = matches!(self.0.of, For::Door { .. });
            let is_useful = is_door || !here.relays.is_empty() || here.direct.iter().any(crate::meet::is_good);
            let since = last.map(|t| *first.get_or_insert(t));
            let hold = since.filter(|_| !is_useful).map_or(Duration::ZERO, |t| USEFUL.saturating_sub(t.elapsed()));
            if !hold.is_zero() {
                calm = hold;
            }
            let now = self.now();
            if let Some(dht) = self.0.dht.get()
                && !(here.direct.is_empty() && here.relays.is_empty())
                && hold.is_zero()
            {
                let mut wanted = wanted();
                left.retain(|a, _| wanted.contains(a));
                // Any record is better than none, so whoever has one waits for those who don't.
                wanted.sort_by_key(|a| left.contains_key(a));
                for a in wanted {
                    let under = self.ties(&a).map(|t| t.to_leave());
                    if busy.contains(&a) || left.get(&a).is_some_and(|l| l.is_good(now, change, under)) {
                        continue;
                    }
                    let later = self.is_later(&a);
                    if busy.len() >= if later { LATER_AT_ONCE } else { AT_ONCE } || later && age.is_none() {
                        break;
                    }
                    if later && left.get(&a).is_some_and(|l| l.is_fresh(now, age.unwrap_or_default())) {
                        continue;
                    }
                    let is_new = left.get(&a).is_none_or(|l| !l.is_fresh(now, LATER));
                    left.insert(a, Left { at: now, change, under, done: true });
                    let Some(pair) = self.to_leave(&a) else { continue };
                    busy.push(a);
                    let (dht, secret, here) = (dht.clone(), self.0.secret, here.clone());
                    let day = now.as_secs() / DAY;
                    seq = (now.as_micros() as i64).max(seq + 1);
                    let turn = match self.0.of {
                        For::Door { .. } if is_new_door() => Turn::Now,
                        For::Door { .. } => Turn::Leave,
                        For::Device if later => Turn::Later,
                        For::Device => Turn::Leave,
                    };
                    let me = self.clone();
                    going.spawn(async move {
                        let done = leave(&dht, turn, &pair, &secret, day, seq, &here).await.is_some();
                        if done && turn == Turn::Leave && is_new {
                            tokio::spawn(me.look_once_more(a));
                        }
                        (a, done)
                    });
                }
            }
            tokio::select! {
                () = self.0.changed.notified() => {}
                Some(r) = going.join_next() => {
                    let Ok((a, done)) = r else { return };
                    busy.retain(|b| *b != a);
                    if let Some(l) = left.get_mut(&a) {
                        l.done = done;
                    }
                }
                () = tokio::time::sleep(calm), if !calm.is_zero() => {}
                _ = clock.tick() => {}
            }
        }
    }

    /// A record stays for hours after a device went away. One that didn't lead to it so far says no more than any address
    /// that is known already.
    fn as_known(&self, whose: &[u8; 32], seq: i64, here: Here) -> Here {
        let n = match self.looks().get_mut(whose) {
            Some(l) if l.found.0 == seq => {
                l.found.1 += 1;
                l.found.1
            }
            Some(l) => {
                l.found = (seq, 0);
                0
            }
            None => 0,
        };
        if n < EVERYWHERE {
            return here;
        }
        let own = self.0.here.lock().expect("nobody panics here").0.direct.clone();
        here.likely(&own, n)
    }

    /// Tells what was left by someone who is starting right now, too.
    pub fn set_news(&self, to: mpsc::Sender<([u8; 32], Here)>) {
        let _ = self.0.news.set(to);
    }

    /// If two start at the same moment, each of them looks before the other one has left anything. So whoever has left
    /// something looks again. That costs little, as the nodes are known by now.
    async fn look_once_more(self, whose: [u8; 32]) {
        let Some(to) = self.0.news.get() else { return };
        if let Some(l) = self.looks().get_mut(&whose) {
            l.asked.clear();
        }
        let Some(mut all) = self.look(whose) else { return };
        while let Some((seq, here)) = all.next().await {
            let age = self.now().as_micros() as i64 - seq;
            if age.abs() < LATER.as_micros() as i64 {
                let _ = to.send((whose, here)).await;
            }
        }
    }

    fn was_asked(&self, whose: &[u8; 32], name: &[u8; 32]) -> bool {
        let mut all = self.looks();
        let Some(l) = all.get_mut(whose) else { return false };
        l.asked.retain(|_, t| t.elapsed() < LATELY);
        l.asked.contains_key(name)
    }

    /// Everything the DHT has from a device for this one, as it comes in.
    fn look(&self, whose: [u8; 32]) -> Option<BoxStream<'static, (i64, Here)>> {
        let dht = self.0.dht.get()?.clone();
        let pairs = self.to_look(&whose)?;
        let now = self.now();
        let today = now.as_secs() / DAY;
        let is_door = matches!(self.0.of, For::Door { .. });
        let (later, days) = match self.0.of {
            For::Device => {
                let later = self.is_later(&whose);
                (later, self.looks().entry(whose).or_default().days(now, Instant::now(), later))
            }
            // Nobody knocks for long, so there is no time to take turns.
            For::Door { .. } => {
                let mut k = self.known();
                match k.found {
                    Some((_, day, _)) => (false, vec![day, day + 1]),
                    None => (
                        std::mem::replace(&mut k.is_tried, true),
                        (today.saturating_sub(DAYS)..=today + DAYS).collect(),
                    ),
                }
            }
        };
        let sure = match self.0.of {
            For::Device => self.looks().get(&whose).and_then(|l| today.checked_add_signed(l.off?)),
            For::Door { .. } => self.known().found.as_ref().map(|f| f.1),
        };
        let turn = move |day| match day == today || Some(day) == sure {
            true if is_door => Turn::Now,
            true if !later => Turn::Soon,
            false if is_door && !later => Turn::Soon,
            _ => Turn::Later,
        };
        let all =
            pairs.into_iter().flat_map(|p| days.iter().map(move |d| (p, *d)).collect::<Vec<_>>()).map(|(pair, day)| {
                let (dht, me) = (dht.clone(), self.clone());
                // The same record comes from many nodes, and some have an older one. Another day has numbers of its own.
                let mut newest = i64::MIN;
                stream::once(async move {
                    let name = pair.name(&whose, day)?;
                    if !is_door && me.was_asked(&whose, &name) {
                        return None;
                    }
                    let found = dht.get(&name, turn(day)).await?;
                    if !is_door {
                        me.looks().entry(whose).or_default().asked.insert(name, Instant::now());
                    }
                    Some(found.filter_map(move |i| {
                        let new = i.seq() > newest;
                        newest = newest.max(i.seq());
                        let here = pair.read(&whose, day, i.value()).filter(|_| new);
                        if here.is_some()
                            && let Some(l) = me.looks().get_mut(&whose)
                        {
                            l.off = (day != today).then(|| day as i64 - today as i64);
                        }
                        if let Some(h) = here.as_ref().filter(|_| matches!(me.0.of, For::Door { .. })) {
                            let mut k = me.known();
                            if k.found.as_ref().is_none_or(|f| f.0 < i.seq()) {
                                k.found = Some((i.seq(), day, h.clone()));
                            }
                        }
                        std::future::ready(here.map(|h| (i.seq(), h)))
                    }))
                })
                .filter_map(std::future::ready)
                .flatten()
                .boxed()
            });
        let news = stream::select_all(all);
        Some(news.boxed())
    }
}

impl AddressLookup for Names {
    fn publish(&self, data: &EndpointData) {
        let shows = !matches!(self.0.of, For::Door { direct: false, .. });
        let here = Here {
            direct: data.ip_addrs().filter(|_| shows).copied().collect(),
            relays: data.relay_urls().map(|u| RelaySpec { url: u.to_string(), cert: None }).collect(),
        };
        self.publish_at(here);
    }

    fn resolve(&self, id: EndpointId) -> Option<BoxStream<'static, Result<Item, Error>>> {
        let whose = *id.as_bytes();
        let found = self.look(whose)?;
        let me = self.clone();
        Some(
            found
                .map(move |(seq, here)| {
                    let mut here = me.as_known(&whose, seq, here);
                    if me.0.straight.lock().expect("nobody panics here").contains(&whose) {
                        here = here.without_public();
                    }
                    let data: EndpointData = here.transports(true).into_iter().collect();
                    Ok(Item::new(EndpointInfo::from_parts(id, data), "warble-dht", Some(seq as u64)))
                })
                .boxed(),
        )
    }
}

#[cfg(test)]
mod tests {
    use iroh::TransportAddr;
    use n0_mainline::Testnet;
    use warble_crypto::{Hash, random};

    use super::*;
    use crate::Finder;

    fn here(port: u16) -> Here {
        Here { direct: vec![([192, 0, 2, 1], port).into()], relays: vec![] }
    }

    fn device(address: &[u8; 32]) -> Hash {
        Hash::of("a device", &[address])
    }

    /// What the device with this secret half shares with others.
    fn finder(secret: &[u8; 32]) -> Finder {
        Finder::new(secret, &crate::address_of(secret))
    }

    /// Ties these devices to each other. With `tags`, all of them have been linked before.
    fn tie(all: &[(&Names, [u8; 32])], tags: bool) {
        for (n, mine) in all {
            let me = crate::address_of(mine);
            let others = all.iter().map(|(_, s)| (crate::address_of(s), s)).filter(|(a, _)| *a != me);
            let ties = others.map(|(a, s)| {
                let got = tags.then(|| finder(s).tag(&device(&me)));
                (a, finder(mine).ties(&device(&a), &a, got, tags))
            });
            n.set_ties(ties.collect());
        }
    }

    #[test]
    fn only_two_know_a_name() {
        let [a, b, x]: [[u8; 32]; 3] = [random(), random(), random()];
        let [pa, pb] = [a, b].map(|s| crate::address_of(&s));
        let (ours, theirs) = (Pair::new(&a, &pb).unwrap(), Pair::new(&b, &pa).unwrap());
        assert_eq!(ours.0, theirs.0);
        let i = ours.write(&a, 20_000, 5, &here(7)).unwrap();
        assert_eq!(theirs.name(&pa, 20_000).unwrap(), *i.key());
        assert_eq!(theirs.read(&pa, 20_000, i.value()), Some(here(7)));
        // Each of the two has a name of their own, and another one the next day.
        assert_ne!(theirs.name(&pb, 20_000), theirs.name(&pa, 20_000));
        assert_ne!(theirs.name(&pa, 20_001), theirs.name(&pa, 20_000));
        assert_eq!(theirs.read(&pa, 20_001, i.value()), None);
        // Someone else who knows both keys can't work it out.
        for p in [Pair::new(&x, &pa).unwrap(), Pair::new(&x, &pb).unwrap()] {
            assert_ne!(p.name(&pa, 20_000).unwrap(), *i.key());
            assert_eq!(p.read(&pa, 20_000, i.value()), None);
        }
        // The other one can't sign for it either, and the length says nothing.
        let forged = theirs.write(&b, 20_000, 5, &here(7)).unwrap();
        assert_ne!(forged.key(), i.key());
        let mut much = here(7);
        much.direct = (0..100).map(|n| ([192, 0, 2, 1], n).into()).collect();
        let m = ours.write(&a, 20_000, 5, &much).unwrap();
        assert_eq!(m.value().len(), i.value().len());
        assert_eq!(theirs.read(&pa, 20_000, m.value()).unwrap().direct[0], much.direct[0]);
        let name = VerifyingKey::from_bytes(i.key()).unwrap();
        let mut signed = format!("3:seqi{}e1:v{}:", i.seq(), i.value().len()).into_bytes();
        signed.extend_from_slice(i.value());
        name.verify_strict(&signed, &ed25519_dalek::Signature::from_bytes(i.signature())).unwrap();
        assert!(Pair::new(&a, &[0; 32]).is_none(), "that isn't a real key");
    }

    /// Whoever has the address key of a device, and nothing else of it, finds none of its records.
    #[test]
    fn an_address_key_is_not_enough() {
        let [a, b, seed]: [[u8; 32]; 3] = [random(), random(), random()];
        let [pa, pb] = [a, b].map(|s| crate::address_of(&s));
        let [na, nb, x] = [a, b, b].map(Names::new);
        // Someone with the address key of B who has never seen the cards.
        let strange = Finder::new(&seed, b"").ties(&device(&pa), b"", None, false);
        x.set_ties(HashMap::from([(pa, strange)]));
        // The same, but with both cards.
        let y = Names::new(b);
        y.set_ties(HashMap::from([(pa, Finder::new(&seed, &pb).ties(&device(&pa), &pa, None, false))]));
        let finds = |n: &Names| {
            let i = na.to_leave(&pb).unwrap().write(&a, 20_000, 5, &here(7)).unwrap();
            n.to_look(&pa)
                .unwrap()
                .iter()
                .any(|p| p.name(&pa, 20_000).unwrap() == *i.key() && p.read(&pa, 20_000, i.value()) == Some(here(7)))
        };
        tie(&[(&na, a), (&nb, b)], false);
        assert!(finds(&nb) && !finds(&x));
        assert!(finds(&y), "until the two have been linked, both cards are enough");
        tie(&[(&na, a), (&nb, b)], true);
        assert!(finds(&nb) && !finds(&x) && !finds(&y));
        assert!(na.to_leave(&crate::address_of(&seed)).is_none(), "nobody leaves anything for a stranger");
    }

    /// Two devices meet for the first time, are linked, and then look for each other again.
    #[tokio::test(flavor = "multi_thread")]
    async fn from_cards_to_tags() {
        let net = Testnet::new(10).await.unwrap();
        let [a, b]: [[u8; 32]; 2] = [random(), random()];
        let [pa, pb] = [a, b].map(|s| crate::address_of(&s));
        let [na, nb] = [a, b].map(Names::new);
        [&na, &nb].into_iter().for_each(|n| n.join(Dht::free(net.bootstrap.clone())));
        let with = |mine: &[u8; 32], other: &[u8; 32], got, known| {
            let (me, a) = (crate::address_of(mine), crate::address_of(other));
            let got = if got { Some(finder(other).tag(&device(&me))) } else { None };
            HashMap::from([(a, finder(mine).ties(&device(&a), &a, got, known))])
        };
        // What was left under the cards stays there for a while.
        let sees = async |port| {
            for _ in 0..100 {
                if nb.look(pa).unwrap().any(async |(_, h)| h == here(port)).await {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        };
        tie(&[(&na, a), (&nb, b)], false);
        tokio::spawn(na.clone().publish(move || vec![pb], || false));
        na.publish_at(here(1));
        assert!(sees(1).await);
        // A has the tag now, but its answer got lost. Without anything else having changed, A leaves a new record.
        na.set_ties(with(&a, &b, true, false));
        na.publish_at(here(2));
        assert!(sees(2).await);
        nb.set_ties(with(&b, &a, false, true));
        assert!(sees(2).await);
        // What someone leaves under the cards doesn't count any more.
        let day = na.now().as_secs() / DAY;
        let old = Pair::new(&a, &pb).unwrap().with(&with(&a, &b, false, false)[&pb].to_leave());
        let dht = na.0.dht.get().unwrap();
        leave(dht, Turn::Now, &old, &a, day, na.now().as_micros() as i64 + 60_000_000, &here(66)).await.unwrap();
        for _ in 0..10 {
            assert_eq!(find(&nb, pa).await, Some(here(2)));
        }
    }

    #[test]
    fn other_days_get_their_turn() {
        let at = |h: u64| Duration::from_secs(100 * DAY + h * 3600);
        let (mut l, start) = (Looks::default(), Instant::now());
        let after = |s| start + Duration::from_secs(s);
        assert_eq!(l.days(at(1), start, false), [99, 100]);
        assert_eq!(l.days(at(1), after(1), false), [100, 101]);
        let mut all: Vec<u64> = (2..14).flat_map(|n| l.days(at(1), after(n), false)).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all, (93..=107).filter(|d| ![99, 101].contains(d)).collect::<Vec<_>>());
        // From then on now and then, unless something was found there.
        assert_eq!(l.days(at(1), after(100), false), [100]);
        assert_eq!(l.days(at(1), after(620), false), [99, 100]);
        l.off = Some(3);
        assert_eq!(l.days(at(1), after(700), false), [100, 103]);
        // Around midnight the nearer day always counts, and after a break everything starts again.
        l.off = None;
        assert_eq!(l.days(at(24) - Duration::from_secs(60), after(800), false), [100, 101]);
        assert_eq!(l.days(at(23), after(1500), false), [100, 101]);
        assert_eq!(l.days(at(23), after(1501), false), [99, 100]);
        // For one of many there are no such turns at the beginning.
        let mut l = Looks::default();
        assert_eq!(l.days(at(1), start, true), [100]);
        assert_eq!(l.days(at(1), after(120), true), [100]);
        assert_eq!(l.days(at(1), after(620), true), [99, 100]);
        assert_eq!(l.days(at(1), after(700), true), [100]);
        // All of them come up in the end, however rarely someone is looked for.
        let mut all: Vec<u64> = (1..14).flat_map(|n| l.days(at(1), after(n * 4800), true)).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all, (93..=107).filter(|d| *d != 99).collect::<Vec<_>>());
    }

    #[test]
    fn many_wait_until_the_addresses_stay() {
        let (mut m, start) = (Moves::default(), Instant::now());
        let after = |s| start + Duration::from_secs(s);
        let s = Duration::from_secs;
        assert_eq!(m.look(None, start), (Some(s(0)), s(0)));
        assert_eq!(m.look(Some(start), start), (None, s(10)));
        assert_eq!(m.look(Some(start), after(4)), (None, s(6)));
        assert_eq!(m.look(Some(start), after(10)), (Some(s(0)), s(0)));
        // They change every five seconds.
        for n in (20..80).step_by(5) {
            assert_eq!(m.look(Some(after(n)), after(n)), (None, s(10.min(80 - n))));
        }
        assert_eq!(m.look(Some(after(80)), after(80)), (Some(SELDOM), s(10)));
        let mut l = Left { at: s(1000), change: 1, under: None, done: true };
        assert!(l.is_fresh(s(1299), SELDOM) && !l.is_fresh(s(1300), SELDOM));
        l.done = false;
        assert!(!l.is_fresh(s(1061), SELDOM), "it couldn't be left");
        assert_eq!(m.look(Some(after(80)), after(91)), (Some(s(0)), s(0)));
        assert!(!l.is_fresh(s(1000), s(0)));
    }

    #[test]
    fn records_are_renewed() {
        let l = Left { at: Duration::from_secs(100 * DAY), change: 1, under: None, done: true };
        let after = |s| l.at + Duration::from_secs(s);
        assert!(l.is_good(after(3000), 1, None));
        assert!(
            !l.is_good(after(3700), 1, None) && !l.is_good(after(1), 2, None),
            "it is too old, or this device has moved"
        );
        assert!(!l.is_good(l.at - Duration::from_secs(1), 1, None), "the clock was set back");
        assert!(!Left { done: false, ..l }.is_good(after(61), 1, None));
        assert!(!l.is_good(after(1), 1, Some([1; 32])), "it belongs under something else now");
    }

    async fn find(n: &Names, whose: [u8; 32]) -> Option<Here> {
        let mut last = None;
        let mut all = n.look(whose)?;
        while let Some((_, h)) = all.next().await {
            last = Some(h);
        }
        last
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn through_the_dht() {
        let net = Testnet::new(10).await.unwrap();
        let join = || Dht::free(net.bootstrap.clone());
        let [a, b, x]: [[u8; 32]; 3] = [random(), random(), random()];
        let [pa, pb, px] = [a, b, x].map(|s| crate::address_of(&s));
        let [na, nb, nx] = [a, b, x].map(Names::new);
        [&na, &nb, &nx].into_iter().for_each(|n| n.join(join()));
        tie(&[(&na, a), (&nb, b), (&nx, x)], false);
        // A looks for both, until one is removed.
        let wanted = Arc::new(Mutex::new(vec![pb, px]));
        let w = wanted.clone();
        tokio::spawn(na.clone().publish(move || w.lock().unwrap().clone(), || false));
        let moves = |port| na.publish_at(here(port));
        let sees = async |n: &Names, port| {
            for _ in 0..100 {
                if find(n, pa).await == Some(here(port)) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        };
        moves(1);
        assert!(sees(&nb, 1).await && sees(&nx, 1).await);
        *wanted.lock().unwrap() = vec![pb];
        moves(2);
        assert!(sees(&nb, 2).await);
        assert_eq!(find(&nx, pa).await, Some(here(1)), "they only have what was there before");
        assert_eq!(find(&nb, px).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn doors_in_the_dht() {
        let net = Testnet::new(10).await.unwrap();
        let join = |n: &Names| n.join(Dht::free(net.bootstrap.clone()));
        for (days, direct) in [(0, true), (3, true), (-3, false)] {
            let (secret, word) = (random(), random());
            let [visitor, stranger] = [word, random()].map(|w| Names::door(random(), w, false));
            let (key, door) = (crate::address_of(&secret), Names::door(secret, word, direct));
            [&door, &visitor, &stranger].into_iter().for_each(join);
            door.0.ahead.store(days * DAY as i64, std::sync::atomic::Ordering::Relaxed);
            let relay: TransportAddr = TransportAddr::Relay("https://relay.example.org".parse().unwrap());
            let all = [TransportAddr::Ip(([192, 0, 2, 1], 7).into()), relay];
            AddressLookup::publish(&door, &all.into_iter().collect());
            let t = tokio::spawn(door.publish(move || vec![key], || true));
            tokio::time::sleep(Duration::from_millis(500)).await;
            // The first look has to do.
            let found = find(&visitor, key).await.expect("it is there");
            assert_eq!((found.direct.len(), found.relays.len()), (usize::from(direct), 1), "{days} days");
            assert_eq!(find(&stranger, key).await, None, "the key alone isn't enough");
            // The key itself leads nowhere, so whoever holds the record can't come to the door.
            let dht = visitor.0.dht.get().unwrap();
            assert!(dht.get(&key, Turn::Now).await.unwrap().next().await.is_none());
            t.abort();
        }
    }

    /// Clocks are wrong by days, or are put right while Warble runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_clocks() {
        let net = Testnet::new(10).await.unwrap();
        let [a, b]: [[u8; 32]; 2] = [random(), random()];
        let (pa, pb) = (crate::address_of(&a), crate::address_of(&b));
        let join = |n: &Names| n.join(Dht::free(net.bootstrap.clone()));
        let set = |n: &Names, days: f32| {
            n.0.ahead.store((days * DAY as f32) as i64, std::sync::atomic::Ordering::Relaxed);
            n.wake();
        };
        // How many looks it takes until the place is right.
        let looks = async |n: &Names, whose, port| {
            for i in 1..=20 {
                let mut all = n.look(whose).unwrap();
                while let Some((_, h)) = all.next().await {
                    if h == here(port) {
                        return i;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("not found at {port}");
        };
        let mut port = 0;
        for days in [1.0, -1.0, 2.5, -2.5, 6.0, -6.0] {
            let [na, nb] = [a, b].map(Names::new);
            [&na, &nb].into_iter().for_each(join);
            tie(&[(&na, a), (&nb, b)], true);
            set(&na, days);
            let tasks = [
                tokio::spawn(na.clone().publish(move || vec![pb], || false)),
                tokio::spawn(nb.clone().publish(move || vec![pa], || false)),
            ];
            port += 10;
            na.publish_at(here(port));
            nb.publish_at(here(port + 1));
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (x, y) = (looks(&nb, pa, port).await, looks(&na, pb, port + 1).await);
            assert!(x <= 14 && y <= 14, "{days} days: {x} and {y} looks");
            // It is known where to look from now on.
            assert_eq!((looks(&nb, pa, port).await, looks(&na, pb, port + 1).await), (1, 1));
            // The clock is put right, and then the device moves.
            set(&na, 0.0);
            na.publish_at(here(port + 2));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(looks(&nb, pa, port + 2).await <= 3, "{days}");
            assert!(looks(&na, pb, port + 1).await <= 3, "{days}");
            tasks.iter().for_each(tokio::task::JoinHandle::abort);
        }
        // Started again after the clock was set back by a few hours, or less if the day had just begun.
        let into = Names::new(a).now().as_secs() % DAY;
        let back = into.min(3 * 3600) as f32 / DAY as f32 * 0.9;
        for (i, days) in [0.0, -back].into_iter().enumerate() {
            let na = Names::new(a);
            join(&na);
            set(&na, days);
            let t = tokio::spawn(na.clone().publish(move || vec![pb], || false));
            na.publish_at(here(200 + i as u16));
            let nb = Names::new(b);
            join(&nb);
            tie(&[(&na, a), (&nb, b)], true);
            tokio::time::sleep(Duration::from_millis(500)).await;
            looks(&nb, pa, 200 + i as u16).await;
            t.abort();
        }
    }
}
