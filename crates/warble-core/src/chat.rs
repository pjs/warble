// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Writing messages, taking them in, and putting a chat together from what the database holds.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use warble_crypto::file::new_key;
use warble_crypto::{Hash, pack, seal, unpack_open};
use warble_sync::log::{FileRef, Given, Moment, TEXT, What};
use warble_sync::members::{Bot, Did, Invite, Kind, Member};
use warble_sync::room::AHEAD;
use warble_sync::store::Op;

use crate::api::{AskView, Attach, ChatView, Cmd, Event, Have, Head, MsgView, Notice, RequestView, Tell, Told, Wait};
use crate::away::Says;
use crate::files::{SMALL, plain_name};
use crate::node::{Node, PAGE, PAGES, Place};
use crate::papers::Version;
use crate::people::clean;
use crate::{Res, account, files, marks};

/// A message shows that it is still waiting only after this long, so that an ordinary one never does.
const SOON: i64 = 2000;
/// So many messages stay on the screen at most for someone who has scrolled up, while new ones come.
const STAY: usize = 10 * PAGE;
/// Someone hears of a message that has to wait if it isn't for longer than this, and of so many at most.
const SLOWED: (i64, usize) = (600_000, 500);
/// Whoever says too much at once calls someone by name no more often than this.
const CALLS: i64 = 60_000;
/// What came while this device was off is told after this long, because the other devices of this person may have read it.
/// What is newer than `JUST_NOW`, in milliseconds, is told at once.
const CATCH_UP: Duration = Duration::from_secs(4);
const JUST_NOW: i64 = 2000;
/// How long a message waits for this device to be let into its room.
const LET_IN: Duration = Duration::from_secs(30);

/// Whether nobody would see anything of this text.
pub fn is_blank(text: &str) -> bool {
    let unseen = |c: char| {
        c.is_whitespace()
            || c.is_control()
            || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180b}'..='\u{180e}' | '\u{200b}'..='\u{200f}')
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
            || matches!(c, '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
    };
    text.chars().all(unseen)
}

/// This many empty lines in a row stay in a message. More of them would only push the others out of sight.
const EMPTY: usize = 3;

/// A text without what is empty around it. Of several lines, the first keeps its indentation, as it may be code.
pub fn bare(text: &str) -> &str {
    let text = text.trim_end();
    let first = text.len() - text.trim_start().len();
    let line = text[..first].rfind('\n').map_or(0, |i| i + 1);
    if text[first..].contains('\n') { &text[line..] } else { &text[first..] }
}

/// The text of a message without what could confuse the eye.
pub fn tidy(text: &str) -> String {
    let ok = |c: &char| *c == '\n' || *c == '\t' || !c.is_control();
    let hidden = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    // No language needs more than three accents on one letter. A pile of them runs over the lines around it.
    let accent = |c: char| matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}');
    let mut pile = 0;
    let mut fits = |c: char| {
        pile = if accent(c) { pile + 1 } else { 0 };
        pile <= 3
    };
    let text: String = text.chars().filter(|c| ok(c) && !hidden(*c) && fits(*c)).collect();
    let mut empty = 0;
    let lines = text.split('\n').filter(|l| {
        empty = if is_blank(l) { empty + 1 } else { 0 };
        empty <= EMPTY
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Under which name the people are kept whom a room has gone on without.
pub fn behind(room: &Hash) -> String {
    format!("behind {}", room.hex())
}

/// Where it is kept when those changes of a room's member list came here that are dated later.
pub fn lines(room: &Hash) -> String {
    format!("lines {}", room.hex())
}

/// So many unread messages are counted at once, and for so long in each step of the clock.
const COUNT: usize = 100;
const COUNTS: Duration = Duration::from_millis(10);

/// So many messages are marked as read at once, and for so long in each step of the clock.
const READ: usize = 500;
const READS: Duration = Duration::from_millis(20);
pub const READING: &str = "reading ";

/// Under which name it is kept that the messages of a room are still being marked as read.
pub fn reading(room: &Hash) -> String {
    format!("{READING}{}", room.hex())
}

/// The unread messages of a room, as far as they were counted.
#[derive(Default)]
pub struct Counted {
    room: i64,
    /// Up to which row of the database.
    upto: i64,
    /// What everyone was called then, which decides what is for this person.
    names: Vec<String>,
    /// There are more, and those are counted later.
    more: bool,
    /// How many of those from each device are for this person.
    at: HashMap<Hash, u32>,
    /// The same from before it started over. It is shown until all are counted again.
    before: HashMap<Hash, u32>,
    /// Answers to messages that weren't here, and which device they are from.
    answers: Vec<(Hash, Hash)>,
}

/// A call that this person didn't want is nothing they missed.
fn turned_down(call: &Hash) -> String {
    format!("turned down {}", call.hex())
}

/// This many files fit into one message, whatever their names are.
const FILES: usize = 50;

/// Under which name the last call in a chat that this person turned down is kept for their other devices.
fn declined(room: &Hash) -> String {
    format!("declined/{}", room.hex())
}

impl Node {
    // ---- writing ----

    pub fn post(&mut self, chat: &Hash, text: String, re: Option<Hash>, files: Vec<Attach>, post: Option<u64>) -> Res {
        let done = self.post_it(chat, text, re, files, post);
        if let Some(post) = post.filter(|_| done.is_err()) {
            self.tell(Event::Unsaid { chat: *chat, post });
        }
        done
    }

    /// Whether this person is in a room again and this device isn't yet. Their other devices are let in a moment after the
    /// first one.
    pub fn is_let_in(&self, chat: &Hash) -> bool {
        let p = self.chat_room(chat).and_then(|r| self.places.get(&r));
        let m = p.and_then(|p| p.room.list().members.get(&self.me.id));
        m.is_some_and(|m| !m.devices.contains_key(&self.me.device))
    }

    /// Sends what waited for that, all in the order it was written. If it takes too long, whoever wrote it hears why.
    pub fn say_unsent(&mut self) {
        for (since, c) in std::mem::take(&mut self.unsent) {
            match c {
                Cmd::Say { chat, .. } if self.is_let_in(&chat) && since.elapsed() < LET_IN => {
                    self.unsent.push((since, c))
                }
                Cmd::Say { chat, text, re, files, post } => {
                    if let Err(e) = self.post(&chat, text, re, files, Some(post)) {
                        self.tell(Event::Refused(e.to_string()));
                    }
                }
                _ => {}
            }
        }
    }

    /// What wasn't sent yet, in the order it was written: first what only waits for its files.
    fn take_unsent(&mut self) -> Vec<Cmd> {
        let sealing = std::mem::take(&mut self.sealing).into_iter().map(|(_, c)| c);
        sealing.chain(std::mem::take(&mut self.unsent).into_iter().map(|(_, c)| c)).collect()
    }

    /// Gives it back to the window, which has the files, too. For when everything is read anew and the window stays.
    pub fn give_back_unsent(&mut self) {
        for c in self.take_unsent() {
            if let Cmd::Say { chat, post, .. } = c {
                self.tell(Event::Unsaid { chat, post });
            }
        }
    }

    /// Puts what wasn't sent yet back where it was written, before whatever is there by now.
    pub fn keep_unsent(&mut self) -> Res {
        let mut drafts = self.drafts()?;
        for c in self.take_unsent().into_iter().rev() {
            let Cmd::Say { chat, text, re: to, .. } = c else { continue };
            if !drafts.iter().any(|(c, ..)| *c == chat) {
                drafts.push((chat, String::new(), None));
            }
            let (_, was, re) = drafts.iter_mut().find(|(c, ..)| *c == chat).expect("it is there now");
            let parts = [text.trim(), was.trim()];
            *was = parts.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
            *re = re.or(to);
            self.set_draft(&chat, was, re.as_ref())?;
        }
        Ok(())
    }

    fn post_it(&mut self, chat: &Hash, text: String, re: Option<Hash>, files: Vec<Attach>, post: Option<u64>) -> Res {
        let room = match self.chat_room(chat) {
            Some(r) => r,
            None if self.doors.asking.contains_key(chat) => return self.say_more(chat, &text),
            None => {
                // Writing back is an answer as well.
                self.answer_request(chat, true)?;
                self.direct(chat)?
            }
        };
        let whole = text;
        let mut text = tidy(bare(&whole)).trim_start_matches('\n').to_owned();
        if is_blank(&text) {
            if files.is_empty() {
                return Ok(());
            }
            text.clear();
        }
        let mut long = None;
        if text.chars().count() > TEXT {
            // Too long for a message, so all of it goes along as a file, and the start of it is in the chat.
            long = Some(files::seal_bytes(&self.dir, text.as_bytes(), "message.txt")?);
            let start: String = text.lines().take(8).collect::<Vec<_>>().join("\n").chars().take(600).collect();
            text = format!("{start}…");
        }
        self.set_draft(chat, "", None)?;
        if files.is_empty() {
            return self.send_message(&room, text, re, long.into_iter().collect(), post).map(|_| ());
        }
        let chat = *chat;
        // Until it is sent, whoever closes Warble gets it back.
        let number = u64::from_be_bytes(warble_crypto::random());
        self.sealing.push((number, Cmd::Say { chat, text: whole, re, files: vec![], post: post.unwrap_or_default() }));
        self.try_files(files, move |n, list| {
            n.sealing.retain(|(i, _)| *i != number);
            let first = list.and_then(|mut l| {
                // More than fit into one message go out in the ones after it.
                let rest = l.split_off(l.len().min(FILES));
                n.send_message(&room, text, re, l.into_iter().chain(long).collect(), post)?;
                Ok(rest)
            });
            let rest = first.inspect_err(|_| {
                if let Some(post) = post {
                    n.tell(Event::Unsaid { chat, post });
                }
            });
            let all = rest.and_then(|l| {
                l.chunks(FILES)
                    .try_for_each(|l| n.send_message(&room, String::new(), None, l.to_vec(), None).map(|_| ()))
            });
            if let Err(e) = all {
                n.refuse(e);
            }
        });
        Ok(())
    }

    pub fn send_message(
        &mut self,
        room: &Hash,
        text: String,
        re: Option<Hash>,
        files: Vec<FileRef>,
        post: Option<u64>,
    ) -> Res<Hash> {
        let what = What::Say { text: text.clone(), re, files: files.clone(), preview: None, ask: None };
        let h = self.say(room, &what)?;
        self.sent_with(room, &h, &files)?;
        self.come_back(room);
        self.tell(Event::Sent { chat: self.chat_of(room), msg: h, text, post });
        Ok(h)
    }

    /// Whoever writes sees the end of the chat.
    fn come_back(&mut self, room: &Hash) {
        if let Some(p) = self.places.get_mut(room) {
            (p.around, p.new) = (None, None);
        }
    }

    pub fn edit(&mut self, chat: &Hash, msg: &Hash, text: String) -> Res {
        let room = self.room_of(chat, msg)?;
        let text = tidy(bare(&text));
        if text.chars().count() > TEXT {
            return Err("it is too long for one message".into());
        }
        self.say(&room, &What::Edit { of: *msg, text })?;
        Ok(())
    }

    /// The name an app knows a chat by: for a direct message, the other person.
    pub fn chat_of(&self, room: &Hash) -> Hash {
        self.places.get(room).and_then(|p| p.with(&self.me.id)).unwrap_or(*room)
    }

    /// Where a message is. Two people who wrote to each other at the same time have two rooms that show as one chat.
    pub fn room_of(&self, chat: &Hash, msg: &Hash) -> Res<Hash> {
        let all = if self.places.contains_key(chat) { vec![*chat] } else { self.directs(chat) };
        for id in &all {
            if self.store.op(self.places[id].room.n, msg)?.is_some() {
                return Ok(*id);
            }
        }
        all.first().copied().ok_or_else(|| "there is no such chat".into())
    }

    /// Answers a bot's question. Unless everyone may see the answers, only the bot can open it.
    pub fn answer(&mut self, room: &Hash, msg: &Hash, mut choice: Option<u32>, mut values: Vec<Given>) -> Res {
        let op = self.store.op(self.places[room].room.n, msg)?.ok_or("there is no such message")?;
        let what = self.opened(room, &op);
        let Some(What::Say { ask: Some(ask), .. }) = what else { return Err("nothing was asked there".into()) };
        // An answer takes the place of the one before. With both buttons and fields, people answer one after the other,
        // so the other half goes along.
        let now = self.msg_view(room, &op)?.and_then(|m| m.ask);
        if let Some(v) = now.filter(|v| !v.ask.choices.is_empty() && !v.ask.fields.is_empty())
            && let Some((_, picked, given)) = v.answers.into_iter().find(|(w, ..)| *w == self.me.id)
        {
            if !values.is_empty() {
                choice = picked;
            } else if given.len() == v.ask.fields.len() {
                values = given;
            }
        }
        let answer = What::Answer { of: *msg, choice, values };
        let h = if ask.open && ask.only.is_empty() {
            self.say(room, &answer)?
        } else {
            let bot = self.places[room].room.person_of(&op.link.by).ok_or("the bot is gone")?;
            self.whisper(room, &answer, &[bot])?
        };
        let files: Vec<FileRef> = files::files_in(&answer).into_iter().cloned().collect();
        self.sent_with(room, &h, &files)
    }

    // ---- things only some may read ----

    /// Says something that only some people's devices, and one's own, can open.
    pub fn whisper(&mut self, room: &Hash, what: &What, to: &[Hash]) -> Res<Hash> {
        let list = self.list(room).ok_or("there is no such room")?;
        let k = new_key();
        let who = to.iter().chain([&self.me.id]).collect::<HashSet<_>>();
        let mut keys = vec![];
        for (d, card) in who.iter().filter_map(|w| list.members.get(w)).flat_map(|m| &m.devices) {
            keys.push((*d, seal::seal_to(&card.inbox, &room.0, &k)?));
        }
        let h = self.say(room, &What::Sealed { to: keys, body: seal::seal(&k, &room.0, &pack(what)) })?;
        self.unseal(room, &h)?;
        Ok(h)
    }

    /// Opens something that only some may read, if this device is among them, and notes what it says.
    pub fn unseal(&mut self, room: &Hash, op: &Hash) -> Res<Option<What>> {
        let n = self.places[room].room.n;
        let Some(o) = self.store.op(n, op)? else { return Ok(None) };
        let Some(What::Sealed { to, body }) = &o.what else { return Ok(None) };
        let Some((_, key)) = to.iter().find(|(d, _)| *d == self.me.device) else { return Ok(None) };
        let open = || -> Option<What> {
            let k = account::inbox(&self.account.device).open(&room.0, key).ok()?;
            unpack_open(&seal::open(&k.try_into().ok()?, &room.0, body).ok()?).ok()
        };
        let Some(w) = open() else { return Ok(None) };
        let who = self.places[room].room.person_of(&o.link.by).unwrap_or(o.link.by);
        if let What::EditAsk { of, .. } | What::Answer { of, .. } = &w
            && self.store.is_dead(n, of)?
        {
            return Ok(None);
        }
        match &w {
            What::Say { .. } => self.store.set(&format!("opened {n} {}", op.hex()), &w)?,
            What::EditAsk { of, .. } => self.store.set(&format!("changed {n} {}", of.hex()), &(who, &w))?,
            What::Answer { of, choice, values } => {
                let name = format!("answer {n} {} {}", of.hex(), who.hex());
                let old: Option<(Moment, Option<u32>, Vec<Given>)> = self.store.get(&name)?;
                if old.is_none_or(|(t, ..)| t < o.link.at) {
                    self.store.set(&name, &(o.link.at, choice, values))?;
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(w))
    }

    /// What a message says, also if only some may read it.
    pub fn opened(&self, room: &Hash, op: &Op) -> Option<What> {
        match &op.what {
            Some(What::Sealed { .. }) => {
                self.store.get(&format!("opened {} {}", self.places.get(room)?.room.n, op.hash.hex())).ok()?
            }
            w => w.clone(),
        }
    }

    // ---- taking things in ----

    pub fn on_ops(&mut self, room: &Hash, new: &[Hash]) -> Res {
        let n = self.places[room].room.n;
        let mut gone = vec![];
        for h in new {
            let Some(op) = self.store.op(n, h)? else { continue };
            let Some(what) = &op.what else {
                if !op.newer {
                    gone.push(*h);
                }
                continue;
            };
            let Some(who) = self.places[room].room.person_of(&op.link.by) else { continue };
            self.on_op(room, &who, &op, what)?;
        }
        for h in &gone {
            self.store.unset(&format!("opened {n} {}", h.hex()))?;
            self.store.unset(&format!("changed {n} {}", h.hex()))?;
            for (name, _) in self.store.all::<(Moment, Option<u32>, Vec<Given>)>(&format!("answer {n} {} ", h.hex()))? {
                self.store.unset(&name)?;
            }
        }
        if !gone.is_empty() {
            self.tell(Event::Untold(gone.clone()));
        }
        self.files_of_deleted(room, &gone)
    }

    fn on_op(&mut self, room: &Hash, who: &Hash, op: &Op, what: &What) -> Res {
        let own = *who == self.me.id;
        match what {
            What::Sealed { .. } => {
                let w = self.unseal(room, &op.hash)?;
                if let Some(w @ (What::Say { .. } | What::Answer { .. })) = w {
                    self.on_op(room, who, op, &w)?;
                }
                return Ok(());
            }
            What::Say { text, .. } => {
                if !own && self.places[room].is_direct() && self.was_asked(room, text)? {
                    self.heard_first(room)?;
                }
                self.note_files(room, &op.hash, who, what)?;
                self.note_flood(room, who, op);
                if own || op.seen {
                    if !op.seen {
                        // Another device of yours wrote it.
                        self.store.set_seen(self.places[room].room.n, &[op.hash])?;
                    }
                    self.for_program(room, who, op, what);
                    return Ok(());
                }
                // Someone who is let in with history hasn't missed what was said before they came. The clock of whoever let
                // them in may be ahead, but what is only just written wasn't said before that.
                let new = self.age(op) < 10_000;
                let joined = self
                    .places
                    .get(room)
                    .and_then(|p| Some((&p.room, &p.room.list().members.get(&self.me.id)?.joined)));
                // What another device of yours has read before this one was linked isn't new here either.
                // What was only read here so far doesn't count, because of several that come at once, all are there already when
                // the first is looked at.
                // An older version only notes the date, and what is dated before that may still have come after it.
                let linked = op.link.said() < self.me.card.what.made;
                let read = self.keeps.mark(room).is_some_and(|m| m.has(&op.link) && (linked || m.ends.is_some()));
                let before = joined.is_some_and(|(r, j)| r.is_before(&self.store, j, &op.link));
                let had = joined.is_some_and(|(r, j)| r.had(&self.store, j, &op.link));
                // Of what was said before a direct message was here, only the message request has been read, which let it begin.
                let old = if self.places[room].is_direct() {
                    joined.is_some_and(|(_, j)| op.link.at.ms < j.ms) && self.was_asked(room, text)?
                } else {
                    before && (had || !new)
                };
                if old || read {
                    self.store.set_seen(self.places[room].room.n, &[op.hash])?;
                    // Only this device knows what the request said.
                    if old && self.places[room].is_direct() {
                        self.read_one(room, &op.link)?;
                    }
                } else if op.shows <= self.now {
                    self.on_shown(room, who, op, what, false)?;
                } else if self.is_removed(room, who) {
                    self.store.set_seen(self.places[room].room.n, &[op.hash])?;
                } else if op.shows < self.now + SLOWED.0 && self.slowed.len() < SLOWED.1 {
                    self.slowed.push((op.shows, *room, op.hash));
                    self.next_show = self.next_show.map(|t| t.min(op.shows));
                }
            }
            What::Edit { of, text } => {
                let p = &self.places[room];
                let of_them = |o: &Op| p.room.person_of(&o.link.by) == Some(*who);
                if let Some(msg) = self.store.op(p.room.n, of)?.filter(of_them) {
                    self.tell(Event::Retold { msg: *of, text: text.clone() });
                    // The names in it may be others now.
                    self.store.change_op(self.places[room].room.n, of)?;
                    self.on_named_late(room, who, &msg, &op.hash)?;
                }
            }
            What::EditAsk { .. } | What::Answer { .. } => self.note_files(room, &op.hash, who, what)?,
            What::Command { bot, .. } => {
                self.note_files(room, &op.hash, who, what)?;
                // It is there to be seen, but only the bot has to do something about it.
                if !op.seen && (own || *bot != self.me.id) {
                    self.store.set_seen(self.places[room].room.n, &[op.hash])?;
                }
            }
            // It may be the one that hasn't come yet.
            What::Delete { .. } if !own && self.places[room].is_direct() => self.heard_first(room)?,
            What::Profile(p) => {
                self.want_icon(&p.what.profile.face, who, room)?;
                if own && self.places[room].room.person_of(&p.what.by) == Some(self.me.id) {
                    self.recall_name(&p.what)?;
                }
                self.dirty.people.insert(*who);
                self.dirty.rooms.insert(*room);
            }
            What::Keep { name, value } if *room == self.account.own => {
                let told = Says { by: op.link.by, place: Some(op.link.place) };
                self.take_keep(name, op.link.at, value.clone(), told)?;
            }
            What::InviteKeys { id, answer, contacts } => self.note_invite(room, id, answer, contacts)?,
            // Whoever was in the call knows of it.
            What::Call { ms: Some(_) } if !own => self.store.set_seen(self.places[room].room.n, &[op.hash])?,
            What::Call { ms: None } | What::HungUp if !own && self.places[room].is_direct() => {
                if self.calls.was_turned_down(room) {
                    self.keep(&declined(room), Some(&op.hash))?;
                }
                if self.keeps.get(&declined(room)) == Some(op.hash) {
                    self.turn_down(room)?;
                } else if !self.is_blocked(who) {
                    if self.looking == Some(*room) {
                        let n = self.places[room].room.n;
                        self.read_mark(room, |s| s.set_seen(n, &[op.hash]))?;
                    }
                    if self.saw_call(room, op) {
                        self.store.set_seen(self.places[room].room.n, &[op.hash])?;
                    } else if self.may_be_read(op) {
                        self.caught_up.push((Instant::now() + CATCH_UP, *room, op.hash));
                    } else {
                        self.tell(Event::Missed { who: *who, out: false });
                    }
                }
            }
            _ => {}
        }
        self.for_program(room, who, op, what);
        Ok(())
    }

    /// The last call that this person turned down in this chat, here or on another device, is nothing they missed.
    pub fn turn_down(&mut self, room: &Hash) -> Res {
        if let (Some(call), Some(p)) = (self.keeps.get::<Hash>(&declined(room)), self.places.get(room)) {
            self.store.set(&turned_down(&call), &true)?;
            self.store.set_seen(p.room.n, &[call])?;
            self.dirty.chats.insert(*room);
        }
        Ok(())
    }

    /// Whether someone was taken out of a room and isn't back.
    fn is_removed(&self, room: &Hash, who: &Hash) -> bool {
        let l = self.places[room].room.list();
        !l.members.contains_key(who) && l.gone.get(who).is_some_and(|g| g.by != *who)
    }

    /// What people who were removed said last may still have to wait, because it was too much at once. It shows later, but
    /// nobody is called for it, and it isn't new to anyone.
    pub fn hush_removed(&mut self, room: &Hash, who: &[Hash]) -> Res {
        let Some(p) = self.places.get(room) else { return Ok(()) };
        let theirs = |o: &Op| o.shows > self.now && p.room.person_of(&o.link.by).is_some_and(|w| who.contains(&w));
        let wait = self.store.unseen(p.room.n, i64::MAX)?;
        let wait: Vec<Hash> = wait.iter().filter(|o| theirs(o)).map(|o| o.hash).collect();
        self.store.set_seen(p.room.n, &wait)?;
        Ok(())
    }

    /// Something new from someone else shows now. If it came `late` because there was too much at once, nobody hears about
    /// it unless it is for them.
    fn on_shown(&mut self, room: &Hash, who: &Hash, op: &Op, what: &What, late: bool) -> Res {
        if !what.is_message() || self.is_blocked(who) {
            return Ok(());
        }
        if late || !self.may_be_read(op) {
            self.tell_of(room, who, op, late)?;
        } else {
            self.caught_up.push((Instant::now() + CATCH_UP, *room, op.hash));
        }
        if self.looking == Some(*room) {
            let n = self.places[room].room.n;
            if op.link.said() < self.here_since {
                self.add_new(room, who, op)?;
            }
            self.read_mark(room, |s| s.set_seen(n, &[op.hash]))?;
        }
        // Also while something else is in front of the chat, which is still at the same place afterwards.
        let main = self.directs_beside(room).first().copied().unwrap_or(*room);
        if let Some(p) = self.places.get_mut(&main) {
            p.came = p.around.is_some();
        }
        Ok(())
    }

    /// Someone changed a message, and now it names this person. They hear of it if they haven't read it yet, but not if they
    /// have: nobody is called again and again with the same message.
    fn on_named_late(&mut self, room: &Hash, who: &Hash, msg: &Op, edit: &Hash) -> Res {
        let n = self.places[room].room.n;
        let Some(What::Say { re, .. }) = &msg.what else { return Ok(()) };
        if *who == self.me.id
            || self.was_read(room, msg)
            || msg.shows > self.now
            || self.is_hidden(room, msg)
            || self.tells(room) != Tell::Mentions
            // It is still to be told, and with what it says by then.
            || self.caught_up.iter().any(|c| c.2 == msg.hash)
        {
            return Ok(());
        }
        let Some(now) = self.text_of(room, msg, None)? else { return Ok(()) };
        let Some(was) = self.text_of(room, msg, Some(edit))? else { return Ok(()) };
        // Only the newest change counts, and only if the message didn't name them before.
        let newest = self.store.about(n, &msg.hash)?.into_iter().rfind(|o| matches!(o.what, Some(What::Edit { .. })));
        if newest.is_some_and(|o| o.hash == *edit)
            && self.is_at_me(room, &now, re.as_ref(), false)?
            && !self.is_at_me(room, &was, re.as_ref(), false)?
        {
            self.tell_of(room, who, msg, true)?;
        }
        Ok(())
    }

    /// What a message says since its author changed it, without one of the changes if asked.
    fn text_of(&self, room: &Hash, msg: &Op, without: Option<&Hash>) -> Res<Option<String>> {
        let Some(What::Say { text, .. }) = self.opened(room, msg) else { return Ok(None) };
        let r = &self.places[room].room;
        let who = r.person_of(&msg.link.by);
        let edits = self.store.about(r.n, &msg.hash)?.into_iter().rev();
        let mut theirs = edits.filter(|o| r.person_of(&o.link.by) == who && without != Some(&o.hash));
        let new = theirs.find_map(|o| if let Some(What::Edit { text, .. }) = o.what { Some(text) } else { None });
        Ok(Some(new.unwrap_or(text)))
    }

    /// Tells about the messages that had to wait because there were too many at once, and show by now.
    pub fn tell_slowed(&mut self) -> Res {
        let now = self.now;
        let due: Vec<_> = self.slowed.extract_if(.., |s| s.0 <= now).collect();
        for (_, room, h) in due {
            let Some(p) = self.places.get(&room) else { continue };
            // It may have been read on another device meanwhile, or deleted.
            let Some(op) = self.store.op(p.room.n, &h)?.filter(|o| !self.was_read(&room, o)) else { continue };
            let Some(who) = p.room.person_of(&op.link.by) else { continue };
            if let Some(what) = self.opened(&room, &op) {
                self.on_shown(&room, &who, &op, &what, true)?;
            }
        }
        Ok(())
    }

    /// Whether another device of this person may have read this while this one was off or had no connection. What is only
    /// just written is told at once.
    fn may_be_read(&self, op: &Op) -> bool {
        let age = self.age(op);
        let off = age > JUST_NOW || age > self.began.elapsed().as_millis().try_into().unwrap_or(i64::MAX);
        off && self.caught_up.len() < SLOWED.1 && self.own_devices() > 1
    }

    /// Tells about what came while this device was off, unless another one says by now that it was read there.
    pub fn tell_caught_up(&mut self) -> Res {
        let now = Instant::now();
        let due: Vec<_> = self.caught_up.extract_if(.., |c| c.0 <= now).collect();
        for (_, room, h) in due {
            let Some(p) = self.places.get(&room) else { continue };
            let Some(op) = self.store.op(p.room.n, &h)?.filter(|o| !self.was_read(&room, o) && o.what.is_some()) else {
                continue;
            };
            let Some(who) = p.room.person_of(&op.link.by).filter(|w| !self.is_blocked(w)) else { continue };
            if !matches!(op.what, Some(What::Call { .. } | What::HungUp)) {
                self.tell_of(&room, &who, &op, false)?;
            } else if !self.saw_call(&room, &op) {
                self.tell(Event::Missed { who, out: false });
            }
        }
        Ok(())
    }

    /// Whether this person has had the chat open on another device since they missed this call.
    fn saw_call(&self, room: &Hash, op: &Op) -> bool {
        self.keeps.mark(room).is_some_and(|m| m.ends.is_some() && m.has(&op.link))
    }

    /// Nothing counts missed calls as unread, but the other devices needn't tell of them once they were seen here.
    fn see_calls(&mut self, room: &Hash) -> Res {
        for id in self.directs_beside(room) {
            let p = &self.places[&id];
            if !p.is_direct() {
                continue;
            }
            let (n, me) = (p.room.n, self.me.id);
            let new = |o: &Op| !o.seen && p.room.person_of(&o.link.by).is_some_and(|w| w != me);
            let new: Vec<Hash> = self
                .store
                .of_kind(n, warble_sync::store::OpKind::Call)?
                .iter()
                .filter(|o| new(o))
                .map(|o| o.hash)
                .collect();
            if !new.is_empty() {
                self.read_mark(&id, |s| s.set_seen(n, &new))?;
            }
        }
        Ok(())
    }

    /// Whether this was in the message request that a direct message began with.
    fn was_asked(&self, room: &Hash, text: &str) -> Res<bool> {
        for r in self.directs_beside(room) {
            let first: Option<(i64, String)> = self.store.get(&format!("first {}", r.hex()))?;
            if first.is_some_and(|(_, all)| format!("\n\n{all}\n\n").contains(&format!("\n\n{text}\n\n"))) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The message itself is there, so what the message request said doesn't have to stand in for it any more.
    fn heard_first(&mut self, room: &Hash) -> Res {
        for r in self.directs_beside(room) {
            self.store.unset(&format!("unheard {}", r.hex()))?;
        }
        Ok(())
    }

    fn is_quiet(&self, bot: &Hash) -> bool {
        self.chosen("quiet", bot)
    }

    pub fn is_at_me(&self, room: &Hash, text: &str, re: Option<&Hash>, asked: bool) -> Res<bool> {
        let names = std::cell::OnceCell::new();
        self.is_for(room, text, re, asked, || {
            let (mine, all) = names.get_or_init(|| self.names_at(room));
            (mine, all)
        })
    }

    /// The same, for whoever has the names already.
    fn is_for<'a>(
        &self,
        room: &Hash,
        text: &str,
        re: Option<&Hash>,
        asked: bool,
        names: impl FnOnce() -> (&'a Vec<String>, &'a Vec<String>),
    ) -> Res<bool> {
        let p = &self.places[room];
        if p.is_direct() || asked {
            return Ok(true);
        }
        if let Some(op) = re.map(|h| self.store.op(p.room.n, h)).transpose()?.flatten()
            && p.room.person_of(&op.link.by) == Some(self.me.id)
        {
            return Ok(true);
        }
        if !text.contains('@') {
            return Ok(false);
        }
        let (mine, names) = names();
        let is_mine = |n: &str| mine.iter().any(|m| m.to_lowercase() == n.to_lowercase());
        Ok(marks::named(text, names).into_iter().any(is_mine))
    }

    /// What this person is called in a room, and what everyone is. They go by the name they have there and by their own. Of two
    /// that begin alike, the longer one counts.
    fn names_at(&self, room: &Hash) -> (Vec<String>, Vec<String>) {
        let called = |who: &Hash| [self.profile(who, Some(room)), self.profile(who, None)].into_iter().flatten();
        let all = self.places[room].room.list().members.keys().flat_map(called).map(|p| p.name);
        let mut mine: Vec<String> = called(&self.me.id).map(|p| p.name).collect();
        mine.extend([self.mine().name, marks::EVERYONE.into()]);
        let names = all.chain(mine.clone()).collect();
        (mine, names)
    }

    /// Calls this person to a message, with what it says by now. It may have been changed before it came here.
    /// What was too much at once doesn't call them again and again.
    fn tell_of(&mut self, room: &Hash, who: &Hash, op: &Op, late: bool) -> Res {
        let Some(m) = self.msg_view(room, op)? else { return Ok(()) };
        let at_you = self.is_at_me(room, &m.text, m.re.as_ref(), m.ask.is_some() && !self.is_quiet(who))?;
        let wanted = match self.tells(room) {
            Tell::All => at_you || !late,
            Tell::Mentions => at_you,
            Tell::Nothing => false,
        };
        let called = self.places[room].called.get(who).is_some_and(|t| (0..CALLS).contains(&(self.now - t)));
        let again = at_you && called && op.shows > op.link.at.ms;
        if wanted && !again {
            if at_you && let Some(p) = self.places.get_mut(room) {
                p.called.insert(*who, self.now);
            }
            // Without any words, it says what came.
            let text = match (m.text.trim(), &m.ask, m.files.first()) {
                ("", Some(a), _) => clean(&a.ask.title, 200),
                ("", _, Some((f, _))) => plain_name(&f.name),
                _ => m.text,
            };
            self.tell(Event::Told(Told { chat: self.chat_of(room), who: *who, msg: op.hash, text, at_you }));
        }
        Ok(())
    }

    /// Notes when someone has been slowed down for ten minutes, for the owner and admins.
    fn note_flood(&mut self, room: &Hash, who: &Hash, op: &Op) {
        let runs = self.runs(room, &self.me.id);
        let Some(p) = self.places.get_mut(room) else { return };
        let said = op.link.said();
        if op.shows - said < LATE {
            p.flood.remove(who);
            return;
        }
        let long = p.flood.entry(*who).or_insert(Flood { since: said, count: 0 }).goes_on(said);
        if long && runs && *who != self.me.id {
            p.flooder = Some(*who);
        }
    }

    // ---- looking ----

    /// A chat is in front of someone's eyes, or none is.
    pub fn look(&mut self, chat: Option<Hash>) -> Res {
        let was = self.looking.take();
        self.tell_marks(|r| Some(*r) == was);
        let Some(room) = chat.and_then(|c| self.chat_room(&c)) else {
            // The mark above the new messages is only for the visit that saw them.
            if let Some(p) = was.and_then(|r| self.places.get_mut(&r)) {
                p.new = None;
            }
            return Ok(());
        };
        self.looking = Some(room);
        if was != Some(room) {
            let read = self.read_to(&room);
            self.places.get_mut(&room).into_iter().for_each(|p| p.read = read);
        }
        if self.mark_new(&room)? {
            for id in self.directs_beside(&room) {
                self.set_all_read(&id, self.now)?;
            }
        } else if was != Some(room)
            && let Some(p) = self.places.get_mut(&room)
        {
            (p.new, p.late) = (None, None);
        }
        if was != Some(room) {
            self.see_calls(&room)?;
        }
        self.dirty.chats.insert(room);
        Ok(())
    }

    /// Everything in a room that shows by then has been read. With tens of thousands, noting that for each of them takes a
    /// second, so the first ones are done now and the others in the next steps of the clock.
    pub fn set_all_read(&mut self, room: &Hash, now: i64) -> Res {
        let n = self.places[room].room.n;
        let upto = self.store.newest_row()?;
        let name = reading(room);
        let more = self.read_mark(room, |s| {
            let more = s.set_some_seen(n, upto, now, READ)? == READ;
            if more {
                s.set(&name, &(upto, now))?;
            }
            Ok(more)
        })?;
        if more {
            self.reading.insert(*room, (upto, now));
        }
        Ok(())
    }

    /// Goes on marking messages as read for a moment.
    pub fn read_on(&mut self) -> Res {
        let began = Instant::now();
        while let Some((&room, &(upto, now))) = self.reading.first_key_value() {
            let Some(n) = self.places.get(&room).map(|p| p.room.n) else {
                self.reading.remove(&room);
                continue;
            };
            let done = self.store.together(|| {
                while self.store.set_some_seen(n, upto, now, READ)? == READ {
                    if began.elapsed() > READS {
                        return Ok(false);
                    }
                }
                self.store.unset(&reading(&room))?;
                Ok::<_, warble_sync::store::StoreError>(true)
            })?;
            if !done {
                break;
            }
            self.reading.remove(&room);
            self.dirty.chats.insert(room);
        }
        Ok(())
    }

    /// What was still being marked as read when Warble ended.
    pub fn load_reading(&mut self) -> Res {
        for (name, upto) in self.store.all(READING)? {
            if let Some(room) = crate::own::hash(&name[READING.len()..]) {
                self.reading.insert(room, upto);
            }
        }
        Ok(())
    }

    /// Whether this person has read a message, also if that isn't noted for each of them yet.
    fn was_read(&self, room: &Hash, op: &Op) -> bool {
        op.seen || self.reading.contains_key(room) && self.mark(room).is_some_and(|m| m.has(&op.link))
    }

    /// Notes which messages of a chat are new to this person and which came late, for the line above the first of them.
    /// None of them counts as read because of that. Gives back whether there are any.
    pub fn mark_new(&mut self, room: &Hash) -> Res<bool> {
        let Some(p) = self.places.get(room) else { return Ok(false) };
        let n = p.room.n;
        let all = self.unread(room)?.0;
        if all == 0 {
            return Ok(false);
        }
        // Something came since they were all read, a moment ago.
        if let Some((upto, now)) = self.reading.remove(room) {
            self.store.set_some_seen(n, upto, now, i64::MAX as usize)?;
            self.store.unset(&reading(room))?;
        }
        let mark = self.read_to(room);
        let mut late = mark.map(|m| self.store.unseen_until(n, m, self.now)).transpose()?.unwrap_or_default();
        late.retain(|o| !self.is_hidden(room, o));
        let mut from: Vec<Hash> = vec![];
        for o in &late {
            if let Some(w) = self.places[room].room.person_of(&o.link.by)
                && !from.contains(&w)
            {
                from.push(w);
            }
        }
        let bar = late.first().map(|o| (late.len() as u32, from, o.hash));
        let from = mark.unwrap_or(Moment { ms: i64::MIN, tick: 0 });
        let new = self.store.first_unseen(n, from, self.now, |o| !self.is_hidden(room, o))?;
        let Some(first) = new.as_ref().or(late.first()).map(|o| o.hash) else { return Ok(false) };
        let count = all.saturating_sub(late.len() as u32);
        if let Some(p) = self.places.get_mut(room) {
            (p.new, p.late) = (Some((first, count)), bar);
        }
        Ok(true)
    }

    /// Something that was said while this person was away comes in while they look at the chat, as it does right after a
    /// start. It is as new to them as what was here before they looked.
    fn add_new(&mut self, room: &Hash, who: &Hash, op: &Op) -> Res {
        let p = &self.places[room];
        let first = |old: &Hash| -> Res<Hash> {
            let old = self.store.op(p.room.n, old)?.filter(|o| (o.link.at, o.hash) < (op.link.at, op.hash));
            Ok(old.map_or(op.hash, |o| o.hash))
        };
        let (mut new, mut late) = (p.new, p.late.clone());
        if p.read.is_some_and(|m| op.link.at <= m) {
            late = Some(match late {
                Some((count, mut from, old)) => {
                    if !from.contains(who) {
                        from.push(*who);
                    }
                    (count + 1, from, first(&old)?)
                }
                None => (1, vec![*who], op.hash),
            });
        } else {
            new = Some(match new {
                // Without any that are new, this stands for the first one that came late.
                Some((old, count)) if count > 0 => (first(&old)?, count + 1),
                _ => (op.hash, 1),
            });
        }
        if let Some(p) = self.places.get_mut(room) {
            (p.new, p.late) = (new, late);
        }
        Ok(())
    }

    /// The rooms that show as one chat with this one.
    fn directs_beside(&self, room: &Hash) -> Vec<Hash> {
        match self.places.get(room).and_then(|p| p.with(&self.me.id)) {
            Some(who) => self.directs(&who),
            None => vec![*room],
        }
    }

    fn is_hidden(&self, room: &Hash, op: &Op) -> bool {
        self.is_hidden_from(room, &op.link.by)
    }

    /// Whether nothing from a device shows here.
    fn is_hidden_from(&self, room: &Hash, device: &Hash) -> bool {
        let who = self.places[room].room.person_of(device);
        who.is_none_or(|w| self.is_blocked(&w) && !self.places[room].is_direct())
    }

    /// How many messages of a room are unread, and how many of those are for this person. A room that nobody looks at can
    /// have tens of thousands, and to know who they are for, each has to be read. So that goes on from where it was done
    /// last, a few at a time, and until [`Node::count_on`] is through there may be more for this person.
    fn unread(&self, room: &Hash) -> Res<(u32, u32)> {
        if let Some((upto, _)) = self.reading.get(room) {
            let mut sum = (0, 0);
            for (_, o) in self.store.unseen_after(self.places[room].room.n, *upto, self.now, i64::MAX as usize)? {
                if let Some(what) = o.what.as_ref().filter(|_| !self.is_hidden(room, &o)) {
                    sum = (sum.0 + 1, sum.1 + u32::from(self.names_me(room, &o, what)?));
                }
            }
            return Ok(sum);
        }
        let late = self.count_some(room)?;
        let n = self.places[room].room.n;
        let all = self.counted.borrow();
        let c = all.get(room).ok_or("it was counted a moment ago")?;
        let mut at = c.at.clone();
        late.into_iter().for_each(|(d, yes)| *at.entry(d).or_default() += u32::from(yes));
        let mut sum = (0, 0);
        for (d, count) in self.store.count_unseen(n, self.now)? {
            if !self.is_hidden_from(room, &d) {
                let [at, before] = [&at, &c.before].map(|a| a.get(&d).copied().unwrap_or(0));
                sum = (sum.0 + count, sum.1 + at.max(before.min(count)));
            }
        }
        #[cfg(debug_assertions)]
        if !c.more {
            let mut real = (0, 0);
            for o in self.store.unseen(n, self.now)?.iter().filter(|o| !self.is_hidden(room, o)) {
                let at = o.what.as_ref().map(|w| self.names_me(room, o, w)).transpose()?;
                real = (real.0 + 1, real.1 + u32::from(at == Some(true)));
            }
            debug_assert_eq!(sum, real, "the unread messages of {} were counted wrong", room.short());
        }
        Ok(sum)
    }

    /// Whether a message is for this person, the way it reads now.
    fn names_me(&self, room: &Hash, op: &Op, what: &What) -> Res<bool> {
        let What::Say { text, re, ask, .. } = what else { return Ok(false) };
        let text = self.text_of(room, op, None)?.unwrap_or_else(|| text.clone());
        self.is_at_me(room, &text, re.as_ref(), ask.is_some())
    }

    /// Goes through the next few unread messages of a room. Gives back who the ones are from that have to be looked at
    /// again the next time, and whether each is for this person.
    fn count_some(&self, room: &Hash) -> Res<Vec<(Hash, bool)>> {
        let p = &self.places[room];
        let n = p.room.n;
        let (mine, names) = self.names_at(room);
        let changed = self.store.changed(n);
        let mut all = self.counted.borrow_mut();
        let mut c = all.remove(room).filter(|c| c.room == n).unwrap_or_default();
        if c.room != n || c.names != names || c.upto >= changed {
            let mut before = c.before;
            for (d, at) in c.at {
                let was = before.entry(d).or_default();
                *was = at.max(*was);
            }
            c = Counted { room: n, names, before, ..Counted::default() };
        }
        let mut late: Vec<(Hash, bool)> = vec![];
        // Something that still waits for its time isn't to be left out later, so what came after it is counted each time.
        let upto = self.store.shown_to(n, self.now)?.max(c.upto);
        let some = self.store.unseen_after(n, c.upto, self.now, COUNT)?;
        c.more = some.len() == COUNT && some.last().is_some_and(|(i, _)| *i <= upto);
        let some = if some.len() == COUNT && !c.more {
            self.store.unseen_after(n, c.upto, self.now, i64::MAX as usize)?
        } else {
            some
        };
        let upto = if c.more { some.last().map_or(upto, |(i, _)| *i) } else { upto };
        for (i, o) in some {
            let mut at = false;
            if let Some(What::Say { text, re, ask, .. }) = &o.what {
                let text = self.text_of(room, &o, None)?.unwrap_or_else(|| text.clone());
                at = self.is_for(room, &text, re.as_ref(), ask.is_some(), || (&mine, &c.names))?;
                if let Some(h) = re.filter(|_| !at && i <= upto)
                    && self.store.op(n, &h)?.is_none()
                {
                    c.answers.push((o.link.by, h));
                }
            }
            if i > upto {
                late.push((o.link.by, at));
            } else {
                *c.at.entry(o.link.by).or_default() += u32::from(at);
            }
        }
        c.upto = upto;
        // What one of them answers may have come since.
        let mut still = vec![];
        for (by, h) in std::mem::take(&mut c.answers) {
            match self.store.op(n, &h)? {
                Some(o) if p.room.person_of(&o.link.by) == Some(self.me.id) => *c.at.entry(by).or_default() += 1,
                Some(_) => {}
                None => still.push((by, h)),
            }
        }
        c.answers = still;
        if !c.more {
            c.before.clear();
        }
        all.insert(*room, c);
        Ok(late)
    }

    /// Goes on counting for a moment where there were too many unread messages to do it at once.
    pub fn count_on(&mut self) -> Res {
        let began = Instant::now();
        while let Some(room) = self.still_counting() {
            self.count_some(&room)?;
            if !self.counted.borrow().get(&room).is_some_and(|c| c.more) {
                self.dirty.chats.insert(room);
            }
            if began.elapsed() > COUNTS {
                break;
            }
        }
        Ok(())
    }

    /// A room whose unread messages aren't all counted yet.
    pub fn still_counting(&self) -> Option<Hash> {
        let all = self.counted.borrow();
        let counts = |r: &Hash| self.places.contains_key(r) && !self.reading.contains_key(r);
        all.iter().find(|(r, c)| c.more && counts(r)).map(|(r, _)| *r)
    }

    // ---- showing ----

    pub fn chat_view(&self, room: &Hash) -> Res<Option<ChatView>> {
        let Some(p) = self.places.get(room) else { return Ok(self.asking_view(room)) };
        if p.kind == Kind::Own {
            return Ok(None);
        }
        let with = p.with(&self.me.id);
        let rooms = self.directs_beside(room);
        // The first one stands for all of them.
        let main = rooms.first().unwrap_or(room);
        let p = &self.places[main];
        let id = with.unwrap_or(*room);
        let mut v =
            ChatView { id, new: p.new, late: p.late.clone(), flood: p.flooder, newest: true, ..ChatView::default() };
        let around = self.around(main)?;
        for r in &rooms {
            self.collect(r, around, self.loaded(main)?, p.after, &mut v)?;
        }
        for r in &rooms {
            if let Some(who) = with
                && let Some((at, text)) = self.store.get::<(i64, String)>(&format!("unheard {}", r.hex()))?
            {
                v.msgs.push(MsgView { text: tidy(&text), ..blank(Hash::of("warble first", &[&r.0]), who, at) });
            }
        }
        v.came = p.came && !v.newest;
        // What came in the same millisecond is in order already, and stays that way.
        v.msgs.sort_by_key(|m| m.at);
        // One line is enough for several things in a row that can't be shown.
        let newer = |m: &MsgView| matches!(m.notice, Some(Notice::Newer { .. })).then_some(m.who);
        for i in (1..v.msgs.len()).rev() {
            if newer(&v.msgs[i]).is_some() && newer(&v.msgs[i]) == newer(&v.msgs[i - 1]) {
                v.msgs.remove(i - 1);
            }
        }
        (v.unread, v.at) = self.count_new(&rooms)?;
        // Several waiting messages in a row share one line, under the last of them.
        for i in 1..v.msgs.len() {
            if v.msgs[i].wait.is_some() && v.msgs[i].wait == v.msgs[i - 1].wait {
                v.msgs[i - 1].wait = None;
            }
        }
        if let Some((_, text, re)) = self.drafts()?.into_iter().find(|(c, ..)| *c == id) {
            // What it answers may have been deleted while Warble wasn't running.
            let there = |h: &Hash| {
                let op = |r| self.store.op(self.places[r].room.n, h).ok().flatten();
                rooms.iter().filter_map(op).any(|o| o.what.is_some())
            };
            (v.draft, v.reply) = (text, re.filter(there));
        }
        for r in &rooms {
            v.waiting += self.unsent(r)?;
        }
        v.quoted = self.quoted(&rooms, &v)?;
        v.old = self.too_old(room)?;
        v.moved = rooms.iter().any(|r| self.places[r].room.has_moved());
        v.newer = rooms.iter().find_map(|r| self.places[r].room.newer());
        Ok(Some(v))
    }

    /// How many messages of this person only this device has, although someone else should get them.
    fn unsent(&self, room: &Hash) -> Res<u32> {
        let p = &self.places[room];
        let mut n = 0;
        for op in self.store.unreached(p.room.n, &self.me.device)? {
            if let Some(m) = self.msg_view(room, &op)? {
                n += u32::from(matches!(m.wait, Some(Wait::Net | Wait::Anyone | Wait::Person(_))));
            }
        }
        Ok(n)
    }

    /// The messages that are answered in a chat but aren't in its list.
    fn quoted(&self, rooms: &[Hash], v: &ChatView) -> Res<Vec<MsgView>> {
        let here: HashSet<Hash> = v.msgs.iter().map(|m| m.id).collect();
        let mut out: Vec<MsgView> = vec![];
        for h in v.msgs.iter().filter_map(|m| m.re).chain(v.reply).filter(|h| !here.contains(h)) {
            if out.iter().any(|m| m.id == h) {
                continue;
            }
            for r in rooms {
                if let Some(op) = self.store.op(self.places[r].room.n, &h)?
                    && op.shows <= self.now
                    && !self.is_hidden(r, &op)
                    && let Some(m) = self.msg_view(r, &op)?
                {
                    out.push(m);
                }
            }
        }
        Ok(out)
    }

    /// How many messages of some rooms are unread, and how many of those are for this person.
    fn count_new(&self, rooms: &[Hash]) -> Res<(u32, u32)> {
        let mut sum = (0, 0);
        for r in rooms {
            let (all, at) = self.unread(r)?;
            sum = (sum.0 + all, sum.1 + at);
        }
        Ok(sum)
    }

    /// What the sidebar shows of a chat.
    pub fn chat_head(&self, room: &Hash) -> Res<Option<Head>> {
        let of = |v: ChatView| Head { id: v.id, unread: v.unread, at: v.at, last: v.msgs.last().map(|m| m.at) };
        let Some(p) = self.places.get(room) else { return Ok(self.asking_view(room).map(of)) };
        if p.kind == Kind::Own {
            return Ok(None);
        }
        let Some(with) = p.with(&self.me.id) else {
            let (unread, at) = self.count_new(&[*room])?;
            return Ok(Some(Head { id: *room, unread, at, last: None }));
        };
        let rooms = self.directs_beside(room);
        let mut v = ChatView { id: with, newest: true, ..ChatView::default() };
        for r in &rooms {
            // The last one may not show, so there are a few.
            self.collect(r, None, 5, 0, &mut v)?;
            if let Some((at, _)) = self.store.get::<(i64, String)>(&format!("unheard {}", r.hex()))? {
                v.msgs.push(blank(Hash::ZERO, with, at));
            }
        }
        v.msgs.sort_by_key(|m| m.at);
        (v.unread, v.at) = self.count_new(&rooms)?;
        Ok(Some(of(v)))
    }

    /// Someone here runs a version that this one can't work with any more.
    fn too_old(&self, room: &Hash) -> Res<Option<Hash>> {
        let Some(l) = self.list(room) else { return Ok(None) };
        // The room has gone on without these.
        let gone: Vec<Hash> = self.store.get(&behind(room))?.unwrap_or_default();
        let old =
            |d: &Hash| self.heard.get(d).is_some_and(|h| h.version != Version::default() && h.version < (0, 1, 0, 0));
        Ok(l.members.iter().find(|(w, m)| !gone.contains(w) && m.devices.keys().any(old)).map(|(w, _)| *w))
    }

    /// Where the message is that the chat was opened at.
    fn around(&self, room: &Hash) -> Res<Option<(Moment, Hash)>> {
        let Some(h) = self.places.get(room).and_then(|p| p.around) else { return Ok(None) };
        let room = self.room_of(&self.chat_of(room), &h)?;
        Ok(self.store.op(self.places[&room].room.n, &h)?.map(|o| (o.link.at, o.hash)))
    }

    /// Someone has scrolled up in a chat, or nobody has any more.
    pub fn stay(&mut self, chat: Option<Hash>) -> Res {
        self.places.values_mut().for_each(|p| p.top = None);
        let Some(room) = chat.and_then(|c| self.chat_room(&c)) else { return Ok(()) };
        let room = self.directs_beside(&room).first().copied().unwrap_or(room);
        let top = self.top(&room)?;
        if let Some(p) = self.places.get_mut(&room) {
            p.top = top;
        }
        Ok(())
    }

    /// The first message of a chat that is on the screen, if that goes on to the end.
    fn top(&self, room: &Hash) -> Res<Option<(Moment, Hash)>> {
        let Some(p) = self.places.get(room).filter(|p| p.around.is_none()) else { return Ok(None) };
        let end = (Moment { ms: i64::MAX, tick: u32::MAX }, Hash([255; 48]));
        let mut top: Option<(Moment, Hash)> = None;
        for r in self.directs_beside(room) {
            let ops = self.store.before(self.places[&r].room.n, end, self.now, p.loaded)?;
            let first = ops.last().map(|o| (o.link.at, o.hash));
            top = top.into_iter().chain(first).min();
        }
        Ok(top)
    }

    /// How many messages are on the screen up to the newest, or to the one the chat was opened at. What someone has scrolled
    /// up to stays, whatever has come since.
    fn loaded(&self, room: &Hash) -> Res<usize> {
        let Some(p) = self.places.get(room) else { return Ok(PAGE) };
        let mut most = p.loaded;
        if let Some(top) = p.top.filter(|_| p.around.is_none()) {
            for r in self.directs_beside(room) {
                let n = self.places[&r].room.n;
                // As many as there are would look as if there were earlier ones, too.
                let all = self.store.before(n, top, self.now, 1)?.is_empty();
                most = most.max(self.store.after(n, top, self.now, STAY)?.len() + usize::from(all));
            }
        }
        Ok(most)
    }

    /// Puts one more page of earlier messages on the screen. If that gets too many, those furthest below go.
    pub fn load_older(&mut self, room: &Hash) -> Res {
        let at = self.around(room)?;
        let Some(p) = self.places.get(room) else { return Ok(()) };
        let (most, after) = (self.loaded(room)?, if at.is_some() { p.after } else { 0 });
        let mut edge = None;
        if most + after + PAGE > PAGES {
            let from = at.unwrap_or((Moment { ms: i64::MAX, tick: u32::MAX }, Hash([255; 48])));
            for r in self.directs_beside(room) {
                let ops = self.store.before(self.places[&r].room.n, from, self.now, most)?;
                // Where there is no more of one room, the others say how far this got.
                edge = edge.max(ops.last().filter(|_| ops.len() == most).map(|o| (o.link.at, o.hash)));
            }
        }
        let p = self.places.get_mut(room).expect("it was there a moment ago");
        match edge {
            Some((_, h)) => (p.around, p.loaded, p.after) = (Some(h), PAGE, PAGES - PAGE),
            None => p.loaded = most + PAGE,
        }
        if self.places[room].top.is_some() {
            self.places.get_mut(room).expect("it was there a moment ago").top = self.top(room)?;
        }
        Ok(())
    }

    /// The same for later ones.
    pub fn load_newer(&mut self, room: &Hash) -> Res {
        let Some(at) = self.around(room)? else { return Ok(()) };
        let Some(p) = self.places.get(room) else { return Ok(()) };
        let (before, most) = (p.loaded, p.after);
        let mut edge: Option<(Moment, Hash)> = None;
        if before + most + PAGE > PAGES {
            for r in self.directs_beside(room) {
                let ops = self.store.after(self.places[&r].room.n, at, self.now, most)?;
                if let Some(o) = ops.last().filter(|_| ops.len() == most) {
                    let last = (o.link.at, o.hash);
                    edge = Some(edge.map_or(last, |e| e.min(last)));
                }
            }
        }
        let p = self.places.get_mut(room).expect("it was there a moment ago");
        match edge {
            Some((_, h)) => (p.around, p.loaded, p.after) = (Some(h), PAGES - PAGE, PAGE),
            None => p.after += PAGE,
        }
        Ok(())
    }

    /// Once the newest messages are on the screen again, the chat goes on from its end, so that new ones show.
    pub fn reach_end(&mut self, room: &Hash) -> Res {
        let at = self.around(room)?;
        let Some(p) = self.places.get(room) else { return Ok(()) };
        let mut all = PAGE;
        if let Some(at) = at {
            for r in self.directs_beside(room) {
                let n = self.places[&r].room.n;
                let later = self.store.after(n, at, self.now, p.after)?.len();
                if later == p.after {
                    return Ok(());
                }
                all = all.max(later + self.store.before(n, at, self.now, p.loaded)?.len());
            }
        }
        let p = self.places.get_mut(room).expect("it was there a moment ago");
        (p.around, p.loaded) = (None, all);
        Ok(())
    }

    fn collect(&self, room: &Hash, around: Option<(Moment, Hash)>, most: usize, after: usize, v: &mut ChatView) -> Res {
        let p = &self.places[room];
        let n = p.room.n;
        let end = (Moment { ms: i64::MAX, tick: u32::MAX }, Hash([255; 48]));
        let mut ops = self.store.before(n, around.unwrap_or(end), self.now, most)?;
        let more = ops.len() == most;
        v.more |= more;
        ops.reverse();
        if let Some(at) = around {
            let later = self.store.after(n, at, self.now, after)?;
            v.newest &= later.len() < after;
            ops.extend(later);
        }
        let first = if more { ops.first().map_or(0, |o| o.link.at.ms) } else { i64::MIN };
        let last = if v.newest { i64::MAX } else { ops.last().map_or(i64::MAX, |o| o.link.at.ms) };
        for op in &ops {
            if !self.is_hidden(room, op)
                && let Some(m) = self.msg_view(room, op)?
            {
                v.msgs.push(m);
            }
        }
        let lines: Vec<(Hash, i64)> = self.store.get(&lines(room))?.unwrap_or_default();
        let ahead: Vec<(i64, i64)> =
            ops.iter().map(|o| (o.link.at.ms, o.link.said())).filter(|(at, said)| at > said).collect();
        let events = &p.room.list().events;
        // Nothing comes before the room was made, whatever the clocks said then.
        let start = events.iter().map(|e| e.time).chain(ops.first().map(|o| o.link.at.ms)).min().unwrap_or(0);
        for e in events {
            // One that was dated later than it came here is where it came.
            let early = lines.iter().find(|(id, _)| *id == e.id).map(|l| l.1);
            let came = early.unwrap_or(e.said);
            let at = match &e.did {
                Did::Made { .. } if more => continue,
                Did::Made { .. } if e.time > start => start - 1,
                _ => line_at(early.map_or(e.time, |c| c.min(e.said)), came.min(e.said), &ahead),
            };
            if (first..=last).contains(&at)
                && let Some((who, notice)) = self.notice(p, &e.id, &e.did)
            {
                let time = came.min(self.now);
                v.msgs.push(MsgView { notice: Some(notice), time, ..blank(e.id, who, at) });
            }
        }
        v.msgs.extend(self.name_lines(room, first..=last));
        for (d, place) in p.room.clashes() {
            if let Some(who) = p.room.person_of(d)
                && let Some((_, l)) = self.store.at_place(n, d, place)?
                && (first..=last).contains(&l.at.ms)
            {
                let id = Hash::of("warble clash", &[&room.0, &d.0]);
                v.msgs.push(MsgView {
                    notice: Some(Notice::TwoWays { who }),
                    time: l.said(),
                    ..blank(id, who, l.at.ms)
                });
            }
        }
        Ok(())
    }

    /// The line in the chat for a change of the member list, if it has one.
    fn notice(&self, p: &Place, change: &Hash, did: &Did) -> Option<(Hash, Notice)> {
        let l = p.room.list();
        // Someone who has reset their identity since is still the same person, as with what they said.
        let now = |who: &Hash| l.now(who);
        let all = |who: &[Hash]| who.iter().map(now).collect::<Vec<_>>();
        let (who, n) = match did {
            Did::Made { by } if p.is_room() => (now(by), Notice::Made { by: now(by) }),
            Did::Joined { who, by, .. } => {
                let who = now(who);
                let open = l.members.get(&who).is_some_and(Member::sees_more);
                (who, Notice::Joined { who, by: now(by), like: self.looks_like(&p.room, &who), open })
            }
            Did::Bot { who, by } => (*who, Notice::Bot { who: *who, by: now(by) }),
            Did::DeviceAdded { who, .. } if p.is_room() => (now(who), Notice::DeviceAdded { who: now(who) }),
            Did::DeviceGone { who, .. } => (now(who), Notice::DeviceGone { who: now(who) }),
            Did::Removed { who, by, since } => {
                let ended = |i: &&Invite| i.off == Some(*change) && i.card.until > self.now;
                let links = l.invites.values().filter(ended).any(|i| i.by == self.me.id);
                (now(by), Notice::Removed { who: all(who), by: now(by), cleared: since.is_some(), links })
            }
            Did::Left { who } => (now(who), Notice::Left { who: now(who) }),
            Did::Reset { new, .. } => (now(new), Notice::Reset { who: now(new) }),
            Did::Owner { who } => (now(who), Notice::Owner { who: now(who) }),
            Did::Overruled { who, by, role } => {
                (now(by), Notice::Overruled { who: all(who), by: now(by), role: *role })
            }
            _ => return None,
        };
        Some((who, n))
    }

    fn msg_view(&self, room: &Hash, op: &Op) -> Res<Option<MsgView>> {
        let p = &self.places[room];
        let n = p.room.n;
        let Some(who) = p.room.person_of(&op.link.by) else { return Ok(None) };
        let mut m = blank(op.hash, who, op.link.at.ms);
        m.time = op.link.said().min(op.shows);
        let mut asked = None;
        match self.opened(room, op) {
            Some(What::Say { text, re, files, preview, ask }) => {
                m.text = tidy(&text);
                m.re = re;
                m.files = files.into_iter().map(|f| self.file_view(f, room)).collect();
                m.preview = preview.filter(|p| p.url.contains("://") && m.text.contains(&p.url));
                asked = ask;
            }
            Some(What::Command { name, values, .. }) => m.command = Some((clean(&name, 100), values)),
            Some(What::Call { ms: None } | What::HungUp)
                if self.store.get(&turned_down(&op.hash))?.unwrap_or(false) =>
            {
                m.notice = Some(Notice::TurnedDown { who });
            }
            Some(What::Call { ms }) => m.notice = Some(Notice::Call { who, ms }),
            Some(What::HungUp) => m.notice = Some(Notice::HungUp { who }),
            None if op.newer => m.notice = Some(Notice::Newer { who }),
            _ => return Ok(None),
        }
        let mut answers: Vec<(Hash, Option<u32>, Vec<Given>)> = vec![];
        let mut put = |w: Hash, choice: Option<u32>, values: Vec<Given>| {
            answers.retain(|(x, ..)| *x != w);
            answers.push((w, choice, values));
        };
        if asked.is_some() {
            for (name, (_, c, vals)) in
                self.store.all::<(Moment, Option<u32>, Vec<Given>)>(&format!("answer {n} {} ", op.hash.hex()))?
            {
                if let Some(w) = name.rsplit(' ').next().and_then(crate::own::hash) {
                    put(w, c, vals);
                }
            }
            let changed: Option<(Hash, What)> = self.store.get(&format!("changed {n} {}", op.hash.hex()))?;
            if let Some((w, What::EditAsk { ask, .. })) = changed
                && w == who
            {
                asked = Some(ask);
            }
        }
        for o in self.store.about(n, &op.hash)? {
            let Some(w) = p.room.person_of(&o.link.by) else { continue };
            if o.shows > self.now || (self.is_blocked(&w) && w != who) {
                continue;
            }
            match o.what {
                Some(What::Edit { text, .. }) if w == who => {
                    let text = tidy(&text);
                    // The picture of a page goes with the link to it.
                    m.preview = m.preview.take().filter(|_| link(&m.text) == link(&text));
                    (m.text, m.edited) = (text, true);
                }
                Some(What::EditAsk { ask, .. }) if w == who => asked = Some(ask),
                Some(What::Preview { preview, .. }) if w == who => {
                    // A card is only ever about a link that the message has.
                    m.preview = preview.filter(|p| p.url.contains("://") && m.text.contains(&p.url));
                }
                Some(What::React { emoji, on, .. }) => {
                    let emoji = clean(&emoji, 32);
                    let i = m.reactions.iter().position(|(e, _)| *e == emoji);
                    let list = match i {
                        Some(i) => &mut m.reactions[i].1,
                        None if on => {
                            m.reactions.push((emoji, vec![]));
                            &mut m.reactions.last_mut().expect("it was just added").1
                        }
                        None => continue,
                    };
                    list.retain(|x| *x != w);
                    if on {
                        list.push(w);
                    }
                }
                Some(What::Answer { choice, values, .. }) => put(w, choice, values),
                _ => {}
            }
        }
        m.reactions.retain(|(_, l)| !l.is_empty());
        m.ask = asked.map(|ask| Box::new(AskView { ask: *ask, answers }));
        if who == self.me.id && m.notice.is_none() {
            let held: Option<bool> = self.store.get(&format!("held {n} {}", op.hash.hex()))?;
            m.held = held.map(|h| h || op.reached);
            m.wait = self.waits(p, op, &m);
        }
        Ok(Some(m))
    }

    pub fn file_view(&self, mut f: FileRef, room: &Hash) -> (FileRef, Have) {
        f.name = files::plain_name(&f.name);
        let have = self.have(&f, room);
        (f, have)
    }

    /// What a message of this person is still waiting for. Without friends who have the same time, it may be the present
    /// clock that is wrong and not the one it was written by.
    fn waits(&self, p: &Place, op: &Op, m: &MsgView) -> Option<Wait> {
        let there = op.link.at.ms - AHEAD;
        if there > self.now && self.clock_fits {
            return Some(Wait::Until(there));
        }
        let files = m.files.iter().any(|(f, _)| f.size <= SMALL && self.files.is_unsent(&f.id));
        // Another device of this person has it, but only this one knows if anyone else does.
        let elsewhere = op.link.by != self.me.device;
        if !p.is_direct() && p.room.was_out(&self.store, &op.link) {
            return Some(Wait::Never);
        }
        if op.reached && p.room.is_slowed(&op.hash, self.now) {
            return Some(Wait::Slowed);
        }
        if (op.reached && !files) || elsewhere || m.held.is_some() || self.now - op.link.said() < SOON {
            return None;
        }
        let list = p.room.list();
        let own = |b: &Option<Bot>| b.as_ref().is_some_and(|b| b.owner == self.me.id);
        let for_them = |m: &Member| !own(&m.bot) && !p.room.is_before(&self.store, &m.from, &op.link);
        if !p.is_direct() && !list.members.iter().any(|(w, m)| *w != self.me.id && for_them(m)) {
            // Nobody else was in the room yet, and whoever came later doesn't get what was said before.
            return None;
        }
        if !list.members.contains_key(&self.me.id) || p.with(&self.me.id).is_some_and(|w| self.is_blocked(&w)) {
            return Some(Wait::Never);
        }
        if self.is_cut_off() {
            return Some(Wait::Net);
        }
        if p.room.is_apart() {
            return Some(Wait::Versions);
        }
        Some(p.with(&self.me.id).map_or(Wait::Anyone, Wait::Person))
    }

    /// Whether there is a link to someone else in this room.
    pub fn meets_someone(&self, room: &Hash) -> bool {
        let Some(l) = self.list(room) else { return false };
        let other = |d: &Hash| l.device(d).is_some_and(|c| c.person != self.me.id);
        self.net.links().iter().any(|l| other(&l.device()))
    }

    /// This PC has no network at all, or one that lets nobody through.
    pub fn is_cut_off(&self) -> bool {
        let alone = || self.net.here().direct.iter().all(|a| a.ip().is_loopback());
        self.outside && self.net.links().is_empty() && (self.sent_online == Some(false) || alone())
    }

    /// Looks at messages again once they have waited long enough to say so.
    pub fn waiting_soon(&mut self) -> Res {
        for (id, p) in &mut self.places {
            let at = p.room.newest().ms;
            if p.room.forget_slowed(self.now) || (SOON..SOON + 3000).contains(&(self.now - at)) {
                self.files.waiting.insert(*id);
            }
        }
        Ok(())
    }

    // ---- finding ----

    pub fn search(&self, text: String, chat: Option<Hash>) -> Res {
        let only = chat.and_then(|c| self.chat_room(&c)).and_then(|r| self.places.get(&r)).map(|p| p.room.n);
        let mut hits = vec![];
        for (n, op) in self.store.search(&text, only, self.now, 200)? {
            let Some(id) = self.places.iter().find(|(_, p)| p.room.n == n).map(|(id, _)| *id) else { continue };
            if !self.is_hidden(&id, &op)
                && let Some(m) = self.msg_view(&id, &op)?
            {
                hits.push((self.chat_of(&id), m));
            }
        }
        self.tell(Event::Found { text, chat, hits });
        Ok(())
    }

    pub fn request_views(&self) -> Vec<RequestView> {
        let all = self.doors.requests();
        let mut all: Vec<_> =
            all.map(|r| RequestView { who: r.who, name: clean(&r.name, 32), text: tidy(&r.text), at: r.at }).collect();
        all.sort_by_key(|r| std::cmp::Reverse(r.at));
        all
    }
}

/// The first link in a text, with whatever touches it.
fn link(text: &str) -> Option<&str> {
    text.split_whitespace().find(|w| w.contains("://"))
}

/// A line in the chat with nothing in it yet.
pub fn blank(id: Hash, who: Hash, at: i64) -> MsgView {
    MsgView {
        id,
        who,
        at,
        time: at,
        text: String::new(),
        edited: false,
        re: None,
        files: vec![],
        preview: None,
        ask: None,
        command: None,
        reactions: vec![],
        wait: None,
        held: None,
        notice: None,
    }
}

/// Whatever shows this much later than it was said was held back.
const LATE: i64 = 5000;

/// Someone who says more than can show.
pub struct Flood {
    since: i64,
    count: i64,
}

impl Flood {
    /// Counts one more message, and says whether this has gone on for ten minutes. After a clock that was ahead, a few
    /// messages show late as well, but whoever floods a room says something every second or so.
    fn goes_on(&mut self, said: i64) -> bool {
        self.count += 1;
        let long = said - self.since;
        long > 600_000 && self.count * 2000 > long
    }
}

/// Where the line for a change of the member list goes. After someone's clock was ahead, messages are dated later than they
/// were said, for a day at most. The line comes after those that were there before it.
fn line_at(time: i64, said: i64, ahead: &[(i64, i64)]) -> i64 {
    ahead.iter().filter(|(_, s)| *s <= said).map(|(at, _)| *at).fold(time, i64::max)
}

#[cfg(test)]
mod tests {
    use warble_sync::log::Pace;

    use super::*;

    #[test]
    fn a_wrong_clock_is_no_flood() {
        // It all comes in at once, long after it was said.
        let floods = |said: &[i64]| {
            let (mut pace, mut flood) = (Pace::default(), None);
            said.iter().any(|at| {
                if pace.show(*at) - at < LATE {
                    flood = None;
                    return false;
                }
                flood.get_or_insert(Flood { since: *at, count: 0 }).goes_on(*at)
            })
        };
        let start = 1_800_000_000_000;
        // One message is dated half an hour ahead, and the next ones are right again.
        let mut said = vec![start, start + 30 * 60_000];
        said.extend((1..8).map(|i| start + i * 110_000));
        assert!(!floods(&said));
        let many = |every: i64| (0..12 * 60_000 / every).map(|i| start + i * every).collect::<Vec<_>>();
        assert!(!floods(&many(1500)));
        assert!(floods(&many(300)));
    }

    #[test]
    fn lines_stay_where_they_were_said() {
        // Two messages are dated ahead. Someone is removed between them, and someone else had come before both.
        let ahead = [(1200, 1000), (1201, 1100)];
        assert_eq!(line_at(1050, 1050, &ahead), 1200);
        assert_eq!(line_at(1150, 1150, &ahead), 1201);
        assert_eq!(line_at(900, 900, &ahead), 900);
        assert_eq!(line_at(1300, 1300, &ahead), 1300);
    }

    #[test]
    fn code_keeps_its_indentation() {
        assert_eq!(bare("\n\n    if a {\n        b\n    }\n\n"), "    if a {\n        b\n    }");
        assert_eq!(bare("  hello \n"), "hello");
        assert_eq!((bare(" \n "), bare("")), ("", ""));
    }

    #[test]
    fn nothing_to_see_is_blank() {
        for t in ["", " \n\t", "\u{200b}\u{200d}", "\u{2800} \u{3164}", "\u{feff}\u{fe0f}", "\u{ad}\u{2060}"] {
            assert!(is_blank(t), "{t:?}");
        }
        for t in ["a", "\u{200b}a", "👩\u{200d}🚀", "❤\u{fe0f}", ".", "\u{301}"] {
            assert!(!is_blank(t), "{t:?}");
        }
    }

    #[test]
    fn text_is_tidied() {
        assert_eq!(tidy("a\u{202e}b\nc\u{7}"), "ab\nc");
        assert_eq!(tidy("a\n\n\n\nb\n\nc\n"), "a\n\n\n\nb\n\nc\n");
        assert_eq!(
            tidy(&format!("a{}\nb\n\nc", "\n\u{200b} ".repeat(800))),
            "a\n\u{200b} \n\u{200b} \n\u{200b} \nb\n\nc"
        );
        assert_eq!(tidy(&format!("a{}b", "\u{301}".repeat(30))), format!("a{}b", "\u{301}".repeat(3)));
        // Vietnamese and old Greek in single marks, then Thai, Hindi and Hebrew.
        for whole in ["Vie\u{323}\u{302}t", "ω\u{314}\u{342}\u{345}", "ที่นี่", "हिन्दी", "שָׁלוֹם"]
        {
            assert_eq!(tidy(whole), whole);
        }
    }
}
