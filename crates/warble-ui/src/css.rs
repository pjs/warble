// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Reads the small part of CSS that Warble's own style sheet uses: rules, selectors, custom properties,
//! container and media conditions and keyframes. It is not meant for style sheets from anywhere else.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::quick::Map;

/// A name turned into a number, so classes compare quickly.
pub type Atom = u32;

thread_local! {
    static ATOMS: RefCell<Map<String, Atom>> = RefCell::default();
    static CLASSES: RefCell<Map<String, Classes>> = RefCell::default();
}

/// A few names as one number each, and a bit for every one of them. Several names may share a bit.
pub type Classes = (Rc<[Atom]>, u64);

pub fn atom(name: &str) -> Atom {
    ATOMS.with_borrow_mut(|m| {
        if let Some(a) = m.get(name) {
            return *a;
        }
        let a = m.len() as Atom + 1;
        m.insert(name.to_owned(), a);
        a
    })
}

/// The bit that stands for a name where it only has to be told quickly that something isn't there.
pub fn bit(a: Atom) -> u64 {
    1 << (a.wrapping_mul(0x9E37_79B1) >> 26)
}

/// The classes in a list with spaces between them.
pub fn classes(list: &str) -> Classes {
    CLASSES.with_borrow_mut(|m| {
        if let Some(c) = m.get(list) {
            return c.clone();
        }
        if m.len() > 4000 {
            m.clear();
        }
        let all: Rc<[Atom]> = list.split_whitespace().map(atom).collect();
        let bits = all.iter().fold(0, |b, c| b | bit(*c));
        m.insert(list.to_owned(), (all.clone(), bits));
        (all, bits)
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    None,
    Px,
    Pct,
    Em,
    Fr,
    Ms,
    Deg,
    Vw,
    Vh,
    Cqw,
    Cqh,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Func(String, Vec<Tok>),
    Num(f32, Unit),
    Hash(String),
    Str(String),
    Comma,
    Delim(char),
}

impl Tok {
    pub fn ident(&self) -> Option<&str> {
        if let Tok::Ident(s) = self { Some(s) } else { None }
    }
}

/// Splits a value into its parts.
pub fn tokens(src: &str) -> Vec<Tok> {
    let b: Vec<char> = src.chars().collect();
    let mut i = 0;
    read_tokens(&b, &mut i)
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

fn read_tokens(b: &[char], i: &mut usize) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut spaced = true;
    while *i < b.len() {
        let c = b[*i];
        let next = b.get(*i + 1).copied().unwrap_or(' ');
        let was_spaced = std::mem::replace(&mut spaced, false);
        if c.is_whitespace() {
            *i += 1;
            spaced = true;
        } else if c == ')' {
            *i += 1;
            return out;
        } else if c == ',' {
            *i += 1;
            out.push(Tok::Comma);
            spaced = true;
        } else if c == '"' || c == '\'' {
            let start = *i + 1;
            *i = start;
            while *i < b.len() && b[*i] != c {
                *i += 1;
            }
            out.push(Tok::Str(b[start..*i].iter().collect()));
            *i += 1;
        } else if c == '#' {
            let start = *i + 1;
            *i = start;
            while *i < b.len() && is_name(b[*i]) {
                *i += 1;
            }
            out.push(Tok::Hash(b[start..*i].iter().collect()));
        } else if c.is_ascii_digit()
            || (c == '.' && next.is_ascii_digit())
            || ((c == '-' || c == '+')
                && (next.is_ascii_digit() || (next == '.' && b.get(*i + 2).is_some_and(char::is_ascii_digit)))
                && (was_spaced || !matches!(out.last(), Some(Tok::Num(..) | Tok::Func(..)))))
        {
            let start = *i;
            *i += 1;
            while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == '.') {
                *i += 1;
            }
            let num: f32 = b[start..*i].iter().collect::<String>().parse().unwrap_or(0.0);
            let unit_at = *i;
            while *i < b.len() && (b[*i].is_ascii_alphabetic() || b[*i] == '%') {
                *i += 1;
            }
            let unit: String = b[unit_at..*i].iter().collect();
            out.push(match unit.as_str() {
                "px" => Tok::Num(num, Unit::Px),
                "%" => Tok::Num(num, Unit::Pct),
                "em" => Tok::Num(num, Unit::Em),
                "fr" => Tok::Num(num, Unit::Fr),
                "ms" => Tok::Num(num, Unit::Ms),
                "s" => Tok::Num(num * 1000.0, Unit::Ms),
                "deg" => Tok::Num(num, Unit::Deg),
                "turn" => Tok::Num(num * 360.0, Unit::Deg),
                "vw" => Tok::Num(num, Unit::Vw),
                "vh" => Tok::Num(num, Unit::Vh),
                "cqw" => Tok::Num(num, Unit::Cqw),
                "cqh" => Tok::Num(num, Unit::Cqh),
                _ => Tok::Num(num, Unit::None),
            });
        } else if is_name(c) && (c != '-' || is_name(next)) {
            let start = *i;
            while *i < b.len() && is_name(b[*i]) {
                *i += 1;
            }
            let name: String = b[start..*i].iter().collect();
            if b.get(*i) == Some(&'(') {
                *i += 1;
                let args = read_tokens(b, i);
                out.push(Tok::Func(name, args));
            } else {
                out.push(Tok::Ident(name));
            }
        } else if c == '(' {
            *i += 1;
            let args = read_tokens(b, i);
            out.push(Tok::Func(String::new(), args));
        } else {
            *i += 1;
            out.push(Tok::Delim(c));
        }
    }
    out
}

/// Whether a value depends on a custom property.
pub fn has_var(toks: &[Tok]) -> bool {
    toks.iter().any(|t| matches!(t, Tok::Func(n, a) if n == "var" || has_var(a)))
}

/// The custom properties in force at some point of the tree.
#[derive(Debug, Default)]
pub struct Vars {
    pub id: u64,
    own: Vec<(String, Rc<Vec<Tok>>)>,
    up: Option<Rc<Vars>>,
}

impl Vars {
    pub fn child(id: u64, own: Vec<(String, Rc<Vec<Tok>>)>, up: Option<Rc<Self>>) -> Self {
        Self { id, own, up }
    }

    pub fn get(&self, name: &str) -> Option<&Rc<Vec<Tok>>> {
        self.own.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v).or_else(|| self.up.as_ref()?.get(name))
    }
}

/// Puts the custom properties' values where they are used.
pub fn resolve(toks: &[Tok], vars: &Vars) -> Vec<Tok> {
    let mut out = Vec::with_capacity(toks.len());
    resolve_into(toks, vars, &mut out, 0);
    out
}

fn resolve_into(toks: &[Tok], vars: &Vars, out: &mut Vec<Tok>, depth: u8) {
    if depth > 16 {
        return;
    }
    for t in toks {
        match t {
            Tok::Func(n, args) if n == "var" => {
                let Some(name) = args.first().and_then(Tok::ident) else { continue };
                if let Some(v) = vars.get(name) {
                    resolve_into(v, vars, out, depth + 1);
                } else if args.len() > 2 {
                    resolve_into(&args[2..], vars, out, depth + 1);
                }
            }
            Tok::Func(n, args) => {
                let mut inner = Vec::with_capacity(args.len());
                resolve_into(args, vars, &mut inner, depth + 1);
                out.push(Tok::Func(n.clone(), inner));
            }
            _ => out.push(t.clone()),
        }
    }
}

/// One `name: value` pair.
#[derive(Clone, Debug)]
pub struct Decl {
    pub id: u32,
    pub name: Arc<str>,
    pub value: Rc<Vec<Tok>>,
    pub important: bool,
    pub var: bool,
}

thread_local! {
    static NEXT_DECL: RefCell<u32> = const { RefCell::new(1) };
}

pub fn declarations(src: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    for part in split_top(src, ';') {
        let Some(colon) = part.find(':') else { continue };
        let name = part[..colon].trim();
        let mut value = part[colon + 1..].trim();
        let important = value.ends_with("!important");
        if important {
            value = value.trim_end_matches("!important").trim();
        }
        let value = tokens(value);
        let id = NEXT_DECL.with_borrow_mut(|n| {
            *n += 1;
            *n
        });
        out.push(Decl { id, name: name.into(), var: has_var(&value), value: Rc::new(value), important });
    }
    out
}

/// Splits on a character that isn't inside brackets or quotes.
fn split_top(src: &str, at: char) -> Vec<&str> {
    let (mut depth, mut quote, mut start, mut out) = (0i32, None, 0, Vec::new());
    for (i, c) in src.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth -= 1,
            (None, _) if c == at && depth == 0 => {
                out.push(&src[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&src[start..]);
    out.into_iter().filter(|s| !s.trim().is_empty()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Comb {
    Descendant,
    Child,
    Next,
    Later,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PseudoEl {
    Before,
    After,
}

#[derive(Clone, Debug)]
pub enum Pseudo {
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    Disabled,
    Root,
    FirstChild,
    LastChild,
    NthChild(usize),
    PlaceholderShown,
    Any(Vec<Selector>),
    Not(Vec<Selector>),
    Has(Vec<(Comb, Selector)>),
}

#[derive(Clone, Debug, Default)]
pub struct Compound {
    pub tag: Option<Atom>,
    pub classes: Vec<Atom>,
    pub attrs: Vec<(String, Option<String>)>,
    pub pseudos: Vec<Pseudo>,
}

impl Compound {
    fn points(&self) -> bool {
        self.pseudos.iter().any(|p| match p {
            Pseudo::Hover | Pseudo::Active => true,
            Pseudo::Any(l) | Pseudo::Not(l) => l.iter().any(Selector::points),
            Pseudo::Has(l) => l.iter().any(|(_, s)| s.points()),
            _ => false,
        })
    }

    fn reaches(&self) -> bool {
        self.pseudos.iter().any(|p| match p {
            Pseudo::Any(l) | Pseudo::Not(l) => l.iter().any(Selector::reaches),
            Pseudo::Has(l) => l.iter().any(|(_, s)| s.points()),
            _ => false,
        })
    }

    fn bits(&self) -> u64 {
        self.classes.iter().chain(&self.tag).fold(0, |b, a| b | bit(*a))
    }
}

/// A selector, stored with the element it picks first and what surrounds it after that.
#[derive(Clone, Debug)]
pub struct Selector {
    pub subject: Compound,
    pub around: Vec<(Comb, Compound)>,
    pub pseudo_el: Option<PseudoEl>,
    pub weight: u32,
}

/// What has to be true of the surroundings before a rule applies.
#[derive(Clone, Debug)]
pub enum Cond {
    MaxWidth(Option<Atom>, f32),
    MinWidth(Option<Atom>, f32),
    MaxHeight(Option<Atom>, f32),
    WindowMaxHeight(f32),
    WindowMaxWidth(f32),
    ReducedMotion,
    Starting,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub sel: Selector,
    pub order: u32,
    pub cond: Option<Rc<Cond>>,
    pub decls: Rc<Vec<Decl>>,
}

#[derive(Clone, Debug)]
pub struct Keyframe {
    pub at: f32,
    pub decls: Rc<Vec<Decl>>,
}

/// A rule that may be the right one, if the bits of an element and of what it is in are all there. See [`bit`].
#[derive(Clone, Copy, Debug)]
pub struct Maybe {
    pub own: u64,
    pub above: u64,
    pub rule: u32,
}

/// Rules sorted by the class or the tag they need.
#[derive(Default)]
pub struct Lists {
    by_class: Map<Atom, Vec<Maybe>>,
    by_tag: Map<Atom, Vec<Maybe>>,
    rest: Vec<Maybe>,
}

impl Lists {
    fn add(&mut self, i: u32, sel: &Selector) {
        let around = sel.around.iter().filter(|(c, _)| matches!(c, Comb::Descendant | Comb::Child));
        let above = around.fold(0, |b, (_, c)| b | c.bits());
        let list = if let Some(c) = sel.subject.classes.last() {
            self.by_class.entry(*c).or_default()
        } else if let Some(t) = sel.subject.tag {
            self.by_tag.entry(t).or_default()
        } else {
            &mut self.rest
        };
        list.push(Maybe { own: sel.subject.bits(), above, rule: i });
    }

    /// The rules that an element with these classes and this tag may have.
    pub fn of(&self, classes: &[Atom], tag: Atom) -> impl Iterator<Item = &Maybe> {
        let by_class = classes.iter().filter_map(|c| self.by_class.get(c)).flatten();
        by_class.chain(self.by_tag.get(&tag).into_iter().flatten()).chain(&self.rest)
    }
}

/// A parsed style sheet.
#[derive(Default)]
pub struct Sheet {
    pub rules: Vec<Rule>,
    /// Those for elements, and those for what comes before and after what is in them.
    /// Here are the rules that look at what is beside an element or in it, and in `plain` all others.
    pub lists: [Lists; 3],
    pub plain: [Lists; 3],
    /// The attributes that any rule asks about.
    pub asks: Vec<String>,
    pub frames: HashMap<String, Rc<Vec<Keyframe>>>,
    /// What the pointer is on also decides how something looks that isn't inside it.
    pub far: bool,
}

impl Selector {
    /// Whether it only looks at the element and at what that is in.
    fn is_plain(&self) -> bool {
        self.around.iter().all(|(c, _)| matches!(c, Comb::Descendant | Comb::Child))
            && self.parts().all(|c| {
                c.pseudos.iter().all(|p| match p {
                    Pseudo::FirstChild | Pseudo::LastChild | Pseudo::NthChild(_) | Pseudo::Has(_) => false,
                    Pseudo::Any(l) | Pseudo::Not(l) => l.iter().all(Self::is_plain),
                    _ => true,
                })
            })
    }

    fn parts(&self) -> impl Iterator<Item = &Compound> {
        std::iter::once(&self.subject).chain(self.around.iter().map(|(_, c)| c))
    }

    /// Notes the attributes it asks about.
    fn asks(&self, out: &mut Vec<String>) {
        for c in self.parts() {
            out.extend(c.attrs.iter().map(|(k, _)| k.clone()));
            for p in &c.pseudos {
                match p {
                    Pseudo::Any(l) | Pseudo::Not(l) => l.iter().for_each(|s| s.asks(out)),
                    Pseudo::Has(l) => l.iter().for_each(|(_, s)| s.asks(out)),
                    _ => {}
                }
            }
        }
    }

    /// Whether it asks about the pointer anywhere.
    fn points(&self) -> bool {
        self.subject.points() || self.around.iter().any(|(_, c)| c.points())
    }

    /// Whether what the pointer is on decides about something beside it or around it.
    fn reaches(&self) -> bool {
        let beside = self.around.iter().position(|(c, _)| matches!(c, Comb::Next | Comb::Later));
        beside.is_some_and(|i| self.around[i..].iter().any(|(_, c)| c.points()))
            || self.subject.reaches()
            || self.around.iter().any(|(_, c)| c.reaches())
    }
}

impl Sheet {
    pub fn parse(src: &str) -> Self {
        let mut clean = String::with_capacity(src.len());
        let mut rest = src;
        while let Some(at) = rest.find("/*") {
            clean.push_str(&rest[..at]);
            rest = rest[at..].find("*/").map_or("", |end| &rest[at + end + 2..]);
        }
        clean.push_str(rest);
        let mut sheet = Self::default();
        sheet.block(&clean, None);
        for (i, r) in sheet.rules.iter().enumerate() {
            sheet.far |= r.sel.reaches();
            let lists = if r.sel.is_plain() { &mut sheet.plain } else { &mut sheet.lists };
            lists[r.sel.pseudo_el.map_or(0, |p| p as usize + 1)].add(i as u32, &r.sel);
            r.sel.asks(&mut sheet.asks);
        }
        sheet.asks.sort();
        sheet.asks.dedup();
        sheet
    }

    fn block(&mut self, src: &str, cond: Option<Rc<Cond>>) {
        let mut rest = src;
        while let Some(open) = rest.find('{') {
            let head = rest[..open].trim().trim_start_matches(';').trim();
            let Some(len) = matching(&rest[open..]) else { return };
            let body = &rest[open + 1..open + len];
            rest = &rest[open + len + 1..];
            if let Some(name) = head.strip_prefix("@keyframes") {
                self.frames.insert(name.trim().to_owned(), Rc::new(keyframes(body)));
            } else if head.starts_with('@') {
                match condition(head) {
                    Some(c) => self.block(body, Some(Rc::new(c))),
                    None => log::warn!("unknown style condition: {head}"),
                }
            } else {
                let decls = Rc::new(declarations(body));
                for s in split_top(head, ',') {
                    if let Some(sel) = selector(s.trim()) {
                        let order = self.rules.len() as u32;
                        self.rules.push(Rule { sel, order, cond: cond.clone(), decls: decls.clone() });
                    }
                }
            }
        }
    }
}

/// The offset of the bracket that closes the one `src` starts with.
fn matching(src: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in src.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn condition(head: &str) -> Option<Cond> {
    let px = |key: &str| -> Option<f32> {
        let at = head.find(key)? + key.len();
        let v = head[at..].trim_start_matches([':', ' ']);
        v[..v.find("px")?].trim().parse().ok()
    };
    if head.starts_with("@starting-style") {
        return Some(Cond::Starting);
    }
    if let Some(r) = head.strip_prefix("@container") {
        let name = r.trim().split('(').next().map(str::trim).filter(|s| !s.is_empty()).map(atom);
        return px("max-width")
            .map(|v| Cond::MaxWidth(name, v))
            .or_else(|| px("min-width").map(|v| Cond::MinWidth(name, v)))
            .or_else(|| px("max-height").map(|v| Cond::MaxHeight(name, v)));
    }
    if head.contains("prefers-reduced-motion") {
        return Some(Cond::ReducedMotion);
    }
    px("max-height").map(Cond::WindowMaxHeight).or_else(|| px("max-width").map(Cond::WindowMaxWidth))
}

fn keyframes(body: &str) -> Vec<Keyframe> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find('{') {
        let Some(len) = matching(&rest[open..]) else { break };
        let decls = Rc::new(declarations(&rest[open + 1..open + len]));
        for at in rest[..open].split(',') {
            let at = match at.trim() {
                "from" => 0.0,
                "to" => 1.0,
                p => p.trim_end_matches('%').parse::<f32>().unwrap_or(0.0) / 100.0,
            };
            out.push(Keyframe { at, decls: decls.clone() });
        }
        rest = &rest[open + len + 1..];
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

struct Reader<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(src: &'a str) -> Self {
        Self { s: src.as_bytes(), src, i: 0 }
    }

    fn peek(&self) -> u8 {
        self.s.get(self.i).copied().unwrap_or(0)
    }

    fn name(&mut self) -> &'a str {
        let start = self.i;
        while matches!(self.peek(), b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_') {
            self.i += 1;
        }
        &self.src[start..self.i]
    }

    fn space(&mut self) -> bool {
        let start = self.i;
        while self.peek().is_ascii_whitespace() {
            self.i += 1;
        }
        self.i > start
    }

    /// The text inside the bracket that opens here.
    fn inside(&mut self) -> &'a str {
        let start = self.i + 1;
        let mut depth = 0;
        while self.i < self.s.len() {
            match self.peek() {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.i += 1;
                        return &self.src[start..self.i - 1];
                    }
                }
                _ => {}
            }
            self.i += 1;
        }
        &self.src[start.min(self.s.len())..]
    }

    fn comb(&mut self) -> Option<Comb> {
        let spaced = self.space();
        let c = match self.peek() {
            b'>' => Comb::Child,
            b'+' => Comb::Next,
            b'~' => Comb::Later,
            0 => return None,
            _ if spaced => return Some(Comb::Descendant),
            _ => return None,
        };
        self.i += 1;
        self.space();
        Some(c)
    }
}

fn list(src: &str) -> Vec<Selector> {
    split_top(src, ',').into_iter().filter_map(|s| selector(s.trim())).collect()
}

pub fn selector(src: &str) -> Option<Selector> {
    let mut r = Reader::new(src);
    let mut parts: Vec<(Comb, Compound)> = Vec::new();
    let mut comb = Comb::Descendant;
    let mut pseudo_el = None;
    let mut weight = 0;
    loop {
        let mut c = Compound::default();
        loop {
            match r.peek() {
                b'*' => r.i += 1,
                b'.' => {
                    r.i += 1;
                    c.classes.push(atom(r.name()));
                    weight += 1 << 10;
                }
                b'[' => {
                    let end = src[r.i..].find(']')? + r.i;
                    let body = &src[r.i + 1..end];
                    r.i = end + 1;
                    let mut kv = body.splitn(2, '=');
                    let key = kv.next()?.trim().to_owned();
                    c.attrs.push((key, kv.next().map(|v| v.trim().trim_matches('"').to_owned())));
                    weight += 1 << 10;
                }
                b':' => {
                    r.i += 1;
                    let double = r.peek() == b':';
                    if double {
                        r.i += 1;
                    }
                    let name = r.name();
                    match name {
                        "before" => pseudo_el = Some(PseudoEl::Before),
                        "after" => pseudo_el = Some(PseudoEl::After),
                        _ if double => return None,
                        "is" | "where" => {
                            let l = list(r.inside());
                            if name == "is" {
                                weight += l.iter().map(|s| s.weight).max().unwrap_or(0);
                            }
                            c.pseudos.push(Pseudo::Any(l));
                        }
                        "not" => {
                            let l = list(r.inside());
                            weight += l.iter().map(|s| s.weight).max().unwrap_or(0);
                            c.pseudos.push(Pseudo::Not(l));
                        }
                        "has" => {
                            let mut l = Vec::new();
                            for s in split_top(r.inside(), ',') {
                                let s = s.trim();
                                let (comb, s) = match s.as_bytes().first()? {
                                    b'>' => (Comb::Child, &s[1..]),
                                    b'+' => (Comb::Next, &s[1..]),
                                    b'~' => (Comb::Later, &s[1..]),
                                    _ => (Comb::Descendant, s),
                                };
                                l.push((comb, selector(s.trim())?));
                            }
                            weight += l.iter().map(|(_, s)| s.weight).max().unwrap_or(0);
                            c.pseudos.push(Pseudo::Has(l));
                        }
                        _ => {
                            weight += 1 << 10;
                            c.pseudos.push(match name {
                                "hover" => Pseudo::Hover,
                                "active" => Pseudo::Active,
                                "focus" => Pseudo::Focus,
                                "focus-visible" => Pseudo::FocusVisible,
                                "focus-within" => Pseudo::FocusWithin,
                                "disabled" => Pseudo::Disabled,
                                "root" => Pseudo::Root,
                                "first-child" => Pseudo::FirstChild,
                                "last-child" => Pseudo::LastChild,
                                "nth-child" => Pseudo::NthChild(r.inside().trim().parse().ok()?),
                                "placeholder-shown" => Pseudo::PlaceholderShown,
                                _ => {
                                    log::warn!("unknown selector :{name}");
                                    return None;
                                }
                            });
                        }
                    }
                }
                c0 if c0.is_ascii_alphabetic() => {
                    c.tag = Some(atom(r.name()));
                    weight += 1;
                }
                _ => break,
            }
        }
        parts.push((comb, c));
        match r.comb() {
            Some(c) => comb = c,
            None => break,
        }
    }
    let mut around = Vec::new();
    let (mut link, subject) = parts.pop()?;
    while let Some((c, p)) = parts.pop() {
        around.push((link, p));
        link = c;
    }
    Some(Selector { subject, around, pseudo_el, weight })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_values() {
        let t = tokens("calc(100% - 4px) -3px .5s");
        assert_eq!(t.len(), 3);
        assert!(matches!(&t[0], Tok::Func(n, a) if n == "calc" && a.len() == 3 && a[1] == Tok::Delim('-')));
        assert_eq!(t[1], Tok::Num(-3.0, Unit::Px));
        assert_eq!(t[2], Tok::Num(500.0, Unit::Ms));
    }

    #[test]
    fn reads_selectors() {
        let s = selector(".rw:has(:focus-visible)>.nr .rt").unwrap();
        assert_eq!(s.around.len(), 2);
        assert_eq!(s.around[0].0, Comb::Descendant);
        assert_eq!(s.around[1].0, Comb::Child);
        assert_eq!(s.weight >> 10, 4);
        assert!(selector("*::before").unwrap().pseudo_el.is_some());
    }

    #[test]
    fn reads_sheets() {
        let s = Sheet::parse(
            "/* a */.a,.b{color:red;}@container head (max-width:640px){.c{display:none}}@keyframes x{from{opacity:0}50%{opacity:1}}",
        );
        assert_eq!(s.rules.len(), 3);
        assert!(matches!(s.rules[2].cond.as_deref(), Some(Cond::MaxWidth(Some(_), w)) if *w == 640.0));
        assert_eq!(s.frames["x"].len(), 2);
    }

    #[test]
    fn fills_in_custom_properties() {
        let v = Vars::child(1, vec![("--a".into(), Rc::new(tokens("4px")))], None);
        assert_eq!(resolve(&tokens("calc(1px + var(--a)) var(--b,2px)"), &v), tokens("calc(1px + 4px) 2px"));
    }
}
