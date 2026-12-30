// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Helps to write bots for Warble.
//!
//! ```no_run
//! use warble_bot::{Bot, Param};
//!
//! fn main() {
//!     let mut bot = Bot::new();
//!     let sides = Param::number("sides", 2, 100).or(6);
//!     bot.command("roll", "Rolls a die", vec![sides], |bot, c| {
//!         let sides = c.number("sides").unwrap_or(6);
//!         bot.reply(c, format!("A die with {sides} sides rolls away"))?;
//!         Ok(())
//!     });
//!     bot.run();
//! }
//! ```
//!
//! One thing happens at a time: while a function of the bot runs, everything else waits. Whatever takes longer than a
//! moment, such as playing music, belongs in a thread of its own with a copy of the [`Warble`] it was given.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI64};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use data_encoding::BASE64;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

#[rustfmt::skip]
#[allow(clippy::empty_structs_with_brackets)]
mod messages;

pub use messages::*;

/// What a function of the bot gives back. Whatever goes wrong ends up in the bot's log.
pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Bytes, which travel as Base64.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&BASE64.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        BASE64.decode(s.as_bytes()).map(Self).map_err(serde::de::Error::custom)
    }
}

impl Param {
    fn of(name: &str, kind: &str) -> Self {
        Self { name: name.into(), kind: kind.into(), ..Self::default() }
    }

    pub fn text(name: &str) -> Self {
        Self::of(name, "text")
    }

    pub fn number(name: &str, min: i64, max: i64) -> Self {
        Self { min: Some(min), max: Some(max), ..Self::of(name, "number") }
    }

    pub fn yes_no(name: &str) -> Self {
        Self::of(name, "yes_no")
    }

    pub fn choice(name: &str, options: &[&str]) -> Self {
        Self::of(name, "choice").options(options)
    }

    pub fn person(name: &str) -> Self {
        Self::of(name, "person")
    }

    pub fn file(name: &str) -> Self {
        Self::of(name, "file")
    }

    pub fn time(name: &str) -> Self {
        Self::of(name, "time")
    }

    /// What it is if nobody changes it.
    pub fn or(self, default: impl Into<Value>) -> Self {
        Self { default: Some(default.into()), ..self }
    }

    pub fn optional(self) -> Self {
        Self { optional: true, ..self }
    }

    /// Shown in the field while it is empty.
    pub fn hint(self, hint: &str) -> Self {
        Self { hint: Some(hint.into()), ..self }
    }

    /// What to choose from, or what to suggest for a text.
    pub fn options(self, options: &[&str]) -> Self {
        Self { options: options.iter().map(|o| (*o).to_owned()).collect(), ..self }
    }
}

macro_rules! filled_in {
    ($($event:ty),*) => {$(
        /// What was filled in, by the name of the field.
        impl $event {
            pub fn text(&self, name: &str) -> &str {
                self.values.get(name).and_then(Value::as_str).unwrap_or_default()
            }

            /// A number, or a time.
            pub fn number(&self, name: &str) -> Option<i64> {
                self.values.get(name).and_then(Value::as_i64)
            }

            pub fn yes(&self, name: &str) -> bool {
                self.values.get(name).and_then(Value::as_bool).unwrap_or_default()
            }

            pub fn person(&self, name: &str) -> Option<Person> {
                self.values.get(name).and_then(|v| Person::deserialize(v).ok())
            }

            pub fn file(&self, name: &str) -> Option<File> {
                self.values.get(name).and_then(|v| File::deserialize(v).ok())
            }
        }
    )*};
}

filled_in!(CommandEvent, AnswerEvent);

/// A message, or a command.
pub trait Answerable {
    /// The room it is in, and its id.
    fn place(&self) -> (&str, &str);
}

impl Answerable for MessageEvent {
    fn place(&self) -> (&str, &str) {
        (&self.room, &self.id)
    }
}

impl Answerable for CommandEvent {
    fn place(&self) -> (&str, &str) {
        (&self.room, &self.id)
    }
}

#[derive(Serialize)]
struct Asked {
    #[serde(skip_serializing_if = "Option::is_none")]
    n: Option<i64>,
    #[serde(flatten)]
    action: Action,
}

#[derive(Default)]
struct Shared {
    n: AtomicI64,
    waits: Mutex<HashMap<i64, Sender<DoneEvent>>>,
    rooms: Mutex<BTreeMap<String, Room>>,
    hello: OnceLock<HelloEvent>,
}

fn open<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write(n: Option<i64>, action: Action) {
    let mut line = serde_json::to_vec(&Asked { n, action }).unwrap_or_default();
    line.push(b'\n');
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&line).and_then(|()| out.flush());
}

/// The way to Warble. It can be copied and used in any thread.
#[derive(Clone, Default)]
pub struct Warble(Arc<Shared>);

impl Warble {
    fn hello(&self) -> &HelloEvent {
        self.0.hello.get().expect("Warble says hello before anything else")
    }

    /// A function that waits for something may need to know this before its turn comes.
    fn learn(&self, e: &Event) {
        match e {
            Event::Hello(h) => drop(self.0.hello.set(h.clone())),
            Event::Room(r) => drop(open(&self.0.rooms).insert(r.room.id.clone(), r.room.clone())),
            Event::RoomGone(r) => drop(open(&self.0.rooms).remove(&r.room)),
            _ => {}
        }
    }

    /// The bot itself.
    pub fn me(&self) -> &Person {
        &self.hello().me
    }

    /// Whose bot it is.
    pub fn owner(&self) -> &Person {
        &self.hello().owner
    }

    /// It runs in a pretend room, for a test.
    pub fn is_test(&self) -> bool {
        self.hello().test
    }

    /// The folder for whatever the bot wants to keep.
    pub fn folder(&self) -> PathBuf {
        PathBuf::from(&self.hello().data)
    }

    /// The rooms the bot is in, and its chats with single people.
    pub fn rooms(&self) -> Vec<Room> {
        open(&self.0.rooms).values().cloned().collect()
    }

    pub fn room(&self, id: &str) -> Option<Room> {
        open(&self.0.rooms).get(id).cloned()
    }

    /// Has Warble do something, such as [`Say`] or [`Ask`], and waits until it has.
    pub fn act(&self, action: impl Into<Action>) -> Result<DoneEvent> {
        let n = self.0.n.fetch_add(1, Relaxed) + 1;
        let (tell, done) = channel();
        open(&self.0.waits).insert(n, tell);
        write(Some(n), action.into());
        let d = done.recv()?;
        match d.error {
            Some(e) => Err(e.into()),
            None => Ok(d),
        }
    }

    /// Writes a message in a room. Gives its id.
    pub fn say(&self, room: &str, text: impl Into<String>) -> Result<String> {
        self.id_of(Say { room: room.into(), text: text.into(), ..Say::default() })
    }

    /// Answers a message or a command with a message. Gives its id.
    pub fn reply(&self, to: &impl Answerable, text: impl Into<String>) -> Result<String> {
        let (room, id) = to.place();
        self.id_of(Say { room: room.into(), text: text.into(), reply_to: Some(id.into()), ..Say::default() })
    }

    /// Reacts to a message or a command.
    pub fn react(&self, to: &impl Answerable, emoji: &str) -> Result {
        let (room, message) = to.place();
        self.act(React { room: room.into(), message: message.into(), emoji: emoji.into(), on: true }).map(|_| ())
    }

    /// Posts a question. Gives its id.
    pub fn ask(&self, question: Ask) -> Result<String> {
        self.id_of(question)
    }

    fn id_of(&self, a: impl Into<Action>) -> Result<String> {
        Ok(self.act(a)?.id.unwrap_or_default())
    }

    fn place(&self, room: &str) -> PathBuf {
        self.folder().join("rooms").join(format!("{room}.json"))
    }

    /// What the bot has kept about a room, or nothing yet. No other room gets to see it.
    pub fn kept<T: DeserializeOwned + Default>(&self, room: &str) -> Result<T> {
        match std::fs::read(self.place(room)) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Keeps something about a room, in place of what was kept before.
    pub fn keep<T: Serialize>(&self, room: &str, what: &T) -> Result {
        let to = self.place(room);
        std::fs::create_dir_all(self.folder().join("rooms"))?;
        // The old file stays whole if this goes wrong halfway.
        let part = to.with_extension("part");
        std::fs::write(&part, serde_json::to_vec_pretty(what)?)?;
        Ok(std::fs::rename(part, to)?)
    }
}

type OnCommand = Box<dyn FnMut(&Warble, &CommandEvent) -> Result>;
type OnTyping = Box<dyn FnMut(&Warble, &TypingEvent) -> Result<Vec<String>>>;
type OnEvent = Box<dyn FnMut(&Warble, &Event) -> Result>;
type OnTime = Box<dyn FnMut(&Warble) -> Result>;

/// The bot. Give it commands and functions for events, then call [`Bot::run`].
#[derive(Default)]
pub struct Bot {
    commands: Vec<(Command, OnCommand)>,
    suggests: HashMap<(String, String), OnTyping>,
    events: Vec<OnEvent>,
    timers: Vec<(Instant, Duration, OnTime)>,
}

impl Bot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Calls the function when someone uses the command.
    pub fn command(
        &mut self,
        name: &str,
        about: &str,
        params: Vec<Param>,
        f: impl FnMut(&Warble, &CommandEvent) -> Result + 'static,
    ) {
        self.commands.push((Command { name: name.into(), about: about.into(), params }, Box::new(f)));
    }

    /// The function gives suggestions for a field while someone types in it.
    pub fn suggest(
        &mut self,
        command: &str,
        param: &str,
        f: impl FnMut(&Warble, &TypingEvent) -> Result<Vec<String>> + 'static,
    ) {
        self.suggests.insert((command.into(), param.into()), Box::new(f));
    }

    /// Calls the function whenever something happens.
    pub fn on(&mut self, f: impl FnMut(&Warble, &Event) -> Result + 'static) {
        self.events.push(Box::new(f));
    }

    /// Calls the function over and over, with this much time in between.
    pub fn every(&mut self, time: Duration, f: impl FnMut(&Warble) -> Result + 'static) {
        self.timers.push((Instant::now() + time, time, Box::new(f)));
    }

    /// Runs the bot until Warble stops it.
    pub fn run(mut self) {
        if std::io::stdin().is_terminal() {
            eprintln!("Warble has to start this. Turn the bot on in Warble, or try it with: warble bot test");
            std::process::exit(1);
        }
        for (c, _) in &mut self.commands {
            for p in &mut c.params {
                p.suggests |= self.suggests.contains_key(&(c.name.clone(), p.name.clone()));
            }
        }
        write(None, Ready { commands: self.commands.iter().map(|(c, _)| c.clone()).collect() }.into());
        let warble = Warble::default();
        let (tell, events) = channel();
        let w = warble.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(std::result::Result::ok) {
                match serde_json::from_str(&line) {
                    Ok(Event::Done(d)) => {
                        if let Some(t) = open(&w.0.waits).remove(&d.n) {
                            let _ = t.send(d);
                        }
                    }
                    Ok(e) => {
                        w.learn(&e);
                        drop(tell.send(e));
                    }
                    Err(e) => eprintln!("The bot doesn't understand this: {line} ({e})"),
                }
            }
        });
        let mut test = false;
        while let Some(e) = self.next(&warble, &events) {
            if let Event::Hello(h) = &e {
                test = h.test;
            }
            self.happens(&warble, &e);
            if matches!(e, Event::Stop(_)) {
                break;
            }
        }
        // A test ends well only if everything in it did.
        if test && FAILED.load(Relaxed) {
            std::process::exit(1);
        }
    }

    /// Waits for the next event. The timers go off in the meantime.
    fn next(&mut self, w: &Warble, events: &Receiver<Event>) -> Option<Event> {
        loop {
            let Some(due) = self.timers.iter().map(|t| t.0).min() else { return events.recv().ok() };
            match events.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(e) => return Some(e),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
            for (at, time, f) in self.timers.iter_mut().filter(|t| t.0 <= Instant::now()) {
                log(f(w));
                *at = Instant::now() + *time;
            }
        }
    }

    fn happens(&mut self, w: &Warble, e: &Event) {
        for f in &mut self.events {
            log(f(w, e));
        }
        match e {
            Event::Command(c) => {
                if let Some((_, f)) = self.commands.iter_mut().find(|(x, _)| x.name == c.name)
                    && !log(f(w, c))
                {
                    log(w.reply(c, "That didn't work. The bot's owner can see why in its log."));
                }
            }
            Event::Typing(t) => {
                let options = match self.suggests.get_mut(&(t.command.clone(), t.param.clone())) {
                    Some(f) => f(w, t).unwrap_or_else(|e| {
                        eprintln!("{e}");
                        vec![]
                    }),
                    None => vec![],
                };
                write(None, Suggest { id: t.id, options }.into());
            }
            _ => {}
        }
    }
}

/// Whether something went wrong since the bot started.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Writes down what went wrong.
fn log<T>(r: Result<T>) -> bool {
    r.inspect_err(|e| {
        eprintln!("{e}");
        FAILED.store(true, Relaxed);
    })
    .is_ok()
}
