// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Starts the program of a bot, talks to it, and starts it again when it crashes or when its files are saved.
//!
//! This part knows nothing about rooms, so that a bot can also run in a pretend one.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use warble_sync::members::Icon;

use super::messages::{self, Action, Event, StopEvent};
use crate::people::clean;

/// The file that makes a folder a bot.
pub const FILE: &str = "bot.toml";
/// Its own folder for whatever it wants to keep.
pub const DATA: &str = "data";

/// Crashes in a row before it isn't started again.
const CRASHES: u32 = 5;
/// A program that ran this long was fine, whatever happened then.
const FINE: Duration = Duration::from_secs(60);
/// One line may not be longer than this.
const LINE: u64 = 64 << 20;
/// Sound and pictures are left out when so many bytes still wait to be read.
const BEHIND: usize = 4 << 20;
/// How long it may take to end by itself.
const GRACE: Duration = Duration::from_secs(4);
/// What was said while the program starts is kept for it, up to this many events.
pub const WAITING: usize = 1000;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Start {
    Line(String),
    Words(Vec<String>),
}

impl Default for Start {
    fn default() -> Self {
        Self::Words(vec![])
    }
}

/// What `bot.toml` says.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Toml {
    pub name: String,
    pub description: String,
    /// The name of an icon, or a picture in the folder.
    pub icon: String,
    /// The command that starts it.
    pub run: Start,
    /// It also hears what other bots say.
    pub hears_bots: bool,
}

impl Toml {
    /// The icon it names, unless that is a picture, which only shows once the bot has shared it.
    pub fn face(&self) -> Icon {
        match clean(&self.icon, 40) {
            n if n.is_empty() || n.contains('.') => Icon::Letter,
            n => Icon::Preset(n),
        }
    }
}

pub fn read_toml(dir: &Path) -> Result<Toml, String> {
    let s = std::fs::read_to_string(dir.join(FILE))
        .map_err(|e| format!("{} can't be read: {e}", dir.join(FILE).display()))?;
    parse_toml(&s)
}

fn parse_toml(s: &str) -> Result<Toml, String> {
    let t: Toml = toml::from_str(s).map_err(|e| {
        let line = e.span().map(|r| s[..r.start.min(s.len())].matches('\n').count() + 1);
        let line = line.map(|n| format!(" in line {n}")).unwrap_or_default();
        format!("There is a mistake{line} of bot.toml: {}", e.message().trim())
    })?;
    if t.name.trim().is_empty() {
        return Err("bot.toml has no name in it.".into());
    }
    if words(&t.run).is_empty() {
        return Err("bot.toml doesn't say how to start the bot. Add a line such as run = \"python bot.py\".".into());
    }
    Ok(t)
}

#[cfg(fuzzing)]
pub(crate) fn junk(s: &str) {
    let _ = parse_toml(s);
    if let Ok(Asked { action: messages::Action::Ready(r), .. }) = serde_json::from_str(s) {
        commands(r.commands);
    }
}

/// The command as separate words. Quotes keep words together.
fn words(s: &Start) -> Vec<String> {
    let s = match s {
        Start::Words(l) => return l.clone(),
        Start::Line(s) => s,
    };
    let (mut out, mut word, mut quote, mut any) = (vec![], String::new(), None, false);
    for c in s.chars() {
        match (c, quote) {
            ('"' | '\'', None) => (quote, any) = (Some(c), true),
            (c, Some(q)) if c == q => quote = None,
            (c, None) if c.is_whitespace() => {
                if any || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                any = false;
            }
            (c, _) => word.push(c),
        }
    }
    if any || !word.is_empty() {
        out.push(word);
    }
    out
}

/// Places where programs are that a window's own search path leaves out.
fn places() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::env::var_os("PATH").iter().flat_map(std::env::split_paths).collect();
    if cfg!(unix) {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            out.extend([".cargo/bin", ".local/bin", ".volta/bin", ".deno/bin", ".bun/bin"].map(|p| home.join(p)));
        }
        out.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| p.is_absolute() && seen.insert(p.clone()));
    out
}

fn find(name: &str, dir: &Path, places: &[PathBuf]) -> Option<PathBuf> {
    let ends: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    let near = |d: &Path| ends.iter().map(|e| d.join(format!("{name}{e}"))).find(|p| p.is_file());
    if name.contains(['/', '\\']) {
        return near(dir);
    }
    places.iter().find_map(|p| near(p))
}

/// Whether this only points to the Microsoft Store. Windows puts a python.exe like that where Python isn't installed.
#[cfg(windows)]
fn is_shop_sign(p: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    p.parent().is_some_and(|d| d.ends_with("Microsoft\\WindowsApps"))
        && !std::process::Command::new(p)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status()
            .is_ok_and(|s| s.success())
}

#[cfg(not(windows))]
fn is_shop_sign(_: &Path) -> bool {
    false
}

/// The program to run, and what goes in front of its other words.
fn program(name: &str, dir: &Path) -> Result<PathBuf, String> {
    let places = places();
    if matches!(name, "python" | "python3" | "py") {
        let own = if cfg!(windows) { "Scripts\\python.exe" } else { "bin/python" };
        let own = [".venv", "venv"].iter().map(|v| dir.join(v).join(own)).find(|p| p.is_file());
        let names: &[&str] = if cfg!(windows) { &["py", "python", "python3"] } else { &["python3", "python"] };
        let any = || names.iter().find_map(|n| find(n, dir, &places).filter(|p| !is_shop_sign(p)));
        return own.or_else(any).ok_or_else(|| {
            "Python isn't installed here. Get it from python.org, then turn the bot on again.".to_owned()
        });
    }
    find(name, dir, &places).ok_or_else(|| match name {
        "node" => "Node.js isn't installed here. Get it from nodejs.org, then turn the bot on again.".into(),
        "cargo" => "Rust isn't installed here. Get it from rustup.rs, then turn the bot on again.".into(),
        _ => format!("There is no program named {name} here, which bot.toml says to start."),
    })
}

/// Whether what `bot.toml` starts is there.
pub fn check(dir: &Path, t: &Toml) -> Result<PathBuf, String> {
    program(words(&t.run).first().map_or("", |s| s.as_str()), dir)
}

/// An action, and its number if the program wants to know what came of it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Asked {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<i64>,
    #[serde(flatten)]
    pub action: Action,
}

/// What comes from the program.
#[derive(Debug)]
pub enum News {
    Did(Box<Asked>),
    /// It asked for something nobody can read: the number, if there is one, and why.
    Unread(Option<i64>, String),
    /// Something for the log.
    Line(String),
    /// It ended, and how.
    Ended(String),
}

pub type Tell = Arc<dyn Fn(News) + Send + Sync>;

/// The way to the program, also for sound, which doesn't wait for anything else.
#[derive(Clone)]
pub struct Pipe {
    to: mpsc::UnboundedSender<String>,
    behind: Arc<AtomicUsize>,
}

impl Pipe {
    fn line(&self, s: String) {
        self.behind.fetch_add(s.len(), Ordering::Relaxed);
        let _ = self.to.send(s);
    }

    /// Sends sound or a picture, unless the program is too slow for it.
    pub fn quick(&self, e: &Event) -> bool {
        let ok = self.behind.load(Ordering::Relaxed) < BEHIND;
        if ok {
            self.line(write(e));
        }
        ok
    }
}

fn write(e: &Event) -> String {
    let mut s = serde_json::to_string(e).unwrap_or_default();
    s.push('\n');
    s
}

struct Running {
    pipe: Pipe,
    /// Nothing that a program says counts any more once it was told to stop.
    counts: Arc<AtomicBool>,
    /// Dropping it asks the program to stop.
    stop: Option<oneshot::Sender<()>>,
    /// It ended, and whether that went well.
    over: tokio::task::JoinHandle<bool>,
}

/// The program of one bot.
pub struct Program {
    pub toml: Toml,
    pub dir: PathBuf,
    /// The folder for what the bot keeps.
    pub data: PathBuf,
    pub commands: Vec<crate::api::Command>,
    /// Why it doesn't run.
    pub broken: Option<String>,
    pub log: Vec<(i64, String)>,
    tell: Tell,
    running: Option<Running>,
    ready: bool,
    waiting: VecDeque<String>,
    started: Instant,
    crashes: u32,
    again: Option<Instant>,
    /// What its files looked like when it was started, and at the last look.
    files: (u64, u64),
    /// Files in its folder that it saved itself, which are no reason to start it again.
    saved: HashSet<PathBuf>,
}

impl Program {
    /// Reads the folder and starts what is in it. Whatever is wrong with it is in `broken`.
    pub fn start(dir: &Path, data: &Path, tell: Tell) -> Self {
        let mut p = Self {
            toml: Toml::default(),
            dir: dir.to_owned(),
            data: data.to_owned(),
            commands: vec![],
            broken: None,
            log: vec![],
            tell,
            running: None,
            ready: false,
            waiting: VecDeque::new(),
            started: Instant::now(),
            crashes: 0,
            again: None,
            files: (0, 0),
            saved: HashSet::new(),
        };
        p.launch();
        p
    }

    fn launch(&mut self) {
        self.again = None;
        self.ready = false;
        self.broken = None;
        let now = look(&self.dir, &self.saved);
        self.files = (now, now);
        self.started = Instant::now();
        let started = read_toml(&self.dir).and_then(|t| {
            self.toml = t;
            std::fs::create_dir_all(&self.data).map_err(|e| format!("The folder for its data can't be made: {e}"))?;
            let (tell, counts) = (self.tell.clone(), Arc::new(AtomicBool::new(true)));
            let c = counts.clone();
            let tell = move |n| {
                if c.load(Ordering::Relaxed) {
                    tell(n);
                }
            };
            spawn(&self.dir, &self.toml, Arc::new(tell), counts)
        });
        match started {
            Ok(r) => self.running = Some(r),
            Err(e) => self.broken = Some(e),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Why it can't answer right now: it is broken, or it crashed and isn't back yet.
    pub fn trouble(&self) -> Option<String> {
        let back = self.crashes == 0 || self.ready;
        self.broken.clone().or_else(|| (!back).then(|| "It crashed and is starting again. Its log says why.".into()))
    }

    pub fn pipe(&self) -> Option<Pipe> {
        self.running.as_ref().filter(|_| self.ready).map(|r| r.pipe.clone())
    }

    /// The program may hear from now on. The rooms come first, then what happened in the meantime.
    pub fn is_up(&mut self, first: &[Event]) {
        self.ready = true;
        let Some(r) = &self.running else { return };
        for e in first {
            r.pipe.line(write(e));
        }
        for l in self.waiting.drain(..) {
            r.pipe.line(l);
        }
    }

    /// Tells the program something right away, even if it isn't ready yet.
    pub fn greet(&self, e: &Event) {
        if let Some(r) = &self.running {
            r.pipe.line(write(e));
        }
    }

    pub fn hear(&mut self, e: &Event) {
        match &self.running {
            Some(r) if self.ready => r.pipe.line(write(e)),
            _ if self.broken.is_some() => {}
            _ => {
                self.waiting.push_back(write(e));
                if self.waiting.len() > WAITING {
                    self.waiting.pop_front();
                }
            }
        }
    }

    /// The program is gone. Says so in words for the log.
    pub fn ended(&mut self, how: &str) -> String {
        self.running = None;
        self.ready = false;
        self.crashes = if self.started.elapsed() > FINE { 1 } else { self.crashes + 1 };
        if self.crashes >= CRASHES {
            self.waiting.clear();
            self.broken = Some(format!("It crashed {CRASHES} times in a row. Its log says why."));
            return format!(
                "{how} It crashed {CRASHES} times in a row, so it isn't started again until its files change."
            );
        }
        let wait = Duration::from_secs(1 << (self.crashes - 1));
        self.again = Some(Instant::now() + wait);
        format!("{how} It starts again in {} second{}.", wait.as_secs(), if wait.as_secs() == 1 { "" } else { "s" })
    }

    /// Looks after it once a second. Gives a line for the log if it was started again.
    pub fn tick(&mut self) -> Option<&'static str> {
        if self.again.is_some_and(|t| t <= Instant::now()) {
            self.launch();
            return Some("Starting again");
        }
        let now = look(&self.dir, &self.saved);
        let before = std::mem::replace(&mut self.files.1, now);
        // Whoever saves several files at once is given a moment for it.
        if now != self.files.0 && now == before {
            self.restart();
            return Some("Its files changed, so it starts again");
        }
        None
    }

    /// Notes a new file that was saved because the program asked for it.
    pub fn saved(&mut self, path: &Path) {
        // The program may have written the way there in another form.
        if let (Ok(dir), Ok(path)) = (self.dir.canonicalize(), path.canonicalize())
            && let Ok(p) = path.strip_prefix(dir)
        {
            self.saved.insert(p.to_owned());
        }
    }

    pub fn restart(&mut self) {
        if let Some(r) = self.running.take() {
            tokio::spawn(end(r));
        }
        self.crashes = 0;
        self.launch();
    }

    /// Gives whether the program had nothing to complain about in the end.
    pub async fn stop(mut self) -> bool {
        match self.running.take() {
            Some(r) => end(r).await,
            None => true,
        }
    }
}

/// Asks the program to end, and waits for it.
async fn end(mut r: Running) -> bool {
    r.counts.store(false, Ordering::Relaxed);
    r.pipe.line(write(&Event::Stop(StopEvent {})));
    r.stop.take();
    r.over.await.unwrap_or(false)
}

/// A number that changes when a file of the bot does, apart from those it saved itself.
fn look(dir: &Path, saved: &HashSet<PathBuf>) -> u64 {
    const NOT: [&str; 6] = [DATA, "target", "node_modules", "__pycache__", "venv", "Cargo.lock"];
    let mut hash = DefaultHasher::new();
    let mut left = 3000;
    let mut dirs = vec![dir.to_owned()];
    while let Some(d) = dirs.pop() {
        let mut all: Vec<_> = std::fs::read_dir(&d).into_iter().flatten().flatten().collect();
        all.sort_by_key(std::fs::DirEntry::file_name);
        for e in all {
            let name = e.file_name().to_string_lossy().into_owned();
            // Editors and tools keep their own things in files that begin with a dot or end with a tilde.
            if name.starts_with('.') || name.ends_with('~') || NOT.contains(&&*name) || left == 0 {
                continue;
            }
            left -= 1;
            if e.path().strip_prefix(dir).is_ok_and(|p| saved.contains(p)) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                dirs.push(e.path());
            } else {
                (e.path(), m.len(), m.modified().ok()).hash(&mut hash);
            }
        }
    }
    hash.finish()
}

fn spawn(dir: &Path, t: &Toml, tell: Tell, counts: Arc<AtomicBool>) -> Result<Running, String> {
    let words = words(&t.run);
    let path = program(&words[0], dir)?;
    let mut c = Command::new(&path);
    c.args(&words[1..]).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c.kill_on_drop(true);
    // Nothing that is meant for Warble goes to the bot, such as the code a container was set up with.
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("WARBLE_") {
            c.env_remove(k);
        }
    }
    if let Ok(p) = std::env::join_paths(places()) {
        c.env("PATH", p);
    }
    c.env("PYTHONUNBUFFERED", "1").env("PYTHONDONTWRITEBYTECODE", "1").env("PYTHONIOENCODING", "utf-8");
    // An AppImage brings libraries that other programs must not use.
    if std::env::var_os("APPIMAGE").is_some() {
        c.env_remove("LD_LIBRARY_PATH");
    }
    #[cfg(unix)]
    c.process_group(0);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    let mut child = c.spawn().map_err(|e| format!("{} can't be started: {e}", path.display()))?;
    let (to, mut lines) = mpsc::unbounded_channel::<String>();
    let behind = Arc::new(AtomicUsize::new(0));
    let pipe = Pipe { to, behind: behind.clone() };
    let mut stdin = child.stdin.take().expect("it was asked for");
    tokio::spawn(async move {
        while let Some(l) = lines.recv().await {
            let ok = stdin.write_all(l.as_bytes()).await.is_ok();
            behind.fetch_sub(l.len(), Ordering::Relaxed);
            if !ok {
                break;
            }
        }
    });
    let (out, err) = (child.stdout.take().expect("as above"), child.stderr.take().expect("as above"));
    let read = [
        tokio::spawn(read(BufReader::new(out), tell.clone(), true)),
        tokio::spawn(read(BufReader::new(err), tell.clone(), false)),
    ];
    let (stop, stopped) = oneshot::channel::<()>();
    let id = child.id();
    let over = tokio::spawn(async move {
        tokio::select! {
            s = child.wait() => {
                kill(&mut child, id).await;
                for r in read {
                    // Its last words may say what went wrong. A program it left behind can hold on to them.
                    let _ = tokio::time::timeout(Duration::from_secs(1), r).await;
                }
                tell(News::Ended(match s {
                    Ok(s) if s.success() => "The program ended by itself.".into(),
                    Ok(s) => s.code().map_or_else(|| "The program crashed.".into(), |c| format!("The program crashed with code {c}.")),
                    Err(e) => format!("The program is gone: {e}."),
                }));
                false
            }
            _ = stopped => {
                let s = tokio::time::timeout(GRACE, child.wait()).await;
                kill(&mut child, id).await;
                !matches!(s, Ok(Ok(s)) if s.code().is_some_and(|c| c != 0))
            }
        }
    });
    Ok(Running { pipe, counts, stop: Some(stop), over })
}

/// Ends the program and whatever it started, which may outlive it.
async fn kill(child: &mut Child, id: Option<u32>) {
    #[cfg(unix)]
    if let Some(id) = id.and_then(|i| rustix::process::Pid::from_raw(i as i32)) {
        let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
    }
    #[cfg(windows)]
    if let Some(id) = id {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &id.to_string()]).creation_flags(0x0800_0000);
        let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status().await;
    }
    let _ = child.kill().await;
}

async fn read(mut from: impl tokio::io::AsyncBufRead + Unpin, tell: Tell, speaks: bool) {
    let mut b = vec![];
    loop {
        b.clear();
        match (&mut from).take(LINE).read_until(b'\n', &mut b).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let s = String::from_utf8_lossy(&b);
        let s = s.trim_end();
        if speaks && s.starts_with('{') {
            match serde_json::from_str::<Asked>(s) {
                Ok(a) => tell(News::Did(Box::new(a))),
                Err(e) => {
                    let start: String = s.chars().take(200).collect();
                    tell(News::Line(format!("Warble doesn't understand this: {start} ({e})")));
                    let n = serde_json::from_str::<serde_json::Value>(s).ok().and_then(|v| v.get("n")?.as_i64());
                    tell(News::Unread(n, format!("Warble doesn't understand it: {e}")));
                }
            }
        } else if !s.is_empty() {
            tell(News::Line(s.chars().take(2000).collect()));
        }
    }
}

/// Turns the commands of a program into what the app shows, and says what is wrong with the others.
pub fn commands(list: Vec<messages::Command>) -> (Vec<crate::api::Command>, Vec<String>) {
    let (mut out, mut wrong): (Vec<crate::api::Command>, _) = (vec![], vec![]);
    for c in list {
        let name = c.name.trim().trim_start_matches('/').to_lowercase();
        let good = |w: &str| w.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'));
        let words: Vec<&str> = name.split(' ').collect();
        let bad = if name.is_empty() || name.chars().count() > 32 || words.len() > 3 {
            Some("needs a name with one to three words and at most 32 letters".to_owned())
        } else if !words.iter().all(|w| !w.is_empty() && good(w)) {
            Some("may have only letters, digits, - and _ in its name".to_owned())
        } else if out.iter().any(|o| o.name == name) {
            Some("is there twice".to_owned())
        } else if out.len() >= 100 {
            Some("is one too many, because 100 is the most".to_owned())
        } else {
            None
        };
        match bad.map_or_else(|| fields(&c.params), Err) {
            Ok(params) => out.push(crate::api::Command { name, about: crate::people::clean(&c.about, 100), params }),
            Err(e) => wrong.push(format!("The command /{} {e}.", c.name)),
        }
    }
    (out, wrong)
}

/// The fields of a command or a question.
pub fn fields(list: &[messages::Param]) -> Result<Vec<warble_sync::log::Field>, String> {
    use warble_sync::log::FieldKind as K;
    let mut out: Vec<warble_sync::log::Field> = vec![];
    if list.len() > 20 {
        return Err("asks for more than 20 things".into());
    }
    for p in list {
        let name = crate::people::clean(&p.name, 40);
        if name.is_empty() || out.iter().any(|f| f.name == name) {
            return Err("has two fields with the same name, or one without any".into());
        }
        let kind = match &*p.kind {
            "text" => K::Text,
            "number" => {
                let (min, max) = (p.min.unwrap_or(i64::MIN), p.max.unwrap_or(i64::MAX));
                if min > max {
                    return Err(format!("has a field, {name}, that takes no number at all"));
                }
                K::Number { min, max }
            }
            "yes_no" => K::Switch,
            "choice" if p.options.is_empty() => return Err(format!("has nothing to choose from in {name}")),
            "choice" => K::Pick,
            "person" => K::Person,
            "file" => K::File,
            "time" => K::When,
            other => return Err(format!("has a field, {name}, of an unknown kind: {other}")),
        };
        let start = match &p.default {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Bool(b)) => if *b { "yes" } else { "no" }.into(),
            Some(v) => v.to_string(),
        };
        out.push(warble_sync::log::Field {
            name,
            kind,
            hint: crate::people::clean(p.hint.as_deref().unwrap_or_default(), 80),
            start,
            optional: p.optional || p.default.is_some(),
            options: p.options.iter().take(100).map(|o| crate::people::clean(o, 80)).collect(),
            suggests: p.suggests,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_command() {
        let w = |s: &str| words(&Start::Line(s.into()));
        assert_eq!(w("python bot.py"), ["python", "bot.py"]);
        assert_eq!(w(" node  'my bot.js' \"\" "), ["node", "my bot.js", ""]);
        assert!(w("  ").is_empty());
    }

    #[tokio::test]
    async fn only_changes_by_others_start_it_again() {
        let dir = std::env::temp_dir().join(format!("warble-look-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("maps")).unwrap();
        // It can't run, but its files are looked after all the same.
        std::fs::write(dir.join(FILE), "name = \"Dice\"\nrun = \"no-such-program\"\n").unwrap();
        let mut p = Program::start(&dir, &dir.join(DATA), Arc::new(|_| {}));
        assert_eq!((p.tick(), p.tick()), (None, None));
        for name in ["here.txt", "maps/../maps/b.txt"] {
            std::fs::write(dir.join(name), "abc").unwrap();
            p.saved(&dir.join(name));
            assert_eq!((p.tick(), p.tick(), p.tick()), (None, None, None), "it saved {name} itself");
        }
        std::fs::write(dir.join("bot.py"), "print()").unwrap();
        assert_eq!(p.tick(), None, "there may be more to come");
        assert!(p.tick().is_some());
        assert_eq!((p.tick(), p.tick()), (None, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn says_what_is_wrong_with_the_file() {
        let dir = std::env::temp_dir().join(format!("warble-toml-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |s: &str| {
            std::fs::write(dir.join(FILE), s).unwrap();
            read_toml(&dir)
        };
        let t = read("name = \"Dice\"\nrun = [\"python\", \"bot.py\"]\n").unwrap();
        assert_eq!((t.name.as_str(), t.hears_bots), ("Dice", false));
        assert!(read("name = \"Dice\"\nrnu = \"x\"\n").unwrap_err().contains("line 2"));
        assert!(read("run = \"x\"\n").unwrap_err().contains("no name"));
        assert!(read("name = \"Dice\"\n").unwrap_err().contains("how to start"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn checks_commands() {
        let c = |name: &str, kind: &str| messages::Command {
            name: name.into(),
            params: vec![messages::Param { name: "What".into(), kind: kind.into(), ..Default::default() }],
            ..Default::default()
        };
        let (good, bad) =
            commands(vec![c("music play", "text"), c("a/b", "text"), c("x", "choice"), c("music play", "text")]);
        assert_eq!(good.len(), 1);
        assert_eq!(bad.len(), 3);
    }
}
