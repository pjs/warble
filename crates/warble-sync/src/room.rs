// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! One device's copy of a room, and how it stays the same as everyone else's.
//!
//! It never waits for anything and never touches the network. The caller hands it what other devices sent and tells it
//! the time, and [`Room::take`] gives back what to send and what happened. That way a test can run ten devices on odd
//! schedules in a fraction of a second.
//!
//! When two devices meet they agree in this order, and each step waits for the one before:
//!
//! 1. The signed changes to the member list. Even a removed member gets these, and nothing else.
//! 2. The encryption keys. Whoever is behind applies the commits they missed. If the room has split, both work out the
//!    same winning half, and the other half is welcomed back into it.
//! 3. The messages. Each asks for the places of every chain it lacks, newest first.

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::{Key, Public, Signature, Use};
use warble_crypto::identity::Person;
use warble_crypto::mls::{self, Group, MemberKey, State, Ticket};
use warble_crypto::{Hash, media, pack, random, seal, unpack, unpack_open};

use crate::cards::{DeviceCard, Signed};
use crate::log::{Item, Link, Moment, Named, Pace, Profile, What, ahead, body_hash, read_body, sign, write_body};
use crate::members::{
    Act, Changes, Did, FORMATS, HEADS, Kind, Last, List, Members, PAST, Reach, Role, SignedChange, Since, side_by_side,
};
use crate::store::{CHECKED, Chain, Epoch, LOOK_AGAIN, Op, OpKind, Store, StoreError};
use crate::tree::{self, Loads, Node, Pool, Tree};

/// So many of the first stored changes of a room had good signatures, each of them. The hash covers them as they are stored,
/// this device, the room and the build that checked them, so anything else is checked again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checked {
    room: i64,
    rows: usize,
    hash: Hash,
}

/// This device.
pub struct Me {
    pub person: Person,
    pub id: Hash,
    pub device: Hash,
    pub key: Key,
    pub member: MemberKey,
    pub card: Signed<DeviceCard>,
}

/// What a room needs from outside for each step.
#[derive(Clone, Copy)]
pub struct Cx<'a> {
    pub store: &'a Store,
    pub me: &'a Me,
    /// The time for dating things, in milliseconds since 1970.
    pub now: i64,
    /// The time for waiting, in milliseconds since some moment. Unlike the clock, nobody can set it.
    pub tick: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum RoomError {
    #[error(transparent)]
    Store(StoreError),
    #[error(transparent)]
    Crypto(#[from] warble_crypto::Error),
    #[error("not allowed: {0}")]
    NotAllowed(&'static str),
    /// Something couldn't be stored before, and the room wasn't [read again](Room::read_again) since.
    #[error("the room rests until it is read again")]
    Rests,
}

pub type Result<T> = std::result::Result<T, RoomError>;

thread_local! {
    static FAILED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the database failed a room on this thread since this was asked last. What the room has in memory may be ahead
/// of what is stored then, so it has to be [read again](Room::read_again).
pub fn has_failed() -> bool {
    FAILED.replace(false)
}

impl From<StoreError> for RoomError {
    fn from(e: StoreError) -> Self {
        if matches!(e, StoreError::Db(_) | StoreError::Broken) {
            FAILED.set(true);
        }
        Self::Store(e)
    }
}

/// A commit, and the epochs it leads from and to.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Commit {
    pub from: Hash,
    pub to: Hash,
    /// The changes its author knew of. The fingerprint in it goes with these.
    pub heads: Vec<Hash>,
    pub at: i64,
    pub bytes: Vec<u8>,
}

/// A device says it was in an epoch. This shows which half of a split room is alive.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Note {
    pub room: Hash,
    pub epoch: Hash,
    pub time: i64,
    pub device: Hash,
}

/// A device asks to be welcomed into the group.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package {
    pub room: Hash,
    pub device: Hash,
    pub time: i64,
    pub package: Vec<u8>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Hello {
    pub heads: Vec<Hash>,
    /// The epoch this device is in, and the ones that led there, newest first.
    pub line: Vec<Hash>,
    /// The same, for a device whose half of a split room lost and that waits to be welcomed into the other.
    pub was: Vec<Hash>,
    /// Which devices of this room it has a link to, so that nobody sends anything twice. If it begins with `CHANGED`, it
    /// only names those that came or went since the hello before, and with `ALL`, it names them all. The first version
    /// knew neither, so whoever begins with a device has that one, and is told everything in the old way.
    pub links: Vec<Hash>,
    /// The line goes on from this epoch as it did in the hello before, and whether it is the one in `was`. It can be long,
    /// and rarely changes by much.
    pub rest: Option<(Hash, bool)>,
    /// A hash of the notes that are here, so that nobody sends any that are.
    pub notes: Hash,
    /// Nothing that was said before is known here, so the next one from the other side has to be whole.
    pub first: bool,
    /// Something that others have didn't come from whoever brought it to them, so they should send it.
    pub asks: bool,
    /// What the clock of this device says. It may be wrong, and then so is every date that comes from there.
    pub time: i64,
}

/// What devices send each other about a room.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Msg {
    Hello(Hello),
    Changes(Changes),
    Commits(Vec<Commit>),
    Notes(Vec<Signed<Note>>),
    Package(Box<Signed<Package>>),
    /// The epochs that led here come with the changes that were known in each, newest first. If the room ever splits,
    /// that decides whose word counted before.
    Welcome {
        /// Zero if it is the same for several, who all get it.
        to: Hash,
        line: Vec<(Hash, Vec<Hash>)>,
        bytes: Vec<u8>,
    },
    /// Something for everyone, as an MLS private message.
    Live {
        epoch: Hash,
        by: Hash,
        bytes: Vec<u8>,
    },
    /// Something short-lived for everyone, under a key the epoch shares.
    Blip {
        epoch: Hash,
        by: Hash,
        bytes: Vec<u8>,
    },
    /// History, under a key the epoch shares.
    History {
        epoch: Hash,
        bytes: Vec<u8>,
    },
    /// This device now has a chain up to here.
    Got {
        device: Hash,
        place: u64,
    },
    /// The notes that are here, by device, and when each was made. The other side sends those that are missing.
    Noted(Vec<(Hash, i64)>),
    /// Asks for an answer, or is one. As messages stay in order, it tells how long everything takes just now.
    Echo(bool),
    /// Something for everyone that is large, for this device and to be handed on to these.
    Pass {
        to: Vec<Hash>,
        msg: Box<Msg>,
    },
    /// The public keys of a big group, for newcomers.
    Tree(Tree),
}

/// What is in a [`Msg::Live`].
#[doc(hidden)]
#[derive(Serialize, Deserialize)]
#[expect(clippy::large_enum_variant, reason = "it lives only for a moment")]
pub enum Live {
    Op { item: Item, sig: Signature },
    Signal(Vec<u8>),
}

/// What is in a [`Msg::History`].
#[doc(hidden)]
#[derive(Serialize, Deserialize)]
pub enum History {
    /// The newest place of each chain, and hashes whose text is missing.
    Have {
        tops: Vec<(Hash, u64, Hash)>,
        holes: Vec<Hash>,
    },
    Want(Vec<(Hash, u64, u64)>),
    Run(Box<Stretch>),
    Bodies(Vec<(Hash, Arc<Vec<u8>>)>),
    /// A hash of the newest places.
    Sum(Hash),
    /// Asks for the newest places, by someone who has others.
    Which(Hash),
}

/// Places of one chain in a row.
#[doc(hidden)]
#[derive(Serialize, Deserialize)]
pub struct Stretch {
    pub device: Hash,
    pub items: Vec<Item>,
    /// By the device itself, over the last of them. Without it, the place after vouches for them.
    pub sig: Option<Signature>,
    /// There is nothing before these for whoever asked. If there are none, there is nothing up to `top`.
    pub floor: bool,
    /// The last place that this is about.
    pub top: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum To {
    All,
    One(Hash),
}

/// What happened.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The member list, the roles or the settings.
    List,
    /// This device came into the group, or the group has new keys.
    Epoch,
    /// Another device came into the epoch that this one is in, so it can read from now on what isn't sent twice.
    Beside(Hash),
    /// Something was said, changed or deleted.
    Ops(Vec<Hash>),
    /// Messages that had been waiting have reached someone.
    Reached(Vec<Hash>),
    /// Something short-lived, from a device. The signed ones came as MLS messages.
    Signal { from: Hash, bytes: Vec<u8>, signed: bool },
    /// This person was removed.
    Out,
    /// Two different messages claim one place of this device's chain.
    Clash(Hash),
    /// The others have newer messages by this very device, so its disk was set back.
    SetBack,
    /// The others can't let this device in, see [`Room::is_apart`].
    Apart,
    /// The keys for someone at a door here.
    Keys(Hash, Keys),
}

#[derive(Clone, Debug)]
pub enum Out {
    Send(To, Msg),
    /// This also goes in order with everything else, but shouldn't wait for what is ahead of it there.
    Ahead(Hash, Msg),
    Event(Event),
}

/// A change that was sent to someone.
#[derive(Clone, Copy, Default)]
struct Sent {
    /// Which of the questions went after it. Once that is answered, it isn't on its way any more.
    after: u32,
    times: u32,
    /// Not before this it is sent once more.
    again: i64,
}

impl Sent {
    /// It is sent now, before this question.
    fn went(&mut self, after: u32, now: i64) {
        self.times += 1;
        self.after = after;
        self.again = now + if self.times < AT_ONCE { 0 } else { AGAIN << (self.times - AT_ONCE).min(9) };
    }
}

struct Peer {
    /// They know this device only as the one that it was before, so what they say is meant for that one.
    former: bool,
    /// Their last hello.
    hello: Option<Hello>,
    /// Their clock less the time for waiting here, as far as the hellos tell.
    clock: Option<i64>,
    /// When to ask for the changes that they know and this device doesn't.
    lacking: Option<i64>,
    /// What they were asked for, and when.
    asked: HashMap<Hash, i64>,
    /// What they were asked for in vain: they sent it, but it doesn't count here. Asking again would never end.
    vain: HashMap<Hash, (u64, u64)>,
    /// What they said they don't have either, until they next tell what they have.
    lacks: HashMap<Hash, (u64, u64)>,
    /// The epoch they last said they are in.
    epoch: Option<Hash>,
    /// The line in the last hello to them.
    said: Vec<Hash>,
    /// Whether they understand `CHANGED` and `History::Sum`, as far as their hellos tell.
    new: bool,
    /// Whether they hand things on.
    passes: bool,
    /// Whether they know [`Tree`], and whether they were told that this device does.
    trees: (bool, bool),
    /// Up to where they said that they have what this device wrote.
    got: Option<u64>,
    /// That they can't get to this epoch with the commits from here, and when they heard so.
    without: Option<(Hash, i64)>,
    /// The links in the last hello to them.
    told: Vec<Hash>,
    /// The latest changes that they had when that could last be told here.
    had: Vec<Hash>,
    /// What they were last told about the messages that are here, and which changes they had then.
    summed: Option<(Hash, Hash, Vec<Hash>)>,
    /// They have other messages than this device, and haven't been asked which ones yet.
    other: Option<Hash>,
    /// When they were last asked.
    compared: i64,
    /// They have others, but none that this device wants: a hash of theirs, and one of those that are here.
    fine: Option<(Hash, Hash)>,
    /// They sent changes that this version can't read.
    newer: bool,
    /// The next one has to say everything, and that nothing they sent before is known here.
    anew: bool,
    /// They didn't have this room yet, so nothing that they were told about it got there.
    unheard: bool,
    /// The notes that went between here and there, by device: when each was made, and when it went.
    notes: HashMap<Hash, (i64, i64)>,
    /// A hash of the notes that they were told are here, and when.
    noted: Option<(Hash, i64)>,
    /// The commits that they were handed, when, and which of the questions went after each.
    commits: HashMap<Hash, (i64, u32)>,
    /// The packages that they were handed: when each was made, when it went, and how often.
    packages: HashMap<Hash, (i64, i64, u32)>,
    behind: Option<i64>,
    /// Whether they were asked for those commits once more.
    late: bool,
    /// Whether they asked for all that they lack, whoever else may be about to send it.
    asks: bool,
    /// When they were asked for an answer that hasn't come yet.
    echo: Option<i64>,
    /// How many of these questions went, and how many were answered.
    echoes: (u32, u32),
    /// Another one has to follow, because something was sent after the last.
    again: bool,
    /// The changes that were sent to them.
    changes: HashMap<Hash, Sent>,
    /// When to look again whether they still lack any of those.
    retry: Option<i64>,
    /// The latest changes that the last hello to them named.
    named: Vec<Hash>,
    /// How much they may know, and with which changes that was worked out. Only for those who aren't in the room.
    reach: Option<(Vec<Hash>, Reach)>,
    /// They seemed to lack something that was on its way.
    held: bool,
    /// What they hand on to others and may not have done yet, and which of the questions went after it.
    hands: Vec<(u32, Vec<Hash>, Msg)>,
    /// How long the last answer took. It waited behind everything that was sent before it, there as well as here.
    lag: i64,
    /// When the last answer came.
    heard: i64,
}

impl Peer {
    /// How long it takes at present until something is there and the answer to it is here.
    fn lag(&self, now: i64) -> i64 {
        self.lag.max(self.echo.map_or(0, |t| now - t)).clamp(0, 60_000)
    }
}

/// The epochs that led to one, newest first, each with the changes that were known in it.
type Line = Vec<(Hash, Vec<Hash>)>;

/// The keys of the room for someone who is at a door here, and has no link to anyone yet.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Keys {
    line: Line,
    bytes: Vec<u8>,
}

/// A request for the keys that goes along at the door, before the room is here.
pub struct Request {
    ticket: Ticket,
    pub package: Signed<Package>,
}

impl Request {
    pub fn new(me: &Me, room: Hash, now: i64) -> Result<Self> {
        let ticket = Ticket::new(&me.member)?;
        let what = Package { room, device: me.device, time: now, package: ticket.package().to_vec() };
        Ok(Self { ticket, package: Signed::new(&me.key, Use::Package, what) })
    }
}

/// What it takes to go back one epoch, while two changes can still race.
struct Before {
    state: mls::State,
    epoch: Hash,
    role: Option<Role>,
    commit: Hash,
}

/// How much one half of a split room counts, the most important first.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Score {
    /// When the owner was last there.
    owner: Option<i64>,
    admins: usize,
    people: usize,
    name: std::cmp::Reverse<Hash>,
}

/// A request for the keys. The answer can take its time through a slow relay, and still counts after the next request.
struct Wish {
    ticket: Ticket,
    asked: i64,
    of: Hash,
    /// Nobody has to wait for the answer, because it came, or whoever was asked is gone or has no keys either.
    gone: bool,
    /// It was handed over at a door, and the answer comes from there.
    door: bool,
}

/// A signal that some didn't get from here, because one of these two has a link to them.
struct LeftTo {
    to: Vec<Hash>,
    by: [Hash; 2],
    m: Msg,
    at: i64,
}

/// Whether someone who says this has a link to one of these.
fn reaches(h: &Hello, to: &[Hash]) -> bool {
    to.iter().any(|d| h.links.contains(d))
}

/// How long whoever came in waits at most for the keys from the door. It says so if none come, so this is only for the case that
/// it goes silent.
const AT_DOOR: i64 = 60_000;
/// So many requests are kept for someone who isn't on the list yet, how big each may be, and for how long.
const EARLY_ASKS: usize = 8;
const EARLY_MOST: usize = 64 << 10;
const EARLY_FOR: i64 = 10_000;
/// So many of them count at once.
const WISHES: usize = 8;
/// How long the keys, or what leads to them, may take to get to someone before they are sent again. Welcomes get longer
/// each time.
const ON_ITS_WAY: i64 = 40_000;
/// How long an answer to a request for the keys may take.
const WISH_LASTS: i64 = 10 * 60 * 1000;

/// If a clock moves this far, somebody set it.
const CLOCK_SET: i64 = 60_000;

/// How long someone who came in has to wait for a chain whose end at that moment isn't here yet.
const UNKNOWN: i64 = 10 * 60 * 1000;

/// How long two changes for the same epoch count as a race.
const RACE: i64 = 10_000;
/// How long those who are here wait for someone who may have the keys of the room, before they go on with new ones.
const KEYLESS: i64 = 60_000;
/// The same while someone is here who takes this device for the one that it was before. They hear of the new one, but may
/// take a while to let it in.
const FORMER: i64 = 5 * 60_000;
/// How long the next device in line waits for the one before it.
const TURN: i64 = 10_000;
/// The most that a slow line adds to that when someone was removed.
const OUT_LAG: i64 = 20_000;
/// So many of those who come before it hear at once that someone waits for the keys. Each of them makes the commit if
/// nobody before them does, and in a big room, a request to everyone costs more than the commit.
const FIRST: usize = 3;
/// So many changes can be gone through in a millisecond to work out the list.
const PER_MS: u64 = 50;
/// Working out the list for more than this, in milliseconds, is a lot. So many times in a row are fine.
const A_LOT: u64 = 5;
const IN_A_ROW: u32 = 3;
/// How much longer than that the next changes then wait, and how long at most.
const REST_AFTER: u64 = 10;
const LONGEST_REST: u64 = 1000;
/// So many changes of one device are taken in at once then, so those of the others get through as well.
const IN_TURN: usize = 16;
/// So many in one message are taken in at once.
const TOGETHER: usize = 128;
/// So many of one device can wait, and that and the requests for the keys that it sent can have so many bytes, or fewer if
/// it isn't on the list.
const WAITING: usize = 2000;
const WAITING_BYTES: usize = 16 << 20;
const STRANGERS_BYTES: usize = 1 << 20;
/// So many people confirm that someone reset their identity, and how long each leaves it to the one before.
const WITNESSES: usize = 3;
const WITNESS_TURN: i64 = 2000;
/// How long to gather changes before making a commit.
const GATHER: i64 = 200;
/// How long a big room's devices wait before they tell everyone what is new, so that one hello does for more.
const GATHER_HELLO: i64 = 800;
/// How long a device in a big room rests for each hello it sent, so that what it sends has an upper limit.
const EACH_HELLO: i64 = 20;
/// How long a big room rests between two of them for each device beyond the first few.
const REST: i64 = 40;
/// How long it takes in a big room until whoever comes online has heard from most of the others.
const ARRIVES: i64 = 4000;
/// Links may take longer than that. As long as more and more come up, it waits for them, but not longer than this.
const ARRIVE_ALL: i64 = 12_000;
/// In a big room, the links come one after the other, and this is how much longer that can take for each device.
const ARRIVE_EACH: i64 = 250;
/// As long as someone asks for the keys this soon after someone else, a big room waits for the next one, but not longer than
/// the other in all.
const ASKING: i64 = 1000;
const ASKED_ALL: i64 = 8000;
/// How long someone who has come online and seems to have missed a change of the keys waits for whoever made it.
const MISSED: i64 = 30_000;
/// How long to leave a change of the keys to someone who comes first and has no link to this device, but to others here.
const ELSEWHERE: i64 = 6000;
/// How long to wait for the request of someone who has just come in.
const EXPECTED: i64 = 5000;
/// For how long someone counts as having just come in.
const NEW: u64 = 10_000;
/// How long until the others are told again that someone waits for the keys. It gets longer each time.
const REMIND: i64 = 3000;
/// Where the names are kept that came along when this device came in.
const NAMES: &str = "names";
/// Who became an admin, and which admins left, while what they deleted wasn't gone through yet.
const SETTLE: &str = "settle deletes";
type Settle = (Vec<Hash>, Vec<Hash>);
/// The search knows what the messages say that were edited.
const REWORDED: &str = "reworded";

/// Stands for the name that someone has in general, or for the one that they have in a room only.
fn name_key(who: &Hash, nick: bool) -> u64 {
    let h = Hash::of("whose name", &[&who.0, &[u8::from(nick)]]);
    u64::from_le_bytes(h.0[..8].try_into().expect("a hash is longer"))
}
/// Where it is kept when someone really came in.
const FAR: &str = "far";
/// Goes with it: from where on what others say is for someone, where neither the dates nor the ends can tell.
const FAR_FROM: &str = "far from";
/// What goes ahead of everything else may have this many bytes at most.
const AHEAD_OF_ALL: usize = 100_000;
/// So many of those are enough. Beyond that, only the date counts.
const MANY: usize = 1000;
/// How often the others are told which messages are here. While nothing happens in the room, it gets rarer, up to eight
/// times this.
const HAVE: i64 = 30_000;
/// The size of a piece of history, about.
const PIECE: usize = 256 * 1024;
/// The same for the one with the newest messages. It is about a screen full, so that it is there soon over a slow line,
/// too, and the rest follows.
const NEWEST: usize = 32 * 1024;
const LINE: usize = 200;
/// So many more messages than the one that is missing are asked for at a time after a chain went two ways.
const BESIDE: u64 = 50;
/// A device needs a new key after the first clash, and then only a copy of its old data that is put back makes another way.
/// Some computers are set back to the same state at every start, though.
const WAYS: usize = 64;
/// Stands before the links in a hello if they are only those that changed.
const CHANGED: Hash = Hash::ZERO;
/// Stands before them if they are all.
const ALL: Hash = Hash([1; 48]);
/// Comes after that from those who know `Msg::Pass`.
const PASSES: Hash = Hash([2; 48]);
/// Nobody has more of them.
const LINKS: usize = 5000;
/// So often someone gets the same change without a pause, and how long the first pause after that is.
const AT_ONCE: u32 = 3;
const AGAIN: i64 = 1000;
/// Asks for the last messages of everyone even if they are the same there.
const ANY: Hash = Hash::ZERO;
/// So many changes are sent in a big room to someone who hasn't asked for them.
const FEW: usize = 3;
/// How long whoever was asked for changes has for the first of them, and for each part after that, beyond what the line
/// takes. Someone else would send all of them once more.
const FILLS: i64 = 3000;
/// How long a change is news.
const NEWS: i64 = 60_000;
/// Up to so many devices, a room is small enough that everyone tells everyone everything at once.
const BIG: usize = 16;
/// How many epochs a device remembers having been in, for its note.
const STOOD: usize = 16;
/// So many devices in a big room say soon that they have the newest keys, besides the owner and the admins.
const NOTERS: usize = 32;
/// When the others do, if the keys didn't change again before that and the room didn't split.
const LATE_NOTE: i64 = 3_600_000;
/// How long the notes of both halves of a big room have to arrive before one of them gives way.
const NOTES_SETTLE: i64 = 3000;
/// How much later a note may come for each device beyond that.
const NOTE_TURN: i64 = 300;
/// So many get something large at once and hand it on, if it is for at least this many and so many bytes in all.
const HANDS: usize = 4;
const MANY_MORE: usize = 10;
const LOAD: usize = 32 << 10;
/// With this much in all, it is worth it for fewer as well. The line here would be busy with it for seconds.
const HEAVY: usize = 2 << 20;
/// Nothing larger is handed on. A change of the keys takes about 2 kB for each device in the room.
const PASSED: usize = 4 << 20;
/// How many messages with keys that aren't here yet wait for them.
const EARLY: usize = 256;
const EARLY_BYTES: usize = 8 << 20;
/// What someone may have handed on without a check: four times this at once, and once more in each `FAIR_TIME`.
const FAIR: usize = 256 << 10;
const FAIR_EACH: usize = 24_000;
const FAIR_TIME: usize = 10_000;
/// For how many epochs the keys of signals are kept, how many signals wait for keys that aren't here yet, and how long.
const LATELY: usize = 3;
/// When someone is taken out, voices between two others may go on for this long with something that they still know, too.
/// By then the new keys should have come to everyone.
const OLD_VOICES: i64 = 60_000;
const UNOPENED: usize = 64;
/// So many signals are kept in case a link is gone that was to bring them to someone, and only those with fewer bytes.
const LEFT_TO: (usize, usize) = (64, 16 << 10);
/// So many pass them on to each device that lost such a link.
const PASS_LEFT: usize = 2;
const WAITS: i64 = 10_000;

/// How far back a device looks for what it said too fast, when it starts.
const LATELY_SAID: i64 = 600_000;

type BlipKey = zeroize::Zeroizing<[u8; 32]>;

/// What this device remembers of an epoch of the last few.
struct Lately {
    epoch: Hash,
    /// What signals are sealed with, unless someone who was in it is out now.
    blips: Option<BlipKey>,
    /// What voices between two devices are sealed with, besides what only those two know.
    voices: BlipKey,
    inside: HashSet<Hash>,
    /// How long it still counts once someone who was in it is out.
    until: Option<i64>,
}
/// So many bytes of commits are kept for others, and so many are handed to someone who lacks them. An answer that lets them
/// in anew is smaller than that. In a big room it is more, and costs everyone else another commit as well, so there it is
/// so much for each device.
const COMMITS: usize = 1 << 20;
const HANDED: usize = 300_000;
const WELCOME_EACH: usize = 14_000;
const HANDED_EACH: usize = 30_000;
/// How long a device keeps its keys, about, if nothing else gives it new ones: a stolen copy of them is worth nothing from
/// then on. In a big room it takes longer, so that there are no more than a few such changes a day in all. Each costs
/// everyone something, and whoever is away for many of them has to be let in anew.
const DAY: i64 = 86_400_000;
const KEYS_LAST: i64 = 7 * DAY;
const RENEWALS_A_DAY: i64 = 4;
/// It waits for so long after the last message and the last change of the keys.
const QUIET: i64 = 2 * 60_000;
const SETTLED: i64 = 5 * 60_000;
/// How long it waits at least and at most once it has links.
const RENEW_AFTER: (i64, i64) = (5 * 60_000, 60 * 60_000);
/// If it never gets quiet, or someone says that they are elsewhere all the time, it doesn't wait any longer than this.
const RENEW_ANYWAY: i64 = 3 * 60 * 60_000;
const RENEW: &str = "renew";
/// After this many changes of the keys, those that nobody needs any more are cleared away.
const TIDY: u32 = 20;
/// So many times in this long a device is let in at once when it asks. After that it takes longer each time, because the
/// keys change for everyone, and something must be wrong with it.
const ANSWERS: usize = 5;
const ANSWERS_IN: i64 = 60 * 60 * 1000;
/// When another device reads the member list in another way than this one, asking it again is in vain. It is tried again
/// after this long, and less often each time.
const APART: i64 = 60_000;
/// A message from further ahead than this waits until its day comes.
pub const AHEAD: i64 = 86_400_000;

/// A name from up to this long after someone left still counts as theirs, because clocks differ.
const LATE: i64 = 60 * 60 * 1000;

/// Whether something was said before its device was removed at that time, whatever the clock of the device made of it.
fn is_before(list: &List, l: &Link, removed: i64) -> bool {
    list.last.get(&l.by).is_some_and(|(end, at)| *at == removed && l.place < *end)
}

/// A change, its date, when it came here, and where the chains ended then.
type Far = (Hash, i64, i64, BTreeMap<Hash, (u64, Hash)>);

/// Whoever lets someone in can give that any date, and until then nobody would hand that person anything. A date that is
/// further ahead than any clock may be doesn't count, so this notes what was here when the change came.
fn note_far(
    cx: Cx,
    n: i64,
    new: &[SignedChange],
    chains: &HashMap<Hash, Chain>,
    far: &mut HashMap<Hash, (i64, Since)>,
) -> Result<()> {
    let lets_in = |a: &Act| matches!(a, Act::Join(_) | Act::LetIn { yes: true, .. } | Act::Bot { .. });
    let odd: Vec<_> = new
        .iter()
        .filter(|c| c.change.time > cx.now + AHEAD + 60 * 60 * 1000 && lets_in(&c.change.act))
        .take(MANY.saturating_sub(far.len()))
        .collect();
    if odd.is_empty() {
        return Ok(());
    }
    let ends: Arc<BTreeMap<_, _>> =
        Arc::new(chains.iter().filter_map(|(d, c)| Some((*d, (c.end()?, c.top?)))).collect());
    for c in odd {
        let since = Since { change: c.id(), ms: cx.now, said: cx.now, ends: ends.clone(), from: None };
        far.insert(c.id(), (c.change.time, since));
    }
    save_far(cx, n, far)
}

fn save_far(cx: Cx, n: i64, far: &HashMap<Hash, (i64, Since)>) -> Result<()> {
    let all: Vec<Far> = far.iter().map(|(id, (ms, s))| (*id, *ms, s.ms, (*s.ends).clone())).collect();
    cx.store.room_set(n, FAR, &all)?;
    let from: Vec<(Hash, BTreeMap<Hash, u64>)> =
        far.iter().filter_map(|(id, (_, s))| Some((*id, (**s.from.as_ref()?).clone()))).collect();
    Ok(cx.store.room_set(n, FAR_FROM, &from)?)
}

/// For whoever made the room, who was there from the start. The clock that says when that was may have been wrong.
static START: LazyLock<Since> = LazyLock::new(Since::default);

pub struct Room {
    pub id: Hash,
    /// Its number in the database.
    pub n: i64,
    members: Members,
    group: Option<Group>,
    before: Option<Before>,
    /// The names and keys of the last few epochs, for signals from those who don't have the last change of the keys yet,
    /// each with the devices that were in it.
    lately: VecDeque<Lately>,
    /// Signals from an epoch that this device doesn't have yet, who brought them, and when.
    unopened: VecDeque<(Hash, Msg, i64)>,
    /// The last signals, and who didn't get them from here because they have a link to one of two others.
    left_to: VecDeque<LeftTo>,
    /// When the current epoch began here.
    entered: i64,
    /// When something was last said here.
    stirred: i64,
    /// From when on this device should have new keys, by the clock, and the epoch in which it got the ones it has.
    renew: Option<i64>,
    renewed: Option<Hash>,
    /// That time has come: since when that is known here, and when it does it if it is quiet.
    renews: Option<(i64, i64)>,
    noted: bool,
    /// The latest epochs that this device came into, and when, the newest last.
    stood: VecDeque<(Hash, i64)>,
    notes: HashMap<Hash, Signed<Note>>,
    line: Vec<Hash>,
    chains: HashMap<Hash, Chain>,
    /// What was cleared lately is only hidden until everyone has heard of the removal.
    hiding: Option<Hiding>,
    /// The other ways that chains went.
    ways: Vec<Way>,
    /// The ends of chains that went two ways, where all of the one that is the chain here has come.
    followed: HashMap<Hash, Hash>,
    /// How far this device got on the way back from such an end, until something was missing.
    way_back: HashMap<Hash, (u64, Hash)>,
    /// Where this device's own chain ended when it took this room off itself before. It goes on from there.
    past: Option<(u64, Hash)>,
    paces: HashMap<Hash, Pace>,
    /// What this device said too fast for the others to show at once, and when they do.
    slowed: HashMap<Hash, i64>,
    peers: BTreeMap<Hash, Peer>,
    /// Devices that asked to be welcomed, and when each of them did.
    packages: HashMap<Hash, (Signed<Package>, i64)>,
    /// From whom each of those came here first, and when.
    came_from: HashMap<Hash, (Hash, i64)>,
    /// Who is at a door here and waits for the keys, or did before.
    at_door: HashMap<Hash, (bool, i64)>,
    /// When each device was last welcomed, so that an old request can't throw it out again.
    welcomed: HashMap<Hash, i64>,
    /// The time in the last request of each device that was answered. The same one may still come by another way.
    answered: HashMap<Hash, i64>,
    /// Until when a welcome may still be on its way to each device, and how often it was welcomed without coming in.
    on_its_way: HashMap<Hash, (i64, u32)>,
    /// When each device was let in lately.
    answers: HashMap<Hash, VecDeque<i64>>,
    /// An answer didn't go with the member list as this device reads it: how the list was, until when it doesn't ask again,
    /// and how often this happened.
    apart: Option<(Hash, i64, u32)>,
    /// How many times the keys changed since the old ones were cleared away.
    untidy: u32,
    /// Which linked device brought each of the latest changes, and when.
    brought: HashMap<Hash, (Hash, i64)>,
    /// The same for the latest commits, by the epoch that each leads to.
    given: HashMap<Hash, (Hash, i64)>,
    /// What this device asked for the keys with, oldest first.
    wishes: Vec<Wish>,
    /// This half of a split room lost, so this device has to be welcomed into the other.
    lost: bool,
    /// Since when nobody here has been in a half that won.
    stuck: Option<i64>,
    /// Since when nobody here has had any keys of the room.
    keyless: Option<i64>,
    /// Since when this device waits for someone who takes it for the one that it was before. Counts for the room, also
    /// while the link to them is gone for a while. The other is when they were last here.
    former: Option<(i64, i64)>,
    /// Until when someone may still answer who was asked for commits.
    asking: Option<i64>,
    /// How many of those who are further didn't have the commits that this device lacks.
    without: usize,
    /// The same for changes.
    filling: Option<(Hash, i64)>,
    /// Since when someone is linked.
    online: i64,
    /// When the last link came up.
    last_link: i64,
    /// When someone last asked for the keys.
    last_asked: i64,
    /// The place of the last thing written here that others were to hand on, and when to ask those who don't say that they
    /// have it.
    unsure: Option<(u64, i64)>,
    /// Commits and welcomes that came before the changes they go with.
    early: Vec<(Hash, Commit)>,
    /// Messages that came before the commits, and when.
    early_live: Vec<(Hash, Msg, i64)>,
    /// How much was handed on for each device lately, and when that was.
    passed_on: HashMap<Hash, (i64, usize)>,
    early_welcome: Option<(Line, Vec<u8>, Option<Vec<Node>>)>,
    /// The welcomes whose trees are on their way.
    loads: Loads,
    /// What newcomers may ask for.
    pool: Pool,
    /// Requests from someone who isn't on the list here yet, with who sent them and when they came. In a big room, the news
    /// that somebody came takes a longer way than what they ask for.
    early_packages: Vec<(Hash, i64, Signed<Package>)>,
    due: Option<i64>,
    /// Since when others have gone on from the epoch here.
    passed: Option<i64>,
    /// Since when someone has the keys who was removed.
    leaving: Option<i64>,
    hello_due: Option<i64>,
    /// How long this device waits in this epoch before it says that it has the keys.
    note_turn: Option<(Hash, i64)>,
    /// Since when this device has known that the room is split, and when it last saw that.
    split: Option<(i64, i64)>,
    /// When everyone was last told what is here.
    told_all: i64,
    have_due: Option<i64>,
    /// How many times in a row everyone was told what is here although nothing was new.
    calm: u32,
    /// Until when someone may still answer which messages they have.
    comparing: Option<i64>,
    seen: HashSet<Hash>,
    seen_order: VecDeque<Hash>,
    newest: Moment,
    profiles: HashMap<(Hash, bool), Signed<Named>>,
    /// When people last said it in the room themselves. Whoever comes in gives their name at the door first.
    said: HashMap<(Hash, bool), Moment>,
    /// Devices beside this one that go offline with it, so what they have doesn't count as passed on.
    pub near: HashSet<Hash>,
    was_in: bool,
    /// The clock less the time for waiting. It only changes when someone sets the clock, or after the computer slept.
    set: i64,
    /// When someone was let in, as far as this device can tell, where the change has a date that can't be right.
    far: HashMap<Hash, (i64, Since)>,
    /// Which changes were made by someone who had which other ones. That never changes, and finding out takes a while.
    knew: RefCell<HashMap<(Hash, Hash), bool>>,
    /// The code that was worked out last, and what it stands for.
    code: RefCell<Option<(Hash, String)>>,
    /// What waits while the list isn't worked out again, so that nobody can keep this device busy with changes: who sent
    /// it, and what.
    waiting: Vec<(Hash, Msg)>,
    /// Identities that were reset, and when this device looks whether enough others know of it.
    resets: Vec<Hash>,
    look_at_resets: i64,
    /// How often in a row working out the list was a lot, and until when it isn't done again.
    worked: (u32, i64),
    /// So many of the stored changes come from another version.
    unread: usize,
    /// Others have changes that this version can't read.
    ahead: Option<Hash>,
    /// Something couldn't be stored, so what is here may be ahead of what is on the disk. If the room went on from it, a
    /// message could be missing for good, or the others could think that this device has it.
    rests: bool,
    out: Vec<Out>,
}

/// Which links came or went since a peer was told of them, or all of them if that is shorter or has to be.
fn news(told: &mut Vec<Hash>, links: Vec<Hash>, all: bool) -> Vec<Hash> {
    let (old, new): (HashSet<Hash>, HashSet<Hash>) = (told.drain(..).collect(), links.iter().copied().collect());
    told.clone_from(&links);
    let changed: Vec<Hash> = std::iter::once(CHANGED).chain(old.symmetric_difference(&new).copied()).collect();
    if all || changed.len() > links.len() { [ALL, PASSES].into_iter().chain(links).collect() } else { changed }
}

/// Whether someone's history was cleared for the time from which an operation is.
fn is_cleared(list: &List, who: Option<Hash>, l: &Link) -> bool {
    let is_in = |a: i64, b: i64| (a..=b).contains(&l.at.ms) || l.at.ms > b && is_before(list, l, b);
    list.cleared.iter().any(|(p, a, b)| Some(*p) == who && is_in(*a, *b))
}

/// A random time from nothing up to this long.
fn a_part_of(long: i64) -> i64 {
    (u64::from_le_bytes(random()) % long.max(1) as u64) as i64
}

/// Where a device wrote something else in the place of what others had from it already, as it does once an older copy of its
/// data was put back, its chain goes two ways. This is where the one ends that isn't the chain here.
#[derive(Clone, Serialize, Deserialize)]
struct Way {
    device: Hash,
    place: u64,
    top: Hash,
    sig: Signature,
    /// Everything is here down to where the two part. Until then it isn't certain either that this is another way. Where the
    /// chain here ended before something further up came may turn out to be a part of it.
    whole: bool,
}

/// How far one gets on the way back from an end of a chain.
enum Back {
    /// This place is missing.
    Lost(u64),
    /// Everything is here from this place on, where the ways part.
    Whole(u64),
    /// It isn't an end of this chain.
    Wrong,
}

const WAYS_KEPT: &str = "other ways";

/// What is known of who has heard of the latest removals that cleared something.
#[derive(Clone, Serialize, Deserialize)]
struct Hiding {
    since: i64,
    /// The latest changes then.
    heads: Vec<Hash>,
    heard: BTreeSet<Hash>,
}

/// Under what name [`Room::hiding`] is kept.
const HIDING: &str = "hiding";
/// What was cleared is wiped after this long, even if someone hasn't been here since.
const HIDE: i64 = 30 * 86_400_000;

fn list_devices(list: &List) -> HashSet<Hash> {
    list.devices().map(|(d, _)| *d).collect()
}

/// Under what name the end of this device's own chain is kept after the room itself is gone.
fn past(room: &Hash) -> String {
    format!("past {}", room.hex())
}

impl Room {
    // ---- making and opening ----

    /// Starts a new room with only this device in it.
    pub fn create(cx: Cx, kind: Kind) -> Result<Self> {
        let me = cx.me;
        let first = Members::start(&me.key, kind, me.person.clone(), me.card.clone(), cx.now);
        let mut room = Self::enter(cx, vec![first])?;
        let print = room.members.list().fingerprint();
        let mut group = Group::create(&me.member, &room.id.0, Some(&print))?;
        cx.store.save_group(room.n, &group.changes()?)?;
        group.saved();
        room.line = vec![group.epoch()];
        room.save_epoch(cx, group.epoch(), None, None)?;
        room.group = Some(group);
        room.entered = cx.tick;
        room.was_in = true;
        room.event(Event::Epoch);
        Ok(room)
    }

    /// Takes in a room that this device knows only the changes of. It still has to be welcomed.
    pub fn enter(cx: Cx, changes: Vec<SignedChange>) -> Result<Self> {
        let mut members = Members::default();
        let new = members.add_all(changes);
        if members.is_empty() {
            return Err(RoomError::NotAllowed("there is no such room"));
        }
        let id = members.room();
        let mut far = HashMap::new();
        let n = cx.store.together(|| -> Result<i64> {
            let n = cx.store.add_room(&id)?;
            for c in &new {
                cx.store.save_change(n, c)?;
            }
            note_far(cx, n, &new, &HashMap::new(), &mut far)?;
            Ok(n)
        })?;
        let mut r = Self::with(cx, n, members, None);
        r.far = far;
        r.was_in = r.is_member(cx.me);
        Ok(r)
    }

    /// Opens a room from the database.
    pub fn open(cx: Cx, n: i64, id: Hash) -> Result<Self> {
        Self::open_all(cx, vec![(n, id)], "").0.remove(0).1
    }

    /// Opens several at once. What takes long and needs only one of them is done side by side.
    ///
    /// Signatures that the same `build` has checked before, by what [`CHECKED`] says, aren't checked again. An empty one
    /// trusts nothing. What comes with the rooms belongs there from now on, if it differs from what is there.
    pub fn open_all(cx: Cx, rooms: Vec<(i64, Hash)>, build: &str) -> (Vec<(Hash, Result<Self>)>, Option<Vec<Checked>>) {
        let read = |n| Ok::<_, StoreError>((cx.store.change_rows(n)?, cx.store.group(n)?));
        // What can't be read is as good as nothing.
        let was: Vec<Checked> =
            if build.is_empty() { None } else { cx.store.get(CHECKED).ok().flatten() }.unwrap_or_default();
        let (mut all, mut lists, mut states) = (vec![], vec![], vec![]);
        for (n, id) in rooms {
            let (rows, state, failed) = match read(n) {
                Ok((rows, state)) => (rows, state, None),
                Err(e) => (vec![], State::default(), Some(e)),
            };
            all.push((n, id, failed));
            lists.push((rows, was.iter().find(|c| c.room == n)));
            states.push((id, state));
        }
        let of = |id: &Hash, rows: &[Vec<u8>]| {
            let first = [build.as_bytes(), &cx.me.device.0, &id.0];
            let parts: Vec<&[u8]> = first.into_iter().chain(rows.iter().map(Vec::as_slice)).collect();
            Hash::of("warble checked changes", &parts)
        };
        let ids: Vec<Hash> = all.iter().map(|(_, id, _)| *id).collect();
        let lists = side_by_side(ids.into_iter().zip(lists).collect(), |(id, (rows, was))| {
            // Only the very bytes that were checked count, and they are the ones that are read here.
            let same = was.filter(|c| rows.get(..c.rows).is_some_and(|r| of(&id, r) == c.hash));
            let first = same.map_or(0, |c| c.rows);
            let (mut list, mut known, mut unread) = (vec![], HashSet::new(), 0);
            for (i, r) in rows.iter().enumerate() {
                let Ok(c) = unpack::<SignedChange>(r) else {
                    unread += 1;
                    continue;
                };
                // The same change with another signature isn't the one that was checked.
                if i < first {
                    known.insert(c.id());
                } else {
                    known.remove(&c.id());
                }
                list.push(c);
            }
            let hash = match same {
                Some(c) if c.rows == rows.len() => c.hash,
                _ if build.is_empty() => Hash::ZERO,
                _ => of(&id, &rows),
            };
            ((list, known), unread, rows.len(), hash)
        });
        let (mut lists, mut about) = (lists, vec![]);
        let lists = lists.drain(..).map(|(list, unread, rows, hash)| {
            about.push((unread, rows, hash));
            list
        });
        let members = Members::of_all(lists.collect());
        let mut now = vec![];
        for (((n, _, failed), (_, good)), (unread, rows, hash)) in all.iter().zip(&members).zip(&about) {
            if *good && *unread == 0 && failed.is_none() && *rows > 0 {
                now.push(Checked { room: *n, rows: *rows, hash: *hash });
            }
        }
        let now = (!build.is_empty() && now != was).then_some(now);
        let all =
            all.into_iter().zip(about).map(|((n, id, failed), (unread, ..))| (n, id, failed.map_or(Ok(unread), Err)));
        // A group that can't be read isn't lost: any member can welcome this device again.
        let load = |(id, state): (Hash, State)| if state.is_empty() { None } else { Group::load(&id.0, state).ok() };
        let groups = side_by_side(states, load);
        let parts = all.zip(members).zip(groups);
        let rooms = parts.map(|(((n, id, unread), (m, _)), g)| {
            (id, unread.map_err(Into::into).and_then(|u| Self::made(cx, n, id, m, g, u)))
        });
        (rooms.collect(), now)
    }

    fn made(cx: Cx, n: i64, id: Hash, members: Members, group: Option<Group>, unread: usize) -> Result<Self> {
        if members.room() != id {
            return Err(StoreError::Damaged.into());
        }
        let mut r = Self::with(cx, n, members, group);
        r.unread = unread;
        r.chains = cx.store.chains(n)?;
        for (d, c) in cx.store.mended(n, &r.chains)? {
            // On a full disk it is found again the next time.
            let _ = cx.store.save_chain(n, &d, &c);
            r.chains.insert(d, c);
        }
        let mut from: HashMap<Hash, BTreeMap<Hash, u64>> =
            cx.store.room_get::<Vec<_>>(n, FAR_FROM)?.unwrap_or_default().into_iter().collect();
        for (id, ms, at, ends) in cx.store.room_get::<Vec<Far>>(n, FAR)?.unwrap_or_default() {
            let from = from.remove(&id).map(Arc::new);
            r.far.insert(id, (ms, Since { change: id, ms: at, said: at, ends: Arc::new(ends), from }));
        }
        r.trust_clock(cx, false)?;
        if let Some(g) = &r.group {
            r.line = cx.store.line(n, &g.epoch(), LINE)?;
        }
        for s in cx.store.notes::<Signed<Note>>(n)? {
            r.noted |= s.what.device == cx.me.device && r.line.first() == Some(&s.what.epoch);
            r.notes.insert(s.what.device, s);
        }
        for op in cx.store.of_kind(n, OpKind::Profile)? {
            if let Some(What::Profile(p)) = op.what {
                r.heard_name(&p);
            }
        }
        for p in cx.store.room_get::<Vec<Signed<Named>>>(n, NAMES)?.unwrap_or_default() {
            r.note_profile(p);
        }
        r.hiding = cx.store.room_get(n, HIDING)?.flatten();
        if cx.store.room_get::<bool>(n, LOOK_AGAIN)? == Some(true) {
            let now = r.list().clone();
            r.clear(cx, &List::default(), &now)?;
            cx.store.room_set(n, LOOK_AGAIN, &false)?;
        }
        // What was said just before Warble was closed may still be held back by the others.
        let mut last = cx.store.said_by(n, &[cx.me.device], cx.now - LATELY_SAID, cx.now)?;
        last.sort_by_key(|o| o.link.place);
        last.iter().for_each(|o| r.note_pace(cx, &o.link));
        r.was_in = r.is_member(cx.me);
        r.renew = cx.store.room_get(n, RENEW)?;
        r.let_go(cx)?;
        cx.store.together(|| cx.store.bury_rest(n))?;
        r.settle_deletes(cx)?;
        r.reword_all(cx)?;
        Ok(r)
    }

    /// Goes back to what is stored, after something couldn't be. The others are asked for the rest once there was time
    /// to make room on the disk.
    pub fn read_again(&mut self, cx: Cx) -> Result<()> {
        let mut r = Self::open(cx, self.n, self.id)?;
        std::mem::swap(&mut r.peers, &mut self.peers);
        for p in r.peers.values_mut() {
            p.asked.clear();
            p.vain.clear();
            p.lacks.clear();
            // Whatever came while this room rested was dropped.
            p.anew = true;
        }
        std::mem::swap(&mut r.near, &mut self.near);
        std::mem::swap(&mut r.out, &mut self.out);
        std::mem::swap(&mut r.paces, &mut self.paces);
        std::mem::swap(&mut r.slowed, &mut self.slowed);
        std::mem::swap(&mut r.seen, &mut self.seen);
        std::mem::swap(&mut r.seen_order, &mut self.seen_order);
        r.entered = self.entered;
        (r.hello_due, r.have_due) = (Some(cx.tick + 3000), Some(cx.tick + 5000));
        *self = r;
        Ok(())
    }

    fn with(cx: Cx, n: i64, members: Members, group: Option<Group>) -> Self {
        let past = cx.store.get::<(Hash, u64, Hash)>(&past(&members.room())).ok().flatten();
        Self {
            past: past.filter(|(d, ..)| *d == cx.me.device).map(|(_, place, top)| (place, top)),
            ways: cx.store.room_get(n, WAYS_KEPT).ok().flatten().unwrap_or_default(),
            followed: HashMap::new(),
            way_back: HashMap::new(),
            id: members.room(),
            n,
            members,
            group,
            before: None,
            lately: VecDeque::new(),
            unopened: VecDeque::new(),
            left_to: VecDeque::new(),
            entered: cx.tick,
            stirred: cx.tick,
            renew: None,
            renewed: None,
            renews: None,
            noted: false,
            stood: VecDeque::new(),
            notes: HashMap::new(),
            line: vec![],
            hiding: None,
            chains: HashMap::new(),
            paces: HashMap::new(),
            slowed: HashMap::new(),
            peers: BTreeMap::new(),
            packages: HashMap::new(),
            came_from: HashMap::new(),
            at_door: HashMap::new(),
            welcomed: HashMap::new(),
            answered: HashMap::new(),
            on_its_way: HashMap::new(),
            answers: HashMap::new(),
            apart: None,
            untidy: TIDY,
            brought: HashMap::new(),
            given: HashMap::new(),
            wishes: vec![],
            lost: false,
            stuck: None,
            keyless: None,
            former: None,
            asking: None,
            without: 0,
            filling: None,
            online: 0,
            last_link: 0,
            last_asked: i64::MIN / 2,
            unsure: None,
            early: vec![],
            early_live: vec![],
            passed_on: HashMap::new(),
            early_welcome: None,
            early_packages: vec![],
            loads: Loads::default(),
            pool: Pool::default(),
            due: None,
            passed: None,
            leaving: None,
            hello_due: None,
            note_turn: None,
            split: None,
            told_all: 0,
            have_due: None,
            calm: 0,
            comparing: None,
            seen: HashSet::new(),
            seen_order: VecDeque::new(),
            newest: Moment::default(),
            profiles: HashMap::new(),
            said: HashMap::new(),
            near: HashSet::new(),
            was_in: false,
            set: cx.now - cx.tick,
            far: HashMap::new(),
            knew: RefCell::default(),
            code: RefCell::default(),
            waiting: vec![],
            resets: vec![],
            look_at_resets: 0,
            worked: (0, 0),
            unread: 0,
            ahead: None,
            rests: false,
            out: vec![],
        }
    }

    /// How many changes of the list are stored that this version can't read.
    pub fn unread(&self) -> usize {
        self.unread
    }

    /// Whether this version is too old for the room. A change that it can't read may be the one that put somebody out, so
    /// nothing is sent then either.
    pub fn has_moved(&self) -> bool {
        self.unread > 0 || self.list().has_moved()
    }

    /// Someone who sends changes that this version can't read. Anyone can send such a thing, so one person isn't enough for
    /// that as long as this device agrees with someone else. It is only there to be shown: whoever it is, they must not be
    /// able to keep anyone from going on here.
    pub fn newer(&self) -> Option<Hash> {
        self.ahead
    }

    fn look_ahead(&mut self) {
        if self.ahead.is_none() && !self.peers.values().any(|p| p.newer) {
            return;
        }
        let (mut newer, mut same) = (BTreeSet::new(), false);
        for (d, p) in &self.peers {
            let (Some(who), Some(h)) = (self.list().owner_of(d), &p.hello) else { continue };
            if h.heads.iter().all(|x| self.members.has(x)) {
                same = true;
            } else if p.newer {
                newer.insert(*who);
            }
        }
        let ahead = newer.first().copied().filter(|_| newer.len() > 1 || !same);
        if std::mem::replace(&mut self.ahead, ahead) != ahead {
            self.event(Event::List);
        }
    }

    /// Where this copy stands, in one line, for tests and logs. It names nobody.
    pub fn trace(&self) -> String {
        let line: Vec<_> = self.line.iter().take(4).map(Hash::short).collect();
        let heads: Vec<_> = self.members.heads().iter().map(Hash::short).collect();
        let state = if self.lost {
            "lost"
        } else if self.is_in() {
            "in"
        } else {
            "out"
        };
        format!(
            "{state} {} heads {} links {} notes {} packages {} due {:?} race {} wishes {} waiting {}",
            line.join("<"),
            heads.join(","),
            self.peers.len(),
            self.notes.len(),
            self.packages.len(),
            self.due,
            self.before.is_some(),
            self.wishes.len(),
            self.waiting.len(),
        )
    }

    /// What to send and what happened since the last call.
    pub fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    /// Whether the room does nothing until it is [read again](Self::read_again).
    pub fn rests(&self) -> bool {
        self.rests
    }

    /// Does something that may write to the database. If that fails, the room rests from then on.
    fn awake<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.rests {
            FAILED.set(true);
            return Err(RoomError::Rests);
        }
        let before = FAILED.replace(false);
        let done = f(self);
        self.rests |= FAILED.get();
        FAILED.set(before || self.rests);
        done
    }

    fn event(&mut self, e: Event) {
        self.out.push(Out::Event(e));
    }

    fn send(&mut self, to: Hash, m: Msg) {
        self.out.push(Out::Send(To::One(to), m));
    }

    // ---- looking ----

    pub fn list(&self) -> &Arc<List> {
        self.members.list()
    }

    pub fn members(&self) -> &Members {
        &self.members
    }

    pub fn is_member(&self, me: &Me) -> bool {
        self.list().members.get(&me.id).is_some_and(|m| m.devices.contains_key(&me.device))
    }

    /// Whether this device has the room's keys.
    pub fn is_in(&self) -> bool {
        self.group.as_ref().is_some_and(Group::is_member) && !self.lost
    }

    /// Whether a device can read what is said now.
    pub fn can_read(&self, device: &Hash) -> bool {
        self.group.as_ref().is_some_and(|g| g.members().iter().any(|(_, d)| d == device))
    }

    pub fn epoch(&self) -> Option<Hash> {
        self.group.as_ref().map(Group::epoch)
    }

    /// Who could read what was said in an epoch: whether nobody could who isn't here any more, and whether everyone could
    /// who is here now. Of an epoch that isn't known any more, it says neither.
    pub fn readers(&self, store: &Store, epoch: &Hash) -> Result<(bool, bool)> {
        let Some(e) = store.epoch(self.n, epoch)? else { return Ok((false, false)) };
        let (now, then) = (self.list(), self.members.list_at(&e.heads));
        // Whoever came and went since may have been given what was said before.
        let was_here = |d: &Hash| self.members.device(d).is_some() && now.device(d).is_none();
        let mut left = now.last.iter().filter(|(d, _)| was_here(d));
        let safe = left.all(|(d, end)| then.last.get(d) == Some(end) && then.device(d).is_none());
        Ok((safe, now.members.keys().all(|w| then.members.contains_key(w))))
    }

    /// The number of times the keys have changed.
    pub fn count(&self) -> u64 {
        self.group.as_ref().map_or(0, Group::count)
    }

    /// The 30 digits everyone in the room sees alike. They take a while to work out, so they are kept until the keys
    /// change.
    pub fn code(&self) -> Option<String> {
        let from = self.group.as_ref()?.authenticator();
        let id = Hash::of("warble room code from", &[&from]);
        let mut kept = self.code.borrow_mut();
        if kept.as_ref().is_none_or(|(of, _)| *of != id) {
            *kept = Some((id, warble_crypto::codes::room_code(&from)));
        }
        kept.as_ref().map(|(_, code)| code.clone())
    }

    /// The key for a call in a direct message.
    pub fn media(&self) -> Option<(u32, media::Base)> {
        let g = self.group.as_ref()?;
        Some((g.me(), g.media().ok()?))
    }

    /// Which device has a place in the group.
    pub fn at(&self, place: u32) -> Option<Hash> {
        self.group.as_ref()?.at(place)
    }

    /// A secret that everyone in the room can work out right now.
    pub fn secret(&self, label: &str) -> Option<zeroize::Zeroizing<[u8; 32]>> {
        self.group.as_ref()?.secret(label, b"").ok()
    }

    /// The name and picture someone goes by in this room: the ones for this room, else their own.
    pub fn profile(&self, who: &Hash) -> Option<Profile> {
        let own = self.own_profile(who);
        let Some(nick) = self.nick(who) else { return own.cloned() };
        let mut p = nick.clone();
        if p.name.is_empty() {
            p.name = own?.name.clone();
        }
        Some(p)
    }

    /// What someone goes by only here. Without a name or without a picture, that part is the same as everywhere.
    pub fn nick(&self, who: &Hash) -> Option<&Profile> {
        let p = &self.profiles.get(&(*who, true))?.what.profile;
        (!p.name.is_empty() || p.face != crate::members::Icon::Letter).then_some(p)
    }

    pub fn own_profile(&self, who: &Hash) -> Option<&Profile> {
        self.profiles.get(&(*who, false)).map(|p| &p.what.profile)
    }

    /// What everyone here is called, for someone who comes in and can't read what was said before.
    pub fn names(&self) -> Vec<Signed<Named>> {
        let l = self.list();
        let here = |p: &&Signed<Named>| {
            self.person_of(&p.what.by).is_some_and(|w| l.members.contains_key(&w) || l.waiting.contains_key(&w))
        };
        self.profiles.values().filter(here).cloned().collect()
    }

    /// The names of those who were here at some time since `from` and are gone. Their lines stay in the chat, but what they said
    /// themselves may have been cleared.
    fn names_gone(&self, from: i64) -> impl Iterator<Item = (&Hash, &Signed<Named>)> {
        let l = self.list();
        // What they say after they left is no longer for this room.
        let then = move |w: &Hash, n: &Named| l.gone.get(w).is_some_and(|g| g.at >= from && n.at.ms <= g.at + LATE);
        self.profiles.iter().filter(move |((w, _), p)| then(w, &p.what)).map(|((w, _), p)| (w, p))
    }

    /// From when on this person and that of another device both know the room.
    fn both_since(&self, me: &Me, other: &Hash) -> i64 {
        let l = self.list();
        let from = |p: &Hash| l.members.get(p).map_or(i64::MAX, |m| m.from.ms);
        from(&me.id).max(l.owner_of(other).map_or(i64::MAX, from))
    }

    /// Which names are known here that weren't said in the room, or `all` of them, as far as the one with another device may
    /// know of them. See [`Self::known_among`].
    pub fn known_names(&self, me: &Me, other: &Hash, all: bool) -> Vec<(u64, Moment)> {
        let gone = self.names_gone(self.both_since(me, other)).map(|(_, p)| p.clone());
        if all {
            return self.known_among(&self.names().into_iter().chain(gone).collect::<Vec<_>>());
        }
        let l = self.list();
        let here = |w: &Hash| l.members.contains_key(w) || l.waiting.contains_key(w);
        let here = self.unsaid().filter(|(w, _)| here(w)).map(|(_, p)| p.clone());
        self.known_among(&here.chain(gone).collect::<Vec<_>>())
    }

    /// Names in few bytes: whose each is, and from when.
    pub fn known_among(&self, names: &[Signed<Named>]) -> Vec<(u64, Moment)> {
        let of = |p: &Signed<Named>| Some((name_key(&self.person_of(&p.what.by)?, p.what.profile.nick), p.what.at));
        let mut all: Vec<_> = names.iter().filter_map(of).collect();
        all.sort_unstable();
        all
    }

    /// The names of people in the room that someone else knows and this device doesn't, and how many of theirs belong to
    /// nobody whom this device knows in the room.
    pub fn lacks_names(&self, theirs: &[(u64, Moment)]) -> (Vec<u64>, usize) {
        let l = self.list();
        let mut mine = HashMap::new();
        for who in l.members.keys().chain(l.waiting.keys()).chain(l.gone.keys()) {
            for nick in [false, true] {
                let at = self.profiles.get(&(*who, nick)).map(|p| p.what.at);
                mine.insert(name_key(who, nick), at);
            }
        }
        let news = |(k, at): &&(u64, Moment)| mine.get(k).is_some_and(|m| m.is_none_or(|m| m < *at));
        let strange = theirs.iter().filter(|(k, _)| !mine.contains_key(k)).count();
        (theirs.iter().filter(news).map(|(k, _)| *k).collect(), strange)
    }

    /// Whether anyone in the room has no name here.
    pub fn lacks_a_name(&self) -> bool {
        self.list().members.keys().any(|w| !self.profiles.contains_key(&(*w, false)))
    }

    /// Some of the names, for someone who has asked for them.
    pub fn names_for(&self, me: &Me, other: &Hash, keys: &HashSet<u64>) -> Vec<Signed<Named>> {
        let asked = |p: &Signed<Named>| {
            self.person_of(&p.what.by).is_some_and(|w| keys.contains(&name_key(&w, p.what.profile.nick)))
        };
        let gone = self.names_gone(self.both_since(me, other)).map(|(_, p)| p.clone());
        self.names().into_iter().chain(gone).filter(asked).collect()
    }

    /// Takes in what [`Self::names`] gave, and returns those that are right and new here.
    pub fn take_names(&mut self, cx: Cx, list: Vec<Signed<Named>>) -> Result<Vec<(Hash, Signed<Named>)>> {
        self.awake(|r| r.keep_names(cx, list))
    }

    fn keep_names(&mut self, cx: Cx, list: Vec<Signed<Named>>) -> Result<Vec<(Hash, Signed<Named>)>> {
        let mut out = vec![];
        for p in list {
            if self.is_signed(&p)
                && !self.is_from_taken_off(&p.what)
                && let Some(who) = self.person_of(&p.what.by)
                && self.note_profile(p.clone())
            {
                out.push((who, p));
            }
        }
        if !out.is_empty() {
            cx.store.room_set(self.n, NAMES, &self.profiles.values().collect::<Vec<_>>())?;
        }
        Ok(out)
    }

    /// The names that were only given at a door. Whoever wasn't linked at that moment doesn't know them. What someone said
    /// before they left and came back counts as unsaid too, because those who came in meanwhile can't read it.
    fn unsaid(&self) -> impl Iterator<Item = (&Hash, &Signed<Named>)> {
        let l = self.list();
        let back = move |w: &Hash, t: &Moment| l.members.get(w).is_some_and(|m| t.ms < self.real(&m.joined).ms);
        let said = move |k: &(Hash, bool), at| self.said.get(k).is_some_and(|t| *t >= at && !back(&k.0, t));
        self.profiles.iter().filter(move |(k, p)| !said(k, p.what.at)).map(|((who, _), p)| (who, p))
    }

    /// The names that a device has given at a door and hasn't said in the room yet.
    pub fn unsaid_by(&self, device: &Hash) -> Vec<Profile> {
        self.unsaid().filter(|(_, p)| p.what.by == *device).map(|(_, p)| p.what.profile.clone()).collect()
    }

    /// What those are called who came while this device was here already, as far as they haven't said it in the room.
    pub fn news(&self, me: &Me) -> Vec<Signed<Named>> {
        let l = self.list();
        let Some(my) = l.members.get(&me.id) else { return vec![] };
        let since = self.real(&my.joined).ms.max(my.devices.get(&me.device).map_or(0, |d| d.made));
        let new = |w: &Hash| l.waiting.contains_key(w) || l.members.get(w).is_some_and(|m| m.joined.ms >= since);
        self.unsaid().filter(|(w, _)| **w != me.id && new(w)).map(|(_, p)| p.clone()).collect()
    }

    /// Whom to hand something on that came from this device: every linked member who has no link to it.
    pub fn beyond(&self, from: &Hash) -> Vec<Hash> {
        let l = self.list();
        let knows = |p: &Peer| p.hello.as_ref().is_some_and(|h| h.links.contains(from));
        let lacks = |(d, p): &(&Hash, &Peer)| *d != from && l.device(d).is_some() && !knows(p);
        self.peers.iter().filter(lacks).map(|(d, _)| *d).collect()
    }

    /// Whether someone's device gave a name after they had taken it off. What it said before then still counts.
    fn is_from_taken_off(&self, n: &Named) -> bool {
        let l = self.list();
        l.off.get(&n.by).is_some_and(|o| !o.moved) && l.last.get(&n.by).is_some_and(|(_, at)| n.at.ms > *at)
    }

    fn is_signed(&self, p: &Signed<Named>) -> bool {
        let key = self.members.device(&p.what.by).map(|d| &d.key);
        p.what.room == self.id && key.is_some_and(|k| p.check(k, Use::Name).is_ok())
    }

    /// The moment for something said now. It comes after everything seen so far, and is late enough for whoever came last.
    fn next_moment(&self, now: i64) -> Moment {
        // Whoever let them in may have a clock that is ahead of this one. What is said next stands below that in the chat, so
        // it isn't dated the same.
        let list = self.list();
        let all = list.members.values().map(|m| m.from.ms).chain(list.events.iter().map(|e| e.time + 1));
        let from = all.filter(|f| *f <= now + AHEAD + 60 * 60 * 1000).max().unwrap_or(0);
        let newest = self.newest.max(Moment { ms: from, tick: 0 });
        Moment::next(now, newest.min(Moment { ms: from.max(now + AHEAD), tick: 0 }))
    }

    /// Tells the room what this person is called.
    pub fn introduce(&mut self, cx: Cx, profile: Profile) -> Result<Hash> {
        let at = self.next_moment(cx.now);
        let p = Named { room: self.id, by: cx.me.device, at, profile };
        self.say(cx, &What::Profile(Box::new(Signed::new(&cx.me.key, Use::Name, p))))
    }

    /// Who is behind a device, also when it has been removed.
    pub fn person_of(&self, device: &Hash) -> Option<Hash> {
        self.members.device(device).map(|d| d.person)
    }

    /// Whether someone has the room's keys on any device, as far as this one can tell.
    pub fn has_keys(&self, person: &Hash) -> bool {
        let members = self.group.iter().flat_map(|g| g.members());
        members.into_iter().any(|(_, d)| self.person_of(d) == Some(*person))
    }

    /// The devices of this room that are linked.
    pub fn linked(&self) -> impl Iterator<Item = &Hash> {
        self.peers.keys().filter(|d| self.list().device(d).is_some())
    }

    pub fn is_linked(&self, device: &Hash) -> bool {
        self.peers.contains_key(device)
    }

    /// The linked members that haven't said anything about this room yet. One that stays like that may not know that this
    /// device is in it.
    pub fn silent(&self) -> impl Iterator<Item = &Hash> {
        let l = self.list();
        self.peers.iter().filter(|(d, p)| p.hello.is_none() && l.device(d).is_some()).map(|(d, _)| d)
    }

    /// Says hello once more to someone who hears nothing about this room. Gives back whether they have the room, which they
    /// do if they said anything about it themselves.
    pub fn speak_up(&mut self, cx: Cx, to: &Hash) -> bool {
        let has = self.peers.get(to).is_some_and(|p| p.hello.is_some());
        if has {
            self.greet(cx, *to, true, false, false);
        }
        has
    }

    /// Whether a linked device has a version that hands things on to others.
    pub fn hands_on(&self, d: &Hash) -> bool {
        self.peers.get(d).is_some_and(|p| p.passes)
    }

    pub fn has_links(&self) -> bool {
        !self.peers.is_empty()
    }

    /// The devices in the room this one has a link to that have a link to another one. A link to someone who was removed can
    /// stay because of another room.
    pub fn between(&self, device: &Hash) -> impl Iterator<Item = &Hash> {
        let has = move |p: &&Peer| p.hello.as_ref().is_some_and(|h| h.links.contains(device));
        let list = self.list();
        self.peers.iter().filter(move |(d, p)| has(p) && list.device(d).is_some()).map(|(d, _)| d)
    }

    /// Whether a device this one has a link to says that it has one to another.
    pub fn has_link(&self, device: &Hash, other: &Hash) -> bool {
        self.peers.get(device).and_then(|p| p.hello.as_ref()).is_some_and(|h| h.links.contains(other))
    }

    pub fn chain(&self, device: &Hash) -> Option<&Chain> {
        self.chains.get(device)
    }

    /// The devices whose chain went two ways, and the first place that two things claim.
    pub fn clashes(&self) -> impl Iterator<Item = (&Hash, u64)> {
        self.chains.iter().filter_map(|(d, c)| Some((d, c.clash?)))
    }

    pub fn newest(&self) -> Moment {
        self.newest
    }

    /// How far the chain of each device goes here.
    pub fn ends(&self) -> impl Iterator<Item = (&Hash, u64)> {
        self.chains.iter().filter_map(|(d, c)| Some((d, c.end()?)))
    }

    // ---- doing things ----

    /// Changes the member list or the settings.
    pub fn act(&mut self, cx: Cx, act: Act) -> Result<Hash> {
        self.awake(|r| r.change(cx, act))
    }

    fn change(&mut self, cx: Cx, mut act: Act) -> Result<Hash> {
        // Where the chain of a device ends that someone takes off, as far as it is here.
        if let Act::DeviceGone { card, last: last @ None } = &mut act
            && card.what.made >= 0
            && card.what.person == cx.me.person.id()
        {
            *last = Some(self.end_of(&card.what.device()));
        }
        self.tidy(cx)?;
        if !self.members.would_count(&cx.me.device, &act, cx.now) {
            return Err(RoomError::NotAllowed("the room would not accept this change"));
        }
        // Those who get the two at once see nobody's message come back in between.
        match &act {
            Act::Role { who, role } if *role < Role::Admin => self.stand_by(cx, &[*who])?,
            Act::Remove { who, .. } => self.stand_by(cx, who)?,
            _ => {}
        }
        let epoch = self.epoch().unwrap_or(Hash::ZERO);
        // What newcomers may see starts when they are let in. While someone's clock is ahead, everything here is dated
        // after what they said, so that moment has to be as well.
        let (time, past) = if matches!(act, Act::Join(_) | Act::LetIn { yes: true, .. } | Act::Bot { .. }) {
            let time = self.members.stamp(cx.now.max(self.newest.ms.min(cx.now + AHEAD) + 1));
            (time, cx.store.ends_after(self.n, time, PAST)?)
        } else {
            // The same for all devices of an identity that is given up.
            let ends = match &act {
                Act::Reset { reset, .. } => {
                    let old = self.list().members.get(&reset.old);
                    // One of the old devices knows of the others, and a new one may not have everything yet.
                    let knows = old.is_some_and(|m| m.devices.contains_key(&cx.me.device));
                    let all = old.into_iter().flat_map(|m| m.devices.keys());
                    all.filter(|d| knows || self.chains.contains_key(*d)).map(|d| self.end_of(d)).collect()
                }
                _ => vec![],
            };
            (self.members.stamp(cx.now), ends)
        };
        let c = self.members.change_at(&cx.me.key, cx.me.device, epoch, (time, cx.now), past, act);
        let id = c.id();
        self.take_changes(cx, vec![c], None)?;
        if self.members.has(&id) { Ok(id) } else { Err(RoomError::NotAllowed("the room did not accept this change")) }
    }

    /// Whether a device has said that it knows of every change that is here and that it may see.
    pub fn knows_all(&self, device: &Hash) -> bool {
        let hello = self.peers.get(device).and_then(|p| p.hello.as_ref());
        hello.is_some_and(|h| self.members.pieces_for(device, &h.heads, 50).is_empty())
    }

    /// Whether someone who is linked knows of changes that haven't come here yet, or hasn't said so far what they know.
    pub fn hears_more(&self) -> bool {
        let lacks = |h: &Hello| h.heads.iter().any(|x| !self.members.has(x));
        self.peers.values().any(|p| p.hello.as_ref().is_none_or(lacks))
    }

    /// Takes in changes that came another way than through a link.
    pub fn learn(&mut self, cx: Cx, changes: Vec<SignedChange>) -> Result<()> {
        self.awake(|r| r.take_changes(cx, changes, None).map(|_| ()))
    }

    /// Takes in what someone brought to a door, as if it had come over a link. Gives it back while the list isn't worked out
    /// again, and then it can be tried later.
    pub fn take_at_door(
        &mut self,
        cx: Cx,
        from: Hash,
        changes: Vec<SignedChange>,
    ) -> Result<Option<Vec<SignedChange>>> {
        if self.worked.1 > cx.tick {
            return Ok(Some(changes));
        }
        self.awake(|r| r.bring(cx, changes, Some(from)).map(|()| None))
    }

    /// Nothing can come after more changes than [`HEADS`] at once. If there are more loose ends than that, this ties them
    /// together first, by saying once more what this device can speak.
    fn tidy(&mut self, cx: Cx) -> Result<()> {
        while self.members.heads().len() > HEADS && self.is_member(cx.me) && !self.has_moved() {
            let epoch = self.epoch().unwrap_or(Hash::ZERO);
            let what = Act::Formats(FORMATS.to_vec());
            let c = self.members.change(&cx.me.key, cx.me.device, epoch, cx.now, what);
            if !self.take_changes(cx, vec![c], None)? {
                break;
            }
        }
        Ok(())
    }

    /// The last thing accepted from each device of some people, for a removal.
    pub fn last_of(&self, me: &Me, people: &[Hash]) -> Vec<Last> {
        let of = |d: &Hash| {
            let c = self.chains.get(d)?;
            Some(Last { device: *d, place: c.end()?, hash: c.top? })
        };
        let list = self.list();
        let devices = people.iter().filter_map(|p| list.members.get(p)).flat_map(|m| m.devices.keys());
        // Someone may still have a key that they gave up for a new one.
        let moved = list.off.iter().filter(|(d, o)| o.moved && self.person_of(d).is_some_and(|p| people.contains(&p)));
        // Nothing may ever have been said with it. Only who was there all the time can tell, others may not have got it.
        let came = self.sees(me.device).map(|s| s.ms.max(me.card.what.made));
        let unused = |d: &Hash| {
            let there = came.is_some_and(|ms| list.last.get(d).is_some_and(|(_, at)| ms <= *at));
            (there && !self.chains.contains_key(d)).then_some(Last { device: *d, place: 0, hash: Hash::ZERO })
        };
        devices.filter_map(of).chain(moved.filter_map(|(d, _)| of(d).or_else(|| unused(d)))).collect()
    }

    /// The last thing accepted from a device, or that there was nothing.
    fn end_of(&self, device: &Hash) -> Last {
        let c = self.chains.get(device).and_then(|c| Some((c.end()?, c.top?)));
        let (place, hash) = c.unwrap_or((0, Hash::ZERO));
        Last { device: *device, place, hash }
    }

    /// Whether everyone who has the room's keys belongs in it. Nothing new is sent while someone doesn't, or once the room
    /// speaks a format that this version can't.
    fn may_send(&self) -> bool {
        let list = self.list();
        !self.has_moved()
            && !self.rests
            && self.is_in()
            && self.group.as_ref().is_some_and(|g| g.members().iter().all(|(_, d)| list.device(d).is_some()))
    }

    /// Adds something to this device's chain and sends it.
    pub fn say(&mut self, cx: Cx, what: &What) -> Result<Hash> {
        let at = self.next_moment(cx.now);
        self.say_at(cx, what, at)
    }

    /// Says something that was written before this room was here, dated when it was written. Only what this device says
    /// first in a room can be, because nothing in its chain is older than what comes before it.
    pub fn say_late(&mut self, cx: Cx, what: &What, written: i64) -> Result<Hash> {
        let now = self.next_moment(cx.now);
        let end = self.own_end(&cx.me.device);
        let last = self.chains.get(&cx.me.device).filter(|c| c.end() == end.map(|(e, _)| e)).map(|c| c.at);
        let at = match (end, last) {
            (None, _) => Moment { ms: written, tick: 0 },
            (Some(_), Some(last)) => Moment::next(written, last),
            (Some(_), None) => now,
        };
        self.say_at(cx, what, at.min(now))
    }

    fn say_at(&mut self, cx: Cx, what: &What, at: Moment) -> Result<Hash> {
        self.awake(|r| r.write(cx, what, at))
    }

    fn write(&mut self, cx: Cx, what: &What, at: Moment) -> Result<Hash> {
        if !self.is_member(cx.me) {
            return Err(RoomError::NotAllowed("only members write here"));
        }
        if self.has_moved() {
            return Err(RoomError::NotAllowed("the room needs a newer version of Warble"));
        }
        let body = write_body(what);
        if body.len() > crate::log::BODY {
            return Err(RoomError::NotAllowed("it is too long"));
        }
        let me = cx.me.device;
        if self.chains.get(&me).is_some_and(|c| c.clash.is_some()) {
            return Err(RoomError::NotAllowed("this device has to start over with a new key"));
        }
        let end = self.own_end(&me);
        let place = end.map_or(0, |(e, _)| e + 1);
        let link = Link {
            room: self.id,
            by: me,
            place,
            prev: end.map_or(Hash::ZERO, |(_, top)| top),
            epoch: self.group.as_ref().map_or(Hash::ZERO, Group::epoch),
            at,
            ahead: ahead(at.ms, cx.now),
            body: body_hash(&body),
        };
        let sig = sign(&cx.me.key, &link);
        let item = Item { link, body: Some(Arc::new(body)) };
        let hash = item.link.hash();
        // It is on disk before it goes anywhere, so a crash never loses a place in the chain.
        cx.store.together(|| self.keep(cx, &item, Some(&sig), cx.now, true, false))?;
        self.note_pace(cx, &item.link);
        if self.may_send()
            && !self.peers.is_empty()
            && let Err(e) = self.send_live(cx, &Live::Op { item, sig })
        {
            // It is said already. The others get it when they next hear what this device has.
            tracing::warn!("a message goes out later: {e}");
        } else if self.peers.len() >= MANY_MORE {
            // Others hand it on, and it isn't sure that they do.
            self.unsure = Some((place, cx.tick + 2000 + 3 * self.slowest(cx)));
        }
        Ok(hash)
    }

    /// Works out when the others show what this device says, in the same way as they do.
    fn note_pace(&mut self, cx: Cx, l: &Link) {
        let shows = self.paces.entry(cx.me.device).or_default().show(l.said().min(cx.now));
        if shows > cx.now {
            self.slowed.insert(l.hash(), shows);
        }
    }

    /// Whether the others have this but don't show it yet, because there was too much at once.
    pub fn is_slowed(&self, h: &Hash, now: i64) -> bool {
        self.slowed.get(h).is_some_and(|t| *t > now)
    }

    /// Forgets what the others show by now, and says whether there was any.
    pub fn forget_slowed(&mut self, now: i64) -> bool {
        let was = self.slowed.len();
        self.slowed.retain(|_, t| *t > now);
        self.slowed.len() < was
    }

    /// The last thing this device said here, also if it isn't here any more.
    fn own_end(&self, me: &Hash) -> Option<(u64, Hash)> {
        let c = self.chains.get(me).and_then(|c| Some((c.end()?, c.top?)));
        c.into_iter().chain(self.past).max_by_key(|(e, _)| *e)
    }

    /// Takes the room off this device, with everything in it. The others still have what this device said, and two things
    /// in one place would count as a forgery, so where its chain ended is kept.
    pub fn forget(&self, cx: Cx) -> Result<()> {
        if let Some((place, top)) = self.own_end(&cx.me.device) {
            cx.store.set(&past(&self.id), &(cx.me.device, place, top))?;
        }
        Ok(cx.store.drop_room(self.n)?)
    }

    /// Sends something that isn't saved. The signed kind says for certain who it is from.
    pub fn signal(&mut self, cx: Cx, bytes: Vec<u8>, signed: bool) -> Result<()> {
        if !self.may_send() || self.peers.is_empty() {
            return Ok(());
        }
        if signed {
            return self.awake(|r| r.send_live(cx, &Live::Signal(bytes)));
        }
        let Some(k) = self.secret("warble blip") else { return Ok(()) };
        let epoch = self.epoch().unwrap_or(Hash::ZERO);
        let by = cx.me.device;
        let m = Msg::Blip { epoch, by, bytes: seal::seal(&k, &by.0, &bytes) };
        self.flood(cx, &m, None, by);
        Ok(())
    }

    fn send_live(&mut self, cx: Cx, live: &Live) -> Result<()> {
        let Some(g) = &mut self.group else { return Ok(()) };
        let bytes = g.seal(&cx.me.member, b"", &pack(live))?;
        let epoch = g.epoch();
        self.keep_group(cx, |_| Ok(()))?;
        let m = Msg::Live { epoch, by: cx.me.device, bytes };
        self.flood(cx, &m, None, cx.me.device);
        Ok(())
    }

    /// Stores what changed in the keys, together with what belongs to it. Unless all of it can be stored, the keys rest
    /// until the room was [read again](Room::read_again).
    fn keep_group(&mut self, cx: Cx, also: impl FnOnce(&Self) -> Result<()>) -> Result<()> {
        let Some(g) = &mut self.group else { return Ok(()) };
        let changes = g.changes()?;
        let kept = cx.store.together(|| {
            cx.store.save_group(self.n, &changes)?;
            also(self)
        });
        match (&kept, &mut self.group) {
            (Ok(()), Some(g)) => g.saved(),
            _ => FAILED.set(true),
        }
        kept
    }

    /// Passes something on to everyone who won't get it from whoever sent it.
    fn flood(&mut self, cx: Cx, m: &Msg, from: Option<Hash>, by: Hash) {
        let now = cx.tick;
        let h = Hash::of("warble flood", &[&pack(m)]);
        self.mark(h);
        // A commit is for those who are still in the epoch before it.
        let epoch = match m {
            Msg::Commits(c) => c.first().map(|c| c.from),
            _ => self.epoch(),
        };
        // It is also for those who were let in there a moment ago and haven't said so yet.
        // Whoever this very one let in has it with their welcome.
        let comes = |d: &Hash| {
            matches!(m, Msg::Commits(_)) && self.on_its_way.contains_key(d) && self.welcomed.get(d) != Some(&now)
        };
        // Where many catch up at once, everyone who just got it would send it to all others. So only one does, as far as
        // this device knows who has it. Whoever still lacks it then asks.
        let old = match (m, from.and_then(|f| self.peers.get(&f)?.hello.as_ref())) {
            (Msg::Commits(c), Some(h)) => c.last().map(|c| c.to).filter(|to| h.line.contains(to) && self.crowded(cx)),
            _ => None,
        };
        // Whoever was one or two behind a moment ago is probably just taking in the changes before this one.
        let stood = |e: &Hash| self.stood.iter().position(|(s, _)| s == e);
        let last = epoch.as_ref().and_then(stood).filter(|_| matches!(m, Msg::Commits(_)));
        let follows = |h: &Hello, p: &Peer| {
            let at = h.line.first().and_then(stood).filter(|i| last.is_some_and(|l| *i < l));
            at.is_some_and(|i| now - self.stood[i + 1].1 < 2000 + 3 * p.lag(now))
        };
        let list = self.list();
        let can = |d: &Hash, p: &Peer| {
            *d != by
                && Some(*d) != from
                && list.device(d).is_some()
                && (p.hello.as_ref().is_some_and(|h| h.line.first() == epoch.as_ref() || follows(h, p)) || comes(d))
        };
        let reached = |p: &Peer| from.is_some_and(|f| p.hello.as_ref().is_some_and(|h| reaches(h, &[f, by])));
        let all = self.peers.iter().filter(|(d, p)| can(d, p));
        let (has, to): (Vec<_>, Vec<_>) = all.partition(|(_, p)| reached(p));
        let (has, mut to): (Vec<Hash>, Vec<Hash>) =
            (has.into_iter().map(|(d, _)| *d).collect(), to.into_iter().map(|(d, _)| *d).collect());
        if let (Msg::Blip { bytes, .. }, Some(f), false) = (m, from, has.is_empty())
            && bytes.len() < LEFT_TO.1
        {
            self.left_to.push_back(LeftTo { to: has, by: [f, by], m: m.clone(), at: now });
            if self.left_to.len() > LEFT_TO.0 {
                self.left_to.pop_front();
            }
        }
        if let Some(e) = old {
            let turn = |to: &Hash, d: &Hash| Hash::of("warble help", &[&to.0, &d.0]);
            let have = self.peers.iter().filter(|(_, p)| p.hello.as_ref().is_some_and(|h| h.line.contains(&e)));
            let have: Vec<Hash> = have.map(|(d, _)| *d).collect();
            to.retain(|to| have.iter().all(|d| turn(to, &cx.me.device) < turn(to, d)));
            to.truncate(HANDS);
        }
        self.spread(now, m, &to);
        for d in to {
            // Links keep things in order, and what comes too early another way waits. So whatever comes next finds them in
            // the new epoch.
            let Some(p) = self.peers.get_mut(&d) else { continue };
            match (m, p.hello.as_mut()) {
                (Msg::Commits(c), Some(h)) => {
                    p.commits.extend(c.iter().map(|c| (c.to, (now, p.echoes.0 + 1))));
                    h.line.splice(0..0, c.iter().rev().map(|c| c.to));
                }
                (Msg::Notes(n), _) => p.notes.extend(n.iter().map(|n| (n.what.device, (n.what.time, now)))),
                _ => {}
            }
        }
    }

    /// Sends something to all of these. If it is large and they are many, a few get it at once and hand it on to the others,
    /// so that nobody has to send it hundreds of times.
    fn spread(&mut self, now: i64, m: &Msg, to: &[Hash]) {
        let all = pack(m).len() * to.len();
        let hands = if to.len() < MANY_MORE { HANDS / 2 } else { HANDS };
        if to.len() <= hands || all < if to.len() < MANY_MORE { HEAVY } else { LOAD } {
            to.iter().for_each(|d| self.send_one(*d, m));
            return;
        }
        // Those with quick answers, and among them others each time.
        let salt = Hash::of("warble spread", &[&pack(m)]);
        let turn = |d: &Hash| Hash::of("warble turn", &[&salt.0, &d.0]);
        let mut all: Vec<_> =
            to.iter().map(|d| (self.peers.get(d).map_or(0, |p| p.lag(now) / 100), turn(d), *d)).collect();
        all.sort_unstable();
        let passes = |d: &Hash| self.peers.get(d).is_some_and(|p| p.passes);
        let (can, others): (Vec<_>, Vec<_>) = all.into_iter().map(|(.., d)| d).partition(passes);
        let mut first: Vec<(Hash, Vec<Hash>)> = can.iter().take(hands).map(|d| (*d, vec![])).collect();
        for d in can.iter().skip(hands).chain(&others) {
            let linked =
                |by: &Hash| self.peers.get(by).and_then(|p| p.hello.as_ref()).is_some_and(|h| h.links.contains(d));
            match first.iter_mut().filter(|(by, _)| linked(by)).min_by_key(|(_, l)| l.len()) {
                Some((_, l)) => l.push(*d),
                None => self.send_one(*d, m),
            }
        }
        for (d, others) in first {
            if others.is_empty() {
                self.send_one(d, m);
                continue;
            }
            self.send(d, Msg::Pass { to: others.clone(), msg: Box::new(m.clone()) });
            if let Some(p) = self.peers.get_mut(&d) {
                p.hands.push((p.echoes.0 + 1, others, m.clone()));
            }
            self.ask_echo(now, d);
        }
    }

    /// Sends one device what is the same for several. An older version only takes a welcome that names it.
    fn send_one(&mut self, to: Hash, m: &Msg) {
        let passes = self.peers.get(&to).is_some_and(|p| p.passes);
        match m {
            Msg::Welcome { to: Hash::ZERO, line, bytes } if !passes => {
                self.send(to, Msg::Welcome { to, line: line.clone(), bytes: bytes.clone() });
            }
            m => self.send(to, m.clone()),
        }
    }

    /// Brings a welcome to those who have no link to this device, through as few of the others as reach them all. Only if
    /// nobody is known to reach them, it goes to everyone.
    fn send_far(&mut self, cx: Cx, welcome: &dyn Fn(Hash) -> Msg, mut to: Vec<Hash>) {
        let now = cx.tick;
        while !to.is_empty() {
            let reach = |p: &Peer| {
                let links = p.hello.iter().flat_map(|h| &h.links).collect::<HashSet<_>>();
                to.iter().filter(|d| links.contains(d)).copied().collect::<Vec<_>>()
            };
            let best = self
                .peers
                .iter()
                .map(|(d, p)| (p.passes, reach(p), Reverse(p.lag(now)), *d))
                .max_by_key(|(passes, reach, lag, d)| (!reach.is_empty() && *passes, reach.len(), *lag, *d));
            let Some((passes, through, _, by)) = best.filter(|(_, reach, ..)| !reach.is_empty()) else { break };
            to.retain(|d| !through.contains(d));
            if passes {
                self.send(by, Msg::Pass { to: through, msg: Box::new(welcome(Hash::ZERO)) });
            } else {
                through.iter().for_each(|d| self.send(by, welcome(*d)));
            }
        }
        to.iter().for_each(|d| self.hand_on(cx, &welcome(*d), *d, None));
    }

    /// Hands something on for whoever sent it, and takes it in.
    fn pass(&mut self, cx: Cx, from: Hash, mut to: Vec<Hash>, m: Msg) -> Result<()> {
        let may = match &m {
            Msg::Live { .. } | Msg::Commits(_) | Msg::Notes(_) | Msg::Changes(_) | Msg::Welcome { .. } => true,
            Msg::Tree(t) => matches!(t, Tree::Welcome { .. }),
            _ => false,
        };
        if !may {
            return Ok(());
        }
        to.sort_unstable();
        to.dedup();
        // Once, and nothing bigger than any of these gets.
        let b = pack(&m);
        if b.len() <= PASSED {
            to.retain(|d| !self.gives_at_door(d, &m));
        }
        if b.len() > PASSED || !self.mark(Hash::of("warble pass", &[&b, &pack(&to)])) {
            return self.on_msg(cx, from, m);
        }
        if matches!(m, Msg::Live { .. }) && self.is_in() {
            return self.pass_live(cx, from, to, m, cx.tick);
        }
        if self.may_pass(cx.tick, from, b.len()) {
            to.retain(|d| *d != from && *d != cx.me.device && self.list().device(d).is_some());
            if let Msg::Welcome { line, bytes, .. } = &m {
                // Whoever isn't linked here either gets it through someone else.
                let far: Vec<Hash> = to.iter().filter(|d| !self.peers.contains_key(d)).copied().collect();
                for d in far {
                    let m = Msg::Welcome { to: d, line: line.clone(), bytes: bytes.clone() };
                    self.hand_on(cx, &m, d, Some(from));
                }
            }
            to.retain(|d| self.is_here(d));
            self.spread(cx.tick, &m, &to);
        }
        self.on_msg(cx, from, m)
    }

    /// Hands on a message once it opened, so that nobody has junk spread by others.
    fn pass_live(&mut self, cx: Cx, from: Hash, mut to: Vec<Hash>, m: Msg, came: i64) -> Result<()> {
        let Msg::Live { epoch, .. } = &m else { return Ok(()) };
        if !self.line.contains(epoch) {
            self.keep_early_live(cx.tick, from, Msg::Pass { to, msg: Box::new(m) }, came);
        } else if self.take_live(cx, from, &m)? {
            to.retain(|d| *d != from && self.is_here(d));
            self.spread(cx.tick, &m, &to);
        }
        Ok(())
    }

    /// Whether something else that can't be checked here yet is still handed on for whoever sent it. A few changes of the
    /// keys in a row are, with everything that goes with them.
    fn may_pass(&mut self, now: i64, from: Hash, len: usize) -> bool {
        let each = FAIR + FAIR_EACH * self.list().devices().count();
        let (at, used) = self.passed_on.entry(from).or_insert((now, 0));
        let less = (now - *at).max(0) as usize * each / FAIR_TIME;
        (*at, *used) = (now, used.saturating_sub(less));
        let may = *used + len <= 4 * each;
        if may {
            *used += len;
        }
        may
    }

    /// Sends something meant for one device to it, or through everyone else if there is no link to it.
    fn hand_on(&mut self, cx: Cx, m: &Msg, to: Hash, from: Option<Hash>) {
        if self.gives_at_door(&to, m) {
            // It went there.
        } else if self.peers.contains_key(&to) {
            self.send(to, m.clone());
        } else if let Some(door) = self.door_of(cx.tick, &to).filter(|d| Some(*d) != from) {
            self.send(door, m.clone());
        } else if self.at_door.get(&to).is_none_or(|(_, at)| cx.tick - at >= AT_DOOR) {
            self.flood(cx, m, from, from.unwrap_or(Hash::ZERO));
        }
    }

    /// Lets someone at a door here have the keys, if this is what they wait for.
    fn gives_at_door(&mut self, to: &Hash, m: &Msg) -> bool {
        let Msg::Welcome { line, bytes, .. } = m else { return false };
        let Some(waits) = self.at_door.get_mut(to).map(|(w, _)| w).filter(|w| **w) else { return false };
        // One answer is all they need.
        *waits = false;
        self.event(Event::Keys(*to, Keys { line: line.clone(), bytes: bytes.clone() }));
        true
    }

    /// Whether someone who asked for the keys is at a door, here or at someone else's. Whoever brought the request would
    /// name them among their links otherwise.
    fn is_through_door(&self, now: i64, d: &Hash) -> bool {
        self.at_door.get(d).is_some_and(|(w, _)| *w) || self.packages.contains_key(d) && self.door_of(now, d).is_some()
    }

    /// Who has the door that someone is at.
    fn door_of(&self, now: i64, d: &Hash) -> Option<Hash> {
        // Later it is rather that they had a link and lost it.
        let by = self.came_from.get(d).filter(|(_, at)| now - at < AT_DOOR)?.0;
        let p = self.peers.get(&by).filter(|_| by != *d)?;
        p.hello.as_ref().is_some_and(|h| !h.links.contains(d)).then_some(by)
    }

    /// Notes something that went round. Gives back whether it is new.
    fn mark(&mut self, h: Hash) -> bool {
        if !self.seen.insert(h) {
            return false;
        }
        self.seen_order.push_back(h);
        if self.seen_order.len() > 5000
            && let Some(old) = self.seen_order.pop_front()
        {
            self.seen.remove(&old);
        }
        true
    }

    // ---- links ----

    /// Another device of this room proved itself on a link.
    pub fn link_up(&mut self, cx: Cx, device: Hash) {
        // Whatever was on its way over an old link is gone. It asks for the keys again if it needs them, and may not have
        // what goes with the old request any more, so an answer to that would be in vain and hold up the next one.
        self.on_its_way.remove(&device);
        // What it asked for at a door still counts, and it waits for the answer from there.
        if !self.is_through_door(cx.tick, &device) {
            self.packages.remove(&device);
        }
        // It may have a newer version of Warble now, so it gets one more chance.
        if let Some(all) = self.answers.get_mut(&device) {
            all.drain(..all.len().saturating_sub(ANSWERS - 1));
        }
        if let Some((_, until, times)) = &mut self.apart
            && cx.tick > *until - (APART << (*times).min(6)) + APART
        {
            *until = cx.tick;
        }
        if self.peers.is_empty() {
            self.online = cx.tick;
        }
        self.last_link = cx.tick;
        let p = Peer {
            former: false,
            newer: false,
            hello: None,
            clock: None,
            lacking: None,
            asked: HashMap::new(),
            vain: HashMap::new(),
            lacks: HashMap::new(),
            epoch: None,
            said: vec![],
            new: false,
            passes: false,
            trees: (false, false),
            got: None,
            without: None,
            told: vec![],
            had: vec![],
            summed: None,
            other: None,
            // Whoever connects again and again isn't always the first.
            compared: cx.tick,
            fine: None,
            anew: false,
            unheard: false,
            notes: HashMap::new(),
            noted: None,
            commits: HashMap::new(),
            packages: HashMap::new(),
            behind: None,
            late: false,
            asks: false,
            echo: None,
            echoes: (0, 0),
            again: false,
            changes: HashMap::new(),
            retry: None,
            named: vec![],
            reach: None,
            held: false,
            hands: vec![],
            lag: 0,
            heard: 0,
        };
        self.peers.insert(device, p);
        // It was away, and may have started anew. What was said meanwhile is no longer so.
        self.left_to.iter_mut().for_each(|l| l.to.retain(|d| *d != device));
        self.stir(cx.tick);
        self.greet(cx, device, true, true, false);
        self.hello_due.get_or_insert(cx.tick + 1000);
    }

    /// A device said that it doesn't know this room. If it gets it later, it has to be greeted once more.
    pub fn is_unknown_to(&mut self, device: &Hash) {
        if let Some(p) = self.peers.get_mut(device) {
            p.unheard = true;
        }
    }

    /// Someone was called as the device that this one was before, because they may not know of the new one.
    pub fn knows_former(&mut self, device: &Hash) {
        if let Some(p) = self.peers.get_mut(device) {
            p.former = true;
        }
    }

    pub fn link_down(&mut self, cx: Cx, device: &Hash) {
        self.loads.gone(device);
        if let Some(p) = self.peers.remove(device) {
            // They may not have handed this on any more. Whoever has it already notices.
            for (_, to, m) in p.hands {
                let here: Vec<Hash> = to.into_iter().filter(|d| self.is_here(d)).collect();
                self.spread(cx.tick, &m, &here);
            }
            // Whoever was asked for the keys may not answer any more.
            self.asks_in_vain(device);
            self.hello_due.get_or_insert(cx.tick + 1000);
            self.look_ahead();
        }
    }

    /// Whether a member's device is linked.
    fn is_here(&self, d: &Hash) -> bool {
        self.peers.contains_key(d) && self.list().device(d).is_some()
    }

    /// Whoever was asked for the keys won't answer, so someone else is asked as soon as they are here.
    fn asks_in_vain(&mut self, of: &Hash) {
        if let Some(w) = self.wishes.last_mut().filter(|w| w.of == *of) {
            w.gone = true;
        }
    }

    /// Tells everyone what is here. In a big room it waits for what mostly comes right after, like the new keys after
    /// someone has joined, and however much goes on there, it isn't told more often than [`EACH_HELLO`] allows.
    fn hello_soon(&mut self, cx: Cx) {
        if self.crowded(cx) {
            self.hello_due = Some(self.hello_due.unwrap_or(i64::MAX).min(cx.tick + GATHER_HELLO));
        } else {
            self.hello(cx, None);
        }
    }

    fn hello(&mut self, cx: Cx, to: Option<Hash>) {
        let to: Vec<Hash> = match to {
            Some(d) => vec![d],
            None => {
                self.told_all = cx.tick;
                self.peers.keys().copied().collect()
            }
        };
        for d in to {
            self.greet(cx, d, false, false, false);
        }
    }

    /// Says where this device is, `whole` or only what changed since the last time.
    fn greet(&mut self, cx: Cx, to: Hash, whole: bool, first: bool, asks: bool) {
        // They are greeted once it is certain what is here.
        if self.rests {
            return;
        }
        let belongs = self.list().device(&to).is_some() && self.is_member(cx.me);
        let is_in = self.is_in();
        let notes = if belongs { self.notes_hash() } else { Hash::ZERO };
        let outside = self.heads_outside(&to);
        let links: Vec<Hash> = if belongs { self.peers.keys().copied().collect() } else { vec![] };
        let Some(p) = self.peers.get_mut(&to) else { return };
        let anew = std::mem::take(&mut p.anew);
        let (whole, first) = (whole || anew, first || anew);
        let heads = match outside {
            // What goes on in the room is nothing to them, not even that something does.
            Some((heads, new)) if !whole && !first && !asks && !(new && p.named != heads) => return,
            Some((heads, _)) => heads,
            None => self.members.heads(),
        };
        p.named.clone_from(&heads);
        let mut line = if belongs && (is_in || self.lost) { self.line.clone() } else { vec![] };
        // The epochs that were in the last hello are known there.
        let known = line.iter().position(|e| p.said.contains(e)).filter(|i| {
            let (new, old) = (&line[*i..], p.said.iter().skip_while(|e| **e != line[*i]));
            !whole && (old.clone().eq(new) || line.len() == LINE && old.take(new.len()).eq(new))
        });
        p.said.clone_from(&line);
        let links = news(&mut p.told, links, whole || !p.new);
        let rest = known.map(|i| (line[i], !is_in));
        line.truncate(known.unwrap_or(line.len()));
        let (line, was) = if is_in { (line, vec![]) } else { (vec![], line) };
        // An answer tells what has got there, and how far away they are. In a big room that is only asked if it matters.
        let waits = |p: &Peer| {
            let asked = p.echoes.0;
            p.heard == 0
                || p.commits.values().any(|(_, after)| *after > asked)
                || p.changes.values().any(|s| s.after > asked)
                || p.hands.iter().any(|(after, ..)| *after > asked)
        };
        let ask = whole || first || asks || !self.crowded(cx) || self.peers.get(&to).is_some_and(waits);
        self.send(to, Msg::Hello(Hello { heads, line, was, links, rest, notes, first, asks, time: cx.now }));
        if ask {
            self.ask_echo(cx.tick, to);
        }
    }

    /// Finds out how long things take between here and a peer.
    fn ask_echo(&mut self, now: i64, of: Hash) {
        let Some(p) = self.peers.get_mut(&of) else { return };
        p.again = p.echo.is_some();
        if !p.again {
            p.echo = Some(now);
            p.echoes.0 += 1;
            self.send(of, Msg::Echo(false));
        }
    }

    /// Sends changes, except what is on its way there already. Someone who goes on lacking the same ones can't take them
    /// in, for whatever reason, so they get them again after longer and longer pauses only.
    fn send_changes(&mut self, cx: Cx, to: Hash, mut list: Vec<SignedChange>) {
        let Some(p) = self.peers.get_mut(&to) else { return };
        let (next, answered) = (p.echoes.0 + 1, p.echoes.1);
        // What builds on one that has to wait is of no use without it.
        let waits = |c: &SignedChange| p.changes.get(&c.id()).filter(|s| s.after <= answered && cx.tick < s.again);
        if let Some((i, at)) = list.iter().enumerate().find_map(|(i, c)| Some((i, waits(c)?.again))) {
            p.retry = Some(p.retry.map_or(at, |t| t.min(at)));
            list.truncate(i);
        }
        let all = list.len();
        list.retain(|c| {
            let s = p.changes.entry(c.id()).or_default();
            let new = s.times == 0 || s.after <= answered;
            if new {
                s.went(next, cx.tick);
            }
            new
        });
        p.held |= list.len() < all;
        // Whoever is taken out may be listening right now, and until the others know of it, they go on talking to them.
        if list.iter().any(|c| c.change.act.takes_out()) {
            // It counts only together with what comes before it, and that may still be on its way.
            let before = self.members.before(&list.iter().map(SignedChange::id).collect::<Vec<_>>());
            let sent = p.changes.iter().filter(|(id, s)| s.after > answered && before.contains(*id));
            let on_its_way: Vec<Hash> = sent.map(|(id, _)| *id).collect();
            // For someone new, that may be all there is.
            let mut size = 0;
            if on_its_way.iter().filter_map(|id| self.members.size_of(id)).all(|s| {
                size += s;
                size <= AHEAD_OF_ALL
            }) {
                self.out.push(Out::Ahead(to, Msg::Changes(self.members.in_order(&on_its_way).into())));
            }
        }
        if !list.is_empty() {
            self.send(to, Msg::Changes(list.into()));
            self.ask_echo(cx.tick, to);
        }
    }

    /// Sends a peer what they lack, as far as their heads tell. Gives back whether they lack anything.
    fn fill_in(&mut self, cx: Cx, to: Hash, all: bool) -> bool {
        let Some(h) = self.peers.get(&to).and_then(|p| p.hello.as_ref()) else { return false };
        let missing = self.members.pieces_for(&to, &self.latest_of(&to), 50);
        if missing.is_empty() {
            return false;
        }
        // Whoever lacks a lot asks for it, since everyone they meet would send it.
        let much = self.crowded(cx) && (self.arrives(cx) || missing.iter().map(Vec::len).sum::<usize>() > FEW);
        let asks = self.peers.get(&to).and_then(|p| p.hello.as_ref()).is_some_and(|h| h.asks);
        let heads = self.members.heads();
        // A newcomer has more urgent things to send, and hears too late who else is telling the others about them.
        if !self.is_in() && !asks && self.crowded(cx) && self.arrives(cx) {
            let then = self.has_met();
            if let Some(p) = self.peers.get_mut(&to) {
                p.retry = Some(then);
            }
            return true;
        }
        if self.list().device(&to).is_some() && (much && !asks || !self.helps(cx, &to, |h| h.heads == heads)) {
            return true;
        }
        // Whoever is linked to the one who brought it gets it from there.
        let soon = 2000 + 3 * self.slowest(cx);
        self.brought.retain(|_, (_, at)| cx.tick - *at < soon);
        let elsewhere: HashSet<Hash> =
            self.brought.iter().filter(|(_, (by, _))| *by == to || h.links.contains(by)).map(|(c, _)| *c).collect();
        for mut part in missing {
            // What builds on something else can't be taken in without it.
            if !all && part.iter().any(|c| elsewhere.contains(&c.id())) {
                part.truncate(part.iter().position(|c| elsewhere.contains(&c.id())).unwrap_or(0));
                self.send_changes(cx, to, part);
                break;
            }
            self.send_changes(cx, to, part);
        }
        true
    }

    /// The latest changes that someone hears of who isn't in the room: what they may know, and what they said they have.
    /// It also tells whether they hear of it when these change. `None` for everyone else, who hears of all.
    fn heads_outside(&mut self, to: &Hash) -> Option<(Vec<Hash>, bool)> {
        if self.list().device(to).is_some() {
            return None;
        }
        let now = self.members.heads();
        // It takes a while to work out, and doesn't change without a change.
        let known = self.peers.get_mut(to).and_then(|p| p.reach.take()).filter(|(at, _)| *at == now);
        let reach = known.map_or_else(|| self.members.reach(to), |(_, r)| r);
        let heads = match &reach {
            Reach::All => None,
            Reach::Until(set) => Some((self.members.tops(set, &self.latest_of(to)), true)),
            // Perhaps they have just come in, and nobody has said so here yet. Then they know these.
            Reach::Nothing => Some((now.clone(), false)),
        };
        if let Some(p) = self.peers.get_mut(to) {
            p.reach = Some((now, reach));
        }
        heads
    }

    /// Asks those for changes who have some that this device doesn't, and that didn't come in time.
    fn ask_for_changes(&mut self, cx: Cx) {
        let mut due: Vec<Hash> =
            self.peers.iter().filter(|(_, p)| p.lacking.is_some_and(|t| t <= cx.tick)).map(|(d, _)| *d).collect();
        let more = |p: &Peer| p.hello.as_ref().is_some_and(|h| h.heads.iter().any(|x| !self.members.has(x)));
        let (more, none): (Vec<_>, Vec<_>) = due.drain(..).partition(|d| more(&self.peers[d]));
        for d in none {
            self.peers.get_mut(&d).expect("they are here").lacking = None;
        }
        if self.filling.is_none_or(|(_, t)| t <= cx.tick) {
            // All of them would send the same. What most of them have is likely to be all there is.
            let heads = |d: &Hash| self.peers[d].hello.as_ref().map(|h| &h.heads);
            let mut have: HashMap<_, usize> = HashMap::new();
            more.iter().for_each(|d| *have.entry(heads(d)).or_default() += 1);
            let best = more.iter().max_by_key(|d| (have[&heads(d)], std::cmp::Reverse(self.peers[*d].lag(cx.tick))));
            if let Some(d) = best.copied() {
                let p = self.peers.get_mut(&d).expect("they are here");
                p.lacking = None;
                self.filling = Some((d, cx.tick + FILLS + 3 * p.lag(cx.tick)));
                self.greet(cx, d, false, false, true);
            }
        }
    }

    /// The latest changes that a device has, as far as they are known here. What it had once, it still has.
    fn latest_of(&self, of: &Hash) -> Vec<Hash> {
        let Some(p) = self.peers.get(of) else { return vec![] };
        let said = p.hello.iter().flat_map(|h| &h.heads).filter(|x| self.members.has(x));
        said.chain(&p.had).copied().collect()
    }

    /// Whether so many are here that everyone would send the same to whoever lacks something.
    fn crowded(&self, cx: Cx) -> bool {
        self.peers.len() >= MANY_MORE || self.arrives(cx) && self.list().devices().count() >= MANY_MORE
    }

    /// When this device has met most of those who are online, if it goes on as it did.
    fn has_met(&self) -> i64 {
        let all = ARRIVE_ALL + ARRIVE_EACH * self.list().devices().count() as i64;
        (self.online + ARRIVES).max((self.last_link + ARRIVES / 2).min(self.online + all))
    }

    /// The same, but those who want to be let in don't wait for all of them.
    fn settles(&self) -> i64 {
        self.has_met().min(self.online + ARRIVE_ALL)
    }

    /// Whether others let someone in without this device, so that it probably isn't in the newest epoch.
    fn missed_someone(&self) -> bool {
        let inside: HashSet<Hash> = self.group.iter().flat_map(|g| g.members()).map(|(_, d)| *d).collect();
        self.list().devices().any(|(d, _)| !inside.contains(d) && !self.packages.contains_key(d))
    }

    /// Whether this device has just come online, so that many of the others may still follow.
    fn arrives(&self, cx: Cx) -> bool {
        cx.tick < self.has_met()
    }

    /// How long things take with the slowest of the devices in this room that are linked.
    fn slowest(&self, cx: Cx) -> i64 {
        let known: HashSet<&Hash> = self.list().devices().map(|(d, _)| d).collect();
        self.peers.iter().filter(|(d, _)| known.contains(d)).map(|(_, p)| p.lag(cx.tick)).max().unwrap_or(0)
    }

    /// Puts back what a hello left out because it was in the one before. It says nothing if that one never came.
    fn whole(&self, from: &Hash, mut h: Hello) -> Option<Hello> {
        if let Some((e, lost)) = h.rest.take() {
            let old = self.peers.get(from)?.hello.as_ref()?;
            let old = if old.line.is_empty() { &old.was } else { &old.line };
            let at = old.iter().position(|o| *o == e)?;
            let to = if lost { &mut h.was } else { &mut h.line };
            to.extend_from_slice(&old[at..]);
        }
        if h.links.first() == Some(&CHANGED) {
            let mut links: HashSet<Hash> = self.peers.get(from)?.hello.as_ref()?.links.iter().copied().collect();
            for d in h.links.drain(..).skip(1) {
                if !links.remove(&d) {
                    links.insert(d);
                }
            }
            if links.len() > LINKS {
                return None;
            }
            h.links.extend(links);
        } else if h.links.first() == Some(&ALL) {
            h.links.retain(|d| *d != ALL && *d != PASSES);
        }
        h.line.truncate(LINE);
        h.was.truncate(LINE);
        Some(h)
    }

    fn notes_hash(&self) -> Hash {
        let mut all: Vec<(&Hash, i64)> = self.notes.iter().map(|(d, n)| (d, n.what.time)).collect();
        all.sort();
        Hash::of("warble notes", &[&pack(&all)])
    }

    /// The last message of each device that is here, and of each other way that its chain went.
    fn tops(&self) -> Vec<(Hash, u64, Hash)> {
        let chains = self.chains.iter().filter_map(|(d, c)| Some((*d, c.end()?, c.top?)));
        chains.chain(self.ways.iter().filter(|w| w.whole).map(|w| (w.device, w.place, w.top))).collect()
    }

    /// A hash of the last messages of everyone.
    fn sum(&self, tops: &[(Hash, u64, Hash)]) -> Hash {
        // The two parts of a split room may have taken different things for the last ones of someone who was removed, and
        // stay with that. Nobody gets more of those, so it is enough that both have all up to where the chain ends.
        // Whoever was let back in goes on from there, so theirs count as they are.
        let list = self.list();
        let ended = |(d, place, top): &(Hash, u64, Hash)| match list.last.get(d) {
            Some((end, _)) if *place + 1 >= *end && list.device(d).is_none() => (*d, *end, Hash::ZERO),
            _ => (*d, *place, *top),
        };
        let mut all: Vec<_> = tops.iter().map(ended).collect();
        all.sort_unstable();
        all.dedup();
        Hash::of("warble tops", &[&pack(&all)])
    }

    /// Tells one peer or all of them which messages are here. In a big room that is only a hash of the last ones, since
    /// nearly always everyone has the same, and whoever doesn't asks.
    fn have(&mut self, to: Option<Hash>) -> Result<()> {
        if !self.may_send() {
            return Ok(());
        }
        let list = self.list().clone();
        let tops = self.tops();
        let sum = self.sum(&tops);
        let mine = self.epoch();
        // They were told already, and nothing is different since, neither here nor there.
        if let Some(p) = to.and_then(|d| self.peers.get_mut(&d)) {
            let now = (mine.unwrap_or(Hash::ZERO), sum, p.hello.as_ref().map(|h| h.heads.clone()).unwrap_or_default());
            if p.new && p.summed.as_ref() == Some(&now) {
                return Ok(());
            }
            p.summed = Some(now);
        }
        let big = tops.len() > BIG;
        let (sum, all) = (History::Sum(sum), History::Have { tops, holes: vec![] });
        let to: Vec<Hash> = match to {
            Some(d) => vec![d],
            None => self
                .peers
                .iter()
                .filter(|(_, p)| p.hello.as_ref().is_some_and(|h| h.line.first() == mine.as_ref()))
                .map(|(d, _)| *d)
                .collect(),
        };
        for d in to {
            if list.device(&d).is_some() {
                let short = big && self.peers.get(&d).is_some_and(|p| p.new);
                self.send_history(d, if short { &sum } else { &all })?;
            }
        }
        Ok(())
    }

    /// Tells those who didn't get what was written here last that there is something.
    fn make_sure(&mut self, cx: Cx) -> Result<()> {
        let Some((place, _)) = self.unsure.filter(|(_, at)| *at <= cx.tick) else { return Ok(()) };
        self.unsure = None;
        for d in self.peers.keys().copied().collect::<Vec<_>>() {
            if self.has_these_keys(&d)
                && let Some(p) = self.peers.get_mut(&d).filter(|p| p.got < Some(place))
            {
                p.summed = None;
                self.have(Some(d))?;
            }
        }
        Ok(())
    }

    /// Asks someone who has other messages which ones. One after the other, because most of them have the same.
    fn compare(&mut self, cx: Cx) -> Result<()> {
        if self.comparing.is_some_and(|t| t > cx.tick) || !self.may_send() {
            return Ok(());
        }
        self.comparing = None;
        let here = self.peers.iter().filter(|(_, p)| p.other.is_some());
        // Whoever says something new all the time and never answers doesn't keep the others from being asked.
        let turn = |(d, p): &(&Hash, &Peer)| (p.compared, p.lag(cx.tick), **d);
        let Some(d) = here.min_by_key(turn).map(|(d, _)| *d) else { return Ok(()) };
        let mine = self.sum(&self.tops());
        let p = self.peers.get_mut(&d).expect("they are here");
        let other = p.other.take();
        if other == Some(mine) {
            return self.compare(cx);
        }
        let mine = if other == Some(ANY) { ANY } else { mine };
        p.compared = cx.tick;
        self.comparing = Some(cx.tick + 1000 + 3 * p.lag(cx.tick));
        self.send_history(d, &History::Which(mine))
    }

    fn send_history(&mut self, to: Hash, h: &History) -> Result<()> {
        let (Some(k), Some(epoch)) = (self.secret("warble history"), self.epoch()) else { return Ok(()) };
        let bytes = seal::seal(&k, &to.0, &pack(h));
        self.send(to, Msg::History { epoch, bytes });
        Ok(())
    }

    /// Takes what another device sent over a link that it proved itself on.
    pub fn receive(&mut self, cx: Cx, from: Hash, mut m: Msg) -> Result<()> {
        if !self.peers.contains_key(&from) {
            return Ok(());
        }
        if let Msg::Echo(answer) = m {
            if !answer {
                self.send(from, Msg::Echo(true));
            } else if let Some(p) = self.peers.get_mut(&from)
                && let Some(t) = p.echo.take()
            {
                (p.lag, p.heard) = (cx.tick - t, cx.tick);
                p.echoes.1 += 1;
                // As long as some are still on their way, they would be held again.
                let last = p.echoes.1;
                let held = p.held && p.changes.values().all(|s| s.after <= last);
                p.held &= !held;
                p.hands.retain(|(after, ..)| *after > last);
                let again = p.again;
                let known = |h: &Hello| h.asks || h.heads.iter().all(|x| self.members.has(x));
                if held && !self.rests && p.hello.as_ref().is_some_and(known) {
                    self.fill_in(cx, from, true);
                }
                if again {
                    self.ask_echo(cx.tick, from);
                }
            }
            return Ok(());
        }
        if let Msg::Hello(h) = m {
            if h.first
                && let Some(p) = self.peers.get_mut(&from).filter(|p| p.hello.is_some() || p.unheard)
            {
                p.unheard = false;
                // Nothing that was on its way got there.
                p.notes.clear();
                p.noted = None;
                p.commits.clear();
                p.without = None;
                p.packages.clear();
                p.changes.clear();
                (p.held, p.retry) = (false, None);
                (p.summed, p.other, p.fine) = (None, None, None);
                // That goes for a question, too. Waiting for the answer would only make them look slow.
                (p.echo, p.again, p.echoes.1) = (None, false, p.echoes.0);
                self.on_its_way.remove(&from);
                self.asks_in_vain(&from);
                self.greet(cx, from, true, false, false);
            }
            if let Some(p) = self.peers.get_mut(&from) {
                p.new = matches!(h.links.first(), Some(&CHANGED | &ALL));
                p.passes = p.new && (p.passes || h.links.get(1) == Some(&PASSES));
            }
            let Some(h) = self.whole(&from, h) else {
                self.greet(cx, from, true, true, false);
                return Ok(());
            };
            m = Msg::Hello(h);
        }
        if self.rests {
            // Whatever comes now is asked for again later. Only this is said once.
            if let (Msg::Hello(h), Some(p)) = (m, self.peers.get_mut(&from)) {
                p.hello = Some(h);
            }
            return Ok(());
        }
        self.awake(|r| r.on_msg(cx, from, m))
    }

    fn on_msg(&mut self, cx: Cx, from: Hash, m: Msg) -> Result<()> {
        if let Msg::Hello(h) = m {
            self.on_hello(cx, from, h)?;
            self.look_ahead();
            return Ok(());
        }
        if matches!(&m, Msg::Changes(c) if c.cut)
            && let Some(p) = self.peers.get_mut(&from)
        {
            p.newer = true;
            self.look_ahead();
        }
        // A newcomer says so before the change that let them in is here.
        if let Msg::Tree(Tree::Can) = m {
            if let Some(p) = self.peers.get_mut(&from) {
                p.trees.0 = true;
            }
            self.tell_tree(from);
            return Ok(());
        }
        // Whoever isn't on the list may be once the changes that wait are in.
        let busy = self.worked.1 > cx.tick || !self.waiting.is_empty();
        if busy && (matches!(m, Msg::Changes(_)) || self.list().device(&from).is_none()) {
            self.keep_waiting(cx, from, m);
            return Ok(());
        }
        self.go_through(cx, from, m)
    }

    fn go_through(&mut self, cx: Cx, from: Hash, m: Msg) -> Result<()> {
        if let Msg::Changes(Changes { list: mut c, .. }) = m {
            // Nobody else sends that many at once. Any of them may be in vain, and that only shows afterwards.
            let more = c.split_off(c.len().min(TOGETHER));
            self.bring(cx, c, Some(from))?;
            if !more.is_empty() {
                self.keep_waiting(cx, from, Msg::Changes(more.into()));
            }
            return Ok(());
        }
        // Whoever isn't on the list gets no further than this, and nothing they send is read.
        if self.list().device(&from).is_none() {
            return Ok(());
        }
        match m {
            Msg::Hello(_) | Msg::Changes(_) | Msg::Echo(_) => {}
            Msg::Pass { to, msg } => self.pass(cx, from, to, *msg)?,
            Msg::Commits(list) => {
                if list.is_empty()
                    && let Some(p) = self.peers.get_mut(&from)
                {
                    // They don't have all that this device missed, so it isn't worth waiting for.
                    p.behind = Some(0);
                    self.asking = None;
                    self.without += 1;
                }
                for c in list {
                    // Whoever sends it has gone there already.
                    if let Some(h) = self.peers.get_mut(&from).and_then(|p| p.hello.as_mut())
                        && h.line.first() == Some(&c.from)
                    {
                        h.line.insert(0, c.to);
                    }
                    self.on_commit(cx, from, c)?;
                }
            }
            Msg::Notes(notes) => self.on_notes(cx, from, notes)?,
            Msg::Noted(theirs) => self.on_noted(cx, from, &theirs),
            Msg::Package(p) => self.on_package(cx, from, *p),
            Msg::Welcome { to, line, bytes } => {
                if to == cx.me.device || to == Hash::ZERO {
                    self.on_welcome(cx, line, bytes, None)?;
                } else {
                    let m = Msg::Welcome { to, line, bytes };
                    if self.mark(Hash::of("warble flood", &[&pack(&m)])) {
                        self.hand_on(cx, &m, to, Some(from));
                    }
                }
            }
            Msg::Tree(t) => self.on_tree(cx, from, t)?,
            Msg::Live { epoch, by, bytes } => {
                let m = Msg::Live { epoch, by, bytes };
                if self.mark(Hash::of("warble flood", &[&pack(&m)])) {
                    if self.is_in() && !self.line.contains(&epoch) {
                        // The change of the keys before it takes another way.
                        self.keep_early_live(cx.tick, from, m, cx.tick);
                    } else {
                        self.take_live(cx, from, &m)?;
                    }
                }
            }
            Msg::Blip { .. } => {
                if self.mark(Hash::of("warble flood", &[&pack(&m)])) {
                    self.on_blip(cx, from, m);
                }
            }
            Msg::History { epoch, bytes } => {
                if Some(epoch) != self.epoch() {
                    return Ok(());
                }
                let Some(k) = self.secret("warble history") else { return Ok(()) };
                let Ok(h) = seal::open(&k, &cx.me.device.0, &bytes).and_then(|b| unpack_open(&b)) else {
                    return Ok(());
                };
                self.on_history(cx, from, h)?;
            }
            Msg::Got { device, place } => {
                if device == cx.me.device {
                    if let Some(p) = self.peers.get_mut(&from) {
                        p.got = p.got.max(Some(place));
                    }
                    self.reached(cx, from, place)?;
                }
            }
        }
        Ok(())
    }

    /// Someone said something that isn't saved. While the keys change, not everyone has the same ones, and nobody says it
    /// again before long. So it also counts with the keys before, and waits for those that are still on their way.
    fn on_blip(&mut self, cx: Cx, from: Hash, m: Msg) {
        let Msg::Blip { epoch, by, bytes } = &m else { return };
        self.note_keys(cx.tick);
        let Some(l) = self.lately.iter().find(|l| l.epoch == *epoch) else {
            if !self.line.contains(epoch) {
                self.unopened.push_back((from, m, cx.tick));
                if self.unopened.len() > UNOPENED {
                    self.unopened.pop_front();
                }
            }
            return;
        };
        if let Some(key) = &l.blips
            && let Ok(b) = seal::open(key, &by.0, bytes)
            && self.list().device(by).is_some()
        {
            let by = *by;
            self.event(Event::Signal { from: by, bytes: b, signed: false });
            self.flood(cx, &m, Some(from), by);
        }
    }

    /// Remembers what signals and voices are sealed with right now. When someone is taken out, the keys that they had don't
    /// count any more. Only for voices between two they do for a while, because those take a secret of the two as well,
    /// and nobody should miss a word until everyone has the new ones.
    fn note_keys(&mut self, now: i64) {
        self.lately.retain(|l| l.until.is_none_or(|t| t > now));
        let Some(epoch) = self.epoch().filter(|e| self.lately.front().is_none_or(|l| l.epoch != *e)) else { return };
        let (blips, voices) = (self.secret("warble blip"), self.secret(warble_crypto::media::BETWEEN));
        let (Some(blips), Some(voices), Some(g)) = (blips, voices, &self.group) else { return };
        let inside: HashSet<Hash> = g.members().iter().map(|(_, d)| *d).collect();
        self.lately.retain(|l| l.epoch != epoch);
        for l in self.lately.iter_mut().filter(|l| !l.inside.is_subset(&inside)) {
            l.blips = None;
            l.until.get_or_insert(now + OLD_VOICES);
        }
        self.lately.push_front(Lately { epoch, blips: Some(blips), voices, inside, until: None });
        self.lately.truncate(LATELY);
    }

    /// What voices between two devices of this room can be sealed with, besides a secret of the two: one for each of the
    /// last epochs. Someone who was taken out just now may still know some of them.
    pub fn voices(&mut self, cx: Cx) -> Vec<(Hash, zeroize::Zeroizing<[u8; 32]>)> {
        self.note_keys(cx.tick);
        self.lately.iter().map(|l| (l.epoch, l.voices.clone())).collect()
    }

    /// The last of these epochs that another device is known to have, too.
    pub fn shares(&self, device: &Hash) -> Option<Hash> {
        let theirs = self.peers.get(device).and_then(|p| p.epoch);
        let mut all = self.lately.iter().filter(|l| l.inside.contains(device)).map(|l| l.epoch);
        match theirs {
            Some(e) if self.line.contains(&e) => all.find(|l| *l == e),
            // They have gone on already, and still know the ones before.
            _ => all.next(),
        }
    }

    /// Someone else has this device's messages up to here.
    fn reached(&mut self, cx: Cx, by: Hash, place: u64) -> Result<()> {
        let person = self.person_of(&by);
        if person == Some(cx.me.id) || self.near.contains(&by) {
            return Ok(());
        }
        let place = place.min(i64::MAX as u64);
        let done = cx.store.set_reached(self.n, &cx.me.device, place)?;
        if !done.is_empty() {
            self.event(Event::Reached(done));
        }
        Ok(())
    }

    // ---- step 1: the member list ----

    fn on_hello(&mut self, cx: Cx, from: Hash, h: Hello) -> Result<()> {
        let all = h.first || h.asks;
        let knows_more = h.heads.iter().any(|x| !self.members.has(x));
        let (big, arrives) = (self.crowded(cx), self.arrives(cx));
        let Some(p) = self.peers.get_mut(&from) else { return Ok(()) };
        // The quickest one was the closest, unless their clock was set to another time since.
        let clock = h.time.saturating_sub(cx.tick);
        p.clock = Some(p.clock.filter(|c| clock < *c && c.abs_diff(clock) < CLOCK_SET as u64).unwrap_or(clock));
        p.asks = all;
        // What they have and this device doesn't is on its way from whoever brought it. If it doesn't come, this device
        // asks for it, once.
        if !knows_more {
            p.lacking = None;
        } else {
            // In a big room they say nothing if it is much, as after a night.
            let long = if arrives || h.first && big { 300 } else { 2000 };
            let soon = cx.tick + long + 3 * p.lag(cx.tick);
            if h.first {
                p.lacking = Some(soon);
            } else if p.hello.as_ref().is_none_or(|old| old.heads != h.heads) {
                // Someone who changes something all the time doesn't put this off.
                p.lacking.get_or_insert(soon);
            }
        }
        let came = h.line.first().filter(|e| p.epoch != Some(**e)).copied();
        p.epoch = h.line.first().copied();
        if came.is_some() {
            // What was said about the messages before they had these keys they couldn't read.
            p.summed = None;
        }
        // They said this before they had the commits that are still on their way.
        let mut h = h;
        while let Some(i) = h.line.first().and_then(|e| self.line.iter().position(|x| x == e)).filter(|i| *i > 0)
            && p.commits.get(&self.line[i - 1]).is_some_and(|(at, after)| {
                // Others may be handing them on.
                *after > p.echoes.1 || big && cx.tick - *at < 1000 + 3 * p.lag(cx.tick)
            })
        {
            h.line.insert(0, self.line[i - 1]);
        }
        let without = h.line.is_empty();
        // What someone has whose latest changes are unknown here can't be told from them, and it would be everything that
        // is sent. In a big room that is a lot, and it comes from everyone whom a newcomer meets before their own join has
        // got around. So this waits for those changes, or until they ask.
        let unclear = knows_more && !h.asks;
        let had: Vec<Hash> = h.heads.iter().filter(|x| self.members.has(x)).copied().collect();
        // Whoever starts anew may have gone back to an older copy.
        if h.first || !had.is_empty() {
            p.had = had;
        }
        // Nobody asks for a signal again. If a link that was to bring one is gone, it comes from here.
        let mut missed = vec![];
        self.left_to.retain(|l| cx.tick - l.at < WAITS);
        // When someone goes away, everyone hears that of everyone. A few are enough to pass on what was said last.
        let turn = |d: &Hash| Hash::of("warble left", &[&from.0, &d.0]);
        let mine = turn(&cx.me.device);
        let before = h.links.iter().filter(|d| turn(d) < mine).count();
        let passes = before < PASS_LEFT;
        for l in self.left_to.iter_mut().filter(|l| passes && !reaches(&h, &l.by)) {
            missed.extend(l.to.extract_if(.., |d| *d == from).map(|_| l.m.clone()));
        }
        p.hello = Some(h);
        if self.is_here(&from) {
            missed.into_iter().for_each(|m| self.send(from, m));
        }
        if without {
            self.asks_in_vain(&from);
        }
        if came.is_some() {
            self.on_its_way.remove(&from);
        }
        if came.is_some() && came == self.epoch() {
            self.event(Event::Beside(from));
        }
        let lacks = !unclear && self.fill_in(cx, from, all);
        if !lacks && !knows_more { self.on_agreed(cx, from) } else { Ok(()) }
    }

    /// Takes in what one other device brought, or several. If working out the list was a lot of work a few times in a row,
    /// the next changes wait, and are then taken in together.
    fn bring(&mut self, cx: Cx, list: Vec<SignedChange>, from: Option<Hash>) -> Result<()> {
        let before = self.members.work();
        // What someone brings who isn't on the list is tried out first.
        let (may, tried) = from.map_or((true, 0), |d| self.members.try_out(&d, &list));
        if may {
            let new = |c: &&SignedChange| Some(c.change.by) == from && !self.members.has(&c.id());
            let adds = |c: &SignedChange| match &c.change.act {
                Act::Device(card) => Some((**card).clone()),
                _ => None,
            };
            let cards = list.iter().filter(new).filter_map(adds).collect();
            self.take_changes(cx, list, from)?;
            if let Some(d) = from {
                self.let_go_on(cx, &d, cards)?;
            }
        }
        let took = (self.members.work() - before + tried) / PER_MS;
        // While nothing waited for some time, it starts over.
        let times = if cx.tick - self.worked.1 > LONGEST_REST as i64 { 0 } else { self.worked.0 };
        if took >= A_LOT {
            let rest = if times >= IN_A_ROW { (REST_AFTER * took).min(LONGEST_REST) as i64 } else { 0 };
            self.worked = (times.saturating_add(1), cx.tick + rest);
        }
        Ok(())
    }

    /// If a thief later says with an old date that this person had left before, it counts which of the two more of the others
    /// built on. So that there are some also where nobody does anything, a few of them do right away. They only do for a
    /// reset, because nobody can make one up without the recovery code.
    fn note_resets(&mut self, cx: Cx, new: &[SignedChange]) {
        let resets = new.iter().filter(|c| matches!(c.change.act, Act::Reset { .. })).map(SignedChange::id);
        let before = self.resets.len();
        self.resets.extend(resets);
        if self.resets.len() > before {
            self.look_at_resets = cx.tick + self.turn_to_confirm(cx);
        }
    }

    /// Those who are here take turns, the ones with more say first, and each person only with one device.
    fn turn_to_confirm(&self, cx: Cx) -> i64 {
        let list = self.list();
        let rank = |d: &Hash| {
            let m = list.members.get(list.owner_of(d)?).filter(|m| m.bot.is_none())?;
            Some((std::cmp::Reverse(m.role), m.person.id(), *d))
        };
        let me = rank(&cx.me.device);
        let ahead = self.peers.iter().filter(|(d, p)| p.hello.is_some() && rank(d).is_some_and(|r| Some(r) < me));
        (ahead.count() as i64 + 1) * (WITNESS_TURN + 3 * self.slowest(cx).min(OUT_LAG / 3))
    }

    fn confirm_resets(&mut self, cx: Cx) -> Result<()> {
        let resets = std::mem::take(&mut self.resets);
        let me =
            self.list().members.get(&cx.me.id).filter(|m| m.bot.is_none() && m.devices.contains_key(&cx.me.device));
        if me.is_none() || self.has_moved() {
            return Ok(());
        }
        let lacks = |h: &Hash| {
            let Some(Act::Reset { reset, .. }) = self.members.get(h).map(|c| &c.change.act) else { return false };
            let about = [reset.old, reset.new.id()];
            let bot = |p: &Hash| self.list().members.get(p).is_some_and(|m| m.bot.is_some());
            let mut who = self.members.built_on(h);
            who.retain(|p| !about.contains(p) && !bot(p));
            !about.contains(&cx.me.id) && !who.contains(&cx.me.id) && who.len() < WITNESSES
        };
        if resets.iter().any(lacks) {
            // It says nothing new, only that this person knows of everything up to here.
            match self.change(cx, Act::Formats(FORMATS.to_vec())) {
                Ok(_) | Err(RoomError::NotAllowed(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Keeps something for when the list is worked out again. What is too much is dropped, and asked for again later.
    fn keep_waiting(&mut self, cx: Cx, from: Hash, m: Msg) {
        let theirs = self.waiting.iter().filter(|(d, _)| *d == from);
        let full = match &m {
            Msg::Changes(c) => {
                let many = |m: &Msg| if let Msg::Changes(c) = m { c.list.len() } else { 0 };
                theirs.map(|(_, m)| many(m)).sum::<usize>() + c.list.len() > WAITING
            }
            Msg::Package(_) => false,
            // Nothing else of someone who isn't on the list counts.
            _ => return,
        };
        let size = |m: &Msg| pack(m).len();
        let most = if self.list().device(&from).is_some() { WAITING_BYTES } else { STRANGERS_BYTES };
        let theirs = self.waiting.iter().filter(|(d, _)| *d == from);
        if !full && theirs.map(|(_, m)| size(m)).sum::<usize>() + size(&m) <= most {
            self.waiting.push((from, m));
        } else if let Some(p) = self.peers.get_mut(&from) {
            p.lacking.get_or_insert(cx.tick + 2000 + 3 * p.lag(cx.tick));
        }
    }

    /// Goes on with what waited: some changes of each device, and what else there is to do once they are in.
    fn go_through_waiting(&mut self, cx: Cx) -> Result<()> {
        let (mut all, mut from, mut others) = (vec![], HashMap::new(), vec![]);
        for (d, m) in std::mem::take(&mut self.waiting) {
            match m {
                Msg::Changes(Changes { list: mut c, .. }) if self.list().device(&d).is_some() => {
                    let taken = from.entry(d).or_insert(0);
                    let later = c.split_off(c.len().min(IN_TURN - *taken));
                    *taken += c.len();
                    all.extend(c);
                    if !later.is_empty() {
                        self.waiting.push((d, Msg::Changes(later.into())));
                    }
                }
                m => others.push((d, m)),
            }
        }
        if !all.is_empty() {
            // If it came from several, everyone else lacks some of it.
            let one = from.keys().next().copied().filter(|_| from.len() == 1);
            self.bring(cx, all, one)?;
        }
        let mut brought = HashSet::new();
        for (d, m) in others {
            let here = self.list().device(&d).is_some();
            let now = if matches!(m, Msg::Changes(_)) { brought.insert(d) } else { here || self.waiting.is_empty() };
            if !now {
                self.waiting.push((d, m));
            } else if self.peers.contains_key(&d) {
                self.go_through(cx, d, m)?;
            }
        }
        Ok(())
    }

    /// A device that goes on with a new key adds that itself, after the last that it knew of. If it is an old copy that is
    /// put back again and again, it doesn't know of those before, so together they are too many, even where the older ones
    /// have been taken off since. Whoever hears it from the device itself knows of both, and adds the new one once more.
    fn let_go_on(&mut self, cx: Cx, from: &Hash, cards: Vec<Signed<DeviceCard>>) -> Result<()> {
        for card in cards {
            let (who, d, list) = (card.what.person, card.what.id(), self.list());
            let moved = list.off.get(from).is_some_and(|o| o.moved) && self.members.person_of(from) == Some(who);
            // Once they took a device off, the old key may be with whoever has that one, as of a stolen computer. Clocks
            // differ by up to a day.
            let went = |d: &Hash| list.last.get(d).map_or(i64::MAX, |(_, at)| *at);
            let theirs = |d: &Hash| self.members.person_of(d) == Some(who);
            let mut taken = list.off.iter().filter(|(d, o)| !o.moved && theirs(d));
            let moved = moved && !taken.any(|(d, _)| went(d).saturating_add(AHEAD) >= went(from));
            let lacks = list.members.get(&who).is_some_and(|m| m.bot.is_none() && !m.devices.contains_key(&d));
            if moved && lacks && self.is_member(cx.me) {
                match self.change(cx, Act::Device(Box::new(card))) {
                    Err(RoomError::NotAllowed(_)) | Ok(_) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// Takes changes in, passes on the new ones, and goes on with whatever had to wait for them.
    fn take_changes(&mut self, cx: Cx, list: Vec<SignedChange>, from: Option<Hash>) -> Result<bool> {
        let was = self.list().clone();
        let new = self.members.add_all(list);
        if new.is_empty() {
            return Ok(false);
        }
        cx.store.together(|| -> Result<()> {
            new.iter().try_for_each(|c| cx.store.save_change(self.n, c))?;
            note_far(cx, self.n, &new, &self.chains, &mut self.far)?;
            self.note_deletes(cx, &was, self.members.list())
        })?;
        if self.unread > 0 {
            self.unread = cx.store.changes(self.n)?.1;
        }
        self.stir(cx.tick);
        let now = self.list().clone();
        // Whoever was asked and has sent all they have leaves the turn to the next one.
        let all_from = |d: &Hash| {
            self.peers.get(d).and_then(|p| p.hello.as_ref()).is_none_or(|h| h.heads.iter().all(|x| self.members.has(x)))
        };
        self.filling = self.filling.filter(|(d, _)| Some(*d) != from || !all_from(d));
        if let Some((d, until)) = self.filling.as_mut().filter(|(d, _)| Some(*d) == from) {
            // The rest is on its way.
            *until = cx.tick + FILLS + 3 * self.peers.get(d).map_or(0, |p| p.lag(cx.tick));
        }
        self.clear(cx, &was, &now)?;
        self.settle_deletes(cx)?;
        self.let_go(cx)?;
        // Something else may count now.
        self.peers.values_mut().for_each(|p| p.vain.clear());
        // Whoever left and is back has nothing that opens what they asked for before, and asks anew.
        let out = new.iter().any(|c| matches!(c.change.act, Act::Leave | Act::Remove { .. } | Act::DeviceGone { .. }));
        let stays = |d: &Hash| now.came(d).is_some_and(|c| !out || was.came(d) == Some(c));
        self.packages.retain(|d, _| stays(d));
        self.came_from.retain(|d, _| stays(d));
        self.at_door.retain(|d, _| stays(d));
        self.on_its_way.retain(|d, _| stays(d));
        self.due.get_or_insert(cx.tick + GATHER);
        if let Some(from) = from {
            self.brought.extend(new.iter().map(|c| (c.id(), (from, cx.tick))));
        }
        let mut all = vec![];
        // After a night away it is what the others in a big room have already, and whoever lacks it, too, asks.
        let fresh = |c: &SignedChange| cx.now - c.change.time < NEWS;
        let old = self.crowded(cx) && (new.len() > FEW || !new.iter().any(fresh));
        for d in self.peers.keys().copied().collect::<Vec<_>>() {
            // Whoever is linked to the sender gets it from there.
            let theirs = self.peers[&d].hello.as_ref();
            let has = |by: &Hash| theirs.is_some_and(|h| h.links.contains(by));
            // So does whoever is linked to those who made the changes. When someone new meets the others before the news of
            // them has got around, nobody has heard yet that they are linked to them.
            let knows = from.is_some_and(|f| has(&f) || new.iter().all(|c| has(&c.change.by)));
            if Some(d) == from || knows {
                continue;
            }
            if now.device(&d).is_some() && was.device(&d).is_some() {
                if !old {
                    all.push(d);
                }
            } else if theirs.is_some() && now.device(&d).is_some() {
                // Whoever is let back in lacks what came in between.
                self.fill_in(cx, d, true);
            } else if theirs.is_some() {
                // Whoever is out only gets what says so.
                for part in self.members.pieces_for(&d, &self.latest_of(&d), 50) {
                    self.send_changes(cx, d, part);
                }
            }
        }
        self.note_resets(cx, &new);
        if all.len() < MANY_MORE {
            all.iter().for_each(|d| self.send_changes(cx, *d, new.clone()));
        } else {
            for (_, p) in self.peers.iter_mut().filter(|(d, _)| all.contains(d)) {
                for c in &new {
                    p.changes.entry(c.id()).or_default().went(p.echoes.0 + 1, cx.tick);
                }
            }
            self.spread(cx.tick, &Msg::Changes(new.into()), &all);
        }
        self.hello_soon(cx);
        if now.fingerprint() != was.fingerprint() {
            // An answer that didn't go with the list before may go with this one.
            self.answers.clear();
        }
        self.event(Event::List);
        let is_in = self.is_member(cx.me);
        if self.was_in && !is_in {
            self.wishes.clear();
            self.event(Event::Out);
        }
        self.was_in = is_in;
        // Some commits and welcomes may have come too early.
        let early = std::mem::take(&mut self.early);
        for (from, c) in early {
            self.on_commit(cx, from, c)?;
        }
        for (from, at, p) in std::mem::take(&mut self.early_packages) {
            if cx.tick - at >= EARLY_FOR {
                continue;
            }
            if self.list().device(&p.what.device).is_some() {
                self.on_package(cx, from, p);
            } else {
                self.early_packages.push((from, at, p));
            }
        }
        if let Some((line, bytes, tree)) = self.early_welcome.take() {
            self.on_welcome(cx, line, bytes, tree)?;
        }
        for d in self.peers.keys().copied().collect::<Vec<_>>() {
            let known = self.peers[&d].hello.as_ref().is_some_and(|h| h.heads == self.members.heads());
            if known {
                self.on_agreed(cx, d)?;
            }
        }
        Ok(true)
    }

    /// Hides what a removal cleared, and shows what none does any more.
    fn clear(&mut self, cx: Cx, was: &List, now: &List) -> Result<()> {
        // Whoever comes back after a flood doesn't have to wait until all of it would have been shown.
        for who in was.members.keys().filter(|w| !now.members.contains_key(w)) {
            self.devices_ever(who).iter().for_each(|d| drop(self.paces.remove(d)));
        }
        let mut gone = vec![];
        let ends = |l: &List, d: &Hash| l.last.get(d).copied();
        for (who, from, to) in &now.cleared {
            let all = self.devices_ever(who);
            if was.cleared.contains(&(*who, *from, *to)) && all.iter().all(|d| ends(was, d) == ends(now, d)) {
                continue;
            }
            for op in cx.store.said_by(self.n, &all, *from, i64::MAX)? {
                if op.link.at.ms <= *to || is_before(now, &op.link, *to) {
                    gone.extend(cx.store.hide(self.n, &op.hash)?);
                }
            }
        }
        if !gone.is_empty() {
            self.start_hiding(cx)?;
        }
        if was.cleared != now.cleared || was.last != now.last {
            // The messages come first, and then what is about them.
            let mut again = vec![];
            for (h, of) in cx.store.hidden(self.n)? {
                let Some(l) = cx.store.op(self.n, &h)?.map(|o| o.link) else { continue };
                let goes = is_cleared(now, self.person_of(&l.by), &l);
                if goes || of.is_some_and(|of| cx.store.is_dead(self.n, &of).unwrap_or(true)) {
                    continue;
                }
                cx.store.show_again(self.n, &h)?;
                again.push(of.unwrap_or(h));
                gone.push(h);
            }
            again.iter().try_for_each(|h| self.reword(cx, h))?;
        }
        if !gone.is_empty() {
            self.event(Event::Ops(gone));
        }
        Ok(())
    }

    /// What someone may delete depends on what they are now. So what an admin deleted is carried out once it is known that
    /// they are one, and another admin stands by it when they left. Whoever demotes or removes them does that first.
    fn settle_deletes(&mut self, cx: Cx) -> Result<()> {
        let Some((new, left)) = cx.store.room_get::<Settle>(self.n, SETTLE)? else { return Ok(()) };
        if !new.is_empty() {
            for op in self.deletes(cx)?.into_iter().filter(|(by, ..)| new.contains(by)) {
                self.carry_out(cx, &op.1, &What::Delete { of: op.2 })?;
            }
        }
        let alone = !self.list().members.keys().any(|p| *p != cx.me.id && runs(self.list(), p));
        let left = if alone { self.stand_by_left(cx, &left).map(|()| vec![])? } else { left };
        self.keep_settle(cx, vec![], left)
    }

    /// Notes what [`Room::settle_deletes`] has to do after a change, so that it is done even if Warble ends before.
    fn note_deletes(&self, cx: Cx, was: &List, now: &List) -> Result<()> {
        let new: Vec<Hash> = now.members.keys().filter(|p| runs(now, p) && !runs(was, p)).copied().collect();
        let left = |p: &&Hash| runs(was, p) && now.gone.get(p).is_some_and(|g| g.by == **p);
        let left: Vec<Hash> = was.members.keys().filter(left).copied().collect();
        if new.is_empty() && left.is_empty() {
            return Ok(());
        }
        let (mut all, mut gone) = cx.store.room_get::<Settle>(self.n, SETTLE)?.unwrap_or_default();
        all.extend(new);
        gone.extend(left);
        self.keep_settle(cx, all, gone)
    }

    fn keep_settle(&self, cx: Cx, new: Vec<Hash>, left: Vec<Hash>) -> Result<()> {
        if new.is_empty() && left.is_empty() {
            return Ok(cx.store.room_unset(self.n, SETTLE)?);
        }
        Ok(cx.store.room_set(self.n, SETTLE, &(new, left))?)
    }

    /// Stands by what those who left had deleted, unless someone had taken the role from them. This device may hear of that
    /// later than of what they did since, so it is only asked once another admin has the same changes.
    fn stand_by_left(&mut self, cx: Cx, left: &[Hash]) -> Result<()> {
        let list = self.list().clone();
        let changes = self.members.missing(&[]);
        let fine = |p: &&Hash| {
            let made = list.events.iter().filter(|e| match &e.did {
                Did::Role { who, role, .. } => who == *p && *role >= Role::Admin,
                Did::Made { by: who } | Did::Owner { who } => who == *p,
                _ => false,
            });
            let Some(since) = made.map(|e| e.time).max() else { return false };
            let taken = |c: &SignedChange| match &c.change.act {
                Act::Role { who, role } => who == *p && *role < Role::Admin,
                Act::Remove { who, .. } => who.contains(p),
                _ => false,
            };
            // It counts even if they left at the same moment, and so nothing came of it.
            list.gone.get(p).is_some_and(|g| g.by == **p) && !changes.iter().any(|c| c.change.time >= since && taken(c))
        };
        let left: Vec<Hash> = left.iter().filter(fine).copied().collect();
        self.stand_by(cx, &left)
    }

    /// Deletes once more, in this person's name, what some admins deleted of others. Whoever hears of it only after they
    /// stopped being admins would keep it.
    fn stand_by(&mut self, cx: Cx, old: &[Hash]) -> Result<()> {
        let list = self.list().clone();
        if old.is_empty() || !runs(&list, &cx.me.id) || !self.is_member(cx.me) || self.has_moved() {
            return Ok(());
        }
        let (mut open, mut done) = (vec![], HashSet::new());
        for (by, _, of) in self.deletes(cx)? {
            for h in of.into_iter().take(10_000) {
                if !old.contains(&by) && runs(&list, &by) {
                    done.insert(h);
                } else if old.contains(&by) && cx.store.is_dead(self.n, &h)? {
                    let author = cx.store.op(self.n, &h)?.and_then(|o| self.person_of(&o.link.by));
                    if author != Some(by) {
                        open.push(h);
                    }
                }
            }
        }
        open.retain(|h| done.insert(*h));
        for of in open.chunks(1000) {
            match self.say(cx, &What::Delete { of: of.to_vec() }) {
                Err(RoomError::NotAllowed(e)) => tracing::warn!("what an admin deleted isn't deleted again: {e}"),
                r => drop(r?),
            }
        }
        Ok(())
    }

    /// What someone who is gone from the room said here since some moment, as far as it is still there. Nothing if this person
    /// may not delete it.
    pub fn left_by(&self, cx: Cx, who: &Hash, since: i64) -> Result<Vec<Hash>> {
        let list = self.list();
        if list.members.contains_key(who) || !list.gone.contains_key(who) || !runs(list, &cx.me.id) {
            return Ok(vec![]);
        }
        let all = cx.store.said_by(self.n, &self.devices_ever(who), since, i64::MAX)?;
        Ok(all.into_iter().filter(|o| matches!(o.what, Some(What::Say { .. }))).map(|o| o.hash).collect())
    }

    /// Everything that was ever deleted here, and by whom.
    fn deletes(&self, cx: Cx) -> Result<Vec<(Hash, Link, Vec<Hash>)>> {
        let all = cx.store.of_kind(self.n, OpKind::Other)?;
        let delete = |o: Op| match o.what {
            Some(What::Delete { of }) => Some((self.person_of(&o.link.by)?, o.link, of)),
            _ => None,
        };
        Ok(all.into_iter().filter_map(delete).collect())
    }

    fn start_hiding(&mut self, cx: Cx) -> Result<()> {
        self.hiding = Some(Hiding { since: cx.now, heads: self.members.heads(), heard: BTreeSet::new() });
        Ok(cx.store.room_set(self.n, HIDING, &self.hiding)?)
    }

    /// Wipes what was cleared once every device here knows of the removal. Nothing that they do from then on can overturn it.
    fn wipe(&mut self, cx: Cx) -> Result<()> {
        let Some(hiding) = self.hiding.as_ref() else { return Ok(()) };
        let mut h = hiding.clone();
        let heads: BTreeSet<Hash> = self.members.heads().into_iter().collect();
        for (d, p) in self.peers.iter().filter(|(d, _)| !hiding.heard.contains(*d)) {
            // What they did before they heard of it may still overturn it, so that has to be here as well.
            let Some(hello) = p.hello.as_ref().filter(|h| h.heads.iter().all(|x| self.members.has(x))) else {
                continue;
            };
            let theirs: BTreeSet<Hash> = hello.heads.iter().copied().collect();
            if theirs == heads || hiding.heads.iter().all(|x| theirs.contains(x)) {
                h.heard.insert(*d);
            }
        }
        let list = self.list().clone();
        let all = list.devices().all(|(d, _)| *d == cx.me.device || h.heard.contains(d));
        if !all && cx.now.abs_diff(h.since) < HIDE as u64 {
            if h.heard.len() > hiding.heard.len() {
                cx.store.room_set(self.n, HIDING, &Some(&h))?;
                self.hiding = Some(h);
            }
            return Ok(());
        }
        let gone = cx.store.together(|| {
            cx.store.room_set(self.n, HIDING, &None::<Hiding>)?;
            cx.store.wipe_hidden(self.n)
        })?;
        self.hiding = None;
        if !gone.is_empty() {
            // Their files go as well now.
            self.event(Event::Ops(gone));
        }
        Ok(())
    }

    fn devices_ever(&self, who: &Hash) -> Vec<Hash> {
        self.chains.keys().filter(|d| self.person_of(d) == Some(*who)).copied().collect()
    }

    // ---- step 2: the keys ----

    /// Both devices have the same changes. Now for the keys.
    fn on_agreed(&mut self, cx: Cx, peer: Hash) -> Result<()> {
        let list = self.list().clone();
        if list.device(&peer).is_none() || !self.is_member(cx.me) {
            return Ok(());
        }
        if list.owner_of(&peer).is_some_and(|p| *p != cx.me.id && runs(&list, p))
            && let Some((new, left)) = cx.store.room_get::<Settle>(self.n, SETTLE)?
            && !left.is_empty()
        {
            self.stand_by_left(cx, &left)?;
            self.keep_settle(cx, new, vec![])?;
        }
        let Some(hello) = self.peers.get(&peer).and_then(|p| p.hello.clone()) else { return Ok(()) };
        if self.lost || !hello.was.is_empty() {
            self.tell_notes(cx, peer);
        }
        let Some(theirs) = hello.line.first().copied() else {
            // They have no keys and will ask to be welcomed.
            return Ok(());
        };
        let Some(mine) = self.epoch().filter(|_| self.is_in()) else { return self.ask_welcome(cx, peer) };
        if theirs == mine {
            self.peers.get_mut(&peer).expect("they are here").behind = None;
            // They have the keys, so what they asked before is answered.
            self.packages.remove(&peer);
            return self.have(Some(peer));
        }
        if let Some(i) = self.line.iter().position(|e| *e == theirs) {
            // They are behind. Hand them the commits they missed, if they are all here and not too much. In a big room one
            // device does, and if nothing comes of it, they ask the others.
            if !self.helps(cx, &peer, |h| h.line.first() == Some(&mine)) {
                return Ok(());
            }
            let (mut commits, mut size, most) = (vec![], 0, self.handed());
            for name in &self.line[..i] {
                let e = cx.store.epoch(self.n, name)?;
                let Some(Epoch { prev: Some(from), at, heads, commit: Some(bytes), .. }) = e else { break };
                size += bytes.len();
                if size > most {
                    break;
                }
                commits.push(Commit { from, to: *name, heads, at, bytes });
            }
            commits.reverse();
            // Without all of them, they learn that they have to be welcomed. What went a moment ago may still be on its way.
            let all = commits.len() == i;
            // Whoever is linked to the one who brought it gets it from there.
            let soon = 2000 + 3 * self.slowest(cx);
            self.given.retain(|_, (_, at)| cx.tick - *at < soon);
            let p = self.peers.get_mut(&peer).expect("they are here");
            if !std::mem::take(&mut p.asks) {
                let elsewhere =
                    |c: &Commit| self.given.get(&c.to).is_some_and(|(by, _)| *by == peer || hello.links.contains(by));
                commits.truncate(commits.iter().position(elsewhere).unwrap_or(commits.len()));
            }
            let long = ON_ITS_WAY + 3 * p.lag(cx.tick);
            p.commits.retain(|_, (at, _)| cx.tick - *at < long);
            commits.retain(|c| all && !p.commits.contains_key(&c.to));
            let went = (cx.tick, p.echoes.0 + 1);
            let told = p.without.is_some_and(|(e, at)| e == mine && cx.tick - at < long);
            if !all && !told || !commits.is_empty() {
                p.without = (!all).then_some((mine, cx.tick));
                p.commits.extend(commits.iter().map(|c| (c.to, went)));
                self.send(peer, Msg::Commits(commits));
                self.ask_echo(cx.tick, peer);
            }
            return Ok(());
        }
        if hello.line.contains(&mine) {
            // This device is behind. If no commits come, it asks to be welcomed. After a night in a big room they would be
            // too much for anyone to hand over, so it doesn't wait for them.
            let far = hello.line.iter().position(|e| *e == mine).unwrap_or(0);
            // Whoever was let in themselves has nothing from before that, but someone who came here step by step has.
            let most = if far <= FEW { 4 * FEW } else { FEW };
            if self.crowded(cx) && (self.without >= most || far * self.commit_size() > self.worth(cx)) {
                return self.ask_welcome(cx, peer);
            }
            let few = !self.crowded(cx);
            let p = self.peers.get_mut(&peer).expect("they are here");
            let first = p.behind.is_none();
            let since = *p.behind.get_or_insert(cx.tick);
            let long = ON_ITS_WAY + 3 * p.lag(cx.tick);
            let late = since > 0 && cx.tick - since >= 2000 + 3 * p.lag(cx.tick);
            if first {
                // They may not know, so this tells them which commits to send.
                p.late = false;
                self.hello(cx, Some(peer));
            } else if late && !p.late && (few || self.asking.is_none_or(|t| t <= cx.tick)) {
                // They thought that these come from someone else. In a big room, everyone would send the same.
                p.late = true;
                self.asking = Some(cx.tick + 1000 + 3 * p.lag(cx.tick));
                self.greet(cx, peer, false, false, true);
            }
            if cx.tick - since >= long && !self.may_catch_up(cx, &mine) {
                self.ask_welcome(cx, peer)?;
            }
            return Ok(());
        }
        // The room has split.
        self.tell_notes(cx, peer);
        self.mend(cx, peer, &hello.line)
    }

    /// Whether this device is to send someone what they lack without being asked. In a big room only one of those does who
    /// have as much and are linked to them. If nothing comes, they ask one after the other.
    fn helps(&self, cx: Cx, to: &Hash, as_much: impl Fn(&Hello) -> bool) -> bool {
        let Some(h) = self.peers.get(to).and_then(|p| p.hello.as_ref()) else { return false };
        if h.asks || !self.crowded(cx) {
            return true;
        }
        let turn = |d: &Hash| Hash::of("warble help", &[&to.0, &d.0]);
        let (mine, list) = (turn(&cx.me.device), self.list());
        !h.links.iter().any(|d| {
            let there = self.peers.get(d).and_then(|p| p.hello.as_ref()).is_some_and(&as_much);
            there && list.device(d).is_some() && turn(d) < mine
        })
    }

    /// How large a commit is here, about.
    fn commit_size(&self) -> usize {
        40_000 + 1700 * self.list().devices().count()
    }

    /// How many bytes of commits are worth waiting for. When many come online at once, others have to be welcomed anyway,
    /// and one more in the same commit costs little but the welcome.
    fn worth(&self, cx: Cx) -> usize {
        if self.arrives(cx) { WELCOME_EACH * self.list().devices().count() } else { self.handed() }
    }

    /// How many bytes of commits are worth handing to someone who missed them.
    fn handed(&self) -> usize {
        HANDED.max(HANDED_EACH * self.list().devices().count())
    }

    /// Whether someone may still hand over the commits that this device missed. Someone who has just come in themselves
    /// doesn't have them, but to be welcomed once more costs everyone a change of the keys.
    fn may_catch_up(&mut self, cx: Cx, mine: &Hash) -> bool {
        self.peers.values_mut().any(|p| {
            let further = |h: &Hello| h.line.first() != Some(mine) && h.line.contains(mine);
            p.hello.as_ref().is_some_and(further) && {
                let since = *p.behind.get_or_insert(cx.tick);
                cx.tick - since < ON_ITS_WAY
            }
        })
    }

    /// Tells a peer which notes are here if they have others. Each is large, so only the missing ones are worth sending.
    fn tell_notes(&mut self, cx: Cx, peer: Hash) {
        let mine = self.notes_hash();
        let Some(p) = self.peers.get_mut(&peer) else { return };
        let same = p.hello.as_ref().is_none_or(|h| h.notes == mine);
        if !same && p.noted.is_none_or(|(what, at)| what != mine || cx.tick - at > 3 * ON_ITS_WAY) {
            p.noted = Some((mine, cx.tick));
            let all = self.notes.iter().map(|(d, n)| (*d, n.what.time)).collect();
            self.send(peer, Msg::Noted(all));
        }
    }

    /// Sends a peer the notes that are newer here than theirs.
    fn on_noted(&mut self, cx: Cx, from: Hash, theirs: &[(Hash, i64)]) {
        let theirs: HashMap<Hash, i64> = theirs.iter().copied().collect();
        let Some(p) = self.peers.get_mut(&from) else { return };
        let lacks = |(d, n): &(&Hash, &Signed<Note>)| {
            let went = p.notes.get(d).is_some_and(|(made, at)| *made >= n.what.time && cx.tick - at < 3 * ON_ITS_WAY);
            !went && theirs.get(d).is_none_or(|t| *t < n.what.time)
        };
        let notes: Vec<_> = self.notes.iter().filter(lacks).map(|(_, n)| n.clone()).collect();
        p.notes.extend(notes.iter().map(|n| (n.what.device, (n.what.time, cx.tick))));
        if !notes.is_empty() {
            self.send(from, Msg::Notes(notes));
        }
        if theirs.iter().any(|(d, t)| self.notes.get(d).is_none_or(|n| n.what.time < *t)) {
            self.tell_notes(cx, from);
        }
    }

    /// The devices with the keys that still count in the group, and the ones that shouldn't have them.
    fn due(&self, cx: Cx) -> Option<(Vec<Hash>, Vec<Hash>)> {
        let g = self.group.as_ref()?;
        let list = self.list();
        let inside: HashSet<Hash> = g.members().iter().map(|(_, d)| *d).collect();
        let known: HashSet<&Hash> = list.devices().map(|(d, _)| d).collect();
        let mut remove: Vec<Hash> = inside.iter().filter(|d| !known.contains(d)).copied().collect();
        let mut add = vec![];
        for (d, (_, made)) in &self.packages {
            let fresh = self.welcomed.get(d).is_none_or(|t| made > t);
            // Whoever was welcomed a moment ago and asked again may only not have the answer yet.
            let waits = inside.contains(d) && self.on_its_way.get(d).is_some_and(|(until, _)| cx.tick < *until);
            // They may have caught up while this device was behind itself.
            let has = inside.contains(d) && self.has_these_keys(d);
            if fresh && !waits && !has && !self.asks_too_often(cx.tick, d) && list.device(d).is_some() {
                add.push(*d);
                if inside.contains(d) {
                    remove.push(*d);
                }
            }
        }
        let stale = g.fingerprint() != Some(list.fingerprint());
        (!add.is_empty() || !remove.is_empty() || stale).then_some((add, remove))
    }

    /// Whether a linked device says that it is in the epoch here.
    fn has_these_keys(&self, d: &Hash) -> bool {
        let theirs = self.peers.get(d).and_then(|p| p.hello.as_ref()).and_then(|h| h.line.first().copied());
        theirs.is_some() && theirs == self.epoch()
    }

    /// Whether the room has other devices, but none of them is linked.
    fn is_alone(&self) -> bool {
        let list = self.list();
        list.devices().count() > 1 && !self.peers.keys().any(|d| list.device(d).is_some())
    }

    /// Whether a device is on the list that has no keys and hasn't asked for them yet, although it is here or was let in just
    /// now. Whoever is at a door asks right away, but in a big room that may take longer to get here than the news of them.
    fn expects_someone(&self, cx: Cx) -> bool {
        let inside: HashSet<Hash> =
            self.group.iter().flat_map(|g| g.members()).map(|(_, d)| *d).chain(self.packages.keys().copied()).collect();
        let mut all = self.list().members.values().flat_map(|m| m.devices.keys().map(move |d| (d, m.joined.ms)));
        all.any(|(d, came)| !inside.contains(d) && (self.peers.contains_key(d) || came.abs_diff(cx.now) < NEW))
    }

    /// Whether a device was let in so often lately that another time would be in vain, too.
    fn asks_too_often(&self, now: i64, device: &Hash) -> bool {
        let Some(times) = self.answers.get(device) else { return false };
        let lately = times.iter().filter(|t| now - **t < ANSWERS_IN).count();
        let wait = match lately.checked_sub(ANSWERS) {
            Some(more) => ((10 * 60 * 1000) << more.min(3)).min(ANSWERS_IN),
            None if lately + 1 == ANSWERS => APART,
            None => 0,
        };
        times.back().is_some_and(|t| now - t < wait)
    }

    /// The devices that come before this one when it is about who makes the next commit, in their order.
    fn ahead(&self, cx: Cx) -> Option<Vec<Hash>> {
        let (list, g) = (self.list(), self.group.as_ref()?);
        let places: HashMap<Hash, u32> = g.members().iter().map(|(i, d)| (*d, *i)).collect();
        let mine = g.epoch();
        let rank = |d: &Hash| {
            let who = list.owner_of(d)?;
            let role = list.role(who)?;
            Some((std::cmp::Reverse(role), *places.get(d)?))
        };
        let me = rank(&cx.me.device)?;
        let mut ahead: Vec<_> = self
            .peers
            .iter()
            .filter_map(|(d, p)| {
                // Who was in the epoch before a moment ago is on the way to this one, or it was even they who made it.
                let soon = cx.tick - self.entered < 2000 + 3 * p.lag(cx.tick);
                let near = |e: &Hash| *e == mine || soon && self.line.contains(e);
                let here = p.hello.as_ref().is_some_and(|h| h.line.first().is_some_and(near));
                rank(d).filter(|r| here && *r < me).map(|r| (r, *d))
            })
            .collect();
        ahead.sort_unstable();
        Some(ahead.into_iter().map(|(_, d)| d).collect())
    }

    /// The linked devices that are in a later epoch.
    fn further(&self) -> impl Iterator<Item = Hash> {
        let mine = self.epoch();
        let on = move |h: &Hello| h.line.iter().skip(1).any(|e| Some(*e) == mine);
        let there = self.peers.iter().filter(move |(_, p)| p.hello.as_ref().is_some_and(on));
        there.map(|(d, _)| *d).filter(|d| self.list().device(d).is_some())
    }

    /// Whether someone in a big room who would make the next commit before this device is only linked to others.
    fn has_someone_ahead_elsewhere(&self, cx: Cx) -> bool {
        let list = self.list();
        let Some(g) = self.group.as_ref().filter(|_| list.devices().count() >= MANY_MORE) else { return false };
        let places: HashMap<Hash, u32> = g.members().iter().map(|(i, d)| (*d, *i)).collect();
        let rank = |d: &Hash| Some((std::cmp::Reverse(list.role(list.owner_of(d)?)?), *places.get(d)?));
        let Some(me) = rank(&cx.me.device) else { return false };
        let others: HashSet<&Hash> =
            self.peers.values().filter_map(|p| p.hello.as_ref()).flat_map(|h| &h.links).collect();
        others.into_iter().any(|d| !self.peers.contains_key(d) && rank(d).is_some_and(|r| r < me))
    }

    /// Does what has become due. Call it a few times a second, or when [`Room::next`] says so.
    pub fn tick(&mut self, cx: Cx) -> Result<()> {
        if self.rests {
            // Whoever runs this room may have missed it.
            FAILED.set(true);
            return Ok(());
        }
        self.awake(|r| r.look_around(cx))
    }

    fn look_around(&mut self, cx: Cx) -> Result<()> {
        let now = cx.tick;
        if self.untidy >= TIDY {
            self.untidy = 0;
            cx.store.trim_epochs(self.n, &self.line, COMMITS.max(2 * self.handed()))?;
        }
        if self.set.abs_diff(cx.now - now) >= CLOCK_SET as u64 {
            // What this device asks for has another date from here on, so the others have to know.
            self.set = cx.now - now;
            self.hello(cx, None);
        }
        if !self.waiting.is_empty() && self.worked.1 <= now {
            self.go_through_waiting(cx)?;
        }
        self.wipe(cx)?;
        if !self.resets.is_empty() && self.look_at_resets <= now {
            self.confirm_resets(cx)?;
        }
        let rest = if self.crowded(cx) { self.peers.len() as i64 * EACH_HELLO } else { 0 };
        if self.hello_due.is_some_and(|t| t <= now) && now - self.told_all >= rest {
            self.hello_due = None;
            self.hello(cx, None);
        }
        self.pool.tidy(now);
        self.load(cx)?;
        self.ask_for_changes(cx);
        for d in self.peers.keys().copied().collect::<Vec<_>>() {
            let Some(p) = self.peers.get_mut(&d).filter(|p| p.retry.is_some_and(|t| t <= now)) else { continue };
            p.retry = None;
            if p.hello.as_ref().is_some_and(|h| h.asks || h.heads.iter().all(|x| self.members.has(x))) {
                self.fill_in(cx, d, true);
            }
        }
        let passed = self.further().next().is_some();
        self.passed = if passed { self.passed.or(Some(now)) } else { None };
        if self.is_in() && self.is_member(cx.me) && !self.has_moved() {
            let due = self.due(cx);
            // Someone still has the keys who doesn't belong here any more. Nobody can say anything until that is over, so it
            // doesn't wait for long, whatever the others say or fail to do.
            let out = due.as_ref().is_some_and(|(_, r)| r.iter().any(|d| self.list().device(d).is_none()));
            self.leaving = if out { self.leaving.or(Some(now)) } else { None };
            let slowest = self.slowest(cx);
            let passed = match (self.passed, self.leaving) {
                (Some(_), Some(t)) => now - t < TURN + (3 * slowest).min(OUT_LAG),
                (Some(t), None) => now - t < 5 * ON_ITS_WAY,
                (None, _) => false,
            };
            match due {
                None => self.due = None,
                // Another change from here would split the room. What they did is on its way, or this device asks for it.
                Some((add, _)) if passed => {
                    // Whoever asked this device waits for those who can do it now.
                    let mut to: Vec<Hash> = self.further().collect();
                    let add: Vec<Hash> =
                        add.into_iter().filter(|d| !to.contains(d) && self.speaks_for(cx, d)).collect();
                    let role = |d: &Hash| self.list().owner_of(d).and_then(|w| self.list().role(w));
                    to.sort_by_cached_key(|d| (std::cmp::Reverse(role(d)), *d));
                    for (to, d) in to.iter().take(FIRST).flat_map(|to| add.iter().map(move |d| (*to, *d))) {
                        self.tell_package(cx, to, d);
                    }
                }
                // Nobody is here who could hear of it, and those who come may be further already. Then it would split the room.
                Some((add, remove)) if add.is_empty() && remove.is_empty() && self.is_alone() => self.due = None,
                Some((add, remove)) => {
                    let mut since = *self.due.get_or_insert(now + GATHER);
                    if add.is_empty() && remove.is_empty() && self.expects_someone(cx) {
                        // One change of the keys does for both, them being on the list and in the group.
                        since += EXPECTED + 3 * slowest + if self.crowded(cx) { EXPECTED } else { 0 };
                    }
                    // A newcomer has no keys at all, so nobody lets them wait for those who only lost the thread.
                    let g = self.group.as_ref();
                    let inside: HashSet<Hash> = g.iter().flat_map(|g| g.members()).map(|(_, d)| *d).collect();
                    let new = add.iter().any(|d| !inside.contains(d));
                    if !out {
                        // Each change costs everyone more the bigger the room is, so there the next one does for all who
                        // come until then. Whoever comes alone doesn't wait.
                        let many = self.list().devices().count().saturating_sub(BIG) as i64;
                        since = since.max(self.entered + many * REST);
                        if !new && !add.is_empty() && self.peers.len() >= MANY_MORE {
                            // They seldom come alone. And if the next change comes before the last one has reached everyone,
                            // more and more of them lose the thread.
                            since = since.max(self.entered + (2 * slowest).clamp(ARRIVES, ARRIVE_ALL));
                            // While more and more of them ask, one change does for all.
                            since = since.max((self.last_asked + ASKING).min(since + ASKED_ALL));
                        }
                        // Whoever has just come online may still learn that the others are further.
                        // Two halves would cost everyone more than some seconds do.
                        // It may also be someone who never got as far as that, so no newcomer waits long for it.
                        let idle = add.is_empty() && remove.is_empty();
                        if (idle || self.crowded(cx)) && self.missed_someone() {
                            since = since.max(if new { self.settles() } else { self.online + MISSED });
                        }
                        let back = !add.is_empty() && !new;
                        if back && self.has_someone_ahead_elsewhere(cx) {
                            since += ELSEWHERE;
                        }
                        // With only a few links so far, nobody waits for more, unless the change lets nobody in or out.
                        let few = self.peers.len() < FEW && !idle || !self.crowded(cx);
                        if !few || back || self.peers.values().any(|p| p.lacking.is_some()) {
                            since = since.max(self.settles());
                        }
                    }
                    let ahead = self.ahead(cx);
                    if !out && !new && self.peers.len() >= MANY_MORE && ahead.as_ref().is_some_and(|a| !a.is_empty()) {
                        // Whoever comes first may wait for more of them to come, and nobody is to be quicker than that.
                        since = since.max(self.entered + ARRIVES) + 2000;
                    }
                    if let Some(ahead) = ahead.filter(|_| now >= since) {
                        // What they do may take a while to get here, and two changes at once are worse than a late one.
                        let lag = 3 * ahead.iter().map(|d| self.peers[d].lag(now)).max().unwrap_or(0);
                        let lag = if out { lag.min(OUT_LAG) } else { lag };
                        if now >= since + ahead.len() as i64 * TURN + lag {
                            self.commit(cx)?;
                        } else if now >= since + 500 {
                            // They may not know yet that someone waits. More and more hear of it, if nothing comes of it.
                            let few = FIRST + ((now - since) / 1000) as usize;
                            let add: Vec<Hash> = add.into_iter().filter(|d| self.speaks_for(cx, d)).collect();
                            for (to, d) in ahead.iter().take(few).flat_map(|to| add.iter().map(move |d| (*to, *d))) {
                                self.tell_package(cx, to, d);
                            }
                            for d in ahead.into_iter().filter(|d| now - self.peers[d].heard >= 1000).collect::<Vec<_>>()
                            {
                                self.ask_echo(cx.tick, d);
                            }
                        }
                    }
                }
            }
            // Whoever came in through a change that lost a race finds nobody else there, and shouldn't count as a half.
            if !self.noted && self.stood.front().is_some_and(|(_, t)| now - t >= RACE) {
                let turn = self.turn_to_note(cx);
                let wait = if self.is_alone_elsewhere() { 6 * RACE } else { RACE } + turn + 3 * self.slowest(cx);
                if now - self.entered >= wait {
                    self.note(cx)?;
                } else if turn == 0 {
                    self.note_where_it_stood(cx, wait)?;
                }
            }
        }
        for d in self.peers.keys().copied().collect::<Vec<_>>() {
            let p = &self.peers[&d];
            let waits = p.behind.is_some() || !self.is_in();
            if waits && p.hello.as_ref().is_some_and(|h| h.heads == self.members.heads()) {
                self.on_agreed(cx, d)?;
            }
        }
        self.unstick(cx)?;
        self.compare(cx)?;
        self.make_sure(cx)?;
        self.start_if_nobody_can(cx)?;
        if self.have_due.is_none_or(|t| t <= now) {
            // Every now and then, in case something got lost on the way.
            let first = self.have_due.is_none();
            // As long as someone isn't in the same epoch, or hasn't said so, there is something to mend.
            let mine = self.epoch();
            let list = self.list();
            let mut here = self.peers.iter().filter(|(d, _)| list.device(d).is_some());
            let same = here.all(|(_, p)| p.hello.as_ref().is_some_and(|h| h.line.first() == mine.as_ref()));
            self.calm = if same && !first { self.calm + 1 } else { 0 };
            self.have_due = Some(now + (HAVE << self.calm.saturating_sub(1).min(3)));
            if !first {
                self.have(None)?;
                let mine = self.epoch();
                if self.peers.values().any(|p| p.hello.as_ref().is_none_or(|h| h.line.first() != mine.as_ref())) {
                    self.tell_the_other_half(cx);
                }
            }
        }
        Ok(())
    }

    /// Something happened, so it is told soon again which messages are here.
    fn stir(&mut self, now: i64) {
        self.calm = 0;
        self.have_due = self.have_due.map(|t| t.min(now + HAVE));
    }

    /// Whether linked devices are in another part of a split room, and none in the one here.
    fn is_alone_elsewhere(&self) -> bool {
        let Some(mine) = self.epoch() else { return false };
        let list = self.list();
        let theirs = self.peers.iter().filter(|(d, _)| list.device(d).is_some()).filter_map(|(_, p)| p.hello.as_ref());
        let mut elsewhere = false;
        for h in theirs {
            if h.line.contains(&mine) {
                return false;
            }
            elsewhere |= h.line.first().is_some_and(|e| !self.line.contains(e));
        }
        elsewhere
    }

    /// Gives this device and the room new keys although nobody came or went. After this, keys that leaked from this
    /// device before are worth nothing.
    pub fn renew(&mut self, cx: Cx) -> Result<()> {
        let may = self.is_in() && self.is_member(cx.me) && !self.has_moved();
        if may { self.awake(|r| r.commit(cx)) } else { Ok(()) }
    }

    /// Whether this device sees to it that the others hear of a request for the keys. In a big room, only whoever was asked
    /// does.
    fn speaks_for(&self, cx: Cx, of: &Hash) -> bool {
        !self.crowded(cx) || self.peers.get(of).is_none_or(|p| p.packages.contains_key(of))
    }

    /// This device has new keys of its own in the current epoch, so it is a while until the next ones.
    fn has_new_keys(&mut self, cx: Cx) -> Result<()> {
        let long = self.keys_last();
        // At random, so that those who came in on the same day don't all do it on the same day.
        self.renew_from(cx, cx.now + long * 4 / 7 + a_part_of(long * 6 / 7))?;
        self.renewed = self.epoch();
        Ok(())
    }

    fn renew_from(&mut self, cx: Cx, at: i64) -> Result<()> {
        (self.renew, self.renews) = (Some(at), None);
        Ok(cx.store.room_set(self.n, RENEW, &at)?)
    }

    fn keys_last(&self) -> i64 {
        KEYS_LAST.max(self.list().devices().count() as i64 * DAY / RENEWALS_A_DAY)
    }

    /// Gives this device new keys if it has had its own for long, at a quiet moment. Call it every now and then, but not
    /// while there is something more important to do. Gives back whether it did.
    pub fn renew_if_due(&mut self, cx: Cx) -> Result<bool> {
        if self.rests || !self.is_in() || !self.is_member(cx.me) || self.has_moved() {
            return Ok(false);
        }
        // Without a date, it is an older room. A date that is too far off is from a clock that was wrong.
        let long = self.keys_last();
        let Some(at) = self.renew.filter(|t| *t <= cx.now + 2 * long) else {
            self.awake(|r| r.renew_from(cx, cx.now + a_part_of(long)))?;
            return Ok(false);
        };
        let (mine, heads, list) = (self.epoch(), self.members.heads(), self.list());
        let here = |p: &Peer| p.hello.as_ref().is_some_and(|h| h.line.first() == mine.as_ref());
        let agrees = |p: &Peer| here(p) && p.hello.as_ref().is_some_and(|h| h.heads == heads);
        let peers = || self.peers.iter().filter(|(d, _)| list.device(d).is_some()).map(|(_, p)| p);
        if cx.now < at || peers().next().is_none() {
            self.renews = None;
            return Ok(false);
        }
        let any = peers().any(here);
        let together = peers().all(agrees);
        let (since, from) = *self.renews.get_or_insert_with(|| {
            let (least, most) = RENEW_AFTER;
            (cx.tick, cx.tick + least + a_part_of(most - least))
        });
        let quiet = together && cx.tick - self.stirred >= QUIET && cx.tick - self.entered >= SETTLED;
        let quiet = quiet && self.waiting.is_empty() && self.early.is_empty();
        // With nobody there, it would only split the room from those who meet elsewhere. Right after someone else changed the
        // keys nobody has said yet that they have them, so that doesn't start the wait over.
        if !any || cx.tick < from || self.due(cx).is_some() || !quiet && cx.tick - since < RENEW_ANYWAY {
            return Ok(false);
        }
        self.renew(cx)?;
        Ok(true)
    }

    /// Hands a peer the request of a device for the keys, and again after a while, less often each time.
    fn tell_package(&mut self, cx: Cx, to: Hash, of: Hash) {
        let (Some(p), Some((signed, _))) = (self.peers.get_mut(&to), self.packages.get(&of)) else { return };
        let made = signed.what.time;
        let times = match p.packages.get(&of).filter(|(m, ..)| *m == made) {
            Some((_, went, times)) if cx.tick < went + (REMIND << (*times).min(6)) => return,
            Some((.., times)) => times + 1,
            None => 0,
        };
        p.packages.insert(of, (made, cx.tick, times));
        let m = Msg::Package(Box::new(signed.clone()));
        self.send(to, m);
    }

    fn commit(&mut self, cx: Cx) -> Result<()> {
        self.tidy(cx)?;
        let (add, remove) = self.due(cx).unwrap_or_default();
        let list = self.list().clone();
        let devices = |d: &Hash| self.members.device(d).map(|c| c.key.clone());
        let good = |d: &Hash| {
            let p = &self.packages[d].0.what.package;
            matches!(mls::package_device(p, &devices), Ok(x) if x == *d)
        };
        let (add, bad): (Vec<_>, Vec<_>) = add.into_iter().partition(good);
        let remove: Vec<Hash> = remove.into_iter().filter(|d| !bad.contains(d)).collect();
        for d in bad {
            self.packages.remove(&d);
        }
        let packages: Vec<_> = add.iter().map(|d| self.packages[d].0.what.package.clone()).collect();
        // At a door they have no links yet, so there they get everything at once.
        let at_door = add.iter().any(|d| self.is_through_door(cx.tick, d));
        let Some(g) = &mut self.group else { return Ok(()) };
        let (state, from) = (g.state(), g.epoch());
        // In a big group, newcomers get the tree from everyone together, if they have met a few of them. Whoever was in it
        // before only lacks a little.
        let inside: HashSet<Hash> = g.members().iter().map(|(_, d)| *d).collect();
        let can = |d: &Hash| {
            self.peers.get(d).is_some_and(|p| {
                let met = p.hello.iter().flat_map(|h| &h.links).filter(|l| list.device(l).is_some()).count();
                p.trees.0 && (met >= tree::ENOUGH || inside.contains(d))
            })
        };
        let apart = !at_door && inside.len() + add.len() > BIG && !add.is_empty() && add.iter().all(can);
        if apart {
            self.pool.keep(from, g.tree()?, cx.tick);
        }
        let made = g.change_with(&cx.me.member, &packages, &remove, Some(&list.fingerprint()), !apart)?;
        g.keep()?;
        let (to, heads) = (g.epoch(), self.members.heads());
        let role = list.role(&cx.me.id);
        self.before = Some(Before { state, epoch: from, role, commit: Hash::of("warble commit", &[&made.commit]) });
        self.keep_group(cx, |r| r.save_epoch(cx, to, Some(from), Some(made.commit.clone())))?;
        let c = Commit { from, to, heads, at: cx.now, bytes: made.commit };
        let mut line = vec![(to, self.members.heads())];
        for name in &self.line {
            line.push((*name, cx.store.epoch(self.n, name)?.map(|e| e.heads).unwrap_or_default()));
        }
        line.truncate(LINE);
        if let Some(bytes) = made.welcome.as_ref().filter(|_| apart) {
            // This is small, and the change of the keys isn't.
            let (names, new) = self.keep_tree(cx)?;
            // If many are let in at once, all their keys are new, and then it isn't small any more.
            let welcome = Tree::Welcome { line: line.clone(), bytes: bytes.clone(), names, new };
            self.spread(cx.tick, &Msg::Tree(welcome), &add);
        }
        self.flood(cx, &Msg::Commits(vec![c]), None, cx.me.device);
        self.entered(cx, to);
        self.has_new_keys(cx)?;
        // This is small, so it goes before what isn't.
        self.hello(cx, None);
        // Whoever asked at a door gets it there, and nobody else has to carry it.
        let doors: HashMap<Hash, Hash> = add.iter().filter_map(|d| Some((*d, self.door_of(cx.tick, d)?))).collect();
        add.iter().for_each(|d| self.welcomes(cx, *d));
        if let Some(bytes) = made.welcome.filter(|_| !apart) {
            // It is large, and the same for all of them.
            let welcome = |to| Msg::Welcome { to, line: line.clone(), bytes: bytes.clone() };
            let mut add = add;
            add.retain(|d| !self.gives_at_door(d, &welcome(*d)));
            let (behind, add): (Vec<_>, Vec<_>) = add.into_iter().partition(|d| doors.contains_key(d));
            let mut by: BTreeMap<Hash, Vec<Hash>> = BTreeMap::new();
            behind.into_iter().for_each(|d| by.entry(doors[&d]).or_default().push(d));
            for (door, all) in by {
                if all.len() > 1 && self.peers.get(&door).is_some_and(|p| p.passes) {
                    self.send(door, Msg::Pass { to: all, msg: Box::new(welcome(Hash::ZERO)) });
                } else {
                    all.into_iter().for_each(|d| self.send(door, welcome(d)));
                }
            }
            let (here, far): (Vec<_>, Vec<_>) = add.into_iter().partition(|d| self.peers.contains_key(d));
            let (many, single): (Vec<_>, Vec<_>) =
                here.into_iter().partition(|d| self.peers.get(d).is_some_and(|p| p.passes));
            self.spread(cx.tick, &welcome(Hash::ZERO), &many);
            single.iter().for_each(|d| self.send(*d, welcome(*d)));
            self.send_far(cx, &welcome, far);
        }
        Ok(())
    }

    fn save_epoch(&self, cx: Cx, name: Hash, prev: Option<Hash>, commit: Option<Vec<u8>>) -> Result<()> {
        let e = Epoch { name, prev, at: cx.now, heads: self.members.heads(), commit };
        Ok(cx.store.save_epoch(self.n, &e)?)
    }

    /// The room has new keys.
    fn entered(&mut self, cx: Cx, epoch: Hash) {
        self.line.insert(0, epoch);
        self.line.truncate(LINE);
        self.entered = cx.tick;
        self.untidy += 1;
        self.apart = None;
        self.noted = false;
        self.stood.push_back((epoch, self.entered));
        if self.stood.len() > STOOD {
            self.stood.pop_front();
        }
        self.due = None;
        self.without = 0;
        self.stir(cx.tick);
        for p in self.peers.values_mut() {
            p.behind = None;
        }
        self.event(Event::Epoch);
        self.note_keys(cx.tick);
        for (from, m, came) in std::mem::take(&mut self.unopened) {
            if cx.tick - came < WAITS {
                self.on_blip(cx, from, m);
            }
        }
    }

    /// While people come all the time, no epoch lasts long enough for a note. Then the part of a split room that has the
    /// owner would count as one where nobody is, so this device says which epoch it came through.
    fn note_where_it_stood(&mut self, cx: Cx, wait: i64) -> Result<()> {
        let at = |e: &Hash| self.line.iter().position(|l| l == e);
        let said = self.notes.get(&cx.me.device).and_then(|n| at(&n.what.epoch)).unwrap_or(usize::MAX);
        let old = self.stood.iter().rev().filter(|(_, t)| cx.tick - t >= wait);
        match old.filter_map(|(e, _)| at(e).map(|i| (i, *e))).find(|(i, _)| *i > 0) {
            Some((i, e)) if i < said => self.note_at(cx, e),
            _ => Ok(()),
        }
    }

    /// Says that this device is in this epoch. From now on another change for the epoch before is a split, not a race.
    fn note(&mut self, cx: Cx) -> Result<()> {
        let Some(epoch) = self.epoch() else { return Ok(()) };
        self.noted = true;
        self.before = None;
        self.note_at(cx, epoch)
    }

    fn note_at(&mut self, cx: Cx, epoch: Hash) -> Result<()> {
        // Each one has to be newer than the one before, also after this clock was ahead.
        let last = self.notes.get(&cx.me.device).map(|n| n.what.time).filter(|t| *t <= cx.now + AHEAD);
        let what = Note { room: self.id, epoch, time: cx.now.max(last.unwrap_or(0) + 1), device: cx.me.device };
        let s = Signed::new(&cx.me.key, Use::Epoch, what);
        cx.store.save_note(self.n, &cx.me.device, &s)?;
        self.notes.insert(cx.me.device, s.clone());
        self.flood(cx, &Msg::Notes(vec![s]), None, cx.me.device);
        self.tell_the_other_half(cx);
        // While the keys changed, something may have got lost.
        (self.have_due, self.calm) = (Some(cx.tick), 0);
        Ok(())
    }

    /// Everyone sends their note to everyone, and each is large. So in a big room they take turns, and if the keys change
    /// again before that, one note does for both. In a split room they count, so there nobody waits, and neither do those
    /// whose notes decide which half goes on.
    fn turn_to_note(&mut self, cx: Cx) -> i64 {
        let apart = |p: &Peer| p.hello.as_ref().is_some_and(|h| self.is_split_from(h));
        let role = self.list().role(&cx.me.id);
        if matches!(role, Some(Role::Owner | Role::Admin)) || self.peers.values().any(apart) {
            return 0;
        }
        let epoch = self.epoch().unwrap_or(Hash::ZERO);
        if let Some((_, wait)) = self.note_turn.filter(|(e, _)| *e == epoch) {
            return wait;
        }
        let list = self.list();
        let more = list.devices().count().saturating_sub(BIG);
        // Some are enough as long as the room is whole. Each time it's the turn of others.
        let place = |d: &Hash| Hash::of("warble note turn", &[&epoch.0, &d.0]);
        let mine = place(&cx.me.device);
        // Only those who are here can do it, and that may be few.
        let before = list.devices().filter(|(d, _)| self.peers.contains_key(d) && place(d) < mine).count();
        let wait = match before.checked_sub(NOTERS).filter(|_| more > 0) {
            Some(later) => LATE_NOTE + later as i64 * 10_000,
            None => more.min(NOTERS) as i64 * NOTE_TURN * i64::from(cx.me.device.0[0]) / 256,
        };
        self.note_turn = Some((epoch, wait));
        wait
    }

    /// Whether someone has other keys that don't lead here, and these don't lead there. Whoever is only behind or ahead is
    /// in the same half.
    fn is_split_from(&self, h: &Hello) -> bool {
        let (Some(theirs), Some(mine)) = (h.line.first(), self.line.first()) else { return false };
        !self.line.contains(theirs) && !h.line.contains(mine)
    }

    /// If the room has split, the other side has to know of new notes.
    fn tell_the_other_half(&mut self, cx: Cx) {
        let there = |p: &Peer| p.hello.as_ref().is_none_or(|h| self.is_split_from(h));
        for d in self.peers.iter().filter(|(_, p)| there(p)).map(|(d, _)| *d).collect::<Vec<_>>() {
            self.greet(cx, d, false, false, false);
        }
    }

    fn on_commit(&mut self, cx: Cx, from: Hash, c: Commit) -> Result<()> {
        if self.line.contains(&c.to) || c.heads.len() > HEADS {
            return Ok(());
        }
        if !c.heads.iter().all(|h| self.members.has(h)) {
            if self.keep_early(from, c) {
                self.hello(cx, Some(from));
            }
            return Ok(());
        }
        let Some(mine) = self.epoch().filter(|_| self.is_in()) else {
            // It may go on from where the welcome leads that is on its way.
            self.keep_early(from, c);
            return Ok(());
        };
        if c.from == mine {
            if self.apply(cx, &c)? {
                self.given.insert(c.to, (from, cx.tick));
                self.flood(cx, &Msg::Commits(vec![c]), Some(from), from);
                self.hello_soon(cx);
                self.go_on(cx)?;
            } else if let Some(p) = self.peers.get_mut(&from) {
                // It leads nowhere from here, so there is nothing to wait for.
                p.behind = Some(0);
            }
            return Ok(());
        }
        if self.before.as_ref().is_some_and(|b| b.epoch == c.from) {
            return self.race(cx, from, c);
        }
        if !self.line.contains(&c.from) {
            // Perhaps the one before it is still on its way.
            self.keep_early(from, c);
        }
        Ok(())
    }

    /// Keeps a commit that came before its turn. Gives back whether it is new.
    fn keep_early(&mut self, from: Hash, c: Commit) -> bool {
        if self.early.iter().any(|(_, x)| x.to == c.to) {
            return false;
        }
        if self.early.len() == 64 {
            self.early.remove(0);
        }
        self.early.push((from, c));
        true
    }

    /// This change of the keys lets a device in.
    fn welcomes(&mut self, cx: Cx, d: Hash) {
        self.came_from.remove(&d);
        if let Some((p, _)) = self.packages.remove(&d) {
            self.answered.insert(d, p.what.time);
        }
        self.welcomed.insert(d, cx.tick);
        let times = self.on_its_way.get(&d).map_or(0, |(_, times)| times + 1);
        let lag = self.peers.get(&d).map_or(0, |p| p.lag(cx.tick));
        self.on_its_way.insert(d, (cx.tick + (ON_ITS_WAY << times.min(3)) + 3 * lag, times));
        let all = self.answers.entry(d).or_default();
        all.push_back(cx.tick);
        if all.len() > 2 * ANSWERS {
            all.pop_front();
        }
    }

    /// Applies commits that came before their turn.
    fn go_on(&mut self, cx: Cx) -> Result<()> {
        let mine = self.epoch();
        if let Some(i) = self.early.iter().position(|(_, c)| Some(c.from) == mine) {
            let (from, c) = self.early.swap_remove(i);
            self.on_commit(cx, from, c)?;
        }
        self.take_early(cx)
    }

    /// Reads what came before the keys for it.
    fn take_early(&mut self, cx: Cx) -> Result<()> {
        for (from, m, came) in std::mem::take(&mut self.early_live) {
            match m {
                Msg::Pass { to, msg } => self.pass_live(cx, from, to, *msg, came)?,
                Msg::Live { epoch, .. } if !self.line.contains(&epoch) => self.early_live.push((from, m, came)),
                m => drop(self.take_live(cx, from, &m)?),
            }
        }
        Ok(())
    }

    /// Checks a commit against the member list its author had, and applies it if it does just what that list says.
    fn apply(&mut self, cx: Cx, c: &Commit) -> Result<bool> {
        let list = self.members.list_at(&c.heads);
        let members = &self.members;
        let devices = |d: &Hash| members.device(d).map(|c| c.key.clone());
        let Some(g) = &mut self.group else { return Ok(false) };
        let (state, epoch) = (g.state(), g.epoch());
        let Ok(staged) = g.read_commit(&c.bytes, &devices) else { return Ok(false) };
        let ch = staged.change.clone();
        let inside: HashSet<Hash> = g.members().iter().map(|(_, d)| *d).collect();
        let allowed = list_devices(&list);
        let fair = ch.fingerprint == Some(list.fingerprint())
            && members.list().device(&ch.by).is_some()
            && ch.adds.iter().all(|d| allowed.contains(d))
            && ch.removes.iter().all(|d| !allowed.contains(d) || ch.adds.contains(d))
            && inside.iter().all(|d| allowed.contains(d) || ch.removes.contains(d));
        if !fair {
            // Reading it moved the keys of this epoch on, so go back to before.
            self.group = Some(Group::load(&self.id.0, state)?);
            return Ok(false);
        }
        g.apply(staged)?;
        if g.is_member() && g.epoch() != c.to {
            self.group = Some(Group::load(&self.id.0, state)?);
            return Ok(false);
        }
        let role = list.role(&members.device(&ch.by).map_or(Hash::ZERO, |d| d.person));
        let bytes = Some(c.bytes.clone());
        self.before = Some(Before { state, epoch, role, commit: Hash::of("warble commit", &[&c.bytes]) });
        self.keep_group(cx, |r| {
            let e =
                Epoch { name: c.to, prev: Some(c.from), at: c.at.min(cx.now), heads: c.heads.clone(), commit: bytes };
            Ok(cx.store.save_epoch(r.n, &e)?)
        })?;
        for d in &ch.adds {
            self.welcomes(cx, *d);
        }
        if !ch.adds.is_empty() && !self.pool.is_empty() {
            self.keep_tree(cx)?;
        }
        self.entered(cx, c.to);
        Ok(true)
    }

    /// Two devices changed the keys at the same moment. Everyone picks the same one.
    fn race(&mut self, cx: Cx, from: Hash, c: Commit) -> Result<()> {
        if let Some(g) = &self.group {
            g.sure()?;
        }
        let Some(b) = self.before.take() else { return Ok(()) };
        let list = self.members.list_at(&c.heads);
        let members = &self.members;
        let devices = |d: &Hash| members.device(d).map(|c| c.key.clone());
        let mut old = Group::load(&self.id.0, b.state.clone())?;
        let Ok(staged) = old.read_commit(&c.bytes, &devices) else {
            self.before = Some(b);
            return Ok(());
        };
        let by = staged.change.by;
        let role = list.role(&members.device(&by).map_or(Hash::ZERO, |d| d.person));
        let hash = Hash::of("warble commit", &[&c.bytes]);
        let theirs = (std::cmp::Reverse(role), hash) < (std::cmp::Reverse(b.role), b.commit);
        if !theirs || members.list().device(&by).is_none() {
            self.before = Some(b);
            // Show them the one that won.
            self.hello(cx, Some(from));
            return Ok(());
        }
        // The keys that this device gave itself are gone with its change.
        let renews = self.renewed.is_some() && self.renewed == self.epoch();
        let (mine, line) = (self.group.take(), self.line.clone());
        let mut old = Group::load(&self.id.0, b.state.clone())?;
        old.assume_saved(&mine.as_ref().map(Group::state).unwrap_or_default());
        self.group = Some(old);
        self.line.remove(0);
        if self.apply(cx, &c)? {
            cx.store.drop_epoch(self.n, &line[0])?;
            if renews {
                self.renew_from(cx, cx.now)?;
            }
            self.flood(cx, &Msg::Commits(vec![c]), Some(from), from);
            self.hello_soon(cx);
            // Whoever the losing change let in has to be welcomed again.
            self.due.get_or_insert(cx.tick + GATHER);
            self.go_on(cx)?;
        } else {
            (self.group, self.line, self.before) = (mine, line, Some(b));
        }
        Ok(())
    }

    // ---- being welcomed ----

    fn ask_welcome(&mut self, cx: Cx, peer: Hash) -> Result<()> {
        if !self.is_member(cx.me) || self.has_moved() {
            return Ok(());
        }
        let list = self.list().fingerprint();
        if self.apart.is_some_and(|(l, until, _)| l == list && cx.tick < until) {
            return Ok(());
        }
        // Whoever isn't in the newest epoch either can't let anyone in, and if they are far from it, they won't soon.
        let after = |d: &Hash| {
            let theirs = self.peers.get(d).and_then(|p| p.hello.as_ref()).and_then(|h| h.line.first());
            let lines = self.peers.values().filter_map(|p| p.hello.as_ref()).map(|h| &h.line);
            lines.filter_map(|l| l.iter().position(|e| Some(e) == theirs)).max().unwrap_or(0)
        };
        let big = self.crowded(cx);
        if big && after(&peer) > 0 {
            return Ok(());
        }
        let far = |n: usize| n * self.commit_size() > self.handed();
        let in_vain = big && self.wishes.last().is_some_and(|w| far(after(&w.of)));
        self.wishes.retain(|w| cx.tick - w.asked < WISH_LASTS);
        if self.loads.is_near(cx.tick) {
            return Ok(());
        }
        if let Some(w) = self.wishes.last() {
            // An answer can be on its way for long, and every request costs everyone a change of the keys. It may come from
            // anyone here, behind whatever else they have to send.
            let lag = self.peers.get(&w.of).map_or(0, |p| p.lag(cx.tick)).max(self.slowest(cx).min(OUT_LAG / 3));
            // Only those who had time to answer and didn't make the next one wait longer.
            let silent = self.wishes.iter().filter(|w| !w.gone).count().saturating_sub(1);
            let wait = if w.door { AT_DOOR } else { (10_000 << silent.min(4)) + 3 * lag };
            // Someone else may do better, so they come first.
            if !w.gone && !in_vain && cx.tick < w.asked + wait + if w.of == peer { 1000 } else { 0 } {
                if self.peers.get(&peer).is_some_and(|p| p.echo.is_none() && cx.tick - p.heard >= 1000) {
                    self.ask_echo(cx.tick, peer);
                }
                return Ok(());
            }
        }
        // A new package each time, because each is good for one answer only.
        let Request { ticket, package } = Request::new(cx.me, self.id, cx.now)?;
        if self.wishes.len() == WISHES {
            self.wishes.remove(0);
        }
        self.wishes.push(Wish { ticket, asked: cx.tick, of: peer, gone: false, door: false });
        self.tell_trees();
        self.send(peer, Msg::Package(Box::new(package)));
        Ok(())
    }

    /// Someone who was just let in at a door here asks for the keys. Gives whether they can wait for them there.
    pub fn at_door(&mut self, cx: Cx, device: Hash, p: Signed<Package>) -> bool {
        // They could have one that somebody else made, and that one would be let in anew.
        if p.what.device != device {
            return false;
        }
        let done = self.awake(|r| {
            r.on_package(cx, device, p);
            let waits = r.packages.contains_key(&device);
            r.at_door.insert(device, (waits, cx.tick));
            Ok(waits)
        });
        done.unwrap_or_default()
    }

    /// They don't wait there any more.
    pub fn left_door(&mut self, device: &Hash) {
        if let Some((waits, _)) = self.at_door.get_mut(device) {
            *waits = false;
        }
    }

    /// This device has just come in, and asked for the keys at the door.
    pub fn asked_at_door(&mut self, cx: Cx, r: Request) {
        if !self.is_in() && r.package.what.room == self.id {
            self.wishes.push(Wish { ticket: r.ticket, asked: cx.tick, of: Hash::ZERO, gone: false, door: true });
        }
    }

    /// What came from the door, if anything did. Without it, the others are asked.
    pub fn from_door(&mut self, cx: Cx, keys: Option<Keys>) -> Result<()> {
        self.awake(|r| {
            if let Some(k) = keys {
                r.on_welcome(cx, k.line, k.bytes, None)?;
            }
            r.wishes.iter_mut().filter(|w| w.door).for_each(|w| w.gone = true);
            Ok(())
        })
    }

    /// Keeps the public keys of a big group for those who are let in just now. Gives their names, and those that are new.
    fn keep_tree(&mut self, cx: Cx) -> Result<(Vec<Hash>, Vec<Vec<u8>>)> {
        let Some(g) = self.group.as_ref().filter(|g| g.is_member()) else { return Ok((vec![], vec![])) };
        Ok(self.pool.keep(g.epoch(), g.tree()?, cx.tick))
    }

    /// Says to everyone that this device can put a group's tree together from parts.
    fn tell_trees(&mut self) {
        if self.list().devices().count() <= BIG {
            return;
        }
        let to: Vec<Hash> = self.peers.iter().filter(|(_, p)| !p.trees.1).map(|(d, _)| *d).collect();
        for d in to {
            self.tell_tree(d);
        }
    }

    fn tell_tree(&mut self, to: Hash) {
        if let Some(p) = self.peers.get_mut(&to).filter(|p| !p.trees.1) {
            p.trees.1 = true;
            self.send(to, Msg::Tree(Tree::Can));
        }
    }

    fn on_tree(&mut self, cx: Cx, from: Hash, t: Tree) -> Result<()> {
        match t {
            Tree::Can => {}
            Tree::Welcome { line, bytes, names, new } => {
                let goes_on = |e: &Hash| !self.is_in() || line.iter().skip(1).any(|(l, _)| l == e);
                if self.wishes.is_empty() || line.len() > LINE || !self.epoch().is_none_or(|e| goes_on(&e)) {
                    return Ok(());
                }
                // Whoever was here before has most of it.
                let old = self.group.as_ref().and_then(|g| g.tree().ok()).unwrap_or_default();
                // Each device has two places, and the ones of those who left can still be there.
                let most = (16 * self.list().devices().count()).max(tree::PLACES);
                self.loads.add(from, (line, bytes, names), old.into_iter().chain(new), most, cx.tick);
                self.load(cx)?;
            }
            Tree::Ask { number, names } => {
                if self.epoch().is_some_and(|e| self.pool.epoch != e) {
                    self.keep_tree(cx)?;
                }
                let nodes = self.pool.give(from, &names, cx.tick);
                self.send(from, Msg::Tree(Tree::Nodes { number, nodes }));
            }
            Tree::Nodes { number, nodes } => {
                self.loads.take(from, number, nodes, cx.tick);
                self.load(cx)?;
            }
        }
        Ok(())
    }

    /// Goes on with a welcome whose tree is on its way.
    fn load(&mut self, cx: Cx) -> Result<()> {
        while let Some((from, line, bytes, tree)) = self.loads.whole() {
            let epoch = line.first().map(|(e, _)| *e);
            self.on_welcome(cx, line, bytes, Some(tree))?;
            if epoch.is_some() && self.epoch() == epoch && self.is_in() {
                // Another change may have let this device in once more since then, and only that welcome leads there.
                self.loads.keep(|line| line.iter().skip(1).any(|(e, _)| Some(*e) == epoch));
            } else if self.early_welcome.is_none() {
                self.loads.fail(from);
            }
        }
        let has = |d: &Hash, p: &Peer| p.trees.0 && self.members.list().device(d).is_some();
        let can = self.peers.iter().filter(|(d, p)| has(d, p)).map(|(d, p)| (*d, p.lag(cx.tick)));
        let mut can: Vec<(Hash, i64)> = can.collect();
        can.sort_unstable_by_key(|(d, lag)| (*lag, *d));
        for (d, number, names) in self.loads.ask(&can, cx.tick) {
            self.send(d, Msg::Tree(Tree::Ask { number, names }));
        }
        Ok(())
    }

    fn on_package(&mut self, cx: Cx, from: Hash, p: Signed<Package>) {
        let w = &p.what;
        // Its date comes from the clock of whoever asks, and only they can say how far that is off. Someone who has no link
        // to them takes it as it is. If it is wrong, whoever they asked lets them in. A small difference may only be the way
        // here.
        let mine = cx.now - cx.tick;
        let theirs = self.peers.get(&w.device).and_then(|p| p.clock).filter(|c| c.abs_diff(mine) >= 10_000);
        let made = w.time.saturating_sub(theirs.unwrap_or(mine));
        let known = self.packages.get(&w.device).is_some_and(|(o, at)| o.what.time == w.time || *at >= made)
            || self.welcomed.get(&w.device).is_some_and(|t| *t >= made)
            || self.answered.get(&w.device) == Some(&w.time);
        let near = cx.tick.abs_diff(made) < 10 * 60 * 1000;
        // Whoever has the keys asked before that.
        let has = self.has_these_keys(&w.device);
        if known || has || !near || w.room != self.id || w.device == cx.me.device || !self.is_in() {
            return;
        }
        let Some(card) = self.list().device(&w.device) else {
            // The first one to bring it is the closest to them.
            let same = |(_, _, o): &(Hash, i64, Signed<Package>)| (o.what.device, o.what.time) == (w.device, w.time);
            if !self.early_packages.iter().any(same) && w.package.len() < EARLY_MOST {
                self.early_packages.retain(|(_, _, o)| o.what.device != w.device);
                self.early_packages.truncate(EARLY_ASKS - 1);
                self.early_packages.push((from, cx.tick, p));
            }
            return;
        };
        if p.check(&card.key, Use::Package).is_err() {
            return;
        }
        // Someone else has let them in with it, and their welcome is on its way.
        if self.group.as_ref().is_some_and(|g| g.answered(&w.package)) {
            return;
        }
        self.packages.insert(w.device, (p.clone(), made));
        self.came_from.insert(w.device, (from, cx.tick));
        self.last_asked = cx.tick;
        if let Some(x) = self.peers.get_mut(&from) {
            x.packages.insert(w.device, (w.time, cx.tick, 0));
        }
        self.due.get_or_insert(cx.tick + GATHER);
        // Only one device was asked, so this goes to those who come first when it is about who makes the commit.
        for d in self.ahead(cx).unwrap_or_default().into_iter().take(FIRST).filter(|d| *d != from) {
            self.tell_package(cx, d, w.device);
        }
    }

    fn on_welcome(&mut self, cx: Cx, line: Line, bytes: Vec<u8>, tree: Option<Vec<Node>>) -> Result<()> {
        if self.wishes.is_empty() || line.len() > LINE || line.iter().any(|(_, heads)| heads.len() > HEADS) {
            return Ok(());
        }
        let Some((epoch, heads)) = line.first().cloned() else { return Ok(()) };
        // Whoever has the keys already only goes on from there, never back or elsewhere.
        if self.is_in() && !line[1..].iter().any(|(e, _)| Some(*e) == self.epoch()) {
            return Ok(());
        }
        if !heads.iter().all(|h| self.members.has(h)) {
            self.early_welcome = Some((line, bytes, tree));
            self.hello(cx, None);
            return Ok(());
        }
        let list = self.members.list_at(&heads);
        let members = &self.members;
        let devices = |d: &Hash| members.device(d).map(|c| c.key.clone());
        let apart = Cell::new(false);
        let allowed = |who: &[Hash], print: Option<Hash>| {
            let allowed = list_devices(&list);
            if who.iter().all(|d| allowed.contains(d)) && print == Some(list.fingerprint()) {
                Ok(())
            } else {
                apart.set(true);
                Err(warble_crypto::Error::Refused("the welcome does not go with the member list"))
            }
        };
        // It can answer any of the requests, and the newest is the likeliest.
        let joined = self.wishes.iter().rev().find_map(|w| {
            let g = Group::join_with(&self.id.0, w.ticket.clone(), &bytes, tree.as_deref(), &devices, allowed).ok()?;
            (g.epoch() == epoch).then_some((g, w.asked))
        });
        let Some((mut g, asked)) = joined else {
            if apart.get() {
                self.read_apart(cx);
            }
            return Ok(());
        };
        // Newer requests can still be answered by someone who doesn't know of this answer, and so can this one. But
        // nobody has to wait for that.
        self.wishes.retain(|w| w.asked >= asked);
        self.wishes[0].gone = true;
        cx.store.together(|| -> Result<()> {
            cx.store.clear_group(self.n)?;
            cx.store.save_group(self.n, &g.changes()?)?;
            for (i, (name, heads)) in line.iter().enumerate().rev() {
                let prev = line.get(i + 1).map(|(e, _)| *e);
                let e = Epoch { name: *name, prev, at: cx.now, heads: heads.clone(), commit: None };
                cx.store.save_epoch(self.n, &e)?;
            }
            Ok(())
        })?;
        g.saved();
        // Whoever is in there has the keys, too. An answer to what they asked before would only take them away again. But
        // someone whose last word is that they have none is in there only as they were before. They still wait, and may
        // have asked no one else. If they have some by now, they say so soon.
        for (_, d) in g.members() {
            if !self.peers.get(d).and_then(|p| p.hello.as_ref()).is_some_and(|h| h.line.is_empty()) {
                self.packages.remove(d);
            }
        }
        self.group = Some(g);
        self.before = None;
        self.lost = false;
        self.line = line[1..].iter().map(|(e, _)| *e).collect();
        self.entered(cx, epoch);
        self.has_new_keys(cx)?;
        self.let_go(cx)?;
        self.hello(cx, None);
        self.go_on(cx)?;
        Ok(())
    }

    /// Someone let this device in, but they read the member list in another way, as other versions of Warble may do. Each
    /// try costs everyone a change of the keys, so it is left at that for a while, unless the list changes.
    fn read_apart(&mut self, cx: Cx) {
        let list = self.list().fingerprint();
        let times = self.apart.filter(|(l, ..)| *l == list).map_or(0, |(.., times)| times + 1);
        if times == 0 {
            tracing::info!(
                "room {}: others read the member list in another way, so they can't let this device in",
                self.id.short()
            );
        }
        self.apart = Some((list, cx.tick + (APART << times.min(6)), times));
        self.wishes.clear();
        self.event(Event::Apart);
    }

    /// Whether the others can't let this device in, because they read the member list in another way.
    pub fn is_apart(&self) -> bool {
        self.apart.is_some_and(|(l, ..)| l == self.list().fingerprint())
    }

    // ---- a room that split ----

    /// Whether this device was taken out since its keys were made, also when it is back by now. The others go on without
    /// these keys, so whoever is let in with them ends up in a room of their own.
    fn is_left_behind(&self, cx: Cx) -> Result<bool> {
        let (Some(out), Some(mine)) = (self.list().ends.get(&cx.me.device), self.epoch()) else { return Ok(false) };
        if !self.is_member(cx.me) {
            return Ok(false);
        }
        let then = cx.store.epoch(self.n, &mine)?.map(|e| e.heads);
        Ok(then.is_some_and(|heads| !self.members.before(&heads).contains(out)))
    }

    /// Gives up the keys from before this device was taken out, and waits to be let in like anyone who comes.
    fn let_go(&mut self, cx: Cx) -> Result<()> {
        if !self.lost && self.is_left_behind(cx)? {
            self.lost = true;
            self.before = None;
        }
        Ok(())
    }

    fn on_notes(&mut self, cx: Cx, from: Hash, notes: Vec<Signed<Note>>) -> Result<()> {
        let mut new = vec![];
        for s in notes.into_iter().take(1000) {
            let n = &s.what;
            if let Some(p) = self.peers.get_mut(&from).filter(|_| self.members.device(&n.device).is_some()) {
                p.notes.insert(n.device, (n.time, cx.tick));
            }
            if n.room != self.id || n.time > cx.now + AHEAD {
                continue;
            }
            if self.notes.get(&n.device).is_some_and(|o| o.what.time >= n.time) {
                continue;
            }
            let Some(key) = self.members.device(&n.device).map(|d| d.key.clone()) else { continue };
            if s.check(&key, Use::Epoch).is_err() {
                continue;
            }
            cx.store.save_note(self.n, &n.device, &s)?;
            // Someone has settled into this epoch, so it is no longer a race.
            if Some(n.epoch) == self.epoch() {
                self.before = None;
            }
            self.notes.insert(n.device, s.clone());
            new.push(s);
        }
        if !new.is_empty() {
            // Whoever is linked to the one who wrote it gets it from there.
            let by = if let [n] = &new[..] { n.what.device } else { from };
            self.flood(cx, &Msg::Notes(new), Some(from), by);
            if self.peers.values().any(|p| p.hello.as_ref().is_some_and(|h| self.is_split_from(h))) {
                self.tell_the_other_half(cx);
            }
        }
        if let Some(h) = self.peers.get(&from).and_then(|p| p.hello.clone())
            && h.heads == self.members.heads()
            && h.line.first().is_some_and(|e| !self.line.contains(e))
            && !self.epoch().is_some_and(|e| h.line.contains(&e))
        {
            self.mend(cx, from, &h.line)?;
        }
        Ok(())
    }

    /// Works out which half of the room goes on, this one or a peer's. Both sides get the same answer, because it depends
    /// only on signed notes and on the roles from before the split.
    fn mend(&mut self, cx: Cx, peer: Hash, theirs: &[Hash]) -> Result<()> {
        if self.list().devices().count() > BIG {
            // Most of them only say now that they have the keys of their half.
            let since = self.split.filter(|(_, last)| cx.tick - last < NEWS).map_or(cx.tick, |(since, _)| since);
            self.split = Some((since, cx.tick));
            if cx.tick - since < NOTES_SETTLE + 3 * self.slowest(cx) {
                self.hello_due.get_or_insert(cx.tick + NOTES_SETTLE);
                return Ok(());
            }
        }
        let (root, then) = self.before_split(cx)?;
        let (mine, other) = (self.score(&self.line, root, &then), self.score(theirs, root, &then));
        let (Some(mine), Some(other)) = (mine, other) else { return Ok(()) };
        if mine.people + other.people == 0 && cx.tick - self.entered < RACE + 3 * self.slowest(cx) + 2000 {
            // Nobody has settled into either half yet, so it is too early to say.
            self.hello_due.get_or_insert(cx.tick + 3000);
            return Ok(());
        }
        if mine < other && !self.lost {
            self.lost = true;
            self.before = None;
            self.ask_welcome(cx, peer)?;
            self.hello(cx, None);
        }
        Ok(())
    }

    /// The parts that the room is in here, as far as linked devices with the same changes tell.
    fn parts(&self) -> Vec<&[Hash]> {
        let heads = self.members.heads();
        let known = self.peers.values().filter_map(|p| p.hello.as_ref()).filter(|h| h.heads == heads);
        known.map(|h| if h.line.is_empty() { &h.was[..] } else { &h.line[..] }).filter(|l| !l.is_empty()).collect()
    }

    /// The epoch before the oldest split, and the member list in it. Three parts or more are all judged by that one, so
    /// that there is always one clear winner.
    fn before_split(&self, cx: Cx) -> Result<(Option<Hash>, List)> {
        let shared = |l: &[Hash]| self.line.iter().position(|e| l.contains(e));
        let oldest = self.parts().into_iter().map(|l| shared(l).unwrap_or(usize::MAX)).max();
        let root = oldest.and_then(|i| self.line.get(i)).copied();
        let list = match root {
            Some(e) => cx.store.epoch(self.n, &e)?.map(|e| self.members.list_at(&e.heads)),
            None => None,
        };
        Ok((root, list.unwrap_or_else(|| (**self.list()).clone())))
    }

    fn score(&self, line: &[Hash], root: Option<Hash>, then: &List) -> Option<Score> {
        let half: HashSet<&Hash> = line.iter().take_while(|e| Some(**e) != root).collect();
        let now = self.list();
        let mut owner = None;
        let (mut admins, mut people) = (HashSet::new(), HashSet::new());
        for n in self.notes.values().map(|s| &s.what).filter(|n| half.contains(&n.epoch)) {
            // Only people from before the split count, and nobody who was removed since.
            let Some(who) = then.owner_of(&n.device).filter(|w| now.members.contains_key(*w)) else { continue };
            people.insert(*who);
            match then.role(who) {
                Some(Role::Owner) => owner = owner.max(Some(n.time)),
                Some(Role::Admin) => {
                    admins.insert(*who);
                }
                _ => {}
            }
        }
        // The lower name breaks a tie.
        let name = std::cmp::Reverse(*line.first()?);
        Some(Score { owner, admins: admins.len(), people: people.len(), name })
    }

    /// Whether this device gave way to another part of the room, and that one is gone. It may have done so before it had
    /// heard of every note. Then those who have the keys go on from here, and it only has to catch up with them. They count
    /// it as one of them, so nobody would think of letting it in.
    fn goes_on_after_all(&self, cx: Cx) -> Result<bool> {
        let (true, Some(mine)) = (self.lost, self.epoch()) else { return Ok(false) };
        let list = self.list();
        let here = self.peers.iter().filter(|(d, _)| list.device(d).is_some()).filter_map(|(_, p)| p.hello.as_ref());
        let mut theirs = here.filter(|h| !h.line.is_empty()).peekable();
        // They may know of a removal that this device hasn't heard of yet.
        let all = theirs.peek().is_some()
            && theirs.all(|h| h.line.contains(&mine) && h.heads.iter().all(|c| self.members.has(c)));
        Ok(all && self.is_member(cx.me) && !self.is_left_behind(cx)?)
    }

    /// Takes its part of a room that split for the one that lost. Tests use this.
    pub fn give_way(&mut self) {
        self.lost = true;
    }

    /// If each part gave way to another before they had all met, nobody is left who could welcome anyone. Then the best
    /// of the parts that are here goes on after all.
    fn unstick(&mut self, cx: Cx) -> Result<()> {
        if self.goes_on_after_all(cx)? {
            self.lost = false;
            self.wishes.clear();
            self.hello(cx, None);
        }
        let alive = self.peers.values().any(|p| p.hello.as_ref().is_some_and(|h| !h.line.is_empty()));
        // Someone who isn't linked may have the keys that count.
        let all = self.list().devices().all(|(d, _)| *d == cx.me.device || self.peers.contains_key(d));
        let waits = self.lost && !all && self.is_left_behind(cx)?;
        if !self.lost || alive || waits {
            self.stuck = None;
            return Ok(());
        }
        if cx.tick - *self.stuck.get_or_insert(cx.tick) < 4000 {
            return Ok(());
        }
        self.stuck = None;
        let (root, then) = self.before_split(cx)?;
        let mine = self.score(&self.line, root, &then);
        if self.parts().into_iter().all(|l| self.score(l, root, &then) <= mine) {
            self.lost = false;
            self.wishes.clear();
            self.hello(cx, None);
        } else {
            self.tell_the_other_half(cx);
        }
        Ok(())
    }

    /// Someone who goes on with new keys of their own waits for the others to let them in. If the last of those left or
    /// starts over as well, nobody has the keys of the room any more, and everyone would wait forever. Then one of those
    /// who are here begins with new ones. If someone who is away still has the old ones, the room has split, and mends as
    /// soon as they are back.
    fn start_if_nobody_can(&mut self, cx: Cx) -> Result<()> {
        let list = self.list().clone();
        let rank = |d: &Hash| list.owner_of(d).and_then(|w| list.role(w)).map(|r| (std::cmp::Reverse(r), *d));
        let me = rank(&cx.me.device).filter(|_| !self.is_in() && !self.lost && !self.has_moved());
        let Some(me) = me else {
            (self.keyless, self.former) = (None, None);
            return Ok(());
        };
        let here: Vec<_> = self.peers.iter().filter(|(d, _)| list.device(d).is_some()).collect();
        let hello = |p: &Peer, what: fn(&Hello) -> bool| p.hello.as_ref().is_some_and(what);
        if here.iter().any(|(_, p)| hello(p, |h| !h.line.is_empty())) {
            (self.keyless, self.former) = (None, None);
            return Ok(());
        }
        // That one is out, so they don't say what they have.
        if here.iter().any(|(_, p)| p.former) {
            let (since, last) = self.former.filter(|(_, last)| cx.tick - last < 2 * FORMER).unwrap_or((cx.tick, 0));
            self.former = Some((since, last.max(cx.tick)));
            if cx.tick - since < FORMER {
                self.keyless = None;
                return Ok(());
            }
        }
        let none = here.iter().filter(|(_, p)| p.former || hello(p, |h| h.was.is_empty())).count();
        let all = none + 1 == list.devices().count();
        if none == 0 && !all {
            // Whoever comes next may have the keys, and until then nobody is here to talk to.
            self.keyless = None;
            return Ok(());
        }
        let ahead = here.iter().filter(|(d, _)| rank(d).is_some_and(|r| r < me)).count() as i64;
        // Over a slow line, it can take a while until someone says whether they have the keys.
        let wait = if all { 3000 } else { KEYLESS + 3 * self.slowest(cx) } + ahead * TURN;
        if cx.tick - *self.keyless.get_or_insert(cx.tick) >= wait {
            tracing::info!("room {}: nobody here has its keys, so it goes on with new ones", self.id.short());
            self.keyless = None;
            self.start_over(cx, true)?;
        }
        Ok(())
    }

    // ---- step 3: the messages ----

    /// Takes in a message that goes round, and sends it on. Gives back whether it is a real one, also if it was here before.
    fn take_live(&mut self, cx: Cx, from: Hash, m: &Msg) -> Result<bool> {
        let Msg::Live { epoch, by, bytes } = m else { return Ok(false) };
        let opened = Hash::of("warble opened", &[&pack(m)]);
        if self.seen.contains(&opened) {
            return Ok(true);
        }
        if !self.on_live(cx, from, *epoch, bytes)? {
            return Ok(false);
        }
        self.mark(opened);
        self.flood(cx, m, Some(from), *by);
        Ok(true)
    }

    /// Keeps a message until the keys for it are here.
    fn keep_early_live(&mut self, now: i64, from: Hash, m: Msg, came: i64) {
        let size = |m: &Msg| match m {
            Msg::Live { bytes, .. } => bytes.len(),
            Msg::Pass { msg, .. } => match &**msg {
                Msg::Live { bytes, .. } => bytes.len(),
                _ => 0,
            },
            _ => 0,
        };
        self.early_live.retain(|(.., came)| now - came < WAITS);
        // Nobody takes up the room that others need.
        let all: usize = self.early_live.iter().map(|(_, m, _)| size(m)).sum();
        let theirs: usize = self.early_live.iter().filter(|(d, ..)| *d == from).map(|(_, m, _)| size(m)).sum();
        let new = size(&m);
        if self.early_live.len() < EARLY && all + new <= EARLY_BYTES && theirs + new <= EARLY_BYTES / 4 {
            self.early_live.push((from, m, came));
        }
    }

    /// Reads a message for everyone. Gives back whether to pass it on.
    fn on_live(&mut self, cx: Cx, from: Hash, epoch: Hash, bytes: &[u8]) -> Result<bool> {
        let current = Some(epoch) == self.epoch();
        if !current && !self.line.contains(&epoch) {
            return Ok(false);
        }
        let Some(g) = &mut self.group else { return Ok(false) };
        let Ok(m) = g.open(bytes) else { return Ok(false) };
        self.keep_group(cx, |_| Ok(()))?;
        if self.list().device(&m.from).is_none() {
            return Ok(false);
        }
        match unpack_open::<Live>(&m.text) {
            Ok(Live::Signal(bytes)) => self.event(Event::Signal { from: m.from, bytes, signed: true }),
            Ok(Live::Op { item, sig }) => {
                if item.link.by != m.from || item.link.by == cx.me.device || !item.is_sound() {
                    return Ok(false);
                }
                let key = self.members.device(&m.from).map(|d| d.key.clone());
                let hash = item.link.hash();
                if key.is_none_or(|k| k.check(Use::Operation, &hash.0, &sig).is_err()) {
                    return Ok(false);
                }
                let place = item.link.place;
                let items = [item];
                let fits = cx.store.together(|| self.fit(cx, &items, Some(&sig), true))?;
                self.keep_beside(cx, from, m.from, &items, Some(&sig))?;
                if fits {
                    let end = self.chains.get(&m.from).and_then(Chain::end);
                    if end == Some(place) {
                        let to = if self.peers.contains_key(&m.from) { m.from } else { from };
                        self.send(to, Msg::Got { device: m.from, place });
                    }
                    self.fill(cx, from, m.from, place)?;
                }
            }
            // From a newer version. It still goes round.
            Err(_) => {}
        }
        Ok(true)
    }

    /// The newest stretch of a chain that is missing here up to `top` and would count.
    fn gap(&mut self, device: Hash, mut top: u64) -> Option<(u64, u64)> {
        if self.list().device(&device).is_none()
            && let Some((end, _)) = self.list().last.get(&device)
        {
            top = top.min(end.checked_sub(1)?);
        }
        let c = self.chains.entry(device).or_default();
        c.gap(c.clash.map_or(top, |p| p.min(top)))
    }

    /// Asks for what is missing in a chain.
    fn fill(&mut self, cx: Cx, from: Hash, device: Hash, top: u64) -> Result<()> {
        let Some(gap) = self.gap(device, top) else { return Ok(()) };
        self.want(cx, from, vec![(device, gap.0, gap.1)])
    }

    fn want(&mut self, cx: Cx, from: Hash, list: Vec<(Hash, u64, u64)>) -> Result<()> {
        // One device at a time is asked for the same chain, unless it takes too long.
        let busy =
            |d: &Hash| self.peers.iter().any(|(p, x)| *p != from && x.asked.get(d).is_some_and(|t| cx.tick - t < 5000));
        let vain =
            |(d, lo, hi): &(Hash, u64, u64)| self.peers.get(&from).is_some_and(|p| p.vain.get(d) == Some(&(*lo, *hi)));
        let list: Vec<_> = list.into_iter().filter(|l| !busy(&l.0) && !vain(l)).collect();
        if list.is_empty() {
            return Ok(());
        }
        if let Some(p) = self.peers.get_mut(&from) {
            p.asked.extend(list.iter().map(|(d, ..)| (*d, cx.tick)));
        }
        self.send_history(from, &History::Want(list))
    }

    fn on_history(&mut self, cx: Cx, from: Hash, h: History) -> Result<()> {
        match h {
            History::Sum(theirs) => {
                let mine = self.sum(&self.tops());
                if theirs == mine {
                    if let Some(end) = self.chains.get(&cx.me.device).and_then(Chain::end) {
                        self.reached(cx, from, end)?;
                    }
                    self.ask_for_holes(cx, from)?;
                } else if self.peers.get(&from).is_some_and(|p| p.fine == Some((theirs, mine))) {
                    return Ok(());
                }
                if let Some(p) = self.peers.get_mut(&from) {
                    p.other = Some(theirs).filter(|t| *t != mine);
                }
                self.compare(cx)?;
            }
            History::Which(theirs) => {
                let tops = self.tops();
                let mine = self.sum(&tops);
                let what = if mine == theirs { History::Sum(mine) } else { History::Have { tops, holes: vec![] } };
                self.send_history(from, &what)?;
            }
            History::Have { tops, holes } => {
                let mut want: Vec<(Hash, u64, u64)> = vec![];
                let theirs = self.sum(&tops);
                for (device, place, hash) in tops.into_iter().take(5000) {
                    if place > i64::MAX as u64 - 1 || self.members.device(&device).is_none() {
                        continue;
                    }
                    // Whoever is asked for a chain also gives the other ways it went.
                    if want.iter().any(|w| w.0 == device && w.2 >= place) {
                        continue;
                    }
                    let own = device == cx.me.device;
                    let known = self.past.filter(|_| own).map(|(e, _)| e);
                    if own {
                        self.reached(cx, from, place)?;
                    }
                    if let Some(p) = self.peers.get_mut(&from) {
                        p.lacks.remove(&device);
                    }
                    let c = self.chains.entry(device).or_default();
                    let (end, clash) = (c.end(), c.clash.is_some());
                    if let Some((lo, hi)) = self.gap(device, place) {
                        want.push((device, lo, hi));
                    } else if clash {
                        let whole = self.followed.get(&device) == Some(&hash)
                            || self.ways.iter().any(|w| w.whole && w.top == hash);
                        if whole || !self.has_clash(&device) {
                            continue;
                        }
                        match self.follow(cx, device, place, hash)? {
                            Back::Lost(p) => want.push((device, p.saturating_sub(BESIDE), p)),
                            Back::Whole(p) if self.chains.get(&device).is_some_and(|c| c.top == Some(hash)) => {
                                self.is_whole(cx, device, p)?;
                            }
                            _ => {}
                        }
                        continue;
                    } else if cx.store.at_place(self.n, &device, place)?.is_some_and(|(h, _)| h != hash) {
                        // The same place, but something else stands there. Ask for theirs with its signature.
                        want.push((device, place, place));
                    }
                    if own && end.max(known).is_none_or(|e| place > e) {
                        self.event(Event::SetBack);
                    }
                }
                if !want.is_empty() {
                    self.want(cx, from, want)?;
                } else if holes.is_empty() {
                    let mine = self.sum(&self.tops());
                    if let Some(p) = self.peers.get_mut(&from) {
                        p.fine = Some((theirs, mine));
                    }
                }
                let mut out = vec![];
                let seer = self.sees(from);
                for h in holes.into_iter().take(1000) {
                    if let (Some(i), Some(since)) = (self.item(cx, &h)?, &seer)
                        && (i.link.at.ms >= since.ms || since.from.is_some())
                        && self.first_for(cx, &i.link.by, since)?.0.is_some_and(|p| i.link.place >= p)
                        && let Some(b) = i.body
                    {
                        out.push((h, b));
                    }
                }
                if !out.is_empty() {
                    self.send_history(from, &History::Bodies(out))?;
                }
                self.ask_for_holes(cx, from)?;
            }
            History::Want(list) => {
                let Some(since) = self.sees(from) else { return Ok(()) };
                for (device, lo, hi) in list.into_iter().take(5000) {
                    // Without an answer they would wait for it, and ask nobody else meanwhile.
                    let nothing = Stretch { device, items: vec![], sig: None, floor: false, top: hi };
                    let s = self.stretch(cx, device, lo, hi, &since)?.unwrap_or(nothing);
                    self.send_history(from, &History::Run(Box::new(s)))?;
                    for s in self.other_ways(cx, device, lo, hi, &since)? {
                        self.send_history(from, &History::Run(Box::new(s)))?;
                    }
                }
            }
            History::Run(s) => self.on_run(cx, from, *s)?,
            History::Bodies(list) => {
                let mut new = vec![];
                for (h, body) in list {
                    if let Some(op) = cx.store.op(self.n, &h)?.filter(|o| o.what.is_none())
                        && body_hash(&body) == op.link.body
                    {
                        let item = Item { link: op.link, body: Some(body) };
                        if cx.store.is_hidden(self.n, &h)? {
                            continue;
                        }
                        if cx.store.is_about_hidden(self.n, &item)? {
                            self.keep(cx, &item, None, item.link.at.ms, false, true)?;
                            cx.store.hide(self.n, &h)?;
                            continue;
                        }
                        if cx.store.is_gone(self.n, &item)? {
                            cx.store.bury(self.n, &h)?;
                            continue;
                        }
                        self.keep(cx, &item, None, item.link.at.ms, false, true)?;
                        new.push(h);
                    }
                }
                if !new.is_empty() {
                    self.event(Event::Ops(new));
                }
            }
        }
        Ok(())
    }

    /// Asks a peer for the texts that are missing here.
    fn ask_for_holes(&mut self, cx: Cx, from: Hash) -> Result<()> {
        let mine = cx.store.holes(self.n, 200)?;
        if !mine.is_empty() && self.peers.get(&from).is_some_and(|p| !p.asked.contains_key(&Hash::ZERO)) {
            self.peers.get_mut(&from).expect("they are here").asked.insert(Hash::ZERO, cx.tick);
            self.send_history(from, &History::Have { tops: vec![], holes: mine })?;
        }
        Ok(())
    }

    fn item(&self, cx: Cx, h: &Hash) -> Result<Option<Item>> {
        let Some(op) = cx.store.op(self.n, h)? else { return Ok(None) };
        let l = op.link;
        Ok(cx.store.stretch(self.n, &l.by, l.place, l.place, 100)?.into_iter().find(|i| i.link.hash() == *h))
    }

    /// From when on a device may see what was said. In a direct message both have been there from the start, and what one
    /// of them wrote before that was meant for the other.
    fn sees(&self, device: Hash) -> Option<Since> {
        let list = self.list();
        let m = list.owner_of(&device).and_then(|p| list.members.get(p))?;
        Some(if list.is_direct() { Since::default() } else { self.real(&m.from).clone() })
    }

    /// Whether the chain of a device has this at that place, if it can be told from what is here.
    fn stands(&self, store: &Store, device: &Hash, place: u64, hash: &Hash) -> Result<Option<bool>> {
        if let Some((h, _)) = store.at_place(self.n, device, place)? {
            return Ok(Some(h == *hash));
        }
        Ok(store.at_place(self.n, device, place + 1)?.map(|(_, l)| l.prev == *hash))
    }

    /// When that was as far as this device can tell, if whoever let them in gave it a date that can't be right.
    fn real<'a>(&'a self, since: &'a Since) -> &'a Since {
        if since.change == self.id {
            return &START;
        }
        self.far.get(&since.change).filter(|(ms, _)| *ms == since.ms).map_or(since, |(_, s)| s)
    }

    /// Whether something was there already when someone came in, although it may be dated later. Where nothing can tell, it
    /// counts as if it was.
    pub fn had(&self, store: &Store, since: &Since, l: &Link) -> bool {
        let real = self.real(since);
        match &real.from {
            Some(from) => self.place_from(real, from, &l.by).is_none_or(|p| l.place < p),
            None => self.was_there(store, real, l),
        }
    }

    /// From where on what a device says is for someone who was let in while this computer's clock was far ahead. Whoever
    /// came in with them or after them, and for the first time, has said everything after that.
    fn place_from(&self, since: &Since, from: &BTreeMap<Hash, u64>, device: &Hash) -> Option<u64> {
        let later = || {
            let (ms, _) = self.far.get(&since.change)?;
            let list = self.list();
            let joined = &list.members.get(list.owner_of(device)?)?.joined;
            (joined.ms >= *ms && !list.last.contains_key(device) && self.knew(joined.change, since.change)).then_some(0)
        };
        from.get(device).copied().or_else(later)
    }

    /// Whether whoever made a change of the member list had another one then.
    fn knew(&self, change: Hash, of: Hash) -> bool {
        let known = || self.members.before(&[change]).contains(&of);
        *self.knew.borrow_mut().entry((change, of)).or_insert_with(known)
    }

    /// Something that another device has said only just now is for everyone who is here, and so is what it says after that.
    fn note_from(&mut self, cx: Cx, l: &Link) -> Result<()> {
        if self.far.values().all(|(_, s)| s.from.is_none()) || l.said().abs_diff(cx.now) > CLOCK_SET as u64 {
            return Ok(());
        }
        let mut new = false;
        for (_, s) in self.far.values_mut() {
            if let Some(from) = &mut s.from
                && l.said() >= s.ms
                && !from.contains_key(&l.by)
            {
                Arc::make_mut(from).insert(l.by, l.place);
                new = true;
            }
        }
        if new { save_far(cx, self.n, &self.far) } else { Ok(()) }
    }

    fn was_there(&self, store: &Store, since: &Since, l: &Link) -> bool {
        since.ends.get(&l.by).is_some_and(|(place, hash)| {
            l.place <= *place && matches!(self.stands(store, &l.by, *place, hash), Ok(Some(true)))
        })
    }

    /// Whether something was said before someone came in.
    pub fn is_before(&self, store: &Store, since: &Since, l: &Link) -> bool {
        l.at.ms < self.real(since).ms || self.had(store, since, l)
    }

    /// Whether a device said something while it wasn't in the room, whether it knew that or not. That counts for nobody, even
    /// if it is let back in.
    pub fn was_out(&self, store: &Store, l: &Link) -> bool {
        let list = self.list();
        list.last.get(&l.by).is_some_and(|(end, _)| l.place >= *end)
            && list
                .owner_of(&l.by)
                .and_then(|p| list.members.get(p))
                .is_none_or(|m| self.is_before(store, &m.joined, l))
    }

    /// The first place of a chain that is for someone, if there is any yet, and whether nothing before it can be. The
    /// date of something says when it was said, unless whoever let them in knew better.
    fn first_for(&self, cx: Cx, device: &Hash, since: &Since) -> Result<(Option<u64>, bool)> {
        let after = match since.ends.get(device).filter(|_| since.from.is_none()) {
            Some((place, hash)) => match self.stands(cx.store, device, *place, hash)? {
                Some(true) => Some(place + 1),
                Some(false) => None,
                // That should get here soon, and then it is known what is for them. It may also be made up, though.
                None if cx.now.abs_diff(since.said) < UNKNOWN as u64 => return Ok((None, false)),
                None => None,
            },
            None => None,
        };
        if since.ms <= 0 {
            return Ok((after.or(Some(0)), true));
        }
        let (after, ms) = match &since.from {
            // What can't be told is left to others.
            Some(from) => match self.place_from(since, from, device) {
                Some(p) => (Some(p), i64::MIN),
                None => return Ok((None, false)),
            },
            None => (after, since.ms),
        };
        let first = cx.store.first_since(self.n, device, after.unwrap_or(0), ms)?;
        // Otherwise, this device has to have the one before it, which is older then.
        let sure = first.is_none_or(|p| {
            p == 0 || after == Some(p) || matches!(cx.store.at_place(self.n, device, p - 1), Ok(Some(_)))
        });
        Ok((first, sure))
    }

    /// Gathers places of a chain for someone who asked, newest first until the piece is big enough.
    fn stretch(&self, cx: Cx, device: Hash, lo: u64, hi: u64, since: &Since) -> Result<Option<Stretch>> {
        let Some(c) = self.chains.get(&device) else { return Ok(None) };
        let Some(&(a, b)) = c.parts.iter().rev().find(|(a, _)| *a <= hi) else { return Ok(None) };
        let (hi, lo) = (hi.min(b), lo.max(a));
        if hi < lo {
            return Ok(None);
        }
        let (first, sure) = self.first_for(cx, &device, since)?;
        let start = first.unwrap_or(u64::MAX);
        let most = if c.end() == Some(hi) { NEWEST } else { PIECE };
        let (mut items, mut size) = (vec![], 0);
        // More than one operation can claim a place after a clash. Only those of one way travel together.
        let mut next = match (c.end(), c.top) {
            (Some(end), Some(top)) if c.clash.is_some() => self.stands_at(cx, (end, top), hi)?,
            _ => None,
        };
        for i in cx.store.stretch(self.n, &device, lo.max(start.min(i64::MAX as u64)), hi, 2000)? {
            if next.is_some_and(|h| h != i.link.hash()) {
                continue;
            }
            next = Some(i.link.prev);
            size += 300 + i.body.as_ref().map_or(0, |b| b.len());
            items.push(i);
            if size > most {
                break;
            }
        }
        items.reverse();
        // The other way may have something newer in an earlier place.
        let early = items.iter().take_while(|i| since.ms > 0 && i.link.at.ms < since.ms).count();
        items.drain(..early);
        let floor = sure && (early > 0 || items.first().map_or(start > lo, |i| i.link.place <= start));
        let sig = c.sig.clone().filter(|_| c.end() == Some(hi));
        Ok(Some(Stretch { device, items, sig, floor: floor && start > 0, top: hi }))
    }

    fn on_run(&mut self, cx: Cx, from: Hash, s: Stretch) -> Result<()> {
        let asked = self.peers.get_mut(&from).is_some_and(|p| p.asked.remove(&s.device).is_some());
        let Some(card) = self.members.device(&s.device) else { return Ok(()) };
        let key = card.key.clone();
        if s.items.is_empty() {
            // Whatever comes later in the chain may still be for this device.
            let floor = self.chains.get(&s.device).map_or(0, |c| c.floor);
            if s.floor && asked && s.top >= floor && s.top < i64::MAX as u64 {
                self.set_floor(cx, s.device, s.top + 1)?;
            } else if !s.floor && asked {
                self.ask_another(cx, from, s.device, s.top)?;
            }
            return Ok(());
        }
        if !self.sound(cx, &key, &s)? {
            return Ok(());
        }
        let (first, last) = (s.items[0].link.place, s.items[s.items.len() - 1].link.place);
        let top = self.chains.get(&s.device).and_then(Chain::end).unwrap_or(0).max(last);
        let parts = |r: &Self| r.chains.get(&s.device).map(|c| c.parts.clone()).unwrap_or_default();
        let had = parts(self);
        let fits = cx.store.together(|| self.fit(cx, &s.items, s.sig.as_ref(), false))?;
        self.keep_beside(cx, from, s.device, &s.items, s.sig.as_ref())?;
        if !fits {
            return Ok(());
        }
        if s.floor {
            self.set_floor(cx, s.device, first)?;
        }
        if parts(self) == had {
            // Nothing in it was new here. If it is still missing, it doesn't count.
            return match self.gap(s.device, top) {
                Some(g) if first <= g.1 && last >= g.0 => {
                    if let Some(p) = self.peers.get_mut(&from) {
                        p.vain.insert(s.device, g);
                    }
                    Ok(())
                }
                _ => self.fill(cx, from, s.device, top),
            };
        }
        let end = self.chains.get(&s.device).and_then(Chain::end).unwrap_or(0);
        self.send(from, Msg::Got { device: s.device, place: end });
        // The others may lack it too.
        self.calm = 0;
        self.have_due = Some(self.have_due.unwrap_or(i64::MAX).min(cx.tick + 300));
        self.fill(cx, from, s.device, top)
    }

    /// They don't have what is missing in a chain, so someone else is asked who hasn't said that. Whoever it is from comes
    /// first.
    fn ask_another(&mut self, cx: Cx, from: Hash, device: Hash, top: u64) -> Result<()> {
        let Some(gap) = self.gap(device, top) else { return Ok(()) };
        if let Some(p) = self.peers.get_mut(&from) {
            p.lacks.insert(device, gap);
        }
        let mine = self.epoch();
        let may = |(d, p): &(&Hash, &Peer)| {
            self.list().device(d).is_some()
                && p.hello.as_ref().is_some_and(|h| h.line.first() == mine.as_ref())
                && ![p.lacks.get(&device), p.vain.get(&device)].contains(&Some(&gap))
        };
        let next = self.peers.iter().filter(may).map(|(d, _)| *d).max_by_key(|d| *d == device);
        next.map_or(Ok(()), |d| self.want(cx, d, vec![(device, gap.0, gap.1)]))
    }

    fn set_floor(&mut self, cx: Cx, device: Hash, place: u64) -> Result<()> {
        let c = self.chains.entry(device).or_default();
        c.floor = place;
        Ok(cx.store.save_chain(self.n, &device, c)?)
    }

    /// Lets go of the room's keys, for a device that goes on under a new name. Another device welcomes it again, or it
    /// starts over by itself if it is the only one there.
    pub fn begin_again(&mut self, cx: Cx) -> Result<()> {
        let alone = self.list().devices().all(|(d, _)| *d == cx.me.device) && self.is_member(cx.me);
        self.awake(|r| r.start_over(cx, alone))
    }

    /// Lets go of the room's keys, and makes new ones if nobody else has any.
    fn start_over(&mut self, cx: Cx, new: bool) -> Result<()> {
        // All of it or nothing, or the room could be left without keys and with nobody to ask for new ones.
        let group = cx.store.together(|| {
            cx.store.clear_group(self.n)?;
            if !new {
                return Ok::<_, RoomError>(None);
            }
            let mut g = Group::create(&cx.me.member, &self.id.0, Some(&self.list().fingerprint()))?;
            cx.store.save_group(self.n, &g.changes()?)?;
            g.saved();
            self.save_epoch(cx, g.epoch(), None, None)?;
            Ok(Some(g))
        })?;
        let epoch = group.as_ref().map(Group::epoch);
        (self.group, self.before, self.lost) = (group, None, false);
        self.wishes.clear();
        self.line.clear();
        if let Some(epoch) = epoch {
            self.entered(cx, epoch);
        }
        self.hello(cx, None);
        Ok(())
    }

    /// What this device has said that nobody has yet, to be left with someone who can't open it.
    pub fn parcel(&self, cx: Cx) -> Result<Option<(Vec<Hash>, Vec<u8>)>> {
        let me = cx.me.device;
        let Some(c) = self.chains.get(&me) else { return Ok(None) };
        let (Some(from), Some(to)) = (cx.store.first_unreached(self.n, &me)?, c.end()) else { return Ok(None) };
        let mut items = cx.store.stretch(self.n, &me, from, to, 500)?;
        items.reverse();
        if items.last().is_none_or(|i| i.link.place != to) {
            return Ok(None);
        }
        let ops = items.iter().map(|i| i.link.hash()).collect();
        Ok(Some((ops, pack(&Stretch { device: me, items, sig: c.sig.clone(), floor: false, top: to }))))
    }

    /// Takes in what someone left for this person elsewhere. Gives back what was in it.
    pub fn take_parcel(&mut self, cx: Cx, b: &[u8]) -> Result<Vec<Hash>> {
        let s: Stretch = warble_crypto::unpack_open(b)?;
        let Some(card) = self.list().device(&s.device).cloned() else {
            return Err(RoomError::NotAllowed("it is from someone who isn't here"));
        };
        if s.items.is_empty() || !self.sound(cx, &card.key, &s)? {
            return Err(warble_crypto::Error::Forged.into());
        }
        self.awake(|r| cx.store.together(|| r.fit(cx, &s.items, s.sig.as_ref(), false)))?;
        Ok(s.items.iter().map(|i| i.link.hash()).collect())
    }

    /// This person may see further back now, so what was out of reach is asked for again.
    pub fn look_back(&mut self, cx: Cx) -> Result<()> {
        self.awake(|r| r.lower_floors(cx))
    }

    fn lower_floors(&mut self, cx: Cx) -> Result<()> {
        for (d, c) in &mut self.chains {
            if c.floor > 0 {
                c.floor = 0;
                cx.store.save_chain(self.n, d, c)?;
            }
        }
        (self.have_due, self.calm) = (Some(cx.tick), 0);
        // What is still on its way was gathered under the old rule.
        for p in self.peers.values_mut() {
            p.asked.clear();
            p.vain.clear();
            p.lacks.clear();
            // Whoever has the same messages may still have more that came before.
            if p.new {
                p.other = Some(ANY);
            }
        }
        for d in self.peers.keys().copied().collect::<Vec<_>>() {
            self.hello(cx, Some(d));
        }
        Ok(())
    }

    /// Whether a stretch holds together, and something vouches for its end. The times in it may go back, because a clock
    /// that was wrong may have been put right in between.
    fn sound(&self, cx: Cx, key: &Public, s: &Stretch) -> Result<bool> {
        let mut prev: Option<(&Link, Hash)> = None;
        for i in &s.items {
            let l = &i.link;
            if l.room != self.id || l.by != s.device || !i.is_sound() || l.place > i64::MAX as u64 - 1 {
                return Ok(false);
            }
            if let Some((p, h)) = &prev
                && (l.prev != *h || l.place != p.place + 1)
            {
                return Ok(false);
            }
            prev = Some((l, l.hash()));
        }
        let Some((last, hash)) = prev else { return Ok(false) };
        if let Some(sig) = &s.sig {
            return Ok(key.check(Use::Operation, &hash.0, sig).is_ok());
        }
        // After a clash there can be more than one.
        let next = cx.store.stretch(self.n, &s.device, last.place + 1, last.place + 1, 10)?;
        Ok(next.iter().any(|i| i.link.prev == hash))
    }

    /// Whether a chain went two ways and both count. Once someone took the device out, only what is in the chain does.
    fn has_clash(&self, device: &Hash) -> bool {
        let list = self.list();
        self.chains.get(device).is_some_and(|c| c.clash.is_some())
            && self.members.device(device).is_some_and(|d| list.members.contains_key(&d.person))
            && (list.device(device).is_some() || list.off.get(device).is_some_and(|o| o.moved))
    }

    /// Goes back along a way that a chain went, from its last place until the two meet. All of that was written by the same
    /// person, so it is kept as well, though the chain doesn't go on after a clash, neither here nor there.
    fn follow(&mut self, cx: Cx, device: Hash, top: u64, end: Hash) -> Result<Back> {
        let (mut place, mut hash) = self.way_back.remove(&end).unwrap_or((top, end));
        let Some(c) = self.chains.get(&device) else { return Ok(Back::Wrong) };
        let last = self.list().last.get(&device).map_or(u64::MAX, |(end, _)| *end);
        loop {
            match cx.store.op(self.n, &hash)? {
                None if place >= last => return Ok(Back::Wrong),
                // What is before the floor isn't for this device.
                None if place < c.floor => return Ok(Back::Whole(place + 1)),
                None => {
                    // The next piece goes on from here.
                    if hash != end && self.way_back.len() < 100 {
                        self.way_back.insert(end, (place, hash));
                    }
                    return Ok(Back::Lost(place));
                }
                Some(o) if o.link.by != device || o.link.place != place => return Ok(Back::Wrong),
                Some(_) if place == 0 || self.is_shared(cx, &device, place)? => return Ok(Back::Whole(place)),
                Some(o) => (place, hash) = (place - 1, o.link.prev),
            }
        }
    }

    /// Whether all ways that a chain went have the same at a place, as they do before the first place where they differ.
    fn is_shared(&self, cx: Cx, device: &Hash, place: u64) -> Result<bool> {
        let here = self.chains.get(device).is_some_and(|c| c.has(place) && c.clash.is_none_or(|p| place < p));
        Ok(here && cx.store.stretch(self.n, device, place, place, 2)?.len() == 1)
    }

    /// What stands at a place of the way that ends with `top`.
    fn stands_at(&self, cx: Cx, (mut top, mut hash): (u64, Hash), place: u64) -> Result<Option<Hash>> {
        if place > top || top - place > 10_000 {
            return Ok(None);
        }
        while top > place {
            let Some(o) = cx.store.op(self.n, &hash)? else { return Ok(None) };
            (top, hash) = (top - 1, o.link.prev);
        }
        Ok(Some(hash))
    }

    /// After a clash, keeps what goes the other way beside the chain that is here, and asks for the rest of it.
    fn keep_beside(&mut self, cx: Cx, from: Hash, device: Hash, items: &[Item], sig: Option<&Signature>) -> Result<()> {
        let Some(last) = items.last().filter(|_| self.has_clash(&device)) else { return Ok(()) };
        let (first, end) = (items[0].link.place, (last.link.place, last.link.hash()));
        let list = self.list().clone();
        let gone = list.last.get(&device).map_or(u64::MAX, |(end, _)| *end);
        if end.0 >= gone {
            return Ok(());
        }
        if let Some(sig) = sig {
            let main = self.chains.get(&device).and_then(|c| Some((c.end()?, c.top?)));
            let known = self.ways.iter().filter(|w| w.device == device).map(|w| (w.place, w.top));
            let mut new = true;
            for w in main.into_iter().chain(known) {
                new = new && self.stands_at(cx, w, end.0)? != Some(end.1);
            }
            if new {
                // One that goes on from another takes its place.
                let prev = |w: &Way| items.iter().any(|i| i.link.prev == w.top);
                let was = self.ways.clone();
                self.ways.retain(|w| w.device != device || !prev(w));
                if !self.has_room(&device) {
                    self.ways = was;
                    return Ok(());
                }
                self.ways.push(Way { device, place: end.0, top: end.1, sig: sig.clone(), whole: false });
                if let Err(e) = cx.store.room_set(self.n, WAYS_KEPT, &self.ways) {
                    self.ways = was;
                    return Err(e.into());
                }
            }
        }
        let who = self.person_of(&device);
        let own = who == self.person_of(&cx.me.device);
        let new = cx.store.together(|| {
            let mut new = vec![];
            for i in items {
                let (l, hash) = (&i.link, i.link.hash());
                if cx.store.op(self.n, &hash)?.is_some() {
                    continue;
                }
                let mut i = i.clone();
                if is_cleared(&list, who, l) || i.body.is_some() && cx.store.is_dead(self.n, &hash)? {
                    i.body = None;
                    cx.store.bury(self.n, &hash)?;
                }
                let shows = if l.at.ms > cx.now + AHEAD { l.at.ms - AHEAD } else { l.said().min(cx.now) };
                self.store_item(cx, &i, shows, own, true)?;
                if let Some(what) = i.body.as_ref().and_then(|b| read_body(b)) {
                    self.carry_out(cx, l, &what)?;
                }
                new.push(hash);
            }
            Ok::<_, RoomError>(new)
        })?;
        if !new.is_empty() {
            self.event(Event::Ops(new));
        }
        // The chain here may have got pieces of both ways, if there was a hole in it where they part.
        let main = self.chains.get(&device).and_then(|c| Some((c.end()?, c.top?)));
        let mut done = true;
        if let Some((end, top)) = main.filter(|(_, top)| self.followed.get(&device) != Some(top)) {
            match self.follow(cx, device, end, top)? {
                Back::Lost(p) => {
                    done = false;
                    self.ask_beside(cx, from, device, first, p)?;
                }
                Back::Whole(from) => self.is_whole(cx, device, from)?,
                Back::Wrong => {}
            }
        }
        let mut whole = false;
        for w in self.ways.clone().iter().filter(|w| w.device == device && !w.whole) {
            match self.follow(cx, device, w.place, w.top)? {
                Back::Lost(p) => self.ask_beside(cx, from, device, first, p)?,
                _ if !done => {}
                Back::Whole(_) if main.map_or(Ok(None), |m| self.stands_at(cx, m, w.place))? != Some(w.top) => {
                    whole = true;
                    self.ways.iter_mut().filter(|o| o.top == w.top).for_each(|o| o.whole = true);
                }
                _ => {
                    whole = true;
                    self.ways.retain(|o| o.top != w.top);
                }
            }
        }
        if whole {
            cx.store.room_set(self.n, WAYS_KEPT, &self.ways)?;
            // Now others can get it here.
            self.calm = 0;
            self.have_due = Some(self.have_due.unwrap_or(i64::MAX).min(cx.tick + 300));
        }
        Ok(())
    }

    /// All of the way that is the chain here has come, from a place on.
    fn is_whole(&mut self, cx: Cx, device: Hash, from: u64) -> Result<()> {
        let Some(c) = self.chains.get_mut(&device) else { return Ok(()) };
        let (Some(end), Some(top)) = (c.end(), c.top) else { return Ok(()) };
        c.add(from, end);
        cx.store.save_chain(self.n, &device, c)?;
        self.followed.insert(device, top);
        Ok(())
    }

    /// Makes room for another way of a chain, unless all of them are known to be some.
    fn has_room(&mut self, device: &Hash) -> bool {
        let of = |w: &Way| w.device == *device;
        if self.ways.iter().filter(|w| of(w)).count() >= WAYS {
            let Some(oldest) = self.ways.iter().position(|w| of(w) && !w.whole) else { return false };
            self.ways.remove(oldest);
        }
        true
    }

    /// Asks for what is missing on one of the ways of a chain, unless it should have come just now.
    fn ask_beside(&mut self, cx: Cx, from: Hash, device: Hash, first: u64, lost: u64) -> Result<()> {
        if lost >= first {
            return Ok(());
        }
        self.want(cx, from, vec![(device, lost.saturating_sub(BESIDE), lost)])
    }

    /// Remembers where a chain ended before something further up came. What comes in between may show that it went two ways.
    fn note_end(&mut self, cx: Cx, device: Hash, next: u64) -> Result<()> {
        let Some(c) = self.chains.get(&device) else { return Ok(()) };
        let (Some(place), Some(top), Some(sig)) = (c.end(), c.top, c.sig.clone()) else { return Ok(()) };
        if next <= place + 1 || self.ways.iter().any(|w| w.top == top) || !self.has_room(&device) {
            return Ok(());
        }
        self.ways.push(Way { device, place, top, sig, whole: false });
        Ok(cx.store.room_set(self.n, WAYS_KEPT, &self.ways)?)
    }

    /// The other ways that a chain went, as far as they lie between two places and are for someone.
    fn other_ways(&self, cx: Cx, device: Hash, lo: u64, hi: u64, since: &Since) -> Result<Vec<Stretch>> {
        let mut all = vec![];
        for w in self.ways.iter().filter(|w| w.device == device && w.whole && w.place >= lo) {
            let start = self.first_for(cx, &device, since)?.0.unwrap_or(u64::MAX);
            let (mut place, mut hash, mut items, mut size) = (w.place, w.top, vec![], 0);
            while place >= lo.max(start) && size <= PIECE && !self.is_shared(cx, &device, place)? {
                let Some(i) = self.item(cx, &hash)?.filter(|i| i.link.at.ms >= since.ms) else { break };
                hash = i.link.prev;
                if place <= hi {
                    size += 300 + i.body.as_ref().map_or(0, |b| b.len());
                    items.push(i);
                }
                let Some(before) = place.checked_sub(1) else { break };
                place = before;
            }
            if let Some(top) = items.first().map(|i| i.link.place) {
                items.reverse();
                let sig = (top == w.place).then(|| w.sig.clone());
                all.push(Stretch { device, items, sig, floor: false, top });
            }
        }
        Ok(all)
    }

    /// Fits operations that check out into their chain. Gives back whether they were let in.
    fn fit(&mut self, cx: Cx, items: &[Item], sig: Option<&Signature>, live: bool) -> Result<bool> {
        let first = &items[0].link;
        let device = first.by;
        let list = self.list().clone();
        let who = self.person_of(&device);
        let mut new = vec![];
        // What stands before them here must be what they say came before them. If not, the chain went two ways.
        if let Some(before) = first.place.checked_sub(1)
            && cx.store.at_place(self.n, &device, before)?.is_some_and(|(h, _)| h != first.prev)
        {
            let c = self.chains.entry(device).or_default();
            if c.clash.is_none() {
                c.clash = Some(before);
                cx.store.save_chain(self.n, &device, c)?;
                self.event(Event::Clash(device));
            }
            return Ok(false);
        }
        // What fills a hole shows no later than what comes after it, which has been here before.
        let last = items[items.len() - 1].link.place;
        let after = self.chains.get(&device).and_then(|c| c.parts.iter().map(|p| p.0).find(|a| *a > last));
        let after = match after {
            Some(p) => cx.store.at_place(self.n, &device, p)?.and_then(|(h, _)| cx.store.op(self.n, &h).transpose()),
            None => None,
        };
        let mut filling = after.transpose()?.map(|o| (Pace::default(), o.shows));
        for i in items {
            let l = &i.link;
            let mut between = false;
            // Nothing counts that came after a device was removed, unless it was let back in.
            if let Some((end, _)) = list.last.get(&device)
                && l.place >= *end
            {
                let Some(back) = list.owner_of(&device).and_then(|p| list.members.get(p)) else { break };
                // What it said in between is only a link of its chain, so that what comes after it can follow.
                let joined = self.real(&back.joined);
                between = l.at.ms < joined.ms
                    || self.was_there(cx.store, joined, l)
                    || joined.ends.get(&device).is_some_and(|(place, hash)| {
                        // It may only just come along.
                        let stands = |x: &Item| x.link.place == *place && x.link.hash() == *hash;
                        l.place <= *place && items.iter().any(stands)
                    });
            }
            let c = self.chains.entry(device).or_default();
            if c.clash.is_some_and(|p| l.place > p) {
                break;
            }
            let hash = l.hash();
            if let Some((other, _)) = cx.store.at_place(self.n, &device, l.place)? {
                if other == hash {
                    continue;
                }
                // Two different things in one place. Both are kept, and nothing after them counts.
                c.clash = Some(l.place);
                cx.store.save_chain(self.n, &device, c)?;
                self.store_item(cx, i, cx.now, false, true)?;
                self.event(Event::Clash(device));
                new.push(hash);
                break;
            }
            // What they deleted stays deleted, and so on. Only what they said is cleared.
            let says = || i.body.as_ref().and_then(|b| read_body(b)).is_none_or(|w| OpKind::of(&w).is_said());
            let cleared = between || is_cleared(&list, who, l) && says();
            let mut i = i.clone();
            let hides = !between && (cleared || cx.store.is_about_hidden(self.n, &i)?);
            if between || (i.body.is_some() && !hides && cx.store.is_gone(self.n, &i)?) {
                i.body = None;
                cx.store.bury(self.n, &hash)?;
            }
            // Old things show at once. What has just been said shows at the pace of someone who types fast.
            let said = l.said();
            let shows = if cleared || said < cx.now - AHEAD {
                said
            } else if l.at.ms > cx.now + AHEAD {
                l.at.ms - AHEAD
            } else if let Some((pace, latest)) = &mut filling {
                pace.show(said.min(cx.now)).min(*latest)
            } else {
                self.paces.entry(device).or_default().show(said.min(cx.now))
            };
            self.keep(cx, &i, sig, shows, device == cx.me.device, true)?;
            if hides {
                cx.store.hide(self.n, &hash)?;
                if self.hiding.is_none() {
                    self.start_hiding(cx)?;
                }
            }
            self.note_from(cx, l)?;
            new.push(hash);
        }
        if new.is_empty() {
            return Ok(!live);
        }
        self.event(Event::Ops(new));
        Ok(true)
    }

    fn store_item(&self, cx: Cx, item: &Item, shows: i64, seen: bool, reached: bool) -> Result<bool> {
        let dead = item.body.is_none() && cx.store.is_dead(self.n, &item.link.hash())?;
        Ok(cx.store.save_op(self.n, item, shows, seen || dead, reached)?)
    }

    /// Saves an operation, moves its chain on, and does what it says.
    fn keep(
        &mut self,
        cx: Cx,
        item: &Item,
        sig: Option<&Signature>,
        shows: i64,
        seen: bool,
        reached: bool,
    ) -> Result<()> {
        self.stir(cx.tick);
        let l = &item.link;
        self.store_item(cx, item, shows, seen, reached)?;
        self.note_end(cx, l.by, l.place)?;
        self.stirred = cx.tick;
        let c = self.chains.entry(l.by).or_default();
        c.add(l.place, l.place);
        if c.end() == Some(l.place) {
            c.top = Some(l.hash());
            c.at = l.at;
            c.sig = sig.cloned().or(c.sig.take());
        }
        cx.store.save_chain(self.n, &l.by, c)?;
        // Without holes, there was only one way.
        let is_one = c.clash.is_none() && c.end().is_none_or(|e| c.gap(e).is_none());
        if is_one && self.ways.iter().any(|w| w.device == l.by) {
            self.ways.retain(|w| w.device != l.by);
            cx.store.room_set(self.n, WAYS_KEPT, &self.ways)?;
        }
        // A clock that is far ahead doesn't pull everyone else along.
        if l.at.ms <= cx.now + AHEAD {
            self.newest = self.newest.max(l.at);
        }
        let Some(what) = item.body.as_ref().and_then(|b| read_body(b)) else { return Ok(()) };
        self.carry_out(cx, l, &what)
    }

    fn carry_out(&mut self, cx: Cx, l: &Link, what: &What) -> Result<()> {
        let Some(who) = self.person_of(&l.by) else { return Ok(()) };
        match what {
            What::Profile(p) if p.what.by == l.by && self.is_signed(p) => self.heard_name(p),
            What::Delete { of } => {
                let runs = runs(self.list(), &who);
                let mut gone = vec![];
                for h in of.iter().take(10_000) {
                    // What isn't here yet is remembered, and checked against its author when it comes.
                    let by = cx.store.op(self.n, h)?.and_then(|o| self.person_of(&o.link.by));
                    if runs || by == Some(who) {
                        gone.push(*h);
                        gone.extend(cx.store.bury(self.n, h)?.into_iter().filter(|g| g != h));
                    } else if by.is_none() {
                        cx.store.room_set(self.n, &format!("dead {} {}", h.hex(), who.hex()), &())?;
                    }
                }
                if !gone.is_empty() {
                    self.event(Event::Ops(gone));
                }
            }
            What::Say { .. } => {
                // It may have been deleted by its author before it came here.
                let h = l.hash();
                if cx.store.room_get::<()>(self.n, &format!("dead {} {}", h.hex(), who.hex()))?.is_some() {
                    cx.store.bury(self.n, &h)?;
                    return Ok(());
                }
                self.reword(cx, &h)?;
            }
            What::Edit { of, .. } => self.reword(cx, of)?,
            _ => {}
        }
        Ok(())
    }

    /// Has the search find a message by its newest text, in whichever order that came.
    fn reword(&self, cx: Cx, h: &Hash) -> Result<()> {
        let by = |o: &Op| self.person_of(&o.link.by);
        let edits = cx.store.about(self.n, h)?;
        if !edits.iter().any(|o| matches!(o.what, Some(What::Edit { .. }))) {
            return Ok(());
        }
        let Some(op) = cx.store.op(self.n, h)? else { return Ok(()) };
        let who = by(&op);
        let newest = edits.into_iter().rev().filter(|o| by(o) == who).find_map(|o| match o.what {
            Some(What::Edit { text, .. }) => Some(text),
            _ => None,
        });
        if let (Some(What::Say { re, files, preview, ask, .. }), Some(text)) = (op.what, newest) {
            cx.store.set_words(self.n, h, &What::Say { text, re, files, preview, ask })?;
        }
        Ok(())
    }

    /// Messages that were edited before the search went by that.
    fn reword_all(&self, cx: Cx) -> Result<()> {
        if cx.store.room_get::<bool>(self.n, REWORDED)? == Some(true) {
            return Ok(());
        }
        let all = cx.store.of_kind(self.n, OpKind::About)?;
        let of: HashSet<Hash> = all
            .into_iter()
            .filter_map(|o| if let Some(What::Edit { of, .. }) = o.what { Some(of) } else { None })
            .collect();
        cx.store.together(|| {
            of.iter().try_for_each(|h| self.reword(cx, h))?;
            Ok(cx.store.room_set(self.n, REWORDED, &true)?)
        })
    }

    /// Says whether it is newer than what was known.
    fn note_profile(&mut self, p: Signed<Named>) -> bool {
        let Some(who) = self.person_of(&p.what.by) else { return false };
        let key = (who, p.what.profile.nick);
        // Two devices of one person may say it at the same moment, and everyone has to settle on the same one.
        let new = self.profiles.get(&key).is_none_or(|o| (o.what.at, o.what.by) < (p.what.at, p.what.by));
        if new {
            self.profiles.insert(key, p);
            self.event(Event::List);
        }
        new
    }

    /// Someone has said in the room what they are called.
    fn heard_name(&mut self, p: &Signed<Named>) {
        if let Some(who) = self.person_of(&p.what.by) {
            let at = self.said.entry((who, p.what.profile.nick)).or_insert(p.what.at);
            *at = p.what.at.max(*at);
        }
        self.note_profile(p.clone());
    }

    /// The clock of this computer was ahead and has been put right. What came in the meantime shows now, and what is said
    /// from here on isn't dated after the time that was wrong.
    pub fn clock_went_back(&mut self, cx: Cx) -> Result<()> {
        self.paces.clear();
        self.slowed.clear();
        self.awake(|r| r.trust_clock(cx, true))
    }

    fn trust_clock(&mut self, cx: Cx, all: bool) -> Result<()> {
        cx.store.show_now(self.n, &cx.me.device, cx.now, cx.now + AHEAD, all)?;
        self.newest = cx.store.newest(self.n, cx.now + AHEAD)?;
        self.note_own_far(cx)
    }

    /// While this device's own clock was far ahead, nothing seemed odd about its dates. Now that it is right, this notes
    /// from where on what it says is for those who came in then. What others said has dates that don't tell whether it was
    /// before that, so this device leaves it to them to hand that over, until they say something new.
    fn note_own_far(&mut self, cx: Cx) -> Result<()> {
        let far = |s: &&Since| s.ms > cx.now + AHEAD + 60 * 60 * 1000 && s.change != self.id && self.real(s) == *s;
        let list = self.list().clone();
        let odd: Vec<&Since> = list.members.values().flat_map(|m| [&m.from, &m.joined]).filter(far).collect();
        if odd.is_empty() {
            return Ok(());
        }
        let me = cx.me.device;
        let end = self.chains.get(&me).and_then(Chain::end).map_or(0, |e| e + 1);
        for s in odd.into_iter().take(MANY.saturating_sub(self.far.len())) {
            let known = s.ends.get(&me).map_or(0, |(p, _)| p + 1);
            let mine = cx.store.first_since(self.n, &me, known, s.ms)?.unwrap_or(end);
            let from = Some(Arc::new(BTreeMap::from([(me, mine)])));
            let since = Since { change: s.change, ms: cx.now, said: cx.now, ends: s.ends.clone(), from };
            self.far.insert(s.change, (s.ms, since));
        }
        save_far(cx, self.n, &self.far)
    }

    /// Something from the database, if it may show already.
    pub fn op(&self, cx: Cx, hash: &Hash) -> Result<Option<Op>> {
        Ok(cx.store.op(self.n, hash)?.filter(|o| o.shows <= cx.now))
    }
}

/// Whether someone may delete what others said.
fn runs(list: &List, who: &Hash) -> bool {
    !list.is_direct() && list.role(who).is_some_and(|r| r >= Role::Admin)
}
