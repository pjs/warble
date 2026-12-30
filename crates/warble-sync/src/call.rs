// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The keys of a call. Each call has an encryption group of its own, with exactly the devices in it that are in voice, in
//! a side room or watching a stream, so a member who only passes a call along can't hear it.
//!
//! The device that has been in the call the longest lets others in and out. If it doesn't act within a second, the next
//! one does. A call has no history, so if its group ever splits, the smaller side simply joins the larger one again.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::Public;
use warble_crypto::mls::{Group, Ticket, package_device};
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
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallOut {
    /// To one device, or to everyone in the call. Without a link to that one device, it goes to everyone too, and they
    /// pass it on.
    Send(Option<Hash>, CallMsg),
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

/// Someone who wants to come into a call.
struct Ask {
    /// When they asked, by their own clock, which may be wrong. It only tells which of their questions is the last one.
    time: i64,
    came: i64,
    package: Vec<u8>,
}

pub struct Call {
    /// A random name. If two start at once, the lower one wins.
    pub id: Hash,
    group: Option<Group>,
    ticket: Option<(Ticket, i64)>,
    /// Since when it asks to come in.
    asks_since: Option<i64>,
    /// Who is in it, the one who came first at the front.
    order: Vec<Hash>,
    heard: HashMap<Hash, i64>,
    asks: HashMap<Hash, Ask>,
    gone: HashSet<Hash>,
    due: Option<i64>,
    beat: i64,
    /// Who in the same call has been in another epoch, and since when.
    apart: HashMap<Hash, i64>,
    /// The names of the last few epochs.
    epochs: VecDeque<Hash>,
    seen: VecDeque<Hash>,
    out: Vec<CallOut>,
}

impl Call {
    fn with(id: Hash, now: i64) -> Self {
        Self {
            id,
            group: None,
            ticket: None,
            asks_since: None,
            order: vec![],
            heard: HashMap::new(),
            asks: HashMap::new(),
            gone: HashSet::new(),
            due: None,
            beat: now,
            apart: HashMap::new(),
            epochs: VecDeque::new(),
            seen: VecDeque::new(),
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
        Ok(c)
    }

    /// Asks to come into a call that is there already.
    pub fn join(cx: CallCx, id: Hash) -> Result<Self> {
        let mut c = Self::with(id, cx.now);
        c.ask(cx, None)?;
        Ok(c)
    }

    fn ask(&mut self, cx: CallCx, into: Option<Hash>) -> Result<()> {
        let t = Ticket::new(&cx.me.member)?;
        let m = CallMsg::Ask { by: cx.me.device, time: cx.now, into, package: t.package().to_vec() };
        self.ticket = Some((t, cx.now));
        self.asks_since.get_or_insert(cx.now);
        self.send(None, m);
        Ok(())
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
        let h = Hash::of("warble call", &[&pack(m)]);
        if self.seen.contains(&h) {
            return false;
        }
        self.seen.push_back(h);
        if self.seen.len() > 500 {
            self.seen.pop_front();
        }
        true
    }

    /// Takes something about this call from a device of the room. What goes to everyone is passed on once, for those
    /// who have no direct link.
    pub fn receive(&mut self, cx: CallCx, m: CallMsg) -> Result<()> {
        if !self.mark(&m) {
            return Ok(());
        }
        let pass = !matches!(&m, CallMsg::Welcome { to, .. } if *to == cx.me.device);
        if pass && self.is_in() {
            self.out.push(CallOut::Send(None, m.clone()));
        }
        match m {
            CallMsg::Ask { by, time, into, package } => {
                if into.is_some_and(|e| !self.epochs.contains(&e)) {
                    return Ok(());
                }
                let newer = self.asks.get(&by).is_none_or(|a| time > a.time);
                if by != cx.me.device && newer && cx.list.device(&by).is_some() {
                    self.asks.insert(by, Ask { time, came: cx.now, package });
                    self.gone.remove(&by);
                    self.heard.insert(by, cx.now);
                    self.due.get_or_insert(cx.now);
                }
            }
            CallMsg::Commit { count, order, bytes } => self.on_commit(cx, count, order, &bytes)?,
            CallMsg::Welcome { to, order, bytes } => {
                if to == cx.me.device {
                    self.on_welcome(cx, order, &bytes);
                }
            }
            CallMsg::Here { by, count, epoch, size, .. } => {
                if self.order.contains(&by) {
                    self.heard.insert(by, cx.now);
                }
                let Some(g) = &self.group else { return Ok(()) };
                if epoch == g.epoch() || by == cx.me.device {
                    self.apart.remove(&by);
                    return Ok(());
                }
                // They are in another epoch of the same call. For a moment that is normal.
                let since = *self.apart.entry(by).or_insert(cx.now);
                let theirs = (std::cmp::Reverse(size), std::cmp::Reverse(count), epoch);
                let mine = (std::cmp::Reverse(self.order.len() as u32), std::cmp::Reverse(g.count()), g.epoch());
                if cx.now - since > 2000 && theirs < mine {
                    self.apart.clear();
                    self.group = None;
                    self.order = vec![];
                    self.ask(cx, Some(epoch))?;
                    self.out.push(CallOut::Who);
                }
            }
            CallMsg::Bye { by, .. } => {
                if self.order.contains(&by) {
                    self.gone.insert(by);
                    self.due.get_or_insert(cx.now);
                }
                self.asks.remove(&by);
            }
        }
        Ok(())
    }

    fn on_commit(&mut self, cx: CallCx, count: u64, order: Vec<Hash>, bytes: &[u8]) -> Result<()> {
        let Some(g) = &mut self.group else { return Ok(()) };
        if count != g.count() + 1 {
            return Ok(());
        }
        let list = cx.list;
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        // Only devices of this room come in, and nobody is thrown out who is still here and belongs.
        let Ok(staged) = g.read_commit(bytes, &keys) else { return Ok(()) };
        if staged.change.fingerprint.is_some() || staged.change.removes.contains(&cx.me.device) {
            return Ok(());
        }
        g.apply(staged)?;
        self.now_in(cx, order);
        Ok(())
    }

    fn on_welcome(&mut self, cx: CallCx, order: Vec<Hash>, bytes: &[u8]) {
        let Some((ticket, _)) = self.ticket.take() else { return };
        let list = cx.list;
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        if let Ok(g) = Group::join(&self.id.0, ticket, bytes, &keys, |_, print| match print {
            None => Ok(()),
            Some(_) => Err(warble_crypto::Error::Refused("this is not a call")),
        }) {
            self.group = Some(g);
            self.now_in(cx, order);
        }
    }

    /// The keys changed: notes who is in it now.
    fn now_in(&mut self, cx: CallCx, order: Vec<Hash>) {
        let Some(g) = &self.group else { return };
        self.asks_since = None;
        let inside: Vec<Hash> = g.members().into_iter().map(|(_, d)| d).collect();
        // The order is only a matter of whose turn it is, so what the group itself says about who is in it counts.
        let mut new: Vec<Hash> = order.into_iter().filter(|d| inside.contains(d)).collect();
        new.dedup();
        new.extend(inside.iter().filter(|d| !new.contains(d)).copied().collect::<Vec<_>>());
        for d in &new {
            self.asks.remove(d);
            self.heard.entry(*d).or_insert(cx.now);
        }
        self.heard.retain(|d, _| new.contains(d));
        self.gone.retain(|d| new.contains(d));
        self.apart.clear();
        self.epochs.push_front(g.epoch());
        self.epochs.truncate(8);
        self.due = None;
        if new != self.order {
            self.order = new;
            self.out.push(CallOut::Who);
        }
        self.out.push(CallOut::Keys);
    }

    pub fn tick(&mut self, cx: CallCx) -> Result<()> {
        if self.group.is_none() {
            // Nobody who could let it in is there any more, or none of them gets through. It goes on alone, so that others
            // can come in here. Those who are in the same call by another way find each other as after any other split.
            if self.asks_since.is_some_and(|t| cx.now - t > SILENT) {
                self.group = Some(Group::create(&cx.me.member, &self.id.0, None)?);
                self.ticket = None;
                self.now_in(cx, vec![cx.me.device]);
                return Ok(());
            }
            if self.ticket.as_ref().is_none_or(|(_, t)| cx.now - t > 3000) {
                self.ask(cx, None)?;
            }
            return Ok(());
        }
        if cx.now - self.beat >= BEAT {
            self.beat = cx.now;
            let g = self.group.as_ref().expect("checked above");
            let (count, epoch, size) = (g.count(), g.epoch(), self.order.len() as u32);
            self.send(None, CallMsg::Here { by: cx.me.device, time: cx.now, count, epoch, size });
        }
        let me = cx.me.device;
        let dead = |d: &Hash| {
            let silent = self.heard.get(d).is_some_and(|t| cx.now - t > SILENT);
            *d != me && (self.gone.contains(d) || silent || cx.list.device(d).is_none())
        };
        let remove: Vec<Hash> = self.order.iter().filter(|d| dead(d)).copied().collect();
        self.asks.retain(|d, a| cx.list.device(d).is_some() && cx.now - a.came < 30_000);
        if remove.is_empty() && self.asks.is_empty() {
            self.due = None;
            return Ok(());
        }
        let since = *self.due.get_or_insert(cx.now);
        // The one who came first does it, then the next.
        let turn = self.order.iter().filter(|d| !remove.contains(d)).position(|d| *d == me).unwrap_or(0) as i64;
        if cx.now < since + 50 + turn * TURN {
            return Ok(());
        }
        self.change(cx, remove)
    }

    fn change(&mut self, cx: CallCx, mut remove: Vec<Hash>) -> Result<()> {
        let list = cx.list;
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        let mut add = vec![];
        for (d, Ask { package: p, .. }) in std::mem::take(&mut self.asks) {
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
        let made = g.change(&cx.me.member, &packages, &remove, None)?;
        g.keep()?;
        let count = g.count();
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
