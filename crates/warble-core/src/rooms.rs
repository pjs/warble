// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Doing what someone asks for, and how a room looks.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use tracing::debug;
use warble_crypto::Hash;
use warble_crypto::hybrid::Use;
use warble_crypto::identity::Master;
use warble_sync::cards::{DeviceCard, DeviceGone, Signed};
use warble_sync::log::{FileRef, Profile, What};
use warble_sync::members::{Act, DEVICES, Icon, Kind, List, Reset, Role, Setting, Settings, handing, resetting};
use warble_sync::room::{Cx, Room, RoomError};

use crate::account::{self, Account, Kept, Secrets};
use crate::api::{Cmd, Event, InviteView, Opens, Pick, Put, RoomSet, RoomView};
use crate::bots::TURNS;
use crate::node::{End, Leaves, Node, OUT, PAGE, Place, clock, cx};
use crate::own::{CODE_SAVED, FORMER};
use crate::people::{by_name, clean, room_name};
use crate::wire::Want;
use crate::{Fail, Res, files};

/// How long the identity keys stay open once the lock was opened. It covers the thing that asked for it, no more.
const OPEN: Duration = Duration::from_secs(60);
/// How long a device that goes on with other keys waits for the others to hear it.
const LAST_WORDS: Duration = Duration::from_secs(10);

impl Node {
    pub fn command(&mut self, c: Cmd) -> Res {
        match c {
            Cmd::Still(s) => self.still = Some(s),
            // These only make sense while nobody is signed in.
            Cmd::Finish { .. } | Cmd::Recover(_) | Cmd::LinkHere(_) => {
                return Err("someone is signed in already".into());
            }
            Cmd::Restore { path, secret } => self.bring_back(path, secret),
            Cmd::RunBot(code) => return self.become_bot(code),
            Cmd::Name(n) => self.set_mine(Some(clean(&n, 32)), Pick::Same)?,
            Cmd::Face(f) => self.set_mine(None, f)?,
            Cmd::Status { text, until } => self.set_status(text, until)?,
            Cmd::Words => {
                let s = self.secrets()?;
                let m = s.master.as_ref().ok_or("the words were written down, and exist only there")?;
                self.tell(Event::Words(m.words()));
            }
            Cmd::WordsSaved(with) => self.words_saved(with.as_ref())?,
            Cmd::Unlock(with) => {
                let s = self.kept.open(Some(&with));
                self.tell(Event::Unlocked(s.is_some()));
                self.open = s.map(|s| (s, Instant::now() + OPEN));
            }
            Cmd::Lock => self.open = None,
            Cmd::LinkOther => self.link_other()?,
            Cmd::LinkDigits(d) => self.link_digits(d),
            Cmd::StopLinking => {
                self.stop_linking();
                self.stop_turning();
            }
            Cmd::KeepDevice(d) => self.store.set(&format!("device {}", d.hex()), &clock())?,
            Cmd::RemoveDevice(d) => self.remove_device(&d)?,
            Cmd::NewAddress => self.new_address()?,
            Cmd::NewIdentity(words) => self.new_identity(&words)?,
            Cmd::Export { path, history, pass } => self.export(path, history, pass)?,
            Cmd::Weigh => self.weigh()?,

            Cmd::MakeRoom { name, icon } => {
                let name = clean(&name, 48);
                if name.is_empty() {
                    return Err("a room needs a name".into());
                }
                let r = Room::create(cx!(self), Kind::Room)?;
                let id = self.add_place(r);
                self.act(&id, Act::Set(Setting::Name(name)))?;
                self.set_icon(&id, icon)?;
                for c in self.own_cards() {
                    let _ = self.act(&id, Act::Device(Box::new(c)));
                }
                self.keep(&format!("room/{}", id.hex()), Some(&true))?;
                self.greet(&id)?;
                self.tell(Event::Joining(id, crate::api::Joining::In(id)));
            }
            Cmd::ReadInvite(text) => self.read_invite(&text),
            Cmd::HoldInvite(link) => crate::doors::hold_invite(&self.store, link)?,
            Cmd::Join { link, name } => self.join(&link, name)?,
            Cmd::LookIn(link) => self.look_in(crate::links::RoomLink::read(&link).ok_or("that is not an invite link")?),
            Cmd::StopJoining(room) => self.stop_joining(&room),
            Cmd::LeaveRoom { room, delete } => self.leave_room(&room, delete)?,
            Cmd::DeleteRoom(room) => {
                let id = self.chat_room(&room).ok_or("there is no such room")?;
                let at = self.left_at(&id).max(self.now);
                self.keep(&format!("left/{}", id.hex()), Some(&at))?;
                self.drop_place(&id)?;
            }
            Cmd::Room { room, what } => {
                let s = match what {
                    RoomSet::Icon(p) => return self.set_icon(&room, p),
                    RoomSet::Name(n) => Setting::Name(clean(&n, 48)),
                    RoomSet::Rate(r) => Setting::Rate(r.clamp(16, 256)),
                    RoomSet::Relays(b) => Setting::Relays(b),
                    RoomSet::Relay(r) => Setting::Relay(r.trim().to_owned()),
                    RoomSet::History(b) => Setting::History(b),
                    RoomSet::Limit(n) => Setting::Limit(n),
                    RoomSet::Approve(b) => Setting::Approve(b),
                };
                self.act(&room, Act::Set(s))?;
            }
            Cmd::Nick { room, name, face } => {
                let old = self.places.get(&room).and_then(|p| p.room.nick(&self.me.id));
                let old = old.map_or(Icon::Letter, |p| p.face.clone());
                let face = self.icon(face, old)?;
                if let Icon::File(f) = &face {
                    self.own_file(f)?;
                }
                self.go_by(&room, Profile { name: clean(&name, 32), face, nick: true })?;
                self.dirty.rooms.insert(room);
            }
            Cmd::Notify { room, what } => {
                self.keep(&format!("tell/{}", room.hex()), Some(&what))?;
                self.dirty.rooms.insert(room);
            }
            Cmd::Usually(what) => {
                if std::mem::replace(&mut self.usual, what) != what {
                    self.dirty.rooms.extend(self.places.keys());
                }
            }
            Cmd::SetRole { room, who, role } => {
                self.act(&room, Act::Role { who, role })?;
            }
            Cmd::HandOver { room, who, words } => {
                let Some(m) = Master::from_words(&words).ok().filter(|m| m.person().id() == self.me.id) else {
                    self.tell(Event::Offered(false));
                    return Ok(());
                };
                let epoch = self.places.get(&room).and_then(|p| p.room.epoch()).unwrap_or(Hash::ZERO);
                let sig = m.recovery().sign(Use::Handover, &handing(&room, &epoch, &self.me.id, &who));
                self.act(&room, Act::HandOver { to: who, sig: Box::new(sig) })?;
                self.tell(Event::Offered(true));
            }
            Cmd::TakeOver { room, yes } => {
                let offer = self.list(&room).and_then(|l| l.offer).ok_or("nobody offers this room")?;
                // Whoever takes it back later than it was accepted undoes all that the new owner did since then.
                if !yes && offer.1 == self.me.id && !self.meets_someone(&room) {
                    return Err("nobody else of this room is here".into());
                }
                self.act(&room, Act::TakeOver { offer: offer.0, yes })?;
            }
            Cmd::Invite { room, history } => self.invite(&room, history)?,
            Cmd::TurnOff { room, invite } => {
                self.act(&room, Act::TurnOff(invite))?;
            }
            Cmd::LetIn { room, who, yes } => {
                self.act(&room, Act::LetIn { who, yes })?;
            }
            Cmd::Remove { room, who, since } => {
                // Someone else may have removed them a moment ago. What they said goes all the same.
                if let Some(s) = since
                    && self.clear_left(&room, &who, s)?
                {
                    return Ok(());
                }
                let last = self.places.get(&room).map(|p| p.room.last_of(&self.me, &who)).unwrap_or_default();
                self.act(&room, Act::Remove { who, last, since })?;
                if let Some(p) = self.places.get_mut(&room) {
                    p.flooder = None;
                }
            }
            Cmd::ShareHistory { room, who, from } => {
                self.act(&room, Act::Unlock { who, from })?;
            }
            Cmd::AddEmoji { room, name, png } => {
                let file = files::seal_picture(&self.dir, &png, &format!("{name}.png"))?;
                self.own_file(&file)?;
                self.act(&room, Act::Emoji { name: clean(&name, 32), file })?;
            }
            Cmd::DeleteEmoji { room, name } => {
                let was = self.list(&room).and_then(|l| Some(l.emoji.get(&name)?.0.clone()));
                self.act(&room, Act::NoEmoji(name.clone()))?;
                self.emoji_gone.extend(was.map(|f| (room, name, f)));
                // No more than that can be offered on the screen at once.
                while self.emoji_gone.len() > 3 {
                    self.emoji_gone.pop_front();
                }
            }
            Cmd::RestoreEmoji { room, name } => {
                let at = self.emoji_gone.iter().rposition(|(r, n, _)| *r == room && *n == name);
                if let Some((_, _, file)) = at.and_then(|i| self.emoji_gone.remove(i)) {
                    self.act(&room, Act::Emoji { name, file })?;
                }
            }
            Cmd::SafetyNumber(who) => self.safety_number(&who),
            Cmd::TestRelay(url) => self.test_relay(url),

            Cmd::MyLink => self.my_link()?,
            Cmd::NewDmLink => self.new_dm_link()?,
            Cmd::ReadDmLink(text) => self.read_dm_link(&text),
            Cmd::Knock { link, text } => self.write_to(&link, text)?,
            Cmd::Direct(who) => {
                self.direct(&who)?;
                self.dirty.people.insert(who);
            }
            Cmd::Request { who, yes } => self.answer_request(&who, yes)?,
            Cmd::Block { who, yes } => {
                self.keep(&format!("block/{}", who.hex()), yes.then_some(&true))?;
                if yes {
                    self.cut_off(&who);
                } else {
                    // The block went on from who they were before, and those aren't on the list by themselves.
                    for old in self.was(&who) {
                        self.keep::<bool>(&format!("block/{}", old.hex()), None)?;
                    }
                }
            }
            Cmd::Verified { who, yes } => {
                self.keep(&format!("verified/{}", who.hex()), yes.then_some(&true))?;
            }
            Cmd::SameName(who) => {
                let names = self.same_names(&who);
                self.keep(&format!("same/{}", who.hex()), Some(&names))?;
            }
            Cmd::StreamVolume { who, percent } => {
                self.store.set(&format!("stream {}", who.hex()), &percent.min(100))?;
                self.dirty.people.insert(who);
            }
            Cmd::Volume { who, percent } => {
                self.store.set(&format!("volume {}", who.hex()), &percent.min(200))?;
                self.hub.volume(&who, percent.min(200));
                self.dirty.people.insert(who);
            }
            Cmd::Hush { who, yes } => {
                self.choose("hush", &who, yes)?;
            }
            Cmd::QuietBot { who, yes } => {
                self.choose("quiet", &who, yes)?;
            }
            Cmd::HoldMessages(bot) => self.keep("holds", bot.as_ref())?,

            Cmd::Say { chat, .. } if self.is_let_in(&chat) => self.unsent.push((Instant::now(), c)),
            Cmd::Say { chat, text, re, files, post } => {
                // What was written before comes first.
                self.say_unsent();
                self.post(&chat, text, re, files, Some(post))?;
            }
            Cmd::Edit { chat, msg, text } => self.edit(&chat, &msg, text)?,
            Cmd::Delete { chat, msg } => {
                let room = self.room_of(&chat, &msg)?;
                self.say(&room, &What::Delete { of: vec![msg] })?;
            }
            Cmd::React { chat, msg, emoji, yes } => {
                let room = self.room_of(&chat, &msg)?;
                self.say(&room, &What::React { of: msg, emoji: clean(&emoji, 32), on: yes })?;
            }
            Cmd::Preview { chat, msg, preview } => {
                let room = self.room_of(&chat, &msg)?;
                self.say(&room, &What::Preview { of: msg, preview })?;
            }
            Cmd::Look(chat) => self.look(chat)?,
            Cmd::Stay(chat) => self.stay(chat)?,
            Cmd::Draft { chat, text, re } => {
                self.unkept.insert(chat, (text, re));
                self.keep_drafts();
            }
            Cmd::Older(chat) => {
                if let Some(id) = self.chat_room(&chat) {
                    self.load_older(&id)?;
                    self.dirty.chats.insert(id);
                }
            }
            Cmd::Newer(chat) => {
                if let Some(id) = self.chat_room(&chat) {
                    self.load_newer(&id)?;
                    self.reach_end(&id)?;
                    self.dirty.chats.insert(id);
                }
            }
            Cmd::Around { chat, msg } => {
                if let Some(id) = self.chat_room(&chat)
                    && let Some(p) = self.places.get_mut(&id)
                {
                    (p.around, p.loaded, p.after, p.came) = (Some(msg), PAGE, PAGE, false);
                    self.reach_end(&id)?;
                    self.dirty.chats.insert(id);
                }
            }
            Cmd::Newest(chat) => {
                if let Some(id) = self.chat_room(&chat)
                    && let Some(p) = self.places.get_mut(&id)
                {
                    (p.around, p.loaded) = (None, PAGE);
                    self.dirty.chats.insert(id);
                }
            }
            Cmd::Search { text, chat } => self.search(text, chat)?,
            Cmd::GetFile { chat, file } => self.get_file(&chat, &file)?,
            Cmd::StopFile(file) => self.leave_file(&file)?,
            Cmd::SaveFile { chat, file, to } => self.save_file(&chat, &file, to)?,
            Cmd::ClearFile(id) => self.clear_file(&id)?,
            Cmd::Space { most, daily, each } => self.set_space(most, daily, each)?,
            Cmd::Answer { chat, msg, choice, values } => {
                let room = self.room_of(&chat, &msg)?;
                self.put_in(values, move |n, values| n.answer(&room, &msg, choice, values))?;
            }
            Cmd::Command { chat, bot, name, values } => {
                let room = self.chat_room(&chat).ok_or("there is no such chat")?;
                let (names, values): (Vec<String>, Vec<Put>) = values.into_iter().unzip();
                self.put_in(values, move |n, values| {
                    let what = What::Command { bot, name, values: names.into_iter().zip(values).collect() };
                    let h = n.say(&room, &what)?;
                    let files: Vec<FileRef> = files::files_in(&what).into_iter().cloned().collect();
                    n.sent_with(&room, &h, &files)
                })?;
            }

            Cmd::Voice { room, side } => self.join_voice(&room, side)?,
            Cmd::LeaveVoice => self.hang_up(),
            Cmd::Mute { mic, sound } => self.mute(mic, sound),
            Cmd::HearRoom(yes) => self.hear_room(yes),
            Cmd::OpenPort(yes) => self.net.open_port(yes),
            Cmd::MoveOn { room, without } => {
                if let Some(who) = without {
                    let mut l: Vec<Hash> = self.store.get(&crate::chat::behind(&room))?.unwrap_or_default();
                    l.push(who);
                    self.store.set(&crate::chat::behind(&room), &l)?;
                }
                self.dirty.chats.insert(room);
            }
            Cmd::Move { room, who, side } => self.move_someone(&room, who, side),
            Cmd::RenameSide { room, side, name } => self.rename_side(&room, side, clean(&name, 32)),
            Cmd::Call(who) => self.call(&who)?,
            Cmd::PickUp { who, yes } => self.pick_up(&who, yes)?,
            Cmd::Show(s) => self.show(s),
            Cmd::Watch { who, level, plays, on } => self.watch(&who, on.then_some(Want { level, plays }))?,

            Cmd::Bots(b) => self.bot_command(b)?,

            Cmd::Woke => {
                self.here_since = self.now;
                if let Some(room) = self.looking {
                    let read = self.read_to(&room);
                    self.places.get_mut(&room).into_iter().for_each(|p| p.read = read);
                }
                let net = self.net.clone();
                tokio::spawn(async move { net.wake().await });
            }
            Cmd::TrustFriends(yes) => {
                self.store.set("trust friends", &yes)?;
            }
            Cmd::Helps(h) => {
                self.helps = h;
                self.calls.over = None;
                self.store.set("helps", &h)?;
                self.beat_soon();
                self.set_routes();
            }
            Cmd::Door(t) => self.on_knock(*t),
            Cmd::Stop => self.end = Some(End::Stop),
        }
        Ok(())
    }

    pub fn is_hushed(&self, who: &Hash) -> bool {
        self.chosen("hush", who)
    }

    fn set_icon(&mut self, room: &Hash, p: Pick) -> Res {
        let old = self.list(room).ok_or("there is no such room")?.settings.icon.clone();
        let icon = self.icon(p, old.clone())?;
        if icon != old {
            if let Icon::File(f) = &icon {
                self.own_file(f)?;
            }
            self.act(room, Act::Set(Setting::Icon(icon)))?;
        }
        Ok(())
    }

    fn leave_room(&mut self, room: &Hash, delete: bool) -> Res {
        if self.calls.is_in(room) {
            self.leave_voice();
        }
        let id = *room;
        self.act(room, Act::Leave)?;
        self.give_up_on(room);
        self.stop_looking(room);
        if delete {
            // The others have to hear of it before the room is gone from here.
            let jobs = self.jobs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                jobs.run(move |n| {
                    // Someone may have let this person in again already.
                    if n.places.get(&id).is_none_or(|p| p.room.is_member(&n.me)) {
                        return;
                    }
                    // By the clock of someone whose is ahead, that can be later than now, and nobody lets this person in again
                    // with a request from before.
                    let at = n.left_at(&id).max(n.now);
                    let _ = n.keep(&format!("left/{}", id.hex()), Some(&at));
                    let _ = n.drop_place(&id);
                });
            });
        }
        Ok(())
    }

    /// This person is no longer in a room.
    pub fn on_out(&mut self, room: &Hash) -> Res {
        if self.calls.is_in(room) {
            self.leave_voice();
        }
        self.dirty.record = true;
        Ok(())
    }

    /// Where this person has a say over messages, everything the removed ones may still pass on is off by now.
    pub fn after_removal(&mut self, room: &Hash, who: &[Hash]) -> Res {
        self.calls.drop_people(room, who);
        self.hush_removed(room, who)?;
        self.dirty.doors = true;
        if let Some(p) = self.places.get_mut(room) {
            p.flood.retain(|w, _| !who.contains(w));
            if p.flooder.take_if(|w| who.contains(w)).is_some() {
                self.dirty.chats.insert(*room);
            }
        }
        Ok(())
    }

    pub fn room_view(&self, id: &Hash) -> Option<RoomView> {
        let p = self.places.get(id)?;
        let l = p.room.list();
        let inside = l.members.contains_key(&self.me.id);
        let mut members: Vec<(Hash, Role)> = l.members.iter().map(|(w, m)| (*w, m.role)).collect();
        members.sort_by_cached_key(|(w, r)| (std::cmp::Reverse(*r), by_name(&self.name_of(w))));
        // What those who are gone wrote still goes by the name they had here.
        let nicks = l.members.keys().chain(l.waiting.keys()).chain(l.gone.keys()).filter_map(|w| {
            let n = p.room.nick(w)?;
            Some((*w, clean(&n.name, 32), n.face.clone()))
        });
        let waiting = l.waiting.iter().map(|(w, x)| (*w, x.member.by, x.member.joined.ms, x.back));
        let live = l.invites.iter().filter(|(_, i)| i.off.is_none() && i.card.until > self.now);
        let live = live.filter(|(_, i)| !(i.card.once && i.used > 0));
        Some(RoomView {
            id: *id,
            settings: Settings { name: room_name(l), ..l.settings.clone() },
            since: match l.members.get(&self.me.id) {
                Some(m) => m.joined.ms,
                None => l.gone.get(&self.me.id).map_or(0, |g| g.at),
            },
            members,
            nicks: nicks.collect(),
            tell: self.tells(id),
            muted: self.told(id) == Some(crate::api::Tell::Nothing),
            // From outside, nobody can tell who is talking.
            voice: if inside { self.voice_view(id) } else { vec![] },
            waiting: if self.runs(id, &self.me.id) { waiting.collect() } else { vec![] },
            out: if inside { None } else { Some(l.gone.get(&self.me.id).map_or(self.me.id, |g| g.by)) },
            offer: l.offer.filter(|(_, _, to)| *to == self.me.id).map(|(_, from, _)| from),
            offered: l.offer.filter(|(_, from, _)| *from == self.me.id).map(|(_, _, to)| to),
            emoji: l.emoji.iter().map(|(n, (f, by))| (n.clone(), f.clone(), *by)).collect(),
            invites: live
                .map(|(id, i)| InviteView {
                    id: *id,
                    by: i.by,
                    until: i.card.until,
                    history: i.card.history,
                    used: i.joined,
                })
                .collect(),
            code: if self.brief { None } else { p.room.code() },
            ready: p.room.is_in(),
        })
    }

    // ---- this person's keys ----

    fn words_saved(&mut self, with: Option<&Opens>) -> Res {
        let s = self.secrets()?;
        let s = Secrets { identity: s.identity.clone(), backup: s.backup, master: None };
        self.kept = Kept::lock(&s, with)?;
        account::keep(&self.store, &self.kept)?;
        self.keep(CODE_SAVED, Some(&true))?;
        self.open = None;
        self.dirty.me = true;
        Ok(())
    }

    /// The card of one of this person's devices, as far as any room knows it.
    fn card_of(&self, d: &Hash) -> Option<DeviceCard> {
        self.places.values().find_map(|p| p.room.members().device(d)).filter(|c| c.person == self.me.id).cloned()
    }

    pub fn remove_device(&mut self, d: &Hash) -> Res {
        if *d == self.me.device {
            return Err("this is the device you are using".into());
        }
        let card = self.goodbye(d)?;
        self.take_out(d, card)
    }

    /// Says for everyone that one of this person's devices is none any more.
    pub fn goodbye(&self, d: &Hash) -> Res<Signed<DeviceGone>> {
        let s = self.secrets()?;
        let card = self.card_of(d).ok_or("there is no such device")?;
        Ok(Signed::new(&s.key(), Use::Gone, DeviceGone::of(&card, self.now)))
    }

    /// Deletes what those of them who are gone already said in a room. Returns whether that was all of them, so that nobody is
    /// left to be removed.
    fn clear_left(&mut self, room: &Hash, who: &[Hash], since: i64) -> Res<bool> {
        self.wake(room)?;
        let cx = cx!(self);
        let Some(p) = self.places.get(room) else { return Ok(false) };
        let mut all = vec![];
        for w in who {
            all.extend(p.room.left_by(cx, w, since)?);
        }
        let nobody = !who.iter().any(|w| p.room.list().members.contains_key(w));
        for of in all.chunks(1000) {
            self.say(room, &What::Delete { of: of.to_vec() })?;
        }
        Ok(nobody && !all.is_empty())
    }

    /// Takes one of this person's devices out of every place.
    pub fn take_out(&mut self, d: &Hash, card: Signed<DeviceGone>) -> Res {
        // This person's own list comes first, because it decides about all others. After a recovery the lost device was
        // never on it, and hears from it that it is out.
        let own = self.account.own;
        let mut done = self.take_off(&own, card.clone());
        for id in self.places.keys().copied().filter(|x| *x != own).collect::<Vec<_>>() {
            let list = self.list(&id);
            if list.is_some_and(|l| l.members.get(&self.me.id).is_some_and(|m| m.devices.contains_key(d))) {
                done = done.and(self.take_off(&id, card.clone()));
            }
        }
        self.dirty.me = true;
        done
    }

    pub fn new_address(&mut self) -> Res {
        let s = self.secrets()?;
        let secret: [u8; 32] = warble_crypto::random();
        let mut card = self.me.card.what.clone();
        card.move_to(&secret);
        card.version += 1;
        let card = Signed::new(&s.key(), Use::Device, card);
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            if self.places[&id].room.is_member(&self.me) {
                self.act(&id, Act::Device(Box::new(card.clone())))?;
            }
        }
        self.store.set(FORMER, &self.formers_with(false, |_| true))?;
        (self.account.address, self.account.card) = (secret, card);
        self.account.save(&self.store)?;
        self.again_soon();
        Ok(())
    }

    /// Starts over once everyone who is here has heard what was just said. Someone who hasn't wouldn't know this device
    /// under its new key.
    pub fn again_soon(&mut self) {
        let here = |d: &Hash| {
            let lately = self.heard.get(d).is_some_and(|h| !h.bye && h.last.is_some_and(|t| t.elapsed() < LAST_WORDS));
            *d != self.me.device && (lately || self.net.link(d).is_some())
        };
        let left = |p: &Place| p.room.list().devices().map(|(d, _)| *d).filter(here).collect();
        let left = self.places.iter().map(|(id, p)| (*id, left(p))).collect();
        self.leaves = Some(Leaves { since: Instant::now(), left });
    }

    pub fn leaves_tick(&mut self) {
        let Some(l) = &mut self.leaves else { return };
        l.left.retain(|id, who: &mut Vec<Hash>| {
            let room = self.places.get(id).map(|p| &p.room);
            who.retain(|d| room.is_some_and(|r| !r.knows_all(d)));
            !who.is_empty()
        });
        // Not everything that is on its way gets an answer.
        let done = l.left.is_empty() && l.since.elapsed() >= Duration::from_millis(700);
        if done || l.since.elapsed() >= LAST_WORDS {
            if !done {
                tracing::debug!("some didn't hear that this device goes on with other keys");
            }
            self.leaves = None;
            self.end = Some(End::Again);
            if self.turns
                && let Err(e) = self.signed_out()
            {
                tracing::warn!("this device can't become a bot yet: {e}");
            }
        }
    }

    /// Retires this identity and takes a new one, with the words that prove whose it is.
    fn new_identity(&mut self, words: &str) -> Res {
        let old = Master::from_words(words)?;
        if old.person().id() != self.me.id {
            return Err("these are the words of someone else".into());
        }
        let new = Master::new();
        let (person, secrets) = (new.person(), Secrets::of(&new, true));
        let mut account = Account::new(person.clone(), &secrets.key(), new.copy().public(), self.now);
        let said = resetting(&self.me.id, &person.id());
        let (sig, yes) = (old.recovery().sign(Use::Reset, &said), Box::new(secrets.key().sign(Use::Reset, &said)));
        let reset = Reset { old: self.me.id, new: person, sig };
        let turn = Act::Reset { reset: Box::new(reset), device: Box::new(account.card.clone()), yes };
        let (me, kept, mine) = (account.me()?, Kept::lock(&secrets, None)?, self.mine());
        // The old link names the old identity, and the new code isn't saved yet. The old one opens nothing any more. The
        // old devices know the key for the copy that friends hold, so there will be another.
        let gone = ["link", "ring", CODE_SAVED];
        let stays = |k: &str| !gone.contains(&k) && !k.starts_with("read/") && !k.starts_with("trail/");
        let carry: Vec<_> = self.keeps.snapshot().into_iter().filter(|(k, ..)| stays(k)).collect();
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            self.wake(&id)?;
        }
        let old_own = self.account.own;
        // The other devices of this person may be in the hands of whoever made this necessary, and their bots may run there.
        let mut bots: HashSet<Hash> = self.places.values().flat_map(|p| p.room.list().with_bots(&self.me.id)).collect();
        bots.extend(self.bot_cards().iter().map(|c| c.person));
        let former = self.formers_with(true, |k| k.person != self.me.id && !bots.contains(&k.person));
        let byes = self.noted_byes();
        // Either all of it happens or nothing does. With half of it, this person would be out of their own rooms.
        let done = self.store.together(|| {
            for (id, p) in &mut self.places {
                if !p.room.list().members.contains_key(&self.me.id) {
                    continue;
                }
                match p.room.act(cx!(self), turn.clone()) {
                    Err(RoomError::NotAllowed(why)) => tracing::warn!("{} keeps the old identity: {why}", id.short()),
                    r => drop(r?),
                }
            }
            // The devices' own group starts over, too, because a thief may still be in the old one.
            account.own = Self::start_own(&self.store, &me, self.now)?;
            if let Some(p) = self.places.get(&old_own) {
                self.store.drop_room(p.room.n)?;
            }
            account.save(&self.store)?;
            account::keep(&self.store, &kept)?;
            for (k, at, v) in &carry {
                self.store.set(&format!("copied {k}"), &(at, v))?;
            }
            self.store.set("me again", &mine)?;
            self.store.set(FORMER, &former)?;
            // What the old identity asked for or said goodbye to isn't for the new one to go on with.
            self.store.unset(crate::doors::DOUBTED)?;
            byes.iter().try_for_each(|k| self.store.unset(k))?;
            Ok::<_, Fail>(self.store.set("begin again", &true)?)
        });
        if let Err(e) = done {
            // What the rooms have in memory never happened, so nobody else may hear of it.
            self.places.values_mut().for_each(|p| drop(p.room.take()));
            self.read_again();
            return Err(e);
        }
        self.moved_on = true;
        // The new words are asked for at once.
        (self.kept, self.open) = (kept, None);
        // The others are told now, while there still are links to them.
        self.pump();
        self.places.remove(&old_own);
        self.tell(Event::Words(new.words()));
        self.again_soon();
        Ok(())
    }

    /// After an old disk image came back, or two messages claim one place, this device goes on with a new key.
    pub fn needs_new_key(&mut self) -> Res {
        if self.moved_on {
            return Ok(());
        }
        let Ok(s) = self.secrets() else {
            self.tell(Event::NeedsLock);
            self.doors.new_key_due = true;
            return Ok(());
        };
        let old = self.me.card.what.clone();
        let mut account = Account::new(self.me.person.clone(), &s.key(), self.account.copy.clone(), self.now);
        (account.own, account.bot) = (self.account.own, self.account.bot);
        let gone = Signed::new(&s.key(), Use::Gone, DeviceGone::of(&old, -self.now));
        let me = account.me()?;
        // First of all the new key is kept. From here on the old one may go, also from this person's own list.
        self.store.together(|| {
            account.save(&self.store)?;
            self.store.set(FORMER, &self.formers_with(true, |_| true))?;
            Ok::<_, Fail>(self.store.set("begin again", &true)?)
        })?;
        self.moved_on = true;
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            let new = Act::Device(Box::new(account.card.clone()));
            let full = self.act(&id, new.clone()).is_err();
            // Others may have more from the old key than this device does, and all of that still counts.
            let went = self.act(&id, Act::DeviceGone { card: gone.clone(), last: None }).is_ok();
            // Where the old key took the last place, the new one comes in by itself once that is free.
            if let (true, Some(p)) = (full && went, self.places.get_mut(&id)) {
                let _ = p.room.act(Cx { me: &me, ..cx!(self) }, new);
            }
        }
        self.again_soon();
        Ok(())
    }

    /// Keeps a place free for a new key in rooms where this person has almost as many devices as they can. A computer that is
    /// set back to the same state again and again leaves a device behind each time, and the old state can't know of those. So
    /// this is up to the new one, as long as it is there. Devices left behind aren't on this person's own list, as nobody is
    /// left who could tell it of them. The oldest goes, and if it turns up after all, it takes a new key as well.
    pub fn keep_a_place(&mut self) {
        let (me, who) = (self.me.device, self.me.id);
        let many = |l: &List| l.members.get(&who).is_some_and(|m| m.devices.len() + 1 >= DEVICES);
        let full: Vec<Hash> = self.places.iter().filter(|(_, p)| many(p.room.list())).map(|(id, _)| *id).collect();
        if full.is_empty() || self.moved_on {
            return;
        }
        let (Ok(s), Some(mine)) = (self.secrets(), self.places.get(&self.account.own)) else { return };
        // Another device of this person may know of one that isn't on the list here yet.
        let own: HashSet<Hash> =
            mine.room.list().members.get(&who).map(|m| m.devices.keys().copied().collect()).unwrap_or_default();
        if !own.contains(&me) || mine.room.hears_more() || own.iter().any(|d| *d != me && self.net.link(d).is_none()) {
            return;
        }
        for id in full {
            let all = &self.places[&id].room.list().members[&who].devices;
            let left = all.iter().filter(|(d, _)| !own.contains(*d) && self.net.link(d).is_none());
            let Some(c) = left.min_by_key(|(d, c)| (c.made, **d)).map(|(_, c)| c.clone()) else { continue };
            let card = Signed::new(&s.key(), Use::Gone, DeviceGone::of(&c, -self.now));
            if let Err(e) = self.act(&id, Act::DeviceGone { card, last: None }) {
                debug!("a device that was left behind stays: {e}");
            }
        }
    }

    /// What stays when this person is signed out.
    pub fn stays(&self) -> &'static [&'static str] {
        if self.turns { &["port", TURNS] } else { OUT }
    }

    /// Another device of this person took this one out.
    pub fn signed_out(&mut self) -> Res {
        for id in self.places.keys() {
            tracing::debug!("signed out of {}", id.short());
        }
        let files = self.store.files()?;
        self.store.clear(self.stays())?;
        crate::away::clear(&self.dir);
        self.end = Some(End::Out);
        // Without the keys nobody can read the files any more, but they needn't lie around either. If the folder was
        // replaced meanwhile, what is there now belongs to someone else.
        if self.is_in_place() {
            for f in files {
                self.forget_file(&f.file.id)?;
            }
        }
        if let Err(e) = self.store.shrink() {
            tracing::warn!("the database stays as large as it was: {e}");
        }
        Ok(())
    }

    /// Keeps which rooms still have to begin again. Until this is stored, all of them do the next time.
    pub fn note_again(&self, all: bool) {
        // Others may have been noted since, for when everything starts anew in a moment.
        if self.end.is_some() {
            return;
        }
        let done = self.store.together(|| {
            if all {
                self.store.unset("begin again")?;
            }
            if self.again.is_empty() {
                self.store.unset("begin again in")
            } else {
                self.store.set("begin again in", &self.again)
            }
        });
        if let Err(e) = done {
            tracing::warn!("the rooms begin again once more the next time: {e}");
        }
    }

    /// Things that can only be done once everything is running.
    pub fn bring_to_life(&mut self) {
        let all = self.store.get::<bool>("begin again").ok().flatten() == Some(true);
        let some: Vec<Hash> = self.store.get("begin again in").ok().flatten().unwrap_or_default();
        for id in self.places.keys().copied().filter(|id| all || some.contains(id)).collect::<Vec<_>>() {
            if let Err(e) = self.begin_again(&id) {
                tracing::warn!("a room can't start over: {e}");
                self.again.insert(id);
            }
        }
        if all || !some.is_empty() {
            self.note_again(true);
        }
        if let Err(e) = self.old_byes() {
            tracing::warn!("who was in rooms that were left stays noted: {e}");
        }
        if let Err(e) = self.forget_ways_back() {
            tracing::warn!("old addresses stay for now: {e}");
        }
        if let Err(e) = self.tidy_formers() {
            tracing::warn!("old keys stay for now: {e}");
        }
        // This device may have heard that it was removed, but not have got around to it.
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            if self.heed_removals(&id).unwrap_or(false) {
                return;
            }
        }
        // A device that is new here says so in each room its person is in.
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            let l = self.places[&id].room.list().clone();
            if l.members.get(&self.me.id).is_some_and(|m| !m.devices.contains_key(&self.me.device)) {
                let card = self.me.card.clone();
                if let Err(e) = self.act(&id, Act::Device(Box::new(card))) {
                    tracing::debug!("this device can't be added: {e}");
                }
            }
        }
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            self.bring_devices(&id);
        }
        if let Ok(Some(m)) = self.store.get::<crate::own::Mine>("me again") {
            let _ = self.keep("me", Some(&m));
            let _ = self.store.unset("me again");
        }
        // Whoever came back with the words has them.
        if self.store.get("code used").ok().flatten() == Some(true) {
            let _ = self.keep(CODE_SAVED, Some(&true));
            let _ = self.store.unset("code used");
        }
        self.start_bots();
        self.start_program();
    }
}
