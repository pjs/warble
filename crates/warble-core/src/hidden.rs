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

/// Most files keep their length, and nothing may be read beyond what is there.
#[cfg(fuzzing)]
pub fn junk(b: &[u8]) {
    let (mut c, size) = without(Cursor::new(b), b.len() as u64).expect("it is all there");
    let mut out = vec![];
    c.read_to_end(&mut out).expect("it is all there");
    assert_eq!(out.len() as u64, size);
}

fn parts(from: &mut (impl Read + Seek), len: u64) -> io::Result<Vec<Part>> {
    let mut f = Src { from: BufReader::new(from), len, at: 0 };
    let head = f.some(0, 32)?;
    let head = |r: Range<usize>| head.get(r).unwrap_or_default();
    if head(0..2) == [0xff, 0xd8] {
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
    if head(0..4) == EBML {
        if !matroska(&mut f, &mut over)? {
            let plays = clusters(&mut f)?;
            search(&mut f, &plays, &mut over, element_at)?;
        }
    } else if head(0..4) == b"RIFF" && head(8..12) == b"AVI " && !avi(&mut f, 0..len, 0, &mut over)? {
        search(&mut f, &[], &mut over, piece_at)?;
    }
    if matches!(head(0..2), b"II" | b"MM") {
        tiff(&mut f, 0, len, &mut over)?;
    } else if matches!(head(4..8), b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip") {
        film(&mut f, 0..len, head(8..12), &mut over)?;
    }
    Ok(written_over(over, len))
}

/// Looks through a damaged video for notes, wherever they are, as its lists don't lead to all of them any more. `skip`
/// has the places of pictures and sound, in order. `is_note` gets what begins somewhere, and where that is, up to the end
/// of the gap, and gives the place of a note there. It has to be quick, as it is asked at every byte.
fn search<R: Read + Seek>(
    f: &mut Src<R>,
    skip: &[(u64, u64)],
    over: &mut Vec<(u64, Part)>,
    mut is_note: impl FnMut(&[u8], Range<u64>) -> Option<Range<u64>>,
) -> io::Result<()> {
    const STEP: u64 = 1 << 20;
    // The most that has to be looked at around one place.
    const AROUND: u64 = 256 << 10;
    let (mut free, mut from) = (vec![], 0);
    for &(a, b) in skip {
        if a > from {
            free.push(from..a);
        }
        from = from.max(b);
    }
    free.push(from..f.len.max(from));
    let (mut found, mut text_end): (Vec<Range<u64>>, u64) = (vec![], 0);
    for gap in free {
        let mut at = gap.start;
        while at < gap.end {
            let before = at.saturating_sub(AROUND).max(gap.start);
            let b = f.some(before, gap.end.min(at + STEP + AROUND) - before)?;
            let first = (at - before) as usize;
            for i in first..b.len().min(first + STEP as usize) {
                let here = before + i as u64;
                found.extend(is_note(&b[i..], here..gap.end));
                if here >= text_end
                    && let Some(text) = text_at(&b, i)
                {
                    text_end = before + text.end as u64;
                    found.push(before + text.start as u64..text_end);
                }
            }
            at += STEP;
        }
    }
    // Only what isn't written over yet, as of two in the same place only the first counts.
    let mut done: Vec<(u64, u64)> = over.iter().map(|(at, p)| (*at, at.saturating_add(p.len()))).collect();
    done.sort_unstable();
    let mut last = 0;
    done.retain(|d| {
        let counts = d.0 >= last && d.1 <= f.len;
        if counts {
            last = d.1;
        }
        counts
    });
    found.sort_by_key(|r| r.start);
    let (mut until, mut next) = (0, 0);
    for r in found {
        until = r.start.max(until);
        while until < r.end {
            while done.get(next).is_some_and(|d| d.1 <= until) {
                next += 1;
            }
            let (from, to) = done.get(next).copied().unwrap_or((u64::MAX, u64::MAX));
            if from > until {
                let end = from.min(r.end);
                over.push((until, Part::Fill(0, end - until)));
                until = end;
            } else {
                until = to;
            }
        }
    }
    Ok(())
}

/// The text around a place, if it is one that says where something was taken, or what some program or camera knew.
fn text_at(b: &[u8], i: usize) -> Option<Range<usize>> {
    const MARKS: [&[u8]; 9] =
        [b"gps(", b"gps:", b"gps (", b"home(", b"latitude", b"<?xml", b"<x:xmpmeta", b"<?xpacket", b"srtcnt"];
    let first = b[i];
    if !matches!(first, b'+' | b'-' | b'<' | b'G' | b'g' | b'H' | b'h' | b'L' | b'l' | b'S' | b's') {
        return None;
    }
    let here = &b[i..];
    let is = |m: &&[u8]| here.len() >= m.len() && here[..m.len()].eq_ignore_ascii_case(m);
    let mark = MARKS.iter().find(|m| is(m));
    // The short ones are also there by chance, but not with a number after them.
    let is_number = |c: &u8| matches!(c, b'0'..=b'9' | b'-' | b'+' | b'.' | b' ');
    let is_log = |m: &[u8]| !matches!(m.last(), Some(b'(' | b':')) || here.get(m.len()).is_some_and(is_number);
    if !mark.is_some_and(|m| is_log(m)) && !is_place(here) {
        return None;
    }
    let plain = |c: &&u8| matches!(**c, b' '..=b'~' | b'\n' | b'\r' | b'\t');
    let before = b[..i].iter().rev().take_while(plain).count();
    // What an XML text holds can be in any language.
    let any = |c: &&u8| plain(c) || first == b'<' && **c >= 0x80;
    Some(i - before..i + here.iter().take_while(any).count())
}

/// A place in the way that phones write it into videos, such as +48.8582+002.2945/.
fn is_place(b: &[u8]) -> bool {
    let number = |b: &[u8], whole: usize| {
        let sign = matches!(b.first(), Some(b'+' | b'-'));
        let n = b.iter().skip(1).take_while(|c| c.is_ascii_digit()).count();
        let more = b.iter().skip(2 + n).take_while(|c| c.is_ascii_digit()).count();
        (sign && n == whole && b.get(1 + n) == Some(&b'.') && more > 1).then_some(2 + n + more)
    };
    number(b, 2).is_some_and(|n| number(&b[n..], 3).is_some())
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
        let Some([first, mut mark]) = f.get(at)? else {
            keep(&mut out, at..f.len);
            return Ok(out);
        };
        // The part before was wrong about its length. Notes can be in what is left of it.
        if first != 0xff || matches!(mark, 0x00 | 0x02..=0xbf) {
            at = after_scan(f, at + 1)?;
            continue;
        }
        while mark == 0xff {
            at += 1;
            let Some([m]) = f.get(at + 1)? else { return Ok(out) };
            mark = m;
        }
        if matches!(mark, 0x00 | 0x02..=0xbf) {
            at = after_scan(f, at + 1)?;
            continue;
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
        // Notes are notes, even if their mark is wrong.
        let starts = f.some(at + 4, 5)?;
        let extra = matches!(mark, 0xe0..=0xef | 0xfe) || matches!(&*starts, b"Exif\0" | b"http:" | b"Photo");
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
        // A capital letter first means that nobody can do without it, and there are only these.
        let looks = [
            b"acTL", b"fcTL", b"fdAT", b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCV", b"cLLI",
            b"bKGD", b"pHYs", b"sPLT", b"hIST",
        ];
        let stays = matches!(&name, b"IHDR" | b"PLTE" | b"IDAT" | b"IEND" | b"CgBI") || looks.contains(&&name);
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
            // Nothing that reads it gets any further either.
            _ => {
                out.push(Part::New(vec![0x3b]));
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
                // It always has the same length.
                let end = (at + 18).min(f.len);
                let mut b = f.all(at..end)?;
                // Whether there is anything from the camera, or notes.
                if let Some(flags) = b.get_mut(8) {
                    *flags &= !0x0c;
                }
                if let Some(len) = b.get_mut(4..8) {
                    len.copy_from_slice(&[10, 0, 0, 0]);
                }
                out.push(Part::New(b));
                at = end;
                continue;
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
            // The last one of a file that broke off is longer than what is there.
            if let Some(r) = e.far(base).filter(|r| r.start < end) {
                over.push((r.start, Part::Fill(0, r.end.min(end) - r.start)));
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

/// Where the pictures and the sound of a film are. Some files are wrong about how long their boxes are, and players go
/// only by this, so nothing that lies there may be written over as if it were a note.
#[derive(Default)]
struct Plays {
    /// In order, and none of them touch.
    at: Vec<(u64, u64)>,
    /// The same without the film's own lists.
    pieces: Vec<(u64, u64)>,
    /// Some of it is somewhere else, or nobody can tell where.
    unsure: bool,
}

impl Plays {
    fn of<R: Read + Seek>(f: &mut Src<R>, moov: &Box4) -> io::Result<Self> {
        let mut all = Self { at: vec![(moov.start, moov.end)], ..Self::default() };
        for b in boxes(f, moov.inside..moov.end)? {
            // A film in fragments has most of its lists in between.
            all.unsure |= b.name == *b"mvex";
            if b.name != *b"trak" {
                continue;
            }
            for m in boxes(f, b.inside..b.end)?.iter().filter(|m| m.name == *b"mdia") {
                let m = boxes(f, m.inside..m.end)?;
                let kind = m.iter().find(|b| b.name == *b"hdlr").map(|h| f.get::<4>(h.inside + 8)).transpose()?;
                if !matches!(kind.flatten().as_ref(), Some(b"vide" | b"soun")) {
                    continue;
                }
                for i in m.iter().filter(|b| b.name == *b"minf") {
                    for s in boxes(f, i.inside..i.end)?.iter().filter(|s| s.name == *b"stbl") {
                        let here = samples(f, s)?;
                        all.unsure |= here.is_empty();
                        all.at.extend(here.into_iter().map(|(at, n)| (at, at.saturating_add(n))));
                    }
                }
            }
        }
        all.pieces = all.at[1..].to_vec();
        for l in [&mut all.at, &mut all.pieces] {
            l.sort_unstable();
            l.dedup_by(|b, a| {
                let touch = b.0 <= a.1;
                if touch {
                    a.1 = a.1.max(b.1);
                }
                touch
            });
        }
        Ok(all)
    }

    fn touches(&self, r: &Range<u64>) -> bool {
        let i = self.at.partition_point(|p| p.0 < r.end);
        i > 0 && self.at[i - 1].1 > r.start
    }
}

/// Whether the boxes of a film fill each other up to the end, so that none was missed.
fn fits<R: Read + Seek>(f: &mut Src<R>, all: &[Box4], of: &[u8; 4]) -> io::Result<bool> {
    for b in all {
        // One that isn't where it belongs is there because the one around it ends too early.
        let astray = match &b.name {
            b"mvhd" | b"trak" => of != b"moov",
            b"tkhd" | b"mdia" | b"edts" => of != b"trak",
            b"mdhd" | b"minf" => of != b"mdia",
            b"stbl" => of != b"minf",
            b"stsd" | b"stts" | b"stsc" | b"stsz" | b"stco" | b"co64" => of != b"stbl",
            b"titl" | b"auth" | b"perf" | b"dscp" | b"loci" | b"ilst" | b"data" | b"xml " => {
                of == b"moov" || of == b"trak"
            }
            [0xa9, ..] => of != b"udta",
            _ => false,
        };
        if astray {
            return Ok(false);
        }
        let mut from = b.inside;
        match &b.name {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {}
            // Most have a version first.
            b"meta" if f.get(b.inside)? == Some([0; 4]) => from += 4,
            b"meta" => {}
            _ => continue,
        }
        let inside = boxes(f, from..b.end)?;
        // Some end with an empty length.
        let end = inside.last().map_or(from, |i| i.end);
        if b.end.abs_diff(end) > 4 || !fits(f, &inside, &b.name)? {
            return Ok(false);
        }
    }
    // One that goes on to the end can have swallowed others.
    Ok(match all.last() {
        Some(last) => f.get(last.start)? != Some([0; 4]),
        None => true,
    })
}

/// Where the pictures and the sound can be in a damaged film, and where the lists in between are if it is one in
/// fragments. Each place goes up to the next part of the film, or as far as it says if something known follows there.
#[allow(clippy::type_complexity)]
fn media<R: Read + Seek>(f: &mut Src<R>) -> io::Result<(Vec<(u64, u64)>, Option<Vec<(u64, u64)>>)> {
    let (mut out, mut lists, mut in_fragments): (Vec<(u64, u64)>, Vec<(u64, u64)>, bool) = (vec![], vec![], false);
    let mut list = None;
    // Where the one that is being looked at begins, and up to where nothing else counts.
    let (mut open, mut sure, mut at) = (None, 0, 0);
    while at + 16 <= f.len {
        let b = f.some(at, 1 << 20)?;
        for (i, w) in b.windows(16).enumerate() {
            let here = at + i as u64;
            if w[4] != b'm' || here < sure {
                continue;
            }
            // A name alone is also there by chance.
            let is_part = match &w[4..8] {
                b"mdat" if open.is_none() => {
                    lists.extend(list.take().map(|from| (from, here)));
                    let end = match num(&w[..4], true) {
                        0 => 0,
                        1 => here.saturating_add(num(&w[8..], true)),
                        n => here + n,
                    };
                    let name = if end > here + 8 { f.get::<4>(end.saturating_add(4))? } else { None };
                    if end == f.len || name.is_some_and(|n| OUTER.contains(&&n)) {
                        out.push((here, end));
                        sure = end;
                    } else {
                        open = Some(here);
                    }
                    continue;
                }
                b"moof" => w[12..] == *b"mfhd",
                b"moov" => matches!(&w[12..], b"mvhd" | b"trak" | b"udta" | b"iods" | b"meta"),
                b"mfra" => w[12..] == *b"tfra",
                b"mvex" => matches!(&w[12..], b"mehd" | b"trex"),
                _ => false,
            };
            if is_part {
                in_fragments |= w[4..8] != *b"moov";
                out.extend(open.take().map(|from| (from, here)));
                lists.extend(list.take().map(|from| (from, here)));
                if w[4..8] == *b"moof" {
                    list = Some(here);
                }
            }
        }
        at += b.len() as u64 - 15;
    }
    out.extend(open.map(|from| (from, f.len)));
    lists.extend(list.map(|from| (from, f.len)));
    Ok((out, in_fragments.then_some(lists)))
}

/// The note that begins here in a damaged film, if it is one. `goes_on` remembers from where it was last looked for the
/// next part of the film, and where that is. In `media`, pictures and sound can be anywhere.
fn box_at(b: &[u8], r: Range<u64>, media: &[(u64, u64)], goes_on: &mut Range<u64>) -> Option<Range<u64>> {
    let (len, name) = (b.get(..4)?, b.get(4..8)?);
    let long = num(len, true);
    // Any name is also there by chance in a long recording, but hardly with a length that makes sense before it.
    let makes_sense = || {
        let i = media.partition_point(|m| m.0 <= r.start);
        (9..64 << 10).contains(&long) && long <= r.end - r.start || i == 0 || media[i - 1].1 <= r.start
    };
    let some = |from: u64, to: u64| (to <= long && from < to).then(|| r.start + from..(r.start + to).min(r.end));
    match name {
        // When it was made, what made the track, and what made the pictures.
        b"mvhd" | b"tkhd" | b"mdhd" => {
            let to = r.start + if b.get(8) == Some(&1) { 28 } else { 20 };
            return (to <= r.end && makes_sense()).then(|| r.start + 12..to);
        }
        b"hdlr" if long < 1000 => return some(32, long),
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01" | b"mp4v" => {
            return some(50, 82).filter(|_| makes_sense());
        }
        _ => {}
    }
    let is_text = name[0] == 0xa9 && name[1..].iter().all(u8::is_ascii_alphanumeric);
    let is_note = matches!(name, b"udta" | b"meta" | b"ilst" | b"data" | b"uuid" | b"xml " | b"bxml" | b"loci");
    // The ones that phones used before.
    let is_old = matches!(name, b"titl" | b"auth" | b"perf" | b"dscp" | b"cprt" | b"gnre" | b"albm" | b"kywd");
    if !is_text && !is_note && !is_old {
        return None;
    }
    // These few letters are found too often.
    if !is_note && !(9..64 << 10).contains(&long) || !makes_sense() {
        return None;
    }
    let len = Some(long).filter(|n| *n > 8).unwrap_or(u64::MAX).min(r.end - r.start) as usize;
    // If its length is wrong, too, it ends where the film goes on.
    let inside = r.start + 8;
    if !goes_on.contains(&inside) {
        let is_part =
            |w: &[u8]| matches!(w, b"trak" | b"moov" | b"mdat" | b"moof" | b"mvhd" | b"mdia" | b"stbl" | b"mvex");
        let n = b[8..].windows(4).position(is_part).unwrap_or(b.len() - 8);
        *goes_on = inside..inside + n as u64;
    }
    let n = (len.min(b.len()) as u64 - 8).min((goes_on.end - inside).saturating_sub(4));
    Some(inside..inside + n)
}

/// What a camera wrote down that begins here, up to the last thing that belongs to it.
fn camera_at(b: &[u8], r: Range<u64>) -> Option<Range<u64>> {
    if !b.starts_with(b"II*\0\x08\0\0\0") && !b.starts_with(b"MM\0*\0\0\0\x08") {
        return None;
    }
    let b = &b[..b.len().min(usize::try_from(r.end - r.start).unwrap_or(usize::MAX))];
    let big = b[0] == b'M';
    let mut f = Src { from: BufReader::new(Cursor::new(b)), len: b.len() as u64, at: 0 };
    let (mut lists, mut seen, mut to) = (vec![8], vec![], 8);
    while let Some(at) = lists.pop() {
        if at == 0 || seen.contains(&at) || seen.len() > 64 {
            continue;
        }
        seen.push(at);
        let Ok((all, next)) = entries(&mut f, at, big) else { continue };
        to = to.max(at + 6 + all.len() as u64 * 12);
        lists.push(next);
        let small = |tag| all.iter().find(|e| e.tag == tag).map_or(0, |e| e.value);
        // The small copy of the picture.
        to = to.max(small(0x0201).saturating_add(small(0x0202)));
        for e in &all {
            let far = e.far(0).filter(|r| r.start < b.len() as u64);
            to = to.max(far.map_or(0, |r| r.end.min(b.len() as u64)));
            if matches!(e.tag, 0x8769 | 0x8825 | 0xa005) {
                lists.push(e.value);
            }
        }
    }
    Some(r.start..(r.start + to).min(r.end))
}

/// Everything that a player may want to know from the outermost boxes. Nobody has to understand any other.
const OUTER: [&[u8; 4]; 19] = [
    b"ftyp", b"styp", b"etyp", b"moov", b"mdat", b"imda", b"moof", b"mfra", b"meta", b"mini", b"mpvd", b"free",
    b"skip", b"wide", b"sidx", b"ssix", b"pdin", b"pnot", b"PICT",
];

/// The boxes of phone pictures (HEIC, AVIF), of videos (MP4, MOV) and of Canon's raw pictures.
fn film<R: Read + Seek>(f: &mut Src<R>, r: Range<u64>, brand: &[u8], over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    // Music says who plays it there, and that is why people send it.
    if matches!(brand, b"M4A " | b"M4B ") {
        return Ok(());
    }
    const XMP: [u8; 16] = *b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";
    const CANON: [u8; 16] = *b"\x85\xc0\xb6\x87\x82\x0f\x11\xe0\x81\x11\xf4\xce\x46\x2b\x6a\x48";
    let raw = brand == b"crx ";
    let all = boxes(f, r.clone())?;
    let mut plays = vec![];
    for b in all.iter().filter(|b| b.name == *b"moov") {
        plays.push(Plays::of(f, b)?);
    }
    let end = all.last().map_or(r.start, |b| b.end);
    // Without the lists, boxes that fill the file to its end are a sign that all of them are as long as they say.
    let sure = end == r.end || !plays.iter().any(|p| p.unsure);
    let is_free = |r: Range<u64>| sure && !plays.iter().any(|p| p.touches(&r));
    for b in &all {
        match &b.name {
            b"meta" => items(f, b, over)?,
            b"uuid" if raw && f.get(b.inside)? != Some(XMP) => {}
            // The video of a picture that moves.
            b"mpvd" => {
                for i in boxes(f, b.inside..b.end)? {
                    if i.name == *b"moov" {
                        movie(f, &i, over)?;
                    }
                }
            }
            b"moov" => {
                movie(f, b, over)?;
                for u in boxes(f, b.inside..b.end)? {
                    if u.name != *b"uuid" {
                        continue;
                    } else if f.get(u.inside)? != Some(CANON) {
                        blank(&u, over);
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
            // The list of a film that says it is empty. Some players take what it should hold from here.
            b"mvhd" | b"trak" => {}
            name if !raw && !OUTER.contains(&name) && is_free(b.start..b.end) => blank(b, over),
            _ => {}
        }
    }
    // Some cameras put a list of everything they know after the last box. What looks like one that was cut off stays.
    let name = f.get::<8>(end)?.map_or([0; 4], |b| [b[4], b[5], b[6], b[7]]);
    if !plays.is_empty() && end + 8 <= r.end && !OUTER.contains(&&name) && is_free(end..r.end) {
        let len = r.end - end;
        let head = match u32::try_from(len) {
            Ok(n) => [&n.to_be_bytes()[..], b"free"].concat(),
            Err(_) => [&[0, 0, 0, 1][..], b"free", &len.to_be_bytes()].concat(),
        };
        let n = head.len() as u64;
        over.push((end, Part::New(head)));
        over.push((end + n, Part::Fill(0, len - n)));
    }
    // The list of what is in a picture can be wrong, and then notes look like a part of it.
    if plays.is_empty() && !raw {
        let mut left = 20;
        search(f, &[], over, |b, r| {
            let found = (left > 0).then(|| camera_at(b, r)).flatten();
            left -= i32::from(found.is_some());
            found
        })?;
    }
    let has_lists = all.iter().any(|b| matches!(&b.name, b"moov" | b"meta"));
    if !raw && !(end == r.end && has_lists && fits(f, &all, b"file")?) {
        // Without its list nobody can play it, but someone may know how to repair it.
        let is_film = !plays.is_empty() || all.iter().all(|b| b.name != *b"meta");
        let (mut media, lists) = media(f)?;
        let mut pieces: Vec<(u64, u64)> = plays.iter().flat_map(|p| p.pieces.iter().copied()).collect();
        // A recording in fragments plays up to where it broke off, and its lists don't say early where anything is.
        if let Some(lists) = lists {
            pieces.extend(&media);
            media.extend(lists);
            media.sort_unstable();
        }
        pieces.sort_unstable();
        let mut goes_on = 0..0;
        search(f, &pieces, over, |b, r| if is_film { box_at(b, r, &media, &mut goes_on) } else { None })?;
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
    cut_off(f, moov, over)?;
    let plays = Plays::of(f, moov)?;
    for b in boxes(f, moov.inside..moov.end)? {
        match &b.name {
            b"udta" | b"meta" => blank(&b, over),
            b"mvhd" => no_time(f, &b, over)?,
            b"trak" => track(f, &b, &plays, over)?,
            _ => {}
        }
    }
    Ok(())
}

/// Writes over what was cut off. Phones and editors only note down which part plays, and leave the rest in the file.
fn cut_off<R: Read + Seek>(f: &mut Src<R>, moov: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let inside = boxes(f, moov.inside..moov.end)?;
    // A film in fragments has most of its lists elsewhere, and nobody cuts those this way.
    if inside.iter().any(|b| b.name == *b"mvex") {
        return Ok(());
    }
    let Some(head) = inside.iter().find(|b| b.name == *b"mvhd") else { return Ok(()) };
    let film = unit(f, head)?;
    let (mut out, mut stays) = (vec![], vec![(moov.start, moov.end)]);
    for b in inside.iter().filter(|b| b.name == *b"trak") {
        // Without knowing where everything in it is, something that plays could be hit.
        let Some(all) = pieces(f, b, film)? else { return Ok(()) };
        for p in all {
            if p.plays { stays.push((p.at, p.at + p.len)) } else { out.push((p.at, p.at + p.len, p.empty)) }
        }
    }
    // Two tracks can share a piece.
    stays.sort_unstable();
    let mut until = 0;
    for s in &mut stays {
        until = until.max(s.1);
        s.1 = until;
    }
    out.sort_unstable();
    let mut done = 0;
    for (from, to, empty) in out {
        let i = stays.partition_point(|s| s.0 < to);
        if from < done || i > 0 && stays[i - 1].1 > from {
            continue;
        }
        done = to;
        let mut at = from;
        for part in empty.fill(to - from) {
            let len = part.len();
            over.push((at, part));
            at += len;
        }
    }
    Ok(())
}

/// What an empty piece looks like. Players still read it, and some give up at one that is broken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Empty {
    /// Sound or text that is only zeros.
    Zeros,
    /// A filler unit of H.264 or H.265, with so many bytes for its length.
    Filler(u8, bool),
    /// The padding of AV1.
    Padding,
    /// Silence in AAC, with one channel or two.
    Silence(bool),
}

impl Empty {
    fn fill(self, len: u64) -> Vec<Part> {
        let (head, with, end) = match self {
            Self::Zeros => (vec![], 0, vec![]),
            Self::Filler(wide, new) => {
                let wide = usize::from(wide);
                let size = |n: u64| n.to_be_bytes()[8 - wide..].to_vec();
                // Some take a piece without a picture only when it says that the pictures end here.
                let (name, last): (&[u8], &[u8]) =
                    if new { (&[0x4c, 0x01], &[0x4a, 0x01]) } else { (&[0x0c], &[0x0a]) };
                let end = [&[0x80], &size(last.len() as u64)[..], last].concat();
                let unit = len.saturating_sub((wide + end.len() - 1) as u64);
                ([&size(unit), name].concat(), 0xff, end)
            }
            Self::Padding => (vec![0x78], 0, vec![0x80]),
            Self::Silence(false) => (vec![0, 0, 0, 7], 0, vec![]),
            Self::Silence(true) => (vec![0x20, 0, 0, 0, 0, 0, 0x0e], 0, vec![]),
        };
        // There is nothing to see or hear in one this small.
        let Some(rest) = len.checked_sub((head.len() + end.len()) as u64) else { return vec![] };
        let all = [Part::New(head), Part::Fill(with, rest), Part::New(end)];
        all.into_iter().filter(|p| p.len() > 0).collect()
    }

    /// Finds it for a track, from the box that says how it is packed.
    fn of<R: Read + Seek>(f: &mut Src<R>, stsd: &Box4) -> io::Result<Option<Self>> {
        let all = boxes(f, stsd.inside + 8..stsd.end)?;
        let [kind] = &all[..] else { return Ok(None) };
        let b = f.all(kind.inside..kind.end)?;
        let after = |name: &[u8; 4]| b.windows(4).position(|w| w == name).map(|i| &b[i + 4..]);
        let wide = |name, at: usize| after(name).and_then(|b| b.get(at)).map(|b| (b & 3) + 1).filter(|n| *n != 3);
        Ok(match &kind.name {
            b"avc1" | b"avc3" => wide(b"avcC", 4).map(|n| Self::Filler(n, false)),
            b"hvc1" | b"hev1" => wide(b"hvcC", 21).map(|n| Self::Filler(n, true)),
            b"av01" => Some(Self::Padding),
            b"mp4a" => after(b"esds").and_then(aac).map(Self::Silence),
            b"sowt" | b"twos" | b"lpcm" | b"ipcm" | b"in24" | b"in32" | b"tx3g" | b"text" => Some(Self::Zeros),
            _ => None,
        })
    }
}

/// Whether AAC has two channels. Nothing for more of them, and for anything that isn't AAC.
fn aac(b: &[u8]) -> Option<bool> {
    // Each part has a kind and a length, and is inside the one before it.
    let part = |b: &mut &[u8], kind: u8| {
        let rest = b.strip_prefix(&[kind])?;
        let long = rest.iter().take(3).take_while(|b| **b & 0x80 != 0).count();
        *b = rest.get(long + 1..)?;
        Some(())
    };
    let mut b = b.get(4..)?;
    part(&mut b, 3)?;
    if b.get(2)? & 0xe0 != 0 {
        return None;
    }
    b = &b[3..];
    part(&mut b, 4)?;
    if *b.first()? != 0x40 {
        return None;
    }
    b = b.get(13..)?;
    part(&mut b, 5)?;
    let all = num(b.get(..2)?, true);
    let (kind, rate, channels) = (all >> 11, all >> 7 & 15, all >> 3 & 15);
    (matches!(kind, 2 | 5 | 29) && rate != 15 && matches!(channels, 1 | 2)).then_some(channels == 2)
}

/// How many units a second has, for a film or a track.
fn unit<R: Read + Seek>(f: &mut Src<R>, b: &Box4) -> io::Result<u64> {
    let long = f.get(b.inside)? == Some([1]);
    Ok(f.get(b.inside + if long { 20 } else { 12 })?.map_or(0, u32::from_be_bytes).into())
}

/// One picture, or a bit of sound.
struct Piece {
    at: u64,
    len: u64,
    plays: bool,
    empty: Empty,
}

/// Everything in a track, and whether it is needed. Nothing if its lists don't fit together.
fn pieces<R: Read + Seek>(f: &mut Src<R>, trak: &Box4, film: u64) -> io::Result<Option<Vec<Piece>>> {
    let find = |all: Vec<Box4>, name: &[u8; 4]| all.into_iter().find(|b| b.name == *name);
    let (mut list, mut table, mut own, mut sounds) = (vec![], vec![], 0, false);
    for b in boxes(f, trak.inside..trak.end)? {
        match &b.name {
            b"edts" => {
                if let Some(e) = find(boxes(f, b.inside..b.end)?, b"elst") {
                    list = f.all(e.inside..e.end)?;
                }
            }
            b"mdia" => {
                for m in boxes(f, b.inside..b.end)? {
                    match &m.name {
                        b"mdhd" => own = unit(f, &m)?,
                        b"hdlr" => sounds = f.get(m.inside + 8)? == Some(*b"soun"),
                        b"minf" => {
                            for s in boxes(f, m.inside..m.end)? {
                                match &s.name {
                                    b"stbl" => table = boxes(f, s.inside..s.end)?,
                                    b"dinf" => {
                                        let d = find(boxes(f, s.inside..s.end)?, b"dref");
                                        // What is in another file can't be found in this one.
                                        let here = d.map(|d| f.get::<4>(d.inside + 16)).transpose()?.flatten();
                                        if here.is_some_and(|flags| flags[3] & 1 == 0) {
                                            return Ok(None);
                                        }
                                    }
                                    _ => {}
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
    let mut read = |name: &[u8; 4], n: usize, wide: usize| -> io::Result<Vec<Vec<u64>>> {
        let Some(b) = table.iter().find(|b| b.name == *name) else { return Ok(vec![]) };
        let all = f.all(b.inside..b.end)?;
        let many = all.get(4..8).map_or(0, |b| num(b, true) as usize);
        let each = |b: &[u8]| b.chunks_exact(wide).map(|b| num(b, true)).collect();
        Ok(all.get(8..).unwrap_or_default().chunks_exact(n).take(many).map(each).collect())
    };
    let (times, shifts, syncs) = (read(b"stts", 8, 4)?, read(b"ctts", 8, 4)?, read(b"stss", 4, 4)?);
    let (groups, mut places) = (read(b"stsc", 12, 4)?, read(b"stco", 4, 4)?);
    if places.is_empty() {
        places = read(b"co64", 8, 8)?;
    }
    let empty = table.iter().find(|b| b.name == *b"stsd").map(|b| Empty::of(f, b)).transpose()?.flatten();
    let has_syncs = table.iter().any(|b| b.name == *b"stss");
    let Some(sizes) = table.iter().find(|b| b.name == *b"stsz") else { return Ok(None) };
    let sizes = f.all(sizes.inside..sizes.end)?;
    let size = |at: usize| sizes.get(at..at + 4).map(|b| num(b, true));
    let (Some(same), Some(count)) = (size(4), size(8)) else { return Ok(None) };
    if count > 4 << 20 || same == 0 && sizes.len() as u64 != 12 + count * 4 {
        return Ok(None);
    }
    Ok(fit_together(
        &Lists { list, times, shifts, syncs: has_syncs.then_some(syncs), groups, places, sounds, empty },
        count,
        film,
        own,
        |i| {
            if same > 0 { same } else { size(12 + i * 4).unwrap_or(0) }
        },
        |p| match empty {
            Some(Empty::Filler(wide, false)) => is_fresh(f, p, wide.into()).unwrap_or(false),
            _ => true,
        },
    ))
}

/// Whether a decoder can begin with this piece of H.264. Some can't with every picture that stands for itself.
fn is_fresh<R: Read + Seek>(f: &mut Src<R>, p: &Piece, wide: usize) -> io::Result<bool> {
    let mut at = p.at;
    // The picture comes after a few short units at most.
    for _ in 0..20 {
        if at >= p.at + p.len {
            break;
        }
        let Some(head) = f.get::<5>(at)? else { break };
        match head[wide] & 31 {
            5 => return Ok(true),
            1..=4 => break,
            _ => at += wide as u64 + num(&head[..wide], true),
        }
    }
    Ok(false)
}

/// What a track says about its pieces. Two numbers that belong together are next to each other.
struct Lists {
    list: Vec<u8>,
    times: Vec<Vec<u64>>,
    shifts: Vec<Vec<u64>>,
    syncs: Option<Vec<Vec<u64>>>,
    groups: Vec<Vec<u64>>,
    places: Vec<Vec<u64>>,
    sounds: bool,
    empty: Option<Empty>,
}

/// Shorter pieces that don't play are there in every file, as sound begins a bit early.
const SHORT: f64 = 0.1;

fn fit_together(
    l: &Lists,
    count: u64,
    film: u64,
    own: u64,
    size: impl Fn(usize) -> u64,
    mut begins: impl FnMut(&Piece) -> bool,
) -> Option<Vec<Piece>> {
    let count = count as usize;
    // Where each piece is.
    let mut all = Vec::with_capacity(count);
    let mut group = 0;
    for (i, at) in l.places.iter().enumerate() {
        while l.groups.get(group + 1).is_some_and(|g| g[0] <= i as u64 + 1) {
            group += 1;
        }
        let mut at = at[0];
        for _ in 0..l.groups.get(group)?[1] {
            if all.len() == count {
                return None;
            }
            let len = size(all.len());
            all.push(Piece { at, len, plays: true, empty: l.empty.unwrap_or(Empty::Zeros) });
            at = at.checked_add(len)?;
        }
    }
    if all.len() != count {
        return None;
    }
    let plays = stretches(&l.list, film, own);
    let Some(plays) = plays.filter(|p| !p.is_empty() && l.empty.is_some()) else { return Some(all) };
    // When each one shows, and for how long.
    let repeat = |l: &[Vec<u64>]| -> Vec<u64> {
        let room = count + 1;
        l.iter().flat_map(|x| std::iter::repeat_n(x[1], (x[0] as usize).min(room))).take(room).collect()
    };
    let (long, shift) = (repeat(&l.times), repeat(&l.shifts));
    if long.len() != count || !shift.is_empty() && shift.len() != count {
        return None;
    }
    let mut now = 0i64;
    let mut shows = Vec::with_capacity(count);
    for (i, long) in long.iter().enumerate() {
        let at = now.checked_add(shift.get(i).map_or(0, |s| (*s as u32 as i32).into()))?;
        shows.push((at, at + (*long as i64).max(1)));
        now += *long as i64;
    }
    let mut needed: Vec<bool> = shows.iter().map(|(a, b)| plays.iter().any(|p| *a < p.1 && p.0 < *b)).collect();
    if let Some(syncs) = &l.syncs {
        // A picture needs the ones before it, back to one that stands for itself.
        let mut starts: Vec<usize> =
            syncs.iter().map(|s| (s[0] as usize).saturating_sub(1)).filter(|s| *s < count).collect();
        starts.retain(|s| begins(&all[*s]));
        starts.insert(0, 0);
        starts.dedup();
        if !starts.is_sorted() {
            return None;
        }
        let mut all_before = false;
        for g in (0..starts.len()).rev() {
            let (from, to) = (starts[g], starts.get(g + 1).map_or(count, |n| *n));
            let last =
                if all_before { Some(to) } else { needed[from..to].iter().rposition(|n| *n).map(|n| from + n + 1) };
            // Some show before the one that they come after in the file, and these need what is in front of it, too.
            all_before = last.is_some_and(|last| (from..last).any(|i| needed[i] && shows[i].0 < shows[from].0));
            if let Some(last) = last {
                needed[from..last].fill(true);
            }
        }
    } else if l.sounds {
        // A bit of sound fades over from the one before it.
        for i in 1..count {
            needed[i - 1] |= needed[i];
        }
    }
    let mut i = 0;
    while i < count {
        let run = needed[i..].iter().take_while(|n| !**n).count();
        let sum: u64 = long[i..i + run].iter().sum();
        if sum as f64 >= SHORT * own as f64 {
            all[i..i + run].iter_mut().for_each(|p| p.plays = false);
        }
        i += run + 1;
    }
    Some(all)
}

/// The stretches of a track that play, in its own units. Nothing if that isn't clear.
fn stretches(b: &[u8], film: u64, own: u64) -> Option<Vec<(i64, i64)>> {
    let long = b.first() == Some(&1);
    let n = num(b.get(4..8)?, true) as usize;
    let each = if long { 20 } else { 12 };
    if film == 0 || own == 0 || n > 1000 || b.len() < 8 + n * each {
        return None;
    }
    let mut out = vec![];
    for e in b[8..].chunks_exact(each).take(n) {
        let (len, from) = if long {
            (num(&e[..8], true), num(&e[8..16], true) as i64)
        } else {
            (num(&e[..4], true), (num(&e[4..8], true) as u32 as i32).into())
        };
        if from < 0 {
            continue;
        }
        // It plays to the end, or nobody knows yet.
        if len == 0 {
            return None;
        }
        // Rounded up, as the two count differently.
        let len = i64::try_from(u128::from(len) * u128::from(own) / u128::from(film) + 1).ok()?;
        out.push((from, from.checked_add(len)?));
    }
    Some(out)
}

/// Writes over when something was made and changed.
fn no_time<R: Read + Seek>(f: &mut Src<R>, b: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let n = if f.get(b.inside)? == Some([1]) { 16 } else { 8 };
    let from = b.inside + 4;
    if from < b.end {
        over.push((from, Part::Fill(0, n.min(b.end - from))));
    }
    Ok(())
}

fn track<R: Read + Seek>(f: &mut Src<R>, trak: &Box4, plays: &Plays, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let inside = boxes(f, trak.inside..trak.end)?;
    let mut notes = false;
    for b in &inside {
        match &b.name {
            b"udta" | b"meta" => blank(b, over),
            b"tkhd" => no_time(f, b, over)?,
            b"mdia" => {
                let mut kind = [0; 4];
                for m in boxes(f, b.inside..b.end)? {
                    match &m.name {
                        b"mdhd" => no_time(f, &m, over)?,
                        b"hdlr" => {
                            kind = f.get(m.inside + 8)?.unwrap_or_default();
                            // The name of what made the track, which is often that of the camera.
                            let name = (m.inside + 24).min(m.end);
                            over.push((name, Part::Fill(0, m.end - name)));
                        }
                        b"minf" => {
                            for s in boxes(f, m.inside..m.end)?.iter().filter(|s| s.name == *b"stbl") {
                                match &kind {
                                    b"vide" => encoder(f, s, over)?,
                                    // Where the camera was at every moment, and how it was held.
                                    b"meta" | b"camm" | b"fdsc" | b"data" => notes = true,
                                    b"text" | b"sbtl" | b"subt" => notes = is_log(f, s)?,
                                    _ => {}
                                }
                                // A clock that goes along can show the time of the day. It begins at 0 then.
                                if notes || kind == *b"tmcd" {
                                    let all = samples(f, s)?
                                        .into_iter()
                                        .filter(|(at, n)| !plays.touches(&(*at..at.saturating_add(*n))));
                                    over.extend(all.map(|(at, n)| (at, Part::Fill(0, n))));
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
        over.push((trak.start + 4, Part::New(b"free".to_vec())));
    }
    Ok(())
}

/// Writes over the name of what made the pictures.
fn encoder<R: Read + Seek>(f: &mut Src<R>, stbl: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    for b in boxes(f, stbl.inside..stbl.end)?.iter().filter(|b| b.name == *b"stsd") {
        for e in boxes(f, b.inside + 8..b.end)? {
            if e.inside + 74 <= e.end {
                over.push((e.inside + 42, Part::Fill(0, 32)));
            }
        }
    }
    Ok(())
}

/// Whether the subtitles are what a drone writes down while it flies, and not for anyone to read.
fn is_log<R: Read + Seek>(f: &mut Src<R>, stbl: &Box4) -> io::Result<bool> {
    for (at, n) in samples(f, stbl)?.into_iter().take(5) {
        let mut text = String::from_utf8_lossy(&f.some(at, n.min(2000))?).to_lowercase();
        text.retain(|c| !c.is_whitespace());
        let marks = ["gps(", "gps:", "home(", "latitude:", "[iso:", "framecnt:", "srtcnt:"];
        if marks.iter().any(|m| text.contains(m)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where everything in a track is, and how long.
fn samples<R: Read + Seek>(f: &mut Src<R>, stbl: &Box4) -> io::Result<Vec<(u64, u64)>> {
    let (mut sizes, mut groups, mut places) = (vec![], vec![], vec![]);
    let (mut same, mut left) = (0, 0u64);
    for b in boxes(f, stbl.inside..stbl.end)? {
        let all = f.all(b.inside..b.end)?;
        let list = |from: usize, n: usize| -> Vec<u64> {
            all.get(from..).unwrap_or_default().chunks_exact(n).map(|b| num(b, true)).collect()
        };
        match &b.name {
            b"stsz" => match list(4, 4)[..] {
                [0, _, ref each @ ..] => sizes = each.to_vec(),
                // Uncompressed sound has millions of them.
                [each, n, ..] => (same, left) = (each, n),
                _ => {}
            },
            b"stsc" => {
                groups = list(8, 12).into_iter().zip(list(8, 4).chunks_exact(3)).map(|(_, g)| [g[0], g[1]]).collect()
            }
            b"stco" => places = list(8, 4),
            b"co64" => places = list(8, 8),
            _ => {}
        }
    }
    let mut sizes = sizes.into_iter();
    let (mut out, mut group) = (vec![], 0);
    for (i, at) in places.into_iter().enumerate() {
        while groups.get(group + 1).is_some_and(|g: &[u64; 2]| g[0] <= i as u64 + 1) {
            group += 1;
        }
        let n = groups.get(group).map_or(0, |g| g[1]);
        let len = if same > 0 { n.min(left) * same } else { sizes.by_ref().take(n as usize).sum() };
        left = left.saturating_sub(n);
        if len > 0 {
            out.push((at, len));
        }
    }
    Ok(out)
}

/// Writes over the notes among the items that a phone picture is made of.
fn items<R: Read + Seek>(f: &mut Src<R>, meta: &Box4, over: &mut Vec<(u64, Part)>) -> io::Result<()> {
    let inside = boxes(f, meta.inside + 4..meta.end)?;
    for b in inside.iter().filter(|b| matches!(&b.name, b"xml " | b"bxml")) {
        blank(b, over);
    }
    let find = |name: &[u8; 4]| inside.iter().find(|b| b.name == *name);
    let (Some(list), Some(places)) = (find(b"iinf"), find(b"iloc")) else { return Ok(()) };
    let count = if f.get(list.inside)? == Some([0]) { 2 } else { 4 };
    let (mut notes, mut shown) = (vec![], vec![]);
    for i in boxes(f, list.inside + 4 + count..list.end)? {
        let b = f.all(i.inside..i.end)?;
        let id = if b.first() == Some(&2) { 2 } else { 4 };
        let (Some(n), Some(kind)) = (b.get(4..4 + id), b.get(6 + id..10 + id)) else { continue };
        let xml = |b: &[u8]| b.windows(3).any(|w| w == b"xml");
        match kind {
            b"Exif" => notes.push((num(n, true), true)),
            b"mime" if xml(&b[10 + id..]) => notes.push((num(n, true), false)),
            _ => shown.push(num(n, true)),
        }
    }
    let b = f.all(places.inside..places.end)?;
    let own = find(b"idat").map(|b| b.inside..b.end);
    // Where something is, for real.
    let place = |inner: bool, at: u64, len: u64| {
        let (at, end) = match &own {
            Some(own) if inner => (own.start.saturating_add(at), own.end),
            _ if inner => return None,
            _ => (at, f.len),
        };
        // The last one of a file that broke off is longer than what is there.
        let rest = end.saturating_sub(at);
        Some((at, if len == 0 { rest } else { len.min(rest) }))
    };
    // A damaged list can say that the picture itself is a note, or that both are at the same place, or that a note is
    // where the lists are.
    let lists = inside.iter().filter(|b| b.name != *b"idat").map(|b| (b.start, b.end - b.start));
    let mut kept: Vec<(u64, u64)> = lists.chain([(0, 16)]).collect();
    let _ = item_places(&b, |id, inner, at, len| {
        kept.extend(place(inner, at, len).filter(|_| shown.contains(&id)));
    });
    let _ = item_places(&b, |id, inner, at, len| {
        let Some((_, exif)) = notes.iter().find(|n| n.0 == id) else { return };
        let Some((at, len)) = place(inner, at, len) else { return };
        if kept.iter().any(|k| k.0 < at.saturating_add(len) && at < k.0.saturating_add(k.1)) {
            return;
        }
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

// ---- Matroska and AVI ----

/// How each Matroska file begins.
const EBML: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];
const CLUSTER: [u8; 4] = [0x1f, 0x43, 0xb6, 0x75];
/// The names of everything that a Matroska file is made of.
const PARTS: [[u8; 4]; 8] = [
    CLUSTER,
    [0x11, 0x4d, 0x9b, 0x74],
    [0x15, 0x49, 0xa9, 0x66],
    [0x16, 0x54, 0xae, 0x6b],
    [0x10, 0x43, 0xa7, 0x70],
    [0x1c, 0x53, 0xbb, 0x6b],
    [0x19, 0x41, 0xa4, 0x69],
    [0x12, 0x54, 0xc3, 0x67],
];

/// A piece of a Matroska file.
struct Element {
    name: u64,
    start: u64,
    /// Where what is in it begins.
    inside: u64,
    /// Nothing if the file doesn't say, as it was written live.
    end: Option<u64>,
}

fn element<R: Read + Seek>(f: &mut Src<R>, at: u64, end: u64) -> io::Result<Option<Element>> {
    let b = f.some(at, 12)?;
    let Some(first) = b.first().filter(|b| **b >= 0x10) else { return Ok(None) };
    let long = first.leading_zeros() as usize + 1;
    let Some(size) = b.get(long).filter(|b| **b != 0) else { return Ok(None) };
    let more = size.leading_zeros() as usize + 1;
    let Some(all) = b.get(long..long + more) else { return Ok(None) };
    let most = (1u64 << (7 * more)) - 1;
    let size = num(all, true) & most;
    let inside = at + (long + more) as u64;
    if inside > end {
        return Ok(None);
    }
    // The last one of a recording that broke off is longer than what is there.
    let to = if size == most { None } else { Some((inside + size).min(end)) };
    Ok(Some(Element { name: num(&b[..long], true), start: at, inside, end: to }))
}

/// Puts an empty piece over a stretch of a file.
fn void(r: Range<u64>, over: &mut Vec<(u64, Part)>) {
    let n = r.end - r.start;
    let head = match n {
        0 | 1 => return,
        2..10 => vec![0xec, 0x80 | (n - 2) as u8],
        _ => [&[0xec][..], &(1 << 56 | (n - 9)).to_be_bytes()].concat(),
    };
    let at = r.start + head.len() as u64;
    over.push((r.start, Part::New(head)));
    over.push((at, Part::Fill(0, r.end - at)));
}

/// Videos of the kinds MKV and WebM.
fn matroska<R: Read + Seek>(f: &mut Src<R>, over: &mut Vec<(u64, Part)>) -> io::Result<bool> {
    let (mut at, mut fits) = (0, true);
    while let Some(e) = element(f, at, f.len)? {
        at = match (e.name, e.end) {
            (0x1254_c367 | 0x1549_a966 | 0x1654_ae6b | 0x1941_a469, Some(end)) if has_cluster(f, e.inside..end)? => {
                return Ok(false);
            }
            // The segment, which holds everything else, and a cluster of pictures and sound whose end isn't known.
            (0x1853_8067, _) | (0x1f43_b675, None) => e.inside,
            (_, None) => return Ok(false),
            // Tags. They stay as an empty list, as some programs find their way in a damaged file by it.
            (0x1254_c367, Some(end)) => {
                void(e.inside..end, over);
                end
            }
            // What it says about all of it, about its tracks and each of them, and the files that are attached.
            (0x1549_a966 | 0x1654_ae6b | 0x1941_a469, Some(end)) => {
                fits &= notes(f, e.inside..end, 0, over)?;
                end
            }
            (name, Some(end)) => {
                // Anything else is only found after a wrong length.
                let known =
                    u32::try_from(name).is_ok_and(|n| PARTS.contains(&n.to_be_bytes()) || n == 0xec || n == 0xbf);
                fits &= known || e.start == 0;
                end
            }
        };
    }
    Ok(fits && at == f.len)
}

/// Where the pictures and the sound are in a damaged file: from the name of each cluster to its end, or to the next part
/// of the file if its length is wrong.
fn clusters<R: Read + Seek>(f: &mut Src<R>) -> io::Result<Vec<(u64, u64)>> {
    // The next name of a part from here, and whether it is a cluster.
    fn next<R: Read + Seek>(f: &mut Src<R>, mut at: u64) -> io::Result<(u64, bool)> {
        while at + 4 <= f.len {
            let b = f.some(at, 1 << 20)?;
            if let Some(i) = b.windows(4).position(|w| PARTS.iter().any(|p| p == w)) {
                return Ok((at + i as u64, b[i..i + 4] == CLUSTER));
            }
            at += b.len() as u64 - 3;
        }
        Ok((f.len, false))
    }
    let (mut out, mut at) = (vec![], 0);
    while at < f.len {
        let (from, is_cluster) = next(f, at)?;
        at = from + 4;
        if !is_cluster {
            continue;
        }
        let end = element(f, from, f.len)?.and_then(|e| e.end).unwrap_or(f.len);
        let goes_on = end == f.len || f.get(end)?.is_some_and(|b: [u8; 4]| PARTS.contains(&b));
        let end = if goes_on && end > from { end } else { next(f, at)?.0 };
        out.push((from, end));
        at = end.max(at);
    }
    Ok(out)
}

/// Whether pictures and sound lie inside of what should only be notes. Its length is wrong then.
fn has_cluster<R: Read + Seek>(f: &mut Src<R>, r: Range<u64>) -> io::Result<bool> {
    let mut at = r.start;
    while at < r.end {
        // One that begins just before the end counts as well.
        let b = f.some(at, (r.end + 3 - at).min(1 << 20))?;
        if b.windows(4).any(|w| w == CLUSTER) {
            return Ok(true);
        }
        at += (1 << 20) - 3;
    }
    Ok(false)
}

fn notes<R: Read + Seek>(f: &mut Src<R>, r: Range<u64>, deep: u8, over: &mut Vec<(u64, Part)>) -> io::Result<bool> {
    let (mut at, mut fits) = (r.start, true);
    while let Some(Element { name, start, inside, end: Some(end) }) = element(f, at, r.end)? {
        match name {
            // The programs that made it have to be there.
            0x4d80 | 0x5741 => over.push((inside, Part::Fill(0, end - inside))),
            // Its title and date, the names of this file and of others, what they are numbered by, the name of a track,
            // and a checksum that isn't right any more.
            0x7ba9 | 0x4461 | 0x7384 | 0x73a4 | 0x3c_83ab | 0x3e_83bb | 0x3c_b923 | 0x3e_b923 | 0x536e | 0xbf => {
                void(start..end, over);
            }
            0xae if deep == 0 => fits &= notes(f, inside..end, 1, over)?,
            // An attached file. Subtitles need their fonts.
            0x61a7 => {
                let (mut at, mut font) = (inside, false);
                while let Some(Element { name, inside, end: Some(end), .. }) = element(f, at, end)? {
                    let kind = if name == 0x4660 { f.some(inside, (end - inside).min(99))? } else { vec![] };
                    font |=
                        [&b"font"[..], b"truetype", b"opentype"].iter().any(|w| kind.windows(w.len()).any(|k| k == *w));
                    at = end;
                }
                if !font {
                    void(start..end, over);
                }
            }
            _ => {}
        }
        at = end;
    }
    Ok(fits && at == r.end)
}

/// The note that begins here in a damaged Matroska file, if it is one.
fn element_at(b: &[u8], r: Range<u64>) -> Option<Range<u64>> {
    // A title, a date, the name of a track, the programs, and in the tags the name and the text of each. These names are
    // so short that they are also found by chance, so what follows has to look like it as well.
    let (long, size) = match b.get(..2)? {
        [0x7b, 0xa9]
        | [0x53, 0x6e]
        | [0x4d, 0x80]
        | [0x57, 0x41]
        | [0x45, 0xa3]
        | [0x44, 0x87]
        | [0x46, 0x7e | 0x6e] => (2, None),
        [0x44, 0x61] => (2, Some(8)),
        _ => return None,
    };
    let first = *b.get(long).filter(|b| **b != 0)?;
    let more = first.leading_zeros() as usize + 1;
    let len = num(b.get(long..long + more)?, true) & ((1 << (7 * more)) - 1);
    let inside = long + more;
    let all = b.get(inside..inside + usize::try_from(len).ok().filter(|n| *n <= 64 << 10)?)?;
    let is_note = match size {
        Some(n) => len == n,
        None => std::str::from_utf8(all).is_ok_and(|t| !t.chars().any(|c| c.is_control() && !c.is_whitespace())),
    };
    let end = r.start + (inside + all.len()) as u64;
    (is_note && !all.is_empty() && end <= r.end).then_some(r.start + inside as u64..end)
}

/// The note that begins here in a damaged AVI, if it is one.
fn piece_at(b: &[u8], r: Range<u64>) -> Option<Range<u64>> {
    let (name, len) = (b.get(..4)?, num(b.get(4..8)?, false));
    let is_note =
        name[0] == b'I' && name[1..].iter().all(u8::is_ascii_uppercase) || matches!(name, b"strd" | b"strn" | b"JUNK");
    let end = r.start + 8 + len;
    (is_note && end <= r.end && len <= 64 << 10).then_some(r.start + 8..end)
}

/// Videos of the kind AVI. What goes becomes a piece that is there only to fill the room. Says whether the pieces fit
/// together. If they don't, as in a recording that broke off, everything from there on stays as it is.
fn avi<R: Read + Seek>(f: &mut Src<R>, r: Range<u64>, deep: u8, over: &mut Vec<(u64, Part)>) -> io::Result<bool> {
    let mut at = r.start;
    // How much was found before the pictures. Behind them, it only counts if the pieces fit together up to the end.
    let mut before = None;
    let (mut fits, mut lost) = (true, false);
    while at + 8 <= r.end
        && let Some([name @ .., a, b, c, d]) = f.get::<8>(at)?
    {
        let size = u64::from(u32::from_le_bytes([a, b, c, d]));
        let (inside, end) = (at + 8, at + 8 + size);
        let is_list = matches!(&name, b"RIFF" | b"LIST");
        // Pictures and sound are named after their track, as 00dc and 01wb. Here, they are where no list has them.
        let plays = name[..2].iter().all(u8::is_ascii_digit) || name.starts_with(b"ix") || name == *b"rec ";
        let known = name.iter().all(|c| matches!(c, b' '..=b'~'));
        // The outermost one is often wrong, as nobody needs it.
        if deep > 0 && (end > r.end || plays || !known) || is_list && size < 4 && deep > 0 {
            fits = false;
            break;
        }
        let end = end.min(r.end);
        let list = f.get::<4>(inside)?.filter(|_| is_list && inside + 4 <= end);
        match list.as_ref() {
            Some(b"AVI " | b"AVIX" | b"hdrl" | b"strl" | b"odml") if deep < 4 => {
                if !avi(f, inside + 4..end, deep + 1, over)? {
                    fits = false;
                    break;
                }
            }
            Some(b"movi") => before = before.or(Some(over.len())),
            // What the format itself has: how all of it is, each track, how large it shows, and where everything is.
            _ if matches!(&name, b"avih" | b"strh" | b"strf" | b"vprp" | b"dmlh" | b"idx1" | b"indx") => {}
            _ if deep == 0 => lost = true,
            _ => {
                over.push((at, Part::New(b"JUNK".to_vec())));
                over.push((inside, Part::Fill(0, end - inside)));
            }
        }
        at = end + size % 2;
    }
    if !fits && let Some(before) = before {
        over.truncate(before);
    }
    // What is left over can be a note, too.
    Ok(fits && !lost && at >= r.end)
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

    /// A video with one track of this kind, whose only piece is this, and then something more.
    fn with_track(kind: &[u8; 4], piece: &[u8], more: &[u8]) -> Vec<u8> {
        let full = |b: &[u8]| [&[0; 4], b].concat();
        let top = boxed(b"ftyp", b"mp42\0\0\0\0");
        let moov = |at: usize| {
            let four = |n: usize| (n as u32).to_be_bytes();
            let table = [
                boxed(b"stsz", &full(&[four(0), four(1), four(piece.len())].concat())),
                boxed(b"stsc", &full(&[four(1), four(1), four(1), four(1)].concat())),
                boxed(b"stco", &full(&[four(1), four(at)].concat())),
            ];
            let media = [
                boxed(b"hdlr", &full(&[&[0; 4], kind.as_slice(), &[0; 12], b"SECRETCAM"].concat())),
                boxed(b"minf", &boxed(b"stbl", &table.concat())),
            ];
            boxed(b"moov", &boxed(b"trak", &boxed(b"mdia", &media.concat())))
        };
        let at = top.len() + moov(0).len() + 8;
        [top, moov(at), boxed(b"mdat", piece), more.to_vec()].concat()
    }

    #[test]
    fn what_cameras_add_to_a_video() {
        let has = |b: &[u8], what: &[u8]| b.windows(what.len()).any(|w| w == what);
        // A drone writes down where it is as if that were subtitles.
        for log in ["HOME(11.5, 48.1) SECRET", "[latitude: 48.1] SECRET", "F/2.8, GPS (11.5, 48.1, 18) SECRET"] {
            let out = cleaned(&with_track(b"text", log.as_bytes(), b""));
            assert!(!has(&out, b"48.1") && !has(&out, b"trak"));
        }
        // What people say in a film stays.
        let out = cleaned(&with_track(b"sbtl", b"Your GPS is wrong, home is (not) here", b""));
        assert!(has(&out, b"Your GPS is wrong, home is (not) here") && has(&out, b"trak"));
        // The time of the day goes, and its track begins at zero.
        let out = cleaned(&with_track(b"tmcd", b"1411", b""));
        assert!(!has(&out, b"1411") && has(&out, b"trak"));
        // More boxes, and something that isn't one.
        let notes = [boxed(b"hdlr", &[0; 24]), boxed(b"xml ", b"\0\0\0\0<Device serialNo=\"SECRET\"/>")].concat();
        for more in [
            boxed(b"meta", &[&[0; 4], &notes[..]].concat()),
            boxed(b"uuid", b"0123456789abcdefSECRET"),
            boxed(b"what", b"SECRET"),
            b"\x01\x02SECRET, SECRET and where it was".to_vec(),
        ] {
            let b = with_track(b"vide", b"PICTURE", &more);
            let out = cleaned(&b);
            assert!(has(&out, b"PICTURE"));
            let mut f = Src { from: BufReader::new(Cursor::new(&out)), len: out.len() as u64, at: 0 };
            let all = boxes(&mut f, 0..out.len() as u64).unwrap();
            assert_eq!((all.len(), all[3].end, b.len()), (4, out.len() as u64, out.len()));
        }
        // The pictures of a recording that broke off are still there.
        let b = with_track(b"vide", b"PICTURE", b"\0\x01\0\0mdatMORE PICTURES");
        assert!(has(&cleaned(&b), b"mdatMORE PICTURES"));
    }

    /// Twelve pictures and as many bits of sound, a tenth of a second each. From these to those of them play.
    fn cut(
        codec: &[u8; 4],
        setup: &[u8],
        plays: Range<u32>,
        shift: [u32; 12],
        piece: impl Fn(u32) -> Vec<u8>,
    ) -> Vec<u8> {
        let full =
            |all: &[u32]| [&[0; 4], all.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<_>>().as_slice()].concat();
        let pieces: Vec<u8> = (0..12).flat_map(&piece).collect();
        let size = piece(0).len() as u32;
        let track = |kind: &[u8; 4], name: &[u8; 4], setup: &[u8], from: u32| {
            let mut table = vec![
                boxed(b"stsd", &[full(&[1]), boxed(name, &[&[0; 78], setup].concat())].concat()),
                boxed(b"stts", &full(&[1, 12, 1])),
                boxed(b"stsz", &full(&[size, 12])),
                boxed(b"stsc", &full(&[2, 1, 8, 1, 2, 4, 1])),
                boxed(b"stco", &full(&[2, from, from + 8 * size])),
            ];
            if kind == b"vide" {
                table.push(boxed(b"stss", &full(&[3, 1, 5, 9])));
                table.push(boxed(b"ctts", &full(&[&[12], &shift.map(|n| [1, n]).concat()[..]].concat())));
            }
            let media = [
                boxed(b"mdhd", &full(&[0, 0, 10, 12, 0])),
                boxed(b"hdlr", &[&full(&[0]), kind.as_slice(), &[0; 13]].concat()),
                boxed(b"minf", &boxed(b"stbl", &table.concat())),
            ];
            let list = boxed(b"elst", &full(&[1, plays.end - plays.start, plays.start, 1 << 16]));
            boxed(b"trak", &[boxed(b"edts", &list), boxed(b"mdia", &media.concat())].concat())
        };
        let aac = b"\0\0\0\0\x03\x19\0\0\0\x04\x11\x40\x15\0\0\0\0\0\0\0\0\0\0\0\x05\x02\x12\x10";
        let top = boxed(b"ftyp", b"mp42\0\0\0\0");
        let moov = |at: u32| {
            let sound = track(b"soun", b"mp4a", &boxed(b"esds", aac), at + 12 * size);
            let all = [boxed(b"mvhd", &full(&[0, 0, 10, 2])), track(b"vide", codec, setup, at), sound];
            boxed(b"moov", &all.concat())
        };
        let at = top.len() + moov(0).len() + 8;
        [top, moov(at as u32), boxed(b"mdat", &pieces.repeat(2))].concat()
    }

    #[test]
    fn what_was_cut_off_a_video() {
        let avc = boxed(b"avcC", &[1, 66, 0, 30, 0xff]);
        let hevc = boxed(b"hvcC", &[[1; 21].as_slice(), &[0xff]].concat());
        let as_shown = [0; 12];
        // The fifth is whole, and the sixth and seventh are changes to it. One more plays as times are rounded.
        let piece = |stays: Range<u32>| {
            move |i: u32| {
                [
                    b"\0\0\0\x1c",
                    if stays.contains(&i) { b"ePICTUR " } else { b"eSECRET " }.repeat(3).as_slice(),
                    b"last",
                ]
                .concat()
            }
        };
        let avc_empty = b"\0\0\0\x17\x0c\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\x80\0\0\0\x01\x0a";
        for (codec, setup) in [(b"avc1", &avc), (b"hvc1", &hevc), (b"av01", &avc)] {
            let b = cut(codec, setup, 5..7, as_shown, piece(4..8));
            let out = cleaned(&b);
            assert_eq!(out.len(), b.len());
            let (pictures, sound) = out[out.len() - 24 * 32..].split_at(12 * 32);
            for (i, (p, s)) in pictures.chunks(32).zip(sound.chunks(32)).enumerate() {
                let i = i as u32;
                if (4..8).contains(&i) {
                    assert_eq!((p, s), (&piece(4..8)(i)[..], &piece(4..8)(i)[..]));
                    continue;
                }
                assert_eq!(s, [&[0x20, 0, 0, 0, 0, 0, 0x0e][..], &[0; 25]].concat(), "silence");
                match codec {
                    b"avc1" => assert_eq!(p, avc_empty),
                    b"hvc1" => {
                        assert_eq!((&p[..6], &p[25..]), (&b"\0\0\0\x16\x4c\x01"[..], &b"\x80\0\0\0\x02\x4a\x01"[..]))
                    }
                    _ => assert_eq!((p[0], p[31]), (0x78, 0x80)),
                }
            }
            assert_eq!(bytes_without(&out), out, "there is nothing more to take out");
        }
        // The sixth shows before the fifth, so it needs the ones in front of that.
        let mut shift = as_shown;
        (shift[4], shift[5]) = (2, 0);
        let out = bytes_without(&cut(b"avc1", &avc, 5..7, shift, piece(4..8)));
        let pictures = &out[out.len() - 24 * 32..][..12 * 32];
        assert_eq!(
            pictures.chunks(32).map(|p| p[4] != 0x0c).collect::<Vec<_>>(),
            [vec![true; 8], vec![false; 4]].concat()
        );
        // Without a fresh start at the fifth, everything in front of it stays as well.
        let later = |i: u32| {
            [b"\0\0\0\x1c", if i == 0 { b"ePICTUR " } else { b"APICTUR " }.repeat(3).as_slice(), b"last"].concat()
        };
        let out = bytes_without(&cut(b"avc1", &avc, 5..7, as_shown, later));
        let pictures = &out[out.len() - 24 * 32..][..12 * 32];
        assert_eq!(
            pictures.chunks(32).map(|p| p[4] != 0x0c).collect::<Vec<_>>(),
            [vec![true; 8], vec![false; 4]].concat()
        );
        // Nobody knows what an empty one of these looks like, so they stay, and the sound doesn't.
        let out = bytes_without(&cut(b"vp09", &avc, 5..7, as_shown, piece(4..8)));
        assert!(out[out.len() - 24 * 32..][..12 * 32].chunks(32).enumerate().all(|(i, p)| p == piece(4..8)(i as u32)));
        // All of it plays.
        let b = cut(b"avc1", &avc, 0..12, as_shown, piece(0..12));
        assert_eq!(bytes_without(&b), b);
        // No list in it can make this fail, whatever number it holds.
        let b = cut(b"avc1", &avc, 5..7, as_shown, piece(4..8));
        for at in 0..b.len() - 24 * 32 {
            for with in [0, 1, 0x7f, 0xff] {
                let mut b = b.clone();
                b[at] = with;
                assert_eq!(bytes_without(&b).len(), b.len());
            }
        }
    }

    #[test]
    fn a_video_that_is_wrong_about_its_lengths() {
        let has = |b: &[u8], what: &[u8]| b.windows(what.len()).any(|w| w == what);
        const FILM: &[u8] = b"PICTURE PICTURE PICTURE PICTURE!";
        // Players go by the lists, and don't care that the box with the pictures ends too early.
        let good = with_track(b"vide", FILM, &boxed(b"uuid", b"SECRET"));
        let at = good.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        for len in [8u32, 9, 16, 24, 39, 41, 5000] {
            let mut b = good.clone();
            b[at..at + 4].copy_from_slice(&len.to_be_bytes());
            assert!(has(&bytes_without(&b), FILM), "{len}");
        }
        assert!(has(&cleaned(&good), FILM));
        // An AVI whose recording broke off, or that is wrong about some length.
        let piece = |name: &[u8], len: u32, b: &[u8]| [name, &len.to_le_bytes(), b].concat();
        let note = piece(b"IDIT", 6, b"SECRET");
        let head = piece(b"LIST", 30, &[b"hdrl", &piece(b"avih", 4, b"1234")[..], &note].concat());
        let pictures = piece(b"00dc", FILM.len() as u32, FILM).repeat(2);
        for riff in [0, 1000, u32::MAX] {
            for movi in [0, 3, 4, 5, 20, 44, 50, 1000, u32::MAX] {
                let movi = piece(b"LIST", movi, &[b"movi", &pictures[..]].concat());
                let b = piece(b"RIFF", riff, &[b"AVI ", &head[..], &movi, &piece(b"idx1", 4, b"1234")].concat());
                let out = bytes_without(&b);
                assert_eq!(out.len(), b.len());
                assert!(out.windows(FILM.len()).filter(|w| *w == FILM).count() == 2, "{riff} {movi:?}");
                assert!(!has(&out, b"SECRET"), "{riff} {movi:?}");
            }
        }
        // Tags that claim to go on over the pictures.
        let cluster = [&CLUSTER[..], b"\x93\xe7\x81\0\xa3\x8ePICTURE PICTUR"].concat();
        let tags = |len: u64| [&b"\x12\x54\xc3\x67"[..], &(1 << 56 | len).to_be_bytes(), b"SECRET"].concat();
        let file = |len| {
            [element_of(&EBML, b"\x42\x82\x84webm"), b"\x18\x53\x80\x67\xff".to_vec(), tags(len), cluster.clone()]
                .concat()
        };
        assert!(has(&cleaned(&file(6)), &cluster));
        for len in [20, 31, 1000] {
            assert!(has(&bytes_without(&file(len)), &cluster), "{len}");
        }
    }

    #[test]
    fn notes_go_from_damaged_files_too() {
        let has = |b: &[u8], what: &[u8]| b.windows(what.len()).any(|w| w == what);
        // Every length in the file is wrong once, in several ways.
        let check = |file: &[u8], lengths: &[usize], big: bool| {
            assert!(!has(&bytes_without(file), b"SECRET"));
            for at in lengths {
                for len in [0u32, 1, 7, 8, 9, 20, 60, 5000, u32::MAX] {
                    let mut b = file.to_vec();
                    b[*at..*at + 4].copy_from_slice(&if big { len.to_be_bytes() } else { len.to_le_bytes() });
                    let out = bytes_without(&b);
                    assert!(!has(&out, b"SECRET"), "{at} {len}: {}", String::from_utf8_lossy(&out));
                }
            }
        };
        let names = |b: &[u8], names: &[&[u8; 4]]| -> Vec<usize> {
            (4..b.len() - 4).filter(|i| names.iter().any(|n| b[*i..*i + 4] == **n)).collect()
        };
        const FILM: &[u8] = b"PICTURE PICTURE PICTURE PICTURE!";
        let text = boxed(b"\xa9nam", b"\0\x0c\x15\xc7SECRET NAME");
        let film = with_track(b"vide", FILM, &boxed(b"udta", &[text, boxed(b"titl", b"\0\0\0\0SECRET")].concat()));
        let at =
            names(&film, &[b"mdat", b"moov", b"mvhd", b"trak", b"mdia", b"minf", b"stbl", b"stsz", b"udta", b"titl"]);
        assert!(at.len() > 8);
        check(&film, &at.iter().map(|i| i - 4).collect::<Vec<_>>(), true);
        // A place, as phones write it.
        let note = [&b"SECRET 1 GPS(149.02,-20.25,16) SECRET"[..], b"\0\0\x12+48.8582+002.2945/"].concat();
        let b = [boxed(b"ftyp", b"isom\0\0\0\0"), boxed(b"mdat", &note)].concat();
        let out = bytes_without(&b);
        assert!(!has(&out, b"SECRET") && !has(&out, b"48.85"));

        let piece = |name: &[u8], b: &[u8]| [name, &(b.len() as u32).to_le_bytes(), b].concat();
        let info = piece(b"LIST", &[b"INFO", &piece(b"INAM", b"SECRET")[..]].concat());
        let head = piece(b"LIST", &[b"hdrl", &piece(b"avih", b"1234")[..], &piece(b"IDIT", b"SECRET")].concat());
        let movi = piece(b"LIST", &[b"movi", &piece(b"00dc", FILM)[..]].concat());
        let avi = piece(b"RIFF", &[b"AVI ", &head[..], &info, &movi].concat());
        check(
            &avi,
            &names(&avi, &[b"RIFF", b"LIST", b"avih"]).iter().map(|i| i + 4).chain([4]).collect::<Vec<_>>(),
            false,
        );

        // The lengths in a Matroska file are numbers of another kind, but wrong ones do the same.
        let cluster = [&CLUSTER[..], b"\x93\xe7\x81\0\xa3\x8ePICTURE PICTUR"].concat();
        let tag = element_of(b"\x73\x73", &element_of(b"\x67\xc8", &element_of(b"\x44\x87", b"SECRET")));
        let parts = [
            element_of(b"\x15\x49\xa9\x66", &element_of(b"\x7b\xa9", b"SECRET")),
            element_of(b"\x16\x54\xae\x6b", &element_of(b"\xae", &element_of(b"\x53\x6e", b"SECRET"))),
            cluster.clone(),
            element_of(b"\x12\x54\xc3\x67", &tag),
        ];
        let mkv = [element_of(&EBML, b"\x42\x82\x84webm"), element_of(b"\x18\x53\x80\x67", &parts.concat())].concat();
        for i in names(&mkv, &[&[0x18, 0x53, 0x80, 0x67], &[0x15, 0x49, 0xa9, 0x66], &[0x16, 0x54, 0xae, 0x6b]]) {
            for len in [0, 1, 5, 9, 30, 90, 1000] {
                let mut b = mkv.clone();
                b[i + 11] = len as u8;
                b[i + 10] = (len >> 8) as u8;
                let out = bytes_without(&b);
                assert!(!has(&out, b"SECRET"), "{i} {len}");
                assert!(has(&out, &cluster), "{i} {len}");
            }
        }

        // A JPEG in which the part before the notes is too short, or whose mark is gone.
        let lines = [seg(0xdb, &[7; 65]), seg(0xda, &[1, 1, 0, 0, 63, 0]), vec![1, 2, 0xff, 0xd9]].concat();
        let notes = seg(0xe1, &[b"Exif\0\0".to_vec(), exif(6, true)].concat());
        let b = [vec![0xff, 0xd8], seg(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"), notes, lines.clone()].concat();
        for (at, with) in [(5, 4), (5, 15), (3, 0x46), (2, 0)] {
            let mut b = b.clone();
            b[at] = with;
            assert!(has(&cleaned(&b), &lines), "{at} {with}");
        }
    }

    #[test]
    fn a_recording_that_broke_off_keeps_its_pictures() {
        // By chance, pictures have any four letters in them.
        let mut pictures = vec![0xab_u8; 300_000];
        for (i, name) in [b"data", b"meta", b"uuid", b"udta", b"mvhd", b"avc1", b"moof", b"mdat"].iter().enumerate() {
            pictures[20_000 * (i + 1)..][..4].copy_from_slice(*name);
        }
        let changed = |b: &[u8]| bytes_without(b).iter().zip(b).filter(|(a, b)| a != b).count();
        // One in fragments, as from OBS. It plays up to there.
        let track = with_track(b"vide", b"", b"");
        let at = track.windows(4).position(|w| w == b"trak").unwrap() - 4;
        let end = at + num(&track[at..at + 4], true) as usize;
        let lists = [&track[at..end], &boxed(b"mvex", &boxed(b"trex", &[0; 24]))].concat();
        let part = [boxed(b"moof", &boxed(b"mfhd", &[0; 8])), boxed(b"mdat", &pictures)].concat();
        let note = boxed(b"udta", &boxed(b"\xa9nam", b"\0\x06\x15\xc7SECRET"));
        let film =
            [boxed(b"ftyp", b"isom\0\0\0\0"), boxed(b"moov", &[lists, note].concat()), part.clone(), part].concat();
        for cut in [0, 1, 1000, 299_000, 300_010, 300_030] {
            let b = &film[..film.len() - cut];
            let out = cleaned(b);
            let from = b.windows(4).position(|w| w == b"moof").unwrap();
            assert!(out[from..] == b[from..], "{cut}");
        }
        // Any other one has lost its lists then, but can be repaired.
        let b = [boxed(b"ftyp", b"isom\0\0\0\0"), vec![0, 0x40, 0, 0], b"mdat".to_vec(), pictures].concat();
        assert_eq!(changed(&b), 0);
    }

    #[test]
    fn uncompressed_sound_is_found_whatever_its_length() {
        let four = |n: u32| n.to_be_bytes();
        // Three million pieces of four bytes, in three chunks.
        let table = [
            boxed(b"stsz", &[four(0), four(4), four(3_000_000)].concat()),
            boxed(b"stsc", &[four(0), four(1), four(1), four(1_000_000), four(1)].concat()),
            boxed(b"stco", &[four(0), four(3), four(100), four(5_000_000), four(10_000_000)].concat()),
        ];
        let stbl = boxed(b"stbl", &table.concat());
        let mut f = Src { from: BufReader::new(Cursor::new(&stbl)), len: stbl.len() as u64, at: 0 };
        let b = &boxes(&mut f, 0..stbl.len() as u64).unwrap()[0];
        assert_eq!(samples(&mut f, b).unwrap(), [(100, 4_000_000), (5_000_000, 4_000_000), (10_000_000, 4_000_000)]);
    }

    fn element_of(name: &[u8], b: &[u8]) -> Vec<u8> {
        [name, &(1 << 56 | b.len() as u64).to_be_bytes(), b].concat()
    }

    #[test]
    fn a_matroska_video() {
        let file = |kind: &[u8]| {
            let all = [
                element_of(b"\x46\x6e", b"SECRET.txt"),
                element_of(b"\x46\x60", kind),
                element_of(b"\x46\x5c", b"letters"),
            ];
            element_of(b"\x61\xa7", &all.concat())
        };
        let info = [
            vec![0xbf, 0x84, 1, 2, 3, 4],
            element_of(b"\x2a\xd7\xb1", &[15, 0x42, 0x40]),
            element_of(b"\x7b\xa9", b"SECRET"),
            b"\x44\x61\x88SECRET..".to_vec(),
            element_of(b"\x4d\x80", b"SECRET"),
            element_of(b"\x57\x41", b"SECRET"),
        ];
        let track = [element_of(b"\xd7", &[1]), element_of(b"\x53\x6e", b"SECRET"), element_of(b"\x86", b"V_VP8")];
        let head = element_of(&EBML, b"\x42\x82\x84webm");
        let cluster = b"\x1f\x43\xb6\x75\x01\xff\xff\xff\xff\xff\xff\xff\xe7\x81\0\xa3\x87PICTURE";
        let all = [
            element_of(b"\x15\x49\xa9\x66", &info.concat()),
            element_of(b"\x16\x54\xae\x6b", &element_of(b"\xae", &track.concat())),
            element_of(b"\x19\x41\xa4\x69", &file(b"text/plain")),
            cluster.to_vec(),
            cluster.to_vec(),
            element_of(b"\x12\x54\xc3\x67", b"SECRET PLACE"),
        ]
        .concat();
        // Written at once, and live, when nobody knows yet how long it gets.
        let live = [&head, &b"\x18\x53\x80\x67\xff"[..], &all].concat();
        for b in [[head.clone(), element_of(b"\x18\x53\x80\x67", &all)].concat(), live] {
            let out = cleaned(&b);
            assert_eq!(out.len(), b.len());
            assert_eq!(out.windows(7).filter(|w| w == b"PICTURE").count(), 2);
            assert!(out.windows(5).any(|w| w == b"V_VP8") && !out.windows(7).any(|w| w == b"letters"));
            assert_eq!(bytes_without(&out), out, "there is nothing more to take out");
        }
        let fonts = [head, element_of(b"\x18\x53\x80\x67", &element_of(b"\x19\x41\xa4\x69", &file(b"font/ttf")))];
        assert_eq!(bytes_without(&fonts.concat()), fonts.concat());
    }

    #[test]
    fn an_avi_video() {
        let piece = |name: &[u8; 4], b: &[u8]| {
            let pad = vec![0; b.len() % 2];
            [name.as_slice(), &(b.len() as u32).to_le_bytes(), b, &pad].concat()
        };
        let list = |name: &[u8; 4], kind: &[u8; 4], b: Vec<Vec<u8>>| piece(name, &[kind.to_vec(), b.concat()].concat());
        let (head, track, form) = (piece(b"avih", &[1; 56]), piece(b"strh", &[2; 56]), piece(b"strf", &[3; 40]));
        let (movie, places) = (list(b"LIST", b"movi", vec![piece(b"00dc", b"PICTURE")]), piece(b"idx1", &[4; 16]));
        let make = |secret: bool| {
            let note = |name: &[u8; 4], b: &[u8]| {
                if secret { piece(name, b) } else { piece(b"JUNK", &vec![0; b.len()]) }
            };
            let track = vec![track.clone(), form.clone(), note(b"strd", b"SECRET CAM"), note(b"strn", b"SECRET!")];
            let heads = vec![head.clone(), list(b"LIST", b"strl", track), note(b"IDIT", b"SECRET DAY")];
            list(
                b"RIFF",
                b"AVI ",
                vec![
                    list(b"LIST", b"hdrl", heads),
                    note(b"LIST", b"INFOIART\x06\0\0\0SECRET"),
                    note(b"JUNK", b"SECRET"),
                    movie.clone(),
                    places.clone(),
                ],
            )
        };
        assert_eq!(cleaned(&make(true)), make(false));
        assert_eq!(bytes_without(&make(false)), make(false));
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
            with_track(b"text", b"GPS(1,2)", b"more than that"),
            [
                element_of(&EBML, b"webm"),
                b"\x18\x53\x80\x67\xff".to_vec(),
                element_of(b"\x15\x49\xa9\x66", &element_of(b"\x7b\xa9", b"title")),
                element_of(b"\x19\x41\xa4\x69", &element_of(b"\x61\xa7", &element_of(b"\x46\x60", b"font"))),
            ]
            .concat(),
            b"RIFF\x40\0\0\0AVI LIST\x18\0\0\0hdrlIDIT\x0c\0\0\0day and timeLIST\x08\0\0\0INFOnameJUNK\0\0\0\0"
                .to_vec(),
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
