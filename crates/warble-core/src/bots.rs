// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A person's bots: which there are, where they run, and which rooms they are in.
//!
//! Every bot is a peer of its own, with keys of its own. One that runs beside its owner is a second core in the same
//! app, with a folder of its own. One on another machine is the only one signed in there. The owner's devices know both
//! kinds from the same list.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use warble_crypto::hybrid::{Signature, Use};
use warble_crypto::identity::{Master, Person};
use warble_crypto::{Hash, random};
use warble_sync::cards::{BotCard, DeviceCard, DeviceGone, Signed, check_device};
use warble_sync::log::{Profile, What};
use warble_sync::members::{Act, Icon, Kind, belonging};
use warble_sync::store::{Op, Store};

use crate::account::{self, Account, Kept, Secrets};
use crate::api::{Cmd, Command, Event, Linking};
use crate::doors::Found;
use crate::node::{Node, OUT, clock, cx};
use crate::own::Mine;
use crate::people::clean;
use crate::program::{Program, Toml, read_toml};
use crate::wire::{Aside, Signal, Wire};
use crate::{Config, Core, Fail, Res};

/// Lines of a bot's log that are kept for its owner.
const LOG: usize = 300;

/// What the bots page asks for.
#[derive(Clone, Debug)]
pub enum Do {
    /// Looks at the folder again.
    List,
    New {
        name: String,
        language: String,
    },
    On {
        id: String,
        on: bool,
    },
    /// Turns one on for the first time, in these rooms.
    Start {
        id: String,
        rooms: Vec<Hash>,
    },
    Rooms {
        id: String,
        rooms: Vec<Hash>,
    },
    Name {
        id: String,
        name: String,
    },
    Remove(String),
    Restart(String),
    /// A code for another machine that is to run a bot.
    Code {
        name: String,
        rooms: Vec<Hash>,
    },
    Allow(bool),
    /// Where the folders of the bots are.
    Folder(PathBuf),
    /// Someone types a value for a command that suggests some.
    Typing {
        chat: Hash,
        bot: Hash,
        command: String,
        param: String,
        text: String,
    },
    /// This machine stops being a bot.
    Quit,
}

/// What it hears back.
#[derive(Clone, Debug, PartialEq)]
pub enum Tell {
    List(Vec<MyBot>),
    Made {
        name: String,
        folder: PathBuf,
    },
    Code {
        name: String,
        /// Such as `K7QM-4TXR-9WBN`.
        code: String,
        until: i64,
    },
    /// A machine used the code.
    Asks {
        machine: String,
    },
    /// That machine has all it needs to run the bot of this name.
    Came(String),
    /// That machine went away before it had that, so there is no bot.
    Left,
    /// This machine waits for the owner to say yes.
    Waiting,
    /// It was turned on for the first time, and that worked.
    Started(String),
    Suggest {
        bot: Hash,
        command: String,
        param: String,
        text: String,
        options: Vec<String>,
    },
    /// A line for the log of this machine's own bot.
    Log(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct MyBot {
    /// The name of its folder, or its fingerprint if it runs elsewhere.
    pub id: String,
    pub person: Option<Hash>,
    pub name: String,
    pub about: String,
    pub face: Icon,
    pub on: bool,
    /// The machine it runs on, or nothing for this one.
    pub host: String,
    pub rooms: Vec<Hash>,
    pub fresh: bool,
    pub broken: Option<String>,
    pub log: Vec<(i64, String)>,
    pub keeps: bool,
    /// The machine it runs on can't be reached, so nothing can be said about it or done with it.
    pub away: bool,
}

/// Between a person's own device and their bot on another machine.
#[derive(Clone, Serialize, Deserialize)]
pub enum Far {
    /// From the bot.
    State {
        on: bool,
        broken: Option<String>,
        keeps: bool,
        about: String,
    },
    Log(Vec<(i64, String)>),
    /// From its owner.
    On(bool),
    Name(String),
    Restart,
    Gone,
}

/// What all devices of the owner know of a bot.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    person: Person,
    card: Signed<BotCard>,
    device: Signed<DeviceCard>,
    name: String,
    /// The folder it runs from, on the owner's device that has it.
    folder: Option<(Hash, String)>,
    machine: String,
}

#[derive(Default)]
struct State {
    on: bool,
    broken: Option<String>,
    keeps: bool,
    about: String,
    log: Vec<(i64, String)>,
}

#[derive(Default)]
pub struct Bots {
    /// This core runs beside its owner's.
    pub hosted: bool,
    /// The devices of the bots that run in this app.
    beside: HashSet<Hash>,
    running: HashMap<String, Core>,
    /// Those that were told to stop and still have their database open, and what to do once it is closed.
    closing: HashMap<String, Vec<Do>>,
    states: HashMap<String, State>,
    found: Vec<(String, PathBuf, Result<Toml, String>)>,
    looked: Option<Instant>,
    answer: Option<oneshot::Sender<bool>>,
    pub program: Option<Program>,
    shown: Vec<MyBot>,
    renewed: Option<i64>,
    /// When to tell the rooms again which commands this bot knows, the last one first.
    tell: Vec<Instant>,
}

impl Bots {
    pub fn new(hosted: bool) -> Self {
        Self { hosted, ..Self::default() }
    }

    /// This is a bot in the app of its owner, and not all that runs on a machine.
    pub fn is_hosted(&self) -> bool {
        self.hosted
    }
}

/// How long a bot waits until it tells everyone again what it can do, for those who heard it from nobody.
const TELL: Duration = Duration::from_secs(600);

/// What a bot is to be called, if anyone would see something of it.
fn bot_name(s: &str) -> Res<String> {
    let name = clean(s, 32);
    if name.is_empty() { Err("a bot needs a name".into()) } else { Ok(name) }
}

fn record_name(p: &Hash) -> String {
    format!("bot/{}", p.hex())
}

/// Where the word of a bot is kept that it belongs to this person.
fn yes_name(p: &Hash) -> String {
    format!("bot yes/{}", p.hex())
}

/// Where the device of a bot is kept that was removed while it was away, so that it still hears of that, and since when.
fn gone_name(p: &Hash) -> String {
    format!("bot gone/{}", p.hex())
}

/// Set for a bot that got another name while it was away.
fn renamed(p: &Hash) -> String {
    format!("bot renamed {}", p.hex())
}

/// How the keys of the bots' databases are called here, with the bot's own folder after it.
const KEY: &str = "bot key ";

/// What the name of the place is kept under where a bot keeps its things.
fn place_name(id: &str) -> String {
    format!("bot place {id}")
}

/// How the folders begin that are only there until everything in them is deleted. No bot's own does.
const GONE: &str = ".gone-";

/// The name of a folder that goes with a bot's name.
pub fn slug(name: &str) -> String {
    let s: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "bot".into() } else { s.chars().take(40).collect() }
}

/// A time as `2027-01-31 20:00:05`.
fn utc(ms: i64) -> String {
    let (day, s) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000) / 1000);
    // The year begins in March here, so that a leap day comes last.
    let n = day + 719_468;
    let era = n.div_euclid(146_097);
    let of = n.rem_euclid(146_097);
    let year = (of - of / 1460 + of / 36_524 - of / 146_096) / 365;
    let day = of - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    let y = year + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

impl Node {
    fn records(&self) -> Vec<Record> {
        self.keeps.all("bot/").filter_map(|(_, b)| warble_crypto::unpack_open(b).ok()).collect()
    }

    fn record(&self, id: &str) -> Option<Record> {
        self.records().into_iter().find(|r| r.id(&self.me.device) == id)
    }

    fn gone_bots(&self) -> impl Iterator<Item = (DeviceCard, i64)> {
        self.keeps.all("bot gone/").filter_map(|(_, b)| warble_crypto::unpack_open(b).ok())
    }

    /// The device cards of this person's bots, or of a bot's owner, who stay in touch even without a room in common.
    pub fn bot_cards(&self) -> Vec<DeviceCard> {
        let mut out: Vec<DeviceCard> = self.records().into_iter().map(|r| r.device.what).collect();
        out.extend(self.gone_bots().filter(|(_, at)| self.now - at < 30 * 86_400_000).map(|(c, _)| c));
        if self.account.bot.is_some() {
            let all = self.store.all::<Signed<DeviceCard>>("owner ").unwrap_or_default();
            out.extend(all.into_iter().map(|(_, c)| c.what));
        }
        out
    }

    pub fn is_beside(&self, d: &Hash) -> bool {
        self.bots.beside.contains(d)
    }

    pub fn bot_command(&mut self, d: Do) -> Res {
        let starts = if let Do::On { id, on: true } | Do::Start { id, .. } = &d { Some(id.clone()) } else { None };
        let r = self.do_for_bots(d);
        if r.is_err() {
            // The app may already show what didn't work out.
            self.bots.shown.clear();
        }
        // What is wrong with its description is told in any case, for as long as it is.
        if let Some(id) = starts.filter(|id| self.bots.found.iter().any(|f| f.0 == *id && f.2.is_ok())) {
            self.bots.states.entry(id).or_default().broken = r.as_ref().err().map(ToString::to_string);
        }
        self.show_bots();
        r
    }

    fn do_for_bots(&mut self, d: Do) -> Res {
        let id = match &d {
            Do::On { id, .. } | Do::Start { id, .. } | Do::Rooms { id, .. } | Do::Name { id, .. } => Some(id),
            Do::Remove(id) | Do::Restart(id) => Some(id),
            _ => None,
        };
        if let Some(next) = id.and_then(|id| self.bots.closing.get_mut(id)) {
            next.push(d);
            return Ok(());
        }
        match d {
            Do::List => self.look_for_bots(),
            Do::New { name, language } => {
                let called = bot_name(&name)?;
                let folder = crate::program::new_bot(&self.bots_dir, &called, &language)?;
                self.look_for_bots();
                self.tell(Event::Bots(Tell::Made { name, folder }));
            }
            Do::On { id, on } => self.turn_bot(&id, on)?,
            Do::Start { id, rooms } => {
                // What it says about itself may have changed since the last look.
                self.look_for_bots();
                self.set_bot_rooms(&id, &rooms)?;
                self.turn_bot(&id, true)?;
                self.tell(Event::Bots(Tell::Started(id)));
            }
            Do::Rooms { id, rooms } => self.set_bot_rooms(&id, &rooms)?,
            Do::Name { id, name } => {
                let name = bot_name(&name)?;
                let mut r = self.made_bot(&id)?;
                r.name.clone_from(&name);
                self.keep(&record_name(&r.person.id()), Some(&r))?;
                // It gets the name with every new link until it goes by it. A link may break while the name is on its way.
                self.store.set(&renamed(&r.person.id()), &true)?;
                self.to_bot(&r, Far::Name(name));
            }
            Do::Remove(id) => self.remove_bot(&id)?,
            Do::Restart(id) => {
                if let Some(r) = self.record(&id) {
                    self.to_bot(&r, Far::Restart);
                }
            }
            Do::Code { name, rooms } => self.bot_code(bot_name(&name)?, rooms)?,
            Do::Allow(yes) => {
                if let Some(a) = self.bots.answer.take() {
                    let _ = a.send(yes);
                }
            }
            Do::Folder(p) => {
                self.bots_dir = p;
                self.look_for_bots();
            }
            Do::Typing { chat, bot, command, param, text } => {
                // What isn't sent yet is nobody else's business, so only the bot hears of it.
                if let Some(room) = self.chat_room(&chat) {
                    let its = self.known.iter().filter(|(d, k)| k.person == bot && self.relevant(&room, d));
                    for d in its.map(|(d, _)| *d).collect::<Vec<_>>() {
                        let (command, param, text) = (command.clone(), param.clone(), text.clone());
                        self.aside(&room, &d, Aside::Typing { command, param, text });
                    }
                }
            }
            Do::Quit => {
                if self.account.bot.is_some() {
                    self.signed_out()?;
                }
            }
        }
        Ok(())
    }

    // ---- bots in this app ----

    /// Reads which folders are bots.
    fn look_for_bots(&mut self) {
        self.bots.looked = Some(Instant::now());
        let mut found = vec![];
        for e in std::fs::read_dir(&self.bots_dir).into_iter().flatten().flatten() {
            let (dir, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if dir.join("bot.toml").is_file() {
                found.push((name, dir.clone(), read_toml(&dir)));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        self.bots.found = found;
    }

    /// The bot of a folder, which gets its keys the first time something is done with it.
    fn made_bot(&mut self, id: &str) -> Res<Record> {
        if let Some(r) = self.record(id) {
            return Ok(r);
        }
        let name = match self.bots.found.iter().find(|f| f.0 == id) {
            Some((_, _, Ok(t))) => clean(&t.name, 32),
            Some((_, _, Err(e))) => return Err(Fail::Said(e.clone())),
            None => return Err("there is no such bot".into()),
        };
        let (r, yes) = self.make_bot(id, if name.is_empty() { id } else { &name })?;
        self.keep(&yes_name(&r.person.id()), Some(&yes))?;
        self.keep(&record_name(&r.person.id()), Some(&r))?;
        self.dirty.peers = true;
        Ok(r)
    }

    /// What one of this person's own bots is called, which is all there is until it joins a room.
    pub fn bot_profile(&self, who: &Hash) -> Option<Profile> {
        let r = self.records().into_iter().find(|r| r.person.id() == *who)?;
        let id = r.id(&self.me.device);
        let toml = self.bots.found.iter().find(|f| f.0 == id).and_then(|f| f.2.as_ref().ok());
        Some(Profile { name: r.name, face: toml.map_or(Icon::Letter, Toml::face), nick: false })
    }

    /// A new bot that runs beside its owner, and its word that it belongs to this person. Its own folder holds everything
    /// about it.
    fn make_bot(&self, id: &str, name: &str) -> Res<(Record, Signature)> {
        let secrets = self.secrets()?;
        self.clear_bot(id)?;
        if self.store.get::<[u8; 32]>(&format!("{KEY}{id}"))?.is_none() {
            self.store.set(&place_name(id), &format!("{}-{}", slug(id), Hash(random()).short()))?;
        }
        let (dir, key) = self.bot_place(id)?;
        std::fs::create_dir_all(crate::files::folder(&dir))?;
        let store = Store::open(&dir.join("warble.db"), &key)?;
        let master = Master::new();
        let own = Secrets::of(&master, false);
        let person = master.person();
        let mut a = Account::new(person.clone(), &own.key(), master.copy().public(), clock());
        a.own = Self::start_own(&store, &a.me()?, clock())?;
        a.bot = Some(self.me.id);
        let card = BotCard { owner: self.me.id, bot: person.id(), made: clock() };
        let card = Signed::new(&secrets.key(), Use::Bot, card);
        let yes = own.key().sign(Use::Machine, &belonging(&self.me.id, &person.id()));
        store.set("bot card", &(self.me.person.clone(), card.clone()))?;
        store.set("me again", &Mine { name: name.to_owned(), face: Icon::Letter })?;
        store.set(&format!("owner {}", self.me.device.hex()), &self.me.card)?;
        store.set(&format!("at {}", self.me.device.hex()), &self.here())?;
        account::keep(&store, &Kept::lock(&own, None)?)?;
        a.save(&store)?;
        let folder = Some((self.me.device, id.to_owned()));
        let (name, machine) = (name.to_owned(), String::new());
        Ok((Record { person, card, device: a.card.clone(), name, folder, machine }, yes))
    }

    /// Deletes what a bot kept that was removed.
    fn clear_bot(&self, id: &str) -> Res {
        let dir = self.bot_dir(id)?;
        let kept = self.store.all::<[u8; 32]>(KEY)?;
        let mut kept = kept.iter().filter_map(|(n, _)| n.strip_prefix(KEY));
        // Another bot may have the same place.
        if kept.any(|k| k == id || self.bot_dir(k).is_ok_and(|d| d == dir)) || !dir.exists() {
            return Ok(());
        }
        // Its place is free at once, however long the rest takes.
        let gone = dir.with_file_name(format!("{GONE}{}", Hash(random()).short()));
        std::fs::rename(&dir, &gone)?;
        self.store.unset(&place_name(id))?;
        tokio::task::spawn_blocking(move || {
            if let Err(e) = std::fs::remove_dir_all(&gone) {
                tracing::warn!("what a removed bot kept is still there: {e}");
            }
        });
        Ok(())
    }

    /// Where a bot of this app keeps its things. The older ones only have their name for that, which others can share.
    fn bot_dir(&self, id: &str) -> Res<PathBuf> {
        let at = self.store.get::<String>(&place_name(id))?.unwrap_or_else(|| slug(id));
        Ok(self.dir.join("bots").join(at))
    }

    /// That, and the key of its database.
    fn bot_place(&self, id: &str) -> Res<(PathBuf, [u8; 32])> {
        let name = format!("{KEY}{id}");
        let key = match self.store.get(&name)? {
            Some(k) => k,
            None => {
                let k: [u8; 32] = random();
                self.store.set(&name, &k)?;
                k
            }
        };
        Ok((self.bot_dir(id)?, key))
    }

    fn turn_bot(&mut self, id: &str, on: bool) -> Res {
        let known = self.record(id);
        let far = known.as_ref().filter(|r| r.folder.as_ref().is_none_or(|f| f.0 != self.me.device));
        if far.is_some_and(|r| self.is_away(r)) {
            return Err("this bot's computer can't be reached".into());
        }
        // One that is off holds nothing.
        if !on && known.as_ref().is_some_and(|r| self.keeps.get::<Hash>("holds") == Some(r.person.id())) {
            self.keep::<Hash>("holds", None)?;
        }
        if let Some(r) = far {
            self.to_bot(r, Far::On(on));
            return Ok(());
        }
        if on {
            self.made_bot(id)?;
        }
        self.store.set(&format!("bot on {id}"), &on)?;
        if on {
            self.start_bot(id)?;
        } else {
            self.stop_bot(id);
        }
        self.bots.states.entry(id.to_owned()).or_default().on = on;
        Ok(())
    }

    fn stop_bot(&mut self, id: &str) {
        if let Some(c) = self.bots.running.remove(id) {
            c.send(Cmd::Stop);
            self.bots.closing.insert(id.to_owned(), vec![]);
        }
    }

    /// A bot beside its owner has stopped, and its database is closed.
    fn bot_closed(&mut self, id: &str) {
        self.bots.running.remove(id);
        if let Some(next) = self.bots.closing.remove(id) {
            if let Err(e) = self.clear_bot(id) {
                tracing::warn!("what a removed bot kept is still there: {e}");
            }
            for d in next {
                if let Err(e) = self.bot_command(d) {
                    self.tell(Event::Refused(e.to_string()));
                }
            }
        }
        self.show_bots();
    }

    fn start_bot(&mut self, id: &str) -> Res {
        if self.bots.running.contains_key(id) {
            return Ok(());
        }
        let r = self.record(id).ok_or("there is no such bot")?;
        let (dir, key) = self.bot_place(id)?;
        let folder = self.bots.found.iter().find(|f| f.0 == id).map(|f| f.1.clone());
        let c = Config {
            dir,
            key,
            // Its whole folder goes when it does.
            new_key: None,
            machine: self.machine.clone(),
            bots: self.bots_dir.clone(),
            outside: self.outside,
            crowd: self.crowd,
            spare: self.spare,
            port: 0,
            beside: true,
            program: folder,
            first: None,
            build: self.build.clone(),
        };
        let (core, mut events) = Core::start(c)?;
        self.bots.beside.insert(r.device.what.id());
        self.set_near();
        let (jobs, id2) = (self.jobs.clone(), id.to_owned());
        tokio::spawn(async move {
            while let Some(e) = events.recv().await {
                match e {
                    Event::Bots(Tell::Log(line)) => {
                        let id = id2.clone();
                        jobs.run(move |n| n.bot_said(&id, line));
                    }
                    Event::Stopped => break,
                    _ => {}
                }
            }
            jobs.run(move |n| n.bot_closed(&id2));
        });
        self.bots.running.insert(id.to_owned(), core);
        self.bots.states.entry(id.to_owned()).or_default().on = true;
        Ok(())
    }

    fn bot_said(&mut self, id: &str, line: String) {
        let s = self.bots.states.entry(id.to_owned()).or_default();
        s.log.push((clock(), line));
        let over = s.log.len().saturating_sub(LOG);
        s.log.drain(..over);
        self.show_bots();
    }

    pub fn start_bots(&mut self) {
        if self.account.bot.is_some() {
            return;
        }
        self.look_for_bots();
        // Warble may have been closed before all of a removed bot was deleted.
        for id in self.bots.found.iter().map(|f| f.0.clone()).collect::<Vec<_>>() {
            if let Err(e) = self.clear_bot(&id) {
                tracing::warn!("what a removed bot kept is still there: {e}");
            }
        }
        let old = std::fs::read_dir(self.dir.join("bots")).into_iter().flatten().flatten();
        let old: Vec<PathBuf> =
            old.filter(|e| e.file_name().to_string_lossy().starts_with(GONE)).map(|e| e.path()).collect();
        tokio::task::spawn_blocking(move || old.iter().for_each(|d| drop(std::fs::remove_dir_all(d))));
        for r in self.records() {
            let id = r.id(&self.me.device);
            let here = r.folder.as_ref().is_some_and(|f| f.0 == self.me.device);
            if here
                && self.store.get::<bool>(&format!("bot on {id}")).ok().flatten() == Some(true)
                && let Err(e) = self.start_bot(&id)
            {
                self.bots.states.entry(id).or_default().broken = Some(e.to_string());
            }
        }
        self.show_bots();
    }

    /// Stops all bots. What comes back is done once they have said goodbye and closed their databases.
    pub async fn stop_bots(&mut self) -> tokio::task::JoinSet<()> {
        if let Some(p) = self.bots.program.take() {
            p.stop().await;
        }
        let mut all = tokio::task::JoinSet::new();
        for (_, c) in self.bots.running.drain() {
            all.spawn_blocking(move || c.close());
        }
        all
    }

    /// Bots in this app go offline with it, so what only they have still waits for someone else.
    pub fn set_near(&mut self) {
        for p in self.places.values_mut() {
            p.room.near.clone_from(&self.bots.beside);
        }
    }

    // ---- rooms ----

    fn bot_rooms(&self, bot: &Hash) -> Vec<Hash> {
        let inside = |p: &&crate::node::Place| p.is_room() && p.room.list().members.contains_key(bot);
        self.places.iter().filter(|(_, p)| inside(p)).map(|(id, _)| *id).collect()
    }

    fn add_bot(&mut self, r: &Record, room: &Hash) -> Res {
        let kept_out = self.list(room).is_some_and(|l| l.gone.get(&r.person.id()).is_some_and(|g| g.by != self.me.id));
        if kept_out && !self.runs(room, &self.me.id) {
            return Err("an admin removed this bot, so only an admin can let it back in".into());
        }
        let yes = self.keeps.get::<Signature>(&yes_name(&r.person.id()));
        let act = Act::Bot {
            person: Box::new(r.person.clone()),
            card: Box::new(r.card.clone()),
            device: Box::new(r.device.clone()),
            yes: Box::new(yes.ok_or("this bot is from an early version, so remove it and set it up again")?),
        };
        self.act(room, act).map(|_| ())
    }

    fn set_bot_rooms(&mut self, id: &str, rooms: &[Hash]) -> Res {
        let r = self.made_bot(id)?;
        let bot = r.person.id();
        let was = self.bot_rooms(&bot);
        for room in rooms.iter().filter(|x| !was.contains(x)) {
            self.add_bot(&r, room)?;
        }
        for room in was.iter().filter(|x| !rooms.contains(x)) {
            let last = self.places[room].room.last_of(&self.me, &[bot]);
            self.act(room, Act::Remove { who: vec![bot], last, since: None })?;
        }
        Ok(())
    }

    fn remove_bot(&mut self, id: &str) -> Res {
        self.set_bot_rooms(id, &[]).or_else(|e| if self.record(id).is_none() { Ok(()) } else { Err(e) })?;
        self.stop_bot(id);
        if let Some(r) = self.record(id) {
            self.to_bot(&r, Far::Gone);
            let p = r.person.id();
            self.store.unset(&renamed(&p))?;
            if r.folder.is_none() && self.net.link(&r.device.what.id()).is_none() {
                self.keep(&gone_name(&p), Some(&(&r.device.what, self.now)))?;
            }
            if self.keeps.get::<Hash>("holds") == Some(p) {
                self.keep::<Hash>("holds", None)?;
            }
            self.keep::<Record>(&record_name(&p), None)?;
            self.keep::<Signature>(&yes_name(&p), None)?;
        }
        self.store.unset(&format!("bot on {id}"))?;
        self.store.unset(&format!("{KEY}{id}"))?;
        self.bots.states.remove(id);
        // The bot may still have its database open.
        if !self.bots.closing.contains_key(id) {
            self.clear_bot(id)?;
        }
        self.dirty.peers = true;
        Ok(())
    }

    /// Takes back a bot that no machine came to run.
    pub fn drop_bot(&mut self, bot: &Hash) -> Res {
        let id = self.records().into_iter().find(|r| r.person.id() == *bot).map(|r| r.id(&self.me.device));
        let r = id.map_or(Ok(()), |id| self.remove_bot(&id));
        self.show_bots();
        r
    }

    /// Signs a bot that another machine is to run, and adds it to its rooms.
    pub fn new_bot(
        &mut self,
        name: &str,
        machine: &str,
        person: Person,
        device: Signed<DeviceCard>,
        yes: &Signature,
        rooms: &[Hash],
    ) -> Res<Signed<BotCard>> {
        let secrets = self.secrets()?;
        let bot = person.id();
        if !check_device(&person, &device)
            || person.identity.check(Use::Machine, &belonging(&self.me.id, &bot), yes).is_err()
        {
            return Err("it doesn't check out".into());
        }
        let card = Signed::new(&secrets.key(), Use::Bot, BotCard { owner: self.me.id, bot, made: clock() });
        let machine = clean(machine, 60);
        let r = Record { person, card: card.clone(), device, name: name.to_owned(), folder: None, machine };
        self.keep(&yes_name(&bot), Some(yes))?;
        self.keep(&record_name(&bot), Some(&r))?;
        for room in rooms {
            if let Err(e) = self.add_bot(&r, room) {
                self.tell(Event::Refused(e.to_string()));
            }
        }
        self.dirty.peers = true;
        self.show_bots();
        Ok(card)
    }

    /// Another machine wants to run a bot. Its owner has to say so.
    pub fn ask_owner(&mut self, machine: String, to: oneshot::Sender<bool>) {
        self.bots.answer = Some(to);
        self.tell(Event::Bots(Tell::Asks { machine }));
    }

    // ---- bots elsewhere ----

    fn is_away(&self, r: &Record) -> bool {
        self.net.link(&r.device.what.id()).is_none()
    }

    /// Whether this is a bot that its owner turned off from afar. It only waits to be turned on again.
    pub fn is_asleep(&self) -> bool {
        self.account.bot.is_some() && self.store.get("asleep").ok().flatten() == Some(true)
    }

    fn to_bot(&self, r: &Record, f: Far) {
        self.send(&r.device.what.id(), &Wire::Bot(f));
    }

    fn to_owner(&self, f: &Far) {
        for (d, k) in &self.known {
            if Some(k.person) == self.account.bot && self.net.link(d).is_some() && !self.is_out(&k.person, d) {
                self.send(d, &Wire::Bot(f.clone()));
            }
        }
    }

    pub fn on_link_for_bots(&mut self, d: &Hash) {
        let who = self.known.get(d).map(|k| k.person).filter(|w| !self.is_out(w, d));
        if self.account.bot.is_some() && who.is_some() && who == self.account.bot {
            if let Some(p) = self.places.values().find_map(|p| p.room.members().card(d).cloned()) {
                let _ = self.store.set(&format!("owner {}", d.hex()), &p);
            }
            self.report();
            let log = self.bots.program.as_ref().map(|p| p.log.clone()).unwrap_or_default();
            self.send(d, &Wire::Bot(Far::Log(log)));
        }
        if self.account.bot.is_some() {
            self.tell_commands();
        }
        if let Some(r) = self.records().into_iter().find(|r| Some(r.person.id()) == who)
            && let Ok(Some(true)) = self.store.get(&renamed(&r.person.id()))
        {
            let p = r.person.id();
            let says = self.places.values().find_map(|x| x.room.own_profile(&p));
            if says.is_some_and(|x| clean(&x.name, 32) == r.name) {
                let _ = self.store.unset(&renamed(&p));
            } else {
                self.to_bot(&r, Far::Name(r.name.clone()));
            }
        }
        if let Some(who) = who.filter(|_| self.gone_bots().any(|(c, _)| c.id() == *d)) {
            self.send(d, &Wire::Bot(Far::Gone));
            // Without that, there would be no link to it any more, so it has to get there first.
            let jobs = self.jobs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                jobs.run(move |n| {
                    if let Err(e) = n.keep::<(DeviceCard, i64)>(&gone_name(&who), None) {
                        tracing::warn!("a bot that is gone stays on the list: {e}");
                    }
                    n.dirty.peers = true;
                });
            });
        }
    }

    /// Tells the owner how this bot is doing.
    pub fn report(&self) {
        let p = self.bots.program.as_ref();
        self.to_owner(&Far::State {
            on: !self.is_asleep(),
            broken: p.and_then(Program::trouble),
            keeps: p.is_none(),
            about: p.map(|p| p.toml.description.clone()).unwrap_or_default(),
        });
    }

    /// A line for the bot's log. Its owner can read it on the bots page.
    pub fn log_bot(&mut self, line: &str) {
        let line: String = line.trim_end().chars().take(2000).collect();
        self.write_log(&line);
        if let Some(p) = &mut self.bots.program {
            p.log.push((clock(), line.clone()));
            let over = p.log.len().saturating_sub(LOG);
            p.log.drain(..over);
        }
        self.to_owner(&Far::Log(vec![(clock(), line.clone())]));
        self.tell(Event::Bots(Tell::Log(line)));
    }

    /// The log is also a file, for `warble bot logs`. It never grows beyond two files of this size.
    fn write_log(&self, line: &str) {
        const SIZE: u64 = 1 << 20;
        let to = self.dir.join(crate::program::cli::LOG);
        if to.metadata().is_ok_and(|m| m.len() > SIZE) {
            let _ = std::fs::rename(&to, to.with_extension("old.log"));
        }
        let line = format!("{} {line}\n", utc(clock()));
        let file = std::fs::File::options().create(true).append(true).open(&to);
        if let Err(e) = file.and_then(|mut f| f.write_all(line.as_bytes())) {
            tracing::warn!("the bot's log can't be written: {e}");
        }
    }

    pub fn on_far_bot(&mut self, d: &Hash, f: Far) -> Res {
        let Some(who) = self.known.get(d).map(|k| k.person) else { return Ok(()) };
        if self.account.bot == Some(who) {
            match f {
                Far::On(on) => {
                    self.store.set("asleep", &!on)?;
                    if on {
                        self.start_program();
                    } else {
                        self.leave_voice();
                        if let Some(p) = self.bots.program.take() {
                            tokio::spawn(p.stop());
                        }
                    }
                    self.beat_soon();
                    self.to_owner(&Far::State {
                        on,
                        broken: None,
                        keeps: self.bots.program.is_none(),
                        about: String::new(),
                    });
                }
                Far::Name(n) => self.set_mine(Some(clean(&n, 32)), crate::api::Pick::Same)?,
                Far::Restart => self.restart_program(),
                Far::Gone => self.signed_out()?,
                _ => {}
            }
            return Ok(());
        }
        let Some(r) = self.records().into_iter().find(|r| r.person.id() == who) else { return Ok(()) };
        let s = self.bots.states.entry(r.id(&self.me.device)).or_default();
        match f {
            Far::State { on, broken, keeps, about } => {
                (s.on, s.broken, s.keeps) = (on, broken, keeps);
                if !about.is_empty() {
                    s.about = about;
                }
            }
            // The one beside its owner has told already.
            Far::Log(l) if r.folder.as_ref().is_none_or(|f| f.0 != self.me.device) => {
                s.log.extend(l);
                s.log.sort_by_key(|l| l.0);
                s.log.dedup();
                let over = s.log.len().saturating_sub(LOG);
                s.log.drain(..over);
            }
            _ => {}
        }
        self.show_bots();
        Ok(())
    }

    // ---- the list ----

    fn show_bots(&mut self) {
        if self.account.bot.is_some() {
            return;
        }
        let mut out = vec![];
        let records = self.records();
        for (id, _, toml) in &self.bots.found {
            let r = records.iter().find(|r| r.id(&self.me.device) == *id);
            let s = self.bots.states.get(id);
            out.push(MyBot {
                id: id.clone(),
                person: r.map(|r| r.person.id()),
                name: r.map_or_else(|| toml.as_ref().map_or(id.clone(), |t| t.name.clone()), |r| r.name.clone()),
                about: toml.as_ref().map(|t| t.description.clone()).unwrap_or_default(),
                face: toml.as_ref().map_or(Icon::Letter, Toml::face),
                on: self.bots.running.contains_key(id),
                host: String::new(),
                rooms: r.map(|r| self.bot_rooms(&r.person.id())).unwrap_or_default(),
                fresh: r.is_none() || self.store.get::<bool>(&format!("bot on {id}")).ok().flatten().is_none(),
                broken: toml.as_ref().err().cloned().or_else(|| s.and_then(|s| s.broken.clone())),
                log: s.map(|s| s.log.clone()).unwrap_or_default(),
                keeps: false,
                away: false,
            });
        }
        for r in &records {
            let id = r.id(&self.me.device);
            if out.iter().any(|b| b.id == id) {
                continue;
            }
            let p = r.person.id();
            let s = self.bots.states.get(&id);
            let gone = r.folder.as_ref().is_some_and(|f| f.0 == self.me.device);
            let host = r.folder.as_ref().and_then(|f| self.device_name(&f.0)).unwrap_or_else(|| r.machine.clone());
            out.push(MyBot {
                id,
                person: Some(p),
                name: r.name.clone(),
                about: s.map(|s| s.about.clone()).unwrap_or_default(),
                face: self.profile(&p, None).map_or(Icon::Letter, |p| p.face),
                on: s.is_none_or(|s| s.on) && self.is_online(&p),
                host: if gone { String::new() } else { host },
                rooms: self.bot_rooms(&p),
                fresh: false,
                broken: if gone { Some("its folder is gone".into()) } else { s.and_then(|s| s.broken.clone()) },
                log: s.map(|s| s.log.clone()).unwrap_or_default(),
                keeps: s.is_some_and(|s| s.keeps),
                away: !gone && self.is_away(r),
            });
        }
        if out != self.bots.shown {
            self.bots.shown.clone_from(&out);
            self.tell(Event::Bots(Tell::List(out)));
        }
    }

    fn device_name(&self, d: &Hash) -> Option<String> {
        self.machine_of(d).map(|m| clean(&m.0, 60)).filter(|n| !n.is_empty())
    }

    pub fn bots_tick(&mut self) -> Res {
        if self.account.bot.is_some() {
            if self.bots.tell.last().is_some_and(|t| *t <= Instant::now()) {
                self.bots.tell.pop();
                if self.bots.tell.is_empty() {
                    self.bots.tell.push(Instant::now() + TELL);
                }
                self.say_commands();
            }
            self.renew_keys()?;
            return self.program_tick();
        }
        if self.bots.looked.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.look_for_bots();
            self.show_bots();
        }
        Ok(())
    }

    /// A bot on a machine of its own is always there, so it renews the keys of its rooms once a week.
    fn renew_keys(&mut self) -> Res {
        const WEEK: i64 = 7 * 86_400_000;
        if self.bots.hosted {
            return Ok(());
        }
        let last = match self.bots.renewed {
            Some(t) => t,
            None => self.store.get("renewed")?.unwrap_or(0),
        };
        self.bots.renewed = Some(last);
        if last == 0 {
            self.bots.renewed = Some(clock());
            return Ok(self.store.set("renewed", &clock())?);
        }
        if clock() - last > WEEK {
            self.bots.renewed = Some(clock());
            self.store.set("renewed", &clock())?;
            let cx = cx!(self);
            for p in self.places.values_mut() {
                p.room.renew(cx).unwrap_or_else(|e| tracing::warn!("a room keeps its old keys for now: {e}"));
            }
        }
        Ok(())
    }

    // ---- what a bot hears ----

    pub fn after_list_for_bots(&mut self, room: &Hash) -> Res {
        self.follow_bots(room)?;
        self.set_near();
        if self.account.bot.is_some() {
            self.tell_commands();
            self.program_rooms(room);
            // Nobody else is left to talk to where the bot was taken out.
            if self.list(room).is_some_and(|l| l.kind == Some(Kind::Room) && !l.members.contains_key(&self.me.id)) {
                self.drop_place(room)?;
            }
        } else {
            self.show_bots();
        }
        Ok(())
    }

    /// A bot goes on with a new key after an old copy of its files was put back. Its owner knows it by that one from then on.
    fn follow_bots(&mut self, room: &Hash) -> Res {
        let Some(list) = self.list(room) else { return Ok(()) };
        for mut r in self.records() {
            let Some(m) = list.members.get(&r.person.id()) else { continue };
            let newer = m.devices.iter().find(|(d, c)| **d != r.device.what.id() && c.made > r.device.what.made);
            let card = newer.and_then(|(d, _)| self.places[room].room.members().card(d).cloned());
            if let Some(card) = card {
                if self.bots.beside.remove(&r.device.what.id()) {
                    self.bots.beside.insert(card.what.id());
                }
                r.device = card;
                self.keep(&record_name(&r.person.id()), Some(&r))?;
                self.dirty.peers = true;
            }
        }
        Ok(())
    }

    /// Something was said or done in a room, for the program behind this bot.
    pub fn for_program(&mut self, room: &Hash, who: &Hash, op: &Op, what: &What) {
        if self.account.bot.is_some() && *who != self.me.id {
            self.program_hears(room, who, op, what);
        }
    }

    /// Tells every room which commands this bot knows. Whoever has just come doesn't always have the room's keys yet, and
    /// what is said live is never said again by others, so it tells them a few times.
    pub fn tell_commands(&mut self) {
        self.bots.tell = [20, 5, 1].map(|s| Instant::now() + Duration::from_secs(s)).to_vec();
        self.say_commands();
    }

    fn say_commands(&mut self) {
        let Some(p) = &self.bots.program else { return };
        let s = Signal::Commands { about: p.toml.description.clone(), list: p.commands.clone() };
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            if self.places[&id].kind != Kind::Own {
                self.signal(&id, &s, true);
            }
        }
    }

    /// Whether this is a bot, also when it isn't in a room any more.
    pub fn is_bot(&self, who: &Hash) -> bool {
        self.places.values().any(|p| p.room.members().bot_of(who).is_some())
    }

    pub fn on_commands(&mut self, who: &Hash, about: String, list: Vec<Command>) -> Res {
        if self.is_bot(who) && list.len() <= 200 {
            self.store.set(&format!("commands {}", who.hex()), &list)?;
            self.store.set(&format!("about {}", who.hex()), &clean(&about, 200))?;
            self.dirty.people.insert(*who);
        }
        Ok(())
    }

    /// Turns this PC into a bot. The person stays signed in until the code has worked, so that a wrong one costs nothing.
    pub fn become_bot(&mut self, code: String) -> Res {
        if !warble_crypto::codes::LinkSecret::is_code(&code) {
            self.tell(Event::Linking(Linking::Wrong));
            return Ok(());
        }
        // The code would be gone together with this device, or nobody could come back without it.
        if self.kept.safe() == crate::api::Safe::Unsaved || self.own_devices() < 2 && !self.is_code_saved() {
            return Err("save the recovery code first".into());
        }
        // By the time that someone has said yes on the other computer, the lock is closed again.
        let card = self.goodbye(&self.me.device)?;
        self.stop_turning();
        let found = crate::doors::run_bot(self.machine.clone(), self.outside, code, self.out.clone());
        let jobs = self.jobs.clone();
        let task = tokio::spawn(async move {
            let found = found.await;
            jobs.run(|n| n.turn_into(found, card));
        });
        self.turning = Some(task.abort_handle());
        Ok(())
    }

    /// Nobody wants this PC to become a bot any more, or another code is tried.
    pub fn stop_turning(&mut self) {
        if let Some(t) = self.turning.take() {
            t.abort();
        }
    }

    /// The code worked, so the person signs out here. The bot starts once those who are around know it, so that nobody
    /// seems to be here who isn't.
    fn turn_into(&mut self, found: Res<Found>, card: Signed<DeviceGone>) {
        if self.turning.take().is_none() || self.end.is_some() {
            return;
        }
        let done = found.and_then(|f| {
            self.store.set(TURNS, &f)?;
            self.turns = true;
            self.take_out(&self.me.device.clone(), card)
        });
        match done {
            Ok(()) => self.again_soon(),
            // This person's own list decides, and there is no way back from there. Their other devices tell the rest.
            Err(e) if self.has_left() => {
                tracing::warn!("a room doesn't know yet that this device is gone: {e}");
                self.again_soon();
            }
            Err(e) => {
                tracing::debug!("this device doesn't become a bot: {e}");
                self.turns = false;
                self.store.unset(TURNS).unwrap_or_else(|e| tracing::warn!("what came of the code stays: {e}"));
                self.tell(Event::Linking(Linking::Failed));
            }
        }
    }

    /// Goes on with becoming a bot if something came between, such as a power cut. If that was before this device left its
    /// person's list, everything stays as it was.
    pub fn turn_after_all(&mut self) -> Res {
        match self.store.get::<Found>(TURNS) {
            Ok(None) => Ok(()),
            Ok(Some(_)) if self.has_left() => {
                self.turns = true;
                self.signed_out()
            }
            _ => Ok(self.store.unset(TURNS)?),
        }
    }
}

impl Record {
    fn id(&self, here: &Hash) -> String {
        match &self.folder {
            Some((d, f)) if d == here => f.clone(),
            _ => self.person.id().hex(),
        }
    }
}

/// What this device needs to become a bot, from when the code worked until it is one.
pub const TURNS: &str = "turns into";

/// Makes this device the bot that it was to become, once nothing of the person is left here.
pub fn turn(store: &Store) -> Res<bool> {
    let Some(f) = store.get::<Found>(TURNS)? else { return Ok(false) };
    store.together(|| {
        store.clear(OUT)?;
        f.settle(store)
    })?;
    Ok(true)
}

/// The folder for bots when nobody has picked another one.
pub fn usual_folder(home: &Path) -> PathBuf {
    home.join("Warble").join("bots")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(utc(0), "1970-01-01 00:00:00");
        assert_eq!(utc(1_709_209_805_123), "2024-02-29 12:30:05");
        assert_eq!(utc(1_798_761_599_000), "2026-12-31 23:59:59");
    }

    #[test]
    fn a_bot_needs_a_name() {
        assert_eq!(bot_name(" Dice ").unwrap(), "Dice");
        for empty in ["", "  ", "\u{3164}", "\u{200b}\u{200d}"] {
            assert!(bot_name(empty).is_err(), "{empty:?}");
        }
    }

    #[test]
    fn folder_names() {
        assert_eq!(slug("DJ  Bob!"), "dj-bob");
        assert_eq!(slug("../.."), "bot");
        assert_eq!(slug("Würfel"), "würfel");
    }
}
