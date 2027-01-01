// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! macOS has two ways. The system itself watches shortcuts with modifiers and F keys. A single key such as V needs a
//! look at the keyboard, which the system allows only after asking. Mouse buttons need no leave.
//!
//! It keeps quiet about the keyboard while someone types a password. What is held then would seem to be held forever, so
//! as long as something is, the system is also asked about it.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2_core_foundation::{
    CFDictionary, CFMachPort, CFNotificationCenter, CFNotificationName, CFNotificationSuspensionBehavior, CFRetained,
    CFRunLoop, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventMask, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType, CGMouseButton, CGPreflightListenEventAccess,
    CGRequestListenEventAccess,
};

use crate::Combo;
use crate::keys::{Plan, Shared};
use crate::places::Places;

pub struct Sys {
    /// It goes first, so that nobody calls for the rest any more.
    _ear: Ear,
    system: Rc<RefCell<System>>,
    tap: Option<Tap>,
    look: Option<Look>,
    asked: bool,
}

/// The name of a place for the library that hands a shortcut to the system. It has its own names for them, which are the
/// ones of a keyboard for English.
fn code(at: u16) -> Option<Code> {
    use Code::*;
    const LOW: [Code; 50] = [
        KeyA,
        KeyS,
        KeyD,
        KeyF,
        KeyH,
        KeyG,
        KeyZ,
        KeyX,
        KeyC,
        KeyV,
        IntlBackslash,
        KeyB,
        KeyQ,
        KeyW,
        KeyE,
        KeyR,
        KeyY,
        KeyT,
        Digit1,
        Digit2,
        Digit3,
        Digit4,
        Digit6,
        Digit5,
        Equal,
        Digit9,
        Digit7,
        Minus,
        Digit8,
        Digit0,
        BracketRight,
        KeyO,
        KeyU,
        BracketLeft,
        KeyI,
        KeyP,
        Enter,
        KeyL,
        KeyJ,
        Quote,
        KeyK,
        Semicolon,
        Backslash,
        Comma,
        Slash,
        KeyN,
        KeyM,
        Period,
        Tab,
        Space,
    ];
    Some(match at {
        0x32 => Backquote,
        0x60 => F5,
        0x61 => F6,
        0x62 => F7,
        0x63 => F3,
        0x64 => F8,
        0x65 => F9,
        0x67 => F11,
        0x69 => F13,
        0x6a => F16,
        0x6b => F14,
        0x6d => F10,
        0x6f => F12,
        0x71 => F15,
        0x73 => Home,
        0x74 => PageUp,
        0x75 => Delete,
        0x76 => F4,
        0x77 => End,
        0x78 => F2,
        0x79 => PageDown,
        0x7a => F1,
        0x7b => ArrowLeft,
        0x7c => ArrowRight,
        0x7d => ArrowDown,
        0x7e => ArrowUp,
        _ => *LOW.get(usize::from(at))?,
    })
}

/// Whether the system watches a shortcut by itself. Without a modifier, it would take the key from everyone.
fn is_watched(c: &Combo) -> bool {
    let f = c.key.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok());
    c.is_keyboard() && (f || c.ctrl || c.alt) && place(&c.key).and_then(code).is_some()
}

/// A shortcut for the system, if it can watch it by itself.
fn hotkey(c: &Combo) -> Option<HotKey> {
    if !is_watched(c) {
        return None;
    }
    let mut m = Modifiers::empty();
    m.set(Modifiers::META, c.ctrl);
    m.set(Modifiers::ALT, c.alt);
    m.set(Modifiers::SHIFT, c.shift);
    Some(HotKey::new(Some(m), place(&c.key).and_then(code)?))
}

/// The layout that is on. Only the thread of the windows may ask the system for it, and others need it too.
static PLACES: RwLock<Option<Places>> = RwLock::new(None);

fn with<T>(f: impl FnOnce(&Places) -> T) -> T {
    match &*PLACES.read().unwrap_or_else(PoisonError::into_inner) {
        Some(p) => f(p),
        None => f(&Places::new(|_| None)),
    }
}

fn place(key: &str) -> Option<u16> {
    with(|p| p.find(key))
}

/// Looks which layout is on, and returns whether that is news. Has to be called on the thread of the windows.
fn look_again() -> bool {
    let new = Some(layout::places());
    let mut p = PLACES.write().unwrap_or_else(PoisonError::into_inner);
    std::mem::replace(&mut *p, new.clone()) != new
}

/// What the system says about the layout of the keyboard.
mod layout {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2_core_foundation::{CFData, CFRetained, CFString, CFType};

    use crate::places::Places;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: &'static CFString;
        pub static kTISNotifySelectedKeyboardInputSourceChanged: &'static CFString;
        fn TISCopyCurrentKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
        fn TISGetInputSourceProperty(source: &CFType, key: &CFString) -> *const CFData;
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            layout: *const c_void,
            code: u16,
            action: u16,
            modifiers: u32,
            keyboard: u32,
            options: u32,
            dead: *mut u32,
            most: usize,
            len: *mut usize,
            out: *mut u16,
        ) -> i32;
    }

    /// For showing a key, and not for writing with it.
    const DISPLAY: u16 = 3;
    /// A key that waits for the next one, such as an accent, says what it is at once.
    const NO_DEAD_KEYS: u32 = 1;

    /// Has to be called on the thread of the windows.
    pub fn places() -> Places {
        // SAFETY: this is the thread for it, and what it returns is ours to release.
        let source = unsafe { TISCopyCurrentKeyboardLayoutInputSource().map(|s| CFRetained::from_raw(s)) };
        // SAFETY: it belongs to the source, which lives until the end of this function.
        let data = source
            .as_ref()
            .and_then(|s| unsafe { TISGetInputSourceProperty(s, kTISPropertyUnicodeKeyLayoutData).as_ref() });
        let Some(data) = data else {
            log::warn!("the system doesn't say which keyboard layout is on");
            return Places::new(|_| None);
        };
        // SAFETY: a plain question.
        let keyboard = unsafe { LMGetKbdType() };
        Places::new(|code| {
            let (mut dead, mut len, mut out) = (0, 0, [0u16; 8]);
            // SAFETY: the layout lives as long as its source, and the sizes are those of the buffer.
            let r = unsafe {
                UCKeyTranslate(
                    data.byte_ptr().cast(),
                    code,
                    DISPLAY,
                    0,
                    keyboard.into(),
                    NO_DEAD_KEYS,
                    &mut dead,
                    out.len(),
                    &mut len,
                    out.as_mut_ptr(),
                )
            };
            (r == 0).then(|| char::decode_utf16(out.into_iter().take(len)).next()?.ok())?
        })
    }
}

/// A shortcut that the system watches, and who wants to know when it is used.
struct Given {
    id: u32,
    number: usize,
    to: Arc<Shared>,
}

/// All of them as they are right now. Only the first function that [`GlobalHotKeyEvent`] gets is ever called, so that one
/// has to look here each time.
static GIVEN: Mutex<Vec<Given>> = Mutex::new(vec![]);

/// The system says that the shortcut with this id went down or up.
fn used(id: u32, down: bool) {
    let found = {
        let all = GIVEN.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter().find(|g| g.id == id).map(|g| (g.to.clone(), g.number))
    };
    if let Some((to, number)) = found {
        to.shortcut(number, down);
    }
}

/// The shortcuts that the system watches.
struct System {
    shared: Arc<Shared>,
    manager: Option<GlobalHotKeyManager>,
    want: Vec<Combo>,
    set: Vec<HotKey>,
}

impl System {
    /// Gives the system all of them anew, each at the place where its key is now.
    fn give(&mut self) {
        let Some(m) = &self.manager else { return };
        let _ = m.unregister_all(&std::mem::take(&mut self.set));
        let mut ids = vec![];
        for (i, k) in self.want.iter().enumerate().filter_map(|(i, c)| Some((i, hotkey(c)?))) {
            match m.register(k) {
                Ok(()) => {
                    ids.push(Given { id: k.id(), number: i, to: self.shared.clone() });
                    self.set.push(k);
                }
                Err(e) => log::warn!("another app has this shortcut: {e}"),
            }
        }
        *GIVEN.lock().unwrap_or_else(PoisonError::into_inner) = ids;
    }
}

/// Hears when someone switches to another layout, until this is dropped.
struct Ear(Rc<RefCell<System>>);

impl Ear {
    fn start(system: Rc<RefCell<System>>) -> Self {
        let me = Self(system);
        if let Some(c) = CFNotificationCenter::distributed_center() {
            // SAFETY: the function has the type the system wants, and what it gets is there until `drop` ends this.
            unsafe {
                c.add_observer(
                    me.at(),
                    Some(switched),
                    Some(layout::kTISNotifySelectedKeyboardInputSourceChanged),
                    std::ptr::null(),
                    CFNotificationSuspensionBehavior::DeliverImmediately,
                );
            }
        }
        me
    }

    fn at(&self) -> *const c_void {
        Rc::as_ptr(&self.0).cast()
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        if let Some(c) = CFNotificationCenter::distributed_center() {
            // SAFETY: the same pointer as in `start`, and it is only compared.
            unsafe { c.remove_every_observer(self.at()) };
        }
    }
}

/// The system calls this on the thread of the windows, where the observer was added.
unsafe extern "C-unwind" fn switched(
    _: *mut CFNotificationCenter,
    me: *mut c_void,
    _: *const CFNotificationName,
    _: *const c_void,
    _: *const CFDictionary,
) {
    // SAFETY: `Ear` holds it, and takes the observer away before it lets go.
    let me = unsafe { &*me.cast::<RefCell<System>>().cast_const() };
    if look_again()
        && let Ok(mut s) = me.try_borrow_mut()
    {
        // What is held had another name until now.
        s.shared.let_go();
        s.give();
    }
}

impl Sys {
    pub fn start(shared: &Arc<Shared>) -> Self {
        look_again();
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| used(e.id, e.state == HotKeyState::Pressed)));
        let manager =
            GlobalHotKeyManager::new().map_err(|e| log::warn!("no shortcuts outside of the window: {e}")).ok();
        let system = Rc::new(RefCell::new(System { shared: shared.clone(), manager, want: vec![], set: vec![] }));
        Self { _ear: Ear::start(system.clone()), system, tap: None, look: None, asked: false }
    }

    pub fn plan(&mut self, shared: &Arc<Shared>, p: &Plan) {
        {
            let mut s = self.system.borrow_mut();
            s.want = if p.on && !p.record { p.want.clone() } else { vec![] };
            s.give();
        }
        let single = p.on && p.want.iter().any(|c| c.is_keyboard() && !is_watched(c));
        let mut keys = single || p.record && p.keyboard();
        if keys && !CGPreflightListenEventAccess() {
            if single && p.may_ask && !self.asked {
                self.asked = true;
                CGRequestListenEventAccess();
            }
            keys = false;
        }
        let need = (keys, p.mouse());
        if self.tap.as_ref().map_or((false, false), |t| t.what) != need {
            self.tap = None;
            if need.0 || need.1 {
                self.tap = Some(Tap::start(shared.clone(), need));
            }
        }
        if !p.on {
            self.look = None;
        } else if self.look.is_none() {
            self.look = Some(Look::start(shared.clone()));
        }
    }
}

/// Asks the system a few times a second whether what is down still is, until this is dropped.
struct Look(Arc<AtomicBool>);

impl Look {
    fn start(shared: Arc<Shared>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let end = stop.clone();
        let _ = std::thread::Builder::new().name("held".into()).spawn(move || {
            // Only what the system knows is down can go up. Without leave to look at the keyboard, it may never tell.
            let mut sure: Vec<Combo> = vec![];
            while !end.load(Ordering::Relaxed) {
                let (down, up): (Vec<_>, Vec<_>) = shared.down().into_iter().partition(is_down);
                if up.iter().any(|c| sure.contains(c)) {
                    shared.let_go();
                    sure.clear();
                } else {
                    sure = down;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        Self(stop)
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Whether the key that finishes a shortcut is held, by a hand or by another program.
fn is_down(c: &Combo) -> bool {
    let all = [CGEventSourceStateID::HIDSystemState, CGEventSourceStateID::CombinedSessionState];
    let key = |k: u16| all.iter().any(|s| CGEventSource::key_state(*s, k));
    let button = |b: u32| all.iter().any(|s| CGEventSource::button_state(*s, CGMouseButton(b)));
    match &*c.key {
        "Middle mouse" => button(2),
        k if c.is_mouse() => k[6..].parse::<u32>().is_ok_and(|n| n > 0 && button(n - 1)),
        // It is down for as long as its light is on.
        "Caps Lock" => all.iter().any(|s| CGEventSource::flags_state(*s).0 & 0x0001_0000 != 0),
        k => codes(k).any(key),
    }
}

/// The places on the keyboard of a key, which are two for a modifier without its side.
fn codes(key: &str) -> impl Iterator<Item = u16> {
    const SIDES: [(&str, u16); 6] = [
        ("Left Ctrl", 0x37),
        ("Right Ctrl", 0x36),
        ("Left Shift", 0x38),
        ("Right Shift", 0x3c),
        ("Left Alt", 0x3a),
        ("Right Alt", 0x3d),
    ];
    let sides = SIDES.into_iter().filter(move |(n, _)| *n == key || n.split_once(' ').is_some_and(|n| n.1 == key));
    sides.map(|s| s.1).chain(place(key))
}

struct Tap {
    what: (bool, bool),
    stop: std::sync::mpsc::Receiver<Loop>,
}

/// The loop of the tap's thread, so that it can be ended from here.
struct Loop(CFRetained<CFRunLoop>);

// SAFETY: stopping a run loop is allowed from any thread, and nothing else is done with it.
unsafe impl Send for Loop {}

struct Inside {
    shared: Arc<Shared>,
    /// Shortcuts that the system watches itself come from there.
    port: Option<CFRetained<CFMachPort>>,
    flags: CGEventFlags,
}

impl Tap {
    fn start(shared: Arc<Shared>, what: (bool, bool)) -> Self {
        let (tx, stop) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("shortcuts".into()).spawn(move || watch(shared, what, &tx));
        Self { what, stop }
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        if let Ok(l) = self.stop.recv_timeout(Duration::from_millis(500)) {
            l.0.stop();
        }
    }
}

fn watch(shared: Arc<Shared>, what: (bool, bool), tx: &std::sync::mpsc::Sender<Loop>) {
    let bit = |t: CGEventType| -> CGEventMask { 1 << t.0 };
    let mut mask = 0;
    if what.0 {
        mask |= bit(CGEventType::KeyDown) | bit(CGEventType::KeyUp) | bit(CGEventType::FlagsChanged);
    }
    if what.1 {
        mask |= bit(CGEventType::OtherMouseDown) | bit(CGEventType::OtherMouseUp);
    }
    let mut inside = Box::new(Inside { shared, port: None, flags: CGEventFlags(0) });
    let me: *mut Inside = &raw mut *inside;
    // SAFETY: the callback has the type the system wants, and `inside` lives until the loop has ended.
    let port = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            mask,
            Some(heard),
            me.cast(),
        )
    };
    let Some(port) = port else { return log::warn!("the system tells nothing about keys") };
    let (Some(source), Some(this)) = (CFMachPort::new_run_loop_source(None, Some(&port), 0), CFRunLoop::current())
    else {
        return;
    };
    inside.port = Some(port);
    // SAFETY: the name of the mode is a constant of the system.
    this.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    if tx.send(Loop(this)).is_ok() {
        CFRunLoop::run();
    }
    if let Some(p) = inside.port.take() {
        p.invalidate();
    }
}

unsafe extern "C-unwind" fn heard(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    me: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `watch` hands over its own `Inside`, and only its thread calls this.
    let me = unsafe { &mut *me.cast::<Inside>() };
    // SAFETY: the event is there until this returns.
    let e = unsafe { event.as_ref() };
    match kind {
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            me.shared.let_go();
            if let Some(p) = &me.port {
                CGEvent::tap_enable(p, true);
            }
        }
        CGEventType::KeyDown | CGEventType::KeyUp => {
            let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode);
            let name = with(|p| p.name(u16::try_from(code).ok()?).map(str::to_owned));
            if let Some(n) = name {
                me.shared.key(&n, kind == CGEventType::KeyDown);
            }
        }
        CGEventType::FlagsChanged => {
            let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode);
            let flags = CGEvent::flags(Some(e));
            // The low bits tell the left and the right key apart.
            let (n, bit) = match code {
                0x37 => ("Left Ctrl", 0x08),
                0x36 => ("Right Ctrl", 0x10),
                0x38 => ("Left Shift", 0x02),
                0x3c => ("Right Shift", 0x04),
                0x3a => ("Left Alt", 0x20),
                0x3d => ("Right Alt", 0x40),
                0x39 => ("Caps Lock", 0x0001_0000),
                _ => return event.as_ptr(),
            };
            if (flags.0 ^ me.flags.0) & bit != 0 {
                me.shared.key(n, flags.0 & bit != 0);
            }
            me.flags = flags;
        }
        CGEventType::OtherMouseDown | CGEventType::OtherMouseUp => {
            let b = CGEvent::integer_value_field(Some(e), CGEventField::MouseEventButtonNumber);
            let n = if b == 2 { "Middle mouse".to_owned() } else { format!("Mouse {}", b + 1) };
            me.shared.key(&n, kind == CGEventType::OtherMouseDown);
        }
        _ => {}
    }
    event.as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Heard;

    #[test]
    fn a_changed_shortcut_counts_at_once() {
        let (tx, heard) = std::sync::mpsc::channel();
        let to = Arc::new(Shared::new(move |h| tx.send(h).unwrap()));
        let give = |all: &[(u32, usize)]| {
            *GIVEN.lock().unwrap() =
                all.iter().map(|(id, number)| Given { id: *id, number: *number, to: to.clone() }).collect();
        };
        // Nothing is given before someone is in voice.
        give(&[]);
        used(7, true);
        give(&[(7, 0), (8, 1)]);
        used(8, true);
        used(8, false);
        give(&[(9, 1), (7, 0)]);
        used(8, true);
        used(9, true);
        let all: Vec<_> = heard.try_iter().collect();
        assert_eq!(all, [Heard::Key(1, true), Heard::Key(1, false), Heard::Key(1, true)]);
    }

    #[test]
    fn every_place_has_the_right_code() {
        for at in (0..=0x32).chain(0x60..0x80) {
            if let (Some(c), Some(name)) = (code(at), with(|p| p.name(at).map(str::to_owned))) {
                let c = c.to_string();
                let same =
                    [format!("Key{name}"), format!("Digit{name}"), format!("Arrow{name}"), name.replace(' ', "")];
                assert!(same.contains(&c) || name.chars().all(|c| !c.is_ascii_alphanumeric()), "{at:#x}: {c}, {name}");
            }
        }
    }

    #[test]
    fn who_watches() {
        assert!(hotkey(&Combo::read("Ctrl+Shift+M")).is_some());
        assert!(hotkey(&Combo::read("F5")).is_some());
        assert!(hotkey(&Combo::read("V")).is_none(), "that would take the key from everyone");
        assert!(hotkey(&Combo::read("Mouse 4")).is_none());
        assert_eq!(codes("M").collect::<Vec<_>>(), [0x2e]);
        assert_eq!(codes("Shift").collect::<Vec<_>>(), [0x38, 0x3c]);
        assert_eq!(codes("Right Ctrl").collect::<Vec<_>>(), [0x36]);
    }
}
