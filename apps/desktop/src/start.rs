// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How the app starts and ends.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
#[cfg(not(windows))]
use std::time::Instant;

use warble_core::api::Pick;
use warble_core::program::cli;
use warble_core::{Cmd, Config, Core, Event};

use crate::app::App;
use crate::live::Start;
use crate::live::prefs::Kept;
use crate::os::secret::Fail;
use crate::os::update::Mend;
use crate::os::{self, System};
use crate::t;

type Events = tokio::sync::mpsc::UnboundedReceiver<Event>;

/// What someone wants from the command line.
#[derive(Debug, PartialEq)]
enum Want {
    Open {
        /// It starts together with the computer, so no window opens.
        quiet: bool,
        link: String,
        /// Whoever isn't signed in here yet becomes a new person with this name, if there is one.
        name: String,
    },
    /// The talk command, for desktops that give apps no shortcuts.
    Talk(&'static str),
    /// Ends the Warble that is running.
    Quit,
    /// Shows what another Warble has to say or ask before it has a window.
    #[cfg(not(windows))]
    Ask(String, Option<String>),
    /// An update was cut off, and there is no Warble in its place.
    #[cfg(windows)]
    PutBack(String),
    /// Making and trying bots.
    Bot(Vec<String>),
    Version,
    Help,
    /// A command that there isn't.
    Unknown(String),
}

const HELP: &str = "\
Warble, peer-to-peer voice and text chat for groups

  warble [link]              Opens Warble, or an invite in it
  warble [file]              Opens Warble, and a notice about its updates in it
  warble talk on|off|toggle  Holds the talk key, lets go of it, or switches between both
  warble quit                Ends the Warble that is running
  warble bot ...             Makes and tries bots, see: warble bot help
  warble --quiet             Starts without a window
  warble --version           Says which version this is";

fn read(args: &[String]) -> Want {
    let mut quiet = false;
    let (mut link, mut name) = (String::new(), String::new());
    // Only a plain word in the first place was meant as a command. The updater and some desktops add arguments of their own.
    if let Some(a) = args.first().filter(|a| a.chars().all(|c| c.is_ascii_alphabetic()) && !a.is_empty()) {
        match a.as_str() {
            "help" => return Want::Help,
            "talk" | "quit" | "bot" => {}
            _ if Path::new(a).exists() => {}
            _ => return Want::Unknown(a.clone()),
        }
    }
    let mut args = args.iter().map(String::as_str);
    while let Some(a) = args.next() {
        match a {
            "talk" => {
                return match args.next() {
                    Some("on") => Want::Talk("on"),
                    Some("off") => Want::Talk("off"),
                    Some("toggle") => Want::Talk("toggle"),
                    Some(other) => Want::Unknown(format!("talk {other}")),
                    None => Want::Unknown("talk".into()),
                };
            }
            "quit" => return Want::Quit,
            #[cfg(not(windows))]
            "--say" | "--ask" | "--offer" => {
                let (text, yes) = (args.next().unwrap_or_default().to_owned(), args.next().map(str::to_owned));
                return Want::Ask(text, if a == "--offer" { yes } else { (a == "--ask").then(|| t!("Yes")) });
            }
            #[cfg(windows)]
            os::rescue::PUT_BACK => return Want::PutBack(args.next().unwrap_or_default().to_owned()),
            // Everything after it belongs to it.
            "bot" => return Want::Bot(args.map(str::to_owned).collect()),
            "--quiet" => quiet = true,
            // For tests of updates, which start with a new Warble that nobody clicks through the setup of.
            "--set-up" => name = args.next().unwrap_or_default().to_owned(),
            "--version" | "-V" => return Want::Version,
            "--help" | "-h" => return Want::Help,
            // One that is broken gets an answer, too. No real link is this long.
            l if crate::links::is_own(l) => link = l.chars().take(8000).collect(),
            // The copy that runs already may be in another folder.
            f if f.ends_with(crate::links::NOTICE) => {
                link = std::path::absolute(f).unwrap_or_else(|_| f.into()).to_string_lossy().into_owned();
            }
            _ => {}
        }
    }
    Want::Open { quiet, link, name }
}

/// Writes what goes wrong to a file next to the database. It names no people, rooms or addresses.
struct Notebook {
    file: Mutex<Option<std::fs::File>>,
    loud: bool,
}

/// How large the file gets before it starts anew.
const MOST: u64 = 1 << 20;

impl Notebook {
    fn open(dir: &Path) {
        let p = dir.join("warble.log");
        if p.metadata().is_ok_and(|m| m.len() > MOST) {
            let _ = std::fs::rename(&p, dir.join("warble.old.log"));
        }
        let file = std::fs::OpenOptions::new().create(true).append(true).open(p).ok();
        let loud = std::env::var_os("WARBLE_LOG").is_some();
        if log::set_boxed_logger(Box::new(Self { file: Mutex::new(file), loud })).is_ok() {
            log::set_max_level(if loud { log::LevelFilter::Debug } else { log::LevelFilter::Info });
        }
        // Without this, a part that stopped by mistake would leave no trace. The words of a panic may hold what someone
        // wrote, so only the place in the code counts.
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            log::error!("the thread {} stopped at {at}", std::thread::current().name().unwrap_or("without a name"));
            before(info);
        }));
    }
}

impl log::Log for Notebook {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        // Other libraries may write down addresses, so only their errors count, and what a relay has to say.
        let most = if m.target().starts_with("warble") {
            if self.loud { log::Level::Debug } else { log::Level::Info }
        } else if m.target().starts_with("iroh::socket::transports::relay") {
            log::Level::Warn
        } else {
            log::Level::Error
        };
        m.level() <= most
    }

    fn log(&self, r: &log::Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let mut what = r.args().to_string();
        if r.level() == log::Level::Warn && !r.target().starts_with("warble") {
            if !what.contains("rate-limiting") {
                return;
            }
            what = "the relay lets less through than it is given".into();
        }
        let line = format!("{} {:5} {}: {what}\n", jiff::Timestamp::now().strftime("%F %T%.3f"), r.level(), r.target());
        if let Ok(mut f) = self.file.lock()
            && let Some(f) = f.as_mut()
        {
            let _ = f.write_all(line.as_bytes());
        }
        if self.loud {
            eprint!("{line}");
        }
    }

    fn flush(&self) {}
}

/// Counts starts that didn't get far. A picture that crashes the app must not keep it from ever starting again.
pub struct Tries(PathBuf);

impl Tries {
    /// Returns whether the last two starts crashed.
    fn begin(dir: &Path) -> (Self, bool) {
        let me = Self(dir.join("starting"));
        let n = std::fs::read_to_string(&me.0).ok().and_then(|t| t.trim().parse::<u32>().ok()).unwrap_or(0);
        let _ = std::fs::write(&me.0, (n + 1).to_string());
        (me, n >= 2)
    }

    /// This one went well.
    pub fn done(&self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Counts starts that were not ended in order, and got neither as far as a look for updates that worked nor ran for five
/// minutes. After two of them,
/// this version may be one that always breaks, and only a newer one helps.
const UNSETTLED: &str = "unsettled";

fn unsettled(dir: &Path) -> u32 {
    let file = dir.join(UNSETTLED);
    let n = std::fs::read_to_string(&file).ok().and_then(|t| t.trim().parse::<u32>().ok()).unwrap_or(0);
    let _ = std::fs::write(file, n.saturating_add(1).to_string());
    n
}

/// This version can be replaced, or nothing is wrong with it.
pub fn settled(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(UNSETTLED));
}

/// Says that a newer version is being downloaded, for as long as this is there.
struct Comes(#[cfg(not(windows))] Option<std::process::Child>);

impl Comes {
    fn show() -> Self {
        let text = t!("Warble didn’t open properly the last time. A newer version is on its way, and opens by itself.");
        #[cfg(not(windows))]
        return Self(os::ask::begin(&text));
        #[cfg(windows)]
        {
            std::thread::spawn(move || {
                rfd::MessageDialog::new().set_title(os::NAME).set_description(text).show();
            });
            Self()
        }
    }
}

#[cfg(not(windows))]
impl Drop for Comes {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            // That tells it to take its text off the screen and to end.
            drop(c.stdin.take());
            // The newer version must not wait for a window that hangs.
            let end = Instant::now() + Duration::from_secs(2);
            while matches!(c.try_wait(), Ok(None)) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Looks for a newer version first if the last starts came to nothing. Returns whether one is being installed.
/// Only this can replace a version that always breaks, so as little as possible may come before it in `run`.
fn mend(dir: &Path, args: &[String]) -> bool {
    let n = unsettled(dir);
    if n < 2 || !os::update::can() {
        return false;
    }
    let kept = Kept::load(dir);
    // Everyone else is asked, but not each time.
    if !may_look(kept.signed, kept.prefs.updates)
        && (n % 2 == 1
            || !agrees(&t!(
                "Warble didn’t open properly the last times. Look for a newer version? That shows your IP address to GitHub."
            )))
    {
        return false;
    }
    os::update::mend(dir, args, false, Comes::show).is_ok_and(|m| m == Mend::Comes)
}

/// Whether Warble may look for a newer version without a question. Until it is set up, it contacts nobody by
/// itself.
fn may_look(set_up: bool, updates: bool) -> bool {
    set_up && updates
}

/// Shows a text with a button for what can be done about it, and returns whether that was pressed.
fn offer(text: &str, button: String) -> bool {
    #[cfg(not(windows))]
    if let Some(yes) = os::ask::offer(text, &button) {
        return yes;
    }
    eprintln!("{text}");
    let all = rfd::MessageButtons::OkCancelCustom(button.clone(), t!("Close"));
    let r = rfd::MessageDialog::new().set_title(os::NAME).set_description(text).set_buttons(all).show();
    r == rfd::MessageDialogResult::Ok || r == rfd::MessageDialogResult::Custom(button)
}

/// Says why Warble can't start, and offers to look for a version that can. Returns whether one is being installed.
fn stuck(dir: &Path, args: &[String], text: &str, any: bool) -> bool {
    if !os::update::can() {
        say(text);
        return false;
    }
    if !offer(text, t!("Look for an update")) {
        return false;
    }
    let address = crate::view::settings::LATEST.trim_start_matches("https://");
    match os::update::mend(dir, args, any, Comes::show) {
        Ok(Mend::Comes) => {
            started_anew(dir);
            return true;
        }
        Ok(Mend::Fails(why)) => {
            let why = crate::view::settings::no_update(why, t!("The update couldn’t be installed"));
            say(&t!("{why}. You can also look at {address}.", why = why, address = address));
        }
        Ok(Mend::Nothing) => {
            say(&t!("There is no newer version yet. You can also look at {address}.", address = address))
        }
        Err(_) => say(&t!("Warble couldn’t check for updates. You can also look at {address}.", address = address)),
    }
    false
}

fn say(text: &str) {
    #[cfg(not(windows))]
    if os::ask::ask(text, false).is_some() {
        return;
    }
    // Where even this can't show a window, the reason is in the terminal at least.
    eprintln!("{text}");
    rfd::MessageDialog::new().set_title(os::NAME).set_description(text).set_level(rfd::MessageLevel::Error).show();
}

/// What the person can do about a folder that can't be used, where that is known.
fn trouble(dir: &Path) -> Option<String> {
    // SQLite takes no longer ones, and wants to put more files next to the database.
    const LONGEST: usize = 490;
    if os::is_full(dir) {
        let why = t!("There isn’t enough free space on this disk");
        return Some(t!("Warble can’t open its data: {error}", error = why));
    }
    if !may_use(dir) {
        return Some(t!(
            "Warble can’t open its data. Check that it may read and write in {folder}, then open Warble again.",
            folder = os::nice(dir)
        ));
    }
    let path = dir.display().to_string();
    (path.len() > LONGEST).then(|| {
        let start: String = path.chars().take(60).collect();
        t!(
            "Warble can’t open its data, because the path to its folder is too long. Use a folder with a shorter path than {folder}",
            folder = format!("{start}…")
        )
    })
}

/// Whether the system lets Warble read and write what is in its folder.
fn may_use(dir: &Path) -> bool {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    let refused = |r: std::io::Result<()>| r.is_err_and(|e| matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem));
    let new = |dir: &Path| {
        let file = dir.join("try.part");
        std::fs::write(&file, "").and_then(|()| std::fs::remove_file(file))
    };
    let old = |name| std::fs::OpenOptions::new().read(true).write(true).open(dir.join(name)).map(drop);
    let all = ["warble.db", "warble.db-wal", "warble.db-shm", os::secret::FILE];
    !refused(new(dir)) && !refused(new(&dir.join("files"))) && !all.into_iter().any(|f| refused(old(f)))
}

/// Asks something that a yes or no answers.
fn agrees(why: &str) -> bool {
    #[cfg(not(windows))]
    if let Some(yes) = os::ask::ask(why, true) {
        return yes;
    }
    eprintln!("{why}");
    let yes = rfd::MessageDialog::new()
        .set_title(os::NAME)
        .set_description(why)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    yes == rfd::MessageDialogResult::Yes
}

/// Where the data of an older test version goes, and what no key opens any more.
const OLDER: &str = "older version";
const LOST: &str = "lost key";
const DAMAGED: &str = "damaged data";

/// A new folder for data that can't be opened any more, which is kept as it is.
fn old_place(dir: &Path, name: &str) -> PathBuf {
    let free = |p: &PathBuf| !p.exists();
    let more = (2..).map(|n| dir.join(format!("{name} {n}")));
    std::iter::once(dir.join(name)).chain(more).find(free).expect("one of them is free")
}

/// Puts everything there that belongs to the old database. The new one has the same key, so where a file keeps that, the
/// old one gets a copy and can still be opened on its own.
fn put_aside(dir: &Path, to: &Path) -> std::io::Result<()> {
    const ALL: [&str; 7] =
        ["warble.db", "warble.db-wal", "warble.db-shm", "warble.db-wal-kept", "files", "bots", "damaged"];
    std::fs::create_dir(to)?;
    let moved = ALL.iter().try_for_each(|f| match std::fs::rename(dir.join(f), to.join(f)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    });
    if moved.is_err() {
        // It stays together, wherever it is.
        for f in ALL {
            let _ = std::fs::rename(to.join(f), dir.join(f));
        }
        let _ = std::fs::remove_dir(to);
    } else if let Err(e) = std::fs::copy(dir.join(os::secret::FILE), to.join(os::secret::FILE))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("the old data has no copy of its key: {e}");
    }
    moved
}

/// Names this very program file, also among those that someone builds again and again from the same version.
fn build() -> Option<String> {
    let file = std::env::current_exe().and_then(std::fs::metadata).ok()?;
    let since = file.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{}{} {} {}", crate::app::VERSION, crate::app::commit(), file.len(), since.as_nanos()))
}

/// Starts the core. What an older test version left can't be opened, so it is put aside if the person agrees.
fn core(dir: &Path, config: impl Fn() -> Config) -> Result<(Core, Events), Option<warble_core::Fail>> {
    match Core::start(config()) {
        Err(warble_core::Fail::Old) => {
            log::error!("the data here is from an older test version");
            let to = old_place(dir, OLDER);
            let why = t!(
                "Warble’s data on this computer is from an older test version, and this version can’t open it. Start fresh? The old data stays in {folder}.",
                folder = to.display()
            );
            if !agrees(&why) {
                return Err(None);
            }
            put_aside(dir, &to).map_err(|e| Some(e.into()))?;
            log::info!("the old data is in {}", to.display());
            Core::start(config()).map_err(Some)
        }
        r => r.map_err(Some),
    }
}

/// Why the data here doesn't open.
fn unopened(dir: &Path, e: &warble_core::Fail) -> String {
    if matches!(e, warble_core::Fail::Newer) {
        return t!(
            "Your rooms and messages on this computer were last opened by a newer Warble, and this one can’t open them. Get the newest version at {address}. Everything is still there.",
            address = crate::view::settings::LATEST.trim_start_matches("https://")
        );
    }
    trouble(dir).unwrap_or_else(|| t!("Warble can’t open its data: {error}", error = e))
}

/// Gets the key of the database. When it is gone for good, nothing can open the old database, so it is put aside.
fn key(dir: &Path, args: &[String]) -> Option<zeroize::Zeroizing<[u8; 32]>> {
    match os::secret::key(dir) {
        Ok(k) => Some(k),
        Err(Fail::Shut(e)) => {
            log::error!("the password store doesn't open: {e}");
            let why = trouble(dir).unwrap_or_else(|| if cfg!(target_os = "macos") {
                t!(
                    "Warble needs its key from the Keychain to open your messages. Open Warble again, enter your Mac’s password and choose Always Allow. Nothing is lost."
                )
            } else {
                t!(
                    "Warble can’t get its key from your system’s password store. Unlock the store, then open Warble again."
                )
            });
            stuck(dir, args, &why, false);
            None
        }
        Err(Fail::Lost) => {
            log::error!("the key of the database is gone");
            if !agrees(&t!(
                "The key to Warble’s data on this computer is gone, so nothing can open it. Start fresh? You can get back in with your recovery code or another device."
            );
            if lost(dir, &old_place(dir, LOST), &why) { os::secret::key(dir).ok() } else { None }
        }
    }
}

/// Puts everything aside that nothing can open any more, if the person agrees. Nothing is deleted.
fn lost(dir: &Path, to: &Path, why: &str) -> bool {
    if !fresh(why) {
        return false;
    }
    let done = put_aside(dir, to);
    match &done {
        Ok(()) => log::info!("what nothing can open is in {}", to.display()),
        Err(e) => {
            log::error!("the old data can't be put aside: {e}");
            say(&t!(
                "Warble couldn’t move the old data to {folder}: {error}. Nothing was changed. Restart this computer, then open Warble again.",
                folder = to.display(),
                error = e
            ));
        }
    }
    done.is_ok()
}

/// A single read from the disk that fails looks just like damage, so nothing counts as damaged before it was opened anew a
/// few times.
fn surely<T>(open: impl Fn() -> Result<T, Option<warble_core::Fail>>) -> Result<T, Option<warble_core::Fail>> {
    for wait in [200, 1000] {
        match open() {
            Err(Some(e @ (warble_core::Fail::Key | warble_core::Fail::Broken))) => {
                log::warn!("{e}, so it is tried again")
            }
            r => return r,
        }
        std::thread::sleep(Duration::from_millis(wait));
    }
    open()
}

/// The same for a database that was damaged, or that is gone from under a person who was signed in.
fn damaged(dir: &Path) -> bool {
    log::error!("the database is damaged");
    let to = old_place(dir, DAMAGED);
    let why = t!(
        "What Warble has saved on this computer is damaged, so it can’t be opened. Start fresh? You can get back in with your recovery code, a backup or another device. The old data stays in {folder}.",
        folder = to.display()
    );
    lost(dir, &to, &why)
}

/// Tells the Warble that runs, and says in the terminal if that didn't work out.
fn tell_first(dir: &Path, what: &str) -> i32 {
    let ok = os::one::hand_over(dir, what);
    if !ok {
        eprintln!("{}", t!("Warble isn’t running, or it doesn’t answer because a message waits for you."));
    }
    i32::from(!ok)
}

/// Another version starts now, and what happened to this one says nothing about it.
fn started_anew(dir: &Path) {
    settled(dir);
    Tries(dir.join("starting")).done();
}

/// Runs the app until it is quit.
pub fn run(args: &[String]) -> i32 {
    let dir = os::data_dir();
    let (quiet, link, name) = match read(args) {
        Want::Version => {
            println!("{} {}{}", os::NAME, crate::app::VERSION, crate::app::commit());
            return 0;
        }
        Want::Help => {
            println!("{HELP}");
            return 0;
        }
        Want::Unknown(what) => {
            eprintln!("There is no command “{what}”.\n\n{HELP}");
            return 2;
        }
        Want::Talk(what) => return tell_first(&dir, &format!("talk {what}")),
        Want::Quit => return tell_first(&dir, "quit"),
        #[cfg(not(windows))]
        Want::Ask(text, question) => return os::ask::show(text, question),
        #[cfg(windows)]
        Want::PutBack(old) => return os::rescue::run(&old),
        Want::Bot(args) => {
            let places =
                cli::Places { bots: os::bots_folder(&Kept::load(&dir)), data: vec![dir], called: "warble bot" };
            return cli::run(args, &places);
        }
        Want::Open { quiet, link, name } => (quiet, link, name),
    };
    #[cfg(target_os = "linux")]
    os::update::let_go_at_end();
    os::early::read(dir.join("warble.db"));
    os::update::hooks(&dir);
    if std::time::SystemTime::now() < std::time::UNIX_EPOCH {
        say(&t!("This computer’s clock is set to a time before 1970. Set it right, then open Warble again."));
        return 1;
    }
    // Started by the system, it may stand in one of the system's own folders, and that is where windows for choosing
    // files would open. A folder that something stands in also can't be replaced on Windows.
    if let Some(home) = std::env::home_dir() {
        let _ = std::env::set_current_dir(home);
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        let other = || t!("Warble can’t use its folder {folder}: {error}", folder = dir.display(), error = e);
        say(&trouble(&dir).unwrap_or_else(other));
        return 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let one = match os::one::start(&dir, &link) {
        os::one::Start::First(o) => o,
        os::one::Start::Second => return 0,
        os::one::Start::Stuck => {
            say(&t!("Warble is running already, but it doesn’t answer. Close it, or restart this computer."));
            return 1;
        }
    };
    Notebook::open(&dir);
    log::info!("{} {}{} on {}", os::NAME, crate::app::VERSION, crate::app::commit(), os::name());
    if os::update::at_start(&dir, args) {
        log::info!("an update is being installed");
        started_anew(&dir);
        return 0;
    }
    if mend(&dir, args) {
        started_anew(&dir);
        return 0;
    }
    let (tries, crashed) = Tries::begin(&dir);
    let ahead = warble_ui::window::Ahead::start();
    os::forget_opened();
    let kept = Kept::load(&dir);
    let config = |key: &[u8; 32]| Config {
        dir: dir.clone(),
        key: *key,
        new_key: Some(os::secret::new_key(&dir)),
        machine: os::machine(),
        bots: os::bots_folder(&kept),
        outside: std::env::var_os("WARBLE_INSIDE").is_none(),
        crowd: warble_core::CROWD,
        spare: warble_core::SPARE,
        port: 0,
        beside: false,
        program: None,
        first: warble_crypto::Hash::from_hex(kept.last.trim_start_matches('@')),
        build: build().unwrap_or_default(),
    };
    #[cfg(target_os = "macos")]
    let mut handed = os::secret::handed(&dir);
    #[cfg(not(target_os = "macos"))]
    let mut handed = None;
    // An empty file would only become a new database, and nobody would hear that there was more.
    if kept.signed && is_empty(&dir.join("warble.db")) && !damaged(&dir) {
        tries.done();
        return 1;
    }
    let done = loop {
        let was_handed = handed.is_some();
        let Some(key) = handed.take().or_else(|| key(&dir, args)) else {
            tries.done();
            return 1;
        };
        match surely(|| core(&dir, || config(&key))) {
            Err(Some(warble_core::Fail::Key)) if was_handed => {
                log::warn!("the last version left a key that doesn't fit")
            }
            // It would be the same at every start.
            Err(Some(warble_core::Fail::Key)) => {
                log::error!("the key doesn't open the database");
                let why = t!(
                    "The key to Warble’s data on this computer doesn’t fit, so nothing can open it. Start fresh? You can get back in with your recovery code or another device."
                );
                if !lost(&dir, &old_place(&dir, LOST), &why) {
                    tries.done();
                    return 1;
                }
            }
            Err(Some(warble_core::Fail::Broken)) => {
                if !damaged(&dir) {
                    tries.done();
                    return 1;
                }
            }
            r => {
                #[cfg(target_os = "macos")]
                if r.is_ok() {
                    os::secret::keep(&dir, &key);
                }
                break r;
            }
        }
    };
    let (core, events) = match done {
        Ok(c) => c,
        Err(None) => {
            tries.done();
            return 1;
        }
        Err(Some(e)) => {
            log::error!("the core doesn't start: {e}");
            // Whoever opens Warble again while this is on the screen starts it anew.
            drop(one);
            let begins = stuck(&dir, args, &unopened(&dir, &e), matches!(e, warble_core::Fail::Newer));
            return i32::from(!begins);
        }
    };
    if !name.is_empty() && !kept.signed {
        core.send(Cmd::Finish { name, face: Pick::Letter });
    }
    let Ok(exe) = std::env::current_exe() else { return 1 };
    os::links();
    let icon = image::load_from_memory(os::ICON).ok().map(|i| i.to_rgba8());
    let about = warble_ui::window::About { id: os::APP_ID, name: os::SCHEME, icon };
    let (to_end, place) = (core.clone(), dir.clone());
    let done = warble_ui::window::run(crate::sheet(), about, ahead, move |wake| {
        one.listen(wake.clone());
        #[cfg(unix)]
        os::one::end_in_order(wake.clone());
        #[cfg(windows)]
        os::end::watch(core.clone(), wake.clone());
        if !link.is_empty() {
            os::tell(&wake, os::News::Link(link));
        }
        let dir = place;
        let system = System::start(wake.clone(), &dir);
        let mut a =
            App::start(Start { dir, core, events, kept, system, exe, tries, no_pictures: crashed, quiet }, wake);
        a.token = os::one::token().filter(|_| !quiet);
        a
    });
    match done {
        Ok(mut app) => {
            let again = app.again;
            app.stop();
            settled(&dir);
            os::update::finish(false);
            if again && let Some(exe) = os::login::exe() {
                // It waits until this one is gone.
                os::one::ending();
                if let Err(e) = std::process::Command::new(exe).spawn() {
                    log::error!("Warble can't start again: {e}");
                    return 1;
                }
            }
            0
        }
        Err(e) => {
            // The database wants to be closed before the program ends, whatever happened to the windows.
            to_end.close();
            log::error!("{e}");
            // The next one waits until this one is gone.
            os::one::ending();
            i32::from(!stuck(&dir, args, &t!("Warble can’t draw its window: {error}", error = e), false))
        }
    }
}

/// Whether nothing is in a file, or it isn't there. One that can't be looked at right now may have everything in it.
fn is_empty(file: &Path) -> bool {
    std::fs::metadata(file).map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |m| m.len() == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(s: &str) -> Want {
        read(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    /// Nobody may make a file there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_cant_be_written_is_named() {
        let why = unopened(Path::new("/sys"), &std::io::Error::other("no").into());
        assert!(why.contains("/sys"), "{why}");
        let fine = unopened(&std::env::temp_dir(), &std::io::Error::other("no").into());
        assert!(!fine.contains("may write"), "{fine}");
    }

    #[test]
    fn a_read_that_fails_once_is_no_damage() {
        use warble_core::Fail;
        let fails = |times: u32, e: fn() -> Fail| {
            let n = std::cell::Cell::new(0);
            let r = surely(|| {
                n.set(n.get() + 1);
                if n.get() <= times { Err(Some(e())) } else { Ok(()) }
            });
            (r.is_ok(), n.get())
        };
        assert_eq!(fails(2, || Fail::Broken), (true, 3));
        assert_eq!(fails(1, || Fail::Key), (true, 2));
        assert_eq!(fails(9, || Fail::Broken), (false, 3));
        assert_eq!(fails(9, || Fail::Old), (false, 1));
    }

    #[test]
    fn a_file_that_cant_be_looked_at_isnt_empty() {
        let dir = std::env::temp_dir().join(format!("warble-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("warble.db");
        assert!(is_empty(&file));
        std::fs::write(&file, "").unwrap();
        assert!(is_empty(&file));
        std::fs::write(&file, "something").unwrap();
        assert!(!is_empty(&file));
        // No system takes such a name.
        assert!(!is_empty(&dir.join("warble\0db")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_data_is_put_aside_as_a_whole() {
        let dir = std::env::temp_dir().join(format!("warble-aside-{}", std::process::id()));
        let fill = || {
            std::fs::create_dir_all(dir.join("files")).unwrap();
            for f in ["warble.db", "files/a", "settings.json", "database.key"] {
                std::fs::write(dir.join(f), f).unwrap();
            }
        };
        for name in [OLDER, "older version 2", LOST, "lost key 2"] {
            fill();
            let to = old_place(&dir, name.trim_end_matches(" 2"));
            assert_eq!(to, dir.join(name));
            put_aside(&dir, &to).unwrap();
            assert!(!dir.join("warble.db").exists() && !dir.join("files").exists());
            assert!(dir.join("settings.json").exists(), "settings go on");
            assert!(dir.join("database.key").exists() && to.join("database.key").exists(), "both have the key");
            assert_eq!(std::fs::read_to_string(to.join("warble.db")).unwrap(), "warble.db");
            assert_eq!(std::fs::read_to_string(to.join("files/a")).unwrap(), "files/a");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folders_that_cannot_be_used() {
        let dir = std::env::temp_dir().join(format!("warble-trouble-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("files")).unwrap();
        std::fs::write(dir.join("warble.db"), "").unwrap();
        assert_eq!(trouble(&dir), None);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing is left of trying it");
        let long = dir.join("long/".repeat(100));
        assert!(trouble(&long).is_some_and(|t| t.contains("too long") && t.len() < 300));
        #[cfg(unix)]
        for (place, mode) in [("warble.db", 0o400), ("files", 0o500), ("", 0o500)] {
            use std::os::unix::fs::PermissionsExt;
            let set = |mode| std::fs::set_permissions(dir.join(place), std::fs::Permissions::from_mode(mode)).unwrap();
            set(mode);
            // Whoever is root may do everything.
            let root =
                std::fs::OpenOptions::new().write(true).open(dir.join("warble.db")).is_ok() && place == "warble.db";
            if root {
                set(0o700);
                break;
            }
            assert!(trouble(&dir).is_some_and(|t| t.contains("read and write")), "{place}");
            set(0o700);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn arguments() {
        assert_eq!(want(""), Want::Open { quiet: false, link: String::new(), name: String::new() });
        assert_eq!(want("--quiet"), Want::Open { quiet: true, link: String::new(), name: String::new() });
        assert_eq!(want("talk toggle"), Want::Talk("toggle"));
        assert_eq!(want("talk"), Want::Unknown("talk".into()));
        assert_eq!(want("talk loud"), Want::Unknown("talk loud".into()));
        assert_eq!(want("nonsense"), Want::Unknown("nonsense".into()));
        assert_eq!(want("help"), Want::Help);
        assert_eq!(
            want("--quiet --set-up Alice"),
            Want::Open { quiet: true, link: String::new(), name: "Alice".into() }
        );
        assert_eq!(want("--updated 1.2.3"), Want::Open { quiet: false, link: String::new(), name: String::new() });
        assert_eq!(want("quit"), Want::Quit);
        let link = "https://pjs.github.io/warble/#room/q7Zk2vXn9TfR";
        assert_eq!(
            want(&format!("--unknown {link}")),
            Want::Open { quiet: false, link: link.into(), name: String::new() }
        );
        for broken in ["warble://room/abc", "warble://"] {
            assert_eq!(want(broken), Want::Open { quiet: false, link: broken.into(), name: String::new() });
        }
        let Want::Open { link, .. } = want(&format!("warble://room/{}", "a".repeat(20_000))) else { panic!() };
        assert_eq!(link.len(), 8000);
        assert_eq!(
            want("bot test --in dice --help"),
            Want::Bot(["test", "--in", "dice", "--help"].map(str::to_owned).into())
        );
        assert_eq!(want("--version"), Want::Version);
        #[cfg(not(windows))]
        for (flag, question) in [("--say", false), ("--ask", true)] {
            let words = "Warble can’t start.";
            assert_eq!(
                read(&[flag.to_owned(), words.to_owned()]),
                Want::Ask(words.into(), question.then(|| "Yes".into()))
            );
        }
        #[cfg(not(windows))]
        assert_eq!(read(&["--offer", "Why", "Look"].map(str::to_owned)), Want::Ask("Why".into(), Some("Look".into())));
    }

    #[test]
    fn nobody_is_contacted_before_the_setup() {
        assert!(may_look(true, true));
        assert!(!may_look(false, true), "it isn't set up");
        assert!(!may_look(true, false), "updates are off");
    }

    #[test]
    fn two_starts_that_came_to_nothing() {
        let dir = std::env::temp_dir().join(format!("warble-unsettled-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!([0; 3].map(|_| unsettled(&dir)), [0, 1, 2]);
        settled(&dir);
        assert_eq!(unsettled(&dir), 0);
        std::fs::write(dir.join(UNSETTLED), "junk").unwrap();
        assert_eq!(unsettled(&dir), 0);
        assert!(!mend(&dir, &[]), "a copy that doesn't update itself never looks");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn two_crashes_in_a_row() {
        let dir = std::env::temp_dir().join(format!("warble-tries-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!Tries::begin(&dir).1);
        assert!(!Tries::begin(&dir).1);
        let (t, crashed) = Tries::begin(&dir);
        assert!(crashed);
        t.done();
        assert!(!Tries::begin(&dir).1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
