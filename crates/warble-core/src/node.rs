// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The one thread that everything goes through. Slow work runs elsewhere and hands its result back as a job.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};
use warble_crypto::hybrid::Key;
use warble_crypto::{Hash, pack, unpack_open};
use warble_net::{Here, MESSAGE, Net, Options, Peer};
use warble_sync::cards::{DeviceCard, Signed};
use warble_sync::log::{Moment, Named, Profile, What};
use warble_sync::members::{Act, Kind, List, Members, Reach, SignedChange};
use warble_sync::room::{self, Checked, Me, Msg, Out, Room, To};
use warble_sync::store::{CHECKED, CLEARED, Store, StoreError};

use crate::account::{Account, Kept, Secrets, kept};
use crate::api::{Cmd, Event, Linking, PersonView, RoomView, Talker, Tell};
use crate::bots::TURNS;
use crate::calls::{Calls, Offer};
use crate::chat::Flood;
use crate::doors::{Doors, Found};
use crate::files::Files;
use crate::ladder::Ladder;
use crate::own::Keeps;
use crate::papers::Papers;
use crate::people::Heard;
use crate::spots::Spots;
use crate::tags::Tags;
use crate::wire::{Beat, Pieces, Signal, Wire, pieces};
use crate::{Config, Fail, Helping, Machine, Res, media};

/// What a room needs from outside for each step. A macro, so that the parts can be borrowed one by one.
macro_rules! cx {
    ($n:expr) => {
        warble_sync::room::Cx { store: &$n.store, me: &$n.me, now: $n.now, tick: $crate::node::ticks() }
    };
}
pub(crate) use cx;

pub type Job = Box<dyn FnOnce(&mut Node) + Send>;

/// The way back from work that runs elsewhere.
#[derive(Clone)]
pub struct Jobs(mpsc::UnboundedSender<Job>);

impl Jobs {
    /// For tests of what only reports something.
    #[cfg(test)]
    pub fn nowhere() -> Self {
        Self(mpsc::unbounded_channel().0)
    }

    pub fn run(&self, f: impl FnOnce(&mut Node) + Send + 'static) {
        let _ = self.0.send(Box::new(f));
    }

    /// Runs something on the core's thread and waits for the answer.
    pub async fn ask<R: Send + 'static>(&self, f: impl FnOnce(&mut Node) -> R + Send + 'static) -> Res<R> {
        let (to, from) = oneshot::channel();
        self.run(move |n| {
            let _ = to.send(f(n));
        });
        from.await.map_err(|_| Fail::from("Warble is closing"))
    }
}

/// The time by this computer's clock when Warble last ran.
const CLOCK: &str = "clock";
/// In a room with this many people or fewer, everyone is close.
pub const FEW: usize = 10;

/// How many messages are put on the screen at once.
pub const PAGE: usize = 60;

/// The most that stay there while someone scrolls through a long chat. Whatever is further away goes again.
pub const PAGES: usize = 3 * PAGE;

/// A room, a direct message or the group of this person's own devices.
pub struct Place {
    pub room: Room,
    pub kind: Kind,
    pub beats: HashMap<Hash, (Beat, Instant)>,
    /// Whom each device in voice only reaches through a public relay.
    pub far: HashMap<Hash, (Vec<Hash>, Instant)>,
    /// How those who share a stream pack it. Early versions don't say.
    pub packing: HashMap<Hash, (u8, Instant)>,
    /// How many messages are on the screen: the newest ones, or those before the one in `around`, and `after` it.
    pub loaded: usize,
    pub after: usize,
    pub around: Option<Hash>,
    /// The first message on the screen while someone has scrolled up. It stays there when new ones come.
    pub top: Option<(Moment, Hash)>,
    /// Something new has come after what is on the screen.
    pub came: bool,
    /// The first message that was new when someone last looked, and how many were.
    pub new: Option<(Hash, u32)>,
    pub late: Option<(u32, Vec<Hash>, Hash)>,
    /// How far this person had read before they looked this time.
    pub read: Option<Moment>,
    /// How many member changes were looked at.
    pub events: usize,
    /// Who has been slowed down lately, for telling the admins about a flood.
    pub flood: HashMap<Hash, Flood>,
    pub flooder: Option<Hash>,
    /// When someone last called this person by name.
    pub called: HashMap<Hash, i64>,
    /// Who still has to be told what the room's name and picture of this person are.
    pub greeted: bool,
    /// Until when it is left alone, after something of it couldn't be stored.
    pub rests: Option<Instant>,
    /// What people are called whose coming isn't known yet.
    pub early: Vec<Signed<Named>>,
    /// When to look whether the others need new spare addresses of this device.
    pub spares_due: Option<Instant>,
    /// The epoch in which this device has let others go first with theirs.
    pub spares_turn: Option<Hash>,
    /// For how many seconds there has been a link, until that is enough.
    pub linked: u32,
    /// The names that others were asked for, and when.
    pub names_asked: HashMap<u64, Instant>,
    /// What others know, if some of it is about people whose coming isn't known here yet.
    pub names_offered: HashMap<Hash, Vec<(u64, Moment)>>,
    /// When to ask around for names that are still missing, and how many times this was in vain.
    pub names_due: Option<(Instant, u32)>,
}

impl Place {
    pub fn new(room: Room) -> Self {
        let kind = room.list().kind.clone().unwrap_or(Kind::Room);
        let events = room.list().events.len();
        Self {
            room,
            kind,
            beats: HashMap::new(),
            far: HashMap::new(),
            packing: HashMap::new(),
            loaded: PAGE,
            after: PAGE,
            around: None,
            top: None,
            came: false,
            new: None,
            late: None,
            read: None,
            events,
            flood: HashMap::new(),
            flooder: None,
            called: HashMap::new(),
            greeted: false,
            rests: None,
            early: vec![],
            spares_due: Some(Instant::now()),
            spares_turn: None,
            names_asked: HashMap::new(),
            names_offered: HashMap::new(),
            names_due: None,
            linked: 0,
        }
    }

    pub fn is_room(&self) -> bool {
        matches!(self.kind, Kind::Room)
    }

    pub fn is_direct(&self) -> bool {
        matches!(self.kind, Kind::Direct(_))
    }

    /// The other person of a direct message.
    pub fn with(&self, me: &Hash) -> Option<Hash> {
        let Kind::Direct(p) = &self.kind else { return None };
        // Both may go by a new identity since the chat began.
        let l = self.room.list();
        let made = l.events.iter().find_map(|e| match &e.did {
            warble_sync::members::Did::Made { by } => Some(*by),
            _ => None,
        });
        let me = l.now(me);
        [Some(p.id()), made].into_iter().flatten().map(|w| l.now(&w)).find(|w| *w != me)
    }
}

/// A device this one may be linked to.
#[derive(Clone)]
pub struct Known {
    pub person: Hash,
    pub card: DeviceCard,
    pub dial: bool,
    /// They are this person, or in a chat or a small room with them.
    pub close: bool,
    /// When they were last here.
    pub seen: i64,
    /// They are blocked, and share no room with this person. They don't get a link, so to them it looks as if this person
    /// were never online.
    pub shut: bool,
    /// A room or chat with them allows the public relays.
    pub public: bool,
}

/// What has to be shown anew.
#[derive(Default, PartialEq)]
pub struct Dirty {
    pub me: bool,
    pub everyone: bool,
    pub people: BTreeSet<Hash>,
    pub rooms: BTreeSet<Hash>,
    /// Rooms, and people who haven't answered a message request yet.
    pub chats: BTreeSet<Hash>,
    /// The chat that is open may look different by now, although nothing happened.
    pub open: bool,
    pub requests: bool,
    pub files: bool,
    pub peers: bool,
    pub doors: bool,
    pub record: bool,
}

/// Why the core's loop ended.
pub enum End {
    Stop,
    /// This device got another identity or address.
    Again,
    /// It was signed out, so nothing about anyone may be left here.
    Out,
}

/// What stays when a device is signed out.
pub const OUT: &[&str] = &["port"];

/// This device starts over in a moment.
pub struct Leaves {
    pub since: Instant,
    /// Who doesn't know yet of everything that it said in each room.
    pub left: HashMap<Hash, Vec<Hash>>,
}

pub struct Node {
    pub dir: PathBuf,
    pub bots_dir: PathBuf,
    /// See [`Config::build`].
    pub build: String,
    /// What the next start doesn't have to check again, until it is stored.
    checked: Option<Vec<Checked>>,
    /// The program behind this bot, if this is one that has one.
    pub program_dir: Option<PathBuf>,
    pub talks: crate::program::Talks,
    pub machine: Machine,
    pub outside: bool,
    pub crowd: usize,
    pub spare: u64,
    /// The port that was set by hand, or 0.
    pub port: u16,
    pub store: Store,
    pub account: Account,
    pub me: Me,
    pub net: Net,
    pub jobs: Jobs,
    pub out: mpsc::UnboundedSender<Event>,
    pub hub: Arc<media::Hub>,
    pub papers: Papers,
    /// The time for dating things: the clock, set right by the friends' clocks if it is off.
    pub now: i64,
    pub shift: i64,
    pub places: BTreeMap<Hash, Place>,
    pub known: HashMap<Hash, Known>,
    pub heard: HashMap<Hash, Heard>,
    pub keeps: Keeps,
    /// What this person is told about in rooms for which they haven't chosen anything.
    pub usual: Tell,
    pub kept: Kept,
    pub open: Option<(Secrets, Instant)>,
    pub looking: Option<Hash>,
    /// When this person came back to Warble. What was said before that and only comes now is new to them.
    pub here_since: i64,
    /// How far this person has read where their other devices don't know it yet, and when to tell them.
    pub to_mark: BTreeMap<Hash, (crate::own::ReadMark, Instant)>,
    /// When their other devices were told last.
    pub marked: Option<Instant>,
    /// Notes of this person that newer ones have replaced.
    pub outdated: Vec<Hash>,
    pub dirty: Dirty,
    pub sent_people: HashMap<Hash, PersonView>,
    pub sent_rooms: HashMap<Hash, RoomView>,
    pub sent_direct: HashMap<Hash, Vec<Talker>>,
    pub sent_online: Option<bool>,
    pub quiet: Option<Quiet>,
    /// The other devices of this person that were there at the last look.
    pub sent_near: BTreeSet<Hash>,
    pub files: Files,
    pub calls: Calls,
    pub doors: Doors,
    /// The pictures that were deleted last from rooms, by their names, in case one should come back.
    pub emoji_gone: VecDeque<(Hash, String, warble_sync::log::FileRef)>,
    /// The rooms that this person has left while nobody was there to hear it.
    pub byes: HashMap<Hash, crate::bye::Bye>,
    pub ladder: Ladder,
    pub bots: crate::bots::Bots,
    pub hold: crate::hold::Hold,
    pub tags: Tags,
    pub spots: Spots,
    pub helps: Helping,
    pub host: Offer,
    pub beat_due: Option<Instant>,
    /// When another device was last asked about a room that this one doesn't have, and whether to ask it again.
    pub unknown: HashMap<(Hash, Hash), (Instant, bool)>,
    /// Whether someone was told that the clock is wrong, and how sure that was.
    pub clock_told: Option<bool>,
    /// Whether most friends who were heard from since this computer's clock was last set have about the same time.
    pub clock_fits: bool,
    /// What the clock said when it was looked at last, and when that was.
    pub clock_was: (i64, Instant),
    /// What the rooms have in memory may not be what is stored.
    stale: Option<Instant>,
    /// When they were last read again.
    read: Option<Instant>,
    /// Nothing can be saved here at the moment, and this is when to try again whether that is over.
    pub cant_save: Option<Instant>,
    /// What is in the message boxes and couldn't be saved yet.
    pub unkept: HashMap<Hash, (String, Option<Hash>)>,
    /// Which file the database is.
    db: Option<FileMark>,
    /// The file of the database is damaged.
    broken: bool,
    /// When something may have to appear that waits for its time.
    pub next_show: Option<i64>,
    /// What was to show by then has been shown.
    pub shown: i64,
    /// Whether there was no network, and in which rooms nobody could be reached for want of a common version.
    pub apart: (bool, BTreeSet<Hash>),
    /// The chat that is open, the way it was shown last.
    pub sent_chat: Option<Box<crate::api::ChatView>>,
    /// How many messages are unread in each room, as far as they were counted.
    pub counted: std::cell::RefCell<HashMap<Hash, crate::chat::Counted>>,
    /// Rooms with so many new messages that they are marked as read bit by bit, see [`Node::read_on`].
    pub reading: BTreeMap<Hash, (i64, i64)>,
    /// Messages that came faster than anyone types, and when each of them shows.
    pub slowed: Vec<(i64, Hash, Hash)>,
    /// What came while this device was off: when to tell of it, the room, and which message.
    pub caught_up: Vec<(Instant, Hash, Hash)>,
    pub began: Instant,
    /// What the others were told last that this person says about themselves.
    pub status_told: String,
    pub end: Option<End>,
    /// The rooms that still have to begin again, because there was no space on the disk for it.
    pub again: HashSet<Hash>,
    /// This device goes on with a new key or as someone new, and that is stored already. It starts over in a moment, and
    /// until then it still goes by the old one, but nothing it hears counts any more.
    pub moved_on: bool,
    /// What comes in parts at the moment, from each device.
    pub pieces: HashMap<Hash, Pieces>,
    pub leaves: Option<Leaves>,
    /// It has just started, so the rooms go out without what takes long to work out. That follows right after.
    pub brief: bool,
    /// The chat to tell of before all others.
    first: Option<Hash>,
    /// Asks another computer for a bot to run here.
    pub turning: Option<tokio::task::AbortHandle>,
    /// The bot that this device becomes once the person who was signed in here is out.
    pub turns: bool,
    /// What was written in a room that this device is still being let into, and since when each waits.
    pub unsent: Vec<(Instant, Cmd)>,
    /// Messages whose files are being encrypted, each with a number of its own.
    pub sealing: Vec<(u64, Cmd)>,
    ticks: u64,
    /// When this device last gave itself new keys in a room.
    renewed: Option<Instant>,
    refused: VecDeque<String>,
    /// What [`crate::Cmd::Still`] brought.
    pub still: Option<Vec<u8>>,
    /// The one from the last time couldn't be deleted yet.
    old_still: bool,
}

/// Opens the account or waits until there is one, then serves it. When it says that it has stopped, the store is closed.
pub async fn run(
    c: Config,
    store: Store,
    todo: mpsc::UnboundedReceiver<Cmd>,
    out: mpsc::UnboundedSender<Event>,
    hub: Arc<media::Hub>,
    shelf: crate::papers::Shared,
    still: &std::sync::mpsc::Sender<Vec<u8>>,
) {
    // The window waits for it, so it comes before everything else.
    if let Ok(Some((at, s))) = store.get::<(i64, Vec<u8>)>(STILL) {
        // Every end writes down when it was. An older version, which doesn't know of the picture, may have been here since.
        if store.get::<i64>(CLOCK).is_ok_and(|c| c == Some(at)) {
            let _ = still.send(s);
        }
    }
    serve(c, store, todo, &out, hub, shelf).await;
    let _ = out.send(Event::Stopped);
}

async fn serve(
    c: Config,
    mut store: Store,
    mut todo: mpsc::UnboundedReceiver<Cmd>,
    out: &mpsc::UnboundedSender<Event>,
    hub: Arc<media::Hub>,
    shelf: crate::papers::Shared,
) {
    if let Ok(Some(link)) = store.get("invited") {
        let _ = out.send(Event::Invited(link));
    }
    let (mut signed_in, mut key) = (false, zeroize::Zeroizing::new(c.key));
    let mut db = mark_of(&c.dir);
    loop {
        match Account::load(&store) {
            Ok(Some(_)) => {}
            Ok(None) => {
                // Without that, the database itself got lost, and the files may still be of use with a copy of it. And if
                // the folder was replaced meanwhile, they belong to someone else.
                if let Ok(Some(true)) = store.get(CLEARED)
                    && mark_of(&c.dir) == db
                    && crate::files::clear(&c.dir)
                {
                    let _ = store.unset(CLEARED);
                }
                match crate::bots::turn(&store) {
                    Ok(true) => {
                        if signed_in {
                            let _ = out.send(Event::Fresh);
                        }
                        continue;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!("this device can't become a bot: {e}");
                        let _ = store.unset(TURNS);
                        let _ = (out.send(Event::Fresh), out.send(Event::Linking(Linking::Failed)));
                    }
                }
                if !crate::doors::hall(&c, &store, &mut todo, out).await {
                    break;
                }
                continue;
            }
            Err(e) => {
                warn!("the account can't be read: {e}");
                cant_start(&c.dir, &e, out);
                break;
            }
        }
        match Node::start(&c, store, out.clone(), hub.clone(), shelf.clone()).await {
            Ok((mut n, incoming, opens, work)) => {
                signed_in = true;
                n.db = db;
                n.serve(incoming, opens, work, &mut todo).await;
                let over = !matches!(n.end, Some(End::Again | End::Out));
                // Whoever quits before the bot starts is gone from here all the same.
                if over
                    && n.turns
                    && let Err(e) = n.signed_out()
                {
                    warn!("the next start signs this person out: {e}");
                }
                n.close().await;
                let stays = n.stays();
                let still = n.still.take().filter(|_| matches!(n.end, Some(End::Stop)) && !n.turns);
                store = n.store;
                let kept = match still {
                    Some(s) => store.set(CLOCK, &n.now).and_then(|()| store.set(STILL, &(n.now, s))),
                    // It is gone already, unless the disk was full.
                    None => store.unset(STILL),
                };
                if let Err(e) = kept {
                    warn!("the picture for the next start can't be changed: {e}");
                }
                if matches!(n.end, Some(End::Out)) {
                    // Something may have been written since, such as a text that was still in a message box.
                    if let Err(e) = store.clear(stays) {
                        warn!("something may be left of who was signed in here: {e}");
                    }
                    // If the folder was replaced meanwhile, the database in it is someone else's.
                    if let Some(new) = &c.new_key
                        && mark_of(&c.dir) == db
                    {
                        store = match anew(&c.dir, store, &mut key, new).await {
                            Ok(s) => s,
                            Err(e) => {
                                warn!("the database can't begin anew: {e}");
                                let _ = out.send(Event::CantStart);
                                break;
                            }
                        };
                        db = mark_of(&c.dir);
                    }
                }
                if over {
                    break;
                }
            }
            Err(e) => {
                warn!("the core couldn't start: {e}");
                cant_start(&c.dir, &e, out);
                break;
            }
        }
    }
}

/// One step of the clock, and how many it takes at once while there is no call.
const STEP: Duration = Duration::from_millis(50);
const CALM: u32 = 4;

/// Tells a file from another one with the same name.
#[cfg(unix)]
type FileMark = (u64, u64);
#[cfg(not(unix))]
type FileMark = ();

fn mark_of(dir: &Path) -> Option<FileMark> {
    let m = std::fs::metadata(dir.join("warble.db")).ok()?;
    #[cfg(unix)]
    return Some((std::os::unix::fs::MetadataExt::dev(&m), std::os::unix::fs::MetadataExt::ino(&m)));
    #[cfg(not(unix))]
    {
        let _ = m;
        Some(())
    }
}

/// Begins a new database with a new key for a device that was signed out. Something of the old one may still be on the
/// disk or in a backup, and with this nothing opens that any more.
async fn anew(dir: &Path, old: Store, key: &mut [u8; 32], new: &crate::NewKey) -> Res<Store> {
    let (port, turns) = (old.get::<u16>("port")?, old.get::<Found>(TURNS).ok().flatten());
    let cleared = old.get::<bool>(CLEARED)?;
    drop(old);
    // Another name first: if that doesn't work, nothing was touched, and the old one goes on.
    match std::fs::rename(dir.join("warble.db"), dir.join(GOING)) {
        // Until the new key is stored, the old one still fits, so nothing is lost if it all ends here.
        Ok(()) => {
            clear_old(dir);
            let new = new.clone();
            if let Ok(Some(k)) = tokio::task::spawn_blocking(move || new()).await {
                *key = k;
            }
        }
        Err(e) => warn!("the old database stays, but there is nothing in it: {e}"),
    }
    let store = Store::open(&dir.join("warble.db"), key)?;
    if let Some(p) = port {
        store.set("port", &p)?;
    }
    if let Some(f) = turns {
        store.set(TURNS, &f)?;
    }
    // The files next to it are still to go.
    if let Some(c) = cleared {
        store.set(CLEARED, &c)?;
    }
    Ok(store)
}

/// The database of a device that was signed out, until it is deleted.
const GOING: &str = "warble.db.old";

/// Deletes what is left of the old database, also if that broke off the last time.
pub fn clear_old(dir: &Path) {
    if !dir.join(GOING).exists() {
        return;
    }
    // The first two belong to it as long as there is no new one. They would count for that.
    let new = dir.join("warble.db").exists();
    for f in ["warble.db-wal", "warble.db-shm", GOING].iter().skip(if new { 2 } else { 0 }) {
        match std::fs::remove_file(dir.join(f)) {
            Err(e) if e.kind() != ErrorKind::NotFound => warn!("{f} of the old database stays: {e}"),
            _ => {}
        }
    }
    let kept = format!("warble.db{}", warble_sync::store::KEPT);
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if f.file_name().to_string_lossy().starts_with(&kept)
            && let Err(e) = std::fs::remove_file(f.path())
        {
            warn!("a file of the old database stays: {e}");
        }
    }
    crate::settle(dir);
}

/// What is stored to see whether that works.
const TRY: &str = "try to save";

/// This file is there while the database may be damaged.
pub const BROKEN: &str = "damaged";

/// The next start looks at all of the database before anything else.
fn note_broken(dir: &Path) {
    tracing::error!("the file of the database is damaged");
    if let Err(e) = std::fs::write(dir.join(BROKEN), "") {
        warn!("the next start doesn't know of it: {e}");
    }
}

fn cant_start(dir: &Path, why: &Fail, out: &mpsc::UnboundedSender<Event>) {
    if matches!(why, Fail::Broken) {
        note_broken(dir);
        let _ = out.send(Event::Broken);
    }
    let _ = out.send(Event::CantStart);
}

/// Something new shows at once. While more and more comes, it is gathered for this long, so that showing it takes no time
/// from the rest.
const GATHER: Duration = Duration::from_millis(30);

/// How often to try whether things can be saved again.
const SAVES: Duration = Duration::from_secs(10);

/// Nobody has to answer for this long before Warble asks around, and it asks again after this long.
const QUIET: Duration = Duration::from_secs(20);

/// Where [`crate::Cmd::Still`] is kept.
const STILL: &str = warble_sync::store::STILL;

/// No relay lets this device in, and no friend is there.
pub struct Quiet {
    since: Instant,
    /// When to ask around.
    next: Instant,
    /// Whether anyone answered the last time.
    heard: Arc<AtomicBool>,
}

/// Whether the system knows a way to the internet. Nothing is sent to find out.
fn has_route() -> bool {
    let to = |here: &str, there: &str| std::net::UdpSocket::bind(here).and_then(|s| s.connect(there)).is_ok();
    to("0.0.0.0:0", "192.0.2.1:9") || to("[::]:0", "[2001:db8::1]:9")
}

/// The time for waiting, which nobody can set.
pub fn ticks() -> i64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    // Nothing that ever happened is close to this.
    (1 << 40) + i64::try_from(START.elapsed().as_millis()).unwrap_or(0)
}

pub fn clock() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Opens the way to the others. See [`Net::new`].
type Opens = tokio::task::JoinHandle<warble_net::Result<()>>;

impl Node {
    async fn start(
        c: &Config,
        store: Store,
        out: mpsc::UnboundedSender<Event>,
        hub: Arc<media::Hub>,
        shelf: crate::papers::Shared,
    ) -> Res<(Self, warble_net::Incoming, Opens, mpsc::UnboundedReceiver<Job>)> {
        let account = Account::load(&store)?.ok_or("nobody is signed in")?;
        let me = account.me()?;
        let options = Options {
            address: account.address,
            device: me.device,
            key: Key::from_seed(&account.device),
            port: if c.port == 0 { store.get("port")?.unwrap_or(0) } else { c.port },
            outside: c.outside,
        };
        // The way out opens beside the rooms, because neither needs the other.
        let (net, incoming, opens) = Net::new(options);
        let opens = tokio::spawn(opens);
        let (jobs, work) = mpsc::unbounded_channel();
        let now = clock();
        if let Some(was) = store.get::<i64>(CLOCK)?.filter(|was| *was > now) {
            store.keep_shown(was, now)?;
        }
        store.set(CLOCK, &now)?;
        let (mut places, mut closed) = (BTreeMap::new(), 0);
        let cx = room::Cx { store: &store, me: &me, now, tick: ticks() };
        let (rooms, checked) = Room::open_all(cx, store.rooms()?, &c.build);
        for (id, r) in rooms {
            match r {
                Ok(r) => {
                    if r.unread() > 0 {
                        warn!("{} entries of a room are from another version, so they don't count", r.unread());
                    }
                    places.insert(id, Place::new(r));
                }
                // Without it, everything would look as if that room had never been there.
                Err(e @ room::RoomError::Store(StoreError::Broken)) => return Err(e.into()),
                Err(e) => {
                    closed += 1;
                    warn!("a room can't be opened: {e}");
                }
            }
        }
        let kept = kept(&store)?;
        let helps = store.get("helps")?.unwrap_or_default();
        let upload = store.get("upload")?.unwrap_or(0);
        hub.start(me.device, net.clone());
        let who = |n: String| crate::own::hash(n.split_once(' ')?.1);
        for (n, v) in store.all::<u32>("volume ")? {
            who(n).into_iter().for_each(|w| hub.volume(&w, v));
        }
        for (n, yes) in store.all::<bool>("hush ")? {
            who(n).into_iter().for_each(|w| hub.hush(&w, yes));
        }
        let tags = Tags::load(&store, &me.device)?;
        let spots = Spots::load(&store)?;
        let mut n = Self {
            dir: c.dir.clone(),
            bots_dir: c.bots.clone(),
            build: c.build.clone(),
            checked,
            machine: c.machine.clone(),
            outside: c.outside,
            crowd: c.crowd,
            spare: c.spare,
            port: c.port,
            files: Files::new(&store)?,
            store,
            account,
            me,
            net,
            jobs: Jobs(jobs),
            out,
            hub,
            papers: Papers::new(shelf),
            now,
            shift: 0,
            places,
            known: HashMap::new(),
            heard: HashMap::new(),
            keeps: Keeps::default(),
            usual: Tell::default(),
            kept,
            open: None,
            looking: None,
            here_since: now,
            to_mark: BTreeMap::new(),
            marked: None,
            outdated: vec![],
            dirty: Dirty {
                me: true,
                everyone: true,
                requests: true,
                files: true,
                peers: true,
                doors: true,
                ..Dirty::default()
            },
            sent_people: HashMap::new(),
            sent_rooms: HashMap::new(),
            sent_direct: HashMap::new(),
            sent_online: None,
            quiet: None,
            sent_near: BTreeSet::new(),
            calls: Calls::default(),
            doors: Doors::default(),
            emoji_gone: VecDeque::new(),
            byes: HashMap::new(),
            ladder: Ladder::default(),
            bots: crate::bots::Bots::new(c.beside),
            program_dir: c.program.clone(),
            brief: true,
            first: c.first,
            talks: crate::program::Talks::default(),
            hold: crate::hold::Hold::default(),
            tags,
            spots,
            helps,
            host: Offer::new(upload),
            beat_due: Some(Instant::now()),
            unknown: HashMap::new(),
            clock_told: None,
            clock_fits: false,
            clock_was: (self::clock(), Instant::now()),
            stale: None,
            read: None,
            cant_save: None,
            unkept: HashMap::new(),
            db: None,
            broken: false,
            counted: Default::default(),
            reading: BTreeMap::new(),
            next_show: None,
            shown: now,
            apart: (false, BTreeSet::new()),
            sent_chat: None,
            slowed: vec![],
            caught_up: vec![],
            began: Instant::now(),
            status_told: String::new(),
            end: None,
            again: HashSet::new(),
            moved_on: false,
            pieces: HashMap::new(),
            leaves: None,
            turning: None,
            turns: false,
            unsent: vec![],
            sealing: vec![],
            ticks: 0,
            renewed: None,
            refused: VecDeque::new(),
            still: None,
            old_still: false,
        };
        if closed > 0 {
            n.tell(Event::CantOpen(closed));
        }
        n.load_keeps()?;
        n.status_told = n.status().map(|s| s.0).unwrap_or_default();
        for who in n.keeps.all("hush/").filter_map(|(w, _)| crate::own::hash(w)) {
            n.hub.hush(&who, true);
        }
        n.load_marks()?;
        n.load_reading()?;
        n.turn_after_all()?;
        for who in n.keeps.all("block/").filter_map(|(w, _)| crate::own::hash(w)) {
            n.hub.hush(&who, true);
        }
        // What changed right before this was closed may not be in the copy that friends hold.
        n.load_hold()?;
        n.hold.due = true;
        n.load_doors()?;
        n.load_byes()?;
        n.sweep_files()?;
        n.miss_files()?;
        n.bring_to_life();
        for id in n.places.keys().copied().collect::<Vec<_>>() {
            n.note_names(&id)?;
        }
        for id in n.places.keys() {
            n.dirty.rooms.insert(*id);
            n.dirty.chats.insert(*id);
        }
        Ok((n, incoming, opens, work))
    }

    async fn serve(
        &mut self,
        mut inc: warble_net::Incoming,
        mut opens: Opens,
        mut work: mpsc::UnboundedReceiver<Job>,
        todo: &mut mpsc::UnboundedReceiver<Cmd>,
    ) {
        let hub = self.hub.clone();
        let net = self.net.clone();
        // Voice doesn't wait for anything else.
        let voice = tokio::spawn(async move {
            while let Some((from, b)) = inc.packets.recv().await {
                hub.packet(&net, from, b);
            }
        });
        let hub = self.hub.clone();
        let net = self.net.clone();
        let streams = tokio::spawn(async move {
            while let Some((from, about, r)) = inc.streams.recv().await {
                hub.clone().stream(net.clone(), from, about, r);
            }
        });
        let mut last = Instant::now();
        let mut shown = Instant::now();
        self.step(|_| Ok(()));
        // The other chats follow right after the one that shows, and so do the codes of the rooms.
        let first = self.first.take().and_then(|c| self.chat_room(&c)).filter(|r| self.dirty.chats.contains(r));
        let others = first.map(|r| std::mem::replace(&mut self.dirty.chats, [r].into()));
        if let Some(r) = first {
            // The line above the new messages is in its first picture, or everything would jump when it comes.
            let read = self.read_to(&r);
            self.places.get_mut(&r).into_iter().for_each(|p| p.read = read);
            if let Err(e) = self.mark_new(&r) {
                warn!("what is new shows a moment later: {e}");
            }
        }
        self.flush();
        let heads = others.iter().flatten().filter(|r| Some(**r) != first).filter_map(|r| {
            let head = self.chat_head(r);
            head.unwrap_or_else(|e| {
                warn!("what is new in a chat shows a moment later: {e}");
                None
            })
        });
        let heads: Vec<_> = heads.collect();
        if !heads.is_empty() {
            self.tell(Event::Heads(heads));
        }
        self.tell(Event::Loaded);
        self.brief = false;
        // From here on something may change, so the picture of how it was doesn't hold any more.
        self.forget_still();
        if let Some(c) = self.checked.take()
            && let Err(e) = self.store.set(CHECKED, &c)
        {
            warn!("the next start checks all signatures again: {e}");
        }
        self.dirty.rooms.extend(self.places.keys());
        self.dirty.chats.extend(others.into_iter().flatten().filter(|r| Some(*r) != first));
        self.flush();
        // By now everything shows. All that people do from here on needs the way out, or may.
        let opened = match (&mut opens).await {
            Ok(r) => r.map_err(Fail::from).and_then(|()| self.keep_port()),
            Err(e) => Err(Fail::Said(e.to_string())),
        };
        if let Err(e) = opened {
            warn!("the core couldn't start: {e}");
            self.tell(Event::CantStart);
            self.end = Some(End::Stop);
        }
        while self.end.is_none() {
            // Whichever is ready gets its turn, so that a flood of one kind never holds up the others.
            tokio::select! {
                e = inc.events.recv() => match e {
                    Some(e) => self.step(|n| n.on_net(e)),
                    None => break,
                },
                j = work.recv() => if let Some(j) = j {
                    self.step(|n| { j(n); Ok(()) });
                },
                // Whoever goes on as someone new does everything else as that.
                c = todo.recv(), if !self.moved_on => match c {
                    Some(Cmd::Stop) | None => self.end = Some(End::Stop),
                    Some(c) => self.step(|n| n.command(c)),
                },
                // The next step of the clock may be further away than that.
                () = tokio::time::sleep_until((shown + GATHER).into()), if self.dirty != Dirty::default() => {}
                () = tokio::time::sleep_until((last + STEP * self.steps()).into()) => {
                    last = Instant::now();
                    self.step(Self::tick);
                    if self.dirty != Dirty::default() {
                        shown = Instant::now();
                    }
                    self.flush();
                }
            }
            if shown.elapsed() >= GATHER && self.dirty != Dirty::default() {
                shown = Instant::now();
                self.flush();
            }
        }
        let _ = self.store.set(CLOCK, &self.now);
        voice.abort();
        streams.abort();
    }

    /// Whatever can't be deleted now is deleted later, as on a full disk.
    fn forget_still(&mut self) {
        let gone = self.store.unset(STILL);
        self.old_still = gone.is_err();
        if let Err(e) = gone {
            warn!("the picture from the last time is still there: {e}");
        }
    }

    /// Does one thing, and everything that follows from it.
    fn step(&mut self, f: impl FnOnce(&mut Self) -> Res) {
        if let Err(e) = self.look_at_clock() {
            tracing::error!("the chats couldn't be put right after the clock was: {e}");
        }
        let over = self.moved_on;
        match f(self) {
            Ok(()) => {}
            // This is about to start anew under another identity, and what no longer works here isn't worth telling anyone.
            Err(e) if over => debug!("left undone: {e}"),
            Err(Fail::Locked) => self.tell(Event::NeedsLock),
            Err(Fail::Version) => tracing::warn!("they use another version"),
            Err(Fail::Broken) => self.is_broken(),
            Err(e @ (Fail::Old | Fail::Newer | Fail::Key | Fail::Unread(..) | Fail::Gone(_) | Fail::Said(_))) => {
                debug!("refused: {e}");
                self.refused.push_back(e.to_string());
            }
        }
        for _ in 0..100 {
            self.pump();
            if self.dirty.peers {
                self.dirty.peers = false;
                self.refresh_peers();
            } else {
                break;
            }
        }
        while let Some(s) = self.refused.pop_front() {
            self.tell(Event::Refused(s));
        }
        if room::has_failed() {
            // While a full disk refuses one message after the other, once a second is enough. What is stored meanwhile
            // is put right as well.
            let next = self.read.map_or_else(Instant::now, |t| t + Duration::from_secs(1));
            self.stale.get_or_insert(next);
            self.not_saved();
        }
        if self.stale.is_some_and(|t| t <= Instant::now()) {
            self.read_again();
        }
    }

    /// Something couldn't be stored, for example because the disk is full. Every room goes back to what is, or it would
    /// go on as if it had the rest.
    pub fn read_again(&mut self) {
        warn!("something couldn't be stored, so the rooms are read again");
        (self.stale, self.read) = (None, Some(Instant::now()));
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            if let Err(e) = self.read_room(&id) {
                warn!("a room can't be read again: {e}");
                self.stale = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        // If this failed as well, it is tried again anyway.
        room::has_failed();
    }

    /// Something couldn't be saved. The person hears of it once, because messages that others send now are missing here
    /// until it works again.
    pub fn not_saved(&mut self) {
        if self.cant_save.replace(Instant::now() + SAVES).is_none() {
            if matches!(self.store.set(TRY, &()), Err(StoreError::Broken)) {
                self.is_broken();
            } else if !self.broken {
                self.tell(Event::CantSave(true));
            }
        }
    }

    /// The file of the database is damaged, which only shows when that part of it is read.
    fn is_broken(&mut self) {
        if !std::mem::replace(&mut self.broken, true) {
            note_broken(&self.dir);
            self.tell(Event::Broken);
        }
    }

    /// Whether the database is still where it was opened. Linux and macOS let someone delete or replace it meanwhile, and
    /// then everything is written to a file that is gone once this ends.
    pub fn is_in_place(&self) -> bool {
        self.db.is_none() || mark_of(&self.dir) == self.db
    }

    /// What is in the message boxes, also where it couldn't be saved yet.
    pub fn drafts(&self) -> Res<Vec<(Hash, String, Option<Hash>)>> {
        let mut all = self.store.drafts()?;
        all.retain(|(c, ..)| !self.unkept.contains_key(c));
        all.extend(self.unkept.iter().map(|(c, (text, re))| (*c, text.clone(), *re)));
        Ok(all)
    }

    /// Puts something into a message box or empties it. What couldn't be saved there before doesn't count any more.
    pub fn set_draft(&mut self, chat: &Hash, text: &str, re: Option<&Hash>) -> Res {
        self.store.set_draft(chat, text, re)?;
        self.unkept.remove(chat);
        Ok(())
    }

    /// Saves what is in the message boxes. That also holds what couldn't be sent, and the boxes don't say it a second
    /// time, so what fails is tried again once there is space.
    pub fn keep_drafts(&mut self) {
        let store = &self.store;
        self.unkept.retain(|chat, (text, re)| match store.set_draft(chat, text, re.as_ref()) {
            Ok(()) => false,
            Err(e) => {
                warn!("what is in a message box isn't kept yet: {e}");
                true
            }
        });
        // With every letter comes another one, which isn't to put off the next look.
        if !self.unkept.is_empty() && self.cant_save.is_none() {
            self.not_saved();
        }
    }

    /// Looks whether things can be saved again.
    fn saves_tick(&mut self) {
        if self.cant_save.is_none_or(|t| t > Instant::now()) {
            return;
        }
        // About as much as a few messages need, both in the database and next to it, where the files are.
        let some = vec![0_u8; 64 * 1024];
        let file = crate::files::folder(&self.dir).join("try.part");
        let there = self.is_in_place() && self.store.set(TRY, &some).is_ok() && std::fs::write(&file, &some).is_ok();
        let _ = (self.store.unset(TRY), std::fs::remove_file(&file));
        if there {
            self.cant_save = None;
            self.tell(Event::CantSave(false));
            self.keep_drafts();
            self.look_for_files_anew();
        } else {
            self.cant_save = Some(Instant::now() + SAVES);
        }
    }

    fn read_room(&mut self, id: &Hash) -> Res {
        let cx = cx!(self);
        let p = self.places.get_mut(id).ok_or("there is no such room")?;
        p.rests = Some(Instant::now() + Duration::from_secs(5));
        self.dirty.chats.insert(*id);
        self.dirty.rooms.insert(*id);
        self.dirty.peers = true;
        p.room.read_again(cx)?;
        p.events = p.events.min(p.room.list().events.len());
        if self.again.contains(id) {
            self.begin_again(id)?;
            self.again.remove(id);
            self.note_again(false);
        }
        Ok(())
    }

    /// Before something is done in a room. If it couldn't store something before, it is read again now, so that whoever
    /// writes there hears of it only if there is still no space on the disk.
    pub fn wake(&mut self, id: &Hash) -> Res {
        if self.places.get(id).is_some_and(|p| p.room.rests()) { self.read_room(id) } else { Ok(()) }
    }

    /// Notes who is here now, for when they are gone the next time that this device looks.
    fn note_seen(&self) {
        let here = self.sent_people.iter().filter(|(_, v)| v.online).map(|(w, _)| w);
        let done = self.store.together(|| {
            for who in here.filter(|w| **w != self.me.id) {
                self.store.set(&format!("seen {}", who.hex()), &clock())?;
            }
            Ok::<_, Fail>(())
        });
        if let Err(e) = done {
            debug!("when others were last here can't be kept: {e}");
        }
    }

    async fn close(&mut self) {
        self.stop_turning();
        if !self.moved_on && !matches!(self.end, Some(End::Out)) {
            self.tell_marks(|_| true);
            self.keep_drafts();
        }
        if matches!(self.end, Some(End::Stop)) {
            self.note_seen();
            if let Err(e) = self.keep_unsent() {
                warn!("something that wasn't sent yet is lost: {e}");
            }
        } else {
            self.give_back_unsent();
        }
        let bots = self.stop_bots().await;
        self.leave_voice();
        let beat = Signal::Beat(Beat { bye: true, time: self.now, ..Beat::default() });
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            self.signal(&id, &beat, false);
        }
        self.pump();
        tokio::time::sleep(Duration::from_millis(if self.net.links().is_empty() { 0 } else { 150 })).await;
        self.close_doors().await;
        self.stop_relay().await;
        self.net.stop().await;
        self.hub.stop();
        // Once this is over the program may end, or the same bots may start again.
        if tokio::time::timeout(Duration::from_secs(3), bots.join_all()).await.is_err() {
            warn!("a bot takes too long to stop");
        }
    }

    /// Keeps where this device listens, so that others find it there the next time.
    fn keep_port(&self) -> Res {
        let port = self.net.port();
        if self.store.get("port")? != Some(port) {
            self.store.set("port", &port)?;
        }
        Ok(())
    }

    pub fn tell(&self, e: Event) {
        let _ = self.out.send(e);
    }

    // ---- doing things in rooms ----

    pub fn act(&mut self, room: &Hash, a: Act) -> Res<Hash> {
        self.wake(room)?;
        let cx = cx!(self);
        let p = self.places.get_mut(room).ok_or("there is no such room")?;
        let done = p.room.act(cx, a);
        if done.is_err() {
            // It may be shown as done already, so it is told again how the room really is.
            self.sent_rooms.remove(room);
            self.dirty.rooms.insert(*room);
        }
        Ok(done?)
    }

    pub fn say(&mut self, room: &Hash, what: &What) -> Res<Hash> {
        self.wake(room)?;
        let cx = cx!(self);
        let p = self.places.get_mut(room).ok_or("there is no such chat")?;
        let h = p.room.say(cx, what)?;
        self.dirty.chats.insert(*room);
        if let What::Delete { of } = what {
            self.files_of_deleted(room, of)?;
        }
        Ok(h)
    }

    /// Tells a room what this person is called there.
    pub fn go_by(&mut self, room: &Hash, p: Profile) -> Res {
        self.wake(room)?;
        let cx = cx!(self);
        self.places.get_mut(room).ok_or("there is no such chat")?.room.introduce(cx, p)?;
        self.dirty.chats.insert(*room);
        Ok(())
    }

    pub fn signal(&mut self, room: &Hash, s: &Signal, signed: bool) {
        let cx = cx!(self);
        if let Some(p) = self.places.get_mut(room)
            && let Err(e) = p.room.signal(cx, pack(s), signed)
        {
            debug!("a signal wasn't sent: {e}");
        }
    }

    pub fn send(&self, to: &Hash, w: &Wire) {
        let Some(l) = self.net.link(to) else { return };
        let b = pack(w);
        if let Some(all) = pieces(&b, MESSAGE) {
            return all.for_each(|(left, p)| l.send(pack(&Wire::Piece(left, p.to_vec()))));
        }
        match w {
            Wire::Call { msg, .. } if msg.is_big() => l.send_keys(b),
            Wire::Call { .. } => l.send_first(b),
            // Others don't have to wait for this.
            Wire::Copy(_) | Wire::Names(..) => l.send_big(b),
            _ => l.send(b),
        }
    }

    pub fn list(&self, room: &Hash) -> Option<Arc<List>> {
        self.places.get(room).map(|p| p.room.list().clone())
    }

    /// Adds a room that is new to this device.
    pub fn add_place(&mut self, r: Room) -> Hash {
        let id = r.id;
        self.places.insert(id, Place { events: 0, ..Place::new(r) });
        // A room has its secret before anyone else is in it.
        self.spots.due = true;
        self.dirty.peers = true;
        self.dirty.rooms.insert(id);
        self.dirty.chats.insert(id);
        self.dirty.everyone = true;
        self.dirty.record = true;
        self.beat_due = Some(Instant::now());
        id
    }

    /// Hands out what the rooms want to send, and looks at what happened in them.
    pub fn pump(&mut self) {
        loop {
            let mut any = false;
            for id in self.places.keys().copied().collect::<Vec<_>>() {
                let Some(p) = self.places.get_mut(&id) else { continue };
                for o in p.room.take() {
                    any = true;
                    match o {
                        Out::Send(To::One(d), msg) => self.send(&d, &Wire::Room { room: id, msg }),
                        Out::Ahead(d, msg) => {
                            if let Some(l) = self.net.link(&d) {
                                l.send_ahead(pack(&Wire::Room { room: id, msg }));
                            }
                        }
                        Out::Send(To::All, msg) => {
                            let w = Wire::Room { room: id, msg };
                            let to: Vec<Hash> = self.linked_in(&id);
                            to.iter().for_each(|d| self.send(d, &w));
                        }
                        Out::Event(e) => {
                            if let Err(e) = self.on_room(&id, e) {
                                debug!("something in a room couldn't be done: {e}");
                            }
                        }
                    }
                }
            }
            if !any {
                return;
            }
        }
    }

    /// The devices of a room that this one has a link to.
    pub fn linked_in(&self, room: &Hash) -> Vec<Hash> {
        let Some(p) = self.places.get(room) else { return vec![] };
        p.room.list().devices().map(|(d, _)| *d).filter(|d| p.room.is_linked(d)).collect()
    }

    fn on_room(&mut self, id: &Hash, e: room::Event) -> Res {
        match e {
            room::Event::List => {
                self.dirty.rooms.insert(*id);
                self.dirty.chats.insert(*id);
                self.dirty.peers = true;
                self.dirty.everyone = true;
                self.on_list(id)?;
            }
            room::Event::Epoch => {
                self.dirty.rooms.insert(*id);
                self.greet(id)?;
                self.beat_for_new(id);
                if self.calls.is_in(id) {
                    // Voices between two are sealed with something of the room's keys.
                    self.set_routes();
                }
                if *id == self.account.own {
                    self.change_ring()?;
                }
            }
            room::Event::Beside(_) => {
                self.beat_for_new(id);
                if self.calls.is_in(id) {
                    self.set_routes();
                }
            }
            room::Event::Ops(new) => {
                self.dirty.chats.insert(*id);
                self.on_ops(id, &new)?;
            }
            room::Event::Reached(_) => {
                self.dirty.chats.insert(*id);
            }
            room::Event::Signal { from, bytes, signed } => {
                if let Ok(s) = unpack_open::<Signal>(&bytes) {
                    self.on_signal(id, from, s, signed)?;
                }
            }
            room::Event::Out => {
                self.dirty.rooms.insert(*id);
                self.on_out(id)?;
            }
            room::Event::Clash(d) => {
                if d == self.me.device {
                    self.needs_new_key()?;
                }
                self.dirty.chats.insert(*id);
            }
            room::Event::Keys(to, keys) => self.give_keys(id, to, keys),
            room::Event::SetBack => self.needs_new_key()?,
            room::Event::Apart => {
                self.dirty.chats.insert(*id);
            }
        }
        Ok(())
    }

    // ---- links ----

    fn on_net(&mut self, e: warble_net::Event) -> Res {
        use warble_net::Event as E;
        match e {
            E::Up(link) => {
                let d = link.device();
                self.on_heard(&d);
                if !link.is_former() {
                    self.knows_address(&d)?;
                }
                if let Err(e) = self.give_notes(&d) {
                    debug!("another device gets the notes with the history only: {e}");
                }
                self.ask_names(&d);
                self.attach(&d);
                self.introduce(&d);
                self.give_tag(&d);
                self.forget_spots(&d);
                self.beat_due = Some(Instant::now() + Duration::from_millis(150));
                self.offer_copies(&d);
                self.ask_back(&d)?;
                self.no_stranger(&d)?;
                self.hand_over_held(&d)?;
                self.look_for_files(Some(&d));
                self.hub.linked(&d, true);
                self.link_in_call(&d);
                self.dirty_person_of(&d);
                self.on_link_for_bots(&d);
                self.on_way();
            }
            E::Down(d, left) => {
                let cx = cx!(self);
                for p in self.places.values_mut() {
                    p.room.link_down(cx, &d);
                }
                self.hub.linked(&d, false);
                self.pieces.remove(&d);
                if let Some(h) = self.heard.get_mut(&d) {
                    // What it said about that in a room may have been for keys that this device doesn't have yet.
                    h.bye |= left;
                    h.lost = (!h.bye).then(Instant::now);
                }
                self.files_lost(&d);
                let voice = |p: &Place| p.beats.get(&d).is_some_and(|(b, _)| b.voice.is_some());
                self.dirty.rooms.extend(self.places.iter().filter(|(_, p)| voice(p)).map(|(r, _)| *r));
                self.dirty_person_of(&d);
                self.on_way();
            }
            E::Message(d, b) => {
                match unpack_open::<Wire>(&b) {
                    Ok(w) => self.on_wire(&d, w)?,
                    // A newer version says more than this one knows.
                    Err(_) => debug!("something came that this version doesn't know"),
                }
            }
            E::Asked(d, what, r) => self.on_asked(&d, &what, r),
            E::Way(d, _) => {
                self.say_seen(&d);
                self.dirty_person_of(&d);
                self.on_way();
            }
            E::Here(_) => self.say_where(None),
            E::Knock(t) => self.on_knock(t),
        }
        Ok(())
    }

    fn on_wire(&mut self, d: &Hash, w: Wire) -> Res {
        // What others have heard still matters.
        if self.moved_on && !matches!(w, Wire::Room { msg: Msg::Hello(_) | Msg::Echo(_), .. }) {
            return Ok(());
        }
        // Someone's device that was taken away can only hear of it, and the rooms themselves look at who is in them. Anything
        // else would count as said by that person.
        let links = matches!(w, Wire::Room { .. } | Wire::Here { .. } | Wire::Tag(_) | Wire::HasTag);
        if !links && self.is_shut_out(d) {
            return Ok(());
        }
        if matches!(w, Wire::Room { msg: Msg::Hello(_), .. }) {
            self.names_the_old_way(d);
        }
        match w {
            Wire::Room { room, msg } => {
                if !self.places.contains_key(&room) && self.on_bye(d, &room, &msg)? {
                    return Ok(());
                }
                self.attach_to(&room, d);
                let cx = cx!(self);
                match self.places.get_mut(&room) {
                    Some(p) => p.room.receive(cx, *d, msg)?,
                    None => {
                        // Once every few seconds is enough. If it said no the last time, this device may have been let
                        // in since, so it isn't forgotten that there is something to ask.
                        if let Some((_, again)) = self.unknown.get_mut(&(room, *d)) {
                            *again = true;
                        } else {
                            // Whoever is at the door of this very room gets everything there.
                            let comes = self.joins(&room);
                            self.unknown.insert((room, *d), (Instant::now(), comes));
                            if !comes {
                                self.send(d, &Wire::Unknown(room));
                            }
                        }
                    }
                }
            }
            Wire::Unknown(room) => {
                if let Some(p) = self.places.get_mut(&room) {
                    p.room.is_unknown_to(d);
                }
                // Someone who isn't in it any more has nothing to begin with here.
                if self.relevant(&room, d) && self.places[&room].room.members().reach(d) == Reach::All {
                    let all = self.places[&room].room.members().missing(&[]);
                    self.send(d, &Wire::Start(all.into()));
                    // It can't read what was said before it came, and people say their names only once.
                    self.send(d, &Wire::Names(room, self.places[&room].room.names()));
                }
            }
            Wire::Start(changes) => self.on_start(d, changes.list)?,
            Wire::Names(room, names) => {
                // They are signed, so it doesn't matter who hands them on.
                if self.relevant(&room, d) {
                    self.take_names(&room, names, Some(d))?;
                }
            }
            Wire::NamesHash(all) => self.on_names_hash(d, &all),
            Wire::NamesKnown(room, all) => self.on_names_known(d, &room, all),
            Wire::Piece(left, p) => {
                // Only this person's own devices, and those that are asked for lost rooms, have that much to say.
                let who = self.known.get(d).map(|k| k.person);
                let own = who.is_some_and(|p| p == self.me.id || self.account.bot == Some(p));
                if (own || self.was_near(d))
                    && let Some(b) = self.pieces.entry(*d).or_default().add(left, p)
                    && let Ok(w) = unpack_open::<Wire>(&b)
                    && !matches!(w, Wire::Piece(..))
                {
                    self.on_wire(d, w)?;
                }
            }
            Wire::NamesWanted(room, which) => self.on_names_wanted(d, &room, which),
            Wire::Here { here, open } => self.on_here(d, here, open),
            Wire::Found { device, here } => self.on_found(d, &device, here),
            Wire::Call { room, call, msg } => self.on_call_msg(d, room, call, msg)?,
            Wire::Copies { who, numbers } => self.on_copies(d, who, &numbers),
            Wire::WantCopy { who, number } => self.on_want_copy(d, who, number)?,
            Wire::Copy(c) => self.on_copy(d, *c)?,
            Wire::Keeps(l) => {
                if self.known.get(d).is_some_and(|k| k.person == self.me.id) {
                    self.take_copied(l, *d)?;
                }
            }
            Wire::Hold(b) => self.on_hold(d, b)?,
            Wire::Held { room, ops } => self.on_held(d, room, &ops)?,
            Wire::Bot(b) => self.on_far_bot(d, b)?,
            Wire::Tag(t) => self.on_tag(d, t)?,
            Wire::HasTag => self.on_has_tag(d)?,
            Wire::Spot { room, mark, secret } => self.on_spot(d, &room, mark, secret)?,
            Wire::Back { card, rooms } => self.on_back(d, &card, &rooms),
            Wire::Welcome(w) => self.on_welcome(d, *w)?,
            Wire::Aside(room, a) => {
                if self.relevant(&room, d) {
                    self.on_aside(&room, d, a);
                }
            }
        }
        Ok(())
    }

    /// Whether a device has any business with a room: it is in it, it was, or its person is.
    pub fn relevant(&self, room: &Hash, d: &Hash) -> bool {
        let Some(p) = self.places.get(room) else { return false };
        let person = self.known.get(d).map(|k| k.person);
        p.room.members().device(d).is_some()
            || person.is_some_and(|w| !p.is_room() && p.room.list().members.contains_key(&w))
    }

    fn attach_to(&mut self, room: &Hash, d: &Hash) {
        let Some(link) = self.net.link(d).filter(|_| self.relevant(room, d)) else { return };
        let cx = cx!(self);
        if let Some(p) = self.places.get_mut(room)
            && !p.room.is_linked(d)
        {
            p.room.link_up(cx, *d);
            if link.is_as_former_device() {
                p.room.knows_former(d);
            }
        }
    }

    pub fn attach(&mut self, d: &Hash) {
        for id in self.places.keys().copied().collect::<Vec<_>>() {
            // A device that starts over needs to hear everything again.
            let cx = cx!(self);
            if let Some(p) = self.places.get_mut(&id)
                && self.heard.get(d).is_some_and(|h| h.again)
            {
                p.room.link_down(cx, d);
            }
            self.attach_to(&id, d);
        }
        if let Some(h) = self.heard.get_mut(d) {
            h.again = false;
        }
    }

    /// Works out which devices to keep links to.
    pub fn refresh_peers(&mut self) {
        // The rooms know this device under its new key only. Until it goes by that, it still talks to the same ones.
        if self.moved_on {
            return;
        }
        let mut all: HashMap<Hash, Known> = HashMap::new();
        let me = self.me.id;
        let mut add = |d: &Hash, person: Hash, card: &DeviceCard, dial: bool, close: bool, public: bool| {
            let new = || Known {
                person,
                card: card.clone(),
                dial: false,
                close: person == me,
                seen: 0,
                shut: false,
                public: false,
            };
            let k = all.entry(*d).or_insert_with(new);
            k.public |= public;
            k.dial |= dial;
            k.close |= close;
            if card.version > k.card.version {
                k.card = card.clone();
            }
        };
        for p in self.places.values() {
            let list = p.room.list();
            let inside = list.members.contains_key(&self.me.id);
            let blocked = p.with(&self.me.id).is_some_and(|w| self.is_blocked(&w));
            let public = list.is_direct() || list.settings.relays;
            for (who, m) in &list.members {
                for (d, c) in &m.devices {
                    add(d, *who, c, inside && !blocked, list.members.len() <= FEW, public);
                }
            }
            // Someone who was removed still hears that they were, but nobody looks for them.
            for (d, (_, at)) in &list.last {
                if self.now - at < 30 * 86_400_000
                    && let Some(c) = p.room.members().device(d)
                {
                    add(d, c.person, c, false, false, public);
                }
            }
            // Nor does someone know who was let in and isn't in the room after all, because someone else said no. If whoever
            // let them in is out as well, they only keep a link that is there.
            for (c, sure) in p.room.members().let_in_in_vain(self.now - 30 * 86_400_000) {
                if sure || self.net.link(&c.id()).is_some() {
                    add(&c.id(), c.person, c, false, false, public);
                }
            }
            // Someone who was let in while the room decided otherwise has to wait after all. A link that is there stays
            // until they had time to hear that. They get no new one: anyone who was removed can make up someone who waits.
            for (who, w) in &list.waiting {
                for (d, c) in w.member.devices.iter().filter(|(d, _)| self.net.link(d).is_some()) {
                    add(d, *who, c, false, false, public);
                }
            }
        }
        // They still have to hear that this person has left a room.
        for (c, public) in self.byes.values().flat_map(|b| b.cards.iter().map(|c| (c, b.public))) {
            add(&c.id(), c.person, c, !self.is_blocked(&c.person), false, public);
        }
        for c in self.doors.met.values().chain(&self.bot_cards()) {
            add(&c.id(), c.person, c, !self.is_blocked(&c.person), true, true);
        }
        all.remove(&self.me.device);
        // A link says more than that someone was removed. Whoever still has a chat with this person would hear there that
        // they are online, and where their relay and their other devices are.
        for k in all.values_mut().filter(|k| !k.dial) {
            k.shut = self.is_blocked(&k.person);
        }
        for (d, k) in all.iter_mut().filter(|(_, k)| !k.close) {
            // Only what it was at first counts, because later their turn has come.
            k.seen = self.known.get(d).map_or_else(|| self.last_seen(&k.person), |k| k.seen);
        }
        let peers = all.iter().filter(|(_, k)| !k.shut).map(|(d, k)| Peer {
            device: *d,
            key: k.card.key.clone(),
            address: k.card.address,
            dial: k.dial,
            close: k.close,
            public: k.public,
            seen: k.seen,
            ties: self.ties(d, &k.card),
        });
        self.net.set_peers(peers.collect());
        self.known = all;
        self.net.set_former(&self.former());
        self.old_places();
        for l in self.net.links() {
            self.attach(&l.device());
        }
        self.calls_after_list();
    }

    /// Takes in a room that another device says this one belongs to.
    fn on_start(&mut self, d: &Hash, changes: Vec<SignedChange>) -> Res {
        let Some(first) = changes.first() else { return Ok(()) };
        let id = first.id();
        if self.places.contains_key(&id) {
            return Ok(());
        }
        let Some(from) = self.known.get(d).map(|k| k.person) else { return Ok(()) };
        let own = from == self.me.id || self.account.bot == Some(from);
        let direct = match &first.change.act {
            Act::Make { kind: Kind::Direct(with), by, .. } => {
                let (a, b) = (by.id(), with.id());
                (a == self.me.id && b == from) || (b == self.me.id && a == from)
            }
            _ => false,
        };
        if !(own || direct && !self.is_blocked(&from)) || self.is_off(d) {
            return Ok(());
        }
        // Another device of this person may still have a room that they have left since.
        let left = if direct { 0 } else { self.left_at(&id) };
        if left > 0 {
            let mut all = Members::default();
            all.add_all(changes.clone());
            if !all.list().asked.iter().any(|(who, made)| *who == self.me.id && *made > left) {
                return Ok(());
            }
        }
        let r = Room::enter(cx!(self), changes)?;
        let id = self.add_place(r);
        if self.heed_removals(&id)? {
            return Ok(());
        }
        if !self.places[&id].room.is_member(&self.me) {
            let card = self.me.card.clone();
            let _ = self.act(&id, Act::Device(Box::new(card)));
        }
        self.is_back_in(&id)?;
        self.no_bye(&id)?;
        if from == self.me.id {
            self.note_strangers(&id)?;
        }
        self.attach(d);
        if direct {
            self.keep_dm(&from)?;
            self.after_direct(&id, &from)?;
            self.tell_holder_to(&id)?;
        } else if from == self.me.id && self.places[&id].kind == Kind::Own {
            self.join_own(&id)?;
        }
        Ok(())
    }

    /// The identity keys, if the lock is open.
    pub fn secrets(&self) -> Res<Secrets> {
        self.kept.open(None).or_else(|| self.open.as_ref().map(|(s, _)| s.clone())).ok_or(Fail::Locked)
    }

    // ---- time ----

    fn ask_about_unknown(&mut self) {
        let old = |t: &Instant| t.elapsed() > Duration::from_secs(3);
        let due: Vec<_> = self.unknown.iter().filter(|(_, (t, _))| old(t)).map(|(k, _)| *k).collect();
        for (room, d) in due {
            if self.unknown.remove(&(room, d)).is_some_and(|(_, again)| again) && !self.places.contains_key(&room) {
                self.unknown.insert((room, d), (Instant::now(), false));
                self.send(&d, &Wire::Unknown(room));
            }
        }
    }

    /// How many steps the clock takes at a time. Each one wakes the processor, so while there is no call and nothing new to
    /// show, it takes a few at once.
    fn steps(&self) -> u32 {
        let busy = self.calls.room().is_some() || self.leaves.is_some() || self.dirty != Dirty::default();
        let busy = busy || self.still_counting().is_some() || !self.reading.is_empty();
        if busy { 1 } else { CALM - (self.ticks % u64::from(CALM)) as u32 }
    }

    /// Whether this is the one step in each second that looks at what takes longer.
    pub fn is_second(&self) -> bool {
        self.ticks.is_multiple_of(20)
    }

    /// Gives this device new keys in a room where it has had its own for long. One room at a time, and never during a call.
    /// Only a bot can be in one forever.
    fn renew_keys(&mut self) {
        let lately = self.renewed.is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if lately || self.calls.any() && self.account.bot.is_none() {
            return;
        }
        let cx = cx!(self);
        for p in self.places.values_mut() {
            match p.room.renew_if_due(cx) {
                Ok(false) => {}
                Ok(true) => {
                    self.renewed = Some(Instant::now());
                    return;
                }
                Err(e) => tracing::warn!("a room keeps its old keys for now: {e}"),
            }
        }
    }

    fn tick(&mut self) -> Res {
        self.ticks += u64::from(self.steps());
        self.leaves_tick();
        self.saves_tick();
        self.calls_tick()?;
        self.read_on()?;
        self.count_on()?;
        if self.spots.due {
            self.spots_tick()?;
        }
        if !self.ticks.is_multiple_of(CALM.into()) {
            return Ok(());
        }
        self.say_unsent();
        // Every five minutes, in case Warble doesn't get to do it at the end.
        if self.ticks.is_multiple_of(6000) {
            self.note_seen();
        }
        if self.ticks.is_multiple_of(40) {
            self.say_who_is_about();
        }
        // At once after the start, because that is when it counts.
        if self.ticks.is_multiple_of(40) || [4, 12, 24].contains(&self.ticks) {
            self.spots_tick()?;
        }
        let cx = cx!(self);
        for p in self.places.values_mut() {
            // One that couldn't store something doesn't try again and again.
            if p.rests.is_none_or(|t| t <= Instant::now()) {
                p.room.tick(cx)?;
            }
        }
        if self.ticks.is_multiple_of(200) {
            self.renew_keys();
        }
        if self.open.as_ref().is_some_and(|(_, until)| *until < Instant::now()) {
            self.open = None;
        }
        if self.beat_due.is_none_or(|t| t <= Instant::now()) {
            self.beat();
        }
        self.ask_about_unknown();
        self.ladder_tick();
        if self.old_still && self.ticks.is_multiple_of(200) {
            self.forget_still();
        }
        if self.is_second() {
            self.check_shows()?;
            self.check_network();
            self.waiting_soon()?;
            self.files_tick()?;
            self.people_tick()?;
            self.hold_tick()?;
            self.bots_tick()?;
            self.marks_tick();
            self.doors_tick();
            self.look_at_host();
            self.share_upload();
            self.store.forget(Duration::from_secs(10)).unwrap_or_else(|e| warn!("used keys stay for now: {e}"));
        }
        if self.ticks.is_multiple_of(1200) {
            match self.store.set(CLOCK, &self.now) {
                Err(StoreError::Broken) => self.is_broken(),
                r => r.unwrap_or_else(|e| warn!("the time isn't noted: {e}")),
            }
        }
        Ok(())
    }

    /// Whether anyone out there has answered lately. A network may let nobody through, such as one in a hotel that wants
    /// a room number first.
    fn is_heard(&mut self) -> bool {
        if self.net.is_at_relay() {
            self.quiet = None;
            return true;
        }
        let now = Instant::now();
        let new = || Quiet { since: now, next: now + QUIET, heard: Arc::new(AtomicBool::new(true)) };
        let q = self.quiet.get_or_insert_with(new);
        let heard = q.heard.load(Ordering::Relaxed);
        if q.next <= now {
            // Without relays nobody but the DHT answers, and that isn't bothered all the time.
            q.next = now + if heard { (now - q.since).clamp(QUIET, 15 * QUIET) } else { QUIET };
            let (net, heard) = (self.net.clone(), q.heard.clone());
            tokio::spawn(async move { heard.store(net.is_heard().await, Ordering::Relaxed) });
        }
        heard
    }

    /// Tells when this PC loses its network or gets one again.
    fn check_network(&mut self) {
        let on = !self.outside || !self.net.links().is_empty() || has_route() && self.is_heard();
        if self.sent_online != Some(on) {
            if self.sent_online == Some(false) {
                let net = self.net.clone();
                tokio::spawn(async move { net.wake().await });
            }
            self.sent_online = Some(on);
            self.tell(Event::Online(on));
        }
    }

    /// Messages from the future show up once their time comes.
    fn check_shows(&mut self) -> Res {
        self.tell_caught_up()?;
        if self.next_show.is_none_or(|t| t <= self.now) {
            if self.store.next_show(self.shown)?.is_some_and(|t| t <= self.now) {
                self.dirty.chats.extend(self.places.keys());
            }
            self.shown = self.now;
            self.dirty.open = true;
            self.tell_slowed()?;
            self.next_show = Some(self.store.next_show(self.now)?.unwrap_or(self.now + 5000).min(self.now + 5000));
        }
        let apart = self.places.iter().filter(|(_, p)| p.room.is_apart()).map(|(id, _)| *id).collect();
        let now = (self.is_cut_off(), apart);
        let was = std::mem::replace(&mut self.apart, now);
        if was.0 != self.apart.0 {
            self.dirty.chats.extend(self.places.keys());
        }
        self.dirty.chats.extend(was.1.symmetric_difference(&self.apart.1));
        // The line that says who has a message appears after two seconds, and goes away by itself.
        let waiting: Vec<Hash> = self.files.waiting.drain().collect();
        self.dirty.chats.extend(waiting);
        Ok(())
    }

    /// Shows what has changed.
    fn flush(&mut self) {
        // The rooms know the new key or identity already, and to the old one they look as if it had been taken out.
        if self.moved_on {
            return;
        }
        let mut d = std::mem::take(&mut self.dirty);
        if d.doors {
            self.refresh_doors();
        }
        if d.record {
            self.hold.due = true;
        }
        (self.dirty.peers, self.dirty.doors) = (d.peers, false);
        if d.me {
            self.sent_near = self.own_near();
            let v = self.me_view();
            self.tell(Event::Me(Box::new(v)));
        }
        if d.everyone {
            d.people = self.everyone();
        }
        self.show_program(&d);
        for who in d.people {
            // Someone was here a moment ago and is gone, whether they said so or not.
            if self.sent_people.get(&who).is_some_and(|v| v.online)
                && !self.is_online(&who)
                && let Err(e) = self.store.set(&format!("seen {}", who.hex()), &clock())
            {
                warn!("when someone was last here can't be kept: {e}");
            }
            let v = self.person_view(&who);
            if self.sent_people.get(&who) != Some(&v) {
                self.sent_people.insert(who, v.clone());
                self.tell(Event::Person(Box::new(v)));
            }
        }
        for id in d.rooms {
            if self.places.get(&id).is_none_or(|p| !p.is_room()) {
                if let Some(who) = self.places.get(&id).and_then(|p| p.with(&self.me.id)) {
                    self.dirty.people.insert(who);
                    let voice: Vec<Talker> = self.voice_view(&id).into_iter().flat_map(|(_, l)| l).collect();
                    if self.sent_direct.get(&id).map_or(!voice.is_empty(), |v| *v != voice) {
                        self.sent_direct.insert(id, voice.clone());
                        self.tell(Event::Direct { who, voice });
                    }
                }
                continue;
            }
            let _ = self.want_room(&id);
            if let Some(v) = self.room_view(&id)
                && self.sent_rooms.get(&id) != Some(&v)
            {
                self.sent_rooms.insert(id, v.clone());
                self.tell(Event::Room(Box::new(v)));
            }
        }
        if d.requests {
            let v = self.request_views();
            self.tell(Event::Requests(v));
        }
        let look = self.looking.filter(|l| d.open && !d.chats.contains(l));
        for (id, changed) in d.chats.into_iter().map(|c| (c, true)).chain(look.map(|l| (l, false))) {
            match self.chat_view(&id) {
                Ok(Some(v)) => {
                    let v = Box::new(v);
                    if self.looking == Some(id) {
                        if !changed && self.sent_chat.as_ref() == Some(&v) {
                            continue;
                        }
                        self.sent_chat = Some(v.clone());
                    }
                    self.tell(Event::Chat(v));
                }
                Ok(None) => {}
                Err(e) => warn!("a chat can't be shown: {e}"),
            }
        }
        if d.files {
            // With very many files the list takes a while, so when one after the other comes, it isn't made for each.
            let began = Instant::now();
            if self.files.listed.is_some_and(|next| began < next) {
                self.dirty.files = true;
            } else if let Ok(v) = self.file_uses() {
                self.files.listed = Some(began + began.elapsed() * 20);
                self.tell(Event::Files(v));
            }
        }
    }

    /// Where this device can be found, for others.
    pub fn here(&self) -> Here {
        let mut h = self.net.here();
        h.relays.extend(self.relay_specs());
        h
    }

    pub fn dirty_person_of(&mut self, d: &Hash) {
        if let Some(k) = self.known.get(d) {
            self.dirty.people.insert(k.person);
        }
    }

    /// Direct messages with someone, the one that counts first.
    pub fn directs(&self, who: &Hash) -> Vec<Hash> {
        self.places.iter().filter(|(_, p)| p.with(&self.me.id) == Some(*who)).map(|(id, _)| *id).collect()
    }

    /// The room behind the name of a chat, which for a direct message is the other person.
    pub fn chat_room(&self, chat: &Hash) -> Option<Hash> {
        if self.places.contains_key(chat) { Some(*chat) } else { self.directs(chat).first().copied() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_database_goes_even_if_that_broke_off() {
        let dir = std::env::temp_dir().join(format!("warble-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let put = |all: &[&str]| all.iter().for_each(|f| std::fs::write(dir.join(f), "x").unwrap());
        let left = || {
            let mut all: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect();
            all.sort();
            all
        };
        // One that is in use stays.
        put(&["warble.db", "warble.db-wal", "warble.db-shm"]);
        clear_old(&dir);
        assert_eq!(left().len(), 3);
        // The new one has begun already, so the other two are its own.
        put(&[GOING]);
        clear_old(&dir);
        assert_eq!(left(), ["warble.db", "warble.db-shm", "warble.db-wal"]);
        put(&["warble.db-wal-kept", "warble.db-wal-kept 2"]);
        std::fs::rename(dir.join("warble.db"), dir.join(GOING)).unwrap();
        clear_old(&dir);
        assert!(left().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
