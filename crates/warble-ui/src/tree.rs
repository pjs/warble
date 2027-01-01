// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The elements of one screen, each with the style the sheet gives it.

use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use crate::css::{
    Atom, Comb, Compound, Cond, Decl, Pseudo, PseudoEl, Selector, Sheet, Vars, atom, bit, classes, resolve,
};
use crate::edit::Edit;
use crate::el::{Body, El, Handler, Kid, On};
use crate::geom::Rect;
use crate::layout::Para;
use crate::quick::{Map, Quick};
use crate::style::{Animation, Display, Ease, MOVING, Move, Prop, Style, Timing};

pub const NONE: u32 = u32::MAX;

pub mod flag {
    pub const HOVER: u16 = 1;
    pub const ACTIVE: u16 = 2;
    pub const FOCUS: u16 = 4;
    pub const RING: u16 = 8;
    pub const FOCUS_IN: u16 = 16;
    pub const RING_IN: u16 = 32;
    pub const DISABLED: u16 = 64;
    pub const INERT: u16 = 128;
    /// A field with nothing in it.
    pub const HINT: u16 = 256;
    /// Inside something that doesn't show at all.
    pub const GONE: u16 = 512;
}

pub struct Node<S> {
    pub id: u64,
    pub parent: u32,
    pub prev: u32,
    pub next: u32,
    pub kids: Vec<u32>,
    /// The children and whatever the sheet puts around them.
    pub flow: Vec<u32>,
    pub tag: &'static str,
    pub tag_atom: Atom,
    pub classes: Rc<[Atom]>,
    /// A bit for every class and for the tag, and those of everything it is in. See [`bit`].
    own: u64,
    above: u64,
    /// Stands for all that rules which only look at an element and what it is in can see.
    line: u64,
    pub attrs: Vec<(&'static str, String)>,
    pub css: Vec<Rc<Vec<Decl>>>,
    pub size: Option<(f32, f32)>,
    pub anchor: Option<crate::el::Anchor>,
    pub body: Body,
    pub on: Vec<(On, Handler<S>)>,
    pub flags: u16,
    pub stick: bool,
    /// See [`El::far`].
    pub far: bool,
    pub open: bool,
    pub text: Option<Arc<str>>,
    pub style: Rc<Style>,
    pub uid: u64,
    /// See [`Style::shape`].
    pub shape: (u64, bool),
    pub rect: Rect,
    /// Where it would be if nothing was scrolled.
    pub home: Rect,
    /// The size inside the padding, for rules that depend on it.
    pub inner: (f32, f32),
    pub reach: (f32, f32),
    pub paras: Vec<Para>,
    pub seen: bool,
    pub edit_text: Option<String>,
}

impl<S> Node<S> {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }

    pub fn has(&self, f: u16) -> bool {
        self.flags & f != 0
    }

    pub fn handler(&self, what: On) -> Option<Handler<S>> {
        self.on.iter().find(|(o, _)| *o == what).map(|(_, h)| h.clone())
    }

    pub fn is_field(&self) -> bool {
        matches!(self.body, Body::Field(_))
    }

    pub fn takes_focus(&self) -> bool {
        !self.has(flag::DISABLED | flag::INERT)
            && (self.tag == "button"
                || matches!(self.body, Body::Field(_) | Body::Slider { .. })
                || self.attr("tabindex").is_some())
    }
}

struct Running {
    prop: Prop,
    from: Rc<Style>,
    to: Rc<Style>,
    start: f64,
    time: Timing,
}

/// What is remembered about an element from one screen to the next.
#[derive(Default)]
pub struct Keep {
    target: Option<Rc<Style>>,
    shown: Option<Rc<Style>>,
    runs: Vec<Running>,
    animation: Option<(Rc<Animation>, f64)>,
    pub scroll: (f32, f32),
    /// How far it was scrolled when the boxes were put in their places.
    pub placed: f32,
    pub goal: Option<f32>,
    /// What it was scrolled to the middle for. That stays in its place while things around it change their size, until
    /// someone scrolls on.
    pub mark: Option<u64>,
    pub at_end: bool,
    pub inner: (f32, f32),
    /// The size its handler was last told.
    pub size: (f32, f32),
    /// Whether its handler knows it as close to its end.
    pub near: Option<bool>,
    /// Whether its handler knows it as out of sight over the top.
    pub above: Option<bool>,
    /// Whether its handler knows it as close to what is in sight.
    pub close: bool,
    pub edit: Option<Edit>,
    /// Where a window that opened in the middle has its top edge.
    pub held: Option<(f32, f32)>,
    pub seen: u32,
    /// Where it is in the list.
    at: u32,
}

/// A style, with a number of its own, and its [`Style::shape`].
type Look = (u64, Rc<Style>, (u64, bool));

thread_local! {
    /// The style of everything that is inside something that doesn't show, and of what has none yet.
    static GONE: Rc<Style> = Rc::new(Style { display: Display::None, ..Style::default() });
}

pub struct Tree<S> {
    pub nodes: Vec<Node<S>>,
    pub keep: Map<u64, Keep>,
    pub sheet: Rc<Sheet>,
    /// The number of nodes that came from the screen itself.
    real: usize,
    cache: Map<(u64, u64), Look>,
    /// The rules that match an element, by its [`Node::line`], and what of it they are for.
    lines: Map<(u64, usize), Rc<[u32]>>,
    next: u64,
    pass: u32,
    /// Something is moving, so another frame is due.
    pub moving: bool,
    /// When something starts to move that waits for its time. Until then, no picture is due for it.
    pub starts: f64,
    /// Something small moves on and on, like a wheel that turns while something loads.
    pub turning: bool,
    /// Something is moving that changes where things go, or how something else looks.
    shifting: bool,
    /// What goes on moving forever, with the style of what it is in.
    turners: Vec<(usize, u64, Rc<Style>)>,
    /// Whether the last round of styling left something in need of another layout.
    pub reshaped: bool,
}

/// What of an element needs its style anew.
#[derive(Clone, Copy, Default, PartialEq)]
enum Redo {
    #[default]
    Nothing,
    Itself,
    /// With everything in it.
    All,
}

impl<S> Tree<S> {
    pub fn new(sheet: Rc<Sheet>) -> Self {
        Self {
            nodes: Vec::new(),
            keep: Map::default(),
            sheet,
            real: 0,
            cache: Map::default(),
            lines: Map::default(),
            next: 1,
            pass: 0,
            moving: false,
            starts: f64::INFINITY,
            turning: false,
            shifting: false,
            turners: Vec::new(),
            reshaped: false,
        }
    }

    pub fn index(&self, id: u64) -> Option<usize> {
        if let Some(at) = self.keep.get(&id)
            && at.seen == self.pass
            && self.nodes.get(at.at as usize).is_some_and(|n| n.id == id)
        {
            return Some(at.at as usize);
        }
        self.nodes.iter().position(|n| n.id == id)
    }

    /// Replaces the screen. What was remembered about elements that are still there is kept.
    pub fn build(&mut self, root: El<S>) {
        self.nodes.clear();
        self.pass += 1;
        self.add(root, NONE, 0, 0, 0);
        self.real = self.nodes.len();
        let pass = self.pass;
        self.keep.retain(|_, k| k.seen == pass);
        if self.cache.len() > 20_000 {
            self.cache.clear();
        }
        if self.lines.len() > 20_000 {
            self.lines.clear();
        }
    }

    fn add(&mut self, el: El<S>, parent: u32, parent_id: u64, index: usize, down: u16) -> u32 {
        let el = el.open_up();
        let mut h = Quick::default();
        parent_id.hash(&mut h);
        el.tag.hash(&mut h);
        match &el.key {
            Some(k) => k.hash(&mut h),
            None => index.hash(&mut h),
        }
        let mut id = h.finish() | 1;
        // Two with the same key would be one and the same to a screen reader, which can't take that.
        while self.keep.get(&id).is_some_and(|k| k.seen == self.pass) {
            id = id.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29) | 1;
        }
        let at = self.nodes.len() as u32;
        let keep = self.keep.entry(id).or_insert_with(|| Keep { at_end: true, ..Keep::default() });
        (keep.seen, keep.at) = (self.pass, at);
        let mut flags = down;
        if el.disabled {
            flags |= flag::DISABLED;
        }
        if el.inert {
            flags |= flag::INERT;
        }
        let mut edit_text = None;
        if let Body::Field(f) = &el.body {
            match &mut keep.edit {
                Some(e) => e.sync(&f.value, f.secret),
                None => keep.edit = Some(Edit::new(&f.value)),
            }
            let text = keep.edit.as_ref().map(|e| {
                let mut t = e.text.clone();
                t.insert_str(e.range().end.min(t.len()), &e.pending);
                t
            });
            if text.as_deref().unwrap_or_default().is_empty() {
                flags |= flag::HINT;
            }
            edit_text = text;
        }
        let inner = keep.inner;
        let (tag_atom, (classes, bits)) = (atom(el.tag), classes(&el.class));
        let above =
            if parent == NONE { 0 } else { self.nodes[parent as usize].own | self.nodes[parent as usize].above };
        self.nodes.push(Node {
            id,
            parent,
            prev: NONE,
            next: NONE,
            kids: Vec::with_capacity(el.kids.len()),
            flow: Vec::new(),
            tag: el.tag,
            tag_atom,
            classes,
            own: bits | bit(tag_atom),
            above,
            line: 0,
            attrs: el.attrs,
            css: el.css,
            size: el.size,
            anchor: el.anchor,
            body: el.body,
            on: el.on,
            flags,
            stick: el.stick,
            far: el.far,
            open: el.open,
            text: None,
            style: GONE.with(Rc::clone),
            uid: 0,
            shape: (0, false),
            rect: Rect::default(),
            home: Rect::default(),
            inner,
            reach: (0.0, 0.0),
            paras: Vec::new(),
            seen: false,
            edit_text,
        });
        let pass_on = flags & flag::INERT;
        let mut last = NONE;
        for (i, kid) in el.kids.into_iter().enumerate() {
            match kid {
                Kid::None => {}
                Kid::Text(t) => {
                    let k = self.nodes.len() as u32;
                    self.nodes.push(Self::plain(
                        id ^ (i as u64 + 2).wrapping_mul(0x9E37_79B9_7F4A_7C15),
                        at,
                        Some(t),
                        pass_on,
                    ));
                    self.nodes[at as usize].kids.push(k);
                }
                Kid::El(e) => {
                    let k = self.add(e, at, id, i, pass_on);
                    self.nodes[k as usize].prev = last;
                    if last != NONE {
                        self.nodes[last as usize].next = k;
                    }
                    last = k;
                    self.nodes[at as usize].kids.push(k);
                }
            }
        }
        at
    }

    fn plain(id: u64, parent: u32, text: Option<Arc<str>>, flags: u16) -> Node<S> {
        Node {
            id,
            parent,
            prev: NONE,
            next: NONE,
            kids: Vec::new(),
            flow: Vec::new(),
            tag: "",
            tag_atom: 0,
            classes: Rc::default(),
            own: 0,
            above: 0,
            line: 0,
            attrs: Vec::new(),
            css: Vec::new(),
            size: None,
            anchor: None,
            body: Body::None,
            on: Vec::new(),
            flags,
            stick: false,
            far: false,
            open: false,
            text,
            style: GONE.with(Rc::clone),
            uid: 0,
            shape: (0, false),
            rect: Rect::default(),
            home: Rect::default(),
            inner: (0.0, 0.0),
            reach: (0.0, 0.0),
            paras: Vec::new(),
            seen: false,
            edit_text: None,
        }
    }

    fn compound(&self, i: usize, c: &Compound) -> bool {
        let n = &self.nodes[i];
        n.text.is_none()
            && c.tag.is_none_or(|t| t == n.tag_atom)
            && c.classes.iter().all(|k| n.classes.contains(k))
            && c.attrs.iter().all(|(k, v)| n.attrs.iter().any(|(a, x)| a == k && v.as_ref().is_none_or(|v| v == x)))
            && c.pseudos.iter().all(|p| self.pseudo(i, p))
    }

    fn pseudo(&self, i: usize, p: &Pseudo) -> bool {
        let n = &self.nodes[i];
        match p {
            Pseudo::Hover => n.has(flag::HOVER),
            Pseudo::Active => n.has(flag::ACTIVE),
            Pseudo::Focus => n.has(flag::FOCUS),
            Pseudo::FocusVisible => n.has(flag::RING),
            Pseudo::FocusWithin => n.has(flag::FOCUS_IN),
            Pseudo::Disabled => n.has(flag::DISABLED),
            Pseudo::PlaceholderShown => n.has(flag::HINT),
            Pseudo::Root => n.parent == NONE,
            Pseudo::FirstChild => n.prev == NONE,
            Pseudo::LastChild => n.next == NONE,
            Pseudo::NthChild(k) => {
                let (mut at, mut count) = (n.prev, 1);
                while at != NONE {
                    at = self.nodes[at as usize].prev;
                    count += 1;
                }
                count == *k
            }
            Pseudo::Any(l) => l.iter().any(|s| self.matches(i, s)),
            Pseudo::Not(l) => !l.iter().any(|s| self.matches(i, s)),
            Pseudo::Has(l) => l.iter().any(|(comb, s)| match comb {
                Comb::Next => n.next != NONE && self.matches(n.next as usize, s),
                Comb::Later => {
                    let mut at = n.next;
                    while at != NONE {
                        if self.matches(at as usize, s) {
                            return true;
                        }
                        at = self.nodes[at as usize].next;
                    }
                    false
                }
                Comb::Child => n.kids.iter().any(|k| self.matches(*k as usize, s)),
                Comb::Descendant => match s.subject.pseudos.first() {
                    // Quick answers for what is asked most.
                    Some(Pseudo::FocusVisible) if s.around.is_empty() && s.subject.classes.is_empty() => {
                        n.has(flag::RING_IN)
                    }
                    _ => self.inside(i, s),
                },
            }),
        }
    }

    fn inside(&self, i: usize, s: &Selector) -> bool {
        self.nodes[i].kids.iter().any(|k| self.matches(*k as usize, s) || self.inside(*k as usize, s))
    }

    pub fn matches(&self, i: usize, s: &Selector) -> bool {
        self.compound(i, &s.subject) && self.around(i, &s.around)
    }

    fn around(&self, i: usize, rest: &[(Comb, Compound)]) -> bool {
        let Some(((comb, c), more)) = rest.split_first() else { return true };
        let step = |at: u32| at != NONE && self.compound(at as usize, c) && self.around(at as usize, more);
        let n = &self.nodes[i];
        match comb {
            Comb::Child => step(n.parent),
            Comb::Next => step(n.prev),
            Comb::Descendant => {
                let mut at = n.parent;
                while at != NONE {
                    if step(at) {
                        return true;
                    }
                    at = self.nodes[at as usize].parent;
                }
                false
            }
            Comb::Later => {
                let mut at = n.prev;
                while at != NONE {
                    if step(at) {
                        return true;
                    }
                    at = self.nodes[at as usize].prev;
                }
                false
            }
        }
    }

    fn holds(&self, i: usize, cond: &Cond, view: (f32, f32)) -> bool {
        let container = |name: &Option<Atom>| {
            let mut at = self.nodes[i].parent;
            while at != NONE {
                let n = &self.nodes[at as usize];
                if let Some(own) = &n.style.container
                    && (name.is_none() || own == name)
                {
                    // Before the first layout nothing is known about sizes, so nothing narrow applies.
                    return if n.inner == (0.0, 0.0) { (f32::INFINITY, f32::INFINITY) } else { n.inner };
                }
                at = n.parent;
            }
            (f32::INFINITY, f32::INFINITY)
        };
        match cond {
            Cond::MaxWidth(name, w) => container(name).0 <= *w,
            Cond::MinWidth(name, w) => container(name).0 >= *w && container(name).0.is_finite(),
            Cond::MaxHeight(name, h) => container(name).1 <= *h,
            Cond::WindowMaxHeight(h) => view.1 <= *h,
            Cond::WindowMaxWidth(w) => view.0 <= *w,
            Cond::ReducedMotion | Cond::Starting => false,
        }
    }

    /// Works out an element's [`Node::line`].
    fn line(&self, i: usize) -> u64 {
        const SEEN: u16 = flag::HOVER
            | flag::ACTIVE
            | flag::FOCUS
            | flag::RING
            | flag::FOCUS_IN
            | flag::RING_IN
            | flag::DISABLED
            | flag::HINT;
        let n = &self.nodes[i];
        let mut h = Quick::default();
        if n.parent != NONE {
            self.nodes[n.parent as usize].line.hash(&mut h);
        }
        (n.tag_atom, n.flags & SEEN, &n.classes).hash(&mut h);
        for (k, v) in n.attrs.iter().filter(|(k, _)| self.sheet.asks.iter().any(|a| a == k)) {
            (k, v).hash(&mut h);
        }
        h.finish()
    }

    fn gather(
        &mut self,
        i: usize,
        pseudo: Option<PseudoEl>,
        starting: bool,
        view: (f32, f32),
        out: &mut Vec<(u32, u32)>,
    ) {
        out.clear();
        let part = pseudo.map_or(0, |p| p as usize + 1);
        let key = (self.nodes[i].line, part);
        let known = self.lines.get(&key).cloned().unwrap_or_else(|| {
            let n = &self.nodes[i];
            let all = self.sheet.plain[part].of(&n.classes, n.tag_atom);
            let all = all.filter(|m| m.own & !n.own == 0 && m.above & !n.above == 0).map(|m| m.rule);
            let all: Rc<[u32]> = all.filter(|r| self.matches(i, &self.sheet.rules[*r as usize].sel)).collect();
            self.lines.insert(key, all.clone());
            all
        });
        for r in &*known {
            let rule = &self.sheet.rules[*r as usize];
            let ok = match rule.cond.as_deref() {
                None => true,
                Some(Cond::Starting) => starting,
                Some(c) => self.holds(i, c, view),
            };
            if ok {
                out.push((rule.sel.weight, rule.order));
            }
        }
        let n = &self.nodes[i];
        let list = &self.sheet.lists[part];
        for m in list.of(&n.classes, n.tag_atom) {
            if m.own & !n.own != 0 || m.above & !n.above != 0 {
                continue;
            }
            let rule = &self.sheet.rules[m.rule as usize];
            if !self.matches(i, &rule.sel) {
                continue;
            }
            let ok = match rule.cond.as_deref() {
                None => true,
                Some(Cond::Starting) => starting,
                Some(c) => self.holds(i, c, view),
            };
            if ok {
                out.push((rule.sel.weight, rule.order));
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    fn compute(
        &mut self,
        up: (u64, &Rc<Style>),
        rules: &[(u32, u32)],
        css: &[Rc<Vec<Decl>>],
        size: Option<(f32, f32)>,
        tag: &str,
    ) -> Look {
        let mut h = Quick::default();
        rules.hash(&mut h);
        tag.hash(&mut h);
        size.map(|(w, h)| (w.to_bits(), h.to_bits())).hash(&mut h);
        for c in css {
            c.first().map(|d| d.id).hash(&mut h);
        }
        let key = (up.0, h.finish());
        if let Some(s) = self.cache.get(&key) {
            return s.clone();
        }
        let sheet = self.sheet.clone();
        let decls = || {
            rules
                .iter()
                .flat_map(|(_, r)| sheet.rules[*r as usize].decls.iter())
                .chain(css.iter().flat_map(|c| c.iter()))
        };
        let mut s = up.1.inherit();
        s.display = match tag {
            "span" | "b" | "i" | "strong" | "em" | "s" | "code" | "mark" | "a" | "time" | "" => Display::Inline,
            "button" | "input" | "textarea" => Display::InlineBlock,
            _ => Display::Block,
        };
        if let Some((w, h)) = size {
            s.width = crate::style::Len::Px(w);
            s.height = crate::style::Len::Px(h);
        }
        s.italic |= matches!(tag, "i" | "em");
        s.strike = tag == "s";
        // A line through or under words also goes through whatever is among them.
        if s.display == Display::Inline {
            s.strike |= up.1.strike;
            s.underline |= up.1.underline;
        }
        let own: Vec<_> =
            decls().filter(|d| d.name.starts_with("--")).map(|d| (d.name.to_string(), d.value.clone())).collect();
        if !own.is_empty() {
            let raw = Vars::child(0, own.clone(), Some(up.1.vars.clone()));
            let done = own
                .into_iter()
                .map(|(n, v)| {
                    let v = if crate::css::has_var(&v) { Rc::new(resolve(&v, &raw)) } else { v };
                    (n, v)
                })
                .collect();
            self.next += 1;
            s.vars = Rc::new(Vars::child(self.next, done, Some(up.1.vars.clone())));
        }
        let first = |n: &str| n.starts_with("font") || n == "line-height" || n == "color";
        for (important, early) in [(false, true), (false, false), (true, true), (true, false)] {
            for d in decls() {
                if d.important == important && first(&d.name) == early && !d.name.starts_with("--") {
                    if d.var {
                        let v = resolve(&d.value, &s.vars);
                        s.apply(up.1, &d.name, &v);
                    } else {
                        s.apply(up.1, &d.name, &d.value);
                    }
                }
            }
        }
        self.next += 1;
        let shape = s.shape();
        let made = (self.next, Rc::new(s), shape);
        self.cache.insert(key, made.clone());
        made
    }

    /// Gives every element its style. If only the pointer went elsewhere or time went by since the last time, `changed` is
    /// what it went away from or came to, and only that and what moves is looked at. Notes whether something is moving,
    /// and whether anything needs another place.
    pub fn style(&mut self, now: f64, view: (f32, f32), changed: Option<&[usize]>) {
        // What was put in before or after something stays at the end of the list when it goes, until there is too much.
        let changed = changed.filter(|_| !self.sheet.far && self.nodes.len() < self.real * 3);
        (self.moving, self.turning) = (false, false);
        if changed.is_none() || self.starts <= now {
            self.starts = f64::INFINITY;
        }
        self.shifting = false;
        let was = std::mem::take(&mut self.turners);
        self.reshaped = changed.is_none();
        let mut redo = vec![Redo::Nothing; self.real];
        if let Some(changed) = changed {
            if changed.is_empty() && was.is_empty() {
                return;
            }
            for (i, ..) in &was {
                let owner = if *i < self.real { *i } else { self.nodes[*i].parent as usize };
                redo[owner] = Redo::Itself;
            }
            for i in changed.iter().filter(|i| **i < self.real) {
                redo[*i] = Redo::All;
            }
        } else {
            self.nodes.truncate(self.real);
            redo[0..self.real].fill(Redo::All);
        }
        let base: Rc<Style> = Rc::default();
        let gone = GONE.with(Rc::clone);
        let mut rules = Vec::new();
        for i in 0..self.real {
            let parent = self.nodes[i].parent;
            if parent != NONE && redo[parent as usize] == Redo::All {
                redo[i] = Redo::All;
            }
            if redo[i] == Redo::Nothing {
                continue;
            }
            let before = (self.nodes[i].uid, self.nodes[i].shape);
            // Nothing asks how something looks that is inside what doesn't show. When it does show, it starts afresh.
            if parent != NONE
                && let up = &self.nodes[parent as usize]
                && (up.has(flag::GONE) || up.style.display == Display::None)
            {
                let n = &mut self.nodes[i];
                n.flags |= flag::GONE;
                (n.uid, n.style, n.shape) = (0, gone.clone(), (0, false));
                n.flow.clear();
                if n.text.is_none()
                    && let Some(k) = self.keep.get_mut(&n.id)
                    && k.target.is_some()
                {
                    (k.target, k.shown, k.animation) = (None, None, None);
                    k.runs.clear();
                }
                self.reshaped |= before.1 != (0, false);
                continue;
            }
            self.nodes[i].flags &= !flag::GONE;
            let up = if parent == NONE {
                (0, base.clone())
            } else {
                (self.nodes[parent as usize].uid, self.nodes[parent as usize].style.clone())
            };
            if self.nodes[i].text.is_some() {
                let look = self.compute((up.0, &up.1), &[], &[], None, "");
                let n = &mut self.nodes[i];
                (n.uid, n.style, n.shape) = look;
                self.reshaped |= n.shape != before.1;
                continue;
            }
            self.nodes[i].line = self.line(i);
            let css = self.nodes[i].css.clone();
            let (size, tag, id) = (self.nodes[i].size, self.nodes[i].tag, self.nodes[i].id);
            self.gather(i, None, false, view, &mut rules);
            let (uid, target, shape) = self.compute((up.0, &up.1), &rules, &css, size, tag);
            let fresh = self.keep.get(&id).is_none_or(|k| k.target.is_none());
            let mut start = None;
            if fresh && !target.transitions.is_empty() {
                self.gather(i, None, true, view, &mut rules);
                let (_, s, _) = self.compute((up.0, &up.1), &rules, &css, size, tag);
                start = Some(s).filter(|s| !Rc::ptr_eq(s, &target));
            }
            let shown = self.moved(id, &target, start, now, (up.0, &up.1));
            if shown.is_some() {
                self.turners.push((i, up.0, up.1.clone()));
            }
            self.nodes[i].uid = match &shown {
                Some(s) if s.color != target.color || s.visible != target.visible => {
                    self.next += 1;
                    self.next
                }
                _ => uid,
            };
            self.nodes[i].shape = shown.as_ref().map_or(shape, |s| s.shape());
            self.nodes[i].style = shown.unwrap_or(target);
            // What is passed on may be something else now.
            if self.nodes[i].uid != before.0 {
                redo[i] = Redo::All;
            }
            self.reshaped |= self.nodes[i].shape != before.1;
            let old = std::mem::take(&mut self.nodes[i].flow);
            let mut flow = Vec::with_capacity(self.nodes[i].kids.len());
            for which in [PseudoEl::Before, PseudoEl::After] {
                if which == PseudoEl::After {
                    flow.extend_from_slice(&self.nodes[i].kids);
                }
                self.gather(i, Some(which), false, view, &mut rules);
                if rules.is_empty() {
                    continue;
                }
                let me = (self.nodes[i].uid, self.nodes[i].style.clone());
                let (uid, target, shape) = self.compute((me.0, &me.1), &rules, &[], None, "span");
                let Some(content) = target.content.clone() else { continue };
                let pid = id ^ if which == PseudoEl::Before { 0x5555_0000 } else { 0xAAAA_0000 };
                let pass = self.pass;
                self.keep.entry(pid).or_default().seen = pass;
                let shown = self.moved(pid, &target, None, now, (me.0, &me.1));
                let shape = shown.as_ref().map_or(shape, |s| s.shape());
                // One that is there already stays, unless it says something else now.
                let same = |k: &&u32| {
                    let n = &self.nodes[**k as usize];
                    let says = n.flow.first().and_then(|t| self.nodes[*t as usize].text.as_deref());
                    n.id == pid && says.unwrap_or_default() == &*content
                };
                let there = if changed.is_some() { old.iter().find(same).copied() } else { None };
                let at = there.unwrap_or(self.nodes.len() as u32);
                if shown.is_some() {
                    self.turners.push((at as usize, me.0, me.1.clone()));
                }
                if there.is_some() {
                    self.reshaped |= self.nodes[at as usize].shape != shape;
                    let n = &mut self.nodes[at as usize];
                    (n.uid, n.shape, n.style) = (uid, shape, shown.unwrap_or(target));
                    if let Some(t) = n.flow.first().copied() {
                        let (uid, style) = (n.uid, n.style.clone());
                        let look = self.compute((uid, &style), &[], &[], None, "");
                        let t = &mut self.nodes[t as usize];
                        (t.uid, t.style, t.shape) = look;
                    }
                    flow.push(at);
                    continue;
                }
                let mut n = Self::plain(pid, i as u32, None, 0);
                n.uid = uid;
                n.shape = shape;
                n.style = shown.unwrap_or(target);
                n.tag = "span";
                if !content.is_empty() {
                    let mut t = Self::plain(pid ^ 2, at, Some(content), 0);
                    (t.uid, t.style, t.shape) = self.compute((n.uid, &n.style.clone()), &[], &[], None, "");
                    n.flow.push(at + 1);
                    self.nodes.push(n);
                    self.nodes.push(t);
                } else {
                    self.nodes.push(n);
                }
                flow.push(at);
            }
            self.reshaped |= flow != old;
            self.nodes[i].flow = flow;
        }
    }

    /// Moves on what moves forever, if nothing else has to change for it. Otherwise, everything needs its style anew.
    pub fn turn(&mut self, now: f64) -> bool {
        if self.moving || self.shifting {
            return false;
        }
        let all = std::mem::take(&mut self.turners);
        for (i, uid, up) in &all {
            let id = self.nodes[*i].id;
            let Some(target) = self.keep.get(&id).and_then(|k| k.target.clone()) else { return false };
            let shown = self.moved(id, &target, None, now, (*uid, up));
            self.nodes[*i].style = shown.unwrap_or(target);
        }
        self.turners = all;
        !self.moving && !self.shifting
    }

    /// Carries out transitions and animations. Returns the style of the moment if it differs from the target.
    fn moved(
        &mut self,
        id: u64,
        target: &Rc<Style>,
        start: Option<Rc<Style>>,
        now: f64,
        up: (u64, &Rc<Style>),
    ) -> Option<Rc<Style>> {
        let keep = self.keep.entry(id).or_default();
        let old = keep.target.replace(target.clone()).or(start);
        if let Some(old) = old.filter(|o| !Rc::ptr_eq(o, target)) {
            let from = keep.shown.clone().unwrap_or_else(|| old.clone());
            let mut stay = Vec::new();
            for t in target.transitions.iter() {
                let props: &[Prop] = if t.prop == Prop::All { &MOVING } else { std::slice::from_ref(&t.prop) };
                for p in props {
                    if let Some(at) = keep.runs.iter().position(|r| r.prop == *p && r.to.same(target, *p)) {
                        stay.push(keep.runs.swap_remove(at));
                    } else if !from.same(target, *p) && t.time.ms + t.time.delay > 0.0 {
                        stay.push(Running {
                            prop: *p,
                            from: from.clone(),
                            to: target.clone(),
                            start: now,
                            time: t.time,
                        });
                    }
                }
            }
            keep.runs = stay;
        }
        let ms = |at: f64| ((now - at) * 1000.0) as f32;
        keep.runs.retain(|r| ms(r.start) < r.time.delay + r.time.ms);
        match (&target.animation, &keep.animation) {
            (None, _) => keep.animation = None,
            (Some(a), Some((b, _))) if a.name == b.name => {}
            (Some(a), _) => keep.animation = Some((a.clone(), now)),
        }
        if keep.runs.is_empty() && keep.animation.is_none() {
            keep.shown = None;
            return None;
        }
        let mut s = (**target).clone();
        for r in &keep.runs {
            let t = ((ms(r.start) - r.time.delay) / r.time.ms).clamp(0.0, 1.0);
            s.between(&r.from, &r.to, r.prop, r.time.ease.at(t));
            if ms(r.start) < r.time.delay {
                self.starts = self.starts.min(r.start + f64::from(r.time.delay) / 1000.0);
            } else {
                self.moving = true;
            }
        }
        if let Some((a, began)) = keep.animation.clone()
            && let Some(frames) = self.sheet.frames.get(&*a.name).cloned()
        {
            let gone = ms(began) - a.time.delay;
            let turn = (gone / a.time.ms.max(1.0)).max(0.0);
            let over = !a.forever && turn >= 1.0;
            let waiting = gone < 0.0;
            if waiting {
                self.starts = self.starts.min(began + f64::from(a.time.delay) / 1000.0);
            }
            if !over && !(waiting && !a.fill) {
                if waiting {
                    // Nothing changes until then.
                } else if a.forever {
                    self.turning = true;
                } else {
                    self.moving = true;
                }
                let mut t = if a.forever { turn.fract() } else { turn.min(1.0) };
                if a.alternate && turn as u32 % 2 == 1 {
                    t = 1.0 - t;
                }
                // The start and the end are the element's own style unless the frames say otherwise.
                let after = frames.iter().position(|f| f.at >= t).unwrap_or(frames.len());
                let point = |f: Option<&crate::css::Keyframe>| {
                    let mut p = (**target).clone();
                    for d in f.into_iter().flat_map(|f| f.decls.iter()) {
                        p.apply(up.1, &d.name, &resolve(&d.value, &target.vars));
                    }
                    p
                };
                let (a0, b0) = (after.checked_sub(1).and_then(|i| frames.get(i)), frames.get(after));
                let (t0, t1) = (a0.map_or(0.0, |f| f.at), b0.map_or(1.0, |f| f.at));
                let k = if t1 > t0 { (t - t0) / (t1 - t0) } else { 1.0 };
                let k = if a.time.ease == Ease::Linear { k } else { a.time.ease.at(k) };
                let (from, to) = (point(a0), point(b0));
                for p in MOVING {
                    if !from.same(&to, p) || !from.same(target, p) {
                        s.between(&from, &to, p, k);
                        // Whatever is turned or made larger still takes up the same room.
                        let own = |s: &Style| !s.transform.iter().any(|m| matches!(m, Move::Translate(..)));
                        self.shifting |= match p {
                            Prop::Background | Prop::Opacity | Prop::Shadow => false,
                            Prop::Transform => !own(&from) || !own(&to),
                            _ => true,
                        };
                    }
                }
            }
        }
        let s = Rc::new(s);
        let keep = self.keep.entry(id).or_default();
        keep.shown = Some(s.clone());
        Some(s)
    }
}
