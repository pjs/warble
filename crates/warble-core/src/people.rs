// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who is who, who is around, and what time it is for everyone.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;
use warble_crypto::codes::safety_number;
use warble_crypto::{Hash, pack, seal, unpack_open};
use warble_net::Here;
use warble_sync::log::{Moment, Profile};
use warble_sync::members::{Act, Did, Icon, Kind, List, Role};
use warble_sync::room::{AHEAD, Room};
use warble_sync::store::{Op, Store};

use crate::Res;
use crate::account;
use crate::api::{BotView, Command, DeviceView, Event, MeView, PersonView, Reach, Safe};
use crate::chat::lines;
use crate::media::PACKING;
use crate::node::{Node, Place, clock, cx};
use crate::own::{CODE_SAVED, ReadMark, STATUS, read_name};
use crate::papers::{VERSION, Version};
use crate::wire::{Aside, Beat, InVoice, Signal, Wire};

/// In milliseconds.
const DAY: i64 = 86_400_000;
/// After this many seconds with a link, a room has told everything that is new.
const SETTLED: u32 = 15;

/// Someone counts as online for this long after the last sign of them.
const AROUND: Duration = Duration::from_secs(70);
/// A link that breaks is usually back within this long. Whoever isn't, and isn't heard of by another way, is gone.
const MISSED: Duration = Duration::from_secs(15);
/// A clock that is off by less than this wasn't set, but only ran a little slower or faster.
const MOVED: i64 = 2000;
pub const BEAT: Duration = Duration::from_secs(30);

/// What this device knows of another one since it started.
#[derive(Default)]
pub struct Heard {
    /// The last sign of it.
    pub last: Option<Instant>,
    /// It said goodbye.
    pub bye: bool,
    pub here: Here,
    /// Others have come straight to it.
    pub open: bool,
    /// How far its clock is from this one's.
    pub clock: Option<i64>,
    /// The link is new, so every room starts over with it.
    pub again: bool,
    /// The link ended without a goodbye.
    pub lost: Option<Instant>,
    pub status: String,
    pub score: u32,
    pub version: Version,
    /// How it wants to hear what people are called.
    pub names: AsksForNames,
}

/// Whether a device asks for the names that it lacks. Older versions don't.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum AsksForNames {
    /// It hasn't said anything on this link yet.
    #[default]
    Unsure,
    Yes,
    No,
}

/// How long to wait before this person's other devices hear how far they have read: while one of them is there, for the
/// next time after that, and while none is.
const MARK_SOON: Duration = Duration::from_secs(1);
const MARK_AGAIN: Duration = Duration::from_secs(5);
const MARK_LATER: Duration = Duration::from_secs(60);

/// How many old notes are put aside at once.
const OUTDATE: usize = 500;

const TO_MARK: &str = "to mark ";

/// Where it is kept how far this person has read, until their other devices hear of it.
pub fn to_mark(room: &Hash) -> String {
    format!("{TO_MARK}{}", room.hex())
}

impl Node {
    pub fn on_heard(&mut self, d: &Hash) {
        let h = self.heard.entry(*d).or_default();
        (h.last, h.bye, h.again, h.lost) = (Some(Instant::now()), false, true, None);
        h.names = AsksForNames::Unsure;
    }

    // ---- beats ----

    /// Tells every room that this device is here, and what it does.
    pub fn beat(&mut self) {
        self.beat_due = Some(Instant::now() + BEAT);
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            self.beat_in(&id, false);
            self.tell_far(&id);
        }
    }

    /// Tells one room. One that is signed says for certain who it is from, but it is a lot of work for everyone.
    pub fn beat_in(&mut self, room: &Hash, signed: bool) {
        self.calls.told = self.host_score();
        self.tell_title(room);
        let beat = Beat {
            time: clock(),
            // A bot that is off stays linked, but it is there for nobody except its owner.
            bye: self.is_asleep(),
            status: self.status().map(|(t, _)| t).unwrap_or_default(),
            voice: self.my_voice(room).map(InVoice::for_all),
            open: self.ladder.open,
            relays: self.relay_specs(),
            host: self.hosting(room),
            score: self.calls.told,
            version: VERSION,
            notice: self.papers.notice(),
        };
        if beat.voice.as_ref().is_some_and(|v| v.shows.is_some()) {
            self.signal(room, &Signal::Packing(PACKING), signed);
        }
        self.signal(room, &Signal::Beat(beat), signed);
    }

    /// Whoever has just come into a room learns at once that this device is in voice there, or calls them.
    pub fn beat_for_new(&mut self, room: &Hash) {
        if self.calls.is_in(room) {
            let soon = Instant::now() + Duration::from_millis(300);
            self.beat_due = Some(self.beat_due.map_or(soon, |t| t.min(soon)));
        }
    }

    pub fn beat_soon(&mut self) {
        self.beat_due = Some(Instant::now());
    }

    pub fn on_beat(&mut self, room: &Hash, from: Hash, mut b: Beat, signed: bool) -> Res {
        b.voice.iter_mut().for_each(InVoice::tidy);
        // Beats may take different ways, and one that was overtaken says what is no longer so. How long that can take has
        // a limit, because their clock may have been set back. A signature counts in any case, because the time in a beat
        // without one can be made up by any member.
        let late =
            |(o, t): &(Beat, Instant)| (1..10_000).contains(&o.time.saturating_sub(b.time)) && t.elapsed() < AROUND;
        if !signed && self.places.get(room).and_then(|p| p.beats.get(&from)).is_some_and(late) {
            return Ok(());
        }
        let who = self.known.get(&from).map(|k| k.person);
        let now = clock();
        let h = self.heard.entry(from).or_default();
        let was = (h.bye, h.status.clone());
        h.last = Some(Instant::now());
        h.bye = b.bye;
        h.status.clone_from(&b.status);
        h.open = b.open;
        h.score = b.score;
        h.version = b.version;
        h.clock = Some(b.time.saturating_sub(now));
        if !b.relays.is_empty() {
            self.net.hint(&from, Here { direct: vec![], relays: b.relays.clone() });
        }
        let changed = was != (h.bye, h.status.clone());
        self.look_at_papers(&from, b.version, b.notice);
        if let Some(p) = self.places.get_mut(room) {
            let old = p.beats.insert(from, (b.clone(), Instant::now()));
            if old.is_none_or(|(o, _)| o.voice != b.voice || o.host != b.host) || b.bye {
                self.dirty.rooms.insert(*room);
                self.on_voice_beat(room, from, &b)?;
            }
        }
        if let Some(w) = who
            && (changed || self.sent_people.get(&w).is_some_and(|v| !v.online))
        {
            self.dirty.people.insert(w);
        }
        Ok(())
    }

    pub fn people_tick(&mut self) -> Res {
        self.note_machine();
        // Whoever hasn't been heard from drops off.
        let gone: Vec<Hash> =
            self.sent_people.iter().filter(|(w, v)| v.online != self.is_online(w)).map(|(w, _)| *w).collect();
        self.dirty.people.extend(gone);
        self.dirty.me |= self.own_near() != self.sent_near;
        // It may be over by now.
        if self.status().map(|s| s.0).unwrap_or_default() != self.status_told {
            self.show_status();
        }
        self.check_clock();
        // A minute without a sign from a device takes it out of voice, too. But when this device's own line is gone, they
        // are all still there as far as it knows.
        let call = self.calls.room();
        let cut: Vec<Hash> = call.iter().flat_map(|r| self.cut_from(r)).map(|(d, _)| d).collect();
        for (id, p) in &mut self.places {
            let n = p.beats.len();
            p.beats.retain(|d, (_, t)| t.elapsed() < AROUND || call == Some(*id) && cut.contains(d));
            // Whoever seems to be in voice may turn out to be gone without a word from anyone.
            if p.beats.len() != n || p.beats.values().any(|(b, _)| b.voice.is_some()) {
                self.dirty.rooms.insert(*id);
            }
            p.far.retain(|_, (_, t)| t.elapsed() < AROUND);
            p.packing.retain(|d, (_, t)| p.beats.contains_key(d) || t.elapsed() < AROUND);
        }
        // A name that was only given at a door is said in the room as well. Right after the start is too early: if the
        // files here are an old copy, the others have to say so before anything new is written.
        let mut settled = vec![];
        for (id, p) in &mut self.places {
            if p.linked < SETTLED && p.room.is_in() && p.room.has_links() {
                p.linked += 1;
                settled.extend((p.linked == SETTLED).then_some(*id));
            }
        }
        for id in settled {
            if id == self.account.own {
                self.share_old()?;
            }
            self.spread_profile(Some(&id))?;
        }
        Ok(())
    }

    pub fn is_near(&self, d: &Hash) -> bool {
        let h = self.heard.get(d);
        !h.is_some_and(|h| h.bye)
            && (self.net.link(d).is_some()
                || h.is_some_and(|h| {
                    let broke = h.lost.filter(|t| h.last.is_none_or(|l| l < *t));
                    let around = |l: Instant| broke.map_or(l.elapsed() < AROUND, |t| t.elapsed() < MISSED);
                    h.last.is_some_and(around)
                }))
    }

    pub fn is_online(&self, who: &Hash) -> bool {
        *who == self.me.id || self.known.iter().any(|(d, k)| k.person == *who && self.is_near(d))
    }

    // ---- the clock ----

    /// How many milliseconds ago something was written. The clock of whoever wrote it may be off, and once their device
    /// was heard from, it is known by how much.
    pub fn age(&self, op: &Op) -> i64 {
        let off = self.heard.get(&op.link.by).and_then(|h| h.clock);
        off.map_or(self.now, |off| clock() + off) - op.link.said()
    }

    /// Looks whether this computer's clock was set to another time since the last look.
    pub fn look_at_clock(&mut self) -> Res {
        let c = clock();
        let (was, since) = std::mem::replace(&mut self.clock_was, (c, Instant::now()));
        let by = c - was - i64::try_from(since.elapsed().as_millis()).unwrap_or(0);
        if by.abs() > MOVED {
            self.clock_fits = false;
            // What is known of the friends' clocks is how far they are from this one. A computer that was asleep looks
            // the same as one whose clock was set ahead, so then they have to be heard from again.
            self.heard.values_mut().for_each(|h| h.clock = h.clock.filter(|_| by < 0).map(|c| c - by));
            if by < 0 {
                // It was ahead until now, and what made up for that would put it as far behind.
                self.check_clock();
            }
        }
        let was = std::mem::replace(&mut self.now, c + self.shift);
        let ahead = self.now - was - i64::try_from(since.elapsed().as_millis()).unwrap_or(0);
        if ahead > MOVED && self.store.undo_kept(ahead, self.now)? {
            self.dirty.chats.extend(self.places.keys());
        }
        if self.now < was - MOVED {
            self.next_show = None;
            self.dirty.chats.extend(self.places.keys());
            self.store.keep_shown(was, self.now)?;
            for id in self.places.keys().copied().collect::<Vec<_>>() {
                self.wake(&id)?;
                let p = self.places.get_mut(&id).expect("it was there a moment ago");
                p.room.clock_went_back(cx!(self))?;
            }
        }
        Ok(())
    }

    /// Compares this PC's clock with the friends', one of each person.
    fn check_clock(&mut self) {
        let mut each: HashMap<Hash, i64> = HashMap::new();
        for (d, h) in &self.heard {
            if let (Some(c), Some(k)) = (h.clock, self.known.get(d))
                && k.person != self.me.id
                && h.last.is_some_and(|t| t.elapsed() < AROUND)
            {
                each.insert(k.person, c);
            }
        }
        let mut all: Vec<i64> = each.into_values().collect();
        all.sort_unstable();
        let fits = all.iter().filter(|c| c.abs() <= DAY).count() * 2 > all.len();
        if fits != self.clock_fits && !all.is_empty() {
            self.clock_fits = fits;
            // What was written while it was far ahead says now that nobody sees it yet.
            let ahead = self.places.iter().filter(|(_, p)| p.room.newest().ms - AHEAD > self.now);
            self.dirty.chats.extend(ahead.map(|(id, _)| *id));
        }
        if all.len() < 3 {
            // Too few to say whose clock is wrong. But a message from more than a day ahead isn't shown to anyone yet, and one
            // from the past goes to where nobody looks.
            let (low, high) = (all.first().copied().unwrap_or(0), all.last().copied().unwrap_or(0));
            let ms = if high < -DAY { -high } else { (-low).min(0) };
            return self.tell_clock(ms.abs() > DAY, ms, false);
        }
        let mid = all[all.len() / 2];
        let trust = self.store.get::<bool>("trust friends").ok().flatten();
        // A whole day is never put right without asking.
        self.tell_clock(mid.abs() > DAY && trust != Some(true), -mid, true);
        if mid.abs() > DAY {
            self.shift = if trust == Some(true) { mid } else { 0 };
        } else {
            self.shift = if mid.abs() > 30_000 { mid } else { 0 };
        }
    }

    fn tell_clock(&mut self, off: bool, ms: i64, sure: bool) {
        let now = off.then_some(sure);
        if self.clock_told != now {
            self.clock_told = now;
            self.tell(Event::ClockOff { ms: if off { ms } else { 0 }, sure });
        }
    }

    // ---- names and pictures ----

    /// What someone is called, in a room or everywhere.
    pub fn profile(&self, who: &Hash, room: Option<&Hash>) -> Option<Profile> {
        if let Some(p) = room.and_then(|r| self.places.get(r)).and_then(|p| p.room.profile(who)) {
            return Some(p);
        }
        if *who == self.me.id {
            let m = self.mine();
            return Some(Profile { name: m.name, face: m.face, nick: false });
        }
        let known = self.places.values().find_map(|p| p.room.own_profile(who));
        let known = known.cloned().or_else(|| self.doors.names.get(who).cloned()).or_else(|| self.bot_profile(who));
        // Someone who just reset their identity is called what they were called before, until they say otherwise.
        known.or_else(|| {
            let was = |p: &Place| p.room.list().resets.iter().find(|(_, new)| *new == who).map(|(old, _)| *old);
            self.profile(&self.places.values().find_map(was)?, None)
        })
    }

    pub fn name_of(&self, who: &Hash) -> String {
        self.profile(who, None)
            .map(|p| clean(&p.name, 32))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Someone".into())
    }

    pub fn everyone(&self) -> BTreeSet<Hash> {
        let mut out: BTreeSet<Hash> = self.known.values().map(|k| k.person).collect();
        for p in self.places.values() {
            let l = p.room.list();
            out.extend(l.members.keys().chain(l.waiting.keys()).chain(l.gone.keys()));
        }
        out.extend(self.doors.asking.keys());
        out.insert(self.me.id);
        out
    }

    pub fn is_blocked(&self, who: &Hash) -> bool {
        let owner = self.places.values().find_map(|p| p.room.list().members.get(who)?.bot.as_ref().map(|b| b.owner));
        self.has_blocked(who) || owner.is_some_and(|o| self.has_blocked(&o))
    }

    /// When someone was last here, by this device's clock.
    pub fn last_seen(&self, who: &Hash) -> i64 {
        self.store.get(&format!("seen {}", who.hex())).ok().flatten().unwrap_or(0)
    }

    /// Who someone is by now, if they go on with a new identity.
    fn now_is(&self, who: &Hash) -> Option<Hash> {
        self.places.values().map(|p| p.room.list().now(who)).find(|n| n != who)
    }

    /// The identities that someone had before this one.
    pub fn was(&self, who: &Hash) -> BTreeSet<Hash> {
        let lists = self.places.values().map(|p| p.room.list());
        lists.flat_map(|l| l.resets.keys().filter(|old| l.now(old) == *who)).copied().collect()
    }

    pub fn person_view(&self, who: &Hash) -> PersonView {
        let p = self.profile(who, None);
        let mut v = PersonView {
            id: *who,
            name: p.as_ref().map(|p| clean(&p.name, 32)).unwrap_or_default(),
            face: p.map_or(Icon::Letter, |p| p.face),
            online: self.is_online(who),
            seen: self.last_seen(who),
            status: String::new(),
            reach: Reach::Not,
            verified: self.keeps.get::<bool>(&format!("verified/{}", who.hex())) == Some(true),
            fresh: false,
            blocked: self.is_blocked(who),
            renewed: self.is_blocked(who) && self.now_is(who).is_some_and(|n| self.is_blocked(&n)),
            hush: self.is_hushed(who),
            volume: self.store.get(&format!("volume {}", who.hex())).ok().flatten().unwrap_or(100),
            stream: self.store.get(&format!("stream {}", who.hex())).ok().flatten(),
            asked: self.doors.asking.contains_key(who),
            bot: None,
        };
        if *who == self.me.id {
            v.status = self.status().map(|(t, _)| t).unwrap_or_default();
        }
        for (d, _) in self.known.iter().filter(|(_, k)| k.person == *who) {
            if let Some(l) = self.net.link(d) {
                let ms = (l.rtt().as_millis() as u32).max(1);
                if !l.is_silent() {
                    v.reach = Reach::Linked(l.way(), ms);
                } else if v.reach == Reach::Not {
                    v.reach = Reach::Lost;
                }
            } else if matches!(v.reach, Reach::Not | Reach::Lost) && v.online {
                let broke = silent || self.heard.get(d).is_some_and(|h| h.lost.is_some());
                let lost = if broke { Reach::Lost } else { Reach::Not };
                v.reach = self.via(d).map_or(lost, |(who, ms)| Reach::Via(who, ms));
            }
            if self.is_near(d)
                && let Some(h) = self.heard.get(d)
                && !h.status.is_empty()
            {
                v.status = clean(&h.status, 60);
            }
        }
        for p in self.places.values() {
            let l = p.room.list();
            let Some(m) = l.members.get(who) else { continue };
            if let Some(b) = &m.bot {
                v.bot = Some(self.bot_view(who, b.owner));
            }
        }
        if !v.verified {
            // The mark for someone whose name looks like another's stays until they are verified, or until you say that it
            // is fine. That only goes for the names they had then.
            let fine: Vec<String> = self.keeps.get(&format!("same/{}", who.hex())).unwrap_or_default();
            v.fresh = self.same_names(who).iter().any(|n| !fine.contains(n));
        }
        if v.bot.is_none() && self.bot_profile(who).is_some() {
            v.bot = Some(self.bot_view(who, self.me.id));
        }
        // What a bot wrote stays, also when it has left.
        if v.bot.is_none()
            && let Some(owner) = self.places.values().find_map(|p| p.room.members().bot_of(who))
        {
            v.bot = Some(self.bot_view(who, *owner));
        }
        v
    }

    fn bot_view(&self, who: &Hash, owner: Hash) -> BotView {
        let commands: Vec<Command> =
            self.store.get(&format!("commands {}", who.hex())).ok().flatten().unwrap_or_default();
        let about: String = self.store.get(&format!("about {}", who.hex())).ok().flatten().unwrap_or_default();
        let quiet = self.chosen("quiet", who);
        BotView { owner, keeps: commands.is_empty() && about.is_empty(), about, commands, quiet }
    }

    /// What this person says about themselves, and until when.
    pub fn status(&self) -> Option<(String, Option<i64>)> {
        let old = || self.store.get(STATUS).ok().flatten();
        let all = if self.keeps.was_set(STATUS) { self.keeps.get(STATUS) } else { old() };
        all.filter(|(_, until): &(String, Option<i64>)| until.is_none_or(|t| t > clock()))
    }

    /// What someone chose about another person, such as not to hear them.
    pub fn chosen(&self, what: &str, who: &Hash) -> bool {
        let name = format!("{what}/{}", who.hex());
        if self.keeps.was_set(&name) {
            return self.keeps.has(&name);
        }
        self.store.get(&format!("{what} {}", who.hex())).ok().flatten().unwrap_or(false)
    }

    pub fn choose(&mut self, what: &str, who: &Hash, yes: bool) -> Res {
        let name = format!("{what}/{}", who.hex());
        self.store.unset(&format!("{what} {}", who.hex()))?;
        self.keep(&name, yes.then_some(&true))?;
        self.after_keep(&name, crate::away::Says { by: self.me.device, place: None })
    }

    /// Earlier versions kept some things only on the device where they were set. The others have them from there now,
    /// unless they know of something newer. They have had the time to say so by then.
    fn share_old(&mut self) -> Res {
        if let Some(old) = self.store.get::<(String, Option<i64>)>(STATUS)? {
            if !self.keeps.was_set(STATUS) && old.1.is_none_or(|t| t > clock()) {
                self.keep(STATUS, Some(&old))?;
            }
            self.store.unset(STATUS)?;
        }
        for what in ["hush", "quiet"] {
            for (name, yes) in self.store.all::<bool>(&format!("{what} "))? {
                let new = name.replacen(' ', "/", 1);
                if yes && !self.keeps.was_set(&new) {
                    self.keep(&new, Some(&true))?;
                }
                self.store.unset(&name)?;
            }
        }
        Ok(())
    }

    pub fn show_status(&mut self) {
        self.status_told = self.status().map(|s| s.0).unwrap_or_default();
        self.dirty.me = true;
        self.dirty.people.insert(self.me.id);
        self.beat_soon();
    }

    pub fn set_status(&mut self, text: String, until: Option<i64>) -> Res {
        let text = clean(&text, 60);
        let new = (!text.is_empty()).then_some((text, until));
        self.store.unset(STATUS)?;
        self.keep(STATUS, new.as_ref())?;
        self.show_status();
        Ok(())
    }

    pub fn me_view(&self) -> MeView {
        let m = self.mine();
        let own = self.list(&self.account.own);
        let cards =
            own.as_ref().and_then(|l| l.members.get(&self.me.id)).map(|m| m.devices.clone()).unwrap_or_default();
        // After a recovery the rooms still know devices that aren't in the group of one's own any more.
        let mut cards = cards;
        for p in self.places.values() {
            if let Some(m) = p.room.list().members.get(&self.me.id) {
                cards.extend(m.devices.iter().map(|(d, c)| (*d, c.clone())));
            }
        }
        let near = self.own_near();
        let devices = cards.iter().map(|(d, c)| {
            let here = (*d == self.me.device).then(|| (self.machine.name.clone(), self.machine.system.clone()));
            let (name, system) = here.or_else(|| self.machine_of(d)).unwrap_or_default();
            DeviceView {
                id: *d,
                name: clean(&name, 60),
                system: clean(&system, 60),
                online: near.contains(d) || *d == self.me.device,
                seen: if near.contains(d) || *d == self.me.device {
                    clock()
                } else {
                    self.device_seen(d).unwrap_or(c.made)
                },
                made: c.made,
                here: *d == self.me.device,
            }
        });
        let status = self.status();
        MeView {
            id: self.me.id,
            device: self.me.device,
            name: m.name,
            face: m.face,
            until: status.as_ref().and_then(|s| s.1),
            status: status.map(|s| s.0).unwrap_or_default(),
            safe: if self.account.bot.is_some() { Safe::Open } else { self.kept.safe() },
            code_saved: self.is_code_saved(),
            devices: devices.collect(),
            holds: self.keeps.get("holds"),
            bot: self.account.bot,
        }
    }

    /// Whether this person has their recovery code on paper. The device that made it notes that for the others.
    pub fn is_code_saved(&self) -> bool {
        self.account.bot.is_some() || self.kept.safe() != Safe::Unsaved && self.keeps.get(CODE_SAVED).unwrap_or(false)
    }

    /// Which other devices of this person are there right now.
    pub fn own_near(&self) -> BTreeSet<Hash> {
        let own = self.known.iter().filter(|(d, k)| k.person == self.me.id && **d != self.me.device);
        own.map(|(d, _)| *d).filter(|d| self.is_near(d)).collect()
    }

    fn device_seen(&self, d: &Hash) -> Option<i64> {
        self.store.get(&format!("device {}", d.hex())).ok().flatten()
    }

    pub fn safety_number(&self, who: &Hash) {
        let number = safety_number(&self.me.id, who);
        self.tell(Event::SafetyNumber { who: *who, number });
    }

    // ---- what a changed member list means ----

    /// Says hello in a room this device has just come into.
    pub fn greet(&mut self, id: &Hash) -> Res {
        let Some(p) = self.places.get_mut(id) else { return Ok(()) };
        if p.greeted || !p.room.is_in() {
            return Ok(());
        }
        p.greeted = true;
        self.beat_soon();
        self.spread_profile(Some(id))?;
        self.share_spares(id)
    }

    pub fn on_list(&mut self, id: &Hash) -> Res {
        if self.moved_on || self.heed_removals(id)? {
            return Ok(());
        }
        if *id == self.account.own {
            self.after_own_list()?;
        } else {
            self.sort_found()?;
        }
        let Some(p) = self.places.get_mut(id) else { return Ok(()) };
        let early = std::mem::take(&mut p.early);
        if !early.is_empty() {
            self.take_names(id, early, None)?;
        }
        self.look_at_offered_names(id);
        self.friends_changed(id);
        let Some(p) = self.places.get_mut(id) else { return Ok(()) };
        // This person's devices are shown from all rooms together.
        self.dirty.me = true;
        let list = p.room.list().clone();
        let from = std::mem::replace(&mut p.events, list.events.len()).min(list.events.len());
        let direct = p.is_direct();
        // Whoever did something, or whoever changed the list before, may have a clock that is ahead. The chat says when it
        // came here.
        let far = |e: &&warble_sync::members::Event| e.said.max(e.time) > self.now;
        let early: Vec<_> = list.events[from..].iter().filter(far).map(|e| (e.id, self.now)).collect();
        if !early.is_empty() {
            let mut all: Vec<(Hash, i64)> = self.store.get(&lines(id))?.unwrap_or_default();
            all.extend(early.into_iter().filter(|(e, _)| !all.iter().any(|(a, _)| a == e)).collect::<Vec<_>>());
            self.store.set(&lines(id), &all)?;
        }
        for e in &list.events[from..] {
            match &e.did {
                // A reset counts everywhere this person is known, so it is passed on.
                Did::Reset { old, new } => self.pass_reset_on(id, old, new)?,
                Did::Removed { who, .. } => self.after_removal(id, who)?,
                Did::Unlocked { who, .. } if *who == self.me.id => {
                    self.wake(id)?;
                    let cx = cx!(self);
                    self.places.get_mut(id).expect("it was here a moment ago").room.look_back(cx)?;
                }
                Did::DeviceGone { who, .. } if *who == self.me.id && *id == self.account.own => {
                    self.ring_is_due()?;
                }
                Did::DeviceAdded { .. } if direct => self.dirty.requests = true,
                _ => {}
            }
        }
        if list.events[from..].iter().any(|e| {
            matches!(
                e.did,
                Did::Joined { .. }
                    | Did::Left { .. }
                    | Did::Removed { .. }
                    | Did::DeviceGone { .. }
                    | Did::Reset { .. }
            )
        }) {
            let p = self.places.get_mut(id).expect("it was here a moment ago");
            let next = p.next_spares();
            p.spares_due.get_or_insert(next);
        }
        self.dirty.doors = true;
        self.note_names(id)?;
        if self.calls.room() == Some(*id) {
            // Whoever is out now gets no more voices, even before the room has new keys.
            self.set_routes();
        }
        self.after_list_for_bots(id)?;
        if self.is_retired(id) {
            self.needs_new_key()?;
        }
        Ok(())
    }

    fn pass_reset_on(&mut self, from: &Hash, old: &Hash, new: &Hash) -> Res {
        self.treat_alike(old, new)?;
        if self.places[from].is_direct() && *old != self.me.id {
            // The chat with them goes on, and so does what was being written there.
            if let Some((_, text, re)) = self.drafts()?.into_iter().find(|(c, ..)| c == old) {
                self.set_draft(new, &text, re.as_ref())?;
                self.set_draft(old, "", None)?;
            }
            self.tell(Event::Renewed { old: *old, new: *new });
            self.dirty.chats.insert(*from);
        }
        let Some(change) = self.places[from].room.members().reset_of(old).cloned() else { return Ok(()) };
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            let l = self.places[&id].room.list();
            if id != *from && l.members.contains_key(old) && !l.resets.contains_key(old) {
                let _ = self.act(&id, change.clone());
            }
        }
        // They have to be checked again, because someone else may be behind it.
        self.keep::<bool>(&format!("verified/{}", old.hex()), None)
    }

    /// Someone with a new recovery code is still the same person, so whatever was set for them goes on. What was set for
    /// the new one since then stays.
    fn treat_alike(&mut self, old: &Hash, new: &Hash) -> Res {
        let block = |w: &Hash| format!("block/{}", w.hex());
        if self.keeps.get(&block(old)) == Some(true) && !self.keeps.was_set(&block(new)) {
            self.keep(&block(new), Some(&true))?;
        }
        let name = |what: &str, w: &Hash| format!("{what} {}", w.hex());
        if let Some(percent) = self.store.get::<u32>(&name("volume", old))?
            && self.store.get::<u32>(&name("volume", new))?.is_none()
        {
            self.store.set(&name("volume", new), &percent)?;
            self.hub.volume(new, percent);
        }
        if let Some(percent) = self.store.get::<u32>(&name("stream", old))?
            && self.store.get::<u32>(&name("stream", new))?.is_none()
        {
            self.store.set(&name("stream", new), &percent)?;
        }
        if let Some(yes) = self.store.get::<bool>(&name("hush", old))?
            && self.store.get::<bool>(&name("hush", new))?.is_none()
        {
            self.store.set(&name("hush", new), &yes)?;
            self.hub.hush(new, yes || self.is_blocked(new));
        }
        self.dirty.people.insert(*new);
        Ok(())
    }

    /// Tells one device something in a room. Where there is no link to it, others pass it on and can't read it.
    pub fn aside(&mut self, room: &Hash, to: &Hash, a: Aside) {
        if self.net.link(to).is_some() {
            return self.send(to, &Wire::Aside(*room, a));
        }
        let Some(card) = self.places.get(room).and_then(|p| p.room.list().device(to).cloned()) else { return };
        let about = [room.0.as_slice(), &self.me.device.0].concat();
        if let Ok(sealed) = seal::seal_to(&card.inbox, &about, &pack(&a)) {
            self.signal(room, &Signal::Aside { to: *to, sealed }, true);
        }
    }

    pub fn on_aside(&mut self, room: &Hash, from: &Hash, a: Aside) {
        match a {
            Aside::Typing { command, param, text } => {
                let bot = self.me.id;
                self.on_typing(room, from, &bot, command, param, text);
            }
            Aside::Suggest { command, param, text, options } => {
                if let Some(bot) = self.known.get(from).map(|k| k.person) {
                    self.tell(Event::Bots(crate::bots::Tell::Suggest { bot, command, param, text, options }));
                }
            }
        }
    }

    pub fn on_signal(&mut self, room: &Hash, from: Hash, s: Signal, signed: bool) -> Res {
        let Some(who) = self.known.get(&from).map(|k| k.person) else { return Ok(()) };
        match s {
            Signal::Beat(b) => {
                // A device in voice says so with its name on it. Later updates only repeat it.
                self.on_beat(room, from, b, signed)
            }
            Signal::Commands { about, list } if signed => self.on_commands(&who, about, list),
            Signal::Move { who: whom, side } if signed => self.on_moved(room, &who, &whom, side),
            Signal::RenameSide { side, name } if signed => self.on_renamed(room, &who, &side, &name, false),
            Signal::Decline { call } if signed => self.on_declined(room, &call),
            Signal::Typing { bot, command, param, text } => {
                self.on_typing(room, &from, &bot, command, param, text);
                Ok(())
            }
            Signal::Suggest { to, command, param, text, options } if signed && to == self.me.id => {
                self.tell(Event::Bots(crate::bots::Tell::Suggest { bot: who, command, param, text, options }));
                Ok(())
            }
            Signal::Title { call, sealed } => {
                self.on_title(room, &from, &call, sealed);
                Ok(())
            }
            Signal::Aside { to, sealed } if to == self.me.device => {
                let about = [room.0.as_slice(), &from.0].concat();
                let open = account::inbox(&self.account.device).open(&about, &sealed);
                if let Some(a) = open.ok().and_then(|b| unpack_open::<Aside>(&b).ok()) {
                    self.on_aside(room, &from, a);
                }
                Ok(())
            }
            Signal::Far(all) => {
                self.on_far(room, from, all);
                Ok(())
            }
            Signal::Packing(n) => {
                if let Some(p) = self.places.get_mut(room)
                    && p.packing.insert(from, (n, Instant::now())).is_none_or(|(was, _)| was != n)
                {
                    self.dirty.rooms.insert(*room);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The role of a person in a room, unless they are a bot, which never runs anything.
    pub fn runs(&self, room: &Hash, who: &Hash) -> bool {
        let Some(l) = self.list(room) else { return false };
        l.members.get(who).is_some_and(|m| m.role >= Role::Admin && m.bot.is_none())
    }

    // ---- direct messages ----

    /// The chat with someone, which is made if there is none.
    pub fn direct(&mut self, who: &Hash) -> Res<Hash> {
        if let Some(id) = self.directs(who).first() {
            return Ok(*id);
        }
        let person = self.places.values().find_map(|p| p.room.members().person(who).cloned());
        let person = person.ok_or("you share no room with them")?;
        let r = Room::create(cx!(self), Kind::Direct(Box::new((*person).clone())))?;
        let id = self.add_place(r);
        for c in self.own_cards() {
            let _ = self.act(&id, Act::Device(Box::new(c)));
        }
        self.keep_dm(who)?;
        self.spread_profile(Some(&id))?;
        self.tell_holder_to(&id)?;
        Ok(id)
    }

    pub fn own_cards(&self) -> Vec<warble_sync::cards::Signed<warble_sync::cards::DeviceCard>> {
        let Some(p) = self.places.get(&self.account.own) else { return vec![] };
        let l = p.room.list();
        let Some(m) = l.members.get(&self.me.id) else { return vec![] };
        m.devices.keys().filter_map(|d| p.room.members().card(d).cloned()).collect()
    }

    pub fn keep_dm(&mut self, who: &Hash) -> Res {
        self.keep(&format!("dm/{}", who.hex()), Some(&true))
    }

    /// How far this person has read in a room, here or on another device.
    pub fn read_to(&self, room: &Hash) -> Option<Moment> {
        let told = self.keeps.get(&format!("read/{}", room.hex()));
        told.max(self.to_mark.get(room).map(|(at, _)| *at))
    }

    /// Everything that is in a room now has been read. What is `done` with it is on the disk together with that, or
    /// neither is.
    ///
    /// The other devices of this person hear of it with a note that stays for good, so there is one for a while of reading
    /// and not one for each message.
    pub fn read_mark<T>(&mut self, room: &Hash, done: impl FnOnce(&Store) -> warble_sync::store::Result<T>) -> Res<T> {
        let at: Moment = self.places.get(room).map(|p| p.room.newest()).unwrap_or_default();
        let new = self.read_to(room).is_none_or(|m| m < at);
        let out = self.store.together(|| {
            let out = done(&self.store)?;
            if new {
                self.store.set(&to_mark(room), &at)?;
            }
            Ok::<_, warble_sync::store::StoreError>(out)
        })?;
        if new {
            let now = Instant::now();
            let due = if self.own_near().is_empty() {
                now + MARK_LATER
            } else {
                // The first one right away, because they still show it as new.
                (now + MARK_SOON).max(self.marked.map_or(now, |t| t + MARK_AGAIN))
            };
            let m = self.to_mark.entry(*room).or_insert((at, due));
            *m = (at, m.1.min(due));
        }
        Ok(out)
    }

    /// What this person had read before Warble ended without telling their other devices.
    pub fn load_marks(&mut self) -> Res {
        for (name, at) in self.store.all::<Moment>(TO_MARK)? {
            if let Some(room) = crate::own::hash(&name[TO_MARK.len()..]) {
                self.to_mark.insert(room, (at, Instant::now()));
            }
        }
        Ok(())
    }

    /// Tells this person's other devices how far they have read in some of the rooms.
    pub fn tell_marks(&mut self, of: impl Fn(&Hash) -> bool) {
        for room in self.to_mark.keys().filter(|r| of(r)).copied().collect::<Vec<_>>() {
            let Some((at, _)) = self.to_mark.get(&room).copied() else { continue };
            let there = self.places.contains_key(&room);
            match if there { self.read_until(&room, at) } else { Ok(()) } {
                Ok(()) => {
                    self.to_mark.remove(&room);
                    self.marked = Some(Instant::now());
                    if let Err(e) = self.store.unset(&to_mark(&room)) {
                        tracing::debug!("a note of what was read stays: {e}");
                    }
                }
                Err(e) => {
                    tracing::debug!("the other devices don't hear yet what was read: {e}");
                    self.to_mark.insert(room, (at, Instant::now() + MARK_LATER));
                }
            }
        }
    }

    pub fn marks_tick(&mut self) {
        let now = Instant::now();
        let due: Vec<Hash> = self.to_mark.iter().filter(|(_, (_, t))| *t <= now).map(|(r, _)| *r).collect();
        if !due.is_empty() {
            self.tell_marks(|r| due.contains(r));
        }
        if !self.outdated.is_empty()
            && let Some(p) = self.places.get(&self.account.own)
        {
            // There can be thousands from older versions. A few at a time, nobody notices.
            let some: Vec<Hash> = self.outdated.drain(..self.outdated.len().min(OUTDATE)).collect();
            if let Err(e) = self.store.outdate(p.room.n, &some) {
                tracing::debug!("old notes are read again at the next start: {e}");
                self.outdated.clear();
            }
        }
    }

    /// The same, with what their other devices weren't told yet.
    pub fn mark(&self, room: &Hash) -> Option<ReadMark> {
        let here = self.to_mark.get(room).map(|(m, _)| m.clone());
        [self.keeps.mark(room), here].into_iter().flatten().reduce(|a, b| a.with(&b))
    }

    /// Everything that shows in a room at this moment.
    fn all_of(&self, room: &Hash) -> Res<ReadMark> {
        let Some(p) = self.places.get(room) else { return Ok(ReadMark::default()) };
        let mut ends: BTreeMap<Hash, u64> = p.room.ends().map(|(d, end)| (*d, end + 1)).collect();
        // What came faster than anyone types doesn't show yet.
        for (d, first) in self.store.first_waiting(p.room.n, self.now)? {
            ends.entry(d).and_modify(|e| *e = first.min(*e));
        }
        let ends = ends.iter().map(|(d, n)| (ReadMark::short(d), *n)).collect();
        Ok(ReadMark { at: p.room.newest(), ends: Some(ends) })
    }

    /// What was seen in a room, here or on another device: each chain up to the first message that is still new.
    pub fn seen_of(&self, room: &Hash) -> Res<ReadMark> {
        let mut mark = self.all_of(room)?;
        if let (Some(p), Some(ends)) = (self.places.get(room), &mut mark.ends) {
            for o in self.store.all_unseen(p.room.n)? {
                ends.entry(ReadMark::short(&o.link.by)).and_modify(|e| *e = o.link.place.min(*e));
            }
        }
        Ok(mark)
    }

    /// Everything that is in a room now has been read. What is `done` with it is on the disk together with that, or
    /// neither is.
    ///
    /// The other devices of this person hear of it with a note that stays for good, so there is one for a while of reading
    /// and not one for each message. It says what was here at this moment, because something that nobody has seen may have
    /// come by the time they are told.
    pub fn read_mark<T>(&mut self, room: &Hash, done: impl FnOnce(&Store) -> warble_sync::store::Result<T>) -> Res<T> {
        let all = self.all_of(room)?;
        // One that came late has an earlier date than what was read before it, so the date alone doesn't tell.
        let new = self.mark(room).is_none_or(|m| m.clone().with(&all) != m);
        let waits = self.to_mark.get(room).map(|(m, _)| m.clone());
        let mark = waits.map_or(all.clone(), |m| m.with(&all));
        let out = self.store.together(|| {
            let out = done(&self.store)?;
            if new {
                self.store.set(&to_mark(room), &mark)?;
            }
            Ok::<_, warble_sync::store::StoreError>(out)
        })?;
        if new {
            let now = Instant::now();
            let due = if self.own_near().is_empty() {
                now + MARK_LATER
            } else {
                // The first one right away, because they still show it as new.
                (now + MARK_SOON).max(self.marked.map_or(now, |t| t + MARK_AGAIN))
            };
            let due = self.to_mark.get(room).map_or(due, |(_, t)| due.min(*t));
            self.to_mark.insert(*room, (mark, due));
        }
        Ok(out)
    }

    /// What this person had read before Warble ended without telling their other devices.
    pub fn load_marks(&mut self) -> Res {
        for (name, mark) in self.store.all::<ReadMark>(TO_MARK)? {
            if let Some(room) = crate::own::hash(&name[TO_MARK.len()..]) {
                self.to_mark.insert(room, (mark, Instant::now()));
            }
        }
        Ok(())
    }

    /// Tells this person's other devices how far they have read in some of the rooms.
    pub fn tell_marks(&mut self, of: impl Fn(&Hash) -> bool) {
        for room in self.to_mark.keys().filter(|r| of(r)).copied().collect::<Vec<_>>() {
            let Some((mark, _)) = self.to_mark.get(&room).cloned() else { continue };
            let there = self.places.contains_key(&room);
            match if there { self.add_mark(&room, &mark) } else { Ok(()) } {
                Ok(()) => {
                    self.to_mark.remove(&room);
                    self.marked = Some(Instant::now());
                    if let Err(e) = self.store.unset(&to_mark(&room)) {
                        tracing::debug!("a note of what was read stays: {e}");
                    }
                }
                Err(e) => {
                    tracing::debug!("the other devices don't hear yet what was read: {e}");
                    self.to_mark.insert(room, (mark, Instant::now() + MARK_LATER));
                }
            }
        }
    }

    pub fn marks_tick(&mut self) {
        let now = Instant::now();
        let due: Vec<Hash> = self.to_mark.iter().filter(|(_, (_, t))| *t <= now).map(|(r, _)| *r).collect();
        if !due.is_empty() {
            self.tell_marks(|r| due.contains(r));
        }
        if !self.outdated.is_empty()
            && let Some(p) = self.places.get(&self.account.own)
        {
            // There can be thousands from older versions. A few at a time, nobody notices.
            let some: Vec<Hash> = self.outdated.drain(..self.outdated.len().min(OUTDATE)).collect();
            if let Err(e) = self.store.outdate(p.room.n, &some) {
                tracing::debug!("old notes are read again at the next start: {e}");
                self.outdated.clear();
            }
        }
    }

    /// A single message has been read.
    pub fn read_one(&mut self, room: &Hash, l: &Link) -> Res {
        let ends = BTreeMap::from([(ReadMark::short(&l.by), l.place + 1)]);
        self.add_mark(room, &ReadMark { at: l.at, ends: Some(ends) })
    }

    fn add_mark(&mut self, room: &Hash, mark: &ReadMark) -> Res {
        let new = self.keeps.mark(room).map_or_else(|| mark.clone(), |old| old.with(mark));
        self.keep_packed(&read_name(room), Some(new.pack()))
    }
}

/// A name without characters that hide or turn it around, cut to a sane length. Nothing is left of one that looks empty.
pub fn clean(s: &str, most: usize) -> String {
    let ok = |c: &char| {
        let hidden = matches!(*c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}');
        !c.is_control() && !hidden
    };
    // A letter has a few marks in any language. A tower of them would cover the lines above and below. Accents are on a
    // letter three times at most, and some scripts need more marks, but hardly ever the same one again. What joins or
    // varies characters can't be seen, so it starts no new letter.
    let (mut accents, mut marks, mut same) = (0, 0, ('\0', 0));
    let few = |c: &char| {
        let unseen = matches!(*c, '\u{180b}'..='\u{180d}' | '\u{180f}' | '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}');
        if unseen {
            return true;
        }
        if !is_combining_mark(*c) {
            (accents, marks, same) = (0, 0, ('\0', 0));
            return true;
        }
        let accent = matches!(*c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}');
        accents += usize::from(accent);
        marks += 1;
        same = (*c, if same.0 == *c { same.1 + 1 } else { 1 });
        accents <= 3 && marks <= 8 && same.1 <= 3
    };
    let name = s.trim().chars().filter(ok).filter(few).take(most).collect::<String>().trim().to_owned();
    if crate::is_blank(&name) { String::new() } else { name }
}

/// What a room is called here. An admin's device picked its name, so it may hide something, or show nothing at all.
pub fn room_name(l: &List) -> String {
    let name = clean(&l.settings.name, 48);
    if name.is_empty() && !l.is_direct() { "Room".into() } else { name }
}

/// What names are sorted by: `guest 2` comes before `Guest 10`.
pub fn by_name(s: &str) -> Vec<(bool, usize, String)> {
    let mut parts: Vec<(bool, usize, String)> = vec![];
    for c in s.to_lowercase().chars() {
        let text = !c.is_ascii_digit();
        match parts.last_mut() {
            Some(p) if p.0 == text => p.2.push(c),
            _ => parts.push((text, 0, c.into())),
        }
    }
    // The longer number is the larger one.
    for p in parts.iter_mut().filter(|p| !p.0) {
        p.2 = p.2.trim_start_matches('0').into();
        p.1 = p.2.len();
    }
    parts
}

/// A name as someone reads it at a glance: `Аlice` with a Cyrillic А, `A1ice`, `𝐀𝐥𝐢𝐜𝐞`, `Ａｌｉｃｅ` and `ALICE ` all look like
/// `alice`.
pub fn plain(s: &str) -> String {
    let like = |c: char| match c {
        'а' | 'α' | 'ɑ' | 'ᴀ' | '@' | '4' => 'a',
        'в' | 'β' | 'ʙ' | '8' => 'b',
        'с' | 'ϲ' | 'ᴄ' => 'c',
        'ԁ' | 'ᴅ' | 'đ' => 'd',
        'е' | 'ε' | 'ᴇ' | '3' => 'e',
        'ɡ' | 'ɢ' => 'g',
        'һ' | 'н' | 'ʜ' | 'հ' => 'h',
        'і' | 'ι' | 'ı' | 'ɪ' | 'ӏ' | '1' | '|' | '!' | 'l' | 'ʟ' | 'ł' => 'i',
        'ј' | 'ᴊ' => 'j',
        'к' | 'κ' | 'ᴋ' => 'k',
        'м' | 'μ' | 'ᴍ' => 'm',
        'ո' | 'ɴ' => 'n',
        'о' | 'ο' | 'օ' | 'ᴏ' | '0' | 'ø' => 'o',
        'р' | 'ρ' | 'ᴘ' => 'p',
        'ʀ' => 'r',
        'ѕ' | 'ꜱ' | '5' | '$' | 'ß' => 's',
        'т' | 'τ' | 'ᴛ' | '7' => 't',
        'υ' | 'ս' | 'ᴜ' => 'u',
        'ν' | 'ᴠ' => 'v',
        'ԝ' | 'ᴡ' => 'w',
        'х' | 'χ' => 'x',
        'у' | 'γ' | 'ʏ' => 'y',
        'ᴢ' => 'z',
        c => c,
    };
    // Four Greek capitals look like other letters than their small ones do. White letters in black circles and squares are
    // the only ones that Unicode doesn't take for the plain letter.
    let bare = |c: char| match u32::from(c) {
        n @ (0x1f150..=0x1f169 | 0x1f170..=0x1f189) => char::from(b'a' + ((n - 0x1f150) % 32) as u8),
        _ => match c {
            'Η' => 'h',
            'Ν' => 'n',
            'Υ' => 'y',
            'Ζ' => 'z',
            c => c,
        },
    };
    // Accents go. Marks of other scripts change what a name says, so they are put back together with their letters.
    let text: String = clean(s, 64).nfkd().filter(|c| !matches!(c, '\u{300}'..='\u{36f}')).nfc().map(bare).collect();
    text.to_lowercase().chars().filter(|c| c.is_alphanumeric() || "@|!$".contains(*c)).map(like).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_in_names_count() {
        let mut names = ["Guest 14", "guest 2", "Zoe", "Guest 1", "guest", "7up", "Guest 02b", "Guest 13", "Ana 3"];
        names.sort_by_key(|n| by_name(n));
        assert_eq!(names, ["7up", "Ana 3", "guest", "Guest 1", "guest 2", "Guest 02b", "Guest 13", "Guest 14", "Zoe"]);
    }

    #[test]
    fn a_room_always_has_a_name() {
        let mut l = List::default();
        l.kind = Some(Kind::Room);
        for (from, to) in [("Den", "Den"), ("\u{3164}", "Room"), ("\u{200b}\u{200d}", "Room"), ("\u{202e}neD", "neD")] {
            l.settings.name = from.into();
            assert_eq!(room_name(&l), to);
        }
    }

    #[test]
    fn names_that_look_alike() {
        assert_eq!(plain("Alice"), plain("Аlice"));
        assert_eq!(plain("Alice"), plain("AL1CE "));
        for same in
            ["Ａｌｉｃｅ", "𝐀𝐥𝐢𝐜𝐞", "𝓐𝓵𝓲𝓬𝓮", "Ⓐⓛⓘⓒⓔ", "🅐🅛🅘🅒🅔", "🅰🅻🅸🅲🅴", "ᴀʟɪᴄᴇ", "Àlïçé", "A\u{332}lice", "Aӏıсе"]
        {
            assert_eq!(plain("Alice"), plain(same), "{same}");
        }
        // Greek capitals, and then Armenian letters.
        for (name, same) in
            [("Nina", "Νina"), ("Henry", "Ηenry"), ("Zoe", "Ζoe"), ("Yara", "Υara"), ("Bob", "Bօb"), ("Hugo", "հugօ")]
        {
            assert_eq!(plain(name), plain(same), "{same}");
        }
        assert_ne!(plain("Alice"), plain("Alicia"));
        assert_ne!(plain("カ"), plain("ガ"));
        assert_ne!(plain("山田"), plain("山本"));
        assert_eq!(clean("Bob\u{202e}\u{200b}", 32), "Bob");
        assert_eq!(clean("👩\u{200d}🚀 Judy", 32), "👩\u{200d}🚀 Judy");
        let tower = format!("Z{}oe", "\u{301}".repeat(20));
        assert_eq!(clean(&tower, 32), "Z\u{301}\u{301}\u{301}oe");
        for unseen in ["\u{200c}", "\u{200d}", "\u{fe0f}"] {
            let tower = clean(&format!("Z{}oe", format!("\u{301}\u{301}\u{301}{unseen}").repeat(6)), 64);
            assert_eq!(tower.matches('\u{301}').count(), 3, "{unseen:?}");
        }
        assert_eq!(clean(&format!("ท{}", "\u{e49}".repeat(20)), 32), "ท\u{e49}\u{e49}\u{e49}");
        assert_eq!(clean(&format!("ท{}", "\u{e49}\u{e48}".repeat(10)), 32).chars().count(), 9);
        for whole in ["Vi\u{323}\u{302}t", "ที่นี่", "हिन्दी", "שָׁלוֹם", "မြွှေ", "ကြောင်", "བསྒྲུབས", "❤\u{fe0f}\u{200d}🔥"]
        {
            assert_eq!(clean(whole, 32), whole);
        }
        for empty in ["\u{3164}", "\u{2800}\u{2800}", "\u{115f}", "\u{ffa0} ", "\u{200d}"] {
            assert_eq!(clean(empty, 32), "");
        }
    }
}
