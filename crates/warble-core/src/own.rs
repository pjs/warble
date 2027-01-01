// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a person's own devices keep in common: their name, rooms, direct messages, blocks and read marks. It lives in a
//! small group of just those devices, and the newest value of each name counts.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use warble_crypto::hybrid::{Key, Seed, Use};
use warble_crypto::{Hash, pack, unpack_open, unpack_start};
use warble_net::Former;
use warble_sync::cards::{DeviceCard, DeviceGone, Signed};
use warble_sync::log::{Link, Moment, Named, Profile, What};
use warble_sync::members::{Act, Icon, Kind};
use warble_sync::room::Room;
use warble_sync::store::{OpKind, StoreError};

use crate::account::Trace;
use crate::api::{Event, Pick, Tell};
use crate::away::Says;
use crate::node::{Known, Node, cx, ticks};
use crate::people::clean;
use crate::{Res, files};

const DAY: i64 = 86_400_000;

/// Who may know this device only under the keys that it had before.
pub const FORMER: &str = "former keys";

#[derive(Serialize, Deserialize)]
pub struct Before {
    /// What it found others by.
    trace: Trace,
    /// The device itself and its key, if that changed as well.
    device: Option<(Hash, Seed)>,
    at: i64,
    who: Vec<Hash>,
}

#[derive(Default)]
pub struct Keeps(BTreeMap<String, (Moment, Option<Vec<u8>>)>);

impl Keeps {
    /// Another device of this person can have a newer version and note more than this one knows. That is lost once this
    /// one writes the same note, so what matters to newer versions needs a name of its own.
    pub fn get<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        unpack_open(self.0.get(name)?.1.as_ref()?).ok()
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|(_, v)| v.is_some())
    }

    /// Whether anything was ever noted under this name, even if it was taken back.
    pub fn was_set(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// Everything under names that start like this, with the rest of the name.
    pub fn all<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a [u8])> {
        let from = self.0.range(prefix.to_owned()..);
        from.map_while(move |(k, (_, v))| Some((k.strip_prefix(prefix)?, v)))
            .filter_map(|(k, v)| Some((k, v.as_deref()?)))
    }

    /// What this person has read in a room, on any device.
    pub fn mark(&self, room: &Hash) -> Option<ReadMark> {
        ReadMark::read(self.0.get(&read_name(room))?.1.as_ref()?)
    }

    /// When something was noted last.
    fn at(&self, name: &str) -> Option<Moment> {
        self.0.get(name).map(|(t, _)| *t)
    }

    fn put(&mut self, name: &str, at: Moment, value: Option<Vec<u8>>) -> bool {
        // What was read on one device and what was read on another both count, whichever was noted later.
        if name.starts_with("read/")
            && let Some((t, Some(old))) = self.0.get(name)
            && let Some(old_mark) = ReadMark::read(old)
            && let Some(mark) = value.as_ref().and_then(|v| ReadMark::read(v))
        {
            let both = old_mark.with(&mark).pack();
            let (at, new) = (at.max(*t), both != *old);
            self.0.insert(name.to_owned(), (at, Some(both)));
            return new;
        }
        // Two devices may note something in the same millisecond. Then what is noted decides, so that both take the same.
        if self.0.get(name).is_some_and(|(t, v)| (t, v) >= (&at, &value)) {
            return false;
        }
        self.0.insert(name.to_owned(), (at, value));
        true
    }

    pub fn snapshot(&self) -> Vec<(String, Moment, Option<Vec<u8>>)> {
        self.0.iter().map(|(k, (t, v))| (k.clone(), *t, v.clone())).collect()
    }
}

/// The note that someone has written their recovery code down.
pub const CODE_SAVED: &str = "code saved";

/// Under which name what someone says about themselves is kept.
pub const STATUS: &str = "status";

pub fn read_name(room: &Hash) -> String {
    format!("read/{}", room.hex())
}

/// How far someone has read in a room.
///
/// A date alone doesn't tell: what was written by someone without a connection gets here later than what was read already.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadMark {
    pub at: Moment,
    /// How many places of each device's chain were there. Versions from before this don't say.
    pub ends: Option<BTreeMap<[u8; 8], u64>>,
}

impl ReadMark {
    /// So much of a device's name is enough to tell it from the others in a room.
    pub fn short(device: &Hash) -> [u8; 8] {
        device.0[..8].try_into().expect("a hash is longer")
    }

    /// Older versions read the moment, and leave alone what comes after it.
    pub fn pack(&self) -> Vec<u8> {
        let mut out = pack(&self.at);
        out.extend(self.ends.as_ref().map(pack).unwrap_or_default());
        out
    }

    pub fn read(b: &[u8]) -> Option<Self> {
        let (at, rest) = unpack_start(b).ok()?;
        Some(Self { at, ends: unpack_open(rest).ok() })
    }

    /// Whether this was read.
    pub fn has(&self, l: &Link) -> bool {
        let there = |e: &BTreeMap<_, u64>| e.get(&Self::short(&l.by)).is_some_and(|n| l.place < *n);
        l.at <= self.at && self.ends.as_ref().is_none_or(there)
    }

    pub fn with(mut self, other: &Self) -> Self {
        self.at = self.at.max(other.at);
        for (d, n) in other.ends.iter().flatten() {
            let old = self.ends.get_or_insert_default().entry(*d).or_default();
            *old = (*old).max(*n);
        }
        self
    }
}

/// Where one's own devices note what they are called and what they run on. Nobody else hears of it.
fn machine_name(d: &Hash) -> String {
    format!("device/{}", d.hex())
}

/// The name and picture a person goes by everywhere.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mine {
    pub name: String,
    pub face: Icon,
}

pub fn hash(hex: &str) -> Option<Hash> {
    let b = data_encoding::HEXLOWER.decode(hex.as_bytes()).ok()?;
    Some(Hash(b.try_into().ok()?))
}

impl Node {
    pub fn load_keeps(&mut self) -> Res {
        let own = self.account.own;
        let Some(p) = self.places.get(&own) else { return Ok(()) };
        // Which note says how things are, and which ones it has replaced.
        let mut last: HashMap<String, Hash> = HashMap::new();
        let mut marks: HashMap<String, (Vec<Hash>, Option<Vec<u8>>)> = HashMap::new();
        for op in self.store.of_kind(p.room.n, OpKind::Keep)? {
            if let Some(What::Keep { name, value }) = op.what {
                if name.starts_with("read/") {
                    let all = marks.entry(name.clone()).or_default();
                    all.0.push(op.hash);
                    all.1.clone_from(&value);
                    self.keeps.put(&name, op.link.at, value);
                    continue;
                }
                if self.keeps.put(&name, op.link.at, value) {
                    self.outdated.extend(last.insert(name, op.hash));
                } else if self.keeps.at(&name) > Some(op.link.at) {
                    self.outdated.push(op.hash);
                }
            }
        }
        // What was read adds up, so the older notes go only if the newest one says all of it by itself.
        for (name, (mut all, newest)) in marks {
            all.pop();
            if self.keeps.0.get(&name).is_some_and(|(_, v)| *v == newest) {
                self.outdated.extend(all);
            }
        }
        // What came from a friend's copy is kept beside it, because it was never said here.
        for (name, (at, value)) in self.store.all::<(Moment, Option<Vec<u8>>)>("copied ")? {
            let name = name.strip_prefix("copied ").unwrap_or(&name).to_owned();
            self.keeps.put(&name, at, value);
        }
        Ok(())
    }

    /// Notes something for all devices of this person.
    pub fn keep<T: Serialize>(&mut self, name: &str, value: Option<&T>) -> Res {
        self.keep_packed(name, value.map(pack))
    }

    pub fn keep_packed(&mut self, name: &str, value: Option<Vec<u8>>) -> Res {
        if self.keeps.0.get(name).is_some_and(|(_, v)| *v == value) || (value.is_none() && !self.keeps.has(name)) {
            return Ok(());
        }
        let own = self.account.own;
        self.say(&own, &What::Keep { name: name.to_owned(), value: value.clone() })?;
        let at = self.places[&own].room.newest();
        self.keeps.put(name, at, value);
        self.dirty.record = true;
        self.after_keep(name, Says { by: self.me.device, place: None })
    }

    /// Tells this person's other devices what this one is called.
    pub fn note_machine(&mut self) {
        let ready = |p: &crate::node::Place| p.room.is_in() && p.rests.is_none_or(|t| t <= std::time::Instant::now());
        if !self.places.get(&self.account.own).is_some_and(ready) {
            return;
        }
        if self.account.bot.is_none() {
            let m = (self.machine.name.clone(), self.machine.system.clone());
            if let Err(e) = self.keep(&machine_name(&self.me.device), Some(&m)) {
                tracing::debug!("the other devices don't hear what this one is called: {e}");
            }
        }
    }

    /// What one of this person's devices is called, and what it runs on.
    pub fn machine_of(&self, d: &Hash) -> Option<(String, String)> {
        self.keeps.get(&machine_name(d))
    }

    /// Another device of this person noted something.
    pub fn take_keep(&mut self, name: &str, at: Moment, value: Option<Vec<u8>>, told: Says) -> Res {
        self.read_elsewhere(name, value.as_deref())?;
        if self.keeps.put(name, at, value) {
            self.dirty.record = true;
            self.after_keep(name, told)?;
        }
        Ok(())
    }

    /// Another device of this person has read this much, if that is what the note is about.
    fn read_elsewhere(&mut self, name: &str, value: Option<&[u8]>) -> Res {
        let Some(room) = name.strip_prefix("read/").and_then(hash) else { return Ok(()) };
        let Some(mark) = value.and_then(ReadMark::read) else { return Ok(()) };
        let Some(n) = self.places.get(&room).map(|p| p.room.n) else { return Ok(()) };
        let all = self.store.all_unseen(n)?;
        let some: Vec<Hash> = all.iter().filter(|o| mark.has(&o.link)).map(|o| o.hash).collect();
        if !some.is_empty() {
            let whole = some.len() == all.len();
            let all = some;
            if whole {
                self.set_all_read(&room, i64::MAX)?;
            } else {
                self.store.together(|| self.store.set_seen(n, &all))?;
            }
            self.dirty.chats.insert(room);
            self.tell(Event::ReadElsewhere(all));
        }
        Ok(())
    }

    /// Gives another device of this person all notes at once, before it gets anything else. They would come with the history
    /// of their own group as well, but side by side with that of every room. After years that takes a while, and until then
    /// everything would be new to that device, and nobody blocked.
    pub fn give_notes(&mut self, d: &Hash) -> Res {
        let list = self.list(&self.account.own);
        if list.is_none_or(|l| l.members.get(&self.me.id).is_none_or(|m| !m.devices.contains_key(d))) {
            return Ok(());
        }
        // What was read here in the last moments is one of them.
        self.tell_marks(|_| true);
        let mut notes = self.keeps.snapshot();
        for (name, _, value) in &mut notes {
            if let Some(room) = name.strip_prefix("read/").and_then(hash)
                && value.as_deref().and_then(ReadMark::read).is_some_and(|m| m.ends.is_none())
                && self.places.contains_key(&room)
            {
                // An older version noted only the date, which doesn't tell a device that was off what it missed.
                *value = Some(self.seen_of(&room)?.pack());
            }
        }
        self.send(d, &crate::wire::Wire::Keeps(notes));
        Ok(())
    }

    /// Takes in what a friend's copy says, or another device of this person. `by` is the device that it is from.
    pub fn take_copied(&mut self, list: Vec<(String, Moment, Option<Vec<u8>>)>, by: Hash) -> Res {
        let mut new = vec![];
        for (name, at, value) in list {
            self.read_elsewhere(&name, value.as_deref())?;
            if self.keeps.put(&name, at, value) {
                new.push(name);
            }
        }
        self.store.together(|| -> Res {
            for name in &new {
                // With what was read here before, which the new note may not say.
                self.store.set(&format!("copied {name}"), &self.keeps.0[name])?;
            }
            Ok(())
        })?;
        new.iter().try_for_each(|name| self.after_keep(name, Says { by, place: None }))
    }

    pub fn after_keep(&mut self, name: &str, told: Says) -> Res {
        let (kind, rest) = name.split_once('/').unwrap_or((name, ""));
        match kind {
            CODE_SAVED | "device" => self.dirty.me = true,
            "me" => {
                self.dirty.me = true;
                self.dirty.everyone = true;
                self.spread_profile(None)?;
            }
            STATUS => self.show_status(),
            "declined" => hash(rest).map_or(Ok(()), |room| self.turn_down(&room))?,
            "block" => {
                self.dirty.peers = true;
                self.dirty.everyone = true;
                self.dirty.requests = true;
                self.dirty.chats.extend(self.places.keys());
                if let Some(who) = hash(rest) {
                    self.hub.hush(&who, self.is_blocked(&who) || self.is_hushed(&who));
                }
            }
            "hush" => {
                if let Some(who) = hash(rest) {
                    self.hub.hush(&who, self.is_blocked(&who) || self.is_hushed(&who));
                    self.dirty.people.insert(who);
                }
            }
            "quiet" => self.dirty.people.extend(hash(rest)),
            "verified" | "same" | "name" => self.dirty.everyone = true,
            "tell" => self.dirty.rooms.extend(hash(rest)),
            "link" => self.dirty.doors = true,
            "holds" => {
                self.dirty.me = true;
                self.tell_holder()?;
            }
            "left" => {
                // Another device took a room off all of them.
                if let Some(room) = hash(rest)
                    && self.keeps.get::<i64>(name).is_some()
                {
                    self.put_away(&room, told)?;
                }
            }
            "undeleted" => hash(rest).map_or(Ok(()), |room| self.was_undeleted(&room))?,
            _ => {}
        }
        Ok(())
    }

    /// Whoever came back with nothing but the recovery code is called what others know them by, until they say more.
    pub fn recall_name(&mut self, p: &Named) -> Res {
        if p.profile.nick || p.profile.name.is_empty() || self.keeps.has("me") {
            return Ok(());
        }
        let mine = Mine { name: clean(&p.profile.name, 32), face: p.profile.face.clone() };
        self.take_copied(vec![("me".into(), p.at, Some(pack(&mine)))], p.by)
    }

    pub fn mine(&self) -> Mine {
        self.keeps.get("me").unwrap_or_else(|| Mine { name: String::new(), face: Icon::Letter })
    }

    /// Turns a picture someone picked into something that can be shared.
    pub fn icon(&self, p: Pick, old: Icon) -> Res<Icon> {
        Ok(match p {
            Pick::Letter => Icon::Letter,
            Pick::Preset(n) => Icon::Preset(n),
            Pick::Same => old,
            Pick::Data(b) => Icon::File(files::seal_picture(&self.dir, &b, "picture.png")?),
        })
    }

    pub fn set_mine(&mut self, name: Option<String>, face: Pick) -> Res {
        let old = self.mine();
        let face = self.icon(face, old.face)?;
        if let Icon::File(f) = &face {
            self.own_file(f)?;
        }
        self.keep("me", Some(&Mine { name: name.unwrap_or(old.name), face }))
    }

    /// Tells the rooms what this person is called, if not everyone there knows it yet.
    pub fn spread_profile(&mut self, only: Option<&Hash>) -> Res {
        let mine = self.mine();
        if mine.name.is_empty() {
            return Ok(());
        }
        let new = Profile { name: mine.name, face: mine.face, nick: false };
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            let p = &self.places[&id];
            if only.is_some_and(|o| *o != id) || p.kind == Kind::Own || !p.room.is_member(&self.me) {
                continue;
            }
            // Only those who were there know what this device said at the door, so it says it to everyone once more.
            let mut say = p.room.unsaid_by(&self.me.device);
            say.retain(|x| x.nick || *x == new);
            if say.iter().all(|x| x.nick) && p.room.own_profile(&self.me.id) != Some(&new) {
                say.push(new.clone());
            }
            for x in say {
                self.go_by(&id, x)?;
            }
        }
        Ok(())
    }

    /// What someone has chosen to be told about in a room.
    pub fn told(&self, room: &Hash) -> Option<Tell> {
        self.keeps.get(&format!("tell/{}", room.hex()))
    }

    /// What someone is told about in a room.
    pub fn tells(&self, room: &Hash) -> Tell {
        self.told(room).unwrap_or(self.usual)
    }

    /// Whether this device was taken off its person's own list.
    pub fn has_left(&self) -> bool {
        let list = self.list(&self.account.own);
        list.is_some_and(|l| l.members.get(&self.me.id).is_some_and(|m| !m.devices.contains_key(&self.me.device)))
    }

    /// Makes sure that every device of this person is in every place.
    pub fn after_own_list(&mut self) -> Res {
        // It took itself out, and is about to become a bot.
        if self.turns {
            return Ok(());
        }
        let own = self.account.own;
        let Some(list) = self.list(&own) else { return Ok(()) };
        let Some(m) = list.members.get(&self.me.id) else { return Ok(()) };
        if !m.devices.contains_key(&self.me.device) {
            // It isn't on the list yet.
            if !list.last.contains_key(&self.me.device) {
                return Ok(());
            }
            if self.is_retired(&own) {
                return self.needs_new_key();
            }
            // Another device removed this one.
            self.tell(Event::TakenOff);
            return self.signed_out();
        }
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            self.bring_devices(&id);
        }
        self.dirty.me = true;
        Ok(())
    }

    /// Makes the list of a room agree with this person's own list of devices.
    pub fn bring_devices(&mut self, id: &Hash) {
        let Some(list) = self.list(id) else { return };
        let there = list.members.get(&self.me.id).map(|m| &m.devices);
        let Some(there) = there.filter(|d| d.contains_key(&self.me.device) && !self.moved_on) else { return };
        for mut c in self.own_cards() {
            let d = c.what.id();
            if there.get(&d).is_some_and(|o| o.version >= c.what.version) {
                continue;
            }
            if let Some((_, at)) = list.last.get(&d).filter(|(_, at)| *at >= c.what.made) {
                // It went when this person left or was removed, and an old card doesn't bring it back, because anyone could
                // show one. A device that was taken off by itself stays off.
                let Some(s) = self.secrets().ok().filter(|_| !list.off.contains_key(&d)) else { continue };
                c = Signed::new(&s.key(), Use::Device, DeviceCard { made: self.now.max(at + 1), ..c.what });
            }
            if let Err(e) = self.act(id, Act::Device(Box::new(c))) {
                tracing::debug!("another device of this person can't be added: {e}");
            }
        }
        // One that was taken off while nobody here knew of it, or before this person came here. Whoever has it could bring
        // it in otherwise.
        let own = self.list(&self.account.own).map(|l| l.off.keys().copied().collect::<Vec<_>>()).unwrap_or_default();
        for d in own.iter().filter(|d| there.contains_key(d) || !list.off.contains_key(d)) {
            let Some(card) = self.off_in(&self.account.own, d).map(|(c, _)| c.clone()) else { continue };
            let _ = self.act(id, Act::DeviceGone { card, last: None });
        }
    }

    /// The card that took one of this person's devices off in a room, and whether it only goes on with a new key.
    fn off_in(&self, room: &Hash, device: &Hash) -> Option<(&Signed<DeviceGone>, bool)> {
        let r = &self.places.get(room)?.room;
        let off = r.list().off.get(device)?;
        let card = r.members().gone_card(&off.change)?;
        (card.what.person == self.me.id).then_some((card, off.moved))
    }

    /// The same, if it was really taken away.
    fn removed_in(&self, room: &Hash, device: &Hash) -> Option<&Signed<DeviceGone>> {
        self.off_in(room, device).filter(|o| !o.1).map(|o| o.0)
    }

    /// Whoever is away while this device changes its address, or `all` of its keys, knows only the old ones. This device
    /// keeps those, together with the ones from before, until each of them has heard of the new ones, and calls them with
    /// the old ones until then. Devices that `who` leaves out aren't called with any old keys from now on.
    pub fn formers_with(&self, all: bool, who: impl Fn(&Known) -> bool) -> Vec<Before> {
        let mut list = self.formers();
        list.iter_mut().for_each(|f| f.who.retain(|d| self.known.get(d).is_some_and(&who)));
        let who = self.known.iter().filter(|(_, k)| k.dial && who(k)).map(|(d, _)| *d).collect();
        let device = all.then(|| (self.me.device, self.account.device.clone()));
        list.push(Before { trace: self.account.trace(), device, at: self.now, who });
        list
    }

    fn formers(&self) -> Vec<Before> {
        let all: Vec<Before> = self.store.get(FORMER).ok().flatten().unwrap_or_default();
        // The oldest come first, and each needs what comes after it.
        let over = |f: &Before| f.who.is_empty() || self.now - f.at >= 30 * 86_400_000;
        all.into_iter().skip_while(over).collect()
    }

    fn keep_formers(&self, all: &Vec<Before>) -> Res {
        if all.is_empty() {
            self.store.unset(FORMER)?;
        } else {
            self.store.set(FORMER, all)?;
        }
        Ok(())
    }

    /// Lets go of old keys that nobody needs any more, or that are too old, or that this version can't read.
    pub fn tidy_formers(&self) -> Res {
        match self.store.get::<Vec<Before>>(FORMER) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => self.keep_formers(&self.formers()),
            Err(StoreError::Damaged) => Ok(self.store.unset(FORMER)?),
            Err(e) => Err(e.into()),
        }
    }

    /// The devices that may not know the keys of this one, each with those that they do know.
    pub fn former(&self) -> HashMap<Hash, Former> {
        let all = self.formers();
        // Someone who was away through more than one change knows the first of them. A device that only had another address
        // then was still what it was until the next time that all of its keys changed.
        let mut out = HashMap::new();
        let mut device = None;
        for f in all.iter().rev() {
            if let Some((d, s)) = &f.device {
                device = Some((*d, Arc::new(Key::from_seed(s))));
            }
            let me = device.as_ref().map_or(self.me.device, |(d, _)| *d);
            for d in &f.who {
                let Some(k) = self.known.get(d) else { continue };
                let ties = f.trace.finder.ties(d, &k.card.inbox, None, self.gave_tag(&me, d));
                out.insert(*d, Former { address: f.trace.address, device: device.clone(), ties });
            }
        }
        out
    }

    /// A device has let this one in under its new keys, so it knows those.
    pub fn knows_address(&mut self, device: &Hash) -> Res {
        let mut all = self.formers();
        if !all.iter().any(|f| f.who.contains(device)) {
            return Ok(());
        }
        all.iter_mut().for_each(|f| f.who.retain(|d| d != device));
        self.keep_formers(&all)?;
        self.tidy_formers()?;
        self.net.set_former(&self.former());
        Ok(())
    }

    /// Whether this person removed a device of theirs, as far as this device knows.
    pub fn is_off(&self, device: &Hash) -> bool {
        self.places.keys().any(|id| self.removed_in(id, device).is_some())
    }

    /// Whether someone took one of their devices away, as far as any of the rooms here knows. One that only goes on with a
    /// new key doesn't count.
    pub fn is_taken_off(&self, who: &Hash, device: &Hash) -> bool {
        self.places.values().any(|p| {
            let off = p.room.list().off.get(device).filter(|o| !o.moved);
            off.and_then(|o| p.room.members().gone_card(&o.change)).is_some_and(|c| c.what.person == *who)
        })
    }

    /// When devices of someone went, or `device` alone: those that went on with a new key if `moved`, and those that were taken
    /// away if not. That is by the clock of whoever took them away, because the dates in a list can be pulled ahead.
    fn went<'a>(&'a self, who: &'a Hash, device: Option<&'a Hash>, moved: bool) -> impl Iterator<Item = i64> + 'a {
        self.places.values().flat_map(move |p| {
            let l = p.room.list();
            let all = l.off.iter().filter(move |(d, o)| o.moved == moved && device.is_none_or(|x| x == *d));
            all.filter_map(move |(d, o)| {
                let card = &p.room.members().gone_card(&o.change).filter(|c| c.what.person == *who)?.what;
                let (_, at) = l.last.get(d)?;
                Some(if moved { *at } else { card.made.min(*at) })
            })
        })
    }

    /// When a device went on with a new key, if it did.
    pub fn moved_at(&self, who: &Hash, device: &Hash) -> Option<i64> {
        self.went(who, Some(device), true).min()
    }

    /// Whether someone took one of their devices away after another went on with a new key, or shortly before, because their
    /// clocks differ. Both may be the same device.
    pub fn removed_since(&self, who: &Hash, moved: i64) -> bool {
        self.went(who, None, false).any(|at| at.saturating_add(DAY) >= moved)
    }

    /// Whether the old key of a device that went on with a new one no longer speaks for its person. It does for a day,
    /// unless they took away a device meanwhile. It can't be told from here which new key belongs to which old one.
    pub fn is_left_behind(&self, who: &Hash, device: &Hash) -> bool {
        self.moved_at(who, device).is_some_and(|at| !(0..DAY).contains(&(self.now - at)) || self.removed_since(who, at))
    }

    /// Whether someone's device no longer speaks for them, as far as any of the rooms here knows: they took it away, it went
    /// on with a new key, or they gave up the identity that it has.
    pub fn is_out(&self, who: &Hash, device: &Hash) -> bool {
        self.is_taken_off(who, device) || self.is_left_behind(who, device) || self.is_given_up(who)
    }

    fn is_given_up(&self, who: &Hash) -> bool {
        self.places.values().any(|p| p.room.list().resets.contains_key(who))
    }

    /// Whether a device no longer spoke for its person when it wrote something, by what it says about the time. The old key of
    /// one that went on with a new key gave the date of that itself, so what it wrote after any device was taken away
    /// doesn't count either.
    pub fn wrote_too_late(&self, who: &Hash, device: &Hash, at: i64) -> bool {
        let moved = self.moved_at(who, device);
        let late = moved.is_some_and(|t| at > t || self.went(who, None, false).any(|r| at > r));
        late || self.is_taken_off(who, device) || self.is_given_up(who)
    }

    /// Like `is_out`, for a device that this one may have a link to. For a while it still gets one, to hear what happened.
    pub fn is_shut_out(&self, d: &Hash) -> bool {
        self.known.get(d).is_some_and(|k| self.is_out(&k.person, d))
    }

    /// Takes one of this person's devices off the list of a room, or makes sure that it never gets on it.
    pub fn take_off(&mut self, room: &Hash, card: Signed<DeviceGone>) -> Res {
        let done = self.removed_in(room, &card.what.device()).is_some();
        let Some(p) = self.places.get(room).filter(|_| !done) else { return Ok(()) };
        // It came too late for this person's own list, and never counts there.
        if *room == self.account.own && !p.room.members().brought(&card.what).is_empty() {
            return Ok(());
        }
        let last = p.room.last_of(&self.me, &[self.me.id]).into_iter().find(|l| l.device == card.what.device());
        self.act(room, Act::DeviceGone { card, last }).map(|_| ())
    }

    /// A device that this person removed in one room is removed everywhere, and first of all from their own list. After a
    /// recovery the new device has a list of its own that never had the lost one on it, so the rooms have to tell. Says
    /// whether it was this device, which is signed out then. So it is when this person went on as someone new, because it
    /// may be the one that was stolen.
    pub fn heed_removals(&mut self, room: &Hash) -> Res<bool> {
        let Some(p) = self.places.get(room).filter(|_| !self.moved_on && !self.turns) else { return Ok(false) };
        if p.room.list().resets.contains_key(&self.me.id) {
            self.was_reset()?;
            return Ok(true);
        }
        let stays = self.was_off_too_late();
        // With a locked identity, this waits until it is open, and asks for that only once.
        if stays && !self.doors.new_key_due {
            self.needs_new_key()?;
            if self.moved_on {
                return Ok(true);
            }
        }
        // The files of a device are put back, and it goes on with a new key after it was taken off under another one.
        for d in self.places[room].room.members().came_back(&self.me.id) {
            if d == self.me.device {
                self.tell(Event::TakenOff);
                self.signed_out()?;
                return Ok(true);
            }
            if let Err(e) = self.remove_device(&d) {
                tracing::debug!("a device that came back stays for now: {e}");
            }
        }
        let off: Vec<Hash> = self.places[room].room.list().off.keys().copied().collect();
        let own = self.account.own;
        for d in off {
            let Some(card) = self.removed_in(room, &d).cloned() else { continue };
            if d == self.me.device {
                if stays || self.own_list_tells(room, &card.what) {
                    continue;
                }
                self.tell(Event::TakenOff);
                self.signed_out()?;
                return Ok(true);
            }
            if *room != own {
                self.take_off(&own, card)?;
            }
        }
        Ok(false)
    }

    /// Whether this device is off the list of a room because of a removal that came too late for this person's own list.
    /// There, two devices had taken each other off, and this is the one that stays. Nobody comes back to a list with the
    /// same key, so this device needs a new one.
    fn was_off_too_late(&self) -> bool {
        let (me, own) = (self.me.device, self.account.own);
        let Some(mine) = self.places.get(&own).filter(|p| p.room.list().device(&me).is_some()) else { return false };
        let knows = |c: &Signed<DeviceGone>| !mine.room.members().brought(&c.what).is_empty();
        self.places.keys().any(|id| *id != own && self.removed_in(id, &me).is_some_and(knows))
    }

    /// Another device of this person has only passed on that this one was removed. It knows that from their own list, so
    /// this one hears it there as well, and only there whether it counts.
    fn own_list_tells(&self, room: &Hash, card: &DeviceGone) -> bool {
        let Some(mine) = self.list(&self.account.own) else { return false };
        let all = self.places[room].room.members().brought(card);
        *room != self.account.own
            && mine.device(&self.me.device).is_some()
            && all.iter().all(|(by, first)| !first && mine.device(by).is_some())
    }

    /// This person went on as someone new, so the identity here counts nowhere any more.
    pub fn was_reset(&mut self) -> Res {
        self.tell(Event::WasReset);
        self.signed_out()
    }

    /// Whether this device's own key took itself off the list of a room. This device didn't, or it would have another key
    /// by now, so another copy of its files has gone on with a new one: a clone, or what an old disk image replaced.
    pub fn is_retired(&self, room: &Hash) -> bool {
        let me = self.me.device;
        let there = self.list(room).is_some_and(|l| l.device(&me).is_none() && l.members.contains_key(&self.me.id));
        there && self.off_in(room, &me).is_some_and(|o| o.1)
    }

    /// Takes a room off this device, with everything in it.
    pub fn drop_place(&mut self, id: &Hash) -> Res {
        if self.calls.is_in(id) {
            self.leave_voice();
        }
        self.stop_looking(id);
        self.say_bye(id)?;
        if let Some(p) = self.places.remove(id) {
            let who = p.with(&self.me.id);
            self.drop_files_of(p.room.n)?;
            p.room.forget(cx!(self))?;
            self.store.unset(&crate::chat::lines(id))?;
            self.store.unset(&crate::people::to_mark(id))?;
            self.store.unset(&crate::chat::reading(id))?;
            self.reading.remove(id);
            self.to_mark.remove(id);
            self.sent_rooms.remove(id);
            self.tell(Event::RoomGone(who.unwrap_or(*id)));
            self.dirty.peers = true;
            self.dirty.everyone = true;
            self.dirty.requests = true;
            self.dirty.record = true;
        }
        Ok(())
    }

    /// Starts the group of this person's own devices.
    pub fn start_own(store: &warble_sync::store::Store, me: &warble_sync::room::Me, now: i64) -> Res<Hash> {
        let cx = warble_sync::room::Cx { store, me, now, tick: ticks() };
        Ok(Room::create(cx, Kind::Own)?.id)
    }

    /// Two devices of one person each had a group of their own, as after a recovery. The one with the lower name goes on.
    pub fn join_own(&mut self, new: &Hash) -> Res {
        let old = self.account.own;
        for d in self.linked_in(new) {
            self.send(&d, &crate::wire::Wire::Keeps(self.keeps.snapshot()));
        }
        if *new > old {
            return self.drop_place(new);
        }
        for (name, at, value) in self.keeps.snapshot() {
            self.store.set(&format!("copied {name}"), &(at, value))?;
        }
        self.account.own = *new;
        self.account.save(&self.store)?;
        self.drop_place(&old)?;
        // The other group may not know yet which devices were removed.
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            if self.heed_removals(&id)? {
                return Ok(());
            }
        }
        self.dirty.me = true;
        Ok(())
    }

    pub fn own_devices(&self) -> usize {
        self.list(&self.account.own).and_then(|l| l.members.get(&self.me.id).map(|m| m.devices.len())).unwrap_or(1)
    }

    /// Forgets what this device can no longer read, so that it is welcomed anew.
    pub fn begin_again(&mut self, id: &Hash) -> Res {
        let cx = cx!(self);
        if let Some(p) = self.places.get_mut(id) {
            p.room.begin_again(cx)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(by: u8, place: u64, ms: i64, tick: u32) -> Link {
        let at = Moment { ms, tick };
        let [room, prev, epoch, body] = [Hash::ZERO; 4];
        Link { room, by: Hash([by; 48]), place, prev, epoch, at, ahead: 0, body }
    }

    fn mark(ms: i64, ends: &[(u8, u64)]) -> ReadMark {
        let ends = ends.iter().map(|(d, n)| ([*d; 8], *n)).collect();
        ReadMark { at: Moment { ms, tick: 1 }, ends: Some(ends) }
    }

    #[test]
    fn a_read_mark_knows_what_came_later() {
        let m = mark(10, &[(1, 3)]);
        assert!(m.has(&link(1, 2, 10, 1)));
        assert!(!m.has(&link(1, 2, 10, 2)), "it is newer");
        assert!(!m.has(&link(1, 3, 9, 0)), "it has an earlier date, but it wasn't there yet");
        assert!(!m.has(&link(2, 0, 9, 0)), "nothing of this device was there");
    }

    #[test]
    fn versions_read_the_marks_of_each_other() {
        let m = mark(10, &[(1, 3), (2, 7)]);
        assert_eq!(ReadMark::read(&m.pack()), Some(m.clone()));
        assert_eq!(unpack_open::<Moment>(&m.pack()).unwrap(), m.at);
        let old = ReadMark::read(&pack(&m.at)).unwrap();
        assert_eq!(old, ReadMark { at: m.at, ends: None });
        assert!(old.has(&link(9, 99, 10, 1)) && !old.has(&link(9, 99, 10, 2)));
    }

    /// Two devices that note something at the very same moment hear of it in a different order, and end up the same.
    #[test]
    fn two_notes_of_one_moment() {
        let at = Moment { ms: 5, tick: 1 };
        for (a, b) in [(Some(vec![1]), Some(vec![2])), (Some(vec![1]), None)] {
            let (mut one, mut other) = (Keeps::default(), Keeps::default());
            assert!(one.put("x", at, a.clone()) && other.put("x", at, b.clone()));
            assert!(one.put("x", at, b.clone()) != other.put("x", at, a.clone()), "one of them gives way");
            assert_eq!(one.snapshot(), other.snapshot());
            assert!(!one.put("x", at, a) && !one.put("x", at, b), "and it stays so");
        }
    }

    /// Two devices that were apart have each read something else. Whichever says so last, both count.
    #[test]
    fn read_marks_add_up() {
        let (a, b) = (mark(10, &[(1, 3), (2, 1)]), mark(20, &[(1, 2), (3, 4)]));
        let both = mark(20, &[(1, 3), (2, 1), (3, 4)]);
        let room = Hash([5; 48]);
        for (first, last) in [(&a, &b), (&b, &a)] {
            for times in [[1, 2], [2, 1]] {
                let mut k = Keeps::default();
                for (m, ms) in [first, last].into_iter().zip(times) {
                    k.put(&read_name(&room), Moment { ms, tick: 0 }, Some(m.pack()));
                }
                assert_eq!(k.mark(&room), Some(both.clone()));
            }
        }
    }
}
