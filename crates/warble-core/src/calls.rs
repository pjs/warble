// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who is in voice, in which side room, and which way each voice goes.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use warble_crypto::{Hash, pack};
use warble_sync::call::{Call, CallCx, CallMsg, CallOut};
use warble_sync::log::What;

use crate::Res;
use crate::api::{Event, Showing, Talker};
use crate::media::{Fan, Path, Route, tag};
use crate::node::{Node, clock};
use crate::people::clean;
use crate::wire::{Beat, InVoice, Signal, Wire};

/// How long it rings.
const RING: Duration = Duration::from_secs(30);
/// With more people than this, one member sends everything to everyone.
const MESH: usize = 10;
/// Someone who only looks at a beat once in a while counts as gone after this long.
const STALE: Duration = Duration::from_secs(65);

struct Mine {
    room: Hash,
    call: Call,
    side: String,
    since: i64,
    began: i64,
    /// This device started the call, so it writes down how it went.
    first: bool,
    /// Someone else has been in it.
    met: bool,
    watching: bool,
}

#[derive(Default)]
pub struct Calls {
    mine: Option<Mine>,
    pub mute: bool,
    pub deaf: bool,
    hears: bool,
    shows: Option<Showing>,
    watches: BTreeMap<Hash, u8>,
    /// The room that has to hear at once what changed.
    pub news: Option<Hash>,
    /// Who is ringing, in which chat, since when.
    rings: HashMap<Hash, (Hash, Instant)>,
    /// Calls that this person turned down or let ring.
    refused: HashSet<Hash>,
    seen: VecDeque<Hash>,
    /// The large call that this device passes on for the others.
    host: Option<Hash>,
    beats: u32,
}

impl Calls {
    pub fn is_in(&self, room: &Hash) -> bool {
        self.mine.as_ref().is_some_and(|m| m.room == *room)
    }

    pub fn room(&self) -> Option<Hash> {
        self.mine.as_ref().map(|m| m.room)
    }

    pub fn rings_in(&self, chat: &Hash) -> bool {
        self.rings.contains_key(chat)
    }

    /// Whoever was removed from the room is out of its call, too. The call's own keys change with the member list.
    pub fn drop_people(&mut self, _: &Hash, who: &[Hash]) {
        self.watches.retain(|w, _| !who.contains(w));
    }
}

macro_rules! call_cx {
    ($n:expr, $list:expr) => {
        CallCx { me: &$n.me, list: &$list, now: clock() }
    };
}

impl Node {
    // ---- coming and going ----

    pub fn join_voice(&mut self, chat: &Hash, side: String) -> Res {
        self.enter_voice(chat, side, false)
    }

    fn enter_voice(&mut self, chat: &Hash, side: String, watching: bool) -> Res {
        let room = self.chat_room(chat).ok_or("there is no such room")?;
        let side = clean(&side, 32);
        if let Some(m) = self.calls.mine.as_mut().filter(|m| m.room == room) {
            m.side = side;
            m.watching = watching;
            self.voice_news(&room);
            return Ok(());
        }
        self.leave_voice();
        let list = self.list(&room).ok_or("there is no such room")?;
        if !list.members.contains_key(&self.me.id) {
            return Err("only members join".into());
        }
        let cx = call_cx!(self, list);
        let there = self.best_call(&room);
        let call = match there {
            Some(id) => Call::join(cx, id)?,
            None => Call::start(cx)?,
        };
        let now = clock();
        let first = there.is_none();
        self.calls.mine = Some(Mine { room, call, side, since: now, began: now, first, met: !first, watching });
        self.stop_ringing(&room);
        self.tell(Event::InCall(Some(self.chat_of(&room))));
        self.voice_news(&room);
        self.drain_call()
    }

    /// The call that is going on in a room, the larger one if there are two.
    fn best_call(&self, room: &Hash) -> Option<Hash> {
        let all =
            self.places.get(room)?.beats.iter().filter(|(d, (_, t))| **d != self.me.device && t.elapsed() < STALE);
        let all = all.filter_map(|(_, (b, _))| b.voice.as_ref());
        all.map(|v| (std::cmp::Reverse(v.size), v.call)).min().map(|(_, id)| id)
    }

    pub fn leave_voice(&mut self) {
        let Some(mut m) = self.calls.mine.take() else { return };
        if let Some(list) = self.list(&m.room) {
            m.call.leave(call_cx!(self, list));
            let room = m.room;
            for o in m.call.take() {
                if let CallOut::Send(to, msg) = o {
                    self.send_call(&room, m.call.id, to, msg, None);
                }
            }
        }
        self.hub.leave();
        self.calls.shows = None;
        self.calls.watches.clear();
        if m.first && self.places.get(&m.room).is_some_and(crate::node::Place::is_direct) {
            let ms = m.met.then(|| (clock() - m.began).clamp(0, i64::from(u32::MAX)) as u32);
            let _ = self.say(&m.room, &What::Call { ms });
            if !m.met
                && let Some(who) = self.places[&m.room].with(&self.me.id)
            {
                self.tell(Event::Missed { who, out: true });
            }
        }
        self.tell(Event::InCall(None));
        self.voice_news(&m.room);
        self.program_left();
    }

    /// Something about this person's voice changed, so the room hears of it at once.
    fn voice_news(&mut self, room: &Hash) {
        self.calls.news = Some(*room);
        self.dirty.rooms.insert(*room);
        self.beat();
        self.set_routes();
    }

    pub fn mute(&mut self, mic: bool, sound: bool) {
        (self.calls.mute, self.calls.deaf) = (mic, sound);
        if let Some(room) = self.calls.room() {
            self.voice_news(&room);
        }
    }

    pub fn hear_room(&mut self, yes: bool) {
        self.calls.hears = yes;
        if let Some(room) = self.calls.room() {
            self.voice_news(&room);
        }
    }

    pub fn my_voice(&self, room: &Hash) -> Option<InVoice> {
        let m = self.calls.mine.as_ref().filter(|m| m.room == *room)?;
        Some(InVoice {
            call: m.call.id,
            size: m.call.who().len().max(1) as u32,
            side: m.side.clone(),
            mute: self.calls.mute,
            deaf: self.calls.deaf,
            shows: self.calls.shows.clone(),
            watches: self.calls.watches.clone(),
            watching: m.watching,
            hears: self.calls.hears,
            since: m.since,
        })
    }

    pub fn show(&mut self, s: Option<Showing>) {
        self.calls.shows = s;
        if let Some(room) = self.calls.room() {
            self.voice_news(&room);
        }
    }

    /// Watches someone's stream, or stops. Whoever isn't in voice comes into the call only to watch.
    pub fn watch(&mut self, who: &Hash, level: u8, on: bool) -> Res {
        if !on {
            self.calls.watches.remove(who);
            if self.calls.watches.is_empty() && self.calls.mine.as_ref().is_some_and(|m| m.watching) {
                self.leave_voice();
            }
        } else {
            let here = self.calls.room().filter(|r| self.shows_in(r, who));
            let room = here.or_else(|| self.places.keys().find(|r| self.shows_in(r, who)).copied());
            let room = room.ok_or("they show nothing right now")?;
            if !self.calls.is_in(&room) {
                self.enter_voice(&room, String::new(), true)?;
            }
            self.calls.watches.insert(*who, level.min(2));
        }
        if let Some(room) = self.calls.room() {
            self.voice_news(&room);
        }
        Ok(())
    }

    fn shows_in(&self, room: &Hash, who: &Hash) -> bool {
        self.talkers(room).iter().any(|(d, v)| v.shows.is_some() && self.known.get(d).is_some_and(|k| k.person == *who))
    }

    // ---- side rooms ----

    pub fn move_someone(&mut self, room: &Hash, who: Hash, side: String) {
        if self.runs(room, &self.me.id) {
            self.signal(room, &Signal::Move { who, side: clean(&side, 32) }, true);
        }
    }

    pub fn on_moved(&mut self, room: &Hash, by: &Hash, whom: &Hash, side: String) -> Res {
        if *whom != self.me.id || !self.runs(room, by) || self.is_hosted_bot(by) {
            return Ok(());
        }
        let side = clean(&side, 32);
        if let Some(m) = self.calls.mine.as_mut().filter(|m| m.room == *room && m.side != side) {
            m.side.clone_from(&side);
            self.tell(Event::Moved { by: *by, side });
            self.voice_news(room);
        }
        Ok(())
    }

    fn is_hosted_bot(&self, who: &Hash) -> bool {
        self.places.values().any(|p| p.room.list().members.get(who).is_some_and(|m| m.bot.is_some()))
    }

    pub fn rename_side(&mut self, room: &Hash, side: String, name: String) {
        if name.is_empty() || side.is_empty() {
            return;
        }
        self.signal(room, &Signal::RenameSide { side: side.clone(), name: name.clone() }, true);
        let _ = self.on_renamed(room, &side, &name);
    }

    pub fn on_renamed(&mut self, room: &Hash, side: &str, name: &str) -> Res {
        let name = clean(name, 32);
        if let Some(m) = self.calls.mine.as_mut().filter(|m| m.room == *room && m.side == side && !name.is_empty()) {
            m.side = name;
            self.voice_news(room);
        }
        Ok(())
    }

    // ---- calls between two ----

    pub fn call(&mut self, who: &Hash) -> Res {
        let room = self.direct(who)?;
        self.join_voice(&room, String::new())
    }

    pub fn pick_up(&mut self, who: &Hash, yes: bool) -> Res {
        let Some((call, _)) = self.calls.rings.get(who).copied() else { return Ok(()) };
        let room = *self.directs(who).first().ok_or("there is no such chat")?;
        self.calls.refused.insert(call);
        if yes {
            return self.join_voice(&room, String::new());
        }
        self.stop_ringing(&room);
        self.signal(&room, &Signal::Decline { call }, true);
        Ok(())
    }

    pub fn on_declined(&mut self, room: &Hash, call: &Hash) -> Res {
        self.calls.refused.insert(*call);
        self.stop_ringing(room);
        if self.calls.mine.as_ref().is_some_and(|m| m.room == *room && m.call.id == *call && !m.met) {
            self.leave_voice();
        }
        Ok(())
    }

    /// Ends a call with someone who was just blocked, or stops it ringing.
    pub fn cut_off(&mut self, who: &Hash) {
        if self.calls.rings.remove(who).is_some() {
            self.tell(Event::Ringing { who: *who, on: false });
        }
        let room = self.calls.mine.as_ref().and_then(|m| self.places.get(&m.room));
        if room.and_then(|p| p.with(&self.me.id)) == Some(*who) {
            self.leave_voice();
        }
    }

    fn stop_ringing(&mut self, room: &Hash) {
        if let Some(who) = self.places.get(room).and_then(|p| p.with(&self.me.id))
            && self.calls.rings.remove(&who).is_some()
        {
            self.tell(Event::Ringing { who, on: false });
        }
    }

    /// Someone's voice changed.
    pub fn on_voice_beat(&mut self, room: &Hash, from: Hash, b: &Beat) -> Res {
        self.set_routes();
        let who = self.known.get(&from).map(|k| k.person);
        // This person is in voice on one device at a time.
        if who == Some(self.me.id) {
            if let (Some(v), Some(m)) = (&b.voice, &self.calls.mine)
                && v.since > m.since
            {
                self.calls.mine.as_mut().expect("checked above").first = false;
                self.leave_voice();
            }
            if b.voice.is_some() {
                self.stop_ringing(room);
            }
            return Ok(());
        }
        let direct = self.places[room].is_direct();
        match (&b.voice, self.calls.mine.as_mut().filter(|m| m.room == *room)) {
            (Some(v), Some(m)) => {
                m.met |= v.call == m.call.id;
                // If two started at once, the larger call goes on, then the one with the lower name.
                let theirs = (std::cmp::Reverse(v.size), v.call);
                let mine = (std::cmp::Reverse(m.call.who().len().max(1) as u32), m.call.id);
                if v.call != m.call.id && theirs < mine {
                    let list = self.places[room].room.list().clone();
                    let new = Call::join(call_cx!(self, list), v.call)?;
                    let m = self.calls.mine.as_mut().expect("it was there a moment ago");
                    (m.call, m.met) = (new, true);
                    m.first &= mine.0 < theirs.0;
                    self.drain_call()?;
                    self.voice_news(room);
                }
            }
            (Some(v), None) if direct => {
                let new = clock() - v.since < RING.as_millis() as i64 && !self.calls.refused.contains(&v.call);
                if let Some(w) = who
                    && new
                    && !self.is_blocked(&w)
                    && !v.watching
                    && !self.calls.rings.contains_key(&w)
                {
                    self.calls.rings.insert(w, (v.call, Instant::now()));
                    self.tell(Event::Ringing { who: w, on: true });
                    self.program_rings(room, &w);
                }
            }
            (None, Some(m)) if direct && m.met => {
                // The other one hung up.
                self.leave_voice();
            }
            (None, None) if direct => self.stop_ringing(room),
            _ => {}
        }
        Ok(())
    }

    // ---- the call's keys ----

    pub fn on_call_msg(&mut self, d: &Hash, room: Hash, call: Hash, msg: CallMsg) -> Res {
        let Some(list) = self.list(&room) else { return Ok(()) };
        if list.device(d).is_none() {
            return Ok(());
        }
        match self.calls.mine.as_mut().filter(|m| m.room == room && m.call.id == call) {
            Some(m) => {
                if let Err(e) = m.call.receive(call_cx!(self, list), msg) {
                    tracing::debug!("something about a call made no sense: {e}");
                }
                self.drain_call()?;
            }
            None => {
                // Whoever isn't in the call passes it on, for those in it who have no link to each other.
                let h = Hash::of("warble call pass", &[&pack(&msg)]);
                if self.calls.seen.contains(&h) {
                    return Ok(());
                }
                self.calls.seen.push_back(h);
                self.calls.seen.truncate(400);
                if self.talkers(&room).iter().any(|(_, v)| v.call == call) {
                    self.send_call(&room, call, None, msg, Some(d));
                }
            }
        }
        Ok(())
    }

    fn drain_call(&mut self) -> Res {
        let Some(m) = &mut self.calls.mine else { return Ok(()) };
        let (room, id, outs) = (m.room, m.call.id, m.call.take());
        for o in outs {
            match o {
                CallOut::Send(to, msg) => self.send_call(&room, id, to, msg, None),
                CallOut::Keys => {
                    let Some(m) = &mut self.calls.mine else { continue };
                    if let Some((place, base)) = m.call.media() {
                        let at = (0..4096).filter_map(|i| Some((i, m.call.at(i)?))).collect();
                        m.met |= m.call.who().len() > 1;
                        self.hub.set_call(id, place, base, at);
                    }
                    self.set_routes();
                }
                CallOut::Who => {
                    self.dirty.rooms.insert(room);
                    self.calls.news = Some(room);
                    self.beat_soon();
                    self.set_routes();
                }
            }
        }
        Ok(())
    }

    /// Sends something about a call to everyone in it that this device has a link to, and to those who can pass it on.
    fn send_call(&self, room: &Hash, call: Hash, to: Option<Hash>, msg: CallMsg, not: Option<&Hash>) {
        let w = Wire::Call { room: *room, call, msg };
        if let Some(d) = to
            && self.net.link(&d).is_some()
        {
            self.send(&d, &w);
            return;
        }
        let inside: HashSet<Hash> =
            self.talkers(room).into_iter().filter(|(_, v)| v.call == call).map(|(d, _)| d).collect();
        let linked = self.linked_in(room);
        let mut to: HashSet<Hash> = linked.iter().filter(|d| inside.contains(d)).copied().collect();
        if not.is_none() {
            // For those without a link, one member in between is enough.
            for d in inside.iter().filter(|d| !linked.contains(d) && **d != self.me.device) {
                if let Some(p) = self.places.get(room) {
                    to.extend(p.room.between(d).next().copied());
                }
            }
        }
        for d in to.iter().filter(|d| Some(*d) != not) {
            self.send(d, &w);
        }
    }

    /// Every other device in voice in a room.
    fn talkers(&self, room: &Hash) -> Vec<(Hash, InVoice)> {
        let Some(p) = self.places.get(room) else { return vec![] };
        let list = p.room.list();
        let mut out: Vec<_> = p
            .beats
            .iter()
            .filter(|(d, (_, t))| **d != self.me.device && t.elapsed() < STALE && list.device(d).is_some())
            .filter_map(|(d, (b, _))| Some((*d, b.voice.clone()?)))
            .collect();
        // For the call this device is in, only the keys say who is there.
        if let Some(m) = self.calls.mine.as_ref().filter(|m| m.room == *room && m.call.is_in()) {
            out.retain(|(d, v)| v.call != m.call.id || m.call.who().contains(d) || clock() - v.since < 5000);
        }
        out.sort_by_key(|(d, v)| (v.since, *d));
        out
    }

    pub fn voice_view(&self, room: &Hash) -> Vec<(String, Vec<Talker>)> {
        let mut out: Vec<(String, Vec<Talker>)> = vec![(String::new(), vec![])];
        let mut all = self.talkers(room);
        all.extend(self.my_voice(room).map(|v| (self.me.device, v)));
        all.sort_by_key(|(d, v)| (v.since, *d));
        let mine = self.calls.mine.as_ref().filter(|m| m.room == *room);
        for (d, v) in all {
            let who = if d == self.me.device { self.me.id } else { self.known.get(&d).map_or(d, |k| k.person) };
            let t = Talker {
                who,
                mute: v.mute,
                deaf: v.deaf,
                quiet: mine.is_some_and(|m| m.call.is_quiet(&d, clock())),
                shows: v.shows,
                watches: v.watches.into_keys().collect(),
                watching: v.watching,
            };
            let side = clean(&v.side, 32);
            match out.iter_mut().find(|(s, _)| *s == side) {
                Some((_, l)) if l.iter().any(|x| x.who == who) => {}
                Some((_, l)) => l.push(t),
                None => out.push((side, vec![t])),
            }
        }
        out
    }

    // ---- which way ----

    /// How good a host this device would be: whether others can reach it, whether it is plugged in, and how fast it is.
    pub fn host_score(&self) -> u32 {
        if !self.helps.forward {
            return 0;
        }
        let links = self.net.links();
        let straight = links.iter().filter(|l| !l.is_relayed()).count() as u32;
        1 + straight * 10
            + if self.ladder.open { 200 } else { 0 }
            + if self.account.bot.is_some() { 100 } else { 0 }
            + if self.net.links().iter().any(|l| l.delay() > Duration::from_millis(80)) { 0 } else { 50 }
    }

    /// The call that this device passes on, if it hosts one.
    pub fn hosting(&self, room: &Hash) -> Option<Hash> {
        let id = self.calls.host?;
        let mine = self.calls.mine.as_ref().is_some_and(|m| m.room == *room && m.call.id == id);
        (mine || self.talkers(room).iter().any(|(_, v)| v.call == id)).then_some(id)
    }

    /// Who hosts a large call: whoever says so, the best one if there are two.
    fn host_of(&self, room: &Hash, call: &Hash) -> Option<Hash> {
        let p = self.places.get(room)?;
        let all = p.beats.iter().filter(|(_, (b, t))| b.host == Some(*call) && !b.bye && t.elapsed() < STALE);
        let mut all: Vec<(u32, Hash)> = all.map(|(d, (b, _))| (b.score, *d)).collect();
        if self.calls.host == Some(*call) {
            all.push((self.host_score(), self.me.device));
        }
        all.into_iter().max_by_key(|(s, d)| (*s, std::cmp::Reverse(*d))).map(|(_, d)| d)
    }

    /// Takes over a large call that nobody hosts, if this device is the best one for it.
    fn run_for_host(&mut self) {
        let mut large: Vec<(Hash, Hash, usize)> = vec![];
        for id in self.places.keys() {
            let mut each: HashMap<Hash, usize> = HashMap::new();
            for (_, v) in self.talkers(id) {
                *each.entry(v.call).or_default() += 1;
            }
            if let Some(m) = self.calls.mine.as_ref().filter(|m| m.room == *id) {
                *each.entry(m.call.id).or_default() += 1;
            }
            large.extend(each.into_iter().filter(|(_, n)| *n > MESH).map(|(c, n)| (*id, c, n)));
        }
        let mut host = None;
        for (room, call, _) in large {
            let now = self.host_of(&room, &call);
            if now.is_some_and(|d| d != self.me.device) {
                continue;
            }
            let p = &self.places[&room];
            let best = p.beats.values().filter(|(b, t)| !b.bye && t.elapsed() < STALE).map(|(b, _)| b.score).max();
            let score = self.host_score();
            if now == Some(self.me.device) || (score > 0 && best.is_none_or(|b| score >= b)) {
                host = Some(call);
            }
        }
        if host != self.calls.host {
            self.calls.host = host;
            self.beat_soon();
            self.set_routes();
        }
    }

    /// Works out how each voice gets to each device in the call.
    pub fn set_routes(&mut self) {
        let people = self.known.iter().map(|(d, k)| (*d, k.person)).collect();
        self.hub.set_people(people);
        // What this device passes on for others.
        let mut fans = vec![];
        if let Some(call) = self.calls.host {
            let room = self.places.keys().find(|r| self.hosting(r) == Some(call)).copied();
            if let Some(r) = room {
                let all = self.talkers(&r);
                let mut f = Fan { call: tag(&call), to: vec![], watchers: HashMap::new() };
                for (d, v) in all.iter().filter(|(_, v)| v.call == call) {
                    f.to.push(*d);
                    for (w, size) in &v.watches {
                        for s in all.iter().filter(|(s, _)| self.known.get(s).is_some_and(|k| k.person == *w)) {
                            f.watchers.entry(tag(&s.0)).or_default().push((*d, *size));
                        }
                    }
                }
                fans.push(f);
            }
        }
        self.hub.set_fans(fans);
        let Some(m) = &self.calls.mine else { return };
        if !m.call.is_in() {
            return;
        }
        let host = self.host_of(&m.room, &m.call.id).filter(|h| *h != self.me.device && self.net.link(h).is_some());
        let sizes = self.calls.shows.as_ref().map_or(1, |s| s.layers.len()).clamp(1, crate::media::LEVELS) as u8;
        let mut routes = vec![];
        for (d, v) in self.talkers(&m.room) {
            if v.call != m.call.id || !m.call.who().contains(&d) {
                continue;
            }
            let link = self.net.link(&d);
            let between = || {
                let p = self.places.get(&m.room)?;
                let mut all: Vec<Hash> = p.room.between(&d).copied().filter(|f| self.may_pass(f)).collect();
                all.sort_by_key(|f| (self.net.link(f).map(|l| (l.is_relayed(), l.rtt())), *f));
                all.first().copied()
            };
            let path = match (host, &link) {
                (Some(h), _) if h != d => Path::Host(h),
                (_, Some(l)) if !l.is_relayed() => Path::Direct,
                // A member who passes it on is better than any relay, where one lost packet holds up the rest.
                (_, l) => match between() {
                    Some(f) => Path::Via(f),
                    None if l.is_some() => Path::Direct,
                    None => continue,
                },
            };
            let listens = !v.deaf && !v.watching && !m.watching;
            routes.push(Route {
                to: d,
                path,
                voice: listens && v.side == m.side,
                room: listens && (v.side.is_empty() || v.hears),
                watches: v.watches.get(&self.me.id).filter(|_| self.calls.shows.is_some()).map(|l| (*l).min(sizes - 1)),
            });
        }
        // Someone in the room's own voice is also heard quietly by those in side rooms who asked for it.
        if m.side.is_empty() {
            let all: HashMap<Hash, InVoice> = self.talkers(&m.room).into_iter().collect();
            for r in &mut routes {
                r.voice |= all.get(&r.to).is_some_and(|v| v.hears && !v.deaf && !v.watching) && !m.watching;
            }
        }
        self.hub.set_routes(routes, sizes);
    }

    /// Whether someone passes voices on for others.
    fn may_pass(&self, d: &Hash) -> bool {
        self.net.link(d).is_some() && self.heard.get(d).is_none_or(|h| h.score > 0)
    }

    pub fn calls_after_list(&mut self) {
        let gone =
            self.calls.mine.as_ref().is_some_and(|m| {
                self.places.get(&m.room).is_none_or(|p| !p.room.list().members.contains_key(&self.me.id))
            });
        if gone {
            self.leave_voice();
        }
        self.set_routes();
    }

    pub fn calls_tick(&mut self) -> Res {
        // Nobody picked up.
        let rung = self.calls.mine.as_ref().is_some_and(|m| {
            m.first && !m.met && clock() - m.began > RING.as_millis() as i64 && self.places[&m.room].is_direct()
        });
        if rung {
            self.leave_voice();
        }
        let old: Vec<Hash> = self.calls.rings.iter().filter(|(_, r)| r.1.elapsed() > RING).map(|(w, _)| *w).collect();
        for who in old {
            if let Some((call, _)) = self.calls.rings.remove(&who) {
                self.calls.refused.insert(call);
            }
            self.tell(Event::Ringing { who, on: false });
        }
        if let Some(room) = self.calls.room()
            && let Some(list) = self.list(&room)
        {
            let cx = call_cx!(self, list);
            if let Some(m) = &mut self.calls.mine {
                m.call.tick(cx)?;
            }
            self.drain_call()?;
        }
        self.calls.beats += 1;
        if self.calls.beats.is_multiple_of(20) {
            self.run_for_host();
            if self.calls.mine.is_some() {
                self.set_routes();
                self.dirty.rooms.extend(self.calls.room());
            }
        }
        Ok(())
    }
}
