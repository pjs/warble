// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures from other people, opened by the locked-down helper and kept while they are of use.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use warble_core::Reader;
use warble_media::{Fail, Image, Opener, Source, What};
use warble_sync::log::{FileKind, FileRef};
use warble_ui::Picture;
use warble_ui::window::Waker;

use super::Wake;
use super::ids::hex;
use crate::model::Shut;

/// How large a picture is needed.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Size {
    /// A face, an icon or an emoji.
    Small,
    /// In the chat.
    Chat,
    /// By itself, over everything else.
    Full,
}

impl Size {
    /// How many pixels are enough, where one point is `fine` pixels wide. `shape` is the size of the picture itself, as
    /// far as it is known.
    fn fit(self, fine: f32, shape: Option<(u32, u32)>) -> (u32, u32) {
        let side = |points: f32, most: f32| (points * fine).ceil().clamp(1.0, most) as u32;
        match (self, shape) {
            (Self::Small, _) => (256, 256),
            (Self::Chat, Some((w, h))) => {
                let (w, h) = (w.max(1) as f32, h.max(1) as f32);
                let (wide, ratio) = crate::view::chat::shown((w as u32, h as u32));
                // It fills its place, and what doesn't fit in there is cut off.
                let by = (wide / w).max(wide / ratio / h);
                (side((w * by).max(CHAT.0), 1000.0), side((h * by).max(CHAT.1), 1000.0))
            }
            (Self::Chat, None) => (1000, 1000),
            (Self::Full, _) => (side(FULL.0, 3840.0), side(FULL.1, 3840.0)),
        }
    }
}

/// The largest place for a picture in the chat.
const CHAT: (f32, f32) = (432.0, 324.0);
/// The largest place for a picture by itself. A high one is as high as the window.
const FULL: (f32, f32) = (1080.0, 1400.0);

/// What a picture is known by.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Key(pub String, pub Size);

enum Slot {
    /// It is being opened.
    Asked {
        used: u64,
        /// Nobody waits for it any more.
        off: Arc<AtomicBool>,
        /// Its file came meanwhile, which may have been too late for this time.
        again: bool,
    },
    There {
        of: Picture,
        first: Picture,
        bytes: usize,
        used: u64,
    },
    /// It can't be opened, and is not tried again by itself.
    Bad(Shut),
}

type Job = Box<dyn FnOnce(&Opener) + Send>;

/// The pictures from chats take no more memory than this, unless they are all close to what is on the screen.
const MOST: usize = 64 << 20;
/// Once nobody scrolls around any more, they take no more than this.
const IDLE: usize = 32 << 20;

pub struct Pictures {
    all: HashMap<Key, Slot>,
    /// Goes up each time it is looked at anew what is close to the screen.
    turn: u64,
    /// The turn a minute ago.
    old: u64,
    /// How many pixels wide one point is.
    fine: f32,
    /// Some were let go since this was last asked.
    gone: bool,
    jobs: mpsc::Sender<Job>,
    wake: Waker<Wake>,
    dir: PathBuf,
    pub opener: Opener,
    /// Warble crashed twice while it started, so it leaves pictures alone.
    pub off: bool,
}

/// A file of a message, read bit by bit.
pub struct Sealed(pub Reader);

impl Source for Sealed {
    fn size(&self) -> u64 {
        self.0.size()
    }
    fn read_at(&self, at: u64, to: &mut [u8]) -> std::io::Result<usize> {
        self.0.read_at(at, to)
    }
}

/// A file on this computer.
pub struct Plain(Mutex<std::fs::File>, u64);

impl Plain {
    pub fn open(p: &Path) -> std::io::Result<Self> {
        let f = std::fs::File::open(p)?;
        let n = f.metadata()?.len();
        Ok(Self(Mutex::new(f), n))
    }
}

impl Source for Plain {
    fn size(&self) -> u64 {
        self.1
    }
    fn read_at(&self, at: u64, to: &mut [u8]) -> std::io::Result<usize> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f.seek(SeekFrom::Start(at))?;
        f.read(to)
    }
}

/// Turns what the helper gave back into something the window can show.
pub fn shown(mut l: Vec<Image>) -> Option<Picture> {
    let one = |i: Image| Picture::pixels(i.width, i.height, i.rgba);
    if l.len() == 1 {
        return l.pop().map(one);
    }
    let l: Vec<(Picture, u32)> = l.into_iter().map(|i| (i.ms.max(10), i)).map(|(ms, i)| (one(i), ms)).collect();
    (!l.is_empty()).then(|| Picture::Moving(Arc::new(l)))
}

fn weight(p: &Picture) -> usize {
    match p {
        Picture::Pixels { data, .. } => data.len(),
        Picture::Moving(l) => l.iter().map(|(p, _)| weight(p)).sum(),
        Picture::Svg(_) => 0,
    }
}

/// What tells a picture from all others.
pub fn number(p: &Picture) -> Option<u64> {
    match p {
        Picture::Pixels { id, .. } => Some(*id),
        Picture::Moving(l) => number(&l.first()?.0),
        Picture::Svg(_) => None,
    }
}

/// Whether anyone but this place here still has the picture.
fn is_held(of: &Picture, first: &Picture) -> bool {
    let also = |p: &Picture| match p {
        Picture::Pixels { data, .. } => Arc::strong_count(data) > 2,
        _ => false,
    };
    match of {
        Picture::Moving(l) => Arc::strong_count(l) > 1 || also(first),
        p => also(p),
    }
}

/// Which of these pictures go, if they take more than `most`. Each comes with its last turn and how large it is. Those
/// of the turn `until` and later ones stay.
fn too_much<K: Eq + std::hash::Hash>(mut all: Vec<(u64, usize, K)>, most: usize, until: u64) -> HashSet<K> {
    let mut sum: usize = all.iter().map(|(_, b, _)| b).sum();
    let mut gone = HashSet::new();
    if sum <= most {
        return gone;
    }
    all.sort_by_key(|(u, ..)| *u);
    for (used, b, k) in all {
        if sum <= most / 2 || used >= until {
            break;
        }
        sum -= b;
        gone.insert(k);
    }
    gone
}

/// Calls off what is still waiting to be opened and wasn't asked for in this turn. Faces and emoji aren't asked for each
/// time.
fn call_off(all: &mut HashMap<Key, Slot>, now: u64) {
    all.retain(|k, s| match s {
        Slot::Asked { used, off, .. } if k.1 != Size::Small && *used < now => {
            off.store(true, Ordering::Relaxed);
            false
        }
        _ => true,
    });
}

/// Lets go of all that was opened for a less sharp screen, and calls off what is on its way for one. What can't be opened
/// stays that way, and faces and emoji are always large enough.
fn too_soft(all: &mut HashMap<Key, Slot>) {
    all.retain(|k, s| match s {
        _ if k.1 == Size::Small => true,
        Slot::There { .. } => false,
        Slot::Asked { off, .. } => {
            off.store(true, Ordering::Relaxed);
            false
        }
        Slot::Bad(_) => true,
    });
}

impl Pictures {
    pub fn new(dir: PathBuf, opener: Opener, wake: Waker<Wake>) -> Self {
        let (jobs, todo) = mpsc::channel::<Job>();
        let todo = Arc::new(Mutex::new(todo));
        for _ in 0..2 {
            let (todo, opener) = (todo.clone(), opener.clone());
            let _ = std::thread::Builder::new().name("pictures".into()).spawn(move || {
                loop {
                    let next = todo.lock().map(|t| t.recv());
                    let Ok(Ok(job)) = next else { return };
                    job(&opener);
                }
            });
        }
        Self { all: HashMap::new(), turn: 0, old: 0, fine: 1.0, gone: false, jobs, wake, dir, opener, off: false }
    }

    /// Does something with the helper on a thread that may wait for it.
    pub fn run(&self, job: impl FnOnce(&Opener) + Send + 'static) {
        let _ = self.jobs.send(Box::new(job));
    }

    fn find(&mut self, k: &Key, still: bool) -> Option<Option<Picture>> {
        let now = self.turn;
        match self.all.get_mut(k)? {
            Slot::There { of, first, used, .. } => {
                *used = now;
                Some(Some(if still { first.clone() } else { of.clone() }))
            }
            Slot::Asked { used, .. } => {
                *used = now;
                Some(None)
            }
            Slot::Bad(_) => Some(None),
        }
    }

    fn ask(
        &mut self,
        k: Key,
        fit: (u32, u32),
        huge: bool,
        open: impl FnOnce() -> Option<Box<dyn Source>> + Send + 'static,
    ) {
        if self.off {
            return;
        }
        let off = Arc::new(AtomicBool::new(false));
        self.all.insert(k.clone(), Slot::Asked { used: self.turn, off: off.clone(), again: false });
        let (wake, fine) = (self.wake.clone(), self.fine);
        self.run(move |o| {
            if off.load(Ordering::Relaxed) {
                return;
            }
            let r = match open() {
                Some(s) => o.look(&*s, fit, huge).map_err(Some),
                None => Err(None),
            };
            wake.wake(Wake::Picture(k, r, fine));
        });
    }

    fn open(&mut self, k: Key, f: &FileRef, huge: bool) {
        let shape = match f.kind {
            FileKind::Picture { w, h } => Some((w, h)),
            _ => None,
        };
        let (fit, dir, f) = (k.1.fit(self.fine, shape), self.dir.clone(), f.clone());
        self.ask(k, fit, huge, move || Some(Box::new(Sealed(Reader::open(&dir, &f).ok()?)) as Box<dyn Source>));
    }

    /// The picture in a file that is here. It comes later if it hasn't been opened yet.
    pub fn file(&mut self, f: &FileRef, size: Size, still: bool) -> Option<Picture> {
        let k = Key(hex(&f.id).to_string(), size);
        if let Some(p) = self.find(&k, still) {
            return p;
        }
        self.open(k, f, false);
        None
    }

    /// The same, for a picture so large that someone had to ask for it, or one that didn't open the first time.
    pub fn again(&mut self, f: &FileRef, size: Size) {
        self.open(Key(hex(&f.id).to_string(), size), f, true);
    }

    /// The picture in a file if it is open already.
    pub fn open_file(&self, f: &FileRef, still: bool) -> Option<Picture> {
        self.peek(&Key(hex(&f.id).to_string(), Size::Chat), still)
    }

    fn peek(&self, k: &Key, still: bool) -> Option<Picture> {
        match self.all.get(k)? {
            Slot::There { of, first, .. } => Some(if still { first.clone() } else { of.clone() }),
            _ => None,
        }
    }

    fn is_bad(&self, k: &Key) -> bool {
        matches!(self.all.get(k), Some(Slot::Bad(_)))
    }

    /// Why a picture that is here doesn't show.
    pub fn shut(&self, f: &FileRef, size: Size) -> Option<Shut> {
        match self.all.get(&Key(hex(&f.id).to_string(), size))? {
            Slot::Bad(why) => Some(*why),
            _ => None,
        }
    }

    /// A small picture that came inside a message. One that isn't close to the screen shows only if it is open already.
    /// Also says whether there is one at all, as far as anyone knows.
    pub fn bytes(&mut self, b: &[u8], near: bool) -> (Option<Picture>, bool) {
        if b.is_empty() {
            return (None, false);
        }
        let k = Key(warble_crypto::Hash::of("picture", &[b]).hex(), Size::Chat);
        if !near {
            return (self.peek(&k, true), !self.is_bad(&k));
        }
        if let Some(p) = self.find(&k, true) {
            return (p, !self.is_bad(&k));
        }
        let b = b.to_vec();
        self.ask(k, Size::Chat.fit(self.fine, None), false, move || Some(Box::new(b) as Box<dyn Source>));
        (None, true)
    }

    /// A file has come. What didn't open before may do so now.
    pub fn came(&mut self, id: &[u8; 32]) {
        for size in [Size::Small, Size::Chat, Size::Full] {
            let k = Key(hex(id).to_string(), size);
            match self.all.get_mut(&k) {
                Some(Slot::Asked { again, .. }) => *again = true,
                Some(Slot::Bad(_)) => drop(self.all.remove(&k)),
                _ => {}
            }
        }
    }

    /// The helper is done with one, or its file isn't here. `fine` is how wide a point was when it was asked. Says whether
    /// there is something new to show.
    pub fn done(&mut self, k: Key, r: Result<Vec<Image>, Option<Fail>>, fine: f32) -> bool {
        // It was asked for before the window moved to a sharper screen, and has been asked for anew since.
        if k.1 != Size::Small && fine < self.fine {
            return false;
        }
        let used = match self.all.get(&k) {
            Some(Slot::Asked { used, .. }) => *used,
            // It went out of sight while it was being opened.
            _ => 0,
        };
        let slot = match r.map(shown) {
            Ok(Some(of)) => {
                let first = match &of {
                    Picture::Moving(l) => l[0].0.clone(),
                    p => p.clone(),
                };
                Slot::There { bytes: weight(&of), of, first, used }
            }
            Ok(None) => Slot::Bad(Shut::Broken),
            // It is asked for anew once the file is here.
            Err(None) => return matches!(self.all.remove(&k), Some(Slot::Asked { again: true, .. })),
            Err(Some(e)) => {
                log::debug!("a picture doesn't open: {e:?}, {:?}", k.1);
                Slot::Bad(if e == Fail::Huge { Shut::Huge } else { Shut::Broken })
            }
        };
        self.all.insert(k, slot);
        self.fit(MOST, self.turn);
        true
    }

    /// From here on it is asked anew for everything that is close to the screen.
    pub fn begin(&mut self) {
        self.turn += 1;
    }

    /// Everything close to the screen has been asked for. What is still waiting to be opened and isn't among that
    /// doesn't have to be opened any more.
    pub fn end(&mut self) {
        call_off(&mut self.all, self.turn);
    }

    /// One point is so many pixels wide now. Says whether pictures have to be opened anew for that. Those that are open
    /// stay on the screen until then.
    pub fn sharpen(&mut self, fine: f32) -> bool {
        // Fewer pixels than there are never look worse.
        if fine <= self.fine * 1.01 {
            return false;
        }
        self.fine = fine;
        too_soft(&mut self.all);
        true
    }

    /// Once a minute: lets go of most of what isn't shown any more.
    pub fn sweep(&mut self) {
        let shown = std::mem::replace(&mut self.old, self.turn);
        self.all.retain(|k, s| match s {
            Slot::There { of, first, .. } if k.1 == Size::Small => is_held(of, first),
            // Whoever looks at a picture by itself rarely comes back to it.
            Slot::There { used, .. } if k.1 == Size::Full => *used == self.turn,
            _ => true,
        });
        self.fit(IDLE, shown.max(1));
    }

    /// Lets go of what hasn't been close to the screen for the longest time, if there is too much. What was there in
    /// this turn or after it stays, and so do faces and emoji, which are small and held by whoever shows them.
    fn fit(&mut self, most: usize, until: u64) {
        let all = self.all.iter().filter_map(|(k, s)| match s {
            Slot::There { bytes, used, .. } if k.1 != Size::Small => Some((*used, *bytes, k.clone())),
            _ => None,
        });
        let gone = too_much(all.collect(), most, until);
        self.gone |= !gone.is_empty();
        self.all.retain(|k, _| !gone.contains(k));
    }

    /// Whether pictures were let go since this was last asked.
    pub fn let_go(&mut self) -> bool {
        std::mem::take(&mut self.gone)
    }

    /// The pictures that are open.
    pub fn open_ones(&self) -> HashSet<u64> {
        let all = self.all.values().filter_map(|s| match s {
            Slot::There { first, .. } => number(first),
            _ => None,
        });
        all.collect()
    }

    /// Looks at a file on this computer that someone wants to send. Gives nothing when the helper doesn't run.
    pub fn probe(o: &Opener, p: &Path) -> Option<What> {
        let Ok(s) = Plain::open(p) else { return Some(What::default()) };
        let r = o.ask(&s).or_else(|e| {
            if e != Fail::Gone {
                return Err(e);
            }
            // It may have been stopped while the computer was busy, and what goes out as a plain file stays one.
            std::thread::sleep(std::time::Duration::from_secs(1));
            o.ask(&s)
        });
        match r {
            Err(Fail::Gone) => None,
            r => Some(r.unwrap_or_default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_that_nobody_sees_go() {
        let all = || (0..10).map(|n| (n, 10, n)).collect::<Vec<_>>();
        let gone = |most, until| {
            let mut l: Vec<u64> = too_much(all(), most, until).into_iter().collect();
            l.sort_unstable();
            l
        };
        assert!(gone(100, u64::MAX).is_empty());
        assert_eq!(gone(90, u64::MAX), [0, 1, 2, 3, 4, 5]);
        // What was on the screen a moment ago stays, also if that is a lot.
        assert_eq!(gone(20, 4), [0, 1, 2, 3]);
    }

    #[test]
    fn pictures_open_as_large_as_they_show() {
        let chat = |fine, w, h| Size::Chat.fit(fine, Some((w, h)));
        assert_eq!(chat(1.0, 4000, 3000), (432, 324));
        assert_eq!(chat(2.0, 4000, 3000), (864, 648));
        // A very high one fills its place from side to side, and its ends are cut off.
        let (w, h) = chat(1.0, 300, 3000);
        assert!(w >= 48 && h >= 480, "{w} {h}");
        // Nothing gets larger than it ever was before.
        assert_eq!(chat(4.0, 4000, 3000), (1000, 1000));
        assert_eq!(Size::Chat.fit(1.0, None), (1000, 1000));
        assert_eq!(Size::Full.fit(1.5, None), (1620, 2100));
        assert_eq!(Size::Small.fit(3.0, Some((9, 9))), (256, 256));
    }

    #[test]
    fn what_went_out_of_sight_is_not_opened() {
        let mut all = HashMap::new();
        let mut ask = |name: &str, size, used| {
            let off = Arc::new(AtomicBool::new(false));
            all.insert(Key(name.into(), size), Slot::Asked { used, off: off.clone(), again: false });
            off
        };
        let l = [ask("gone", Size::Chat, 1), ask("near", Size::Chat, 2), ask("face", Size::Small, 1)];
        call_off(&mut all, 2);
        assert_eq!(l.map(|off| off.load(Ordering::Relaxed)), [true, false, false]);
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn a_sharper_screen_asks_anew_for_everything() {
        let mut all = HashMap::new();
        let mut ask = |name: &str, size| {
            let off = Arc::new(AtomicBool::new(false));
            all.insert(Key(name.into(), size), Slot::Asked { used: 1, off: off.clone(), again: false });
            off
        };
        let l = [ask("chat", Size::Chat), ask("full", Size::Full), ask("face", Size::Small)];
        let p = Picture::pixels(1, 1, vec![0; 4]);
        for size in [Size::Chat, Size::Small] {
            let there = Slot::There { of: p.clone(), first: p.clone(), bytes: 4, used: 1 };
            all.insert(Key("there".into(), size), there);
        }
        all.insert(Key("bad".into(), Size::Chat), Slot::Bad(Shut::Broken));
        too_soft(&mut all);
        assert_eq!(l.map(|off| off.load(Ordering::Relaxed)), [true, true, false]);
        let mut left: Vec<_> = all.keys().map(|k| (k.0.as_str(), k.1)).collect();
        left.sort_unstable();
        assert_eq!(left, [("bad", Size::Chat), ("face", Size::Small), ("there", Size::Small)]);
    }
}
