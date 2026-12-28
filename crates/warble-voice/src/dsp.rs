// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Small tools for sound.

use std::f32::consts::PI;
#[cfg(any(test, feature = "devices"))]
use std::f32::consts::TAU;

use crate::codec::RATE;

/// How many samples on each side a new one is worked out from.
const HALF: usize = 16;
const STEPS: usize = 256;

/// Changes the sample rate, one channel at a time.
pub struct Resampler {
    /// How far one new sample moves on in the old ones.
    step: f64,
    /// Where the next one lies in `held`.
    at: f64,
    held: Vec<f32>,
    /// The filter at each of `STEPS` places between two samples.
    table: Vec<[f32; HALF * 2]>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let step = f64::from(from) / f64::from(to);
        // What the lower of the two rates can't hold has to go.
        let cut = (1.0 / step).min(1.0) as f32 * 0.95;
        let taps = |phase: usize| {
            let mut t = [0.0; HALF * 2];
            for (i, t) in t.iter_mut().enumerate() {
                let x = i as f32 - (HALF - 1) as f32 - phase as f32 / STEPS as f32;
                let sinc = if x.abs() < 1e-6 { cut } else { (PI * cut * x).sin() / (PI * x) };
                let w = (x / HALF as f32).clamp(-1.0, 1.0);
                *t = sinc * (0.42 + 0.5 * (PI * w).cos() + 0.08 * (2.0 * PI * w).cos());
            }
            let sum: f32 = t.iter().sum();
            t.map(|x| x / sum)
        };
        Self { step, at: 0.0, held: vec![0.0; HALF], table: (0..STEPS).map(taps).collect() }
    }

    pub fn run(&mut self, pcm: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(pcm);
            return;
        }
        self.held.extend_from_slice(pcm);
        while self.at as usize + HALF * 2 <= self.held.len() {
            let i = self.at as usize;
            let taps = &self.table[((self.at - i as f64) * STEPS as f64) as usize];
            out.push(self.held[i..i + HALF * 2].iter().zip(taps).map(|(s, t)| s * t).sum());
            self.at += self.step;
        }
        let done = (self.at as usize).min(self.held.len());
        self.held.drain(..done);
        self.at -= done as f64;
    }
}

/// Five bands of a voice, from the lowest to the highest, for the bars on the voice card.
pub struct Bands {
    /// Two poles for each band's filter.
    state: [[f32; 2]; 5],
    level: [f32; 5],
}

const EDGES: [(f32, f32); 5] = [(180.0, 1.0), (420.0, 1.2), (950.0, 2.0), (2100.0, 3.6), (4600.0, 7.0)];

impl Default for Bands {
    fn default() -> Self {
        Self { state: [[0.0; 2]; 5], level: [0.0; 5] }
    }
}

impl Bands {
    /// Takes in stereo sound at the usual rate.
    pub fn feed(&mut self, pcm: &[f32]) {
        for (b, (hz, _)) in EDGES.iter().enumerate() {
            // A state variable filter, which is all this needs.
            let f = 2.0 * (PI * hz / RATE as f32).sin();
            let [mut low, mut band] = self.state[b];
            let mut peak = 0f32;
            for c in pcm.chunks_exact(2) {
                let x = (c[0] + c[1]) * 0.5;
                low += f * band;
                band += f * (x - low - 0.9 * band);
                peak = peak.max(band.abs());
            }
            if !(low.is_finite() && band.is_finite()) {
                (low, band) = (0.0, 0.0);
            }
            self.state[b] = [low, band];
            let time = pcm.len() as f32 / (2.0 * RATE as f32);
            let fall = (-time / 0.07).exp();
            self.level[b] = peak.max(self.level[b] * fall);
        }
    }

    /// How tall each is, from 0 to 1.
    pub fn levels(&self) -> [f32; 5] {
        let mut out = [0.0; 5];
        for ((o, l), (_, boost)) in out.iter_mut().zip(self.level).zip(EDGES) {
            *o = meter(l * boost).powf(1.4);
        }
        out
    }
}

/// A loudness as a meter shows it: nothing at -60 dB, full at 0 dB.
pub fn meter(peak: f32) -> f32 {
    ((20.0 * peak.max(1e-6).log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Keeps loud sums from distorting, without making anything else quieter.
pub struct Limiter(f32);

impl Default for Limiter {
    fn default() -> Self {
        Self(1.0)
    }
}

impl Limiter {
    pub fn run(&mut self, pcm: &mut [f32]) {
        for c in pcm.chunks_exact_mut(2) {
            let peak = c[0].abs().max(c[1].abs());
            let want = if peak > 0.97 { 0.97 / peak } else { 1.0 };
            self.0 = if want < self.0 { want } else { self.0 + (want - self.0) * 0.0002 };
            c[0] *= self.0;
            c[1] *= self.0;
        }
    }
}

#[cfg(feature = "devices")]
/// A tone that is struck like a small wooden bar.
pub fn strike(out: &mut Vec<f32>, at: f32, hz: f32, loud: f32) {
    let start = (at * RATE as f32) as usize;
    let n = (0.45 * RATE as f32) as usize;
    if out.len() < start + n {
        out.resize(start + n, 0.0);
    }
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let rise = (t / 0.004).min(1.0);
        let body = (TAU * hz * t).sin() * (-t / 0.11).exp();
        let top = (TAU * hz * 3.93 * t).sin() * (-t / 0.03).exp() * 0.22;
        let end = ((n - i) as f32 / 480.0).min(1.0);
        out[start + i] += (body + top) * rise * end * loud;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, rate: u32, n: usize) -> Vec<f32> {
        (0..n).map(|i| (TAU * hz * i as f32 / rate as f32).sin() * 0.5).collect()
    }

    #[test]
    fn tones_survive_a_new_rate() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (16_000, 48_000), (96_000, 48_000)] {
            let mut r = Resampler::new(from, to);
            let mut out = vec![];
            for c in tone(1000.0, from, from as usize).chunks(137) {
                r.run(c, &mut out);
            }
            assert!(out.len().abs_diff(to as usize) < 64, "{from} to {to}: {}", out.len());
            let mid = &out[1000..out.len() - 1000];
            let power = mid.iter().map(|x| x * x).sum::<f32>() / mid.len() as f32;
            assert!((power - 0.125).abs() < 0.003, "{from} to {to}: {power}");
            // It crosses zero as often as a tone of that height should.
            let up = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32;
            let want = 1000.0 * mid.len() as f32 / to as f32;
            assert!((up - want).abs() < 3.0, "{from} to {to}: {up} waves");
        }
    }

    #[test]
    fn bands_tell_low_from_high() {
        for (i, hz) in [(0, 150.0), (4, 5000.0)] {
            let mut b = Bands::default();
            let s: Vec<f32> = tone(hz, RATE, 4800).iter().flat_map(|x| [*x, *x]).collect();
            b.feed(&s);
            let l = b.levels();
            let top = (0..5).max_by(|a, b| l[*a].total_cmp(&l[*b])).unwrap();
            assert!(top.abs_diff(i) <= 1, "{hz} Hz gives {l:?}");
        }
    }

    #[test]
    fn nothing_goes_over_the_top() {
        let mut s: Vec<f32> = tone(200.0, RATE, 9600).iter().flat_map(|x| [x * 5.0, x * 5.0]).collect();
        Limiter::default().run(&mut s);
        assert!(s.iter().all(|x| x.abs() <= 0.98));
    }
}
