// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Turns what the core says into what the screens show.

use std::collections::HashSet;

use warble_core::api::{self, ChatView, MsgView, PersonView, Reach, RoomView, Talker, Tell};
use warble_crypto::Hash;
use warble_embed::Video;
use warble_net::Way;
use warble_sync::log::{Field, FieldKind, FileKind, FileRef, Given};
use warble_sync::members::{Icon, Role as CoreRole};

use super::ids::{Ids, hex};
use super::pictures::{Size, number};
use super::{GOING, Live, Said};
use crate::app::{App, Call, FileAt, Net, Place, View};
use crate::dialog::Dlg;
use crate::model::{
    Art, Att, Bot, Choice, Command, Device, Emoji, File, Filled, Have, Id, Invite, Kind, Knock, Link, ME, Msg, Notice,
    Notify, Param, Portrait, Question, Role, Room, Shut, Stream, Wait,
};
use crate::view::art::{icon_named, preset_picture};
use crate::view::bots::said;
use crate::{t, when};

/// The colours behind the first letters of names.
const COLORS: [&str; 12] = [
    "#CFDDB8", "#DACBE8", "#F3CFC0", "#BFD9E6", "#D9D3EE", "#C9DDE3", "#E9CFC6", "#D3DCC6", "#EBDCB4", "#E6D3C3",
    "#CBDCE6", "#F0DDB8",
];

pub fn color(h: &Hash) -> &'static str {
    COLORS[usize::from(h.0[0]) % COLORS.len()]
}

pub fn role(r: CoreRole) -> Role {
    match r {
        CoreRole::Member => Role::Member,
        CoreRole::Admin => Role::Admin,
        CoreRole::Owner => Role::Owner,
    }
}

fn param(f: &Field) -> Param {
    let kind = match f.kind {
        FieldKind::Text => Kind::Text,
        FieldKind::Number { min, max } => Kind::Number { min, max },
        FieldKind::Pick => Kind::Pick,
        FieldKind::Switch => Kind::Switch,
        FieldKind::Person => Kind::Person,
        FieldKind::File => Kind::File,
        FieldKind::When => Kind::When,
    };
    let start = match (kind, f.start.as_str()) {
        (Kind::Pick, "") if !f.optional => f.options.first().cloned().unwrap_or_default(),
        (_, s) => s.to_owned(),
    };
    Param {
        name: f.name.clone(),
        kind,
        hint: f.hint.clone(),
        start,
        optional: f.optional,
        options: f.options.clone(),
        suggests: f.suggests,
    }
}

pub fn command(c: &api::Command) -> Command {
    Command { name: c.name.clone(), about: c.about.clone(), params: c.params.iter().map(param).collect() }
}

/// How long something still lasts, in words.
fn left(until: i64, now: i64) -> String {
    let hours = (until - now).max(0) / 3_600_000;
    match hours {
        0 => t!("Less than an hour left"),
        1 => t!("1 hour left"),
        2..=47 => t!("{n} hours left", n = hours),
        _ => t!("{n} days left", n = (hours + 12) / 24),
    }
}

/// What a quality such as `1080p60` is called on the screen.
pub fn quality(q: &str) -> String {
    match q.split_once('p') {
        Some((lines, fps)) if fps.parse::<u32>().is_ok() => t!("{lines}p, {fps} fps", lines = lines, fps = fps),
        _ => q.to_owned(),
    }
}

/// Works out whether it is this computer that can't reach the others in voice.
fn look_at_net(a: &mut App) {
    if a.net == Net::Off {
        return;
    }
    let others: Vec<&Id> = match a.voice.as_ref().and_then(|v| Some((a.room(&v.room)?, &v.side))) {
        Some((r, side)) => r.channel(side).iter().filter(|u| &***u != ME).collect(),
        None => vec![],
    };
    // One who is gone may have a problem. When all of them are gone, it is more likely yours. After a while they aren't in
    // the list any more, but that changes nothing until someone can be reached again.
    let away = [String::new(), t!("Reconnecting"), t!("This device")];
    let reached = || a.people.iter().any(|(u, p)| &**u != ME && p.on && !away.contains(&p.how));
    let still = a.net == Net::Reconnecting && a.voice.is_some() && (!others.is_empty() || !reached());
    let gone = others.iter().all(|u| a.person(u).lost) && (others.len() > 1 || still);
    let missing = match others[..] {
        [one] => a.person(one).lost.then(|| one.clone()),
        // They aren't in the list any more after a while, but nothing is good again before someone can be reached.
        [] if a.voice.is_some() && !reached() => a.missing.take(),
        _ => None,
    };
    a.net = if gone { Net::Reconnecting } else { Net::Ok };
    a.missing = missing;
}

/// This computer lost its network, or has it back. What came in about the others while it seemed gone counts from now on,
/// because nobody tells it again.
pub fn online(a: &mut App, yes: bool) {
    a.net = if yes { Net::Ok } else { Net::Off };
    look_at_net(a);
}

/// Your own picture, the way it is picked.
fn portrait(face: &Icon, art: &Art) -> Portrait {
    match face {
        Icon::Letter => Portrait::Letter,
        Icon::Preset(n) => {
            crate::view::art::FACES.iter().find(|f| *f == n).map_or(Portrait::Letter, |f| Portrait::Preset(f))
        }
        _ => Portrait::Kept(art.clone()),
    }
}

impl Live {
    pub fn icon(&mut self, i: &Icon) -> Art {
        match i {
            Icon::Letter | Icon::Later { .. } => Art::Letter,
            Icon::Preset(n) => {
                preset_picture(n).map(Art::Picture).or_else(|| icon_named(n).map(Art::Icon)).unwrap_or_default()
            }
            Icon::File(f) => self.pictures.file(f, Size::Small, true).map_or(Art::Letter, Art::Picture),
        }
    }

    // ---- people ----

    pub fn on_person(&mut self, a: &mut App, v: &PersonView) {
        let id = self.ids.person(&v.id);
        let art = self.icon(&v.face);
        let (how, detail, ms) = match v.reach {
            Reach::Linked(Way::Lan, ms) => (t!("Same network"), "LAN".to_owned(), ms),
            Reach::Linked(Way::Direct, ms) => (t!("Direct"), "IPv4".to_owned(), ms),
            Reach::Linked(Way::DirectV6, ms) => (t!("Direct"), "IPv6".to_owned(), ms),
            Reach::Linked(Way::Relay, ms) => (t!("Relay"), t!("Looking for a better path"), ms),
            Reach::Via(who, ms) => {
                let name = a.name(&self.ids.person(&who));
                (t!("Through {name}", name = name), t!("Forwarded by a member"), ms)
            }
            Reach::Lost => (t!("Reconnecting"), String::new(), 0),
            Reach::Not => (String::new(), String::new(), 0),
        };
        let here = self.beside.contains(&v.id);
        let (how, ms) = if here { (t!("This device"), 0) } else { (how, ms) };
        let bot = v.bot.as_ref().map(|b| Bot {
            owner: self.ids.person(&b.owner),
            keeps: b.keeps,
            about: b.about.clone(),
            commands: b.commands.iter().map(command).collect(),
            quiet: b.quiet,
        });
        let own = &*id == ME;
        let waits = v.asked && !own;
        let was = a.people.entry(id.clone()).or_default();
        was.name = named(&v.name, own);
        was.art = match (art, &v.bot) {
            (Art::Letter, Some(_)) if matches!(v.face, Icon::Letter) => Art::Icon("bot"),
            (art, _) => art,
        };
        color(&v.id).clone_into(&mut was.color);
        was.on = own || v.online || here;
        was.seen = if v.seen > 0 { when::ago(v.seen, a.clock) } else { String::new() };
        was.note.clone_from(&v.status);
        was.how = how;
        was.detail = if waits { t!("Until they accept") } else { detail };
        was.ms = ms;
        was.verified = v.verified;
        was.fresh = v.fresh;
        let blocked = std::mem::replace(&mut was.blocked, v.blocked);
        was.renewed = v.renewed;
        was.hush = v.hush;
        was.volume = v.volume;
        was.asked = waits;
        was.bot = bot;
        if blocked != v.blocked {
            // Another device of yours did it.
            a.unlist(&id, v.blocked);
        }
        if let Some(percent) = v.stream {
            a.stream_volumes.insert(id.clone(), percent);
        }
        look_at_net(a);
        self.people.insert(v.id, v.clone());
        if own {
            a.me.note.clone_from(&v.status);
        }
        let known = a.chat(&crate::app::dm(&id)).is_some();
        if waits && !known {
            a.chat_mut(&crate::app::dm(&id));
        }
    }

    pub fn on_me(&mut self, a: &mut App, v: &api::MeView) {
        let first = self.ids.me.is_none();
        self.ids.me = Some(v.id);
        let art = self.icon(&v.face);
        a.my_face = portrait(&v.face, &art);
        let me = a.edit(ME);
        me.name = named(&v.name, true);
        (me.art, me.on) = (art, true);
        color(&v.id).clone_into(&mut me.color);
        a.me.note.clone_from(&v.status);
        a.me.clear = if v.status.is_empty() { String::new() } else { until(v.until, a.clock) };
        self.said.until = v.until.filter(|_| !v.status.is_empty());
        self.said.devices.clone_from(&v.devices);
        a.code_saved = v.code_saved;
        a.code_here = v.safe == api::Safe::Unsaved;
        a.locked = v.safe == api::Safe::Passphrase;
        self.safe = v.safe;
        a.holder = v.holds.as_ref().map(|h| self.ids.person(h));
        let now = a.clock;
        a.devices = devices(&v.devices, now);
        a.devices.sort_by_key(|d| !d.here);
        let old = a.devices.iter().find(|d| d.old && !self.said.old.contains(&d.id));
        if let Some((id, name)) = old.map(|d| (d.id.clone(), d.name.clone()))
            && a.view != crate::app::View::Setup
        {
            self.said.old.insert(id);
            let toast = a.toast(t!("{name} hasn’t been used for 90 days", name = name));
            toast.more = t!("It still has the keys to your rooms. Is it still yours?");
            toast.icon = Some("laptop");
            toast.until = None;
            toast.button = Some((t!("Your devices"), crate::app::act(|a, _| a.settings("devices"))));
        }
        if first {
            // Someone is signed in here again, so that nobody was is old news.
            a.toasts.retain(|t| t.icon != Some("log-out"));
        }
        if let Some(owner) = v.bot {
            // This computer is signed in as a bot, so there is nothing to read here.
            a.view = crate::app::View::Setup;
            a.step = crate::view::setup::Step::Running;
            let (me, owner) = (Id::from(ME), self.ids.person(&owner));
            a.edit(ME).bot = Some(Bot { owner, ..Bot::default() });
            a.filled.running = Some((me, self.ids.rooms.len()));
            a.filled.asking = false;
        } else if first && a.view == crate::app::View::Setup {
            if a.step == crate::view::setup::Step::Digits {
                (self.kept.linked, self.kept.dirty) = (true, true);
            }
            if self.kept.linked {
                a.step = crate::view::setup::Step::Reach;
                a.filled = crate::view::setup::Filled { linked: true, ..Default::default() };
                return;
            }
            a.signed_in();
        }
    }

    // ---- rooms ----

    /// Where a bot runs, that is all there is to say about its rooms.
    pub fn count_rooms(&self, a: &mut App) {
        if let Some((_, n)) = &mut a.filled.running {
            *n = self.ids.rooms.len();
        }
    }

    pub fn on_room(&mut self, a: &mut App, v: &RoomView) {
        // Its last word on the way out would only bring it back for a moment.
        if v.out.is_some() && self.going.get(&v.id).is_some_and(|t| t.elapsed() < GOING) {
            return;
        }
        let new = self.ids.rooms.insert(v.id);
        self.count_rooms(a);
        // The room itself takes the place of the line that waits for it.
        let id = self.ids.chat(&v.id);
        if v.out.is_none() {
            a.waiting.retain(|w| w.id != id);
        }
        let s = &v.settings;
        let art = self.icon(&s.icon);
        let mut nicks = vec![];
        let (mut nick, mut own) = (String::new(), None);
        for (who, name, face) in &v.nicks {
            let who = self.ids.person(who);
            let art = if matches!(face, Icon::Letter) { None } else { Some(self.icon(face)) };
            if &*who == ME {
                nick.clone_from(name);
                own = art.as_ref().map(|art| portrait(face, art));
            }
            nicks.push((who, name.clone(), art));
        }
        let emoji = v
            .emoji
            .iter()
            .filter_map(|(name, f, _)| {
                let picture = self.pictures.file(f, Size::Small, a.calm())?;
                Some(Emoji { name: name.clone(), picture })
            })
            .collect();
        let knocks = v
            .waiting
            .iter()
            .map(|(who, by, _, back)| Knock {
                who: self.ids.person(who),
                by: self.ids.person(by),
                back: back.map(|(who, at)| (self.ids.person(&who), when::ago(at, a.clock))),
            })
            .collect();
        let voice = self.voice(a, &id, &v.voice);
        let watchers = self.watchers(&voice, &v.voice);
        let room = Room {
            name: s.name.clone(),
            art,
            members: v.members.iter().map(|(u, r)| (self.ids.person(u), role(*r))).collect(),
            nick,
            face: own,
            nicks,
            notify: match v.tell {
                Tell::All => Notify::All,
                Tell::Mentions => Notify::Mentions,
                Tell::Nothing => Notify::Nothing,
            },
            muted: v.muted,
            voice,
            watchers,
            knocks,
            out: v.out.as_ref().map(|h| self.ids.person(h)),
            offer: v.offer.as_ref().map(|h| self.ids.person(h)),
            since: v.since,
            offered: v.offered.as_ref().map(|h| self.ids.person(h)),
            emoji,
            history: s.history,
            rate: s.rate,
            relays: s.relays,
            relay: s.relay.clone(),
            limit: s.limit,
            approve: s.approve,
        };
        if let Some(c) = &v.code {
            a.codes.insert(id.clone(), c.clone());
        }
        let invites = v.invites.iter().map(|i| Invite {
            id: hex(&i.id.0),
            by: self.ids.person(&i.by),
            left: left(i.until, a.clock),
            history: i.history,
            used: i.used,
        });
        a.invites.insert(id.clone(), invites.collect());
        // The link may have been turned off, here or by someone else.
        let mine: Vec<bool> = v.invites.iter().filter(|i| Some(i.by) == self.ids.me).map(|i| i.history).collect();
        a.invite_links.retain(|(r, history), _| *r != id || mine.contains(history));
        let asks: Vec<Id> = room.knocks.iter().map(|k| k.who.clone()).collect();
        let was = a.room_mut(&id).map(|r| std::mem::replace(r, room.clone()));
        match was {
            Some(was) => {
                for who in asks.iter().filter(|u| !was.knocks.iter().any(|k| k.who == **u)) {
                    self.tell_knock(a, &id, who);
                }
            }
            None => a.rooms.push((id.clone(), room)),
        }
        // There is nothing left to set in a room that you are out of.
        if v.out.is_some() && a.view == View::Room && a.room_set == id {
            a.go(&id);
        }
        self.sort_rooms(a);
        self.views.rooms.insert(v.id, v.clone());
        a.chat_mut(&id);
        if self.goto == Some(v.id) {
            self.goto = None;
            a.shut();
            a.go(&id);
        }
        if new && self.making && v.members.len() == 1 {
            self.making = false;
            let invite = Dlg::Invite { room: id.clone(), history: false, all: false, fresh: true };
            a.wants(&invite);
            a.dlg = Some(invite);
            a.go(&id);
        }
        self.streams(a);
    }

    /// Opens the chat that was open last, or the first room if that one is gone. The core tells of them one by one, so
    /// it may still be on its way.
    pub fn land(&mut self, a: &mut App) -> bool {
        if a.view != crate::app::View::App || &*a.cur != "home" || a.rooms.is_empty() {
            return false;
        }
        let last: Id = self.kept.last.as_str().into();
        let inside = a.room(&last).is_some_and(|r| r.out.is_none());
        if inside || a.with(&last).is_some_and(|u| a.dms.contains(&u)) {
            a.go(&last);
        } else if last.is_empty() || a.told {
            a.go(&a.home());
        }
        &*a.cur != "home"
    }

    /// Rooms keep the order they were made or joined in, on every device.
    fn sort_rooms(&mut self, a: &mut App) {
        for (id, r) in &a.rooms {
            if !self.kept.order.iter().any(|o| **o == **id) {
                let later = |o: &String| a.room(o).is_some_and(|x| x.since > r.since);
                let at = self.kept.order.iter().position(later).unwrap_or(self.kept.order.len());
                self.kept.order.insert(at, id.to_string());
                self.kept.dirty = true;
            }
        }
        let order = &self.kept.order;
        a.rooms.sort_by_key(|(id, _)| order.iter().position(|o| **o == **id).unwrap_or(usize::MAX));
    }

    /// Who is in voice. Where you are goes by what you did last, not by what the core has heard of yet.
    fn voice(&self, a: &App, room: &Id, v: &[(String, Vec<Talker>)]) -> Vec<(Id, Vec<Id>)> {
        let mine = a.voice.as_ref().filter(|p| p.room == *room).map(|p| p.side.clone());
        let mut out: Vec<(Id, Vec<Id>)> = v
            .iter()
            .map(|(side, l)| {
                let side: Id = side.as_str().into();
                let here = mine.as_ref() == Some(&side);
                let l = l.iter().filter(|t| !t.watching).map(|t| self.ids.person(&t.who));
                (side, l.filter(|u| here || &**u != ME).collect())
            })
            .collect();
        if out.first().is_none_or(|(n, _)| !n.is_empty()) {
            out.insert(0, ("".into(), vec![]));
        }
        if let Some(side) = mine {
            match out.iter_mut().find(|(n, _)| *n == side) {
                Some((_, l)) if l.iter().any(|u| &**u == ME) => {}
                Some((_, l)) => l.push(ME.into()),
                None => out.push((side, vec![ME.into()])),
            }
        }
        out.retain(|(n, l)| n.is_empty() || !l.is_empty());
        out
    }

    /// Whoever only watches a stream can hear the call, too, so everyone sees that they are there.
    fn watchers(&self, voice: &[(Id, Vec<Id>)], v: &[(String, Vec<Talker>)]) -> Vec<Id> {
        let all = v.iter().flat_map(|(_, l)| l).filter(|t| t.watching).map(|t| self.ids.person(&t.who));
        let mut all: Vec<Id> = all.filter(|u| !voice.iter().any(|(_, l)| l.contains(u))).collect();
        all.sort();
        all.dedup();
        all
    }

    /// Everything about the people in voice that isn't where they are: what they show, and whether they hear you.
    pub fn streams(&mut self, a: &mut App) {
        let mut all: Vec<Talker> = vec![];
        for v in self.views.rooms.values() {
            all.extend(v.voice.iter().flat_map(|(_, l)| l.iter().cloned()));
        }
        all.extend(self.views.direct.values().flatten().cloned());
        let watched = |who: &Hash| {
            let l = all.iter().filter(|t| t.watches.contains(who) && t.who != *who);
            let mut l: Vec<Id> = l.map(|t| self.ids.person(&t.who)).collect();
            l.sort();
            l.dedup();
            l
        };
        let cut = a.net == Net::Reconnecting;
        let shaky: Vec<Id> = a.watch.iter().filter(|u| cut || a.person(u).lost).cloned().collect();
        let called = a.call.as_ref().filter(|c| c.since.is_some()).map(|c| c.with.clone());
        for (id, p) in &mut a.people {
            if &**id == ME {
                continue;
            }
            let h = self.ids.hash(id);
            let t = h.and_then(|h| all.iter().find(|t| t.who == h));
            // After a while without a sign they aren't in the list any more. In a call with them that changes nothing.
            let gone = p.lost && called.as_ref() == Some(id);
            (p.mute, p.deaf, p.lost) = t.map_or((false, false, gone), |t| (t.mute, t.deaf, t.quiet));
            p.stream = t.and_then(|t| {
                let s = t.shows.as_ref()?;
                let was = p.stream.take();
                Some(Stream {
                    title: s.title.clone(),
                    quality: quality(&s.quality),
                    steps: s
                        .layers
                        .iter()
                        .map(|l| quality(&format!("{}p{}", warble_screen::share::lines((l.0, l.1)), l.2)))
                        .collect(),
                    sound: s.sound,
                    watched_by: watched(&t.who),
                    far: t.far,
                    unfit: t.unfit,
                    small: s.small,
                    video: was.as_ref().and_then(|w| w.video.clone()),
                    still: was.filter(|w| w.title == s.title).and_then(|w| w.still),
                })
            });
        }
        if let (Some(s), Some(me)) = (&mut a.share, self.ids.me) {
            s.stream.watched_by = watched(&me);
        }
        look_at_net(a);
        let now = a.now;
        a.cut_off.extend(shaky.into_iter().filter(|u| a.stream(u).is_none()).map(|u| (u, now)).collect::<Vec<_>>());
        a.tidy();
        a.watch_again();
    }

    // ---- calls ----

    pub fn on_direct(&mut self, a: &mut App, who: &Hash, voice: Vec<Talker>) {
        let id = self.ids.person(who);
        let there = voice.iter().any(|t| t.who == *who && !t.watching);
        self.views.direct.insert(*who, voice);
        self.streams(a);
        let now = a.now;
        if let Some(c) = a.call.as_mut().filter(|c| c.with == id)
            && there
            && c.since.is_none()
        {
            c.since = Some(now);
            self.calling(false);
        }
    }

    // ---- messages ----

    pub fn on_chat(&mut self, a: &mut App, v: ChatView) {
        let id = self.ids.chat(&v.id);
        let new = !self.views.chats.contains_key(&id);
        self.list_dm(a, &id, !v.msgs.is_empty());
        self.heads.remove(&id);
        let c = a.chat_mut(&id);
        if new && c.draft.is_empty() {
            c.reply = v.reply.map(|h| h.hex().into());
            if v.draft.len() > crate::acts::chat::LONGEST {
                // It stays saved until something else is written.
                a.send(crate::cmd::Cmd::AttachText(id.clone(), v.draft.clone()));
            } else {
                c.draft.clone_from(&v.draft);
            }
            let c = a.chat_mut(&id);
            self.said.drafts.insert(id.clone(), (c.draft.clone(), c.reply.clone()));
        }
        self.views.chats.insert(id.clone(), v);
        self.show_chat(a, &id);
        self.sort_dms(a);
    }

    /// Puts a conversation into the sidebar once something was said in it.
    fn list_dm(&self, a: &mut App, id: &Id, said: bool) {
        if let Some(who) = a.with(id) {
            let listed = a.dms.contains(&who);
            if !listed && !a.requests.contains(&who) && !a.person(&who).blocked && said {
                a.dms.push(who);
            }
        }
    }

    /// The sidebar is complete in the first picture, although the chats themselves come after it.
    pub fn on_heads(&mut self, a: &mut App, all: Vec<api::Head>) {
        for h in all {
            let id = self.ids.chat(&h.id);
            self.list_dm(a, &id, h.last.is_some());
            let c = a.chat_mut(&id);
            (c.unread, c.at) = (h.unread, h.at);
            self.heads.insert(id, h.last.unwrap_or(0));
        }
        self.sort_dms(a);
    }

    /// The newest conversation comes first.
    fn sort_dms(&self, a: &mut App) {
        let last = |u: &Id| {
            let id = crate::app::dm(u);
            let head = self.heads.get(&id).copied().unwrap_or(0);
            let c = self.views.chats.get(&id);
            std::cmp::Reverse(c.and_then(|c| c.msgs.last()).map_or(head, |m| m.at))
        };
        a.dms.sort_by_key(last);
    }

    /// Makes the messages of a chat anew from what the core said last.
    pub fn show_chat(&mut self, a: &mut App, id: &Id) {
        let Some(v) = self.views.chats.remove(id) else { return };
        let was = std::mem::take(&mut a.chat_mut(id).msgs);
        let load = a.cur == *id;
        let msgs: Vec<Msg> = v
            .msgs
            .iter()
            .map(|m| {
                let mid: Id = m.id.hex().into();
                let old = was.iter().find(|x| x.id == mid);
                self.message(a, id, m, mid, old, false)
            })
            .collect();
        let quoted: Vec<Msg> =
            v.quoted.iter().map(|m| self.message(a, id, m, m.id.hex().into(), None, false)).collect();
        let looked = self.said.look == self.ids.hash(id) && self.said.look.is_some();
        let far = a.far;
        // It also gets longer when more of what was there all along is loaded, and what is at the top may go meanwhile.
        let at_end = v.newest && !a.chat(id).is_some_and(|c| c.later);
        let old = was.last().and_then(|l| msgs.iter().rposition(|m| m.id == l.id));
        let new = old.filter(|_| at_end).map_or(0, |i| msgs.len() - 1 - i);
        if new > 0 && load {
            if far > 0 {
                a.far = 2;
                a.below += new as u32;
                // What someone has scrolled up to stays where it is.
                a.shown += new;
            }
            if a.wide {
                a.missed += new as u32;
            }
        }
        if v.came && load {
            a.far = 2;
        }
        let c = a.chat_mut(id);
        (c.msgs, c.quoted) = (msgs, quoted);
        (c.unread, c.at) = if looked { (0, 0) } else { (v.unread, v.at) };
        let new = v.new.map(|(h, n)| (h.hex().into(), n));
        if new.as_ref().map(|(m, _)| m) != c.new.as_ref() {
            (c.new, c.missed) = new.map_or((None, 0), |(m, n)| (Some(m), n));
        }
        (c.more, c.later, c.asked) = (v.more, !v.newest, false);
        let late = v.late.as_ref().map(|(n, who, first)| (*n, self.ids.people(who), first.hex().into()));
        c.late = late.filter(|(.., first)| c.jumped.as_ref() != Some(first));
        c.flood = v.flood.as_ref().map(|h| self.ids.person(h)).filter(|f| c.ignored.as_ref() != Some(f));
        c.old = v.old.as_ref().map(|h| self.ids.person(h));
        (c.moved, c.waiting) = (v.moved, v.waiting);
        c.newer = v.newer.as_ref().map(|h| self.ids.person(h));
        a.arrive(id);
        self.views.chats.insert(id.clone(), v);
    }

    /// Opens the pictures that have come close to the screen, or the one that someone looks at by itself.
    /// Says whether anything looks different now.
    pub fn open_pictures(&mut self, a: &mut App) -> bool {
        self.pictures.begin();
        let mut changed = false;
        let of: HashSet<&Id> = a.near.iter().map(|(c, ..)| c).chain(self.viewed.iter().map(|(c, ..)| c)).collect();
        for id in of.into_iter().cloned().collect::<Vec<Id>>() {
            let Some(v) = self.views.chats.remove(&id) else { continue };
            let mut msgs = std::mem::take(&mut a.chat_mut(&id).msgs);
            // The newest are usually what someone looks at, so they come first.
            for (old, m) in msgs.iter_mut().zip(&v.msgs).rev() {
                let has = |k: &FileAt| k.0 == id && k.1 == old.id;
                if (a.near.iter().any(has) || self.viewed.iter().any(has)) && *old.id == *m.id.hex() {
                    let new = self.message(a, &id, m, old.id.clone(), Some(old), false);
                    changed |= !new.files.iter().map(Att::picture).eq(old.files.iter().map(Att::picture));
                    *old = new;
                }
            }
            a.chat_mut(&id).msgs = msgs;
            self.views.chats.insert(id, v);
        }
        self.pictures.end();
        changed
    }

    /// Takes the pictures that were let go out of the chats, or they would still be in memory.
    pub fn drop_pictures(&self, a: &mut App) -> bool {
        let open = self.pictures.open_ones();
        let mut dropped = false;
        for f in a.chats.values_mut().flat_map(|c| &mut c.msgs).flat_map(|m| &mut m.files) {
            let p = match f {
                Att::File(f) | Att::Picture(f) | Att::Clip(f) => &mut f.picture,
                Att::Link(l) => &mut l.still,
                Att::Ask(q) => &mut q.picture,
            };
            if p.as_ref().and_then(number).is_some_and(|n| !open.contains(&n)) {
                *p = None;
                dropped = true;
            }
        }
        dropped
    }

    /// `near` opens all its pictures, wherever it is shown.
    pub fn message(&mut self, a: &App, chat: &Id, m: &MsgView, id: Id, old: Option<&Msg>, near: bool) -> Msg {
        let close = |n: usize| near || a.near.contains(&(chat.clone(), id.clone(), n));
        let wait = m.wait.map(|w| match w {
            api::Wait::Net => Wait::Net,
            api::Wait::Anyone => Wait::Anyone,
            api::Wait::Versions => Wait::Versions,
            api::Wait::Until(ms) => Wait::Until(ms),
            api::Wait::Never => Wait::Never,
            api::Wait::Slowed => Wait::Slowed,
            api::Wait::Person(h) => Wait::Person(self.ids.person(&h)),
        });
        let mut files: Vec<Att> = vec![];
        for (i, (f, have)) in m.files.iter().enumerate() {
            let was = old.and_then(|o| o.files.get(i));
            let view = self.viewed.iter().any(|v| *v == (chat.clone(), id.clone(), i));
            files.push(self.file(a, f, have, was, close(i), view));
        }
        let shown = m.preview.as_deref().map(|p| (p, self.pictures.bytes(&p.still, close(files.len()))));
        let shown = shown.map(|(p, (still, pictured))| Link {
            url: p.url.clone(),
            // The card names the site that the link really leads to.
            site: crate::links::site(&p.url),
            title: p.title.clone(),
            text: p.text.clone(),
            still,
            pictured,
            length: (p.ms > 0).then(|| f64::from(p.ms) / 1000.0),
            plays: Video::read(&p.url).is_some(),
        });
        // A video can be played even if whoever sent it doesn't say what it is.
        let bare = || {
            let url = crate::format::first_link(&m.text).filter(|u| Video::read(u).is_some())?;
            let site = crate::links::site(url);
            Some(Link {
                url: url.into(),
                title: t!("Video on {site}", site = site),
                site,
                plays: true,
                ..Link::default()
            })
        };
        files.extend(shown.or_else(bare).map(Att::Link));
        if let Some(q) = &m.ask {
            let was = old.and_then(|o| {
                o.files.iter().find_map(|f| match f {
                    Att::Ask(q) => Some(q),
                    _ => None,
                })
            });
            let near = close(files.len());
            files.push(Att::Ask(self.question(a, chat, q, was, near)));
        }
        Msg {
            got: old.is_some_and(|o| o.got || o.wait.is_some() && wait.is_none()),
            id,
            who: self.ids.person(&m.who),
            at: m.time,
            text: match &m.command {
                Some((name, values)) => {
                    let values: Vec<_> = values.iter().map(|(n, v)| (n.clone(), self.filled(v))).collect();
                    a.command_text(chat, name, &values)
                }
                None => m.text.clone(),
            },
            edited: m.edited,
            re: m.re.map(|h| h.hex().into()),
            files,
            reactions: m.reactions.iter().map(|(e, l)| (e.clone(), self.ids.people(l))).collect(),
            wait,
            held: m.held,
            notice: m.notice.as_ref().map(|n| notice(&self.ids, n, a.with(chat))),
        }
    }

    fn file(&mut self, a: &App, f: &FileRef, have: &api::Have, old: Option<&Att>, near: bool, view: bool) -> Att {
        let was = match old {
            Some(Att::File(x) | Att::Picture(x) | Att::Clip(x)) => Some(x),
            _ => None,
        };
        let have = match have {
            api::Have::There => Have::There,
            api::Have::Nowhere => Have::Nowhere,
            api::Have::Coming(h, part) => Have::Coming(self.ids.person(h), *part),
            api::Have::Here if self.saved.contains_key(&f.id) => Have::Saved,
            api::Have::Here => Have::Here,
        };
        let here = matches!(have, Have::Here | Have::Saved);
        let mut x = File { name: f.name.clone(), size: f.size, have, ..File::default() };
        let still = a.calm();
        let kept = was.and_then(|w| w.picture.clone());
        match &f.kind {
            FileKind::Picture { w, h } => {
                x.shape = Some((*w, *h));
                if here {
                    let small =
                        if near { self.pictures.file(f, Size::Chat, still) } else { self.pictures.open_file(f, still) };
                    x.picture = small.or(kept);
                    if view {
                        x.picture = self.pictures.file(f, Size::Full, still).or(x.picture);
                        // Someone has asked for it already.
                        if x.picture.is_some() && self.pictures.shut(f, Size::Full) == Some(Shut::Huge) {
                            self.pictures.again(f, Size::Full);
                        }
                    }
                    if x.picture.is_none() {
                        x.shut = self.pictures.shut(f, if view { Size::Full } else { Size::Chat });
                    }
                }
                Att::Picture(x)
            }
            FileKind::Clip { w, h, ms, still } => {
                (x.shape, x.length) = (Some((*w, *h)), Some(f64::from(*ms) / 1000.0));
                x.picture = self.pictures.bytes(still, near).0;
                Att::Clip(x)
            }
            FileKind::Sound { ms } => {
                x.length = Some(f64::from(*ms) / 1000.0);
                Att::File(x)
            }
            FileKind::Other | FileKind::Later { .. } => Att::File(x),
        }
    }

    fn question(&mut self, a: &App, chat: &Id, v: &api::AskView, old: Option<&Question>, near: bool) -> Question {
        let q = &v.ask;
        let choices = q.choices.iter().enumerate().map(|(i, text)| {
            let picked = v.answers.iter().filter(|(_, c, _)| *c == Some(i as u32));
            Choice { text: text.clone(), who: picked.map(|(w, ..)| self.ids.person(w)).collect() }
        });
        let choices: Vec<Choice> = choices.collect();
        let picture = q.picture.as_ref().and_then(|f| {
            if near { self.pictures.file(f, Size::Chat, true) } else { self.pictures.open_file(f, true) }
        });
        let mine = v.answers.iter().find(|(w, ..)| Some(w) == self.ids.me.as_ref()).map(|(.., values)| values);
        let fields: Vec<Param> = q.fields.iter().map(param).collect();
        let draft = match (old, mine) {
            (Some(o), _) if o.draft.len() == fields.len() => o.draft.clone(),
            (_, Some(l)) if l.len() == fields.len() => l
                .iter()
                .map(|v| match self.filled(v) {
                    Filled::Person(p) => p.to_string(),
                    // The file itself went out, and may be gone by now.
                    Filled::File(_) => String::new(),
                    v => said(a, chat, &v),
                })
                .collect(),
            _ => fields.iter().map(|f| f.start.clone()).collect(),
        };
        let sent = mine.filter(|l| !l.is_empty()).map(|l| l.iter().map(|v| said(a, chat, &self.filled(v))).collect());
        // Whoever changes their answer goes on with that, unless they gave another one on another device meanwhile.
        let was = old.and_then(|o| o.was.clone()).filter(|w| sent.as_ref() == Some(w));
        Question {
            title: q.title.clone(),
            text: q.text.clone(),
            pictured: picture.is_some() || old.is_some_and(|o| o.pictured),
            picture,
            choices,
            draft,
            sent: sent.filter(|_| was.is_none()),
            was,
            fields,
            only: !q.only.is_empty(),
            open: q.open,
            closed: q.closed.clone(),
            won: q.won.map(|n| n as usize),
            voice: q.voice.then(|| chat.clone()),
            stream: q.stream.as_ref().map(|h| self.ids.person(h)),
        }
    }

    fn filled(&self, v: &Given) -> Filled {
        match v {
            Given::Text(s) => Filled::Text(s.clone()),
            Given::Person(h) => Filled::Person(self.ids.person(h)),
            Given::File(f) => Filled::File(f.name.clone().into()),
            Given::Time(t) => Filled::Time(*t),
        }
    }

    /// Where you are in voice after someone moved you.
    pub fn on_moved(&mut self, a: &mut App, by: &Hash, side: &str) {
        let Some(v) = &a.voice else { return };
        let to = Place { room: v.room.clone(), side: side.into() };
        a.join(&to.room.clone(), &to.side);
        self.said.voice = Some(to);
        let by = self.ids.person(by);
        a.moved(&by);
    }

    /// Someone wants to talk, or no longer does.
    pub fn on_ring(&mut self, a: &mut App, who: &Hash, on: bool) {
        let id = self.ids.person(who);
        if on && a.call.as_ref().is_some_and(|c: &Call| c.with == id) {
            return;
        }
        if on {
            a.ringing = Some(id);
        } else if a.ringing.as_ref() == Some(&id) {
            a.ringing = None;
        }
        self.ring(a, on);
    }
}

/// What someone is called whose name hasn't come yet.
fn named(name: &str, me: bool) -> String {
    match name {
        "" if me => t!("You"),
        "" => t!("Someone"),
        _ => name.to_owned(),
    }
}

/// How long a device can be out of sight before Warble asks whether to remove it. It still has the keys to every room.
const OLD: i64 = 90 * 86_400_000;

/// Until when a status stays.
fn until(t: Option<i64>, now: i64) -> String {
    // It never takes longer than a day.
    let Some(t) = t else { return t!("Never") };
    let time = when::clock(t);
    let time = if when::days(t, now) < 0 { t!("tomorrow, {time}", time = time) } else { time };
    t!("Until {time}", time = time)
}

/// Says the days again that were written down earlier, because it may be another day by now, or another time zone.
pub(super) fn say_days_again(a: &mut App, said: &mut Said) {
    if let Some(t) = said.until
        && a.me.clear == said.note.1
    {
        a.me.clear = until(Some(t), a.clock);
        said.note.1.clone_from(&a.me.clear);
    }
    for d in devices(&said.devices, a.clock) {
        if let Some(x) = a.devices.iter_mut().find(|x| x.id == d.id) {
            x.seen = d.seen;
        }
    }
}

/// Two that go by the same name also say since when they are there, or nobody could tell which one to remove.
fn devices(all: &[api::DeviceView], now: i64) -> Vec<Device> {
    let name = |d: &api::DeviceView| d.name.to_lowercase();
    let one = |d: &api::DeviceView| {
        let mut out = device(d, now);
        if all.iter().filter(|x| name(x) == name(d)).count() > 1 {
            out.seen += &format!(". {}", t!("Added {when}", when = when::moment(d.made, now)));
        }
        out
    };
    all.iter().map(one).collect()
}

fn device(d: &api::DeviceView, now: i64) -> Device {
    let small = ["laptop", "book"].iter().any(|w| d.name.to_lowercase().contains(w));
    let away = now - d.seen;
    Device {
        id: d.id.hex().into(),
        name: if d.name.is_empty() { t!("New device") } else { d.name.clone() },
        system: d.system.clone(),
        icon: if small { "laptop" } else { "monitor" },
        seen: if d.here {
            t!("this device")
        } else if d.online {
            t!("online now")
        } else {
            t!("last seen {when}", when = when::ago(d.seen, now))
        },
        here: d.here,
        old: !d.here && away > OLD,
    }
}

fn notice(ids: &Ids, n: &api::Notice, with: Option<Id>) -> Notice {
    let p = |h: &Hash| ids.person(h);
    // Whoever called, it was a call with the other person.
    let other = |h: &Hash| with.clone().unwrap_or_else(|| p(h));
    match n {
        api::Notice::Made { by } => Notice::Made { by: p(by) },
        api::Notice::Joined { who, by, like, open } => {
            Notice::Joined { who: p(who), by: p(by), like: like.clone(), open: *open }
        }
        api::Notice::Bot { who, by } => Notice::BotAdded { who: p(who), by: p(by) },
        api::Notice::DeviceAdded { who } => Notice::DeviceAdded { who: p(who) },
        api::Notice::DeviceGone { who } => Notice::DeviceGone { who: p(who) },
        api::Notice::Removed { who, by, cleared, links } => {
            Notice::Removed { who: ids.people(who), by: p(by), cleared: *cleared, link: *links }
        }
        // Nobody does that to someone who leaves.
        api::Notice::Left { who } => Notice::Left { who: p(who) },
        api::Notice::Reset { who } => Notice::Reset { who: p(who) },
        api::Notice::Named { who, old, new } => Notice::Named { who: p(who), old: old.clone(), new: new.clone() },
        api::Notice::Owner { who } => Notice::Owner { who: p(who) },
        api::Notice::Overruled { who, by, role } => Notice::Overruled { who: ids.people(who), by: p(by), role: *role },
        api::Notice::TwoWays { who } => Notice::TwoWays { who: p(who) },
        api::Notice::Newer { who } => Notice::Newer { who: p(who) },
        api::Notice::Call { who, ms: Some(ms) } => Notice::Call { who: other(who), length: f64::from(*ms) / 1000.0 },
        api::Notice::Call { who, ms: None } => Notice::Missed { who: other(who), out: Some(who) == ids.me.as_ref() },
        api::Notice::HungUp { who } if Some(who) == ids.me.as_ref() => Notice::Called { who: other(who) },
        api::Notice::HungUp { who } => Notice::Missed { who: other(who), out: false },
        api::Notice::TurnedDown { who } => Notice::TurnedDown { who: other(who) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(quality("1080p60"), "1080p, 60 fps");
        assert_eq!(quality("Source"), "Source");
        assert_eq!(left(5 * 86_400_000 + 1, 0), "5 days left");
        assert_eq!(left(1000, 5000), "Less than an hour left");
    }

    #[test]
    fn devices_with_the_same_name() {
        let now = when::now();
        let d = |id: u8, name: &str, days: i64| api::DeviceView {
            id: Hash([id; 48]),
            name: name.into(),
            system: "Linux".into(),
            online: true,
            seen: now,
            made: now - days * 86_400_000,
            here: id == 1,
        };
        let all: Vec<String> =
            devices(&[d(1, "PC", 40), d(2, "Laptop", 30), d(3, "pc", 20)], now).into_iter().map(|d| d.seen).collect();
        assert!(all[0].starts_with("this device. Added ") && all[2].starts_with("online now. Added "), "{all:?}");
        assert_ne!(all[0].split_once('.').unwrap().1, all[2].split_once('.').unwrap().1);
        assert_eq!(all[1], "online now");
    }

    #[test]
    fn a_connection_that_is_gone() {
        let mut s = crate::demo::screen("main", (1100.0, 760.0), false).unwrap();
        let a = &mut s.app;
        let owls = a.voice.clone().unwrap().room;
        let all: Vec<Id> = a.room(&owls).unwrap().channel("").iter().filter(|u| &***u != ME).cloned().collect();
        assert!(all.len() > 1);
        a.net = Net::Ok;
        a.edit(&all[0]).lost = true;
        look_at_net(a);
        assert!(a.net == Net::Ok, "it is only one of them");
        for (u, p) in &mut a.people {
            (p.lost, p.how) = (all.contains(u), t!("Reconnecting"));
        }
        look_at_net(a);
        assert!(a.net == Net::Reconnecting);
        // They drop out of the list one after the other.
        for n in (0..all.len()).rev() {
            a.room_mut(&owls).unwrap().voice[0].1.retain(|u| &**u == ME || all[..n].contains(u));
            look_at_net(a);
            assert!(a.net == Net::Reconnecting, "{n} left");
        }
        a.edit(&all[0]).how = t!("Direct");
        look_at_net(a);
        assert!(a.net == Net::Ok, "someone can be reached again");
        // With only one other, nobody knows whose fault it is, also once they are gone from the list.
        for p in a.people.values_mut() {
            (p.lost, p.how) = (true, t!("Reconnecting"));
        }
        a.room_mut(&owls).unwrap().voice[0].1.push(all[0].clone());
        look_at_net(a);
        assert!(a.net == Net::Ok && a.missing.as_ref() == Some(&all[0]));
        a.room_mut(&owls).unwrap().voice[0].1.retain(|u| &**u == ME);
        look_at_net(a);
        assert_eq!(a.missing.as_ref(), Some(&all[0]));
        a.edit(&all[1]).how = t!("Direct");
        look_at_net(a);
        assert_eq!(a.missing, None);
    }

    #[test]
    fn days_change_at_midnight() {
        let mut a = crate::demo::app();
        let ms = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        a.clock = ms("2026-12-03T23:50:00Z");
        let laptop = api::DeviceView {
            id: Hash([7; 48]),
            name: "Laptop".into(),
            system: String::new(),
            online: false,
            seen: ms("2026-12-03T20:00:00Z"),
            made: 0,
            here: false,
        };
        a.devices = vec![device(&laptop, a.clock)];
        a.me.clear = until(Some(ms("2026-12-04T00:20:00Z")), a.clock);
        let mut said = Said {
            until: Some(ms("2026-12-04T00:20:00Z")),
            note: ("Getting food".into(), a.me.clear.clone()),
            devices: vec![laptop],
            ..Said::default()
        };
        assert_eq!((&*a.me.clear, &*a.devices[0].seen), ("Until tomorrow, 12:20 AM", "last seen earlier today"));
        a.clock = ms("2026-12-04T00:01:00Z");
        say_days_again(&mut a, &mut said);
        assert_eq!((&*a.me.clear, &*a.devices[0].seen), ("Until 12:20 AM", "last seen yesterday"));
        assert_eq!(said.note.1, a.me.clear, "nothing new is sent to friends");
        // Someone is picking another time right now.
        a.me.clear = "30 min".into();
        say_days_again(&mut a, &mut said);
        assert_eq!(a.me.clear, "30 min");
    }

    #[test]
    fn a_line_that_comes_back_while_nobody_talks() {
        let mut s = crate::demo::screen("main", (1100.0, 760.0), false).unwrap();
        let a = &mut s.app;
        let owls = a.voice.clone().unwrap().room;
        let all: Vec<Id> = a.room(&owls).unwrap().channel("").iter().filter(|u| &***u != ME).cloned().collect();
        a.room_mut(&owls).unwrap().voice[0].1.retain(|u| &**u == ME || *u == all[0]);
        a.edit(&all[0]).lost = true;
        a.net = Net::Ok;
        look_at_net(a);
        assert_eq!(a.missing.as_ref(), Some(&all[0]));
        // They can be reached again a moment before the computer counts as online, and then nothing changes any more.
        online(a, false);
        a.edit(&all[0]).lost = false;
        look_at_net(a);
        assert!(a.net == Net::Off);
        online(a, true);
        assert!(a.net == Net::Ok);
        assert_eq!(a.missing, None);
    }

    #[test]
    fn streams_open_again_after_a_cut() {
        let mut s = crate::demo::screen("main", (1100.0, 760.0), false).unwrap();
        let a = &mut s.app;
        let bob: Id = "bob".into();
        a.watch(&bob);
        let stream = a.edit(&bob).stream.take();
        assert!(stream.is_some());
        a.cut_off.push((bob.clone(), a.now));
        a.tidy();
        a.watch_again();
        assert!(!a.watch.contains(&bob));
        a.panel = false;
        a.edit(&bob).stream = stream;
        a.watch_again();
        assert!(a.watch.contains(&bob) && a.panel && a.cut_off.is_empty());
    }

    #[test]
    fn a_call_is_with_the_other_person() {
        let (me, bob) = (Hash([1; 48]), Hash([2; 48]));
        let ids = Ids { me: Some(me), ..Ids::default() };
        for who in [me, bob] {
            let n = |ms| notice(&ids, &api::Notice::Call { who, ms }, Some(ids.person(&bob)));
            assert!(matches!(n(Some(1000)), Notice::Call { who, .. } if who == ids.person(&bob)));
            let Notice::Missed { who: named, out } = n(None) else { panic!("nobody answered") };
            assert_eq!((named, out), (ids.person(&bob), who == me));
            // Whoever hangs up doesn't read that the other one didn't answer.
            match notice(&ids, &api::Notice::HungUp { who }, Some(ids.person(&bob))) {
                Notice::Called { who: named } => assert_eq!((named, who), (ids.person(&bob), me)),
                Notice::Missed { who: named, out } => assert_eq!((named, who, out), (ids.person(&bob), bob, false)),
                _ => panic!("it is about a call"),
            }
        }
    }
}
