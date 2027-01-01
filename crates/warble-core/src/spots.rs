// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The secrets of the places where the members of big rooms find each other. [`warble_net::Net::gather`] tells what those
//! are for.
//!
//! A secret only goes over links, to devices on the member list. It counts for as long as nobody is taken off that list, and
//! then those who are online make a new one. Whoever was away at that moment gets it with their next link. Until then the
//! records that two devices leave for each other bring them together, only slower.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::debug;
use warble_crypto::hybrid::Signature;
use warble_crypto::pair::{self, Side};
use warble_crypto::{Hash, derive, random};
use warble_net::{Here, Net, Talk, Visit};
use warble_sync::members::{List, Members, SignedChange};
use warble_sync::store::Store;

use crate::doors::{BIG, Knock, SMALL, TURN, hear, say};
use crate::node::{FEW, Jobs, Node, cx};
use crate::own::hash;
use crate::wire::Wire;
use crate::{Fail, Res};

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

/// Stands for all changes that took a device off the list, and for those that let one in who came to nothing once the others
/// heard of it. Nobody can know it before those are made, so nobody can hand out a secret that outlasts their own removal.
fn mark(m: &Members) -> Hash {
    let (l, fallen) = (m.list(), m.fallen());
    let all: BTreeSet<&Hash> = l.ends.values().chain(l.off.values().map(|o| &o.change)).chain(&fallen).collect();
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
        if mark_of != mark(p.room.members()) {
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
            let (linked, mark) = (self.others_in(l), mark(p.room.members()));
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
            // Any member can name any relay there.
            let here = if public { here } else { here.without_public() };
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

    /// What shows at a front door that this device is in on the secret of a room, and who it is.
    fn shown(&self, room: &Hash, exporter: &[u8; 32], side: Side) -> Res<Shown> {
        let p = self.places.get(room).filter(|p| p.room.is_member(&self.me)).ok_or("there is no such room")?;
        let counts = |s: &&Spot| s.mark == mark(p.room.members());
        let s = self.spots.all.get(room).filter(counts).ok_or("there is no secret")?;
        Ok(Shown {
            word: s.word(exporter, side),
            device: self.me.device,
            heads: p.room.members().heads(),
            proof: pair::prove(&self.me.key, exporter, side),
        })
    }

    fn members(&self, room: &Hash) -> Res<&Members> {
        Ok(self.places.get(room).filter(|p| p.room.is_member(&self.me)).ok_or("there is no such room")?.room.members())
    }

    /// Who that is. The secret alone is not enough, because someone may have had it who was turned away.
    fn stands(&self, w: &Who) -> Res<Stands> {
        let m = self.members(&w.room)?;
        let (stands, card) = match (m.list().device(&w.shown.device), m.device(&w.shown.device)) {
            (Some(c), _) => (Stands::In, c),
            (None, Some(c)) => (Stands::Out, c),
            (None, None) => return Ok(Stands::New),
        };
        pair::check(&card.key, &w.exporter, w.side, &w.shown.proof)?;
        Ok(stands)
    }

    fn is_told(&self, w: &Who) -> Res<Stands> {
        let counts = |s: &&Spot| self.members(&w.room).is_ok_and(|m| s.mark == mark(m));
        let s = self.spots.all.get(&w.room).filter(counts).ok_or("there is no secret")?;
        if s.word(&w.exporter, w.side) != w.shown.word {
            return Err("they don't know the secret of the room".into());
        }
        self.stands(w)
    }

    /// What they lack and may have.
    fn lacks(&self, w: &Who, stands: Stands) -> Res<Pieces> {
        let m = self.members(&w.room)?;
        let mut all = match stands {
            Stands::In => m.pieces(&w.shown.heads, PIECE),
            // Only what says that they are out, as over a link.
            Stands::Out => m.pieces_for(&w.shown.device, &w.shown.heads, PIECE),
            Stands::New => vec![],
        };
        // Each piece is of use without the next one. What doesn't fit into a message comes over the link.
        let mut size = 0;
        let fits = all.iter().take_while(|p| {
            size += warble_crypto::pack(*p).len();
            size <= BIG / 2
        });
        let n = fits.count();
        all.truncate(n);
        Ok(all)
    }

    /// Takes one piece of what someone brought, or gives it back if that has to wait.
    fn take_piece(&mut self, w: &Who, piece: Vec<SignedChange>) -> Res<Option<Vec<SignedChange>>> {
        self.members(&w.room)?;
        self.wake(&w.room)?;
        let cx = cx!(self);
        let p = self.places.get_mut(&w.room).ok_or("there is no such room")?;
        Ok(p.room.take_at_door(cx, w.shown.device, piece)?)
    }

    /// Someone at a front door is in the room, and can be called now.
    fn met(&mut self, w: &Who, here: Here) {
        self.refresh_now();
        let here = if self.may_use_public(&w.room) { here } else { here.without_public() };
        self.net.found(&w.shown.device, here);
    }
}

/// How many changes are taken in at once. Something else can have its turn in between.
const PIECE: usize = 50;
/// What comes to nothing comes in the same piece as what builds on it, so one can be larger.
const PIECE_MOST: usize = 1000;

type Pieces = Vec<Vec<SignedChange>>;

/// What someone is to a room, as far as this device knows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stands {
    In,
    /// They were in it, or others thought so.
    Out,
    /// Nobody here has heard of them yet.
    New,
}

/// Each side says this at a front door.
#[derive(Serialize, Deserialize)]
pub struct Shown {
    /// Shows that they know the secret of the room's place, over this very connection.
    word: [u8; 32],
    device: Hash,
    /// The latest changes of the member list that they have.
    heads: Vec<Hash>,
    proof: Signature,
}

/// Someone at the other end of such a connection.
struct Who {
    room: Hash,
    exporter: [u8; 32],
    /// Which end is theirs.
    side: Side,
    shown: Shown,
}

/// What a member says at another one's front door who may not know them yet: they came into the room while the other one was
/// away.
#[derive(Serialize, Deserialize)]
pub struct Meets {
    room: Hash,
    shown: Shown,
    here: Here,
}

/// The answer to that, with what the one who came lacks. If they aren't known here yet, that only comes after what they
/// bring shows that they are in.
#[derive(Serialize, Deserialize)]
pub struct Met {
    shown: Shown,
    changes: Pieces,
}

impl Spot {
    fn word(&self, exporter: &[u8; 32], side: Side) -> [u8; 32] {
        let what = match side {
            Side::Caller => "warble member at a front door",
            Side::Answerer => "warble member behind a front door",
        };
        derive(&self.secret, exporter, what)
    }
}

/// Takes in what someone brought. Whoever isn't known here has to be in the room by that, or nothing of it is kept.
async fn take(jobs: &Jobs, w: &Arc<Who>, pieces: Pieces) -> Res {
    if pieces.iter().any(|p| p.len() > PIECE_MOST) {
        return Err("they bring too much at once".into());
    }
    if pieces.is_empty() {
        return Ok(());
    }
    let who = w.clone();
    let new = jobs
        .ask(move |n| Ok::<_, Fail>((n.stands(&who)? == Stands::New).then(|| n.members(&who.room).cloned())))
        .await??;
    let pieces = match new.transpose()? {
        None => pieces,
        Some(mut then) => {
            let who = w.clone();
            let looked = tokio::task::spawn_blocking(move || {
                for p in &pieces {
                    then.add_all(p.clone());
                }
                let card = then.list().device(&who.shown.device).ok_or("they aren't in the room")?;
                pair::check(&card.key, &who.exporter, who.side, &who.shown.proof)?;
                Ok::<_, Fail>(pieces)
            });
            looked.await.map_err(|_| "looking at it failed")??
        }
    };
    for mut p in pieces {
        loop {
            let who = w.clone();
            match jobs.ask(move |n| n.take_piece(&who, p)).await?? {
                None => break,
                Some(back) => p = back,
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    Ok(())
}

/// Tells a member about everything in a room's list that they lack, and hears the same from them. Neither says anything about
/// the others in the room to someone who isn't shown to be in it. Of two who don't know each other, the one who came goes
/// first, with nothing but the changes that let them in.
async fn meet(net: &Net, jobs: &Jobs, room: Hash, address: [u8; 32], here: &Here, public: bool) -> Res {
    let mut t = net.knock_as_member(address, here, public, TURN).await?;
    let exporter = t.exporter;
    let m = jobs
        .ask(move |n| n.shown(&room, &exporter, Side::Caller).map(|shown| Meets { room, shown, here: n.here() }))
        .await??;
    say(&mut t, &Knock::Member(Box::new(m))).await?;
    let m: Met = hear(&mut t, BIG, LONG).await?;
    let w = Arc::new(Who { room, exporter, side: Side::Answerer, shown: m.shown });
    let who = w.clone();
    jobs.ask(move |n| n.is_told(&who)).await??;
    take(jobs, &w, m.changes).await?;
    let who = w.clone();
    let (stands, gives) = jobs
        .ask(move |n| {
            let stands = n.stands(&who)?;
            let gives = match stands {
                Stands::New => n.members(&who.room)?.way_in(&n.me.device, &who.shown.heads, PIECE),
                _ => n.lacks(&who, stands)?,
            };
            Ok::<_, Fail>((stands, gives))
        })
        .await??;
    say(&mut t, &gives).await?;
    let rest: Pieces = hear(&mut t, BIG, LONG).await?;
    take(jobs, &w, rest).await?;
    let (who, here) = (w.clone(), here.clone());
    let gives = jobs
        .ask(move |n| {
            if n.stands(&who)? != Stands::In {
                return Err(Fail::from("they aren't in the room"));
            }
            let gives = if stands == Stands::In { vec![] } else { n.lacks(&who, Stands::In)? };
            n.met(&who, here);
            Ok(gives)
        })
        .await??;
    say(&mut t, &gives).await?;
    // They say so once they have all of it.
    hear::<()>(&mut t, SMALL, LONG).await
}

/// The same from the other side.
pub async fn serve(mut t: Talk, jobs: &Jobs, m: Meets) -> Res {
    let exporter = t.exporter;
    let Meets { room, shown, here } = m;
    let w = Arc::new(Who { room, exporter, side: Side::Caller, shown });
    let who = w.clone();
    let (stands, met) = jobs
        .ask(move |n| {
            let stands = n.is_told(&who)?;
            let shown = n.shown(&room, &exporter, Side::Answerer)?;
            Ok::<_, Fail>((stands, Met { shown, changes: n.lacks(&who, stands)? }))
        })
        .await??;
    say(&mut t, &met).await?;
    let brought: Pieces = hear(&mut t, BIG, LONG).await?;
    take(jobs, &w, brought).await?;
    let who = w.clone();
    let rest = jobs
        .ask(move |n| {
            if n.stands(&who)? != Stands::In {
                return Err(Fail::from("they aren't in the room"));
            }
            let rest = if stands == Stands::In { vec![] } else { n.lacks(&who, Stands::In)? };
            n.met(&who, here);
            Ok(rest)
        })
        .await??;
    say(&mut t, &rest).await?;
    let brought: Pieces = hear(&mut t, BIG, LONG).await?;
    take(jobs, &w, brought).await?;
    say(&mut t, &()).await?;
    t.end().await;
    Ok(())
}
