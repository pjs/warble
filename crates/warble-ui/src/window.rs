// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Runs a program in the system's windows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle};
use winit::keyboard::{Key as Code, KeyCode, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Theme, Window, WindowAttributes, WindowId, WindowLevel};
use zeroize::Zeroizing;

use crate::blit::Blit;
use crate::clock::Clock;
use crate::color::Color;
use crate::css::Sheet;
use crate::cx::{Ask, Cx, Edge, Key, Mods, Press};
use crate::el::{El, Hole};
use crate::geom::{Point, Rect};
use crate::gpu::Gpu;
use crate::paint::Scene;
use crate::soft::Soft;
use crate::style::Cursor;
use crate::text::{Fonts, Text};
use crate::ui::{Button, Event, Ui};

/// Who draws the edge of a window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Edges {
    /// The program draws its own top bar. On a Mac the system's three buttons stay.
    #[default]
    Own,
    /// Nothing at all, for a small window that floats.
    Bare,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// Wherever the system puts it.
    Any,
    At(f32, f32),
    /// Where the `n`th window of this kind goes when they line up from the top right corner of the screen, first below each
    /// other and then in the next column. Each takes `room`, and is moved by `by` within that.
    Line {
        n: usize,
        room: (f32, f32),
        by: (f32, f32),
    },
    /// The very corner of the screen at the bottom right.
    Low,
}

/// What a window should be like.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub title: String,
    pub size: (f32, f32),
    pub min: (f32, f32),
    pub place: Place,
    pub edges: Edges,
    /// Stays above everything else.
    pub top: bool,
    /// Clicks go to whatever is behind it.
    pub through: bool,
    pub full: bool,
    pub maximized: bool,
    pub visible: bool,
    /// Takes the keyboard when it opens, and shows up among the open windows.
    pub active: bool,
    /// Doesn't even take the keyboard when it is clicked. That would take it from a game, and some let go of the screen
    /// then. Only Windows and a Mac can do that so far.
    pub aloof: bool,
    /// Lets what is behind it show through.
    pub clear: bool,
    /// Lets a blurred picture of what is behind it show through wherever nothing is drawn, the way the Mac's own windows
    /// do, either light or dark. The other systems don't have that. A window has it from the start or not at all.
    pub glass: Option<Glass>,
    /// Whether what a Mac draws on the window itself is light or dark, such as the bar that comes down over it while it
    /// fills the screen. Without it, that goes by the system.
    pub look: Option<Glass>,
    /// Keeps the window out of screenshots and recordings.
    pub hidden_from_capture: bool,
    /// Floats over everything as a picture does: 16 to 9, and drawn to the edges of the screen when it is let go near
    /// one.
    pub floats: bool,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            title: "Warble".into(),
            size: (1200.0, 800.0),
            min: (480.0, 480.0),
            place: Place::Any,
            edges: Edges::Own,
            top: false,
            through: false,
            full: false,
            maximized: false,
            visible: true,
            active: true,
            aloof: false,
            clear: false,
            glass: None,
            look: None,
            hidden_from_capture: false,
            floats: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Glass {
    Light,
    Dark,
}

#[cfg(target_os = "macos")]
impl Glass {
    fn theme(self) -> Theme {
        if self == Self::Dark { Theme::Dark } else { Theme::Light }
    }
}

impl Spec {
    /// Whether something can be seen through the parts of it where nothing is drawn.
    fn sees_through(&self) -> bool {
        self.clear || if cfg!(target_os = "macos") { self.glass.is_some() } else { cfg!(unix) }
    }
}

/// What a window is like right now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub size: (f32, f32),
    pub maximized: bool,
    pub focused: bool,
    pub full: bool,
    /// The system is set to dark.
    pub dark: bool,
    /// How many pixels wide one point is.
    pub scale: f32,
}

/// Something that was pasted and isn't text.
pub enum Pasted {
    Image { width: u32, height: u32, rgba: Vec<u8> },
    Files(Vec<PathBuf>),
}

/// What a program wants next.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Due {
    /// When to be called again, even if nothing happens until then.
    pub next: Option<f64>,
    /// The windows have to look at everything again.
    pub changed: bool,
}

/// A program with windows.
pub trait Program: Sized + 'static {
    /// What other threads can send to wake it.
    type Wake: Send + 'static;

    /// The windows that should be open, by name.
    fn windows(&self) -> Vec<(String, Spec)>;
    fn view(&mut self, window: &str, state: State) -> El<Self>;
    fn woken(&mut self, wake: Self::Wake);
    /// What time it is, before anything that happens now. The last `tick` may be a minute ago.
    fn at(&mut self, _now: f64) {}
    /// Runs after everything that happened. Does what is due, and tells when to be called again. What it asks for goes
    /// to the first window.
    fn tick(&mut self, c: &mut Cx) -> Due;
    /// The system asks a window to close.
    fn close(&mut self, window: &str);
    /// Files are held over a window. An empty list means they left again.
    fn files_over(&mut self, window: &str, files: &[PathBuf]);
    fn files_dropped(&mut self, window: &str, files: Vec<PathBuf>);
    /// Something that isn't text was pasted into the field with this `id`.
    fn pasted(&mut self, window: &str, field: &str, what: Pasted);
    /// A window is somewhere else, or as large as this. `maximized` says that it fills the screen for now.
    fn moved(&mut self, window: &str, at: (f32, f32), size: (f32, f32), maximized: bool);
    fn focused(&mut self, window: &str, on: bool);
    /// A window went out of sight without being closed, as when it was minimized, or it is back.
    fn seen(&mut self, _window: &str, _on: bool) {}
    /// The system ends the program, as when someone quits it in the Dock of a Mac. Nothing runs after this.
    fn ending(&mut self) {}
    /// The colour behind everything, seen while a window grows.
    fn back(&self, window: &str) -> Color;
    /// Where the holes in a window are, each time that it is drawn, for whatever the system shows in them. One point is
    /// this many of the system's own, which are pixels, except on a Mac.
    fn holes(&mut self, _window: &str, _on: RawWindowHandle, _holes: &[Hole], _scale: f32) {}
    /// The mouse went down in a window, and not in one of its holes.
    fn pressed(&mut self, _window: &str) {}
    /// What the desktop gave along for bringing this window to the front. It works once.
    fn token(&mut self, _window: &str) -> Option<String> {
        None
    }
    /// This link was to open in the browser, and none came up.
    fn unopened(&mut self, _url: String) {}
    /// Makes everything larger or smaller.
    fn zoom(&self) -> f32 {
        1.0
    }
    fn done(&self) -> bool;
    /// The program ends. Sets it to what the next start shows first in this window, if that is known, so that a picture of
    /// it can be made. It is asked again with the next number as long as it says yes, because what it shows may depend on
    /// the day.
    fn like_new(&mut self, _window: &str, _n: usize) -> bool {
        false
    }
    /// Here is that picture.
    fn keep(&mut self, _still: Still) {}
    /// The picture from the last time, if it is still right in a window like this one. It works once.
    fn kept(&mut self, _w: u32, _h: u32, _scale: f32, _dark: bool) -> Option<Vec<[u8; 4]>> {
        None
    }
    /// Whether it knows what to show. The first window comes up with it, so that nobody sees an empty one before.
    fn ready(&self) -> bool {
        true
    }
}

/// What a window shows, blue first.
pub struct Still {
    pub w: u32,
    pub h: u32,
    /// How large one point is.
    pub scale: f32,
    pub pixels: Vec<[u8; 4]>,
}

/// Wakes the program from another thread.
pub struct Waker<W: Send + 'static>(EventLoopProxy<Signal<W>>);

impl<W: Send + 'static> Clone for Waker<W> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<W: Send + 'static> Waker<W> {
    pub fn wake(&self, what: W) {
        let _ = self.0.send_event(Signal::Wake(what));
    }

    /// A video has a new picture. Nothing else changed, so the windows are only drawn again.
    pub fn paint(&self) {
        let _ = self.0.send_event(Signal::Paint);
    }
}

enum Signal<W> {
    Wake(W),
    Paint,
    Reader(accesskit_winit::Event),
    /// What the clipboard has, for the paste with this number.
    Got(u64, Got),
    /// Nothing opens this link.
    Unopened(String),
    /// A character that came in two halves.
    #[cfg(windows)]
    Whole(WindowId, char),
}

impl<W> From<accesskit_winit::Event> for Signal<W> {
    fn from(e: accesskit_winit::Event) -> Self {
        Self::Reader(e)
    }
}

/// What the clipboard has.
enum Got {
    Text(String),
    Other(Pasted),
    Nothing,
}

impl From<&mut arboard::Clipboard> for Got {
    fn from(c: &mut arboard::Clipboard) -> Self {
        if let Ok(files) = c.get().file_list()
            && !files.is_empty()
        {
            return Self::Other(Pasted::Files(files));
        }
        if let Ok(t) = c.get_text()
            && !t.is_empty()
        {
            return Self::Text(t);
        }
        match c.get_image() {
            Ok(i) => Self::Other(Pasted::Image {
                width: i.width as u32,
                height: i.height as u32,
                rgba: i.bytes.into_owned(),
            }),
            Err(_) => Self::Nothing,
        }
    }
}

/// How long a secret stays on the clipboard, in seconds.
const LENT: f64 = 120.0;

/// A secret that is on the clipboard.
struct Lent {
    /// Only this is kept of it, to tell whether it is still there.
    mark: u64,
    /// The count right after it was copied.
    changes: Option<isize>,
    until: f64,
}

/// How often the clipboard has changed, where the system counts that and looking at what's on it can make the system ask
/// the person about it.
fn changes() -> Option<isize> {
    #[cfg(target_os = "macos")]
    return Some(objc2_app_kit::NSPasteboard::generalPasteboard().changeCount());
    #[cfg(not(target_os = "macos"))]
    None
}

/// How long the clipboard may take, in seconds.
const PATIENCE: f64 = 8.0;

/// A window that waits for the clipboard, and what happened in it since.
struct Waits {
    window: String,
    /// Which paste this is.
    turn: u64,
    until: f64,
    then: Vec<Event>,
}

/// What a window is drawn to.
struct Surface {
    on: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

struct Pane<P> {
    window: Arc<Window>,
    /// There is none while the graphics card is gone.
    surface: Option<Surface>,
    /// How often in a row it couldn't be drawn to.
    refused: u8,
    ui: Ui<P>,
    reader: accesskit_winit::Adapter,
    spec: Spec,
    /// The smallest size it may have on the screen that it is on.
    least: (f32, f32),
    scene: Scene,
    clicks: (Instant, Point, u8, Button),
    finger: Option<crate::touch::Finger>,
    /// Where the mouse went down on something that moves the window, or pulls at this edge of it.
    pull: Option<(Point, Option<ResizeDirection>)>,
    /// Where on the screens the mouse button went down.
    #[cfg(windows)]
    grip: Option<(i32, i32)>,
    /// Where the mouse is.
    #[cfg(target_os = "macos")]
    at: PhysicalPosition<f64>,
    /// Where it took hold of the lower right corner, and how large the window was. Only a Mac leaves that to Warble.
    #[cfg(target_os = "macos")]
    stretch: Option<(PhysicalPosition<f64>, PhysicalSize<u32>)>,
    /// The edge of the window under the mouse, and whether a button went down anywhere else and is still down.
    edge: Option<ResizeDirection>,
    down: bool,
    /// Whether there were holes in it last time.
    holes: bool,
    files: Vec<PathBuf>,
    dropped: Vec<PathBuf>,
    /// Where they were let go, if the system says so.
    drop_at: Option<Point>,
    cursor: Cursor,
    focused: bool,
    covered: bool,
    /// It has no size, which is how a minimized window looks on Windows. Nothing says there that it is covered.
    flat: bool,
    shown: bool,
    /// Whether it was in full screen at the last look.
    #[cfg(target_os = "macos")]
    full: bool,
    /// It has to be drawn once more after the next time.
    #[cfg(target_os = "macos")]
    twice: bool,
    typing: bool,
    /// Where the system was told that the caret is, for the window of an input method.
    caret: Option<[f32; 4]>,
    /// It has to hear of that again, although nothing changed.
    nudge: bool,
    /// Whether an input method is at a word that isn't done.
    composes: bool,
    /// The window's list of what is on it is behind.
    untold: bool,
    /// Where everything was when it was last told.
    places: crate::a11y::Places,
    /// When it has come to rest after it was moved or resized.
    rests: Option<f64>,
    /// The display scale has changed since.
    rescaled: bool,
    /// The size it was given because the screen has no room for more, and the one it had.
    shrunk: Option<((f32, f32), (f32, f32))>,
    /// When a window comes into sight that is already open. If that is never, it does so with its first picture.
    #[cfg(windows)]
    veiled: Option<f64>,
    /// Since when it waits to be drawn.
    waits: Option<Instant>,
    clock: Clock,
    /// When it is drawn next, if that can't be at once.
    later: Option<f64>,
    /// When it was drawn last.
    drew: Instant,
    #[cfg(target_os = "macos")]
    blur: Option<Blur>,
}

impl<P> Pane<P> {
    /// Whether what moves in it is worth drawing.
    fn in_sight(&self) -> bool {
        self.spec.visible && !self.covered && !self.flat
    }

    /// Tells screen readers, magnifiers and the like what is in it and where, if there are any.
    fn tell(&mut self, scale: f64) {
        self.untold = false;
        self.places.told(self.ui.places());
        let (ui, title) = (&self.ui, &self.spec.title);
        self.reader.update_if_active(|| ui.told(title, scale));
    }

    /// What nobody can see is drawn when it is back in sight. The first picture is an exception, because a window only
    /// comes into sight with it.
    fn draw_soon(&mut self) {
        if !self.spec.visible || self.shown && !self.in_sight() {
            return;
        }
        self.waits.get_or_insert_with(Instant::now);
        self.window.request_redraw();
    }
}

/// How many pictures the screen shows that the window is on, in a thousand seconds.
fn rate(w: &Window) -> Option<u32> {
    w.current_monitor().or_else(|| w.primary_monitor())?.refresh_rate_millihertz()
}

/// Where the `n`th window goes that takes this much room, on a screen of this size. Once the screen is full, they start over
/// with a small step to the side, so that none hides another.
fn in_line(n: usize, (w, h): (f32, f32), screen: (f32, f32)) -> (f32, f32) {
    const TOP: f32 = 92.0;
    const SIDE: f32 = 16.0;
    let rows = (((screen.1 - TOP - BAR) / h) as usize).max(1);
    let columns = (((screen.0 - SIDE) / w) as usize).max(1);
    let (lap, n) = (n / (rows * columns), n % (rows * columns));
    let step = lap as f32 * 32.0;
    (screen.0 - SIDE - (n / rows + 1) as f32 * w - step, TOP + (n % rows) as f32 * h + step)
}

/// How much of the screen two boxes share.
fn shared(a: &Rect, b: &Rect) -> f32 {
    let both = a.cross(b);
    both.w * both.h
}

/// The free place on the screen that is closest to where a window should be. It may lie over a part of another one, as
/// someone may want it that way, but not over most of it.
fn beside(own: Rect, others: &[Rect], screen: Rect) -> Rect {
    const GAP: f32 = 14.0;
    let hides = |r: &Rect| others.iter().any(|o| shared(r, o) > 0.5 * (r.w * r.h).min(o.w * o.h));
    if !hides(&own) {
        return own;
    }
    let is_free = |r: &Rect| {
        let inside = r.x >= screen.x && r.y >= screen.y && r.right() <= screen.right() && r.bottom() <= screen.bottom();
        inside && others.iter().all(|o| shared(r, o) == 0.0)
    };
    let around = others.iter().flat_map(|o| {
        let (xs, ys) = ([o.x - GAP - own.w, o.right() + GAP], [o.y - GAP - own.h, o.bottom() + GAP]);
        let sides = xs.into_iter().flat_map(move |x| [own.y, o.y].map(|y| (x, y)));
        sides.chain(ys.into_iter().flat_map(move |y| [own.x, o.x].map(|x| (x, y))))
    });
    let far = |r: &Rect| (r.x - own.x).hypot(r.y - own.y);
    let free = around.map(|(x, y)| Rect::new(x, y, own.w, own.h)).filter(is_free);
    free.min_by(|a, b| far(a).total_cmp(&far(b))).unwrap_or_else(|| {
        // There is no room left, so at least none lies exactly on another one.
        let mut r = own;
        while others.iter().any(|o| (o.x - r.x).abs() < 20.0 && (o.y - r.y).abs() < 20.0) {
            (r.x, r.y) = (r.x + 28.0, r.y + 28.0);
        }
        r
    })
}

/// The system's own window.
#[cfg(target_os = "macos")]
fn mac(w: &Window) -> Option<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    let RawWindowHandle::AppKit(h) = w.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: the view lives as long as its window, which is borrowed here.
    unsafe { h.ns_view.cast::<objc2_app_kit::NSView>().as_ref() }.window()
}

/// Gives a window another size, in pixels. Its upper left corner stays where it is.
#[cfg(target_os = "macos")]
fn stretch(w: &Window, (width, height): (f64, f64), min: (f32, f32)) {
    let Some(n) = mac(w) else { return };
    let k = w.scale_factor();
    let mut f = n.frame();
    let top = f.origin.y + f.size.height;
    f.size.width = (width / k).max(f64::from(min.0));
    f.size.height = (height / k).max(f64::from(min.1));
    f.origin.y = top - f.size.height;
    n.setFrame_display(f, true);
}

/// Whether a window is as large as the screen lets it be.
fn is_max(w: &Window) -> bool {
    // A Mac only knows it of a window with a bar at the top. For any other, winit would give it one for a moment, and the
    // window would be drawn again each time, without end.
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSWindowStyleMask as Mask;
        if !mac(w).is_some_and(|n| n.styleMask().contains(Mask::Titled | Mask::Resizable)) {
            return false;
        }
    }
    w.is_maximized()
}

/// What fills the screen has neither round corners nor an edge, or the desktop would shine through there. What lets the
/// desktop show through draws its own.
#[cfg(windows)]
fn fill_corners(w: &Window, full: bool, clear: bool) {
    use winit::platform::windows::{Color, CornerPreference, WindowExtWindows};
    let plain = full || clear;
    w.set_corner_preference(if plain { CornerPreference::DoNotRound } else { CornerPreference::Round });
    w.set_border_color((!plain).then_some(Color::SYSTEM_DEFAULT));
    w.set_undecorated_shadow(!plain);
}

/// Keeps a window from taking the keyboard when it is clicked.
#[cfg(windows)]
fn stay_aloof(w: &Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOACTIVATE,
    };
    let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
    let of = HWND(h.hwnd.get() as *mut std::ffi::c_void);
    // SAFETY: the window is open, and only one more bit of its style is set.
    unsafe {
        let style = GetWindowLongPtrW(of, GWL_EXSTYLE);
        SetWindowLongPtrW(of, GWL_EXSTYLE, style | WS_EX_NOACTIVATE.0 as isize);
    }
}

/// Whether a window fills the screen.
fn is_full(w: &Window) -> bool {
    // What winit remembers can be wrong after someone went in and out quickly, so the window itself says it.
    #[cfg(target_os = "macos")]
    if let Some(n) = mac(w) {
        return n.styleMask().contains(objc2_app_kit::NSWindowStyleMask::FullScreen);
    }
    w.fullscreen().is_some()
}

/// In full screen, the system's bar would cover the top of what Warble draws on newer systems.
#[cfg(target_os = "macos")]
fn hide_bar_when_full(w: &Window) {
    let shown = !is_full(w);
    if let Some(bar) = mac(w).and_then(|n| n.toolbar()).filter(|b| b.isVisible() != shown) {
        bar.setVisible(shown);
    }
}

#[cfg(target_os = "macos")]
objc2::define_class!(
    // SAFETY: NSVisualEffectView may have subclasses, and this one has nothing to drop.
    #[unsafe(super(objc2_app_kit::NSVisualEffectView))]
    #[thread_kind = objc2::MainThreadOnly]
    struct Backdrop;

    impl Backdrop {
        /// Clicks are for the window, never for what lies below it.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _: objc2_foundation::NSPoint) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
            None
        }
    }
);

/// The blurred picture of what is behind a window. It lies below everything that Warble draws.
#[cfg(target_os = "macos")]
struct Blur(objc2::rc::Retained<Backdrop>);

#[cfg(target_os = "macos")]
impl Blur {
    fn new(w: &Window, look: Glass) -> Option<Self> {
        use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
        use objc2_app_kit::{
            NSAutoresizingMaskOptions, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSWindowOrderingMode,
        };
        let main = MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(h) = w.window_handle().ok()?.as_raw() else { return None };
        // SAFETY: the view lives as long as its window, which is borrowed here.
        let view = unsafe { h.ns_view.cast::<NSView>().as_ref() };
        // SAFETY: this is how a view is made, and the class adds nothing that has to be set.
        let blur: objc2::rc::Retained<Backdrop> =
            unsafe { msg_send![Backdrop::alloc(main), initWithFrame: view.bounds()] };
        // The material for sidebars lets less through than the design asks for.
        blur.setMaterial(NSVisualEffectMaterial::Popover);
        blur.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        blur.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // Warble draws on a layer of the view itself, which would be below all views in it.
        blur.setWantsLayer(true);
        blur.layer()?.setZPosition(-1.0);
        view.addSubview_positioned_relativeTo(&blur, NSWindowOrderingMode::Below, None);
        let blur = Self(blur);
        blur.set(look);
        Some(blur)
    }

    /// Warble can be dark while the system is light, and the other way round.
    fn set(&self, look: Glass) {
        use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua};
        // SAFETY: both names are constants of the system.
        let name = unsafe { if look == Glass::Dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
        self.0.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    }
}

/// Moves the system's three buttons to the height that Warble's own bar keeps for them, which counts from the top of the
/// window. The system puts them back whenever it lays out its bar, such as when the window changes its size.
#[cfg(target_os = "macos")]
fn level_buttons(w: &Window, middle: f64) {
    use objc2_app_kit::NSWindowButton;
    // In full screen they belong to a bar that comes down from the top.
    let Some(n) = mac(w).filter(|_| !is_full(w)) else { return };
    for b in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
        let Some(b) = n.standardWindowButton(b) else { continue };
        // SAFETY: it is only used here, while the window has it.
        let Some(over) = (unsafe { b.superview() }) else { continue };
        let at = b.convertRect_toView(b.bounds(), None);
        let down = middle - (n.frame().size.height - at.origin.y - at.size.height / 2.0);
        if down.abs() >= 0.5 {
            let mut to = b.frame().origin;
            to.y += if over.isFlipped() { down } else { -down };
            b.setFrameOrigin(to);
        }
    }
}

/// Makes the system's bar at the top about as tall as Warble's own, so that its three buttons have room there.
#[cfg(target_os = "macos")]
fn tall_bar(w: &Window) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSToolbar, NSWindowToolbarStyle};
    if let (Some(main), Some(n)) = (MainThreadMarker::new(), mac(w)) {
        n.setToolbar(Some(&NSToolbar::new(main)));
        n.setToolbarStyle(NSWindowToolbarStyle::Unified);
    }
}

/// On Wayland a window comes to the front only with a token, which the desktop gives to whatever the person clicked.
#[cfg(all(unix, not(target_os = "macos")))]
fn to_front(w: &Window, token: &str) -> Result<(), Box<dyn std::error::Error>> {
    use wayland_backend::client::{Backend, ObjectId};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_registry::WlRegistry, wl_surface::WlSurface};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
    use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

    struct Nothing;
    impl Dispatch<WlRegistry, GlobalListContents> for Nothing {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    wayland_client::delegate_noop!(Nothing: ignore XdgActivationV1);

    let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) =
        (w.display_handle()?.as_raw(), w.window_handle()?.as_raw())
    else {
        return Ok(());
    };
    // SAFETY: both belong to the window, which is borrowed until this is over.
    let (all, surface) = unsafe {
        let all = Connection::from_backend(Backend::from_foreign_display(d.display.as_ptr().cast()));
        (all, ObjectId::from_ptr(WlSurface::interface(), s.surface.as_ptr().cast())?)
    };
    let surface = WlSurface::from_id(&all, surface)?;
    let (globals, queue) = registry_queue_init::<Nothing>(&all)?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ())?;
    activation.activate(token.to_owned(), &surface);
    activation.destroy();
    all.flush()?;
    Ok(())
}

/// How near to an edge of the screen a floating window has to be, and how far from it that it ends up.
const NEAR: f32 = 56.0;
const GAP: f32 = 16.0;

/// How much of the screen the system may need for itself, such as for the taskbar.
const BAR: f32 = 48.0;

/// The smallest size a window may have on a screen this large. It never has to be larger than the room there.
fn least(min: (f32, f32), screen: Option<LogicalSize<f32>>) -> (f32, f32) {
    screen.filter(|s| s.width > 0.0 && s.height > BAR).map_or(min, |s| (min.0.min(s.width), min.1.min(s.height - BAR)))
}

/// How large the screen is that a window is on.
fn screen_of(w: &Window) -> Option<LogicalSize<f32>> {
    w.current_monitor().map(|m| m.size().to_logical(m.scale_factor()))
}

/// How long a window may wait to be drawn before it goes ahead of the others.
const LATE: Duration = Duration::from_millis(80);

/// Where a window of this width goes that was let go at `x`, between `from` and `to`.
fn snap(x: f32, w: f32, from: f32, to: f32) -> f32 {
    if x < from + NEAR {
        from + GAP
    } else if x + w > to - NEAR {
        to - w - GAP
    } else {
        x
    }
}

/// What the system knows about the app that the windows belong to.
pub struct About {
    /// Its id, such as `org.example.app`.
    pub id: &'static str,
    /// Its short name, as in the name of its desktop file.
    pub name: &'static str,
    pub icon: Option<image::RgbaImage>,
}

/// How long the first window waits for the program to be [ready](Program::ready), and for the system's fonts if something
/// in it needs them, in seconds.
const EMPTY: f64 = 0.5;

/// The same while the picture from the last time is there. What comes next would be emptier than that.
const STILL: f64 = 3.0;

/// Whether the processor draws the first pictures. A Mac opens its graphics card in less time than it takes to show a
/// window, and the others need up to half a second for that.
const SOFT: bool = !cfg!(target_os = "macos");

/// What takes a while and doesn't depend on the program: finding the system's fonts, and opening the graphics card. Each
/// happens on a thread of its own.
pub struct Ahead {
    since: Instant,
    fonts: Option<Receiver<Fonts>>,
    gpu: Option<JoinHandle<Option<Gpu>>>,
}

/// A graphics card, and what a window is drawn to with it. The window has to go last.
type Card = (Gpu, Surface, Arc<Window>);

/// Which window it is, for another thread. winit only tells its own.
struct Number(RawWindowHandle);

// SAFETY: this is only the number of a window and of the connection to the desktop, and any thread may draw through them.
unsafe impl Send for Number {}

/// Opens a graphics card that can draw to this window.
fn card(window: &Arc<Window>, spec: &Spec, at: &Number, with: wgpu::InstanceDescriptor) -> Option<Card> {
    let ready = |gpu: Gpu| {
        // The desktop is already known to the instance, except on Windows, where it is always the same one.
        #[cfg(windows)]
        let desktop = Some(winit::raw_window_handle::WindowsDisplayHandle::new().into());
        #[cfg(not(windows))]
        let desktop = None;
        let to = wgpu::SurfaceTargetUnsafe::RawHandle { raw_display_handle: desktop, raw_window_handle: at.0 };
        // SAFETY: the window is open, and it closes only after what it is drawn to is gone.
        let on = unsafe { gpu.instance.create_surface_unsafe(to) }.ok()?;
        let config =
            gpu.adapter.is_surface_supported(&on).then(|| configured(&gpu, &on, window, spec, false).ok())??;
        Some((gpu, Surface { on, config }, window.clone()))
    };
    // Windows takes long to go through every way to draw, and nearly every card has this one. The others are only looked at
    // when it leads to no card.
    let quick = || {
        let d = wgpu::InstanceDescriptor::new_without_display_handle();
        Gpu::ahead(instance(d, wgpu::Backends::VULKAN)).ok().filter(|g| !g.is_weak()).and_then(ready)
    };
    let any = || Gpu::ahead(instance(with, ALL)).inspect_err(|e| log::info!("{e}")).ok().and_then(ready);
    cfg!(windows).then(quick).flatten().or_else(any)
}

impl Ahead {
    pub fn start() -> Self {
        let (to, fonts) = std::sync::mpsc::channel();
        let find = move || drop(to.send(Fonts::find(true)));
        let found = std::thread::Builder::new().name("fonts".into()).spawn(find);
        let mut all = Self { since: Instant::now(), fonts: found.is_ok().then_some(fonts), gpu: None };
        if !SOFT {
            let with = wgpu::InstanceDescriptor::new_without_display_handle();
            let open = || Gpu::ahead(instance(with, ALL)).inspect_err(|e| log::info!("{e}")).ok();
            all.gpu = std::thread::Builder::new().name("graphics".into()).spawn(open).ok();
        }
        all
    }
}

/// What one picture took, in milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct Took {
    /// When the work on it began, in seconds, and the time that it shows.
    pub began: f64,
    pub shows: f64,
    /// The work of the processor, from what came in to the handing over.
    pub work: f64,
    /// How long the screen wasn't ready to take it.
    pub wait: f64,
}

/// Drives the first window in place of a person, and notes what every picture took.
pub trait Probe<P> {
    /// What happens before the next picture, or nothing once it's done.
    fn before(&mut self, program: &mut P, ui: &mut Ui<P>, now: f64, rate: f64) -> Option<Vec<Event>>;
    fn after(&mut self, took: Took);
    /// The graphics card has finished a picture, so many milliseconds after the work on it began.
    fn done(&mut self, after: f64);
    /// Whether to go on without waiting for the screen.
    fn free(&self) -> bool;
}

/// A probe, and the pictures that the graphics card has finished since the last look.
struct Probing<P> {
    by: Box<dyn Probe<P>>,
    done: Arc<Mutex<Vec<f64>>>,
    over: bool,
}

struct Runner<P: Program> {
    probe: Option<Probing<P>>,
    program: P,
    sheet: Rc<Sheet>,
    text: Rc<RefCell<Text>>,
    ahead: Ahead,
    /// Draws until the graphics card is there, which is on its way to the window with this name.
    soft: Option<Soft>,
    blit: Blit,
    card: Option<(String, Receiver<Option<Card>>)>,
    /// The first window isn't there yet.
    begins: bool,
    /// The picture from the last time, while it stands in for the first one.
    still: Option<Vec<[u8; 4]>>,
    /// What someone did with that picture. It counts once there is something behind it.
    early: Vec<(WindowId, WindowEvent)>,
    /// Nothing has been drawn yet, not even to [warm up](Self::warm_up).
    cool: bool,
    display: Option<OwnedDisplayHandle>,
    instance: Option<wgpu::Instance>,
    gpu: Option<Gpu>,
    /// When the graphics card was lost in the last two minutes, and when to open one again.
    losses: Vec<Instant>,
    again: Option<f64>,
    /// The window that gets the keyboard once it is there.
    raise: Option<String>,
    /// The color that Windows shows where nothing has been drawn yet.
    #[cfg(windows)]
    ground: Option<Color>,
    /// There was a card, so it isn't normal that the processor draws. How long to wait before looking for it again.
    strong: bool,
    patience: f64,
    panes: HashMap<String, Pane<P>>,
    proxy: EventLoopProxy<Signal<P::Wake>>,
    clipboard: Option<arboard::Clipboard>,
    lent: Option<Lent>,
    marks: RandomState,
    waits: Option<Waits>,
    pastes: u64,
    start: Instant,
    due: Option<f64>,
    /// When it last looked whether the windows are behind a game.
    #[cfg(windows)]
    peeked: f64,
    /// The window that had the keyboard before another one filled the screen.
    under: Option<String>,
    icon: Option<winit::window::Icon>,
    /// What the desktop knows the windows by.
    #[cfg(all(unix, not(target_os = "macos")))]
    names: (&'static str, &'static str),
    failed: Option<String>,
}

/// Opens the windows and runs until the program is done, then gives it back. `make` gets the way to wake it from other
/// threads.
pub fn run<P: Program>(
    sheet: Rc<Sheet>,
    about: About,
    ahead: Ahead,
    make: impl FnOnce(Waker<P::Wake>) -> P,
) -> Result<P, String> {
    run_with(sheet, about, ahead, make, None)
}

/// What the desktop finds the desktop file by, and with it the icon. On Wayland that is the name of the file, which the window
/// switcher of KDE insists on. On X11 it is what the file says in `StartupWMClass`. winit keeps only one for both.
#[cfg(all(unix, not(target_os = "macos")))]
fn class<T>(events: &EventLoop<T>, about: &About) -> &'static str {
    use winit::platform::wayland::EventLoopExtWayland;
    if events.is_wayland() { about.id } else { about.name }
}

/// The same with someone who drives it and watches, for measuring.
pub fn run_with<P: Program>(
    sheet: Rc<Sheet>,
    about: About,
    ahead: Ahead,
    make: impl FnOnce(Waker<P::Wake>) -> P,
    probe: Option<Box<dyn Probe<P>>>,
) -> Result<P, String> {
    let mut builder = EventLoop::<Signal<P::Wake>>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_default_menu(false);
    }
    #[cfg(windows)]
    let wakes = wholes(&mut builder);
    // winit stops the whole program where one of the libraries for the keyboard is missing, and nobody would hear why.
    let events = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| builder.build()))
        .map_err(|_| "no windows can be opened: a library such as libxkbcommon-x11 is missing".to_owned())?
        .map_err(|e| format!("no windows can be opened: {e}"))?;
    let proxy = events.create_proxy();
    #[cfg(windows)]
    let _ = wakes.set(proxy.clone());
    #[cfg(all(unix, not(target_os = "macos")))]
    let names = (class(&events, &about), about.name);
    let icon = about.icon.and_then(|i| {
        let (w, h) = i.dimensions();
        winit::window::Icon::from_rgba(i.into_raw(), w, h).ok()
    });
    let mut runner = Runner {
        probe: probe.map(|by| Probing { by, done: Arc::default(), over: false }),
        program: make(Waker(proxy.clone())),
        sheet,
        text: Rc::new(RefCell::new(Text::new(ahead.fonts.is_none()))),
        ahead,
        soft: SOFT.then(Soft::default),
        blit: Blit::default(),
        card: None,
        begins: true,
        still: None,
        early: Vec::new(),
        cool: true,
        display: None,
        instance: None,
        gpu: None,
        losses: Vec::new(),
        again: None,
        raise: None,
        #[cfg(windows)]
        ground: None,
        strong: false,
        patience: 30.0,
        panes: HashMap::new(),
        proxy,
        clipboard: None,
        lent: None,
        marks: RandomState::new(),
        waits: None,
        pastes: 0,
        start: Instant::now(),
        due: None,
        #[cfg(windows)]
        peeked: 0.0,
        under: None,
        icon,
        #[cfg(all(unix, not(target_os = "macos")))]
        names,
        failed: None,
    };
    events.run_app(&mut runner).map_err(|e| e.to_string())?;
    match runner.failed {
        None => Ok(runner.program),
        Some(e) => Err(e),
    }
}

/// Lets a graphics card draw to a window.
fn configured(
    gpu: &Gpu,
    on: &wgpu::Surface<'_>,
    window: &Window,
    spec: &Spec,
    // Whether to go on without waiting for the screen.
    free: bool,
) -> Result<wgpu::SurfaceConfiguration, String> {
    let caps = on.get_capabilities(&gpu.adapter);
    // Colours are mixed the way a browser mixes them, so the surface must not convert anything.
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
        .or_else(|| caps.formats.first().copied())
        .ok_or("the window can't be drawn to")?;
    let clear = [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied];
    let alpha = clear.into_iter().find(|m| spec.sees_through() && caps.alpha_modes.contains(m));
    let size = window.inner_size();
    let plain = format.remove_srgb_suffix();
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: Default::default(),
        width: size.width.max(1),
        height: size.height.max(1),
        present_mode: if free { wgpu::PresentMode::AutoNoVsync } else { wgpu::PresentMode::AutoVsync },
        desired_maximum_frame_latency: 2,
        alpha_mode: alpha.unwrap_or(wgpu::CompositeAlphaMode::Auto),
        view_formats: if plain == format { vec![] } else { vec![plain] },
    };
    on.configure(&gpu.device, &config);
    Ok(config)
}

/// Every way to draw that could lead to a graphics card.
const ALL: wgpu::Backends = wgpu::Backends::PRIMARY.union(wgpu::Backends::GL);

fn instance(mut d: wgpu::InstanceDescriptor, ways: wgpu::Backends) -> wgpu::Instance {
    d.backends = ways;
    // Without this, DirectX draws black where a window is see-through.
    d.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    wgpu::Instance::new(d.with_env())
}

fn cursor(c: Cursor) -> CursorIcon {
    match c {
        Cursor::Default => CursorIcon::Default,
        Cursor::Pointer => CursorIcon::Pointer,
        Cursor::Text => CursorIcon::Text,
        Cursor::ColResize => CursorIcon::ColResize,
        Cursor::NsResize => CursorIcon::NsResize,
        Cursor::EwResize => CursorIcon::EwResize,
        Cursor::NwseResize => CursorIcon::NwseResize,
        Cursor::NeswResize => CursorIcon::NeswResize,
        Cursor::Grab => CursorIcon::Grab,
        Cursor::NotAllowed => CursorIcon::NotAllowed,
        Cursor::None => CursorIcon::Default,
    }
}

/// Keeps a window out of sight although it is open. Windows takes a moment to leave a new one out of what others capture,
/// and shows it on its way to its place.
#[cfg(windows)]
fn veil(w: &Window, on: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
    let on = windows::core::BOOL::from(on);
    // SAFETY: the window is open, and the value lives until the call returns.
    let r = unsafe {
        let to = HWND(h.hwnd.get() as *mut std::ffi::c_void);
        DwmSetWindowAttribute(to, DWMWA_CLOAK, (&raw const on).cast(), size_of_val(&on) as u32)
    };
    if let Err(e) = r {
        log::warn!("a window can't be kept out of sight: {e}");
    }
}

/// What a key types before it does its own work, and what it types otherwise. An accent key waits for a letter. If Enter
/// or Backspace comes instead, Windows gives out the accent together with that.
fn parts(text: &str) -> (String, Option<String>) {
    match text.find(char::is_control) {
        Some(at) => (text[..at].to_owned(), None),
        None => (String::new(), Some(text.to_owned())),
    }
}

/// Puts together what programs that type for people send in halves, as Windows has two for each emoji.
#[derive(Default)]
#[cfg(any(windows, test))]
struct Halves(Option<u16>);

#[cfg(any(windows, test))]
impl Halves {
    /// Takes the next half, or anything else that was typed. If `more` follows right away as part of the same key, winit
    /// puts that together by itself.
    fn take(&mut self, unit: u32, more: bool) -> Option<char> {
        let was = self.0.take();
        let unit = u16::try_from(unit).ok()?;
        match unit {
            0xd800..=0xdbff => self.0 = (!more).then_some(unit),
            0xdc00..=0xdfff => return char::decode_utf16([was?, unit]).next()?.ok(),
            _ => {}
        }
        None
    }
}

/// Listens for characters that come in two halves, each as a key of its own. winit throws those away. They are sent the
/// way that this gives back, once there is one.
#[cfg(windows)]
fn wholes<W: Send + 'static>(
    builder: &mut winit::event_loop::EventLoopBuilder<Signal<W>>,
) -> Rc<std::cell::OnceCell<EventLoopProxy<Signal<W>>>> {
    use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW, WM_CHAR, WM_KEYFIRST, WM_KEYLAST};
    use winit::platform::windows::EventLoopBuilderExtWindows;

    let way = Rc::new(std::cell::OnceCell::<EventLoopProxy<Signal<W>>>::new());
    let (to, mut halves) = (way.clone(), Halves::default());
    builder.with_msg_hook(move |m| {
        // SAFETY: winit gives out the message that it is about to pass on.
        let m = unsafe { &*m.cast::<MSG>() };
        if m.message == WM_CHAR {
            let mut next = MSG::default();
            // SAFETY: it only looks at what comes next, and `next` outlives the call.
            let more = unsafe { PeekMessageW(&raw mut next, Some(m.hwnd), WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE) };
            let more = more.as_bool() && next.message == WM_CHAR;
            if let (Some(c), Some(to)) = (halves.take(m.wParam.0 as u32, more), to.get()) {
                let _ = to.send_event(Signal::Whole(WindowId::from(m.hwnd.0 as u64), c));
            }
        }
        false
    });
    way
}

/// Asks for what only counts once a window can be seen. On X11, whoever manages the windows doesn't hear of it before.
fn in_sight(w: &Window, spec: &Spec) {
    if cfg!(all(unix, not(target_os = "macos"))) && spec.top {
        w.set_window_level(WindowLevel::AlwaysOnTop);
    }
    #[cfg(windows)]
    if spec.aloof {
        stay_aloof(w);
    }
}

/// Whether this comes from someone's hands, and not from the system.
fn is_done_by_someone(e: &WindowEvent) -> bool {
    use WindowEvent as E;
    matches!(
        e,
        E::KeyboardInput { .. }
            | E::ModifiersChanged(_)
            | E::Ime(_)
            | E::MouseInput { .. }
            | E::MouseWheel { .. }
            | E::CursorMoved { .. }
            | E::CursorEntered { .. }
            | E::CursorLeft { .. }
            | E::Touch(_)
            | E::HoveredFile(_)
            | E::HoveredFileCancelled
            | E::DroppedFile(_)
    )
}

/// Puts a window in front of the others and gives it the keyboard.
fn to_top(w: &Window) {
    w.focus_window();
    // One that has the keyboard already still lies behind another one that has just stopped to stay above everything.
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
        let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
        let of = HWND(h.hwnd.get() as *mut std::ffi::c_void);
        // SAFETY: the window is open.
        let r = unsafe { SetWindowPos(of, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        if let Err(e) = r {
            log::warn!("a window can't be put in front: {e}");
        }
    }
}

/// Where the mouse was when it did what Windows is just telling of, in the pixels of the window. A program can put it
/// somewhere and click at once, as those that control a computer from afar do. Windows then tells of the click before it
/// tells of the way there.
#[cfg(windows)]
fn mouse_at(w: &Window) -> Option<PhysicalPosition<f64>> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::GetMessagePos;
    let RawWindowHandle::Win32(h) = w.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: the window is open, and the point is only written to.
    unsafe {
        let at = GetMessagePos();
        // Two signed halves, because a screen can lie to the left of the first one.
        let mut p = POINT { x: i32::from(at as u16 as i16), y: i32::from((at >> 16) as u16 as i16) };
        let known = ScreenToClient(HWND(h.hwnd.get() as *mut std::ffi::c_void), &raw mut p).as_bool();
        known.then(|| PhysicalPosition::new(f64::from(p.x), f64::from(p.y)))
    }
}

/// Where the mouse is right now, in the pixels of the window. While something is dragged, no event says so.
#[cfg(windows)]
fn mouse_now(w: &Window) -> Option<PhysicalPosition<f64>> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    let RawWindowHandle::Win32(h) = w.window_handle().ok()?.as_raw() else { return None };
    let (x, y) = on_screen(false)?;
    let mut p = POINT { x, y };
    // SAFETY: the window is open, and the point is only written to.
    let known = unsafe { ScreenToClient(HWND(h.hwnd.get() as *mut std::ffi::c_void), &raw mut p) }.as_bool();
    known.then(|| PhysicalPosition::new(f64::from(p.x), f64::from(p.y)))
}

#[cfg(target_os = "macos")]
fn mouse_now(w: &Window) -> Option<PhysicalPosition<f64>> {
    let n = mac(w)?;
    let (at, high) = (n.mouseLocationOutsideOfEventStream(), n.contentView()?.frame().size.height);
    // A Mac counts from the bottom.
    Some(LogicalPosition::new(at.x, high - at.y).to_physical(w.scale_factor()))
}

/// Wayland doesn't say it, but there nothing is dropped either.
#[cfg(all(unix, not(target_os = "macos")))]
fn mouse_now(w: &Window) -> Option<PhysicalPosition<f64>> {
    use x11rb::protocol::xproto::ConnectionExt;
    let id = match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok()?,
        RawWindowHandle::Xcb(h) => h.window.get(),
        _ => return None,
    };
    let (x, _) = x11rb::connect(None).ok()?;
    let p = x.query_pointer(id).ok()?.reply().ok().filter(|p| p.same_screen)?;
    Some(PhysicalPosition::new(f64::from(p.win_x), f64::from(p.win_y)))
}

/// Where on the screens the mouse is, or where it was when it did what Windows is just telling of.
#[cfg(windows)]
fn on_screen(then: bool) -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetMessagePos};
    let mut p = POINT::default();
    // SAFETY: plain questions, and the point is only written to.
    unsafe {
        if then {
            let at = GetMessagePos();
            return Some((i32::from(at as u16 as i16), i32::from((at >> 16) as u16 as i16)));
        }
        GetCursorPos(&raw mut p).ok()?;
    }
    Some((p.x, p.y))
}

/// Brings a window, or the edge that someone pulls at, along to where the mouse is by now. Windows moves it from there on,
/// and a quick hand has gone a long way since it took hold at `from`.
#[cfg(windows)]
fn catch_up(w: &Window, from: (i32, i32), edge: Option<ResizeDirection>, min: (f32, f32)) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    let Some(to) = on_screen(false).filter(|t| *t != from && !is_max(w) && !is_full(w)) else { return };
    let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
    let h = HWND(h.hwnd.get() as *mut std::ffi::c_void);
    let mut r = RECT::default();
    // SAFETY: the window is open, and the rectangle is only written to.
    if unsafe { GetWindowRect(h, &raw mut r) }.is_err() {
        return;
    }
    let k = w.scale_factor() as f32;
    let least = ((min.0 * k).ceil() as i32, (min.1 * k).ceil() as i32);
    let r = pulled((r.left, r.top, r.right, r.bottom), (to.0 - from.0, to.1 - from.1), edge, least);
    let how = SWP_NOACTIVATE | SWP_NOZORDER;
    // SAFETY: the window is open.
    let _ = unsafe { SetWindowPos(h, None, r.0, r.1, r.2 - r.0, r.3 - r.1, how) };
}

/// Where the sides of a window are, left, top, right and bottom, once it or one of its edges was pulled this far.
#[cfg(any(windows, test))]
fn pulled(
    r: (i32, i32, i32, i32),
    by: (i32, i32),
    edge: Option<ResizeDirection>,
    least: (i32, i32),
) -> (i32, i32, i32, i32) {
    use ResizeDirection::*;
    let Some(e) = edge else { return (r.0 + by.0, r.1 + by.1, r.2 + by.0, r.3 + by.1) };
    let left = if matches!(e, West | NorthWest | SouthWest) { (r.0 + by.0).min(r.2 - least.0) } else { r.0 };
    let top = if matches!(e, North | NorthWest | NorthEast) { (r.1 + by.1).min(r.3 - least.1) } else { r.1 };
    let right = if matches!(e, East | NorthEast | SouthEast) { (r.2 + by.0).max(r.0 + least.0) } else { r.2 };
    let bottom = if matches!(e, South | SouthWest | SouthEast) { (r.3 + by.1).max(r.1 + least.1) } else { r.3 };
    (left, top, right, bottom)
}

/// Gives Windows the color for what it shows where nothing has been drawn yet, as beside a window that is just growing.
/// It would be black otherwise.
#[cfg(windows)]
fn set_ground(w: &Window, c: Color) {
    use windows::Win32::Foundation::{COLORREF, HWND};
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{GCLP_HBRBACKGROUND, SetClassLongPtrW};
    let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
    let part = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    // SAFETY: the window is open. Its class owns the new brush from now on, and nothing uses the old one any more.
    unsafe {
        let brush = CreateSolidBrush(COLORREF(part(c.r) | part(c.g) << 8 | part(c.b) << 16));
        let was = SetClassLongPtrW(HWND(h.hwnd.get() as *mut std::ffi::c_void), GCLP_HBRBACKGROUND, brush.0 as isize);
        if was != 0 {
            let _ = DeleteObject(HGDIOBJ(was as *mut std::ffi::c_void));
        }
    }
}

/// Whether a window of another program has the whole screen to itself that this window is on, as a game does. Windows
/// doesn't tell a window that nobody can see it any more.
#[cfg(windows)]
fn is_behind(w: &Window) -> bool {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, WS_CAPTION, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    };
    let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return false };
    let mut r = RECT::default();
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..MONITORINFO::default() };
    let mut program = 0;
    // SAFETY: a window that is gone makes these fail, and everything they write to is ours.
    unsafe {
        let front = GetForegroundWindow();
        GetWindowThreadProcessId(front, Some(&raw mut program));
        let screen = MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST);
        let ours = MonitorFromWindow(HWND(h.hwnd.get() as *mut std::ffi::c_void), MONITOR_DEFAULTTONEAREST);
        // The desktop has the size of the screen as well, and so have some windows that one can see through.
        if program == std::process::id()
            || screen != ours
            || front == GetShellWindow()
            || GetWindowLongW(front, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0
            || GetWindowLongW(front, GWL_EXSTYLE) as u32 & (WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0) != 0
            || GetWindowRect(front, &raw mut r).is_err()
            || !GetMonitorInfoW(screen, &raw mut m).as_bool()
        {
            return false;
        }
    }
    let s = m.rcMonitor;
    r.left <= s.left && r.top <= s.top && r.right >= s.right && r.bottom >= s.bottom
}

/// Which edge of a window of this size a point is at. Everything is in pixels, and `k` is how many make up a point.
fn edge_at(p: PhysicalPosition<f64>, size: PhysicalSize<u32>, k: f64) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    // Corners are larger, because they are harder to hit.
    let (near, corner) = (5.0 * k, 14.0 * k);
    let (x, y) = (p.x, p.y);
    let (x2, y2) = (f64::from(size.width) - x, f64::from(size.height) - y);
    if x.min(y).min(x2).min(y2) >= near {
        return None;
    }
    Some(match (x < corner, x2 < corner, y < corner, y2 < corner) {
        (true, _, true, _) => NorthWest,
        (_, true, true, _) => NorthEast,
        (true, _, _, true) => SouthWest,
        (_, true, _, true) => SouthEast,
        _ if x < near => West,
        _ if x2 < near => East,
        _ if y < near => North,
        _ => South,
    })
}

fn edge(e: Edge) -> ResizeDirection {
    match e {
        Edge::North => ResizeDirection::North,
        Edge::South => ResizeDirection::South,
        Edge::East => ResizeDirection::East,
        Edge::West => ResizeDirection::West,
        Edge::NorthEast => ResizeDirection::NorthEast,
        Edge::NorthWest => ResizeDirection::NorthWest,
        Edge::SouthEast => ResizeDirection::SouthEast,
        Edge::SouthWest => ResizeDirection::SouthWest,
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_x11(w: &Window) -> bool {
    w.window_handle().is_ok_and(|h| matches!(h.as_raw(), RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn is_x11(_: &Window) -> bool {
    false
}

/// How tall the smallest list of an input method is, three words and a line of help.
const LIST: f32 = 90.0;

/// How much of the screen there is below a place in a window.
fn room_below(w: &Window, y: f32) -> f32 {
    let (Ok(at), Some(m)) = (w.inner_position(), w.current_monitor()) else { return f32::MAX };
    let end = m.position().y as f32 + m.size().height as f32;
    (end - at.y as f32) / w.scale_factor() as f32 - y
}

/// Tells the input method that the word it is at is done, because Warble has taken it as it stood. It has no other way to
/// know on Windows and on a Mac. Elsewhere it goes away with [`Window::set_ime_allowed`].
#[cfg(windows)]
fn forget_word(w: &Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::Ime::{
        CPS_CANCEL, ImmGetContext, ImmNotifyIME, ImmReleaseContext, NI_COMPOSITIONSTR,
    };

    let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
    let h = HWND(h.hwnd.get() as *mut _);
    // SAFETY: The window is open, and the context goes back to it.
    unsafe {
        let c = ImmGetContext(h);
        if !c.is_invalid() {
            let _ = ImmNotifyIME(c, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            let _ = ImmReleaseContext(h, c);
        }
    }
}

#[cfg(target_os = "macos")]
fn forget_word(w: &Window) {
    use objc2_app_kit::NSView;

    let Ok(RawWindowHandle::AppKit(h)) = w.window_handle().map(|h| h.as_raw()) else { return };
    // SAFETY: It is the view of a window that is open, and windows are only used by the main thread.
    let v: &NSView = unsafe { h.ns_view.cast().as_ref() };
    if let Some(c) = v.inputContext() {
        c.discardMarkedText();
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn forget_word(_: &Window) {}

/// So soon after one click, the next one makes it a double click.
fn twice() -> Duration {
    #[cfg(windows)]
    return Duration::from_millis(unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }.into());
    #[cfg(target_os = "macos")]
    return Duration::from_secs_f64(objc2_app_kit::NSEvent::doubleClickInterval().clamp(0.1, 5.0));
    #[cfg(not(any(windows, target_os = "macos")))]
    Duration::from_millis(450)
}

/// The letter that a shortcut calls a key by. On a layout for another alphabet, such as Cyrillic or Greek, it is the Latin one
/// that is printed on the same key.
fn latin(c: char, at: PhysicalKey) -> char {
    use KeyCode::*;
    const SIGNS: [(KeyCode, char); 11] = [
        (Comma, ','),
        (Period, '.'),
        (Slash, '/'),
        (Semicolon, ';'),
        (Quote, '\''),
        (BracketLeft, '['),
        (BracketRight, ']'),
        (Backslash, '\\'),
        (Backquote, '`'),
        (Minus, '-'),
        (Equal, '='),
    ];
    const KEYS: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR,
        KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    // Latin letters with accents end here.
    if c <= '\u{24f}' {
        return c;
    }
    let n = KEYS.iter().position(|k| at == PhysicalKey::Code(*k));
    let sign = || SIGNS.iter().find(|s| at == PhysicalKey::Code(s.0)).map_or(c, |s| s.1);
    n.map_or_else(sign, |n| char::from(b'a' + n as u8))
}

fn key(code: &Code) -> Key {
    match code {
        Code::Character(c) => Key::Char(c.to_string()),
        Code::Named(n) => match n {
            NamedKey::Enter => Key::Enter,
            NamedKey::Escape => Key::Escape,
            NamedKey::Tab => Key::Tab,
            NamedKey::Space => Key::Char(" ".into()),
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Delete => Key::Delete,
            NamedKey::Insert => Key::Insert,
            NamedKey::ArrowUp => Key::Up,
            NamedKey::ArrowDown => Key::Down,
            NamedKey::ArrowLeft => Key::Left,
            NamedKey::ArrowRight => Key::Right,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::ContextMenu => Key::Menu,
            NamedKey::F1 => Key::F(1),
            NamedKey::F2 => Key::F(2),
            NamedKey::F3 => Key::F(3),
            NamedKey::F4 => Key::F(4),
            NamedKey::F5 => Key::F(5),
            NamedKey::F6 => Key::F(6),
            NamedKey::F7 => Key::F(7),
            NamedKey::F8 => Key::F(8),
            NamedKey::F9 => Key::F(9),
            NamedKey::F10 => Key::F(10),
            NamedKey::F11 => Key::F(11),
            NamedKey::F12 => Key::F(12),
            NamedKey::F13 => Key::F(13),
            NamedKey::F14 => Key::F(14),
            NamedKey::F15 => Key::F(15),
            NamedKey::F16 => Key::F(16),
            NamedKey::F17 => Key::F(17),
            NamedKey::F18 => Key::F(18),
            NamedKey::F19 => Key::F(19),
            NamedKey::F20 => Key::F(20),
            _ => Key::Other,
        },
        _ => Key::Other,
    }
}

impl<P: Program> Runner<P> {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// The place for a floating window that was here the last time, unless another one lies there now.
    fn beside_others(&self, x: f32, y: f32, (w, h): (f32, f32), events: &ActiveEventLoop) -> (f32, f32) {
        let at = |p: &Pane<P>| {
            let k = p.window.scale_factor();
            let at = p.window.outer_position().ok()?.to_logical::<f32>(k);
            let size = p.window.outer_size().to_logical::<f32>(k);
            Some(Rect::new(at.x, at.y, size.width, size.height))
        };
        let others: Vec<_> = self.panes.values().filter(|p| p.spec.floats).filter_map(at).collect();
        let screens = events.available_monitors().map(|m| {
            let (k, p, s) = (m.scale_factor() as f32, m.position(), m.size());
            Rect::new(p.x as f32 / k, p.y as f32 / k, s.width as f32 / k, s.height as f32 / k - BAR)
        });
        let own = Rect::new(x, y, w, h);
        let on = screens.max_by(|a, b| shared(a, &own).total_cmp(&shared(b, &own)));
        let r = on.map_or(own, |s| beside(own, &others, s));
        (r.x, r.y)
    }

    fn attributes(&self, spec: &Spec, events: &ActiveEventLoop) -> WindowAttributes {
        // The size may be from a larger screen, or from before the display scale changed.
        let (mut size, mut min) = (spec.size, spec.min);
        let on = |m: &winit::monitor::MonitorHandle| {
            let (k, p, s) = (m.scale_factor() as f32, m.position(), m.size());
            let (l, t) = (p.x as f32 / k, p.y as f32 / k);
            matches!(spec.place, Place::At(x, y)
                if x + 80.0 < l + s.width as f32 / k && x + size.0 > l + 80.0 && y >= t - 1.0 && y < t + s.height as f32 / k)
        };
        if let Some(m) = events.available_monitors().find(on).or_else(|| events.primary_monitor()) {
            let s: LogicalSize<f32> = m.size().to_logical(m.scale_factor());
            min = least(min, Some(s));
            size = (size.0.min(s.width).max(min.0), size.1.min(s.height - BAR).max(min.1));
        }
        let mut a = Window::default_attributes()
            .with_title(&spec.title)
            .with_inner_size(LogicalSize::new(size.0, size.1))
            .with_min_inner_size(LogicalSize::new(min.0, min.1))
            .with_maximized(spec.maximized)
            .with_active(spec.active)
            .with_visible(false)
            .with_content_protected(spec.hidden_from_capture)
            .with_window_icon(self.icon.clone())
            .with_window_level(if spec.top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
        #[cfg(target_os = "macos")]
        {
            a = a.with_theme(spec.look.map(Glass::theme));
        }
        if spec.full {
            a = a.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        match spec.place {
            Place::Any => {}
            Place::At(x, y) => {
                let (x, y) = if spec.floats { self.beside_others(x, y, size, events) } else { (x, y) };
                // A place on a screen that is gone would put the window out of reach.
                let there = events.available_monitors().any(|m| {
                    let k = m.scale_factor() as f32;
                    let (p, s) = (m.position(), m.size());
                    let (l, t) = (p.x as f32 / k, p.y as f32 / k);
                    x + 80.0 < l + s.width as f32 / k
                        && x + spec.size.0 > l + 80.0
                        && y >= t - 1.0
                        && y + 40.0 < t + s.height as f32 / k
                });
                if there {
                    a = a.with_position(LogicalPosition::new(x, y));
                }
            }
            Place::Line { .. } | Place::Low => {
                if let Some(m) = events.primary_monitor().or_else(|| events.available_monitors().next()) {
                    let k = m.scale_factor() as f32;
                    let (p, s) = (m.position(), m.size());
                    let right = (p.x as f32 + s.width as f32) / k - spec.size.0;
                    let bottom = (p.y as f32 + s.height as f32) / k - spec.size.1;
                    a = a.with_position(match spec.place {
                        Place::Line { n, room, by } => {
                            let (x, y) = in_line(n, room, (s.width as f32 / k, s.height as f32 / k));
                            LogicalPosition::new(p.x as f32 / k + x + by.0, p.y as f32 / k + y + by.1)
                        }
                        _ => LogicalPosition::new(right, bottom),
                    });
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::{Color, CornerPreference, WindowAttributesExtWindows};
            a = a
                .with_decorations(false)
                .with_undecorated_shadow(!spec.clear)
                .with_corner_preference(if spec.full || spec.clear {
                    CornerPreference::DoNotRound
                } else {
                    CornerPreference::Round
                })
                .with_border_color((!spec.clear).then_some(Color::SYSTEM_DEFAULT))
                .with_skip_taskbar(!spec.active)
                .with_transparent(spec.clear);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            a = match spec.edges {
                Edges::Own => {
                    a.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true)
                }
                Edges::Bare => a.with_decorations(false).with_has_shadow(!spec.clear),
            };
            a = a.with_transparent(spec.sees_through()).with_accepts_first_mouse(true);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::x11::{WindowAttributesExtX11, WindowType};
            a = a.with_decorations(false).with_transparent(true);
            a = a.with_name(self.names.0, self.names.1);
            if !spec.active {
                a = a.with_x11_window_type(vec![WindowType::Notification]);
            }
        }
        a
    }

    /// What a window is drawn to. Opens the graphics card if none is open.
    fn surface(&mut self, window: &Arc<Window>, spec: &Spec) -> Result<Surface, String> {
        if self.gpu.as_ref().is_some_and(Gpu::is_lost) {
            self.lose();
        }
        self.soft = None;
        let display = self.display.clone().ok_or("there is no display")?;
        let ahead = self.ahead.gpu.take().and_then(|t| t.join().ok()).flatten();
        let mut on = None;
        if let Some(gpu) = ahead.filter(|g| self.gpu.is_none() && !g.is_lost()) {
            on = gpu.instance.create_surface(window.clone()).ok().filter(|on| gpu.adapter.is_surface_supported(on));
            if on.is_some() {
                (self.instance, self.gpu) = (Some(gpu.instance.clone()), Some(gpu));
            }
        }
        let on = match on {
            Some(on) => on,
            None => {
                let with = || wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
                let instance = self.instance.get_or_insert_with(|| instance(with(), ALL));
                instance.create_surface(window.clone()).map_err(|e| e.to_string())?
            }
        };
        if let (None, Some(instance)) = (&self.gpu, &self.instance) {
            // Whatever goes wrong with the card again and again, the processor can still draw.
            self.gpu = Some(Gpu::open(instance.clone(), Some(&on), self.losses.len() > 2)?);
        }
        let Some(gpu) = &self.gpu else { return Err("the graphics card is gone".into()) };
        self.strong |= !gpu.is_weak();
        let free = self.probe.as_ref().is_some_and(|p| p.by.free());
        let config = configured(gpu, &on, window, spec, free)?;
        Ok(Surface { on, config })
    }

    /// Opens the graphics card while the processor draws this window.
    fn fetch(&mut self, name: &str) {
        let (Some(p), Some(display)) = (self.panes.get(name), self.display.clone()) else { return };
        if self.card.is_some() || self.gpu.is_some() || !self.losses.is_empty() {
            return;
        }
        let Ok(at) = p.window.window_handle().map(|h| Number(h.as_raw())) else { return };
        let (window, spec) = (p.window.clone(), p.spec.clone());
        let (to, card) = std::sync::mpsc::channel();
        let with = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
        let open = move || {
            let _ = to.send(self::card(&window, &spec, &at, with));
        };
        if std::thread::Builder::new().name("graphics".into()).spawn(open).is_ok() {
            self.card = Some((name.to_owned(), card));
        }
    }

    /// Lets the graphics card draw from now on, if it is there by now. Nothing may wait here until it is: Windows asks the
    /// thread of a window before it lets another one draw there.
    fn take_card(&mut self) {
        let Some((name, from)) = &self.card else { return };
        let got = match from.try_recv() {
            Err(TryRecvError::Empty) => return,
            r => r.ok().flatten(),
        };
        let name = name.clone();
        (self.card, self.soft) = (None, None);
        if let Some((gpu, on, window)) = got.filter(|(gpu, ..)| !gpu.is_lost()) {
            let weak = gpu.is_weak();
            self.strong |= !weak;
            (self.instance, self.gpu) = (Some(gpu.instance.clone()), Some(gpu));
            // The window may have been closed and opened again meanwhile.
            if let Some(p) = self.panes.get_mut(&name).filter(|p| Arc::ptr_eq(&p.window, &window)) {
                (p.surface, p.ui.weak) = (Some(on), weak);
            } else {
                drop(on);
            }
        }
        // If it didn't come, there may be another way, and it is an error if there is none.
        for name in self.panes.keys().cloned().collect::<Vec<_>>() {
            self.begin(&name);
            self.draw(&name);
        }
    }

    /// The graphics card is gone. Nothing that was made with it works any more, so it is let go of, and one is opened anew
    /// soon. If that happens several times in a row, it waits longer each time.
    fn lose(&mut self) {
        // What a window was drawn to holds on to it, so all of that has to go first.
        self.panes.values_mut().for_each(|p| p.surface = None);
        (self.gpu, self.instance) = (None, None);
        self.losses.retain(|t| t.elapsed() < Duration::from_secs(120));
        self.losses.push(Instant::now());
        let wait = match self.losses.len() {
            1 => 0.0,
            n => (0.25 * 2f64.powi(n as i32 - 2)).min(10.0),
        };
        self.again = Some(self.now() + wait);
    }

    /// Gives the windows something to be drawn to again.
    fn reopen(&mut self) {
        self.again = None;
        let is_dark = |p: &Pane<P>| p.surface.is_none();
        if !self.panes.values().any(is_dark) {
            // The processor has been drawing since the card was lost. While a driver is replaced, there is no card.
            if !self.display.clone().is_some_and(|d| {
                let with = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(d));
                Gpu::is_there(&instance(with, ALL))
            }) {
                self.look_later();
                return;
            }
            self.panes.values_mut().for_each(|p| p.surface = None);
            (self.gpu, self.instance) = (None, None);
        }
        let dark: Vec<String> = self.panes.iter().filter(|(_, p)| is_dark(p)).map(|(n, _)| n.clone()).collect();
        for name in dark {
            let Some((window, spec)) = self.panes.get(&name).map(|p| (p.window.clone(), p.spec.clone())) else {
                continue;
            };
            match self.surface(&window, &spec) {
                Ok(s) => {
                    let weak = self.gpu.as_ref().is_some_and(Gpu::is_weak);
                    if let Some(p) = self.panes.get_mut(&name) {
                        p.surface = Some(s);
                        p.ui.weak = weak;
                        p.draw_soon();
                    }
                }
                Err(e) => {
                    log::warn!("a window can't be drawn to yet: {e}");
                    self.lose();
                    return;
                }
            }
        }
        if self.strong && self.gpu.as_ref().is_some_and(Gpu::is_weak) {
            self.look_later();
        }
    }

    /// Looks for the graphics card again after a while, and after a longer one each time.
    fn look_later(&mut self) {
        self.again = Some(self.now() + self.patience);
        self.patience = (self.patience * 2.0).min(3600.0);
    }

    fn open(&mut self, name: &str, spec: Spec, events: &ActiveEventLoop) -> Result<(), String> {
        let look = self.attributes(&spec, events);
        #[cfg(all(unix, not(target_os = "macos")))]
        let look = match self.program.token(name) {
            Some(t) if spec.active => {
                use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
                look.with_activation_token(winit::window::ActivationToken::from_raw(t))
            }
            _ => look,
        };
        #[cfg(target_os = "macos")]
        let floats = spec.top && spec.edges == Edges::Bare;
        #[cfg(target_os = "macos")]
        if floats {
            crate::panel::next();
        }
        let window = events.create_window(look).map_err(|e| e.to_string())?;
        #[cfg(windows)]
        if spec.hidden_from_capture {
            veil(&window, true);
        }
        #[cfg(target_os = "macos")]
        if spec.edges == Edges::Own {
            tall_bar(&window);
        }
        #[cfg(target_os = "macos")]
        if floats {
            if let Some(n) = mac(&window) {
                crate::panel::over_all(&n, spec.aloof);
            }
        }
        #[cfg(target_os = "macos")]
        let blur = spec.glass.and_then(|g| Blur::new(&window, g));
        let window = Arc::new(window);
        if self.display.is_none() {
            self.display = Some(events.owned_display_handle());
        }
        let had = self.gpu.is_some() || !self.losses.is_empty();
        // The first one gets it with its first picture or after it, and so do others that open meanwhile.
        let hides = !spec.visible;
        let surface = if self.card.is_some() || self.begins && (self.soft.is_some() || spec.visible) {
            None
        } else {
            match self.surface(&window, &spec) {
                Ok(s) => Some(s),
                Err(e) if had => {
                    log::warn!("a new window can't be drawn to yet: {e}");
                    self.lose();
                    None
                }
                Err(e) => return Err(e),
            }
        };
        let reader = accesskit_winit::Adapter::with_event_loop_proxy(events, &window, self.proxy.clone());
        if spec.through {
            let _ = window.set_cursor_hittest(false);
        }
        let mut ui = Ui::new(self.sheet.clone(), self.text.clone());
        ui.name = name.into();
        ui.weak = self.gpu.as_ref().is_some_and(Gpu::is_weak);
        let mut clock = Clock::default();
        clock.screen(rate(&window));
        let pane = Pane {
            surface,
            refused: 0,
            ui,
            reader,
            least: spec.min,
            spec,
            scene: Scene::new(1.0),
            clicks: (Instant::now(), Point::default(), 0, Button::Middle),
            finger: None,
            pull: None,
            #[cfg(windows)]
            grip: None,
            #[cfg(target_os = "macos")]
            at: PhysicalPosition::default(),
            #[cfg(target_os = "macos")]
            stretch: None,
            edge: None,
            down: false,
            holes: false,
            files: Vec::new(),
            dropped: Vec::new(),
            drop_at: None,
            cursor: Cursor::Default,
            focused: false,
            covered: false,
            flat: false,
            shown: false,
            #[cfg(target_os = "macos")]
            full: false,
            #[cfg(target_os = "macos")]
            twice: false,
            typing: false,
            caret: None,
            nudge: false,
            composes: false,
            untold: true,
            places: crate::a11y::Places::default(),
            rests: None,
            rescaled: false,
            shrunk: None,
            #[cfg(windows)]
            veiled: None,
            waits: None,
            clock,
            later: None,
            drew: Instant::now(),
            #[cfg(target_os = "macos")]
            blur,
            window,
        };
        self.panes.insert(name.to_owned(), pane);
        if hides && self.soft.is_some() {
            // Then it is there by the time that someone wants to see the window.
            self.fetch(name);
        }
        self.draw(name);
        Ok(())
    }

    /// Goes on with the system's fonts, if they are there by now.
    fn take_fonts(&mut self) -> bool {
        let Some(from) = &self.ahead.fonts else { return false };
        match from.try_recv() {
            Ok(all) => {
                self.ahead.fonts = None;
                let lacked = self.text.borrow().lacks();
                self.text.borrow_mut().take(all);
                for p in self.panes.values_mut().filter(|_| lacked) {
                    (p.ui.stale, p.ui.dirty) = (true, true);
                    p.draw_soon();
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.ahead.fonts = None;
                false
            }
        }
    }

    /// Shows the picture from the last time, or shows it again, until there is something else to show.
    fn show_still(&mut self, name: &str) {
        let Some(p) = self.panes.get(name).filter(|p| p.spec.visible && !p.spec.hidden_from_capture) else { return };
        let (px, window, clear) = (p.window.inner_size(), p.window.clone(), p.spec.sees_through());
        let (first, active) = (!p.shown, p.spec.active);
        if first {
            if !crate::blit::can(&window, clear) {
                return;
            }
            let scale = window.scale_factor() as f32 * self.program.zoom();
            let dark = window.theme() == Some(Theme::Dark);
            self.still = self.program.kept(px.width, px.height, scale, dark);
        }
        let Some(still) = &self.still else { return };
        if still.len() != px.width as usize * px.height as usize {
            return;
        }
        if first {
            #[cfg(windows)]
            {
                let ground = self.program.back(name);
                self.ground = Some(ground);
                set_ground(&window, ground);
                veil(&window, true);
            }
            window.set_visible(true);
            in_sight(&window, &p.spec);
        }
        let shown = self.blit.show(&window, still, px.width, px.height);
        if first {
            #[cfg(windows)]
            veil(&window, false);
            if active {
                window.focus_window();
            }
            if let Some(p) = self.panes.get_mut(name) {
                p.shown = true;
            }
            log::info!("the picture of the last time is there after {} ms", self.ahead.since.elapsed().as_millis());
        }
        if !shown {
            self.still = None;
        }
    }

    /// Makes a picture of what the next start shows first, now that nobody sees the window any more.
    fn keep_still(&mut self) {
        // A Mac has no use for it, because there an empty window takes nearly as long as one with everything in it.
        if !SOFT {
            return;
        }
        let Some((name, spec)) = self.program.windows().into_iter().next() else { return };
        let Some(p) = self.panes.get(&name) else { return };
        let (px, scale) = (p.window.inner_size(), p.window.scale_factor() as f32 * self.program.zoom());
        if px.width == 0 || px.height == 0 || spec.hidden_from_capture || is_full(&p.window) {
            return;
        }
        let dark = p.window.theme() == Some(Theme::Dark);
        let (maximized, clear) = (is_max(&p.window), p.spec.sees_through());
        for p in self.panes.values() {
            p.window.set_visible(false);
        }
        let mut soft = Soft::default();
        for n in 0.. {
            if !self.program.like_new(&name, n) {
                break;
            }
            let mut ui = Ui::new(self.sheet.clone(), self.text.clone());
            ui.name = name.as_str().into();
            ui.size = (px.width as f32 / scale, px.height as f32 / scale);
            let state = State { size: ui.size, maximized, dark, ..State::default() };
            // The same way as in `look`.
            for _ in 0..4 {
                if !ui.stale && !ui.sized(&mut self.program, 0.0) {
                    break;
                }
                let root = self.program.view(&name, state);
                ui.show(root, 0.0);
            }
            ui.frame(0.0);
            let mut scene = Scene::new(scale);
            ui.draw(&mut scene, 0.0);
            let back = if clear { Color::CLEAR } else { self.program.back(&name) };
            let Some(pixels) = soft.draw(&scene, &mut self.text.borrow_mut(), px.width, px.height, back) else {
                return;
            };
            self.program.keep(Still { w: px.width, h: px.height, scale, pixels });
        }
    }

    /// Draws what there is so far, and shows it to nobody. That way the letters and icons that are always there are ready
    /// by the time that the rest is.
    fn warm_up(&mut self, name: &str) {
        let (Some(p), Some(soft)) = (self.panes.get_mut(name), &mut self.soft) else { return };
        if !std::mem::take(&mut self.cool) || !p.spec.visible {
            return;
        }
        #[cfg(windows)]
        let waits = !p.shown;
        // Windows takes longer to show a window than Warble to draw one, so that begins now, too, but out of sight.
        #[cfg(windows)]
        if waits && !p.spec.hidden_from_capture {
            p.veiled = Some(f64::INFINITY);
            veil(&p.window, true);
            p.window.set_visible(true);
        }
        let (px, scale) = (p.window.inner_size(), p.window.scale_factor() as f32 * self.program.zoom());
        let mut ui = Ui::new(self.sheet.clone(), self.text.clone());
        ui.name = name.into();
        ui.size = (px.width as f32 / scale, px.height as f32 / scale);
        let dark = p.window.theme() == Some(Theme::Dark);
        let state = State { size: ui.size, focused: p.focused, dark, ..State::default() };
        ui.show(self.program.view(name, state), 0.0);
        let mut scene = Scene::new(scale);
        ui.draw(&mut scene, 0.0);
        soft.draw(&scene, &mut self.text.borrow_mut(), px.width, px.height, Color::CLEAR);
    }

    /// Opens what the first window is drawn to, now that there is something to draw.
    fn begin(&mut self, name: &str) {
        let Some(p) = self.panes.get(name).filter(|p| p.surface.is_none() && self.losses.is_empty()) else { return };
        let (window, spec) = (p.window.clone(), p.spec.clone());
        let (had, ahead) = (self.gpu.is_some(), self.ahead.gpu.is_some());
        let mut on = self.surface(&window, &spec);
        if on.is_err() && ahead {
            // It was opened before there was a window. One that is made for the window may do better.
            (self.gpu, self.instance) = (None, None);
            on = self.surface(&window, &spec);
        }
        match on {
            Ok(s) => {
                let weak = self.gpu.as_ref().is_some_and(Gpu::is_weak);
                if let Some(p) = self.panes.get_mut(name) {
                    (p.surface, p.ui.weak) = (Some(s), weak);
                }
            }
            Err(e) if had => {
                log::warn!("a new window can't be drawn to yet: {e}");
                self.lose();
            }
            Err(e) => self.failed = Some(e),
        }
    }

    /// Opens, closes and changes windows until they are what the program wants.
    fn sync(&mut self, events: &ActiveEventLoop) {
        if self.program.done() {
            self.keep_still();
            self.panes.clear();
            events.exit();
            return;
        }
        let want = self.program.windows();
        // Wayland can't hide a window. It is closed instead, and opened again when it should be seen.
        #[cfg(all(unix, not(target_os = "macos")))]
        let wayland = winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(events);
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let wayland = false;
        let want: Vec<_> = want.into_iter().filter(|(_, spec)| spec.visible || !wayland).collect();
        for (name, p) in self.panes.extract_if(|name, _| !want.iter().any(|(n, _)| n == name)) {
            self.blit = Blit::default();
            // Nothing more is heard of a window that is gone.
            if p.focused {
                self.program.focused(&name, false);
            }
        }
        let keyboard = self.panes.iter().find(|(_, p)| p.focused).map(|(n, _)| n.clone());
        // The window that should be in front once all of them are what they should be.
        let mut front = None;
        let mut hid = false;
        // The one that has just stopped to fill the screen.
        let mut filled = None;
        for (name, spec) in want {
            let Some(p) = self.panes.get_mut(&name) else {
                if let Err(e) = self.open(&name, spec, events) {
                    log::error!("a window could not be opened: {e}");
                    self.failed = Some(e);
                    events.exit();
                }
                continue;
            };
            if p.spec == spec {
                continue;
            }
            let was = std::mem::replace(&mut p.spec, spec);
            let (w, now) = (&p.window, &p.spec);
            if was.title != now.title {
                w.set_title(&now.title);
            }
            if was.min != now.min {
                let min = least(now.min, screen_of(w));
                p.least = min;
                w.set_min_inner_size(Some(LogicalSize::new(min.0, min.1)));
                let size: LogicalSize<f32> = w.inner_size().to_logical(w.scale_factor());
                let small = size.width < min.0 || size.height < min.1;
                if small && w.is_minimized() != Some(true) && !is_max(w) && !is_full(w) {
                    let least = LogicalSize::new(size.width.max(min.0), size.height.max(min.1));
                    let _ = w.request_inner_size(least);
                }
            }
            if was.top != now.top {
                w.set_window_level(if now.top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
            }
            if was.through != now.through {
                let _ = w.set_cursor_hittest(!now.through);
                // On Wayland it only counts from the next picture on.
                w.request_redraw();
            }
            if was.full != now.full {
                w.set_fullscreen(now.full.then_some(Fullscreen::Borderless(None)));
                #[cfg(windows)]
                fill_corners(w, now.full, now.clear);
                // Whoever filled the screen from another window is back in that one afterwards.
                if now.full {
                    self.under = keyboard.clone().filter(|n| *n != name);
                    front = Some(name);
                } else {
                    // On Wayland, it may have kept the keyboard all along.
                    let kept = |n: &String| wayland && keyboard.as_ref() == Some(n);
                    front = self.under.take().filter(|n| keyboard.as_ref() == Some(&name) || kept(n));
                    filled = Some(name);
                }
            }
            #[cfg(target_os = "macos")]
            if was.look != now.look {
                p.window.set_theme(now.look.map(Glass::theme));
            }
            #[cfg(target_os = "macos")]
            if let (Some(p), Some(look)) = (&p.blur, now.glass.filter(|_| was.glass != now.glass)) {
                p.set(look);
            }
            if was.hidden_from_capture != now.hidden_from_capture {
                w.set_content_protected(now.hidden_from_capture);
            }
            if was.visible != now.visible {
                w.set_visible(now.visible);
                if now.visible {
                    in_sight(w, now);
                    if now.active {
                        w.set_minimized(false);
                        w.focus_window();
                    }
                    p.ui.stale = true;
                    p.draw_soon();
                } else {
                    p.ui.drop_pictures();
                    p.scene = Scene::new(1.0);
                    hid = true;
                }
            }
        }
        if let Some(gpu) = self.gpu.as_mut().filter(|_| hid && !self.panes.values().any(|p| p.spec.visible)) {
            gpu.drop_pictures();
        }
        let Some(name) = front else { return };
        // Nobody can put a window in front on Wayland, but one that opens is there. The other one filled the same screen, so
        // nobody saw this one meanwhile.
        if wayland {
            let screen = |p: &Pane<P>| p.window.current_monitor();
            let (Some(p), Some(was)) = (self.panes.get(&name), filled.and_then(|n| self.panes.get(&n))) else { return };
            if screen(p).is_some_and(|m| Some(m) == screen(was)) {
                let mut spec = p.spec.clone();
                let size: LogicalSize<f32> = p.window.inner_size().to_logical(p.window.scale_factor());
                if !is_max(&p.window) {
                    spec.size = size.into();
                }
                if p.focused {
                    self.program.focused(&name, false);
                }
                self.panes.remove(&name);
                if let Err(e) = self.open(&name, spec, events) {
                    log::error!("a window could not be opened again: {e}");
                }
            }
            return;
        }
        if let Some(p) = self.panes.get(&name) {
            to_top(&p.window);
        }
    }

    /// Remembers where windows that were just moved or resized are now, and tidies up the floating ones. While a window
    /// is still on its way, it may say things that don't belong together, like the place of a large one that isn't
    /// large yet. Returns when to look again.
    fn settle(&mut self, now: f64) -> f64 {
        let mut next = f64::INFINITY;
        #[cfg(windows)]
        for p in self.panes.values_mut() {
            if p.veiled.is_some_and(|at| at <= now) {
                p.veiled = None;
                veil(&p.window, false);
                p.draw_soon();
            }
            next = next.min(p.veiled.unwrap_or(f64::INFINITY));
        }
        for (name, p) in &mut self.panes {
            let Some(at) = p.rests else { continue };
            if at > now {
                next = next.min(at);
                continue;
            }
            p.rests = None;
            p.clock.screen(rate(&p.window));
            // It may be on another screen now, or on one with another scale.
            let min = least(p.spec.min, screen_of(&p.window));
            if min != p.least {
                p.least = min;
                p.window.set_min_inner_size(Some(LogicalSize::new(min.0, min.1)));
            }
            let k = p.window.scale_factor();
            let size: LogicalSize<f32> = p.window.inner_size().to_logical(k);
            // Windows moves a minimized window far away and makes it tiny.
            let there = size.width > 0.0 && size.height > 0.0 && p.window.is_minimized() != Some(true);
            let free = there && !is_max(&p.window) && !is_full(&p.window);
            if std::mem::take(&mut p.rescaled)
                && free
                && let Some(m) = p.window.current_monitor()
                && let Ok(at) = p.window.outer_position()
            {
                let at: LogicalPosition<f32> = at.to_logical(k);
                let (o, s): (LogicalPosition<f32>, LogicalSize<f32>) =
                    (m.position().to_logical(k), m.size().to_logical(k));
                // One that was made smaller for the last scale gets its size back, unless someone has changed it since.
                let near = |a: f32, b: f32| (a - b).abs() < 3.0;
                let (is, was) = p.shrunk.take().unwrap_or_default();
                let full = if near(is.0, size.width) && near(is.1, size.height) { was } else { size.into() };
                let (w, h) = (full.0.min(s.width), full.1.min(s.height - BAR));
                if (w, h) != full {
                    p.shrunk = Some(((w, h), full));
                }
                if !near(w, size.width) || !near(h, size.height) {
                    let _ = p.window.request_inner_size(LogicalSize::new(w, h));
                    let to = |at: f32, from: f32, room: f32| at.min(from + room).max(from);
                    let (x, y) = (to(at.x, o.x, s.width - w), to(at.y, o.y, s.height - BAR - h));
                    p.window.set_outer_position(LogicalPosition::new(x, y));
                    p.rests = Some(now + 0.25);
                    next = next.min(now + 0.25);
                    continue;
                }
            }
            if there && !p.spec.full && !is_full(&p.window) {
                let at = p.window.outer_position().map_or((0.0, 0.0), |a| a.to_logical::<f32>(k).into());
                self.program.moved(name, at, (size.width, size.height), is_max(&p.window));
            }
            if !p.spec.floats || !there {
                continue;
            }
            let h = (size.width * 9.0 / 16.0).round();
            if (size.height - h).abs() > 1.0 {
                let _ = p.window.request_inner_size(LogicalSize::new(size.width, h));
            }
            // Where an app can't choose where its windows go, there is nothing to snap.
            let (Ok(at), Some(m)) = (p.window.outer_position(), p.window.current_monitor()) else { continue };
            let at: LogicalPosition<f32> = at.to_logical(k);
            let (o, s): (LogicalPosition<f32>, LogicalSize<f32>) = (m.position().to_logical(k), m.size().to_logical(k));
            let x = snap(at.x, size.width, o.x, o.x + s.width);
            let y = snap(at.y, h, o.y, o.y + s.height);
            if (x - at.x).abs() > 1.0 || (y - at.y).abs() > 1.0 {
                p.window.set_outer_position(LogicalPosition::new(x, y));
            }
        }
        next
    }

    /// Tells screen readers and magnifiers where everything is after it was scrolled. Returns when to look again.
    fn tell_places(&mut self, now: f64) -> f64 {
        let zoom = f64::from(self.program.zoom());
        for p in self.panes.values_mut().filter(|p| p.places.due() <= now) {
            p.tell(p.window.scale_factor() * zoom);
        }
        self.panes.values().map(|p| p.places.due()).fold(f64::INFINITY, f64::min)
    }

    /// Something changed, so every window looks again at what it should show.
    fn refresh(&mut self) {
        for p in self.panes.values_mut() {
            p.ui.stale = true;
            p.draw_soon();
        }
    }

    /// Brings a window up to date without drawing it. Gives how many pixels it has and how large one point is.
    fn look(&mut self, name: &str, now: f64) -> Option<(PhysicalSize<u32>, f32)> {
        let zoom = self.program.zoom();
        let p = self.panes.get_mut(name)?;
        let scale = p.window.scale_factor() as f32 * zoom;
        let px = p.window.inner_size();
        if px.width == 0 || px.height == 0 || !p.spec.visible {
            return None;
        }
        let size = (px.width as f32 / scale, px.height as f32 / scale);
        if p.ui.size != size {
            p.ui.size = size;
            p.ui.stale = true;
        }
        for _ in 0..4 {
            if !p.ui.stale && !p.ui.sized(&mut self.program, now) {
                break;
            }
            let state = State {
                size,
                maximized: is_max(&p.window),
                focused: p.focused,
                full: is_full(&p.window),
                dark: p.window.theme() == Some(Theme::Dark),
                scale,
            };
            let root = self.program.view(name, state);
            p.ui.show(root, now);
            p.untold = true;
        }
        Some((px, scale))
    }

    fn draw(&mut self, name: &str) {
        let mut now = self.now();
        let zoom = self.program.zoom();
        if let Some(p) = self.panes.get_mut(name) {
            (p.waits, p.later, p.drew) = (None, None, Instant::now());
            now = p.clock.tick(now);
            p.ui.period = p.clock.period();
        }
        let (began, began_at) = (Instant::now(), self.now());
        let probing = self.probe_before(name, now);
        if self.gpu.as_ref().is_some_and(Gpu::is_lost) {
            self.lose();
            return;
        }
        // Nobody waits forever for a slow disk without seeing that Warble has started.
        if self.begins {
            self.show_still(name);
        }
        let early = self.begins && now < if self.still.is_some() { STILL } else { EMPTY };
        if early && !self.program.ready() {
            self.warm_up(name);
            return;
        }
        let Some((mut px, mut scale)) = self.look(name, now) else { return };
        if early && self.ahead.fonts.is_some() && self.text.borrow().lacks() {
            if !self.take_fonts() {
                return;
            }
            let Some(again) = self.look(name, now) else { return };
            (px, scale) = again;
        }
        if self.begins && self.soft.is_none() {
            self.begin(name);
        }
        let all = self.program.windows();
        let Some(p) = self.panes.get_mut(name) else { return };
        // What is to stay hidden must not be seen even in the first frame.
        if !p.spec.hidden_from_capture && all.iter().any(|(n, s)| n == name && s.hidden_from_capture) {
            p.spec.hidden_from_capture = true;
            p.window.set_content_protected(true);
        }
        p.ui.frame(now);
        #[cfg(target_os = "macos")]
        {
            hide_bar_when_full(&p.window);
            // When the bar comes back, the system puts its buttons where it wants them, and they have to move once more.
            if std::mem::take(&mut p.twice) {
                p.draw_soon();
            }
        }
        if p.surface.is_none() && self.soft.is_none() {
            return;
        }
        p.scene = Scene::new(scale);
        let holes = p.ui.draw(&mut p.scene, now);
        #[cfg(target_os = "macos")]
        // Their place has a width and no height, and neither of them while there is none.
        if let Some(r) = p.ui.place_of("window-buttons").filter(|r| r.w > 0.0) {
            level_buttons(&p.window, f64::from((r.y + r.h / 2.0) * zoom));
        }
        let drawn = if p.surface.is_none() {
            self.by_hand(name, px)
        } else {
            self.by_card(name, px, now, probing.then_some((began, began_at)))
        };
        if !drawn {
            return;
        }
        let Some(p) = self.panes.get_mut(name) else { return };
        if p.untold {
            p.tell(f64::from(scale));
        } else {
            p.places.drawn(p.ui.places(), now);
        }
        let caret = p.ui.caret();
        if caret.is_some() != p.typing {
            p.typing = caret.is_some();
            p.caret = None;
            p.window.set_ime_allowed(p.typing);
        }
        // It is only said when it changes. On Wayland every time is answered, and the answer asks for a new picture.
        if let Some(c) = caret.map(|c| [c.x * zoom, c.y * zoom, c.w.max(1.0) * zoom, c.h * zoom])
            && p.caret != Some(c)
        {
            p.caret = Some(c);
            // X11 only gets to know a point, and the list of words opens right below it, or right above it where the
            // screen ends. There it has to be the top, or the list would hide the word.
            let below = is_x11(&p.window) && room_below(&p.window, c[1] + c[3]) > LIST;
            let top = if below { c[1] + c[3] } else { c[1] };
            let size = LogicalSize::new(c[2], c[3]);
            if std::mem::take(&mut p.nudge) {
                // The same place twice in a row isn't passed on.
                p.window.set_ime_cursor_area(LogicalPosition::new(c[0] + 2.0, top), size);
            }
            p.window.set_ime_cursor_area(LogicalPosition::new(c[0], top), size);
        }
        if p.ui.cursor != p.cursor {
            p.cursor = p.ui.cursor;
            p.window.set_cursor_visible(p.cursor != Cursor::None);
            if p.edge.is_none() {
                p.window.set_cursor(cursor(p.cursor));
            }
        }
        if p.holes || !holes.is_empty() {
            p.holes = !holes.is_empty();
            let scale = if cfg!(target_os = "macos") { zoom } else { scale };
            if let Ok(h) = p.window.window_handle() {
                self.program.holes(name, h.as_raw(), &holes, scale);
            }
        }
        self.follow(name, now);
    }

    /// Lets the probe do what it does before a picture of the first window. Tells whether it's at work.
    fn probe_before(&mut self, name: &str, now: f64) -> bool {
        let first = self.program.windows().first().is_some_and(|(n, _)| n == name);
        let Some(mut probe) = self.probe.take_if(|p| first && !p.over) else { return false };
        let mut events = None;
        if let Some(p) = self.panes.get_mut(name).filter(|p| p.shown) {
            for d in probe.done.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default() {
                probe.by.done(d);
            }
            events = probe.by.before(&mut self.program, &mut p.ui, now, 1.0 / p.clock.period());
            probe.over = events.is_none();
        }
        let on = events.is_some();
        self.probe = Some(probe);
        for e in events.into_iter().flatten() {
            self.input(name, e);
        }
        on
    }

    /// Asks for the next picture at once if something still moves. Handing one over waits until the screen takes it, so this
    /// goes at the rate of the screen, whatever that is. A timer would come too late for the fast ones.
    fn follow(&mut self, name: &str, now: f64) {
        if self.probe.as_ref().is_some_and(|p| !p.over)
            && let Some(p) = self.panes.get_mut(name)
        {
            return p.draw_soon();
        }
        let real = self.now();
        let others = self.panes.iter().filter(|(n, p)| *n != name && p.in_sight());
        let fastest = others.map(|(_, p)| p.clock.period()).fold(f64::INFINITY, f64::min);
        let Some(p) = self.panes.get_mut(name) else { return };
        if !p.in_sight() || p.ui.due(now).is_none_or(|d| d > now) {
            return;
        }
        // Waiting for a slow screen would hold up the windows on a fast one.
        let at = if fastest < p.clock.period() * 0.95 { p.clock.free() } else { p.clock.next() };
        if at <= real {
            p.draw_soon();
        } else {
            p.later = Some(at);
        }
    }

    /// Draws a window with the graphics card. Says whether it did.
    fn by_card(&mut self, name: &str, px: PhysicalSize<u32>, now: f64, probed: Option<(Instant, f64)>) -> bool {
        let Some(p) = self.panes.get_mut(name) else { return false };
        let (Some(gpu), Some(Surface { on, config })) = (&mut self.gpu, &mut p.surface) else { return false };
        if (config.width, config.height) != (px.width, px.height) {
            #[cfg(windows)]
            {
                // All windows are of one class, and only the one whose size changes needs it.
                let ground = self.program.back(name);
                if self.ground.replace(ground) != Some(ground) {
                    set_ground(&p.window, ground);
                }
            }
            (config.width, config.height) = (px.width, px.height);
            on.configure(&gpu.device, config);
        }
        use wgpu::CurrentSurfaceTexture as Got;
        let asked = Instant::now();
        let got = on.get_current_texture();
        let wait = asked.elapsed();
        let frame = match got {
            Got::Success(f) | Got::Suboptimal(f) => f,
            Got::Outdated => {
                on.configure(&gpu.device, config);
                p.draw_soon();
                return false;
            }
            Got::Timeout | Got::Occluded => {
                p.later = Some(now + 0.016);
                return false;
            }
            bad @ (Got::Lost | Got::Validation) => {
                p.refused += 1;
                if p.refused > 3 || gpu.is_lost() {
                    self.lose();
                } else if matches!(bad, Got::Lost) {
                    p.surface = None;
                    self.again = Some(now);
                } else {
                    on.configure(&gpu.device, config);
                    p.draw_soon();
                }
                return false;
            }
        };
        p.refused = 0;
        let back = if p.spec.sees_through() { Color::CLEAR } else { self.program.back(name) };
        if !gpu.draw(&mut p.scene, &mut self.text.borrow_mut(), &frame.texture, back) {
            drop(frame);
            self.lose();
            return false;
        }
        p.window.pre_present_notify();
        if let (Some(probe), Some((began, _))) = (&self.probe, probed) {
            let done = probe.done.clone();
            gpu.queue.on_submitted_work_done(move || {
                if let Ok(mut d) = done.lock() {
                    d.push(began.elapsed().as_secs_f64() * 1000.0);
                }
            });
        }
        gpu.queue.present(frame);
        if let (Some(probe), Some((began, began_at))) = (&mut self.probe, probed) {
            let _ = gpu.device.poll(wgpu::PollType::Poll);
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let (all, wait) = (ms(began.elapsed()), ms(wait));
            probe.by.after(Took { began: began_at, shows: now, work: all - wait, wait });
        }
        self.blit = Blit::default();
        self.seen(name);
        self.unveil(name);
        true
    }

    /// Draws a window on the processor, and sends for the graphics card. Says whether it did.
    fn by_hand(&mut self, name: &str, px: PhysicalSize<u32>) -> bool {
        let ground = self.program.back(name);
        let (Some(p), Some(soft)) = (self.panes.get(name), &mut self.soft) else { return false };
        let back = if p.spec.sees_through() { Color::CLEAR } else { ground };
        let all = soft.draw(&p.scene, &mut self.text.borrow_mut(), px.width, px.height, back);
        // Nothing can be put into a window that nobody sees yet. These pixels are ready, so it stays empty for less time
        // than a screen needs for one picture.
        #[cfg(windows)]
        if self.ground.replace(ground) != Some(ground) {
            set_ground(&p.window, ground);
        }
        let first = !p.shown;
        let window = p.window.clone();
        if let Some(all) = all.filter(|_| crate::blit::can(&window, p.spec.sees_through())) {
            self.seen(name);
            window.pre_present_notify();
            if self.blit.show(&window, &all, px.width, px.height) {
                self.unveil(name);
                self.fetch(name);
                return true;
            }
        }
        // Only the graphics card can draw this. Whoever sees nothing yet waits for it.
        if self.card.is_some() {
            return false;
        }
        if first {
            self.begin(name);
            if let Some(p) = self.panes.get_mut(name) {
                p.draw_soon();
            }
        } else {
            self.fetch(name);
        }
        false
    }

    /// Lets a window come into sight that was only waiting for its first picture.
    fn unveil(&mut self, _name: &str) {
        #[cfg(windows)]
        if let Some(p) = self.panes.get_mut(_name)
            && p.veiled.take_if(|at| at.is_infinite()).is_some()
        {
            veil(&p.window, false);
        }
    }

    /// There is a picture in a window now, so it can be shown.
    fn seen(&mut self, name: &str) {
        #[cfg(windows)]
        let now = self.now();
        let Some(p) = self.panes.get_mut(name) else { return };
        if self.begins {
            log::info!("the first window is there after {} ms", self.ahead.since.elapsed().as_millis());
        }
        // From now on it is the real one.
        (self.still, self.begins) = (None, false);
        if !p.shown {
            p.shown = true;
            #[cfg(windows)]
            if p.spec.hidden_from_capture {
                p.window.set_content_protected(true);
                p.veiled = Some(now + 0.1);
            }
            p.window.set_visible(true);
            in_sight(&p.window, &p.spec);
            let raise = self.raise.take_if(|n| *n == name).is_some();
            if p.spec.active || raise {
                p.window.focus_window();
            }
        }
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    /// Takes a secret off the clipboard, unless something else was copied since. Other programs can be slow to say what is
    /// there, so this happens beside everything else, and the end of the program only waits for it for a moment.
    fn take_back(&mut self, ends: bool) {
        let Some(Lent { mark, changes: then, .. }) = self.lent.take() else { return };
        let marks = self.marks.clone();
        let clear = move |c: &mut arboard::Clipboard| {
            let same = match then {
                Some(n) => changes() == Some(n),
                None => c.get_text().is_ok_and(|t| marks.hash_one(Zeroizing::new(t).as_str()) == mark),
            };
            if same && let Err(e) = c.clear() {
                log::warn!("the clipboard can't be cleared: {e}");
            }
        };
        // A Mac wants to be asked here.
        if cfg!(target_os = "macos") {
            return self.clipboard().map_or((), clear);
        }
        let (done, wait) = std::sync::mpsc::channel();
        let run = move || {
            if let Ok(mut c) = arboard::Clipboard::new() {
                clear(&mut c);
            }
            let _ = done.send(());
        };
        if std::thread::Builder::new().name("clipboard".into()).spawn(run).is_ok() && ends {
            let _ = wait.recv_timeout(Duration::from_millis(500));
        }
    }

    /// Hands the window to the system, which moves it with the mouse. Except on a Mac, that has to wait until the mouse
    /// moves: after a quick click the button is up again before the system hears of it. The window would stay on the mouse,
    /// and the next click would only let go of it.
    fn pull(&mut self, name: &str, to: Option<Point>) {
        let Some(p) = self.panes.get_mut(name) else { return };
        let Some((from, edge)) = p.pull else { return };
        let far = to.is_some_and(|to| (to.x - from.x).hypot(to.y - from.y) >= 3.0);
        if !cfg!(target_os = "macos") && !far {
            return;
        }
        p.pull = None;
        #[cfg(windows)]
        if let Some(from) = p.grip.take() {
            catch_up(&p.window, from, edge, p.least);
        }
        let _ = match edge {
            #[cfg(target_os = "macos")]
            Some(_) => {
                p.stretch = Some((p.at, p.window.inner_size()));
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            Some(e) => p.window.drag_resize_window(e),
            None => p.window.drag_window(),
        };
        // Whoever moves it hears that the button is up again, and that is the system. A Mac was asked before the mouse moved
        // at all, so there it can still become a click.
        p.down = false;
        if !cfg!(target_os = "macos") {
            p.ui.moved_away();
        }
    }

    /// Does what handlers asked the window for.
    fn asks(&mut self, name: &str) {
        let now = self.now();
        loop {
            let Some(p) = self.panes.get_mut(name) else { return };
            let asks = std::mem::take(&mut p.ui.asks);
            if asks.is_empty() {
                return;
            }
            for a in asks {
                let Some(p) = self.panes.get_mut(name) else { return };
                let Some(a) = p.ui.grant(a, &mut self.program, now) else { continue };
                match a {
                    Ask::Minimize => {
                        p.window.set_minimized(true);
                        // Not every desktop says it, and then a window that gets the keyboard again is back.
                        self.program.seen(name, false);
                    }
                    Ask::Front => {
                        p.window.set_minimized(false);
                        p.window.focus_window();
                        #[cfg(all(unix, not(target_os = "macos")))]
                        if let Some(t) = self.program.token(name)
                            && let Err(e) = to_front(&p.window, &t)
                        {
                            log::info!("the window stays where it is: {e}");
                        }
                    }
                    Ask::Raise(n) => match self.panes.get(&n) {
                        Some(p) if p.shown => to_top(&p.window),
                        // It is still to be opened.
                        _ => self.raise = Some(n),
                    },
                    Ask::Maximize => p.window.set_maximized(!is_max(&p.window)),
                    Ask::Close => self.program.close(name),
                    Ask::MoveWindow => p.pull = Some((p.ui.pointer.unwrap_or_default(), None)),
                    Ask::ResizeWindow(e) => p.pull = Some((p.ui.pointer.unwrap_or_default(), Some(edge(e)))),
                    Ask::WindowMenu => {
                        #[cfg(all(unix, not(target_os = "macos")))]
                        {
                            let at = p.ui.pointer.unwrap_or_default();
                            let zoom = self.program.zoom();
                            p.window.show_window_menu(LogicalPosition::new(at.x * zoom, at.y * zoom));
                        }
                    }
                    Ask::Cursor(c) => p.window.set_cursor(cursor(c)),
                    Ask::Open(url) => {
                        let proxy = self.proxy.clone();
                        open_link(&url.clone(), move || drop(proxy.send_event(Signal::Unopened(url))));
                    }
                    Ask::Copy(t) => {
                        if let Some(c) = self.clipboard()
                            && let Err(e) = c.set_text(t)
                        {
                            log::warn!("copying failed: {e}");
                        }
                    }
                    Ask::CopySecret(t) => {
                        let (t, until) = (Zeroizing::new(t), now + LENT);
                        let Some(c) = self.clipboard() else { continue };
                        match copy_secret(c, &t) {
                            Ok(()) => {
                                let mark = self.marks.hash_one(t.as_str());
                                self.lent = Some(Lent { mark, changes: changes(), until });
                            }
                            Err(e) => log::warn!("copying failed: {e}"),
                        }
                    }
                    Ask::CopyPicture(p) => {
                        let crate::Picture::Pixels { width, height, data, .. } = p.at(0.0).0 else { continue };
                        #[cfg(all(unix, not(target_os = "macos")))]
                        let (width, height, data) = &light(*width, *height, data);
                        if let Some(c) = self.clipboard()
                            && let Err(e) = c.set_image(arboard::ImageData {
                                width: *width as usize,
                                height: *height as usize,
                                bytes: data.as_slice().into(),
                            })
                        {
                            log::warn!("copying failed: {e}");
                        }
                    }
                    Ask::Paste => self.paste(name),
                    _ => {}
                }
            }
        }
    }

    /// The program that has it may be slow to give it, so another thread asks. Until then everything that happens in the
    /// window waits, or Enter right after it would send a message without the picture.
    fn paste(&mut self, name: &str) {
        if self.waits.is_some() || self.clipboard().is_none() {
            return;
        }
        self.pastes += 1;
        let turn = self.pastes;
        self.waits = Some(Waits { window: name.into(), turn, until: self.now() + PATIENCE, then: Vec::new() });
        // A Mac wants to be asked here.
        if !cfg!(target_os = "macos") {
            let proxy = self.proxy.clone();
            let ask = move || {
                let got = arboard::Clipboard::new().map_or(Got::Nothing, |mut c| Got::from(&mut c));
                let _ = proxy.send_event(Signal::Got(turn, got));
            };
            if std::thread::Builder::new().name("paste".into()).spawn(ask).is_ok() {
                return;
            }
        }
        let got = self.clipboard().map_or(Got::Nothing, Got::from);
        self.got(turn, got);
    }

    fn got(&mut self, turn: u64, got: Got) {
        let now = self.now();
        let Some(w) = self.waits.take_if(|w| w.turn == turn) else { return };
        match got {
            Got::Text(t) => {
                if let Some(p) = self.panes.get_mut(&w.window) {
                    p.ui.type_text(&t, &mut self.program, now);
                }
            }
            Got::Other(o) => {
                let field = self.panes.get(&w.window).and_then(|p| p.ui.field_id()).unwrap_or_default();
                self.program.pasted(&w.window, &field, o);
            }
            Got::Nothing => {}
        }
        self.asks(&w.window);
        self.refresh();
        for e in w.then {
            self.input(&w.window, e);
        }
    }

    fn input(&mut self, name: &str, e: Event) {
        if let Some(w) = self.waits.as_mut().filter(|w| w.window == name) {
            if matches!((&e, w.then.last()), (Event::Move(_), Some(Event::Move(_)))) {
                w.then.pop();
            }
            return w.then.push(e);
        }
        let now = self.now();
        // What is typed right after a key that moved the focus belongs to the new place, even before it is drawn.
        if matches!(e, Event::Press(_) | Event::Text(_)) {
            self.look(name, now);
        }
        let Some(p) = self.panes.get_mut(name) else { return };
        p.ui.event(e, &mut self.program, now);
        self.asks(name);
        if let Some(p) = self.panes.get_mut(name)
            && p.ui.has_finished()
        {
            // It is allowed again with the next picture.
            forget_word(&p.window);
            p.window.set_ime_allowed(false);
            p.typing = false;
            p.draw_soon();
        }
        if self.panes.get(name).is_some_and(|p| p.ui.stale) {
            self.refresh();
        } else if let Some(p) = self.panes.get_mut(name)
            && p.ui.due(now).is_some_and(|d| d <= now)
        {
            p.draw_soon();
        }
        if let Some(p) = self.panes.get_mut(name)
            && p.ui.cursor != p.cursor
        {
            p.cursor = p.ui.cursor;
            p.window.set_cursor_visible(p.cursor != Cursor::None);
            p.window.set_cursor(cursor(p.cursor));
        }
    }

    /// The mouse is somewhere else in a window, in its pixels.
    fn moved(&mut self, name: &str, to: PhysicalPosition<f64>) {
        let zoom = self.program.zoom();
        let Some(p) = self.panes.get_mut(name) else { return };
        let at = to.to_logical::<f32>(p.window.scale_factor() * f64::from(zoom));
        let at = Point::new(at.x, at.y);
        #[cfg(target_os = "macos")]
        {
            p.at = to;
            if let Some((from, was)) = p.stretch {
                let size = (f64::from(was.width) + to.x - from.x, f64::from(was.height) + to.y - from.y);
                return stretch(&p.window, size, p.least);
            }
        }
        // A Mac has edges to pull at outside of the window. Elsewhere they go with the system's bar, which Warble's
        // windows don't have.
        let pulls = !cfg!(target_os = "macos")
            && p.spec.edges == Edges::Own
            && !p.down
            && !is_max(&p.window)
            && !is_full(&p.window);
        let edge = pulls.then(|| edge_at(to, p.window.inner_size(), p.window.scale_factor())).flatten();
        if edge != p.edge {
            p.edge = edge;
            p.window.set_cursor(edge.map_or_else(|| cursor(p.cursor), CursorIcon::from));
        }
        self.pull(name, Some(at));
        self.input(name, if edge.is_some() { Event::Leave } else { Event::Move(at) });
    }

    fn named(&self, id: WindowId) -> Option<String> {
        self.panes.iter().find(|(_, p)| p.window.id() == id).map(|(n, _)| n.clone())
    }
}

/// Tells the system's own history, its clipboard in the cloud and other programs that keep one to leave this out.
fn copy_secret(c: &mut arboard::Clipboard, text: &str) -> Result<(), arboard::Error> {
    #[cfg(target_os = "macos")]
    use arboard::SetExtApple as _;
    #[cfg(all(unix, not(target_os = "macos")))]
    use arboard::SetExtLinux as _;
    #[cfg(windows)]
    use arboard::SetExtWindows as _;
    let to = c.set().exclude_from_history();
    #[cfg(windows)]
    let to = to.exclude_from_cloud().exclude_from_monitoring();
    to.text(text)
}

/// X11 hands over no more than 16 MB at once, so a picture with more than that is made smaller. Anyone who wants all of it
/// can save it.
#[cfg(all(unix, not(target_os = "macos")))]
fn light(width: u32, height: u32, data: &[u8]) -> (u32, u32, Vec<u8>) {
    const MOST: f64 = 15_000_000.0;
    let mut now = (width, height, data.to_vec());
    // Without its compression, a small one fits already.
    while now.2.len() as f64 > MOST {
        let mut png = Vec::new();
        let to = image::codecs::png::PngEncoder::new(&mut png);
        let done = image::ImageEncoder::write_image(to, &now.2, now.0, now.1, image::ExtendedColorType::Rgba8);
        if done.is_err() || png.len() as f64 <= MOST {
            break;
        }
        let by = (MOST / png.len() as f64).sqrt() * 0.95;
        let (w, h) = ((f64::from(now.0) * by) as u32, (f64::from(now.1) * by) as u32);
        let Some(img) = image::RgbaImage::from_raw(now.0, now.1, now.2) else { return (width, height, data.to_vec()) };
        let img = image::imageops::thumbnail(&img, w.max(1), h.max(1));
        now = (img.width(), img.height(), img.into_raw());
    }
    now
}

/// Opens a link in the browser. Only web links, so nothing on the PC can be started by a message. `fails` runs if no browser
/// comes up.
fn open_link(url: &str, fails: impl FnOnce() + Send + 'static) {
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.chars().any(char::is_control) {
        return;
    }
    #[cfg(target_os = "windows")]
    let mut run = std::process::Command::new("rundll32");
    #[cfg(target_os = "windows")]
    run.arg("url.dll,FileProtocolHandler");
    #[cfg(target_os = "macos")]
    let mut run = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut run = std::process::Command::new("xdg-open");
    // What Warble itself was started with is of no use to the browser.
    #[cfg(all(unix, not(target_os = "macos")))]
    run.env_remove("XDG_ACTIVATION_TOKEN").env_remove("DESKTOP_STARTUP_ID");
    run.arg(url);
    opens(run, fails);
}

/// What is said this much later about opening a link was said by the browser when it was closed.
const OPENS: Duration = Duration::from_secs(10);

/// Starts what opens a link, and sees whether it does.
fn opens(mut run: std::process::Command, fails: impl FnOnce() + Send + 'static) {
    let began = Instant::now();
    match run.spawn() {
        // Someone has to wait for it, or it stays behind as a zombie.
        Ok(mut child) => drop(std::thread::spawn(move || {
            if child.wait().is_ok_and(|s| !s.success()) && began.elapsed() < OPENS {
                log::warn!("nothing opens links");
                fails();
            }
        })),
        Err(e) => {
            log::warn!("the browser could not be opened: {e}");
            fails();
        }
    }
}

impl<P: Program> ApplicationHandler<Signal<P::Wake>> for Runner<P> {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        self.sync(events);
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: StartCause) {
        let now = self.now();
        self.program.at(now);
        for p in self.panes.values_mut() {
            if p.in_sight() && p.later.is_none_or(|t| t <= now) && p.ui.due(now).is_some_and(|d| d <= now) {
                p.draw_soon();
            }
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, e: Signal<P::Wake>) {
        match e {
            Signal::Wake(w) => {
                self.program.woken(w);
                self.refresh();
            }
            Signal::Paint => {
                for p in self.panes.values_mut() {
                    if p.in_sight() && p.scene.video {
                        p.draw_soon();
                    }
                }
            }
            Signal::Reader(e) => {
                let Some(name) = self.named(e.window_id) else { return };
                let now = self.now();
                let zoom = self.program.zoom();
                let Some(p) = self.panes.get_mut(&name) else { return };
                match e.window_event {
                    accesskit_winit::WindowEvent::InitialTreeRequested => {
                        let scale = p.window.scale_factor() * f64::from(zoom);
                        p.tell(scale);
                    }
                    accesskit_winit::WindowEvent::ActionRequested(r) => {
                        p.ui.asked(&r, &mut self.program, now);
                        self.asks(&name);
                        self.refresh();
                    }
                    accesskit_winit::WindowEvent::AccessibilityDeactivated => {}
                }
            }
            Signal::Got(turn, got) => self.got(turn, got),
            Signal::Unopened(url) => {
                self.program.unopened(url);
                self.refresh();
            }
            #[cfg(windows)]
            Signal::Whole(id, c) => {
                if let Some(name) = self.named(id) {
                    self.input(&name, Event::Text(c.into()));
                }
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, id: WindowId, e: WindowEvent) {
        if self.begins && self.still.is_some() && is_done_by_someone(&e) {
            self.early.push((id, e));
            return;
        }
        let Some(name) = self.named(id) else { return };
        let zoom = self.program.zoom();
        let Some(p) = self.panes.get_mut(&name) else { return };
        p.reader.process_event(&p.window, &e);
        let scale = p.window.scale_factor() * f64::from(zoom);
        match e {
            WindowEvent::RedrawRequested => {
                let before = p.drew;
                self.draw(&name);
                self.asks(&name);
                // Windows asks for the topmost window first, every time. While something moves in it, the others would
                // never get their turn. So whoever has waited since before its last picture comes right after it.
                let late = |p: &Pane<P>| p.waits.is_some_and(|t| t < before || t.elapsed() > LATE);
                let other = self.panes.iter().filter(|(_, p)| late(p)).min_by_key(|(_, p)| p.waits);
                if let Some(name) = other.map(|(n, _)| n.clone()) {
                    self.draw(&name);
                    self.asks(&name);
                }
            }
            WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
                let size = p.window.inner_size();
                let was = std::mem::replace(&mut p.flat, size.width == 0 || size.height == 0);
                if was != p.flat {
                    self.program.seen(&name, p.in_sight());
                }
                p.ui.dirty = true;
                p.ui.stale = true;
                p.rests = p.shown.then_some(self.start.elapsed().as_secs_f64() + 0.25);
                self.draw(&name);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                // Everything just got larger or smaller, the window as well, and it may not fit the screen any more.
                p.rescaled = true;
                p.rests = p.shown.then_some(self.start.elapsed().as_secs_f64() + 0.25);
                self.refresh();
            }
            WindowEvent::ThemeChanged(_) => self.refresh(),
            WindowEvent::Occluded(c) => {
                p.covered = c;
                p.draw_soon();
                self.program.seen(&name, p.in_sight());
            }
            WindowEvent::CloseRequested => {
                self.settle(f64::INFINITY);
                self.program.close(&name);
                self.refresh();
            }
            WindowEvent::Focused(on) => {
                // X11 says so for a moment to a window under the mouse while it is put away, and never takes it back.
                #[cfg(all(unix, not(target_os = "macos")))]
                if on && p.window.is_minimized() == Some(true) {
                    return;
                }
                p.focused = on;
                if on {
                    self.program.seen(&name, true);
                }
                p.ui.awake = on;
                p.clock.screen(rate(&p.window));
                p.ui.still &= !on;
                p.caret = None;
                if !on {
                    self.input(&name, Event::Away);
                }
                self.program.focused(&name, on);
                self.refresh();
            }
            WindowEvent::CursorMoved { position, .. } => self.moved(&name, position),
            // Windows doesn't tell where the mouse is if it comes back to the very place where it was seen last.
            #[cfg(windows)]
            WindowEvent::CursorEntered { .. } => {
                if let Some(at) = mouse_at(&p.window) {
                    self.moved(&name, at);
                }
            }
            WindowEvent::CursorLeft { .. } => self.input(&name, Event::Leave),
            WindowEvent::Touch(t) => {
                let at = t.location.to_logical::<f32>(scale);
                let at = Point::new(at.x, at.y);
                let now = self.start.elapsed().as_secs_f64();
                for e in crate::touch::touch(&mut p.finger, (t.id, t.phase), at, now, |at| p.ui.goes_along(at)) {
                    self.input(&name, e);
                }
                if let Some(p) = self.panes.get_mut(&name) {
                    p.pull = None;
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                #[cfg(windows)]
                if let Some(at) = mouse_at(&p.window) {
                    self.moved(&name, at);
                }
                let Some(p) = self.panes.get_mut(&name) else { return };
                #[cfg(windows)]
                {
                    p.grip = on_screen(true);
                }
                let b = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                    _ => return,
                };
                if let Some(e) = p.edge.filter(|_| b == Button::Left && state == ElementState::Pressed) {
                    p.pull = Some((Point::new(f32::MIN, f32::MIN), Some(e)));
                    return self.pull(&name, None);
                }
                p.down = state == ElementState::Pressed;
                if p.down && p.holes {
                    self.program.pressed(&name);
                }
                if state == ElementState::Released {
                    p.pull = None;
                    #[cfg(target_os = "macos")]
                    {
                        p.stretch = None;
                    }
                    return self.input(&name, Event::Up(b));
                }
                let at = p.ui.pointer.unwrap_or_default();
                let (since, was, n, which) = p.clicks;
                let near = (at.x - was.x).abs() < 4.0 && (at.y - was.y).abs() < 4.0;
                let again = which == b && near && since.elapsed() < twice();
                let n = if again { n % 3 + 1 } else { 1 };
                p.clicks = (Instant::now(), at, n, b);
                self.input(&name, Event::Down(b, n));
                self.pull(&name, None);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (by, glide) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (Point::new(-x * 100.0, -y * 100.0), true),
                    MouseScrollDelta::PixelDelta(d) => {
                        let d = d.to_logical::<f32>(scale);
                        (Point::new(-d.x, -d.y), false)
                    }
                };
                let by = if p.ui.mods.shift && by.x == 0.0 { Point::new(by.y, 0.0) } else { by };
                self.input(&name, Event::Wheel(by, glide));
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                p.ui.mods = Mods { ctrl: s.control_key(), shift: s.shift_key(), alt: s.alt_key(), meta: s.super_key() };
            }
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                if event.state != ElementState::Pressed || is_synthetic {
                    return;
                }
                let plain = match event.key_without_modifiers() {
                    Code::Character(c) => c.chars().next().map(|c| latin(c, event.physical_key)),
                    _ => None,
                };
                let mods = p.ui.mods;
                // AltGr counts as Ctrl and Alt together, and types letters.
                let typed = !mods.meta && (mods.ctrl == mods.alt);
                let (first, text) = typed.then_some(event.text).flatten().map_or_else(Default::default, |t| parts(&t));
                if !first.is_empty() {
                    self.input(&name, Event::Text(first));
                }
                let press = Press { key: key(&event.logical_key), plain, mods, repeat: event.repeat, text };
                self.input(&name, Event::Press(press));
            }
            WindowEvent::Ime(Ime::Enabled) => p.caret = None,
            // What an input method still says about a word that was finished without it.
            WindowEvent::Ime(Ime::Commit(_) | Ime::Preedit(..)) if !p.typing => {}
            WindowEvent::Ime(Ime::Commit(t)) => self.input(&name, Event::Text(t)),
            WindowEvent::Ime(Ime::Preedit(t, _)) => {
                if t.is_empty() {
                    p.composes = false;
                } else if !std::mem::replace(&mut p.composes, true) && is_x11(&p.window) {
                    // Until here the input method may not have known that this field has the focus, and so not where it is.
                    (p.caret, p.nudge) = (None, true);
                }
                self.input(&name, Event::Pending(t));
            }
            WindowEvent::HoveredFile(f) => {
                p.files.push(f);
                let files = p.files.clone();
                self.program.files_over(&name, &files);
                self.refresh();
            }
            WindowEvent::HoveredFileCancelled => {
                p.files.clear();
                self.program.files_over(&name, &[]);
                self.refresh();
            }
            WindowEvent::DroppedFile(f) => {
                // They come one by one, and belong together in the order they come in.
                p.files.clear();
                if p.dropped.is_empty() {
                    p.drop_at =
                        mouse_now(&p.window).map(|at| at.to_logical::<f32>(scale)).map(|at| Point::new(at.x, at.y));
                }
                p.dropped.push(f);
            }
            _ => {}
        }
        self.sync(events);
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.take_back(true);
        if !self.program.done() {
            self.program.ending();
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let now = self.now();
        for (name, p) in &mut self.panes {
            if !p.dropped.is_empty() {
                let files = std::mem::take(&mut p.dropped);
                if p.drop_at.take().is_none_or(|at| p.ui.takes_files(at)) {
                    self.program.files_dropped(name, files);
                } else {
                    self.program.files_over(name, &[]);
                }
                p.ui.stale = true;
                p.draw_soon();
            }
            // A window that leaves full screen has its old size before it counts as back, and nothing else says that it is.
            #[cfg(target_os = "macos")]
            if p.full != is_full(&p.window) {
                (p.full, p.twice, p.ui.stale) = (!p.full, true, true);
                p.draw_soon();
            }
        }
        if let Some(w) = &self.waits
            && w.until <= now
        {
            log::info!("the clipboard took too long");
            self.got(w.turn, Got::Nothing);
        }
        if self.lent.as_ref().is_some_and(|l| l.until <= now) {
            self.take_back(false);
        }
        let mut c = Cx { now, ..Cx::default() };
        let due = self.program.tick(&mut c);
        self.due = due.next;
        if due.changed {
            self.refresh();
        }
        self.sync(events);
        // Until something shows, only what lacks them has to have the system's fonts.
        if !self.begins {
            self.take_fonts();
        }
        self.take_card();
        if self.begins {
            // Systems don't ask to draw a window that isn't shown yet.
            let some = self.still.is_some();
            let new = self.panes.iter().filter(|(_, p)| (!p.shown || some) && p.spec.visible).map(|(n, _)| n.clone());
            for name in new.collect::<Vec<_>>() {
                self.draw(&name);
            }
        }
        if !self.begins {
            for (id, e) in std::mem::take(&mut self.early) {
                self.window_event(events, id, e);
            }
        }
        if self.failed.is_some() {
            events.exit();
        }
        if self.again.is_some_and(|t| t <= now) {
            self.reopen();
        }
        if self.probe.as_ref().is_some_and(|p| p.over) {
            events.exit();
        }
        let first = self.program.windows().first().map(|(n, _)| n.clone());
        if let Some(name) = first.filter(|_| !c.asks.is_empty())
            && let Some(p) = self.panes.get_mut(&name)
        {
            p.ui.asks.append(&mut c.asks);
            self.asks(&name);
        }
        let rests = self.settle(now).min(self.tell_places(now));
        #[cfg(windows)]
        if now >= self.peeked + 1.0 && self.panes.values().any(|p| p.in_sight() && (p.ui.still || p.ui.goes_on())) {
            self.peeked = now;
            for p in self.panes.values_mut() {
                p.ui.still = p.in_sight() && !p.spec.top && p.ui.goes_on() && is_behind(&p.window);
            }
        }
        let frames = self.panes.values().filter(|p| p.in_sight()).filter_map(|p| {
            let due = p.ui.due(now)?;
            Some(match p.later {
                _ if due > now => due,
                // The system was asked to have it drawn already. This is only in case it forgets.
                _ if p.waits.is_some() => now + 0.1,
                Some(t) => t.max(now),
                None => now + 0.004,
            })
        });
        let waits = self.waits.as_ref().map(|w| w.until);
        let lent = self.lent.as_ref().map(|l| l.until);
        let next =
            frames.chain(self.due).chain(self.again).chain(waits).chain(lent).fold(f64::INFINITY, f64::min).min(rests);
        #[cfg(windows)]
        let next = if self.panes.values().any(|p| p.ui.still) { next.min(self.peeked + 1.0) } else { next };
        let next = if self.begins && now < EMPTY { next.min(EMPTY) } else { next };
        let next = if self.ahead.fonts.is_some() || self.card.is_some() { next.min(now + 0.02) } else { next };
        events.set_control_flow(if next.is_finite() {
            ControlFlow::WaitUntil(self.start + Duration::from_secs_f64(next.max(now)))
        } else {
            ControlFlow::Wait
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only what opens links itself says that there is no browser. One that runs until someone closes it is there.
    #[test]
    #[cfg(unix)]
    fn a_browser_that_is_missing() {
        let fails = |what: &str| {
            let (tell, told) = std::sync::mpsc::channel();
            opens(std::process::Command::new(what), move || tell.send(()).unwrap());
            told.recv_timeout(Duration::from_secs(5)).is_ok()
        };
        assert!(fails("false"));
        assert!(fails("/there/is/no/such/program"));
        assert!(!fails("true"));
    }

    #[test]
    fn shortcuts_on_every_layout() {
        let at = |k| PhysicalKey::Code(k);
        // Cyrillic, Greek, Hebrew and Arabic.
        for c in ['с', 'ψ', 'ב', 'ؤ'] {
            assert_eq!(latin(c, at(KeyCode::KeyC)), 'c');
        }
        // A layout that only moves the Latin letters keeps them where it has them.
        assert_eq!(latin('z', at(KeyCode::KeyY)), 'z');
        assert_eq!(latin('ł', at(KeyCode::KeyL)), 'ł');
        assert_eq!(latin('б', at(KeyCode::Comma)), ',');
        assert_eq!(latin('ё', at(KeyCode::IntlBackslash)), 'ё');
    }

    #[test]
    fn the_smallest_window_fits_the_screen() {
        let on = |w, h| least((552.0, 552.0), Some(LogicalSize::new(w, h)));
        assert_eq!(on(1920.0, 1080.0), (552.0, 552.0));
        // 1920 x 1080 at 200 %, and a narrow screen on its side.
        assert_eq!(on(960.0, 540.0), (552.0, 492.0));
        assert_eq!(on(540.0, 960.0), (540.0, 552.0));
        // Some systems don't say how large the screen is.
        assert_eq!(on(0.0, 0.0), (552.0, 552.0));
        assert_eq!(least((480.0, 480.0), None), (480.0, 480.0));
    }

    #[test]
    fn what_is_pulled_stays_on_the_mouse() {
        let (r, least) = ((100, 100, 900, 700), (480, 480));
        assert_eq!(pulled(r, (60, -20), None, least), (160, 80, 960, 680));
        assert_eq!(pulled(r, (60, -20), Some(ResizeDirection::West), least), (160, 100, 900, 700));
        assert_eq!(pulled(r, (60, -20), Some(ResizeDirection::NorthEast), least), (100, 80, 960, 700));
        // No smaller than it may be, and the other side stays where it is.
        assert_eq!(pulled(r, (600, 500), Some(ResizeDirection::NorthWest), least), (420, 220, 900, 700));
        assert_eq!(pulled(r, (-600, -500), Some(ResizeDirection::SouthEast), least), (100, 100, 580, 580));
    }

    #[test]
    fn windows_line_up_without_hiding_each_other() {
        for (screen, room) in
            [((1920.0, 1080.0), (454.0, 262.0)), ((1280.0, 720.0), (454.0, 262.0)), ((800.0, 600.0), (454.0, 262.0))]
        {
            let all: Vec<_> = (0..10).map(|n| in_line(n, room, screen)).collect();
            assert_eq!(all[0], (screen.0 - 16.0 - 454.0, 92.0), "the first is in the corner");
            assert!(all[1].1 > all[0].1 || rows(screen) == 1, "the next one is below it");
            for (i, a) in all.iter().enumerate() {
                assert!(all[..i].iter().all(|b| (a.0 - b.0).abs() >= 32.0 || (a.1 - b.1).abs() >= 32.0), "{all:?}");
                assert!(a.0 >= 0.0 && a.0 + 100.0 < screen.0 && a.1 + 100.0 < screen.1, "{all:?}");
            }
        }
        fn rows(screen: (f32, f32)) -> usize {
            ((screen.1 - 140.0) / 262.0) as usize
        }
    }

    #[test]
    fn a_window_goes_beside_the_one_that_is_there() {
        let screen = Rect::new(0.0, 0.0, 1920.0, 1040.0);
        let own = Rect::new(1450.0, 92.0, 440.0, 248.0);
        assert_eq!(beside(own, &[], screen), own);
        // Someone put them there so that they overlap a little.
        let near = Rect { x: own.x - 300.0, ..own };
        assert_eq!(beside(own, &[near], screen), own);
        let mut all = vec![own];
        for _ in 0..9 {
            let r = beside(own, &all, screen);
            assert!(all.iter().all(|o| shared(o, &r) == 0.0) && r.x >= 0.0 && r.bottom() <= 1040.0, "{r:?} {all:?}");
            all.push(r);
        }
        let small = Rect::new(0.0, 0.0, 600.0, 400.0);
        let here = Rect::new(100.0, 100.0, 440.0, 248.0);
        assert_eq!(beside(here, &[here], small), Rect::new(128.0, 128.0, 440.0, 248.0));
    }

    #[test]
    fn an_accent_is_typed_before_the_key_after_it() {
        assert_eq!(parts("'\r"), ("'".into(), None));
        assert_eq!(parts("\u{8}"), (String::new(), None));
        assert_eq!(parts("é"), (String::new(), Some("é".into())));
    }

    #[test]
    fn two_halves_make_a_character() {
        let mut h = Halves::default();
        // As one key after the other, which is how programs send them.
        assert_eq!([0x61, 0xd83d, 0xde00, 0x62].map(|u| h.take(u, false)), [None, None, Some('😀'), None]);
        // winit puts them together itself if they belong to the same key.
        assert_eq!((h.take(0xd83d, true), h.take(0xde00, false)), (None, None));
        // Something is missing.
        assert_eq!([0xde00, 0xd83d, 0x61, 0xde00, 0xd83d, 0xd83d, 0xde00].map(|u| h.take(u, false))[..6], [None; 6]);
    }

    #[test]
    fn finds_the_edge_to_pull_at() {
        use ResizeDirection::*;
        let at = |x: f64, y: f64| edge_at(PhysicalPosition::new(x, y), PhysicalSize::new(800, 600), 1.0);
        assert_eq!(at(400.0, 300.0), None);
        assert_eq!(at(10.0, 10.0), None, "only the very edge counts, also at a corner");
        assert_eq!((at(2.0, 300.0), at(798.0, 300.0)), (Some(West), Some(East)));
        assert_eq!((at(400.0, 0.0), at(400.0, 599.0)), (Some(North), Some(South)));
        assert_eq!((at(12.0, 1.0), at(799.0, 8.0)), (Some(NorthWest), Some(NorthEast)));
        assert_eq!((at(1.0, 590.0), at(790.0, 598.0)), (Some(SouthWest), Some(SouthEast)));
        // On a sharper screen, the same place has more pixels.
        assert_eq!(edge_at(PhysicalPosition::new(8.0, 300.0), PhysicalSize::new(800, 600), 2.0), Some(West));
    }
}
