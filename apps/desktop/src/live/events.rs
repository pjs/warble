// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the core says, one thing at a time.

use std::collections::{BTreeMap, HashMap};

use warble_core::api::{self, Event, Joining, Linking};
use warble_core::bots::Tell;
use warble_core::{Cmd as Do, Core};
use warble_crypto::Hash;
use warble_keys::Help;
use warble_sync::log::FileKind;
use warble_ui::Ask;
use warble_voice::Sound;

use super::ids::Ids;
use super::{Join, Live, door};

use crate::app::{App, ClockOff, Net, Used, View, Waiting, act, dm};
use crate::cmd::{Cmd, Picked};
use crate::dialog::Dlg;
use crate::model::{Art, Bot, Id, ME, Msg, MyBot, Notify};
use crate::os::{self, Look, Note};
use crate::view::setup::Step;
use crate::{dlg, t, when};

/// Says on the screen why something didn't work. The core's own words are for the log.
fn plain(why: &str) -> String {
    let has = |l: &[&str]| l.iter().any(|w| why.contains(w));
    let (full, shut) =
        if cfg!(windows) { ("(os error 112)", "(os error 5)") } else { ("(os error 28)", "(os error 13)") };
    if has(&["enough free space", "disk is full", full]) {
        t!("There isn’t enough free space on this disk")
    } else if has(&[shut]) {
        t!("Warble isn’t allowed to use that file or folder")
    } else if has(&["the file changed while"]) {
        t!("The file changed while Warble was reading it")
    } else if has(&["an admin removed this bot"]) {
        t!("An admin removed this bot, so only an admin can let it back in")
    } else if has(&["not allowed to"]) {
        // The buttons for it go away with the role, so it was taken from them at this moment.
        t!("Only the owner and admins can do that")
    } else if has(&["you share no room with them"]) {
        t!("You don’t share a room with them any more")
    } else if has(&["this bot is from an early version"]) {
        t!("This bot is from an early version. Remove it and set it up again.")
    } else {
        t!("That didn’t work")
    }
}

/// The same as a second line, which stays empty if it would say nothing.
fn reason(why: &str) -> String {
    let known = plain(why);
    if known == t!("That didn’t work") { String::new() } else { format!("{known}.") }
}

/// Why a bot doesn't run. What its own files are to blame for is told as it comes, in the words of whatever read them.
fn trouble(why: &str) -> String {
    if why == "its folder is gone" {
        t!("Its folder is gone.")
    } else if why.starts_with("It crashed and") {
        t!("It crashed and is starting again. Its log says why.")
    } else if let Some(n) = why.strip_prefix("It crashed ").and_then(|w| w.split(' ').next()) {
        t!("It crashed {n} times in a row. Its log says why.", n = n)
    } else {
        let known = plain(why);
        if known == t!("That didn’t work") { why.to_owned() } else { known }
    }
}

/// Why none of several files was sent.
fn gone(names: &[String]) -> String {
    let more = if names.len() > 3 { ", …" } else { "" };
    let names = names[..names.len().min(3)].join(", ");
    t!("Nothing was sent, because these files aren’t there any more: {names}", names = format!("{names}{more}"))
}

/// Why a file wasn't sent.
fn unread(name: &str, why: &str) -> String {
    let has = |l: &[&str]| l.iter().any(|w| why.contains(w));
    let (gone, used, shut): (&[&str], &[&str], &str) = if cfg!(windows) {
        (&["(os error 2)", "(os error 3)"], &["(os error 32)", "(os error 33)"], "(os error 5)")
    } else {
        (&["(os error 2)", "(os error 20)"], &[], "(os error 13)")
    };
    if has(gone) {
        t!("Nothing was sent, because {name} isn’t there any more", name = name)
    } else if has(used) {
        t!("Nothing was sent, because another program is using {name}", name = name)
    } else if has(&[shut]) {
        t!("Nothing was sent, because Warble isn’t allowed to read {name}", name = name)
    } else if has(&["the file changed while"]) {
        t!("Nothing was sent, because {name} changed while Warble was reading it", name = name)
    } else {
        let known = plain(why);
        let sorry = t!("Nothing was sent, because {name} can’t be read", name = name);
        if known == t!("That didn’t work") { sorry } else { known }
    }
}

impl Live {
    pub fn heard(&mut self, a: &mut App, e: Event) {
        match e {
            Event::Fresh => {
                self.signed(false);
                self.fresh(a);
            }
            Event::TakenOff => self.said.taken_off = true,
            Event::WasReset => self.said.was_reset = true,
            Event::CantOpen(_) => {
                let until = Some(a.now + 20.0);
                let pc = a.os.pc();
                let note = a.toast(t!("Some of your rooms and chats can’t be opened"));
                note.more = t!(
                    "They come from another version of Warble, or their data is damaged. They’re still on this {pc}.",
                    pc = pc
                );
                (note.bad, note.until) = (true, until);
            }
            Event::CantSave(yes) => {
                if let Some(id) = self.said.cant_save.take() {
                    a.untoast(id);
                }
                if yes {
                    let (text, more) = if os::is_full(&self.dir) {
                        (t!("This disk is full"), t!("New messages and files come once there is space again."))
                    } else {
                        let folder = os::nice(&self.dir);
                        let more = t!(
                            "Check that it may write to {folder}. Until then, new messages and files don’t come.",
                            folder = folder
                        );
                        (t!("Warble can’t save anything"), more)
                    };
                    let note = a.toast(text);
                    (note.more, note.icon, note.bad, note.until) = (more, Some("circle-alert"), true, None);
                    self.said.cant_save = Some(note.id);
                }
            }
            Event::Loaded => {
                a.told = true;
                // The first picture follows right after this, and is to have the chat in it.
                self.land(a);
            }
            Event::Me(v) => {
                self.signed(true);
                self.on_me(a, &v);
                self.system.look_nearby();
                self.said.note = (a.me.note.clone(), a.me.clear.clone());
                self.follow_login(a);
            }
            Event::Person(v) => self.on_person(a, &v),
            Event::Room(v) => self.on_room(a, &v),
            Event::RoomGone(h) => self.on_room_gone(a, &h),
            Event::Renewed { old, new } => self.on_renewed(a, &old, &new),
            Event::Direct { who, voice } => self.on_direct(a, &who, voice),
            Event::Online(yes) => {
                if !yes && a.net != Net::Off && (a.voice.is_some() || a.call.is_some()) {
                    self.play(Sound::Lost);
                }
                super::feed::online(a, yes);
            }
            Event::Chat(v) => self.on_chat(a, *v),
            Event::Heads(all) => self.on_heads(a, all),
            Event::Requests(l) => self.on_requests(a, l),
            Event::Words(w) => {
                a.seed = w.into_iter().map(str::to_owned).collect::<Vec<_>>().into();
                if std::mem::take(&mut self.renewing) {
                    a.toast(t!("Your identity was reset")).icon = Some("shield-check");
                    a.wishes.push(act(|a, c| a.ask(c, Dlg::recovery(None))));
                }
            }
            Event::Unlocked(yes) => a.wishes.push(act(move |a, c| a.unlocked(c, yes))),
            Event::NeedsLock => {
                a.toasts.retain(|t| t.icon != Some("hard-drive"));
                // The lock closed again in the meantime, so it asks once more and then does the same.
                self.refused = self.last.take();
                if let Some(again) = self.refused.take() {
                    a.wishes.push(act(move |a, c| {
                        let again = again.clone();
                        a.lock(c, t!("Warble needs to know that it’s you."), move |a, _| {
                            a.send(again.clone());
                        });
                    }));
                }
            }
            Event::Linking(l) => self.on_linking(a, l),
            Event::InviteInfo(r) => {
                let link = self.reading.clone();
                match r {
                    Ok(i) => {
                        let d = door(&link, &i);
                        self.opened = Some((link, i));
                        a.wishes.push(act(move |a, c| a.at_door(c, d.clone())));
                    }
                    Err(why) => {
                        let expired = why.contains("expired");
                        a.bad_invite(if expired {
                            let pc = a.os.pc();
                            t!("This invite has expired. Ask for a new one. If that doesn’t work either, check your {pc}’s date.", pc = pc)
                        } else {
                            t!("That isn’t a Warble invite.")
                        });
                    }
                }
            }
            Event::Invited(l) => self.link = self.link.take().or(Some(l)),
            Event::DmInfo(r) => self.on_dm_info(a, r),
            Event::Joining(room, j) => self.on_joining(a, room, j),
            Event::OtherVersion(room) => {
                let room = a.room(&self.ids.chat(&room)).map(|r| r.name.clone()).unwrap_or_default();
                let t = a.toast(t!(
                    "Someone tried to join {room} with another version of Warble. Update Warble on both computers.",
                    room = room
                ));
                (t.icon, t.until) = (Some("triangle-alert"), None);
            }
            Event::InviteLink { room, link, history, .. } => {
                let key = (self.ids.chat(&room), history);
                self.invites.remove(&key);
                a.invite_links.insert(key, link);
            }
            Event::DmLink(l) => {
                a.link_waits = l.is_none();
                a.my_link = l.unwrap_or_default();
            }
            Event::Sent { chat, msg, text, post } => {
                if let Some(n) = post {
                    self.posts.done(n);
                }
                self.show_link(a, chat, msg, &text);
            }
            Event::Unsaid { chat, post } => {
                let chat = self.ids.chat(&chat);
                if let Some(was) = self.posts.done(post) {
                    self.take_back(a, &chat, was);
                }
            }
            Event::Told(t) => self.on_told(a, &t),
            Event::Untold(l) => {
                let gone: Vec<_> = l.iter().map(Hash::hex).collect();
                self.system.unsay(&gone);
                a.on_gone(&gone);
            }
            Event::ReadElsewhere(l) => {
                let read: Vec<_> = l.iter().map(Hash::hex).collect();
                self.system.unsay(&read);
            }
            Event::Retold { msg, text } => {
                if a.prefs.show_text {
                    self.system.say_anew(&msg.hex(), crate::format::plain(&text));
                }
            }
            Event::Found { text, chat, hits } => {
                let asked = match &a.dlg {
                    Some(Dlg::Search(s)) => {
                        crate::view::search::words(&s.text) == text
                            && s.one.as_ref().and_then(|c| self.ids.hash(c)) == chat
                    }
                    _ => false,
                };
                if asked {
                    let mut out = vec![];
                    for (h, m) in &hits {
                        let c = self.ids.chat(h);
                        let id: Id = m.id.hex().into();
                        out.push((c.clone(), self.message(a, &c, m, id, None, true)));
                    }
                    a.found = out;
                }
            }
            Event::File { id, saved } => self.on_file(a, id, saved),
            Event::Files(l) => {
                self.used = l;
                self.count_space(a);
            }
            Event::Ringing { who, on } => {
                self.on_ring(a, &who, on);
                let u = self.ids.person(&who);
                if on && a.ringing.as_ref() == Some(&u) {
                    let away = a.hidden || !self.in_front();
                    // Windows only keeps its own in a list there, and everywhere else they come up.
                    a.over_game = cfg!(windows) && away && os::is_game_in_front();
                    self.system.call(a, &u, away);
                } else if !on {
                    self.system.call(a, &u, false);
                }
            }
            Event::Moved { by, side } => {
                self.play(Sound::Moved);
                self.on_moved(a, &by, &side);
            }
            Event::InCall(Some(h)) => {
                let want = a.voice.as_ref().and_then(|v| self.ids.hash(&v.room));
                let want = want.or_else(|| a.call.as_ref().and_then(|c| self.ids.hash(&c.with)));
                if want.is_none() || want == Some(h) {
                    self.said.in_call = Some(h);
                }
                self.forget_other_call(a);
            }
            Event::InCall(None) => {
                // While a new call is on its way, this is still about the one before.
                if self.said.in_call.take().is_some() {
                    if a.voice.is_some() || a.call.is_some() {
                        self.play(Sound::Leave);
                    }
                    self.gone_from_call(a);
                }
            }
            Event::CallGone(who) => {
                // It was shown as soon as it was taken.
                let who = self.ids.person(&who);
                if self.said.in_call.is_none() && a.call.as_ref().is_some_and(|c| c.with == who) {
                    self.play(Sound::Leave);
                    self.gone_from_call(a);
                }
            }
            Event::InCallOn(d) => {
                let id = d.hex();
                let text = match a.devices.iter().find(|x| *x.id == *id) {
                    Some(x) => t!("You’re now in voice on {device}", device = x.name),
                    None => t!("You’re now in voice on another device"),
                };
                // Whoever is at the other device sees it once they are back at this one.
                self.forget_other_call(a);
                let t = a.toast(text);
                (t.icon, t.until) = (Some("volume-2"), None);
                self.said.call_on = Some(t.id);
            }
            Event::Missed { who, out } => self.on_missed(a, &who, out),
            Event::ClockOff { ms, sure } => {
                let by = when::whole_days(ms.unsigned_abs());
                a.clock_off = (ms != 0).then_some(ClockOff { by, ahead: ms > 0, sure });
            }
            Event::NewerSeen { from, list } => {
                let who = a.name(&self.ids.person(&from));
                self.system.newer_seen(who, list);
            }
            Event::Notice(text) => self.system.notice(text, false),
            Event::Weighed(n) => a.history_size = n,
            Event::Exported(r) => {
                a.toasts.retain(|t| t.icon != Some("hard-drive"));
                match r {
                    Ok(()) => a.toast(t!("Backup saved")).icon = Some("circle-check"),
                    Err(why) => {
                        a.fault(t!("The backup couldn’t be saved")).more = reason(&why);
                    }
                }
            }
            Event::Restored(r) => {
                a.opening = false;
                self.on_restored(a, r);
            }
            Event::RelayWorks(yes) => {
                a.testing = false;
                if yes {
                    a.toast(t!("Your relay works")).icon = Some("circle-check");
                } else {
                    a.fault(t!("That relay didn’t answer"));
                }
            }
            Event::SafetyNumber { who, number } => {
                a.safety.insert(self.ids.person(&who), number);
            }
            Event::Bots(t) => self.on_bots(a, t),
            Event::Offered(yes) => a.offered(yes),
            Event::Broken => {
                a.filled.broken = true;
                if let Some(id) = self.said.cant_save.take() {
                    a.untoast(id);
                }
                let note = a.toast(t!("Warble’s saved data is damaged"));
                note.more = t!("Some of it can’t be read or saved any more. Restart Warble to see what you can do.");
                (note.icon, note.bad, note.until) = (Some("circle-alert"), true, None);
                note.button = Some((t!("Restart"), act(|a, _| (a.again, a.quit) = (true, true))));
            }
            Event::CantStart => {
                (a.view, a.step) = (View::Setup, Step::Shut);
                (a.dlg, a.menu) = (None, None);
                a.toasts.clear();
                a.filled.wrong = Some(if a.filled.broken {
                    t!("It’s damaged. Nothing was deleted, and after a restart Warble shows what you can do.")
                } else if os::is_full(&self.dir) {
                    t!("Nothing was deleted, but this disk is full. Free some space, then try again.")
                } else {
                    let folder = os::nice(&self.dir);
                    t!("Nothing was deleted. Check that Warble may write to {folder}, then try again.", folder = folder)
                });
                // Started with the computer, it would seem to run.
                self.show_main(a);
            }
            Event::Refused(why) => {
                self.renewing = false;
                a.toasts.retain(|t| t.icon != Some("hard-drive"));
                log::warn!("refused: {why}");
                // The page before anyone is signed in waits for an answer, too.
                a.filled.asking = false;
                a.didnt_work(plain(&why));
            }
            Event::Unread { name, why } => {
                log::warn!("a file can't be sent: {why}");
                a.didnt_work(unread(&name, &why));
            }
            Event::Gone(names) => a.didnt_work(gone(&names)),
            Event::Stopped => {}
        }
    }

    /// Notes whether there is a database that would be missed.
    fn signed(&mut self, yes: bool) {
        self.kept.dirty |= std::mem::replace(&mut self.kept.signed, yes) != yes;
    }

    fn forget_other_call(&mut self, a: &mut App) {
        if let Some(id) = self.said.call_on.take() {
            a.untoast(id);
        }
    }

    /// Nobody is signed in here, or nobody any more.
    fn fresh(&mut self, a: &mut App) {
        let linked = std::mem::take(&mut self.kept.linked);
        let (left, step) = (linked || a.is_inside(), first_step(a.view, a.step, linked));
        self.ids = super::Ids::default();
        self.views = super::Views::default();
        self.said.voice = None;
        self.said.call = None;
        self.said.drafts.clear();
        self.posts.clear();
        self.held.clear();
        self.people.clear();
        self.strangers.clear();
        self.saved.clear();
        self.bots.clear();
        self.invites.clear();
        self.opening.clear();
        self.clips.clear();
        self.probed.clear();
        self.used.clear();
        self.going.clear();
        self.reading.clear();
        self.joins.clear();
        (self.opened, self.goto) = (None, None);
        (self.picking, self.framing) = (None, None);
        (self.last, self.refused, self.rejoin) = (None, None, None);
        (self.making, self.renewing) = (false, false);
        // Nothing about whoever was signed in here stays with the settings, nor what they pasted or were told.
        let k = &mut self.kept;
        k.order.clear();
        k.last.clear();
        k.saved.clear();
        k.spots.retain(|w, _| !w.starts_with("pop "));
        k.rejoin = None;
        k.save_both(&self.dir);
        super::forget_all_pasted(&self.dir);
        self.system.unsay_all();
        *a = App {
            os: a.os,
            size: a.size,
            now: a.now,
            clock: a.clock,
            dark_system: a.dark_system,
            calm_system: a.calm_system,
            prefs: a.prefs.clone(),
            core: a.core.clone(),
            system: a.system.clone(),
            bots_folder: a.bots_folder.clone(),
            mics: std::mem::take(&mut a.mics),
            speakers: std::mem::take(&mut a.speakers),
            talk_commands: a.talk_commands,
            no_stream_sound: a.no_stream_sound,
            opacity: a.opacity,
            desk_keys: a.desk_keys.clone(),
            spelled: std::mem::take(&mut a.spelled),
            helper: a.helper,
            admin: a.admin,
            update: a.update.clone(),
            key_in_file: a.key_in_file,
            view: View::Setup,
            filled: if left {
                Default::default()
            } else {
                crate::view::setup::Filled { signed: false, ..a.filled.clone() }
            },
            step,
            hidden: a.hidden,
            ..App::default()
        };
        let taken_off = std::mem::take(&mut self.said.taken_off);
        let was_reset = std::mem::take(&mut self.said.was_reset);
        if taken_off || was_reset {
            let t = a.toast(t!("This {pc} was signed out", pc = a.os.pc()));
            (t.icon, t.until) = (Some("log-out"), None);
            t.more = if was_reset {
                t!("You reset your identity. Use the recovery code you got then.")
            } else {
                t!("Another of your devices removed it.")
            };
        }
    }

    fn on_room_gone(&mut self, a: &mut App, h: &Hash) {
        let id = self.ids.chat(h);
        self.going.remove(h);
        self.ids.rooms.remove(h);
        self.count_rooms(a);
        self.views.rooms.remove(h);
        self.views.chats.remove(&id);
        self.said.drafts.remove(&id);
        a.rooms.retain(|(r, _)| *r != id);
        a.chats.remove(&id);
        if let Some(u) = a.with(&id) {
            a.dms.retain(|x| *x != u);
        }
        if a.voice.as_ref().is_some_and(|v| v.room == id) {
            self.gone_from_call(a);
        }
        if a.cur == id || a.room_set == id && a.view == View::Room {
            a.go(&a.home());
        }
    }

    /// The chat with someone goes on under their new identity, also if it is open.
    fn on_renewed(&mut self, a: &mut App, old: &Hash, new: &Hash) {
        let (was, now) = (self.ids.person(old), self.ids.person(new));
        let (from, to) = (crate::app::dm(&was), crate::app::dm(&now));
        if let Some(d) = self.said.drafts.remove(&from) {
            self.said.drafts.insert(to.clone(), d);
        }
        if let Some(c) = a.chats.remove(&from) {
            a.chats.insert(to.clone(), c);
        }
        if let Some(v) = self.views.chats.remove(&from) {
            self.views.chats.insert(to.clone(), v);
        }
        a.dms.retain(|u| *u != now);
        for u in a.dms.iter_mut().filter(|u| **u == was) {
            u.clone_from(&now);
        }
        if a.cur == from {
            a.cur = to;
        }
    }

    fn on_requests(&mut self, a: &mut App, l: Vec<api::RequestView>) {
        a.requests = l.iter().map(|r| self.ids.person(&r.who)).collect();
        a.dms.retain(|u| !a.requests.contains(u));
        for r in l {
            let u = self.ids.person(&r.who);
            let color = super::feed::color(&r.who);
            let p = a.edit(&u);
            if p.name.is_empty() {
                p.name = r.name;
                color.clone_into(&mut p.color);
            }
            p.detail = t!("Until you accept");
            let id: Id = format!("request {u}").into();
            let m = Msg { id, who: u.clone(), at: r.at, text: r.text, ..Msg::default() };
            a.chat_mut(&dm(&u)).msgs = vec![m];
        }
        if &*a.cur == "req" && a.requests.is_empty() {
            a.go(&a.home());
        }
    }

    fn on_linking(&mut self, a: &mut App, l: Linking) {
        let setup = a.view == View::Setup;
        match l {
            Linking::Code { words, until } => {
                a.link_words = words.into_iter().map(str::to_owned).collect::<Vec<_>>().into();
                a.link_minutes = ((until - a.clock).max(0) as f64 / 60_000.0).round() as u32;
            }
            Linking::Digits => {
                if matches!(a.dlg, Some(Dlg::LinkDevice { step: 0, .. })) {
                    dlg!(a, Dlg::LinkDevice { step, digits, .. } => { *step = 1; digits.clear(); });
                    a.asks.push(Ask::Focus("first".into(), false));
                }
            }
            // It may have been stopped just now.
            Linking::Show(_) if !a.filled.asking => {}
            Linking::Show(d) => {
                a.filled.digits = d.into();
                a.filled.asking = false;
                a.step = Step::Digits;
            }
            Linking::Done(name) => {
                if matches!(a.dlg, Some(Dlg::LinkDevice { .. })) {
                    a.dlg = None;
                    let t = if name.is_empty() { t!("Device linked") } else { t!("{name} linked", name = name) };
                    a.toast(t).icon = Some("circle-check");
                }
            }
            Linking::Wrong if setup => {
                a.filled.asking = false;
                a.filled.wrong = Some(if a.step == Step::Bot {
                    t!("That code doesn’t work. Check it, or make a new one.")
                } else {
                    t!("Those words don’t work. Check them, or ask for a new code.")
                });
                if a.step == Step::Digits {
                    a.step = Step::Words;
                }
            }
            Linking::Failed | Linking::Unlike if setup => {
                a.filled.asking = false;
                let found = std::mem::take(&mut a.filled.found);
                a.filled.wrong = Some(if a.step == Step::Bot && found {
                    t!("Your other device didn’t allow it, or it went away. Get a new code and try again.")
                } else if a.step == Step::Bot {
                    t!("Your other device can’t be found. Check the code, or get a new one there.")
                } else if matches!(l, Linking::Unlike) {
                    t!("Those digits don’t match. Get a new code and try again.")
                } else if a.step == Step::Words {
                    t!(
                        "Your other device can’t be found. Check the words and this {pc}’s date, or get a new code there.",
                        pc = a.os.pc()
                    )
                } else {
                    t!("Your other device can’t be reached. Get a new code and try again.")
                });
                if a.step == Step::Digits {
                    a.step = Step::Words;
                }
                if a.step == Step::Words {
                    a.asks.push(Ask::Focus("first".into(), true));
                }
            }
            Linking::Wrong => dlg!(a, Dlg::LinkDevice { step, .. } => *step = 2),
            Linking::Failed | Linking::Unlike => {
                if matches!(a.dlg, Some(Dlg::LinkDevice { .. })) {
                    a.dlg = None;
                    a.fault(t!("The other device went away"));
                }
            }
        }
    }

    fn on_restored(&mut self, a: &mut App, r: Result<(), &'static str>) {
        let dialog = matches!(a.dlg, Some(Dlg::Import { .. }));
        match r {
            // The recovery code brings back who someone is, but not their rooms.
            Ok(()) if !self.said.file => a.back = true,
            Ok(()) => {
                a.back = false;
                if dialog {
                    a.shut();
                    a.toast(t!("Your rooms and messages are back")).icon = Some("circle-check");
                } else {
                    let until = a.now + 9.0;
                    let t = a.toast(t!("Your rooms are back"));
                    (t.icon, t.until) = (Some("circle-check"), Some(until));
                    t.button = Some((t!("See your devices"), act(|a, _| a.settings("devices"))));
                }
            }
            Err(why @ ("person" | "damaged" | "old" | "newer")) if dialog => {
                a.shut();
                let text = match why {
                    "person" => t!("That backup belongs to someone else"),
                    "old" => t!("That backup is from an older test version, and this version can’t open it"),
                    "newer" => t!("That backup is from a newer version of Warble. Update Warble to open it."),
                    _ => t!("That backup is damaged"),
                };
                a.fault(text);
            }
            Err(_) => {
                if let Some(Dlg::Import { bad, .. }) = &mut a.dlg {
                    *bad = true;
                    a.asks.push(Ask::Focus("first".into(), true));
                } else {
                    a.filled.wrong = Some(match r {
                        Err("old") => t!("This backup is from an older test version, and this version can’t open it."),
                        Err("newer") => t!("This backup is from a newer version of Warble. Update Warble to open it."),
                        _ if self.said.file => t!("Those words don’t open this file."),
                        _ => t!("Those words aren’t a recovery code. Check them again."),
                    });
                }
            }
        }
    }

    // ---- links that lead somewhere ----

    fn on_dm_info(&mut self, a: &mut App, r: Result<api::DmInfo, &'static str>) {
        let i = match r {
            Ok(i) => i,
            Err("own") => return a.bad_invite(t!("That’s your own link. Send it to someone else.")),
            Err(_) => return a.bad_invite(t!("That link doesn’t work any more.")),
        };
        let u = self.ids.person(&i.who);
        if i.known {
            self.send(Do::Direct(i.who));
        } else {
            self.strangers.insert(u.clone(), self.reading.clone());
            let color = super::feed::color(&i.who);
            let p = a.edit(&u);
            if p.name.is_empty() {
                p.name = i.name;
                color.clone_into(&mut p.color);
            }
            p.asked = true;
        }
        a.shut();
        a.dm(&u);
        a.asks.push(Ask::Focus("composer".into(), false));
    }

    fn on_joining(&mut self, a: &mut App, to: Hash, j: Joining) {
        let Some(In { room, here, nick }) = joining(a, &mut self.joins, self.making, to, j) else { return };
        if here {
            // The dialog stays until the room can be opened, so that nobody uses the old one by mistake.
            self.goto = Some(room);
        }
        // The name for this room alone is set already.
        if let Some((name, face)) = nick.filter(|(_, f)| !matches!(f, Picked::Same)) {
            self.away(
                {
                    let opener = self.pictures.opener.clone();
                    move || super::out::pick(&opener, &face)
                },
                move |l, _, face| l.send(Do::Nick { room, name, face }),
            );
        }
        if here && self.ids.rooms.contains(&room) {
            self.goto = None;
            a.shut();
            a.go(&self.ids.chat(&room));
        }
    }

    // ---- messages that came in ----

    fn on_told(&mut self, a: &mut App, t: &api::Told) {
        let chat = self.ids.chat(&t.chat);
        let u = self.ids.person(&t.who);
        let front = self.in_front() && !a.hidden;
        if front && a.cur == chat && a.view == View::App {
            return;
        }
        if self.is_quiet(a) {
            return;
        }
        if a.prefs.notify_sound {
            self.play(Sound::Message);
        }
        if front {
            return;
        }
        let who = a.name_in(&u, &chat);
        let title = match a.room(&chat) {
            Some(r) => t!("{name} in {room}", name = who, room = r.name),
            None => who,
        };
        let text = if a.prefs.show_text { crate::format::plain(&t.text) } else { t!("New message") };
        let face = Look::of(a, &u, &chat);
        self.system.note(Note { id: chat.to_string(), title, text, chat: Some(chat), msg: Some(t.msg.hex()), face });
    }

    /// Whether something is in front that nobody wants to be called away from.
    fn is_quiet(&self, a: &App) -> bool {
        a.prefs.quiet_in_games && (a.hidden || !self.in_front()) && os::is_game_in_front()
    }

    /// Someone waits until you let them into a room.
    pub fn tell_knock(&mut self, a: &App, room: &Id, who: &Id) {
        let front = self.in_front() && !a.hidden;
        let Some(r) = a.room(room).filter(|r| !front && r.notify != Notify::Nothing) else { return };
        if self.is_quiet(a) {
            return;
        }
        if a.prefs.notify_sound {
            self.play(Sound::Message);
        }
        self.system.note(Note {
            id: format!("knock {room}"),
            title: r.name.clone(),
            text: t!("{name} would like to join", name = a.name_in(who, room)),
            chat: Some(room.clone()),
            msg: None,
            face: Look::of(a, who, room),
        });
    }

    pub fn tell_missed(&mut self, a: &App, u: &Id) {
        // Whoever looks at the chat sees it there.
        if a.cur == dm(u) && a.view == View::App && !a.hidden && self.in_front() {
            return;
        }
        self.system.note(Note {
            id: format!("missed {u}"),
            title: a.name(u),
            text: t!("Missed call"),
            chat: Some(dm(u)),
            msg: None,
            face: Look::of(a, u, &dm(u)),
        });
    }

    /// Puts a preview of the first link into a message of yours.
    pub fn show_link(&mut self, a: &App, chat: Hash, msg: Hash, text: &str) {
        if !a.prefs.previews {
            return;
        }
        let Some(url) = crate::format::first_link(text).filter(|u| u.starts_with("http")).map(str::to_owned) else {
            return;
        };
        if crate::links::kind(&url).is_some() {
            // Warble's own links are no pages.
            return;
        }
        let (core, opener): (Core, _) = (self.core.clone(), self.pictures.opener.clone());
        self.away(
            move || super::preview::fetch(&url, &opener),
            move |_, _, p| {
                if let Some(p) = p {
                    core.send(Do::Preview { chat, msg, preview: Some(Box::new(p)) });
                }
            },
        );
    }

    // ---- files ----

    pub fn count_space(&mut self, a: &mut App) {
        let mut parts: [BTreeMap<Id, Used>; 3] = Default::default();
        let mut total = 0;
        for f in &self.used {
            total += f.file.size;
            for (by, p) in parts.iter_mut().enumerate() {
                let u = p.entry(self.part(by, f)).or_default();
                u.all += f.file.size;
                u.others += if self.is_mine(f) { 0 } else { f.file.size };
            }
        }
        let sorted = |p: BTreeMap<Id, Used>| {
            let mut l: Vec<_> = p.into_iter().collect();
            l.sort_by_key(|x| std::cmp::Reverse(x.1.all));
            l
        };
        a.usage.total = total;
        a.usage.free = os::free_space(self.core.dir());
        a.usage.parts = parts.map(sorted);
    }

    /// Whether this person sent it. The others may still want to get it from here.
    pub fn is_mine(&self, f: &api::FileUse) -> bool {
        self.ids.me == Some(f.by)
    }

    /// Which line of the list a file belongs to: the chat, the person or the kind.
    pub fn part(&self, by: usize, f: &api::FileUse) -> Id {
        match by {
            0 if self.ids.rooms.contains(&f.room) => self.ids.chat(&f.room),
            0 => "direct".into(),
            1 => self.ids.person(&f.by),
            _ => match f.file.kind {
                FileKind::Picture { .. } => "picture",
                FileKind::Clip { .. } => "video",
                FileKind::Sound { .. } => "audio",
                FileKind::Other | FileKind::Later { .. } => "other",
            }
            .into(),
        }
    }

    // ---- bots ----

    fn on_bots(&mut self, a: &mut App, t: Tell) {
        match t {
            Tell::List(l) => {
                self.bots.clear();
                self.beside.clear();
                a.bots.clear();
                for b in l {
                    let id: Id = match &b.person {
                        Some(h) => self.ids.person(h),
                        None => format!("folder {}", b.id).into(),
                    };
                    if let Some(h) = b.person.filter(|_| b.host.is_empty() && b.on) {
                        self.beside.insert(h);
                    }
                    self.bots.insert(id.clone(), b.id);
                    let known = b.person.is_some_and(|h| self.people.contains_key(&h));
                    let art = self.icon(&b.face);
                    let p = a.edit(&id);
                    if !known {
                        p.name.clone_from(&b.name);
                        p.art = if matches!(art, Art::Letter) { Art::Icon("bot") } else { art };
                        let bot = Bot { owner: ME.into(), keeps: b.keeps, about: b.about, ..Bot::default() };
                        p.bot = Some(bot);
                    }
                    if b.host.is_empty() {
                        p.on = b.on && b.broken.is_none();
                    }
                    a.bots.push(MyBot {
                        on: b.on,
                        host: b.host,
                        rooms: b.rooms.iter().map(|r| self.ids.chat(r)).collect(),
                        fresh: b.fresh,
                        broken: b.broken.as_deref().map(trouble),
                        log: b.log.into_iter().map(|(at, text)| (when::clock(at), text)).collect(),
                        away: b.away,
                        id,
                    });
                }
            }
            Tell::Made { .. } => {}
            Tell::Started(folder) => {
                if let Some((id, _)) = self.bots.iter().find(|(_, f)| **f == folder) {
                    a.started(&id.clone());
                }
            }
            Tell::Code { code, .. } => dlg!(a, Dlg::NewBot(b) => b.code = code.into()),
            Tell::Asks { machine } => {
                let (host, about) = machine.split_once('\n').unwrap_or((&machine, ""));
                if let Some(Dlg::NewBot(b)) = &mut a.dlg {
                    (b.host, b.host_about, b.step) = (host.to_owned(), about.to_owned(), 3);
                } else {
                    // Nobody is waiting for it here any more.
                    self.send(Do::Bots(warble_core::bots::Do::Allow(false)));
                }
            }
            Tell::Came(name) => {
                self.allowed = false;
                a.bot_came(&name);
            }
            Tell::Left => {
                // Whoever has stopped waiting for it needs no word about it.
                let waits = matches!(&a.dlg, Some(Dlg::NewBot(b)) if b.step > 1);
                if waits {
                    a.shut();
                }
                if std::mem::take(&mut self.allowed) || waits {
                    a.fault(t!("The other device went away"));
                }
            }
            Tell::Waiting => (a.filled.asking, a.filled.found) = (true, true),
            Tell::Suggest { bot, command, param, text, options } => {
                let bot = self.ids.person(&bot);
                let Some(f) = a.form.as_mut().filter(|f| f.bot == bot && f.command.name == command) else { return };
                let at = f.command.params.iter().position(|p| p.name == param);
                if let Some(i) = at.filter(|i| f.values.get(*i) == Some(&text)) {
                    f.command.params[i].options = options;
                    f.hi = 0;
                }
            }
            Tell::Log(line) => {
                if let Some(b) = a.bots.iter_mut().find(|b| &*b.id == ME) {
                    b.log.push((when::clock(a.clock), line));
                } else {
                    let log = vec![(when::clock(a.clock), line)];
                    a.bots.push(MyBot { id: ME.into(), on: true, log, ..MyBot::default() });
                }
            }
        }
    }

    // ---- the system ----

    /// Someone picked a line of the menu bar, or pressed its keys.
    #[cfg(target_os = "macos")]
    fn on_menu(&mut self, a: &mut App, l: os::menu::Line) {
        use os::menu::Line;
        match l {
            Line::Press(k, shift) => {
                return a.asks.push(Ask::Press(warble_ui::Press {
                    key: warble_ui::Key::Char(k.to_string()),
                    plain: Some(k),
                    mods: warble_ui::Mods::only_main(shift),
                    repeat: false,
                    text: None,
                }));
            }
            Line::Quit => return self.on_system(a, os::News::Quit),
            Line::Report => {
                return a.asks.push(Ask::Open("https://github.com/pjs/warble/issues/new/choose".into()));
            }
            _ => self.show_main(a),
        }
        if a.view == View::Setup {
            return;
        }
        a.shut();
        match l {
            Line::NewRoom => a.wishes.push(act(|a, c| a.ask(c, Dlg::new_room()))),
            Line::Join => a.wishes.push(act(|a, c| a.ask(c, Dlg::join_room()))),
            Line::Keys => a.settings("keys"),
            Line::About => a.settings("about"),
            _ => a.settings("profile"),
        }
    }

    pub fn on_system(&mut self, a: &mut App, n: os::News) {
        match n {
            os::News::Key(name, down) => self.on_key(a, name, down),
            os::News::Open => self.show_main(a),
            #[cfg(target_os = "linux")]
            os::News::Token(t) => a.token = Some(t),
            os::News::Mute => a.toggle_mute(),
            os::News::Deafen => a.toggle_deaf(),
            os::News::StopSharing => a.stop_share(),
            os::News::Settings => {
                self.show_main(a);
                if a.view != View::Setup {
                    a.shut();
                    a.settings("general");
                }
            }
            os::News::Quit => {
                if a.view == View::Setup {
                    a.quit = true;
                    return;
                }
                self.show_main(a);
                a.wishes.push(act(|a, c| a.ask(c, Dlg::Quit)));
            }
            #[cfg(target_os = "macos")]
            os::News::Menu(l) => self.on_menu(a, l),
            os::News::End => {
                a.leave();
                a.quit = true;
            }
            os::News::Leave => a.leave(),
            os::News::Chat(id, msg) => {
                self.show_main(a);
                a.shut();
                if a.with(&id).is_some() || a.room(&id).is_some() {
                    match msg {
                        Some(m) => a.wishes.push(act(move |a, c| a.jump(c, &id, &m.as_str().into()))),
                        None => a.go(&id),
                    }
                }
            }
            os::News::Reply(id, msg) => {
                self.show_main(a);
                a.shut();
                if a.with(&id).is_some() || a.room(&id).is_some() {
                    a.wishes.push(act(move |a, c| {
                        a.go(&id);
                        a.reply(c, &id, &msg.as_str().into());
                    }));
                }
            }
            os::News::MuteRoom(id) => {
                if a.room(&id).is_some() {
                    a.set_notify(&id, crate::model::Notify::Nothing);
                }
            }
            os::News::Pressed(k) => {
                if a.capture.is_some() {
                    a.captured(&k);
                }
            }
            os::News::NoKeys => a.talk_commands = true,
            os::News::Given(keys, opens) => a.given_keys(keys, opens),
            os::News::Talk(on) => {
                let on = on.unwrap_or(!self.commanded);
                self.commanded = on;
                self.on_key(a, "Push to talk", on);
            }
            os::News::NoCamera(why) => a.no_camera = Some(why),
            os::News::Scanned(text) => a.wishes.push(act(move |a, c| a.scanned(c, &text))),
            os::News::Link(l) => {
                self.show_main(a);
                if l.ends_with(crate::links::NOTICE) {
                    self.open_notice(a, l.into());
                } else if !l.is_empty() {
                    if a.view == View::Setup && crate::links::find(&l).is_some() {
                        // The setup may be left for later.
                        a.send(Cmd::HoldInvite(Some(l.clone())));
                    }
                    self.link = Some(l);
                }
            }
            os::News::Answer(u, yes) => {
                if a.ringing.as_ref() == Some(&u) {
                    if yes {
                        // A game stays in front.
                        if !os::is_game_in_front() {
                            self.show_main(a);
                        }
                        a.answer(&u);
                    } else {
                        a.decline(&u);
                    }
                }
            }
            os::News::Unlocked(key) => match key {
                Some(k) => self.send(Do::Unlock(api::Opens::System(k))),
                None => {
                    a.wishes.push(act(|a, c| a.unlocked(c, false)));
                    a.pending = None;
                }
            },
            os::News::Hidden(game, program) => a.wishes.push(act(move |a, c| {
                if a.dlg.is_none() && !a.prefs.no_helper.contains(&program) {
                    a.ask(c, Dlg::TalkHelper { game: Some((game.clone(), program.clone())) });
                }
            })),
            os::News::Helper(is) => {
                let asked = std::mem::replace(&mut a.helper, is) == Help::Asking;
                if is != Help::Asking {
                    self.system.helper_changed();
                    let was = self.helper_was.replace(is);
                    match (was, is) {
                        // The first word about it says how things are. After that, someone has done something.
                        (None, _) if !asked => {}
                        (None | Some(Help::No | Help::Old), Help::There) => {
                            a.toast(t!("Your shortcuts work in every game now")).icon = Some("circle-check");
                        }
                        (Some(Help::There | Help::Old), Help::No) => {
                            a.toast(t!("Helper removed"));
                        }
                        (_, Help::No | Help::Old) if asked => {
                            let t = a.toast(t!("Windows didn’t get a yes, so nothing has changed"));
                            (t.icon, t.bad) = (Some("circle-alert"), true);
                        }
                        _ => {}
                    }
                }
            }
            #[cfg(target_os = "linux")]
            os::News::Dark(yes) => a.dark_system = yes,
            #[cfg(target_os = "linux")]
            os::News::Calm(yes) => a.calm_system = yes,
            #[cfg(target_os = "linux")]
            os::News::Buttons(b) => a.buttons = b,
            #[cfg(target_os = "macos")]
            os::News::Nearby(yes) => a.lan_blocked = !yes,
            #[cfg(not(windows))]
            os::News::Notes(yes) => a.notes_blocked = !yes,
            os::News::Notice(new) => {
                let (text, icon) = match new {
                    Some(true) => (t!("Warble follows this notice from now on"), "circle-check"),
                    Some(false) => (t!("Warble knows this notice, or a newer one"), "circle-check"),
                    None => (t!("This notice isn’t from Warble’s maintainer, so nothing has changed"), "circle-alert"),
                };
                a.toast(text).icon = Some(icon);
            }
            os::News::Update(u) => {
                let was = a.update.checking;
                a.update = u;
                let done = was && !a.update.checking && a.update.ready.is_none();
                if done && a.update.failed {
                    a.fault(t!("Warble couldn’t check for updates"));
                } else if done && !a.update.stale && a.update.newer.is_none() {
                    a.toast(t!("You have the latest version")).icon = Some("circle-check");
                }
            }
        }
    }

    /// Takes in a notice about updates that someone sent as a file.
    pub fn open_notice(&mut self, a: &mut App, path: std::path::PathBuf) {
        use std::io::Read;
        let text = std::fs::File::open(path).and_then(|f| {
            let mut s = String::new();
            f.take(warble_update::LONGEST).read_to_string(&mut s)?;
            Ok(s)
        });
        match text {
            Ok(t) => self.system.notice(t, true),
            Err(e) => {
                log::warn!("a notice can't be read: {e}");
                a.fault(t!("The file couldn’t be opened"));
            }
        }
    }

    pub fn show_main(&mut self, a: &mut App) {
        a.hidden = false;
        a.asks.push(Ask::Front);
    }

    /// One of the shortcuts that work everywhere.
    fn on_key(&mut self, a: &mut App, name: &str, down: bool) {
        let inside = a.voice.is_some() || a.call.is_some();
        match name {
            "Push to talk" => {
                if let Some(v) = &self.voice {
                    v.talk(down);
                }
            }
            "Talk to the room" => {
                if let Some(v) = &self.voice {
                    v.talk_to_room(down);
                }
            }
            "Mute" if down && inside => a.toggle_mute(),
            "Deafen" if down && inside => a.toggle_deaf(),
            _ => {}
        }
    }

    /// Things that are worth a look now and then.
    pub fn each_minute(&mut self, a: &mut App) {
        when::look_again();
        super::feed::say_days_again(a, &mut self.said);
        for (h, p) in &self.people {
            let u = self.ids.person(h);
            if let Some(x) = a.people.get_mut(&u).filter(|_| p.seen > 0) {
                x.seen = when::ago(p.seen, a.clock);
            }
        }
    }
}

/// The page of the setup for when nobody is signed in any more. Whoever was past the setup starts at its beginning.
fn first_step(view: View, step: Step, linked: bool) -> Step {
    match step {
        _ if linked || view != View::Setup => Step::Start,
        Step::Running => Step::Back,
        Step::Opening => Step::Start,
        _ => step,
    }
}

/// Someone is in a room that they have used an invite to.
struct In {
    room: Hash,
    /// The dialog about it is still in front.
    here: bool,
    /// The name and picture to have there.
    nick: Option<(String, Picked)>,
}

/// Shows how far joining a room has come, in the sidebar and in the dialog in front.
fn joining(a: &mut App, joins: &mut HashMap<Hash, Join>, making: bool, to: Hash, j: Joining) -> Option<In> {
    let id = Ids::room(&to);
    // After a restart, only the core still knows what the room is called.
    let name = joins.get(&to).map(|j| &j.name).or(a.waits_for(&id).map(|w| &w.room)).cloned().unwrap_or_default();
    let here = a.shows_invite_to(&id);
    // Each room has one entry, which stays where it is.
    let show = |a: &mut App, w: Waiting| match a.waits_for_mut(&w.id) {
        Some(was) => *was = w,
        None => a.waiting.push(w),
    };
    // Nothing of it is left in the sidebar once it has ended.
    let ends = matches!(
        j,
        Joining::In(_)
            | Joining::Left
            | Joining::Off
            | Joining::Refused
            | Joining::Expired
            | Joining::Full
            | Joining::Fake
    );
    // After a no, the room may still turn out to have let them in, and then the name and the picture count.
    let was = if ends && j != Joining::Refused { joins.remove(&to) } else { None };
    if ends {
        a.waiting.retain(|w| w.id != id);
    }
    let failed = |a: &mut App, why: String| {
        if here {
            a.shut();
        }
        a.didnt_join(&id, why);
    };
    match j {
        Joining::Looking { name: called, asked } => {
            a.joins_anew(&id);
            show(
                a,
                Waiting {
                    id,
                    room: if name.is_empty() { called } else { name },
                    art: Art::Letter,
                    names: vec![],
                    admin: false,
                    since: None,
                    strange: false,
                    late: if asked { f64::INFINITY } else { a.now + Waiting::PATIENCE },
                    got: None,
                },
            );
        }
        Joining::Getting(percent) => {
            if let Some(w) = a.waits_for_mut(&id) {
                (w.got, w.late, w.strange) = (Some(percent), f64::INFINITY, false);
            }
        }
        Joining::Strange => {
            if let Some(w) = a.waits_for_mut(&id) {
                w.strange = true;
            }
        }
        Joining::Waiting { names, since } => {
            show(
                a,
                Waiting {
                    id: id.clone(),
                    room: name.clone(),
                    art: Art::Letter,
                    names,
                    admin: true,
                    since: Some(since),
                    strange: false,
                    late: f64::INFINITY,
                    got: None,
                },
            );
            if here {
                a.wishes.push(act(move |a, c| a.ask_waiting(c, &id)));
            }
        }
        Joining::In(room) => {
            a.joins_anew(&id);
            // After a restart only the room itself knows what it is called.
            let name = if name.is_empty() { a.room(&id).map(|r| r.name.clone()).unwrap_or_default() } else { name };
            if !here && !making && !name.is_empty() {
                // Whoever let you in took a while, and you are doing something else by now.
                let t = a.toast(t!("You’re in {room} now", room = name));
                t.icon = Some("circle-check");
                t.button = Some((t!("Open"), act(move |a, _| a.go(&id))));
            }
            return Some(In { room, here, nick: was.and_then(|j| j.nick) });
        }
        Joining::Left => {
            if here {
                a.shut();
            }
        }
        Joining::Off => {
            if here && let Some(Dlg::JoinAs { step, .. }) = &mut a.dlg {
                *step = 2;
            } else {
                failed(a, t!("The invite to {room} was turned off", room = name));
            }
        }
        Joining::Refused => failed(a, t!("You weren’t let in to {room}", room = name)),
        Joining::Expired => failed(a, t!("The invite to {room} has expired. Ask for a new one.", room = name)),
        Joining::Full => failed(a, t!("{room} is full", room = name)),
        Joining::Fake => failed(a, t!("That invite doesn’t lead to the room it names, so Warble didn’t join.")),
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_only_there_if_it_helps() {
        let full = if cfg!(windows) { 112 } else { 28 };
        let full = std::io::Error::from_raw_os_error(full).to_string();
        assert_eq!(reason(&full), "There isn’t enough free space on this disk.");
        assert_eq!(reason("something else"), "");
    }

    #[test]
    fn signed_out_starts_at_the_beginning() {
        for view in [View::App, View::Settings, View::Room] {
            assert_eq!(first_step(view, Step::Reach, false), Step::Start);
        }
        assert_eq!(first_step(View::Setup, Step::Reach, true), Step::Start);
        assert_eq!(first_step(View::Setup, Step::Words, false), Step::Words);
        assert_eq!(first_step(View::Setup, Step::Running, false), Step::Back);
    }

    #[test]
    fn it_says_which_file_and_why() {
        let missing = std::fs::File::open("/nothing here/at all").unwrap_err().to_string();
        assert_eq!(unread("a.txt", &missing), "Nothing was sent, because a.txt isn’t there any more");
        let changed = "the file changed while it was read";
        assert_eq!(unread("a.txt", changed), "Nothing was sent, because a.txt changed while Warble was reading it");
        assert_eq!(unread("a.txt", "something else"), "Nothing was sent, because a.txt can’t be read");
        let all = ["a", "b", "c", "d"].map(String::from);
        assert_eq!(gone(&all[..2]), "Nothing was sent, because these files aren’t there any more: a, b");
        assert_eq!(gone(&all), "Nothing was sent, because these files aren’t there any more: a, b, c, …");
    }

    /// The whole way from a click on an invite to the room, and everywhere else that it can end. While someone isn't in the
    /// room yet, a line waits for it in the sidebar, and nothing of that is left afterwards.
    #[test]
    fn an_invite_leads_into_the_room_and_leaves_no_line() {
        use std::cell::RefCell;
        use std::rc::Rc;
        const LINE: &str = "[aria-label=Waiting to join Den]";
        let den = Hash([7; 48]);
        let id: Id = den.hex().into();
        let link = "https://pjs.github.io/warble/#room/q7Zk2vXn9TfR";
        let looking = || Joining::Looking { name: "Den".into(), asked: false };
        let waiting = || Joining::Waiting { names: vec!["Alice".into()], since: when::now() };
        let steps = [
            vec![Joining::In(den)],
            vec![Joining::Getting(40), Joining::In(den)],
            vec![Joining::Strange, waiting(), Joining::In(den)],
            vec![waiting(), Joining::Refused],
            vec![Joining::Left],
            vec![Joining::Off],
            vec![Joining::Expired],
            vec![Joining::Full],
            vec![Joining::Fake],
        ];
        // Some wait in front of the dialog, and some do something else meanwhile.
        for (rest, stays) in steps.into_iter().flat_map(|l| [(l.clone(), true), (l, false)]) {
            let what = format!("{rest:?}, {}", if stays { "waited for" } else { "left alone" });
            let mut s = crate::demo::screen("main", (1100.0, 760.0), false).unwrap();
            let sent = Rc::new(RefCell::new(vec![]));
            let into = sent.clone();
            s.app.core = Some(Rc::new(move |c| into.borrow_mut().push(c)));
            let cur = s.app.cur.clone();
            s.app.chat_mut(&cur).msgs.push(crate::demo::say("link", "alice", when::now(), link));
            s.show();
            assert!(s.click(link), "{what}");
            let reads = sent.borrow().iter().any(|c| matches!(c, Cmd::ReadInvite(l) if l == link));
            assert!(reads, "{what}");

            let info = api::InviteInfo { room: den, name: "Den".into(), by: "Alice".into(), until: 0 };
            s.app.at_door(&mut warble_ui::Cx::default(), door(link, &info));
            s.show();
            assert!(s.click("Join room"), "{what}");
            let joins = sent.borrow().iter().any(|c| matches!(c, Cmd::Join { link: l, .. } if l == link));
            assert!(joins, "{what}");

            let mut all = HashMap::from([(den, Join { name: "Den".into(), nick: None })]);
            assert!(joining(&mut s.app, &mut all, false, den, looking()).is_none());
            if !stays {
                s.app.shut();
            }
            s.show();
            assert!(s.stage.find(LINE).is_some(), "{what}");
            let mut last = None;
            for j in rest {
                assert!(last.is_none(), "{what}");
                last = joining(&mut s.app, &mut all, false, den, j.clone());
                s.show();
                let ends = !matches!(j, Joining::Getting(_) | Joining::Strange | Joining::Waiting { .. });
                assert_eq!(s.stage.find(LINE).is_none(), ends, "{what}: after {j:?}");
                assert_eq!(s.app.waiting.len(), usize::from(!ends), "{what}: after {j:?}");
                if ends {
                    let off = j == Joining::Off && stays;
                    let (stood, hint) = (s.app.shows_invite_to(&id), s.app.toasts.iter().any(|t| t.not_in.is_some()));
                    let said =
                        matches!(j, Joining::Refused | Joining::Expired | Joining::Full | Joining::Fake | Joining::Off);
                    assert_eq!(stood, stays && matches!(j, Joining::In(_)), "{what}");
                    assert_eq!(hint, said && !off, "{what}");
                    assert_eq!(s.stage.find("This invite was turned off").is_some(), off, "{what}");
                    assert_eq!(last.as_ref().map(|i| i.here), matches!(j, Joining::In(_)).then_some(stays), "{what}");
                }
            }
        }
    }
}
