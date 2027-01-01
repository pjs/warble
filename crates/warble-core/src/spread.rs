// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How a stream gets to everyone who watches it.
//!
//! Whoever shares sends it straight to as many of them as their line can take. When it can't take all of them, those who
//! watch pass it on to each other, and when that isn't enough either, some get a smaller size. Only the one who shares
//! decides about this, and each picture says who it is to be passed on to, so nobody else has to know. How much a line
//! can take shows when pictures come late. After that it is tried again only once in a while, and each time more rarely.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use warble_crypto::Hash;

use crate::media::{LEVELS, Tag, mostly, tag};
use crate::wire::Want;

/// What a line is taken to carry before anything is known about it, in kbps: this device's own, and that of someone who
/// passes a stream on.
const OWN: u32 = 12_000;
/// That is little, because nobody who only watches is to notice it in a game. More is tried step by step.
const THEIRS: u32 = 4_000;
/// When everything takes this much longer than usual for someone who passes a stream on, and this long,
/// they pass on less. A line that only paused for a moment catches up sooner than that.
const FELT: [Duration; 2] = [Duration::from_millis(20), Duration::from_millis(200)];
/// How much of its usual rate the smallest size gets, in percent, when even that is too much for the lines.
const THIN: [u32; 3] = [100, 60, 35];
/// A picture goes through no more hands than this, or it would come too late.
const HANDS: u8 = 4;
/// No more than this many get it through one of those whom this device sends it to. The list of them goes along with each
/// packet of the sound, too, and has to fit in there.
const UNDER: u32 = 60;
/// When one of them has trouble, the others on the same line get this long to show whether they have it, too.
const LOOK: Duration = Duration::from_millis(200);
/// What had trouble this long ago has nothing to do with what has it now.
const SAME: Duration = Duration::from_millis(1200);
/// After a change it takes a moment until its effect shows.
const SETTLE: Duration = Duration::from_millis(900);
/// For how long everything has to go well before more is tried.
const CALM: Duration = Duration::from_secs(3);
/// How long to wait after trouble before more is tried, at first and at most.
const REST: [Duration; 2] = [Duration::from_secs(20), Duration::from_secs(8 * 60)];
/// Whoever had trouble with someone else this short a time ago is the reason for it.
const MOVED: Duration = Duration::from_secs(10);
/// Pictures that stand by themselves are large, so there is some time between two of them.
const KEYS: Duration = Duration::from_millis(500);
/// Whoever can't go on this often, each time within `MOVED` of the last, has a line that takes less.
const BREAKS: u32 = 3;
/// How many of them each of those who watch can have made just for them in a row, and after which time one more. Whoever
/// needs more than that waits for the next one, because all the others get a worse picture each time.
const ASKS: (u32, Duration) = (10, Duration::from_secs(3));
/// Whoever asks for one this soon after the last hasn't seen it yet.
const COMING: Duration = Duration::from_millis(300);

/// A picture that went out this long ago should be there by now.
const THERE: Duration = Duration::from_secs(1);
/// A stream that goes from one to another who have no other way to each other takes no more than this, in kbps. That is
/// twice the best that Warble makes.
const CARRIED: u32 = 60_000;
/// The sound of a stream takes no more than this, in kbps.
const SOUND: u32 = 400;
/// How much more than it should a stream may take for a moment, in kbps.
const FIRST: u32 = 1500;

/// Someone who watches, as the core sees them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seat {
    pub want: Want,
    /// There is no way straight to them, so this member passes everything on.
    pub via: Option<Hash>,
    /// They pass things on for others.
    pub helps: bool,
}

/// How a line does that a stream goes out on.
#[derive(Debug)]
struct Line {
    /// What it is taken to carry, in kbps.
    can: u32,
    /// What it carries now.
    load: u32,
    /// What it was taken to carry when nothing was known about it.
    start: u32,
    /// More isn't tried before this.
    rest: Instant,
    wait: Duration,
    /// When someone last saw that everything on it takes longer, and that this wasn't so.
    full: Option<Instant>,
    fine: Option<Instant>,
}

impl Line {
    fn new(can: u32, now: Instant) -> Self {
        Self { can, load: 0, start: can, rest: now, wait: REST[0], full: None, fine: None }
    }

    fn fill(&mut self, can: u32, now: Instant) {
        (self.can, self.rest) = (can.min(self.can), now + self.wait);
        self.wait = (self.wait * 2).min(REST[1]);
    }

    /// Whether nothing has been too much for it so far.
    fn is_new(&self) -> bool {
        self.wait == REST[0]
    }

    /// What it is known to carry, or was taken to carry at first. More than that may have been tried, but as long as
    /// nothing more went out, that says nothing.
    fn sure(&self) -> u32 {
        self.can.min(self.load.max(if self.is_new() { self.start } else { 0 }))
    }
}

#[derive(Debug)]
struct Viewer {
    seat: Seat,
    /// The size they get, and the one they are to get as soon as there is a picture of it that stands by itself.
    gets: u8,
    next: Option<u8>,
    /// Something is missing, so they wait for a picture that stands by itself.
    lost: bool,
    /// Who passes it on to them, if this device doesn't send it itself.
    from: Option<Hash>,
    /// Their own line takes no better size than this, until it is tried again.
    cap: u8,
    rest: Instant,
    wait: Duration,
    /// Since when they have had trouble, and when the last time was.
    trouble: Option<(Instant, Instant)>,
    /// How often they couldn't go on lately although everything went out in time, and when the last time was.
    broke: (u32, Option<Instant>),
    moved: Option<Instant>,
    /// How many pictures that stand by themselves they can still have made, and since when that is so.
    asks: (u32, Instant),
}

impl Viewer {
    /// Whether they may have one made now.
    fn may_ask(&mut self, now: Instant) -> bool {
        let (left, since) = &mut self.asks;
        let more = (now.duration_since(*since).as_millis() / ASKS.1.as_millis()) as u32;
        if *left + more >= ASKS.0 {
            (*left, *since) = (ASKS.0, now);
        } else {
            (*left, *since) = (*left + more, *since + ASKS.1 * more);
        }
        let yes = *left > 0;
        *left -= u32::from(yes);
        yes
    }

    fn soon(&self) -> u8 {
        self.next.unwrap_or(self.gets)
    }

    fn best(&self) -> u8 {
        self.seat.want.level.max(self.cap)
    }
}

/// Two of those who watch, where it doesn't get from one to the other. That may only have been for a moment, so it is tried
/// again, each time more rarely.
struct Apart {
    now: bool,
    until: Instant,
    wait: Duration,
}

/// Who gets the stream from whom, or from this device itself.
type Ways = HashMap<Hash, Option<Hash>>;

/// How things were before more was tried.
struct Before {
    since: Instant,
    /// Whose line was thought to have become better, if it isn't about all of them.
    whom: Option<Hash>,
    own: u32,
    lines: HashMap<Hash, u32>,
    all: HashMap<Hash, (Option<Hash>, u8, u8)>,
}

/// One copy of a picture that this device sends.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    pub to: Hash,
    pub via: Option<Hash>,
    /// Whom they pass it on to. After each of them stands how many of the next ones get it from that one.
    pub on: Vec<(Tag, u8)>,
}

pub struct Spread {
    /// Whose stream it is.
    me: Hash,
    all: BTreeMap<Hash, Viewer>,
    own: Line,
    lines: HashMap<Hash, Line>,
    /// How much each size takes, in kbps.
    rates: Vec<u32>,
    /// Which part of its rate the smallest one gets.
    thin: usize,
    /// Who can't pass it on to whom right now.
    apart: HashMap<[Hash; 2], Apart>,
    settle: Instant,
    /// How everything was before more was tried, for as long as it isn't clear whether that works.
    tried: Option<Before>,
    /// When more may be tried again for all of them, and how long to wait after that.
    hold: (Instant, Duration),
    last_trouble: Option<Instant>,
    looked: Instant,
    /// When the last picture of each size went out and when it was captured, and the same of two before it with some time
    /// in between.
    sent: [[Option<(Instant, u32)>; 3]; LEVELS],
    /// Whether someone needs a picture that stands by itself, and when the last one went out.
    keys: [(bool, Option<Instant>); LEVELS],
}

impl Spread {
    /// `known` is the most that this device has sent without trouble so far, in kbps.
    pub fn new(me: Hash, known: u32, now: Instant) -> Self {
        Self {
            me,
            all: BTreeMap::new(),
            own: Line::new(known.max(OWN), now),
            lines: HashMap::new(),
            rates: vec![0],
            thin: 0,
            apart: HashMap::new(),
            sent: [[None; 3]; LEVELS],
            settle: now + SETTLE,
            tried: None,
            hold: (now + CALM, REST[0]),
            last_trouble: None,
            looked: now,
            keys: [(false, None); LEVELS],
        }
    }

    fn last(&self) -> u8 {
        self.rates.len() as u8 - 1
    }

    /// How much a size takes, in kbps.
    pub fn rate(&self, level: u8) -> u32 {
        let rate = self.rates.get(usize::from(level)).copied().unwrap_or(0);
        if level == self.last() { rate * THIN[self.thin] / 100 } else { rate }
    }

    /// By how much a size has to stay below its usual rate, in percent.
    pub fn less(&self, level: u8) -> u8 {
        if level == self.last() { 100 - THIN[self.thin] as u8 } else { 0 }
    }

    /// What goes out over this device's own line.
    pub fn own(&self) -> Own {
        // That it is the whole line shows only once something has been late.
        Own { load: self.own.load, full: self.is_full() && self.own.can < OWN }
    }

    /// Everyone who shares asks others in another order, so that it isn't always the same ones who pass things on.
    fn turn(&self, d: &Hash) -> u64 {
        let n = |h: &Hash| u64::from_be_bytes(tag(h));
        (n(d) ^ n(&self.me)).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(23)
    }

    /// Takes in who watches and how, and what the sizes take.
    pub fn set(&mut self, seats: &BTreeMap<Hash, Seat>, rates: &[u32], now: Instant) {
        let rates = if rates.is_empty() { &[0][..] } else { &rates[..rates.len().min(LEVELS)] };
        let same = self.rates == rates
            && self.all.len() == seats.len()
            && seats.iter().all(|(d, s)| self.all.get(d).is_some_and(|v| v.seat == *s));
        if same {
            return;
        }
        self.rates = rates.to_vec();
        if now >= self.settle + SETTLE && seats.keys().any(|d| !self.all.contains_key(d)) {
            // Everyone new gets a large picture at first. When they come all the time, trouble has to show nevertheless.
            self.settle = now + SETTLE;
        }
        let last = self.last();
        self.all.retain(|d, _| seats.contains_key(d));
        self.lines.retain(|d, _| seats.contains_key(d));
        self.apart.retain(|pair, _| pair.iter().all(|d| seats.contains_key(d)));
        for (d, s) in seats {
            let v = self.all.entry(*d).or_insert_with(|| Viewer {
                seat: *s,
                gets: u8::MAX,
                next: None,
                lost: true,
                from: None,
                cap: 0,
                rest: now,
                wait: REST[0],
                trouble: None,
                broke: (0, None),
                moved: None,
                asks: (ASKS.0, now),
            });
            v.seat = *s;
            v.seat.want.level = s.want.level.min(last);
            v.cap = v.cap.min(last);
            self.lines.entry(*d).or_insert_with(|| Line::new(THEIRS, now));
        }
        self.arrange(false);
    }

    /// Notes that someone can't pass it on to someone else for now. Returns whether that is new.
    fn part(&mut self, from: Hash, to: Hash, now: Instant) -> bool {
        let a = self.apart.entry([from, to]).or_insert(Apart { now: false, until: now, wait: REST[0] });
        if a.now {
            return false;
        }
        (a.now, a.until, a.wait) = (true, now + a.wait, (a.wait * 2).min(REST[1]));
        true
    }

    /// Whether there is anyone who can't pass it on to them.
    fn parted(&self, to: &Hash) -> bool {
        self.apart.iter().any(|([_, d], a)| d == to && a.now)
    }

    fn is_apart(&self, from: &Hash, to: &Hash) -> bool {
        self.apart.get(&[*from, *to]).is_some_and(|a| a.now)
    }

    /// Finds someone for everyone to get the stream from, if they get these sizes. Things stay as they are where they can.
    /// Only with `anew` may they all get it from someone else, because each of them misses a moment of it then.
    fn place(&self, levels: &BTreeMap<Hash, u8>, anew: bool) -> Option<Ways> {
        let all: u32 = levels.values().map(|l| self.rate(*l)).sum();
        if all <= self.own.can {
            return Some(levels.keys().map(|d| (*d, None)).collect());
        }
        let found = self.place_first(levels, true);
        if anew { found.or_else(|| self.place_first(levels, false)) } else { found }
    }

    /// The same. Whoever nobody else can pass it on to gets it from here before anyone else does.
    fn place_first(&self, levels: &BTreeMap<Hash, u8>, stay: bool) -> Option<Ways> {
        let mut first = vec![];
        loop {
            match self.place_so(levels, &first, stay, false) {
                Ok(w) => return Some(w),
                Err(d) if first.len() < 10 && !first.contains(&d) && self.parted(&d) => first.push(d),
                Err(_) => return None,
            }
        }
    }

    /// The same, one way: those in `first` get it from here, with `stay`, whoever has the stream from someone keeps it from
    /// them if that is possible, and with `anyhow`, this device's own line takes those who fit nowhere. If someone is left
    /// over, that is the error.
    fn place_so(&self, levels: &BTreeMap<Hash, u8>, first: &[Hash], stay: bool, anyhow: bool) -> Result<Ways, Hash> {
        let mut out = HashMap::new();
        let mut own = self.own.can;
        let rate = |l: u8| self.rate(l);
        for (d, l) in levels.iter().filter(|(d, _)| self.all[*d].seat.via.is_some()) {
            if own < rate(*l) && !anyhow {
                return Err(*d);
            }
            own = own.saturating_sub(rate(*l));
            out.insert(*d, None);
        }
        let sizes: Vec<u8> = (0..=self.last()).filter(|l| levels.values().any(|x| x == l)).collect();
        for (i, l) in sizes.iter().enumerate() {
            // Each of the other sizes has to go out once at least.
            let kept: u32 = sizes[i + 1..].iter().map(|l| rate(*l)).sum();
            let can = |d: &Hash| if self.all[d].seat.helps { self.lines[d].can / rate(*l).max(1) } else { 0 };
            let group = levels.iter().filter(|(d, x)| *x == l && !out.contains_key(*d));
            let mut group: Vec<(Hash, Option<Hash>)> = group.map(|(d, _)| (*d, self.all[d].from)).collect();
            // Whoever can pass it on to the most comes first.
            group.sort_by_key(|(d, _)| (std::cmp::Reverse(can(d)), self.turn(d)));
            // Who has it already, how many more they can pass it on to, through how many hands it came, and which of those
            // who get it from here it came through.
            let mut has: Vec<(Hash, u32, u8, usize)> = vec![];
            // How many get it through each of these.
            let mut under: Vec<u32> = vec![];
            for (d, _) in group.extract_if(.., |(d, _)| first.contains(d)) {
                if own < rate(*l) + kept && !anyhow {
                    return Err(d);
                }
                own = own.saturating_sub(rate(*l));
                out.insert(d, None);
                has.push((d, can(&d), 1, under.len()));
                under.push(0);
            }
            if stay {
                group.retain(|(d, from)| {
                    let stays = from.is_none() && own >= rate(*l) + kept;
                    if stays {
                        own -= rate(*l);
                        out.insert(*d, None);
                        has.push((*d, can(d), 1, under.len()));
                        under.push(0);
                    }
                    !stays
                });
                let mut more = true;
                while std::mem::take(&mut more) {
                    group.retain(|(d, from)| {
                        let x = has.iter_mut().find(|x| Some(x.0) == *from && x.1 > 0 && x.2 < HANDS);
                        let x = x.filter(|x| under[x.3] < UNDER && !self.is_apart(&x.0, d));
                        let Some(x) = x else { return true };
                        x.1 -= 1;
                        let (hands, first) = (x.2 + 1, x.3);
                        under[first] += 1;
                        out.insert(*d, *from);
                        has.push((*d, can(d), hands, first));
                        more = true;
                        false
                    });
                }
            }
            for (d, _) in group {
                let free = |x: &&mut (Hash, u32, u8, usize)| {
                    x.1 > 0 && x.2 < HANDS && under[x.3] < UNDER && !self.is_apart(&x.0, &d)
                };
                let (from, hands, first) = if own >= rate(*l) + kept {
                    own -= rate(*l);
                    (None, 1, under.len())
                } else if let Some(x) = has.iter_mut().filter(free).min_by_key(|x| (x.2, std::cmp::Reverse(x.1))) {
                    x.1 -= 1;
                    (Some(x.0), x.2 + 1, x.3)
                } else if anyhow {
                    (None, 1, under.len())
                } else {
                    return Err(d);
                };
                if from.is_none() {
                    under.push(0);
                } else {
                    under[first] += 1;
                }
                out.insert(d, from);
                has.push((d, can(&d), hands, first));
            }
        }
        Ok(out)
    }

    /// Works out who gets which size from whom.
    fn arrange(&mut self, more: bool) {
        let now: HashMap<Hash, u8> = self.all.iter().map(|(d, v)| (*d, v.soon())).collect();
        self.arrange_from(&now, more);
    }

    /// The same, if these are the sizes that they have.
    fn arrange_from(&mut self, has: &HashMap<Hash, u8>, more: bool) {
        let has = |d: &Hash| has.get(d).copied().unwrap_or(u8::MAX);
        let last = self.last();
        let at = |least: u8| -> BTreeMap<Hash, u8> {
            self.all.iter().map(|(d, v)| (*d, v.best().max(least).min(last))).collect()
        };
        self.thin = 0;
        let mut found = (0..=last).find_map(|least| Some((at(least), self.place(&at(least), more)?)));
        found = found.or_else(|| Some((at(last), self.place(&at(last), true)?)));
        while found.is_none() && self.thin + 1 < THIN.len() {
            // A picture that is less sharp is better than one that stands still.
            self.thin += 1;
            found = self.place(&at(last), true).map(|p| (at(last), p));
        }
        let (mut levels, mut from) = found.unwrap_or_else(|| {
            let l = at(last);
            let p = self.place_so(&l, &[], true, true).unwrap_or_default();
            (l, p)
        });
        // What is left over goes to some of them. Whoever has the better size keeps it, and more get it only when that is
        // tried, and only if it is a good part of them, because it is one more size to make.
        let mut some: Vec<Hash> = self.all.iter().filter(|(d, v)| levels[*d] > v.best()).map(|(d, _)| *d).collect();
        some.sort_by_key(|d| (has(d), *d));
        // They are not all moved at once, because each of them needs a large picture then.
        let (mut l, mut p, mut n) = (levels.clone(), None, 0);
        let mut new = if more && self.thin == 0 { self.all.len().div_ceil(4) } else { 0 };
        for d in some.iter().filter(|_| self.thin == 0) {
            if has(d) >= levels[d] {
                if new == 0 {
                    break;
                }
                new -= 1;
            }
            l.entry(*d).and_modify(|l| *l -= 1);
            let Some(x) = self.place(&l, more) else {
                l.entry(*d).and_modify(|l| *l += 1);
                break;
            };
            (p, n) = (Some(x), n + 1);
        }
        if let Some(p) = p.filter(|_| n * 4 >= self.all.len()) {
            (levels, from) = (l, p);
        }
        if tracing::enabled!(tracing::Level::DEBUG) {
            let all: Vec<String> = levels
                .iter()
                .map(|(d, l)| {
                    let f = from.get(d).copied().flatten().map_or(String::new(), |f| format!(" from {}", f.short()));
                    format!("{} {l}{f}", d.short())
                })
                .collect();
            tracing::debug!("the stream goes out with {} kbps at most: {}", self.own.can, all.join(", "));
        }
        self.own.load = 0;
        self.lines.values_mut().for_each(|l| l.load = 0);
        let rates: Vec<u32> = (0..=last).map(|l| self.rate(l)).collect();
        for (d, v) in &mut self.all {
            let (l, f) = (levels[d], from.get(d).copied().flatten());
            let line = f.and_then(|f| self.lines.get_mut(&f)).unwrap_or(&mut self.own);
            line.load += rates[usize::from(l)];
            v.from = f;
            if l == v.gets {
                v.next = None;
            } else if l > v.gets || v.gets > last {
                // What they got was too much, or they are new here, so nothing more of that goes out.
                (v.gets, v.next, v.lost) = (l, None, true);
                self.keys[usize::from(l)].0 = true;
            } else if v.next != Some(l) {
                // They go on with what they have until the better one is there.
                v.next = Some(l);
                self.keys[usize::from(l)].0 = true;
            }
        }
    }

    /// Whether someone gets this size or is about to, whether that takes a picture that stands by itself now, and which
    /// formats all of them can play.
    pub fn wants(&mut self, level: u8, now: Instant) -> Option<(bool, u8)> {
        let who = self.all.values().filter(|v| v.gets == level || v.next == Some(level));
        let plays = who.map(|v| v.seat.want.plays).reduce(|a, b| a & b)?;
        let (key, last) = &mut self.keys[usize::from(level)];
        let due = last.is_none_or(|t| now.duration_since(t) >= KEYS);
        Some((due && std::mem::take(key), plays))
    }

    /// A picture is there that was captured `at` this time. Returns to whom this device sends it.
    pub fn picture(&mut self, level: u8, key: bool, at: u32, now: Instant) -> Vec<Copy> {
        let [last, one, two] = &mut self.sent[usize::from(level)];
        if one.is_none_or(|(t, _)| now.duration_since(t) > THERE) {
            (*one, *two) = (*last, *one);
        }
        *last = Some((now, at));
        if key {
            self.keys[usize::from(level)].1 = Some(now);
            for v in self.all.values_mut() {
                if v.next == Some(level) {
                    (v.gets, v.next) = (level, None);
                }
                v.lost &= v.gets != level;
            }
        }
        self.copies(level, false)
    }

    /// Who gets this size right now, and from whom. Those who wait for a picture that stands by itself are left out
    /// unless `all` of them are asked for.
    fn copies(&self, level: u8, all: bool) -> Vec<Copy> {
        let mut under: BTreeMap<Option<Hash>, Vec<Hash>> = BTreeMap::new();
        let gets = |d: &Hash| self.all.get(d).is_some_and(|v| v.gets == level);
        for (d, v) in self.all.iter().filter(|(d, _)| gets(d)) {
            // Whoever is to pass it on may not have this size yet, or any more.
            under.entry(v.from.filter(gets)).or_default().push(*d);
        }
        type Under = BTreeMap<Option<Hash>, Vec<Hash>>;
        fn on(d: &Hash, skip: &dyn Fn(&Hash) -> bool, under: &Under, out: &mut Vec<(Tag, u8)>) {
            for d in under.get(&Some(*d)).into_iter().flatten() {
                let at = out.len();
                out.push((tag(d), 0));
                on(d, skip, under, out);
                let n = out.len() - at - 1;
                if n == 0 && skip(d) {
                    out.pop();
                } else {
                    out[at].1 = n.min(255) as u8;
                }
            }
        }
        let skip = |d: &Hash| !all && self.all[d].lost;
        let mut out = vec![];
        for d in under.get(&None).into_iter().flatten() {
            let mut o = vec![];
            on(d, &skip, &under, &mut o);
            if !skip(d) || !o.is_empty() {
                out.push(Copy { to: *d, via: self.all[d].seat.via, on: o });
            }
        }
        out
    }

    /// Everyone who gets the stream over this device's own line, for the sound that goes with it.
    pub fn sounds(&self) -> Vec<Copy> {
        (0..=self.last()).flat_map(|l| self.copies(l, true)).collect()
    }

    /// Someone who watches can't go on without a picture that stands by itself.
    pub fn broken(&mut self, who: &Tag, now: Instant) {
        let Some(d) = self.all.keys().find(|d| tag(d) == *who).copied() else { return };
        let lately = |v: &Viewer| v.broke.1.is_some_and(|t| now.duration_since(t) < SAME);
        // What doesn't get to whoever passes it on to them is missing here as well.
        let behind = self.all[&d].from.and_then(|f| self.all.get(&f)).is_some_and(lately);
        let v = self.all.get_mut(&d).expect("they are here");
        let (key, last) = &mut self.keys[usize::from(v.gets)];
        if !v.lost && last.is_some_and(|t| now.duration_since(t) <= COMING) {
            return;
        }
        let again = !v.lost && !behind;
        v.lost = true;
        *key = *key || v.may_ask(now);
        if !again {
            return;
        }
        let n = if v.broke.1.is_some_and(|t| now.duration_since(t) < MOVED) { v.broke.0 + 1 } else { 1 };
        v.broke = (n, Some(now));
        if n < BREAKS {
            return;
        }
        // Pictures arrive, but time and again too late to be shown, as on a line that loses a lot.
        v.broke.0 = 0;
        self.spare(&d, now);
        let under: Vec<Hash> = self.all.iter().filter(|(_, v)| v.from == Some(d)).map(|(d, _)| *d).collect();
        self.arrange(false);
        under.iter().for_each(|d| self.miss(d));
    }

    /// Nothing has come to someone for a while, and the last picture they have was captured `at` this time. That may be all
    /// there was, or whoever passes it on to them doesn't do so.
    pub fn nothing(&mut self, who: &Tag, at: Option<u32>, now: Instant) {
        let Some(d) = self.all.keys().find(|d| tag(d) == *who).copied() else { return };
        let v = &self.all[&d];
        let there = |t: &&(Instant, u32)| now.duration_since(t.0) > THERE;
        let Some((_, sent)) = self.sent[usize::from(v.gets)].iter().flatten().find(there) else { return };
        if at.is_some_and(|at| sent.wrapping_sub(at) as i32 <= 0) {
            return;
        }
        tracing::debug!("{} gets nothing from {}", d.short(), v.from.map_or("here".into(), |f| f.short().to_string()));
        if let Some(f) = v.from
            && self.part(f, d, now)
        {
            self.arrange(false);
        }
        if let Some(v) = self.all.get_mut(&d) {
            v.lost = true;
            let key = &mut self.keys[usize::from(v.gets)].0;
            *key = *key || v.may_ask(now);
        }
    }

    /// The line of someone who watches takes less than what they get, so they get a smaller size and pass nothing on:
    /// what doesn't get through to them doesn't get to anyone else from there either.
    fn spare(&mut self, who: &Hash, now: Instant) {
        let last = self.last();
        let Some(v) = self.all.get_mut(who) else { return };
        v.cap = (v.soon() + 1).min(last);
        v.rest = now + v.wait;
        v.wait = (v.wait * 2).min(REST[1]);
        if let Some(l) = self.lines.get_mut(who).filter(|l| l.can > 0) {
            l.fill(0, now);
        }
    }

    /// Pictures come too late to someone, says whoever sends them there: this device, or someone who passes them on.
    /// Those who were left out now need one that stands by itself.
    /// `full` says whether it is the whole line that is slow, if they can tell.
    pub fn late(&mut self, by: Option<&Tag>, who: &Tag, missed: bool, full: Option<bool>, now: Instant) {
        if by.is_some_and(|by| !self.lines.keys().any(|d| tag(d) == *by)) {
            return;
        }
        if let Some(full) = full.filter(|_| now >= self.settle) {
            let line = by.and_then(|by| self.lines.iter_mut().find(|(d, _)| tag(d) == *by).map(|(_, l)| l));
            let line = line.unwrap_or(&mut self.own);
            *(if full { &mut line.full } else { &mut line.fine }) = Some(now);
        }
        for (_, v) in self.all.iter_mut().filter(|(d, _)| tag(d) == *who) {
            if v.from.map(|f| tag(&f)).as_ref() != by {
                continue;
            }
            if missed && v.lost {
                // That is known, and they wait already.
                continue;
            }
            if missed {
                v.lost = true;
                self.keys[usize::from(v.gets)].0 = true;
            }
            if now < self.settle {
                continue;
            }
            let since = v.trouble.filter(|(_, last)| now.duration_since(*last) < SAME).map_or(now, |t| t.0);
            v.trouble = Some((since, now));
            self.last_trouble = Some(now);
        }
    }

    /// Someone who passes the stream on has no way to someone else.
    pub fn no_way(&mut self, by: &Tag, who: &Tag, now: Instant) {
        let pair = self.all.iter().find(|(d, v)| tag(d) == *who && v.from.is_some_and(|f| tag(&f) == *by));
        let Some((d, Some(f))) = pair.map(|(d, v)| (*d, v.from)) else { return };
        self.part(f, d, now);
        self.arrange(false);
        self.miss(&d);
    }

    /// Someone who passes the stream on has no room on their line for someone else.
    pub fn refused(&mut self, by: &Tag, who: &Tag, now: Instant) {
        let pair = self.all.iter().find(|(d, v)| tag(d) == *who && v.from.is_some_and(|f| tag(&f) == *by));
        let Some((d, Some(f))) = pair.map(|(d, v)| (*d, v.from)) else { return };
        let rate = self.rate(self.all[&d].soon());
        let can = self.lines.get(&f).map_or(0, |l| l.load.saturating_sub(rate));
        if let Some(b) = self.tried.take().filter(|b| now.duration_since(b.since) < CALM) {
            // They got it from someone else until just now, so that goes on.
            self.go_back(&b, now, false);
        }
        if let Some(l) = self.lines.get_mut(&f) {
            l.fill(can, now);
        }
        if self.own.is_new() {
            // Its own line may take a little more, and to try that is quicker than to ask one after the other.
            self.own.can = self.own.can.max((self.own.load + rate).min(self.own.start * 5 / 4));
        }
        self.arrange(false);
        self.miss(&d);
    }

    /// The same, says someone who passes the stream on to them.
    pub fn silent_from(&mut self, by: &Tag, who: &Tag, now: Instant) {
        let pair = self.all.iter().find(|(d, v)| tag(d) == *who && v.from.is_some_and(|f| tag(&f) == *by));
        if let Some(d) = pair.map(|(d, _)| *d) {
            self.silent(&d, now);
        }
    }

    /// Room was made on this device's own line, so it takes a moment until things go well again.
    pub fn wait(&mut self, now: Instant) {
        self.settle = now + SETTLE;
        self.all.values_mut().for_each(|v| v.trouble = None);
    }

    /// Nothing gets through to someone any more, so nobody can get anything from them.
    pub fn silent(&mut self, who: &Hash, now: Instant) {
        let Some(l) = self.lines.get_mut(who).filter(|l| l.can > 0) else { return };
        l.fill(0, now);
        let under: Vec<Hash> = self.all.iter().filter(|(_, v)| v.from == Some(*who)).map(|(d, _)| *d).collect();
        if !under.is_empty() {
            self.arrange(false);
            under.iter().for_each(|d| self.miss(d));
        }
    }

    fn miss(&mut self, who: &Hash) {
        if let Some(v) = self.all.get_mut(who) {
            v.lost = true;
            self.keys[usize::from(v.gets)].0 = true;
        }
    }

    /// Looks at who has trouble and why, or whether more can be tried. This is to be called many times a second.
    pub fn look(&mut self, now: Instant) {
        if now.duration_since(self.looked) < Duration::from_millis(50) {
            return;
        }
        self.looked = now;
        self.apart.values_mut().for_each(|a| a.now &= a.until > now);
        let has = |v: &Viewer| v.trouble.filter(|(_, last)| now.duration_since(*last) < SAME);
        // What was just tried is the reason, so there is nothing to find out.
        let wait =
            if self.tried.as_ref().is_some_and(|b| now.duration_since(b.since) < CALM) { Duration::ZERO } else { LOOK };
        if self.all.values().filter_map(has).any(|(since, _)| now.duration_since(since) >= wait) {
            self.solve(now);
        } else if self.last_trouble.is_none_or(|t| now.duration_since(t) > CALM) && now >= self.settle {
            self.try_more(now);
        }
    }

    fn solve(&mut self, now: Instant) {
        if let Some(b) = self.tried.take().filter(|b| now.duration_since(b.since) < MOVED) {
            self.go_back(&b, now, true);
            return;
        }
        let mut ways: BTreeMap<Option<Hash>, (usize, Vec<Hash>)> = BTreeMap::new();
        for (d, v) in &self.all {
            let w = ways.entry(v.from).or_default();
            w.0 += 1;
            if v.trouble.is_some_and(|(_, last)| now.duration_since(last) < SAME) {
                w.1.push(*d);
            }
        }
        let less = self.rates.last().copied().unwrap_or(0) * THIN[THIN.len() - 1] / 100;
        // What comes late to someone also goes on late from there, which says nothing about their own line.
        let behind = |from: &Option<Hash>| {
            let mut at = *from;
            while let Some(d) = at {
                let v = &self.all[&d];
                if v.trouble.is_some_and(|(_, last)| now.duration_since(last) < SAME) {
                    return true;
                }
                at = v.from;
            }
            false
        };
        ways.retain(|from, _| !behind(from));
        for (from, (all, bad)) in ways.into_iter().filter(|(_, (_, bad))| !bad.is_empty()) {
            tracing::debug!(
                "{} of {all} get it late from {}",
                bad.len(),
                from.map_or("here".into(), |f| f.short().to_string())
            );
            let line = from.as_ref().and_then(|f| self.lines.get_mut(f)).unwrap_or(&mut self.own);
            let lately = |t: Option<Instant>| t.is_some_and(|t| now.duration_since(t) < SAME);
            let is_full = lately(line.full) || !lately(line.fine) && mostly(all, bad.len());
            if is_full {
                // The first time nobody knows how far off it is.
                let part = if line.is_new() { 3 } else { 4 };
                line.fill((line.load * part / 5).max(less), now);
                continue;
            }
            let again = |d: &Hash| self.all[d].moved.is_some_and(|t| now.duration_since(t) < MOVED);
            let bad: Vec<Hash> = match from {
                // It may be the way between the two of them, so someone else tries it first.
                Some(f) => {
                    let known: Vec<Hash> = bad.iter().filter(|d| again(d)).copied().collect();
                    bad.into_iter().filter(|d| !self.part(f, *d, now) || known.contains(d)).collect()
                }
                None => bad,
            };
            for d in &bad {
                self.spare(d, now);
            }
        }
        for v in self.all.values_mut() {
            if v.trouble.take().is_some() && v.from.is_some() {
                v.moved = Some(now);
            }
        }
        self.settle = now + SETTLE;
        self.arrange(false);
    }

    /// It was too much, so everything is as before. `long` says that it takes longer until more is tried again.
    fn go_back(&mut self, b: &Before, now: Instant, long: bool) {
        tracing::debug!("that was too much");
        self.own.can = b.own;
        for (d, l) in &mut self.lines {
            l.can = b.lines.get(d).copied().unwrap_or(l.can);
        }
        for (d, v) in &mut self.all {
            if let Some((from, cap, _)) = b.all.get(d) {
                (v.from, v.cap) = (*from, *cap);
            }
            v.trouble = None;
            if b.whom == Some(*d) {
                v.rest = now + v.wait;
                v.wait = (v.wait * 2).min(REST[1]);
            }
        }
        if b.whom.is_none() {
            self.hold = (now + self.hold.1, (self.hold.1 * if long { 2 } else { 1 }).min(REST[1]));
        }
        self.settle = now + SETTLE;
        self.arrange_from(&b.all.iter().map(|(d, x)| (*d, x.2)).collect(), false);
    }

    fn try_more(&mut self, now: Instant) {
        if self.tried.as_ref().is_some_and(|b| now.duration_since(b.since) < CALM) {
            return;
        }
        let mut before = Before {
            since: now,
            whom: None,
            own: self.own.sure(),
            lines: self.lines.iter().map(|(d, l)| (*d, l.sure())).collect(),
            all: self.all.iter().map(|(d, v)| (*d, (v.from, v.cap, v.soon()))).collect(),
        };
        // One thing at a time, so that it is clear what went wrong if something does.
        if let Some((d, v)) = self.all.iter_mut().find(|(_, v)| v.cap > v.seat.want.level && now >= v.rest) {
            v.cap -= 1;
            before.whom = Some(*d);
        } else if now >= self.hold.0 && (self.thin > 0 || self.all.values().any(|v| v.soon() > v.best())) {
            let lines = std::iter::once(&mut self.own).chain(self.lines.values_mut());
            let mut any = false;
            for l in lines.filter(|l| now >= l.rest && (l.can == 0 || l.load >= l.can / 2)) {
                (l.can, any) = ((l.can + l.can / 4).max(THEIRS / 2), true);
            }
            if !any {
                return;
            }
        } else {
            return;
        }
        self.tried = Some(before);
        self.last_trouble = None;
        self.arrange(true);
    }

    /// Whether this device's own line can't take all that is asked of it.
    pub fn is_full(&self) -> bool {
        self.thin > 0 || self.all.values().any(|v| v.from.is_some() || v.soon() > v.best())
    }
}

/// What this device's own stream does to its line.
#[derive(Clone, Copy, Debug, Default)]
pub struct Own {
    /// How much it takes, in kbps.
    pub load: u32,
    /// The line can't take all that is asked of it.
    pub full: bool,
}

/// How much of something goes out.
struct Count {
    since: Instant,
    bytes: u64,
    /// How much it was in the last stretch of time, in kbps.
    last: u32,
}

impl Count {
    const TIME: Duration = Duration::from_secs(2);

    fn new(now: Instant) -> Self {
        Self { since: now, bytes: 0, last: 0 }
    }

    /// Counts these as well. Returns how much it is for sure, in kbps.
    fn add(&mut self, bytes: usize, now: Instant) -> u32 {
        let kbps =
            |bytes: u64, time: Duration| (bytes * 8 / (time.as_millis() as u64).max(1)).min(u32::MAX.into()) as u32;
        let time = now.duration_since(self.since);
        if time >= Self::TIME {
            *self = Self { since: now, bytes: 0, last: kbps(self.bytes, time) };
        }
        self.bytes += bytes as u64;
        self.last.max(kbps(self.bytes, Self::TIME))
    }
}

/// How much the voices take that this device passes on for others. They always go out, and what else it does for others gets
/// what they leave of its limit. That is the most they took lately, so that nothing else comes and goes with every word.
pub struct Voices {
    count: Count,
    most: [u32; 2],
    turn: Instant,
}

impl Voices {
    const TURN: Duration = Duration::from_secs(10);
    /// What the network puts around each packet, which is a good part of a small one.
    const HEAD: usize = 50;

    pub fn new(now: Instant) -> Self {
        Self { count: Count::new(now), most: [0; 2], turn: now }
    }

    pub fn add(&mut self, bytes: usize, now: Instant) {
        let kbps = self.count.add(bytes + Self::HEAD, now);
        self.kbps(now);
        self.most[0] = self.most[0].max(kbps);
    }

    pub fn kbps(&mut self, now: Instant) -> u32 {
        let time = now.duration_since(self.turn);
        if time >= Self::TURN {
            (self.most, self.turn) = ([0, if time < Self::TURN * 2 { self.most[0] } else { 0 }], now);
        }
        self.most[0].max(self.most[1])
    }
}

/// How much of a limit is left for streams beside the voices and what the relay on this device carries. The relay can't tell
/// what is a voice, so it keeps up to half of it.
pub fn left(most: u32, voices: u32, relayed: u32) -> u32 {
    // The network needs a little more than what is counted.
    (most / 16 * 15).saturating_sub(voices).saturating_sub(relayed.min(most / 2))
}

/// What this device passes on for others. It only takes on what its line can carry, and says so when that is too much.
pub struct Passing {
    line: Line,
    /// Whose stream goes to whom, how much that takes, when that was last the case, and which of them came first.
    all: HashMap<(Tag, Hash), (u32, Instant, u64)>,
    /// What really went out, for pictures and for sound.
    pictures: HashMap<(Tag, Hash), Count>,
    sounds: HashMap<(Tag, Hash), Count>,
    /// What goes from one to another who have no other way to each other.
    carried: HashMap<(Tag, Hash), Count>,
    count: u64,
    told: HashMap<(Tag, Tag), Instant>,
    /// How much longer than ever packets take right now, on average, and when that was looked at.
    delay: Option<(Duration, Instant)>,
    /// The least that this was, in this stretch of time and in the one before.
    least: [Option<Duration>; 2],
    turn: Instant,
    felt: Option<Instant>,
}

impl Passing {
    /// `known` is the most that this device has sent without trouble so far, in kbps.
    pub fn new(known: u32, now: Instant) -> Self {
        Self {
            line: Line::new((known / 2).max(THEIRS), now),
            all: HashMap::new(),
            pictures: HashMap::new(),
            sounds: HashMap::new(),
            carried: HashMap::new(),
            count: 0,
            told: HashMap::new(),
            delay: None,
            least: [None; 2],
            turn: now,
            felt: None,
        }
    }

    /// How much the streams take that are passed on, in kbps.
    pub fn load(&mut self, now: Instant) -> u32 {
        self.all.retain(|_, (_, last, _)| now.duration_since(*last) < Duration::from_secs(1));
        for all in [&mut self.pictures, &mut self.sounds, &mut self.carried] {
            all.retain(|_, c| now.duration_since(c.since) < Count::TIME * 2);
        }
        let sounds = self.sounds.values().chain(self.carried.values()).map(|c| c.last).fold(0, u32::saturating_add);
        self.all.values().map(|x| x.0).fold(sounds, u32::saturating_add)
    }

    /// Whether someone gets a piece of a stream's sound from here, which is this long.
    pub fn takes_sound(&mut self, what: (Tag, Hash), bytes: usize, most: Option<u32>, now: Instant) -> bool {
        let is_new = !self.sounds.contains_key(&what);
        if is_new && most.is_some_and(|m| self.load(now).saturating_add(SOUND / 4) > m) {
            return false;
        }
        self.sounds.entry(what).or_insert_with(|| Count::new(now)).add(bytes, now) <= SOUND
    }

    /// Whether a picture that is this long goes from one to another who have no other way to each other.
    pub fn carries(&mut self, what: (Tag, Hash), bytes: usize, most: Option<u32>, now: Instant) -> bool {
        let others = self.load(now).saturating_sub(self.carried.get(&what).map_or(0, |c| c.last));
        let real = self.carried.entry(what).or_insert_with(|| Count::new(now)).add(bytes, now);
        // The first ones are large, and what comes in the next moments shows how much it is.
        real <= CARRIED && most.is_none_or(|m| others.saturating_add(real) <= m.saturating_add(FIRST.min(m)))
    }

    /// Whether someone gets a picture from here that is this long, of a stream that takes `rate` as whoever shares it says,
    /// with `own` going out for this device's own stream and `most` that may go to passing things on.
    pub fn takes(
        &mut self,
        what: (Tag, Hash),
        (rate, bytes): (u32, usize),
        own: Own,
        most: Option<u32>,
        now: Instant,
    ) -> bool {
        // A stream isn't always the same, and one that began just now has a large picture in front. What is more than that
        // counts, whatever they say.
        let real = self.pictures.entry(what).or_insert_with(|| Count::new(now)).add(bytes, now);
        let rate = if real > (rate / 4).saturating_mul(5).saturating_add(FIRST) { real } else { rate };
        if own.full {
            // The others already help out with this device's own stream.
            self.all.remove(&what);
            return false;
        }
        let own = own.load;
        if own > 0 && self.line.full.is_none() {
            // Its own stream gets through well, so there is some room beside it.
            self.line.can = self.line.can.max(own + THEIRS / 2);
        }
        let before = self.all.get(&what).map_or(0, |x| x.0);
        let all = self.load(now).saturating_sub(self.all.get(&what).map_or(0, |x| x.0)).saturating_add(rate);
        let is_new = before == 0 || !self.all.contains_key(&what);
        if !is_new && most.is_some_and(|m| all > m) {
            // Something more important needs a part of it by now.
            self.all.remove(&what);
            return false;
        }
        if is_new || rate > before {
            // Now and then it tries whether the line takes one more by now.
            let more = rate.max(self.line.can / 4).min(self.line.can.max(THEIRS));
            let can = self.line.can + if now >= self.line.rest { more } else { 0 };
            if all.saturating_add(own) > can || most.is_some_and(|m| all > m) {
                self.all.remove(&what);
                tracing::debug!(
                    "no room for {rate} kbps beside {}, the line takes {}",
                    all - rate + own,
                    self.line.can
                );
                return false;
            }
            if all + own > self.line.can {
                (self.line.can, self.line.rest) = (all + own, now + CALM);
            }
        }
        self.count += 1;
        let place = if is_new { self.count } else { self.all[&what].2 };
        self.all.insert(what, (rate, now, place));
        true
    }

    /// What someone gets from here right now, for `set_back`.
    pub fn now(&self, what: (Tag, Hash)) -> Option<(u32, Instant, u64)> {
        self.all.get(&what).copied()
    }

    /// Goes back to how it was before something that came from the wrong hands was refused.
    pub fn set_back(&mut self, what: (Tag, Hash), was: Option<(u32, Instant, u64)>) {
        match was {
            Some(x) => _ = self.all.insert(what, x),
            None => _ = self.all.remove(&what),
        }
    }

    /// Whether it is time to say again that there is no room for someone.
    pub fn may_tell(&mut self, what: (Tag, Tag), now: Instant) -> bool {
        self.told.retain(|_, t| now.duration_since(*t) < COMING);
        let yes = !self.told.contains_key(&what);
        if yes {
            self.told.insert(what, now);
        }
        yes
    }

    /// Takes in how much longer than ever packets take right now. Returns what doesn't go out any more from now on, because
    /// whoever sits here would soon notice it.
    pub fn feel(&mut self, delay: Duration, own: u32, now: Instant) -> Vec<(Tag, Hash)> {
        let (before, last) = self.delay.unwrap_or((delay, now));
        let part = (now.duration_since(last).as_secs_f64() / 0.2).min(1.0);
        let delay = before.mul_f64(1.0 - part) + delay.mul_f64(part);
        self.delay = Some((delay, now));
        if now.duration_since(self.turn) > Duration::from_secs(20) {
            (self.least, self.turn) = ([None, self.least[0]], now);
        }
        self.least[0] = Some(self.least[0].map_or(delay, |l| l.min(delay)));
        let least = self.least.iter().flatten().min().copied().unwrap_or(delay);
        self.felt = self.felt.or(Some(now)).filter(|_| delay > least + FELT[0]);
        if self.felt.is_none_or(|t| now.duration_since(t) < FELT[1]) {
            return vec![];
        }
        self.felt = None;
        tracing::debug!("everything takes {delay:?} instead of {least:?}");
        self.full(own, now)
    }

    /// The line is full. Returns what doesn't go out any more from now on.
    pub fn full(&mut self, own: u32, now: Instant) -> Vec<(Tag, Hash)> {
        let mut load = self.load(now) + own;
        if self.all.is_empty() || self.line.full.is_some_and(|t| now.duration_since(t) < SETTLE) {
            return vec![];
        }
        self.line.full = Some(now);
        self.line.fill(load * 4 / 5, now);
        let mut last: Vec<_> = self.all.iter().map(|(what, x)| (x.2, *what, x.0)).collect();
        last.sort_by_key(|x| std::cmp::Reverse(x.0));
        let mut out = vec![];
        for (_, what, rate) in last {
            if load <= self.line.can {
                break;
            }
            load -= rate;
            self.all.remove(&what);
            self.told.insert((what.0, tag(&what.1)), now);
            out.push(what);
        }
        tracing::debug!("{} don't get anything from here any more, the line takes {} kbps", out.len(), self.line.can);
        out
    }
}

/// Splits the list of whom to pass something on to: each of the next ones, with their own part of the list.
pub fn next_hands(on: &[(Tag, u8)]) -> Vec<(Tag, &[(Tag, u8)])> {
    let (mut out, mut i) = (vec![], 0);
    while let Some((d, n)) = on.get(i) {
        let end = (i + 1 + usize::from(*n)).min(on.len());
        out.push((*d, &on[i + 1..end]));
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 3] = [8000, 3000, 700];

    fn who(i: u8) -> Hash {
        let mut h = [i; 48];
        h[0] = i.wrapping_mul(37);
        Hash(h)
    }

    fn seat(level: u8, helps: bool) -> Seat {
        Seat { want: Want { level, plays: 1 }, via: None, helps }
    }

    fn spread(seats: &BTreeMap<Hash, Seat>, now: Instant) -> Spread {
        let mut s = Spread::new(who(0), 0, now);
        s.set(seats, &RATES, now);
        s
    }

    /// Everyone who gets a picture of any size, with whoever sends it to them.
    fn ways(s: &mut Spread, now: Instant) -> Vec<(Option<Tag>, Tag, u8)> {
        fn on(from: Tag, list: &[(Tag, u8)], level: u8, out: &mut Vec<(Option<Tag>, Tag, u8)>) {
            for (d, rest) in next_hands(list) {
                out.push((Some(from), d, level));
                on(d, rest, level, out);
            }
        }
        let mut out = vec![];
        for level in 0..=s.last() {
            for c in s.picture(level, true, 0, now) {
                out.push((None, tag(&c.to), level));
                on(tag(&c.to), &c.on, level, &mut out);
            }
        }
        out
    }

    #[test]
    fn everyone_gets_it_once() {
        let now = Instant::now();
        for n in [1, 2, 5, 10, 40, 100] {
            // Every fourth of them passes nothing on.
            let seats = (1..=n).map(|i| (who(i), seat(0, i % 4 != 0))).collect();
            let mut s = spread(&seats, now);
            let all = ways(&mut s, now);
            let mut got: Vec<Tag> = all.iter().map(|x| x.1).collect();
            got.sort_unstable();
            got.dedup();
            assert_eq!((got.len(), all.len()), (usize::from(n), usize::from(n)));
            for (from, ..) in &all {
                let may = |t: &Tag| seats.iter().any(|(d, s)| tag(d) == *t && s.helps);
                assert!(from.as_ref().is_none_or(may), "they don't want to pass things on");
            }
            let direct: u32 = all.iter().filter(|x| x.0.is_none()).map(|x| s.rate(x.2)).sum();
            assert!(direct <= OWN, "{direct} kbps to {n}");
        }
    }

    #[test]
    fn whoever_is_gone_is_in_no_list() {
        let now = Instant::now();
        let mut seats: BTreeMap<_, _> = (1..=30).map(|i| (who(i), seat(0, true))).collect();
        let mut s = spread(&seats, now);
        for i in 1..=30 {
            seats.remove(&who(i));
            s.set(&seats, &RATES, now);
            let all = ways(&mut s, now);
            assert_eq!(all.len(), seats.len());
            assert!(all.iter().all(|(from, d, _)| *d != tag(&who(i)) && *from != Some(tag(&who(i)))));
        }
    }

    #[test]
    fn nobody_helps() {
        let now = Instant::now();
        let mut s = spread(&(1..=15).map(|i| (who(i), seat(0, false))).collect(), now);
        // All of them get the smallest size straight from here.
        assert!(ways(&mut s, now).iter().all(|(from, _, level)| from.is_none() && *level == 2));
        // And when even that doesn't fit, it gets less sharp.
        let mut s = spread(&(1..=22).map(|i| (who(i), seat(0, false))).collect(), now);
        assert_eq!((s.less(2), ways(&mut s, now).len()), (40, 22));
        assert_eq!(s.less(0), 0);
    }

    #[test]
    fn someone_says_no() {
        let now = Instant::now();
        let mut s = spread(&(1..=10).map(|i| (who(i), seat(1, true))).collect(), now);
        let (from, d) = ways(&mut s, now).iter().find_map(|(f, d, _)| Some(((*f)?, *d))).expect("they pass it on");
        s.refused(&from, &d, now);
        let all = ways(&mut s, now);
        assert_eq!(all.len(), 10);
        assert!(!all.iter().any(|x| x.0 == Some(from) && x.1 == d));
        // Someone without a way to someone else isn't asked for it again.
        let (from, d) = all.iter().find_map(|(f, d, _)| Some(((*f)?, *d))).expect("they pass it on");
        s.no_way(&from, &d, now);
        assert!(!ways(&mut s, now).iter().any(|x| x.0 == Some(from) && x.1 == d));
    }

    #[test]
    fn a_line_takes_only_so_much() {
        let (now, none) = (Instant::now(), Own::default());
        let to = |i| (tag(&who(0)), who(i));
        let mut p = Passing::new(0, now);
        assert!(p.takes(to(1), (3000, 0), none, None, now));
        assert!(p.takes(to(2), (700, 0), none, None, now));
        // It tries once whether there is more, but not again right after.
        assert!(p.takes(to(3), (3000, 0), none, None, now));
        assert!(!p.takes(to(4), (3000, 0), none, None, now));
        // Those who came last go first.
        let out = p.full(0, now);
        assert_eq!(out, [to(3)]);
        assert!(!p.takes(to(3), (3000, 0), none, None, now));
        assert!(p.takes(to(1), (3000, 0), none, None, now));

        // What the settings say counts, whatever the line could do.
        let mut p = Passing::new(100_000, now);
        assert!(p.takes(to(1), (3000, 0), none, Some(4000), now));
        assert!(!p.takes(to(2), (3000, 0), none, Some(4000), now));
        // And whoever can't even send their own stream to everyone passes on nothing.
        let own = Own { load: 5000, full: true };
        assert!(!p.takes(to(1), (700, 0), own, None, now));
    }

    #[test]
    fn they_stop_before_it_is_felt() {
        let start = Instant::now();
        let what = (tag(&who(0)), who(1));
        let mut p = Passing::new(0, start);
        let mut at = |ms: u64, delay: u64| {
            let now = start + Duration::from_millis(ms);
            p.takes(what, (700, 0), Own::default(), None, now);
            p.feel(Duration::from_millis(delay), 0, now)
        };
        // A line that is always slow is none that is full, and a short pause is none either.
        assert!((0..100).all(|i| at(i * 20, 60).is_empty()));
        assert!((100..105).all(|i| at(i * 20, 90).is_empty()));
        assert!((105..200).all(|i| at(i * 20, 60).is_empty()));
        // But when everything takes longer for a while, they stop.
        let i = (200..300).find(|i| !at(i * 20, 95).is_empty()).expect("it is noticed");
        assert!((i - 200) * 20 < 600, "after {} ms", (i - 200) * 20);
    }

    /// Voices come first, and streams get what is left.
    #[test]
    fn a_limit_counts_for_everything() {
        let mut now = Instant::now();
        let mut v = Voices::new(now);
        let mut p = Passing::new(100_000, now);
        let mut run = |v: &mut Voices, p: &mut Passing, voices: u32, relayed: u32| {
            let mut got = [0; 3];
            for _ in 0..500 {
                now += Duration::from_millis(20);
                (0..voices).for_each(|_| v.add(200, now));
                for (i, n) in got.iter_mut().enumerate() {
                    let most = left(5000, v.kbps(now), relayed);
                    *n += u32::from(p.takes(
                        ([1; 8], who(i as u8)),
                        (1500, 1500 / 8 * 20),
                        Own::default(),
                        Some(most),
                        now,
                    ));
                }
            }
            got.iter().filter(|n| **n > 400).count()
        };
        assert_eq!(run(&mut v, &mut p, 1, 0), 3);
        // Ten voices take 1000 kbps.
        assert_eq!(run(&mut v, &mut p, 10, 0), 2);
        assert_eq!(run(&mut v, &mut p, 10, 2000), 1);
        assert_eq!(run(&mut v, &mut p, 50, 0), 0);
        // Those who were silent for a while leave their part to the streams again.
        run(&mut v, &mut p, 0, 0);
        run(&mut v, &mut p, 0, 0);
        assert_eq!(run(&mut v, &mut p, 0, 0), 3);
    }

    #[test]
    fn what_goes_out_counts() {
        let start = Instant::now();
        let to = |i| (tag(&who(0)), who(i));
        // They say that it is little, but it isn't.
        let mut p = Passing::new(100_000, start);
        let went = (0..200).filter(|i| {
            p.takes(to(1), (1, 100_000), Own::default(), Some(4000), start + Duration::from_millis(i * 10))
        });
        assert!(went.count() * 800 < 4000 * 3, "more than the settings allow");
        let mut p = Passing::new(0, start);
        assert!(!p.takes(to(1), (1, 16 << 20), Own::default(), None, start));
        // A usual stream with a large picture now and then is what it says it is.
        let mut p = Passing::new(0, start);
        for i in 0..600 {
            let bytes = if i % 120 == 0 { 38_000 } else { 6_300 };
            assert!(p.takes(to(1), (3041, bytes), Own::default(), Some(3500), start + Duration::from_millis(i * 16)));
        }
        // The same goes for sound.
        let sound = |bytes| {
            let mut p = Passing::new(0, start);
            (0..500).filter(|i| p.takes_sound(to(1), bytes, None, start + Duration::from_millis(i * 10))).count()
        };
        assert_eq!(sound(300), 500);
        assert!(sound(1200) < 250);
    }

    #[test]
    fn nobody_waits_forever() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut s = spread(&(1..=10).map(|i| (who(i), seat(1, true))).collect(), start);
        let find =
            |s: &mut Spread, now| ways(s, now).iter().find_map(|(f, d, _)| Some(((*f)?, *d))).expect("they pass it on");
        let (from, d) = find(&mut s, start);
        // They have the last one, or it is on its way.
        s.nothing(&d, Some(0), at(1500));
        s.nothing(&d, None, at(500));
        assert!(ways(&mut s, start).iter().any(|x| x.0 == Some(from) && x.1 == d));
        s.nothing(&d, None, at(1500));
        let gets = |s: &mut Spread, now| ways(s, now).iter().any(|x| x.0 == Some(from) && x.1 == d);
        assert!(!gets(&mut s, at(1500)));
        // The two of them aren't kept apart forever.
        let f = who((1..=10).find(|i| tag(&who(*i)) == from).unwrap());
        let d = who((1..=10).find(|i| tag(&who(*i)) == d).unwrap());
        assert!(s.is_apart(&f, &d));
        s.look(at(30_000));
        assert!(!s.is_apart(&f, &d));
    }

    #[test]
    fn one_whom_only_this_device_reaches() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let sizes = |s: &mut Spread, now| {
            let all = ways(s, now);
            (all.len(), all.iter().filter(|x| x.2 == 1).count())
        };
        for n in [6u8, 10, 20] {
            for alone in 1..=n {
                let d = tag(&who(alone));
                let mut s = spread(&(1..=n).map(|i| (who(i), seat(1, true))).collect(), start);
                let before = sizes(&mut s, start);
                for i in 0.. {
                    assert!(i < 100, "it goes on and on");
                    let Some(f) = ways(&mut s, start).iter().find(|x| x.1 == d).and_then(|x| x.0) else { break };
                    s.no_way(&f, &d, start);
                }
                assert_eq!(sizes(&mut s, start), before, "nobody else gets less because of number {alone} of {n}");
            }
        }
        // The same goes for someone who says all the time that nothing comes.
        let mut s = spread(&(1..=10).map(|i| (who(i), seat(1, true))).collect(), start);
        let before = sizes(&mut s, start);
        for i in 0..40 {
            s.nothing(&tag(&who(7)), None, at(1500 + i * 10));
        }
        assert_eq!(sizes(&mut s, at(2000)), before);
    }

    #[test]
    fn lists_stay_short() {
        let now = Instant::now();
        let all: Vec<Hash> = (0..2000u32)
            .map(|i| {
                let mut h = [1; 48];
                h[..4].copy_from_slice(&i.wrapping_mul(0x9e37_79b9).to_be_bytes());
                Hash(h)
            })
            .collect();
        let mut s = Spread::new(who(0), 0, now);
        s.set(&all.iter().map(|d| (*d, seat(2, true))).collect(), &RATES, now);
        for d in &all {
            s.lines.get_mut(d).unwrap().can = 1_000_000;
        }
        s.arrange(true);
        for c in s.picture(2, true, 0, now) {
            assert!(c.on.len() <= UNDER as usize, "{}", c.on.len());
            assert_eq!(next_hands(&c.on).iter().map(|(_, on)| on.len() + 1).sum::<usize>(), c.on.len());
        }
    }
}
