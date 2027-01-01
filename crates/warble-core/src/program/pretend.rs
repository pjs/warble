// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A pretend room, where a bot can be tried without a network and without bothering anyone.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::timeout;
use warble_crypto::Hash;
use warble_sync::log::{Field, FieldKind, FileRef, Given};

use super::messages as m;
use super::messages::{Action, Event};
use super::run::{self, Asked, News, Program};
use super::{attach, changes, file, file_id, values};
use crate::api::Command;
use crate::node::clock;

/// A bot in Rust is compiled first.
const START: Duration = Duration::from_secs(300);
/// How long a command may take to be answered.
const ANSWER: Duration = Duration::from_secs(15);
/// Nothing more is coming if it is quiet for this long.
const QUIET: Duration = Duration::from_millis(400);

struct Question {
    id: String,
    room: String,
    title: String,
    buttons: Vec<String>,
    fields: Vec<Field>,
    /// What each person answered so far.
    answers: BTreeMap<String, (Option<i64>, BTreeMap<String, serde_json::Value>)>,
    closed: bool,
}

struct Pretend {
    program: Program,
    news: UnboundedReceiver<News>,
    /// The room, and then the chats with single people.
    rooms: Vec<m::Room>,
    me: m::Person,
    commands: Vec<Command>,
    said: HashMap<String, (String, String)>,
    last: Option<(String, String)>,
    asked: Vec<Question>,
    files: HashMap<String, PathBuf>,
    count: i64,
    /// Something went wrong.
    bad: bool,
    over: bool,
}

fn person(name: &str, bot: bool) -> m::Person {
    m::Person { id: Hash::of("pretend person", &[name.to_lowercase().as_bytes()]).hex(), name: name.into(), bot }
}

/// Runs the bot in this folder and does one thing after another. Gives whether all of it went well.
pub async fn test(dir: &Path, steps: impl Iterator<Item = String>) -> bool {
    let data = std::env::temp_dir().join(format!("warble-test-{}", std::process::id()));
    let (tell, news) = unbounded_channel();
    let program = Program::start(dir, &data, Arc::new(move |n| drop(tell.send(n))));
    if let Some(why) = &program.broken {
        println!("{why}");
        return false;
    }
    let me = person(&program.toml.name, true);
    let (alice, bob) = (person("Alice", false), person("Bob", false));
    let room = m::Room {
        id: Hash::of("pretend room", &[]).hex(),
        name: "Pretend room".into(),
        people: vec![alice.clone(), bob, me.clone()],
        voice: vec![m::Voice::default()],
        ..Default::default()
    };
    let mut p = Pretend {
        program,
        news,
        rooms: vec![room],
        me: me.clone(),
        commands: vec![],
        said: HashMap::new(),
        last: None,
        asked: vec![],
        files: HashMap::new(),
        count: 0,
        bad: false,
        over: false,
    };
    let data_name = data.display().to_string();
    p.program.greet(&Event::Hello(m::HelloEvent {
        version: m::VERSION,
        me,
        owner: alice,
        data: data_name,
        test: true,
    }));
    p.wait(START, |p| p.program.is_ready()).await;
    if !p.program.is_ready() {
        if !p.over {
            println!("The bot never said that it is ready. The last line of its program has to run the bot.");
        }
        p.bad = true;
    }
    p.settle(Duration::ZERO).await;
    for s in steps {
        if p.over || p.bad && !p.program.is_ready() {
            break;
        }
        if let Err(e) = p.step(s.trim()).await {
            println!("  {e}");
            p.bad = true;
        }
    }
    // The bot tells by how it ends whether something went wrong in one of its functions.
    let ok = p.program.stop().await && !p.bad;
    let _ = std::fs::remove_dir_all(data);
    ok
}

impl Pretend {
    /// Takes what the program says until something is true.
    async fn wait(&mut self, most: Duration, done: impl Fn(&Self) -> bool) {
        let until = tokio::time::Instant::now() + most;
        while !done(self) && !self.over {
            match tokio::time::timeout_at(until, self.news.recv()).await {
                Ok(Some(n)) => self.hear(n),
                _ => break,
            }
        }
    }

    /// Takes what the program says until it is quiet. The first thing may take a while.
    async fn settle(&mut self, first: Duration) {
        let mut most = first.max(QUIET);
        while !self.over
            && let Ok(Some(n)) = timeout(most, self.news.recv()).await
        {
            // The log can come long before an answer does.
            if !matches!(n, News::Line(_)) {
                most = QUIET;
            }
            self.hear(n);
        }
    }

    fn next_id(&mut self) -> String {
        self.count += 1;
        Hash::of("pretend message", &[&self.count.to_le_bytes()]).hex()
    }

    // ---- what people do ----

    async fn step(&mut self, s: &str) -> Result<(), String> {
        if s.is_empty() || s.starts_with('#') {
            return Ok(());
        }
        let named = s.split_once(": ").filter(|(n, _)| {
            n.chars().next().is_some_and(char::is_uppercase) && n.chars().all(|c| c.is_alphanumeric() || c == '-')
        });
        let (name, s) = named.map_or(("Alice", s), |(n, rest)| (n, rest.trim()));
        println!("{name}: {s}");
        let who = self.come(name);
        let mut most = Duration::ZERO;
        if let Some(s) = s.strip_prefix('/') {
            self.command(&who, s)?;
            most = ANSWER;
        } else if let Some(s) = s.strip_prefix('!') {
            let (what, rest) = s.split_once(' ').unwrap_or((s, ""));
            self.other(&who, what, rest.trim()).await?;
        } else {
            self.write(&who, s, 0);
        }
        self.settle(most).await;
        Ok(())
    }

    /// Someone in the room, who comes in if they aren't there yet.
    fn come(&mut self, name: &str) -> m::Person {
        let who = self.rooms[0].people.iter().find(|p| p.name.eq_ignore_ascii_case(name)).cloned();
        who.unwrap_or_else(|| {
            let p = person(name, false);
            self.change(0, |r| r.people.push(p.clone()));
            p
        })
    }

    /// Changes a room and tells the program.
    fn change(&mut self, n: usize, f: impl FnOnce(&mut m::Room)) {
        let was = self.rooms[n].clone();
        f(&mut self.rooms[n]);
        let now = self.rooms[n].clone();
        if was != now {
            self.program.hear(&Event::Room(m::RoomEvent { room: now.clone() }));
            changes(&was, &now, &self.me.id).iter().for_each(|e| self.program.hear(e));
        }
    }

    fn write(&mut self, who: &m::Person, text: &str, room: usize) {
        let id = self.next_id();
        self.said.insert(id.clone(), (who.name.clone(), text.into()));
        let r = &self.rooms[room];
        self.program.hear(&Event::Message(m::MessageEvent {
            room: r.id.clone(),
            id,
            by: who.clone(),
            text: text.into(),
            mentioned: r.direct || !crate::marks::named(text, std::slice::from_ref(&self.me.name)).is_empty(),
            at: clock(),
            ..Default::default()
        }));
    }

    fn command(&mut self, who: &m::Person, s: &str) -> Result<(), String> {
        let is = |c: &Command| s.strip_prefix(&*c.name).is_some_and(|r| r.is_empty() || r.starts_with(' '));
        let c = self.commands.iter().filter(|c| is(c)).max_by_key(|c| c.name.len()).cloned();
        let c = c.ok_or_else(|| {
            let all: Vec<String> = self.commands.iter().map(|c| format!("/{}", c.name)).collect();
            format!(
                "The bot has no such command. It has {}.",
                if all.is_empty() { "none".into() } else { all.join(", ") }
            )
        })?;
        let values = self.fill(&c.params, s[c.name.len()..].trim())?;
        let id = self.next_id();
        self.said.insert(id.clone(), (who.name.clone(), format!("/{s}")));
        let room = self.rooms[0].id.clone();
        self.program.hear(&Event::Command(m::CommandEvent { room, id, by: who.clone(), name: c.name, values }));
        Ok(())
    }

    /// Reads `Song=Harbor Lights, Volume=40`, or a single value for the first field.
    fn fill(
        &mut self,
        fields: &[Field],
        s: &str,
    ) -> Result<std::collections::BTreeMap<String, serde_json::Value>, String> {
        let mut starts: Vec<(usize, usize)> = vec![];
        for (i, f) in fields.iter().enumerate() {
            let at = s.match_indices(&format!("{}=", f.name)).map(|m| m.0).find(|at| {
                let before = s[..*at].trim_end();
                before.is_empty() || before.ends_with(',')
            });
            starts.extend(at.map(|at| (at, i)));
        }
        starts.sort_unstable();
        let mut given: HashMap<usize, Given> = HashMap::new();
        if starts.first().is_none_or(|f| f.0 > 0) {
            if !s.is_empty() {
                let f = fields.first().ok_or("There is nothing to fill in.")?;
                given.insert(0, self.given(f, s)?);
            }
        } else {
            for (n, (at, i)) in starts.iter().enumerate() {
                let end = starts.get(n + 1).map_or(s.len(), |x| x.0);
                let v = &s[at + fields[*i].name.len() + 1..end];
                let v = if end < s.len() { v.trim_end().trim_end_matches(',') } else { v };
                given.insert(*i, self.given(&fields[*i], v.trim())?);
            }
        }
        let people = self.rooms[0].people.clone();
        let find = |h: &Hash| people.iter().find(|p| p.id == h.hex()).cloned();
        values(fields, |i, _| given.get(&i).cloned(), find).map_err(|e| format!("Warble doesn't send this: {e}."))
    }

    fn given(&mut self, f: &Field, s: &str) -> Result<Given, String> {
        Ok(match f.kind {
            FieldKind::Person => {
                let p = self.come(s.trim_start_matches('@'));
                Given::Person(crate::own::hash(&p.id).unwrap_or_default())
            }
            FieldKind::File => {
                let a = attach(&std::env::current_dir().unwrap_or_default(), s).map_err(super::text)?;
                let size = a.path.metadata().map_or(0, |m| m.len());
                let mut id = [0; 32];
                id.copy_from_slice(&Hash::of("pretend file", &[a.path.as_os_str().as_encoded_bytes()]).0[..32]);
                let f = FileRef { id, key: [0; 32], size, name: a.name, kind: a.kind };
                self.files.insert(file(&f).id, a.path);
                Given::File(f)
            }
            FieldKind::When => Given::Time(when(s).ok_or("A time looks like 2027-01-31 20:00, in UTC, or +10m.")?),
            _ => Given::Text(s.into()),
        })
    }

    async fn other(&mut self, who: &m::Person, what: &str, rest: &str) -> Result<(), String> {
        const NONE: &str = "The bot hasn't asked anything yet.";
        match what {
            "press" => {
                let q = self.asked.last().ok_or(NONE)?;
                if q.closed {
                    return Err("The question is closed.".into());
                }
                let n = q.buttons.iter().position(|b| b.eq_ignore_ascii_case(rest));
                let n = n.ok_or_else(|| format!("The question has only these buttons: {}.", q.buttons.join(", ")))?;
                self.answer(who, Some(n as i64), Default::default());
            }
            "fill" => {
                let fields = self.asked.last().ok_or(NONE)?.fields.clone();
                let values = self.fill(&fields, rest)?;
                self.answer(who, None, values);
            }
            "react" => {
                let (room, message) = self.last.clone().ok_or("The bot hasn't said anything yet.")?;
                let by = who.clone();
                self.program.hear(&Event::Reaction(m::ReactionEvent {
                    room,
                    message,
                    by,
                    emoji: rest.into(),
                    on: true,
                }));
            }
            "type" => {
                let s = rest.trim_start_matches('/');
                let c = self.commands.iter().filter(|c| s.starts_with(&c.name)).max_by_key(|c| c.name.len());
                let c = c.ok_or("The bot has no such command.")?;
                let (param, text) = s[c.name.len()..].trim().split_once('=').ok_or("It takes a field: Song=har")?;
                if !c.params.iter().any(|p| p.name == param && p.suggests) {
                    return Err(format!("{param} has no suggestions."));
                }
                self.count += 1;
                self.program.hear(&Event::Typing(m::TypingEvent {
                    id: self.count,
                    room: self.rooms[0].id.clone(),
                    by: who.clone(),
                    command: c.name.clone(),
                    param: param.into(),
                    text: text.into(),
                }));
            }
            "dm" => {
                let n = self.chat_with(who);
                self.write(who, rest, n);
            }
            "join" => self.change(0, |r| {
                if !r.voice[0].people.contains(who) {
                    r.voice[0].people.push(who.clone());
                }
            }),
            "leave" => self.change(0, |r| r.voice[0].people.retain(|p| p != who)),
            "wait" => {
                let s: f64 = rest.parse().map_err(|_| "Say for how many seconds, such as !wait 5.")?;
                self.wait(Duration::from_secs_f64(s.clamp(0.0, 3600.0)), |_| false).await;
            }
            _ => return Err(format!("!{what} is nothing that can be done here. AGENTS.md has a list.")),
        }
        Ok(())
    }

    fn answer(&mut self, who: &m::Person, button: Option<i64>, values: BTreeMap<String, serde_json::Value>) {
        let Some(q) = self.asked.last_mut() else { return };
        // The buttons and the fields are answered one after the other.
        let a = q.answers.entry(who.id.clone()).or_default();
        if button.is_some() || q.fields.is_empty() {
            a.0 = button;
        } else {
            a.1 = values;
        }
        let (button, values) = a.clone();
        let on = button.is_some() || !values.is_empty();
        let e = m::AnswerEvent { room: q.room.clone(), question: q.id.clone(), by: who.clone(), button, values, on };
        self.program.hear(&Event::Answer(e));
    }

    fn chat_with(&mut self, who: &m::Person) -> usize {
        if let Some(n) = self.rooms.iter().position(|r| r.id == who.id) {
            return n;
        }
        let room = m::Room {
            id: who.id.clone(),
            name: who.name.clone(),
            direct: true,
            people: vec![who.clone(), self.me.clone()],
            voice: vec![m::Voice::default()],
        };
        self.rooms.push(room.clone());
        self.program.hear(&Event::Room(m::RoomEvent { room }));
        self.rooms.len() - 1
    }

    // ---- what the bot does ----

    fn hear(&mut self, n: News) {
        match n {
            News::Line(s) => println!("  log: {s}"),
            News::Unread(n, why) => {
                self.bad = true;
                if let Some(n) = n {
                    self.program.hear(&Event::Done(m::DoneEvent { n, error: Some(why), ..Default::default() }));
                }
            }
            News::Ended(how) => {
                println!("  {how}");
                (self.bad, self.over) = (true, true);
            }
            News::Did(a) => {
                let Asked { n, action } = *a;
                let mut d = m::DoneEvent { n: n.unwrap_or_default(), ..Default::default() };
                if let Err(e) = self.does(action, &mut d) {
                    println!("  That didn't work: {e}");
                    self.bad = true;
                    d.error = Some(e);
                }
                if n.is_some() {
                    self.program.hear(&Event::Done(d));
                }
            }
        }
    }

    fn room(&self, id: &str) -> Result<usize, String> {
        self.rooms.iter().position(|r| r.id == id).ok_or_else(|| "the bot isn't in that room".into())
    }

    fn quote(&self, id: &str) -> Result<String, String> {
        let (who, text) = self.said.get(id).ok_or("there is no such message")?;
        let short: String = text.chars().take(40).collect();
        Ok(format!("{who}'s “{short}{}”", if short.len() < text.len() { "…" } else { "" }))
    }

    fn mine(&self, id: &str) -> Result<(), String> {
        match self.said.get(id) {
            Some((who, _)) if *who == self.me.name => Ok(()),
            Some(_) => Err("the bot can only change its own messages".into()),
            None => Err("there is no such message".into()),
        }
    }

    fn does(&mut self, a: Action, d: &mut m::DoneEvent) -> Result<(), String> {
        let name = self.me.name.clone();
        match a {
            Action::Ready(a) => {
                let (good, wrong) = run::commands(a.commands);
                for w in &wrong {
                    println!("  {w}");
                    self.bad = true;
                }
                if !good.is_empty() {
                    let all: Vec<String> = good.iter().map(|c| format!("/{}", c.name)).collect();
                    println!("{name} is ready, with {}", all.join(", "));
                } else {
                    println!("{name} is ready");
                }
                self.commands = good;
                let room = self.rooms[0].clone();
                self.program.is_up(&[Event::Room(m::RoomEvent { room })]);
            }
            Action::Say(a) => {
                let room = self.room(&a.room)?;
                if a.text.trim().is_empty() && a.files.is_empty() {
                    return Err("there is nothing to say".into());
                }
                let mut files = vec![];
                for f in &a.files {
                    files.push(attach(&self.program.dir, f).map_err(super::text)?.name);
                }
                let mut how = vec![];
                if let Some(re) = &a.reply_to {
                    how.push(format!("to {}", self.quote(re)?));
                }
                if self.rooms[room].direct {
                    how.push(format!("only to {}", self.rooms[room].name));
                }
                if !files.is_empty() {
                    how.push(format!("with {}", files.join(", ")));
                }
                let how = if how.is_empty() { String::new() } else { format!(" ({})", how.join(", ")) };
                println!("{name}{how}: {}", a.text.replace('\n', "\n    "));
                let id = self.next_id();
                self.said.insert(id.clone(), (name, a.text));
                self.last = Some((a.room, id.clone()));
                d.id = Some(id);
            }
            Action::Edit(a) => {
                self.mine(&a.message)?;
                println!("{name} changes {} to: {}", self.quote(&a.message)?, a.text);
                self.said.insert(a.message, (name, a.text));
            }
            Action::Delete(a) => {
                self.mine(&a.message)?;
                println!("{name} deletes {}", self.quote(&a.message)?);
                self.said.remove(&a.message);
            }
            Action::React(a) => {
                let q = self.quote(&a.message)?;
                if a.emoji.trim().is_empty() {
                    return Err("the reaction has no emoji".into());
                }
                println!(
                    "{name} {} {q}",
                    if a.on { format!("reacts with {} to", a.emoji) } else { "takes a reaction back from".into() }
                );
            }
            Action::Ask(a) => {
                let room = self.room(&a.room)?;
                let fields = run::fields(&a.fields).map_err(|e| format!("the question {e}"))?;
                if a.title.trim().is_empty() {
                    return Err("the question has no title".into());
                }
                super::buttons(&a.buttons).map_err(super::text)?;
                if let Some(p) = &a.picture {
                    attach(&self.program.dir, p).map_err(super::text)?;
                }
                let to: Vec<String> =
                    self.rooms[room].people.iter().filter(|p| a.to.contains(&p.id)).map(|p| p.name.clone()).collect();
                let only = if to.is_empty() { String::new() } else { format!(" (only to {})", to.join(", ")) };
                println!("{name} asks{only}: {}", a.title);
                show(&a.text, &a.buttons, &fields);
                let id = self.next_id();
                self.said.insert(id.clone(), (name, a.title.clone()));
                self.last = Some((a.room.clone(), id.clone()));
                let q = Question {
                    id: id.clone(),
                    room: a.room,
                    title: a.title,
                    buttons: a.buttons,
                    fields,
                    answers: BTreeMap::new(),
                    closed: false,
                };
                self.asked.push(q);
                d.id = Some(id);
            }
            Action::Change(a) => {
                let fields = run::fields(&a.fields).map_err(|e| format!("the question {e}"))?;
                let q = self.asked.iter_mut().find(|q| q.id == a.question).ok_or("the bot asked nothing like that")?;
                println!("{name} changes the question “{}” to: {}", q.title, a.title);
                show(&a.text, &a.buttons, &fields);
                (q.title, q.buttons, q.fields) = (a.title, a.buttons, fields);
            }
            Action::Close(a) => {
                let q = self.asked.iter_mut().find(|q| q.id == a.question).ok_or("the bot asked nothing like that")?;
                q.closed = true;
                let why = if a.why.is_empty() { "Closed" } else { &a.why };
                println!("{name} closes the question “{}”: {why}", q.title);
            }
            Action::Suggest(a) => println!("{name} suggests: {}", a.options.join(", ")),
            Action::SaveFile(a) => {
                file_id(&a.file).map_err(super::text)?;
                let from = self.files.get(&a.file).ok_or("there is no such file")?;
                let own = self.program.data.join(from.file_name().unwrap_or_default());
                let to = a.to.map_or(own, |t| self.program.dir.join(t));
                let copy = || -> std::io::Result<PathBuf> {
                    let (mut file, to) = crate::files::create_new(&to)?;
                    std::io::copy(&mut std::fs::File::open(from)?, &mut file)?;
                    Ok(to)
                };
                let to = copy().map_err(|e| e.to_string())?;
                self.program.saved(&to);
                d.path = Some(to.display().to_string());
            }
            Action::ChatWith(a) => {
                let who = self.rooms[0].people.iter().find(|p| p.id == a.person).cloned();
                let n = self.chat_with(&who.ok_or("the bot shares no room with them")?);
                d.id = Some(self.rooms[n].id.clone());
            }
            Action::JoinVoice(a) => {
                let n = self.room(&a.room)?;
                println!(
                    "{name} joins voice{}",
                    if a.side.is_empty() { String::new() } else { format!(" in {}", a.side) }
                );
                self.leave();
                let me = self.me.clone();
                self.change(n, |r| match r.voice.iter_mut().find(|v| v.side == a.side) {
                    Some(v) => v.people.push(me),
                    None => r.voice.push(m::Voice { side: a.side, people: vec![me], streams: vec![] }),
                });
            }
            Action::LeaveVoice(_) => {
                if self.leave() {
                    println!("{name} leaves voice");
                    self.program.hear(&Event::VoiceEnded(m::VoiceEndedEvent {}));
                }
            }
            Action::Play(a) => {
                if !self.rooms.iter().flat_map(|r| &r.voice).any(|v| v.people.contains(&self.me)) {
                    return Err("the bot isn't in voice".into());
                }
                println!("{name} plays {:.2} seconds of sound", a.pcm.0.len() as f64 / 192_000.0);
            }
            Action::Status(a) => println!("{name} sets its note to: {}", a.text),
            Action::Log(a) => println!("  log: {}", a.text),
            Action::Decline(_) | Action::StopPlaying(_) | Action::Listen(_) | Action::Watch(_) => {}
        }
        Ok(())
    }

    fn leave(&mut self) -> bool {
        let me = self.me.clone();
        let was = self.rooms.iter().flat_map(|r| &r.voice).any(|v| v.people.contains(&me));
        for n in 0..self.rooms.len() {
            self.change(n, |r| {
                r.voice.iter_mut().for_each(|v| v.people.retain(|p| *p != me));
                r.voice.retain(|v| v.side.is_empty() || !v.people.is_empty());
            });
        }
        was
    }
}

/// The rest of a question, below its title.
fn show(text: &str, buttons: &[String], fields: &[Field]) {
    if !text.is_empty() {
        println!("    {}", text.replace('\n', "\n    "));
    }
    if !buttons.is_empty() {
        println!("    {}", buttons.iter().map(|b| format!("[{b}]")).collect::<Vec<_>>().join(" "));
    }
    for f in fields {
        println!("    {}: ____{}", f.name, if f.optional { " (optional)" } else { "" });
    }
}

/// Reads `2027-01-31 20:00`, or `+10m` for ten minutes from now.
fn when(s: &str) -> Option<i64> {
    if let Some(s) = s.strip_prefix('+') {
        let (n, unit) = s.split_at_checked(s.len().checked_sub(1)?)?;
        let each = match unit {
            "s" => 1000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => return None,
        };
        return Some(clock() + n.parse::<i64>().ok()?.checked_mul(each)?);
    }
    let (day, time) = s.split_once([' ', 'T'])?;
    let n = |s: &str| s.parse::<i64>().ok();
    let d: Vec<i64> = day.split('-').map(n).collect::<Option<_>>()?;
    let t: Vec<i64> = time.split(':').map(n).collect::<Option<_>>()?;
    let ([y, mo, d], [h, mi]) = (d[..].try_into().ok()?, t[..].try_into().ok()?);
    if !(1970..=9999).contains(&y)
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || !(0..24).contains(&h)
        || !(0..60).contains(&mi)
    {
        return None;
    }
    // The days before a date, with the year beginning in March so that a leap day comes last.
    let (y, mo) = if mo > 2 { (y, mo - 3) } else { (y - 1, mo + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * mo + 2) / 5 + d - 1 - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times() {
        assert_eq!(when("1970-01-01 00:00"), Some(0));
        assert_eq!(when("2024-02-29 12:30"), Some(1_709_209_800_000));
        assert_eq!(when("2027-01-01T00:00"), Some(1_798_761_600_000));
        assert!(when("+10m").is_some_and(|t| t - clock() > 599_000));
        assert_eq!((when("tomorrow"), when("2027-13-01 10:00"), when("+"), when("+é")), (None, None, None, None));
    }
}
