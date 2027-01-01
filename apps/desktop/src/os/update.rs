// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finds newer versions, downloads them quietly and puts them in place at the next restart. Velopack does the part that
//! differs from system to system. Whether something is genuine is never up to it: every file it gets is checked against
//! the signed list of the release first, and so is the package that it builds from the pieces.
//!
//! On Linux, Warble puts the new `AppImage` in place by itself. Velopack would delete the old one first if it is on another
//! disk than the packages, and then nothing is left if the power goes or the disk is full.
//!
//! All of this happens on a thread of its own, because it waits for the web.

use std::io::{Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant, SystemTime};

use velopack::locator::{LocationContext, VelopackLocator, VelopackLocatorConfig, auto_locate_app_manifest};
use velopack::sources::UpdateSource;
use velopack::{UpdateCheck, UpdateManager, UpdateOptions, VelopackApp, VelopackAsset, VelopackAssetFeed};
use warble_core::LAYOUT;
use warble_core::papers::Shelf;
use warble_ui::window::Waker;
use warble_update::{Book, Channel, File, Found, LONGEST, List, Res, Version, Web};

use super::{DEV, News, tell};
use crate::app::{Update, VERSION};
use crate::live::Wake;
use crate::when;

/// Where this copy is offered. Copies from a store, and those that someone built, are not updated from here.
const FROM: Option<&str> = option_env!("WARBLE_FROM");

/// How often to look, and how soon after the start.
const EVERY: Duration = Duration::from_secs(3 * 60 * 60);
const FIRST: Duration = Duration::from_secs(15);
/// How soon to try again when that didn't work, which is four times as long after each time.
const AGAIN: Duration = Duration::from_secs(60);
/// How often to see whether it is time. A clock that only counts while the computer is awake may be days behind.
const TICK: Duration = Duration::from_secs(10 * 60);
/// How long nothing may come, and how long a small file may take.
const SILENT: Duration = Duration::from_secs(60);
/// The same while someone waits for Warble to start.
const HURRY: Duration = Duration::from_secs(5);
/// How often a download goes on without getting anywhere, and the pause before that.
const STUCK: u32 = 3;
const BREATH: Duration = Duration::from_secs(2);

/// Whether this copy can come from GitHub's releases, which is where updates are, and is where it can be replaced.
pub fn can() -> bool {
    FROM == Some("github") && !super::login::is_in_passing()
}

enum Do {
    /// Automatic updates are on or off.
    On(bool),
    Check,
    /// The signed list of the release that a friend runs.
    Heard(String, String),
    Notice(String, bool),
    Install(Vec<String>, Arc<AtomicBool>, SyncSender<Result<(), Stop>>),
}

/// Why an update can't be downloaded or put in place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    /// The disk is full.
    Full,
    /// Warble may not change anything in the folder that it is in.
    Shut,
    /// Another program has one of Warble's files open. That one can't be replaced on Windows.
    Held,
    /// The new version doesn't start on this computer. It may be tried again, in case that was something else.
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    Unfit,
    Other,
}

pub struct Updater {
    to: Option<Sender<Do>>,
    /// Someone wants to restart, so a download makes room for that.
    hurry: Arc<AtomicBool>,
}

impl Updater {
    pub fn start(wake: Waker<Wake>, dir: &Path) -> Self {
        if !can() {
            return Self { to: None, hurry: Arc::default() };
        }
        let (to, from) = channel();
        let dir = dir.to_owned();
        let hurry = Arc::<AtomicBool>::default();
        let hurried = hurry.clone();
        let r = std::thread::Builder::new().name("updates".into()).spawn(move || match open(&dir) {
            Ok(book) => {
                let (now, told) = Default::default();
                let (friends, unsure) = (vec![], !book.is_sure(when::now()));
                Work { wake, dir, book, hurry: hurried, on: false, asked: false, unsure, friends, now, told }.run(&from)
            }
            Err(e) => log::error!("updates don't work: {e}"),
        });
        Self { to: r.is_ok().then_some(to), hurry }
    }

    fn say(&self, what: Do) {
        if let Some(t) = &self.to {
            let _ = t.send(what);
        }
    }

    pub fn set(&mut self, on: bool) {
        self.say(Do::On(on));
    }

    pub fn check(&mut self) {
        self.say(Do::Check);
    }

    /// A friend has a newer version.
    pub fn seen(&mut self, who: String, list: String) {
        self.say(Do::Heard(who, list));
    }

    /// A notice about updates, from a friend, or one that was opened here.
    pub fn notice(&mut self, text: String, opened: bool) {
        self.say(Do::Notice(text, opened));
    }

    /// Hands over to the installer, which waits for this program to end and starts the new one with these arguments.
    pub fn install(&mut self, args: Vec<String>) -> Result<(), Stop> {
        let (to, from) = sync_channel(1);
        let taken = Arc::new(AtomicBool::new(false));
        self.hurry.store(true, Ordering::Relaxed);
        self.say(Do::Install(args, taken.clone(), to));
        let r = from.recv_timeout(Duration::from_secs(5)).or_else(|e| {
            // Whoever takes it first decides. Otherwise it would be carried out after someone was told that it failed.
            if taken.swap(true, Ordering::AcqRel) { from.recv_timeout(Duration::from_secs(30)) } else { Err(e) }
        });
        self.hurry.store(false, Ordering::Relaxed);
        r.unwrap_or(Err(Stop::Other))
    }
}

/// Runs what the installer asks for, before anything else, and takes away packages that are too old. It may end the
/// program.
pub fn hooks(dir: &Path) {
    if can() {
        // A package that is there may not have been checked, so nothing is installed without asking the book.
        let app = VelopackApp::build().set_auto_apply_on_startup(false);
        #[cfg(windows)]
        let app = app.set_app_user_model_id(super::APP_ID).on_before_uninstall_fast_callback(|_| {
            super::rescue::forget();
            super::login::before_uninstall(dir);
        });
        #[cfg(target_os = "linux")]
        let app = match place(dir) {
            Ok((Some(p), _)) => app.set_locator(p),
            _ => return,
        };
        let _ = dir;
        let mut app = app;
        app.run();
        // The installer starts the old version once more before it moves that away. That start ends in the line above.
        #[cfg(windows)]
        super::rescue::forget();
    }
}

/// An `AppImage` stays mounted, and its file on the disk, for as long as any program has something of it open. Its first
/// program hands such a thing to Warble. Whatever Warble starts would get it from there, and the new version after an
/// update or a browser may run for days. So from now on only Warble itself has it.
#[cfg(target_os = "linux")]
pub fn let_go_at_end() {
    if super::login::image().is_some()
        && let Err(e) = keep_to_itself()
    {
        log::info!("programs that Warble starts may keep its AppImage open: {e}");
    }
}

/// Gives nothing that is open now to programs that are started later, except for what they read and write.
#[cfg(target_os = "linux")]
fn keep_to_itself() -> std::io::Result<()> {
    // SAFETY: this closes nothing here. It only marks what is open, to be closed in other programs.
    match unsafe { libc::close_range(3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_int) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Installs what was downloaded the last time, unless that failed just now or too often. Then this program has to end.
pub fn at_start(dir: &Path, args: &[String]) -> bool {
    if !can() {
        return false;
    }
    let Ok(mut book) = open(dir).inspect_err(|e| log::warn!("updates don't work: {e}")) else { return false };
    // There may be more space the next time, so this one doesn't count as a try.
    if book.ready().is_some_and(|l| whole(dir, &l).is_ok_and(|(.., path)| is_full(&path))) && !book.passes(when::now())
    {
        log::info!("there is too little space to install the update");
        return false;
    }
    // Nobody is to start fresh without having been told, so that one waits until someone asks for it.
    if book.ready().is_some_and(|l| l.keeps(LAYOUT) == Some(false)) {
        log::info!("the update can't open what is here, so it waits");
        return false;
    }
    if book.wants_check(when::now()) {
        log::info!("the last check was long ago, so the update waits for the next start");
        return false;
    }
    book.try_ready(when::now()).is_some_and(|l| install(dir, &mut book, &l, args).is_ok()) && finish(true)
}

/// What comes of looking for a version that can replace a broken one.
#[derive(Debug, PartialEq)]
pub enum Mend {
    /// It is being installed, and this program has to end.
    Comes,
    Nothing,
    /// There is one, but it can't be installed now.
    Fails(Stop),
}

/// Looks for a newer version at once, and installs it. This is for when this one doesn't get far enough to do that in the
/// background, so that a broken version can always be replaced. `any` also takes one that can't open data of this version.
/// `comes` runs when there is one, until it is here. It is an error if nobody could be asked.
pub fn mend<T>(dir: &Path, args: &[String], any: bool, comes: impl FnOnce() -> T) -> Res<Mend> {
    if !can() {
        return Ok(Mend::Nothing);
    }
    log::info!("Warble looks for a newer version before anything else");
    let look = || -> Res<Mend> {
        let mut book = open(dir)?;
        if any {
            // A newer one has written the data, so the newest is what opens it.
            book.is_on(super::system(), u32::MAX, &format!("releases.{}.json", kind()));
        }
        let fits = |l: &List| any || l.keeps(LAYOUT) != Some(false);
        let found = book.check(&Net::new(HURRY, true, Arc::default())?, when::now())?;
        let mut none = Mend::Nothing;
        if let Some(f) = found.filter(|f| fits(&f.list))
            && book.is_better(&f)
        {
            let _shown = comes();
            // Warble opens as usual after about a minute in which nothing comes.
            let web = Net::new(SILENT / 3, true, Arc::default())?;
            match fetch(dir, &f, web, &mut book) {
                Ok(true) => book.set_ready(&f.list),
                Ok(false) => {}
                Err(why) => {
                    if matches!(why, Stop::Full | Stop::Unfit) {
                        book.kept_out(when::now());
                    }
                    none = Mend::Fails(why);
                }
            }
        }
        if !book.ready().is_some_and(|l| fits(&l)) {
            return Ok(none);
        }
        // It may have been tried a moment ago.
        let Some(l) = book.try_ready(when::now()) else { return Ok(Mend::Fails(Stop::Other)) };
        Ok(install(dir, &mut book, &l, args).map_or_else(Mend::Fails, |()| Mend::Comes))
    };
    let r = look().inspect_err(|e| log::info!("no newer version was found: {e}"))?;
    Ok(if r == Mend::Comes && !finish(true) { Mend::Fails(Stop::Other) } else { r })
}

/// Puts the new version in the place of this one and starts it. This comes last, when nothing of this one is needed any
/// more. If that doesn't work, this one starts again, unless it is only just starting. Returns whether another one starts.
#[cfg(target_os = "linux")]
pub fn finish(at_start: bool) -> bool {
    let Some(Swap { package, files, version, runs, passes, to, args }) = NEXT.lock().ok().and_then(|mut n| n.take())
    else {
        return false;
    };
    let done = swap(&package, &files, &version, &to, runs, passes)
        .inspect_err(|e| log::warn!("the update can't be put in place: {e}"))
        .is_ok();
    if at_start && !done {
        return false;
    }
    if !at_start {
        // The next one waits until this one is gone.
        super::one::ending();
    }
    let started = std::process::Command::new(&to).args(args).spawn();
    started.inspect_err(|e| log::error!("Warble can't start again: {e}")).is_ok()
}

/// The installer does this.
#[cfg(not(target_os = "linux"))]
pub fn finish(_: bool) -> bool {
    true
}

fn open(dir: &Path) -> Res<Book> {
    let mut book = Book::open(dir, if DEV { Channel::Dev } else { Channel::Stable }, VERSION, when::now())?;
    book.is_on(super::system(), LAYOUT, &format!("releases.{}.json", kind()));
    Ok(book)
}

/// How the files for this kind of computer are named. Every Mac that it runs on has the same kind.
fn kind() -> String {
    let os = std::env::consts::OS;
    if os == "macos" {
        return "macos".into();
    }
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("{os}-{arch}")
}

struct Work {
    wake: Waker<Wake>,
    /// Where everything of this person is.
    dir: PathBuf,
    book: Book,
    hurry: Arc<AtomicBool>,
    on: bool,
    /// Someone pressed the button.
    asked: bool,
    /// It hasn't got an answer yet since the start, or just before.
    unsure: bool,
    /// Friends whose version is newer, and which that is.
    friends: Vec<(String, String)>,
    /// How things are, and what the window knows of that.
    now: Update,
    told: Update,
}

impl Work {
    fn run(mut self, from: &Receiver<Do>) {
        // The installer takes away a package that it can't unpack.
        let is_gone = |l: List| whole(&self.dir, &l).is_ok_and(|(.., path)| !path.exists());
        if self.book.ready().is_some_and(is_gone) {
            self.book.lose_ready();
        }
        self.tidy();
        #[cfg(target_os = "linux")]
        if let Ok(to) = image()
            && let Ok(_mine) = alone(&to)
        {
            let _ = std::fs::remove_file(beside(&to));
        }
        self.tell_friends();
        self.show(false);
        let mut next = Instant::now() + FIRST;
        let mut wait = AGAIN;
        let mut looked = SystemTime::now();
        loop {
            match from.recv_timeout(next.saturating_duration_since(Instant::now()).min(TICK)) {
                Ok(Do::On(on)) => {
                    if on && !self.on {
                        next = Instant::now() + FIRST;
                    }
                    self.on = on;
                    self.show(false);
                    continue;
                }
                Ok(Do::Check) => self.asked = true,
                Ok(Do::Heard(who, list)) => match self.book.heard(&list, when::now()) {
                    Ok(true) => {
                        let version = List::version_in(&list).unwrap_or_default();
                        self.friends.push((who, version.to_owned()));
                    }
                    Ok(false) => continue,
                    Err(e) => {
                        log::info!("a friend's list of a release isn't right: {e}");
                        continue;
                    }
                },
                Ok(Do::Notice(text, opened)) => {
                    let new = self.book.notice(&text).inspect_err(|e| log::info!("a notice isn't right: {e}")).ok();
                    if opened {
                        tell(&self.wake, News::Notice(new));
                    }
                    if new != Some(true) {
                        continue;
                    }
                    self.tell_friends();
                }
                Ok(Do::Install(args, taken, to)) => {
                    if taken.swap(true, Ordering::AcqRel) {
                        // Nobody waits for it any more.
                        continue;
                    }
                    let Some(l) = self.book.ready() else {
                        let _ = to.send(Err(Stop::Other));
                        continue;
                    };
                    let r = install(&self.dir, &mut self.book, &l, &args);
                    if r.is_ok() {
                        // If it fails, this copy starts again, and isn't to try the same once more right away.
                        self.book.tries(&l, when::now());
                    }
                    let _ = to.send(r);
                    if self.book.ready().is_none() {
                        // It can still be downloaded by hand, and a whole one may be here in a moment.
                        self.now.newer = Some(l.version.to_string());
                        self.look();
                    }
                    continue;
                }
                // The computer may have slept meanwhile.
                Err(RecvTimeoutError::Timeout)
                    if next > Instant::now() && looked.elapsed().is_ok_and(|t| t < EVERY) =>
                {
                    self.show(false);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            // By now, the installer that started this version is done.
            sweep();
            if self.on || self.asked {
                self.look();
            }
            looked = SystemTime::now();
            let broke = self.now.failed || self.now.stop == Some(Stop::Other);
            next = Instant::now() + if broke { wait } else { EVERY };
            wait = if broke { (wait * 4).min(EVERY) } else { AGAIN };
        }
    }

    fn tidy(&self) {
        // This version runs, so its package has done its work, unless Warble still has to be able to come back.
        #[cfg(windows)]
        let keep = if super::rescue::is_there() { Keep::Own } else { Keep::Halves };
        #[cfg(not(windows))]
        let keep = Keep::Halves;
        tidy(&self.dir, self.book.ready().as_ref(), keep);
    }

    /// Whatever goes wrong in here, Warble looks again later.
    fn look(&mut self) {
        if catch_unwind(AssertUnwindSafe(|| self.look_now())).is_err() {
            (self.now.failed, self.now.coming, self.asked) = (true, false, false);
            self.show(false);
        }
    }

    fn look_now(&mut self) {
        // Whatever was in the way the last time may be gone.
        self.now.stop = None;
        self.show(true);
        let web = match Net::new(SILENT, true, self.hurry.clone()) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("updates can't be looked for: {e}");
                self.now.failed = true;
                self.asked = false;
                return self.show(false);
            }
        };
        let r = self.book.check(&web, when::now());
        self.now.failed = r.is_err();
        self.now.clock = r.as_ref().is_err_and(|e| is_about_time(&**e));
        self.unsure &= r.is_err();
        match r {
            Ok(Some(f)) if self.book.is_better(&f) => {
                (self.now.newer, self.now.coming) = (Some(f.list.version.to_string()), true);
                self.now.keeps = f.list.keeps(LAYOUT);
                self.show(true);
                match fetch(&self.dir, &f, web, &mut self.book) {
                    Ok(true) => {
                        self.book.set_ready(&f.list);
                        // The one that was ready before was only kept until this one is.
                        self.tidy();
                    }
                    // It was installed some other way, which is how it has to be updated too.
                    Ok(false) => {}
                    Err(why) => {
                        self.now.stop = Some(why);
                        if matches!(why, Stop::Full | Stop::Unfit) {
                            self.book.kept_out(when::now());
                        }
                    }
                }
                self.now.coming = false;
            }
            Ok(Some(_)) => {}
            Ok(None) => self.now.newer = None,
            Err(e) => log::info!("no update was found: {e}"),
        }
        if !self.now.failed && self.now.stop.is_none() {
            // Even if this version breaks now, the next one is found.
            crate::start::settled(&self.dir);
        }
        self.tell_friends();
        self.asked = false;
        self.show(false);
    }

    fn show(&mut self, checking: bool) {
        let ready = self.book.ready();
        let u = Update {
            keeps: ready.as_ref().map_or(self.now.keeps, |l| l.keeps(LAYOUT)),
            ready: ready.map(|l| l.version.to_string()),
            again: self.book.has_failed(),
            newer: self.now.newer.clone(),
            coming: self.now.coming,
            stop: self.now.stop,
            stale: self.on && self.book.behind(when::now()),
            checking: checking && self.asked,
            failed: self.now.failed,
            clock: self.now.clock,
            unsure: self.unsure,
            old: self.book.is_old(when::now()),
            seen: self.friends.last().cloned(),
            above: self.book.above().cloned(),
            own: false,
        };
        if u != self.told {
            self.told = u.clone();
            tell(&self.wake, News::Update(u));
        }
    }

    /// Puts what friends may need where the core finds it.
    fn tell_friends(&self) {
        let number = |t: &str| t.lines().find_map(|l| l.strip_prefix("number ")).and_then(|n| n.parse().ok());
        let notice = self.book.newest_notice().and_then(|t| Some((number(t)?, t.to_owned())));
        let shelf = Shelf { release: self.book.own().map(str::to_owned), notice };
        self.wake.wake(Wake::Do(Box::new(move |l, _| l.has_papers(shelf))));
    }
}

// ---- the web ----

#[derive(Clone)]
struct Net {
    web: reqwest::blocking::Client,
    /// How long a small file may take.
    small: Duration,
    /// Ends a download.
    stop: Arc<AtomicBool>,
}

impl Net {
    /// Slow connections get as long as they need, but not one that has been silent for this long.
    fn new(silent: Duration, https: bool, stop: Arc<AtomicBool>) -> Res<Self> {
        let web = reqwest::blocking::Client::builder()
            .https_only(https)
            .connect_timeout(silent.min(Duration::from_secs(20)))
            // This is about each piece that comes, and not about all of it.
            .timeout(silent)
            .user_agent("Warble")
            .build()?;
        Ok(Self { web, small: silent, stop })
    }

    /// Gets a file of at most this size. What is there of it already stays, also if the line is cut again, and only the
    /// rest is asked for. So it comes in the end, however often that happens.
    fn save(&self, address: &str, most: u64, to: &Path) -> Res {
        let mut out = open_half(to)?;
        let mut stuck = 0;
        loop {
            let had = out.metadata()?.len();
            let Some(why) = self.more(address, most, &mut out)? else { return Ok(out.sync_all()?) };
            if self.stop.load(Ordering::Relaxed) {
                return Err(why);
            }
            // A hundredth of it is enough to go on with.
            stuck = if out.metadata()?.len() > had + most / 100 { 0 } else { stuck + 1 };
            if stuck >= STUCK {
                return Err(why);
            }
            log::info!("the download was cut off and goes on: {why}");
            std::thread::sleep(BREATH);
        }
    }

    /// Asks for what is missing. Returns why the line was cut, if it was. It is an error if asking again wouldn't help.
    fn more(&self, address: &str, most: u64, out: &mut std::fs::File) -> Res<Option<Box<Why>>> {
        use reqwest::{StatusCode, header};

        let mut have = out.metadata()?.len();
        if have >= most {
            // Whether it is the right one comes out later.
            return Ok(out.set_len(most).map(|()| None)?);
        }
        out.seek(SeekFrom::Start(have))?;
        let mut ask = self.web.get(address);
        if have > 0 {
            ask = ask.header(header::RANGE, format!("bytes={have}-"));
        }
        let from = ask_for(ask);
        while have < most {
            match self.next(&from) {
                Piece::Refused(e) if e.status() == Some(StatusCode::RANGE_NOT_SATISFIABLE) => {
                    out.set_len(0)?;
                    return Ok(Some("there is less of it than before".into()));
                }
                Piece::Refused(e) => return Err(e.into()),
                Piece::Comes(range) => {
                    if !range.is_some_and(|r| r.starts_with(&format!("bytes {have}-"))) {
                        out.set_len(0)?;
                        out.rewind()?;
                        have = 0;
                    }
                }
                Piece::Bytes(b) => {
                    let n = b.len().min(usize::try_from(most - have).unwrap_or(b.len()));
                    out.write_all(&b[..n])?;
                    have += n as u64;
                }
                Piece::End => break,
                Piece::Cut(e) => return Ok(Some(e)),
            }
        }
        Ok(None)
    }

    /// Waits for what comes next, but not if something else comes first.
    fn next(&self, from: &Receiver<Piece>) -> Piece {
        while !self.stop.load(Ordering::Relaxed) {
            match from.recv_timeout(Duration::from_millis(100)) {
                Ok(p) => return p,
                Err(RecvTimeoutError::Disconnected) => return Piece::Cut("the line was cut".into()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        Piece::Cut("something else comes first".into())
    }
}

/// Opens what there is of a download, or begins it. Not for appending: Windows lets nobody shorten a file that was opened
/// for that. One that can't be opened would be in the way of every other try, so it goes.
fn open_half(to: &Path) -> std::io::Result<std::fs::File> {
    let open = || std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(to);
    open().or_else(|e| {
        log::info!("the download begins anew: {e}");
        std::fs::remove_file(to)?;
        open()
    })
}

/// What comes from the web, one after the other.
enum Piece {
    /// The server has it, and sends this part of it if it isn't all.
    Comes(Option<String>),
    /// The server says no.
    Refused(reqwest::Error),
    Bytes(Vec<u8>),
    End,
    Cut(Box<Why>),
}

/// Asks on a thread of its own, which ends by itself once nobody listens or nothing comes.
fn ask_for(ask: reqwest::blocking::RequestBuilder) -> Receiver<Piece> {
    use reqwest::{StatusCode, header};

    let (to, pieces) = sync_channel(4);
    let run = move || {
        let mut from = match ask.send().map(reqwest::blocking::Response::error_for_status) {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return to.send(Piece::Refused(e)),
            Err(e) => return to.send(Piece::Cut(e.into())),
        };
        let range = from.headers().get(header::CONTENT_RANGE).filter(|_| from.status() == StatusCode::PARTIAL_CONTENT);
        to.send(Piece::Comes(range.and_then(|r| r.to_str().ok()).map(str::to_owned)))?;
        loop {
            let mut b = vec![0; 1 << 16];
            match from.read(&mut b) {
                Ok(0) => return to.send(Piece::End),
                Ok(n) => b.truncate(n),
                Err(e) => return to.send(Piece::Cut(e.into())),
            }
            to.send(Piece::Bytes(b))?;
        }
    };
    if let Err(e) = std::thread::Builder::new().name("update".into()).spawn(run) {
        log::warn!("nothing can be asked for: {e}");
    }
    pieces
}

type Why = dyn std::error::Error + Send + Sync;

/// Whether a website was refused because of the time that this computer says it is.
fn is_about_time(e: &Why) -> bool {
    let mut next: Option<&dyn std::error::Error> = Some(e);
    while let Some(e) = next {
        let t = e.to_string();
        if t.contains("certificate expired") || t.contains("certificate not valid yet") {
            return true;
        }
        next = e.source();
    }
    false
}

impl Web for Net {
    fn get(&self, address: &str, most: u64) -> Res<Vec<u8>> {
        let from = ask_for(self.web.get(address).timeout(self.small));
        let mut all = vec![];
        while (all.len() as u64) < most {
            match self.next(&from) {
                Piece::Comes(_) => {}
                Piece::Bytes(b) => all.extend(b),
                Piece::End => break,
                Piece::Refused(e) => return Err(e.into()),
                Piece::Cut(e) => return Err(e),
            }
        }
        all.truncate(usize::try_from(most)?);
        Ok(all)
    }
}

// ---- Velopack ----

/// Gives Velopack the files of one release, and nothing that isn't on its signed list.
#[derive(Clone)]
struct Source {
    of: Found,
    web: Net,
}

impl Source {
    /// Each folder has the same files, so the next one is asked if something is wrong with the one before.
    fn try_folders<T>(&self, get: impl Fn(&str) -> Res<T>) -> Result<T, velopack::Error> {
        let mut last = failed("there is no address for files");
        for folder in &self.of.folders {
            match get(folder) {
                Ok(t) => return Ok(t),
                Err(e) => last = failed(e),
            }
        }
        Err(last)
    }
}

fn failed(e: impl std::fmt::Display) -> velopack::Error {
    velopack::Error::Other(e.to_string())
}

impl UpdateSource for Source {
    fn get_release_feed(
        &self,
        channel: &str,
        _: &velopack::bundle::Manifest,
        _: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        let name = format!("releases.{channel}.json");
        let file = self.of.list.file(&name).map_err(failed)?;
        self.try_folders(|folder| {
            let text = self.web.text(&format!("{folder}/{name}"), LONGEST)?;
            if !file.is_bytes(text.as_bytes()) {
                return Err("the feed isn't what was signed".into());
            }
            Ok(serde_json::from_str(&text)?)
        })
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        to: &Path,
        _: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let file = self.of.list.file(&asset.FileName).map_err(failed)?;
        self.try_folders(|folder| {
            // What came before the line was cut stays, and the next try goes on from there.
            self.web.save(&format!("{folder}/{}", asset.FileName), asset.Size, to)?;
            file.is(to).inspect_err(|_| {
                let _ = std::fs::remove_file(to);
            })
        })
        .map_err(failed)
    }
}

/// Where this copy is, and where its packages go: on Linux into the data of this person, which nobody else can open.
/// Elsewhere every person has a folder for them already.
#[cfg(target_os = "linux")]
fn place(dir: &Path) -> Res<(Option<VelopackLocatorConfig>, PathBuf)> {
    use std::os::unix::fs::DirBuilderExt;

    let l = auto_locate_app_manifest(LocationContext::FromCurrentExe)?;
    let (bin, packages) = (l.get_current_bin_dir(), dir.join("updates"));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&packages)?;
    let place = VelopackLocatorConfig {
        RootAppDir: l.get_appimage_path(),
        UpdateExePath: l.get_update_path(),
        PackagesDir: packages.clone(),
        ManifestPath: bin.join("sq.version"),
        CurrentBinaryDir: bin,
        IsPortable: true,
    };
    Ok((Some(place), packages))
}

#[cfg(not(target_os = "linux"))]
fn place(_: &Path) -> Res<(Option<VelopackLocatorConfig>, PathBuf)> {
    Ok((None, auto_locate_app_manifest(LocationContext::FromCurrentExe)?.get_packages_dir()))
}

fn manager(of: Option<Source>, place: Option<VelopackLocatorConfig>) -> Res<UpdateManager> {
    let options = UpdateOptions { ExplicitChannel: Some(kind()), ..UpdateOptions::default() };
    Ok(match of {
        Some(s) => UpdateManager::new(s, Some(options), place)?,
        None => UpdateManager::new(velopack::sources::NoneSource {}, Some(options), place)?,
    })
}

/// The folder in which something is put in the place of this copy. On Windows it holds nothing else.
fn around() -> Option<PathBuf> {
    let l = auto_locate_app_manifest(LocationContext::FromCurrentExe).ok()?;
    #[cfg(windows)]
    return Some(l.get_root_dir());
    #[cfg(target_os = "linux")]
    let own = l.get_appimage_path();
    #[cfg(target_os = "macos")]
    let own = l.get_root_dir();
    #[cfg(not(windows))]
    own.parent().map(Path::to_owned)
}

/// Whether this copy can be replaced where it is. If not, the installer would only find out once Warble has ended, and
/// start the same version again.
fn may_replace() -> bool {
    around().is_none_or(|p| may_write(&p))
}

pub fn may_write(dir: &Path) -> bool {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};

    let probe = dir.join(format!(".warble-{}", std::process::id()));
    let r = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe);
    if r.is_ok() {
        let _ = std::fs::remove_file(&probe);
    }
    !r.is_err_and(|e| matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem))
}

/// Whether there is too little space to unpack this package and to put the new version beside the old one.
fn is_full(package: &Path) -> bool {
    let need = std::fs::metadata(package).map_or(0, |m| m.len() * 3);
    package.parent().is_some_and(|p| lacks(p, need))
}

/// Whether there is less space than this, where the packages are or where this copy lies.
fn lacks(packages: &Path, need: u64) -> bool {
    let places = [Some(packages.to_owned()), around()];
    places.into_iter().flatten().any(|p| fs4::available_space(p).is_ok_and(|n| n < need))
}

/// What stays beside the package that waits to be installed.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    /// Also the package of the version that runs.
    #[cfg_attr(not(windows), allow(dead_code))]
    Own,
    /// Downloads that were cut off, because the next try goes on with them.
    Halves,
    /// The space is needed.
    Nothing,
}

/// Takes away what is left of downloads and of installed versions. The package that waits to be installed stays. On Windows
/// and macOS, another Warble of this person with other data may be using the same folder.
fn tidy(dir: &Path, ready: Option<&List>, keep: Keep) {
    let Ok((_, packages)) = place(dir) else { return };
    let own = Version::parse(VERSION).ok();
    for f in std::fs::read_dir(&packages).into_iter().flatten().flatten() {
        let age = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
        let (name, next) = (f.file_name(), ready.map(|l| &l.version));
        if is_left(&name.to_string_lossy(), age.unwrap_or_default(), own.as_ref(), keep, next) {
            let _ = std::fs::remove_file(f.path()).inspect_err(|e| log::info!("an old package stays: {e}"));
        }
    }
    // An installer that was stopped halfway leaves what it had unpacked. One may be at work right now.
    for f in std::fs::read_dir(packages.join("VelopackTemp")).into_iter().flatten().flatten() {
        let long = |m: std::fs::Metadata| m.modified().ok()?.elapsed().ok();
        if f.metadata().ok().and_then(long).is_some_and(|t| t > Duration::from_hours(24)) {
            let _ = std::fs::remove_dir_all(f.path()).inspect_err(|e| log::info!("what was unpacked stays: {e}"));
        }
    }
}

/// Takes away what an installer or a trial that was ended halfway had unpacked, which can be two whole versions. Nothing is there to
/// bring back any more, because this version runs, and the lock shows that no other installer is at work.
#[cfg(not(target_os = "linux"))]
fn sweep() {
    let Ok(here) = auto_locate_app_manifest(LocationContext::FromCurrentExe) else { return };
    let left =
        |to: PathBuf| std::fs::read_dir(to).into_iter().flatten().flatten().filter(is_unpacked).collect::<Vec<_>>();
    let to = here.get_packages_dir().join("VelopackTemp");
    if left(to.clone()).is_empty() {
        return;
    }
    let Ok(_mine) = here.try_get_exclusive_lock() else { return };
    for f in left(to) {
        match std::fs::remove_dir_all(f.path()) {
            Ok(()) => log::info!("what an update had unpacked is gone"),
            Err(e) => log::info!("what was unpacked stays: {e}"),
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn is_unpacked(f: &std::fs::DirEntry) -> bool {
    let name = f.file_name();
    let name = name.to_string_lossy();
    #[cfg(windows)]
    if super::trial::is_left(&name) {
        return true;
    }
    name.starts_with("tmp_")
}

/// The `AppImage` is never unpacked.
#[cfg(target_os = "linux")]
fn sweep() {}

/// What an `AppImage` that is tried is called until that is done.
const TRIED: &str = "trial-";
/// How long something that another copy may be waiting for stays.
const OTHERS: Duration = Duration::from_hours(30 * 24);
/// The same for a download that was cut off.
const HALF: Duration = Duration::from_hours(7 * 24);

fn is_left(name: &str, age: Duration, own: Option<&Version>, keep: Keep, next: Option<&Version>) -> bool {
    // Nobody else uses this folder on Linux, and no trial is under way while this copy clears up.
    if cfg!(target_os = "linux") && name.starts_with(TRIED) {
        return true;
    }
    let half = name.strip_suffix(".partial");
    // A download that goes on was written to a moment ago.
    if half.is_some() && age <= SILENT * 2 {
        return false;
    }
    let Some(name) = half.or_else(|| name.strip_suffix(".nupkg")) else { return false };
    let version = name.strip_prefix(super::APP_ID).and_then(|n| n.strip_prefix('-'));
    let version = version.and_then(|n| n.strip_suffix("-full")?.strip_suffix(&kind())?.strip_suffix('-'));
    let Some(version) = version.and_then(|v| Version::parse(v).ok()) else { return true };
    if half.is_some() {
        // The next try goes on with it, unless the space is needed.
        return keep == Keep::Nothing || Some(&version) <= next.max(own) || age > HALF;
    }
    if next == Some(&version) {
        return false;
    }
    if own == Some(&version) {
        return keep != Keep::Own;
    }
    // One that is newer than what is ready here, or than this version, may be ready for another copy.
    Some(&version) < next.or(own) || age > OTHERS
}

/// Whether another program has one of Warble's files open, which would only come out once Warble has ended. It may be a
/// virus scanner that is done in a moment.
#[cfg(windows)]
fn is_held(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;

    const IN_USE: i32 = 32;
    let any = || {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).any(|p| {
            // Programs that run are ended by the installer.
            let is_program =
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
            let alone = || std::fs::OpenOptions::new().read(true).share_mode(0).open(&p);
            !is_program && p.is_file() && alone().is_err_and(|e| e.raw_os_error() == Some(IN_USE))
        })
    };
    (0..4).all(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        any()
    })
}

#[cfg(not(windows))]
fn is_held(_: &Path) -> bool {
    false
}

/// Downloads a release and checks what comes out of it. Returns false if this copy doesn't replace itself, as when it was
/// installed as a `.deb`.
fn fetch(dir: &Path, f: &Found, web: Net, book: &mut Book) -> Result<bool, Stop> {
    #[cfg(any(windows, target_os = "linux"))]
    let hurry = web.stop.clone();
    let from = Source { of: f.clone(), web };
    let (m, packages) = match place(dir).and_then(|(p, to)| Ok((manager(Some(from.clone()), p)?, to))) {
        Ok(m) => m,
        Err(e) => {
            log::info!("this copy isn't updated by itself: {e}");
            return Ok(false);
        }
    };
    let stop = |why, e: &dyn std::fmt::Display| {
        log::warn!("version {} can't be downloaded: {e}", f.list.version);
        Err(why)
    };
    if !may_replace() {
        return stop(Stop::Shut, &"nothing may be changed in the folder of this copy");
    }
    let r = match download(&m, &from, &packages, dir, f, book) {
        Ok(Ok(at)) => {
            #[cfg(any(windows, target_os = "linux"))]
            let r = match tried(&at, &f.list, &hurry) {
                Some(Trial::Fails { answers }) if !(answers && book.insists(when::now())) => {
                    stop(Stop::Unfit, &"it doesn't run on this computer")
                }
                None => stop(Stop::Other, &"a restart comes first"),
                Some(Trial::Runs(v)) => {
                    book.set_runs(&v);
                    Ok(true)
                }
                Some(_) => Ok(true),
            };
            #[cfg(not(any(windows, target_os = "linux")))]
            let r = Ok(true);
            // Also if it isn't used, it stays, so that the next try doesn't download it again.
            match mark(&at, r.is_ok()) {
                Err(e) if r.is_ok() => stop(Stop::Other, &e),
                _ => r,
            }
        }
        Ok(Err(need)) => stop(Stop::Full, &format!("it takes {need} bytes")),
        // Something else may have filled the disk meanwhile.
        Err(e) if lacks(&packages, 1 << 20) => {
            // Half of it may be what fills the disk.
            for f in std::fs::read_dir(&packages).into_iter().flatten().flatten().map(|f| f.path()) {
                if f.extension().is_some_and(|e| e == HALF_NAME) {
                    let _ = std::fs::remove_file(f);
                }
            }
            stop(Stop::Full, &e)
        }
        Err(e) => stop(Stop::Other, &e),
    };
    #[cfg(windows)]
    if r == Ok(true)
        && let Err(e) = whole(dir, &f.list).and_then(|(.., p)| renew_installer(&p))
    {
        log::warn!("the installer stays as it is: {e}");
    }
    r
}

/// Takes the program that installs updates from this package, which runs here. That program is whole at every moment.
#[cfg(windows)]
fn renew_installer(package: &Path) -> Res {
    let to = auto_locate_app_manifest(LocationContext::FromCurrentExe)?.get_update_path();
    let new = to.with_extension("new");
    let write = || -> Res {
        velopack::bundle::load_bundle_from_file(package)?
            .extract_zip_predicate_to_path(|n| n.ends_with("Squirrel.exe"), &new)?;
        std::fs::File::options().write(true).open(&new)?.sync_all()?;
        Ok(std::fs::rename(&new, &to)?)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}

/// Returns where the package is, or how much space it takes if there is less than that.
fn download(
    m: &UpdateManager,
    from: &Source,
    packages: &Path,
    dir: &Path,
    f: &Found,
    book: &Book,
) -> Res<Result<PathBuf, u64>> {
    let UpdateCheck::UpdateAvailable(u) = m.check_for_updates()? else {
        return Err("the release has nothing for this computer".into());
    };
    let name = &u.TargetFullRelease.FileName;
    let file = f.list.file(name)?;
    // The package, and what it takes to install it. Nobody is to lose their last space to an update.
    // If that kept it out for days, the space may be counted wrong, so the download only needs a little more than itself.
    let need = u.TargetFullRelease.Size * if book.insists(when::now()) { 2 } else { 4 };
    if lacks(packages, need) {
        tidy(dir, book.ready().as_ref(), Keep::Nothing);
        if lacks(packages, need) {
            return Ok(Err(need));
        }
    }
    // Another copy, or the installer, may be using this folder.
    let here = match place(dir)?.0 {
        Some(p) => VelopackLocator::new(&p)?,
        None => auto_locate_app_manifest(LocationContext::FromCurrentExe)?,
    };
    let _mine = here.try_get_exclusive_lock()?;
    let at = load(packages, name, |to| Ok(from.download_release_entry(&u.TargetFullRelease, to, None)?))?;
    file.is(&at).inspect_err(|_| {
        let _ = std::fs::remove_file(&at);
    })?;
    Ok(Ok(at))
}

/// Gets a package, unless it is here already, and returns where it is. Velopack's own download would take away all others.
/// At each start, it also takes away every whole package but the newest. So a new one keeps the name of half a download
/// until it has been tried. Otherwise the one that is ready would be gone, even if the new one doesn't run.
fn load(packages: &Path, name: &str, get: impl FnOnce(&Path) -> Res) -> Res<PathBuf> {
    let to = packages.join(name);
    if to.exists() {
        return Ok(to);
    }
    let half = to.with_extension(HALF_NAME);
    get(&half)?;
    Ok(half)
}

/// Gives a package the name of a whole one, or takes that from one that isn't to be used.
fn mark(at: &Path, good: bool) -> std::io::Result<()> {
    let to = at.with_extension(if good { "nupkg" } else { HALF_NAME });
    // Another copy that uses the same folder may have been faster.
    if at == to { Ok(()) } else { std::fs::rename(at, &to).or_else(|e| if to.exists() { Ok(()) } else { Err(e) }) }
}

/// The ending of a package that isn't here yet, or wasn't tried yet.
const HALF_NAME: &str = "partial";

/// Starts the installer, which waits until this program ends, unless it is clear already that it can't work. What isn't as
/// it was signed any more goes away, so that it is downloaded again.
fn install(dir: &Path, book: &mut Book, l: &List, args: &[String]) -> Result<(), Stop> {
    let warn = |e: &dyn std::fmt::Display| log::warn!("the update can't be installed: {e}");
    let found = package(dir, l).inspect_err(|e| warn(e));
    let (runs, passes) = (book.runs(&l.version), book.insists(when::now()));
    let r = match &found {
        Err(_) => Err(Stop::Other),
        Ok(_) if !may_replace() => Err(Stop::Shut),
        Ok((_, path)) if !passes && is_full(path) => Err(Stop::Full),
        Ok(_) if !passes && super::login::exe().is_some_and(|e| e.parent().is_some_and(is_held)) => {
            log::info!("another program has one of Warble's files open");
            Err(Stop::Held)
        }
        Ok((name, path)) => {
            apply(dir, l, (name, path), args, (runs, passes)).inspect_err(|e| warn(e)).map_err(|_| Stop::Other)
        }
    };
    if found.is_err() || r == Err(Stop::Shut) {
        book.drop_ready();
    }
    if matches!(r, Err(Stop::Full | Stop::Held)) {
        book.kept_out(when::now());
    }
    r
}

/// The package of this release that was downloaded, which is checked once more.
fn package(dir: &Path, l: &List) -> Res<(String, PathBuf)> {
    let (name, file, path) = whole(dir, l)?;
    file.is(&path).inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })?;
    Ok((name.clone(), path))
}

/// What the package of this release for this kind of computer is called, what was signed, and where it is once it is here.
fn whole<'a>(dir: &Path, l: &'a List) -> Res<(&'a String, &'a File, PathBuf)> {
    let end = format!("-{}-full.nupkg", kind());
    let start = format!("{}-{}-", super::APP_ID, l.version);
    let (name, file) = l
        .files
        .iter()
        .find(|(n, _)| n.starts_with(&start) && n.ends_with(&end))
        .ok_or("the release has nothing for this computer")?;
    Ok((name, file, place(dir)?.1.join(name)))
}

/// What `finish` does.
#[cfg(target_os = "linux")]
struct Swap {
    package: PathBuf,
    /// The signed files of the release.
    files: Vec<File>,
    version: Version,
    /// It was started once already, so that nobody has to wait for that now.
    runs: bool,
    /// It was kept out for long enough, so a trial that fails doesn't stop it any more.
    passes: bool,
    to: PathBuf,
    args: Vec<String>,
}

#[cfg(target_os = "linux")]
static NEXT: std::sync::Mutex<Option<Swap>> = std::sync::Mutex::new(None);

#[cfg(target_os = "linux")]
fn apply(_: &Path, l: &List, (_, package): (&str, &Path), args: &[String], (runs, passes): (bool, bool)) -> Res {
    let files = images(l);
    let (package, version) = (package.to_owned(), l.version.clone());
    let next = Swap { package, files, version, runs, passes, to: image()?, args: args.to_vec() };
    *NEXT.lock().map_err(|_| "it is being installed already")? = Some(next);
    Ok(())
}

#[cfg(target_os = "linux")]
const IMAGE: &str = ".AppImage";

/// The file that this copy runs from, and not a link to it.
#[cfg(target_os = "linux")]
fn image() -> Res<PathBuf> {
    Ok(auto_locate_app_manifest(LocationContext::FromCurrentExe)?.get_appimage_path().canonicalize()?)
}

/// Where the new version is until it is whole.
#[cfg(target_os = "linux")]
fn beside(to: &Path) -> PathBuf {
    to.with_file_name(format!(".{}.new", to.file_name().unwrap_or_default().to_string_lossy()))
}

/// Keeps other copies that run from the same `AppImage` from replacing it at the same time. Some disks know no locks, and
/// there it goes on without one.
#[cfg(target_os = "linux")]
fn alone(to: &Path) -> Res<std::fs::File> {
    let f = std::fs::File::open(to)?;
    match f.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => Err("another copy is replacing it right now".into()),
        _ => Ok(f),
    }
}

/// What comes of starting a version only to ask which one it is.
#[cfg(any(windows, target_os = "linux"))]
#[derive(Debug, PartialEq)]
pub enum Trial {
    Runs(Version),
    /// It ended by itself, and not as it should. If it only answers in another way than expected, this version may be wrong
    /// about that. If it crashed, or the system couldn't load it or doesn't let it run, it would leave nobody a Warble that
    /// starts.
    Fails {
        answers: bool,
    },
    /// It was too slow, or something else was in the way. That says nothing about it.
    Unclear,
}

/// The signed files of a release that can be its `AppImage`.
#[cfg(target_os = "linux")]
fn images(l: &List) -> Vec<File> {
    l.files.iter().filter(|(n, _)| n.ends_with(IMAGE)).map(|(_, f)| f.clone()).collect()
}

#[cfg(windows)]
fn tried(package: &Path, l: &List, stop: &AtomicBool) -> Option<Trial> {
    super::trial::of(package, &l.version, stop)
}

#[cfg(target_os = "linux")]
fn tried(package: &Path, l: &List, stop: &AtomicBool) -> Option<Trial> {
    tried_from(package, &images(l), &l.version, &image().ok()?, stop)
}

/// Tries the `AppImage` in this package while nobody waits for it. It only fails if this one, `own`, runs here. With
/// `stop`, someone wants to restart now, and nothing is known.
#[cfg(target_os = "linux")]
fn tried_from(package: &Path, files: &[File], v: &Version, own: &Path, stop: &AtomicBool) -> Option<Trial> {
    use std::os::unix::fs::PermissionsExt;

    // If Warble is ended in between, this goes like a download that was cut off.
    let new = package.with_file_name(format!("{TRIED}{}.partial", std::process::id()));
    let unpack = || -> Res {
        let _ = std::fs::remove_file(&new);
        velopack::bundle::load_bundle_from_file(package)?
            .extract_zip_predicate_to_path(|n| n.ends_with(IMAGE), &new)?;
        if !files.iter().any(|f| f.is(&new).is_ok()) {
            return Err("it isn't what was signed".into());
        }
        Ok(std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o700))?)
    };
    let t = unpack().map_or_else(
        |e| {
            log::info!("version {v} can't be tried: {e}");
            Trial::Unclear
        },
        |()| try_out(&new, TRIAL, stop),
    );
    let _ = std::fs::remove_file(&new);
    let t = match t {
        // It says that it is another one.
        Trial::Runs(r) if r != *v => Trial::Fails { answers: true },
        t => t,
    };
    let fair = !matches!(t, Trial::Fails { .. }) || matches!(try_out(own, TRIAL, stop), Trial::Runs(_));
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    Some(if fair { t } else { Trial::Unclear })
}

#[cfg(target_os = "linux")]
fn try_out(image: &Path, most: Duration, stop: &AtomicBool) -> Trial {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, Stdio};

    let mut c = Command::new(image);
    c.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    // It may want to say why it can't start. Nobody is to see that, because this one goes on.
    for v in ["DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"] {
        c.env_remove(v);
    }
    let own = rustix::process::getpid();
    let bind = move || {
        // The system ends it together with this one, also if that crashes or is ended.
        rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))?;
        if rustix::process::getppid() == Some(own) { Ok(()) } else { Err(rustix::io::Errno::SRCH.into()) }
    };
    // SAFETY: it only makes two calls to the system, which are allowed between the start of a program and its first step.
    unsafe { c.pre_exec(bind) };
    let until = Instant::now() + most;
    let started = loop {
        match c.spawn() {
            // Another program that this one just started still has the file open for a moment.
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            r => break r,
        }
    };
    let mut child = match started {
        Ok(c) => c,
        Err(e) => {
            log::info!("{} can't be tried: {e}", image.display());
            // It is for another kind of computer.
            let never = e.raw_os_error() == Some(rustix::io::Errno::NOEXEC.raw_os_error());
            return if never { Trial::Fails { answers: false } } else { Trial::Unclear };
        }
    };
    let ended = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < until && !stop.load(Ordering::Relaxed) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                if let Some(all) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw) {
                    let _ = rustix::process::kill_process_group(all, rustix::process::Signal::KILL);
                }
                let _ = child.wait();
                log::info!("{} took too long to say its version", image.display());
                return Trial::Unclear;
            }
        }
    };
    // The system ends programs like that when memory runs out.
    if ended.signal() == Some(rustix::process::Signal::KILL.as_raw()) {
        return Trial::Unclear;
    }
    let mut said = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(4096).read_to_string(&mut said);
    }
    match said.split_whitespace().find_map(|w| Version::parse(w).ok()) {
        Some(v) if ended.success() => Trial::Runs(v),
        // A signal has no code. From 126 on, a library is missing or a shell tells of a signal, and 101 is a panic.
        _ => Trial::Fails { answers: ended.code().is_some_and(|c| c < 126 && c != 101) },
    }
}

/// How long a new version may take to say which one it is.
#[cfg(target_os = "linux")]
const TRIAL: Duration = Duration::from_secs(30);
/// The same for the version that was there before, while nothing is on the screen.
#[cfg(target_os = "linux")]
const GLANCE: Duration = Duration::from_secs(5);

/// Puts the `AppImage` of this package in the place of the one that is there. It is written beside that one and only takes
/// its name once all of it is on the disk and it has run once, so there is a whole one at every moment. With `runs`, it did
/// that right after the download.
#[cfg(target_os = "linux")]
fn swap(package: &Path, files: &[File], version: &Version, to: &Path, runs: bool, passes: bool) -> Res {
    let _mine = alone(to)?;
    let go = AtomicBool::new(false);
    let here = try_out(to, if runs { GLANCE } else { TRIAL }, &go);
    if matches!(&here, Trial::Runs(h) if h >= version) {
        // Another copy that runs from the same file was faster.
        return Ok(());
    }
    let new = beside(to);
    let _ = std::fs::remove_file(&new);
    let write = || -> Res {
        let all = velopack::bundle::load_bundle_from_file(package)?;
        all.extract_zip_predicate_to_path(|n| n.ends_with(IMAGE), &new)?;
        if !files.iter().any(|f| f.is(&new).is_ok()) {
            return Err("it isn't what was signed".into());
        }
        std::fs::set_permissions(&new, std::fs::metadata(to)?.permissions())?;
        std::fs::File::open(&new)?.sync_all()?;
        // Only a clear failure counts. If the old one can't be tried either, that isn't the new one's fault.
        if !runs && matches!(here, Trial::Runs(_)) {
            match try_out(&new, TRIAL, &go) {
                Trial::Runs(v) if v != *version && !passes => return Err(format!("it says that it is {v}").into()),
                Trial::Fails { answers } if !(answers && passes) => {
                    return Err("it doesn't run on this computer".into());
                }
                _ => {}
            }
        }
        Ok(std::fs::rename(&new, to)?)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })?;
    // Its name is only safe from a power cut once the folder is on the disk, too. Until then the old one is there.
    if let Some(Err(e)) = to.parent().map(|p| std::fs::File::open(p).and_then(|f| f.sync_all())) {
        log::info!("the folder of the update can't be synced: {e}");
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn apply(dir: &Path, l: &List, (name, _): (&str, &Path), args: &[String], _: (bool, bool)) -> Res {
    let asset = VelopackAsset {
        PackageId: super::APP_ID.into(),
        Version: l.version.to_string(),
        Type: "Full".into(),
        FileName: name.to_owned(),
        ..VelopackAsset::default()
    };
    #[cfg(windows)]
    super::rescue::prepare();
    let m = manager(None, place(dir)?.0)?;
    #[cfg(target_os = "macos")]
    super::secret::hand_over(dir, &asset.Version);
    let r = m.wait_exit_then_apply_updates(&asset, true, true, args);
    #[cfg(target_os = "macos")]
    if r.is_err() {
        super::secret::take_back();
    }
    Ok(r?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_system_has_a_version() {
        let s = super::super::system();
        assert!(!s.name.is_empty() && s.version.starts_with(|c: char| c.is_ascii_digit()), "{s:?}");
    }

    #[test]
    fn what_is_left_of_updates() {
        let v = |t: &str| Version::parse(t).unwrap();
        let name = |v: &str| format!("{}-{v}-{}-full.nupkg", super::super::APP_ID, kind());
        let (own, next, now) = (v("1.0.0"), v("1.1.0"), Duration::ZERO);
        for (file, goes) in [
            (name("0.9.0"), true),
            (name("1.0.0"), true),
            (name("1.0.5"), true),
            (name("1.1.0"), false),
            // Another copy has just got it.
            (name("1.2.0"), false),
            ("something.nupkg".into(), true),
            (".velopack_lock".into(), false),
        ] {
            assert_eq!(is_left(&file, now, Some(&own), Keep::Halves, Some(&next)), goes, "{file}");
        }
        assert!(!is_left(&name("1.0.0"), now, Some(&own), Keep::Own, Some(&next)), "it may still be needed");
        // A start of this copy doesn't take away what another one is about to install, or is downloading.
        assert!(!is_left(&name("1.1.0"), now, Some(&own), Keep::Halves, None));
        assert!(is_left(&name("1.1.0"), OTHERS * 2, Some(&own), Keep::Halves, None), "nobody waits for that long");
        let partial = name("1.1.0").replace(".nupkg", ".partial");
        assert_eq!(is_left("trial-7.partial", now, Some(&own), Keep::Halves, None), cfg!(target_os = "linux"));
        assert!(!is_left(&partial, Duration::from_secs(20), Some(&own), Keep::Halves, None));
        assert!(
            !is_left(&partial, Duration::from_hours(1), Some(&own), Keep::Halves, None),
            "the next try goes on with it"
        );
        assert!(
            is_left(&partial, Duration::from_hours(1), Some(&own), Keep::Nothing, None),
            "unless the space is needed"
        );
        assert!(
            is_left(&partial, Duration::from_hours(1), Some(&own), Keep::Halves, Some(&next)),
            "a whole one is here"
        );
        assert!(is_left(&partial, HALF * 2, Some(&own), Keep::Halves, None));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_another_program_has_open() {
        let dir = std::env::temp_dir().join(format!("warble-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("LICENSE"), "text").unwrap();
        assert!(!is_held(&dir));
        let open = std::fs::File::open(dir.join("LICENSE")).unwrap();
        assert!(is_held(&dir));
        drop(open);
        assert!(!is_held(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_slow_download_goes_on_and_a_silent_one_ends() {
        let dir = std::env::temp_dir().join(format!("warble-slow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let web = Net::new(Duration::from_millis(600), false, Arc::default()).unwrap();
        // How many bytes come, one every tenth of a second, out of twelve.
        let get = |come: usize| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let to = format!("http://{}/file", l.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let mut s = l.accept().unwrap().0;
                let _ = s.read(&mut [0; 4096]).unwrap();
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n").unwrap();
                for _ in 0..come {
                    s.write_all(b"x").unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                }
                // Until the other side hangs up.
                let _ = s.read(&mut [0; 1]);
            });
            let r = web.save(&to, 100, &dir.join("file"));
            drop(server);
            r.map(|()| std::fs::read(dir.join("file")).unwrap())
        };
        assert_eq!(get(12).unwrap(), b"xxxxxxxxxxxx");
        let began = Instant::now();
        assert!(get(5).is_err());
        // It asks a few more times.
        assert!(began.elapsed() < Duration::from_secs(20));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A server for one file. Each answer ends after `cut` bytes of it. It also says what was asked for.
    fn cuts(file: Vec<u8>, cut: usize, ranges: bool) -> (String, Receiver<usize>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = format!("http://{}/file", l.local_addr().unwrap());
        let (tell, asked) = channel();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut b = [0; 4096];
                let n = s.read(&mut b).unwrap_or(0);
                let ask = String::from_utf8_lossy(&b[..n]).to_lowercase();
                let at = ask.split_once("range: bytes=").and_then(|(_, r)| r.split_once('-')?.0.parse().ok());
                let at: usize = at.unwrap_or(0);
                if tell.send(at).is_err() {
                    return;
                }
                let (at, all) = (if ranges { at } else { 0 }, file.len());
                let head = match at {
                    0 => format!("HTTP/1.1 200 OK\r\nContent-Length: {all}\r\n\r\n"),
                    _ => format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {at}-{}/{all}\r\nContent-Length: {}\r\n\r\n",
                        all - 1,
                        all - at
                    ),
                };
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&file[at..(at + cut).min(all)]);
            }
        });
        (to, asked)
    }

    #[test]
    fn a_download_goes_on_where_it_was_cut_off() {
        let dir = std::env::temp_dir().join(format!("warble-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (to, file) = (dir.join("a.partial"), (0..100_000_u32).map(|i| (i % 251) as u8).collect::<Vec<_>>());
        let most = file.len() as u64;
        let web = Net::new(Duration::from_secs(5), false, Arc::default()).unwrap();
        let (from, asked) = cuts(file.clone(), 60_000, true);
        web.save(&from, most, &to).unwrap();
        assert!(std::fs::read(&to).unwrap() == file);
        assert_eq!(asked.try_iter().collect::<Vec<_>>(), [0, 60_000]);

        // So does one from an earlier start, and one from a server that always begins anew is whole, too.
        std::fs::write(&to, &file[..30_000]).unwrap();
        web.save(&from, most, &to).unwrap();
        assert!(std::fs::read(&to).unwrap() == file);
        std::fs::write(&to, &file[..30_000]).unwrap();
        web.save(&cuts(file.clone(), 100_000, false).0, most, &to).unwrap();
        assert!(std::fs::read(&to).unwrap() == file);
        // One that can't be opened doesn't stop all that come after it.
        std::fs::write(&to, &file[..30_000]).unwrap();
        let may = std::fs::metadata(&to).unwrap().permissions();
        let mut less = may.clone();
        less.set_readonly(true);
        std::fs::set_permissions(&to, less).unwrap();
        web.save(&from, most, &to).unwrap();
        std::fs::set_permissions(&to, may).unwrap();
        assert!(std::fs::read(&to).unwrap() == file);
        // What is longer than it should be is cut, and what it is comes out later.
        std::fs::write(&to, vec![1; 200_000]).unwrap();
        web.save(&from, most, &to).unwrap();
        assert_eq!(std::fs::metadata(&to).unwrap().len(), most);

        // It gives up if nothing comes, and what is there stays.
        std::fs::write(&to, &file[..30_000]).unwrap();
        let (from, asked) = cuts(file, 10, true);
        assert!(web.save(&from, most, &to).is_err());
        assert_eq!(asked.try_iter().collect::<Vec<_>>(), [30_000, 30_010, 30_020]);
        // Someone wants to restart, and that doesn't wait for a server that says nothing.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (to_silent, stop) = (format!("http://{}/file", silent.local_addr().unwrap()), web.stop.clone());
        let began = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
        });
        assert!(web.save(&to_silent, most, &to).is_err() && began.elapsed() < Duration::from_secs(2));
        assert!(web.get(&to_silent, most).is_err() && began.elapsed() < Duration::from_secs(2));
        web.stop.store(true, Ordering::Relaxed);
        assert!(web.save(&from, most, &to).is_err());
        assert_eq!(std::fs::metadata(&to).unwrap().len(), 30_030);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_is_ready_stays_while_the_next_one_comes() {
        let dir = std::env::temp_dir().join(format!("warble-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (ready, next) = (dir.join("a-1.1.0-full.nupkg"), dir.join("a-1.2.0-full.nupkg"));
        std::fs::write(&ready, "ready").unwrap();
        let name = "a-1.2.0-full.nupkg";
        let cut = |to: &Path| -> Res {
            std::fs::write(to, "ha")?;
            Err("the line was cut".into())
        };
        assert!(load(&dir, name, cut).is_err());
        let half = dir.join("a-1.2.0-full.partial");
        assert!(!next.exists() && half.exists());
        // It only looks like a whole one once it has been tried.
        assert_eq!(load(&dir, name, |to| Ok(std::fs::write(to, "whole")?)).unwrap(), half);
        mark(&half, false).unwrap();
        assert!(!next.exists() && half.exists());
        mark(&half, true).unwrap();
        assert!(std::fs::read(&next).unwrap() == b"whole" && !half.exists());
        assert_eq!(load(&dir, name, |_| Err("it is here already".into())).unwrap(), next);
        mark(&half, true).expect("another copy was faster");
        mark(&next, true).unwrap();
        assert!(next.exists());
        // It was whole, but it doesn't run.
        mark(&next, false).unwrap();
        assert!(!next.exists() && half.exists());
        assert_eq!(std::fs::read(&ready).unwrap(), b"ready");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// This test starts itself once more, and that one is ended in the middle of a trial.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_trial_ends_with_warble() {
        const DIR: &str = "WARBLE_TEST_TRIAL";
        if let Some(dir) = std::env::var_os(DIR) {
            try_out(&Path::new(&dir).join("long"), Duration::from_mins(1), &AtomicBool::new(false));
            return;
        }
        let dir = std::env::temp_dir().join(format!("warble-bound-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (long, number) = (dir.join("long"), dir.join("number"));
        std::fs::write(&long, format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 60\n", number.display())).unwrap();
        std::fs::set_permissions(&long, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "os::update::tests::a_trial_ends_with_warble"])
            .env(DIR, &dir)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let soon = |is: &dyn Fn() -> bool| {
            (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                is()
            })
        };
        let id = || std::fs::read_to_string(&number).ok()?.trim().parse::<u32>().ok();
        assert!(soon(&|| id().is_some()));
        // One that has ended may stay in the list until the system takes it out.
        let runs = || {
            let about = std::fs::read_to_string(format!("/proc/{}/stat", id().unwrap())).unwrap_or_default();
            about.rsplit_once(") ").is_some_and(|(_, s)| !s.starts_with(['Z', 'X']))
        };
        assert!(runs());
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(soon(&|| !runs()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_new_version_has_to_run_here() {
        let dir = std::env::temp_dir().join(format!("warble-runs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (package, to) = (dir.join("a.nupkg"), dir.join("Warble.AppImage"));
        let says = |v: &str| format!("#!/bin/sh\necho Warble {v}\n").into_bytes();
        let fails = b"#!/bin/sh\necho Warble 1.1.0\nexit 127\n".to_vec();
        let signed = |b: &[u8]| [File { sha256: warble_crypto::hex(&<sha2::Sha256 as sha2::Digest>::digest(b)) }];
        // The old one, the new one, and whether that takes its place.
        for (old, new, goes) in [
            (says("1.0.0"), says("1.1.0"), true),
            (says("1.0.0"), fails.clone(), false),
            // Another copy has put a newer one there, or the same.
            (says("1.2.0"), says("1.1.0"), false),
            // Nothing can be tried here, which isn't the new one's fault.
            (b"junk".to_vec(), fails, true),
            // It is for another kind of computer.
            (says("1.0.0"), b"junk".to_vec(), false),
            // It was ended from outside, which says nothing about it.
            (says("1.0.0"), b"#!/bin/sh\nkill -9 $$\n".to_vec(), true),
            (says("1.0.0"), says("1.3.0"), false),
        ] {
            std::fs::write(&to, &old).unwrap();
            std::fs::set_permissions(&to, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
            pack(&package, &new);
            let _ = swap(&package, &signed(&new), &Version::new(1, 1, 0), &to, false, false);
            assert!(std::fs::read(&to).unwrap() == if goes { new } else { old });
            assert!(!beside(&to).exists());
        }
        // It was kept out for days, so only one that can't start at all stays out.
        for (new, goes) in
            [("exit 1", true), ("echo Warble 1.3.0", true), ("exit 127", false), ("kill -SEGV $$", false)]
        {
            let (old, new) = (says("1.0.0"), format!("#!/bin/sh\n{new}\n").into_bytes());
            std::fs::write(&to, &old).unwrap();
            pack(&package, &new);
            let _ = swap(&package, &signed(&new), &Version::new(1, 1, 0), &to, false, true);
            assert!(std::fs::read(&to).unwrap() == if goes { new } else { old });
        }
        // The same right after the download, where nothing changes yet and nothing stays behind.
        let (v, go) = (Version::new(1, 1, 0), AtomicBool::new(false));
        for (old, new, is) in [
            (says("1.0.0"), says("1.1.0"), Trial::Runs(v.clone())),
            (says("1.0.0"), says("1.3.0"), Trial::Fails { answers: true }),
            (says("1.0.0"), b"junk".to_vec(), Trial::Fails { answers: false }),
            // Nothing can be tried here.
            (b"junk".to_vec(), b"junk".to_vec(), Trial::Unclear),
        ] {
            std::fs::write(&to, &old).unwrap();
            pack(&package, &new);
            assert_eq!(tried_from(&package, &signed(&new), &v, &to, &go), Some(is));
            assert_eq!(tried_from(&package, &[], &v, &to, &go), Some(Trial::Unclear), "it isn't what was signed");
            assert_eq!(tried_from(&package, &signed(&new), &v, &to, &AtomicBool::new(true)), None);
            assert!(std::fs::read(&to).unwrap() == old);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        }
        // What ran then goes in without another trial. Here it wouldn't pass one.
        let new = b"#!/bin/sh\nexit 1\n".to_vec();
        std::fs::write(&to, says("1.0.0")).unwrap();
        pack(&package, &new);
        swap(&package, &signed(&new), &v, &to, true, false).unwrap();
        assert!(std::fs::read(&to).unwrap() == new);
        for (ends, answers) in [
            ("exit 1", true),
            ("exit 101", false),
            ("exit 127", false),
            ("kill -ILL $$", false),
            ("kill -SEGV $$", false),
        ] {
            std::fs::write(&to, format!("#!/bin/sh\n{ends}\n")).unwrap();
            assert_eq!(try_out(&to, TRIAL, &go), Trial::Fails { answers }, "{ends}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A package like Velopack's, with this as the `AppImage`.
    #[cfg(target_os = "linux")]
    fn pack(to: &Path, image: &[u8]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(to).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (name, what) in [("Warble.nuspec", &b"about"[..]), ("lib/app/Warble.AppImage", image)] {
            z.start_file(name, o).unwrap();
            z.write_all(what).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn there_is_a_whole_version_at_every_moment() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = std::env::temp_dir().join(format!("warble-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (package, to) = (dir.join("a.nupkg"), dir.join("Warble.AppImage"));
        let (old, new) = (vec![1; 3 << 20], vec![2; 3 << 20]);
        let next = Version::new(1, 1, 0);
        let signed = [File { sha256: warble_crypto::hex(&<sha2::Sha256 as sha2::Digest>::digest(&new)) }];
        let only_two = || assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing else is left there");
        std::fs::write(&to, &old).unwrap();
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o750)).unwrap();

        // It isn't what was signed, or only half of it is there.
        pack(&package, &old);
        assert!(swap(&package, &signed, &next, &to, false, false).is_err());
        pack(&package, &new);
        assert!(swap(&package, &[], &next, &to, false, false).is_err());
        let all = std::fs::read(&package).unwrap();
        std::fs::write(&package, &all[..all.len() / 2]).unwrap();
        assert!(swap(&package, &signed, &next, &to, false, false).is_err());
        assert!(std::fs::read(&to).unwrap() == old);
        only_two();

        // Another copy is at it, and what that one has written so far stays.
        std::fs::write(&package, &all).unwrap();
        std::fs::write(beside(&to), "half").unwrap();
        let other = alone(&to).unwrap();
        assert!(swap(&package, &signed, &next, &to, false, false).is_err() && beside(&to).exists());
        drop(other);

        // It was cut off, and something is left.
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            let watch = s.spawn(|| {
                while !over.load(Ordering::Relaxed) {
                    let now = std::fs::read(&to).expect("one of them is always there");
                    assert!(now == old || now == new, "and it is whole");
                }
            });
            let r = swap(&package, &signed, &next, &to, false, false);
            over.store(true, Ordering::Relaxed);
            watch.join().unwrap();
            r.unwrap();
        });
        assert!(std::fs::read(&to).unwrap() == new);
        assert_eq!(std::fs::metadata(&to).unwrap().permissions().mode() & 0o777, 0o750);
        only_two();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_next_version_gets_nothing_of_this_one() {
        use std::os::fd::AsRawFd;

        // As the first program of an `AppImage` leaves it.
        let open = std::fs::File::open("/").unwrap();
        // SAFETY: it only changes a mark of a file that is open.
        assert_eq!(unsafe { libc::fcntl(open.as_raw_fd(), libc::F_SETFD, 0) }, 0);
        let gets = || {
            let there = format!("/proc/self/fd/{}", open.as_raw_fd());
            std::process::Command::new("test").args(["-e", &there]).status().unwrap().success()
        };
        assert!(gets());
        keep_to_itself().unwrap();
        assert!(!gets());
        assert!(open.metadata().is_ok(), "it is still open here");
    }

    #[test]
    fn a_folder_that_can_be_changed() {
        let dir = std::env::temp_dir().join(format!("warble-may-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(may_write(&dir) && std::fs::read_dir(&dir).unwrap().next().is_none());
        // Whoever may do anything may also write there.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let set = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
            set(0o500);
            assert_eq!(may_write(&dir), std::fs::write(dir.join("x"), "").is_ok());
            set(0o700);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
