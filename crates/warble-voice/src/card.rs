// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The sound card: which microphones and speakers there are, and the two threads that keep them fed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfigRange};

use crate::codec::{RATE, UNIT};
use crate::dsp::Resampler;
use crate::jitter::Turn;

/// Sound is mixed in bits of this many samples, a quarter of a unit.
const BIT: usize = 120;
/// How many samples a device is asked to take at once.
const BUFFER: u32 = 128;

/// Ends a thread and waits for it.
pub struct Run {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Run {
    fn start(name: &str, mut f: impl FnMut(&AtomicBool) + Send + 'static) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || {
            hurry();
            f(&s);
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    fn thread(&self) -> std::thread::Thread {
        self.thread.as_ref().expect("it runs until this is dropped").thread().clone()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

/// Asks the system to run this thread before others, because sound can't wait.
fn hurry() {
    #[cfg(windows)]
    // SAFETY: the handle is the one of this thread and needs no closing.
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
    #[cfg(target_os = "macos")]
    // SAFETY: it only changes this thread.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: it only changes this thread. Without the right to it, nothing happens.
    unsafe {
        let id = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, id, -11);
    }
}

/// Lets the thread that talks to a sound card run before others, until this is gone. With its feature `realtime`, cpal does
/// the same, but never gives back what Windows sets aside for it, so every call would leave something behind.
#[derive(Default)]
struct Hurried {
    tried: bool,
    #[cfg(windows)]
    task: Option<windows::Win32::Foundation::HANDLE>,
}

// SAFETY: the handle is made on the thread that calls back, and that thread also drops this.
#[cfg(windows)]
unsafe impl Send for Hurried {}

impl Hurried {
    /// For the thread that this is called on. It counts once.
    fn hurry(&mut self) {
        if !std::mem::replace(&mut self.tried, true) {
            #[cfg(windows)]
            {
                use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
                // SAFETY: the name is a constant that ends in a zero, and the number lives as long as the call.
                self.task = unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Audio"), &mut 0) }.ok();
            }
        }
    }
}

#[cfg(windows)]
impl Drop for Hurried {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            // SAFETY: it came from the call above and is given back once.
            let _ = unsafe { windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(t) };
        }
    }
}

/// The part of the system that has the sound cards.
pub fn host() -> cpal::Host {
    #[cfg(target_os = "linux")]
    for id in [BEST, cpal::HostId::PipeWire] {
        if let Ok(h) = cpal::host_from_id(id)
            && works(&h)
        {
            return h;
        }
    }
    cpal::default_host()
}

/// PipeWire speaks PulseAudio's language too, and that way it also lists microphones that other apps make.
#[cfg(target_os = "linux")]
const BEST: cpal::HostId = cpal::HostId::PulseAudio;

/// The best part of the system for it, if another one had to do until now.
#[cfg(target_os = "linux")]
pub fn better(than: &cpal::Host) -> Option<cpal::Host> {
    (than.id() != BEST).then(|| cpal::host_from_id(BEST).ok()).flatten().filter(works)
}

#[cfg(not(target_os = "linux"))]
pub fn better(_: &cpal::Host) -> Option<cpal::Host> {
    None
}

#[cfg(target_os = "linux")]
fn works(h: &cpal::Host) -> bool {
    h.default_output_device().or_else(|| h.default_input_device()).is_some()
}

pub fn name(d: &cpal::Device) -> String {
    d.description().map(|d| d.name().to_owned()).unwrap_or_default()
}

/// What Linux plays to when there is nothing to hear it with. Nobody has speakers of that name.
pub fn is_nothing(d: &cpal::Device) -> bool {
    cfg!(target_os = "linux") && d.id().is_ok_and(|i| i.id() == "auto_null")
}

/// What an app gets by listening to the speakers is no microphone, though Linux lists it as one.
fn is_echo(d: &cpal::Device) -> bool {
    let id = d.id().map(|i| i.id().to_owned()).unwrap_or_default();
    echoes(&id) || echoes(&name(d))
}

fn echoes(name: &str) -> bool {
    cfg!(target_os = "linux") && (name.ends_with(".monitor") || name.starts_with("Monitor of "))
}

/// The names of all microphones, and of all speakers. The ones that the system would pick come first.
pub fn all(h: &cpal::Host) -> (Vec<String>, Vec<String>) {
    let inputs = h.input_devices().map(Iterator::collect::<Vec<_>>);
    let outputs = h.output_devices().map(Iterator::collect::<Vec<_>>);
    let names = |l: Result<Vec<cpal::Device>, cpal::Error>, input: bool| {
        let usual = find(h, "", input).filter(|d| !is_nothing(d)).map(|d| name(&d));
        let mut names: Vec<String> = usual.filter(|n| !n.is_empty()).into_iter().collect();
        for d in l.unwrap_or_default() {
            let n = name(&d);
            if !n.is_empty() && !(input && is_echo(&d)) && !is_nothing(&d) && !names.contains(&n) {
                names.push(n);
            }
        }
        names
    };
    (names(inputs, true), names(outputs, false))
}

/// The microphone or the speakers with this name, or the ones the system would pick.
pub fn find(h: &cpal::Host, want: &str, input: bool) -> Option<cpal::Device> {
    let all: Option<Vec<cpal::Device>> = match (want.is_empty(), input) {
        (true, _) => None,
        (false, true) => h.input_devices().ok().map(Iterator::collect),
        (false, false) => h.output_devices().ok().map(Iterator::collect),
    };
    let named = all.into_iter().flatten().find(|d| name(d) == want);
    if !input {
        return named.or_else(|| h.default_output_device());
    }
    // Without a microphone, Linux may pick what the speakers play, and everybody would hear themselves.
    let usual = || h.default_input_device().filter(|d| !is_echo(d));
    named.or_else(usual).or_else(|| h.input_devices().ok()?.find(|d| !is_echo(d)))
}

/// The device itself that the system would pick. Windows also has a stand-in for whichever that is, which [`find`] gives
/// because it follows along when the choice changes. But at times it can't be opened though the device can.
#[cfg(windows)]
pub fn itself(h: &cpal::Host, input: bool) -> Option<cpal::Device> {
    let usual = if input { h.default_input_device() } else { h.default_output_device() }?.id().ok()?;
    let is = |d: &cpal::Device| d.id().is_ok_and(|i| i == usual);
    if input { h.input_devices().ok()?.find(is) } else { h.output_devices().ok()?.find(is) }
}

#[cfg(not(windows))]
pub fn itself(_: &cpal::Host, _: bool) -> Option<cpal::Device> {
    None
}

/// Whether the system doesn't let the app have the device. Windows has a switch for that, and says so only by a number.
pub fn denied(e: &cpal::Error) -> bool {
    e.kind() == cpal::ErrorKind::PermissionDenied || cfg!(windows) && e.to_string().contains("-2147024891")
}

/// The way of running a device that needs the least work.
fn pick(all: impl Iterator<Item = SupportedStreamConfigRange>) -> Option<(StreamConfig, SampleFormat)> {
    let rank = |c: &SupportedStreamConfigRange| {
        let format = match c.sample_format() {
            SampleFormat::F32 => 0,
            SampleFormat::I32 | SampleFormat::I24 => 1,
            SampleFormat::I16 => 2,
            _ => 9,
        };
        let rate = u32::from(!(c.min_sample_rate()..=c.max_sample_rate()).contains(&RATE));
        (rate, u32::from(c.channels() != 2), format, c.channels())
    };
    let best = all.filter(|c| rank(c).2 < 9).min_by_key(rank)?;
    let rate = RATE.clamp(best.min_sample_rate(), best.max_sample_rate());
    let size = match best.buffer_size() {
        cpal::SupportedBufferSize::Range { min, max } => BufferSize::Fixed(BUFFER.clamp(*min, *max)),
        cpal::SupportedBufferSize::Unknown => BufferSize::Default,
    };
    Some((StreamConfig { channels: best.channels(), sample_rate: rate, buffer_size: size }, best.sample_format()))
}

pub type Trouble = Box<dyn FnMut(cpal::Error) + Send>;

/// Speakers that play. It stops once this is gone.
pub struct Speakers {
    _stream: cpal::Stream,
    _run: Run,
    pub name: String,
}

/// Calls `mix` for each bit of stereo sound, as late as it can.
pub fn play(
    d: &cpal::Device,
    mut mix: impl FnMut(Turn, &mut [f32]) + Send + 'static,
    trouble: Trouble,
) -> Result<Speakers, cpal::Error> {
    let none = || cpal::Error::with_message(cpal::ErrorKind::UnsupportedConfig, "no format fits");
    let (c, format) = pick(d.supported_output_configs()?).ok_or_else(none)?;
    let ch = usize::from(c.channels);
    let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(c.sample_rate as usize / 4 * ch);
    // The most that the device takes at once.
    let most = Arc::new(AtomicUsize::new(BUFFER as usize));
    let asked = most.clone();
    // What it took the last time.
    let last = Arc::new(AtomicUsize::new(BUFFER as usize));
    let took = last.clone();
    let all = tx.slots();
    let run = Run::start("warble-mix", move |stop| {
        let mut to = [Resampler::new(RATE, c.sample_rate), Resampler::new(RATE, c.sample_rate)];
        let mut bit = [0.0; BIT * 2];
        let mut sides = [vec![], vec![]];
        let one = BIT * c.sample_rate as usize / RATE as usize;
        let mut beat = Beat::new(c.sample_rate, one / 2);
        let begin = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            let filled = (all - tx.slots()) / ch;
            let now = begin.elapsed().as_secs_f64() * 1000.0;
            let Some(turn) = beat.turn(filled, asked.load(Ordering::Relaxed), took.load(Ordering::Relaxed), now) else {
                std::thread::park_timeout(Duration::from_millis(20));
                continue;
            };
            mix(turn, &mut bit);
            for (s, (r, out)) in to.iter_mut().zip(&mut sides).enumerate() {
                let side: Vec<f32> = bit.iter().skip(s).step_by(2).copied().collect();
                out.clear();
                r.run(&side, out);
            }
            let sound = sides[0].iter().zip(&sides[1]).flat_map(|(l, r)| {
                (0..ch).map(move |i| match i {
                    _ if ch == 1 => (l + r) * 0.5,
                    0 => *l,
                    1 => *r,
                    _ => 0.0,
                })
            });
            keep(&mut tx, sound, ch);
            beat.mixed(sides[0].len().min(sides[1].len()));
        }
    })
    .map_err(|e| cpal::Error::with_message(cpal::ErrorKind::Other, e.to_string()))?;
    let thread = run.thread();
    let feed = Feeder { rx, most, last, takes: Takes::new(BUFFER as usize), thread, ch };
    let stream = match format {
        SampleFormat::F32 => output::<f32>(d, c, feed, trouble),
        SampleFormat::I32 => output::<i32>(d, c, feed, trouble),
        SampleFormat::I24 => output::<cpal::I24>(d, c, feed, trouble),
        _ => output::<i16>(d, c, feed, trouble),
    }?;
    stream.play()?;
    Ok(Speakers { _stream: stream, _run: run, name: name(d) })
}

/// Puts sound in line for the other thread. What has no room is left out, but never a part of the channels, or all that
/// comes after would be on the wrong side.
fn keep(tx: &mut rtrb::Producer<f32>, mut sound: impl Iterator<Item = f32>, ch: usize) {
    while tx.slots() >= ch {
        for _ in 0..ch {
            let Some(s) = sound.next() else { return };
            let _ = tx.push(s);
        }
    }
}

/// Hands on what is ready, and silence for the rest. The other thread may be in the middle of putting something in, so
/// only what is there for all channels counts.
fn give<T: Sample + FromSample<f32>>(rx: &mut rtrb::Consumer<f32>, out: &mut [T], ch: usize) {
    for all in out.chunks_mut(ch) {
        let there = rx.slots() >= ch;
        for o in all {
            *o = T::from_sample(if there { rx.pop().unwrap_or(0.0) } else { 0.0 });
        }
    }
}

struct Feeder {
    rx: rtrb::Consumer<f32>,
    most: Arc<AtomicUsize>,
    last: Arc<AtomicUsize>,
    takes: Takes,
    thread: std::thread::Thread,
    ch: usize,
}

/// How much a device takes at once. Some take far more the first time than they ever do again, and all that is kept
/// ready for that would only be a delay.
pub(crate) struct Takes {
    least: usize,
    most: usize,
    /// The most since the last look back, how many times it took something since then, and after how many to look back.
    lately: usize,
    times: u32,
    look: u32,
    began: bool,
}

impl Takes {
    pub(crate) fn new(least: usize) -> Self {
        Self { least, most: least, lately: 0, times: 0, look: 100, began: false }
    }

    /// The device takes `n`. Returns what to keep ready for the next time.
    pub(crate) fn takes(&mut self, n: usize) -> usize {
        if !std::mem::replace(&mut self.began, true) {
            // It fills itself up, and there is nothing ready yet anyway.
            return self.most;
        }
        self.lately = self.lately.max(n);
        self.times += 1;
        if n > self.most {
            // It was too soon to expect less, so it waits longer from now on.
            (self.most, self.lately, self.times, self.look) = (n, 0, 0, self.look.saturating_mul(2));
        } else if self.times >= self.look {
            (self.most, self.lately, self.times) = (self.lately.max(self.least), 0, 0);
        }
        self.most
    }
}

/// When the speakers take something, and with that, when each bit has to be mixed. All numbers are in samples of the device.
pub(crate) struct Beat {
    rate: f64,
    /// How much is kept ready on top of what the device takes at once.
    extra: usize,
    mixed: usize,
    /// When the device would have begun if it had always been as quick as it can, in milliseconds.
    began: Option<f64>,
    seen: f64,
}

/// A device that is later than this stood still, in milliseconds. It won't make up for that.
const STOOD: f64 = 40.0;
/// How quickly it is forgotten how quick the device was. Its clock is never this far off.
const FORGETS: f64 = 0.005;

impl Beat {
    pub(crate) fn new(rate: u32, extra: usize) -> Self {
        Self { rate: f64::from(rate), extra, mixed: 0, began: None, seen: 0.0 }
    }

    /// Where the next bit is, if it has to be mixed now: when less than `asked` and the extra are `filled`. The device
    /// `took` this much the last time.
    pub(crate) fn turn(&mut self, filled: usize, asked: usize, took: usize, now: f64) -> Option<Turn> {
        let full = asked + self.extra;
        if filled >= full {
            return None;
        }
        let took = took.max(1);
        let began = now - self.mixed.saturating_sub(filled) as f64 / self.rate * 1000.0;
        let quickest = self.began.map_or(began, |b| (b + (now - self.seen) * FORGETS).min(began));
        let quickest = if began - quickest > STOOD { began } else { quickest };
        (self.began, self.seen) = (Some(quickest), now);
        let here = f64::from(RATE) / self.rate;
        let done = (filled + took) as f64 - full as f64;
        Some(Turn { takes: took as f64 * here, done: done * here, late: began - quickest })
    }

    pub(crate) fn mixed(&mut self, n: usize) {
        self.mixed += n;
    }
}

fn output<T: SizedSample + FromSample<f32>>(
    d: &cpal::Device,
    c: StreamConfig,
    mut f: Feeder,
    trouble: Trouble,
) -> Result<cpal::Stream, cpal::Error> {
    let mut own = Hurried::default();
    let fill = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
        own.hurry();
        let n = out.len() / f.ch;
        f.last.store(n, Ordering::Relaxed);
        f.most.store(f.takes.takes(n), Ordering::Relaxed);
        give(&mut f.rx, out, f.ch);
        f.thread.unpark();
    };
    d.build_output_stream(c, fill, trouble, Some(Duration::from_secs(3)))
}

/// A microphone that listens. It stops once this is gone.
pub struct Listening {
    _stream: cpal::Stream,
    _run: Run,
    units: Arc<AtomicU32>,
    pub name: String,
}

impl Listening {
    /// How many units it has heard.
    pub fn units(&self) -> u32 {
        self.units.load(Ordering::Relaxed)
    }
}

/// How long ago it may be that something was said which the microphone hands over now. All times are in milliseconds.
#[derive(Default)]
struct Age {
    last: Option<f64>,
    /// How much sound is still missing since the microphone last stood still.
    late: f64,
    /// When it was last looked at whether that comes, and how much was missing then.
    looked: f64,
    then: f64,
}

/// So much later than it was said the sound comes at least, as far as anyone knows.
pub const USUAL: Duration = Duration::from_millis(50);
/// Within this time, what is late begins to come. Otherwise it is lost.
const COMES: f64 = 150.0;

impl Age {
    /// So much sound comes at `now`.
    fn comes(&mut self, sound: f64, now: f64) -> Duration {
        let since = now - self.last.replace(now).unwrap_or(now - sound);
        let oldest = self.late + since.max(sound);
        let late = (self.late + since - sound).max(0.0);
        if late > self.late + 50.0 {
            (self.looked, self.then) = (now, late);
        }
        self.late = late;
        if now - self.looked > COMES {
            if self.then - late < 50.0 {
                self.late = 0.0;
            }
            (self.looked, self.then) = (now, self.late);
        }
        USUAL + Duration::from_secs_f64(oldest / 1000.0)
    }
}

/// Calls `hear` with each unit of stereo sound, as soon as it is there, and with how long ago it may have been said.
pub fn listen(
    d: &cpal::Device,
    mut hear: impl FnMut(&mut [f32], Duration) + Send + 'static,
    trouble: Trouble,
) -> Result<Listening, cpal::Error> {
    let none = || cpal::Error::with_message(cpal::ErrorKind::UnsupportedConfig, "no format fits");
    let (c, format) = pick(d.supported_input_configs()?).ok_or_else(none)?;
    let ch = usize::from(c.channels);
    let (tx, mut rx) = rtrb::RingBuffer::<f32>::new(c.sample_rate as usize / 2 * ch);
    let units = Arc::new(AtomicU32::new(0));
    let count = units.clone();
    let run = Run::start("warble-mic", move |stop| {
        let mut to = [Resampler::new(c.sample_rate, RATE), Resampler::new(c.sample_rate, RATE)];
        let mut held = [vec![], vec![]];
        let (mut age, begin) = (Age::default(), Instant::now());
        while !stop.load(Ordering::Relaxed) {
            let n = rx.slots() / ch;
            if n == 0 {
                std::thread::park_timeout(Duration::from_millis(20));
                continue;
            }
            let age = age.comes(n as f64 * 1000.0 / f64::from(c.sample_rate), begin.elapsed().as_secs_f64() * 1000.0);
            let mut raw = Vec::with_capacity(n * ch);
            raw.extend(std::iter::from_fn(|| rx.pop().ok()).take(n * ch));
            for (s, (r, out)) in to.iter_mut().zip(&mut held).enumerate() {
                let side: Vec<f32> = raw.iter().skip(s.min(ch - 1)).step_by(ch).copied().collect();
                r.run(&side, out);
            }
            while held[0].len().min(held[1].len()) >= UNIT {
                let mut unit = [0.0; UNIT * 2];
                for (i, u) in unit.chunks_exact_mut(2).enumerate() {
                    (u[0], u[1]) = (held[0][i], held[1][i]);
                }
                held.iter_mut().for_each(|h| drop(h.drain(..UNIT)));
                hear(&mut unit, age);
                count.fetch_add(1, Ordering::Relaxed);
            }
        }
    })
    .map_err(|e| cpal::Error::with_message(cpal::ErrorKind::Other, e.to_string()))?;
    let thread = run.thread();
    let stream = match format {
        SampleFormat::F32 => input::<f32>(d, c, tx, thread, trouble),
        SampleFormat::I32 => input::<i32>(d, c, tx, thread, trouble),
        SampleFormat::I24 => input::<cpal::I24>(d, c, tx, thread, trouble),
        _ => input::<i16>(d, c, tx, thread, trouble),
    }?;
    stream.play()?;
    Ok(Listening { _stream: stream, _run: run, units, name: name(d) })
}

fn input<T: SizedSample>(
    d: &cpal::Device,
    c: StreamConfig,
    mut tx: rtrb::Producer<f32>,
    thread: std::thread::Thread,
    trouble: Trouble,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let mut own = Hurried::default();
    let ch = usize::from(c.channels);
    let take = move |pcm: &[T], _: &cpal::InputCallbackInfo| {
        own.hurry();
        keep(&mut tx, pcm.iter().map(|s| f32::from_sample(*s)), ch);
        thread.unpark();
    };
    d.build_input_stream(c, take, trouble, Some(Duration::from_secs(3)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn what_the_speakers_play_is_no_microphone() {
        assert!(echoes("alsa_output.pci-0000_00_1f.3.analog-stereo.monitor") && echoes("Monitor of Built-in Audio"));
        assert!(!echoes("alsa_input.usb-Mic-00.mono") && !echoes("Studio Monitor Mic"));
    }

    /// A fresh account has no cookie yet, and servers refuse one that isn't 256 bytes long.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_fresh_account_reaches_the_sound_server() {
        use std::io::Read;
        for cookie in [None, Some(vec![]), Some(vec![7; 12]), Some(vec![7; 256])] {
            let (app, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
            let good = cookie.clone().filter(|c| c.len() == 256).unwrap_or(vec![0; 256]);
            let asks = std::thread::spawn(move || pulseaudio::Client::new_unix(c"Warble", app, cookie).is_ok());
            let mut head = [0; 20];
            server.read_exact(&mut head).unwrap();
            let mut said = vec![0; u32::from_be_bytes(head[..4].try_into().unwrap()) as usize];
            server.read_exact(&mut said).unwrap();
            drop(server);
            assert!(said.ends_with(&[&[b'x', 0, 0, 1, 0], &good[..]].concat()), "{said:?}");
            assert!(!asks.join().unwrap());
        }
    }

    #[test]
    fn what_comes_late_is_old() {
        // Pieces of any size say nothing about their age, as long as they come evenly.
        for piece in [2.7, 10.0, 100.0] {
            let mut a = Age::default();
            for i in 0..500 {
                let uneven = if i % 7 == 0 { 8.0 } else { 0.0 };
                let old = a.comes(piece, f64::from(i) * piece + uneven).as_secs_f64() * 1000.0;
                assert!(old < 50.0 + piece + 20.0, "{old} ms with {piece}");
            }
        }
        // It stands still for 3 s. Then all of it comes at once, or quickly in pieces.
        for (piece, apart) in [(3000.0, 1.0), (10.0, 0.1), (10.0, 5.0), (20.0, 10.0)] {
            let (mut a, mut said, mut now) = (Age::default(), 0.0, 0.0);
            a.comes(10.0, now);
            now += 3000.0;
            while said < 3000.0 {
                let old = a.comes(piece, now).as_secs_f64() * 1000.0;
                assert!(now - old <= said, "{piece} ms said at {said} count as {old} ms old at {now}");
                said += piece;
                now += apart;
            }
            // After that, it is new again.
            let old = (0..50).map(|i| a.comes(10.0, now + f64::from(i) * 10.0)).last();
            assert!(old.unwrap() < Duration::from_millis(100), "{old:?}");
        }
        // What was said meanwhile is lost.
        let mut a = Age::default();
        a.comes(10.0, 0.0);
        let old = (0..40).map(|i| a.comes(10.0, 3000.0 + f64::from(i) * 10.0)).last();
        assert!(old.unwrap() < Duration::from_millis(100), "{old:?}");
    }

    #[test]
    fn sides_never_swap() {
        for ch in [2, 6] {
            let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(4 * ch);
            let one: Vec<f32> = (1..=ch).map(|c| c as f32).collect();
            let mut out = vec![9f32; 2 * ch];
            // The device asks while the first side is there and the others aren't yet.
            tx.push(one[0]).unwrap();
            give(&mut rx, &mut out, ch);
            assert!(out.iter().all(|s| *s == 0.0), "{out:?}");
            one[1..].iter().for_each(|s| tx.push(*s).unwrap());
            give(&mut rx, &mut out, ch);
            assert_eq!((&out[..ch], out[ch]), (&one[..], 0.0));

            // There is room for a part of the channels only.
            let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(2 * ch + 1);
            keep(&mut tx, one.iter().copied().cycle().take(5 * ch), ch);
            for _ in 0..2 {
                give(&mut rx, &mut out[..ch], ch);
                assert_eq!(out[..ch], one);
            }
            keep(&mut tx, one.iter().copied(), ch);
            give(&mut rx, &mut out[..ch], ch);
            assert_eq!(out[..ch], one);
        }
    }

    #[test]
    fn a_first_gulp_is_forgotten() {
        let mut t = Takes::new(240);
        assert_eq!((t.takes(1056), t.takes(480)), (240, 480));
        // Later, it counts for a while.
        assert_eq!(t.takes(1056), 1056);
        let later: Vec<_> = (0..400).map(|_| t.takes(480)).collect();
        assert_eq!((later[0], later[398], later[399]), (1056, 1056, 480));
        // One that comes back is kept ready for longer.
        assert_eq!(t.takes(960), 960);
        assert!((0..799).all(|_| t.takes(100) == 960));
        assert_eq!(t.takes(100), 240);
    }
}
