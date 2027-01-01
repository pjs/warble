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

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant, SystemTime};

use velopack::locator::{LocationContext, VelopackLocatorConfig, auto_locate_app_manifest};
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
/// How long nothing may come.
const SILENT: Duration = Duration::from_secs(60);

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
    Install(Vec<String>, SyncSender<Result<(), Stop>>),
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
    Other,
}

pub struct Updater {
    to: Option<Sender<Do>>,
}

impl Updater {
    pub fn start(wake: Waker<Wake>, dir: &Path) -> Self {
        if !can() {
            return Self { to: None };
        }
        let (to, from) = channel();
        let dir = dir.to_owned();
        let r = std::thread::Builder::new().name("updates".into()).spawn(move || match open(&dir) {
            Ok(book) => {
                let (now, told) = Default::default();
                Work { wake, dir, book, on: false, asked: false, unsure: true, friends: vec![], now, told }.run(&from)
            }
            Err(e) => log::error!("updates don't work: {e}"),
        });
        Self { to: r.is_ok().then_some(to) }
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
        self.say(Do::Install(args, to));
        from.recv_timeout(Duration::from_secs(5)).unwrap_or(Err(Stop::Other))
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

/// Installs what was downloaded the last time, unless that failed just now or too often. Then this program has to end.
pub fn at_start(dir: &Path, args: &[String]) -> bool {
    if !can() {
        return false;
    }
    let Ok(mut book) = open(dir).inspect_err(|e| log::warn!("updates don't work: {e}")) else { return false };
    // There may be more space the next time, so this one doesn't count as a try.
    if book.ready().is_some_and(|l| whole(dir, &l).is_ok_and(|(.., path)| is_full(&path))) {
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

/// Puts the new version in the place of this one and starts it. This comes last, when nothing of this one is needed any
/// more. If that doesn't work, this one starts again, unless it is only just starting. Returns whether another one starts.
#[cfg(target_os = "linux")]
pub fn finish(at_start: bool) -> bool {
    let Some(Swap { package, files, to, args }) = NEXT.lock().ok().and_then(|mut n| n.take()) else { return false };
    let done = swap(&package, &files, &to).inspect_err(|e| log::warn!("the update can't be put in place: {e}")).is_ok();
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
    on: bool,
    /// Someone pressed the button.
    asked: bool,
    /// It hasn't got an answer yet since the start.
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
        tidy(&self.dir, self.book.ready().as_ref(), true);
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
        loop {
            match from.recv_timeout(next.saturating_duration_since(Instant::now())) {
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
                Ok(Do::Install(args, to)) => {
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
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.on || self.asked {
                self.look();
            }
            let broke = self.now.failed || self.now.stop == Some(Stop::Other);
            next = Instant::now() + if broke { wait } else { EVERY };
            wait = if broke { (wait * 4).min(EVERY) } else { AGAIN };
        }
    }

    fn look(&mut self) {
        // Whatever was in the way the last time may be gone.
        self.now.stop = None;
        self.show(true);
        let web = match Net::new(SILENT, true) {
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
        self.unsure &= r.is_err();
        match r {
            Ok(Some(f)) if self.book.is_better(&f) => {
                (self.now.newer, self.now.coming) = (Some(f.list.version.to_string()), true);
                self.now.keeps = f.list.keeps(LAYOUT);
                self.show(true);
                match fetch(&self.dir, &f, web, self.book.ready().as_ref()) {
                    Ok(true) => self.book.set_ready(&f.list),
                    // It was installed some other way, which is how it has to be updated too.
                    Ok(false) => {}
                    Err(why) => self.now.stop = Some(why),
                }
                self.now.coming = false;
            }
            Ok(Some(_)) => {}
            Ok(None) => self.now.newer = None,
            Err(e) => log::info!("no update was found: {e}"),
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
            unsure: self.unsure,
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
struct Net(reqwest::blocking::Client);

impl Net {
    /// Slow connections get as long as they need, but not one that has been silent for this long.
    fn new(silent: Duration, https: bool) -> Res<Self> {
        let c = reqwest::blocking::Client::builder()
            .https_only(https)
            .connect_timeout(Duration::from_secs(20))
            // This is about each piece that comes, and not about all of it.
            .timeout(silent)
            .user_agent("Warble")
            .build()?;
        Ok(Self(c))
    }

    /// Gets a file of at most this size.
    fn save(&self, address: &str, most: u64, to: &Path) -> Res {
        let mut from = self.0.get(address).send()?.error_for_status()?.take(most);
        let mut out = std::fs::File::create(to)?;
        let mut b = vec![0; 1 << 16];
        loop {
            match from.read(&mut b)? {
                0 => break,
                n => out.write_all(&b[..n])?,
            }
        }
        Ok(out.sync_all()?)
    }
}

impl Web for Net {
    fn get(&self, address: &str, most: u64) -> Res<Vec<u8>> {
        let r = self.0.get(address).timeout(Duration::from_secs(60)).send()?.error_for_status()?;
        let mut b = vec![];
        r.take(most).read_to_end(&mut b)?;
        Ok(b)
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
            let done = self.web.save(&format!("{folder}/{}", asset.FileName), asset.Size, to);
            done.and_then(|()| file.is(to)).inspect_err(|_| {
                // Half of it is of no use, and may be what fills the disk.
                let _ = std::fs::remove_file(to);
            })
        })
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

fn may_write(dir: &Path) -> bool {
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

/// Takes away what is left of downloads and of older versions. The package that waits to be installed stays, and so may
/// the one of this version, which can save most of the next download one day. On Windows and macOS, another Warble of this
/// person with other data may be using the same folder.
fn tidy(dir: &Path, ready: Option<&List>, with_own: bool) {
    let Ok((_, packages)) = place(dir) else { return };
    let own = Version::parse(VERSION).ok();
    for f in std::fs::read_dir(&packages).into_iter().flatten().flatten() {
        let age = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
        let (name, next) = (f.file_name(), ready.map(|l| &l.version));
        if is_left(&name.to_string_lossy(), age.unwrap_or_default(), own.as_ref(), with_own, next) {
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

/// How long something that another copy may be waiting for stays.
const OTHERS: Duration = Duration::from_hours(30 * 24);

fn is_left(name: &str, age: Duration, own: Option<&Version>, with_own: bool, next: Option<&Version>) -> bool {
    // A download that goes on was written to a moment ago.
    if name.ends_with(".partial") {
        return age > SILENT * 2;
    }
    let Some(name) = name.strip_suffix(".nupkg") else { return false };
    let version = name.strip_prefix(super::APP_ID).and_then(|n| n.strip_prefix('-'));
    let version = version.and_then(|n| n.strip_suffix("-full")?.strip_suffix(&kind())?.strip_suffix('-'));
    let Some(version) = version.and_then(|v| Version::parse(v).ok()) else { return true };
    if next == Some(&version) {
        return false;
    }
    if own == Some(&version) {
        return !with_own;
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
fn fetch(dir: &Path, f: &Found, web: Net, ready: Option<&List>) -> Result<bool, Stop> {
    let from = Source { of: f.clone(), web };
    let (m, packages) = match place(dir).and_then(|(p, to)| Ok((manager(Some(from), p)?, to))) {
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
    match download(&m, &packages, dir, f, ready) {
        Ok(None) => Ok(true),
        Ok(Some(need)) => stop(Stop::Full, &format!("it takes {need} bytes")),
        // Something else may have filled the disk meanwhile.
        Err(e) if lacks(&packages, 1 << 20) => stop(Stop::Full, &e),
        Err(e) => stop(Stop::Other, &e),
    }
}

/// Returns how much space it takes if there is less than that.
fn download(m: &UpdateManager, packages: &Path, dir: &Path, f: &Found, ready: Option<&List>) -> Res<Option<u64>> {
    let UpdateCheck::UpdateAvailable(mut u) = m.check_for_updates()? else {
        return Err("the release has nothing for this computer".into());
    };
    let name = &u.TargetFullRelease.FileName;
    let (file, path) = (f.list.file(name)?, packages.join(name));
    // Velopack can put a package together from the one before and what changed. It packs it anew, so that one is never the
    // file that was signed.
    u.DeltasToTarget.clear();
    // The package, and what it takes to install it. Nobody is to lose their last space to an update.
    let need = u.TargetFullRelease.Size * 4;
    if lacks(packages, need) {
        tidy(dir, ready, false);
        if lacks(packages, need) {
            return Ok(Some(need));
        }
    }
    m.download_updates(&u, None)?;
    file.is(&path).inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })?;
    Ok(None)
}

/// Starts the installer, which waits until this program ends, unless it is clear already that it can't work. What isn't as
/// it was signed any more goes away, so that it is downloaded again.
fn install(dir: &Path, book: &mut Book, l: &List, args: &[String]) -> Result<(), Stop> {
    let warn = |e: &dyn std::fmt::Display| log::warn!("the update can't be installed: {e}");
    let found = package(dir, l).inspect_err(|e| warn(e));
    let r = match &found {
        Err(_) => Err(Stop::Other),
        Ok(_) if !may_replace() => Err(Stop::Shut),
        Ok((_, path)) if is_full(path) => Err(Stop::Full),
        Ok(_) if super::login::exe().is_some_and(|e| e.parent().is_some_and(is_held)) => {
            log::info!("another program has one of Warble's files open");
            Err(Stop::Held)
        }
        Ok((name, path)) => apply(dir, l, (name, path), args).inspect_err(|e| warn(e)).map_err(|_| Stop::Other),
    };
    if found.is_err() || r == Err(Stop::Shut) {
        book.drop_ready();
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
    to: PathBuf,
    args: Vec<String>,
}

#[cfg(target_os = "linux")]
static NEXT: std::sync::Mutex<Option<Swap>> = std::sync::Mutex::new(None);

#[cfg(target_os = "linux")]
fn apply(_: &Path, l: &List, (_, package): (&str, &Path), args: &[String]) -> Res {
    let files = l.files.iter().filter(|(n, _)| n.ends_with(IMAGE)).map(|(_, f)| f.clone()).collect();
    let next = Swap { package: package.to_owned(), files, to: image()?, args: args.to_vec() };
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

/// Puts the `AppImage` of this package in the place of the one that is there. It is written beside that one and only takes
/// its name once all of it is on the disk, so there is a whole one at every moment.
#[cfg(target_os = "linux")]
fn swap(package: &Path, files: &[File], to: &Path) -> Res {
    let _mine = alone(to)?;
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
fn apply(dir: &Path, l: &List, (name, _): (&str, &Path), args: &[String]) -> Res {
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
            (name("1.0.0"), false),
            (name("1.0.5"), true),
            (name("1.1.0"), false),
            // Another copy has just got it.
            (name("1.2.0"), false),
            ("something.nupkg".into(), true),
            (".velopack_lock".into(), false),
        ] {
            assert_eq!(is_left(&file, now, Some(&own), true, Some(&next)), goes, "{file}");
        }
        assert!(is_left(&name("1.0.0"), now, Some(&own), false, Some(&next)), "it goes when there is no other space");
        // A start of this copy doesn't take away what another one is about to install, or is downloading.
        assert!(!is_left(&name("1.1.0"), now, Some(&own), true, None));
        assert!(is_left(&name("1.1.0"), OTHERS * 2, Some(&own), true, None), "nobody waits for that long");
        let partial = name("1.1.0").replace(".nupkg", ".partial");
        assert!(!is_left(&partial, Duration::from_secs(20), Some(&own), true, None));
        assert!(is_left(&partial, Duration::from_hours(1), Some(&own), true, None));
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
        let web = Net::new(Duration::from_millis(600), false).unwrap();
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
        assert!(began.elapsed() < Duration::from_secs(5));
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
        let signed = [File { sha256: warble_crypto::hex(&<sha2::Sha256 as sha2::Digest>::digest(&new)) }];
        let only_two = || assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing else is left there");
        std::fs::write(&to, &old).unwrap();
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o750)).unwrap();

        // It isn't what was signed, or only half of it is there.
        pack(&package, &old);
        assert!(swap(&package, &signed, &to).is_err());
        pack(&package, &new);
        assert!(swap(&package, &[], &to).is_err());
        let all = std::fs::read(&package).unwrap();
        std::fs::write(&package, &all[..all.len() / 2]).unwrap();
        assert!(swap(&package, &signed, &to).is_err());
        assert!(std::fs::read(&to).unwrap() == old);
        only_two();

        // Another copy is at it, and what that one has written so far stays.
        std::fs::write(&package, &all).unwrap();
        std::fs::write(beside(&to), "half").unwrap();
        let other = alone(&to).unwrap();
        assert!(swap(&package, &signed, &to).is_err() && beside(&to).exists());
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
            let r = swap(&package, &signed, &to);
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
