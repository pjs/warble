// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures and files. They lie on the disk just as they travel: encrypted, under the hash of what is in them. The key
//! is only ever in a message, so a file here is of no use to anyone who isn't in the chat.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;
use warble_crypto::file::{PIECE, Pieces, SEALED_PIECE, new_key, open, seal, sealed_size};
use warble_crypto::{Hash, pack, unpack_open};
use warble_net::Request;
use warble_sync::log::{FileKind, FileRef, Given, What};
use warble_sync::members::{Icon, Kind};
use warble_sync::store::{Store, Stored};

use crate::api::{Attach, Event, FileUse, Have, Put};
use crate::hidden;
use crate::media::Hub;
use crate::node::{Node, Place, clock};
use crate::spare::Ahead;
use crate::{Fail, Res};

/// Files up to this size load by themselves.
pub const SMALL: u64 = 25 * 1024 * 1024;
/// Pictures of people and rooms are never bigger than this.
const ICON: u64 = 2 * 1024 * 1024;
/// How much from one person loads by itself in a day, unless this device says otherwise.
pub const DAILY: u64 = 1 << 30;
/// This much of the disk is left alone.
pub const SPARE: u64 = 200 * 1024 * 1024;
/// With less than this left, the disk counts as all but full.
const FULL: u64 = 1 << 30;
/// How many files the others are asked about at once before they are cleared.
const ASKED: usize = 100;
const AT_ONCE: usize = 4;
/// So many files up to `TINY` come at once, because each of them waits longer for its first byte than for all the others.
const TINY_AT_ONCE: usize = 16;
const TINY: u64 = 1024 * 1024;
/// How long nobody is asked again for a file that they don't have.
const AGAIN: Duration = Duration::from_secs(60);
/// So many get a file from one device at the same time. The others wait until one of them has it, and get it from there, so
/// that whoever sends something to a big room doesn't have to send it to each of them.
const GIVES: usize = 3;
/// Someone slow counts for so long.
const GIVES_FOR: Duration = Duration::from_secs(30);
/// Nobody waits for anything smaller.
const AT_ONCE_FOR_ALL: u64 = 32 << 10;
/// Whoever waits is told so many of those who have it.
const TOLD: usize = 4;
/// After so many tries in a row that time has passed between two of them, and then it doubles so many times at most.
const TRIES: u32 = 6;
const DOUBLED: u32 = 6;
/// Files go last of everything.
const PRIORITY: i32 = -10;

pub type FileId = [u8; 32];

/// What one device asks another for.
#[derive(Serialize, Deserialize)]
pub enum Wanted {
    File { id: FileId, from: u64 },
    Paper(crate::papers::Paper),
}

/// A file this device is trying to get.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Want {
    by: Hash,
    room: Hash,
    /// Someone tapped it.
    asked: bool,
}

struct Coming {
    from: Hash,
    got: u64,
    tiny: bool,
    task: tokio::task::AbortHandle,
    /// Set by whoever is first: the task once all of the file has come, or whoever stops it before that.
    over: Arc<AtomicBool>,
}

impl Coming {
    /// Stops it, unless all of the file is here and only has to be put in its place. Nobody can stop that half-way, and
    /// another download at the same time would write into the finished file.
    fn stop(&self) -> bool {
        let first = !self.over.swap(true, Ordering::SeqCst);
        if first {
            self.task.abort();
        }
        first
    }
}

/// Which files to ask for next. With thousands that nobody here has, looking through all of them after each answer would
/// keep the processor busy all the time.
#[derive(Default)]
struct Line {
    /// Someone clicked these, and waits for them.
    asked: VecDeque<FileId>,
    tiny: VecDeque<FileId>,
    rest: VecDeque<FileId>,
    /// When to look through all of them again once these are empty.
    next: Option<Instant>,
    /// Who was linked then in the rooms they are from.
    linked: HashMap<Hash, Vec<Hash>>,
}

impl Line {
    fn is_empty(&self) -> bool {
        self.asked.is_empty() && self.tiny.is_empty() && self.rest.is_empty()
    }
}

pub struct Files {
    /// Chats to look at again, because something in them is still waiting.
    pub waiting: HashSet<Hash>,
    /// Each with how large it is.
    wants: HashMap<FileId, (Want, u64)>,
    line: Line,
    coming: HashMap<FileId, Coming>,
    /// Who isn't asked for a file until then, because they don't have it or it didn't come, and how often that was so.
    without: HashMap<(FileId, Hash), (Instant, u32)>,
    /// Who gives a file to others just now, and until when they aren't asked again.
    busy: HashMap<(FileId, Hash), Instant>,
    /// Who says all the time that they give it to others, since when. Those they name may not have it either.
    stalls: HashMap<(FileId, Hash), Instant>,
    /// Who was said to have it.
    known: HashMap<FileId, Vec<Hash>>,
    /// Who is getting a file from here, and since when.
    giving: HashMap<FileId, Vec<(Hash, Instant)>>,
    /// Who got it from here, the latest last.
    gave: HashMap<FileId, Vec<Hash>>,
    saves: HashMap<FileId, Vec<PathBuf>>,
    /// Files of this person that nobody else has yet, since when.
    unsent: HashMap<FileId, i64>,
    /// How much of someone's files loaded by itself today.
    today: (i64, HashMap<Hash, u64>),
    most: Option<u64>,
    daily: u64,
    each: u64,
    /// Pictures of people and rooms that were looked for already.
    icons: HashSet<FileId>,
    checked: Option<Instant>,
    /// From when on the list of all files here may be made again.
    pub listed: Option<Instant>,
    /// The others are being asked what they have, to clear it here.
    clearing: bool,
    /// Files that would have been cleared, but nobody else had them a moment ago.
    kept: HashMap<FileId, Instant>,
}

pub fn folder(dir: &Path) -> PathBuf {
    dir.join("files")
}

pub fn place(dir: &Path, id: &FileId) -> PathBuf {
    folder(dir).join(HEXLOWER.encode(id))
}

fn half(dir: &Path, id: &FileId) -> PathBuf {
    folder(dir).join(format!("{}.part", HEXLOWER.encode(id)))
}

fn want_name(id: &FileId) -> String {
    format!("want {}", HEXLOWER.encode(id))
}

/// Pictures that were pasted wait here, each in a folder of its own, until they are sent.
pub const PASTED: &str = "pasted";

/// Deletes all files, once nobody is signed in any more. Without their keys they are of no use to anyone. Gives back
/// whether none is left.
pub fn clear(dir: &Path) -> bool {
    let mut done = true;
    for f in std::fs::read_dir(folder(dir)).into_iter().flatten().flatten() {
        let name = f.file_name();
        let of = name.to_str().and_then(|n| n.split('.').next());
        if of.is_some_and(|n| id_of(n).is_some())
            && let Err(e) = std::fs::remove_file(f.path())
        {
            tracing::warn!("a file of who was signed in here stays: {e}");
            done = false;
        }
    }
    done
}

/// Deletes what was being encrypted when Warble ended in the middle of it. Nothing may be using the folder yet.
pub fn clear_halves(dir: &Path) {
    for f in std::fs::read_dir(folder(dir)).into_iter().flatten().flatten() {
        if f.path().extension().is_some_and(|e| e == "new")
            && let Err(e) = std::fs::remove_file(f.path())
        {
            tracing::warn!("a file that isn't whole stays: {e}");
        }
    }
}

/// Whether a file here isn't what it was when it came.
fn is_damaged(dir: &Path, id: &FileId) -> bool {
    let mut h = blake3::Hasher::new();
    match std::fs::File::open(place(dir, id)).and_then(|mut f| io::copy(&mut f, &mut h)) {
        Ok(_) => h.finalize().as_bytes() != id,
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

fn unsent_name(id: &FileId) -> String {
    format!("unsent {}", HEXLOWER.encode(id))
}

/// What a message brought along is kept under this name.
fn brought_name(room: i64, message: &Hash) -> String {
    format!("files {room} {}", message.hex())
}

fn id_of(hex: &str) -> Option<FileId> {
    HEXLOWER.decode(hex.as_bytes()).ok()?.try_into().ok()
}

/// Hashes what is written on its way through.
struct Hashing<W>(W, blake3::Hasher);

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.0.write(b)?;
        self.1.update(&b[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Gives a finished file its name once all of it is on the disk. Otherwise the name may be there after a power cut or on
/// a stick that was pulled out, and nothing behind it. This waits for the disk, so it isn't for the core's own thread.
pub fn put(half: &Path, to: &Path) -> io::Result<()> {
    settle(&std::fs::File::options().write(true).open(half)?)?;
    std::fs::rename(half, to)?;
    settle_named(to)
}

/// Waits until a file is on the disk.
fn settle(f: &std::fs::File) -> io::Result<()> {
    let r = f.sync_all();
    // Folders in the network can't do all of it there.
    #[cfg(target_os = "macos")]
    let r = r.or_else(|_| Ok(rustix::fs::fsync(f)?));
    let unknown = |e: &io::Error| {
        matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported)
            || cfg!(windows) && matches!(e.raw_os_error(), Some(1 | 50))
            || cfg!(target_os = "macos") && matches!(e.raw_os_error(), Some(25 | 45 | 102))
    };
    match r {
        Err(e) if unknown(&e) => {
            tracing::debug!("this disk doesn't say when a file is on it: {e}");
            Ok(())
        }
        r => r,
    }
}

/// The same for a file that has just got its name. On a FAT stick, the size of a file and where it starts are beside its
/// name, and Linux writes them to the new name only with the file itself.
fn settle_named(to: &Path) -> io::Result<()> {
    settle(&std::fs::File::options().write(true).open(to)?)?;
    #[cfg(unix)]
    {
        let dir = to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        match std::fs::File::open(dir) {
            Ok(f) => settle(&f)?,
            // Someone may write into a folder without being allowed to look into it.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => tracing::debug!("a folder can't be opened: {e}"),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Does the same with each of them, several at a time, and gives what came out in their order. Most of it is waiting for the
/// disk, which takes one just as long as a few. If one fails, it doesn't begin with any others.
fn each<T: Send, R: Send>(all: Vec<T>, does: impl Fn(T) -> Res<R> + Sync) -> Res<Vec<R>> {
    const MOST: usize = 6;
    let count = all.len().min(MOST);
    let left = Mutex::new(all.into_iter().enumerate().fuse());
    let (done, failed) = (Mutex::new(vec![]), AtomicBool::new(false));
    std::thread::scope(|s| {
        for _ in 0..count {
            s.spawn(|| {
                while !failed.load(Ordering::Relaxed) {
                    let next = left.lock().expect("nobody panics here").next();
                    let Some((i, x)) = next else { break };
                    let r = does(x);
                    failed.fetch_or(r.is_err(), Ordering::Relaxed);
                    done.lock().expect("nobody panics here").push((i, r));
                }
            });
        }
    });
    let mut done = done.into_inner().expect("nobody panics here");
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

/// Encrypts something into the folder of files. What `waits` is on the disk afterwards, and the rest a moment later.
fn seal_from(dir: &Path, from: impl Read, size: u64, name: &str, kind: FileKind, waits: bool) -> Res<FileRef> {
    let key = new_key();
    let temp = folder(dir).join(format!("{}.new", HEXLOWER.encode(&warble_crypto::random::<16>())));
    let mut counted = Counted(from, 0);
    let mut to = Hashing(BufWriter::new(std::fs::File::create(&temp)?), blake3::Hasher::new());
    let done = seal(&key, &mut counted, &mut to).and_then(|()| to.flush());
    if let Err(e) = done {
        let _ = std::fs::remove_file(&temp);
        return Err(e.into());
    }
    let id = *to.1.finalize().as_bytes();
    drop(to.0);
    if counted.1 != size {
        let _ = std::fs::remove_file(&temp);
        return Err("the file changed while it was read".into());
    }
    let to = place(dir, &id);
    if let Err(e) = if waits { put(&temp, &to) } else { std::fs::rename(&temp, &to) } {
        let _ = std::fs::remove_file(&temp);
        return Err(e.into());
    }
    if !waits {
        std::thread::spawn(move || {
            settle_named(&to).unwrap_or_else(|e| tracing::debug!("a file may be gone if the power goes now: {e}"));
        });
    }
    Ok(FileRef { id, key, size, name: name.to_owned(), kind })
}

struct Counted<R>(R, u64);

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(b)?;
        self.1 += n as u64;
        Ok(n)
    }
}

/// Something small, for the core's own thread.
pub fn seal_bytes(dir: &Path, b: &[u8], name: &str) -> Res<FileRef> {
    seal_from(dir, b, b.len() as u64, name, FileKind::default(), false)
}

/// The same for a picture, without what its file hides.
pub fn seal_picture(dir: &Path, b: &[u8], name: &str) -> Res<FileRef> {
    seal_bytes(dir, &hidden::bytes_without(b), name)
}

/// Reads a file that is here into memory.
pub fn open_file(dir: &Path, f: &FileRef) -> Res<Vec<u8>> {
    let mut out = Vec::with_capacity(f.size.min(SMALL * 4) as usize);
    open(&f.key, BufReader::new(std::fs::File::open(place(dir, &f.id))?), &mut out)?;
    Ok(out)
}

/// Reads any part of a file that is here, without opening the rest.
pub struct Reader {
    file: Mutex<(std::fs::File, u64, Vec<u8>)>,
    pieces: Pieces,
    size: u64,
}

impl Reader {
    pub fn open(dir: &Path, f: &FileRef) -> Res<Self> {
        let file = std::fs::File::open(place(dir, &f.id))?;
        Ok(Self { file: Mutex::new((file, u64::MAX, vec![])), pieces: Pieces::new(&f.key), size: f.size })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Fills as much of `to` as the piece at this place holds.
    pub fn read_at(&self, at: u64, to: &mut [u8]) -> std::io::Result<usize> {
        if at >= self.size || to.is_empty() {
            return Ok(0);
        }
        let mut s = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (file, open, piece) = &mut *s;
        let n = at / PIECE as u64;
        if *open != n {
            *open = u64::MAX;
            piece.clear();
            file.seek(SeekFrom::Start(n * SEALED_PIECE as u64))?;
            file.take(SEALED_PIECE as u64).read_to_end(piece)?;
            let last = n == (self.size - 1) / PIECE as u64;
            self.pieces.open(n, last, piece).map_err(std::io::Error::other)?;
            *open = n;
        }
        let from = piece.get((at % PIECE as u64) as usize..).unwrap_or_default();
        let len = from.len().min(to.len());
        to[..len].copy_from_slice(&from[..len]);
        Ok(len)
    }
}

/// Decrypts a file that is here to somewhere else. It never replaces anything: if the name is taken, the new file gets
/// a number. Gives back where it went.
pub fn open_file_to(dir: &Path, f: &FileRef, to: &Path) -> Res<PathBuf> {
    let from = BufReader::new(std::fs::File::open(place(dir, &f.id))?);
    let (file, path) = create_new(to)?;
    let mut out = BufWriter::new(file);
    if let Err(e) = open(&f.key, from, &mut out).and_then(|()| out.flush()) {
        let _ = std::fs::remove_file(&path);
        return Err(e.into());
    }
    drop(out);
    from_the_internet(&path);
    Ok(path)
}

/// A name that is safe on any system. Whoever sent a file picked its name, so it may try to be a path, or to look like
/// another kind of file.
pub fn plain_name(name: &str) -> String {
    const NEVER: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];
    /// Linux takes 255 bytes, which is only 85 characters in Chinese. What is added later, such as " (2)", has to fit, too.
    const MOST: usize = 235;
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    // Macs write a letter and its accent, or the parts of a Korean syllable, one by one, and other systems show them like
    // that.
    let last: String = crate::people::clean(last, 1000)
        .nfc()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let last = last.trim_end_matches(['.', ' ']);
    let (stem, end) = last.rsplit_once('.').map_or((last, String::new()), |(s, e)| (s, format!(".{e}")));
    let (stem, end) = if end.chars().count() > 20 { (last, String::new()) } else { (stem, end) };
    let first = last.split('.').next().unwrap_or_default().trim_end().to_lowercase();
    // Windows takes the small digits for the usual ones here.
    let port = first.strip_prefix("com").or(first.strip_prefix("lpt"));
    let device = NEVER.contains(&&*first)
        || port.is_some_and(|n| n.chars().count() == 1 && n.ends_with(|c| matches!(c, '0'..='9' | '¹' | '²' | '³')));
    let mut room = MOST - end.len();
    let fits = stem.graphemes(true).take(120).take_while(|g| {
        let fits = g.len() <= room;
        room = room.saturating_sub(g.len());
        fits
    });
    let stem: String = fits.collect();
    let stem = if end.is_empty() { stem.trim_end_matches(['.', ' ']) } else { &*stem };
    match (stem.is_empty() && end.is_empty(), device) {
        (true, _) => "file".into(),
        (_, true) => format!("_{stem}{end}"),
        _ => format!("{stem}{end}"),
    }
}

pub fn create_new(to: &Path) -> io::Result<(std::fs::File, PathBuf)> {
    let stem = to.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let end = to.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut path = to.to_owned();
    for n in 2..1000 {
        match std::fs::File::create_new(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                path = to.with_file_name(format!("{stem} ({n}){end}"))
            }
            r => return Ok((r?, path)),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Marks a file as downloaded, so that the system runs its usual checks when someone opens it.
fn from_the_internet(path: &Path) {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(target_os = "macos")]
    {
        let now = clock() / 1000;
        let _ = xattr::set(path, "com.apple.quarantine", format!("0083;{now:x};Warble;").as_bytes());
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = path;
}

impl Files {
    pub fn new(store: &Store) -> Res<Self> {
        let wants = store.all::<Want>("want ")?;
        let unsent = store.all::<i64>("unsent ")?;
        let id = |n: &str| n.split_once(' ').and_then(|(_, h)| id_of(h));
        let mut missing = HashMap::new();
        for (name, w) in wants {
            let file = id(&name).map(|i| store.file(&i)).transpose()?.flatten();
            match file.filter(|f| !f.here) {
                Some(f) => _ = missing.insert(f.file.id, (w, f.file.size)),
                None => store.unset(&name)?,
            }
        }
        Ok(Self {
            waiting: HashSet::new(),
            wants: missing,
            line: Line::default(),
            coming: HashMap::new(),
            without: HashMap::new(),
            busy: HashMap::new(),
            stalls: HashMap::new(),
            known: HashMap::new(),
            giving: HashMap::new(),
            gave: HashMap::new(),
            saves: HashMap::new(),
            unsent: unsent.into_iter().filter_map(|(n, t)| Some((id(&n)?, t))).collect(),
            today: store.get("today")?.unwrap_or_default(),
            most: store.get("space")?.unwrap_or_default(),
            daily: store.get("daily")?.unwrap_or(DAILY),
            each: store.get("each")?.unwrap_or(SMALL),
            icons: HashSet::new(),
            checked: None,
            // Nobody needs the list before everything else shows.
            listed: Some(Instant::now() + Duration::from_secs(1)),
            clearing: false,
            kept: HashMap::new(),
        })
    }

    /// Whether nobody else has this file of ours yet.
    pub fn is_unsent(&self, id: &FileId) -> bool {
        self.unsent.contains_key(id)
    }
}

/// The files that something in a chat brings along.
pub fn files_in(what: &What) -> Vec<&FileRef> {
    fn file(g: &Given) -> Option<&FileRef> {
        if let Given::File(f) = g { Some(f) } else { None }
    }
    match what {
        What::Say { files, ask, .. } => files.iter().chain(ask.iter().filter_map(|a| a.picture.as_ref())).collect(),
        What::EditAsk { ask, .. } => ask.picture.iter().collect(),
        What::Answer { values, .. } => values.iter().filter_map(file).collect(),
        What::Command { values, .. } => values.iter().map(|(_, g)| g).filter_map(file).collect(),
        _ => vec![],
    }
}

/// Counts a file that goes to someone for as long as it does.
struct Giving(Arc<Hub>);

impl Giving {
    fn new(hub: Arc<Hub>) -> Self {
        hub.gives.fetch_add(1, Ordering::Relaxed);
        Self(hub)
    }
}

impl Drop for Giving {
    fn drop(&mut self) {
        self.0.gives.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Node {
    // ---- files of messages ----

    /// Someone said something, which may come with files.
    pub fn note_files(&mut self, room: &Hash, message: &Hash, who: &Hash, what: &What) -> Res {
        let files = files_in(what);
        if files.is_empty() {
            return Ok(());
        }
        let n = self.places[room].room.n;
        let ids: Vec<FileId> = files.iter().map(|f| f.id).collect();
        let (bot, blocked) = (self.account.bot.is_some(), self.is_blocked(who));
        let mut used = self.used_today(who);
        let mut today = self.files.today.clone();
        let want = Want { by: *who, room: *room, asked: false };
        // Each write of its own waits for the disk, and with many files nothing else would go on for seconds.
        let new = self.store.together(|| -> Res<Vec<(FileId, u64)>> {
            let mut new = vec![];
            for f in files {
                let known = self.store.file(&f.id)?.is_some();
                self.store.save_file(f, who, n, self.now)?;
                // What this device sent itself is known here. Everything else is fetched, also from another one of this
                // person.
                if !known && !blocked && f.size <= self.files.each && (bot || used + f.size <= self.files.daily) {
                    used += f.size;
                    self.store.set(&want_name(&f.id), &want)?;
                    new.push((f.id, f.size));
                }
            }
            if !new.is_empty() {
                today.1.insert(*who, used);
                self.store.set("today", &today)?;
            }
            self.store.set(&brought_name(n, message), &ids)?;
            Ok(new)
        })?;
        if !new.is_empty() {
            self.files.today = today;
            for (id, size) in new {
                self.files.wants.insert(id, (want.clone(), size));
                self.line_up_again(&id, false);
            }
            self.look_for_files(None);
        }
        Ok(())
    }

    fn used_today(&mut self, who: &Hash) -> u64 {
        let day = clock().div_euclid(86_400_000);
        if self.files.today.0 != day {
            self.files.today = (day, HashMap::new());
        }
        self.files.today.1.get(who).copied().unwrap_or(0)
    }

    /// The files of messages that were deleted go too, from this device and for good.
    pub fn files_of_deleted(&mut self, room: &Hash, gone: &[Hash]) -> Res {
        let Some(n) = self.places.get(room).map(|p| p.room.n) else { return Ok(()) };
        let mut ids = vec![];
        for h in gone {
            // It may still come back.
            if self.store.is_set_aside(n, h)? {
                continue;
            }
            let name = brought_name(n, h);
            let Some(more) = self.store.get::<Vec<FileId>>(&name)? else { continue };
            let Some(op) = self.store.op(n, h)?.filter(|o| o.what.is_none()) else { continue };
            let who = self.places[room].room.person_of(&op.link.by);
            ids.extend(more.into_iter().map(|id| (id, who)));
            self.store.unset(&name)?;
        }
        self.forget_unused(ids)
    }

    /// Finds what was left behind by messages and rooms that are gone.
    pub fn sweep_files(&mut self) -> Res {
        let rooms: HashMap<i64, Hash> = self.places.iter().map(|(id, p)| (p.room.n, *id)).collect();
        let (deleted, names) = self.store.left_behind()?;
        let mut gone: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (n, h) in deleted {
            rooms.get(&n).into_iter().for_each(|r| gone.entry(*r).or_default().push(h));
        }
        names.iter().try_for_each(|n| self.store.unset(n))?;
        for (room, all) in gone {
            self.files_of_deleted(&room, &all)?;
        }
        Ok(())
    }

    /// Notes which files are gone from the disk, for example because a program for cleaning up took them.
    pub fn miss_files(&mut self) -> Res {
        let Ok(all) = std::fs::read_dir(folder(&self.dir)) else { return Ok(()) };
        let there: HashSet<FileId> = all.flatten().filter_map(|f| id_of(f.file_name().to_str()?)).collect();
        for (id, _) in self.store.files_here()? {
            if !there.contains(&id) {
                self.lost_file(&id)?;
            }
        }
        Ok(())
    }

    /// Forgets files, each with who brought it along. Another message may have the same one, and nobody gets rid of what
    /// someone else sent by sending it too and deleting that.
    fn forget_unused(&mut self, ids: Vec<(FileId, Option<Hash>)>) -> Res {
        if ids.is_empty() {
            return Ok(());
        }
        let used: HashSet<FileId> =
            self.store.all::<Vec<FileId>>("files ")?.into_iter().flat_map(|(_, ids)| ids).collect();
        for (id, who) in ids {
            if !used.contains(&id) && self.store.file(&id)?.is_some_and(|f| Some(f.by) == who) {
                self.forget_file(&id)?;
            }
        }
        Ok(())
    }

    /// Everything of a room that is being deleted.
    pub fn drop_files_of(&mut self, n: i64) -> Res {
        for f in self.store.files()? {
            if f.room == n {
                self.forget_file(&f.file.id)?;
            }
        }
        for (name, _) in self.store.all::<Vec<FileId>>(&format!("files {n} "))? {
            self.store.unset(&name)?;
        }
        Ok(())
    }

    pub fn forget_file(&mut self, id: &FileId) -> Res {
        self.stop_file(id);
        self.unwant(id)?;
        self.sent_file(id)?;
        self.store.drop_file(id)?;
        let _ = std::fs::remove_file(place(&self.dir, id));
        self.dirty.files = true;
        Ok(())
    }

    /// Notes a file that this device made itself.
    pub fn own_file(&mut self, f: &FileRef) -> Res {
        self.own_files(std::slice::from_ref(f))
    }

    fn own_files(&mut self, files: &[FileRef]) -> Res {
        let n = self.places.get(&self.account.own).map_or(0, |p| p.room.n);
        self.store.together(|| -> Res {
            for f in files {
                self.store.save_file(f, &self.me.id, n, self.now)?;
                self.store.set_file_here(&f.id, true, self.now)?;
            }
            Ok(())
        })?;
        self.dirty.files = true;
        Ok(())
    }

    /// The icon of a room and its emoji.
    pub fn want_room(&mut self, room: &Hash) -> Res {
        let Some(l) = self.list(room) else { return Ok(()) };
        let (icon, by) = (l.settings.icon.clone(), self.me.id);
        let emoji: Vec<(FileRef, Hash)> = l.emoji.values().cloned().collect();
        self.want_icon(&icon, &by, room)?;
        emoji.iter().try_for_each(|(f, by)| self.want_small(f, by, room))
    }

    /// Someone's picture, a room's, or an emoji. Those always load.
    pub fn want_icon(&mut self, i: &Icon, who: &Hash, room: &Hash) -> Res {
        let Icon::File(f) = i else { return Ok(()) };
        self.want_small(f, who, room)
    }

    pub fn want_small(&mut self, f: &FileRef, who: &Hash, room: &Hash) -> Res {
        if f.size > ICON
            || !self.files.icons.insert(f.id)
            || self.store.file(&f.id)?.is_some_and(|s| s.here)
            || self.files.wants.contains_key(&f.id)
        {
            return Ok(());
        }
        let own = self.places.get(&self.account.own).map_or(0, |p| p.room.n);
        self.store.save_file(f, who, own, self.now)?;
        self.want(f, who, room, false)
    }

    fn want(&mut self, f: &FileRef, by: &Hash, room: &Hash, asked: bool) -> Res {
        let w = Want { by: *by, room: *room, asked };
        self.store.set(&want_name(&f.id), &w)?;
        self.files.wants.insert(f.id, (w, f.size));
        self.line_up_again(&f.id, false);
        self.look_for_files(None);
        Ok(())
    }

    fn unwant(&mut self, id: &FileId) -> Res {
        self.files.known.remove(id);
        self.files.stalls.retain(|(f, _), _| f != id);
        if self.files.wants.remove(id).is_some() {
            self.store.unset(&want_name(id))?;
        }
        Ok(())
    }

    fn stop_file(&mut self, id: &FileId) {
        if self.files.coming.get(id).is_some_and(|c| !c.stop()) {
            return;
        }
        self.files.coming.remove(id);
        let _ = std::fs::remove_file(half(&self.dir, id));
    }

    // ---- getting them ----

    pub fn get_file(&mut self, chat: &Hash, id: &FileId) -> Res {
        let room = self.chat_room(chat).ok_or("there is no such chat")?;
        let s = self.store.file(id)?.ok_or("there is no such file")?;
        if s.here && place(&self.dir, id).exists() {
            self.store.set_file_here(id, true, self.now)?;
            self.tell(Event::File { id: *id, saved: None });
            return Ok(());
        }
        if s.here {
            self.lost_file(id)?;
        }
        if self.free() < sealed_size(s.file.size).saturating_add(self.spare) {
            return Err("There isn't enough free space on this disk for the file.".into());
        }
        self.files.without.retain(|(f, _), _| f != id);
        self.dirty.chats.insert(room);
        self.want(&s.file, &s.by, &room, true)
    }

    /// The person doesn't want it any more.
    pub fn leave_file(&mut self, id: &FileId) -> Res {
        self.stop_file(id);
        self.files.saves.remove(id);
        self.show_file(id);
        self.unwant(id)?;
        self.look_for_files(None);
        Ok(())
    }

    pub fn save_file(&mut self, chat: &Hash, id: &FileId, to: PathBuf) -> Res {
        let s = self.store.file(id)?.ok_or("there is no such file")?;
        if !s.here || !place(&self.dir, id).exists() {
            self.files.saves.entry(*id).or_default().push(to);
            return self.get_file(chat, id);
        }
        self.store.set_file_here(id, true, self.now)?;
        self.save_to(Some(*chat), s.file, to);
        Ok(())
    }

    /// With a chat, a file that turns out to be damaged is asked for there once more.
    fn save_to(&self, chat: Option<Hash>, f: FileRef, to: PathBuf) {
        let (dir, out, jobs) = (self.dir.clone(), self.out.clone(), self.jobs.clone());
        tokio::task::spawn_blocking(move || {
            let done = match (open_file_to(&dir, &f, &to), chat) {
                (Ok(p), _) => Event::File { id: f.id, saved: Some(p) },
                // It was damaged on this disk, so it is loaded again from someone who has it.
                (Err(_), Some(chat)) if is_damaged(&dir, &f.id) => {
                    return jobs.run(move |n| {
                        if let Err(e) = n.lost_file(&f.id).and_then(|()| n.save_file(&chat, &f.id, to)) {
                            n.tell(Event::Refused(e.to_string()));
                        }
                    });
                }
                (Err(e), _) => Event::Refused(e.to_string()),
            };
            let _ = out.send(done);
        });
    }

    /// A file that should be here is gone from the disk or damaged there, so it has to come again.
    fn lost_file(&mut self, id: &FileId) -> Res {
        tracing::warn!("a file isn't on this disk any more, or it is damaged");
        self.clear_file(id)
    }

    fn free(&self) -> u64 {
        fs4::available_space(&self.dir).unwrap_or(u64::MAX)
    }

    /// Whether there is space for a file beside those that are coming. The messages need some of it, too, so a file that
    /// doesn't fit waits. Small ones, such as the pictures of people, may come for longer.
    fn has_room_for(&self, f: &FileRef) -> bool {
        let rest = |id: &FileId, got: u64| {
            let size = self.store.file(id).ok().flatten().map_or(0, |s| sealed_size(s.file.size));
            size.saturating_sub(got)
        };
        let others: u64 = self.files.coming.iter().map(|(id, c)| rest(id, c.got)).sum();
        let here = std::fs::metadata(half(&self.dir, &f.id)).map_or(0, |m| m.len());
        let spare = if f.size > ICON { self.spare } else { self.spare / 10 };
        self.free() >= rest(&f.id, here).saturating_add(others).saturating_add(spare)
    }

    /// Devices in a room that may have a file and haven't said that they don't.
    fn holders(&self, id: &FileId, room: &Hash) -> Vec<Hash> {
        let mut all = self.linked_in(room);
        all.retain(|d| self.files.without.get(&(*id, *d)).is_none_or(|(until, _)| *until <= Instant::now()));
        all
    }

    /// Something changed for all of them.
    pub fn look_for_files_anew(&mut self) {
        self.line_up();
        self.look_for_files(None);
    }

    /// Asks someone for whatever is still missing.
    pub fn look_for_files(&mut self, new: Option<&Hash>) {
        if let Some(d) = new {
            self.files.without.retain(|(_, w), _| w != d);
        }
        self.files.busy.retain(|_, until| Instant::now() < *until);
        let over = self.files.line.is_empty() && self.files.line.next.is_none_or(|t| t <= Instant::now());
        if new.is_some() || over {
            self.line_up();
        }
        loop {
            // They go on by themselves once things can be saved again.
            if self.cant_save.is_some() || self.files.coming.len() >= TINY_AT_ONCE {
                return;
            }
            let large = self.files.coming.values().filter(|c| !c.tiny).count() < AT_ONCE;
            let (line, wants) = (&mut self.files.line, &self.files.wants);
            let fits = |id: &FileId| large || wants.get(id).is_none_or(|(_, size)| *size <= TINY);
            let asked = line.asked.iter().position(fits).and_then(|i| line.asked.remove(i));
            let next = asked.or_else(|| line.tiny.pop_front());
            let Some(id) = next.or_else(|| if large { line.rest.pop_front() } else { None }) else { return };
            if self.files.coming.contains_key(&id) {
                continue;
            }
            let Some((w, size)) = self.files.wants.get(&id).cloned() else { continue };
            let mut from = self.holders(&id, &w.room);
            let known = self.files.known.get(&id).cloned().unwrap_or_default();
            let busy = |d: &Hash| self.files.busy.contains_key(&(id, *d));
            let stalls = |d: &Hash| self.files.stalls.get(&(id, *d)).is_some_and(|t| t.elapsed() > GIVES_FOR);
            if from.iter().any(|d| busy(d) && !stalls(d)) {
                // The others are only getting it now, too.
                from.retain(|d| known.contains(d) && !busy(d));
            } else {
                from.retain(|d| !busy(d));
            }
            // Whoever is said to have it does, and otherwise whoever sent it is the likeliest. Not everyone asks the same of
            // them, and a short way is better than a long one.
            let best = from.into_iter().min_by_key(|d| {
                let l = self.net.link(d);
                let sender = self.known.get(d).is_some_and(|k| k.person == w.by);
                let turn = known.contains(d).then(|| Hash::of("warble turn", &[&id, &self.me.device.0, &d.0]));
                let relayed = l.as_ref().is_some_and(warble_net::Link::is_relayed);
                (stalls(d), turn.is_none(), !sender, relayed, turn, l.map(|l| l.rtt()))
            });
            let Some(d) = best else {
                // Someone may be asked again soon.
                let soon = Instant::now() + Duration::from_secs(1);
                self.files.line.next = self.files.line.next.map(|t| t.min(soon));
                continue;
            };
            let big = size > SMALL;
            let Some(l) = self.net.link(&d) else { continue };
            if big && l.is_relayed() && !self.may_carry(&d) {
                continue;
            }
            let Ok(Some(s)) = self.store.file(&id) else { continue };
            if !self.has_room_for(&s.file) {
                self.files.line.next = Some(Instant::now() + Duration::from_secs(5));
                continue;
            }
            let (dir, jobs, over) = (self.dir.clone(), self.jobs.clone(), Arc::new(AtomicBool::new(false)));
            let ends = over.clone();
            let task = tokio::spawn(async move {
                let (j, by) = (jobs.clone(), tokio::task::id());
                let r = fetch(&dir, &l, &s.file, &ends, move |got| {
                    j.run(move |n| {
                        if let Some(c) = n.files.coming.get_mut(&id) {
                            c.got = got;
                            n.show_file(&id);
                        }
                    });
                });
                let r = r.await;
                jobs.run(move |n| {
                    if let Err(e) = n.file_came(&id, &d, by, r) {
                        tracing::warn!("a file couldn't be noted: {e}");
                    }
                });
            });
            self.files
                .coming
                .insert(id, Coming { from: d, got: 0, tiny: size <= TINY, task: task.abort_handle(), over });
            self.show_file(&id);
        }
    }

    /// Someone else may have this one.
    fn line_up_again(&mut self, id: &FileId, first: bool) {
        let Some((w, size)) = self.files.wants.get(id) else { return };
        let line = &mut self.files.line;
        let line = match w.asked {
            true => &mut line.asked,
            false if *size <= TINY => &mut line.tiny,
            false => &mut line.rest,
        };
        if first { line.push_front(*id) } else { line.push_back(*id) }
    }

    /// Goes through all files that are still missing, and lines up those that someone here may have.
    fn line_up(&mut self) {
        let now = Instant::now();
        let mut line = Line::default();
        let mut next = now + AGAIN;
        let mut linked: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (id, (w, size)) in &self.files.wants {
            let all = linked.entry(w.room).or_insert_with(|| self.linked_in(&w.room));
            let mut may = false;
            for d in all.iter() {
                let without = self.files.without.get(&(*id, *d)).map(|(until, _)| until);
                match without.max(self.files.busy.get(&(*id, *d))) {
                    Some(until) if *until > now => next = next.min(*until),
                    _ => may = true,
                }
            }
            if all.is_empty() {
                next = now + Duration::from_secs(1);
            }
            if may && !self.files.coming.contains_key(id) {
                match w.asked {
                    true => line.asked.push_back(*id),
                    false if *size <= TINY => line.tiny.push_back(*id),
                    false => line.rest.push_back(*id),
                }
            }
        }
        line.next = Some(if line.is_empty() { next } else { now });
        line.linked = linked;
        self.files.line = line;
    }

    /// Big files don't go over the public relays, because those are for everyone.
    fn may_carry(&self, d: &Hash) -> bool {
        let Some(k) = self.known.get(d) else { return false };
        self.places.values().any(|p| {
            let l = p.room.list();
            !l.settings.relay.is_empty() && l.members.contains_key(&k.person)
        })
    }

    fn show_file(&mut self, id: &FileId) {
        if let Some((w, _)) = self.files.wants.get(id) {
            self.dirty.chats.insert(w.room);
        }
    }

    fn file_came(&mut self, id: &FileId, d: &Hash, by: tokio::task::Id, r: Res<Came>) -> Res {
        // It was stopped while this was on its way. Then it says nothing about whether they have the file.
        if self.files.coming.get(id).is_none_or(|c| c.task.id() != by) && !matches!(r, Ok(Came::All)) {
            return Ok(());
        }
        self.files.coming.remove(id);
        let want = self.files.wants.get(id).map(|(w, _)| w.clone());
        match r {
            // The message that it belongs to was deleted while it was put in its place.
            Ok(Came::All) if self.store.file(id)?.is_none() => {
                let _ = std::fs::remove_file(place(&self.dir, id));
            }
            Ok(Came::All) => {
                self.store.set_file_here(id, true, self.now)?;
                self.show_file(id);
                self.unwant(id)?;
                self.dirty.files = true;
                self.dirty.everyone |=
                    want.as_ref().is_some_and(|w| self.places.get(&w.room).is_none_or(|p| p.kind == Kind::Own));
                for to in self.files.saves.remove(id).unwrap_or_default() {
                    if let Some(s) = self.store.file(id)? {
                        self.save_to(None, s.file, to);
                    }
                }
                self.tell(Event::File { id: *id, saved: None });
                self.file_for_program(id);
            }
            Ok(Came::NotThere) => {
                // They may get it later, but the longer they haven't, the less likely that is.
                let (until, tries) = self.files.without.entry((*id, *d)).or_insert((Instant::now(), 0));
                let more = if want.is_some_and(|w| w.asked) { 0 } else { tries.saturating_sub(TRIES) };
                *until = Instant::now() + AGAIN * (1 << more);
                *tries = ((*tries).max(TRIES) + 1).min(TRIES + DOUBLED);
                self.show_file(id);
            }
            Ok(Came::Busy(others)) => {
                // Not everyone who waits comes back at the same moment.
                let turn = u64::from(Hash::of("warble turn", &[id, &self.me.device.0, &d.0]).0[0]) * 4;
                self.files.busy.insert((*id, *d), Instant::now() + Duration::from_millis(1000 + turn));
                for o in &others {
                    self.files.without.remove(&(*id, *o));
                }
                let known = self.files.known.entry(*id).or_default();
                known.extend(others.into_iter().filter(|o| self.net.link(o).is_some()));
                known.sort_unstable();
                known.dedup();
                self.files.stalls.entry((*id, *d)).or_insert_with(Instant::now);
                self.show_file(id);
            }
            Ok(Came::NotSaved(e)) => {
                tracing::warn!("a file can't be saved: {e}");
                // Something else filled the disk meanwhile. What came so far would keep the messages from coming, too.
                if self.free() < self.spare / 10 {
                    let _ = std::fs::remove_file(half(&self.dir, id));
                }
                self.not_saved();
                self.show_file(id);
            }
            Err(e) => {
                tracing::debug!("a file didn't come: {e}");
                // Most of the time that was only a moment, as when they start Warble again.
                let (until, tries) = self.files.without.entry((*id, *d)).or_insert((Instant::now(), 0));
                *until = Instant::now() + Duration::from_secs(1 << (*tries).min(TRIES)).min(AGAIN);
                *tries = (*tries + 1).min(TRIES);
                self.show_file(id);
            }
        }
        // If someone else here may have it, they are asked next.
        self.line_up_again(id, true);
        self.look_for_files(None);
        Ok(())
    }

    /// A link went away. Files that were coming over it are asked for elsewhere.
    pub fn files_lost(&mut self, d: &Hash) {
        self.files.without.retain(|(_, w), _| w != d);
        self.files.busy.retain(|(_, w), _| w != d);
        self.files.stalls.retain(|(_, w), _| w != d);
        let lost: Vec<FileId> = self.files.coming.iter().filter(|(_, c)| c.from == *d).map(|(i, _)| *i).collect();
        for id in lost {
            if self.files.coming.get(&id).is_some_and(Coming::stop) {
                self.files.coming.remove(&id);
            }
            self.show_file(&id);
            self.line_up_again(&id, true);
        }
        self.look_for_files(None);
    }

    /// Where a file is, for the chat.
    pub fn have(&self, f: &FileRef, room: &Hash) -> Have {
        if self.store.file(&f.id).ok().flatten().is_some_and(|s| s.here) {
            return Have::Here;
        }
        if let Some(c) = self.files.coming.get(&f.id) {
            let from = self.known.get(&c.from).map_or(c.from, |k| k.person);
            return Have::Coming(from, c.got as f32 / sealed_size(f.size).max(1) as f32);
        }
        if self.holders(&f.id, room).is_empty() { Have::Nowhere } else { Have::There }
    }

    // ---- giving them ----

    pub fn on_asked(&mut self, d: &Hash, what: &[u8], r: Request) {
        let (id, from) = match unpack_open::<Wanted>(what) {
            Ok(Wanted::File { id, from }) => (id, from),
            Ok(Wanted::Paper(p)) => return self.give_paper(p, r),
            Err(_) => return,
        };
        let here = self.store.file(&id).ok().flatten().is_some_and(|s| s.here);
        let path = here.then(|| place(&self.dir, &id));
        let own = self.known.get(d).is_none_or(|k| k.person == self.me.id) || self.is_beside(d);
        let size = self.store.file(&id).ok().flatten().map_or(0, |s| sealed_size(s.file.size));
        // Older versions would take it for a no.
        let shares = !own && here && size.saturating_sub(from) > AT_ONCE_FOR_ALL && self.hands_on(d);
        if shares {
            let all = self.files.giving.entry(id).or_default();
            all.retain(|(o, t)| o != d && t.elapsed() < GIVES_FOR);
            if all.len() >= GIVES {
                let gave = self.files.gave.get(&id).cloned().unwrap_or_default();
                // Nobody hears of someone who isn't in a room with them.
                let mut gave: Vec<Hash> = gave.into_iter().filter(|o| o != d && self.are_together(d, o)).collect();
                gave.sort_by_cached_key(|o| Hash::of("warble turn", &[&d.0, &o.0]));
                gave.truncate(TOLD);
                tokio::spawn(async move {
                    let mut send = r.send;
                    let _ = send.write_all(&[2]).await;
                    let _ = send.write_all(&pack(&gave)).await;
                    let _ = send.finish();
                });
                return;
            }
            all.push((*d, Instant::now()));
        }
        let d = *d;
        let (net, hub, jobs, link) = (self.net.clone(), self.hub.clone(), self.jobs.clone(), self.net.link(&d));
        let to = d;
        tokio::spawn(async move {
            let Request { mut send, .. } = r;
            let _gives = (!own).then(|| Giving::new(hub.clone()));
            let file = match path {
                Some(p) => tokio::fs::File::open(p).await.ok(),
                None => None,
            };
            let Some(mut f) = file else {
                let _ = send.write_all(&[0]).await;
                let _ = send.finish();
                return;
            };
            let all = async {
                send.write_all(&[1]).await.map_err(io::Error::other)?;
                f.seek(SeekFrom::Start(from)).await?;
                let mut b = vec![0; 64 * 1024];
                let mut ahead = link.clone().map(Ahead::new);
                loop {
                    let n = f.read(&mut b).await?;
                    if n == 0 {
                        break;
                    }
                    if let Some(a) = &mut ahead {
                        a.room(n).await;
                    }
                    hub.beside_voices(&net, &to).await;
                    for piece in b[..n].chunks(4096) {
                        hub.beside_streams(&net, piece.len()).await;
                        if let Some(l) = &link {
                            l.pace(piece.len()).await;
                        }
                        send.write_all(piece).await.map_err(io::Error::other)?;
                    }
                }
                send.finish().map_err(io::Error::other)?;
                send.stopped().await.map_err(io::Error::other)?;
                Ok::<_, io::Error>(())
            };
            let went = all.await.is_ok();
            jobs.run(move |n| {
                if shares {
                    n.gave_file(&id, &d, went);
                }
                if went && !own {
                    let _ = n.sent_file(&id);
                }
            });
        });
    }

    /// Whether a device can be told to get a file from someone else.
    fn hands_on(&self, d: &Hash) -> bool {
        self.places.values().any(|p| p.room.hands_on(d))
    }

    /// Whether two linked devices are in a room together.
    fn are_together(&self, a: &Hash, b: &Hash) -> bool {
        let both = |p: &Place| [a, b].iter().all(|d| p.room.list().device(d).is_some());
        self.net.link(b).is_some() && self.places.values().any(both)
    }

    /// Someone got a file from here, or didn't.
    fn gave_file(&mut self, id: &FileId, to: &Hash, went: bool) {
        if let Some(all) = self.files.giving.get_mut(id) {
            all.retain(|(d, _)| d != to);
            if all.is_empty() {
                self.files.giving.remove(id);
            }
        }
        if went {
            // Only whoever asks at about the same time needs to know.
            if self.files.gave.len() > 100 {
                self.files.gave.clear();
            }
            let all = self.files.gave.entry(*id).or_default();
            all.retain(|d| d != to);
            all.push(*to);
        }
    }

    /// Someone else has a file of this person now.
    fn sent_file(&mut self, id: &FileId) -> Res {
        if self.files.unsent.remove(id).is_some() {
            self.store.unset(&unsent_name(id))?;
            if let Some(s) = self.store.file(id)? {
                let room = self.places.iter().find(|(_, p)| p.room.n == s.room).map(|(id, _)| *id);
                self.dirty.chats.extend(room);
            }
        }
        Ok(())
    }

    // ---- sending them ----

    /// Encrypts files, then sends the message that goes with them.
    pub fn attach_files(&self, files: Vec<Attach>, then: impl FnOnce(&mut Self, Vec<FileRef>) -> Res + Send + 'static) {
        self.try_files(files, move |n, list| {
            if let Err(e) = list.and_then(|l| then(n, l)) {
                n.refuse(e);
            }
        });
    }

    pub fn refuse(&self, e: Fail) {
        self.tell(match e {
            Fail::Unread(name, why) => Event::Unread { name, why },
            Fail::Gone(names) => Event::Gone(names),
            e => Event::Refused(e.to_string()),
        });
    }

    /// The same, for whoever wants to know what went wrong.
    pub fn try_files(&self, files: Vec<Attach>, then: impl FnOnce(&mut Self, Res<Vec<FileRef>>) + Send + 'static) {
        let (dir, jobs) = (self.dir.clone(), self.jobs.clone());
        tokio::task::spawn_blocking(move || {
            let seal = |a: Attach| {
                let name = a.name.clone();
                attach(&dir, a).map_err(|e| Fail::Unread(name, e.to_string()))
            };
            let is_gone = |a: &&Attach| a.path.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
            let gone: Vec<String> = files.iter().filter(is_gone).map(|a| a.name.clone()).collect();
            let done: Res<Vec<FileRef>> = if gone.len() > 1 { Err(Fail::Gone(gone)) } else { each(files, seal) };
            jobs.run(move |n| {
                let list = done.and_then(|list| {
                    n.own_files(&list)?;
                    Ok(list)
                });
                then(n, list);
            });
        });
    }

    /// Encrypts the files among what someone filled in, then goes on.
    pub fn put_in(
        &mut self,
        values: Vec<Put>,
        then: impl FnOnce(&mut Self, Vec<Given>) -> Res + Send + 'static,
    ) -> Res {
        let files: Vec<Attach> =
            values.iter().filter_map(|p| if let Put::File(a) = p { Some(a.clone()) } else { None }).collect();
        let fill = move |files: Vec<FileRef>| {
            let mut files = files.into_iter();
            let given = values.into_iter().map(|p| match p {
                Put::Is(g) => g,
                Put::File(_) => files.next().map(Given::File).unwrap_or_default(),
            });
            given.collect()
        };
        if files.is_empty() {
            return then(self, fill(vec![]));
        }
        self.attach_files(files, move |n, files| then(n, fill(files)));
        Ok(())
    }

    /// Notes which chat files of this person went to.
    pub fn sent_with(&mut self, room: &Hash, message: &Hash, files: &[FileRef]) -> Res {
        let Some(n) = self.places.get(room).map(|p| p.room.n) else { return Ok(()) };
        if files.is_empty() {
            return Ok(());
        }
        let ids: Vec<FileId> = files.iter().map(|f| f.id).collect();
        // Each write of its own waits for the disk, and with many files nothing else would go on for seconds.
        self.store.together(|| -> Res {
            for f in files {
                self.store.drop_file(&f.id)?;
                self.store.save_file(f, &self.me.id, n, self.now)?;
                self.store.set_file_here(&f.id, true, self.now)?;
                if f.size <= SMALL {
                    self.store.set(&unsent_name(&f.id), &self.now)?;
                }
            }
            Ok(self.store.set(&brought_name(n, message), &ids)?)
        })?;
        let small = files.iter().filter(|f| f.size <= SMALL);
        self.files.unsent.extend(small.map(|f| (f.id, self.now)));
        self.dirty.files = true;
        Ok(())
    }

    // ---- space ----

    pub fn files_tick(&mut self) -> Res {
        if !self.files.wants.is_empty() {
            // Someone may be online for a moment before they are in the room, and they may have what nobody else has.
            if self.files.line.linked.iter().any(|(r, was)| self.linked_in(r) != *was) {
                self.line_up();
            }
            self.look_for_files(None);
        }
        // Whoever has the message but doesn't load the file by itself is no reason to say that it waits forever.
        let late: Vec<FileId> =
            self.files.unsent.iter().filter(|(_, t)| self.now - **t > 90_000).map(|(i, _)| *i).collect();
        for id in late {
            let room = self.store.file(&id)?.map(|s| s.room);
            let room = room.and_then(|n| self.places.iter().find(|(_, p)| p.room.n == n).map(|(id, _)| *id));
            match room {
                Some(r) if self.linked_in(&r).iter().all(|d| self.is_beside(d)) => {}
                _ => self.sent_file(&id)?,
            }
        }
        if self.files.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.files.checked = Some(Instant::now());
            if !self.is_in_place() {
                self.not_saved();
            }
            self.make_space()?;
        }
        Ok(())
    }

    /// Clears the oldest files of whoever takes up the most, once they take more than they may or the disk is all but
    /// full. What this person sent stays, and so does whatever nobody else has right now.
    fn make_space(&mut self) -> Res {
        if self.files.clearing {
            return Ok(());
        }
        let free = fs4::available_space(&self.dir).unwrap_or(u64::MAX);
        let all = fs4::total_space(&self.dir).unwrap_or(0);
        let tight = missing(all, free);
        let used: u64 = self.store.files_here()?.iter().map(|(_, size)| sealed_size(*size)).sum();
        let much = self.files.most.map_or(0, |m| used.saturating_sub(m));
        let over = tight.max(much);
        if over == 0 {
            return Ok(());
        }
        let mut files = self.store.kept_files()?;
        if much == 0 {
            // A file that was just opened doesn't vanish because something else fills the disk.
            files.retain(|f| self.now - f.used > 60 * 60_000);
        }
        let own = self.places.get(&self.account.own).map(|p| p.room.n);
        self.files.kept.retain(|_, t| t.elapsed() < Duration::from_secs(600));
        files.retain(|f| {
            f.by != self.me.id && f.file.size > 0 && Some(f.room) != own && !self.files.kept.contains_key(&f.file.id)
        });
        files.sort_by_key(|f| std::cmp::Reverse(f.used));
        let rooms: HashMap<i64, Hash> = self.places.iter().map(|(id, p)| (p.room.n, *id)).collect();
        let mut each: HashMap<Hash, u64> = HashMap::new();
        for f in &files {
            *each.entry(f.by).or_default() += sealed_size(f.file.size);
        }
        let mut next = vec![];
        while next.len() < ASKED {
            let Some((who, _)) = each.iter().max_by_key(|(_, n)| **n).map(|(w, n)| (*w, *n)) else { break };
            let Some(i) = files.iter().rposition(|f| f.by == who) else {
                each.remove(&who);
                continue;
            };
            let f = files.remove(i);
            *each.entry(who).or_default() -= sealed_size(f.file.size);
            let links = rooms.get(&f.room).map(|r| self.keepers(r, &f.by)).unwrap_or_default();
            next.push((f, links));
        }
        if next.is_empty() {
            return Ok(());
        }
        self.files.clearing = true;
        let jobs = self.jobs.clone();
        tokio::spawn(async move {
            let (mut over, mut clear, mut keep) = (over, vec![], vec![]);
            for (f, links) in next {
                if over == 0 {
                    break;
                }
                let mut there = false;
                for l in links {
                    there = there || has(&l, &f.file).await;
                }
                if there {
                    over = over.saturating_sub(sealed_size(f.file.size));
                    clear.push(f);
                } else {
                    keep.push(f.file.id);
                }
            }
            jobs.run(move |n| {
                if let Err(e) = n.cleared(&clear, keep) {
                    tracing::warn!("no space could be made: {e}");
                }
            });
        });
        Ok(())
    }

    /// Links to devices that won't clear a file because this one has it: the sender never does, and of any two others
    /// only one may rely on the other. Otherwise both could clear the last two copies at the same time.
    fn keepers(&self, room: &Hash, by: &Hash) -> Vec<warble_net::Link> {
        let mut all = self.linked_in(room);
        all.retain(|d| self.known.get(d).is_some_and(|k| k.person == *by) || d.0 < self.me.device.0);
        all.sort_by_key(|d| self.known.get(d).is_none_or(|k| k.person != *by));
        all.iter().filter_map(|d| self.net.link(d)).collect()
    }

    fn cleared(&mut self, clear: &[Stored], keep: Vec<FileId>) -> Res {
        self.files.clearing = false;
        self.files.kept.extend(keep.into_iter().map(|id| (id, Instant::now())));
        for f in clear {
            // Someone may have opened or deleted it meanwhile.
            if self.store.file(&f.file.id)?.is_some_and(|s| s.here && s.used == f.used) {
                self.clear_file(&f.file.id)?;
            }
        }
        Ok(())
    }

    /// Takes a file off this disk. The chat still shows where it was, and it can be loaded again.
    pub fn clear_file(&mut self, id: &FileId) -> Res {
        self.store.set_file_here(id, false, self.now)?;
        let _ = std::fs::remove_file(place(&self.dir, id));
        if let Some(s) = self.store.file(id)? {
            self.dirty.chats.extend(self.places.iter().find(|(_, p)| p.room.n == s.room).map(|(i, _)| *i));
        }
        self.dirty.files = true;
        Ok(())
    }

    pub fn set_space(&mut self, most: Option<u64>, daily: u64, each: u64) -> Res {
        (self.files.most, self.files.daily, self.files.each, self.files.checked) = (most, daily, each, None);
        self.store.set("each", &each)?;
        self.store.set("space", &most)?;
        Ok(self.store.set("daily", &daily)?)
    }

    pub fn file_uses(&self) -> Res<Vec<FileUse>> {
        let rooms: HashMap<i64, Hash> = self.places.iter().map(|(id, p)| (p.room.n, *id)).collect();
        let own = self.account.own;
        let all = self.store.kept_files()?.into_iter().filter_map(|f| {
            let room = *rooms.get(&f.room)?;
            (room != own).then_some(FileUse { file: f.file, by: f.by, room, used: f.used })
        });
        Ok(all.collect())
    }
}

fn attach(dir: &Path, a: Attach) -> Res<FileRef> {
    let f = std::fs::File::open(&a.path)?;
    let size = f.metadata()?.len();
    let (f, size) = hidden::without(f, size)?;
    let done = seal_from(dir, BufReader::with_capacity(1 << 20, f), size, &a.name, a.kind, true)?;
    // Only Warble has this one, and from here on it is kept encrypted.
    if a.path.starts_with(dir.join(PASTED)) {
        let _ = std::fs::remove_file(&a.path);
        a.path.parent().into_iter().for_each(|p| _ = std::fs::remove_dir(p));
    }
    Ok(done)
}

enum Came {
    All,
    NotThere,
    /// Others get it there just now, and these have it already.
    Busy(Vec<Hash>),
    /// It can't be saved here.
    NotSaved(io::Error),
}

/// How much has to go so that a disk isn't all but full. A big disk may well be nine tenths full for years.
fn missing(all: u64, free: u64) -> u64 {
    FULL.min(all / 10).saturating_sub(free)
}

/// Whether another device has all of a file. It is asked for the last byte of it.
async fn has(l: &warble_net::Link, f: &FileRef) -> bool {
    let ask = async {
        let from = sealed_size(f.size).saturating_sub(1);
        let mut r = l.ask(&pack(&Wanted::File { id: f.id, from }), PRIORITY).await.ok()?;
        let mut b = [0; 2];
        r.recv.read_exact(&mut b).await.ok()?;
        Some(b[0] == 1)
    };
    tokio::time::timeout(Duration::from_secs(10), ask).await.ok().flatten() == Some(true)
}

/// Loads a file from another device, going on where an earlier try stopped.
async fn fetch(dir: &Path, l: &warble_net::Link, f: &FileRef, over: &AtomicBool, tell: impl Fn(u64)) -> Res<Came> {
    let size = sealed_size(f.size);
    let part = half(dir, &f.id);
    let had = tokio::fs::metadata(&part).await.map_or(0, |m| m.len());
    // All of it came before, but Warble was closed before it was in its place.
    if had == size {
        let came = check(&part, &place(dir, &f.id), f.id, over).await?;
        return came.ok_or_else(|| "what came before is not what it should be".into());
    }
    // Whole pieces only, so that what is there makes sense.
    let begun = (had.min(size - 1) / SEALED_PIECE as u64) * SEALED_PIECE as u64;
    let mut got = begun;
    let mut r = l.ask(&pack(&Wanted::File { id: f.id, from: got }), PRIORITY).await?;
    let mut there = [0];
    let slow = || Fail::from("nothing came for too long");
    let first = tokio::time::timeout(Duration::from_secs(20), r.recv.read_exact(&mut there)).await;
    first.map_err(|_| slow())?.map_err(io::Error::other)?;
    match there {
        [1] => {}
        [2] => {
            let mut b = vec![];
            let mut all = r.recv.take(4096);
            tokio::time::timeout(Duration::from_secs(20), all.read_to_end(&mut b)).await.map_err(|_| slow())??;
            return Ok(Came::Busy(unpack_open(&b)?));
        }
        _ => return Ok(Came::NotThere),
    }
    let open = async {
        let mut file = tokio::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&part).await?;
        file.set_len(got).await?;
        file.seek(SeekFrom::Start(got)).await?;
        Ok(file)
    };
    let mut file = match open.await {
        Ok(f) => f,
        Err(e) => return Ok(Came::NotSaved(e)),
    };
    let mut told = Instant::now();
    let mut b = vec![0; 64 * 1024];
    while got < size {
        let most = b.len().min((size - got) as usize);
        let n = tokio::time::timeout(Duration::from_secs(60), r.recv.read(&mut b[..most])).await;
        let n = n.map_err(|_| slow())?.map_err(io::Error::other)?;
        let Some(n) = n.filter(|n| *n > 0) else { break };
        if let Err(e) = file.write_all(&b[..n]).await {
            return Ok(Came::NotSaved(e));
        }
        got += n as u64;
        if told.elapsed() > Duration::from_millis(200) {
            told = Instant::now();
            tell(got);
        }
    }
    if let Err(e) = file.flush().await {
        return Ok(Came::NotSaved(e));
    }
    drop(file);
    if got < size {
        return Err("the other side stopped halfway".into());
    }
    // What was there before may have been broken. Otherwise they have something else under this name.
    Ok(match check(&part, &place(dir, &f.id), f.id, over).await? {
        Some(came) => came,
        None if begun > 0 => return Err("the file is not what it should be".into()),
        None => Came::NotThere,
    })
}

/// Puts a file that came as a whole in its place. If it isn't what it should be, it is deleted, and there is nothing.
async fn check(part: &Path, to: &Path, id: FileId, over: &AtomicBool) -> Res<Option<Came>> {
    if over.swap(true, Ordering::SeqCst) {
        return Err("it was stopped".into());
    }
    let (part, to) = (part.to_owned(), to.to_owned());
    tokio::task::spawn_blocking(move || {
        let mut h = blake3::Hasher::new();
        io::copy(&mut std::fs::File::open(&part)?, &mut h)?;
        if *h.finalize().as_bytes() != id {
            std::fs::remove_file(&part)?;
            return Ok(None);
        }
        Ok(Some(put(&part, &to).map_or_else(Came::NotSaved, |()| Came::All)))
    })
    .await
    .map_err(|e| Fail::Said(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn a_big_disk_with_room_left_is_not_full() {
        let gb = 1 << 30;
        assert_eq!(missing(2000 * gb, 150 * gb), 0);
        assert_eq!(missing(2000 * gb, gb), 0);
        assert_eq!(missing(2000 * gb, gb / 4), gb / 4 * 3);
        assert_eq!(missing(5 * gb, gb), 0);
        assert_eq!(missing(5 * gb, 0), gb / 2);
    }

    #[test]
    fn many_at_once_stay_in_order() {
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let slow = |n: u64| {
            most.fetch_max(now.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50 + n % 3 * 10));
            now.fetch_sub(1, Ordering::Relaxed);
            if n == 50 { Err("no".into()) } else { Ok(n) }
        };
        let out = each((0..48).collect(), slow).ok().unwrap();
        assert!(out.into_iter().eq(0..48));
        assert!((2..=6).contains(&most.load(Ordering::Relaxed)), "{most:?} at once");
        assert!(each(vec![], slow).is_ok_and(|l| l.is_empty()));
        let begun = AtomicUsize::new(0);
        let r = each((50..1000).collect(), |n| {
            begun.fetch_add(1, Ordering::Relaxed);
            slow(n)
        });
        assert!(r.is_err() && begun.into_inner() < 50, "the rest isn't even begun");
    }

    #[test]
    fn copies_that_were_left_behind_go_at_the_next_start() {
        let dir = std::env::temp_dir().join(format!("warble-copies-{:x}", u64::from_le_bytes(warble_crypto::random())));
        std::fs::create_dir_all(folder(&dir)).unwrap();
        for f in ["backup-0a.tmp", "backup-0a.tmp-wal", "restore-0b.tmp", "warble.db", "backup-of-mine.db"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        clear_halves(&dir);
        crate::hold::sweep(&dir);
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["backup-of-mine.db", "files", "warble.db"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_stay_in_their_folder() {
        for (from, to) in [
            ("notes.txt", "notes.txt"),
            ("../../.bashrc", ".bashrc"),
            ("C:\\Windows\\x.dll", "x.dll"),
            ("..", "file"),
            ("", "file"),
            ("a:b?.txt", "a_b_.txt"),
            ("nul.txt", "_nul.txt"),
            ("COM1", "_COM1"),
            ("COM¹.txt", "_COM¹.txt"),
            ("lpt³", "_lpt³"),
            ("con .txt", "_con .txt"),
            ("CONIN$", "_CONIN$"),
            ("com.txt", "com.txt"),
            ("com12.txt", "com12.txt"),
            ("company.txt", "company.txt"),
            ("photo\u{202e}gpj.exe", "photogpj.exe"),
            ("end. . ", "end"),
        ] {
            assert_eq!(plain_name(from), to);
        }
        assert_eq!(plain_name(&format!("{}.png", "é".repeat(500))).chars().count(), 119);
        assert_eq!(plain_name(&format!("{}.png", "e".repeat(500))).len(), 124);
        // None of it is cut in half, and there is room for a number.
        for part in ["漢", "👩‍👩‍👧"] {
            let name = plain_name(&format!("{}.png", part.repeat(120)));
            assert!(name.len() <= 239 && name.len() > 200, "{}", name.len());
            assert!(name.strip_suffix(".png").unwrap().replace(part, "").is_empty(), "{name}");
        }
        // A cut may leave a space at the end, which Windows doesn't keep.
        assert_eq!(plain_name(&format!("{} {}", "e".repeat(119), "e".repeat(50))), "e".repeat(119));
    }

    #[test]
    fn names_from_anywhere_can_be_saved() {
        let dir = std::env::temp_dir().join(format!("warble-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["写", "ไ", "म", "📷", "é", "a"].map(|n| format!("{}.jpeg", n.repeat(200))) {
            let name = plain_name(&name);
            assert!(name.ends_with(".jpeg"), "{name}");
            for _ in 0..2 {
                let (_, path) = create_new(&dir.join(&name)).unwrap_or_else(|e| panic!("{name}: {e}"));
                assert!(path.exists());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_from_a_mac_are_put_together() {
        assert_eq!(plain_name("\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}.txt"), "한글.txt");
        assert_eq!(plain_name("Mu\u{308}ller カ\u{3099}.pdf"), "Müller ガ.pdf");
    }

    #[test]
    fn files_come_back_and_never_replace() {
        let dir = std::env::temp_dir().join(format!("warble-files-{}", std::process::id()));
        std::fs::create_dir_all(folder(&dir)).unwrap();
        let f = seal_bytes(&dir, b"hello", "a.txt").unwrap();
        assert_eq!(open_file(&dir, &f).unwrap(), b"hello");
        assert_ne!(std::fs::read(place(&dir, &f.id)).unwrap(), b"hello");
        let to = dir.join("a.txt");
        assert_eq!(open_file_to(&dir, &f, &to).unwrap(), to);
        assert_eq!(open_file_to(&dir, &f, &to).unwrap(), dir.join("a (2).txt"));
        let long = dir.join(plain_name(&format!("{}.txt", "漢".repeat(200))));
        for _ in 0..2 {
            open_file_to(&dir, &f, &long).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
