// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The program behind a bot: what it hears about, and what it does.
//!
//! It runs beside Warble and talks to it over its standard input and output, one line of JSON at a time. It never gets
//! the bot's key. `bots/protocol.json` describes every message, and `messages.rs` is made from it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use data_encoding::{BASE64, HEXLOWER};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use warble_crypto::Hash;
use warble_sync::log::{Ask, Field, FieldKind, FileKind, FileRef, Given, Pace, What};
use warble_sync::members::{Kind, Member};
use warble_sync::store::Op;

use crate::api::{Attach, Pick};
use crate::files::{FileId, plain_name};
use crate::node::{Dirty, Node};
use crate::people::clean;
use crate::wire::{Aside, Want};
use crate::{Fail, Res};

pub mod cli;
mod make;
#[rustfmt::skip]
#[allow(clippy::empty_structs_with_brackets)]
pub mod messages;
mod pretend;
mod run;
mod sound;

use messages as m;
use messages::{Action, Event};
use run::{Asked, News};
use sound::Sound;

pub use make::new_bot;
#[cfg(fuzzing)]
pub(crate) use run::junk;
pub use run::{FILE, Program, Toml, read_toml};

/// Something a person does that waited for the bot this long has passed.
const LATE: i64 = 3 * 60_000;
/// Something this young has been written while the bot was there.
const JUST_NOW: i64 = 10_000;
/// A program that is this far ahead of what its room shows has to stop for a while. Two bots that answer each other would
/// fill the room otherwise.
const AHEAD: i64 = 100_000;

/// How often a machine without a program looks for one.
const LOOK: Duration = Duration::from_secs(5);

/// Bytes, which travel as Base64.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&BASE64.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        BASE64.decode(s.as_bytes()).map(Self).map_err(serde::de::Error::custom)
    }
}

/// What the program was told and has asked for.
#[derive(Default)]
pub struct Talks {
    /// Grows with every program, so that nothing an older one said counts any more.
    turn: u64,
    rooms: BTreeMap<Hash, m::Room>,
    sound: Option<Sound>,
    listens: bool,
    /// Files that are on their way to a place on the disk.
    saves: HashMap<FileId, Vec<(Option<i64>, PathBuf)>>,
    /// Fields that wait for suggestions: who types, in which room, in which field, and what.
    typing: HashMap<i64, (Hash, Hash, [String; 3])>,
    typed: i64,
    /// What was said while the program started. Only then does it say which commands it has.
    early: Vec<(Hash, Hash, Op, What)>,
    /// What it heard last. A bot that is let back into a room gets the room's messages again.
    heard: VecDeque<Hash>,
    /// It was said that there are too many programs to choose from.
    unsure: bool,
    looked: Option<Instant>,
    /// How fast each room shows what the program writes.
    paces: HashMap<Hash, Pace>,
}

fn text(e: Fail) -> String {
    match e {
        Fail::Locked => "Warble is locked".into(),
        Fail::Version => "They use another version of Warble".into(),
        e @ (Fail::Old | Fail::Newer | Fail::Key | Fail::Broken | Fail::Unread(..) | Fail::Gone(_)) => e.to_string(),
        Fail::Said(s) => s,
    }
}

fn hash(s: &str) -> Res<Hash> {
    crate::own::hash(s).ok_or_else(|| Fail::Said(format!("{s} isn't the id of anything")))
}

fn file_id(s: &str) -> Res<FileId> {
    let b = HEXLOWER.decode(s.as_bytes()).ok().and_then(|b| b.try_into().ok());
    b.ok_or_else(|| Fail::Said(format!("{s} isn't the id of a file")))
}

fn file(f: &FileRef) -> m::File {
    let kind = match f.kind {
        FileKind::Picture { .. } => "picture",
        FileKind::Clip { .. } => "video",
        FileKind::Sound { .. } => "sound",
        FileKind::Other | FileKind::Later { .. } => "other",
    };
    m::File { id: HEXLOWER.encode(&f.id), name: plain_name(&f.name), size: f.size as i64, kind: kind.into() }
}

/// Who else came and went, and what they show, between two looks at a room.
pub fn changes(was: &m::Room, now: &m::Room, me: &str) -> Vec<Event> {
    fn voice<'a>(r: &'a m::Room, me: &str) -> Vec<(&'a str, &'a m::Person)> {
        let all = r.voice.iter().flat_map(|v| v.people.iter().map(|p| (v.side.as_str(), p)));
        all.filter(|(_, p)| p.id != me).collect()
    }
    let streams = |r: &m::Room| r.voice.iter().flat_map(|v| v.streams.clone()).collect::<Vec<_>>();
    let room = || now.id.clone();
    let mut out = vec![];
    for p in now.people.iter().filter(|p| p.id != me && !was.people.iter().any(|q| q.id == p.id)) {
        out.push(Event::Joined(m::JoinedEvent { room: room(), person: p.clone() }));
    }
    for p in was.people.iter().filter(|p| !now.people.iter().any(|q| q.id == p.id)) {
        out.push(Event::Left(m::LeftEvent { room: room(), person: p.clone() }));
    }
    let (a, b) = (streams(was), streams(now));
    for s in a.iter().filter(|s| !b.iter().any(|t| t.person.id == s.person.id)) {
        out.push(Event::StreamEnded(m::StreamEndedEvent { room: room(), person: s.person.clone() }));
    }
    let (c, d) = (voice(was, me), voice(now, me));
    for (side, p) in c.iter().filter(|(s, p)| !d.iter().any(|(t, q)| s == t && p.id == q.id)) {
        out.push(Event::VoiceLeft(m::VoiceLeftEvent { room: room(), side: (*side).into(), person: (*p).clone() }));
    }
    for (side, p) in d.iter().filter(|(s, p)| !c.iter().any(|(t, q)| s == t && p.id == q.id)) {
        out.push(Event::VoiceJoined(m::VoiceJoinedEvent { room: room(), side: (*side).into(), person: (*p).clone() }));
    }
    for s in b.iter().filter(|s| !a.iter().any(|t| t.person.id == s.person.id)) {
        out.push(Event::StreamStarted(m::StreamStartedEvent { room: room(), stream: s.clone() }));
    }
    out
}

/// What a value says when nobody filled it in.
fn usual(f: &Field) -> Value {
    if f.start.is_empty() { Value::Null } else { value(f, &f.start).unwrap_or(Value::Null) }
}

/// The text of a field as the value the program gets, or nothing if the field can't hold it.
fn value(f: &Field, s: &str) -> Option<Value> {
    let s = s.trim();
    Some(match &f.kind {
        FieldKind::Number { min, max } => {
            let n: i64 = s.parse().ok()?;
            if n < *min || n > *max {
                return None;
            }
            n.into()
        }
        FieldKind::Switch => match s {
            "yes" => true,
            "no" => false,
            _ => return None,
        }
        .into(),
        FieldKind::Pick => f.options.iter().find(|o| o.eq_ignore_ascii_case(s))?.clone().into(),
        FieldKind::When => s.parse::<i64>().ok()?.into(),
        FieldKind::Text | FieldKind::Person | FieldKind::File => s.into(),
    })
}

/// What was filled in, by the names of the fields. Fails if something is missing or doesn't fit.
pub fn values(
    fields: &[Field],
    given: impl Fn(usize, &str) -> Option<Given>,
    person: impl Fn(&Hash) -> Option<m::Person>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut out = BTreeMap::new();
    for (i, f) in fields.iter().enumerate() {
        let v = match given(i, &f.name) {
            None => usual(f),
            Some(Given::Text(s)) if s.trim().is_empty() => usual(f),
            Some(Given::Text(s)) => value(f, &s).ok_or_else(|| format!("“{s}” doesn't fit in {}", f.name))?,
            Some(Given::Time(t)) if f.kind == FieldKind::When => t.into(),
            Some(Given::Person(p)) if f.kind == FieldKind::Person => {
                serde_json::to_value(person(&p).ok_or("that person isn't here")?).unwrap_or_default()
            }
            Some(Given::File(x)) if f.kind == FieldKind::File => serde_json::to_value(file(&x)).unwrap_or_default(),
            Some(_) => return Err(format!("something else belongs in {}", f.name)),
        };
        if v.is_null() && !f.optional {
            return Err(format!("{} is missing", f.name));
        }
        out.insert(f.name.clone(), v);
    }
    Ok(out)
}

/// A picture's size, read from its first bytes.
fn picture(b: &[u8]) -> Option<(u32, u32)> {
    let be = |i: usize| Some(u32::from(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?)));
    let le = |i: usize| Some(u32::from(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?)));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        let n = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
        return Some((n(16)?, n(20)?));
    }
    if b.starts_with(b"GIF8") {
        return Some((le(6)?, le(8)?));
    }
    if b.starts_with(b"\xff\xd8") {
        let mut i = 2;
        while *b.get(i)? == 0xff {
            let kind = *b.get(i + 1)?;
            if matches!(kind, 0xc0..=0xcf) && !matches!(kind, 0xc4 | 0xc8 | 0xcc) {
                return Some((be(i + 7)?, be(i + 5)?));
            }
            i += 2 + be(i + 2)? as usize;
        }
    }
    None
}

/// Whether this is a single emoji and not some other text.
fn is_emoji(s: &str) -> bool {
    let shaped = s.contains(['\u{fe0f}', '\u{20e3}']);
    let letter = |c: char| c.is_whitespace() || (c.is_alphanumeric() && u32::from(c) < 0x1_f000);
    !s.is_ascii() && s.chars().count() <= 12 && (shaped || !s.contains(letter))
}

/// What the buttons of a question say.
fn buttons(l: &[String]) -> Res<Vec<String>> {
    let l: Vec<String> = l.iter().take(25).map(|b| clean(b, 80)).collect();
    if l.iter().any(String::is_empty) {
        return Err("a button of the question has no words".into());
    }
    Ok(l)
}

/// A file of the bot, with what it is.
fn attach(dir: &Path, path: &str) -> Res<Attach> {
    use std::io::Read;
    let path = dir.join(path);
    let mut head = vec![];
    let f = std::fs::File::open(&path).map_err(|e| Fail::Said(format!("{} can't be read: {e}", path.display())))?;
    f.take(256 << 10).read_to_end(&mut head)?;
    let kind = picture(&head).map_or(FileKind::Other, |(w, h)| FileKind::Picture { w, h });
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Attach { path, name, kind })
}

impl Node {
    // ---- starting and stopping ----

    pub fn start_program(&mut self) {
        if self.account.bot.is_none() || self.is_asleep() {
            return;
        }
        let Some(dir) = self.find_program() else { return };
        let jobs = self.jobs.clone();
        let heard = std::mem::take(&mut self.talks.heard);
        self.talks = Talks { turn: self.talks.turn + 1, heard, ..Talks::default() };
        let turn = self.talks.turn;
        let tell = Arc::new(move |news: News| {
            jobs.run(move |n| {
                if n.talks.turn == turn {
                    n.program_news(news);
                }
            });
        });
        let old = self.bots.program.take();
        let log = old.map(|p| p.log).unwrap_or_default();
        let mut p = Program::start(&dir, &dir.join(run::DATA), tell);
        p.log = log;
        self.bots.program = Some(p);
        self.program_began("Started");
    }

    /// The folder of this bot's program. Where a whole machine is the bot, nobody has to say which one it is as long as
    /// there is no doubt.
    fn find_program(&mut self) -> Option<PathBuf> {
        if self.program_dir.is_some() || self.bots.is_hosted() {
            return self.program_dir.clone();
        }
        let is = |d: &Path| d.join(FILE).is_file();
        if is(&self.bots_dir) {
            return Some(self.bots_dir.clone());
        }
        let all = std::fs::read_dir(&self.bots_dir).into_iter().flatten().flatten().map(|e| e.path());
        let mut all: Vec<PathBuf> = all.filter(|d| is(d)).collect();
        let folder = self.bots_dir.display().to_string();
        if all.is_empty() && !self.talks.unsure {
            self.talks.unsure = true;
            let name = self.mine().name;
            self.log_bot(&format!("There is no bot program in {folder}, so {name} only keeps its rooms going."));
        }
        if all.len() < 2 {
            return all.pop();
        }
        let name = crate::bots::slug(&self.mine().name);
        let own = all.iter().find(|d| d.file_name().is_some_and(|n| crate::bots::slug(&n.to_string_lossy()) == name));
        if own.is_none() && !self.talks.unsure {
            self.talks.unsure = true;
            self.log_bot(&format!("There are several bots in {folder}. Name the folder of this one {name}."));
        }
        own.cloned()
    }

    /// The program was started, for the first time or again.
    fn program_began(&mut self, how: &str) {
        let hello = self.hello();
        let Some(p) = &mut self.bots.program else { return };
        self.talks.rooms.clear();
        self.talks.saves.clear();
        self.talks.typing.clear();
        self.talks.listens = false;
        if let Some(s) = &self.talks.sound {
            s.set_pipe(None);
            s.quiet();
        }
        let line = match &p.broken {
            Some(b) => b.clone(),
            None => {
                p.greet(&Event::Hello(hello));
                how.to_owned()
            }
        };
        self.log_bot(&line);
        if let Err(e) = self.wear_icon() {
            self.log_bot(&format!("The icon can't be used: {}", text(e)));
        }
        self.report();
    }

    fn hello(&self) -> m::HelloEvent {
        let who = |id: &Hash, bot| m::Person { id: id.hex(), name: self.name_of(id), bot };
        m::HelloEvent {
            version: m::VERSION,
            me: who(&self.me.id, true),
            owner: self.account.bot.map(|o| who(&o, false)).unwrap_or_default(),
            data: self.bots.program.as_ref().map(|p| p.data.display().to_string()).unwrap_or_default(),
            test: false,
        }
    }

    /// Shows the icon that `bot.toml` names, unless it was the same the last time.
    fn wear_icon(&mut self) -> Res {
        let Some(p) = &self.bots.program else { return Ok(()) };
        let (icon, path) = (p.toml.icon.clone(), p.dir.join(&p.toml.icon));
        let picture = icon.contains('.') && path.is_file();
        let bytes = if picture { std::fs::read(&path)? } else { vec![] };
        let mark = (icon.clone(), Hash::of("warble bot icon", &[&bytes]));
        if icon.is_empty() || self.store.get("icon")?.as_ref() == Some(&mark) {
            return Ok(());
        }
        if bytes.len() > 256 << 10 {
            return Err("it is larger than 256 KB".into());
        }
        if picture && self::picture(&bytes).is_none() {
            return Err("it isn't a PNG, a JPEG or a GIF".into());
        }
        self.set_mine(None, if picture { Pick::Data(bytes) } else { Pick::Preset(clean(&icon, 40)) })?;
        self.store.set("icon", &mark)?;
        self.spread_profile(None)
    }

    pub fn restart_program(&mut self) {
        match &mut self.bots.program {
            Some(p) => {
                // What the old one still says is not for the new one.
                p.restart();
                self.program_began("Started again");
            }
            None => self.start_program(),
        }
    }

    pub fn program_tick(&mut self) -> Res {
        if let Some(why) = self.bots.program.as_mut().and_then(Program::tick) {
            self.program_began(why);
        }
        // Someone may copy the folder in while Warble runs.
        let look = self.bots.program.is_none() && !self.bots.is_hosted();
        if look && self.talks.looked.is_none_or(|t| t.elapsed() > LOOK) {
            self.start_program();
            self.talks.looked = Some(Instant::now());
        }
        Ok(())
    }

    fn program_news(&mut self, news: News) {
        match news {
            News::Line(s) => self.log_bot(&s),
            // The program may be waiting for an answer.
            News::Unread(n, why) if n.is_some() => self.done(n, |d| d.error = Some(why)),
            News::Unread(..) => {}
            News::Ended(how) => {
                let Some(p) = &mut self.bots.program else { return };
                let line = p.ended(&how);
                self.leave_voice();
                self.log_bot(&line);
                self.report();
            }
            News::Did(a) => {
                let Asked { n, action } = *a;
                if let Err(e) = self.program_does(n, action) {
                    self.done(n, |d| d.error = Some(text(e)));
                }
            }
        }
    }

    /// Tells the program what came of something it asked for. Without a number, only what went wrong is of interest.
    fn done(&mut self, n: Option<i64>, f: impl FnOnce(&mut m::DoneEvent)) {
        let mut d = m::DoneEvent::default();
        f(&mut d);
        match (n, &d.error) {
            (Some(n), _) => {
                d.n = n;
                self.program_hear(&Event::Done(d));
            }
            (None, Some(e)) => {
                let e = format!("That didn't work: {e}");
                self.log_bot(&e);
            }
            _ => {}
        }
    }

    fn program_hear(&mut self, e: &Event) {
        if let Some(p) = &mut self.bots.program {
            p.hear(e);
        }
    }

    // ---- what the program does ----

    fn program_does(&mut self, n: Option<i64>, a: Action) -> Res {
        if let Action::Say(m::Say { room, .. })
        | Action::Ask(m::Ask { room, .. })
        | Action::Edit(m::Edit { room, .. })
        | Action::React(m::React { room, .. }) = &a
        {
            let (pace, now) = (self.talks.paces.entry(hash(room)?).or_default(), self.now);
            let mut next = pace.clone();
            if next.show(now) > now + AHEAD {
                return Err("the room shows ten messages in ten seconds, and a hundred of this bot's still wait".into());
            }
            *pace = next;
        }
        match a {
            Action::Ready(a) => {
                self.program_ready(a.commands);
                return Ok(());
            }
            Action::Say(a) => return self.program_says(n, a),
            Action::Ask(a) => return self.program_asks(n, a),
            Action::SaveFile(a) => return self.program_saves(n, a),
            Action::Play(a) => {
                let s = self.talks.sound.as_ref().ok_or("the bot isn't in voice")?;
                s.play(&a.pcm.0, n)?;
                return Ok(());
            }
            Action::ChatWith(a) => {
                let who = hash(&a.person)?;
                self.direct(&who)?;
                self.show_program_rooms(|_| true);
                self.done(n, |d| d.id = Some(who.hex()));
                return Ok(());
            }
            Action::Edit(a) => {
                self.own_message(&a.room, &a.message)?;
                self.edit(&hash(&a.room)?, &hash(&a.message)?, a.text)?;
            }
            Action::Delete(a) => {
                let room = self.own_message(&a.room, &a.message)?;
                self.say(&room, &What::Delete { of: vec![hash(&a.message)?] })?;
            }
            Action::React(a) => {
                let of = hash(&a.message)?;
                let (room, emoji) = (self.room_of(&hash(&a.room)?, &of)?, clean(&a.emoji, 32));
                let own = emoji.strip_prefix(':').and_then(|e| e.strip_suffix(':'));
                let own = own.is_some_and(|e| self.list(&room).is_some_and(|l| l.emoji.contains_key(e)));
                if !own && !is_emoji(&emoji) {
                    return Err("a reaction is one emoji".into());
                }
                self.say(&room, &What::React { of, emoji, on: a.on })?;
            }
            Action::Change(a) => self.program_changes(a)?,
            Action::Close(a) => {
                let of = hash(&a.question)?;
                let (room, mut ask) = self.asked(&of)?;
                let why = clean(&a.why, 60);
                ask.closed = Some(if why.is_empty() { "Closed".into() } else { why });
                ask.won = a.winner.and_then(|w| u32::try_from(w).ok()).filter(|w| (*w as usize) < ask.choices.len());
                self.ask_again(&room, &of, ask)?;
            }
            Action::Suggest(a) => {
                let Some((to, room, [command, param, text])) = self.talks.typing.remove(&a.id) else { return Ok(()) };
                let options = a.options.iter().take(20).map(|o| clean(o, 80)).collect();
                self.aside(&room, &to, Aside::Suggest { command, param, text, options });
            }
            Action::JoinVoice(a) => {
                let chat = hash(&a.room)?;
                if self.calls.rings_in(&chat) {
                    self.pick_up(&chat, true)?;
                } else {
                    self.join_voice(&chat, a.side)?;
                }
                self.show_sound();
            }
            Action::LeaveVoice(_) => self.leave_voice(),
            Action::Decline(a) => {
                let who = hash(&a.person)?;
                if !self.calls.rings_in(&who) {
                    return Err("they aren't calling".into());
                }
                self.pick_up(&who, false)?;
            }
            Action::StopPlaying(_) => {
                let over = self.talks.sound.as_ref().map(Sound::quiet).unwrap_or_default();
                over.into_iter().for_each(|n| self.done(Some(n), |_| ()));
            }
            Action::Listen(a) => {
                self.talks.listens = a.on;
                if let Some(s) = &self.talks.sound {
                    s.listen(a.on);
                }
            }
            Action::Watch(a) => {
                // Bots get H.264, which every video library reads.
                let who = hash(&a.person)?;
                if a.on && !self.places.keys().any(|r| self.shows_in(r, &who)) {
                    return Err("they aren't streaming".into());
                }
                self.watch(&who, a.on.then(Want::default))?;
                self.show_sound();
            }
            Action::Status(a) => self.set_status(a.text, None)?,
            Action::Log(a) => a.text.lines().for_each(|l| self.log_bot(l)),
        }
        self.done(n, |_| ());
        Ok(())
    }

    fn program_dir(&self) -> Res<PathBuf> {
        Ok(self.bots.program.as_ref().map(|p| p.dir.clone()).ok_or("there is no program")?)
    }

    fn program_ready(&mut self, commands: Vec<m::Command>) {
        let (good, wrong) = run::commands(commands);
        for w in wrong {
            self.log_bot(&w);
        }
        self.talks.rooms = self.places.keys().filter_map(|r| Some((*r, self.program_room(r)?))).collect();
        let first: Vec<Event> =
            self.talks.rooms.values().map(|r| Event::Room(m::RoomEvent { room: r.clone() })).collect();
        if let Some(p) = &mut self.bots.program {
            p.commands = good;
            p.is_up(&first);
        }
        for (room, who, op, what) in std::mem::take(&mut self.talks.early) {
            self.program_hears(&room, &who, &op, &what);
        }
        self.show_sound();
        self.tell_commands();
        self.report();
    }

    /// Where a message of this bot is. Nobody would take a change to someone else's.
    fn own_message(&self, chat: &str, msg: &str) -> Res<Hash> {
        let msg = hash(msg)?;
        let room = self.room_of(&hash(chat)?, &msg)?;
        let r = &self.places[&room].room;
        let op = self.store.op(r.n, &msg)?.ok_or("there is no such message")?;
        if r.person_of(&op.link.by).is_some_and(|w| w != self.me.id) {
            return Err("the bot can only change its own messages".into());
        }
        Ok(room)
    }

    /// The room behind the id of a chat, as the program knows it.
    fn room_named(&self, id: &str) -> Res<Hash> {
        Ok(self.chat_room(&hash(id)?).ok_or("the bot isn't in that room")?)
    }

    fn program_says(&mut self, n: Option<i64>, a: m::Say) -> Res {
        let (room, dir) = (self.room_named(&a.room)?, self.program_dir()?);
        let re = a.reply_to.as_deref().map(hash).transpose()?;
        let mut files = a.files.iter().map(|f| attach(&dir, f)).collect::<Res<Vec<_>>>()?;
        let mut text = crate::chat::tidy(a.text.trim_end());
        if text.is_empty() && files.is_empty() {
            return Err("there is nothing to say".into());
        }
        if text.chars().count() > warble_sync::log::TEXT {
            // All of it goes along as a file.
            let path = self.dir.join("message.txt");
            std::fs::write(&path, &text)?;
            files.push(Attach { path, name: "message.txt".into(), kind: FileKind::Other });
            text = format!("{}…", text.chars().take(600).collect::<String>());
        }
        if files.is_empty() {
            let h = self.send_message(&room, text, re, vec![], None)?;
            self.done(n, |d| d.id = Some(h.hex()));
            return Ok(());
        }
        self.try_files(files, move |me, list| {
            let r = list.and_then(|l| me.send_message(&room, text, re, l, None));
            me.done(n, |d| match r {
                Ok(h) => d.id = Some(h.hex()),
                Err(e) => d.error = Some(self::text(e)),
            });
        });
        Ok(())
    }

    // ---- questions ----

    fn program_asks(&mut self, n: Option<i64>, a: m::Ask) -> Res {
        let room = self.room_named(&a.room)?;
        let ask = Ask {
            title: clean(&a.title, 200),
            text: crate::chat::tidy(&a.text).chars().take(2000).collect(),
            choices: buttons(&a.buttons)?,
            fields: run::fields(&a.fields).map_err(|e| Fail::Said(format!("the question {e}")))?,
            only: a.to.iter().map(|p| hash(p)).collect::<Res<_>>()?,
            open: a.open,
            voice: a.voice,
            stream: a.watch.as_deref().map(hash).transpose()?,
            ..Ask::default()
        };
        if ask.title.is_empty() {
            return Err("the question has no title".into());
        }
        if ask.choices.is_empty() && ask.fields.is_empty() && !ask.voice && ask.stream.is_none() {
            return Err("the question has nothing to answer it with".into());
        }
        let files = match a.picture {
            Some(p) => vec![attach(&self.program_dir()?, &p)?],
            None => vec![],
        };
        let post = move |me: &mut Self, picture: Option<FileRef>| -> Res<Hash> {
            let ask = Ask { picture: picture.clone(), ..ask };
            let what = What::Say {
                text: String::new(),
                re: None,
                files: vec![],
                preview: None,
                ask: Some(Box::new(ask.clone())),
            };
            let h = if ask.only.is_empty() { me.say(&room, &what)? } else { me.whisper(&room, &what, &ask.only)? };
            me.sent_with(&room, &h, &picture.into_iter().collect::<Vec<_>>())?;
            me.store.set(&format!("asked {}", h.hex()), &(room, ask))?;
            Ok(h)
        };
        if files.is_empty() {
            let h = post(self, None)?;
            self.done(n, |d| d.id = Some(h.hex()));
            return Ok(());
        }
        self.try_files(files, move |me, list| {
            let r = list.and_then(|l| post(me, l.into_iter().next()));
            me.done(n, |d| match r {
                Ok(h) => d.id = Some(h.hex()),
                Err(e) => d.error = Some(self::text(e)),
            });
        });
        Ok(())
    }

    /// A question of this bot as it is now, and where.
    fn asked(&self, h: &Hash) -> Res<(Hash, Ask)> {
        Ok(self.store.get(&format!("asked {}", h.hex()))?.ok_or("the bot asked nothing like that")?)
    }

    fn ask_again(&mut self, room: &Hash, of: &Hash, ask: Ask) -> Res {
        let what = What::EditAsk { of: *of, ask: Box::new(ask.clone()) };
        if ask.only.is_empty() {
            self.say(room, &what)?;
        } else {
            self.whisper(room, &what, &ask.only)?;
        }
        Ok(self.store.set(&format!("asked {}", of.hex()), &(*room, ask))?)
    }

    fn program_changes(&mut self, a: m::Change) -> Res {
        let of = hash(&a.question)?;
        let (room, old) = self.asked(&of)?;
        let ask = Ask {
            title: clean(&a.title, 200),
            text: crate::chat::tidy(&a.text).chars().take(2000).collect(),
            choices: buttons(&a.buttons)?,
            fields: run::fields(&a.fields).map_err(|e| Fail::Said(format!("the question {e}")))?,
            open: a.open,
            voice: a.voice,
            stream: a.watch.as_deref().map(hash).transpose()?,
            ..old
        };
        self.ask_again(&room, &of, ask)
    }

    // ---- files ----

    fn program_saves(&mut self, n: Option<i64>, a: m::SaveFile) -> Res {
        let chat = hash(&a.room)?;
        let id = file_id(&a.file)?;
        let s = self.store.file(&id)?.ok_or("there is no such file")?;
        let dir = self.program_dir()?;
        let to = match &a.to {
            Some(p) => dir.join(p),
            // Whoever sent it picked the name, so only the last part of it counts.
            None => dir.join(run::DATA).join(plain_name(&s.file.name)),
        };
        self.talks.saves.entry(id).or_default().push((n, to));
        if s.here {
            self.file_for_program(&id);
            return Ok(());
        }
        self.get_file(&chat, &id)
    }

    /// A file is here, which the program may be waiting for.
    pub fn file_for_program(&mut self, id: &FileId) {
        let Some(list) = self.talks.saves.remove(id) else { return };
        let Ok(Some(s)) = self.store.file(id) else { return };
        for (n, to) in list {
            let (dir, jobs, f, turn) = (self.dir.clone(), self.jobs.clone(), s.file.clone(), self.talks.turn);
            tokio::task::spawn_blocking(move || {
                let r = crate::files::open_file_to(&dir, &f, &to);
                jobs.run(move |me| {
                    if me.talks.turn == turn {
                        if let (Some(p), Ok(to)) = (&mut me.bots.program, &r) {
                            p.saved(to);
                        }
                        me.done(n, |d| match r {
                            Ok(p) => d.path = Some(p.display().to_string()),
                            Err(e) => d.error = Some(text(e)),
                        });
                    }
                });
            });
        }
    }

    // ---- what the program hears ----

    fn program_person(&self, room: &Hash, who: &Hash) -> m::Person {
        let name = self.profile(who, Some(room)).map(|p| p.name).filter(|n| !n.is_empty());
        m::Person { id: who.hex(), name: name.unwrap_or_else(|| self.name_of(who)), bot: self.is_bot(who) }
    }

    fn program_room(&self, id: &Hash) -> Option<m::Room> {
        let p = self.places.get(id)?;
        let list = p.room.list();
        if p.kind == Kind::Own || !list.members.contains_key(&self.me.id) {
            return None;
        }
        let person = |w: &Hash| self.program_person(id, w);
        let voice = self.voice_view(id).into_iter().map(|(side, l)| m::Voice {
            side,
            people: l.iter().filter(|t| !t.watching).map(|t| person(&t.who)).collect(),
            streams: l
                .iter()
                .filter_map(|t| Some(m::Stream { person: person(&t.who), title: t.shows.as_ref()?.title.clone() }))
                .collect(),
        });
        let with = p.with(&self.me.id);
        Some(m::Room {
            id: self.chat_of(id).hex(),
            name: with.map_or_else(|| crate::people::room_name(list), |w| person(&w).name),
            direct: with.is_some(),
            people: list.members.keys().map(person).collect(),
            voice: voice.collect(),
        })
    }

    pub fn program_rooms(&mut self, room: &Hash) {
        self.show_program_rooms(|id| id == room);
    }

    /// Tells the program about the rooms where something has changed.
    pub fn show_program(&mut self, d: &Dirty) {
        if self.account.bot.is_none() || d.rooms.is_empty() && d.people.is_empty() {
            return;
        }
        let near: HashSet<Hash> = self
            .places
            .iter()
            .filter(|(id, p)| d.rooms.contains(*id) || d.people.iter().any(|w| p.room.list().members.contains_key(w)))
            .map(|(id, _)| *id)
            .collect();
        self.show_program_rooms(|id| near.contains(id));
    }

    fn show_program_rooms(&mut self, which: impl Fn(&Hash) -> bool) {
        if !self.bots.program.as_ref().is_some_and(Program::is_ready) {
            return;
        }
        let gone: Vec<Hash> = self.talks.rooms.keys().filter(|r| !self.places.contains_key(r)).copied().collect();
        for id in self.places.keys().copied().filter(|id| which(id)).chain(gone).collect::<Vec<_>>() {
            let (was, now) = (self.talks.rooms.remove(&id), self.program_room(&id));
            if let Some(now) = &now {
                self.talks.rooms.insert(id, now.clone());
            }
            match (was, now) {
                (was, Some(now)) if was.as_ref() != Some(&now) => {
                    let me = self.me.id.hex();
                    let all = was.map(|w| changes(&w, &now, &me)).unwrap_or_default();
                    self.program_hear(&Event::Room(m::RoomEvent { room: now }));
                    all.iter().for_each(|e| self.program_hear(e));
                }
                (Some(was), None) => self.program_hear(&Event::RoomGone(m::RoomGoneEvent { room: was.id })),
                _ => {}
            }
        }
        self.show_sound();
    }

    /// Keeps the bot's ears in step with the call it is in.
    fn show_sound(&mut self) {
        let Some(room) = self.calls.room() else {
            self.talks.sound = None;
            return;
        };
        let Some(p) = &self.bots.program else { return };
        let pipe = p.pipe();
        let list = self.places[&room].room.list().clone();
        let rate = list.settings.rate;
        if self.talks.sound.is_none() {
            let jobs = self.jobs.clone();
            let done = move |n| jobs.run(move |me| me.done(Some(n), |_| ()));
            self.talks.sound = Some(Sound::start(self.hub.clone(), rate, self.talks.listens, done));
        }
        let people = list.devices().map(|(d, c)| (*d, self.program_person(&room, &c.person))).collect();
        if let Some(s) = &self.talks.sound {
            s.set_pipe(pipe);
            s.set_people(people, rate);
        }
    }

    /// The bot isn't in voice any more.
    pub fn program_left(&mut self) {
        let Some(s) = self.talks.sound.take() else { return };
        for n in s.quiet() {
            self.done(Some(n), |d| d.error = Some("the bot left voice".into()));
        }
        drop(s);
        self.program_hear(&Event::VoiceEnded(m::VoiceEndedEvent {}));
    }

    pub fn program_rings(&mut self, room: &Hash, who: &Hash) {
        if self.bots.program.is_some() {
            let e = m::CallEvent { room: self.chat_of(room).hex(), by: self.program_person(room, who) };
            self.program_hear(&Event::Call(e));
        }
    }

    pub fn program_hears(&mut self, room: &Hash, who: &Hash, op: &Op, what: &What) {
        let Some(p) = &self.bots.program else { return };
        if !p.is_ready() {
            if p.broken.is_none() && self.talks.early.len() < run::WAITING {
                self.talks.early.push((*room, *who, op.clone(), what.clone()));
            }
            return;
        }
        let Some(list) = self.list(room) else { return };
        let r = &self.places[room].room;
        let member = |w: &Hash| list.members.get(w);
        // Two bots could answer each other forever, so they only hear each other if their owner wants it. What one said
        // may come when it has left already.
        if self.places[room].kind == Kind::Own || !p.toml.hears_bots && self.is_bot(who) {
            return;
        }
        // What was said before it came in isn't for it. The clock of whoever let it in may be ahead, though, and what is
        // only just written comes after that in any case.
        let age = self.age(op);
        // Something old may be dated ahead, too, if its writer's clock was.
        let just_now = (-JUST_NOW..=JUST_NOW).contains(&age);
        let before = |m: &Member| {
            r.had(&self.store, &m.joined, &op.link) || r.is_before(&self.store, &m.joined, &op.link) && !just_now
        };
        if member(&self.me.id).is_none_or(before) {
            tracing::debug!("something from before the bot came in isn't for it, {age} ms old");
            return;
        }
        if self.talks.heard.contains(&op.hash) {
            return;
        }
        self.talks.heard.push_back(op.hash);
        if self.talks.heard.len() > 500 {
            self.talks.heard.pop_front();
        }
        let commands = p.commands.clone();
        let (at, late) = (op.link.said().min(op.shows), age > LATE);
        let (here, by, id) = (self.chat_of(room).hex(), self.program_person(room, who), op.hash.hex());
        let person = |h: &Hash| member(h).map(|_| self.program_person(room, h));
        let e = match what {
            What::Say { text, re, files, ask, .. } => {
                let mentioned = self.is_at_me(room, text, re.as_ref(), ask.is_some()).unwrap_or(false);
                Event::Message(m::MessageEvent {
                    room: here,
                    id,
                    by,
                    text: ask.as_ref().map_or_else(|| text.clone(), |a| a.title.clone()),
                    reply_to: re.map(|h| h.hex()),
                    files: files.iter().map(file).collect(),
                    mentioned,
                    late,
                    at,
                })
            }
            What::Edit { of, text } => {
                Event::Edited(m::EditedEvent { room: here, id: of.hex(), by, text: text.clone() })
            }
            What::Delete { of } => {
                Event::Deleted(m::DeletedEvent { room: here, ids: of.iter().map(Hash::hex).collect() })
            }
            What::React { of, emoji, on } => {
                Event::Reaction(m::ReactionEvent { room: here, message: of.hex(), by, emoji: emoji.clone(), on: *on })
            }
            What::Command { bot, name, values: given } if *bot == self.me.id => {
                if late {
                    let line = format!("{} used /{name} while the bot was away, so nothing came of it", by.name);
                    return self.log_bot(&line);
                }
                let c = commands.iter().find(|c| c.name == *name);
                let find = |_, f: &str| given.iter().find(|(n, _)| n == f).map(|(_, g)| g.clone());
                match c
                    .ok_or_else(|| "the bot doesn't know it".to_owned())
                    .and_then(|c| values(&c.params, find, person))
                {
                    Ok(values) => Event::Command(m::CommandEvent { room: here, id, by, name: name.clone(), values }),
                    Err(e) => return self.log_bot(&format!("{} used /{name}, but {e}", by.name)),
                }
            }
            What::Answer { of, choice, values: given } => {
                let Ok((_, ask)) = self.asked(of) else { return };
                if ask.closed.is_some() || !ask.only.is_empty() && !ask.only.contains(who) {
                    return;
                }
                let given = given.clone();
                let filled = match given.is_empty() {
                    true => Ok(BTreeMap::new()),
                    false => values(&ask.fields, |i, _| given.get(i).cloned(), person),
                };
                match filled {
                    Ok(values) => Event::Answer(m::AnswerEvent {
                        room: here,
                        question: of.hex(),
                        by,
                        button: choice.map(i64::from).filter(|c| (*c as usize) < ask.choices.len()),
                        values,
                        on: choice.is_some() || !given.is_empty(),
                    }),
                    Err(e) => return self.log_bot(&format!("{} answered, but {e}", by.name)),
                }
            }
            _ => return,
        };
        self.program_hear(&e);
    }

    /// Someone types in a field that the bot has suggestions for.
    pub fn on_typing(&mut self, room: &Hash, from: &Hash, bot: &Hash, command: String, param: String, text: String) {
        let Some(who) = self.known.get(from).map(|k| k.person) else { return };
        if *bot != self.me.id || !self.bots.program.as_ref().is_some_and(Program::is_ready) {
            return;
        }
        let t = &mut self.talks;
        t.typed += 1;
        let id = t.typed;
        // Only what someone types last matters.
        t.typing.retain(|_, (d, ..)| d != from);
        t.typing.insert(id, (*from, *room, [command.clone(), param.clone(), text.clone()]));
        let e = m::TypingEvent {
            id,
            room: self.chat_of(room).hex(),
            by: self.program_person(room, &who),
            command,
            param,
            text: text.chars().take(200).collect(),
        };
        self.program_hear(&Event::Typing(e));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, kind: FieldKind, start: &str, optional: bool) -> Field {
        Field { name: name.into(), kind, start: start.into(), optional, ..Field::default() }
    }

    #[test]
    fn checks_what_was_filled_in() {
        let f = [
            field("Sides", FieldKind::Number { min: 2, max: 100 }, "6", true),
            field("Loud", FieldKind::Switch, "", false),
        ];
        let given = |loud: &'static str, sides: &'static str| {
            values(
                &f,
                move |_, n| match n {
                    "Sides" => (!sides.is_empty()).then(|| Given::Text(sides.into())),
                    _ => Some(Given::Text(loud.into())),
                },
                |_| None,
            )
        };
        let v = given("yes", "").unwrap();
        assert_eq!((&v["Sides"], &v["Loud"]), (&Value::from(6), &Value::from(true)));
        assert!(given("yes", "101").unwrap_err().contains("Sides"));
        assert!(given("", "7").unwrap_err().contains("Loud is missing"));
        let wrong = values(&f, |_, _| Some(Given::Time(1)), |_| None);
        assert!(wrong.is_err());
    }

    #[test]
    fn notices_what_changed() {
        let who = |n: &str| m::Person { id: n.into(), name: n.into(), bot: false };
        let room = |people: &[&str], voice: &[&str]| m::Room {
            id: "r".into(),
            people: people.iter().map(|n| who(n)).collect(),
            voice: vec![m::Voice { people: voice.iter().map(|n| who(n)).collect(), ..Default::default() }],
            ..Default::default()
        };
        let all = changes(&room(&["a", "b", "me"], &["a"]), &room(&["a", "c", "me"], &["c", "me"]), "me");
        let kinds: Vec<&str> = all
            .iter()
            .map(|e| match e {
                Event::Joined(_) => "joined",
                Event::Left(_) => "left",
                Event::VoiceJoined(_) => "voice joined",
                Event::VoiceLeft(_) => "voice left",
                _ => "?",
            })
            .collect();
        assert_eq!(kinds, ["joined", "left", "voice left", "voice joined"]);
    }

    #[test]
    fn measures_pictures() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 2, 0, 0, 0, 1, 0]);
        assert_eq!(picture(&png), Some((512, 256)));
        assert_eq!(picture(b"GIF89a\x10\0\x20\0"), Some((16, 32)));
        assert_eq!(picture(b"\xff\xd8\xff\xe0\0\x04ab\xff\xc0\0\x11\x08\0\x20\0\x40"), Some((64, 32)));
        assert_eq!(picture(b"hello"), None);
    }
}
