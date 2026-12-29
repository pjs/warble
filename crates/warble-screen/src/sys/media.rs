// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The video encoders in the graphics card, through Media Foundation: NVENC, AMF and Quick Sync all sit behind it.

use std::mem::ManuallyDrop;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation as mf;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

use crate::av1;
use crate::code::{AV1, Encode, Made, Plan};
use crate::{Picture, Res, say};

/// Whether this Windows has Media Foundation. The N editions come without it. Warble loads it only when it is used, so it
/// has to ask here first.
pub fn has_media_foundation() -> bool {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::w;
    static THERE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        // SAFETY: these are parts of Windows, and they stay loaded.
        [w!("mfplat.dll"), w!("mf.dll"), w!("mfreadwrite.dll")]
            .into_iter()
            .all(|n| unsafe { LoadLibraryExW(n, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok())
    });
    *THERE
}

pub fn encoder(plan: Plan, codec: u8) -> Res<Box<dyn Encode>> {
    static START: Once = Once::new();
    if !has_media_foundation() {
        return Err("this Windows has no Media Foundation".into());
    }
    // SAFETY: COM and Media Foundation may be started from any thread, and stay on until the program ends.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        START.call_once(|| drop(mf::MFStartup(mf::MF_VERSION, mf::MFSTARTUP_FULL)));
        Ok(Box::new(Card::new(plan, codec).map_err(say("Media Foundation"))?))
    }
}

struct Card {
    it: mf::IMFTransform,
    events: mf::IMFMediaEventGenerator,
    api: Option<mf::ICodecAPI>,
    plan: Plan,
    codec: u8,
    /// How many pictures it wants right now.
    hungry: u32,
    ready: u32,
    header: Vec<u8>,
    own_samples: bool,
    room: u32,
}

// SAFETY: these transforms may be used from any thread of the multithreaded apartment, one at a time.
unsafe impl Send for Card {}

fn pair(a: u32, b: u32) -> u64 {
    u64::from(a) << 32 | u64::from(b)
}

fn format(codec: u8) -> GUID {
    if codec == AV1 { mf::MFVideoFormat_AV1 } else { mf::MFVideoFormat_H264 }
}

type Win<T> = windows::core::Result<T>;

impl Card {
    /// # Safety
    /// Media Foundation must be running.
    unsafe fn new(plan: Plan, codec: u8) -> Win<Self> {
        let kind = |sub: GUID| mf::MFT_REGISTER_TYPE_INFO { guidMajorType: mf::MFMediaType_Video, guidSubtype: sub };
        let (input, output) = (kind(mf::MFVideoFormat_NV12), kind(format(codec)));
        let flags = mf::MFT_ENUM_FLAG_HARDWARE | mf::MFT_ENUM_FLAG_SORTANDFILTER;
        let (mut all, mut n) = (std::ptr::null_mut(), 0);
        // SAFETY: the list has `n` entries, which are taken out before its memory is freed.
        let found: Vec<mf::IMFActivate> = unsafe {
            let what = mf::MFT_CATEGORY_VIDEO_ENCODER;
            mf::MFTEnumEx(what, flags, Some(&input), Some(&output), &mut all, &mut n)?;
            let v = (0..n as usize).filter_map(|i| all.add(i).read()).collect();
            CoTaskMemFree(Some(all.cast_const().cast()));
            v
        };
        let mut last = windows::core::Error::from(mf::MF_E_TOPO_CODEC_NOT_FOUND);
        for a in found {
            // SAFETY: the caller keeps Media Foundation running.
            match unsafe { Self::open(&a, plan, codec) } {
                Ok(me) => return Ok(me),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    unsafe fn open(a: &mf::IMFActivate, plan: Plan, codec: u8) -> Win<Self> {
        // SAFETY: plain calls on objects that live here.
        unsafe {
            let it: mf::IMFTransform = a.ActivateObject()?;
            let about = it.GetAttributes()?;
            about.SetUINT32(&mf::MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = about.SetUINT32(&mf::MF_LOW_LATENCY, 1);
            let api = it.cast::<mf::ICodecAPI>().ok();
            if let Some(api) = &api {
                let set = |what: &GUID, v: VARIANT| {
                    let _ = api.SetValue(what, &v);
                };
                set(&mf::CODECAPI_AVLowLatencyMode, VARIANT::from(true));
                set(&mf::CODECAPI_AVEncCommonRateControlMode, (mf::eAVEncCommonRateControlMode_CBR.0 as u32).into());
                set(&mf::CODECAPI_AVEncCommonMeanBitRate, (plan.kbps * 1000).into());
                set(&mf::CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
                // Whole pictures come when someone needs one, and otherwise as good as never.
                set(&mf::CODECAPI_AVEncMPVGOPSize, 100_000u32.into());
            }
            let common = |t: &mf::IMFMediaType| -> Win<()> {
                t.SetGUID(&mf::MF_MT_MAJOR_TYPE, &mf::MFMediaType_Video)?;
                t.SetUINT64(&mf::MF_MT_FRAME_SIZE, pair(plan.size.0, plan.size.1))?;
                t.SetUINT64(&mf::MF_MT_FRAME_RATE, pair(plan.fps, 1))?;
                t.SetUINT64(&mf::MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                t.SetUINT32(&mf::MF_MT_INTERLACE_MODE, mf::MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&mf::MF_MT_YUV_MATRIX, mf::MFVideoTransferMatrix_BT709.0 as u32)?;
                t.SetUINT32(&mf::MF_MT_VIDEO_NOMINAL_RANGE, mf::MFNominalRange_16_235.0 as u32)
            };
            let out = mf::MFCreateMediaType()?;
            common(&out)?;
            out.SetGUID(&mf::MF_MT_SUBTYPE, &format(codec))?;
            out.SetUINT32(&mf::MF_MT_AVG_BITRATE, plan.kbps * 1000)?;
            // The simplest kind that the card knows. There is only one of AV1 that everyone plays, and some don't name it.
            let profiles = if codec == AV1 {
                [Some(mf::eAVEncAV1VProfile_Main_420_8.0), None]
            } else {
                [mf::eAVEncH264VProfile_ConstrainedBase.0, mf::eAVEncH264VProfile_Main.0].map(Some)
            };
            let mut set = Ok(());
            for p in profiles {
                match p {
                    Some(p) => out.SetUINT32(&mf::MF_MT_MPEG2_PROFILE, p as u32)?,
                    None => out.DeleteItem(&mf::MF_MT_MPEG2_PROFILE)?,
                }
                set = it.SetOutputType(0, &out, 0);
                if set.is_ok() {
                    break;
                }
            }
            set?;
            let input = mf::MFCreateMediaType()?;
            common(&input)?;
            input.SetGUID(&mf::MF_MT_SUBTYPE, &mf::MFVideoFormat_NV12)?;
            it.SetInputType(0, &input, 0)?;
            let events = it.cast()?;
            let info = it.GetOutputStreamInfo(0)?;
            let own = mf::MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | mf::MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
            it.ProcessMessage(mf::MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            it.ProcessMessage(mf::MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            it.ProcessMessage(mf::MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                it,
                events,
                api,
                plan,
                codec,
                hungry: 0,
                ready: 0,
                header: vec![],
                own_samples: info.dwFlags & own as u32 != 0,
                room: info.cbSize.max(plan.size.0 * plan.size.1),
            })
        }
    }

    /// Takes in what the encoder has to say, until `enough` or for as long as `wait`.
    fn listen(&mut self, wait: Duration, enough: impl Fn(&Self) -> bool) -> Win<bool> {
        let until = Instant::now() + wait;
        loop {
            // SAFETY: a plain call.
            match unsafe { self.events.GetEvent(mf::MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => {
                    // SAFETY: a plain call.
                    let kind = unsafe { e.GetType()? };
                    if kind == mf::METransformNeedInput.0 as u32 {
                        self.hungry += 1;
                    } else if kind == mf::METransformHaveOutput.0 as u32 {
                        self.ready += 1;
                    }
                }
                Err(e) if e.code() == mf::MF_E_NO_EVENTS_AVAILABLE => {
                    if enough(self) {
                        return Ok(true);
                    }
                    if Instant::now() >= until {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_micros(300));
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn feed(&mut self, p: &Picture, at: u32) -> Win<()> {
        let (w, h) = (p.width as usize, p.height as usize);
        let len = w * h * 3 / 2;
        // SAFETY: the buffer is as long as was asked for, and is unlocked again before it is used.
        unsafe {
            let b = mf::MFCreateMemoryBuffer(len as u32)?;
            let mut to = std::ptr::null_mut();
            b.Lock(&mut to, None, None)?;
            let to = std::slice::from_raw_parts_mut(to, len);
            to[..w * h].copy_from_slice(&p.planes[0][..w * h]);
            for ((o, u), v) in to[w * h..].chunks_exact_mut(2).zip(&p.planes[1]).zip(&p.planes[2]) {
                (o[0], o[1]) = (*u, *v);
            }
            b.Unlock()?;
            b.SetCurrentLength(len as u32)?;
            let s = mf::MFCreateSample()?;
            s.AddBuffer(&b)?;
            s.SetSampleTime(i64::from(at) * 10_000)?;
            s.SetSampleDuration(10_000_000 / i64::from(self.plan.fps))?;
            self.it.ProcessInput(0, &s, 0)?;
        }
        self.hungry -= 1;
        Ok(())
    }

    fn fetch(&mut self) -> Win<Option<Made>> {
        // SAFETY: the sample that goes in is taken out again, so nothing is freed twice.
        unsafe {
            let mut o = mf::MFT_OUTPUT_DATA_BUFFER::default();
            if !self.own_samples {
                let s = mf::MFCreateSample()?;
                s.AddBuffer(&mf::MFCreateMemoryBuffer(self.room)?)?;
                o.pSample = ManuallyDrop::new(Some(s));
            }
            let mut status = 0;
            let mut all = [o];
            let r = self.it.ProcessOutput(0, &mut all, &mut status);
            let [mut o] = all;
            let sample = ManuallyDrop::take(&mut o.pSample);
            drop(ManuallyDrop::take(&mut o.pEvents));
            self.ready = self.ready.saturating_sub(1);
            if let Err(e) = r {
                if e.code() == mf::MF_E_TRANSFORM_STREAM_CHANGE {
                    let t = self.it.GetOutputAvailableType(0, 0)?;
                    self.it.SetOutputType(0, &t, 0)?;
                    return Ok(None);
                }
                return Err(e);
            }
            let Some(s) = sample else { return Ok(None) };
            let key = s.GetUINT32(&mf::MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let b = s.ConvertToContiguousBuffer()?;
            let (mut at, mut len) = (std::ptr::null_mut(), 0);
            b.Lock(&mut at, None, Some(&mut len))?;
            let mut data = std::slice::from_raw_parts(at, len as usize).to_vec();
            b.Unlock()?;
            let has = if self.codec == AV1 { av1::has_header(&data) } else { has_header(&data) };
            if key && !has {
                // Some keep the description of the stream to themselves.
                if self.header.is_empty()
                    && let Ok(t) = self.it.GetOutputCurrentType(0)
                    && let Ok(n) = t.GetBlobSize(&mf::MF_MT_MPEG_SEQUENCE_HEADER)
                {
                    self.header = vec![0; n as usize];
                    t.GetBlob(&mf::MF_MT_MPEG_SEQUENCE_HEADER, &mut self.header, None)?;
                }
                let header = if self.codec == AV1 { av1::header(&self.header) } else { &self.header };
                data.splice(0..0, header.iter().copied());
            }
            Ok(Some((key, data)))
        }
    }
}

/// Whether a frame of H.264 begins by saying how it is to be read.
fn has_header(b: &[u8]) -> bool {
    b.windows(4).take(64).any(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 7)
}

impl Encode for Card {
    fn codec(&self) -> u8 {
        self.codec
    }

    fn encode(&mut self, p: &Picture, key: bool, at: u32) -> Res<Option<Made>> {
        let work = |me: &mut Self| -> Win<Option<Made>> {
            if key && let Some(api) = &me.api {
                // SAFETY: a plain call.
                unsafe { api.SetValue(&mf::CODECAPI_AVEncVideoForceKeyFrame, &1u32.into())? };
            }
            if !me.listen(Duration::from_millis(200), |me| me.hungry > 0)? {
                return Err(mf::MF_E_NOTACCEPTING.into());
            }
            me.feed(p, at)?;
            // One picture goes in and one comes out. A card that holds on to them would only add delay.
            if !me.listen(Duration::from_millis(100), |me| me.ready > 0)? {
                return Ok(None);
            }
            me.fetch()
        };
        work(self).map_err(say("the graphics card"))
    }

    fn rate(&mut self, kbps: u32) {
        if let Some(api) = &self.api {
            // SAFETY: a plain call.
            let _ = unsafe { api.SetValue(&mf::CODECAPI_AVEncCommonMeanBitRate, &(kbps * 1000).into()) };
        }
    }

    fn name(&self) -> &'static str {
        if self.codec == AV1 { "The graphics card, AV1" } else { "The graphics card" }
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: nobody uses it after this.
        unsafe {
            let _ = self.it.ProcessMessage(mf::MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if let Ok(s) = self.it.cast::<mf::IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}
