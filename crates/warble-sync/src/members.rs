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
//! 3. What someone lost is lost, whenever they say they did something. This is worked out before anything else, starting
//!    with the owner. What a removed person, a device that was taken off or an identity that was given up did without
//!    knowing of it is dropped, and whoever they let in meanwhile waits for the owner or an admin. After a demotion, what
//!    they did without knowing of it counts as a member's, and after handing the room over, as an admin's.
//! 4. Where two devices of a person took each other off without knowing of it, only the earlier removal counts.
//! 5. An invite that was turned off, or a stricter setting, holds for those who didn't know of it, too.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use warble_crypto::hybrid::{Key, Public, Signature, Use, check_single};
use warble_crypto::identity::{Person, RecoveryPublic, RecoverySignature};
use warble_crypto::{Hash, bytes, pack, random};

use crate::cards::{BotCard, DeviceCard, DeviceGone, Signed, check_device};
use crate::log::{FileRef, ahead, said};

/// How many devices a person can have in a room.
pub const DEVICES: usize = 10;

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
    /// Whatever a later version adds. This is the last kind: with any other, nobody with an older version could read the
    /// name that goes with it, nor any list of names that it is in. They show the letter.
    Later {
        kind: u16,
        what: Vec<u8>,
    },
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
    /// Whatever a later version adds. This one is the last kind there will ever be, because nobody can read one that they
    /// don't know, nor follow what builds on it. A version that doesn't know the `kind` of a later one still checks who made
    /// it, keeps it, passes it on, and follows what comes after it.
    ///
    /// What a later version has to say in addition about one of the kinds above goes into one of these, too. The same device
    /// makes it right before that change, which names it in `after`. So nobody has the change without it, and older
    /// versions take the change as they know it. Nothing that is refused here is ever allowed later, such as a longer name.
    ///
    /// Every member may make one, and it always counts as a change that was allowed, also for versions that know it and
    /// find that it does nothing. Otherwise, they would keep other changes than those that don't know it. One that has a
    /// say in who is in the room, or in what anyone may do, needs a new room format, see [`FORMATS`]. Until the room has
    /// moved there, it does nothing.
    Later {
        kind: u16,
        what: Vec<u8>,
    },
}

/// The most that a [later](Act::Later) change may say.
const LATER: usize = 64 << 10;
/// The most that all later changes of one person may say together, as far as the next one of them knows of those. All
/// versions work it out in the same way, so nobody lacks a change that others have, and none may ever change it.
const LATER_ALL: usize = 2 << 20;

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

/// Changes as they are sent. They are read up to the first one that this version can't read. There is none as long as every
/// later version only adds to [`Act::Later`], so this is for the case that one did something else after all. It only goes at
/// the end of a message, as nobody can tell where the rest of it goes on.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub list: Vec<SignedChange>,
    /// Some more came that this version can't read.
    pub cut: bool,
}

impl From<Vec<SignedChange>> for Changes {
    fn from(list: Vec<SignedChange>) -> Self {
        Self { list, cut: false }
    }
}

impl Serialize for Changes {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.list.serialize(s)
    }
}

impl<'de> Deserialize<'de> for Changes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Known;
        impl<'de> Visitor<'de> for Known {
            type Value = Changes;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list of changes")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut all: A) -> std::result::Result<Changes, A::Error> {
                let mut out = Changes::default();
                loop {
                    match all.next_element() {
                        Ok(Some(c)) => out.list.push(c),
                        Ok(None) => return Ok(out),
                        Err(_) => return Ok(Changes { cut: true, ..out }),
                    }
                }
            }
        }
        d.deserialize_seq(Known)
    }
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
    /// Who had each device when the list was finished, to find them without going through everyone. It may be out of date
    /// while the list goes on from there, so it only says where to look first.
    homes: Arc<BTreeMap<Hash, Hash>>,
}

impl List {
    /// Notes who has which device.
    fn finished(mut self) -> Arc<Self> {
        self.homes = Arc::new(self.members.iter().flat_map(|(p, m)| m.devices.keys().map(|d| (*d, *p))).collect());
        Arc::new(self)
    }

    /// The member who has a device.
    fn with_device(&self, device: &Hash) -> Option<(&Hash, &Member)> {
        let has = |(_, m): &(&Hash, &Member)| m.devices.contains_key(device);
        let home = self.homes.get(device).and_then(|p| self.members.get_key_value(p)).filter(has);
        debug_assert!(home.is_none() || home == self.members.iter().find(has), "a device belongs to one person");
        home.or_else(|| self.members.iter().find(has))
    }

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
        self.with_device(device).map(|(p, _)| p)
    }

    pub fn devices(&self) -> impl Iterator<Item = (&Hash, &DeviceCard)> {
        self.members.values().flat_map(|m| &m.devices)
    }

    pub fn device(&self, id: &Hash) -> Option<&DeviceCard> {
        self.with_device(id)?.1.devices.get(id)
    }

    /// The change that let whoever has this device in.
    pub fn came(&self, device: &Hash) -> Option<Hash> {
        self.with_device(device).map(|(_, m)| m.joined.change)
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

/// A device may have this many changes that nothing comes after yet.
const FORKS: usize = 16;

/// How many chains a change may say were already there. See [`Change::past`].
pub const PAST: usize = 200;

/// No chain gets longer than this, because a database can't count any further.
const LAST: u64 = i64::MAX as u64 - 1;

/// Someone who isn't on the list may bring this many changes that come to nothing.
const VAIN: usize = 64;
/// Checking the signatures of a change takes as long as going through so many.
const IN_VAIN: u64 = 25;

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
    /// How much the later changes of each device say.
    later: HashMap<Hash, usize>,
    list: Arc<List>,
    /// The list goes with the changes as they are now.
    settled: bool,
    /// Some changes crossed in a way that matters. Then another one can have a say in what that means.
    crossed: bool,
    /// The list as it was after some changes that were asked for last.
    base: Option<(Vec<Hash>, Arc<List>)>,
    /// Whom someone let in, and when, while the room decided otherwise, once that was asked for.
    vain: OnceLock<Vec<(Hash, i64, bool)>>,
    /// How many changes were gone through so far to work out lists.
    work: u64,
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
    /// Whom it removed where it was made, with their bots.
    out: Vec<Hash>,
    /// Whoever asked to join with it had to wait where it was made.
    waited: bool,
    /// The devices that it let in, as far as whoever made it knew.
    came: Vec<Hash>,
}

/// What people lost without knowing of it, and what that does to their changes.
#[derive(Clone, Debug, Default)]
struct Lost {
    /// These don't count. A request to join or an invite among them still leads to someone who waits.
    dropped: HashSet<Hash>,
    /// The changes that dropped an invite.
    why: HashMap<Hash, Vec<Hash>>,
    /// More of them, while those are still in use, and the changes that drop them.
    out: Vec<(Hash, Hash)>,
    /// These count as if their author had no more than this role.
    capped: HashMap<Hash, Role>,
    /// These go after everything that can go before them, so they can't undo what was there.
    late: HashSet<Hash>,
    /// Whom a removal by an admin leaves in, because they became an admin or the owner at the same time.
    spared: HashMap<Hash, HashSet<Hash>>,
    /// Whoever comes in with these has to wait, because the invite was turned off or newcomers had to be approved.
    waits: HashSet<Hash>,
    /// The requests to join that no change gets in the way of which someone could say was first.
    sure: HashSet<Hash>,
    /// These give no history, because that was turned off.
    closed: HashSet<Hash>,
    /// The changes that all of this relies on, and whether the owner made them. They have to count themselves.
    relied: HashMap<Hash, bool>,
    /// How often all changes were gone through to find this out.
    rounds: u64,
}

impl Lost {
    fn cap(&mut self, h: Hash, role: Role) {
        let now = self.capped.entry(h).or_insert(role);
        *now = role.min(*now);
        self.late.insert(h);
    }

    /// The role that someone has for a change of theirs.
    fn role(&self, h: &Hash, role: Role) -> Role {
        self.capped.get(h).map_or(role, |c| role.min(*c))
    }

    /// Drops what people did who gave up the right to it themselves.
    fn drop_given(&mut self, given: Given) {
        self.dropped.extend(given.dropped);
        self.late.extend(given.late);
        for (x, by) in given.why {
            self.why.entry(x).or_default().push(by);
        }
    }

    fn drop_out(&mut self) {
        for (x, by) in std::mem::take(&mut self.out) {
            self.dropped.insert(x);
            self.why.entry(x).or_default().push(by);
        }
    }

    /// Whether any changes crossed in a way that matters.
    fn any(&self) -> bool {
        !(self.dropped.is_empty() && self.late.is_empty() && self.waits.is_empty() && self.closed.is_empty())
    }
}

/// Which changes knew of the ones that matter here.
struct Ties {
    /// The line of each change, and the column of each that matters.
    lines: HashMap<Hash, usize>,
    columns: HashMap<Hash, usize>,
    width: usize,
    /// One bit for each that matters: whether the change knew of it, and whether it knew of the change.
    knows: Vec<u64>,
    known: Vec<u64>,
}

impl Ties {
    /// From all changes, earliest first.
    fn new(all: &[(Hash, &Entry)], matters: impl Fn(&Act) -> bool) -> Self {
        let lines: HashMap<Hash, usize> = all.iter().enumerate().map(|(i, (h, _))| (*h, i)).collect();
        let marked = all.iter().filter(|(_, e)| !e.idle && matters(&e.signed.change.act));
        let columns: HashMap<Hash, usize> = marked.enumerate().map(|(i, (h, _))| (*h, i)).collect();
        let width = columns.len().div_ceil(64);
        let (mut knows, mut known) = (vec![0; all.len() * width], vec![0; all.len() * width]);
        let merge = |bits: &mut Vec<u64>, from: usize, to: usize, h: &Hash| {
            for w in 0..width {
                bits[to * width + w] |= bits[from * width + w];
            }
            if let Some(c) = columns.get(h) {
                bits[to * width + c / 64] |= 1 << (c % 64);
            }
        };
        for (i, (_, e)) in all.iter().enumerate() {
            for a in &e.signed.change.after {
                if let Some(p) = lines.get(a) {
                    merge(&mut knows, *p, i, a);
                }
            }
        }
        for (i, (h, e)) in all.iter().enumerate().rev() {
            for p in e.signed.change.after.iter().filter_map(|a| lines.get(a)) {
                merge(&mut known, i, *p, h);
            }
        }
        Self { lines, columns, width, knows, known }
    }

    fn bit(&self, bits: &[u64], x: &Hash, m: &Hash) -> bool {
        let (Some(l), Some(c)) = (self.lines.get(x), self.columns.get(m)) else { return false };
        bits[l * self.width + c / 64] >> (c % 64) & 1 == 1
    }

    /// Whether `x` knew of `m`, which is one that matters.
    fn knows(&self, x: &Hash, m: &Hash) -> bool {
        self.bit(&self.knows, x, m)
    }

    /// Whether `m`, which is one that matters, knew of `x`.
    fn known(&self, x: &Hash, m: &Hash) -> bool {
        self.bit(&self.known, x, m)
    }

    /// Whether neither knew of the other.
    fn apart(&self, x: &Hash, m: &Hash) -> bool {
        x != m && !self.knows(x, m) && !self.known(x, m)
    }
}

/// The time in which someone had a room.
struct Term {
    /// The owner, and who they became in a reset.
    who: HashSet<Hash>,
    /// The change with which they took the room. The first owner has none.
    since: Option<Hash>,
    /// The one with which someone else took it.
    until: Option<Hash>,
}

impl Term {
    fn has(&self, ties: &Ties, h: &Hash, by: &Hash) -> bool {
        self.who.contains(by)
            && self.since.is_none_or(|t| ties.knows(h, &t))
            && self.until.is_none_or(|t| ties.known(h, &t))
    }
}

/// Something that a person took from themselves.
struct Own {
    change: Hash,
    who: Hash,
    /// Set if it is only about this device.
    device: Option<Hash>,
    /// A reset goes before a device that is taken off, and that goes before leaving.
    kind: u8,
}

/// What people can't say any more, because they gave up the right to it themselves.
struct Given {
    dropped: HashSet<Hash>,
    /// The losses that leave something in place, and have to come after it.
    late: Vec<Hash>,
    /// Each change that is dropped, and the one that does it.
    why: Vec<(Hash, Hash)>,
}

/// An offer of the room that was taken.
struct Take<'a> {
    change: Hash,
    offer: &'a Hash,
    from: Hash,
    to: Hash,
}

/// What [`Members::lost`] works with.
struct Crossed<'a> {
    m: &'a Members,
    /// The changes that did something where they were made, earliest first.
    all: &'a [(Hash, &'a Entry)],
    ties: &'a Ties,
    theirs: &'a HashMap<Hash, Vec<Hash>>,
    own: Vec<Own>,
    /// The bots, and whose they are.
    bots: HashSet<(Hash, Hash)>,
    /// What the owner and the admins did, once that is known.
    heard: Vec<Hash>,
}

impl Crossed<'_> {
    fn act(&self, h: &Hash) -> &Act {
        &self.m.changes[h].signed.change.act
    }

    fn by(&self, h: &Hash) -> Option<Hash> {
        self.m.person_of(&self.m.changes[h].signed.change.by)
    }

    fn is_bot(&self, who: &Hash) -> bool {
        self.bots.iter().any(|(b, _)| b == who)
    }

    /// What this person did that neither knew of a change nor was known to it.
    fn of(&self, who: &Hash, h: &Hash) -> impl Iterator<Item = Hash> {
        self.theirs.get(who).into_iter().flatten().filter(|x| self.ties.apart(x, h)).copied()
    }

    /// Whether the owner or an admin knew that someone had come in, and didn't know of this change. Then they came first,
    /// and nobody can send them back to wait by saying that it was the other way round.
    fn heard_of(&self, x: &Hash, h: &Hash) -> bool {
        let Act::Join(j) = self.act(x) else { return false };
        let (by, who) = (self.by(x), j.person.id());
        let other = |a: &Hash| self.by(a).is_some_and(|p| Some(p) != by && p != who);
        self.heard.iter().any(|a| self.ties.knows(a, x) && !self.ties.knows(a, h) && a != h && other(a))
    }

    /// What doesn't count because its author took the right to it from themselves. Nobody can take back what someone with
    /// more say knew of when they took something from them.
    fn given_up(&self, lost: &Lost, above: &HashMap<Hash, Vec<Hash>>) -> Given {
        let (mut out, mut late, mut why) = (HashSet::new(), vec![], vec![]);
        for kind in 0..3 {
            let counted: Vec<&Own> = self
                .own
                .iter()
                .filter(|o| o.kind == kind && !lost.dropped.contains(&o.change) && !out.contains(&o.change))
                .collect();
            for o in &counted {
                // If it was said more than once, what any of them knew of counts.
                let same = counted.iter().filter(|s| s.who == o.who && s.device == o.device).map(|s| &s.change);
                let keep: Vec<&Hash> = above.get(&o.who).into_iter().flatten().chain(same).collect();
                for x in self.of(&o.who, &o.change) {
                    let x = &x;
                    let (c, own) = (&self.m.changes[x].signed.change, self.own.iter().any(|s| s.change == *x));
                    let may = match kind {
                        0 => !matches!(c.act, Act::Reset { .. }),
                        1 => Some(c.by) == o.device && !matches!(c.act, Act::DeviceGone { .. } | Act::Reset { .. }),
                        _ => !own && !matches!(c.act, Act::DeviceGone { .. }),
                    };
                    if !may {
                        continue;
                    }
                    // Where some of it stays, the loss comes after that.
                    if self.heard_of(x, &o.change) || keep.iter().any(|k| self.ties.known(x, k)) {
                        late.push(o.change);
                    } else {
                        out.insert(*x);
                        why.push((*x, o.change));
                    }
                }
            }
        }
        Given { dropped: out, late, why }
    }

    /// How many of their own changes someone knew of with this one.
    fn vouches(&self, o: &Own) -> usize {
        self.theirs.get(&o.who).into_iter().flatten().filter(|x| self.ties.known(x, &o.change)).count()
    }

    /// Who had the room when, and the changes with which it went from one to the next: each with who had it, and who took
    /// it. Those that don't count are dropped.
    fn terms(
        &self,
        lost: &mut Lost,
        above: &mut HashMap<Hash, Vec<Hash>>,
    ) -> (Vec<Term>, Vec<(Hash, HashSet<Hash>, Hash)>) {
        let first = self.all.iter().find_map(|(_, e)| match &e.signed.change.act {
            Act::Make { by, kind, .. } if !matches!(kind, Kind::Direct(_)) => Some(by.id()),
            _ => None,
        });
        let (mut terms, mut taken) = (vec![], vec![]);
        let Some(mut owner) = first else { return (terms, taken) };
        // If someone replaced an identity twice, or also left with it, nobody can tell which was first either.
        for (i, a) in self.own.iter().enumerate().filter(|(_, o)| o.kind != 1) {
            let twice =
                |(n, b): &(usize, &Own)| b.who == a.who && (b.kind == a.kind && *n > i || a.kind == 0 && b.kind == 2);
            for (_, b) in self.own.iter().enumerate().filter(twice) {
                if [a, b].iter().all(|o| !lost.dropped.contains(&o.change)) && self.ties.apart(&a.change, &b.change) {
                    let who = HashSet::from([a.who]);
                    let (x, y) = self.votes(&a.change, &b.change, &[&a.change, &b.change], &who, &[]);
                    // If that doesn't tell either, they can't use one to vouch for more than they said with the other.
                    let more = |o: &Own| (self.vouches(o), o.change);
                    let worse = if y > x || y == x && b.kind == a.kind && more(a) > more(b) { a } else { b };
                    lost.dropped.insert(worse.change);
                }
            }
        }
        let given_up = self.given_up(lost, above).dropped;
        // Whoever took the room and then gave it to someone else can't say any more that they never took it.
        let mut takes: Vec<Take> = vec![];
        for (h, e) in self.all.iter().rev().filter(|(h, _)| !lost.dropped.contains(h)) {
            if let Act::TakeOver { offer, yes: true } = &e.signed.change.act
                && let (Some(from), Some(to)) = (self.by(offer), self.by(h))
                && (!given_up.contains(h) || takes.iter().any(|t| t.from == to && self.ties.known(h, &t.change)))
            {
                takes.push(Take { change: *h, offer, from, to });
            }
        }
        let mut since = None;
        loop {
            let mut who = HashSet::from([owner]);
            loop {
                let more = self.own.iter().filter(|o| o.kind == 0 && who.contains(&o.who));
                let more: Vec<Hash> = more
                    .filter(|o| !lost.dropped.contains(&o.change))
                    .filter_map(|o| match self.act(&o.change) {
                        Act::Reset { reset, .. } => Some(reset.new.id()),
                        _ => None,
                    })
                    .filter(|n| !who.contains(n))
                    .collect();
                if more.is_empty() {
                    break;
                }
                who.extend(more);
            }
            let next = self.next_owner(&takes, &who, since, lost);
            let until = next.map(|t| t.change);
            terms.push(Term { who: who.clone(), since, until });
            let Some(t) = next else { return (terms, taken) };
            // What the former owner knew of then can't be taken back either.
            for p in &who {
                above.entry(*p).or_default().push(t.change);
            }
            let refused = self.all.iter().filter(|(h, e)| {
                matches!(&e.signed.change.act, Act::TakeOver { offer, yes: false } if offer == t.offer)
                    && self.ties.apart(h, &t.change)
            });
            lost.dropped.extend(refused.map(|(h, _)| *h));
            (since, owner) = (until, t.to);
            taken.push((t.change, who, t.to));
        }
    }

    /// Who took the room from someone. If they gave it to several, or took the offer back, nobody can tell which was
    /// first. So that counts on which more of the others built who were there already.
    fn next_owner<'t, 'b>(
        &self,
        takes: &'t [Take<'b>],
        who: &HashSet<Hash>,
        since: Option<Hash>,
        lost: &mut Lost,
    ) -> Option<&'t Take<'b>> {
        loop {
            let mut can: Vec<&Take> = takes
                .iter()
                .filter(|t| who.contains(&t.from) && !lost.dropped.contains(&t.change))
                .filter(|t| since.is_none_or(|s| self.ties.knows(&t.change, &s)))
                .collect();
            let all: Vec<Hash> = can.iter().map(|t| t.change).collect();
            can.retain(|t| !all.iter().any(|o| self.ties.knows(&t.change, o)));
            can.sort_by_key(|t| (t.to, t.change));

            let back = |t: &Take| {
                self.all.iter().any(|(h, e)| {
                    let cancels = match &e.signed.change.act {
                        Act::TakeOver { offer, yes: false } => offer == t.offer,
                        Act::HandOver { .. } => self.ties.knows(h, t.offer),
                        Act::Remove { .. } => e.out.contains(&t.to),
                        Act::Reset { reset, .. } => who.contains(&reset.old),
                        _ => false,
                    };
                    cancels && self.by(h).is_some_and(|p| who.contains(&p)) && self.ties.apart(h, &t.change) && {
                        let (with, against) = self.votes(&t.change, h, &[t.offer], who, &[t.to]);
                        against > with
                    }
                })
            };
            let taken_back = can.iter().find(|t| back(t));
            if let Some(t) = taken_back {
                lost.dropped.insert(t.change);
                continue;
            }
            let best = can.iter().copied().reduce(|a, b| {
                let (x, y) = self.votes(&a.change, &b.change, &[a.offer, b.offer], who, &[a.to, b.to]);
                if y > x { b } else { a }
            })?;
            lost.dropped.extend(can.iter().filter(|t| t.change != best.change).map(|t| t.change));
            return takes.iter().find(|t| t.change == best.change);
        }
    }

    /// How many people built on one change and not on another. Only those count who were in the room before, and none of
    /// those whom it is about. If that doesn't tell, whoever came before either of them counts.
    fn votes(&self, a: &Hash, b: &Hash, since: &[&Hash], who: &HashSet<Hash>, to: &[Hash]) -> (usize, usize) {
        let count = self.votes_of(a, b, |h| since.iter().all(|s| self.ties.known(h, s)), who, to);
        if count.0 != count.1 {
            return count;
        }
        self.votes_of(a, b, |h| since.iter().any(|s| self.ties.known(h, s)), who, to)
    }

    fn votes_of(
        &self,
        a: &Hash,
        b: &Hash,
        before: impl Fn(&Hash) -> bool,
        who: &HashSet<Hash>,
        to: &[Hash],
    ) -> (usize, usize) {
        let (mut came, mut with, mut against) = (HashMap::new(), HashSet::new(), HashSet::new());
        for (h, e) in self.all {
            if before(h) {
                match &e.signed.change.act {
                    Act::Make { by, .. } => _ = came.insert(by.id(), true),
                    Act::Join(j) => _ = came.insert(j.person.id(), true),
                    Act::Reset { reset, .. } => {
                        let here = came.insert(reset.old, false) == Some(true);
                        came.insert(reset.new.id(), here);
                    }
                    Act::Leave => _ = self.by(h).and_then(|p| came.insert(p, false)),
                    Act::Remove { .. } => e.out.iter().for_each(|p| _ = came.insert(*p, false)),
                    _ => {}
                }
            }
            if let Some(p) = self.by(h) {
                match (self.ties.knows(h, a), self.ties.knows(h, b)) {
                    (true, false) => _ = with.insert(p),
                    (false, true) => _ = against.insert(p),
                    _ => {}
                }
            }
        }
        let count = |one: &HashSet<Hash>, other: &HashSet<Hash>| {
            let votes = |p: &&Hash| came.get(*p) == Some(&true) && !who.contains(*p) && !to.contains(*p);
            one.difference(other).filter(votes).count()
        };
        (count(&with, &against), count(&against, &with))
    }

    /// What was turned off or made stricter holds for whoever didn't know of it, too.
    fn tightened(&self, lost: &mut Lost, by_owner: impl Fn(&Hash) -> bool) {
        let counts = |h: &Hash| !lost.dropped.contains(h);
        let runs = |h: &Hash| counts(h) && lost.role(h, Role::Owner) >= Role::Admin;
        let by = |h: &Hash| self.by(h);
        let sets: Vec<(&Hash, &Setting)> = self
            .all
            .iter()
            .filter_map(|(h, e)| match &e.signed.change.act {
                Act::Set(s @ (Setting::Approve(_) | Setting::History(_))) if runs(h) => Some((h, s)),
                _ => None,
            })
            .collect();
        // Whoever came in while an admin made the room smaller stays. Only the owner could take them out again.
        let limits = self.all.iter().filter(|(_, e)| matches!(e.signed.change.act, Act::Set(Setting::Limit(_))));
        let limits: Vec<Hash> = limits.map(|(h, _)| *h).filter(|h| !by_owner(h)).collect();
        // Those that nobody took back later.
        let strict = |to: &Setting, back: &Setting| -> Vec<Hash> {
            let on = sets.iter().filter(|(_, s)| *s == to);
            let undone = |h: &Hash| sets.iter().any(|(b, s)| *s == back && self.ties.knows(b, h));
            on.filter(|(h, _)| !undone(h)).map(|(h, _)| **h).collect()
        };
        let approve = strict(&Setting::Approve(true), &Setting::Approve(false));
        let closed = strict(&Setting::History(false), &Setting::History(true));
        let (mut invites, mut offs, mut left) = (HashMap::new(), vec![], vec![]);
        for (h, e) in self.all {
            if !counts(h) && !matches!(e.signed.change.act, Act::Invite(_)) {
                continue;
            }
            match &e.signed.change.act {
                Act::Invite(i) => _ = invites.insert(i.id(), *h),
                Act::TurnOff(i) if runs(h) || invites.get(i).is_some_and(|i| by(i) == by(h)) => {
                    offs.push((*h, Some(*i)))
                }
                Act::Reset { .. } => offs.push((*h, None)),
                Act::Leave => left.push((*h, by(h))),
                Act::Remove { .. } if lost.relied.contains_key(h) && e.out.iter().any(|w| !self.is_bot(w)) => {
                    let spared = lost.spared.get(h);
                    if !e.out.iter().all(|w| spared.is_some_and(|s| s.contains(w))) {
                        offs.push((*h, None));
                    }
                }
                _ => {}
            }
        }
        let (mut waits, mut without, mut sure, mut late) = (vec![], vec![], vec![], vec![]);
        for (h, e) in self.all {
            let apart = |from: &[Hash]| from.iter().any(|s| self.ties.apart(h, s) && !self.heard_of(h, s));
            match &e.signed.change.act {
                Act::Join(j) => {
                    let off = |(o, i): &(Hash, Option<Hash>)| {
                        self.ties.apart(h, o)
                            && !self.heard_of(h, o)
                            && i.is_none_or(|i| i == j.invite)
                            && invites.get(&j.invite).is_some_and(|i| self.ties.known(i, o))
                    };
                    let gone = |(o, p): &(Hash, Option<Hash>)| {
                        let i = invites.get(&j.invite).filter(|i| by(i) == *p && self.ties.known(i, o));
                        i.is_some() && self.ties.apart(h, o) && !self.heard_of(h, o)
                    };
                    // The invite itself may not count.
                    let void = invites.get(&j.invite).filter(|i| lost.dropped.contains(*i)).is_some_and(|i| {
                        let why = lost.why.get(i).map(Vec::as_slice).unwrap_or_default();
                        why.is_empty() || why.iter().any(|o| self.ties.knows(h, o) || !self.heard_of(h, o))
                    });
                    if apart(&approve) || offs.iter().any(off) || left.iter().any(gone) || void {
                        waits.push(*h);
                    } else {
                        sure.push(*h);
                    }
                    late.extend(limits.iter().filter(|l| self.ties.apart(h, l)).copied());
                    if apart(&closed) {
                        without.push(*h);
                    }
                }
                Act::Unlock { .. } | Act::LetIn { .. } if apart(&closed) => without.push(*h),
                _ => {}
            }
        }
        lost.late.extend(late);
        lost.waits.extend(waits);
        lost.sure.extend(sure);
        lost.closed.extend(without);
    }
}

/// Whether someone has less after this than before.
fn takes_something(act: &Act) -> bool {
    matches!(
        act,
        Act::Remove { .. }
            | Act::Role { role: Role::Member, .. }
            | Act::DeviceGone { .. }
            | Act::Reset { .. }
            | Act::Leave
            | Act::TakeOver { .. }
            | Act::TurnOff(_)
            | Act::Set(Setting::Approve(_) | Setting::History(_) | Setting::Limit(_))
    )
}

/// The first place in a chain that doesn't count any more after this. A hash of zero says that nothing was ever in it.
fn end_after(l: &Last) -> u64 {
    if l.hash == Hash::ZERO { 0 } else { l.place.saturating_add(1) }
}

/// Whether a change takes a device off in the moment in which the card for that was signed. Other devices of the person
/// pass the card on later.
fn is_first(c: &Change, card: &DeviceGone) -> bool {
    c.said() == card.made.saturating_abs() && c.by != card.device()
}

/// Whom a change lets in, if this is the list right after it.
fn let_in(act: &Act, then: &List) -> Vec<Hash> {
    let is_in = |d: Hash| then.device(&d).map(|_| d).into_iter().collect();
    match act {
        Act::Join(j) => is_in(j.device.what.id()),
        Act::Bot { device, .. } | Act::Reset { device, .. } => is_in(device.what.id()),
        Act::LetIn { who, yes: true } => {
            then.members.get(who).map(|m| m.devices.keys().copied().collect()).unwrap_or_default()
        }
        _ => vec![],
    }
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

impl Reset {
    /// Whether this person really retired their identity. Nobody else has the recovery key it takes.
    pub fn is_by(&self, old: &Person) -> bool {
        let said = resetting(&self.old, &self.new.id());
        self.old == old.id() && old.recovery.check(Use::Reset, &said, &self.sig).is_ok()
    }
}

/// A signature that is to be checked. It says whether it is good.
type Ask = Box<dyn Fn() -> bool + Send + Sync>;

/// Checks a signature of a change at once.
fn at_once(_: &Hash, a: Ask) -> bool {
    a()
}

/// Whether `data` was signed with this key.
fn by(key: &Public, what: Use, data: Vec<u8>, sig: &Signature) -> Ask {
    let (key, sig) = (key.clone(), sig.clone());
    Box::new(move || key.check(what, &data, &sig).is_ok())
}

/// Whether `data` was signed with the recovery code that goes with this key.
fn by_code(key: &RecoveryPublic, what: Use, data: Vec<u8>, sig: &RecoverySignature) -> Ask {
    let (key, sig) = (key.clone(), sig.clone());
    Box::new(move || key.check(what, &data, &sig).is_ok())
}

/// Whether the person said that the device is theirs.
fn of_device(person: &Person, card: &Signed<DeviceCard>) -> Ask {
    let (person, card) = (person.clone(), card.clone());
    Box::new(move || check_device(&person, &card))
}

/// Does the same with each of several things, on all cores. The answers come in the same order.
pub fn side_by_side<T: Send, R: Send>(all: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let most = std::thread::available_parallelism().map_or(1, usize::from).clamp(1, 8);
    let threads = most.min(all.len() / 2).max(1);
    let todo = Mutex::new(all.into_iter().enumerate());
    let work = || {
        let next = || todo.lock().expect("nobody panics here").next();
        std::iter::from_fn(next).map(|(n, t)| (n, f(t))).collect::<Vec<_>>()
    };
    let mut done = std::thread::scope(|s| {
        // A thread that can't start leaves its share to the others.
        let others: Vec<_> =
            (1..threads).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, work).ok()).collect();
        let mut done = work();
        for o in others {
            done.extend(o.join().unwrap_or_else(|e| std::panic::resume_unwind(e)));
        }
        done
    });
    done.sort_unstable_by_key(|(n, _)| *n);
    done.into_iter().map(|(_, r)| r).collect()
}

impl Members {
    /// The members of several rooms, from all the changes of each. It comes to the same as [`Members::add_all`] for one
    /// after the other, but the signatures, which take nearly all of the time, are checked side by side.
    ///
    /// With each room comes which of its changes are known to have good signatures, and everything else about those is still
    /// worked out. What comes back says whether every single change was taken in and all of its signatures are good.
    pub fn of_all(rooms: Vec<(Vec<SignedChange>, HashSet<Hash>)>) -> Vec<(Self, bool)> {
        // As if all signatures were good, while noting which ones that takes.
        let (mut asks, mut all) = (vec![], vec![]);
        for (n, (list, known)) in rooms.iter().enumerate() {
            let mut m = Self::default();
            let (mut new, early, refused) = m.take_in(list.clone(), &mut |id, a| {
                if !known.contains(id) {
                    asks.push((n, a));
                }
                true
            });
            m.trim(&mut new);
            if !new.is_empty() && !m.settled {
                m.settle();
            }
            all.push((m, early.is_empty() && refused.is_empty()));
        }
        let good = side_by_side(asks, |(n, a)| (n, a()));
        for (n, _) in good.into_iter().filter(|(_, good)| !good) {
            all[n].1 = false;
        }
        // Where anything is out of the ordinary, the order in which it is looked at may matter.
        let usual = |((m, fine), (list, _)): ((Self, bool), (Vec<SignedChange>, HashSet<Hash>))| {
            if fine {
                let all = m.len() == list.len();
                return (m, all);
            }
            let mut m = Self::default();
            m.add_all(list);
            (m, false)
        };
        all.into_iter().zip(rooms).map(usual).collect()
    }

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

    /// The same, as it was signed.
    pub fn reset_change(&self, old: &Hash) -> Option<&SignedChange> {
        let new = self.list.resets.get(old)?;
        let is_it = |a: &Act| matches!(a, Act::Reset { reset, .. } if reset.old == *old && reset.new.id() == *new);
        self.changes.values().map(|e| &e.signed).find(|c| is_it(&c.change.act))
    }

    /// The change that retired an identity here.
    pub fn reset_of(&self, old: &Hash) -> Option<&Act> {
        self.reset_change(old).map(|c| &c.change.act)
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
        self.apply(&mut list, &Hash::ZERO, &c, &Lost::default()).is_ok()
    }

    /// Takes a change in, once its signatures check out. Whether it counts is worked out afterwards.
    pub fn add(&mut self, signed: SignedChange) -> Result<bool, Bad> {
        self.take(signed, false, &mut at_once)
    }

    /// With `even_idle`, it also takes one that nobody was allowed to make. That one does nothing, and is only there for
    /// what comes after it.
    fn take(
        &mut self,
        signed: SignedChange,
        even_idle: bool,
        ask: &mut dyn FnMut(&Hash, Ask) -> bool,
    ) -> Result<bool, Bad> {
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
                if !ask(&id, of_device(by, device)) || device.what.id() != c.by {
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
                // Here, it only says something for some kinds. A later version may know more of them, and then the others
                // still have to follow.
                let past = c.past.len() <= PAST && c.past.iter().all(|l| l.place <= LAST);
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
        if depth > 0
            && !even_idle
            && self.is_too_much(&c.by, depth, &id)
            && !c.after.iter().any(|a| self.heads.contains(a))
        {
            return Err(Bad::NotAllowed);
        }
        if !even_idle && self.is_beyond(&c.by, depth, &id) {
            return Err(Bad::NotAllowed);
        }
        if let Err(e) = self.check(&id, &signed, ask) {
            self.work += IN_VAIN;
            return Err(e);
        }
        // Nobody ever takes it, and so nobody honest builds on it.
        if self.says_too_much(&c) {
            self.work += IN_VAIN;
            return Err(Bad::Nonsense);
        }
        // What nobody could have been allowed to do is not kept, so a removed member can't fill the list with it.
        let (mut idle, mut next, mut out) = (false, None, vec![]);
        let (mut waited, mut came) = (false, vec![]);
        if depth > 0 {
            let same = c.after.len() == self.heads.len() && c.after.iter().all(|a| self.heads.contains(a));
            if same && !self.settled {
                self.settle();
            }
            let mut then = if same {
                // There is about one event for each change, and they only ever become more. Copying them each time would make
                // an old room slow to open, so they move along.
                let all = std::mem::take(&mut Arc::make_mut(&mut self.list).events);
                let mut then = (*self.list).clone();
                then.events = all;
                then
            } else {
                self.list_after(&c.after)
            };
            let known = self.remember(&c.act);
            let events = then.events.len();
            idle = !self.count(&mut then, &id, &c, &Lost::default()) || self.idle_below(&c.after).len() > IDLE;
            if let Some(Did::Removed { who, .. }) = then.events.get(events).map(|e| &e.did) {
                out.clone_from(who);
            }
            waited = matches!(then.events.get(events).map(|e| &e.did), Some(Did::Waits { .. }));
            let refused = idle && !even_idle;
            if !idle {
                came = let_in(&c.act, &then);
            }
            // It comes after everything that is here, so it can only add to the list and never change what counted before.
            // Only where others crossed can it have a say in that, and whether a removal of a device counts can depend on
            // them, too.
            let has_a_say = self.crossed && takes_something(&c.act) || matches!(c.act, Act::DeviceGone { .. });
            if same && !refused && !idle && !has_a_say {
                next = Some(then);
            } else if same {
                then.events.truncate(events);
                Arc::make_mut(&mut self.list).events = then.events;
            }
            if refused {
                self.work += IN_VAIN;
                self.forget(known);
                return Err(Bad::NotAllowed);
            }
        } else {
            self.remember(&c.act);
        }
        self.settled = next.is_some();
        if let Some(l) = next {
            self.list = l.finished();
            self.vain.take();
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
        self.vain.take();
        if let Act::Later { what, .. } = &c.act {
            *self.later.entry(c.by).or_default() += what.len();
        }
        self.changes.insert(id, Entry { signed, depth, idle, out, waited, came });
        Ok(true)
    }

    /// How many changes were gone through so far to work out lists. It says how much work they made without a clock. Those
    /// that were refused after their signatures were checked count for more. The ones that are taken in don't: they only
    /// come once, and someone who was away may bring many.
    pub fn work(&self) -> u64 {
        self.work
    }

    /// Takes in several, in any order, then works out the list again. Gives back the ones that were new.
    pub fn add_all(&mut self, list: Vec<SignedChange>) -> Vec<SignedChange> {
        let (mut new, early, refused) = self.take_in(list, &mut at_once);
        if !early.is_empty() && !refused.is_empty() {
            new.extend(self.build_on(early, refused));
        }
        self.trim(&mut new);
        if !self.settled && !self.is_empty() {
            self.settle();
        }
        #[cfg(test)]
        assert_eq!(format!("{:?}", self.list), format!("{:?}", self.at(None).finished()));
        new
    }

    /// Every change of a device knows of its last one. Only a changed app makes many that don't, or one that got old files
    /// back makes a few. Beyond that, those that nothing comes after are taken out again. Which ones stay depends only on
    /// the changes, so everyone keeps the same ones, in whatever order they arrive.
    fn trim(&mut self, new: &mut Vec<SignedChange>) {
        loop {
            self.trim_later(new);
            let mut ends: HashMap<Hash, Vec<(u32, Hash)>> = HashMap::new();
            if self.heads.len() <= FORKS {
                return;
            }
            for h in &self.heads {
                let e = &self.changes[h];
                ends.entry(e.signed.change.by).or_default().push((e.depth, *h));
            }
            ends.retain(|_, all| all.len() > FORKS);
            if ends.is_empty() {
                return;
            }
            let mut out = HashSet::new();
            for all in ends.values_mut() {
                all.sort();
                out.extend(all[FORKS..].iter().map(|(_, h)| *h));
            }
            self.cut_off(&out, new);
        }
    }

    /// Takes out changes that nothing else comes after.
    fn cut_off(&mut self, out: &HashSet<Hash>, new: &mut Vec<SignedChange>) {
        let mut after = vec![];
        for e in out.iter().filter_map(|h| self.changes.remove(h)) {
            let c = &e.signed.change;
            if let (Act::Later { what, .. }, Some(n)) = (&c.act, self.later.get_mut(&c.by)) {
                *n -= what.len();
            }
            after.extend(c.after.iter().copied());
        }
        self.heads.retain(|h| !out.contains(h));
        let named: HashSet<Hash> = self.changes.values().flat_map(|e| e.signed.change.after.clone()).collect();
        self.heads.extend(after.into_iter().filter(|h| !named.contains(h) && !out.contains(h)));
        new.retain(|c| !out.contains(&c.id()));
        self.settled = false;
    }

    /// What one change knows of has [a limit](LATER_ALL), but a changed app can start anew from an old one again and again.
    /// So of a device whose later changes say more than that in all, only what goes first stays, and whatever someone else
    /// has built on. What goes first has to reach the limit by itself. So it makes no difference whether the rest was ever
    /// here, and everyone keeps the same.
    fn trim_later(&mut self, new: &mut Vec<SignedChange>) {
        let much: HashSet<Hash> = self.later.iter().filter(|(_, n)| **n > LATER_ALL).map(|(d, _)| *d).collect();
        if much.is_empty() {
            return;
        }
        self.work += self.changes.len() as u64;
        let mut beyond = vec![];
        for d in &much {
            let mut size = 0;
            for (depth, h, n) in self.in_turn(d) {
                if size > LATER_ALL {
                    beyond.push((depth, h));
                }
                size += n;
            }
        }
        let mut named: HashMap<Hash, usize> = HashMap::new();
        for h in self.changes.values().flat_map(|e| &e.signed.change.after) {
            *named.entry(*h).or_default() += 1;
        }
        beyond.sort_unstable();
        let mut out = HashSet::new();
        for (_, h) in beyond.into_iter().rev() {
            if named.get(&h).is_none_or(|n| *n == 0) {
                for a in &self.changes[&h].signed.change.after {
                    named.entry(*a).and_modify(|n| *n -= 1);
                }
                out.insert(h);
            }
        }
        if !out.is_empty() {
            self.cut_off(&out, new);
        }
    }

    /// The changes of a device in the order in which they would be kept, and how much each says as a later one.
    fn in_turn(&self, by: &Hash) -> Vec<(u32, Hash, usize)> {
        let size = |c: &Change| if let Act::Later { what, .. } = &c.act { what.len() } else { 0 };
        let theirs = self.changes.iter().filter(|(_, e)| e.signed.change.by == *by);
        let mut all: Vec<_> = theirs.map(|(h, e)| (e.depth, *h, size(&e.signed.change))).collect();
        all.sort_unstable();
        all
    }

    /// Whether this one would be [taken out](Self::trim_later) again, unless something else comes after it.
    fn is_beyond(&mut self, by: &Hash, depth: u32, id: &Hash) -> bool {
        if self.later.get(by).is_none_or(|n| *n <= LATER_ALL) {
            return false;
        }
        self.work += 1;
        let before = self.in_turn(by).into_iter().filter(|(d, h, _)| (*d, *h) < (depth, *id));
        before.map(|(.., n)| n).sum::<usize>() > LATER_ALL
    }

    /// Whether a later change goes beyond [what its person may say](LATER_ALL) in all that it knows of.
    fn says_too_much(&mut self, c: &Change) -> bool {
        let (Act::Later { what, .. }, Some(who)) = (&c.act, self.person_of(&c.by)) else { return false };
        let all: usize = self.later.iter().filter(|(d, _)| self.person_of(d) == Some(who)).map(|(_, n)| n).sum();
        if all + what.len() <= LATER_ALL {
            return false;
        }
        self.work += self.changes.len() as u64;
        let known = self.before(&c.after);
        let size = |h: &Hash| match &self.changes[h].signed.change {
            c if self.person_of(&c.by) != Some(who) => 0,
            c => {
                if let Act::Later { what, .. } = &c.act {
                    what.len()
                } else {
                    0
                }
            }
        };
        known.iter().map(size).sum::<usize>() + what.len() > LATER_ALL
    }

    /// Whether a device has so many loose ends already that this one would be [taken out](Self::trim) again.
    fn is_too_much(&self, by: &Hash, depth: u32, id: &Hash) -> bool {
        if self.heads.len() < FORKS {
            return false;
        }
        let ends = self.heads.iter().map(|h| (h, &self.changes[h])).filter(|(_, e)| e.signed.change.by == *by);
        ends.filter(|(h, e)| (e.depth, **h) < (depth, *id)).count() >= FORKS
    }

    /// Gives back the ones that were new, the ones that something is missing for, and the ones that nobody was allowed to
    /// make.
    fn take_in(
        &mut self,
        mut list: Vec<SignedChange>,
        ask: &mut dyn FnMut(&Hash, Ask) -> bool,
    ) -> (Vec<SignedChange>, Vec<SignedChange>, Vec<SignedChange>) {
        let (mut new, mut refused) = (vec![], vec![]);
        loop {
            let before = new.len();
            list.retain(|c| match self.take(c.clone(), false, ask) {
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
            refused.retain(|c| trial.take(c.clone(), true, &mut at_once) == Ok(true));
            all.append(&mut refused);
            let (new, still_early, more) = trial.take_in(early, &mut at_once);
            good.extend(new.iter().map(SignedChange::id).filter(|id| trial.is_by_member(id)));
            all.extend(new);
            (early, refused) = (still_early, more);
        }
        self.work = trial.work;
        let need = trial.before(&good);
        // What isn't needed for that has to be allowed by itself, and to come after something that is kept.
        all.retain(|c| self.take(c.clone(), need.contains(&c.id()), &mut at_once) == Ok(true));
        all
    }

    /// Whether a change is by someone who was in the room then. It may be what let them in, or how they left.
    fn is_by_member(&self, id: &Hash) -> bool {
        let Some(c) = self.get(id).map(|c| &c.change) else { return false };
        let is_in = |at: &[Hash]| self.person_of(&c.by).is_some_and(|p| self.list_at(at).members.contains_key(&p));
        is_in(&c.after) || is_in(&[*id])
    }

    pub fn person_of(&self, device: &Hash) -> Option<Hash> {
        self.devices.get(device).map(|d| d.what.person)
    }

    /// Whether to take changes from a device that brings them. Members may bring any. Someone who was removed can still
    /// know of some that are missing here, or have been let back in elsewhere, but they can't fill the list: what they
    /// did without knowing that they were removed is only taken as long as there isn't much of it.
    pub fn may_bring(&self, from: &Hash, changes: &[SignedChange]) -> bool {
        self.try_out(from, changes).0
    }

    /// The same, and how much work it was to find out, as [`work`](Self::work) counts it.
    pub fn try_out(&self, from: &Hash, changes: &[SignedChange]) -> (bool, u64) {
        if self.list.device(from).is_some() {
            return (true, 0);
        }
        let mut then = self.clone();
        then.add_all(changes.to_vec());
        let may = then.list.device(from).is_some() || then.list.vain <= self.list.vain.max(VAIN);
        (may, then.work - self.work)
    }

    /// The signatures, which don't depend on who may do what.
    fn check(&self, id: &Hash, signed: &SignedChange, ask: &mut dyn FnMut(&Hash, Ask) -> bool) -> Result<(), Bad> {
        let c = &signed.change;
        let good = |b: bool| if b { Ok(()) } else { Err(Bad::Forged) };
        let mut ask = |a| ask(id, a);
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
                good(ask(of_device(&j.person, &j.device)))?;
                good(ask(by(&j.device.what.key, Use::Join, said.clone(), &j.consent)))?;
                let key = self.invite_key(&j.invite).ok_or(Bad::Early)?;
                let ticket = j.ticket.clone();
                good(ask(Box::new(move || check_single(&key, Use::Join, &said, &ticket).is_ok())))?;
            }
            Act::Device(d) => {
                let p = self.people.get(&d.what.person).ok_or(Bad::Forged)?;
                good(ask(of_device(p, d)))?;
                fresh = (d.what.id() == c.by).then_some(&d.what.key);
            }
            Act::DeviceGone { card, .. } => {
                let p = self.people.get(&card.what.person).ok_or(Bad::Early)?;
                good(ask(by(&p.identity, Use::Gone, pack(&card.what), &card.sig)))?;
            }
            Act::Reset { reset, device, yes } => {
                let old = self.people.get(&reset.old).ok_or(Bad::Early)?;
                let said = resetting(&reset.old, &reset.new.id());
                good(ask(by_code(&old.recovery, Use::Reset, said.clone(), &reset.sig)))?;
                good(ask(by(&reset.new.identity, Use::Reset, said, yes)))?;
                good(ask(of_device(&reset.new, device)))?;
                fresh = (device.what.id() == c.by).then_some(&device.what.key);
            }
            Act::HandOver { to, sig } => {
                let from = self.devices.get(&c.by).ok_or(Bad::Forged)?.what.person;
                let p = self.people.get(&from).ok_or(Bad::Forged)?;
                let said = handing(&c.room, &c.epoch, &from, to);
                good(ask(by_code(&p.recovery, Use::Handover, said, sig)))?;
            }
            Act::TakeBack { who, device, made, sig } => {
                let d = self.devices.get(device).filter(|d| d.what.person == *who).ok_or(Bad::Early)?;
                good(ask(by(&d.what.key, Use::Join, taking_back(&c.room, who, *made), sig)))?;
            }
            Act::Bot { person, card, device, yes } => {
                let owner = self.people.get(&card.what.owner).ok_or(Bad::Early)?;
                good(card.what.bot == person.id())?;
                good(ask(by(&owner.identity, Use::Bot, pack(&card.what), &card.sig)))?;
                let said = belonging(&card.what.owner, &card.what.bot);
                good(ask(by(&person.identity, Use::Machine, said, yes)))?;
                good(ask(of_device(person, device)))?;
            }
            Act::Set(Setting::Name(n)) if n.trim().is_empty() || n.len() > 400 => return Err(Bad::Nonsense),
            Act::Set(Setting::Rate(r)) if !(32..=256).contains(r) => return Err(Bad::Nonsense),
            Act::Set(Setting::Relay(r)) if r.len() > 500 => return Err(Bad::Nonsense),
            Act::Emoji { name, .. } if name.is_empty() || name.len() > 64 => return Err(Bad::Nonsense),
            Act::Formats(f) if f.is_empty() || f.len() > 16 => return Err(Bad::Nonsense),
            Act::Later { what, .. } if what.len() > LATER => return Err(Bad::Nonsense),
            _ => {}
        }
        let key = self.devices.get(&c.by).map(|d| &d.what.key).or(fresh).ok_or(Bad::Forged)?;
        good(ask(by(key, Use::Operation, id.0.to_vec(), &signed.sig)))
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

    /// The people who did something in the room after a change, knowing of it.
    pub fn built_on(&self, h: &Hash) -> HashSet<Hash> {
        let mut all: Vec<(&Hash, &Entry)> = self.changes.iter().collect();
        all.sort_unstable_by_key(|(_, e)| e.depth);
        let (mut after, mut who) = (HashSet::from([*h]), HashSet::new());
        for (x, e) in all {
            if e.signed.change.after.iter().any(|a| after.contains(a)) {
                after.insert(*x);
                who.extend(self.person_of(&e.signed.change.by));
            }
        }
        who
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

    /// The devices of those whom someone let in since then while the room decided otherwise. They take themselves for
    /// members until they hear of that. Also says whether whoever let them in is still here: someone who was removed can
    /// make up as many of them as they like.
    pub fn let_in_in_vain(&self, since: i64) -> Vec<(&DeviceCard, bool)> {
        // Working out what the room was like at each of them takes a while, and this is asked for all the time.
        let all = self.vain.get_or_init(|| self.all_in_vain());
        let mut who: HashMap<Hash, bool> = HashMap::new();
        for (w, _, sure) in all.iter().filter(|(_, at, _)| *at > since) {
            *who.entry(*w).or_default() |= sure;
        }
        if who.is_empty() {
            return vec![];
        }
        let came = self.changes.values().filter_map(|e| match &e.signed.change.act {
            Act::Join(j) => Some((&j.device.what, *who.get(&j.device.what.person)?)),
            _ => None,
        });
        came.collect()
    }

    fn all_in_vain(&self) -> Vec<(Hash, i64, bool)> {
        let l = &self.list;
        let out = |w: &Hash| !l.members.contains_key(w) && !l.waiting.contains_key(w) && !l.gone.contains_key(w);
        let yes = self.changes.iter().filter_map(|(h, e)| match &e.signed.change.act {
            // A yes by someone who had no say let nobody in.
            Act::LetIn { who, yes: true } if out(who) && self.list_at(&[*h]).members.contains_key(who) => {
                Some((*who, e.signed.change.time, l.device(&e.signed.change.by).is_some()))
            }
            _ => None,
        });
        yes.collect()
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
        // Their person brought it along when they were out already, or just before nobody here knew of it. It may know as
        // much as the other devices of that person, or it would take itself for a member forever.
        let person = self.person_of(device);
        let others: Vec<Hash> =
            l.ends.keys().filter(|d| person.is_some() && self.person_of(d) == person).copied().collect();
        let why: Vec<Hash> = others.iter().filter_map(end).collect();
        if !why.is_empty() {
            return Reach::Until(self.before(&why));
        }
        // Someone let them in, but that came to nothing. Only their own room knows them as a member until they hear why.
        let joins = |c: &SignedChange| match &c.change.act {
            Act::Join(j) => Some((c.id(), c.change.by, j.invite, j.device.what.id())),
            _ => None,
        };
        let all: Vec<_> = self.changes.values().filter_map(|e| joins(&e.signed)).collect();
        // What was said about someone who waited to be let in.
        let said = |who: Hash, what: bool| {
            let is =
                move |c: &SignedChange| matches!(c.change.act, Act::LetIn { who: w, yes } if w == who && yes == what);
            self.changes.values().map(|e| &e.signed).filter(move |c| is(c)).map(|c| (c.id(), c.change.by))
        };
        let came = |d: &Hash| {
            let joined = all.iter().find(|(h, .., who)| who == d && self.list_at(&[*h]).device(d).is_some());
            joined.copied().or_else(|| {
                let who = self.person_of(d)?;
                said(who, true).find_map(|(h, by)| {
                    let there = self.list_at(&[h]);
                    there.device(d)?;
                    Some((h, by, there.members.get(&who)?.invite?, *d))
                })
            })
        };
        let Some(first) = came(device) else { return Reach::Nothing };
        // Whoever is out can still sign that they let someone in, and name the latest changes there. That explains nothing,
        // and must not open those changes to anyone.
        let counts =
            |h: &Hash, by: &Hash| l.device(by).is_some() || end(by).is_some_and(|e| self.before(&[e]).contains(h));
        let (mut why, mut todo, mut seen) = (vec![], vec![first], HashSet::from([*device]));
        // The join by a member that all of it goes back to.
        let mut top = None;
        while let Some((id, by, invite, d)) = todo.pop() {
            let (by, invite) = (&by, &invite);
            why.push(id);
            top = l.device(by).is_some().then_some(id);
            // Someone else may have said no at the same time.
            if let Some(who) = self.person_of(&d) {
                why.extend(said(who, false).filter(|(h, b)| counts(h, b)).map(|(h, _)| h));
            }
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
        let later = self.after(&id);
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

    /// The changes that let a device in which isn't on the list now, such as that of someone who was turned away elsewhere at
    /// the same time. That device was a member for some of the others. Only those by someone who was in themselves count, or
    /// whoever was removed could go on making new ones.
    pub fn fallen(&self) -> BTreeSet<Hash> {
        let l = &self.list;
        let on: HashSet<&Hash> = l.devices().map(|(d, _)| d).collect();
        let end = |d: &Hash| l.off.get(d).map(|o| o.change).or_else(|| l.ends.get(d).copied());
        let mut until: HashMap<Hash, HashSet<Hash>> = HashMap::new();
        let mut out = BTreeSet::new();
        for (h, e) in self.changes.iter().filter(|(_, e)| e.came.iter().any(|d| !on.contains(d))) {
            let by = e.signed.change.by;
            let had = until.entry(by).or_insert_with(|| end(&by).map(|e| self.before(&[e])).unwrap_or_default());
            if on.contains(&by) || had.contains(h) {
                out.insert(*h);
            }
        }
        out
    }

    /// What shows to someone with everything up to `heads` that a device is in the room, and no more than that. In pieces
    /// like the [others](Members::pieces).
    pub fn way_in(&self, device: &Hash, heads: &[Hash], size: usize) -> Vec<Vec<SignedChange>> {
        let own = |c: &SignedChange| matches!(&c.change.act, Act::Device(d) if d.what.id() == *device);
        let mut why: Vec<Hash> =
            self.changes.iter().filter(|(_, e)| !e.idle && own(&e.signed)).map(|(h, _)| *h).collect();
        why.extend(self.list.came(device));
        self.pieces_in(Some(&self.before(&why)), heads, size)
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
        let (list, lost) = self.replay(None);
        self.work += self.changes.len() as u64 * lost.rounds;
        self.crossed = lost.any();
        self.list = list.finished();
        self.vain.take();
        self.settled = true;
    }

    /// The list as it was for someone who knew of everything up to `heads`.
    pub fn list_at(&self, heads: &[Hash]) -> List {
        self.at(Some(&self.before(heads)))
    }

    /// The same, for several in a row that come after the same ones.
    fn list_after(&mut self, heads: &[Hash]) -> List {
        if self.base.as_ref().is_none_or(|(h, _)| h != heads) {
            let (list, lost) = self.replay(Some(&self.before(heads)));
            self.work += self.changes.len() as u64 * lost.rounds;
            self.base = Some((heads.to_vec(), Arc::new(list)));
        }
        self.base.as_ref().map(|(_, l)| (**l).clone()).unwrap_or_default()
    }

    fn at(&self, only: Option<&HashSet<Hash>>) -> List {
        self.replay(only).0
    }

    /// What people lost has to be known before their changes are gone through. In rare cases, one of the changes that take
    /// something away turns out not to count itself. Then it all starts again without that one. Each round leaves out one
    /// more, so this ends.
    fn replay(&self, only: Option<&HashSet<Hash>>) -> (List, Lost) {
        let mut void = HashSet::new();
        loop {
            let mut lost = self.lost(only, &void);
            lost.rounds = void.len() as u64 + 1;
            let (list, wrong) = self.run(only, &lost);
            match wrong {
                Some(h) if void.insert(h) => {}
                _ => return (list, lost),
            }
        }
    }

    /// Whether a change that came to nothing did so because there was nothing left to do, and not because its author
    /// wasn't allowed to make it.
    fn is_settled(&self, l: &List, h: &Hash, c: &Change, lost: &Lost) -> bool {
        let m = self.person_of(&c.by).and_then(|p| l.members.get(&p)).filter(|m| m.devices.contains_key(&c.by));
        let role = m.map(|m| lost.role(h, m.role));
        match &c.act {
            Act::Remove { .. } => {
                let spared = lost.spared.get(h);
                let stays = |w: &Hash| l.members.contains_key(w) && !spared.is_some_and(|s| s.contains(w));
                !self.changes[h].out.iter().any(stays)
            }
            Act::Role { who, role: Role::Member } => role == Some(Role::Owner) || !l.members.contains_key(who),
            Act::Role { who, .. } => role >= Some(Role::Admin) || l.role(who) >= Some(Role::Admin),
            _ => false,
        }
    }

    /// Whose change it is. What carries a signature by the person themselves is theirs, whoever brings it.
    fn whose(&self, c: &Change) -> Vec<Hash> {
        let by = self.person_of(&c.by);
        match &c.act {
            Act::DeviceGone { card, .. } => vec![card.what.person],
            Act::Reset { reset, .. } => vec![reset.old],
            Act::Device(d) if by != Some(d.what.person) => by.into_iter().chain([d.what.person]).collect(),
            _ => by.into_iter().collect(),
        }
    }

    /// Works out who lost what without knowing of it, from the changes alone. The ones in `void` don't count.
    ///
    /// It starts with who had the room when, then goes on with what the owners took away, what people took from their own
    /// devices and old identities, and last with whom the admins removed. So nobody's change can get around that of
    /// someone with more say, whatever it claims to have known, and whenever it claims to have been made.
    fn lost(&self, only: Option<&HashSet<Hash>>, void: &HashSet<Hash>) -> Lost {
        let mut lost = Lost { dropped: self.too_late(only), ..Lost::default() };
        lost.dropped.extend(void);
        let mut all: Vec<(Hash, &Entry)> =
            self.changes.iter().filter(|(h, _)| only.is_none_or(|o| o.contains(h))).map(|(h, e)| (*h, e)).collect();
        if !all.iter().any(|(_, e)| !e.idle && takes_something(&e.signed.change.act)) {
            return lost;
        }
        all.sort_by_key(|(h, e)| (e.depth, *h));
        let ties = Ties::new(&all, |act| {
            takes_something(act) || matches!(act, Act::Role { .. } | Act::HandOver { .. } | Act::Set(_) | Act::Join(_))
        });
        all.retain(|(_, e)| !e.idle);
        let mut theirs: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (h, e) in &all {
            for p in self.whose(&e.signed.change) {
                theirs.entry(p).or_default().push(*h);
            }
        }
        let bot = |act: &Act| match act {
            Act::Bot { card, .. } => Some((card.what.bot, card.what.owner)),
            _ => None,
        };
        let mut crossed = Crossed {
            m: self,
            all: &all,
            ties: &ties,
            theirs: &theirs,
            own: self.own_losses(&all, &mut lost),
            bots: all.iter().filter_map(|(_, e)| bot(&e.signed.change.act)).collect(),
            heard: vec![],
        };
        // By whom something was taken from each person, other than themselves.
        let mut above: HashMap<Hash, Vec<Hash>> = HashMap::new();

        // Who had the room when. Before someone knew that they had handed it over, they were an admin at most.
        let (terms, taken) = crossed.terms(&mut lost, &mut above);
        for (t, from, to) in &taken {
            for p in from {
                for x in crossed.of(p, t) {
                    lost.cap(x, Role::Admin);
                }
            }
            lost.late.extend(crossed.of(to, t));
            lost.relied.insert(*t, true);
        }
        let by_owner = |h: &Hash| {
            let by = self.person_of(&self.changes[h].signed.change.by);
            by.is_some_and(|p| terms.iter().any(|t| t.has(&ties, h, &p)))
        };

        // What the owners took away.
        let mut given_up = crossed.given_up(&lost, &above).dropped;
        for (h, e) in &all {
            if given_up.contains(h) || lost.dropped.contains(h) {
                continue;
            }
            let (who, role) = match &e.signed.change.act {
                Act::Remove { .. } if by_owner(h) => (e.out.clone(), None),
                Act::Role { who, role: Role::Member } if by_owner(h) => (vec![*who], Some(Role::Member)),
                _ => continue,
            };
            for w in who {
                for x in crossed.of(&w, h) {
                    match role {
                        Some(r) => lost.cap(x, r),
                        None => lost.out.push((x, *h)),
                    }
                }
                above.entry(w).or_default().push(*h);
            }
            lost.relied.insert(*h, true);
        }
        lost.drop_out();
        given_up = crossed.given_up(&lost, &above).dropped;

        // Whom the admins removed. Members can only remove their own bots. Someone stays whom the owner made an admin at the
        // same time, or whom the owner knew as one.
        let counts = |h: &Hash, lost: &Lost| {
            !lost.dropped.contains(h) && !given_up.contains(h) && lost.role(h, Role::Owner) >= Role::Admin
        };
        let given: Vec<(Hash, Hash)> = all
            .iter()
            .filter_map(|(h, e)| match &e.signed.change.act {
                Act::Role { who, role: Role::Admin } => Some((*h, *who)),
                _ => None,
            })
            .collect();
        // What the owner and the admins did, and so what they knew.
        let was_admin = |h: &Hash, by: &Hash| {
            let of = |g: &Hash| ties.knows(h, g) && !lost.dropped.contains(g);
            let less = |g: &Hash| {
                let down = all.iter().filter(
                    |(_, e)| matches!(&e.signed.change.act, Act::Role { who, role: Role::Member } if who == by),
                );
                down.into_iter().any(|(d, _)| of(d) && ties.knows(d, g))
            };
            given.iter().any(|(g, who)| who == by && of(g) && !less(g))
        };
        let by = |h: &Hash| self.person_of(&self.changes[h].signed.change.by);
        let runs = |h: &Hash| counts(h, &lost) && by(h).is_some_and(|p| was_admin(h, &p));
        crossed.heard = all.iter().map(|(h, _)| *h).filter(|h| by_owner(h) || runs(h)).collect();
        let removals: Vec<_> = all.iter().filter(|(h, e)| !e.out.is_empty() && !by_owner(h)).collect();
        for (h, e) in removals {
            let bots = e.out.iter().all(|w| crossed.is_bot(w));
            if !(counts(h, &lost) || bots && !lost.dropped.contains(h) && !given_up.contains(h)) {
                continue;
            }
            let mut spared: HashSet<Hash> = HashSet::new();
            for (g, who) in given.iter().filter(|(g, who)| e.out.contains(who) && ties.apart(g, h)) {
                if !counts(g, &lost) {
                    continue;
                }
                let confirmed = || all.iter().any(|(x, _)| ties.knows(x, g) && !ties.knows(x, h) && by_owner(x));
                if by_owner(g) || confirmed() {
                    spared.insert(*who);
                    lost.relied.insert(*g, by_owner(g));
                }
            }
            spared.extend(taken.iter().filter(|(t, _, to)| e.out.contains(to) && ties.apart(t, h)).map(|(.., to)| *to));
            // The bots of whoever stays do, too.
            let stays =
                |w: &&Hash| spared.contains(*w) || crossed.bots.iter().any(|(b, o)| b == *w && spared.contains(o));
            let (stay, go): (Vec<&Hash>, Vec<&Hash>) = e.out.iter().partition(stays);
            for w in go {
                for x in crossed.of(w, h) {
                    if crossed.heard_of(&x, h) {
                        lost.late.insert(*h);
                    } else {
                        lost.out.push((x, *h));
                    }
                }
                // Losing counts for more than gaining.
                let gains = given.iter().filter(|(g, who)| who == w && ties.apart(g, h));
                lost.out.extend(gains.map(|(g, _)| (*g, *h)));
                above.entry(*w).or_default().push(*h);
            }
            lost.spared.insert(*h, stay.into_iter().copied().collect());
            lost.relied.insert(*h, false);
        }
        lost.drop_out();
        let given_up = crossed.given_up(&lost, &above);
        lost.drop_given(given_up);
        crossed.tightened(&mut lost, by_owner);
        lost
    }

    /// What people took from themselves, or said about their own devices.
    fn own_losses(&self, all: &[(Hash, &Entry)], lost: &mut Lost) -> Vec<Own> {
        let mut own = vec![];
        for (h, e) in all {
            let c = &e.signed.change;
            let by = self.person_of(&c.by);
            let (who, device, kind) = match &c.act {
                Act::Reset { reset, .. } => (reset.old, None, 0),
                Act::DeviceGone { card, .. } => {
                    let d = card.what.device();
                    // Where someone else passes it on, or a device goes on with a new key, it doesn't say since when.
                    if by != Some(card.what.person) || card.what.made < 0 || c.by == d {
                        lost.late.insert(*h);
                        continue;
                    }
                    (card.what.person, Some(d), 1)
                }
                Act::Leave => match by {
                    Some(p) => (p, None, 2),
                    None => continue,
                },
                _ => continue,
            };
            own.push(Own { change: *h, who, device, kind });
        }
        own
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

    /// Devices of a person that are on the list, although the same device was taken off under another key. Mostly its old key
    /// had gone on with that one, and then with this one, because a copy of its files was put back. Whoever took it off
    /// didn't know of this one. Otherwise they only tidied up, and it stays.
    pub fn came_back(&self, person: &Hash) -> Vec<Hash> {
        let l = self.list();
        let theirs = |o: &Off| self.gone_card(&o.change).is_some_and(|c| c.what.person == *person);
        let off: Vec<(&Hash, &Off)> = l.off.iter().filter(|(_, o)| theirs(o)).collect();
        let Some(m) = l.members.get(person).filter(|_| off.len() > 1 && off.iter().any(|(_, o)| !o.moved)) else {
            return vec![];
        };
        let mut moves: HashMap<Hash, Vec<(HashSet<Hash>, &Vec<Hash>)>> = HashMap::new();
        let mut left: HashMap<Hash, Hash> = HashMap::new();
        for (h, c, _) in self.all_gone().filter(|(_, c, g)| g.person == *person && g.made < 0 && c.by == g.device()) {
            moves.entry(c.by).or_default().push((self.before(&c.after), &c.after));
            left.insert(h, c.by);
        }
        // What each key went on with: the one that it added right before it took itself off, or after that. Any other is a
        // device of its own that was linked there. Where the old key had the last place, the new one came in by itself once
        // that was free.
        let mut from: HashMap<Hash, (Hash, Hash)> = HashMap::new();
        for (h, e) in &self.changes {
            let c = &e.signed.change;
            let Act::Device(d) = &c.act else { continue };
            if d.what.person != *person {
                continue;
            }
            if d.what.id() == c.by {
                if let Some(k) = c.after.iter().find_map(|a| left.get(a)).filter(|k| **k != c.by) {
                    from.insert(c.by, (*k, *h));
                }
            } else if let Some(all) = moves.get(&c.by)
                && (all.iter().any(|(_, after)| after.contains(h)) || all.iter().all(|(known, _)| !known.contains(h)))
            {
                from.insert(d.what.id(), (c.by, *h));
            }
        }
        // All the keys that led to one, each with the change that added it.
        let line = |d: &Hash| {
            let (mut line, mut at) = (vec![], *d);
            while let Some((k, h)) = from.get(&at).filter(|(_, h)| !line.iter().any(|(_, x)| x == h)) {
                line.push((*k, *h));
                at = *k;
            }
            line
        };
        let gone: Vec<_> = off.iter().filter(|(_, o)| !o.moved).map(|(d, o)| (*d, line(d), o.change)).collect();
        let back = |d: &&Hash| {
            line(d).iter().any(|(k, h)| {
                gone.iter().any(|(x, l, r)| {
                    (*x == k || l.iter().any(|(x, y)| x == k && y != h)) && !self.before(&[*r]).contains(h)
                })
            })
        };
        m.devices.keys().filter(back).copied().collect()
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

    /// Goes through the changes in their order. Gives the list, and a change that was relied on and doesn't count, if there
    /// is one.
    fn run(&self, only: Option<&HashSet<Hash>>, lost: &Lost) -> (List, Option<Hash>) {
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
        let mut wrong: Option<(bool, Hash)> = None;
        while !ready.is_empty() {
            let best = (0..ready.len()).min_by_key(|i| self.order(&list, &ready[*i], lost)).expect("there is one");
            let h = ready.swap_remove(best);
            let Entry { signed, idle, .. } = &self.changes[&h];
            let c = &signed.change;
            let may_count = !lost.dropped.contains(&h) || matches!(c.act, Act::Join(_) | Act::Invite(_));
            if *idle {
                // It did nothing where it was made, so it does nothing here either.
                list.vain += 1;
            } else if !may_count || !self.count(&mut list, &h, c, lost) {
                if let Some(did) = self.overruled(&list, c) {
                    list.events.push(Event { id: h, time: c.time, said: c.said(), did });
                }
                list.vain += 1;
                // What an admin did gives way first, because it can be wrong on account of the owner, and not the other
                // way round.
                if let Some(owner) = lost.relied.get(&h)
                    && !self.is_settled(&list, &h, c, lost)
                    && wrong.is_none_or(|(o, _)| o && !owner)
                {
                    wrong = Some((*owner, h));
                }
            }
            for n in next.remove(&h).unwrap_or_default() {
                let l = left.get_mut(&n).expect("every change was counted");
                *l -= 1;
                if *l == 0 {
                    ready.push(n);
                }
            }
        }
        (list, wrong.map(|(_, h)| h))
    }

    /// Makes a change count and notes what happened. Says whether its author was allowed to make it.
    fn count(&self, list: &mut List, h: &Hash, c: &Change, lost: &Lost) -> bool {
        let by = self.person_of(&c.by);
        let is_in = |l: &List| by.is_some_and(|p| l.members.contains_key(&p));
        let was_in = is_in(list);
        let Ok(did) = self.apply(list, h, c, lost) else { return false };
        list.events.extend(did.map(|did| Event { id: *h, time: c.time, said: c.said(), did }));
        list.vain += usize::from(lost.dropped.contains(h) || !was_in && !is_in(list));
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
    fn order(&self, list: &List, h: &Hash, lost: &Lost) -> (bool, std::cmp::Reverse<Option<Role>>, bool, i64, Hash) {
        let c = &self.changes[h].signed.change;
        let role = self.devices.get(&c.by).and_then(|d| list.role(&d.what.person)).map(|r| lost.role(h, r));
        let removal = matches!(c.act, Act::Remove { .. } | Act::DeviceGone { .. } | Act::Reset { .. });
        (lost.late.contains(h), std::cmp::Reverse(role), !removal, c.time, *h)
    }

    /// Makes a change count, if its author may.
    fn apply(&self, l: &mut List, h: &Hash, c: &Change, lost: &Lost) -> Result<Option<Did>, &'static str> {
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
                let limit = if m.bot.is_some() { 1 } else { DEVICES };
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
                // Only the person themselves says where it ends. Without a word about that, nothing of it counts, unless it
                // goes on with a new key.
                let own = |by: &Hash| self.person_of(by) == Some(g.person);
                let named = last.as_ref().filter(|x| x.device == d).map(end_after);
                let open = if own(&c.by) && !off.moved { 0 } else { u64::MAX };
                let place = named.filter(|_| own(&c.by)).unwrap_or(open);
                if m.devices.remove(&d).is_some() {
                    l.last.insert(d, (place, at));
                    l.off.insert(d, off);
                    return Ok(Some(Did::DeviceGone { who: g.person, device: d }));
                }
                // Someone else passed the card on before.
                let passed = l.off.get(&d).filter(|o| !o.moved).and_then(|o| self.get(&o.change));
                if passed.is_some_and(|p| !own(&p.change.by)) && own(&c.by) && !off.moved {
                    if let Some(end) = l.last.get_mut(&d) {
                        end.0 = place.min(end.0);
                    }
                    l.off.insert(d, off);
                    return Ok(None);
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
                    // Whoever gave up the identity may not have heard of all of them, and then these stay open.
                    let end = c.past.iter().find(|x| x.device == *d).map(end_after);
                    l.last.insert(*d, (end.unwrap_or(u64::MAX), c.time));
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
            let mut shaky = !known || lost.dropped.contains(h);
            if shaky && !l.waiting.contains_key(&me) && !lost.dropped.contains(h) {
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
                shaky |= !lost.sure.contains(h);
            }
            shaky |= lost.waits.contains(h);
            // Whether newcomers had to be approved counts as it was where they came in.
            let approve = self.changes.get(h).map_or(l.settings.approve, |e| e.waited);
            if full {
                return Err("the room is full");
            }
            i.used += 1;
            l.asked.insert((who, j.made));
            let (by, open) = (i.by, i.card.history && l.settings.history && !lost.closed.contains(h));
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
            if !owner && (shaky || approve || back.is_some()) {
                l.waiting.insert(who, Waiting { member, asked: j.made, back });
                return Ok(Some(Did::Waits { who, by }));
            }
            i.joined += 1;
            l.gone.remove(&who);
            l.members.insert(who, member);
            return Ok(Some(Did::Joined { who, by, history: open }));
        }

        if !known || lost.dropped.contains(h) {
            // An invite like that still says who came through it, so that they can wait to be let in.
            if let Act::Invite(card) = &c.act
                && (lost.dropped.contains(h) || l.waiting.contains_key(&me))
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
        let mut my = l.members[&me].clone();
        my.role = lost.role(h, my.role);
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
                let (by, open) = (m.by, m.sees_more() && !lost.closed.contains(h));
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
                    let spared = lost.spared.get(h).is_some_and(|s| s.contains(w));
                    let Some(m) = l.members.get(w).filter(|_| !spared) else { continue };
                    let own_bot = m.bot.as_ref().is_some_and(|b| b.owner == me);
                    let over = runs && (m.role < my.role) && *w != me;
                    if (own_bot && !bot) || over {
                        out.extend(l.with_bots(w));
                    }
                }
                // Someone else removed some of them at the same time. Clearing what they said still counts.
                if let Some(s) = since.filter(|_| runs) {
                    let known = self.before(&c.after);
                    let apart = |w: &Hash| {
                        let mut ends = l.ends.iter().filter(|(d, _)| self.person_of(d) == Some(*w)).peekable();
                        ends.peek().is_some() && ends.all(|(_, x)| !known.contains(x))
                    };
                    // Whom it removed where it was made, so its author had more say than they.
                    let all = self.changes.get(h).map(|e| e.out.as_slice()).unwrap_or_default();
                    let gone = |w: &&Hash| !l.members.contains_key(*w) && apart(w);
                    let gone: Vec<Hash> = all.iter().filter(gone).copied().collect();
                    l.cleared.extend(gone.iter().map(|w| (*w, s, c.time)));
                    if out.is_empty() && !gone.is_empty() {
                        return Ok(None);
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
                let left = l.owner == Some(from) && l.gone.get(&from).is_some_and(|g| g.by == from);
                may(l.role(&from) == Some(Role::Owner) || left)?;
                if let Some(m) = l.members.get_mut(&from) {
                    m.role = Role::Admin;
                }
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
                may(!bot && *who != me && l.settings.history && !lost.closed.contains(h) && !l.is_direct())?;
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
                let all = l.devices().all(|(d, _)| l.speaks(d, *to));
                may(runs || (!shared && !bot) || all)?;
                // There is no way back, and whoever can't speak the new one can do nothing here any more. So nobody moves
                // the owner out of their own room, or the other one out of a direct message.
                let can = |m: &Member| !m.devices.is_empty() && m.devices.keys().all(|d| l.speaks(d, *to));
                let ready = match l.owner.and_then(|o| l.members.get(&o)) {
                    Some(owner) => can(owner),
                    None if l.is_direct() => l.members.values().all(can),
                    None => all,
                };
                if !ready {
                    return Err("whoever has a say here can't speak that format yet");
                }
                l.format = *to;
                Ok(None)
            }
            Act::Later { .. } => Ok(None),
            Act::Make { .. } | Act::Join(_) | Act::Device(_) | Act::DeviceGone { .. } | Act::Reset { .. } => {
                unreachable!("these were dealt with above")
            }
        }
    }

    fn take_out(&self, l: &mut List, who: &Hash, change: &Hash, by: Hash, at: i64, last: &[Last]) {
        let Some(m) = l.members.remove(who) else { return };
        for d in m.devices.keys() {
            let place = last.iter().find(|x| x.device == *d).map_or(if by == *who { u64::MAX } else { 0 }, end_after);
            l.last.insert(*d, (place, at));
            l.ends.insert(*d, *change);
        }
        // They may still have the keys that they gave up before, also those of an identity. Nothing new counts from those
        // either.
        if by != *who {
            let theirs = |d: &Hash| self.person_of(d).is_some_and(|p| l.now(&p) == *who) && !m.devices.contains_key(d);
            let old: Vec<Hash> = l.last.keys().filter(|d| theirs(d)).copied().collect();
            for d in old {
                let named = last.iter().find(|x| x.device == d).map(end_after);
                let Some(end) = l.last.get_mut(&d) else { continue };
                let place = named.unwrap_or(if end.0 == u64::MAX { 0 } else { end.0 });
                if place < end.0 {
                    *end = (place, at);
                    l.ends.insert(d, *change);
                }
            }
        }
        // Whoever is removed also knows the keys behind the links they made.
        l.invites.values_mut().filter(|i| i.by == *who).for_each(|i| i.off = Some(*change));
        l.gone.insert(*who, Gone { by, at });
        // An owner who offered the room and then left still wants the other one to have it.
        if l.offer.is_some_and(|(_, from, to)| from == *who && by != *who || to == *who) {
            l.offer = None;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use warble_crypto::hybrid::{Seed, Single};
    use warble_crypto::identity::Master;

    use warble_crypto::unpack_open;

    use super::*;
    use crate::log::FileKind;
    use crate::room::Msg;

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

    /// Reading many rooms at once comes to the same as taking in one change after the other, also when any signature is
    /// wrong, when something is missing, and when there is something that nobody was allowed to do.
    #[test]
    fn many_rooms_at_once() {
        let (o, a, b, c, bot) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &a, &b, 20);
        assert!(act(&mut m, &a, 30, bot.belongs_to(&a)));
        assert!(act(&mut m, &o, 40, Act::Role { who: a.id(), role: Role::Admin }));
        assert!(act(&mut m, &a, 50, Act::Remove { who: vec![b.id()], last: vec![], since: None }));
        let all = m.missing(&[]);
        let mut lists = vec![all.clone(), vec![], all.iter().rev().cloned().collect()];
        let wrong = o.key.sign(Use::Operation, b"something else");
        for i in 0..all.len() {
            let without = all.iter().enumerate().filter(|(n, _)| *n != i).map(|(_, c)| c.clone());
            lists.push(without.collect());
            let mut list = all.clone();
            list[i].sig = wrong.clone();
            lists.push(list);
            // The ones inside are left as they are by whoever signs the whole, so they have to be checked as well.
            let by = [&o, &a, &b, &bot].into_iter().find(|p| p.dev() == all[i].change.by).unwrap();
            let mut inner = vec![];
            match &all[i].change.act {
                Act::Make { by, device, kind } => {
                    let mut d = device.clone();
                    d.sig = wrong.clone();
                    inner.push(Act::Make { by: by.clone(), device: d, kind: kind.clone() });
                }
                Act::Join(j) => {
                    for n in 0..3 {
                        let mut j = j.clone();
                        match n {
                            0 => j.device.sig = wrong.clone(),
                            1 => j.consent = wrong.clone(),
                            _ => j.ticket[0] ^= 1,
                        }
                        inner.push(Act::Join(j));
                    }
                }
                Act::Bot { person, card, device, .. } => {
                    let yes = Box::new(wrong.clone());
                    inner.push(Act::Bot { person: person.clone(), card: card.clone(), device: device.clone(), yes });
                }
                _ => {}
            }
            for act in inner {
                let change = Change { act, ..(*all[i].change).clone() };
                let mut list = all.clone();
                list[i] = SignedChange::new(&by.key, change);
                lists.push(list);
            }
        }
        // Someone who was removed goes on.
        let mut more = all.clone();
        more.push(c.make(&m, 60, Act::Set(Setting::Name("Mine".into()))));
        more.push(b.make(&m, 60, Act::Set(Setting::Name("Mine".into()))));
        lists.push(more);
        let unknown = lists.iter().map(|l| (l.clone(), HashSet::new())).collect();
        for (list, (got, good)) in lists.into_iter().zip(Members::of_all(unknown)) {
            let mut one = Members::default();
            let all = list.len();
            one.add_all(list);
            // Which of them are worth remembering. A list in which anything was refused or is missing isn't.
            assert_eq!(good, one.len() == all);
            assert_eq!((got.len(), got.heads(), got.settled), (one.len(), one.heads(), one.settled));
            assert_eq!(format!("{:?}", got.list), format!("{:?}", one.list));
            assert_eq!(
                (got.room, got.people.len(), got.devices.len()),
                (one.room, one.people.len(), one.devices.len())
            );
        }
    }

    /// Nobody checks the signatures of changes again that are known to be good, but all others, and who may do what.
    #[test]
    fn known_signatures_are_not_checked_again() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &b, 20);
        let not_allowed = b.make(&m, 30, Act::Role { who: b.id(), role: Role::Admin });
        let mut list = m.missing(&[]);
        let (len, last) = (list.len(), list.len() - 1);
        list[last].sig = o.key.sign(Use::Operation, b"something else");
        let id = list[last].id();
        let of = |list: &[SignedChange], known: &[Hash]| {
            Members::of_all(vec![(list.to_vec(), known.iter().copied().collect())]).remove(0)
        };
        let (got, good) = of(&list, &[]);
        assert!(!good && !got.has(&id));
        let (got, good) = of(&list, &[list[0].id()]);
        assert!(!good && !got.has(&id), "another one is known");
        let (got, good) = of(&list, &[id]);
        assert!(good && got.has(&id) && got.len() == len);
        let bad = not_allowed.id();
        let list = [m.missing(&[]), vec![not_allowed]].concat();
        let (got, good) = of(&list, &[bad]);
        assert!(!good);
        assert_eq!(got.list().members[&b.id()].role, Role::Member, "a good signature allows nothing");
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
    fn whoever_was_in_only_elsewhere_is_known() {
        let (o, a, x, y) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let mut n = m.clone();
        assert!(act(&mut m, &o, 20, Act::Set(Setting::Approve(true))));
        bring(&mut n, &a, &x, 25);
        assert!(m.fallen().is_empty() && n.fallen().is_empty(), "nobody is out");
        let cut = n.clone();
        merge(&mut m, &mut n);
        assert!(m.list().waiting.contains_key(&x.id()));
        assert_eq!(m.fallen().len(), 1);
        assert!(act(&mut m, &o, 30, Act::LetIn { who: x.id(), yes: false }));
        assert_eq!(m.fallen().len(), 1, "it stays like that after the answer");
        // Whoever was out all along can't add to it, whether they were removed or never counted.
        assert!(act(&mut m, &o, 40, Act::Remove { who: vec![a.id()], last: vec![], since: None }));
        let was = m.fallen();
        let (mut by_a, mut by_x) = (cut.clone(), cut);
        bring(&mut by_a, &a, &y, 50);
        bring(&mut by_x, &x, &y, 50);
        merge(&mut m, &mut by_a);
        merge(&mut m, &mut by_x);
        assert_eq!(m.fallen(), was);
        // The same changes give the same in any order.
        let mut again = Members::default();
        again.add_all(m.missing(&[]).into_iter().rev().collect());
        assert_eq!(again.fallen(), m.fallen());
    }

    #[test]
    fn a_member_shows_only_how_they_came_in() {
        let (o, a, b, c) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let old = m.clone();
        bring(&mut m, &o, &b, 20);
        bring(&mut m, &o, &c, 30);
        let mut n = old.clone();
        for p in m.way_in(&b.dev(), &old.heads(), 50) {
            n.add_all(p);
        }
        assert!(n.list().device(&b.dev()).is_some());
        assert!(n.list().device(&c.dev()).is_none() && n.device(&c.dev()).is_none());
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

    /// Someone is let in by one and refused by another, who don't hear of each other. If the no counts, they hear of it. If
    /// nobody has let them in, they hear nothing, and if the one who did was removed, nobody looks out for them.
    #[test]
    fn whoever_was_let_in_in_vain_hears_why() {
        for gone in [false, true] {
            let (o, a, b, x) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
            let mut m = room(&o);
            bring(&mut m, &o, &a, 1);
            bring(&mut m, &o, &b, 2);
            let plain = Pal::new();
            bring(&mut m, &o, &plain, 2);
            act(&mut m, &o, 3, give(&a, Role::Admin));
            act(&mut m, &o, 4, give(&b, Role::Admin));
            act(&mut m, &o, 5, Act::Set(Setting::Approve(true)));
            let i = invite(&mut m, &o, 6, false);
            let asks = x.joining(m.room(), &i, 10);
            assert!(act(&mut m, &o, 10, asks));
            let mut there = m.clone();
            assert!(act(&mut m, &b, 20, Act::LetIn { who: x.id(), yes: false }));
            assert_eq!(m.reach(&x.dev()), Reach::Nothing);
            assert!(m.let_in_in_vain(0).is_empty());
            // A yes by someone who has no say is none.
            force(&mut m, &plain, 20, Act::LetIn { who: x.id(), yes: true });
            assert!(m.let_in_in_vain(0).is_empty());
            assert!(act(&mut m, &o, 21, Act::Set(Setting::Name("theirs to know?".into()))));
            let later = m.heads();
            assert!(act(&mut there, &a, 30, Act::LetIn { who: x.id(), yes: true }));
            let mut theirs = there.clone();
            if gone {
                assert!(act(&mut m, &o, 40, put_out(&a)));
            }
            merge(&mut m, &mut there);
            assert!(!m.list().members.contains_key(&x.id()));
            let Reach::Until(set) = m.reach(&x.dev()) else { panic!("they hear nothing") };
            assert!(gone || !set.contains(&later[0]), "what came after is not for them");
            theirs.add_all(m.missing(&[]).into_iter().filter(|c| set.contains(&c.id())).collect());
            assert!(theirs.list().device(&x.dev()).is_none(), "they know that they are out");
            let sure: Vec<bool> = m.let_in_in_vain(0).iter().map(|(_, s)| *s).collect();
            assert_eq!(sure, [!gone]);
            assert!(m.let_in_in_vain(30).is_empty());
        }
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
    fn an_offer_outlives_leaving_but_no_removal() {
        let (o, a, b) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &b, 20);
        let offer = hand(&m, &o, &a);
        assert!(act(&mut m, &o, 30, offer));
        assert!(act(&mut m, &o, 40, Act::Leave));
        let offer = m.list().offer.expect("it still stands").0;
        assert!(!act(&mut m, &b, 50, Act::TakeOver { offer, yes: true }), "it is for someone else");
        let mut n = m.clone();
        assert!(act(&mut m, &a, 60, Act::TakeOver { offer, yes: true }));
        assert_eq!((m.list().owner, m.list().role(&a.id())), (Some(a.id()), Some(Role::Owner)));
        assert!(act(&mut m, &a, 70, give(&b, Role::Admin)));
        // Whoever was offered it is gone as well.
        assert!(act(&mut n, &a, 60, Act::Leave));
        assert_eq!(n.list().offer, None);
    }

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
        assert_eq!(m.take(c, true, &mut at_once), Ok(true));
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
                    let _ = copies[copy].take(c, true, &mut at_once);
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
        // No device gets to have many, so they come from several.
        let from: Vec<Pal> = (0..9).map(|_| Pal::device(&x.master, &x.person)).collect();
        for d in &from {
            assert!(act(&mut m, &x, 13, Act::Device(Box::new(d.card.clone()))));
        }
        let earlier = m.clone();
        let junk = |n: i64| -> Vec<_> {
            (0..n).map(|i| from[i as usize % 9].make(&earlier, 15 + i, Act::Formats(vec![1]))).collect()
        };
        assert!(act(&mut m, &o, 20, Act::Remove { who: vec![x.id()], last: vec![], since: None }));
        let removal = m.heads()[0];
        assert!(m.may_bring(&a.dev(), &junk(140)));
        assert!(!m.may_bring(&x.dev(), &junk(VAIN as i64 + 1)));
        assert!(m.may_bring(&x.dev(), &junk(VAIN as i64)));
        // It may still come through someone else.
        assert_eq!(m.add_all(junk(140)).len(), 140);
        assert_eq!(m.heads().len(), 141);
        // One more may take the place of another, but there aren't more of them.
        let one = junk(1);
        let mut with = m.clone();
        with.add_all(one.clone());
        assert!(!m.may_bring(&x.dev(), &one) || with.list().vain <= m.list().vain);
        let c = o.make(&m, 300, Act::Set(Setting::Name("still here".into())));
        assert_eq!(c.change.after.len(), HEADS);
        assert_eq!(c.change.after[0], removal);
        assert_eq!(m.add_all(vec![c]).len(), 1);
        assert_eq!((m.heads().len(), m.list().settings.name.as_str()), (141 - HEADS + 1, "still here"));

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

    /// Two admins remove the same people at the same time, one pair after the other, and one of them clears what they said.
    /// Going through all of it stays quick.
    #[test]
    fn many_removed_twice_are_quick_to_go_through() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 1);
        assert!(act(&mut m, &o, 2, give(&a, Role::Admin)));
        for i in 0..40 {
            let (at, w) = (10 + 10 * i, Pal::new());
            bring(&mut m, &o, &w, at);
            let mut n = m.clone();
            assert!(act(&mut m, &o, at + 5, Act::Remove { who: vec![w.id()], last: vec![], since: None }));
            assert!(act(&mut n, &a, at + 5, Act::Remove { who: vec![w.id()], last: vec![], since: Some(0) }));
            merge(&mut m, &mut n);
            assert_eq!(m.list().cleared.len() as i64, i + 1);
        }
    }

    /// One admin removes someone while another removes the same and one more, and clears what both said.
    #[test]
    fn what_both_said_is_cleared_if_one_was_removed_elsewhere() {
        let (o, a, d, e) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 1);
        assert!(act(&mut m, &o, 2, give(&a, Role::Admin)));
        bring(&mut m, &o, &d, 3);
        bring(&mut m, &o, &e, 4);
        let mut n = m.clone();
        assert!(act(&mut m, &o, 5, Act::Remove { who: vec![d.id()], last: vec![], since: None }));
        assert!(act(&mut n, &a, 5, Act::Remove { who: vec![d.id(), e.id()], last: vec![], since: Some(0) }));
        merge(&mut m, &mut n);
        for w in [&d, &e] {
            assert!(m.list().cleared.iter().any(|c| c.0 == w.id()));
        }
    }

    /// An old copy of a device's files is put back after the device had gone on with a new key and was taken off.
    #[test]
    fn nobody_comes_back_with_an_old_key() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let [laptop, tablet, second, third, fourth] = [(); 5].map(|()| Pal::device(&a.master, &a.person));
        let key = Key::from_seed(&a.master.identity());
        let off = |d: &Pal, made| Act::DeviceGone {
            card: Signed::new(&key, Use::Gone, DeviceGone::of(&d.card.what, made)),
            last: None,
        };
        let add = |d: &Pal| Act::Device(Box::new(d.card.clone()));
        let goes_on = |m: &mut Members, old: &Pal, new: &Pal, at| {
            assert!(act(m, old, at, add(new)));
            act(m, old, at, off(old, -at));
        };
        assert!(act(&mut m, &a, 11, add(&laptop)));
        // It linked another one, which has nothing to do with this.
        assert!(act(&mut m, &laptop, 12, add(&tablet)));
        let old = m.clone();
        goes_on(&mut m, &laptop, &second, 20);
        assert!(m.came_back(&a.id()).is_empty());
        let before = m.clone();

        // Taken off, and only then back: with and without having heard that the key went on.
        assert!(act(&mut m, &a, 30, off(&second, 30)));
        for heard in [true, false] {
            let (mut here, mut there) = (m.clone(), if heard { before.clone() } else { old.clone() });
            goes_on(&mut there, &laptop, &third, 40);
            merge(&mut here, &mut there);
            for l in [&here, &there] {
                assert_eq!(l.came_back(&a.id()), [third.dev()]);
            }
            // It goes on once more.
            goes_on(&mut here, &third, &fourth, 50);
            assert_eq!(here.came_back(&a.id()), [fourth.dev()]);
            assert!(act(&mut here, &a, 60, off(&fourth, 60)));
            assert!(here.came_back(&a.id()).is_empty());
        }

        // Or they only knew the old key when they took it off.
        let mut there = before.clone();
        let mut here = old.clone();
        assert!(act(&mut here, &a, 30, off(&laptop, 30)));
        merge(&mut here, &mut there);
        for l in [&here, &there] {
            assert!(l.list().device(&second.dev()).is_none() || l.came_back(&a.id()) == [second.dev()]);
        }

        // Whoever sees both and takes the old one off only tidies up. Nor does it matter when another device goes.
        let (mut both, mut there) = (before.clone(), old.clone());
        goes_on(&mut there, &laptop, &third, 40);
        merge(&mut both, &mut there);
        let mut other = both.clone();
        assert!(act(&mut both, &a, 50, off(&second, 50)));
        assert!(both.came_back(&a.id()).is_empty());
        assert!(act(&mut other, &a, 50, off(&tablet, 50)));
        assert!(other.came_back(&a.id()).is_empty());
        let (mut apart, mut there) = (before.clone(), old.clone());
        assert!(act(&mut apart, &a, 50, off(&tablet, 50)));
        goes_on(&mut there, &laptop, &third, 50);
        merge(&mut apart, &mut there);
        assert!(apart.came_back(&a.id()).is_empty());
    }

    /// A computer that is set back to the same state at every start stays, also when another one is taken off in between. But
    /// it is out once it was taken off itself, also where the last place was taken when it came back.
    #[test]
    fn a_computer_that_is_set_back_again_and_again_stays() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let [pc, tablet] = [(); 2].map(|()| Pal::device(&a.master, &a.person));
        let key = Key::from_seed(&a.master.identity());
        let off = |d: &Pal, made| Act::DeviceGone {
            card: Signed::new(&key, Use::Gone, DeviceGone::of(&d.card.what, made)),
            last: None,
        };
        let add = |d: &Pal| Act::Device(Box::new(d.card.clone()));
        assert!(act(&mut m, &a, 11, add(&pc)));
        assert!(act(&mut m, &a, 12, add(&tablet)));
        let old = m.clone();
        let mut last = None;
        for i in 0..7 {
            let (at, new) = (20 + i, Pal::device(&a.master, &a.person));
            let mut there = old.clone();
            assert!(act(&mut there, &pc, at, add(&new)));
            act(&mut there, &pc, at, off(&pc, -at));
            merge(&mut m, &mut there);
            if i == 3 {
                assert!(act(&mut m, &a, at, off(&tablet, at)));
            }
            assert!(m.came_back(&a.id()).is_empty(), "{i}");
            assert!(m.list().device(&new.dev()).is_some(), "{i}");
            last = Some(new);
        }
        // Its own new key takes those off that were left behind, which isn't the person's doing either.
        let last = last.unwrap();
        let first = m.list().members[&a.id()].devices.keys().find(|d| **d != last.dev() && **d != a.dev()).copied();
        let card = m.list().members[&a.id()].devices[&first.unwrap()].clone();
        let card = Signed::new(&key, Use::Gone, DeviceGone::of(&card, -40));
        assert!(act(&mut m, &last, 40, Act::DeviceGone { card, last: None }));
        assert!(m.came_back(&a.id()).is_empty());

        // Now it is taken off, and then set back once more. There was no place for the new key until the old one had gone.
        assert!(act(&mut m, &a, 50, off(&last, 50)));
        let (mut there, new) = (old.clone(), Pal::device(&a.master, &a.person));
        while there.list().members[&a.id()].devices.len() < 10 {
            assert!(act(&mut there, &a, 51, add(&Pal::device(&a.master, &a.person))));
        }
        assert!(!act(&mut there, &pc, 52, add(&new)));
        act(&mut there, &pc, 52, off(&pc, -52));
        assert!(act(&mut there, &new, 53, add(&new)));
        merge(&mut m, &mut there);
        for l in [&m, &there] {
            assert!(l.list().device(&new.dev()).is_none() || l.came_back(&a.id()).contains(&new.dev()));
        }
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
            Act::Later { kind: 500, what: vec![1] },
        ];
        let form: Vec<usize> = all.iter().map(|a| pack(a).len()).collect();
        let want =
            [18467, 22422, 51, 7568, 4926, 153, 1, 51, 34571, 51, 73, 70, 50, 51, 73, 3, 3, 2, 4826, 52313, 22568, 5];
        assert_eq!(form, want);
        assert!(all.iter().enumerate().all(|(i, a)| usize::from(pack(a)[0]) == i), "a kind has moved");
        assert!(matches!(all.last(), Some(Act::Later { .. })), "older versions only know this way to add anything");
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
        assert!(act(&mut m, &o, 32, give(&b, Role::Admin)));
        assert!(!act(&mut m, &b, 32, Act::Format(60_000)), "the owner couldn't do anything here any more");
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

    /// Whoever wants to hide something from older versions puts a change before it that those don't know.
    #[test]
    fn what_a_later_version_adds_hides_nothing_from_this_one() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        bring(&mut m, &o, &x, 20);
        let mut old = m.clone();
        let later = |size| Act::Later { kind: 500, what: vec![7; size] };
        assert!(!act(&mut m, &x, 30, later(LATER + 1)), "it may not be of any size");
        assert!(act(&mut m, &x, 30, later(LATER)));
        assert!(act(&mut m, &x, 31, Act::Formats(vec![1])));
        assert!(act(&mut m, &o, 40, put_out(&x)));
        let sent = pack(&Msg::Changes(m.missing(&old.heads()).into()));
        let Ok(Msg::Changes(got)) = unpack_open::<Msg>(&sent) else { panic!("it can't be read") };
        assert!(!got.cut);
        old.add_all(got.list);
        assert_eq!(old.heads(), m.heads());
        assert!(old.list().role(&x.id()).is_none(), "they still see who was removed");
        assert!(!act(&mut m, &x, 50, later(1)), "someone who is out fills the list");
    }

    /// Nobody can fill the list with what a later version may say, whatever way they take, and everyone keeps the same.
    #[test]
    fn later_changes_have_a_limit_for_each_person() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &x, 10);
        bring(&mut m, &o, &a, 12);
        let old = m.heads();
        let big = |i: usize| Act::Later { kind: 500, what: vec![i as u8; LATER] };
        let most = LATER_ALL / LATER;
        // One after the other, also from another device of theirs.
        let mut line = m.clone();
        let phone = Pal::device(&x.master, &x.person);
        assert!(act(&mut line, &x, 20, Act::Device(Box::new(phone.card.clone()))));
        for i in 0..most {
            assert!(act(&mut line, if i % 2 == 0 { &x } else { &phone }, 30 + i as i64, big(i)));
        }
        let over = claim(&line, &phone, &line.heads(), 90, Act::Later { kind: 500, what: vec![1] });
        let next = claim(&line, &phone, &[over.id()], 91, Act::Formats(vec![1]));
        assert!(line.add_all(vec![over, next]).is_empty(), "something behind it brings it in");
        assert!(act(&mut line, &a, 92, big(0)), "the others can still say something");
        assert!(act(&mut line, &x, 93, Act::Formats(vec![1])) && act(&mut line, &o, 94, put_out(&x)));

        // From an old one, again and again, with something small here and there.
        let mut all = vec![];
        for i in 0..3 {
            let mut after = old.clone();
            for j in 0..most {
                let c = claim(&m, &x, &after, 100 + (i * most + j) as i64, big(i * most + j));
                let small = claim(&m, &x, &[c.id()], 100, Act::Formats(vec![1]));
                after = vec![if j % 3 == 0 { small.id() } else { c.id() }];
                all.extend([c, small]);
            }
        }
        let mut alone = m.clone();
        alone.add_all(all.clone());
        assert!(alone.later[&x.dev()] <= LATER_ALL + LATER);
        // Someone honest builds on one of them before hearing of the rest.
        let mut away = m.clone();
        away.add_all(all[..60].to_vec());
        assert!(act(&mut away, &a, 200, Act::Formats(vec![1])));
        let fair = away.heads();
        all.extend(away.missing(&m.heads()).into_iter().filter(|c| c.change.by == a.dev()));
        let mut ends = vec![];
        for round in 0..6 {
            let mut n = m.clone();
            mix(&mut all);
            for piece in all.chunks([1, 7, 400][round % 3]) {
                n.add_all(piece.to_vec());
            }
            for _ in 0..all.len() {
                let before = n.heads();
                n.add_all(all.clone());
                if n.heads() == before {
                    break;
                }
            }
            assert!(n.has(&fair[0]), "what an honest device did is there");
            assert!(n.later[&x.dev()] <= 2 * LATER_ALL, "what they built on, and as much again");
            ends.push((n.heads(), n.len(), format!("{:?}", n.list())));
        }
        assert!(ends.iter().all(|e| *e == ends[0]));
    }

    /// A known kind never gets a new field. What is new about it goes right before it.
    #[test]
    fn what_a_later_version_says_about_a_change_goes_before_it() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        assert!(act(&mut m, &o, 20, give(&a, Role::Admin)));
        let mut old = m.clone();
        let heads = m.heads();
        let more = claim(&m, &o, &heads, 30, Act::Later { kind: 501, what: b"why".to_vec() });
        // It may also use a field that says nothing for this kind so far.
        let past = vec![Last { device: a.dev(), place: 5, hash: Hash([7; 48]) }];
        let c = Change { past, ..(*claim(&m, &o, &[more.id()], 31, give(&a, Role::Member)).change).clone() };
        let down = SignedChange::new(&o.key, c);
        assert!(old.add_all(vec![down.clone()]).is_empty(), "nobody has it without the other one");
        assert_eq!(old.add_all(vec![down.clone(), more]).len(), 2);
        assert_eq!((old.list().role(&a.id()), old.heads()), (Some(Role::Member), vec![down.id()]));
        let c = Change {
            past: vec![Last { device: a.dev(), place: 5, hash: Hash::ZERO }],
            ..(*claim(&old, &o, &old.heads(), 40, Act::Set(Setting::Rate(64))).change).clone()
        };
        assert_eq!(old.add_all(vec![SignedChange::new(&o.key, c)]).len(), 1);
        assert_eq!(old.list().settings.rate, 64);
    }

    /// No version should ever do this, but if one does, this one has to notice.
    #[test]
    fn what_can_not_be_read_is_left_out_and_noticed() {
        let (o, a) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        let heads = m.heads();
        assert!(act(&mut m, &o, 20, Act::Set(Setting::Name("a".into()))));
        assert!(act(&mut m, &o, 30, Act::Leave));
        let sent = m.missing(&heads);
        // The last one turns into something that no version knows.
        let mut b = pack(&Msg::Changes(sent.clone().into()));
        let end = pack(&Msg::Changes(sent[..1].to_vec().into())).len() + pack(&sent[1].change).len();
        assert_eq!(b[end - 1], 6, "where it says that someone leaves");
        b[end - 1] = 99;
        let Ok(Msg::Changes(got)) = unpack_open::<Msg>(&b) else { panic!("nothing of it can be read") };
        assert!(got.cut && got.list.len() == 1);
    }

    #[test]
    fn either_side_moves_a_direct_message() {
        let (a, b, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = Members::default();
        let kind = Kind::Direct(Box::new(b.person.clone()));
        m.add_all(vec![Members::start(&a.key, kind, a.person.clone(), a.card.clone(), 0)]);
        assert!(act(&mut m, &b, 10, Act::Device(Box::new(b.card.clone()))));
        assert!(!act(&mut m, &x, 15, Act::Format(2)));
        assert!(!act(&mut m, &b, 20, Act::Format(2)), "A couldn't write any more");
        assert!(act(&mut m, &b, 21, Act::Formats(vec![1, 2])));
        assert!(!act(&mut m, &b, 22, Act::Format(2)), "A couldn't write any more");
        assert!(act(&mut m, &a, 23, Act::Formats(vec![1, 2])));
        assert!(act(&mut m, &b, 24, Act::Format(2)));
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

    fn give(who: &Pal, role: Role) -> Act {
        Act::Role { who: who.id(), role }
    }

    fn put_out(who: &Pal) -> Act {
        Act::Remove { who: vec![who.id()], last: vec![], since: None }
    }

    fn hand(m: &Members, from: &Pal, to: &Pal) -> Act {
        let said = handing(&m.room(), &Hash::ZERO, &from.id(), &to.id());
        Act::HandOver { to: to.id(), sig: Box::new(from.master.recovery().sign(Use::Handover, &said)) }
    }

    fn turn(from: &Pal, to: &Pal) -> Act {
        let sig = from.master.recovery().sign(Use::Reset, &resetting(&from.id(), &to.id()));
        to.takes_over(Reset { old: from.id(), new: to.person.clone(), sig })
    }

    fn take_off(by: &Pal, device: &Pal, made: i64) -> Act {
        let card = DeviceGone::of(&device.card.what, made);
        Act::DeviceGone { card: Signed::new(&Key::from_seed(&by.master.identity()), Use::Gone, card), last: None }
    }

    fn take(m: &mut Members, from: &Pal, to: &Pal, now: i64) {
        let offer = hand(m, from, to);
        assert!(act(m, from, now, offer));
        let offer = m.list().offer.unwrap().0;
        assert!(act(m, to, now + 1, Act::TakeOver { offer, yes: true }));
    }

    /// A change by someone with a changed app, who says they knew of this much, at any time.
    fn claim(m: &Members, by: &Pal, after: &[Hash], time: i64, act: Act) -> SignedChange {
        let after = after.to_vec();
        let (room, by, key) = (m.room(), by.dev(), &by.key);
        let (epoch, salt) = (Hash::ZERO, random());
        SignedChange::new(key, Change { room, by, after, epoch, time, ahead: 0, past: vec![], salt, act })
    }

    /// Who is in the room, with what role, and who may come in by themselves.
    fn rights(m: &Members) -> (Option<Hash>, Vec<(Hash, Role, Vec<Hash>)>) {
        let l = m.list();
        let of = |(p, m): (&Hash, &Member)| (*p, m.role, m.devices.keys().copied().collect());
        (l.owner, l.members.iter().map(of).collect())
    }

    /// What someone lost stays lost, whatever they say afterwards about when they did something and what they knew.
    #[test]
    fn what_is_lost_stays_lost() {
        let each = |how: &str| {
            let (o, a, b, x, w, f) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
            let (new, other, y) = (Pal::new(), Pal::new(), Pal::new());
            // The one who loses something, and their other device. They were the owner, or an admin.
            let was_owner = ["handed over", "reset"].contains(&how);
            let z = if was_owner { &o } else { &a };
            let phone = Pal::device(&z.master, &z.person);
            let mut m = room(&o);
            let mut points = vec![m.heads()];
            for (i, p) in [&f, &a, &b, &x].into_iter().enumerate() {
                bring(&mut m, &o, p, 10 * (i as i64 + 1));
                points.push(m.heads());
            }
            assert!(act(&mut m, z, 51, Act::Device(Box::new(phone.card.clone()))));
            assert!(act(&mut m, &o, 52, give(&a, Role::Admin)));
            assert!(act(&mut m, &o, 53, give(&b, Role::Admin)));
            points.push(m.heads());
            let link = invite(&mut m, &f, 54, false);
            points.push(m.heads());
            // W was there and left, and someone was made an admin by the one who loses something.
            let joins = w.joining(m.room(), &link, 55);
            assert!(act(&mut m, &f, 55, joins));
            assert!(act(&mut m, z, 56, give(&w, Role::Admin)));
            points.push(m.heads());
            for i in 0..3 {
                assert!(act(&mut m, &f, 60 + i, Act::Formats(vec![1, i as u16])));
                points.push(m.heads());
            }
            let (loses, by): (Act, &Pal) = match how {
                "removed" => (put_out(&a), &o),
                "demoted" => (give(&a, Role::Member), &o),
                "device off" => (take_off(&a, &phone, 100), &a),
                "reset" => (turn(&o, &new), &new),
                "left" => (Act::Leave, &a),
                _ => (Act::Leave, &o),
            };
            if how == "handed over" {
                take(&mut m, &o, &b, 100)
            } else {
                assert!(act(&mut m, by, 100, loses))
            }
            for i in 0..2 {
                assert!(act(&mut m, &f, 110 + i, Act::Formats(vec![1, i as u16])));
            }
            let fair = rights(&m);
            let thief = if how == "device off" { &phone } else { z };
            let mut tried = 0;
            for after in &points {
                for time in [i64::MIN / 4, 58, i64::MAX / 4] {
                    let card = InviteCard {
                        key: random::<32>().to_vec(),
                        answer: vec![],
                        until: i64::MAX,
                        history: false,
                        once: false,
                    };
                    let all = [
                        give(&x, Role::Admin),
                        give(&b, Role::Member),
                        give(&w, Role::Member),
                        put_out(&b),
                        put_out(&x),
                        put_out(&f),
                        put_out(&w),
                        y.joining(m.room(), &link, 57),
                        Act::Invite(card),
                        Act::Leave,
                        turn(z, &other),
                        hand(&m, z, &x),
                        Act::Set(Setting::Approve(false)),
                        Act::Set(Setting::Limit(1)),
                        Act::TurnOff(link.0),
                    ];
                    for what in all {
                        // These are theirs to decide at any time.
                        let own = matches!(what, Act::Leave | Act::Reset { .. });
                        let joins = matches!(what, Act::Join(_));
                        if own && ["device off", "demoted", "handed over"].contains(&how)
                            || matches!(how, "demoted" | "handed over") && joins
                        {
                            continue;
                        }
                        // An admin may still do these after handing the room over.
                        let may = how == "handed over"
                            && matches!(what, Act::Role { role: Role::Admin, .. } | Act::Remove { .. } | Act::Set(_));
                        if may && !matches!(&what, Act::Remove { who, .. } if who[0] == b.id()) {
                            continue;
                        }
                        let text = format!("{how}, {} known, {time}: {what:?}", m.before(after).len());
                        let mut n = m.clone();
                        let c = claim(&m, thief, after, time, what.clone());
                        let id = c.id();
                        if n.add_all(vec![c]).is_empty() {
                            continue;
                        }
                        tried += 1;
                        assert_eq!(rights(&n), fair, "{}", &text[..text.len().min(300)]);
                        // X takes what they were offered.
                        if let Act::HandOver { .. } = what {
                            let c = claim(&n, &x, &[id], time, Act::TakeOver { offer: id, yes: true });
                            if !n.add_all(vec![c]).is_empty() {
                                assert_eq!(rights(&n), fair, "{}", &text[..text.len().min(300)]);
                            }
                        }
                        // What the one who was helped goes on to do comes to nothing as well.
                        if let Act::Role { role: Role::Admin, .. } = what {
                            let c = claim(&n, &x, &[id], time, put_out(&f));
                            if !n.add_all(vec![c]).is_empty() {
                                assert_eq!(rights(&n), fair, "{}", &text[..text.len().min(300)]);
                            }
                        }
                    }
                }
            }
            println!("{how}: {tried} tries");
            assert!(tried > 50, "{how}");
        };
        std::thread::scope(|s| {
            for how in ["removed", "demoted", "handed over", "device off", "reset", "left"] {
                s.spawn(move || each(how));
            }
        });
    }

    /// Whoever still has rights can't use old dates and old knowledge to take something from someone they couldn't take it
    /// from now.
    #[test]
    fn nobody_takes_from_those_above_them() {
        for admin in [false, true] {
            let (o, a, b, x, y, z) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
            let phone = Pal::device(&z.master, &z.person);
            let mut m = room(&o);
            let mut points = vec![m.heads()];
            bring(&mut m, &o, &z, 10);
            assert!(act(&mut m, &z, 11, Act::Device(Box::new(phone.card.clone()))));
            points.push(m.heads());
            if admin {
                assert!(act(&mut m, &o, 12, give(&z, Role::Admin)));
            }
            let link = invite(&mut m, &z, 13, false);
            points.push(m.heads());
            // All of them came through the one who turns on them, and two rose later.
            for (i, p) in [&a, &b, &x].into_iter().enumerate() {
                let joins = p.joining(m.room(), &link, 20 + i as i64);
                assert!(act(&mut m, &z, 20 + i as i64, joins));
                points.push(m.heads());
            }
            assert!(act(&mut m, &o, 30, give(&a, Role::Admin)));
            assert!(act(&mut m, &a, 31, give(&b, Role::Admin)));
            points.push(m.heads());
            for i in 0..2 {
                assert!(act(&mut m, &x, 40 + i, Act::Formats(vec![1, i as u16])));
                points.push(m.heads());
            }
            let fair = rights(&m);
            for after in &points {
                for time in [i64::MIN / 4, 25, i64::MAX / 4] {
                    let all = [
                        give(&a, Role::Member),
                        put_out(&o),
                        put_out(&a),
                        put_out(&x),
                        Act::TurnOff(link.0),
                        Act::Set(Setting::Approve(true)),
                        Act::Set(Setting::Limit(1)),
                        Act::Leave,
                        turn(&z, &y),
                        take_off(&z, &phone, 15),
                    ];
                    for what in all {
                        let mut n = m.clone();
                        if n.add_all(vec![claim(&m, &z, after, time, what.clone())]).is_empty() {
                            continue;
                        }
                        let theirs = |r: (Option<Hash>, Vec<(Hash, Role, Vec<Hash>)>)| {
                            let stay = |p: &Hash| *p != z.id() && *p != y.id() && !(admin && *p == x.id());
                            (r.0, r.1.into_iter().filter(|(p, ..)| stay(p)).collect::<Vec<_>>())
                        };
                        let text = format!("admin {admin}, {} known, {time}: {what:?}", m.before(after).len());
                        assert_eq!(theirs(rights(&n)), theirs(fair.clone()), "{}", &text[..text.len().min(300)]);
                    }
                }
            }
        }
    }

    /// Everyone who lost something works together, each with any past and any date. Nothing comes of it, and it makes no
    /// difference in which order it comes.
    #[test]
    fn those_who_lost_something_get_nowhere_together() {
        let r = |n: usize| u32::from_le_bytes(random()) as usize % n;
        let rounds = std::env::var("WARBLE_RUNS").map_or(2, |n| n.parse().expect("a number"));
        for _ in 0..rounds {
            let p: Vec<Pal> = (0..9).map(|_| Pal::new()).collect();
            let [o, a, b, c, d, f, x, y, n] = &p[..] else { unreachable!() };
            let mut m = room(o);
            let mut points = vec![m.heads()];
            for (i, p) in [f, a, b, c, d, x].into_iter().enumerate() {
                bring(&mut m, if i == 0 || r(2) == 0 { o } else { f }, p, 10 * (i as i64 + 1));
                points.push(m.heads());
            }
            let link = invite(&mut m, f, 70, false);
            for p in [a, b, c] {
                assert!(act(&mut m, o, 71, give(p, Role::Admin)));
                points.push(m.heads());
            }
            assert!(act(&mut m, f, 75, Act::Formats(vec![1])));
            points.push(m.heads());
            // A is removed, B demoted, C leaves, and the owner goes on as N and hands the room to D.
            let mut losses = vec![(o, put_out(a)), (o, give(b, Role::Member)), (c, Act::Leave)];
            mix(&mut losses);
            for (by, what) in losses {
                assert!(act(&mut m, by, 80, what));
                assert!(act(&mut m, f, 81, Act::Formats(vec![1])));
                points.push(m.heads());
            }
            assert!(act(&mut m, n, 90, turn(o, n)));
            assert!(act(&mut m, f, 91, Act::Formats(vec![1])));
            take(&mut m, n, d, 95);
            assert!(act(&mut m, f, 97, Act::Formats(vec![1])));
            assert!(act(&mut m, d, 98, give(n, Role::Member)));
            let fair = rights(&m);
            assert_eq!(fair.0, Some(d.id()));
            let mut all = vec![];
            let mut bad = m.clone();
            let mut ends = points.clone();
            for _ in 0..25 {
                let by = [a, b, c, o][r(4)];
                let who = &p[r(7)];
                let what = match r(8) {
                    0 | 1 => give(who, Role::Admin),
                    2 => give(who, Role::Member),
                    3 | 4 => put_out(who),
                    5 if by.id() != b.id() => y.joining(m.room(), &link, 57),
                    6 if by.id() != o.id() => Act::Set(Setting::Approve(r(2) == 0)),
                    7 if by.id() == c.id() || by.id() == a.id() => Act::Leave,
                    _ => Act::TurnOff(link.0),
                };
                let what = claim(&m, by, &ends[r(ends.len())], [i64::MIN / 4, 50, i64::MAX / 4][r(3)], what);
                if !bad.add_all(vec![what.clone()]).is_empty() {
                    // The others go on from there.
                    ends.push(vec![what.id()]);
                    all.push(what);
                }
            }
            assert_eq!(rights(&bad), fair);
            for _ in 0..3 {
                let mut n = m.clone();
                mix(&mut all);
                n.add_all(all.clone());
                assert_eq!((n.list().events.clone(), rights(&n)), (bad.list().events.clone(), fair.clone()));
            }
        }
    }

    /// People with changed apps do anything at all, with any past and any date. There is one list, whatever the order.
    #[test]
    fn there_is_one_list_whatever_anyone_does() {
        let r = |n: usize| u32::from_le_bytes(random()) as usize % n;
        let rounds = std::env::var("WARBLE_RUNS").map_or(3, |n| n.parse().expect("a number"));
        for _ in 0..rounds {
            let p: Vec<Pal> = (0..7).map(|_| Pal::new()).collect();
            let phones: Vec<Pal> = p.iter().take(3).map(|p| Pal::device(&p.master, &p.person)).collect();
            let mut m = room(&p[0]);
            for (i, x) in p.iter().enumerate().take(5).skip(1) {
                bring(&mut m, &p[0], x, 10 * i as i64);
            }
            let links = [invite(&mut m, &p[1], 60, false), invite(&mut m, &p[2], 61, true)];
            for (i, d) in phones.iter().enumerate() {
                assert!(act(&mut m, &p[i], 65, Act::Device(Box::new(d.card.clone()))));
            }
            assert!(act(&mut m, &p[0], 66, give(&p[1], Role::Admin)));
            let mut all: Vec<SignedChange> = m.missing(&[]);
            let mut offers: Vec<(Hash, usize)> = vec![];
            for _ in 0..40 {
                let known: Vec<Hash> = all.iter().map(SignedChange::id).collect();
                let after: BTreeSet<Hash> =
                    (0..1 + r(3)).map(|_| known[known.len() - 1 - r(known.len().min(25))]).collect();
                let by = if r(4) == 0 { &phones[r(3)] } else { &p[r(7)] };
                let who = r(7);
                let what = match r(15) {
                    0..3 => give(&p[who], if r(3) > 0 { Role::Admin } else { Role::Member }),
                    3 | 4 => put_out(&p[who]),
                    5 => p[5 + r(2)].joining(m.room(), &links[r(2)], r(200) as i64),
                    6 => Act::Set(
                        [Setting::Approve(true), Setting::Approve(false), Setting::History(false), Setting::Limit(4)]
                            [r(4)]
                        .clone(),
                    ),
                    7 => Act::Leave,
                    8 => {
                        let (from, to) = (r(3), r(7));
                        if from == to { Act::Formats(vec![1]) } else { turn(&p[from], &p[to]) }
                    }
                    9 => take_off(&p[r(3)], &phones[r(3)], r(200) as i64),
                    10 | 11 if !offers.is_empty() => Act::TakeOver { offer: offers[r(offers.len())].0, yes: r(4) > 0 },
                    10..13 => hand(&m, by, &p[who]),
                    13 => Act::TurnOff(links[r(2)].0),
                    _ => Act::LetIn { who: p[who].id(), yes: r(2) == 0 },
                };
                let (by, after) = match &what {
                    Act::TakeOver { offer, .. } if r(3) > 0 => {
                        (&p[offers.iter().find(|o| o.0 == *offer).unwrap().1], BTreeSet::from([*offer]))
                    }
                    _ => (by, after),
                };
                let offered = matches!(what, Act::HandOver { .. });
                let c = claim(&m, by, &after.into_iter().collect::<Vec<_>>(), r(300) as i64, what);
                if !m.add_all(vec![c.clone()]).is_empty() {
                    if offered {
                        offers.push((c.id(), who));
                    }
                    all.push(c);
                }
            }
            let l = m.list();
            let owners: Vec<_> = l.members.iter().filter(|(_, m)| m.role == Role::Owner).collect();
            assert!(owners.len() <= 1 && owners.iter().all(|(p, _)| l.owner == Some(**p)), "{owners:?}");
            for _ in 0..4 {
                let mut n = Members::default();
                mix(&mut all);
                for piece in all.chunks(1 + r(all.len())) {
                    n.add_all(piece.to_vec());
                }
                // What came too early comes again.
                for _ in 0..all.len() {
                    if n.add_all(all.clone()).is_empty() {
                        break;
                    }
                }
                assert_eq!(n.heads(), m.heads());
                assert_eq!(format!("{:?}", n.list()), format!("{:?}", m.list()));
            }
        }
    }

    /// Keys that someone gave up before are still theirs, so a removal ends what they can say with those, too.
    #[test]
    fn a_removal_ends_all_keys_of_a_person() {
        let (o, a, new) = (Pal::new(), Pal::new(), Pal::new());
        let old = Pal::device(&a.master, &a.person);
        let lost = Pal::device(&a.master, &a.person);
        let mut m = room(&o);
        bring(&mut m, &o, &a, 10);
        for d in [&old, &lost] {
            assert!(act(&mut m, &a, 11, Act::Device(Box::new(d.card.clone()))));
        }
        let end = |m: &Members, d: &Pal| m.list().last[&d.dev()].0;
        // It goes on with a new key, and what comes from the old one still counts.
        assert!(act(&mut m, &a, 20, take_off(&a, &old, -20)));
        assert_eq!(end(&m, &old), u64::MAX);
        // Someone else passes a card on and says that nothing counts. Only the person can say that.
        let n = take_off(&a, &lost, 30);
        let Act::DeviceGone { card, .. } = n.clone() else { unreachable!() };
        let place = |place, hash| Some(Last { device: lost.dev(), place, hash });
        let mut passed = m.clone();
        assert!(act(&mut passed, &o, 31, Act::DeviceGone { card: card.clone(), last: place(0, Hash::ZERO) }));
        assert_eq!(end(&passed, &lost), u64::MAX);
        assert!(act(&mut passed, &a, 32, Act::DeviceGone { card: card.clone(), last: place(7, Hash([1; 48])) }));
        assert_eq!(end(&passed, &lost), 8);
        assert!(act(&mut m, &a, 33, Act::DeviceGone { card, last: place(0, Hash::ZERO) }));
        assert_eq!(end(&m, &lost), 0, "nothing was ever said with it");
        // They go on as someone else, and then they are removed.
        assert!(act(&mut m, &new, 40, turn(&a, &new)));
        assert_eq!(end(&m, &a), u64::MAX);
        let named = vec![Last { device: a.dev(), place: 4, hash: Hash([1; 48]) }];
        assert!(act(&mut m, &o, 50, Act::Remove { who: vec![new.id()], last: named, since: None }));
        assert_eq!((end(&m, &a), end(&m, &old), end(&m, &lost), end(&m, &new)), (5, 0, 0, 0));
    }

    /// Loose ends that came first are no reason not to hear of a removal that builds on others.
    #[test]
    fn loose_ends_hold_back_no_removal() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &x, 10);
        bring(&mut m, &o, &a, 12);
        let old = m.heads();
        let (mut at_o, mut at_a) = (m.clone(), m.clone());
        let ends = |t: i64| (0..FORKS as i64).map(|i| claim(&m, &x, &old, t + i, Act::Formats(vec![1]))).collect();
        at_a.add_all(ends(20));
        let base = claim(&m, &x, &old, 50, Act::Formats(vec![1]));
        let late = (0..3).map(|i| claim(&m, &x, &[base.id()], 60 + i, Act::Formats(vec![1])));
        let late: Vec<_> = late.collect();
        at_o.add_all(vec![base]);
        at_o.add_all(late);
        assert!(act(&mut at_o, &o, 100, put_out(&x)));
        assert_eq!(at_o.list().role(&x.id()), None);
        at_a.add_all(at_o.missing(&at_a.heads()));
        assert_eq!(at_a.list().role(&x.id()), None);
        // More of them change nothing, and both end up with the same.
        assert!(act(&mut at_a, &a, 200, Act::Formats(vec![1])));
        at_a.add_all(ends(220));
        at_a.add_all(at_o.missing(&at_a.heads()));
        at_o.add_all(at_a.missing(&at_o.heads()));
        assert_eq!(at_a.list().role(&x.id()), None);
        assert_eq!(at_a.list().fingerprint(), at_o.list().fingerprint());
    }

    /// Whoever left can't say once more that they leave, to vouch for what they did in between.
    #[test]
    fn leaving_twice_vouches_for_nothing() {
        let (o, a, c, f, x) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        for (i, p) in [&a, &c, &f, &x].into_iter().enumerate() {
            bring(&mut m, &o, p, 10 * i as i64);
        }
        assert!(act(&mut m, &o, 50, give(&c, Role::Admin)));
        assert!(act(&mut m, &a, 51, Act::Formats(vec![1])));
        let old = m.heads();
        assert!(act(&mut m, &c, 60, Act::Leave));
        // Nobody else may do anything afterwards.
        let quiet = m.clone();
        assert!(act(&mut m, &o, 61, Act::Formats(vec![1])));
        let out = claim(&m, &c, &old, 55, put_out(&x));
        let friend = claim(&m, &c, &[out.id()], 56, give(&f, Role::Admin));
        let bye = claim(&m, &c, &[friend.id()], 57, Act::Leave);
        for m in [quiet, m] {
            for more in [vec![out.clone(), friend.clone()], vec![out.clone(), friend.clone(), bye.clone()]] {
                let mut m = m.clone();
                m.add_all(more);
                let role = |p: &Pal| m.list().role(&p.id());
                assert_eq!((role(&c), role(&x), role(&f)), (None, Some(Role::Member), Some(Role::Member)));
            }
        }
    }

    /// A changed app makes very many changes from one point. Only a few stay, the same ones for everyone, and the next one
    /// takes no longer than the first.
    #[test]
    fn nobody_branches_off_without_end() {
        let (o, a, x) = (Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &x, 10);
        bring(&mut m, &o, &a, 12);
        let mut all: Vec<SignedChange> = (0..60).map(|i| x.make(&m, 20 + i, Act::Formats(vec![1]))).collect();
        // Some of them have another one after them, and someone honest was away at the time.
        for i in 0..5 {
            let more = claim(&m, &x, &[all[i].id()], 90, Act::Formats(vec![1]));
            all.push(more);
        }
        let mut away = m.clone();
        for i in 0..40 {
            assert!(!act(&mut away, &a, 30 + i, Act::Set(Setting::Name("no".into()))));
            assert!(act(&mut away, &a, 30 + i, Act::Formats(vec![1, i as u16])));
        }
        let (fair, theirs) = (away.heads(), away.missing(&m.heads()));
        assert_eq!(theirs.len(), 40);
        all.extend(theirs);
        let mut ends = vec![];
        for round in 0..6 {
            let mut n = m.clone();
            mix(&mut all);
            for piece in all.chunks([1, 7, 200][round % 3]) {
                n.add_all(piece.to_vec());
            }
            for _ in 0..all.len() {
                let before = n.heads();
                n.add_all(all.clone());
                if n.heads() == before {
                    break;
                }
            }
            assert!(n.has(&fair[0]), "what an honest device did is there");
            assert_eq!(n.heads().len(), FORKS + 1);
            ends.push((n.heads(), n.len(), format!("{:?}", n.list())));
        }
        assert!(ends.iter().all(|e| *e == ends[0]));
    }

    /// How long it takes to work out the list of a big room. Run it with `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "it only measures"]
    fn how_long_a_big_room_takes() {
        let (o, x) = (Pal::new(), Pal::new());
        let mut m = room(&o);
        bring(&mut m, &o, &x, 10);
        assert!(act(&mut m, &o, 11, Act::Set(Setting::Limit(0))));
        for i in 0..198 {
            bring(&mut m, if i % 2 == 0 { &o } else { &x }, &Pal::new(), 20 + i);
        }
        let old = m.heads();
        for n in [0, 1000, 2000] {
            while m.len() < 403 + n {
                assert!(act(&mut m, &x, 300, Act::Formats(vec![1])));
            }
            let t = std::time::Instant::now();
            for _ in 0..10 {
                m.settle();
            }
            println!("{} changes: {:?} each time", m.len(), t.elapsed() / 10);
        }
        let all: Vec<_> = (0..1600).map(|i| claim(&m, &x, &old, 400 + i, Act::Formats(vec![1, i as u16]))).collect();
        let t = std::time::Instant::now();
        for c in all {
            // Without the check that tests do each time.
            let _ = m.take(c, false, &mut at_once);
            m.trim(&mut vec![]);
            if !m.settled {
                m.settle();
            }
        }
        println!("1600 from one old point: {:?}, {} loose ends", t.elapsed(), m.heads().len());
    }

    /// Newcomers that had to be approved, history that was turned off, and someone who was removed: a helper who is still in
    /// the room can't get around any of it by not knowing.
    #[test]
    fn a_helper_gets_nobody_around_a_decision() {
        let (o, a, b, f, x, y) = (Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        for (i, p) in [&f, &a, &b, &x].into_iter().enumerate() {
            bring(&mut m, &o, p, 10 * (i as i64 + 1));
        }
        for p in [&a, &b] {
            assert!(act(&mut m, &o, 50, give(p, Role::Admin)));
        }
        let link = invite(&mut m, &a, 55, false);
        let old = m.heads();
        let wait = |m: &mut Members, now: i64| {
            for i in 0..3 {
                assert!(act(m, &f, now + i, Act::Formats(vec![1, i as u16])));
            }
        };
        wait(&mut m, 60);
        assert!(act(&mut m, &o, 100, Act::Set(Setting::Approve(true))));
        assert!(act(&mut m, &o, 101, Act::Set(Setting::History(false))));
        assert!(act(&mut m, &b, 102, put_out(&x)));
        wait(&mut m, 110);
        let fair = rights(&m);
        let from = m.list().members[&f.id()].from.ms;
        for time in [i64::MIN / 4, 57, i64::MAX / 4] {
            let mut n = m.clone();
            let unlock = Act::Unlock { who: f.id(), from: i64::MIN };
            let all = [y.joining(m.room(), &link, 56), unlock, give(&x, Role::Admin), x.joining(m.room(), &link, 56)];
            for what in all {
                n.add_all(vec![claim(&m, &a, &old, time, what)]);
                assert_eq!(rights(&n), fair);
                assert_eq!(n.list().members[&f.id()].from.ms, from);
            }
            assert!(n.list().waiting.contains_key(&y.id()), "an admin decides");
        }
    }

    /// The owner hands the room over, and then to someone else as if that had been first. The others built on the first.
    #[test]
    fn a_room_goes_to_one_person() {
        let (o, a, f, x) = (Pal::new(), Pal::new(), Pal::new(), Pal::new());
        let mut m = room(&o);
        for (i, p) in [&f, &a, &x].into_iter().enumerate() {
            bring(&mut m, &o, p, 10 * (i as i64 + 1));
        }
        let mut n = m.clone();
        take(&mut m, &o, &a, 100);
        assert!(act(&mut m, &f, 110, Act::Formats(vec![1])));
        let fair = rights(&m);
        take(&mut n, &o, &x, 41);
        // Friends that came in later have no say.
        for i in 0..3 {
            bring(&mut n, &o, &Pal::new(), 50 + i);
        }
        merge(&mut m, &mut n);
        assert_eq!(m.list().owner, fair.0);
        assert_eq!(m.list().role(&x.id()), Some(Role::Member));
        assert_eq!(m.list().members.values().filter(|m| m.role == Role::Owner).count(), 1);
    }
}
