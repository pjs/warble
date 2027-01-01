// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Who is in a room, and what they may do.
//!
//! Every change is signed by the device that made it and names the changes it knew of, so the changes form a graph that
//! only grows. Any two devices with the same changes work out the same list from them, in whatever order they arrived:
//!
//! 1. A change comes after the ones it knew of. Where two didn't know of each other, the one by the person with the
//!    higher role goes first, then removals, then the earlier one, then the lower hash.
//! 2. Each change counts only if its author was allowed to make it at that point.
//! 3. A removal stands. What the removed person did without knowing of it is dropped, and whoever they let in meanwhile
//!    waits for the owner or an admin.
//! 4. Where two devices of a person took each other off without knowing of it, only the earlier removal counts.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::{Key, Public, Signature, Use, check_single};
use warble_crypto::identity::{Person, RecoverySignature};
use warble_crypto::{Hash, bytes, pack, random};

use crate::cards::{BotCard, DeviceCard, DeviceGone, Signed, check_device};
use crate::log::{FileRef, ahead, said};

/// The room formats that this version speaks, oldest first. A format covers the encryption of a room and how voices are
/// packed, so everyone in a room has to use the same one. Every version speaks at least the first.
pub const FORMATS: &[u16] = &[1];

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Role {
    #[default]
    Member,
    Admin,
    Owner,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    Room,
    /// A direct message between whoever made it and one other person. Neither has any say over the other.
    Direct(Box<Person>),
    /// A person's own devices, among themselves.
    Own,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Icon {
    Letter,
    Preset(String),
    File(FileRef),
}

/// The settings of a room.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Setting {
    Name(String),
    Icon(Icon),
    /// The most a voice may use, in kbps.
    Rate(u32),
    /// The public relays may carry what can't go directly.
    Relays(bool),
    /// The address of the group's own relay.
    Relay(String),
    /// New members can be given what was said before they came.
    History(bool),
    /// The most members, or 0 for any number.
    Limit(u32),
    /// Whoever comes by invite waits for an admin.
    Approve(bool),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    pub name: String,
    pub icon: Icon,
    pub rate: u32,
    pub relays: bool,
    pub relay: String,
    pub history: bool,
    pub limit: u32,
    pub approve: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: String::new(),
            icon: Icon::Letter,
            rate: 96,
            relays: true,
            relay: String::new(),
            history: true,
            limit: 100,
            approve: false,
        }
    }
}

/// What the room knows of an invite link. The link's secret is never written down.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InviteCard {
    /// The public half of the key that comes from the link's secret. The invite goes by its hash.
    pub key: Vec<u8>,
    /// The public half of the key the room proves itself with.
    pub answer: Vec<u8>,
    pub until: i64,
    pub history: bool,
    pub once: bool,
}

impl InviteCard {
    pub fn id(&self) -> Hash {
        invite_id(&self.key)
    }
}

/// What a room knows an invite by. It comes from the invite's key, so no two invites with different keys go by the same.
pub fn invite_id(key: &[u8]) -> Hash {
    Hash::of("warble invite", &[key])
}

/// Where a chain ended at some moment, and what stands there. Nothing counts that comes after the one of a removed device.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Last {
    pub device: Hash,
    pub place: u64,
    pub hash: Hash,
}

/// A newcomer. The first two signatures are their own, so nobody can be shown in a room they never joined.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Joining {
    pub person: Person,
    pub device: Signed<DeviceCard>,
    pub invite: Hash,
    pub made: i64,
    /// By the invite's key.
    pub ticket: Vec<u8>,
    /// By the newcomer's device.
    pub consent: Signature,
}

/// What a newcomer signs.
pub fn joining(room: &Hash, invite: &Hash, person: &Hash, device: &Hash, made: i64) -> Vec<u8> {
    pack(&(room, invite, person, device, made))
}

/// What someone signs who doesn't want to come in any more.
pub fn taking_back(room: &Hash, person: &Hash, made: i64) -> Vec<u8> {
    pack(&(room, person, made, "taken back"))
}

/// What the recovery key signs to hand a room over.
pub fn handing(room: &Hash, epoch: &Hash, from: &Hash, to: &Hash) -> Vec<u8> {
    pack(&(room, epoch, from, to))
}

/// What the old recovery key signs to retire an identity.
pub fn resetting(old: &Hash, new: &Hash) -> Vec<u8> {
    pack(&(old, new))
}

/// What a bot signs to say that it belongs to someone.
pub fn belonging(owner: &Hash, bot: &Hash) -> Vec<u8> {
    pack(&(owner, bot))
}

/// The proof that someone reset their identity. It is the same in every room.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Reset {
    pub old: Hash,
    pub new: Person,
    pub sig: RecoverySignature,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[expect(clippy::large_enum_variant, reason = "a room has few of the small ones")]
pub enum Act {
    /// The first entry of every room. Its hash is the room's id.
    Make {
        kind: Kind,
        by: Person,
        device: Signed<DeviceCard>,
    },
    Join(Box<Joining>),
    /// Lets someone in who is waiting, or turns them away.
    LetIn {
        who: Hash,
        yes: bool,
    },
    /// A device its person vouches for: a new one, or a known one with a new address.
    Device(Box<Signed<DeviceCard>>),
    DeviceGone {
        card: Signed<DeviceGone>,
        last: Option<Last>,
    },
    Remove {
        who: Vec<Hash>,
        last: Vec<Last>,
        since: Option<i64>,
    },
    Leave,
    Role {
        who: Hash,
        role: Role,
    },
    HandOver {
        to: Hash,
        sig: Box<RecoverySignature>,
    },
    /// The new owner takes the room, or doesn't. With a no, it also takes the offer back.
    TakeOver {
        offer: Hash,
        yes: bool,
    },
    Set(Setting),
    Invite(InviteCard),
    TurnOff(Hash),
    /// Gives someone history from before they joined.
    Unlock {
        who: Hash,
        from: i64,
    },
    Emoji {
        name: String,
        file: FileRef,
    },
    NoEmoji(String),
    /// The formats that the device which made this can speak. One that never said so speaks only the first.
    Formats(Vec<u16>),
    /// Moves the room to a newer format. Whoever can't speak it has to update before they can go on here.
    Format(u16),
    /// Someone who waits doesn't want to come in any more. They are no member, so one of the members passes it on.
    TakeBack {
        who: Hash,
        device: Hash,
        made: i64,
        /// By the device that asked.
        sig: Signature,
    },
    /// Someone goes on with a new identity.
    Reset {
        reset: Box<Reset>,
        device: Box<Signed<DeviceCard>>,
        /// The new identity signs the same as the old one did. Otherwise, anyone could turn into someone else.
        yes: Box<Signature>,
    },
    /// A member brings their bot.
    Bot {
        person: Box<Person>,
        card: Box<Signed<BotCard>>,
        device: Box<Signed<DeviceCard>>,
        /// The bot's own signature under whose it is. Otherwise, anyone could be brought in as someone's bot.
        yes: Box<Signature>,
    },
}

impl Act {
    /// Whether someone or one of their devices may not hear what is said after this.
    pub fn takes_out(&self) -> bool {
        matches!(self, Self::Remove { .. } | Self::DeviceGone { .. } | Self::Leave | Self::Reset { .. })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// The room, or zero in its first entry.
    pub room: Hash,
    /// The device that made it.
    pub by: Hash,
    /// The latest changes that device knew of.
    pub after: Vec<Hash>,
    /// The epoch the room was in.
    pub epoch: Hash,
    pub time: i64,
    /// By how much `time` is later than the clock of the device, in milliseconds, because someone else's was ahead.
    pub ahead: u32,
    /// The ends of the chains that hold something dated later than this, for a change that lets someone in. All of that
    /// was said before, by someone whose clock was ahead, and the dates alone would give it to the newcomer. An end only
    /// counts if the chain has that there, and nobody knows the hash of something that isn't said yet.
    pub past: Vec<Last>,
    #[serde(with = "bytes")]
    pub salt: [u8; 16],
    pub act: Act,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedChange {
    pub change: Arc<Change>,
    pub sig: Signature,
}

impl Change {
    /// When it was made, by the clock of the device that made it.
    pub fn said(&self) -> i64 {
        said(self.time, self.ahead)
    }
}

impl SignedChange {
    pub fn new(key: &Key, change: Change) -> Self {
        let id = id(&change);
        Self { sig: key.sign(Use::Operation, &id.0), change: Arc::new(change) }
    }

    pub fn id(&self) -> Hash {
        id(&self.change)
    }
}

fn id(c: &Change) -> Hash {
    Hash::of("warble change", &[&pack(c)])
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bot {
    pub owner: Hash,
}

/// The moment from which something is for someone, or new to them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Since {
    /// The change that set it.
    pub change: Hash,
    pub ms: i64,
    /// The same by the clock of whoever set it.
    pub said: i64,
    /// Where the chains of some devices ended then, and what stands there. Everything up to that was there before, whatever
    /// its date says.
    pub ends: Arc<BTreeMap<Hash, (u64, Hash)>>,
    /// Set when neither the dates nor the ends can tell, because the clock of this computer was far ahead then. From these
    /// places on, what a device says is for them for certain. What others say isn't, as far as this device knows.
    pub from: Option<Arc<BTreeMap<Hash, u64>>>,
}

impl Since {
    fn of(h: &Hash, c: &Change) -> Self {
        Self {
            change: *h,
            ms: c.time,
            said: c.said(),
            ends: Arc::new(c.past.iter().map(|l| (l.device, (l.place, l.hash))).collect()),
            from: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Member {
    pub person: Arc<Person>,
    pub role: Role,
    pub bot: Option<Bot>,
    pub devices: BTreeMap<Hash, DeviceCard>,
    /// What was said before this moment is not for them.
    pub from: Since,
    pub joined: Since,
    /// Who let them in.
    pub by: Hash,
    /// The invite they came with.
    pub invite: Option<Hash>,
}

impl Member {
    /// Whether they were let in with history.
    pub fn sees_more(&self) -> bool {
        self.from.ms < self.joined.ms
    }
}

/// Someone who has an invite and waits for the owner or an admin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Waiting {
    pub member: Member,
    /// When they asked, by their own clock.
    pub asked: i64,
    /// They were removed before, by whom, and when.
    pub back: Option<(Hash, i64)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gone {
    /// Who removed them, or themselves.
    pub by: Hash,
    pub at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invite {
    pub card: InviteCard,
    pub by: Hash,
    pub made: i64,
    /// How many asked to come in with it. One that works once is spent then, even if they are turned away.
    pub used: u32,
    /// How many of them got in.
    pub joined: u32,
    /// The change that turned it off.
    pub off: Option<Hash>,
    /// Someone who came with it was turned away, and may not have heard that yet.
    pub turned_away: bool,
}

impl Invite {
    /// Whether nobody can come in with it any more.
    pub fn is_spent(&self) -> bool {
        self.off.is_some() || self.card.once && self.used > 0
    }
}

/// What a change did, for the lines in the chat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Did {
    Made {
        by: Hash,
    },
    Joined {
        who: Hash,
        by: Hash,
        history: bool,
    },
    Bot {
        who: Hash,
        by: Hash,
    },
    Waits {
        who: Hash,
        by: Hash,
    },
    TurnedAway {
        who: Hash,
        by: Hash,
    },
    DeviceAdded {
        who: Hash,
        device: Hash,
    },
    DeviceGone {
        who: Hash,
        device: Hash,
    },
    Removed {
        who: Vec<Hash>,
        by: Hash,
        since: Option<i64>,
    },
    Left {
        who: Hash,
    },
    Role {
        who: Hash,
        role: Role,
        by: Hash,
    },
    Offered {
        to: Hash,
        by: Hash,
    },
    Owner {
        who: Hash,
    },
    Reset {
        old: Hash,
        new: Hash,
    },
    Set {
        by: Hash,
        what: Setting,
    },
    Unlocked {
        who: Hash,
        by: Hash,
        from: i64,
    },
    /// While the room was split, someone was removed or got a new role, and the other half did something that goes first.
    Overruled {
        who: Vec<Hash>,
        by: Hash,
        role: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    pub id: Hash,
    pub time: i64,
    /// When it was, by the clock of the device that did it.
    pub said: i64,
    pub did: Did,
}

/// How much of the changes a device may have.
#[derive(Debug, Eq, PartialEq)]
pub enum Reach {
    All,
    Until(HashSet<Hash>),
    Nothing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Off {
    /// The change that says so.
    pub change: Hash,
    /// It goes on with a new key, so another copy of its files may do the same.
    pub moved: bool,
}

/// The member list, as the changes so far make it.
#[derive(Clone, Debug, Default)]
pub struct List {
    pub kind: Option<Kind>,
    pub members: BTreeMap<Hash, Member>,
    pub waiting: BTreeMap<Hash, Waiting>,
    pub gone: BTreeMap<Hash, Gone>,
    /// The requests to join that were taken, by whom and when they were made. Each of them counts once.
    pub asked: BTreeSet<(Hash, i64)>,
    /// The owner's identity. It stays when they leave, so they are the owner again when they come back.
    pub owner: Option<Hash>,
    pub settings: Settings,
    pub invites: BTreeMap<Hash, Invite>,
    pub emoji: BTreeMap<String, (FileRef, Hash)>,
    /// Where the chains of removed devices end (the first place that doesn't count), and since when.
    pub last: BTreeMap<Hash, (u64, i64)>,
    /// The changes that took them out together with their person.
    pub ends: BTreeMap<Hash, Hash>,
    /// The devices that their own person took off. They never come back.
    pub off: BTreeMap<Hash, Off>,
    /// Whose messages were cleared, from when to when.
    pub cleared: Vec<(Hash, i64, i64)>,
    /// Identities that were replaced, and by which.
    pub resets: BTreeMap<Hash, Hash>,
    /// Who lost the admin role in a reset and may get it back.
    pub was_admin: BTreeSet<Hash>,
    /// The offer of the room that is waiting for an answer: its change, from, to.
    pub offer: Option<(Hash, Hash, Hash)>,
    /// The format the room was moved to, or 0 while it has the first.
    pub format: u16,
    /// What the devices said they can speak.
    pub formats: BTreeMap<Hash, Vec<u16>>,
    pub events: Vec<Event>,
    /// How many changes came to nothing, or were by someone who wasn't in the room.
    pub vain: usize,
}

impl List {
    /// Who someone is by now, after however many resets.
    pub fn now(&self, person: &Hash) -> Hash {
        let mut at = person;
        for _ in 0..=self.resets.len() {
            let Some(new) = self.resets.get(at) else { break };
            at = new;
        }
        *at
    }

    pub fn role(&self, person: &Hash) -> Option<Role> {
        self.members.get(person).map(|m| m.role)
    }

    /// Whose device this is, among the members.
    pub fn owner_of(&self, device: &Hash) -> Option<&Hash> {
        self.members.iter().find(|(_, m)| m.devices.contains_key(device)).map(|(p, _)| p)
    }

    pub fn devices(&self) -> impl Iterator<Item = (&Hash, &DeviceCard)> {
        self.members.values().flat_map(|m| &m.devices)
    }

    pub fn device(&self, id: &Hash) -> Option<&DeviceCard> {
        self.members.values().find_map(|m| m.devices.get(id))
    }

    /// The change that let whoever has this device in.
    pub fn came(&self, device: &Hash) -> Option<Hash> {
        self.members.values().find(|m| m.devices.contains_key(device)).map(|m| m.joined.change)
    }

    /// Whether a device can speak a format.
    pub fn speaks(&self, device: &Hash, format: u16) -> bool {
        self.formats.get(device).map_or(format == 1, |f| f.contains(&format))
    }

    /// The room has a format that is too new for this version.
    pub fn has_moved(&self) -> bool {
        self.format > 1 && !FORMATS.contains(&self.format)
    }

    pub fn is_direct(&self) -> bool {
        matches!(self.kind, Some(Kind::Direct(_)))
    }

    /// A hash over who is in the room, their devices and their roles. It goes into the room's keys.
    pub fn fingerprint(&self) -> Hash {
        let list: Vec<_> = self
            .members
            .iter()
            .map(|(p, m)| (p, m.role, m.bot.as_ref().map(|b| &b.owner), m.devices.keys().collect::<Vec<_>>()))
            .collect();
        Hash::of("warble member list", &[&pack(&list)])
    }

    /// Everyone who goes when this person goes: they and their bots.
    pub fn with_bots(&self, person: &Hash) -> Vec<Hash> {
        let bots = self.members.iter().filter(|(_, m)| m.bot.as_ref().is_some_and(|b| b.owner == *person));
        std::iter::once(*person).chain(bots.map(|(p, _)| *p)).collect()
    }

    pub fn is_full(&self) -> bool {
        self.settings.limit > 0 && self.members.len() >= self.settings.limit as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Bad {
    #[error("it comes after a change that is not here yet")]
    Early,
    #[error("it is for another room")]
    OtherRoom,
    #[error("its signature does not check out")]
    Forged,
    #[error("it says something that can't be")]
    Nonsense,
    #[error("whoever made it was not allowed to")]
    NotAllowed,
}

/// This many changes in a row may do nothing. They travel together with the one that builds on them, and have to fit into
/// a message.
const IDLE: usize = 64;

/// A change names at most this many that it comes after, and so does a change of the keys.
pub const HEADS: usize = 64;

/// How many chains a change may say were already there. See [`Change::past`].
pub const PAST: usize = 200;

/// No chain gets longer than this, because a database can't count any further.
const LAST: u64 = i64::MAX as u64 - 1;

/// Someone who isn't on the list may bring this many changes that come to nothing.
const VAIN: usize = 64;

/// The changes of one room, and the list they make.
#[derive(Clone, Debug, Default)]
pub struct Members {
    room: Option<Hash>,
    changes: HashMap<Hash, Entry>,
    /// The changes that nothing comes after yet.
    heads: BTreeSet<Hash>,
    people: HashMap<Hash, Arc<Person>>,
    devices: HashMap<Hash, Signed<DeviceCard>>,
    /// The bots that ever were here, and who brought each.
    bots: HashMap<Hash, Hash>,
    list: Arc<List>,
    /// The list goes with the changes as they are now.
    settled: bool,
}

/// The people and the device that a change was the first to name, to take them out again if it doesn't count.
type Learned = (Vec<Hash>, Option<(Hash, Option<Signed<DeviceCard>>)>);

#[derive(Clone, Debug)]
struct Entry {
    signed: SignedChange,
    /// How far it is from the first entry.
    depth: u32,
    /// Nobody was allowed to make it, and it is only there for what comes after it.
    idle: bool,
}

/// Whether a change takes a device off in the moment in which the card for that was signed. Other devices of the person
/// pass the card on later.
fn is_first(c: &Change, card: &DeviceGone) -> bool {
    c.said() == card.made.saturating_abs() && c.by != card.device()
}

/// A change and everything that comes after it, directly or not.
fn onwards(next: &HashMap<Hash, Vec<Hash>>, id: &Hash) -> HashSet<Hash> {
    let (mut seen, mut todo) = (HashSet::new(), vec![*id]);
    while let Some(h) = todo.pop() {
        if seen.insert(h) {
            todo.extend(next.get(&h).into_iter().flatten());
        }
    }
    seen
}

impl Members {
    /// The first entry of a new room.
    pub fn start(key: &Key, kind: Kind, by: Person, device: Signed<DeviceCard>, time: i64) -> SignedChange {
        let by_device = device.what.id();
        let act = Act::Make { kind, by, device };
        let change = Change {
            room: Hash::ZERO,
            by: by_device,
            after: vec![],
            epoch: Hash::ZERO,
            time,
            ahead: 0,
            past: vec![],
            salt: random(),
            act,
        };
        SignedChange::new(key, change)
    }

    pub fn room(&self) -> Hash {
        self.room.unwrap_or(Hash::ZERO)
    }

    pub fn list(&self) -> &Arc<List> {
        &self.list
    }

    pub fn heads(&self) -> Vec<Hash> {
        self.heads.iter().copied().collect()
    }

    pub fn has(&self, id: &Hash) -> bool {
        self.changes.contains_key(id)
    }

    pub fn get(&self, id: &Hash) -> Option<&SignedChange> {
        self.changes.get(id).map(|e| &e.signed)
    }

    /// The card in a change that takes a device off.
    pub fn gone_card(&self, change: &Hash) -> Option<&Signed<DeviceGone>> {
        match &self.get(change)?.change.act {
            Act::DeviceGone { card, .. } => Some(card),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// A person's public keys, also after they have left.
    pub fn person(&self, id: &Hash) -> Option<&Arc<Person>> {
        self.people.get(id)
    }

    /// Whose bot someone is, also after it has left.
    pub fn bot_of(&self, id: &Hash) -> Option<&Hash> {
        self.bots.get(id)
    }

    /// A device's card, also after it has been removed.
    pub fn device(&self, id: &Hash) -> Option<&DeviceCard> {
        self.devices.get(id).map(|d| &d.what)
    }

    /// The card of a device as its person signed it.
    pub fn card(&self, id: &Hash) -> Option<&Signed<DeviceCard>> {
        self.devices.get(id)
    }

    /// The change that retired an identity here.
    pub fn reset_of(&self, old: &Hash) -> Option<&Act> {
        let new = self.list.resets.get(old)?;
        let all = self.changes.values().map(|e| &e.signed.change.act);
        all.into_iter().find(|a| matches!(a, Act::Reset { reset, .. } if reset.old == *old && reset.new.id() == *new))
    }

    /// Makes a change that comes after everything known here. It still has to be [added](Members::add).
    pub fn change(&self, key: &Key, by: Hash, epoch: Hash, now: i64, act: Act) -> SignedChange {
        self.change_at(key, by, epoch, (self.stamp(now), now), vec![], act)
    }

    /// The same, with its date, the clock of this device and what is in the [past](Change::past) of whoever it lets in.
    pub(crate) fn change_at(
        &self,
        key: &Key,
        by: Hash,
        epoch: Hash,
        (time, now): (i64, i64),
        past: Vec<Last>,
        act: Act,
    ) -> SignedChange {
        let (after, ahead) = (self.latest(&by), ahead(time, now));
        SignedChange::new(key, Change { room: self.room(), by, after, epoch, time, ahead, past, salt: random(), act })
    }

    /// The heads, or as many of them as a change may name. A device's own come first, then those of whoever has the most
    /// say, and those of people who are gone come last.
    fn latest(&self, by: &Hash) -> Vec<Hash> {
        let mut all = self.heads();
        if all.len() > HEADS {
            all.sort_by_cached_key(|h| {
                let e = &self.changes[h];
                let author = e.signed.change.by;
                let role = self.devices.get(&author).and_then(|d| self.list.role(&d.what.person));
                (author != *by, std::cmp::Reverse((role, e.depth)), *h)
            });
            all.truncate(HEADS);
        }
        all
    }

    /// Now, or just after the newest change. A clock that is far ahead doesn't pull the others along.
    pub(crate) fn stamp(&self, now: i64) -> i64 {
        let newest = self.heads.iter().filter_map(|h| self.get(h)).map(|c| c.change.time + 1).max();
        now.max(newest.unwrap_or(now).min(now + 60 * 60 * 1000))
    }

    /// Whether a change would do anything if it were made now.
    pub fn would_count(&self, by: &Hash, act: &Act, now: i64) -> bool {
        let mut list = (*self.list).clone();
        let c = Change {
            room: self.room(),
            by: *by,
            after: self.latest(by),
            epoch: Hash::ZERO,
            time: self.stamp(now),
            ahead: 0,
            past: vec![],
            salt: [0; 16],
            act: act.clone(),
        };
        self.apply(&mut list, &Hash::ZERO, &c, &HashSet::new()).is_ok()
    }

    /// Takes a change in, once its signatures check out. Whether it counts is worked out afterwards.
    pub fn add(&mut self, signed: SignedChange) -> Result<bool, Bad> {
        self.take(signed, false)
    }

    /// With `even_idle`, it also takes one that nobody was allowed to make. That one does nothing, and is only there for
    /// what comes after it.
    fn take(&mut self, signed: SignedChange, even_idle: bool) -> Result<bool, Bad> {
        let id = signed.id();
        if self.has(&id) {
            return Ok(false);
        }
        let c = signed.change.clone();
        let depth = match &c.act {
            Act::Make { by, device, .. } => {
                if self.room.is_some() || !c.after.is_empty() || !c.past.is_empty() || c.room != Hash::ZERO {
                    return Err(Bad::OtherRoom);
                }
                if !check_device(by, device) || device.what.id() != c.by {
                    return Err(Bad::Forged);
                }
                0
            }
            _ => {
                if self.room.is_none() {
                    return Err(Bad::Early);
                }
                if self.room != Some(c.room) {
                    return Err(Bad::OtherRoom);
                }
                let lets_in = matches!(c.act, Act::Join(_) | Act::LetIn { .. } | Act::Bot { .. });
                let past = c.past.len() <= if lets_in { PAST } else { 0 } && c.past.iter().all(|l| l.place <= LAST);
                if c.after.is_empty() || c.after.len() > HEADS || !past {
                    return Err(Bad::Nonsense);
                }
                let mut depth = 0;
                for a in &c.after {
                    depth = depth.max(self.changes.get(a).ok_or(Bad::Early)?.depth + 1);
                }
                depth
            }
        };
        self.check(&id, &signed)?;
        // What nobody could have been allowed to do is not kept, so a removed member can't fill the list with it.
        let (mut idle, mut next) = (false, None);
        if depth > 0 {
            let same = c.after.len() == self.heads.len() && c.after.iter().all(|a| self.heads.contains(a));
            if same && !self.settled {
                self.settle();
            }
            let mut then = if same { (*self.list).clone() } else { self.list_at(&c.after) };
            let known = self.remember(&c.act);
            idle = !self.count(&mut then, &id, &c, &HashSet::new()) || self.idle_below(&c.after).len() > IDLE;
            if idle && !even_idle {
                self.forget(known);
                return Err(Bad::NotAllowed);
            }
            // It comes after everything that is here, so it can only add to the list and never change what counted before.
            // Only whether a removal of a device counts can depend on others that came before it.
            let alone = !matches!(c.act, Act::DeviceGone { .. });
            next = (same && !idle && alone).then_some(then);
        } else {
            self.remember(&c.act);
        }
        self.settled = next.is_some();
        if let Some(l) = next {
            self.list = Arc::new(l);
        }
        if self.room.is_none() {
            self.room = Some(id);
        }
        for a in &c.after {
            self.heads.remove(a);
        }
        self.heads.insert(id);
        if let Act::Bot { card, .. } = &signed.change.act
            && !idle
        {
            self.bots.insert(card.what.bot, card.what.owner);
        }
        self.changes.insert(id, Entry { signed, depth, idle });
        Ok(true)
    }

    /// Takes in several, in any order, then works out the list again. Gives back the ones that were new.
    pub fn add_all(&mut self, list: Vec<SignedChange>) -> Vec<SignedChange> {
        let (mut new, early, refused) = self.take_in(list);
        if !early.is_empty() && !refused.is_empty() {
            new.extend(self.build_on(early, refused));
        }
        if !new.is_empty() && !self.settled {
            self.settle();
        }
        #[cfg(test)]
        assert_eq!(format!("{:?}", self.list), format!("{:?}", self.at(None)));
        new
    }

    /// Gives back the ones that were new, the ones that something is missing for, and the ones that nobody was allowed to
    /// make.
    fn take_in(&mut self, mut list: Vec<SignedChange>) -> (Vec<SignedChange>, Vec<SignedChange>, Vec<SignedChange>) {
        let (mut new, mut refused) = (vec![], vec![]);
        loop {
            let before = new.len();
            list.retain(|c| match self.add(c.clone()) {
                Ok(true) => {
                    new.push(c.clone());
                    false
                }
                Err(Bad::Early) => true,
                Err(Bad::NotAllowed) => {
                    refused.push(c.clone());
                    false
                }
                _ => false,
            });
            if new.len() == before {
                return (new, list, refused);
            }
        }
    }

    /// An older version may have allowed more than this one does, and its members went on from there. Without the changes
    /// that are refused here, everything after them would be lost, whoever made it. So they are kept, without doing
    /// anything, if something that a member was allowed to do comes after them. Nothing else is kept, so nobody who was
    /// removed can fill the list. It depends only on the changes themselves, so everyone keeps the same ones, in whatever
    /// order they arrive.
    fn build_on(&mut self, mut early: Vec<SignedChange>, mut refused: Vec<SignedChange>) -> Vec<SignedChange> {
        let mut trial = self.clone();
        let (mut all, mut good) = (vec![], vec![]);
        while !early.is_empty() && !refused.is_empty() {
            refused.retain(|c| trial.take(c.clone(), true) == Ok(true));
            all.append(&mut refused);
            let (new, still_early, more) = trial.take_in(early);
            good.extend(new.iter().map(SignedChange::id).filter(|id| trial.is_by_member(id)));
            all.extend(new);
            (early, refused) = (still_early, more);
        }
        let need = trial.before(&good);
        // What isn't needed for that has to be allowed by itself, and to come after something that is kept.
        all.retain(|c| self.take(c.clone(), need.contains(&c.id())) == Ok(true));
        all
    }

    /// Whether a change is by someone who was in the room then. It may be what let them in, or how they left.
    fn is_by_member(&self, id: &Hash) -> bool {
        let Some(c) = self.get(id).map(|c| &c.change) else { return false };
        let is_in = |at: &[Hash]| self.person_of(&c.by).is_some_and(|p| self.list_at(at).members.contains_key(&p));
        is_in(&c.after) || is_in(&[*id])
    }

    fn person_of(&self, device: &Hash) -> Option<Hash> {
        self.devices.get(device).map(|d| d.what.person)
    }

    /// Whether to take changes from a device that brings them. Members may bring any. Someone who was removed can still
    /// know of some that are missing here, or have been let back in elsewhere, but they can't fill the list: what they
    /// did without knowing that they were removed is only taken as long as there isn't much of it.
    pub fn may_bring(&self, from: &Hash, changes: &[SignedChange]) -> bool {
        if self.list.device(from).is_some() {
            return true;
        }
        let mut then = self.clone();
        then.add_all(changes.to_vec());
        then.list.device(from).is_some() || then.list.vain <= self.list.vain.max(VAIN)
    }

    /// The signatures, which don't depend on who may do what.
    fn check(&self, id: &Hash, signed: &SignedChange) -> Result<(), Bad> {
        let c = &signed.change;
        let good = |b: bool| if b { Ok(()) } else { Err(Bad::Forged) };
        let card =
            |person: &Hash, card: &Signed<DeviceCard>| self.people.get(person).is_some_and(|p| check_device(p, card));
        // A new device may bring its own first change.
        let mut fresh: Option<&Public> = None;
        match &c.act {
            Act::Make { by, device, kind } => {
                fresh = Some(&device.what.key);
                if let Kind::Direct(with) = kind
                    && with.id() == by.id()
                {
                    return Err(Bad::Nonsense);
                }
            }
            Act::Join(j) => {
                let (person, device) = (j.person.id(), j.device.what.id());
                let said = joining(&c.room, &j.invite, &person, &device, j.made);
                good(check_device(&j.person, &j.device))?;
                good(j.device.what.key.check(Use::Join, &said, &j.consent).is_ok())?;
                let key = self.invite_key(&j.invite).ok_or(Bad::Early)?;
                good(check_single(&key, Use::Join, &said, &j.ticket).is_ok())?;
            }
            Act::Device(d) => {
                good(card(&d.what.person, d))?;
                fresh = (d.what.id() == c.by).then_some(&d.what.key);
            }
            Act::DeviceGone { card, .. } => {
                let p = self.people.get(&card.what.person).ok_or(Bad::Early)?;
                good(card.check(&p.identity, Use::Gone).is_ok())?;
            }
            Act::Reset { reset, device, yes } => {
                let old = self.people.get(&reset.old).ok_or(Bad::Early)?;
                let said = resetting(&reset.old, &reset.new.id());
                good(old.recovery.check(Use::Reset, &said, &reset.sig).is_ok())?;
                good(reset.new.identity.check(Use::Reset, &said, yes).is_ok())?;
                good(check_device(&reset.new, device))?;
                fresh = (device.what.id() == c.by).then_some(&device.what.key);
            }
            Act::HandOver { to, sig } => {
                let by = self.devices.get(&c.by).ok_or(Bad::Forged)?.what.person;
                let p = self.people.get(&by).ok_or(Bad::Forged)?;
                let said = handing(&c.room, &c.epoch, &by, to);
                good(p.recovery.check(Use::Handover, &said, sig).is_ok())?;
            }
            Act::TakeBack { who, device, made, sig } => {
                let d = self.devices.get(device).filter(|d| d.what.person == *who).ok_or(Bad::Early)?;
                good(d.what.key.check(Use::Join, &taking_back(&c.room, who, *made), sig).is_ok())?;
            }
            Act::Bot { person, card, device, yes } => {
                let owner = self.people.get(&card.what.owner).ok_or(Bad::Early)?;
                good(card.what.bot == person.id() && card.check(&owner.identity, Use::Bot).is_ok())?;
                let said = belonging(&card.what.owner, &card.what.bot);
                good(person.identity.check(Use::Machine, &said, yes).is_ok())?;
                good(check_device(person, device))?;
            }
            Act::Set(Setting::Name(n)) if n.trim().is_empty() || n.len() > 400 => return Err(Bad::Nonsense),
            Act::Set(Setting::Rate(r)) if !(32..=256).contains(r) => return Err(Bad::Nonsense),
            Act::Set(Setting::Relay(r)) if r.len() > 500 => return Err(Bad::Nonsense),
            Act::Emoji { name, .. } if name.is_empty() || name.len() > 64 => return Err(Bad::Nonsense),
            Act::Formats(f) if f.is_empty() || f.len() > 16 => return Err(Bad::Nonsense),
            _ => {}
        }
        let key = self.devices.get(&c.by).map(|d| &d.what.key).or(fresh).ok_or(Bad::Forged)?;
        good(key.check(Use::Operation, &id.0, &signed.sig).is_ok())
    }

    fn invite_key(&self, id: &Hash) -> Option<Vec<u8>> {
        self.changes.values().find_map(|e| match &e.signed.change.act {
            Act::Invite(i) if i.id() == *id => Some(i.key.clone()),
            _ => None,
        })
    }

    /// Notes the keys a change brings, for checking what comes later. Gives back which were new.
    fn remember(&mut self, act: &Act) -> Learned {
        let mut new_people = vec![];
        let mut person = |p: &Person| {
            let id = p.id();
            self.people.entry(id).or_insert_with(|| {
                new_people.push(id);
                Arc::new(p.clone())
            });
        };
        let card = match act {
            Act::Make { by, device, kind } => {
                person(by);
                if let Kind::Direct(with) = kind {
                    person(with);
                }
                Some(device)
            }
            Act::Join(j) => {
                person(&j.person);
                Some(&j.device)
            }
            Act::Reset { reset, device, .. } => {
                person(&reset.new);
                Some(&**device)
            }
            Act::Bot { person: p, device, .. } => {
                person(p);
                Some(&**device)
            }
            Act::Device(d) => Some(&**d),
            _ => None,
        };
        let mut changed = None;
        if let Some(d) = card {
            let (new, id) = (&d.what, d.what.id());
            let old = self.devices.get(&id);
            if old.is_none_or(|o| new.version > o.what.version) {
                changed = Some((id, self.devices.insert(id, d.clone())));
            }
        }
        (new_people, changed)
    }

    fn forget(&mut self, (people, device): Learned) {
        for p in people {
            self.people.remove(&p);
        }
        if let Some((id, old)) = device {
            match old {
                Some(o) => self.devices.insert(id, o),
                None => self.devices.remove(&id),
            };
        }
    }

    /// How many bytes a change has.
    pub fn size_of(&self, id: &Hash) -> Option<usize> {
        self.changes.get(id).map(|e| pack(&e.signed).len())
    }

    /// These changes, earliest first.
    pub fn in_order(&self, ids: &[Hash]) -> Vec<SignedChange> {
        let mut all: Vec<_> = ids.iter().filter_map(|h| self.changes.get_key_value(h)).collect();
        all.sort_by_key(|(h, e)| (e.depth, **h));
        all.into_iter().map(|(_, e)| e.signed.clone()).collect()
    }

    /// Everything a change knew of, directly or not.
    pub fn before(&self, from: &[Hash]) -> HashSet<Hash> {
        let mut seen = HashSet::new();
        let mut todo = from.to_vec();
        while let Some(h) = todo.pop() {
            if let Some(e) = self.changes.get(&h)
                && seen.insert(h)
            {
                todo.extend(&e.signed.change.after);
            }
        }
        seen
    }

    /// The latest of these changes and of everything up to some others.
    pub fn tops(&self, set: &HashSet<Hash>, others: &[Hash]) -> Vec<Hash> {
        let mut all = self.before(others);
        all.extend(set);
        let below: HashSet<&Hash> =
            all.iter().filter_map(|h| self.changes.get(h)).flat_map(|e| &e.signed.change.after).collect();
        let mut tops: Vec<Hash> = all.iter().filter(|h| !below.contains(h)).copied().collect();
        tops.sort_unstable();
        tops
    }

    /// The changes that do nothing and lie between these and the ones that do something.
    fn idle_below(&self, from: &[Hash]) -> HashSet<Hash> {
        let mut seen = HashSet::new();
        let mut todo = from.to_vec();
        while let Some(h) = todo.pop() {
            if let Some(e) = self.changes.get(&h).filter(|e| e.idle)
                && seen.insert(h)
            {
                todo.extend(&e.signed.change.after);
            }
        }
        seen
    }

    /// The changes someone lacks who has everything up to `heads`, earliest first. One that does nothing comes right
    /// before the one that builds on it.
    pub fn missing(&self, heads: &[Hash]) -> Vec<SignedChange> {
        self.pieces(heads, usize::MAX).pop().unwrap_or_default()
    }

    /// What a device that isn't in the room any more still lacks of what it may have, if it knows everything up to `heads`.
    pub fn missing_outside(&self, device: &Hash, heads: &[Hash]) -> Vec<SignedChange> {
        let Reach::Until(set) = self.reach(device) else { return vec![] };
        let mut all = self.missing(heads);
        all.retain(|c| set.contains(&c.id()));
        all
    }

    /// Which changes a device may have. Whoever isn't in the room any more, or not after all, gets those that say so, and
    /// doesn't hear who came and went later.
    pub fn reach(&self, device: &Hash) -> Reach {
        let l = &self.list;
        if l.device(device).is_some() {
            return Reach::All;
        }
        let theirs = self.person_of(device).is_some_and(|p| l.members.contains_key(&p));
        if !l.off.contains_key(device) && (theirs || l.kind != Some(Kind::Room)) {
            // It may be let in by its person, or be told by it that they are back.
            return Reach::All;
        }
        let end = |d: &Hash| l.off.get(d).map(|o| o.change).or_else(|| l.ends.get(d).copied());
        if let Some(end) = end(device) {
            return Reach::Until(self.before(&[end]));
        }
        // Someone let them in, but that came to nothing. Only their own room knows them as a member until they hear why.
        let joins = |c: &SignedChange| match &c.change.act {
            Act::Join(j) => Some((c.id(), c.change.by, j.invite, j.device.what.id())),
            _ => None,
        };
        let all: Vec<_> = self.changes.values().filter_map(|e| joins(&e.signed)).collect();
        let came = |d: &Hash| all.iter().find(|(h, .., who)| who == d && self.list_at(&[*h]).device(d).is_some());
        let Some(first) = came(device) else { return Reach::Nothing };
        // Whoever is out can still sign that they let someone in, and name the latest changes there. That explains nothing,
        // and must not open those changes to anyone.
        let counts =
            |h: &Hash, by: &Hash| l.device(by).is_some() || end(by).is_some_and(|e| self.before(&[e]).contains(h));
        let (mut why, mut todo, mut seen) = (vec![], vec![first], HashSet::from([*device]));
        // The join by a member that all of it goes back to.
        let mut top = None;
        while let Some((id, by, invite, _)) = todo.pop() {
            why.push(*id);
            top = l.device(by).is_some().then_some(id);
            why.extend(l.invites.get(invite).and_then(|i| i.off));
            why.extend(all.iter().filter(|(h, b, i, _)| i == invite && counts(h, b)).map(|(h, ..)| *h));
            why.extend(end(by));
            // If nobody took out the one who let them in, that one never counted either, and there is a reason for that.
            if end(by).is_none() && l.device(by).is_none() && seen.insert(*by) {
                todo.extend(came(by));
            }
        }
        let set = self.before(&why);
        let out = |set: &HashSet<Hash>| self.at(Some(set)).device(device).is_none();
        let Some(id) = top.filter(|_| !out(&set)) else { return Reach::Until(set) };
        // Nobody who was removed had a part in it, so it was a setting or a place in a full room, decided elsewhere at the
        // same time. As much of that as it takes is theirs to know, the oldest first.
        let later = self.after(id);
        let decides = |c: &Act| matches!(c, Act::Set(Setting::Approve(_) | Setting::Limit(_)) | Act::Join(_));
        let mut same: Vec<_> = self
            .changes
            .iter()
            .filter(|(h, e)| !e.idle && !set.contains(*h) && !later.contains(*h) && decides(&e.signed.change.act))
            .filter(|(h, e)| counts(h, &e.signed.change.by))
            .map(|(h, e)| (e.depth, *h))
            .collect();
        same.sort();
        let with = |n: usize| {
            let heads: Vec<Hash> = why.iter().copied().chain(same[..n].iter().map(|(_, h)| *h)).collect();
            self.before(&heads)
        };
        // Working out a list takes a while in a big room, so this halves what is left each time.
        let (mut few, mut enough) = (0, same.len());
        while enough - few > 1 {
            let half = usize::midpoint(few, enough);
            if out(&with(half)) { enough = half } else { few = half }
        }
        Reach::Until(with(enough))
    }

    /// Everything that was done by someone who knew of this change.
    fn after(&self, id: &Hash) -> HashSet<Hash> {
        onwards(&self.next(), id)
    }

    /// The changes that come right after each one.
    fn next(&self) -> HashMap<Hash, Vec<Hash>> {
        let mut next: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (h, e) in &self.changes {
            for a in &e.signed.change.after {
                next.entry(*a).or_default().push(*h);
            }
        }
        next
    }

    /// What a device lacks that has these heads, as far as it may have it.
    pub fn pieces_for(&self, device: &Hash, heads: &[Hash], size: usize) -> Vec<Vec<SignedChange>> {
        match self.reach(device) {
            Reach::All => self.pieces(heads, size),
            Reach::Until(set) => self.pieces_in(Some(&set), heads, size),
            Reach::Nothing => vec![],
        }
    }

    /// The same in pieces of about this many. Each of them can be taken in without the next one: what is only kept for a
    /// change that builds on it comes in the same piece as that change.
    pub fn pieces(&self, heads: &[Hash], size: usize) -> Vec<Vec<SignedChange>> {
        self.pieces_in(None, heads, size)
    }

    fn pieces_in(&self, only: Option<&HashSet<Hash>>, heads: &[Hash], size: usize) -> Vec<Vec<SignedChange>> {
        let mut out = self.before(heads);
        let open = |h: &Hash| only.is_none_or(|o| o.contains(h));
        let mut all: Vec<_> = self.changes.iter().filter(|(h, e)| !e.idle && !out.contains(*h) && open(h)).collect();
        all.sort_by_key(|(h, e)| (e.depth, **h));
        let mut pieces = vec![vec![]];
        for (h, e) in all {
            let mut need = self.up_to(&e.signed.change.after, &out);
            if !need.is_empty() && !self.is_by_member(h) {
                continue;
            }
            need.push(*h);
            if pieces.last().is_some_and(|p| p.len() >= size) {
                pieces.push(vec![]);
            }
            let piece = pieces.last_mut().expect("there is always one");
            piece.extend(need.iter().map(|h| self.changes[h].signed.clone()));
            out.extend(need);
        }
        pieces.retain(|p| !p.is_empty());
        pieces
    }

    /// These changes and everything they knew of, except what is known already. Earliest first.
    fn up_to(&self, from: &[Hash], known: &HashSet<Hash>) -> Vec<Hash> {
        let mut seen = HashSet::new();
        let mut todo = from.to_vec();
        while let Some(h) = todo.pop() {
            if !known.contains(&h) && seen.insert(h) {
                todo.extend(&self.changes[&h].signed.change.after);
            }
        }
        let mut all: Vec<Hash> = seen.into_iter().collect();
        all.sort_by_key(|h| (self.changes[h].depth, *h));
        all
    }

    /// Works out the list from all changes.
    fn settle(&mut self) {
        self.list = Arc::new(self.at(None));
        self.settled = true;
    }

    /// The list as it was for someone who knew of everything up to `heads`.
    pub fn list_at(&self, heads: &[Hash]) -> List {
        self.at(Some(&self.before(heads)))
    }

    fn at(&self, only: Option<&HashSet<Hash>>) -> List {
        // A removal drops what the removed person did without knowing of it, which can in turn change what counted. Each
        // round drops more, so this ends.
        let mut dropped = self.too_late(only);
        loop {
            let (list, removals) = self.run(only, &dropped);
            let more = self.unaware(only, &removals);
            if more.is_subset(&dropped) {
                return list;
            }
            dropped.extend(more);
        }
    }

    /// The changes that take a device off.
    fn all_gone(&self) -> impl Iterator<Item = (Hash, &Change, &DeviceGone)> {
        self.changes.iter().filter_map(|(h, e)| match &e.signed.change.act {
            Act::DeviceGone { card, .. } => Some((*h, &*e.signed.change, &card.what)),
            _ => None,
        })
    }

    /// The devices that brought a card here that takes a device off, and whether that one signed the card itself. Others
    /// pass it on.
    pub fn brought(&self, card: &DeviceGone) -> Vec<(Hash, bool)> {
        let own = |c: &Change| self.person_of(&c.by) == Some(card.person);
        self.all_gone().filter(|(.., g)| *g == card).map(|(_, c, _)| (c.by, own(c) && is_first(c, card))).collect()
    }

    /// Devices of a person can take each other off while they don't reach each other. If both removals counted, the person
    /// would be left without any. So only the earlier one does, as if the other device had heard of it in time. These are
    /// the changes that don't count because of that. The date in the card decides, because it is the same in every room.
    fn too_late(&self, only: Option<&HashSet<Hash>>) -> HashSet<Hash> {
        // A card with a negative date is for a device that goes on with a new key.
        let mut cards: BTreeMap<(i64, Hash), Vec<(Hash, &Change, &DeviceGone)>> = BTreeMap::new();
        for (h, c, g) in self.all_gone().filter(|(h, _, g)| g.made >= 0 && only.is_none_or(|o| o.contains(h))) {
            cards.entry((g.made, g.device())).or_default().push((h, c, g));
        }
        let mut out = HashSet::new();
        let mut off: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for ((_, d), all) in &cards {
            // Anyone may pass a card on and date that as they like, so only the person's own devices count, and the one that
            // was there first. That is the same one for everybody.
            let own = all.iter().filter(|(_, c, g)| is_first(c, g) && self.person_of(&c.by) == Some(g.person));
            let first = own.min_by_key(|(h, ..)| (self.changes[h].depth, *h));
            let by = first.and_then(|(h, c, _)| off.get(&c.by).map(|by| (h, by)));
            // A removal that the other one knew of was there before it, whatever the dates say.
            if by.is_some_and(|(h, by)| by.iter().any(|b| !self.before(&[*b]).contains(h))) {
                out.extend(all.iter().map(|(h, ..)| *h));
                continue;
            }
            let here = off.entry(*d).or_default();
            match first {
                Some((h, ..)) => here.push(*h),
                None => here.extend(all.iter().map(|(h, ..)| *h)),
            }
        }
        out
    }

    /// The changes by removed people that neither knew of the removal nor were known to it.
    fn unaware(&self, only: Option<&HashSet<Hash>>, removals: &[(Hash, Vec<Hash>)]) -> HashSet<Hash> {
        let mut out = HashSet::new();
        if removals.is_empty() {
            return out;
        }
        let mut theirs: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (h, e) in self.changes.iter().filter(|(h, _)| only.is_none_or(|o| o.contains(h))) {
            if let Some(p) = self.person_of(&e.signed.change.by) {
                theirs.entry(p).or_default().push(*h);
            }
        }
        let next = self.next();
        for (removal, who) in removals {
            let (before, after) = (self.before(&[*removal]), onwards(&next, removal));
            let all = who.iter().filter_map(|p| theirs.get(p)).flatten();
            out.extend(all.filter(|h| !before.contains(h) && !after.contains(h)));
        }
        out
    }

    /// Goes through the changes in their order. Gives the list and the removals that counted.
    fn run(&self, only: Option<&HashSet<Hash>>, dropped: &HashSet<Hash>) -> (List, Vec<(Hash, Vec<Hash>)>) {
        let here = |h: &Hash| only.is_none_or(|o| o.contains(h));
        let mut left: HashMap<Hash, usize> = HashMap::new();
        let mut next: HashMap<Hash, Vec<Hash>> = HashMap::new();
        let mut ready = vec![];
        for (h, e) in self.changes.iter().filter(|(h, _)| here(h)) {
            let after = &e.signed.change.after;
            if after.is_empty() {
                ready.push(*h);
            }
            left.insert(*h, after.len());
            for a in after {
                next.entry(*a).or_default().push(*h);
            }
        }
        let mut list = List::default();
        let mut removals = vec![];
        while !ready.is_empty() {
            let best = (0..ready.len()).min_by_key(|i| self.order(&list, &ready[*i])).expect("there is one");
            let h = ready.swap_remove(best);
            let Entry { signed, idle, .. } = &self.changes[&h];
            let c = &signed.change;
            let may_count = !dropped.contains(&h) || matches!(c.act, Act::Join(_) | Act::Invite(_));
            let events = list.events.len();
            if *idle {
                // It did nothing where it was made, so it does nothing here either.
                list.vain += 1;
            } else if may_count && self.count(&mut list, &h, c, dropped) {
                if let Act::Remove { .. } = &c.act
                    && let Some(Did::Removed { who, .. }) = list.events.get(events).map(|e| &e.did)
                {
                    removals.push((h, who.clone()));
                }
            } else {
                if let Some(did) = self.overruled(&list, c) {
                    list.events.push(Event { id: h, time: c.time, said: c.said(), did });
                }
                list.vain += 1;
            }
            for n in next.remove(&h).unwrap_or_default() {
                let l = left.get_mut(&n).expect("every change was counted");
                *l -= 1;
                if *l == 0 {
                    ready.push(n);
                }
            }
        }
        (list, removals)
    }

    /// Makes a change count and notes what happened. Says whether its author was allowed to make it.
    fn count(&self, list: &mut List, h: &Hash, c: &Change, dropped: &HashSet<Hash>) -> bool {
        let by = self.person_of(&c.by);
        let is_in = |l: &List| by.is_some_and(|p| l.members.contains_key(&p));
        let was_in = is_in(list);
        let Ok(did) = self.apply(list, h, c, dropped) else { return false };
        list.events.extend(did.map(|did| Event { id: *h, time: c.time, said: c.said(), did }));
        list.vain += usize::from(dropped.contains(h) || !was_in && !is_in(list));
        true
    }

    /// What to say about a change that counted where it was made, and no longer does. Mostly someone else did the same, and
    /// there is nothing to say.
    fn overruled(&self, l: &List, c: &Change) -> Option<Did> {
        let by = self.devices.get(&c.by)?.what.person;
        let (who, role) = match &c.act {
            Act::Remove { who, .. } => (who.iter().filter(|w| l.members.contains_key(w)).copied().collect(), false),
            Act::Role { who, role } => {
                let same = l.role(who) == Some(*role) || l.gone.get(who).is_some_and(|g| g.by == *who);
                (if same { vec![] } else { vec![*who] }, true)
            }
            _ => return None,
        };
        (!who.is_empty()).then_some(Did::Overruled { who, by, role })
    }

    /// Which of several changes goes first when none knew of the others.
    fn order(&self, list: &List, h: &Hash) -> (std::cmp::Reverse<Option<Role>>, bool, i64, Hash) {
        let c = &self.changes[h].signed.change;
        let role = self.devices.get(&c.by).and_then(|d| list.role(&d.what.person));
        let removal = matches!(c.act, Act::Remove { .. } | Act::DeviceGone { .. } | Act::Reset { .. });
        (std::cmp::Reverse(role), !removal, c.time, *h)
    }

    /// Makes a change count, if its author may.
    fn apply(&self, l: &mut List, h: &Hash, c: &Change, dropped: &HashSet<Hash>) -> Result<Option<Did>, &'static str> {
        if let Act::Make { kind, by, device } = &c.act {
            if l.kind.is_some() {
                return Err("the room is there already");
            }
            l.kind = Some(kind.clone());
            let me = by.id();
            let member = |p: &Person, role, devices| Member {
                person: Arc::new(p.clone()),
                role,
                bot: None,
                devices,
                from: Since::of(h, c),
                joined: Since::of(h, c),
                by: me,
                invite: None,
            };
            let role = if matches!(kind, Kind::Direct(_)) { Role::Member } else { Role::Owner };
            let devices = BTreeMap::from([(device.what.id(), device.what.clone())]);
            l.members.insert(me, member(by, role, devices));
            match kind {
                Kind::Direct(with) => {
                    l.members.insert(with.id(), member(with, Role::Member, BTreeMap::new()));
                    l.settings.approve = false;
                }
                _ => l.owner = Some(me),
            }
            return Ok(Some(Did::Made { by: me }));
        }

        // These carry a signature by the person themselves, so it doesn't matter who brings them.
        match &c.act {
            Act::Device(d) => {
                let (id, card) = (d.what.id(), &d.what);
                // Whoever was removed lets nobody in, but a device may always speak for itself.
                if id != c.by && !self.person_of(&c.by).is_some_and(|p| l.members.contains_key(&p)) {
                    return Err("they aren't here");
                }
                let place = l.members.get_mut(&card.person);
                let m = match place {
                    Some(m) => m,
                    None => &mut l.waiting.get_mut(&card.person).ok_or("nobody with that name is here")?.member,
                };
                let limit = if m.bot.is_some() { 1 } else { 10 };
                if let Some(old) = m.devices.get_mut(&id) {
                    if card.version <= old.version {
                        return Err("an older address");
                    }
                    *old = card.clone();
                    return Ok(None);
                }
                if l.off.contains_key(&id) || l.last.get(&id).is_some_and(|(_, at)| *at >= card.made) {
                    return Err("the device was removed");
                }
                // A bot runs on one machine at a time, so a new one takes the place of the old.
                if m.bot.is_some() {
                    m.devices.clear();
                }
                if m.devices.len() >= limit {
                    return Err("too many devices");
                }
                m.devices.insert(id, card.clone());
                return Ok(Some(Did::DeviceAdded { who: card.person, device: id }));
            }
            Act::DeviceGone { card, last } => {
                let (g, d) = (&card.what, card.what.device());
                let m = l.members.get_mut(&g.person).ok_or("nobody with that name is here")?;
                let off = Off { change: *h, moved: g.made < 0 };
                let at = g.made.saturating_abs().max(c.time);
                if m.devices.remove(&d).is_some() {
                    let place = last.as_ref().filter(|x| x.device == d).map_or(u64::MAX, |x| x.place + 1);
                    l.last.insert(d, (place, at));
                    l.off.insert(d, off);
                    return Ok(Some(Did::DeviceGone { who: g.person, device: d }));
                }
                // It isn't here, and now it can't come either. That it was removed counts more than that it moved on.
                if l.off.get(&d).is_some_and(|o| off.moved || !o.moved) {
                    return Err("the device was removed");
                }
                l.last.entry(d).or_insert((0, at));
                l.off.insert(d, off);
                return Ok(None);
            }
            Act::Reset { reset, device, .. } => {
                if l.resets.contains_key(&reset.old) {
                    return Err("another reset was first");
                }
                let new = reset.new.id();
                if new == reset.old || l.resets.contains_key(&new) {
                    return Err("nobody goes back to an identity they gave up");
                }
                if l.gone.get(&new).is_some_and(|g| g.by != new) {
                    return Err("they were removed");
                }
                if l.members.get(&new).is_some_and(|m| m.bot.is_some()) {
                    return Err("a bot is nobody's new identity");
                }
                let mut m = l.members.remove(&reset.old).ok_or("nobody with that name is here")?;
                // The new identity may have come in by itself before the others heard of the reset.
                let there = l.members.remove(&new);
                l.waiting.remove(&new);
                l.gone.remove(&new);
                for d in m.devices.keys() {
                    l.last.insert(*d, (u64::MAX, c.time));
                    l.ends.insert(*d, *h);
                }
                if m.role == Role::Admin {
                    m.role = Role::Member;
                    l.was_admin.insert(new);
                }
                if l.owner == Some(reset.old) {
                    l.owner = Some(new);
                }
                m.person = Arc::new(reset.new.clone());
                m.devices = there.as_ref().map(|t| t.devices.clone()).unwrap_or_default();
                if !l.off.contains_key(&device.what.id()) {
                    m.devices.insert(device.what.id(), device.what.clone());
                }
                if let Some(t) = there {
                    m.role = m.role.max(t.role);
                    if t.from.ms < m.from.ms {
                        m.from = t.from;
                    }
                }
                // Their bots stop until the new identity vouches for them. The thief may hold any link, so all of them go.
                l.members.retain(|_, m| m.bot.as_ref().is_none_or(|b| b.owner != reset.old));
                l.invites.values_mut().filter(|i| i.off.is_none()).for_each(|i| i.off = Some(*h));
                l.members.insert(new, m);
                l.resets.insert(reset.old, new);
                l.gone.insert(reset.old, Gone { by: new, at: c.time });
                return Ok(Some(Did::Reset { old: reset.old, new }));
            }
            _ => {}
        }

        let me = self.person_of(&c.by).ok_or("nobody knows that device")?;
        let known = l.members.get(&me).is_some_and(|m| m.devices.contains_key(&c.by));

        if let Act::Join(j) = &c.act {
            let who = j.person.id();
            // Whoever let them in was being removed at the time, or was let in by someone who was.
            let mut shaky = !known || dropped.contains(h);
            if shaky && !l.waiting.contains_key(&me) && !dropped.contains(h) {
                return Err("only members let people in");
            }
            if l.members.contains_key(&who) || l.resets.contains_key(&who) {
                return Err("they are in the room already");
            }
            // Members keep every request they see. One that was made before its person left mustn't bring them back.
            let left = l.gone.get(&who).is_some_and(|g| g.by == who && j.made <= g.at);
            if left || l.asked.contains(&(who, j.made)) {
                return Err("it is an old request");
            }
            let full = l.is_full();
            let i = l.invites.get_mut(&j.invite).ok_or("no such invite")?;
            if j.made > i.card.until || (i.card.once && i.used > 0) {
                return Err("the invite no longer works");
            }
            if let Some(off) = i.off {
                if self.before(&c.after).contains(&off) {
                    return Err("the invite no longer works");
                }
                shaky = true;
            }
            if full {
                return Err("the room is full");
            }
            i.used += 1;
            l.asked.insert((who, j.made));
            let (by, open) = (i.by, i.card.history && l.settings.history);
            let joined = Since::of(h, c);
            let from = l.members.get(&by).filter(|_| open).map_or_else(|| joined.clone(), |m| m.from.clone());
            let owner = l.owner == Some(who);
            let member = Member {
                person: Arc::new(j.person.clone()),
                role: if owner { Role::Owner } else { Role::Member },
                bot: None,
                devices: BTreeMap::from([(j.device.what.id(), j.device.what.clone())]),
                from,
                joined,
                by,
                invite: Some(j.invite),
            };
            let back = l.gone.get(&who).filter(|g| g.by != who).map(|g| (g.by, g.at));
            if !owner && (shaky || l.settings.approve || back.is_some()) {
                l.waiting.insert(who, Waiting { member, asked: j.made, back });
                return Ok(Some(Did::Waits { who, by }));
            }
            i.joined += 1;
            l.gone.remove(&who);
            l.members.insert(who, member);
            return Ok(Some(Did::Joined { who, by, history: open }));
        }

        if !known || dropped.contains(h) {
            // An invite like that still says who came through it, so that they can wait to be let in.
            if let Act::Invite(card) = &c.act
                && (dropped.contains(h) || l.waiting.contains_key(&me))
            {
                let invite = Invite {
                    card: card.clone(),
                    by: me,
                    made: c.time,
                    used: 0,
                    joined: 0,
                    off: Some(Hash::ZERO),
                    turned_away: false,
                };
                l.invites.entry(card.id()).or_insert(invite);
            }
            return Err("only members may do that");
        }
        let my = l.members[&me].clone();
        let bot = my.bot.is_some();
        let runs = my.role >= Role::Admin && !bot && !l.is_direct();
        let may = |b: bool| if b { Ok(()) } else { Err("not allowed to") };
        match &c.act {
            Act::LetIn { who, yes } => {
                may(runs)?;
                let w = l.waiting.remove(who).ok_or("nobody is waiting")?;
                if !yes {
                    if let Some(i) = w.member.invite.and_then(|i| l.invites.get_mut(&i)) {
                        i.turned_away = true;
                    }
                    return Ok(Some(Did::TurnedAway { who: *who, by: me }));
                }
                if l.is_full() {
                    l.waiting.insert(*who, w);
                    return Err("the room is full");
                }
                let mut m = w.member;
                let (by, open) = (m.by, m.sees_more());
                m.joined = Since::of(h, c);
                if !open {
                    m.from = m.joined.clone();
                }
                if let Some(i) = m.invite.and_then(|i| l.invites.get_mut(&i)) {
                    i.joined += 1;
                }
                l.gone.remove(who);
                l.members.insert(*who, m);
                Ok(Some(Did::Joined { who: *who, by, history: open }))
            }
            Act::TakeBack { who, made, .. } => {
                // One that is older than what they asked for last says nothing about it.
                l.waiting.get(who).filter(|w| w.asked <= *made).ok_or("nobody is waiting")?;
                l.waiting.remove(who);
                Ok(Some(Did::TurnedAway { who: *who, by: *who }))
            }
            Act::Remove { who, last, since } => {
                let mut out: Vec<Hash> = vec![];
                for w in who {
                    let Some(m) = l.members.get(w) else { continue };
                    let own_bot = m.bot.as_ref().is_some_and(|b| b.owner == me);
                    let over = runs && (m.role < my.role) && *w != me;
                    if (own_bot && !bot) || over {
                        out.extend(l.with_bots(w));
                    }
                }
                may(!out.is_empty())?;
                // Someone who was removed may still hold any link they ever saw, so all of them stop working.
                if out.iter().any(|w| l.members[w].bot.is_none()) {
                    l.invites.values_mut().filter(|i| i.off.is_none()).for_each(|i| i.off = Some(*h));
                }
                out.sort();
                out.dedup();
                for w in &out {
                    // A bot that only goes along with its owner comes back the same way.
                    let owner = l.members[w].bot.as_ref().map(|b| b.owner).filter(|o| out.contains(o));
                    self.take_out(l, w, h, owner.unwrap_or(me), c.time, last);
                    if let Some(s) = since.filter(|_| runs) {
                        l.cleared.push((*w, s, c.time));
                    }
                }
                Ok(Some(Did::Removed { who: out, by: me, since: since.filter(|_| runs) }))
            }
            Act::Leave => {
                for w in l.with_bots(&me) {
                    self.take_out(l, &w, h, me, c.time, &[]);
                }
                Ok(Some(Did::Left { who: me }))
            }
            Act::Role { who, role } => {
                may(runs && *role != Role::Owner && *who != me)?;
                let m = l.members.get_mut(who).ok_or("nobody with that name is here")?;
                may(m.bot.is_none() && m.role != Role::Owner && m.role != *role)?;
                may(my.role == Role::Owner || *role == Role::Admin)?;
                m.role = *role;
                l.was_admin.remove(who);
                Ok(Some(Did::Role { who: *who, role: *role, by: me }))
            }
            Act::HandOver { to, .. } => {
                may(my.role == Role::Owner && *to != me && !l.is_direct())?;
                may(l.members.get(to).is_some_and(|m| m.bot.is_none()))?;
                l.offer = Some((*h, me, *to));
                Ok(Some(Did::Offered { to: *to, by: me }))
            }
            Act::TakeOver { offer, yes } => {
                let (id, from, to) = l.offer.ok_or("nothing was offered")?;
                may(id == *offer && !bot && (to == me || from == me && !yes))?;
                l.offer = None;
                if !yes {
                    return Ok(None);
                }
                may(l.role(&from) == Some(Role::Owner))?;
                l.members.get_mut(&from).expect("they are the owner").role = Role::Admin;
                l.members.get_mut(&me).expect("they are a member").role = Role::Owner;
                l.owner = Some(me);
                Ok(Some(Did::Owner { who: me }))
            }
            Act::Set(s) => {
                may(runs || (matches!(l.kind, Some(Kind::Own)) && !bot))?;
                let t = &mut l.settings;
                match s.clone() {
                    Setting::Name(n) => t.name = n,
                    Setting::Icon(i) => t.icon = i,
                    Setting::Rate(r) => t.rate = r,
                    Setting::Relays(r) => t.relays = r,
                    Setting::Relay(r) => t.relay = r,
                    Setting::History(b) => t.history = b,
                    Setting::Limit(n) => t.limit = n,
                    Setting::Approve(b) => t.approve = b,
                }
                Ok(Some(Did::Set { by: me, what: s.clone() }))
            }
            Act::Invite(i) => {
                may(!bot && matches!(l.kind, Some(Kind::Room)))?;
                let mut card = i.clone();
                // One that brings history along works for one person, and only where the room allows it.
                card.history &= l.settings.history;
                card.once |= card.history;
                may(card.until > c.time && !l.invites.contains_key(&i.id()))?;
                l.invites.insert(
                    i.id(),
                    Invite { card, by: me, made: c.time, used: 0, joined: 0, off: None, turned_away: false },
                );
                Ok(None)
            }
            Act::TurnOff(id) => {
                let i = l.invites.get_mut(id).ok_or("no such invite")?;
                may(!bot && (runs || i.by == me))?;
                i.off = Some(*h);
                Ok(None)
            }
            Act::Unlock { who, from } => {
                may(!bot && *who != me && l.settings.history && !l.is_direct())?;
                let m = l.members.get_mut(who).ok_or("nobody with that name is here")?;
                // Nobody gives away more than they can see themselves.
                let from = (*from).max(my.from.ms);
                may(from < m.from.ms)?;
                m.from = Since { ms: from, ..my.from };
                Ok(Some(Did::Unlocked { who: *who, by: me, from }))
            }
            Act::Bot { person, card, device, .. } => {
                may(!bot && card.what.owner == me && matches!(l.kind, Some(Kind::Room)))?;
                let who = person.id();
                // Once an admin took a bot out, only an admin lets it back in.
                may(runs || l.gone.get(&who).is_none_or(|g| g.by == me))?;
                if l.members.contains_key(&who) {
                    return Err("the bot is in the room already");
                }
                if l.is_full() {
                    return Err("the room is full");
                }
                l.gone.remove(&who);
                let m = Member {
                    person: Arc::new((**person).clone()),
                    role: Role::Member,
                    bot: Some(Bot { owner: me }),
                    devices: BTreeMap::from([(device.what.id(), device.what.clone())]),
                    from: my.from,
                    joined: Since::of(h, c),
                    by: me,
                    invite: None,
                };
                l.members.insert(who, m);
                Ok(Some(Did::Bot { who, by: me }))
            }
            Act::Emoji { name, file } => {
                may(runs)?;
                l.emoji.insert(name.clone(), (file.clone(), me));
                Ok(None)
            }
            Act::NoEmoji(name) => {
                may(runs)?;
                l.emoji.remove(name).ok_or("no such emoji")?;
                Ok(None)
            }
            Act::Formats(f) => {
                l.formats.insert(c.by, f.clone());
                Ok(None)
            }
            Act::Format(to) => {
                may(*to > l.format.max(1))?;
                // The owner and the admins may leave someone behind, and so may people among their own devices or in a
                // direct message, where nobody has a say over the others. Anyone else waits until everyone is ready.
                let shared = matches!(l.kind, Some(Kind::Room));
                may(runs || (!shared && !bot) || l.devices().all(|(d, _)| l.speaks(d, *to)))?;
                l.format = *to;
                Ok(None)
            }
            Act::Make { .. } | Act::Join(_) | Act::Device(_) | Act::DeviceGone { .. } | Act::Reset { .. } => {
                unreachable!("these were dealt with above")
            }
        }
    }

    fn take_out(&self, l: &mut List, who: &Hash, change: &Hash, by: Hash, at: i64, last: &[Last]) {
        let Some(m) = l.members.remove(who) else { return };
        for d in m.devices.keys() {
            let place =
                last.iter().find(|x| x.device == *d).map_or(if by == *who { u64::MAX } else { 0 }, |x| x.place + 1);
            l.last.insert(*d, (place, at));
            l.ends.insert(*d, *change);
        }
        // Everything from a key that they gave up for a new one counted until now.
        for x in last.iter().filter(|x| !m.devices.contains_key(&x.device) && self.person_of(&x.device) == Some(*who)) {
            if let Some(end) = l.last.get_mut(&x.device).filter(|(place, _)| *place > x.place + 1) {
                *end = (x.place + 1, at);
                l.ends.insert(x.device, *change);
            }
        }
        // Whoever is removed also knows the keys behind the links they made.
        l.invites.values_mut().filter(|i| i.by == *who).for_each(|i| i.off = Some(*change));
        l.gone.insert(*who, Gone { by, at });
        if l.offer.is_some_and(|(_, from, to)| from == *who || to == *who) {
            l.offer = None;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use warble_crypto::hybrid::{Seed, Single};
    use warble_crypto::identity::Master;

    use super::*;
    use crate::log::FileKind;

    /// Someone with one device, for tests.
    pub(crate) struct Pal {
        pub master: Master,
        pub person: Person,
        pub key: Key,
        pub card: Signed<DeviceCard>,
    }

    impl Pal {
        pub fn new() -> Self {
            let master = Master::new();
            let person = master.person();
            Self::device(&master, &person)
        }

        /// Another device of the same person.
        pub fn device(master: &Master, person: &Person) -> Self {
            let key = Key::from_seed(&Seed::new());
            let card = crate::cards::tests::card(person, &key, 0);
            let card = Signed::new(&Key::from_seed(&master.identity()), Use::Device, card);
            Self { master: master.clone(), person: person.clone(), key, card }
        }

        pub fn id(&self) -> Hash {
            self.person.id()
        }

        pub fn dev(&self) -> Hash {
            self.card.what.id()
        }

        fn make(&self, m: &Members, now: i64, act: Act) -> SignedChange {
            m.change(&self.key, self.dev(), Hash::ZERO, now, act)
        }

        /// Goes on in the place of an old identity.
        fn takes_over(&self, reset: Reset) -> Act {
            let said = resetting(&reset.old, &self.id());
            let yes = Box::new(Key::from_seed(&self.master.identity()).sign(Use::Reset, &said));
            Act::Reset { reset: Box::new(reset), device: Box::new(self.card.clone()), yes }
        }

        /// Comes in as someone's bot.
        fn belongs_to(&self, owner: &Self) -> Act {
            let card = BotCard { owner: owner.id(), bot: self.id(), made: 0 };
            let card = Box::new(Signed::new(&Key::from_seed(&owner.master.identity()), Use::Bot, card));
            let said = belonging(&owner.id(), &self.id());
            let yes = Box::new(Key::from_seed(&self.master.identity()).sign(Use::Machine, &said));
            Act::Bot { person: Box::new(self.person.clone()), card, device: Box::new(self.card.clone()), yes }
        }

        fn joining(&self, room: Hash, invite: &(Hash, Single), made: i64) -> Act {
            let said = joining(&room, &invite.0, &self.id(), &self.dev(), made);
            Act::Join(Box::new(Joining {
                person: self.person.clone(),
                device: self.card.clone(),
                invite: invite.0,
                made,
                ticket: invite.1.sign(Use::Join, &said),
                consent: self.key.sign(Use::Join, &said),
            }))
        }
    }

    fn room(owner: &Pal) -> Members {
        let mut m = Members::default();
        let first = Members::start(&owner.key, Kind::Room, owner.person.clone(), owner.card.clone(), 0);
        assert_eq!(m.add_all(vec![first]).len(), 1);
        m
    }

    /// Makes a change and takes it in. Says whether it counted.
    fn act(m: &mut Members, by: &Pal, now: i64, act: Act) -> bool {
        let c = by.make(m, now, act);
        !m.add_all(vec![c]).is_empty()
    }

    fn invite(m: &mut Members, by: &Pal, now: i64, history: bool) -> (Hash, Single) {
        let key = Single::from_seed(&random());
        let card = InviteCard { key: key.public().to_vec(), answer: vec![], until: now + 1000, history, once: false };
        let id = card.id();
        assert!(act(m, by, now, Act::Invite(card)));
        (id, key)
    }

    fn bring(m: &mut Members, by: &Pal, who: &Pal, now: i64) {
        let i = invite(m, by, now, false);
        let j = who.joining(m.room(), &i, now);
        assert!(act(m, by, now, j));
        assert_eq!(m.list().role(&who.id()), Some(Role::Member));
    }

    fn merge(a: &mut Members, b: &mut Members) {
        let (x, y) = (a.missing(&b.heads()), b.missing(&a.heads()));
        b.add_all(x);
        a.add_all(y);
        assert_eq!(a.heads(), b.heads());
        assert_eq!(a.list().fingerprint(), b.list().fingerprint());
        assert_eq!(a.list().events, b.list().events);
    }

    #[test]
    fn roles_decide_who_may_do_what() {
        let (o, a, b, c) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &a, &b, 20);
        bring(&mut m, &b, &c, 30);
        let remove = |p: &Pal| Act::Remove { who: vec![p.id()], last: vec![], since: None };
        assert!(!act(&mut m, &b, 40, remove(&c)), "members can't remove");
        assert!(!act(&mut m, &a, 40, Act::Set(Setting::Name("x".into()))), "members can't change settings");
        assert!(act(&mut m, &o, 50, Act::Role { who: a.id(), role: Role::Admin }));
        assert!(act(&mut m, &a, 60, Act::Role { who: b.id(), role: Role::Admin }), "admins make admins");
        assert!(!act(&mut m, &a, 70, Act::Role { who: b.id(), role: Role::Member }), "but don't unmake them");
        assert!(!act(&mut m, &a, 70, remove(&b)), "nor remove them");
        assert!(!act(&mut m, &a, 70, remove(&o)), "nobody removes the owner");
        assert!(!act(&mut m, &o, 70, Act::Role { who: a.id(), role: Role::Owner }), "handing over takes the code");
        assert!(act(&mut m, &a, 80, remove(&c)));
        assert!(act(&mut m, &o, 90, remove(&b)));
        assert_eq!(m.list().members.len(), 2);
        assert!(!act(&mut m, &c, 100, Act::Set(Setting::Name("x".into()))), "gone is gone");
    }

    #[test]
    fn order_of_arrival_does_not_matter() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &a, &b, 20);
        act(&mut m, &o, 30, Act::Set(Setting::Name("Squad".into())));
        let mut all = m.missing(&[]);
        all.reverse();
        let mut n = Members::default();
        assert_eq!(n.add_all(all).len(), m.len());
        assert_eq!(n.list().fingerprint(), m.list().fingerprint());
        assert_eq!(n.list().settings.name, "Squad");
    }

    #[test]
    fn a_removal_stands_in_a_split() {
        let (o, a, b, x, y) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &b, 20);
        assert!(act(&mut m, &o, 25, Act::Role { who: b.id(), role: Role::Admin }));
        let mut n = m.clone();
        // On one side an admin removes A. On the other A lets X in, and X lets Y in.
        assert!(act(&mut m, &b, 100, Act::Remove { who: vec![a.id()], last: vec![], since: None }));
        bring(&mut n, &a, &x, 50);
        bring(&mut n, &x, &y, 60);
        merge(&mut m, &mut n);
        let l = m.list();
        assert_eq!(l.members.keys().collect::<BTreeSet<_>>(), BTreeSet::from([&o.id(), &b.id()]));
        assert!(l.waiting.contains_key(&x.id()), "whoever they let in waits");
        assert!(l.waiting.contains_key(&y.id()), "and so does whoever came through them");
        assert!(act(&mut m, &b, 200, Act::LetIn { who: x.id(), yes: true }));
        assert_eq!(m.list().role(&x.id()), Some(Role::Member));
    }

    #[test]
    fn the_owner_outranks_an_admin_in_a_split() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &b, 20);
        act(&mut m, &o, 25, Act::Role { who: a.id(), role: Role::Admin });
        let mut n = m.clone();
        act(&mut m, &a, 30, Act::Remove { who: vec![b.id()], last: vec![], since: None });
        act(&mut n, &o, 90, Act::Role { who: b.id(), role: Role::Admin });
        merge(&mut m, &mut n);
        assert_eq!(m.list().role(&b.id()), Some(Role::Admin), "the owner made them an admin, and admins stay");
        let said = Did::Overruled { who: vec![b.id()], by: a.id(), role: false };
        assert!(m.list().events.iter().any(|e| e.did == said), "the chat says why B is back");
    }

    #[test]
    fn coming_back_needs_a_yes() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let (r, old) = (m.room(), invite(&mut m, &a, 15, false));
        act(&mut m, &o, 20, Act::Remove { who: vec![a.id()], last: vec![], since: Some(12) });
        assert_eq!(m.list().cleared, [(a.id(), 12, 20)]);
        assert!(!act(&mut m, &o, 25, a.joining(r, &old, 25)), "their own links are off");
        let i = invite(&mut m, &o, 30, false);
        act(&mut m, &o, 31, a.joining(r, &i, 31));
        assert_eq!(m.list().waiting[&a.id()].back, Some((o.id(), 20)));
        assert!(act(&mut m, &o, 40, Act::LetIn { who: a.id(), yes: true }));
        assert_eq!(m.list().role(&a.id()), Some(Role::Member));
        assert_eq!(m.list().members[&a.id()].from.ms, 40);
    }

    #[test]
    fn only_those_who_got_in_count_on_an_invite() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        let r = m.room();
        let i = invite(&mut m, &o, 5, false);
        let joined = |m: &Members| m.list().invites[&i.0].joined;
        assert!(act(&mut m, &o, 10, a.joining(r, &i, 10)));
        assert_eq!(joined(&m), 1, "the door was open");
        act(&mut m, &o, 11, Act::Set(Setting::Approve(true)));
        assert!(act(&mut m, &o, 12, b.joining(r, &i, 12)));
        assert!(act(&mut m, &o, 13, Act::LetIn { who: b.id(), yes: false }));
        assert_eq!(joined(&m), 1, "asking isn't enough");
        assert!(act(&mut m, &o, 14, b.joining(r, &i, 14)));
        assert!(act(&mut m, &o, 15, Act::LetIn { who: b.id(), yes: true }));
        assert_eq!(joined(&m), 2);
        assert_eq!(m.list().invites[&i.0].used, 3);
    }

    #[test]
    fn whoever_waits_can_change_their_mind() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        act(&mut m, &o, 1, Act::Set(Setting::Approve(true)));
        let r = m.room();
        let i = invite(&mut m, &o, 5, false);
        assert!(act(&mut m, &o, 10, a.joining(r, &i, 10)));
        let back = |by: &Pal, made: i64| {
            let sig = by.key.sign(Use::Join, &taking_back(&r, &a.id(), made));
            Act::TakeBack { who: a.id(), device: a.dev(), made, sig }
        };
        assert!(!act(&mut m, &o, 11, back(&x, 11)), "only they can say so");
        assert!(act(&mut m, &o, 12, back(&a, 12)));
        assert!(m.list().waiting.is_empty() && !m.list().members.contains_key(&a.id()));
        assert!(!act(&mut m, &o, 13, Act::LetIn { who: a.id(), yes: true }));
        // They ask again, and what they took back before doesn't count for that.
        assert!(act(&mut m, &o, 20, a.joining(r, &i, 20)));
        assert!(!act(&mut m, &o, 21, back(&a, 12)));
        assert!(act(&mut m, &o, 22, Act::LetIn { who: a.id(), yes: true }));
    }

    #[test]
    fn history_never_reaches_further_than_the_giver_sees() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 100);
        let sees = m.list().members[&a.id()].from.ms;
        assert!(sees >= 100);
        assert!(!act(&mut m, &a, 110, Act::Unlock { who: a.id(), from: 0 }), "not for yourself");
        bring(&mut m, &a, &b, 200);
        assert!(act(&mut m, &a, 210, Act::Unlock { who: b.id(), from: 0 }));
        assert_eq!(m.list().members[&b.id()].from.ms, sees, "A sees no further than that");
        assert!(act(&mut m, &o, 220, Act::Unlock { who: b.id(), from: 0 }));
        assert_eq!(m.list().members[&b.id()].from.ms, 0);
        act(&mut m, &o, 230, Act::Set(Setting::History(false)));
        assert!(!act(&mut m, &o, 240, Act::Unlock { who: a.id(), from: 0 }));
    }

    #[test]
    fn handing_over_takes_the_recovery_code() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let said = handing(&m.room(), &Hash::ZERO, &o.id(), &a.id());
        let wrong = Box::new(a.master.recovery().sign(Use::Handover, &said));
        let c = o.make(&m, 20, Act::HandOver { to: a.id(), sig: wrong });
        assert_eq!(m.add(c), Err(Bad::Forged));
        let sig = Box::new(o.master.recovery().sign(Use::Handover, &said));
        assert!(act(&mut m, &o, 20, Act::HandOver { to: a.id(), sig }));
        assert_eq!(m.list().role(&a.id()), Some(Role::Member), "not before A takes it");
        let old = m.list().offer.unwrap().0;
        assert!(!act(&mut m, &o, 22, Act::TakeOver { offer: old, yes: true }), "nobody takes it in A's place");
        assert!(act(&mut m, &o, 24, Act::TakeOver { offer: old, yes: false }), "the owner thinks again");
        assert_eq!(m.list().offer, None);
        assert!(!act(&mut m, &a, 26, Act::TakeOver { offer: old, yes: true }));
        let sig = Box::new(o.master.recovery().sign(Use::Handover, &said));
        assert!(act(&mut m, &o, 28, Act::HandOver { to: a.id(), sig }));
        let offer = m.list().offer.unwrap().0;
        assert!(!act(&mut m, &a, 29, Act::TakeOver { offer: old, yes: true }), "that one is over");
        assert!(act(&mut m, &a, 30, Act::TakeOver { offer, yes: true }));
        assert_eq!((m.list().role(&a.id()), m.list().role(&o.id())), (Some(Role::Owner), Some(Role::Admin)));
    }

    /// Nobody becomes someone else, or brings them in as their bot, without a word from them.
    #[test]
    fn nobody_is_made_into_someone_else() {
        let (o, a, x, mallory) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &mallory, 12);
        act(&mut m, &o, 14, Act::Role { who: a.id(), role: Role::Admin });
        let was = m.list().members.clone();
        for victim in [&o, &a, &x] {
            let sig = mallory.master.recovery().sign(Use::Reset, &resetting(&mallory.id(), &victim.id()));
            let reset = Reset { old: mallory.id(), new: victim.person.clone(), sig };
            let mut turn = victim.takes_over(reset);
            let Act::Reset { yes, .. } = &mut turn else { unreachable!() };
            let key = Key::from_seed(&mallory.master.identity());
            **yes = key.sign(Use::Reset, &resetting(&mallory.id(), &victim.id()));
            let c = mallory.make(&m, 20, turn);
            assert_eq!(m.add(c), Err(Bad::Forged));
            let mut bot = victim.belongs_to(&mallory);
            let Act::Bot { yes, .. } = &mut bot else { unreachable!() };
            **yes = key.sign(Use::Machine, &belonging(&mallory.id(), &victim.id()));
            let c = mallory.make(&m, 20, bot);
            assert_eq!(m.add(c), Err(Bad::Forged));
        }
        assert_eq!(m.list().members, was);
        // Whoever was removed doesn't come back as the new identity of someone who wasn't.
        bring(&mut m, &o, &x, 30);
        assert!(act(&mut m, &o, 40, Act::Remove { who: vec![x.id()], last: vec![], since: None }));
        let sig = mallory.master.recovery().sign(Use::Reset, &resetting(&mallory.id(), &x.id()));
        let turn = x.takes_over(Reset { old: mallory.id(), new: x.person.clone(), sig });
        assert!(!act(&mut m, &mallory, 50, turn));
        assert!(m.list().role(&mallory.id()).is_some() && m.list().role(&x.id()).is_none());
    }

    /// A device belongs to whoever its id names, whatever someone else says about it.
    #[test]
    fn nobody_claims_the_device_of_another() {
        let (o, a, mallory) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &a, &mallory, 12);
        let was = m.list().members.clone();
        let sign = |c: DeviceCard| Box::new(Signed::new(&Key::from_seed(&mallory.master.identity()), Use::Device, c));
        // With Ana's key and address, but another person.
        let mut card = a.card.what.clone();
        (card.person, card.version) = (mallory.id(), 1);
        let c = mallory.make(&m, 20, Act::Device(sign(card.clone())));
        assert_eq!(m.add(c), Err(Bad::Forged), "that address isn't Mallory's");
        let secret = random();
        card.move_to(&secret);
        assert_ne!(card.id(), a.dev());
        assert!(act(&mut m, &mallory, 21, Act::Device(sign(card))));
        let l = m.list();
        assert_eq!((&l.members[&o.id()], &l.members[&a.id()]), (&was[&o.id()], &was[&a.id()]));
        assert_eq!(m.person_of(&a.dev()), Some(a.id()));
        assert!(act(&mut m, &a, 22, Act::Formats(vec![1])), "Ana goes on as before");
        // Nor does Mallory keep out one that is still to come.
        let phone = Pal::device(&a.master, &a.person);
        let gone = DeviceGone { person: mallory.id(), ..DeviceGone::of(&phone.card.what, 30) };
        let card = Signed::new(&Key::from_seed(&mallory.master.identity()), Use::Gone, gone);
        assert!(act(&mut m, &mallory, 30, Act::DeviceGone { card, last: None }));
        assert!(act(&mut m, &a, 31, Act::Device(Box::new(phone.card.clone()))));
        assert!(m.list().device(&phone.dev()).is_some());
    }

    /// Every member keeps the requests of those who came in. None of them counts twice.
    #[test]
    fn nobody_is_brought_back_without_asking() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let i = invite(&mut m, &o, 11, false);
        let (early, first) = (x.joining(m.room(), &i, 12), x.joining(m.room(), &i, 13));
        assert!(act(&mut m, &o, 14, first.clone()));
        assert!(act(&mut m, &x, 20, Act::Leave));
        assert!(!act(&mut m, &a, 30, first.clone()), "it was used");
        assert!(!act(&mut m, &a, 30, early), "it was made before they left");
        let again = x.joining(m.room(), &i, 31);
        assert!(act(&mut m, &a, 31, again.clone()));
        assert!(act(&mut m, &o, 40, Act::Remove { who: vec![x.id()], last: vec![], since: None }));
        let j = invite(&mut m, &o, 41, false);
        assert!(!act(&mut m, &a, 42, first) && !act(&mut m, &a, 42, again));
        assert!(m.list().waiting.is_empty());
        let c = x.joining(m.room(), &j, 15);
        assert!(act(&mut m, &o, 43, c), "the clocks of others don't matter");
        assert!(m.list().waiting.contains_key(&x.id()));
    }

    /// Makes a change as a version would that allows more than this one.
    fn force(m: &mut Members, by: &Pal, now: i64, act: Act) {
        let c = by.make(m, now, act);
        assert_eq!(m.take(c, true), Ok(true));
        m.settle();
    }

    fn mix<T>(list: &mut [T]) {
        for i in (1..list.len()).rev() {
            list.swap(i, u32::from_le_bytes(random()) as usize % (i + 1));
        }
    }

    /// What this version refuses doesn't take along what others did afterwards.
    #[test]
    fn a_refused_change_does_not_hide_the_ones_after_it() {
        let (o, a, x, y, bot, new) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &x, 12);
        bring(&mut m, &o, &y, 14);
        assert!(act(&mut m, &y, 16, Act::Leave));
        let short = m.clone();
        // Another version let a bot and a new identity in like this, and they did something themselves.
        force(&mut m, &x, 20, bot.belongs_to(&a));
        force(&mut m, &bot, 21, Act::Formats(vec![1]));
        let sig = y.master.recovery().sign(Use::Reset, &resetting(&y.id(), &new.id()));
        force(&mut m, &new, 22, new.takes_over(Reset { old: y.id(), new: new.person.clone(), sig }));
        force(&mut m, &new, 23, Act::Formats(vec![1]));
        assert!(act(&mut m, &o, 30, Act::Set(Setting::Name("later".into()))));
        assert!(act(&mut m, &o, 31, Act::Remove { who: vec![a.id()], last: vec![], since: None }));
        // Nothing that counts comes after this one.
        let kept = m.heads();
        force(&mut m, &bot, 40, Act::Formats(vec![1]));

        // The last one goes nowhere. The others may come in any order, and in pieces.
        assert_eq!(m.missing(&[]).len(), m.len() - 1);
        for round in 0..20 {
            let mut n = Members::default();
            for mut piece in m.pieces(&[], 1 + round) {
                mix(&mut piece);
                assert_eq!(n.add_all(piece.clone()).len(), piece.len());
            }
            assert_eq!(n.heads(), kept);
            assert_eq!(n.len(), m.len() - 1);
            assert_eq!(n.list().settings.name, "later");
            assert_eq!(n.list().members.keys().collect::<BTreeSet<_>>(), BTreeSet::from([&o.id(), &x.id()]));
            assert_eq!(n.list().events, m.list().events);
        }

        // Someone who had lost the rest went on without it.
        let mut cut = short;
        assert!(act(&mut cut, &o, 50, Act::Set(Setting::Rate(64))));
        cut.add_all(m.missing(&cut.heads()));
        m.add_all(cut.missing(&m.heads()));
        assert_eq!((cut.list().settings.rate, cut.list().settings.name.as_str()), (64, "later"));
        assert_eq!(cut.list().fingerprint(), m.list().fingerprint());
        assert!(cut.list().role(&a.id()).is_none(), "they were removed after that");
    }

    /// Whatever people do, and whatever older versions let them do, everyone ends up with the same changes and the same
    /// list. It makes no difference in which order the changes come, and in how many pieces.
    #[test]
    fn everyone_ends_up_with_the_same() {
        let r = |n: usize| u32::from_le_bytes(random()) as usize % n;
        let rounds = std::env::var("WARBLE_RUNS").map_or(3, |n| n.parse().expect("a number"));
        for _ in 0..rounds {
            // An owner, an admin, three members, a bot, and two who may come in.
            let pals: Vec<Pal> = (0..8).map(|_| Pal::new()).collect();
            let mut m = room(&pals[0]);
            for (i, p) in pals.iter().enumerate().take(5).skip(1) {
                bring(&mut m, &pals[0], p, 10 * i as i64);
            }
            assert!(act(&mut m, &pals[0], 60, Act::Role { who: pals[1].id(), role: Role::Admin }));
            assert!(act(&mut m, &pals[0], 61, Act::Set(Setting::Approve(r(2) == 0))));
            let invites = [invite(&mut m, &pals[1], 62, false), invite(&mut m, &pals[2], 63, false)];
            let mut copies = [m.clone(), m.clone(), m.clone()];
            for now in 100..140 {
                let (copy, by, who, new) = (r(3), &pals[r(8)], pals[1 + r(4)].id(), &pals[6 + r(2)]);
                let what = match r(12) {
                    0 => Act::Set(Setting::Name(format!("{now}"))),
                    1 => Act::Remove { who: vec![who], last: vec![], since: None },
                    2 => Act::Role { who, role: if r(2) == 0 { Role::Admin } else { Role::Member } },
                    3 => Act::Leave,
                    4 => pals[5].belongs_to(&pals[1 + r(4)]),
                    5 => pals[5].belongs_to(by),
                    6 | 7 => new.joining(m.room(), &invites[r(2)], now),
                    8 => Act::Device(Box::new(new.card.clone())),
                    _ => Act::Formats(vec![1]),
                };
                let c = by.make(&copies[copy], now, what);
                if r(2) == 0 {
                    let _ = copies[copy].take(c, true);
                    copies[copy].settle();
                } else {
                    copies[copy].add_all(vec![c]);
                }
                if r(4) == 0 {
                    let from = copies[r(3)].clone();
                    for mut piece in from.pieces(&copies[copy].heads(), 1 + r(5)) {
                        mix(&mut piece);
                        copies[copy].add_all(piece);
                    }
                }
            }
            let mut all: Vec<_> = copies.iter().flat_map(|c| c.changes.values()).map(|e| e.signed.clone()).collect();
            let mut ends = vec![];
            for way in 0..6 {
                let mut n = Members::default();
                if way < 3 {
                    mix(&mut all);
                    n.add_all(all.clone());
                }
                for round in 0..6 {
                    let before = n.len();
                    for from in &copies {
                        for mut piece in from.pieces(&n.heads(), 1 + r(7)) {
                            mix(&mut piece);
                            n.add_all(piece);
                        }
                    }
                    assert!(way >= 3 || n.len() == before, "everything was there at once");
                    assert!(round < 5 || n.len() == before, "it never ends");
                }
                ends.push((n.heads(), n.len(), n.list().fingerprint(), n.list().events.clone(), n.list().vain));
            }
            for e in &ends[1..] {
                assert_eq!(*e, ends[0]);
            }
        }
    }

    /// Someone who leaves right after a refused change is gone for everyone.
    #[test]
    fn leaving_after_a_refused_change_counts() {
        let (o, a, bot) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        force(&mut m, &a, 20, bot.belongs_to(&o));
        assert!(act(&mut m, &a, 30, Act::Leave));
        let mut n = Members::default();
        n.add_all(m.missing(&[]));
        assert_eq!(n.list().members.keys().collect::<Vec<_>>(), [&o.id()]);
        assert_eq!(n.heads(), m.heads());
    }

    /// Many loose ends don't keep a member from doing something, and what matters is tied in first.
    #[test]
    fn many_loose_ends_stop_nobody() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &x, 12);
        let earlier = m.clone();
        let junk = |n| -> Vec<_> { (0..n).map(|i| x.make(&earlier, 15 + i, Act::Formats(vec![1]))).collect() };
        assert!(act(&mut m, &o, 20, Act::Remove { who: vec![x.id()], last: vec![], since: None }));
        let removal = m.heads()[0];
        assert!(m.may_bring(&a.dev(), &junk(200)));
        assert!(!m.may_bring(&x.dev(), &junk(VAIN as i64 + 1)));
        assert!(m.may_bring(&x.dev(), &junk(VAIN as i64)));
        // It may still come through someone else.
        assert_eq!(m.add_all(junk(200)).len(), 200);
        assert_eq!(m.heads().len(), 201);
        assert!(!m.may_bring(&x.dev(), &junk(1)));
        let c = o.make(&m, 300, Act::Set(Setting::Name("still here".into())));
        assert_eq!(c.change.after.len(), HEADS);
        assert_eq!(c.change.after[0], removal);
        assert_eq!(m.add_all(vec![c]).len(), 1);
        assert_eq!((m.heads().len(), m.list().settings.name.as_str()), (201 - HEADS + 1, "still here"));

        // Whoever was let back in elsewhere may be the first to tell.
        let mut there = m.clone();
        let i = invite(&mut there, &o, 400, false);
        assert!(act(&mut there, &o, 401, x.joining(m.room(), &i, 401)));
        let waits = there.clone();
        assert!(act(&mut there, &o, 402, Act::LetIn { who: x.id(), yes: true }));
        there.add_all((0..100).map(|i| x.make(&there, 410 + i, Act::Formats(vec![1]))).collect());
        assert!(m.may_bring(&x.dev(), &there.missing(&m.heads())));
        // So may someone who only waits, with what others did.
        assert!(m.may_bring(&x.dev(), &waits.missing(&m.heads())));
    }

    /// Whoever was removed can't fill the list, also not with something that would count by itself.
    #[test]
    fn nobody_who_was_removed_fills_the_list() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &x, 12);
        assert!(act(&mut m, &o, 20, Act::Remove { who: vec![x.id()], last: vec![], since: None }));
        let mut theirs = m.clone();
        for i in 0..30 {
            force(&mut theirs, &x, 30 + i, Act::Set(Setting::Name(format!("{i}"))));
        }
        let mut card = a.card.what.clone();
        card.version = 1;
        let card = Signed::new(&Key::from_seed(&a.master.identity()), Use::Device, card);
        force(&mut theirs, &x, 70, Act::Device(Box::new(card)));
        assert_eq!(theirs.list().members[&a.id()].devices[&a.dev()].version, 0);
        assert!(theirs.missing(&m.heads()).is_empty(), "nobody passes it on");
        let all = theirs.changes.iter().filter(|(h, _)| !m.has(h));
        let junk: Vec<_> = all.map(|(_, e)| e.signed.clone()).collect();
        assert_eq!(junk.len(), 31);
        assert_eq!(m.add_all(junk).len(), 0);
        assert_eq!(m.list().members[&a.id()].devices[&a.dev()].version, 0);
    }

    /// Whoever was removed doesn't let in another device of a member, whether they know that they are out or not. The
    /// device can still speak for itself.
    #[test]
    fn whoever_is_out_lets_no_device_in() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &x, 12);
        let phone = Pal::device(&a.master, &a.person);
        let add = || Act::Device(Box::new(phone.card.clone()));
        let mut before = m.clone();
        assert!(act(&mut m, &o, 20, Act::Remove { who: vec![x.id()], last: vec![], since: None }));
        assert!(!m.would_count(&x.dev(), &add(), 30));
        assert!(!act(&mut m, &x, 30, add()));
        assert!(act(&mut before, &x, 31, add()));
        merge(&mut m, &mut before);
        assert!(m.list().device(&phone.dev()).is_none());
        assert!(m.would_count(&phone.dev(), &add(), 40));
        assert!(act(&mut m, &phone, 40, add()));
        assert!(m.list().device(&phone.dev()).is_some());
    }

    /// A member could still put some there, but only as many as fit into a message.
    #[test]
    fn refused_changes_have_a_limit() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        for (junk, taken) in [(IDLE, IDLE + 1), (IDLE + 1, 0)] {
            let mut theirs = m.clone();
            for i in 0..junk {
                force(&mut theirs, &a, 30 + i as i64, Act::Set(Setting::Rate(64)));
            }
            force(&mut theirs, &a, 200, Act::Formats(vec![1]));
            assert_eq!(theirs.pieces(&m.heads(), 1).first().map_or(0, Vec::len), taken);
            assert_eq!(m.clone().add_all(theirs.missing(&[])).len(), taken);
        }
    }

    /// Something that did nothing where it was made does nothing later either.
    #[test]
    fn a_refused_change_never_counts() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let mut theirs = m.clone();
        force(&mut theirs, &a, 30, Act::Set(Setting::Name("mine".into())));
        assert!(act(&mut theirs, &a, 31, Act::Formats(vec![1])));
        assert!(act(&mut m, &o, 40, Act::Role { who: a.id(), role: Role::Admin }));
        merge(&mut m, &mut theirs);
        assert_eq!((m.list().role(&a.id()), m.list().settings.name.as_str()), (Some(Role::Admin), ""));
        assert!(m.list().formats.contains_key(&a.dev()));
    }

    /// Someone may join as who they are now before the room hears that they were someone else.
    #[test]
    fn a_reset_can_come_after_the_new_identity() {
        let (o, a, new) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &new, 20);
        let sig = a.master.recovery().sign(Use::Reset, &resetting(&a.id(), &new.id()));
        let turn = new.takes_over(Reset { old: a.id(), new: new.person.clone(), sig });
        assert!(act(&mut m, &o, 30, turn), "anyone may pass it on");
        assert_eq!(m.list().members.len(), 2);
        assert_eq!(m.list().members[&new.id()].devices.len(), 1);
        assert!(!act(&mut m, &a, 40, Act::Set(Setting::Name("mine".into()))));
        assert!(m.reset_of(&a.id()).is_some());
    }

    #[test]
    fn a_reset_moves_the_owner_over() {
        let (o, a, new) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let sig = o.master.recovery().sign(Use::Reset, &resetting(&o.id(), &new.id()));
        let reset = Reset { old: o.id(), new: new.person.clone(), sig };
        // The thief holds the old device and can't stop it.
        let c = new.make(&m, 20, new.takes_over(reset));
        assert_eq!(m.add_all(vec![c]).len(), 1);
        assert_eq!(m.list().role(&new.id()), Some(Role::Owner));
        assert_eq!(m.list().role(&o.id()), None);
        assert!(!act(&mut m, &o, 30, Act::Set(Setting::Name("mine".into()))));
        assert!(act(&mut m, &new, 30, Act::Set(Setting::Name("still mine".into()))));
    }

    #[test]
    fn devices_come_and_go() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let phone = Pal::device(&a.master, &a.person);
        // The new device brings its own card.
        let c = phone.make(&m, 20, Act::Device(Box::new(phone.card.clone())));
        assert_eq!(m.add_all(vec![c]).len(), 1);
        assert_eq!(m.list().members[&a.id()].devices.len(), 2);
        let mut forged = phone.card.clone();
        forged.what.person = o.id();
        let c = phone.make(&m, 21, Act::Device(Box::new(forged)));
        assert_eq!(m.add(c), Err(Bad::Forged));

        let off = |d: &Pal, moved| {
            let gone = DeviceGone::of(&d.card.what, if moved { -30 } else { 30 });
            Act::DeviceGone { card: Signed::new(&Key::from_seed(&a.master.identity()), Use::Gone, gone), last: None }
        };
        assert!(act(&mut m, &phone, 30, off(&a, false)));
        assert!(!act(&mut m, &a, 40, Act::Leave), "the removed device has no say");
        assert!(!act(&mut m, &a, 40, Act::Device(Box::new(a.card.clone()))), "nor can it come back by itself");
        let mut newer = a.card.what.clone();
        newer.made = 50;
        let newer = Signed::new(&Key::from_seed(&a.master.identity()), Use::Device, newer);
        assert!(!act(&mut m, &phone, 51, Act::Device(Box::new(newer))), "nor with a newer card");
        assert_eq!(m.list().members[&a.id()].devices.len(), 1);

        // One that never was here can be kept out, too, and at the same time as it comes in by itself.
        let old = Pal::device(&a.master, &a.person);
        let mut n = m.clone();
        let c = old.make(&n, 60, Act::Device(Box::new(old.card.clone())));
        assert_eq!(n.add_all(vec![c]).len(), 1);
        assert!(act(&mut m, &phone, 61, off(&old, true)));
        assert!(act(&mut m, &phone, 62, off(&old, false)), "being removed counts more than having moved on");
        assert!(!act(&mut m, &phone, 63, off(&old, true)) && !act(&mut m, &phone, 63, off(&old, false)));
        assert_eq!(m.list().events.len(), 4, "nobody needs to know");
        let c = old.make(&m, 64, Act::Device(Box::new(old.card.clone())));
        assert!(m.add_all(vec![c]).is_empty() || m.list().device(&old.dev()).is_none());
        merge(&mut m, &mut n);
        for l in [m.list(), n.list()] {
            assert_eq!(l.members[&a.id()].devices.len(), 1);
            assert!(l.off.contains_key(&old.dev()) && l.off.contains_key(&a.dev()));
        }
    }

    #[test]
    fn two_devices_take_each_other_off() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let (phone, old) = (Pal::device(&a.master, &a.person), Pal::device(&a.master, &a.person));
        for d in [&phone, &old] {
            assert!(act(&mut m, d, 20, Act::Device(Box::new(d.card.clone()))));
        }
        let off = |d: &Pal, made| {
            let gone = DeviceGone::of(&d.card.what, made);
            Act::DeviceGone { card: Signed::new(&Key::from_seed(&a.master.identity()), Use::Gone, gone), last: None }
        };
        let here = |m: &Members, d: &Pal| m.list().device(&d.dev()).is_some();

        // The later one doesn't count, whoever passes it on, and whichever is heard of first.
        let (mut pc, mut other) = (m.clone(), m.clone());
        let first = a.make(&pc, 30, off(&phone, 30));
        let second = phone.make(&other, 40, off(&a, 40));
        pc.add_all(vec![first.clone()]);
        other.add_all(vec![second.clone()]);
        assert!(here(&pc, &a) && !here(&pc, &phone) && !here(&other, &a) && here(&other, &phone));
        let passed = old.make(&m, 45, off(&a, 40));
        assert!(m.clone().add(passed.clone()).unwrap());
        let orders = [[&first, &second, &passed], [&second, &passed, &first], [&second, &first, &passed]];
        for l in orders {
            let mut n = m.clone();
            n.add_all(l.into_iter().cloned().collect());
            assert!(here(&n, &a) && !here(&n, &phone) && here(&n, &old));
            assert!(!act(&mut n, &phone, 50, Act::Leave) && act(&mut n, &a, 50, Act::Leave));
        }

        // Where only the one that passed it on is known, nobody can tell.
        let mut n = m.clone();
        let passed = old.make(&n, 45, off(&a, 40));
        n.add_all(vec![first.clone(), passed]);
        let Act::DeviceGone { card, .. } = off(&a, 40) else { unreachable!() };
        assert!(!here(&n, &a) && n.brought(&card.what) == [(old.dev(), false)]);
        n.add_all(vec![second]);
        assert!(here(&n, &a) && n.brought(&card.what).contains(&(phone.dev(), true)));
        assert!(m.brought(&card.what).is_empty());

        // Each takes the next one off. The first and the last of these count.
        let mut n = m.clone();
        let all = [a.make(&m, 30, off(&phone, 30)), phone.make(&m, 40, off(&old, 40)), old.make(&m, 50, off(&a, 50))];
        n.add_all(all.to_vec());
        assert!(!here(&n, &a) && !here(&n, &phone) && here(&n, &old));

        // Whoever knew of a removal when they made theirs leaves it as it is, also with a clock that is behind.
        let mut n = m.clone();
        assert!(act(&mut n, &phone, 40, off(&old, 40)));
        let late = a.make(&n, 30, off(&phone, 30));
        n.add_all(vec![late]);
        assert!(here(&n, &a) && !here(&n, &phone) && !here(&n, &old));
    }

    #[test]
    fn nobody_else_decides_which_device_stays() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &x, 11);
        let phone = Pal::device(&a.master, &a.person);
        assert!(act(&mut m, &a, 20, Act::Device(Box::new(phone.card.clone()))));
        let off = |d: &Pal, made| {
            let gone = DeviceGone::of(&d.card.what, made);
            Act::DeviceGone { card: Signed::new(&Key::from_seed(&a.master.identity()), Use::Gone, gone), last: None }
        };
        let here = |m: &Members, d: &Pal| m.list().device(&d.dev()).is_some();
        let first = a.make(&m, 30, off(&phone, 30));
        let second = phone.make(&m, 40, off(&a, 40));
        // Someone else knows the second one only, and passes the first card on, dated like the card.
        let mut theirs = m.clone();
        theirs.add(second.clone()).unwrap();
        let passed = x.make(&theirs, 30, off(&phone, 30));
        for i in 0..30 {
            let mut n = Members::default();
            n.add_all(m.changes.values().map(|e| e.signed.clone()).collect());
            let mut l = vec![first.clone(), second.clone(), passed.clone()];
            l.rotate_left(i % 3);
            n.add_all(l);
            assert!(here(&n, &a) && !here(&n, &phone));
        }
    }

    /// The removal that came too late is passed on by someone who knows of both. That is the last change, and nothing comes
    /// beside it.
    #[test]
    fn a_removal_that_came_too_late_is_passed_on() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let phone = Pal::device(&a.master, &a.person);
        assert!(act(&mut m, &a, 20, Act::Device(Box::new(phone.card.clone()))));
        let off = |d: &Pal, made| {
            let gone = DeviceGone::of(&d.card.what, made);
            Act::DeviceGone { card: Signed::new(&Key::from_seed(&a.master.identity()), Use::Gone, gone), last: None }
        };
        let (first, second) = (a.make(&m, 30, off(&phone, 30)), phone.make(&m, 40, off(&a, 40)));
        m.add_all(vec![first, second]);
        let passed = o.make(&m, 50, off(&a, 40));
        m.add_all(vec![passed]);
        let here = |l: &List, d: &Pal| l.device(&d.dev()).is_some();
        assert!(here(m.list(), &a) && !here(m.list(), &phone));
        assert_eq!(m.list().fingerprint(), m.list_at(&m.heads()).fingerprint());
    }

    /// What is written here can be in anyone's database, and has to stay readable forever. If this test fails, a room of
    /// theirs would lose its members or not open any more. Leave the old form as it is, and add a new kind at the end.
    #[test]
    fn what_is_stored_keeps_its_form() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        let h = Hash([7; 48]);
        let key = Key::from_seed(&a.master.identity());
        let i = invite(&mut m, &o, 10, false);
        let sig = o.master.recovery().sign(Use::Reset, b"x");
        let last = Last { device: h, place: 1, hash: h };
        let file = FileRef { id: [1; 32], key: [2; 32], size: 3, name: "a".into(), kind: FileKind::default() };
        let gone = DeviceGone { person: h, key: h, made: 5 };
        let bot = Box::new(Signed::new(&key, Use::Bot, BotCard { owner: h, bot: h, made: 5 }));
        let card = InviteCard { key: vec![1; 32], answer: vec![1; 32], until: 5, history: true, once: true };
        let (person, device) = (Box::new(a.person.clone()), Box::new(a.card.clone()));
        let reset = Box::new(Reset { old: h, new: a.person.clone(), sig: sig.clone() });
        let all = [
            Act::Make { kind: Kind::Direct(Box::new(a.person.clone())), by: a.person.clone(), device: a.card.clone() },
            a.joining(m.room(), &i, 5),
            Act::LetIn { who: h, yes: true },
            Act::Device(device.clone()),
            Act::DeviceGone { card: Signed::new(&key, Use::Gone, gone), last: Some(last.clone()) },
            Act::Remove { who: vec![h], last: vec![last], since: Some(5) },
            Act::Leave,
            Act::Role { who: h, role: Role::Admin },
            Act::HandOver { to: h, sig: Box::new(sig) },
            Act::TakeOver { offer: h, yes: true },
            Act::Set(Setting::Icon(Icon::File(file.clone()))),
            Act::Invite(card),
            Act::TurnOff(h),
            Act::Unlock { who: h, from: 5 },
            Act::Emoji { name: "a".into(), file },
            Act::NoEmoji("a".into()),
            Act::Formats(vec![1]),
            Act::Format(1),
            Act::TakeBack { who: h, device: h, made: 5, sig: key.sign(Use::Join, b"x") },
            Act::Reset { reset, device: device.clone(), yes: Box::new(key.sign(Use::Reset, b"x")) },
            Act::Bot { person, card: bot, device, yes: Box::new(key.sign(Use::Machine, b"x")) },
        ];
        let form: Vec<usize> = all.iter().map(|a| pack(a).len()).collect();
        let want =
            [18467, 22422, 51, 7568, 4926, 153, 1, 51, 34571, 51, 73, 70, 50, 51, 73, 3, 3, 2, 4826, 52313, 22568];
        assert_eq!(form, want);
        assert!(all.iter().enumerate().all(|(i, a)| usize::from(pack(a)[0]) == i), "new kinds go to the end");
        let change = Change {
            room: h,
            by: h,
            after: vec![h],
            epoch: h,
            time: 5,
            ahead: 3,
            past: vec![Last { device: h, place: 5, hash: h }],
            salt: [1; 16],
            act: Act::Leave,
        };
        assert_eq!(pack(&SignedChange::new(&key, change)).len(), 5043);
    }

    #[test]
    fn a_room_moves_on_once_everyone_can() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &b, 20);
        assert!(m.list().speaks(&a.dev(), 1) && !m.list().speaks(&a.dev(), 2));
        assert!(act(&mut m, &o, 30, Act::Formats(vec![1, 2])));
        assert!(act(&mut m, &a, 31, Act::Formats(vec![1, 2])));
        assert!(!act(&mut m, &a, 32, Act::Format(2)), "B would be left behind");
        assert!(!act(&mut m, &o, 33, Act::Format(1)), "it has that one already");
        let (mut n, mut k) = (m.clone(), m.clone());
        assert!(act(&mut k, &b, 40, Act::Formats(vec![1, 2, 3])));
        assert!(act(&mut k, &a, 41, Act::Format(2)));
        assert_eq!(k.list().format, 2);
        assert!(k.list().has_moved(), "this version only speaks the first");
        assert!(!act(&mut k, &o, 42, Act::Format(1)), "there is no way back");
        // The owner doesn't have to wait, and of two moves at once the lists agree on one.
        assert!(act(&mut n, &o, 50, Act::Format(2)));
        merge(&mut n, &mut k);
        assert_eq!((n.list().format, k.list().format), (2, 2));
        assert!(act(&mut m, &o, 60, Act::Set(Setting::Name("still the first".into()))));
        assert!(!m.list().has_moved());
    }

    #[test]
    fn either_side_moves_a_direct_message() {
        let (a, b, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = Members::default();
        let kind = Kind::Direct(Box::new(b.person.clone()));
        m.add_all(vec![Members::start(&a.key, kind, a.person.clone(), a.card.clone(), 0)]);
        assert!(act(&mut m, &b, 10, Act::Device(Box::new(b.card.clone()))));
        assert!(!act(&mut m, &x, 15, Act::Format(2)));
        assert!(act(&mut m, &b, 20, Act::Format(2)));
        assert!(m.list().has_moved());
    }

    #[test]
    fn bots_follow_their_owner_and_run_nothing() {
        let (o, a, bot) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let add = bot.belongs_to(&a);
        assert!(!m.would_count(&o.dev(), &add, 20), "only its owner adds it");
        assert!(act(&mut m, &a, 20, add.clone()));
        act(&mut m, &o, 25, Act::Role { who: a.id(), role: Role::Admin });
        for w in [
            Act::Set(Setting::Name("x".into())),
            Act::Remove { who: vec![a.id()], last: vec![], since: None },
            Act::Unlock { who: a.id(), from: 0 },
            Act::Invite(InviteCard { key: vec![], answer: vec![], until: 99, history: false, once: false }),
        ] {
            assert!(!act(&mut m, &bot, 30, w));
        }
        assert!(!act(&mut m, &o, 35, Act::Role { who: bot.id(), role: Role::Admin }));
        act(&mut m, &o, 36, Act::Role { who: a.id(), role: Role::Member });
        assert!(act(&mut m, &o, 40, Act::Remove { who: vec![bot.id()], last: vec![], since: None }));
        assert!(!act(&mut m, &a, 50, add.clone()), "an admin took it out, so an admin lets it back in");
        assert!(act(&mut m, &a, 60, Act::Leave));
        assert_eq!(m.list().members.len(), 1);
        // One that had to go because its owner did comes back with them.
        bring(&mut m, &o, &a, 70);
        act(&mut m, &o, 75, Act::Role { who: a.id(), role: Role::Admin });
        assert!(act(&mut m, &a, 80, add.clone()));
        act(&mut m, &o, 85, Act::Role { who: a.id(), role: Role::Member });
        assert!(act(&mut m, &o, 90, Act::Remove { who: vec![a.id()], last: vec![], since: None }));
        assert_eq!(m.list().members.len(), 1);
        let i = invite(&mut m, &o, 100, false);
        let r = m.room();
        act(&mut m, &o, 100, a.joining(r, &i, 100));
        assert!(act(&mut m, &o, 105, Act::LetIn { who: a.id(), yes: true }));
        assert!(act(&mut m, &a, 110, add));
    }

    #[test]
    fn invites_run_out() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        let (r, i) = (m.room(), invite(&mut m, &o, 0, true));
        assert!(act(&mut m, &o, 500, a.joining(r, &i, 500)));
        assert_eq!(m.list().members[&a.id()].from.ms, 0, "it brought history");
        assert!(!act(&mut m, &o, 600, b.joining(r, &i, 600)), "a link with history works once");
        let i = invite(&mut m, &o, 700, false);
        act(&mut m, &o, 700, Act::Set(Setting::Limit(2)));
        assert!(!act(&mut m, &o, 710, b.joining(r, &i, 710)), "the room is full");
        act(&mut m, &o, 720, Act::Set(Setting::Limit(0)));
        let mut j = b.joining(m.room(), &i, 730);
        if let Act::Join(j) = &mut j {
            j.made = 731;
        }
        let c = o.make(&m, 730, j);
        assert_eq!(m.add(c), Err(Bad::Forged), "nobody joins without having said so");
        act(&mut m, &a, 740, Act::TurnOff(i.0));
        assert!(m.list().invites[&i.0].off.is_none(), "not A's to turn off");
        act(&mut m, &o, 750, Act::TurnOff(i.0));
        assert!(!act(&mut m, &o, 760, b.joining(r, &i, 760)));
        let i = invite(&mut m, &o, 800, false);
        assert!(!act(&mut m, &o, 5000, b.joining(r, &i, 5000)), "too late");
    }
}
