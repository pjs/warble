// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Voice and streams on their way between devices.
//!
//! None of it goes through the core's own thread, because nothing may hold up a voice. The core only says who is in the
//! call, what the keys are, and which way leads to whom. Everything a device sends is encrypted for the call first, so
//! whoever passes it on, a member or a relay, can't open it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::RecvStream;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use warble_crypto::media::{Base, Receiver, Sender};
use warble_crypto::{Hash, pack, unpack};
use warble_net::Net;

/// What a sound is.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum Kind {
    Voice = 0,
    /// Someone in a side room talks to the room.
    Room = 1,
    /// The sound of what someone shows.
    Sound = 2,
    Video = 3,
}

impl Kind {
    fn of(b: u8) -> Option<Self> {
        Some(match b {
            0 => Self::Voice,
            1 => Self::Room,
            2 => Self::Sound,
            3 => Self::Video,
            _ => return None,
        })
    }
}

/// How good a sound is: everything, with repair data, or little with repair data. For video, the sizes from large to
/// small.
pub const LEVELS: usize = 3;

/// One picture of a stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub level: u8,
    pub seq: u32,
    /// It needs none of those before it.
    pub key: bool,
    pub codec: u8,
    pub size: (u16, u16),
    /// When it was captured, in milliseconds since the stream began.
    pub at: u32,
    pub data: Vec<u8>,
}

/// Takes what the others in the call send. It is called from the network's threads, so it must not wait.
pub trait Sink: Send + Sync {
    fn sound(&self, from: &Hash, kind: Kind, level: u8, seq: u32, data: &[u8]);
    fn video(&self, from: &Hash, f: Frame);
    /// The call changed: who is in it now.
    fn call(&self, who: &[Hash]);
}

/// The way to one other device in the call.
#[derive(Clone, Debug, PartialEq)]
pub enum Path {
    Direct,
    /// Another member passes it on.
    Via(Hash),
    /// One member sends everything to everyone.
    Host(Hash),
}

/// Another device in the call, and what it wants to hear.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub to: Hash,
    pub path: Path,
    /// They are in the same voice or side room and listen.
    pub voice: bool,
    /// They listen to the room itself.
    pub room: bool,
    /// They watch this device's stream, at this level at best.
    pub watches: Option<u8>,
}

/// A call that this device passes on for others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fan {
    pub call: Tag,
    /// The devices that hear, each with where they are: the voice they hear and whose streams they watch.
    pub to: Vec<Hash>,
    pub watchers: HashMap<Tag, Vec<(Hash, u8)>>,
}

/// The first bytes of a hash, which are enough to tell the devices of a call apart.
pub type Tag = [u8; 8];

pub fn tag(h: &Hash) -> Tag {
    h.0[..8].try_into().expect("a hash is longer")
}

/// What the first byte of a packet says.
const FOR_YOU: u8 = 1;
const PASS_ON: u8 = 2;
const FAN_OUT: u8 = 3;
/// How well things arrive: from whom, for whom, and the best level the way can carry.
const WISH: u8 = 4;
/// A stream needs a picture that stands by itself.
const KEY: u8 = 5;

/// What is in front of the pictures of a stream, which each have a QUIC stream of their own.
#[derive(Serialize, Deserialize)]
struct About {
    call: Tag,
    /// Whose stream it is.
    by: Tag,
    level: u8,
    key: bool,
    to: To,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum To {
    You,
    Device(Tag),
    Everyone,
}

/// What stands in front of a sound once it is open.
const HEAD: usize = 8;

fn head(kind: Kind, level: u8, seq: u32, data: &[u8], pad: usize) -> Vec<u8> {
    let mut b = Vec::with_capacity(HEAD + data.len().max(pad));
    b.extend([kind as u8, level]);
    b.extend(seq.to_be_bytes());
    b.extend((data.len() as u16).to_be_bytes());
    b.extend(data);
    b.resize(HEAD + data.len().max(pad), 0);
    b
}

fn read_head(b: &[u8]) -> Option<(Kind, u8, u32, &[u8])> {
    let kind = Kind::of(*b.first()?)?;
    let seq = u32::from_be_bytes(b.get(2..6)?.try_into().ok()?);
    let n = u16::from_be_bytes(b.get(6..8)?.try_into().ok()?) as usize;
    Some((kind, b[1].min(LEVELS as u8 - 1), seq, b.get(HEAD..HEAD + n)?))
}

impl Frame {
    fn write(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(16 + self.data.len());
        b.extend([Kind::Video as u8, self.level, self.codec, u8::from(self.key)]);
        b.extend(self.seq.to_be_bytes());
        b.extend(self.at.to_be_bytes());
        b.extend(self.size.0.to_be_bytes());
        b.extend(self.size.1.to_be_bytes());
        b.extend(&self.data);
        b
    }

    fn read(b: &[u8]) -> Option<Self> {
        let h = b.get(..16)?;
        let four = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let two = |i: usize| u16::from_be_bytes([h[i], h[i + 1]]);
        (h[0] == Kind::Video as u8).then(|| Self {
            level: h[1].min(LEVELS as u8 - 1),
            codec: h[2],
            key: h[3] == 1,
            seq: four(4),
            at: four(8),
            size: (two(12), two(14)),
            data: b[16..].to_vec(),
        })
    }
}

/// How well sounds arrive from one other device.
struct Ear {
    first: u32,
    top: u32,
    got: u32,
    since: Instant,
    /// The best level the way carries, and how long things have been good.
    level: u8,
    good: u32,
    /// Who hands the packets over.
    by: Hash,
}

/// One device that watches this one.
struct Watcher {
    path: Path,
    level: u8,
    /// The best size they asked for.
    most: u8,
    queue: mpsc::Sender<(u8, bool, Bytes)>,
    /// Something got lost, so it waits for a picture that stands by itself.
    lost: bool,
    trouble: Instant,
}

struct InCall {
    id: Hash,
    tag: Tag,
    at: HashMap<u32, Hash>,
    routes: Vec<Route>,
    /// The level each listener gets of this device's voice.
    levels: HashMap<Hash, u8>,
    sounds: HashMap<Kind, Sender>,
    video: Option<Sender>,
    base: Base,
    place: u32,
    ears: HashMap<Hash, Ear>,
    watchers: HashMap<Hash, Watcher>,
    /// How many sizes the stream has.
    sizes: u8,
    keys_wanted: [bool; LEVELS],
    /// How long the sounds are that go through a relay. It only ever grows, so their size says nothing.
    pads: [usize; LEVELS],
    orders: HashMap<Hash, Order>,
}

/// Puts the pictures of one stream back in order.
#[derive(Default)]
struct Order {
    next: Option<u32>,
    level: u8,
    early: BTreeMap<u32, Frame>,
    since: Option<Instant>,
    asked: Option<Instant>,
}

#[derive(Default)]
struct State {
    me: Option<Hash>,
    net: Option<Net>,
    call: Option<InCall>,
    fans: Vec<Fan>,
    /// When each size of a stream last came by, for passing on the one that fits.
    sizes: HashMap<(Tag, Tag), [Option<Instant>; LEVELS]>,
    volumes: HashMap<Hash, u32>,
    hushed: HashSet<Hash>,
    people: HashMap<Hash, Hash>,
}

/// Everything about voice and streams that the network, the core and the sound card share.
#[derive(Default)]
pub struct Hub {
    s: Mutex<State>,
    keys: Mutex<Receiver>,
    sink: RwLock<Option<Arc<dyn Sink>>>,
    busy: AtomicBool,
}

impl Hub {
    fn state(&self) -> MutexGuard<'_, State> {
        self.s.lock().expect("nobody panics here")
    }

    fn sink(&self) -> Option<Arc<dyn Sink>> {
        self.sink.read().expect("nobody panics here").clone()
    }

    // ---- for the core ----

    pub fn start(&self, me: Hash, net: Net) {
        let mut s = self.state();
        *s = State { me: Some(me), net: Some(net), ..State::default() };
        *self.keys.lock().expect("nobody panics here") = Receiver::default();
    }

    pub fn stop(&self) {
        self.leave();
        self.state().net = None;
    }

    /// Whether this device is in a call or carries one, so that everything else has to wait.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }

    /// The keys of a call: this device's own place in it, and who has the others.
    pub fn set_call(&self, id: Hash, place: u32, base: Base, at: HashMap<u32, Hash>) {
        self.keys.lock().expect("nobody panics here").rekey(base.clone(), Instant::now());
        let mut s = self.state();
        let who: Vec<Hash> = at.values().copied().collect();
        match &mut s.call {
            Some(c) if c.id == id => {
                c.at = at;
                if c.place == place {
                    let all = c.sounds.values_mut().chain(&mut c.video);
                    all.for_each(|x| {
                        let _ = x.rekey(base.clone());
                    });
                } else {
                    c.sounds.clear();
                    c.video = None;
                }
                (c.base, c.place) = (base, place);
            }
            c => {
                *c = Some(InCall {
                    id,
                    tag: tag(&id),
                    at,
                    routes: vec![],
                    levels: HashMap::new(),
                    sounds: HashMap::new(),
                    video: None,
                    base,
                    place,
                    ears: HashMap::new(),
                    watchers: HashMap::new(),
                    sizes: 1,
                    keys_wanted: [false; LEVELS],
                    pads: [0; LEVELS],
                    orders: HashMap::new(),
                });
            }
        }
        self.busy.store(true, Ordering::Relaxed);
        drop(s);
        if let Some(k) = self.sink() {
            k.call(&who);
        }
    }

    pub fn leave(&self) {
        let mut s = self.state();
        s.call = None;
        self.busy.store(!s.fans.is_empty(), Ordering::Relaxed);
        drop(s);
        *self.keys.lock().expect("nobody panics here") = Receiver::default();
        if let Some(k) = self.sink() {
            k.call(&[]);
        }
    }

    pub fn set_routes(&self, routes: Vec<Route>, sizes: u8) {
        let mut s = self.state();
        let Some(net) = s.net.clone() else { return };
        let mine = tag(&s.me.unwrap_or(Hash::ZERO));
        let Some(c) = &mut s.call else { return };
        c.sizes = sizes.clamp(1, LEVELS as u8);
        if c.routes == routes {
            return;
        }
        c.watchers.retain(|d, w| routes.iter().any(|r| r.to == *d && r.watches.is_some() && r.path == w.path));
        for r in &routes {
            let Some(most) = r.watches else { continue };
            if let Some(w) = c.watchers.get_mut(&r.to) {
                if w.most != most {
                    (w.most, w.level, w.lost) = (most, most, true);
                    c.keys_wanted[usize::from(most)] = true;
                }
                continue;
            }
            // Only a few pictures wait for each of them, so a stream never falls behind.
            let (queue, take) = mpsc::channel(4);
            tokio::spawn(send_pictures(net.clone(), c.tag, mine, r.clone(), take));
            let w = Watcher { path: r.path.clone(), level: most, most, queue, lost: true, trouble: Instant::now() };
            c.watchers.insert(r.to, w);
            c.keys_wanted[usize::from(most)] = true;
        }
        c.routes = routes;
    }

    pub fn set_fans(&self, fans: Vec<Fan>) {
        let mut s = self.state();
        self.busy.store(s.call.is_some() || !fans.is_empty(), Ordering::Relaxed);
        s.sizes.retain(|(c, _), _| fans.iter().any(|f| f.call == *c));
        s.fans = fans;
    }

    pub fn set_people(&self, people: HashMap<Hash, Hash>) {
        self.state().people = people;
    }

    pub fn linked(&self, _: &Hash, _: bool) {}

    pub fn volume(&self, who: &Hash, percent: u32) {
        self.state().volumes.insert(*who, percent);
    }

    pub fn hush(&self, who: &Hash, yes: bool) {
        let mut s = self.state();
        if yes {
            s.hushed.insert(*who);
        } else {
            s.hushed.remove(who);
        }
    }

    /// How loud a device is to be, where 1 is as it came.
    pub fn gain(&self, device: &Hash) -> f32 {
        let s = self.state();
        let Some(who) = s.people.get(device) else { return 1.0 };
        if s.hushed.contains(who) { 0.0 } else { s.volumes.get(who).copied().unwrap_or(100) as f32 / 100.0 }
    }

    pub fn person(&self, device: &Hash) -> Option<Hash> {
        self.state().people.get(device).copied()
    }

    // ---- for the sound card and the screen ----

    pub fn listen(&self, sink: Option<Arc<dyn Sink>>) {
        *self.sink.write().expect("nobody panics here") = sink;
    }

    /// Which levels of a kind of sound someone needs right now.
    pub fn wanted(&self, kind: Kind) -> [bool; LEVELS] {
        let s = self.state();
        let mut out = [false; LEVELS];
        let Some(c) = &s.call else { return out };
        for r in c.routes.iter().filter(|r| r.hears(kind)) {
            out[usize::from(c.level_for(r))] = true;
        }
        out
    }

    /// Sends one piece of sound at one level to whoever gets that level.
    pub fn send_sound(&self, kind: Kind, level: u8, seq: u32, data: &[u8]) {
        let mut s = self.state();
        let Some(net) = s.net.clone() else { return };
        let Some(c) = &mut s.call else { return };
        let to: Vec<Route> = c.routes.iter().filter(|r| r.hears(kind) && c.level_for(r) == level).cloned().collect();
        if to.is_empty() {
            return;
        }
        let l = usize::from(level);
        c.pads[l] = c.pads[l].max(data.len()).max(64);
        let (pad, base, place) = (c.pads[l], c.base.clone(), c.place);
        if let std::collections::hash_map::Entry::Vacant(e) = c.sounds.entry(kind)
            && let Ok(x) = Sender::new(base, place)
        {
            e.insert(x);
        }
        let Some(seal) = c.sounds.get_mut(&kind) else { return };
        // The same bytes go to everyone, except that the ones for a relay are all equally long.
        let mut plain: Option<Vec<u8>> = None;
        let mut padded: Option<Vec<u8>> = None;
        let mut hosts = vec![];
        for r in &to {
            let next = match &r.path {
                Path::Direct => r.to,
                Path::Via(d) | Path::Host(d) => *d,
            };
            let Some(link) = net.link(&next) else { continue };
            let sealed = if link.is_relayed() { &mut padded } else { &mut plain };
            if sealed.is_none() {
                let pad = if link.is_relayed() { pad } else { 0 };
                *sealed = seal.seal(&head(kind, level, seq, data, pad)).ok();
            }
            let Some(b) = sealed.as_deref() else { continue };
            let p = match &r.path {
                Path::Direct => [&[FOR_YOU][..], b].concat(),
                Path::Via(_) => [&[PASS_ON][..], &tag(&r.to), &[FOR_YOU], b].concat(),
                Path::Host(d) => {
                    if hosts.contains(d) {
                        continue;
                    }
                    hosts.push(*d);
                    [&[FAN_OUT][..], &c.tag, &[level], b].concat()
                }
            };
            link.packet(p.into());
        }
    }

    /// Which sizes of this device's stream someone watches, and which of them need a picture that stands by itself.
    pub fn watched(&self) -> [(bool, bool); LEVELS] {
        let mut s = self.state();
        let mut out = [(false, false); LEVELS];
        let Some(c) = &mut s.call else { return out };
        for w in c.watchers.values() {
            out[usize::from(w.level)].0 = true;
        }
        for (o, k) in out.iter_mut().zip(&mut c.keys_wanted) {
            o.1 = o.0 && std::mem::take(k);
        }
        out
    }

    /// The stream of a device doesn't decode any more, so it has to start over with a picture that stands by itself.
    pub fn broken(&self, from: &Hash) {
        let mut s = self.state();
        let (Some(me), Some(net)) = (s.me, s.net.clone()) else { return };
        let Some(c) = &mut s.call else { return };
        let o = c.orders.entry(*from).or_default();
        if !o.may_ask(Instant::now()) {
            return;
        }
        let level = o.level;
        let route = c.routes.iter().find(|r| r.to == *from).map(|r| r.path.clone());
        drop(s);
        self.answer(&net, from, route.as_ref(), [&[KEY][..], &tag(&me), &[level]].concat());
    }

    pub fn send_video(&self, f: &Frame) {
        let mut s = self.state();
        let Some(c) = &mut s.call else { return };
        if !c.watchers.values().any(|w| w.level == f.level) {
            return;
        }
        if c.video.is_none() {
            c.video = Sender::new(c.base.clone(), c.place).ok();
        }
        let Some(b) = c.video.as_mut().and_then(|x| x.seal(&f.write()).ok()) else { return };
        let b = Bytes::from(b);
        let mut hosted = HashSet::new();
        for (d, w) in &mut c.watchers {
            if w.level != f.level || (w.lost && !f.key) {
                continue;
            }
            let host = c.routes.iter().find(|r| r.to == *d).and_then(|r| match r.path {
                Path::Host(h) => Some(h),
                _ => None,
            });
            if host.is_some_and(|h| !hosted.insert(h)) {
                continue;
            }
            if w.queue.try_send((f.level, f.key, b.clone())).is_ok() {
                w.lost = false;
                // After a while without trouble, a better picture is tried again.
                if w.level > w.most && w.trouble.elapsed() > Duration::from_secs(12) {
                    (w.level, w.lost, w.trouble) = (w.level - 1, true, Instant::now());
                    c.keys_wanted[usize::from(w.level)] = true;
                }
            } else {
                // It is too much for them. The next smaller size may fit.
                if !w.lost && w.trouble.elapsed() > Duration::from_secs(2) && w.level + 1 < c.sizes {
                    w.level += 1;
                }
                (w.lost, w.trouble) = (true, Instant::now());
                c.keys_wanted[usize::from(w.level)] = true;
            }
        }
    }

    // ---- for the network ----

    /// A packet came in.
    pub fn packet(&self, net: &Net, from: Hash, b: Bytes) {
        match b.first() {
            Some(&FOR_YOU) => self.sound(net, from, &b[1..]),
            Some(&PASS_ON) if b.len() > 9 => {
                let to: Tag = b[1..9].try_into().expect("it is eight long");
                // Only between devices that this one has a link to and knows.
                let next = net.links().into_iter().find(|l| tag(&l.device()) == to && l.device() != from);
                if let Some(l) = next {
                    l.packet(b.slice(9..));
                }
            }
            Some(&FAN_OUT) if b.len() > 10 => {
                let call: Tag = b[1..9].try_into().expect("it is eight long");
                let (level, rest) = (b[9], &b[10..]);
                let own = self.state().call.as_ref().is_some_and(|c| c.tag == call);
                let to: Vec<Hash> = {
                    let s = self.state();
                    let Some(f) = s.fans.iter().find(|f| f.call == call) else { return };
                    f.to.iter().filter(|d| **d != from).copied().collect()
                };
                if own {
                    self.sound(net, from, rest);
                }
                let _ = level;
                let p: Bytes = [&[FOR_YOU][..], rest].concat().into();
                for l in to.iter().filter_map(|d| net.link(d)) {
                    l.packet(p.clone());
                }
            }
            Some(&WISH) if b.len() == 10 => {
                let who: Tag = b[1..9].try_into().expect("it is eight long");
                let mut s = self.state();
                if let Some(c) = &mut s.call
                    && let Some(d) = c.at.values().find(|d| tag(d) == who).copied()
                {
                    c.levels.insert(d, b[9].min(LEVELS as u8 - 1));
                }
            }
            Some(&KEY) if b.len() == 10 => {
                let who: Tag = b[1..9].try_into().expect("it is eight long");
                let mut s = self.state();
                if let Some(c) = &mut s.call {
                    c.keys_wanted[usize::from(b[9]).min(LEVELS - 1)] = true;
                    c.watchers.iter_mut().filter(|(d, _)| tag(d) == who).for_each(|(_, w)| w.lost = true);
                }
            }
            _ => {}
        }
    }

    fn open(&self, sealed: &[u8]) -> Option<(Hash, Vec<u8>)> {
        let o = self.keys.lock().expect("nobody panics here").open(sealed, Instant::now()).ok()?;
        let s = self.state();
        Some((*s.call.as_ref()?.at.get(&o.from)?, o.frame))
    }

    fn sound(&self, net: &Net, by: Hash, sealed: &[u8]) {
        let Some((from, b)) = self.open(sealed) else { return };
        let Some((kind, level, seq, data)) = read_head(&b) else { return };
        if kind == Kind::Video {
            return;
        }
        if kind == Kind::Voice {
            self.judge(net, by, from, level, seq);
        }
        if let Some(k) = self.sink() {
            k.sound(&from, kind, level, seq, data);
        }
    }

    /// Works out how well someone's voice arrives, and tells them which level the way can carry.
    fn judge(&self, net: &Net, by: Hash, from: Hash, level: u8, seq: u32) {
        let mut s = self.state();
        let Some(me) = s.me else { return };
        let Some(c) = &mut s.call else { return };
        let now = Instant::now();
        let new = || Ear { first: seq, top: seq, got: 0, since: now, level: 0, good: 0, by };
        let e = c.ears.entry(from).or_insert_with(new);
        (e.top, e.got, e.by) = (e.top.max(seq), e.got + 1, by);
        // Two seconds are enough to tell, and a start after silence begins anew.
        if seq > e.top.saturating_add(500) || seq < e.first {
            *e = new();
            return;
        }
        if now - e.since < Duration::from_secs(2) {
            return;
        }
        let step = if level == 2 { 2 } else { 1 };
        let sent = ((e.top - e.first) / step + 1).max(1);
        let lost = 1.0 - (e.got as f32 / sent as f32).min(1.0);
        let slow = net.link(&by).is_some_and(|l| l.delay() > Duration::from_millis(120));
        let want = if lost > 0.12 || slow {
            2
        } else if lost > 0.015 {
            1
        } else {
            0
        };
        // It gets worse at once and better only after a while.
        if want >= e.level {
            (e.level, e.good) = (want, 0);
        } else {
            e.good += 1;
            if e.good >= 5 {
                (e.level, e.good) = (e.level - 1, 0);
            }
        }
        (e.first, e.top, e.got, e.since) = (seq + 1, seq + 1, 0, now);
        let wish = [&[WISH][..], &tag(&me), &[e.level]].concat();
        let route = c.routes.iter().find(|r| r.to == from).map(|r| r.path.clone());
        drop(s);
        self.answer(net, &from, route.as_ref(), wish);
    }

    /// Sends a short note back to a device in the call.
    fn answer(&self, net: &Net, to: &Hash, path: Option<&Path>, b: Vec<u8>) {
        match path {
            Some(Path::Via(d) | Path::Host(d)) => {
                if let Some(l) = net.link(d) {
                    l.packet([&[PASS_ON][..], &tag(to), &b].concat().into());
                }
            }
            _ => {
                if let Some(l) = net.link(to) {
                    l.packet(b.into());
                }
            }
        }
    }

    /// A stream came in: one picture of what someone shows, for this device or to be passed on.
    pub fn stream(self: Arc<Self>, net: Net, from: Hash, about: Vec<u8>, mut r: RecvStream) {
        let Ok(a) = unpack::<About>(&about) else { return };
        tokio::spawn(async move {
            let next: Vec<Hash> = match a.to {
                To::You => vec![],
                To::Device(t) => net.links().iter().map(|l| l.device()).filter(|d| tag(d) == t && *d != from).collect(),
                To::Everyone => {
                    let mut s = self.state();
                    let State { fans, sizes, .. } = &mut *s;
                    let fan = fans.iter().find(|f| f.call == a.call).and_then(|f| f.watchers.get(&a.by));
                    let Some(to) = fan.filter(|_| usize::from(a.level) < LEVELS) else { return };
                    let came = sizes.entry((a.call, a.by)).or_default();
                    came[usize::from(a.level)] = Some(Instant::now());
                    to.iter().filter(|(_, want)| fits(came, *want) == a.level).map(|(d, _)| *d).collect()
                }
            };
            let mut b = vec![];
            let all = tokio::time::timeout(Duration::from_secs(3), (&mut r).take(16 << 20).read_to_end(&mut b)).await;
            if !matches!(all, Ok(Ok(_))) {
                return;
            }
            let b = Bytes::from(b);
            for d in next {
                if let Some(l) = net.link(&d) {
                    let (b, about) = (b.clone(), pack(&About { to: To::You, ..a }));
                    tokio::spawn(async move {
                        let r = async {
                            let mut s = l.stream(&about, VIDEO).await?;
                            s.write_all(&b).await.map_err(std::io::Error::other)?;
                            let _ = s.finish();
                            Ok::<_, warble_net::Error>(())
                        };
                        let _ = tokio::time::timeout(Duration::from_millis(500), r).await;
                    });
                }
            }
            self.picture(&net, &b);
        });
    }

    fn picture(&self, net: &Net, sealed: &[u8]) {
        let Some((from, b)) = self.open(sealed) else { return };
        let Some(f) = Frame::read(&b) else { return };
        let mut s = self.state();
        let Some(me) = s.me else { return };
        let Some(c) = &mut s.call else { return };
        let level = f.level;
        let (ready, ask) = c.orders.entry(from).or_default().take(f, Instant::now());
        let route = c.routes.iter().find(|r| r.to == from).map(|r| r.path.clone());
        drop(s);
        if ask {
            self.answer(net, &from, route.as_ref(), [&[KEY][..], &tag(&me), &[level]].concat());
        }
        if let Some(k) = self.sink() {
            ready.into_iter().for_each(|f| k.video(&from, f));
        }
    }
}

/// Which size to pass on to someone who asked for one: that one, or else the next smaller one that is being sent.
fn fits(came: &[Option<Instant>; LEVELS], want: u8) -> u8 {
    let live = |l: &u8| came[usize::from(*l)].is_some_and(|t| t.elapsed() < Duration::from_secs(1));
    let want = want.min(LEVELS as u8 - 1);
    (want..LEVELS as u8).find(live).or_else(|| (0..want).rev().find(live)).unwrap_or(want)
}

/// Streams go after voice and before chat.
const VIDEO: i32 = 20;

impl Route {
    fn hears(&self, kind: Kind) -> bool {
        match kind {
            Kind::Voice => self.voice,
            Kind::Room => self.room,
            Kind::Sound | Kind::Video => self.watches.is_some(),
        }
    }
}

impl InCall {
    /// Whoever hosts sends one level on to everyone, so it is the one that the weakest of them can hear.
    fn level_for(&self, r: &Route) -> u8 {
        let one = |d: &Hash| self.levels.get(d).copied().unwrap_or(0);
        match &r.path {
            Path::Host(h) => {
                let all = self.routes.iter().filter(|x| x.path == Path::Host(*h));
                let mut levels: Vec<u8> = all.map(|x| one(&x.to)).collect();
                levels.sort_unstable();
                // One bad line doesn't spoil it for the others, so nine in ten decide.
                levels.get(levels.len() * 9 / 10).copied().unwrap_or(0)
            }
            _ => one(&r.to),
        }
    }
}

impl Order {
    /// Takes a picture in. Gives the ones that can be shown now, and whether to ask for one that stands by itself.
    fn take(&mut self, f: Frame, now: Instant) -> (Vec<Frame>, bool) {
        if f.key && (f.level != self.level || self.next.is_none_or(|n| f.seq >= n)) {
            // Everything before it is history.
            (self.level, self.next) = (f.level, Some(f.seq));
            self.early.retain(|s, x| *s > f.seq && x.level == f.level);
        }
        let Some(next) = self.next.filter(|_| f.level == self.level) else {
            return (vec![], self.may_ask(now));
        };
        if f.seq < next || self.early.len() > 120 {
            return (vec![], false);
        }
        self.early.insert(f.seq, f);
        let mut out = vec![];
        while let Some(f) = self.next.and_then(|n| self.early.remove(&n)) {
            self.next = Some(f.seq + 1);
            out.push(f);
        }
        if self.early.is_empty() {
            self.since = None;
            return (out, false);
        }
        // One is missing. It gets a moment, then the stream goes on from the next that stands by itself.
        let since = *self.since.get_or_insert(now);
        if now - since > Duration::from_millis(150) {
            (self.next, self.since) = (None, None);
            self.early.clear();
            return (out, self.may_ask(now));
        }
        (out, false)
    }

    fn may_ask(&mut self, now: Instant) -> bool {
        let yes = self.asked.is_none_or(|t| now - t > Duration::from_millis(400));
        if yes {
            self.asked = Some(now);
        }
        yes
    }
}

/// Sends the pictures of a stream to one device, each on a QUIC stream of its own.
async fn send_pictures(net: Net, call: Tag, by: Tag, r: Route, mut take: mpsc::Receiver<(u8, bool, Bytes)>) {
    while let Some((level, key, b)) = take.recv().await {
        let (next, to) = match r.path {
            Path::Direct => (r.to, To::You),
            Path::Via(d) => (d, To::Device(tag(&r.to))),
            Path::Host(d) => (d, To::Everyone),
        };
        let Some(l) = net.link(&next) else { continue };
        // Pictures never go over a public relay.
        let about = pack(&About { call, by, level, key, to });
        let send = async {
            let mut s = l.stream(&about, VIDEO).await?;
            s.write_all(&b).await.map_err(std::io::Error::other)?;
            let _ = s.finish();
            Ok::<_, warble_net::Error>(())
        };
        // A picture that takes this long would only show the past.
        let _ = tokio::time::timeout(Duration::from_millis(400), send).await;
        // Once the line fills up, it is better to send less than to make the voices wait.
        while l.delay() > Duration::from_millis(80) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_come_back() {
        let b = head(Kind::Sound, 1, 77, b"abc", 20);
        assert_eq!(b.len(), HEAD + 20);
        assert_eq!(read_head(&b), Some((Kind::Sound, 1, 77, &b"abc"[..])));
        assert_eq!(read_head(&b[..5]), None);
        let f = Frame { level: 2, seq: 9, key: true, codec: 1, size: (1920, 1080), at: 5, data: vec![1, 2, 3] };
        assert_eq!(Frame::read(&f.write()), Some(f));
    }

    #[test]
    fn pictures_come_in_order() {
        let f = |seq, key| Frame { seq, key, ..Frame::default() };
        let now = Instant::now();
        let seqs = |l: Vec<Frame>| l.iter().map(|f| f.seq).collect::<Vec<_>>();
        let mut o = Order::default();
        let (out, ask) = o.take(f(4, false), now);
        assert!(out.is_empty() && ask, "it starts with one that stands by itself");
        assert_eq!(seqs(o.take(f(5, true), now).0), [5]);
        assert!(o.take(f(7, false), now).0.is_empty());
        assert_eq!(seqs(o.take(f(6, false), now).0), [6, 7]);
        assert!(o.take(f(9, false), now).0.is_empty());
        let later = now + Duration::from_millis(500);
        assert!(o.take(f(10, false), later).1, "one that doesn't come is given up");
        assert_eq!(seqs(o.take(f(11, true), later).0), [11]);
    }
}
