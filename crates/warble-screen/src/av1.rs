// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! From AV1 to pictures, with rav1d, the decoder dav1d written in Rust.
//!
//! rav1d 1.1 panics about many frames that make no sense, in functions that can't unwind, which ends the whole program.
//! Anyone in a call could send such a frame. So it works in a thread of its own, and that thread stops for good in the
//! moment it would panic. After that, whoever sent the frame gets asked for H.264, and the streams of others go on. A thread
//! that stopped keeps its memory, so after a few of them this computer says that it can't play AV1 until Warble starts again.

use std::cell::RefCell;
use std::mem::MaybeUninit;
use std::panic;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};

use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::DAV1D_PIXEL_LAYOUT_I420;
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib as dav1d;

use crate::code::{Decode, MOST, copy};
use crate::{Picture, Res, say};

type Answer = Res<Option<Picture>>;

thread_local! {
    /// Where to say that this thread has to stop, if it decodes.
    static ANSWER: RefCell<Option<(Sender<Answer>, Arc<AtomicBool>)>> = const { RefCell::new(None) };
}

/// How often rav1d panicked since the start.
static STOPS: AtomicU8 = AtomicU8::new(0);
/// After this many of them there is no AV1 any more. Each one may keep a few pictures of the largest size.
const STOPS_MOST: u8 = 3;

pub fn stopped() -> bool {
    STOPS.load(Relaxed) >= STOPS_MOST
}

/// Makes the threads that decode stop where they would panic. Other threads panic as before.
fn guard() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let before = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let Some((to, stopped)) = ANSWER.with(|a| a.try_borrow_mut().ok()?.take()) else { return before(info) };
            STOPS.fetch_add(1, Relaxed);
            stopped.store(true, Relaxed);
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let _ = to.send(Err(format!("the AV1 decoder stopped at {at}")));
            loop {
                std::thread::park();
            }
        }));
    });
}

/// Decodes in a thread of its own, which ends when this is dropped.
pub struct Decoder {
    to: SyncSender<Vec<u8>>,
    from: Receiver<Answer>,
    /// It isn't used any more after the first mistake.
    done: bool,
    /// Its thread stopped for good.
    stopped: Arc<AtomicBool>,
}

impl Decoder {
    pub fn new() -> Res<Self> {
        guard();
        let (to, frames) = sync_channel::<Vec<u8>>(1);
        let (answer, from) = channel();
        let stopped = Arc::<AtomicBool>::default();
        let stop = stopped.clone();
        let run = move || {
            ANSWER.set(Some((answer.clone(), stop)));
            let mut it = match Inside::new() {
                Ok(i) => i,
                Err(e) => return drop(answer.send(Err(e))),
            };
            // It says that it is ready.
            let _ = answer.send(Ok(None));
            for b in frames {
                if answer.send(it.decode(&b)).is_err() {
                    return;
                }
            }
        };
        std::thread::Builder::new().name("av1".into()).spawn(run).map_err(say("av1"))?;
        let me = Self { to, from, done: false, stopped };
        me.answer()?;
        Ok(me)
    }

    fn answer(&self) -> Answer {
        self.from.recv().unwrap_or_else(|_| Err("the AV1 decoder is gone".into()))
    }
}

impl Decode for Decoder {
    fn decode(&mut self, b: &[u8], to: &mut Picture) -> Res<bool> {
        if self.done || self.to.send(b.to_vec()).is_err() {
            return Err("the AV1 decoder is gone".into());
        }
        let answer = self.answer();
        self.done = answer.is_err();
        Ok(answer?.map(|p| *to = p).is_some())
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Relaxed)
    }
}

/// The decoder itself, for one thread.
struct Inside {
    it: Option<Dav1dContext>,
}

impl Inside {
    fn new() -> Res<Self> {
        let mut s = MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: it fills in all of the settings.
        let mut s = unsafe {
            dav1d::dav1d_default_settings(NonNull::from(&mut s).cast());
            s.assume_init()
        };
        // It is fast enough for this, and has no threads of its own that could panic.
        s.n_threads = 1;
        // Each picture comes out as soon as it went in.
        s.max_frame_delay = 1;
        s.all_layers = 0;
        // Nobody gets this much memory by claiming that a picture is huge.
        s.frame_size_limit = (MOST.0 * MOST.1) as u32;
        // It would write to the terminal about every frame that makes no sense.
        // SAFETY: both of its pointers may be null, which means that there is no logger.
        unsafe { ptr::write_bytes(&raw mut s.logger, 0, 1) };
        let mut it = None;
        // SAFETY: both live through the call.
        let r = unsafe { dav1d::dav1d_open(Some(NonNull::from(&mut it)), Some(NonNull::from(&mut s))) };
        if r.0 == 0 { Ok(Self { it }) } else { Err(format!("the AV1 decoder couldn't start ({})", r.0)) }
    }

    /// The next picture that is done.
    fn next(&mut self) -> Answer {
        let mut p = Dav1dPicture::default();
        // SAFETY: the decoder is open, and the picture is ours to be written.
        let r = unsafe { dav1d::dav1d_get_picture(self.it, Some(NonNull::from(&mut p))) };
        if r.0 != 0 {
            drop_empty(&mut p);
        }
        if r.0 == -libc::EAGAIN {
            return Ok(None);
        }
        if r.0 != 0 {
            return Err(format!("AV1 that makes no sense ({})", r.0));
        }
        let got = if p.p.bpc == 8 && p.p.layout == DAV1D_PIXEL_LAYOUT_I420 {
            let planes = p.data.map(|d| d.map_or(ptr::null(), |d| d.as_ptr().cast::<u8>().cast_const()));
            let half = p.stride[1];
            // SAFETY: the picture has these planes until it is let go of below.
            unsafe { copy((p.p.w, p.p.h), planes, [p.stride[0], half, half]) }
        } else {
            Err("a kind of AV1 that nobody sends".into())
        };
        // SAFETY: nothing points into it any more.
        unsafe { dav1d::dav1d_picture_unref(Some(NonNull::from(&mut p))) };
        drop_empty(&mut p);
        got.map(Some)
    }

    fn decode(&mut self, b: &[u8]) -> Answer {
        if b.is_empty() {
            return Err("an empty frame".into());
        }
        let mut d = Dav1dData::default();
        // SAFETY: the memory it makes is as long as the frame, and the decoder is open.
        let r = unsafe {
            let at = dav1d::dav1d_data_create(Some(NonNull::from(&mut d)), b.len());
            if at.is_null() {
                return Err("no memory for a frame".into());
            }
            ptr::copy_nonoverlapping(b.as_ptr(), at, b.len());
            let r = dav1d::dav1d_send_data(self.it, Some(NonNull::from(&mut d)));
            // What it didn't take is still ours.
            dav1d::dav1d_data_unref(Some(NonNull::from(&mut d)));
            r
        };
        if r.0 != 0 {
            return Err(format!("AV1 that makes no sense ({})", r.0));
        }
        let mut last = None;
        while let Some(p) = self.next()? {
            last = Some(p);
        }
        Ok(last)
    }
}

/// Lets go of what rav1d makes for a picture with nothing in it. Letting go of the picture would only make another one, so
/// 48 bytes would stay behind each time.
fn drop_empty(p: &mut Dav1dPicture) {
    if let Some(r) = p.itut_t35_ref.take() {
        // SAFETY: it was made for this picture alone, which doesn't name it any more.
        drop(unsafe { r.into_arc() });
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        // SAFETY: it was opened here and isn't used after this.
        unsafe { dav1d::dav1d_close(Some(NonNull::from(&mut self.it))) };
    }
}

/// Whether a frame begins by saying how the stream is to be read.
#[cfg_attr(not(all(feature = "capture", windows)), allow(dead_code))]
pub fn has_header(mut b: &[u8]) -> bool {
    const HEADER: u8 = 1;
    const DELIMITER: u8 = 2;
    while let Some(&first) = b.first() {
        match first >> 3 & 15 {
            HEADER => return true,
            DELIMITER => {}
            _ => return false,
        }
        // Only the empty mark between two moments may come before it.
        let (extended, sized) = (first & 4 != 0, first & 2 != 0);
        let at = 1 + usize::from(extended);
        if !sized || b.get(at) != Some(&0) {
            return false;
        }
        b = &b[at + 1..];
    }
    false
}

/// The start of a stream as it goes before a frame. Some encoders give it in the form that is meant for MP4 files, which
/// has four bytes in front.
#[cfg_attr(not(all(feature = "capture", windows)), allow(dead_code))]
pub fn header(b: &[u8]) -> &[u8] {
    if b.first() == Some(&0x81) { b.get(4..).unwrap_or_default() } else { b }
}

/// A ball that moves, twelve pictures of 320 by 180. The first and the seventh need none of the others. It was drawn by a
/// program and encoded with rav1e.
#[cfg(test)]
pub fn ball() -> Vec<&'static [u8]> {
    let mut b: &[u8] = include_bytes!("ball.av1");
    let mut out = vec![];
    while let Some((len, rest)) = b.split_first_chunk() {
        let (one, rest) = rest.split_at(u32::from_le_bytes(*len) as usize);
        out.push(one);
        b = rest;
    }
    out
}

/// A frame that makes rav1d stop: the ball with some bits turned over, in the way that `junk` does it.
#[cfg(test)]
pub fn breaks() -> Vec<u8> {
    let first = ball()[0];
    let mut x = 1u32;
    for n in 0..100_000 {
        let mut b = first.to_vec();
        for _ in 0..1 + n % 6 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = x as usize / 7 % b.len();
            b[at] ^= 1 << (x >> 29);
        }
        let mut d = Decoder::new().unwrap();
        let _ = d.decode(&b, &mut Picture::default());
        if d.is_stopped() {
            STOPS.fetch_sub(1, Relaxed);
            return b;
        }
    }
    panic!("nothing makes it stop any more")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ball_comes_out() {
        let (mut d, mut last) = (Decoder::new().unwrap(), Picture::default());
        let all = ball();
        assert_eq!(all.len(), 12);
        for (i, b) in all.iter().enumerate() {
            let mut p = Picture::default();
            assert!(d.decode(b, &mut p).unwrap(), "number {i} came at once");
            assert_eq!((p.width, p.height, p.strides), (320, 180, [320, 160, 160]));
            assert_ne!(p.planes, last.planes, "it moves");
            last = p;
        }
        // Someone who comes later starts at the seventh.
        let (mut late, mut p) = (Decoder::new().unwrap(), Picture::default());
        assert!(late.decode(all[6], &mut p).unwrap() && p.width == 320);
    }

    /// The tests can't end once a thread stopped in the middle of a panic, so this one runs in a process of its own.
    #[test]
    #[ignore = "another test runs it"]
    fn junk() {
        let all = ball();
        let (mut x, mut stops, mut errors) = (1u32, 0, 0);
        for n in 0..200 {
            let mut d = Decoder::new().unwrap();
            for b in &all[..3] {
                let mut b = b.to_vec();
                for _ in 0..n % 7 {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let at = x as usize / 7 % b.len();
                    b[at] ^= 1 << (x >> 29);
                }
                b.truncate(b.len() - n % 5 * b.len() / 8);
                errors += u32::from(d.decode(&b, &mut Picture::default()).is_err());
                if STOPS.swap(0, Relaxed) > 0 {
                    stops += 1;
                    assert!(d.is_stopped());
                    assert!(d.decode(all[0], &mut Picture::default()).is_err(), "it stays stopped");
                    break;
                }
            }
        }
        // Other threads still panic as they should.
        assert!(std::thread::spawn(|| panic!("this one is meant to be here")).join().is_err());
        println!("{errors} errors and {stops} stops");
        std::process::exit(if errors > 20 { 77 } else { 1 });
    }

    #[test]
    fn junk_does_no_harm() {
        let me = std::env::current_exe().unwrap();
        let out = std::process::Command::new(me)
            .args(["--exact", "av1::tests::junk", "--ignored", "--nocapture"])
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].map(|b| String::from_utf8_lossy(&b).into_owned()).concat();
        assert_eq!(out.status.code(), Some(77), "{text}");
        println!("{text}");
    }

    #[test]
    fn it_knows_a_header() {
        let all = ball();
        assert!(Decoder::new().unwrap().decode(&[], &mut Picture::default()).is_err());
        assert!(has_header(all[0]) && has_header(all[6]) && !has_header(all[1]) && !has_header(&[]));
        // With the mark between two moments in front, and as it is for MP4 files.
        assert!(has_header(&[&[0x12, 0], all[0]].concat()));
        assert_eq!(header(&[&[0x81, 0, 0, 0], all[0]].concat()), all[0]);
        assert_eq!(header(all[0]), all[0]);
    }
}
