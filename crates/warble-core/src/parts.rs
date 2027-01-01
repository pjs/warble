// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How a newcomer gets a big room: in parts, from several doors at once.
//!
//! Everyone who comes in checks the signed list of all who came and went, and in a room of two hundred people that is
//! megabytes. A public relay lets each device send only so much, so one door alone takes long. The door that lets someone in
//! therefore sends the newest part, and a list of the rest. The newcomer gets those from every door of the invite that is
//! open, and looks at them only once they are complete, just as if they had come in one go.
//!
//! The list has a hash of each item with its signature. So a door that gives something else is found out at once, and
//! another one is asked.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::Instant;
use tracing::debug;
use warble_crypto::hybrid::Signature;
use warble_crypto::pair::{self, Side};
use warble_crypto::{Hash, pack, random, unpack_open};
use warble_net::{Here, Lead, Net, Talk};
use warble_sync::cards::Signed;
use warble_sync::log::Named;
use warble_sync::members::{Act, List, SignedChange};

use crate::api::{Event, Joining};
use crate::doors::{
    DoorKeys, KEYS_COME, KEYS_MOST, Keys, KeysCome, Knock, Reply, Welcome, give_last, hear, hear_start, say,
};
use crate::links::RoomLink;
use crate::node::{Jobs, Node};
use crate::{Fail, Res};

/// A room that is no bigger than this comes in one go.
const SMALL: usize = 512 << 10;
/// How much of a bigger one the first door sends right away.
const FIRST: usize = 256 << 10;
/// How many items are asked for at once.
const AT_ONCE: usize = 16;
/// How much of what was asked for is sent at once. The rest is asked for again.
const PART: usize = 512 << 10;
/// The most that is taken for a part. A single item can be larger than the usual part.
const PART_MOST: usize = 4 << 20;
/// How many items a room can have, and how big all of them can be.
const ITEMS: usize = 50_000;
const ALL: usize = 256 << 20;
/// How long a door waits for the next question, and how long for the room to say that a newcomer is in.
const PAUSE: Duration = Duration::from_secs(30);
const NEWS: Duration = Duration::from_secs(10);
/// How long to wait until a part begins to come.
const TURN: Duration = Duration::from_secs(20);
/// How long to leave a door alone that didn't open, or that broke off.
const AGAIN: Duration = Duration::from_secs(5);

/// Something that the newcomer has to get.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Item {
    /// A change of the member list by its id, and the hash of it with its signature.
    Change(Hash, Hash),
    /// What someone is called. This is the hash of all of it.
    Name(Hash),
}

impl Item {
    fn print(&self) -> Hash {
        match self {
            Self::Change(_, p) | Self::Name(p) => *p,
        }
    }
}

fn print(packed: &[u8]) -> Hash {
    Hash::of("warble part of a room", &[packed])
}

/// What the first door says about a big room.
#[derive(Serialize, Deserialize)]
pub struct Parts {
    /// Everything that isn't in here yet. The changes come in this order, and before those that are.
    pub items: Vec<Item>,
    pub newest: Welcome,
}

/// Some who are near when a newcomer is let in, by the keys of their front doors. An invite can name only people who are away
/// by now. This stands behind [`Reply::Parts`].
pub type Helpers = Vec<([u8; 32], Here)>;

/// How many of them are named, and how many a newcomer asks.
const HELPERS: usize = 3;

/// What someone shows at the other doors who has been let in at one.
#[derive(Serialize, Deserialize)]
pub struct Shows {
    pub invite: Hash,
    pub device: Hash,
    /// The changes that let them in, because those may not have come here yet.
    pub joined: Vec<SignedChange>,
    /// By their device, over this very connection.
    pub proof: Signature,
}

/// What was asked for, as far as it is here and fits.
#[derive(Default, Serialize, Deserialize)]
pub struct Part {
    pub changes: Vec<SignedChange>,
    pub names: Vec<Signed<Named>>,
    /// What isn't here.
    pub lacks: Vec<Hash>,
}

// ---- at the door ----

/// Leaves out what the newcomer can get in parts, if it is much.
pub fn cut(mut w: Welcome) -> Reply {
    let changes: Vec<Vec<u8>> = w.changes.iter().map(pack).collect();
    let names: Vec<Vec<u8>> = w.names.iter().map(pack).collect();
    let size = |all: &[Vec<u8>]| all.iter().map(Vec::len).sum::<usize>();
    if size(&changes) + size(&names) <= SMALL {
        return Reply::In(w);
    }
    let mut left = FIRST;
    let fits = changes.iter().rev().take_while(|c| {
        let fits = c.len() <= left;
        left = left.saturating_sub(c.len());
        fits
    });
    let at = changes.len() - fits.count();
    let newest = w.changes.split_off(at);
    let earlier = std::mem::replace(&mut w.changes, newest);
    let mut items: Vec<Item> = earlier.iter().zip(&changes).map(|(c, p)| Item::Change(c.id(), print(p))).collect();
    items.extend(names.iter().map(|n| Item::Name(print(n))));
    w.names.clear();
    Reply::Parts(Box::new(Parts { items, newest: w }))
}

/// Which of these rooms someone means. Only those whom an invite names have its keys, but everyone in the room knows of it,
/// and any of them can put it into another room, too. So what let the newcomer in tells which one it is.
fn room_of<L: Deref<Target = List>>(s: &Shows, rooms: impl Iterator<Item = (Hash, L)>) -> Option<Hash> {
    let mut of_invite = rooms.filter(|(_, l)| l.invites.contains_key(&s.invite));
    let is_it = |(r, l): &(Hash, L)| match s.joined.first() {
        Some(c) => c.change.room == *r,
        None => l.device(&s.device).is_some(),
    };
    of_invite.find(is_it).map(|(r, _)| r)
}

impl Node {
    /// The room of an invite, if a device is in it that comes with what let it in.
    fn room_for_parts(&mut self, s: &Shows, first: bool) -> Res<Option<Hash>> {
        let lists = self.places.keys().filter_map(|r| Some((*r, self.list(r)?)));
        let room = room_of(s, lists).ok_or("there is no such invite")?;
        let inside = |n: &Self| n.list(&room).is_some_and(|l| l.members.contains_key(&n.me.id));
        if !inside(self) {
            return Err("this person isn't in the room any more".into());
        }
        if first && self.list(&room).is_some_and(|l| l.device(&s.device).is_none()) {
            // They could also be someone who was removed, and those can't fill the list.
            let r = &self.places.get(&room).ok_or("there is no such room")?.room;
            if !r.members().may_bring(&s.device, &s.joined) {
                return Err("what they bring doesn't let them in".into());
            }
            self.learn(&room, s.joined.clone())?;
        }
        Ok(self.list(&room).is_some_and(|l| l.device(&s.device).is_some()).then_some(room))
    }

    /// Who can help a newcomer with this invite to get the room. Those that the invite names are asked anyway.
    pub fn helpers(&self, invite: &Hash) -> Res<Helpers> {
        let k: Keys = self.store.get(&format!("invite {}", invite.hex()))?.ok_or("there is no such invite")?;
        let list = self.list(&k.room).ok_or("there is no such room")?;
        let mut all = self.near(&k.room);
        all.retain(|(d, _)| *d != self.me.device && k.contacts.iter().all(|c| c.device != *d));
        all.sort_by_cached_key(|_| random::<16>());
        Ok(all.into_iter().filter_map(|(d, at)| Some((list.device(&d)?.address, at))).take(HELPERS).collect())
    }

    /// Someone gets parts of a room. Whatever the same device gets over an older connection ends with that.
    fn begin_parts(&mut self, device: Hash) -> u64 {
        self.doors.parts_begun += 1;
        self.doors.parts.insert(device, self.doors.parts_begun);
        self.doors.parts_begun
    }

    fn end_parts(&mut self, device: &Hash, number: u64) {
        if self.doors.parts.get(device) == Some(&number) {
            self.doors.parts.remove(device);
        }
    }

    fn part(&self, room: &Hash, device: &Hash, number: u64, wants: &[Item]) -> Res<Part> {
        let r = &self.places.get(room).ok_or("there is no such room")?.room;
        let l = r.list();
        if l.device(device).is_none() || !l.members.contains_key(&self.me.id) {
            return Err("they aren't in the room any more".into());
        }
        if self.doors.parts.get(device) != Some(&number) {
            return Err("they came once more".into());
        }
        let names: HashMap<Hash, Signed<Named>> = if wants.iter().any(|w| matches!(w, Item::Name(_))) {
            r.names().into_iter().map(|n| (print(&pack(&n)), n)).collect()
        } else {
            HashMap::new()
        };
        let (mut out, mut size) = (Part::default(), 0);
        for w in wants {
            if size >= PART {
                break;
            }
            match w {
                Item::Change(id, p) => match r.members().get(id).map(|c| (c, pack(c))) {
                    Some((c, b)) if print(&b) == *p => {
                        size += b.len();
                        out.changes.push(c.clone());
                    }
                    _ => out.lacks.push(*p),
                },
                Item::Name(p) => match names.get(p) {
                    Some(n) => {
                        size += pack(n).len();
                        out.names.push(n.clone());
                    }
                    None => out.lacks.push(*p),
                },
            }
        }
        Ok(out)
    }
}

/// Gives someone who is in the room what they ask for, until they have everything.
///
/// Whoever was let in here also gets the keys, behind the first part that they ask for once those are there.
pub async fn give(mut t: Talk, jobs: &Jobs, room: Hash, device: Hash, mut keys: Option<KeysCome>) -> Res {
    let number = jobs.ask(move |n| n.begin_parts(device)).await?;
    let mut count = 0;
    let r = async {
        loop {
            let wants: Vec<Item> = hear(&mut t, 64 << 10, PAUSE).await?;
            if wants.is_empty() {
                return match keys.take() {
                    Some(k) => give_last(&mut t, k).await,
                    None => Ok(()),
                };
            }
            if wants.len() > AT_ONCE {
                return Err("they want too much at once".into());
            }
            let p = jobs.ask(move |n| n.part(&room, &device, number, &wants)).await??;
            count += p.changes.len() + p.names.len();
            let mut b = pack(&p);
            match keys.as_mut().map(KeysCome::try_recv) {
                Some(Ok(k)) => {
                    b.extend(pack(&k));
                    keys = None;
                }
                Some(Err(TryRecvError::Closed)) => keys = None,
                _ => {}
            }
            t.say(&b).await?;
        }
    };
    let r = r.await;
    debug!("a newcomer got {count} parts of the room here");
    drop(keys);
    jobs.run(move |n| {
        n.end_parts(&device, number);
        n.left_door(&room, device);
    });
    t.end().await;
    r
}

/// Someone was let in at another door of the invite, and wants parts from here.
pub async fn serve(t: Talk, jobs: &Jobs, s: Shows) -> Res {
    let s = Arc::new(s);
    let until = Instant::now() + NEWS;
    let mut first = true;
    let room = loop {
        let shows = s.clone();
        let first = std::mem::take(&mut first);
        if let Some(room) = jobs.ask(move |n| n.room_for_parts(&shows, first)).await?? {
            break room;
        }
        if Instant::now() > until {
            return Err("the room doesn't know them".into());
        }
        tokio::select! {
            () = t.gone() => return Ok(()),
            () = tokio::time::sleep(Duration::from_millis(300)) => {}
        }
    };
    let device = s.device;
    let key = jobs.ask(move |n| n.list(&room).and_then(|l| l.device(&device).map(|d| d.key.clone()))).await?;
    pair::check(&key.ok_or("they are gone again")?, &t.exporter, Side::Caller, &s.proof)?;
    give(t, jobs, room, device, None).await
}

// ---- who comes in ----

#[derive(Clone)]
enum Got {
    Change(SignedChange),
    Name(Box<Signed<Named>>),
}

/// What has come of a room so far. It stays when the way in breaks off, so that the next try goes on from there.
#[derive(Clone, Default)]
pub struct Kept(Arc<Mutex<HashMap<Hash, Got>>>);

impl Kept {
    fn all(&self) -> MutexGuard<'_, HashMap<Hash, Got>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What is still to come, for all the doors together.
struct State {
    items: Vec<Item>,
    /// Which ones nobody has been asked for.
    left: VecDeque<usize>,
    /// Which doors were asked for one that hasn't come yet.
    asked: HashMap<usize, HashSet<usize>>,
    /// Which doors don't have one.
    lacks: HashMap<usize, HashSet<usize>>,
    by_print: HashMap<Hash, usize>,
    size: usize,
    done: usize,
    /// The doors that gave something else than what they were asked for.
    wrong: HashSet<usize>,
    /// The first door is closed. It may have been the only one to know the newest names, such as that of the newcomer.
    alone: bool,
}

struct Getting {
    room: Hash,
    state: Mutex<State>,
    kept: Kept,
    /// Something came, or has to be asked for again.
    news: Notify,
    jobs: Jobs,
    /// Where the keys go that the first door gives, while they are still to come.
    keys: Mutex<Option<oneshot::Sender<DoorKeys>>>,
}

enum Next {
    Ask(Vec<usize>),
    /// Others may still fail, and then there is more to do.
    Wait,
    /// This door is of no more use.
    End,
}

impl State {
    fn is_done(&self) -> bool {
        self.left.is_empty() && self.asked.is_empty()
    }

    fn next(&mut self, door: usize) -> Next {
        let lacks = |s: &Self, i: &usize| s.lacks.get(i).is_some_and(|d| d.contains(&door));
        let mut out = vec![];
        let mut later = VecDeque::new();
        while let Some(i) = self.left.pop_front() {
            if out.len() < AT_ONCE && !lacks(self, &i) {
                out.push(i);
            } else {
                later.push_back(i);
            }
        }
        self.left = later;
        if out.is_empty() {
            // A slow door shouldn't hold up the last ones, so they are asked for twice.
            let mut slow: Vec<usize> = self
                .asked
                .iter()
                .filter(|(i, d)| d.len() < 2 && !d.contains(&door) && !lacks(self, i))
                .map(|a| *a.0)
                .collect();
            slow.sort_unstable();
            slow.truncate(AT_ONCE);
            out = slow;
        }
        if out.is_empty() {
            return if self.asked.is_empty() { Next::End } else { Next::Wait };
        }
        for i in &out {
            self.asked.entry(*i).or_default().insert(door);
        }
        Next::Ask(out)
    }

    /// A door doesn't give this one, for now or for good.
    fn put_back(&mut self, door: usize, i: usize) {
        if let Some(d) = self.asked.get_mut(&i) {
            d.remove(&door);
            if d.is_empty() {
                self.asked.remove(&i);
                self.left.push_front(i);
            }
        }
    }
}

impl Getting {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes in what a door gave. If it isn't what was asked for, the door is of no use.
    fn take(&self, door: usize, wants: &[usize], p: Part) -> Res {
        let mut s = self.state();
        let changes = p.changes.into_iter().map(|c| (pack(&c), Got::Change(c)));
        let names = p.names.into_iter().map(|n| (pack(&n), Got::Name(Box::new(n))));
        let mut came = 0;
        for (b, g) in changes.chain(names) {
            let print = print(&b);
            let i = s.by_print.get(&print).copied().filter(|i| wants.contains(i));
            let i = i.ok_or("a door gave something else")?;
            came += 1;
            // Another door may have been faster.
            if s.asked.remove(&i).is_some() {
                s.size += b.len();
                s.done += 1;
                self.kept.all().insert(print, g);
            }
        }
        if s.size > ALL {
            return Err("the room is too big".into());
        }
        for l in p.lacks {
            let Some(i) = s.by_print.get(&l).copied().filter(|i| wants.contains(i)) else { continue };
            came += 1;
            if (door == 0 || s.alone) && matches!(s.items[i], Item::Name(_)) {
                // The list is from the first door, so they go by another name since, and the room says so. Any other door may
                // just not know it yet, but once the first one is closed, nobody else is sure to.
                if s.asked.remove(&i).is_some() {
                    s.done += 1;
                }
            } else {
                s.lacks.entry(i).or_default().insert(door);
            }
        }
        if came == 0 {
            return Err("a door gave nothing".into());
        }
        wants.iter().for_each(|i| s.put_back(door, *i));
        Ok(())
    }

    /// The first door has closed. Names that another one lacks aren't waited for any more, since the room gives them later.
    fn is_alone(&self) {
        let mut s = self.state();
        s.alone = true;
        let State { left, lacks, items, done, .. } = &mut *s;
        let before = left.len();
        left.retain(|i| !(matches!(items[*i], Item::Name(_)) && lacks.contains_key(i)));
        *done += before - left.len();
        drop(s);
        self.news.notify_waiters();
    }

    fn percent(&self) -> u8 {
        let s = self.state();
        (s.done * 100 / s.items.len().max(1)) as u8
    }

    /// Passes the keys on, or says that there won't be any.
    fn give_keys(&self, keys: Option<DoorKeys>) {
        let to = self.keys.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let (Some(to), Some(k)) = (to, keys) {
            let _ = to.send(k);
        }
    }

    fn waits_for_keys(&self) -> bool {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Asks one door for one part after the other.
    async fn from(&self, door: usize, t: &mut Talk) -> Res {
        loop {
            let news = self.news.notified();
            let next = self.state().next(door);
            let wants = match next {
                Next::Ask(w) => w,
                Next::Wait => {
                    news.await;
                    continue;
                }
                Next::End => {
                    self.news.notify_waiters();
                    return say(t, &Vec::<Item>::new()).await;
                }
            };
            let asks: Vec<Item> = {
                let s = self.state();
                wants.iter().map(|i| s.items[*i]).collect()
            };
            let was = self.percent();
            let r = async {
                say(t, &asks).await?;
                let much = if door == 0 { PART_MOST + KEYS_MOST } else { PART_MOST };
                let (p, more): (Part, _) = hear_start(t, much, TURN).await?;
                if door == 0
                    && !more.is_empty()
                    && let Ok(k) = unpack_open(&more)
                {
                    self.give_keys(Some(k));
                }
                self.take(door, &wants, p).inspect_err(|_| _ = self.state().wrong.insert(door))
            };
            let r = r.await;
            if r.is_err() {
                let mut s = self.state();
                wants.iter().for_each(|i| s.put_back(door, *i));
            }
            self.news.notify_waiters();
            r?;
            let now = self.percent();
            if now > was {
                let room = self.room;
                self.jobs.run(move |n| n.tell(Event::Joining(room, Joining::Getting(now))));
            }
        }
    }
}

/// Where else to ask.
enum To {
    /// At a door that the link names.
    Door(Lead),
    /// At the front door of a member.
    Member([u8; 32]),
}

/// Gets the rest of a room from the door that let this person in, and from the others that the link or that
/// door names. The last one says whether the keys are to come, too.
pub async fn get(
    first: Talk,
    net: &Net,
    jobs: &Jobs,
    l: &RoomLink,
    public: bool,
    kept: &Kept,
    (p, helpers, wants): (Parts, Helpers, bool),
) -> Res<(Welcome, Option<KeysCome>)> {
    let Parts { items, mut newest } = p;
    let by_print: HashMap<Hash, usize> = items.iter().enumerate().map(|(i, x)| (x.print(), i)).collect();
    if items.len() > ITEMS || by_print.len() != items.len() {
        return Err("the list of the room makes no sense".into());
    }
    let left: VecDeque<usize> = {
        let mut kept = kept.all();
        // Another door may have let them in this time, with a list of its own.
        kept.retain(|p, _| by_print.contains_key(p));
        (0..items.len()).filter(|i| !kept.contains_key(&items[*i].print())).collect()
    };
    let (much, done) = (left.len(), items.len() - left.len());
    let state = State {
        items,
        left,
        asked: HashMap::new(),
        lacks: HashMap::new(),
        by_print,
        size: 0,
        done,
        wrong: HashSet::new(),
        alone: false,
    };
    let (to, come) = oneshot::channel();
    let g = Arc::new(Getting {
        room: l.room,
        state: Mutex::new(state),
        kept: kept.clone(),
        news: Notify::new(),
        jobs: jobs.clone(),
        keys: Mutex::new(wants.then_some(to)),
    });

    let device = jobs.ask(|n| n.me.device).await?;
    let joined: Vec<SignedChange> =
        newest.changes.iter().filter(|c| lets_in(c, &device, &newest.changes)).cloned().collect();
    let mut doors = JoinSet::new();
    let (at_first, invite) = (first.door, RoomLink::id(&l.secret));
    let mut first = first;
    let own = g.clone();
    // Without the first door, the others get one more chance each. If none opens, all of it begins anew.
    let (alone, has_first) = watch::channel(true);
    doors.spawn(async move {
        let r = own.from(0, &mut first).await;
        own.is_alone();
        alone.send_replace(false);
        let last =
            if r.is_ok() && own.waits_for_keys() { hear(&mut first, KEYS_MOST, KEYS_COME).await.ok() } else { None };
        own.give_keys(last);
        r
    });
    let mut helping = vec![];
    // One door is enough for a single part.
    let others: Vec<(To, Here)> = if much > AT_ONCE {
        let far = Here { direct: vec![], relays: l.here.relays.clone() };
        let at = std::iter::once(l.here.clone()).chain(std::iter::repeat(far));
        let named = l.leads().into_iter().zip(at).map(|(d, at)| (To::Door(d), at));
        named.chain(helpers.into_iter().take(HELPERS).map(|(m, at)| (To::Member(m), at))).collect()
    } else {
        vec![]
    };
    let others = others.into_iter().enumerate().filter(|(_, (to, _))| !matches!(to, To::Door(l) if l.door == at_first));
    for (i, (to, at)) in others {
        let (net, jobs, joined, g, first) = (net.clone(), jobs.clone(), joined.clone(), g.clone(), has_first.clone());
        helping.push(doors.spawn(async move {
            loop {
                let last = !*first.borrow();
                let r = async {
                    let mut t = match &to {
                        To::Door(l) => net.knock(l, &at, public, true, false, TURN).await?,
                        To::Member(m) => net.knock_as_member(*m, &at, public, TURN).await?,
                    };
                    let exporter = t.exporter;
                    let proof = jobs.ask(move |n| pair::prove(&n.me.key, &exporter, Side::Caller)).await?;
                    let shows = Shows { invite, device, joined: joined.clone(), proof };
                    say(&mut t, &Knock::Parts(Box::new(shows))).await?;
                    g.from(i + 1, &mut t).await
                };
                match r.await {
                    Err(e) if !last && !matches!(e, Fail::Version) && !g.state().wrong.contains(&(i + 1)) => {
                        debug!("a door gives no parts for now: {e}");
                        tokio::time::sleep(AGAIN).await;
                    }
                    r => return r,
                }
            }
        }));
    }
    while !g.state().is_done() {
        let news = g.news.notified();
        if g.state().is_done() {
            break;
        }
        tokio::select! {
            r = doors.join_next() => match r {
                Some(Ok(Err(e))) => debug!("a door gives no more parts: {e}"),
                Some(_) => {}
                None => return Err("no door has the rest of the room".into()),
            },
            () = news => {}
        }
    }
    // The ways to the doors end here, also if one is still at something that has come from another by now. Only the first one
    // may still have the keys to give.
    helping.iter().for_each(AbortHandle::abort);
    let come = wants.then_some(come);
    if g.waits_for_keys() {
        tokio::spawn(async move { while doors.join_next().await.is_some() {} });
    } else {
        drop(doors);
    }
    let mut kept = std::mem::take(&mut *kept.all());
    let mut changes = vec![];
    for i in &g.state().items {
        match (i, kept.remove(&i.print())) {
            (_, Some(Got::Change(c))) => changes.push(c),
            (_, Some(Got::Name(n))) => newest.names.push(*n),
            (Item::Name(_), None) => {}
            (Item::Change(..), None) => return Err("a part of the room is missing".into()),
        }
    }
    changes.append(&mut newest.changes);
    newest.changes = changes;
    Ok((newest, come))
}

/// Whether a change is one of those that let this device in.
fn lets_in(c: &SignedChange, device: &Hash, all: &[SignedChange]) -> bool {
    let who = |c: &SignedChange| match &c.change.act {
        Act::Join(j) if j.device.what.id() == *device => Some(j.person.id()),
        _ => None,
    };
    match &c.change.act {
        Act::Device(d) => d.what.id() == *device,
        Act::LetIn { who: w, yes } => *yes && all.iter().any(|c| who(c) == Some(*w)),
        _ => who(c).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use warble_crypto::hybrid::{Key, Seed, Use};
    use warble_sync::log::{Moment, Profile};
    use warble_sync::members::{Change, Icon, Invite, InviteCard};

    use super::*;

    fn change(key: &Key, size: usize) -> SignedChange {
        let act = Act::Formats(vec![1; size]);
        let salt = random();
        let (room, by, epoch) = (Hash(random()), Hash(random()), Hash::ZERO);
        let c = Change { room, by, after: vec![], epoch, time: 1000, ahead: 0, past: vec![], salt, act };
        SignedChange { sig: key.sign(Use::Operation, &pack(&c)), change: Arc::new(c) }
    }

    #[test]
    fn an_invite_that_someone_put_into_another_room() {
        let key = Key::from_seed(&Seed::new());
        let card = InviteCard { key: vec![1], answer: vec![], until: 1000, history: false, once: false };
        let i = Invite { card, by: Hash(random()), made: 0, used: 0, joined: 0, off: None, turned_away: false };
        let invite = Hash(random());
        let mut with = List::default();
        with.invites = [(invite, i)].into();
        let (joined, without) = (change(&key, 1), List::default());
        let (right, wrong) = (joined.change.room, Hash(random()));
        let proof = key.sign(Use::Link, b"");
        let mut s = Shows { invite, device: Hash(random()), joined: vec![joined], proof };
        assert_eq!(room_of(&s, [(wrong, &with), (right, &with)].into_iter()), Some(right));
        assert_eq!(room_of(&s, [(right, &with), (wrong, &with)].into_iter()), Some(right));
        assert_eq!(room_of(&s, [(right, &without), (wrong, &with)].into_iter()), None);
        // Without anything that let them in, only a room that knows them will do.
        s.joined.clear();
        assert_eq!(room_of(&s, [(wrong, &with), (right, &with)].into_iter()), None);
    }

    fn name(key: &Key, name: &str) -> Signed<Named> {
        let profile = Profile { name: name.into(), face: Icon::Letter, nick: false };
        let (room, by) = (Hash(random()), Hash(random()));
        Signed::new(key, Use::Name, Named { room, by, at: Moment { ms: 1000, tick: 0 }, profile })
    }

    /// A room with some changes and a name, as someone sees it who has nothing of it yet.
    fn getting(changes: &[SignedChange], n: &Signed<Named>) -> Getting {
        let mut items: Vec<Item> = changes.iter().map(|c| Item::Change(c.id(), print(&pack(c)))).collect();
        items.push(Item::Name(print(&pack(n))));
        let by_print = items.iter().enumerate().map(|(i, x)| (x.print(), i)).collect();
        let left = (0..items.len()).collect();
        let state = State {
            items,
            left,
            asked: HashMap::new(),
            lacks: HashMap::new(),
            by_print,
            size: 0,
            done: 0,
            wrong: HashSet::new(),
            alone: false,
        };
        let jobs = Jobs::nowhere();
        Getting {
            room: Hash([0; 48]),
            state: Mutex::new(state),
            kept: Kept::default(),
            news: Notify::new(),
            jobs,
            keys: Mutex::default(),
        }
    }

    fn asks(g: &Getting, door: usize) -> Option<Vec<usize>> {
        if let Next::Ask(w) = g.state().next(door) { Some(w) } else { None }
    }

    #[test]
    fn a_big_room_is_cut() {
        let key = Key::from_seed(&Seed::new());
        let w = |n: usize| Welcome { changes: (0..n).map(|_| change(&key, 60_000)).collect(), ..Welcome::default() };
        assert!(matches!(cut(w(2)), Reply::In(w) if w.changes.len() == 2));
        let mut all = w(12);
        all.names.push(name(&key, "Alice"));
        let ids: Vec<Hash> = all.changes.iter().map(SignedChange::id).collect();
        let Reply::Parts(p) = cut(all) else { panic!("it is big") };
        // The newest ones come at once, and the rest is named in the same order.
        assert!(!p.newest.changes.is_empty() && p.newest.changes.len() < 6 && p.newest.names.is_empty());
        let first = p.items.iter().filter_map(|i| if let Item::Change(id, _) = i { Some(*id) } else { None });
        assert_eq!(first.chain(p.newest.changes.iter().map(SignedChange::id)).collect::<Vec<_>>(), ids);
        assert!(matches!(p.items.last(), Some(Item::Name(_))));
    }

    #[test]
    fn what_doors_give() {
        let key = Key::from_seed(&Seed::new());
        let all: Vec<SignedChange> = (0..20).map(|_| change(&key, 100)).collect();
        let alice = name(&key, "Alice");
        let g = getting(&all, &alice);
        let first = asks(&g, 0).unwrap();
        assert_eq!(first, (0..AT_ONCE).collect::<Vec<_>>());
        let second = asks(&g, 1).unwrap();
        assert_eq!(second, (AT_ONCE..21).collect::<Vec<_>>());

        // Something else than what was asked for, or the same with another signature, doesn't count.
        let mut other = all[0].clone();
        other.sig = change(&key, 100).sig;
        for wrong in [change(&key, 100), other, all[AT_ONCE].clone()] {
            assert!(g.take(0, &first, Part { changes: vec![wrong], ..Part::default() }).is_err());
        }
        assert!(g.take(0, &first, Part::default()).is_err(), "nobody waits for a door that gives nothing");
        assert_eq!(g.percent(), 0);

        // What it doesn't have, and what didn't fit, is asked for again, but not the first at the same door.
        let lacks = vec![print(&pack(&all[0]))];
        g.take(0, &first, Part { changes: all[1..10].to_vec(), lacks, ..Part::default() }).unwrap();
        let again = asks(&g, 0).unwrap();
        assert!(!again.contains(&0) && (10..AT_ONCE).all(|i| again.contains(&i)));
        // The second door doesn't know the newest name yet. But if the first one, which has named it, has it no longer, then
        // they go by another name by now, and the room will say so.
        let lacks = vec![print(&pack(&alice))];
        g.take(1, &second, Part { changes: all[AT_ONCE..].to_vec(), lacks: lacks.clone(), ..Part::default() }).unwrap();
        let rest = asks(&g, 1).unwrap();
        assert!(rest.contains(&0) && !rest.contains(&20));
        assert_eq!(asks(&g, 0).unwrap(), [20]);
        g.take(0, &[20], Part { lacks, ..Part::default() }).unwrap();
        // The first door is slow, so the second one is asked for the same, and the later answer changes nothing.
        let mut twice = rest.clone();
        twice.extend(asks(&g, 1).unwrap_or_default());
        assert!(again.iter().all(|i| twice.contains(i)), "{again:?} {twice:?}");
        g.take(1, &twice, Part { changes: twice.iter().map(|i| all[*i].clone()).collect(), ..Part::default() })
            .unwrap();
        assert!(g.state().is_done());
        let late = Part { changes: again.iter().map(|i| all[*i].clone()).collect(), ..Part::default() };
        g.take(0, &again, late).unwrap();
        assert_eq!((g.percent(), g.kept.all().len()), (100, 20));
        assert!(matches!(g.state().next(0), Next::End));
    }

    #[test]
    fn a_door_that_fails_leaves_its_part_to_the_others() {
        let key = Key::from_seed(&Seed::new());
        let all: Vec<SignedChange> = (0..5).map(|_| change(&key, 100)).collect();
        let g = getting(&all, &name(&key, "Alice"));
        let wants = asks(&g, 0).unwrap();
        assert_eq!(wants.len(), 6);
        wants.iter().for_each(|i| g.state().put_back(0, *i));
        let mut now = asks(&g, 1).unwrap();
        now.sort_unstable();
        assert_eq!(now, wants);
        // If nobody has something, that is no reason to wait forever.
        let lacks = all.iter().map(|c| print(&pack(c))).collect();
        g.take(1, &now, Part { lacks, ..Part::default() }).unwrap();
        assert!(matches!(asks(&g, 1).as_deref(), Some([5])));
        let lacks = vec![g.state().items[5].print()];
        g.take(1, &[5], Part { lacks, ..Part::default() }).unwrap();
        assert!(matches!(g.state().next(1), Next::End) && !g.state().is_done());
        // Once the first door is closed, the room is good enough without a name, but not without a change.
        g.is_alone();
        assert_eq!(g.state().left.len(), 5);
        let mut give = asks(&g, 2).unwrap();
        give.sort_unstable();
        assert_eq!(give, [0, 1, 2, 3, 4]);
        g.take(2, &give, Part { changes: all, ..Part::default() }).unwrap();
        assert!(g.state().is_done() && g.percent() == 100);
    }
}
