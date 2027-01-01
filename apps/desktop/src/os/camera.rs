// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The camera, which only ever scans QR codes. Nothing it sees is kept.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
};
use warble_ui::el::{Frame, Video};
use warble_ui::window::Waker;

use super::{News, NoCamera, tell};
use crate::live::Wake;

/// The newest picture.
#[derive(Default)]
struct Seen {
    serial: AtomicU64,
    frame: Mutex<Option<Frame>>,
}

impl Video for Seen {
    fn serial(&self) -> u64 {
        self.serial.load(Ordering::Relaxed)
    }
    fn frame(&self) -> Option<Frame> {
        self.frame.lock().ok()?.clone()
    }
}

/// The camera is on for as long as this exists.
pub struct Camera {
    stop: Arc<AtomicBool>,
    seen: Arc<Seen>,
}

impl Camera {
    /// Turns the camera on. If that doesn't work, it says so later, because the system may have to ask first.
    pub fn start(wake: Waker<Wake>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Seen::default());
        let (end, to) = (stop.clone(), seen.clone());
        let _ = std::thread::Builder::new().name("camera".into()).spawn(move || {
            if let Err(e) = run(&end, &to, &wake) {
                log::info!("no camera: {e}");
                let missing = e.downcast_ref::<NotThere>().is_some();
                tell(&wake, News::NoCamera(if missing { NoCamera::Missing } else { NoCamera::Blocked }));
            }
        });
        Self { stop, seen }
    }

    pub fn video(&self) -> Arc<dyn Video> {
        self.seen.clone()
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type Error = Box<dyn std::error::Error + Send + Sync>;

/// This computer has no camera.
#[derive(Debug)]
struct NotThere;

impl std::fmt::Display for NotThere {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("there is none")
    }
}

impl std::error::Error for NotThere {}

/// macOS asks for leave the first time.
fn may() -> bool {
    if !cfg!(target_os = "macos") || nokhwa::nokhwa_check() {
        return true;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    nokhwa::nokhwa_initialize(move |yes| {
        let _ = tx.send(yes);
    });
    rx.recv_timeout(Duration::from_secs(60)).unwrap_or(false)
}

fn run(end: &AtomicBool, seen: &Seen, wake: &Waker<Wake>) -> Result<(), Error> {
    if !may() {
        return Err("it isn't allowed".into());
    }
    #[cfg(windows)]
    if !warble_screen::has_media_foundation() {
        return Err("this Windows has no Media Foundation".into());
    }
    if nokhwa::query(ApiBackend::Auto).is_ok_and(|l| l.is_empty()) {
        return Err(NotThere.into());
    }
    let near = CameraFormat::new(Resolution::new(1280, 720), FrameFormat::MJPEG, 30);
    let formats = &[FrameFormat::YUYV, FrameFormat::NV12, FrameFormat::MJPEG, FrameFormat::GRAY];
    let want = RequestedFormat::with_formats(RequestedFormatType::Closest(near), formats);
    let mut camera = nokhwa::Camera::new(CameraIndex::Index(0), want)?;
    camera.open_stream()?;
    let mut looked = Instant::now();
    let mut said = None;
    while !end.load(Ordering::Relaxed) {
        let b = camera.frame()?;
        let r = b.resolution();
        let Some(f) = planes(b.source_frame_format(), r.width() as usize, r.height() as usize, b.buffer()) else {
            return Err("the camera's pictures are broken".into());
        };
        if looked.elapsed() > Duration::from_millis(150) {
            looked = Instant::now();
            if let Some(text) = read(&f)
                && said.as_ref() != Some(&text)
            {
                said = Some(text.clone());
                tell(wake, News::Scanned(text));
            }
        }
        if let Ok(mut now) = seen.frame.lock() {
            *now = Some(f);
        }
        seen.serial.fetch_add(1, Ordering::Relaxed);
        wake.paint();
    }
    camera.stop_stream()?;
    Ok(())
}

/// What a QR code in the picture says.
fn read(f: &Frame) -> Option<String> {
    let (w, h) = (f.width as usize, f.height as usize);
    let light = &f.planes[0];
    let mut i = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| light[y * w + x]);
    i.detect_grids().into_iter().find_map(|g| Some(g.decode().ok()?.1))
}

/// Turns a picture of the camera into brightness and two planes of colour.
fn planes(kind: FrameFormat, w: usize, h: usize, b: &[u8]) -> Option<Frame> {
    // An odd line or column more or less doesn't matter here.
    let (cw, ch) = (w / 2, h / 2);
    let (ew, eh) = (cw * 2, ch * 2);
    if ew == 0 || eh == 0 {
        return None;
    }
    let (mut y, mut u, mut v) = (vec![0; ew * eh], vec![128; cw * ch], vec![128; cw * ch]);
    match kind {
        FrameFormat::YUYV => {
            let b = b.get(..w * h * 2)?;
            for row in 0..eh {
                let line = &b[row * w * 2..][..w * 2];
                for x in 0..ew {
                    y[row * ew + x] = line[x * 2];
                }
                if row % 2 == 0 {
                    for x in 0..cw {
                        u[row / 2 * cw + x] = line[x * 4 + 1];
                        v[row / 2 * cw + x] = line[x * 4 + 3];
                    }
                }
            }
        }
        FrameFormat::NV12 => {
            let b = b.get(..w * h + w * (h / 2))?;
            for row in 0..eh {
                y[row * ew..][..ew].copy_from_slice(&b[row * w..][..ew]);
            }
            for row in 0..ch {
                let line = &b[w * h + row * w..][..cw * 2];
                for x in 0..cw {
                    u[row * cw + x] = line[x * 2];
                    v[row * cw + x] = line[x * 2 + 1];
                }
            }
        }
        FrameFormat::GRAY => {
            let b = b.get(..w * h)?;
            for row in 0..eh {
                y[row * ew..][..ew].copy_from_slice(&b[row * w..][..ew]);
            }
        }
        FrameFormat::MJPEG => {
            let i = image::load_from_memory_with_format(b, image::ImageFormat::Jpeg).ok()?.to_rgb8();
            if (i.width() as usize, i.height() as usize) != (w, h) {
                return None;
            }
            for (row, line) in i.rows().take(eh).enumerate() {
                for (x, p) in line.take(ew).enumerate() {
                    let [r, g, b] = p.0.map(i32::from);
                    y[row * ew + x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                    if row % 2 == 0 && x % 2 == 0 {
                        let at = row / 2 * cw + x / 2;
                        u[at] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                        v[at] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                    }
                }
            }
        }
        _ => return None,
    }
    Some(Frame {
        width: ew as u32,
        height: eh as u32,
        planes: Arc::new([y, u, v]),
        strides: [ew as u32, cw as u32, cw as u32],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code the way a camera sees it: a grey picture with the code in the middle.
    #[test]
    fn reads_our_own_codes() {
        let text = "abandon ability able about above absent absorb abstract absurd abuse access accident";
        let cells = crate::codes::qr(text);
        let (n, px) = (cells.len(), 5);
        let (w, h) = (641, 480);
        let (left, top) = ((w - n * px) / 2, (h - n * px) / 2);
        let mut b = vec![200u8; w * h * 2];
        for (r, row) in cells.iter().enumerate() {
            for (c, on) in row.iter().enumerate().filter(|c| *c.1) {
                assert!(*on);
                for y in 0..px {
                    for x in 0..px {
                        b[((top + r * px + y) * w + left + c * px + x) * 2] = 20;
                    }
                }
            }
        }
        let f = planes(FrameFormat::YUYV, w, h, &b).unwrap();
        assert_eq!((f.width, f.height), (640, 480));
        assert_eq!(read(&f).as_deref(), Some(text));
        assert!(planes(FrameFormat::NV12, 640, 480, &b[..100]).is_none());
    }
}
