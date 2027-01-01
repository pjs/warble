// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The database. Everything Warble remembers is in one file, encrypted with SQLCipher under a key that the system keeps.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use warble_crypto::hybrid::Signature;
use warble_crypto::mls::State;
use warble_crypto::{Hash, pack, unpack};

use crate::log::{Item, KINDS, Link, Moment, What, read_body};
use crate::members::{Last, SignedChange};
use crate::pieces;
use crate::plain::plain;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the database: {0}")]
    Db(rusqlite::Error),
    /// One of its files can't be moved right now, which says nothing about what is in there.
    #[error("the database: {0}")]
    File(#[from] std::io::Error),
    /// Parts of the file aren't what was written there.
    #[error("the file of the database is damaged")]
    Broken,
    #[error("the database holds something this version can't read")]
    Damaged,
    #[error("the database is from an older test version, and this one can't read it")]
    Old,
    #[error("the database is from a newer version, and this one can't read it")]
    Newer,
    #[error("the key does not open the database")]
    WrongKey,
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match e.sqlite_error_code() {
            Some(DatabaseCorrupt | NotADatabase) => Self::Broken,
            _ => Self::Db(e),
        }
    }
}

impl From<warble_crypto::Error> for StoreError {
    fn from(_: warble_crypto::Error) -> Self {
        Self::Damaged
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What is added to the name of a database for a second file that didn't fit to it. See [`Store::mend`].
pub const KEPT: &str = "-wal-kept";

/// How the database is laid out now.
pub const LAYOUT: u32 = 3;
/// The oldest layout that this version still opens. The signed list of a release says it too, so that people hear before
/// an update if it can't open what they have. `.github/release.py` reads it from this line.
pub const OLDEST: u32 = 2;

const SCHEMA: &str = "
CREATE TABLE kv (name TEXT PRIMARY KEY, value BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE room (n INTEGER PRIMARY KEY, id BLOB NOT NULL UNIQUE);
CREATE TABLE room_kv (room INTEGER NOT NULL, name TEXT NOT NULL, value BLOB NOT NULL, PRIMARY KEY (room, name)) WITHOUT ROWID;
CREATE TABLE change (room INTEGER NOT NULL, id BLOB NOT NULL, data BLOB NOT NULL, PRIMARY KEY (room, id));
CREATE TABLE mls (room INTEGER NOT NULL, name BLOB NOT NULL, value BLOB NOT NULL, PRIMARY KEY (room, name));
CREATE TABLE epoch (n INTEGER PRIMARY KEY, room INTEGER NOT NULL, name BLOB NOT NULL, prev BLOB, at INTEGER NOT NULL,
    heads BLOB NOT NULL, bytes BLOB, UNIQUE (room, name));
CREATE TABLE note (room INTEGER NOT NULL, device BLOB NOT NULL, data BLOB NOT NULL, PRIMARY KEY (room, device));
CREATE TABLE chain (room INTEGER NOT NULL, device BLOB NOT NULL, data BLOB NOT NULL, PRIMARY KEY (room, device));
CREATE TABLE op (n INTEGER PRIMARY KEY, room INTEGER NOT NULL, hash BLOB NOT NULL, device BLOB NOT NULL,
    place INTEGER NOT NULL, ms INTEGER NOT NULL, tick INTEGER NOT NULL, link BLOB NOT NULL, body BLOB,
    kind INTEGER NOT NULL, target BLOB, shows INTEGER NOT NULL, seen INTEGER NOT NULL, reached INTEGER NOT NULL,
    words TEXT, UNIQUE (room, hash));
CREATE INDEX op_place ON op (room, device, place);
CREATE INDEX op_time ON op (room, kind, ms, tick, hash);
CREATE INDEX op_target ON op (room, target) WHERE target IS NOT NULL;
CREATE INDEX op_unseen ON op (room, ms) WHERE seen = 0 AND kind = 1;
CREATE INDEX op_waits ON op (room) WHERE reached = 0;
CREATE TABLE file (id BLOB PRIMARY KEY, data BLOB NOT NULL, by BLOB NOT NULL, room INTEGER NOT NULL,
    size INTEGER NOT NULL, here INTEGER NOT NULL, used INTEGER NOT NULL);
CREATE TABLE dead (room INTEGER NOT NULL, hash BLOB NOT NULL, PRIMARY KEY (room, hash)) WITHOUT ROWID;
CREATE TABLE draft (room BLOB PRIMARY KEY, text TEXT NOT NULL, re BLOB);
PRAGMA user_version = 3;
";
/// The version of all this. It gets higher when an older Warble couldn't read what is written now.
const VERSION: i64 = LAYOUT as i64;

/// Set when what another copy had was taken in, and what is cleared has to be looked at anew.
pub(crate) const LOOK_AGAIN: &str = "look again";

/// What an operation is, for finding it again quickly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i64)]
pub enum OpKind {
    /// It was deleted, or its body has not come yet.
    Empty = 0,
    Message = 1,
    /// It changes another one: an edit, a reaction, an answer.
    About = 2,
    Profile = 3,
    Call = 4,
    Keep = 5,
    Other = 6,
    /// Only some devices can open it.
    Sealed = 7,
    /// This version can't read it. It is from a newer one.
    Newer = 8,
}

impl OpKind {
    /// Whether a removal clears it, if it clears what someone said.
    pub(crate) fn is_said(self) -> bool {
        matches!(self, Self::Message | Self::About)
    }

    pub(crate) fn of(w: &What) -> Self {
        match w {
            What::Say { .. } | What::Command { .. } => Self::Message,
            What::Edit { .. }
            | What::EditAsk { .. }
            | What::Preview { .. }
            | What::React { .. }
            | What::Answer { .. } => Self::About,
            What::Profile(_) => Self::Profile,
            What::Call { .. } | What::HungUp => Self::Call,
            What::Keep { .. } => Self::Keep,
            What::Sealed { .. } => Self::Sealed,
            _ => Self::Other,
        }
    }
}

fn target(w: &What) -> Option<Hash> {
    match w {
        What::Edit { of, .. }
        | What::EditAsk { of, .. }
        | What::Preview { of, .. }
        | What::React { of, .. }
        | What::Answer { of, .. } => Some(*of),
        _ => None,
    }
}

fn words(w: &What) -> Option<String> {
    let What::Say { text, files, .. } = w else { return None };
    let names = files.iter().map(|f| f.name.as_str());
    Some(plain(&std::iter::once(text.as_str()).chain(names).collect::<Vec<_>>().join("\n")))
}

/// A chain as far as it is here.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chain {
    /// The stretches that are here, first and last place of each, in order. The end of the last is the newest.
    pub parts: Vec<(u64, u64)>,
    pub top: Option<Hash>,
    pub sig: Option<Signature>,
    pub at: Moment,
    /// Nothing before this place is meant for this device.
    pub floor: u64,
    /// Two different operations claimed this place, so nothing after it counts.
    pub clash: Option<u64>,
}

impl Chain {
    pub fn end(&self) -> Option<u64> {
        self.parts.last().map(|p| p.1)
    }

    pub fn has(&self, place: u64) -> bool {
        self.parts.iter().any(|(a, b)| (*a..=*b).contains(&place))
    }

    pub fn add(&mut self, from: u64, to: u64) {
        self.parts.push((from, to));
        self.parts.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::with_capacity(self.parts.len());
        for (a, b) in self.parts.drain(..) {
            match out.last_mut() {
                Some(l) if a <= l.1.saturating_add(1) => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        self.parts = out;
    }

    /// The newest stretch that is missing below `top`, if any.
    pub fn gap(&self, top: u64) -> Option<(u64, u64)> {
        let mut hi = top;
        for (a, b) in self.parts.iter().rev() {
            if *b < hi {
                return Some((b + 1, hi)).filter(|(_, hi)| *hi >= self.floor).map(|(lo, hi)| (lo.max(self.floor), hi));
            }
            if *a == 0 {
                return None;
            }
            hi = hi.min(a - 1);
        }
        (hi >= self.floor).then_some((self.floor, hi))
    }
}

/// An operation as the database holds it.
#[derive(Clone, Debug)]
pub struct Op {
    pub hash: Hash,
    pub link: Link,
    pub what: Option<What>,
    /// It says something that this version can't read.
    pub newer: bool,
    pub shows: i64,
    pub seen: bool,
    pub reached: bool,
}

/// One epoch of a room: its name, the one before it, and the commit that led here.
#[derive(Clone, Debug)]
pub struct Epoch {
    pub name: Hash,
    pub prev: Option<Hash>,
    pub at: i64,
    /// The changes that were known when it began.
    pub heads: Vec<Hash>,
    pub commit: Option<Vec<u8>>,
}

/// A file someone sent, and how much of it is here.
#[derive(Clone, Debug)]
pub struct Stored {
    pub file: crate::log::FileRef,
    pub by: Hash,
    pub room: i64,
    pub here: bool,
    pub used: i64,
}

pub struct Store {
    db: Connection,
    /// When the keys of a room changed last, while the old ones can still be on the disk.
    keys: Cell<Option<Instant>>,
    /// The lowest row of each room in which something about a message changed after it came, see [`Store::changed`].
    lowest: RefCell<HashMap<i64, i64>>,
    key: zeroize::Zeroizing<[u8; 32]>,
    /// Each one that [`Store::beside`] gave away has one of these, too.
    readers: Arc<()>,
}

fn hash(row: &Row, i: usize) -> rusqlite::Result<Hash> {
    let b = row.get_ref(i)?.as_blob()?;
    b.try_into().map(Hash).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(i, b.len() as i64))
}

#[expect(clippy::type_complexity, reason = "it is the row as it stands")]
fn op(row: &Row) -> rusqlite::Result<(Hash, Vec<u8>, Option<Vec<u8>>, i64, bool, bool)> {
    Ok((hash(row, 0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
}

/// A picture of what the next start shows first. It belongs to this copy alone.
pub const STILL: &str = "still";
/// Which changes of the rooms were found to have good signatures, so that the next start doesn't check them again. Another
/// device does that for itself.
pub const CHECKED: &str = "checked";
/// A virus scanner can hold a file for a moment, and then it can't be moved. Once this is done, it stays that way if the power
/// goes.
fn move_surely(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut done = std::fs::rename(from, to);
    for wait in [50, 200, 800] {
        if done.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(wait));
        done = std::fs::rename(from, to);
    }
    done?;
    // Windows does that itself.
    #[cfg(unix)]
    if let Some(dir) = to.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// From when to when the clock was set back.
const SET_BACK: &str = "set back";
/// So much memory another database may take while everything is copied into it, in KB.
const COPYING: i64 = 65_536;
/// How many operations of each device are here, up to which row of the database.
const COUNTED: &str = "counted";
/// So many new ones are worth noting that they were counted.
const MANY_NEW: u64 = 2000;
/// Everything of someone was deleted here, but their files may still be on the disk.
pub const CLEARED: &str = "cleared";
const OP: &str = "SELECT hash, link, body, shows, seen, reached FROM op";

/// SQLCipher gets itself ready with the first database. Another one that is opened meanwhile would find it half ready
/// and fail, so the first one is opened alone.
fn wake() {
    static AWAKE: Once = Once::new();
    AWAKE.call_once(|| drop(Connection::open_in_memory()));
}

impl Store {
    /// Opens the database, or makes a new one.
    pub fn open(path: &Path, key: &[u8; 32]) -> Result<Self> {
        wake();
        // If the program ended in the middle of something, a part is still in another file.
        let wal = path.with_file_name(format!("{}-wal", path.file_name().unwrap_or_default().display()));
        let open = std::fs::metadata(wal).is_ok_and(|m| m.len() > 0);
        Self::ready(Connection::open(path)?, key, open)
    }

    /// One that lives in memory only, for tests.
    pub fn in_memory() -> Result<Self> {
        wake();
        Self::ready(Connection::open_in_memory()?, &[0; 32], false)
    }

    fn ready(db: Connection, key: &[u8; 32], open: bool) -> Result<Self> {
        let hex = zeroize::Zeroizing::new(format!("x'{}'", warble_crypto::hex(key)));
        // A wrong key is reported to the caller, so SQLCipher needn't print anything.
        let _ = db.pragma_update(None, "cipher_log_level", "NONE");
        db.pragma_update(None, "key", hex.as_str())?;
        // The first read shows whether the key fits.
        let version: i64 = match db.pragma_query_value(None, "user_version", |r| r.get(0)) {
            Ok(v) => v,
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::NotADatabase => {
                // Closing it would put the second file into the first one, and nobody has looked yet whether they fit.
                db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
                return Err(StoreError::WrongKey);
            }
            Err(e) => return Err(e.into()),
        };
        // The first test versions signed most things in another form, and nobody knows what a later version does. Nothing
        // is written to what they left here.
        let strange = match version {
            0 => None,
            v if v < i64::from(OLDEST) => Some(StoreError::Old),
            v if v > i64::from(LAYOUT) => Some(StoreError::Newer),
            _ => None,
        };
        if let Some(e) = strange {
            // Not even when it is closed, which would otherwise put that part where it belongs.
            db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, open)?;
            return Err(e);
        }
        if version > VERSION {
            db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, open)?;
            return Err(StoreError::Newer);
        }
        db.pragma_update(None, "journal_mode", "WAL")?;
        // Each message is on disk before it is sent, so a crash never loses a place in the chain.
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "secure_delete", "ON")?;
        // In KB, and only as much as is needed. Every page that isn't kept has to be checked and decrypted again. With the
        // usual 2 MB, that took most of the time for each new message once a chat was a few MB long.
        db.pragma_update(None, "cache_size", -8000)?;
        db.set_prepared_statement_cache_capacity(100);
        match version {
            0 => db.execute_batch(&format!("BEGIN; {SCHEMA} COMMIT;"))?,
            // Before this one, the keys of each message were kept in another form. An older version can't read them as they
            // are now, and would lose them, so it isn't to open this any more.
            2 => db.pragma_update(None, "user_version", VERSION)?,
            VERSION => {}
            _ => return Err(StoreError::Damaged),
        }
        // It is asked all the time when the next message may show, and with years of them that has to be quick.
        db.execute_batch("CREATE INDEX IF NOT EXISTS op_shows ON op (shows)")?;
        // What a removal cleared is kept apart for a while, where nothing else finds it, in case the removal comes to nothing.
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS hidden (room INTEGER NOT NULL, hash BLOB NOT NULL, body BLOB, of BLOB, \
             shows INTEGER NOT NULL, seen INTEGER NOT NULL, PRIMARY KEY (room, hash)) WITHOUT ROWID",
        )?;
        // What a search goes through. It holds all it needs, see there.
        db.execute_batch("CREATE INDEX IF NOT EXISTS op_words ON op (ms, tick, room, shows, words) WHERE kind = 1")?;
        // The same goes for how many are new.
        db.execute_batch("CREATE INDEX IF NOT EXISTS op_new ON op (room, device, shows) WHERE seen = 0 AND kind = 1")?;
        // For counting who the unread messages are for from where that was done last.
        db.execute_batch("CREATE INDEX IF NOT EXISTS op_unread ON op (room) WHERE seen = 0 AND kind = 1")?;
        // Which files are here is asked once a minute.
        db.execute_batch("CREATE INDEX IF NOT EXISTS file_here ON file (id, size) WHERE here = 1")?;
        let s = Self {
            db,
            keys: Cell::new(None),
            lowest: RefCell::default(),
            key: zeroize::Zeroizing::new(*key),
            readers: Arc::default(),
        };
        s.make_plain()?;
        // On a full disk, that has time until the next start.
        let _ = s.read_newer();
        Ok(s)
    }

    /// A backup program or a synced folder copies the files of a database one after the other. If that database was in use,
    /// and the second file was emptied into the first one in between, the two don't belong together. Mostly that only shows
    /// much later, and by then the one has gone into the other. So where a second file is left, both are looked at before
    /// anything else. If they don't fit, but the first one is whole by itself, the second one is put aside. What is left is
    /// then a little older, like any copy that is put back. Says whether it did that.
    ///
    /// It has to hold something by the name `needs`. Otherwise nearly everything was in the second file, and the copy has
    /// lost it. Then both stay as they are, and count as damaged.
    ///
    /// This is only for whoever has the database to themselves. If someone else has it open, it does nothing.
    pub fn mend(path: &Path, key: &[u8; 32], needs: &str) -> Result<bool> {
        use std::fs::{metadata, remove_file};
        wake();
        let beside =
            |end: &str| path.with_file_name(format!("{}{end}", path.file_name().unwrap_or_default().display()));
        let (wal, shm, aside) = (beside("-wal"), beside("-shm"), beside("-wal-aside"));
        let has = |p: &Path| metadata(p).is_ok_and(|m| m.len() > 0);
        // Nobody can make much of it, but it is kept until this person is signed out here.
        let keep = || {
            let more = (2..).map(|n| beside(&format!("{KEPT} {n}")));
            let free = std::iter::once(beside(KEPT)).chain(more).find(|p| !p.exists()).expect("one of them is free");
            move_surely(&aside, &free)
        };
        // This broke off the last time. If the database was in use since, the two don't belong together any more.
        if aside.exists() {
            if has(&wal) { keep()? } else { move_surely(&aside, &wal)? }
        }
        if !path.exists() || !has(&wal) {
            return Ok(false);
        }
        // With a wrong key everything looks damaged. That shows at the first page, whose check never depends on the other file.
        if !Self::has_key(path, key) {
            return Ok(false);
        }
        // A single read from the disk that fails looks just like damage.
        for wait in [0, 200, 1000] {
            std::thread::sleep(Duration::from_millis(wait));
            match Self::fits(path, key) {
                Err(StoreError::Broken) => {}
                // Whatever else is wrong shows when it is opened.
                _ => return Ok(false),
            }
        }
        // If it can't be moved, nothing may go on either, because opening the two would mix them.
        move_surely(&wal, &aside)?;
        // The third file only says what is where in the second one, and is made anew.
        let _ = remove_file(&shm);
        if !Self::is_whole(path, key, needs) {
            move_surely(&aside, &wal)?;
            return Err(StoreError::Broken);
        }
        // If this fails, the next start begins with it again, and nothing was written until then.
        keep()?;
        Ok(true)
    }

    fn peek(path: &Path, key: &[u8; 32]) -> Result<Connection> {
        let db = Connection::open(path)?;
        let hex = zeroize::Zeroizing::new(format!("x'{}'", warble_crypto::hex(key)));
        let _ = db.pragma_update(None, "cipher_log_level", "NONE");
        db.pragma_update(None, "key", hex.as_str())?;
        // Closing it changes neither file.
        db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        Ok(db)
    }

    fn has_key(path: &Path, key: &[u8; 32]) -> bool {
        Self::peek(path, key)
            .is_ok_and(|db| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).is_ok())
    }

    /// Whether the two files fit together. It fails in another way if someone else has them open.
    fn fits(path: &Path, key: &[u8; 32]) -> Result<()> {
        let db = Self::peek(path, key)?;
        db.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        let says = db.pragma_query_value(None, "quick_check", |r| r.get::<_, String>(0))?;
        if says == "ok" { Ok(()) } else { Err(StoreError::Broken) }
    }

    fn is_whole(path: &Path, key: &[u8; 32], needs: &str) -> bool {
        let look = || -> Result<bool> {
            let db = Self::peek(path, key)?;
            db.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
            let bad = db.prepare("PRAGMA cipher_integrity_check")?.exists([])?;
            let bad = bad || !db.prepare("SELECT 1 FROM kv WHERE name = ?1")?.exists([needs])?;
            Ok(!bad && db.pragma_query_value(None, "integrity_check", |r| r.get::<_, String>(0))? == "ok")
        };
        look().unwrap_or(false)
    }

    /// Reads what everything else rests on, which is all but the messages and files. Whatever is damaged there has to show
    /// before anything is made of the rest.
    pub fn check(&self) -> Result<()> {
        ["kv", "room", "room_kv", "change", "mls", "epoch", "note", "chain"].iter().try_for_each(|t| self.read_all(t))
    }

    fn read_all(&self, table: &str) -> Result<()> {
        let mut q = self.db.prepare(&format!("SELECT * FROM {table}"))?;
        let n = q.column_count();
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            for i in 0..n {
                r.get_ref(i)?;
            }
        }
        Ok(())
    }

    /// Looks at everything in the file, which takes a while. Pages that aren't in use, or that are whole in the other file
    /// that belongs to it, do no harm when they are damaged.
    pub fn check_all(&self) -> Result<()> {
        let fine = self.db.pragma_query_value(None, "quick_check", |r| r.get::<_, String>(0))? == "ok";
        if fine { Ok(()) } else { Err(StoreError::Broken) }
    }

    /// What was written down for the search before it left out as much as it does now is written anew, once.
    fn make_plain(&self) -> Result<()> {
        if self.get("plainer words")? == Some(true) {
            return Ok(());
        }
        let all = self.db.unchecked_transaction()?;
        {
            let mut q = all.prepare("SELECT n, words FROM op WHERE words IS NOT NULL")?;
            let mut to = all.prepare("UPDATE op SET words = ? WHERE n = ?")?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                let was = r.get_ref(1)?.as_str().unwrap_or_default();
                let new = plain(was);
                if new != was {
                    to.execute(params![new, r.get::<_, i64>(0)?])?;
                }
            }
        }
        all.commit()?;
        self.unset("plain words")?;
        self.set("plainer words", &true)
    }

    /// What came before an update and could only be kept unread may be something that this version knows.
    fn read_newer(&self) -> Result<()> {
        if self.get("kinds")? == Some(KINDS) {
            return Ok(());
        }
        let all = self.db.unchecked_transaction()?;
        {
            let mut q = all.prepare("SELECT n, body FROM op WHERE kind IN (6, 8) AND body IS NOT NULL")?;
            let mut to = all.prepare("UPDATE op SET kind = ?, target = ?, words = ? WHERE n = ?")?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                let what = read_body(r.get_ref(1)?.as_blob().unwrap_or_default());
                let kind = what.as_ref().map_or(OpKind::Newer, OpKind::of);
                let target = what.as_ref().and_then(target).map(|t| t.0.to_vec());
                to.execute(params![kind as i64, target, what.as_ref().and_then(words), r.get::<_, i64>(0)?])?;
            }
        }
        all.commit()?;
        self.set("kinds", &KINDS)
    }

    /// The same database once more, as it is at this moment, whatever is written to it from now on. Another thread can
    /// take its time with reading it. It isn't for writing.
    pub fn beside(&self) -> Result<Self> {
        let path = self.db.path().filter(|p| !p.is_empty()).ok_or(StoreError::Damaged)?;
        let mut s = Self::open(Path::new(path), &self.key)?;
        s.readers = self.readers.clone();
        // The first read says which moment it is.
        s.db.execute_batch("BEGIN; SELECT count(*) FROM room;")?;
        Ok(s)
    }

    /// Says that it doesn't matter if this database is broken when the power goes, because nobody would look for it then.
    /// That makes writing it much faster.
    pub fn is_for_now(&self) -> Result<()> {
        Ok(self.db.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;")?)
    }

    /// Copies everything into another, empty database. Without the history, what was said stays behind, except what people
    /// are called. What others have can be asked for again.
    pub fn copy_to(&self, other: &Self, history: bool) -> Result<()> {
        let rest = ["epoch", "note", "chain", "op", "file", "dead", "draft"];
        self.copy_tables(other, &[&["kv", "room", "room_kv", "change", "mls"][..], &rest].concat(), history)
    }

    /// The same, but without the keys of the rooms. They only are of use to the device that has them, which is let in anew
    /// when it comes back from a backup, and whoever gets hold of them can read what comes next.
    pub fn copy_without_keys(&self, other: &Self, history: bool) -> Result<()> {
        let all = ["kv", "room", "room_kv", "change", "epoch", "note", "chain", "op", "file", "dead", "draft"];
        self.copy_tables(other, &all, history)
    }

    fn copy_tables(&self, other: &Self, tables: &[&str], history: bool) -> Result<()> {
        // The indexes get their rows in no order, so with the usual 2 MB in memory the same pages are written again and again.
        let usual: i64 = other.db.pragma_query_value(None, "cache_size", |r| r.get(0))?;
        other.db.pragma_update(None, "cache_size", -COPYING)?;
        let kv = format!("WHERE name NOT IN ('{STILL}', '{CHECKED}')");
        let done = other.together(|| {
            for t in tables {
                let some = match *t {
                    "kv" if history => kv.as_str(),
                    _ if history => "",
                    "kv" => &format!("{kv} AND name NOT BETWEEN 'files ' AND 'files!'"),
                    "room_kv" => "WHERE name != 'counted'",
                    "op" => "WHERE room IN (SELECT n FROM room) AND kind IN (3, 5)",
                    "chain" | "file" | "dead" | "draft" => continue,
                    _ => "",
                };
                let mut q = self.db.prepare(&format!("SELECT * FROM {t} {some}"))?;
                let n = q.column_count();
                let marks = vec!["?"; n].join(", ");
                let mut add = other.db.prepare(&format!("REPLACE INTO {t} VALUES ({marks})"))?;
                let mut rows = q.query([])?;
                while let Some(r) = rows.next()? {
                    for i in 0..n {
                        add.raw_bind_parameter(i + 1, rusqlite::types::ToSqlOutput::Borrowed(r.get_ref(i)?))?;
                    }
                    add.raw_execute()?;
                }
            }
            if history {
                // No copy brings out what was cleared, but it knows that it was.
                let mut q = self.db.prepare("SELECT room, hash, of, shows FROM hidden")?;
                let mut add = other.db.prepare("REPLACE INTO hidden VALUES (?, ?, NULL, ?, ?, 1)")?;
                let mut rows = q.query([])?;
                while let Some(r) = rows.next()? {
                    for i in 0..4 {
                        add.raw_bind_parameter(i + 1, rusqlite::types::ToSqlOutput::Borrowed(r.get_ref(i)?))?;
                    }
                    add.raw_execute()?;
                }
            }
            Ok(())
        });
        other.db.pragma_update(None, "cache_size", usual)?;
        other.db.release_memory()?;
        done
    }

    /// Takes in what another database has of a room and this one doesn't. Gives back whether the whole room is new here.
    pub fn take_room(&self, other: &Self, from: i64, id: &Hash) -> Result<bool> {
        let here = self.rooms()?.into_iter().find(|(_, r)| r == id).map(|(n, _)| n);
        let n = match here {
            Some(n) => n,
            None => self.add_room(id)?,
        };
        // Who is in a room that is here is known better here. The keys belong to the device that made the other database.
        let tables: &[&str] = match here {
            Some(_) => &["op", "dead", "file"],
            None => &["room_kv", "change", "epoch", "note", "chain", "op", "dead", "file"],
        };
        for t in tables {
            // Whether something is cleared is known better here as well.
            let but = match (*t, here) {
                ("dead", Some(_)) => "AND hash NOT IN (SELECT hash FROM hidden WHERE hidden.room = dead.room)",
                _ => "",
            };
            let mut q = other.db.prepare(&format!("SELECT * FROM {t} WHERE room = ? {but}"))?;
            let all: Vec<String> = q.column_names().map(str::to_owned).collect();
            // Both count their rows for themselves.
            let columns: Vec<(usize, &String)> = all.iter().enumerate().filter(|(_, c)| *c != "n").collect();
            let names = columns.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join(", ");
            let marks = vec!["?"; columns.len()].join(", ");
            let mut add = self.db.prepare(&format!("INSERT OR IGNORE INTO {t} ({names}) VALUES ({marks})"))?;
            let mut rows = q.query([from])?;
            while let Some(r) = rows.next()? {
                let row = columns.iter().map(|(i, c)| match c.as_str() {
                    "room" => Ok(n.into()),
                    // The files themselves are elsewhere, and what is old isn't news.
                    "here" => Ok(0.into()),
                    "seen" if here.is_some() => Ok(1.into()),
                    _ => r.get(*i),
                });
                add.execute(rusqlite::params_from_iter(
                    row.collect::<rusqlite::Result<Vec<rusqlite::types::Value>>>()?,
                ))?;
            }
        }
        let mut q = other.db.prepare("SELECT hash, of, shows FROM hidden WHERE room = ?")?;
        let mut rows = q.query([from])?;
        while let Some(r) = rows.next()? {
            let h = hash(r, 0)?;
            if self.ops("WHERE room = ? AND hash = ?", params![n, &h.0[..]])?.iter().any(|o| o.what.is_some()) {
                continue;
            }
            self.db.execute("INSERT OR IGNORE INTO dead VALUES (?, ?)", params![n, &h.0[..]])?;
            self.db.execute(
                "INSERT OR IGNORE INTO hidden VALUES (?, ?, NULL, ?, ?, 1)",
                params![n, &h.0[..], r.get::<_, Option<Vec<u8>>>(1)?, r.get::<_, i64>(2)?],
            )?;
            self.room_set(n, LOOK_AGAIN, &true)?;
        }
        if here.is_some() {
            self.room_set(n, LOOK_AGAIN, &true)?;
            let mut mine = self.chains(n)?;
            for (device, old) in other.chains(from)? {
                let c = mine.entry(device).or_insert_with(|| Chain { floor: old.floor, ..Chain::default() });
                if old.end() > c.end() {
                    (c.top, c.sig, c.at) = (old.top, old.sig, old.at);
                }
                old.parts.iter().for_each(|(a, b)| c.add(*a, *b));
                c.clash = c.clash.into_iter().chain(old.clash).min();
                self.save_chain(n, &device, c)?;
            }
        }
        // What was deleted on either side stays deleted.
        self.db.execute(
            "UPDATE op SET body = NULL, words = NULL, target = NULL, kind = 0, seen = 1
             WHERE room = ?1 AND body IS NOT NULL AND hash IN (SELECT hash FROM dead WHERE room = ?1)",
            [n],
        )?;
        Ok(here.is_none())
    }

    /// The same with its keys, for a database that only this device uses, so that they never go on in two places.
    pub fn move_room(&self, other: &Self, from: i64, id: &Hash) -> Result<()> {
        // If someone came into it again meanwhile, the keys from then are the right ones.
        if self.take_room(other, from, id)?
            && let Some((n, _)) = self.rooms()?.into_iter().find(|(_, r)| r == id)
        {
            self.save_group(n, &other.group(from)?.into_iter().map(|(k, v)| (k, Some(v))).collect::<Vec<_>>())?;
        }
        Ok(())
    }

    /// Gives back the room on the disk that isn't needed any more.
    pub fn shrink(&self) -> Result<()> {
        Ok(self.db.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?)
    }

    /// Clears away the keys that were used, once no new ones came for this long. The database writes changes into a
    /// second file first, where what is gone stays until much more was written.
    pub fn forget(&self, quiet: Duration) -> Result<()> {
        // While someone reads beside this one, it would only wait for them.
        let alone = Arc::strong_count(&self.readers) == 1;
        if alone && self.keys.get().is_some_and(|t| t.elapsed() >= quiet) {
            // If this fails, it is tried again after the same time.
            self.keys.set(Some(Instant::now()));
            let busy: i64 = self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            if busy == 0 {
                self.keys.set(None);
            }
        }
        Ok(())
    }

    /// Loses an operation without a trace. Tests use this.
    pub fn lose(&self, room: i64, h: &Hash) -> Result<()> {
        self.db.execute("DELETE FROM op WHERE room = ? AND hash = ?", params![room, &h.0[..]])?;
        self.db.execute("DELETE FROM room_kv WHERE room = ? AND name = ?", params![room, COUNTED])?;
        Ok(())
    }

    /// Keeps the database from growing, which is what a full disk does to it. Tests use this.
    pub fn set_full(&self, full: bool) -> Result<()> {
        let most: i64 = if full { 1 } else { 0xffff_fffe };
        Ok(self.db.query_row(&format!("PRAGMA max_page_count = {most}"), [], |_| Ok(()))?)
    }

    /// Notes that no file is here, for a database that came without them.
    pub fn set_files_away(&self) -> Result<()> {
        self.db.execute("UPDATE file SET here = 0", [])?;
        Ok(())
    }

    /// Runs several writes as one, so that a crash leaves all of them or none.
    pub fn together<T, E: From<StoreError>>(
        &self,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        if !self.db.is_autocommit() {
            return f();
        }
        self.db.execute_batch("BEGIN IMMEDIATE").map_err(StoreError::from)?;
        let r = f().and_then(|t| Ok(self.db.execute_batch("COMMIT").map(|()| t).map_err(StoreError::from)?));
        // The database takes everything back by itself after some failures, but not after all of them.
        if r.is_err() && !self.db.is_autocommit() {
            self.db.execute_batch("ROLLBACK").map_err(StoreError::from)?;
        }
        r
    }

    // ---- names and values ----

    pub fn get<T: for<'a> Deserialize<'a>>(&self, name: &str) -> Result<Option<T>> {
        let mut q = self.db.prepare_cached("SELECT value FROM kv WHERE name = ?")?;
        let v: Option<Vec<u8>> = q.query_row([name], |r| r.get(0)).optional()?;
        Ok(v.map(|v| unpack(&v)).transpose()?)
    }

    pub fn set<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        self.db.prepare_cached("REPLACE INTO kv VALUES (?, ?)")?.execute(params![name, pack(value)])?;
        Ok(())
    }

    pub fn unset(&self, name: &str) -> Result<()> {
        self.db.prepare_cached("DELETE FROM kv WHERE name = ?")?.execute([name])?;
        Ok(())
    }

    /// Leaves nothing of anyone here, except what is kept under these names.
    pub fn clear(&self, keep: &[&str]) -> Result<()> {
        self.together(|| {
            for name in self.names()?.iter().filter(|n| !keep.contains(&n.as_str())) {
                self.unset(name)?;
            }
            for t in
                ["room", "room_kv", "change", "mls", "epoch", "note", "chain", "op", "file", "dead", "hidden", "draft"]
            {
                self.db.execute(&format!("DELETE FROM {t}"), [])?;
            }
            self.set(CLEARED, &true)
        })
    }

    /// The names of everything there is.
    pub fn names(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare_cached("SELECT name FROM kv ORDER BY name")?;
        Ok(q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Everything whose name starts like this.
    pub fn all<T: for<'a> Deserialize<'a>>(&self, prefix: &str) -> Result<Vec<(String, T)>> {
        let mut q = self.db.prepare_cached(
            "SELECT name, value FROM kv WHERE name >= ?1 AND name < ?1 || char(1114111) ORDER BY name",
        )?;
        let rows = q.query_map([prefix], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        let mut out = vec![];
        for r in rows {
            let (n, v) = r?;
            out.push((n, unpack(&v)?));
        }
        Ok(out)
    }

    // ---- rooms ----

    pub fn rooms(&self) -> Result<Vec<(i64, Hash)>> {
        let mut q = self.db.prepare_cached("SELECT n, id FROM room ORDER BY n")?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, hash(r, 1)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_room(&self, id: &Hash) -> Result<i64> {
        self.db.execute("INSERT INTO room (id) VALUES (?)", [&id.0[..]])?;
        Ok(self.db.last_insert_rowid())
    }

    /// Forgets a room with everything in it.
    pub fn drop_room(&self, room: i64) -> Result<()> {
        for t in ["room_kv", "change", "mls", "epoch", "note", "chain", "op", "dead", "hidden"] {
            self.db.execute(&format!("DELETE FROM {t} WHERE room = ?"), [room])?;
        }
        self.db.execute("DELETE FROM draft WHERE room = (SELECT id FROM room WHERE n = ?)", [room])?;
        self.db.execute("DELETE FROM room WHERE n = ?", [room])?;
        self.change(room, 0);
        Ok(())
    }

    pub fn room_get<T: for<'a> Deserialize<'a>>(&self, room: i64, name: &str) -> Result<Option<T>> {
        let mut q = self.db.prepare_cached("SELECT value FROM room_kv WHERE room = ? AND name = ?")?;
        let v: Option<Vec<u8>> = q.query_row(params![room, name], |r| r.get(0)).optional()?;
        Ok(v.map(|v| unpack(&v)).transpose()?)
    }

    pub fn room_set<T: Serialize>(&self, room: i64, name: &str, value: &T) -> Result<()> {
        self.db.prepare_cached("REPLACE INTO room_kv VALUES (?, ?, ?)")?.execute(params![room, name, pack(value)])?;
        Ok(())
    }

    pub fn room_unset(&self, room: i64, name: &str) -> Result<()> {
        self.db.prepare_cached("DELETE FROM room_kv WHERE room = ? AND name = ?")?.execute(params![room, name])?;
        Ok(())
    }

    // ---- who is in a room, and its keys ----

    pub fn save_change(&self, room: i64, c: &SignedChange) -> Result<()> {
        // One that couldn't be read here may come again from the others.
        let mut q = self.db.prepare_cached("REPLACE INTO change VALUES (?, ?, ?)")?;
        q.execute(params![room, &c.id().0[..], pack(c)])?;
        Ok(())
    }

    /// The changes of a room, and how many more there are that this version can't read. One of those doesn't take the room
    /// away: the others still have it, and it stays here for a version that can.
    pub fn changes(&self, room: i64) -> Result<(Vec<SignedChange>, usize)> {
        let (all, other): (Vec<_>, Vec<_>) =
            self.change_rows(room)?.iter().map(|r| unpack(r)).partition(std::result::Result::is_ok);
        Ok((all.into_iter().flatten().collect(), other.len()))
    }

    /// The same as they are stored, the oldest first.
    pub fn change_rows(&self, room: i64) -> Result<Vec<Vec<u8>>> {
        let mut q = self.db.prepare_cached("SELECT data FROM change WHERE room = ? ORDER BY rowid")?;
        Ok(q.query_map([room], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_group(&self, room: i64, changes: &[(Vec<u8>, Option<Vec<u8>>)]) -> Result<()> {
        self.keys.set(Some(Instant::now()));
        self.together(|| {
            for (name, value) in changes {
                pieces::save(&self.db, room, name, value.as_deref())?;
            }
            Ok(())
        })
    }

    pub fn clear_group(&self, room: i64) -> Result<()> {
        self.keys.set(Some(Instant::now()));
        self.db.execute("DELETE FROM mls WHERE room = ?", [room])?;
        Ok(())
    }

    pub fn group(&self, room: i64) -> Result<State> {
        Ok(pieces::load(&self.db, room)?)
    }

    pub fn save_epoch(&self, room: i64, e: &Epoch) -> Result<()> {
        let mut q = self.db.prepare_cached(
            "INSERT INTO epoch (room, name, prev, at, heads, bytes) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET bytes = coalesce(bytes, excluded.bytes), prev = coalesce(prev, excluded.prev)",
        )?;
        let prev = e.prev.as_ref().map(|p| &p.0[..]);
        q.execute(params![room, &e.name.0[..], prev, e.at, pack(&e.heads), e.commit])?;
        Ok(())
    }

    pub fn epoch(&self, room: i64, name: &Hash) -> Result<Option<Epoch>> {
        let mut q = self.db.prepare_cached("SELECT prev, at, heads, bytes FROM epoch WHERE room = ? AND name = ?")?;
        let row = q
            .query_row(params![room, &name.0[..]], |r| {
                let prev = match r.get_ref(0)? {
                    rusqlite::types::ValueRef::Null => None,
                    _ => Some(hash(r, 0)?),
                };
                Ok((prev, r.get(1)?, r.get::<_, Vec<u8>>(2)?, r.get(3)?))
            })
            .optional()?;
        row.map(|(prev, at, heads, commit)| Ok(Epoch { name: *name, prev, at, heads: unpack(&heads)?, commit }))
            .transpose()
    }

    /// The names of the epochs that led to this one, newest first.
    pub fn line(&self, room: i64, from: &Hash, most: usize) -> Result<Vec<Hash>> {
        let mut out = vec![];
        let mut next = Some(*from);
        let mut q = self.db.prepare_cached("SELECT prev FROM epoch WHERE room = ? AND name = ?")?;
        while let Some(n) = next.filter(|_| out.len() < most) {
            out.push(n);
            next = q
                .query_row(params![room, &n.0[..]], |r| match r.get_ref(0)? {
                    rusqlite::types::ValueRef::Null => Ok(None),
                    _ => hash(r, 0).map(Some),
                })
                .optional()?
                .flatten();
        }
        Ok(out)
    }

    pub fn drop_epoch(&self, room: i64, name: &Hash) -> Result<()> {
        self.db.execute("DELETE FROM epoch WHERE room = ? AND name = ?", params![room, &name.0[..]])?;
        Ok(())
    }

    /// Keeps only the epochs on this line, which has the newest first, and the commits of the last ones that together are
    /// no larger than `most`. Whoever is further behind is welcomed anew.
    pub fn trim_epochs(&self, room: i64, line: &[Hash], most: usize) -> Result<()> {
        let mut q = self.db.prepare_cached("SELECT n, name, coalesce(length(bytes), 0) FROM epoch WHERE room = ?")?;
        let rows = q.query_map([room], |r| Ok((r.get::<_, i64>(0)?, hash(r, 1)?, r.get::<_, usize>(2)?)))?;
        let mut all: HashMap<Hash, (i64, usize)> = HashMap::new();
        for r in rows {
            let (n, name, size) = r?;
            all.insert(name, (n, size));
        }
        self.together(|| {
            let mut total = 0;
            for name in line {
                let Some((n, size)) = all.remove(name) else { continue };
                total += size;
                if total > most && size > 0 {
                    self.db.execute("UPDATE epoch SET bytes = NULL WHERE n = ?", [n])?;
                }
            }
            all.values().try_for_each(|(n, _)| self.db.execute("DELETE FROM epoch WHERE n = ?", [n]).map(|_| ()))?;
            Ok(())
        })
    }

    /// Gives the disk back what this doesn't need any more, if that is most of a large file.
    pub fn give_back(&self) -> Result<()> {
        // Some of these come as a text.
        let number = |v: rusqlite::types::Value| match v {
            rusqlite::types::Value::Integer(n) => n.try_into().ok(),
            rusqlite::types::Value::Text(t) => t.parse::<u64>().ok(),
            _ => None,
        };
        let ask = |what: &str| self.db.pragma_query_value(None, what, |r| Ok(number(r.get(0)?).unwrap_or(0)));
        let (all, free, page) = (ask("page_count")?, ask("freelist_count")?, ask("page_size")?);
        if free > all / 2 && free * page > 32 << 20 {
            self.shrink()?;
        }
        Ok(())
    }

    pub fn save_note<T: Serialize>(&self, room: i64, device: &Hash, note: &T) -> Result<()> {
        let mut q = self.db.prepare_cached("REPLACE INTO note VALUES (?, ?, ?)")?;
        q.execute(params![room, &device.0[..], pack(note)])?;
        Ok(())
    }

    pub fn notes<T: for<'a> Deserialize<'a>>(&self, room: i64) -> Result<Vec<T>> {
        let mut q = self.db.prepare_cached("SELECT data FROM note WHERE room = ?")?;
        let rows = q.query_map([room], |r| r.get::<_, Vec<u8>>(0))?;
        rows.map(|r| Ok(unpack(&r?)?)).collect()
    }

    // ---- what was said ----

    pub fn save_chain(&self, room: i64, device: &Hash, c: &Chain) -> Result<()> {
        let mut q = self.db.prepare_cached("REPLACE INTO chain VALUES (?, ?, ?)")?;
        q.execute(params![room, &device.0[..], pack(c)])?;
        Ok(())
    }

    pub fn chains(&self, room: i64) -> Result<HashMap<Hash, Chain>> {
        let mut q = self.db.prepare_cached("SELECT device, data FROM chain WHERE room = ?")?;
        let rows = q.query_map([room], |r| Ok((hash(r, 0)?, r.get::<_, Vec<u8>>(1)?)))?;
        rows.map(|r| r.map_err(StoreError::from).and_then(|(d, c)| Ok((d, unpack(&c)?)))).collect()
    }

    /// The chains as they really are here, if any claims more or less than that. A write that failed can have left one
    /// that does, and then nobody would ever be asked for what is missing.
    pub fn mended(&self, room: i64, chains: &HashMap<Hash, Chain>) -> Result<Vec<(Hash, Chain)>> {
        // Years of messages take long to count, so only those are that came since it was last done.
        let (upto, here): (i64, HashMap<Hash, u64>) = self.room_get(room, COUNTED)?.unwrap_or_default();
        let top: i64 = self.db.prepare_cached("SELECT ifnull(max(n), 0) FROM op")?.query_row([], |r| r.get(0))?;
        // With very many new ones it is faster to count all of them in the index.
        let (upto, mut here) = if top - upto > 10 * MANY_NEW as i64 { (0, HashMap::new()) } else { (upto, here) };
        let mut new = 0;
        // The plus lets it go by what is new, and not through the whole room.
        let mut q = self.db.prepare_cached(&format!(
            "SELECT device, count(DISTINCT place), count(*) FROM op WHERE n > ? AND {}room = ? GROUP BY device",
            if upto == 0 { "" } else { "+" }
        ))?;
        for r in q.query_map([upto, room], |r| Ok((hash(r, 0)?, r.get::<_, u64>(1)?, r.get::<_, u64>(2)?)))? {
            let (d, places, all) = r?;
            *here.entry(d).or_default() += places;
            new += all;
        }
        let (mut out, mut recount) = (vec![], false);
        let mut q = self.db.prepare_cached("SELECT count(DISTINCT place) FROM op WHERE room = ? AND device = ?")?;
        for (d, c) in chains {
            let claimed: u64 = c.parts.iter().map(|(a, b)| b - a + 1).sum();
            let n = here.entry(*d).or_default();
            if *n == claimed {
                continue;
            }
            (*n, recount) = (q.query_row(params![room, &d.0[..]], |r| r.get(0))?, true);
            if *n == claimed {
                continue;
            }
            let mut new = Chain { parts: vec![], ..c.clone() };
            let mut q =
                self.db.prepare_cached("SELECT DISTINCT place FROM op WHERE room = ? AND device = ? ORDER BY place")?;
            for p in q.query_map(params![room, &d.0[..]], |r| r.get::<_, u64>(0))? {
                let p = p?;
                new.add(p, p);
            }
            if new.end() != c.end() {
                let top = new.end().map(|e| self.at_place(room, d, e)).transpose()?.flatten();
                (new.top, new.at) = top.map_or((None, Moment::default()), |(h, l)| (Some(h), l.at));
                new.sig = None;
            }
            out.push((*d, new));
        }
        // On a full disk it counts them again the next time.
        if new > MANY_NEW || recount {
            let _ = self.room_set(room, COUNTED, &(top, here));
        }
        Ok(out)
    }

    /// Saves an operation. Gives back whether it is new here.
    pub fn save_op(&self, room: i64, item: &Item, shows: i64, seen: bool, reached: bool) -> Result<bool> {
        let (l, h) = (&item.link, item.link.hash());
        let what = item.body.as_ref().and_then(|b| read_body(b));
        let kind = what.as_ref().map_or(OpKind::Empty, OpKind::of);
        // It is kept as it is.
        let kind = if what.is_none() && item.body.is_some() { OpKind::Newer } else { kind };
        let mut q = self.db.prepare_cached(
            "INSERT INTO op (room, hash, device, place, ms, tick, link, body, kind, target, shows, seen, reached, words)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET body = excluded.body, kind = excluded.kind, target = excluded.target,
                words = excluded.words, shows = excluded.shows, seen = excluded.seen
             WHERE op.body IS NULL AND excluded.body IS NOT NULL
             RETURNING n",
        )?;
        let row = params![
            room,
            &h.0[..],
            &l.by.0[..],
            l.place,
            l.at.ms,
            l.at.tick,
            pack(l),
            item.body.as_deref(),
            kind as i64,
            what.as_ref().and_then(target).map(|t| t.0.to_vec()),
            shows,
            seen,
            reached,
            what.as_ref().and_then(words),
        ];
        let n: Option<i64> = q.query_row(row, |r| r.get(0)).optional()?;
        n.into_iter().for_each(|n| self.change(room, n));
        Ok(n.is_some())
    }

    fn read_op(&self, raw: (Hash, Vec<u8>, Option<Vec<u8>>, i64, bool, bool)) -> Result<Op> {
        let (hash, link, body, shows, seen, reached) = raw;
        let here = body.is_some();
        let what = body.and_then(|b| read_body(&b));
        Ok(Op { hash, link: unpack(&link)?, newer: here && what.is_none(), what, shows, seen, reached })
    }

    fn ops(&self, rest: &str, p: impl rusqlite::Params) -> Result<Vec<Op>> {
        let mut q = self.db.prepare_cached(&format!("{OP} {rest}"))?;
        let rows = q.query_map(p, op)?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter().map(|r| self.read_op(r)).collect()
    }

    pub fn op(&self, room: i64, hash: &Hash) -> Result<Option<Op>> {
        Ok(self.ops("WHERE room = ? AND hash = ?", params![room, &hash.0[..]])?.pop())
    }

    /// The operations of one chain between two places, newest first, as they travel.
    pub fn stretch(&self, room: i64, device: &Hash, from: u64, to: u64, most: usize) -> Result<Vec<Item>> {
        let mut q = self.db.prepare_cached(
            "SELECT link, body FROM op WHERE room = ? AND device = ? AND place BETWEEN ? AND ? ORDER BY place DESC LIMIT ?",
        )?;
        let rows = q.query_map(params![room, &device.0[..], from, to, most], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
        })?;
        rows.map(|r| {
            let (l, b) = r?;
            Ok(Item { link: unpack(&l)?, body: b.map(Arc::new) })
        })
        .collect()
    }

    /// Messages, calls and what is only for some, before a moment, newest first.
    pub fn before(&self, room: i64, at: (Moment, Hash), now: i64, most: usize) -> Result<Vec<Op>> {
        self.ops(
            "WHERE room = ? AND kind IN (1, 4, 7, 8) AND shows <= ? AND (ms, tick, hash) < (?, ?, ?)
             ORDER BY ms DESC, tick DESC, hash DESC LIMIT ?",
            params![room, now, at.0.ms, at.0.tick, &at.1.0[..], most],
        )
    }

    /// The same from a moment on, oldest first.
    pub fn after(&self, room: i64, at: (Moment, Hash), now: i64, most: usize) -> Result<Vec<Op>> {
        self.ops(
            "WHERE room = ? AND kind IN (1, 4, 7, 8) AND shows <= ? AND (ms, tick, hash) >= (?, ?, ?)
             ORDER BY ms, tick, hash LIMIT ?",
            params![room, now, at.0.ms, at.0.tick, &at.1.0[..], most],
        )
    }

    /// Everything that changes one message, in order.
    pub fn about(&self, room: i64, message: &Hash) -> Result<Vec<Op>> {
        self.ops("WHERE room = ? AND target = ? ORDER BY ms, tick, hash", params![room, &message.0[..]])
    }

    pub fn of_kind(&self, room: i64, kind: OpKind) -> Result<Vec<Op>> {
        self.ops("WHERE room = ? AND kind = ? ORDER BY ms, tick, hash", params![room, kind as i64])
    }

    /// Something newer says what these notes said, so they needn't be read any more to know how things are. They stay, for
    /// devices that don't have them yet.
    pub fn outdate(&self, room: i64, notes: &[Hash]) -> Result<()> {
        self.together(|| {
            let mut q = self.db.prepare_cached("UPDATE op SET kind = ? WHERE room = ? AND hash = ? AND kind = ?")?;
            for h in notes {
                q.execute(params![OpKind::Other as i64, room, &h.0[..], OpKind::Keep as i64])?;
            }
            Ok(())
        })
    }

    /// The messages of a room that nobody here has seen yet, oldest first.
    pub fn unseen(&self, room: i64, now: i64) -> Result<Vec<Op>> {
        self.ops(
            "INDEXED BY op_unseen WHERE room = ? AND kind = 1 AND seen = 0 AND shows <= ? ORDER BY ms, tick, hash",
            params![room, now],
        )
    }

    /// How many of those each device sent.
    pub fn count_unseen(&self, room: i64, now: i64) -> Result<Vec<(Hash, u32)>> {
        let mut q = self.db.prepare_cached(
            "SELECT device, count(*) FROM op INDEXED BY op_new
             WHERE room = ? AND kind = 1 AND seen = 0 AND shows <= ? GROUP BY device",
        )?;
        let rows = q.query_map([room, now], |r| Ok((hash(r, 0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The lowest row of a room in which a message was read or deleted, got its text, or is to show at another time, since
    /// this was last asked. Whoever counted the unread messages up to one before it still has the right number.
    pub fn changed(&self, room: i64) -> i64 {
        self.lowest.borrow_mut().remove(&room).unwrap_or(i64::MAX)
    }

    fn change(&self, room: i64, n: i64) {
        self.lowest.borrow_mut().entry(room).and_modify(|l| *l = n.min(*l)).or_insert(n);
    }

    /// What counts for an unread message changed, as when it was edited.
    pub fn change_op(&self, room: i64, hash: &Hash) -> Result<()> {
        let mut q = self.db.prepare_cached("SELECT n FROM op WHERE room = ? AND hash = ? AND seen = 0")?;
        let n: Option<i64> = q.query_row(params![room, &hash.0[..]], |r| r.get(0)).optional()?;
        n.into_iter().for_each(|n| self.change(room, n));
        Ok(())
    }

    fn change_all(&self) -> Result<()> {
        self.rooms()?.iter().for_each(|(n, _)| self.change(*n, 0));
        Ok(())
    }

    /// The first unread messages in the rows after this one, each with its row.
    pub fn unseen_after(&self, room: i64, n: i64, now: i64, most: usize) -> Result<Vec<(i64, Op)>> {
        let mut q = self.db.prepare_cached(
            "SELECT hash, link, body, shows, seen, reached, n FROM op INDEXED BY op_unread
             WHERE room = ? AND kind = 1 AND seen = 0 AND n > ? AND shows <= ? ORDER BY n LIMIT ?",
        )?;
        let rows = q.query_map(params![room, n, now, most as i64], |r| Ok((r.get(6)?, op(r)?)))?;
        rows.map(|r| r.map_err(StoreError::from).and_then(|(n, o)| Ok((n, self.read_op(o)?)))).collect()
    }

    /// Up to which row everything shows by now that a room has.
    pub fn shown_to(&self, room: i64, now: i64) -> Result<i64> {
        // Hardly anything waits, in any of the rooms.
        let mut q =
            self.db.prepare_cached("SELECT min(n) FROM op INDEXED BY op_shows WHERE shows > ? AND +room = ?")?;
        let waits: Option<i64> = q.query_row(params![now, room], |r| r.get(0))?;
        waits.map_or_else(|| self.newest_row(), |n| Ok(n - 1))
    }

    /// The unread messages of a room up to a moment, oldest first.
    pub fn unseen_until(&self, room: i64, at: Moment, now: i64) -> Result<Vec<Op>> {
        self.ops(
            "INDEXED BY op_unseen WHERE room = ?1 AND kind = 1 AND seen = 0 AND ms <= ?2 AND (ms < ?2 OR tick <= ?3)
             AND shows <= ?4 ORDER BY ms, tick, hash",
            params![room, at.ms, at.tick, now],
        )
    }

    /// The first unread message after a moment that fits.
    pub fn first_unseen(&self, room: i64, at: Moment, now: i64, fits: impl Fn(&Op) -> bool) -> Result<Option<Op>> {
        let mut q = self.db.prepare_cached(&format!(
            "{OP} INDEXED BY op_unseen WHERE room = ?1 AND kind = 1 AND seen = 0 AND ms >= ?2 AND (ms > ?2 OR tick > ?3)
             AND shows <= ?4 ORDER BY ms, tick, hash"
        ))?;
        for r in q.query_map(params![room, at.ms, at.tick, now], op)? {
            let o = self.read_op(r?)?;
            if fits(&o) {
                return Ok(Some(o));
            }
        }
        Ok(None)
    }

    /// When the next message that has to wait may show.
    pub fn next_show(&self, now: i64) -> Result<Option<i64>> {
        let mut q = self.db.prepare_cached("SELECT min(shows) FROM op WHERE shows > ?")?;
        Ok(q.query_row([now], |r| r.get(0))?)
    }

    /// What was shown by a moment goes on showing, although the clock was set back since.
    pub fn keep_shown(&self, was: i64, now: i64) -> Result<()> {
        self.db.execute("UPDATE op SET shows = ?2 WHERE shows > ?2 AND shows <= ?1", params![was, now])?;
        self.change_all()?;
        // If it was set back by mistake, this is for the moment when it is put right.
        let old: Option<(i64, i64)> = self.get(SET_BACK)?;
        self.set(SET_BACK, &old.map_or((was, now), |(a, b)| (was.max(a), now.min(b))))
    }

    /// The clock was set ahead by this much and is now at `now`. If that undoes how it was set back before, then what came
    /// or was kept in between didn't show as early as it says.
    pub fn undo_kept(&self, by: i64, now: i64) -> Result<bool> {
        let Some((was, from)) = self.get::<(i64, i64)>(SET_BACK)? else { return Ok(false) };
        if was > now {
            // It was ahead before it was set back, or this computer was only asleep. Then this only holds for what was
            // dated by a clock that agrees.
            let mut q = self.db.prepare_cached(
                "UPDATE op SET shows = ms WHERE shows >= ?1 AND ms > shows AND ms <= ?2
                 AND (shows = ?1 OR ms - shows >= ?3 - 600000)",
            )?;
            let some = q.execute(params![from, now, by])? > 0;
            self.change_all()?;
            return Ok(some);
        }
        let mut q = self.db.prepare_cached(
            "UPDATE op SET shows = min(ms, shows + ?3) WHERE shows >= ?1 AND shows <= ?2 AND ms > shows",
        )?;
        q.execute(params![from, was.max(now - by), by])?;
        self.change_all()?;
        self.unset(SET_BACK)?;
        Ok(true)
    }

    /// Shows what waits only because this computer's clock was ahead when it came. What was sent faster than anyone types
    /// goes on waiting, unless `all` of it may show, and so does what is dated later than `ahead`. That never holds for
    /// what this device said itself.
    pub fn show_now(&self, room: i64, me: &Hash, now: i64, ahead: i64, all: bool) -> Result<()> {
        // The plus keeps it from going through the whole room. Hardly anything waits, in any of them.
        let mut q = self.db.prepare_cached(
            "UPDATE op SET shows = ?2 WHERE shows > ?2 AND +room = ?1
             AND (device = ?3 OR ms <= ?4 AND (?5 OR shows <= ms + 60000))",
        )?;
        q.execute(params![room, now, &me.0[..], ahead, all])?;
        self.change(room, 0);
        Ok(())
    }

    pub fn set_seen(&self, room: i64, hashes: &[Hash]) -> Result<()> {
        let mut q =
            self.db.prepare_cached("UPDATE op SET seen = 1 WHERE room = ? AND hash = ? AND seen = 0 RETURNING n")?;
        for h in hashes {
            let n: Option<i64> = q.query_row(params![room, &h.0[..]], |r| r.get(0)).optional()?;
            n.into_iter().for_each(|n| self.change(room, n));
        }
        Ok(())
    }

    /// The last row there is. Whatever comes later gets a higher number.
    pub fn newest_row(&self) -> Result<i64> {
        Ok(self.db.prepare_cached("SELECT ifnull(max(n), 0) FROM op")?.query_row([], |r| r.get(0))?)
    }

    /// Marks messages that show by now as seen, up to a row and no more than `most`. Gives back how many it were.
    pub fn set_some_seen(&self, room: i64, upto: i64, now: i64, most: usize) -> Result<usize> {
        let mut q = self.db.prepare_cached(
            "UPDATE op SET seen = 1 WHERE n IN (SELECT n FROM op INDEXED BY op_unread
             WHERE room = ? AND kind = 1 AND seen = 0 AND n <= ? AND shows <= ? LIMIT ?)",
        )?;
        let n = q.execute(params![room, upto, now, most as i64])?;
        if n > 0 {
            self.change(room, 0);
        }
        Ok(n)
    }

    /// Marks everything up to a moment as seen.
    pub fn set_seen_until(&self, room: i64, at: Moment) -> Result<usize> {
        let mut q = self.db.prepare_cached(
            "UPDATE op INDEXED BY op_unseen SET seen = 1
             WHERE room = ?1 AND kind = 1 AND seen = 0 AND ms <= ?2 AND (ms < ?2 OR tick <= ?3)",
        )?;
        Ok(q.execute(params![room, now])?)
    }

    /// The messages nobody has seen here, also those that don't show yet.
    pub fn all_unseen(&self, room: i64) -> Result<Vec<Op>> {
        self.ops("INDEXED BY op_unseen WHERE room = ? AND kind = 1 AND seen = 0", params![room])
    }

    /// For each device whose messages have to wait until they show, the place of the first one.
    pub fn first_waiting(&self, room: i64, now: i64) -> Result<HashMap<Hash, u64>> {
        let mut q = self.db.prepare_cached(
            "SELECT device, min(place) FROM op INDEXED BY op_shows
             WHERE +room = ? AND kind = 1 AND seen = 0 AND shows > ? GROUP BY device",
        )?;
        let rows = q.query_map(params![room, now], |r| Ok((hash(r, 0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The first place in a chain that nobody else has yet.
    pub fn first_unreached(&self, room: i64, device: &Hash) -> Result<Option<u64>> {
        let mut q = self.db.prepare_cached(
            "SELECT min(place) FROM op INDEXED BY op_waits WHERE room = ? AND reached = 0 AND device = ?",
        )?;
        Ok(q.query_row(params![room, &device.0[..]], |r| r.get(0))?)
    }

    /// The messages of one device that nobody else has yet.
    pub fn unreached(&self, room: i64, device: &Hash) -> Result<Vec<Op>> {
        self.ops(
            "INDEXED BY op_waits WHERE room = ? AND reached = 0 AND device = ? AND kind = 1",
            params![room, &device.0[..]],
        )
    }

    /// The messages of one device up to a place have reached someone. Gives back the ones that had been waiting.
    pub fn set_reached(&self, room: i64, device: &Hash, place: u64) -> Result<Vec<Hash>> {
        let mut q = self.db.prepare_cached(
            "SELECT hash FROM op INDEXED BY op_waits WHERE room = ? AND reached = 0 AND device = ? AND place <= ?",
        )?;
        let p = params![room, &device.0[..], place];
        let out = q.query_map(p, |r| hash(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if !out.is_empty() {
            let mut q = self.db.prepare_cached(
                "UPDATE op INDEXED BY op_waits SET reached = 1
                 WHERE room = ? AND reached = 0 AND device = ? AND place <= ?",
            )?;
            q.execute(params![room, &device.0[..], place])?;
        }
        Ok(out)
    }

    /// Takes the body out of an operation. Its place in the chain stays.
    pub fn delete_op(&self, room: i64, hash: &Hash) -> Result<bool> {
        let mut q = self.db.prepare_cached(
            "UPDATE op SET body = NULL, words = NULL, target = NULL, kind = 0, seen = 1
             WHERE room = ? AND hash = ? AND body IS NOT NULL RETURNING n",
        )?;
        let n: Option<i64> = q.query_row(params![room, &hash.0[..]], |r| r.get(0)).optional()?;
        n.into_iter().for_each(|n| self.change(room, n));
        Ok(n.is_some())
    }

    /// Has the search find a message by what it says since it was edited.
    pub fn set_words(&self, room: i64, hash: &Hash, now: &What) -> Result<()> {
        let mut q = self.db.prepare_cached("UPDATE op SET words = ? WHERE room = ? AND hash = ? AND kind = 1")?;
        q.execute(params![words(now), room, &hash.0[..]])?;
        Ok(())
    }

    /// Notes that a message was deleted, whether it is here or still to come. What was said about it goes too, as an edit has
    /// its text. Gives back what was here of all that.
    pub fn bury(&self, room: i64, hash: &Hash) -> Result<Vec<Hash>> {
        let mut gone = vec![];
        let about = self.about(room, hash)?.into_iter().map(|o| o.hash);
        for h in std::iter::once(*hash).chain(about) {
            self.db.prepare_cached("INSERT OR IGNORE INTO dead VALUES (?, ?)")?.execute(params![room, &h.0[..]])?;
            self.db
                .prepare_cached("UPDATE op SET seen = 1 WHERE room = ? AND hash = ? AND body IS NULL")?
                .execute(params![room, &h.0[..]])?;
            if self.delete_op(room, &h)? {
                gone.push(h);
            }
        }
        // That goes for what was only hidden as well.
        let mut q = self.db.prepare_cached("DELETE FROM hidden WHERE room = ?1 AND (hash = ?2 OR of = ?2)")?;
        q.execute(params![room, &hash.0[..]])?;
        Ok(gone)
    }

    /// A removal cleared it. It and what was said about it is gone for everything that looks for it, and set aside until the
    /// removal can't come to nothing any more. Gives back what was here of all that.
    pub fn hide(&self, room: i64, hash: &Hash) -> Result<Vec<Hash>> {
        let mut gone = vec![];
        let about = self.about(room, hash)?.into_iter().map(|o| o.hash);
        for h in std::iter::once(*hash).chain(about) {
            // What was deleted by itself is gone for good.
            if self.is_dead(room, &h)? {
                continue;
            }
            self.db
                .prepare_cached(
                    "INSERT OR REPLACE INTO hidden SELECT room, hash, body, target, shows, seen FROM op
                     WHERE room = ? AND hash = ?",
                )?
                .execute(params![room, &h.0[..]])?;
            self.db.prepare_cached("INSERT OR IGNORE INTO dead VALUES (?, ?)")?.execute(params![room, &h.0[..]])?;
            self.db
                .prepare_cached("UPDATE op SET seen = 1 WHERE room = ? AND hash = ? AND body IS NULL")?
                .execute(params![room, &h.0[..]])?;
            if self.delete_op(room, &h)? {
                gone.push(h);
            }
        }
        Ok(gone)
    }

    /// What is hidden in a room, and what each of them is about.
    pub fn hidden(&self, room: i64) -> Result<Vec<(Hash, Option<Hash>)>> {
        let mut q = self.db.prepare_cached("SELECT hash, of FROM hidden WHERE room = ? ORDER BY of IS NOT NULL")?;
        let rows = q.query_map([room], |r| {
            let of = if r.get_ref(1)? == rusqlite::types::ValueRef::Null { None } else { Some(hash(r, 1)?) };
            Ok((hash(r, 0)?, of))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn is_hidden(&self, room: i64, hash: &Hash) -> Result<bool> {
        let mut q = self.db.prepare_cached("SELECT 1 FROM hidden WHERE room = ? AND hash = ?")?;
        Ok(q.exists(params![room, &hash.0[..]])?)
    }

    /// Whether it changes something that is hidden.
    pub fn is_about_hidden(&self, room: i64, item: &Item) -> Result<bool> {
        let of = item.body.as_ref().and_then(|b| read_body(b)).as_ref().and_then(target);
        of.map_or(Ok(false), |of| self.is_hidden(room, &of))
    }

    /// Whether the text of something hidden is still here.
    pub fn is_set_aside(&self, room: i64, hash: &Hash) -> Result<bool> {
        let mut q = self.db.prepare_cached("SELECT 1 FROM hidden WHERE room = ? AND hash = ? AND body IS NOT NULL")?;
        Ok(q.exists(params![room, &hash.0[..]])?)
    }

    /// It isn't cleared after all. If its text was wiped, it is missing until someone hands it over.
    pub fn show_again(&self, room: i64, hash: &Hash) -> Result<()> {
        let mut q = self.db.prepare_cached("SELECT body, shows, seen FROM hidden WHERE room = ? AND hash = ?")?;
        let row = q.query_row(params![room, &hash.0[..]], |r| {
            Ok((r.get::<_, Option<Vec<u8>>>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?))
        });
        let Some((body, shows, seen)) = row.optional()? else { return Ok(()) };
        for t in ["hidden", "dead"] {
            self.db
                .prepare_cached(&format!("DELETE FROM {t} WHERE room = ? AND hash = ?"))?
                .execute(params![room, &hash.0[..]])?;
        }
        let (Some(body), Some(op)) = (body, self.op(room, hash)?) else {
            self.db
                .prepare_cached("UPDATE op SET seen = 0 WHERE room = ? AND hash = ? AND body IS NULL")?
                .execute(params![room, &hash.0[..]])?;
            return Ok(());
        };
        self.save_op(room, &Item { link: op.link, body: Some(Arc::new(body)) }, shows, seen, op.reached)?;
        Ok(())
    }

    /// Deletes the text of everything that is hidden, for good. Gives back what that was.
    pub fn wipe_hidden(&self, room: i64) -> Result<Vec<Hash>> {
        let mut q = self.db.prepare_cached("SELECT hash FROM hidden WHERE room = ? AND body IS NOT NULL")?;
        let all = q.query_map([room], |r| hash(r, 0))?.collect::<rusqlite::Result<_>>()?;
        self.db.prepare_cached("UPDATE hidden SET body = NULL, seen = 1 WHERE room = ?")?.execute([room])?;
        Ok(all)
    }

    /// Deletes what is still here about messages that were deleted. Older versions left it.
    pub fn bury_rest(&self, room: i64) -> Result<()> {
        let mut q = self.db.prepare_cached(
            "SELECT DISTINCT target FROM op JOIN dead ON dead.room = op.room AND dead.hash = op.target
             WHERE op.room = ? AND target IS NOT NULL",
        )?;
        let of = q.query_map([room], |r| hash(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        of.iter().try_for_each(|h| self.bury(room, h).map(drop))
    }

    /// Whether this was deleted, or is about something that was.
    pub fn is_gone(&self, room: i64, item: &Item) -> Result<bool> {
        if self.is_dead(room, &item.link.hash())? {
            return Ok(true);
        }
        let of = item.body.as_ref().and_then(|b| read_body(b)).as_ref().and_then(target);
        of.map_or(Ok(false), |of| self.is_dead(room, &of))
    }

    pub fn is_dead(&self, room: i64, hash: &Hash) -> Result<bool> {
        let mut q = self.db.prepare_cached("SELECT 1 FROM dead WHERE room = ? AND hash = ?")?;
        Ok(q.exists(params![room, &hash.0[..]])?)
    }

    /// The hash of whatever stands at a place in a chain.
    pub fn at_place(&self, room: i64, device: &Hash, place: u64) -> Result<Option<(Hash, Link)>> {
        let mut q = self.db.prepare_cached("SELECT hash, link FROM op WHERE room = ? AND device = ? AND place = ?")?;
        let r = q.query_row(params![room, &device.0[..], place], |r| Ok((hash(r, 0)?, r.get::<_, Vec<u8>>(1)?)));
        r.optional()?.map(|(h, l)| Ok((h, unpack(&l)?))).transpose()
    }

    /// The first place of a chain, from `lo` on, that is not older than a moment.
    pub fn first_since(&self, room: i64, device: &Hash, lo: u64, ms: i64) -> Result<Option<u64>> {
        let mut q = self
            .db
            .prepare_cached("SELECT min(place) FROM op WHERE room = ? AND device = ? AND place >= ? AND ms >= ?")?;
        Ok(q.query_row(params![room, &device.0[..], lo.min(i64::MAX as u64), ms], |r| r.get(0))?)
    }

    /// The last places of the chains that hold something from a moment on, up to that.
    pub fn ends_after(&self, room: i64, ms: i64, most: usize) -> Result<Vec<Last>> {
        // With each kind named, this only looks at what is that new.
        let mut q = self.db.prepare_cached(
            "SELECT device, max(place), hash FROM op WHERE room = ? AND kind IN (0, 1, 2, 3, 4, 5, 6, 7, 8) AND ms >= ?
             GROUP BY device LIMIT ?",
        )?;
        let rows = q.query_map(params![room, ms, most], |r| {
            Ok(Last { device: hash(r, 0)?, place: r.get(1)?, hash: hash(r, 2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The messages of some devices in a stretch of time.
    pub fn said_by(&self, room: i64, devices: &[Hash], from: i64, to: i64) -> Result<Vec<Op>> {
        let mut out = vec![];
        for d in devices {
            out.extend(self.ops(
                "WHERE room = ? AND device = ? AND ms BETWEEN ? AND ? AND kind IN (1, 2)",
                params![room, &d.0[..], from, to],
            )?);
        }
        Ok(out)
    }

    /// Places whose text is missing though nobody deleted it, as far as this device knows.
    pub fn holes(&self, room: i64, most: usize) -> Result<Vec<Hash>> {
        let mut q = self
            .db
            .prepare_cached("SELECT hash FROM op WHERE room = ? AND kind = 0 AND seen = 0 ORDER BY ms DESC LIMIT ?")?;
        Ok(q.query_map(params![room, most], |r| hash(r, 0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Finds messages that hold every one of the words, newest first.
    pub fn search(&self, text: &str, room: Option<i64>, now: i64, most: usize) -> Result<Vec<(i64, Op)>> {
        let words: Vec<String> = plain(text).split_whitespace().map(ToOwned::to_owned).collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        // The index has the words of every message, newest first. Everything else about them is many times as much, and
        // all of it would have to be read and decrypted.
        let mut q = self.db.prepare_cached(
            "SELECT n, room, words FROM op INDEXED BY op_words
             WHERE kind = 1 AND shows <= ? AND (? IS NULL OR room = ?) AND instr(words, ?) > 0
             ORDER BY ms DESC, tick DESC",
        )?;
        // The longest one is in the fewest messages.
        let longest = words.iter().max_by_key(|w| w.len());
        let mut rows = q.query(params![now, room, room, longest])?;
        let mut found: Vec<(i64, i64)> = vec![];
        while found.len() < most
            && let Some(r) = rows.next()?
        {
            let text = r.get_ref(2)?.as_str().unwrap_or_default();
            if words.iter().all(|w| text.contains(w.as_str())) {
                found.push((r.get(0)?, r.get(1)?));
            }
        }
        let mut out = vec![];
        for (n, room) in found {
            out.extend(self.ops("WHERE n = ?", [n])?.pop().map(|o| (room, o)));
        }
        Ok(out)
    }

    /// The newest message of a room.
    pub fn newest(&self, room: i64, most: i64) -> Result<Moment> {
        // The index has them by kind, and without it this would go through the whole room.
        let mut kinds = self.db.prepare_cached("SELECT min(kind) FROM op WHERE room = ? AND kind > ?")?;
        let mut q = self.db.prepare_cached(
            "SELECT ms, tick FROM op WHERE room = ? AND kind = ? AND ms <= ? ORDER BY ms DESC, tick DESC LIMIT 1",
        )?;
        let (mut newest, mut last) = (Moment::default(), -1);
        while let Some(kind) = kinds.query_row([room, last], |r| r.get::<_, Option<i64>>(0))? {
            let m = q.query_row([room, kind, most], |r| Ok(Moment { ms: r.get(0)?, tick: r.get(1)? })).optional()?;
            (newest, last) = (newest.max(m.unwrap_or_default()), kind);
        }
        Ok(newest)
    }

    // ---- files ----

    pub fn save_file(&self, f: &crate::log::FileRef, by: &Hash, room: i64, now: i64) -> Result<()> {
        let mut q = self.db.prepare_cached("INSERT OR IGNORE INTO file VALUES (?, ?, ?, ?, ?, 0, ?)")?;
        q.execute(params![&f.id[..], pack(f), &by.0[..], room, f.size, now])?;
        Ok(())
    }

    pub fn file(&self, id: &[u8; 32]) -> Result<Option<Stored>> {
        Ok(self.files_where("WHERE id = ?", params![&id[..]])?.pop())
    }

    pub fn files(&self) -> Result<Vec<Stored>> {
        self.files_where("", [])
    }

    /// All about the files that are here.
    pub fn kept_files(&self) -> Result<Vec<Stored>> {
        self.files_where("WHERE here = 1", [])
    }

    /// Which files are here, and how large each is. This is much faster than reading all about them.
    pub fn files_here(&self) -> Result<Vec<([u8; 32], u64)>> {
        let mut q = self.db.prepare_cached("SELECT id, size FROM file INDEXED BY file_here WHERE here = 1")?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    fn files_where(&self, rest: &str, p: impl rusqlite::Params) -> Result<Vec<Stored>> {
        let mut q = self.db.prepare_cached(&format!("SELECT data, by, room, here, used FROM file {rest}"))?;
        let rows = q.query_map(p, |r| Ok((r.get::<_, Vec<u8>>(0)?, hash(r, 1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        rows.map(|r| {
            let (data, by, room, here, used) = r?;
            Ok(Stored { file: unpack(&data)?, by, room, here, used })
        })
        .collect()
    }

    pub fn set_file_here(&self, id: &[u8; 32], here: bool, now: i64) -> Result<()> {
        self.db.prepare_cached("UPDATE file SET here = ?, used = ? WHERE id = ?")?.execute(params![
            here,
            now,
            &id[..]
        ])?;
        Ok(())
    }

    /// The messages whose files may have been left behind: those that were deleted, by their room, and the names under which
    /// files are kept for rooms that are gone.
    pub fn left_behind(&self) -> Result<(Vec<(i64, Hash)>, Vec<String>)> {
        // Hardly any message with a file is deleted, so this looks for what belongs to the deleted ones, and not through
        // all that have files.
        let mut q = self.db.prepare_cached(
            "SELECT o.room, o.hash FROM room r CROSS JOIN op o ON o.room = r.n AND o.kind = 0
             CROSS JOIN kv k ON k.name = 'files ' || o.room || ' ' || lower(hex(o.hash))",
        )?;
        let gone = q.query_map([], |r| Ok((r.get(0)?, hash(r, 1)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut rooms = vec![];
        let mut next = self.db.prepare_cached("SELECT min(name) FROM kv WHERE name >= ? AND name < 'files!'")?;
        let mut from = "files ".to_owned();
        while let Some(name) = next.query_row([&from], |r| r.get::<_, Option<String>>(0))? {
            let n = name.split(' ').nth(1).unwrap_or_default().to_owned();
            // An exclamation mark comes right after the space.
            from = format!("files {n}!");
            rooms.push(n);
        }
        let there = self.rooms()?;
        let mut names = vec![];
        let mut q = self.db.prepare_cached("SELECT name FROM kv WHERE name >= ? AND name < ?")?;
        for n in rooms.iter().filter(|n| !there.iter().any(|(r, _)| r.to_string() == **n)) {
            for name in q.query_map([format!("files {n}"), format!("files {n}!")], |r| r.get(0))? {
                names.push(name?);
            }
        }
        Ok((gone, names))
    }

    pub fn drop_file(&self, id: &[u8; 32]) -> Result<()> {
        self.db.execute("DELETE FROM file WHERE id = ?", [&id[..]])?;
        Ok(())
    }

    // ---- unsent text ----

    pub fn set_draft(&self, room: &Hash, text: &str, re: Option<&Hash>) -> Result<()> {
        if text.is_empty() && re.is_none() {
            self.db.prepare_cached("DELETE FROM draft WHERE room = ?")?.execute([&room.0[..]])?;
        } else {
            let mut q = self.db.prepare_cached("REPLACE INTO draft VALUES (?, ?, ?)")?;
            q.execute(params![&room.0[..], text, re.map(|r| &r.0[..])])?;
        }
        Ok(())
    }

    pub fn drafts(&self) -> Result<Vec<(Hash, String, Option<Hash>)>> {
        let mut q = self.db.prepare_cached("SELECT room, text, re FROM draft")?;
        let rows = q.query_map([], |r| {
            let re = match r.get_ref(2)? {
                rusqlite::types::ValueRef::Null => None,
                _ => Some(hash(r, 2)?),
            };
            Ok((hash(r, 0)?, r.get(1)?, re))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{body_hash, write_body};

    fn item(place: u64, ms: i64, what: &What) -> Item {
        let body = write_body(what);
        let link = Link {
            room: Hash([1; 48]),
            by: Hash([2; 48]),
            place,
            prev: Hash::ZERO,
            epoch: Hash::ZERO,
            at: Moment { ms, tick: 0 },
            ahead: 0,
            body: body_hash(&body),
        };
        Item { link, body: Some(Arc::new(body)) }
    }

    #[test]
    fn a_backup_has_no_keys() {
        let (here, backup, whole) =
            (Store::in_memory().unwrap(), Store::in_memory().unwrap(), Store::in_memory().unwrap());
        let n = here.add_room(&Hash([1; 48])).unwrap();
        here.save_group(n, &[(b"a name".to_vec(), Some(b"a key".to_vec()))]).unwrap();
        here.room_set(n, "other", &5u8).unwrap();
        here.copy_without_keys(&backup, true).unwrap();
        here.copy_to(&whole, true).unwrap();
        assert!(!here.group(n).unwrap().is_empty() && !whole.group(n).unwrap().is_empty());
        assert!(backup.group(n).unwrap().is_empty());
        assert_eq!(backup.room_get::<u8>(n, "other").unwrap(), Some(5));
    }

    #[test]
    fn the_file_is_encrypted_and_comes_back() {
        let dir = std::env::temp_dir().join(format!("warble-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let _ = std::fs::remove_file(&path);
        {
            let s = Store::open(&path, &[7; 32]).unwrap();
            s.set("name", &"Carol".to_owned()).unwrap();
        }
        assert!(matches!(Store::open(&path, &[8; 32]), Err(StoreError::WrongKey)));
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(5).any(|w| w == b"Carol") && !raw.starts_with(b"SQLite format 3"));
        let s = Store::open(&path, &[7; 32]).unwrap();
        assert_eq!(s.get::<String>("name").unwrap().as_deref(), Some("Carol"));
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Damage counts only where something would be read.
    #[test]
    fn a_damaged_page_that_nobody_needs() {
        const PAGE: usize = 4096;
        let dir = std::env::temp_dir().join(format!("warble-pages-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (path, key) = (dir.join("a.db"), [7; 32]);
        let _ = std::fs::remove_file(&path);
        let s = Store::open(&path, &key).unwrap();
        s.set("large", &vec![1u8; 30 * PAGE]).unwrap();
        s.unset("large").unwrap();
        s.set("name", &"Carol".to_owned()).unwrap();
        drop(s);
        let whole = std::fs::read(&path).unwrap();
        let (mut fine, mut broken) = (0, 0);
        for page in 1..whole.len() / PAGE {
            let mut b = whole.clone();
            b[page * PAGE..][..100].fill(0xA5);
            std::fs::write(&path, b).unwrap();
            match Store::open(&path, &key).and_then(|s| s.check_all()) {
                Ok(()) => fine += 1,
                Err(StoreError::Broken) => broken += 1,
                Err(e) => panic!("{e}"),
            }
        }
        assert!(fine >= 20 && broken > 0, "{fine} do no harm and {broken} do");

        // The power went while a page was put in its place, but it is still whole in the other file.
        std::fs::write(&path, &whole).unwrap();
        let s = Store::open(&path, &key).unwrap();
        s.set("name", &"Dave".to_owned()).unwrap();
        let wal = dir.join("a.db-wal");
        let (now, rest) = (std::fs::read(&path).unwrap(), std::fs::read(&wal).unwrap());
        drop(s);
        let mut healed = 0;
        for page in 1..now.len() / PAGE {
            let mut b = now.clone();
            b[page * PAGE..][..100].fill(0xA5);
            std::fs::write(&path, b).unwrap();
            std::fs::write(&wal, &rest).unwrap();
            let _ = std::fs::remove_file(dir.join("a.db-shm"));
            let s = Store::open(&path, &key);
            healed += usize::from(s.is_ok_and(|s| s.check_all().is_ok() && s.check().is_ok()));
        }
        assert!(healed > fine, "{healed} of {}", now.len() / PAGE - 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An older version can't say what these are. It keeps them, and after an update they are there.
    #[test]
    fn what_came_before_an_update_shows_after_it() {
        let path = std::env::temp_dir().join(format!("warble-kinds-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let s = Store::open(&path, &[7; 32]).unwrap();
        let (said, of) = (item(0, 5, &What::text("Hello")), Hash([3; 48]));
        let edit = item(1, 6, &What::Edit { of, text: "b".into() });
        s.save_op(1, &said, 0, false, true).unwrap();
        s.save_op(1, &edit, 0, false, true).unwrap();
        s.db.execute("UPDATE op SET kind = 6, target = NULL, words = NULL", []).unwrap();
        s.set("kinds", &(KINDS - 1)).unwrap();
        let mut odd = item(2, 7, &What::text(""));
        odd.body = Some(Arc::new([vec![0; 16], vec![99, 1]].concat()));
        s.save_op(1, &odd, 0, false, true).unwrap();
        let end = (Moment { ms: 9, tick: 0 }, Hash::ZERO);
        let newer = |s: &Store| s.before(1, end, 9, 9).unwrap().iter().map(|o| o.newer).collect::<Vec<_>>();
        assert_eq!(newer(&s), [true], "there is something that can't be shown");
        drop(s);
        let s = Store::open(&path, &[7; 32]).unwrap();
        assert_eq!(newer(&s), [true, false]);
        assert_eq!(s.unseen(1, 9).unwrap().len(), 1);
        assert_eq!(s.search("hello", None, 9, 9).unwrap().len(), 1);
        assert_eq!(s.of_kind(1, OpKind::About).unwrap().len(), 1);
        drop(s);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn chains_know_their_gaps() {
        let mut c = Chain::default();
        assert_eq!(c.gap(9), Some((0, 9)));
        c.add(5, 9);
        assert_eq!(c.gap(9), Some((0, 4)));
        c.add(0, 2);
        assert_eq!((c.gap(9), c.gap(12)), (Some((3, 4)), Some((10, 12))));
        c.add(3, 4);
        assert_eq!((c.parts.clone(), c.gap(9), c.end()), (vec![(0, 9)], None, Some(9)));
        let c = Chain { floor: 4, parts: vec![(6, 9)], ..Chain::default() };
        assert_eq!(c.gap(9), Some((4, 5)));
        let c = Chain { floor: 6, parts: vec![(6, 9)], ..Chain::default() };
        assert_eq!(c.gap(9), None);
    }

    #[test]
    fn messages_are_found_again() {
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        let all: Vec<_> = ["one fish", "Two FISH", "red"].iter().map(|t| What::text(*t)).collect();
        for (n, w) in all.iter().enumerate() {
            assert!(s.save_op(r, &item(n as u64, n as i64 * 10, w), 0, false, false).unwrap());
        }
        let top = (Moment { ms: i64::MAX, tick: 0 }, Hash([255; 48]));
        assert_eq!(s.before(r, top, 5, 2).unwrap().len(), 2);
        let found = s.search("fish two", None, 5, 10).unwrap();
        assert_eq!(found.len(), 1);
        let h = found[0].1.hash;
        assert_eq!(s.set_reached(r, &Hash([2; 48]), 1).unwrap().len(), 2);
        assert!(s.delete_op(r, &h).unwrap());
        assert!(s.op(r, &h).unwrap().unwrap().what.is_none());
        assert!(s.search("two", None, 5, 10).unwrap().is_empty());
        assert_eq!(s.unseen(r, 5).unwrap().len(), 2);
        s.drop_room(r).unwrap();
        assert!(s.rooms().unwrap().is_empty());
    }

    #[test]
    fn accents_dont_matter_in_a_search() {
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        s.save_op(r, &item(0, 10, &What::text("Off to Köln")), 0, false, false).unwrap();
        let finds = |s: &Store, w: &str| s.search(w, None, 20, 10).unwrap().len();
        assert_eq!((finds(&s, "koln"), finds(&s, "KÖLN"), finds(&s, "bonn")), (1, 1, 0));

        // One that was written down before accents were left out.
        s.db.execute("UPDATE op SET words = 'off to köln'", []).unwrap();
        assert_eq!(finds(&s, "Köln"), 0);
        s.unset("plainer words").unwrap();
        s.make_plain().unwrap();
        assert_eq!(finds(&s, "Köln"), 1);
    }

    #[test]
    fn the_newest_of_every_kind() {
        let s = Store::in_memory().unwrap();
        let (r, other) = (s.add_room(&Hash([1; 48])).unwrap(), s.add_room(&Hash([3; 48])).unwrap());
        assert_eq!(s.newest(r, i64::MAX).unwrap(), Moment::default());
        let hi = What::text("hi");
        let kept = What::Keep { name: "a".into(), value: None };
        for (n, (ms, what)) in [(10, &hi), (30, &kept), (20, &hi), (40, &kept)].into_iter().enumerate() {
            assert!(s.save_op(r, &item(n as u64, ms, what), ms, false, false).unwrap());
        }
        assert!(s.save_op(other, &item(9, 50, &hi), 50, false, false).unwrap());
        let newest = |most| s.newest(r, most).unwrap().ms;
        assert_eq!((newest(i64::MAX), newest(39), newest(29), newest(19), newest(9)), (40, 30, 20, 10, 0));
    }

    #[test]
    fn new_messages_are_counted_without_reading_them() {
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        let save = |n: u64, text: &str| s.save_op(r, &item(n, n as i64, &What::text(text)), n as i64, false, false);
        (0..50).for_each(|n| assert!(save(n, "hi").unwrap()));
        let count = |now| s.count_unseen(r, now).unwrap();
        assert_eq!((count(9), count(100)), (vec![(Hash([2; 48]), 10)], vec![(Hash([2; 48]), 50)]));
        save(50, "hello").unwrap();
        // Its text comes later than the place in the chain.
        let whole = item(51, 51, &What::text("late"));
        s.save_op(r, &Item { body: None, ..whole.clone() }, 51, false, false).unwrap();
        s.save_op(r, &whole, 51, false, false).unwrap();
        let old: Vec<Hash> = s.unseen(r, 49).unwrap().iter().map(|o| o.hash).collect();
        s.set_seen(r, &old).unwrap();
        assert_eq!(count(100), [(Hash([2; 48]), 2)]);
        // Each of these is asked for with every message that comes, and may not go through all that are there.
        for q in [
            "SELECT device, count(*) FROM op INDEXED BY op_new WHERE room = 1 AND kind = 1 AND seen = 0 GROUP BY device",
            "SELECT hash FROM op INDEXED BY op_unread WHERE room = 1 AND kind = 1 AND seen = 0 AND n > 5 ORDER BY n",
        ] {
            let how: String = s.db.query_row(&format!("EXPLAIN QUERY PLAN {q}"), [], |r| r.get(3)).unwrap();
            assert!(how.contains("COVERING INDEX op_new") || how.contains("op_unread (room=? AND rowid>?)"), "{how}");
        }
    }

    #[test]
    fn nothing_shown_is_hidden_again() {
        const DAY: i64 = 86_400_000;
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        for (n, at) in [1, 6, 8].iter().enumerate() {
            assert!(s.save_op(r, &item(n as u64, at * DAY, &What::text("hi")), at * DAY, false, false).unwrap());
        }
        let shown = |now: i64| s.unseen(r, now).unwrap().len();
        assert_eq!((shown(7 * DAY), shown(4 * DAY)), (2, 1));
        // On the seventh day the clock is set back by three. What is from the eighth still waits for it.
        s.keep_shown(7 * DAY, 4 * DAY).unwrap();
        assert_eq!((shown(4 * DAY), shown(7 * DAY), shown(8 * DAY)), (2, 2, 3));
        // That was a mistake. Meanwhile something came, and then the clock is put right.
        assert!(s.save_op(r, &item(3, 7 * DAY + 5, &What::text("hi")), 4 * DAY + 10, false, false).unwrap());
        let shows = || s.unseen(r, i64::MAX).unwrap().iter().map(|o| o.shows).collect::<Vec<_>>();
        assert_eq!(shows(), [DAY, 4 * DAY, 4 * DAY + 10, 8 * DAY]);
        assert!(!s.undo_kept(DAY, 5 * DAY).unwrap());
        assert!(s.undo_kept(3 * DAY, 7 * DAY + 20).unwrap());
        assert_eq!(shows(), [DAY, 6 * DAY, 7 * DAY + 5, 8 * DAY]);
        assert!(!s.undo_kept(3 * DAY, 7 * DAY + 20).unwrap());
    }

    /// The clock is two days ahead, then two days behind, and then it is right.
    #[test]
    fn a_clock_that_was_wrong_twice_leaves_no_wrong_times() {
        const DAY: i64 = 86_400_000;
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        let add = |n: u64, at: i64, shows: i64| {
            assert!(s.save_op(r, &item(n, at, &What::text("hi")), shows, false, false).unwrap());
        };
        let shows = || s.unseen(r, i64::MAX).unwrap().iter().map(|o| o.shows).collect::<Vec<_>>();
        add(0, 9 * DAY, 9 * DAY);
        add(1, 10 * DAY, 10 * DAY);
        // This one was written here, while the clock said it was the twelfth day.
        add(2, 12 * DAY + 5, 12 * DAY + 5);
        s.keep_shown(12 * DAY + 10, 8 * DAY).unwrap();
        assert_eq!(shows(), [8 * DAY; 3]);
        add(3, 10 * DAY + 20, 8 * DAY + 10);
        assert!(s.undo_kept(2 * DAY, 10 * DAY + 30).unwrap());
        assert_eq!(shows(), [9 * DAY, 10 * DAY, 10 * DAY + 20, 8 * DAY]);
        // A computer that was only asleep looks the same. What came late keeps the time when it came.
        add(4, 10 * DAY + 3_600_000, 10 * DAY + 40);
        assert!(!s.undo_kept(DAY / 3, 10 * DAY + 50 + DAY / 3).unwrap());
    }

    /// How much the database did since this was last asked. It counts the steps of all its statements.
    fn steps(s: &Store) -> i32 {
        use rusqlite::ffi;
        let mut all = 0;
        // SAFETY: nothing else uses this connection meanwhile, and each statement lives as long as it is listed.
        unsafe {
            let db = s.db.handle();
            let mut q = ffi::sqlite3_next_stmt(db, std::ptr::null_mut());
            while !q.is_null() {
                all += ffi::sqlite3_stmt_status(q, ffi::SQLITE_STMTSTATUS_VM_STEP, 1);
                q = ffi::sqlite3_next_stmt(db, q);
            }
        }
        all
    }

    /// Opening a chat or writing in it takes no longer after years. Each of these is asked with nearly every message.
    #[test]
    fn a_long_history_costs_nothing() {
        let work = |count: u64| {
            let s = Store::in_memory().unwrap();
            let r = s.add_room(&Hash([1; 48])).unwrap();
            s.together::<_, StoreError>(|| {
                for n in 0..count {
                    s.save_op(r, &item(n, n as i64, &What::text("hi")), n as i64, true, true)?;
                }
                Ok(())
            })
            .unwrap();
            let (now, end) = (count as i64, (Moment { ms: i64::MAX, tick: 0 }, Hash::ZERO));
            let last = item(count - 1, now - 1, &What::text("hi")).link;
            steps(&s);
            let mut all = vec![];
            let mut did = |what: &'static str| all.push((what, steps(&s)));
            assert!(s.unseen(r, now).unwrap().is_empty());
            did("unseen");
            s.set_some_seen(r, i64::MAX, now, usize::MAX >> 1).unwrap();
            did("set_some_seen");
            assert!(s.all_unseen(r).unwrap().is_empty());
            did("all_unseen");
            assert!(s.first_waiting(r, now).unwrap().is_empty());
            did("first_waiting");
            s.first_unreached(r, &last.by).unwrap();
            did("first_unreached");
            s.set_reached(r, &last.by, count).unwrap();
            did("set_reached");
            s.next_show(now).unwrap();
            did("next_show");
            assert_eq!(s.before(r, end, now, 60).unwrap().len(), 60);
            did("before");
            s.about(r, &last.hash()).unwrap();
            did("about");
            s.at_place(r, &last.by, count - 1).unwrap();
            did("at_place");
            s.save_op(r, &item(count, now, &What::text("new")), now, false, false).unwrap();
            did("save_op");
            all
        };
        for ((what, few), (_, many)) in work(100).into_iter().zip(work(3000)) {
            assert!(many <= few + 20, "{what} took {few} steps with 100 messages, and {many} with 3000");
        }
    }

    /// Notes that newer ones have replaced aren't read any more, but other devices still get them.
    #[test]
    fn old_notes_are_put_aside() {
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        let note = |n: u64| item(n, n as i64, &What::Keep { name: "a".into(), value: Some(vec![n as u8]) });
        (0..3).for_each(|n| assert!(s.save_op(r, &note(n), 0, true, true).unwrap()));
        let all = s.of_kind(r, OpKind::Keep).unwrap();
        s.outdate(r, &[all[0].hash, all[1].hash]).unwrap();
        let left = s.of_kind(r, OpKind::Keep).unwrap();
        assert_eq!(left.iter().map(|o| o.hash).collect::<Vec<_>>(), [all[2].hash]);
        let sent = s.stretch(r, &all[0].link.by, 0, 2, 10).unwrap();
        assert!(sent.len() == 3 && sent.iter().all(|i| i.body.is_some()));
    }

    #[test]
    fn what_an_old_version_left_stays_as_it_is() {
        let dir = std::env::temp_dir().join(format!("warble-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let _ = std::fs::remove_file(&path);
        let s = Store::open(&path, &[7; 32]).unwrap();
        s.db.pragma_update(None, "user_version", 1).unwrap();
        drop(s);
        let was = std::fs::read(&path).unwrap();
        assert!(matches!(Store::open(&path, &[7; 32]), Err(StoreError::Old)));
        assert!(matches!(Store::open(&path, &[8; 32]), Err(StoreError::WrongKey)));
        assert!(std::fs::read(&path).unwrap() == was, "nothing was written");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        // It ended in the middle of something, so a part is still in another file.
        let s = Store::open(&dir.join("b.db"), &[7; 32]).unwrap();
        s.db.pragma_update(None, "user_version", 1).unwrap();
        let wal = dir.join("a.db-wal");
        std::fs::copy(dir.join("b.db"), &path).unwrap();
        std::fs::copy(dir.join("b.db-wal"), &wal).unwrap();
        let was = [&path, &wal].map(|f| std::fs::read(f).unwrap());
        assert!(matches!(Store::open(&path, &[7; 32]), Err(StoreError::Old)));
        assert!([&path, &wal].map(|f| std::fs::read(f).unwrap()) == was, "it isn't tidied up either");
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_has_no_picture_for_the_next_start() {
        for history in [true, false] {
            let (a, b) = (Store::in_memory().unwrap(), Store::in_memory().unwrap());
            a.set(STILL, &vec![1u8, 2, 3]).unwrap();
            a.set(CHECKED, &7u8).unwrap();
            a.set("other", &7u8).unwrap();
            a.copy_to(&b, history).unwrap();
            assert_eq!(b.get::<Vec<u8>>(STILL).unwrap(), None);
            assert_eq!(b.get::<u8>(CHECKED).unwrap(), None);
            assert_eq!(b.get::<u8>("other").unwrap(), Some(7));
        }
    }

    #[test]
    fn older_versions_can_tell_that_this_is_newer() {
        let path = std::env::temp_dir().join(format!("warble-newer-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let version = |s: &Store| s.db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap();
        let s = Store::open(&path, &[7; 32]).unwrap();
        assert_eq!(version(&s), i64::from(LAYOUT));
        s.set("a", &5u8).unwrap();
        s.db.pragma_update(None, "user_version", 2).unwrap();
        drop(s);
        let s = Store::open(&path, &[7; 32]).unwrap();
        assert_eq!((version(&s), s.get::<u8>("a").unwrap()), (3, Some(5)));
        s.db.pragma_update(None, "user_version", LAYOUT + 1).unwrap();
        drop(s);
        let was = std::fs::read(&path).unwrap();
        assert!(matches!(Store::open(&path, &[7; 32]), Err(StoreError::Newer)));
        assert!(std::fs::read(&path).unwrap() == was);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_large_file_gets_small_again() {
        let dir = std::env::temp_dir().join(format!("warble-large-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let _ = std::fs::remove_file(&path);
        let size = || std::fs::metadata(&path).unwrap().len();
        let s = Store::open(&path, &[7; 32]).unwrap();
        s.together(|| (0..40).try_for_each(|n| s.set(&format!("n {n}"), &vec![0u8; 1 << 20]))).unwrap();
        s.give_back().unwrap();
        let full = size();
        assert!(full > 40 << 20, "nothing is taken out of a file that is full: {full}");
        s.together(|| (1..40).try_for_each(|n| s.unset(&format!("n {n}")))).unwrap();
        s.give_back().unwrap();
        assert!(size() < 3 << 20, "{full} became {}", size());
        assert_eq!(s.get::<Vec<u8>>("n 0").unwrap().unwrap().len(), 1 << 20);
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_go_together() {
        let s = Store::in_memory().unwrap();
        let r: std::result::Result<(), StoreError> = s.together(|| {
            s.set("a", &1u8)?;
            Err(StoreError::Damaged)
        });
        assert!(r.is_err());
        assert_eq!(s.get::<u8>("a").unwrap(), None);
    }

    /// A database in a folder of its own.
    fn on_disk(name: &str) -> (std::path::PathBuf, Store) {
        let dir = std::env::temp_dir().join(format!("warble-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = Store::open(&dir.join("a.db"), &[7; 32]).unwrap();
        (dir, s)
    }

    #[test]
    fn a_backup_is_read_beside_everything_else() {
        let (dir, s) = on_disk("beside");
        let r = s.add_room(&Hash([1; 48])).unwrap();
        let say = |n: u64| s.save_op(r, &item(n, n as i64, &What::text("hi")), n as i64, true, true).unwrap();
        (0..50).for_each(|n| _ = say(n));
        let beside = s.beside().unwrap();
        // What is said from now on isn't in it, and nobody waits for it to end.
        (50..80).for_each(|n| _ = say(n));
        s.save_group(r, &[(vec![1], Some(vec![2]))]).unwrap();
        s.keys.set(Some(Instant::now()));
        let began = Instant::now();
        s.forget(Duration::ZERO).unwrap();
        assert!(began.elapsed() < Duration::from_secs(3), "it waited for whoever reads: {:?}", began.elapsed());
        assert!(s.keys.get().is_some(), "the old keys go later");
        let other = Store::open(&dir.join("b.db"), &[8; 32]).unwrap();
        other.is_for_now().unwrap();
        beside.copy_to(&other, true).unwrap();
        drop(beside);
        let texts = |s: &Store| s.of_kind(r, OpKind::Message).unwrap().len();
        assert_eq!((texts(&s), texts(&other)), (80, 50));
        s.forget(Duration::ZERO).unwrap();
        assert!(s.keys.get().is_none());
        drop((s, other));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copy_without_history_is_small_and_whole() {
        let (from, to) = (Store::in_memory().unwrap(), Store::in_memory().unwrap());
        let r = from.add_room(&Hash([1; 48])).unwrap();
        from.save_op(r, &item(0, 1, &What::text("hi")), 1, true, true).unwrap();
        let keep = What::Keep { name: "a".into(), value: None };
        from.save_op(r, &item(1, 2, &keep), 2, true, true).unwrap();
        from.set(&format!("files {r} {}", Hash([5; 48]).hex()), &vec![[1u8; 32]]).unwrap();
        from.set("filesystem", &1u8).unwrap();
        from.copy_to(&to, false).unwrap();
        assert!(to.of_kind(r, OpKind::Message).unwrap().is_empty());
        assert_eq!(to.of_kind(r, OpKind::Keep).unwrap().len(), 1);
        assert_eq!(to.names().unwrap().iter().filter(|n| n.starts_with("files")).count(), 1);
        // Each row on its own would take as long as the disk needs for it, and a million of them more than an hour.
        let (dir, full) = on_disk("whole");
        from.set("large", &vec![0u8; 1 << 20]).unwrap();
        full.set_full(true).unwrap();
        assert!(from.copy_to(&full, true).is_err());
        full.set_full(false).unwrap();
        assert_eq!(full.names().unwrap(), ["kinds", "plainer words"], "all of it or nothing");
        drop(full);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Starting, and what goes on all the time, takes no longer after years.
    #[test]
    fn whoever_counted_the_unread_hears_what_changed() {
        let s = Store::in_memory().unwrap();
        let r = s.add_room(&Hash([1; 48])).unwrap();
        let all: Vec<Item> = (0..9).map(|n| item(n, n as i64, &What::text("hi"))).collect();
        all.iter().enumerate().for_each(|(n, i)| _ = s.save_op(r, i, n as i64, false, true).unwrap());
        assert_eq!((s.changed(r), s.changed(r)), (1, i64::MAX));
        let hash = |n: usize| all[n].link.hash();
        assert_eq!(s.count_unseen(r, 100).unwrap(), [(all[0].link.by, 9)]);
        s.set_seen(r, &[hash(6), hash(4)]).unwrap();
        assert_eq!(s.changed(r), 5);
        assert_eq!(s.count_unseen(r, 100).unwrap(), [(all[0].link.by, 7)]);
        assert_eq!(s.count_unseen(r, 2).unwrap(), [(all[0].link.by, 3)], "the others don't show yet");
        let rows: Vec<i64> = s.unseen_after(r, 1, 100, 3).unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(rows, [2, 3, 4], "the next ones in order, and no more than asked for");
        s.set_seen(r, &[hash(4)]).unwrap();
        assert_eq!(s.changed(r), i64::MAX, "it was read before");
        s.bury(r, &hash(2)).unwrap();
        assert_eq!(s.changed(r), 3);
        s.keep_shown(100, 50).unwrap();
        assert!(s.changed(r) < 1);
        assert!(s.undo_kept(50, 100).unwrap());
        assert!(s.changed(r) < 1);
        s.change_op(r, &hash(8)).unwrap();
        assert_eq!(s.changed(r), 9, "it was edited");
        assert_eq!(s.newest_row().unwrap(), 9);
        assert_eq!(s.set_some_seen(r, 8, 100, 2).unwrap(), 2, "no more than asked for");
        assert!(s.changed(r) < 1);
        assert_eq!(s.set_some_seen(r, 8, 100, 100).unwrap(), 3, "only up to that row");
        assert_eq!(s.count_unseen(r, 100).unwrap(), [(all[0].link.by, 1)]);
        // One that came without its text gets it later.
        let empty = item(9, 9, &What::text("later"));
        s.save_op(r, &Item { body: None, ..empty.clone() }, 9, false, true).unwrap();
        s.changed(r);
        assert!(s.save_op(r, &empty, 9, false, true).unwrap());
        assert_eq!(s.changed(r), 10);
        s.drop_room(r).unwrap();
        assert!(s.changed(r) < 1);
    }

    #[test]
    fn years_cost_nothing_at_the_start() {
        let work = |count: u64| {
            let s = Store::in_memory().unwrap();
            let r = s.add_room(&Hash([1; 48])).unwrap();
            let all: Vec<Item> = (0..count).map(|n| item(n, n as i64, &What::text("hi"))).collect();
            s.together::<_, StoreError>(|| {
                for (n, i) in all.iter().enumerate() {
                    s.save_op(r, i, n as i64, false, true)?;
                    s.set(&format!("files {r} {}", i.link.hash().hex()), &vec![[0u8; 32]])?;
                }
                Ok(())
            })
            .unwrap();
            s.set("want a", &1u8).unwrap();
            s.delete_op(r, &all[7].link.hash()).unwrap();
            s.set(&format!("files 77 {}", all[8].link.hash().hex()), &vec![[0u8; 32]]).unwrap();
            let chains = [(Hash([2; 48]), Chain { parts: vec![(0, count - 1)], ..Chain::default() })].into();
            assert!(s.mended(r, &chains).unwrap().is_empty());
            steps(&s);
            let mut all_steps = vec![];
            let mut did = |what: &'static str| all_steps.push((what, steps(&s)));
            assert!(s.mended(r, &chains).unwrap().is_empty());
            did("mended");
            let (gone, names) = s.left_behind().unwrap();
            assert_eq!((gone, names.len()), (vec![(r, all[7].link.hash())], 1));
            did("left_behind");
            assert_eq!(s.all::<u8>("want ").unwrap().len(), 1);
            did("all");
            assert_eq!(s.shown_to(r, count as i64).unwrap(), count as i64);
            did("shown_to");
            assert_eq!(s.unseen_after(r, 1, count as i64, 3).unwrap().len(), 3);
            did("unseen_after");
            let first = s.first_unseen(r, Moment::default(), count as i64, |_| true).unwrap();
            assert_eq!(first.unwrap().link.place, 1);
            did("first_unseen");
            assert_eq!(s.first_waiting(r, count as i64 - 2).unwrap(), [(Hash([2; 48]), count - 1)].into());
            did("first_waiting");
            all_steps
        };
        // More than are counted again at each start.
        for ((what, a), (_, b)) in work(2500).into_iter().zip(work(10_000)) {
            assert!(b < a + 200, "{what}: {a} steps, and {b} with four times as many messages");
        }
    }

    /// Rows that are gone give their numbers to others, and then the count starts over.
    #[test]
    fn messages_are_counted_right_after_a_room_is_gone() {
        let s = Store::in_memory().unwrap();
        let (a, b) = (s.add_room(&Hash([1; 48])).unwrap(), s.add_room(&Hash([2; 48])).unwrap());
        let many = MANY_NEW + 1;
        let fill = |r: i64, from: u64, to: u64| {
            (from..to).for_each(|n| _ = s.save_op(r, &item(n, n as i64, &What::text("hi")), 0, true, true).unwrap());
        };
        let chains = |to: u64| [(Hash([2; 48]), Chain { parts: vec![(0, to - 1)], ..Chain::default() })].into();
        s.together::<_, StoreError>(|| Ok((fill(a, 0, many), fill(b, 0, 500)))).unwrap();
        assert!(s.mended(a, &chains(many)).unwrap().is_empty());
        s.drop_room(b).unwrap();
        fill(a, many, many + 100);
        assert!(s.mended(a, &chains(many + 100)).unwrap().is_empty());
        let wrong = s.mended(a, &chains(many + 105)).unwrap();
        assert_eq!(wrong[0].1.parts, [(0, many + 99)]);
    }

    /// Copies the two files of a database as a backup program would, with `between` happening after the first.
    fn torn(s: &Store, dir: &Path, second_first: bool, between: impl Fn(&Store)) -> std::path::PathBuf {
        let to = dir.join("copy");
        let _ = std::fs::remove_dir_all(&to);
        std::fs::create_dir_all(&to).unwrap();
        let mut two = ["a.db", "a.db-wal"];
        if second_first {
            two.reverse();
        }
        std::fs::copy(dir.join(two[0]), to.join(two[0])).unwrap();
        between(s);
        std::fs::copy(dir.join(two[1]), to.join(two[1])).unwrap();
        to.join("a.db")
    }

    #[test]
    fn a_copy_that_was_taken_while_it_was_written_is_mended() {
        let (dir, s) = on_disk("torn");
        let put = |s: &Store, from: usize, n: usize| {
            s.together(|| {
                for i in from..from + n {
                    s.set(&format!("k {}", i * 7919 % 1000), &vec![(i % 251) as u8; 300 + i * 37 % 2500])?;
                }
                Ok::<_, StoreError>(())
            })
            .unwrap();
        };
        let empty = |s: &Store| {
            s.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0)).unwrap();
        };
        s.set("first", &1u8).unwrap();
        put(&s, 0, 400);
        empty(&s);
        put(&s, 400, 300);
        let mut mended = 0;
        for i in 0..8 {
            let at = 1000 + i * 400;
            let copy = torn(&s, &dir, i % 2 == 1, |s| {
                put(s, at, 200);
                empty(s);
                put(s, at + 200, 200);
            });
            let wal = std::fs::read(copy.with_file_name("a.db-wal")).unwrap();
            if Store::mend(&copy, &[7; 32], "first").unwrap() {
                mended += 1;
                assert!(std::fs::read(copy.with_file_name("a.db-wal-kept")).unwrap() == wal);
            }
            let c = Store::open(&copy, &[7; 32]).unwrap();
            c.check_all().unwrap();
            assert_eq!(c.db.pragma_query_value(None, "integrity_check", |r| r.get::<_, String>(0)).unwrap(), "ok");
        }
        assert!(mended > 0, "none of them was torn");

        // One that fits loses nothing, and neither does one that someone has open.
        let copy = torn(&s, &dir, false, |_| {});
        std::fs::copy(&copy, dir.join("b.db")).unwrap();
        s.set("last", &1u8).unwrap();
        let copy = torn(&s, &dir, false, |_| {});
        assert!(!Store::mend(&copy, &[7; 32], "first").unwrap());
        assert_eq!(Store::open(&copy, &[7; 32]).unwrap().get::<u8>("last").unwrap(), Some(1));
        assert!(!Store::mend(&dir.join("a.db"), &[7; 32], "first").unwrap());
        assert_eq!(s.get::<u8>("last").unwrap(), Some(1));
        put(&s, 0, 10);

        // Where the first file is damaged as well, both stay as they are.
        let copy = torn(&s, &dir, false, |s| {
            put(s, 5000, 400);
            empty(s);
            put(s, 5400, 400);
        });
        let mut all = std::fs::read(&copy).unwrap();
        let half = all.len() / 2;
        all[4096..half].fill(0xA5);
        std::fs::write(&copy, &all).unwrap();
        let wal = copy.with_file_name("a.db-wal");
        let was = std::fs::read(&wal).unwrap();
        assert!(matches!(Store::mend(&copy, &[7; 32], "first"), Err(StoreError::Broken)));
        assert!(std::fs::read(&copy).unwrap() == all && std::fs::read(&wal).unwrap() == was);

        // If it broke off after the second file was moved, that is put back first. But one that is left beside a newer one is
        // only kept.
        let at = |end: &str| copy.with_file_name(format!("a.db{end}"));
        std::fs::rename(&wal, at("-wal-aside")).unwrap();
        assert!(matches!(Store::mend(&copy, &[7; 32], "first"), Err(StoreError::Broken)));
        assert!(std::fs::read(&wal).unwrap() == was && !at("-wal-aside").exists());
        std::fs::write(at("-wal-aside"), "an old one").unwrap();
        assert!(matches!(Store::mend(&copy, &[7; 32], "first"), Err(StoreError::Broken)));
        assert!(std::fs::read(&wal).unwrap() == was && !at("-wal-aside").exists());
        assert_eq!(std::fs::read(at("-wal-kept")).unwrap(), b"an old one");

        // A wrong key isn't damage, and changes nothing either.
        assert!(!Store::mend(&copy, &[8; 32], "first").unwrap());
        assert!(std::fs::read(&copy).unwrap() == all && std::fs::read(&wal).unwrap() == was);
        assert!(matches!(Store::open(&copy, &[8; 32]), Err(StoreError::WrongKey)));
        assert!(std::fs::read(&copy).unwrap() == all && std::fs::read(&wal).unwrap() == was);

        // Both stay as well where the first file is whole, but has nothing of what matters.
        let mut i = 0;
        let (copy, was) = loop {
            let copy = torn(&s, &dir, false, |s| {
                put(s, 6000 + i * 800, 400);
                empty(s);
                put(s, 6400 + i * 800, 200);
            });
            let was = std::fs::read(copy.with_file_name("a.db-wal")).unwrap();
            match Store::mend(&copy, &[7; 32], "something else") {
                Err(StoreError::Broken) => break (copy, was),
                r => assert!(!r.unwrap()),
            }
            i += 1;
        };
        assert!(std::fs::read(copy.with_file_name("a.db-wal")).unwrap() == was);
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_mend_takes() {
        let (dir, s) = on_disk("slow");
        for k in 0..25 {
            s.together(|| {
                for i in 0..4000 {
                    s.set(&format!("k {k} {i}"), &vec![7u8; 2000])?;
                }
                Ok::<_, StoreError>(())
            })
            .unwrap();
        }
        let copy = torn(&s, &dir, false, |_| {});
        let t = std::time::Instant::now();
        assert!(!Store::mend(&copy, &[7; 32], "first").unwrap());
        println!("{} MB, {:?}", std::fs::metadata(&copy).unwrap().len() >> 20, t.elapsed());
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
