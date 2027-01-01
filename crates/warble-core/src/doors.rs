// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How people come in who aren't linked yet: with an invite, through a direct message link, with a device they lost
//! touch with, or with a code for a new one.
//!
//! Nothing here trusts what a link says. Both sides prove what they claim over a value that only their connection has.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinSet};
use tracing::{debug, warn};
use warble_crypto::codes::LinkSecret;
use warble_crypto::hybrid::{Signature, Single, Use, check_single};
use warble_crypto::identity::{Master, Person, device_id, key_print};
use warble_crypto::pair::{self, Linking as Pairing, Side};
use warble_crypto::{Hash, pack, random, seal, unpack_open, unpack_start};
use warble_net::{Door, Here, Lead, Net, Talk, Ties};
use warble_sync::cards::{BotCard, DeviceCard, Signed, check_device};
use warble_sync::log::{Contact, Moment, Named, Profile, What};
use warble_sync::members::{
    Act, Icon, InviteCard, Joining as Newcomer, Kind, SignedChange, belonging, joining, taking_back,
};
use warble_sync::room::{self, Package, Room};
use warble_sync::store::{OpKind, Store};

use crate::account::{self, Account, Badge, Kept, Secrets, Trace};
use crate::api::{Cmd, DmInfo, Event, InviteInfo, Joining, Linking, Pick};
use crate::bots::Tell;
use crate::links::{DmLink, RoomLink, answer_print};
use crate::node::{Jobs, Node, Place, clock, cx, ticks};
use crate::own::Mine;
use crate::people::{AsksForNames, clean, room_name};
use crate::wire::{Pieces, Wire, pieces};
use crate::{Config, Fail, Res, files, parts};

/// An invite works for a week.
const WEEK: i64 = 7 * DAY;
const DAY: i64 = 86_400_000;
/// A code for a new device works for five minutes.
const CODE: i64 = 5 * 60_000;
/// How long a new device looks for the one that shows the words.
const FIND: Duration = Duration::from_secs(45);
/// How many message requests wait at once.
const REQUESTS: usize = 50;
/// How many spare contacts each device leaves in a room.
const SPARES: usize = 3;
/// How long after someone came or went the devices look whether the room needs new ones, for each person in it. What they
/// say goes to everyone and stays, so a large room waits until more have come.
const SPARES_IN: Duration = Duration::from_secs(1);
/// When everyone knows spare contacts of so many people who are around, the others keep theirs to themselves.
const ENOUGH: usize = 5;
/// Someone is around who was here in this time, in milliseconds.
const LATELY: i64 = 24 * 60 * 60_000;
/// How often the devices look whether some of those have gone for longer.
const LOOK_AROUND: Duration = Duration::from_secs(60 * 60);
/// So many devices look at the same time, and the next ones this much later, when they have heard what the first ones said.
const TURNS: Duration = Duration::from_secs(4);
/// Spare contacts from before the keys have changed this often aren't looked at any more.
const EPOCHS: usize = 16;
/// For how long the door of an invite stays open that was just used up or turned off.
const LATE: Duration = Duration::from_secs(600);
/// How often to look whether that is over.
const LOOK: Duration = Duration::from_secs(300);
/// How many doors of invites that are spent stay open after that, for telling whoever still comes with one.
const SPENT: usize = 3;
/// How many others an invite names, besides whoever made it.
const OTHERS: usize = 4;
/// The most anyone says before they are let in.
pub const SMALL: usize = 256 << 10;
/// How many names are kept for people whose coming isn't known yet.
const EARLY: usize = 32;
/// How much the keys of a room may be, and how long it may take until they begin to come from the door.
pub const KEYS_MOST: usize = 16 << 20;
pub const KEYS_COME: Duration = Duration::from_secs(20);
pub const BIG: usize = 32 << 20;
/// For how long it knocks at the doors of a room that is here already.
const LOOK_IN: Duration = Duration::from_secs(120);
/// How many changes somebody brings to a door, and how much that may be together.
const BROUGHT: usize = 8;
const BROUGHT_MOST: usize = 96 << 10;
/// How much a door tells someone at most who was removed.
const TOLD_MOST: usize = 4 << 20;
pub const TURN: Duration = Duration::from_secs(15);
/// How long someone knocks who wasn't heard the first time, if the other side may have to call them. A door with many
/// others beside it looks only once a minute whether anyone is there.
const PATIENT: Duration = Duration::from_secs(75);
/// How long to wait before looking for a way back into a room once more, at first.
const BACK: Duration = Duration::from_secs(60);
/// How long to wait for a name before someone else is asked, at first.
const NAMES_WAIT: Duration = Duration::from_secs(5);
/// How many times to ask around for a name that nobody may have, and how many devices at once.
const NAMES_TRIES: u32 = 5;
const NAMES_FROM: usize = 3;
/// Stands in place of a hash when someone still lacks names, so everything that is known helps.
const ALL_NAMES: Hash = Hash([0; 48]);
/// The most names that someone is remembered to have.
const NAMES_MOST: usize = 4096;
/// How many names go into one message.
const NAMES_AT_ONCE: usize = 16;
/// How many of the latest changes someone names who still has the room from before.
const KNOWN: usize = 32;
/// How long a linked member may say nothing about a room before they are asked.
const QUIET: Duration = Duration::from_secs(10);
/// How long someone who heard a no goes on asking whether that is what the room agreed on.
const DOUBTS: i64 = 3 * 86_400_000;
/// How many devices of friends a new device hears the last place of.
const NEAR: usize = 500;
/// The device that this one was linked with at first, and what that one finds others by.
pub const BEFORE: &str = "linked by";
/// The devices of others that may not have heard of this one, and since when.
pub const STRANGE: &str = "strange to";
/// The devices that this one gave its [`Trace`].
pub const TRACED: &str = "gave trace";
/// A device that was taken off loses sight of this one after this long, even if no other device has heard of it.
const HEARD_BY: i64 = 86_400_000;
/// A new device or bot has this long to come for the first time before the address it was told changes.
const FIRST_VISIT: i64 = 60_000;
/// A new device needs the trace of the one before for so long at least, as its rooms may not all be here at once.
const FIRST_DAY: i64 = DAY;
/// The requests to come in that were answered with a no.
pub const DOUBTED: &str = "joining doubts";
/// When the last of the lost rooms came back.
const ALL_BACK: &str = "all back";
/// For how long after that the addresses of old devices are kept.
const KEEPS: i64 = 30 * 86_400_000;
/// For how long a new device goes to the doors of someone who doesn't know it.
const STRANGERS: i64 = 30 * 86_400_000;

// ---- what is said at a door ----

/// What someone comes for.
#[derive(Serialize, Deserialize)]
pub enum Knock {
    Invite(Hash),
    /// With a direct message link.
    Person,
    /// A device the others don't know yet, of someone who is in these rooms.
    Back(Box<Back>),
    /// With a code for a new device, or for a bot.
    Code,
    /// With an invite, like the first one, and able to take a big room in parts.
    Able(Hash),
    /// For parts of a room, after another door has let them in.
    Parts(Box<parts::Shows>),
    /// Someone in a room whom this member may not know yet.
    Member(Box<crate::spots::Meets>),
}

#[derive(Serialize, Deserialize)]
pub struct Back {
    person: Person,
    card: Signed<DeviceCard>,
    proof: Signature,
    rooms: Vec<Hash>,
    here: Here,
}

/// The room's answer to someone with an invite.
#[derive(Serialize, Deserialize)]
enum Greeting {
    Unknown,
    /// The room, proven with the key whose fingerprint is in the link, and whether the invite still counts.
    Room {
        state: State,
        key: Vec<u8>,
        proof: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum State {
    Good,
    Off,
    Expired,
    Full,
}

#[derive(Serialize, Deserialize)]
struct Asks {
    /// Signed for the invite, or only the device if its person is in the room already.
    joining: Box<Newcomer>,
    here: Here,
    /// They don't want to come in any more: since when, and signed.
    not: Option<(i64, Signature)>,
    /// What they are called, for whoever decides about them.
    name: Option<Box<Signed<Named>>>,
    /// By their device, over this very connection.
    proof: Signature,
}

/// Stands behind [`Asks`] if someone was here before: the latest changes of the member list that they have from then. Those
/// and everything before them can stay out of the answer. Whatever gets added behind `Asks` comes after this, so this has to
/// be written then even if there are none.
type KnownChanges = Vec<Hash>;

/// Stands behind [`KnownChanges`].
#[derive(Default, Serialize, Deserialize)]
struct Brings {
    /// The request for the keys of the room, if the newcomer has none. The answer to it is [`DoorKeys`].
    package: Option<Signed<Package>>,
    /// The latest changes that somebody has who left the room. If nobody was there to hear it, the door takes them for a
    /// member who never left, and may have no other way to learn better.
    changes: Vec<SignedChange>,
}

/// The keys of a room, with what was added to the member list since the newcomer got it.
#[derive(Serialize, Deserialize)]
pub struct DoorKeys {
    keys: room::Keys,
    changes: Vec<SignedChange>,
}

/// Someone at a door here who waits for the keys.
pub struct AtDoor {
    to: oneshot::Sender<DoorKeys>,
    /// The latest changes in the list that they got.
    has: Vec<Hash>,
}

/// The way on which the keys come from a door, or don't.
pub type KeysCome = oneshot::Receiver<DoorKeys>;

#[derive(Serialize, Deserialize)]
pub enum Reply {
    In(Welcome),
    /// They have to wait for one of these to let them in.
    Waits(Vec<String>),
    No(State),
    /// They are in, and get the rest of the room in parts.
    Parts(Box<parts::Parts>),
}

#[derive(Default, Serialize, Deserialize)]
pub struct Welcome {
    pub changes: Vec<SignedChange>,
    /// Where the others are.
    pub near: Vec<(Hash, Here)>,
    /// What they are called.
    pub names: Vec<Signed<Named>>,
}

/// Whoever answers at a direct message link proves that they are the person it names.
#[derive(Serialize, Deserialize)]
struct Prove {
    person: Person,
    badge: Signed<Badge>,
    proof: Signature,
}

impl Prove {
    fn check(&self, t: &Talk) -> bool {
        self.badge.what.person == self.person.id()
            && self.badge.check(&self.person.identity, Use::Badge).is_ok()
            && pair::check(&self.badge.what.key, &t.exporter, t.side.other(), &self.proof).is_ok()
    }
}

/// A message request: nothing but text.
#[derive(Clone, Serialize, Deserialize)]
pub struct Letter {
    pub who: Hash,
    pub person: Person,
    pub name: String,
    pub text: String,
    pub at: i64,
}

#[derive(Serialize, Deserialize)]
enum Verdict {
    /// Nobody has answered yet. It says the same if they never will.
    Waits,
    /// Too many others are waiting.
    Full,
    Yes(Box<Known>),
}

/// A device, told to someone who may know it now.
#[derive(Clone, Serialize, Deserialize)]
struct Known {
    person: Person,
    card: Signed<DeviceCard>,
    here: Here,
}

impl Known {
    fn is_sound(&self, who: &Hash) -> bool {
        self.person.id() == *who && check_device(&self.person, &self.card)
    }
}

/// Everything a new device needs.
#[derive(Serialize, Deserialize)]
struct Bundle {
    secrets: Secrets,
    person: Person,
    copy: Vec<u8>,
    own: Welcome,
}

/// Comes behind a [`Bundle`]. Friends who are away at the moment only know the device that gives it. If that one is never
/// turned on again, the new device needs this to find them.
#[derive(Serialize, Deserialize)]
pub struct Before {
    device: Hash,
    trace: Trace,
    near: Vec<(Hash, Here)>,
}

/// What a bot's machine brings, and what it gets.
#[derive(Serialize, Deserialize)]
struct BotAsks {
    machine: String,
    person: Person,
    card: Signed<DeviceCard>,
    /// The bot belongs to whoever answers.
    yes: Signature,
}

#[derive(Serialize, Deserialize)]
pub struct BotGets {
    name: String,
    owner: Person,
    card: Signed<BotCard>,
    rooms: Vec<Welcome>,
    devices: Vec<Known>,
}

pub async fn say<T: Serialize>(t: &mut Talk, x: &T) -> Res {
    Ok(t.say(&pack(x)).await?)
}

pub async fn hear<T: DeserializeOwned>(t: &mut Talk, most: usize, wait: Duration) -> Res<T> {
    hear_start(t, most, wait).await.map(|(x, _)| x)
}

/// The same, together with what stands behind it.
pub async fn hear_start<T: DeserializeOwned>(t: &mut Talk, most: usize, wait: Duration) -> Res<(T, Vec<u8>)> {
    let b = t.hear(most, wait).await?;
    let (x, more) = unpack_start(&b).map_err(|_| {
        t.refuse();
        Fail::Version
    })?;
    Ok((x, more.to_vec()))
}

/// Says what may be too big for one message, if the other side `can` take it in parts.
async fn say_all(t: &mut Talk, list: &[Welcome], can: bool) -> Res {
    let b = pack(&list);
    let Some(all) = pieces(&b, BIG).filter(|_| can) else { return Ok(t.say(&b).await?) };
    // An empty list, and behind it that the real one follows.
    let mut first = pack(&Vec::<Welcome>::new());
    first.extend(pack(&true));
    t.say(&first).await?;
    for (left, p) in all {
        say(t, &(left, p)).await?;
    }
    Ok(())
}

async fn hear_all(t: &mut Talk) -> Res<Vec<Welcome>> {
    let (list, more): (Vec<Welcome>, _) = hear_start(t, BIG, Duration::from_secs(60)).await?;
    if !unpack_open(&more).unwrap_or(false) {
        return Ok(list);
    }
    let (mut so_far, mut most) = (Pieces::default(), u32::MAX);
    loop {
        let (left, p): (u32, Vec<u8>) = hear(t, BIG, TURN).await?;
        if let Some(b) = so_far.add(left, p) {
            return Ok(unpack_open(&b)?);
        }
        if left == 0 || left >= most {
            return Err("it is too big, or something is missing".into());
        }
        most = left;
    }
}

#[cfg(fuzzing)]
pub(crate) fn junk(b: &[u8]) {
    let _ = unpack_open::<Knock>(b);
    let _ = unpack_open::<Greeting>(b);
    let _ = unpack_open::<Asks>(b);
    let _ = unpack_open::<Reply>(b);
    let _ = unpack_open::<(Prove, String, String)>(b);
    let _ = unpack_open::<Verdict>(b);
    let _ = unpack_open::<Vec<Welcome>>(b);
    let _ = unpack_open::<(Signed<DeviceCard>, Here)>(b);
    let _ = unpack_open::<Bundle>(b);
    let _ = unpack_open::<BotAsks>(b);
    let _ = unpack_open::<BotGets>(b);
}

// ---- what a device remembers of its doors ----

/// Someone this person wrote to, who hasn't answered yet.
#[derive(Clone, Serialize, Deserialize)]
pub struct Asking {
    link: DmLink,
    pub texts: Vec<(i64, String)>,
}

/// The keys behind an invite, as the room knows them.
#[derive(Clone, Serialize, Deserialize)]
pub struct Keys {
    pub room: Hash,
    answer: [u8; 32],
    pub contacts: Vec<Contact>,
}

/// What a door is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum For {
    Invite,
    Person,
    Code,
}

/// What a door is opened with: the secret half of its key, and the word of the [`warble_net::Lead`] to it.
struct Opens {
    secret: [u8; 32],
    word: [u8; 32],
    /// When the link to it was made, if it is a link that someone may come with soon after.
    made: Option<i64>,
}

struct Code {
    secret: LinkSecret,
    /// What to type, for a bot's code.
    typed: String,
    until: i64,
    bot: Option<(String, Vec<Hash>)>,
    digits: Option<oneshot::Sender<String>>,
    used: bool,
}

/// What a door goes by: the relay in the settings of its room, whether the public ones may be used, and whether it may
/// show where this device is.
type Rules = (String, bool, bool);

/// An invite that this person has used, until they are in the room or it turns out to be of no use.
struct Join {
    link: RoomLink,
    wish: Wish,
    task: AbortHandle,
}

/// What is kept of it, so that it goes on after a restart.
#[derive(Clone, Serialize, Deserialize)]
struct Wish {
    link: String,
    /// When the invite was used.
    since: i64,
    /// The name to have in that room, if it is a different one.
    name: Option<String>,
    /// The room has the request and hasn't answered yet.
    waits: bool,
}

#[derive(Default)]
pub struct Doors {
    /// Devices of people who were just let in, until a room says that they belong.
    pub met: HashMap<Hash, DeviceCard>,
    /// What people are called who aren't in any room yet.
    pub names: HashMap<Hash, Profile>,
    pub asking: HashMap<Hash, Asking>,
    /// Someone wants to see their own link, and it waits for a relay.
    link_due: bool,
    /// The device needs a new key as soon as the identity lock is open.
    pub new_key_due: bool,
    letters: BTreeMap<Hash, Letter>,
    /// The last part is what counted when the door was opened.
    open: HashMap<[u8; 32], (For, Door, Rules)>,
    opening: HashSet<[u8; 32]>,
    code: Option<Code>,
    /// The rooms that this person wants to get into, in the order in which they used the invites. Each is there once.
    joining: Vec<Join>,
    /// The rooms that still have to hear that someone doesn't wait any more.
    taking_back: HashMap<Hash, AbortHandle>,
    /// The rooms where the first answer was a no, while this device goes on asking whether that is what the room agreed on.
    doubting: HashMap<Hash, AbortHandle>,
    talks: JoinSet<()>,
    writing: HashMap<Hash, AbortHandle>,
    /// When this device last looked for a way back into rooms that don't know it, and how often before that.
    back: Option<(Instant, u32)>,
    /// When this device last went to those who don't know it, and how often before that.
    greeted: Option<(Instant, u32)>,
    /// When it last looked whether there is anyone like that.
    new_looked: Option<Instant>,
    /// Linked members who haven't said anything about a room, by room and device, and when to ask them about it.
    quiet: HashMap<(Hash, Hash), Instant>,
    /// The invites that have worked since this device started, and since when they don't any more.
    worked: HashMap<Hash, Option<Instant>>,
    /// When it was last decided which doors are open.
    looked: Option<Instant>,
    /// Who is getting a big room in parts right now, and over which connection, counted.
    pub parts: HashMap<Hash, u64>,
    pub parts_begun: u64,
    /// Who waits at a door here for the keys, by room and device.
    keys: HashMap<(Hash, Hash), AtDoor>,
    /// The request that went along at the door of each room, until it is in there, and when.
    asked: HashMap<Hash, (Instant, Option<room::Request>)>,
    /// The invites that someone came with whose version doesn't fit this one.
    other_versions: HashSet<Hash>,
    /// At the doors of a room that this person is in already.
    looks_in: Option<(Hash, AbortHandle)>,
}

impl Doors {
    pub fn requests(&self) -> impl Iterator<Item = &Letter> {
        self.letters.values()
    }
}

impl Place {
    /// When to look whether the room needs new spare addresses, after someone came or went.
    pub fn next_spares(&self) -> Instant {
        let people = u32::try_from(self.room.list().members.len()).unwrap_or(u32::MAX);
        Instant::now() + SPARES_IN * people.clamp(2, 300)
    }
}

/// The same for everyone who knows the same names.
fn names_hash(known: &[(u64, Moment)]) -> Hash {
    Hash::of("known names", &[&pack(&known)])
}

impl Node {
    pub fn load_doors(&mut self) -> Res {
        for (_, l) in self.store.all::<Letter>("letter ")? {
            self.name_letter(&l);
            self.doors.letters.insert(l.who, l);
        }
        for (_, a) in self.store.all::<Asking>("asking ")? {
            self.name_asked(&a.link);
            let who = a.link.who;
            self.doors.asking.insert(who, a);
            self.write_on(&who);
            self.dirty.chats.insert(who);
        }
        for (_, k) in self.store.all::<Signed<DeviceCard>>("met ")? {
            self.doors.met.insert(k.what.id(), k.what);
        }
        for d in self.doubts() {
            self.doubt(d);
        }
        self.join_on()
    }

    /// Goes on with the invites that were in use when Warble was closed.
    fn join_on(&mut self) -> Res {
        let mut all = self.store.get::<Vec<Wish>>("joins")?.unwrap_or_default();
        // Older versions had room for one.
        if let Some(link) = self.store.get::<String>("joining")? {
            let since = self.store.get("joining since")?.unwrap_or_else(clock);
            let name = self.store.get::<Option<String>>("joining as")?.flatten();
            let waits = self.store.get("joining waits")?.unwrap_or_default();
            all.push(Wish { link, since, name, waits });
            self.store.set("joins", &all)?;
            for key in ["joining", "joining since", "joining waits", "joining as"] {
                self.store.unset(key)?;
            }
        }
        for w in all {
            if let Some(l) = RoomLink::read(&w.link).filter(|l| !self.joins(&l.room)) {
                self.go_in(l, w);
            }
        }
        Ok(())
    }

    fn keep_joins(&self) -> Res {
        Ok(self.store.set("joins", &self.doors.joining.iter().map(|j| &j.wish).collect::<Vec<_>>())?)
    }

    /// The invite to a room that is in use.
    fn join_to(&mut self, room: &Hash) -> Option<&mut Join> {
        self.doors.joining.iter_mut().find(|j| j.link.room == *room)
    }

    /// Stops trying the invite to a room.
    fn end_join(&mut self, room: &Hash) -> Option<Join> {
        let i = self.doors.joining.iter().position(|j| j.link.room == *room)?;
        let j = self.doors.joining.remove(i);
        j.task.abort();
        if let Err(e) = self.keep_joins() {
            warn!("an invite that isn't in use any more couldn't be forgotten: {e}");
        }
        Some(j)
    }

    /// Notes whether a room has the request and hasn't answered yet.
    fn note_waits(&mut self, room: &Hash, waits: bool) {
        let Some(j) = self.join_to(room).filter(|j| j.wish.waits != waits) else { return };
        j.wish.waits = waits;
        let _ = self.keep_joins();
    }

    fn name_letter(&mut self, l: &Letter) {
        let p = Profile { name: clean(&l.name, 32), face: Icon::Letter, nick: false };
        self.doors.names.insert(l.who, p);
    }

    fn name_asked(&mut self, l: &DmLink) {
        let p = Profile { name: clean(&l.name, 32), face: Icon::Letter, nick: false };
        self.doors.names.insert(l.who, p);
    }

    fn meet(&mut self, k: &Known) -> Res {
        let d = k.card.what.id();
        if self.is_out(&k.card.what.person, &d) {
            return Err("the device was taken off".into());
        }
        self.store.set(&format!("met {}", d.hex()), &k.card)?;
        self.doors.met.insert(d, k.card.what.clone());
        self.store.set(&format!("at {}", d.hex()), &k.here)?;
        self.refresh_now();
        self.net.hint(&d, k.here.clone());
        Ok(())
    }

    fn myself(&self) -> Known {
        Known { person: self.me.person.clone(), card: self.me.card.clone(), here: self.here() }
    }

    // ---- which doors are open ----

    /// Opens the doors that have to be, and closes the others.
    pub fn refresh_doors(&mut self) {
        if let Err(e) = self.set_doors() {
            warn!("a door couldn't be opened: {e}");
        }
    }

    fn set_doors(&mut self) -> Res {
        self.doors.looked = Some(Instant::now());
        let mut want: HashMap<[u8; 32], (For, Opens, Option<Hash>, bool)> = HashMap::new();
        let (mut invites, mut spent) = (vec![], vec![]);
        for (name, k) in self.store.all::<Keys>("invite ")? {
            let live =
                self.list(&k.room).and_then(|l| l.invites.get(&crate::own::hash(name.rsplit(' ').next()?)?).cloned());
            let Some(i) = live.filter(|i| i.card.until > clock()) else {
                if self.places.contains_key(&k.room)
                    && self.list(&k.room).is_some_and(|l| l.members.contains_key(&self.me.id))
                {
                    let gone = self.list(&k.room).is_some_and(|l| {
                        l.invites
                            .values()
                            .all(|i| i.card.until <= clock() || i.card.answer != Single::from_seed(&k.answer).public())
                    });
                    if gone {
                        self.store.unset(&name)?;
                    }
                }
                continue;
            };
            // Whoever isn't in the room any more doesn't answer for it.
            if !self.list(&k.room).is_some_and(|l| l.members.contains_key(&self.me.id)) {
                continue;
            }
            // An invite that was turned off shows nobody's address, or whoever was removed could still look it up. Its door
            // only says that it is off, and stays shut if it can't do that without showing where a member is.
            let (set, public, _) = self.rules(Some(k.room), false);
            if i.off.is_some() && !public && !warble_net::is_address(&set) {
                continue;
            }
            if k.contacts.iter().all(|c| c.device != self.me.device) {
                continue;
            }
            // Only the inviter's own door shows where it is.
            let direct = i.by == self.me.id && i.off.is_none();
            let id = i.card.id();
            let word = RoomLink::word(&id, &answer_print(&i.card.answer));
            if !i.is_spent() || self.is_awaited(&k.room, &id) {
                self.doors.worked.insert(id, None);
                invites.push((k, direct, word, Some(i.made)));
                continue;
            }
            // Whoever used it may not have the answer yet.
            let since = self.doors.worked.get_mut(&id).map(|t| *t.get_or_insert_with(Instant::now));
            if since.is_some_and(|t| t.elapsed() < LATE) {
                invites.push((k, direct, word, None));
            } else {
                spent.push((i.made, (k, direct, word, None)));
            }
        }
        // Each door costs a connection of its own, all the time. The last few still say that their invite is spent.
        spent.sort_by_key(|(made, ..)| std::cmp::Reverse(*made));
        invites.extend(spent.into_iter().take(SPENT).map(|(_, i)| i));
        for (k, direct, word, made) in invites {
            for c in k.contacts.iter().filter(|c| c.device == self.me.device) {
                if let Some(secret) = self.store.get::<[u8; 32]>(&format!("spare {}", hex(&c.address)))? {
                    want.insert(c.address, (For::Invite, Opens { secret, word, made }, Some(k.room), direct));
                }
            }
        }
        if self.account.bot.is_none()
            && let Some(secret) = self.keeps.get::<[u8; 32]>("link")
        {
            let opens = Opens { secret, word: DmLink::word(&self.me.id), made: None };
            want.insert(warble_net::address_of(&secret), (For::Person, opens, None, false));
        }
        if let Some(c) = &self.doors.code {
            let opens = Opens { secret: c.secret.address(), word: c.secret.word(), made: None };
            want.insert(warble_net::address_of(&opens.secret), (For::Code, opens, None, true));
        }
        for a in self.doors.open.keys().copied().collect::<Vec<_>>() {
            // One for which something else counts by now is opened again.
            let stays = want.get(&a).is_some_and(|(_, _, room, d)| self.doors.open[&a].2 == self.rules(*room, *d));
            if !stays && let Some((_, d, _)) = self.doors.open.remove(&a) {
                tokio::spawn(d.close());
            }
        }
        for (a, (what, opens, room, direct)) in want {
            if !self.doors.open.contains_key(&a) && self.doors.opening.insert(a) {
                self.open_door(a, what, opens, room, direct);
            }
        }
        Ok(())
    }

    fn room_of_invite(&self, id: &Hash) -> Res<Hash> {
        let k: Keys = self.store.get(&format!("invite {}", id.hex()))?.ok_or("there is no such invite")?;
        Ok(k.room)
    }

    /// Takes in changes of a room that came in at a door.
    pub fn learn(&mut self, room: &Hash, changes: Vec<SignedChange>) -> Res {
        self.wake(room)?;
        let cx = cx!(self);
        self.places.get_mut(room).ok_or("there is no such room")?.room.learn(cx, changes)?;
        Ok(())
    }

    fn is_inside(&self, room: &Hash) -> bool {
        self.places.get(room).is_some_and(|p| p.room.is_member(&self.me))
    }

    /// Whether someone has come with an invite who waits to be let in, or who may not know yet that they are in or that
    /// they were turned away.
    fn is_awaited(&self, room: &Hash, invite: &Hash) -> bool {
        let Some(p) = self.places.get(room) else { return false };
        let l = p.room.list();
        l.invites.get(invite).is_some_and(|i| i.turned_away)
            || l.waiting.values().any(|w| w.member.invite == Some(*invite))
            || l.members.iter().any(|(who, m)| m.invite == Some(*invite) && !p.room.has_keys(who))
    }

    fn rules(&self, room: Option<Hash>, direct: bool) -> Rules {
        let set = |r: Hash| self.list(&r).map(|l| l.settings.relay.clone()).unwrap_or_default();
        room.map_or((String::new(), self.outside, direct), |r| (set(r), self.may_use_public(&r), direct))
    }

    fn open_door(&self, address: [u8; 32], what: For, opens: Opens, room: Option<Hash>, direct: bool) {
        let rules = self.rules(room, direct);
        let (relays, public) = (room.map_or(vec![], |r| self.relays_for_strangers(&r)), rules.1);
        let (net, jobs) = (self.net.clone(), self.jobs.clone());
        tokio::spawn(async move {
            // Where a room allows no relay, the door has to say where it is, or nobody could come. Whoever makes a link is
            // told so. It never does that because a relay can't be reached: the network may only not be up yet.
            let hides = !direct && (public || !relays.is_empty());
            let r = net.open_door(opens.secret, opens.word, &relays, public, !hides).await;
            if let Ok(d) = &r
                && hides
            {
                // A link that names the relay is found sooner.
                for _ in 0..20 {
                    if !d.at().relays.is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            if let (Ok(d), Some(made)) = (&r, opens.made)
                && let Ok(ago) = u64::try_from(clock() - made)
            {
                d.expect_since(Duration::from_millis(ago));
            }
            jobs.run(move |n| {
                n.doors.opening.remove(&address);
                match r {
                    Ok(d) => {
                        n.doors.open.insert(address, (what, d, rules));
                        // It may have been turned off in the meantime.
                        n.refresh_doors();
                        n.door_is_open(&address);
                    }
                    Err(e) => warn!("a door couldn't be opened: {e}"),
                }
            });
        });
    }

    pub async fn close_doors(&mut self) {
        self.doors.talks.abort_all();
        self.doors.joining.drain(..).for_each(|j| j.task.abort());
        self.doors.writing.drain().for_each(|(_, t)| t.abort());
        let mut all = JoinSet::new();
        for (_, (_, d, _)) in self.doors.open.drain() {
            all.spawn(d.close());
        }
        while all.join_next().await.is_some() {}
    }

    pub fn doors_tick(&mut self) {
        self.names_tick();
        while self.doors.talks.try_join_next().is_some() {}
        if self.doors.code.as_ref().is_some_and(|c| c.until < clock()) {
            self.doors.code = None;
            self.tell(Event::Linking(Linking::Failed));
            self.dirty.doors = true;
        }
        if self.doors.looked.is_some_and(|t| t.elapsed() >= LOOK) {
            self.dirty.doors = true;
        }
        if self.doors.link_due
            && let Some(secret) = self.keeps.get::<[u8; 32]>("link")
            && let Some((_, d, _)) = self.doors.open.get(&warble_net::address_of(&secret))
            && !d.at().relays.is_empty()
        {
            let _ = self.my_link();
        }
        if self.doors.new_key_due && self.secrets().is_ok() {
            self.doors.new_key_due = false;
            if let Err(e) = self.needs_new_key() {
                warn!("no new key: {e}");
            }
        }
        self.keep_a_place();
        // Whoever has come in properly doesn't need the note that they may.
        let known: Vec<Hash> = self
            .doors
            .met
            .keys()
            .filter(|d| self.places.values().any(|p| p.room.list().device(d).is_some()))
            .copied()
            .collect();
        for d in known {
            self.doors.met.remove(&d);
            let _ = self.store.unset(&format!("met {}", d.hex()));
        }
        self.look_for_ways_back();
        if self.doors.new_looked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.doors.new_looked = Some(Instant::now());
            if let Err(e) = self.greet_strangers() {
                warn!("nobody can be told of this device: {e}");
            }
            if let Err(e) = self.leave_old_address() {
                warn!("this device stays at an address that a lost one knows: {e}");
            }
        }
        self.ask_the_silent();
        let due = |p: &Place| p.spares_due.is_some_and(|t| t <= Instant::now());
        for id in self.places.iter().filter(|(_, p)| due(p)).map(|(id, _)| *id).collect::<Vec<_>>() {
            if let Err(e) = self.renew_spares(&id) {
                warn!("no new spare addresses: {e}");
            }
        }
    }

    // ---- invites ----

    /// Leaves a few spare addresses in a room, so that others can make invites while this device is away.
    pub fn share_spares(&mut self, room: &Hash) -> Res {
        let Some(p) = self.places.get(room) else { return Ok(()) };
        if !p.is_room() || !p.room.is_member(&self.me) {
            return Ok(());
        }
        let left = self.spares(room)?.iter().filter(|(c, _)| c.device == self.me.device).count();
        if left < 2 { self.say_spares(room) } else { Ok(()) }
    }

    /// Someone came or went. Whoever came doesn't know the spare addresses from before, and those that someone knows who
    /// went aren't used any more.
    fn renew_spares(&mut self, room: &Hash) -> Res {
        let Some(p) = self.places.get_mut(room) else { return Ok(()) };
        p.spares_due = None;
        if !p.is_room() || !p.room.is_member(&self.me) {
            return Ok(());
        }
        let epoch = p.room.epoch().filter(|_| p.room.is_in());
        let Some(epoch) = epoch.filter(|e| p.room.readers(&self.store, e).is_ok_and(|(safe, all)| safe && all)) else {
            // The keys have yet to change.
            p.spares_due = Some(p.next_spares());
            return Ok(());
        };
        let list = p.room.list().clone();
        let known: Vec<_> = self.spares(room)?.into_iter().filter(|(_, all)| *all).map(|(c, _)| c.device).collect();
        // An invite that names people who never come leads to nobody while its maker is away.
        let now = clock();
        let is_around = |d: &Hash, who: &Hash| self.is_near(d) || now - self.last_seen(who) < LATELY;
        let of = |d: &Hash| list.owner_of(d).copied().filter(|who| is_around(d, who));
        let people: HashSet<_> = known.iter().filter_map(of).collect();
        let own = known.contains(&self.me.device);
        let p = self.places.get_mut(room).expect("it was there a moment ago");
        if own || people.len() >= ENOUGH {
            p.spares_due = (!own).then(|| Instant::now() + LOOK_AROUND);
            return Ok(());
        }
        // If all of them spoke at once, a large room would get many more than it needs.
        let turn = |d: &Hash| Hash::of("warble spares", &[&epoch.0, &d.0]);
        let mine = turn(&self.me.device);
        let first = list.devices().filter(|(d, _)| turn(d) < mine).count() / ENOUGH;
        if first > 0 && p.spares_turn.replace(epoch) != Some(epoch) {
            p.spares_due = Some(Instant::now() + TURNS * u32::try_from(first).unwrap_or(u32::MAX).min(100));
            return Ok(());
        }
        self.say_spares(room)
    }

    fn say_spares(&mut self, room: &Hash) -> Res {
        let mut new = vec![];
        for _ in 0..SPARES {
            new.push(self.contact()?);
        }
        self.say(room, &What::Spares(new))?;
        Ok(())
    }

    fn contact(&self) -> Res<Contact> {
        let secret: [u8; 32] = random();
        let address = warble_net::address_of(&secret);
        self.store.set(&format!("spare {}", hex(&address)), &secret)?;
        Ok(Contact { device: self.me.device, address })
    }

    /// The spare addresses of a room that no invite has used yet and nobody knows who isn't in it any more, each with
    /// whether everyone knows it who is.
    fn spares(&self, room: &Hash) -> Res<Vec<(Contact, bool)>> {
        let p = &self.places[room];
        let (mut all, mut used, mut readers) = (vec![], HashSet::new(), HashMap::new());
        for o in self.store.of_kind(p.room.n, OpKind::Other)?.into_iter().rev() {
            match o.what {
                Some(What::Spares(l)) => {
                    let e = o.link.epoch;
                    let (safe, known) = match readers.get(&e) {
                        Some(r) => *r,
                        None if readers.len() == EPOCHS => continue,
                        None => *readers.entry(e).or_insert(p.room.readers(&self.store, &e)?),
                    };
                    if safe {
                        all.extend(l.into_iter().filter(|c| c.device == o.link.by).map(|c| (c, known)));
                    }
                }
                Some(What::InviteKeys { contacts, .. }) => used.extend(contacts.into_iter().map(|c| c.address)),
                _ => {}
            }
        }
        all.retain(|(c, _): &(Contact, _)| !used.contains(&c.address) && p.room.list().device(&c.device).is_some());
        Ok(all)
    }

    /// Notes the keys of an invite that someone in the room made.
    pub fn note_invite(&mut self, room: &Hash, id: &Hash, answer: &[u8], contacts: &[Contact]) -> Res {
        if let Ok(answer) = <[u8; 32]>::try_from(answer) {
            let k = Keys { room: *room, answer, contacts: contacts.iter().take(16).cloned().collect() };
            self.store.set(&format!("invite {}", id.hex()), &k)?;
            self.dirty.doors = true;
            self.share_spares(room)?;
        }
        Ok(())
    }

    /// The last invite of this kind that was made here, if it is less than a day old, still works, and a new one would
    /// name nobody else.
    fn last_invite(&self, room: &Hash, history: bool) -> Option<RoomLink> {
        let l = self.store.get::<RoomLink>(&made(room, history)).ok()??;
        let list = self.list(room)?;
        let id = RoomLink::id(&l.secret);
        let i = list.invites.get(&id)?;
        let fresh = l.until > clock() + WEEK - DAY;
        // This device may have gone by another name back then, and that one's door stays shut.
        let k = self.store.get::<Keys>(&format!("invite {}", id.hex())).ok()??;
        let mine = k.contacts.first().is_some_and(|c| c.device == self.me.device);
        let named: HashSet<_> = k.contacts.iter().filter_map(|c| list.owner_of(&c.device)).collect();
        let all_here = k.contacts.iter().all(|c| list.device(&c.device).is_some());
        let is_new = |(c, _): &(Contact, bool)| list.owner_of(&c.device).is_some_and(|w| !named.contains(&w));
        if !all_here || k.contacts.len() <= OTHERS && self.spares(room).ok()?.iter().any(is_new) {
            return None;
        }
        (mine && fresh && !i.is_spent()).then_some(l)
    }

    /// Makes an invite. Whoever asks again a little later gets the same one.
    pub fn invite(&mut self, room: &Hash, history: bool) -> Res {
        if let Some(l) = self.last_invite(room, history)
            && let Some(address) = l.doors.first().copied()
        {
            self.store.set(&format!("link {}", hex(&address)), &l)?;
            self.refresh_doors();
            self.door_is_open(&address);
            return Ok(());
        }
        let p = self.places.get(room).ok_or("there is no such room")?;
        let secret: [u8; 32] = random();
        let answer: [u8; 32] = random();
        let until = clock() + WEEK;
        let id = RoomLink::id(&secret);
        let mut contacts = vec![self.contact()?];
        // The others that are named are those who are around the most, one device each.
        let mut others: Vec<_> = self.spares(room)?.into_iter().map(|(c, _)| c).collect();
        others.retain(|c| c.device != self.me.device);
        // Once for each, because links come and go meanwhile.
        others.sort_by_cached_key(|c| (!self.is_near(&c.device), Hash::of("warble pick", &[&id.0, &c.address])));
        let mut people = HashSet::new();
        let list = p.room.list().clone();
        others.retain(|c| list.owner_of(&c.device).is_some_and(|w| *w != self.me.id && people.insert(*w)));
        contacts.extend(others.into_iter().take(OTHERS));
        let card = InviteCard {
            key: RoomLink::key(&secret).public().to_vec(),
            answer: Single::from_seed(&answer).public().to_vec(),
            until,
            history,
            once: history,
        };
        let print = answer_print(&card.answer);
        self.act(room, Act::Invite(card))?;
        self.say(room, &What::InviteKeys { id, answer: answer.to_vec(), contacts: contacts.clone() })?;
        self.note_invite(room, &id, &answer, &contacts)?;
        let link = RoomLink {
            room: *room,
            name: room_name(&list),
            by: self.name_of(&self.me.id),
            secret,
            until,
            answer: print,
            here: Here::default(),
            doors: contacts.iter().map(|c| c.address).collect(),
            no_public: false,
        };
        self.store.set(&format!("link {}", hex(&contacts[0].address)), &link)?;
        self.store.set(&made(room, history), &link)?;
        self.refresh_doors();
        Ok(())
    }

    /// A door opened. If someone waits for the link that leads to it, here it is.
    fn door_is_open(&mut self, address: &[u8; 32]) {
        let Some((what, door, _)) = self.doors.open.get(address) else { return };
        if *what == For::Code {
            door.expect();
        }
        let mut here = door.at();
        match what {
            For::Invite => {
                let name = format!("link {}", hex(address));
                let Ok(Some(mut l)) = self.store.get::<RoomLink>(&name) else { return };
                let _ = self.store.unset(&name);
                door.expect();
                // Addresses that only work at home must not push out the one that works from elsewhere.
                here.direct.sort_by_key(|a| warble_net::is_private(a.ip()));
                here.relays.extend(self.relays_for_strangers(&l.room));
                here.relays.truncate(3);
                here.direct.truncate(6);
                let shows_ip = !here.direct.is_empty();
                (l.here, l.name) = (here, clean(&l.name, 48));
                l.no_public = self.list(&l.room).is_some_and(|x| !x.settings.relays);
                let card = self.list(&l.room).and_then(|x| Some(x.invites.get(&RoomLink::id(&l.secret))?.card.clone()));
                let history = card.is_some_and(|c| c.history);
                self.tell(Event::InviteLink { room: l.room, link: l.write(), history, shows_ip });
            }
            For::Person => {
                let _ = self.my_link();
            }
            For::Code => {
                if let Some(c) = &self.doors.code {
                    self.tell(match &c.bot {
                        None => Event::Linking(Linking::Code { words: c.secret.words(), until: c.until }),
                        Some((name, _)) => {
                            Event::Bots(Tell::Code { name: name.clone(), code: c.typed.clone(), until: c.until })
                        }
                    });
                }
            }
        }
    }

    pub fn read_invite(&self, text: &str) {
        self.tell(Event::InviteInfo(match RoomLink::read(text) {
            Some(l) if l.until < clock() => Err("expired"),
            Some(l) => Ok(InviteInfo { room: l.room, name: clean(&l.name, 48), by: clean(&l.by, 32), until: l.until }),
            None => Err("broken"),
        }));
    }

    pub fn join(&mut self, text: &str, name: Option<String>) -> Res {
        let link = RoomLink::read(text).ok_or("that is not an invite link")?;
        if self.places.get(&link.room).is_some_and(|p| p.room.is_member(&self.me)) {
            self.tell(Event::Joining(link.room, Joining::In(link.room)));
            self.look_in(link);
            return Ok(());
        }
        self.come_anew(link, name.map(|n| clean(&n, 32)).filter(|n| !n.is_empty()), false)
    }

    /// Goes to the doors of an invite from now on. `waits` says that the room has the request already.
    fn come_anew(&mut self, link: RoomLink, name: Option<String>, waits: bool) -> Res {
        self.stop_joining(&link.room);
        hold_invite(&self.store, None)?;
        let wish = Wish { link: link.write(), since: clock(), name, waits };
        self.go_in(link, wish);
        self.keep_joins()
    }

    pub fn stop_joining(&mut self, room: &Hash) {
        if let Some(j) = self.end_join(room)
            && j.wish.waits
        {
            self.say_no_more(j.link, j.wish.since);
        }
    }

    /// The invites that have let this person in, while the room isn't here yet. The room takes them for used, but for this
    /// person they still work, also if they stop in the middle and come back to it later.
    fn let_in_by(&self) -> Vec<(Hash, i64)> {
        self.store.get("joining let in").ok().flatten().unwrap_or_default()
    }

    fn note_let_in(&mut self, link: &RoomLink, yes: bool) {
        let (id, was) = (RoomLink::id(&link.secret), self.let_in_by());
        let mut all: Vec<_> = was.iter().filter(|(i, until)| *i != id && *until > clock()).copied().collect();
        if yes {
            all.push((id, link.until));
            // They don't wait for anyone any more.
            self.note_waits(&link.room, false);
        }
        if all != was {
            let _ = self.store.set("joining let in", &all);
        }
    }

    /// This person leaves a room that they may still be on their way into: someone else can have brought it here before the
    /// door has answered.
    pub fn give_up_on(&mut self, room: &Hash) {
        if self.end_join(room).is_some() {
            self.tell(Event::Joining(*room, Joining::Left));
        }
        if let Some(t) = self.doors.taking_back.remove(room) {
            t.abort();
        }
        self.doubt_no_more(room);
    }

    /// The requests that were answered with a no, which may not be the last word.
    fn doubts(&self) -> Vec<Doubt> {
        self.store.get(DOUBTED).ok().flatten().unwrap_or_default()
    }

    fn doubt_no_more(&mut self, room: &Hash) {
        if let Some(t) = self.doors.doubting.remove(room) {
            t.abort();
        }
        let mut all = self.doubts();
        let n = all.len();
        all.retain(|d| d.room != *room);
        if all.len() != n {
            let _ = self.store.set(DOUBTED, &all);
        }
    }

    /// Someone may have let them in while someone else said no, without hearing of each other. What the room makes of it is
    /// what counts, but the first answer doesn't know that. So this goes on asking for a while, with the same request:
    /// nobody has to answer it again, and the answer says no more than the first one did.
    fn doubt(&mut self, d: Doubt) {
        let Some(link) = RoomLink::read(&d.link) else { return self.doubt_no_more(&d.room) };
        let (net, jobs, public, room) = (self.net.clone(), self.jobs.clone(), self.outside, d.room);
        let task = tokio::spawn(async move {
            let me = tokio::task::id();
            let mut wait = 5.0f32;
            let kept = parts::Kept::default();
            loop {
                tokio::time::sleep(Duration::from_secs_f32(wait)).await;
                wait = (wait * 1.5).min(3600.0);
                let end = if d.until.min(link.until) < clock() {
                    None
                } else {
                    match go_in(&net, &jobs, &link, public, true, Why::Late(d.made), &kept).await {
                        Ok(Some(Joining::In(_))) => Some(()),
                        Ok(Some(Joining::Expired | Joining::Left)) => None,
                        Ok(_) => continue,
                        Err(e) => {
                            debug!("nobody says more about the no: {e}");
                            continue;
                        }
                    }
                };
                jobs.run(move |n| {
                    if n.doors.doubting.get(&room).is_none_or(|t| t.id() != me) {
                        return;
                    }
                    n.doubt_no_more(&room);
                    if end.is_some() {
                        n.call_me(&room, d.name);
                        n.tell(Event::Joining(room, Joining::In(room)));
                    }
                });
                return;
            }
        });
        self.doors.doubting.insert(room, task.abort_handle());
    }

    /// Takes the name that this person wanted to have in a room when they asked to come in.
    fn call_me(&mut self, room: &Hash, name: Option<String>) {
        if let Some(name) = name
            && let Err(e) = self.go_by(room, Profile { name, face: Icon::Letter, nick: true })
        {
            debug!("the name for this room wasn't taken: {e}");
        }
    }

    /// Tells the room that this person doesn't wait any more, or someone would let them in after all.
    /// They had used the invite at `since`.
    fn say_no_more(&mut self, link: RoomLink, since: i64) {
        let (net, jobs, room) = (self.net.clone(), self.jobs.clone(), link.room);
        let public = self.outside;
        let task = tokio::spawn(async move {
            let mut wait = 3.0f32;
            while link.until > clock() {
                match go_in(&net, &jobs, &link, public, true, Why::Not(since), &parts::Kept::default()).await {
                    Ok(Some(Joining::In(room))) => {
                        // Someone was faster.
                        jobs.run(move |n| n.tell(Event::Joining(room, Joining::In(room))));
                        return;
                    }
                    Ok(Some(_)) => return,
                    Ok(None) => {}
                    Err(e) => debug!("nobody heard it yet: {e}"),
                }
                tokio::time::sleep(Duration::from_secs_f32(wait)).await;
                wait = (wait * 1.5).min(300.0);
            }
        });
        self.doors.taking_back.insert(room, task.abort_handle());
    }

    fn go_in(&mut self, link: RoomLink, wish: Wish) {
        let (net, jobs, l, room) = (self.net.clone(), self.jobs.clone(), link.clone(), link.room);
        let public = self.outside;
        if let Some(t) = self.doors.taking_back.remove(&link.room) {
            t.abort();
        }
        // This is a request of its own.
        self.doubt_no_more(&room);
        self.tell(Event::Joining(room, Joining::Looking { name: link.name.clone(), asked: wish.waits }));
        let task = tokio::spawn(async move {
            let me = tokio::task::id();
            let mut wait = 3.0f32;
            let mut again = false;
            // A door that has to call goes on looking often for 20 seconds after a note, so no pause may be longer than that.
            let most = if l.here.direct.is_empty() { 60.0 } else { 15.0 };
            let kept = parts::Kept::default();
            loop {
                if l.until < clock() {
                    jobs.run(move |n| n.joined(room, me, Joining::Expired));
                    return;
                }
                match go_in(&net, &jobs, &l, public, std::mem::replace(&mut again, true), Why::In, &kept).await {
                    Ok(Some(end)) => {
                        jobs.run(move |n| n.joined(room, me, end));
                        return;
                    }
                    Ok(None) => wait = 3.0,
                    Err(e) => {
                        debug!("nobody let us in yet: {e}");
                        if matches!(e, Fail::Version) {
                            jobs.run(move |n| n.tell(Event::Joining(room, Joining::Strange)));
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs_f32(wait)).await;
                wait = (wait * 1.5).min(most);
            }
        });
        self.doors.joining.push(Join { link, wish, task: task.abort_handle() });
    }

    /// Knocks at the doors of a room that this person is in already, if nobody there can be reached. Both sides may have
    /// other addresses since they last met, and the invite leads to the door all the same.
    pub(crate) fn look_in(&mut self, link: RoomLink) {
        if let Some((_, t)) = self.doors.looks_in.take() {
            t.abort();
        }
        if !self.is_alone_in(&link.room) {
            return;
        }
        let (net, jobs, public, room) = (self.net.clone(), self.jobs.clone(), self.outside, link.room);
        let task = tokio::spawn(async move {
            let look = async {
                for wait in [3, 6, 12, 24] {
                    // Someone who answered may have been alone, too.
                    if !jobs.ask(move |n| n.is_alone_in(&room)).await.unwrap_or_default() {
                        return;
                    }
                    if let Err(e) = go_in(&net, &jobs, &link, public, true, Why::Back, &parts::Kept::default()).await {
                        debug!("nobody at the doors of a room: {e}");
                    }
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
            };
            let _ = tokio::time::timeout(LOOK_IN, look).await;
        });
        self.doors.looks_in = Some((room, task.abort_handle()));
    }

    /// Whoever leaves a room doesn't want to be let in again by what still looks for the others.
    pub fn stop_looking(&mut self, room: &Hash) {
        if let Some((_, t)) = self.doors.looks_in.take_if(|(r, _)| r == room) {
            t.abort();
        }
    }

    /// Whether this person is in a room and has no link to anyone else there.
    fn is_alone_in(&self, room: &Hash) -> bool {
        let Some(p) = self.places.get(room).filter(|p| p.room.is_member(&self.me)) else { return false };
        let others = p.room.list().members.iter().filter(|(w, _)| **w != self.me.id);
        !others.flat_map(|(_, m)| m.devices.keys()).any(|d| p.room.is_linked(d))
    }

    /// Whether this device is at the doors of a room right now.
    pub fn joins(&self, room: &Hash) -> bool {
        self.doors.joining.iter().any(|j| j.link.room == *room)
    }

    fn joined(&mut self, room: Hash, by: tokio::task::Id, end: Joining) {
        if self.join_to(&room).is_none_or(|j| j.task.id() != by) {
            // It was given up while this was on its way. If they are in the room all the same, they hear of it.
            if matches!(&end, Joining::In(r) if self.places.get(r).is_some_and(|p| p.room.is_member(&self.me))) {
                self.tell(Event::Joining(room, end));
            }
            return;
        }
        if let Some(j) = self.end_join(&room) {
            if let Joining::In(room) = &end {
                self.call_me(room, j.wish.name.clone());
            }
            self.note_let_in(&j.link, false);
            if end == Joining::Refused {
                let Wish { link, since, name, .. } = j.wish;
                let d = Doubt { room, link, made: since, name, until: clock() + DOUBTS };
                let mut all = self.doubts();
                all.push(d.clone());
                let _ = self.store.set(DOUBTED, &all);
                self.doubt(d);
            }
        }
        self.tell(Event::Joining(room, end));
    }

    /// Notes what people in a room are called, and tells those who have no link to the device it came from.
    pub fn take_names(&mut self, room: &Hash, names: Vec<Signed<Named>>, from: Option<&Hash>) -> Res {
        self.wake(room)?;
        let cx = cx!(self);
        let p = self.places.get_mut(room).ok_or("there is no such chat")?;
        // The change that lets someone in can still be on its way.
        let (names, early): (Vec<_>, Vec<_>) = names.into_iter().partition(|n| p.room.person_of(&n.what.by).is_some());
        p.early.extend(early.into_iter().filter(|n| pack(n).len() <= SMALL).take(EARLY - p.early.len()));
        let new = p.room.take_names(cx, names)?;
        if new.is_empty() {
            return Ok(());
        }
        let others = from.map(|d| p.room.beyond(d)).unwrap_or_default();
        for (who, n) in &new {
            self.want_icon(&n.what.profile.face, who, room)?;
            if *who == self.me.id {
                self.recall_name(&n.what)?;
            }
            self.dirty.people.insert(*who);
        }
        let names: Vec<_> = new.into_iter().map(|(_, n)| n).collect();
        // Whoever has a new name tells it. When others pass names on, most have them already, so they are only offered.
        let told = from == Some(&self.me.device);
        let theirs = self.places[room].room.known_among(&names);
        for d in others {
            match self.heard.get(&d).map(|h| h.names).unwrap_or_default() {
                _ if told => self.send(&d, &Wire::Names(*room, names.clone())),
                AsksForNames::No => self.send(&d, &Wire::Names(*room, names.clone())),
                AsksForNames::Yes => self.send(&d, &Wire::NamesKnown(*room, theirs.clone())),
                // They will say something soon, and then hear of all of them.
                AsksForNames::Unsure => {}
            }
        }
        Ok(())
    }

    /// Says which names are known here, so that nobody has to be sent any that they have. Those that were said in the room
    /// come with its messages. This comes first on every link.
    pub fn ask_names(&mut self, d: &Hash) {
        let mut all = vec![];
        for (id, p) in &mut self.places {
            if p.room.list().device(d).is_some() {
                all.push((*id, names_hash(&p.room.known_names(&self.me, d, false))));
                p.names_due.get_or_insert((Instant::now() + NAMES_WAIT, 0)).1 = 0;
            }
        }
        self.send(d, &Wire::NamesHash(all));
    }

    /// An older version doesn't ask for names, so it is sent those that it may have missed.
    pub fn names_the_old_way(&mut self, d: &Hash) {
        let Some(h) = self.heard.get_mut(d).filter(|h| h.names == AsksForNames::Unsure) else { return };
        h.names = AsksForNames::No;
        for (id, p) in &self.places {
            let news = if p.room.list().device(d).is_some() { p.room.news(&self.me) } else { vec![] };
            if !news.is_empty() {
                self.send(d, &Wire::Names(*id, news));
            }
        }
    }

    pub fn on_names_hash(&mut self, d: &Hash, all: &[(Hash, Hash)]) {
        self.heard.entry(*d).or_default().names = AsksForNames::Yes;
        for (room, theirs) in all {
            let Some(p) = self.places.get(room).filter(|p| p.room.list().device(d).is_some()) else { continue };
            let known = p.room.known_names(&self.me, d, *theirs == ALL_NAMES);
            if names_hash(&known) != *theirs {
                self.send(d, &Wire::NamesKnown(*room, known));
            }
        }
    }

    pub fn on_names_known(&mut self, d: &Hash, room: &Hash, theirs: Vec<(u64, Moment)>) {
        if !self.relevant(room, d) {
            return;
        }
        let Some(p) = self.places.get_mut(room) else { return };
        // Many may say so at once, and one answer is enough.
        p.names_asked.retain(|_, t| t.elapsed() < NAMES_WAIT);
        let (mut lacks, strange) = p.room.lacks_names(&theirs);
        if strange > 0 && theirs.len() <= NAMES_MOST {
            p.names_offered.insert(*d, theirs);
        }
        lacks.retain(|k| !p.names_asked.contains_key(k));
        if !lacks.is_empty() {
            p.names_asked.extend(lacks.iter().map(|k| (*k, Instant::now())));
            p.names_due.get_or_insert((Instant::now() + NAMES_WAIT, 0));
            self.send(d, &Wire::NamesWanted(*room, lacks));
        }
    }

    /// The list of a room has changed, so names that were offered before may belong to someone now.
    pub fn look_at_offered_names(&mut self, room: &Hash) {
        let Some(p) = self.places.get_mut(room) else { return };
        let all = std::mem::take(&mut p.names_offered);
        for (d, theirs) in all {
            if self.net.link(&d).is_some() {
                self.on_names_known(&d, room, theirs);
            }
        }
        // Someone new in the list may have been in an offer that a later one took the place of.
        if let Some(p) = self.places.get_mut(room).filter(|p| p.room.lacks_a_name()) {
            p.names_due.get_or_insert((Instant::now() + NAMES_WAIT, 0));
        }
    }

    pub fn on_names_wanted(&mut self, d: &Hash, room: &Hash, which: Vec<u64>) {
        let Some(p) = self.places.get(room).filter(|p| p.room.list().device(d).is_some()) else { return };
        for some in p.room.names_for(&self.me, d, &which.into_iter().collect()).chunks(NAMES_AT_ONCE) {
            self.send(d, &Wire::Names(*room, some.to_vec()));
        }
    }

    /// Asks around once more for names that never came, for example because whoever was asked is gone.
    fn names_tick(&mut self) {
        let mut ask = vec![];
        for (id, p) in &mut self.places {
            let Some((_, times)) = p.names_due.take_if(|(t, _)| *t <= Instant::now()) else { continue };
            // Someone may have no name at all, so this ends after a while.
            if times < NAMES_TRIES && p.room.lacks_a_name() {
                p.names_due = Some((Instant::now() + NAMES_WAIT * 2u32.pow(times), times + 1));
                let asks = |d: &&Hash| self.heard.get(d).is_some_and(|h| h.names == AsksForNames::Yes);
                let mut who: Vec<_> = p.room.linked().filter(asks).copied().collect();
                who.sort_by_key(|d| Hash::of("asked for names", &[&d.0, &times.to_le_bytes()]));
                let all = vec![(*id, ALL_NAMES)];
                ask.extend(who.into_iter().take(NAMES_FROM).map(|d| (d, all.clone())));
            }
        }
        for (d, all) in ask {
            self.send(&d, &Wire::NamesHash(all));
        }
    }

    /// When this person left a room, or 0.
    pub fn left_at(&self, room: &Hash) -> i64 {
        let list = self.list(room);
        let here = list.as_ref().and_then(|l| l.gone.get(&self.me.id)).filter(|g| g.by == self.me.id).map(|g| g.at);
        self.keeps.get::<i64>(&format!("left/{}", room.hex())).max(here).unwrap_or(0)
    }

    /// Takes in the room that a door led to.
    fn enter(&mut self, room: &Hash, w: Welcome) -> Res {
        if w.changes.first().map(SignedChange::id) != Some(*room) {
            return Err("it is another room".into());
        }
        if self.places.contains_key(room) {
            self.learn(room, w.changes)?;
        } else {
            let r = Room::enter(cx!(self), w.changes)?;
            if r.id != *room {
                return Err("it is another room".into());
            }
            self.add_place(r);
        }
        self.take_names(room, w.names, None)?;
        self.keep::<i64>(&format!("left/{}", room.hex()), None)?;
        self.keep(&format!("room/{}", room.hex()), Some(&true))?;
        self.is_back_in(room)?;
        self.no_bye(room)?;
        self.bring_devices(room);
        self.refresh_now();
        // The first one is the device behind the door.
        for (i, (d, here)) in w.near.into_iter().enumerate() {
            if i == 0 { self.net.met(&d, here, true) } else { self.net.found(&d, here) }
        }
        self.meet_at_relay(room);
        Ok(())
    }

    /// Where everyone in a room is, for someone who has just come in.
    pub fn near(&self, room: &Hash) -> Vec<(Hash, Here)> {
        let mut out = vec![(self.me.device, self.here())];
        for d in self.linked_in(room) {
            let mut here = self.heard.get(&d).map(|h| h.here.clone()).unwrap_or_default();
            if let Some(l) = self.net.link(&d) {
                if let Some(a) = l.seen_at() {
                    here.direct.insert(0, a);
                }
                // They may not have said yet at which relay they are, or are at another one by now.
                if let Some(r) = self.net.relay_of(&l).filter(|r| !here.relays.contains(r)) {
                    here.relays.insert(0, r);
                }
            }
            out.push((d, here));
        }
        out
    }

    fn welcome(&self, room: &Hash) -> Welcome {
        self.welcome_back(room, &[])
    }

    /// The same for someone who has the member list up to these changes.
    fn welcome_back(&self, room: &Hash, known: &[Hash]) -> Welcome {
        let r = &self.places[room].room;
        let known = &known[..known.len().min(KNOWN)];
        Welcome { changes: r.members().missing(known), near: self.near(room), names: r.names() }
    }

    /// The latest changes that are here from when this person was in a room before.
    fn known(&self, room: &Hash) -> Vec<Hash> {
        let Some(p) = self.places.get(room) else { return vec![] };
        p.room.members().missing(&[]).iter().rev().take(KNOWN).map(SignedChange::id).collect()
    }

    /// What this person did last in a room that they left, with what it builds on.
    fn last_changes(&self, room: &Hash) -> Vec<SignedChange> {
        let Some(p) = self.places.get(room).filter(|p| !p.room.is_member(&self.me)) else { return vec![] };
        let mut size = 0;
        let small = |c: &SignedChange| {
            size += pack(c).len();
            size <= BROUGHT_MOST
        };
        let all = p.room.members().missing(&[]).into_iter().rev().take(BROUGHT).take_while(small);
        let mut all: Vec<_> = all.collect();
        all.reverse();
        all
    }

    /// Takes in what somebody at a door did before the room could hear of it. Only a device that counts here may say
    /// something, or whoever was removed could fill the list of everyone with things from before.
    fn hear_at_door(&mut self, id: &Hash, a: &Asks, changes: Vec<SignedChange>) -> Res {
        let room = self.room_of_invite(id)?;
        let (who, device) = (a.joining.person.id(), a.joining.device.what.id());
        let here =
            self.list(&room).is_some_and(|l| l.members.get(&who).is_some_and(|m| m.devices.contains_key(&device)));
        if here && check_device(&a.joining.person, &a.joining.device) && changes.len() <= BROUGHT {
            self.learn(&room, changes)?;
        }
        Ok(())
    }

    /// Makes a request for the keys of a room that goes along at the door. Only one of them is on its way to a room at a
    /// time, because each answer is a change of the keys for everyone.
    fn request_keys(&mut self, room: &Hash) -> Option<Signed<Package>> {
        let lately = self.doors.asked.get(room).is_some_and(|(at, _)| at.elapsed() < LATE);
        if lately || self.places.get(room).is_some_and(|p| p.room.is_in()) {
            return None;
        }
        let r = room::Request::new(&self.me, *room, self.now);
        let r = r.inspect_err(|e| debug!("the keys can't be asked for at the door: {e}")).ok()?;
        let package = r.package.clone();
        // Someone may have to let this person in first, so an answer can come much later.
        self.doors.asked.retain(|_, (at, r)| r.is_some() || at.elapsed() < LATE);
        self.doors.asked.insert(*room, (Instant::now(), Some(r)));
        Some(package)
    }

    /// The room is here now, so it can wait for the answer.
    fn asked_at_door(&mut self, room: &Hash) {
        if let Some(r) = self.doors.asked.get_mut(room).and_then(|(_, r)| r.take())
            && let Some(p) = self.places.get_mut(room)
        {
            p.room.asked_at_door(cx!(self), r);
        }
    }

    /// The keys came from the door, or don't.
    fn on_door_keys(&mut self, room: &Hash, k: Option<DoorKeys>) {
        let keys = k.and_then(|k| {
            let r = self.learn(room, k.changes);
            r.inspect_err(|e| debug!("what came with the keys makes no sense: {e}")).ok().map(|()| k.keys)
        });
        debug!("the keys {} from the door", if keys.is_some() { "came" } else { "don't come" });
        let cx = cx!(self);
        if let Some(p) = self.places.get_mut(room)
            && let Err(e) = p.room.from_door(cx, keys)
        {
            debug!("the keys from the door can't be used: {e}");
        }
    }

    /// Someone who was just let in here asks for the keys. Gives the way on which they come.
    fn at_door(&mut self, room: &Hash, device: Hash, p: Signed<Package>) -> Option<KeysCome> {
        let cx = cx!(self);
        let r = &mut self.places.get_mut(room)?.room;
        let has = r.members().heads();
        if p.what.room != *room || !r.at_door(cx, device, p) {
            return None;
        }
        let (to, keys) = oneshot::channel();
        self.doors.keys.insert((*room, device), AtDoor { to, has });
        Some(keys)
    }

    /// The room has the keys for someone at a door here.
    pub fn give_keys(&mut self, room: &Hash, device: Hash, keys: room::Keys) {
        let Some(at) = self.doors.keys.remove(&(*room, device)) else { return };
        let Some(p) = self.places.get(room) else { return };
        let _ = at.to.send(DoorKeys { keys, changes: p.room.members().missing(&at.has) });
    }

    /// Whoever was at a door here is gone. If they came once more in the meantime, someone else waits by now.
    pub fn left_door(&mut self, room: &Hash, device: Hash) {
        if self.doors.keys.get(&(*room, device)).is_none_or(|a| a.to.is_closed()) {
            self.doors.keys.remove(&(*room, device));
            if let Some(p) = self.places.get_mut(room) {
                p.room.left_door(&device);
            }
        }
    }

    /// What to say to someone with this invite.
    fn greeting(&self, id: &Hash, exporter: &[u8; 32]) -> Greeting {
        let Ok(Some(k)) = self.store.get::<Keys>(&format!("invite {}", id.hex())) else { return Greeting::Unknown };
        // Only those who are in the room know what counts there, and "off" outweighs what everyone else says.
        let Some(l) = self.list(&k.room).filter(|l| l.members.contains_key(&self.me.id)) else {
            return Greeting::Unknown;
        };
        let Some(i) = l.invites.get(id) else { return Greeting::Unknown };
        let state = if i.off.is_some() || (i.card.once && i.used > 0) {
            State::Off
        } else if i.card.until < clock() {
            State::Expired
        } else if l.is_full() {
            State::Full
        } else {
            State::Good
        };
        let key = Single::from_seed(&k.answer);
        if key.public() != i.card.answer {
            return Greeting::Unknown;
        }
        let proof = key.sign(Use::Answer, &pack(&(exporter, state)));
        Greeting::Room { state, key: key.public().to_vec(), proof }
    }

    /// Lets someone in, or puts them on the list of those who wait.
    fn let_in(&mut self, id: &Hash, a: &Asks, known: &[Hash], first: bool) -> Res<Reply> {
        let k: Keys = self.store.get(&format!("invite {}", id.hex()))?.ok_or("there is no such invite")?;
        let who = a.joining.person.id();
        let device = a.joining.device.what.id();
        let list = self.list(&k.room).ok_or("there is no such room")?;
        if !check_device(&a.joining.person, &a.joining.device) || a.joining.invite != *id {
            return Err("it doesn't check out".into());
        }
        // This room may not have heard yet that the device was taken off, or its person isn't in it.
        if self.is_out(&who, &device) {
            return Ok(Reply::No(State::Off));
        }
        if let Some(m) = list.members.get(&who) {
            // Their device may have another address by now.
            if m.devices.get(&device).is_none_or(|d| d.version < a.joining.device.what.version) {
                self.act(&k.room, Act::Device(Box::new(a.joining.device.clone())))?;
            }
        } else if let Some((made, sig)) = &a.not {
            if list.waiting.contains_key(&who) {
                self.act(&k.room, Act::TakeBack { who, device, made: *made, sig: sig.clone() })?;
            }
            return Ok(Reply::No(State::Off));
        } else if first
            && !list.waiting.contains_key(&who)
            && let Err(e) = self.act(&k.room, Act::Join(a.joining.clone()))
        {
            debug!("they can't come in: {e}");
            return Ok(match self.greeting(id, &[0; 32]) {
                Greeting::Room { state, .. } if state != State::Good => Reply::No(state),
                _ => Reply::No(State::Off),
            });
        }
        let list = self.list(&k.room).ok_or("there is no such room")?;
        if list.members.contains_key(&who) {
            self.refresh_now();
            // They may be gone again before they could say it in the room.
            self.name_at_door(&k.room, a, &device)?;
            self.net.met(&device, a.here.clone(), false);
            self.meet_at_relay(&k.room);
            return Ok(Reply::In(self.welcome_back(&k.room, known)));
        }
        if !list.waiting.contains_key(&who) {
            return Ok(Reply::No(State::Off));
        }
        self.name_at_door(&k.room, a, &device)?;
        Ok(Reply::Waits(self.who_lets_in(&k.room)))
    }

    /// Someone with a version that doesn't fit this one came with an invite. Whoever made it hears of that once, because
    /// they may be the one who has to update, and anyone with the link could go on with it all day.
    fn other_version(&mut self, id: &Hash) {
        let Ok(room) = self.room_of_invite(id) else { return };
        let mine = self.list(&room).is_some_and(|l| l.invites.get(id).is_some_and(|i| i.by == self.me.id));
        if mine && self.doors.other_versions.insert(*id) {
            self.tell(Event::OtherVersion(room));
        }
    }

    /// What someone who waits at a door may not have heard of: that they were removed, and what came before. Nobody else may
    /// be there to tell them.
    fn told_outside(&self, id: &Hash, device: &Hash, known: &[Hash]) -> Vec<SignedChange> {
        let Ok(room) = self.room_of_invite(id) else { return vec![] };
        let all = self.places.get(&room).map(|p| p.room.members().missing_outside(device, known)).unwrap_or_default();
        if all.iter().map(|c| pack(c).len()).sum::<usize>() > TOLD_MOST { vec![] } else { all }
    }

    /// Notes what someone at the door is called, and tells the others.
    fn name_at_door(&mut self, room: &Hash, a: &Asks, device: &Hash) -> Res {
        let Some(name) = a.name.as_deref().filter(|n| n.what.by == *device) else { return Ok(()) };
        // The others have to know who came before they can know what they are called.
        self.pump();
        self.take_names(room, vec![name.clone()], Some(device))
    }

    /// What some of those are called who may let others in, the ones who are online first.
    fn who_lets_in(&self, room: &Hash) -> Vec<String> {
        let Some(l) = self.list(room) else { return vec![] };
        let mut all: Vec<_> = l.members.iter().filter(|(w, _)| self.runs(room, w)).map(|(w, m)| (*w, m.role)).collect();
        // Here, too.
        all.sort_by_cached_key(|(w, role)| (*w != self.me.id && !self.is_online(w), std::cmp::Reverse(*role), *w));
        let name = |w: &Hash| self.profile(w, Some(room)).map(|p| clean(&p.name, 32)).filter(|n| !n.is_empty());
        // Three are enough to say that there are others, too.
        all.iter().filter_map(|(w, _)| name(w)).take(3).collect()
    }

    /// The peers are needed before the current step is over.
    pub fn refresh_now(&mut self) {
        self.dirty.peers = false;
        self.refresh_peers();
    }

    // ---- who comes to a door ----

    pub fn on_knock(&mut self, t: Talk) {
        if self.doors.talks.len() > 100 {
            return;
        }
        let what = self.doors.open.get(&t.door).map(|(w, ..)| *w);
        let front = t.door == warble_net::address_of(&self.account.address);
        if what.is_none() && !front {
            return;
        }
        let jobs = self.jobs.clone();
        self.doors.talks.spawn(async move {
            if let Err(e) = serve(t, what, &jobs).await {
                debug!("a talk at a door ended: {e}");
            }
        });
    }

    // ---- direct messages from people who aren't in any room ----

    pub fn my_link(&mut self) -> Res {
        let Some(secret) = self.keeps.get::<[u8; 32]>("link") else {
            self.keep("link", Some(&random::<32>()))?;
            self.refresh_doors();
            return Ok(());
        };
        let door = warble_net::address_of(&secret);
        let Some((_, d, _)) = self.doors.open.get(&door) else {
            self.dirty.doors = true;
            return Ok(());
        };
        let mut here = d.at();
        here.relays.truncate(1);
        // Without a relay, only an address would lead here, and this link doesn't show any.
        self.doors.link_due = self.outside && here.relays.is_empty();
        if self.doors.link_due {
            self.tell(Event::DmLink(None));
            return Ok(());
        }
        let l = DmLink { who: self.me.id, name: self.name_of(&self.me.id), door, here };
        self.tell(Event::DmLink(Some(l.write())));
        Ok(())
    }

    pub fn new_dm_link(&mut self) -> Res {
        self.keep("link", Some(&random::<32>()))?;
        self.refresh_doors();
        Ok(())
    }

    pub fn read_dm_link(&self, text: &str) {
        self.tell(Event::DmInfo(match DmLink::read(text) {
            Some(l) if l.who == self.me.id => Err("own"),
            Some(l) => Ok(DmInfo { who: l.who, name: clean(&l.name, 32), known: self.is_known(&l.who) }),
            None => Err("broken"),
        }));
    }

    /// Whether there is a way to this person without their link.
    fn is_known(&self, who: &Hash) -> bool {
        self.places.values().any(|p| p.room.list().members.contains_key(who))
    }

    /// Writes to the person behind a link.
    pub fn write_to(&mut self, link: &str, text: String) -> Res {
        let link = DmLink::read(link).ok_or("that is not a link to a person")?;
        let who = link.who;
        if who == self.me.id {
            return Err("that is your own link".into());
        }
        // Writing back is an answer as well.
        self.answer_request(&who, true)?;
        self.store.unset(&format!("refused {}", who.hex()))?;
        if self.is_known(&who) {
            self.direct(&who)?;
            return self.post(&who, text, None, vec![], None);
        }
        self.name_asked(&link);
        let texts = self.doors.asking.remove(&who).map(|a| a.texts).unwrap_or_default();
        self.doors.asking.insert(who, Asking { link, texts });
        self.say_more(&who, &text)
    }

    /// Adds to a message request that is still waiting.
    pub fn say_more(&mut self, who: &Hash, text: &str) -> Res {
        let a = self.doors.asking.get_mut(who).ok_or("nobody was asked")?;
        let text: String = text.trim().chars().take(4000).collect();
        if !text.is_empty() && a.texts.len() < 10 {
            a.texts.push((clock(), text));
        }
        self.store.set(&format!("asking {}", who.hex()), a)?;
        self.write_on(who);
        self.dirty.people.insert(*who);
        self.dirty.chats.insert(*who);
        Ok(())
    }

    /// Goes on knocking until someone has answered.
    fn write_on(&mut self, who: &Hash) {
        let Some(a) = self.doors.asking.get(who) else { return };
        let (net, jobs, link, who) = (self.net.clone(), self.jobs.clone(), a.link.clone(), *who);
        let public = self.outside;
        let task = tokio::spawn(async move {
            let mut wait = 5.0f32;
            loop {
                match knock_on(&net, &jobs, &link, public).await {
                    Ok(true) => return,
                    Ok(false) => debug!("there are too many requests already"),
                    Err(e) => debug!("no answer yet: {e}"),
                }
                tokio::time::sleep(Duration::from_secs_f32(wait)).await;
                wait = (wait * 1.6).min(300.0);
            }
        });
        if let Some(old) = self.doors.writing.insert(who, task.abort_handle()) {
            old.abort();
        }
    }

    /// The chat with someone who hasn't answered yet.
    pub fn asking_view(&self, who: &Hash) -> Option<crate::api::ChatView> {
        let a = self.doors.asking.get(who)?;
        let me = self.me.id;
        let msgs = a.texts.iter().enumerate().map(|(i, (at, text))| crate::api::MsgView {
            text: text.clone(),
            wait: (i + 1 == a.texts.len()).then_some(crate::api::Wait::Person(*who)),
            ..crate::chat::blank(Hash::of("warble unsent", &[&who.0, &at.to_be_bytes()]), me, *at)
        });
        Some(crate::api::ChatView { id: *who, msgs: msgs.collect(), newest: true, ..crate::api::ChatView::default() })
    }

    /// They said yes, and a chat has begun.
    pub fn after_direct(&mut self, room: &Hash, who: &Hash) -> Res {
        let Some(a) = self.doors.asking.remove(who) else { return Ok(()) };
        self.store.unset(&format!("asking {}", who.hex()))?;
        // They keep the time they were written at, and stand before whatever the other one has said since.
        self.wake(room)?;
        let cx = cx!(self);
        let p = self.places.get_mut(room).ok_or("there is no such chat")?;
        for (at, text) in a.texts {
            p.room.say_late(cx, &What::text(text), at)?;
        }
        self.dirty.chats.insert(*room);
        self.dirty.people.insert(*who);
        Ok(())
    }

    fn verdict(&mut self, l: Letter) -> Res<Verdict> {
        let who = l.who;
        if who == self.me.id {
            return Err("that is this person".into());
        }
        if !self.directs(&who).is_empty() {
            return Ok(Verdict::Yes(Box::new(self.myself())));
        }
        // Both wrote to each other, so there is nothing left to decide.
        if !self.is_blocked(&who) && self.doors.asking.contains_key(&who) {
            self.begin(l)?;
            return Ok(Verdict::Yes(Box::new(self.myself())));
        }
        let refused = self.store.get::<bool>(&format!("refused {}", who.hex()))?.is_some();
        if self.is_blocked(&who) || refused {
            return Ok(Verdict::Waits);
        }
        let new = !self.doors.letters.contains_key(&who);
        if new && self.doors.letters.len() >= REQUESTS {
            return Ok(Verdict::Full);
        }
        if self.doors.letters.get(&who).is_none_or(|o| o.text != l.text || o.name != l.name) {
            self.store.set(&format!("letter {}", who.hex()), &l)?;
            self.name_letter(&l);
            self.doors.letters.insert(who, l);
            self.dirty.requests = true;
            self.dirty.people.insert(who);
        }
        Ok(Verdict::Waits)
    }

    pub fn answer_request(&mut self, who: &Hash, yes: bool) -> Res {
        let Some(l) = self.doors.letters.get(who).cloned() else { return Ok(()) };
        self.drop_letter(who)?;
        if !yes {
            self.store.set(&format!("refused {}", who.hex()), &true)?;
            return Ok(());
        }
        self.begin(l)
    }

    fn drop_letter(&mut self, who: &Hash) -> Res {
        self.doors.letters.remove(who);
        self.store.unset(&format!("letter {}", who.hex()))?;
        self.dirty.requests = true;
        self.dirty.people.insert(*who);
        Ok(())
    }

    /// Opens a chat with whoever wrote this.
    fn begin(&mut self, l: Letter) -> Res {
        let who = &l.who;
        self.drop_letter(who)?;
        let r = Room::create(cx!(self), Kind::Direct(Box::new(l.person)))?;
        let id = self.add_place(r);
        for c in self.own_cards() {
            let _ = self.act(&id, Act::Device(Box::new(c)));
        }
        self.keep_dm(who)?;
        self.spread_profile(Some(&id))?;
        // What they wrote shows until their own message arrives.
        for name in ["first", "unheard"] {
            self.store.set(&format!("{name} {}", id.hex()), &(l.at, &l.text))?;
        }
        self.after_direct(&id, who)
    }

    // ---- a device that the others don't know yet ----

    /// Whoever put this device into a room may have been out of it already, without having heard of that. Then what they
    /// did doesn't count, this device falls off the list again, and it still has to find its way back.
    fn note_fallen_off(&mut self) -> Res {
        // A bot runs on one device at a time. One that another took the place of must not come back.
        if self.account.bot.is_some() {
            return Ok(());
        }
        let (me, card) = (&self.me.id, &self.me.card.what);
        let mut lost: Vec<Hash> = self.store.get("lost rooms")?.unwrap_or_default();
        let mut more = vec![];
        for (id, p) in self.places.iter().filter(|(_, p)| p.kind != Kind::Own) {
            let l = p.room.list();
            let fell = l.members.get(me).is_some_and(|m| !m.devices.contains_key(&self.me.device));
            // If it was taken off, or went when its person did, only another device of theirs brings it back.
            let went = l.off.contains_key(&self.me.device)
                || l.last.get(&self.me.device).is_some_and(|(_, at)| *at >= card.made);
            if fell && !went && !lost.contains(id) {
                lost.push(*id);
                more.extend(l.devices().map(|(_, c)| c.clone()));
            }
        }
        if more.is_empty() {
            return Ok(());
        }
        let mut cards: Vec<DeviceCard> = self.store.get("lost cards")?.unwrap_or_default();
        cards.retain(|c| !more.iter().any(|m| m.id() == c.id()));
        cards.extend(more);
        self.store.set("lost cards", &cards)?;
        self.store.set("lost rooms", &lost)?;
        self.look_again();
        Ok(())
    }

    /// Goes to the doors of the members of rooms that don't know this device.
    fn look_for_ways_back(&mut self) {
        if let Err(e) = self.note_fallen_off() {
            warn!("rooms that this device fell out of aren't noted: {e}");
        }
        let rooms = match self.lost_rooms() {
            Ok(r) if !r.is_empty() => r,
            _ => return,
        };
        // Every time, many computers of strangers are asked where those people are, so the pauses grow.
        let n = match self.doors.back {
            Some((t, n)) if t.elapsed() < BACK * (1 << n.min(4)) => return,
            Some((_, n)) => n + 1,
            None => 0,
        };
        self.doors.back = Some((Instant::now(), n));
        let cards: Vec<DeviceCard> = self.store.get("lost cards").ok().flatten().unwrap_or_default();
        let old = self.old_traces();
        for c in cards {
            let (d, me) = (c.id(), self.me.device);
            if d == me {
                continue;
            }
            // The two have met in another room already.
            if self.net.link(&d).is_some() {
                self.send(&d, &Wire::Back { card: Box::new(self.me.card.clone()), rooms: rooms.clone() });
                continue;
            }
            let here = self.store.get::<Here>(&format!("at {}", d.hex())).ok().flatten().unwrap_or_default();
            let (net, jobs, rooms) = (self.net.clone(), self.jobs.clone(), rooms.clone());
            // It may have the tag of the old device or not.
            let old: Vec<_> = old.iter().map(|t| (t.address, t.finder.ties(&d, &c.inbox, None, false))).collect();
            let public = self.outside;
            self.doors.talks.spawn(async move {
                // Nobody can say which of the old devices this member knows. Without any, only a direct way works.
                let none = old.is_empty().then_some(None);
                for old in old.into_iter().map(Some).chain(none) {
                    match come_back(&net, &jobs, c.address, here.clone(), rooms.clone(), public, old).await {
                        Ok(()) => return,
                        Err(e) => debug!("no way back over one device: {e}"),
                    }
                }
            });
        }
    }

    /// A room came from another device of this person. Those of its members who are away only know that one.
    pub fn note_strangers(&mut self, room: &Hash) -> Res {
        let Some(p) = self.places.get(room).filter(|p| p.kind != Kind::Own) else { return Ok(()) };
        let mut all = self.strangers();
        let others = p.room.list().devices().filter(|(d, c)| c.person != self.me.id && self.net.link(d).is_none());
        for (d, _) in others {
            all.entry(*d).or_insert_with(clock);
        }
        self.doors.greeted = None;
        Ok(self.store.set(STRANGE, &all)?)
    }

    fn strangers(&self) -> HashMap<Hash, i64> {
        self.store.get(STRANGE).ok().flatten().unwrap_or_default()
    }

    /// Whoever takes a link knows this device.
    pub fn no_stranger(&self, d: &Hash) -> Res {
        let mut all = self.strangers();
        if all.remove(d).is_some() {
            self.store.set(STRANGE, &all)?;
        }
        Ok(())
    }

    /// Goes to the doors of those who were away when this device was linked. Usually the other device tells them of it. But
    /// it may be the old computer, and never be turned on again.
    fn greet_strangers(&mut self) -> Res {
        if self.account.bot.is_some() || self.doors.greeted.is_some_and(|(t, n)| t.elapsed() < BACK * (1 << n.min(4))) {
            return Ok(());
        }
        let was = self.strangers();
        let before = self.store.get::<(Hash, Trace)>(BEFORE)?;
        if was.is_empty() {
            if before.is_some() && clock() - self.me.card.what.made > FIRST_DAY {
                self.store.unset(BEFORE)?;
            }
            return Ok(());
        }
        // While the other device is there, it does this better. Both can't go by the same address either.
        if before.as_ref().is_some_and(|(d, _)| self.net.link(d).is_some()) {
            self.doors.greeted = None;
            return Ok(());
        }
        self.doors.greeted = Some((Instant::now(), self.doors.greeted.map_or(0, |(_, n)| n + 1)));
        let mut cards: HashMap<Hash, (DeviceCard, Vec<Hash>)> = HashMap::new();
        for (id, p) in self.places.iter().filter(|(_, p)| p.kind != Kind::Own && p.room.is_member(&self.me)) {
            for (d, c) in p.room.list().devices().filter(|(d, _)| was.contains_key(d)) {
                cards.entry(*d).or_insert_with(|| (c.clone(), vec![])).1.push(*id);
            }
        }
        let late = clock() - STRANGERS;
        let left: HashMap<Hash, i64> =
            was.iter().filter(|(d, at)| cards.contains_key(d) && **at > late).map(|(d, at)| (*d, *at)).collect();
        if left.len() != was.len() {
            self.store.set(STRANGE, &left)?;
        }
        for (d, (c, rooms)) in cards {
            if !left.contains_key(&d) || self.net.link(&d).is_some() || self.is_blocked(&c.person) {
                continue;
            }
            let here = self.store.get::<Here>(&format!("at {}", d.hex())).ok().flatten().unwrap_or_default();
            let old = before.as_ref().map(|(_, t)| (t.address, t.finder.ties(&d, &c.inbox, None, false)));
            let (net, jobs, public) = (self.net.clone(), self.jobs.clone(), self.outside);
            self.doors.talks.spawn(async move {
                if let Err(e) = come_back(&net, &jobs, c.address, here, rooms, public, old).await {
                    debug!("{} can't hear of this device yet: {e}", d.short());
                }
            });
        }
        Ok(())
    }

    /// A device that was linked from this one and is taken off now still has the secret of this one's address. It opens no
    /// room, but shows where friends look for this device, so it has to change. Before that, another device of this person
    /// has to have heard of it. That one may have been told to take off this one meanwhile, and then it wouldn't let a
    /// stranger tell it better.
    pub fn leave_old_address(&mut self) -> Res {
        let own = self.places.get(&self.account.own).map(|p| &p.room);
        let others: Vec<&Hash> =
            own.iter().flat_map(|r| r.list().devices()).map(|(d, _)| d).filter(|d| **d != self.me.device).collect();
        let heard = others.is_empty() || own.is_some_and(|r| others.iter().any(|d| r.knows_all(d)));
        let long_ago = |d: &Hash| {
            let at = own.and_then(|r| r.list().last.get(d)).map_or(0, |(_, at)| *at);
            clock() - at > HEARD_BY
        };
        let lost = |(d, at): &(Hash, i64)| {
            if *d == Hash::ZERO { clock() - at > CODE } else { self.is_off(d) && (heard || long_ago(d)) }
        };
        let (off, on): (Vec<_>, Vec<_>) = self.traced()?.into_iter().partition(lost);
        if off.is_empty() || self.leaves.is_some() || self.calls.room().is_some() || self.secrets().is_err() {
            return Ok(());
        }
        // Whoever was just told of this address knows no other way here, and this device doesn't know where they are.
        let waits =
            |(d, at): (Hash, i64)| (0..FIRST_VISIT).contains(&(clock() - at)) && !self.is_off(&d) && !self.has_come(&d);
        if on.iter().copied().chain(self.new_bots()).any(waits) {
            return Ok(());
        }
        self.new_address()?;
        Ok(self.store.set(TRACED, &on)?)
    }

    /// Whether a device has been here since the start, for long enough to say where it is. This one finds it again then.
    fn has_come(&self, d: &Hash) -> bool {
        self.heard.get(d).is_some_and(|h| h.here != Here::default())
    }

    /// There is more to look for, so the next time comes at once.
    pub fn look_again(&mut self) {
        self.doors.back = None;
    }

    /// The rooms that this device still has to find its way back into. After a backup, they may be here all the same,
    /// while nobody else in them knows this device.
    fn lost_rooms(&self) -> Res<Vec<Hash>> {
        let left = |r: &Hash| self.keeps.get::<i64>(&format!("left/{}", r.hex())).is_some();
        Ok(self.store.get::<Vec<Hash>>("lost rooms")?.unwrap_or_default().into_iter().filter(|r| !left(r)).collect())
    }

    /// Someone else has put this device into a room, in whatever way.
    pub fn is_back_in(&self, room: &Hash) -> Res {
        let mut lost = self.lost_rooms()?;
        if !lost.contains(room) {
            return Ok(());
        }
        lost.retain(|r| r != room);
        if lost.is_empty() {
            self.store.set(ALL_BACK, &clock())?;
        }
        Ok(self.store.set("lost rooms", &lost)?)
    }

    /// The addresses of old devices aren't needed any more once everything has been back for a while. Until then, someone
    /// may still turn up who says that this device was let in by nobody who could.
    pub fn forget_ways_back(&self) -> Res {
        if self.store.get::<i64>(ALL_BACK)?.is_some_and(|at| clock() - at > KEEPS) && self.lost_rooms()?.is_empty() {
            self.forget_old_traces()?;
            self.store.unset(ALL_BACK)?;
        }
        Ok(())
    }

    /// Asks linked members who say nothing about a room to put this device into it. They may
    /// not know yet that it is there, and then what it writes would wait forever.
    fn ask_the_silent(&mut self) {
        if self.account.bot.is_some() {
            return;
        }
        let mut quiet = HashMap::new();
        let mut ask: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (id, p) in self.places.iter().filter(|(_, p)| p.kind != Kind::Own && p.room.is_member(&self.me)) {
            for d in p.room.silent() {
                let mut due = self.doors.quiet.get(&(*id, *d)).copied().unwrap_or_else(|| Instant::now() + QUIET);
                if due <= Instant::now() {
                    ask.entry(*d).or_default().push(*id);
                    due = Instant::now() + BACK;
                }
                quiet.insert((*id, *d), due);
            }
        }
        self.doors.quiet = quiet;
        for (d, rooms) in ask {
            debug!("{} says nothing about {} rooms", d.short(), rooms.len());
            self.send(&d, &Wire::Back { card: Box::new(self.me.card.clone()), rooms });
        }
    }

    /// Whether a device belongs to someone who was in one of the lost rooms.
    pub fn was_near(&self, d: &Hash) -> bool {
        let Some(who) = self.known.get(d).map(|k| k.person) else { return false };
        let cards: Vec<DeviceCard> = self.store.get("lost cards").ok().flatten().unwrap_or_default();
        cards.iter().any(|c| c.person == who)
    }

    /// Asks a device that has just been linked for the lost rooms.
    pub fn ask_back(&self, d: &Hash) -> Res {
        let rooms = self.lost_rooms()?;
        if !rooms.is_empty() && self.was_near(d) {
            self.send(d, &Wire::Back { card: Box::new(self.me.card.clone()), rooms });
        }
        Ok(())
    }

    /// Someone's device comes back to rooms they are in.
    fn take_back(&mut self, b: &Back) -> Res<Vec<Welcome>> {
        if !check_device(&b.person, &b.card) {
            return Err("it doesn't check out".into());
        }
        let mut out: Vec<_> = self.put_back(&b.card, &b.rooms).iter().map(|r| self.welcome(r)).collect();
        if out.is_empty() {
            out.extend(self.proof_of_reset(b));
        }
        self.refresh_now();
        self.net.found(&b.card.what.id(), b.here.clone());
        Ok(out)
    }

    /// What tells someone with an old backup that they have reset their identity since, if it was in a room they ask for.
    /// They hear nothing else about the room, because a thief may have the backup.
    fn proof_of_reset(&self, b: &Back) -> Option<Welcome> {
        let rooms = b.rooms.iter().take(500).filter_map(|r| self.places.get(r));
        let c = rooms.filter_map(|p| p.room.members().reset_change(&b.person.id())).next()?;
        Some(Welcome { changes: vec![c.clone()], near: vec![], names: vec![] })
    }

    /// Adds a device to those of the rooms that its person is in. Gives the ones that it is in now.
    fn put_back(&mut self, card: &Signed<DeviceCard>, rooms: &[Hash]) -> Vec<Hash> {
        let (who, d) = (card.what.person, card.what.id());
        let mut out = vec![];
        // Some of the rooms may not have heard yet that it was taken off.
        if self.is_taken_off(&who, &d) || self.is_left_behind(&who, &d) {
            return out;
        }
        for id in rooms.iter().take(500) {
            // Only someone who is in a room themselves puts others back into it.
            if !self.places.get(id).is_some_and(|p| p.room.is_member(&self.me)) {
                continue;
            }
            // Someone who was removed is only told so.
            let Some(there) = self.list(id).and_then(|l| Some(l.members.get(&who)?.devices.contains_key(&d))) else {
                continue;
            };
            // One room may refuse it, as when it was taken off there. That says nothing about the others.
            match if there { Ok(()) } else { self.act(id, Act::Device(Box::new(card.clone()))).map(|_| ()) } {
                Ok(()) => out.push(*id),
                Err(e) => debug!("a device can't come back to a room: {e}"),
            }
        }
        out
    }

    /// The same for a device that is linked already, because it shares another room with this one.
    pub fn on_back(&mut self, d: &Hash, card: &Signed<DeviceCard>, rooms: &[Hash]) {
        if card.what.id() != *d || self.known.get(d).is_none_or(|k| k.person != card.what.person) {
            return;
        }
        for r in self.put_back(card, rooms) {
            // Whoever has the room only heard nothing about it yet, and all of its changes are a lot in a big room.
            let cx = cx!(self);
            if self.places.get_mut(&r).is_some_and(|p| p.room.speak_up(cx, d)) {
                continue;
            }
            self.send(d, &Wire::Welcome(Box::new(self.welcome(&r))));
        }
    }

    pub fn on_welcome(&mut self, d: &Hash, w: Welcome) -> Res {
        if self.was_near(d) { self.came_back(vec![w]) } else { Ok(()) }
    }

    fn came_back(&mut self, list: Vec<Welcome>) -> Res {
        let was_reset =
            |c: &SignedChange| matches!(&c.change.act, Act::Reset { reset, .. } if reset.is_by(&self.me.person));
        if list.iter().flat_map(|w| &w.changes).any(was_reset) {
            return self.was_reset();
        }
        let lost = self.lost_rooms()?;
        for w in list {
            let Some(id) = w.changes.first().map(SignedChange::id) else { continue };
            if !lost.contains(&id) {
                continue;
            }
            if let Err(e) = self.enter(&id, w) {
                debug!("a room didn't come back: {e}");
                continue;
            }
            if let Some(who) = self.places.get(&id).and_then(|p| p.with(&self.me.id)) {
                self.keep_dm(&who)?;
                self.after_direct(&id, &who)?;
                self.tell_holder_to(&id)?;
            }
        }
        Ok(())
    }

    // ---- codes for new devices and bots ----

    pub fn link_other(&mut self) -> Res {
        self.secrets()?;
        self.new_code(None)
    }

    /// A code that lets a machine run a bot of this person.
    pub fn bot_code(&mut self, name: String, rooms: Vec<Hash>) -> Res {
        self.secrets()?;
        self.new_code(Some((name, rooms)))
    }

    fn new_code(&mut self, bot: Option<(String, Vec<Hash>)>) -> Res {
        let until = clock() + if bot.is_some() { 6 * CODE } else { CODE };
        let (secret, typed) = if bot.is_some() { LinkSecret::typed()? } else { (LinkSecret::short(), String::new()) };
        self.doors.code = Some(Code { secret, typed, until, bot, digits: None, used: false });
        self.refresh_doors();
        Ok(())
    }

    pub fn link_digits(&mut self, digits: String) {
        if let Some(to) = self.doors.code.as_mut().and_then(|c| c.digits.take()) {
            let _ = to.send(digits.chars().filter(char::is_ascii_digit).collect());
        }
    }

    pub fn stop_linking(&mut self) {
        self.doors.code = None;
        self.refresh_doors();
    }

    /// The same for the code with this key. Whoever used an older one may only now turn out to be gone, and that is nothing
    /// to the one that is shown by then. Says whether it was still the one.
    fn stop_code(&mut self, key: &[u8; 32]) -> bool {
        let same = self.doors.code.as_ref().is_some_and(|c| c.secret.key() == *key);
        if same {
            self.stop_linking();
        }
        same
    }

    /// Someone used the code. It works for only one of them.
    fn use_code(&mut self) -> Res<([u8; 32], Option<String>)> {
        let c = self.doors.code.as_mut().ok_or("there is no code")?;
        if std::mem::replace(&mut c.used, true) {
            // Two devices with one code: one of them is not who they should be.
            self.doors.code = None;
            self.refresh_doors();
            self.tell(Event::Linking(Linking::Failed));
            return Err("the code was used twice".into());
        }
        Ok((c.secret.key(), c.bot.as_ref().map(|b| b.0.clone())))
    }

    fn wait_digits(&mut self, key: &[u8; 32]) -> Res<oneshot::Receiver<String>> {
        let (to, from) = oneshot::channel();
        let code = self.doors.code.as_mut().filter(|c| c.secret.key() == *key);
        code.ok_or("there is no such code any more")?.digits = Some(to);
        self.tell(Event::Linking(Linking::Digits));
        Ok(from)
    }

    fn bundle(&self) -> Res<Bundle> {
        let mut secrets = self.secrets()?;
        secrets.master = None;
        let (person, copy) = (self.me.person.clone(), self.account.copy.clone());
        Ok(Bundle { secrets, person, copy, own: self.welcome(&self.account.own) })
    }

    /// Who has the secret of this device's address, and since when. Whoever got it and never said who they are is nobody.
    fn traced(&self) -> Res<Vec<(Hash, i64)>> {
        Ok(self.store.get(TRACED)?.unwrap_or_default())
    }

    /// What goes to a new device. It is noted before that it went out, because no answer may come.
    fn hand_out(&mut self) -> Res<Vec<u8>> {
        let b = [pack(&self.bundle()?), pack(&self.before())].concat();
        let mut traced = self.traced()?;
        traced.push((Hash::ZERO, clock()));
        self.store.set(TRACED, &traced)?;
        Ok(b)
    }

    fn before(&self) -> Before {
        let all: HashSet<Hash> = self
            .places
            .values()
            .filter(|p| p.room.is_member(&self.me))
            .flat_map(|p| p.room.list().devices().filter(|(_, c)| c.person != self.me.id).map(|(d, _)| *d))
            .collect();
        let at = |d: Hash| Some((d, self.store.get::<Here>(&format!("at {}", d.hex())).ok()??));
        Before {
            device: self.me.device,
            trace: self.account.trace(),
            near: all.into_iter().filter_map(at).take(NEAR).collect(),
        }
    }

    fn device_came(&mut self, card: Signed<DeviceCard>, here: Here, name: &str, code: &[u8; 32]) -> Res {
        if !check_device(&self.me.person, &card) {
            return Err("it doesn't check out".into());
        }
        let d = card.what.id();
        let own = self.account.own;
        let mut traced = self.traced()?;
        // Only the last note is about this one. Earlier tries may have reached someone else.
        if let Some(i) = traced.iter().rposition(|(t, _)| *t == Hash::ZERO) {
            traced.remove(i);
        }
        traced.push((d, clock()));
        self.store.set(TRACED, &traced)?;
        self.act(&own, Act::Device(Box::new(card)))?;
        self.stop_code(code);
        self.dirty.doors = true;
        self.refresh_now();
        self.net.hint(&d, here);
        self.tell(Event::Linking(Linking::Done(clean(name, 60))));
        Ok(())
    }

    /// The owner has said that a machine may run their bot.
    fn bot_gets(&mut self, a: &BotAsks) -> Res<BotGets> {
        let (name, rooms) = self.doors.code.as_ref().and_then(|c| c.bot.clone()).ok_or("there is no code")?;
        if !check_device(&a.person, &a.card) {
            return Err("it doesn't check out".into());
        }
        let card = self.new_bot(&name, &a.machine, a.person.clone(), a.card.clone(), &a.yes, &rooms)?;
        let rooms: Vec<Welcome> =
            rooms.iter().filter(|r| self.places.contains_key(r)).map(|r| self.welcome(r)).collect();
        // The bot is in all of them by now, so it gets the others from this device as soon as they are linked.
        let mut left = BIG / 2;
        let rooms = rooms.into_iter().filter(|w| {
            let size = pack(w).len();
            let fits = size <= left;
            left -= if fits { size } else { 0 };
            fits
        });
        let (owner, devices, rooms) = (self.me.person.clone(), vec![self.myself()], rooms.collect());
        Ok(BotGets { name, owner, card, rooms, devices })
    }
}

/// Where the last invite of each kind is kept.
fn made(room: &Hash, history: bool) -> String {
    format!("made {} {history}", hex(&room.0))
}

fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

// ---- talks, seen from inside ----

async fn serve(mut t: Talk, what: Option<For>, jobs: &Jobs) -> Res {
    let (k, more): (Knock, _) = hear_start(&mut t, SMALL, TURN).await?;
    let able = matches!(k, Knock::Able(_));
    match (what, k) {
        (Some(For::Invite), Knock::Invite(id) | Knock::Able(id)) => {
            let r = serve_invite(t, jobs, id, able).await;
            if matches!(r, Err(Fail::Version)) {
                jobs.run(move |n| n.other_version(&id));
            }
            r
        }
        (Some(For::Invite), Knock::Parts(s)) => parts::serve(t, jobs, *s).await,
        (Some(For::Person), Knock::Person) => serve_person(t, jobs).await,
        (Some(For::Code), Knock::Code) => serve_code(t, jobs).await,
        // Another member has told them that this one is near.
        (None, Knock::Parts(s)) => parts::serve(t, jobs, *s).await,
        (None, Knock::Member(m)) => crate::spots::serve(t, jobs, *m).await,
        (None, Knock::Back(b)) => {
            pair::check(&b.card.what.key, &t.exporter, Side::Caller, &b.proof)?;
            let list = jobs.ask(move |n| n.take_back(&b)).await??;
            say_all(&mut t, &list, unpack_open(&more).unwrap_or(false)).await?;
            t.end().await;
            Ok(())
        }
        _ => Err("they came to the wrong door".into()),
    }
}

async fn serve_invite(mut t: Talk, jobs: &Jobs, id: Hash, able: bool) -> Res {
    let exporter = t.exporter;
    let g = jobs.ask(move |n| n.greeting(&id, &exporter)).await?;
    // Someone who waits already may still ask once the invite is off.
    let good = matches!(g, Greeting::Room { state: State::Good | State::Full | State::Off, .. });
    say(&mut t, &g).await?;
    if !good {
        t.end().await;
        return Ok(());
    }
    let (asks, more): (Asks, _) = hear_start(&mut t, SMALL, Duration::from_secs(60)).await?;
    // Whoever comes for the first time says nothing of it, and neither does an older version.
    let (known, more) = unpack_start::<KnownChanges>(&more).unwrap_or((vec![], &[]));
    let device = asks.joining.device.what.id();
    // They could hand in a request that somebody else made.
    let brings: Brings = unpack_open(more).unwrap_or_default();
    let mut request = brings.package.filter(|p| p.what.device == device);
    let asks = Arc::new((asks, known));
    // Everyone who was ever in the room has the cards of its members, and what they signed to come in.
    pair::check(&asks.0.joining.device.what.key, &exporter, Side::Caller, &asks.0.proof)?;
    if !brings.changes.is_empty() {
        let a = asks.clone();
        jobs.run(move |n| {
            if let Err(e) = n.hear_at_door(&id, &a.0, brings.changes) {
                debug!("what someone brought to a door makes no sense: {e}");
            }
        });
    }
    let mut first = true;
    loop {
        let a = asks.clone();
        let wants = request.clone();
        let (mut r, mut keys) = jobs
            .ask(move |n| {
                let r = n.let_in(&id, &a.0, &a.1, first)?;
                let keys = match (&r, wants) {
                    (Reply::In(_), Some(p)) => n.at_door(&n.room_of_invite(&id)?, device, p),
                    _ => None,
                };
                Ok::<_, Fail>((r, keys))
            })
            .await??;
        if matches!(r, Reply::In(_)) {
            request = None;
        }
        if able && let Reply::In(w) = r {
            r = parts::cut(w);
        }
        if matches!(r, Reply::Parts(_)) {
            let (room, helpers) = jobs.ask(move |n| Ok::<_, Fail>((n.room_of_invite(&id)?, n.helpers(&id)?))).await??;
            t.say(&[pack(&r), pack::<parts::Helpers>(&helpers)].concat()).await?;
            return parts::give(t, jobs, room, device, keys).await;
        }
        if first && able && matches!(r, Reply::Waits(_)) {
            let a = asks.clone();
            let told = jobs.ask(move |n| n.told_outside(&id, &device, &a.1)).await?;
            t.say(&[pack(&r), pack::<Vec<SignedChange>>(&told)].concat()).await?;
        } else if first || !matches!(r, Reply::Waits(_)) {
            say(&mut t, &r).await?;
        }
        if !matches!(r, Reply::Waits(_)) {
            if let Some(k) = keys.take() {
                let done = give_last(&mut t, k).await;
                jobs.run(move |n| n.room_of_invite(&id).into_iter().for_each(|r| n.left_door(&r, device)));
                done?;
            }
            t.end().await;
            return Ok(());
        }
        first = false;
        tokio::select! {
            () = t.gone() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// Sends the keys once they are there, if the newcomer still waits for them.
pub async fn give_last(t: &mut Talk, keys: KeysCome) -> Res {
    let keys = tokio::select! {
        k = tokio::time::timeout(KEYS_COME, keys) => k.ok().and_then(Result::ok),
        () = t.gone() => None,
    };
    match keys {
        Some(k) => say(t, &k).await,
        None => Ok(()),
    }
}

async fn serve_person(mut t: Talk, jobs: &Jobs) -> Res {
    let p = {
        let (exporter, side) = (t.exporter, t.side);
        jobs.ask(move |n| (n.account.clone(), pair::prove(&n.me.key, &exporter, side))).await?
    };
    say(&mut t, &Prove { person: p.0.person.clone(), badge: p.0.badge.clone(), proof: p.1 }).await?;
    let (theirs, name, text): (Prove, String, String) = hear(&mut t, SMALL, Duration::from_secs(60)).await?;
    if !theirs.check(&t) || text.len() > 200_000 || text.trim().is_empty() {
        return Err("it doesn't check out".into());
    }
    let who = theirs.person.id();
    let device = device_id(&who, &key_print(&theirs.badge.what.key));
    if jobs.ask(move |n| n.is_out(&who, &device)).await? {
        return Err("the device was taken off".into());
    }
    let l = Letter { who, person: theirs.person, name, text, at: clock() };
    let mut said = false;
    loop {
        let l = l.clone();
        let v = jobs.ask(move |n| n.verdict(l)).await??;
        if let Verdict::Yes(_) = v {
            say(&mut t, &v).await?;
            let k: Known = hear(&mut t, SMALL, TURN).await?;
            if !k.is_sound(&who) {
                return Err("it doesn't check out".into());
            }
            jobs.ask(move |n| n.meet(&k)).await??;
            t.end().await;
            return Ok(());
        }
        if !std::mem::replace(&mut said, true) {
            say(&mut t, &v).await?;
        }
        tokio::select! {
            () = t.gone() => return Ok(()),
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// Proves to each other that both know the code. Gives the six digits and the key for what follows.
async fn pair_up(t: &mut Talk, secret: [u8; 32]) -> Res<(String, [u8; 32])> {
    let p = Pairing::new(secret, t.exporter, t.side);
    say(t, &p.hello()).await?;
    let (locked, mac): (Hash, Vec<u8>) = hear(t, 1024, TURN).await?;
    p.check_hello(&locked, &mac)?;
    say(t, &p.reveal()).await?;
    let theirs: [u8; 32] = hear(t, 1024, TURN).await?;
    Ok(p.finish(&locked, &theirs)?)
}

/// A machine wants to run a bot. Gives the bot's name, or nothing if the owner said no.
async fn serve_bot(mut t: Talk, jobs: &Jobs, secret: [u8; 32]) -> Res<Option<String>> {
    let (_, key) = pair_up(&mut t, secret).await?;
    say(&mut t, &jobs.ask(|n| n.me.id).await?).await?;
    let a: BotAsks = hear(&mut t, SMALL, TURN).await?;
    let (to, from) = oneshot::channel();
    let machine = clean(&a.machine, 60);
    jobs.run(move |n| n.ask_owner(machine, to));
    let yes = tokio::select! {
        () = t.gone() => return Err("the other machine is gone".into()),
        y = tokio::time::timeout(Duration::from_secs(1800), from) => y.map_err(|_| "nobody answered")?,
    };
    if !matches!(yes, Ok(true)) {
        return Ok(None);
    }
    let bot = a.person.id();
    let g = jobs.ask(move |n| n.bot_gets(&a)).await??;
    let name = g.name.clone();
    let said = t.say(&seal::seal(&key, b"warble bot", &pack(&g))).await;
    if said.is_ok() && t.is_heard().await {
        return Ok(Some(name));
    }
    // Nothing runs it, so it must not stay in the rooms. If it did hear that it is one, it also hears that it is gone.
    jobs.ask(move |n| n.drop_bot(&bot)).await??;
    Err("the other machine went away".into())
}

async fn serve_code(mut t: Talk, jobs: &Jobs) -> Res {
    let (secret, bot) = jobs.ask(Node::use_code).await??;
    if bot.is_some() {
        let r = serve_bot(t, jobs, secret).await;
        let end = match &r {
            Ok(Some(name)) => Some(Tell::Came(name.clone())),
            Ok(None) => None,
            Err(_) => Some(Tell::Left),
        };
        // The door goes only now, because this talk is behind it.
        jobs.run(move |n| {
            n.stop_code(&secret);
            n.dirty.doors = true;
            if let Some(t) = end {
                n.tell(Event::Bots(t));
            }
        });
        return r.map(|_| ());
    }
    let (digits, key) = pair_up(&mut t, secret).await?;
    let from = jobs.ask(move |n| n.wait_digits(&secret)).await??;
    let typed = tokio::select! {
        () = t.gone() => None,
        d = tokio::time::timeout(Duration::from_millis(CODE as u64), from) => d.ok().and_then(Result::ok),
    };
    if typed.as_deref() != Some(digits.as_str()) {
        let wrong = typed.is_some();
        if wrong {
            // The new device shows the digits, so it should say as well that these aren't the ones.
            t.say(&[]).await?;
        }
        // The door goes only now, because this talk is behind it.
        t.end().await;
        jobs.run(move |n| {
            if n.stop_code(&secret) {
                n.tell(Event::Linking(if wrong { Linking::Wrong } else { Linking::Failed }));
            }
        });
        return Err("the digits were wrong".into());
    }
    let b = jobs.ask(Node::hand_out).await??;
    t.say(&seal::seal(&key, b"warble link", &b)).await?;
    let c = t.hear(SMALL, TURN).await?;
    let (card, here, name): (Signed<DeviceCard>, Here, String) = unpack_open(&seal::open(&key, b"warble card", &c)?)?;
    jobs.ask(move |n| n.device_came(card, here, &name, &secret)).await??;
    t.end().await;
    Ok(())
}

// ---- talks, seen from outside ----

/// Until when the other doors may still say something once one has answered. They were asked at the same moment, so whoever
/// is there needs about as long as the first one. If that one took long, it had to be called, and the others may take any
/// time.
fn others(began: tokio::time::Instant) -> tokio::time::Instant {
    let took = began.elapsed().clamp(Duration::from_millis(100), Duration::from_millis(300));
    tokio::time::Instant::now() + took
}

/// What someone goes to a door for.
#[derive(Clone, Copy, PartialEq)]
enum Why {
    /// To come in.
    In,
    /// To say that they don't want to come in any more, and when they had asked to.
    Not(i64),
    /// To find the others of a room that they are in already.
    Back,
    /// They asked at this time and heard a no, and the room may have decided otherwise.
    Late(i64),
}

/// A request to come in that was answered with a no.
#[derive(Clone, Serialize, Deserialize)]
struct Doubt {
    room: Hash,
    link: String,
    made: i64,
    name: Option<String>,
    until: i64,
}

/// Tries every door of an invite. Gives how it ended, or nothing if it has to be tried again.
///
async fn go_in(
    net: &Net,
    jobs: &Jobs,
    l: &RoomLink,
    public: bool,
    again: bool,
    why: Why,
    kept: &parts::Kept,
) -> Res<Option<Joining>> {
    let (id, room) = (RoomLink::id(&l.secret), l.room);
    let public = public && !l.no_public;
    let (waits, own) = jobs
        .ask(move |n| {
            let own: Vec<_> = n.doors.open.keys().copied().collect();
            (n.join_to(&room).is_some_and(|j| j.wish.waits) || n.let_in_by().iter().any(|(i, _)| *i == id), own)
        })
        .await?;
    // The room knows them already, so it doesn't matter any more whether the invite still counts.
    let (not, late) = (matches!(why, Why::Not(_)), if let Why::Late(made) = why { Some(made) } else { None });
    // They can have come in some other way, or have left again since.
    let over = move |n: &mut Node| late.is_some_and(|made| n.is_inside(&room) || n.left_at(&room) >= made);
    if jobs.ask(over).await? {
        return Ok(Some(Joining::Left));
    }
    let known = why != Why::In || waits;
    let mut tries = JoinSet::new();
    let began = tokio::time::Instant::now();
    // Members spare doors for the invites of others, and one of them can be that of this device.
    for (i, door) in l.leads().into_iter().enumerate().filter(|(_, d)| !own.contains(&d.door)) {
        let (net, answer) = (net.clone(), l.answer);
        // Only the inviter's door says where it is. The others are behind the same relays.
        let at = if i == 0 { l.here.clone() } else { Here { direct: vec![], relays: l.here.relays.clone() } };
        let patient = again && !l.here.direct.is_empty();
        tries.spawn(async move {
            let wait = || if patient && i == 0 { PATIENT.saturating_sub(began.elapsed()).max(TURN) } else { TURN };
            let greet = async |k: Knock| {
                let mut t = net.knock(&door, &at, public, true, again, wait()).await?;
                say(&mut t, &k).await?;
                let g: Greeting = hear(&mut t, SMALL, TURN).await?;
                Ok::<_, Fail>((t, g))
            };
            let first = loop {
                match greet(Knock::Able(id)).await {
                    // Meanwhile somebody may come back behind one of the others.
                    Err(e) if patient && !matches!(e, Fail::Version) && began.elapsed() + TURN < PATIENT => {
                        debug!("a door didn't open yet: {e}");
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                    r => break r,
                }
            };
            let ((t, g), able) = match first {
                // They may only know the first way.
                Err(Fail::Version) => (greet(Knock::Invite(id)).await?, false),
                r => (r?, true),
            };
            let Greeting::Room { state, key, proof } = g else { return Err(Fail::from("they don't know the invite")) };
            // Holding the link isn't enough to pose as the room.
            if answer_print(&key) != answer {
                return Ok(None);
            }
            check_single(&key, Use::Answer, &pack(&(t.exporter, state)), &proof)?;
            debug!("a door answered after {} ms", began.elapsed().as_millis());
            Ok(Some(((t, able), state)))
        });
    }
    // A clear answer isn't kept back until every other door has given up.
    let soon = || tokio::time::Instant::now() + TURN;
    let (mut good, mut state, mut fake, mut strange, mut until) = (None, None, false, false, None);
    loop {
        let next = match until {
            None => tries.join_next().await,
            Some(u) => tokio::time::timeout_at(u, tries.join_next()).await.unwrap_or(None),
        };
        let Some(r) = next else { break };
        match r {
            Ok(Ok(Some((t, State::Good)))) => {
                good.get_or_insert(t);
                // Someone who says that the link was turned off outweighs someone who says welcome.
                until.get_or_insert_with(|| others(began));
            }
            Ok(Ok(Some((t, State::Off)))) if known => {
                good.get_or_insert(t);
                break;
            }
            Ok(Ok(Some((t, s)))) => {
                if s == State::Full {
                    // Whoever is a member already comes in even so.
                    good.get_or_insert(t);
                }
                state = Some(s);
                if s == State::Off {
                    break;
                }
                until.get_or_insert_with(|| others(began));
            }
            Ok(Ok(None)) => {
                fake = true;
                until.get_or_insert_with(soon);
            }
            Ok(Err(e)) => {
                debug!("a door didn't open: {e}");
                if matches!(e, Fail::Version) {
                    strange = true;
                    until.get_or_insert_with(soon);
                }
            }
            Err(_) => {}
        }
    }
    let no = |s: State| match s {
        State::Off | State::Good => Joining::Off,
        State::Expired => Joining::Expired,
        State::Full => Joining::Full,
    };
    if state == Some(State::Off) || state == Some(State::Expired) {
        return Ok(state.map(no));
    }
    let Some((mut t, able)) = good else {
        return match (fake, strange) {
            (true, _) => Ok(Some(Joining::Fake)),
            (_, true) => Err(Fail::Version),
            _ => Err("nobody answered".into()),
        };
    };
    let (secret, exporter) = (l.secret, t.exporter);
    let asks = jobs.ask(move |n| {
        if why == Why::Back && !n.is_alone_in(&room) {
            return None;
        }
        // It is the same request as before a restart, so that nobody has to say no to it twice. Whoever left takes no
        // request for a new one that is older than that, also if the clock was put right since.
        let wish = match late {
            Some(_) => n.doubts().into_iter().find(|d| d.room == room).map(|d| d.name),
            None => n.join_to(&room).map(|j| j.wish.name.clone()),
        };
        let name = wish.flatten();
        let since = match why {
            Why::Not(at) | Why::Late(at) => at,
            _ => n.join_to(&room).map_or_else(clock, |j| j.wish.since),
        };
        let left = n.left_at(&room);
        let made = asked_at(since, left, not.then(clock));
        let what = joining(&room, &id, &n.me.id, &n.me.device, made);
        let asks = Asks {
            joining: Box::new(Newcomer {
                person: n.me.person.clone(),
                device: n.me.card.clone(),
                invite: id,
                made,
                ticket: RoomLink::key(&secret).sign(Use::Join, &what),
                consent: n.me.key.sign(Use::Join, &what),
            }),
            here: n.here(),
            not: not.then(|| (made, n.me.key.sign(Use::Join, &taking_back(&room, &n.me.id, made)))),
            name: n.profile(&n.me.id, None).map(|mut profile| {
                if let Some(name) = name {
                    (profile.name, profile.nick) = (name, true);
                }
                let at = Moment { ms: made, tick: 0 };
                Box::new(Signed::new(&n.me.key, Use::Name, Named { room, by: n.me.device, at, profile }))
            }),
            proof: pair::prove(&n.me.key, &exporter, Side::Caller),
        };
        let new = able && !not;
        let package = if new { n.request_keys(&room) } else { None };
        let changes = if new { n.last_changes(&room) } else { vec![] };
        Some((pack(&asks), n.known(&room), left, Brings { package, changes }))
    });
    let Some((mut asks, has, left, brings)) = asks.await? else { return Ok(None) };
    // Versions that don't know the newer way in take nothing behind the message either. They send everything.
    let some = able && !has.is_empty();
    let wants = brings.package.is_some();
    if able {
        asks.extend(pack::<KnownChanges>(&has));
        asks.extend(pack(&brings));
    }
    debug!("asking to come in after {} ms", began.elapsed().as_millis());
    t.say(&asks).await?;
    let mut waits = known && !not;
    let mut wait = Duration::from_secs(30);
    loop {
        let (reply, more) = hear_start::<Reply>(&mut t, BIG, wait).await?;
        match reply {
            Reply::In(w) => {
                debug!("let in after {} ms", began.elapsed().as_millis());
                let (to, keys) = oneshot::channel();
                // The room is there, whether the other side has heard of it yet or not.
                tokio::spawn(async move {
                    if wants && let Ok(k) = hear(&mut t, KEYS_MOST, KEYS_COME).await {
                        let _ = to.send(k);
                    }
                    t.end().await;
                });
                return come_in(jobs, room, left, some, w, wants.then_some(keys)).await;
            }
            Reply::Parts(p) => {
                debug!("let in after {} ms, and the rest comes in parts", began.elapsed().as_millis());
                let link = l.clone();
                if late.is_none() {
                    jobs.ask(move |n| n.note_let_in(&link, true)).await?;
                }
                if not {
                    // Someone was faster. They don't want the room, so it doesn't come, unless they use the invite again.
                    return Ok(Some(Joining::Left));
                }
                let helpers = unpack_open::<parts::Helpers>(&more).unwrap_or_default();
                let (w, keys) = parts::get(t, net, jobs, l, public, kept, (*p, helpers, wants)).await?;
                debug!("all of the room is here after {} ms", began.elapsed().as_millis());
                return come_in(jobs, room, left, some, w, keys).await;
            }
            Reply::Waits(names) => {
                if late.is_some() {
                    // Not everyone has heard of the no yet. Whoever asks has, so nothing is new to them.
                    wait = Duration::from_secs(86_400);
                    continue;
                }
                let names = names.iter().take(3).map(|n| clean(n, 32)).filter(|n| !n.is_empty()).collect();
                let told: Vec<SignedChange> = unpack_open(&more).unwrap_or_default();
                let link = l.clone();
                jobs.run(move |n| {
                    let is_in = |n: &Node| n.places.get(&room).is_some_and(|p| p.room.is_member(&n.me));
                    if is_in(n) {
                        // They were removed and don't know it yet.
                        if let Err(e) = n.learn(&room, told) {
                            debug!("what a door says about a removal makes no sense: {e}");
                        }
                        if is_in(n) {
                            return;
                        }
                    }
                    if why == Why::Back {
                        // From now on they wait like everyone who wants to come in.
                        if let Err(e) = n.come_anew(link, None, true) {
                            debug!("they can't wait for the room: {e}");
                        }
                        return;
                    }
                    n.note_waits(&room, true);
                    if let Some(since) = n.join_to(&room).map(|j| j.wish.since) {
                        n.tell(Event::Joining(room, Joining::Waiting { names, since }));
                    }
                });
                if why == Why::Back {
                    return Ok(None);
                }
                (wait, waits) = (Duration::from_secs(86_400), true);
            }
            // Whoever waits may still come in after the invite was turned off, so it isn't about that.
            Reply::No(State::Off) if waits => return Ok(Some(Joining::Refused)),
            Reply::No(s) => return Ok(Some(no(s))),
        }
    }
}

/// Takes in a room that a door gave. `left` is when this person had last left it, and `some` says whether the door left out
/// what is here already.
async fn come_in(
    jobs: &Jobs,
    room: Hash,
    left: i64,
    some: bool,
    mut w: Welcome,
    mut keys: Option<KeysCome>,
) -> Res<Option<Joining>> {
    let back = jobs.clone();
    let r = jobs.ask(move |n| {
        if some {
            // Everything is checked anew, together with what is here already.
            let mut all = n.places.get(&room)?.room.members().missing(&[]);
            all.append(&mut w.changes);
            w.changes = all;
        }
        // They can have come in some other way since they asked, and have left again. The answer doesn't know that, and must
        // not bring back the room as it was before.
        let inside = n.places.get(&room).is_some_and(|p| p.room.is_member(&n.me));
        if !inside && n.left_at(&room) != left {
            return None;
        }
        let r = n.enter(&room, w);
        let inside = n.places.get(&room).is_some_and(|p| p.room.is_member(&n.me));
        if inside
            && r.is_ok()
            && let Some(mut come) = keys.take()
        {
            n.asked_at_door(&room);
            // Often they are here already. Nobody may be asked for them again in between.
            match come.try_recv() {
                Ok(k) => n.on_door_keys(&room, Some(k)),
                Err(TryRecvError::Closed) => n.on_door_keys(&room, None),
                Err(TryRecvError::Empty) => drop(tokio::spawn(async move {
                    let k = come.await.ok();
                    back.run(move |n| n.on_door_keys(&room, k));
                })),
            }
        }
        Some(r.map(|()| inside))
    });
    let Some(r) = r.await? else { return Err("this person or the room has left since".into()) };
    Ok(Some(match r {
        Ok(true) => Joining::In(room),
        // Whoever is behind the door took them for a member who has never left. They soon hear otherwise.
        Ok(false) => return Err("the others don't know yet that this person was gone".into()),
        Err(e) => {
            warn!("the room behind an invite makes no sense: {e}");
            Joining::Fake
        }
    }))
}

/// Brings a message request to someone's door. Gives whether they said yes.
async fn knock_on(net: &Net, jobs: &Jobs, l: &DmLink, public: bool) -> Res<bool> {
    let mut t = net.knock(&l.lead(), &l.here, public, !public || !l.here.direct.is_empty(), false, TURN).await?;
    say(&mut t, &Knock::Person).await?;
    let p: Prove = hear(&mut t, SMALL, TURN).await?;
    if p.person.id() != l.who || !p.check(&t) {
        return Err("whoever answers isn't the one the link names".into());
    }
    let who = l.who;
    let (exporter, side) = (t.exporter, t.side);
    let mine = jobs.ask(move |n| {
        let texts: Vec<String> = n.doors.asking.get(&who).map(|a| a.texts.iter().map(|t| t.1.clone()).collect())?;
        let proof = pair::prove(&n.me.key, &exporter, side);
        let p = Prove { person: n.me.person.clone(), badge: n.account.badge.clone(), proof };
        Some((p, n.name_of(&n.me.id), texts.join("\n\n")))
    });
    let Some(mine) = mine.await? else { return Ok(true) };
    say(&mut t, &mine).await?;
    let mut wait = TURN;
    loop {
        match hear::<Verdict>(&mut t, SMALL, wait).await? {
            Verdict::Waits => wait = Duration::from_secs(86_400),
            Verdict::Full => return Ok(false),
            Verdict::Yes(k) => {
                if !k.is_sound(&who) {
                    return Err("it doesn't check out".into());
                }
                let me = jobs.ask(move |n| {
                    n.meet(&k)?;
                    // The chat may be here already, from when this person said yes to them.
                    if let Some(room) = n.directs(&who).first().copied() {
                        n.after_direct(&room, &who)?;
                    }
                    Ok::<_, Fail>(n.myself())
                });
                let me = me.await??;
                say(&mut t, &me).await?;
                t.end().await;
                return Ok(true);
            }
        }
    }
}

async fn come_back(
    net: &Net,
    jobs: &Jobs,
    member: [u8; 32],
    here: Here,
    rooms: Vec<Hash>,
    public: bool,
    old: Option<([u8; 32], Ties)>,
) -> Res {
    let mut t = net.knock_again(member, &here, public, old, TURN).await?;
    let exporter = t.exporter;
    let b = jobs.ask(move |n| Back {
        person: n.me.person.clone(),
        card: n.me.card.clone(),
        proof: pair::prove(&n.me.key, &exporter, Side::Caller),
        rooms,
        here: n.here(),
    });
    let b = b.await?;
    // Behind it stands that the answer can come in parts.
    let mut b = pack(&Knock::Back(Box::new(b)));
    b.extend(pack(&true));
    t.say(&b).await?;
    let list = hear_all(&mut t).await?;
    jobs.ask(move |n| n.came_back(list)).await??;
    t.end().await;
    Ok(())
}

// ---- before anyone is signed in ----

/// Keeps the invite of someone who isn't signed in yet, or hasn't said yet whether they want to come in.
pub fn hold_invite(store: &Store, link: Option<String>) -> Res {
    match link.filter(|l| l.len() < 10_000) {
        Some(l) => store.set("invited", &l)?,
        None => store.unset("invited")?,
    }
    Ok(())
}

/// How long saying goodbye may take when Warble ends while it talks to another device.
const GOODBYE: Duration = Duration::from_millis(300);

/// Waits until there is someone: a new person, one who comes back, a second device, or a bot. Gives whether to go on.
pub async fn hall(
    c: &Config,
    store: &Store,
    todo: &mut mpsc::UnboundedReceiver<Cmd>,
    out: &mpsc::UnboundedSender<Event>,
) -> bool {
    let _ = out.send(Event::Fresh);
    let mut linking: Option<tokio::task::JoinHandle<Res<Found>>> = None;
    loop {
        let cmd = tokio::select! {
            r = async { linking.as_mut().expect("checked below").await }, if linking.is_some() => {
                linking = None;
                let r = r.unwrap_or_else(|_| Err("it was stopped".into())).and_then(|f| f.settle(store));
                if let Err(e) = r {
                    debug!("linking failed: {e}");
                    let unlike = matches!(&e, Fail::Said(s) if s == UNLIKE);
                    let _ = out.send(Event::Linking(if unlike { Linking::Unlike } else { Linking::Failed }));
                    continue;
                }
                return true;
            }
            c = todo.recv() => c,
        };
        let r = match cmd {
            None | Some(Cmd::Stop) => {
                if let Some(l) = linking.take() {
                    // Whoever made the code hears at once that nobody waits here any more.
                    l.abort();
                    let _ = l.await;
                    tokio::time::sleep(GOODBYE).await;
                }
                return false;
            }
            Some(Cmd::Finish { name, face }) => finish(c, store, name, face).map(|()| true),
            Some(Cmd::Recover(words)) => {
                let r = recover(store, &words);
                let _ = out.send(Event::Restored(r.as_ref().copied().map_err(|_| "words")));
                r.map(|()| true)
            }
            Some(Cmd::Restore { path, secret }) => {
                let r = crate::hold::restore(c, store, &path, &secret);
                let _ = out.send(Event::Restored(r.as_ref().copied().map_err(crate::hold::wrong)));
                r.map(|()| true)
            }
            Some(Cmd::LinkHere(words)) if LinkSecret::from_words(&words).is_err() => {
                let _ = out.send(Event::Linking(Linking::Wrong));
                Ok(false)
            }
            Some(Cmd::RunBot(code)) if !LinkSecret::is_code(&code) => {
                let _ = out.send(Event::Linking(Linking::Wrong));
                Ok(false)
            }
            Some(Cmd::LinkHere(words)) => {
                let new = tokio::spawn(link_here(c.machine.clone(), c.outside, words, out.clone()));
                if let Some(old) = linking.replace(new) {
                    old.abort();
                }
                Ok(false)
            }
            Some(Cmd::RunBot(code)) => {
                let new = tokio::spawn(run_bot(c.machine.clone(), c.outside, code, out.clone()));
                if let Some(old) = linking.replace(new) {
                    old.abort();
                }
                Ok(false)
            }
            Some(Cmd::StopLinking) => {
                if let Some(l) = linking.take() {
                    l.abort();
                }
                Ok(false)
            }
            Some(Cmd::HoldInvite(link)) => hold_invite(store, link).map(|()| false),
            Some(_) => Ok(false),
        };
        match r {
            Ok(true) => return true,
            Ok(false) => {}
            Err(e) => debug!("nobody is signed in yet: {e}"),
        }
    }
}

fn finish(c: &Config, store: &Store, name: String, face: Pick) -> Res {
    let m = Master::new();
    let face = match face {
        Pick::Data(b) => Icon::File(files::seal_picture(&c.dir, &b, "picture.png")?),
        Pick::Preset(p) => Icon::Preset(p),
        _ => Icon::Letter,
    };
    store.set("me again", &Mine { name: clean(&name, 32), face })?;
    settle_in(store, m.person(), &Secrets::of(&m, true), m.copy().public())
}

fn recover(store: &Store, words: &str) -> Res {
    let m = Master::from_words(words)?;
    settle_in(store, m.person(), &Secrets::of(&m, false), m.copy().public())?;
    store.set("code used", &true)?;
    // A friend may hold the rest. The key for it stays only until then.
    Ok(store.set("copy seed", &m.copy_seed().to_vec())?)
}

/// Makes this device one of a person's, with a new group for their devices.
pub fn settle_in(store: &Store, person: Person, s: &Secrets, copy: Vec<u8>) -> Res {
    let mut a = Account::new(person, &s.key(), copy, clock());
    a.own = Node::start_own(store, &a.me()?, clock())?;
    account::keep(store, &Kept::lock(s, None)?)?;
    a.save(store)
}

/// What came of a code.
#[derive(Serialize, Deserialize)]
pub enum Found {
    Device(Box<Account>, Box<Secrets>, Welcome, Option<Box<Before>>),
    Bot(Box<Account>, Box<Secrets>, Box<BotGets>),
}

impl Found {
    pub fn settle(self, store: &Store) -> Res {
        match self {
            Self::Device(mut a, s, w, before) => {
                let me = a.me()?;
                let cx = warble_sync::room::Cx { store, me: &me, now: clock(), tick: ticks() };
                a.own = Room::enter(cx, w.changes)?.id;
                if let Some(b) = before {
                    store.set(BEFORE, &(b.device, b.trace))?;
                    for (d, h) in b.near.iter().take(NEAR) {
                        store.set(&format!("at {}", d.hex()), h)?;
                    }
                }
                for (d, h) in w.near {
                    store.set(&format!("at {}", d.hex()), &h)?;
                }
                account::keep(store, &Kept::lock(&s, None)?)?;
                a.save(store)
            }
            Self::Bot(mut a, s, g) => {
                let me = a.me()?;
                a.own = Node::start_own(store, &me, clock())?;
                a.bot = Some(g.owner.id());
                for w in g.rooms {
                    let cx = warble_sync::room::Cx { store, me: &me, now: clock(), tick: ticks() };
                    let mut r = Room::enter(cx, w.changes)?;
                    r.take_names(cx, w.names)?;
                    for (d, h) in w.near {
                        store.set(&format!("at {}", d.hex()), &h)?;
                    }
                }
                for k in g.devices {
                    let d = k.card.what.id();
                    store.set(&format!("owner {}", d.hex()), &k.card)?;
                    store.set(&format!("at {}", d.hex()), &k.here)?;
                }
                store.set("bot card", &(g.owner, g.card))?;
                store.set("me again", &Mine { name: clean(&g.name, 32), face: Icon::Letter })?;
                account::keep(store, &Kept::lock(&s, None)?)?;
                a.save(store)
            }
        }
    }
}

async fn meet_at(secret: &LinkSecret, outside: bool, patience: Duration) -> Res<Talk> {
    let door = Lead { door: warble_net::address_of(&secret.address()), word: secret.word() };
    let until = Instant::now() + patience;
    loop {
        match warble_net::knock_early(&door, outside, TURN).await {
            Ok(mut t) => {
                say(&mut t, &Knock::Code).await?;
                return Ok(t);
            }
            Err(e) if Instant::now() < until => {
                debug!("the other device isn't there yet: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// The digits that were typed on the other device weren't the ones this one showed.
const UNLIKE: &str = "the digits didn't match";

async fn link_here(m: crate::Machine, outside: bool, words: String, out: mpsc::UnboundedSender<Event>) -> Res<Found> {
    let secret = LinkSecret::from_words(&words)?;
    // The other device shows the words already, so it is there, or they are wrong.
    let mut t = meet_at(&secret, outside, FIND).await?;
    let (digits, key) = pair_up(&mut t, secret.key()).await?;
    let _ = out.send(Event::Linking(Linking::Show(digits)));
    let b = t.hear(BIG, Duration::from_millis(CODE as u64)).await?;
    if b.is_empty() {
        return Err(UNLIKE.into());
    }
    let b = seal::open(&key, b"warble link", &b)?;
    let (b, more): (Bundle, _) = unpack_start(&b)?;
    // An older version says nothing of it.
    let before = unpack_open::<Before>(more).ok().map(Box::new);
    if b.secrets.key().public() != &b.person.identity {
        return Err("it doesn't check out".into());
    }
    let a = Account::new(b.person, &b.secrets.key(), b.copy, clock());
    let card = (a.card.clone(), Here::default(), m.name);
    t.say(&seal::seal(&key, b"warble card", &pack(&card))).await?;
    t.end().await;
    Ok(Found::Device(Box::new(a), Box::new(b.secrets), b.own, before))
}

pub async fn run_bot(m: crate::Machine, outside: bool, code: String, out: mpsc::UnboundedSender<Event>) -> Res<Found> {
    let secret = LinkSecret::from_code(&code)?;
    let mut t = meet_at(&secret, outside, FIND).await?;
    let (_, key) = pair_up(&mut t, secret.key()).await?;
    let _ = out.send(Event::Bots(Tell::Waiting));
    let master = Master::new();
    let secrets = Secrets::of(&master, false);
    let a = Account::new(master.person(), &secrets.key(), master.copy().public(), clock());
    let owner: Hash = hear(&mut t, 1024, TURN).await?;
    let yes = secrets.key().sign(Use::Machine, &belonging(&owner, &a.person.id()));
    say(&mut t, &BotAsks { machine: m.name, person: a.person.clone(), card: a.card.clone(), yes }).await?;
    let g = t.hear(BIG, Duration::from_secs(1800)).await?;
    let g: BotGets = unpack_open(&seal::open(&key, b"warble bot", &g)?)?;
    let sound = g.card.what.bot == a.person.id()
        && g.card.what.owner == owner
        && g.owner.id() == owner
        && g.card.check(&g.owner.identity, Use::Bot).is_ok();
    if !sound {
        return Err("it doesn't check out".into());
    }
    t.end().await;
    Ok(Found::Bot(Box::new(a), Box::new(secrets), Box::new(g)))
}

/// When a request for a room was made, which began at `since`. It stays the same after a restart, so that nobody has to say no
/// to it twice. Whoever left at `left` takes no request for a new one that is as old as that, also if the clock was put right
/// since. Taking it back happens `now`, and that is just as much newer than the leaving.
fn asked_at(since: i64, left: i64, now: Option<i64>) -> i64 {
    since.max(left + 1).max(now.unwrap_or(i64::MIN))
}

#[cfg(test)]
mod old;

#[cfg(test)]
mod tests {
    use warble_crypto::hybrid::Key;

    use super::*;

    #[test]
    fn a_request_is_newer_than_the_leaving() {
        assert_eq!(asked_at(100, 0, None), 100);
        assert_eq!(asked_at(100, 200, None), 201);
        assert_eq!(asked_at(100, 200, Some(300)), 300);
        // The clock was ahead when this device left, and is right now.
        assert_eq!(asked_at(100, 9000, Some(300)), 9001);
    }

    struct Someone {
        person: Person,
        card: Signed<DeviceCard>,
        key: Key,
    }

    fn someone() -> Someone {
        let master = Master::new();
        let a = Account::new(master.person(), &Secrets::of(&master, false).key(), vec![], clock());
        Someone { key: a.me().unwrap().key, person: a.person, card: a.card }
    }

    /// Asks to come in as `who`, with a proof by `key`.
    async fn ask(l: &RoomLink, who: &Someone, key: &Key, known: Vec<Hash>) -> Res<Reply> {
        let id = RoomLink::id(&l.secret);
        let mut t = warble_net::knock_early(&l.leads()[0], false, TURN).await?;
        say(&mut t, &Knock::Invite(id)).await?;
        let Greeting::Room { .. } = hear(&mut t, SMALL, TURN).await? else { return Err("no room".into()) };
        let made = clock();
        let what = joining(&l.room, &id, &who.person.id(), &who.card.what.id(), made);
        let joining = Newcomer {
            person: who.person.clone(),
            device: who.card.clone(),
            invite: id,
            made,
            ticket: RoomLink::key(&l.secret).sign(Use::Join, &what),
            consent: who.key.sign(Use::Join, &what),
        };
        let proof = pair::prove(key, &t.exporter, Side::Caller);
        let asks = Asks { joining: Box::new(joining), here: Here::default(), not: None, name: None, proof };
        t.say(&[pack(&asks), pack(&known)].concat()).await?;
        hear(&mut t, BIG, TURN).await
    }

    fn start() -> (std::path::PathBuf, crate::Core, mpsc::UnboundedReceiver<Event>) {
        let dir = std::env::temp_dir().join(format!("warble-pose-{}", hex(&random::<8>())));
        let (core, events) = crate::Core::start(Config {
            bots: dir.join("bots"),
            dir: dir.clone(),
            key: [7; 32],
            new_key: None,
            machine: crate::Machine { name: "PC".into(), system: "Linux".into() },
            outside: false,
            crowd: crate::CROWD,
            spare: crate::SPARE,
            port: 0,
            beside: false,
            program: None,
            first: None,
            build: String::new(),
        })
        .unwrap();
        (dir, core, events)
    }

    /// A machine that is to become a bot goes away at the very moment that it gets all it needs for that.
    #[test]
    fn a_bot_that_nobody_runs_is_taken_back() {
        let (dir, core, mut events) = start();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut next =
                async || tokio::time::timeout(Duration::from_secs(30), events.recv()).await.unwrap().unwrap();
            core.send(Cmd::Finish { name: "Alice".into(), face: Pick::Letter });
            while !matches!(next().await, Event::Me(_)) {}
            core.send(Cmd::MakeRoom { name: "Lab".into(), icon: Pick::Letter });
            let room = loop {
                if let Event::Room(r) = next().await
                    && r.ready
                {
                    break r.id;
                }
            };
            core.send(Cmd::Bots(crate::bots::Do::Code { name: "Spare".into(), rooms: vec![room] }));
            let code = loop {
                if let Event::Bots(Tell::Code { code, .. }) = next().await {
                    break code;
                }
            };
            let secret = LinkSecret::from_code(&code).unwrap();
            let mut t = meet_at(&secret, false, TURN).await.unwrap();
            pair_up(&mut t, secret.key()).await.unwrap();
            let owner: Hash = hear(&mut t, 1024, TURN).await.unwrap();
            let master = Master::new();
            let key = Secrets::of(&master, false).key();
            let a = Account::new(master.person(), &key, vec![], clock());
            let (bot, machine) = (a.person.id(), String::from("Tower"));
            let yes = key.sign(Use::Machine, &belonging(&owner, &bot));
            say(&mut t, &BotAsks { machine, person: a.person, card: a.card, yes }).await.unwrap();
            while !matches!(next().await, Event::Bots(Tell::Asks { .. })) {}
            core.send(Cmd::Bots(crate::bots::Do::Allow(true)));
            t.hear(BIG, TURN).await.unwrap();
            drop(t);
            let (mut was, mut there) = (false, false);
            loop {
                match next().await {
                    Event::Bots(Tell::List(l)) => {
                        there = l.iter().any(|b| b.person == Some(bot));
                        was |= there;
                    }
                    Event::Bots(Tell::Came(_)) => panic!("nobody runs it"),
                    Event::Bots(Tell::Left) => break,
                    _ => {}
                }
            }
            assert!(was && !there, "it is off the list again");
        });
        core.send(Cmd::Stop);
        while !matches!(events.blocking_recv(), Some(Event::Stopped) | None) {}
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nobody_comes_in_as_someone_else() {
        let (dir, core, mut events) = start();
        let (bob, carol) = (someone(), someone());
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            core.send(Cmd::Finish { name: "Alice".into(), face: Pick::Letter });
            let mut asked = false;
            let link = loop {
                match tokio::time::timeout(Duration::from_secs(30), events.recv()).await.unwrap().unwrap() {
                    Event::Me(_) if !asked => {
                        core.send(Cmd::MakeRoom { name: "Lounge".into(), icon: Pick::Letter });
                        asked = true;
                    }
                    Event::Room(r) if r.ready && r.invites.is_empty() => {
                        core.send(Cmd::Invite { room: r.id, history: false });
                    }
                    Event::InviteLink { link, .. } => break RoomLink::read(&link).unwrap(),
                    _ => {}
                }
            };
            let changes = async |known| match ask(&link, &bob, &bob.key, known).await {
                Ok(Reply::In(w)) => w.changes.iter().map(SignedChange::id).collect::<Vec<_>>(),
                _ => panic!("he isn't let in"),
            };
            let all = changes(vec![]).await;
            // He is a member by now, and gets the same again. Whoever only has his card gets nothing.
            assert_eq!(changes(vec![]).await, all);
            assert!(ask(&link, &bob, &carol.key, vec![]).await.is_err());
            // If he has some of it already, he only gets the rest, even if he names something that nobody else knows.
            let n = all.len();
            assert_eq!(changes(vec![Hash(random()), all[n - 2]]).await, all[n - 1..]);
            assert!(changes(all).await.is_empty());
        });
        core.send(Cmd::Stop);
        while !matches!(events.blocking_recv(), Some(Event::Stopped) | None) {}
        let _ = std::fs::remove_dir_all(dir);
    }
}
