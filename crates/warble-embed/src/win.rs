// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! WebView2, which comes with Windows, in a small window of its own inside of Warble's.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Once;

use raw_window_handle::RawWindowHandle;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BasicAuthenticationRequestedEventHandler,
    ContainsFullScreenElementChangedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DownloadStartingEventHandler, FocusChangedEventHandler, LaunchingExternalUriSchemeEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, CombineRgn, CreateEllipticRgn, CreateRectRgn, DeleteObject, GetStockObject, HBRUSH, HRGN, RGN_AND,
    RGN_DIFF, RGN_OR, SetWindowRgn,
};
use windows::Win32::System::Com::{CoTaskMemFree, IStream};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOP, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, Result as Win, w};

use crate::{APP, News, Place, Video, is_player, is_public, may_open};

const CLASS: PCWSTR = w!("Warble player");

pub fn works() -> bool {
    let mut v = PWSTR::null();
    // SAFETY: the text is given back right away, and nothing keeps it.
    unsafe {
        let ok = GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &raw mut v).is_ok() && !v.is_null();
        CoTaskMemFree(Some(v.0.cast_const().cast()));
        ok
    }
}

/// Takes a text that WebView2 has made.
fn text(get: impl FnOnce(*mut PWSTR) -> Win<()>) -> String {
    let mut t = PWSTR::null();
    match get(&raw mut t) {
        Ok(()) => take_pwstr(t),
        Err(_) => String::new(),
    }
}

struct Inner {
    parent: HWND,
    /// Holds the player and cuts it to shape.
    host: HWND,
    tell: Box<dyn Fn(News)>,
    engine: RefCell<Option<(ICoreWebView2Controller, ICoreWebView2)>>,
    place: RefCell<Option<Place>>,
    ready: Cell<bool>,
    dir: PathBuf,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // SAFETY: both belong to this player, and nothing uses them after it.
        unsafe {
            if let Some((c, _)) = self.engine.take() {
                let _ = c.Close();
            }
            let _ = DestroyWindow(self.host);
        }
        // It was a private window, but the engine still leaves files behind. It needs a moment to let go of them.
        let dir = std::mem::take(&mut self.dir);
        let _ = std::thread::Builder::new().name("player".into()).spawn(move || {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                    return;
                }
            }
            log::info!("what a player left behind goes away later");
        });
    }
}

pub struct Player(Rc<Inner>);

unsafe extern "system" fn proc(w: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    // SAFETY: everything is handed on as it came.
    unsafe { DefWindowProcW(w, m, a, b) }
}

fn host(parent: HWND) -> Win<HWND> {
    static ONCE: Once = Once::new();
    // SAFETY: the class and its name live as long as the program does.
    unsafe {
        let app = GetModuleHandleW(None)?.into();
        ONCE.call_once(|| {
            let back = HBRUSH(GetStockObject(BLACK_BRUSH).0);
            let c = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: app,
                hbrBackground: back,
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&raw const c);
        });
        let style = WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!(""), style, 0, 0, 16, 9, Some(parent), None, Some(app), None)
    }
}

impl Player {
    pub fn open(on: RawWindowHandle, video: &Video, dir: &Path, tell: Box<dyn Fn(News)>) -> Result<Self, String> {
        let RawWindowHandle::Win32(h) = on else { return Err("this is no window of Windows".into()) };
        let parent = HWND(h.hwnd.get() as *mut _);
        // Every player has a folder of its own, because the last one may still be busy with cleaning up.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let dir = dir.join(now.as_millis().to_string());
        let inner = Rc::new(Inner {
            parent,
            host: host(parent).map_err(|e| e.to_string())?,
            tell,
            engine: RefCell::default(),
            place: RefCell::default(),
            ready: Cell::new(false),
            dir,
        });
        start(&inner, video.player()).map_err(|e| e.to_string())?;
        Ok(Self(inner))
    }

    pub fn place(&self, at: Option<&Place>) {
        if self.0.place.borrow().as_ref() != at {
            *self.0.place.borrow_mut() = at.cloned();
            self.0.settle();
        }
    }

    pub fn let_go(&self) {
        // SAFETY: the window is there as long as the player.
        let _ = unsafe { SetFocus(Some(self.0.parent)) };
    }
}

/// Starts the engine, which answers later, and then goes on with [`engine`].
fn start(inner: &Rc<Inner>, address: String) -> Win<()> {
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: nobody else has the options yet. Play was already pressed, in Warble.
    unsafe { options.set_additional_browser_arguments("--autoplay-policy=no-user-gesture-required".into()) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let weak = Rc::downgrade(inner);
    let made = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |r, env| {
        let Some(me) = weak.upgrade() else { return Ok(()) };
        let next = || -> Win<()> {
            r?;
            let env = env.ok_or_else(windows::core::Error::empty)?;
            let env10: ICoreWebView2Environment10 = env.cast()?;
            let weak = Rc::downgrade(&me);
            let made = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |r, c| {
                let Some(me) = weak.upgrade() else {
                    // It was closed before it had opened.
                    if let Some(c) = c {
                        // SAFETY: nothing else has it.
                        let _ = unsafe { c.Close() };
                    }
                    return Ok(());
                };
                let next = || r.and_then(|()| engine(&me, &env, c.ok_or_else(windows::core::Error::empty)?, &address));
                if let Err(e) = next() {
                    log::warn!("the player can't start: {e}");
                    (me.tell)(News::Gone);
                }
                Ok(())
            }));
            // SAFETY: the window lives as long as the player, which closes the engine first.
            unsafe {
                let o = env10.CreateCoreWebView2ControllerOptions()?;
                o.SetIsInPrivateModeEnabled(true)?;
                env10.CreateCoreWebView2ControllerWithOptions(me.host, &o, &made)
            }
        };
        if let Err(e) = next() {
            log::warn!("the engine for the player can't start: {e}");
            (me.tell)(News::Gone);
        }
        Ok(())
    }));
    // SAFETY: the texts are copied before it returns.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &HSTRING::from(inner.dir.as_path()), &options, &made)
    }
}

/// Locks the engine down and opens the player in it. If any of this can't be done, there is no player.
fn engine(me: &Rc<Inner>, env: &ICoreWebView2Environment, c: ICoreWebView2Controller, address: &str) -> Win<()> {
    // SAFETY: these are plain calls to objects that are alive, on the thread that made them.
    unsafe {
        let view = c.CoreWebView2()?;
        let s = view.Settings()?;
        s.SetAreDevToolsEnabled(false)?;
        s.SetAreDefaultContextMenusEnabled(false)?;
        s.SetAreDefaultScriptDialogsEnabled(false)?;
        s.SetAreHostObjectsAllowed(false)?;
        s.SetIsStatusBarEnabled(false)?;
        s.SetIsWebMessageEnabled(false)?;
        s.SetIsZoomControlEnabled(false)?;
        let s: ICoreWebView2Settings4 = s.cast()?;
        s.SetAreBrowserAcceleratorKeysEnabled(false)?;
        s.SetIsPasswordAutosaveEnabled(false)?;
        s.SetIsGeneralAutofillEnabled(false)?;
        let black = COREWEBVIEW2_COLOR { A: 255, R: 0, G: 0, B: 0 };
        c.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(black)?;
        c.SetIsVisible(false)?;
        rules(me, env, &view)?;
        watch(me, &c, &view)?;
        *me.engine.borrow_mut() = Some((c, view.clone()));
        me.settle();
        view.Navigate(&HSTRING::from(address))
    }
}

/// What the page may not do.
fn rules(me: &Rc<Inner>, env: &ICoreWebView2Environment, view: &ICoreWebView2) -> Win<()> {
    let mut t = 0i64;
    // SAFETY: as in `engine`. The handlers hold on to nothing that keeps the player open.
    unsafe {
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, a| {
                let Some(a) = a else { return Ok(()) };
                let to = text(|t| a.Uri(t));
                a.SetCancel(!is_player(&to))
            })),
            &raw mut t,
        )?;
        view.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, a| {
                let Some(a) = a else { return Ok(()) };
                let to = text(|t| a.Uri(t));
                a.SetCancel(!is_public(&to))
            })),
            &raw mut t,
        )?;
        view.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        let env = env.clone();
        view.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, a| {
                let Some(a) = a else { return Ok(()) };
                let r = a.Request()?;
                let to = text(|t| r.Uri(t));
                if !is_public(&to) {
                    let no = env.CreateWebResourceResponse(None::<&IStream>, 403, w!("No"), w!(""))?;
                    return a.SetResponse(&no);
                }
                if is_player(&to) {
                    // The engine drops this one from the request that Warble starts with.
                    r.Headers()?.SetHeader(w!("Referer"), &HSTRING::from(APP))?;
                }
                Ok(())
            })),
            &raw mut t,
        )?;
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, a| {
                a.map_or(Ok(()), |a| a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY))
            })),
            &raw mut t,
        )?;
        let weak = Rc::downgrade(me);
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, a| {
                let Some(a) = a else { return Ok(()) };
                a.SetHandled(true)?;
                let mut asked = BOOL(0);
                a.IsUserInitiated(&raw mut asked)?;
                let to = text(|t| a.Uri(t));
                if asked.as_bool() && may_open(&to) {
                    say(&weak, News::Open(to));
                }
                Ok(())
            })),
            &raw mut t,
        )?;
        view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, a| {
                let Some(a) = a else { return Ok(()) };
                a.SetHandled(true)?;
                a.SetCancel(true)
            })),
            &raw mut t,
        )?;
        view.cast::<ICoreWebView2_10>()?.add_BasicAuthenticationRequested(
            &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, a| a.map_or(Ok(()), |a| a.SetCancel(true)))),
            &raw mut t,
        )?;
        view.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, a| a.map_or(Ok(()), |a| a.SetCancel(true)))),
            &raw mut t,
        )
    }
}

/// What Warble wants to hear about.
fn watch(me: &Rc<Inner>, c: &ICoreWebView2Controller, view: &ICoreWebView2) -> Win<()> {
    let mut t = 0i64;
    let weak = || Rc::downgrade(me);
    // SAFETY: as in `rules`.
    unsafe {
        let w = weak();
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, a| {
                let mut ok = BOOL(0);
                if let Some(a) = a {
                    a.IsSuccess(&raw mut ok)?;
                }
                if let Some(me) = w.upgrade().filter(|_| ok.as_bool()) {
                    me.ready.set(true);
                    me.settle();
                }
                say(&w, if ok.as_bool() { News::Ready } else { News::Gone });
                Ok(())
            })),
            &raw mut t,
        )?;
        let w = weak();
        view.add_ContainsFullScreenElementChanged(
            &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |v, _| {
                let mut full = BOOL(0);
                if let Some(v) = v {
                    v.ContainsFullScreenElement(&raw mut full)?;
                }
                say(&w, News::Full(full.as_bool()));
                Ok(())
            })),
            &raw mut t,
        )?;
        let w = weak();
        view.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, a| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(a) = a {
                    a.ProcessFailedKind(&raw mut kind)?;
                }
                // The engine starts its helpers again by itself.
                if matches!(
                    kind,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                        | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                ) {
                    say(&w, News::Gone);
                }
                Ok(())
            })),
            &raw mut t,
        )?;
        let w = weak();
        c.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, a| {
                let Some(a) = a else { return Ok(()) };
                let (mut kind, mut key) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0u32);
                a.KeyEventKind(&raw mut kind)?;
                a.VirtualKey(&raw mut key)?;
                let held = |k: u16| GetKeyState(i32::from(k)) < 0;
                let down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
                // AltGr counts as both.
                if down
                    && held(VK_CONTROL.0)
                    && !held(VK_MENU.0)
                    && let Some(k) = shortcut(key)
                {
                    a.SetHandled(true)?;
                    say(&w, News::Shortcut(k, held(VK_SHIFT.0)));
                }
                Ok(())
            })),
            &raw mut t,
        )?;
        for on in [true, false] {
            let w = weak();
            let h = FocusChangedEventHandler::create(Box::new(move |_, _| {
                say(&w, News::Focus(on));
                Ok(())
            }));
            if on { c.add_GotFocus(&h, &raw mut t)? } else { c.add_LostFocus(&h, &raw mut t)? }
        }
    }
    Ok(())
}

/// The letter or digit of a key that is Warble's and not the player's together with Ctrl.
fn shortcut(key: u32) -> Option<char> {
    // These numbers are those of the characters. Others that look like small letters are the keys of the number pad.
    let k = u8::try_from(key).ok().filter(|k| k.is_ascii_digit() || k.is_ascii_uppercase())?;
    // Text on the page can still be picked and copied.
    Some(k.to_ascii_lowercase().into()).filter(|k| !"acvx".contains(*k))
}

fn say(me: &Weak<Inner>, n: News) {
    if let Some(me) = me.upgrade() {
        (me.tell)(n);
    }
}

impl Inner {
    /// Puts the player where it belongs.
    fn settle(&self) {
        let place = self.place.borrow();
        let at = place.as_ref().filter(|p| self.ready.get() && p.seen[2] >= 1.0 && p.seen[3] >= 1.0);
        // SAFETY: the window is this player's own, and it takes the shape it is given.
        unsafe {
            let Some(p) = at else {
                let _ = ShowWindow(self.host, SW_HIDE);
                return;
            };
            let [x, y, w, h] = p.rect.map(|v| v.round() as i32);
            let _ = SetWindowRgn(self.host, Some(shape(p)), true);
            let _ = SetWindowPos(self.host, Some(HWND_TOP), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            if let Some((c, _)) = &*self.engine.borrow() {
                // It was made in a window that didn't show yet, and doesn't notice by itself that it does now.
                let _ = c.SetIsVisible(true);
                let _ = c.SetBounds(RECT { left: 0, top: 0, right: w, bottom: h });
                let _ = c.NotifyParentWindowPositionChanged();
            }
        }
    }
}

/// The part of a player that is to be seen, measured from its corner.
fn shape(p: &Place) -> HRGN {
    let edges = |a: &[f32; 4]| {
        let (x, y) = (a[0] - p.rect[0], a[1] - p.rect[1]);
        [x, y, x + a[2], y + a[3]].map(|v| v.round() as i32)
    };
    // SAFETY: what is made here is deleted here, except for the region that is given away.
    unsafe {
        let [l, t, r, b] = edges(&p.seen);
        let all = CreateRectRgn(l, t, r, b);
        let d = (p.round * 2.0).round() as i32;
        // The corners are only round where the player itself begins, not where it is scrolled away.
        if d > 1 && t == 0 {
            for (x, from) in [(l, l), (r - d, r - d / 2)] {
                let square = CreateRectRgn(from, t, from + d / 2, t + d / 2);
                let part = CreateRectRgn(0, 0, 0, 0);
                let circle = CreateEllipticRgn(x, t, x + d + 1, t + d + 1);
                CombineRgn(Some(part), Some(square), Some(circle), RGN_AND);
                CombineRgn(Some(all), Some(all), Some(square), RGN_DIFF);
                CombineRgn(Some(all), Some(all), Some(part), RGN_OR);
                for o in [square, part, circle] {
                    let _ = DeleteObject(o.into());
                }
            }
        }
        for u in &p.under {
            let [l, t, r, b] = edges(u);
            let cut = CreateRectRgn(l, t, r, b);
            CombineRgn(Some(all), Some(all), Some(cut), RGN_DIFF);
            let _ = DeleteObject(cut.into());
        }
        all
    }
}
