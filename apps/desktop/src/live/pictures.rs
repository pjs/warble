// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures from other people, opened by the locked-down helper and kept while they are of use.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use warble_core::Reader;
use warble_media::{Fail, Image, Opener, Source, What};
use warble_sync::log::FileRef;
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
    fn fit(self) -> (u32, u32) {
        match self {
            Self::Small => (256, 256),
            Self::Chat => (1000, 1000),
            Self::Full => (3840, 2160),
        }
    }
}

/// What a picture is known by.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Key(pub String, pub Size);

enum Slot {
    /// It is being opened.
    Asked,
    /// Its file came while it was being opened, which may have been too early.
    Again,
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

/// The decoded pictures take no more memory than this, unless they are all on the screen.
const MOST: usize = 256 << 20;
/// Those that haven't been on the screen for a minute take no more than this.
const IDLE: usize = 64 << 20;

pub struct Pictures {
    all: HashMap<Key, Slot>,
    turn: u64,
    /// The turn a minute ago.
    old: u64,
    /// When the window was last drawn after a few seconds, the turn before that, and the one before the time before.
    drawn: (Instant, u64, u64),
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

/// Which of these pictures go, if they take more than `most`. Each comes with its last turn and how large it is.
fn too_much<K: Eq + std::hash::Hash>(mut all: Vec<(u64, usize, K)>, most: usize, until: u64) -> HashSet<K> {
    let mut sum: usize = all.iter().map(|(_, b, _)| b).sum();
    let mut gone = HashSet::new();
    if sum <= most {
        return gone;
    }
    all.sort_by_key(|(u, ..)| *u);
    for (used, b, k) in all {
        if sum <= most / 2 || used > until {
            break;
        }
        sum -= b;
        gone.insert(k);
    }
    gone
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
        Self {
            all: HashMap::new(),
            turn: 0,
            old: 0,
            drawn: (Instant::now(), 0, 0),
            jobs,
            wake,
            dir,
            opener,
            off: false,
        }
    }

    /// Does something with the helper on a thread that may wait for it.
    pub fn run(&self, job: impl FnOnce(&Opener) + Send + 'static) {
        let _ = self.jobs.send(Box::new(job));
    }

    fn find(&mut self, k: &Key, still: bool) -> Option<Option<Picture>> {
        if self.drawn.0.elapsed() > Duration::from_secs(5) {
            self.drawn = (Instant::now(), self.turn, self.drawn.1);
        }
        self.turn += 1;
        match self.all.get_mut(k)? {
            Slot::There { of, first, used, .. } => {
                *used = self.turn;
                Some(Some(if still { first.clone() } else { of.clone() }))
            }
            Slot::Asked | Slot::Again | Slot::Bad(_) => Some(None),
        }
    }

    fn ask(&mut self, k: Key, huge: bool, open: impl FnOnce() -> Option<Box<dyn Source>> + Send + 'static) {
        if self.off {
            return;
        }
        self.all.insert(k.clone(), Slot::Asked);
        let wake = self.wake.clone();
        self.run(move |o| {
            let r = match open() {
                Some(s) => o.look(&*s, k.1.fit(), huge).map_err(Some),
                None => Err(None),
            };
            wake.wake(Wake::Picture(k, r));
        });
    }

    /// The picture in a file that is here. It comes later if it hasn't been opened yet.
    pub fn file(&mut self, f: &FileRef, size: Size, still: bool) -> Option<Picture> {
        let k = Key(hex(&f.id).to_string(), size);
        if let Some(p) = self.find(&k, still) {
            return p;
        }
        let (dir, f) = (self.dir.clone(), f.clone());
        self.ask(k, false, move || Some(Box::new(Sealed(Reader::open(&dir, &f).ok()?)) as Box<dyn Source>));
        None
    }

    /// The same, for a picture so large that someone had to ask for it, or one that didn't open the first time.
    pub fn again(&mut self, f: &FileRef, size: Size) {
        let k = Key(hex(&f.id).to_string(), size);
        let (dir, f) = (self.dir.clone(), f.clone());
        self.ask(k, true, move || Some(Box::new(Sealed(Reader::open(&dir, &f).ok()?)) as Box<dyn Source>));
    }

    /// Why a picture that is here doesn't show.
    pub fn shut(&self, f: &FileRef, size: Size) -> Option<Shut> {
        match self.all.get(&Key(hex(&f.id).to_string(), size))? {
            Slot::Bad(why) => Some(*why),
            _ => None,
        }
    }

    /// A small picture that came inside a message.
    pub fn bytes(&mut self, b: &[u8]) -> Option<Picture> {
        if b.is_empty() {
            return None;
        }
        let k = Key(warble_crypto::Hash::of("picture", &[b]).hex(), Size::Chat);
        if let Some(p) = self.find(&k, true) {
            return p;
        }
        let b = b.to_vec();
        self.ask(k, false, move || Some(Box::new(b) as Box<dyn Source>));
        None
    }

    /// A file has come. What didn't open before may do so now.
    pub fn came(&mut self, id: &[u8; 32]) {
        for size in [Size::Small, Size::Chat, Size::Full] {
            let k = Key(hex(id).to_string(), size);
            match self.all.get_mut(&k) {
                Some(s @ Slot::Asked) => *s = Slot::Again,
                Some(Slot::Bad(_)) => drop(self.all.remove(&k)),
                _ => {}
            }
        }
    }

    /// The helper is done with one, or its file isn't here. Says whether there is something new to show.
    pub fn done(&mut self, k: Key, r: Result<Vec<Image>, Option<Fail>>) -> bool {
        self.turn += 1;
        let slot = match r.map(shown) {
            Ok(Some(of)) => {
                let first = match &of {
                    Picture::Moving(l) => l[0].0.clone(),
                    p => p.clone(),
                };
                Slot::There { bytes: weight(&of), of, first, used: self.turn }
            }
            Ok(None) => Slot::Bad(Shut::Broken),
            // It is asked for anew once the file is here.
            Err(None) => return matches!(self.all.remove(&k), Some(Slot::Again)),
            Err(Some(e)) => {
                log::debug!("a picture doesn't open: {e:?}, {:?}", k.1);
                Slot::Bad(if e == Fail::Huge { Shut::Huge } else { Shut::Broken })
            }
        };
        self.all.insert(k, slot);
        // Never what is on the screen, or it would be opened again and again.
        self.fit(MOST, self.drawn.2);
        true
    }

    /// Once a minute: lets go of most of what isn't shown any more.
    pub fn sweep(&mut self) {
        let shown = std::mem::replace(&mut self.old, self.turn);
        self.fit(IDLE, shown);
    }

    /// Lets go of what hasn't been shown for the longest time, if there is too much. What was shown after a turn stays.
    fn fit(&mut self, most: usize, until: u64) {
        let all = self.all.iter().filter_map(|(k, s)| match s {
            Slot::There { bytes, used, .. } => Some((*used, *bytes, k.clone())),
            _ => None,
        });
        let gone = too_much(all.collect(), most, until);
        self.all.retain(|k, _| !gone.contains(k));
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
        assert_eq!(gone(20, 3), [0, 1, 2, 3]);
    }
}
