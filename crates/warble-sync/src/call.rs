// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The keys of a call. Each call has an encryption group of its own, with exactly the devices in it that are in voice, in
//! a side room or watching a stream, so a member who only passes a call along can't hear it.
//!
//! The device that has been in the call the longest lets others in and out. If it doesn't act within a second, the next
//! one does. A call has no history, so if its group ever splits, the smaller side simply joins the larger one again.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use tracing::info;
use warble_crypto::hybrid::Public;
use warble_crypto::mls::{Group, State, Ticket, package_device};
use warble_crypto::{Hash, Result, media, pack, random};

use crate::members::List;
use crate::room::Me;

/// What devices send each other about a call.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CallMsg {
    /// A device wants to come in. After a split it names an epoch of the side it wants to join.
    Ask {
        by: Hash,
        time: i64,
        into: Option<Hash>,
        package: Vec<u8>,
    },
    Commit {
        count: u64,
        order: Vec<Hash>,
        bytes: Vec<u8>,
    },
    Welcome {
        to: Hash,
        order: Vec<Hash>,
        bytes: Vec<u8>,
    },
    /// Sent every second or two: this device is here, in this epoch, with this many others.
    Here {
        by: Hash,
        time: i64,
        count: u64,
        epoch: Hash,
        size: u32,
    },
    Bye {
        by: Hash,
        time: i64,
    },
    /// The sender has a message about this call that is known by this name, and gives it to whoever didn't get it.
    Has(Hash),
    /// Asks for one of those.
    Want(Hash),
}

impl CallMsg {
    pub fn name(&self) -> Hash {
        Hash::of("warble call", &[&pack(self)])
    }

    /// Whether it is so big that nobody should get it twice. What changes the keys takes tens of kilobytes.
    pub fn is_big(&self) -> bool {
        matches!(self, Self::Ask { .. } | Self::Commit { .. } | Self::Welcome { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallOut {
    /// To one device, or to everyone in the call. Without a link to that one device, it goes to everyone too, and they
    /// pass it on.
    Send(Option<Hash>, CallMsg),
    /// Something that just came in, for those in the call who may not have it.
    Pass(CallMsg),
    /// The keys changed. Voice goes on with these.
    Keys,
    /// Someone came or went.
    Who,
}

#[derive(Clone, Copy)]
pub struct CallCx<'a> {
    pub me: &'a Me,
    pub list: &'a List,
    pub now: i64,
}

/// A device that isn't heard from for this long is taken out.
const SILENT: i64 = 10_000;
/// A device that isn't heard from for this long shows as reconnecting.
const QUIET: i64 = 3000;
const BEAT: i64 = 1500;
const TURN: i64 = 1000;
/// Whoever wants to come in asks again after this long, or later when an answer takes long. Every question that is answered
/// changes the keys for everyone.
const AGAIN: i64 = 3000;
/// Two may change the keys at once. This long afterwards it still counts which of the two changes everyone takes.
const UNDO: i64 = 5000;
/// What someone sent longer ago than this doesn't come any more.
const LATE: i64 = 30_000;
/// Nobody is inside any more when this long nothing came from someone who was.
const LEFT: i64 = 3 * BEAT;
/// A message that someone else has is asked for when it hasn't come by itself for this long.
const MISSING: i64 = 700;
/// How many of the big messages are kept for others.
const KEPT: usize = 12;
/// A line can be late by more than this, but then it takes others who go on without it.
const LATEST: i64 = 20_000;
/// Those who find nobody inside don't all open the call at once. If two do, they find each other soon.
const NEXT: i64 = 300;

/// Someone who wants to come into a call.
#[derive(Clone)]
struct Ask {
    /// When they asked, by their own clock, which may be wrong. It only tells which of their questions is the last one.
    time: i64,
    came: i64,
    package: Vec<u8>,
}

/// How things were before the keys changed.
struct Before {
    state: State,
    order: Vec<Hash>,
    asks: HashMap<Hash, Ask>,
    /// Who made the change that was taken.
    by: Hash,
    /// The number of the epoch that the change led to.
    count: u64,
    at: i64,
}

pub struct Call {
    /// A random name. If two start at once, the lower one wins.
    pub id: Hash,
    group: Option<Group>,
    /// What this device asked with the last few times, the newest at the end. A welcome may be late, or a better one may
    /// follow, so they are kept for a while.
    tickets: VecDeque<(Ticket, i64)>,
    /// Who let this device in, and when it had asked for that.
    by: Option<(Hash, i64)>,
    /// The others took it out and in again, so the next welcome counts in any case.
    anew: bool,
    before: VecDeque<Before>,
    /// Since when it asks to come in, and what it said the last time.
    asks_since: Option<i64>,
    question: Option<CallMsg>,
    /// When someone inside was last heard from while this device wasn't, and how long it takes them to answer at most.
    alive: Option<i64>,
    wait: i64,
    /// Who is in it, the one who came first at the front.
    order: Vec<Hash>,
    heard: HashMap<Hash, i64>,
    asks: HashMap<Hash, Ask>,
    /// When each one asked the question that they came in with, by their own clock.
    asked: HashMap<Hash, i64>,
    gone: HashSet<Hash>,
    /// Who said goodbye lately: when, by their own clock, and when that came. A question from before may still be on its
    /// way.
    left: HashMap<Hash, (i64, i64)>,
    due: Option<i64>,
    beat: i64,
    /// Who in the same call has been in another epoch, and since when.
    apart: HashMap<Hash, i64>,
    /// Until then this device doesn't go over to the others.
    stay: i64,
    /// The names of the last few epochs.
    epochs: VecDeque<Hash>,
    seen: VecDeque<Hash>,
    /// The last big messages, for those who didn't get them.
    kept: VecDeque<(Hash, CallMsg)>,
    /// What others have and this device doesn't: when it asks for that, and whom.
    offered: HashMap<Hash, (i64, Vec<Hash>)>,
    /// How much longer than usual everything takes to a device, in milliseconds.
    late: HashMap<Hash, i64>,
    out: Vec<CallOut>,
}

impl Call {
    fn with(id: Hash, now: i64) -> Self {
        Self {
            id,
            group: None,
            tickets: VecDeque::new(),
            by: None,
            anew: false,
            before: VecDeque::new(),
            asks_since: None,
            question: None,
            alive: None,
            wait: LEFT,
            order: vec![],
            heard: HashMap::new(),
            asks: HashMap::new(),
            asked: HashMap::new(),
            gone: HashSet::new(),
            left: HashMap::new(),
            due: None,
            beat: now,
            apart: HashMap::new(),
            stay: i64::MIN,
            epochs: VecDeque::new(),
            seen: VecDeque::new(),
            kept: VecDeque::new(),
            offered: HashMap::new(),
            late: HashMap::new(),
            out: vec![],
        }
    }

    /// Starts a call with nobody else in it.
    pub fn start(cx: CallCx) -> Result<Self> {
        let mut c = Self::with(Hash(random()), cx.now);
        c.group = Some(Group::create(&cx.me.member, &c.id.0, None)?);
        c.order = vec![cx.me.device];
        c.epochs.extend(c.group.as_ref().map(Group::epoch));
        c.out.push(CallOut::Keys);
        info!("call {}: starts", c.id.short());
        Ok(c)
    }

    /// Asks to come into a call that is there already. Those inside answer at once. If nothing comes for as long as `wait`,
    /// in milliseconds, nobody is inside any more, and those who ask open the call anew.
    pub fn join(cx: CallCx, id: Hash, wait: i64) -> Result<Self> {
        let mut c = Self::with(id, cx.now);
        c.wait = wait;
        info!("call {}: asks to come in", id.short());
        c.ask(cx, None)?;
        Ok(c)
    }

    fn again(&self) -> i64 {
        AGAIN.max(2 * self.wait) + 3 * self.lag()
    }

    /// Says to which devices everything takes longer than usual, because the line there is full. Nobody is taken out or
    /// asked again too soon then, since every change of the keys would fill it even more.
    pub fn set_late(&mut self, late: HashMap<Hash, i64>) {
        self.late = late;
    }

    /// How much longer everything takes at most.
    fn lag(&self) -> i64 {
        self.late.values().copied().max().unwrap_or(0).min(LATEST)
    }

    fn ask(&mut self, cx: CallCx, into: Option<Hash>) -> Result<()> {
        let t = Ticket::new(&cx.me.member)?;
        let m = CallMsg::Ask { by: cx.me.device, time: cx.now, into, package: t.package().to_vec() };
        self.tickets.push_back((t, cx.now));
        if self.tickets.len() > 3 {
            self.tickets.pop_front();
        }
        if self.asks_since.is_none() {
            (self.asks_since, self.alive) = (Some(cx.now), None);
        }
        self.question = Some(m.clone());
        self.send(None, m);
        Ok(())
    }

    /// Someone turns out to be in this call, or on the way into it. If this device still asks to come in, they have to
    /// know.
    pub fn meet(&mut self, device: Hash) {
        if self.group.is_none()
            && let Some(m) = &self.question
        {
            self.out.push(CallOut::Send(Some(device), m.clone()));
        }
    }

    pub fn take(&mut self) -> Vec<CallOut> {
        std::mem::take(&mut self.out)
    }

    pub fn is_in(&self) -> bool {
        self.group.is_some()
    }

    /// Everyone in the call, the one who came first at the front.
    pub fn who(&self) -> &[Hash] {
        &self.order
    }

    /// Whether nothing has come from a device for a few seconds.
    pub fn is_quiet(&self, device: &Hash, now: i64) -> bool {
        self.heard.get(device).is_some_and(|t| now - t > QUIET)
    }

    /// The key for voice and streams, and this device's own place.
    pub fn media(&self) -> Option<(u32, media::Base)> {
        let g = self.group.as_ref()?;
        Some((g.me(), g.media().ok()?))
    }

    pub fn at(&self, place: u32) -> Option<Hash> {
        self.group.as_ref()?.at(place)
    }

    /// The size and the name of this call, for telling which of two is to go on. The larger one does, then the lower.
    pub fn rank(&self) -> (std::cmp::Reverse<usize>, Hash) {
        (std::cmp::Reverse(self.order.len()), self.id)
    }

    /// Says goodbye. The others change the keys.
    pub fn leave(&mut self, cx: CallCx) {
        self.send(None, CallMsg::Bye { by: cx.me.device, time: cx.now });
        self.group = None;
    }

    fn send(&mut self, to: Option<Hash>, m: CallMsg) {
        self.mark(&m);
        self.out.push(CallOut::Send(to, m));
    }

    /// Whether this is the first time this came by.
    fn mark(&mut self, m: &CallMsg) -> bool {
        let h = m.name();
        if self.seen.contains(&h) {
            return false;
        }
        if m.is_big() {
            self.kept.push_back((h, m.clone()));
            if self.kept.len() > KEPT {
                self.kept.pop_front();
            }
        }
        self.offered.remove(&h);
        self.seen.push_back(h);
        if self.seen.len() > 500 {
            self.seen.pop_front();
        }
        true
    }

    /// Takes something about this call from a device of the room. What goes to everyone is passed on once, for those
    /// who have no direct link.
    pub fn receive(&mut self, cx: CallCx, from: &Hash, m: CallMsg) -> Result<()> {
        match m {
            CallMsg::Has(h) if self.seen.contains(&h) || self.offered.len() > 100 => return Ok(()),
            CallMsg::Has(h) => {
                let due = cx.now + MISSING + self.lag();
                self.offered.entry(h).or_insert((due, vec![])).1.push(*from);
                return Ok(());
            }
            CallMsg::Want(h) => {
                let have = self.kept.iter().find(|(k, _)| *k == h);
                self.out.extend(have.map(|(_, m)| CallOut::Send(Some(*from), m.clone())));
                return Ok(());
            }
            _ => {}
        }
        if !self.mark(&m) {
            return Ok(());
        }
        let pass = !matches!(&m, CallMsg::Welcome { to, .. } if *to == cx.me.device);
        if pass && self.is_in() {
            self.out.push(CallOut::Pass(m.clone()));
        }
        match m {
            CallMsg::Ask { by, time, into, package } => {
                if into.is_some_and(|e| !self.epochs.contains(&e)) {
                    return Ok(());
                }
                let newer = self.asks.get(&by).is_none_or(|a| time > a.time)
                    && self.left.get(&by).is_none_or(|(t, _)| time >= *t);
                if by != cx.me.device && newer && cx.list.device(&by).is_some() {
                    self.asks.insert(by, Ask { time, came: cx.now, package });
                    self.gone.remove(&by);
                    self.heard.insert(by, cx.now);
                    self.due.get_or_insert(cx.now);
                    // They wait a moment for a sign that anyone is in here.
                    if let Some(here) = self.here(cx) {
                        self.send(Some(by), here);
                    }
                }
            }
            CallMsg::Commit { count, order, bytes } => self.on_commit(cx, count, order, &bytes)?,
            CallMsg::Welcome { to, order, bytes } => {
                if to == cx.me.device {
                    self.on_welcome(cx, order, &bytes);
                }
            }
            CallMsg::Here { by, time, count, epoch, size } => {
                if self.order.contains(&by) {
                    self.heard.insert(by, cx.now);
                }
                let Some(g) = &self.group else {
                    self.alive = Some(cx.now);
                    // Whoever is inside needs nobody to let them in, so this device won't either.
                    if self.asks.get(&by).is_some_and(|a| a.time < time) {
                        self.asks.remove(&by);
                    }
                    return Ok(());
                };
                if epoch == g.epoch() || by == cx.me.device {
                    // It is in, so it has the answer to all that it asked before.
                    if self.asks.get(&by).is_some_and(|a| a.time < time) {
                        self.asks.remove(&by);
                    }
                    self.apart.remove(&by);
                    return Ok(());
                }
                // They are in another epoch of the same call. For a moment that is normal, but not for someone who is alone
                // in theirs because the answer to their question took too long.
                let since = *self.apart.entry(by).or_insert(cx.now);
                let wait = if self.order.len() > 1 { 2000 + 2 * self.lag() } else { 0 };
                let theirs = (std::cmp::Reverse(size), std::cmp::Reverse(count), epoch);
                let mine = (std::cmp::Reverse(self.order.len() as u32), std::cmp::Reverse(g.count()), g.epoch());
                if cx.now - since >= wait && cx.now > self.stay && theirs < mine {
                    info!("call {}: goes over to those with keys {count}", self.id.short());
                    self.apart.clear();
                    self.group = None;
                    self.order = vec![];
                    self.ask(cx, Some(epoch))?;
                    self.alive = Some(cx.now);
                    self.out.push(CallOut::Who);
                }
            }
            CallMsg::Bye { by, time } => {
                // It may have come back since, and the goodbye took a longer way.
                let last = self.asks.get(&by).map(|a| a.time).max(self.asked.get(&by).copied());
                if last.is_some_and(|t| t > time) {
                    return Ok(());
                }
                if self.order.contains(&by) {
                    self.gone.insert(by);
                    self.due.get_or_insert(cx.now);
                }
                self.asks.remove(&by);
                // They may have left more than once, and this may be the earlier time.
                if cx.list.device(&by).is_some() && self.left.get(&by).is_none_or(|(t, _)| time > *t) {
                    self.left.insert(by, (time, cx.now));
                }
                // If it asks again, it isn't because the answer is still on its way.
                self.asked.remove(&by);
            }
            CallMsg::Has(_) | CallMsg::Want(_) => {}
        }
        Ok(())
    }

    fn here(&self, cx: CallCx) -> Option<CallMsg> {
        let g = self.group.as_ref()?;
        let size = self.order.len() as u32;
        Some(CallMsg::Here { by: cx.me.device, time: cx.now, count: g.count(), epoch: g.epoch(), size })
    }

    fn on_commit(&mut self, cx: CallCx, count: u64, order: Vec<Hash>, bytes: &[u8]) -> Result<()> {
        let Some(g) = &mut self.group else { return Ok(()) };
        let (me, list) = (cx.me.device, cx.list);
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        if count == g.count() + 1 {
            let state = g.state();
            // Only devices of this room come in, and nobody is thrown out who is still here and belongs.
            let Ok(staged) = g.read_commit(bytes, &keys) else { return Ok(()) };
            let c = &staged.change;
            if c.fingerprint.is_some() {
                return Ok(());
            }
            if c.removes.contains(&me) {
                if c.adds.contains(&me) {
                    // It asked twice, and comes in anew with the next welcome.
                    (self.by, self.anew) = (None, true);
                    return Ok(());
                }
                // The others took it out because they heard nothing from it for a while.
                info!("call {}: was taken out", self.id.short());
                (self.group, self.order) = (None, vec![]);
                self.out.push(CallOut::Who);
                return self.ask(cx, None);
            }
            let by = c.by;
            g.apply(staged)?;
            self.note(cx, state, by, count);
            self.now_in(cx, order);
            return Ok(());
        }
        // Someone changed the keys at the same moment as someone else. Everyone takes the change of whoever came first.
        let Some(i) = self.before.iter().position(|b| b.count == count) else { return Ok(()) };
        let b = &self.before[i];
        let Ok(mut g) = Group::load(&self.id.0, b.state.clone()) else { return Ok(()) };
        let Ok(staged) = g.read_commit(bytes, &keys) else { return Ok(()) };
        let c = &staged.change;
        if c.fingerprint.is_some() || c.removes.contains(&me) {
            return Ok(());
        }
        if !is_before(&b.order, &c.by, &b.by) {
            // The others are about to come over, so this device doesn't go to them.
            self.stay = cx.now + UNDO;
            return Ok(());
        }
        let (by, asks) = (c.by, b.asks.clone());
        g.apply(staged)?;
        self.before.truncate(i + 1);
        self.before[i].by = by;
        self.group = Some(g);
        // Whoever came in with the other change still has to.
        for (d, a) in asks {
            self.asks.entry(d).or_insert(a);
        }
        self.now_in(cx, order);
        // The others hear at once which one it is.
        self.beat = cx.now - BEAT;
        Ok(())
    }

    /// Remembers how things were, in case someone else changed the keys at the same moment.
    fn note(&mut self, cx: CallCx, state: State, by: Hash, count: u64) {
        let (order, asks) = (self.order.clone(), self.asks.clone());
        self.before.push_back(Before { state, order, asks, by, count, at: cx.now });
        if self.before.len() > 3 {
            self.before.pop_front();
        }
    }

    fn on_welcome(&mut self, cx: CallCx, order: Vec<Hash>, bytes: &[u8]) {
        let list = cx.list;
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        let joined = self.tickets.iter().rev().find_map(|(t, at)| {
            let check = |_: &[Hash], print: Option<Hash>| match print {
                None => Ok(()),
                Some(_) => Err(warble_crypto::Error::Refused("this is not a call")),
            };
            Some((Group::join(&self.id.0, t.clone(), bytes, &keys, check).ok()?, *at))
        });
        let Some((g, asked)) = joined else { return };
        let Some(by) = g.let_in() else { return };
        // Two may have let it in at the same moment, or the same one did it again after going back.
        if let (Some(old), Some((was, then))) = (&self.group, &self.by) {
            let later = g.count() > old.count() && (asked > *then || by == *was);
            if !later && !is_before(&self.order, &by, was) {
                return;
            }
        } else if let Some(old) = self.group.as_ref().filter(|_| !self.anew) {
            // It had opened the call by itself, because it heard from nobody. The larger one goes on.
            let size = |g: &Group| std::cmp::Reverse(g.members().len());
            if (size(old), std::cmp::Reverse(old.count()), old.epoch())
                < (size(&g), std::cmp::Reverse(g.count()), g.epoch())
            {
                return;
            }
        }
        self.group = Some(g);
        self.by = Some((by, asked));
        self.before.clear();
        self.now_in(cx, order);
        // They may have heard the same question once more since, and don't have to answer that.
        self.beat = cx.now - BEAT;
    }

    /// The keys changed: notes who is in it now.
    fn now_in(&mut self, cx: CallCx, order: Vec<Hash>) {
        let Some(g) = &self.group else { return };
        (self.asks_since, self.question, self.anew) = (None, None, false);
        let inside: Vec<Hash> = g.members().into_iter().map(|(_, d)| d).collect();
        // The order is only a matter of whose turn it is, so what the group itself says about who is in it counts.
        let mut new: Vec<Hash> = order.into_iter().filter(|d| inside.contains(d)).collect();
        new.dedup();
        new.extend(inside.iter().filter(|d| !new.contains(d)).copied().collect::<Vec<_>>());
        for d in &new {
            if let Some(a) = self.asks.remove(d) {
                self.asked.insert(*d, a.time);
            }
            self.heard.entry(*d).or_insert(cx.now);
        }
        self.heard.retain(|d, _| new.contains(d));
        self.gone.retain(|d| new.contains(d));
        self.asked.retain(|d, _| new.contains(d));
        self.apart.clear();
        self.epochs.push_front(g.epoch());
        self.epochs.truncate(8);
        self.due = None;
        info!("call {}: keys {} with {} inside", self.id.short(), g.count(), new.len());
        if new != self.order {
            self.order = new;
            self.out.push(CallOut::Who);
        }
        self.out.push(CallOut::Keys);
    }

    pub fn tick(&mut self, cx: CallCx) -> Result<()> {
        self.tickets.retain(|(_, t)| cx.now - t < SILENT);
        let lag = self.lag();
        self.before.retain(|b| cx.now - b.at < UNDO + 2 * lag);
        self.ask_for_missing(cx.now);
        // Their clock may be set back, so this doesn't count for long.
        self.left.retain(|_, (_, came)| cx.now - *came < LATE);
        if self.group.is_none() {
            // Nobody who could let it in is there any more, or none of them gets through. It goes on alone, so that others
            // can come in here. Those who are in the same call by another way find each other as after any other split.
            // When there was no sign of anyone inside, the others who ask are all there is. One of them opens the call, the
            // one with the lowest name first, and lets the others in.
            let others = self.asks.iter().filter(|(_, a)| cx.now - a.came < 2 * self.again());
            let turn = others.filter(|(d, _)| **d < cx.me.device).count() as i64 * NEXT;
            let empty = match self.alive {
                None => self.asks_since.is_some_and(|t| cx.now - t > self.wait + 2 * lag + turn),
                Some(t) => cx.now - t > LEFT.max(self.wait) + 2 * lag + turn,
            };
            if empty || self.asks_since.is_some_and(|t| cx.now - t > SILENT + 3 * lag) {
                let who = if empty { "nobody is inside" } else { "nobody lets this device in" };
                info!("call {}: {who}, so it is opened anew. {} more ask", self.id.short(), self.asks.len());
                self.group = Some(Group::create(&cx.me.member, &self.id.0, None)?);
                self.by = None;
                self.now_in(cx, vec![cx.me.device]);
                // Those who ask hear of it at once.
                self.beat = cx.now - BEAT;
                return Ok(());
            }
            if self.tickets.back().is_none_or(|(_, t)| cx.now - t > self.again()) {
                self.ask(cx, None)?;
            }
            return Ok(());
        }
        if cx.now - self.beat >= BEAT {
            self.beat = cx.now;
            if let Some(m) = self.here(cx) {
                self.send(None, m);
            }
        }
        let me = cx.me.device;
        let dead = |d: &Hash| {
            let late = self.late.get(d).copied().unwrap_or(0).min(LATEST);
            let silent = self.heard.get(d).is_some_and(|t| cx.now - t > SILENT + 3 * late);
            *d != me && (self.gone.contains(d) || silent || cx.list.device(d).is_none())
        };
        let remove: Vec<Hash> = self.order.iter().filter(|d| dead(d)).copied().collect();
        self.asks.retain(|d, a| cx.list.device(d).is_some() && cx.now - a.came < LATE);
        // Whoever asks again right after they came in may just not have had the answer yet.
        let again = |d: &Hash, a: &Ask| {
            let soon = self.asked.get(d).is_some_and(|t| a.time - t < SILENT);
            self.order.contains(d) && soon && cx.now - a.came < 2000
        };
        if remove.is_empty() && self.asks.iter().all(|(d, a)| again(d, a)) {
            self.due = None;
            return Ok(());
        }
        let since = *self.due.get_or_insert(cx.now);
        // The one who came first does it, then the next.
        let turn = self.order.iter().filter(|d| !remove.contains(d)).position(|d| *d == me).unwrap_or(0) as i64;
        if cx.now < since + 50 + turn * (TURN + lag) {
            return Ok(());
        }
        self.change(cx, remove)
    }

    /// Asks for what others have and what didn't come here in time.
    fn ask_for_missing(&mut self, now: i64) {
        let mut want = vec![];
        self.offered.retain(|h, (due, by)| {
            if now >= *due {
                *due = now + AGAIN;
                want.extend(by.pop().map(|d| (d, *h)));
            }
            now < *due && !by.is_empty()
        });
        self.out.extend(want.into_iter().map(|(d, h)| CallOut::Send(Some(d), CallMsg::Want(h))));
    }

    fn change(&mut self, cx: CallCx, mut remove: Vec<Hash>) -> Result<()> {
        let list = cx.list;
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        let Some(state) = self.group.as_ref().map(Group::state) else { return Ok(()) };
        self.note(cx, state, cx.me.device, 0);
        let mut add = vec![];
        for (d, Ask { package: p, time, .. }) in std::mem::take(&mut self.asks) {
            self.asked.insert(d, time);
            if matches!(package_device(&p, &keys), Ok(x) if x == d) {
                // One who lost their keys comes in anew.
                if self.order.contains(&d) && !remove.contains(&d) {
                    remove.push(d);
                }
                add.push((d, p));
            }
        }
        let Some(g) = &mut self.group else { return Ok(()) };
        let packages: Vec<_> = add.iter().map(|(_, p)| p.clone()).collect();
        info!("call {}: lets {} in and takes {} out", self.id.short(), add.len(), remove.len());
        let made = g.change(&cx.me.member, &packages, &remove, None)?;
        g.keep()?;
        let count = g.count();
        if let Some(b) = self.before.back_mut() {
            b.count = count;
        }
        let mut order: Vec<Hash> = self.order.iter().filter(|d| !remove.contains(d)).copied().collect();
        order.extend(add.iter().map(|(d, _)| *d));
        self.send(None, CallMsg::Commit { count, order: order.clone(), bytes: made.commit });
        if let Some(bytes) = made.welcome {
            for (d, _) in &add {
                self.send(Some(*d), CallMsg::Welcome { to: *d, order: order.clone(), bytes: bytes.clone() });
            }
        }
        for d in &remove {
            self.heard.remove(d);
            self.gone.remove(d);
        }
        self.now_in(cx, order);
        Ok(())
    }
}

/// Whether `a` came into the call before `b`.
fn is_before(order: &[Hash], a: &Hash, b: &Hash) -> bool {
    let place = |d: &Hash| order.iter().position(|o| o == d).unwrap_or(usize::MAX);
    place(a) < place(b)
}
