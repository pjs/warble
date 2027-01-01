// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Voice and streams on their way between devices.
//!
//! None of it goes through the core's own thread, because nothing may hold up a voice. The core only says who is in the
//! call, what the keys are, and which way leads to whom. Everything a device sends is encrypted for the call first, so
//! whoever passes it on, a member or a relay, can't open it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::RecvStream;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use warble_crypto::media::{Base, Opened, Receiver, Sender, between};
use warble_crypto::{Hash, pack, unpack_open};
use warble_net::{Link, Net};
use zeroize::Zeroizing;

use crate::spread::{Copy, Own, Passing, Seat, Spread, Voices, left, next_hands};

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
    /// By how much it has to stay below its usual rate, in percent, because the lines can't take more.
    pub less: u8,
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
    /// Those who can pass things on between the two, if there is no straight link. The other one may go through another
    /// one of them.
    pub between: Vec<Hash>,
    /// They are in the same voice or side room and listen.
    pub voice: bool,
    /// They listen to the room itself.
    pub room: bool,
    /// Which kinds of sound from them are meant for this device: voice, the room, and a stream's.
    pub hears: [bool; 3],
    /// This device watches them.
    pub shown: bool,
    /// They don't have the keys of the call that this device speaks with. Until they do, its voice goes straight to them,
    /// under a key of the two that is made with this epoch of the room.
    pub apart: Option<Hash>,
}

/// A call that this device passes on for others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fan {
    pub call: Tag,
    /// Who is to hear each device: its voice, and what it says to the room.
    pub hears: HashMap<Tag, [Vec<Hash>; 2]>,
}

/// The first bytes of a hash, which are enough to tell the devices of a call apart.
pub type Tag = [u8; 8];

pub fn tag(h: &Hash) -> Tag {
    h.0[..8].try_into().expect("a hash is longer")
}

/// The way streams are packed. It goes up with every change after which older versions can't show them any more.
pub const PACKING: u8 = 1;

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
/// A voice under a key of the two devices, straight from one to the other: the call, then what is sealed.
const BETWEEN: u8 = 7;
/// The sound of a stream for whoever gets it, and for those they pass it on to: whose stream it is, how many are in the
/// list, and the list.
const SPREAD: u8 = 8;
/// Someone who passes a stream on doesn't get it through to someone else in time: who says so, about whom, and how bad it
/// is.
const LATE: u8 = 9;
/// No picture has come for a while: who says so, and when the last one they have was captured, if there was one.
const NOTHING: u8 = 10;

/// What is in front of the pictures of a stream, which each have a QUIC stream of their own.
#[derive(Serialize, Deserialize)]
pub(crate) struct About {
    pub call: Tag,
    /// Whose stream it is.
    pub by: Tag,
    pub level: u8,
    pub key: bool,
    /// How much this size takes, in kbps.
    pub rate: u32,
    pub to: To,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum To {
    /// Whoever gets it, and those they pass it on to. After each of them stands how many of the next ones get it from that
    /// one.
    You(Vec<(Tag, u8)>),
    Device(Tag),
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

/// The pictures of one stream on their way to one device.
#[derive(Default)]
struct Lane(Mutex<Going>);

#[derive(Default)]
struct Going {
    began: BTreeMap<u64, Instant>,
    count: u64,
    last: Option<Instant>,
    /// The shortest time that one took, in this stretch of time and in the one before.
    best: [Option<Duration>; 2],
    turn: Option<Instant>,
    /// Since when all of them have been late, and since when none has got there at all.
    late: Option<Instant>,
    gone: Option<Instant>,
    /// Something is missing there, so only a picture that stands by itself is of any use.
    lost: bool,
    news: Option<How>,
    /// When it was last said that a picture that stands by itself has yet to come.
    told: Option<Instant>,
    /// Who has handed over pictures to be passed on there, and when the last time was.
    hands: Vec<(Hash, Instant)>,
}

/// How bad it is.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
enum How {
    Late = 0,
    /// They have to go on without some of them.
    Missed = 1,
    /// Nothing gets there any more.
    Silent = 2,
    NoWay = 3,
    /// There is no room for it on the line of whoever is to pass it on.
    Full = 4,
}

impl Lane {
    fn going(&self) -> MutexGuard<'_, Going> {
        self.0.lock().expect("nobody panics here")
    }

    /// Whether something is on its way there now, or was a moment ago.
    fn is_used(&self, now: Instant) -> bool {
        let g = self.going();
        !g.began.is_empty() || g.last.is_some_and(|t| now - t < Duration::from_secs(1))
    }

    /// What there is to tell since the last time.
    fn news(&self) -> Option<How> {
        self.going().news.take()
    }

    /// Sends a picture, unless the ones before it are still on their way after far too long.
    fn send(self: &Arc<Self>, rt: &Handle, l: Link, about: Vec<u8>, data: Bytes, key: bool) {
        let (n, patient) = {
            let mut g = self.going();
            let Some(n) = g.begin(key, Instant::now()) else { return };
            (n, patience(key) + g.usual())
        };
        let lane = self.clone();
        rt.spawn(async move {
            let there = l.fleeting(&about, &data, VIDEO, patient).await;
            lane.going().done(n, there, key, Instant::now());
        });
    }
}

impl Going {
    /// Whether the next one goes out, as which number.
    fn begin(&mut self, key: bool, now: Instant) -> Option<u64> {
        let usual = self.usual();
        if self.began.values().next().is_some_and(|t| now - *t > usual + BEHIND) {
            (self.lost, self.news) = (true, self.news.max(Some(How::Missed)));
            return None;
        }
        self.lost &= !key;
        if self.lost {
            // Whoever shares may not know that yet.
            if self.told.is_none_or(|t| now - t > Duration::from_millis(300)) {
                (self.told, self.news) = (Some(now), self.news.max(Some(How::Missed)));
            }
            return None;
        }
        self.count += 1;
        self.began.insert(self.count, now);
        self.last = Some(now);
        Some(self.count)
    }

    /// Notes who handed over a picture, and says whether nobody else does so.
    fn comes_from(&mut self, from: &Hash, now: Instant) -> bool {
        self.hands.retain(|(h, t)| h != from && now - *t < HANDS);
        self.hands.push((*from, now));
        self.hands.len() == 1
    }

    fn usual(&self) -> Duration {
        self.best.iter().flatten().min().copied().unwrap_or(BEHIND)
    }

    /// Takes in that one is there, or that it has been given up.
    fn done(&mut self, n: u64, there: bool, key: bool, now: Instant) {
        let Some(took) = self.began.remove(&n).map(|t| now - t) else { return };
        if !there {
            let silent = now - *self.gone.get_or_insert(now) > Duration::from_millis(700);
            self.lost = true;
            self.news = self.news.max(Some(if silent { How::Silent } else { How::Missed }));
            return;
        }
        self.gone = None;
        if self.turn.is_none_or(|t| now - t > Duration::from_secs(15)) {
            (self.best, self.turn) = ([None, self.best[0]], Some(now));
        }
        self.best[0] = Some(self.best[0].map_or(took, |b| b.min(took)));
        // One that stands by itself is large, and those behind it have to wait for it.
        let slow = took > self.usual() + SLOW * if key { 3 } else { 1 };
        self.late = self.late.or(Some(now)).filter(|_| slow);
        // Those right behind a large one come late, too, and that passes.
        if self.late.is_some_and(|t| now - t > LONG) {
            self.news = self.news.max(Some(How::Late));
        }
    }
}

fn log_lane(net: &Net, to: &Hash, lane: &Lane, how: How, full: Option<bool>) {
    let (delay, rtt) = net.link(to).map_or_else(Default::default, |l| (l.delay(), l.rtt()));
    let usual = lane.going().usual();
    tracing::debug!(
        "pictures to {}: {how:?}, usually {usual:?}, delay {delay:?} of {rtt:?}, line full {full:?}",
        to.short()
    );
}

/// Whether everything on this device's line takes longer, and not only what goes to a single one of these. With only one
/// of them there is no telling.
fn is_full<'a>(net: &Net, to: impl Iterator<Item = &'a Hash>) -> Option<bool> {
    let all: Vec<bool> = to.filter_map(|d| net.link(d)).map(|l| l.delay() > Duration::from_millis(40)).collect();
    (all.len() > 1).then(|| mostly(all.len(), all.iter().filter(|b| **b).count()))
}

/// How much longer than ever packets take to most of these.
fn usual_delay(net: &Net, to: &HashSet<Hash>) -> Option<Duration> {
    let mut all: Vec<Duration> = to.iter().filter_map(|d| net.link(d)).map(|l| l.delay()).collect();
    all.sort_unstable();
    // Only one of three or more may have a slow line of their own.
    all.get(all.len() / 3).copied().filter(|_| all.len() > 1)
}

/// The stream of this device, and the pictures of it that are on their way.
struct Show {
    spread: Spread,
    lanes: HashMap<Hash, Arc<Lane>>,
}

/// Whether it takes most of the ways, and not only one, that have trouble.
pub fn mostly(all: usize, bad: usize) -> bool {
    all > 1 && bad * 3 >= all * 2
}

/// What it takes for voices to and from a device that doesn't have the call's keys, or while this one doesn't.
struct Pair {
    /// What only the ends of the link know. If a link was made anew just now, the other device may still use the one
    /// before for a moment.
    links: Vec<Zeroizing<[u8; 32]>>,
    /// The epoch of the room that this device's own voice is sealed with.
    epoch: Hash,
    sounds: HashMap<Kind, Sender>,
    ears: Option<Receiver>,
}

struct InCall {
    id: Hash,
    tag: Tag,
    at: HashMap<u32, Hash>,
    routes: Vec<Route>,
    /// Who still has the keys and isn't in the room any more.
    out: HashSet<Hash>,
    /// The level each listener gets of this device's voice.
    levels: HashMap<Hash, u8>,
    /// When this device last saw that only little fits through to someone.
    narrow: HashMap<Hash, Instant>,
    sounds: HashMap<Kind, Sender>,
    video: Option<Sender>,
    /// The keys that this device speaks with. While it asks to come in, it has none.
    base: Option<Base>,
    place: u32,
    pairs: HashMap<Hash, Pair>,
    /// Everyone who can be heard, with the call's keys or without.
    who: HashSet<Hash>,
    /// The last epochs of the room, with a secret of each.
    rooms: Vec<(Hash, Zeroizing<[u8; 32]>)>,
    /// The keys that this device speaks with once everyone has them.
    next: Option<Base>,
    ears: HashMap<Hash, Ear>,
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
    /// When the last one of this size came, and when that was captured.
    last: Option<(Instant, u32)>,
    /// When this device last said that nothing comes, or when it began to wait.
    quiet: Option<Instant>,
}

#[derive(Default)]
struct State {
    me: Option<Hash>,
    net: Option<Net>,
    call: Option<InCall>,
    fans: Vec<Fan>,
    rt: Option<Handle>,
    show: Option<Show>,
    /// The streams that this device passes on when their pictures say so, and who watches each of them.
    passes: HashMap<Tag, HashSet<Hash>>,
    lanes: HashMap<(Tag, Hash), Arc<Lane>>,
    /// The most that may go to everything this device passes on for others, in kbps.
    most: Option<u32>,
    /// This device passes no streams on for others.
    closed: bool,
    /// What the voices among that take, and what goes over the relay that this device runs.
    voices: Option<Voices>,
    relayed: u32,
    passing: Option<Passing>,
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
    /// How much of the limit is left for the streams of others.
    fn left(&mut self, now: Instant) -> Option<u32> {
        let voices = self.voices.as_mut().map_or(0, |v| v.kbps(now));
        self.most.map(|m| left(m, voices, self.relayed))
    }

    /// Whether something that is said to come from this device in the call can do so when `from` hands it over: that is the
    /// device itself, or whoever passes things on between the two.
    fn is_from(&self, from: &Hash, by: &Tag) -> bool {
        tag(from) == *by
            || self.call.as_ref().is_some_and(|c| {
                let next = |r: &Route| r.path != Path::Direct && r.next() == from || r.between.contains(from);
                c.routes.iter().any(|r| tag(&r.to) == *by && next(r))
            })
    }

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

/// How much of pictures is on its way in, from each device.
#[derive(Default)]
struct Coming(Mutex<HashMap<Hash, usize>>);

/// The room that a picture takes until this is dropped.
struct Room {
    all: Arc<Coming>,
    from: Hash,
    bytes: usize,
}

impl Coming {
    /// Reads a whole picture. Gives nothing if it is too large, or if too much is on its way in already.
    async fn read(self: &Arc<Self>, from: Hash, r: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<(Bytes, Room)> {
        let mut room = Room { all: self.clone(), from, bytes: 0 };
        let mut b = Vec::new();
        loop {
            if b.len() == b.capacity() {
                // It grows with what is really there, and not with what someone says.
                let more = b.len().clamp(16 << 10, 1 << 20);
                if !room.take(more) {
                    return None;
                }
                b.reserve_exact(more);
            }
            if r.read_buf(&mut b).await.ok()? == 0 {
                return Some((b.into(), room));
            }
            if b.len() > PICTURE {
                return None;
            }
        }
    }
}

impl Room {
    fn take(&mut self, more: usize) -> bool {
        let mut all = self.all.0.lock().expect("nobody panics here");
        let (sum, own) = (all.values().sum::<usize>(), all.get(&self.from).copied().unwrap_or(0));
        let fits = own + more <= COMING[0] && sum + more <= COMING[1];
        if fits {
            *all.entry(self.from).or_default() += more;
            self.bytes += more;
        }
        fits
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let mut all = self.all.0.lock().expect("nobody panics here");
        if let Some(n) = all.get_mut(&self.from) {
            *n = n.saturating_sub(self.bytes);
            if *n == 0 {
                all.remove(&self.from);
            }
        }
    }
}

/// Everything about voice and streams that the network, the core and the sound card share.
#[derive(Default)]
pub struct Hub {
    s: Mutex<State>,
    keys: Mutex<Receiver>,
    sink: RwLock<Option<Arc<dyn Sink>>>,
    busy: AtomicBool,
    coming: Arc<Coming>,
    /// How many files are on their way to someone else right now.
    pub(crate) gives: AtomicUsize,
    /// What those get of the line next to a stream.
    pub(crate) spare: Mutex<crate::spare::Spare>,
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
        *s = State { me: Some(me), net: Some(net), rt: Handle::try_current().ok(), ..State::default() };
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

    /// Who gets the streams of others from this device right now.
    pub fn helped(&self) -> HashSet<Hash> {
        let (s, now) = (self.state(), Instant::now());
        s.lanes.iter().filter(|(_, l)| l.is_used(now)).map(|((_, d), _)| *d).collect()
    }

    /// The devices that this one sends its voice to, for them or for passing it on.
    pub fn speaks_to(&self) -> HashSet<Hash> {
        self.state().call.iter().flat_map(|c| &c.routes).map(|r| *r.next()).collect()
    }

    /// Who gets a stream from this device right now, its own or one that it passes on.
    pub fn streams_to(&self) -> Vec<Hash> {
        let (s, now) = (self.state(), Instant::now());
        let own = s.show.iter().flat_map(|x| &x.lanes);
        let all = own.chain(s.lanes.iter().map(|((_, d), l)| (d, l)));
        all.filter(|(_, l)| l.is_used(now)).map(|(d, _)| *d).collect()
    }

    /// Whether this device sends a call on to everyone in it.
    pub fn is_host(&self) -> bool {
        !self.state().fans.is_empty()
    }

    /// This device is in a call from now on. Until it has the keys, voices go from one device to another.
    pub fn enter(&self, id: Hash) {
        let mut s = self.state();
        if s.call.as_ref().is_none_or(|c| c.id != id) {
            s.call = Some(InCall::new(id));
        }
        self.busy.store(true, Ordering::Relaxed);
    }

    /// The keys of a call: this device's own place in it, and who has the others. If someone was `removed`, the keys
    /// before that don't count for long. As long as some don't have these, this device has to `wait` before it speaks with them.
    pub fn set_call(&self, id: Hash, place: u32, base: Base, at: HashMap<u32, Hash>, wait: bool, removed: bool) {
        self.keys.lock().expect("nobody panics here").rekey(base.clone(), at.clone(), removed, Instant::now());
        self.enter(id);
        let mut s = self.state();
        if let Some(c) = &mut s.call {
            c.at = at;
            c.next = Some(base.clone());
            if c.place != place || c.base.is_none() {
                c.sounds.clear();
                c.video = None;
                (c.base, c.place) = (Some(base), place);
            }
            if !wait {
                c.speak();
            }
        }
        self.tell_who(s, true);
    }

    /// If someone was removed only after the keys changed, those from before don't count for long any more.
    pub fn cut_old(&self, is_out: impl Fn(&Hash) -> bool) {
        self.keys.lock().expect("nobody panics here").cut(is_out, Instant::now());
    }

    /// Says who can be heard now, if that changed or if `anyway`.
    fn tell_who(&self, mut s: MutexGuard<'_, State>, anyway: bool) {
        let Some(c) = &mut s.call else { return };
        let who: HashSet<Hash> = c.at.values().copied().chain(c.routes.iter().map(|r| r.to)).collect();
        if who == c.who && !anyway {
            return;
        }
        let all: Vec<Hash> = who.iter().copied().collect();
        c.who = who;
        drop(s);
        if let Some(k) = self.sink() {
            k.call(&all);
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
        (s.call, s.show) = (None, None);
        (s.passes, s.lanes) = (HashMap::new(), HashMap::new());
        self.busy.store(!s.fans.is_empty(), Ordering::Relaxed);
        drop(s);
        *self.keys.lock().expect("nobody panics here") = Receiver::default();
        if let Some(k) = self.sink() {
            k.call(&[]);
        }
    }

    /// Who is in the call, and which way leads to each of them. `rooms` has what [`warble_sync::room::Room::voices`] gives,
    /// for those who don't have the keys of the call. Nobody hears those who are `out`, though they still have them.
    pub fn set_routes(&self, routes: Vec<Route>, rooms: Vec<(Hash, Zeroizing<[u8; 32]>)>, out: HashSet<Hash>) {
        let mut s = self.state();
        let Some(c) = &mut s.call else { return };
        c.out = out;
        if c.rooms != rooms {
            c.rooms = rooms;
            // Someone may be out of the room, so nothing counts any more that isn't among these.
            c.pairs.clear();
        }
        // What they say between two may still be on its way when they have the keys, so that stays open while they are here.
        c.pairs.retain(|d, _| routes.iter().any(|r| r.to == *d));
        // Whoever isn't watched any more may show something else the next time.
        c.orders.retain(|d, _| routes.iter().any(|r| r.to == *d && r.shown));
        c.routes = routes;
        self.tell_who(s, false);
    }

    /// Who watches this device's stream, what each size of it takes in kbps, and the most that this device is known to
    /// upload without trouble.
    pub fn set_show(&self, seats: &BTreeMap<Hash, Seat>, rates: &[u32], known: u32) {
        let mut s = self.state();
        if seats.is_empty() || s.call.is_none() {
            s.show = None;
            return;
        }
        let (me, now) = (s.me.unwrap_or(Hash::ZERO), Instant::now());
        let x = s.show.get_or_insert_with(|| Show { spread: Spread::new(me, known, now), lanes: HashMap::new() });
        x.spread.set(seats, rates, now);
        x.lanes.retain(|d, _| seats.contains_key(d));
    }

    /// The streams that this device passes on if it is asked to, with those who watch them, and the most that may go to
    /// that, in kbps. `known` is the most that this device is known to upload without trouble.
    pub fn set_passes(&self, passes: HashMap<Tag, HashSet<Hash>>, most: Option<u32>, known: u32) {
        let mut s = self.state();
        s.passing.get_or_insert_with(|| Passing::new(known, Instant::now()));
        s.lanes.retain(|(by, d), _| passes.get(by).is_some_and(|w| w.contains(d)));
        (s.passes, s.most) = (passes, most);
    }

    /// Whether this device passes streams on for others, also outside of a call, and the most that may go to that, in kbps.
    pub fn set_helps(&self, yes: bool, most: Option<u32>) {
        let mut s = self.state();
        (s.closed, s.most) = (!yes, most);
    }

    /// How much goes over the relay that this device runs for others, in kbps.
    pub fn set_relayed(&self, kbps: u32) {
        self.state().relayed = kbps;
    }

    /// How much this device passes on for others, in kbps: voices, and streams.
    pub fn passed(&self) -> [u32; 2] {
        let (mut s, now) = (self.state(), Instant::now());
        [s.voices.as_mut().map_or(0, |v| v.kbps(now)), s.passing.as_mut().map_or(0, |p| p.load(now))]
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

    /// Whose device it is, and how loud it is to be, where 1 is as it came. Gives nothing instead of waiting for others
    /// who are at it.
    pub fn gain(&self, device: &Hash) -> Option<(Option<Hash>, f32)> {
        let s = self.s.try_lock().ok()?;
        let Some(who) = s.people.get(device) else { return Some((None, 1.0)) };
        let hushed = s.hushed.contains(who);
        let gain = if hushed { 0.0 } else { s.volumes.get(who).copied().unwrap_or(100) as f32 / 100.0 };
        Some((Some(*who), gain))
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
        let State { call: Some(c), show, .. } = &mut *s else { return out };
        if kind == Kind::Sound {
            let all = show.as_ref().map(|x| x.spread.sounds()).unwrap_or_default();
            all.iter().for_each(|x| out[usize::from(c.level_of(net.as_ref(), x))] = true);
            return out;
        }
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

    /// Whether this device's line is too weak to send its voice to everyone in the call. One of them with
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
        mostly(n, bad)
    }

    /// Sends one piece of sound at one level to whoever gets that level.
    pub fn send_sound(&self, kind: Kind, level: u8, seq: u32, data: &[u8]) {
        let mut s = self.state();
        let (Some(me), Some(net)) = (s.me, s.net.clone()) else { return };
        let State { call: Some(c), show, .. } = &mut *s else { return };
        if kind == Kind::Sound {
            let mut all = show.as_ref().map(|x| x.spread.sounds()).unwrap_or_default();
            all.retain(|x| c.level_of(Some(&net), x) == level);
            c.spread_sound(&net, &tag(&me), &all, level, seq, data);
            return;
        }
        let mut to: Vec<Route> = c.routes.iter().filter(|r| r.hears(kind)).cloned().collect();
        to.retain(|r| c.level_to(Some(&net), r) == level);
        if to.is_empty() {
            return;
        }
        let call = c.tag;
        let pad = c.pad(level, data.len());
        for r in to.extract_if(.., |r| r.apart.is_some()) {
            let Some(link) = net.link(&r.to) else { continue };
            let pad = if link.is_relayed() { pad } else { 0 };
            let sealed = c.seal_for(me, &r, &link, kind, &head(kind, level, seq, data, pad));
            if let Some(b) = sealed {
                link.sound([&[BETWEEN][..], &call, &b].concat().into());
            }
        }
        let Some((seal, pad)) = c.seal(kind, level, data.len()) else { return };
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
                Path::Via(_) => [&[PASS_ON][..], &tag(&r.to), &[FOR_YOU], b].concat(),
                Path::Host(d) => {
                    if std::mem::replace(&mut hosted, true) {
                        continue;
                    }
                    let too = to.iter().any(|r| r.to == *d && r.path == Path::Direct);
                    [&[FAN_OUT][..], &call, &[level, kind as u8, u8::from(too)], b].concat()
                }
            };
            link.sound(p.into());
        }
    }

    /// Which sizes of this device's stream someone watches.
    pub fn watched(&self) -> [Watched; LEVELS] {
        let mut s = self.state();
        let mut out = [Watched::default(); LEVELS];
        let State { net: Some(net), show: Some(x), passing, .. } = &mut *s else { return out };
        let now = Instant::now();
        let full = is_full(net, x.lanes.iter().filter(|(_, l)| l.is_used(now)).map(|(d, _)| d));
        // What this device passes on for others makes room first.
        let late = full == Some(true) && x.lanes.values().any(|l| l.going().news.is_some());
        let dropped = passing.as_mut().filter(|_| late).map(|p| p.full(x.spread.own().load, now)).unwrap_or_default();
        if !dropped.is_empty() {
            x.spread.wait(now);
        }
        for (d, lane) in &x.lanes {
            let news = lane.news();
            if let Some(how) = news {
                log_lane(net, d, lane, how, full);
            }
            match news {
                Some(How::Silent) => {
                    x.spread.late(None, &tag(d), true, full, now);
                    x.spread.silent(d, now);
                }
                Some(how) => x.spread.late(None, &tag(d), how > How::Late, full, now),
                None if net.link(d).is_some_and(|l| l.is_silent()) => x.spread.silent(d, now),
                None => {}
            }
        }
        x.spread.look(now);
        for (level, o) in (0..).zip(&mut out) {
            if let Some((key, plays)) = x.spread.wants(level, now) {
                *o = Watched { on: true, key, plays, less: x.spread.less(level) };
            }
        }
        if let Some(net) = s.net.clone().filter(|_| !dropped.is_empty()) {
            let news: Vec<_> = dropped.iter().map(|(by, d)| (*by, tag(d), How::Full as u8)).collect();
            self.tell(&net, &s, &news);
        }
        out
    }

    /// Asks for the streams that don't come any more. This is to be called about once a second.
    pub fn look(&self) {
        let mut s = self.state();
        let (Some(me), Some(net), now) = (s.me, s.net.clone(), Instant::now()) else { return };
        let Some(c) = &mut s.call else { return };
        let mut ask = vec![];
        for r in c.routes.iter().filter(|r| r.shown) {
            let o = c.orders.entry(r.to).or_default();
            if o.is_quiet(now) {
                let at = o.last.map(|(_, at)| at.to_be_bytes());
                ask.push((r.to, r.path.clone(), at.map_or(vec![], |b| b.to_vec())));
            }
        }
        drop(s);
        for (to, path, at) in ask {
            self.report(&net, &to, Some(&path), [&[NOTHING][..], &tag(&me), &at].concat());
        }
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
        self.report(&net, from, route.as_ref(), [&[KEY][..], &tag(&me), &[level]].concat());
    }

    pub fn send_video(&self, f: &Frame) {
        let mut s = self.state();
        let mine = tag(&s.me.unwrap_or(Hash::ZERO));
        let State { net: Some(net), rt: Some(rt), call: Some(c), show: Some(x), .. } = &mut *s else { return };
        if usize::from(f.level) >= LEVELS {
            return;
        }
        let now = Instant::now();
        let all = x.spread.picture(f.level, f.key, f.at, now);
        if all.is_empty() {
            return;
        }
        if c.video.is_none() {
            c.video = c.base.clone().and_then(|b| Sender::new(b, c.place).ok());
        }
        let Some(b) = c.video.as_mut().and_then(|x| x.seal(&f.write()).ok()) else { return };
        let b = Bytes::from(b);
        for Copy { to, via, on } in all {
            let Some(l) = net.link(&via.unwrap_or(to)).filter(|l| may_carry(l, Kind::Video)) else { continue };
            let how = if via.is_some() { To::Device(tag(&to)) } else { To::You(on) };
            let about = pack(&About {
                call: c.tag,
                by: mine,
                level: f.level,
                key: f.key,
                rate: x.spread.rate(f.level),
                to: how,
            });
            x.lanes.entry(to).or_default().send(rt, l, about, b.clone(), f.key);
        }
    }

    // ---- for the network ----

    /// A packet came in.
    pub fn packet(&self, net: &Net, from: Hash, b: Bytes) {
        if self.is_out(&from) {
            return;
        }
        match b.first() {
            Some(&FOR_YOU) => {
                if let Some(o) = self.open(&b[1..]) {
                    _ = self.sound(net, from, o.from, &o.frame, Some(&o));
                }
            }
            Some(&BETWEEN) if b.len() > 9 => {
                let Some(link) = net.link(&from) else { return };
                let mut s = self.state();
                let Some(me) = s.me else { return };
                let Some(c) = s.call.as_mut().filter(|c| c.tag == b[1..9]) else { return };
                let Some(b) = c.open_from(me, from, &link, &b[9..]) else { return };
                drop(s);
                if matches!(b.first(), Some(&k) if k == Kind::Voice as u8 || k == Kind::Room as u8) {
                    self.sound(net, from, from, &b, None);
                }
            }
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
                    if b.first() == Some(&FOR_YOU) {
                        self.count(b.len());
                        l.sound(b);
                    } else {
                        l.packet(b);
                    }
                }
            }
            Some(&FAN_OUT) if b.len() > 12 => {
                let call: Tag = b[1..9].try_into().expect("it is eight long");
                let ([level, kind, too], rest) = ([b[9], b[10], b[11]], &b[12..]);
                let Some(k) = Kind::of(kind).filter(|_| usize::from(level) < LEVELS) else { return };
                let to = self.state().listeners(call, &from, kind, level);
                if let Some(o) = (too == 1).then(|| self.open(rest)).flatten() {
                    self.sound(net, from, o.from, &o.frame, Some(&o));
                }
                let p: Bytes = [&[FOR_YOU][..], rest].concat().into();
                for l in to.iter().filter_map(|d| net.link(d)).filter(|l| may_carry(l, k)) {
                    self.count(p.len());
                    l.sound(p.clone());
                }
            }
            Some(&WISH) if b.len() == 10 => {
                let who: Tag = b[1..9].try_into().expect("it is eight long");
                let mut s = self.state();
                // Nobody asks for less in someone else's name.
                let hosts = |c: &InCall| c.routes.iter().any(|r| r.path == Path::Host(from));
                if !s.is_from(&from, &who) && !s.call.as_ref().is_some_and(hosts) {
                    return;
                }
                if let Some(c) = &mut s.call
                    && let Some(d) = c.routes.iter().map(|r| r.to).find(|d| tag(d) == who)
                {
                    c.levels.insert(d, b[9].min(LEVELS as u8 - 1));
                }
            }
            Some(&KEY) if b.len() == 10 => {
                let who: Tag = b[1..9].try_into().expect("it is eight long");
                let mut s = self.state();
                if s.is_from(&from, &who)
                    && let Some(x) = &mut s.show
                {
                    x.spread.broken(&who, Instant::now());
                }
            }
            Some(&NOTHING) if b.len() == 9 || b.len() == 13 => {
                let who: Tag = b[1..9].try_into().expect("it is eight long");
                let at = b[9..].try_into().ok().map(u32::from_be_bytes);
                let mut s = self.state();
                if s.is_from(&from, &who)
                    && let Some(x) = &mut s.show
                {
                    x.spread.nothing(&who, at, Instant::now());
                }
            }
            Some(&LATE) if b.len() == 18 => {
                let [by, who]: [Tag; 2] = [1, 9].map(|i| b[i..i + 8].try_into().expect("it is eight long"));
                let mut s = self.state();
                if !s.is_from(&from, &by) {
                    return;
                }
                let Some(x) = &mut s.show else { return };
                let (how, now) = (b[17] & 15, Instant::now());
                if how == How::NoWay as u8 {
                    x.spread.no_way(&by, &who, now);
                } else if how == How::Full as u8 {
                    x.spread.refused(&by, &who, now);
                } else {
                    let full = [None, Some(false), Some(true)][usize::from(b[17] >> 4).min(2)];
                    x.spread.late(Some(&by), &who, how != How::Late as u8, full, now);
                    if how == How::Silent as u8 {
                        x.spread.silent_from(&by, &who, now);
                    }
                }
            }
            Some(&SPREAD) if b.len() > 10 => {
                let (by, n): (Tag, usize) = (b[1..9].try_into().expect("it is eight long"), b[9].into());
                let Some(on) = b.get(10..10 + n * 9) else { return };
                let on: Vec<(Tag, u8)> =
                    on.chunks_exact(9).map(|c| (c[..8].try_into().expect("it is eight long"), c[8])).collect();
                let sealed = &b[10 + n * 9..];
                // Only what is really theirs goes on.
                let Some(o) = self.open(sealed) else { return };
                let whose = self.sound(net, from, o.from, &o.frame, Some(&o));
                if whose.is_none_or(|d| tag(&d) != by) {
                    return;
                }
                let mut s = self.state();
                let most = s.left(Instant::now());
                let State { passes, passing: Some(passing), .. } = &mut *s else { return };
                let Some(all) = passes.get(&by).filter(|all| tag(&from) == by || all.contains(&from)) else { return };
                let (now, mut had) = (Instant::now(), HashSet::new());
                for (t, on) in next_hands(&on) {
                    let Some(d) = all.iter().find(|d| tag(d) == t && **d != from && had.insert(**d)) else { continue };
                    let Some(l) = net.link(d).filter(|l| may_carry(l, Kind::Sound)) else { continue };
                    // A repeat doesn't go on.
                    if self.went_to(&o, d) {
                        continue;
                    }
                    let p = spread_packet(&by, on, sealed);
                    if passing.takes_sound((by, *d), p.len(), most, now) {
                        self.goes_to(&o, d);
                        l.sound(p);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether a device was taken out of the room and still has the keys of the call. Until there are new ones, it could speak
    /// for anyone in there.
    fn is_out(&self, d: &Hash) -> bool {
        self.state().call.as_ref().is_some_and(|c| c.out.contains(d))
    }

    /// A voice goes on to someone else.
    fn count(&self, bytes: usize) {
        let now = Instant::now();
        self.state().voices.get_or_insert_with(|| Voices::new(now)).add(bytes, now);
    }

    fn open(&self, sealed: &[u8]) -> Option<Opened> {
        self.keys.lock().expect("nobody panics here").open(sealed, Instant::now()).ok()
    }

    /// Whether a frame that just opened may play, or has played before. Opening a frame never asks this, so a host can
    /// open the same piece as often as it needs to route it; only the device that plays a frame calls this, once.
    fn fresh(&self, o: &Opened) -> bool {
        self.keys.lock().expect("nobody panics here").fresh(o.key_id, o.count)
    }

    /// Whether this piece was passed on to them before. Each of those who watch gets it once, however often it comes.
    fn went_to(&self, o: &Opened, to: &Hash) -> bool {
        self.keys.lock().expect("nobody panics here").was_passed(o.key_id, o.count, who64(to))
    }

    /// Notes that this piece is passed on to them. That is only done once it is clear that there is room for it, or else
    /// someone could have it refused and the real one would be taken for a repeat.
    fn goes_to(&self, o: &Opened, to: &Hash) {
        self.keys.lock().expect("nobody panics here").passed(o.key_id, o.count, who64(to));
    }

    /// Whether a picture that just opened may be shown here. It has to be a picture, or else someone in the call could
    /// send a friend's voice this way to use up its number, and the real one would be refused. Only the first byte says
    /// that: what follows it is laid out in another way than in a sound.
    fn may_show(&self, o: &Opened) -> bool {
        is_picture(o) && self.fresh(o)
    }

    /// Whether a piece of this kind from them is meant to reach this device. Until the first beat came from them, it
    /// isn't known where they are, so it is let through.
    fn meant(&self, from: &Hash, kind: Kind) -> bool {
        self.state().call.as_ref().is_some_and(|c| {
            let r = c.routes.iter().find(|r| r.to == *from);
            r.is_none_or(|r| r.hears.get(kind as usize) == Some(&true)) && !c.out.contains(from)
        })
    }

    /// Plays someone's sound, which another device may have handed over, if it is meant for this one. What was sealed with the
    /// keys of the call plays only once. Returns whose stream it belongs to, if it does to one.
    fn sound(&self, net: &Net, by: Hash, from: Hash, b: &[u8], sealed: Option<&Opened>) -> Option<Hash> {
        let (kind, level, seq, data) = read_head(b)?;
        let stream = (kind == Kind::Sound).then_some(from);
        if kind == Kind::Video || !self.meant(&from, kind) {
            return stream;
        }
        // Whose stream it is was settled above, so a repeat still goes on to others and only the playing is skipped.
        if sealed.is_some_and(|o| !self.fresh(o)) {
            return stream;
        }
        if kind == Kind::Voice {
            // A piece is ten milliseconds long.
            if by == from
                && let Some(l) = net.link(&by)
            {
                l.heard(u64::from(seq) * 10);
            }
            self.judge(net, by, from, level, seq, warble_voice::jitter::ends(data));
        }
        if let Some(k) = self.sink() {
            k.sound(&from, kind, level, seq, data);
        }
        stream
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

    /// Tells whoever shares something about their stream. That goes straight to them if there is a link, also when someone
    /// hosts the call: they may not know yet who that is, and would take it for a report by someone else.
    fn report(&self, net: &Net, to: &Hash, path: Option<&Path>, b: Vec<u8>) {
        let straight = net.link(to).is_some_and(|l| !l.is_silent());
        self.answer(net, to, path.filter(|_| !straight), b);
    }

    /// A stream came in: one picture of what someone shows, for this device or to be passed on.
    pub fn stream(self: Arc<Self>, net: Net, from: Hash, about: Vec<u8>, mut r: RecvStream) {
        let Ok(a) = unpack_open::<About>(&about) else { return };
        if self.is_out(&from) || matches!(a.to, To::You(_)) && self.state().call.is_none() {
            return;
        }
        tokio::spawn(async move {
            let read = self.coming.read(from, &mut r);
            let Ok(Some((b, _room))) = tokio::time::timeout(Duration::from_secs(3), read).await else { return };
            match &a.to {
                To::You(on) => {
                    let Some(o) = self.open(&b) else { return };
                    let by = o.from;
                    // Only what is really theirs goes on. Passing it to other viewers doesn't depend on whether this
                    // device shows it, so a picture opened again to route it still reaches them.
                    if tag(&by) == a.by {
                        self.pass_picture(&net, &from, &a, on, &b, &o);
                    }
                    // Show it, unless this device has already shown this very picture.
                    if self.may_show(&o) {
                        self.picture(&net, by, &o.frame);
                    }
                }
                To::Device(t) => {
                    let next = net.links().into_iter().find(|l| tag(&l.device()) == *t && l.device() != from);
                    let next = next.filter(|l| may_carry(l, Kind::Video));
                    if let Some(l) = next.filter(|l| self.carries((a.by, l.device()), b.len())) {
                        let about = pack(&About { to: To::You(vec![]), ..a });
                        l.fleeting(&about, &b, VIDEO, patience(a.key)).await;
                    }
                }
            }
        });
    }

    /// Whether this device hands a picture of this size on between two who have no other way to each other. It can't look
    /// into it, so what it does for them has a limit whatever they say, and the one that is set here counts as well.
    fn carries(&self, what: (Tag, Hash), bytes: usize) -> bool {
        let (mut s, now) = (self.state(), Instant::now());
        if s.closed {
            return false;
        }
        let most = s.left(now);
        s.passing.get_or_insert_with(|| Passing::new(0, now)).carries(what, bytes, most, now)
    }

    /// Passes a picture on to others who watch the same stream, as whoever shares it wants to have it.
    fn pass_picture(&self, net: &Net, from: &Hash, a: &About, on: &[(Tag, u8)], b: &Bytes, o: &Opened) {
        if on.is_empty() {
            return;
        }
        // What the picture itself says is from whoever shares it, and the rest only from whoever handed it over.
        let Some(f) = Frame::read(&o.frame) else { return };
        let mut s = self.state();
        let s = &mut *s;
        let (none, most) = (HashSet::new(), s.left(Instant::now()));
        let all = s.passes.get(&a.by).unwrap_or(&none);
        let (Some(rt), Some(passing)) = (&s.rt, &mut s.passing) else { return };
        // It comes from whoever shares it, or from someone else who watches.
        if tag(from) != a.by && !s.call.as_ref().is_some_and(|c| c.routes.iter().any(|r| r.to == *from)) {
            return;
        }
        let now = Instant::now();
        let own = s.show.as_ref().map_or(Own::default(), |x| x.spread.own());
        let (mut news, mut late, mut had) = (vec![], vec![], HashSet::new());
        for (t, on) in next_hands(on) {
            if !had.insert(t) {
                continue;
            }
            // Only between those who watch it.
            let next = all.iter().find(|d| tag(d) == t && *d != from).and_then(|d| Some((d, net.link(d)?)));
            let Some((d, l)) = next.filter(|(_, l)| may_carry(l, Kind::Video)) else {
                // Whoever shares has to find someone else for them. This device may not know them yet, or not help any more.
                if passing.may_tell((a.by, t), now) {
                    news.push((a.by, t, How::NoWay as u8));
                }
                continue;
            };
            let lane = s.lanes.entry((a.by, *d)).or_default();
            // What comes along with a picture is from whoever handed it over. If someone else does that as well and it
            // doesn't fit, it may be made up, so it changes nothing for the real one.
            let alone = lane.going().comes_from(from, now);
            // A repeat doesn't go on, and takes no room either.
            if self.went_to(o, d) {
                continue;
            }
            let before = (!alone).then(|| passing.now((a.by, *d)));
            if !passing.takes((a.by, *d), (a.rate, b.len()), own, most, now) {
                if let Some(x) = before {
                    passing.set_back((a.by, *d), x);
                    continue;
                }
                lane.going().lost = true;
                if passing.may_tell((a.by, t), now) {
                    news.push((a.by, t, How::Full as u8));
                }
                continue;
            }
            self.goes_to(o, d);
            let to = To::You(on.to_vec());
            let about = About { call: a.call, by: a.by, level: f.level, key: f.key, rate: a.rate, to };
            lane.send(rt, l, pack(&about), b.clone(), f.key);
            let news = lane.news();
            if let Some(how) = news {
                log_lane(net, d, lane, how, None);
            }
            late.extend(news.map(|how| (t, how as u8)));
        }
        let used = s.lanes.iter().filter(|(_, l)| l.is_used(now)).map(|((_, d), _)| d);
        let used: HashSet<Hash> = used.chain([from]).copied().collect();
        let mut dropped = usual_delay(net, &used).map(|d| passing.feel(d, own.load, now)).unwrap_or_default();
        if !late.is_empty() && dropped.is_empty() {
            let full = is_full(net, used.iter());
            if full == Some(true) {
                dropped = passing.full(own.load, now);
            }
            if dropped.is_empty() {
                let full = full.map_or(0, |f| 1 + u8::from(f));
                news.extend(late.into_iter().map(|(t, how)| (a.by, t, how | full << 4)));
            }
        }
        for (by, d) in dropped {
            if let Some(l) = s.lanes.get(&(by, d)) {
                l.going().lost = true;
            }
            news.push((by, tag(&d), How::Full as u8));
        }
        self.tell(net, s, &news);
    }

    /// Tells those who share how it goes with what this device passes on for them: whose stream, to whom, and how.
    fn tell(&self, net: &Net, s: &State, news: &[(Tag, Tag, u8)]) {
        let (Some(me), Some(c)) = (s.me, &s.call) else { return };
        for (by, t, how) in news {
            if let Some(r) = c.routes.iter().find(|r| tag(&r.to) == *by) {
                self.report(net, &r.to, Some(&r.path), [&[LATE][..], &tag(&me), t, &[*how]].concat());
            }
        }
    }

    fn picture(&self, net: &Net, from: Hash, b: &[u8]) {
        let Some(f) = Frame::read(b) else { return };
        let mut s = self.state();
        let Some(me) = s.me else { return };
        let Some(c) = &mut s.call else { return };
        if c.out.contains(&from) || c.routes.iter().any(|r| r.to == from && !r.shown) {
            return;
        }
        let level = f.level;
        let (ready, ask) = c.orders.entry(from).or_default().take(f, Instant::now());
        let route = c.routes.iter().find(|r| r.to == from).map(|r| r.path.clone());
        drop(s);
        if ask {
            self.report(net, &from, route.as_ref(), [&[KEY][..], &tag(&me), &[level]].concat());
        }
        if let Some(k) = self.sink() {
            ready.into_iter().for_each(|f| k.video(&from, f));
        }
    }
}

/// Which size to pass on to someone who asked for one: that one, or else the next smaller one that is being sent.
fn fits(came: &[Option<Instant>; LEVELS], want: u8) -> u8 {
    // Levels that someone sends come side by side. One that others have come after for a while has stopped.
    let newest = came.iter().flatten().max().copied();
    let stopped = |t: Instant| newest.is_some_and(|n| n - t > Duration::from_millis(120));
    let live = |l: &u8| came[usize::from(*l)].is_some_and(|t| t.elapsed() < Duration::from_secs(1) && !stopped(t));
    let want = want.min(LEVELS as u8 - 1);
    (want..LEVELS as u8).find(live).or_else(|| (0..want).rev().find(live)).unwrap_or(want)
}

/// How long a picture may take. One that stands by itself is worth more time: on a line that loses a lot, a picture every
/// now and then is better than none at all.
fn patience(key: bool) -> Duration {
    Duration::from_millis(if key { 1500 } else { 400 })
}

/// A picture that takes this much longer than usual shows that the line is too full.
const SLOW: Duration = Duration::from_millis(120);
/// For how long that has to go on.
const LONG: Duration = Duration::from_millis(200);
/// With pictures on their way that are this much older, it makes no sense to send more of them.
const BEHIND: Duration = Duration::from_millis(250);

/// Whoever handed over a picture to be passed on this short a time ago still does so.
const HANDS: Duration = Duration::from_millis(1000);

/// When nothing comes for this long, whoever watches says so. Often there is just nothing new to see.
const QUIET: Duration = Duration::from_millis(1800);

/// How many pictures of a stream wait here at most for one that is missing, and how many bytes they have together.
const EARLY: (usize, usize) = (500, 32 << 20);
/// No picture is larger than this. The largest that Warble makes is a whole one of a stream with 30 Mbit/s, and even a
/// second of that is less than half of it.
const PICTURE: usize = 8 << 20;
/// How much of pictures may be on its way in at the same time, from one device and from all of them.
const COMING: [usize; 2] = [32 << 20, 128 << 20];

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
    /// The device that voices for them go to first.
    fn next(&self) -> &Hash {
        match &self.path {
            Path::Via(d) | Path::Host(d) if self.apart.is_none() => d,
            _ => &self.to,
        }
    }

    fn hears(&self, kind: Kind) -> bool {
        match kind {
            Kind::Voice => self.voice,
            Kind::Room => self.room,
            Kind::Sound | Kind::Video => false,
        }
    }
}

/// What tells those apart who get something from here.
fn who64(h: &Hash) -> u64 {
    u64::from_le_bytes(tag(h))
}

/// Whether what just opened says that it is a picture.
fn is_picture(o: &Opened) -> bool {
    o.frame.first() == Some(&(Kind::Video as u8))
}

/// The sound of a stream for someone who passes it on to these.
fn spread_packet(by: &Tag, on: &[(Tag, u8)], sealed: &[u8]) -> Bytes {
    if on.is_empty() {
        return [&[FOR_YOU][..], sealed].concat().into();
    }
    let mut p = vec![SPREAD];
    p.extend(by);
    p.push(on.len() as u8);
    on.iter().for_each(|(t, n)| p.extend(t.iter().chain([n])));
    p.extend(sealed);
    p.into()
}

impl Pair {
    /// Brings it up to date with the link that is there now.
    fn meet(&mut self, link: &Link) -> Option<&Zeroizing<[u8; 32]>> {
        let secret = link.secret()?;
        if self.links.first().is_none_or(|l| **l != *secret) {
            self.links.insert(0, Zeroizing::new(*secret));
            self.links.truncate(2);
            self.sounds.clear();
            self.ears = None;
        }
        self.links.first()
    }
}

impl InCall {
    fn new(id: Hash) -> Self {
        Self {
            id,
            tag: tag(&id),
            at: HashMap::new(),
            routes: vec![],
            out: HashSet::new(),
            levels: HashMap::new(),
            narrow: HashMap::new(),
            sounds: HashMap::new(),
            video: None,
            base: None,
            place: 0,
            pairs: HashMap::new(),
            who: HashSet::new(),
            rooms: vec![],
            next: None,
            ears: HashMap::new(),
            pads: [0; LEVELS],
            orders: HashMap::new(),
        }
    }

    fn pair(&mut self, d: Hash) -> &mut Pair {
        let new = || Pair { links: vec![], epoch: Hash::ZERO, sounds: HashMap::new(), ears: None };
        self.pairs.entry(d).or_insert_with(new)
    }

    /// Seals a voice for one device that doesn't have the call's keys.
    fn seal_for(&mut self, me: Hash, r: &Route, link: &Link, kind: Kind, b: &[u8]) -> Option<Vec<u8>> {
        let epoch = r.apart?;
        let room = self.rooms.iter().find(|(e, _)| *e == epoch)?.1.clone();
        let call = self.id;
        let p = self.pair(r.to);
        let secret = p.meet(link)?.clone();
        if p.epoch != epoch {
            p.epoch = epoch;
            p.sounds.clear();
        }
        if let std::collections::hash_map::Entry::Vacant(e) = p.sounds.entry(kind) {
            e.insert(Sender::new(between(&secret, (&epoch, &room), &call, &me, &r.to), 0).ok()?);
        }
        p.sounds.get_mut(&kind)?.seal(b).ok()
    }

    /// Opens what a device sealed only for this one. It has to be in the call, as far as everyone can see.
    fn open_from(&mut self, me: Hash, from: Hash, link: &Link, b: &[u8]) -> Option<Vec<u8>> {
        if !self.routes.iter().any(|r| r.to == from) {
            return None;
        }
        let (rooms, call) = (self.rooms.clone(), self.id);
        let p = self.pair(from);
        p.meet(link)?;
        let Pair { links, ears, .. } = p;
        let ears = ears.get_or_insert_with(|| {
            let of = |l: &Zeroizing<[u8; 32]>| {
                rooms.iter().map(|(e, k)| between(l, (e, k), &call, &from, &me)).collect::<Vec<_>>()
            };
            Receiver::of(from, links.iter().flat_map(of))
        });
        ears.open(b, Instant::now()).ok().map(|o| o.frame)
    }

    /// How long the sounds are that go through a relay, now that there is one of this length.
    fn pad(&mut self, level: u8, len: usize) -> usize {
        let pad = &mut self.pads[usize::from(level)];
        *pad = (*pad).max(len).max(64);
        *pad
    }

    /// What seals a kind of sound, and how long the ones for a relay are.
    fn seal(&mut self, kind: Kind, level: u8, len: usize) -> Option<(&mut Sender, usize)> {
        let pad = self.pad(level, len);
        let base = self.base.clone()?;
        if let std::collections::hash_map::Entry::Vacant(e) = self.sounds.entry(kind)
            && let Ok(x) = Sender::new(base, self.place)
        {
            e.insert(x);
        }
        Some((self.sounds.get_mut(&kind)?, pad))
    }

    /// The level of a stream's sound for those who get it together: one that suits all of them.
    fn level_of(&mut self, net: Option<&Net>, x: &Copy) -> u8 {
        let narrow = net.and_then(|n| n.link(&x.via.unwrap_or(x.to))).is_some_and(|l| is_narrow(&l));
        let mut all = self.levels.iter().filter(|(d, _)| **d == x.to || x.on.iter().any(|(t, _)| tag(d) == *t));
        if narrow { LEVELS as u8 - 1 } else { all.by_ref().map(|(_, l)| *l).max().unwrap_or(0) }
    }

    fn spread_sound(&mut self, net: &Net, mine: &Tag, all: &[Copy], level: u8, seq: u32, data: &[u8]) {
        let Some((seal, pad)) = self.seal(Kind::Sound, level, data.len()).filter(|_| !all.is_empty()) else { return };
        let mut made: [Option<Vec<u8>>; 2] = [None, None];
        for x in all {
            let Some(l) = net.link(&x.via.unwrap_or(x.to)).filter(|l| may_carry(l, Kind::Sound)) else { continue };
            let relayed = l.is_relayed();
            let sealed = &mut made[usize::from(relayed)];
            if sealed.is_none() {
                *sealed = seal.seal(&head(Kind::Sound, level, seq, data, if relayed { pad } else { 0 })).ok();
            }
            let Some(b) = sealed.as_deref() else { continue };
            if x.via.is_some() {
                l.sound([&[PASS_STREAM][..], &tag(&x.to), &[FOR_YOU], b].concat().into());
                continue;
            }
            // Only so many of them fit into one packet.
            let most = (l.packet_size().saturating_sub(b.len() + 10) / 9).clamp(1, 255);
            let mut on: Vec<(Tag, u8)> = vec![];
            for (t, below) in next_hands(&x.on) {
                if !on.is_empty() && on.len() + 1 + below.len() > most {
                    l.sound(spread_packet(mine, &std::mem::take(&mut on), b));
                }
                on.push((t, below.len() as u8));
                on.extend(below);
            }
            l.sound(spread_packet(mine, &on, b));
        }
    }

    /// Goes over to the last keys.
    fn speak(&mut self) {
        let Some(base) = self.next.take() else { return };
        for x in self.sounds.values_mut().chain(&mut self.video) {
            let _ = x.rekey(base.clone());
        }
        self.base = Some(base);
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
        // One in another size may be older than those that are here already.
        let old = self.last.is_some_and(|(_, at)| f.at < at && at - f.at < 5000);
        if f.key && if f.level == self.level { self.next.is_none_or(|n| f.seq >= n) } else { !old } {
            // Everything before it is history.
            (self.level, self.next) = (f.level, Some(f.seq));
            self.early.retain(|s, x| *s > f.seq && x.level == f.level);
        }
        if self.next.is_some() && f.level != self.level {
            // It is one of the last in a size that this device doesn't get any more, unless nothing else comes.
            let ask = self.last.is_none_or(|(t, _)| now - t > Duration::from_millis(500)) && self.may_ask(now);
            return (vec![], ask);
        }
        let Some(next) = self.next else { return (vec![], self.may_ask(now)) };
        self.last = Some((now, f.at));
        if f.seq < next {
            return (vec![], false);
        }
        let held: usize = self.early.values().map(|f| f.data.len()).sum();
        if f.seq > next && (self.early.len() >= EARLY.0 || held + f.data.len() > EARLY.1) {
            // Nobody can make this device hold more than that, and what is missing hardly comes any more.
            (self.next, self.since) = (None, None);
            self.early.clear();
            return (vec![], self.may_ask(now));
        }
        self.early.insert(f.seq, f);
        let mut out = vec![];
        while let Some(f) = self.next.and_then(|n| self.early.remove(&n)) {
            // Nobody gets to the last number there is, but someone may say so.
            self.next = f.seq.checked_add(1);
            out.push(f);
        }
        if self.early.is_empty() {
            self.since = None;
            return (out, false);
        }
        // One is missing. If only a part of it got lost, that is sent again, which takes a while on a long way. After that
        // the stream goes on from the next that stands by itself.
        let since = *self.since.get_or_insert(now);
        if now - since > Duration::from_millis(400) {
            (self.next, self.since) = (None, None);
            self.early.clear();
            return (out, self.may_ask(now));
        }
        (out, false)
    }

    /// Whether nothing has come for so long that it is time to say so.
    fn is_quiet(&mut self, now: Instant) -> bool {
        let last = self.last.map(|(t, _)| t).max(self.quiet);
        if last.is_some_and(|t| now - t < QUIET) {
            return false;
        }
        self.quiet = Some(now);
        last.is_some()
    }

    fn may_ask(&mut self, now: Instant) -> bool {
        let yes = self.asked.is_none_or(|t| now - t > Duration::from_millis(400));
        if yes {
            self.asked = Some(now);
        }
        yes
    }
}

#[cfg(test)]
mod broken;
#[cfg(test)]
mod many;

#[cfg(test)]
mod tests {
    use warble_crypto::hybrid::{Key, Seed};
    use warble_crypto::random;
    use warble_net::{Event, Finder, Here, Options, Peer};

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
        let hears = HashMap::from([(tag(&a), [vec![b, c, d], vec![b]])]);
        let mut s = State { fans: vec![Fan { call, hears }], ..State::default() };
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

    /// Two devices with a link between them: each with its network, what comes in there, and its name.
    async fn two() -> [(Net, warble_net::Incoming, Hash); 2] {
        let dev = async || {
            let (secret, device) = (random::<32>(), Hash(random()));
            let key = Key::from_seed(&Seed::new());
            let address = warble_net::address_of(&secret);
            let ties = Finder::new(&secret, b"").ties(&device, b"", None, false);
            let peer = Peer {
                device,
                key: key.public().clone(),
                address,
                dial: true,
                close: true,
                public: true,
                seen: 0,
                ties,
            };
            let o = Options { address: secret, device, key, port: 0, outside: false };
            let (net, inc) = Net::start(o).await.unwrap();
            (net, inc, peer)
        };
        let ((a, mut to_a, pa), (b, to_b, pb)) = (dev().await, dev().await);
        a.set_peers(vec![pb.clone()]);
        b.set_peers(vec![pa.clone()]);
        let here = Here { direct: vec![([127, 0, 0, 1], b.port()).into()], relays: vec![] };
        a.hint(&pb.device, here);
        while tokio::time::timeout(WAIT, to_a.events.recv()).await.unwrap().is_some_and(|e| !matches!(e, Event::Up(_)))
        {
        }
        let start = Instant::now();
        while b.link(&pa.device).is_none() {
            assert!(start.elapsed() < WAIT);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        [(a, to_a, pa.device), (b, to_b, pb.device)]
    }

    const WAIT: Duration = Duration::from_secs(20);

    /// The one who shares may not know yet who hosts the call.
    #[tokio::test(flavor = "multi_thread")]
    async fn reports_go_straight() {
        let [(_a, mut to_a, da), (b, _to_b, db)] = two().await;
        let hub = Hub::default();
        hub.start(db, b);
        let base = Base { epoch: 1, key: random::<32>().into() };
        hub.set_call(Hash([9; 48]), 0, base, HashMap::from([(0, db), (1, da)]), false, false);
        hub.set_routes(
            vec![Route {
                to: da,
                path: Path::Host(Hash([7; 48])),
                between: vec![],
                voice: true,
                room: false,
                hears: [true; 3],
                shown: true,
                apart: None,
            }],
            vec![],
            HashSet::new(),
        );
        // It can get lost, so it is said again and again, as in a call.
        let start = Instant::now();
        let (from, b) = loop {
            hub.broken(&da);
            if let Ok(p) = tokio::time::timeout(Duration::from_millis(500), to_a.packets.recv()).await {
                break p.unwrap();
            }
            assert!(start.elapsed() < 2 * WAIT);
        };
        assert_eq!((from, &b[..9]), (db, &[&[KEY][..], &tag(&db)].concat()[..]));
    }

    /// Someone who watches, too, hands a picture to whoever passes the stream on, and says things about it that aren't so.
    /// The real one still gets to those behind them, once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_picture_from_the_wrong_hands() {
        let [(_a, mut to_a, viewer), (b, _to_b, me)] = two().await;
        let (sharer, other) = (Hash([3; 48]), Hash([4; 48]));
        let hub = Hub::default();
        hub.start(me, b.clone());
        let base = Base { epoch: 1, key: random::<32>().into() };
        let at = HashMap::from([(0, me), (1, sharer), (2, viewer), (3, other)]);
        hub.set_call(Hash([9; 48]), 0, base.clone(), at, false, false);
        let route = |to| Route {
            to,
            path: Path::Direct,
            between: vec![],
            voice: true,
            room: false,
            hears: [true; 3],
            shown: to == sharer,
            apart: None,
        };
        hub.set_routes([sharer, viewer, other].map(route).into(), vec![], HashSet::new());
        hub.set_passes(HashMap::from([(tag(&sharer), [viewer, other].into())]), None, 50_000);
        let mut s = Sender::new(base, 1).unwrap();
        for seq in 0..20u32 {
            let key = seq == 0 || seq == 10;
            let f = Frame { seq, key, codec: H264, size: (320, 180), data: vec![seq as u8; 900], ..Frame::default() };
            let b1 = Bytes::from(s.seal(&f.write()).unwrap());
            let o = hub.open(&b1).unwrap();
            let on = vec![(tag(&viewer), 0)];
            let about = |rate, key| About {
                call: tag(&Hash([9; 48])),
                by: tag(&sharer),
                level: 0,
                key,
                rate,
                to: To::You(on.clone()),
            };
            if seq > 0 {
                hub.pass_picture(&b, &other, &about(u32::MAX, key), &on, &b1, &o);
            }
            if seq == 10 {
                hub.pass_picture(&b, &other, &about(1000, false), &on, &b1, &o);
            }
            for _ in 0..3 {
                hub.pass_picture(&b, &sharer, &about(1000, key), &on, &b1, &o);
            }
            let (from, about, mut r) = tokio::time::timeout(WAIT, to_a.streams.recv())
                .await
                .unwrap_or_else(|_| panic!("number {seq} doesn't come"))
                .unwrap();
            let a = unpack_open::<About>(&about).unwrap();
            assert_eq!((from, a.by, a.key, a.rate), (me, tag(&sharer), key, 1000), "number {seq}");
            assert_eq!(r.read_to_end(10_000).await.unwrap(), b1, "number {seq}");
        }
        let more = tokio::time::timeout(Duration::from_millis(300), to_a.streams.recv()).await;
        assert!(more.is_err(), "each of them comes once");
    }

    /// Only whoever listens, or whoever passes it on to them, says what their line can carry.
    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_asks_for_less_for_someone_else() {
        let [(_a, _to_a, other), (b, _to_b, me)] = two().await;
        let (listener, hub) = (Hash([5; 48]), Hub::default());
        hub.start(me, b.clone());
        let base = Base { epoch: 1, key: random::<32>().into() };
        let at = HashMap::from([(0, me), (1, other), (2, listener)]);
        hub.set_call(Hash([9; 48]), 0, base, at, false, false);
        let set = |path| {
            let hears = [true; 3];
            let r = Route {
                to: listener,
                path,
                between: vec![],
                voice: true,
                room: false,
                hears,
                shown: false,
                apart: None,
            };
            hub.set_routes(vec![r], vec![], HashSet::new());
        };
        let level = || hub.state().call.as_ref().unwrap().levels.get(&listener).copied();
        let wish = |n: u8| Bytes::from([&[WISH][..], &tag(&listener), &[n]].concat());
        set(Path::Direct);
        hub.packet(&b, other, wish(2));
        assert_eq!(level(), None);
        hub.packet(&b, listener, wish(1));
        assert_eq!(level(), Some(1));
        for path in [Path::Via(other), Path::Host(other)] {
            hub.packet(&b, listener, wish(0));
            set(path);
            hub.packet(&b, other, wish(2));
            assert_eq!(level(), Some(2));
        }
    }

    /// Someone in the call sends whatever a changed app could, sealed with the right keys or not. Nothing falls over, and
    /// a friend's pictures still get here.
    #[tokio::test(flavor = "multi_thread")]
    async fn nonsense_of_every_kind() {
        struct Seen(Mutex<HashMap<Hash, Vec<u32>>>);
        impl Sink for Seen {
            fn sound(&self, _: &Hash, _: Kind, _: u8, _: u32, _: &[u8]) {}
            fn video(&self, from: &Hash, f: Frame) {
                self.0.lock().unwrap().entry(*from).or_default().push(f.seq);
            }
            fn call(&self, _: &[Hash]) {}
        }
        let [(a, _to_a, bad), (b, mut to_b, me)] = two().await;
        let (friend, hub) = (Hash([4; 48]), Arc::new(Hub::default()));
        let seen = Arc::new(Seen(Mutex::default()));
        hub.start(me, b.clone());
        hub.listen(Some(seen.clone()));
        let (call, base) = (Hash([9; 48]), Base { epoch: 1, key: random::<32>().into() });
        hub.set_call(call, 0, base.clone(), HashMap::from([(0, me), (1, bad), (2, friend)]), false, false);
        let route = |to| {
            let hears = [true; 3];
            Route { to, path: Path::Direct, between: vec![], voice: true, room: true, hears, shown: true, apart: None }
        };
        hub.set_routes([bad, friend].map(route).into(), vec![], HashSet::new());
        let seat = Seat { want: crate::wire::Want { level: 0, plays: 1 }, via: None, helps: true };
        hub.set_show(&BTreeMap::from([(bad, seat), (friend, seat)]), &[8000, 3000, 600], 50_000);
        hub.set_passes(HashMap::from([(tag(&friend), [bad].into()), (tag(&bad), [friend].into())]), None, 50_000);
        let (mut theirs, mut good) = (Sender::new(base.clone(), 1).unwrap(), Sender::new(base, 2).unwrap());
        let mut x = 1u64;
        let mut roll = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let names = [me, bad, friend, Hash([7; 48])].map(|h| tag(&h));
        let link = a.link(&me).unwrap();
        let take = |from, about: Vec<u8>, r| {
            let a = unpack_open::<About>(&about).ok();
            let from = if a.is_some_and(|a| a.by == names[2]) { friend } else { from };
            hub.clone().stream(b.clone(), from, about, r);
        };
        for n in 0..10_000u32 {
            // What is inside: a kind, a level, and then any numbers, often the highest or none.
            let mut inside = vec![roll(6) as u8, roll(5) as u8];
            inside.extend((0..roll(40)).map(|_| [0, 255, 1, 128, n as u8][roll(5)]));
            let sealed = theirs.seal(&inside).unwrap();
            let list: Vec<u8> = (0..roll(6)).flat_map(|_| [&names[roll(4)][..], &[roll(256) as u8]].concat()).collect();
            let mut p = vec![roll(13) as u8];
            for _ in 0..roll(5) {
                match roll(5) {
                    0 | 1 => p.extend(names[roll(4)]),
                    2 => p.extend([(list.len() / 9) as u8].iter().chain(&list)),
                    3 => p.extend(&sealed),
                    _ => p.extend((0..roll(8)).map(|_| [0, 255, 1, 2, n as u8][roll(5)])),
                }
            }
            hub.packet(&b, bad, p.into());
            if n % 100 == 0 {
                let to = |roll: &mut dyn FnMut(usize) -> usize| match roll(3) {
                    0 => To::Device(names[roll(4)]),
                    _ => To::You((0..roll(300)).map(|_| (names[roll(4)], roll(256) as u8)).collect()),
                };
                let (by, rate) = (names[roll(4)], [0, 1000, u32::MAX][roll(3)]);
                let a =
                    About { call: tag(&call), by, level: roll(256) as u8, key: roll(2) == 0, rate, to: to(&mut roll) };
                let about = if roll(4) == 0 { sealed.clone() } else { pack(&a) };
                link.fleeting(&about, &sealed, 20, Duration::from_secs(1)).await;
                // One of a friend comes in between, as if it came straight from them.
                let seq = n / 100;
                let f =
                    Frame { seq, key: seq == 0, codec: H264, size: (320, 180), data: vec![1; 50], ..Frame::default() };
                let (sealed, to) = (good.seal(&f.write()).unwrap(), To::You(vec![]));
                let a = About { call: tag(&call), by: names[2], level: 0, key: f.key, rate: 1000, to };
                link.fleeting(&pack(&a), &sealed, 20, Duration::from_secs(1)).await;
                while let Ok((from, about, r)) = to_b.streams.try_recv() {
                    take(from, about, r);
                }
            }
        }
        // On a busy computer, the last ones are still on their way.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10)
            && seen.0.lock().unwrap().get(&friend).is_none_or(|s| s.len() < 100)
        {
            if let Ok(Some((from, about, r))) =
                tokio::time::timeout(Duration::from_millis(100), to_b.streams.recv()).await
            {
                take(from, about, r);
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let seen = seen.0.lock().unwrap();
        assert_eq!(seen.get(&friend).map(Vec::len), Some(100), "{:?}", seen.get(&friend));
        assert!(seen[&friend].is_sorted());
        assert!(hub.coming.0.lock().unwrap().is_empty());
        drop(hub.state());
    }

    /// A voice piece sent through the stream path must not take its number: the kind is checked before `fresh`, so the
    /// real voice still plays. A genuine picture does take its number, once.
    #[test]
    fn a_voice_piece_on_the_stream_path_keeps_its_number() {
        let hub = Hub::default();
        let base = Base { epoch: 1, key: random::<32>().into() };
        let (me, friend) = (Hash([10; 48]), Hash([11; 48]));
        hub.set_call(Hash([9; 48]), 0, base.clone(), HashMap::from([(0, me), (1, friend)]), false, false);
        // The friend is place 1 in the call and shares the base key, as every member does.
        let mut friends = Sender::new(base, 1).unwrap();

        // Their voice piece, aimed at this device as if it were a picture.
        let voice = friends.seal(&head(Kind::Voice, 0, 42, b"hello", 0)).unwrap();
        let o = hub.open(&voice).unwrap();
        assert_eq!(read_head(&o.frame).map(|h| h.0), Some(Kind::Voice));
        assert!(!hub.may_show(&o), "a voice piece is not shown as a picture");
        // Because it was turned away for its kind, its number is untouched: the real voice still plays, once.
        assert!(hub.fresh(&o), "the friend's real voice piece is not refused");
        assert!(!hub.fresh(&o), "and only the real play takes the number");

        // A genuine picture from them is shown and takes its own number, once.
        let f = Frame { level: 0, seq: 7, key: true, codec: H264, size: (0, 0), at: 0, data: vec![1, 2, 3] };
        let picture = friends.seal(&f.write()).unwrap();
        let o = hub.open(&picture).unwrap();
        assert!(hub.may_show(&o), "a real picture is shown");
        assert!(!hub.may_show(&o), "but not a second time");
    }

    /// Where little changes, pictures are tiny, and their numbers get large after a while.
    #[test]
    fn small_pictures_are_shown_after_a_while() {
        let hub = Hub::default();
        let base = Base { epoch: 1, key: random::<32>().into() };
        let (me, friend) = (Hash([10; 48]), Hash([11; 48]));
        hub.set_call(Hash([9; 48]), 0, base.clone(), HashMap::from([(0, me), (1, friend)]), false, false);
        let mut friends = Sender::new(base, 1).unwrap();
        for (seq, len) in [(0, 20), (59, 30), (5000, 40), (40_000, 900), (65_535, 60), (u32::MAX, 1)] {
            let f = Frame { seq, codec: H264, data: vec![7; len], ..Frame::default() };
            let o = hub.open(&friends.seal(&f.write()).unwrap()).unwrap();
            assert!(hub.may_show(&o), "number {seq} with {len} bytes");
        }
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
