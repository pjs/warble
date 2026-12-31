// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Windows: Windows Graphics Capture for the picture, process loopback for the sound, and Media Foundation for the
//! encoder in the graphics card.

use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use windows::Win32::Devices::Display as disp;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput6};
use windows::Win32::Graphics::Gdi as gdi;
use windows::Win32::Media::Audio as audio;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading as thr;
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::WindowsAndMessaging as wm;
use windows::core::{IUnknown, Interface, PWSTR, Ref, implement};
use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, GraphicsCaptureItemType,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use crate::find::{Found, Kind, STILL, What, fills_screens, is_game_path};
use crate::picture::{Slot, Took};
use crate::share::Hear;
use crate::{Res, Shot, say};

pub use super::media::{encoder, has_media_foundation};

pub fn system_picks() -> bool {
    false
}

pub fn shares_sound() -> bool {
    true
}

pub fn allowed() -> bool {
    true
}

fn hwnd(w: &Window) -> HWND {
    HWND(w.as_raw_hwnd())
}

/// The program behind a window. The windows of store apps belong to a program of Windows, and the app draws in another one
/// inside of it.
fn program_of(w: &Window) -> Option<u32> {
    let own = w.process_id().ok()?;
    let mut inner = 0;
    // SAFETY: both only look at the windows.
    unsafe {
        if let Ok(i) = wm::FindWindowExW(Some(hwnd(w)), None, windows::core::w!("Windows.UI.Core.CoreWindow"), None) {
            wm::GetWindowThreadProcessId(i, Some(&raw mut inner));
        }
    }
    Some(if inner == 0 { own } else { inner })
}

/// Where the program of a window is.
fn path_of(pid: u32) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    // SAFETY: the buffer has the length that is given, and the handle is closed again.
    unsafe {
        let p = thr::OpenProcess(thr::PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let r = thr::QueryFullProcessImageNameW(p, thr::PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        r.ok()?;
    }
    Some(String::from_utf16_lossy(&b[..n as usize]))
}

fn fills_its_screen(w: HWND) -> bool {
    let mut r = RECT::default();
    let mut m = gdi::MONITORINFO { cbSize: size_of::<gdi::MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: both only write to what they are given.
    unsafe {
        let ok = wm::GetWindowRect(w, &mut r).is_ok()
            && gdi::GetMonitorInfoW(gdi::MonitorFromWindow(w, gdi::MONITOR_DEFAULTTONEAREST), &mut m).as_bool();
        let caption = wm::GetWindowLongPtrW(w, wm::GWL_STYLE) as u32 & wm::WS_CAPTION.0 == wm::WS_CAPTION.0;
        ok && r == m.rcMonitor && !caption
    }
}

pub fn list() -> Res<Vec<Found>> {
    let mut all = vec![];
    let own = std::process::id();
    for w in Window::enumerate().map_err(say("windows"))? {
        let (Ok(title), Some(pid)) = (w.title(), program_of(&w)) else { continue };
        let (Ok(width), Ok(height)) = (w.width(), w.height()) else { continue };
        // SAFETY: it only looks at the window.
        let small = unsafe { wm::IsIconic(hwnd(&w)) }.as_bool();
        if title.trim().is_empty() || pid == own || small || width < 64 || height < 64 || is_hidden(&w) {
            continue;
        }
        let path = path_of(pid).unwrap_or_default();
        let app = path.rsplit('\\').next().unwrap_or_default().trim_end_matches(".exe");
        // The settings of Windows are such an app, and nobody knows them by the name of their program.
        let app = if app == "SystemSettings" { String::new() } else { app.to_string() };
        if app == "TextInputHost" || app == "explorer" && title == "Program Manager" {
            continue;
        }
        let game = is_game_path(&path) || fills_its_screen(hwnd(&w)) && !fills_screens(&app);
        let size = (width as u32, height as u32);
        all.push(Found {
            id: format!("w:{}", w.as_raw_hwnd() as usize),
            kind: if game { Kind::Game } else { Kind::Window },
            title,
            app,
            size,
            still: match still(Some(hwnd(&w)), (0, 0), size) {
                Some(s) if !is_black(&s) => Some(s),
                _ => seen(w).filter(|s| !is_black(s)),
            },
        });
    }
    for m in Monitor::enumerate().map_err(say("screens"))? {
        let size = (m.width().unwrap_or(0), m.height().unwrap_or(0));
        let mut i = gdi::MONITORINFO { cbSize: size_of::<gdi::MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: it only writes to what it is given.
        unsafe {
            let _ = gdi::GetMonitorInfoW(gdi::HMONITOR(m.as_raw_hmonitor()), &mut i);
        }
        all.push(Found {
            id: format!("s:{}", m.as_raw_hmonitor() as usize),
            kind: Kind::Screen,
            title: String::new(),
            app: String::new(),
            size,
            still: still(None, (i.rcMonitor.left, i.rcMonitor.top), size),
        });
    }
    Ok(all)
}

/// Windows keeps some windows of its store apps ready without showing them. Others lie over the whole screen for something
/// that they draw now and then, and let every click through, or don't want to be seen in recordings.
fn is_hidden(w: &Window) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut hidden = 0u32;
    // SAFETY: the attribute is one number of four bytes.
    let r = unsafe { DwmGetWindowAttribute(hwnd(w), DWMWA_CLOAKED, (&raw mut hidden).cast(), 4) };
    let mut kept_out = 0u32;
    // SAFETY: both only look at the window.
    let (over, _) = unsafe {
        let style = wm::GetWindowLongPtrW(hwnd(w), wm::GWL_EXSTYLE) as u32;
        (style & wm::WS_EX_TRANSPARENT.0 != 0, wm::GetWindowDisplayAffinity(hwnd(w), &raw mut kept_out))
    };
    r.is_ok() && hidden != 0 || over || kept_out != 0
}

/// What a window or a part of the desktop shows now.
fn still(window: Option<HWND>, at: (i32, i32), (width, height): (u32, u32)) -> Option<Shot> {
    let (w, h) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    let mut data = vec![0u8; (width * height * 4) as usize];
    // SAFETY: everything that is made here is freed here, and the buffer is as large as the bitmap.
    let ok = unsafe {
        let screen = gdi::GetDC(None);
        let dc = gdi::CreateCompatibleDC(Some(screen));
        let bitmap = gdi::CreateCompatibleBitmap(screen, w, h);
        let old = gdi::SelectObject(dc, bitmap.into());
        let drawn = match window {
            // 2 also reads what the graphics card draws.
            Some(win) => PrintWindow(win, dc, PRINT_WINDOW_FLAGS(2)).as_bool(),
            None => gdi::BitBlt(dc, 0, 0, w, h, Some(screen), at.0, at.1, gdi::SRCCOPY).is_ok(),
        };
        gdi::SelectObject(dc, old);
        let mut info = gdi::BITMAPINFO {
            bmiHeader: gdi::BITMAPINFOHEADER {
                biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: gdi::BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let to = Some(data.as_mut_ptr().cast::<c_void>());
        let lines = gdi::GetDIBits(dc, bitmap, 0, height, to, &mut info, gdi::DIB_RGB_COLORS);
        let _ = gdi::DeleteObject(bitmap.into());
        let _ = gdi::DeleteDC(dc);
        gdi::ReleaseDC(None, screen);
        drawn && lines == h
    };
    let s = Shot { width, height, stride: width * 4, red_first: false, data };
    ok.then(|| s.small(STILL.0, STILL.1)).flatten()
}

/// Some windows give the graphics card all of their work, and only black when they are asked to draw themselves. Those of
/// programs that run as administrator don't even get the question. The capture itself sees them all.
fn seen(w: Window) -> Option<Shot> {
    let slot = Arc::new(Slot::default());
    let watching = watch(w, None, false, &slot).ok()?;
    let got = slot.take(Duration::from_millis(800));
    drop(watching);
    match got {
        Took::Shot(s) => s.small(STILL.0, STILL.1),
        _ => None,
    }
}

fn is_black(s: &Shot) -> bool {
    s.data.chunks_exact(4).all(|p| p[..3].iter().all(|c| *c < 8))
}

struct Grab {
    slot: Arc<Slot>,
    /// Turns the numbers of an HDR picture into ordinary ones.
    hdr: Option<Vec<u8>>,
}

impl GraphicsCaptureApiHandler for Grab {
    type Flags = (Arc<Slot>, Option<f32>);
    type Error = String;

    fn new(c: Context<Self::Flags>) -> Result<Self, String> {
        Ok(Self { slot: c.flags.0, hdr: c.flags.1.map(tones) })
    }

    fn on_frame_arrived(&mut self, f: &mut Frame, _: InternalCaptureControl) -> Result<(), String> {
        let mut b = f.buffer().map_err(say("a picture"))?;
        let (width, height, pitch) = (b.width(), b.height(), b.row_pitch());
        let data = b.as_raw_buffer();
        self.slot.put(|s| {
            (s.width, s.height, s.red_first) = (width, height, false);
            s.data.clear();
            let Some(t) = &self.hdr else {
                s.stride = pitch;
                s.data.extend_from_slice(data);
                return;
            };
            s.stride = width * 4;
            s.data.reserve((s.stride * height) as usize);
            for line in data.chunks_exact(pitch as usize) {
                for p in line[..width as usize * 8].chunks_exact(8) {
                    let c = |i: usize| t[usize::from(u16::from_le_bytes([p[i], p[i + 1]]))];
                    s.data.extend_from_slice(&[c(4), c(2), c(0), 255]);
                }
            }
        });
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), String> {
        self.slot.end("closed");
        Ok(())
    }
}

/// For every half float, the ordinary colour it becomes. `white` is how bright this screen shows ordinary white.
fn tones(white: f32) -> Vec<u8> {
    let one = |b: u16| {
        let (exp, part) = (i32::from(b >> 10 & 31), f32::from(b & 1023));
        let v = match exp {
            0 => part * 2f32.powi(-24),
            31 => f32::MAX,
            _ => (1.0 + part / 1024.0) * 2f32.powi(exp - 15),
        };
        if b >> 15 == 1 {
            return 0;
        }
        // 1 stands for 80 nits. What is brighter than white is pressed together instead of being cut off.
        let v = v * 80.0 / white;
        let v = if v > 0.9 { 0.9 + 0.1 * (1.0 - (-(v - 0.9) / 0.1).exp()) } else { v };
        let v = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round() as u8
    };
    (0..=u16::MAX).map(one).collect()
}

/// How bright ordinary white is on this screen, if the screen shows HDR now.
fn hdr(m: gdi::HMONITOR) -> Option<f32> {
    let mut name = [0u16; 32];
    // SAFETY: these calls only read, and every structure says how large it is.
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut on = false;
        let mut a = 0;
        while let Ok(card) = f.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(out) = card.EnumOutputs(o) {
                if let Ok(d) = out.cast::<IDXGIOutput6>().and_then(|x| x.GetDesc1())
                    && d.Monitor == m
                {
                    on = d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                    name = d.DeviceName;
                }
                o += 1;
            }
            a += 1;
        }
        if !on {
            return None;
        }
        let (mut paths, mut modes) = (0, 0);
        disp::GetDisplayConfigBufferSizes(disp::QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes).ok().ok()?;
        let mut p = vec![disp::DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut i = vec![disp::DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        let how = disp::QDC_ONLY_ACTIVE_PATHS;
        disp::QueryDisplayConfig(how, &mut paths, p.as_mut_ptr(), &mut modes, i.as_mut_ptr(), None).ok().ok()?;
        for p in &p[..paths as usize] {
            let mut s = disp::DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            s.header.r#type = disp::DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            s.header.size = size_of_val(&s) as u32;
            (s.header.adapterId, s.header.id) = (p.sourceInfo.adapterId, p.sourceInfo.id);
            if disp::DisplayConfigGetDeviceInfo(&mut s.header) != 0 || s.viewGdiDeviceName != name {
                continue;
            }
            let mut w = disp::DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            w.header.r#type = disp::DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            w.header.size = size_of_val(&w) as u32;
            (w.header.adapterId, w.header.id) = (p.targetInfo.adapterId, p.targetInfo.id);
            if disp::DisplayConfigGetDeviceInfo(&mut w.header) == 0 && w.SDRWhiteLevel > 0 {
                return Some(w.SDRWhiteLevel as f32 * 80.0 / 1000.0);
            }
        }
    }
    Some(200.0)
}

struct Watching(Option<windows_capture::capture::CaptureControl<Grab, String>>);

impl Drop for Watching {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            let _ = c.stop();
        }
    }
}

fn watch<T>(item: T, white: Option<f32>, cursor: bool, slot: &Arc<Slot>) -> Res<Watching>
where
    T: TryInto<GraphicsCaptureItemType> + Clone + Send + 'static,
{
    // Windows 10 always draws its border. Later ones let an app leave it out.
    let plain = GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false);
    let often = GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false);
    let border = if plain { DrawBorderSettings::WithoutBorder } else { DrawBorderSettings::Default };
    let cursor = if cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    let mut last = String::new();
    for border in [border, DrawBorderSettings::Default] {
        let s = Settings::new(
            item.clone(),
            cursor,
            border,
            SecondaryWindowSettings::Default,
            if often {
                MinimumUpdateIntervalSettings::Custom(Duration::from_millis(8))
            } else {
                MinimumUpdateIntervalSettings::Default
            },
            DirtyRegionSettings::Default,
            if white.is_some() { ColorFormat::Rgba16F } else { ColorFormat::Bgra8 },
            (slot.clone(), white),
        );
        match Grab::start_free_threaded(s) {
            Ok(c) => return Ok(Watching(Some(c))),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// A capture that can change whether the mouse pointer is in it. Windows only takes that at the start, so it starts anew.
struct Following(Arc<Mutex<Now>>);

struct Now {
    /// Nothing once the share has ended.
    video: Option<Watching>,
    pointer: bool,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).video = None;
    }
}

fn follow<T>(item: T, white: Option<f32>, cursor: bool, slot: &Arc<Slot>) -> Res<Following>
where
    T: TryInto<GraphicsCaptureItemType> + Clone + Send + 'static,
{
    let video = Some(watch(item.clone(), white, cursor, slot)?);
    let now = Arc::new(Mutex::new(Now { video, pointer: cursor }));
    let (held, to, wanted) = (Arc::downgrade(&now), Arc::downgrade(slot), Arc::new(AtomicBool::new(cursor)));
    let set = move |yes| {
        wanted.store(yes, Relaxed);
        let (Some(held), Some(to)) = (held.upgrade(), to.upgrade()) else { return };
        let (item, wanted) = (item.clone(), wanted.clone());
        // It takes a moment, and whoever flipped the switch shouldn't wait for it.
        let end = to.clone();
        let anew = move || {
            let mut now = held.lock().unwrap_or_else(PoisonError::into_inner);
            let yes = wanted.load(Relaxed);
            if now.video.is_none() || now.pointer == yes {
                return;
            }
            // The old one ends first, or its last picture could come after the first new one and stay.
            now.video = None;
            match watch(item.clone(), white, yes, &to) {
                Ok(v) => (now.video, now.pointer) = (Some(v), yes),
                // Without the pointer, the stream can go on. With one that is to be hidden, it can't.
                Err(e) if yes => {
                    tracing::warn!("the pointer can't be shown: {e}");
                    match watch(item, white, false, &to) {
                        Ok(v) => (now.video, now.pointer) = (Some(v), false),
                        Err(e) => to.end(e),
                    }
                }
                Err(e) => to.end(e),
            }
        };
        if let Err(e) = std::thread::Builder::new().name("pointer".into()).spawn(anew)
            && !yes
        {
            end.end(e.to_string());
        }
    };
    slot.has_pointer(cursor, Some(Box::new(set)));
    Ok(Following(now))
}

pub fn start(what: &What, slot: Arc<Slot>, hear: Hear) -> Res<Box<dyn Send>> {
    let (kind, n) = what.id.split_once(':').ok_or("no such window")?;
    let n: usize = n.parse().map_err(|_| "no such window")?;
    let own = std::process::id();
    let (video, pid, only) = if kind == "w" {
        let w = Window::from_raw_hwnd(n as *mut c_void);
        let pid = program_of(&w).ok_or("the window is gone")?;
        // SAFETY: it only looks where the window is.
        let m = unsafe { gdi::MonitorFromWindow(hwnd(&w), gdi::MONITOR_DEFAULTTONEAREST) };
        // SAFETY: it only looks at the window, and one that is gone counts as not minimized.
        slot.tell_small(move || unsafe { wm::IsIconic(HWND(n as *mut c_void)) }.as_bool());
        (follow(w, hdr(m), what.cursor, &slot)?, pid, true)
    } else {
        let m = Monitor::from_raw_hmonitor(n as *mut c_void);
        (follow(m, hdr(gdi::HMONITOR(n as *mut c_void)), what.cursor, &slot)?, own, false)
    };
    let sound = listen(pid, only, hear).map_err(|e| tracing::warn!("no sound: {e}")).ok();
    Ok(Box::new((video, sound)))
}

struct Listening {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Takes the sound of one program and what it started, or of all the others.
fn listen(pid: u32, only: bool, mut hear: Hear) -> Res<Listening> {
    let stop = Arc::new(AtomicBool::new(false));
    let end = stop.clone();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("sound".into())
        .spawn(move || {
            // SAFETY: COM is started for this thread, which uses nothing from another one.
            let c = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                open(pid, only)
            };
            match c {
                Ok((client, capture, event)) => {
                    let _ = tx.send(Ok(()));
                    // SAFETY: as above.
                    if let Err(e) = unsafe { read(&capture, event, &end, &mut hear) } {
                        tracing::debug!("the sound ended: {e}");
                    }
                    // SAFETY: nobody uses them after this.
                    unsafe {
                        let _ = client.Stop();
                        let _ = CloseHandle(event);
                    }
                }
                Err(e) => drop(tx.send(Err(e.to_string()))),
            }
        })
        .map_err(say("sound"))?;
    rx.recv().map_err(say("sound"))??;
    Ok(Listening { stop, thread: Some(thread) })
}

#[implement(audio::IActivateAudioInterfaceCompletionHandler)]
struct Done(mpsc::Sender<()>);

impl audio::IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, audio::IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// # Safety
/// COM must run in this thread.
unsafe fn open(
    pid: u32,
    only: bool,
) -> windows::core::Result<(audio::IAudioClient, audio::IAudioCaptureClient, HANDLE)> {
    let mode = if only {
        audio::PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
    } else {
        audio::PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
    };
    let mut how = audio::AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: audio::AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        ..Default::default()
    };
    how.Anonymous.ProcessLoopbackParams =
        audio::AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: pid, ProcessLoopbackMode: mode };
    // Dropping it would free memory that isn't its own.
    let mut v = ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: these are the fields that this kind of value has, and `how` outlives the call.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB { cbSize: size_of_val(&how) as u32, pBlobData: (&raw mut how).cast() };
        let (tx, rx) = mpsc::channel();
        let done: audio::IActivateAudioInterfaceCompletionHandler = Done(tx).into();
        let op = audio::ActivateAudioInterfaceAsync(
            audio::VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &audio::IAudioClient::IID,
            Some(&raw const *v),
            &done,
        )?;
        let _ = rx.recv_timeout(Duration::from_secs(5));
        let (mut r, mut got) = (windows::core::HRESULT(0), None::<IUnknown>);
        op.GetActivateResult(&mut r, &mut got)?;
        r.ok()?;
        let client: audio::IAudioClient =
            got.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?.cast()?;
        let format = audio::WAVEFORMATEX {
            // 3 stands for floating point.
            wFormatTag: 3,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 48000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = audio::AUDCLNT_STREAMFLAGS_LOOPBACK
            | audio::AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | audio::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | audio::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(audio::AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &format, None)?;
        let event = thr::CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let capture = client.GetService::<audio::IAudioCaptureClient>()?;
        client.Start()?;
        Ok((client, capture, event))
    }
}

/// # Safety
/// COM must run in this thread, and `event` must be open.
unsafe fn read(
    c: &audio::IAudioCaptureClient,
    event: HANDLE,
    stop: &AtomicBool,
    hear: &mut Hear,
) -> windows::core::Result<()> {
    while !stop.load(Relaxed) {
        // SAFETY: the caller keeps the event open.
        if unsafe { thr::WaitForSingleObject(event, 100) } != WAIT_OBJECT_0 {
            continue;
        }
        // SAFETY: each buffer is read before it is given back, and has as many frames as Windows says.
        unsafe {
            while c.GetNextPacketSize()? > 0 {
                let (mut at, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                c.GetBuffer(&mut at, &mut n, &mut flags, None, None)?;
                if flags & audio::AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || at.is_null() {
                    hear.push(&vec![0.0; n as usize * 2]);
                } else {
                    hear.push(std::slice::from_raw_parts(at.cast::<f32>(), n as usize * 2));
                }
                c.ReleaseBuffer(n)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_becomes_ordinary() {
        let t = tones(200.0);
        // Ordinary white on this screen is 2.5 times the 80 nits.
        let half = |v: f32| {
            let e = v.log2().floor();
            ((e as i32 + 15) as u16) << 10 | ((v / 2f32.powf(e) - 1.0) * 1024.0) as u16
        };
        assert!(t[usize::from(half(2.5))] >= 249);
        // The middle grey of ordinary pictures has 21.6 percent of the light of white.
        assert_eq!(t[usize::from(half(0.216 * 2.5))], 128);
        assert!(t[usize::from(half(12.0))] == 255 && t[0] == 0 && t[0x8400] == 0);
    }
}
