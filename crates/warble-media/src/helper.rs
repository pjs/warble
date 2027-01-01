// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The part that runs in the locked-down process. Everything here may fall to a bad file, and nothing here matters.

use std::collections::BTreeMap;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use image::codecs::{gif::GifDecoder, jpeg::JpegEncoder, png::PngDecoder, webp::WebPDecoder};
use image::metadata::Orientation;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage, imageops};
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::video::well_known::CODEC_ID_H264;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo, Track, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::units::Time;
use warble_screen::code::{Decode, Decoder};
use warble_voice::Resampler;
use warble_voice::codec::Decoder as Opus;

use crate::lock;
use crate::wire::{Job, Say};

type Res<T> = Result<T, u8>;

const HUGE: u8 = 1;
const BROKEN: u8 = 2;

/// Pixels that all frames of a moving picture have together, at the size they are shown at.
const MOVING: u64 = if cfg!(fuzzing) { SLOW } else { 120_000_000 };

/// Pixels that all frames have together at their own size. Shown small, a tiny file could otherwise go on for minutes.
const WORK: u64 = if cfg!(fuzzing) { SLOW } else { 600_000_000 };

/// After this long, a moving picture has to do with the frames that are there. A helper that takes much longer is ended,
/// and then a slow computer would show nothing at all.
const LONG: Duration = Duration::from_secs(8);

/// Looking for mistakes with junk data makes everything a hundred times slower.
const SLOW: u64 = 10_000_000;

/// The way to the app.
struct Pipe {
    from: Box<dyn Read + Send>,
    to: Box<dyn Write + Send>,
}

#[derive(Clone)]
struct Host(Arc<Mutex<Pipe>>);

impl Host {
    fn say(&self, s: &Say) -> Res<()> {
        let mut p = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        s.send(&mut p.to).map_err(|_| BROKEN)
    }

    fn next(&self) -> io::Result<Job> {
        Job::read(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner).from)
    }

    fn want(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut p = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Say::Want { at, len: len as u32 }.send(&mut p.to)?;
        match Job::read(&mut p.from)? {
            Job::Bytes(b) if b.len() <= len => Ok(b),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

/// A file that the app reads for us.
struct Far {
    host: Host,
    size: u64,
    at: u64,
    piece: Vec<u8>,
    start: u64,
}

const PIECE: usize = 256 << 10;

impl Far {
    fn new(host: &Host, size: u64) -> Self {
        Self { host: host.clone(), size, at: 0, piece: vec![], start: 0 }
    }
}

impl Read for Far {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.size || to.is_empty() {
            return Ok(0);
        }
        if self.at < self.start || self.at >= self.start + self.piece.len() as u64 {
            self.piece = self.host.want(self.at, PIECE)?;
            self.start = self.at;
        }
        let from = &self.piece[(self.at - self.start) as usize..];
        let n = from.len().min(to.len());
        to[..n].copy_from_slice(&from[..n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Far {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.size.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl MediaSource for Far {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.size)
    }
}

/// Runs the helper until the app closes its end. Nothing is read before the system has locked it down.
pub fn run() -> i32 {
    if let Err(e) = lock::down() {
        eprintln!("the helper couldn't be locked down, so it opens nothing: {e}");
        return 2;
    }
    let host =
        Host(Arc::new(Mutex::new(Pipe { from: Box::new(BufReader::new(io::stdin())), to: Box::new(io::stdout()) })));
    work(&host);
    let _ = io::stdout().flush();
    0
}

fn work(host: &Host) {
    while let Ok(job) = host.next() {
        let r = match job {
            Job::Look { size, fit, most } => look(host, size, fit, most),
            Job::Shrink { size, side } => shrink(host, size, side),
            Job::Still { size, side, most } => still(host, size, side, most),
            Job::Ask { size } => ask(host, size),
            Job::Play { size, from } => play(host, size, from),
            Job::Bytes(_) => Err(BROKEN),
        };
        if host.say(&r.map_or_else(Say::Fail, |()| Say::Done)).is_err() {
            break;
        }
    }
}

/// Opens one file in every way there is, with an app that gives it whatever it asks for.
#[cfg(fuzzing)]
pub(crate) fn junk(file: &[u8]) {
    #[derive(Clone)]
    struct App(Arc<Mutex<(Vec<u8>, std::collections::VecDeque<u8>)>>);
    impl Read for App {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            self.0.lock().unwrap().1.read(to)
        }
    }
    impl Write for App {
        fn write(&mut self, said: &[u8]) -> io::Result<usize> {
            let (file, jobs) = &mut *self.0.lock().unwrap();
            // Only what it asks for is short enough to come in one piece, and only that needs an answer.
            if let Ok(Say::Want { at, len }) = Say::read(&mut &*said) {
                let from = file.get(usize::try_from(at).unwrap_or(usize::MAX)..).unwrap_or_default();
                Job::Bytes(from[..from.len().min(len as usize)].to_vec()).send(jobs)?;
            }
            Ok(said.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    if size_of(file).is_ok_and(|(_, w, h, _)| u64::from(w) * u64::from(h) > SLOW / 4) {
        return;
    }
    let size = file.len() as u64;
    for job in [
        Job::Look { size, fit: (400, 300), most: 1 << 20 },
        Job::Shrink { size, side: 64 },
        Job::Still { size, side: 64, most: 4000 },
        Job::Ask { size },
        Job::Play { size, from: 0 },
        Job::Play { size, from: 1500 },
    ] {
        let mut jobs = std::collections::VecDeque::new();
        job.send(&mut jobs).unwrap();
        let app = App(Arc::new(Mutex::new((file.to_vec(), jobs))));
        work(&Host(Arc::new(Mutex::new(Pipe { from: Box::new(app.clone()), to: Box::new(app) }))));
    }
}

// ---- pictures ----

fn broken<E>(_: E) -> u8 {
    BROKEN
}

/// The formats whose decoders are written in Rust.
fn format_of(b: &[u8]) -> Option<ImageFormat> {
    image::guess_format(b)
        .ok()
        .filter(|f| matches!(f, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif))
}

fn bytes(host: &Host, size: u64) -> Res<Vec<u8>> {
    if size > 200 << 20 {
        return Err(HUGE);
    }
    let mut b = vec![];
    Far::new(host, size).read_to_end(&mut b).map_err(broken)?;
    Ok(b)
}

/// The size of a picture the way it is meant to be seen.
fn size_of(b: &[u8]) -> Res<(ImageFormat, u32, u32, Orientation)> {
    let f = format_of(b).ok_or(BROKEN)?;
    let mut d = ImageReader::with_format(Cursor::new(b), f).into_decoder().map_err(broken)?;
    let (w, h) = d.dimensions();
    if w == 0 || h == 0 {
        return Err(BROKEN);
    }
    let way = d.orientation().unwrap_or(Orientation::NoTransforms);
    let turned = matches!(
        way,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    Ok(if turned { (f, h, w, way) } else { (f, w, h, way) })
}

fn first(b: &[u8], f: ImageFormat, way: Orientation, most: u64) -> Res<DynamicImage> {
    let mut r = ImageReader::with_format(Cursor::new(b), f);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(most.saturating_mul(8).max(64 << 20));
    r.limits(limits);
    let mut i = r.decode().map_err(broken)?;
    i.apply_orientation(way);
    Ok(i)
}

fn smaller(i: RgbaImage, fit: (u32, u32)) -> RgbaImage {
    let (w, h) = i.dimensions();
    let by = (f64::from(fit.0) / f64::from(w)).min(f64::from(fit.1) / f64::from(h));
    if by >= 1.0 {
        return i;
    }
    let side = |n: u32| ((f64::from(n) * by).round() as u32).max(1);
    // Far away from the final size the fast way is good enough, and the last step is done well.
    let (tw, th) = (side(w), side(h));
    let i = if w > tw * 4 { imageops::thumbnail(&i, tw * 2, th * 2) } else { i };
    imageops::resize(&i, tw, th, imageops::FilterType::CatmullRom)
}

/// The frames of a moving picture, one by one. A huge one doesn't move, as each frame takes as much memory as a whole
/// picture, and a tiny file can ask for any number of them.
fn frames(b: &[u8], f: ImageFormat, pixels: u64) -> Option<image::Frames<'_>> {
    if pixels > crate::MOST_PIXELS {
        return None;
    }
    let c = Cursor::new(b);
    match f {
        ImageFormat::Gif => {
            let mut d = GifDecoder::new(c).ok()?;
            // Each frame says how large it is, too. It takes room beside the picture so far and the one it becomes.
            let mut limits = image::Limits::no_limits();
            limits.max_alloc = Some(pixels * 4 * 3 + (256 << 10));
            d.set_limits(limits).ok()?;
            Some(d.into_frames())
        }
        ImageFormat::WebP => {
            let d = WebPDecoder::new(c).ok()?;
            d.has_animation().then(|| d.into_frames())
        }
        ImageFormat::Png => {
            let d = PngDecoder::new(c).ok()?;
            d.is_apng().ok()?.then(|| d.apng().ok().map(AnimationDecoder::into_frames)).flatten()
        }
        _ => None,
    }
}

fn look(host: &Host, size: u64, fit: (u32, u32), most: u64) -> Res<()> {
    let b = bytes(host, size)?;
    let (f, w, h, way) = size_of(&b)?;
    let pixels = u64::from(w) * u64::from(h);
    if pixels > most {
        return Err(HUGE);
    }
    let send = |i: RgbaImage, ms: u32| {
        let i = smaller(i, fit);
        let n = u64::from(i.width()) * u64::from(i.height());
        host.say(&Say::Image { width: i.width(), height: i.height(), ms, rgba: i.into_raw() }).map(|()| n)
    };
    let (mut sent, mut count, mut work) = (0, 0, 0);
    let began = Instant::now();
    let mut held = None;
    for f in frames(&b, f, pixels).into_iter().flatten().map_while(Result::ok) {
        let (n, by) = f.delay().numer_denom_ms();
        // Browsers show very short frames for a tenth of a second, and people have made their pictures for that.
        let ms = n / by.max(1);
        let next = (f.into_buffer(), if ms <= 10 { 100 } else { ms });
        if let Some((i, ms)) = held.replace(next) {
            sent += send(i, ms)?;
            count += 1;
        }
        work += pixels;
        if sent > MOVING || work > WORK || began.elapsed() > LONG {
            break;
        }
    }
    match held {
        // A single frame has nothing to wait for.
        Some((i, ms)) => send(i, if count == 0 { 0 } else { ms })?,
        None => send(first(&b, f, way, most)?.into_rgba8(), 0)?,
    };
    Ok(())
}

fn shrink(host: &Host, size: u64, side: u32) -> Res<()> {
    let b = bytes(host, size)?;
    let (f, w, h, way) = size_of(&b)?;
    if u64::from(w) * u64::from(h) > crate::MOST_PIXELS * 2 {
        return Err(HUGE);
    }
    let i = first(&b, f, way, crate::MOST_PIXELS * 2)?.into_rgba8();
    let short = w.min(h);
    let i = imageops::crop_imm(&i, (w - short) / 2, (h - short) / 2, short, short).to_image();
    let i = smaller(i, (side, side));
    let mut png = Cursor::new(vec![]);
    i.write_to(&mut png, ImageFormat::Png).map_err(broken)?;
    host.say(&Say::Small(png.into_inner()))
}

fn still(host: &Host, size: u64, side: u32, most: u32) -> Res<()> {
    let b = bytes(host, size)?;
    let (f, w, h, way) = size_of(&b)?;
    if u64::from(w) * u64::from(h) > crate::MOST_PIXELS * 2 {
        return Err(HUGE);
    }
    let i = first(&b, f, way, crate::MOST_PIXELS * 2)?.into_rgba8();
    host.say(&Say::Small(light(i, side, most as usize)?))
}

/// A JPEG that has no more bytes than it may. What doesn't fit gets coarser first, and then smaller.
fn light(i: RgbaImage, side: u32, most: usize) -> Res<Vec<u8>> {
    let mut i = smaller(i, (side, side));
    // A JPEG has no see-through parts, so they become white, like the page the picture is from.
    for p in i.pixels_mut() {
        let a = u32::from(p.0[3]);
        for c in &mut p.0[..3] {
            *c = ((u32::from(*c) * a + 255 * (255 - a)) / 255) as u8;
        }
    }
    let mut side = side.min(i.width().max(i.height()));
    loop {
        let rgb = DynamicImage::ImageRgba8(i.clone()).into_rgb8();
        for quality in [75, 60, 45] {
            let mut out = vec![];
            JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb).map_err(broken)?;
            if out.len() <= most {
                return Ok(out);
            }
        }
        side = side * 3 / 4;
        if side < 16 {
            return Err(HUGE);
        }
        i = smaller(i, (side, side));
    }
}

// ---- sound and clips ----

/// Stereo at 48 kHz from any track.
struct Ears {
    id: u32,
    by: Voice,
    /// One for each ear, when the sound has another rate.
    turn: Option<[Resampler; 2]>,
    rate: u32,
}

enum Voice {
    Any(Box<dyn AudioDecoder>),
    Opus(Box<Opus>),
}

impl Ears {
    fn new(t: &Track) -> Option<Self> {
        let p = t.codec_params.as_ref()?.audio()?;
        let by = if p.codec == CODEC_ID_OPUS {
            Voice::Opus(Box::new(Opus::new().ok()?))
        } else {
            let how = AudioDecoderOptions::default();
            Voice::Any(symphonia::default::get_codecs().make_audio_decoder(p, &how).ok()?)
        };
        Some(Self { id: t.id, by, turn: None, rate: 48000 })
    }

    fn hear(&mut self, p: &symphonia::core::packet::Packet) -> Vec<f32> {
        let mut out = vec![];
        match &mut self.by {
            Voice::Opus(d) => {
                let _ = d.decode(&p.data, &mut out);
            }
            Voice::Any(d) => {
                let Ok(b) = d.decode(p) else { return out };
                let (n, rate) = (b.spec().channels().count(), b.spec().rate());
                let mut all = vec![0.0f32; b.samples_interleaved()];
                b.copy_to_slice_interleaved(&mut all);
                if n == 0 || rate == 0 {
                    return out;
                }
                let both = all.chunks_exact(n).flat_map(|c| match c {
                    [m] => [*m, *m],
                    [l, r] => [*l, *r],
                    // The centre and the sides go to both ears.
                    [l, r, more @ ..] => {
                        let m = more.iter().sum::<f32>() * 0.5;
                        [(l + m) * 0.7, (r + m) * 0.7]
                    }
                    [] => [0.0, 0.0],
                });
                if rate == 48000 {
                    out.extend(both);
                } else {
                    if self.turn.is_none() || self.rate != rate {
                        self.turn = Some([Resampler::new(rate, 48000), Resampler::new(rate, 48000)]);
                        self.rate = rate;
                    }
                    let both: Vec<f32> = both.collect();
                    if let Some(turn) = &mut self.turn {
                        let [mut l, mut r] = [vec![], vec![]];
                        for (i, (t, to)) in turn.iter_mut().zip([&mut l, &mut r]).enumerate() {
                            t.run(&both.iter().skip(i).step_by(2).copied().collect::<Vec<_>>(), to);
                        }
                        out.extend(l.iter().zip(&r).flat_map(|(l, r)| [*l, *r]));
                    }
                }
            }
        }
        out
    }
}

/// Pictures from an H.264 track, in the order they are shown.
struct Eyes {
    id: u32,
    dec: Decoder,
    /// What the decoder needs to know before the first picture.
    head: Vec<u8>,
    /// How many bytes say how long a part is.
    long: usize,
    /// When the pictures that are still inside the decoder are due.
    times: BTreeMap<u32, ()>,
    /// By how many seconds decoding has fallen behind the clip.
    late: f64,
    last: u32,
    /// It waits for a picture that needs no earlier one.
    lost: bool,
}

const START: [u8; 4] = [0, 0, 0, 1];

impl Eyes {
    fn new(t: &Track) -> Option<Self> {
        let p = t.codec_params.as_ref()?.video()?;
        if p.codec != CODEC_ID_H264 {
            return None;
        }
        // The box that says how the track is packed: how long the lengths are, then the parts that come first.
        let c = &p.extra_data.first()?.data;
        let long = usize::from(c.get(4)? & 3) + 1;
        let (mut head, mut at) = (vec![], 5);
        for mask in [31, 255] {
            let n = c.get(at)? & mask;
            at += 1;
            for _ in 0..n {
                let len = usize::from(u16::from_be_bytes([*c.get(at)?, *c.get(at + 1)?]));
                head.extend_from_slice(&START);
                head.extend_from_slice(c.get(at + 2..at + 2 + len)?);
                at += 2 + len;
            }
        }
        Some(Self {
            id: t.id,
            dec: Decoder::new().ok()?,
            head,
            long,
            times: BTreeMap::new(),
            late: 0.0,
            last: 0,
            lost: false,
        })
    }

    /// The parts of a packet.
    fn parts<'a>(&self, mut b: &'a [u8]) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let long = self.long;
        std::iter::from_fn(move || {
            let n = b.get(..long)?.iter().fold(0usize, |n, b| n << 8 | usize::from(*b));
            let part = b.get(long..long.checked_add(n)?)?;
            b = &b[long + n..];
            Some(part)
        })
    }

    /// Whether decoding may begin with this packet.
    fn is_key(&self, b: &[u8]) -> bool {
        self.parts(b).any(|p| p.first().is_some_and(|t| t & 31 == 5))
    }

    /// Whether no other picture needs this one.
    fn is_spare(&self, b: &[u8]) -> bool {
        self.parts(b).all(|p| p.first().is_some_and(|t| t & 0x60 == 0))
    }

    /// Like `see`, but leaves out pictures while this computer is too slow for all of them, first the ones that no
    /// other needs. The sound comes from the same thread, and it must never run dry.
    fn keep_up(&mut self, b: &[u8], at: u32) -> Option<(u32, warble_screen::Picture)> {
        self.lost = (self.lost || self.late > 0.6) && !self.is_key(b);
        if self.lost || self.late > 0.1 && self.is_spare(b) {
            return None;
        }
        let began = Instant::now();
        let p = self.see(b, at);
        // Handing the picture over takes some time, too.
        self.late = (self.late + began.elapsed().as_secs_f64() * 1.25).min(1.0);
        if let Some((at, _)) = &p {
            let gap = at.saturating_sub(std::mem::replace(&mut self.last, *at));
            self.late = (self.late - f64::from(gap) / 1000.0).max(0.0);
        }
        p
    }

    fn see(&mut self, b: &[u8], at: u32) -> Option<(u32, warble_screen::Picture)> {
        let mut out = std::mem::take(&mut self.head);
        for part in self.parts(b) {
            out.extend_from_slice(&START);
            out.extend_from_slice(part);
        }
        self.times.insert(at, ());
        let mut p = warble_screen::Picture::default();
        let got = self.dec.decode(&out, &mut p);
        // The picture that comes out is always the earliest that hasn't been shown.
        got.ok()?.then(|| self.times.pop_first().map(|(t, ())| (t, p))).flatten()
    }
}

struct Film {
    from: Box<dyn FormatReader>,
    ears: Option<Ears>,
    eyes: Option<Eyes>,
    size: (u32, u32),
    ms: u32,
}

fn millis(t: Time) -> u32 {
    (t.as_secs_f64() * 1000.0).clamp(0.0, f64::from(u32::MAX)) as u32
}

fn film(host: &Host, size: u64) -> Res<Film> {
    let s = MediaSourceStream::new(Box::new(Far::new(host, size)), Default::default());
    let from = symphonia::default::get_probe()
        .probe(&Hint::new(), s, Default::default(), Default::default())
        .map_err(broken)?;
    let ears = from.first_track(TrackType::Audio).and_then(Ears::new);
    let eyes = from.first_track(TrackType::Video).and_then(Eyes::new);
    if from.first_track(TrackType::Video).is_some() && eyes.is_none() {
        // The sound of a film without the film would be odd.
        return Err(BROKEN);
    }
    let long = |t: &Track| Some(millis(t.time_base?.calc_duration(t.duration?)?));
    let ms = from.tracks().iter().filter_map(long).max().unwrap_or(0);
    let v = from.first_track(TrackType::Video).and_then(|t| t.codec_params.as_ref()?.video());
    let size = v.map_or((0, 0), |v| (v.width.unwrap_or(0).into(), v.height.unwrap_or(0).into()));
    if ears.is_none() && eyes.is_none() { Err(BROKEN) } else { Ok(Film { from, ears, eyes, size, ms }) }
}

enum Bit {
    Seen(u32, warble_screen::Picture),
    Heard(u32, Vec<f32>),
}

impl Film {
    /// Jumps to a moment, or to the last picture before it that needs no earlier one.
    fn go(&mut self, to: u32) {
        let jump = |f: &mut Box<dyn FormatReader>, to: u32| {
            let time = Time::try_from_secs_f64(f64::from(to) / 1000.0)?;
            f.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: None }).ok()
        };
        let Some(eyes) = &self.eyes else {
            jump(&mut self.from, to);
            return;
        };
        let base = self.from.tracks().iter().find(|t| t.id == eyes.id).and_then(|t| t.time_base);
        for back in [2_000, 6_000, 15_000, 60_000, u32::MAX] {
            let (begin, mut key) = (to.saturating_sub(back), None);
            jump(&mut self.from, begin);
            while let Ok(Some(p)) = self.from.next_packet() {
                let at = base.and_then(|b| b.calc_time(p.pts)).map_or(0, millis);
                if p.track_id == eyes.id {
                    if at > to {
                        break;
                    }
                    key = if eyes.is_key(&p.data) { Some(at) } else { key };
                }
            }
            if key.is_some() || begin == 0 {
                jump(&mut self.from, key.unwrap_or(0));
                return;
            }
        }
    }

    fn next(&mut self) -> Option<Bit> {
        loop {
            let p = self.from.next_packet().ok()??;
            let base = self.from.tracks().iter().find(|t| t.id == p.track_id)?.time_base;
            let at = base.and_then(|b| b.calc_time(p.pts)).map_or(0, millis);
            if let Some(e) = self.eyes.as_mut().filter(|e| e.id == p.track_id) {
                if let Some((at, p)) = e.keep_up(&p.data, at) {
                    return Some(Bit::Seen(at, p));
                }
            } else if let Some(e) = self.ears.as_mut().filter(|e| e.id == p.track_id) {
                let s = e.hear(&p);
                if !s.is_empty() {
                    return Some(Bit::Heard(at, s));
                }
            }
        }
    }
}

fn ask(host: &Host, size: u64) -> Res<()> {
    let mut head = vec![0; 64.min(size as usize)];
    Far::new(host, size).read_exact(&mut head).map_err(broken)?;
    if format_of(&head).is_some() {
        let b = bytes(host, size)?;
        let (f, width, height, _) = size_of(&b)?;
        let pixels = (u64::from(width) * u64::from(height)).max(1);
        let most = (MOVING / pixels + 2).min(1000) as usize;
        let more = frames(&b, f, pixels).map_or(1, |f| f.take(most).take_while(Result::is_ok).count() as u32);
        return host.say(&Say::What { kind: 1, width, height, more: more.max(1), still: vec![] });
    }
    let mut f = film(host, size)?;
    if f.eyes.is_none() {
        return host.say(&Say::What { kind: 2, width: 0, height: 0, more: f.ms, still: vec![] });
    }
    // Many clips begin in the dark, so the still comes from a little later.
    let mut best = None;
    let mut seen = 0;
    while let Some(b) = f.next() {
        if let Bit::Seen(at, p) = b {
            let light = p.planes[0].iter().step_by(97).map(|y| u64::from(*y)).sum::<u64>();
            let light = light / (p.planes[0].len() as u64 / 97 + 1);
            best = Some(p);
            seen += 1;
            if (light > 40 && at >= 300) || seen > 90 {
                break;
            }
        }
    }
    let p = best.ok_or(BROKEN)?;
    let (width, height) = if f.size.0 > 0 && f.size.1 > 0 { f.size } else { (p.width, p.height) };
    let i = RgbaImage::from_raw(p.width, p.height, p.rgba().map_err(broken)?).ok_or(BROKEN)?;
    let still = light(i, 640, crate::STILL)?;
    host.say(&Say::What { kind: 3, width, height, more: f.ms, still })
}

/// A picture of a clip, about as large as it shows in the chat, at two pixels for each point.
fn for_chat(p: &warble_screen::Picture) -> (u32, u32, Vec<u8>) {
    let by = (p.width / 864).max(p.height / 648).max(1);
    let (w, h) = ((p.width / by) & !1, (p.height / by) & !1);
    if by == 1 || w == 0 || h == 0 {
        return (p.width, p.height, p.planes.concat());
    }
    let mut out = Vec::with_capacity((w * h * 3 / 2) as usize);
    let (by, area) = (by as usize, by * by);
    let mut sums = vec![0u32; w as usize];
    for (plane, (stride, k)) in p.planes.iter().zip(p.strides.iter().zip([1, 2, 2])) {
        let sums = &mut sums[..(w / k) as usize];
        for lines in plane.chunks(*stride as usize * by).take((h / k) as usize) {
            sums.fill(0);
            for line in lines.chunks(*stride as usize) {
                for (sum, some) in sums.iter_mut().zip(line.chunks_exact(by)) {
                    *sum += some.iter().map(|b| u32::from(*b)).sum::<u32>();
                }
            }
            out.extend(sums.iter().map(|s| (s / area) as u8));
        }
    }
    (w, h, out)
}

fn play(host: &Host, size: u64, from: u32) -> Res<()> {
    let mut f = film(host, size)?;
    if from > 0 {
        f.go(from);
    }
    let mut begun = false;
    while let Some(b) = f.next() {
        match b {
            // After a jump the decoder has to start at an earlier picture, which nobody needs to see.
            Bit::Seen(at, _) if at + 200 < from => {}
            Bit::Seen(at, p) => {
                let (width, height, planes) = for_chat(&p);
                host.say(&Say::Video { at, width, height, planes })?;
            }
            Bit::Heard(at, mut s) => {
                if !begun {
                    // The sound sets the pace, so it has to begin exactly where the clip was told to.
                    let early = (u64::from(from.saturating_sub(at)) * 48 * 2) as usize;
                    if early >= s.len() {
                        continue;
                    }
                    s.drain(..early);
                    let late = (u64::from(at.saturating_sub(from)) * 48 * 2) as usize;
                    s.splice(0..0, std::iter::repeat_n(0.0, late.min(48000 * 4)));
                    begun = true;
                }
                host.say(&Say::Sound(s))?;
            }
        }
    }
    Ok(())
}
