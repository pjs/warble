// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a picture or a video says besides what it shows: where and when it was taken, with which camera, and whose it is.
//! None of that leaves this device.
//!
//! The picture itself isn't touched, so it looks exactly as before. What it needs to look right stays: which way up it
//! goes, its colors and its animation. Formats that point to places in their own file keep their length, and what was
//! hidden there is written over. A damaged file loses what can be found in it, and the rest goes on as it is.

use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;

/// The most of a file that is looked at in one piece. Lists of places are never that long.
const MOST: u64 = 16 << 20;

/// A piece of what goes out.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Old(Range<u64>),
    New(Vec<u8>),
    Fill(u8, u64),
}

impl Part {
    fn len(&self) -> u64 {
        match self {
            Self::Old(r) => r.end.saturating_sub(r.start),
            Self::New(b) => b.len() as u64,
            Self::Fill(_, n) => *n,
        }
    }
}

/// A file without what it hides.
pub struct Clean<R> {
    from: R,
    parts: std::vec::IntoIter<Part>,
    now: Option<(Part, u64)>,
}

impl<R: Read + Seek> Read for Clean<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some((part, at)) = &mut self.now else {
                let Some(next) = self.parts.next() else { return Ok(0) };
                if let Part::Old(r) = &next {
                    self.from.seek(SeekFrom::Start(r.start))?;
                }
                self.now = Some((next, 0));
                continue;
            };
            let left = part.len() - *at;
            let n = b.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = match part {
                _ if n == 0 && left > 0 => return Ok(0),
                _ if n == 0 => 0,
                Part::Old(_) => self.from.read(&mut b[..n])?,
                Part::New(all) => {
                    b[..n].copy_from_slice(&all[*at as usize..][..n]);
                    n
                }
                Part::Fill(with, _) => {
                    b[..n].fill(*with);
                    n
                }
            };
            *at += n as u64;
            if n > 0 {
                return Ok(n);
            }
            self.now = None;
        }
    }
}

/// Gives back a file without what it hides, and how long it is then.
pub fn without<R: Read + Seek>(mut from: R, len: u64) -> io::Result<(Clean<R>, u64)> {
    let parts = parts(&mut from, len)?;
    let size = parts.iter().map(Part::len).sum();
    Ok((Clean { from, parts: parts.into_iter(), now: None }, size))
}

/// The same for something in memory.
pub fn bytes_without(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let done = without(Cursor::new(b), b.len() as u64).and_then(|(mut c, _)| c.read_to_end(&mut out));
    if done.is_ok() { out } else { b.to_vec() }
}

fn parts(from: &mut (impl Read + Seek), len: u64) -> io::Result<Vec<Part>> {
    let mut f = Src { from: BufReader::new(from), len, at: 0 };
    let head = f.some(0, 32)?;
    let head = |r: Range<usize>| head.get(r).unwrap_or_default();
    if head(0..3) == [0xff, 0xd8, 0xff] {
        return jpeg(&mut f);
    } else if head(0..8) == b"\x89PNG\r\n\x1a\n" {
        return png(&mut f);
    } else if matches!(head(0..6), b"GIF87a" | b"GIF89a") {
        return gif(&mut f);
    } else if head(0..4) == b"RIFF" && head(8..12) == b"WEBP" {
        return webp(&mut f);
    } else if head(0..12) == b"\0\0\0\x0cJXL \r\n\x87\n" {
        return jxl(&mut f);
    }
    let mut over = vec![];
    if matches!(head(0..2), b"II" | b"MM") {
        tiff(&mut f, 0, len, &mut over)?;
    } else if matches!(head(4..8), b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip") {
        film(&mut f, 0..len, head(8..12), &mut over)?;
    }
    Ok(written_over(over, len))
}

/// The parts of a file that keeps its length, with something else in some places.
fn written_over(mut over: Vec<(u64, Part)>, len: u64) -> Vec<Part> {
    over.sort_by_key(|o| o.0);
    let (mut out, mut at) = (vec![], 0);
    for (from, part) in over {
        // Two that lie over each other only come from a broken file.
        let to = from.saturating_add(part.len());
        if from < at || to > len {
            continue;
        }
        keep(&mut out, at..from);
        out.push(part);
        at = to;
    }
    keep(&mut out, at..len);
    out
}

fn keep(out: &mut Vec<Part>, r: Range<u64>) {
    match out.last_mut() {
        _ if r.is_empty() => {}
        Some(Part::Old(l)) if l.end == r.start => l.end = r.end,
        _ => out.push(Part::Old(r)),
    }
}

/// A file that is looked at here and there.
struct Src<R> {
    from: BufReader<R>,
    len: u64,
    at: u64,
}

impl<R: Read + Seek> Src<R> {
    /// As much of `n` bytes as there is.
    fn some(&mut self, at: u64, n: u64) -> io::Result<Vec<u8>> {
        let n = n.min(self.len.saturating_sub(at)).min(MOST);
        let mut b = vec![0; n as usize];
        if at != self.at {
            match i64::try_from(i128::from(at) - i128::from(self.at)) {
                Ok(by) => self.from.seek_relative(by)?,
                Err(_) => _ = self.from.seek(SeekFrom::Start(at))?,
            }
        }
        self.at = u64::MAX;
        self.from.read_exact(&mut b)?;
        self.at = at + n;
        Ok(b)
    }

    /// Exactly this many, or nothing.
    fn get<const N: usize>(&mut self, at: u64) -> io::Result<Option<[u8; N]>> {
        Ok(self.some(at, N as u64)?.try_into().ok())
    }

    fn all(&mut self, r: Range<u64>) -> io::Result<Vec<u8>> {
        self.some(r.start, r.end.saturating_sub(r.start))
    }
}

// ---- which way up ----

/// Reads which way up a picture goes, out of everything else a camera wrote down. Nothing if it is the usual way.
fn way_up(exif: &[u8]) -> Option<u8> {
    let exif = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let big = exif.starts_with(b"MM");
    let two = |at: usize| Some(num(exif.get(at..at.checked_add(2)?)?, big));
    let four = |at: usize| Some(num(exif.get(at..at.checked_add(4)?)?, big));
    let first = four(4)? as usize;
    let entry = (0..two(first)? as usize).map(|i| first + 2 + i * 12).find(|e| two(*e) == Some(0x112))?;
    let way = two(entry + 8)?;
    (2..=8).contains(&way).then_some(way as u8)
}

/// The smallest block that says nothing but that.
fn only_way_up(way: u8) -> Vec<u8> {
    let mut b = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    b.extend([way, 0, 0, 0, 0, 0, 0, 0]);
    b
}

fn num(b: &[u8], big: bool) -> u64 {
    let add = |n: u64, b: &u8| n << 8 | u64::from(*b);
    if big { b.iter().fold(0, add) } else { b.iter().rev().fold(0, add) }
}

// ---- formats that can lose a piece ----

fn jpeg<R: Read + Seek>(f: &mut Src<R>) -> io::Result<Vec<Part>> {
    let mut out = vec![Part::Old(0..2)];
    let (mut at, mut turned) = (2, false);
    loop {
        let start = at;
        let Some([0xff, mut mark]) = f.get(at)? else {
            keep(&mut out, at..f.len);
            return Ok(out);
        };
        while mark == 0xff {
            at += 1;
            let Some([m]) = f.get(at + 1)? else { return Ok(out) };
            mark = m;
        }
        if mark == 0xd9 {
            // Cameras put more pictures and even videos after the end, with everything that those hide.
            out.push(Part::New(vec![0xff, 0xd9]));
            return Ok(out);
        }
        if matches!(mark, 0x01 | 0xd0..=0xd8) {
            at += 2;
            keep(&mut out, start..at);
            continue;
        }
        let extra = matches!(mark, 0xe0..=0xef | 0xfe);
        let end = match f.get(at + 2)? {
            Some(n) => at + 2 + u64::from(u16::from_be_bytes(n)).max(2),
            None => u64::MAX,
        };
        if end > f.len {
            keep(&mut out, start..if extra { start } else { f.len });
            return Ok(out);
        }
        if extra {
            let b = f.all(at + 4..end)?;
            match mark {
                // A small copy of the picture can sit in here.
                0xe0 if b.starts_with(b"JFIF\0") && b.len() >= 14 => {
                    let mut new = vec![0xff, 0xe0, 0, 16];
                    new.extend(&b[..12]);
                    new.extend([0, 0]);
                    out.push(Part::New(new));
                }
                0xe1 if b.starts_with(b"Exif\0") && !turned => {
                    if let Some(way) = way_up(&b) {
                        let exif = [b"Exif\0\0".to_vec(), only_way_up(way)].concat();
                        let mut new = vec![0xff, 0xe1];
                        new.extend((exif.len() as u16 + 2).to_be_bytes());
                        new.extend(exif);
                        out.push(Part::New(new));
                        turned = true;
                    }
                }
                0xe2 if b.starts_with(b"ICC_PROFILE\0") => keep(&mut out, start..end),
                0xee if b.starts_with(b"Adobe") => keep(&mut out, start..end),
                _ => {}
            }
            at = end;
            continue;
        }
        at = if mark == 0xda { after_scan(f, end)? } else { end };
        keep(&mut out, start..at);
    }
}

/// Where the lines of a picture end and the next mark is.
fn after_scan<R: Read + Seek>(f: &mut Src<R>, mut at: u64) -> io::Result<u64> {
    loop {
        let b = f.some(at, 64 << 10)?;
        if b.len() < 2 {
            return Ok(f.len);
        }
        let mark = |w: &[u8]| w[0] == 0xff && !matches!(w[1], 0 | 0xff | 0xd0..=0xd7);
        if let Some(i) = b.windows(2).position(mark) {
            return Ok(at + i as u64);
        }
        // The last one may be the first half of a mark.
        at += b.len() as u64 - 1;
    }
}

fn png<R: Read + Seek>(f: &mut Src<R>) -> io::Result<Vec<Part>> {
    let mut out = vec![Part::Old(0..8)];
    let mut at = 8;
    while let Some([a, b, c, d, name @ ..]) = f.get::<8>(at)? {
        let end = at + 12 + u64::from(u32::from_be_bytes([a, b, c, d]));
        // A capital letter first means that nobody can do without it.
        let looks = [
            b"acTL", b"fcTL", b"fdAT", b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCV", b"cLLI",
            b"bKGD", b"pHYs", b"sPLT", b"hIST",
        ];
        let stays = name[0].is_ascii_uppercase() || looks.contains(&&name);
        if end > f.len {
            keep(&mut out, at..if stays { f.len } else { at });
            break;
        }
        if stays {
            keep(&mut out, at..end);
        } else if name == *b"eXIf"
            && let Some(way) = way_up(&f.all(at + 8..end - 4)?)
        {
            let mut new = [b"eXIf".to_vec(), only_way_up(way)].concat();
            let sum = crc(&new);
            new.splice(0..0, (new.len() as u32 - 4).to_be_bytes());
            new.extend(sum.to_be_bytes());
            out.push(Part::New(new));
        }
        at = end;
        if name == *b"IEND" {
            break;
        }
    }
    Ok(out)
}

/// The checksum of a piece of a PNG.
fn crc(b: &[u8]) -> u32 {
    let step = |c: u32| if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
    !b.iter().fold(!0, |c, b| (0..8).fold(c ^ u32::from(*b), |c, _| step(c)))
}

fn gif<R: Read + Seek>(f: &mut Src<R>) -> io::Result<Vec<Part>> {
    let colors = |flags: u8| if flags & 0x80 == 0 { 0 } else { 3 << ((flags & 7) + 1) };
    let mut at = 13 + f.get(10)?.map_or(0, |[b]| colors(b));
    let mut out = vec![Part::Old(0..at.min(f.len))];
    while let Some([kind]) = f.get(at)? {
        let start = at;
        let stays = match kind {
            0x21 => {
                let label = f.get(at + 1)?.map_or(0, |[b]| b);
                let what = f.some(at + 3, 11)?;
                at += 2;
                // How long a frame stays, text that is drawn, how often it starts over, and its colors.
                matches!(label, 0xf9 | 0x01)
                    || label == 0xff && matches!(&*what, b"NETSCAPE2.0" | b"ANIMEXTS1.0" | b"ICCRGBG1012")
            }
            0x2c => {
                at += 11 + f.get(at + 9)?.map_or(0, |[b]| colors(b));
                true
            }
            0x3b => {
                keep(&mut out, at..at + 1);
                return Ok(out);
            }
            _ => {
                keep(&mut out, at..f.len);
                return Ok(out);
            }
        };
        while let Some([n]) = f.get(at)? {
            at += 1 + u64::from(n);
            if n == 0 {
                break;
            }
        }
        at = at.min(f.len);
        keep(&mut out, start..if stays { at } else { start });
    }
    Ok(out)
}

fn webp<R: Read + Seek>(f: &mut Src<R>) -> io::Result<Vec<Part>> {
    let mut out = vec![];
    let mut at = 12;
    while let Some([name @ .., a, b, c, d]) = f.get::<8>(at)? {
        let size = u64::from(u32::from_le_bytes([a, b, c, d]));
        let end = (at + 8 + size + size % 2).min(f.len);
        match &name {
            b"VP8X" => {
                let mut b = f.all(at..end)?;
                // Whether there is anything from the camera, or notes.
                if let Some(flags) = b.get_mut(8) {
                    *flags &= !0x0c;
                }
                out.push(Part::New(b));
            }
            b"VP8 " | b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP" => keep(&mut out, at..end),
            b"EXIF" => {
                if let Some(way) = way_up(&f.all(at + 8..end)?)
                    && let Some(Part::New(x)) = out.iter_mut().find(|p| matches!(p, Part::New(_)))
                    && let Some(flags) = x.get_mut(8).filter(|f| **f & 0x08 == 0)
                {
                    *flags |= 0x08;
                    let exif = only_way_up(way);
                    out.push(Part::New([b"EXIF".as_slice(), &(exif.len() as u32).to_le_bytes(), &exif].concat()));
                }
            }
            _ => {}
        }
        at = end;
    }
    let size = 4 + out.iter().map(Part::len).sum::<u64>();
    let size = u32::try_from(size).unwrap_or(u32::MAX).to_le_bytes();
    out.insert(0, Part::New([b"RIFF".as_slice(), &size, b"WEBP"].concat()));
    Ok(out)
}

fn jxl<R: Read + Seek>(f: &mut Src<R>) -> io::Result<Vec<Part>> {
    let mut out = vec![];
    for b in boxes(f, 0..f.len)? {
        // Without the rest, nobody can make the JPEG again that this one came from, so the notes on how go, too.
        if !matches!(&b.name, b"Exif" | b"xml " | b"jumb" | b"brob" | b"jbrd" | b"uuid" | b"free" | b"skip") {
            keep(&mut out, b.start..b.end);
        }
    }
    Ok(out)
}

// ---- formats that know where everything is ----

/// What only tells about the camera, its owner, the time and the place.
const NOTES: [u64; 32] = [
    0x010e, 0x0131, 0x0132, 0x013b, 0x013c, 0x02bc, 0x4746, 0x4749, 0x8298, 0x83bb, 0x8649, 0x8825, 0x9003, 0x9004,
    0x9010, 0x9011, 0x9012, 0x9286, 0x9290, 0x9291, 0x9292, 0xa420, 0xa430, 0xa431, 0xa435, 0xc62f, 0x9c9b, 0x9c9c,
    0x9c9d, 0x9c9e, 0x9c9f, 0xc68b,
];
/// What a program needs to make a picture out of the raw data of a camera. Any other picture can do without it.
const CAMERA: [u64; 6] = [0x010f, 0x0110, 0x8769, 0x927c, 0xa401, 0xa40b];

struct Entry {
    at: u64,
    tag: u64,
    kind: u64,
    count: u64,
    value: u64,
}

impl Entry {
    /// Where the value is, if it doesn't fit into the entry.
    fn far(&self, base: u64) -> Option<Range<u64>> {
        let each = match self.kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => return None,
        };
        let n = self.count.saturating_mul(each);
        let from = base + self.value;
        (n > 4).then(|| from..from.saturating_add(n))
    }
}

/// Pictures without compression, and the raw pictures of most cameras. `base` is where all places are counted from.
fn tiff<R: Read + Seek>(f: &mut Src<R>, base: u64, end: u64, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let head = f.some(base, 12)?;
    let (Some(kind), Some(first)) = (head.get(2..4), head.get(4..8)) else { return Ok(()) };
    let big = head[0] == b'M';
    // Some cameras have a number of their own there.
    if !matches!(num(kind, big), 42 | 0x55 | 0x4f52 | 0x5352) {
        return Ok(());
    }
    let mut raw = num(kind, big) != 42 || head.get(8..10) == Some(b"CR");
    let mut lists = vec![(num(first, big), true)];
    // Each list of entries: where it is, whether it is about a picture, what is in it, and where the next one is.
    let mut all: Vec<(u64, bool, Vec<Entry>, u64)> = vec![];
    while let Some((at, shows)) = lists.pop() {
        if at == 0 || all.len() > 64 || all.iter().any(|(a, ..)| *a == at) {
            continue;
        }
        let (entries, next) = entries(f, base + at, big)?;
        for e in &entries {
            match e.tag {
                // The notes of the camera, and among them where it was.
                0x8769 | 0x8825 => lists.push((e.value, false)),
                0x014a if e.count == 1 => lists.push((e.value, true)),
                0x014a => {
                    let b = f.all(e.far(base).unwrap_or_default())?;
                    lists.extend(b.chunks_exact(4).take(32).map(|b| (num(b, big), true)));
                }
                // A digital negative, or the pattern of colors on a sensor.
                0xc612 => raw = true,
                0x0106 => raw |= matches!(e.value & 0xffff, 32803 | 34892),
                _ => {}
            }
        }
        lists.push((next, shows));
        all.push((at, shows, entries, next));
    }
    let place = all.iter().flat_map(|a| &a.2).find(|e| e.tag == 0x8825).map(|e| e.value);
    for (at, shows, entries, next) in all {
        let whole = place == Some(at) || !shows && !raw;
        let hides = |e: &Entry| whole || NOTES.contains(&e.tag) || !raw && CAMERA.contains(&e.tag);
        let (out, stay): (Vec<&Entry>, Vec<&Entry>) = entries.iter().partition(|e| hides(e));
        if out.is_empty() {
            continue;
        }
        for e in out {
            if let Some(r) = e.far(base).filter(|r| r.end <= end) {
                over.push((r.start, Part::Fill(0, r.end - r.start)));
            }
        }
        let bytes = |n: u64, len: usize| {
            let b = n.to_be_bytes()[8 - len..].to_vec();
            if big { b } else { b.into_iter().rev().collect() }
        };
        let mut new = bytes(stay.len() as u64, 2);
        for e in &stay {
            new.extend(f.some(e.at, 12)?);
        }
        new.extend(bytes(next, 4));
        new.resize(2 + entries.len() * 12 + 4, 0);
        over.push((base + at, Part::New(new)));
    }
    Ok(())
}

fn entries<R: Read + Seek>(f: &mut Src<R>, at: u64, big: bool) -> io::Result<(Vec<Entry>, u64)> {
    let n = f.get::<2>(at)?.map_or(0, |b| num(&b, big));
    let b = f.some(at + 2, n * 12 + 4)?;
    if b.len() as u64 != n * 12 + 4 {
        return Ok((vec![], 0));
    }
    let list = b.chunks_exact(12).enumerate().map(|(i, b)| {
        let kind = num(&b[2..4], big);
        // A short one sits at the front of its four bytes.
        let value = if kind == 3 { num(&b[8..10], big) } else { num(&b[8..12], big) };
        let value = if kind == 3 && num(&b[4..8], big) > 2 { num(&b[8..12], big) } else { value };
        Entry { at: at + 2 + i as u64 * 12, tag: num(&b[..2], big), kind, count: num(&b[4..8], big), value }
    });
    Ok((list.collect(), num(&b[n as usize * 12..], big)))
}

struct Box4 {
    name: [u8; 4],
    start: u64,
    /// Where what is in it begins.
    inside: u64,
    end: u64,
}

/// The boxes that a stretch of a file is made of.
fn boxes<R: Read + Seek>(f: &mut Src<R>, r: Range<u64>) -> io::Result<Vec<Box4>> {
    let (mut out, mut at) = (vec![], r.start);
    while at + 8 <= r.end && out.len() < 1 << 20 {
        let Some([a, b, c, d, name @ ..]) = f.get::<8>(at)? else { break };
        let (inside, size) = match u32::from_be_bytes([a, b, c, d]) {
            0 => (at + 8, r.end - at),
            1 => (at + 16, f.get(at + 8)?.map_or(0, u64::from_be_bytes)),
            n => (at + 8, n.into()),
        };
        let end = at.saturating_add(size);
        if end < inside || end > r.end {
            break;
        }
        out.push(Box4 { name, start: at, inside, end });
        at = end;
    }
    Ok(out)
}

/// Makes a box one that nobody looks into, and writes over what is in it.
fn blank(b: &Box4, over: &mut Vec<(u64, Part)>) {
    over.push((b.start + 4, Part::New(b"free".to_vec())));
    over.push((b.inside, Part::Fill(0, b.end - b.inside)));
}

/// The boxes of phone pictures (HEIC, AVIF), of videos (MP4, MOV) and of Canon's raw pictures.
fn film<R: Read + Seek>(f: &mut Src<R>, r: Range<u64>, brand: &[u8], over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    // Music says who plays it there, and that is why people send it.
    if matches!(brand, b"M4A " | b"M4B ") {
        return Ok(());
    }
    const XMP: [u8; 16] = *b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";
    const CANON: [u8; 16] = *b"\x85\xc0\xb6\x87\x82\x0f\x11\xe0\x81\x11\xf4\xce\x46\x2b\x6a\x48";
    for b in boxes(f, r)? {
        match &b.name {
            b"meta" => items(f, &b, over)?,
            b"udta" => blank(&b, over),
            b"uuid" if f.get(b.inside)? == Some(XMP) => blank(&b, over),
            // The video of a picture that moves.
            b"mpvd" => {
                for i in boxes(f, b.inside..b.end)? {
                    if i.name == *b"moov" {
                        movie(f, &i, over)?;
                    }
                }
            }
            b"moov" => {
                movie(f, &b, over)?;
                for u in boxes(f, b.inside..b.end)? {
                    if u.name != *b"uuid" || f.get(u.inside)? != Some(CANON) {
                        continue;
                    }
                    for i in boxes(f, u.inside + 16..u.end)? {
                        match &i.name {
                            // The last one says where it was taken.
                            b"CMT1" | b"CMT2" => tiff(f, i.inside, i.end, over)?,
                            b"CMT4" => over.push((i.inside, nothing(i.end - i.inside))),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// What a camera wrote down, without anything in it, as long as there is room for that much.
fn nothing(len: u64) -> Part {
    let mut b = b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec();
    b.resize(b.len().max(len.min(MOST) as usize), 0);
    b.truncate(len as usize);
    if len > MOST { Part::Fill(0, len) } else { Part::New(b) }
}

fn movie<R: Read + Seek>(f: &mut Src<R>, moov: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    for b in boxes(f, moov.inside..moov.end)? {
        match &b.name {
            b"udta" | b"meta" => blank(&b, over),
            b"mvhd" => no_time(f, &b, over)?,
            b"trak" => track(f, &b, over)?,
            _ => {}
        }
    }
    Ok(())
}

/// Writes over when something was made and changed.
fn no_time<R: Read + Seek>(f: &mut Src<R>, b: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let n = if f.get(b.inside)? == Some([1]) { 16 } else { 8 };
    if b.inside + 4 + n <= b.end {
        over.push((b.inside + 4, Part::Fill(0, n)));
    }
    Ok(())
}

fn track<R: Read + Seek>(f: &mut Src<R>, trak: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let inside = boxes(f, trak.inside..trak.end)?;
    let mut notes = false;
    for b in &inside {
        match &b.name {
            b"udta" | b"meta" => blank(b, over),
            b"tkhd" => no_time(f, b, over)?,
            b"mdia" => {
                for m in boxes(f, b.inside..b.end)? {
                    match &m.name {
                        b"mdhd" => no_time(f, &m, over)?,
                        b"hdlr" => notes = f.get(m.inside + 8)? == Some(*b"meta"),
                        b"minf" if notes => {
                            for s in boxes(f, m.inside..m.end)? {
                                if s.name == *b"stbl" {
                                    samples(f, &s, over)?;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if notes {
        // Such a track says where the camera was at every moment.
        over.push((trak.start + 4, Part::New(b"free".to_vec())));
    }
    Ok(())
}

/// Writes over everything in a track.
fn samples<R: Read + Seek>(f: &mut Src<R>, stbl: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let (mut sizes, mut groups, mut places) = (vec![], vec![], vec![]);
    for b in boxes(f, stbl.inside..stbl.end)? {
        let all = f.all(b.inside..b.end)?;
        let list = |from: usize, n: usize| -> Vec<u64> {
            all.get(from..).unwrap_or_default().chunks_exact(n).map(|b| num(b, true)).collect()
        };
        match &b.name {
            b"stsz" => {
                let head = list(4, 4);
                sizes = match head[..] {
                    [0, _, ref each @ ..] => each.to_vec(),
                    [each, n, ..] => vec![each; n.min(1 << 20) as usize],
                    _ => vec![],
                };
            }
            b"stsc" => {
                groups = list(8, 12).into_iter().zip(list(8, 4).chunks_exact(3)).map(|(_, g)| [g[0], g[1]]).collect()
            }
            b"stco" => places = list(8, 4),
            b"co64" => places = list(8, 8),
            _ => {}
        }
    }
    let mut sizes = sizes.into_iter();
    let mut group = 0;
    for (i, at) in places.into_iter().enumerate() {
        while groups.get(group + 1).is_some_and(|g: &[u64; 2]| g[0] <= i as u64 + 1) {
            group += 1;
        }
        let n = groups.get(group).map_or(0, |g| g[1]);
        let len: u64 = sizes.by_ref().take(n as usize).sum();
        if len > 0 {
            over.push((at, Part::Fill(0, len)));
        }
    }
    Ok(())
}

/// Writes over the notes among the items that a phone picture is made of.
fn items<R: Read + Seek>(f: &mut Src<R>, meta: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let inside = boxes(f, meta.inside + 4..meta.end)?;
    let find = |name: &[u8; 4]| inside.iter().find(|b| b.name == *name);
    let (Some(list), Some(places)) = (find(b"iinf"), find(b"iloc")) else { return Ok(()) };
    let count = if f.get(list.inside)? == Some([0]) { 2 } else { 4 };
    let mut notes = vec![];
    for i in boxes(f, list.inside + 4 + count..list.end)? {
        let b = f.all(i.inside..i.end)?;
        let id = if b.first() == Some(&2) { 2 } else { 4 };
        let (Some(n), Some(kind)) = (b.get(4..4 + id), b.get(6 + id..10 + id)) else { continue };
        let xml = |b: &[u8]| b.windows(3).any(|w| w == b"xml");
        match kind {
            b"Exif" => notes.push((num(n, true), true)),
            b"mime" if xml(&b[10 + id..]) => notes.push((num(n, true), false)),
            _ => {}
        }
    }
    let b = f.all(places.inside..places.end)?;
    let own = find(b"idat").map(|b| b.inside..b.end);
    let _ = item_places(&b, |id, inner, at, len| {
        let Some((_, exif)) = notes.iter().find(|n| n.0 == id) else { return };
        let (at, end) = match &own {
            Some(own) if inner => (own.start + at, own.end),
            _ if inner => return,
            _ => (at, f.len),
        };
        let len = if len == 0 { end.saturating_sub(at) } else { len };
        let mut part = Part::Fill(b' ', len);
        if *exif && let Part::New(mut b) = nothing(len.saturating_sub(4)) {
            b.splice(0..0, [0; 4]);
            b.truncate(len as usize);
            part = Part::New(b);
        }
        over.push((at, part));
    });
    Ok(())
}

/// Goes through the list of where each item is: its number, whether that is counted inside of the list's own box, and
/// each place with its length.
fn item_places(b: &[u8], mut tell: impl FnMut(u64, bool, u64, u64)) -> Option<()> {
    let version = *b.first()?;
    let mut at = 4;
    let mut next = |n: usize| {
        let b = b.get(at..at + n)?;
        at += n;
        Some(num(b, true))
    };
    let sizes = next(2)?;
    let size = |shift: u32| (sizes >> shift & 15).min(8) as usize;
    let count = next(if version < 2 { 2 } else { 4 })?;
    for _ in 0..count {
        let id = next(if version < 2 { 2 } else { 4 })?;
        let way = if version == 0 { 0 } else { next(2)? & 15 };
        next(2)?;
        let base = next(size(4))?;
        for _ in 0..next(2)? {
            if version > 0 {
                next(size(0))?;
            }
            let (from, len) = (next(size(12))?, next(size(8))?);
            if way < 2 {
                tell(id, way == 1, base.saturating_add(from), len);
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(mark: u8, b: &[u8]) -> Vec<u8> {
        [&[0xff, mark], &(b.len() as u16 + 2).to_be_bytes()[..], b].concat()
    }

    /// What a camera writes: a place, a time, a name, and which way up it was held.
    fn exif(way: u8, big: bool) -> Vec<u8> {
        let two = |n: u16| if big { n.to_be_bytes() } else { n.to_le_bytes() }.to_vec();
        let four = |n: u32| if big { n.to_be_bytes() } else { n.to_le_bytes() }.to_vec();
        let entry = |tag, kind, n, v: Vec<u8>| [two(tag), two(kind), four(n), v].concat();
        let mut b = [if big { b"MM".to_vec() } else { b"II".to_vec() }, two(42), four(8)].concat();
        // Five entries, then what doesn't fit into them, then the place.
        b.extend(two(5));
        b.extend(entry(0x100, 3, 1, [two(640), two(0)].concat()));
        b.extend(entry(0x10f, 2, 10, four(74)));
        b.extend(entry(0x112, 3, 1, [two(way.into()), two(0)].concat()));
        b.extend(entry(0x132, 2, 20, four(84)));
        b.extend(entry(0x8825, 4, 1, four(104)));
        b.extend(four(0));
        b.extend(b"SECRETCAM\0");
        b.extend(b"2026:12:30 SECRET..\0");
        b.extend(two(1));
        b.extend(entry(2, 5, 3, four(122)));
        b.extend(four(0));
        b.extend(b"SECRET PLACE 48.1 11.5..");
        b
    }

    fn cleaned(b: &[u8]) -> Vec<u8> {
        let out = bytes_without(b);
        let secret = |b: &[u8]| b.windows(6).any(|w| w == b"SECRET");
        assert!(secret(b) && !secret(&out), "{}", String::from_utf8_lossy(&out));
        out
    }

    #[test]
    fn a_jpeg() {
        let dqt = seg(0xdb, &[7; 65]);
        let icc = seg(0xe2, b"ICC_PROFILE\0\x01\x01colors");
        let lines = [seg(0xda, &[1, 1, 0, 0, 63, 0]), vec![1, 2, 0xff, 0, 0xff, 0xd3, 9, 0xff, 0, 4]].concat();
        let start = |more: Vec<Vec<u8>>| [vec![0xff, 0xd8], more.concat()].concat();
        let jfif = |thumb: &[u8]| seg(0xe0, &[b"JFIF\0\x01\x02\0\0\x01\0\x01".as_slice(), thumb].concat());
        for way in [1, 6] {
            let b = start(vec![
                jfif(b"\x02\x01SECRET"),
                seg(0xe1, &[b"Exif\0\0".to_vec(), exif(way, way == 6)].concat()),
                seg(0xe1, b"http://ns.adobe.com/xap/1.0/\0SECRET"),
                icc.clone(),
                seg(0xe2, b"MPF\0SECRET"),
                seg(0xed, b"Photoshop 3.0\0SECRET"),
                seg(0xee, b"Adobe\0d\0\0\0\0\x01"),
                seg(0xfe, b"SECRET"),
                dqt.clone(),
                lines.clone(),
                seg(0xc4, &[3; 20]),
                lines.clone(),
                vec![0xff, 0xd9],
                b"SECRET video".to_vec(),
            ]);
            let turned = seg(0xe1, &[b"Exif\0\0".to_vec(), only_way_up(6)].concat());
            let want = start(vec![
                jfif(&[0, 0]),
                if way == 1 { vec![] } else { turned },
                icc.clone(),
                seg(0xee, b"Adobe\0d\0\0\0\0\x01"),
                dqt.clone(),
                lines.clone(),
                seg(0xc4, &[3; 20]),
                lines.clone(),
                vec![0xff, 0xd9],
            ]);
            assert_eq!(cleaned(&b), want);
            assert_eq!(bytes_without(&want), want, "there is nothing more to take out");
            // Cut off in the middle, what is there stays.
            let half = &b[..b.len() - 20];
            assert_eq!(cleaned(half), want[..want.len() - 8]);
        }
        assert_eq!(way_up(&only_way_up(8)), Some(8));
        assert_eq!((way_up(&exif(3, false)), way_up(&exif(3, true)), way_up(&exif(1, true))), (Some(3), Some(3), None));
    }

    #[test]
    fn a_png() {
        let piece = |name: &[u8; 4], b: &[u8]| {
            let all = [name.as_slice(), b].concat();
            [&(b.len() as u32).to_be_bytes()[..], &all, &crc(&all).to_be_bytes()].concat()
        };
        assert_eq!(piece(b"IEND", b""), b"\0\0\0\0IEND\xae\x42\x60\x82");
        let sig = b"\x89PNG\r\n\x1a\n".to_vec();
        let (head, data, end) = (piece(b"IHDR", &[0; 13]), piece(b"IDAT", &[5; 90]), piece(b"IEND", b""));
        let (moves, colors) = (piece(b"acTL", &[0; 8]), piece(b"iCCP", b"p\0\0x"));
        let b = [
            sig.clone(),
            head.clone(),
            piece(b"eXIf", &exif(3, true)),
            piece(b"tEXt", b"Author\0SECRET"),
            piece(b"tIME", b"SECRET."),
            piece(b"caBX", b"SECRET"),
            moves.clone(),
            colors.clone(),
            data.clone(),
            piece(b"iTXt", b"XML:com.adobe.xmp\0SECRET"),
            end.clone(),
            b"SECRET".to_vec(),
        ];
        let want = [sig, head, piece(b"eXIf", &only_way_up(3)), moves, colors, data, end].concat();
        assert_eq!(cleaned(&b.concat()), want);
        assert_eq!(bytes_without(&want), want);
    }

    #[test]
    fn a_gif() {
        let head = b"GIF89a\x02\0\x02\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        let again = b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0".to_vec();
        let frame =
            b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x02\0\x02\0\x80\x01\x02\x03\x04\x05\x06\x02\x02\x44\x01\0".to_vec();
        let xmp = b"\x21\xff\x0bXMP DataXMP\x06SECRET\0".to_vec();
        let note = b"\x21\xfe\x06SECRET\0".to_vec();
        let b =
            [head.clone(), again.clone(), note.clone(), frame.clone(), xmp, frame.clone(), note, b";SECRET".to_vec()];
        let want = [head, again, frame.clone(), frame, b";".to_vec()].concat();
        assert_eq!(cleaned(&b.concat()), want);
        assert_eq!(bytes_without(&want), want);
    }

    #[test]
    fn a_webp() {
        let piece = |name: &[u8; 4], b: &[u8]| {
            let pad = vec![0; b.len() % 2];
            [name.as_slice(), &(b.len() as u32).to_le_bytes(), b, &pad].concat()
        };
        let file = |all: Vec<Vec<u8>>| {
            let all = [b"WEBP".to_vec(), all.concat()].concat();
            [b"RIFF".as_slice(), &(all.len() as u32).to_le_bytes(), &all].concat()
        };
        let head = |flags: u8| piece(b"VP8X", &[flags, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
        let (colors, data) = (piece(b"ICCP", b"col"), piece(b"VP8 ", &[8; 31]));
        for (way, flags) in [(1, 0x20), (8, 0x28)] {
            let b = file(vec![
                head(0x2c),
                colors.clone(),
                data.clone(),
                piece(b"EXIF", &exif(way, false)),
                piece(b"XMP ", b"SECRET"),
                piece(b"what", b"SECRET"),
            ]);
            let turned = if way == 1 { vec![] } else { piece(b"EXIF", &only_way_up(way)) };
            let want = file(vec![head(flags), colors.clone(), data.clone(), turned]);
            assert_eq!(cleaned(&b), want);
            assert_eq!(bytes_without(&want), want);
        }
        let plain = file(vec![data]);
        assert_eq!(bytes_without(&plain), plain);
    }

    #[test]
    fn a_tiff_and_a_raw_picture() {
        for big in [false, true] {
            let b = exif(6, big);
            let out = cleaned(&b);
            assert_eq!(out.len(), b.len());
            assert_eq!(num(&out[8..10], big), 2, "how wide it is, and which way up");
            assert_eq!((&out[10..22], &out[22..34]), (&b[10..22], &b[34..46]));
            assert!(out[34..].iter().all(|b| *b == 0));
            // A program can't read the raw data without knowing the camera.
            let mut raw = b.clone();
            let tag = |n: u16| if big { n.to_be_bytes() } else { n.to_le_bytes() };
            raw[10..12].copy_from_slice(&tag(0xc612));
            let out = bytes_without(&raw);
            assert_eq!(num(&out[8..10], big), 3);
            assert_eq!(&out[74..84], b"SECRETCAM\0");
            assert!(out[84..].iter().all(|b| *b == 0));
        }
    }

    fn boxed(name: &[u8; 4], b: &[u8]) -> Vec<u8> {
        [&(b.len() as u32 + 8).to_be_bytes(), name.as_slice(), b].concat()
    }

    #[test]
    fn a_phone_picture() {
        let item = |id: u8, kind: &[u8; 4], more: &[u8]| {
            boxed(b"infe", &[&[2, 0, 0, 0, 0, id, 0, 0], kind.as_slice(), more].concat())
        };
        let list = [
            vec![0; 5],
            vec![3],
            item(1, b"av01", b"\0"),
            item(2, b"Exif", b"\0"),
            item(3, b"mime", b"\0application/rdf+xml\0"),
        ];
        let body = [b"PICTURE".to_vec(), [vec![0; 4], exif(1, true)].concat(), b"<x>SECRET</x>".to_vec()];
        let top = boxed(b"ftyp", b"avif\0\0\0\0avifmif1");
        let make = |at: usize| {
            let mut place = vec![0, 0, 0, 0, 0x44, 0, 0, 3];
            let mut from = at;
            for (i, b) in body.iter().enumerate() {
                place.extend([0, i as u8 + 1, 0, 0, 0, 1]);
                place.extend((from as u32).to_be_bytes());
                place.extend((b.len() as u32).to_be_bytes());
                from += b.len();
            }
            boxed(b"meta", &[vec![0; 4], boxed(b"iinf", &list.concat()), boxed(b"iloc", &place)].concat())
        };
        let at = top.len() + make(0).len() + 8;
        let b = [top, make(at), boxed(b"mdat", &body.concat())].concat();
        let out = cleaned(&b);
        assert_eq!(out.len(), b.len());
        assert_eq!(out[..at + 7], b[..at + 7], "the picture and the lists stay");
        assert_eq!(out[at + 7..][..18], *b"\0\0\0\0II*\0\x08\0\0\0\0\0\0\0\0\0");
        assert_eq!(out[out.len() - 13..], [b' '; 13]);
    }

    #[test]
    fn a_video() {
        let full = |b: &[u8]| [&[0; 4], b].concat();
        let track = |kind: &[u8; 4], from: usize| {
            let table = [
                boxed(b"stsz", &full(&[0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 4])),
                boxed(b"stsc", &full(&[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1])),
                boxed(
                    b"stco",
                    &full(&[[0, 0, 0, 2], (from as u32).to_be_bytes(), (from as u32 + 2).to_be_bytes()].concat()),
                ),
            ];
            let media = [
                boxed(b"mdhd", &full(b"SECRET..rest")),
                boxed(b"hdlr", &full(&[&[0; 4], kind.as_slice(), &[0; 12]].concat())),
                boxed(b"minf", &boxed(b"stbl", &table.concat())),
            ];
            let all = [boxed(b"tkhd", &full(b"SECRET..turned")), boxed(b"mdia", &media.concat())];
            boxed(b"trak", &all.concat())
        };
        let top = boxed(b"ftyp", b"mp42\0\0\0\0");
        let moov = |at: usize| {
            let all = [
                boxed(b"mvhd", &[&[1, 0, 0, 0], b"SECRET..SECRET..rest".as_slice()].concat()),
                track(b"vide", at),
                track(b"meta", at + 6),
                boxed(b"udta", &boxed(b"\xa9xyz", b"SECRET+48.1+11.5/")),
                boxed(b"meta", &boxed(b"ilst", b"SECRET")),
            ];
            boxed(b"moov", &all.concat())
        };
        let at = top.len() + moov(0).len() + 8;
        let b = [top.clone(), moov(at), boxed(b"mdat", b"PICTURSECRET")].concat();
        let out = cleaned(&b);
        assert_eq!(out.len(), b.len());
        assert_eq!(&out[at..], b"PICTUR\0\0\0\0\0\0");
        let mut f = Src { from: BufReader::new(Cursor::new(&out)), len: out.len() as u64, at: 0 };
        let film = boxes(&mut f, 0..out.len() as u64).unwrap();
        assert_eq!(film.iter().map(|b| b.name).collect::<Vec<_>>(), [*b"ftyp", *b"moov", *b"mdat"]);
        let inside = boxes(&mut f, film[1].inside..film[1].end).unwrap();
        assert_eq!(
            inside.iter().map(|b| b.name).collect::<Vec<_>>(),
            [*b"mvhd", *b"trak", *b"free", *b"free", *b"free"]
        );
        assert!(out.windows(6).any(|w| w == b"turned"));
        let song = [boxed(b"ftyp", b"M4A \0\0\0\0"), moov(at)].concat();
        assert_eq!(bytes_without(&song), song, "a song says who plays it");
    }

    #[test]
    fn anything_else_stays() {
        for b in [
            b"".as_slice(),
            b"II",
            b"MM\0*",
            b"\xff\xd8\xff",
            b"RIFF\0\0\0\0WEBP",
            b"some text",
            b"GIF89a",
            b"II is not a picture",
        ] {
            assert_eq!(bytes_without(b).len(), if b.starts_with(b"RIFF") { 12 } else { b.len() });
        }
        let long = vec![b'x'; 300_000];
        assert_eq!(bytes_without(&long), long);
    }

    /// A file can be broken in any way, which must not take long or stop anything.
    #[test]
    fn broken_files() {
        let mut seed = 7_u64;
        let mut roll = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % n
        };
        let item = boxed(b"infe", b"\x02\0\0\0\0\x02\0\0Exif\0");
        let place = boxed(b"iloc", b"\0\0\0\0\x44\0\0\x01\0\x02\0\0\0\x01\0\0\0\x08\0\0\0\x20");
        let meta =
            boxed(b"meta", &[vec![0; 4], boxed(b"iinf", &[vec![0, 0, 0, 0, 0, 1], item].concat()), place].concat());
        let all = [
            [vec![0xff, 0xd8], seg(0xe1, &[b"Exif\0\0".to_vec(), exif(6, true)].concat()), seg(0xda, &[1; 9])].concat(),
            exif(6, false),
            [boxed(b"ftyp", b"heic\0\0\0\0"), meta.clone(), boxed(b"moov", &meta)].concat(),
            b"GIF89a\x02\0\x02\0\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0\x02\0\x02\0\0\x02\x02\x44\x01\0;".to_vec(),
        ];
        for _ in 0..20_000 {
            let mut b = all[roll(all.len())].clone();
            for _ in 0..=roll(4) {
                let at = 2 + roll(b.len() - 2);
                b[at] = roll(256) as u8;
            }
            b.truncate(b.len() - roll(b.len() / 4));
            let (mut c, size) = without(Cursor::new(&b), b.len() as u64).unwrap();
            let mut out = vec![];
            c.read_to_end(&mut out).unwrap();
            assert_eq!(out.len() as u64, size);
            assert!(out.len() <= b.len() + 60);
        }
    }
}
