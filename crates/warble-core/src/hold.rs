// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What is kept for a person in case their own devices are away or lost: the copy of their lists that friends hold,
//! direct messages that wait with a bot, and backup files.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use warble_crypto::file::new_key;
use warble_crypto::hybrid::{Signature, Use};
use warble_crypto::identity::Master;
use warble_crypto::vault::{self, Cost, Locked};
use warble_crypto::{Hash, pack, random, seal, unpack, unpack_open};
use warble_net::Here;
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::log::{Moment, What};
use warble_sync::room::{Cx, Me, Room};
use warble_sync::store::{OpKind, Store};
use zeroize::Zeroizing;

use crate::account::{self, Account, Kept, Secrets, Trace};
use crate::api::Event;
use crate::away::Says;
use crate::node::{End, Node, clock, cx, ticks};
use crate::own::hash;
use crate::wire::Wire;
use crate::{Config, Fail, Res};

/// How long a copy waits until it goes over a public relay or to one of very many, and how long after the one before.
const COPY_WAITS: Duration = Duration::from_secs(60);
const COPY_EACH: Duration = Duration::from_secs(5);
/// Up to so many linked devices get it at once.
const FEW: usize = 16;
/// How long it may take until friends hold what matters little, such as how far a chat was read.
const SMALL_WAITS: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
const MONTH: i64 = 30 * DAY;
/// How many friends hold a copy. In a big room, one for everybody would be a lot of traffic each time.
const HOLDERS: usize = 16;
/// How many of them there are in each room if possible, and how many at most because of that. Whoever comes back meets the
/// people of one room first.
const HOLD_IN_EACH: usize = 3;
const MOST_HOLDERS: usize = 32;
/// Someone who wasn't seen for this long makes room for another friend.
const AWAY: i64 = 14 * DAY;
/// How long the key for copies stays after one was taken in. Whoever answered first may have held an old one.
const SEED_STAYS: i64 = DAY;
/// The largest copy a friend holds.
const MOST: usize = 4 << 20;
const BAG: usize = 2 << 20;
const BAGS: usize = 200;

/// A person's lists as a friend holds them: signed, numbered, and closed to everyone but that person.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Copy {
    pub who: Hash,
    /// Goes up with every copy, so an older one can't take the place of a newer one.
    pub number: u64,
    by: Signed<DeviceCard>,
    sig: Signature,
    sealed: Sealed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sealed {
    /// The key, once for the person's own devices and once for their recovery code.
    ring: Vec<u8>,
    copy: Vec<u8>,
    body: Vec<u8>,
}

/// What is in it.
#[derive(Serialize, Deserialize)]
struct Record {
    keeps: Vec<(String, Moment, Option<Vec<u8>>)>,
    rooms: Vec<Hash>,
    /// Some devices in those rooms, and where they were last.
    cards: Vec<(DeviceCard, Here)>,
}

/// The [`Trace`] of one of a person's devices, sealed to their recovery code. What others leave in the DHT for that device
/// can only be found with it, so without it a new device that takes its place would have to know where they are.
#[derive(Serialize, Deserialize)]
struct Trail {
    /// The hash of what is sealed, so that a device can tell without the recovery code whether it still counts.
    of: Hash,
    sealed: Vec<u8>,
}

/// The last copy this device made.
#[derive(Serialize, Deserialize)]
struct Mine {
    copy: Copy,
    made: i64,
    /// What is in it, and the part of it that friends should have soon.
    all: Hash,
    main: Hash,
    /// Which devices of others in each room are in it, and whether it says where they are.
    friends: HashMap<Hash, Vec<(Hash, bool)>>,
}

/// A device was removed, and the key that the others share is still the old one.
const RING_DUE: &str = "ring due";
const MINE: &str = "my copy";
/// The friends who hold it.
const WHO_HOLDS: &str = "copy holders";
/// On which of the last 32 days people were here: the last one, and a bit for each.
const DAYS: &str = "days here";

/// Chooses who holds a copy. Those who did before go on, as long as they fit. Of the others, the ones who were here on
/// more days come first. `rooms` has the other people in each room.
fn choose(
    me: &Hash,
    rooms: &[BTreeSet<Hash>],
    had: &[Hash],
    fits: impl Fn(&Hash) -> bool,
    days: impl Fn(&Hash) -> u32,
) -> Vec<Hash> {
    let all: BTreeSet<Hash> = rooms.iter().flatten().copied().collect();
    if all.len() <= HOLDERS {
        return all.into_iter().collect();
    }
    let mut out: Vec<Hash> = had.iter().filter(|w| all.contains(w) && fits(w)).copied().collect();
    let mut others: Vec<Hash> = all.into_iter().filter(|w| !out.contains(w) && fits(w)).collect();
    // Among equals, everyone chooses different ones.
    others.sort_by_cached_key(|w| (std::cmp::Reverse(days(w)), Hash::of("warble holder", &[&me.0, &w.0])));
    let mut rooms: Vec<&BTreeSet<Hash>> = rooms.iter().collect();
    rooms.sort_by_key(|r| r.len());
    for r in rooms {
        let there = out.iter().filter(|w| r.contains(w)).count();
        let more = HOLD_IN_EACH.saturating_sub(there).min(MOST_HOLDERS.saturating_sub(out.len()));
        let new: Vec<Hash> = others.iter().filter(|w| r.contains(w)).take(more).copied().collect();
        others.retain(|w| !new.contains(w));
        out.extend(new);
    }
    let more = HOLDERS.saturating_sub(out.len());
    out.extend(others.into_iter().take(more));
    out
}

/// How many devices of others in each room are in a copy.
const FRIENDS: usize = 5;

/// What friends hold may be opened years later, by any version and with nothing but the recovery code. So the first byte
/// says how the rest is written.
const FORM: u8 = 1;

const TRAIL: &[u8] = b"warble trail";
/// What the devices whose place this one takes found others by.
const OLD: &str = "old traces";

fn note_old(store: &Store, trace: Trace) -> Res {
    let mut all: Vec<Trace> = store.get(OLD)?.unwrap_or_default();
    all.retain(|t| *t != trace);
    all.insert(0, trace);
    all.truncate(8);
    Ok(store.set(OLD, &all)?)
}

/// What a copy brought that was opened with the recovery code. A device that was stolen and removed can write one, too, so
/// it waits here until a room tells whether the device that wrote it still belongs.
#[derive(Serialize, Deserialize)]
struct Found {
    by: Hash,
    number: u64,
    came: i64,
    keeps: Vec<(String, Moment, Option<Vec<u8>>)>,
}

const FOUND: &str = "copies found";
/// The numbers of the last copies that this device wrote, oldest first.
const WRITTEN: &str = "copies written";
const MOST_WRITTEN: usize = 64;
/// How long a copy that was asked for may take.
const ASKED: Duration = Duration::from_secs(600);
/// From how many devices such copies wait.
const MOST_FOUND: usize = 8;

/// Direct messages for someone who is away.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeldBag {
    room: Hash,
    /// Who they are for, and who they are from.
    to: Hash,
    from: Hash,
    keys: Vec<(Hash, Vec<u8>)>,
    body: Vec<u8>,
}

#[derive(Default)]
pub struct Hold {
    /// This person's lists changed since the last copy went out.
    pub due: bool,
    /// A device was removed, so what this person's devices share needs a new key once the removed one can't read it.
    pub ring_due: bool,
    made: Option<Instant>,
    /// Only something small changed, and this is when a new copy takes it in.
    later: Option<Instant>,
    mine: Option<Mine>,
    /// Which friends hold that copy.
    holders: Vec<Hash>,
    /// On which days people were here.
    days: HashMap<Hash, (i64, u32)>,
    /// Who still gets that copy, and when. Over a public relay it isn't sent while there may be more urgent things.
    owed: HashMap<Hash, Instant>,
    /// Up to which operation each chat was left with the bot.
    given: HashMap<Hash, Hash>,
    /// When the copies that were found were looked at last.
    sorted: Option<Instant>,
    /// When it was last seen to what a device that was taken off leaves behind.
    pub looked: Option<Instant>,
    /// Whom those copies name as blocked. Nobody gets through only because it isn't settled yet whether a copy counts.
    blocked: HashSet<Hash>,
    /// The copies this device has asked for with the recovery code, by their numbers, and when it did last.
    asked: (HashSet<u64>, Option<Instant>),
}

fn block(who: &Hash) -> String {
    format!("block/{}", who.hex())
}

fn name(who: &Hash, slot: &str) -> String {
    format!("copy {} {slot}", who.hex())
}

impl Copy {
    fn print(who: &Hash, number: u64, s: &Sealed) -> Vec<u8> {
        pack(&(who, number, Hash::of("warble copy", &[&s.ring, &s.copy, &s.body])))
    }

    fn check(&self) -> bool {
        self.by.what.person == self.who
            && self
                .by
                .what
                .key
                .check(Use::Record, &Self::print(&self.who, self.number, &self.sealed), &self.sig)
                .is_ok()
    }
}

impl Node {
    // ---- the copy that friends hold ----

    fn ring(&mut self) -> Res<[u8; 32]> {
        if let Some(r) = self.keeps.get::<[u8; 32]>("ring") {
            return Ok(r);
        }
        let r: [u8; 32] = random();
        self.keep("ring", Some(&r))?;
        Ok(r)
    }

    /// A device was removed. It must not open what is written from now on, nor write anything that the others take for theirs.
    pub fn ring_is_due(&mut self) -> Res {
        self.hold.ring_due = true;
        self.store.set(RING_DUE, &true)?;
        self.look_at_away();
        self.change_ring()
    }

    /// Makes that new key, as soon as the removed devices can't read it. Until then no copy is written.
    pub fn change_ring(&mut self) -> Res {
        let Some(p) = self.places.get(&self.account.own).filter(|_| self.hold.ring_due) else { return Ok(()) };
        if !p.room.is_in() || p.room.list().off.keys().any(|d| p.room.can_read(d)) {
            return Ok(());
        }
        self.keep("ring", Some(&random::<32>()))?;
        self.store.unset(RING_DUE)?;
        (self.hold.ring_due, self.hold.due) = (false, true);
        Ok(())
    }

    /// What the devices that this one takes the place of found others by.
    pub fn old_traces(&self) -> Vec<Trace> {
        self.store.get(OLD).ok().flatten().unwrap_or_default()
    }

    /// Everything is found again.
    pub fn forget_old_traces(&self) -> Res {
        Ok(self.store.unset(OLD)?)
    }

    fn leave_trail(&mut self) -> Res {
        let trace = pack(&self.account.trace());
        let of = Hash::of("warble trail", &[&trace]);
        let name = format!("trail/{}", self.me.device.hex());
        if self.keeps.get::<Trail>(&name).is_none_or(|t| t.of != of) {
            let sealed = seal::seal_to(&self.account.copy, TRAIL, &[&[FORM][..], &trace].concat())?;
            self.keep(&name, Some(&Trail { of, sealed }))?;
        }
        let own: Vec<String> = self.own_cards().iter().map(|c| c.what.id().hex()).collect();
        let gone: Vec<String> =
            self.keeps.all("trail/").filter(|(d, _)| !own.iter().any(|o| o == d)).map(|(d, _)| d.to_owned()).collect();
        for d in gone {
            self.keep::<Trail>(&format!("trail/{d}"), None)?;
        }
        Ok(())
    }

    /// What this device knew about its copy when it was closed.
    pub fn load_hold(&mut self) -> Res {
        let fits = |m: &Mine| m.copy.who == self.me.id && m.copy.by.what.id() == self.me.device;
        self.hold.mine = self.store.get(MINE)?.filter(fits);
        self.hold.holders = self.store.get(WHO_HOLDS)?.unwrap_or_default();
        self.hold.days = self.store.get(DAYS)?.unwrap_or_default();
        self.hold.ring_due = self.store.get(RING_DUE)?.unwrap_or_default();
        Ok(())
    }

    /// Makes a new copy for friends if what is in it changed.
    fn write_copy(&mut self) -> Res {
        self.leave_trail()?;
        let ring = self.ring()?;
        let me = self.me.id;
        let mut cards: HashMap<Hash, (DeviceCard, Here)> = HashMap::new();
        cards.insert(self.me.device, (self.me.card.what.clone(), self.here()));
        let mut rooms = vec![];
        let mut friends = HashMap::new();
        for (id, p) in &self.places {
            if p.kind == warble_sync::members::Kind::Own || !p.room.is_member(&self.me) {
                continue;
            }
            rooms.push(*id);
            let list = p.room.list();
            let mut all: Vec<_> = list.devices().filter(|(_, c)| c.person != me).collect();
            let had = self.hold.mine.as_ref().and_then(|m| m.friends.get(id)).map_or(&[][..], Vec::as_slice);
            let stays = |d: &Hash, c: &DeviceCard| had.iter().any(|(h, _)| h == d) && self.is_around(&c.person);
            // Once for each, because links come and go meanwhile.
            all.sort_by_cached_key(|(d, c)| {
                (!stays(d, c), !self.is_near(d), !self.heard.get(d).is_some_and(|h| h.open))
            });
            let mut some = vec![];
            for (d, c) in all.into_iter().take(FRIENDS) {
                let at: Option<Here> = self.store.get(&format!("at {}", d.hex()))?;
                some.push((*d, at.is_some()));
                cards.entry(*d).or_insert_with(|| (c.clone(), at.unwrap_or_default()));
            }
            some.sort();
            friends.insert(*id, some);
        }
        let mut cards: Vec<_> = cards.into_values().collect();
        cards.sort_by_key(|(c, _)| c.id());
        let r = Record { keeps: self.keeps.snapshot(), rooms, cards };
        let all = pack(&r);
        let print = |b: &[u8]| Hash::of("warble record", &[b, &pack(&self.me.card), &self.account.copy]);
        // Where someone is can also be found out in other ways, but only if the copy names them.
        let keeps: Vec<_> = r.keeps.iter().filter(|(n, ..)| !n.starts_with("read/")).collect();
        let named: Vec<_> = r.cards.iter().map(|(c, at)| (c, *at != Here::default())).collect();
        let (whole, main) = (print(&all), print(&pack(&(keeps, &r.rooms, named))));
        self.hold.later = None;
        if let Some(m) = &self.hold.mine {
            let age = clock() - m.made;
            if m.all == whole {
                return Ok(());
            }
            if m.main == main && (0..SMALL_WAITS).contains(&age) {
                self.hold.later = Some(Instant::now() + Duration::from_millis((SMALL_WAITS - age) as u64));
                return Ok(());
            }
        }
        let k = new_key();
        let sealed = Sealed {
            ring: seal::seal(&ring, &me.0, &k),
            copy: seal::seal_to(&self.account.copy, &me.0, &k)?,
            body: seal::seal(&k, &me.0, &[&[FORM][..], &all].concat()),
        };
        if sealed.body.len() > MOST {
            return Err("the copy for friends is too big".into());
        }
        let old: u64 = self.store.get("copy number")?.unwrap_or(0);
        let number = (clock().max(0) as u64).max(old + 1);
        self.store.set("copy number", &number)?;
        let mut written = self.written(old);
        written.push(number);
        written.drain(..written.len().saturating_sub(MOST_WRITTEN));
        self.store.set(WRITTEN, &written)?;
        let sig = self.me.key.sign(Use::Record, &Copy::print(&me, number, &sealed));
        let copy = Copy { who: me, number, by: self.me.card.clone(), sig, sealed };
        let mine = Mine { copy, made: clock(), all: whole, main, friends };
        self.store.set(MINE, &mine)?;
        self.hold.mine = Some(mine);
        self.choose_holders()?;
        for l in self.net.links() {
            if self.holds_mine(&l.device()) {
                self.give_copy(l.device());
            }
        }
        Ok(())
    }

    /// Whether someone is here, or was not long ago.
    fn is_around(&self, who: &Hash) -> bool {
        self.is_online(who) || clock() - self.last_seen(who) < AWAY
    }

    /// Whether a device is to have the copy of this person's own lists.
    fn holds_mine(&self, d: &Hash) -> bool {
        let holds = |w: &Hash| *w == self.me.id || self.hold.holders.contains(w);
        self.known.get(d).is_some_and(|k| holds(&k.person) && !self.is_out(&k.person, d))
    }

    /// Looks at who holds the copy. Gives those who didn't before.
    fn choose_holders(&mut self) -> Res<Vec<Hash>> {
        if self.account.bot.is_some() {
            return Ok(vec![]);
        }
        let today = clock() / DAY;
        let mut days = self.hold.days.clone();
        for w in self.net.links().iter().filter_map(|l| Some(self.known.get(&l.device())?.person)) {
            let (last, bits) = days.entry(w).or_insert((today, 0));
            *bits = bits.checked_shl((today - *last).clamp(0, 32) as u32).unwrap_or(0) | 1;
            *last = today;
        }
        days.retain(|_, (last, _)| today - *last < 32);
        if days != self.hold.days {
            self.store.set(DAYS, &days)?;
            self.hold.days = days;
        }
        let places = self.places.values().filter(|p| p.kind != warble_sync::members::Kind::Own);
        let rooms: Vec<BTreeSet<Hash>> = places
            .filter(|p| p.room.is_member(&self.me))
            .map(|p| {
                p.room.list().members.keys().filter(|w| **w != self.me.id && !self.has_blocked(w)).copied().collect()
            })
            .collect();
        let seen = |w: &Hash| {
            let (last, bits) = self.hold.days.get(w).copied().unwrap_or((today, 0));
            bits.checked_shl((today - last).clamp(0, 32) as u32).unwrap_or(0).count_ones()
        };
        let now = choose(&self.me.id, &rooms, &self.hold.holders, |w| self.is_around(w), seen);
        let new = now.iter().filter(|w| !self.hold.holders.contains(w)).copied().collect();
        if now != self.hold.holders {
            self.store.set(WHO_HOLDS, &now)?;
            self.hold.holders = now;
        }
        Ok(new)
    }

    /// Someone may have left or stayed away, so that others hold the copy from now on.
    fn give_new_holders(&mut self) -> Res {
        let new = self.choose_holders()?;
        for d in self.net.links().iter().map(|l| l.device()) {
            if self.known.get(&d).is_some_and(|k| new.contains(&k.person)) && self.holds_mine(&d) {
                self.give_copy(d);
            }
        }
        Ok(())
    }

    /// A device is to get the copy of this person's own lists. It is large, and neither through a public relay nor to
    /// everyone in a big room does much get through at once. Those who have just come into a room have more urgent things
    /// to say.
    fn give_copy(&mut self, d: Hash) {
        if self.net.link(&d).is_some_and(|l| l.is_public()) || self.net.links().len() > FEW {
            let last = self.hold.owed.values().max().copied();
            let next = last.map_or(Instant::now() + COPY_WAITS, |t| t + COPY_EACH);
            self.hold.owed.entry(d).or_insert(next);
        } else if let Some(m) = &self.hold.mine {
            self.send(&d, &Wire::Copy(Box::new(m.copy.clone())));
        }
    }

    fn give_copies(&mut self) {
        let due: Vec<Hash> = self.hold.owed.iter().filter(|(_, t)| **t <= Instant::now()).map(|(d, _)| *d).collect();
        for d in due {
            self.hold.owed.remove(&d);
            if let Some(m) = self.hold.mine.as_ref().filter(|_| self.holds_mine(&d)) {
                self.send(&d, &Wire::Copy(Box::new(m.copy.clone())));
            }
        }
    }

    /// The members of a room changed. Without someone who is in it, a new device would never find its way back there, and
    /// people make a room first and let others in afterwards.
    pub fn friends_changed(&mut self, room: &Hash) {
        let Some(p) = self.places.get(room).filter(|p| p.kind != warble_sync::members::Kind::Own) else { return };
        let list = p.room.list();
        let there = list.devices().filter(|(_, c)| c.person != self.me.id).count();
        let some = self.hold.mine.as_ref().and_then(|m| m.friends.get(room)).map_or(&[][..], Vec::as_slice);
        self.hold.due |= some.len() < there.min(FRIENDS) || some.iter().any(|(d, _)| list.device(d).is_none());
    }

    /// Somebody said where they are.
    pub fn friend_is_somewhere(&mut self, d: &Hash) {
        let named = self.hold.mine.iter().flat_map(|m| m.friends.values().flatten());
        self.hold.due |= named.into_iter().any(|(f, at)| f == d && !at);
    }

    /// Tells a device which copies there are of its person's lists.
    pub fn offer_copies(&self, d: &Hash) {
        let Some(who) = self.known.get(d).map(|k| k.person).filter(|w| !self.is_out(w, d)) else { return };
        let mut numbers: Vec<u64> = self.copies(&who).iter().map(|c| c.number).collect();
        if who == self.me.id {
            numbers.extend(self.hold.mine.as_ref().map(|m| m.copy.number));
        }
        self.send(d, &Wire::Copies { who, numbers });
    }

    fn copies(&self, who: &Hash) -> Vec<Copy> {
        self.store.all::<Copy>(&name(who, "")).unwrap_or_default().into_iter().map(|(_, c)| c).collect()
    }

    pub fn on_copies(&mut self, d: &Hash, who: Hash, numbers: &[u64]) {
        if who != self.me.id {
            return;
        }
        let known: u64 = self.store.get("copy taken").ok().flatten().unwrap_or(0);
        let mine = self.hold.mine.as_ref().map_or(0, |m| m.copy.number);
        let waits = self.store.get::<Vec<u8>>("copy seed").ok().flatten().is_some();
        if waits {
            // The one with the highest number may not count, so this device asks for all that it hasn't seen.
            let found: Vec<Found> = self.store.get(FOUND).ok().flatten().unwrap_or_default();
            let new = |n: &&u64| **n > known && !found.iter().any(|f| f.number == **n);
            for n in numbers.iter().filter(new).take(4) {
                self.hold.asked.0.insert(*n);
                self.hold.asked.1 = Some(Instant::now());
                self.send(d, &Wire::WantCopy { who, number: *n });
            }
        } else if let Some(n) = numbers.iter().max().filter(|n| **n > known.max(mine)) {
            self.send(d, &Wire::WantCopy { who, number: *n });
        } else if let Some(number) = self.before_this(numbers, known) {
            self.send(d, &Wire::WantCopy { who, number });
        }
        if let Err(e) = self.choose_holders() {
            tracing::warn!("who holds the copy for friends isn't settled: {e}");
        }
        // Another device of this person may have given it a newer one.
        if mine > numbers.iter().copied().max().unwrap_or(0) && self.holds_mine(d) {
            self.give_copy(*d);
        }
    }

    /// The numbers of the last copies that this device wrote. Before there was a list of them, only the last was noted.
    fn written(&self, last: u64) -> Vec<u64> {
        let all: Vec<u64> = self.store.get(WRITTEN).ok().flatten().unwrap_or_default();
        if all.is_empty() { vec![last] } else { all }
    }

    /// The newest copy that came after one of this device's own and that it knows nothing of. It wrote that one itself if
    /// its files were set back to an older state since, and then only this copy tells what its person did in between, such
    /// as joining a room or blocking someone. Another device of theirs that is here tells all that itself.
    fn before_this(&self, numbers: &[u64], known: u64) -> Option<u64> {
        if self.own_cards().iter().any(|c| self.net.link(&c.what.id()).is_some()) {
            return None;
        }
        let written = self.written(self.store.get("copy number").ok().flatten().unwrap_or(0));
        let first = written.first().copied().unwrap_or(0);
        numbers.iter().copied().filter(|n| *n > known.max(first) && !written.contains(n)).max()
    }

    pub fn on_want_copy(&mut self, d: &Hash, who: Hash, number: u64) -> Res {
        // Only that person's own devices get it.
        if self.known.get(d).is_some_and(|k| k.person == who) {
            let mut all = self.copies(&who);
            all.extend(self.hold.mine.as_ref().map(|m| m.copy.clone()).filter(|c| c.who == who));
            if let Some(c) = all.into_iter().find(|c| c.number == number) {
                self.send(d, &Wire::Copy(Box::new(c)));
            }
        }
        Ok(())
    }

    pub fn on_copy(&mut self, d: &Hash, c: Copy) -> Res {
        // A device that was taken off may still have the key that its person's devices share.
        if self.wrote_too_late(&c.who, &c.by.what.id(), c.number as i64) {
            return Ok(());
        }
        if c.who == self.me.id {
            return self.take_copy(c);
        }
        // A friend's own device brings the newest.
        let from = self.known.get(d).is_some_and(|k| k.person == c.who);
        let device = c.by.what.id();
        let real = self
            .places
            .values()
            .any(|p| p.room.list().members.get(&c.who).is_some_and(|m| m.devices.contains_key(&device)));
        if !from || !real || pack(&c).len() > MOST + 65_536 || !c.check() || c.number > (clock() + DAY) as u64 {
            return Ok(());
        }
        let newest: Option<Copy> = self.store.get(&name(&c.who, "new"))?;
        if newest.is_some_and(|n| n.number >= c.number) {
            return Ok(());
        }
        // The first one of each month stays for the next, in case a thief saves an empty one.
        let slot = format!("m{}", (c.number as i64 / MONTH) % 2);
        let old: Option<Copy> = self.store.get(&name(&c.who, &slot))?;
        if old.is_none_or(|o| o.number as i64 / MONTH != c.number as i64 / MONTH) {
            self.store.set(&name(&c.who, &slot), &c)?;
        }
        Ok(self.store.set(&name(&c.who, "new"), &c)?)
    }

    /// Takes in a copy of this person's own lists that someone held.
    fn take_copy(&mut self, c: Copy) -> Res {
        self.hold.asked.0.remove(&c.number);
        let person = c.by.check(&self.me.person.identity, Use::Device).is_ok();
        let waits = self.store.get::<Vec<u8>>("copy seed")?;
        let known: u64 = self.store.get("copy taken")?.unwrap_or(0);
        // With a number from far ahead, no other would count any more.
        let fine = person && c.check() && c.number <= (clock() + DAY) as u64;
        let (me, by) = (self.me.id, c.by.what.id());
        if !fine || c.number <= known || self.wrote_too_late(&me, &by, c.number as i64) {
            return Ok(());
        }
        let open = |k: Option<Vec<u8>>| -> Option<Record> {
            let k: [u8; 32] = k?.try_into().ok()?;
            unpack_open(seal::open(&k, &me.0, &c.sealed.body).ok()?.strip_prefix(&[FORM])?).ok()
        };
        let ring = self.keeps.get::<[u8; 32]>("ring");
        let r = open(ring.and_then(|r| seal::open(&r, &me.0, &c.sealed.ring).ok()));
        let words = waits.and_then(|s| <[u8; 64]>::try_from(s).ok()).map(seal::Box::from_seed);
        let Some(words) = words else {
            let Some(r) = r else { return Ok(()) };
            self.store.set("copy taken", &c.number)?;
            self.take_copied(r.keeps, by)?;
            // Now the friends are to hold both together.
            self.hold.due = true;
            return self.lost(&r.rooms, r.cards);
        };
        let Some(r) = r.or_else(|| open(words.open(&me.0, &c.sealed.copy).ok())) else { return Ok(()) };
        for (name, _, v) in &r.keeps {
            if let (true, Some(v)) = (name.starts_with("trail/"), v)
                && let Ok(t) = unpack_open::<Trail>(v)
                && let Some(trace) =
                    words.open(TRAIL, &t.sealed).ok().and_then(|s| unpack_open(s.strip_prefix(&[FORM])?).ok())
            {
                note_old(&self.store, trace)?;
            }
        }
        // It may say where the rooms are. Everything else waits until one of them tells who wrote it.
        self.lost(&r.rooms, r.cards)?;
        let mut found: Vec<Found> = self.store.get(FOUND)?.unwrap_or_default();
        let came = found.iter().find(|f| f.by == by).map_or_else(clock, |f| f.came);
        if found.iter().any(|f| f.by == by && f.number >= c.number) {
            return self.sort_found();
        }
        found.retain(|f| f.by != by);
        found.push(Found { by, number: c.number, came, keeps: r.keeps });
        found.sort_by_key(|f| std::cmp::Reverse((self.belongs(&f.by), f.number)));
        found.truncate(MOST_FOUND);
        self.store.set(FOUND, &found)?;
        self.sort_found()
    }

    /// Whether a room knows a device as one of this person's, or knows that it went on with a new key.
    fn belongs(&self, d: &Hash) -> bool {
        self.places.values().any(|p| {
            let l = p.room.list();
            let has = l.members.get(&self.me.id).is_some_and(|m| m.devices.contains_key(d));
            has || l.off.get(d).is_some_and(|o| o.moved)
        })
    }

    /// Takes in the newest of the copies that were found by a device that still belongs. If no room ever tells, it counts
    /// after a day.
    pub fn sort_found(&mut self) -> Res {
        self.hold.sorted = Some(Instant::now());
        if self.hold.asked.1.is_none_or(|t| t.elapsed() > ASKED) {
            self.hold.asked.0.clear();
        }
        let known: u64 = self.store.get("copy taken")?.unwrap_or(0);
        // One was taken in, and no newer one came or is on its way, so the key for them has done its work.
        if known > 0 && self.store.get::<Vec<u8>>("copy seed")?.is_some() {
            let first: i64 = self.store.get("copy taken at")?.unwrap_or_else(clock);
            self.store.set("copy taken at", &first)?;
            let over = !(0..SEED_STAYS).contains(&(clock() - first));
            if over && !self.hold.asked.0.iter().any(|n| *n > known) {
                self.store.unset("copy seed")?;
            }
        }
        let Some(mut found) = self.store.get::<Vec<Found>>(FOUND)? else { return Ok(()) };
        let me = self.me.id;
        found.retain(|f| !self.wrote_too_late(&me, &f.by, f.number as i64));
        // A thief with the identity key can make up devices that nobody ever removed. So a room that has this person in it
        // has the say, and a day is only enough while there is none.
        let mut rooms = self.places.values().filter(|p| p.kind != warble_sync::members::Kind::Own);
        let alone = !rooms.any(|p| p.room.list().members.contains_key(&me));
        let counts = |f: &Found| self.belongs(&f.by) || alone && clock() - f.came > DAY;
        let Some(i) = found.iter().position(counts) else {
            if known > 0 {
                return self.block_for_now(HashSet::new());
            }
            let names = found.iter().flat_map(|f| &f.keeps).filter(|(.., v)| v.is_some());
            return self.block_for_now(names.filter_map(|(n, ..)| hash(n.strip_prefix("block/")?)).collect());
        };
        let f = found.swap_remove(i);
        // Newer ones may still turn out to count.
        found.retain(|o| o.number > f.number);
        self.store.set("copy taken", &f.number.max(known))?;
        self.store.set(FOUND, &found)?;
        self.take_copied(f.keeps, f.by)?;
        self.sort_found()
    }

    fn block_for_now(&mut self, who: HashSet<Hash>) -> Res {
        let was = std::mem::replace(&mut self.hold.blocked, who);
        let changed: Vec<Hash> = was.symmetric_difference(&self.hold.blocked).copied().collect();
        changed.iter().try_for_each(|w| self.after_keep(&block(w), Says { by: self.me.device, place: None }))
    }

    /// Whether this person blocked someone, as far as is known.
    pub fn has_blocked(&self, who: &Hash) -> bool {
        let name = block(who);
        self.keeps.get(&name) == Some(true) || self.hold.blocked.contains(who) && !self.keeps.was_set(&name)
    }

    /// Notes rooms that this device still has to find its way back into.
    fn lost(&mut self, rooms: &[Hash], cards: Vec<(DeviceCard, Here)>) -> Res {
        let left = |r: &Hash| self.keeps.get::<i64>(&format!("left/{}", r.hex())).is_some();
        let new: Vec<Hash> = rooms.iter().filter(|r| !self.places.contains_key(r) && !left(r)).copied().collect();
        if new.is_empty() {
            return Ok(());
        }
        let mut lost: Vec<Hash> = self.store.get("lost rooms")?.unwrap_or_default();
        let more: Vec<Hash> = new.into_iter().filter(|r| !lost.contains(r)).collect();
        if !more.is_empty() {
            self.look_again();
        }
        lost.extend(more);
        self.store.set("lost rooms", &lost)?;
        let mut old: Vec<DeviceCard> = self.store.get("lost cards")?.unwrap_or_default();
        for (c, at) in cards {
            let d = c.id();
            self.store.set(&format!("at {}", d.hex()), &at)?;
            if !old.iter().any(|o| o.id() == d) {
                old.push(c);
            }
        }
        Ok(self.store.set("lost cards", &old)?)
    }

    pub fn hold_tick(&mut self) -> Res {
        self.hold.due |= self.hold.later.is_some_and(|t| t <= Instant::now());
        if self.hold.due
            && !self.hold.ring_due
            && self.account.bot.is_none()
            && self.hold.made.is_none_or(|t| t.elapsed() > Duration::from_secs(30))
        {
            (self.hold.due, self.hold.made) = (false, Some(Instant::now()));
            self.write_copy()?;
        }
        self.give_copies();
        if self.hold.sorted.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.sort_found()?;
            self.give_new_holders()?;
        }
        if self.hold.looked.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.hold.looked = Some(Instant::now());
            self.change_ring()?;
            self.away_tick()?;
        }
        self.leave_with_bots()
    }

    // ---- direct messages that wait with a bot ----

    /// Tells everyone in a direct message which bot holds them while this person is away.
    pub fn tell_holder(&mut self) -> Res {
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            self.tell_holder_to(&id)?;
        }
        Ok(())
    }

    /// The same for one direct message, which may be new.
    pub fn tell_holder_to(&mut self, room: &Hash) -> Res {
        let value = self.keeps.get::<Hash>("holds").map(|b| pack(&b));
        let p = &self.places[room];
        if p.is_direct() && p.room.is_member(&self.me) && (value.is_some() || self.holder(room, &self.me.id).is_some())
        {
            self.say(room, &What::Keep { name: "holds".into(), value })?;
        }
        Ok(())
    }

    /// The bot that holds messages for the other person of a direct message.
    fn holder(&self, room: &Hash, who: &Hash) -> Option<Hash> {
        let p = self.places.get(room)?;
        let all = self.store.of_kind(p.room.n, OpKind::Keep).ok()?;
        let last = all.into_iter().rev().find(|o| p.room.person_of(&o.link.by) == Some(*who))?;
        match last.what? {
            What::Keep { name, value: Some(v) } if name == "holds" => unpack_open(&v).ok(),
            _ => None,
        }
    }

    fn leave_with_bots(&mut self) -> Res {
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            let p = &self.places[&id];
            let Some(who) = p.with(&self.me.id) else { continue };
            if self.is_online(&who) || self.now - p.room.newest().ms < 4000 {
                continue;
            }
            let Some(bot) = self.holder(&id, &who) else { continue };
            let owned = self.places.values().any(|p| {
                let m = p.room.list().members.get(&bot).and_then(|m| m.bot.clone());
                m.is_some_and(|b| b.owner == who)
            });
            let device =
                self.known.iter().find(|(d, k)| k.person == bot && self.net.link(d).is_some()).map(|(d, _)| *d);
            let (Some(d), true) = (device, owned) else { continue };
            let Some((ops, b)) = p.room.parcel(cx!(self))? else { continue };
            let last = *ops.last().expect("a parcel is never empty");
            if self.hold.given.get(&id) == Some(&last) || b.len() > BAG {
                continue;
            }
            let k = new_key();
            let list = p.room.list().clone();
            let mut keys = vec![];
            for (d, c) in list.members.get(&who).iter().flat_map(|m| &m.devices) {
                keys.push((*d, seal::seal_to(&c.inbox, &id.0, &k)?));
            }
            let bag = HeldBag { room: id, to: who, from: self.me.device, keys, body: seal::seal(&k, &id.0, &b) };
            self.send(&d, &Wire::Hold(bag));
            self.hold.given.insert(id, last);
            let n = self.places[&id].room.n;
            for h in &ops {
                self.store.set(&format!("held {n} {}", h.hex()), &false)?;
            }
            self.dirty.chats.insert(id);
        }
        Ok(())
    }

    pub fn on_hold(&mut self, d: &Hash, b: HeldBag) -> Res {
        if b.to == self.me.id {
            let Some((_, k)) = b.keys.iter().find(|(x, _)| *x == self.me.device) else { return Ok(()) };
            let k = account::inbox(&self.account.device).open(&b.room.0, k)?;
            let k: [u8; 32] = k.try_into().map_err(|_| Fail::from("it makes no sense"))?;
            let plain = seal::open(&k, &b.room.0, &b.body)?;
            self.wake(&b.room)?;
            let cx = cx!(self);
            let Some(p) = self.places.get_mut(&b.room) else { return Ok(()) };
            let ops = p.room.take_parcel(cx, &plain)?;
            self.send(d, &Wire::Held { room: b.room, ops });
            return Ok(());
        }
        // A bot holds messages for its owner and nobody else.
        if self.account.bot == Some(b.to) && b.body.len() <= BAG + 65_536 && b.from == *d {
            let key = format!("bag {} {}", b.room.hex(), b.from.hex());
            if self.store.all::<HeldBag>("bag ")?.len() < BAGS {
                self.store.set(&key, &b)?;
            }
            for l in self.net.links() {
                self.hand_over_held(&l.device())?;
            }
        }
        Ok(())
    }

    /// Hands what waits here to the one it is for.
    pub fn hand_over_held(&mut self, d: &Hash) -> Res {
        if self.account.bot.is_none() || self.is_shut_out(d) {
            return Ok(());
        }
        let who = self.known.get(d).map(|k| k.person);
        for (_, b) in self.store.all::<HeldBag>("bag ")? {
            if who == Some(b.to) {
                self.send(d, &Wire::Hold(b));
            }
        }
        for (key, (room, ops)) in self.store.all::<(Hash, Vec<Hash>)>("handed ")? {
            if key.ends_with(&d.hex()) {
                self.send(d, &Wire::Held { room, ops });
                self.store.unset(&key)?;
            }
        }
        Ok(())
    }

    /// They have arrived.
    pub fn on_held(&mut self, d: &Hash, room: Hash, ops: &[Hash]) -> Res {
        let who = self.known.get(d).map(|k| k.person);
        if self.account.bot.is_some() && who == self.account.bot {
            for (key, b) in self.store.all::<HeldBag>(&format!("bag {} ", room.hex()))? {
                self.store.unset(&key)?;
                let note = Wire::Held { room, ops: ops.to_vec() };
                if self.net.link(&b.from).is_some() {
                    self.send(&b.from, &note);
                } else {
                    self.store.set(&format!("handed {}", b.from.hex()), &(room, ops.to_vec()))?;
                }
            }
            return Ok(());
        }
        let Some(p) = self.places.get(&room) else { return Ok(()) };
        for h in ops {
            let key = format!("held {} {}", p.room.n, h.hex());
            if self.store.get::<bool>(&key)?.is_some() {
                self.store.set(&key, &true)?;
            }
        }
        self.dirty.chats.insert(room);
        Ok(())
    }

    // ---- backup files ----

    pub fn weigh(&self) -> Res {
        let size = std::fs::metadata(self.dir.join("warble.db"))?.len();
        self.tell(Event::Weighed(size));
        Ok(())
    }

    pub fn export(&mut self, path: PathBuf, history: bool, pass: Option<Zeroizing<String>>) -> Res {
        let s = self.secrets()?;
        // The backup doesn't hold the code, so nobody would have it once this device is gone.
        if s.master.is_some() {
            return Err("save the recovery code first".into());
        }
        if pass.is_none() && !self.is_code_saved() {
            return Err("nobody has the recovery code, so the backup needs a passphrase".into());
        }
        let key: [u8; 32] = random();
        let temp = Temp::new(&self.dir, "backup");
        let b = Backup { secrets: s, person: self.me.person.clone() };
        let (at, here) = (format!("at {}", self.me.device.hex()), self.here());
        // With years of messages this takes a while, and meanwhile everything else goes on.
        let store = self.store.beside()?;
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let copy = || -> Res<Lock> {
                let lock = match &pass {
                    Some(p) => Lock::Passphrase(vault::lock(p, FILE, &key, Cost::STANDARD)?),
                    None => Lock::Words(seal::seal(&b.secrets.backup, FILE, &key)),
                };
                let other = Store::open(&temp.0, &key)?;
                other.is_for_now()?;
                copy_for_backup(&store, &other, history)?;
                other.set("backup", &b)?;
                other.set(&at, &here)?;
                Ok(lock)
            };
            let r = copy();
            drop(store);
            let r = r.and_then(|lock| write_backup(&path, &temp.0, &key, &lock));
            drop(temp);
            if let Err(e) = &r {
                tracing::warn!("the backup couldn't be written: {e}");
            }
            let _ = out.send(Event::Exported(r.map_err(|e| e.to_string())));
        });
        Ok(())
    }

    /// Takes in the rooms and the history of a backup file while someone is signed in.
    pub fn bring_back(&self, path: PathBuf, secret: Zeroizing<String>) {
        let (dir, jobs) = (self.dir.clone(), self.jobs.clone());
        tokio::task::spawn_blocking(move || {
            let old = Opened::new(&dir, &path, &secret);
            jobs.run(move |n| {
                let r = old
                    .map_err(|e| {
                        let why = wrong(&e);
                        (e, why)
                    })
                    .and_then(|old| {
                        let Ok(Some(b)) = old.store().get::<Backup>("backup") else {
                            return Err(("that is not a backup of Warble".into(), "damaged"));
                        };
                        if b.person.id() != n.me.id {
                            return Err(("it belongs to someone else".into(), "person"));
                        }
                        n.take_in(old.store()).map_err(|e| (e, "damaged"))
                    });
                if let Err((e, _)) = &r {
                    tracing::warn!("the backup can't be taken in: {e}");
                }
                n.tell(Event::Restored(r.map_err(|(_, why)| why)));
            });
        });
    }

    fn take_in(&mut self, old: &Store) -> Res {
        let was = Account::load(old)?.ok_or("that is not a backup of Warble")?;
        let left = |r: &Hash| self.keeps.get::<i64>(&format!("left/{}", r.hex())).is_some();
        let mut keeps: Vec<(String, Moment, Option<Vec<u8>>)> = vec![];
        for (name, (at, value)) in old.all::<(Moment, Option<Vec<u8>>)>("copied ")? {
            keeps.push((name.trim_start_matches("copied ").to_owned(), at, value));
        }
        let (mut rooms, mut cards) = (vec![], vec![]);
        self.store.together(|| -> Res {
            for (n, id) in old.rooms()? {
                if id == was.own && id != self.account.own {
                    for op in old.of_kind(n, OpKind::Keep)? {
                        if let Some(What::Keep { name, value }) = op.what {
                            keeps.push((name, op.link.at, value));
                        }
                    }
                } else if !left(&id) && self.store.take_room(old, n, &id)? {
                    rooms.push(id);
                    cards.extend(devices(old, &was.me()?, n, id)?);
                }
            }
            Ok(())
        })?;
        self.take_copied(keeps, self.me.device)?;
        let mut there = vec![];
        for c in cards {
            let at = old.get(&format!("at {}", c.id().hex()))?.unwrap_or_default();
            there.push((c, at));
        }
        self.lost(&rooms, there)?;
        note_old(&self.store, was.trace())?;
        rooms.extend(self.again.iter().filter(|r| !rooms.contains(r)).copied().collect::<Vec<_>>());
        self.store.set("begin again in", &rooms)?;
        // The rooms are read from the database anew before anything else is written to it.
        self.end = Some(End::Again);
        Ok(())
    }
}

#[cfg(fuzzing)]
pub(crate) fn junk(b: &[u8]) {
    let _ = unpack::<Copy>(b);
    let _ = unpack::<Record>(b);
    let _ = unpack::<HeldBag>(b);
    let _ = unpack::<Lock>(b);
    let _ = unpack::<Backup>(b);
}

const FILE: &[u8] = b"warble backup";
const MAGIC: &[u8] = b"WARBLE1\n";

/// What opens a backup.
#[derive(Serialize, Deserialize)]
enum Lock {
    Passphrase(Locked),
    /// The key that comes from the recovery code.
    Words(Vec<u8>),
}

#[derive(Serialize, Deserialize)]
struct Backup {
    secrets: Secrets,
    person: warble_crypto::identity::Person,
}

/// Whether a backup asks for a passphrase. The others open with the recovery code. Nothing if it is no backup.
pub fn asks_for_passphrase(path: &Path) -> Option<bool> {
    let read = || -> Res<bool> {
        let mut f = std::fs::File::open(path)?;
        let (mut magic, mut n) = ([0; MAGIC.len()], [0; 4]);
        f.read_exact(&mut magic)?;
        f.read_exact(&mut n)?;
        let n = u32::from_be_bytes(n) as usize;
        if magic != *MAGIC || n > 1 << 16 {
            return Err("this is no backup of Warble".into());
        }
        let mut head = vec![0; n];
        f.read_exact(&mut head)?;
        Ok(matches!(unpack(&head)?, Lock::Passphrase(_)))
    };
    read().ok()
}

/// Copies what belongs in a backup. The keys of the rooms, the secret of another device's address and who lacks the one of
/// this device are of use to nobody but this device, or to a thief.
fn copy_for_backup(store: &Store, other: &Store, history: bool) -> Res {
    store.copy_without_keys(other, history)?;
    for k in ["kept", crate::doors::BEFORE, crate::doors::STRANGE, crate::doors::TRACED] {
        other.unset(k)?;
    }
    // What was put away isn't in it, so the keys for that stay here, too.
    for name in other.names()?.iter().filter(|n| n.starts_with(crate::away::AWAY)) {
        other.unset(name)?;
    }
    if !history {
        // The messages come back in other rows.
        for (name, _) in other.all::<(i64, i64)>(crate::chat::READING)? {
            other.unset(&name)?;
        }
    }
    Ok(())
}

/// A copy of the database that only lasts as long as a backup is written or read, however that ends.
struct Temp(PathBuf);

impl Temp {
    fn new(dir: &Path, what: &str) -> Self {
        Self(dir.join(format!("{what}-{}.tmp", data_encoding::HEXLOWER.encode(&random::<8>()))))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        // SQLite has files of its own beside it while it is open, and they stay if it ends badly.
        for more in ["", "-journal", "-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(more);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Removes the copies that a backup was made of or read from, if Warble was closed in the middle of it.
pub fn sweep(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name();
        let name = name.to_string_lossy();
        if ["backup-", "restore-"].iter().any(|s| name.starts_with(s)) && name.contains(".tmp") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// Writes a backup. When this is done, it is on the disk or the stick for good, and an older one of the same name was
/// there until then.
fn write_backup(path: &Path, db: &Path, key: &[u8; 32], lock: &Lock) -> Res {
    let half = path.with_extension("part");
    let write = || -> Res {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&half)?);
        let head = pack(lock);
        out.write_all(MAGIC)?;
        out.write_all(&(head.len() as u32).to_be_bytes())?;
        out.write_all(&head)?;
        warble_crypto::file::seal(key, std::io::BufReader::new(std::fs::File::open(db)?), &mut out)?;
        out.flush()?;
        drop(out);
        Ok(crate::files::put(&half, path)?)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&half);
    })
}

/// The database out of a backup file. The copy it is read from goes away with it.
struct Opened {
    /// It closes before its file goes away.
    store: Store,
    _temp: Temp,
}

impl Opened {
    /// Opens a backup with the recovery code or the passphrase.
    fn new(dir: &Path, path: &Path, secret: &str) -> Res<Self> {
        let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
        let mut magic = [0; 8];
        f.read_exact(&mut magic)?;
        let mut n = [0; 4];
        f.read_exact(&mut n)?;
        let n = u32::from_be_bytes(n) as usize;
        if magic != MAGIC || n > 65_536 {
            return Err("that is not a backup of Warble".into());
        }
        let mut head = vec![0; n];
        f.read_exact(&mut head)?;
        let key = match unpack::<Lock>(&head)? {
            Lock::Passphrase(l) => vault::unlock(secret, FILE, &l)?.to_vec(),
            Lock::Words(b) => seal::open(&Master::from_words(secret)?.backup(), FILE, &b)?,
        };
        let key: [u8; 32] = key.try_into().map_err(|_| Fail::from("that is not a backup of Warble"))?;
        let temp = Temp::new(dir, "restore");
        let mut out = std::io::BufWriter::new(std::fs::File::create(&temp.0)?);
        warble_crypto::file::open(&key, f, &mut out)?;
        out.flush()?;
        drop(out);
        Ok(Self { store: Store::open(&temp.0, &key)?, _temp: temp })
    }

    fn store(&self) -> &Store {
        &self.store
    }
}

/// Why a backup file doesn't open.
pub fn wrong(e: &Fail) -> &'static str {
    match e {
        Fail::Old => "old",
        Fail::Newer => "newer",
        _ => "secret",
    }
}

/// Comes back from a backup file, with the recovery code or the passphrase.
pub fn restore(c: &Config, store: &Store, path: &Path, secret: &str) -> Res {
    take_over(store, Opened::new(&c.dir, path, secret)?.store())
}

/// The devices in the rooms of a database, which know the way back into them. The person's own count, too: what is lost
/// may still be online, and since then friends may have moved to devices that only it knows.
fn devices(store: &Store, me: &Me, n: i64, id: Hash) -> Res<Vec<DeviceCard>> {
    let r = Room::open(Cx { store, me, now: clock(), tick: ticks() }, n, id)?;
    Ok(r.list().devices().map(|(_, c)| c.clone()).collect())
}

/// Goes on with someone's old database as a new device.
fn take_over(store: &Store, old: &Store) -> Res {
    let b: Backup = old.get("backup")?.ok_or("that is not a backup of Warble")?;
    let was = Account::load(old)?.ok_or("that is not a backup of Warble")?;
    // Older backups still have the keys of the rooms in them.
    old.copy_without_keys(store, true)?;
    store.unset("backup")?;
    store.set_files_away()?;
    // What the person's devices kept in common is taken along. Their old group may have nobody left in it.
    let rooms = store.rooms()?;
    let mut cards: Vec<DeviceCard> = vec![];
    let mut lost = vec![];
    let trace = was.trace();
    let mut a = Account::new(b.person, &b.secrets.key(), was.copy, clock());
    let me = a.me()?;
    for (n, id) in rooms {
        if id == was.own {
            for op in store.of_kind(n, OpKind::Keep)? {
                if let Some(What::Keep { name, value }) = op.what {
                    store.set(&format!("copied {name}"), &(op.link.at, value))?;
                }
            }
            store.drop_room(n)?;
            continue;
        }
        if let Ok(l) = devices(store, &me, n, id) {
            cards.extend(l);
            lost.push(id);
        }
    }
    a.own = Node::start_own(store, &me, clock())?;
    store.set("begin again", &true)?;
    store.set("lost rooms", &lost)?;
    cards.sort_by_key(|c| (c.id(), std::cmp::Reverse(c.version)));
    cards.dedup_by_key(|c| c.id());
    store.set("lost cards", &cards)?;
    note_old(store, trace)?;
    for name in ["port", "relay port", "copy number", WRITTEN, MINE, WHO_HOLDS, crate::own::FORMER] {
        store.unset(name)?;
    }
    account::keep(store, &Kept::lock(&b.secrets, None)?)?;
    a.save(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_holds_no_secrets_of_this_device() {
        let here = Store::in_memory().unwrap();
        let n = here.add_room(&Hash([1; 48])).unwrap();
        here.save_group(n, &[(b"a name".to_vec(), Some(b"a key".to_vec()))]).unwrap();
        let secret = ["kept", "linked by", "strange to", "gave trace", "put away 01"];
        secret.iter().for_each(|k| here.set(k, &7u8).unwrap());
        here.set("theme", &7u8).unwrap();
        for history in [true, false] {
            let other = Store::in_memory().unwrap();
            copy_for_backup(&here, &other, history).unwrap();
            assert!(other.group(n).unwrap().is_empty(), "the keys of a room are in the backup");
            for k in secret {
                assert_eq!(other.get::<u8>(k).unwrap(), None, "{k}");
            }
            assert_eq!(other.get::<u8>("theme").unwrap(), Some(7));
            assert_eq!(other.rooms().unwrap().len(), 1);
        }
        assert!(!here.group(n).unwrap().is_empty());
    }

    #[test]
    fn nothing_stays_of_a_copy_that_fails() {
        let dir = std::env::temp_dir().join(format!("warble-copy-{}", data_encoding::HEXLOWER.encode(&random::<8>())));
        std::fs::create_dir_all(&dir).unwrap();
        let half = || -> Res {
            let temp = Temp::new(&dir, "backup");
            let _open = Store::open(&temp.0, &[7; 32])?;
            assert!(temp.0.exists());
            Err("the disk is full".into())
        };
        assert!(half().is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn people(n: std::ops::Range<u8>) -> BTreeSet<Hash> {
        n.map(|i| Hash([i; 48])).collect()
    }

    #[test]
    fn a_few_friends_hold_a_copy() {
        let me = Hash([255; 48]);
        let pick =
            |rooms: &[BTreeSet<Hash>], had: &[Hash]| choose(&me, rooms, had, |_| true, |w| u32::from(w.0[0] == 77));
        // With few friends, all of them do, whether they are here or not.
        let few = [people(0..9), people(5..HOLDERS as u8)];
        assert_eq!(choose(&me, &few, &[], |_| false, |_| 0).len(), HOLDERS);

        // The big room doesn't push out the small ones, and who is here often comes first.
        let many = [people(0..200), people(200..204), people(204..205)];
        let first = pick(&many, &[]);
        assert_eq!(first.len(), HOLDERS);
        assert!(first.contains(&Hash([77; 48])) && first.contains(&Hash([204; 48])));
        assert_eq!(first.iter().filter(|w| many[1].contains(w)).count(), HOLD_IN_EACH);

        // They stay, whoever else comes. Only the one who is gone is replaced.
        assert_eq!(pick(&[people(0..220), many[1].clone(), many[2].clone()], &first), first);
        let gone = first[0];
        let next = choose(&me, &many, &first, |w| *w != gone, |_| 0);
        assert_eq!(next.len(), HOLDERS);
        assert!(!next.contains(&gone) && first[1..].iter().all(|w| next.contains(w)));

        // Many small rooms get some in each, up to a limit.
        let rooms: Vec<_> = (0..50).map(|i| people(i * 4..i * 4 + 4)).collect();
        assert_eq!(pick(&rooms, &[]).len(), MOST_HOLDERS);
        // Not everybody picks the same people out of a big room.
        assert_ne!(choose(&Hash([254; 48]), &many, &[], |_| true, |_| 0), choose(&me, &many, &[], |_| true, |_| 0));
    }
}
