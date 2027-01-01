// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures on their way from the screen to the encoder: four bytes a pixel, then brightness and colour apart.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use fast_image_resize as fir;
use yuv::{BufferStoreMut, YuvConversionMode, YuvPlanarImageMut, YuvRange, YuvStandardMatrix};

use crate::{Res, say};

/// Brightness, then two planes of colour at half the size. The colours follow BT.709 in the narrow range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub planes: [Vec<u8>; 3],
    pub strides: [u32; 3],
}

impl Picture {
    /// Black, with room for this many pixels. Both sides are made even.
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = ((width & !1).max(2), (height & !1).max(2));
        let (all, half) = ((width * height) as usize, (width * height / 4) as usize);
        Self {
            width,
            height,
            planes: [vec![16; all], vec![128; half], vec![128; half]],
            strides: [width, width / 2, width / 2],
        }
    }

    fn fit(&mut self, width: u32, height: u32) {
        let (width, height) = ((width & !1).max(2), (height & !1).max(2));
        if (self.width, self.height) != (width, height) {
            *self = Self::new(width, height);
        }
    }

    /// Leaves out what is right of and below this size. Some graphics cards make AV1 a little larger than it should be.
    /// Says `false` if the picture is smaller than that.
    pub fn cut(&mut self, width: u32, height: u32) -> bool {
        let (width, height) = (width & !1, height & !1);
        if width < 2 || height < 2 || width > self.width || height > self.height {
            return false;
        }
        if (width, height) == (self.width, self.height) {
            return true;
        }
        for (i, p) in self.planes.iter_mut().enumerate() {
            let half = |n: u32| if i == 0 { n as usize } else { n as usize / 2 };
            let (stride, w) = (self.strides[i] as usize, half(width));
            for y in 1..half(height) {
                p.copy_within(y * stride..y * stride + w, y * w);
            }
            p.truncate(w * half(height));
            self.strides[i] = w as u32;
        }
        (self.width, self.height) = (width, height);
        true
    }

    /// Reads a picture of the screen.
    pub fn read(&mut self, s: &Shot) -> Res<()> {
        self.fit(s.width, s.height);
        let [y, u, v] = &mut self.planes;
        let mut to = YuvPlanarImageMut {
            y_plane: BufferStoreMut::Borrowed(y),
            y_stride: self.strides[0],
            u_plane: BufferStoreMut::Borrowed(u),
            u_stride: self.strides[1],
            v_plane: BufferStoreMut::Borrowed(v),
            v_stride: self.strides[2],
            width: self.width,
            height: self.height,
        };
        let f = if s.red_first { yuv::rgba_to_yuv420 } else { yuv::bgra_to_yuv420 };
        let (range, matrix) = (YuvRange::Limited, YuvStandardMatrix::Bt709);
        f(&mut to, &s.data, s.stride, range, matrix, YuvConversionMode::Balanced).map_err(say("colours"))
    }

    /// The picture with four bytes a pixel, red first.
    pub fn rgba(&self) -> Res<Vec<u8>> {
        let from = yuv::YuvPlanarImage {
            y_plane: &self.planes[0],
            y_stride: self.strides[0],
            u_plane: &self.planes[1],
            u_stride: self.strides[1],
            v_plane: &self.planes[2],
            v_stride: self.strides[2],
            width: self.width,
            height: self.height,
        };
        let mut to = vec![0; (self.width * self.height * 4) as usize];
        let (range, matrix) = (YuvRange::Limited, YuvStandardMatrix::Bt709);
        yuv::yuv420_to_rgba(&from, &mut to, self.width * 4, range, matrix).map_err(say("colours"))?;
        Ok(to)
    }

    /// The same picture at another size.
    pub fn scale_to(&self, to: &mut Self, width: u32, height: u32, by: &mut fir::Resizer) -> Res<()> {
        to.fit(width, height);
        let how = fir::ResizeOptions::new().resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear));
        for i in 0..3 {
            let half = |n: u32| if i == 0 { n } else { n / 2 };
            let (w, h) = (half(self.width), half(self.height));
            let from = fir::images::ImageRef::new(w, h, &self.planes[i], fir::PixelType::U8).map_err(say("size"))?;
            let (w, h) = (half(to.width), half(to.height));
            let mut into =
                fir::images::Image::from_slice_u8(w, h, &mut to.planes[i], fir::PixelType::U8).map_err(say("size"))?;
            by.resize(&from, &mut into, &how).map_err(say("size"))?;
        }
        Ok(())
    }
}

/// What the screen shows at one moment, with four bytes for each pixel.
#[derive(Clone, Debug, Default)]
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Red comes first and not blue.
    pub red_first: bool,
    pub data: Vec<u8>,
}

impl Shot {
    /// A small still of it for the list to pick from, as RGBA.
    pub fn small(&self, width: u32, height: u32) -> Option<Self> {
        if self.width == 0 || self.height == 0 || self.data.len() < (self.stride * self.height) as usize {
            return None;
        }
        let by = (f64::from(width) / f64::from(self.width)).min(f64::from(height) / f64::from(self.height)).min(1.0);
        let to = |n: u32| ((f64::from(n) * by).round() as u32).max(1);
        let line = self.width as usize * 4;
        let tight: Vec<u8> = self.data.chunks(self.stride as usize).flat_map(|r| r[..line].iter().copied()).collect();
        let from = fir::images::ImageRef::new(self.width, self.height, &tight, fir::PixelType::U8x4).ok()?;
        let mut into = fir::images::Image::new(to(self.width), to(self.height), fir::PixelType::U8x4);
        let how = fir::ResizeOptions::new()
            .use_alpha(false)
            .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::CatmullRom));
        fir::Resizer::new().resize(&from, &mut into, &how).ok()?;
        let (width, height) = (into.width(), into.height());
        let mut data = into.into_vec();
        for p in data.chunks_exact_mut(4) {
            if !self.red_first {
                p.swap(0, 2);
            }
            p[3] = 255;
        }
        Some(Self { width, height, stride: width * 4, red_first: true, data })
    }
}

/// Holds the newest picture of the screen until the encoder takes it. An older one is never worth the wait.
#[derive(Default)]
pub struct Slot {
    now: Mutex<Held>,
    new: Condvar,
    small: Mutex<Option<Small>>,
    /// It turned out to be a window, where the desktop lets someone pick and only then says what it is.
    window: AtomicBool,
    pointer: Mutex<Pointer>,
}

/// Whether the mouse pointer is in the pictures.
#[derive(Default)]
struct Pointer {
    shown: bool,
    /// Changes it while the capture runs, where the system allows that.
    set: Option<Box<dyn Fn(bool) + Send>>,
}

/// Says whether the window that is captured is minimized. The system gives no pictures of it then.
type Small = Box<dyn Fn() -> bool + Send>;

#[derive(Default)]
struct Held {
    shot: Option<Shot>,
    /// Goes back to the capture, so that it doesn't make a new buffer for every picture.
    spare: Option<Shot>,
    end: Option<String>,
    /// How many pictures came since when, for working out how many come in a second.
    count: (u32, Option<Instant>),
    /// For how many seconds in a row there were few.
    few: u32,
    is_fast: bool,
}

impl Held {
    /// Counts a picture that came in. A game that runs at 120 a second dips now and then, and still counts as fast.
    fn came(&mut self, now: Instant) {
        self.count.0 += 1;
        let t = now - *self.count.1.get_or_insert(now);
        if t < Duration::from_secs(1) {
            return;
        }
        let each = f64::from(self.count.0) / t.as_secs_f64();
        self.few = if each < 70.0 { self.few + 1 } else { 0 };
        self.is_fast = each > 95.0 || self.is_fast && self.few < 5 && t < Duration::from_secs(5);
        self.count = (0, Some(now));
    }
}

pub(crate) enum Took {
    Shot(Shot),
    Nothing,
    /// The window is gone, or the capture failed.
    End(String),
}

impl Slot {
    /// Puts a picture in. `fill` writes it into the buffer it gets.
    pub fn put(&self, fill: impl FnOnce(&mut Shot)) {
        let spare = {
            let mut h = self.now.lock().unwrap_or_else(PoisonError::into_inner);
            h.spare.take().or_else(|| h.shot.take())
        };
        let mut s = spare.unwrap_or_default();
        fill(&mut s);
        let mut h = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        h.shot = Some(s);
        h.came(Instant::now());
        drop(h);
        self.new.notify_all();
    }

    pub fn end(&self, why: impl Into<String>) {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).end.get_or_insert(why.into());
        self.new.notify_all();
    }

    /// On a Mac only a test does this, because ScreenCaptureKit goes on with a minimized window.
    #[cfg(any(all(feature = "capture", not(target_os = "macos")), test))]
    pub(crate) fn tell_small(&self, by: impl Fn() -> bool + Send + 'static) {
        *self.small.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(by));
    }

    #[cfg(all(target_os = "linux", feature = "capture"))]
    pub(crate) fn tell_window(&self) {
        self.window.store(true, Ordering::Relaxed);
    }

    /// The capture says how it began, and how that is changed.
    #[cfg(any(feature = "capture", test))]
    pub(crate) fn has_pointer(&self, shown: bool, set: Option<Box<dyn Fn(bool) + Send>>) {
        *self.pointer.lock().unwrap_or_else(PoisonError::into_inner) = Pointer { shown, set };
    }

    /// Puts the mouse pointer into the pictures or leaves it out from now on. Returns whether it is like that.
    pub(crate) fn show_pointer(&self, yes: bool) -> bool {
        let mut p = self.pointer.lock().unwrap_or_else(PoisonError::into_inner);
        if p.shown != yes
            && let Some(set) = &p.set
        {
            set(yes);
            p.shown = yes;
        }
        p.shown == yes
    }

    pub(crate) fn is_window(&self) -> bool {
        self.window.load(Ordering::Relaxed)
    }

    pub(crate) fn is_small(&self) -> bool {
        self.small.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|f| f())
    }

    /// Whether many more than 60 pictures come in a second.
    pub(crate) fn is_fast(&self) -> bool {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).is_fast
    }

    pub(crate) fn take(&self, wait: Duration) -> Took {
        let until = Instant::now() + wait;
        let mut h = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(s) = h.shot.take() {
                return Took::Shot(s);
            }
            if let Some(why) = &h.end {
                return Took::End(why.clone());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Took::Nothing;
            }
            h = self.new.wait_timeout(h, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    pub(crate) fn give_back(&self, s: Shot) {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).spare = Some(s);
    }
}

/// The size that fits, without ever making a picture larger.
pub fn fit(size: (u32, u32), into: (u32, u32)) -> (u32, u32) {
    // A tall window gets as much room as a wide one.
    let into = if size.1 > size.0 { (into.1, into.0) } else { into };
    let by = (f64::from(into.0) / f64::from(size.0)).min(f64::from(into.1) / f64::from(size.1)).min(1.0);
    let side = |n: u32| ((f64::from(n) * by).round() as u32 & !1).max(16);
    (side(size.0), side(size.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_comes_and_goes() {
        let slot = Slot::default();
        let (tx, told) = std::sync::mpsc::channel();
        slot.has_pointer(true, Some(Box::new(move |yes| tx.send(yes).unwrap())));
        // It is asked all the time, and passes on only what is new.
        assert!([true, false, false, true].iter().all(|yes| slot.show_pointer(*yes)));
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [false, true]);
        slot.has_pointer(true, None);
        assert!(!slot.show_pointer(false), "it can't be changed there");
        assert!(slot.show_pointer(true));
    }

    #[test]
    fn it_cuts_what_is_too_much() {
        let mut p = Picture::default();
        p.read(&crate::code::drawn(320, 192, 3)).unwrap();
        let whole = p.clone();
        assert!(p.cut(320, 192) && p.planes == whole.planes);
        assert!(p.cut(318, 180));
        assert_eq!((p.width, p.height, p.strides), (318, 180, [318, 159, 159]));
        assert_eq!(p.planes[0].len(), 318 * 180);
        assert_eq!(p.planes[2].len(), 159 * 90);
        for y in [0, 1, 179] {
            assert_eq!(p.planes[0][y * 318..(y + 1) * 318], whole.planes[0][y * 320..y * 320 + 318]);
        }
        assert_eq!(p.planes[1][89 * 159..], whole.planes[1][89 * 160..89 * 160 + 159]);
        assert!(!p.cut(320, 180) && !p.cut(0, 0));
    }

    #[test]
    fn it_fits() {
        assert_eq!(fit((2560, 1440), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((800, 601), (1920, 1080)), (800, 600));
        assert_eq!(fit((1080, 2400), (1280, 720)), (576, 1280));
        assert_eq!(fit((3440, 1440), (1920, 1080)), (1920, 804));
    }

    #[test]
    fn white_is_white_and_red_is_red() {
        let mut s = Shot { width: 64, height: 32, stride: 64 * 4, red_first: false, data: vec![255; 64 * 32 * 4] };
        let mut p = Picture::default();
        p.read(&s).unwrap();
        assert!(p.planes[0].iter().all(|y| (234..=235).contains(y)), "{}", p.planes[0][0]);
        assert!(p.planes[1].iter().chain(&p.planes[2]).all(|c| (127..=129).contains(c)));
        s.data = [0, 0, 255, 255].repeat(64 * 32);
        p.read(&s).unwrap();
        assert!((60..=66).contains(&p.planes[0][70]) && p.planes[2][40] > 235, "{:?}", p.planes[2][40]);
        let mut half = Picture::default();
        p.scale_to(&mut half, 32, 16, &mut fir::Resizer::new()).unwrap();
        assert_eq!((half.width, half.planes[0].len(), half.planes[2].len()), (32, 512, 128));
        assert_eq!(half.planes[2][5], p.planes[2][40]);
        let still = s.small(16, 16).unwrap();
        assert_eq!((still.width, still.height, &still.data[..4]), (16, 8, &[255, 0, 0, 255][..]));
    }

    #[test]
    fn it_knows_a_fast_game() {
        let (mut h, mut now) = (Held::default(), Instant::now());
        let mut run = |each: u32, secs: u32| {
            for _ in 0..each * secs {
                now += Duration::from_secs(1) / each;
                h.came(now);
            }
            h.is_fast
        };
        assert!(!run(60, 3));
        assert!(run(120, 3));
        assert!(run(80, 5), "it dips now and then");
        assert!(run(50, 3), "and sometimes for a moment");
        assert!(!run(50, 4));
        assert!(run(144, 2));
        assert!(!run(1, 7), "it stands still");
    }

    #[test]
    fn only_the_newest_counts() {
        let slot = Slot::default();
        slot.put(|s| s.width = 1);
        slot.put(|s| s.width = 2);
        assert!(matches!(slot.take(Duration::ZERO), Took::Shot(s) if s.width == 2));
        assert!(matches!(slot.take(Duration::from_millis(5)), Took::Nothing));
        slot.end("closed");
        assert!(matches!(slot.take(Duration::from_secs(5)), Took::End(w) if w == "closed"));
    }
}
