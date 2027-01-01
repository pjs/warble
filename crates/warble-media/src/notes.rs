// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a video says about how it is meant to be shown, as far as the library that takes it apart passes over it: which
//! stretches of it play and when, which way up it goes, how wide its pixels are, and what its colors mean.
//!
//! All of this comes from whoever sent the file. Whatever makes no sense counts as not said.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

use warble_screen::Picture;

/// A time in millionths of a second.
pub type Micros = i64;

/// Nothing lasts longer than this, which is more than thirty years.
const LONGEST: Micros = 1 << 50;
/// More stretches or tracks than this only come from junk.
const MANY: usize = 1000;
/// More fragments than this take too long to count.
const FRAGMENTS: usize = 50_000;

/// A stretch of a track that plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cut {
    /// When it plays.
    at: Micros,
    /// Where it is in the track.
    from: Micros,
    len: Micros,
}

/// The stretches of a track that play, one after the other. The rest was cut off by someone who doesn't want it seen.
/// Without any, all of it plays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cuts(Vec<Cut>);

impl Cuts {
    /// When a moment of the track plays, if it does.
    pub fn plays(&self, media: Micros) -> Option<Micros> {
        if self.0.is_empty() {
            return Some(media);
        }
        self.0.iter().find(|c| (c.from..c.from + c.len).contains(&media)).map(|c| c.at + (media - c.from))
    }

    /// The parts of a stretch of the track that play: when, and which part of the stretch.
    pub fn parts(&self, media: Micros, len: Micros) -> Vec<(Micros, Range<Micros>)> {
        if self.0.is_empty() {
            return vec![(media, 0..len)];
        }
        let end = media.saturating_add(len);
        let part = |c: &Cut| {
            let (a, b) = (c.from.max(media), (c.from + c.len).min(end));
            (a < b).then(|| (c.at + (a - c.from), a - media..b - media))
        };
        self.0.iter().filter_map(part).collect()
    }

    /// Where in the track the moment is that plays at this time, or the next one that plays.
    pub fn place(&self, at: Micros) -> Micros {
        let Some(last) = self.0.last() else { return at };
        let next = self.0.iter().find(|c| at < c.at + c.len);
        next.map_or(last.from + last.len, |c| c.from + (at - c.at).max(0))
    }

    /// When the last of it has played.
    pub fn end(&self) -> Option<Micros> {
        self.0.last().map(|c| c.at + c.len).filter(|e| *e < LONGEST)
    }

    /// Where in the track nothing that plays comes any more.
    pub fn last(&self) -> Option<Micros> {
        self.0.last().map(|c| c.from + c.len).filter(|e| *e < LONGEST)
    }

    /// Until when nothing of the track plays, if that is so at this time.
    pub fn pause(&self, at: Micros) -> Option<Micros> {
        let next = self.0.iter().find(|c| at < c.at + c.len)?;
        (at < next.at).then_some(next.at)
    }

    /// Whether the same moment is at very different places in these two tracks.
    pub fn is_far_from(&self, other: &Self) -> bool {
        let starts = self.0.iter().chain(&other.0).map(|c| c.at);
        starts.chain([0]).any(|at| (self.place(at) - other.place(at)).abs() > 500_000)
    }

    /// Takes the list that is in the file. Its stretches are counted in the units of the whole film, and where they
    /// begin in those of the track.
    fn read(list: &[(u64, i64, bool)], film: u32, track: u32) -> Self {
        let (mut out, mut at) = (Vec::<Cut>::new(), 0);
        for (i, (len, from, moves)) in list.iter().enumerate() {
            let mut len = micros(i128::from(*len), film);
            if *from >= 0 && *moves {
                // A recording that is written bit by bit doesn't know its length yet.
                if len == 0 && i + 1 == list.len() {
                    len = LONGEST;
                }
                let from = micros(i128::from(*from), track);
                // Anything that goes back to an earlier place would need another way of reading. The ones before it play.
                if out.last().is_some_and(|l| from < l.from + l.len) {
                    break;
                }
                if len > 0 {
                    out.push(Cut { at, from, len });
                }
            }
            at = (at + len).min(LONGEST);
        }
        Self(out)
    }
}

/// So many of these units in millionths of a second.
fn micros(n: i128, unit: u32) -> Micros {
    (n * 1_000_000 / i128::from(unit.max(1))).clamp(0, i128::from(LONGEST)) as Micros
}

/// How much later a picture shows than it is decoded. More than a few seconds can't be true.
fn shift(n: Option<u32>, unit: u32) -> Micros {
    let n = n.map_or(0, |n| n as i32);
    let t = micros(i128::from(n).abs(), unit);
    if t > 5_000_000 { 0 } else { t * i64::from(n.signum()) }
}

/// How a picture has to be turned: over its diagonal first, and then from side to side and from top to bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    pub over: bool,
    pub side: bool,
    pub top: bool,
}

impl Turn {
    /// Reads the matrix of a track. Anything but quarter turns and mirrors is left alone.
    fn read([a, b, c, d]: [i32; 4]) -> Self {
        match (a != 0 && d != 0, b != 0 && c != 0) {
            (true, false) if b == 0 && c == 0 => Self { over: false, side: a < 0, top: d < 0 },
            (false, true) if a == 0 && d == 0 => Self { over: true, side: c < 0, top: b < 0 },
            _ => Self::default(),
        }
    }

    /// Turns one plane, whose lines have nothing between them.
    fn plane(self, from: &[u8], w: usize, h: usize) -> Vec<u8> {
        let (tw, th) = if self.over { (h, w) } else { (w, h) };
        let mut to = vec![0; tw * th];
        // In small squares, as the lines of the one are the columns of the other.
        const SQUARE: usize = 32;
        for top in (0..th).step_by(SQUARE) {
            for left in (0..tw).step_by(SQUARE) {
                for y in top..(top + SQUARE).min(th) {
                    let sy = if self.top { th - 1 - y } else { y };
                    for x in left..(left + SQUARE).min(tw) {
                        let sx = if self.side { tw - 1 - x } else { x };
                        to[y * tw + x] = from[if self.over { sx * w + sy } else { sy * w + sx }];
                    }
                }
            }
        }
        to
    }

    fn picture(self, p: Picture) -> Picture {
        if self == Self::default() {
            return p;
        }
        let (w, h) = (p.width as usize, p.height as usize);
        let planes = std::array::from_fn(|i| {
            if i == 0 { self.plane(&p.planes[i], w, h) } else { self.plane(&p.planes[i], w / 2, h / 2) }
        });
        let (width, height) = if self.over { (p.height, p.width) } else { (p.width, p.height) };
        Picture { width, height, planes, strides: [width, width / 2, width / 2] }
    }
}

/// What the numbers of a picture mean. Warble draws BT.709 in the narrow range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colors {
    /// They use all of a byte.
    pub full: bool,
    /// They follow BT.601, like everything from the time before HD.
    pub old: bool,
}

impl Colors {
    /// Turns them into the ones that Warble draws.
    fn apply(self, p: &mut Picture) {
        if self == Self::default() {
            return;
        }
        let (bright, color) = if self.full { (219.0 / 255.0, 224.0 / 255.0) } else { (1.0, 1.0) };
        // How much of the two colors goes into the brightness and into each other.
        let [yu, yv, uu, uv, vu, vv] = if self.old {
            [-0.118_188, -0.212_685, 1.018_640, 0.114_618, 0.075_049, 1.025_327]
        } else {
            [0.0, 0.0, 1.0, 0.0, 0.0, 1.0]
        };
        let fix = |n: f64| (n * 65536.0).round() as i32;
        let yy = fix(bright);
        let [yu, yv] = [yu, yv].map(|n| fix(n * color * 219.0 / 224.0));
        let [uu, uv, vu, vv] = [uu, uv, vu, vv].map(|n| fix(n * color));
        let low = if self.full { 0 } else { 16 };
        let byte = |n: i32| ((n + (1 << 15)) >> 16).clamp(0, 255) as u8;
        let w = p.width as usize;
        let [y, u, v] = &mut p.planes;
        let lines = u.chunks_exact_mut(w / 2).zip(v.chunks_exact_mut(w / 2));
        for (y, (u, v)) in y.chunks_exact_mut(w * 2).zip(lines) {
            let (one, two) = y.split_at_mut(w);
            let four = one.chunks_exact_mut(2).zip(two.chunks_exact_mut(2));
            for ((one, two), (u, v)) in four.zip(u.iter_mut().zip(v)) {
                let (cu, cv) = (i32::from(*u) - 128, i32::from(*v) - 128);
                let add = yu * cu + yv * cv + (16 << 16);
                for y in one.iter_mut().chain(two) {
                    *y = byte(yy * (i32::from(*y) - low) + add);
                }
                *u = byte(uu * cu + uv * cv + (128 << 16));
                *v = byte(vu * cu + vv * cv + (128 << 16));
            }
        }
    }
}

/// How the pictures of a track are meant to look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Looks {
    pub turn: Turn,
    pub colors: Colors,
    /// How wide and how high a pixel is, if it isn't square.
    pub pixel: Option<(u32, u32)>,
}

/// No side gets longer than this because of pixels that aren't square.
const SIDE: u32 = 4096;

impl Looks {
    /// How large a picture of this size shows.
    pub fn size(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let (w, h) = self.stretched((w, h));
        if self.turn.over { (h, w) } else { (w, h) }
    }

    /// The side that is too short gets longer, so that nothing is lost.
    fn stretched(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let Some((a, b)) = self.pixel else { return (w, h) };
        let long = |n: u32, by: u32, per: u32| {
            let n = u64::from(n) * u64::from(by) / u64::from(per.max(1));
            n.min(u64::from(SIDE.max(w).max(h))) as u32
        };
        if a > b { (long(w, a, b), h) } else { (w, long(h, b, a)) }
    }

    /// Makes a picture look the way it is meant to. Nothing may be between its lines, and both sides are even.
    pub fn apply(&self, mut p: Picture) -> Picture {
        let whole = |p: &Picture| {
            let (w, h) = (p.width as usize, p.height as usize);
            w % 2 + h % 2 == 0 && p.planes.iter().zip([w * h, w * h / 4, w * h / 4]).all(|(p, n)| p.len() == n)
        };
        if p.width == 0 || p.height == 0 || !whole(&p) {
            return p;
        }
        self.colors.apply(&mut p);
        let (w, h) = self.stretched((p.width, p.height));
        if (w & !1, h & !1) != (p.width, p.height) {
            let mut to = Picture::default();
            if p.scale_to(&mut to, w, h, &mut Default::default()).is_ok() {
                p = to;
            }
        }
        self.turn.picture(p)
    }
}

// ---- what the boxes of an MP4 say ----

/// A track of an MP4.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Track {
    pub id: u32,
    pub is_video: bool,
    pub is_sound: bool,
    pub is_on: bool,
    pub cuts: Cuts,
    pub turn: Turn,
    pub pixel: Option<(u32, u32)>,
    /// How much later the first picture shows than it is decoded.
    pub shift: Micros,
    /// How long it is, if it comes in fragments.
    pub len: Micros,
    unit: u32,
    /// How long each picture is, if a fragment doesn't say.
    each: u32,
}

/// What an MP4 says. Nothing, if it isn't one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notes {
    pub tracks: Vec<Track>,
    /// It calls itself music, and what it shows is only a cover or the like.
    pub is_music: bool,
    has_fragments: bool,
}

impl Notes {
    pub fn of(&self, id: u32) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    /// `count` also finds out how long the fragments are, which takes longer.
    pub fn read(from: &mut (impl Read + Seek), len: u64, count: bool) -> Self {
        let mut me = Self::default();
        // What was found before something broke still counts.
        let _ = me.fill(&mut File { from, len }, count);
        me
    }

    fn fill(&mut self, f: &mut File<impl Read + Seek>, count: bool) -> io::Result<()> {
        let all = 0..f.len;
        let mut fragments = 0;
        let mut at = 0;
        while let Some(b) = f.next(at, all.end)? {
            match &b.name {
                b"ftyp" => {
                    let brand = f.some(b.inside.start, 4)?;
                    self.is_music = matches!(&*brand, b"M4A " | b"M4B ");
                }
                b"moov" if self.tracks.is_empty() => self.movie(f, b.inside.clone())?,
                b"moof" if (count || fragments == 0) && fragments < FRAGMENTS => {
                    fragments += 1;
                    for t in f.boxes(b.inside.clone())?.iter().filter(|t| t.name == *b"traf") {
                        self.fragment(f, t.inside.clone())?;
                    }
                }
                // Anything else that starts like this is no MP4 at all.
                _ if at == 0 && !matches!(&b.name, b"free" | b"skip" | b"wide" | b"mdat" | b"styp" | b"pnot") => {
                    return Ok(());
                }
                _ => {}
            }
            if !count && !self.tracks.is_empty() && (fragments > 0 || !self.has_fragments) {
                break;
            }
            at = b.inside.end;
        }
        Ok(())
    }

    fn movie(&mut self, f: &mut File<impl Read + Seek>, r: Range<u64>) -> io::Result<()> {
        let all = f.boxes(r)?;
        let mut unit = 0;
        for b in &all {
            if b.name == *b"mvhd" {
                let head = f.some(b.inside.start, 24)?;
                unit = four(&head, if head.first() == Some(&1) { 20 } else { 12 }).unwrap_or(0);
            }
        }
        for b in all.iter().filter(|b| b.name == *b"trak").take(MANY) {
            let t = Track::read(f, b.inside.clone(), unit)?;
            self.tracks.push(t);
        }
        for b in all.iter().filter(|b| b.name == *b"mvex") {
            self.has_fragments = true;
            for t in f.boxes(b.inside.clone())?.iter().filter(|t| t.name == *b"trex") {
                let b = f.some(t.inside.start, 16)?;
                let id = four(&b, 4);
                if let Some(t) = self.tracks.iter_mut().find(|t| Some(t.id) == id) {
                    t.each = four(&b, 12).unwrap_or(0);
                }
            }
        }
        Ok(())
    }

    fn fragment(&mut self, f: &mut File<impl Read + Seek>, r: Range<u64>) -> io::Result<()> {
        let all = f.boxes(r)?;
        let Some(head) = all.iter().find(|b| b.name == *b"tfhd") else { return Ok(()) };
        let head = f.some(head.inside.start, 32)?;
        let (flags, id) = (four(&head, 0).unwrap_or(0), four(&head, 4));
        let Some(t) = self.tracks.iter_mut().find(|t| Some(t.id) == id) else { return Ok(()) };
        // Where the length of each is depends on what comes before it.
        let before = 8 + if flags & 1 != 0 { 8 } else { 0 } + if flags & 2 != 0 { 4 } else { 0 };
        let each = if flags & 8 != 0 { four(&head, before).unwrap_or(0) } else { t.each };
        let mut sum = 0i128;
        for b in all.iter().filter(|b| b.name == *b"trun") {
            let run = f.all(b.inside.clone())?;
            let (flags, n) = (four(&run, 0).unwrap_or(0), four(&run, 4).unwrap_or(0));
            if t.is_video && t.len == 0 && sum == 0 && flags & 0x800 != 0 {
                let before = 8 + 4 * (flags & 0x705).count_ones() as usize;
                t.shift = shift(four(&run, before), t.unit);
            }
            if flags & 0x100 == 0 {
                sum += i128::from(each) * i128::from(n);
                continue;
            }
            let start = 8 + 4 * (flags & 5).count_ones() as usize;
            let step = 4 * (flags & 0xf00).count_ones() as usize;
            let lens = run.get(start..).unwrap_or_default().chunks_exact(step).take(n as usize);
            sum += lens.filter_map(|b| four(b, 0)).map(i128::from).sum::<i128>();
        }
        t.len = (t.len + micros(sum, t.unit)).min(LONGEST);
        Ok(())
    }
}

impl Track {
    fn read(f: &mut File<impl Read + Seek>, r: Range<u64>, film: u32) -> io::Result<Self> {
        let mut t = Self::default();
        let mut cuts = vec![];
        for b in f.boxes(r)? {
            match &b.name {
                b"tkhd" => {
                    let b = f.some(b.inside.start, 96)?;
                    let long = b.first() == Some(&1);
                    t.is_on = b.get(3).is_some_and(|f| f & 1 == 1);
                    t.id = four(&b, if long { 20 } else { 12 }).unwrap_or(0);
                    let at = if long { 52 } else { 40 };
                    let side = |i: usize| four(&b, at + i * 4).map_or(0, |n| n as i32);
                    t.turn = Turn::read([side(0), side(1), side(3), side(4)]);
                }
                b"edts" => {
                    for e in f.boxes(b.inside)? {
                        if e.name == *b"elst" {
                            cuts = list(&f.all(e.inside)?);
                        }
                    }
                }
                b"mdia" => t.media(f, b.inside)?,
                _ => {}
            }
        }
        if t.unit > 0 && film > 0 {
            t.cuts = Cuts::read(&cuts, film, t.unit);
        }
        Ok(t)
    }

    fn media(&mut self, f: &mut File<impl Read + Seek>, r: Range<u64>) -> io::Result<()> {
        for b in f.boxes(r)? {
            match &b.name {
                b"mdhd" => {
                    let b = f.some(b.inside.start, 24)?;
                    self.unit = four(&b, if b.first() == Some(&1) { 20 } else { 12 }).unwrap_or(0);
                }
                b"hdlr" => {
                    let kind = f.some(b.inside.start + 8, 4)?;
                    (self.is_video, self.is_sound) = (kind == b"vide", kind == b"soun");
                }
                b"minf" if self.is_video => {
                    let inside = f.boxes(b.inside)?;
                    let Some(b) = inside.into_iter().find(|b| b.name == *b"stbl") else { continue };
                    let inside = f.boxes(b.inside)?;
                    let Some(b) = inside.iter().find(|b| b.name == *b"stsd") else { continue };
                    let Some(first) = f.next(b.inside.start + 8, b.inside.end)? else { continue };
                    // What every kind of picture has in front of its boxes.
                    let boxes = f.boxes(first.inside.start + 78..first.inside.end)?;
                    for b in boxes.iter().filter(|b| b.name == *b"pasp") {
                        let b = f.some(b.inside.start, 8)?;
                        self.pixel = four(&b, 0).zip(four(&b, 4)).and_then(pixel);
                    }
                    for b in inside.iter().filter(|b| b.name == *b"ctts") {
                        let b = f.some(b.inside.start, 16)?;
                        self.shift = shift(four(&b, 12), self.unit);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// The shape of a pixel, if it isn't square and can be true.
fn pixel((a, b): (u32, u32)) -> Option<(u32, u32)> {
    let fits = a > 0 && b > 0 && a != b && u64::from(a) <= u64::from(b) * 4 && u64::from(b) <= u64::from(a) * 4;
    fits.then_some((a, b))
}

/// How long each stretch is, where it begins in the track, and whether it moves. One that begins at -1 is a pause.
fn list(b: &[u8]) -> Vec<(u64, i64, bool)> {
    let long = b.first() == Some(&1);
    let n = four(b, 4).unwrap_or(0) as usize;
    let each = b.get(8..).unwrap_or_default().chunks_exact(if long { 20 } else { 12 });
    let one = |b: &[u8]| {
        let two = |at| four(b, at).zip(four(b, at + 4)).map_or(0, |(h, l)| u64::from(h) << 32 | u64::from(l));
        let (len, from, rate) = if long {
            (two(0), two(8) as i64, four(b, 16))
        } else {
            (four(b, 0).unwrap_or(0).into(), i64::from(four(b, 4).unwrap_or(0) as i32), four(b, 8))
        };
        (len, from, rate != Some(0))
    };
    each.take(n.min(MANY)).map(one).collect()
}

fn four(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_be_bytes)
}

struct Box4 {
    name: [u8; 4],
    inside: Range<u64>,
}

struct File<'a, R> {
    from: &'a mut R,
    len: u64,
}

impl<R: Read + Seek> File<'_, R> {
    /// As much of this many bytes as there is.
    fn some(&mut self, at: u64, n: u64) -> io::Result<Vec<u8>> {
        // No list that matters is longer.
        let n = n.min(self.len.saturating_sub(at)).min(4 << 20);
        let mut b = vec![];
        self.from.seek(SeekFrom::Start(at))?;
        self.from.take(n).read_to_end(&mut b)?;
        Ok(b)
    }

    fn all(&mut self, r: Range<u64>) -> io::Result<Vec<u8>> {
        self.some(r.start, r.end.saturating_sub(r.start))
    }

    /// The box that begins here.
    fn next(&mut self, at: u64, end: u64) -> io::Result<Option<Box4>> {
        let end = end.min(self.len);
        let b = self.some(at, 16)?;
        let (Some(size), Some(name)) = (four(&b, 0), b.get(4..8)) else { return Ok(None) };
        let (head, size) = match size {
            0 => (8, end.saturating_sub(at)),
            1 => match four(&b, 8).zip(four(&b, 12)) {
                Some((h, l)) => (16, u64::from(h) << 32 | u64::from(l)),
                None => return Ok(None),
            },
            n => (8, n.into()),
        };
        let to = at.saturating_add(size);
        if size < head || to > end {
            // The last one of a recording that broke off is longer than what is there.
            return Ok(None);
        }
        Ok(Some(Box4 { name: [name[0], name[1], name[2], name[3]], inside: at + head..to }))
    }

    fn boxes(&mut self, r: Range<u64>) -> io::Result<Vec<Box4>> {
        let (mut out, mut at) = (vec![], r.start);
        while out.len() < MANY * 2
            && at < r.end
            && let Some(b) = self.next(at, r.end)?
        {
            at = b.inside.end;
            out.push(b);
        }
        Ok(out)
    }
}

// ---- what H.264 says ----

/// Reads single bits.
struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn one(&mut self) -> Option<u32> {
        let b = self.0.get(self.1 / 8)? >> (7 - self.1 % 8) & 1;
        self.1 += 1;
        Some(b.into())
    }

    fn some(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |all, _| Some(all << 1 | self.one()?))
    }

    /// A number whose length is in front of it.
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.one()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.some(zeros)?)
    }

    /// One that can be less than nothing.
    fn signed(&mut self) -> Option<i32> {
        let n = i64::from(self.number()?);
        Some(if n % 2 == 1 { (n + 1) / 2 } else { -(n / 2) } as i32)
    }
}

/// What the part of H.264 that comes before all pictures says about colors and pixels. `size` helps where it is silent.
pub fn h264(part: &[u8], size: (u32, u32)) -> (Colors, Option<(u32, u32)>) {
    let (full, matrix, pixel) = told(part).unwrap_or_default();
    // Players agree that small ones are from before HD.
    let old = match matrix {
        None | Some(2) => size.0 < 1280 && size.1 <= 576,
        Some(m) => matches!(m, 4..=6),
    };
    (Colors { full, old }, pixel)
}

type Told = (bool, Option<u32>, Option<(u32, u32)>);

fn told(part: &[u8]) -> Option<Told> {
    // A 3 after two zeros is only there so that nothing looks like the start of the next part.
    let mut b = Vec::with_capacity(part.len());
    for x in part.get(1..)?.iter().take(4096) {
        if *x != 3 || !b.ends_with(&[0, 0]) {
            b.push(*x);
        }
    }
    let mut b = Bits(&b, 0);
    let profile = b.some(8)?;
    b.some(16)?;
    b.number()?;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = b.number()?;
        if chroma == 3 {
            b.one()?;
        }
        b.number()?;
        b.number()?;
        b.one()?;
        if b.one()? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.one()? == 1 {
                    let (mut last, mut next) = (8, 8);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + b.signed()?.clamp(-256, 256)) & 255;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    b.number()?;
    match b.number()? {
        0 => _ = b.number()?,
        1 => {
            b.one()?;
            b.signed()?;
            b.signed()?;
            for _ in 0..b.number()?.min(255) {
                b.signed()?;
            }
        }
        _ => {}
    }
    b.number()?;
    b.one()?;
    b.number()?;
    b.number()?;
    if b.one()? == 0 {
        b.one()?;
    }
    b.one()?;
    if b.one()? == 1 {
        for _ in 0..4 {
            b.number()?;
        }
    }
    if b.one()? == 0 {
        return None;
    }
    const SHAPES: [(u32, u32); 17] = [
        (1, 1),
        (1, 1),
        (12, 11),
        (10, 11),
        (16, 11),
        (40, 33),
        (24, 11),
        (20, 11),
        (32, 11),
        (80, 33),
        (18, 11),
        (15, 11),
        (64, 33),
        (160, 99),
        (4, 3),
        (3, 2),
        (2, 1),
    ];
    let mut shape = None;
    if b.one()? == 1 {
        shape = match b.some(8)? {
            255 => pixel((b.some(16)?, b.some(16)?)),
            n => SHAPES.get(n as usize).copied().and_then(pixel),
        };
    }
    if b.one()? == 1 {
        b.one()?;
    }
    let (mut full, mut matrix) = (false, None);
    if b.one()? == 1 {
        b.some(3)?;
        full = b.one()? == 1;
        if b.one()? == 1 {
            b.some(16)?;
            matrix = Some(b.some(8)?);
        }
    }
    Some((full, matrix, shape))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Micros = 1_000_000;

    fn cuts(list: &[(u64, i64)]) -> Cuts {
        Cuts::read(&list.iter().map(|(len, from)| (*len, *from, true)).collect::<Vec<_>>(), 1000, 100)
    }

    #[test]
    fn only_what_is_listed_plays() {
        // Two seconds of the track from its third one on, a pause, and then one more from the tenth.
        let c = cuts(&[(2000, 300), (500, -1), (1000, 1000)]);
        assert_eq!(
            [2 * S, 3 * S, 4 * S, 5 * S, 10 * S, 11 * S].map(|t| c.plays(t)),
            [None, Some(0), Some(S), None, Some(2_500_000), None]
        );
        assert_eq!([0, S, 2 * S, 3 * S, 9 * S].map(|t| c.place(t)), [3 * S, 4 * S, 10 * S, 10_500_000, 11 * S]);
        assert_eq!((c.end(), c.last()), (Some(3_500_000), Some(11 * S)));
        assert_eq!((c.pause(S), c.pause(2_200_000), c.pause(9 * S)), (None, Some(2_500_000), None));
        // A piece of sound that goes over the edges.
        assert_eq!(c.parts(2 * S, 9 * S), [(0, S..3 * S), (2_500_000, 8 * S..9 * S)]);
        assert!(c.is_far_from(&Cuts::default()) && !c.is_far_from(&c));
    }

    #[test]
    fn without_a_list_all_of_it_plays() {
        for c in [Cuts::default(), cuts(&[]), cuts(&[(500, -1)])] {
            assert_eq!((c.plays(7), c.place(7), c.end(), c.pause(7)), (Some(7), 7, None, None));
            assert_eq!(c.parts(7, 5), [(7, 0..5)]);
        }
        // A recording that is still being written says that its length is 0.
        let c = cuts(&[(0, 100)]);
        assert_eq!((c.plays(0), c.plays(500 * S), c.end()), (None, Some(499 * S), None));
        // Going back to what was played before isn't possible, so it ends there.
        assert_eq!(cuts(&[(1000, 500), (1000, 0)]), cuts(&[(1000, 500)]));
    }

    #[test]
    fn numbers_that_cannot_be_true_do_no_harm() {
        let most = [(u64::MAX, i64::MAX, true), (u64::MAX, 0, true), (1, i64::MIN, true), (u64::MAX, 5, false)];
        for units in [(1, 1), (u32::MAX, 1), (1, u32::MAX), (0, 0)] {
            let c = Cuts::read(&most, units.0, units.1);
            for t in [0, 1, LONGEST, Micros::MAX / 4] {
                let _ = (c.plays(t), c.place(t), c.pause(t), c.parts(t, S), c.end(), c.last());
            }
        }
        assert_eq!((shift(Some(u32::MAX), 1), shift(Some(1 << 31), 90000), shift(Some(3000), 0)), (-S, 0, 0));
        assert_eq!([(0, 1), (1, 0), (7, 7), (u32::MAX, 1), (1, 5)].map(pixel), [None; 5]);
        let looks = Looks { pixel: Some((4, 1)), ..Looks::default() };
        assert_eq!(looks.size((u32::MAX, u32::MAX)), (u32::MAX, u32::MAX));
        assert_eq!(looks.size((4000, 2000)), (4096, 2000));
    }

    #[test]
    fn pictures_are_turned() {
        let p =
            || Picture { width: 4, height: 2, planes: [(1..9).collect(), vec![1, 2], vec![3, 4]], strides: [4, 2, 2] };
        let turn = |m| Turn::read(m).picture(p());
        const ONE: i32 = 65536;
        assert_eq!(turn([ONE, 0, 0, ONE]).planes, p().planes);
        let right = turn([0, ONE, -ONE, 0]);
        assert_eq!((right.width, right.height, right.strides), (2, 4, [2, 1, 1]));
        assert_eq!(right.planes, [vec![5, 1, 6, 2, 7, 3, 8, 4], vec![1, 2], vec![3, 4]]);
        assert_eq!(turn([0, -ONE, ONE, 0]).planes[0], [4, 8, 3, 7, 2, 6, 1, 5]);
        assert_eq!(turn([-ONE, 0, 0, -ONE]).planes, [vec![8, 7, 6, 5, 4, 3, 2, 1], vec![2, 1], vec![4, 3]]);
        assert_eq!(turn([-ONE, 0, 0, ONE]).planes[0], [4, 3, 2, 1, 8, 7, 6, 5]);
        // At an angle it stays as it is.
        assert_eq!(turn([ONE, ONE, -ONE, ONE]).planes, p().planes);
    }

    #[test]
    fn colors_are_the_ones_that_were_meant() {
        let one = |c: Colors, [y, u, v]: [u8; 3]| {
            let mut p = Picture { width: 2, height: 2, planes: [vec![y; 4], vec![u], vec![v]], strides: [2, 1, 1] };
            c.apply(&mut p);
            [p.planes[0][3], p.planes[1][0], p.planes[2][0]]
        };
        let near = |a: [u8; 3], b: [u8; 3]| assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1), "{a:?} {b:?}");
        let old = Colors { old: true, full: false };
        // Red, green and blue in the one and in the other.
        near(one(old, [81, 90, 240]), [63, 102, 240]);
        near(one(old, [145, 54, 34]), [173, 42, 26]);
        near(one(old, [41, 240, 110]), [32, 240, 118]);
        for c in [old, Colors::default()] {
            assert_eq!([one(c, [16, 128, 128]), one(c, [235, 128, 128])], [[16, 128, 128], [235, 128, 128]]);
        }
        for old in [false, true] {
            let full = Colors { old, full: true };
            assert_eq!([one(full, [0, 128, 128]), one(full, [255, 128, 128])], [[16, 128, 128], [235, 128, 128]]);
        }
    }

    #[test]
    fn a_clip_says_how_it_plays() {
        let clip = include_bytes!("../tests/files/clip.mp4");
        let read = |b: &[u8]| Notes::read(&mut io::Cursor::new(b), b.len() as u64, true);
        let n = read(clip);
        assert_eq!(
            n.tracks.iter().map(|t| (t.id, t.is_video, t.is_sound)).collect::<Vec<_>>(),
            [(1, true, false), (2, false, true)]
        );
        let v = n.of(1).unwrap();
        assert_eq!((v.cuts.place(0), v.cuts.end(), v.shift, v.turn), (80_000, Some(2 * S), 80_000, Turn::default()));
        assert!(!n.is_music);
        // Cut short anywhere, and with any byte changed, it ends and says something or nothing.
        let moov = clip.len() - 2714;
        for at in moov..clip.len() {
            read(&clip[..at]);
            for with in [0, 1, 0x7f, 0xff] {
                let mut b = clip.to_vec();
                b[at] = with;
                read(&b);
            }
        }
    }

    #[test]
    fn what_h264_says_about_colors_is_found() {
        // A small one of 640x480 that says nothing about colors, and all of its beginnings.
        let plain = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x02, 0x80, 0xf6, 0x80];
        for n in 0..plain.len() {
            assert_eq!(h264(&plain[..n], (640, 480)).1, None);
        }
        assert!(h264(&plain, (640, 480)).0.old && !h264(&plain, (1280, 720)).0.old);
        for b in 0..=255 {
            h264(&[b; 64], (640, 480));
        }
    }
}
