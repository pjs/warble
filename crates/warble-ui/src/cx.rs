// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a handler gets to know about the event it handles, and what it can ask of the window.

use std::ops::Range;
use std::rc::Rc;

use crate::css::{Atom, atom};
use crate::geom::{Point, Rect};
use crate::style::Cursor;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// The Windows key, or Command on a Mac.
    pub meta: bool,
}

impl Mods {
    /// The key that goes with shortcuts on this system: Command on a Mac, Ctrl elsewhere.
    pub fn main(self) -> bool {
        if cfg!(target_os = "macos") { self.meta } else { self.ctrl }
    }

    /// That key alone, or together with Shift.
    pub fn only_main(shift: bool) -> Self {
        let mac = cfg!(target_os = "macos");
        Self { ctrl: !mac, meta: mac, shift, alt: false }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Key {
    Char(String),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Insert,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Menu,
    F(u8),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Press {
    pub key: Key,
    /// The key's own letter, whatever the layout or the modifiers make of it.
    pub plain: Option<char>,
    pub mods: Mods,
    pub repeat: bool,
    /// What it types, which takes the dead keys before it into account.
    pub text: Option<String>,
}

impl Press {
    /// Whether this is the shortcut written like `Ctrl+Shift+M`. Ctrl stands for Command on a Mac.
    pub fn is(&self, combo: &str) -> bool {
        let mut want = Mods::default();
        let mut key = "";
        for part in combo.split('+') {
            match part {
                "Ctrl" if cfg!(target_os = "macos") => want.meta = true,
                "Ctrl" => want.ctrl = true,
                "Shift" => want.shift = true,
                "Alt" => want.alt = true,
                k => key = k,
            }
        }
        let same = match (&self.key, self.plain) {
            (_, Some(c)) if key.chars().count() == 1 => key.chars().next().is_some_and(|k| k.eq_ignore_ascii_case(&c)),
            (Key::Char(c), None) => c.eq_ignore_ascii_case(key),
            (Key::Enter, _) => key == "Enter",
            (Key::Escape, _) => key == "Esc",
            (Key::Tab, _) => key == "Tab",
            (Key::Up, _) => key == "Up",
            (Key::Down, _) => key == "Down",
            (Key::Left, _) => key == "Left",
            (Key::Right, _) => key == "Right",
            (Key::F(n), _) => key == format!("F{n}"),
            _ => false,
        };
        same && self.mods == want
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Edge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// Something a handler asks the window to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// Moves the keyboard focus to the element with this `id`, and picks its text if asked to.
    Focus(String, bool),
    Blur,
    /// Puts the selection of the text field with this `id` here.
    Select(String, Range<usize>),
    /// Moves the focus this many buttons on in the menu that is open.
    Step(i32),
    Copy(String),
    /// The same, but it stays out of the clipboard's history and isn't handed to other devices. After two minutes it is
    /// taken off the clipboard again, unless something else is there by then.
    CopySecret(String),
    /// Puts a picture on the clipboard.
    CopyPicture(crate::Picture),
    /// Pastes from the clipboard into the focused field.
    Paste,
    /// Types text into the focused field.
    Type(String),
    /// A key that was pressed in something else inside of the window, such as a web page.
    Press(Press),
    ScrollTo(String),
    /// Scrolls only as far as it takes to see this element.
    Show(String),
    /// The list with this in it stays where it is when something in it grows, even if it stands at its end.
    Stay(String),
    /// Scrolls the element with this `id` to its end.
    ScrollEnd(String),
    Minimize,
    Maximize,
    Close,
    /// Brings the window to the front.
    Front,
    /// Brings another window to the front.
    Raise(String),
    MoveWindow,
    ResizeWindow(Edge),
    /// Opens the desktop's own menu for this window. Only a few have one to give, and only while a button is down.
    WindowMenu,
    /// Opens a link in the browser.
    Open(String),
    Cursor(Cursor),
}

/// Everything about one event.
#[derive(Debug, Default)]
pub struct Cx {
    /// The element that handles the event, in window coordinates.
    pub rect: Rect,
    /// The parent of that element.
    pub around: Rect,
    /// The number of that element, to mark it as the one that opened something.
    pub id: u64,
    /// What a screen reader calls it, for a click or a menu.
    pub name: String,
    /// That element and everything around it, by class.
    pub boxes: Vec<(Rc<[Atom]>, Rect)>,
    /// The name of the window it is in, and how large that is.
    pub win: Rc<str>,
    pub window: Point,
    pub pointer: Point,
    /// Where the pointer went down, during a drag.
    pub from: Point,
    /// How far the wheel turned, or how far there is left to scroll.
    pub scroll: Point,
    pub mods: Mods,
    pub press: Option<Press>,
    pub text: String,
    /// Which letter of a text field a menu was asked for at, counted in bytes.
    pub letter: Option<usize>,
    /// What is picked in the focused text field. With nothing picked, both ends are where the caret is.
    pub sel: Range<usize>,
    pub value: f32,
    /// How many clicks in a row this makes.
    pub clicks: u8,
    /// It is the right button that went down.
    pub right: bool,
    /// Seconds since the program started.
    pub now: f64,
    /// Whether the event came from the keyboard.
    pub keyboard: bool,
    /// A text field has the focus, so letters go there.
    pub typing: bool,
    /// The right button asked for a menu where the pointer is.
    pub context: bool,
    pub asks: Vec<Ask>,
    /// Lets the event go on to the elements around this one.
    pub pass: bool,
    /// Nothing that shows is different after this, so the screen doesn't have to be described again.
    pub same: bool,
}

impl Cx {
    pub fn ask(&mut self, what: Ask) {
        self.asks.push(what);
    }

    pub fn copy(&mut self, text: impl Into<String>) {
        self.asks.push(Ask::Copy(text.into()));
    }

    pub fn focus(&mut self, id: impl Into<String>) {
        self.asks.push(Ask::Focus(id.into(), false));
    }

    pub fn is(&self, combo: &str) -> bool {
        self.press.as_ref().is_some_and(|p| p.is(combo))
    }

    pub fn key(&self) -> Option<&Key> {
        self.press.as_ref().map(|p| &p.key)
    }

    /// Keeps a key from going any further. Other events stop by themselves.
    pub fn take(&mut self) {
        self.pass = false;
    }

    /// The nearest box around this one with a class.
    pub fn near(&self, class: &str) -> Rect {
        let c = atom(class);
        self.boxes.iter().find(|(k, _)| k.contains(&c)).map_or(self.rect, |(_, r)| *r)
    }

    /// Lets the elements around this one handle the event as well.
    pub fn pass(&mut self) {
        self.pass = true;
    }
}
