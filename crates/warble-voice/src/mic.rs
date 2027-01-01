// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the microphone hears, without the echo, the noise and the pauses.

use nnnoiseless::DenoiseState;
use sonora::config::{AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, MaxProcessingRate, Pipeline};
use sonora::{AudioProcessing, AudioProcessingBuilder, Config, StreamConfig};

use crate::codec::{RATE, UNIT};
use crate::dsp::meter;
use crate::echo::Echo;
use crate::near::{self, Near};

/// How the sound of the microphone is worked on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cleanup {
    pub echo: bool,
    pub noise: bool,
    pub gain: bool,
    pub stereo: bool,
    /// How loud the microphone is made before anything else, where 1 changes nothing.
    pub volume: f32,
    /// How loud something has to be to open the microphone, from 0 to 1, or nothing to work it out.
    pub gate: Option<f32>,
    /// The microphone opens with a key.
    pub push: bool,
    /// How long it stays open after the key goes up, in milliseconds.
    pub release: u32,
}

impl Default for Cleanup {
    fn default() -> Self {
        Self { echo: true, noise: true, gain: true, stereo: false, volume: 1.0, gate: None, push: false, release: 200 }
    }
}

impl Cleanup {
    fn channels(&self) -> usize {
        if self.stereo { 2 } else { 1 }
    }
}

/// How many samples later the voice comes out where the echo is taken out.
const LATE: usize = 430;
/// How many units before the first word go out with it, so that it isn't cut off.
const BEFORE: usize = 3;
/// By how many dB everyone is turned down before their volume is evened out, which is how much quieter the loudest get.
const DOWN: f32 = 12.0;
/// How long the microphone stays open between words, in units.
const HANG: u32 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gate {
    Shut,
    /// It has just opened. The units from right before belong to it.
    Opens,
    Open,
    /// This is the last unit for now.
    Last,
}

pub struct Mic {
    set: Cleanup,
    parts: Parts,
    echo: Echo,
    near: Near,
    /// How much is taken from before the echo was taken out, from 0 to 1.
    past: f32,
    /// The end of what each channel was before that, because it takes a moment.
    late: Vec<Vec<f32>>,
    noise: Vec<Box<DenoiseState<'static>>>,
    /// The loudness of the room when nobody talks.
    floor: f32,
    units: u32,
    sure: u32,
    hang: u32,
    before: std::collections::VecDeque<Vec<f32>>,
    /// How loud it was before cleaning, for the meter.
    pub level: f32,
    /// Someone talks, whether or not the microphone is open.
    pub speech: bool,
}

/// Each part of the work by itself, because what takes the echo out isn't always listened to.
struct Parts {
    low: AudioProcessing,
    echo: AudioProcessing,
    /// Takes less of the echo out, for when both ends talk. It is only there if echo is taken out at all.
    gentle: Option<AudioProcessing>,
    gain: AudioProcessing,
}

impl Parts {
    fn new(c: &Cleanup) -> Self {
        let build_with = |builder: AudioProcessingBuilder, config: Config| {
            let pipeline =
                Pipeline { maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz, ..Pipeline::default() };
            builder
                .config(Config { pipeline, ..config })
                .capture_config(StreamConfig::new(RATE, c.channels() as u16))
                .render_config(StreamConfig::new(RATE, 1))
                .build()
        };
        let build = |config: Config| build_with(AudioProcessing::builder(), config);
        // It gets the sound already turned down, because by itself it only makes voices louder, never quieter.
        let gain = GainController2 {
            adaptive_digital: Some(AdaptiveDigital {
                max_gain_db: 30.0 + DOWN,
                initial_gain_db: 3.0 + DOWN,
                max_gain_change_db_per_second: 12.0,
                max_output_noise_level_dbfs: -46.0,
                ..AdaptiveDigital::default()
            }),
            ..GainController2::default()
        };
        let echo = EchoCanceller { enforce_high_pass_filtering: false, ..EchoCanceller::default() };
        Self {
            low: build(Config {
                high_pass_filter: (c.echo || c.noise).then(HighPassFilter::default),
                ..Config::default()
            }),
            echo: build(Config { echo_canceller: c.echo.then(|| echo.clone()), ..Config::default() }),
            gentle: c.echo.then(|| {
                let builder = AudioProcessing::builder().echo_canceller3_config(near::gentle());
                build_with(builder, Config { echo_canceller: Some(echo), ..Config::default() })
            }),
            gain: build(Config { gain_controller2: c.gain.then_some(gain), ..Config::default() }),
        }
    }
}

/// Some drivers send a sample that is no number now and then. Everything here remembers what it heard, so a single one
/// would stay in it for good.
fn sane(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

/// Lets one part work on each channel in place.
fn work(part: &mut AudioProcessing, channels: &mut [Vec<f32>]) {
    let from = channels.to_vec();
    let input: Vec<&[f32]> = from.iter().map(Vec::as_slice).collect();
    let mut output: Vec<&mut [f32]> = channels.iter_mut().map(Vec::as_mut_slice).collect();
    if let Err(e) = part.process_capture_f32(&input, &mut output) {
        tracing::debug!("the sound wasn't cleaned: {e:?}");
    }
}

impl Mic {
    pub fn new(set: Cleanup) -> Self {
        Self {
            parts: Parts::new(&set),
            echo: Echo::default(),
            near: Near::default(),
            past: 0.0,
            late: vec![vec![0.0; LATE]; set.channels()],
            noise: (0..set.channels()).map(|_| DenoiseState::new()).collect(),
            set,
            floor: 0.002,
            units: 0,
            sure: 0,
            hang: 0,
            before: std::collections::VecDeque::new(),
            level: 0.0,
            speech: false,
        }
    }

    pub fn set(&mut self, set: Cleanup) {
        let build = |c: &Cleanup| (c.echo, c.noise, c.gain, c.stereo);
        let (old, new) = (build(&self.set), build(&set));
        self.set = set;
        if old != new {
            self.parts = Parts::new(&set);
            self.late = vec![vec![0.0; LATE]; set.channels()];
            self.noise = (0..set.channels()).map(|_| DenoiseState::new()).collect();
            self.before.clear();
        }
    }

    pub fn channels(&self) -> usize {
        self.set.channels()
    }

    /// The sound comes out somewhere else from now on.
    pub fn has_new_speakers(&mut self) {
        self.echo.start_over();
        self.near = Near::default();
    }

    /// One unit of what the speakers play, in one channel, so that it can be taken out of what the microphone hears.
    pub fn hears_speakers(&mut self, unit: &[f32]) {
        if self.set.echo {
            let mut out = [0.0; UNIT];
            for part in [Some(&mut self.parts.echo), self.parts.gentle.as_mut()].into_iter().flatten() {
                let _ = part.process_render_f32(&[unit], &mut [&mut out]);
            }
            self.echo.plays(unit);
            self.near.plays(unit);
        }
    }

    /// Cleans one unit in place, and says whether it should be sent. `key` is whether the talk key is down.
    pub fn run(&mut self, pcm: &mut [f32], key: bool) -> Gate {
        let n = self.channels();
        assert_eq!(pcm.len(), UNIT * n);
        pcm.iter_mut().for_each(|s| *s = sane(*s * self.set.volume));
        let peak = pcm.iter().fold(0f32, |m, s| m.max(s.abs()));
        self.level = peak.max(self.level * 0.85);

        let part = |c: usize| pcm.iter().skip(c).step_by(n).copied().collect::<Vec<f32>>();
        let mut parts: Vec<Vec<f32>> = (0..n).map(part).collect();
        work(&mut self.parts.low, &mut parts);
        if self.set.echo {
            self.echo.hears(&parts[0]);
            self.take_echo(&mut parts);
        }
        if self.set.gain {
            let k = 10f32.powf(-DOWN / 20.0);
            parts.iter_mut().flatten().for_each(|s| *s *= k);
            work(&mut self.parts.gain, &mut parts);
        }

        let mut voice = 0f32;
        for (p, d) in parts.iter_mut().zip(&mut self.noise) {
            // The network that finds the noise knows sound as whole numbers.
            let big: Vec<f32> = p.iter().map(|s| s * 32767.0).collect();
            let mut out = [0.0; UNIT];
            voice = voice.max(d.process_frame(&mut out, &big));
            if self.set.noise {
                p.iter_mut().zip(out).for_each(|(p, o)| *p = o / 32767.0);
            }
        }
        for (c, p) in parts.iter().enumerate() {
            pcm.iter_mut().skip(c).step_by(n).zip(p).for_each(|(s, p)| *s = *p);
        }
        self.gate(pcm, voice, key)
    }

    fn take_echo(&mut self, parts: &mut [Vec<f32>]) {
        for (late, p) in self.late.iter_mut().zip(&*parts) {
            late.extend_from_slice(p);
        }
        let mut soft = parts.to_vec();
        let _ = self.parts.echo.set_stream_delay_ms(20);
        work(&mut self.parts.echo, parts);
        if let Some(gentle) = &mut self.parts.gentle {
            let _ = gentle.set_stream_delay_ms(20);
            work(gentle, &mut soft);
            let all: Vec<&[f32]> = self.late.iter().map(|l| &l[..UNIT]).collect();
            self.near.mix(&all, parts, &soft);
        }
        // Without an echo, the voice stays as it was. Once that is certain, it changes over a tenth of a second, so that
        // nobody hears it. Before, it has to be quick: the first word is at stake, or an echo.
        let to = if self.echo.is_clean() { 1.0 } else { 0.0 };
        let step = if self.echo.is_none() { 10.0 } else { 100.0 } / RATE as f32;
        let from = self.past;
        for (late, p) in self.late.iter_mut().zip(parts) {
            self.past = from;
            for (p, was) in p.iter_mut().zip(late.drain(..UNIT)) {
                self.past = if self.past < to { (self.past + step).min(to) } else { (self.past - step).max(to) };
                *p += (was - *p) * self.past;
            }
        }
    }

    fn gate(&mut self, pcm: &[f32], voice: f32, key: bool) -> Gate {
        self.units = self.units.saturating_add(1);
        let loud = (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt();
        if voice < 0.3 {
            // The floor sinks fast and rises slowly, so that a long word doesn't become a part of it.
            let k = if loud < self.floor { 0.2 } else { 0.01 };
            self.floor += (loud - self.floor) * k;
        }
        let over = match self.set.gate {
            // An even loudness that the user picked counts alone.
            Some(g) => meter(self.level) >= g,
            // In the first second the network hasn't got used to the room yet and takes any noise for a voice.
            None if self.units < 100 => voice > 0.9 && loud > 0.002,
            None => (voice > 0.55 && loud > self.floor * 1.8 && loud > 0.0006) || voice > 0.9 && loud > 0.002,
        };
        self.sure = if over { self.sure + 1 } else { 0 };
        self.speech = self.sure >= 2 || (over && self.hang > 0);

        let was = self.hang > 0;
        let on = if self.set.push { key } else { self.speech };
        if on {
            let release = if self.set.push { self.set.release.div_ceil(10) } else { HANG };
            self.hang = release + 1;
        } else {
            self.hang = self.hang.saturating_sub(1);
        }
        let is = self.hang > 0;
        if !is && !was {
            self.before.push_back(pcm.to_vec());
            if self.before.len() > BEFORE {
                self.before.pop_front();
            }
        }
        match (was, is) {
            (false, false) => Gate::Shut,
            (false, true) => Gate::Opens,
            (true, true) => Gate::Open,
            (true, false) => Gate::Last,
        }
    }

    /// Nobody gets to hear what was heard until now.
    pub fn forget_before(&mut self) {
        self.before.clear();
    }

    /// What was heard right before the microphone opened.
    pub fn before(&mut self) -> Vec<Vec<f32>> {
        if self.set.push {
            self.before.clear()
        }
        self.before.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::tests::{hum, power};
    use crate::echo::tests::talk;

    fn noise(n: usize, loud: f32) -> Vec<f32> {
        let mut x = 1u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x as f32 / u32::MAX as f32 - 0.5) * 2.0 * loud
        };
        (0..n).map(|_| next()).collect()
    }

    #[test]
    fn it_opens_for_a_key_and_shuts_after() {
        let mut m = Mic::new(Cleanup { push: true, release: 50, ..Cleanup::default() });
        let mut got = vec![];
        for i in 0..40 {
            let mut pcm = vec![0.01; UNIT];
            got.push(m.run(&mut pcm, (10..20).contains(&i)));
        }
        assert_eq!(got[9], Gate::Shut);
        assert_eq!(got[10], Gate::Opens);
        assert_eq!(got[24], Gate::Open);
        assert_eq!(got[25], Gate::Last);
        assert_eq!(got[26], Gate::Shut);
    }

    /// Whether someone is loud or quiet, the others hear them about the same after a few seconds.
    #[test]
    fn evens_out_the_volume() {
        let voice = hum(800, 1);
        let ends = [0.05, 0.25, 1.5].map(|k| {
            let mut m = Mic::new(Cleanup { noise: false, echo: false, ..Cleanup::default() });
            let mut out = vec![];
            for c in voice.chunks(UNIT) {
                let mut pcm: Vec<f32> = c.iter().map(|s| (s * k).clamp(-1.0, 1.0)).collect();
                m.run(&mut pcm, false);
                out.extend(pcm);
            }
            10.0 * power(&out[500 * UNIT..]).log10()
        });
        let (low, high) = ends.iter().fold((f32::MAX, f32::MIN), |(l, h), x| (l.min(*x), h.max(*x)));
        assert!(high - low < 5.0 && high < -18.0, "{ends:?} dB");
    }

    #[test]
    fn noise_goes_and_doesnt_open_it() {
        let mut m = Mic::new(Cleanup { gain: false, ..Cleanup::default() });
        let mut left = vec![];
        let mut open = 0;
        for c in noise(300 * UNIT, 0.05).chunks(UNIT) {
            let mut pcm = c.to_vec();
            open += u32::from(m.run(&mut pcm, false) != Gate::Shut);
            left.extend(pcm);
        }
        let end = &left[200 * UNIT..];
        assert!(power(end) < 0.1 * 0.05 * 0.05 / 3.0, "{}", power(end));
        assert!(open < 10, "open for {open} of 300 units");
    }

    #[test]
    fn a_set_gate_goes_by_loudness() {
        let mut m = Mic::new(Cleanup { gate: Some(0.6), noise: false, gain: false, echo: false, ..Cleanup::default() });
        let quiet = (0..50).map(|_| m.run(&mut vec![0.005; UNIT], false)).filter(|g| *g != Gate::Shut).count();
        assert_eq!(quiet, 0);
        let voice = hum(50, 1);
        let loud = voice.chunks(UNIT).map(|c| m.run(&mut c.to_vec(), false)).filter(|g| *g != Gate::Shut).count();
        assert!(loud > 40, "{loud}");
    }

    #[test]
    fn the_speakers_are_taken_out() {
        let mut m = Mic::new(Cleanup { noise: false, gain: false, ..Cleanup::default() });
        let played = hum(600, 1);
        let (mut heard, mut left) = (vec![], vec![]);
        for (i, c) in played.chunks(UNIT).enumerate() {
            m.hears_speakers(c);
            // It reaches the microphone 30 ms later and quieter.
            let mut pcm: Vec<f32> = match i.checked_sub(3) {
                Some(j) => played[j * UNIT..(j + 1) * UNIT].iter().map(|s| s * 0.4).collect(),
                None => vec![0.0; UNIT],
            };
            heard.extend_from_slice(&pcm);
            m.run(&mut pcm, false);
            left.extend(pcm);
        }
        let end = 400 * UNIT;
        let r = power(&left[end..]) / power(&heard[end..]);
        assert!(r < 0.02, "{r} of the echo is left");
    }

    #[test]
    fn a_headset_keeps_every_word() {
        // Someone else begins to talk, and then both do.
        let set = Cleanup { noise: false, gain: false, push: true, ..Cleanup::default() };
        let (mut m, mut plain) = (Mic::new(set), Mic::new(Cleanup { echo: false, ..set }));
        let (far, near, hiss) = (talk(7, 3000), talk(99, 3000), noise(3000 * UNIT, 0.0005));
        let (mut all, mut lost) = (0, 0);
        for (i, (f, n)) in far.chunks(UNIT).zip(near.chunks(UNIT)).enumerate() {
            m.hears_speakers(if i < 100 { &[0.0; UNIT] } else { f });
            let mut own = hiss[i * UNIT..(i + 1) * UNIT].to_vec();
            if i >= 500 {
                own.iter_mut().zip(n).for_each(|(o, n)| *o += n);
            }
            let mut same = own.clone();
            m.run(&mut own, true);
            plain.run(&mut same, true);
            all += u32::from(power(&same) > 1e-3);
            lost += u32::from(power(&same) > 1e-3 && power(&own) < power(&same) / 16.0);
        }
        assert!(all > 500 && lost * 50 < all, "{lost} of {all}");
    }

    /// Words with a pitch and a tone color, which change with each syllable, and hisses between them.
    fn words(seed: u32, pitch: f32) -> Vec<f32> {
        let mut x = seed;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as f32 / u32::MAX as f32
        };
        let (mut out, mut turn) = (vec![], 0f32);
        while out.len() < 3000 * UNIT {
            let (n, loud) = (6000 + (next() * 8000.0) as usize, 0.04 + next() * 0.08);
            let (high, low, up) = (pitch * (0.85 + next() * 0.4), 300.0 + next() * 500.0, 1000.0 + next() * 1500.0);
            let near = |f: f32, to: f32| (-((f - to) / 180.0).powi(2)).exp();
            let color: Vec<f32> =
                (1..20).map(|h| high * h as f32).map(|f| near(f, low) + 0.5 * near(f, up) + 60.0 / f).collect();
            for i in 0..n {
                let at = i as f32 / n as f32;
                turn = (turn + high * (1.0 + 0.1 * at) / RATE as f32).fract();
                let tone = |(h, c): (usize, &f32)| (std::f32::consts::TAU * turn * (h + 1) as f32).sin() * c;
                let bow = (std::f32::consts::PI * at).sin().sqrt();
                out.push(color.iter().enumerate().map(tone).sum::<f32>() * loud * bow);
            }
            let hiss = if next() < 0.4 { 3000 } else { 0 };
            out.extend((0..hiss).map(|_| (next() - 0.5) * 0.05));
            let pause = if next() < 0.1 { 20_000.0 } else { 1000.0 + next() * 3000.0 };
            out.extend(std::iter::repeat_n(0.0, pause as usize));
        }
        out.truncate(3000 * UNIT);
        out
    }

    /// What a microphone hears of small speakers in a room, which bend loud sounds.
    fn in_a_room(played: &[f32]) -> Vec<f32> {
        let bent: Vec<f32> = played.iter().map(|s| (s * 4.0).tanh() / 4.0).collect();
        let taps = noise(40, 0.5);
        (0..played.len())
            .map(|i| {
                let at = |d: usize| i.checked_sub(d).map_or(0.0, |i| bent[i]);
                let late = taps.iter().enumerate().map(|(n, t)| at(2200 + n * n * 5) * t * 0.9f32.powi(n as i32));
                at(2160) + late.sum::<f32>()
            })
            .collect()
    }

    /// Returns how much of the words is lost while both ends talk, and how loud the echo stays while only the other does.
    fn both_ends(set: Cleanup, two: bool) -> (f32, f32) {
        let (mut m, mut plain) = (Mic::new(set), Mic::new(Cleanup { echo: false, ..set }));
        if !two {
            m.parts.gentle = None;
        }
        let n = m.channels();
        let (far, near) = (words(7, 190.0), words(99, 110.0));
        let (back, hiss) = (in_a_room(&far), noise(3000 * UNIT, 0.0005));
        let (mut all, mut lost, mut left, mut units) = (0, 0, 0.0, 0);
        for i in 0..3000 {
            let unit = i * UNIT..(i + 1) * UNIT;
            m.hears_speakers(&far[unit.clone()]);
            // The other end talks by itself for a while first.
            let own = unit.clone().map(|t| hiss[t] + if i < 1500 { 0.0 } else { near[t] });
            let mut same: Vec<f32> = own.clone().flat_map(|s| vec![s; n]).collect();
            let mut pcm: Vec<f32> = own.zip(&back[unit]).flat_map(|(s, e)| vec![s + e; n]).collect();
            m.run(&mut pcm, true);
            plain.run(&mut same, true);
            if i >= 1500 && power(&same) > 1e-3 {
                all += 1;
                lost += u32::from(power(&pcm) < power(&same) / 16.0);
            } else if (500..1500).contains(&i) {
                left += power(&pcm);
                units += 1;
            }
        }
        (lost as f32 / all as f32, left / units as f32)
    }

    #[test]
    fn both_ends_can_talk() {
        let set = Cleanup { noise: false, gain: false, push: true, ..Cleanup::default() };
        let (lost, left) = both_ends(set, false);
        for stereo in [false, true] {
            let (less, same) = both_ends(Cleanup { stereo, ..set }, true);
            assert!(less < 0.16 && less < lost * 0.45, "{less} is lost, and {lost} without the gentle one");
            assert!(same < left * 1.5, "{same} of the echo stays, and {left} without the gentle one");
        }
    }

    #[test]
    fn nobody_hears_the_change() {
        // What was before the echo was taken out has to be as late as what comes out of that.
        let mut m = Mic::new(Cleanup { gain: false, noise: false, ..Cleanup::default() });
        let said = noise(200 * UNIT, 0.1);
        let mut out = vec![];
        for c in said.chunks(UNIT) {
            m.hears_speakers(&[0.0; UNIT]);
            let mut parts = vec![c.to_vec()];
            m.take_echo(&mut parts);
            out.extend(parts.remove(0));
        }
        let end = 100 * UNIT..200 * UNIT;
        let same: f32 = end.clone().map(|i| out[i] * said[i - LATE]).sum();
        let all: f32 = end.map(|i| said[i] * said[i]).sum();
        assert!(same > all * 0.9, "{same} of {all}");
    }

    const ALONE: Cleanup = Cleanup {
        echo: true,
        noise: false,
        gain: false,
        stereo: false,
        volume: 1.0,
        gate: None,
        push: true,
        release: 200,
    };

    /// Someone talks in a room with this much echo from the first moment on, or is silent, and the other end begins
    /// after `from` units. Returns what goes out, what should, and the echo, unit by unit as a power.
    fn begins(far: &[f32], near: Option<&[f32]>, echo: f32, from: usize) -> Vec<[f32; 3]> {
        let (mut m, mut plain) = (Mic::new(ALONE), Mic::new(Cleanup { echo: false, ..ALONE }));
        let mut played = vec![0.0; from * UNIT];
        played.extend_from_slice(&far[..800 * UNIT]);
        let (back, hiss) = (in_a_room(&played), noise(played.len(), 0.0005));
        let mut all = [vec![], vec![0.0; LATE], vec![0.0; LATE]];
        for i in 0..played.len() / UNIT {
            let unit = i * UNIT..(i + 1) * UNIT;
            m.hears_speakers(&played[unit.clone()]);
            let mut own: Vec<f32> = unit.clone().map(|t| hiss[t] + near.map_or(0.0, |n| n[t])).collect();
            let mut pcm: Vec<f32> = own.iter().zip(&back[unit.clone()]).map(|(s, e)| s + e * echo).collect();
            m.run(&mut pcm, true);
            plain.run(&mut own, true);
            all[0].extend(pcm);
            all[1].extend(own);
            all[2].extend(back[unit].iter().map(|e| e * echo));
        }
        let at = |i: usize| all.each_ref().map(|a| power(&a[i * UNIT..(i + 1) * UNIT]));
        (from..played.len() / UNIT).map(at).collect()
    }

    /// How many units of the words were lost, of how many, and how many in a row.
    fn lost(got: &[[f32; 3]]) -> (u32, u32, u32) {
        let (mut all, mut lost, mut row, mut most) = (0, 0, 0, 0);
        for [out, own, _] in got.iter().filter(|g| g[1] > 1e-4) {
            let gone = *out < own / 10.0;
            (all, lost) = (all + 1, lost + u32::from(gone));
            row = if gone { row + 1 } else { 0 };
            most = most.max(row);
        }
        (lost, all, most)
    }

    #[test]
    fn a_headset_keeps_the_first_words() {
        let voices =
            [(words(7, 190.0), words(99, 110.0)), (words(5, 120.0), words(8, 210.0)), (talk(7, 3000), talk(99, 3000))];
        std::thread::scope(|s| {
            for (far, near) in &voices {
                for from in [0, 30, 200, 700] {
                    s.spawn(move || {
                        let (lost, all, row) = lost(&begins(far, Some(near), 0.0, from));
                        assert!(all > 300 && lost * 50 < all && row <= 3, "{from}: {lost} of {all}, {row} in a row");
                    });
                }
            }
        });
    }

    #[test]
    fn speakers_are_heard_for_a_moment_at_most() {
        let (far, near) = (words(7, 190.0), words(99, 110.0));
        std::thread::scope(|s| {
            for echo in [0.3, 0.1, 0.03] {
                let (far, near) = (&far, &near);
                s.spawn(move || {
                    let got = begins(far, None, echo, 30);
                    let heard = got.iter().filter(|g| g[2] > 1e-6 && g[0] > g[2] / 10.0).count();
                    let late =
                        got[50..].iter().map(|g| g[0]).sum::<f32>() / got[50..].iter().map(|g| g[2]).sum::<f32>();
                    assert!(heard <= 25 && late < 0.01, "{echo}: {heard} units, then {late}");
                    let (lost, all, _) = lost(&begins(far, Some(near), echo, 30));
                    assert!(lost * 6 < all, "{echo}: {lost} of {all} are lost when both begin at once");
                });
            }
        });
    }

    #[test]
    fn two_rooms_with_speakers_dont_howl() {
        // One says something for a second and a half, and each room gives the other what it hears.
        let said = words(99, 110.0);
        for echo in [0.3, 1.0] {
            let mut rooms = [Mic::new(ALONE), Mic::new(ALONE)];
            let mut played = [vec![], vec![]];
            let mut way = std::collections::VecDeque::from(vec![[vec![0.0; UNIT], vec![0.0; UNIT]]; 8]);
            let mut loud = vec![];
            for i in 0..800 {
                let come = way.pop_front().unwrap();
                let mut go = [vec![], vec![]];
                for (r, m) in rooms.iter_mut().enumerate() {
                    played[r].extend_from_slice(&come[r]);
                    m.hears_speakers(&come[r]);
                    let own = |t: usize| if r == 0 && i < 150 { said[i * UNIT + t] } else { 0.0 };
                    let at = |t: usize| (i * UNIT + t).checked_sub(2160).map_or(0.0, |t| played[r][t]) * echo;
                    let mut pcm: Vec<f32> = (0..UNIT).map(|t| own(t) + at(t)).collect();
                    m.run(&mut pcm, true);
                    go[1 - r] = pcm;
                }
                loud.push(power(&go[0]) + power(&go[1]));
                way.push_back(go);
            }
            let (first, after) =
                (loud[..150].iter().sum::<f32>() / 150.0, loud[220..].iter().copied().fold(0.0, f32::max));
            assert!(after < first / 1000.0, "{echo}: {first}, then up to {after}");
        }
    }
}
