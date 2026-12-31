// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The H.264 encoder of a Mac, through VideoToolbox.

use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut, without_provenance_mut};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    kCMVideoCodecType_H264,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox as vt;

use crate::code::{Encode, H264, Later, Made, Plan};
use crate::{Picture, Res};

pub fn encoder(plan: Plan, codec: u8) -> Res<Box<dyn Encode>> {
    if codec != H264 {
        return Err("no Mac makes it".into());
    }
    Ok(Box::new(Toolbox::new(plan)?))
}

struct Toolbox {
    it: CFRetained<vt::VTCompressionSession>,
    made: Receiver<Option<Made>>,
    /// The other end, which the callback uses.
    to: *mut Out,
    fps: u32,
}

/// Where the frames go.
struct Out {
    made: Sender<Option<Made>>,
    /// Takes them instead, once it is there.
    later: Mutex<Option<Later>>,
    /// How many pictures are being worked on.
    count: Mutex<usize>,
    less: Condvar,
}

/// The encoder works at several pictures at a time. With more of them it is too slow, and that has to show.
const MOST: usize = 3;

// SAFETY: a session may be used from any thread, one at a time.
unsafe impl Send for Toolbox {}

fn ok(what: &str, code: i32) -> Res<()> {
    if code == 0 { Ok(()) } else { Err(format!("VideoToolbox couldn't {what} ({code})")) }
}

impl Toolbox {
    fn new(plan: Plan) -> Res<Self> {
        let (tx, made) = channel();
        let out = Out { made: tx, later: Mutex::default(), count: Mutex::default(), less: Condvar::new() };
        let to = Box::into_raw(Box::new(out));
        let mut it = null_mut();
        // SAFETY: the callback gets something that lives until the session has ended.
        let code = unsafe {
            vt::VTCompressionSession::create(
                None,
                plan.size.0 as i32,
                plan.size.1 as i32,
                kCMVideoCodecType_H264,
                None,
                None,
                None,
                Some(took),
                to.cast(),
                NonNull::from(&mut it),
            )
        };
        let Some(it) = NonNull::new(it).filter(|_| code == 0) else {
            // SAFETY: there is no session that could use it.
            drop(unsafe { Box::from_raw(to) });
            return Err(format!("VideoToolbox couldn't start ({code})"));
        };
        // SAFETY: the session is ours now, and the names come from the framework.
        unsafe {
            let me = Self { it: CFRetained::from_raw(it), made, to, fps: plan.fps };
            let yes: &CFType = CFBoolean::new(true);
            let no: &CFType = CFBoolean::new(false);
            me.set(vt::kVTCompressionPropertyKey_RealTime, yes);
            me.set(vt::kVTCompressionPropertyKey_AllowFrameReordering, no);
            me.set(vt::kVTCompressionPropertyKey_ProfileLevel, vt::kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel);
            me.set(vt::kVTCompressionPropertyKey_MaxKeyFrameInterval, &CFNumber::new_i32(100_000));
            me.set(vt::kVTCompressionPropertyKey_ExpectedFrameRate, &CFNumber::new_i32(plan.fps as i32));
            me.set(vt::kVTCompressionPropertyKey_AverageBitRate, &CFNumber::new_i32(plan.kbps as i32 * 1000));
            ok("prepare", me.it.prepare_to_encode_frames())?;
            Ok(me)
        }
    }

    fn out(&self) -> &Out {
        // SAFETY: it lives as long as this, and nobody ever changes it as a whole.
        unsafe { &*self.to }
    }

    /// Changes a setting. An encoder that doesn't know it does without.
    fn set(&self, what: &CFString, to: &CFType) {
        // SAFETY: a session is what this function takes.
        unsafe { vt::VTSessionSetProperty(&self.it, what, Some(to)) };
    }
}

/// Copies one plane into memory whose lines may be longer. `two` puts a second plane between its bytes.
///
/// # Safety
/// `to` must have `h` lines of `stride` bytes.
unsafe fn fill(to: *mut u8, stride: usize, p: &[u8], two: Option<&[u8]>, w: usize, h: usize) {
    for y in 0..h {
        // SAFETY: the caller promises that this line is there.
        let line = unsafe { std::slice::from_raw_parts_mut(to.add(y * stride), if two.is_some() { w * 2 } else { w }) };
        match two {
            None => line.copy_from_slice(&p[y * w..(y + 1) * w]),
            Some(q) => {
                for (o, (a, b)) in line.chunks_exact_mut(2).zip(p[y * w..].iter().zip(&q[y * w..])) {
                    (o[0], o[1]) = (*a, *b);
                }
            }
        }
    }
}

impl Encode for Toolbox {
    fn encode(&mut self, p: &Picture, key: bool, at: u32) -> Res<Option<Made>> {
        let (w, h) = (p.width as usize, p.height as usize);
        while self.made.try_recv().is_ok() {}
        let waits = self.out().later.lock().unwrap_or_else(PoisonError::into_inner).is_none();
        {
            let count = self.out().count.lock().unwrap_or_else(PoisonError::into_inner);
            let full = |n: &mut usize| *n >= MOST;
            let wait = self.out().less.wait_timeout_while(count, Duration::from_secs(1), full);
            let (mut count, late) = wait.unwrap_or_else(PoisonError::into_inner);
            if late.timed_out() {
                return Err("VideoToolbox takes too long".into());
            }
            *count += 1;
        }
        // SAFETY: the buffer is written only while it is locked, within the lines it says it has.
        unsafe {
            let mut b: *mut CVPixelBuffer = null_mut();
            let kind = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
            ok("get memory", CVPixelBufferCreate(None, w, h, kind, None, NonNull::from(&mut b)))?;
            let b = CFRetained::from_raw(NonNull::new(b).ok_or("no memory")?);
            let flags = CVPixelBufferLockFlags(0);
            ok("lock", CVPixelBufferLockBaseAddress(&b, flags))?;
            let plane =
                |i| (CVPixelBufferGetBaseAddressOfPlane(&b, i).cast::<u8>(), CVPixelBufferGetBytesPerRowOfPlane(&b, i));
            let ((y, ys), (c, cs)) = (plane(0), plane(1));
            fill(y, ys, &p.planes[0], None, w, h);
            fill(c, cs, &p.planes[1], Some(&p.planes[2]), w / 2, h / 2);
            CVPixelBufferUnlockBaseAddress(&b, flags);
            let time = |value: i64, timescale: i32| CMTime { value, timescale, flags: CMTimeFlags::Valid, epoch: 0 };
            let anew: CFRetained<CFDictionary<CFString, CFType>> = CFDictionary::from_slices(
                &[vt::kVTEncodeFrameOptionKey_ForceKeyFrame],
                &[CFBoolean::new(true) as &CFType],
            );
            let how = key.then(|| anew.as_opaque());
            let now = time(i64::from(at), 1000);
            let long = time(1, self.fps as i32);
            // Only a number goes along with the picture.
            let about = without_provenance_mut(at as usize | usize::from(key) << 32);
            ok("encode", self.it.encode_frame(&b, now, long, how, about, null_mut()))?;
            if !waits {
                return Ok(None);
            }
            ok("finish", self.it.complete_frames(now))?;
        }
        self.made.recv_timeout(Duration::from_millis(100)).map_err(|_| "VideoToolbox gave nothing".to_string())
    }

    fn hand_over(&mut self, to: Later) -> bool {
        *self.out().later.lock().unwrap_or_else(PoisonError::into_inner) = Some(to);
        true
    }

    fn finish(&mut self) -> Res<()> {
        if *self.out().count.lock().unwrap_or_else(PoisonError::into_inner) == 0 {
            return Ok(());
        }
        // SAFETY: a time that isn't valid stands for all of them.
        ok("finish", unsafe {
            self.it.complete_frames(CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 })
        })
    }

    fn rate(&mut self, kbps: u32) {
        // SAFETY: the name comes from the framework.
        self.set(unsafe { vt::kVTCompressionPropertyKey_AverageBitRate }, &CFNumber::new_i32(kbps as i32 * 1000));
    }

    fn name(&self) -> &'static str {
        "VideoToolbox"
    }
}

impl Drop for Toolbox {
    fn drop(&mut self) {
        // SAFETY: after it is invalidated the session never calls back, so this can go.
        unsafe {
            self.it.invalidate();
            drop(Box::from_raw(self.to));
        }
    }
}

/// Takes a frame from the encoder.
unsafe extern "C-unwind" fn took(
    to: *mut c_void,
    about: *mut c_void,
    code: i32,
    _: vt::VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: `to` was given when the session was made, and the sample lives through this call.
    let (to, made) = unsafe { (&*to.cast::<Out>(), sample.as_ref().filter(|_| code == 0).and_then(|s| unpack(s))) };
    let about = about.addr();
    match &*to.later.lock().unwrap_or_else(PoisonError::into_inner) {
        Some(later) => later(about as u32, about >> 32 != 0, made),
        None => _ = to.made.send(made),
    }
    let mut count = to.count.lock().unwrap_or_else(PoisonError::into_inner);
    *count = count.saturating_sub(1);
    to.less.notify_all();
}

/// The start of each part of a stream.
const START: [u8; 4] = [0, 0, 0, 1];

/// Turns the lengths in front of the parts into the marks that every decoder knows.
unsafe fn unpack(s: &CMSampleBuffer) -> Option<Made> {
    // SAFETY: everything is read while the sample holds it, and within the lengths that it gives.
    let packed = unsafe {
        let b = s.data_buffer()?;
        let n = b.data_length();
        let mut v = vec![0u8; n];
        (b.copy_data_bytes(0, n, NonNull::new(v.as_mut_ptr())?.cast()) == 0).then_some(v)?
    };
    let mut parts = vec![];
    let mut rest = &packed[..];
    while let Some((n, after)) = rest.split_first_chunk::<4>() {
        let n = u32::from_be_bytes(*n) as usize;
        parts.push(after.get(..n)?);
        rest = &after[n..];
    }
    let key = parts.iter().any(|p| p.first().is_some_and(|b| b & 31 == 5));
    let mut out = Vec::with_capacity(packed.len() + 64);
    if key {
        // SAFETY: as above.
        let f = unsafe { s.format_description()? };
        for i in 0..2 {
            // SAFETY: as above.
            out.extend_from_slice(&START);
            out.extend_from_slice(unsafe { header(&f, i)? });
        }
    }
    for p in parts {
        out.extend_from_slice(&START);
        out.extend_from_slice(p);
    }
    Some((key, out))
}

unsafe fn header(f: &CMFormatDescription, i: usize) -> Option<&[u8]> {
    let (mut at, mut n) = (null::<u8>(), 0);
    // SAFETY: the description owns the bytes, and lives as long as the result.
    unsafe {
        let code = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(f, i, &mut at, &mut n, null_mut(), null_mut());
        (code == 0 && !at.is_null()).then(|| std::slice::from_raw_parts(at, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::drawn;

    #[test]
    fn it_hands_over_every_picture_with_its_own_time() {
        let plan = Plan { size: (640, 360), fps: 60, kbps: 1500, text: false };
        let mut e = Toolbox::new(plan).unwrap();
        let (tx, rx) = channel();
        assert!(e.hand_over(Box::new(move |at, whole, made| _ = tx.send((at, whole, made)))));
        let mut p = Picture::default();
        for t in 0..20 {
            p.read(&drawn(640, 360, t)).unwrap();
            assert!(e.encode(&p, t == 0 || t == 10, 1000 + t * 16).unwrap().is_none());
            std::thread::sleep(Duration::from_millis(16));
        }
        e.finish().unwrap();
        // Those that it left out are in there as well, so none is missing now.
        let all: Vec<_> = rx.try_iter().collect();
        assert_eq!(all.iter().map(|x| x.0).collect::<Vec<_>>(), (0..20).map(|t| 1000 + t * 16).collect::<Vec<_>>());
        assert_eq!(all.iter().filter(|x| x.1).count(), 2);
        assert!(all.iter().all(|x| !x.1 || x.2.as_ref().is_none_or(|m| m.0)), "it starts anew where it has to");
        assert!(all.iter().filter(|x| x.2.is_some()).count() > 10);
    }
}
