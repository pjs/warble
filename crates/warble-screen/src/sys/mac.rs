// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! macOS: ScreenCaptureKit for the picture and the sound.

use std::ptr::null_mut;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList};
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{
    CGDisplayCopyDisplayMode, CGDisplayMode, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamOutput, SCStreamOutputType, SCWindow,
};

use crate::find::{Found, Kind, STILL, What, fills_screens, is_game_path};
use crate::picture::{Slot, fit};
use crate::share::Hear;
use crate::{Res, Shot, say};

pub use super::toolbox::encoder;

/// `BGRA`, four bytes a pixel.
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

pub fn system_picks() -> bool {
    false
}

pub fn shares_sound() -> bool {
    true
}

pub fn allowed() -> bool {
    CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess()
}

/// Asks the system what there is, and hands the answer to `f` in one of the system's threads.
fn content<T: Send + 'static>(f: impl Fn(&SCShareableContent) -> T + 'static) -> Res<T> {
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
        // SAFETY: the system hands over one of the two, and it lives through this call.
        let r = match unsafe { (c.as_ref(), e.as_ref()) } {
            (Some(c), _) => Ok(f(c)),
            (None, e) => Err(e.map_or("no answer".to_string(), |e| e.localizedDescription().to_string())),
        };
        let _ = tx.send(r);
    });
    // SAFETY: the system keeps the block for as long as it needs it.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &block,
        );
    }
    rx.recv_timeout(Duration::from_secs(10)).map_err(say("the screen"))?
}

/// How many pixels a point has on a display.
fn scale_of(d: &SCDisplay) -> f64 {
    // SAFETY: plain questions about a display.
    unsafe {
        let mode = CGDisplayCopyDisplayMode(d.displayID());
        let pixels = CGDisplayMode::pixel_width(mode.as_deref());
        let points = CGDisplayMode::width(mode.as_deref());
        if points == 0 { 1.0 } else { pixels as f64 / points as f64 }
    }
}

fn holds(d: CGRect, w: CGRect) -> bool {
    let (x, y) = (w.origin.x + w.size.width / 2.0, w.origin.y + w.size.height / 2.0);
    (d.origin.x..d.origin.x + d.size.width).contains(&x) && (d.origin.y..d.origin.y + d.size.height).contains(&y)
}

/// The size of a window in pixels, on the display that shows most of it.
fn pixels(c: &SCShareableContent, w: &SCWindow) -> (u32, u32) {
    // SAFETY: plain questions about a window.
    unsafe {
        let f = w.frame();
        let by = c.displays().iter().find(|d| holds(d.frame(), f)).map_or(1.0, |d| scale_of(&d));
        ((f.size.width * by) as u32, (f.size.height * by) as u32)
    }
}

fn is_game(id: &str, path: Option<&str>) -> bool {
    let bundle = path.and_then(|p| NSBundle::bundleWithPath(&NSString::from_str(p)));
    let says = bundle.and_then(|b| b.objectForInfoDictionaryKey(&NSString::from_str("LSApplicationCategoryType")));
    let says = says.and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
    says.is_some_and(|s| s.contains("games")) || path.is_some_and(is_game_path) || id.contains("steam_app")
}

fn path_of(id: &str) -> Option<String> {
    // SAFETY: a plain question, which may be asked from any thread.
    unsafe {
        let all: Retained<NSObject> = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        let id = NSString::from_str(id);
        let url: Option<Retained<NSURL>> = msg_send![&all, URLForApplicationWithBundleIdentifier: &*id];
        Some(url?.path()?.to_string())
    }
}

pub fn list() -> Res<Vec<Found>> {
    let own = std::process::id() as i32;
    let mut all = content(move |c| {
        let mut all = vec![];
        // SAFETY: plain questions about what the system has just found.
        unsafe {
            for w in c.windows().iter() {
                let (Some(app), Some(title)) = (w.owningApplication(), w.title()) else { continue };
                let (name, title) = (app.applicationName().to_string(), title.to_string());
                let size = pixels(c, &w);
                if app.processID() == own
                    || w.windowLayer() != 0
                    || title.trim().is_empty()
                    || size.0 < 128
                    || size.1 < 128
                {
                    continue;
                }
                let id = app.bundleIdentifier().to_string();
                let full = c.displays().iter().any(|d| d.frame() == w.frame());
                let game = is_game(&id, path_of(&id).as_deref()) || full && !fills_screens(&name);
                all.push(Found {
                    id: format!("w:{}", w.windowID()),
                    kind: if game { Kind::Game } else { Kind::Window },
                    title,
                    app: name,
                    size,
                    still: None,
                });
            }
            for d in c.displays().iter() {
                let by = scale_of(&d);
                all.push(Found {
                    id: format!("s:{}", d.displayID()),
                    kind: Kind::Screen,
                    title: String::new(),
                    app: String::new(),
                    size: ((d.width() as f64 * by) as u32, (d.height() as f64 * by) as u32),
                    still: None,
                });
            }
        }
        all
    })?;
    for f in all.iter_mut().take(40) {
        f.still = still(&f.id, f.size);
    }
    Ok(all)
}

fn still(id: &str, size: (u32, u32)) -> Option<Shot> {
    let (tx, rx) = mpsc::channel();
    let id = id.to_string();
    let to = fit(size, STILL);
    let ask = content(move |c| {
        let Some((filter, _)) = filter(c, &id) else { return };
        let tx = tx.clone();
        let done = RcBlock::new(move |b: *mut CMSampleBuffer, _: *mut NSError| {
            let mut s = Shot::default();
            // SAFETY: the sample lives through this call.
            let ok = unsafe { b.as_ref() }.is_some_and(|b| read(b, &mut s));
            let _ = tx.send(ok.then_some(s));
        });
        // SAFETY: the system keeps what it needs.
        unsafe {
            SCScreenshotManager::captureSampleBufferWithFilter_configuration_completionHandler(
                &filter,
                &settings(to, false, false),
                Some(&done),
            );
        }
    });
    ask.ok()?;
    rx.recv_timeout(Duration::from_millis(500)).ok()??.small(STILL.0, STILL.1)
}

/// What to capture, and how large it is in pixels.
fn filter(c: &SCShareableContent, id: &str) -> Option<(Retained<SCContentFilter>, (u32, u32))> {
    let (kind, n) = id.split_once(':')?;
    let n: u32 = n.parse().ok()?;
    // SAFETY: the windows and displays come from the system just now.
    unsafe {
        if kind == "w" {
            let w = c.windows().iter().find(|w| w.windowID() == n)?;
            let f = SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &w);
            Some((f, pixels(c, &w)))
        } else {
            let d = c.displays().iter().find(|d| d.displayID() == n)?;
            let by = scale_of(&d);
            let f = SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &d, &NSArray::new());
            Some((f, ((d.width() as f64 * by) as u32, (d.height() as f64 * by) as u32)))
        }
    }
}

fn settings(size: (u32, u32), sound: bool, cursor: bool) -> Retained<SCStreamConfiguration> {
    // SAFETY: plain settings on an object that nobody uses yet.
    unsafe {
        let s = SCStreamConfiguration::new();
        s.setWidth(size.0 as usize);
        s.setHeight(size.1 as usize);
        s.setPixelFormat(BGRA);
        s.setMinimumFrameInterval(CMTime { value: 1, timescale: 120, flags: CMTimeFlags::Valid, epoch: 0 });
        s.setShowsCursor(cursor);
        s.setQueueDepth(4);
        if sound {
            s.setCapturesAudio(true);
            s.setSampleRate(48000);
            s.setChannelCount(2);
            s.setExcludesCurrentProcessAudio(true);
        }
        s
    }
}

/// Copies the picture out of a sample.
fn read(b: &CMSampleBuffer, s: &mut Shot) -> bool {
    // SAFETY: the memory is read only while it is locked, and is as large as the system says.
    unsafe {
        // A sample without a picture says that nothing changed.
        let Some(p) = b.image_buffer() else { return false };
        if CVPixelBufferLockBaseAddress(&p, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return false;
        }
        let (w, h) = (CVPixelBufferGetWidth(&p), CVPixelBufferGetHeight(&p));
        let (stride, at) = (CVPixelBufferGetBytesPerRow(&p), CVPixelBufferGetBaseAddress(&p));
        let ok = !at.is_null() && w > 0 && h > 0;
        if ok {
            (s.width, s.height, s.stride, s.red_first) = (w as u32, h as u32, stride as u32, false);
            s.data.clear();
            s.data.extend_from_slice(std::slice::from_raw_parts(at.cast::<u8>(), stride * h));
        }
        CVPixelBufferUnlockBaseAddress(&p, CVPixelBufferLockFlags::ReadOnly);
        ok
    }
}

struct Take {
    slot: Arc<Slot>,
    hear: Mutex<Hear>,
}

define_class!(
    // SAFETY: the class has no rules of its own for those that build on it, and nothing here needs a destructor.
    #[unsafe(super(NSObject))]
    #[name = "WarbleTake"]
    #[ivars = Take]
    struct Taker;

    unsafe impl NSObjectProtocol for Taker {}

    unsafe impl SCStreamOutput for Taker {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn take(&self, _: &SCStream, b: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                // SAFETY: a plain question.
                if unsafe { b.image_buffer() }.is_some() {
                    self.ivars().slot.put(|s| {
                        read(b, s);
                    });
                }
            } else if kind == SCStreamOutputType::Audio {
                sound(b, &mut self.ivars().hear.lock().unwrap_or_else(PoisonError::into_inner));
            }
        }
    }

    unsafe impl SCStreamDelegate for Taker {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _: &SCStream, e: &NSError) {
            self.ivars().slot.end(e.localizedDescription().to_string());
        }
    }
);

/// Reads the sound, which has a buffer for each side.
fn sound(b: &CMSampleBuffer, hear: &mut Hear) {
    #[repr(C)]
    struct Two {
        list: AudioBufferList,
        more: AudioBuffer,
    }
    // SAFETY: the list has room for two buffers, and the block that holds the sound lives until the end.
    unsafe {
        let mut two: Two = std::mem::zeroed();
        let mut block = null_mut();
        let r = b.audio_buffer_list_with_retained_block_buffer(
            null_mut(),
            (&raw mut two).cast(),
            size_of::<Two>(),
            None,
            None,
            0,
            &mut block,
        );
        let Some(block) = std::ptr::NonNull::new(block) else { return };
        let _block = CFRetained::from_raw(block);
        if r != 0 {
            return;
        }
        let side = |b: &AudioBuffer| {
            let n = b.mDataByteSize as usize / 4;
            if b.mData.is_null() { &[][..] } else { std::slice::from_raw_parts(b.mData.cast::<f32>(), n) }
        };
        let left = side(&two.list.mBuffers[0]);
        if two.list.mNumberBuffers < 2 {
            if two.list.mBuffers[0].mNumberChannels == 2 {
                hear.push(left);
            } else {
                hear.push(&left.iter().flat_map(|s| [*s, *s]).collect::<Vec<_>>());
            }
            return;
        }
        let both: Vec<f32> = left.iter().zip(side(&two.more)).flat_map(|(l, r)| [*l, *r]).collect();
        hear.push(&both);
    }
}

/// A stream may be stopped and changed from any thread.
struct Stream(Retained<SCStream>);
// SAFETY: as above.
unsafe impl Send for Stream {}
// SAFETY: as above.
unsafe impl Sync for Stream {}

struct Running {
    stream: Arc<Stream>,
    /// To the thread that follows the size of the window: whether the pointer is to be in the picture. Nothing ends it.
    tell: Sender<Option<bool>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.tell.send(None);
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |_: *mut NSError| {
            let _ = tx.send(());
        });
        // SAFETY: the system keeps the block for as long as it needs it.
        unsafe { self.stream.0.stopCaptureWithCompletionHandler(Some(&done)) };
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }
}

pub fn start(w: &What, slot: Arc<Slot>, hear: Hear) -> Res<Box<dyn Send>> {
    let (what, mut cursor) = (w.id.to_string(), w.cursor);
    let hear = Mutex::new(Some(hear));
    let name = what.clone();
    let to = slot.clone();
    let made = content(move |c| {
        let (filter, size) = filter(c, &name).ok_or("it's gone")?;
        let hear = hear.lock().unwrap_or_else(PoisonError::into_inner).take().ok_or("asked twice")?;
        let t = Taker::alloc().set_ivars(Take { slot: slot.clone(), hear: Mutex::new(hear) });
        // SAFETY: the initialiser of `NSObject` takes nothing.
        let t: Retained<Taker> = unsafe { msg_send![super(t), init] };
        let queue: DispatchRetained<DispatchQueue> = DispatchQueue::new("io.github.pjs.warble.share", None);
        // SAFETY: the stream keeps the queue. It doesn't keep the taker, which `Running` does through the block below.
        let stream = unsafe {
            let own = ProtocolObject::from_ref(&*t);
            let s = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &settings(size, true, cursor),
                Some(ProtocolObject::from_ref(&*t)),
            );
            for kind in [SCStreamOutputType::Screen, SCStreamOutputType::Audio] {
                s.addStreamOutput_type_sampleHandlerQueue_error(own, kind, Some(&queue))
                    .map_err(|e| e.localizedDescription().to_string())?;
            }
            s
        };
        // The delegate isn't held by the stream, so it is held for good. It is small, and there are few of them.
        std::mem::forget(t);
        Ok::<_, String>((Stream(stream), size))
    })?;
    let (stream, size) = made?;
    let stream = Arc::new(stream);
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |e: *mut NSError| {
        // SAFETY: the error lives through this call.
        let _ = tx.send(unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string()));
    });
    // SAFETY: the system keeps the block for as long as it needs it.
    unsafe { stream.0.startCaptureWithCompletionHandler(Some(&done)) };
    if let Some(e) = rx.recv_timeout(Duration::from_secs(5)).map_err(say("the screen"))? {
        return Err(e);
    }
    let (tell, told) = mpsc::channel();
    let set = tell.clone();
    let set = move |yes| {
        let _ = set.send(Some(yes));
    };
    to.has_pointer(cursor, Some(Box::new(set)));
    let follow = stream.clone();
    std::thread::Builder::new()
        .name("size".into())
        .spawn(move || {
            let mut now = size;
            loop {
                match told.recv_timeout(Duration::from_secs(1)) {
                    Ok(Some(yes)) => cursor = yes,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let what = what.clone();
                        match content(move |c| filter(c, &what).map(|f| f.1)) {
                            Ok(Some(size)) if size != now && size.0 >= 16 && size.1 >= 16 => now = size,
                            _ => continue,
                        }
                    }
                    _ => break,
                }
                // SAFETY: a stream takes new settings at any time.
                unsafe { follow.0.updateConfiguration_completionHandler(&settings(now, true, cursor), None) };
            }
        })
        .map_err(say("size"))?;
    Ok(Box::new(Running { stream, tell }))
}
