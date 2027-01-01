// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Finds newer versions, downloads them quietly and puts them in place at the next restart. Velopack does the part that
//! differs from system to system. Whether something is genuine is never up to it: every file it gets is checked against
//! the signed list of the release first, and so is the package that it builds from the pieces.
//!
//! All of this happens on a thread of its own, because it waits for the web.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

use velopack::locator::{LocationContext, VelopackLocatorConfig, auto_locate_app_manifest};
use velopack::sources::UpdateSource;
use velopack::{UpdateCheck, UpdateManager, UpdateOptions, VelopackApp, VelopackAsset, VelopackAssetFeed};
use warble_core::papers::Shelf;
use warble_ui::window::Waker;
use warble_update::{Book, Channel, File, Found, LONGEST, List, Res, Web};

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
        let app = app
            .set_app_user_model_id(super::APP_ID)
            .on_before_uninstall_fast_callback(|_| super::login::before_uninstall(dir));
        #[cfg(target_os = "linux")]
        let app = match place(dir) {
            Ok((Some(p), _)) => app.set_locator(p),
            _ => return,
        };
        let _ = dir;
        let mut app = app;
        app.run();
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
    book.try_ready(when::now()).is_some_and(|l| install(dir, &mut book, &l, args).is_ok())
}

fn open(dir: &Path) -> Res<Book> {
    Book::open(dir, if DEV { Channel::Dev } else { Channel::Stable }, VERSION, when::now())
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
            Ok(Some(f)) if self.book.ready().is_none_or(|r| r.version < f.list.version) => {
                (self.now.newer, self.now.coming) = (Some(f.list.version.to_string()), true);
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
        let u = Update {
            ready: self.book.ready().map(|l| l.version.to_string()),
            again: self.book.has_failed(),
            newer: self.now.newer.clone(),
            coming: self.now.coming,
            stop: self.now.stop,
            stale: self.on && self.book.behind(when::now()),
            checking: checking && self.asked,
            failed: self.now.failed,
            unsure: self.unsure,
            seen: self.friends.last().cloned(),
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
        let text = self.web.text(&format!("{}/{name}", self.of.folder), LONGEST).map_err(failed)?;
        if !file.is_bytes(text.as_bytes()) {
            return Err(failed("the feed isn't what was signed"));
        }
        serde_json::from_str(&text).map_err(failed)
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        to: &Path,
        _: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let file = self.of.list.file(&asset.FileName).map_err(failed)?;
        let done = self.web.save(&format!("{}/{}", self.of.folder, asset.FileName), asset.Size, to);
        done.and_then(|()| file.is(to)).map_err(|e| {
            // Half of it is of no use, and may be what fills the disk.
            let _ = std::fs::remove_file(to);
            failed(e)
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
/// the one of this version, which can save most of the next download one day.
fn tidy(dir: &Path, ready: Option<&List>, with_own: bool) {
    let Ok((_, packages)) = place(dir) else { return };
    let own = format!("{}-{VERSION}-", super::APP_ID);
    let next = ready.map(|l| format!("{}-{}-", super::APP_ID, l.version));
    for f in std::fs::read_dir(&packages).into_iter().flatten().flatten() {
        if is_left(&f.file_name().to_string_lossy(), with_own.then_some(&*own), next.as_deref()) {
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

fn is_left(name: &str, own: Option<&str>, next: Option<&str>) -> bool {
    let stays = [own, next].into_iter().flatten().any(|s| name.starts_with(s));
    name.ends_with(".partial") || name.ends_with(".nupkg") && !stays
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
        Ok((name, _)) => apply(dir, l, name, args).inspect_err(|e| warn(e)).map_err(|_| Stop::Other),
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

fn apply(dir: &Path, l: &List, name: &str, args: &[String]) -> Res {
    let asset = VelopackAsset {
        PackageId: super::APP_ID.into(),
        Version: l.version.to_string(),
        Type: "Full".into(),
        FileName: name.to_owned(),
        ..VelopackAsset::default()
    };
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
    fn what_is_left_of_updates() {
        let (own, next) = (Some("Warble-1.0.0-"), Some("Warble-1.1.0-"));
        for (name, goes) in [
            ("Warble-1.1.0-linux-x64-full.partial", true),
            ("Warble-0.9.0-linux-x64-full.nupkg", true),
            ("Warble-1.0.0-linux-x64-full.nupkg", false),
            ("Warble-1.1.0-linux-x64-full.nupkg", false),
            (".velopack_lock", false),
        ] {
            assert_eq!(is_left(name, own, next), goes, "{name}");
        }
        assert!(is_left("Warble-1.0.0-linux-x64-full.nupkg", None, next), "it goes when there is no other space");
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
