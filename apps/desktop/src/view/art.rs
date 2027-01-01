// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Pictures: icons, faces, the W, and the voice meter.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use unicode_segmentation::UnicodeSegmentation;
use warble_ui::{El, Painter, Rect};

use super::tags::{Body, Element, div, i as bold, span};
use crate::app::App;
use crate::model::{Art, Id, ME};

thread_local! {
    static LINES: HashMap<&'static str, &'static str> =
        include_str!("../../assets/icons.txt").lines().filter_map(|l| l.split_once('\t')).collect();
    static DRAWN: RefCell<HashMap<(&'static str, u32), std::sync::Arc<str>>> = RefCell::new(HashMap::new());
}

/// A line icon in the colour of the text around it.
pub fn ic(name: &'static str, size: f32) -> El<App> {
    ic_w(name, size, if size <= 14.0 { 1.8 } else { 1.55 })
}

pub fn ic_w(name: &'static str, size: f32, width: f32) -> El<App> {
    let src = DRAWN.with_borrow_mut(|d| {
        d.entry((name, (width * 100.0) as u32))
            .or_insert_with(|| {
                let inner = LINES.with(|l| l.get(name).copied()).unwrap_or_else(|| {
                    log::warn!("there is no icon named {name}");
                    ""
                });
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round">{inner}</svg>"#
                )
                .into()
            })
            .clone()
    });
    Element::new("svg", "ic").body(Body::Icon(src)).size(size, size).attr("aria-hidden", "true")
}

/// The name of a line icon, if there is one like that.
pub fn icon_named(name: &str) -> Option<&'static str> {
    LINES.with(|l| l.get_key_value(name).map(|(k, _)| *k))
}

/// The letter a name starts with, with its accents, or the whole emoji.
pub fn initial(name: &str) -> String {
    let Some(first) = name.trim().graphemes(true).next() else { return "?".into() };
    let large = first.to_uppercase();
    // A few letters, such as ß, have no large one and would turn into two.
    if large.chars().count() == first.chars().count() { large } else { first.into() }
}

/// A room is a plain line icon, so the colour in the app belongs to people.
pub fn room_face(a: &App, room: &str, size: f32) -> El<App> {
    let (name, art) = a.room(room).map_or((String::new(), Art::Letter), |r| (r.name.clone(), r.art.clone()));
    room_art(&name, &art, size)
}

pub fn room_art(name: &str, art: &Art, size: f32) -> El<App> {
    let big = size >= 30.0;
    let font = (size * if big { 0.42 } else { 0.6 }).round();
    let round = (size * 0.26).round();
    let tile = span(if big { "rg tile" } else { "rg" })
        .css(format!("width:{size}px;height:{size}px;font-size:{font}px;border-radius:{round}px"))
        .attr("aria-hidden", "true");
    match art {
        Art::Icon(n) => {
            let s = size - 2.0 * (size * if big { 0.5 } else { 0.12 } / 2.0).round();
            tile.kid(if big { ic_w(n, s, 1.6) } else { ic(n, s) })
        }
        Art::Picture(p) => tile.body(Body::Picture { of: p.clone(), cover: true }).css("overflow:hidden"),
        Art::Letter => tile.kid(initial(name)),
    }
}

/// How a face looks.
#[derive(Clone, Copy, Default)]
pub struct Look<'a> {
    pub size: f32,
    /// The room it stands in, where people may have another picture. Empty anywhere else.
    pub room: &'a str,
    /// Shows whether they are online.
    pub presence: bool,
    pub talk: bool,
    /// The colour the online dot is cut out with.
    pub behind: Option<&'static str>,
    /// Rings pulse around the face while a call is ringing.
    pub rings: bool,
}

pub fn face(a: &App, who: &str, size: f32) -> El<App> {
    face_with(a, who, Look { size, ..Look::default() })
}

pub fn face_in(a: &App, who: &str, room: &str, size: f32) -> El<App> {
    face_with(a, who, Look { size, room, ..Look::default() })
}

pub fn face_with(a: &App, who: &str, l: Look<'_>) -> El<App> {
    let p = a.person(who);
    let s = l.size;
    let mut e = span("av")
        .cls_if(l.talk || l.rings, "talk")
        .cls_if(l.rings, "rings")
        .css(format!("width:{s}px;height:{s}px;border-radius:50%"))
        .attr("aria-hidden", "true");
    if let Some(b) = l.behind {
        e = e.css(format!("--avbg:{b}"));
    }
    let font = (s * 0.44).round();
    e = match a.art_in(who, l.room) {
        Art::Picture(of) => {
            e.kid(Element::new("svg", "").body(Body::Picture { of: of.clone(), cover: true }).css("border-radius:50%"))
        }
        art => e.kid(bold("").css(format!("--c:{};font-size:{font}px", p.color)).kid(match art {
            Art::Icon(n) => warble_ui::Kid::El(ic(n, 2.0 * (s * 0.29).round())),
            _ => warble_ui::Kid::Text(initial(&a.name_in(who, l.room)).into()),
        })),
    };
    if l.presence {
        let on = who == ME || p.on;
        let dot = span(if on { "on" } else { "offl" });
        e = e.kid(if s < 24.0 {
            dot.css("width:8px;height:8px")
        } else if s > 34.0 {
            dot.css("width:12px;height:12px;right:-1px;bottom:-1px")
        } else {
            dot
        });
    }
    e
}

/// The W's bars: where each stands, where it starts and where it ends. Thirteen from 32 pixels up. Below that nine,
/// drawn a little heavier.
const FINE: [(f32, f32, f32); 13] = [
    (5.0, 10.0, 31.0),
    (9.5, 22.79, 35.54),
    (14.0, 32.33, 43.33),
    (18.5, 39.5, 53.5),
    (23.0, 34.67, 45.67),
    (27.5, 27.71, 39.96),
    (32.0, 18.0, 37.0),
    (36.5, 27.71, 39.96),
    (41.0, 34.67, 45.67),
    (45.5, 39.5, 53.5),
    (50.0, 32.33, 43.33),
    (54.5, 22.79, 35.54),
    (59.0, 10.0, 31.0),
];
const SMALL: [(f32, f32, f32); 9] = [
    (5.0, 10.5, 30.5),
    (11.75, 29.0, 38.0),
    (18.5, 40.0, 53.0),
    (25.25, 32.5, 41.5),
    (32.0, 18.5, 36.5),
    (38.75, 32.5, 41.5),
    (45.5, 40.0, 53.0),
    (52.25, 29.0, 38.0),
    (59.0, 10.5, 30.5),
];

fn bars(size: f32) -> (&'static [(f32, f32, f32)], f32) {
    if size < 32.0 { (&SMALL, 4.6) } else { (&FINE, 3.0) }
}

/// The logo.
pub fn mark(size: f32) -> El<App> {
    let (bars, w) = bars(size);
    let d: String = bars.iter().map(|(x, a, b)| format!("M{x} {a}V{b}")).collect();
    let src = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" fill="none" stroke="black" stroke-linecap="round" stroke-width="{w}"><path d="{d}"/></svg>"#
    );
    Element::new("svg", "").body(Body::Icon(src.into())).size(size, size).attr("aria-hidden", "true")
}

pub fn app_icon(size: f32) -> El<App> {
    let inner = 2.0 * (size * if size < 30.0 { 0.8 } else { 0.7 } / 2.0).round();
    let r = size * 0.225;
    span("appicon").css(format!("width:{size}px;height:{size}px;border-radius:{r}px")).kid(mark(inner))
}

/// What the voice meter remembers from one frame to the next.
#[derive(Default)]
struct Meter {
    heights: Vec<f32>,
    /// How far the bars have become the W, and how close the sound is to it.
    w: f32,
    near: f32,
    on: bool,
    last: f64,
}

thread_local! {
    static METER: RefCell<HashMap<&'static str, Meter>> = RefCell::new(HashMap::new());
}

/// How close a set of bar heights is to the W's own, from -1 to 1.
fn like_w(h: &[f32], w: &[f32]) -> f32 {
    let n = h.len() as f32;
    let (a, b) = (h.iter().sum::<f32>() / n, w.iter().sum::<f32>() / n);
    let (mut p, mut q, mut z) = (0.0, 0.0, 0.0);
    for (x, y) in h.iter().zip(w) {
        let (u, v) = (x - a, y - b);
        p += u * v;
        q += u * u;
        z += v * v;
    }
    if q * z > 0.0 { p / (q * z).sqrt() } else { 0.0 }
}

impl Meter {
    /// Follows the sound: five bands of the voice, mirrored, the lowest in the middle and the highest at the ends.
    /// Now and then a voice happens to be tall at the ends and in the middle and low in between, the way the logo is,
    /// and for that syllable the bars fall into the W. Nothing else brings it up.
    fn step(&mut self, bars: &[(f32, f32, f32)], bands: [f32; 5], calm: bool, talk: bool, now: f64) {
        let n = bars.len();
        let half = (n - 1) as f32 / 2.0;
        self.heights.resize(n, 0.4);
        if calm {
            // With motion turned down the bars only stand up while someone talks and lie down after.
            for (i, h) in self.heights.iter_mut().enumerate() {
                let i = i as f32;
                let up = 4.0 + 9.0 * (i * 1.7).cos().abs() * (1.0 - 0.5 * (i - half).abs() / half);
                *h = if talk { up } else { 0.4 };
            }
            self.w = 0.0;
            return;
        }
        let dt = ((now - self.last).clamp(0.0, 0.06)) as f32;
        self.last = now;
        let mut top: f32 = 0.0;
        for (i, p) in self.heights.iter_mut().enumerate() {
            let d = (i as f32 - half).abs() / half;
            let k = ((d * 4.0) as usize).min(3);
            let f = d * 4.0 - k as f32;
            let v = bands[k] * (1.0 - f) + bands[k + 1] * f;
            let sway = 0.86 + 0.14 * (now as f32 * (6.1 + ((i * 7) % 5) as f32 * 1.3) + i as f32 * 2.4).sin();
            let h = 0.4 + 24.0 * v * sway;
            *p += (h - *p) * (1.0 - (-dt / if h > *p { 0.028 } else { 0.085 }).exp());
            top = top.max(*p);
        }
        let low: Vec<f32> = bars.iter().map(|(_, a, b)| (b - a) / 2.0 - 4.0).collect();
        // It has to stay close for a moment to fall into the W, and is let go with the sound that made it.
        let close = if top > 6.0 { like_w(&self.heights, &low) } else { 0.0 };
        self.near += (close - self.near) * (1.0 - (-dt / 0.05).exp());
        self.on = if self.on { top > 3.5 && self.near > 0.1 } else { self.near > 0.62 };
        let goal = if self.on { 1.0 } else { 0.0 };
        self.w += (goal - self.w) * (1.0 - (-dt / if self.on { 0.065 } else { 0.17 }).exp());
    }
}

/// The voice meter. Its bars are the sound of whoever is talking, not a loop: a flat line that jumps with each
/// syllable and lies flat whenever nobody is talking.
pub fn wave(a: &App, name: &'static str, size: f32) -> El<App> {
    let talk = a.anyone_talking();
    let bands = if talk { a.bands } else { [0.0; 5] };
    let calm = a.prefs.calm;
    let moving = talk || METER.with_borrow(|m| m.get(name).is_some_and(|m| m.heights.iter().any(|h| *h > 0.9)));
    let draw = move |p: &mut Painter| {
        let (bars, heavy) = bars(size);
        METER.with_borrow_mut(|all| {
            let m = all.entry(name).or_default();
            m.step(bars, bands, calm, talk, p.now);
            // The picture is 64 by 56 units, centred in its square.
            let k = (p.rect.w / 64.0).min(p.rect.h / 56.0);
            let (ox, oy) = (p.rect.x + (p.rect.w - 64.0 * k) / 2.0, p.rect.y + (p.rect.h - 56.0 * k) / 2.0);
            let w = heavy * k;
            for ((x, a, b), h) in bars.iter().zip(&m.heights) {
                let middle = 32.0 + ((a + b) / 2.0 - 32.0) * m.w;
                let own = (b - a) / 2.0;
                let reach = (h + (own - h) * m.w) * k;
                let y = oy + (middle - 4.0) * k;
                let r = Rect::new(ox + x * k - w / 2.0, y - reach - w / 2.0, w, reach * 2.0 + w);
                p.fill_soft(r, w / 2.0, p.color);
            }
        });
    };
    Element::new("svg", "wv")
        .body(Body::Draw(Rc::new(draw), moving && !calm))
        .size(size, size)
        .attr("aria-hidden", "true")
}

/// A QR code, drawn dark on white whatever the theme, so every phone can read it.
pub fn qr(cells: Rc<Vec<Vec<bool>>>, size: f32) -> El<App> {
    let draw = move |p: &mut Painter| {
        let n = cells.len() as f32 + 4.0;
        let k = p.rect.w / n;
        p.fill(p.rect, [8.0; 4], warble_ui::Color::WHITE);
        let ink = warble_ui::Color::from_hex("#141413").unwrap_or(warble_ui::Color::BLACK);
        for (y, row) in cells.iter().enumerate() {
            let mut x = 0;
            while x < row.len() {
                let run = row[x..].iter().take_while(|c| **c).count();
                if run > 0 {
                    let (px, py) = (p.rect.x + (x as f32 + 2.0) * k, p.rect.y + (y as f32 + 2.0) * k);
                    p.fill_soft(Rect::new(px, py, run as f32 * k, k), 0.0, ink);
                }
                x += run.max(1);
            }
        }
    };
    Element::new("svg", "")
        .body(Body::Draw(Rc::new(draw), false))
        .size(size, size)
        .role("img")
        .label(crate::t!("QR code"))
}

/// The small pictures of who is in a room's voice.
pub fn faces(a: &App, who: &[Id]) -> El<App> {
    let more = who.len().saturating_sub(3);
    span("faces")
        .kids(who.iter().take(3).map(|u| face(a, u, 18.0).key(u.clone())))
        .kid((more > 0).then(|| Element::new("b", "").kid(format!("+{more}"))))
}

/// A box around a picture that fills it.
pub fn still(of: &warble_ui::Picture, class: &str) -> El<App> {
    div(class).body(Body::Picture { of: of.clone(), cover: true })
}

/// The portraits that come with Warble.
pub const FACES: [&str; 7] = ["peak", "moon", "shroom", "cat", "frank", "planet", "leaf"];

/// The picture behind the name of a portrait.
pub fn preset_picture(name: &str) -> Option<warble_ui::Picture> {
    macro_rules! faces {
        ($($n:literal),+) => {
            match name {
                $($n => include_str!(concat!("../../assets/faces/", $n, ".svg")),)+
                _ => return None,
            }
        };
    }
    thread_local!(static ALL: RefCell<HashMap<String, warble_ui::Picture>> = RefCell::new(HashMap::new()));
    let src = faces!("peak", "moon", "shroom", "cat", "frank", "planet", "leaf");
    Some(ALL.with_borrow_mut(|l| l.entry(name.to_owned()).or_insert_with(|| warble_ui::Picture::svg(src)).clone()))
}

/// What a portrait that was just picked looks like.
pub fn preset(p: &crate::model::Portrait) -> Art {
    use crate::model::Portrait;
    match p {
        Portrait::Letter => Art::Letter,
        Portrait::Preset(n) => preset_picture(n).map_or(Art::Letter, Art::Picture),
        Portrait::Own(of, _) => Art::Picture(of.clone()),
        Portrait::Kept(a) => a.clone(),
    }
}

/// A round portrait that belongs to nobody yet.
pub fn portrait(p: &crate::model::Portrait, name: &str, size: f32) -> El<App> {
    let e = span("av").css(format!("width:{size}px;height:{size}px;border-radius:50%")).attr("aria-hidden", "true");
    match preset(p) {
        Art::Picture(of) => e.kid(Element::new("i", "").css("overflow:hidden").body(Body::Picture { of, cover: true })),
        _ => e.kid(
            Element::new("i", "").css(format!("--c:#E8E2D4;font-size:{}px", (size * 0.44).round())).kid(initial(name)),
        ),
    }
}
