// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The sound card: which microphones and speakers there are, and the two threads that keep them fed.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfigRange};

use crate::codec::{RATE, UNIT};
use crate::dsp::Resampler;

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

/// The names of all microphones, and of all speakers.
pub fn all(h: &cpal::Host) -> (Vec<String>, Vec<String>) {
    let inputs = h.input_devices().map(Iterator::collect::<Vec<_>>);
    let outputs = h.output_devices().map(Iterator::collect::<Vec<_>>);
    let names = |l: Result<Vec<cpal::Device>, cpal::Error>, input: bool| {
        let mut names: Vec<String> = vec![];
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
    _run: Option<Run>,
    pub name: String,
}

/// Makes sound bit by bit, the way a device wants it.
struct Maker<F> {
    mix: F,
    to: [Resampler; 2],
    bit: [f32; BIT * 2],
    sides: [Vec<f32>; 2],
    ch: usize,
}

impl<F: FnMut(&mut [f32])> Maker<F> {
    fn new(mix: F, c: &StreamConfig) -> Self {
        let to = [Resampler::new(RATE, c.sample_rate), Resampler::new(RATE, c.sample_rate)];
        Self { mix, to, bit: [0.0; BIT * 2], sides: [vec![], vec![]], ch: usize::from(c.channels) }
    }

    fn next(&mut self, mut put: impl FnMut(f32)) {
        (self.mix)(&mut self.bit);
        for (s, (r, out)) in self.to.iter_mut().zip(&mut self.sides).enumerate() {
            let side: Vec<f32> = self.bit.iter().skip(s).step_by(2).copied().collect();
            out.clear();
            r.run(&side, out);
        }
        for (l, r) in self.sides[0].iter().zip(&self.sides[1]) {
            for i in 0..self.ch {
                put(match i {
                    _ if self.ch == 1 => (l + r) * 0.5,
                    0 => *l,
                    1 => *r,
                    _ => 0.0,
                });
            }
        }
    }
}

/// Calls `mix` for each bit of stereo sound, as late as it can.
pub fn play(
    d: &cpal::Device,
    mix: impl FnMut(&mut [f32]) + Send + 'static,
    trouble: Trouble,
) -> Result<Speakers, cpal::Error> {
    let none = || cpal::Error::with_message(cpal::ErrorKind::UnsupportedConfig, "no format fits");
    let (c, format) = pick(d.supported_output_configs()?).ok_or_else(none)?;
    let maker = Maker::new(mix, &c);
    // Windows asks for the next 10 ms while it still has more than that, so there is time to make them right then. The
    // others ask for so little so late that it has to lie ready.
    let (source, run) = if cfg!(windows) { (Source::now(maker), None) } else { Source::ready(maker, &c)? };
    let stream = match format {
        SampleFormat::F32 => output::<f32>(d, c, source, trouble),
        SampleFormat::I32 => output::<i32>(d, c, source, trouble),
        SampleFormat::I24 => output::<cpal::I24>(d, c, source, trouble),
        _ => output::<i16>(d, c, source, trouble),
    }?;
    stream.play()?;
    Ok(Speakers { _stream: stream, _run: run, name: name(d) })
}

/// Where a device gets its sound from.
enum Source {
    /// It is made when the device asks for it.
    Now(Box<dyn FnMut(&mut VecDeque<f32>) + Send>, VecDeque<f32>),
    /// Another thread keeps it ready.
    Ready(Feeder),
}

impl Source {
    fn now(mut m: Maker<impl FnMut(&mut [f32]) + Send + 'static>) -> Self {
        Self::Now(Box::new(move |left| m.next(|s| left.push_back(s))), VecDeque::new())
    }

    fn ready(
        mut m: Maker<impl FnMut(&mut [f32]) + Send + 'static>,
        c: &StreamConfig,
    ) -> Result<(Self, Option<Run>), cpal::Error> {
        let (ch, rate) = (m.ch, c.sample_rate as usize);
        let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(rate / 4 * ch);
        // The most that the device takes at once.
        let most = Arc::new(AtomicUsize::new(BUFFER as usize));
        let asked = most.clone();
        let all = tx.slots();
        let run = Run::start("warble-mix", move |stop| {
            let one = BIT * rate / RATE as usize;
            while !stop.load(Ordering::Relaxed) {
                let filled = (all - tx.slots()) / ch;
                if filled >= asked.load(Ordering::Relaxed) + one / 2 {
                    std::thread::park_timeout(Duration::from_millis(20));
                    continue;
                }
                m.next(|s| _ = tx.push(s));
            }
        })
        .map_err(|e| cpal::Error::with_message(cpal::ErrorKind::Other, e.to_string()))?;
        let thread = run.thread();
        Ok((Self::Ready(Feeder { rx, most, takes: Takes::new(BUFFER as usize), thread, ch }), Some(run)))
    }

    fn fill<T: Sample + FromSample<f32>>(&mut self, out: &mut [T]) {
        match self {
            Self::Now(make, left) => {
                while left.len() < out.len() {
                    make(left);
                }
                let n = out.len();
                out.iter_mut().zip(left.drain(..n)).for_each(|(o, s)| *o = T::from_sample(s));
            }
            Self::Ready(f) => {
                f.most.store(f.takes.takes(out.len() / f.ch), Ordering::Relaxed);
                for o in out {
                    *o = T::from_sample(f.rx.pop().unwrap_or(0.0));
                }
                f.thread.unpark();
            }
        }
    }
}

struct Feeder {
    rx: rtrb::Consumer<f32>,
    most: Arc<AtomicUsize>,
    takes: Takes,
    thread: std::thread::Thread,
    ch: usize,
}

/// How much a device takes at once. Some take far more the first time than they ever do again, and all that is kept
/// ready for that would only be a delay.
struct Takes {
    least: usize,
    most: usize,
    /// The most since the last look back, how many times it took something since then, and after how many to look back.
    lately: usize,
    times: u32,
    look: u32,
}

impl Takes {
    fn new(least: usize) -> Self {
        Self { least, most: least, lately: 0, times: 0, look: 100 }
    }

    /// The device takes `n`. Returns what to keep ready for the next time.
    fn takes(&mut self, n: usize) -> usize {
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

fn output<T: SizedSample + FromSample<f32>>(
    d: &cpal::Device,
    c: StreamConfig,
    mut from: Source,
    trouble: Trouble,
) -> Result<cpal::Stream, cpal::Error> {
    let fill = move |out: &mut [T], _: &cpal::OutputCallbackInfo| from.fill(out);
    d.build_output_stream(c, fill, trouble, Some(Duration::from_secs(3)))
}

/// A microphone that listens. It stops once this is gone.
pub struct Listening {
    _stream: cpal::Stream,
    _run: Run,
    pub name: String,
}

/// Calls `hear` with each unit of stereo sound, as soon as it is there.
pub fn listen(
    d: &cpal::Device,
    mut hear: impl FnMut(&mut [f32]) + Send + 'static,
    trouble: Trouble,
) -> Result<Listening, cpal::Error> {
    let none = || cpal::Error::with_message(cpal::ErrorKind::UnsupportedConfig, "no format fits");
    let (c, format) = pick(d.supported_input_configs()?).ok_or_else(none)?;
    let ch = usize::from(c.channels);
    let (tx, mut rx) = rtrb::RingBuffer::<f32>::new(c.sample_rate as usize / 2 * ch);
    let run = Run::start("warble-mic", move |stop| {
        let mut to = [Resampler::new(c.sample_rate, RATE), Resampler::new(c.sample_rate, RATE)];
        let mut held = [vec![], vec![]];
        while !stop.load(Ordering::Relaxed) {
            let n = rx.slots() / ch;
            if n == 0 {
                std::thread::park_timeout(Duration::from_millis(20));
                continue;
            }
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
                hear(&mut unit);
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
    Ok(Listening { _stream: stream, _run: run, name: name(d) })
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
    let take = move |pcm: &[T], _: &cpal::InputCallbackInfo| {
        for s in pcm {
            let _ = tx.push(f32::from_sample(*s));
        }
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

    #[test]
    fn what_is_made_right_then_has_no_holes() {
        let c = StreamConfig { channels: 2, sample_rate: RATE, buffer_size: BufferSize::Default };
        let (mut n, mut heard) = (0.0, vec![]);
        let mix = move |bit: &mut [f32]| {
            for s in bit.chunks_exact_mut(2) {
                n += 1.0;
                s.copy_from_slice(&[n, -n]);
            }
        };
        let mut from = Source::now(Maker::new(mix, &c));
        for frames in [1056, 480, 480, 7, 0, 441] {
            let mut out = vec![0f32; frames * 2];
            from.fill(&mut out);
            heard.extend(out);
        }
        assert!(heard.chunks_exact(2).enumerate().all(|(i, s)| s == [i as f32 + 1.0, -(i as f32 + 1.0)]));
    }

    #[test]
    fn a_first_gulp_is_forgotten() {
        let mut t = Takes::new(240);
        assert_eq!(t.takes(1056), 1056);
        let later: Vec<_> = (0..200).map(|_| t.takes(480)).collect();
        assert_eq!((later[0], later[199]), (1056, 480));
        // One that comes back is kept ready for longer.
        assert_eq!(t.takes(960), 960);
        assert!((0..399).all(|_| t.takes(100) == 960));
        assert_eq!(t.takes(100), 240);
    }
}
