// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! From pictures to H.264 or AV1, and back.

use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use openh264_sys2 as h264;
use openh264_sys2::API;

use crate::{Picture, Res, av1};

/// How a frame is packed. Every Warble plays H.264.
pub const H264: u8 = 1;
/// The same picture in much less data, but only newer graphics cards can make it.
pub const AV1: u8 = 2;

/// What someone can play apart from H.264, with one bit for each format.
pub type Plays = u8;
pub const PLAYS_AV1: Plays = 1;
/// What this Warble plays.
pub const PLAYS: Plays = PLAYS_AV1;

/// What an encoder is to make.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    pub size: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
    /// Text and code rather than a game.
    pub text: bool,
}

/// One frame, and whether it needs none of those before it.
pub type Made = (bool, Vec<u8>);

/// Takes what became of a picture: when it was taken, whether it had to stand by itself, and the frame, or nothing if the
/// encoder left it out.
pub type Later = Box<dyn Fn(u32, bool, Option<Made>) + Send>;

pub trait Encode: Send {
    fn codec(&self) -> u8 {
        H264
    }
    /// Encodes a picture taken at `at` milliseconds. Some encoders give a frame only after the next picture.
    fn encode(&mut self, p: &Picture, key: bool, at: u32) -> Res<Option<Made>>;
    /// From now on every frame goes to `to` as soon as it is done, on another thread, and `encode` gives nothing back.
    /// Says whether this encoder can do that.
    fn hand_over(&mut self, _to: Later) -> bool {
        false
    }
    /// Waits for the frames that still have to be handed over.
    fn finish(&mut self) -> Res<()> {
        Ok(())
    }
    fn rate(&mut self, kbps: u32);
    fn name(&self) -> &'static str;
}

pub trait Decode: Send {
    /// Takes a frame in. Nothing comes out while it waits for more.
    fn decode(&mut self, b: &[u8], to: &mut Picture) -> Res<bool>;
    /// Whether a frame was so wrong that the decoder stopped for good. Whoever sent it is to send another format.
    fn is_stopped(&self) -> bool {
        false
    }
}

/// How much of the data that H.264 needs is enough for the same picture.
pub fn rate(codec: u8, kbps: u32) -> u32 {
    if codec == AV1 { kbps * 6 / 10 } else { kbps }
}

static CARD_OFF: AtomicBool = AtomicBool::new(false);

/// Whether the graphics card may encode. It counts for every encoder that is made from now on.
pub fn use_card(yes: bool) {
    CARD_OFF.store(!yes, Relaxed);
}

pub(crate) fn has_card() -> bool {
    CARD && !CARD_OFF.load(Relaxed)
}

/// The best format for people who can play all of `plays`, as far as is known about this computer.
pub fn best(plays: Plays) -> u8 {
    if has_card() && plays & PLAYS_AV1 != 0 && !is_broken(AV1) && cfg!(windows) { AV1 } else { H264 }
}

/// The best encoder this computer has for people who can play all of `plays`. `safe` leaves the graphics card out.
pub fn encoder(plan: Plan, plays: Plays, safe: bool) -> Res<Box<dyn Encode>> {
    for codec in [best(plays), H264] {
        if has_card() && !safe && !is_broken(codec) {
            let plan = Plan { kbps: rate(codec, plan.kbps), ..plan };
            match card(plan, codec).and_then(|e| prove(e, plan)) {
                Ok(e) => {
                    INSTEAD.store(false, Relaxed);
                    return Ok(e);
                }
                Err(e) => {
                    let name = if codec == AV1 { "AV1" } else { "H.264" };
                    tracing::info!("the graphics card can't make {name}: {e}");
                    broke(codec);
                }
            }
        }
    }
    INSTEAD.store(has_card(), Relaxed);
    Ok(Box::new(Encoder::new(plan)?))
}

/// Whether there is a way to the graphics card here.
const CARD: bool = cfg!(all(feature = "capture", any(windows, target_os = "macos")));

#[cfg(all(feature = "capture", any(windows, target_os = "macos")))]
use crate::sys::encoder as card;

#[cfg(not(all(feature = "capture", any(windows, target_os = "macos"))))]
fn card(_: Plan, _: u8) -> Res<Box<dyn Encode>> {
    Err("there is no way to it".into())
}

/// The formats that the graphics card failed at once. It isn't asked for them again until Warble starts anew.
static BROKEN: AtomicU8 = AtomicU8::new(0);

pub fn is_broken(codec: u8) -> bool {
    BROKEN.load(Relaxed) & 1 << codec != 0
}

pub fn broke(codec: u8) {
    BROKEN.fetch_or(1 << codec, Relaxed);
}

/// The last encoder is one on the processor, although the graphics card was allowed.
static INSTEAD: AtomicBool = AtomicBool::new(false);

/// Whether the graphics card may be used but has turned out not to work, so that the processor does it.
pub fn card_fails() -> bool {
    has_card() && INSTEAD.load(Relaxed)
}

/// Drivers differ a lot, so an encoder has to show that every Warble can read what it makes.
fn prove(mut e: Box<dyn Encode>, plan: Plan) -> Res<Box<dyn Encode>> {
    let mut p = Picture::new(plan.size.0, plan.size.1);
    let (w, h) = (p.width as usize, p.height as usize);
    for (i, y) in p.planes[0].iter_mut().enumerate() {
        *y = 30 + (i % w * 180 / w) as u8;
    }
    p.planes[1][..w / 2 * (h / 4)].fill(170);
    let mut d = decoder(e.codec()).ok_or("nobody plays that")??;
    let mut q = Picture::default();
    for t in 0..4 {
        let whole = t % 2 == 0;
        let (key, b) = e.encode(&p, whole, t * 1000 / plan.fps)?.ok_or("it gave nothing")?;
        if whole && !key {
            return Err("it didn't start anew".into());
        }
        if !d.decode(&b, &mut q)? || !q.cut(p.width, p.height) {
            return Err("nobody could read it".into());
        }
    }
    match likeness(&p, &q) {
        l if l > 28.0 => Ok(e),
        l => Err(format!("it looked wrong ({l:.0} dB)")),
    }
}

/// What plays a format, or nothing if this computer can't.
pub fn decoder(codec: u8) -> Option<Res<Box<dyn Decode>>> {
    match codec {
        H264 => Some(Decoder::new().map(|d| Box::new(d) as _)),
        AV1 if !av1::stopped() => Some(av1::Decoder::new().map(|d| Box::new(d) as _)),
        _ => None,
    }
}

fn ok(what: &str, code: impl Into<i64>) -> Res<()> {
    match code.into() {
        0 => Ok(()),
        n => Err(format!("OpenH264 couldn't {what} ({n})")),
    }
}

macro_rules! call {
    ($on:expr, $name:ident $(, $arg:expr)*) => {{
        let on = $on;
        // SAFETY: the object is alive for as long as its owner, and its table comes from the library.
        match unsafe { (**on).$name } {
            // SAFETY: the arguments live through the call.
            Some(f) => unsafe { f(on $(, $arg)*) },
            None => return Err(concat!("OpenH264 has no ", stringify!($name)).into()),
        }
    }};
}

/// The encoder that works everywhere.
pub struct Encoder {
    api: h264::DynamicAPI,
    it: *mut h264::ISVCEncoder,
    out: Box<h264::SFrameBSInfo>,
}

// SAFETY: the encoder may be used from any thread, one at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(plan: Plan) -> Res<Self> {
        let api = h264::DynamicAPI::from_source();
        let mut it = ptr::null_mut();
        // SAFETY: it writes one pointer.
        ok("start", unsafe { api.WelsCreateSVCEncoder(&mut it) })?;
        let me = Self { api, it, out: Box::default() };
        let mut p = h264::SEncParamExt::default();
        ok("start", call!(me.it, GetDefaultParams, &mut p))?;
        let (w, h) = (plan.size.0 as c_int, plan.size.1 as c_int);
        // A core for every so many pixels, and never all of them: a game needs them more.
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get() as u32);
        let threads = (plan.size.0 * plan.size.1 * plan.fps / 30_000_000 + 1).min(cores / 2).clamp(1, 4);
        p.iUsageType = if plan.text { h264::SCREEN_CONTENT_REAL_TIME } else { h264::CAMERA_VIDEO_REAL_TIME };
        (p.iPicWidth, p.iPicHeight) = (w, h);
        p.fMaxFrameRate = plan.fps as f32;
        p.iTargetBitrate = plan.kbps as c_int * 1000;
        p.iMaxBitrate = plan.kbps as c_int * 1500;
        p.iRCMode = h264::RC_BITRATE_MODE;
        p.bEnableFrameSkip = false;
        p.iComplexityMode = h264::LOW_COMPLEXITY;
        p.uiIntraPeriod = 0;
        p.iNumRefFrame = 1;
        p.eSpsPpsIdStrategy = h264::CONSTANT_ID;
        p.bEnableSceneChangeDetect = false;
        p.bEnableAdaptiveQuant = false;
        p.bEnableBackgroundDetection = !plan.text;
        p.bEnableLongTermReference = false;
        p.iEntropyCodingModeFlag = 0;
        p.iMultipleThreadIdc = threads as u16;
        p.iMinQp = 10;
        p.iMaxQp = 42;
        (p.iSpatialLayerNum, p.iTemporalLayerNum) = (1, 1);
        let l = &mut p.sSpatialLayers[0];
        (l.iVideoWidth, l.iVideoHeight) = (w, h);
        l.fFrameRate = plan.fps as f32;
        l.iSpatialBitrate = p.iTargetBitrate;
        l.iMaxSpatialBitrate = p.iMaxBitrate;
        l.uiProfileIdc = h264::PRO_BASELINE;
        l.sSliceArgument.uiSliceMode = if threads > 1 { h264::SM_FIXEDSLCNUM_SLICE } else { h264::SM_SINGLE_SLICE };
        l.sSliceArgument.uiSliceNum = threads;
        l.bVideoSignalTypePresent = true;
        l.uiVideoFormat = 5;
        l.bFullRange = false;
        l.bColorDescriptionPresent = true;
        (l.uiColorPrimaries, l.uiTransferCharacteristics, l.uiColorMatrix) = (1, 1, 1);
        let mut quiet = h264::WELS_LOG_QUIET;
        call!(me.it, SetOption, h264::ENCODER_OPTION_TRACE_LEVEL, (&raw mut quiet).cast::<c_void>());
        ok("take these settings", call!(me.it, InitializeExt, &p))?;
        Ok(me)
    }

    fn rate_to(&mut self, kbps: u32) -> Res<()> {
        for (what, rate) in
            [(h264::ENCODER_OPTION_MAX_BITRATE, kbps * 1500), (h264::ENCODER_OPTION_BITRATE, kbps * 1000)]
        {
            let mut b = h264::SBitrateInfo { iLayer: h264::SPATIAL_LAYER_ALL, iBitrate: rate as c_int };
            ok("change its rate", call!(self.it, SetOption, what, (&raw mut b).cast::<c_void>()))?;
        }
        Ok(())
    }
}

impl Encode for Encoder {
    fn encode(&mut self, p: &Picture, key: bool, at: u32) -> Res<Option<Made>> {
        if key {
            ok("start anew", call!(self.it, ForceIntraFrame, true))?;
        }
        let from = h264::SSourcePicture {
            iColorFormat: h264::videoFormatI420,
            iStride: [p.strides[0] as c_int, p.strides[1] as c_int, p.strides[2] as c_int, 0],
            pData: [
                p.planes[0].as_ptr().cast_mut(),
                p.planes[1].as_ptr().cast_mut(),
                p.planes[2].as_ptr().cast_mut(),
                ptr::null_mut(),
            ],
            iPicWidth: p.width as c_int,
            iPicHeight: p.height as c_int,
            uiTimeStamp: i64::from(at),
            ..Default::default()
        };
        ok("encode", call!(self.it, EncodeFrame, &from, &raw mut *self.out))?;
        if self.out.eFrameType == h264::videoFrameTypeSkip || self.out.iFrameSizeInBytes <= 0 {
            return Ok(None);
        }
        let mut b = Vec::with_capacity(self.out.iFrameSizeInBytes as usize);
        for l in &self.out.sLayerInfo[..self.out.iLayerNum as usize] {
            // SAFETY: the encoder says how many parts there are and how long each is, all in one buffer.
            unsafe {
                let parts = std::slice::from_raw_parts(l.pNalLengthInByte, l.iNalCount as usize);
                let all = parts.iter().sum::<c_int>() as usize;
                b.extend_from_slice(std::slice::from_raw_parts(l.pBsBuf, all));
            }
        }
        Ok(Some((self.out.eFrameType == h264::videoFrameTypeIDR, b)))
    }

    fn rate(&mut self, kbps: u32) {
        if let Err(e) = self.rate_to(kbps) {
            tracing::debug!("{e}");
        }
    }

    fn name(&self) -> &'static str {
        "OpenH264"
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: it was made by the same library and isn't used after this.
        unsafe {
            if let Some(f) = (**self.it).Uninitialize {
                f(self.it);
            }
            self.api.WelsDestroySVCEncoder(self.it);
        }
    }
}

/// The decoder that works everywhere.
pub struct Decoder {
    api: h264::DynamicAPI,
    it: *mut h264::ISVCDecoder,
}

// SAFETY: the decoder may be used from any thread, one at a time.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Res<Self> {
        let api = h264::DynamicAPI::from_source();
        let mut it = ptr::null_mut();
        // SAFETY: it writes one pointer.
        ok("start", unsafe { api.WelsCreateDecoder(&mut it) })?;
        let me = Self { api, it };
        let mut quiet = h264::WELS_LOG_QUIET;
        call!(me.it, SetOption, h264::DECODER_OPTION_TRACE_LEVEL, (&raw mut quiet).cast::<c_void>());
        let p = h264::SDecodingParam {
            sVideoProperty: h264::SVideoProperty {
                size: size_of::<h264::SVideoProperty>() as u32,
                eVideoBsType: h264::VIDEO_BITSTREAM_AVC,
            },
            // A broken picture is worse than none. The next whole one is asked for right away.
            eEcActiveIdc: h264::ERROR_CON_DISABLE,
            ..Default::default()
        };
        ok("start", call!(me.it, Initialize, &p))?;
        Ok(me)
    }
}

/// The largest picture that is taken from someone else.
pub const MOST: (c_int, c_int) = (4096, 2304);

impl Decode for Decoder {
    fn decode(&mut self, b: &[u8], to: &mut Picture) -> Res<bool> {
        let len = c_int::try_from(b.len()).map_err(|_| "a frame is too big")?;
        self.take(to, |it, planes, about| Ok(call!(it, DecodeFrameNoDelay, b.as_ptr(), len, planes, about)))
    }
}

impl Decoder {
    /// Gives the next picture that is still inside, once there are no more frames. Pictures that others were made from
    /// can come out late.
    pub fn flush(&mut self, to: &mut Picture) -> Res<bool> {
        self.take(to, |it, planes, about| Ok(call!(it, FlushFrame, planes, about)))
    }

    fn take(
        &mut self,
        to: &mut Picture,
        work: impl FnOnce(*mut h264::ISVCDecoder, *mut *mut u8, *mut h264::SBufferInfo) -> Res<h264::DECODING_STATE>,
    ) -> Res<bool> {
        let mut planes = [ptr::null_mut::<u8>(); 3];
        let mut about = h264::SBufferInfo::default();
        ok("decode", work(self.it, planes.as_mut_ptr(), &mut about)?)?;
        if about.iBufferStatus != 1 || planes.iter().any(|p| p.is_null()) {
            return Ok(false);
        }
        // SAFETY: a finished picture has this part of the union.
        let s = unsafe { about.UsrData.sSystemBuffer };
        let strides = [s.iStride[0], s.iStride[1], s.iStride[1]].map(|n| n as isize);
        // SAFETY: the decoder keeps the picture until it gets the next frame.
        *to = unsafe { copy((s.iWidth, s.iHeight), planes.map(<*mut u8>::cast_const), strides)? };
        Ok(true)
    }
}

/// Copies a picture out of a decoder, without what is between its lines.
///
/// # Safety
/// The planes must have as many lines as the picture says, each as long as its stride.
pub unsafe fn copy((w, h): (c_int, c_int), planes: [*const u8; 3], strides: [isize; 3]) -> Res<Picture> {
    let small = w <= MOST.0 && h <= MOST.1 || w <= MOST.1 && h <= MOST.0;
    let long = strides[0] >= w as isize && strides[1..].iter().all(|s| *s >= w as isize / 2);
    if w < 2 || h < 2 || !small || !long || planes.iter().any(|p| p.is_null()) {
        return Err(format!("a picture of {w} by {h}"));
    }
    let (w, h) = (w as usize & !1, h as usize & !1);
    Ok(Picture {
        width: w as u32,
        height: h as u32,
        planes: std::array::from_fn(|i| {
            let (w, h) = if i == 0 { (w, h) } else { (w / 2, h / 2) };
            let mut plane = Vec::with_capacity(w * h);
            for y in 0..h {
                // SAFETY: the caller promises that this line is there.
                plane.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(planes[i].offset(y as isize * strides[i]), w)
                });
            }
            plane
        }),
        strides: [w as u32, w as u32 / 2, w as u32 / 2],
    })
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: it was made by the same library and isn't used after this.
        unsafe {
            if let Some(f) = (**self.it).Uninitialize {
                f(self.it);
            }
            self.api.WelsDestroyDecoder(self.it);
        }
    }
}

/// How alike two pictures are, in decibels. Above 35 they look the same.
pub(crate) fn likeness(a: &Picture, b: &Picture) -> f64 {
    let off: u64 = a.planes[0].iter().zip(&b.planes[0]).map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum();
    10.0 * (255.0f64.powi(2) / (off as f64 / a.planes[0].len() as f64).max(1e-6)).log10()
}

#[cfg(test)]
pub(crate) fn drawn(width: u32, height: u32, t: u32) -> crate::Shot {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let ball = (x as i32 - (100 + t as i32 * 6)).pow(2) + (y as i32 - 120).pow(2) < 2500;
            let c = if ball {
                [40, 80, 230]
            } else {
                [(x * 255 / width) as u8, (y * 255 / height) as u8, ((x / 40 + y / 40) % 2 * 90) as u8]
            };
            data.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    crate::Shot { width, height, stride: width * 4, red_first: false, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for text in [false, true] {
            let plan = Plan { size: (640, 360), fps: 60, kbps: 3000, text };
            let mut e = Encoder::new(plan).unwrap();
            let mut d = Decoder::new().unwrap();
            let (mut p, mut q) = (Picture::default(), Picture::default());
            let mut sent = 0;
            for t in 0..60 {
                p.read(&drawn(640, 360, t)).unwrap();
                let (key, b) = e.encode(&p, t == 40, t * 16).unwrap().unwrap();
                assert_eq!(key, t == 0 || t == 40, "{t}");
                sent += b.len();
                assert!(d.decode(&b, &mut q).unwrap());
                assert!(likeness(&p, &q) > 32.0, "{t}: {}", likeness(&p, &q));
            }
            // A second, so the rate is what was asked for or less.
            assert!(sent * 8 < 4_500_000, "{sent}");
            e.rate(1000);
            assert!(e.encode(&p, false, 1000).unwrap().is_some());
        }
    }

    #[test]
    fn an_encoder_has_to_prove_itself() {
        let plan = Plan { size: (320, 180), fps: 30, kbps: 800, text: false };
        assert!(prove(Box::new(Encoder::new(plan).unwrap()), plan).is_ok());
        assert!(encoder(plan, PLAYS, false).is_ok());
        let wrong = Plan { size: (160, 90), ..plan };
        assert!(prove(Box::new(Encoder::new(wrong).unwrap()), plan).is_err());
    }

    #[test]
    fn rubbish_does_no_harm() {
        let mut d = Decoder::new().unwrap();
        let mut q = Picture::default();
        let _ = d.decode(&[7; 900], &mut q);
        let _ = d.decode(&[], &mut q);
        let mut e = Encoder::new(Plan { size: (64, 64), fps: 30, kbps: 200, text: false }).unwrap();
        let (_, mut b) = e.encode(&Picture::new(64, 64), true, 0).unwrap().unwrap();
        assert!(Decoder::new().unwrap().decode(&b, &mut q).unwrap());
        for i in 0..b.len() {
            b[i] ^= 0x55;
            let _ = d.decode(&b, &mut q);
        }
    }
}

#[cfg(test)]
mod sizes {
    use super::*;

    /// Writes numbers the way H.264 does.
    #[derive(Default)]
    struct Bits(Vec<bool>);

    impl Bits {
        fn put(mut self, n: u32, len: u32) -> Self {
            self.0.extend((0..len).rev().map(|i| n >> i & 1 == 1));
            self
        }
        fn ue(self, n: u32) -> Self {
            let len = 32 - (n + 1).leading_zeros();
            self.put(0, len - 1).put(n + 1, len)
        }
        fn nal(mut self, kind: u8) -> Vec<u8> {
            self = self.put(1, 1);
            let mut out = vec![0, 0, 0, 1, kind];
            for b in self.0.chunks(8) {
                let b = b.iter().enumerate().fold(0, |n, (i, b)| n | u8::from(*b) << (7 - i));
                if b < 4 && out.ends_with(&[0, 0]) && out.len() > 5 {
                    out.push(3);
                }
                out.push(b);
            }
            out
        }
    }

    /// A whole picture without a change in it that says it is this many blocks of 16 wide and high, with `refs` to keep.
    fn claims(w: u32, h: u32, refs: u32) -> Vec<u8> {
        let sps = Bits::default().put(66, 8).put(0, 8).put(52, 8).ue(0).ue(0).ue(2).ue(refs).put(0, 1);
        let sps = sps.ue(w - 1).ue(h - 1).put(1, 1).put(1, 1).put(0, 1).put(0, 1).nal(0x67);
        let pps = Bits::default().ue(0).ue(0).put(0, 1).put(0, 1).ue(0).ue(0).ue(0).put(0, 1).put(0, 2);
        let pps = pps.ue(0).ue(0).ue(0).put(0, 3).nal(0x68);
        // The first block is grey, and the rest is missing.
        let slice = Bits::default().ue(0).ue(7).ue(0).put(0, 4).ue(0).put(0, 2).ue(0).ue(3).ue(0).ue(0).put(1, 1);
        [sps, pps, slice.nal(0x65)].concat()
    }

    /// Nobody gets a picture of any size they like, nor the memory for one.
    #[test]
    fn sizes_that_nobody_sends() {
        let size = |w, h, refs| {
            let (mut d, mut q) = (Decoder::new().unwrap(), Picture::default());
            d.decode(&claims(w, h, refs), &mut q).map(|yes| yes.then_some((q.width, q.height)))
        };
        // The smallest there is.
        assert_eq!(size(1, 1, 1), Ok(Some((16, 16))));
        // The rest of it is missing.
        assert_eq!(size(20, 12, 1), Ok(None));
        // The largest that is taken has as much in it as `MOST`, and with one more it is refused before it costs anything.
        assert_eq!(size(256, 144, 1), Ok(None));
        for (w, h) in [(257, 144), (1000, 1000), (65_536, 65_536), (1 << 20, 1)] {
            assert!(size(w, h, 1).is_err(), "{w} by {h}");
        }
    }

    #[test]
    fn only_pictures_of_a_usual_size_are_copied() {
        let b = [9u8; 64];
        let take = |w, h| unsafe { copy((w, h), [b.as_ptr(); 3], [i32::MAX as isize; 3]) };
        for (w, h) in [(0, 0), (1, 1), (1, 2), (-2, 2), (4098, 2), (16_000, 16_000), (4096, 4096), (i32::MAX, 2)] {
            assert!(take(w, h).is_err(), "{w} by {h}");
        }
        let p = unsafe { copy((3, 2), [b.as_ptr(); 3], [4, 2, 2]) }.unwrap();
        assert_eq!((p.width, p.height, p.planes[0].len()), (2, 2, 4));
    }
}
