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
use warble_crypto::{Hash, Result, media, pack, random, seal};

use crate::members::List;
use crate::room::Me;

/// What devices send each other about a call.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CallMsg {
    /// A device wants to come in, since some moment by its own clock. After a split it names an epoch of the side it wants
    /// to join. What it takes to let it in is big, so only whoever does that gets the package. One device gets it unasked,
    /// the others ask for it by its name.
    Ask {
        by: Hash,
        time: i64,
        since: i64,
        into: Option<Hash>,
        package: Hash,
        to: Option<Hash>,
    },
    Package(Vec<u8>),
    /// A device is about to change the keys, and lets these in. The change itself takes a while on a slow line, about as
    /// many milliseconds as it says.
    Soon {
        by: Hash,
        count: u64,
        adds: Vec<Hash>,
        takes: u32,
    },
    Commit {
        count: u64,
        order: Vec<Hash>,
        bytes: Vec<u8>,
    },
    Welcome {
        to: Vec<Hash>,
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
    /// The sender has the change that led to the epoch with this number, and gives it to whoever didn't get it.
    Has(Hash, u64),
    /// Asks for one of those.
    Want(Hash),
    /// Something big that the device is to give to these, too.
    Hand(Vec<Hash>, Box<Self>),
}

impl CallMsg {
    pub fn name(&self) -> Hash {
        Hash::of("warble call", &[&pack(self)])
    }

    /// Whether it is so big that nobody should get it twice. What changes the keys takes tens of kilobytes.
    pub fn is_big(&self) -> bool {
        matches!(self, Self::Package(_) | Self::Commit { .. } | Self::Welcome { .. } | Self::Hand(..))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallOut {
    /// To one device, or to everyone in the call. Without a link to that one device, it goes to everyone too, and they
    /// pass it on.
    Send(Option<Hash>, CallMsg),
    /// To some of those in the call.
    Share(Vec<Hash>, CallMsg),
    /// Something that just came in, for those in the call who may not have it.
    Pass(CallMsg),
    /// The keys changed. What the others say may come with these now.
    Keys {
        /// Whether this device goes on speaking with the ones before, until it hears [`CallOut::Speak`].
        wait: bool,
        /// Whether someone who had them is no longer in the room, so the keys before that count for less long. With those of
        /// someone who only left the call, the others go on speaking until all of them have the new ones.
        removed: bool,
    },
    /// Everyone has the last keys, so this device speaks with them from now on.
    Speak,
    /// Someone who was let in has the keys now, so voices may go to them.
    There,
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
/// How much longer it may be silent if a link to it has just begun, so that it isn't taken out right before it is heard.
const FRESH: i64 = 2000;
/// A device that isn't heard from for this long shows as reconnecting.
const QUIET: i64 = 3000;
const BEAT: i64 = 1500;
/// After a link began, the next sign of life comes this long after the last one. Many links may begin at once.
const SOONER: i64 = 300;
const TURN: i64 = 1000;
/// Whoever wants to come in asks again after this long, or later when an answer takes long. Every question that is answered
/// changes the keys for everyone.
const AGAIN: i64 = 3000;
/// After this long without trouble, it counts as over.
const CALM: i64 = 60_000;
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
/// How long someone who was let in has to get the answer. Until then the same question isn't answered once more.
const ANSWER: i64 = 5000;
/// How much longer than that anything big may take over a line that is known to be slow.
const SLOW: i64 = 4000;
/// How many bytes such a line takes in a millisecond.
const PACE: i64 = 30;
/// How long everyone goes on speaking with the keys that all of them have while a change is on its way to some. Over a
/// slow line, what it takes there comes on top. When it puts someone out, that is less, but no less than it takes over a
/// slow line.
const SPEAK: i64 = 5000;
const SPEAK_OUT: i64 = 1000;
const SPEAK_OUT_SLOW: i64 = 3000;
/// If one change follows another, it is no longer than this for all of them. `media::GRACE` is longer still.
const SPEAK_ALL: i64 = 20_000;
/// It never counts on a change being on its way for longer than this.
const LONGEST: i64 = 30_000;
/// This much time doesn't pass between two looks at the clock, unless someone set it or the PC slept. Then only so much
/// counts.
const LEAP: i64 = 5000;
const STEP: i64 = 1000;
/// Whoever stood still for longer than this may have been taken out meanwhile, without knowing it.
const ASLEEP: i64 = SILENT - 2 * BEAT;
/// A line can be late by more than this, but then it takes others who go on without it.
const LATEST: i64 = 20_000;
/// Those who find nobody inside don't all open the call at once. If two do, they find each other soon.
const NEXT: i64 = 300;

/// While this device waits for others before it speaks with the last keys.
struct Waits {
    /// Who doesn't have them yet as far as this device knows.
    who: HashSet<Hash>,
    /// When it speaks with them in any case.
    until: i64,
    /// When it does even if they change once more.
    end: i64,
    /// Who has the keys that it speaks with until then.
    hear: HashSet<Hash>,
}

/// Someone who wants to come into a call.
#[derive(Clone)]
struct Ask {
    /// When they asked, by their own clock, which may be wrong. It only tells which of their questions is the last one.
    time: i64,
    /// Since when they ask, by the same clock.
    since: i64,
    came: i64,
    name: Hash,
    package: Option<Vec<u8>>,
    /// Who told of it, and when this device doesn't wait for the package any more.
    from: Hash,
    due: Option<i64>,
}

/// A change of the keys that someone has promised.
#[derive(Clone, Copy)]
struct Soon {
    count: u64,
    /// When this device heard of it.
    at: i64,
    /// Until then this device leaves it to them.
    until: i64,
    /// How long it takes them to hand it out.
    takes: i64,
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
    /// What this device asked with the last few times, the newest at the end, and what the others need of it. A welcome may
    /// be late, or a better one may follow, so they are kept for a while.
    tickets: VecDeque<(Ticket, i64, CallMsg)>,
    /// Who let this device in, and when it had asked for that.
    by: Option<(Hash, i64)>,
    /// The others took it out and in again, so the next welcome counts in any case.
    anew: bool,
    before: VecDeque<Before>,
    /// Since when it asks to come in, and what it said the last time.
    asks_since: Option<i64>,
    question: Option<CallMsg>,
    /// Someone said that they let this device in, and until when that should be here.
    promised: Option<(i64, Hash)>,
    /// When someone inside was last heard from while this device wasn't, and how long it takes them to answer at most.
    alive: Option<i64>,
    wait: Option<i64>,
    /// Who is in it, the one who came first at the front.
    order: Vec<Hash>,
    heard: HashMap<Hash, i64>,
    /// Those that a link began to since they were last heard from.
    fresh: HashSet<Hash>,
    asks: HashMap<Hash, Ask>,
    /// When each one asked the question that they came in with, by their own clock, when they should have the answer, and who
    /// gave it.
    asked: HashMap<Hash, (i64, i64, Option<Hash>)>,
    gone: HashSet<Hash>,
    /// Who said goodbye lately: when, by their own clock, and when that came. A question from before may still be on its
    /// way.
    left: HashMap<Hash, (i64, i64)>,
    due: Option<i64>,
    beat: i64,
    /// A link has begun since.
    hurry: bool,
    /// The time when it was last used, and how much the clock was set back since the start. Without that, everything here
    /// would stand still until it is as late again.
    clock: (i64, i64),
    /// This device stood still for a while, as when a PC sleeps. Who showed since that they still have the same keys.
    woke: Option<HashSet<Hash>>,
    /// Someone else is about to change the keys to these numbers, so this device leaves it to them for a while.
    soon: Vec<Soon>,
    /// The keys of the devices in here. Whoever was just removed from the room may have changed the keys before they knew,
    /// and by then some of the others didn't know either.
    known: HashMap<Hash, Public>,
    /// The keys of those who have asked to come in lately, and when that was. Someone may be let in just before the room
    /// removes them, and that change still counts, or everyone who hears of it later than of the removal would miss all that
    /// come after it. Whoever has the keys takes them out again right away. This isn't kept for long, because someone in here
    /// who doesn't know yet could let them in again until then.
    came: HashMap<Hash, (Public, i64)>,
    /// Those whose change was taken although they had been removed. That happens once only.
    last_word: HashSet<Hash>,
    /// What this device sent lately has left it by then.
    busy: i64,
    waits: Option<Waits>,
    /// Who was let in and hasn't shown yet that they have the keys, and when they are taken to have them in any case. Until
    /// then a voice would be nothing but noise to them, and on a slow line it would hold up the keys.
    comes: HashMap<Hash, i64>,
    /// Who is known to have the last keys.
    have: HashSet<Hash>,
    /// Who else comes in together with this device.
    with_me: Vec<Hash>,
    /// The epoch each one was in when they were last heard from.
    where_at: HashMap<Hash, Hash>,
    /// When they said so, by their own clock.
    said: HashMap<Hash, i64>,
    /// Who in the same call has been in another epoch, which one, and since when.
    apart: HashMap<Hash, (Hash, i64)>,
    /// Until then this device doesn't go over to the others.
    stay: i64,
    /// The same after this device changed the keys by itself.
    lead: i64,
    /// How often it went over to them lately, and when it did last.
    overs: (u32, i64),
    /// The names of the last few epochs.
    epochs: VecDeque<Hash>,
    /// Those that this device has gone through since it came in. Whoever is still there comes after it, not the other way
    /// round.
    passed: VecDeque<Hash>,
    /// Who had the same keys as this device and has gone on since.
    ahead: HashSet<Hash>,
    seen: VecDeque<Hash>,
    /// The last big messages, for those who didn't get them.
    kept: VecDeque<(Hash, CallMsg)>,
    /// What others have and this device doesn't: when it asks for that, and whom.
    offered: HashMap<Hash, (i64, Vec<Hash>)>,
    /// How much longer than usual everything takes to a device, in milliseconds.
    late: HashMap<Hash, i64>,
    /// Who is only reached over a slow line.
    slow: HashSet<Hash>,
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
            promised: None,
            alive: None,
            wait: None,
            order: vec![],
            heard: HashMap::new(),
            fresh: HashSet::new(),
            asks: HashMap::new(),
            asked: HashMap::new(),
            gone: HashSet::new(),
            left: HashMap::new(),
            due: None,
            beat: now,
            hurry: false,
            clock: (now, 0),
            woke: None,
            soon: vec![],
            known: HashMap::new(),
            came: HashMap::new(),
            last_word: HashSet::new(),
            busy: i64::MIN,
            waits: None,
            comes: HashMap::new(),
            have: HashSet::new(),
            with_me: vec![],
            where_at: HashMap::new(),
            said: HashMap::new(),
            apart: HashMap::new(),
            stay: i64::MIN,
            lead: i64::MIN,
            overs: (0, now),
            epochs: VecDeque::new(),
            passed: VecDeque::new(),
            ahead: HashSet::new(),
            seen: VecDeque::new(),
            kept: VecDeque::new(),
            offered: HashMap::new(),
            late: HashMap::new(),
            slow: HashSet::new(),
            out: vec![],
        }
    }

    /// Starts a call with nobody else in it.
    pub fn start(cx: CallCx) -> Result<Self> {
        let mut c = Self::with(Hash(random()), cx.now);
        c.group = Some(Group::create(&cx.me.member, &c.id.0, None)?);
        c.order = vec![cx.me.device];
        c.epochs.extend(c.group.as_ref().map(Group::epoch));
        c.out.push(CallOut::Keys { wait: false, removed: false });
        info!("call {}: starts", c.id.short());
        Ok(c)
    }

    /// Asks to come into a call that is there already. Those inside answer at once. If nothing comes for as long as `wait`,
    /// in milliseconds, nobody is inside any more, and those who ask open the call anew. Most likely `first` lets this device
    /// in, the one who has been inside the longest.
    pub fn join(cx: CallCx, id: Hash, wait: i64, first: Option<Hash>) -> Result<Self> {
        let mut c = Self::with(id, cx.now);
        c.wait = Some(wait);
        info!("call {}: asks to come in", id.short());
        c.ask(cx, None, first)?;
        Ok(c)
    }

    fn again(&self) -> i64 {
        AGAIN.max(2 * self.wait.unwrap_or(0)) + 3 * self.lag()
    }

    /// Says to which devices everything takes longer than usual, because the line there is full, and which are only reached
    /// over a slow one. Nobody is taken out or asked again too soon then, since every change of the keys would fill it even
    /// more.
    pub fn set_late(&mut self, late: HashMap<Hash, i64>, slow: HashSet<Hash>) {
        (self.late, self.slow) = (late, slow);
    }

    /// How much longer something big may take.
    fn patience(&self) -> i64 {
        2 * self.lag() + if self.slow.is_empty() { 0 } else { SLOW }
    }

    /// How much longer everything takes at most.
    fn lag(&self) -> i64 {
        self.late.values().copied().max().unwrap_or(0).min(LATEST)
    }

    fn ask(&mut self, cx: CallCx, into: Option<Hash>, first: Option<Hash>) -> Result<()> {
        let t = Ticket::new(&cx.me.member)?;
        let package = CallMsg::Package(t.package().to_vec());
        let name = package.name();
        self.tickets.push_back((t, cx.now, package.clone()));
        // The others let it in with the first package they had of it, so that one has to stay as long as it asks.
        if self.tickets.len() > (LATE / AGAIN) as usize {
            self.tickets.pop_front();
        }
        if self.asks_since.is_none() {
            (self.asks_since, self.alive) = (Some(cx.now), None);
        }
        let since = self.asks_since.unwrap_or(cx.now);
        let m = CallMsg::Ask { by: cx.me.device, time: cx.now, since, into, package: name, to: first };
        self.promised = None;
        self.question = Some(m.clone());
        self.send(None, m);
        if first.is_some() {
            self.out.push(CallOut::Send(first, package));
        }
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

    /// A link to this device has just begun. After a while without one, both would soon take each other out, so they say at
    /// once that they are still here. Only what comes from them counts as a sign of life, and not the link.
    pub fn linked(&mut self, device: &Hash) {
        if self.order.contains(device) {
            self.fresh.insert(*device);
        }
        self.hurry = true;
        // What was on its way over the link before is lost, and the answer that lets someone in comes only once.
        let has_any = self.where_at.get(device).is_some_and(|e| self.epochs.contains(e));
        if self.order.contains(device) && !has_any {
            self.let_in_again(device);
        }
        self.meet(*device);
    }

    /// Gives the keys once more to someone who was let in and hasn't shown yet that they have them.
    fn let_in_again(&mut self, device: &Hash) {
        let last =
            self.kept.iter().rev().find(|(_, m)| matches!(m, CallMsg::Welcome { to, .. } if to.contains(device)));
        self.out.extend(last.map(|(_, m)| CallOut::Send(Some(*device), m.clone())));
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

    /// Whether someone in the call has said goodbye. The keys change without them in a moment.
    pub fn is_leaving(&self, device: &Hash) -> bool {
        self.gone.contains(device)
    }

    /// Whether a device said goodbye lately and hasn't come back, in the call or not.
    pub fn has_left(&self, device: &Hash) -> bool {
        let here = self.asks.get(device).map(|a| a.time).max(self.said.get(device).copied());
        self.is_leaving(device) || self.left.get(device).is_some_and(|(t, _)| here.is_none_or(|h| h <= *t))
    }

    /// Whether a device was let in just now and doesn't have the keys yet.
    pub fn is_coming(&self, device: &Hash) -> bool {
        self.comes.contains_key(device)
    }

    /// Whether a device has asked to come in and nobody has let it in yet.
    pub fn is_asking(&self, device: &Hash) -> bool {
        self.asks.contains_key(device)
    }

    /// Whether a device is known to have the keys that this one speaks with right now.
    pub fn hears(&self, device: &Hash) -> bool {
        self.group.is_some() && self.waits.as_ref().map_or(&self.have, |w| &w.hear).contains(device)
    }

    /// Whether nothing has come from a device for a few seconds.
    pub fn is_quiet(&self, device: &Hash, now: i64) -> bool {
        self.heard.get(device).is_some_and(|t| now + self.clock.1 - t > QUIET)
    }

    /// The last moment this call knows. If the clock was set back since, the next call goes on from here, or the others
    /// would take its question for one from before this device left.
    pub fn time(&self) -> i64 {
        self.clock.0
    }

    /// The same moment by a clock that never goes back, and never far ahead at once. If it did, everyone else would seem to
    /// have been silent all that time.
    fn steady<'a>(&mut self, cx: CallCx<'a>) -> CallCx<'a> {
        let (last, back) = self.clock;
        let mut back = back + (last - cx.now - back).max(0);
        let leap = cx.now + back - last;
        if leap > ASLEEP && self.group.is_some() {
            self.woke = Some(HashSet::new());
        }
        if leap > LEAP {
            back = last + STEP - cx.now;
        }
        self.clock = (cx.now + back, back);
        CallCx { now: cx.now + back, ..cx }
    }

    /// The key for voice and streams, and this device's own place.
    pub fn media(&self) -> Option<(u32, media::Base)> {
        let g = self.group.as_ref()?;
        Some((g.me(), g.media().ok()?))
    }

    /// Seals something that only those in the call can open. It is open to them as long as the keys stay the same.
    pub fn seal(&self, about: &[u8], plain: &[u8]) -> Option<Vec<u8>> {
        let k = self.group.as_ref()?.secret("warble call note", b"").ok()?;
        Some(seal::seal(&k, about, plain))
    }

    pub fn open(&self, about: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let k = self.group.as_ref()?.secret("warble call note", b"").ok()?;
        seal::open(&k, about, sealed).ok()
    }

    pub fn at(&self, place: u32) -> Option<Hash> {
        self.group.as_ref()?.at(place)
    }

    /// The size and the name of this call, for telling which of two is to go on. The larger one does, then the lower.
    pub fn rank(&self) -> (std::cmp::Reverse<usize>, Hash) {
        (std::cmp::Reverse(self.size() as usize), self.id)
    }

    /// Whether this device has something big about the call that others may ask for.
    pub fn has(&self, name: &Hash) -> bool {
        self.tickets.iter().any(|(.., p)| p.name() == *name) || self.kept.iter().any(|(h, _)| h == name)
    }

    /// Says goodbye. The others change the keys.
    pub fn leave(&mut self, cx: CallCx) {
        let cx = self.steady(cx);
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
        let cx = self.steady(cx);
        match m {
            CallMsg::Has(h, count) => {
                let new = self.group.as_ref().is_some_and(|g| count >= g.count()) && !self.seen.contains(&h);
                if new && self.offered.len() <= 100 {
                    let due = cx.now + MISSING + self.patience();
                    self.offered.entry(h).or_insert((due, vec![])).1.push(*from);
                }
                return Ok(());
            }
            CallMsg::Want(h) => {
                let mine = self.tickets.iter().map(|(.., p)| p).find(|p| p.name() == h);
                let have = mine.or_else(|| self.kept.iter().find(|(k, _)| *k == h).map(|(_, m)| m));
                self.out.extend(have.map(|m| CallOut::Send(Some(*from), m.clone())));
                return Ok(());
            }
            CallMsg::Hand(to, m) => {
                // Nobody hands on what someone hands on, or it might go around in circles.
                if matches!(*m, CallMsg::Commit { .. } | CallMsg::Welcome { .. } | CallMsg::Package(_))
                    && !self.seen.contains(&m.name())
                {
                    let to = to.into_iter().filter(|d| cx.list.device(d).is_some()).collect();
                    self.hand_out(cx.now, to, &m, false);
                    self.receive(cx, from, *m)?;
                }
                return Ok(());
            }
            _ => {}
        }
        if !self.mark(&m) {
            return Ok(());
        }
        // What this device said before it left the last time may come back to it. Someone who came in meanwhile would take
        // that for new.
        if let CallMsg::Ask { by, .. } | CallMsg::Soon { by, .. } | CallMsg::Here { by, .. } | CallMsg::Bye { by, .. } =
            &m
            && *by == cx.me.device
        {
            return Ok(());
        }
        // It goes on whether this device is in or not. At the start of a call hardly anyone is. A package only goes to whoever
        // asks for it.
        if !matches!(m, CallMsg::Package(_)) {
            self.out.push(CallOut::Pass(m.clone()));
        }
        match m {
            CallMsg::Ask { by, time, since, into, package: name, to } => {
                if into.is_some_and(|e| !self.epochs.contains(&e)) {
                    return Ok(());
                }
                let newer = self.asks.get(&by).is_none_or(|a| time > a.time)
                    && self.left.get(&by).is_none_or(|(t, _)| time >= *t);
                if by != cx.me.device && newer && cx.list.device(&by).is_some() {
                    let kept = self.kept.iter().find(|(h, _)| *h == name).map(|(_, m)| m);
                    let package = kept.and_then(|m| if let CallMsg::Package(p) = m { Some(p.clone()) } else { None });
                    // It is on its way here already.
                    let due = (to == Some(cx.me.device)).then(|| cx.now + self.fetches(&by));
                    let new = Ask { time, since, came: cx.now, name, package, from: *from, due };
                    if let Some(card) = cx.list.device(&by) {
                        self.came.insert(by, (card.key.clone(), cx.now));
                    }
                    let a = self.asks.entry(by).or_insert_with(|| new.clone());
                    if a.since == since && new.package.is_none() && (a.package.is_some() || a.due.is_some()) {
                        // The package of the question before does as well, and may be almost here.
                        (a.time, a.came) = (time, cx.now);
                    } else {
                        *a = new;
                    }
                    self.gone.remove(&by);
                    self.heard.insert(by, cx.now);
                    self.fresh.remove(&by);
                    self.due.get_or_insert(cx.now);
                    // They wait a moment for a sign that anyone is in here.
                    if let Some(here) = self.here(cx) {
                        self.send(Some(by), here);
                    }
                }
            }
            CallMsg::Package(p) => {
                let name = CallMsg::Package(p.clone()).name();
                if let Some(a) = self.asks.values_mut().find(|a| a.name == name) {
                    a.package = Some(p);
                }
            }
            CallMsg::Soon { by, count, adds, takes } => {
                let takes = i64::from(takes).min(LONGEST);
                let until = cx.now + ANSWER + self.patience() + takes;
                // The next one for the same change doesn't put it off any further. The change before it may still be on its
                // way, and so may the answer that lets this device in.
                let counts = match &self.group {
                    Some(g) => (1..=3).contains(&count.saturating_sub(g.count())) && self.order.contains(&by),
                    None => cx.list.device(&by).is_some(),
                };
                if counts && self.soon.iter().all(|s| s.count != count) {
                    self.soon.push(Soon { count, at: cx.now, until, takes });
                    if self.soon.len() > 4 {
                        self.soon.remove(0);
                    }
                }
                match &self.group {
                    None if adds.contains(&cx.me.device) && cx.list.device(&by).is_some() => {
                        (self.promised, self.alive) = (Some((until, by)), Some(cx.now));
                        self.with_me = adds;
                    }
                    _ => {}
                }
            }
            CallMsg::Commit { count, order, bytes } => {
                self.on_commit(cx, count, order, &bytes)?;
                self.catch_up(cx)?;
            }
            CallMsg::Welcome { to, order, bytes } => {
                if to.contains(&cx.me.device) {
                    self.on_welcome(cx, order, &bytes);
                    self.catch_up(cx)?;
                }
            }
            CallMsg::Here { by, .. } if cx.list.device(&by).is_none() => {}
            CallMsg::Here { by, time, count, epoch, size } => {
                // It may have come over someone with a slow line, while newer ones came straight. Only a clock that was set
                // back makes a larger step.
                let last = self.said.entry(by).or_insert(time);
                if (1..LATE).contains(&(*last - time)) {
                    return Ok(());
                }
                *last = time;
                // The goodbye was from the time before, and took a longer way.
                if self.left.get(&by).is_some_and(|(t, _)| time > *t) {
                    self.gone.remove(&by);
                }
                // Whoever is further on already has these keys, too.
                let has = self.group.as_ref().is_some_and(|g| count > g.count()) || self.epochs.contains(&epoch);
                if has && self.comes.remove(&by).is_some() {
                    self.out.push(CallOut::There);
                }
                if self.order.contains(&by) {
                    self.heard.insert(by, cx.now);
                    self.fresh.remove(&by);
                    let was = self.where_at.insert(by, epoch);
                    if self.group.as_ref().is_some_and(|g| was == Some(g.epoch()) && epoch != g.epoch()) {
                        self.ahead.insert(by);
                    }
                    // Someone who is further on has these keys too if they were with this device before. Otherwise they
                    // may come from other keys with the same number.
                    let further = |g: &Group| count > g.count() && was == Some(g.epoch());
                    let now = self.group.as_ref().is_some_and(|g| epoch == g.epoch() || further(g));
                    if now && self.have.insert(by) && self.waits.is_none() {
                        self.out.push(CallOut::There);
                    }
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
                    self.has_keys(&by);
                    if let Some(w) = self.woke.as_mut().filter(|_| by != cx.me.device && self.order.contains(&by)) {
                        w.insert(by);
                    }
                    return Ok(());
                }
                // They are in another epoch of the same call. For a moment that is normal, but not for someone who is alone
                // in theirs because the answer to their question took too long.
                let (was, since) = self.apart.entry(by).or_insert((epoch, cx.now));
                if *was != epoch {
                    (*was, *since) = (epoch, cx.now);
                }
                let since = *since;
                // Going over changes the keys for everyone once more. If that is needed again and again, the line is too slow
                // for them to get here in time.
                let often = if cx.now - self.overs.1 < CALM { self.overs.0.min(4) } else { 0 };
                let wait = if self.order.len() > 1 { (2000 + self.patience()) << often } else { 0 };
                // One who was taken out may not know yet, and to them the call is still the larger one.
                let (passed, ahead) = (self.passed.contains(&epoch), self.ahead.contains(&by));
                if passed && !ahead && cx.now - since < LATE {
                    let next = self.kept.iter().rev().find_map(|(h, m)| match m {
                        CallMsg::Commit { count: c, .. } if *c == count + 1 => Some(CallMsg::Has(*h, *c)),
                        _ => None,
                    });
                    if let Some(m) = next.filter(|_| cx.now - since >= wait / 2) {
                        self.out.push(CallOut::Send(Some(by), m));
                    }
                    return Ok(());
                }
                let on_its_way = self.soon.iter().any(|s| s.count <= count && cx.now < s.until);
                let theirs = (std::cmp::Reverse(size), std::cmp::Reverse(count), epoch);
                let mine = (std::cmp::Reverse(self.size()), std::cmp::Reverse(g.count()), g.epoch());
                // Whoever was here and has gone on is right, even if they are fewer. Usually the change is just late.
                let larger = theirs < mine;
                let late = if larger { 0 } else { SILENT };
                if cx.now - since >= wait + late
                    && cx.now > self.stay.max(self.lead)
                    && !on_its_way
                    && (ahead || larger)
                {
                    info!("call {}: goes over to those with keys {count}", self.id.short());
                    self.overs = (often + 1, cx.now);
                    self.apart.clear();
                    self.group = None;
                    self.order = vec![];
                    self.ask(cx, Some(epoch), None)?;
                    self.alive = Some(cx.now);
                    self.out.push(CallOut::Who);
                }
            }
            CallMsg::Bye { by, time } => {
                // It may have come back since, and the goodbye took a longer way.
                let asked = self.asks.get(&by).map(|a| a.time).max(self.asked.get(&by).map(|a| a.0));
                if asked.max(self.said.get(&by).copied()).is_some_and(|t| t > time) {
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
            CallMsg::Has(..) | CallMsg::Want(_) | CallMsg::Hand(..) => {}
        }
        Ok(())
    }

    /// Whoever is in the last epoch can hear what this device says with its keys.
    fn has_keys(&mut self, device: &Hash) {
        self.have.insert(*device);
        if let Some(w) = &mut self.waits {
            w.who.remove(device);
            if w.who.is_empty() {
                self.waits = None;
                self.out.push(CallOut::Speak);
            }
        }
    }

    /// How long it takes at most to get a package from a device.
    fn fetches(&self, from: &Hash) -> i64 {
        MISSING + 2 * self.late.get(from).copied().unwrap_or(0) + if self.slow.contains(from) { SLOW / 2 } else { 0 }
    }

    fn here(&self, cx: CallCx) -> Option<CallMsg> {
        let g = self.group.as_ref()?;
        Some(CallMsg::Here { by: cx.me.device, time: cx.now, count: g.count(), epoch: g.epoch(), size: self.size() })
    }

    /// How many are in here, as far as this device can know. After it slept, those who went on without it don't count, or
    /// all of them would leave their call for the one that it remembers.
    fn size(&self) -> u32 {
        self.woke.as_ref().map_or(self.order.len(), |w| 1 + w.len()) as u32
    }

    /// Takes the changes that came before the one they follow.
    fn catch_up(&mut self, cx: CallCx) -> Result<()> {
        while let Some(g) = &self.group {
            let (was, next) = (g.count(), g.count() + 1);
            let found = self.kept.iter().rev().find_map(|(_, m)| match m {
                CallMsg::Commit { count, order, bytes } if *count == next => Some((order.clone(), bytes.clone())),
                _ => None,
            });
            let Some((order, bytes)) = found else { break };
            self.on_commit(cx, next, order, &bytes)?;
            if self.group.as_ref().is_none_or(|g| g.count() == was) {
                break;
            }
        }
        Ok(())
    }

    fn on_commit(&mut self, cx: CallCx, count: u64, order: Vec<Hash>, bytes: &[u8]) -> Result<()> {
        let Some(g) = &mut self.group else { return Ok(()) };
        let (me, list) = (cx.me.device, cx.list);
        let (known, came) = (&self.known, &self.came);
        let before = |d: &Hash| known.get(d).or_else(|| came.get(d).map(|c| &c.0));
        let keys = |d: &Hash| list.device(d).map(|c| &c.key).or_else(|| before(d)).cloned();
        let is_out = |d: &Hash| list.device(d).is_none();
        let is_strange = |d: &Hash| is_out(d) && !came.contains_key(d);
        if count == g.count() + 1 {
            let state = g.state();
            // Only devices that are in this room, or were a moment ago, come in.
            let Ok(staged) = g.read_commit(bytes, &keys) else { return Ok(()) };
            let c = &staged.change;
            let refused = c.fingerprint.is_some() || c.adds.iter().any(is_strange);
            if refused || is_out(&c.by) && !self.last_word.insert(c.by) {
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
                return self.ask(cx, None, None);
            }
            let (by, adds) = (c.by, c.adds.clone());
            g.apply(staged)?;
            self.note(cx, state, by, count);
            self.now_in(cx, order, true, &adds);
            self.has_keys(&by);
            // They all wait for this device before they speak with the new keys.
            self.beat = cx.now - BEAT;
            return Ok(());
        }
        // Someone changed the keys at the same moment as someone else. Everyone takes the change of whoever came first.
        let Some(i) = self.before.iter().position(|b| b.count == count) else { return Ok(()) };
        let b = &self.before[i];
        let Ok(mut g) = Group::load(&self.id.0, b.state.clone()) else { return Ok(()) };
        let Ok(staged) = g.read_commit(bytes, &keys) else { return Ok(()) };
        let c = &staged.change;
        if c.fingerprint.is_some() || c.removes.contains(&me) || c.adds.iter().any(is_strange) || is_out(&c.by) {
            return Ok(());
        }
        if !is_before(&b.order, &c.by, &b.by) && !is_out(&b.by) {
            // The others are about to come over, so this device doesn't go to them.
            self.stay = cx.now + UNDO;
            return Ok(());
        }
        let (by, adds, asks) = (c.by, c.adds.clone(), b.asks.clone());
        g.apply(staged)?;
        self.before.truncate(i + 1);
        self.before[i].by = by;
        self.group = Some(g);
        // Whoever came in with the other change still has to.
        for (d, a) in asks {
            self.asks.entry(d).or_insert(a);
        }
        self.now_in(cx, order, true, &adds);
        self.has_keys(&by);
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
        // Someone who came in together with this device may be out of the room already.
        let (list, came) = (cx.list, &self.came);
        let keys = |d: &Hash| list.device(d).map(|c| &c.key).or_else(|| came.get(d).map(|c| &c.0)).cloned();
        let joined = self.tickets.iter().rev().find_map(|(t, at, _)| {
            let check = |_: &[Hash], print: Option<Hash>| match print {
                None => Ok(()),
                Some(_) => Err(warble_crypto::Error::Refused("this is not a call")),
            };
            Some((Group::join(&self.id.0, t.clone(), bytes, &keys, check).ok()?, *at))
        });
        let Some((g, asked)) = joined else { return };
        let Some(by) = g.let_in() else { return };
        // If two opened the call anew at once, the larger one goes on. Everyone has to choose in the same way, or some end up
        // with someone who has gone over to the other one.
        let size = |g: &Group| std::cmp::Reverse(g.members().len());
        let rank = |g: &Group| (size(g), std::cmp::Reverse(g.count()), g.epoch());
        // Two may have let it in at the same moment, or the same one did it again after going back.
        if let (Some(old), Some((was, then))) = (&self.group, &self.by) {
            let later = g.count() > old.count() && (asked > *then || by == *was);
            let first = if self.order.first() == order.first() {
                is_before(&self.order, &by, was)
            } else {
                rank(&g) < rank(old)
            };
            if !later && !first {
                return;
            }
        } else if let Some(old) = self.group.as_ref().filter(|_| !self.anew)
            && rank(old) < rank(&g)
        {
            // It had opened the call by itself, because it heard from nobody.
            return;
        }
        self.group = Some(g);
        self.by = Some((by, asked));
        self.before.clear();
        self.now_in(cx, order.clone(), false, &order);
        // They may have heard the same question once more since, and don't have to answer that.
        self.beat = cx.now - BEAT;
    }

    /// The keys changed: notes who is in it now. If this device was in it before, `on` is true. The change let in `adds`.
    fn now_in(&mut self, cx: CallCx, order: Vec<Hash>, on: bool, adds: &[Hash]) {
        let Some(g) = &self.group else { return };
        (self.asks_since, self.question, self.anew) = (None, None, false);
        (self.promised, self.woke) = (None, None);
        let count = g.count();
        let takes = self.soon.iter().find(|s| s.count == count).map_or(0, |s| s.takes);
        self.soon.retain(|s| s.count > count);
        let inside: Vec<Hash> = g.members().iter().map(|(_, d)| *d).collect();
        // The order is only a matter of whose turn it is, so what the group itself says about who is in it counts.
        let mut new: Vec<Hash> = order.into_iter().filter(|d| inside.contains(d)).collect();
        new.dedup();
        new.extend(inside.iter().filter(|d| !new.contains(d)).copied().collect::<Vec<_>>());
        let by = if on { self.before.back().map(|b| b.by) } else { self.by.map(|(by, _)| by) };
        for d in &new {
            // Someone who gave their keys up asks again, though they are still in here. A change that was on its way before
            // that is no answer.
            if adds.contains(d)
                && let Some(a) = self.asks.remove(d)
            {
                self.asked.insert(*d, (a.time, cx.now + takes, by));
            }
            // While this device was outside, it didn't note who was still there. Nobody counts as silent for that.
            if !self.order.contains(d) || !self.heard.contains_key(d) {
                self.heard.insert(*d, cx.now);
            }
        }
        self.known.retain(|d, _| new.contains(d));
        self.known.extend(new.iter().filter_map(|d| Some((*d, cx.list.device(d)?.key.clone()))));
        self.last_word.retain(|d| new.contains(d));
        self.heard.retain(|d, _| new.contains(d));
        self.fresh.retain(|d| new.contains(d));
        self.gone.retain(|d| new.contains(d));
        self.asked.retain(|d, _| new.contains(d));
        self.apart.clear();
        self.where_at.retain(|d, _| new.contains(d));
        self.ahead.retain(|d| on && new.contains(d) && self.where_at.get(d) != Some(&g.epoch()));
        if !on {
            self.passed.clear();
        }
        self.passed.push_front(g.epoch());
        self.passed.truncate(32);
        // Some don't have the new keys yet. Until they do, everyone speaks with the ones before.
        let gone = || self.order.iter().filter(|d| !new.contains(d));
        let (out, removed) = (gone().next().is_some(), gone().any(|d| cx.list.device(d).is_none()));
        let stayed = self.order.iter().filter(|d| **d != cx.me.device && new.contains(d));
        let behind: HashSet<Hash> = stayed.filter(|d| self.where_at.get(d) != Some(&g.epoch())).copied().collect();
        let long = match (out, self.slow.is_empty()) {
            (false, _) => SPEAK + takes,
            (true, true) => SPEAK_OUT,
            (true, false) => SPEAK_OUT_SLOW,
        };
        let (end, mut hear) = match self.waits.take() {
            Some(w) => (w.end, w.hear),
            None => (cx.now + SPEAK_ALL, std::mem::take(&mut self.have)),
        };
        hear.retain(|d| new.contains(d));
        // Whoever let this device in has what they gave it.
        let by = self.by.map(|(by, _)| by).filter(|_| !on);
        let has = |d: &&Hash| self.where_at.get(*d) == Some(&g.epoch()) || by == Some(**d);
        self.have = new.iter().filter(has).copied().collect();
        let until = end.min(cx.now + long);
        let wait = on && !behind.is_empty();
        self.waits = wait.then(|| Waits { who: behind, until, end: if out { until } else { end }, hear });
        // Those who were in here before get it as usual.
        let with_me = std::mem::take(&mut self.with_me);
        let late = cx.now + takes + ANSWER + self.patience();
        for d in new.iter().filter(|d| **d != cx.me.device) {
            if if on { !self.order.contains(d) } else { with_me.contains(d) } {
                self.comes.insert(*d, late);
            }
        }
        self.comes.retain(|d, _| new.contains(d));
        self.epochs.push_front(g.epoch());
        self.epochs.truncate(8);
        self.due = None;
        info!("call {}: keys {} with {} inside", self.id.short(), g.count(), new.len());
        if new != self.order {
            self.order = new;
            self.out.push(CallOut::Who);
        }
        self.out.push(CallOut::Keys { wait, removed });
    }

    pub fn tick(&mut self, cx: CallCx) -> Result<()> {
        let cx = self.steady(cx);
        self.tickets.retain(|(_, t, _)| cx.now - t < LATE);
        self.came.retain(|_, (_, t)| cx.now - *t < SILENT);
        let (lag, patience) = (self.lag(), self.patience());
        // As long as nobody else has the keys from here, it can still go back for those that someone else made meanwhile.
        let alone = self.order.iter().all(|d| *d == cx.me.device || !self.have.contains(d));
        let last = self.group.as_ref().map(Group::count).filter(|_| alone);
        self.before.retain(|b| cx.now - b.at < if last == Some(b.count) { LATE } else { UNDO + patience });
        self.ask_for_missing(cx.now);
        if self.waits.take_if(|w| w.until <= cx.now).is_some() {
            self.out.push(CallOut::Speak);
        }
        let n = self.comes.len();
        self.comes.retain(|_, t| *t > cx.now);
        if self.comes.len() != n {
            self.out.push(CallOut::There);
        }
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
                None => self.asks_since.is_some_and(|t| cx.now - t > self.wait.unwrap_or(LEFT) + 2 * lag + turn),
                Some(t) => cx.now - t > LEFT.max(self.wait.unwrap_or(0)) + 2 * lag + turn,
            };
            if self.promised.take_if(|(_, by)| cx.list.device(by).is_none()).is_some() {
                // Whoever was about to let this device in was removed from the room, so someone else has to.
                return self.ask(cx, None, None);
            }
            let promised = self.promised.is_some_and(|(t, _)| cx.now < t);
            if !promised && (empty || self.asks_since.is_some_and(|t| cx.now - t > SILENT + patience + lag)) {
                let who = if empty { "nobody is inside" } else { "nobody lets this device in" };
                info!("call {}: {who}, so it is opened anew. {} more ask", self.id.short(), self.asks.len());
                self.group = Some(Group::create(&cx.me.member, &self.id.0, None)?);
                self.by = None;
                // What someone promised was about the keys before.
                self.soon.clear();
                self.now_in(cx, vec![cx.me.device], false, &[]);
                // Those who ask hear of it at once.
                self.beat = cx.now - BEAT;
                return Ok(());
            }
            if !promised && self.tickets.back().is_none_or(|(_, t, _)| cx.now - t > self.again()) {
                self.ask(cx, None, None)?;
            }
            return Ok(());
        }
        if cx.now - self.beat >= if self.hurry { SOONER } else { BEAT } {
            (self.beat, self.hurry) = (cx.now, false);
            if let Some(m) = self.here(cx) {
                self.send(None, m);
            }
        }
        let me = cx.me.device;
        let dead = |d: &Hash| {
            let late = self.late.get(d).copied().unwrap_or(0).min(LATEST);
            // Someone who was just let in says nothing until they have the answer.
            let came_in = self.asked.get(d).map(|a| a.1);
            let long = SILENT + 3 * late + if self.fresh.contains(d) { FRESH } else { 0 };
            let silent = self.heard.get(d).is_some_and(|t| cx.now - came_in.max(Some(*t)).unwrap_or(*t) > long);
            *d != me && (self.gone.contains(d) || silent || cx.list.device(d).is_none())
        };
        let remove: Vec<Hash> = self.order.iter().filter(|d| dead(d)).copied().collect();
        self.asks.retain(|d, a| cx.list.device(d).is_some() && cx.now - a.came < LATE);
        // Whoever asks again right after they came in may just not have had the answer yet. As long as they ask for the same
        // reason, they can use it whenever it comes.
        let again = |d: &Hash, a: &Ask| {
            let Some((time, came_in, by)) = self.asked.get(d).filter(|_| self.order.contains(d)) else { return false };
            // An answer from someone who was removed from the room since is worth nothing to those who don't have it yet.
            if by.is_some_and(|by| cx.list.device(&by).is_none()) {
                return false;
            }
            let slow = if self.slow.contains(d) { SLOW } else { 0 };
            let late = 3 * self.late.get(d).copied().unwrap_or(0).min(LATEST);
            a.since <= *time && cx.now < came_in + ANSWER + late + slow
                || a.time - time < SILENT && cx.now - a.came < 2000
        };
        if remove.is_empty() && self.asks.iter().all(|(d, a)| again(d, a)) {
            self.due = None;
            return Ok(());
        }
        let since = *self.due.get_or_insert(cx.now);
        // The one who came first does it, then the next. Whoever asks has no keys, so it is never theirs.
        let asks = |d: &Hash| self.asks.get(d).is_some_and(|a| !again(d, a));
        let mut can = self.order.iter().filter(|d| !remove.contains(d) && !asks(d));
        let turn = can.position(|d| *d == me).unwrap_or(0) as i64;
        let count = self.group.as_ref().map_or(0, Group::count);
        // Anyone in the room can say that a change is on its way, so that puts off a removal from the room by a moment only,
        // or the end of a goodbye. Until then, that device could still listen.
        let must = remove.iter().any(|d| cx.list.device(d).is_none() || self.is_leaving(d));
        let others_turn = self.soon.iter().filter(|s| s.count == count + 1).any(|s| {
            let short = if self.slow.is_empty() { TURN } else { SLOW + 2 * s.takes.min(SLOW) };
            cx.now < if must { s.until.min(s.at + short) } else { s.until }
        });
        if others_turn || cx.now < self.busy || cx.now < since + turn * (TURN + patience) {
            return Ok(());
        }
        // It is this device's turn, so it gets what it takes to let them in.
        let wait: Vec<Hash> =
            self.asks.iter().filter(|(d, a)| a.package.is_none() && !again(d, a)).map(|(d, _)| *d).collect();
        let mut missing = false;
        for d in wait {
            let takes = self.fetches(&d);
            let Some(a) = self.asks.get_mut(&d) else { continue };
            missing |= a.due.is_none_or(|t| cx.now < t);
            if a.due.is_none_or(|t| cx.now >= t + AGAIN) {
                a.due = Some(cx.now + takes);
                self.out.push(CallOut::Send(Some(a.from), CallMsg::Want(a.name)));
            }
        }
        // Several often come at the same moment, and one change does for all of them.
        let gather = if self.slow.is_empty() { 50 } else { 300 };
        let ready = !remove.is_empty() || self.asks.values().any(|a| a.package.is_some());
        if missing || !ready || cx.now < since + gather + turn * (TURN + patience) {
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

    /// How many times in a row something big has to go over a slow line until all of these have it.
    fn takes(&self, to: &[Hash]) -> i64 {
        let slow = to.iter().filter(|d| self.slow.contains(*d)).count();
        i64::from((slow + 1).next_power_of_two().ilog2())
    }

    /// Gives something big to a few devices. Those behind a slow line help, so that nobody has to send it to all of them:
    /// everyone who has it gives it to half of those that are left. If this device has something else to send, the first one
    /// takes care of `all` the others.
    fn hand_out(&mut self, now: i64, to: Vec<Hash>, m: &CallMsg, all: bool) {
        let (mut slow, rest): (Vec<_>, Vec<_>) = to.into_iter().partition(|d| self.slow.contains(d));
        // Whoever hasn't been heard from lately may be gone, and wouldn't hand it on.
        slow.sort_by_key(|d| {
            let late = self.late.get(d).copied().unwrap_or(0).min(LATEST);
            self.heard.get(d).is_none_or(|t| now - t > 2 * BEAT + 2 * late)
        });
        if !rest.is_empty() {
            self.out.push(CallOut::Share(rest, m.clone()));
        }
        while !slow.is_empty() {
            let d = slow.remove(0);
            let theirs = slow.split_off(if all { 0 } else { slow.len() / 2 });
            let m = if theirs.is_empty() { m.clone() } else { CallMsg::Hand(theirs, Box::new(m.clone())) };
            self.out.push(CallOut::Send(Some(d), m));
        }
    }

    fn change(&mut self, cx: CallCx, mut remove: Vec<Hash>) -> Result<()> {
        let list = cx.list;
        let keys = |d: &Hash| -> Option<Public> { list.device(d).map(|c| c.key.clone()) };
        let Some(state) = self.group.as_ref().map(Group::state) else { return Ok(()) };
        self.note(cx, state, cx.me.device, 0);
        let mut add = vec![];
        let (ready, asks) = std::mem::take(&mut self.asks).into_iter().partition(|(_, a)| a.package.is_some());
        self.asks = asks;
        for (d, Ask { package, time, .. }) in <HashMap<Hash, Ask> as IntoIterator>::into_iter(ready) {
            let Some(p) = package else { continue };
            self.asked.insert(d, (time, cx.now, Some(cx.me.device)));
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
        // Whoever is taken out has to miss a new secret. Without that, it stays as small as it can be, because everyone in the
        // call waits for it.
        let made = if remove.is_empty() {
            g.let_more_in(&cx.me.member, &packages)?
        } else {
            g.change(&cx.me.member, &packages, &remove, None)?
        };
        g.keep()?;
        let count = g.count();
        if let Some(b) = self.before.back_mut() {
            b.count = count;
        }
        let mut order: Vec<Hash> = self.order.iter().filter(|d| !remove.contains(d)).copied().collect();
        // Whoever is let in needs the welcome only, which has everything in it.
        let inside: Vec<Hash> = order.iter().filter(|d| **d != cx.me.device).copied().collect();
        let adds: Vec<Hash> = add.iter().map(|(d, _)| *d).collect();
        order.extend(&adds);
        let size = |b: Option<&Vec<u8>>| b.map_or(0, |b| b.len() as i64);
        let takes = self.takes(&inside) * size(Some(&made.commit)) + self.takes(&adds) * size(made.welcome.as_ref());
        let takes = (takes / PACE).min(LONGEST);
        self.busy = cx.now + takes.min(SLOW);
        // The others are about to follow, so this device doesn't go over to where they still are. If it is alone now, nobody
        // follows.
        let lead = cx.now + UNDO + self.patience() + 2 * takes;
        self.lead = if order.len() > 1 { self.lead.max(lead) } else { i64::MIN };
        for d in &adds {
            if let Some((_, until, _)) = self.asked.get_mut(d) {
                *until += takes;
            }
        }
        // Someone who goes right after they came in may not have passed the answer on to those who came with them.
        let left = self.kept.iter().rev().find_map(|(_, m)| match m {
            CallMsg::Welcome { to, .. } if to.iter().any(|d| remove.contains(d)) => {
                let to = to.iter().filter(|d| self.comes.contains_key(*d) && !remove.contains(d));
                Some((to.copied().collect(), m.clone()))
            }
            _ => None,
        });
        if let Some((to, m)) = left {
            self.hand_out(cx.now, to, &m, false);
        }
        self.send(None, CallMsg::Soon { by: cx.me.device, count, adds: adds.clone(), takes: takes as u32 });
        self.soon.push(Soon { count, at: cx.now, until: cx.now, takes });
        let commit = CallMsg::Commit { count, order: order.clone(), bytes: made.commit };
        self.mark(&commit);
        self.hand_out(cx.now, inside, &commit, made.welcome.is_some());
        if let Some(bytes) = made.welcome {
            let welcome = CallMsg::Welcome { to: adds.clone(), order: order.clone(), bytes };
            self.mark(&welcome);
            self.hand_out(cx.now, adds.clone(), &welcome, false);
        }
        for d in &remove {
            self.heard.remove(d);
            self.fresh.remove(d);
            self.gone.remove(d);
        }
        self.now_in(cx, order, true, &adds);
        Ok(())
    }
}

/// Whether `a` came into the call before `b`.
fn is_before(order: &[Hash], a: &Hash, b: &Hash) -> bool {
    let place = |d: &Hash| order.iter().position(|o| o == d).unwrap_or(usize::MAX);
    place(a) < place(b)
}
