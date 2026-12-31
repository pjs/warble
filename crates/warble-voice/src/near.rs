// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeps the words of someone who talks while the speakers play.
//!
//! What takes the echo out is strict: it leaves nothing of it, but it takes parts of words along while both ends talk.
//! A gentle one keeps the words and lets a little of the echo through. So both work side by side. The strict one knows
//! best whether anybody talks at this end, and only while somebody does, the gentle one is heard. Then the voice covers
//! what is left of the echo.

use sonora::config::EchoCanceller3Config;

/// How much of the last unit still counts in the loudness of the next.
const KEEP: f32 = 0.5;
/// What the strict one leaves is a voice if it is louder than this share of what the gentle one leaves.
const OF_GENTLE: f32 = 0.1;
/// And louder than this share of what the microphone hears.
const OF_ALL: f32 = 0.01;
/// And louder than this, as a power.
const LOUD: f32 = 1e-5;
/// For so many units in a row.
const SURE: u32 = 2;
/// The gentle one is heard for so many units more, so that it covers the soft end of a word and short pauses.
const HOLD: u32 = 30;
/// How many samples it takes to change over. It goes fast at the beginning of a word, and slowly after.
const IN: f32 = 240.0;
const OUT: f32 = 960.0;

/// Takes an echo out only where it is much louder than the voice.
pub fn gentle() -> EchoCanceller3Config {
    let mut c = EchoCanceller3Config::default();
    for t in [&mut c.suppressor.normal_tuning, &mut c.suppressor.nearend_tuning] {
        (t.mask_lf.enr_transparent, t.mask_lf.enr_suppress) = (4.0, 8.0);
        (t.mask_hf.enr_transparent, t.mask_hf.enr_suppress) = (1.5, 4.0);
    }
    c
}

#[derive(Default)]
pub struct Near {
    /// How loud everything, what the strict one leaves and what the gentle one leaves are.
    loud: [f32; 3],
    sure: u32,
    hold: u32,
    /// How much of the gentle one is heard, from 0 to 1.
    share: f32,
}

impl Near {
    /// Mixes a unit of the gentle one into that of the strict one, each with a list for every channel. `all` is what the
    /// microphone heard at that time.
    pub fn mix(&mut self, all: &[&[f32]], strict: &mut [Vec<f32>], gentle: &[Vec<f32>]) {
        fn power(unit: &[f32]) -> f32 {
            unit.iter().map(|s| s * s).sum::<f32>() / unit.len().max(1) as f32
        }
        let now = [
            all.iter().map(|c| power(c)).sum::<f32>(),
            strict.iter().map(|c| power(c)).sum(),
            gentle.iter().map(|c| power(c)).sum(),
        ];
        for (l, n) in self.loud.iter_mut().zip(now) {
            *l = *l * KEEP + n / all.len().max(1) as f32 * (1.0 - KEEP);
        }
        let to = if self.talks() { 1.0 } else { 0.0 };
        let from = self.share;
        for (s, g) in strict.iter_mut().zip(gentle) {
            self.share = from;
            for (s, g) in s.iter_mut().zip(g) {
                self.share =
                    if self.share < to { (self.share + 1.0 / IN).min(to) } else { (self.share - 1.0 / OUT).max(to) };
                *s += (g - *s) * self.share;
            }
        }
    }

    fn talks(&mut self) -> bool {
        let [all, strict, gentle] = self.loud;
        let voice = strict > gentle * OF_GENTLE && strict > all * OF_ALL && strict > LOUD;
        self.sure = if voice { self.sure + 1 } else { 0 };
        self.hold = if self.sure >= SURE { HOLD } else { self.hold.saturating_sub(1) };
        self.hold > 0
    }
}
