// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! One window's worth of interface: takes in what the mouse and the keyboard do, keeps focus, scrolling and
//! typing, and hands out shapes to draw.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash as _, Hasher as _};
use std::rc::Rc;

use crate::css::Sheet;
use crate::cx::{Ask, Cx, Key, Mods, Press};
use crate::edit::{Edit, Step};
use crate::el::{Anchor, Body, El, Handler, On};
use crate::geom::{Point, Rect};
use crate::layout::{Boxes, Kept, shift};
use crate::style::{Cursor, Len, Move, Overflow, Position};
use crate::text::{Face, Fit, Layout, Run, Text};
use crate::tree::{NONE, Node, Tree, flag};

/// A list that has no more than this left below counts as being at its end.
pub const NEAR: f32 = 140.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// What reaches a window from outside.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Move(Point),
    Leave,
    /// The button that went down, and how many clicks in a row this makes.
    Down(Button, u8),
    Up(Button),
    /// How far to scroll, and whether to glide there.
    Wheel(Point, bool),
    Press(Press),
    /// Text from an input method.
    Text(String),
    Pending(String),
    /// The window lost the keyboard.
    Away,
}

struct Pressed {
    path: Vec<u64>,
    button: Button,
    at: Point,
    drag: Option<u64>,
    field: Option<u64>,
    slider: Option<u64>,
    bar: Option<(u64, f32)>,
    clicks: u8,
    text: bool,
    carry: Option<String>,
    carrying: bool,
}

/// A place in the text of the page: which paragraph, and where in it.
type Spot = (u64, usize, usize);

/// How many seconds something turns as smoothly as the screen can show it.
const LONG: f64 = 20.0;

/// The elements around a place, from the inside out, and which child of each leads there.
type Trail = Vec<(u64, usize)>;

pub struct Ui<S> {
    pub tree: Tree<S>,
    kept: Kept,
    /// The [`Text::edition`] that it was laid out with.
    edition: u32,
    /// The size of the window that everything was laid out for. Nothing if there is a new screen since.
    laid: Option<(f32, f32)>,
    pub text: Rc<RefCell<Text>>,
    pub size: (f32, f32),
    pub focus: Option<u64>,
    /// Whether what is typed goes to this window.
    pub awake: bool,
    /// Whether the focused element shows its ring.
    pub ring: bool,
    /// The last thing that someone did here was with the keyboard.
    keys: bool,
    /// What a screen reader has read out of a chat.
    pub(crate) heard: RefCell<crate::a11y::Heard>,
    hover: Vec<u64>,
    pub pointer: Option<Point>,
    pub mods: Mods,
    pressed: Option<Pressed>,
    /// What took the last click.
    clicked: Option<u64>,
    pub asks: Vec<Ask>,
    /// What was close to the screen and isn't there at all any more, until it is told.
    parted: Vec<(u64, Handler<S>)>,
    pub cursor: Cursor,
    /// The state changed, so the screen has to be described again.
    pub stale: bool,
    /// Something about the looks changed.
    pub dirty: bool,
    pick: Option<(Spot, Spot)>,
    over: Option<u64>,
    rest: Option<(u64, f64)>,
    /// What was clicked. It says nothing more about itself until the pointer has left it.
    told: Option<u64>,
    pub tip: Option<u64>,
    /// The window it is in.
    pub name: Rc<str>,
    /// The processor has to draw everything, as there is no graphics card.
    pub weak: bool,
    /// Nobody can see it at the moment, so what moves on and on can stand still.
    pub still: bool,
    /// Something reads the whole screen, so nothing may be left out because it is far away.
    pub(crate) read: std::cell::Cell<bool>,
    /// When to look for what is far away now.
    tidy: f64,
    turned: f64,
    /// Since when something in it moves on and on.
    turns: f64,
    /// When lists that glide were moved last, and how long the screen shows each picture.
    glided: f64,
    glides: bool,
    pub period: f64,
    /// When a moving picture shows its next frame.
    pub(crate) next: std::cell::Cell<f64>,
    /// Text dragged along with the pointer.
    pub carried: Option<String>,
    want_focus: Option<(String, bool)>,
    /// The windows and menus that are open inside this one, and what had the keyboard before each of them.
    over_all: Vec<(u64, (Vec<u64>, bool, Trail))>,
    /// Where the keyboard was when what it was on went away. The next Tab goes on from there.
    trail: Trail,
    /// The text field that the mouse took the keyboard from.
    wrote: Option<u64>,
    /// Where lists stood that another screen took the place of.
    rests: Vec<(u64, u64, f32)>,
    /// What to scroll to, and whether it goes to the middle.
    want_scroll: Option<(String, bool)>,
    want_select: Option<(String, std::ops::Range<usize>)>,
    /// What waits for the focus to be where it was asked to be.
    want_then: Vec<Ask>,
    /// See [`Ui::has_finished`].
    finished: bool,
    places: u64,
}

impl<S> Ui<S> {
    pub fn new(sheet: Rc<Sheet>, text: Rc<RefCell<Text>>) -> Self {
        Self {
            tree: Tree::new(sheet),
            kept: Kept::default(),
            edition: 0,
            laid: None,
            text,
            size: (0.0, 0.0),
            focus: None,
            awake: true,
            ring: false,
            keys: false,
            heard: RefCell::default(),
            hover: Vec::new(),
            pointer: None,
            mods: Mods::default(),
            pressed: None,
            clicked: None,
            asks: Vec::new(),
            parted: Vec::new(),
            cursor: Cursor::Default,
            stale: true,
            dirty: true,
            pick: None,
            over: None,
            rest: None,
            told: None,
            tip: None,
            name: "main".into(),
            weak: false,
            still: false,
            read: std::cell::Cell::new(false),
            tidy: f64::INFINITY,
            turned: 0.0,
            turns: 0.0,
            glided: 0.0,
            glides: false,
            period: 1.0 / 60.0,
            next: std::cell::Cell::new(f64::INFINITY),
            carried: None,
            want_focus: None,
            over_all: Vec::new(),
            trail: Trail::new(),
            wrote: None,
            rests: Vec::new(),
            want_scroll: None,
            want_select: None,
            want_then: Vec::new(),
            finished: false,
            places: 0,
        }
    }

    /// Shows a new screen.
    pub fn show(&mut self, root: El<S>, now: f64) {
        let mut held = self.hold_scroll();
        let opener = root.attrs.iter().find(|(n, _)| *n == "data-opener").and_then(|(_, v)| v.parse().ok());
        let root = self.with_tip(root);
        let trail = self.focus.and_then(|f| self.tree.index(f)).map(|i| self.trail_of(i));
        let close = |n: &&Node<S>| self.tree.keep.get(&n.id).is_some_and(|k| k.close);
        let close = self.tree.nodes.iter().filter(close).filter_map(|n| Some((n.id, n.handler(On::Soon)?)));
        self.parted.extend(close);
        self.tree.build(root);
        // One that went away and came back between two looks has forgotten that it was close, so it is told as well.
        self.parted.retain(|(id, _)| {
            let there = self.tree.index(*id).is_some_and(|i| self.tree.nodes[i].handler(On::Soon).is_some());
            !(there && self.tree.keep.get(id).is_some_and(|k| k.close))
        });
        // Whatever opened a menu stays lit until the menu closes.
        if let Some(i) = opener.and_then(|id| self.tree.index(id)) {
            self.tree.nodes[i].attrs.push(("data-open", String::new()));
        }
        self.come_back(&mut held);
        self.stale = false;
        self.dirty = true;
        self.laid = None;
        self.tidy = now + 0.2;
        let lost = self.focus.is_some_and(|f| self.tree.index(f).is_none_or(|i| !self.tree.nodes[i].takes_focus()));
        if lost {
            self.focus = None;
            self.trail = trail.unwrap_or_default();
        }
        self.settle(now);
        if self.let_go(&held) {
            self.place();
        }
        let open = self.take_back();
        let was = (self.focus.and_then(|f| self.tree.index(f)), self.ring);
        self.wishes(now);
        self.hand_over(open, was, now);
        // A button in a window that turned grey or went away under the keyboard leaves it to the window.
        if lost && self.focus.is_none() {
            let takes = |id: &u64| self.tree.index(*id).is_some_and(|i| self.tree.nodes[i].takes_focus());
            self.focus = self.over_all.iter().rev().map(|(id, _)| *id).find(takes);
        }
    }

    /// What an element is in, from the inside out, and which of the children leads there.
    fn trail_of(&self, i: usize) -> Trail {
        let nodes = &self.tree.nodes;
        let (mut at, mut out) = (i as u32, Trail::new());
        while nodes[at as usize].parent != NONE {
            let p = &nodes[nodes[at as usize].parent as usize];
            out.push((p.id, p.kids.iter().position(|k| *k == at).unwrap_or(0)));
            at = nodes[at as usize].parent;
        }
        out
    }

    /// The first element that comes after the place where something was that had the keyboard.
    fn after_trail(&self) -> Option<usize> {
        let (i, n) = self.trail.iter().find_map(|(id, n)| Some((self.tree.index(*id)?, *n)))?;
        let kids = &self.tree.nodes[i].kids;
        // What is there now took its place. If nothing did, it is whatever comes after all of what it was in.
        let after = || (i + 1..self.tree.nodes.len()).find(|k| !self.is_in(*k, i));
        kids.get(n).map(|k| *k as usize).or_else(after)
    }

    /// When a window or a menu closes, what had the keyboard before gets it back, or what that was in, because some
    /// buttons only show while the mouse or the keyboard is there. Gives back the windows and menus that are open.
    fn take_back(&mut self) -> Vec<(usize, u64)> {
        let nodes = &self.tree.nodes;
        let open: Vec<(usize, u64)> = (0..nodes.len())
            .filter(|&i| nodes[i].seen && nodes[i].takes_focus())
            .filter(|&i| matches!(nodes[i].attr("role"), Some("dialog" | "menu")))
            .map(|i| (i, nodes[i].id))
            .collect();
        for n in (0..self.over_all.len()).rev() {
            if open.iter().any(|(_, id)| *id == self.over_all[n].0) {
                continue;
            }
            let (_, (back, ring, trail)) = self.over_all.remove(n);
            let takes = |id: &u64| {
                self.tree.index(*id).is_some_and(|i| self.tree.nodes[i].seen && self.tree.nodes[i].takes_focus())
            };
            if self.focus.is_none()
                && let Some(id) = back.into_iter().find(takes)
            {
                (self.focus, self.ring) = (Some(id), ring);
                self.dirty = true;
            } else if self.focus.is_none() {
                self.trail = trail;
            }
        }
        open
    }

    /// A window or a menu that opens takes the keyboard, so that nothing is typed into what lies under it.
    fn hand_over(&mut self, open: Vec<(usize, u64)>, (was, ring): (Option<usize>, bool), now: f64) {
        for (i, id) in open {
            if self.over_all.iter().any(|(o, _)| *o == id) {
                continue;
            }
            // Someone who was writing and clicked on a button goes on writing afterwards.
            let under = self.over_all.last().and_then(|(o, _)| self.tree.index(*o));
            let wrote = self.wrote.and_then(|w| self.tree.index(w)).filter(|_| was.is_some() && !ring);
            let wrote = wrote.filter(|w| under.is_none_or(|u| self.is_in(*w, u)));
            let mut back: Vec<u64> = wrote.map(|w| self.tree.nodes[w].id).into_iter().collect();
            let mut at = was.map_or(NONE, |f| f as u32);
            while at != NONE {
                let n = &self.tree.nodes[at as usize];
                back.extend(n.takes_focus().then_some(n.id));
                at = n.parent;
            }
            let trail = was.map(|i| self.trail_of(i)).unwrap_or_default();
            self.over_all.push((id, (back, ring, trail)));
            if self.focus.and_then(|f| self.tree.index(f)).is_some_and(|f| f != i && self.is_in(f, i)) {
                continue;
            }
            let first = (i..self.tree.nodes.len())
                .find(|&n| self.tree.nodes[n].attr("data-first").is_some() && self.is_in(n, i));
            let to = &self.tree.nodes[first.unwrap_or(i)];
            // Whoever opened a list with the keyboard sees where in it they are.
            let menu = first.is_some() && self.tree.nodes[i].attr("role") == Some("menu");
            let shows = to.tag == "button" || menu;
            (self.focus, self.ring) = (Some(to.id), self.keys && first.is_some() && shows);
            if let Some(e) = self.tree.keep.get_mut(&to.id).and_then(|k| k.edit.as_mut()) {
                e.touched = now;
            }
            if menu && let Some(n) = first {
                self.reveal(n, false);
            }
        }
    }

    /// Whether one element is another one, or in it.
    fn is_in(&self, what: usize, of: usize) -> bool {
        let mut at = what as u32;
        while at != NONE {
            if at as usize == of {
                return true;
            }
            at = self.tree.nodes[at as usize].parent;
        }
        false
    }

    /// The label of whatever the pointer rests on.
    fn with_tip(&self, root: El<S>) -> El<S> {
        let Some(n) = self.tip.and_then(|t| self.tree.index(t)).map(|i| &self.tree.nodes[i]) else { return root };
        let Some(text) = n.attr("data-tip").filter(|t| !t.is_empty()) else { return root };
        let mut up = self.tip.and_then(|t| self.tree.index(t)).map_or(NONE, |i| i as u32);
        let mut side = false;
        while up != NONE && !side {
            let n = &self.tree.nodes[up as usize];
            side = n.attr("data-side").is_some();
            up = n.parent;
        }
        let anchor =
            if side { Anchor::Beside { of: n.rect, gap: 8.0, middle: true } } else { Anchor::Tip { of: n.rect } };
        let key = n.attr("data-key").filter(|k| !k.is_empty()).map(|k| El::new("span", "").kid(k));
        root.kid(El::new("div", "tip").key("tip").role("tooltip").anchor(anchor).kid(text).kid(key))
    }

    /// Forgets what is known from the last frame, so that the next one styles and lays out everything anew. Nothing may
    /// look different for it, unless there are other fonts now.
    pub fn forget(&mut self) {
        (self.laid, self.dirty, self.kept) = (None, true, Kept::default());
    }

    /// Styles and lays out until nothing changes any more.
    fn settle(&mut self, now: f64) {
        // Something else may lie under the pointer once everything is in its place. That shows at once, but not without
        // end, as it could move things again.
        for _ in 0..4 {
            self.shape(now);
            self.place();
            if !self.refresh_hover() {
                break;
            }
        }
        self.dirty = false;
    }

    fn shape(&mut self, now: f64) {
        let edition = self.text.borrow().edition;
        if std::mem::replace(&mut self.edition, edition) != edition {
            self.forget();
        }
        let changed = self.flags();
        let mut all = changed.is_none() || self.laid != Some(self.size);
        let changed = changed.unwrap_or_default();
        for _ in 0..3 {
            self.tree.style(now, self.size, (!all).then_some(&*changed));
            if !self.tree.reshaped {
                break;
            }
            self.layout();
            self.laid = Some(self.size);
            if !self.sizes_changed() {
                break;
            }
            all = true;
        }
    }

    /// Lets go of the pictures on a screen that nobody sees. It has to be shown anew before it is drawn again.
    pub fn drop_pictures(&mut self) {
        for n in &mut self.tree.nodes {
            if matches!(n.body, Body::Picture { .. }) {
                n.body = Body::None;
            }
        }
        self.stale = true;
    }

    /// Brings the screen up to the present. Call before drawing.
    pub fn frame(&mut self, now: f64) {
        let gliding = self.glide(now);
        if self.tree.starts <= now {
            (self.laid, self.dirty) = (None, true);
        }
        if self.dirty || self.tree.moving || gliding || self.tree.turning && !self.tree.turn(now) {
            self.settle(now);
        }
        if self.tree.turning {
            if now - self.turned > 1.0 {
                self.turns = now;
            }
            self.turned = now;
        }
        self.watch_tip(now);
        if gliding {
            self.tree.moving = true;
        }
    }

    /// Tells everything that depends on its own size when that has changed. Returns whether the screen has to be shown
    /// again.
    pub fn sized(&mut self, state: &mut S, now: f64) -> bool {
        let changed: Vec<usize> = (0..self.tree.nodes.len())
            .filter(|&i| {
                let n = &self.tree.nodes[i];
                n.seen
                    && n.handler(On::Size).is_some()
                    && self
                        .tree
                        .keep
                        .get(&n.id)
                        .is_none_or(|k| (k.size.0 - n.rect.w).abs() > 0.5 || (k.size.1 - n.rect.h).abs() > 0.5)
            })
            .collect();
        for i in &changed {
            let n = &self.tree.nodes[*i];
            self.tree.keep.entry(n.id).or_default().size = (n.rect.w, n.rect.h);
            self.tell(*i, On::Size, self.cx(now), state);
        }
        let mut moved = Vec::new();
        for (i, n) in self.tree.nodes.iter().enumerate().filter(|(_, n)| n.seen && n.handler(On::End).is_some()) {
            let to = self.scroll_of(n);
            let k = self.tree.keep.entry(n.id).or_default();
            if k.near.replace(to.y <= NEAR) != Some(to.y <= NEAR) {
                moved.push((i, to));
            }
        }
        for (i, scroll) in &moved {
            self.tell(*i, On::End, Cx { scroll: *scroll, ..self.cx(now) }, state);
        }
        let mut gone = Vec::new();
        for (i, n) in self.tree.nodes.iter().enumerate().filter(|(_, n)| n.handler(On::Above).is_some()) {
            let Some(above) = self.list_of(n).map(|l| n.rect.bottom() <= l.rect.y) else { continue };
            if self.tree.keep.entry(n.id).or_default().above.replace(above) != Some(above) {
                gone.push((i, above));
            }
        }
        let near = self.near(now);
        for (i, on) in &near {
            let cx = Cx { value: f32::from(u8::from(*on)), ..self.cx(now) };
            self.tell(*i, On::Near, cx, state);
        }
        for (i, above) in &gone {
            self.tell(*i, On::Above, Cx { value: f32::from(u8::from(*above)), ..self.cx(now) }, state);
        }
        // Before the others, as the same thing may be somewhere else now.
        for (_, tell) in std::mem::take(&mut self.parted) {
            tell(state, &mut Cx { value: 0.0, ..self.cx(now) });
        }
        let mut close = Vec::new();
        for (i, n) in self.tree.nodes.iter().enumerate().filter(|(_, n)| n.handler(On::Soon).is_some()) {
            let near = n.seen
                && self
                    .list_of(n)
                    .is_none_or(|l| n.rect.bottom() > l.rect.y - l.rect.h && n.rect.y < l.rect.bottom() + l.rect.h);
            if std::mem::replace(&mut self.tree.keep.entry(n.id).or_default().close, near) != near {
                close.push((i, near));
            }
        }
        for (i, near) in &close {
            self.tell(*i, On::Soon, Cx { value: f32::from(u8::from(*near)), ..self.cx(now) }, state);
        }
        self.stale
    }

    /// What of the long lists got close to what can be seen, or far away from it. As the screen has to be described again
    /// for it, that is only looked into when something is about to come into sight, and once after everything came to rest.
    fn near(&mut self, now: f64) -> Vec<(usize, bool)> {
        let nodes = &self.tree.nodes;
        let all: Vec<usize> =
            (0..nodes.len()).filter(|i| nodes[*i].seen && nodes[*i].handler(On::Near).is_some()).collect();
        let mut at = (NONE, (0.0, 0.0), 1.0);
        let mut away = Vec::with_capacity(all.len());
        for i in &all {
            let n = &nodes[*i];
            if at.0 != n.parent {
                let Some(l) = self.list_of(n) else { return vec![] };
                let k = self.tree.keep.get(&l.id);
                // The boxes may still stand where they were before the last bit of scrolling, and the next one is close.
                let since = k.map_or(0.0, |k| k.scroll.1 - k.placed);
                let soon = k.and_then(|k| Some((k.goal? - k.scroll.1) * 0.7)).unwrap_or(0.0);
                let (top, bottom) = (l.rect.y + since, l.rect.bottom() + since);
                at = (n.parent, (top + soon.min(0.0), bottom + soon.max(0.0)), l.rect.h.max(1.0));
            }
            let (_, (top, bottom), h) = at;
            away.push((top - n.rect.bottom()).max(n.rect.y - bottom).max(0.0) / h);
        }
        let whole = self.read.get();
        let far = |i: usize| nodes[i].far;
        let comes = all.iter().zip(&away).any(|(i, d)| far(*i) && (whole || *d < 0.7));
        if !comes && now < self.tidy {
            return vec![];
        }
        self.tidy = f64::INFINITY;
        let busy = |i: usize| {
            let id = nodes[i].id;
            let inside = |id: u64| self.tree.index(id).is_some_and(|k| k == i || self.is_in(k, i));
            self.focus.is_some_and(inside)
                || self.hover.contains(&id)
                || self.pressed.as_ref().is_some_and(|p| p.path.contains(&id))
        };
        let picks = self.pick.is_some();
        let mut out = vec![];
        for (i, d) in all.into_iter().zip(away) {
            if far(i) && (whole || d < 1.5) {
                out.push((i, true));
            } else if !far(i) && d > 2.0 && !whole && !picks && !busy(i) {
                out.push((i, false));
            }
        }
        if !comes && out.len() < 8 {
            return vec![];
        }
        out
    }

    /// The list that an element scrolls with.
    fn list_of(&self, n: &Node<S>) -> Option<&Node<S>> {
        let mut at = n.parent;
        while at != NONE {
            let up = &self.tree.nodes[at as usize];
            if up.style.scrolls() {
                return Some(up);
            }
            at = up.parent;
        }
        None
    }

    /// How far a list is from its start and from its end, or will be once it stops moving.
    fn scroll_of(&self, n: &Node<S>) -> Point {
        let room = Self::room(n).1;
        let y = self.tree.keep.get(&n.id).map_or(0.0, |k| k.goal.unwrap_or(k.scroll.1));
        Point::new(y, room - y)
    }

    /// When the next frame is due even if nothing happens.
    pub fn due(&self, now: f64) -> Option<f64> {
        if self.tree.moving || self.dirty || self.stale {
            return Some(now);
        }
        let tip = self.rest.filter(|_| self.tip.is_none()).map(|(_, since)| since + 0.38);
        let edit = self.field().and_then(|i| self.tree.keep.get(&self.tree.nodes[i].id)?.edit.as_ref());
        let caret = edit.filter(|_| self.awake).and_then(|e| e.blinks(now).1);
        // What turns for as long as it takes may turn for hours, and every frame of it is work. So it only gets every
        // picture of the screen for a while.
        let wait = match self.weak {
            true => 0.1,
            false if self.awake && now - self.turns < LONG => 0.0,
            false => 0.03,
        };
        let turn = self.turns_in_sight().then_some(self.turned + wait);
        let on = turn.into_iter().chain([self.next.get()]).filter(|_| !self.still);
        let tidy = Some(self.tidy).filter(|t| t.is_finite());
        let next =
            tip.into_iter().chain(caret).chain(on).chain(tidy).chain([self.tree.starts]).fold(f64::INFINITY, f64::min);
        next.is_finite().then_some(next)
    }

    /// Whether anything that moves on and on can be seen. What is scrolled out of sight needs no new frames.
    fn turns_in_sight(&self) -> bool {
        let window = Rect::new(0.0, 0.0, self.size.0, self.size.1);
        self.tree.turning
            && self.tree.turners.iter().filter_map(|(i, ..)| self.tree.nodes.get(*i)).any(|n| {
                // It may be drawn larger or beside its place while it moves.
                let r = n.rect.grow(n.rect.w.max(n.rect.h));
                let list = self.list_of(n).map_or(window, |l| l.rect);
                !r.cross(&window).cross(&list).is_empty()
            })
    }

    /// Whether something in it moves on and on.
    pub fn goes_on(&self) -> bool {
        self.turns_in_sight() || self.next.get().is_finite()
    }

    /// Notes on every element what the pointer and the keyboard have to do with it. Gives back the elements for which that
    /// is something else than before, or nothing if the keyboard went elsewhere, because that can show anywhere.
    fn flags(&mut self) -> Option<Vec<usize>> {
        const LIVE: u16 = flag::HOVER | flag::ACTIVE | flag::FOCUS | flag::RING | flag::FOCUS_IN | flag::RING_IN;
        let was: Vec<u16> = self.tree.nodes.iter().map(|n| n.flags & LIVE).collect();
        self.set_flags();
        let mut changed = Vec::new();
        for (i, (n, was)) in self.tree.nodes.iter().zip(was).enumerate() {
            let other = (n.flags & LIVE) ^ was;
            if other & !(flag::HOVER | flag::ACTIVE) != 0 {
                return None;
            }
            if other != 0 {
                changed.push(i);
            }
        }
        Some(changed)
    }

    fn set_flags(&mut self) {
        const LIVE: u16 = flag::HOVER | flag::ACTIVE | flag::FOCUS | flag::RING | flag::FOCUS_IN | flag::RING_IN;
        let pressed = self.pressed.as_ref().filter(|p| p.button == Button::Left && !p.carrying).map(|p| p.path.clone());
        for n in &mut self.tree.nodes {
            n.flags &= !LIVE;
            if self.hover.contains(&n.id) {
                n.flags |= flag::HOVER;
                if pressed.as_ref().is_some_and(|p| p.contains(&n.id)) {
                    n.flags |= flag::ACTIVE;
                }
            }
        }
        let Some(mut at) = self.focus.and_then(|f| self.tree.index(f)) else { return };
        let ring = self.ring || self.tree.nodes[at].is_field();
        self.tree.nodes[at].flags |= flag::FOCUS | if ring { flag::RING } else { 0 };
        loop {
            self.tree.nodes[at].flags |= flag::FOCUS_IN | if ring { flag::RING_IN } else { 0 };
            let up = self.tree.nodes[at].parent;
            if up == NONE {
                break;
            }
            at = up as usize;
        }
    }

    fn layout(&mut self) {
        let mut text = self.text.borrow_mut();
        text.tick();
        let placed = Boxes::run(&self.tree.nodes, &mut text, self.size, &mut self.kept);
        for (n, p) in self.tree.nodes.iter_mut().zip(placed) {
            n.home = p.rect;
            n.rect = p.rect;
            n.reach = p.reach;
            n.paras = p.paras;
            n.seen = p.seen;
        }
    }

    /// Keeps the inner size of every element that rules depend on. Tells whether one of them changed.
    fn sizes_changed(&mut self) -> bool {
        let mut changed = false;
        for n in &mut self.tree.nodes {
            if n.style.container.is_some() {
                let b = crate::style::Basis::default();
                let px = |l: &Len| l.px(n.rect.w, &b).unwrap_or(0.0);
                let inner = (
                    n.rect.w - px(&n.style.pad[1]) - px(&n.style.pad[3]),
                    n.rect.h - px(&n.style.pad[0]) - px(&n.style.pad[2]),
                );
                if (n.inner.0 - inner.0).abs() > 0.5 || (n.inner.1 - inner.1).abs() > 0.5 {
                    n.inner = inner;
                    changed = true;
                }
                if let Some(k) = self.tree.keep.get_mut(&n.id) {
                    k.inner = inner;
                }
            }
        }
        changed
    }

    /// How far an element can scroll.
    fn room(n: &Node<S>) -> (f32, f32) {
        let x = if n.style.overflow[0] == Overflow::Scroll { (n.reach.0 - n.rect.w).max(0.0) } else { 0.0 };
        let y = if n.style.overflow[1] == Overflow::Scroll { (n.reach.1 - n.rect.h).max(0.0) } else { 0.0 };
        (x, y)
    }

    /// How much of an element is out of view, above and below.
    pub(crate) fn beyond(&self, n: &Node<S>) -> (f32, f32) {
        let above = self.tree.keep.get(&n.id).map_or(0.0, |k| k.scroll.1);
        (above, (Self::room(n).1 - above).max(0.0))
    }

    /// How far the text of a field can scroll inside it.
    fn field_room(&self, i: usize) -> f32 {
        let n = &self.tree.nodes[i];
        let Body::Field(f) = &n.body else { return 0.0 };
        let b = crate::style::Basis::default();
        let px = |k: usize| n.style.pad[k].px(n.rect.w, &b).unwrap_or(0.0) + n.style.border[k];
        let lines = self.field_lines(i).0;
        // The caret after the last letter needs a place too.
        let room = if f.multiline {
            lines.height - (n.rect.h - px(0) - px(2))
        } else {
            lines.width + 2.0 - (n.rect.w - px(1) - px(3))
        };
        room.max(0.0)
    }

    /// A field that grew with its text doesn't have to scroll any more.
    fn settle_fields(&mut self) {
        for i in 0..self.tree.nodes.len() {
            let id = self.tree.nodes[i].id;
            let edit = |t: &Tree<S>| t.keep.get(&id).and_then(|k| k.edit.as_ref()).map_or(0.0, |e| e.scroll);
            if !matches!(self.tree.nodes[i].body, Body::Field(_)) || edit(&self.tree) <= 0.0 {
                continue;
            }
            let room = self.field_room(i);
            if let Some(e) = self.tree.keep.get_mut(&id).and_then(|k| k.edit.as_mut()) {
                e.scroll = e.scroll.min(room);
            }
        }
    }

    /// Moves everything to where it is seen: scrolled, shifted, and next to what it belongs to.
    fn place(&mut self) {
        self.settle_fields();
        let count = self.tree.nodes.len();
        // Boxes come from the layout as if nothing was scrolled. What is added on the way down is kept per node.
        let mut offset = vec![Point::default(); count];
        let (mut late, mut shifted) = (Vec::new(), Vec::new());
        let order = self.order();
        for &i in &order {
            let mut n = &self.tree.nodes[i];
            let mut o = if n.parent == NONE { Point::default() } else { self.inside(n.parent as usize, i, &offset) };
            for m in n.style.transform.iter() {
                if let Move::Translate(x, y) = m {
                    let b = crate::style::Basis::default();
                    o.x += x.px(n.rect.w, &b).unwrap_or(0.0);
                    o.y += y.px(n.rect.h, &b).unwrap_or(0.0);
                }
            }
            if let Some(a) = n.anchor {
                let at = n.home;
                let to = self.anchored(i, a);
                o = Point::new(to.x - at.x, to.y - at.y);
                n = &self.tree.nodes[i];
                late.push(i);
            }
            offset[i] = o;
            shifted.push(i);
            if n.style.scrolls() {
                let room = Self::room(n);
                let (id, stick, open) = (n.id, n.stick, n.open);
                if let Some(k) = self.tree.keep.get_mut(&id) {
                    k.at_end &= !open;
                    if stick && k.at_end {
                        k.scroll.1 = room.1;
                        k.goal = None;
                    }
                    k.scroll = (k.scroll.0.clamp(0.0, room.0), k.scroll.1.clamp(0.0, room.1));
                    k.placed = k.scroll.1;
                }
            }
        }
        for i in shifted {
            let o = offset[i];
            let n = &mut self.tree.nodes[i];
            n.rect = n.home.shift(o.x, o.y);
            let scroll = self.tree.keep.get(&n.id).map_or((0.0, 0.0), |k| k.scroll);
            for p in &mut n.paras {
                p.rect = p.home.shift(o.x - scroll.0, o.y - scroll.1);
            }
        }
        let mut all = std::hash::DefaultHasher::new();
        for n in &self.tree.nodes {
            // The lines of a text field move inside it.
            let field = matches!(n.body, Body::Field(_)).then(|| self.tree.keep.get(&n.id)?.edit.as_ref());
            let scroll = field.flatten().map_or(0.0, |e| e.scroll);
            [n.rect.x, n.rect.y, n.rect.w, n.rect.h, scroll].map(f32::to_bits).hash(&mut all);
        }
        self.places = all.finish();
    }

    /// Another number whenever something has moved.
    pub fn places(&self) -> u64 {
        self.places
    }

    /// Every node, parents before their children.
    fn order(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.tree.nodes.len());
        let mut todo = vec![0usize];
        while let Some(i) = todo.pop() {
            out.push(i);
            todo.extend(self.tree.nodes[i].flow.iter().rev().map(|k| *k as usize));
        }
        if self.tree.nodes.is_empty() { Vec::new() } else { out }
    }

    /// How far the contents of a node have moved, for a child that may be fixed to something further out.
    fn inside(&self, parent: usize, child: usize, offset: &[Point]) -> Point {
        let fixed = self.tree.nodes[child].style.position == Position::Absolute;
        let mut at = parent;
        loop {
            let p = &self.tree.nodes[at];
            let o = offset[at];
            // An element placed by hand moves with what it is placed in, and scrolls with it only if that scrolls.
            if fixed && p.style.position == Position::Static && p.parent != NONE {
                at = p.parent as usize;
                continue;
            }
            let k =
                self.tree.keep.get(&p.id).map_or((0.0, 0.0), |k| if p.style.scrolls() { k.scroll } else { (0.0, 0.0) });
            return Point::new(o.x - k.0, o.y - k.1);
        }
    }

    fn anchored(&mut self, i: usize, a: Anchor) -> Point {
        let (w, h) = (self.tree.nodes[i].rect.w, self.tree.nodes[i].rect.h);
        let (sw, sh) = self.size;
        let keep_in = |v: f32, size: f32, room: f32, edge: f32| v.min(room - size - edge).max(edge);
        let id = self.tree.nodes[i].id;
        match a {
            Anchor::Below { of, gap, end } | Anchor::Above { of, gap, end } => {
                let x = if end { of.right() - w } else { of.x };
                let over = of.y - h - gap;
                let mut y = if matches!(a, Anchor::Above { .. }) { over.max(8.0) } else { of.bottom() + gap };
                if y + h > sh - 8.0 {
                    y = if over > 8.0 { over } else { sh - h - 8.0 };
                }
                Point::new(keep_in(x, w, sw, 8.0).round(), keep_in(y, h, sh, 8.0).round())
            }
            Anchor::Beside { of, gap, middle } => {
                let right = of.right() + gap;
                let x = if right + w > sw - 8.0 { of.x - gap - w } else { right };
                let y = if middle { of.center().y - h / 2.0 } else { of.y };
                Point::new(x.max(6.0).round(), keep_in(y, h, sh, 6.0).round())
            }
            Anchor::Tip { of } => {
                let below = of.bottom() + 34.0 < sh;
                let y = if below { of.bottom() + 6.0 } else { of.y - h - 6.0 };
                Point::new(keep_in(of.center().x - w / 2.0, w, sw, 6.0).round(), y.round())
            }
            Anchor::Window => {
                let keep = self.tree.keep.entry(id).or_default();
                let middle = ((sh - h) / 2.0).round();
                let top = match keep.held {
                    Some((top, for_h)) if for_h == sh => top,
                    _ => middle,
                };
                keep.held = Some((top, sh));
                Point::new(((sw - w) / 2.0).round(), top.min(sh - 32.0 - h).max(32.0_f32.min(middle)).round())
            }
        }
    }

    /// Remembers what is at the top of every list that sticks to its end, in case more is put in above it.
    fn hold_scroll(&self) -> Vec<(u64, u64, f32)> {
        let mut out = Vec::new();
        for n in self.tree.nodes.iter().filter(|n| n.stick && n.seen) {
            let Some(k) = self.tree.keep.get(&n.id).filter(|k| !k.at_end) else { continue };
            // The boxes may still stand where they were before the last bit of scrolling.
            let since = k.scroll.1 - k.placed;
            if let Some(m) = k.mark.and_then(|m| self.tree.index(m)) {
                let m = &self.tree.nodes[m];
                out.push((n.id, m.id, m.rect.y - since));
                continue;
            }
            let mut todo: Vec<u32> = n.kids.iter().rev().copied().collect();
            let mut depth = 0;
            while let Some(k) = todo.pop() {
                let kid = &self.tree.nodes[k as usize];
                if kid.attr("data-hold").is_some() {
                    if kid.rect.bottom() - since > n.rect.y + 60.0 {
                        out.push((n.id, kid.id, kid.rect.y - since));
                        break;
                    }
                } else if depth < 3 {
                    depth += 1;
                    todo.extend(kid.kids.iter().rev());
                }
            }
        }
        out
    }

    /// Where a list stood when another screen took its place is where it is again after that, unless another list like it
    /// was shown meanwhile.
    fn come_back(&mut self, held: &mut Vec<(u64, u64, f32)>) {
        if !self.tree.nodes.iter().any(|n| n.stick) {
            self.rests.append(held);
            return;
        }
        for (list, kid, y) in std::mem::take(&mut self.rests) {
            if let Some(k) = self.tree.keep.get_mut(&list) {
                k.at_end = false;
                held.push((list, kid, y));
            }
        }
    }

    fn let_go(&mut self, held: &[(u64, u64, f32)]) -> bool {
        let mut any = false;
        for (list, kid, y) in held {
            let Some(now) = self.tree.index(*kid).map(|i| self.tree.nodes[i].rect.y) else { continue };
            if let Some(k) = self.tree.keep.get_mut(list)
                && (now - y).abs() > 0.5
            {
                k.scroll.1 += now - y;
                k.goal = k.goal.map(|g| g + now - y);
                any = true;
            }
        }
        any
    }

    fn wishes(&mut self, now: f64) {
        if let Some((id, all)) = self.want_focus.take() {
            self.focus_on(&id, all, now);
            self.want_focus = None;
            self.asks.append(&mut self.want_then);
        }
        if let Some((id, middle)) = self.want_scroll.take() {
            self.scroll_to(&id, middle);
            self.want_scroll = None;
        }
        if let Some((id, r)) = self.want_select.take()
            && self.focus_on(&id, false, now)
        {
            self.with_edit(now, |e, _| {
                e.go(r.start, false);
                e.go(r.end, true);
            });
        }
    }

    /// What has this name. If a dialog and the page under it use the same one, the dialog's counts.
    pub(crate) fn by_name(&self, id: &str) -> Option<usize> {
        self.tree.nodes.iter().rposition(|n| n.attr("id") == Some(id))
    }

    /// Where the element with this id was drawn last.
    pub fn place_of(&self, id: &str) -> Option<Rect> {
        self.by_name(id).map(|i| self.tree.nodes[i].rect)
    }

    pub fn focus_on(&mut self, id: &str, all: bool, now: f64) -> bool {
        let Some(i) = self.by_name(id) else {
            self.want_focus = Some((id.to_owned(), all));
            return false;
        };
        // What only holds others together hands it on to the first of them.
        let nodes = &self.tree.nodes;
        let first = || (i + 1..nodes.len()).find(|n| nodes[*n].takes_focus() && self.is_in(*n, i));
        let i = if nodes[i].takes_focus() { i } else { first().unwrap_or(i) };
        let n = &self.tree.nodes[i];
        let id = n.id;
        // Whoever uses the keyboard has to see where it is now. In a text field, that is the caret.
        self.ring = self.keys && (n.tag == "button" || n.attr("data-roam").is_some());
        self.focus = Some(id);
        self.dirty = true;
        if let Some(e) = self.tree.keep.get_mut(&id).and_then(|k| k.edit.as_mut()) {
            e.touched = now;
            if all {
                e.pick_all();
            }
        }
        true
    }

    pub fn scroll_to(&mut self, id: &str, middle: bool) -> bool {
        let Some(i) = self.by_name(id) else {
            self.want_scroll = Some((id.to_owned(), middle));
            return false;
        };
        self.reveal(i, middle);
        true
    }

    pub fn scroll_end(&mut self, id: &str) {
        if let Some(i) = self.by_name(id) {
            let n = &self.tree.nodes[i];
            let (id, room) = (n.id, Self::room(n).1);
            if let Some(k) = self.tree.keep.get_mut(&id) {
                k.at_end = true;
                (k.goal, k.mark) = (None, None);
                k.scroll.1 = room;
            }
            self.dirty = true;
        }
    }

    /// Scrolls until an element can be seen.
    pub(crate) fn reveal(&mut self, i: usize, middle: bool) {
        self.bring(i, middle, 6.0);
    }

    /// Scrolls to an element, with some room between it and the edges.
    fn bring(&mut self, i: usize, middle: bool, gap: f32) {
        let (r, mark) = (self.tree.nodes[i].rect, self.tree.nodes[i].id);
        let mut at = self.tree.nodes[i].parent;
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            if n.style.scrolls() {
                let (id, view, (wide, room)) = (n.id, n.rect, Self::room(n));
                // What fades out near an edge can't be read there, and neither can what lies under a note.
                let top = self.under(r, view).max(view.y + n.style.fade.top);
                let bottom = view.bottom() - n.style.fade.bottom;
                if let Some(k) = self.tree.keep.get_mut(&id) {
                    let by = if middle {
                        r.center().y - view.center().y
                    } else if r.y < top + (gap - 6.0) {
                        r.y - top - gap
                    } else if r.bottom() > bottom - (gap - 6.0) {
                        r.bottom() - bottom + gap
                    } else {
                        0.0
                    };
                    (k.goal, k.mark) = (None, middle.then_some(mark));
                    k.scroll.1 = (k.scroll.1 + by).clamp(0.0, room);
                    k.at_end = k.scroll.1 >= room - 2.0;
                    let aside = (r.right() + gap - view.right()).max(0.0).min(r.x - gap - view.x);
                    k.scroll.0 = (k.scroll.0 + aside).clamp(0.0, wide);
                }
                self.dirty = true;
                return;
            }
            at = n.parent;
        }
    }

    /// Where a list starts to be in view for something in it: under whatever lies over its start, such as a note.
    fn under(&self, r: Rect, view: Rect) -> f32 {
        let over = self.tree.nodes.iter().filter(|n| n.seen && n.attr("data-over").is_some()).map(|n| n.rect);
        let over = over.filter(|o| o.x < r.right() && o.right() > r.x && o.y < view.center().y && o.h > 0.0);
        over.map(|o| o.bottom()).filter(|y| *y < view.bottom() - r.h).fold(view.y, f32::max)
    }

    /// Moves lists on that are on their way. In each 60th of a second they get 28 % closer, however many pictures the
    /// screen shows in that time.
    fn glide(&mut self, now: f64) -> bool {
        let mut any = false;
        let by = now - std::mem::replace(&mut self.glided, now);
        // The first picture shows the start of the way.
        let by = if self.glides { by.clamp(0.0, 0.1) } else { self.period };
        let part = 1.0 - 0.72f32.powf((by * 60.0) as f32);
        for k in self.tree.keep.values_mut() {
            if let Some(goal) = k.goal {
                let left = goal - k.scroll.1;
                if left.abs() < 0.6 {
                    k.scroll.1 = goal;
                    k.goal = None;
                } else {
                    k.scroll.1 += left * part;
                }
                any = true;
            }
        }
        self.glides = any;
        any
    }

    // ---- finding things ----

    /// The part of an element that can be seen. If it was scrolled away, it is a thin line at the edge there, so that it
    /// doesn't lie over what is next to the list.
    pub(crate) fn in_sight(&self, i: usize) -> Rect {
        let (r, c) = (self.tree.nodes[i].rect, self.clip(i));
        let within = |from: f32, to: f32, low: f32, high: f32| {
            let from = from.clamp(low, (high - 1.0).max(low));
            (from, to.clamp(from + 1.0, high.max(from + 1.0)) - from)
        };
        let ((x, w), (y, h)) = (within(r.x, r.right(), c.x, c.right()), within(r.y, r.bottom(), c.y, c.bottom()));
        Rect::new(x, y, w, h)
    }

    /// The part of the window an element can be seen in.
    fn clip(&self, i: usize) -> Rect {
        let mut r = Rect::new(0.0, 0.0, self.size.0, self.size.1);
        let mut at = i;
        loop {
            let n = &self.tree.nodes[at];
            let out = n.style.position == Position::Absolute;
            let mut up = n.parent;
            while out && up != NONE && self.tree.nodes[up as usize].style.position == Position::Static {
                up = self.tree.nodes[up as usize].parent;
            }
            if up == NONE || n.anchor.is_some() {
                return r;
            }
            at = up as usize;
            if self.tree.nodes[at].style.clips() {
                r = r.cross(&self.tree.nodes[at].rect);
            }
        }
    }

    /// The order children are drawn in: what is placed by hand comes later, by its depth.
    pub fn stacked(nodes: &[Node<S>], i: usize) -> Cow<'_, [u32]> {
        let flow = &nodes[i].flow;
        let level = |k: u32| {
            let s = &nodes[k as usize].style;
            let flex = matches!(nodes[i].style.display, crate::style::Display::Flex | crate::style::Display::Grid);
            match s.z {
                Some(z) if s.position != Position::Static || flex => (z, i32::from(z == 0)),
                _ => (0, i32::from(s.position != Position::Static)),
            }
        };
        if flow.iter().all(|k| level(*k) == (0, 0)) {
            return Cow::Borrowed(flow);
        }
        let mut out = flow.clone();
        out.sort_by_key(|k| level(*k));
        Cow::Owned(out)
    }

    /// Whether something under a point goes along with whatever pulls at it, such as a slider.
    pub fn goes_along(&self, p: Point) -> bool {
        let mut at = self.at(p).map_or(NONE, |i| i as u32);
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            if matches!(n.body, Body::Slider { .. }) || n.handler(On::Drag).is_some() {
                return true;
            }
            at = n.parent;
        }
        false
    }

    /// The topmost element under a point.
    pub fn at(&self, p: Point) -> Option<usize> {
        if self.tree.nodes.is_empty() {
            return None;
        }
        self.at_in(0, p, Rect::new(0.0, 0.0, self.size.0, self.size.1))
    }

    /// Whether files can be let go here. Parts of a window that have nothing to do with them say so with `data-no-files`.
    pub fn takes_files(&self, p: Point) -> bool {
        let mut at = self.at(p).map_or(NONE, |i| i as u32);
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            if n.attr("data-no-files").is_some() {
                return false;
            }
            at = n.parent;
        }
        true
    }

    fn at_in(&self, i: usize, p: Point, clip: Rect) -> Option<usize> {
        let n = &self.tree.nodes[i];
        if n.text.is_some() || !n.seen && n.style.display == crate::style::Display::None {
            return None;
        }
        let inner = if n.style.clips() { clip.cross(&n.rect) } else { clip };
        if n.style.clips() && !inner.has(p) {
            return None;
        }
        for k in Self::stacked(&self.tree.nodes, i).iter().rev().copied() {
            let kid = &self.tree.nodes[k as usize];
            let c = if kid.anchor.is_some() { Rect::new(0.0, 0.0, self.size.0, self.size.1) } else { inner };
            if let Some(hit) = self.at_in(k as usize, p, c) {
                return Some(hit);
            }
        }
        if !n.style.pointer || !n.style.visible || n.has(flag::INERT) {
            return None;
        }
        for para in &n.paras {
            if para.rect.has(p) && clip.has(p) {
                let (x, y) = (p.x - para.rect.x, p.y - para.rect.y);
                let line = para.lines.lines.iter().find(|l| y >= l.top && y < l.top + l.height);
                let by = line.map_or(0.0, |l| shift(para.align, para.rect.w, l.width));
                if let Some(r) = para.lines.run_at(x - by, y).and_then(|r| para.runs.get(r as usize)) {
                    let t = &self.tree.nodes[r.node as usize];
                    let owner = if t.text.is_some() { t.parent as usize } else { r.node as usize };
                    if owner != i && self.tree.nodes[owner].style.pointer {
                        return Some(owner);
                    }
                }
            }
        }
        // The box around a link that goes over two lines also holds words that aren't part of it.
        let inline = n.style.display == crate::style::Display::Inline;
        (n.seen && !inline && n.rect.has(p) && clip.has(p)).then_some(i)
    }

    fn path(&self, i: Option<usize>) -> Vec<u64> {
        let mut out = Vec::new();
        let mut at = i.map_or(NONE, |i| i as u32);
        while at != NONE {
            out.push(self.tree.nodes[at as usize].id);
            at = self.tree.nodes[at as usize].parent;
        }
        out
    }

    /// Finds out what the pointer is on. Tells whether that is something else than before.
    fn refresh_hover(&mut self) -> bool {
        let hit = self
            .pointer
            .filter(|_| self.pressed.as_ref().is_none_or(|p| p.drag.is_none() && p.slider.is_none()))
            .and_then(|p| self.at(p));
        if self.pressed.as_ref().is_some_and(|p| p.drag.is_some() || p.slider.is_some()) {
            return false;
        }
        let path = self.path(hit);
        let other = path != self.hover;
        if other {
            self.hover = path;
            self.dirty = true;
        }
        self.cursor = hit.map_or(Cursor::Default, |i| {
            let n = &self.tree.nodes[i];
            if n.is_field()
                || (n.style.cursor == Cursor::Default && self.spot(self.pointer.unwrap_or_default(), true).is_some())
            {
                Cursor::Text
            } else {
                n.style.cursor
            }
        });
        other
    }

    /// What the pointer is on that has something to say about itself.
    fn hinting(&self) -> Option<u64> {
        let tip = |i: usize| self.tree.nodes[i].attr("data-tip").is_some_and(|t| !t.is_empty());
        self.hover.iter().find(|id| self.tree.index(**id).is_some_and(tip)).copied()
    }

    fn watch_tip(&mut self, now: f64) {
        let on = self.hinting().filter(|_| self.pressed.is_none());
        if on.is_some() && on == self.told {
            return;
        }
        if self.pressed.is_none() {
            self.told = None;
        }
        match (on, self.rest) {
            (Some(id), Some((r, since))) if r == id => {
                if now - since >= 0.38 && self.tip != Some(id) {
                    self.tip = Some(id);
                    self.stale = true;
                }
            }
            (Some(id), _) => {
                self.rest = Some((id, now));
                self.stale |= self.tip.take().is_some();
            }
            (None, _) => {
                self.rest = None;
                self.stale |= self.tip.take().is_some();
            }
        }
    }

    // ---- telling the app ----

    pub(crate) fn cx(&self, now: f64) -> Cx {
        Cx {
            win: self.name.clone(),
            window: Point::new(self.size.0, self.size.1),
            pointer: self.pointer.unwrap_or_default(),
            mods: self.mods,
            now,
            sel: self.sel(),
            clicks: self.pressed.as_ref().map_or(0, |p| p.clicks),
            ..Cx::default()
        }
    }

    fn sel(&self) -> std::ops::Range<usize> {
        let edit = || self.tree.keep.get(&self.tree.nodes[self.field()?].id)?.edit.as_ref();
        edit().map_or(0..0, Edit::range)
    }

    /// Calls the nearest handler from an element outwards. Returns the element that had it.
    pub(crate) fn tell(&mut self, from: usize, what: On, mut cx: Cx, state: &mut S) -> Option<u64> {
        let mut at = from as u32;
        let mut found = None;
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            let off = n.has(flag::DISABLED) && matches!(what, On::Click | On::Menu | On::Down | On::Input);
            if off {
                return found;
            }
            if let Some(h) = n.handler(what) {
                cx.rect = n.rect;
                cx.around = if n.parent == NONE { n.rect } else { self.tree.nodes[n.parent as usize].rect };
                cx.pass = what == On::Key;
                cx.id = n.id;
                cx.context = what == On::Menu && !cx.keyboard;
                cx.name.clear();
                if matches!(what, On::Click | On::Menu) {
                    self.words(at as usize, true, &mut cx.name);
                }
                if what == On::Menu && n.is_field() {
                    let caret = || self.tree.keep.get(&n.id)?.edit.as_ref().map(|e| e.caret);
                    cx.letter = if cx.keyboard { caret() } else { Some(self.field_at(at as usize, cx.pointer)) };
                }
                cx.boxes.clear();
                let mut up = at;
                while up != NONE && matches!(what, On::Click | On::Menu | On::Down) {
                    let n = &self.tree.nodes[up as usize];
                    cx.boxes.push((n.classes.clone(), n.rect));
                    up = n.parent;
                }
                found = Some(n.id);
                cx.same = false;
                h(state, &mut cx);
                self.stale |= !cx.same;
                self.asks.append(&mut cx.asks);
                if !cx.pass {
                    return found;
                }
            }
            let n = &self.tree.nodes[at as usize];
            // Pressing a button never counts as pressing what it lies on.
            if what == On::Down && (n.tag == "button" || n.is_field()) {
                return found;
            }
            at = self.tree.nodes[at as usize].parent;
        }
        if what == On::Key { None } else { found }
    }

    fn tell_id(&mut self, id: Option<u64>, what: On, cx: Cx, state: &mut S) {
        if let Some(i) = id.and_then(|id| self.tree.index(id))
            && self.tree.nodes[i].handler(what).is_some()
        {
            self.tell(i, what, cx, state);
        }
    }

    pub fn event(&mut self, e: Event, state: &mut S, now: f64) {
        let was = (self.focus, self.sel());
        self.take_in(e, state, now);
        if self.focus.is_some() && self.focus == was.0 && self.sel() != was.1 {
            self.tell_id(self.focus, On::Select, self.cx(now), state);
        }
    }

    /// Does what a handler asked for, or gives it back if that takes a window.
    pub fn grant(&mut self, a: Ask, state: &mut S, now: f64) -> Option<Ask> {
        match a {
            // The screen is about to change, and what this is about may only be there afterwards.
            Ask::Focus(id, all) if self.stale => self.want_focus = Some((id, all)),
            Ask::ScrollTo(id) if self.stale => self.want_scroll = Some((id, true)),
            Ask::Show(id) if self.stale => self.want_scroll = Some((id, false)),
            Ask::Paste | Ask::Type(_) if self.stale && self.want_focus.is_some() => self.want_then.push(a),
            Ask::Focus(id, all) => {
                self.finish(state, now);
                self.focus_on(&id, all, now);
            }
            Ask::Blur => self.set_focus(None, false, state, now),
            Ask::Select(id, range) => self.want_select = Some((id, range)),
            Ask::Step(by) => {
                if !self.turn_in_grid(if by < 0 { &Key::Up } else { &Key::Down }, state, now) {
                    self.step(by);
                }
            }
            Ask::Type(t) => self.type_text(&t, state, now),
            Ask::Press(p) => {
                // It stands for a line in a menu. Nobody holds these keys, so nobody lets them go.
                let held = self.mods;
                self.event(Event::Press(p), state, now);
                self.mods = held;
            }
            Ask::ScrollTo(id) => {
                self.scroll_to(&id, true);
            }
            Ask::Stay(id) => {
                let mut at = self.by_name(&id).map_or(NONE, |i| self.tree.nodes[i].parent);
                while at != NONE {
                    let n = &self.tree.nodes[at as usize];
                    if n.stick
                        && let Some(k) = self.tree.keep.get_mut(&n.id)
                    {
                        k.at_end = false;
                    }
                    at = n.parent;
                }
            }
            Ask::Show(id) => {
                self.scroll_to(&id, false);
            }
            Ask::ScrollEnd(id) => self.scroll_end(&id),
            a => return Some(a),
        }
        None
    }

    fn take_in(&mut self, e: Event, state: &mut S, now: f64) {
        match e {
            Event::Move(p) => self.moved(p, state, now),
            Event::Leave => {
                if self.pressed.is_none() {
                    self.pointer = None;
                    let was = self.hover.clone();
                    self.refresh_hover();
                    self.crossed(&was, state, now);
                }
            }
            Event::Down(b, clicks) => {
                self.finish(state, now);
                self.down(b, clicks, state, now);
            }
            Event::Up(b) => self.up(b, state, now),
            Event::Wheel(by, glide) => self.wheel(by, glide, state, now),
            Event::Press(p) => {
                // An input method keeps the keys that it needs, so this one is for Warble.
                if p.mods.main() || p.mods.alt || !matches!(p.key, Key::Char(_) | Key::Other) {
                    self.finish(state, now);
                }
                self.press(p, state, now);
            }
            Event::Text(t) => {
                self.with_edit(now, |e, _| e.pending.clear());
                self.type_text(&t, state, now);
            }
            // On Wayland, one comes after every picture, and mostly there is nothing in it.
            Event::Pending(t) if self.pending() == Some(&*t) => {}
            Event::Pending(t) => {
                self.with_edit(now, |e, _| e.pending = t);
                self.stale = true;
            }
            Event::Away => {
                self.pressed = None;
                self.carried = None;
                self.over = None;
                self.dirty = true;
            }
        }
    }

    fn crossed(&mut self, was: &[u64], state: &mut S, now: f64) {
        let is = self.hover.clone();
        for id in was.iter().filter(|i| !is.contains(i)) {
            self.tell_id(Some(*id), On::Leave, self.cx(now), state);
        }
        for id in is.iter().rev().filter(|i| !was.contains(i)) {
            self.tell_id(Some(*id), On::Enter, self.cx(now), state);
        }
    }

    fn moved(&mut self, p: Point, state: &mut S, now: f64) {
        self.pointer = Some(p);
        let was = self.hover.clone();
        self.refresh_hover();
        self.crossed(&was, state, now);
        let far = |a: Point| (a.x - p.x).hypot(a.y - p.y) > 4.0;
        let Some(d) = &mut self.pressed else {
            if let Some(i) = self.hover.first().and_then(|id| self.tree.index(*id)) {
                self.tell(i, On::Move, self.cx(now), state);
            }
            return;
        };
        let from = d.at;
        if let Some((list, grab)) = d.bar {
            if let Some(i) = self.tree.index(list) {
                let n = &self.tree.nodes[i];
                let (view, room) = (n.rect, Self::room(n).1);
                let bar = crate::draw::thumb(view.h, n.reach.1, 0.0).1;
                if let Some(k) = self.tree.keep.get_mut(&list) {
                    k.scroll.1 = ((p.y - view.y - grab - 2.0) / (view.h - bar - 4.0).max(1.0) * room).clamp(0.0, room);
                    k.at_end = k.scroll.1 >= room - 2.0;
                    (k.goal, k.mark) = (None, None);
                }
                self.dirty = true;
                self.scrolled(i, state, now);
            }
        } else if let Some(s) = d.slider {
            self.slide(s, p, state, now);
        } else if let Some(f) = d.field {
            let clicks = d.clicks;
            if let Some(i) = self.tree.index(f).filter(|_| clicks < 3) {
                let at = self.field_at(i, p);
                self.with_edit(now, |e, _| if clicks == 2 { e.pick_words(at) } else { e.go(at, true) });
            }
        } else if d.drag.is_some() {
            let id = d.drag;
            let cx = Cx { from, ..self.cx(now) };
            self.tell_id(id, On::Drag, cx, state);
        } else if d.carry.is_some() && (d.carrying || far(from)) {
            d.carrying = true;
            let what = d.carry.clone();
            self.carried.clone_from(&what);
            let mut target = self.at(p).map_or(NONE, |i| i as u32);
            while target != NONE && self.tree.nodes[target as usize].handler(On::Drop).is_none() {
                target = self.tree.nodes[target as usize].parent;
            }
            let id = (target != NONE).then(|| self.tree.nodes[target as usize].id);
            if id != self.over {
                self.tell_id(self.over, On::Leave, self.cx(now), state);
                self.over = id;
                let cx = Cx { text: what.unwrap_or_default(), ..self.cx(now) };
                self.tell_id(id, On::Over, cx, state);
            }
            self.dirty = true;
        } else if d.text
            && far(from)
            && let (Some(a), Some(b)) = (self.spot(from, false), self.spot(p, false))
        {
            self.pick = Some((a, b));
            self.dirty = true;
        }
    }

    fn down(&mut self, button: Button, clicks: u8, state: &mut S, now: f64) {
        self.keys = false;
        let Some(p) = self.pointer else { return };
        self.stale |= self.tip.take().is_some();
        self.rest = None;
        self.told = self.hinting();
        let hit = self.at(p);
        let path = self.path(hit);
        let had_pick = self.pick.take().is_some();
        let mut d = Pressed {
            path,
            button,
            at: p,
            drag: None,
            field: None,
            slider: None,
            bar: None,
            clicks,
            text: false,
            carry: None,
            carrying: false,
        };
        self.dirty = true;
        // Many people click everything twice. The second click isn't for what only came with the first one, such as a dialog
        // that a click beside it closes again.
        if clicks > 1 && self.clicked.is_some_and(|c| !d.path.contains(&c)) {
            return;
        }
        self.clicked = None;
        let Some(hit) = hit else { return };
        if button == Button::Left
            && let Some(bar) = self.bar_at(p)
        {
            d.bar = Some(bar);
            self.pressed = Some(d);
            return;
        }
        // The keyboard follows the mouse to whatever can take it.
        let mut at = hit as u32;
        let mut focus = None;
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            // The entries of a list are for the arrow keys. The mouse picks the text in them.
            let entry = n.attr("data-roam").is_some() || n.attr("role") == Some("listitem");
            if button == Button::Left && focus.is_none() && n.takes_focus() && !entry {
                focus = Some(at as usize);
            }
            if button == Button::Left
                && d.drag.is_none()
                && n.handler(On::Drag).is_some()
                && focus.is_none_or(|f| f == at as usize)
            {
                d.drag = Some(n.id);
            }
            if d.carry.is_none() {
                d.carry = n.attr("data-drag").map(str::to_owned);
            }
            at = n.parent;
        }
        if button == Button::Left {
            let keeps = self
                .hover
                .iter()
                .any(|h| self.tree.index(*h).is_some_and(|i| self.tree.nodes[i].attr("data-keep-focus").is_some()));
            if let Some(f) = focus {
                let n = &self.tree.nodes[f];
                let id = n.id;
                let (field, slider) = (n.is_field(), matches!(n.body, Body::Slider { .. }));
                if !keeps || field {
                    self.set_focus(Some(id), false, state, now);
                }
                if field {
                    d.field = Some(id);
                    let to = self.field_at(f, p);
                    let keep = self.mods.shift;
                    self.with_edit(now, |e, _| match clicks {
                        1 => e.go(to, keep),
                        2 => e.pick_word(to),
                        _ => e.pick_line(to),
                    });
                } else if slider {
                    d.slider = Some(id);
                }
            } else if self.spot(p, true).is_some() || self.spot(p, false).is_some() {
                d.text = true;
                if clicks == 2 {
                    self.pick_word(p);
                    d.text = false;
                } else if clicks > 2 {
                    self.pick_para(p);
                    d.text = false;
                }
            } else if !keeps && !had_pick {
                self.set_focus(None, false, state, now);
            }
        }
        let slider = d.slider;
        self.pressed = Some(d);
        if let Some(s) = slider {
            self.slide(s, p, state, now);
        }
        self.tell(hit, On::Down, Cx { right: button == Button::Right, ..self.cx(now) }, state);
    }

    fn up(&mut self, button: Button, state: &mut S, now: f64) {
        let Some(p) = self.pointer else { return };
        let Some(d) = self.pressed.take_if(|d| d.button == button) else { return };
        self.dirty = true;
        self.carried = None;
        if d.carrying {
            let cx = Cx { text: d.carry.unwrap_or_default(), ..self.cx(now) };
            let over = self.over.take();
            self.tell_id(over, On::Drop, cx, state);
            return;
        }
        if d.bar.is_some() {
            return;
        }
        if d.drag.is_some() {
            let cx = Cx { from: d.at, ..self.cx(now) };
            self.tell_id(d.drag, On::Up, cx, state);
        }
        if self.pick.is_some() && button == Button::Left {
            return;
        }
        self.refresh_hover();
        let here = self.path(self.at(p));
        let Some(both) = here.iter().find(|i| d.path.contains(i)).and_then(|id| self.tree.index(*id)) else { return };
        match button {
            Button::Left => {
                self.clicked = self.tell(both, On::Click, Cx { clicks: d.clicks, ..self.cx(now) }, state);
            }
            Button::Right => {
                self.tell(both, On::Menu, self.cx(now), state);
            }
            Button::Middle => {}
        }
    }

    /// The press goes on somewhere else, such as when the system moves the window along with the mouse. Nothing here comes
    /// of it any more.
    pub fn moved_away(&mut self) {
        (self.pressed, self.carried, self.over) = (None, None, None);
        self.dirty = true;
    }

    fn wheel(&mut self, by: Point, glide: bool, state: &mut S, now: f64) {
        let Some(mut at) = self.pointer.and_then(|p| self.at(p)).map(|i| i as u32) else { return };
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            let (rx, ry) = Self::room(n);
            let id = n.id;
            let sideways = by.x.abs() > by.y.abs() || (ry == 0.0 && rx > 0.0);
            let up = n.parent;
            if !sideways && matches!(&n.body, Body::Field(f) if f.multiline) {
                let room = self.field_room(at as usize);
                if let Some(e) = self.tree.keep.get_mut(&id).and_then(|k| k.edit.as_mut()).filter(|_| room > 0.0) {
                    e.scroll = (e.scroll + by.y).clamp(0.0, room);
                    self.dirty = true;
                    return;
                }
            }
            if (sideways && rx > 0.0) || (!sideways && ry > 0.0) {
                let Some(k) = self.tree.keep.get_mut(&id) else { return };
                if sideways {
                    let d = if by.x == 0.0 { by.y } else { by.x };
                    k.scroll.0 = (k.scroll.0 + d).clamp(0.0, rx);
                } else {
                    let to = (k.goal.unwrap_or(k.scroll.1) + by.y).clamp(0.0, ry);
                    k.mark = None;
                    if glide {
                        k.goal = Some(to);
                    } else {
                        k.goal = None;
                        k.scroll.1 = to;
                    }
                    k.at_end = to >= ry - 2.0;
                }
                self.dirty = true;
                self.scrolled(at as usize, state, now);
                return;
            }
            at = up;
        }
    }

    fn scrolled(&mut self, i: usize, state: &mut S, now: f64) {
        let n = &self.tree.nodes[i];
        if n.handler(On::Scroll).is_none() {
            return;
        }
        let cx = Cx { scroll: self.scroll_of(n), ..self.cx(now) };
        self.tell(i, On::Scroll, cx, state);
    }

    /// The scroll bar under a point: its list, and where on the bar the point is.
    fn bar_at(&self, p: Point) -> Option<(u64, f32)> {
        self.hover.iter().find_map(|id| {
            let i = self.tree.index(*id)?;
            let n = &self.tree.nodes[i];
            let room = Self::room(n).1;
            if room < 1.0 || n.style.scrollbar.is_clear() || p.x < n.rect.right() - 11.0 || !n.rect.has(p) {
                return None;
            }
            let k = self.tree.keep.get(id)?;
            let (top, h) = crate::draw::thumb(n.rect.h, n.reach.1, k.scroll.1);
            let y = p.y - n.rect.y - top;
            (y >= -2.0 && y <= h + 2.0).then_some((*id, y))
        })
    }

    pub fn set_focus(&mut self, id: Option<u64>, ring: bool, state: &mut S, now: f64) {
        if self.focus == id && self.ring == ring {
            return;
        }
        if self.focus != id {
            self.finish(state, now);
        }
        let was = std::mem::replace(&mut self.focus, id);
        self.trail.clear();
        self.ring = ring;
        self.dirty = true;
        if was != id {
            let is_field =
                |id: Option<u64>| id.and_then(|id| self.tree.index(id)).is_some_and(|i| self.tree.nodes[i].is_field());
            if ring || is_field(id) {
                self.wrote = None;
            } else if is_field(was) {
                self.wrote = was;
            }
            for (id, what) in [(was, On::Blur), (id, On::Focus)] {
                if let Some(i) = id.and_then(|id| self.tree.index(id)) {
                    self.tell(i, what, self.cx(now), state);
                }
            }
        }
    }

    // ---- typing ----

    fn field(&self) -> Option<usize> {
        let i = self.tree.index(self.focus?)?;
        self.tree.nodes[i].is_field().then_some(i)
    }

    /// The `id` of the field that has the keyboard.
    pub fn field_id(&self) -> Option<String> {
        self.tree.nodes[self.field()?].attr("id").map(str::to_owned)
    }

    /// What an input method has begun to write in the field that has the keyboard.
    fn pending(&self) -> Option<&str> {
        let n = &self.tree.nodes[self.field()?];
        Some(&self.tree.keep.get(&n.id)?.edit.as_ref()?.pending)
    }

    /// Takes what an input method has begun to write as it stands, because the keyboard is about to go somewhere else.
    fn finish(&mut self, state: &mut S, now: f64) {
        let Some(t) = self.pending().filter(|t| !t.is_empty()).map(str::to_owned) else { return };
        self.with_edit(now, |e, _| e.pending.clear());
        self.type_text(&t, state, now);
        self.finished = true;
    }

    /// Whether that has just happened. Then the input method has to begin anew.
    pub fn has_finished(&mut self) -> bool {
        std::mem::take(&mut self.finished)
    }

    /// Whether the keyboard goes into a text field, and where its caret is.
    pub fn caret(&self) -> Option<Rect> {
        let i = self.field()?;
        let n = &self.tree.nodes[i];
        let e = self.tree.keep.get(&n.id)?.edit.as_ref()?;
        let (lines, origin) = self.field_lines(i);
        let (line, x) = e.place(&lines);
        let l = lines.lines.get(line)?;
        Some(Rect::new(origin.x + x, origin.y + l.top, 1.0, l.height))
    }

    /// The text of a field as it is laid out, and where it starts.
    pub fn field_lines(&self, i: usize) -> (Rc<Layout>, Point) {
        let n = &self.tree.nodes[i];
        let Body::Field(f) = &n.body else { return (Rc::default(), Point::default()) };
        let b = crate::style::Basis::default();
        let px = |k: usize| n.style.pad[k].px(n.rect.w, &b).unwrap_or(0.0) + n.style.border[k];
        let inner = Rect::new(n.rect.x + px(3), n.rect.y + px(0), n.rect.w - px(1) - px(3), n.rect.h - px(0) - px(2));
        let shown = n.edit_text.clone().unwrap_or_default();
        let shown = if f.secret { "•".repeat(shown.chars().count()) } else { shown };
        let runs = field_runs(&shown, &f.ink, &Face::of(&n.style));
        let fit =
            Fit { width: f.multiline.then_some(inner.w + 0.01), wrap: f.multiline, break_any: true, ..Fit::default() };
        let lines = self.text.borrow_mut().layout(&runs, fit);
        let k = self.tree.keep.get(&n.id);
        let scroll = k.and_then(|k| k.edit.as_ref()).map_or(0.0, |e| e.scroll);
        let y = if f.multiline { inner.y - scroll } else { inner.y + (inner.h - lines.height).max(0.0) / 2.0 };
        let x = if f.multiline { inner.x } else { inner.x - scroll };
        (lines, Point::new(x, y))
    }

    fn field_at(&self, i: usize, p: Point) -> usize {
        let (lines, o) = self.field_lines(i);
        let at = lines.hit(p.x - o.x, p.y - o.y);
        let n = &self.tree.nodes[i];
        if matches!(&n.body, Body::Field(f) if f.secret) {
            let text = n.edit_text.as_deref().unwrap_or_default();
            return text.char_indices().nth(at / "•".len()).map_or(text.len(), |(i, _)| i);
        }
        at
    }

    /// Works on the focused field, then keeps its caret in view.
    fn with_edit<R>(&mut self, now: f64, f: impl FnOnce(&mut Edit, &Layout) -> R) -> Option<R> {
        let i = self.field()?;
        let (lines, _) = self.field_lines(i);
        let id = self.tree.nodes[i].id;
        let e = self.tree.keep.get_mut(&id)?.edit.as_mut()?;
        e.touched = now;
        let out = f(e, &lines);
        let text = e.shown();
        self.tree.nodes[i].edit_text = Some(text);
        self.follow_caret(i);
        self.dirty = true;
        Some(out)
    }

    fn follow_caret(&mut self, i: usize) {
        let Some(c) = self.caret() else { return };
        let n = &self.tree.nodes[i];
        let (r, id) = (n.rect, n.id);
        let multi = matches!(&n.body, Body::Field(f) if f.multiline);
        let b = crate::style::Basis::default();
        let px = |k: usize| n.style.pad[k].px(r.w, &b).unwrap_or(0.0);
        let (lo, hi, a, z) = if multi {
            (r.y + px(0), r.bottom() - px(2), c.y, c.bottom())
        } else {
            (r.x + px(3), r.right() - px(1) - 1.0, c.x, c.x + 1.0)
        };
        if let Some(e) = self.tree.keep.get_mut(&id).and_then(|k| k.edit.as_mut()) {
            if a < lo {
                e.scroll = (e.scroll - (lo - a)).max(0.0);
            } else if z > hi {
                e.scroll += z - hi;
            }
            if e.text.is_empty() {
                e.scroll = 0.0;
            }
        }
    }

    fn changed(&mut self, state: &mut S, now: f64) {
        let Some(i) = self.field() else { return };
        let id = self.tree.nodes[i].id;
        let text = self.tree.keep.get(&id).and_then(|k| k.edit.as_ref()).map(|e| e.text.clone()).unwrap_or_default();
        let cx = Cx { text, ..self.cx(now) };
        self.tell(i, On::Input, cx, state);
        self.stale = true;
    }

    pub fn type_text(&mut self, t: &str, state: &mut S, now: f64) {
        let Some(i) = self.field() else { return };
        let Body::Field(f) = &self.tree.nodes[i].body else { return };
        let (multi, max) = (f.multiline, f.max);
        if self.with_edit(now, |e, _| e.insert(t, multi, max)) == Some(true) {
            self.changed(state, now);
        }
    }

    /// Where the caret is in the focused field, for whoever completes what is typed there.
    pub fn typed(&self) -> Option<(&str, usize)> {
        let i = self.field()?;
        let e = self.tree.keep.get(&self.tree.nodes[i].id)?.edit.as_ref()?;
        Some((&e.text, e.caret))
    }

    /// The text that is picked, on the page or in a field.
    pub fn picked(&self) -> Option<String> {
        if let Some(i) = self.field() {
            let secret = matches!(&self.tree.nodes[i].body, Body::Field(f) if f.secret);
            let e = self.tree.keep.get(&self.tree.nodes[i].id)?.edit.as_ref()?;
            if !e.picked().is_empty() && !secret {
                return Some(e.picked().to_owned());
            }
        }
        let picks = self.picks();
        let mut out = String::new();
        for (i, p, r) in picks {
            if !out.is_empty() {
                out.push('\n');
            }
            let mut at = 0;
            for run in self.tree.nodes[i].paras[p].runs.iter() {
                let Some((_, h, _)) = run.space else {
                    let (from, to) = (r.start.max(at), r.end.min(at + run.text.len()));
                    out.push_str(run.text.get(from.saturating_sub(at)..to.saturating_sub(at)).unwrap_or_default());
                    at += run.text.len();
                    continue;
                };
                // A box among the words, such as a small picture, goes by its name. One without a height is only room
                // around something.
                if h > 0.0 && r.start <= at && r.end > at {
                    let n = &self.tree.nodes[run.node as usize];
                    match n.attr("data-copy") {
                        Some(t) => out.push_str(t),
                        None => self.words(run.node as usize, true, &mut out),
                    }
                }
                at += '\u{a0}'.len_utf8();
            }
        }
        let out = out.replace('\u{a0}', " ");
        (!out.trim().is_empty()).then_some(out)
    }

    fn press(&mut self, p: Press, state: &mut S, now: f64) {
        self.mods = p.mods;
        self.keys = true;
        self.stale |= self.tip.take().is_some();
        self.rest = None;
        let from = self.focus.and_then(|f| self.tree.index(f)).unwrap_or(0);
        if self.tree.nodes.is_empty() {
            return;
        }
        let cx = Cx {
            press: Some(p.clone()),
            keyboard: true,
            typing: self.field().is_some(),
            text: self.typed().map(|t| t.0.to_owned()).unwrap_or_default(),
            ..self.cx(now)
        };
        if self.tell(from, On::Key, cx, state).is_some() {
            return;
        }
        if self.field().is_some() && self.edit_key(&p, state, now) {
            return;
        }
        let main = p.mods.main();
        let copies = match &p.key {
            Key::Char(c) => main && c.eq_ignore_ascii_case("c"),
            Key::Insert => p.mods.ctrl && !p.mods.shift && !cfg!(target_os = "macos"),
            _ => false,
        };
        match &p.key {
            Key::Tab if !main && !p.mods.alt => self.tab(p.mods.shift, state, now),
            _ if copies => {
                if let Some(t) = self.picked() {
                    self.asks.push(Ask::Copy(t));
                }
            }
            Key::Enter | Key::Char(_) if self.focus.is_some() && !main => {
                let space = matches!(&p.key, Key::Char(c) if c == " ");
                if (space || p.key == Key::Enter)
                    && !p.repeat
                    && let Some(i) = self.focus.and_then(|f| self.tree.index(f))
                    && self.tree.nodes[i].tag == "button"
                {
                    self.ring = true;
                    let cx = Cx { keyboard: true, pointer: self.tree.nodes[i].rect.center(), ..self.cx(now) };
                    self.tell(i, On::Click, cx, state);
                } else if p.key == Key::Enter
                    && !p.repeat
                    && let Some(i) = self.focus.and_then(|f| self.tree.index(f))
                    && self.tree.nodes[i].attr("data-roam").is_some()
                {
                    let cx = Cx { keyboard: true, pointer: self.tree.nodes[i].rect.center(), ..self.cx(now) };
                    self.tell(i, On::Menu, cx, state);
                }
            }
            // Many keyboards have no key for menus.
            k if *k == Key::Menu || *k == Key::F(10) && p.mods.shift => {
                if let Some(i) = self.focus.and_then(|f| self.tree.index(f)) {
                    let cx = Cx { keyboard: true, pointer: self.tree.nodes[i].rect.center(), ..self.cx(now) };
                    self.tell(i, On::Menu, cx, state);
                }
            }
            Key::Left | Key::Right | Key::Up | Key::Down => {
                if let Some(i) = self.focus.and_then(|f| self.tree.index(f))
                    && let Body::Slider { min, max, step, value } = self.tree.nodes[i].body
                {
                    let by = if matches!(p.key, Key::Left | Key::Down) { -step } else { step };
                    let cx = Cx { value: (value + by).clamp(min, max), keyboard: true, ..self.cx(now) };
                    self.ring = true;
                    self.tell(i, On::Input, cx, state);
                } else if !self.turn_in_grid(&p.key, state, now) {
                    self.turn(matches!(p.key, Key::Left | Key::Up), state, now);
                }
            }
            Key::PageUp | Key::PageDown if !main && !p.mods.alt => self.turn_page(p.key == Key::PageUp, state, now),
            Key::Home | Key::End if !main && !p.mods.alt => self.far(p.key == Key::Home, state, now),
            _ => {}
        }
    }

    /// Picks the choice before or after the one that has the keyboard.
    fn turn(&mut self, back: bool, state: &mut S, now: f64) {
        let Some(i) = self.focus.and_then(|f| self.tree.index(f)) else { return };
        let all = self.choices(i);
        if let Some(at) = all.iter().position(|n| *n == i) {
            self.choose(all[(at + if back { all.len() - 1 } else { 1 }) % all.len()], state, now);
            return;
        }
        let Some(i) = self.roamed(i) else { return };
        let all = self.roams(i);
        let at = all.iter().position(|n| *n == i);
        let to = at.and_then(|at| if back { at.checked_sub(1) } else { Some(at + 1) });
        if let Some(to) = to.and_then(|to| all.get(to)) {
            self.roam_to(*to, state, now);
        }
    }

    /// The entries of the grid that this one belongs to, such as all emoji. Tab stops at one of them.
    fn grid(&self, i: usize) -> Vec<usize> {
        let nodes = &self.tree.nodes;
        let mut at = nodes[i].parent;
        while at != NONE && nodes[at as usize].attr("data-grid").is_none() {
            at = nodes[at as usize].parent;
        }
        if at == NONE {
            return vec![];
        }
        let all = at as usize + 1..nodes.len();
        all.take_while(|n| self.is_in(*n, at as usize)).filter(|n| nodes[*n].takes_focus() && nodes[*n].seen).collect()
    }

    /// Goes to the entry of a grid beside, above or below the one that has the keyboard.
    fn turn_in_grid(&mut self, key: &Key, state: &mut S, now: f64) -> bool {
        let Some(i) = self.focus.and_then(|f| self.tree.index(f)) else { return false };
        let all = self.grid(i);
        let Some(at) = all.iter().position(|n| *n == i) else { return false };
        let nodes = &self.tree.nodes;
        let c = nodes[i].rect.center();
        let up = *key == Key::Up;
        let to = match key {
            Key::Left => at.checked_sub(1).map(|n| all[n]),
            Key::Right => all.get(at + 1).copied(),
            _ => {
                // How far away the row is comes first, then how far to the side.
                let far = |n: &usize| {
                    let o = nodes[*n].rect.center();
                    (if up { c.y - o.y } else { o.y - c.y }, (o.x - c.x).abs())
                };
                let there = all.iter().copied().filter(|n| far(n).0 > 1.0);
                there.min_by(|a, b| {
                    let (a, b) = (far(a), far(b));
                    if (a.0 - b.0).abs() > 1.0 { a.0.total_cmp(&b.0) } else { a.1.total_cmp(&b.1) }
                })
            }
        };
        if let Some(to) = to {
            self.roam_to(to, state, now);
        }
        true
    }

    /// The entries of the long list that this one belongs to, such as the messages of a chat. Tab stops at one of them,
    /// and the arrow keys go from one to the next.
    fn roams(&self, i: usize) -> Vec<usize> {
        let nodes = &self.tree.nodes;
        if nodes[i].attr("data-roam").is_none() || nodes[i].parent == NONE {
            return vec![];
        }
        let kids = nodes[nodes[i].parent as usize].kids.iter().map(|k| *k as usize);
        kids.filter(|k| nodes[*k].attr("data-roam").is_some() && nodes[*k].seen).collect()
    }

    fn roam_to(&mut self, i: usize, state: &mut S, now: f64) {
        self.set_focus(Some(self.tree.nodes[i].id), true, state, now);
        // Its buttons show above it.
        self.bring(i, false, 24.0);
    }

    /// The entry of a long list that something is in.
    fn roamed(&self, i: usize) -> Option<usize> {
        let mut at = i as u32;
        while at != NONE {
            if self.tree.nodes[at as usize].attr("data-roam").is_some() {
                return Some(at as usize);
            }
            at = self.tree.nodes[at as usize].parent;
        }
        None
    }

    /// The choices next to each other that this one belongs to.
    fn choices(&self, i: usize) -> Vec<usize> {
        let nodes = &self.tree.nodes;
        let is = |i: usize, role| nodes[i].attr("role") == Some(role);
        if !is(i, "radio") {
            return vec![];
        }
        let mut group = i;
        while !is(group, "radiogroup") {
            match nodes[group].parent {
                NONE => return vec![],
                up => group = up as usize,
            }
        }
        let fine = |n: &usize| is(*n, "radio") && nodes[*n].takes_focus() && self.is_in(*n, group);
        (group..nodes.len()).filter(fine).collect()
    }

    fn choose(&mut self, to: usize, state: &mut S, now: f64) {
        let nodes = &self.tree.nodes;
        let cx = Cx { keyboard: true, pointer: nodes[to].rect.center(), ..self.cx(now) };
        self.set_focus(Some(nodes[to].id), true, state, now);
        self.tell(to, On::Click, cx, state);
    }

    fn edit_key(&mut self, p: &Press, state: &mut S, now: f64) -> bool {
        let Some(i) = self.field() else { return false };
        let Body::Field(f) = &self.tree.nodes[i].body else { return false };
        let (multi, secret) = (f.multiline, f.secret);
        let mac = cfg!(target_os = "macos");
        let main = p.mods.main();
        let keep = p.mods.shift;
        let step = if mac && p.mods.meta {
            Step::Line
        } else if (mac && p.mods.alt) || (!mac && p.mods.ctrl) {
            Step::Word
        } else {
            Step::Letter
        };
        // The keys that cut, copied and pasted before there were letters for it still do, except on a Mac.
        let old = match (&p.key, p.mods.ctrl, p.mods.shift) {
            _ if mac || p.mods.alt || p.mods.meta => None,
            (Key::Delete, false, true) if self.picked().is_some_and(|t| !t.is_empty()) => Some('x'),
            (Key::Insert, true, false) => Some('c'),
            (Key::Insert, false, true) => Some('v'),
            _ => None,
        };
        let main = main || old.is_some();
        let letter = old.or(p.plain.map(|c| c.to_ascii_lowercase()));
        let page = self.page_of(i);
        // Text fields of a Mac also know these. Warble's own shortcuts there all go with Command, so nothing else wants them.
        let control = if mac && p.mods.ctrl && !p.mods.meta && !p.mods.alt { letter } else { None };
        let changed = match &p.key {
            _ if matches!(control, Some('a' | 'e')) => {
                let back = control == Some('a');
                self.with_edit(now, |e, _| e.walk(back, Step::Line, keep)).map(|()| false)
            }
            // At the end of a line, it takes the break.
            _ if control == Some('k') => {
                self.with_edit(now, |e, _| e.delete(false, Step::Line) || e.delete(false, Step::Letter))
            }
            _ if matches!(control, Some('d' | 'h')) => {
                self.with_edit(now, |e, _| e.delete(control == Some('h'), Step::Letter))
            }
            Key::Up | Key::Down if mac && p.mods.meta => {
                self.with_edit(now, |e, _| e.walk(p.key == Key::Up, Step::All, keep)).map(|()| false)
            }
            Key::Left | Key::Right if multi && step == Step::Line => {
                self.with_edit(now, |e, l| e.edge(p.key == Key::Left, keep, l)).map(|()| false)
            }
            Key::Home | Key::End if multi && !main => {
                self.with_edit(now, |e, l| e.edge(p.key == Key::Home, keep, l)).map(|()| false)
            }
            Key::PageUp | Key::PageDown if page > 0 => {
                self.with_edit(now, |e, l| e.leap(p.key == Key::PageUp, page, keep, l)).map(|()| false)
            }
            Key::Left => self.with_edit(now, |e, _| e.walk(true, step, keep)).map(|()| false),
            Key::Right => self.with_edit(now, |e, _| e.walk(false, step, keep)).map(|()| false),
            Key::Home => self
                .with_edit(now, |e, _| e.walk(true, if main { Step::All } else { Step::Line }, keep))
                .map(|()| false),
            Key::End => self
                .with_edit(now, |e, _| e.walk(false, if main { Step::All } else { Step::Line }, keep))
                .map(|()| false),
            Key::Up | Key::Down if multi => {
                let up = p.key == Key::Up;
                self.with_edit(now, |e, l| {
                    if !e.climb(up, keep, l) {
                        e.walk(up, Step::All, keep);
                    }
                })
                .map(|()| false)
            }
            Key::Backspace => self.with_edit(now, |e, _| e.delete(true, step)),
            Key::Delete if old.is_none() => self.with_edit(now, |e, _| e.delete(false, step)),
            Key::Enter if multi => {
                self.type_text("\n", state, now);
                return true;
            }
            _ if main && !p.mods.alt => match letter {
                Some('a') => self.with_edit(now, |e, _| e.pick_all()).map(|()| false),
                Some('c' | 'x') => {
                    if secret {
                        return true;
                    }
                    let picked = self.with_edit(now, |e, _| e.picked().to_owned()).unwrap_or_default();
                    if picked.is_empty() {
                        return false;
                    }
                    // What nobody else may have doesn't stay in the history of the clipboard either.
                    let hide = self.field().is_some_and(|i| self.tree.nodes[i].attr("data-secret").is_some());
                    self.asks.push(if hide { Ask::CopySecret(picked) } else { Ask::Copy(picked) });
                    if letter == Some('x') {
                        self.with_edit(now, |e, _| e.delete(true, Step::Letter))
                    } else {
                        Some(false)
                    }
                }
                Some('v') => {
                    self.asks.push(Ask::Paste);
                    Some(false)
                }
                Some('z') if keep => self.with_edit(now, |e, _| e.redo()),
                Some('z') => self.with_edit(now, |e, _| e.undo()),
                Some('y') => self.with_edit(now, |e, _| e.redo()),
                _ => return false,
            },
            _ => {
                let Some(t) = &p.text else { return false };
                self.type_text(t, state, now);
                return true;
            }
        };
        if changed == Some(true) {
            self.changed(state, now);
        }
        true
    }

    /// How many lines of a field make a page, if it holds more than it can show.
    fn page_of(&self, i: usize) -> usize {
        let Body::Field(f) = &self.tree.nodes[i].body else { return 0 };
        if !f.multiline || self.field_room(i) <= 0.0 {
            return 0;
        }
        let tall = self.field_lines(i).0.lines.first().map_or(1.0, |l| l.height.max(1.0));
        ((self.tree.nodes[i].rect.h / tall) as usize).saturating_sub(1).max(1)
    }

    /// Scrolls by most of a page: the list around whatever has the keyboard, or else the largest one.
    fn turn_page(&mut self, up: bool, state: &mut S, now: f64) {
        let nodes = &self.tree.nodes;
        let fine = |i: &usize| nodes[*i].seen && !nodes[*i].has(flag::INERT) && Self::room(&nodes[*i]).1 > 0.0;
        // What lies behind a dialog stays where it is.
        let front = nodes.iter().rposition(|n| n.seen && n.attr("role") == Some("dialog")).unwrap_or(0);
        let mut at = self.focus.and_then(|f| self.tree.index(f)).map_or(NONE, |i| i as u32);
        while at != NONE && !fine(&(at as usize)) {
            at = nodes[at as usize].parent;
        }
        let large = |i: &usize| nodes[*i].rect.w * nodes[*i].rect.h;
        let most = || (front..nodes.len()).filter(|i| fine(i) && (front == 0 || self.is_in(*i, front)));
        let found = (at != NONE).then_some(at as usize);
        let Some(i) = found.or_else(|| most().max_by(|a, b| large(a).total_cmp(&large(b)))) else { return };
        let (id, room, by) = (nodes[i].id, Self::room(&nodes[i]).1, nodes[i].rect.h * 0.85);
        let Some(k) = self.tree.keep.get_mut(&id) else { return };
        let to = (k.goal.unwrap_or(k.scroll.1) + if up { -by } else { by }).clamp(0.0, room);
        (k.mark, k.goal, k.at_end) = (None, Some(to), to >= room - 2.0);
        self.dirty = true;
        self.scrolled(i, state, now);
    }

    /// The buttons of the menu that is open.
    fn in_menu(&self) -> Vec<usize> {
        let nodes = &self.tree.nodes;
        let Some(menu) = nodes.iter().rposition(|n| n.seen && n.attr("role") == Some("menu")) else { return vec![] };
        let fine = |&i: &usize| nodes[i].tag == "button" && nodes[i].takes_focus() && self.is_in(i, menu);
        (menu..nodes.len()).filter(fine).collect()
    }

    /// Moves the focus this many buttons on in the menu that is open.
    pub fn step(&mut self, by: i32) {
        let all = self.in_menu();
        let now = self.focus.and_then(|f| all.iter().position(|&i| self.tree.nodes[i].id == f));
        let next = match now {
            Some(n) => (n as i32 + by).rem_euclid(all.len() as i32) as usize,
            None if by < 0 => all.len().saturating_sub(1),
            None => 0,
        };
        // From the field above a grid, it is the first one in there.
        let nodes = &self.tree.nodes;
        let grid = |n: &usize| nodes[*n].seen && nodes[*n].attr("data-grid").is_some();
        let first = || {
            let g = (0..nodes.len()).rfind(grid).filter(|_| all.is_empty() && by > 0)?;
            (g + 1..nodes.len()).find(|n| nodes[*n].takes_focus() && self.is_in(*n, g))
        };
        if let Some(i) = all.get(next).copied().or_else(first) {
            self.step_to(i);
        }
    }

    fn step_to(&mut self, i: usize) {
        self.focus = Some(self.tree.nodes[i].id);
        self.ring = true;
        self.dirty = true;
        self.reveal(i, false);
    }

    /// Goes to the first or the last one of a menu, of the choices next to each other, or of what a slider has.
    fn far(&mut self, back: bool, state: &mut S, now: f64) {
        let at = self.focus.and_then(|f| self.tree.index(f));
        if let Some(i) = at
            && let Body::Slider { min, max, .. } = self.tree.nodes[i].body
        {
            let cx = Cx { value: if back { min } else { max }, keyboard: true, ..self.cx(now) };
            self.ring = true;
            self.tell(i, On::Input, cx, state);
            return;
        }
        let all = self.in_menu();
        if let Some(i) = if back { all.first() } else { all.last() } {
            self.step_to(*i);
            return;
        }
        let Some(i) = at else { return };
        let all = self.choices(i);
        if let Some(to) = if back { all.first() } else { all.last() } {
            if *to != i {
                self.choose(*to, state, now);
            }
            return;
        }
        let all = self.roamed(i).map(|i| self.roams(i)).unwrap_or_default();
        if let Some(to) = if back { all.first() } else { all.last() } {
            self.roam_to(*to, state, now);
        }
    }

    /// Moves the focus to the next element that can take it, staying inside a window or a menu that is open.
    fn tab(&mut self, back: bool, state: &mut S, now: f64) {
        let nodes = &self.tree.nodes;
        let trap = nodes.iter().rposition(|n| n.seen && matches!(n.attr("role"), Some("dialog" | "menu")));
        // What fills the window hides everything before it, but not what opens over it.
        let cover = nodes.iter().rposition(|n| n.seen && n.attr("data-cover").is_some());
        let within = |i: usize| {
            let Some(t) = trap else { return cover.is_none_or(|c| i > c) };
            let mut at = i as u32;
            while at != NONE {
                if at as usize == t {
                    return i != t;
                }
                // A call or a note lies over a dialog, so it can be answered from there.
                if at as usize > t && matches!(nodes[at as usize].attr("role"), Some("alertdialog" | "status")) {
                    return true;
                }
                at = nodes[at as usize].parent;
            }
            false
        };
        // Of a long list, it is the entry that has the focus, or the last one.
        let mine = self.focus.and_then(|f| self.tree.index(f)).and_then(|i| self.roamed(i));
        let here = self.focus.and_then(|f| self.tree.index(f));
        let mut skip = HashSet::new();
        for g in (0..nodes.len()).filter(|n| nodes[*n].seen && nodes[*n].attr("data-grid").is_some()) {
            let all = (g + 1..nodes.len()).find(|n| nodes[*n].takes_focus() && self.is_in(*n, g)).map(|n| self.grid(n));
            let all = all.unwrap_or_default();
            let stop = here.filter(|h| all.contains(h)).or(all.first().copied());
            skip.extend(all.into_iter().filter(|n| Some(*n) != stop));
        }
        // Whatever is in another entry is left out as well. The arrow keys lead there.
        let mut last = HashMap::new();
        for i in (0..nodes.len()).filter(|i| nodes[*i].seen && nodes[*i].attr("data-roam").is_some()) {
            last.insert(nodes[i].parent, i);
        }
        // Of choices next to each other, it is the one that is picked. The arrow keys lead to the others.
        for g in (0..nodes.len()).filter(|n| nodes[*n].seen && nodes[*n].attr("role") == Some("radiogroup")) {
            let Some(one) = (g + 1..nodes.len()).find(|n| nodes[*n].attr("role") == Some("radio") && self.is_in(*n, g))
            else {
                continue;
            };
            let all: Vec<usize> = self.choices(one).into_iter().filter(|n| nodes[*n].seen).collect();
            let picked = || all.iter().find(|n| nodes[**n].attr("aria-checked") == Some("true"));
            let stop = here.filter(|h| all.contains(h)).or_else(|| picked().or(all.first()).copied());
            skip.extend(all.into_iter().filter(|n| Some(*n) != stop));
        }
        let stops = |i: usize| {
            !skip.contains(&i)
                && self.roamed(i).is_none_or(|e| {
                    let list = nodes[e].parent;
                    mine.filter(|m| nodes[*m].parent == list).or(last.get(&list).copied()) == Some(e)
                })
        };
        let all: Vec<usize> = (0..nodes.len())
            .filter(|i| {
                let n = &nodes[*i];
                n.takes_focus()
                    && stops(*i)
                    && n.seen
                    && n.style.visible
                    && n.rect.w > 0.0
                    && n.attr("tabindex") != Some("-1")
                    && within(*i)
            })
            .collect();
        if all.is_empty() {
            return;
        }
        let at = here.and_then(|i| all.iter().position(|a| *a == i));
        // A page can say where its first step is, if that isn't the first button in the window.
        let first = || nodes.iter().position(|n| n.seen && n.attr("data-first").is_some());
        let from = here.or_else(|| self.after_trail()).or_else(first).unwrap_or(0);
        let next = match (at, back) {
            (Some(i), false) => (i + 1) % all.len(),
            (Some(i), true) => (i + all.len() - 1) % all.len(),
            (None, false) => all.iter().position(|a| *a >= from).unwrap_or(0),
            (None, true) => all.iter().rposition(|a| *a < from).unwrap_or(all.len() - 1),
        };
        let mut i = all[next];
        // On the way back into a long list, the entry as a whole comes before whatever is in it.
        if back && let Some(m) = self.roamed(i) {
            let new = mine.is_none_or(|w| self.tree.nodes[w].parent != self.tree.nodes[m].parent);
            if new && self.tree.nodes[m].takes_focus() {
                i = m;
            }
        }
        let id = self.tree.nodes[i].id;
        self.set_focus(Some(id), true, state, now);
        self.reveal(i, false);
    }

    fn slide(&mut self, id: u64, p: Point, state: &mut S, now: f64) {
        let Some(i) = self.tree.index(id) else { return };
        let n = &self.tree.nodes[i];
        let Body::Slider { min, max, step, value } = n.body else { return };
        let k = ((p.x - n.rect.x - 7.0) / (n.rect.w - 14.0).max(1.0)).clamp(0.0, 1.0);
        let to = (min + ((max - min) * k / step).round() * step).clamp(min, max);
        if to != value {
            let cx = Cx { value: to, ..self.cx(now) };
            self.tell(i, On::Input, cx, state);
        }
    }

    // ---- picking text on the page ----

    /// The place in the page's text nearest to a point. With `on`, only if the point is on the text itself.
    fn spot(&self, p: Point, on: bool) -> Option<Spot> {
        let mut best: Option<(f32, Spot)> = None;
        for i in 0..self.tree.nodes.len() {
            let n = &self.tree.nodes[i];
            if n.paras.is_empty() || !self.can_pick(i) {
                continue;
            }
            for (k, para) in n.paras.iter().enumerate() {
                let r = para.rect;
                if on && !(r.has(p) && self.clip(i).has(p)) {
                    continue;
                }
                let dy = if p.y < r.y {
                    r.y - p.y
                } else if p.y >= r.bottom() {
                    p.y - r.bottom()
                } else {
                    0.0
                };
                if on {
                    let l = para.lines.lines.iter().find(|l| p.y - r.y < l.top + l.height)?;
                    if p.x > r.x + shift(para.align, r.w, l.width) + l.width + 2.0 {
                        continue;
                    }
                }
                if best.as_ref().is_none_or(|(d, _)| dy < *d) {
                    let at = if p.y >= r.bottom() { usize::MAX } else { para.lines.hit(p.x - r.x, p.y - r.y) };
                    best = Some((dy, (n.id, k, at)));
                }
            }
        }
        best.filter(|(d, _)| !on || *d == 0.0).map(|(_, s)| s)
    }

    /// Text can be picked inside elements marked for it.
    fn can_pick(&self, i: usize) -> bool {
        let mut at = i as u32;
        while at != NONE {
            let n = &self.tree.nodes[at as usize];
            if n.tag == "button" || !n.style.select {
                return false;
            }
            if n.attr("data-pick").is_some() {
                return true;
            }
            at = n.parent;
        }
        false
    }

    fn pick_word(&mut self, p: Point) {
        use unicode_segmentation::UnicodeSegmentation;
        let Some((id, k, at)) = self.spot(p, true) else { return };
        let Some(i) = self.tree.index(id) else { return };
        let whole: String = self.tree.nodes[i].paras[k]
            .runs
            .iter()
            .map(|r| if r.space.is_some() { "\u{a0}" } else { &*r.text })
            .collect();
        if let Some((s, w)) = whole.split_word_bound_indices().find(|(s, w)| at >= *s && at <= s + w.len()) {
            self.pick = Some(((id, k, s), (id, k, s + w.len())));
        }
    }

    fn pick_para(&mut self, p: Point) {
        if let Some((id, k, _)) = self.spot(p, true) {
            self.pick = Some(((id, k, 0), (id, k, usize::MAX)));
        }
    }

    /// Every stretch of picked text, from top to bottom: the node, its paragraph, and the part of it.
    pub fn picks(&self) -> Vec<(usize, usize, std::ops::Range<usize>)> {
        let Some((a, b)) = self.pick else { return Vec::new() };
        let mut at = vec![0; self.tree.nodes.len()];
        for (n, i) in self.order().into_iter().enumerate() {
            at[i] = n + 1;
        }
        // What is left and right of a quote belongs to the same element, and the quote is between them.
        let place = |i: usize, k: usize| {
            let first = self.tree.nodes[i].paras[k].runs.iter().map(|r| at[r.node as usize]).find(|n| *n > at[i]);
            (first.unwrap_or(at[i]), k)
        };
        let mut all = Vec::new();
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if at[i] > 0 && !n.paras.is_empty() && self.can_pick(i) {
                all.extend((0..n.paras.len()).map(|k| (place(i, k), i, k)));
            }
        }
        all.sort_unstable();
        let find = |s: &Spot| all.iter().position(|(_, i, k)| self.tree.nodes[*i].id == s.0 && *k == s.1);
        let (Some(x), Some(y)) = (find(&a), find(&b)) else { return Vec::new() };
        let (from, to) = if (x, a.2) <= (y, b.2) { ((x, a.2), (y, b.2)) } else { ((y, b.2), (x, a.2)) };
        let mut out = Vec::new();
        for (n, (_, i, k)) in all.iter().enumerate().take(to.0 + 1).skip(from.0) {
            let runs = &self.tree.nodes[*i].paras[*k].runs;
            let len = runs.iter().map(|r| if r.space.is_some() { 2 } else { r.text.len() }).sum();
            let s = if n == from.0 { from.1.min(len) } else { 0 };
            let e = if n == to.0 { to.1.min(len) } else { len };
            if s < e {
                out.push((*i, *k, s..e));
            }
        }
        out
    }
}

/// Splits a field's text into runs wherever it changes its looks. After a break at its end comes an empty line, which has
/// to be there for the caret.
pub fn field_runs(text: &str, ink: &[crate::el::Ink], face: &Face) -> Vec<Run> {
    let mut out = inked(text, ink, face);
    if text.ends_with('\n') {
        out.push(Run { text: " ".into(), face: face.clone(), node: 0, space: None });
    }
    out
}

fn inked(text: &str, ink: &[crate::el::Ink], face: &Face) -> Vec<Run> {
    let run = |t: &str, face: Face, n: u32| Run { text: t.into(), face, node: n, space: None };
    if ink.is_empty() || text.is_empty() {
        return vec![run(text, face.clone(), 0)];
    }
    let mut out = Vec::new();
    let mut at = 0;
    for (n, i) in ink.iter().enumerate() {
        let (s, e) = (i.range.start.max(at).min(text.len()), i.range.end.min(text.len()));
        // That is only a line, which doesn't change the letters.
        if i.class == "wrong" || s >= e || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
            continue;
        }
        if s > at {
            out.push(run(&text[at..s], face.clone(), 0));
        }
        let mut f = face.clone();
        match i.class {
            "bold" => f.weight = 600,
            "italic" => f.italic = true,
            "strike" => f.strike = true,
            _ => {}
        }
        out.push(run(&text[s..e], f, n as u32 + 1));
        at = e;
    }
    if at < text.len() {
        out.push(run(&text[at..], face.clone(), 0));
    }
    out
}
