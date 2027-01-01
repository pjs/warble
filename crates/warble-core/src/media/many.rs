// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Many people who watch many streams, all in one place and without a network. Lines are queues that take the time that
//! a line would, so this shows within moments what a hundred viewers would see.

use super::*;
use crate::spread::Seat;
use crate::wire::Want;

/// What a stream of 1080p at 60 pictures a second, 720p at 60 and 480p at 30 takes, in kbps.
const RATES: [u32; LEVELS] = [8709, 3041, 676];
/// How much larger a picture is that stands by itself.
const WHOLE: u32 = 6;

/// Someone's line, with kbps and milliseconds.
#[derive(Clone, Copy)]
struct Person {
    up: u32,
    down: u32,
    ms: u32,
    jitter: u32,
    /// How many of a thousand packets get lost.
    loss: u32,
    /// Until when the line is taken, in microseconds.
    busy: [u64; 2],
    gone: bool,
    helps: bool,
    /// They say that they pass it on, and don't.
    lies: bool,
}

fn line(up: u32, down: u32) -> Person {
    Person { up, down, ms: 10, jitter: 2, loss: 0, busy: [0; 2], gone: false, helps: true, lies: false }
}

#[derive(Clone, Copy)]
struct Picture {
    level: u8,
    seq: u32,
    key: bool,
    at: u64,
    size: u32,
}

type On = Vec<(Tag, u8)>;

enum Event {
    Tick(usize),
    /// It comes to the line of whoever gets it, and has until `end` to get through.
    Lands {
        show: usize,
        lane: (usize, usize),
        n: u64,
        p: Picture,
        on: On,
        end: u64,
    },
    Comes {
        show: usize,
        to: usize,
        p: Picture,
        on: On,
    },
    Done {
        show: usize,
        lane: (usize, usize),
        n: u64,
        there: bool,
        key: bool,
    },
    Key {
        show: usize,
        who: usize,
    },
    Late {
        show: usize,
        by: usize,
        who: Tag,
        how: How,
        full: Option<bool>,
    },
    /// The call notices who is gone.
    Seats,
    /// Someone looks whether anything has come lately.
    Look(usize),
    Nothing {
        show: usize,
        who: usize,
        at: Option<u32>,
    },
}

struct Shown {
    by: usize,
    spread: Spread,
    /// Whoever watches it, with the best size they want.
    watch: BTreeMap<usize, u8>,
    lanes: HashMap<(usize, usize), Going>,
    orders: HashMap<usize, Order>,
    seq: [u32; LEVELS],
    was: [bool; LEVELS],
    tick: u64,
}

impl Shown {
    /// Someone doesn't pass it on to someone else any more.
    fn lost(&mut self, from: usize, to: &Hash) {
        self.lanes.iter_mut().filter(|((f, d), _)| *f == from && who(*d) == *to).for_each(|(_, g)| g.lost = true);
    }
}

/// What came of one stream for one of them.
#[derive(Clone, Default)]
struct Seen {
    first: Option<u64>,
    last: u64,
    n: u32,
    levels: [u32; LEVELS],
    still: u64,
    worst: u64,
    late: Vec<u64>,
}

struct World {
    start: Instant,
    now: u64,
    count: u64,
    events: BTreeMap<(u64, u64), Event>,
    people: Vec<Person>,
    passing: Vec<Passing>,
    shows: Vec<Shown>,
    seen: BTreeMap<(usize, usize), Seen>,
    sent: Vec<u64>,
    /// For how long each line made everything wait for more than 30 ms, and when that was looked at last.
    felt: Vec<u64>,
    looked: u64,
    dice: u64,
}

fn who(i: usize) -> Hash {
    let mut h = [0; 48];
    // They aren't in order, as in a real call.
    h[..8].copy_from_slice(&(i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
    h[8] = i as u8;
    Hash(h)
}

const MS: u64 = 1000;
const SEC: u64 = 1_000_000;

impl World {
    fn new(people: Vec<Person>, dice: u64) -> Self {
        let sent = vec![0; people.len()];
        let start = Instant::now();
        Self {
            start,
            now: 0,
            count: 0,
            events: BTreeMap::new(),
            passing: people.iter().map(|_| Passing::new(0, start)).collect(),
            people,
            shows: vec![],
            seen: BTreeMap::new(),
            felt: sent.clone(),
            looked: 0,
            sent,
            dice: dice.wrapping_mul(77) + 1,
        }
    }

    fn time(&self) -> Instant {
        self.start + Duration::from_micros(self.now)
    }

    fn roll(&mut self, n: u64) -> u64 {
        self.dice = self.dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.dice >> 33) % n.max(1)
    }

    fn at(&mut self, t: u64, e: Event) {
        self.count += 1;
        self.events.insert((t, self.count), e);
    }

    fn find(&self, t: &Tag) -> usize {
        (0..self.people.len()).find(|i| tag(&who(*i)) == *t).expect("they are all here")
    }

    fn show(&mut self, by: usize, watch: impl IntoIterator<Item = usize>, level: u8) {
        self.shows.push(Shown {
            by,
            spread: Spread::new(who(by), 0, self.time()),
            watch: watch.into_iter().filter(|w| *w != by).map(|w| (w, level)).collect(),
            lanes: HashMap::new(),
            orders: HashMap::new(),
            seq: [0; LEVELS],
            was: [false; LEVELS],
            tick: 0,
        });
        let s = self.shows.len() - 1;
        self.seats();
        let t = self.now + self.count % 16 * MS;
        self.at(t, Event::Tick(s));
        self.at(t, Event::Look(s));
    }

    fn look(&mut self, show: usize) {
        let (now, by) = (self.time(), self.shows[show].by);
        let watch: Vec<usize> = self.shows[show].watch.keys().copied().collect();
        for i in watch {
            let o = self.shows[show].orders.entry(i).or_default();
            if o.is_quiet(now) {
                let at = o.last.map(|(_, at)| at);
                let t = self.now + self.queue(i, 0) + self.way(i, by);
                self.at(t, Event::Nothing { show, who: i, at });
            }
        }
        self.at(self.now + SEC, Event::Look(show));
    }

    fn seats(&mut self) {
        let now = self.time();
        for s in &mut self.shows {
            let seat =
                |i: usize, level: u8| Seat { want: Want { level, plays: 0 }, via: None, helps: self.people[i].helps };
            let all = s.watch.iter().filter(|(i, _)| !self.people[**i].gone);
            s.spread.set(&all.map(|(i, l)| (who(*i), seat(*i, *l))).collect(), &RATES, now);
        }
    }

    fn watch(&mut self, show: usize, i: usize, yes: bool) {
        if yes {
            self.shows[show].watch.insert(i, 0);
            self.seen.entry((show, i)).or_default().last = self.now;
        } else {
            self.shows[show].watch.remove(&i);
            self.shows[show].orders.remove(&i);
        }
        let t = self.now + 30 * MS;
        self.at(t, Event::Seats);
    }

    fn leave(&mut self, i: usize, known: u64) {
        self.people[i].gone = true;
        self.at(self.now + known, Event::Seats);
    }

    /// How long something waits before it goes out or comes in, in microseconds.
    fn queue(&self, i: usize, way: usize) -> u64 {
        self.people[i].busy[way].saturating_sub(self.now)
    }

    fn way(&mut self, a: usize, b: usize) -> u64 {
        let (a, b) = (self.people[a], self.people[b]);
        u64::from(a.ms + b.ms) * MS + self.roll(u64::from(a.jitter + b.jitter) * MS)
    }

    /// Sends one picture. It is all there once the last bit has come through both lines.
    fn send(&mut self, show: usize, from: usize, to: usize, p: Picture, on: On) {
        let now = self.time();
        let g = self.shows[show].lanes.entry((from, to)).or_default();
        let Some(n) = g.begin(p.key, now) else { return };
        let (lane, key, patient) = ((from, to), p.key, (patience(p.key) + g.usual()).as_micros() as u64);
        let given_up = Event::Done { show, lane, n, there: false, key };
        if self.people[to].gone || self.queue(from, 0) + self.queue(to, 1) > patient {
            self.at(self.now + patient, given_up);
            return;
        }
        let bits = u64::from(p.size) * 8 * 1000;
        self.sent[from] += u64::from(p.size);
        let out = self.now.max(self.people[from].busy[0]) + bits / u64::from(self.people[from].up);
        self.people[from].busy[0] = out;
        let mut t = out + self.way(from, to);
        // What gets lost is sent again a little later.
        let odds = u64::from(self.people[from].loss + self.people[to].loss) * u64::from(p.size / 1200 + 1);
        if self.roll(1000) < odds {
            t += 2 * self.way(from, to) + 10 * MS;
        }
        self.at(t, Event::Lands { show, lane, n, p, on, end: self.now + patient });
    }

    fn lands(&mut self, show: usize, lane: (usize, usize), n: u64, p: Picture, on: On, end: u64) {
        let (from, to) = lane;
        let bits = u64::from(p.size) * 8 * 1000;
        let t = self.now.max(self.people[to].busy[1]) + bits / u64::from(self.people[to].down);
        let there = t < end && !self.people[to].gone;
        if there {
            self.people[to].busy[1] = t;
            self.at(t, Event::Comes { show, to, p, on });
        }
        let back = t + self.way(to, from);
        let there = there && back < end;
        self.at(if there { back } else { end.max(self.now) }, Event::Done { show, lane, n, there, key: p.key });
    }

    fn used(&self, from: usize) -> HashSet<usize> {
        let now = self.time();
        let used = |g: &Going| !g.began.is_empty() || g.last.is_some_and(|t| now - t < Duration::from_secs(1));
        let all = self.shows.iter().flat_map(|s| &s.lanes).filter(|((f, _), g)| *f == from && used(g));
        all.map(|((_, to), _)| *to).collect()
    }

    fn full(&self, from: usize) -> Option<bool> {
        let to = self.used(from);
        let slow = to.iter().filter(|d| self.queue(from, 0) + self.queue(**d, 1) > 40 * MS).count();
        (to.len() > 1).then(|| mostly(to.len(), slow))
    }

    fn own(&self, i: usize) -> Own {
        self.shows.iter().find(|s| s.by == i).map_or(Own::default(), |s| s.spread.own())
    }

    /// Someone's line is full, so they pass on less. Returns whether there was anything.
    fn make_room(&mut self, i: usize) -> bool {
        let (own, now) = (self.own(i), self.time());
        let dropped = self.passing[i].full(own.load, now);
        self.drop(i, dropped)
    }

    fn drop(&mut self, i: usize, dropped: Vec<(Tag, Hash)>) -> bool {
        for (by, d) in &dropped {
            self.shows.iter_mut().filter(|s| tag(&who(s.by)) == *by).for_each(|s| s.lost(i, d));
            let show = self.shows.iter().position(|s| tag(&who(s.by)) == *by).expect("it is there");
            self.tell(show, i, tag(d), How::Full, None);
        }
        !dropped.is_empty()
    }

    fn tell(&mut self, show: usize, from: usize, about: Tag, how: How, full: Option<bool>) {
        let t = self.now + self.queue(from, 0) + self.way(from, self.shows[show].by);
        self.at(t, Event::Late { show, by: from, who: about, how, full });
    }

    fn tick(&mut self, show: usize) {
        let (now, by) = (self.time(), self.shows[show].by);
        if self.people[by].gone {
            return;
        }
        let full = self.full(by);
        let late = self.shows[show].lanes.iter().any(|((f, _), g)| *f == by && g.news.is_some());
        if full == Some(true) && late && self.make_room(by) {
            self.shows[show].spread.wait(now);
        }
        let s = &mut self.shows[show];
        for ((_, d), g) in s.lanes.iter_mut().filter(|((f, _), _)| *f == by) {
            let d = who(*d);
            match g.news.take() {
                Some(How::Silent) => {
                    s.spread.late(None, &tag(&d), true, full, now);
                    s.spread.silent(&d, now);
                }
                Some(how) => s.spread.late(None, &tag(&d), how > How::Late, full, now),
                None => {}
            }
        }
        s.spread.look(now);
        s.tick += 1;
        let mut out = vec![];
        for level in 0..LEVELS as u8 {
            let l = usize::from(level);
            let each = if level == 2 { 2 } else { 1 };
            if !s.tick.is_multiple_of(each) {
                continue;
            }
            let wants = s.spread.wants(level, now);
            let was = std::mem::replace(&mut s.was[l], wants.is_some());
            let Some((key, _)) = wants else { continue };
            let key = key || !was;
            let size = s.spread.rate(level) * 125 / (60 / each as u32) * if key { WHOLE } else { 1 };
            let p = Picture { level, seq: s.seq[l], key, at: self.now, size };
            s.seq[l] += 1;
            out.extend(s.spread.picture(level, key, (self.now / MS) as u32, now).into_iter().map(|c| (c, p)));
        }
        for (c, p) in out {
            let to = self.find(&tag(&c.to));
            self.send(show, by, to, p, c.on);
        }
        self.at(self.now + SEC / 60, Event::Tick(show));
    }

    fn comes(&mut self, show: usize, to: usize, p: Picture, on: &On) {
        let (now, by) = (self.time(), self.shows[show].by);
        if self.people[to].gone {
            return;
        }
        let mut late = vec![];
        let rate = self.shows[show].spread.rate(p.level);
        let lies = self.people[to].lies;
        for (t, on) in next_hands(on).into_iter().filter(|_| !lies) {
            let d = self.find(&t);
            let (what, own) = ((tag(&who(by)), who(d)), self.own(to));
            if !self.passing[to].takes(what, (rate, p.size as usize), own, None, now) {
                self.shows[show].lost(to, &who(d));
                if self.passing[to].may_tell((what.0, tag(&what.1)), now) {
                    self.tell(show, to, t, How::Full, None);
                }
                continue;
            }
            self.send(show, to, d, p, on.to_vec());
            let g = self.shows[show].lanes.entry((to, d)).or_default();
            late.extend(g.news.take().map(|how| (t, how)));
        }
        // The way to whoever sent it counts as well.
        let mut all: Vec<u64> = self.used(to).iter().map(|d| self.queue(to, 0) + self.queue(*d, 1)).collect();
        all.push(self.queue(to, 0));
        all.sort_unstable();
        let own = self.own(to);
        let dropped = self.passing[to].feel(Duration::from_micros(all[all.len() / 3]), own.load, now);
        if !self.drop(to, dropped) && !late.is_empty() {
            let full = self.full(to);
            if full != Some(true) || !self.make_room(to) {
                late.into_iter().for_each(|(t, how)| self.tell(show, to, t, how, full));
            }
        }
        let back = self.now + self.queue(to, 0) + self.way(to, by);
        let s = &mut self.shows[show];
        if !s.watch.contains_key(&to) {
            return;
        }
        let at = (p.at / MS) as u32;
        let f = Frame { level: p.level, seq: p.seq, key: p.key, codec: H264, size: (0, 0), at, data: vec![] };
        let (ready, ask) = s.orders.entry(to).or_default().take(f, now);
        if ask {
            self.at(back, Event::Key { show, who: to });
        }
        let seen = self.seen.entry((show, to)).or_default();
        for f in ready {
            let gap = self.now - seen.last;
            if seen.last > 0 {
                seen.worst = seen.worst.max(gap);
                seen.still += if gap > 250 * MS { gap } else { 0 };
            }
            seen.first.get_or_insert(self.now);
            (seen.last, seen.n) = (self.now, seen.n + 1);
            seen.levels[usize::from(f.level)] += 1;
            seen.late.push(self.now / MS - u64::from(f.at));
        }
    }

    fn run(&mut self, secs: f32) {
        let end = self.now + (secs * SEC as f32) as u64;
        while self.events.keys().next().is_some_and(|(t, _)| *t <= end) {
            let Some(((t, _), e)) = self.events.pop_first() else { break };
            self.now = t;
            if t - self.looked >= 5 * MS {
                for i in 0..self.people.len() {
                    self.felt[i] += if self.queue(i, 0) > 30 * MS { t - self.looked } else { 0 };
                }
                self.looked = t;
            }
            let now = self.time();
            match e {
                Event::Tick(s) => self.tick(s),
                Event::Lands { show, lane, n, p, on, end } => self.lands(show, lane, n, p, on, end),
                Event::Comes { show, to, p, on } => self.comes(show, to, p, &on),
                Event::Done { show, lane, n, there, key } => {
                    if let Some(g) = self.shows[show].lanes.get_mut(&lane) {
                        g.done(n, there, key, now);
                    }
                }
                Event::Key { show, who: w } => self.shows[show].spread.broken(&tag(&who(w)), now),
                Event::Late { show, by, who: w, how, full } => {
                    let (s, by) = (&mut self.shows[show].spread, tag(&who(by)));
                    match how {
                        How::NoWay => s.no_way(&by, &w, now),
                        How::Full => s.refused(&by, &w, now),
                        _ => s.late(Some(&by), &w, how > How::Late, full, now),
                    }
                    if how == How::Silent {
                        s.silent_from(&by, &w, now);
                    }
                }
                Event::Seats => self.seats(),
                Event::Look(show) => self.look(show),
                Event::Nothing { show, who: w, at } => self.shows[show].spread.nothing(&tag(&who(w)), at, now),
            }
        }
        self.now = end;
    }

    /// Starts to count anew, but knows when the last picture came.
    fn again(&mut self) {
        for s in self.seen.values_mut() {
            *s = Seen { last: s.last, first: s.first, ..Seen::default() };
        }
        self.sent.iter_mut().chain(&mut self.felt).for_each(|s| *s = 0);
    }

    /// What they saw in the last seconds.
    fn sum(&mut self, what: &str, secs: f32) -> Sum {
        let mut all = vec![];
        let end = self.now;
        for (i, s) in self.shows.iter().enumerate().filter(|(_, s)| !self.people[s.by].gone) {
            for w in s.watch.keys().filter(|w| !self.people[**w].gone) {
                let mut x = self.seen.get(&(i, *w)).cloned().unwrap_or_default();
                let gap = end - x.last;
                (x.still, x.worst) = (x.still + if gap > 250 * MS { gap } else { 0 }, x.worst.max(gap));
                x.late.sort_unstable();
                all.push(x);
            }
        }
        let part = |mut v: Vec<f32>, p: f32| {
            v.sort_unstable_by(f32::total_cmp);
            v.get(((v.len() as f32 * p) as usize).min(v.len().max(1) - 1)).copied().unwrap_or(0.0)
        };
        let still: Vec<f32> = all.iter().map(|x| (x.still as f32 / SEC as f32 / secs * 100.0).min(100.0)).collect();
        let fps: Vec<f32> = all.iter().map(|x| x.n as f32 / secs).collect();
        let delay = |p: f32| {
            all.iter().filter(|x| x.n > 0).map(|x| x.late[(x.n as f32 * p) as usize] as f32).collect::<Vec<_>>()
        };
        let levels: Vec<u32> = (0..LEVELS).map(|l| all.iter().map(|x| x.levels[l]).sum()).collect();
        let n = levels.iter().sum::<u32>().max(1);
        let up: Vec<f32> = self.sent.iter().map(|b| *b as f32 * 8.0 / 1e6 / secs).collect();
        // Only those who don't share.
        let quiet = |i: &usize| !self.shows.iter().any(|s| s.by == *i);
        let felt: Vec<f32> =
            (0..self.felt.len()).filter(quiet).map(|i| self.felt[i] as f32 / SEC as f32 / secs * 100.0).collect();
        let out = Sum {
            still: [part(still.clone(), 0.5), part(still.clone(), 0.9), part(still, 1.0)],
            fps: part(fps.clone(), 0.5),
            delay: part(delay(0.5), 0.5),
            sizes: [levels[0] * 100 / n, levels[1] * 100 / n, levels[2] * 100 / n],
            worst: all.iter().map(|x| x.worst).max().unwrap_or(0) as f32 / SEC as f32,
        };
        println!(
            "{what}: still {:.1} {:.1} {:.1} % worst {:.2} s | fps {:.0} min {:.0} | ms {:.0} max {:.0} p99 {:.0} | sizes {:?} | up {:.1} max {:.1} | felt % {:.1} {:.1}",
            out.still[0],
            out.still[1],
            out.still[2],
            out.worst,
            out.fps,
            part(fps, 0.0),
            out.delay,
            part(delay(0.5), 1.0),
            part(delay(0.99), 0.5),
            out.sizes,
            self.shows.first().map_or(0.0, |s| up[s.by]),
            part(up.clone(), 1.0),
            part(felt.clone(), 0.9),
            part(felt, 1.0),
        );
        out
    }
}

/// How long pictures stood still for half of them, for nine of ten and for the worst off, in percent.
struct Sum {
    still: [f32; 3],
    fps: f32,
    delay: f32,
    sizes: [u32; LEVELS],
    worst: f32,
}

/// Lines as people have them at home, from slow to fast.
fn homes(n: usize, dice: u64) -> Vec<Person> {
    let mut w = World::new(vec![], dice);
    let mut all = vec![];
    for _ in 0..n {
        let (up, down) = [(5_000, 25_000), (10_000, 50_000), (20_000, 100_000), (40_000, 250_000), (100_000, 500_000)]
            [w.roll(5) as usize];
        let (ms, jitter, loss) = [(5, 1, 0), (10, 2, 0), (15, 5, 1), (25, 10, 2), (50, 15, 5)][w.roll(5) as usize];
        all.push(Person { ms, jitter, loss, helps: w.roll(10) > 0, ..line(up, down) });
    }
    all
}

fn two(w: &mut World, what: &str, first: f32, next: f32) -> Sum {
    w.run(first);
    w.sum(&format!("{what}, first {first} s"), first);
    w.again();
    w.run(next);
    w.sum(&format!("{what}, next {next} s"), next)
}

/// Half of them see it without a stop, and it stands still for no one for more than this part of the time, in percent.
fn goes_well(s: &Sum, most: f32) {
    assert!(s.still[0] < 5.0 && s.still[2] < most, "it stood still for {:?} % of the time", s.still);
    assert!(s.fps > 25.0 && s.delay < 200.0, "{} pictures a second, {} ms late", s.fps, s.delay);
}

#[test]
fn everyone_sees_a_stream() {
    for n in [1, 3, 10, 50] {
        let mut w = World::new(vec![line(20_000, 100_000); n + 1], 0);
        w.show(0, 1..=n, 0);
        let s = two(&mut w, &format!("{n} watch"), 10.0, 20.0);
        goes_well(&s, 10.0);
        // The best size goes to a few, and the smallest is for a crowd.
        assert!(if n == 1 { s.sizes[0] > 90 } else { n > 10 || s.sizes[2] < 10 }, "{:?}", s.sizes);
    }
}

#[test]
fn lines_as_at_home() {
    for (n, dice) in [(3, 0), (10, 3), (50, 0)] {
        let mut p = homes(n + 1, dice);
        p[0] = Person { helps: true, ..line(20_000, 100_000) };
        let mut w = World::new(p, dice);
        w.show(0, 1..=n, 0);
        let s = two(&mut w, &format!("mixed {n}/{dice}"), 10.0, 20.0);
        assert!(s.still[0] < 8.0 && s.still[1] < 35.0 && s.fps > 25.0, "{:?} % still, {} a second", s.still, s.fps);
    }
}

#[test]
fn many_share() {
    for (s, n) in [(3, 4), (10, 10), (4, 30)] {
        let mut w = World::new(vec![line(20_000, 100_000); n], 0);
        (0..s).for_each(|i| w.show(i, 0..n, if s > 3 { 2 } else { 0 }));
        goes_well(&two(&mut w, &format!("{s} show to {n}"), 10.0, 15.0), 10.0);
    }
    // Not all of these lines can take it, so the picture gets less sharp, but it goes on.
    let mut w = World::new(homes(10, 1), 0);
    (0..10).for_each(|i| w.show(i, 0..10, 2));
    let s = two(&mut w, "10 show to 10 at home", 15.0, 20.0);
    assert!(s.still[0] < 5.0 && s.still[1] < 35.0 && s.fps > 25.0, "{:?} % still, {} a second", s.still, s.fps);
}

#[test]
fn one_slow_line_harms_nobody_else() {
    for (up, down, loss) in [(1_000, 5_000, 0), (500, 500, 0), (20_000, 100_000, 30)] {
        let mut p = vec![line(20_000, 100_000); 11];
        p[1] = Person { loss, ..line(up, down) };
        let mut w = World::new(p, 0);
        w.show(0, 1..=10, 0);
        w.run(10.0);
        // Theirs doesn't count here.
        w.again();
        w.run(20.0);
        w.people[1].gone = true;
        goes_well(&w.sum(&format!("one of 10 with {up}/{down}/{loss}"), 20.0), 10.0);
    }
}

#[test]
fn a_line_that_gets_worse() {
    let mut w = World::new(vec![line(20_000, 100_000); 11], 0);
    w.show(0, 1..=10, 0);
    w.run(15.0);
    for up in [6_000, 20_000, 3_000, 20_000] {
        w.people[0].up = up;
        // It takes a moment until it shows.
        w.run(8.0);
        w.again();
        w.run(10.0);
        goes_well(&w.sum(&format!("the one who shares has {up}"), 10.0), 25.0);
    }
}

#[test]
fn people_come_and_go() {
    let (n, gap) = (25, 1.0);
    let mut w = World::new(vec![line(20_000, 100_000); n + 1], 0);
    w.show(0, 1..=n, 0);
    w.run(10.0);
    w.again();
    let mut off = vec![];
    for _ in 0..(20.0 / gap) as u32 {
        let i = 1 + w.roll(n as u64) as usize;
        let yes = off.contains(&i);
        w.watch(0, i, yes);
        if yes {
            off.retain(|x| *x != i);
        } else {
            off.push(i);
        }
        w.run(gap);
    }
    let s = w.sum(&format!("someone of {n} comes or goes every {gap} s"), 20.0);
    assert!(s.still[1] < 20.0 && s.fps > 20.0, "{:?} % still, {} a second", s.still, s.fps);
}

#[test]
fn whoever_passes_it_on_is_gone() {
    for (n, known) in [(10, 5000), (50, 100)] {
        let mut w = World::new(vec![line(20_000, 100_000); n + 1], 0);
        w.show(0, 1..=n, 0);
        w.run(12.0);
        let mut most = BTreeMap::new();
        let now = w.time();
        let used = |g: &Going| g.last.is_some_and(|t| now - t < Duration::from_millis(500));
        for ((f, _), _) in w.shows[0].lanes.iter().filter(|((f, _), g)| *f > 0 && used(g)) {
            *most.entry(*f).or_insert(0) += 1;
        }
        let (i, _) = most.into_iter().max_by_key(|(_, n)| *n).expect("they pass it on");
        w.again();
        w.leave(i, known * MS);
        w.run(10.0);
        let s = w.sum(&format!("one of {n} is gone, known after {known} ms"), 10.0);
        assert!(s.worst < 3.0 && s.still[2] < 35.0, "{:?} % still, {} s at most", s.still, s.worst);
    }
}

/// Someone gets it and is to pass it on, but never does, and doesn't say so either.
#[test]
fn someone_keeps_it_to_themselves() {
    for bad in 1..=10 {
        let mut p = vec![line(20_000, 100_000); 11];
        p[bad].lies = true;
        let mut w = World::new(p, 0);
        w.show(0, 1..=10, 0);
        w.run(10.0);
        w.again();
        w.run(20.0);
        goes_well(&w.sum(&format!("number {bad} keeps it"), 20.0), 25.0);
    }
}

/// Someone watches and says anything about anyone, all the time.
#[test]
fn someone_tells_lies_about_everyone() {
    let mut all = vec![];
    for what in ["whole pictures", "nothing comes", "late", "lost", "silent", "full", "no way", "all of it"] {
        let mut w = World::new(vec![line(20_000, 100_000); 11], 0);
        w.show(0, 1..=10, 0);
        w.run(10.0);
        for t in 0..800u32 {
            w.run(0.05);
            // It takes a while until nobody gets anything from them any more.
            if t == 400 {
                w.again();
            }
            let (now, me, all) = (w.time(), tag(&who(5)), what == "all of it");
            let s = &mut w.shows[0].spread;
            if all || what == "whole pictures" {
                (0..10).for_each(|_| s.broken(&me, now));
            }
            if all || what == "nothing comes" {
                [None, Some(0), Some(u32::MAX), Some(t * 50)].into_iter().for_each(|at| s.nothing(&me, at, now));
            }
            for other in (0..=10).map(|i| tag(&who(i))).chain([[7; 8]]) {
                if all || what == "late" {
                    s.late(Some(&me), &other, false, Some(false), now);
                }
                if all || what == "lost" {
                    s.late(Some(&me), &other, true, Some(true), now);
                }
                if all || what == "silent" {
                    s.late(Some(&me), &other, true, None, now);
                    s.silent_from(&me, &other, now);
                }
                if all || what == "full" {
                    s.refused(&me, &other, now);
                }
                if all || what == "no way" {
                    s.no_way(&me, &other, now);
                }
            }
        }
        // What they see is their own doing.
        w.people[5].gone = true;
        all.push(w.sum(what, 20.0));
    }
    all.iter().for_each(|s| goes_well(s, 5.0));
}
