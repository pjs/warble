// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a person's own devices keep in common: their name, rooms, direct messages, blocks and read marks. It lives in a
//! small group of just those devices, and the newest value of each name counts.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use warble_crypto::hybrid::Use;
use warble_crypto::{Hash, pack, unpack};
use warble_sync::cards::{DeviceCard, DeviceGone, Signed};
use warble_sync::log::{Moment, Profile, What};
use warble_sync::members::{Act, Did, Icon, Kind};
use warble_sync::room::Room;
use warble_sync::store::OpKind;

use crate::api::{Event, Pick, Tell};
use crate::node::{Node, cx};
use crate::{Res, files};

#[derive(Default)]
pub struct Keeps(BTreeMap<String, (Moment, Option<Vec<u8>>)>);

impl Keeps {
    pub fn get<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        unpack(self.0.get(name)?.1.as_ref()?).ok()
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|(_, v)| v.is_some())
    }

    /// Everything under names that start like this, with the rest of the name.
    pub fn all<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a str, &'a [u8])> {
        let from = self.0.range(prefix.to_owned()..);
        from.map_while(move |(k, (_, v))| Some((k.strip_prefix(prefix)?, v)))
            .filter_map(|(k, v)| Some((k, v.as_deref()?)))
    }

    fn put(&mut self, name: &str, at: Moment, value: Option<Vec<u8>>) -> bool {
        if self.0.get(name).is_some_and(|(t, _)| *t >= at) {
            return false;
        }
        self.0.insert(name.to_owned(), (at, value));
        true
    }

    pub fn snapshot(&self) -> Vec<(String, Moment, Option<Vec<u8>>)> {
        self.0.iter().map(|(k, (t, v))| (k.clone(), *t, v.clone())).collect()
    }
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
        for op in self.store.of_kind(p.room.n, OpKind::Keep)? {
            if let Some(What::Keep { name, value }) = op.what {
                self.keeps.put(&name, op.link.at, value);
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
        let value = value.map(pack);
        if self.keeps.0.get(name).is_some_and(|(_, v)| *v == value) || (value.is_none() && !self.keeps.has(name)) {
            return Ok(());
        }
        let own = self.account.own;
        self.say(&own, &What::Keep { name: name.to_owned(), value: value.clone() })?;
        let at = self.places[&own].room.newest();
        self.keeps.put(name, at, value);
        self.dirty.record = true;
        self.after_keep(name)
    }

    /// Another device of this person noted something.
    pub fn take_keep(&mut self, name: &str, at: Moment, value: Option<Vec<u8>>) -> Res {
        if self.keeps.put(name, at, value) {
            self.dirty.record = true;
            self.after_keep(name)?;
        }
        Ok(())
    }

    /// Takes in what a friend's copy says.
    pub fn take_copied(&mut self, list: Vec<(String, Moment, Option<Vec<u8>>)>) -> Res {
        for (name, at, value) in list {
            if self.keeps.put(&name, at, value.clone()) {
                self.store.set(&format!("copied {name}"), &(at, value))?;
                self.after_keep(&name)?;
            }
        }
        Ok(())
    }

    fn after_keep(&mut self, name: &str) -> Res {
        let (kind, rest) = name.split_once('/').unwrap_or((name, ""));
        match kind {
            "me" => {
                self.dirty.me = true;
                self.dirty.everyone = true;
                self.spread_profile(None)?;
            }
            "read" => {
                if let (Some(room), Some(at)) = (hash(rest), self.keeps.get::<Moment>(name))
                    && let Some(p) = self.places.get(&room)
                    && self.store.set_seen_until(p.room.n, at)? > 0
                {
                    self.dirty.chats.insert(room);
                }
            }
            "block" => {
                self.dirty.peers = true;
                self.dirty.everyone = true;
                self.dirty.requests = true;
                self.dirty.chats.extend(self.places.keys());
            }
            "verified" | "name" => self.dirty.everyone = true,
            "tell" => self.dirty.rooms.extend(hash(rest)),
            "link" => self.dirty.doors = true,
            "holds" => {
                self.dirty.me = true;
                self.tell_holder()?;
            }
            "left" => {
                // Another device left a room, so this one does too.
                if let Some(room) = hash(rest)
                    && self.keeps.get::<bool>(name) == Some(true)
                    && self.places.contains_key(&room)
                {
                    self.drop_place(&room)?;
                }
            }
            _ => {}
        }
        Ok(())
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
            Pick::Data(b) => Icon::File(files::seal_bytes(&self.dir, &b, "picture.png")?),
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

    /// Tells the rooms what this person is called, if they don't know yet.
    pub fn spread_profile(&mut self, only: Option<&Hash>) -> Res {
        let mine = self.mine();
        if mine.name.is_empty() {
            return Ok(());
        }
        let new = Profile { name: mine.name, face: mine.face, nick: false };
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            let p = &self.places[&id];
            let known = p.room.own_profile(&self.me.id) == Some(&new);
            if !known && only.is_none_or(|o| *o == id) && p.kind != Kind::Own && p.room.is_member(&self.me) {
                self.go_by(&id, new.clone())?;
            }
        }
        Ok(())
    }

    /// What someone is told about in a room.
    pub fn tells(&self, room: &Hash) -> Tell {
        self.keeps.get(&format!("tell/{}", room.hex())).unwrap_or_default()
    }

    /// Makes sure that every device of this person is in every place.
    pub fn after_own_list(&mut self) -> Res {
        let own = self.account.own;
        let Some(list) = self.list(&own) else { return Ok(()) };
        let Some(m) = list.members.get(&self.me.id) else { return Ok(()) };
        if !m.devices.contains_key(&self.me.device) {
            // It goes on with a new key, or it isn't on the list yet.
            if self.new_key || !list.last.contains_key(&self.me.device) {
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
        let (Some(own), Some(list)) = (self.list(&self.account.own), self.list(id)) else { return };
        let there = list.members.get(&self.me.id).map(|m| &m.devices);
        let Some(there) = there.filter(|d| d.contains_key(&self.me.device) && !self.new_key) else { return };
        for mut c in self.own_cards() {
            let d = c.what.id();
            if there.get(&d).is_some_and(|o| o.version >= c.what.version) {
                continue;
            }
            if let Some((_, at)) = list.last.get(&d).filter(|(_, at)| *at >= c.what.made) {
                // It went when this person left or was removed, and an old card doesn't bring it back, because anyone could
                // show one. A device that was taken off by itself stays off.
                let off = list.events.iter().any(|e| matches!(e.did, Did::DeviceGone { device, .. } if device == d));
                let Some(s) = self.secrets().ok().filter(|_| !off) else { continue };
                c = Signed::new(&s.key(), Use::Device, DeviceCard { made: self.now.max(at + 1), ..c.what });
            }
            if let Err(e) = self.act(id, Act::Device(Box::new(c))) {
                tracing::debug!("another device of this person can't be added: {e}");
            }
        }
        // One that was taken off while nobody here knew of it.
        for d in there.keys().filter(|d| own.last.contains_key(*d) && own.device(d).is_none()) {
            let Ok(s) = self.secrets() else { return };
            let card = DeviceGone { person: self.me.id, device: *d, made: self.now };
            let _ = self.act(id, Act::DeviceGone { card: Signed::new(&s.key(), Use::Device, card), last: None });
        }
    }

    /// Whether this device's own key took itself off the list of a room. This device didn't, or it would have another key
    /// by now, so another copy of its files has gone on with a new one: a clone, or what an old disk image replaced.
    pub fn is_retired(&self, room: &Hash) -> bool {
        let Some(p) = self.places.get(room) else { return false };
        let me = self.me.device;
        let list = p.room.list();
        let gone = |d: &Did| matches!(d, Did::DeviceGone { device, .. } if *device == me);
        list.device(&me).is_none()
            && list.members.contains_key(&self.me.id)
            && list
                .events
                .iter()
                .rfind(|e| gone(&e.did))
                .is_some_and(|e| p.room.members().get(&e.id).is_some_and(|c| c.change.by == me))
    }

    /// Takes a room off this device, with everything in it.
    pub fn drop_place(&mut self, id: &Hash) -> Res {
        if let Some(p) = self.places.remove(id) {
            let who = p.with(&self.me.id);
            self.drop_files_of(p.room.n)?;
            p.room.forget(cx!(self))?;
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
        let cx = warble_sync::room::Cx { store, me, now };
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
