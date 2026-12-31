// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Voice and streams on their way between devices.
//!
//! None of it goes through the core's own thread, because nothing may hold up a voice. The core only says who is in the
//! call, what the keys are, and which way leads to whom. Everything a device sends is encrypted for the call first, so
//! whoever passes it on, a member or a relay, can't open it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::RecvStream;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use warble_crypto::media::{Base, Receiver, Sender};
use warble_crypto::{Hash, pack, unpack};
use warble_net::{Link, Net};

use crate::wire::Want;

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

/// The format that everyone plays. Others have numbers of their own, which only `warble-screen` knows.
pub const H264: u8 = 1;

/// What the people who watch one size of a stream need.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Watched {
    pub on: bool,
    /// Someone needs a picture that stands by itself.
    pub key: bool,
    /// The formats that all of them can play apart from H.264.
    pub plays: u8,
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
    /// They watch this device's stream, and how they want it.
    pub watches: Option<Want>,
    /// Which kinds of sound from them are meant for this device: voice, the room, and a stream's.
    pub hears: [bool; 3],
    /// This device watches them.
    pub shown: bool,
}

/// A call that this device passes on for others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fan {
    pub call: Tag,
    /// Who is to hear each device: its voice, what it says to the room, and the sound of its stream.
    pub hears: HashMap<Tag, [Vec<Hash>; 3]>,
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
/// One for everyone who is to hear it: the call, the level, the kind, and whether the host itself is among them.
const FAN_OUT: u8 = 3;
/// How well things arrive: from whom, for whom, and the best level the way can carry.
const WISH: u8 = 4;
/// A stream needs a picture that stands by itself.
const KEY: u8 = 5;
/// Like `PASS_ON`, for the sound of a stream. It doesn't go over a public relay, and only this tells that it is one.
const PASS_STREAM: u8 = 6;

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
    /// All who watch, and whether the host itself is one of them.
    Everyone(bool),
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
    /// The unit that comes after the newest packet, and whether silence follows it.
    next: u32,
    quiet: bool,
    got: u32,
    lost: u32,
    since: Instant,
    /// The best level the way carries, and how long things have been good.
    level: u8,
    good: u32,
    /// Who hands the packets over.
    by: Hash,
}

impl Ear {
    fn new(by: Hash) -> Self {
        Self { next: 0, quiet: true, got: 0, lost: 0, since: Instant::now(), level: 0, good: 0, by }
    }

    /// Counts a packet that holds this many units, and those that are missing before it. The numbers run on while
    /// someone is silent, so not every gap is a loss.
    fn take(&mut self, seq: u32, long: u32, last: bool) {
        self.got += 1;
        if seq < self.next && self.next - seq < 100 {
            // It was taken for lost.
            self.lost = self.lost.saturating_sub(1);
            return;
        }
        let gap = seq.saturating_sub(self.next) / long;
        if !self.quiet && gap <= 30 {
            self.lost += gap;
        }
        (self.next, self.quiet) = (seq.saturating_add(long), last);
    }

    /// Which level the way can carry, once there is enough to tell.
    fn judge(&mut self, slow: bool, now: Instant) -> Option<u8> {
        let all = self.got + self.lost;
        if now - self.since < Duration::from_secs(2) || all < 50 {
            return None;
        }
        let lost = self.lost as f32 / all as f32;
        let want = if lost > 0.12 || slow {
            2
        } else if lost > 0.015 {
            1
        } else {
            0
        };
        // It gets worse at once and better only after a while.
        if want >= self.level {
            (self.level, self.good) = (want, 0);
        } else {
            self.good += 1;
            if self.good >= 5 {
                (self.level, self.good) = (self.level - 1, 0);
            }
        }
        (self.got, self.lost, self.since) = (0, 0, now);
        Some(self.level)
    }
}

/// One device that watches this one.
struct Watcher {
    path: Path,
    level: u8,
    /// The best size they asked for.
    most: u8,
    plays: u8,
    queue: mpsc::Sender<Shot>,
    /// Something got lost, so it waits for a picture that stands by itself.
    lost: bool,
    /// The last one for them couldn't go out in time.
    late: bool,
    trouble: Instant,
    /// When it last got a smaller size.
    less: Option<Instant>,
}

impl Watcher {
    /// Notes whether a picture could go out, and picks the size of the next ones. Returns whether they have to start
    /// with one that stands by itself.
    fn after(&mut self, fine: bool, sizes: u8) -> bool {
        self.late = !fine;
        if fine {
            self.lost = false;
            // After a while without trouble, a better picture is tried again.
            let again = self.level > self.most && self.trouble.elapsed() > Duration::from_secs(12);
            if again {
                (self.level, self.lost, self.trouble) = (self.level - 1, true, Instant::now());
            }
            return again;
        }
        // It is too much for them. The next smaller size may fit.
        if self.less.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) && self.level + 1 < sizes {
            (self.level, self.less) = (self.level + 1, Some(Instant::now()));
        }
        (self.lost, self.trouble) = (true, Instant::now());
        true
    }
}

/// Whether it takes most of the ways, and not only one, that have trouble.
pub fn mostly(all: usize, bad: usize) -> bool {
    all > 1 && bad * 3 >= all * 2
}

/// Whether the pictures are too much for this device's own line.
fn too_much<'a>(watchers: impl Iterator<Item = &'a Watcher>) -> bool {
    let bad: Vec<bool> = watchers.filter(|w| w.path == Path::Direct).map(|w| w.late || w.level > w.most).collect();
    mostly(bad.len(), bad.iter().filter(|b| **b).count())
}

/// One picture on its way to someone who watches.
struct Shot {
    level: u8,
    key: bool,
    /// Whoever hosts the call watches, too.
    too: bool,
    data: Bytes,
}

struct InCall {
    id: Hash,
    tag: Tag,
    at: HashMap<u32, Hash>,
    routes: Vec<Route>,
    /// The level each listener gets of this device's voice.
    levels: HashMap<Hash, u8>,
    /// When this device last saw that only little fits through to someone.
    narrow: HashMap<Hash, Instant>,
    sounds: HashMap<Kind, Sender>,
    video: Option<Sender>,
    base: Base,
    place: u32,
    /// The keys that this device speaks with once everyone has them.
    next: Option<Base>,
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
    /// When each level of a sound or stream last came by, for passing on the one that fits.
    came: HashMap<(Tag, Tag, u8), [Option<Instant>; LEVELS]>,
    /// The level of a voice that someone else's line can carry, for passing on the right one.
    wishes: HashMap<(Hash, Tag), u8>,
    volumes: HashMap<Hash, u32>,
    hushed: HashSet<Hash>,
    people: HashMap<Hash, Hash>,
    /// The way to most others is a bad one.
    poor: bool,
}

impl State {
    /// Who gets this piece of a sound from the host. Everyone is to have it once, at the level that suits their line.
    fn listeners(&mut self, call: Tag, from: &Hash, kind: u8, level: u8) -> Vec<Hash> {
        let by = tag(from);
        let fan = self.fans.iter().find(|f| f.call == call).and_then(|f| f.hears.get(&by));
        let Some(to) = fan.and_then(|h| h.get(usize::from(kind))) else { return vec![] };
        let came = self.came.entry((call, by, kind)).or_default();
        came[usize::from(level)] = Some(Instant::now());
        let want = |d: &Hash| self.wishes.get(&(*d, by)).copied().unwrap_or(0);
        to.iter().filter(|d| *d != from && fits(came, want(d)) == level).copied().collect()
    }
}

/// Everything about voice and streams that the network, the core and the sound card share.
#[derive(Default)]
pub struct Hub {
    s: Mutex<State>,
    keys: Mutex<Receiver>,
    sink: RwLock<Option<Arc<dyn Sink>>>,
    busy: AtomicBool,
    /// How many files are on their way to someone else right now.
    pub(crate) gives: AtomicUsize,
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

    /// Whether someone else gets a file from this device right now.
    pub fn is_giving(&self) -> bool {
        self.gives.load(Ordering::Relaxed) > 0
    }

    /// Whether this device sends a call on to everyone in it.
    pub fn is_host(&self) -> bool {
        !self.state().fans.is_empty()
    }

    /// The keys of a call: this device's own place in it, and who has the others. If someone is `out` now, the keys before
    /// that don't count for long. As long as some don't have these, this device has to `wait` before it speaks with them.
    pub fn set_call(&self, id: Hash, place: u32, base: Base, at: HashMap<u32, Hash>, wait: bool, out: bool) {
        self.keys.lock().expect("nobody panics here").rekey(base.clone(), at.clone(), out, Instant::now());
        let mut s = self.state();
        let who: Vec<Hash> = at.values().copied().collect();
        match &mut s.call {
            Some(c) if c.id == id => {
                c.at = at;
                c.next = Some(base.clone());
                if c.place != place {
                    c.sounds.clear();
                    c.video = None;
                    (c.base, c.place) = (base, place);
                }
                if !wait {
                    c.speak();
                }
            }
            c => {
                *c = Some(InCall {
                    id,
                    tag: tag(&id),
                    at,
                    routes: vec![],
                    levels: HashMap::new(),
                    narrow: HashMap::new(),
                    sounds: HashMap::new(),
                    video: None,
                    base,
                    place,
                    next: None,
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

    /// Everyone has the last keys now.
    pub fn speak(&self) {
        if let Some(c) = &mut self.state().call {
            c.speak();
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
        // Whoever isn't watched any more may show something else the next time.
        c.orders.retain(|d, _| routes.iter().any(|r| r.to == *d && r.shown));
        c.watchers.retain(|d, w| routes.iter().any(|r| r.to == *d && r.watches.is_some() && r.path == w.path));
        for r in &routes {
            let Some(Want { level: most, plays }) = r.watches else { continue };
            if let Some(w) = c.watchers.get_mut(&r.to) {
                w.plays = plays;
                if w.most != most {
                    (w.most, w.level, w.lost) = (most, most, true);
                    c.keys_wanted[usize::from(most)] = true;
                }
                continue;
            }
            // Only a few pictures wait for each of them, so a stream never falls behind.
            let (queue, take) = mpsc::channel(4);
            tokio::spawn(send_pictures(net.clone(), c.tag, mine, r.clone(), take));
            let (path, trouble) = (r.path.clone(), Instant::now());
            let w = Watcher { path, level: most, most, plays, queue, lost: true, late: false, trouble, less: None };
            c.watchers.insert(r.to, w);
            c.keys_wanted[usize::from(most)] = true;
        }
        c.routes = routes;
    }

    pub fn set_fans(&self, fans: Vec<Fan>) {
        let mut s = self.state();
        self.busy.store(s.call.is_some() || !fans.is_empty(), Ordering::Relaxed);
        s.came.retain(|(c, ..), _| fans.iter().any(|f| f.call == *c));
        s.wishes.retain(|(_, t), _| fans.iter().any(|f| f.hears.contains_key(t)));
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
        let mut s = self.state();
        let mut out = [false; LEVELS];
        let net = s.net.clone();
        let Some(c) = &mut s.call else { return out };
        let to: Vec<Route> = c.routes.iter().filter(|r| r.hears(kind)).cloned().collect();
        for r in &to {
            out[usize::from(c.level_to(net.as_ref(), r))] = true;
        }
        out
    }

    pub fn set_poor(&self, yes: bool) {
        self.state().poor = yes;
    }

    /// Whose voices come much too late, because the way to them is jammed. None of it may be lost.
    pub fn late(&self) -> Vec<Hash> {
        let s = self.state();
        let (Some(net), Some(c)) = (&s.net, &s.call) else { return vec![] };
        let late = |r: &&Route| net.link(r.next()).is_some_and(|l| l.is_jammed());
        c.routes.iter().filter(|r| r.voice).filter(late).map(|r| r.to).collect()
    }

    /// Voices arrive badly from some devices, or well. Says whether this device's own line is to blame, and not that of
    /// a single one who hands all of them over.
    pub fn is_own_line(&self, voices: &[(Hash, bool)]) -> bool {
        let s = self.state();
        let by = |d: &Hash| s.call.as_ref().and_then(|c| c.ears.get(d)).map_or(*d, |e| e.by);
        let mut ways: HashMap<Hash, (usize, usize)> = HashMap::new();
        for (d, bad) in voices {
            let w = ways.entry(by(d)).or_default();
            *w = (w.0 + 1, w.1 + usize::from(*bad));
        }
        s.poor || mostly(ways.len(), ways.values().filter(|(n, bad)| bad * 2 > *n).count())
    }

    /// Whether this device's line is too weak to send its voice or its stream to everyone in the call. One of them with
    /// trouble may have a weak line themselves, but not most of them.
    pub fn is_weak(&self) -> bool {
        let s = self.state();
        let Some(c) = &s.call else { return false };
        let all = c.routes.iter().filter(|r| r.voice && r.path == Path::Direct);
        let (mut n, mut bad) = (0, 0);
        for r in all {
            n += 1;
            let link = s.net.as_ref().and_then(|n| n.link(&r.to));
            let far = link.as_ref().is_some_and(Link::is_public);
            // Over a public relay everyone asks for less, which says nothing about this line.
            bad += usize::from(!far && c.level_for(r) > 0 || link.is_some_and(|l| is_slow(&l)));
        }
        mostly(n, bad) || too_much(c.watchers.values())
    }

    /// Sends one piece of sound at one level to whoever gets that level.
    pub fn send_sound(&self, kind: Kind, level: u8, seq: u32, data: &[u8]) {
        let mut s = self.state();
        let Some(net) = s.net.clone() else { return };
        let Some(c) = &mut s.call else { return };
        let mut to: Vec<Route> = c.routes.iter().filter(|r| r.hears(kind)).cloned().collect();
        to.retain(|r| c.level_to(Some(&net), r) == level);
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
        let host = to.iter().find_map(|r| if let Path::Host(d) = r.path { Some(d) } else { None });
        let mut hosted = false;
        for r in &to {
            if host == Some(r.to) && r.path == Path::Direct {
                // It keeps a copy of what it sends on.
                continue;
            }
            let Some(link) = net.link(r.next()).filter(|l| may_carry(l, kind)) else { continue };
            let sealed = if link.is_relayed() { &mut padded } else { &mut plain };
            if sealed.is_none() {
                let pad = if link.is_relayed() { pad } else { 0 };
                *sealed = seal.seal(&head(kind, level, seq, data, pad)).ok();
            }
            let Some(b) = sealed.as_deref() else { continue };
            let p = match &r.path {
                Path::Direct => [&[FOR_YOU][..], b].concat(),
                Path::Via(_) => {
                    let how = if kind == Kind::Sound { PASS_STREAM } else { PASS_ON };
                    [&[how][..], &tag(&r.to), &[FOR_YOU], b].concat()
                }
                Path::Host(d) => {
                    if std::mem::replace(&mut hosted, true) {
                        continue;
                    }
                    let too = to.iter().any(|r| r.to == *d && r.path == Path::Direct);
                    [&[FAN_OUT][..], &c.tag, &[level, kind as u8, u8::from(too)], b].concat()
                }
            };
            link.sound(p.into());
        }
    }

    /// Which sizes of this device's stream someone watches.
    pub fn watched(&self) -> [Watched; LEVELS] {
        let mut s = self.state();
        let mut out = [Watched::default(); LEVELS];
        let Some(c) = &mut s.call else { return out };
        // Whoever hosts may give someone another size than they asked for, so those people have to agree on all of them.
        let hosted = |w: &Watcher| matches!(w.path, Path::Host(_));
        let all = c.watchers.values().filter(|w| hosted(w)).fold(u8::MAX, |p, w| p & w.plays);
        for w in c.watchers.values() {
            let o = &mut out[usize::from(w.level)];
            let plays = if hosted(w) { all } else { w.plays };
            (o.on, o.plays) = (true, if o.on { o.plays & plays } else { plays });
        }
        for (o, k) in out.iter_mut().zip(&mut c.keys_wanted) {
            o.key = o.on && std::mem::take(k);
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
        let ready = |w: &Watcher| w.level == f.level && (f.key || !w.lost);
        // Whoever hosts gets one for everyone, and keeps a copy if they watch, too.
        let all = c.watchers.values().filter(|w| ready(w));
        let host = all.into_iter().find_map(|w| if let Path::Host(h) = w.path { Some(h) } else { None });
        let too = host.is_some_and(|h| c.watchers.get(&h).is_some_and(ready));
        let sizes = c.sizes;
        let mut sent = None;
        for (d, w) in &mut c.watchers {
            if !ready(w) || Some(*d) == host {
                continue;
            }
            let hosted = matches!(w.path, Path::Host(_));
            let shot = || Shot { level: f.level, key: f.key, too, data: b.clone() };
            let fine = match sent.filter(|_| hosted) {
                Some(fine) => fine,
                None => w.queue.try_send(shot()).is_ok(),
            };
            if hosted {
                sent = Some(fine);
            }
            if w.after(fine, sizes) {
                c.keys_wanted[usize::from(w.level)] = true;
            }
        }
        if let (Some(w), Some(fine)) = (host.filter(|_| too).and_then(|h| c.watchers.get_mut(&h)), sent)
            && w.after(fine, sizes)
        {
            c.keys_wanted[usize::from(w.level)] = true;
        }
    }

    // ---- for the network ----

    /// A packet came in.
    pub fn packet(&self, net: &Net, from: Hash, b: Bytes) {
        match b.first() {
            Some(&FOR_YOU) => self.sound(net, from, &b[1..]),
            Some(&how @ (PASS_ON | PASS_STREAM)) if b.len() > 9 => {
                let to: Tag = b[1..9].try_into().expect("it is eight long");
                if let Some(&[WISH, .., level]) = b.get(9..19).filter(|_| b.len() == 19) {
                    let mut s = self.state();
                    if s.fans.iter().any(|f| f.hears.contains_key(&to)) {
                        s.wishes.insert((from, to), level.min(LEVELS as u8 - 1));
                    }
                }
                // Only between devices that this one has a link to and knows.
                let next = net.links().into_iter().find(|l| tag(&l.device()) == to && l.device() != from);
                if let Some(l) = next.filter(|l| how == PASS_ON || may_carry(l, Kind::Sound)) {
                    let b = b.slice(9..);
                    if b.first() == Some(&FOR_YOU) { l.sound(b) } else { l.packet(b) }
                }
            }
            Some(&FAN_OUT) if b.len() > 12 => {
                let call: Tag = b[1..9].try_into().expect("it is eight long");
                let ([level, kind, too], rest) = ([b[9], b[10], b[11]], &b[12..]);
                let Some(k) = Kind::of(kind).filter(|_| usize::from(level) < LEVELS) else { return };
                let to = self.state().listeners(call, &from, kind, level);
                if too == 1 {
                    self.sound(net, from, rest);
                }
                let p: Bytes = [&[FOR_YOU][..], rest].concat().into();
                for l in to.iter().filter_map(|d| net.link(d)).filter(|l| may_carry(l, k)) {
                    l.sound(p.clone());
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
                    for (_, w) in c.watchers.iter_mut().filter(|(d, _)| tag(d) == who) {
                        // They may ask because of a late picture in a size that they don't get any more.
                        w.lost = true;
                        c.keys_wanted[usize::from(w.level)] = true;
                    }
                }
            }
            _ => {}
        }
    }

    fn open(&self, sealed: &[u8]) -> Option<(Hash, Vec<u8>)> {
        let o = self.keys.lock().expect("nobody panics here").open(sealed, Instant::now()).ok()?;
        Some((o.from, o.frame))
    }

    fn sound(&self, net: &Net, by: Hash, sealed: &[u8]) {
        let Some((from, b)) = self.open(sealed) else { return };
        let Some((kind, level, seq, data)) = read_head(&b) else { return };
        let meant = self.state().call.as_ref().is_some_and(|c| {
            let r = c.routes.iter().find(|r| r.to == from);
            // Until the first beat came from them, it isn't known where they are.
            r.is_none_or(|r| r.hears.get(kind as usize) == Some(&true))
        });
        if kind == Kind::Video || !meant {
            return;
        }
        if kind == Kind::Voice {
            self.judge(net, by, from, level, seq, warble_voice::jitter::ends(data));
        }
        if let Some(k) = self.sink() {
            k.sound(&from, kind, level, seq, data);
        }
    }

    /// Works out how well someone's voice arrives, and tells them which level the way can carry.
    fn judge(&self, net: &Net, by: Hash, from: Hash, level: u8, seq: u32, last: bool) {
        let mut s = self.state();
        let Some(me) = s.me else { return };
        let Some(c) = &mut s.call else { return };
        let e = c.ears.entry(from).or_insert_with(|| Ear::new(by));
        e.by = by;
        e.take(seq, warble_voice::codec::LEVELS[usize::from(level)].units() as u32, last);
        let slow = net.link(&by).is_some_and(|l| is_narrow(&l));
        let Some(level) = e.judge(slow, Instant::now()) else { return };
        let wish = [&[WISH][..], &tag(&me), &[level]].concat();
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
            let own = matches!(a.to, To::You | To::Everyone(true));
            let next: Vec<Hash> = match a.to {
                To::You => vec![],
                To::Device(t) => net.links().iter().map(|l| l.device()).filter(|d| tag(d) == t && *d != from).collect(),
                To::Everyone(_) => {
                    let mut s = self.state();
                    let State { fans, came, .. } = &mut *s;
                    let fan = fans.iter().find(|f| f.call == a.call).and_then(|f| f.watchers.get(&a.by));
                    let Some(to) = fan.filter(|_| usize::from(a.level) < LEVELS) else { return };
                    let came = came.entry((a.call, a.by, Kind::Video as u8)).or_default();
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
                if let Some(l) = net.link(&d).filter(|l| may_carry(l, Kind::Video)) {
                    let (b, about) = (b.clone(), pack(&About { to: To::You, ..a }));
                    tokio::spawn(async move {
                        l.fleeting(&about, &b, VIDEO, patience(a.key, 500)).await;
                    });
                }
            }
            if own {
                self.picture(&net, &b);
            }
        });
    }

    fn picture(&self, net: &Net, sealed: &[u8]) {
        let Some((from, b)) = self.open(sealed) else { return };
        let Some(f) = Frame::read(&b) else { return };
        let mut s = self.state();
        let Some(me) = s.me else { return };
        let Some(c) = &mut s.call else { return };
        if c.routes.iter().any(|r| r.to == from && !r.shown) {
            return;
        }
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

/// How long a picture may take. One that stands by itself is worth more time: on a line that loses a lot, a picture every
/// now and then is better than none at all.
fn patience(key: bool, ms: u64) -> Duration {
    Duration::from_millis(if key { 1500 } else { ms })
}

/// Streams go after voice and messages, and before files.
const VIDEO: i32 = 20;

/// The public relays are for everyone, so streams never go there, neither their pictures nor their sound.
fn may_carry(l: &Link, kind: Kind) -> bool {
    !matches!(kind, Kind::Sound | Kind::Video) || !l.is_public()
}

/// Whether only little fits through. A public relay gives each device a small share, and what is over that waits.
fn is_narrow(l: &Link) -> bool {
    l.is_public() || is_slow(l)
}

/// Whether something fills the line, so that everything takes much longer than usual.
fn is_slow(l: &Link) -> bool {
    l.delay() > Duration::from_millis(120)
}

impl Route {
    /// The device that packets to them go to first.
    fn next(&self) -> &Hash {
        match &self.path {
            Path::Direct => &self.to,
            Path::Via(d) | Path::Host(d) => d,
        }
    }

    fn hears(&self, kind: Kind) -> bool {
        match kind {
            Kind::Voice => self.voice,
            Kind::Room => self.room,
            Kind::Sound | Kind::Video => self.watches.is_some(),
        }
    }
}

impl InCall {
    /// Goes over to the last keys.
    fn speak(&mut self) {
        let Some(base) = self.next.take() else { return };
        for x in self.sounds.values_mut().chain(&mut self.video) {
            let _ = x.rekey(base.clone());
        }
        self.base = base;
    }

    /// The level that the way to someone can carry. Whoever hosts picks it for each of them from all that are sent.
    fn level_for(&self, r: &Route) -> u8 {
        self.levels.get(&r.to).copied().unwrap_or(0)
    }

    /// The level that someone gets: the one they asked for, or the smallest if this device sees by itself that the way
    /// can't carry more. Where the line is full, their wish comes much too late.
    fn level_to(&mut self, net: Option<&Net>, r: &Route) -> u8 {
        let next = *r.next();
        let now = Instant::now();
        if net.and_then(|n| n.link(&next)).is_some_and(|l| is_narrow(&l)) {
            self.narrow.insert(next, now);
        }
        let narrow = self.narrow.get(&next).is_some_and(|t| now - *t < Duration::from_secs(5));
        if narrow { LEVELS as u8 - 1 } else { self.level_for(r) }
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
async fn send_pictures(net: Net, call: Tag, by: Tag, r: Route, mut take: mpsc::Receiver<Shot>) {
    let mut going: VecDeque<(Instant, JoinHandle<bool>)> = VecDeque::new();
    while let Some(Shot { level, key, too, data }) = take.recv().await {
        let (next, to) = match r.path {
            Path::Direct => (r.to, To::You),
            Path::Via(d) => (d, To::Device(tag(&r.to))),
            Path::Host(d) => (d, To::Everyone(too)),
        };
        let Some(l) = net.link(&next).filter(|l| may_carry(l, Kind::Video)) else { continue };
        let about = pack(&About { call, by, level, key, to });
        // A picture that takes this long would only show the past.
        let (way, time) = (l.clone(), patience(key, 400));
        let there = tokio::spawn(async move { way.fleeting(&about, &data, VIDEO, time).await });
        going.push_back((Instant::now(), there));
        // Once the line fills up, it is better to send less than to make the voices wait. Either packets take longer, or
        // the pictures do because they aren't let onto the line.
        l.room().await;
        while let Some((since, there)) = going.front_mut() {
            if !there.is_finished() {
                if since.elapsed() < l.rtt() * 2 + Duration::from_millis(100) {
                    break;
                }
                let _ = there.await;
            }
            going.pop_front();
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
    fn silence_is_no_loss() {
        let later = Instant::now() + Duration::from_secs(5);
        let mut e = Ear::new(Hash([1; 48]));
        // Three sentences with pauses between them.
        for (from, to) in [(1000, 1040), (1060, 1100), (1900, 1950)] {
            (from..=to).for_each(|n| e.take(n, 1, n == to));
        }
        assert_eq!((e.got, e.lost), (133, 0));
        assert_eq!(e.judge(false, later), Some(0));
        assert_eq!(e.judge(false, later), None, "there is nothing new");
        // Every fifth one gets lost, and two come in the wrong order.
        for n in (2000..2100).filter(|n| n % 5 != 3) {
            e.take(
                if n == 2020 {
                    2021
                } else if n == 2021 {
                    2020
                } else {
                    n
                },
                1,
                false,
            );
        }
        assert!((18..=20).contains(&e.lost), "{}", e.lost);
        assert_eq!(e.judge(false, later + Duration::from_secs(3)), Some(2));
        // Light packets hold two units.
        (0..100).for_each(|n| e.take(2100 + n * 2, 2, false));
        assert_eq!(e.lost, 0);
    }

    #[test]
    fn a_host_picks_for_each_listener() {
        let [a, b, c, d] = [1, 2, 3, 4].map(|n| Hash([n; 48]));
        let call = [9; 8];
        let hears = HashMap::from([(tag(&a), [vec![b, c, d], vec![b], vec![]])]);
        let mut s = State { fans: vec![Fan { call, hears, ..Fan::default() }], ..State::default() };
        assert_eq!(s.listeners(call, &a, 0, 0), [b, c, d]);
        s.wishes.insert((c, tag(&a)), 2);
        // Nothing smaller comes yet, so it still gets what there is.
        assert_eq!(s.listeners(call, &a, 0, 0), [b, c, d]);
        assert_eq!(s.listeners(call, &a, 0, 2), [c]);
        assert_eq!(s.listeners(call, &a, 0, 0), [b, d]);
        assert_eq!(s.listeners(call, &a, 1, 0), [b]);
        // Nobody hears someone who isn't in the call, a kind that doesn't exist, or another call.
        assert!(s.listeners(call, &b, 0, 0).is_empty());
        assert!(s.listeners(call, &a, 7, 0).is_empty());
        assert!(s.listeners([8; 8], &a, 0, 0).is_empty());
    }

    #[test]
    fn a_stream_can_be_too_much_for_the_line() {
        let w = |path: Path, level, late| {
            let (queue, _) = mpsc::channel(1);
            Watcher { path, level, most: 0, plays: 0, queue, lost: true, late, trouble: Instant::now(), less: None }
        };
        let fine = || w(Path::Direct, 0, false);
        assert!(!too_much([fine(), fine()].iter()), "it waits for the first picture, which is no trouble");
        assert!(!too_much([w(Path::Direct, 1, true)].iter()), "with one of them it may be their line");
        assert!(!too_much([w(Path::Direct, 1, true), fine()].iter()));
        assert!(too_much([w(Path::Direct, 1, false), w(Path::Direct, 0, true), fine()].iter()));
        let host = || w(Path::Host(Hash([1; 48])), 1, true);
        assert!(!too_much([host(), host()].iter()), "someone else sends it on already");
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
