// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The secrets of the places where the members of big rooms find each other. [`warble_net::Net::gather`] tells what those
//! are for.
//!
//! A secret only goes over links, to devices on the member list. It counts for as long as nobody is taken off that list, and
//! then those who are online make a new one. Whoever was away at that moment gets it with their next link. Until then the
//! records that two devices leave for each other bring them together, only slower.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::debug;
use warble_crypto::hybrid::Signature;
use warble_crypto::pair::{self, Side};
use warble_crypto::{Hash, derive, random};
use warble_net::{Here, Net, Talk, Visit};
use warble_sync::members::{List, SignedChange};
use warble_sync::store::Store;

use crate::Res;
use crate::doors::{BIG, Knock, SMALL, TURN, hear, say};
use crate::node::{FEW, Jobs, Node};
use crate::own::hash;
use crate::wire::Wire;

/// How often someone without any link in a room looks there, at first and later.
const FIRST: [u64; 3] = [6, 12, 25];
const ALONE: u64 = 50;
/// The same in a small room, where they find each other without it. But it may have grown while this device was away.
const SMALL_ROOM: u64 = 300;
/// With many such rooms, each has its turn less often.
const EACH: u64 = 6;
/// A few of those who are linked with each other see to it that they are found there, and look whether someone is there
/// whom none of them has a link to. They also hand the secret on.
const KEEPERS: usize = 2;
const KEEP: Duration = Duration::from_secs(30 * 60);
/// How many rooms are looked after at once.
const AT_ONCE: usize = 3;
/// How many of those who are there are called because of it. Whoever is linked tells about the others.
const CALLED: usize = 6;
/// Nobody is called again because of the same entry for this long.
const SAME: Duration = Duration::from_secs(40);
/// How long to wait for a secret that someone else may have before there is a new one.
const SECOND: Duration = Duration::from_secs(5);
/// Someone who knows this device lets it in within this time. Otherwise they may not know it yet.
const KNOWS: Duration = Duration::from_millis(1500);
/// How long a member list may take on a slow line.
const LONG: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Spot {
    /// What stands for everyone who was taken off the list before it was made.
    mark: Hash,
    secret: [u8; 32],
}

#[derive(Default)]
pub struct Spots {
    all: HashMap<Hash, Spot>,
    /// One that someone else has, whose list says something else. Mine may only be behind.
    other: HashMap<Hash, Spot>,
    /// Since when there is someone to share one with in a room that has none.
    without: HashMap<Hash, Instant>,
    /// What was handed on to whom over the links that are there.
    told: HashMap<(Hash, Hash), Spot>,
    /// How often this device looked there without a link, when it does next, and whether it had none the last time.
    next: HashMap<Hash, (usize, Instant, bool)>,
    /// Who was called because of it, and where.
    called: HashMap<[u8; 32], (Instant, Here)>,
    /// Where this device is looking right now.
    going: HashSet<Hash>,
    /// There is something to do now.
    pub due: bool,
}

fn name(room: &Hash) -> String {
    format!("spot {}", room.hex())
}

/// Stands for all changes that took a device off the list. Nobody can know it before those are made, so nobody can hand out
/// a secret that outlasts their own removal.
fn mark(l: &List) -> Hash {
    let all: BTreeSet<&Hash> = l.ends.values().chain(l.off.values().map(|o| &o.change)).collect();
    Hash::of("warble who was taken off", &all.iter().map(|h| &h.0[..]).collect::<Vec<_>>())
}

impl Spots {
    pub fn load(store: &Store) -> Res<Self> {
        let all = store.all::<Spot>("spot ")?;
        let all = all.into_iter().filter_map(|(n, s)| Some((hash(n.strip_prefix("spot ").unwrap_or(&n))?, s)));
        Ok(Self { all: all.collect(), ..Self::default() })
    }
}

impl Node {
    /// The devices in a room that this one has a link to, without those of its own person.
    fn others_in(&self, l: &List) -> Vec<Hash> {
        l.members
            .iter()
            .filter(|(p, _)| **p != self.me.id)
            .flat_map(|(_, m)| m.devices.keys())
            .filter(|d| self.net.link(d).is_some())
            .copied()
            .collect()
    }

    /// A new link may be to someone who has lost what they had.
    pub fn forget_spots(&mut self, d: &Hash) {
        self.spots.told.retain(|(_, to), _| to != d);
        self.spots.due = true;
    }

    fn set_spot(&mut self, room: &Hash, s: Spot) -> Res {
        self.store.set(&name(room), &s)?;
        self.spots.all.insert(*room, s);
        Ok(())
    }

    pub fn on_spot(&mut self, d: &Hash, room: &Hash, mark_of: Hash, secret: [u8; 32]) -> Res {
        let Some(p) = self.places.get(room) else { return Ok(()) };
        let l = p.room.list();
        if l.device(d).is_none() || !l.members.contains_key(&self.me.id) {
            return Ok(());
        }
        let new = Spot { mark: mark_of, secret };
        if mark_of != mark(l) {
            self.spots.other.insert(*room, new);
            return Ok(());
        }
        // Two can be made at once. Everyone takes the same one of them.
        let old = self.spots.all.get(room).filter(|o| o.mark == mark_of);
        if old.is_none_or(|o| o.secret > secret) {
            self.set_spot(room, new)?;
        }
        if self.spots.all.get(room) == Some(&new) {
            self.spots.told.insert((*room, *d), new);
        } else {
            self.spots.told.remove(&(*room, *d));
        }
        Ok(())
    }

    /// Makes new secrets where there is none that counts, hands them on, and looks who is there.
    pub fn spots_tick(&mut self) -> Res {
        self.spots.due = false;
        let now = Instant::now();
        let gone: Vec<_> = self.spots.all.keys().filter(|r| !self.places.contains_key(r)).copied().collect();
        for r in gone {
            self.spots.all.remove(&r);
            self.spots.next.remove(&r);
            self.store.unset(&name(&r))?;
        }
        let (mut set, mut look, mut alone) = (vec![], vec![], 0);
        for (room, p) in &self.places {
            let l = p.room.list();
            if !p.is_room() || !l.members.contains_key(&self.me.id) {
                continue;
            }
            let (linked, mark) = (self.others_in(l), mark(l));
            let before = linked.iter().filter(|d| **d < self.me.device).count();
            let counts = |s: &&Spot| s.mark == mark;
            let Some(s) = self.spots.all.get(room).filter(counts).copied() else {
                let other = self.spots.other.get(room).filter(counts).copied();
                // The others may have one already, and are about to hand it on.
                let mut waited =
                    || !linked.is_empty() && self.spots.without.entry(*room).or_insert(now).elapsed() > SECOND;
                let is_mine = l.members.len() == 1 || waited() && before == 0;
                let new = is_mine.then(|| Spot { mark, secret: random() });
                set.extend(other.or(new).map(|s| (*room, s)));
                continue;
            };
            let is_keeper = before < KEEPERS;
            for d in linked.iter().filter(|_| is_keeper) {
                if self.spots.told.insert((*room, *d), s) != Some(s) {
                    self.send(d, &Wire::Spot { room: *room, mark, secret: s.secret });
                }
            }
            let is_alone = linked.is_empty();
            alone += u64::from(is_alone);
            let due = self.spots.next.get(room).is_none_or(|(_, t, was)| *t <= now || is_alone && !was);
            // Those who start together may find each other in groups at first, which then have to find one another.
            let is_new = self.spots.next.get(room).is_none_or(|(n, ..)| *n < FIRST.len()) && linked.len() < FEW;
            if due && (is_alone || is_keeper || is_new) && !self.spots.going.contains(room) {
                // Someone who is blocked would learn from it where this device is.
                let shows = !l.members.keys().any(|w| self.is_blocked(w));
                let visit = Visit {
                    secret: s.secret,
                    shows,
                    public: l.settings.relays,
                    is_new: false,
                    linked: linked.iter().filter_map(|d| Some(l.device(d)?.address)).collect::<HashSet<_>>(),
                };
                look.push((*room, is_alone, l.members.len() <= FEW, visit));
            }
        }
        for (room, s) in set {
            self.spots.other.remove(&room);
            self.spots.without.remove(&room);
            self.set_spot(&room, s)?;
            self.spots.due = true;
        }
        // Whoever has no link yet comes first.
        look.sort_by_key(|(r, is_alone, ..)| (!is_alone, self.spots.next.get(r).map_or(0, |(n, ..)| *n), *r));
        for (room, is_alone, is_small, mut visit) in look {
            if self.spots.going.len() >= AT_ONCE {
                break;
            }
            self.spots.going.insert(room);
            // Whoever has just lost all links begins anew.
            let n = self.spots.next.get(&room).filter(|(.., was)| *was || !is_alone).map_or(0, |(n, ..)| *n);
            let wait = match FIRST.get(n) {
                Some(s) => Duration::from_secs(*s),
                None if !is_alone => KEEP,
                None => Duration::from_secs(if is_small { SMALL_ROOM } else { ALONE }.max(alone * EACH)),
            };
            self.spots.next.insert(room, (n + 1, now + wait, is_alone));
            visit.is_new = n < FIRST.len();
            let (net, jobs) = (self.net.clone(), self.jobs.clone());
            tokio::spawn(async move {
                let to = jobs.clone();
                let could = net.gather(&visit, move |all| to.run(move |n| n.on_gathered(&room, all))).await;
                jobs.run(move |n| {
                    n.spots.going.remove(&room);
                    if !could {
                        n.spots.next.remove(&room);
                    }
                });
            });
        }
        Ok(())
    }

    /// Others are where the members of a room find each other. They are called, and those who stay without a link are asked
    /// what this device or they don't know of the room yet.
    fn on_gathered(&mut self, room: &Hash, all: Vec<([u8; 32], Here)>) {
        let Some(p) = self.places.get(room) else { return };
        let l = p.room.list();
        let of: HashMap<[u8; 32], Hash> = l.devices().map(|(d, c)| (c.address, *d)).collect();
        debug!("{} are at the place of a room", all.len());
        let public = self.may_use_public(room);
        self.spots.called.retain(|_, (t, _)| t.elapsed() < SAME);
        let is_linked = |a: &[u8; 32]| of.get(a).is_some_and(|d| self.net.link(d).is_some());
        let was_called = |a: &[u8; 32], h: &Here| self.spots.called.get(a).is_some_and(|(_, was)| was == h);
        let all: Vec<_> = all.into_iter().filter(|(a, h)| !is_linked(a) && !was_called(a, h)).collect();
        for (address, here) in all.into_iter().take(CALLED) {
            self.spots.called.insert(address, (Instant::now(), here.clone()));
            let device = of.get(&address).copied();
            match &device {
                Some(d) => self.net.found(d, here.clone()),
                None => self.net.expect(address),
            }
            let (net, jobs, room) = (self.net.clone(), self.jobs.clone(), *room);
            tokio::spawn(async move {
                if let Some(d) = device {
                    tokio::time::sleep(KNOWS).await;
                    if net.link(&d).is_some() {
                        return;
                    }
                }
                match meet(&net, &jobs, room, address, &here, public).await {
                    Ok(()) => debug!("a member told what they know of a room"),
                    Err(e) => debug!("someone in a room couldn't be met: {e}"),
                }
            });
        }
    }

    /// What this device says at the front door of a member who may not know it.
    fn meets(&self, room: &Hash, exporter: &[u8; 32]) -> Res<Meets> {
        let (Some(p), Some(s)) = (self.places.get(room), self.spots.all.get(room)) else {
            return Err("there is no such room".into());
        };
        Ok(Meets {
            room: *room,
            device: self.me.device,
            word: s.word(exporter, "warble member at a front door"),
            heads: p.room.members().heads(),
            proof: pair::prove(&self.me.key, exporter, Side::Caller),
            here: self.here(),
        })
    }

    /// What this device knows of a room, for someone who shows that they are in on its secret.
    fn met(&self, m: &Meets, exporter: &[u8; 32]) -> Res<Met> {
        let p = self.places.get(&m.room).filter(|p| p.room.is_member(&self.me)).ok_or("there is no such room")?;
        let s = self.spots.all.get(&m.room).filter(|s| s.mark == mark(p.room.list())).ok_or("there is no secret")?;
        if s.word(exporter, "warble member at a front door") != m.word {
            return Err("they don't know the secret of the room".into());
        }
        Ok(Met {
            word: s.word(exporter, "warble member behind a front door"),
            heads: p.room.members().heads(),
            changes: p.room.members().missing(&m.heads),
        })
    }

    /// Takes what someone at the front door brought, if they are in the room by that.
    fn met_by(&mut self, m: &Meets, exporter: &[u8; 32], changes: Vec<SignedChange>) -> Res {
        let mut then = self.places.get(&m.room).ok_or("there is no such room")?.room.members().clone();
        then.add_all(changes.clone());
        let card = then.list().device(&m.device).ok_or("they aren't in the room")?;
        pair::check(&card.key, exporter, Side::Caller, &m.proof)?;
        if !changes.is_empty() {
            self.learn(&m.room, changes)?;
        }
        self.refresh_now();
        self.net.found(&m.device, m.here.clone());
        Ok(())
    }

    /// Takes what the one behind a front door knew, and gives what they lack.
    fn met_them(
        &mut self,
        room: &Hash,
        address: &[u8; 32],
        here: Here,
        m: Met,
        exporter: &[u8; 32],
    ) -> Res<Vec<SignedChange>> {
        let s = self.spots.all.get(room).ok_or("there is no secret")?;
        if s.word(exporter, "warble member behind a front door") != m.word {
            return Err("they don't know the secret of the room".into());
        }
        let p = self.places.get(room).ok_or("there is no such room")?;
        let lacks = p.room.members().missing(&m.heads);
        if !m.changes.is_empty() {
            self.learn(room, m.changes)?;
        }
        self.refresh_now();
        let l = self.places.get(room).ok_or("there is no such room")?.room.list();
        if let Some(d) = l.devices().find(|(_, c)| c.address == *address).map(|(d, _)| *d) {
            self.net.found(&d, here);
        }
        Ok(lacks)
    }
}

/// What a member says at another one's front door who may not know them yet: they came into the room while the other one was
/// away.
#[derive(Serialize, Deserialize)]
pub struct Meets {
    room: Hash,
    device: Hash,
    /// Shows that they know the secret of the room's place, over this very connection.
    word: [u8; 32],
    /// The latest changes of the member list that they have.
    heads: Vec<Hash>,
    proof: Signature,
    here: Here,
}

/// The answer to that. After it, the one who came says what the other one lacks.
#[derive(Serialize, Deserialize)]
pub struct Met {
    word: [u8; 32],
    heads: Vec<Hash>,
    changes: Vec<SignedChange>,
}

impl Spot {
    fn word(&self, exporter: &[u8; 32], what: &str) -> [u8; 32] {
        derive(&self.secret, exporter, what)
    }
}

/// Tells a member about everything in a room's list that they lack, and hears the same from them.
async fn meet(net: &Net, jobs: &Jobs, room: Hash, address: [u8; 32], here: &Here, public: bool) -> Res {
    let mut t = net.knock_as_member(address, here, public, TURN).await?;
    let exporter = t.exporter;
    let m = jobs.ask(move |n| n.meets(&room, &exporter)).await??;
    say(&mut t, &Knock::Member(Box::new(m))).await?;
    let m: Met = hear(&mut t, BIG, LONG).await?;
    let here = here.clone();
    let lacks = jobs.ask(move |n| n.met_them(&room, &address, here, m, &exporter)).await??;
    say(&mut t, &lacks).await?;
    // They say so once they have all of it.
    hear::<()>(&mut t, SMALL, LONG).await
}

/// The same from the other side.
pub async fn serve(mut t: Talk, jobs: &Jobs, m: Meets) -> Res {
    let exporter = t.exporter;
    let (m, met) = jobs.ask(move |n| n.met(&m, &exporter).map(|a| (m, a))).await??;
    say(&mut t, &met).await?;
    let changes: Vec<SignedChange> = hear(&mut t, BIG, LONG).await?;
    jobs.ask(move |n| n.met_by(&m, &exporter, changes)).await??;
    say(&mut t, &()).await?;
    t.end().await;
    Ok(())
}
