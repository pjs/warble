// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeping a link to every device it is told about.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use iroh::endpoint::{
    ConnectError, ConnectWithOptsError, Connection, ConnectionError, IncomingAddr, QuicTransportConfig, RecvStream,
    SendStream, presets,
};
use iroh::{
    Endpoint, EndpointAddr, PublicKey, RelayConfig, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, SetOnce, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{timeout, timeout_at};
use tracing::{debug, trace};
use warble_crypto::hybrid::{Key, Public, Signature};
use warble_crypto::pair::{self, Side};
use warble_crypto::{Hash, pack, unpack_open};
use zeroize::Zeroizing;

use crate::door::{self, Door, Lead, Talk, To, Ways};
use crate::gap;
use crate::meet;
use crate::names::{self, Names, Pair};
use crate::relay::{Pins, RelaySpec};
use crate::{
    DOOR, Error, LINK, MESSAGE, Result, Ties, VERSION, exporter, failed, is_quantum_safe, lan, read_frame, write_frame,
};

/// A device to keep a link to.
#[derive(Clone, Debug)]
pub struct Peer {
    pub device: Hash,
    pub key: Public,
    pub address: [u8; 32],
    /// Whether to look for it. Without this it only gets in when it comes by itself.
    pub dial: bool,
    /// Whether it belongs to someone close, and not just to one of many in a big room. Those are called more often while
    /// they are away.
    pub close: bool,
    /// Whether a room or chat that both are in allows the public relays.
    pub public: bool,
    /// When it was last here, in milliseconds. In a big room those who were here lately are called first.
    pub seen: i64,
    /// What the two leave records for each other in the DHT under, next to the address keys.
    pub ties: Ties,
}

pub struct Options {
    /// The secret half of this device's address key.
    pub address: [u8; 32],
    pub device: Hash,
    pub key: Key,
    /// The port from last time, so that other people's routers and notes still fit.
    pub port: u16,
    /// Whether to look on the same network and in the DHT, and to ask the router for a port. Tests turn all of it off.
    pub outside: bool,
}

/// Where a device can be found.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Here {
    pub direct: Vec<SocketAddr>,
    pub relays: Vec<RelaySpec>,
}

impl Here {
    pub(crate) fn of(a: &EndpointAddr) -> Self {
        let relays = a.relay_urls().map(|u| RelaySpec { url: u.to_string(), cert: None }).collect();
        Self { direct: a.ip_addrs().copied().collect(), relays }
    }

    /// The same without the public relays, for someone who may not be called over one.
    pub fn without_public(mut self) -> Self {
        self.relays.retain(|r| crate::relay::address(&r.url).is_none_or(|u| !crate::relay::is_public(&u)));
        self
    }

    pub(crate) fn transports(&self, direct: bool) -> Vec<TransportAddr> {
        let ips = self.direct.iter().filter(|_| direct).map(|a| TransportAddr::Ip(*a));
        let relays = self.relays.iter().filter_map(|r| Some(TransportAddr::Relay(r.url.parse().ok()?)));
        ips.chain(relays).collect()
    }

    /// Where to look for someone who didn't answer at any of these addresses so far. Every address costs 12 kB each time,
    /// and most of those on a network of their own lead nowhere from here.
    ///
    /// Two routers only let something through if both sides try it at the same moment, so the public ones are always among
    /// them, and also those on the same network as this device. The others take turns.
    pub(crate) fn likely(&self, own: &[SocketAddr], turn: usize) -> Self {
        let net = |a: &SocketAddr| match a.ip().to_canonical() {
            IpAddr::V4(a) => a.octets()[..3].to_vec(),
            IpAddr::V6(a) => a.octets()[..8].to_vec(),
        };
        let own: HashSet<_> = own.iter().map(net).collect();
        let mut count = HashMap::new();
        let (mut direct, others): (Vec<_>, Vec<_>) = self.direct.iter().copied().partition(|a| {
            let near = own.contains(&net(a));
            // Some networks that programs make use the addresses that providers keep for themselves.
            let inner =
                matches!(a.ip().to_canonical(), IpAddr::V4(a) if a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64);
            if (is_private(a.ip()) || inner) && !near {
                return false;
            }
            let n = count.entry((near, a.is_ipv4())).or_insert(0);
            *n += 1;
            *n <= 2
        });
        direct.extend((!others.is_empty()).then(|| others[turn % others.len()]));
        Self { direct, relays: self.relays.clone() }
    }

    fn merge(&mut self, other: Self) {
        for a in other.direct {
            self.direct.retain(|x| *x != a);
            self.direct.insert(0, a);
        }
        for r in other.relays {
            self.relays.retain(|x| x.url != r.url);
            self.relays.insert(0, r);
        }
        self.direct.truncate(16);
        self.relays.truncate(4);
    }
}

/// How two devices reach each other.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Way {
    /// On the same network.
    Lan,
    #[default]
    Direct,
    /// The same, over IPv6.
    DirectV6,
    Relay,
}

pub enum Event {
    /// A device proved who it is, and the link is ready.
    Up(Link),
    /// The link to a device is gone. With `true`, it said goodbye.
    Down(Hash, bool),
    Message(Hash, Vec<u8>),
    /// A device asks for something, usually a file.
    Asked(Hash, Vec<u8>, Request),
    /// The way to a device changed.
    Way(Hash, Way),
    /// This device can be found somewhere else now.
    Here(Here),
    /// Someone came to a door.
    Knock(Talk),
}

/// Both halves of a stream that carries one question and its answer.
pub struct Request {
    pub send: SendStream,
    pub recv: RecvStream,
}

struct Inner {
    device: Hash,
    #[cfg(feature = "pretend")]
    own: Hash,
    way: Mutex<Way>,
    conn: Connection,
    dialer: [u8; 32],
    call: Call,
    /// This device called as the one that it was before.
    as_former_device: bool,
    /// The other device started it, and nothing that went out before can have opened the way for it.
    unasked: bool,
    run: u64,
    out: mpsc::UnboundedSender<Vec<u8>>,
    first: mpsc::UnboundedSender<Vec<u8>>,
    keys: mpsc::UnboundedSender<Vec<u8>>,
    /// Version 1 takes only one stream beside the usual one.
    is_old: bool,
    /// The same for the big ones, on a stream of their own.
    big: mpsc::UnboundedSender<Vec<u8>>,
    pace: Arc<Pace>,
    files: Arc<AtomicUsize>,
    began: Instant,
    lately: Mutex<Lately>,
    came: Mutex<Came>,
    /// What voices between the two ends can be sealed with, once someone has asked for it.
    voices: OnceLock<Zeroizing<[u8; 32]>>,
    /// A message went out.
    wrote: Arc<Notify>,
}

/// The keys that a device had before.
#[derive(Clone)]
pub struct Former {
    /// The secret half of the address key.
    pub address: [u8; 32],
    /// The device itself, if it was another one.
    pub device: Option<(Hash, Arc<Key>)>,
    /// What it shared then with the one that is called.
    pub ties: Ties,
}

/// Under which key this device made or took a call.
#[derive(Clone, Copy, PartialEq)]
enum Call {
    Usual,
    /// Someone who was removed was called back, in a way that doesn't show them an IP address.
    Back,
    /// Someone was called who may know this device only under the keys it had before.
    Former,
}

/// How many bytes each second a public relay takes from every device, about, without what goes on beside the voices and the
/// big messages of a call.
const LINE: f32 = 58_000.0;
/// What is big gets what the voices leave of that, but no more than the first of these, and never less than the second.
const PACE: (f32, f32) = (45_000.0, 6_000.0);
/// When everything on the way there takes this much longer than usual, the line is full, and what is big waits.
const FULL: Duration = Duration::from_millis(100);
/// It never waits longer than this for that, because the line may be full of what someone else sends.
const FULL_FOR: Duration = Duration::from_secs(1);
/// Then the line is taken to be slower by so many bytes each second, and as time goes by, by fewer and fewer.
const SLOWER: (f32, f32) = (8_000.0, 1_000.0);
/// What each packet with a sound in it takes on top on the way over a relay.
const AROUND: usize = 80;
/// This many may go out at once.
const PIECE: usize = 4096;
/// Someone who hasn't said anything for this long may still go on.
const TALKS: Duration = Duration::from_secs(10);

/// Something as small as this goes out at once, such as that someone was removed.
const AT_ONCE: usize = 8192;

/// Lets out only so much at a time to public relays while this device is in a call. They don't take more, so everything
/// else would have to queue behind it, voices as well.
#[derive(Default)]
struct Pace {
    on: Arc<AtomicBool>,
    line: Mutex<Line>,
    sounds: Mutex<Sounds>,
    /// Whose it is.
    #[cfg(feature = "pretend")]
    own: std::sync::OnceLock<Hash>,
}

#[derive(Default)]
struct Line {
    /// When it is free again.
    next: Option<Instant>,
    /// What waits for that.
    waits: BTreeSet<Turn>,
    count: u64,
    /// How much longer than usual it lately took to get to each device.
    late: HashMap<Hash, (Duration, Instant)>,
    /// Since when it is full, and by how many bytes each second it seemed slower than usual then.
    full: Option<Instant>,
    slower: Option<(f32, Instant)>,
}

impl Line {
    /// How much longer than usual everything takes. Where only one device is far away, that isn't due to this line.
    fn late(&self, now: Instant) -> Duration {
        let new = self.late.values().filter(|(_, t)| now.saturating_duration_since(*t) < Duration::from_secs(1));
        new.map(|(l, _)| *l).min().unwrap_or_default()
    }

    /// Whether what is big has to wait until there is less on the line.
    fn is_full(&mut self, now: Instant) -> bool {
        if self.late(now) < FULL {
            self.full = None;
            return false;
        }
        let since = *self.full.get_or_insert(now);
        if since == now {
            self.slower = Some(((self.slower(now) + SLOWER.0).min(LINE / 2.0), now));
        }
        now - since < FULL_FOR
    }

    fn slower(&self, now: Instant) -> f32 {
        self.slower.map_or(0.0, |(s, t)| (s - SLOWER.1 * (now - t).as_secs_f32()).max(0.0))
    }
}

/// What goes out first, and among the same, what came first. It doesn't matter who that is for: if all of it were on its
/// way at once, all of it would be late.
type Turn = (Rank, u64);

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Rank {
    /// The keys of a call.
    Keys,
    Usual,
    /// What others don't have to wait for.
    Big,
}

/// Something that waits for its turn, until it no longer does.
struct Waits<'a>(&'a Pace, Turn);

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.line().waits.remove(&self.1);
    }
}

/// The sounds that went out lately.
#[derive(Default)]
struct Sounds {
    /// When the last one did, to anyone.
    last: Option<Instant>,
    /// How many bytes of them went over a public relay since a moment ago, and how many each second before that.
    since: Option<(Instant, usize)>,
    rate: f32,
}

impl Sounds {
    fn note(&mut self, public: usize, now: Instant) {
        self.last = Some(now);
        let (from, bytes) = self.since.get_or_insert((now, 0));
        *bytes += public;
        let took = now - *from;
        if took >= Duration::from_millis(400) {
            self.rate = *bytes as f32 / took.as_secs_f32();
            self.since = None;
        }
    }
}

impl Pace {
    /// Whether there are voices that have to get past everything else. Before anyone in a call can hear this device, there
    /// are none, and the keys that it takes to hear someone should be there as soon as possible.
    fn has_voices(&self) -> bool {
        self.sounds.lock().expect("nobody panics here").last.is_some_and(|t| t.elapsed() < TALKS)
    }

    /// How long this many bytes take beside the voices, on a line that is slower than usual by so much.
    fn takes(&self, bytes: usize, slower: f32) -> Duration {
        let s = self.sounds.lock().expect("nobody panics here");
        // Someone who has just stopped may go on.
        let voices = if s.last.is_some_and(|t| t.elapsed() < TALKS) { s.rate } else { 0.0 };
        Duration::from_secs_f32(bytes as f32 / (LINE - slower - voices).clamp(PACE.1, PACE.0))
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().expect("nobody panics here")
    }

    fn holds(&self, conn: &Connection) -> bool {
        self.on.load(Ordering::Relaxed) && goes_public(conn)
    }

    fn turn(&self, rank: Rank) -> Turn {
        let mut l = self.line();
        l.count += 1;
        (rank, l.count)
    }

    /// These bytes go out now, so everything that waits does so for longer.
    fn note(&self, conn: &Connection, bytes: usize) {
        if self.holds(conn) {
            let (mut l, now) = (self.line(), Instant::now());
            l.next = Some(l.next.map_or(now, |t| t.max(now)) + self.takes(bytes, l.slower(now)));
        }
    }

    /// Waits until this many bytes may go out.
    async fn wait(&self, conn: &Connection, turn: Turn, bytes: usize) {
        if self.holds(conn) {
            self.in_turn(turn, bytes).await;
        }
    }

    /// Whatever is stuck on a dead line meanwhile doesn't wait here, so it holds up nobody else.
    async fn in_turn(&self, turn: Turn, bytes: usize) {
        self.line().waits.insert(turn);
        let _waits = Waits(self, turn);
        while self.on.load(Ordering::Relaxed) {
            let at = {
                let (mut l, now) = (self.line(), Instant::now());
                // Being woken a little late doesn't make it slower.
                let next = l.next.map_or(now, |t| t.max(now - LATE));
                if next <= now && l.waits.first() == Some(&turn) && !l.is_full(now) {
                    // If it is still full, the next one waits just as long.
                    l.full = None;
                    l.next = Some(next + self.takes(bytes, l.slower(now)));
                    return;
                }
                next.max(now + Duration::from_millis(5))
            };
            tokio::time::sleep_until(at.into()).await;
        }
    }
}

/// Whether a connection goes over one of the public relays.
fn goes_public(conn: &Connection) -> bool {
    let paths = conn.paths();
    let p = paths.iter().find(|p| p.is_selected());
    p.is_some_and(|p| matches!(p.remote_addr(), TransportAddr::Relay(u) if crate::relay::is_public(u)))
}

/// What a device says when it closes a link on purpose.
const BYE: &[u8] = b"bye";
/// The same for a link that is about to be followed by another one.
const AGAIN: &[u8] = b"again";

/// What a link closes with. The numbers have to stay the same in all versions.
const WEAK: u32 = 1;
const UNKNOWN: u32 = 2;
const DOUBLE: u32 = 3;
const STRANGE: u32 = 4;

/// How many packets may wait for the rest of the program. Once half of them do, every link gets only `FEW` a second, which
/// is more than ten people talking through one host need.
const PACKETS: usize = 4096;
const FEW: f32 = 1000.0;

/// Lets so many through each second, and a tenth of that at once.
struct Few {
    left: f32,
    at: Instant,
}

impl Few {
    fn new(at: Instant) -> Self {
        Self { left: FEW / 10.0, at }
    }

    fn takes(&mut self, now: Instant) -> bool {
        let new = now.duration_since(self.at).as_secs_f32() * FEW;
        (self.left, self.at) = ((self.left + new).min(FEW / 10.0), now);
        let yes = self.left >= 1.0;
        self.left -= if yes { 1.0 } else { 0.0 };
        yes
    }
}

/// Without some small messages a call falls apart, so nothing that goes on a stream comes before them.
pub(crate) const FIRST: i32 = 32;
/// The keys of a call, so that everyone in it can hear the others.
const KEYS: i32 = 31;
/// Everything about rooms and people.
const MESSAGES: i32 = 30;
/// Big messages, which the others needn't wait for.
const BIG: i32 = 25;
/// Being woken this much too late is normal.
const LATE: Duration = Duration::from_millis(50);
/// After this long without a packet that way, a router no longer lets an answer in.
const SHUT: Duration = Duration::from_secs(90);
/// How often a link looks at itself.
const LOOK: Duration = Duration::from_millis(700);
/// A link that has stood for a while, outside a call and with little going over it, leaves out all but one of so many
/// looks. All such links look in the same moment, so that the processor wakes up once for all of them.
const SELDOM: u32 = 4;
/// From when on that is.
const SETTLED: Duration = Duration::from_secs(30);
/// How many calm looks in a row it takes to believe that a longer way is there to stay.
const CALM: u32 = 14;
/// A link that gave no answer for this many looks in a row carries nothing.
const DEAD: u32 = 4;

/// How long a link to someone who was removed lasts.
const FAREWELL: Duration = Duration::from_secs(60);
/// If that ended early, they may come again for this long. After that they have heard it.
const HEARD: Duration = Duration::from_secs(3 * 60);
/// When someone who still comes hears it once more.
const REMIND: Duration = Duration::from_secs(24 * 60 * 60);
/// How long to leave someone alone who was called back.
const CALL_BACK: Duration = Duration::from_secs(60);
/// How many devices are called under an old address key at once.
const FORMER: usize = 4;

/// How long it takes at most until someone is called again who has just been here, or is with others now.
const SOON: f32 = 120.0;
/// This often in a row someone is looked for at every address they ever had. After that, only at some each time.
pub(crate) const EVERYWHERE: usize = 3;
/// Two devices that didn't find each other for a while try it again at the same moment, this often.
const MEET: u64 = 5 * 60_000;
/// Whoever looks for many tries each of them less often, down to this.
const RARELY: u64 = MEET << 4;
/// How long before such a moment two devices that may have lost each other get ready to meet, and how long they stay.
const READY: Duration = Duration::from_secs(5);
const STAY: Duration = Duration::from_secs(60);
/// After a start, and when someone unknown calls, they may both be there just now. So for a while there are moments in
/// between, which have to be a whole part of [`MEET`]: the other one may only know of the usual ones.
const MEET_SOON: u64 = MEET / 4;
const HURRY: Duration = Duration::from_secs(15 * 60);
/// With how many others at most a device tries that at the same moment.
const MEETINGS: usize = 4;
/// How long there is for each of those who are away.
const EACH: u64 = 30_000;
/// The clock and who is away are looked at this often while it waits for that moment.
const GLANCE: Duration = Duration::from_secs(60);
/// After a start, this many of those who aren't close are looked for at once. Everyone else has their turn later, one after
/// the other. Looking for a hundred people at once takes thousands of packets each second.
const AT_FIRST: usize = 8;
/// In a big room, this many of those who are there are called at once, and the others bit by bit. Until then, what they say
/// comes from the first ones.
const CALLED: usize = 6;
/// How long someone is expected who was found where only the members of a room are, and how many of them at once.
const EXPECTED: Duration = Duration::from_secs(3 * 60);
const EXPECTED_MOST: usize = 32;
/// How long there is for each of the others, in milliseconds. A new link takes more than a hundred packets.
const LINK_EACH: u64 = 150;
/// The one of two who doesn't start calls this much later, if they still have no link.
const SECOND: Duration = Duration::from_millis(1500);
/// Those who were last here within the same time of this length, in milliseconds, come in any order.
const SAME: i64 = 5 * 60_000;
/// How long after one the next one has their turn.
const TURN: Duration = Duration::from_millis(1300);
/// Someone who was seen this long ago is there.
const BACK: Duration = Duration::from_secs(3);
/// How long a link may go on over a public relay after the last room that they share has turned those off.
const STRAYS: Duration = Duration::from_secs(5);
/// For how long someone who was met at a door is called more often.
const MET: Duration = Duration::from_secs(20);
/// How often someone is tried at once because others have a link to them now.
const STIR: Duration = Duration::from_secs(3 * 60);

/// Packets that take this much longer than usual wait somewhere behind many others.
const JAMMED: Duration = Duration::from_millis(400);
/// How many bytes of packets may wait in this program until the line has room.
const WAITING: usize = 64 << 10;
/// When some have waited for this long without a break, there are more of them than the line takes. From then on, only
/// this many bytes may wait.
const STANDS: (Duration, usize) = (Duration::from_millis(250), 2000);

/// How a link has been doing in the last few seconds.
struct Lately {
    /// The shortest time to the other device and back.
    best: Duration,
    /// The shortest one since only little goes over the link, and how many looks that has been.
    calm: (Duration, u32),
    /// What the counters said at the last look: bytes sent, packets sent, packets lost, and what came in.
    seen: [u64; 4],
    /// Packets sent and lost, where the older ones count less and less.
    packets: [f32; 2],
    /// For how many looks in a row nothing has come in.
    quiet: u32,
    /// Little goes over the link.
    little: bool,
    told: Duration,
    /// When a sound last went out.
    sound: Instant,
    /// Since when packets have been waiting without a break.
    waits: Option<Instant>,
}

/// How long sounds from the other device are on their way, compared to the fastest ones. Answers only tell how long both
/// ways take together.
#[derive(Default)]
struct Came {
    /// When the first one came. The times are counted from there.
    first: Option<Instant>,
    /// By how much the clock here was ahead of the one there for the fastest one, in this stretch of time and in the one
    /// before.
    best: [Option<i64>; 2],
    turn: Option<Instant>,
    last: Option<(i64, Instant)>,
}

impl Came {
    fn note(&mut self, made: u64, now: Instant) {
        let first = *self.first.get_or_insert(now);
        let ahead = (now - first).as_millis() as i64 - made as i64;
        // They count from the beginning again after a long time, or with a new microphone.
        if self.last.is_some_and(|(l, _)| (l - ahead).abs() > 5000) {
            self.best = [None; 2];
        }
        // The two clocks don't go equally fast, and the way may have changed.
        if self.turn.is_none_or(|t| now - t > Duration::from_secs(60)) {
            (self.best, self.turn) = ([None, self.best[0]], Some(now));
        }
        self.best[0] = Some(self.best[0].map_or(ahead, |b| b.min(ahead)));
        self.last = Some((ahead, now));
    }

    /// How much longer the last one was on its way than the fastest, unless that was a while ago.
    fn late(&self, now: Instant) -> Duration {
        let last = self.last.filter(|(_, t)| now.saturating_duration_since(*t) < Duration::from_millis(500));
        let best = self.best.iter().flatten().min();
        last.zip(best).map_or(Duration::ZERO, |((l, _), b)| Duration::from_millis((l - b).max(0) as u64))
    }
}

impl Lately {
    fn new() -> Self {
        let best = Duration::MAX;
        Self {
            best,
            calm: (best, 0),
            seen: [0; 4],
            packets: [0.0; 2],
            quiet: 0,
            little: false,
            told: Duration::ZERO,
            sound: Instant::now(),
            waits: None,
        }
    }

    /// Takes in what the counters say now, after the time of so many looks. Returns whether nothing came in since the
    /// last one.
    fn look(&mut self, seen: [u64; 4], rtt: Duration, looks: u32) -> bool {
        let [bytes, sent, lost, came] = std::array::from_fn(|i| seen[i].saturating_sub(self.seen[i]));
        self.seen = seen;
        for (all, new) in self.packets.iter_mut().zip([sent, lost]) {
            *all = *all * 0.9f32.powi(looks as i32) + new as f32;
        }
        self.best = self.best.min(rtt);
        // While this device sends a lot, a longer way may be its own doing. Otherwise the way has changed.
        self.little = bytes < 24_000;
        self.calm =
            if self.little && came > 0 { (self.calm.0.min(rtt), self.calm.1 + looks) } else { (Duration::MAX, 0) };
        if self.calm.1 >= CALM {
            (self.best, self.calm) = (self.calm.0, (Duration::MAX, 0));
        }
        came == 0
    }

    fn is_silent(&self) -> bool {
        self.quiet >= DEAD
    }

    fn loss(&self) -> f32 {
        let [sent, lost] = self.packets;
        if sent < 50.0 { 0.0 } else { lost / sent }
    }
}

/// A link to a device that proved who it is.
#[derive(Clone)]
pub struct Link(Arc<Inner>);

impl Link {
    pub fn device(&self) -> Hash {
        self.0.device
    }

    pub fn way(&self) -> Way {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_far(&self.0.own, &self.0.device) {
            return Way::Relay;
        }
        *self.0.way.lock().expect("nobody panics here")
    }

    pub fn is_relayed(&self) -> bool {
        self.way() == Way::Relay
    }

    /// A secret that only the two ends of this very link know, for voices between them. Both have proved who they are, so
    /// nobody in between has it.
    pub fn secret(&self) -> Option<&[u8; 32]> {
        if self.0.voices.get().is_none() {
            let _ = self.0.voices.set(Zeroizing::new(crate::voices(&self.0.conn).ok()?));
        }
        self.0.voices.get().map(|s| &**s)
    }

    /// How many bytes this device has sent over it.
    pub fn sent(&self) -> u64 {
        self.0.conn.stats().udp_tx.bytes
    }

    /// How many files go over it right now. Whoever sends one counts it here.
    pub fn files(&self) -> &Arc<AtomicUsize> {
        &self.0.files
    }

    /// The relay that it goes over, if there is one.
    fn relay(&self) -> Option<RelayUrl> {
        match self.0.conn.paths().iter().find(|p| p.is_selected())?.remote_addr() {
            TransportAddr::Relay(u) => Some(u.clone()),
            _ => None,
        }
    }

    /// Whether it goes over one, or could.
    fn has_public_relay(&self) -> bool {
        let paths = self.0.conn.paths();
        paths.iter().any(|p| matches!(p.remote_addr(), TransportAddr::Relay(u) if crate::relay::is_public(u)))
    }

    /// Whether it goes over one of the public relays, and not over one that belongs to a room.
    pub fn is_public(&self) -> bool {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_far(&self.0.own, &self.0.device) {
            return true;
        }
        goes_public(&self.0.conn)
    }

    /// Waits until this many bytes may go out without holding up the voices of a call.
    pub async fn pace(&self, bytes: usize) {
        let turn = self.0.pace.turn(Rank::Big);
        self.0.pace.wait(&self.0.conn, turn, bytes).await;
    }

    /// Whether the other device came in by itself, so that this one can be reached from outside. After an introduction
    /// both dial at once, and then each router lets the other one in only because its own device has just called there.
    pub fn is_unasked(&self) -> bool {
        self.0.unasked
    }

    /// Whether they were called under an old address key and may not know the new one yet.
    pub fn is_former(&self) -> bool {
        self.0.call == Call::Former
    }

    /// Whether they take this device for the one that it was before.
    pub fn is_as_former_device(&self) -> bool {
        self.0.as_former_device
    }

    pub fn age(&self) -> Duration {
        self.0.began.elapsed()
    }

    /// Whether they have version 1, which doesn't know voices for a single device.
    pub fn is_old(&self) -> bool {
        self.0.is_old
    }

    /// Sends a message. They arrive in order.
    pub fn send(&self, b: Vec<u8>) {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_silent(&self.0.own, &self.0.device) {
            return;
        }
        let _ = self.0.out.send(b);
    }

    /// Sends a small message that doesn't wait for any other. These arrive in order among themselves, as with the next two.
    pub fn send_first(&self, b: Vec<u8>) {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_silent(&self.0.own, &self.0.device) {
            return;
        }
        let _ = if self.0.is_old { &self.0.out } else { &self.0.first }.send(b);
    }

    /// Sends what comes once more in its place among the others, ahead of them. A version 1 only gets it there. What is
    /// big goes with the keys, or it would hold up the voices of a call.
    pub fn send_ahead(&self, b: Vec<u8>) {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_silent(&self.0.own, &self.0.device) {
            return;
        }
        if !self.0.is_old {
            let _ = if b.len() <= AT_ONCE { &self.0.first } else { &self.0.keys }.send(b);
        }
    }

    /// Sends the keys of a call, which go ahead of everything else that takes a while.
    pub fn send_keys(&self, b: Vec<u8>) {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_small(&self.0.own, &self.0.device) {
            return;
        }
        let _ = if self.0.is_old { &self.0.big } else { &self.0.keys }.send(b);
    }

    /// Sends a message that takes a while on a slow line, so that others don't have to wait for it.
    pub fn send_big(&self, b: Vec<u8>) {
        #[cfg(feature = "pretend")]
        if crate::pretend::is_small(&self.0.own, &self.0.device) {
            return;
        }
        let _ = self.0.big.send(b);
    }

    /// Sends a packet that may get lost, ahead of everything else.
    pub fn packet(&self, b: Bytes) {
        let _ = self.0.conn.send_datagram(b);
    }

    /// Sends a piece of sound. Where the line is jammed, only one now and then goes out, which shows when it is free again.
    /// All of them would only keep it jammed, and be heard long after they were said. The same goes for what waits here for
    /// a line that takes less than what is said.
    pub fn sound(&self, b: Bytes) {
        let (late, now) = (self.delay_there(), Instant::now());
        // The later everything is, the less may go on top of it.
        let apart = Duration::from_millis(if late > JAMMED * 2 { 100 } else { 60 });
        if self.is_public() {
            self.0.pace.line().late.insert(self.0.device, (late, now));
        }
        let waiting = WAITING.saturating_sub(self.0.conn.datagram_send_buffer_space());
        let mut l = self.lately();
        // A few bytes are always taken, and every packet is longer than that.
        l.waits = if waiting < 64 { None } else { l.waits.or(Some(now)) };
        let stands = waiting > STANDS.1 && l.waits.is_some_and(|w| now.duration_since(w) > STANDS.0);
        if stands || late > JAMMED && now.duration_since(l.sound) < apart {
            return;
        }
        l.sound = now;
        drop(l);
        let public = if self.is_public() { b.len() + AROUND } else { 0 };
        self.0.pace.sounds.lock().expect("nobody panics here").note(public, now);
        self.packet(b);
    }

    pub fn packet_size(&self) -> usize {
        self.0.conn.max_datagram_size().unwrap_or(1100)
    }

    /// Sends something that is worth nothing later, on a stream that starts with a few bytes about what it is. Returns
    /// whether the other device has all of it. Once the time is up, what hasn't gone out yet never does, so it can't
    /// pile up on a line that is too slow for it.
    pub async fn fleeting(&self, about: &[u8], what: &[u8], priority: i32, time: Duration) -> bool {
        let until = tokio::time::Instant::now() + time;
        let Ok(Ok(mut s)) = tokio::time::timeout_at(until, self.0.conn.open_uni()).await else { return false };
        // What began first is to be there first.
        let _ = (s.set_priority(priority), s.set_incremental(false));
        let all = async {
            write_frame(&mut s, about).await?;
            s.write_all(what).await.map_err(failed)?;
            s.finish().map_err(failed)?;
            Ok::<_, Error>(matches!(s.stopped().await, Ok(None)))
        };
        let there = matches!(tokio::time::timeout_at(until, all).await, Ok(Ok(true)));
        if !there {
            let _ = s.reset(4u32.into());
        }
        there
    }

    /// Asks for something.
    pub async fn ask(&self, what: &[u8], priority: i32) -> Result<Request> {
        let (mut send, recv) = self.0.conn.open_bi().await.map_err(failed)?;
        let _ = send.set_priority(priority);
        write_frame(&mut send, what).await?;
        Ok(Request { send, recv })
    }

    /// The time to the other device and back.
    pub fn rtt(&self) -> Duration {
        let paths = self.0.conn.paths();
        let all = || paths.iter();
        let rtt = all().find(|p| p.is_selected()).or_else(|| all().next()).map_or(Duration::ZERO, |p| p.rtt());
        #[cfg(feature = "pretend")]
        let rtt = rtt + crate::pretend::delay(&self.0.own, &self.0.device);
        rtt
    }

    fn lately(&self) -> MutexGuard<'_, Lately> {
        self.0.lately.lock().expect("nobody panics here")
    }

    /// How much longer packets take now than usual, because something fills the line.
    pub fn delay(&self) -> Duration {
        let now = self.rtt();
        let mut l = self.lately();
        l.best = l.best.min(now);
        now - l.best
    }

    /// How much longer packets take to the other device than usual. If it is the way back that takes longer, this device
    /// can go on talking to them.
    fn delay_there(&self) -> Duration {
        self.delay().saturating_sub(self.came().late(Instant::now()))
    }

    /// Whether so much waits to be sent that nobody could talk over it.
    pub fn is_jammed(&self) -> bool {
        self.delay_there() > JAMMED
    }

    fn came(&self) -> MutexGuard<'_, Came> {
        self.0.came.lock().expect("nobody panics here")
    }

    /// A sound of the other device came straight from it, which was made at this time by its own clock, in milliseconds.
    pub fn heard(&self, made: u64) {
        self.came().note(made, Instant::now());
    }

    /// The part of the packets that got lost in the last few seconds.
    pub fn loss(&self) -> f32 {
        self.lately().loss()
    }

    /// Whether nothing has come back for a while during a call. It may still come to life again.
    pub fn is_silent(&self) -> bool {
        self.lately().is_silent()
    }

    /// Waits until the line has room for something big, but never for long.
    pub async fn room(&self) {
        let until = Instant::now() + Duration::from_millis(500);
        let mut n = 0;
        while self.delay() > Duration::from_millis(80) {
            if Instant::now() > until {
                // It was given time to drain, so what takes so long isn't what this device sent. The way got longer.
                let now = self.rtt();
                self.lately().best = now;
                return;
            }
            // How long it takes only shows on what is sent.
            if n % 3 == 0 {
                self.packet(Bytes::new());
            }
            n += 1;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// How long to wait before looking again. When nothing came the last time, whoever is still there answers within
    /// moments, and in a call it matters to find out soon if they aren't.
    fn next_look(&self) -> Duration {
        let l = self.lately();
        if l.quiet == 0 || l.is_silent() { LOOK } else { self.rtt().clamp(LOOK / 3, LOOK) }
    }

    /// Whether it is enough to look at it now and then.
    fn is_settled(&self) -> bool {
        let l = self.lately();
        l.little && l.quiet == 0 && self.0.began.elapsed() > SETTLED
    }

    /// Looks at how the link does, and in a call whether it still does anything. Returns whether there is something to
    /// tell about it.
    fn look(&self, watchful: bool, looks: u32) -> bool {
        let rtt = self.rtt();
        let c = self.0.conn.stats();
        let mut l = self.lately();
        let was = l.is_silent();
        let nothing = l.look([c.udp_tx.bytes, c.sent_packets, c.lost_packets, c.udp_rx.datagrams], rtt, looks);
        // A link that was found dead stays that way until something comes, also when the call is over.
        l.quiet = if nothing && (watchful || was) { l.quiet.saturating_add(1) } else { 0 };
        let news = l.is_silent() != was || rtt.abs_diff(l.told) > Duration::from_millis(20).max(l.told / 4);
        if news {
            l.told = rtt;
        }
        let ask = l.quiet > 0;
        drop(l);
        if ask {
            // Whoever is still there answers this.
            self.packet(Bytes::new());
        }
        news
    }

    /// The address this device sees the other one at, if there is a straight way.
    pub fn seen_at(&self) -> Option<SocketAddr> {
        let paths = self.0.conn.paths();
        paths.iter().find_map(|p| match p.remote_addr() {
            TransportAddr::Ip(a) => Some(SocketAddr::new(a.ip().to_canonical(), a.port())),
            _ => None,
        })
    }

    pub fn close(&self) {
        self.0.conn.close(0u32.into(), BYE);
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The first thing each side says.
#[derive(Serialize, Deserialize)]
struct Hello {
    version: u16,
    device: Hash,
    /// A random number for as long as the app runs, to tell a restarted device from one that has two links.
    run: u64,
    sig: Signature,
}

#[cfg(fuzzing)]
pub(crate) fn junk(b: &[u8]) {
    let _ = unpack_open::<Hello>(b);
    if let Ok(h) = unpack_open::<Here>(b) {
        h.transports(true);
    }
}

#[derive(Default)]
struct State {
    /// The address of this device.
    me: [u8; 32],
    peers: HashMap<[u8; 32], Peer>,
    /// The keys that the devices to look for use at the front door when they come back under another one.
    callers: HashMap<[u8; 32], [u8; 32]>,
    /// When someone who was removed was last called back.
    called: HashMap<[u8; 32], Instant>,
    /// Since when someone who was removed hears it, and whether they had all the time for it.
    told: HashMap<[u8; 32], (Instant, bool)>,
    /// The devices that may know only the old keys of this one, and what finds them with those.
    former: HashMap<[u8; 32], (Former, Names)>,
    /// Those among them whom nobody here can tell anything.
    lost: HashSet<Hash>,
    /// Since when one of them may be there.
    hurry: Option<Instant>,
    dials: HashMap<[u8; 32], (JoinHandle<()>, Arc<Notify>)>,
    links: HashMap<Hash, Link>,
    hints: HashMap<[u8; 32], Here>,
    relays: BTreeSet<String>,
    here: Here,
    /// When each of them was last dialed, and when someone last said that they are back.
    dialed: HashMap<[u8; 32], Instant>,
    back: HashMap<[u8; 32], Instant>,
    /// Who was just met at a door, and whether this device looks for them at every public relay until they are linked.
    met: HashMap<[u8; 32], (Instant, bool)>,
    /// Who is still to be tried again since this device woke up, one after the other, and whose turn it is.
    queue: VecDeque<[u8; 32]>,
    turns: HashSet<[u8; 32]>,
    /// The devices that others have links to.
    about: HashSet<Hash>,
    /// Those who may call over a relay although this device doesn't know them yet, and since when.
    expected: HashMap<[u8; 32], Instant>,
    /// The devices that this one needs a link to at once, as those in the same call.
    wanted: HashSet<Hash>,
    /// When one of those that others have links to was last tried because of that.
    stirred: HashMap<Hash, Instant>,
    /// How many links in a row were given up for a new one without any use.
    vain: HashMap<Hash, u32>,
    outer: Outer,
}

/// How long it is until two devices call each other the next time, if this one looks for so many who are away.
///
/// Both work out the same moment, also if one of them looks for more than the other. Behind two routers that let nobody in
/// it only works for both at once, and nothing else may tell them when the other one is there.
fn until_meeting(now: Duration, one: &[u8; 32], other: &[u8; 32], away: usize) -> Duration {
    until_turn(now, one, other, (0..4).map(|n| MEET << n).find(|e| away as u64 * EACH <= *e).unwrap_or(RARELY))
}

/// The same for a given number of milliseconds from one time to the next.
fn until_turn(now: Duration, one: &[u8; 32], other: &[u8; 32], every: u64) -> Duration {
    let number = |a: &[u8; 32]| a.iter().take(8).fold(0u64, |n, b| n << 8 | u64::from(*b));
    let at = (number(one) ^ number(other)) % RARELY;
    Duration::from_millis((at % every + every - now.as_millis() as u64 % every) % every)
}

/// The addresses of this device behind its router.
#[derive(Default)]
struct Outer {
    /// What the router gave.
    mapped: Option<SocketAddr>,
    /// Where others see this device, the last one first.
    seen: Vec<(Hash, SocketAddr)>,
    /// Where the DHT sees this PC, with the port that most routers keep. It counts until someone sees more.
    guess: Option<SocketAddr>,
    /// What the endpoint was told.
    told: BTreeSet<SocketAddr>,
}

impl State {
    fn ties(&self) -> HashMap<[u8; 32], Ties> {
        self.peers.values().filter(|p| p.dial).map(|p| (p.address, p.ties)).collect()
    }

    /// Everyone this device looks for: first those who are close, then those who were here last.
    ///
    /// Whoever leaves notes the same time for all who stay. So that not everyone tries the same few of them first, their
    /// order is another one on each device.
    fn in_turn(&self) -> Vec<&Peer> {
        let mut all: Vec<_> = self.peers.values().filter(|p| p.dial).collect();
        // Every bit of both addresses' beginnings counts, or devices whose own begins alike would have the same order.
        let begin = |a: &[u8; 32]| a.first_chunk().map_or(0, |b| u64::from_be_bytes(*b));
        let mix = |p: &Peer| ((begin(&p.address) ^ begin(&self.me)).wrapping_mul(0x9E37_79B9_7F4A_7C15), p.address);
        all.sort_by_cached_key(|p| (!p.close, Reverse(p.seen / SAME), mix(p)));
        all
    }

    /// Those who aren't looked for at once.
    fn later(&self) -> Vec<[u8; 32]> {
        self.in_turn().into_iter().filter(|p| !p.close).skip(AT_FIRST).map(|p| p.address).collect()
    }

    /// Whether the public relays are allowed for the links to a device.
    fn is_public(&self, device: &Hash) -> bool {
        self.peers.values().any(|p| p.device == *device && p.public)
    }

    fn may_use_public(&self, address: &[u8; 32]) -> bool {
        self.peers.get(address).is_some_and(|p| p.public)
    }

    /// Where someone may be called, as far as that is known.
    fn place(&self, address: &[u8; 32]) -> Here {
        let all = self.hints.get(address).cloned().unwrap_or_default();
        if self.may_use_public(address) { all } else { all.without_public() }
    }

    /// Whether someone was met at a door a moment ago.
    fn was_met(&self, address: &[u8; 32]) -> bool {
        self.met.get(address).is_some_and(|(t, _)| t.elapsed() < MET)
    }

    /// Whether someone is there: others see them, or they were just seen.
    fn is_there(&self, p: &Peer) -> bool {
        self.links.contains_key(&p.device) || self.about.contains(&p.device) || self.was_found(p, BACK)
    }

    /// Whether someone was seen in this time.
    fn was_found(&self, p: &Peer, lately: Duration) -> bool {
        self.back.get(&p.address).is_some_and(|t| t.elapsed() < lately)
    }

    /// How many of those who are like this one can't be reached. Someone close only counts those who are close.
    fn away(&self, close: bool) -> usize {
        let is_away = |p: &&Peer| p.dial && !self.links.contains_key(&p.device) && !self.about.contains(&p.device);
        self.peers.values().filter(is_away).filter(|p| p.close || !close).count()
    }

    /// How long someone in a big room who is there waits for the first call, and with it for everything that comes with a
    /// new link. Both sides come to about the same moment, and one of the two calls first, so that it rarely takes two
    /// calls for one link.
    fn hold(&self, address: &[u8; 32]) -> Duration {
        let Some(p) = self.peers.get(address) else { return Duration::ZERO };
        let is_there = |p: &Peer| self.is_there(p) || self.was_found(p, STAY);
        if p.close || self.was_met(address) || self.wanted.contains(&p.device) || !is_there(p) {
            return Duration::ZERO;
        }
        let there: Vec<_> = self.peers.values().filter(|p| p.dial && !p.close && is_there(p)).collect();
        if there.len() <= CALLED {
            return Duration::ZERO;
        }
        let number = |a: &[u8; 32]| a.iter().take(8).fold(0u64, |n, b| n << 8 | u64::from(*b));
        let mix = |a: &[u8; 32]| number(a) ^ number(&self.me);
        let second = if self.me > *address { SECOND } else { Duration::ZERO };
        if there.iter().filter(|o| mix(&o.address) < mix(address)).count() < CALLED {
            return second;
        }
        Duration::from_millis(mix(address) % (there.len().next_power_of_two() as u64 * LINK_EACH)) + second
    }

    /// Lets someone be tried now.
    fn has_turn(&mut self, address: [u8; 32]) {
        if let Some((_, wake)) = self.dials.get(&address) {
            wake.notify_one();
            self.turns.insert(address);
        }
    }

    /// Whether someone was removed and knows it. If they saw every time that this device is online, they would learn
    /// when that is.
    fn has_heard(&self, address: &[u8; 32]) -> bool {
        self.told.get(address).is_some_and(|(t, all)| t.elapsed() < REMIND && (*all || t.elapsed() >= HEARD))
    }
}

impl Outer {
    fn want(&self, linked: impl Fn(&Hash) -> bool) -> BTreeSet<SocketAddr> {
        let live = self.seen.iter().any(|(d, _)| linked(d));
        let mut seen: Vec<SocketAddr> = vec![];
        for (_, a) in self.seen.iter().filter(|(d, _)| !live || linked(d)) {
            if !seen.contains(a) {
                seen.push(*a);
            }
        }
        // Behind some routers everyone sees another port, which is of no use to anyone else.
        let guess = self.guess.filter(|_| seen.is_empty());
        seen.into_iter().take(2).chain(self.mapped).chain(guess).collect()
    }
}

struct Shared {
    /// It takes a moment to open. Whoever needs it before that waits.
    endpoint: SetOnce<Endpoint>,
    key: Key,
    device: Hash,
    address: [u8; 32],
    secret: [u8; 32],
    names: Names,
    dht: names::Way,
    /// The first random number of a program takes a while, so this one is only drawn when there is a link.
    run: LazyLock<u64>,
    pins: Pins,
    outside: bool,
    state: Mutex<State>,
    events: mpsc::Sender<Event>,
    packets: mpsc::Sender<(Hash, Bytes)>,
    streams: mpsc::Sender<(Hash, Vec<u8>, RecvStream)>,
    known: watch::Sender<Vec<[u8; 32]>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// Keeps the router's port open.
    router: Mutex<Option<JoinHandle<()>>>,
    watchful: AtomicBool,
    /// That has just changed.
    closer: Notify,
    born: Instant,
    pace: Arc<Pace>,
    /// Something about the addresses behind the router changed.
    moved: Notify,
    /// Holds back those who are called under an old address key.
    turns: Semaphore,
    /// The same for meetings.
    meetings: Arc<Semaphore>,
}

/// What comes in, sorted by how much it hurries.
pub struct Incoming {
    pub events: mpsc::Receiver<Event>,
    pub packets: mpsc::Receiver<(Hash, Bytes)>,
    pub streams: mpsc::Receiver<(Hash, Vec<u8>, RecvStream)>,
}

/// All links of this device.
#[derive(Clone)]
pub struct Net(Arc<Shared>);

/// How much may be on its way on one stream before the other side has read it.
const AHEAD: u32 = 8 << 20;

/// The settings of a link, made with whether this device is in a call.
pub(crate) fn transport(call: Arc<AtomicBool>) -> QuicTransportConfig {
    QuicTransportConfig::builder()
        // Someone whose connection dies shows as reconnecting, and drops off after about 10 seconds.
        .max_idle_timeout(Some(Duration::from_secs(12).try_into().expect("this is a valid time")))
        .keep_alive_interval(Duration::from_secs(3))
        .datagram_receive_buffer_size(Some(1 << 20))
        // A few frames of voice, no more. What is late is worth nothing.
        .datagram_send_buffer_size(WAITING)
        // A file fills a fast line even if it is a long one. Nobody can make this device hold more than all of it.
        .stream_receive_window(AHEAD.into())
        .receive_window((4 * AHEAD).into())
        .send_window(2 * u64::from(AHEAD))
        .max_concurrent_uni_streams(1024u32.into())
        .congestion_controller_factory(std::sync::Arc::new(crate::line::Short(call)))
        .build()
}

/// Whether an address is one that only the same network can use.
pub fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => {
            a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

impl Net {
    pub async fn start(o: Options) -> Result<(Self, Incoming)> {
        let (net, incoming, opens) = Self::new(o);
        opens.await?;
        Ok((net, incoming))
    }

    /// Has no links yet, and gets none until what comes with it is done, which opens the way out. If that fails, there is
    /// no use in going on.
    pub fn new(o: Options) -> (Self, Incoming, impl Future<Output = Result<()>> + Send + 'static) {
        let pins = Pins::default();
        let pace: Arc<Pace> = Arc::default();
        #[cfg(feature = "pretend")]
        if let Some(r) = crate::pretend::public() {
            pins.add(&r);
        }
        let secret = SecretKey::from_bytes(&o.address);
        let (events, r1) = mpsc::channel(1024);
        let (packets, r2) = mpsc::channel(PACKETS);
        let (streams, r3) = mpsc::channel(256);
        let known = watch::Sender::new(vec![]);
        let shared = Shared {
            endpoint: SetOnce::new(),
            watchful: AtomicBool::new(false),
            closer: Notify::new(),
            born: Instant::now(),
            pace,
            router: Mutex::default(),
            address: *secret.public().as_bytes(),
            secret: o.address,
            names: Names::new(o.address),
            dht: names::Way::default(),
            key: o.key,
            device: o.device,
            run: LazyLock::new(|| u64::from_be_bytes(warble_crypto::random())),
            pins,
            outside: o.outside,
            state: Mutex::new(State {
                me: *secret.public().as_bytes(),
                hurry: Some(Instant::now()),
                ..State::default()
            }),
            events,
            packets,
            streams,
            known,
            tasks: Mutex::default(),
            moved: Notify::new(),
            turns: Semaphore::new(FORMER),
            meetings: Arc::new(Semaphore::new(MEETINGS)),
        };
        let net = Self(Arc::new(shared));
        (net.clone(), Incoming { events: r1, packets: r2, streams: r3 }, net.open(secret, o.port))
    }

    async fn open(self, secret: SecretKey, port: u16) -> Result<()> {
        let (pins, outside) = (&self.0.pins, self.0.outside);
        let make = |port: u16| -> Result<iroh::endpoint::Builder> {
            let mut b = Endpoint::builder(presets::Empty)
                .crypto_provider(crate::provider())
                .secret_key(secret.clone())
                .alpns(vec![LINK.to_vec(), DOOR.to_vec()])
                .transport_config(transport(self.0.pace.on.clone()))
                .ca_tls_config(pins.trust())
                .relay_mode(RelayMode::Custom(RelayMap::empty()));
            #[cfg(feature = "pretend")]
            if let Some(at) = crate::pretend::name_server() {
                b = b.dns_resolver(iroh::dns::DnsResolver::with_nameserver(at));
            }
            if port != 0 {
                b = door::bind(b.clear_ip_transports(), port)?;
            }
            #[cfg(feature = "pretend")]
            if crate::pretend::slow().is_some() {
                b = b.clear_ip_transports();
            }
            Ok(b)
        };
        let mut endpoint = None;
        for port in [port, crate::free_port()].into_iter().filter(|p| *p != 0) {
            match make(port)?.bind().await {
                Ok(e) => {
                    endpoint = Some(e);
                    break;
                }
                Err(e) => debug!("the port is taken: {e}"),
            }
        }
        let endpoint = match endpoint {
            Some(e) => e,
            None => make(0)?.bind().await.map_err(failed)?,
        };
        let _ = self.0.endpoint.set(endpoint.clone());
        let mut tasks = vec![
            tokio::spawn(self.clone().accept()),
            tokio::spawn(self.clone().watch_here()),
            tokio::spawn(self.clone().tell_outer()),
            tokio::spawn(self.clone().meet_again()),
        ];
        if outside {
            tasks.push(tokio::spawn(self.clone().look_around()));
            tasks.push(tokio::spawn(self.clone().hear_news()));
            tasks.push(tokio::spawn(self.clone().guess_outer()));
            tasks.push(tokio::spawn(self.0.dht.clone().join(endpoint, self.0.names.clone())));
            let shared = Arc::downgrade(&self.0);
            tasks.push(tokio::spawn(
                self.0.names.clone().publish(move || shared.upgrade().map_or(vec![], |s| Self(s).unlinked()), || false),
            ));
        }
        self.0.tasks.lock().expect("nobody panics here").extend(tasks);
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().expect("nobody panics here")
    }

    /// The port this device listens on.
    pub fn port(&self) -> u16 {
        let all = self.0.endpoint.get().map(Endpoint::bound_sockets).unwrap_or_default();
        all.iter().find(|a| a.is_ipv4()).or(all.first()).map_or(0, SocketAddr::port)
    }

    pub fn here(&self) -> Here {
        self.state().here.clone()
    }

    pub fn link(&self, device: &Hash) -> Option<Link> {
        self.state().links.get(device).cloned()
    }

    pub fn links(&self) -> Vec<Link> {
        self.state().links.values().cloned().collect()
    }

    /// The devices this one looks for and has no link to. They are who needs to find it.
    fn unlinked(&self) -> Vec<[u8; 32]> {
        let s = self.state();
        s.in_turn().into_iter().filter(|p| !s.links.contains_key(&p.device)).map(|p| p.address).collect()
    }

    /// Says which devices to keep links to. Links to any others are closed.
    pub fn set_peers(&self, peers: Vec<Peer>) {
        let mut s = self.state();
        let new: HashMap<_, _> =
            peers.into_iter().filter(|p| p.device != self.0.device).map(|p| (p.address, p)).collect();
        let gone: Vec<_> = s.peers.keys().filter(|a| new.get(*a).is_none_or(|p| !p.dial)).copied().collect();
        for a in gone {
            if let Some((t, _)) = s.dials.remove(&a) {
                t.abort();
            }
            if !new.contains_key(&a)
                && let Some(l) = s.peers.get(&a).and_then(|p| s.links.get(&p.device))
            {
                l.close();
            }
        }
        for (a, p) in &new {
            if p.dial && !s.dials.contains_key(a) {
                let wake = Arc::new(Notify::new());
                let task = tokio::spawn(self.clone().keep_linked(p.clone(), wake.clone()));
                s.dials.insert(*a, (task, wake));
            }
        }
        // Whoever was let back in gets a link that isn't held back in any way.
        for (a, p) in new.iter().filter(|(_, p)| p.dial) {
            if s.peers.get(a).is_some_and(|o| !o.dial)
                && let Some(l) = s.links.get(&p.device).filter(|l| l.0.call == Call::Back)
            {
                l.close();
            }
        }
        // Someone with a new address key usually still is where they were.
        let st = &mut *s;
        for (a, p) in new.iter().filter(|(a, _)| !st.peers.contains_key(*a)) {
            let old = st.peers.values().find(|o| o.device == p.device && o.address != *a).map(|o| o.address);
            if let Some(h) = old.and_then(|o| st.hints.get(&o).cloned()) {
                st.hints.entry(*a).or_insert(h);
            }
        }
        s.told.retain(|a, _| new.get(a).is_some_and(|p| !p.dial));
        let known = new.keys().copied().collect();
        s.dialed.retain(|a, _| new.contains_key(a));
        s.back.retain(|a, _| new.contains_key(a));
        s.met.retain(|a, _| new.contains_key(a));
        s.turns.retain(|a| new.contains_key(a));
        let mut callers = std::mem::take(&mut s.callers);
        callers.retain(|a, _| new.get(a).is_some_and(|p| p.dial));
        for a in new.values().filter(|p| p.dial).map(|p| p.address) {
            if let std::collections::hash_map::Entry::Vacant(e) = callers.entry(a)
                && let Some(p) = Pair::new(&self.0.secret, &a)
            {
                e.insert(crate::address_of(&p.caller(&a)));
            }
        }
        s.callers = callers;
        s.peers = new;
        let (ties, later) = (s.ties(), s.later());
        let straight: HashSet<_> = s.peers.values().filter(|p| !p.public).map(|p| p.address).collect();
        s.former.values().for_each(|(_, n)| n.set_straight(straight.clone()));
        drop(s);
        self.0.names.set_straight(straight);
        self.0.names.set_later(later);
        self.0.names.set_ties(ties);
        self.0.known.send_replace(known);
    }

    /// Which devices may know only the old keys of this one, each with those. While they don't answer to the new ones, they
    /// are called under the old ones, too. Nothing is left in the DHT for those.
    pub fn set_former(&self, all: &HashMap<Hash, Former>) {
        let mut s = self.state();
        let mut names: HashMap<_, _> = s.former.values().map(|(f, n)| (f.address, n.clone())).collect();
        let of = |p: &Peer| Some((p.address, all.get(&p.device)?.clone()));
        let want: Vec<_> = s.peers.values().filter_map(of).collect();
        s.former = want
            .into_iter()
            .map(|(a, f)| {
                let n = names.entry(f.address).or_insert_with(|| Names::new(f.address)).clone();
                (a, (f, n))
            })
            .collect();
        let mut ties: HashMap<[u8; 32], HashMap<_, _>> = HashMap::new();
        for (a, (f, _)) in &s.former {
            ties.entry(f.address).or_default().insert(*a, f.ties);
        }
        for (f, names) in s.former.values() {
            names.set_ties(ties[&f.address].clone());
            names.set_straight(s.peers.values().filter(|p| !p.public).map(|p| p.address).collect());
        }
    }

    /// The devices that may know only the old keys of this one.
    pub fn former_devices(&self) -> Vec<Hash> {
        let s = self.state();
        s.former.keys().filter_map(|a| s.peers.get(a)).map(|p| p.device).collect()
    }

    /// Says which of those nobody who is linked could tell about the new ones.
    pub fn set_lost(&self, lost: HashSet<Hash>) {
        self.state().lost = lost;
    }

    /// If two devices both got new keys while the other one was away, each knows only the old ones of the other, and nobody
    /// answers under those. So every few minutes, at a moment that both work out, they meet at a door that nobody else can
    /// find. Its key comes from the addresses that they had when they last knew each other, and changes every time. If their
    /// clocks differ by more than a minute, they miss each other.
    async fn meet_again(self) {
        // The last moment for each.
        let mut last: HashMap<[u8; 32], u64> = HashMap::new();
        let ready = crate::sooner(READY, Duration::from_secs(1));
        loop {
            tokio::time::sleep(crate::sooner(READY / 2, Duration::from_millis(200))).await;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let (every, mut all): (_, Vec<_>) = {
                let s = self.state();
                let every = if s.hurry.is_some_and(|t| t.elapsed() < HURRY) { MEET_SOON } else { MEET };
                let every = crate::sooner(Duration::from_millis(every), Duration::from_secs(4)).as_millis() as u64;
                last.retain(|a, _| s.former.contains_key(a));
                let lost = |a: &[u8; 32]| s.peers.get(a).is_some_and(|p| p.dial && s.lost.contains(&p.device));
                let gone = |a: &[u8; 32]| s.peers.get(a).is_some_and(|p| !s.links.contains_key(&p.device));
                let all = s.former.iter().filter(|(a, _)| lost(a) && gone(a));
                (every, all.map(|(a, (f, _))| (*a, f.clone())).collect())
            };
            // Whoever had no place the last time comes first.
            all.sort_by_key(|(a, _)| last.get(a).copied());
            for (address, former) in all {
                let left = until_turn(now, &crate::address_of(&former.address), &address, every);
                let moment = (now + left).as_millis() as u64;
                if left > ready || last.get(&address) == Some(&moment) {
                    continue;
                }
                let Ok(place) = self.0.meetings.clone().try_acquire_owned() else { break };
                last.insert(address, moment);
                let net = self.clone();
                self.keep(tokio::spawn(async move {
                    if let Err(e) = net.meet(address, former, moment, left, place).await {
                        debug!("two who may have lost each other didn't meet: {e}");
                    }
                }));
            }
        }
    }

    /// One such meeting. The one who had the lower address opens the door.
    async fn meet(
        &self,
        address: [u8; 32],
        former: Former,
        moment: u64,
        left: Duration,
        place: OwnedSemaphorePermit,
    ) -> Result<()> {
        let pair = Pair::new(&former.address, &address).ok_or(Error::Nonsense)?.with(&former.ties.both());
        let (secret, word) = pair.meeting(moment);
        let (mine, theirs) = {
            let s = self.state();
            let mine = if s.may_use_public(&address) { s.here.clone() } else { s.here.clone().without_public() };
            (mine.relays, s.place(&address).relays)
        };
        let is_public = |r: &RelaySpec| crate::relay::address(&r.url).is_some_and(|u| self.0.pins.is_nobodys(&u));
        let public = mine.iter().any(is_public);
        let before = former.device.as_ref();
        if crate::address_of(&former.address) < address {
            let (to, mut come) = mpsc::channel(4);
            let door = Door::open(secret, word, &self.ways(&mine, public), true, to).await?;
            door.expect();
            let met = timeout(left + STAY, async {
                while let Some(e) = come.recv().await {
                    let Event::Knock(t) = e else { continue };
                    let conn = t.connection();
                    if self.greet_as(before, Some(address), conn.clone(), Side::Answerer, Call::Former).await.is_ok() {
                        return Some((t, conn));
                    }
                }
                None
            });
            let met = met.await;
            drop(place);
            if let Ok(Some((_talk, conn))) = met {
                conn.closed().await;
            }
            door.close().await;
            return Ok(());
        }
        // The door has to be there first.
        tokio::time::sleep(left + crate::sooner(READY, Duration::from_millis(500))).await;
        let lead = Lead { door: crate::address_of(&secret), word };
        let at = Here { direct: vec![], relays: theirs };
        let mut t = door::knock(&lead, &at, &self.ways(&at.relays, public), true, false, STAY - READY * 2).await?;
        // The door hears of someone once they say something.
        t.say(b"").await?;
        let conn = t.connection();
        self.greet_as(before, Some(address), conn.clone(), Side::Caller, Call::Former).await?;
        drop(place);
        conn.closed().await;
        Ok(())
    }

    /// The addresses that this device has for itself, without those that only others see.
    pub fn own_ips(&self) -> BTreeSet<IpAddr> {
        let s = self.state();
        let only_seen = |a: &SocketAddr| s.outer.told.contains(a) && s.outer.mapped != Some(*a);
        s.here.direct.iter().filter(|a| !only_seen(a)).map(SocketAddr::ip).collect()
    }

    /// Someone who is linked says at which address they see this device. Without a relay, nothing else tells it what its
    /// router made of its own address.
    pub fn seen_from(&self, by: &Hash, at: SocketAddr) {
        let ip = at.ip().to_canonical();
        let at = SocketAddr::new(ip, at.port());
        if is_private(ip) || ip.is_unspecified() || ip.is_multicast() || at.port() == 0 {
            return;
        }
        let mut s = self.state();
        if s.links.contains_key(by) && (s.outer.told.contains(&at) || !s.here.direct.contains(&at)) {
            s.outer.seen.retain(|(d, _)| d != by);
            s.outer.seen.insert(0, (*by, at));
            s.outer.seen.truncate(8);
            self.0.moved.notify_one();
        }
    }

    async fn tell_outer(self) {
        loop {
            self.0.moved.notified().await;
            let (new, old) = {
                let mut s = self.state();
                let want = s.outer.want(|d| s.links.contains_key(d));
                let was = std::mem::replace(&mut s.outer.told, want.clone());
                (&want - &was, &was - &want)
            };
            for a in old {
                self.0.endpoint.wait().await.remove_external_addr(&a).await;
            }
            for a in new {
                self.0.endpoint.wait().await.add_external_addr(a).await;
            }
        }
    }

    /// Someone says where a device can be found. If there is no link to it and this is news, it is tried at once.
    pub fn hint(&self, device: &Hash, at: Here) {
        let mut s = self.state();
        let Some(a) = s.peers.values().find(|p| p.device == *device).map(|p| p.address) else { return };
        self.hint_at(&mut s, a, at);
    }

    /// The same for someone who has just been seen there. They are tried at once, also where they were before, because
    /// they may do the same at this moment, and behind two routers it only works for both at once.
    pub fn found(&self, device: &Hash, at: Here) {
        let mut s = self.state();
        let Some(a) = s.peers.values().find(|p| p.device == *device).map(|p| p.address) else { return };
        self.found_at(&mut s, a, at);
    }

    /// The same for someone who was met at a door a moment ago, on both sides of it. At first neither of the two may know
    /// where the other one can be reached from outside. So the one who came looks at every public relay, too, if that is
    /// allowed, and the other one waits at one of them.
    pub fn met(&self, device: &Hash, at: Here, seek: bool) {
        let mut s = self.state();
        let Some(a) = s.peers.values().find(|p| p.device == *device).map(|p| p.address) else { return };
        s.met.insert(a, (Instant::now(), seek && self.0.outside));
        self.found_at(&mut s, a, at);
    }

    fn found_at(&self, s: &mut State, address: [u8; 32], at: Here) {
        self.hint_at(s, address, at);
        let is_linked = s.peers.get(&address).is_some_and(|p| s.links.contains_key(&p.device));
        let lately = s.back.get(&address).is_some_and(|t| t.elapsed() < BACK);
        if !is_linked
            && !lately
            && let Some((_, wake)) = s.dials.get(&address)
        {
            wake.notify_one();
            s.back.insert(address, Instant::now());
        }
    }

    /// Says which devices others have links to now. This one tries them at once and goes on trying, and doesn't call those
    /// often who aren't there for anyone.
    pub fn set_about(&self, about: HashSet<Hash>) {
        let mut s = self.state();
        s.stirred.retain(|_, t| t.elapsed() < STIR);
        let new = |p: &&Peer| about.contains(&p.device) && !s.about.contains(&p.device);
        let calm = |p: &&Peer| !s.links.contains_key(&p.device) && !s.stirred.contains_key(&p.device);
        let all: Vec<_> = s.peers.values().filter(new).filter(calm).map(|p| (p.address, p.device)).collect();
        for (address, device) in all {
            if let Some((_, wake)) = s.dials.get(&address) {
                wake.notify_one();
                s.stirred.insert(device, Instant::now());
            }
        }
        s.about = about;
    }

    /// Looks who is at the place in the DHT where the members of a room find each other, and adds this device. `found` hears
    /// where the others are. Returns whether it could look.
    pub async fn gather(&self, visit: &crate::Visit, found: impl Fn(Vec<([u8; 32], Here)>)) -> bool {
        crate::gather::look(&self.0.names, self.0.address, visit, found).await
    }

    /// Lets someone call over a relay for a while whom this device may not know yet, because they were found where only the
    /// members of a room are.
    pub fn expect(&self, address: [u8; 32]) {
        let mut s = self.state();
        s.expected.retain(|_, t| t.elapsed() < EXPECTED);
        if s.expected.len() < EXPECTED_MOST {
            s.expected.insert(address, Instant::now());
        }
    }

    /// Says which devices this one needs a link to at once.
    pub fn set_wanted(&self, wanted: HashSet<Hash>) {
        self.state().wanted = wanted;
    }

    /// Waits until someone in a big room may be called for the first time. They may call in the meantime.
    async fn hold_back(&self, peer: &Peer) {
        let began = Instant::now();
        while self.link(&peer.device).is_none() {
            // Who is there changes, and someone may be needed all at once.
            let left = self.state().hold(&peer.address).saturating_sub(began.elapsed());
            if left.is_zero() {
                return;
            }
            tokio::time::sleep(left.min(Duration::from_millis(300))).await;
        }
    }

    /// Waits for so long, or until someone is seen, or it's their turn after this device woke up. That they were somewhere
    /// once doesn't count.
    async fn wait_for_turn(&self, peer: &Peer, long: Duration, wake: &Notify) {
        let until = tokio::time::Instant::now() + long;
        let is_up = || {
            let mut s = self.state();
            s.turns.remove(&peer.address) || s.is_there(peer)
        };
        while !is_up() && timeout_at(until, wake.notified()).await.is_ok() {}
    }

    /// Waits until someone who didn't answer is called again. That is after so many seconds at first.
    async fn rest(&self, peer: &Peer, wait: f32, wake: &Notify) -> bool {
        let began = Instant::now();
        // A clock that is a little early must not make it two calls.
        if timeout(Duration::from_secs_f32(wait.min(2.0)), wake.notified()).await.is_ok() {
            return true;
        }
        let mut before = (SystemTime::now(), Duration::MAX);
        loop {
            // The clock can be put right, the PC can sleep, and others come and go.
            let left = self.pause(peer, wait, began.elapsed());
            if before.0.elapsed().unwrap_or_default() >= before.1 {
                // The moment has just passed, and the other one may still be calling.
                return false;
            }
            before = (SystemTime::now(), left);
            if timeout(left.min(GLANCE), wake.notified()).await.is_ok() {
                return true;
            }
            if left <= GLANCE {
                return false;
            }
        }
    }

    /// How much longer to wait then, if it has been this long already.
    fn pause(&self, peer: &Peer, wait: f32, been: Duration) -> Duration {
        let s = self.state();
        // Those who are close are only as rare as there are many of them.
        let away = s.away(s.peers.get(&peer.address).is_some_and(|p| p.close));
        let is_about = s.about.contains(&peer.device);
        // Calling many who aren't there takes the line from those who are.
        let long = (5.0 * SOON / away.max(1) as f32).clamp(2.0, SOON);
        if is_about || wait < long {
            return Duration::from_secs_f32(wait).saturating_sub(been);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        until_meeting(now, &self.0.address, &peer.address, away)
    }

    fn hint_at(&self, s: &mut State, address: [u8; 32], at: Here) {
        at.relays.iter().for_each(|r| self.0.pins.add(r));
        let old = s.hints.entry(address).or_default();
        let was = old.clone();
        old.merge(at);
        let news =
            old.direct.iter().any(|a| !was.direct.contains(a)) || old.relays.iter().any(|r| !was.relays.contains(r));
        if news && let Some((_, wake)) = s.dials.get(&address) {
            wake.notify_one();
        }
    }

    /// Everyone is tried again, as after the PC wakes up or the network changes. If there are many, most of them have their
    /// turn one after the other, as after a start.
    pub async fn wake(&self) {
        self.0.endpoint.wait().await.network_change().await;
        if self.line_up() {
            self.keep(tokio::spawn(self.clone().give_turns()));
        }
        self.0.names.wake();
    }

    /// Tries those at once who come first, and lets the others wait. Returns whether nobody has waited until now.
    fn line_up(&self) -> bool {
        let mut s = self.state();
        let away = s.in_turn().into_iter().filter(|p| !s.links.contains_key(&p.device));
        let many = away.filter(|p| !p.close).skip(AT_FIRST).filter(|p| !s.is_there(p));
        let later: Vec<_> = many.map(|p| p.address).collect();
        let first: Vec<_> = s.dials.keys().filter(|a| !later.contains(*a)).copied().collect();
        for a in first {
            s.has_turn(a);
        }
        let was_empty = s.queue.is_empty();
        // Whoever waits already keeps their place, or a network that changes often would let the last ones wait forever.
        let new: Vec<_> = later.into_iter().filter(|a| !s.queue.contains(a)).collect();
        s.queue.extend(new);
        was_empty && !s.queue.is_empty()
    }

    async fn give_turns(self) {
        loop {
            tokio::time::sleep(TURN).await;
            let mut s = self.state();
            let next = s.queue.pop_front();
            if let Some(a) = next.filter(|a| s.peers.get(a).is_some_and(|p| !s.links.contains_key(&p.device))) {
                s.has_turn(a);
            }
            if s.queue.is_empty() {
                return;
            }
        }
    }

    /// The relay that a link goes over, with what others need to use it.
    pub fn relay_of(&self, link: &Link) -> Option<RelaySpec> {
        Some(self.0.pins.spec(&link.relay()?))
    }

    /// The relays that links go over now, except for calls under another key, which have an endpoint of their own.
    pub fn relays_in_use(&self) -> Vec<RelaySpec> {
        let links = self.links();
        let usual = links.iter().filter(|l| l.0.call == Call::Usual);
        let mut all: Vec<_> = usual.filter_map(Link::relay).map(|u| self.0.pins.spec(&u)).collect();
        all.sort_by(|a, b| a.url.cmp(&b.url));
        all.dedup();
        all
    }

    /// Whether a relay has let this device in, so that others can come to it there.
    pub fn is_at_relay(&self) -> bool {
        let is_there = |e: &Endpoint| e.home_relay_status().get().iter().any(iroh::endpoint::RelayStatus::is_connected);
        self.0.endpoint.get().is_some_and(is_there)
    }

    /// Whether anyone out there answers, a relay or someone in the DHT. This takes a few seconds if nobody does.
    pub async fn is_heard(&self) -> bool {
        let Some(dht) = self.0.dht.now().filter(|_| !self.is_at_relay()) else { return self.is_at_relay() };
        crate::meet::ask(&dht).await.is_some()
    }

    /// Whether a relay that is for everyone lets devices in. It is asked under a name that is used only for this.
    pub async fn answers(&self, relay: RelaySpec) -> bool {
        let Ok(door) = self.open_door(warble_crypto::random(), warble_crypto::random(), &[relay], false, false).await
        else {
            return false;
        };
        let mut works = false;
        for _ in 0..40 {
            works = door.is_at_relay();
            if works {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        door.close().await;
        works
    }

    /// Which relays to wait at. None of them learns what crosses it, only who waits there.
    pub async fn wait_at(&self, specs: &[RelaySpec], public: bool) {
        let all = crate::relay::public();
        let mut want: HashMap<RelayUrl, Arc<RelayConfig>> = if public { all.clone() } else { HashMap::new() };
        for s in specs {
            self.0.pins.add(s);
            if let Some(u) = crate::relay::address(&s.url) {
                // One that someone set up may also tell devices their addresses. The ones that members run don't have to,
                // since a member who can run one can be reached without it.
                let own =
                    || Arc::new(if s.cert.is_none() { u.clone().into() } else { RelayConfig::new(u.clone(), None) });
                want.insert(u.clone(), all.get(&u).cloned().unwrap_or_else(own));
            }
        }
        let names: BTreeSet<String> = want.keys().map(ToString::to_string).collect();
        let was = std::mem::replace(&mut self.state().relays, names.clone());
        for (u, c) in want {
            if !was.contains(&u.to_string()) {
                self.0.endpoint.wait().await.insert_relay(u, c).await;
            }
        }
        for u in was.difference(&names).filter_map(|u| u.parse().ok()) {
            self.0.endpoint.wait().await.remove_relay(&u).await;
        }
    }

    /// Opens a door that strangers can find with its key. It shows no IP address unless `direct`.
    /// The word is that of the [`Lead`] to it.
    pub async fn open_door(
        &self,
        secret: [u8; 32],
        word: [u8; 32],
        relays: &[RelaySpec],
        public: bool,
        direct: bool,
    ) -> Result<Door> {
        Door::open(secret, word, &self.ways(relays, public), direct, self.0.events.clone()).await
    }

    /// Knocks at a door, without saying who this is. Whoever comes `again` takes a moment more, which helps behind routers
    /// that change the port.
    pub async fn knock(
        &self,
        door: &Lead,
        at: &Here,
        public: bool,
        direct: bool,
        again: bool,
        wait: Duration,
    ) -> Result<Talk> {
        door::knock(door, at, &self.ways(&at.relays, public), direct, again, wait).await
    }

    /// Knocks at the front door of a member who doesn't know this device yet. If what an old device that they do know found
    /// others by is still there, it helps to find them and to be let through a relay.
    pub async fn knock_again(
        &self,
        member: [u8; 32],
        at: &Here,
        public: bool,
        old: Option<([u8; 32], Ties)>,
        wait: Duration,
    ) -> Result<Talk> {
        door::knock_as(old, member, at, &self.ways(&at.relays, public), true, wait).await
    }

    /// Knocks at the front door of a member as what this device is. Over a relay it opens only once the member has heard that
    /// this device is one, too, so this goes on asking until then.
    pub async fn knock_as_member(&self, member: [u8; 32], at: &Here, public: bool, wait: Duration) -> Result<Talk> {
        let w = self.ways(&at.relays, public);
        let id = PublicKey::from_bytes(&member).map_err(|_| Error::Nonsense)?;
        let addr = EndpointAddr::from_parts(id, at.transports(true));
        let talk = async {
            let endpoint = self.0.endpoint.wait().await;
            let known = endpoint.connect(addr, DOOR);
            let conn = door::or_anywhere(endpoint, id, &w, async { known.await.map_err(failed) }).await?;
            Talk::begin(conn, member).await
        };
        timeout(wait, talk).await.map_err(|_| Error::TooSlow)?
    }

    fn ways(&self, specs: &[RelaySpec], public: bool) -> Ways {
        specs.iter().for_each(|s| self.0.pins.add(s));
        let mut relays: Vec<_> = if public { crate::relay::public().into_values().collect() } else { vec![] };
        let own = specs.iter().filter_map(|s| crate::relay::address(&s.url));
        relays.extend(own.map(|u| Arc::new(RelayConfig::new(u, None))));
        Ways {
            relays,
            pins: self.0.pins.clone(),
            dht: self.0.outside.then(|| self.0.dht.clone()),
            public: self.0.outside && public && !crate::relay::public().is_empty(),
        }
    }

    pub async fn stop(&self) {
        self.open_port(false);
        for t in self.0.tasks.lock().expect("nobody panics here").drain(..) {
            t.abort();
        }
        // Calls that nobody answers would hold it up for seconds, and with no links there is nobody to say goodbye to.
        let most = Duration::from_millis(if self.links().is_empty() { 200 } else { 3000 });
        self.set_peers(vec![]);
        if let Some(e) = self.0.endpoint.get() {
            let _ = timeout(most, e.close()).await;
        }
    }

    // ---- what runs by itself ----

    async fn accept(self) {
        while let Some(i) = self.0.endpoint.wait().await.accept().await {
            // Once a connection stands, iroh tells the other side this device's IP addresses, before anything here can
            // look at who it is. A relay has already checked that, so it is known before.
            if let IncomingAddr::Relay { endpoint_id, url } = i.remote_addr()
                && !self.may_call(endpoint_id.as_bytes(), &url)
            {
                debug!("someone called through a relay whom this device doesn't look for");
                i.ignore();
                {
                    // It can be one of those who have a new address that this device doesn't know.
                    let mut s = self.state();
                    // Anyone who knows this device's address can call, so it isn't always in a hurry because of that.
                    let calm = s.hurry.is_none_or(|t| t.elapsed() > HURRY * 4);
                    if calm && !s.lost.is_empty() && !s.peers.contains_key(endpoint_id.as_bytes()) {
                        s.hurry = Some(Instant::now());
                    }
                }
                self.call_back(*endpoint_id.as_bytes(), &url);
                continue;
            }
            // Late answers to questions that this device asked can look like someone who comes in.
            let i = match i.accept() {
                Ok(i) => i,
                Err(e) => {
                    trace!("that wasn't a visitor: {e}");
                    continue;
                }
            };
            let net = self.clone();
            tokio::spawn(async move {
                let r = async {
                    let conn = i.await.map_err(failed)?;
                    if conn.alpn() == DOOR {
                        let talk = Talk::answer(conn, net.0.address).await?;
                        let _ = net.0.events.send(Event::Knock(talk)).await;
                        return Ok(());
                    }
                    net.greet(conn, Side::Answerer, Call::Usual).await
                };
                match timeout(Duration::from_secs(20), r).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => debug!("someone didn't get in: {e}"),
                    Err(_) => debug!("someone took too long"),
                }
            });
        }
    }

    /// Whether someone at a relay is a device that this one looks for, too.
    fn may_call(&self, who: &[u8; 32], relay: &RelayUrl) -> bool {
        let s = self.state();
        let any = crate::relay::is_public(relay);
        let may = |a: &[u8; 32]| s.peers.get(a).is_some_and(|p| p.dial && (p.public || !any));
        may(who)
            || s.callers.iter().any(|(a, c)| c == who && may(a))
            || s.expected.get(who).is_some_and(|t| t.elapsed() < EXPECTED)
    }

    /// Someone who was removed doesn't get in through a relay, but they still hear that they are out. For that this device
    /// calls them, over an endpoint that has nothing but the relay and so can't show an IP address.
    fn call_back(&self, address: [u8; 32], relay: &RelayUrl) {
        let mut s = self.state();
        let Some(peer) = s.peers.get(&address).cloned() else { return };
        let lately = s.called.get(&address).is_some_and(|t| t.elapsed() < CALL_BACK);
        let not_now = lately || s.has_heard(&address) || s.links.contains_key(&peer.device);
        let (Some(pair), false) = (Pair::new(&self.0.secret, &address), not_now) else {
            return;
        };
        s.called.insert(address, Instant::now());
        drop(s);
        let (net, relay) = (self.clone(), relay.clone());
        let task = tokio::spawn(async move {
            let key = pair.caller(&net.0.address);
            let pins = net.0.pins.clone();
            let r = door::call(key, address, To::Relay(relay), pins, |c| async move {
                net.greet(c, Side::Caller, Call::Back).await
            });
            if let Err(e) = r.await {
                debug!("they couldn't be called back: {e}");
            }
        });
        self.keep(task);
    }

    /// Calls someone. Where they are is looked up only when a call begins, and they may not have said so yet, or only a
    /// moment later. So whatever is heard of them meanwhile counts as well, and someone who is surely there is called
    /// again beside the first call, because what went to a router before they called, too, is lost.
    async fn call(
        &self,
        id: PublicKey,
        at: Here,
        peer: &Peer,
        wake: &Notify,
    ) -> std::result::Result<Connection, ConnectError> {
        let to = |at: Option<Here>| {
            let s = self.state();
            let mut all = at.unwrap_or_else(|| s.place(&peer.address)).transports(true);
            if peer.public && s.met.get(&peer.address).is_some_and(|(t, seek)| *seek && t.elapsed() < MET) {
                all.extend(crate::relay::public().into_keys().map(TransportAddr::Relay));
            }
            EndpointAddr::from_parts(id, all)
        };
        let endpoint = self.0.endpoint.wait().await;
        let call = |to: EndpointAddr| endpoint.connect(to, LINK);
        let mut last = to(Some(at));
        let mut calls = FuturesUnordered::from_iter([call(last.clone())]);
        let mut patience = Duration::from_millis(700);
        loop {
            tokio::select! {
                Some(r) = calls.next() => {
                    if r.is_ok() || calls.is_empty() {
                        return r;
                    }
                }
                () = tokio::time::sleep(patience), if self.state().was_met(&peer.address) => {
                    patience *= 2;
                    last = to(None);
                    calls.push(call(last.clone()));
                }
                () = wake.notified() => {
                    let new = to(None);
                    if new != last {
                        last = new;
                        calls.push(call(last.clone()));
                    }
                }
            }
        }
    }

    async fn keep_linked(self, peer: Peer, wake: Arc<Notify>) {
        // Until the next call, and the next one beside a link under old keys.
        let (mut wait, mut before) = (0.0f32, 0.5f32);
        let Ok(id) = PublicKey::from_bytes(&peer.address) else { return };
        let turn = self.state().later().iter().position(|a| *a == peer.address);
        if let Some(n) = turn {
            self.wait_for_turn(&peer, TURN * (n + 1) as u32, &wake).await;
        }
        // The one with the lower address starts, so that two links at once stay rare.
        if self.0.address > peer.address {
            let _ = timeout(Duration::from_millis(1500), wake.notified()).await;
        }
        let (mut had_link, mut calls) = (false, 0);
        loop {
            let link = self.link(&peer.device);
            if let Some(l) = link {
                // Over a link under old keys they hear of the new ones, but may not find this device under those. So it goes
                // on calling, until they let it in as what it is now.
                let long = if l.is_former() { Duration::from_secs_f32(before) } else { Duration::MAX };
                if timeout(long, l.0.conn.closed()).await.is_ok() {
                    (wait, before, had_link, calls) = (0.0, 0.5, true, 0);
                    let pause = if self.0.address > peer.address { 1500 } else { 200 };
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                    continue;
                }
                before = (before * 1.7).min(120.0);
            } else if calls == 0 {
                self.hold_back(&peer).await;
                if self.link(&peer.device).is_some() {
                    continue;
                }
            }
            let at = {
                let s = self.state();
                let all = s.place(&peer.address);
                if calls < EVERYWHERE { all } else { all.likely(&s.here.direct, calls) }
            };
            calls += 1;
            let last = {
                let mut s = self.state();
                s.turns.remove(&peer.address);
                s.dialed.insert(peer.address, Instant::now())
            };
            let mut nowhere = false;
            let r = timeout(Duration::from_secs(20), async {
                let conn = self.call(id, at, &peer, &wake).await.map_err(|e| {
                    nowhere = is_nowhere(&e);
                    failed(e)
                })?;
                self.greet(conn, Side::Caller, Call::Usual).await
            });
            let r = r.await;
            // Without any address nothing went out, so no router let anything in because of it.
            let now = if nowhere { last } else { Some(Instant::now()) };
            match now {
                Some(t) => self.state().dialed.insert(peer.address, t),
                None => self.state().dialed.remove(&peer.address),
            };
            match r {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => debug!("no link yet: {e}"),
                Err(_) => debug!("no link yet: it took too long"),
            }
            if self.link(&peer.device).is_some() || self.call_as_before(peer.address).await {
                continue;
            }
            let is_rare = !had_link && {
                let s = self.state();
                // Someone who was just found may only be hard to reach.
                let is_there = s.is_there(&peer) || s.was_found(&peer, Duration::from_secs_f32(SOON));
                s.peers.get(&peer.address).is_some_and(|p| !p.close) && !is_there && s.away(false) > AT_FIRST
            };
            if is_rare && wait == 0.0 {
                // They may have come at the same time as this device, and not have left anything in the DHT yet.
                self.wait_for_turn(&peer, Duration::from_secs_f32(SOON), &wake).await;
                wait = SOON;
                continue;
            }
            wait = if is_rare { SOON } else { (wait * 1.7).clamp(1.0, SOON) };
            if self.rest(&peer, wait, &wake).await {
                (wait, calls) = (0.0, 0);
            }
        }
    }

    /// Calls someone who may have been away since this device got a new address key. They know only the old one, and the
    /// key that belongs to the two for such a case. Gives whether they are linked now, and hear about the new one.
    async fn call_as_before(&self, address: [u8; 32]) -> bool {
        let Some((former, names)) = self.state().former.get(&address).cloned() else { return false };
        let old = former.address;
        let Some(pair) = Pair::new(&old, &address) else { return false };
        let Ok(_turn) = self.0.turns.acquire().await else { return false };
        names.share(&self.0.names);
        let to = To::Anywhere { at: self.state().place(&address), names };
        let (net, (done, is_done)) = (self.clone(), oneshot::channel::<()>());
        self.keep(tokio::spawn(async move {
            let (key, pins) = (pair.caller(&crate::address_of(&old)), net.0.pins.clone());
            let r = door::call(key, address, to, pins, |c| async move {
                net.greet_as(former.device.as_ref(), None, c, Side::Caller, Call::Former).await?;
                let _ = done.send(());
                Ok(())
            });
            if let Err(e) = r.await {
                debug!("they couldn't be called under the old key: {e}");
            }
        }));
        is_done.await.is_ok()
    }

    /// Keeps a task for as long as this device has links.
    fn keep(&self, task: JoinHandle<()>) {
        let mut tasks = self.0.tasks.lock().expect("nobody panics here");
        tasks.retain(|t| !t.is_finished());
        tasks.push(task);
    }

    /// Both sides prove who they are. The one who was called says nothing before it knows who calls, or someone who was
    /// removed would hear from it, and might take the link for one that stands.
    async fn greet(&self, conn: Connection, side: Side, call: Call) -> Result<()> {
        self.greet_as(None, None, conn, side, call).await
    }

    /// The same, as the device that this one was before, or with the one that has this address although it came under
    /// another key.
    async fn greet_as(
        &self,
        before: Option<&(Hash, Arc<Key>)>,
        who: Option<[u8; 32]>,
        conn: Connection,
        side: Side,
        call: Call,
    ) -> Result<()> {
        let (me, key) = before.map_or((self.0.device, &self.0.key), |(d, k)| (*d, &**k));
        if !is_quantum_safe(&conn) {
            conn.close(WEAK.into(), b"key exchange");
            return Err(Error::Stranger);
        }
        let exporter = exporter(&conn)?;
        let (mut send, mut recv) = match side {
            Side::Caller => conn.open_bi().await.map_err(failed)?,
            Side::Answerer => conn.accept_bi().await.map_err(failed)?,
        };
        let _ = send.set_priority(MESSAGES);
        let sig = pair::prove(key, &exporter, side);
        let hello = Hello { version: VERSION, device: me, run: *self.0.run, sig };
        if side == Side::Caller {
            write_frame(&mut send, &pack(&hello)).await?;
        }
        let Ok(theirs) = unpack_open::<Hello>(&read_frame(&mut recv, 64 << 10).await?) else {
            conn.close(STRANGE.into(), b"version");
            return Err(Error::Version);
        };
        let peer = {
            let (s, id) = (self.state(), conn.remote_id());
            // A device that calls back does so under another key.
            let real = who.as_ref().or_else(|| s.callers.iter().find(|(_, c)| *c == id.as_bytes()).map(|(a, _)| a));
            s.peers.get(real.unwrap_or(id.as_bytes())).filter(|p| !s.has_heard(&p.address)).cloned()
        };
        #[cfg(feature = "pretend")]
        let peer = peer.filter(|p| !crate::pretend::is_cut(&self.0.device, &p.device));
        let Some(peer) = peer.filter(|p| p.device == theirs.device) else {
            conn.close(UNKNOWN.into(), b"unknown");
            return Err(Error::Stranger);
        };
        if theirs.version == 0 || pair::check(&peer.key, &exporter, side.other(), &theirs.sig).is_err() {
            conn.close(UNKNOWN.into(), b"unknown");
            return Err(Error::Stranger);
        }
        if side == Side::Answerer {
            write_frame(&mut send, &pack(&hello)).await?;
        }
        let unasked = side == Side::Answerer && {
            let s = self.state();
            s.outer.mapped.is_some() || s.dialed.get(&peer.address).is_none_or(|t| t.elapsed() > SHUT)
        };
        let ((out, queue), (first, first_queue)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
        let ((keys, keys_queue), (big, big_queue)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
        let dialer = if side == Side::Caller { self.0.address } else { peer.address };
        let is_old = theirs.version < 2;
        #[cfg(feature = "pretend")]
        let is_old = is_old || crate::pretend::is_old(&self.0.device) || crate::pretend::is_old(&peer.device);
        let link = Link(Arc::new(Inner {
            device: peer.device,
            #[cfg(feature = "pretend")]
            own: self.0.device,
            way: Mutex::new(way(&conn).unwrap_or_default()),
            conn,
            dialer,
            call,
            as_former_device: before.is_some(),
            unasked,
            run: theirs.run,
            out,
            first,
            keys,
            is_old,
            big,
            pace: self.0.pace.clone(),
            files: Arc::default(),
            came: Mutex::default(),
            began: Instant::now(),
            lately: Mutex::new(Lately::new()),
            voices: OnceLock::new(),
            wrote: Arc::default(),
        }));
        let old = {
            let mut s = self.state();
            let old = s.links.get(&peer.device).cloned();
            // If both dialed at once, both keep the one from the lower address. But once someone knows the keys that this
            // device has now, the link under the old ones has done its work.
            let done = |o: &Link| o.0.call == Call::Former && call != Call::Former;
            let keep = old.as_ref().is_some_and(|o| {
                o.0.conn.close_reason().is_none() && o.0.run == theirs.run && o.0.dialer < link.0.dialer && !done(o)
            });
            if keep {
                drop(s);
                link.0.conn.close(DOUBLE.into(), b"double");
                return Ok(());
            }
            s.links.insert(peer.device, link.clone());
            if s.peers.get(&peer.address).is_some_and(|p| !p.dial) {
                let t = s.told.entry(peer.address).or_insert((Instant::now(), false));
                if t.0.elapsed() >= REMIND {
                    *t = (Instant::now(), false);
                }
            }
            old
        };
        if let Some(o) = old {
            o.0.conn.close(DOUBLE.into(), b"double");
            let _ = self.0.events.send(Event::Down(peer.device, false)).await;
        }
        let _ = self.0.events.send(Event::Up(link.clone())).await;
        #[cfg(feature = "pretend")]
        self.0.pace.own.get_or_init(|| link.0.own);
        tokio::spawn(write(send, queue, link.0.conn.clone(), self.0.pace.clone(), link.0.wrote.clone()));
        for (queue, priority, rank) in
            [(first_queue, FIRST, None), (keys_queue, KEYS, Some(Rank::Keys)), (big_queue, BIG, Some(Rank::Big))]
        {
            tokio::spawn(write_beside(
                queue,
                priority,
                rank,
                link.0.conn.clone(),
                self.0.pace.clone(),
                link.0.wrote.clone(),
            ));
        }
        tokio::spawn(self.clone().serve(link, recv));
        Ok(())
    }

    /// Takes in what a link brings until it ends.
    async fn serve(self, link: Link, mut recv: RecvStream) {
        let (me, device, conn) = (&self.0, link.device(), link.0.conn.clone());
        let messages = async {
            while let Ok(b) = read_frame(&mut recv, MESSAGE).await {
                if me.events.send(Event::Message(device, b)).await.is_err() {
                    break;
                }
            }
        };
        let packets = async {
            let mut few = Few::new(Instant::now());
            while let Ok(b) = conn.read_datagram().await {
                // One who sends far too much doesn't push out what the others say.
                if me.packets.capacity() < PACKETS / 2 && !few.takes(Instant::now()) {
                    continue;
                }
                // Whoever can't keep up loses some, which is better than hearing it late.
                let _ = me.packets.try_send((device, b));
            }
        };
        let streams = async {
            // Besides the usual stream, these bring messages.
            let most = 3;
            #[cfg(feature = "pretend")]
            let most = if crate::pretend::is_old(&me.device) { 1 } else { most };
            let beside = Arc::new(Semaphore::new(most));
            while let Ok(mut r) = conn.accept_uni().await {
                let (to, events, beside) = (me.streams.clone(), me.events.clone(), beside.clone());
                tokio::spawn(async move {
                    match timeout(Duration::from_secs(10), read_frame(&mut r, 64 << 10)).await {
                        Ok(Ok(about)) if about.is_empty() => {
                            let Ok(_one) = beside.try_acquire() else { return };
                            while let Ok(b) = read_frame(&mut r, MESSAGE).await {
                                if events.send(Event::Message(device, b)).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Ok(Ok(about)) => {
                            let _ = to.send((device, about, r)).await;
                        }
                        _ => {}
                    }
                });
            }
        };
        let asked = async {
            while let Ok((send, mut recv)) = conn.accept_bi().await {
                let to = me.events.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(what)) = timeout(Duration::from_secs(10), read_frame(&mut recv, 64 << 10)).await {
                        let _ = to.send(Event::Asked(device, what, Request { send, recv })).await;
                    }
                });
            }
        };
        // When nothing gets through any more, a new link is quicker than waiting for this one.
        let again = async {
            loop {
                let vain = self.state().vain.get(&device).copied().unwrap_or(0);
                gap::is_stuck(&conn, &link.0.wrote, || link.rtt(), gap::young(vain)).await;
                let n = self.state().links.len();
                tokio::time::sleep(gap::pause(n, u64::from_le_bytes(warble_crypto::random()))).await;
                // Someone who was removed wouldn't be called again.
                let mut s = self.state();
                if s.peers.values().any(|p| p.device == device && p.dial) {
                    match gap::vain(vain, link.age()) {
                        0 => s.vain.remove(&device),
                        n => s.vain.insert(device, n),
                    };
                    drop(s);
                    debug!("a link begins again, because something is stuck on it");
                    conn.close(0u32.into(), AGAIN);
                    return;
                }
            }
        };
        let ways = async {
            let (mut out, mut strays): (Option<Instant>, Option<Instant>) = (None, None);
            loop {
                // Made before the question whether there is a call, so that one that starts right now isn't missed.
                let closer = me.closer.notified();
                let began = Instant::now();
                if !me.watchful.load(Ordering::Relaxed) && link.is_settled() {
                    let every = (LOOK * SELDOM).as_millis() as u64;
                    let left = every - me.born.elapsed().as_millis() as u64 % every;
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_millis(left)) => {}
                        () = closer => {}
                    }
                } else {
                    tokio::time::sleep(link.next_look()).await;
                }
                let looks = (began.elapsed().as_millis() / LOOK.as_millis()).max(1) as u32;
                // Someone who was removed only has to hear that. As long as the link stands, iroh tells them of every new
                // IP address.
                let wanted = self.state().peers.values().any(|p| p.device == device && p.dial);
                out = if wanted { None } else { out.or(Some(Instant::now())) };
                // What no room allows any more ends, too, once both had time to hear of it. They find each other again without
                // the relay, if there is a way.
                let astray = link.has_public_relay() && !self.state().is_public(&device);
                strays = if astray { strays.or(Some(Instant::now())) } else { None };
                if strays.is_some_and(|t| t.elapsed() > STRAYS) {
                    return;
                }
                if out.is_some_and(|t| t.elapsed() > FAREWELL) {
                    let mut s = self.state();
                    let a = s.peers.values().find(|p| p.device == device).map(|p| p.address);
                    if let Some(a) = a {
                        s.told.entry(a).or_insert((Instant::now(), true)).1 = true;
                    }
                    return;
                }
                #[cfg(feature = "pretend")]
                if crate::pretend::is_cut(&me.device, &device) {
                    return;
                }
                let mut news = link.look(me.watchful.load(Ordering::Relaxed), looks);
                #[cfg(feature = "pretend")]
                if crate::pretend::is_silent(&me.device, &device) {
                    link.lately().quiet = DEAD;
                    news = true;
                }
                let new = way(&conn);
                {
                    let mut w = link.0.way.lock().expect("nobody panics here");
                    news |= new.is_some_and(|n| std::mem::replace(&mut *w, n) != n);
                }
                if news {
                    let _ = me.events.send(Event::Way(device, link.way())).await;
                }
            }
        };
        tokio::select! {
            _ = conn.closed() => {}
            _ = messages => {}
            _ = packets => {}
            _ = streams => {}
            _ = asked => {}
            () = ways => {}
            () = again => {}
        }
        let left = matches!(conn.close_reason(), Some(ConnectionError::ApplicationClosed(c)) if c.reason == BYE);
        conn.close(0u32.into(), BYE);
        let was = {
            let mut s = self.state();
            let ours = s.links.get(&device).is_some_and(|l| l.is(&link));
            if ours {
                s.links.remove(&device);
            }
            ours
        };
        if was {
            self.0.names.wake();
            let _ = me.events.send(Event::Down(device, left)).await;
        }
    }

    async fn watch_here(self) {
        let mut w = self.0.endpoint.wait().await.watch_addr();
        loop {
            let here = Here::of(&w.get());
            let new = {
                let mut s = self.state();
                let new = s.here != here;
                s.here = here.clone();
                new
            };
            if new {
                let _ = self.0.events.send(Event::Here(here)).await;
            }
            if w.updated().await.is_err() {
                return;
            }
        }
    }

    /// In a call, a link that breaks has to be noticed within seconds. At other times that isn't worth the traffic.
    pub fn watch_closely(&self, yes: bool) {
        if self.0.watchful.swap(yes, Ordering::Relaxed) != yes {
            self.0.closer.notify_waiters();
        }
        self.0.pace.on.store(yes, Ordering::Relaxed);
    }

    /// Whether the router is asked to let others in. The port closes by itself some time after nobody asks any more.
    pub fn open_port(&self, yes: bool) {
        let mut r = self.0.router.lock().expect("nobody panics here");
        if yes && r.is_none() && self.0.outside {
            *r = Some(tokio::spawn(self.clone().ask_router()));
        } else if !yes && let Some(t) = r.take() {
            t.abort();
            self.state().outer.mapped = None;
            self.0.moved.notify_one();
        }
    }

    /// Without a relay, iroh doesn't do this.
    async fn ask_router(self) {
        let client = portmapper::Client::default();
        let Some(port) = NonZeroU16::new(self.port()) else { return };
        client.update_local_port(port);
        client.procure_mapping();
        let mut at = client.watch_external_address();
        loop {
            self.state().outer.mapped = at.borrow_and_update().map(SocketAddr::V4);
            self.0.moved.notify_one();
            if at.changed().await.is_err() {
                return;
            }
        }
    }

    /// Without a relay or a link nobody tells this device its address outside, and someone who has just come in needs it at
    /// once. The DHT knows the one of this PC.
    async fn guess_outer(self) {
        let mut wait = Duration::from_millis(250);
        loop {
            if let Some(dht) = self.0.names.dht() {
                let new = meet::outer(&dht, self.port(), None).await;
                if std::mem::replace(&mut self.state().outer.guess, new) != new {
                    self.0.moved.notify_one();
                }
                if new.is_some() {
                    wait = Duration::from_secs(60);
                }
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(60));
        }
    }

    async fn hear_news(self) {
        let (to, mut news) = mpsc::channel(16);
        self.0.names.set_news(to);
        while let Some((address, here)) = news.recv().await {
            self.found_at(&mut self.state(), address, here);
        }
    }

    async fn look_around(self) {
        let (to, mut found) = mpsc::channel(64);
        let take = async {
            while let Some((address, direct)) = found.recv().await {
                let mut s = self.state();
                self.found_at(&mut s, address, Here { direct, relays: vec![] });
            }
        };
        // Both end together, so that the others hear of it as soon as this device stops.
        tokio::join!(lan::run(self.0.address, self.port(), self.0.known.subscribe(), to), take);
    }
}

/// Whether a call failed because nobody knows where the other device is.
fn is_nowhere(e: &ConnectError) -> bool {
    matches!(e, ConnectError::Connect { source: ConnectWithOptsError::NoAddress { .. }, .. })
}

fn way(c: &Connection) -> Option<Way> {
    let paths = c.paths();
    let p = paths.iter().find(|p| p.is_selected())?;
    Some(match p.remote_addr() {
        TransportAddr::Ip(a) if is_private(a.ip()) => Way::Lan,
        TransportAddr::Relay(_) => Way::Relay,
        TransportAddr::Ip(a) if a.is_ipv6() => Way::DirectV6,
        _ => Way::Direct,
    })
}

/// Opens a stream beside the usual one with the first message for it, and writes them.
async fn write_beside(
    mut queue: mpsc::UnboundedReceiver<Vec<u8>>,
    priority: i32,
    rank: Option<Rank>,
    conn: Connection,
    pace: Arc<Pace>,
    wrote: Arc<Notify>,
) {
    let Some(b) = queue.recv().await else { return };
    let Ok(mut s) = conn.open_uni().await else { return };
    let _ = s.set_priority(priority);
    if write_frame(&mut s, &[]).await.is_err() {
        return;
    }
    let mut next = Some(b);
    while let Some(b) = next {
        #[cfg(feature = "pretend")]
        crate::pretend::hold(pace.own.get(), b.len()).await;
        if write_paced(&mut s, &b, rank, &conn, &pace).await.is_err() {
            return;
        }
        // What is big takes its time on a slow line, which doesn't mean that anything is stuck.
        if priority != BIG {
            wrote.notify_one();
        }
        next = queue.recv().await;
    }
}

async fn write(
    mut s: SendStream,
    mut queue: mpsc::UnboundedReceiver<Vec<u8>>,
    conn: Connection,
    pace: Arc<Pace>,
    wrote: Arc<Notify>,
) {
    while let Some(b) = queue.recv().await {
        #[cfg(feature = "pretend")]
        crate::pretend::hold(pace.own.get(), b.len()).await;
        // What a call needs at once goes on another stream, and the voices of it come before anything here.
        let rank = (b.len() > AT_ONCE).then_some(Rank::Usual);
        if write_paced(&mut s, &b, rank, &conn, &pace).await.is_err() {
            return;
        }
        wrote.notify_one();
    }
}

/// Writes a message, in turn with all the others that have a rank.
async fn write_paced(s: &mut SendStream, b: &[u8], rank: Option<Rank>, conn: &Connection, pace: &Pace) -> Result<()> {
    let Some(rank) = rank.filter(|_| pace.has_voices()) else {
        if b.len() > PIECE && pace.has_voices() {
            pace.note(conn, b.len());
        }
        return write_frame(s, b).await;
    };
    s.write_all(&(b.len() as u32).to_be_bytes()).await.map_err(failed)?;
    let turn = pace.turn(rank);
    for piece in b.chunks(PIECE) {
        pace.wait(conn, turn, piece.len()).await;
        s.write_all(piece).await.map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_keys_of_a_call_go_first() {
        let pace = Arc::new(Pace::default());
        pace.on.store(true, Ordering::Relaxed);
        let done = Arc::new(Mutex::new(vec![]));
        let send = |name: &'static str, rank: Rank| {
            let (pace, done, turn) = (pace.clone(), done.clone(), pace.turn(rank));
            tokio::spawn(async move {
                for _ in 0..4 {
                    pace.in_turn(turn, PIECE).await;
                    tokio::task::yield_now().await;
                }
                done.lock().unwrap().push(name);
            })
        };
        let from = Instant::now();
        let mut all = vec![send("file", Rank::Big), send("room", Rank::Usual), send("room too", Rank::Usual)];
        tokio::time::sleep(Duration::from_millis(100)).await;
        all.push(send("keys", Rank::Keys));
        for t in all {
            t.await.unwrap();
        }
        assert_eq!(*done.lock().unwrap(), ["keys", "room", "room too", "file"]);
        // All of them together take as long as one would.
        let (took, all) = (from.elapsed().as_secs_f32(), 15.0 * PIECE as f32 / PACE.0);
        assert!((all..all + 0.5).contains(&took), "{took} instead of {all}");
        assert!(pace.line().waits.is_empty());
        // Outside of a call, nothing waits.
        pace.on.store(false, Ordering::Relaxed);
        let from = Instant::now();
        pace.in_turn(pace.turn(Rank::Big), 1 << 20).await;
        pace.in_turn(pace.turn(Rank::Big), 1).await;
        assert!(from.elapsed() < Duration::from_millis(100));
    }

    /// Once everyone gets everything late, big things wait, but not for ever, and then they go more slowly for a while.
    #[test]
    fn a_full_line_gets_a_break() {
        let (ms, from) = (Duration::from_millis, Instant::now());
        let mut l = Line::default();
        let (ann, ben) = (Hash([1; 48]), Hash([2; 48]));
        assert!(!l.is_full(from), "nothing is known yet");
        l.late.insert(ann, (ms(900), from));
        l.late.insert(ben, (ms(10), from));
        assert!(!l.is_full(from), "only Ann is hard to reach");
        l.late.insert(ben, (ms(300), from));
        assert!(l.is_full(from) && l.is_full(from + ms(900)));
        assert_eq!(l.slower(from), SLOWER.0);
        for d in [ann, ben] {
            l.late.insert(d, (ms(300), from + ms(900)));
        }
        assert!(!l.is_full(from + ms(1100)), "something gets through all the same");
        l.full = None;
        assert!(l.is_full(from + ms(1100)));
        assert!(l.slower(from + ms(1100)) > SLOWER.0);
        l.late.insert(ben, (ms(20), from + ms(1200)));
        assert!(!l.is_full(from + ms(1200)));
        assert_eq!(l.slower(from + ms(60_000)), 0.0);
        assert!(!l.is_full(from + ms(60_000)), "what was long ago doesn't count");
    }

    /// The clocks of two devices have nothing to do with each other.
    #[test]
    fn a_slow_way_back_is_told_from_a_slow_way_there() {
        let (ms, from) = (Duration::from_millis, Instant::now());
        let mut c = Came::default();
        assert_eq!(c.late(from), Duration::ZERO);
        for i in 0..50 {
            c.note(7_000_000 + i * 40, from + ms(i * 40 + i % 3));
        }
        let now = from + ms(2000);
        assert!(c.late(now) <= ms(2));
        c.note(7_002_000, now + ms(700));
        assert_eq!(c.late(now + ms(700)), ms(700));
        assert_eq!(c.late(now + ms(1300)), Duration::ZERO, "that was a while ago");
        // They start again.
        c.note(0, now + ms(1400));
        assert_eq!(c.late(now + ms(1400)), Duration::ZERO);
        // Their clock is a little slower, which counts for nothing in the long run.
        for i in 0..10_000 {
            c.note(i * 40, now + ms(1400 + i * 40 + i / 250));
        }
        assert!(c.late(now + ms(1400 + 400_000)) < ms(15));
    }

    #[test]
    fn whoever_hurries_still_meets_those_who_do_not() {
        let (a, b) = ([7; 32], [9; 32]);
        for s in 0..1000u64 {
            let now = Duration::from_millis(1_800_000_000_000 + s * 777);
            let usual = now + until_turn(now, &a, &b, MEET);
            assert!(until_turn(now, &a, &b, MEET_SOON) < Duration::from_millis(MEET_SOON));
            assert!(until_turn(usual, &a, &b, MEET_SOON).is_zero(), "the usual moments are among them");
        }
        assert!(MEET_SOON > (READY + STAY).as_millis() as u64, "one is over before the next");
    }

    #[test]
    fn a_public_relay_is_left_out_where_no_room_allows_it() {
        let public = iroh::RelayMode::Default.relay_map().urls::<Vec<_>>().remove(0).to_string();
        let relay = |url: &str| RelaySpec { url: url.into(), cert: None };
        let key = Key::from_seed(&warble_crypto::hybrid::Seed::new()).public().clone();
        let peer = |public| Peer {
            device: Hash([1; 48]),
            key: key.clone(),
            address: [1; 32],
            dial: true,
            close: true,
            public,
            seen: 0,
            ties: crate::Finder::new(&[1; 32], b"").ties(&Hash([1; 48]), &[1; 32], None, false),
        };
        let own = Here { direct: vec![([192, 0, 2, 1], 1).into()], relays: vec![relay("https://relay.example.org/")] };
        let mut all = own.clone();
        all.relays.push(relay(&public));
        let mut s = State::default();
        s.hints.insert([1; 32], all.clone());
        assert_eq!(s.place(&[1; 32]), own, "nobody knows yet what they have in common");
        for (allowed, at) in [(false, own), (true, all)] {
            s.peers.insert([1; 32], peer(allowed));
            assert_eq!(s.place(&[1; 32]), at);
        }
    }

    #[test]
    fn whoever_stays_away_is_looked_for_at_few_addresses() {
        let at = |all: &[&str]| -> Vec<SocketAddr> { all.iter().map(|a| a.parse().unwrap()).collect() };
        let own = at(&["192.168.1.5:1", "172.20.0.1:1", "[2001:db8:1:1::5]:1"]);
        let always = at(&["203.0.113.7:9", "192.168.1.9:9", "[2001:db8:1:1::9]:9", "[2001:db8:7:7::9]:9"]);
        let others = at(&["10.8.0.2:9", "172.17.0.1:9", "100.90.1.1:9", "[fd00::9]:9"]);
        let more = at(&["[2001:db8:7:7::a]:9", "[2001:db8:7:7::b]:9", "[2001:db8:7:7::c]:9"]);
        let all = Here { direct: [&others[..], &always, &more].concat(), relays: vec![] };
        let mut seen = HashSet::new();
        for turn in 0..others.len() {
            let some = all.likely(&own, turn).direct;
            assert!(always.iter().all(|a| some.contains(a)), "{some:?}");
            assert_eq!(some.len(), always.len() + 2, "one more public one, and one of the others");
            seen.extend(some);
        }
        assert!(others.iter().all(|a| seen.contains(a)), "each of them has its turn");
        let few = Here { direct: others[..1].to_vec(), relays: vec![] };
        assert_eq!(few.likely(&own, 7), few);
    }

    #[test]
    fn a_longer_way_becomes_the_usual_one() {
        let ms = Duration::from_millis;
        let mut l = Lately::new();
        let mut c = [0; 4];
        let mut look = |l: &mut Lately, bytes: u64, lost: u64, came: u64, rtt: u64| {
            c = [c[0] + bytes, c[1] + 40, c[2] + lost, c[3] + came];
            l.look(c, ms(rtt), 1)
        };
        (0..20).for_each(|_| assert!(!look(&mut l, 5000, 0, 30, 20)));
        assert_eq!((l.best, l.loss()), (ms(20), 0.0));
        // With a stream on it, it may be the stream that fills the line.
        (0..50).for_each(|_| _ = look(&mut l, 500_000, 0, 30, 220));
        assert_eq!(l.best, ms(20));
        // With only a voice on it, it is not.
        (0..CALM - 1).for_each(|_| _ = look(&mut l, 5000, 0, 30, 220));
        assert_eq!(l.best, ms(20));
        look(&mut l, 5000, 0, 30, 230);
        assert_eq!(l.best, ms(220));
        // It gets shorter at once.
        look(&mut l, 5000, 0, 30, 25);
        assert_eq!(l.best, ms(25));
        // One in ten packets gets lost, and at last nothing comes any more.
        (0..30).for_each(|_| _ = look(&mut l, 5000, 4, 30, 25));
        assert!((0.08..0.11).contains(&l.loss()), "{}", l.loss());
        assert!(look(&mut l, 5000, 4, 0, 25));
    }

    #[test]
    fn two_call_each_other_at_once() {
        let (a, b) = ([7; 32], [200; 32]);
        let now = Duration::from_secs(1_800_000_000);
        // With few they meet often, with many rarely, and each of the rare times is one of the others, too.
        let mut last = Duration::ZERO;
        for (away, minutes) in [(1, 5), (10, 5), (11, 10), (40, 20), (80, 40), (81, 80), (500, 80)] {
            let next = until_meeting(now, &a, &b, away);
            assert!(next >= last && next < Duration::from_secs(minutes * 60), "{away}");
            assert_eq!(until_meeting(now + next - Duration::from_secs(9), &b, &a, 1), Duration::from_secs(9));
            let again = until_meeting(now + next + Duration::from_secs(1), &a, &b, away);
            assert_eq!(again, Duration::from_secs(minutes * 60 - 1));
            last = next;
        }
        // Not everyone is called at the same time.
        let all: BTreeSet<_> = (0..99).map(|n| until_meeting(now, &a, &[n; 32], 99).as_secs() / 60).collect();
        assert!(all.len() > 40, "{}", all.len());
    }

    /// A link that is looked at less often comes to the same results in the same time.
    #[test]
    fn seldom_looks_see_the_same() {
        let ms = Duration::from_millis;
        let after = |looks: u32| {
            let (mut l, mut c) = (Lately::new(), [0u64; 4]);
            let mut look = |rtt, times: u32| {
                for _ in 0..times / looks {
                    let n = u64::from(looks);
                    c = [c[0] + 500 * n, c[1] + 10 * n, c[2] + n, c[3] + 10 * n];
                    l.look(c, ms(rtt), looks);
                }
            };
            look(20, 40);
            look(90, 40);
            (l.best, l.loss())
        };
        let (often, seldom) = (after(1), after(SELDOM));
        assert_eq!((often.0, seldom.0), (ms(90), ms(90)));
        assert!((often.1 - seldom.1).abs() < 0.02, "{} {}", often.1, seldom.1);
    }

    /// Whoever starts Warble again right after quitting it waits until the last one is gone.
    #[tokio::test]
    async fn calls_that_nobody_answers_hold_up_nothing() {
        let a = dev().await;
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        for _ in 0..20 {
            let to = PublicKey::from_bytes(&crate::address_of(&warble_crypto::random())).unwrap();
            let to = EndpointAddr::from_parts(to, [TransportAddr::Ip(silent.local_addr().unwrap())]);
            let e = a.net.0.endpoint.wait().await.clone();
            tokio::spawn(async move { e.connect(to, LINK).await.map(drop) });
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let since = Instant::now();
        a.net.stop().await;
        assert!(since.elapsed() < Duration::from_secs(1), "{:?}", since.elapsed());
    }

    /// Everything can be asked of it before the way out is open. What needs that waits.
    #[tokio::test]
    async fn it_can_be_used_while_it_opens() {
        let secret: [u8; 32] = warble_crypto::random();
        let key = Key::from_seed(&warble_crypto::hybrid::Seed::new());
        let device = Hash(warble_crypto::random());
        let (net, _inc, opens) = Net::new(Options { address: secret, device, key, port: 0, outside: false });
        assert_eq!((net.port(), net.is_at_relay(), net.links().len()), (0, false, 0));
        net.set_peers(vec![]);
        let waits = tokio::spawn({
            let net = net.clone();
            async move { net.wake().await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waits.is_finished());
        opens.await.unwrap();
        waits.await.unwrap();
        assert_ne!(net.port(), 0);
        net.stop().await;
    }

    struct Dev {
        net: Net,
        inc: Incoming,
        peer: Peer,
    }

    async fn dev() -> Dev {
        let secret: [u8; 32] = warble_crypto::random();
        let key = Key::from_seed(&warble_crypto::hybrid::Seed::new());
        let device = Hash(warble_crypto::random());
        let ties = crate::Finder::new(&secret, b"").ties(&device, b"", None, false);
        let peer = Peer {
            device,
            key: key.public().clone(),
            address: crate::address_of(&secret),
            dial: true,
            close: false,
            public: true,
            seen: 0,
            ties,
        };
        let (net, inc) = Net::start(Options { address: secret, device, key, port: 0, outside: false }).await.unwrap();
        Dev { net, inc, peer }
    }

    impl Dev {
        async fn next<T>(&mut self, mut f: impl FnMut(Event) -> Option<T>) -> T {
            let r = timeout(Duration::from_secs(20), async {
                loop {
                    if let Some(t) = f(self.inc.events.recv().await.expect("it is running")) {
                        return t;
                    }
                }
            });
            r.await.expect("it comes in time")
        }

        async fn link(&mut self) -> Link {
            self.next(|e| if let Event::Up(l) = e { Some(l) } else { None }).await
        }
    }

    /// What an earlier version wrote, which has to stay readable, and what a later one may put behind it. If this fails, a
    /// type has changed that older versions still use. See `warble_crypto::unpack_open`.
    #[test]
    fn messages_of_other_versions() {
        let hello = [&[1, 48][..], &[7; 48], &[5, 96], &[0; 96], &[0x93, 0x24], &[0; 4627]].concat();
        let relay = [&[1, 26][..], b"https://relay.example.org/", &[1], &[1; 32]].concat();
        let here = [&[1, 0, 192, 0, 2, 1, 0xa0, 0x1f][..], &relay].concat();
        for more in [&b""[..], b"something new"] {
            let h: Hello = unpack_open(&[&hello, more].concat()).unwrap();
            assert_eq!((h.version, h.device, h.run), (1, Hash([7; 48]), 5));
            let at: Here = unpack_open(&[&here, more].concat()).unwrap();
            let relays = vec![RelaySpec { url: "https://relay.example.org/".into(), cert: Some([1; 32]) }];
            assert_eq!(at, Here { direct: vec![([192, 0, 2, 1], 4000).into()], relays });
        }
        assert!(unpack_open::<Hello>(&hello[..hello.len() - 1]).is_err());
    }

    /// Whoever comes from a big room is looked for one after the other, those who were here last first.
    #[tokio::test]
    async fn many_have_their_turn() {
        let (a, b) = (dev().await, dev().await);
        let one = |n: i64| Peer {
            device: Hash(warble_crypto::random()),
            address: crate::address_of(&warble_crypto::random()),
            seen: n * SAME,
            ..b.peer.clone()
        };
        let mut all: Vec<_> = (0..20).map(one).collect();
        all.push(Peer { close: true, ..one(-1) });
        a.net.set_peers(all.clone());
        let later: Vec<_> = all[..20 - AT_FIRST].iter().rev().map(|p| p.address).collect();
        assert_eq!(a.net.state().later(), later);
        let order: Vec<_> = all.iter().rev().map(|p| p.address).collect();
        assert_eq!(a.net.unlinked(), order);

        // When many are there, a few are called at once and the others bit by bit, unless one is needed in a call.
        a.net.set_about(all.iter().map(|p| p.device).collect());
        let holds: Vec<_> = all.iter().map(|p| a.net.state().hold(&p.address)).collect();
        assert_eq!(holds[20], Duration::ZERO);
        assert!(holds.iter().filter(|h| **h <= SECOND).count() > CALLED);
        assert!(holds.iter().all(|h| *h < Duration::from_millis(32 * LINK_EACH) + SECOND));
        let last = (0..20).max_by_key(|n| holds[*n]).unwrap();
        assert!(holds[last] > SECOND);
        a.net.set_wanted(HashSet::from([all[last].device]));
        assert_eq!(a.net.state().hold(&all[last].address), Duration::ZERO);
        a.net.set_wanted(HashSet::new());
        a.net.set_about(HashSet::new());
        assert_eq!(a.net.state().hold(&all[last].address), Duration::ZERO);

        // An old address changes nothing, but someone who is there needn't wait.
        let (p, wake) = (&all[0], Arc::new(Notify::new()));
        a.net.state().dials.insert(p.address, (tokio::spawn(async {}), wake.clone()));
        let at = |port: u16| Here { direct: vec![([127, 0, 0, 1], port).into()], relays: vec![] };
        let waits = a.net.wait_for_turn(p, Duration::from_secs(60), &wake);
        tokio::pin!(waits);
        a.net.hint(&p.device, at(1));
        assert!(timeout(Duration::from_millis(200), &mut waits).await.is_err());
        a.net.found(&p.device, at(2));
        timeout(Duration::from_secs(5), waits).await.unwrap();
        let begun = Instant::now();
        a.net.wait_for_turn(&all[1], Duration::from_millis(300), &wake).await;
        assert!(begun.elapsed() >= Duration::from_millis(300));

        // The same after this device wakes up. Whoever waits already isn't put behind the others again.
        assert!(a.net.line_up());
        let waiting: Vec<_> = a.net.state().queue.iter().copied().collect();
        assert_eq!(waiting, later[..later.len() - 1], "the one who was found is tried at once");
        assert!(!a.net.line_up());
        assert_eq!(a.net.state().queue.len(), waiting.len());
        let gives = tokio::spawn(a.net.clone().give_turns());
        tokio::time::sleep(TURN * 5 / 2).await;
        assert_eq!(a.net.state().queue, &waiting[2..]);
        gives.abort();
    }

    /// Those who were here at the same time come in another order on each device.
    #[tokio::test]
    async fn not_everyone_begins_with_the_same_ones() {
        let (a, mut b, c) = (dev().await, dev().await, dev().await);
        // Two that are almost the same begin almost the same.
        while (a.peer.address[0] ^ b.peer.address[0]) < 128 {
            b = dev().await;
        }
        let one = |_| Peer {
            device: Hash(warble_crypto::random()),
            address: crate::address_of(&warble_crypto::random()),
            seen: 7 * SAME,
            ..c.peer.clone()
        };
        let all: Vec<_> = (0..60).map(one).collect();
        a.net.set_peers(all.clone());
        b.net.set_peers(all);
        assert_eq!(a.net.unlinked(), a.net.unlinked());
        assert_ne!(a.net.unlinked()[..AT_FIRST], b.net.unlinked()[..AT_FIRST]);
    }

    /// Someone who is away is called rarely if many are, but at once when others see them.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_who_is_with_others_is_called_at_once() {
        let (mut a, b) = (dev().await, dev().await);
        let away = |_| Peer {
            device: Hash(warble_crypto::random()),
            address: crate::address_of(&warble_crypto::random()),
            // So the turn of B comes after all of theirs.
            seen: SAME,
            ..b.peer.clone()
        };
        let friend = Peer { close: true, ..away(0) };
        let all: Vec<_> = (0..300).map(away).chain([b.peer.clone(), friend.clone()]).collect();
        a.net.set_peers(all.clone());
        // Someone close is still called as often as if there were nobody else.
        assert_eq!(a.net.pause(&friend, 100.0, Duration::from_secs(1)), Duration::from_secs(99));
        assert!(a.net.pause(&friend, SOON, Duration::ZERO) <= Duration::from_millis(MEET));
        let port = b.net.port();
        a.net.hint(&b.peer.device, Here { direct: vec![([127, 0, 0, 1], port).into()], relays: vec![] });
        // B doesn't know A yet, and doesn't call later either.
        tokio::time::sleep(Duration::from_secs(8)).await;
        b.net.set_peers(vec![Peer { dial: false, ..a.peer.clone() }]);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(a.net.links().is_empty(), "A doesn't call any more for now");
        a.net.set_about([b.peer.device].into());
        assert_eq!(timeout(Duration::from_secs(3), a.link()).await.expect("at once").device(), b.peer.device);
        // Whoever says that again and again can't make this device call every time.
        let one = all[0].device;
        a.net.set_about([one].into());
        let first = a.net.state().stirred[&one];
        a.net.set_about(HashSet::new());
        a.net.set_about([one].into());
        assert_eq!(a.net.state().stirred[&one], first);
    }

    /// Whoever was removed can't learn where a device is by calling it through a relay. They still hear that they are out,
    /// over a link that shows them nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_shows_no_address_to_someone_removed() {
        let (mut a, mut x) = (dev().await, dev().await);
        let caller = Pair::new(&a.net.0.secret, &x.peer.address).unwrap().caller(&a.peer.address);
        let relay = crate::MemberRelay::start(0).await.unwrap();
        relay.allow([a.peer.address, x.peer.address, crate::address_of(&caller)]);
        let specs = relay.specs([[127, 0, 0, 1].into()]);
        a.net.wait_at(&specs, false).await;
        a.net.set_peers(vec![Peer { dial: false, ..x.peer.clone() }]);
        x.net.set_peers(vec![a.peer.clone()]);
        x.net.hint(&a.peer.device, Here { direct: vec![], relays: specs.clone() });
        let (la, lx) = (a.link().await, x.link().await);
        assert_eq!((la.device(), lx.device()), (x.peer.device, a.peer.device));
        assert!(!la.is_unasked(), "A called back");
        // Only the one who doesn't know it yet waits there like anyone else with a link.
        assert_eq!((a.net.relays_in_use(), x.net.relays_in_use()), (vec![], specs.clone()));
        la.send(b"you are out".to_vec());
        let got = x.next(|e| if let Event::Message(_, m) = e { Some(m) } else { None }).await;
        assert_eq!(got, b"you are out");
        for _ in 0..20 {
            assert_eq!((lx.seen_at(), lx.way()), (None, Way::Relay));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Once they had the time to hear it, they don't see any more when this device is there.
        a.net.state().told.get_mut(&x.peer.address).unwrap().1 = true;
        la.close();
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(a.net.links().is_empty());
        }
        // Someone who belongs again gets a straight way.
        a.net.set_peers(vec![x.peer.clone()]);
        let straight = async {
            loop {
                let l = x.link().await;
                for _ in 0..30 {
                    if l.seen_at().is_some() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        };
        timeout(Duration::from_secs(20), straight).await.expect("a straight way");
    }

    /// Someone comes back on a new device that nobody knows. Only with the address key of the old one are they let in
    /// through a relay.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_device_in_place_of_an_old_one() {
        let (mut a, new) = (dev().await, dev().await);
        let old: [u8; 32] = warble_crypto::random();
        let known =
            Peer { device: Hash(warble_crypto::random()), address: crate::address_of(&old), ..new.peer.clone() };
        let caller = Pair::new(&old, &a.peer.address).unwrap().caller(&known.address);
        let relay = crate::MemberRelay::start(0).await.unwrap();
        relay.allow([a.peer.address, crate::address_of(&caller)]);
        let specs = relay.specs([[127, 0, 0, 1].into()]);
        a.net.wait_at(&specs, false).await;
        a.net.set_peers(vec![known]);
        let at = Here { direct: vec![], relays: specs };
        let wait = Duration::from_secs(10);
        let to = a.peer.address;
        let ties = a.peer.ties;
        let come = |old: Option<[u8; 32]>| new.net.knock_again(to, &at, false, old.map(|o| (o, ties)), wait);
        let mut t = come(Some(old)).await.expect("they are let in");
        t.say(b"it's me again").await.unwrap();
        a.next(|e| matches!(e, Event::Knock(_)).then_some(())).await;
        a.net.set_peers(vec![]);
        assert!(timeout(Duration::from_secs(3), come(Some(old))).await.is_err(), "they were removed in the meantime");
    }

    /// Whoever calls hears nothing until they have said who they are, and strangers never do.
    #[tokio::test(flavor = "multi_thread")]
    async fn strangers_hear_nothing() {
        let (a, x) = (dev().await, dev().await);
        let to = PublicKey::from_bytes(&a.peer.address).unwrap();
        let to = EndpointAddr::from_parts(to, [TransportAddr::Ip(([127, 0, 0, 1], a.net.port()).into())]);
        let conn = x.net.0.endpoint.wait().await.connect(to, LINK).await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let sig = pair::prove(&x.net.0.key, &exporter(&conn).unwrap(), Side::Caller);
        let hello = pack(&Hello { version: VERSION, device: x.peer.device, run: 1, sig });
        // The first byte is enough to open the stream.
        let whole = [&(hello.len() as u32).to_be_bytes()[..], &hello].concat();
        send.write_all(&whole[..1]).await.unwrap();
        let mut b = [0; 1];
        assert!(timeout(Duration::from_secs(1), recv.read(&mut b)).await.is_err(), "nothing comes yet");
        send.write_all(&whole[1..]).await.unwrap();
        assert!(timeout(Duration::from_secs(5), recv.read(&mut b)).await.unwrap().is_err(), "it was closed");
        let why = conn.closed().await;
        assert!(matches!(why, ConnectionError::ApplicationClosed(c) if c.reason == b"unknown"[..]));
    }

    /// Whoever opened a door with another version turns everyone away before anything is said. That still says why.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_door_of_another_version() {
        let other = Endpoint::builder(presets::Empty)
            .crypto_provider(crate::provider())
            .alpns(vec![b"warble/door/0".to_vec()])
            .relay_mode(RelayMode::Custom(RelayMap::empty()))
            .bind()
            .await
            .unwrap();
        let port = other.bound_sockets().iter().find(|a| a.is_ipv4()).unwrap().port();
        let here = Here { direct: vec![([127, 0, 0, 1], port).into()], relays: vec![] };
        let door = *other.id().as_bytes();
        let task = tokio::spawn(async move {
            while let Some(i) = other.accept().await {
                assert!(i.await.is_err());
            }
        });
        let a = dev().await;
        let r = a
            .net
            .knock(&Lead { door, word: warble_crypto::random() }, &here, false, true, false, Duration::from_secs(10))
            .await;
        assert!(matches!(r, Err(Error::Version)));
        task.abort();
    }

    /// A device that calls while this one doesn't know where it is has found the way in by itself.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_from_somewhere_unknown() {
        let (mut a, b) = (dev().await, dev().await);
        a.net.set_peers(vec![b.peer.clone()]);
        // By then A has tried, and has seen that there is no address.
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(a.net.state().dialed.is_empty());
        b.net.set_peers(vec![a.peer.clone()]);
        let port = a.net.port();
        b.net.hint(&a.peer.device, Here { direct: vec![([127, 0, 0, 1], port).into()], relays: vec![] });
        assert!(a.link().await.is_unasked());
    }

    /// Someone who was away knows only the old address key of a device. It finds them, and gets in as itself.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_address_key() {
        let (mut a, mut b) = (dev().await, dev().await);
        let old: [u8; 32] = warble_crypto::random();
        b.net.set_peers(vec![Peer { address: crate::address_of(&old), ..a.peer.clone() }]);
        let relay = crate::MemberRelay::start(0).await.unwrap();
        let caller = Pair::new(&old, &b.peer.address).unwrap().caller(&crate::address_of(&old));
        relay.allow([b.peer.address, crate::address_of(&caller)]);
        let specs = relay.specs([[127, 0, 0, 1].into()]);
        b.net.wait_at(&specs, false).await;
        a.net.set_peers(vec![b.peer.clone()]);
        a.net.hint(&b.peer.device, Here { direct: vec![], relays: specs });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(a.net.links().is_empty() && b.net.links().is_empty());
        a.net.set_former(&HashMap::from([(b.peer.device, Former { address: old, device: None, ties: b.peer.ties })]));
        let (la, lb) = (a.link().await, b.link().await);
        assert!(la.is_former() && la.device() == b.peer.device && lb.device() == a.peer.device);
        // Once they have heard of the new one, they use that.
        a.net.set_former(&HashMap::new());
        b.net.set_peers(vec![a.peer.clone()]);
        relay.allow([a.peer.address, b.peer.address]);
        let (la, lb) = (a.link().await, b.link().await);
        assert!(!la.is_former() && la.device() == b.peer.device && lb.device() == a.peer.device);
    }

    /// After a reset, this device calls a friend as the one that it was. As soon as they have heard of the new one, it gets in
    /// as that. They have no way to find it themselves.
    #[tokio::test(flavor = "multi_thread")]
    async fn new_keys_right_after_the_old_ones() {
        let (mut a, mut b) = (dev().await, dev().await);
        let secret: [u8; 32] = warble_crypto::random();
        let key = Arc::new(Key::from_seed(&warble_crypto::hybrid::Seed::new()));
        let device = Hash(warble_crypto::random());
        let (ties, address) = (a.peer.ties, crate::address_of(&secret));
        let was =
            Peer { device, key: key.public().clone(), address, dial: true, close: false, public: true, seen: 0, ties };
        b.net.set_peers(vec![was.clone()]);
        a.net.set_peers(vec![b.peer.clone()]);
        let former = Former { address: secret, device: Some((device, key)), ties: b.peer.ties };
        a.net.set_former(&HashMap::from([(b.peer.device, former)]));
        let direct = vec![([127, 0, 0, 1], b.net.port()).into()];
        a.net.hint(&b.peer.device, Here { direct, relays: vec![] });
        let (la, lb) = (a.link().await, b.link().await);
        assert!(la.is_as_former_device() && la.device() == b.peer.device && lb.device() == device);
        // They would let it in, but don't call it. The old one is out, and may still hear so.
        b.net.set_peers([a.peer.clone(), was].map(|p| Peer { dial: false, ..p }).into());
        let (la, lb) = timeout(Duration::from_secs(10), async { (a.link().await, b.link().await) }).await.unwrap();
        assert!(!la.is_former() && la.device() == b.peer.device && lb.device() == a.peer.device);
    }
}
