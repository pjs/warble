// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! X11: lists the windows and screens, and reads their pictures through memory that is shared with the X server.

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Drawable, ImageFormat, MapState, Window};
use x11rb::rust_connection::RustConnection;

use super::pipes::steam_game;
use crate::find::{Found, Kind, STILL, fills_screens, is_game_path};
use crate::picture::Slot;
use crate::{Res, Shot, say};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_CLIENT_LIST_STACKING,
        _NET_CLIENT_LIST,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_SKIP_TASKBAR,
        UTF8_STRING,
    }
}

struct X {
    c: RustConnection,
    root: Window,
    size: (u16, u16),
    a: Atoms,
}

impl X {
    fn open() -> Res<Self> {
        let (c, n) = x11rb::connect(None).map_err(say("X11"))?;
        let s = &c.setup().roots[n];
        if s.root_depth < 24 {
            return Err("X11 has too few colours".into());
        }
        let (root, size) = (s.root, (s.width_in_pixels, s.height_in_pixels));
        let a = Atoms::new(&c).map_err(say("X11"))?.reply().map_err(say("X11"))?;
        c.composite_query_version(0, 4).ok().and_then(|q| q.reply().ok());
        c.xfixes_query_version(5, 0).ok().and_then(|q| q.reply().ok());
        Ok(Self { c, root, size, a })
    }

    fn property(&self, w: Window, what: Atom, kind: impl Into<Atom>) -> Option<Vec<u8>> {
        let r = self.c.get_property(false, w, what, kind, 0, 4096).ok()?.reply().ok()?;
        (!r.value.is_empty()).then_some(r.value)
    }

    fn numbers(&self, w: Window, what: Atom, kind: AtomEnum) -> Vec<u32> {
        let b = self.property(w, what, kind).unwrap_or_default();
        b.chunks_exact(4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    fn title(&self, w: Window) -> Option<String> {
        self.property(w, self.a._NET_WM_NAME, self.a.UTF8_STRING)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .or_else(|| {
                // The older name is in Latin-1.
                let b = self.property(w, AtomEnum::WM_NAME.into(), AtomEnum::STRING)?;
                Some(b.into_iter().map(char::from).collect())
            })
            .filter(|t| !t.trim().is_empty())
    }

    fn app(&self, w: Window) -> String {
        let b = self.property(w, AtomEnum::WM_CLASS.into(), AtomEnum::STRING).unwrap_or_default();
        let last = b.split(|b| *b == 0).rfind(|p| !p.is_empty()).unwrap_or_default();
        last.iter().map(|b| char::from(*b)).collect()
    }

    fn pid(&self, w: Window) -> Option<u32> {
        self.numbers(w, self.a._NET_WM_PID, AtomEnum::CARDINAL).first().copied()
    }

    /// The picture of a window or of a part of the root, slowly.
    fn still(&self, d: Drawable, x: i16, y: i16, w: u16, h: u16) -> Option<Shot> {
        let r = self.c.get_image(ImageFormat::Z_PIXMAP, d, x, y, w, h, !0).ok()?.reply().ok()?;
        let (width, height) = (u32::from(w), u32::from(h));
        Shot { width, height, stride: width * 4, red_first: false, data: r.data }.small(STILL.0, STILL.1)
    }
}

fn is_game(title_full: bool, app: &str, pid: Option<u32>) -> bool {
    let path = pid.and_then(|p| std::fs::read_link(format!("/proc/{p}/exe")).ok());
    let line = pid.and_then(|p| std::fs::read(format!("/proc/{p}/cmdline")).ok()).unwrap_or_default();
    path.is_some_and(|p| is_game_path(&p.to_string_lossy()))
        || is_game_path(&String::from_utf8_lossy(&line))
        || pid.is_some_and(|p| steam_game(p).is_some())
        || title_full && !fills_screens(app)
}

pub fn list() -> Res<Vec<Found>> {
    let x = X::open()?;
    let mut all = vec![];
    let mut windows = x.numbers(x.root, x.a._NET_CLIENT_LIST_STACKING, AtomEnum::WINDOW);
    if windows.is_empty() {
        windows = x.numbers(x.root, x.a._NET_CLIENT_LIST, AtomEnum::WINDOW);
    }
    if windows.is_empty() {
        // There may be no window manager at all.
        windows = x.c.query_tree(x.root).ok().and_then(|q| q.reply().ok()).map(|t| t.children).unwrap_or_default();
    }
    // The one on top comes first.
    for w in windows.into_iter().rev() {
        let pid = x.pid(w);
        if pid == Some(std::process::id()) {
            continue;
        }
        let Some(title) = x.title(w) else { continue };
        let state = x.numbers(w, x.a._NET_WM_STATE, AtomEnum::ATOM);
        let Some(g) = x.c.get_geometry(w).ok().and_then(|g| g.reply().ok()) else { continue };
        let seen = x.c.get_window_attributes(w).ok().and_then(|a| a.reply().ok());
        let seen = seen.is_some_and(|a| a.map_state == MapState::VIEWABLE);
        if state.contains(&x.a._NET_WM_STATE_SKIP_TASKBAR) || !seen || g.width < 64 || g.height < 64 {
            continue;
        }
        let app = x.app(w);
        let full = state.contains(&x.a._NET_WM_STATE_FULLSCREEN);
        // Without this, what lies in front of a window would show in its picture.
        let _ = x.c.composite_redirect_window(w, Redirect::AUTOMATIC).map(|c| c.ignore_error());
        all.push(Found {
            id: format!("x:{w}"),
            kind: if is_game(full, &app, pid) { Kind::Game } else { Kind::Window },
            title,
            app,
            size: (g.width.into(), g.height.into()),
            still: x.still(w, 0, 0, g.width, g.height),
        });
    }
    for (i, r) in screens(&x).into_iter().enumerate() {
        all.push(Found {
            id: format!("s:{i}"),
            kind: Kind::Screen,
            title: String::new(),
            app: String::new(),
            size: (r.2.into(), r.3.into()),
            still: x.still(x.root, r.0, r.1, r.2, r.3),
        });
    }
    Ok(all)
}

type Rect = (i16, i16, u16, u16);

fn screens(x: &X) -> Vec<Rect> {
    let found = x.c.randr_get_monitors(x.root, true).ok().and_then(|m| m.reply().ok());
    let mut all: Vec<Rect> =
        found.map(|m| m.monitors).unwrap_or_default().iter().map(|m| (m.x, m.y, m.width, m.height)).collect();
    if all.is_empty() {
        all.push((0, 0, x.size.0, x.size.1));
    }
    all
}

pub struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Memory that the X server writes its pictures into.
struct Shared {
    seg: u32,
    at: *mut u8,
    len: usize,
}

impl Shared {
    fn new(x: &X, len: usize) -> Res<Self> {
        let seg = x.c.generate_id().map_err(say("X11"))?;
        let r = x.c.shm_create_segment(seg, len as u32, false).map_err(say("X11"))?.reply().map_err(say("X11"))?;
        // SAFETY: a new mapping of the segment that the server made, of exactly this length.
        let at = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, r.shm_fd.as_raw_fd(), 0)
        };
        if at == libc::MAP_FAILED {
            return Err("no shared memory".into());
        }
        Ok(Self { seg, at: at.cast(), len })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is this long. The server has finished with it once it has answered.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }

    fn free(self, x: &X) {
        let _ = x.c.shm_detach(self.seg);
        // SAFETY: nothing refers to the mapping any more.
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}

/// Captures a window or a screen from the list. Also says which program the window belongs to.
pub fn watch(id: &str, cursor: bool, slot: Arc<Slot>) -> Res<(Running, Option<u32>)> {
    let x = X::open()?;
    let (kind, n) = id.split_once(':').ok_or("no such window")?;
    let n: u32 = n.parse().map_err(|_| "no such window")?;
    let what = match kind {
        "x" => What::Window(n),
        _ => What::Screen(*screens(&x).get(n as usize).ok_or("no such screen")?),
    };
    let pid = if let What::Window(w) = what {
        let _ = x.c.composite_redirect_window(w, Redirect::AUTOMATIC).map(|c| c.ignore_error());
        x.pid(w)
    } else {
        None
    };
    let stop = Arc::new(AtomicBool::new(false));
    let end = stop.clone();
    let small = Arc::new(AtomicBool::new(false));
    let is_small = small.clone();
    slot.tell_small(move || is_small.load(Relaxed));
    let pointer = Arc::new(AtomicBool::new(cursor));
    let set = pointer.clone();
    slot.has_pointer(cursor, Some(Box::new(move |yes| set.store(yes, Relaxed))));
    let thread = std::thread::Builder::new()
        .name("screen".into())
        .spawn(move || {
            let mut mem = None;
            if let Err(e) = work(&x, &what, &pointer, &slot, (&end, &small), &mut mem) {
                slot.end(e);
            }
            if let Some(m) = mem {
                m.free(&x);
            }
        })
        .map_err(say("screen"))?;
    Ok((Running { stop, thread: Some(thread) }, pid))
}

enum What {
    Window(Window),
    Screen(Rect),
}

fn work(
    x: &X,
    what: &What,
    cursor: &AtomicBool,
    slot: &Slot,
    (stop, small): (&AtomicBool, &AtomicBool),
    mem: &mut Option<Shared>,
) -> Res<()> {
    let step = Duration::from_micros(16_600);
    let mut due = Instant::now();
    let mut before: Vec<u8> = vec![];
    let mut pointer = (0, 0, 0);
    while !stop.load(Relaxed) {
        let now = Instant::now();
        if now < due {
            std::thread::sleep(due - now);
        }
        due = (due + step).max(now);
        let (from, (left, top, w, h), pixmap) = match what {
            What::Screen(r) => (x.root, *r, None),
            What::Window(win) => {
                let Ok(g) = x.c.get_geometry(*win).map_err(say("X11"))?.reply() else { return Err("closed".into()) };
                let shows = x.c.get_window_attributes(*win).ok().and_then(|a| a.reply().ok());
                // Some desktops, such as Cinnamon, keep a minimised window as it was and only write down that it is one.
                let gone = shows.is_none_or(|a| a.map_state != MapState::VIEWABLE)
                    || x.numbers(*win, x.a._NET_WM_STATE, AtomEnum::ATOM).contains(&x.a._NET_WM_STATE_HIDDEN);
                small.store(gone, Relaxed);
                if gone {
                    // It's minimised. The last picture stays.
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                let p = x.c.generate_id().map_err(say("X11"))?;
                let named = x.c.composite_name_window_pixmap(*win, p).ok().is_some_and(|c| c.check().is_ok());
                (if named { p } else { *win }, (0, 0, g.width, g.height), named.then_some(p))
            }
        };
        let len = usize::from(w) * usize::from(h) * 4;
        if mem.as_ref().is_none_or(|m| m.len < len)
            && let Some(old) = mem.replace(Shared::new(x, len)?)
        {
            old.free(x);
        }
        let Some(m) = mem else { continue };
        let got =
            x.c.shm_get_image(from, left, top, w, h, !0, ImageFormat::Z_PIXMAP.into(), m.seg, 0)
                .map_err(say("X11"))?
                .reply();
        if let Some(p) = pixmap {
            let _ = x.c.free_pixmap(p);
        }
        if got.is_err() {
            // It changed its size in this very moment.
            continue;
        }
        let origin = match what {
            What::Screen(r) => (r.0, r.1),
            What::Window(win) => {
                x.c.translate_coordinates(*win, x.root, 0, 0)
                    .ok()
                    .and_then(|t| t.reply().ok())
                    .map_or((0, 0), |t| (t.dst_x, t.dst_y))
            }
        };
        let hand = cursor.load(Relaxed).then(|| x.c.xfixes_get_cursor_image().ok()?.reply().ok()).flatten();
        let at = hand.as_ref().map_or((0, 0, 0), |c| (c.x - origin.0, c.y - origin.1, c.cursor_serial));
        let bytes = &m.bytes()[..len];
        if bytes == before && at == pointer {
            continue;
        }
        before.clear();
        before.extend_from_slice(bytes);
        pointer = at;
        slot.put(|s| {
            (s.width, s.height, s.stride, s.red_first) = (w.into(), h.into(), u32::from(w) * 4, false);
            s.data.clear();
            s.data.extend_from_slice(bytes);
            if let Some(c) = hand {
                let (x, y) = (i32::from(at.0) - i32::from(c.xhot), i32::from(at.1) - i32::from(c.yhot));
                draw(s, &c.cursor_image, i32::from(c.width), x, y);
            }
        });
    }
    Ok(())
}

/// Lays the mouse pointer over a picture. Its colours are multiplied by how solid they are already.
fn draw(s: &mut Shot, pointer: &[u32], width: i32, left: i32, top: i32) {
    if width == 0 {
        return;
    }
    for (i, p) in pointer.iter().enumerate() {
        let (x, y) = (left + i as i32 % width, top + i as i32 / width);
        let solid = p >> 24;
        if solid == 0 || x < 0 || y < 0 || x >= s.width as i32 || y >= s.height as i32 {
            continue;
        }
        let at = (y as u32 * s.stride + x as u32 * 4) as usize;
        for (b, c) in s.data[at..at + 3].iter_mut().zip(p.to_le_bytes()) {
            *b = (u32::from(c) + u32::from(*b) * (255 - solid) / 255).min(255) as u8;
        }
    }
}
