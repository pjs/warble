// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! macOS has two ways. The system itself watches shortcuts with modifiers and F keys. A single key such as V needs a
//! look at the keyboard, which the system allows only after asking. Mouse buttons need no leave.
//!
//! It keeps quiet about the keyboard while someone types a password. What is held then would seem to be held forever, so
//! as long as something is, the system is also asked about it.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventMask, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType, CGMouseButton, CGPreflightListenEventAccess,
    CGRequestListenEventAccess,
};

use crate::Combo;
use crate::keys::{Plan, Shared};

pub struct Sys {
    manager: Option<GlobalHotKeyManager>,
    set: Vec<HotKey>,
    tap: Option<Tap>,
    look: Option<Look>,
    asked: bool,
}

/// What a key is called for the system, if it can watch a shortcut by itself.
fn hotkey(c: &Combo) -> Option<HotKey> {
    let mut chars = c.key.chars();
    let f = c.key.strip_prefix('F').and_then(|n| n.parse::<u8>().ok());
    let code = match (chars.next(), chars.next()) {
        (Some(k), None) if k.is_ascii_alphabetic() => format!("Key{k}"),
        (Some(k), None) if k.is_ascii_digit() => format!("Digit{k}"),
        _ if f.is_some() => c.key.clone(),
        _ => match &*c.key {
            "Up" | "Down" | "Left" | "Right" => format!("Arrow{}", c.key),
            "Page Up" => "PageUp".into(),
            "Page Down" => "PageDown".into(),
            "Space" | "Home" | "End" | "Delete" => c.key.clone(),
            _ => return None,
        },
    };
    if f.is_none() && !c.ctrl && !c.alt {
        return None;
    }
    let mut m = Modifiers::empty();
    m.set(Modifiers::META, c.ctrl);
    m.set(Modifiers::ALT, c.alt);
    m.set(Modifiers::SHIFT, c.shift);
    Some(HotKey::new(Some(m), code.parse::<Code>().ok()?))
}

impl Sys {
    pub fn start(_: &Arc<Shared>) -> Self {
        let manager =
            GlobalHotKeyManager::new().map_err(|e| log::warn!("no shortcuts outside of the window: {e}")).ok();
        Self { manager, set: vec![], tap: None, look: None, asked: false }
    }

    pub fn plan(&mut self, shared: &Arc<Shared>, p: &Plan) {
        if let Some(m) = &self.manager {
            let _ = m.unregister_all(&std::mem::take(&mut self.set));
            if p.on && !p.record {
                let mut ids = vec![];
                for (i, k) in p.want.iter().enumerate().filter_map(|(i, c)| Some((i, hotkey(c)?))) {
                    match m.register(k) {
                        Ok(()) => {
                            ids.push((k.id(), i));
                            self.set.push(k);
                        }
                        Err(e) => log::warn!("another app has this shortcut: {e}"),
                    }
                }
                let to = shared.clone();
                GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
                    if let Some((_, i)) = ids.iter().find(|x| x.0 == e.id) {
                        to.shortcut(*i, e.state == HotKeyState::Pressed);
                    }
                }));
            }
        }
        let single = p.on && p.want.iter().any(|c| c.is_keyboard() && hotkey(c).is_none());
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
    sides.map(|s| s.1).chain((0..0x80).filter(move |c| name(i64::from(*c)) == Some(key)))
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
            if let Some(n) = name(code) {
                me.shared.key(n, kind == CGEventType::KeyDown);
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

/// What the settings call a key, by its place on the keyboard.
fn name(code: i64) -> Option<&'static str> {
    const LOW: [&str; 48] = [
        "A", "S", "D", "F", "H", "G", "Z", "X", "C", "V", "§", "B", "Q", "W", "E", "R", "Y", "T", "1", "2", "3", "4",
        "6", "5", "=", "9", "7", "-", "8", "0", "]", "O", "U", "[", "I", "P", "Enter", "L", "J", "'", "K", ";", "\\",
        ",", "/", "N", "M", ".",
    ];
    if let Some(n) = usize::try_from(code).ok().and_then(|c| LOW.get(c)) {
        return Some(n);
    }
    Some(match code {
        0x30 => "Tab",
        0x31 => "Space",
        0x32 => "`",
        0x33 => "Backspace",
        0x35 => "Escape",
        0x41 => "Num .",
        0x43 => "Num *",
        0x45 => "Num +",
        0x4b => "Num /",
        0x4c => "Num Enter",
        0x4e => "Num -",
        0x52 => "Num 0",
        0x53 => "Num 1",
        0x54 => "Num 2",
        0x55 => "Num 3",
        0x56 => "Num 4",
        0x57 => "Num 5",
        0x58 => "Num 6",
        0x59 => "Num 7",
        0x5b => "Num 8",
        0x5c => "Num 9",
        0x60 => "F5",
        0x61 => "F6",
        0x62 => "F7",
        0x63 => "F3",
        0x64 => "F8",
        0x65 => "F9",
        0x67 => "F11",
        0x69 => "F13",
        0x6a => "F16",
        0x6b => "F14",
        0x6d => "F10",
        0x6f => "F12",
        0x71 => "F15",
        0x73 => "Home",
        0x74 => "Page Up",
        0x75 => "Delete",
        0x76 => "F4",
        0x77 => "End",
        0x78 => "F2",
        0x79 => "Page Down",
        0x7a => "F1",
        0x7b => "Left",
        0x7c => "Right",
        0x7d => "Down",
        0x7e => "Up",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_watches() {
        assert!(hotkey(&Combo::read("Ctrl+Shift+M")).is_some());
        assert!(hotkey(&Combo::read("F5")).is_some());
        assert!(hotkey(&Combo::read("V")).is_none(), "that would take the key from everyone");
        assert!(hotkey(&Combo::read("Mouse 4")).is_none());
        assert_eq!(codes("M").collect::<Vec<_>>(), [0x2e]);
        assert_eq!(codes("Shift").collect::<Vec<_>>(), [0x38, 0x3c]);
        assert_eq!(codes("Right Ctrl").collect::<Vec<_>>(), [0x36]);
        assert_eq!(name(0x2e), Some("M"));
        assert_eq!(name(9), Some("V"));
    }
}
