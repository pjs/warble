// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Buttons, switches and the other small things every screen is made of.

use std::rc::Rc;

use warble_ui::{Anchor, El, IntoKid, Kid, On};

use super::art::{face, ic, ic_w, room_face};
use super::people;
use super::tags::{Element, button, div, h2, span};
use crate::app::{App, Item, Line, Menu, Open, Os, Popup};
use crate::model::Button;
use crate::t;

/// An icon-only button. The label doubles as the tooltip and the name a screen reader says.
pub fn ib(icon: &'static str, label: impl Into<String>) -> El<App> {
    ib_s(icon, 16.0, label)
}

pub fn ib_s(icon: &'static str, size: f32, label: impl Into<String>) -> El<App> {
    let l = label.into();
    button("ib").label(l.clone()).tip(l).kid(ic(icon, size))
}

/// The shortcut that is shown next to a label.
pub fn with_key(a: &App, e: El<App>, key: &str) -> El<App> {
    if key.is_empty() { e } else { e.attr("data-key", a.keys(key)) }
}

pub fn pressed(e: El<App>, on: bool) -> El<App> {
    e.cls_if(on, "on").attr("aria-pressed", on.to_string())
}

/// A button with words on it. `class` holds its size and its strength: `s`, `xs`, `p`, `g`.
pub fn btn(class: &str, label: impl Into<String>) -> El<App> {
    button(format!("btn {class}")).kid(label.into())
}

pub fn btn_i(class: &str, icon: &'static str, label: impl Into<String>) -> El<App> {
    let size = if class.split(' ').any(|c| c == "xs") { 14.0 } else { 16.0 };
    button(format!("btn {class}")).kid(ic(icon, size)).kid(label.into())
}

pub fn kbd(a: &App, key: &str) -> El<App> {
    span("kbd").kid(a.keys(key))
}

/// A switch.
pub fn sw(on: bool, label: impl Into<String>, set: impl Fn(&mut App, bool) + 'static) -> El<App> {
    button("sw")
        .cls_if(on, "on")
        .role("switch")
        .label(label)
        .attr("aria-checked", on.to_string())
        .click(move |a, _| set(a, !on))
}

/// A box to tick, with words beside it.
pub fn ck(on: bool, words: impl IntoKid<App>, set: impl Fn(&mut App, bool) + 'static) -> El<App> {
    button("row")
        .role("checkbox")
        .attr("aria-checked", on.to_string())
        .css("gap:10px;align-items:flex-start;width:100%")
        .click(move |a, _| set(a, !on))
        .kid(span("ck").cls_if(on, "on").kid(ic_w("check", 14.0, 2.6)))
        .kid(span("f1").kid(words))
}

/// A few choices side by side.
pub fn seg<V: PartialEq + Clone + 'static>(
    now: &V,
    choices: Vec<(V, String, Option<&'static str>)>,
    label: impl Into<String>,
    set: impl Fn(&mut App, V) + 'static,
) -> El<App> {
    let set = Rc::new(set);
    div("seg").role("radiogroup").label(label).kids(choices.into_iter().map(|(v, l, icon)| {
        let on = v == *now;
        let set = set.clone();
        button(if on { "on" } else { "" })
            .role("radio")
            .attr("aria-checked", on.to_string())
            .click(move |a, _| set(a, v.clone()))
            .kid(icon.map(|i| ic(i, 14.0)))
            .kid(l)
    }))
}

pub fn slide(
    value: f32,
    (min, max): (f32, f32),
    label: impl Into<String>,
    set: impl Fn(&mut App, f32) + 'static,
) -> El<App> {
    let p = (value - min) / (max - min) * 100.0;
    warble_ui::el::slider("sl", min, max, 1.0, value)
        .label(label)
        .css(format!("--p:{p}%"))
        .on(On::Input, move |a, c| set(a, c.value))
}

/// A button that opens a list to pick from. `-` stands for a line between the choices.
pub fn pick(now: &str, choices: &[String], label: &str, set: impl Fn(&mut App, &str) + 'static) -> El<App> {
    pick_named(now, named(choices), now, label, set)
}

/// The same where something else stands to its right, so that the list lines up with its left edge.
pub fn pick_left(now: &str, choices: &[String], label: &str, set: impl Fn(&mut App, &str) + 'static) -> El<App> {
    pick_at(now, named(choices), now, label, false, set)
}

fn named(choices: &[String]) -> Vec<(String, String)> {
    choices.iter().map(|c| (c.clone(), c.clone())).collect()
}

/// A field to pick from a list, where every choice has a name. `hint` shows while nothing is picked.
pub fn pick_named(
    now: &str,
    choices: Vec<(String, String)>,
    hint: &str,
    label: &str,
    set: impl Fn(&mut App, &str) + 'static,
) -> El<App> {
    pick_at(now, choices, hint, label, true, set)
}

/// The same, lined up with the right or the left edge.
pub fn pick_at(
    now: &str,
    choices: Vec<(String, String)>,
    hint: &str,
    label: &str,
    right: bool,
    set: impl Fn(&mut App, &str) + 'static,
) -> El<App> {
    let shown = choices.iter().find(|c| c.0 == now).map_or_else(|| hint.to_owned(), |c| c.1.clone());
    pick_shown(now, choices, shown, label, right, set)
}

/// A microphone or speakers to pick, or whatever the system uses. The field says which one that is right now.
pub fn pick_device(a: &App, mic: bool) -> El<App> {
    let (now, all, label) =
        if mic { (&a.prefs.mic, &a.mics, t!("Microphone")) } else { (&a.prefs.speakers, &a.speakers, t!("Speakers")) };
    let choices =
        std::iter::once((String::new(), t!("System default"))).chain(all.iter().map(|d| (d.clone(), d.clone())));
    pick_shown(now, choices.collect(), a.device_name(mic), &label, true, move |a, v| {
        a.set(|p| v.clone_into(if mic { &mut p.mic } else { &mut p.speakers }));
    })
}

fn pick_shown(
    now: &str,
    choices: Vec<(String, String)>,
    shown: String,
    label: &str,
    right: bool,
    set: impl Fn(&mut App, &str) + 'static,
) -> El<App> {
    let (now, set) = (now.to_owned(), Rc::new(set));
    button("pick")
        .label(format!("{label}, {shown}"))
        .attr("aria-haspopup", "menu")
        .kid(span("el").kid(shown))
        .kid(ic("chevron-down", 14.0))
        .click(move |a, c| {
            let items = choices
                .iter()
                .map(|(x, name)| {
                    if x == "-" {
                        return Item::sep();
                    }
                    let (set, v) = (set.clone(), x.clone());
                    Item::new(name.clone()).check(*x == now).on(move |a, _| set(a, &v))
                })
                .collect();
            a.items(c, items, Open { right, ..Open::default() });
        })
}

/// A shortcut, one cap for each key.
pub fn caps(a: &App, combo: &str) -> El<App> {
    span("row").css("gap:4px").kids(combo.split('+').map(|k| {
        // Drawn like every other arrow in Warble, because each font has its own.
        if k.contains(['↓', '↑']) {
            let each = k.split(' ').map(|x| ic(if x == "↓" { "arrow-down" } else { "arrow-up" }, 13.0));
            return span("key").label(k.to_owned()).kid(span("row").css("gap:3px;height:22px").kids(each));
        }
        let k = match (a.os, k) {
            (Os::Mac, "Ctrl") => "⌘",
            (Os::Mac, "Shift") => "⇧",
            (Os::Mac, "Alt") => "⌥",
            // The sign for it is much smaller than the others in the Mac's font.
            (Os::Mac, "Enter") => return span("key").label("↩").kid(ic("corner-down-left", 13.0)),
            (_, k) => k,
        };
        span("key").kid(k.to_owned())
    }))
}

/// Text only a screen reader gets.
pub fn hidden(text: impl Into<String>) -> El<App> {
    span("").css("position:absolute;width:1px;height:1px;overflow:hidden").kid(text.into())
}

/// A window over the app. It opens in the middle and then keeps its top edge: growing, shrinking or changing to the next
/// step never moves its title.
pub struct Dialog {
    pub title: String,
    pub sub: Option<String>,
    pub width: f32,
    pub icon: Option<El<App>>,
    pub body: Vec<Kid<App>>,
    pub foot: Vec<Kid<App>>,
    /// What closing it does.
    pub close: crate::app::Act,
    /// Whether a click beside it leaves it open.
    pub stays: bool,
}

impl Dialog {
    pub fn new(title: impl Into<String>, close: crate::app::Act) -> Self {
        Self {
            title: title.into(),
            sub: None,
            width: 460.0,
            icon: None,
            body: Vec::new(),
            foot: Vec::new(),
            close,
            stays: false,
        }
    }

    pub fn sub(mut self, text: impl Into<String>) -> Self {
        self.sub = Some(text.into());
        self
    }

    pub fn stays(mut self) -> Self {
        self.stays = true;
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }

    pub fn icon(mut self, e: El<App>) -> Self {
        self.icon = Some(e);
        self
    }

    pub fn kid(mut self, k: impl IntoKid<App>) -> Self {
        self.body.push(k.into_kid());
        self
    }

    pub fn foot(mut self, k: impl IntoKid<App>) -> Self {
        self.foot.push(k.into_kid());
        self
    }

    pub fn show(self) -> El<App> {
        let (shut, shut2, stays) = (self.close.clone(), self.close, self.stays);
        let head = div("hd")
            .kid(self.icon)
            .kid(
                div("f1")
                    .kid(h2("").kid(self.title.clone()))
                    .kid(self.sub.map(|s| super::tags::p("t2").css("margin-top:3px;text-wrap:pretty").kid(s))),
            )
            .kid(ib("x", t!("Close")).css("margin:-2px -8px 0 0").click(move |a, c| shut(a, c)));
        // The second click of a double click isn't meant for the button that another question puts in the same place.
        let last = if self.foot.is_empty() {
            div("").css("height:20px")
        } else {
            div("ft").key(self.title.clone()).kids(self.foot)
        };
        let window = div("dlg")
            .role("dialog")
            .label(self.title)
            .attr("tabindex", "-1")
            .attr("id", "dialog")
            .css(format!("max-width:{}px;outline:none", self.width))
            .anchor(Anchor::Window)
            .kid(head)
            .kid(div("bd sc").kids(self.body))
            .kid(last);
        div("scrim")
            .key("dialog")
            .on(On::Down, move |a, c| {
                // Only a click beside the window closes it.
                let w = c.pointer;
                if c.rect.has(w) && !stays {
                    shut2(a, c)
                }
            })
            .kid(window.on(On::Down, |_, _| {}))
    }
}

/// The menu that is open, and what lies under it: a click anywhere else closes it.
pub fn menu(a: &App, m: &Menu) -> El<App> {
    let room = match m.at {
        Anchor::Above { of, .. } => of.y,
        _ if &*m.win == "main" => a.size.1,
        _ => m.room,
    } - 14.0;
    let role = if matches!(m.what, Popup::Items(_)) { "menu" } else { "dialog" };
    let mut e = div("menu")
        .key(format!("menu{}", m.serial))
        .role(role)
        .attr("id", "menu")
        .attr("tabindex", "-1")
        .anchor(m.at)
        .css(format!("--room:{room}px;outline:none"))
        .on(On::Key, menu_keys);
    if !m.label.is_empty() {
        e = e.label(m.label.clone());
    }
    if let Some(w) = m.width {
        e = e.css(format!("width:{w}px"));
    }
    match &m.what {
        Popup::Items(items) => e.kids(self::items(a, items, &m.sub, 0)),
        Popup::Person { who, room } => e.kid(people::person(a, who, room.as_ref())),
        Popup::Members { room, find } => e.kid(people::members(a, room, find)),
        Popup::Connections => e.kid(people::connections(a)),
        Popup::Update => e.kid(super::shell::update_card(a)),
        Popup::Emoji { find, to } => e.kid(super::chat::emojis(a, find, to)),
    }
}

/// Arrow keys walk through a menu.
fn menu_keys(a: &mut App, c: &mut warble_ui::Cx) {
    use warble_ui::Key;
    let by = match c.key() {
        Some(Key::Down) => 1,
        Some(Key::Up) => -1,
        Some(Key::Escape) => {
            a.menu = None;
            c.take();
            return;
        }
        _ => return,
    };
    c.ask(warble_ui::Ask::Step(by));
    c.take();
}

/// The lines of a menu. `depth` tells a submenu from the menu it belongs to.
fn items(a: &App, list: &[Item], open: &[(usize, warble_ui::Rect)], depth: usize) -> Vec<El<App>> {
    let mut out = Vec::new();
    // In a list to pick from, the keyboard starts at what is picked.
    let pick = depth == 0 && list.iter().all(|x| x.check.is_some() || matches!(x.line, Line::Separator));
    for (i, x) in list.iter().enumerate() {
        let e = match x.line {
            Line::Separator => div("msep"),
            Line::Head => div("mh").kids(x.label.split('\n').enumerate().flat_map(|(n, l)| {
                let gap = (n > 0).then(|| Element::new("br", "").into_kid());
                gap.into_iter().chain([l.into_kid()])
            })),
            Line::Note => people::note_edit(a),
            Line::Choice => {
                let there = open.get(depth).filter(|(at, _)| *at == i).map(|(_, r)| *r);
                let more = !x.sub.is_empty();
                let icon = match (&x.icon, &x.face) {
                    (Some(n), _) => Some(ic(n, 16.0)),
                    (None, Some(f)) if a.room(f).is_some() => Some(room_face(a, f, 18.0)),
                    (None, Some(f)) => Some(face(a, f, 18.0)),
                    _ => None,
                };
                let role = if x.check.is_some() { "menuitemradio" } else { "menuitem" };
                let (on, stay) = (x.on.clone(), x.stay);
                let b = button("mi")
                    .cls_if(x.danger, "dg")
                    .cls_if(there.is_some(), "hov")
                    .role(role)
                    .kid(icon)
                    .kid(span("f1 el").kid(x.label.clone()))
                    .kid((!x.value.is_empty()).then(|| span("t3 sm").kid(x.value.clone())))
                    .kid((!x.key.is_empty()).then(|| kbd(a, x.key)))
                    .kid((x.check == Some(true)).then(|| ic("check", 16.0)))
                    .kid(more.then(|| ic("chevron-right", 14.0)))
                    .click(move |a, c| {
                        if more {
                            unfold(a, depth, Some((i, c.around)));
                            return;
                        }
                        if !stay {
                            a.menu = None;
                        }
                        if let Some(f) = &on {
                            f(a, c);
                        }
                    });
                let b = if let Some(c) = x.check { b.attr("aria-checked", c.to_string()) } else { b };
                let b = if pick && x.check == Some(true) { b.attr("data-first", "") } else { b };
                let b = if depth > 0 && i == 0 { b.attr("data-first", "") } else { b };
                let b = if more {
                    b.attr("aria-expanded", there.is_some().to_string()).on(On::Key, move |a, c| {
                        if c.key() == Some(&warble_ui::Key::Right) {
                            unfold(a, depth, Some((i, c.around)));
                            c.take();
                        }
                    })
                } else {
                    b
                };
                let sub = there.filter(|_| more).map(|r| {
                    // It opens beside its row, moved just enough to stay inside the window.
                    let of = warble_ui::Rect::new(r.x, r.y - 5.0, r.w, r.h);
                    div("menu")
                        .role("menu")
                        .label(x.label.clone())
                        .attr("tabindex", "-1")
                        .css("outline:none")
                        .anchor(Anchor::Beside { of, gap: 3.0, middle: false })
                        .kids(items(a, &x.sub, open, depth + 1))
                        .on(On::Key, move |a, c| {
                            if c.key() == Some(&warble_ui::Key::Left) {
                                unfold(a, depth, None);
                                c.take();
                            }
                        })
                });
                // In a narrow window it lies over the rows below.
                let over = sub.is_some();
                div("").css("position:relative").css_if(over, "z-index:1").kid(b).kid(sub).on(On::Enter, move |a, c| {
                    unfold(a, depth, more.then_some((i, c.rect)));
                })
            }
        };
        out.push(e.key(format!("{depth}.{i}")));
    }
    out
}

fn unfold(a: &mut App, depth: usize, which: Option<(usize, warble_ui::Rect)>) {
    let Some(m) = &mut a.menu else { return };
    m.sub.truncate(depth);
    m.sub.extend(which);
}

/// The buttons of the window, drawn the way each system draws them: right on Windows and Linux. A Mac draws its own.
pub fn window_buttons(a: &App, big: bool) -> Option<El<App>> {
    match a.os {
        Os::Mac => None,
        Os::Linux => linux_buttons(&a.buttons.1, big),
        Os::Windows => {
            let three = [Button::Minimize, Button::Maximize, Button::Close];
            Some(div("wctl").kids(three.map(|b| window_button(b, big, [(16.0, 1.4), (14.0, 1.7), (16.0, 1.5)]))))
        }
    }
}

/// The ones that some Linux desktops have on the left.
pub fn left_buttons(a: &App, big: bool) -> Option<El<App>> {
    if a.os == Os::Linux { linux_buttons(&a.buttons.0, big).map(|e| e.cls("left")) } else { None }
}

fn linux_buttons(b: &[Button], big: bool) -> Option<El<App>> {
    let one = |b: &Button| window_button(*b, big, [(14.0, 2.0), (12.0, 2.4), (14.0, 2.0)]);
    (!b.is_empty()).then(|| div("lctl").kids(b.iter().map(one)))
}

fn window_button(b: Button, big: bool, [min, max, close]: [(f32, f32); 3]) -> El<App> {
    use warble_ui::Ask;
    let (label, icon, (size, width), ask) = match b {
        Button::Minimize => (t!("Minimize"), "minus", min, Ask::Minimize),
        Button::Maximize if big => (t!("Restore"), "copy", max, Ask::Maximize),
        Button::Maximize => (t!("Maximize"), "square", max, Ask::Maximize),
        Button::Close => (t!("Close"), "x", close, Ask::Close),
    };
    button("")
        .label(label)
        .kid(ic_w(icon, size, width))
        .attr("data-keep-focus", "")
        .click(move |_, c| c.ask(ask.clone()))
}

/// The number on a badge. Big ones stop, so a count never covers what it counts.
pub fn cap(n: u32, most: u32) -> String {
    if n > most { format!("{most}+") } else { n.to_string() }
}

/// "Alice", "Alice and Bob", or "Alice, Bob and 3 more".
pub fn who(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => t!("{a} and {b}", a = a, b = b),
        [a, b, rest @ ..] => t!("{a}, {b} and {n} more", a = a, b = b, n = rest.len()),
    }
}
