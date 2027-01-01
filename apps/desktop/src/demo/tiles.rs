// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Small pictures of single parts of the app for the README, two of which move, and the one that other sites show next
//! to a link.

use warble_ui::gpu::Gpu;
use warble_ui::{Color, El};

use super::{NOW, Screen, boards, ids, rush, say};
use crate::app::App;
use crate::model::{Att, Id, ME, Msg};
use crate::view::art::mark;
use crate::view::tags::div;
use crate::view::{chat, frame, shell, streams};

/// Pictures a second.
pub const RATE: f64 = 15.0;

/// One picture. `scale` is how much larger than in the app its parts are.
pub struct Tile {
    pub name: &'static str,
    /// In pixels.
    size: (f32, f32),
    scale: f32,
    view: fn(&App) -> El<App>,
    set: fn(&mut App),
    /// How many seconds it goes on for, and what happens until each of them.
    film: Option<(f64, fn(&mut App, f64))>,
}

const PART: (f32, f32) = (800.0, 500.0);

pub const ALL: [Tile; 5] = [
    Tile { name: "voice", size: PART, scale: 1.95, view: voice, set: |a| talk(a, 1.6), film: Some((6.0, talk)) },
    Tile { name: "streams", size: PART, scale: 1.15, view: two_streams, set: |_| {}, film: None },
    Tile { name: "chat", size: PART, scale: 1.65, view: map, set: |_| {}, film: None },
    Tile { name: "bots", size: PART, scale: 1.2, view: ask, set: question, film: Some((5.0, vote)) },
    Tile { name: "preview", size: (1280.0, 640.0), scale: 1.0, view: preview, set: watching, film: None },
];

impl Tile {
    fn screen(&self, dark: bool) -> Screen {
        let mut app = if dark { boards::dark(super::app()) } else { super::app() };
        app.prefs.calm = false;
        (self.set)(&mut app);
        Screen::new(app, (self.size.0 / self.scale, self.size.1 / self.scale), self.view)
    }

    fn back(dark: bool) -> Color {
        Color::from_hex(if dark { "171614" } else { "eeebe3" }).unwrap_or_default()
    }

    /// For people who don't want things to move, and for what doesn't.
    pub fn still(&self, gpu: &mut Gpu, dark: bool) -> image::RgbaImage {
        let mut s = self.screen(dark);
        s.app.prefs.calm = true;
        s.show();
        s.stage.picture(gpu, self.scale, Self::back(dark))
    }

    pub fn moving(&self, gpu: &mut Gpu, dark: bool) -> Vec<image::RgbaImage> {
        let Some((long, act)) = self.film else { return Vec::new() };
        let mut s = self.screen(dark);
        let mut out = Vec::new();
        for i in 0..(long * RATE) as usize {
            // Half steps, because what moves in the app expects more pictures than this.
            for half in [0.0, 0.5] {
                act(&mut s.app, (i as f64 + half) / RATE);
                s.stage.step(&mut s.app, |a| (self.view)(a), 0.5 / RATE);
            }
            out.push(s.stage.picture(gpu, self.scale, Self::back(dark)));
        }
        out
    }
}

const SHADOW: &str = "0 0 0 1px var(--line),0 1px 3px rgba(31,30,27,.14),0 8px 24px rgba(31,30,27,.2)";

/// A part of the app on a card of its own.
fn card(at: &str, color: &str, kids: impl IntoIterator<Item = El<App>>) -> El<App> {
    div("")
        .css(format!("position:absolute;{at};background:var({color});border-radius:12px;box-shadow:{SHADOW}"))
        .kid(div("").css("overflow:hidden;border-radius:12px;height:100%").kids(kids))
}

fn tile(a: &App) -> El<App> {
    frame(a).css("position:relative;overflow:hidden;background:none")
}

fn voice(a: &App) -> El<App> {
    let list = div("").css("padding:8px").kid(shell::room(a, &"owls".into()));
    let bar = div("sb-bot").css("padding:0;box-shadow:none").kid(shell::voice_card(a));
    tile(a).kid(card("left:23px;top:25px;width:264px;height:300px", "--side", [list])).kid(card(
        "left:134px;top:177px;width:250px",
        "--bg",
        [bar],
    ))
}

fn two_streams(a: &App) -> El<App> {
    let show = |who: &str, at: &str| {
        let id: Id = who.into();
        let s = a.stream(&id)?;
        let e =
            div("vid").css("height:100%").kid(streams::picture(s, false, String::new())).kid(streams::label(a, &id, s));
        Some(card(at, "--bg", [e]))
    };
    tile(a)
        .kid(show("bob", "left:40px;top:37px;width:458px;height:257px"))
        .kid(show("erin", "left:284px;top:188px;width:372px;height:209px"))
}

fn message(a: &App, id: &str, at: &str) -> El<App> {
    let owls: Id = "owls".into();
    let m = a.chat(&owls).and_then(|c| c.msg(id));
    let m = m.and_then(|m| chat::message(m, &chat::Called::new(a, &owls), true, false));
    card(at, "--bg", [div("").css("margin-top:-12px;padding-bottom:6px").kid(m)])
}

fn map(a: &App) -> El<App> {
    tile(a).kid(message(a, "o9", "left:50px;top:15px;width:385px"))
}

fn ask(a: &App) -> El<App> {
    let owls: Id = "owls".into();
    let m = a.chat(&owls).and_then(|c| c.msg("bq"));
    let q = m.and_then(|m| match m.files.first() {
        Some(Att::Ask(q)) => Some(crate::view::bots::question(a, m, &owls, 0, q)),
        _ => None,
    });
    // The question brings its own card, but not a shadow.
    let at = "position:absolute;left:123px;top:20px;width:420px;border-radius:12px";
    tile(a).kid(div("").css(format!("{at};box-shadow:{SHADOW}")).kid(q))
}

fn question(a: &mut App) {
    a.voice = None;
    a.chat_mut("owls").msgs.push(Msg { files: vec![Att::Ask(rush())], ..say("bq", "planner", NOW, "") });
}

fn watching(a: &mut App) {
    a.panel = true;
    a.watch = ids(&["bob"]);
}

fn preview(a: &App) -> El<App> {
    let name = div("").css("display:flex;align-items:center;gap:16px;font:500 48px/56px var(--serif)");
    let words = div("")
        .css("position:absolute;left:72px;top:72px;width:470px;height:496px;display:flex;flex-direction:column;justify-content:space-between")
        .kid(name.kid(mark(60.0)).kid("Warble"))
        .kid(div("").css("font:500 56px/62px var(--serif)").kid("Peer-to-peer voice and text chat for groups."))
        .kid(
            div("t2")
                .css("font-size:24px;line-height:34px")
                .kid(div("").kid("Free and open source."))
                .kid(div("").kid("Windows, macOS and Linux.")),
        );
    let app = card("left:600px;top:72px;width:1010px;height:640px", "--bg", [crate::view::main(a)]);
    tile(a).css("position:relative;overflow:hidden;background:#f4f3ee").kid(words).kid(app)
}

/// Carol decides.
fn vote(a: &mut App, at: f64) {
    let owls = a.chat_mut("owls");
    if let Some(Att::Ask(q)) = owls.msgs.last_mut().and_then(|m| m.files.first_mut()) {
        q.choices[0].who = ids(if at < 2.0 { &["bob", "alice", "erin"] } else { &["bob", "alice", "erin", ME] });
    }
}

/// Alice says something, and Bob answers.
fn talk(a: &mut App, at: f64) {
    let who = [("alice", 0.3, 2.9), ("bob", 2.6, 5.4)];
    let mut loud = 0.0_f64;
    for (id, from, to) in who {
        let on = (from..to).contains(&at);
        if let Some(p) = a.people.get_mut(id) {
            p.talk = on;
        }
        if on {
            // Syllables come about four times a second, and fall into words.
            let words = 0.55 + 0.45 * (at * 2.3 + from).sin();
            loud = loud.max((at * 12.6 + from * 5.0).sin().max(0.0) * words + 0.12);
        }
    }
    let l = loud as f32;
    // Once, the sound happens to look like Warble's own W.
    let letter = (4.1..4.75).contains(&at);
    a.bands = if letter { [0.24, 0.08, 0.13, 0.08, 0.28] } else { [l, l * 0.86, l * 0.66, l * 0.42, l * 0.24] };
}
