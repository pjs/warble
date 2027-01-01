// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The time that the pictures of a window show. They reach the screen evenly, but the work on each one starts a little
//! earlier or later than that, and what moves would tremble if it went by when the work starts.

/// A screen whose rate nobody knows gets this one, in seconds for each picture.
const USUAL: f64 = 1.0 / 60.0;
/// Every picture that comes faster than the screen shows them counts four times as much as one that doesn't. With more than
/// this, nothing seems to hold them back.
const RUSH: u32 = 32;

pub struct Clock {
    /// How long the screen shows each picture.
    period: f64,
    /// How far apart the pictures really come.
    step: f64,
    /// When the work on the last one started, and the time it showed.
    began: f64,
    shown: f64,
    rush: u32,
}

impl Default for Clock {
    fn default() -> Self {
        Self { period: USUAL, step: USUAL, began: f64::NEG_INFINITY, shown: f64::NEG_INFINITY, rush: 0 }
    }
}

impl Clock {
    /// Takes in the rate of the screen that the window is on, in thousandths of a picture per second.
    pub fn screen(&mut self, rate: Option<u32>) {
        let period = rate.filter(|r| (10_000..2_000_000).contains(r)).map_or(USUAL, |r| 1000.0 / f64::from(r));
        if period != self.period {
            (self.period, self.step) = (period, period);
        }
    }

    pub fn period(&self) -> f64 {
        self.period
    }

    /// The time that a picture shows when the work on it starts now.
    pub fn tick(&mut self, now: f64) -> f64 {
        let apart = now - self.began;
        self.began = now;
        self.rush = if apart < self.period * 0.6 { (self.rush + 4).min(2 * RUSH) } else { self.rush.saturating_sub(1) };
        let next = self.shown + self.step;
        let off = now - next;
        if off.abs() < self.step * 0.7 {
            // It is where it should be. What is off comes back little by little.
            self.step = (self.step + off * 0.02).clamp(self.period * 0.5, self.period * 4.0);
            self.shown = next + off * 0.08;
        } else {
            // The first one after a while, or some were left out.
            let known = apart < self.period * 4.0;
            self.step = if known { ((self.step + apart) / 2.0).max(self.period * 0.5) } else { self.period };
            self.shown = now.max(self.shown);
        }
        self.shown
    }

    /// When the next picture may be drawn. That is at once, because handing one over waits for the screen, unless the
    /// system doesn't do that and pictures would be made that nobody gets to see.
    pub fn next(&self) -> f64 {
        if self.rush > RUSH { self.began + self.period } else { self.began }
    }

    /// When the next one may be drawn if nobody is to wait for this screen.
    pub fn free(&self) -> f64 {
        self.began + self.period * 0.95
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is left of the unevenness of the steps, and how far the pictures are behind at most.
    fn run(rate: f64, jitter: impl Fn(usize) -> f64) -> (f64, f64) {
        let mut c = Clock::default();
        c.screen(Some((rate * 1000.0) as u32));
        let (mut last, mut worst, mut behind) = (0.0, 0.0f64, 0.0f64);
        for i in 0..2000 {
            let now = 5.0 + i as f64 / rate + jitter(i);
            let t = c.tick(now);
            assert!(t >= last);
            if i > 200 {
                worst = worst.max((t - last - 1.0 / rate).abs() * rate);
                behind = behind.max((now - t).abs() * rate);
            }
            last = t;
        }
        (worst, behind)
    }

    #[test]
    fn steps_are_even_at_every_rate() {
        for rate in [60.0, 120.0, 144.0, 165.0, 240.0, 360.0] {
            let (worst, behind) = run(rate, |i| [0.0, 0.3, 0.1, 0.4, 0.05][i * 7 % 5] / rate);
            assert!(worst < 0.05, "{rate}: {worst}");
            assert!(behind < 0.5, "{rate}: {behind}");
        }
    }

    #[test]
    fn a_rate_that_nobody_told_is_found_out() {
        let mut c = Clock::default();
        c.screen(Some(240_000));
        let (mut last, mut worst) = (0.0, 0.0f64);
        for i in 0..3000 {
            let t = c.tick(1.0 + f64::from(i) / 190.0);
            if i > 1500 {
                worst = worst.max((t - last - 1.0 / 190.0).abs() * 190.0);
            }
            last = t;
        }
        assert!(worst < 0.01, "{worst}");
    }

    #[test]
    fn a_pause_is_not_made_up_for() {
        let mut c = Clock::default();
        for i in 0..100 {
            c.tick(f64::from(i) / 60.0);
        }
        assert_eq!(c.tick(9.0), 9.0);
        assert!((c.tick(9.0 + 1.0 / 60.0) - 9.0 - 1.0 / 60.0).abs() < 0.001);
    }

    #[test]
    fn nothing_runs_away_when_the_screen_holds_nothing_back() {
        let mut c = Clock::default();
        let (mut now, mut n) = (1.0, 0);
        while now < 2.0 {
            c.tick(now);
            n += 1;
            now = (now + 0.0005).max(c.next());
        }
        assert!(n < 90, "{n}");
    }
}
