// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Encodes what is captured, at up to three sizes, each only while someone watches it.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fast_image_resize::Resizer;
use warble_voice::{Kind, Sender as Voice, Sort, UNIT};

use crate::code::{Encode, H264, Made, Plan, Plays, best, broke, encoder, has_card, rate};
use crate::picture::{Slot, Took, fit};
use crate::{Picture, Res, Shot, say};

/// How a stream looks to those who watch it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Quality {
    /// Fits each connection.
    #[default]
    Auto,
    /// For fast games.
    Smooth,
    /// For text and code.
    Sharp,
    /// Everything the screen shows.
    Source,
}

/// One encoded picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packet {
    /// The size, from 0 for the largest to 2 for the smallest.
    pub level: u8,
    pub seq: u32,
    /// It needs none of those before it.
    pub key: bool,
    pub codec: u8,
    pub size: (u16, u16),
    /// When it was captured, in milliseconds since the stream began.
    pub at: u32,
    pub data: Vec<u8>,
}

/// What those who watch one size need.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Asked {
    /// Someone watches it.
    pub on: bool,
    /// Someone needs a picture that stands by itself.
    pub key: bool,
    /// What all of them can play apart from H.264.
    pub plays: Plays,
    /// By how much it has to stay below its usual rate, in percent, because the lines can't take more.
    pub less: u8,
}

/// The way to those who watch.
pub trait Line: Send + Sync {
    /// Who watches which size.
    fn watched(&self) -> [Asked; 3];
    fn send(&self, p: Packet);
}

/// The newest picture of a stream, for the windows that show it.
#[derive(Default)]
pub struct Look {
    serial: AtomicU64,
    now: Mutex<Option<Shown>>,
    /// Someone here looks at it.
    pub wanted: AtomicBool,
}

/// A picture that several windows can show at once.
#[derive(Clone, Debug)]
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub planes: Arc<[Vec<u8>; 3]>,
    pub strides: [u32; 3],
}

impl Look {
    /// Changes with every picture.
    pub fn serial(&self) -> u64 {
        self.serial.load(Relaxed)
    }

    pub fn picture(&self) -> Option<Shown> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn put(&self, p: Picture) {
        let p = Shown { width: p.width, height: p.height, planes: Arc::new(p.planes), strides: p.strides };
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) = Some(p);
        self.serial.fetch_add(1, Relaxed);
    }
}

/// What becomes of a share.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// The sizes there are, the largest first: width, height, pictures in a second, and kilobits in a second.
    Sizes(Vec<(u32, u32, u32, u32)>),
    /// The window was minimized, or it is back. While it is minimized, the last picture stays.
    Small(bool),
    /// What was picked in the desktop's own list is a window.
    Window,
    /// The window was closed, or it can't be captured any more.
    Ended(String),
}

/// The three plans for a picture of this size.
pub fn plans(q: Quality, game: bool, from: (u32, u32), fast: bool) -> Vec<Plan> {
    let (most, fps, bits) = match q {
        Quality::Smooth if fast => ((1920, 1080), 120, 0.055),
        Quality::Source if fast && lines(from) <= 1440 => ((3840, 2160), 120, 0.055),
        Quality::Auto if game => ((1920, 1080), 60, 0.070),
        Quality::Auto => ((2560, 1440), 30, 0.060),
        Quality::Smooth => ((1920, 1080), 60, 0.080),
        Quality::Sharp => ((3840, 2160), 20, 0.110),
        Quality::Source => ((3840, 2160), 60, 0.080),
    };
    let text = matches!(q, Quality::Sharp) || matches!(q, Quality::Auto) && !game;
    let one = |most: (u32, u32), fps: u32, bits: f64| {
        let size = fit(from, most);
        let kbps = f64::from(size.0 * size.1) * f64::from(fps) * bits / 1000.0;
        Plan { size, fps, kbps: (kbps as u32).clamp(400, 30_000), text }
    };
    let mut all = vec![one(most, fps, bits)];
    for (most, fps) in [((1280, 720), fps.min(60)), ((854, 480), fps.min(30))] {
        // A size that is hardly smaller than the one before it helps nobody.
        if lines(fit(from, most)) * 10 <= lines(all[all.len() - 1].size) * 8 {
            all.push(one(most, fps, 0.055));
        }
    }
    all
}

/// The number that a size goes by, such as 1080.
pub fn lines(size: (u32, u32)) -> u32 {
    let (long, short) = (size.0.max(size.1), size.0.min(size.1));
    // A film or a very wide screen is called by the size it was made to fit. A window has any size at all.
    let full = long * 9 / 16;
    if short < full && [360, 480, 540, 720, 1080, 1440, 2160].contains(&full) { full } else { short }
}

struct Set {
    quality: Quality,
    sound: bool,
}

/// Whether what is captured goes out.
#[derive(Clone, Copy, PartialEq)]
enum Hold {
    No,
    Yes,
    /// It was held until just now. For a moment, what comes in may still show what was to stay hidden.
    Was(Instant),
}

const AFTER: Duration = Duration::from_secs(1);

impl Hold {
    fn is_held(self) -> bool {
        match self {
            Self::No => false,
            Self::Yes => true,
            Self::Was(t) => t.elapsed() < AFTER,
        }
    }
}

/// Keeps something that nobody else may see out of every stream. It is there before a stream begins, so that not even the
/// first picture of one shows it.
#[derive(Clone)]
pub struct Curtain(Arc<Mutex<Hold>>);

impl Default for Curtain {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Hold::No)))
    }
}

impl Curtain {
    /// Keeps every stream at its last picture for as long as something secret is on the screen. To be called before that is
    /// drawn, and again after it is gone.
    pub fn hold(&self, yes: bool) {
        let mut h = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match (yes, *h) {
            (true, _) => *h = Hold::Yes,
            (false, Hold::Yes) => *h = Hold::Was(Instant::now()),
            _ => {}
        }
    }

    /// The only place that says whether something is to stay hidden.
    fn now(&self) -> Hold {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A stream from this computer. It ends when this is dropped.
pub struct Share {
    slot: Arc<Slot>,
    look: Arc<Look>,
    set: Arc<Mutex<Set>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// The capture, which ends before the slot it fills.
    capture: Option<Box<dyn Send>>,
}

impl Share {
    /// Encodes what comes into `slot` until `capture` ends or this is dropped.
    pub fn new(
        slot: Arc<Slot>,
        game: bool,
        quality: Quality,
        curtain: Curtain,
        line: Arc<dyn Line>,
        news: Sender<News>,
    ) -> Res<Self> {
        Self::with(slot, game, quality, curtain, line, news, Maker { best, encoder })
    }

    fn with(
        slot: Arc<Slot>,
        game: bool,
        quality: Quality,
        curtain: Curtain,
        line: Arc<dyn Line>,
        news: Sender<News>,
        maker: Maker,
    ) -> Res<Self> {
        let look = Arc::new(Look::default());
        let set = Arc::new(Mutex::new(Set { quality, sound: true }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut work = Work {
            slot: slot.clone(),
            look: look.clone(),
            set: set.clone(),
            curtain,
            line,
            news,
            maker,
            game,
            began: Instant::now(),
            at: 0,
            shot: None,
            held: None,
            whole: Picture::default(),
            fresh: false,
            changed: Instant::now(),
            levels: vec![],
            made_for: None,
            told: vec![],
            by: Resizer::new(),
            pace: Pace::new(Instant::now()),
            next_look: Instant::now(),
            small: (false, Instant::now()),
            window: false,
        };
        let end = stop.clone();
        let thread = std::thread::Builder::new()
            .name("share".into())
            .spawn(move || {
                let why = work.run(&end);
                if let Some(why) = why {
                    let _ = work.news.send(News::Ended(why));
                }
            })
            .map_err(say("share"))?;
        Ok(Self { slot, look, set, stop, thread: Some(thread), capture: None })
    }

    /// Keeps the capture for as long as the share runs.
    pub fn keep(&mut self, capture: Box<dyn Send>) {
        self.capture = Some(capture);
    }

    pub fn set(&self, quality: Quality, sound: bool) {
        let mut s = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        (s.quality, s.sound) = (quality, sound);
    }

    /// Whether the mouse pointer is in the picture. Returns whether that is so now, because some desktops only let it be
    /// chosen before a stream starts.
    pub fn show_pointer(&self, yes: bool) -> bool {
        self.slot.show_pointer(yes)
    }

    /// What it shows, for the one who shares.
    pub fn look(&self) -> Arc<Look> {
        self.look.clone()
    }

    /// Takes the sound that goes with it.
    pub fn hear(&self, line: Arc<dyn warble_voice::Line>) -> Hear {
        Hear { line, set: self.set.clone(), voice: Voice::new(Kind::Screen, Sort::Music, 2, 128), ..Hear::blank() }
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.capture = None;
        self.slot.end("stopped");
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Where the encoders come from.
#[derive(Clone, Copy)]
struct Maker {
    best: fn(Plays) -> u8,
    encoder: fn(Plan, Plays, bool) -> Res<Box<dyn Encode>>,
}

/// Sends the frames of one encoder.
struct Way {
    line: Arc<dyn Line>,
    codec: u8,
    size: (u16, u16),
    /// The number of the next frame.
    seq: Arc<AtomicU32>,
    /// Who gets them: one bit for each level.
    levels: AtomicU8,
    /// Whether any went out.
    sent: AtomicBool,
    /// One that had to stand by itself didn't come, so it has to be asked for again.
    again: AtomicBool,
    /// Nothing is of any use before one that stands by itself.
    waits: AtomicBool,
}

impl Way {
    /// Takes what became of a picture. `whole` says that it had to stand by itself.
    fn take(&self, at: u32, whole: bool, made: Option<Made>) {
        if whole && !made.as_ref().is_some_and(|m| m.0) {
            self.waits.store(true, Relaxed);
            self.again.store(true, Relaxed);
        }
        if let Some(m) = made {
            self.send(at, m);
        }
    }

    fn send(&self, at: u32, (key, data): Made) {
        if self.waits.load(Relaxed) && !key {
            return;
        }
        self.waits.store(false, Relaxed);
        let seq = self.seq.fetch_add(1, Relaxed);
        let levels = self.levels.load(Relaxed);
        for level in (0..3).filter(|n| levels & 1 << n != 0) {
            self.line.send(Packet { level, seq, key, codec: self.codec, size: self.size, at, data: data.clone() });
        }
        self.sent.store(true, Relaxed);
    }
}

struct Size {
    plan: Plan,
    enc: Option<Box<dyn Encode>>,
    way: Option<Arc<Way>>,
    /// The encoder sends its frames by itself, once they are done.
    by_itself: bool,
    /// The format that was best when the encoder was made. It may have come out as another one.
    meant: u8,
    small: Picture,
    seq: Arc<AtomicU32>,
    due: Instant,
    /// The last picture was taken when this one was already encoded.
    seen: u64,
    key: bool,
    failed: u32,
    /// By how much the encoder was told to stay below its rate.
    less: u8,
}

struct Work {
    slot: Arc<Slot>,
    look: Arc<Look>,
    set: Arc<Mutex<Set>>,
    curtain: Curtain,
    line: Arc<dyn Line>,
    news: Sender<News>,
    maker: Maker,
    game: bool,
    began: Instant,
    /// The time of the last picture. Each has one of its own, also when two come within a millisecond because this computer
    /// was busy: encoders and those who watch go by it.
    at: u32,
    shot: Option<Shot>,
    /// The newest one that came while nothing may go out.
    held: Option<Shot>,
    /// The shot with its colours apart, once someone needs it.
    whole: Picture,
    fresh: bool,
    changed: Instant,
    levels: Vec<Size>,
    made_for: Option<(Quality, (u32, u32), bool)>,
    told: Vec<(u32, u32, u32, u32)>,
    by: Resizer,
    pace: Pace,
    next_look: Instant,
    /// Whether the window is minimized, and when that is looked at again.
    small: (bool, Instant),
    /// Whether it was told that it is a window.
    window: bool,
}

/// A still picture gets a little better with every frame, for this long.
const SETTLE: Duration = Duration::from_millis(700);

impl Work {
    fn run(&mut self, stop: &AtomicBool) -> Option<String> {
        let mut shots = 0u64;
        while !stop.load(Relaxed) {
            let now = Instant::now();
            self.see_small(now);
            // A picture that stands still is sent once, and then there is nothing to do until the next one.
            let settle = now - self.changed < SETTLE;
            let more = |l: &&Size| l.enc.is_some() && (l.key || l.seen != shots || settle);
            let due = self.levels.iter().filter(more).map(|l| l.due).min();
            let wait = due.map_or(Duration::from_millis(40), |d| d.saturating_duration_since(now));
            let took = match self.slot.take(wait.min(Duration::from_millis(40))) {
                Took::Shot(s) => Some(s),
                Took::Nothing => None,
                Took::End(why) => return (!stop.load(Relaxed)).then_some(why),
            };
            // What came last during the hold is what the screen shows after it, and nothing new comes until that changes.
            let new = if self.curtain.now().is_held() {
                if let Some(old) = took.and_then(|s| self.held.replace(s)) {
                    self.slot.give_back(old);
                }
                None
            } else {
                let held = self.held.take();
                took.or(held)
            };
            if let Some(s) = new {
                if let Some(old) = self.shot.replace(s) {
                    self.slot.give_back(old);
                }
                (self.fresh, self.changed) = (true, Instant::now());
                shots += 1;
            }
            let Some(s) = &self.shot else { continue };
            let from = (s.width, s.height);
            if from.0 < 16 || from.1 < 16 {
                continue;
            }
            self.plan(from);
            let began = Instant::now();
            match self.round(shots) {
                Ok(true) => self.pace(began.elapsed()),
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!("the stream: {e}");
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
        None
    }

    /// Tells what became known about the window, and when it was minimized or came back.
    fn see_small(&mut self, now: Instant) {
        if now < self.small.1 {
            return;
        }
        let small = self.slot.is_small();
        if small != self.small.0 {
            let _ = self.news.send(News::Small(small));
        }
        self.small = (small, now + Duration::from_millis(500));
        if self.slot.is_window() && !std::mem::replace(&mut self.window, true) {
            let _ = self.news.send(News::Window);
        }
    }

    /// Makes the sizes new after the picture's size or the quality changed.
    fn plan(&mut self, from: (u32, u32)) {
        let quality = self.set.lock().unwrap_or_else(PoisonError::into_inner).quality;
        // Only a graphics card makes this many, and only games have them.
        let fast = self.game
            && !self.pace.not_fast
            && matches!(quality, Quality::Smooth | Quality::Source)
            && has_card()
            && self.slot.is_fast();
        if self.made_for == Some((quality, from, fast)) {
            return;
        }
        self.made_for = Some((quality, from, fast));
        // The old encoders may still send something, so they go on counting together.
        let old: Vec<_> = self.levels.iter().map(|l| l.seq.clone()).collect();
        let size = |(i, plan): (usize, Plan)| Size {
            plan,
            enc: None,
            way: None,
            by_itself: false,
            meant: H264,
            small: Picture::default(),
            seq: old.get(i).cloned().unwrap_or_else(|| Arc::new(AtomicU32::new(first(200)))),
            due: Instant::now(),
            seen: 0,
            key: true,
            failed: 0,
            less: 0,
        };
        self.levels = plans(quality, self.game, from, fast).into_iter().enumerate().map(size).collect();
        self.tell();
    }

    fn tell(&mut self) {
        let one = |l: &Size| {
            let (p, codec) = (&l.plan, l.enc.as_ref().map_or(H264, |e| e.codec()));
            (p.size.0, p.size.1, slower(p.fps, self.pace.slow), rate(codec, p.kbps))
        };
        let now: Vec<_> = self.levels.iter().map(one).collect();
        if self.told != now {
            self.told.clone_from(&now);
            let _ = self.news.send(News::Sizes(now));
        }
    }

    /// Sends the picture in each size that is due. Returns whether there was one.
    fn round(&mut self, shots: u64) -> Res<bool> {
        let now = Instant::now();
        let mut any = false;
        let asked = self.line.watched();
        let mut watched = asked;
        // A picture that has fewer sizes sends its smallest to those who want a smaller one.
        for i in (self.levels.len()..3).rev() {
            let (small, large) = (watched[i], &mut watched[i - 1]);
            if small.on {
                let plays = if large.on { large.plays & small.plays } else { small.plays };
                *large = Asked { on: true, key: large.key | small.key, plays, less: large.less.max(small.less) };
            }
        }
        let settle = now - self.changed < SETTLE;
        let count = self.levels.len();
        let at = ((now - self.began).as_millis() as u32).max(self.at + 1);
        let mut anew = false;
        for i in 0..count {
            let l = &mut self.levels[i];
            if !watched[i].on {
                l.enc = None;
                continue;
            }
            // Someone came who can't play the format, or the last of them left.
            let plays = watched[i].plays;
            if l.meant != (self.maker.best)(plays) {
                l.enc = None;
            }
            l.key |= watched[i].key || l.enc.is_none();
            if l.enc.is_none() {
                l.due = now;
            }
            if let Some(w) = &l.way {
                l.key |= w.again.swap(false, Relaxed);
                if w.sent.swap(false, Relaxed) {
                    l.failed = 0;
                }
            }
            if now + Duration::from_millis(1) < l.due {
                continue;
            }
            if !(l.key || l.seen != shots || settle) {
                // The last picture may still be in there, and no other one pushes it out.
                if let Some(Err(e)) = l.enc.as_mut().map(|e| e.finish()) {
                    tracing::info!("the last picture didn't come: {e}");
                    (l.enc, l.failed) = (None, l.failed + 1);
                }
                continue;
            }
            let step = Duration::from_secs(1) / slower(l.plan.fps, self.pace.slow);
            l.due = if now > l.due + step { now + step } else { l.due + step };
            l.seen = shots;
            if self.fresh {
                self.whole.read(self.shot.as_ref().ok_or("no picture")?)?;
                self.fresh = false;
            }
            let l = &mut self.levels[i];
            let p = if l.plan.size == (self.whole.width, self.whole.height) {
                &self.whole
            } else {
                self.whole.scale_to(&mut l.small, l.plan.size.0, l.plan.size.1, &mut self.by)?;
                &l.small
            };
            if l.enc.is_none() {
                l.meant = (self.maker.best)(plays);
                let mut e = (self.maker.encoder)(l.plan, plays, l.failed > 0)?;
                tracing::info!("{} makes {:?}", e.name(), l.plan);
                let way = Arc::new(Way {
                    line: self.line.clone(),
                    codec: e.codec(),
                    size: (p.width as u16, p.height as u16),
                    seq: l.seq.clone(),
                    levels: AtomicU8::new(0),
                    sent: AtomicBool::new(false),
                    again: AtomicBool::new(false),
                    waits: AtomicBool::new(true),
                });
                let to = way.clone();
                l.by_itself = e.hand_over(Box::new(move |at, whole, made| to.take(at, whole, made)));
                (l.enc, l.way, l.less) = (Some(e), Some(way), 0);
                anew = true;
            }
            let (Some(e), Some(way)) = (&mut l.enc, &l.way) else { continue };
            if l.less != watched[i].less {
                l.less = watched[i].less;
                e.rate(rate(e.codec(), l.plan.kbps * u32::from(100 - l.less.min(90)) / 100));
            }
            // The levels that this picture has no size for get the same one.
            let levels = (i..3).filter(|n| asked[*n].on && (*n == i || i + 1 == count)).fold(0, |all, n| all | 1 << n);
            way.levels.store(levels, Relaxed);
            self.at = at;
            let codec = e.codec();
            let made = match e.encode(p, l.key, at) {
                Ok(m) => m,
                Err(e) if codec != H264 => {
                    // H.264 is tried next, on the graphics card as well.
                    tracing::warn!("the graphics card stopped making AV1: {e}");
                    broke(codec);
                    l.enc = None;
                    continue;
                }
                Err(e) => {
                    // It starts again with a new encoder, and gives up only when that never helps.
                    (l.enc, l.failed) = (None, l.failed + 1);
                    if l.failed > 20 {
                        return Err(e);
                    }
                    continue;
                }
            };
            any = true;
            // One that stands by itself is on its way then, or it says that there is none.
            l.key &= !l.by_itself;
            let Some(made) = made else { continue };
            l.key &= !made.0;
            way.send(at, made);
        }
        if anew {
            self.tell();
        }
        if self.look.wanted.load(Relaxed) && self.next_look <= now {
            if self.fresh {
                self.whole.read(self.shot.as_ref().ok_or("no picture")?)?;
                self.fresh = false;
            } else if self.look.serial() > 0 && now - self.changed > SETTLE {
                return Ok(any);
            }
            let l = &self.levels[0];
            let mut p = Picture::default();
            if l.plan.size == (self.whole.width, self.whole.height) {
                p.clone_from(&self.whole);
            } else {
                self.whole.scale_to(&mut p, l.plan.size.0, l.plan.size.1, &mut self.by)?;
            }
            self.look.put(p);
            // The one who shares sees the real thing already.
            self.next_look = now + Duration::from_millis(33);
        }
        Ok(any)
    }

    fn pace(&mut self, took: Duration) {
        let Some(l) = self.levels.iter().find(|l| l.enc.is_some()) else { return };
        let step = 1.0 / f64::from(slower(l.plan.fps, self.pace.slow));
        let fast = self.made_for.is_some_and(|(.., fast)| fast);
        if self.pace.round(took.as_secs_f64() / step, fast, Instant::now()) {
            self.tell();
        }
    }
}

/// How long there has to be time to spare before more pictures are sent again.
const CALM: Duration = Duration::from_secs(20);
/// The longest wait before 120 pictures a second are tried again.
const LONGEST: Duration = Duration::from_secs(10 * 60);
/// Whoever kept 120 for this long can do it, and what comes after is something new.
const KEPT: Duration = Duration::from_secs(2 * 60);

/// Sends fewer pictures when this computer has no time for them, so that a game keeps its own.
struct Pace {
    /// There was no time for 120 pictures a second.
    not_fast: bool,
    /// How long it takes until those are tried again. It doubles with every time, so that it doesn't go back and forth.
    wait: Duration,
    /// When they were tried last, and when that ended.
    tried: Instant,
    fell: Instant,
    /// How many times the pictures became fewer.
    slow: u32,
    /// Which part of the time for a picture it takes to make one.
    busy: f64,
    /// Since when there has been time to spare, and since when enough for twice as many pictures.
    calm: Instant,
    idle: Instant,
}

impl Pace {
    fn new(now: Instant) -> Self {
        Self { not_fast: false, wait: CALM, tried: now, fell: now, slow: 0, busy: 0.0, calm: now, idle: now }
    }

    /// Takes in which part of the time for a picture it took to make one. `fast` says that there are 120 a second.
    /// Returns whether they became slower or faster, apart from going from or to 120.
    fn round(&mut self, part: f64, fast: bool, now: Instant) -> bool {
        // Making an encoder takes long, but only once.
        self.busy += (part.min(2.0) - self.busy) * 0.05;
        if self.busy > 0.3 {
            self.idle = now;
        }
        if self.busy > 0.4 {
            self.calm = now;
        }
        if self.busy > 0.85 && fast {
            if now - self.tried > KEPT {
                self.wait = CALM;
            }
            (self.not_fast, self.fell, self.busy) = (true, now, 0.5);
        } else if self.busy > 0.85 && self.slow < 3 {
            (self.slow, self.busy) = (self.slow + 1, 0.5);
            return true;
        } else if self.slow > 0 && now - self.calm > CALM {
            (self.slow, self.calm, self.idle) = (self.slow - 1, now, now);
            return true;
        } else if self.not_fast && self.slow == 0 && now - self.idle > CALM && now - self.fell > self.wait {
            (self.not_fast, self.tried, self.busy) = (false, now, 0.5);
            self.wait = (self.wait * 2).min(LONGEST);
        }
        false
    }
}

fn slower(fps: u32, times: u32) -> u32 {
    match times {
        0 => fps,
        1 => (fps * 3 / 4).max(10),
        2 => (fps / 2).max(10),
        _ => (fps / 3).max(8),
    }
}

/// The number that a stream starts with, if it sends no more than this many things in a second. Whoever watches takes what
/// has a lower number than the last one for something that came late, so each stream has to start above the one before.
fn first(rate: u32) -> u32 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (now.as_secs() % 10_000_000) as u32 * rate
}

/// Sends the sound of what is shared, once it is cut into units.
pub struct Hear {
    line: Arc<dyn warble_voice::Line>,
    set: Arc<Mutex<Set>>,
    voice: Voice,
    pcm: Vec<f32>,
    seq: u32,
    quiet: u32,
}

impl Hear {
    fn blank() -> Self {
        struct Nobody;
        impl warble_voice::Line for Nobody {
            fn wanted(&self, _: Kind) -> [bool; 3] {
                [false; 3]
            }
            fn send(&self, _: Kind, _: warble_voice::Level, _: u32, _: &[u8]) {}
            fn gain(&self, _: &warble_voice::From, _: Kind) -> Option<f32> {
                Some(0.0)
            }
        }
        Self {
            line: Arc::new(Nobody),
            set: Arc::new(Mutex::new(Set { quality: Quality::Auto, sound: true })),
            voice: Voice::new(Kind::Screen, Sort::Music, 2, 128),
            pcm: vec![],
            seq: first(100),
            quiet: 0,
        }
    }

    /// Takes sound in stereo, 48,000 times a second. Any amount will do.
    pub fn push(&mut self, pcm: &[f32]) {
        self.pcm.extend_from_slice(pcm);
        let on = self.set.lock().unwrap_or_else(PoisonError::into_inner).sound;
        let mut from = 0;
        while self.pcm.len() - from >= UNIT * 2 {
            let unit = &self.pcm[from..from + UNIT * 2];
            from += UNIT * 2;
            self.seq += 1;
            let silent = !on || unit.iter().all(|s| s.abs() < 1e-5);
            self.quiet = if silent { self.quiet + 1 } else { 0 };
            // Half a second of silence, then nothing is sent until there is sound again.
            let last = !on || self.quiet > 50;
            if !last || self.voice.is_live() {
                let zero;
                let unit = if on {
                    unit
                } else {
                    zero = [0.0; UNIT * 2];
                    &zero
                };
                self.voice.push(&*self.line, self.seq, unit, last);
            }
        }
        self.pcm.drain(..from);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc::channel;

    use super::*;
    use crate::Player;
    use crate::av1::ball;
    use crate::code::{AV1, Decode, Decoder, Later, PLAYS_AV1, drawn};

    #[test]
    fn plans_fit_the_screen() {
        let of = |q, game, from| plans(q, game, from, false).iter().map(|p| (p.size, p.fps)).collect::<Vec<_>>();
        assert_eq!(of(Quality::Auto, true, (2560, 1440)), [((1920, 1080), 60), ((1280, 720), 60), ((852, 480), 30)]);
        assert_eq!(of(Quality::Source, true, (2560, 1440))[0], ((2560, 1440), 60));
        assert_eq!(of(Quality::Auto, false, (900, 500)), [((900, 500), 30)]);
        assert_eq!(lines((1920, 804)), 1080);
        assert_eq!(lines((1430, 748)), 748);
        assert_eq!(lines((1920, 1080)), 1080);
        let top = plans(Quality::Auto, true, (1920, 1080), false)[0].kbps;
        assert!((7000..10_000).contains(&top), "{top}");
        let fast = |q, from| plans(q, true, from, true).iter().map(|p| p.fps).collect::<Vec<_>>();
        assert_eq!(fast(Quality::Smooth, (2560, 1440)), [120, 60, 30]);
        assert_eq!(fast(Quality::Source, (2560, 1440)), [120, 60, 30]);
        assert_eq!(fast(Quality::Source, (3840, 2160)), [60, 60, 30], "that many of these are too much for any line");
        assert_eq!(fast(Quality::Auto, (1920, 1080))[0], 60);
    }

    #[derive(Default)]
    struct Pretend {
        watched: Mutex<[Asked; 3]>,
        sent: Mutex<Vec<Packet>>,
        /// How many times it was asked who watches.
        rounds: AtomicU32,
    }

    impl Line for Pretend {
        fn watched(&self) -> [Asked; 3] {
            self.rounds.fetch_add(1, Relaxed);
            let mut w = self.watched.lock().unwrap();
            let now = *w;
            w.iter_mut().for_each(|w| w.key = false);
            now
        }
        fn send(&self, p: Packet) {
            self.sent.lock().unwrap().push(p);
        }
    }

    /// Goes on for some seconds, in which a picture takes this many milliseconds. Returns how long there were 120 a second.
    fn goes_on(p: &mut Pace, now: &mut Instant, secs: f64, ms: f64) -> f64 {
        let (end, mut fast) = (*now + Duration::from_secs_f64(secs), 0.0);
        while *now < end {
            let step = if p.not_fast { 1.0 / f64::from(slower(60, p.slow)) } else { 1.0 / 120.0 };
            fast += if p.not_fast { 0.0 } else { step };
            p.round(ms / 1000.0 / step, !p.not_fast, *now);
            *now += Duration::from_secs_f64(step);
        }
        fast
    }

    #[test]
    fn it_gets_back_to_120() {
        let mut now = Instant::now();
        let mut p = Pace::new(now);
        // Encoders take a while to start, which is no reason.
        p.round(20.0, true, now);
        assert!(goes_on(&mut p, &mut now, 10.0, 2.0) > 9.9);
        // A game loads.
        assert!(goes_on(&mut p, &mut now, 2.0, 12.0) < 1.0);
        assert!(p.not_fast);
        assert_eq!(goes_on(&mut p, &mut now, 15.0, 2.0), 0.0);
        assert!(goes_on(&mut p, &mut now, 60.0, 2.0) > 50.0);
        assert_eq!(p.slow, 0);
        // Something else needs a second in every minute. The tries get fewer, but they don't end.
        for hour in 0..3 {
            let fast = (0..60).fold(0.0, |all, _| {
                goes_on(&mut p, &mut now, 1.0, 12.0);
                all + goes_on(&mut p, &mut now, 59.0, 2.0)
            });
            assert!((120.0..1200.0).contains(&fast), "{fast} seconds of hour {hour}");
        }
        // The faster a computer is, the sooner it has to get back.
        let mut p = Pace::new(now);
        goes_on(&mut p, &mut now, 2.0, 12.0);
        assert!(goes_on(&mut p, &mut now, 60.0, 0.3) > 35.0);
    }

    #[test]
    fn it_does_not_go_back_and_forth() {
        // It would have the time at 60, but 120 pictures take longer each, as with a second stream.
        let mut now = Instant::now();
        let mut p = Pace::new(now);
        let (mut times, mut was) = (0, false);
        for _ in 0..60 * 60 * 10 {
            let ms = if p.not_fast { 3.0 } else { 9.0 };
            goes_on(&mut p, &mut now, 0.1, ms);
            times += u32::from(was && !p.not_fast);
            was = p.not_fast;
        }
        assert!((4..=10).contains(&times), "{times} times in an hour");
        // What takes more than a third of the time isn't tried at all.
        let mut p = Pace::new(now);
        goes_on(&mut p, &mut now, 5.0, 9.0);
        assert_eq!(goes_on(&mut p, &mut now, 600.0, 7.0), 0.0);
        assert_eq!(p.slow, 0);
    }

    #[test]
    fn it_slows_down_and_gets_back() {
        let mut now = Instant::now();
        let mut p = Pace::new(now);
        p.not_fast = true;
        goes_on(&mut p, &mut now, 5.0, 18.0);
        assert!(p.slow > 0);
        goes_on(&mut p, &mut now, 15.0, 2.0);
        assert!(p.slow > 0);
        goes_on(&mut p, &mut now, 60.0, 2.0);
        assert_eq!(p.slow, 0);
    }

    #[test]
    fn a_later_stream_starts_above_the_one_before() {
        let one = first(200);
        std::thread::sleep(Duration::from_millis(1100));
        // Not even the fastest stream gets as far as the next one starts.
        assert!(first(200) >= one + 200);
        assert!(first(100) < u32::MAX / 2, "sound ignores numbers above that");
    }

    #[test]
    fn it_shares_only_what_is_watched() {
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, rx) = channel();
        let share = Share::new(slot.clone(), true, Quality::Auto, Curtain::default(), line.clone(), tx).unwrap();
        let feed = |n: u32| {
            for t in 0..n {
                slot.put(|s| *s = drawn(1280, 720, t));
                std::thread::sleep(Duration::from_millis(16));
            }
        };
        feed(8);
        assert!(line.sent.lock().unwrap().is_empty());
        let News::Sizes(sizes) = rx.recv_timeout(Duration::from_secs(1)).unwrap() else { panic!("no sizes") };
        assert_eq!((sizes[0].1, sizes[0].2), (720, 60));
        let asked = Asked { on: true, key: true, ..Asked::default() };
        *line.watched.lock().unwrap() = [asked, Asked::default(), asked];
        feed(30);
        std::thread::sleep(Duration::from_millis(100));
        let sent = std::mem::take(&mut *line.sent.lock().unwrap());
        // The lines for 480 come as well, and nobody asked for the ones between.
        let of = |l: u8| sent.iter().filter(|p| p.level == l).collect::<Vec<_>>();
        assert!(of(0).len() > 8 && of(1).is_empty() && of(2).len() > 5, "{} {}", of(0).len(), of(2).len());
        assert_eq!(of(0)[0].size, (1280, 720));
        assert!(of(0)[0].key && !of(0)[1].key);

        let player = Player::new().unwrap();
        let look = player.look();
        let until = Instant::now() + Duration::from_secs(5);
        for (i, p) in of(0).into_iter().enumerate() {
            // They come one after another, not all at once.
            while look.serial() + 8 < i as u64 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(player.push(p.clone()), "number {i} of {}", of(0).len());
        }
        while look.serial() < of(0).len() as u64 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(look.serial(), of(0).len() as u64);
        assert_eq!(look.picture().map(|p| (p.width, p.height)), Some((1280, 720)));

        slot.end("closed");
        let end = rx.iter().find(|n| matches!(n, News::Ended(_)));
        assert_eq!(end, Some(News::Ended("closed".into())));
        drop(share);
    }

    #[test]
    fn it_rests_while_nothing_moves() {
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let small = Arc::new(AtomicBool::new(false));
        let is_small = small.clone();
        slot.tell_small(move || is_small.load(Relaxed));
        let (tx, rx) = channel();
        let _share = Share::new(slot.clone(), true, Quality::Auto, Curtain::default(), line.clone(), tx).unwrap();
        line.watched.lock().unwrap()[0] = Asked { on: true, key: true, ..Asked::default() };
        slot.put(|s| *s = drawn(320, 180, 0));
        std::thread::sleep(SETTLE + Duration::from_millis(500));
        let sent = std::mem::take(&mut *line.sent.lock().unwrap()).len();
        assert!(sent > 5, "{sent}");
        line.rounds.store(0, Relaxed);
        small.store(true, Relaxed);
        std::thread::sleep(Duration::from_millis(1000));
        let rounds = line.rounds.load(Relaxed);
        assert!((5..40).contains(&rounds), "it looked {rounds} times whether there is something to do");
        assert!(line.sent.lock().unwrap().is_empty());
        assert_eq!(rx.try_iter().last(), Some(News::Small(true)));
        // Someone who comes now gets the last picture.
        line.watched.lock().unwrap()[0].key = true;
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(line.sent.lock().unwrap().iter().map(|p| p.key).collect::<Vec<_>>(), [true]);
        small.store(false, Relaxed);
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(rx.try_iter().last(), Some(News::Small(false)));
    }

    #[test]
    fn it_keeps_secrets() {
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, _rx) = channel();
        let curtain = Curtain::default();
        let _share = Share::new(slot.clone(), true, Quality::Auto, curtain.clone(), line.clone(), tx).unwrap();
        line.watched.lock().unwrap()[0] = Asked { on: true, key: true, ..Asked::default() };
        let mut d = Decoder::new().unwrap();
        let mut p = Picture::default();
        // How bright the last picture is that went out.
        let mut bright = |ms| {
            std::thread::sleep(Duration::from_millis(ms));
            for f in std::mem::take(&mut *line.sent.lock().unwrap()) {
                d.decode(&f.data, &mut p).unwrap();
            }
            p.planes[0].first().copied().unwrap_or(0)
        };
        let show = |c: u8| {
            slot.put(|s| {
                (s.width, s.height, s.stride) = (320, 180, 1280);
                s.data = vec![c; 320 * 180 * 4];
            });
        };
        show(100);
        let usual = bright(300);
        assert!((80..130).contains(&usual), "{usual}");
        curtain.hold(true);
        curtain.hold(true);
        show(255);
        // Even someone who comes now sees what was there before.
        line.watched.lock().unwrap()[0].key = true;
        assert!(bright(300).abs_diff(usual) < 6);
        curtain.hold(false);
        show(250);
        assert!(bright(300).abs_diff(usual) < 6);
        show(20);
        assert!(bright(300).abs_diff(usual) < 6);
        assert!(bright(900) < 50, "it goes on with the last one");
        show(255);
        assert!(bright(300) > 200);
    }

    #[test]
    fn a_secret_from_before_the_start_stays_hidden() {
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, _rx) = channel();
        let curtain = Curtain::default();
        curtain.hold(true);
        let _share = Share::new(slot.clone(), false, Quality::Auto, curtain.clone(), line.clone(), tx).unwrap();
        slot.put(|s| *s = drawn(320, 180, 0));
        std::thread::sleep(Duration::from_millis(100));
        line.watched.lock().unwrap()[0] = Asked { on: true, key: true, ..Asked::default() };
        std::thread::sleep(Duration::from_millis(300));
        assert!(line.sent.lock().unwrap().is_empty(), "the secret went out");
        curtain.hold(false);
        slot.put(|s| *s = drawn(320, 180, 1));
        std::thread::sleep(AFTER + Duration::from_millis(300));
        assert!(!line.sent.lock().unwrap().is_empty(), "it goes on afterwards");
    }

    /// A graphics card that makes AV1 of a ball, whatever it gets, until it breaks.
    struct Ball(usize);

    /// Whether the card works, and whether anyone has noticed that it doesn't.
    static WORKS: AtomicBool = AtomicBool::new(true);
    static NOTICED: AtomicBool = AtomicBool::new(false);

    impl Encode for Ball {
        fn codec(&self) -> u8 {
            AV1
        }
        fn encode(&mut self, _: &Picture, key: bool, _: u32) -> Res<Option<Made>> {
            if !WORKS.load(Relaxed) {
                NOTICED.store(true, Relaxed);
                return Err("it went away".into());
            }
            self.0 = if key { 0 } else { self.0 + 1 };
            let all = ball();
            // The one after the last is a whole one again.
            Ok(Some((self.0.is_multiple_of(6), all[self.0 % 12].to_vec())))
        }
        fn rate(&mut self, _: u32) {}
        fn name(&self) -> &'static str {
            "A ball"
        }
    }

    /// An encoder that takes longer for a picture than there is until the next one, but works at several at a time.
    struct Slow(Option<std::sync::mpsc::Sender<(Instant, u32, bool)>>, Arc<AtomicU32>);

    impl Encode for Slow {
        fn encode(&mut self, _: &Picture, key: bool, at: u32) -> Res<Option<Made>> {
            self.1.fetch_add(1, Relaxed);
            let _ = self.0.as_ref().ok_or("nobody takes it")?.send((Instant::now(), at, key));
            Ok(None)
        }
        fn hand_over(&mut self, to: Later) -> bool {
            let (tx, rx) = channel::<(Instant, u32, bool)>();
            let left = self.1.clone();
            std::thread::spawn(move || {
                let mut first = true;
                for (t, at, key) in rx {
                    std::thread::sleep((t + Duration::from_millis(25)).saturating_duration_since(Instant::now()));
                    // It leaves out the very first one.
                    to(at, key, (!std::mem::take(&mut first)).then(|| (key, at.to_be_bytes().to_vec())));
                    left.fetch_sub(1, Relaxed);
                }
            });
            self.0 = Some(tx);
            true
        }
        fn finish(&mut self) -> Res<()> {
            while self.1.load(Relaxed) > 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        }
        fn rate(&mut self, _: u32) {}
        fn name(&self) -> &'static str {
            "A slow one"
        }
    }

    #[test]
    fn it_does_not_wait_for_a_card() {
        let card = Maker { best: |_| H264, encoder: |_, _, _| Ok(Box::new(Slow(None, Arc::default()))) };
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, rx) = channel();
        let _share =
            Share::with(slot.clone(), true, Quality::Auto, Curtain::default(), line.clone(), tx, card).unwrap();
        line.watched.lock().unwrap()[0] = Asked { on: true, key: true, ..Asked::default() };
        for t in 0..90 {
            slot.put(|s| *s = drawn(320, 180, t));
            std::thread::sleep(Duration::from_millis(16));
        }
        std::thread::sleep(SETTLE + Duration::from_millis(200));
        let sent = std::mem::take(&mut *line.sent.lock().unwrap());
        assert!(sent.len() > 40, "{}", sent.len());
        let wrong = sent.windows(2).find(|p| p[1].seq != p[0].seq + 1 || p[1].at <= p[0].at);
        assert!(wrong.is_none(), "they are in order: {:?}", wrong.map(|p| [(p[0].seq, p[0].at), (p[1].seq, p[1].at)]));
        assert!(sent.iter().all(|p| p.data == p.at.to_be_bytes()), "each has its own time");
        assert_eq!(sent.iter().filter(|p| p.key).count(), 1, "the one that was left out is asked for again, once");
        assert!(sent[0].key);
        let fps: Vec<u32> =
            rx.try_iter().filter_map(|n| if let News::Sizes(l) = n { Some(l[0].2) } else { None }).collect();
        assert_eq!(fps, [60], "it never makes fewer of them");
    }

    #[test]
    fn no_two_pictures_have_the_same_time() {
        /// An encoder that is held up now and then for almost as long as two pictures take.
        struct Held(u64);
        impl Encode for Held {
            fn codec(&self) -> u8 {
                H264
            }
            fn encode(&mut self, _: &Picture, _: bool, at: u32) -> Res<Option<Made>> {
                self.0 += 1;
                if self.0.is_multiple_of(3) {
                    std::thread::sleep(Duration::from_micros(31_000 + self.0 * 97 % 2_500));
                }
                Ok(Some((true, at.to_be_bytes().to_vec())))
            }
            fn finish(&mut self) -> Res<()> {
                Ok(())
            }
            fn rate(&mut self, _: u32) {}
            fn name(&self) -> &'static str {
                "One that is held up"
            }
        }
        let card = Maker { best: |_| H264, encoder: |_, _, _| Ok(Box::new(Held(0))) };
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, _rx) = channel();
        let _share =
            Share::with(slot.clone(), true, Quality::Auto, Curtain::default(), line.clone(), tx, card).unwrap();
        line.watched.lock().unwrap()[0] = Asked { on: true, key: true, ..Asked::default() };
        for t in 0..200 {
            slot.put(|s| *s = drawn(320, 180, t));
            std::thread::sleep(Duration::from_millis(12));
        }
        let sent = std::mem::take(&mut *line.sent.lock().unwrap());
        assert!(sent.len() > 40, "{}", sent.len());
        let wrong: Vec<_> = sent.windows(2).map(|p| (p[0].at, p[1].at)).filter(|(a, b)| a >= b).collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn it_stays_below_its_rate_when_the_lines_need_that() {
        static RATE: AtomicU32 = AtomicU32::new(0);
        struct Told;
        impl Encode for Told {
            fn codec(&self) -> u8 {
                H264
            }
            fn encode(&mut self, _: &Picture, key: bool, _: u32) -> Res<Option<(bool, Vec<u8>)>> {
                Ok(Some((key, vec![0])))
            }
            fn rate(&mut self, kbps: u32) {
                RATE.store(kbps, Relaxed);
            }
            fn name(&self) -> &'static str {
                "One that says what it is told"
            }
        }
        let maker = Maker { best: |_| H264, encoder: |_, _, _| Ok(Box::new(Told)) };
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, _rx) = channel();
        let _share =
            Share::with(slot.clone(), true, Quality::Auto, Curtain::default(), line.clone(), tx, maker).unwrap();
        let usual = plans(Quality::Auto, true, (640, 360), false)[0].kbps;
        for (less, rate) in [(0, 0), (40, usual * 60 / 100), (0, usual)] {
            line.watched.lock().unwrap()[0] = Asked { on: true, less, ..Asked::default() };
            for t in 0..10 {
                slot.put(|s| *s = drawn(640, 360, t));
                std::thread::sleep(Duration::from_millis(17));
            }
            assert_eq!(RATE.load(Relaxed), rate, "{less}");
        }
    }

    #[test]
    fn it_sends_what_everyone_can_play() {
        // What the real card in this computer can do doesn't count.
        fn can(plays: Plays) -> bool {
            plays & PLAYS_AV1 != 0 && !NOTICED.load(Relaxed)
        }
        let card = Maker {
            best: |plays| if can(plays) { AV1 } else { H264 },
            encoder: |plan, plays, _| if can(plays) { Ok(Box::new(Ball(0))) } else { encoder(plan, 0, true) },
        };
        let line = Arc::new(Pretend::default());
        let slot = Arc::new(Slot::default());
        let (tx, rx) = channel();
        let _share =
            Share::with(slot.clone(), true, Quality::Auto, Curtain::default(), line.clone(), tx, card).unwrap();
        let player = Player::new().unwrap();
        let mut seen = 0;
        // Shows some pictures to someone who plays this, and gives back the formats in which they came.
        let mut show = |plays, small: Option<Plays>| {
            let asked = |plays| Asked { on: true, plays, ..Asked::default() };
            *line.watched.lock().unwrap() = [asked(plays), small.map(asked).unwrap_or_default(), Asked::default()];
            for t in 0..14 {
                slot.put(|s| *s = drawn(320, 180, t));
                std::thread::sleep(Duration::from_millis(17));
            }
            std::thread::sleep(Duration::from_millis(60));
            let sent = std::mem::take(&mut *line.sent.lock().unwrap());
            let sent: Vec<_> = sent.into_iter().filter(|p| p.level == 0).collect();
            assert!(sent.len() > 4, "{}", sent.len());
            for (i, w) in sent.windows(2).enumerate() {
                assert_eq!(w[0].seq + 1, w[1].seq);
                assert!(w[0].codec == w[1].codec || w[1].key, "number {i} begins another format");
            }
            for p in &sent {
                assert_eq!(p.size, (320, 180));
                assert!(player.push(p.clone()));
                std::thread::sleep(Duration::from_millis(3));
            }
            seen += sent.len() as u64;
            let until = Instant::now() + Duration::from_secs(5);
            while player.look().serial() < seen && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(player.look().serial(), seen, "all of them can be seen");
            (sent[0].codec, sent[sent.len() - 1].codec)
        };
        assert_eq!(show(PLAYS_AV1, None), (AV1, AV1));
        let kbps = |rx: &std::sync::mpsc::Receiver<News>| match rx.try_iter().last() {
            Some(News::Sizes(l)) => l[0].3,
            n => panic!("{n:?}"),
        };
        let little = kbps(&rx);
        // Someone comes who plays nothing but H.264, and leaves again.
        assert_eq!(show(0, None).1, H264);
        assert_eq!(kbps(&rx) * 6 / 10, little);
        assert_eq!(show(PLAYS_AV1, None).1, AV1);
        // They ask for a smaller size, but this picture has only one.
        assert_eq!(show(PLAYS_AV1, Some(0)).1, H264);
        assert_eq!(show(PLAYS_AV1, Some(PLAYS_AV1)).1, AV1);
        WORKS.store(false, Relaxed);
        assert_eq!(show(PLAYS_AV1, None).1, H264);
        assert!(NOTICED.load(Relaxed));
    }
}
