// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What goes out while someone mutes, changes devices and turns things on and off in any order.

use super::*;
use crate::codec::tests::power;
use crate::codec::{Decoder, LEVELS, Level};
use crate::jitter::Incoming;

/// The kind, the level, the number and the packet.
type Sent = (Kind, Level, u32, Vec<u8>);

/// Keeps everything that is sent.
#[derive(Default)]
struct Tape {
    sent: Mutex<Vec<Sent>>,
    levels: Mutex<[bool; 3]>,
}

impl Line for Tape {
    fn wanted(&self, _: Kind) -> [bool; 3] {
        *self.levels.lock().unwrap()
    }
    fn send(&self, kind: Kind, level: Level, seq: u32, packet: &[u8]) {
        self.sent.lock().unwrap().push((kind, level, seq, packet.to_vec()));
    }
    fn gain(&self, _: &From, _: Kind) -> Option<f32> {
        Some(1.0)
    }
}

impl Tape {
    fn new(level: Level) -> Arc<Self> {
        let t = Self::default();
        *t.levels.lock().unwrap() = LEVELS.map(|l| l == level);
        Arc::new(t)
    }
    fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }
}

/// What the packets hold, without a jitter buffer.
fn decoded(l: &[Sent]) -> Vec<f32> {
    let (mut d, mut out) = (Decoder::new().unwrap(), vec![]);
    l.iter().for_each(|p| d.decode(&p.3[1..], &mut out).unwrap());
    out
}

fn voice(clean: Cleanup) -> Voice {
    Voice::start(Settings { clean, sounds: false, ..Settings::default() }, None).unwrap().0
}

fn ear(v: &Voice) -> Ear {
    let (_, rx) = rtrb::RingBuffer::new(480);
    Ear::new(v.s.clone(), rx)
}

const PLAIN: Cleanup = Cleanup {
    echo: false,
    noise: false,
    gain: false,
    stereo: false,
    volume: 1.0,
    gate: Some(0.3),
    push: false,
    release: 200,
};

fn tone(unit: u32, loud: f32, hz: f32) -> Vec<f32> {
    let at = |i: u32| ((unit * UNIT as u32 + i) as f32 * hz / 48_000.0).fract() * std::f32::consts::TAU;
    (0..UNIT as u32).flat_map(|i| [at(i).sin() * loud; 2]).collect()
}

/// How strong a tone is in this sound.
fn has(pcm: &[f32], hz: f32) -> f32 {
    let (mut c, mut s) = (0.0, 0.0);
    for (i, x) in pcm.iter().step_by(2).enumerate() {
        let a = (i as f32 * hz / 48_000.0).fract() * std::f32::consts::TAU;
        (c, s) = (c + x * a.cos(), s + x * a.sin());
    }
    (c * c + s * s).sqrt() * 4.0 / pcm.len().max(1) as f32
}

/// Talks at 500 Hz, and at 3 kHz while nobody may hear it. Neither one may be in what goes out at the wrong time, also not
/// right after muting and right after that is over.
#[test]
fn nothing_goes_out_while_it_must_not() {
    for level in LEVELS {
        // Whoever holds the key all the time, and whoever just talks.
        for push in [true, false] {
            let (v, line) = (voice(Cleanup { push, release: 50, ..PLAIN }), Tape::new(level));
            *v.s.line.write().unwrap() = Some(line.clone());
            let mut e = ear(&v);
            v.talk(true);
            let (mut muted, mut x, mut ends, mut all) = (false, 77u32, 0, vec![]);
            for i in 0..3000 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let was = muted;
                match x % 50 {
                    0 | 1 => muted = !muted,
                    2 => v.s.clean.lock().unwrap().stereo ^= true,
                    _ => {}
                }
                v.mute(muted, muted && x % 3 == 0);
                let loud = if i % 90 < 60 { 0.3 } else { 0.004 };
                e.hear(&mut tone(i, loud, if muted { 3000.0 } else { 500.0 }), Duration::ZERO);
                let sent = line.take();
                if muted {
                    assert!(sent.len() <= usize::from(!was), "{level:?}: something goes out at {i}");
                    ends += sent.len();
                }
                all.extend(sent);
            }
            let out = decoded(&all);
            let (good, bad) = (has(&out, 500.0), has(&out, 3000.0));
            assert!(ends > 10 && good > 0.05 && bad < good * 0.01, "{level:?}: {ends} ends, {good} and {bad}");
        }
    }
}

/// Before the first word, what was heard right before it goes out as well, but not if that was still muted.
#[test]
fn nothing_from_before_unmuting_goes_out() {
    for quiet in 0..5 {
        let (v, line) = (voice(Cleanup { gate: Some(0.6), ..PLAIN }), Tape::new(Level::Full));
        *v.s.line.write().unwrap() = Some(line.clone());
        let mut e = ear(&v);
        v.mute(true, false);
        // Too soft for the microphone to open.
        (0..100).for_each(|i| e.hear(&mut tone(i, 0.04, 3000.0), Duration::ZERO));
        v.mute(false, false);
        (100..100 + quiet).for_each(|i| e.hear(&mut tone(i, 0.0, 500.0), Duration::ZERO));
        (100 + quiet..150).for_each(|i| e.hear(&mut tone(i, 0.3, 500.0), Duration::ZERO));
        let sent = line.take();
        // The units are counted from one.
        assert!(sent.len() > 40 && sent[0].2 > 100, "after {quiet} units, it goes out from {} on", sent[0].2);
    }
}

/// The system stood still while they were muted, and hands it all over after they unmuted.
#[test]
fn nothing_that_comes_late_goes_out() {
    let (v, line) = (voice(PLAIN), Tape::new(Level::Full));
    *v.s.line.write().unwrap() = Some(line.clone());
    let mut e = ear(&v);
    (0..20).for_each(|i| e.hear(&mut tone(i, 0.3, 500.0), Duration::ZERO));
    v.mute(true, false);
    e.hear(&mut tone(20, 0.3, 500.0), Duration::ZERO);
    v.mute(false, false);
    line.take();
    (21..200).for_each(|i| e.hear(&mut tone(i, 0.3, 3000.0), Duration::from_secs(1)));
    assert!(line.take().is_empty());
    (200..220).for_each(|i| e.hear(&mut tone(i, 0.3, 500.0), Duration::ZERO));
    assert!(line.take().len() >= 19);
}

/// The system stood still before they pressed a key, and hands over what was said until then after that.
#[test]
fn nothing_from_before_a_key_went_down_goes_out() {
    const LATE: Duration = Duration::from_secs(1);
    for room in [false, true] {
        let (v, line) = (voice(Cleanup { push: true, ..PLAIN }), Tape::new(Level::Full));
        *v.s.line.write().unwrap() = Some(line.clone());
        let mut e = ear(&v);
        let press = |down| if room { v.talk_to_room(down) } else { v.talk(down) };
        for _ in 0..2 {
            (0..50).for_each(|i| e.hear(&mut tone(i, 0.3, 3000.0), card::USUAL));
            press(true);
            (50..200).for_each(|i| e.hear(&mut tone(i, 0.3, 3000.0), LATE));
            assert!(line.take().is_empty(), "room {room}");
            // It is held, and what comes now is no later than usual.
            press(true);
            (200..220).for_each(|i| e.hear(&mut tone(i, 0.3, 500.0), card::USUAL + Duration::from_millis(10)));
            assert!(line.take().len() >= 19, "room {room}");
            press(false);
            (220..300).for_each(|i| e.hear(&mut tone(i, 0.0, 500.0), card::USUAL));
            line.take();
        }
    }
}

/// Some drivers send something that is no number now and then.
#[test]
fn a_broken_sample_is_forgotten() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
        for of_speakers in [false, true] {
            let mut m = crate::mic::Mic::new(Cleanup { push: true, ..Cleanup::default() });
            let (said, mut out) = (crate::codec::tests::hum(600, 1), vec![]);
            for (i, c) in said.chunks(UNIT).enumerate() {
                let mut c = c.to_vec();
                // The speakers play something else meanwhile.
                let mut played: [f32; UNIT] = std::array::from_fn(|x| ((i * UNIT + x) as f32 * 0.09).sin() * 0.05);
                if i == 200 {
                    if of_speakers { played[50] = bad } else { c[50] = bad }
                }
                m.hears_speakers(&played);
                m.run(&mut c, true);
                out.extend(c);
            }
            let end = power(&out[400 * UNIT..]);
            assert!(end > power(&said) * 0.2, "after {bad}, it is {end} loud");
        }
    }
}

/// Plays packets as they'd be heard. Returns the sound and how much was lost.
fn hear(packets: &[(f64, u32, Vec<u8>)], until: f64) -> (Vec<f32>, u32) {
    let mut b = Incoming::new().unwrap();
    let mut all = packets.iter().peekable();
    let (mut out, mut now) = (vec![], 0.0);
    while now < until {
        while let Some((_, seq, p)) = all.next_if(|p| p.0 <= now) {
            b.put(*seq, p, now);
        }
        let mut bit = [0.0; 240];
        b.take(&mut bit, now);
        out.extend(bit);
        now += 2.5;
    }
    (out, b.health().lost)
}

/// Syllables of 60 ms, one every 200 ms.
fn syllables(unit: u32) -> Vec<f32> {
    tone(unit, if unit % 20 < 6 { 0.3 } else { 0.0 }, 500.0)
}

/// When each syllable begins, in milliseconds.
fn begins(out: &[f32]) -> Vec<f64> {
    let (mut all, mut quiet) = (vec![], 100);
    for (i, c) in out.chunks(96).enumerate() {
        if power(c) > 0.004 {
            if quiet > 60 {
                all.push(i as f64);
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    all
}

/// The microphone is changed while someone talks, and the new one counts from the beginning.
#[test]
fn another_microphone_mid_sentence() {
    for before in [50, 100, 200, 300, 450, 600, 3000] {
        let (v, line) = (voice(Cleanup { push: true, ..PLAIN }), Tape::new(Level::Full));
        v.talk(true);
        *v.s.line.write().unwrap() = Some(line.clone());
        let (mut sent, mut at, mut said) = (vec![], 0.0, vec![]);
        for (n, gap) in [(before, 200.0), (1000, 0.0)] {
            let mut e = ear(&v);
            for i in 0..n {
                if i % 20 == 0 {
                    said.push(at);
                }
                e.hear(&mut syllables(i), Duration::ZERO);
                // It takes 20 ms, and now and then up to 8 more.
                sent.extend(line.take().into_iter().map(|p| (at + 30.0 + f64::from(i * 7 % 9), p.2, p.3)));
                at += 10.0;
            }
            at += gap;
        }
        let (out, lost) = hear(&sent, at + 500.0);
        let heard = begins(&out);
        let late: Vec<i32> = said
            .iter()
            .map(|s| {
                heard.iter().map(|h| h - s).find(|d| *d >= 0.0).map_or(-1, |d| if d > 190.0 { -1 } else { d as i32 })
            })
            .collect();
        assert_eq!((lost, heard.len()), (0, said.len()), "after {before} units");
        assert!(late.iter().all(|l| (20..65).contains(l)), "after {before} units: {late:?}");
    }
}

/// Twenty seconds of syllables that are talked in parts of 3.2 s with pauses of 0.8 s, as packets.
fn talk() -> Vec<Option<Vec<u8>>> {
    use crate::codec::{Encoder, Sort};
    let mut e = Encoder::new(Level::Full, Sort::Speech, 1, 128).unwrap();
    let one = |i: u32| {
        (i % 400 < 320).then(|| {
            let mut p = vec![crate::jitter::wrap(Level::Full, i % 400 == 319)];
            e.encode(&to_mono(&syllables(i)), &mut p).unwrap();
            p
        })
    };
    (0..2000).map(one).collect()
}

/// Two clocks that run apart for ten minutes, and how late everything is heard and what is missing.
#[test]
fn clocks_that_drift_apart() {
    let packets = talk();
    let run = |sender: f64, card: f64, hours: f64| {
        let all = (hours * 360_000.0) as u32;
        let mut b = Incoming::new().unwrap();
        let (mut now, mut next, mut quiet, mut heard) = (0.0, 0u32, 100, vec![]);
        let (mut lates, mut gaps, mut dry) = (vec![], 0, 0);
        let due = |i: u32| f64::from(i) * 10.0 * (1.0 + sender) + 30.0 + f64::from(i * 7 % 5);
        let mut played = 0f64;
        while next < all {
            while due(next) <= now {
                if let Some(p) = &packets[next as usize % 2000] {
                    b.put(next, p, now);
                }
                next += 1;
            }
            let mut bit = [0.0; 240];
            b.take(&mut bit, now);
            for (j, c) in bit.chunks(24).enumerate() {
                if power(c) > 0.004 {
                    if quiet > 200 {
                        heard.push(now + j as f64 / 4.0);
                    }
                    quiet = 0;
                } else {
                    quiet += 1;
                }
            }
            played += 1.0;
            now = played * 2.5 * (1.0 + card);
        }
        let said: Vec<f64> =
            (0..all).filter(|i| i % 20 == 0 && i % 400 < 320).map(|i| f64::from(i) * 10.0 * (1.0 + sender)).collect();
        let mut h = heard.iter().peekable();
        for s in &said {
            while h.next_if(|h| **h < *s).is_some() {
                dry += 1;
            }
            match h.peek() {
                Some(h) if **h - s < 190.0 => lates.push(**h - s),
                _ => gaps += 1,
            }
            if h.peek().is_some_and(|h| **h - s < 190.0) {
                h.next();
            }
        }
        let n = lates.len();
        let mean = |l: &[f64]| l.iter().sum::<f64>() / l.len().max(1) as f64;
        let (start, end) = (mean(&lates[..n / 5]), mean(&lates[n - n / 5..]));
        let what = format!("{sender} and {card}: {gaps} missing, {dry} extra, {start} ms late, then {end} ms");
        assert!(gaps == 0 && dry == 0 && (start - end).abs() < 5.0 && end < 100.0, "{what}");
    };
    let cases = [
        (0.0, 0.0),
        (2e-4, 0.0),
        (-2e-4, 0.0),
        (0.0, 2e-4),
        (0.0, -2e-4),
        (2e-3, -2e-3),
        (-2e-3, 2e-3),
        (1e-2, 0.0),
        (-1e-2, 0.0),
        (0.0, 1e-2),
        (0.0, -1e-2),
    ];
    std::thread::scope(|s| {
        for part in cases.chunks(3) {
            s.spawn(move || part.iter().for_each(|(a, b)| run(*a, *b, 1.0 / 6.0)));
        }
    });
}

/// What comes back from speakers that are far away, on a clock of their own, or too loud for themselves.
#[test]
fn echo_from_all_kinds_of_speakers() {
    use crate::echo::tests::talk;
    use crate::mic::Mic;
    let far = talk(7, 3000);
    let run = |late: f64, drift: f64, loud: f32, push: bool| {
        let mut m = Mic::new(Cleanup { push, ..Cleanup::default() });
        let (mut left, mut back, mut open) = (0.0, 0.0, 0);
        for i in 0..3000usize {
            m.hears_speakers(&far[i * UNIT..(i + 1) * UNIT]);
            let at = |j: usize| {
                let t = (i * UNIT + j) as f64 * (1.0 + drift) - late * 48.0;
                let (a, f) = (t.floor(), t.fract() as f32);
                let get = |k: f64| if k < 0.0 { 0.0 } else { far.get(k as usize).copied().unwrap_or(0.0) };
                ((get(a) * (1.0 - f) + get(a + 1.0) * f) * loud).clamp(-1.0, 1.0)
            };
            let mut pcm: Vec<f32> = (0..UNIT).map(at).collect();
            let before = power(&pcm);
            let gate = m.run(&mut pcm, push);
            if i >= 1000 {
                back += before;
                left += power(&pcm);
                open += u32::from(gate != Gate::Shut);
            }
        }
        (10.0 * (left / back).log10(), open as f32 / 20.0)
    };
    let run = &run;
    std::thread::scope(|s| {
        for (late, drift) in [(5.0, 0.0), (40.0, 0.0), (150.0, 0.0), (300.0, 0.0), (40.0, 1e-4), (40.0, -1e-4)] {
            s.spawn(move || {
                let (left, open) = (run(late, drift, 0.5, true).0, run(late, drift, 0.5, false).1);
                assert!(left < -30.0 && open < 1.0, "{late} ms, {drift}: {left} dB stay, open {open} % of the time");
            });
        }
    });
}

/// Which sounds open the microphone by themselves.
#[test]
fn what_opens_the_microphone() {
    use crate::mic::Mic;
    let mut x = 1u32;
    let mut dice = move || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as f32 / u32::MAX as f32 * 2.0 - 1.0
    };
    let n = 1500 * UNIT;
    let sum = |t: f32, l: &[f32]| l.iter().map(|hz| (t * hz * std::f32::consts::TAU).sin()).sum::<f32>();
    let voice = crate::echo::tests::talk(7, 1500);
    let all: [(&str, Vec<f32>, bool); 6] = [
        ("silence", vec![0.0; n], false),
        ("a fan", (0..n).map(|_| dice() * 0.03).collect(), false),
        ("a hum", (0..n).map(|i| sum(i as f32 / 48_000.0, &[50.0, 100.0, 150.0]) * 0.1).collect(), false),
        ("a voice", voice.clone(), true),
        ("a clipped voice", voice.iter().map(|s| (s * 30.0).clamp(-1.0, 1.0)).collect(), true),
        ("a voice beside a fan", voice.iter().map(|s| s + dice() * 0.02).collect(), true),
    ];
    for (name, pcm, opens) in &all {
        let mut m = Mic::new(Cleanup::default());
        let open = pcm.chunks(UNIT).filter(|c| m.run(&mut c.to_vec(), false) != Gate::Shut).count();
        assert!(if *opens { open > 1200 } else { open < 15 }, "{name} opens it for {open} of 1500 units");
    }
}

/// A microphone and speakers that don't belong together have clocks that differ by up to about 200 millionths.
#[test]
fn echo_across_two_clocks() {
    use crate::echo::tests::talk;
    use crate::mic::Mic;
    let far = talk(7, 4100);
    let run = |ppm: f64| {
        let mut m = Mic::new(Cleanup::default());
        let (mut played, mut left, mut back, mut open) = (0, 0.0, 0.0, 0);
        for i in 0..4000usize {
            // Where the speakers are when the microphone begins and ends a unit, in samples.
            let begins = (i * UNIT) as f64 * (1.0 + ppm / 1e6);
            while ((played + 1) * UNIT) as f64 <= begins + 1.5 * UNIT as f64 {
                m.hears_speakers(&far[played * UNIT..(played + 1) * UNIT]);
                played += 1;
            }
            let at = |j: usize| {
                let t = begins + j as f64 - 40.0 * 48.0;
                if t < 0.0 {
                    return 0.0;
                }
                let (a, f) = (t as usize, t.fract() as f32);
                (far[a] * (1.0 - f) + far[a + 1] * f) * 0.5
            };
            let mut pcm: Vec<f32> = (0..UNIT).map(at).collect();
            let before = power(&pcm);
            let gate = m.run(&mut pcm, false);
            if i >= 1000 {
                back += before;
                left += power(&pcm);
                open += u32::from(gate != Gate::Shut);
            }
        }
        (10.0 * (left / back).log10(), open as f32 / 30.0)
    };
    std::thread::scope(|s| {
        for ppm in [-200.0, -100.0, 100.0, 200.0] {
            let run = &run;
            s.spawn(move || {
                let (left, open) = run(ppm);
                println!("{ppm}: {left} dB stay, open {open} % of the time");
                assert!(left < -30.0 && open < 2.0, "{ppm}: {left} dB stay, open {open} % of the time");
            });
        }
    });
}

/// Someone tries out the settings while they talk. None of that may cost a word, or make a bang.
#[test]
fn settings_change_while_someone_talks() {
    let all: [(&str, fn(&mut Cleanup)); 8] = [
        ("nothing", |_| {}),
        ("noise", |c| c.noise ^= true),
        ("echo", |c| c.echo ^= true),
        ("gain", |c| c.gain ^= true),
        ("stereo", |c| c.stereo ^= true),
        ("louder", |c| c.volume = 1.5),
        ("softer", |c| c.volume = 0.7),
        ("push to talk", |c| c.push ^= true),
    ];
    let said = crate::codec::tests::hum(200, 1);
    let mut usual = vec![];
    for (name, change) in all {
        let (v, line) = (voice(PLAIN), Tape::new(Level::Full));
        *v.s.line.write().unwrap() = Some(line.clone());
        let mut e = ear(&v);
        v.talk(true);
        for i in 0..1000 {
            if i >= 300 && i % 100 == 0 {
                change(&mut v.s.clean.lock().unwrap());
            }
            let unit = &said[i % 200 * UNIT..][..UNIT];
            let mut both: Vec<f32> = unit.iter().flat_map(|s| [s * 0.5, s * 0.5]).collect();
            e.hear(&mut both, Duration::ZERO);
        }
        let sent = line.take();
        let gaps = sent.windows(2).filter(|w| w[1].2 != w[0].2 + 1).count();
        assert!(gaps == 0 && sent.len() >= 995, "{name}: {gaps} gaps, {} sent", sent.len());
        let out = decoded(&sent);
        let loud: Vec<f32> = out.chunks(960).skip(100).map(power).collect();
        if usual.is_empty() {
            usual.clone_from(&loud);
        }
        // The voice has quiet moments of its own, and cleaning it up makes it a little later.
        let near = |i: usize| &usual[i.saturating_sub(5)..(i + 6).min(usual.len())];
        let lost = |i: usize| loud[i] < near(i).iter().copied().fold(f32::MAX, f32::min) * 0.1;
        let bang = |i: usize| loud[i] > near(i).iter().copied().fold(0.0, f32::max) * 12.0;
        let all = 0..loud.len().min(usual.len());
        let lost: Vec<_> = all.clone().filter(|i| lost(*i)).collect();
        // Cleaning up begins with an empty store, which takes 20 ms at most.
        let long = lost.windows(2).filter(|w| w[1] == w[0] + 1).count();
        assert!(long == 0 && lost.len() <= 7, "{name}: silent at {lost:?}");
        assert_eq!(all.filter(|i| bang(*i)).count(), 0, "{name}: a bang");
    }
}
