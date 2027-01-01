// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who is in voice, in which side room, and which way each voice goes.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use warble_crypto::{Hash, pack, unpack_open};
use warble_net::Link;
use warble_sync::call::{Call, CallCx, CallMsg, CallOut};
use warble_sync::log::What;

use crate::Res;
use crate::api::{Event, Showing, Talker};
use crate::media::{Fan, Kind, PACKING, Path, Route, mostly, tag};
use crate::node::{Node, clock, cx};
use crate::people::{BEAT, clean};
use crate::spread::Seat;
use crate::wire::{Beat, InVoice, Signal, Want, Wire};

/// A call that has been going on for this long, in milliseconds, goes on when there is another one, and not the one with the
/// lower name.
const SETTLED: i64 = 5000;
/// Two of a person's devices that go into voice within this time, in milliseconds, may not have heard of each other yet.
const SAME: i64 = 2000;
/// How long it rings.
const RING: Duration = Duration::from_secs(30);
/// Someone who only looks at a beat once in a while counts as gone after this long.
const STALE: Duration = Duration::from_secs(65);
/// Not everyone tells the same thing at the same moment.
const MOMENT: Duration = Duration::from_secs(3);
/// Whoever comes into voice tells it once more when they are inside. After this long they aren't on the way any more.
const ON_THE_WAY: Duration = Duration::from_secs(15);
/// How long it may take, in milliseconds, until someone who calls back at the same moment has come into the same call.
const CROSSED: i64 = 8000;
/// Someone without the call's keys is heard for this long. By then they have them, or something is wrong.
const APART: Duration = Duration::from_secs(60);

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
    /// Since when nobody else has been in it any more.
    alone: Option<Instant>,
    /// How often in a row this device's line was too weak for the call, up to `WEAK`. From there on one member sends
    /// everything to everyone, so it can't be told any more whether it got better.
    weak: u8,
    /// Since when it has been like that, and how often it was before.
    weakened: (Option<Instant>, u32),
    /// Someone who still has the keys that this device speaks with was removed. The others don't have the new ones yet.
    old: bool,
    /// What the side room was called before someone last gave it another name, and when that was.
    renamed: Option<(String, Instant)>,
}

const WEAK: u8 = 3;
/// It may only have been a short jam, so after this long the call goes straight to everyone again. Each time that this
/// turns out to be too much, it takes twice as long.
const STRONGER: Duration = Duration::from_secs(600);
/// What a device scores that would be no help as a host. Then everyone rather sends to everyone else.
const NO_HELP: u32 = 1;
/// What a device whose line is poor right now scores as a host. Only one that is too weak for the call is worse.
const POOR: u32 = 2;
/// What the voices take on their way to one of the others, in kbps, with everything around them: three who speak at once.
const VOICES: u32 = 3 * 190;
/// Whoever had to pass on more than they want to isn't asked again for this long, if there is someone else.
const OVER: Duration = Duration::from_secs(600);
/// What each device in the call that a host gets through to badly takes off its score. The rest of it is less than this.
const REACH: u32 = 1000;

/// The title of what someone in the call shows.
struct Title {
    call: Hash,
    text: Option<String>,
    /// What came last, as long as it can't be opened.
    sealed: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Calls {
    mine: Option<Mine>,
    pub mute: bool,
    pub deaf: bool,
    hears: bool,
    shows: Option<Showing>,
    /// What others in this device's call say that they show, and in which call they said so.
    titles: HashMap<Hash, Title>,
    watches: BTreeMap<Hash, Want>,
    /// The rooms that still have to hear with a signature what changed, and from when on.
    news: HashMap<Hash, Instant>,
    /// Someone else in the room came into voice or went over to another call.
    news_of_others: bool,
    /// Someone came into the call of this device, or left it.
    new_faces: bool,
    /// Whose voices go between two because one of them doesn't have the call's keys yet, since when, and whether that has
    /// ended because it took too long.
    apart: HashMap<Hash, (Instant, bool)>,
    /// When someone last had the keys of this device's call.
    inside: HashMap<Hash, Instant>,
    /// Who has the keys of this device's call without saying that they are in it.
    unsaid: Unsaid,
    /// Who is ringing, in which chat, since when.
    rings: HashMap<Hash, (Hash, Instant)>,
    /// Calls that this person turned down or let ring.
    refused: HashSet<Hash>,
    /// The call that this device left last, and the last moment it knew. The next one goes on from there.
    left: Option<Hash>,
    until: i64,
    /// This person goes on with the call on another device, so it isn't over for the other one.
    moves: bool,
    /// The chats where this person has just turned a call down, here or on another device.
    turned_down: HashMap<Hash, Instant>,
    seen: VecDeque<Hash>,
    /// Packages of those who asked over this device to come into a call: the name, where the question came from, and who
    /// wants to have it.
    ways: VecDeque<(Hash, Hash, HashSet<Hash>)>,
    /// The large call that this device passes on for the others.
    host: Option<Hash>,
    /// Who passed the voices on at the last look, for the log.
    through: Option<Hash>,
    /// Whom this device only reaches through a public relay, as it last told each room. The others aren't in here.
    far: HashMap<Hash, Vec<Hash>>,
    /// How many looks in a row found this device's line poor, and when it last was.
    poor: (u8, Option<Instant>),
    /// To how many of those in voice the way is a bad one, at the last look and for longer than that.
    bad: [u32; 2],
    /// When the voices that this device passes on last took more than it may give to others.
    pub over: Option<Instant>,
    /// For how many looks in a row someone else would have been the better host for that reason.
    fewer: u32,
    /// The score that the others know. They decide by it, so this device does, too. Otherwise two could each wait for the
    /// other to pass a call on.
    pub told: u32,
}

impl Calls {
    /// The devices in the call that this one is in.
    pub fn with_me(&self) -> HashSet<Hash> {
        self.mine.iter().flat_map(|m| m.call.who()).copied().collect()
    }

    /// Whether this device is in a call, or on its way into one.
    pub fn any(&self) -> bool {
        self.mine.is_some()
    }

    pub fn is_in(&self, room: &Hash) -> bool {
        self.mine.as_ref().is_some_and(|m| m.room == *room)
    }

    pub fn room(&self) -> Option<Hash> {
        self.mine.as_ref().map(|m| m.room)
    }

    pub fn rings_in(&self, chat: &Hash) -> bool {
        self.rings.contains_key(chat)
    }

    /// Whether the call that nobody took in this chat is one that this person turned down. It is nothing they missed then.
    pub fn was_turned_down(&mut self, chat: &Hash) -> bool {
        self.turned_down.remove(chat).is_some_and(|t| t.elapsed() < Duration::from_secs(60))
    }

    /// Whoever was removed from the room is out of its call, too. The call's own keys change with the member list.
    pub fn drop_people(&mut self, _: &Hash, who: &[Hash]) {
        self.watches.retain(|w, _| !who.contains(w));
    }
}

/// The apps of those in a call tell that they are, but only its keys say who can really hear it. So whoever has them is
/// shown to everyone in the call, whatever their app says.
#[derive(Default)]
struct Unsaid(HashMap<Hash, (Instant, Instant)>);

impl Unsaid {
    /// Notes who has the keys right now and doesn't say so. Whoever comes and goes doesn't start anew each time.
    fn look(&mut self, all: impl Iterator<Item = Hash>, says: impl Fn(&Hash) -> bool, now: Instant) {
        for d in all.filter(|d| !says(d)) {
            self.0.entry(d).or_insert((now, now)).1 = now;
        }
        self.0.retain(|d, (_, last)| !says(d) && now.duration_since(*last) < Duration::from_secs(60));
    }

    /// Who is to be shown. What someone says about themselves may come a bit later than the keys, and after a goodbye it
    /// takes a while until these change.
    fn shown(&self, has: impl Fn(&Hash) -> bool, leaves: impl Fn(&Hash) -> bool, now: Instant) -> Vec<Hash> {
        let long = |d: &Hash| Duration::from_secs(if leaves(d) { 20 } else { 5 });
        let all = self.0.iter().filter(|(d, (since, _))| has(d) && now.duration_since(*since) >= long(d));
        all.map(|(d, _)| *d).collect()
    }
}

/// What this device has to offer as a host.
pub struct Offer {
    place: warble_net::Place,
    /// The most it has uploaded without trouble, in kbps.
    upload: u32,
    looked: Option<Instant>,
    /// How much it had sent in all, and when.
    sent: (u64, Instant),
}

impl Offer {
    pub fn new(upload: u32) -> Self {
        Self { place: warble_net::Place::default(), upload, looked: None, sent: (0, Instant::now()) }
    }
}

macro_rules! call_cx {
    ($n:expr, $list:expr) => {
        CallCx { me: &$n.me, list: &$list, now: clock() }
    };
}

/// Whether one device went into voice later than another one, from how many milliseconds ago each of them did. If it was
/// at nearly the same time, their names decide, so that both come to the same answer.
fn later(a: &Hash, a_ago: i64, b: &Hash, b_ago: i64) -> bool {
    if a_ago.saturating_sub(b_ago).saturating_abs() < SAME { a > b } else { a_ago < b_ago }
}

/// Whether a `Decline` that came in should make this device leave voice. Only in a one-to-one chat (`direct`),
/// for this device's own call (`my_call`), before the two had met (`!met`): that is the caller hanging up when
/// the other turns a ringing call down. In a room with sides this is always false, so a member declining can
/// never push anyone else out.
fn decline_makes_me_leave(direct: bool, my_call: bool, met: bool) -> bool {
    direct && my_call && !met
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
            let talks = m.watching && !watching;
            m.watching = watching;
            if talks {
                let since = self.after_the_others();
                self.calls.mine.as_mut().expect("it is still there").since = since;
            }
            self.voice_news(&room);
            return Ok(());
        }
        self.hang_up();
        let list = self.list(&room).ok_or("there is no such room")?;
        if !list.members.contains_key(&self.me.id) {
            return Err("only members join".into());
        }
        let cx = CallCx { now: clock().max(self.calls.until), ..call_cx!(self, list) };
        let there = self.best_call(&room);
        let call = match there {
            Some(id) => Call::join(cx, id, self.wait_for(&room, &id), self.first_in(&room, &id))?,
            None => Call::start(cx)?,
        };
        let now = clock();
        let since = if watching { now } else { self.after_the_others() };
        let first = there.is_none();
        self.hub.enter(call.id);
        self.calls.apart.clear();
        self.calls.inside.clear();
        self.calls.mine = Some(Mine {
            room,
            call,
            side,
            since,
            began: now,
            first,
            met: !first,
            watching,
            alone: None,
            weak: 0,
            weakened: (None, 0),
            old: false,
            renamed: None,
        });
        self.stop_ringing(&room);
        self.tell(Event::InCall(Some(self.chat_of(&room))));
        self.voice_news(&room);
        self.drain_call(None)
    }

    /// Since when this device is in voice if it goes there now. Another one of this person may be there already, and only
    /// just. It has to see that this one came later, or both would stay.
    fn after_the_others(&self) -> i64 {
        let now = clock();
        let mine = |d: &Hash| self.known.get(d).is_some_and(|k| k.person == self.me.id);
        let all = self.places.keys().flat_map(|r| self.voices_with_time(r));
        let there = all.filter(|(d, v, _)| !v.watching && mine(d)).map(|(.., ago)| ago).min();
        // It takes its beats a moment to get there.
        there.map_or(now, |ago| now.max(now - ago + SAME + 500))
    }

    /// The call that is going on in a room. When several people start one at the same moment, all of them have to come to
    /// the same answer, whatever they have heard of so far. So among calls that have just begun only the name counts, and
    /// it is only for the others how many are in them. One that nobody is in any more comes last.
    fn best_call(&self, room: &Hash) -> Option<Hash> {
        let p = self.places.get(room)?;
        // When one of two hangs up, the call is over for both, even if the other one hasn't said so yet.
        let over = self.calls.left.filter(|_| p.is_direct());
        let mine = self.calls.mine.as_ref().filter(|m| m.room == *room);
        // Who is in the call of this device is known for certain.
        let inside = mine.filter(|m| m.call.is_in()).map(|m| (m.call.id, m.call.who()));
        let mut all: HashMap<Hash, (usize, i64)> = HashMap::new();
        for (d, v, ago) in self.voices_with_time(room) {
            if Some(v.call) == over || self.is_lost(&d) {
                continue;
            }
            let is_in = match inside {
                Some((id, who)) if id == v.call => who.contains(&d),
                _ => v.size > 0,
            };
            let c = all.entry(v.call).or_default();
            if is_in {
                *c = (c.0 + 1, c.1.max(ago));
            }
        }
        if let Some(m) = mine {
            let c = all.entry(m.call.id).or_default();
            if m.call.is_in() {
                *c = (c.0 + 1, c.1.max(clock() - m.since));
            }
        }
        let rank = |(id, (n, age)): (Hash, (usize, i64))| {
            let settled = if n > 0 && age > SETTLED { n } else { 0 };
            (std::cmp::Reverse(settled), n == 0, id)
        };
        all.into_iter().map(rank).min().map(|(.., id)| id)
    }

    /// How long the answer of those in a call can take, in milliseconds.
    fn wait_for(&self, room: &Hash, call: &Hash) -> i64 {
        // A public relay may still be busy with something else.
        let slow = self.net.links().iter().any(Link::is_public);
        let way = |d: &Hash| match self.net.link(d) {
            Some(l) => l.rtt().as_millis() as i64 + if l.is_public() { 2000 } else { 0 },
            // Over someone in between.
            None => 500 + if slow { 4000 } else { 0 },
        };
        1000 + self.inside(room, call).iter().map(way).max().unwrap_or(0).min(5000)
    }

    /// Whoever has been in a call the longest. Most likely they let it in, so they get what they need for that unasked.
    /// That is big, and when several people have just started calls at the same moment, some of them give theirs up again.
    /// So over a slow line they have to ask for it.
    fn first_in(&self, room: &Hash, call: &Hash) -> Option<Hash> {
        let all: Vec<_> = self.voices_with_time(room).into_iter().filter(|(_, v, _)| v.call == *call).collect();
        let new = !all.iter().any(|(_, v, ago)| v.size > 0 && *ago > SETTLED);
        if new && self.net.links().iter().any(Link::is_public) {
            return None;
        }
        all.into_iter().max_by_key(|(d, v, ago)| (v.size > 0, *ago, std::cmp::Reverse(*d))).map(|(d, ..)| d)
    }

    /// Whether a device is gone, even if it never said so in this room.
    fn is_lost(&self, d: &Hash) -> bool {
        match self.net.link(d) {
            Some(l) => l.is_silent(),
            // What it says may still come over others, but not for long if none of them has a link to it either.
            None => self.heard.get(d).is_some_and(|h| {
                let nobody = || !self.places.values().any(|p| p.room.between(d).next().is_some());
                h.bye
                    || h.lost.is_some_and(|t| h.last.is_none_or(|l| l < t))
                    || h.last.is_none_or(|l| l.elapsed() > MOMENT) && nobody()
            }),
        }
    }

    /// Goes over to another call in the same room if that is the one that goes on.
    fn go_to_best(&mut self) -> Res {
        let Some((room, id)) = self.calls.mine.as_ref().map(|m| (m.room, m.call.id)) else { return Ok(()) };
        let Some(best) = self.best_call(&room).filter(|b| *b != id) else { return Ok(()) };
        let Some(list) = self.list(&room) else { return Ok(()) };
        tracing::info!("call {}: goes over to call {}", id.short(), best.short());
        let until = self.calls.mine.as_ref().map_or(0, |m| m.call.time());
        let cx = CallCx { now: clock().max(until), ..call_cx!(self, list) };
        let new = Call::join(cx, best, self.wait_for(&room, &best), self.first_in(&room, &best))?;
        let Some(m) = &mut self.calls.mine else { return Ok(()) };
        let mut old = std::mem::replace(&mut m.call, new);
        (m.met, m.first, m.old) = (true, false, false);
        self.hub.enter(best);
        self.calls.apart.clear();
        self.calls.inside.clear();
        // Whoever is in the other one has to know that this device isn't any more.
        old.leave(cx);
        for o in old.take() {
            if let CallOut::Send(to, msg) = o {
                self.send_call(&room, old.id, to, msg);
            }
        }
        self.drain_call(None)?;
        self.voice_news(&room);
        Ok(())
    }

    pub fn leave_voice(&mut self) {
        self.end_call(false, false);
    }

    /// The same, because this person wants to. Nobody can say then that the other one didn't answer.
    pub fn hang_up(&mut self) {
        self.end_call(true, false);
    }

    /// With `goes_on`, this person goes over to another call with the same friend, so for them nothing ends.
    fn end_call(&mut self, wanted: bool, goes_on: bool) {
        let Some(mut m) = self.calls.mine.take() else { return };
        self.calls.left = Some(m.call.id);
        if let Some(list) = self.list(&m.room) {
            m.call.leave(call_cx!(self, list));
            self.calls.until = m.call.time();
            let room = m.room;
            for o in m.call.take() {
                if let CallOut::Send(to, msg) = o {
                    self.send_call(&room, m.call.id, to, msg);
                }
            }
        }
        self.hub.leave();
        if !goes_on {
            self.calls.shows = None;
            self.calls.watches.clear();
        }
        if m.first && self.places.get(&m.room).is_some_and(crate::node::Place::is_direct) {
            // The time after the other one was lost is no part of the call.
            let end = clock() - m.alone.map_or(0, |t| t.elapsed().as_millis() as i64);
            let ms = m.met.then(|| (end - m.began).clamp(0, i64::from(u32::MAX)) as u32);
            let hung_up = wanted && !m.met;
            let what = if hung_up { What::HungUp } else { What::Call { ms } };
            let _ = self.say(&m.room, &what);
            if !m.met
                && !hung_up
                && let Some(who) = self.places[&m.room].with(&self.me.id)
            {
                self.tell(Event::Missed { who, out: true });
            }
        }
        if !goes_on {
            self.tell(Event::InCall(None));
        }
        if std::mem::take(&mut self.calls.moves) {
            // Whoever hears this before the news of the other device would take the call for over.
            self.voice_news_later(&m.room);
            self.set_routes();
        } else {
            self.voice_news(&m.room);
        }
        if !goes_on {
            self.program_left();
        }
    }

    /// Something about this person's voice changed, so the room hears of it at once. When many people come at the same
    /// moment, it changes a few times, and only how it is in the end gets a signature.
    fn voice_news(&mut self, room: &Hash) {
        self.voice_news_later(room);
        self.beat_in(room, false);
        self.set_routes();
    }

    /// The same, but the room only hears of it in a second.
    fn voice_news_later(&mut self, room: &Hash) {
        self.calls.news.entry(*room).or_insert_with(|| Instant::now() + Duration::from_secs(1));
        self.dirty.rooms.insert(*room);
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
            // Nobody is to come to a call because of someone who only asks to come in.
            size: m.call.who().len() as u32,
            side: m.side.clone(),
            mute: self.calls.mute,
            deaf: self.calls.deaf,
            shows: self.calls.shows.clone(),
            watches: self.calls.watches.clone(),
            watching: m.watching,
            hears: self.calls.hears,
            weak: m.weak >= WEAK,
            since: m.since,
        })
    }

    /// Tells those in the call the title of what this device shows. It goes the way of everything in the room, because not
    /// all of them have a link to this device, but nobody outside the call can open it or see how long it is.
    pub fn tell_title(&mut self, room: &Hash) {
        let Some(m) = self.calls.mine.as_ref().filter(|m| m.room == *room && m.call.is_in()) else { return };
        // One that is empty is told as well, because it takes the place of the one before.
        let Some(s) = &self.calls.shows else { return };
        let mut plain = pack(&clean(&s.title, 200));
        plain.resize(plain.len().next_multiple_of(256), 0);
        let call = m.call.id;
        if let Some(sealed) = m.call.seal(&self.me.device.0, &plain) {
            self.signal(room, &Signal::Title { call, sealed }, false);
        }
    }

    pub fn on_title(&mut self, room: &Hash, from: &Hash, call: &Hash, sealed: Vec<u8>) {
        if !self.calls.mine.as_ref().is_some_and(|m| m.room == *room && m.call.id == *call) {
            return;
        }
        self.calls.titles.retain(|_, t| t.call == *call);
        let t = self.calls.titles.entry(*from).or_insert_with(|| Title { call: *call, text: None, sealed: None });
        t.sealed = Some(sealed);
        self.open_titles();
    }

    /// Opens the titles that came. One may be sealed with keys that this device gets a moment later, and until then the
    /// one before counts.
    fn open_titles(&mut self) {
        let Some(m) = &self.calls.mine else { return };
        for (d, t) in self.calls.titles.iter_mut().filter(|(_, t)| t.call == m.call.id) {
            let Some(b) = t.sealed.as_ref().and_then(|s| m.call.open(&d.0, s)) else { continue };
            t.sealed = None;
            let text = unpack_open::<String>(&b).ok().map(|s| clean(&s, 200));
            if text.is_some() && t.text != text {
                t.text = text;
                self.dirty.rooms.insert(m.room);
            }
        }
    }

    pub fn show(&mut self, s: Option<Showing>) {
        self.calls.shows = s;
        if let Some(room) = self.calls.room() {
            self.voice_news(&room);
        }
    }

    /// Watches someone's stream, or stops. Whoever isn't in voice comes into the call only to watch.
    pub fn watch(&mut self, who: &Hash, how: Option<Want>) -> Res {
        if let Some(Want { level, plays }) = how {
            let here = self.calls.room().filter(|r| self.shows_in(r, who));
            let room = here.or_else(|| self.places.keys().find(|r| self.shows_in(r, who)).copied());
            // The stream may have ended while this was on its way, or this person is out of the room.
            let inside = |r: &Hash| self.list(r).is_some_and(|l| l.members.contains_key(&self.me.id));
            let Some(room) = room.filter(inside) else { return Ok(()) };
            if !self.calls.is_in(&room) {
                self.enter_voice(&room, String::new(), true)?;
            }
            self.calls.watches.insert(*who, Want { level: level.min(crate::media::LEVELS as u8 - 1), plays });
        } else {
            self.calls.watches.remove(who);
            if self.calls.watches.is_empty() && self.calls.mine.as_ref().is_some_and(|m| m.watching) {
                self.leave_voice();
            }
        }
        if let Some(room) = self.calls.room() {
            self.voice_news(&room);
        }
        Ok(())
    }

    pub fn shows_in(&self, room: &Hash, who: &Hash) -> bool {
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
        let me = self.me.id;
        self.signal(room, &Signal::RenameSide { side: side.clone(), name: name.clone() }, true);
        let _ = self.on_renamed(room, &me, &side, &name, true);
    }

    /// Whether this person is themselves in a given side of the call in a room, going by the voice others can see.
    fn in_side(&self, room: &Hash, who: &Hash, side: &str) -> bool {
        let side = clean(side, 32);
        self.voices(room)
            .iter()
            .any(|(d, v)| self.known.get(d).map(|k| k.person).as_ref() == Some(who) && clean(&v.side, 32) == side)
    }

    pub fn on_renamed(&mut self, room: &Hash, by: &Hash, side: &str, name: &str, by_me: bool) -> Res {
        let name = clean(name, 32);
        if name.is_empty() {
            return Ok(());
        }
        // Only someone in the side being renamed may rename it; an admin may rename any side, as they already move
        // people between sides. A rename from anyone else is left alone, so a member can't draw others together by
        // renaming a side they have no part in. The new name counts as well: once the sender has applied their own
        // rename they show up under it, and that is how two people renaming the same side at once still settle together.
        if !by_me && !self.runs(room, by) && !self.in_side(room, by, side) && !self.in_side(room, by, &name) {
            return Ok(());
        }
        let Some(m) = self.calls.mine.as_mut().filter(|m| m.room == *room) else { return Ok(()) };
        // Two may have given it different names at the same moment. Everyone takes the one that comes first in the alphabet
        // then, whichever they heard of first, so every device settles on the same name even when the new one is a side
        // that others are already in.
        let just = m.renamed.as_ref().is_some_and(|(was, at)| was == side && at.elapsed() < MOMENT);
        if m.side == side {
            m.renamed = Some((side.to_owned(), Instant::now()));
        } else if !just || name >= m.side {
            return Ok(());
        }
        if m.side == name {
            return Ok(());
        }
        m.side = name.clone();
        // Whoever's side someone else renamed is told, so no one is ever moved into another side without noticing.
        if !by_me {
            self.tell(Event::Moved { by: *by, side: name });
        }
        self.voice_news(room);
        Ok(())
    }

    // ---- calls between two ----

    pub fn call(&mut self, who: &Hash) -> Res {
        let room = self.direct(who)?;
        self.join_voice(&room, String::new())
    }

    /// Two who had no chat yet and call each other at the same moment have each made one, and call in their own. Once both
    /// chats are known, the same one counts for both, so whoever calls in the other one goes over to it. Returns whether the
    /// call that someone makes in this room is such a one, which doesn't have to ring.
    fn calls_cross(&mut self, room: &Hash, who: &Hash) -> Res<bool> {
        let all = self.directs(who);
        let Some(m) = self.calls.mine.as_mut().filter(|m| !m.met && !m.watching) else { return Ok(false) };
        if m.room == *room || !all.contains(room) || !all.contains(&m.room) {
            return Ok(false);
        }
        if all[0] != *room {
            // They come here. An older version of Warble doesn't, so after a while it rings after all.
            return Ok(clock() - m.since < CROSSED);
        }
        // Nobody missed that call, and this person is still in one with the same friend, so nothing says that it is over.
        m.first = false;
        let side = m.side.clone();
        self.end_call(false, true);
        if let Err(e) = self.join_voice(room, side) {
            self.tell(Event::InCall(None));
            return Err(e);
        }
        Ok(true)
    }

    pub fn pick_up(&mut self, who: &Hash, yes: bool) -> Res {
        let room = *self.directs(who).first().ok_or("there is no such chat")?;
        let Some((call, _)) = self.calls.rings.get(who).copied() else {
            if yes {
                self.too_late(&room, who);
            }
            return Ok(());
        };
        self.calls.refused.insert(call);
        if yes {
            return self.join_voice(&room, String::new());
        }
        self.stop_ringing(&room);
        self.calls.turned_down.insert(room, Instant::now());
        self.signal(&room, &Signal::Decline { call }, true);
        Ok(())
    }

    /// It stopped ringing just before this person took the call.
    fn too_late(&mut self, room: &Hash, who: &Hash) {
        if self.calls.is_in(room) {
            self.tell(Event::InCall(Some(self.chat_of(room))));
            return;
        }
        let mine = |d: &Hash| self.known.get(d).is_some_and(|k| k.person == self.me.id);
        let other = self.voices(room).into_iter().find(|(d, v)| !v.watching && mine(d)).map(|(d, _)| d);
        if let Some(d) = other {
            self.tell(Event::InCallOn(d));
        }
        self.tell(Event::CallGone(*who));
    }

    pub fn on_declined(&mut self, room: &Hash, call: &Hash) -> Res {
        // A decline is only how the one person you are calling turns a one-to-one call down. In a room with
        // sides, a member turning a call down or not answering must never make anyone else leave; moving or
        // removing people there is for an admin alone. So in a room a decline does nothing at all.
        if !self.places.get(room).is_some_and(crate::node::Place::is_direct) {
            return Ok(());
        }
        self.calls.refused.insert(*call);
        self.stop_ringing(room);
        let my_call = self.calls.mine.as_ref().is_some_and(|m| m.room == *room && m.call.id == *call);
        let met = self.calls.mine.as_ref().is_some_and(|m| m.met);
        if my_call {
            if decline_makes_me_leave(true, my_call, met) {
                self.leave_voice();
            }
        } else {
            self.calls.turned_down.insert(*room, Instant::now());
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
        // This person is in voice on one device at a time. Another one may show a stream meanwhile.
        if who == Some(self.me.id) {
            if let (Some(v), Some(m)) = (&b.voice, &self.calls.mine)
                && !v.watching
                && !m.watching
                && later(&from, b.time.saturating_sub(v.since), &self.me.device, clock() - m.since)
            {
                self.calls.mine.as_mut().expect("checked above").first = false;
                self.tell(Event::InCallOn(from));
                self.calls.moves = self.places[room].is_direct();
                self.leave_voice();
            }
            if b.voice.is_some() {
                self.stop_ringing(room);
            }
            return Ok(());
        }
        let direct = self.places[room].is_direct();
        let crossed = match (who, &b.voice) {
            (Some(w), Some(v)) if direct && !v.watching => self.calls_cross(room, &w)?,
            _ => false,
        };
        // They may have gone on with the call on another device.
        let elsewhere =
            self.calls.mine.as_ref().filter(|m| b.voice.is_none() && direct && m.room == *room).is_some_and(|m| {
                let says = self.voices(room).into_iter().filter(|(_, v)| v.call == m.call.id).map(|(d, _)| d);
                let mut all = says.chain(m.call.who().iter().copied()).filter(|d| *d != from);
                all.any(|d| self.known.get(&d).map(|k| k.person) == who)
            });
        match (&b.voice, self.calls.mine.as_mut().filter(|m| m.room == *room)) {
            (Some(v), Some(m)) => {
                m.met |= v.call == m.call.id;
                // They may have to know that this device asks to come in.
                if v.call == m.call.id {
                    m.call.meet(from);
                }
                self.drain_call(None)?;
                // Several beats may come at once, and only what all of them say counts.
                self.calls.news_of_others = true;
            }
            (Some(v), None) if direct => {
                // How long they have been calling is told by their clock, which may not be right.
                let new =
                    b.time.saturating_sub(v.since) < RING.as_millis() as i64 && !self.calls.refused.contains(&v.call);
                // Another device of this person is in it already, because it called or answered.
                let there = self.places[room].beats.iter().any(|(d, (b, t))| {
                    b.voice.is_some()
                        && t.elapsed() < STALE
                        && self.known.get(d).is_some_and(|k| k.person == self.me.id)
                });
                if let Some(w) = who
                    && new
                    && !there
                    && !crossed
                    && !self.is_blocked(&w)
                    && !v.watching
                    && !self.calls.rings.contains_key(&w)
                {
                    self.calls.rings.insert(w, (v.call, Instant::now()));
                    self.tell(Event::Ringing { who: w, on: true });
                    self.program_rings(room, &w);
                }
            }
            (None, Some(m)) if direct && m.met && !elsewhere => {
                // The other one hung up.
                self.leave_voice();
            }
            (None, None) if direct => self.stop_ringing(room),
            _ => {}
        }
        Ok(())
    }

    // ---- the call's keys ----

    /// A link got better or worse, so some things may have to go another way.
    pub fn on_way(&mut self) {
        if self.calls.mine.is_some() || self.calls.host.is_some() {
            self.set_routes();
        }
    }

    pub fn on_call_msg(&mut self, d: &Hash, room: Hash, call: Hash, msg: CallMsg) -> Res {
        let Some(list) = self.list(&room) else { return Ok(()) };
        if list.device(d).is_none() {
            return Ok(());
        }
        let mine = self.calls.mine.as_mut().filter(|m| m.room == room && m.call.id == call);
        // Whoever has no link to someone who wants to come in asks this device for the package.
        let ways = &mut self.calls.ways;
        match &msg {
            CallMsg::Ask { package, .. } if !ways.iter().any(|w| w.0 == *package) => {
                ways.push_back((*package, *d, HashSet::new()));
                if ways.len() > 50 {
                    ways.pop_front();
                }
            }
            CallMsg::Want(h) if mine.as_ref().is_none_or(|m| !m.call.has(h)) => {
                if let Some((_, from, who)) = ways.iter_mut().find(|w| w.0 == *h && w.1 != *d) {
                    who.insert(*d);
                    let from = *from;
                    self.send(&from, &Wire::Call { room, call, msg });
                }
                return Ok(());
            }
            CallMsg::Package(_) => {
                let name = msg.name();
                let who = ways.iter_mut().find(|w| w.0 == name).map(|w| std::mem::take(&mut w.2)).unwrap_or_default();
                if !who.is_empty() {
                    self.share_call(&room, call, &who, msg.clone());
                }
            }
            _ => {}
        }
        match self.calls.mine.as_mut().filter(|m| m.room == room && m.call.id == call) {
            Some(m) => {
                if let Err(e) = m.call.receive(call_cx!(self, list), d, msg) {
                    tracing::debug!("something about a call made no sense: {e}");
                }
                self.drain_call(Some(d))?;
            }
            None if matches!(msg, CallMsg::Has(..) | CallMsg::Want(_) | CallMsg::Package(_)) => {}
            None if matches!(msg, CallMsg::Hand(..)) => {
                if let CallMsg::Hand(to, msg) = msg {
                    self.share_call(&room, call, &to.into_iter().collect(), *msg);
                }
            }
            None => {
                // Whoever isn't in the call passes it on, for those in it who have no link to each other.
                let h = Hash::of("warble call pass", &[&pack(&msg)]);
                if self.calls.seen.contains(&h) {
                    return Ok(());
                }
                self.calls.seen.push_back(h);
                if self.calls.seen.len() > 400 {
                    self.calls.seen.pop_front();
                }
                if self.talkers(&room).iter().any(|(_, v)| v.call == call) {
                    self.pass_on(&room, call, msg, d);
                }
            }
        }
        Ok(())
    }

    /// Does what the call asks for. If that comes from a message, `from` is who sent it.
    fn drain_call(&mut self, from: Option<&Hash>) -> Res {
        let Some(m) = &mut self.calls.mine else { return Ok(()) };
        let (room, id, outs) = (m.room, m.call.id, m.call.take());
        for o in outs {
            match o {
                CallOut::Send(to, msg) => self.send_call(&room, id, to, msg),
                CallOut::Share(to, msg) => self.share_call(&room, id, &to.into_iter().collect(), msg),
                CallOut::Pass(msg) => {
                    if let Some(d) = from {
                        self.pass_on(&room, id, msg, d);
                    }
                }
                CallOut::Speak => {
                    self.hub.speak();
                    if let Some(m) = &mut self.calls.mine {
                        m.old = false;
                    }
                    self.set_routes();
                }
                CallOut::There => self.set_routes(),
                CallOut::Keys { wait, removed } => {
                    let Some(m) = &mut self.calls.mine else { continue };
                    m.old = wait && (removed || m.old);
                    if let Some((place, base)) = m.call.media() {
                        let at = (0..4096).filter_map(|i| Some((i, m.call.at(i)?))).collect();
                        m.met |= m.call.who().len() > 1;
                        self.hub.set_call(id, place, base, at, wait, removed);
                    }
                    self.set_routes();
                    // Whoever came in with these keys can't open what was sealed with the ones before.
                    self.tell_title(&room);
                }
                CallOut::Who => {
                    self.dirty.rooms.insert(room);
                    // Someone who came into the call may have missed what was said before.
                    self.calls.new_faces = true;
                    self.set_routes();
                }
            }
        }
        Ok(())
    }

    /// Those in a call who aren't this device: whoever says so, and whoever has its keys. Two sides that lost each other
    /// still have to hear of it, and so has someone who hasn't said yet that they are in it.
    fn inside(&self, room: &Hash, call: &Hash) -> HashSet<Hash> {
        let mut all: HashSet<Hash> =
            self.voices(room).into_iter().filter(|(_, v)| v.call == *call).map(|(d, _)| d).collect();
        if let Some(m) = self.calls.mine.as_ref().filter(|m| m.call.id == *call) {
            all.extend(m.call.who());
        }
        all.remove(&self.me.device);
        all
    }

    /// Sends something about a call to one device, or to everyone in it that this device has a link to, and to those who
    /// can pass it on.
    fn send_call(&self, room: &Hash, call: Hash, to: Option<Hash>, msg: CallMsg) {
        let Some(d) = to else { return self.share_call(room, call, &self.inside(room, &call), msg) };
        if self.net.link(&d).is_some() {
            return self.share_call(room, call, &HashSet::from([d]), msg);
        }
        if !msg.is_big() {
            // Someone has a link to them, and passes it on.
            let mut all = self.inside(room, &call);
            all.insert(d);
            return self.share_call(room, call, &all, msg);
        }
        // What is big only goes where it has to, over one of those in between.
        let msg = match msg {
            CallMsg::Hand(mut to, m) => {
                to.insert(0, d);
                CallMsg::Hand(to, m)
            }
            m => CallMsg::Hand(vec![d], Box::new(m)),
        };
        let linked = self.linked_in(room);
        let between = self.places.get(room).and_then(|p| p.room.between(&d).find(|b| linked.contains(b)).copied());
        if let Some(b) = between {
            self.share_call(room, call, &HashSet::from([b]), msg);
        }
    }

    fn share_call(&self, room: &Hash, call: Hash, who: &HashSet<Hash>, msg: CallMsg) {
        let linked = self.linked_in(room);
        let mut to: HashSet<Hash> = who.iter().filter(|d| self.net.link(d).is_some()).copied().collect();
        // For those without a link, one member in between is enough.
        for d in who.iter().filter(|d| !to.contains(d)).copied().collect::<Vec<_>>() {
            if let Some(p) = self.places.get(room) {
                to.extend(p.room.between(&d).find(|b| linked.contains(b)).copied());
            }
        }
        let w = Wire::Call { room: *room, call, msg };
        to.iter().for_each(|d| self.send(d, &w));
    }

    /// Passes something about a call on to those in it who have no link to whoever it came from. A link may also have died
    /// without anyone knowing yet, so two of those in the call pass it on to everyone. If it is big, they only say that
    /// they have it.
    fn pass_on(&self, room: &Hash, call: Hash, msg: CallMsg, from: &Hash) {
        let Some(p) = self.places.get(room) else { return };
        let inside = self.inside(room, &call);
        let theirs: HashSet<&Hash> = p.room.between(from).collect();
        let me = &self.me.device;
        let is_in = self.calls.mine.as_ref().is_some_and(|m| m.call.id == call);
        let spare = is_in && theirs.iter().filter(|d| **d < me && inside.contains(**d)).count() < 2;
        let linked = self.linked_in(room);
        let has = match &msg {
            CallMsg::Commit { count, .. } => Some(CallMsg::Has(msg.name(), *count)),
            // This is for one device only.
            CallMsg::Welcome { to, .. } => {
                let left: HashSet<Hash> =
                    to.iter().filter(|d| *d != me && *d != from && !theirs.contains(*d)).copied().collect();
                return self.share_call(room, call, &left, msg);
            }
            _ => None,
        };
        let has = has.map(|msg| Wire::Call { room: *room, call, msg });
        let (big, w) = (msg.is_big(), Wire::Call { room: *room, call, msg });
        for d in linked.iter().filter(|d| inside.contains(d) && *d != from) {
            if !theirs.contains(d) {
                self.send(d, &w);
            } else if spare && let Some(w) = has.as_ref().or((!big).then_some(&w)) {
                self.send(d, w);
            }
        }
    }

    /// Every other device that says it is in voice in a room.
    fn voices(&self, room: &Hash) -> Vec<(Hash, InVoice)> {
        self.voices_with_time(room).into_iter().map(|(d, v, _)| (d, v)).collect()
    }

    /// The same, with how many milliseconds ago each of them came in. Their clocks may differ from this one.
    fn voices_with_time(&self, room: &Hash) -> Vec<(Hash, InVoice, i64)> {
        let Some(p) = self.places.get(room) else { return vec![] };
        let list = p.room.list();
        let there = |d: &Hash, t: &Instant| *d != self.me.device && t.elapsed() < STALE && list.device(d).is_some();
        let all = p.beats.iter().filter(|(d, (_, t))| there(d, t));
        let ago = |b: &Beat, v: &InVoice, t: &Instant| {
            b.time.saturating_sub(v.since).saturating_add(t.elapsed().as_millis() as i64)
        };
        all.filter_map(|(d, (b, t))| b.voice.as_ref().map(|v| (*d, v.clone(), ago(b, v, t)))).collect()
    }

    /// Every other device in voice in a room.
    fn talkers(&self, room: &Hash) -> Vec<(Hash, InVoice)> {
        let mut out = self.voices_with_time(room);
        // For the call this device is in, only the keys say who is there, or that they are on the way.
        if let Some(m) = self.calls.mine.as_ref().filter(|m| m.room == *room && m.call.is_in()) {
            // If two changed the keys at once, some may be without others for a moment whom they still hear.
            let was_in =
                |d: &Hash| self.calls.inside.get(d).is_some_and(|t| t.elapsed() < APART) && !m.call.has_left(d);
            let waits = |d: &Hash| {
                (self.calls.apart.get(d).is_some_and(|(_, over)| !over) || was_in(d))
                    && self.net.link(d).is_some_and(|l| !l.is_silent())
            };
            let comes = |d: &Hash, ago: i64| ago < 5000 || m.call.is_asking(d) || waits(d);
            out.retain(|(d, v, ago)| v.call != m.call.id || m.call.who().contains(d) || comes(d, *ago));
        }
        let mut out: Vec<(Hash, InVoice)> = out.into_iter().map(|(d, v, _)| (d, v)).collect();
        out.sort_by_key(|(d, v)| (v.since, *d));
        out
    }

    /// Those who only seem to be in a call that this device isn't in, because their computer went off before they could say
    /// goodbye. Everyone who is still inside tells how many they are when that changes. This is only about what is shown:
    /// it may be wrong for a moment, and nobody's voice may get lost because of that.
    fn ghosts(&self, room: &Hash) -> HashSet<Hash> {
        let Some(p) = self.places.get(room) else { return HashSet::new() };
        let own = self.calls.mine.as_ref().filter(|m| m.call.is_in()).map(|m| m.call.id);
        let mut calls: HashMap<Hash, Vec<(Instant, u32, Hash)>> = HashMap::new();
        let mut out = HashSet::new();
        for (d, (b, t)) in &p.beats {
            let Some(v) = b.voice.as_ref().filter(|v| Some(v.call) != own) else { continue };
            if v.size > 0 {
                calls.entry(v.call).or_default().push((*t, v.size, *d));
            } else if t.elapsed() > ON_THE_WAY || t.elapsed() > MOMENT && self.is_lost(d) {
                out.insert(*d);
            }
        }
        for mut all in calls.into_values() {
            all.sort_unstable_by(|a, b| b.cmp(a));
            let (last, size, _) = all[0];
            let old = |t: &Instant| last.duration_since(*t) > MOMENT;
            out.extend(all.iter().skip(size as usize).filter(|(t, ..)| old(t)).map(|(.., d)| *d));
            // Nobody is left who could tell it.
            if all.iter().all(|(.., d)| out.contains(d) || self.is_lost(d)) {
                out.extend(all.iter().map(|(.., d)| *d));
            }
        }
        out
    }

    /// Everyone in the call who didn't say goodbye, if this device doesn't reach any of them. Then it is most likely its
    /// own line that is gone. They drop out of the call here after a while, but they don't seem to have left.
    pub fn cut_from(&self, room: &Hash) -> Vec<(Hash, InVoice)> {
        let Some(m) = self.calls.mine.as_ref().filter(|m| m.room == *room && m.call.is_in()) else { return vec![] };
        let Some(p) = self.places.get(room) else { return vec![] };
        // What they said last counts here however long ago it was. They will tell if they left since.
        let there = |d: &Hash, b: &Beat| *d != self.me.device && !b.bye && p.room.list().device(d).is_some();
        let all = p.beats.iter().filter(|(d, (b, _))| there(d, b));
        let all = all.filter_map(|(d, (b, _))| b.voice.as_ref().map(|v| (*d, v.clone())));
        let all: Vec<_> = all.filter(|(_, v)| v.call == m.call.id).collect();
        if all.iter().all(|(d, _)| self.is_lost(d)) { all } else { vec![] }
    }

    pub fn voice_view(&self, room: &Hash) -> Vec<(String, Vec<Talker>)> {
        let mut out: Vec<(String, Vec<Talker>)> = vec![(String::new(), vec![])];
        let mut all = self.talkers(room);
        let ghosts = self.ghosts(room);
        all.retain(|(d, _)| !ghosts.contains(d));
        let cut = self.cut_from(room);
        all.extend(cut.iter().filter(|(d, _)| !all.iter().any(|(x, _)| x == d)).cloned().collect::<Vec<_>>());
        all.extend(self.my_voice(room).map(|v| (self.me.device, v)));
        all.sort_by_key(|(d, v)| (v.since, *d));
        let mine = self.calls.mine.as_ref().filter(|m| m.room == *room);
        for (d, mut v) in all {
            // Those in the call know more about it than the room does.
            if let Some(s) = &mut v.shows
                && mine.is_some_and(|m| m.call.id == v.call)
                && let Some(t) = self.calls.titles.get(&d).filter(|t| t.call == v.call).and_then(|t| t.text.as_ref())
                && !t.is_empty()
            {
                s.title.clone_from(t);
            }
            let who = if d == self.me.device { self.me.id } else { self.known.get(&d).map_or(d, |k| k.person) };
            let t = Talker {
                who,
                mute: v.mute,
                deaf: v.deaf,
                quiet: d != self.me.device
                    && (cut.iter().any(|(x, _)| *x == d) || mine.is_some_and(|m| m.call.is_quiet(&d, clock()))),
                far: v.shows.is_some() && d != self.me.device && self.is_far(room, &d),
                unfit: v.shows.is_some() && d != self.me.device && !self.fits(room, &d),
                shows: v.shows,
                watches: v.watches.into_keys().collect(),
                watching: v.watching,
            };
            let side = clean(&v.side, 32);
            match out.iter_mut().find(|(s, _)| *s == side) {
                Some((_, l)) => match l.iter_mut().find(|x| x.who == who) {
                    // The device they talk on says more than one that only shows a stream.
                    Some(x) if x.watching && !t.watching => {
                        let more = std::mem::replace(x, t);
                        x.watches.extend(more.watches);
                    }
                    Some(x) => x.watches.extend(t.watches),
                    None => l.push(t),
                },
                None => out.push((side, vec![t])),
            }
        }
        if let Some(m) = mine {
            let has = |d: &Hash| m.call.who().contains(d);
            let mut unsaid = self.calls.unsaid.shown(has, |d| m.call.is_leaving(d), Instant::now());
            unsaid.sort_unstable();
            for d in unsaid {
                let who = self.known.get(&d).map_or(d, |k| k.person);
                if !out.iter().any(|(_, l)| l.iter().any(|t| t.who == who)) {
                    out[0].1.push(Talker {
                        who,
                        mute: false,
                        deaf: false,
                        quiet: false,
                        shows: None,
                        far: false,
                        unfit: false,
                        watches: vec![],
                        watching: true,
                    });
                }
            }
        }
        out
    }

    /// Whether a device tells that it is in this call.
    fn says_in(&self, room: &Hash, d: &Hash, call: &Hash) -> bool {
        let beat = self.places.get(room).and_then(|p| p.beats.get(d));
        beat.is_some_and(|(b, t)| t.elapsed() < STALE && b.voice.as_ref().is_some_and(|v| v.call == *call))
    }

    // ---- which way ----

    /// How many devices in one call this one only gets through to over a public relay.
    fn most_far(&self) -> usize {
        let mut each: HashMap<Hash, usize> = HashMap::new();
        for (d, v) in self.places.keys().flat_map(|r| self.talkers(r)) {
            if self.net.link(&d).is_some_and(|l| l.is_public()) {
                *each.entry(v.call).or_default() += 1;
            }
        }
        each.into_values().max().unwrap_or(0)
    }

    /// How good a host this device would be: whether others can reach it, whether it hangs on a cable and a power plug,
    /// and how much it is known to upload without trouble. Nobody picks one that is no help.
    pub fn host_score(&self) -> u32 {
        if !self.helps.forward {
            return 0;
        }
        if self.calls.mine.as_ref().is_some_and(|m| m.weak >= WEAK) {
            return NO_HELP;
        }
        // A public relay gives each device a small share. A host sends every voice to each of them, which is more than fits,
        // while everyone's own share is enough for their own voice.
        if self.most_far() > 1 {
            return NO_HELP;
        }
        if self.is_poor() || self.is_over() {
            return POOR;
        }
        let links = self.net.links();
        let straight = links.iter().filter(|l| !l.is_relayed()).count() as u32;
        let all = 1
            + straight * 10
            + if self.ladder.open { 200 } else { 0 }
            + if self.account.bot.is_some() { 100 } else { 0 }
            + if self.host.place.wired { 60 } else { 0 }
            + if self.host.place.mains { 60 } else { 0 }
            + (self.host.upload / 50).min(200)
            + if links.iter().any(|l| l.delay() > Duration::from_millis(80)) { 0 } else { 50 };
        // To get through well to all of them counts more than anything else.
        (REACH * 100u32.saturating_sub(self.calls.bad[1])).max(POOR + 1) + all.min(REACH - 10)
    }

    /// Whether passing a call on takes more than this device may give to others.
    fn is_over(&self) -> bool {
        let most = self.helps.most;
        if most == 0 {
            return false;
        }
        let mut each: HashMap<Hash, u32> = HashMap::new();
        for r in self.places.keys() {
            for v in self.talkers(r).into_iter().map(|(_, v)| v).chain(self.my_voice(r)) {
                *each.entry(v.call).or_default() += 1;
            }
        }
        // Whoever is in a call or hosts one has nothing to do with the others.
        let own = [self.calls.mine.as_ref().map(|m| m.call.id), self.calls.host];
        if own.iter().any(Option::is_some) {
            each.retain(|id, _| own.contains(&Some(*id)));
        }
        let n = each.into_values().max().unwrap_or(0);
        self.calls.over.is_some_and(|t| t.elapsed() < OVER) || n.saturating_sub(1) * VOICES > most
    }

    /// Shares what this device may give to others between voices, streams and its relay. This is to be called about once a
    /// second.
    pub fn share_upload(&mut self) {
        let ([voices, streams], most) = (self.hub.passed(), self.helps.most);
        if most > 0 && voices > most {
            self.calls.over = Some(Instant::now());
        }
        // The relay always keeps a little, because it may be the only way to someone.
        let rest = most.saturating_sub(voices).saturating_sub(streams).max(most / 8);
        let relayed = self.limit_relay(rest);
        self.hub.set_relayed(relayed);
    }

    /// A link has just begun, maybe to someone in the same call.
    pub fn link_in_call(&mut self, d: &Hash) {
        if let Some(m) = &mut self.calls.mine {
            m.call.linked(d);
        }
    }

    /// Whether the way to most others has been a bad one in the last minute.
    fn is_poor(&self) -> bool {
        self.calls.poor.1.is_some_and(|t| t.elapsed() < Duration::from_secs(60))
    }

    /// Notices when the way to most others is a bad one, and not only the way to one of them.
    fn look_at_line(&mut self) {
        let links = self.net.links();
        let long = Duration::from_millis;
        let poor = |l: &&Link| l.is_silent() || l.loss() > 0.03 || l.rtt() > long(200) || l.delay() > long(80);
        let bad = links.iter().filter(poor).count();
        let voices: HashSet<Hash> = self.places.keys().flat_map(|r| self.talkers(r)).map(|(d, _)| d).collect();
        let worse = |l: &&Link| l.is_silent() || l.loss() > 0.08 || l.rtt() > long(200) || l.delay() > long(120);
        let now = links.iter().filter(worse).filter(|l| voices.contains(&l.device())).count() as u32;
        self.calls.bad = [now, now.min(self.calls.bad[0])];
        let (n, last) = &mut self.calls.poor;
        *n = if mostly(links.len(), bad) { n.saturating_add(1) } else { 0 };
        if *n >= 2 {
            if last.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
                tracing::info!("this line is poor, so someone else passes a call on if they can");
            }
            *last = Some(Instant::now());
        }
        self.hub.set_poor(*n >= 2);
    }

    /// Learns what this device has to offer as a host. Its line is at least as fast as what went over it without anyone
    /// having to wait.
    pub fn look_at_host(&mut self) {
        // What goes to a computer in the same home says nothing about the line that leads out of it.
        let links: Vec<_> = self.net.links().into_iter().filter(|l| l.way() != warble_net::Way::Lan).collect();
        let sent: u64 = links.iter().map(warble_net::Link::sent).sum();
        let (was, at) = std::mem::replace(&mut self.host.sent, (sent, Instant::now()));
        let ms = at.elapsed().as_millis().max(1) as u64;
        // A link that closed took its count with it.
        let kbps = sent.saturating_sub(was) * 8 / ms;
        let calm = links.iter().all(|l| l.delay() < Duration::from_millis(80));
        if was > 0 && calm && kbps > u64::from(self.host.upload) {
            self.host.upload = kbps.min(1_000_000) as u32;
            let _ = self.store.set("upload", &self.host.upload);
        }
        if self.host.looked.is_none_or(|t| t.elapsed() > Duration::from_secs(120)) {
            self.host.looked = Some(Instant::now());
            let jobs = self.jobs.clone();
            tokio::task::spawn_blocking(move || {
                let place = warble_net::Place::look();
                jobs.run(move |n| n.host.place = place);
            });
        }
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
        let all = p.beats.iter().filter(|(d, (b, _))| b.host == Some(*call) && self.can_host(d, room));
        let mut all: Vec<(u32, Hash)> = all.map(|(d, (b, _))| (b.score, *d)).collect();
        if self.calls.host == Some(*call) {
            all.push((self.host_score(), self.me.device));
        }
        all.into_iter().max_by_key(|(s, d)| (*s, std::cmp::Reverse(*d))).map(|(_, d)| d)
    }

    /// Whether someone is there to pass a call on. In a call, a sign of life also comes over others, so nobody else takes
    /// over only because one of them has lost their link to the host.
    fn can_host(&self, d: &Hash, room: &Hash) -> bool {
        // Whoever was removed gets nothing more to pass on, and the others don't wait for them.
        if self.places.get(room).is_none_or(|p| p.room.list().device(d).is_none()) {
            return false;
        }
        let there = self.places.get(room).and_then(|p| p.beats.get(d));
        let call = self.calls.mine.as_ref().filter(|m| m.room == *room && m.call.who().contains(d)).map(|m| &m.call);
        let call = call.filter(|c| !c.is_leaving(d));
        there.is_some_and(|(b, t)| !b.bye && t.elapsed() < STALE)
            && match call {
                // Nobody gets the voices who can hear them and doesn't say so.
                Some(c) => !c.is_quiet(d, clock()) && self.says_in(room, d, &c.id),
                None => self.net.link(d).is_none_or(|l| !l.is_silent()),
            }
    }

    /// Takes over a large call that nobody hosts, if this device is the best one for it.
    fn run_for_host(&mut self) {
        let mut large: Vec<(Hash, Hash)> = vec![];
        for id in self.places.keys() {
            // How many are in each call, and whether someone's line is too weak to send to all of them.
            let mut each: HashMap<Hash, (usize, bool)> = HashMap::new();
            for v in self.talkers(id).into_iter().map(|(_, v)| v).chain(self.my_voice(id)) {
                let e = each.entry(v.call).or_default();
                *e = (e.0 + 1, e.1 || v.weak);
            }
            let need = |n: usize, weak: bool| n > self.crowd || weak && n > 2;
            large.extend(each.into_iter().filter(|(_, (n, weak))| need(*n, *weak)).map(|(c, _)| (*id, c)));
        }
        let mut host = None;
        for (room, call) in large {
            let now = self.host_of(&room, &call);
            if now.is_some_and(|d| d != self.me.device) {
                continue;
            }
            let p = &self.places[&room];
            let best = p.beats.iter().filter(|(d, _)| self.can_host(d, &room)).map(|(_, (b, _))| b.score).max();
            let (score, told) = (self.host_score(), self.calls.told);
            // Whoever hosts goes on with it, unless it is too much for them and someone else can do it, or someone else
            // has been getting through to more of them for a while.
            let fewer = score > POOR && best.is_some_and(|b| b / REACH > score / REACH);
            if now == Some(self.me.device) {
                self.calls.fewer = if fewer { self.calls.fewer + 1 } else { 0 };
            }
            let fine = score > POOR && self.calls.fewer < 5;
            let stays = now == Some(self.me.device) && score > NO_HELP && (fine || best.is_none_or(|b| b <= score));
            if stays || now.is_none() && told > NO_HELP && best.is_none_or(|b| told >= b) {
                host = Some(call);
            }
        }
        if host != self.calls.host {
            tracing::info!(
                "this device {} a call on for the others",
                if host.is_some() { "passes" } else { "stops passing" }
            );
            self.calls.host = host;
            self.beat_soon();
            self.set_routes();
        }
    }

    /// Works out how each voice gets to each device in the call.
    pub fn set_routes(&mut self) {
        let people = self.known.iter().map(|(d, k)| (*d, k.person)).collect();
        self.hub.set_people(people);
        self.net.watch_closely(self.calls.mine.is_some() || self.calls.host.is_some());
        // What this device passes on for others.
        let mut fans = vec![];
        if let Some(call) = self.calls.host {
            let room = self.places.keys().find(|r| self.hosting(r) == Some(call)).copied();
            if let Some(r) = room {
                let mut all = self.talkers(&r);
                all.retain(|(_, v)| v.call == call);
                let person = |d: &Hash| self.known.get(d).map(|k| k.person);
                let mine = self.calls.mine.as_ref().filter(|m| m.call.id == call);
                let comes = |d: &Hash| mine.is_some_and(|m| m.call.is_coming(d));
                let mut f = Fan { call: tag(&call), ..Fan::default() };
                for (s, t) in &all {
                    let who = person(s).unwrap_or(*s);
                    let mut to = [vec![], vec![]];
                    for (d, v) in all.iter().filter(|(d, _)| d != s && !comes(d)) {
                        let kinds = hears(v, t, &who);
                        to.iter_mut().zip(kinds).filter(|(_, yes)| *yes).for_each(|(l, _)| l.push(*d));
                    }
                    f.hears.insert(tag(s), to);
                }
                fans.push(f);
            }
        }
        self.hub.set_fans(fans);
        let most = Some(self.helps.most).filter(|m| *m > 0);
        self.hub.set_helps(self.helps.forward, most);
        let rooms = match self.calls.room().and_then(|r| self.places.get_mut(&r)) {
            Some(p) => p.room.voices(cx!(self)),
            None => return,
        };
        let Some(m) = &self.calls.mine else { return };
        let now = Instant::now();
        self.calls.inside.extend(m.call.who().iter().map(|d| (*d, now)));
        self.calls.inside.retain(|d, _| !m.call.has_left(d));
        let Some(own) = self.my_voice(&m.room) else { return };
        let host = self.host_for(m);
        if host != self.calls.through {
            tracing::info!(
                "voices go {}",
                host.map_or("straight to everyone".into(), |h| format!("through {}", h.short()))
            );
        }
        let out = self.out_of(m);
        self.hub.cut_old(|d| self.was_taken_out(&m.room, d));
        // Whoever was removed has the keys of the call that this device speaks with until everyone has new ones. Until then it
        // speaks to each of the others alone, unless one of them sends everything to everyone.
        let stale = host.is_none() && (m.old || !out.is_empty());
        let rates: Vec<u32> = self.calls.shows.iter().flat_map(|s| &s.layers).map(|l| l.3).collect();
        let mut routes = vec![];
        let (mut seats, mut passes) = (BTreeMap::new(), HashMap::<_, HashSet<Hash>>::new());
        let all = self.talkers(&m.room);
        for (d, v) in &all {
            // Nobody gets anything who hasn't the keys of the call.
            let inside = m.call.who().contains(d) && !m.call.is_leaving(d) && !out.contains(d);
            for w in v.watches.keys().filter(|w| inside && own.watches.contains_key(w)) {
                let by =
                    all.iter().filter(|(b, x)| x.shows.is_some() && self.known.get(b).is_some_and(|k| k.person == *w));
                by.for_each(|(b, _)| _ = passes.entry(tag(b)).or_default().insert(*d));
            }
        }
        let mut apart = HashMap::new();
        for (d, v) in all {
            if v.call != m.call.id || m.call.is_leaving(&d) {
                continue;
            }
            let inside = m.call.who().contains(&d);
            // Whoever doesn't have the keys hears this device all the same, and the other way round.
            let lacks = stale || !m.call.hears(&d);
            let alone = lacks.then(|| self.between(&m.room, &d)).flatten();
            let (since, told) = self.calls.apart.get(&d).copied().unwrap_or((Instant::now(), false));
            let over = since.elapsed() >= APART;
            if lacks {
                apart.insert(d, (since, over));
            }
            if alone.is_some() && over && !told {
                let (call, d) = (m.call.id.short(), d.short());
                if inside {
                    tracing::warn!(
                        "call {call}: there are still no new keys, so voices to {d} go on with the old ones"
                    );
                } else {
                    tracing::warn!("call {call}: {d} never got the keys, so no voices go between the two any more");
                }
            }
            let alone = alone.filter(|_| !over);
            if !inside && alone.is_none() {
                continue;
            }
            let Some((path, _)) = self.path(&m.room, host, &d) else { continue };
            let who = self.known.get(&d).map_or(d, |k| k.person);
            let waits = alone.is_none() && m.call.is_coming(&d);
            let to = if waits { [false; 3] } else { hears(&v, &own, &self.me.id) };
            if let Some(want) = v.watches.get(&self.me.id).filter(|_| inside && own.shows.is_some())
                && let Some((way, false)) = self.path(&m.room, None, &d)
            {
                let via = if let Path::Via(f) = way { Some(f) } else { None };
                seats.insert(d, Seat { want: *want, via, helps: self.may_pass(&d) });
            }
            let straight = self.net.link(&d).is_some_and(|l| !l.is_relayed());
            let between = self.places.get(&m.room).filter(|_| !straight);
            routes.push(Route {
                to: d,
                path,
                between: between.map(|p| p.room.between(&d).copied().collect()).unwrap_or_default(),
                voice: to[Kind::Voice as usize],
                room: to[Kind::Room as usize],
                hears: hears(&own, &v, &who),
                shown: own.watches.contains_key(&who),
                apart: alone,
            });
        }
        self.hub.set_routes(routes, rooms, out);
        self.hub.set_show(&seats, &rates, self.host.upload);
        self.hub.set_passes(if self.helps.forward { passes } else { HashMap::new() }, most, self.host.upload);
        self.calls.through = host;
        // Whoever has had their minute doesn't get another one only because they say something new.
        let still = self.voices(&m.room);
        let ended = |(d, x): (&Hash, &(Instant, bool))| {
            (x.1 && still.iter().any(|(s, v)| s == d && v.call == m.call.id) && !m.call.hears(d)).then_some((*d, *x))
        };
        let ended: Vec<_> = self.calls.apart.iter().filter_map(ended).collect();
        apart.extend(ended);
        self.calls.apart = apart;
    }

    /// Who has the keys of the call and was taken out of the room. Someone who isn't known here yet is only new.
    fn out_of(&self, m: &Mine) -> HashSet<Hash> {
        m.call.who().iter().filter(|d| self.was_taken_out(&m.room, d)).copied().collect()
    }

    fn was_taken_out(&self, room: &Hash, d: &Hash) -> bool {
        self.places.get(room).is_some_and(|p| p.room.list().device(d).is_none() && p.room.members().device(d).is_some())
    }

    /// The epoch of the room that a voice for one device can be sealed with, if there is a link straight to it.
    fn between(&self, room: &Hash, d: &Hash) -> Option<Hash> {
        self.net.link(d).filter(|l| !l.is_silent() && !l.is_old())?;
        self.places.get(room)?.room.shares(d)
    }

    /// The member who sends everything to everyone in this device's call, if there is one and it is another.
    fn host_for(&self, m: &Mine) -> Option<Hash> {
        let near = |h: &Hash| self.net.link(h).is_some_and(|l| !l.is_silent());
        self.host_of(&m.room, &m.call.id).filter(|h| *h != self.me.device && near(h))
    }

    /// The way to another device in the same call, and whether a public relay is part of it. Those carry no streams.
    fn path(&self, room: &Hash, host: Option<Hash>, d: &Hash) -> Option<(Path, bool)> {
        let p = self.places.get(room)?;
        let is_far = |l: &Link, f: &Hash| l.is_public() || p.far.get(f).is_some_and(|(all, _)| all.contains(d));
        if let Some(h) = host.filter(|h| h != d) {
            return Some((Path::Host(h), self.net.link(&h).is_some_and(|l| is_far(&l, &h))));
        }
        let link = self.net.link(d);
        let straight = link.as_ref().is_some_and(|l| !l.is_relayed());
        let silent = |d: &Hash| self.net.link(d).is_none_or(|l| l.is_silent());
        if straight && !silent(d) {
            return Some((Path::Direct, false));
        }
        let between = p.room.between(d).filter(|f| self.may_pass(f) && !silent(f));
        let all = between.filter_map(|f| self.net.link(f).map(|l| (is_far(&l, f), l.is_relayed(), l.rtt(), *f)));
        around(link.map(|l| l.is_public()), all)
    }

    /// Whether every way to a device needs a public relay.
    fn is_far(&self, room: &Hash, d: &Hash) -> bool {
        self.path(room, None, d).is_some_and(|(_, far)| far)
    }

    /// Whether this version can show the streams of a device.
    fn fits(&self, room: &Hash, d: &Hash) -> bool {
        self.places.get(room).and_then(|p| p.packing.get(d)).is_some_and(|(n, _)| *n == PACKING)
    }

    /// Those in voice in a room that this device only reaches through a public relay.
    fn far_in(&self, room: &Hash) -> Vec<Hash> {
        let all = self.talkers(room).into_iter().map(|(d, _)| d);
        all.filter(|d| self.net.link(d).is_some_and(|l| l.is_public())).collect()
    }

    /// Tells a room who they are, if there are any or were some until now.
    pub fn tell_far(&mut self, room: &Hash) {
        let all = self.far_in(room);
        let was = if all.is_empty() { self.calls.far.remove(room) } else { self.calls.far.insert(*room, all.clone()) };
        if was.is_some() || !all.is_empty() {
            self.signal(room, &Signal::Far(all), false);
        }
    }

    pub fn on_far(&mut self, room: &Hash, from: Hash, all: Vec<Hash>) {
        let Some(p) = self.places.get_mut(room) else { return };
        let was = p.far.insert(from, (all.clone(), Instant::now())).map(|(was, _)| was).unwrap_or_default();
        if was != all {
            self.dirty.rooms.insert(*room);
            self.set_routes();
        }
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
        // Someone whose Warble crashed or whose computer went off says no goodbye. When they count as offline, a call
        // between two is over. Until then they may come back into it.
        // A device that was taken off doesn't come back.
        let still = self.calls.mine.as_ref().is_some_and(|m| {
            let list = self.places[&m.room].room.list();
            let there = |d: &Hash| *d != self.me.device && list.device(d).is_some();
            self.places[&m.room]
                .beats
                .iter()
                .any(|(d, (b, _))| there(d) && b.voice.as_ref().is_some_and(|v| v.call == m.call.id))
        });
        if let Some(m) = &mut self.calls.mine {
            let alone = m.met && m.call.who().len() < 2 && self.places[&m.room].is_direct();
            m.alone = if alone { m.alone.or_else(|| Some(Instant::now())) } else { None };
            if m.alone.is_some_and(|t| t.elapsed() > if still { STALE } else { MOMENT }) {
                self.leave_voice();
            }
        }
        let old: Vec<Hash> = self.calls.rings.iter().filter(|(_, r)| r.1.elapsed() > RING).map(|(w, _)| *w).collect();
        for who in old {
            if let Some((call, _)) = self.calls.rings.remove(&who) {
                self.calls.refused.insert(call);
            }
            self.tell(Event::Ringing { who, on: false });
        }
        if std::mem::take(&mut self.calls.new_faces)
            && let Some(room) = self.calls.room()
        {
            self.beat_in(&room, false);
        }
        let due: Vec<Hash> = self.calls.news.iter().filter(|(_, t)| **t <= Instant::now()).map(|(r, _)| *r).collect();
        for room in due {
            self.calls.news.remove(&room);
            self.beat_in(&room, true);
        }
        self.open_titles();
        // Once a second it is looked at anyway, because someone may have fallen silent.
        if std::mem::take(&mut self.calls.news_of_others) || self.is_second() {
            self.go_to_best()?;
        }
        if let Some(room) = self.calls.room()
            && let Some(list) = self.list(&room)
        {
            let cx = call_cx!(self, list);
            if let Some(m) = &mut self.calls.mine {
                let links = self.net.links();
                let late = links.iter().map(|l| (l.device(), l.delay().as_millis() as i64));
                let slow = links.iter().filter(|l| l.is_public()).map(warble_net::Link::device);
                m.call.set_late(late.filter(|(_, ms)| *ms > 300).collect(), slow.collect());
                m.call.tick(cx)?;
            }
            self.drain_call(None)?;
        }
        if self.is_second() {
            self.hub.look();
            self.look_at_line();
            let (weak, poor) = (self.hub.is_weak(), self.is_poor());
            let (mut soon, mine) = (false, self.calls.mine.as_mut());
            if let Some(m) = mine {
                let (since, times) = &mut m.weakened;
                if m.weak < WEAK {
                    m.weak = if weak { m.weak + 1 } else { 0 };
                    if m.weak == WEAK {
                        tracing::info!("this line is too weak to send to everyone in the call");
                        (*since, soon) = (Some(Instant::now()), true);
                    }
                } else if !poor && since.is_none_or(|t| t.elapsed() >= STRONGER * (1 << (*times).min(4))) {
                    tracing::info!("this line may be good enough again to send to everyone in the call");
                    *times += 1;
                    (m.weak, soon) = (0, true);
                }
            }
            if soon {
                self.beat_soon();
            }
            let (score, told) = (self.host_score(), self.calls.told);
            let old = self.beat_due.is_some_and(|t| t < Instant::now() + BEAT - Duration::from_secs(4));
            if self.calls.mine.is_some() && old && (score / REACH, score > POOR) != (told / REACH, told > POOR) {
                self.beat_soon();
            }
            self.run_for_host();
            for r in self.places.keys().copied().collect::<Vec<_>>() {
                if self.calls.far.get(&r).map_or(&[][..], |f| f) != self.far_in(&r) {
                    self.tell_far(&r);
                }
            }
            let mut unsaid = std::mem::take(&mut self.calls.unsaid);
            if let Some(m) = &self.calls.mine {
                let all = m.call.who().iter().filter(|d| **d != self.me.device).copied();
                unsaid.look(all, |d| self.says_in(&m.room, d, &m.call.id), Instant::now());
            } else {
                unsaid = Unsaid::default();
            }
            self.calls.unsaid = unsaid;
            if self.calls.mine.is_some() {
                self.set_routes();
                self.dirty.rooms.extend(self.calls.room());
            }
        }
        Ok(())
    }
}

/// The best way to a device without a straight link, and whether a public relay is part of it. `own` says whether the link
/// there goes over a public relay, if there is one. The others can pass things on: whether a public relay is part of the
/// way over them, whether the link to them is relayed, and how long it takes.
fn around(own: Option<bool>, others: impl Iterator<Item = (bool, bool, Duration, Hash)>) -> Option<(Path, bool)> {
    let best = others.min();
    match (best, own) {
        // A member who passes it on is better than any relay, where one lost packet holds up the rest.
        (Some((false, .., f)), _) => Some((Path::Via(f), false)),
        // One who needs a public relay for it is only better than nothing.
        (_, Some(public)) => Some((Path::Direct, public)),
        (Some((true, .., f)), None) => Some((Path::Via(f), true)),
        (None, None) => None,
    }
}

/// Which sounds of someone another person in the same call is to hear: their voice, what they say to the room, and the
/// sound of their stream.
fn hears(listener: &InVoice, talker: &InVoice, who: &Hash) -> [bool; 3] {
    let there = !listener.deaf && !listener.watching && !talker.watching;
    // From a side room, the room itself can be heard quietly by those who want to.
    let voice = listener.side == talker.side || talker.side.is_empty() && listener.hears;
    // What someone says to the whole room is for their own side room as well.
    let room = listener.side.is_empty() || listener.side == talker.side || listener.hears;
    [there && voice, there && room, talker.shows.is_some() && listener.watches.contains_key(who)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_device_leaves_when_another_one_joins() {
        let (a, b) = (Hash([1; 48]), Hash([2; 48]));
        assert!(later(&a, 100, &b, 60_000) && !later(&b, 60_000, &a, 100));
        // Both at once: they agree on who stays, also if each thinks that the other one was a little later.
        assert!(!later(&a, 0, &b, 300) && later(&b, 0, &a, 300));
        // A clock can claim anything.
        assert!(later(&a, i64::MIN, &b, i64::MAX) && !later(&a, i64::MAX, &b, i64::MIN));
    }

    #[test]
    fn nobody_listens_unseen() {
        let (a, b, start) = (Hash([1; 48]), Hash([2; 48]), Instant::now());
        let at = |s: u64| start + Duration::from_secs(s);
        let no = |_: &Hash| false;
        let mut u = Unsaid::default();
        // Both have the keys, and only one says so.
        u.look([a, b].into_iter(), |d| *d == a, at(0));
        assert!(u.shown(|_| true, no, at(4)).is_empty());
        assert_eq!(u.shown(|_| true, no, at(5)), [b]);
        // After a goodbye, the keys change a bit later. Whoever keeps them is shown all the same.
        assert!(u.shown(|_| true, |_| true, at(19)).is_empty());
        assert_eq!(u.shown(|_| true, |_| true, at(20)), [b]);
        // Leaving for a moment doesn't help.
        for s in 6..30 {
            u.look([b].into_iter().filter(|_| s % 4 == 0), no, at(s));
        }
        assert!(u.shown(no, no, at(30)).is_empty());
        assert_eq!(u.shown(|_| true, no, at(30)), [b]);
        // Now it says so itself.
        u.look([b].into_iter(), |_| true, at(31));
        assert!(u.shown(|_| true, no, at(60)).is_empty());
        // After a while away it is as if nothing had been.
        u.look([b].into_iter(), no, at(100));
        u.look([].into_iter(), no, at(161));
        u.look([b].into_iter(), no, at(162));
        assert!(u.shown(|_| true, no, at(163)).is_empty());
    }

    #[test]
    fn a_decline_only_ends_a_one_to_one_call() {
        // The caller leaves when the one person they rang turns it down before they have met.
        assert!(decline_makes_me_leave(true, true, false));
        // Not once they are already in the call together, and not for a call that isn't this device's.
        assert!(!decline_makes_me_leave(true, true, true));
        assert!(!decline_makes_me_leave(true, false, false));
        // In a room with sides a decline never removes anyone, whatever else is true.
        for my_call in [false, true] {
            for met in [false, true] {
                assert!(!decline_makes_me_leave(false, my_call, met), "a room decline must not remove anyone");
            }
        }
    }

    #[test]
    fn streams_go_around_public_relays() {
        let (a, b) = (Hash([1; 48]), Hash([2; 48]));
        let ms = Duration::from_millis;
        let way = |own, all: &[(bool, bool, Duration, Hash)]| around(own, all.iter().copied());
        // The quickest member who can pass everything on.
        assert_eq!(way(None, &[(false, false, ms(30), a), (false, false, ms(20), b)]), Some((Path::Via(b), false)));
        assert_eq!(way(Some(true), &[(true, false, ms(5), a), (false, true, ms(90), b)]), Some((Path::Via(b), false)));
        // One who only gets there over a public relay is no better than the link that is there already.
        assert_eq!(way(Some(false), &[(true, false, ms(5), a)]), Some((Path::Direct, false)));
        assert_eq!(way(Some(true), &[(true, false, ms(5), a)]), Some((Path::Direct, true)));
        assert_eq!(way(None, &[(true, false, ms(5), a)]), Some((Path::Via(a), true)));
        assert_eq!(way(None, &[]), None);
    }
}
