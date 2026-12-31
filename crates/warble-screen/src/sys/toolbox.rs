// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The H.264 encoder of a Mac, through VideoToolbox.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null, null_mut, without_provenance_mut};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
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
    /// The other end, which the callback uses. Each picture that the session works on holds it as well.
    out: Arc<Out>,
    fps: u32,
    /// It took too long for a picture, so nothing waits for it any more.
    stuck: bool,
}

/// Where the frames go.
struct Out {
    to: Mutex<To>,
    /// How many pictures are being worked on.
    count: Mutex<usize>,
    less: Condvar,
    /// How many of them failed, one after the other.
    failed: AtomicU32,
}

enum To {
    Back(Sender<Option<Made>>),
    Later(Later),
    /// The encoder is closed, so nobody takes them any more.
    Nobody,
}

impl Out {
    fn change(&self, to: To) {
        *self.to.lock().unwrap_or_else(PoisonError::into_inner) = to;
    }
}

/// Counts a picture as done, whatever happened to it.
struct Done<'a>(&'a Out);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        let mut count = self.0.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.saturating_sub(1);
        self.0.less.notify_all();
    }
}

/// The encoder works at several pictures at a time. With more of them it is too slow, and that has to show.
const MOST: usize = 3;
/// After this many failures one after the other it won't get any better.
const FAILURES: u32 = 5;

// SAFETY: a session may be used from any thread, one at a time.
unsafe impl Send for Toolbox {}

fn ok(what: &str, code: i32) -> Res<()> {
    if code == 0 { Ok(()) } else { Err(format!("VideoToolbox couldn't {what} ({code})")) }
}

impl Toolbox {
    fn new(plan: Plan) -> Res<Self> {
        let (tx, made) = channel();
        let out = Arc::new(Out {
            to: Mutex::new(To::Back(tx)),
            count: Mutex::default(),
            less: Condvar::new(),
            failed: AtomicU32::new(0),
        });
        let mut it = null_mut();
        // SAFETY: the callback gets something that lives until it has run for each picture.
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
                Arc::as_ptr(&out).cast_mut().cast(),
                NonNull::from(&mut it),
            )
        };
        let Some(it) = NonNull::new(it).filter(|_| code == 0) else {
            return Err(format!("VideoToolbox couldn't start ({code})"));
        };
        // SAFETY: the session is ours now, and the names come from the framework.
        unsafe {
            let me = Self { it: CFRetained::from_raw(it), made, out, fps: plan.fps, stuck: false };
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
        let waits = matches!(&*self.out.to.lock().unwrap_or_else(PoisonError::into_inner), To::Back(_));
        if self.out.failed.load(Relaxed) >= FAILURES {
            return Err("VideoToolbox makes no frames any more".into());
        }
        {
            let count = self.out.count.lock().unwrap_or_else(PoisonError::into_inner);
            let full = |n: &mut usize| *n >= MOST;
            let wait = self.out.less.wait_timeout_while(count, Duration::from_secs(1), full);
            let (mut count, late) = wait.unwrap_or_else(PoisonError::into_inner);
            if late.timed_out() {
                self.stuck = true;
                return Err("VideoToolbox takes too long".into());
            }
            *count += 1;
        }
        // Until the session has the picture, it counts as done when something goes wrong.
        let done = Done(&self.out);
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
            // The callback gives this back. If the session doesn't take the picture, nobody does: a few bytes stay behind
            // then, which is better than to give it back twice.
            Arc::increment_strong_count(Arc::as_ptr(&self.out));
            ok("encode", self.it.encode_frame(&b, now, long, how, about, null_mut()))?;
            std::mem::forget(done);
            if !waits {
                return Ok(None);
            }
            ok("finish", self.it.complete_frames(now))?;
        }
        self.made.recv_timeout(Duration::from_millis(100)).map_err(|_| "VideoToolbox gave nothing".to_string())
    }

    fn hand_over(&mut self, to: Later) -> bool {
        self.out.change(To::Later(to));
        true
    }

    fn finish(&mut self) -> Res<()> {
        if *self.out.count.lock().unwrap_or_else(PoisonError::into_inner) == 0 {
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
        // One that is being sent right now still goes out before this goes on, and none does after it.
        self.out.change(To::Nobody);
        if !self.stuck
            && let Err(e) = self.finish()
        {
            tracing::debug!("{e}");
        }
        // SAFETY: the session is ours, and a callback that still comes has its own hold on what it uses.
        unsafe { self.it.invalidate() };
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
    // SAFETY: `encode` got a hold on it for this picture, and it is given back here, once.
    let out = unsafe { Arc::from_raw(to.cast_const().cast::<Out>()) };
    let done = Done(&out);
    // The framework can't go on after a panic in here.
    let end = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the sample lives through this call.
        let made = unsafe { sample.as_ref().filter(|_| code == 0).and_then(|s| unpack(s)) };
        let about = about.addr();
        match &*out.to.lock().unwrap_or_else(PoisonError::into_inner) {
            To::Back(to) => _ = to.send(made),
            To::Later(to) => to(about as u32, about >> 32 != 0, made),
            To::Nobody => {}
        }
    }));
    if code == 0 && end.is_ok() {
        out.failed.store(0, Relaxed);
    } else {
        out.failed.fetch_add(1, Relaxed);
    }
    drop(done);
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
    use std::sync::atomic::AtomicBool;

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
    #[test]
    fn it_can_go_with_pictures_inside() {
        let plan = Plan { size: (640, 360), fps: 60, kbps: 1500, text: false };
        let mut p = Picture::default();
        p.read(&drawn(640, 360, 0)).unwrap();
        for _ in 0..200 {
            let mut e = Toolbox::new(plan).unwrap();
            let gone = Arc::new(AtomicBool::new(false));
            let late = Arc::new(AtomicU32::new(0));
            let (g, l) = (gone.clone(), late.clone());
            let to = move |_, _, _| _ = l.fetch_add(u32::from(g.load(Relaxed)), Relaxed);
            assert!(e.hand_over(Box::new(to)));
            for t in 0..MOST as u32 {
                e.encode(&p, t == 0, t * 16).unwrap();
            }
            let out = Arc::downgrade(&e.out);
            drop(e);
            gone.store(true, Relaxed);
            std::thread::sleep(Duration::from_millis(2));
            for _ in 0..100 {
                if out.strong_count() > 0 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            assert_eq!(out.strong_count(), 0, "each picture gave back what it held");
            assert_eq!(late.load(Relaxed), 0, "nothing comes after it is gone");
        }
    }

    #[test]
    fn it_outlives_a_panic_of_whoever_takes_the_frames() {
        let plan = Plan { size: (640, 360), fps: 60, kbps: 1500, text: false };
        let mut e = Toolbox::new(plan).unwrap();
        assert!(e.hand_over(Box::new(|_, _, _| panic!("on purpose"))));
        let mut p = Picture::default();
        p.read(&drawn(640, 360, 0)).unwrap();
        let all: Vec<_> = (0..20).map(|t| e.encode(&p, t == 0, t * 16)).collect();
        e.finish().unwrap();
        assert_eq!(*e.out.count.lock().unwrap(), 0);
        assert!(all.iter().any(|x| x.is_err()), "it says that nothing comes of it");
    }
}
