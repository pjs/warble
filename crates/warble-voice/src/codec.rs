// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Opus, with its repair data and its concealment of lost packets.
//!
//! The format of the repair data changed between versions of libopus, so the version is a part of the room format.

use std::ffi::c_int;
use std::ptr::NonNull;

use opusic_sys as ffi;

/// Everything inside Warble runs at this many samples a second.
pub const RATE: u32 = 48_000;
/// The shortest piece of sound that travels, 10 ms, in samples of one channel.
pub const UNIT: usize = 480;
/// Up to how many units the repair data of one packet reaches back.
const REACH: c_int = 100;
const MOST: usize = 1275 * 3;

/// How good a sound is, from the best to the smallest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Level {
    /// Everything the room's bitrate allows, for links that lose nothing.
    Full = 0,
    /// With data to repair what gets lost.
    Protected = 1,
    /// Small, with the same repair data, for weak links. What is around a packet weighs as much as what is in it, so these
    /// hold more at once.
    Light = 2,
}

pub const LEVELS: [Level; 3] = [Level::Full, Level::Protected, Level::Light];

impl Level {
    /// How many units one packet holds.
    pub fn units(self) -> usize {
        if self == Self::Light { 4 } else { 1 }
    }
}

/// What a sound is made of.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Sort {
    Speech,
    /// Music, or the sound of what someone shows.
    Music,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodecError(pub c_int);

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Opus failed with {}", self.0)
    }
}

impl std::error::Error for CodecError {}

fn check(code: c_int) -> Result<c_int, CodecError> {
    if code < 0 { Err(CodecError(code)) } else { Ok(code) }
}

pub struct Encoder {
    st: NonNull<ffi::OpusEncoder>,
    channels: usize,
    level: Level,
}

// SAFETY: libopus keeps all state behind the pointer, which only this owns.
unsafe impl Send for Encoder {}

impl Encoder {
    /// `rate` is what the room allows, in kbps.
    pub fn new(level: Level, sort: Sort, channels: usize, rate: u32) -> Result<Self, CodecError> {
        // Without the speech half of Opus there is less delay, and at a high rate nothing is lost by that.
        let quick = level == Level::Full && rate >= 64;
        let app = match sort {
            _ if quick => ffi::OPUS_APPLICATION_RESTRICTED_LOWDELAY,
            Sort::Speech => ffi::OPUS_APPLICATION_VOIP,
            Sort::Music => ffi::OPUS_APPLICATION_AUDIO,
        };
        let mut code = 0;
        // SAFETY: the arguments are valid, and the result is checked before it is used.
        let st = unsafe { ffi::opus_encoder_create(RATE as i32, channels as c_int, app, &raw mut code) };
        check(code)?;
        let e = Self { st: NonNull::new(st).ok_or(CodecError(-1))?, channels, level };
        let speech = sort == Sort::Speech;
        let wide = channels as u32;
        let kbps = match (level, sort) {
            (Level::Full, _) => rate.clamp(16, 510),
            (Level::Protected, Sort::Speech) => rate.clamp(16, 64 * wide) + 32,
            (Level::Protected, Sort::Music) => rate.clamp(32, 64 * wide) + 32,
            (Level::Light, Sort::Speech) => 40,
            (Level::Light, Sort::Music) => 64,
        };
        e.set(ffi::OPUS_SET_BITRATE_REQUEST, kbps as c_int * 1000)?;
        e.set(ffi::OPUS_SET_COMPLEXITY_REQUEST, 10)?;
        e.set(ffi::OPUS_SET_SIGNAL_REQUEST, if speech { ffi::OPUS_SIGNAL_VOICE } else { ffi::OPUS_SIGNAL_MUSIC })?;
        if level != Level::Full {
            // At this rate about a third of the bits go to repair data, which then reaches back some 0.4 seconds.
            e.set(ffi::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 25)?;
            e.set(ffi::OPUS_SET_INBAND_FEC_REQUEST, c_int::from(speech))?;
            e.set(ffi::OPUS_SET_DRED_DURATION_REQUEST, REACH)?;
        }
        Ok(e)
    }

    fn set(&self, what: c_int, value: c_int) -> Result<(), CodecError> {
        // SAFETY: every request used here takes one int.
        check(unsafe { ffi::opus_encoder_ctl(self.st.as_ptr(), what, value) }).map(|_| ())
    }

    pub fn level(&self) -> Level {
        self.level
    }

    /// How many samples of all channels together go into one packet.
    pub fn takes(&self) -> usize {
        self.level.units() * UNIT * self.channels
    }

    /// Adds one packet to `out`.
    pub fn encode(&mut self, pcm: &[f32], out: &mut Vec<u8>) -> Result<(), CodecError> {
        assert_eq!(pcm.len(), self.takes());
        let start = out.len();
        out.resize(start + MOST, 0);
        let frames = (pcm.len() / self.channels) as c_int;
        // SAFETY: both buffers are as long as they are said to be.
        let n = check(unsafe {
            let to = out[start..].as_mut_ptr();
            ffi::opus_encode_float(self.st.as_ptr(), pcm.as_ptr(), frames, to, MOST as i32)
        });
        out.truncate(start + n.unwrap_or(0) as usize);
        n.map(|_| ())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: nothing uses it after this.
        unsafe { ffi::opus_encoder_destroy(self.st.as_ptr()) }
    }
}

/// Turns packets into stereo sound, and makes up for those that are missing.
pub struct Decoder {
    st: NonNull<ffi::OpusDecoder>,
    red: NonNull<ffi::OpusDREDDecoder>,
    /// The repair data of the packet it was last read from.
    data: NonNull<ffi::OpusDRED>,
    /// How many samples back that data reaches.
    reach: c_int,
}

// SAFETY: as above.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, CodecError> {
        let mut code = 0;
        // SAFETY: each result is checked before it is used, and what was made is freed if a later one fails.
        unsafe {
            let st = NonNull::new(ffi::opus_decoder_create(RATE as i32, 2, &raw mut code)).ok_or(CodecError(-1))?;
            let red = NonNull::new(ffi::opus_dred_decoder_create(&raw mut code));
            let data = NonNull::new(ffi::opus_dred_alloc(&raw mut code));
            let (Some(red), Some(data)) = (red, data) else {
                ffi::opus_decoder_destroy(st.as_ptr());
                return Err(CodecError(code));
            };
            let d = Self { st, red, data, reach: 0 };
            // From this complexity on, a small neural network fills the gaps.
            check(ffi::opus_decoder_ctl(st.as_ptr(), ffi::OPUS_SET_COMPLEXITY_REQUEST, 5 as c_int))?;
            Ok(d)
        }
    }

    /// How many units a packet holds, or nothing if it makes no sense.
    pub fn units(packet: &[u8]) -> Option<usize> {
        if packet.is_empty() {
            return None;
        }
        // SAFETY: the pointer and the length belong together.
        let n = unsafe { ffi::opus_packet_get_nb_samples(packet.as_ptr(), packet.len() as i32, RATE as i32) };
        let n = usize::try_from(n).ok()?;
        (n > 0 && n % UNIT == 0 && n <= 12 * UNIT).then_some(n / UNIT)
    }

    fn run(&mut self, packet: Option<&[u8]>, units: usize, fec: bool, out: &mut Vec<f32>) -> Result<(), CodecError> {
        let start = out.len();
        out.resize(start + units * UNIT * 2, 0.0);
        let (p, n) = packet.map_or((std::ptr::null(), 0), |p| (p.as_ptr(), p.len() as i32));
        // SAFETY: the output has room for that many stereo samples. No packet at all asks for concealment.
        let r = check(unsafe {
            let to = out[start..].as_mut_ptr();
            ffi::opus_decode_float(self.st.as_ptr(), p, n, to, (units * UNIT) as c_int, c_int::from(fec))
        });
        out.truncate(start + r.unwrap_or(0) as usize * 2);
        r.map(|_| ())
    }

    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<(), CodecError> {
        self.run(Some(packet), Self::units(packet).ok_or(CodecError(-4))?, false, out)
    }

    /// Makes up a unit of sound that goes on from the last one and fades.
    pub fn conceal(&mut self, out: &mut Vec<f32>) -> Result<(), CodecError> {
        self.run(None, 1, false, out)
    }

    /// Reads the repair data of a packet. Gives how many units before it can be made from it.
    pub fn read_repair(&mut self, packet: &[u8]) -> usize {
        self.reach = 0;
        let mut end = 0;
        // SAFETY: all three pointers live as long as this.
        let n = unsafe {
            let (red, data) = (self.red.as_ptr(), self.data.as_ptr());
            let most = REACH * UNIT as c_int;
            ffi::opus_dred_parse(red, data, packet.as_ptr(), packet.len() as i32, most, RATE as i32, &raw mut end, 0)
        };
        if n > 0 {
            self.reach = n;
        }
        self.reach.max(0) as usize / UNIT
    }

    /// Makes the unit that lies this many units before the packet whose repair data was read last.
    pub fn repair(&mut self, back: usize, out: &mut Vec<f32>) -> Result<(), CodecError> {
        let offset = (back * UNIT) as c_int;
        if offset > self.reach {
            return Err(CodecError(-1));
        }
        let start = out.len();
        out.resize(start + UNIT * 2, 0.0);
        // SAFETY: the output has room for one unit of stereo.
        let r = check(unsafe {
            let to = out[start..].as_mut_ptr();
            ffi::opus_decoder_dred_decode_float(self.st.as_ptr(), self.data.as_ptr(), offset, to, UNIT as i32)
        });
        out.truncate(start + r.unwrap_or(0) as usize * 2);
        r.map(|_| ())
    }

    /// Makes what came right before a packet from the small copy inside it, if it has one.
    pub fn before(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<bool, CodecError> {
        // SAFETY: the pointer and the length belong together.
        if unsafe { ffi::opus_packet_has_lbrr(packet.as_ptr(), packet.len() as i32) } != 1 {
            return Ok(false);
        }
        self.run(Some(packet), Self::units(packet).ok_or(CodecError(-4))?, true, out).map(|()| true)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: nothing uses them after this.
        unsafe {
            ffi::opus_decoder_destroy(self.st.as_ptr());
            ffi::opus_dred_decoder_destroy(self.red.as_ptr());
            ffi::opus_dred_free(self.data.as_ptr());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Something like a voice: a buzz with a few formants that comes and goes.
    pub fn hum(units: usize, channels: usize) -> Vec<f32> {
        let mut out = vec![];
        for i in 0..units * UNIT {
            let t = i as f32 / RATE as f32;
            let pitch = 120.0 + 10.0 * (t * 3.0).sin();
            let s: f32 = (1..20).map(|h| (t * pitch * h as f32 * std::f32::consts::TAU).sin() / (h as f32 + 1.0)).sum();
            let v = s * 0.12 * (0.6 + 0.4 * (t * 12.0).sin());
            out.extend(std::iter::repeat_n(v, channels));
        }
        out
    }

    pub fn power(pcm: &[f32]) -> f32 {
        pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len().max(1) as f32
    }

    #[test]
    fn every_level_comes_back() {
        let pcm = hum(100, 1);
        for level in LEVELS {
            for sort in [Sort::Speech, Sort::Music] {
                let mut e = Encoder::new(level, sort, 1, 128).unwrap();
                let mut d = Decoder::new().unwrap();
                let (mut out, mut size) = (vec![], 0);
                for c in pcm.chunks(e.takes()) {
                    let mut p = vec![];
                    e.encode(c, &mut p).unwrap();
                    assert_eq!(Decoder::units(&p), Some(level.units()));
                    size += p.len();
                    d.decode(&p, &mut out).unwrap();
                }
                assert_eq!(out.len(), pcm.len() * 2);
                let r = power(&out) / power(&pcm);
                assert!((0.5..1.5).contains(&r), "{level:?} {sort:?} is {r} as loud");
                println!("{level:?} {sort:?}: {} kbps", size * 8 / 1000);
            }
        }
    }

    #[test]
    fn repair_data_brings_back_what_was_lost() {
        let pcm = hum(200, 1);
        let mut e = Encoder::new(Level::Protected, Sort::Speech, 1, 128).unwrap();
        let mut packets = vec![];
        for c in pcm.chunks(UNIT) {
            let mut p = vec![];
            e.encode(c, &mut p).unwrap();
            packets.push(p);
        }
        let mut d = Decoder::new().unwrap();
        let mut out = vec![];
        for p in &packets[..100] {
            d.decode(p, &mut out).unwrap();
        }
        // Twenty packets in a row are gone.
        let reach = d.read_repair(&packets[120]);
        assert!(reach >= 20, "it only reaches back {reach}");
        let start = out.len();
        for back in (1..=20).rev() {
            d.repair(back, &mut out).unwrap();
        }
        let r = power(&out[start..]) / power(&pcm[100 * UNIT..120 * UNIT]);
        assert!(r > 0.3, "the gap is only {r} as loud");
        assert!(d.before(&packets[121], &mut vec![]).unwrap());
    }
}
