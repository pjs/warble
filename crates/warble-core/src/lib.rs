// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everything Warble does without a window.
//!
//! [`Core::start`] runs it on a thread of its own. Whatever is on the screen, or a bot without one, sends it a [`Cmd`]
//! and hears back through [`Event`]s, which always say how things stand now, so that nobody has to keep count.

mod account;
pub mod api;
mod away;
pub mod bots;
mod bye;
mod calls;
mod chat;
mod doors;
mod files;
pub mod free;
mod hidden;
mod hold;
mod ladder;
pub mod links;
pub mod look;
pub mod marks;
pub mod media;
mod names;
mod node;
mod own;
pub mod papers;
mod parts;
mod people;
pub mod program;
mod rooms;
mod spare;
mod spots;
mod spread;
mod tags;
mod wire;

/// Where `fuzz/` puts its junk in.
#[cfg(fuzzing)]
pub mod junk {
    use warble_crypto::unpack_open;

    /// The first byte picks who reads it.
    pub fn message(b: &[u8]) {
        match b.split_first() {
            Some((0, b)) => drop(unpack_open::<crate::wire::Wire>(b)),
            Some((1, b)) => drop(unpack_open::<crate::wire::Signal>(b)),
            Some((2, b)) => crate::doors::junk(b),
            Some((3, b)) => crate::hold::junk(b),
            _ => {}
        }
    }

    /// A file that is about to be sent.
    pub fn file(b: &[u8]) {
        crate::hidden::junk(b);
    }

    pub fn text(s: &str) {
        for text in [s, &format!("warble://room/{s}"), &format!("warble://dm/{s}")] {
            let _ = crate::links::RoomLink::read(text);
            let _ = crate::links::DmLink::read(text);
        }
        crate::program::junk(s);
    }
}

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use account::Machine;
pub use api::{Cmd, Event};
pub use chat::{bare, is_blank};
pub use files::{PASTED, Reader, SPARE, open_file, open_file_to};
pub use hold::asks_for_passphrase;
pub use people::{by_name, plain};
use tokio::sync::mpsc;
use warble_sync::room::RoomError;
pub use warble_sync::store::{LAYOUT, OLDEST};
use warble_sync::store::{Store, StoreError};

/// Why something didn't happen.
#[derive(Debug)]
pub enum Fail {
    /// It needs the keys behind the identity lock.
    Locked,
    /// Someone uses a version of Warble that doesn't fit this one.
    Version,
    /// The data is from one of the first test versions. Nothing was changed about it.
    Old,
    /// The data is from a newer version. Nothing was changed about it.
    Newer,
    /// A file that was to be sent, and why it can't be read.
    Unread(String, String),
    /// Several files that were to be sent aren't there any more.
    Gone(Vec<String>),
    /// The database has another key.
    Key,
    /// The file of the database is damaged. Nothing was changed about it.
    Broken,
    Said(String),
}

type Res<T = ()> = Result<T, Fail>;

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locked => f.write_str("the identity lock is closed"),
            Self::Version => f.write_str("they use a version of Warble that doesn't fit this one"),
            Self::Old => f.write_str("it is from an older test version of Warble, and this one can't open it"),
            Self::Newer => f.write_str("it is from a newer version of Warble, and this one can't open it"),
            Self::Unread(name, why) => write!(f, "{name:?} can't be read: {why}"),
            Self::Gone(names) => write!(f, "{names:?} aren't there any more"),
            Self::Key => f.write_str("the key does not open the database"),
            Self::Broken => f.write_str("the file of the database is damaged"),
            Self::Said(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Fail {}

impl From<&str> for Fail {
    fn from(s: &str) -> Self {
        Self::Said(s.to_owned())
    }
}

macro_rules! fails {
    ($($t:ty),*) => {$(
        impl From<$t> for Fail {
            fn from(e: $t) -> Self {
                Self::Said(e.to_string())
            }
        }
    )*};
}
fails!(warble_crypto::Error, std::io::Error, serde_json::Error);

impl From<RoomError> for Fail {
    fn from(e: RoomError) -> Self {
        if matches!(e, RoomError::Store(StoreError::Broken)) { Self::Broken } else { Self::Said(e.to_string()) }
    }
}

impl From<StoreError> for Fail {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Old => Self::Old,
            StoreError::Newer => Self::Newer,
            StoreError::WrongKey => Self::Key,
            StoreError::Broken => Self::Broken,
            e => Self::Said(e.to_string()),
        }
    }
}

impl From<warble_net::Error> for Fail {
    fn from(e: warble_net::Error) -> Self {
        if matches!(e, warble_net::Error::Version) { Self::Version } else { Self::Said(e.to_string()) }
    }
}

/// How much this device does for others.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Helping {
    /// Passes on voice and streams for people who can't reach each other.
    pub forward: bool,
    /// The most of the upload that goes to that, in kbps, or 0 for no limit.
    pub most: u32,
}

impl Default for Helping {
    fn default() -> Self {
        Self { forward: true, most: 0 }
    }
}

/// Makes sure that a file which was deleted or got another name stays that way if the power goes. Windows does that itself.
pub fn settle(dir: &std::path::Path) {
    #[cfg(unix)]
    if let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!("the folder can't be written to the disk: {e}");
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Stores a new key for the database in place of the one before, and returns the one that is stored afterwards.
pub type NewKey = Arc<dyn Fn() -> Option<[u8; 32]> + Send + Sync>;

pub struct Config {
    /// Where everything is kept.
    pub dir: PathBuf,
    /// The key of the database, which the system's password store holds.
    pub key: [u8; 32],
    /// Asked for once this device was signed out and nothing is left in the database.
    pub new_key: Option<NewKey>,
    pub machine: Machine,
    /// Where the folders of bots are.
    pub bots: PathBuf,
    /// Whether to use the local network, the DHT, name servers, the router and public relays. Tests turn it off.
    pub outside: bool,
    /// With more people than this in a call, one member sends everything to everyone. See [`CROWD`].
    pub crowd: usize,
    /// How many bytes of the disk files leave alone. See [`SPARE`].
    pub spare: u64,
    /// The port to use, or 0 for the same as the last time.
    pub port: u16,
    /// A bot that runs beside its owner, in the same app.
    pub beside: bool,
    /// The folder of the program behind a bot.
    pub program: Option<PathBuf>,
    /// The room or person whose chat shows first. [`Event::Loaded`] comes as soon as that one was told.
    pub first: Option<warble_crypto::Hash>,
    /// Names this very build. What it has found to be signed well isn't checked again at the next start, but another build
    /// checks all of it once more. Without a name, nothing is remembered.
    pub build: String,
}

/// Up to this many people, everyone in a call sends to everyone else.
pub const CROWD: usize = 10;

/// A running core.
#[derive(Clone)]
pub struct Core {
    cmds: mpsc::UnboundedSender<Cmd>,
    media: Arc<media::Hub>,
    papers: papers::Shared,
    dir: Arc<PathBuf>,
    thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    still: Arc<Mutex<std::sync::mpsc::Receiver<Vec<u8>>>>,
    over: Arc<std::sync::atomic::AtomicBool>,
}

impl Core {
    /// Opens the database and starts. Fails if the key doesn't fit.
    pub fn start(c: Config) -> Res<(Self, mpsc::UnboundedReceiver<Event>)> {
        // The first random number takes about 50 ms, because the library then checks where it gets them from. By the time
        // that one is needed, that is over.
        let _ = std::thread::Builder::new().name("random".into()).spawn(|| _ = warble_crypto::random::<1>());
        std::fs::create_dir_all(files::folder(&c.dir))?;
        files::clear_halves(&c.dir);
        hold::sweep(&c.dir);
        node::clear_old(&c.dir);
        let file = c.dir.join("warble.db");
        if Store::mend(&file, &c.key, account::NAME)? {
            tracing::warn!("the database was copied while it was in use, so it goes on from a little earlier");
        }
        let store = Store::open(&file, &c.key)?;
        store.check()?;
        let noted = c.dir.join(node::BROKEN);
        if noted.exists() {
            store.check_all()?;
            std::fs::remove_file(noted)?;
        }
        if let Err(e) = store.give_back() {
            tracing::warn!("the database stays larger than it has to be: {e}");
        }
        let (cmds, todo) = mpsc::unbounded_channel();
        let (out, events) = mpsc::unbounded_channel();
        let media = Arc::new(media::Hub::default());
        let dir = Arc::new(c.dir.clone());
        let hub = media.clone();
        let papers = papers::Shared::default();
        let shelf = papers.clone();
        let (give, still) = std::sync::mpsc::channel();
        let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ends = over.clone();
        let thread = std::thread::Builder::new().name("warble-core".into()).spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build();
            match rt {
                Ok(rt) => {
                    rt.block_on(node::run(c, store, todo, out, hub, shelf, &give));
                    // Whatever still waits for something in the background isn't waited for.
                    rt.shutdown_timeout(std::time::Duration::from_secs(1));
                }
                Err(e) => tracing::error!("the core couldn't start: {e}"),
            }
            ends.store(true, std::sync::atomic::Ordering::Release);
        })?;
        let thread = Arc::new(Mutex::new(Some(thread)));
        let still = Arc::new(Mutex::new(still));
        Ok((Self { cmds, media, papers, dir, thread, still, over }, events))
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.cmds.send(c);
    }

    /// What [`Cmd::Still`] left here as the last thing before this start, once it was read. It works once.
    pub fn still(&self) -> Option<Vec<u8>> {
        self.still.lock().ok()?.try_recv().ok()
    }

    /// What friends get from here when their Warble is older. See [`papers`].
    pub fn has_papers(&self, of: papers::Shelf) {
        *self.papers.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = of;
    }

    /// Stops, and waits until everything is saved and the others know that this device is gone. The program has to do
    /// this before it ends.
    pub fn close(&self) {
        self.send(Cmd::Stop);
        let thread = self.thread.lock().expect("nobody panics here").take();
        if let Some(t) = thread {
            let _ = t.join();
        }
    }

    /// Whether it has stopped, and everything is saved.
    pub fn is_over(&self) -> bool {
        self.over.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Voice and streams, which don't go through the core's own thread.
    pub fn media(&self) -> &Arc<media::Hub> {
        &self.media
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}
