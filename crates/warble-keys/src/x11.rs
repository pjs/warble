// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! X11 tells about raw key presses. Nothing is grabbed, so the game still gets them.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{ConnectionExt as _, EventMask, XIEventMask};
use x11rb::protocol::xproto::{ConnectionExt as _, Keysym, Window};
use x11rb::rust_connection::RustConnection;

use crate::keys::{Plan, Shared};
use crate::{LATIN, latin};

/// Every main keyboard and mouse. The devices behind them would tell everything twice.
const ALL_MAIN: u16 = 1;

pub struct X11 {
    c: Arc<RustConnection>,
    root: Window,
    now: (bool, bool),
}

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The first letter or sign of every key.
struct Names {
    first: u8,
    per: usize,
    all: Vec<Keysym>,
}

impl Names {
    fn get(c: &RustConnection) -> Result<Self, Error> {
        let (first, last) = (c.setup().min_keycode, c.setup().max_keycode);
        let r = c.get_keyboard_mapping(first, last - first + 1)?.reply()?;
        Ok(Self { first, per: r.keysyms_per_keycode.max(1).into(), all: r.keysyms })
    }

    fn name(&self, code: u32) -> Option<String> {
        let at = (code.checked_sub(self.first.into())? as usize) * self.per;
        let k = *self.all.get(at)?;
        match name(k) {
            Some(n) if n.chars().count() > 1 || n.starts_with(|c| c <= LATIN) => Some(n),
            n => code.checked_sub(8).and_then(latin).map(String::from).or(n),
        }
    }
}

/// What the settings call a key.
fn name(k: Keysym) -> Option<String> {
    Some(match k {
        0x20 => "Space".into(),
        // Latin 1, and everything else that has a letter.
        0x21..=0x7e | 0xa0..=0xff => char::from_u32(k)?.to_uppercase().to_string(),
        0x0100_0100..=0x0110_ffff => char::from_u32(k - 0x0100_0000)?.to_uppercase().to_string(),
        0xffbe..=0xffd5 => format!("F{}", k - 0xffbe + 1),
        0xffb0..=0xffb9 => format!("Num {}", k - 0xffb0),
        // The same keys while Num Lock is off.
        0xff9e => "Num 0".into(),
        0xff9c => "Num 1".into(),
        0xff99 => "Num 2".into(),
        0xff9b => "Num 3".into(),
        0xff96 => "Num 4".into(),
        0xff9d => "Num 5".into(),
        0xff98 => "Num 6".into(),
        0xff95 => "Num 7".into(),
        0xff97 => "Num 8".into(),
        0xff9a => "Num 9".into(),
        0xffaa => "Num *".into(),
        0xffab => "Num +".into(),
        0xffad => "Num -".into(),
        0xffaf => "Num /".into(),
        0xff8d => "Num Enter".into(),
        0xff08 => "Backspace".into(),
        0xff09 => "Tab".into(),
        0xff0d => "Enter".into(),
        0xff13 => "Pause".into(),
        0xff14 => "Scroll Lock".into(),
        0xff1b => "Escape".into(),
        0xff50 => "Home".into(),
        0xff51 => "Left".into(),
        0xff52 => "Up".into(),
        0xff53 => "Right".into(),
        0xff54 => "Down".into(),
        0xff55 => "Page Up".into(),
        0xff56 => "Page Down".into(),
        0xff57 => "End".into(),
        0xff61 => "Print Screen".into(),
        0xff63 => "Insert".into(),
        0xff67 => "Menu".into(),
        0xffe1 => "Left Shift".into(),
        0xffe2 => "Right Shift".into(),
        0xffe3 => "Left Ctrl".into(),
        0xffe4 => "Right Ctrl".into(),
        0xffe5 => "Caps Lock".into(),
        0xffe9 | 0xffe7 => "Left Alt".into(),
        0xffea | 0xffe8 | 0xfe03 => "Right Alt".into(),
        0xffff => "Delete".into(),
        _ => return None,
    })
}

/// What the settings call a mouse button. The left and the right one are no shortcuts, and 4 to 7 are the wheel.
fn mouse(button: u32) -> Option<String> {
    match button {
        2 => Some("Middle mouse".into()),
        8.. => Some(format!("Mouse {}", button - 4)),
        _ => None,
    }
}

impl X11 {
    pub fn start(shared: Arc<Shared>) -> Result<Self, Error> {
        let (c, screen) = x11rb::connect(None)?;
        let root = c.setup().roots[screen].root;
        c.xinput_xi_query_version(2, 2)?.reply()?;
        let c = Arc::new(c);
        let mut names = Names::get(&c)?;
        let to = c.clone();
        std::thread::Builder::new().name("shortcuts".into()).spawn(move || {
            while let Ok(e) = to.wait_for_event() {
                match e {
                    Event::XinputRawKeyPress(e) => {
                        if let Some(n) = names.name(e.detail) {
                            shared.key(&n, true);
                        }
                    }
                    Event::XinputRawKeyRelease(e) => {
                        if let Some(n) = names.name(e.detail) {
                            shared.key(&n, false);
                        }
                    }
                    Event::XinputRawButtonPress(e) => {
                        if let Some(n) = mouse(e.detail) {
                            shared.key(&n, true);
                        }
                    }
                    Event::XinputRawButtonRelease(e) => {
                        if let Some(n) = mouse(e.detail) {
                            shared.key(&n, false);
                        }
                    }
                    Event::MappingNotify(_) => {
                        if let Ok(n) = Names::get(&to) {
                            names = n;
                        }
                    }
                    _ => {}
                }
            }
            shared.let_go();
        })?;
        Ok(Self { c, root, now: (false, false) })
    }

    pub fn plan(&mut self, p: &Plan) {
        let keys = p.record || p.on && p.want.iter().any(crate::Combo::is_keyboard);
        let now = (keys, p.mouse());
        if now == self.now {
            return;
        }
        let mut m = XIEventMask::from(0u32);
        if now.0 {
            m = m | XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE;
        }
        if now.1 {
            m = m | XIEventMask::RAW_BUTTON_PRESS | XIEventMask::RAW_BUTTON_RELEASE;
        }
        let r = self.c.xinput_xi_select_events(self.root, &[EventMask { deviceid: ALL_MAIN, mask: vec![m] }]);
        match r.map_err(Error::from).and_then(|r| Ok(r.check()?)) {
            Ok(()) => self.now = now,
            Err(e) => log::warn!("no shortcuts outside of the window: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_on_other_layouts() {
        // Russian, where the key for M has a letter with a number from before Unicode, and one for German.
        let names = |k| Names { first: 58, per: 1, all: vec![k] };
        assert_eq!(names(0x06d8).name(58).as_deref(), Some("M"));
        assert_eq!(names(0x0100_044c).name(58).as_deref(), Some("M"));
        assert_eq!(names(0xe4).name(58).as_deref(), Some("Ä"));
        assert_eq!(names(0xffc9).name(58).as_deref(), Some("F12"));
    }

    #[test]
    fn names() {
        for (k, n) in [
            (0x6d, "M"),
            (0xe4, "Ä"),
            (0x0100_0439, "Й"),
            (0xffc9, "F12"),
            (0xffe4, "Right Ctrl"),
            (0xffb5, "Num 5"),
            (0x20, "Space"),
        ] {
            assert_eq!(name(k).as_deref(), Some(n));
        }
        assert_eq!(mouse(8).as_deref(), Some("Mouse 4"));
        assert_eq!(mouse(9).as_deref(), Some("Mouse 5"));
        assert_eq!(mouse(5), None);
    }
}
