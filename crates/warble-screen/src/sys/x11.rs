// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! X11: lists the windows and screens, and reads their pictures through memory that is shared with the X server.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{ConnectionExt as _, Damage, ReportLevel};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, Drawable, EventMask, ImageFormat,
    MapState, Rectangle, SubwindowMode, Window,
};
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
        _NET_WM_CM_S0,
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
        Self::open_at(None)
    }

    fn open_at(display: Option<&str>) -> Res<Self> {
        let (c, n) = x11rb::connect(display).map_err(say("X11"))?;
        let s = &c.setup().roots[n];
        if s.root_depth < 24 {
            return Err("X11 has too few colours".into());
        }
        let (root, size) = (s.root, (s.width_in_pixels, s.height_in_pixels));
        let a = Atoms::new(&c).map_err(say("X11"))?.reply().map_err(say("X11"))?;
        c.composite_query_version(0, 4).ok().and_then(|q| q.reply().ok());
        c.xfixes_query_version(5, 0).ok().and_then(|q| q.reply().ok());
        c.damage_query_version(1, 1).ok().and_then(|q| q.reply().ok());
        c.res_query_version(1, 2).ok().and_then(|q| q.reply().ok());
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

    /// Which process a window belongs to. The X server knows that by itself, and what the window says can be missing or
    /// wrong.
    fn pid(&self, w: Window) -> Option<u32> {
        let ask = [ClientIdSpec { client: w, mask: ClientIdMask::LOCAL_CLIENT_PID }];
        if let Some(r) = self.c.res_query_client_ids(&ask).ok().and_then(|q| q.reply().ok()) {
            return r.ids.iter().find_map(|i| i.value.first().copied()).filter(|p| *p > 0);
        }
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
    list_on(&X::open()?)
}

fn list_on(x: &X) -> Res<Vec<Found>> {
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
        let still = {
            // A capture that begins meanwhile would take what lies in front of the window for a part of it.
            let _one = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            // Without this, what lies in front of a window would show in its picture.
            let _ = x.c.composite_redirect_window(w, Redirect::AUTOMATIC).map(|c| c.ignore_error());
            let still = x.still(w, 0, 0, g.width, g.height);
            let _ = x.c.composite_unredirect_window(w, Redirect::AUTOMATIC).map(|c| c.check());
            still
        };
        all.push(Found {
            id: format!("x:{w}:{}", pid.unwrap_or(0)),
            kind: if is_game(full, &app, pid) { Kind::Game } else { Kind::Window },
            title,
            app,
            size: (g.width.into(), g.height.into()),
            still,
        });
    }
    for (name, r) in screens(x) {
        all.push(Found {
            id: format!("s:{name}"),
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

/// The screens by their names, because their order and places can change.
fn screens(x: &X) -> Vec<(Atom, Rect)> {
    let found = x.c.randr_get_monitors(x.root, true).ok().and_then(|m| m.reply().ok());
    let found = found.map(|m| m.monitors).unwrap_or_default();
    let mut all: Vec<_> = found.iter().map(|m| (m.name, (m.x, m.y, m.width, m.height))).collect();
    if all.is_empty() {
        all.push((0, (0, 0, x.size.0, x.size.1)));
    }
    all
}

pub fn is_screen(id: &str) -> bool {
    id.starts_with("s:")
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

/// One at a time gets the system to keep a whole picture of a window.
static TURN: Mutex<()> = Mutex::new(());

/// How long a program gets to draw its window before it is asked to, and before the rest stays black.
const ASK: Duration = Duration::from_millis(150);
const BLACK: Duration = Duration::from_millis(500);

/// Keeps out of the stream what isn't the window's own. X11 fills a new picture of a window with whatever is on the
/// screen in that place, which can be other windows, and leaves the rest to the program. So that is blackened first, and
/// each part counts once the program has drawn it.
struct Trust {
    win: Window,
    /// What the program hasn't drawn yet.
    unsure: Vec<Rectangle>,
    /// Tells what it draws.
    drawn: Option<Damage>,
    since: Instant,
    asked: bool,
    /// The rest is black now.
    filled: bool,
}

impl Trust {
    /// Has the system keep a whole picture of the window from now on.
    fn new(x: &X, win: Window) -> Res<Self> {
        let _one = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut me = Self { win, unsure: vec![], drawn: None, since: Instant::now(), asked: false, filled: false };
        // Nothing may move between the look at what is covered and the moment from which that is kept.
        x.c.grab_server().map_err(say("X11"))?;
        let r = covered(x, win).and_then(|l| {
            x.c.composite_redirect_window(win, Redirect::AUTOMATIC).map_err(say("X11"))?.check().map_err(say("X11"))?;
            // That shows all of it, which is no news here.
            while x.c.poll_for_event().map_err(say("X11"))?.is_some() {}
            // While it's minimized there is no picture yet. It is in doubt again when it's back.
            fill(x, win, &l);
            me.doubt(x, l)
        });
        x.c.ungrab_server().map_err(say("X11"))?;
        x.c.flush().map_err(say("X11"))?;
        r?;
        Ok(me)
    }

    /// From now on, these parts have to be drawn first.
    fn doubt(&mut self, x: &X, parts: Vec<Rectangle>) -> Res<()> {
        self.stop(x);
        (self.unsure, self.since, self.asked, self.filled) = (parts, Instant::now(), false, false);
        if !self.unsure.is_empty() {
            let d = x.c.generate_id().map_err(say("X11"))?;
            x.c.damage_create(d, self.win, ReportLevel::NON_EMPTY).map_err(say("X11"))?.check().map_err(say("X11"))?;
            // It starts with the whole window.
            x.c.damage_subtract(d, x11rb::NONE, x11rb::NONE).map_err(say("X11"))?.ignore_error();
            self.drawn = Some(d);
        }
        Ok(())
    }

    /// The window got a new picture. Says whether that worked out, and is to be called again if not.
    fn anew(&mut self, x: &X, (width, height): (u16, u16)) -> Res<bool> {
        let all = vec![Rectangle { x: 0, y: 0, width, height }];
        // With a compositor, the place that X11 takes it from holds no windows. What the program has drawn already can stay
        // then, so that nobody sees a window flicker while its size changes.
        let owner = x.c.get_selection_owner(x.a._NET_WM_CM_S0).ok().and_then(|o| o.reply().ok());
        let bare = owner.is_none_or(|o| o.owner == x11rb::NONE);
        if bare && !fill(x, self.win, &all) {
            return Ok(false);
        }
        self.doubt(x, all)?;
        if bare {
            self.asked = true;
            redraw(x, self.win, 0);
        }
        Ok(true)
    }

    fn stop(&mut self, x: &X) {
        if let Some(d) = self.drawn.take() {
            let _ = x.c.damage_destroy(d).map(|c| c.ignore_error());
        }
    }

    /// Takes in what was drawn until now. To be called before the picture is taken.
    fn look(&mut self, x: &X) -> Res<()> {
        let Some(d) = self.drawn else { return Ok(()) };
        let r = x.c.generate_id().map_err(say("X11"))?;
        x.c.xfixes_create_region(r, &[]).map_err(say("X11"))?.ignore_error();
        x.c.damage_subtract(d, x11rb::NONE, r).map_err(say("X11"))?.ignore_error();
        let got = x.c.xfixes_fetch_region(r).map_err(say("X11"))?.reply();
        x.c.xfixes_destroy_region(r).map_err(say("X11"))?.ignore_error();
        let Ok(got) = got else { return Ok(()) };
        if got.rectangles.is_empty() {
            return Ok(());
        }
        for r in &got.rectangles {
            self.unsure = self.unsure.iter().flat_map(|u| without(*u, *r)).collect();
        }
        if self.unsure.is_empty() {
            self.stop(x);
        }
        Ok(())
    }

    /// Whether the picture can go out. It waits a little for a program that is slow to draw, and asks it to.
    fn is_ready(&mut self, x: &X) -> bool {
        let waits = self.since.elapsed();
        if !self.unsure.is_empty() && waits > ASK && !self.asked {
            self.asked = true;
            redraw(x, self.win, 0);
            let _ = x.c.flush();
        }
        if self.unsure.is_empty() || self.filled {
            return true;
        }
        // Some things that happen around a window count as drawing, so what nobody drew goes for good.
        self.filled = waits > BLACK && fill(x, self.win, &self.unsure);
        self.filled
    }

    /// Blackens what may not be the window's own.
    fn blacken(&self, s: &mut Shot) {
        for r in &self.unsure {
            let (left, top) = (i32::from(r.x).max(0) as usize, i32::from(r.y).max(0) as usize);
            let right = (i32::from(r.x) + i32::from(r.width)).clamp(0, s.width as i32) as usize;
            let low = (i32::from(r.y) + i32::from(r.height)).clamp(0, s.height as i32) as usize;
            for y in top..low {
                let line = y * s.stride as usize;
                if let Some(b) = s.data.get_mut(line + left * 4..line + right * 4) {
                    b.fill(0);
                }
            }
        }
    }
}

/// Blackens parts of the picture that the system keeps of a window, and not what is on the screen.
fn fill(x: &X, win: Window, parts: &[Rectangle]) -> bool {
    let (Ok(p), Ok(gc)) = (x.c.generate_id(), x.c.generate_id()) else { return false };
    if !x.c.composite_name_window_pixmap(win, p).is_ok_and(|c| c.check().is_ok()) {
        return false;
    }
    let made = x.c.create_gc(gc, p, &CreateGCAux::new().foreground(0)).is_ok_and(|c| c.check().is_ok());
    let done = made && x.c.poly_fill_rectangle(p, gc, parts).is_ok_and(|c| c.check().is_ok());
    let _ = x.c.free_gc(gc).map(|c| c.ignore_error());
    let _ = x.c.free_pixmap(p).map(|c| c.ignore_error());
    done
}

/// The parts of a window that the screen doesn't show, because something is in front of them or they are outside of it.
fn covered(x: &X, win: Window) -> Res<Vec<Rectangle>> {
    let g = x.c.get_geometry(win).map_err(say("X11"))?.reply().map_err(|_| "closed")?;
    let shows = x.c.get_window_attributes(win).map_err(say("X11"))?.reply().map_err(|_| "closed")?;
    let all = Rectangle { x: 0, y: 0, width: g.width, height: g.height };
    if shows.map_state != MapState::VIEWABLE {
        return Ok(vec![all]);
    }
    // Copying from a window tells exactly what couldn't be copied.
    let (to, gc) = (x.c.generate_id().map_err(say("X11"))?, x.c.generate_id().map_err(say("X11"))?);
    let how = CreateGCAux::new().graphics_exposures(1).subwindow_mode(SubwindowMode::INCLUDE_INFERIORS);
    x.c.create_pixmap(g.depth, to, win, g.width, g.height).map_err(say("X11"))?;
    x.c.create_gc(gc, to, &how).map_err(say("X11"))?;
    let copied = x.c.copy_area(win, to, gc, 0, 0, 0, 0, g.width, g.height).map_err(say("X11"))?.check();
    x.c.free_gc(gc).map_err(say("X11"))?;
    x.c.free_pixmap(to).map_err(say("X11"))?;
    if copied.is_err() {
        return Ok(vec![all]);
    }
    let mut parts = vec![];
    while let Some(e) = x.c.poll_for_event().map_err(say("X11"))? {
        if let Event::GraphicsExposure(e) = e
            && e.drawable == to
        {
            parts.push(Rectangle { x: e.x as i16, y: e.y as i16, width: e.width, height: e.height });
        }
    }
    Ok(parts)
}

/// Asks a program to draw a window and everything in it again.
fn redraw(x: &X, win: Window, deep: u8) {
    let _ = x.c.clear_area(true, win, 0, 0, 0, 0).map(|c| c.ignore_error());
    if deep < 8
        && let Some(t) = x.c.query_tree(win).ok().and_then(|q| q.reply().ok())
    {
        t.children.into_iter().for_each(|c| redraw(x, c, deep + 1));
    }
}

/// What is left of `a` outside of `b`.
fn without(a: Rectangle, b: Rectangle) -> Vec<Rectangle> {
    let ends = |r: Rectangle| {
        let (x, y) = (i32::from(r.x), i32::from(r.y));
        (x, y, x + i32::from(r.width), y + i32::from(r.height))
    };
    let ((l, t, r, d), (l2, t2, r2, d2)) = (ends(a), ends(b));
    let (il, it, ir, id) = (l.max(l2), t.max(t2), r.min(r2), d.min(d2));
    if il >= ir || it >= id {
        return vec![a];
    }
    let all = [(l, t, r, it), (l, id, r, d), (l, it, il, id), (ir, it, r, id)];
    let all = all.into_iter().filter(|(l, t, r, d)| l < r && t < d);
    all.map(|(l, t, r, d)| Rectangle { x: l as i16, y: t as i16, width: (r - l) as u16, height: (d - t) as u16 })
        .collect()
}

/// Captures a window or a screen from the list. Also says which program the window belongs to.
pub fn watch(id: &str, cursor: bool, slot: Arc<Slot>) -> Res<(Running, Option<u32>)> {
    watch_on(X::open()?, id, cursor, slot)
}

fn watch_on(x: X, id: &str, cursor: bool, slot: Arc<Slot>) -> Res<(Running, Option<u32>)> {
    let (kind, rest) = id.split_once(':').ok_or("no such window")?;
    let number = |s: &str| s.parse::<u32>().map_err(|_| "no such window");
    let (what, pid) = if kind == "x" {
        let (w, of) = rest.split_once(':').ok_or("no such window")?;
        let (w, of) = (number(w)?, number(of)?);
        // From here on, the system tells when it closes, when it changes its size, and when it shows again.
        let hear = EventMask::STRUCTURE_NOTIFY | EventMask::VISIBILITY_CHANGE;
        let hear = ChangeWindowAttributesAux::new().event_mask(hear);
        x.c.change_window_attributes(w, &hear).map_err(say("X11"))?.check().map_err(|_| "closed")?;
        let trust = Trust::new(&x, w)?;
        // The number of a window that closed goes to the next program that opens one.
        let pid = x.pid(w);
        if pid.unwrap_or(0) != of {
            return Err("closed".into());
        }
        (What::Window(trust), pid)
    } else {
        let name = number(rest)?;
        let at = screens(&x).into_iter().find(|s| s.0 == name).ok_or("no such screen")?.1;
        (What::Screen(name, at), None)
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
            let (mut mem, mut what) = (None, what);
            if let Err(e) = work(&x, &mut what, &pointer, &slot, (&end, &small), &mut mem) {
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
    Window(Trust),
    /// Its name, and where it is.
    Screen(Atom, Rect),
}

/// How long a screen may be gone, such as while it changes its resolution.
const AWAY: Duration = Duration::from_secs(5);

/// Reads what happened to the window. Says whether its picture may hold something else since then.
fn happened(x: &X, win: Window, size: (u16, u16)) -> Res<bool> {
    let mut anew = false;
    while let Some(e) = x.c.poll_for_event().map_err(say("X11"))? {
        match e {
            Event::DestroyNotify(e) if e.window == win => return Err("closed".into()),
            Event::ConfigureNotify(e) if e.window == win && (e.width, e.height) != size => anew = true,
            Event::MapNotify(e) if e.window == win => anew = true,
            // It also comes when a window shows again because the one around it does.
            Event::VisibilityNotify(e) if e.window == win => anew = true,
            _ => {}
        }
    }
    Ok(anew)
}

fn work(
    x: &X,
    what: &mut What,
    cursor: &AtomicBool,
    slot: &Slot,
    (stop, small): (&AtomicBool, &AtomicBool),
    mem: &mut Option<Shared>,
) -> Res<()> {
    let step = Duration::from_micros(16_600);
    let mut due = Instant::now();
    let mut before: Vec<u8> = vec![];
    // The size of the picture before, and what was black in it.
    let mut was = ((0, 0), vec![]);
    let mut pointer = (0, 0, 0);
    let mut away: Option<Instant> = None;
    // The size that the window had when its picture was last in doubt.
    let mut known = match what {
        What::Window(t) => x.c.get_geometry(t.win).ok().and_then(|g| g.reply().ok()).map(|g| (g.width, g.height)),
        What::Screen(..) => None,
    };
    while !stop.load(Relaxed) {
        let now = Instant::now();
        if now < due {
            std::thread::sleep(due - now);
        }
        due = (due + step).max(now);
        let (from, (left, top, w, h), pixmap) = match what {
            What::Screen(_, r) => (x.root, *r, None),
            What::Window(t) => {
                let win = t.win;
                let Ok(g) = x.c.get_geometry(win).map_err(say("X11"))?.reply() else { return Err("closed".into()) };
                let shows = x.c.get_window_attributes(win).ok().and_then(|a| a.reply().ok());
                // Some desktops, such as Cinnamon, keep a minimised window as it was and only write down that it is one.
                let gone = shows.is_none_or(|a| a.map_state != MapState::VIEWABLE)
                    || x.numbers(win, x.a._NET_WM_STATE, AtomEnum::ATOM).contains(&x.a._NET_WM_STATE_HIDDEN);
                small.store(gone, Relaxed);
                let size = (g.width, g.height);
                let anew = happened(x, win, known.unwrap_or(size))? || known != Some(size);
                if gone {
                    // It's minimised. The last picture stays, and it gets a new one when it's back.
                    known = None;
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                if anew && !t.anew(x, size)? {
                    known = None;
                    continue;
                }
                known = Some(size);
                t.look(x)?;
                if !t.is_ready(x) {
                    continue;
                }
                let p = x.c.generate_id().map_err(say("X11"))?;
                if x.c.composite_name_window_pixmap(win, p).map_err(say("X11"))?.check().is_err() {
                    // Without a picture of its own, the window could only be read together with what is in front of it.
                    continue;
                }
                (p, (0, 0, g.width, g.height), Some(p))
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
        // What the picture shows counts only if it is still the same window or screen after it was taken.
        match what {
            What::Screen(name, r) => {
                let Some((_, at)) = screens(x).into_iter().find(|s| s.0 == *name) else {
                    if away.get_or_insert(now).elapsed() > AWAY {
                        return Err("the screen is gone".into());
                    }
                    continue;
                };
                away = None;
                if std::mem::replace(r, at) != at {
                    continue;
                }
            }
            What::Window(t) => {
                if happened(x, t.win, (w, h))? {
                    known = None;
                    continue;
                }
            }
        }
        if got.is_err() {
            // It changed its size in this very moment.
            continue;
        }
        let origin = match what {
            What::Screen(_, r) => (r.0, r.1),
            What::Window(t) => {
                x.c.translate_coordinates(t.win, x.root, 0, 0)
                    .ok()
                    .and_then(|t| t.reply().ok())
                    .map_or((0, 0), |t| (t.dst_x, t.dst_y))
            }
        };
        let hand = cursor.load(Relaxed).then(|| x.c.xfixes_get_cursor_image().ok()?.reply().ok()).flatten();
        let at = hand.as_ref().map_or((0, 0, 0), |c| (c.x - origin.0, c.y - origin.1, c.cursor_serial));
        let bytes = &m.bytes()[..len];
        let black = if let What::Window(t) = what { &t.unsure[..] } else { &[] };
        let now = ((w, h), black.iter().map(|r| (r.x, r.y, r.width, r.height)).collect::<Vec<_>>());
        if bytes == before && now == was && at == pointer {
            continue;
        }
        before.clear();
        before.extend_from_slice(bytes);
        (was, pointer) = (now, at);
        slot.put(|s| {
            (s.width, s.height, s.stride, s.red_first) = (w.into(), h.into(), u32::from(w) * 4, false);
            s.data.clear();
            s.data.extend_from_slice(bytes);
            if let What::Window(t) = what {
                t.blacken(s);
            }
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

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command, Stdio};

    use x11rb::protocol::randr::MonitorInfo;
    use x11rb::protocol::xproto::{ConfigureWindowAux, CreateWindowAux, WindowClass};

    use super::*;
    use crate::picture::Took;

    const OWN: u32 = 0x0020_60a0;
    const SECRET: u32 = 0x00ff_00ff;

    /// An X server without a screen, just for one test.
    struct Server(Child, String);

    impl Server {
        /// Nothing where there is no Xvfb. GitHub's computers have it.
        fn start() -> Option<Self> {
            let mut c = Command::new("Xvfb");
            c.args(["-displayfd", "1", "-screen", "0", "800x400x24", "-nolisten", "tcp", "-noreset"]);
            let Ok(mut c) = c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
                assert!(std::env::var_os("CI").is_none(), "there is no Xvfb");
                eprintln!("there is no Xvfb, so this isn't tested");
                return None;
            };
            let mut line = String::new();
            BufReader::new(c.stdout.take().unwrap()).read_line(&mut line).unwrap();
            Some(Self(c, format!(":{}", line.trim())))
        }

        fn open(&self) -> X {
            X::open_at(Some(&self.1)).unwrap()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A program with one window. It has no background, like those that draw everything themselves.
    struct Program(X, Window);

    impl Program {
        fn open(s: &Server, (left, top, w, h): Rect, color: u32) -> Self {
            let x = s.open();
            let win = x.c.generate_id().unwrap();
            let how = CreateWindowAux::new().event_mask(EventMask::EXPOSURE);
            x.c.create_window(0, win, x.root, left, top, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &how).unwrap();
            x.c.map_window(win).unwrap();
            let me = Self(x, win);
            me.draw(color);
            me
        }

        fn draw(&self, color: u32) {
            let Self(x, win) = self;
            let gc = x.c.generate_id().unwrap();
            x.c.create_gc(gc, *win, &CreateGCAux::new().foreground(color)).unwrap();
            let all = Rectangle { x: 0, y: 0, width: 4000, height: 4000 };
            x.c.poly_fill_rectangle(*win, gc, &[all]).unwrap().check().unwrap();
        }

        fn id(&self) -> String {
            format!("x:{}:{}", self.1, std::process::id())
        }

        fn place(&self, how: &ConfigureWindowAux) {
            self.0.c.configure_window(self.1, how).unwrap().check().unwrap();
        }
    }

    /// Whether any of the pictures that come within this time shows the secret, and whether any shows the window's own.
    /// It ends early with the capture.
    fn seen(slot: &Slot, ms: u64) -> (bool, bool, Option<String>) {
        let until = Instant::now() + Duration::from_millis(ms);
        let (mut secret, mut own) = (false, false);
        while Instant::now() < until {
            match slot.take(Duration::from_millis(20)) {
                Took::Shot(s) => {
                    let has = |c: u32| s.data.chunks_exact(4).any(|p| p[..3] == c.to_le_bytes()[..3]);
                    (secret, own) = (secret | has(SECRET), own | has(OWN));
                }
                Took::Nothing => {}
                Took::End(why) => return (secret, own, Some(why)),
            }
        }
        (secret, own, None)
    }

    fn capture(s: &Server, id: &str) -> Res<(Running, Arc<Slot>)> {
        let slot = Arc::new(Slot::default());
        watch_on(s.open(), id, false, slot.clone()).map(|r| (r.0, slot))
    }

    #[test]
    fn what_lies_over_a_window_stays_out() {
        let Some(s) = Server::start() else { return };
        let shared = Program::open(&s, (0, 0, 300, 300), OWN);
        let over = Program::open(&s, (100, 100, 100, 100), SECRET);
        let beside = Program::open(&s, (300, 0, 200, 300), SECRET);
        let (_run, slot) = capture(&s, &shared.id()).unwrap();
        assert_eq!(seen(&slot, 900), (false, true, None));
        over.place(&ConfigureWindowAux::new().x(150));
        assert!(!seen(&slot, 300).0, "what was behind it");
        // It gets larger, and doesn't draw the new part.
        shared.place(&ConfigureWindowAux::new().width(500));
        assert!(!seen(&slot, 900).0, "what is beside it");
        shared.0.c.unmap_window(shared.1).unwrap().check().unwrap();
        seen(&slot, 300);
        shared.0.c.map_window(shared.1).unwrap().check().unwrap();
        assert!(!seen(&slot, 900).0, "what took its place");
        shared.draw(OWN);
        assert_eq!(seen(&slot, 300), (false, true, None));
        drop((over, beside));
    }

    #[test]
    fn a_number_that_is_used_again_is_another_window() {
        let Some(s) = Server::start() else { return };
        let shared = Program::open(&s, (0, 0, 100, 100), OWN);
        let (id, win) = (shared.id(), shared.1);
        assert!(capture(&s, &format!("x:{win}:1")).is_err(), "it belongs to another program now");
        let (_run, slot) = capture(&s, &id).unwrap();
        assert!(seen(&slot, 300).1);
        // Minimized windows are looked at less often, so there is more time for another one.
        shared.0.c.unmap_window(win).unwrap().check().unwrap();
        seen(&slot, 100);
        drop(shared);
        std::thread::sleep(Duration::from_millis(20));
        let other = Program::open(&s, (0, 0, 100, 100), SECRET);
        assert_eq!(other.1, win, "it got another number, so this says nothing");
        assert_eq!(seen(&slot, 900), (false, false, Some("closed".into())));
    }

    #[test]
    fn a_screen_is_followed_to_its_new_place() {
        let Some(s) = Server::start() else { return };
        let (left, right) = (Program::open(&s, (0, 0, 400, 400), OWN), Program::open(&s, (400, 0, 400, 400), SECRET));
        let x = s.open();
        let names = [b"ONE", b"TWO"].map(|n| x.c.intern_atom(false, n).unwrap().reply().unwrap().atom);
        let place = |name: Atom, at: i16| {
            let m = MonitorInfo { name, x: at, width: 400, height: 400, ..Default::default() };
            x.c.randr_set_monitor(x.root, m).unwrap().check().unwrap();
        };
        place(names[0], 0);
        place(names[1], 400);
        let (_run, slot) = capture(&s, &format!("s:{}", names[0])).unwrap();
        assert_eq!(seen(&slot, 300), (false, true, None));
        for n in names {
            x.c.randr_delete_monitor(x.root, n).unwrap().check().unwrap();
        }
        assert_eq!(seen(&slot, 300), (false, false, None), "it waits while the screen is gone");
        place(names[0], 400);
        place(names[1], 0);
        right.place(&ConfigureWindowAux::new().x(0));
        left.place(&ConfigureWindowAux::new().x(400));
        left.draw(0);
        // What comes at once may still be from before the windows moved, and that is what this screen shows.
        seen(&slot, 300);
        // Both change, so that there is a new picture of either.
        right.draw(0);
        right.draw(SECRET);
        left.draw(OWN);
        assert_eq!(seen(&slot, 300), (false, true, None), "the other screen");
    }

    #[test]
    fn it_subtracts() {
        let r = |x, y, width, height| Rectangle { x, y, width, height };
        let area = |l: &[Rectangle]| l.iter().map(|r| u32::from(r.width) * u32::from(r.height)).sum::<u32>();
        assert_eq!(area(&without(r(0, 0, 10, 10), r(3, 3, 2, 2))), 96);
        assert_eq!(area(&without(r(0, 0, 10, 10), r(-5, -5, 10, 10))), 75);
        assert_eq!(area(&without(r(0, 0, 10, 10), r(10, 0, 5, 5))), 100);
        assert!(without(r(2, 2, 4, 4), r(0, 0, 10, 10)).is_empty());
    }
}
