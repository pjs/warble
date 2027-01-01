// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Making, joining, running and leaving rooms.

use warble_core::is_blank;
use warble_ui::Cx;

use crate::app::{App, Place, Waiting, act, dm};
use crate::cmd::{Cmd, Picked, RoomSet};
use crate::dialog::{Dlg, Door, since};
use crate::links::{self, Kind};
use crate::model::{Art, Emoji, Id, Invite, ME, Msg, Notice, Notify, Portrait, Role, Room};
use crate::t;

impl Portrait {
    /// What to tell the rest of the app about it.
    pub fn picked(&self) -> Picked {
        match self {
            Self::Letter => Picked::Letter,
            Self::Preset(n) => Picked::Preset(n),
            Self::Own(_, p) => Picked::File(p.clone()),
            Self::Kept(_) => Picked::Same,
        }
    }
}

fn icon(p: &Portrait) -> Art {
    match p {
        Portrait::Letter => Art::Letter,
        Portrait::Preset(n) => Art::Icon(n),
        Portrait::Own(of, _) => Art::Picture(of.clone()),
        Portrait::Kept(a) => a.clone(),
    }
}

impl App {
    fn notice(&mut self, room: &Id, what: Notice) {
        let at = self.clock;
        self.pretend(room, Msg { at, notice: Some(what), ..Msg::default() });
    }

    // ---- making and joining ----

    pub fn make_room(&mut self, _: &mut Cx) {
        let Some(Dlg::New { name, icon: of, .. }) = &self.dlg else { return };
        let (name, of) = (name.trim().to_owned(), of.clone());
        if is_blank(&name) {
            return;
        }
        self.shut();
        if self.send(Cmd::MakeRoom { name: name.clone(), icon: of.picked() }) {
            return;
        }
        self.made += 1;
        let id: Id = format!("room{}", self.made).into();
        let room = Room { name, art: icon(&of), members: vec![(ME.into(), Role::Owner)], ..Room::default() };
        self.rooms.push((id.clone(), room));
        self.notice(&id, Notice::Made { by: ME.into() });
        self.go(&id);
    }

    /// Something was pasted that should be an invite.
    pub fn open_typed_link(&mut self, c: &mut Cx) {
        let Some(Dlg::New { link, .. }) = &self.dlg else { return };
        let link = link.clone();
        self.open_link(c, &link);
    }

    /// Opens a link to a room or to a person.
    pub fn open_link(&mut self, c: &mut Cx, link: &str) {
        match links::find(link) {
            Some((Kind::Room, link)) => {
                if !self.send(Cmd::ReadInvite(link.clone())) {
                    self.at_door(c, Door { link, ..Door::default() });
                }
            }
            Some((Kind::Dm, link)) => {
                self.shut();
                self.send(Cmd::HoldInvite(None));
                self.send(Cmd::Knock(link));
            }
            None => self.bad_invite(t!("That isn’t a Warble invite.")),
        }
    }

    /// The invite is no good, and why.
    pub fn bad_invite(&mut self, why: String) {
        self.send(Cmd::HoldInvite(None));
        if matches!(self.dlg, Some(Dlg::New { .. })) {
            self.link_wrong = Some(why);
        } else {
            self.toast(why).icon = Some("link");
        }
    }

    /// An invite that works. It says what the room is called and who sent it.
    pub fn at_door(&mut self, c: &mut Cx, door: Door) {
        self.link_wrong = None;
        if let Some((id, _)) =
            self.rooms.iter().find(|(id, r)| r.out.is_none() && **id == *door.id && !door.id.is_empty())
        {
            let id = id.clone();
            self.shut();
            self.send(Cmd::HoldInvite(None));
            // Both sides may have a new address by now. Then the invite is the only way to find each other.
            self.send(Cmd::LookIn(door.link));
            return self.go(&id);
        }
        // After signing in with nothing but the recovery code, nobody knows yet what you are called.
        let name = self.own_name().unwrap_or_default();
        self.ask(c, Dlg::JoinAs { door, name, face: self.my_face.clone(), step: 0 });
    }

    pub fn join_room(&mut self) {
        let Some(Dlg::JoinAs { door, name, face, step }) = &mut self.dlg else { return };
        if is_blank(name) {
            return;
        }
        *step = 1;
        let cmd = Cmd::Join { link: door.link.clone(), name: name.trim().to_owned(), face: face.picked() };
        self.send(cmd);
    }

    /// Shows who has to let you into the room you wait for.
    pub fn ask_waiting(&mut self, c: &mut Cx, room: &Id) {
        let Some(w) = self.waits_for(room).cloned() else { return };
        self.ask(c, Dlg::Waiting { id: w.id, room: w.room, names: w.names, admin: w.admin });
    }

    /// A room that you have used an invite to and are not in yet.
    pub fn waits_for(&self, room: &str) -> Option<&Waiting> {
        self.waiting.iter().find(|w| *w.id == *room)
    }

    pub fn waits_for_mut(&mut self, room: &str) -> Option<&mut Waiting> {
        self.waiting.iter_mut().find(|w| *w.id == *room)
    }

    /// Whether the dialog in front is about the invite to this room.
    pub fn shows_invite_to(&self, room: &str) -> bool {
        match &self.dlg {
            Some(Dlg::JoinAs { step: 1, door, .. }) => *door.id == *room,
            Some(Dlg::Waiting { id, .. }) => **id == *room,
            _ => false,
        }
    }

    pub fn stop_waiting(&mut self, room: &Id) {
        self.waiting.retain(|w| w.id != *room);
        self.send(Cmd::StopJoining(room.clone()));
    }

    // ---- invites ----

    pub fn open_invite(&mut self, c: &mut Cx, room: &Id) {
        self.ask(c, Dlg::Invite { room: room.clone(), history: false, all: false, fresh: false });
    }

    /// Makes a new link after the last one was turned off.
    pub fn new_link(&mut self, c: &mut Cx, room: &Id) {
        self.invite_links.retain(|(r, _), _| r != room);
        if !self.send(Cmd::Invite { room: room.clone(), history: false }) {
            let l = self.invites.entry(room.clone()).or_default();
            if !l.iter().any(|i| &*i.by == ME) {
                l.insert(0, Invite { id: "new".into(), by: ME.into(), left: t!("7 days left"), ..Invite::default() });
            }
        }
        self.ask(c, Dlg::Invite { room: room.clone(), history: false, all: false, fresh: true });
    }

    pub fn turn_off_invite(&mut self, room: &Id, invite: &Id) {
        let all = self.invites.entry(room.clone()).or_default();
        let own = all.iter().any(|i| i.id == *invite && &*i.by == ME);
        all.retain(|i| i.id != *invite);
        let left: Vec<bool> = all.iter().filter(|i| &*i.by == ME).map(|i| i.history).collect();
        self.send(Cmd::TurnOff { room: room.clone(), invite: invite.clone() });
        if own {
            // Nobody knows here which of them the link belongs to. If one is left, the dialog gets a link that works.
            self.invite_links.retain(|(r, _), _| r != room);
            if let Some(Dlg::Invite { room: r, history, .. }) = &self.dlg
                && r == room
                && left.contains(history)
            {
                self.send(Cmd::Invite { room: room.clone(), history: *history });
            }
        }
        self.toast(t!("Invite turned off"));
    }

    pub fn let_in(&mut self, room: &Id, who: &Id) {
        let by = self.take_knock(room, who);
        if !self.send(Cmd::LetIn { room: room.clone(), who: who.clone(), yes: true }) {
            if let Some(r) = self.room_mut(room) {
                r.members.push((who.clone(), Role::Member));
            }
            self.edit(who).fresh = true;
            self.notice(room, Notice::Joined { who: who.clone(), by, like: None, open: false });
        }
    }

    pub fn keep_out(&mut self, room: &Id, who: &Id) {
        self.take_knock(room, who);
        self.send(Cmd::LetIn { room: room.clone(), who: who.clone(), yes: false });
        self.toast(t!("{name} wasn’t let in", name = self.name_in(who, room)));
    }

    fn take_knock(&mut self, room: &Id, who: &Id) -> Id {
        let Some(r) = self.room_mut(room) else { return ME.into() };
        let by = r.knocks.iter().find(|k| k.who == *who).map_or_else(|| ME.into(), |k| k.by.clone());
        r.knocks.retain(|k| k.who != *who);
        by
    }

    // ---- how a room is ----

    pub fn set_room(&mut self, room: &Id, f: impl FnOnce(&mut Room)) {
        let Some(r) = self.room_mut(room) else { return };
        let was = r.clone();
        f(r);
        let r = r.clone();
        let mut what = Vec::new();
        if r.name != was.name {
            what.push(RoomSet::Name(r.name.trim().to_owned()));
        }
        if r.rate != was.rate {
            what.push(RoomSet::Rate(r.rate));
        }
        if r.relays != was.relays {
            what.push(RoomSet::Relays(r.relays));
        }
        if r.relay != was.relay {
            what.push(RoomSet::Relay(r.relay.clone()));
        }
        if r.history != was.history {
            what.push(RoomSet::History(r.history));
        }
        if r.limit != was.limit {
            what.push(RoomSet::Limit(r.limit));
        }
        if r.approve != was.approve {
            what.push(RoomSet::Approve(r.approve));
        }
        for w in what {
            self.send(Cmd::Room { room: room.clone(), what: w });
        }
    }

    pub fn room_portrait(&self, room: &Id) -> Portrait {
        match self.room(room).map(|r| &r.art) {
            Some(Art::Icon(n)) => Portrait::Preset(n),
            Some(a @ Art::Picture(_)) => Portrait::Kept(a.clone()),
            _ => Portrait::Letter,
        }
    }

    pub fn set_room_icon(&mut self, room: &Id, p: Portrait) {
        if let Some(r) = self.room_mut(room) {
            r.art = icon(&p);
        }
        self.send(Cmd::Room { room: room.clone(), what: RoomSet::Icon(p.picked()) });
    }

    pub fn use_relays(&mut self, room: &Id, _: &Id) {
        self.set_room(room, |r| r.relays = true);
    }

    pub fn test_relay(&mut self) {
        let Some(url) = self.room(&self.room_set).map(|r| r.relay.clone()) else { return };
        if !warble_net::is_address(&url) {
            self.fault(t!("That isn’t an address"));
            return;
        }
        self.testing = self.send(Cmd::TestRelay(url));
    }

    pub fn set_notify(&mut self, room: &Id, what: Notify) {
        if let Some(r) = self.room_mut(room) {
            (r.notify, r.muted) = (what, what == Notify::Nothing);
        }
        self.send(Cmd::Notify { room: room.clone(), what });
    }

    pub fn ask_nick(&mut self, c: &mut Cx, room: &Id) {
        let name = self.name_in(ME, room);
        let face = self.room(room).and_then(|r| r.face.clone()).unwrap_or_else(|| self.my_face.clone());
        self.ask(c, Dlg::Nick { room: room.clone(), name, face });
    }

    /// Keeps the name for one room, or goes back to the usual one.
    pub fn save_nick(&mut self, usual: bool) {
        let Some(Dlg::Nick { room, name, face }) = &self.dlg else { return };
        let (room, mut name, face) = (room.clone(), name.trim().to_owned(), face.clone());
        if is_blank(&name) && !usual {
            return;
        }
        if usual || name == self.name(ME) {
            name.clear();
        }
        let usual = usual || face.is(&self.my_face);
        if let Some(r) = self.room_mut(&room) {
            r.nick.clone_from(&name);
            r.face = (!usual).then(|| face.clone());
        }
        self.shut();
        self.send(Cmd::Nick { room, name, face: (!usual).then(|| face.picked()) });
    }

    // ---- the people in it ----

    pub fn set_admin(&mut self, room: &Id, who: &Id, on: bool) {
        self.menu = None;
        let role = if on { Role::Admin } else { Role::Member };
        if let Some((_, r)) = self.room_mut(room).and_then(|r| r.members.iter_mut().find(|(u, _)| u == who)) {
            *r = role;
        }
        self.send(Cmd::SetRole { room: room.clone(), who: who.clone(), role });
        let name = self.name_in(who, room);
        self.toast(if on {
            t!("{name} is now an admin", name = name)
        } else {
            t!("{name} is no longer an admin", name = name)
        });
    }

    /// Whoever came into a room through someone's invite.
    pub fn brought(&self, room: &Id, who: &Id) -> Vec<Id> {
        let Some(c) = self.chat(room) else { return Vec::new() };
        let mut out: Vec<Id> = Vec::new();
        for m in &c.msgs {
            if let Some(Notice::Joined { who: u, by, .. }) = &m.notice
                && by == who
                && u != who
                && self.role(room, u).is_some()
                && !out.contains(u)
            {
                out.push(u.clone());
            }
        }
        out
    }

    /// Removes people together, turns off every invite, and can take back what they sent since a chosen time.
    pub fn remove_people(&mut self) {
        let Some(Dlg::Remove { who, room, clear, since: far, too }) = self.dlg.clone() else { return };
        self.shut();
        let mut all = vec![who];
        all.extend(too);
        // Their bots leave with them.
        let pets: Vec<Id> = self
            .room(&room)
            .map(|r| r.members.iter().map(|(u, _)| u.clone()).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .filter(|u| self.person(u).bot.as_ref().is_some_and(|b| all.contains(&b.owner)))
            .collect();
        let from = clear.then(|| since()[far].1.map_or(0, |ms| self.clock - ms));
        let link = !self.is_bot(&all[0]) && self.invites.get(&room).is_some_and(|l| l.iter().any(|i| &*i.by == ME));
        let gone: Vec<Id> = all.iter().chain(&pets).cloned().collect();
        self.watch.retain(|u| !gone.contains(u));
        if self.send(Cmd::Remove { room: room.clone(), who: all.clone(), since: from }) {
            return;
        }
        if let Some(r) = self.room_mut(&room) {
            r.members.retain(|(u, _)| !gone.contains(u));
            for (_, l) in &mut r.voice {
                l.retain(|u| !gone.contains(u));
            }
        }
        if !self.is_bot(&all[0]) {
            self.invites.remove(&room);
        }
        let c = self.chat_mut(&room);
        c.flood = None;
        if let Some(from) = from {
            c.msgs.retain(|m| m.notice.is_some() || !all.contains(&m.who) || m.at < from);
        }
        self.notice(&room, Notice::Removed { who: all, by: ME.into(), cleared: clear, link });
    }

    pub fn share_history(&mut self, room: &Id, who: &Id, msg: &Id) {
        self.shut();
        self.send(Cmd::ShareHistory { room: room.clone(), who: who.clone() });
        if let Some(Notice::Joined { open, .. }) = self.chat_mut(room).msg_mut(msg).and_then(|m| m.notice.as_mut()) {
            *open = true;
        }
        self.toast(t!("{name} can now read earlier messages", name = self.name_in(who, room)));
    }

    pub fn hand_over(&mut self) {
        let Some(Dlg::Hand { room, who: Some(who), words: Some(words), .. }) = self.dlg.clone() else { return };
        if !self.send(Cmd::HandOver { room, who, words: words.join(" ").into() }) {
            self.offered(true);
        }
    }

    /// Whether the words were right.
    pub fn offered(&mut self, yes: bool) {
        let Some(Dlg::Hand { room, who: Some(who), bad, .. }) = &mut self.dlg else { return };
        *bad = !yes;
        if yes {
            let (room, who) = (room.clone(), who.clone());
            if let Some(r) = self.room_mut(&room) {
                r.offered = Some(who.clone());
            }
            self.shut();
            self.toast(t!("{name} has to accept first", name = self.name_in(&who, &room)));
        }
    }

    /// You keep a room that you wanted to hand over.
    pub fn take_back(&mut self, room: &Id) {
        if let Some(r) = self.room_mut(room) {
            r.offered = None;
        }
        self.send(Cmd::TakeOver { room: room.clone(), yes: false });
        self.toast(t!("You’re still the owner")).icon = Some("crown");
    }

    /// Someone hands you a room. You decide, and everyone sees who the owner is now.
    pub fn own(&mut self, room: &Id, yes: bool) {
        let Some(was) = self.room_mut(room).and_then(|r| r.offer.take()) else { return };
        if !self.send(Cmd::TakeOver { room: room.clone(), yes }) && yes {
            if let Some(r) = self.room_mut(room) {
                for (u, role) in &mut r.members {
                    if &**u == ME {
                        *role = Role::Owner;
                    } else if *u == was {
                        *role = Role::Admin;
                    }
                }
            }
            self.notice(room, Notice::Owner { who: ME.into() });
        }
        if !yes {
            self.toast(t!("{name} is still the owner", name = self.name_in(&was, room)));
        }
    }

    // ---- leaving ----

    /// Whether nobody stays behind when you leave a room. Your own bots go with you.
    pub fn is_last_in(&self, room: &Id) -> bool {
        let stays = |u: &Id| &**u != ME && self.person(u).bot.as_ref().is_none_or(|b| &*b.owner != ME);
        !self.room(room).is_some_and(|r| r.members.iter().any(|(u, _)| stays(u)))
    }

    /// An owner picks a new one first, if there is someone to pick.
    pub fn ask_leave(&mut self, c: &mut Cx, room: &Id) {
        let own = self.room(room).and_then(|r| r.role(ME)) == Some(Role::Owner);
        let ask = if own && !self.is_last_in(room) { Dlg::LeaveOwn { room: room.clone() } } else { Dlg::leave(room) };
        self.ask(c, ask);
    }

    fn forget(&mut self, room: &Id) {
        self.rooms.retain(|(r, _)| r != room);
        self.chats.remove(room);
        self.folds.remove(room);
        if self.cur == *room || self.room_set == *room {
            self.go(&self.home());
        }
    }

    pub fn leave_room(&mut self, room: &Id, delete: bool) {
        self.shut();
        let name = self.room(room).map(|r| r.name.clone()).unwrap_or_default();
        if self.voice.as_ref().is_some_and(|v| v.room == *room) {
            self.leave();
        }
        self.send(Cmd::LeaveRoom { room: room.clone(), delete });
        self.forget(room);
        self.toast(t!("You left {name}", name = name));
    }

    pub fn delete_room(&mut self, room: &Id) {
        self.shut();
        let name = self.room(room).map(|r| r.name.clone()).unwrap_or_default();
        self.send(Cmd::DeleteRoom(room.clone()));
        self.forget(room);
        self.toast(t!("{name} deleted", name = name));
    }

    // ---- voice in a room ----

    /// Joining voice in another room asks first, because it ends the current one.
    pub fn ask_join(&mut self, c: &mut Cx, room: &Id, side: &Id) {
        let away = self.voice.as_ref().is_some_and(|v| v.room != *room) || self.call.is_some();
        if away {
            self.ask(c, Dlg::Switch(Place { room: room.clone(), side: side.clone() }));
        } else {
            self.join(room, side);
        }
    }

    pub fn ask_call(&mut self, c: &mut Cx, who: &Id) {
        if self.voice.is_some() || self.call.as_ref().is_some_and(|x| x.with != *who) {
            self.ask(c, Dlg::SwitchCall { who: who.clone() });
        } else {
            self.start_call(who);
        }
    }

    pub fn start_call(&mut self, who: &Id) {
        self.call(who);
    }

    /// Makes a side room, or gives one a new name.
    pub fn save_side(&mut self) {
        let Some(Dlg::Side { room, side, name }) = self.dlg.clone() else { return };
        let name: Id = name.trim().into();
        let Some(r) = self.room(&room) else { return };
        // Its own name may also change by nothing but large and small letters.
        let others = r.sides().filter(|s| Some(*s) != side.as_ref());
        if name.is_empty() || others.into_iter().any(|s| s.to_lowercase() == name.to_lowercase()) {
            return;
        }
        self.shut();
        match side {
            None => self.join(&room, &name),
            Some(old) => {
                if let Some((n, _)) = self.room_mut(&room).and_then(|r| r.voice.iter_mut().find(|(n, _)| *n == old)) {
                    n.clone_from(&name);
                }
                if let Some(v) = self.voice.as_mut().filter(|v| v.room == room && v.side == old) {
                    v.side.clone_from(&name);
                }
                self.send(Cmd::RenameSide { room, side: old, name: name.to_string() });
            }
        }
    }

    // ---- pictures of a room's own ----

    pub fn add_emoji(&mut self, room: &Id) {
        let Some(Dlg::NewEmoji { name, face, .. }) = &self.dlg else { return };
        let Portrait::Own(picture, path) = face else { return };
        let e = Emoji { name: name.clone(), picture: picture.clone() };
        let cmd = Cmd::AddEmoji { room: room.clone(), name: name.clone(), picture: path.clone() };
        self.shut();
        self.send(cmd);
        let done = t!(":{name}: is ready to use", name = e.name);
        if let Some(r) = self.room_mut(room) {
            r.emoji.push(e);
        }
        self.toast(done).icon = Some("check");
    }

    pub fn delete_emoji(&mut self, room: &Id, name: &str) {
        let Some(r) = self.room_mut(room) else { return };
        let Some(i) = r.emoji.iter().position(|e| e.name == name) else { return };
        let gone = r.emoji.remove(i);
        self.send(Cmd::DeleteEmoji { room: room.clone(), name: name.to_owned() });
        let room = room.clone();
        let t = self.toast(t!("{name} deleted", name = format!(":{name}:")));
        t.icon = Some("trash-2");
        t.button = Some((t!("Undo"), act(move |a, _| a.restore_emoji(&room, i, &gone))));
    }

    /// Brings back a picture that was deleted just now, unless another one has its name by now.
    fn restore_emoji(&mut self, room: &Id, at: usize, e: &Emoji) {
        let Some(r) = self.room_mut(room) else { return };
        if r.emoji.iter().any(|x| x.name == e.name) {
            return;
        }
        r.emoji.insert(at.min(r.emoji.len()), e.clone());
        self.send(Cmd::RestoreEmoji { room: room.clone(), name: e.name.clone() });
    }

    // ---- calls ----

    /// Takes a call.
    pub fn answer(&mut self, who: &Id) {
        self.ringing = None;
        self.leave();
        self.send(Cmd::PickUp { who: who.clone(), yes: true });
        self.call = Some(crate::app::Call { with: who.clone(), since: Some(self.now) });
        self.go(&dm(who));
    }

    pub fn decline(&mut self, who: &Id) {
        self.ringing = None;
        if !self.send(Cmd::PickUp { who: who.clone(), yes: false }) {
            self.missed_call(who, false);
        }
    }

    /// The chat keeps a call that nobody took, with a way to try again.
    pub fn missed_call(&mut self, who: &Id, out: bool) {
        let chat = dm(who);
        self.notice(&chat, Notice::Missed { who: who.clone(), out });
        if self.cur == chat {
            return;
        }
        if out {
            let u = who.clone();
            let t = self.toast(t!("{name} didn’t answer", name = self.name(who)));
            t.icon = Some("phone-missed");
            t.button = Some((t!("Call again"), act(move |a, c| a.ask_call(c, &u))));
        } else {
            let c = self.chat_mut(&chat);
            c.unread += 1;
            c.at += 1;
        }
    }

    // ---- codes and links as pictures ----

    pub fn qr(&self, text: &str) -> std::rc::Rc<Vec<Vec<bool>>> {
        crate::codes::qr(text)
    }
}

// ---- things that happen to you ----

impl App {
    /// An admin moved you. You see where you are now, with a way straight back.
    pub fn moved(&mut self, by: &Id) {
        let Some(v) = self.voice.clone() else { return };
        let to = if v.side.is_empty() {
            self.room(&v.room).map(|r| r.name.clone()).unwrap_or_default()
        } else {
            v.side.to_string()
        };
        let t = self.toast(t!("{name} moved you to {place}", name = self.name_in(by, &v.room), place = to));
        t.icon = Some("move-right");
        t.until = None;
        t.button = Some((t!("Go back"), act(move |a, _| a.join(&v.room, &"".into()))));
    }

    /// The headset went away in the middle of a call. Warble carries on with what is left, and says so until it is
    /// dismissed.
    pub fn unplugged(&mut self, was: &str, now: &str, mic: bool) {
        if !mic {
            self.speakers.retain(|s| s != was);
        }
        now.clone_into(&mut self.instead[usize::from(mic)]);
        // A headset takes both along, one right after the other.
        let (title, text) = match self.instead.each_ref().map(|s| &**s) {
            ["", mic] => (t!("Microphone unplugged"), t!("Using {speakers}", speakers = mic)),
            [speakers, ""] => (t!("Speakers unplugged"), t!("Using {speakers}", speakers = speakers)),
            [speakers, mic] => {
                (t!("Headset unplugged"), t!("Using {speakers} and {mic}", speakers = speakers, mic = mic))
            }
        };
        self.toasts.retain(|t| t.icon != Some("headphone-off"));
        let t = self.toast(title);
        t.more = text;
        t.icon = Some("headphone-off");
        t.until = None;
        t.button = Some((t!("Change"), act(|a, _| a.settings("voice"))));
    }

    /// There is nothing left to speak into, or to hear with.
    pub fn no_device(&mut self, mic: bool) {
        self.silence(if mic {
            (t!("No microphone"), t!("Nobody can hear you until you plug one in."))
        } else {
            (t!("No speakers"), t!("You can’t hear anyone until you plug some in."))
        });
    }

    /// The device is there, but it doesn't open.
    pub fn device_fails(&mut self, mic: bool) {
        self.silence(if mic {
            (t!("Your microphone isn’t working"), t!("Nobody can hear you. Another app may be using it."))
        } else {
            (t!("Your speakers aren’t working"), t!("You can’t hear anyone. Another app may be using them."))
        });
    }

    fn silence(&mut self, (title, more): (String, String)) {
        let t = self.toast(title);
        t.more = more;
        t.icon = Some("headphone-off");
        t.until = None;
    }

    fn struggle(&self) -> String {
        t!("Voices may cut out with {n} people.", n = self.mates().iter().filter(|u| !self.is_bot(u)).count())
    }

    /// Someone may have come or gone while that shows. Returns whether it says something else now.
    pub fn still_struggling(&mut self) -> bool {
        let more = self.struggle();
        let old = self.toasts.iter_mut().find(|t| t.icon == Some("signal") && t.more != more);
        old.map(|t| t.more = more).is_some()
    }

    /// Your internet can't keep up with this many people.
    pub fn struggling(&mut self) {
        self.slow = true;
        let more = self.struggle();
        let t = self.toast(t!("Your internet is struggling"));
        t.more = more;
        t.icon = Some("signal");
        t.until = None;
        t.button = Some((t!("Leave voice"), act(|a, _| a.leave())));
    }
}
