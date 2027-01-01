// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What people share: beside the chat, in windows of their own, and on the whole screen.

use std::rc::Rc;

use warble_ui::{Ask, Cx, El, Key, On};

use super::art::{Look, app_icon, face_in, face_with, ic};
use super::parts::{btn, ib, left_buttons, slide, window_buttons, with_key};
use super::shell::watchers;
use super::tags::{Body, Element, aside, button, div, section, span};
use crate::app::{App, Item, Open, Os};
use crate::model::{Id, ME, Stream};
use crate::t;

/// The chat never gets narrower than this. Past it, the edge snaps to hiding the chat.
const CHAT: f32 = 360.0;
/// How wide the panel is at first.
pub const PANEL: f32 = 404.0;

fn info<'a>(a: &'a App, u: &str) -> Option<&'a Stream> {
    if u == ME { a.share.as_ref().map(|s| &s.stream) } else { a.stream(u) }
}

fn name(a: &App, u: &str) -> String {
    if u == ME { t!("You") } else { a.name_here(u) }
}

/// The side room someone is in.
fn side(a: &App, u: &str) -> Option<String> {
    a.in_voice(u).map(|p| p.side.to_string()).filter(|s| !s.is_empty())
}

/// A button over a stream.
fn vb(icon: &'static str, label: String) -> El<App> {
    button("vb").label(label.clone()).tip(label).kid(ic(icon, 16.0))
}

fn volume(a: &App, u: &Id, s: &Stream) -> Vec<El<App>> {
    if !s.sound {
        let e = span("vb").css("background:none").tip(t!("This stream has no sound")).kid(ic("volume-x", 16.0));
        return vec![e];
    }
    let v = a.stream_volume(u);
    let (u1, u2) = (u.clone(), u.clone());
    let l = if v > 0 { t!("Mute stream") } else { t!("Unmute stream") };
    vec![
        vb(if v > 0 { "volume-2" } else { "volume-x" }, l)
            .click(move |a, _| a.set_stream_volume(&u1, if v > 0 { 0 } else { 70 })),
        slide(v as f32, (0.0, 100.0), t!("Stream volume"), move |a, x| a.set_stream_volume(&u2, x as u32)),
    ]
}

fn quality(a: &App, u: &Id) -> El<App> {
    let now = a.watch_quality.get(u).cloned().unwrap_or_default();
    let l = now.split(',').next().filter(|l| !l.is_empty()).map_or_else(|| t!("Auto"), str::to_owned);
    let u = u.clone();
    let of = t!("Quality of {name}’s stream", name = a.name_here(&u));
    button("vb").label(of).attr("aria-haspopup", "menu").kid(l).click(move |a, c| {
        let mut l = vec![(String::new(), t!("Auto"))];
        l.extend(a.stream(&u).iter().flat_map(|s| &s.steps).map(|q| (q.clone(), q.clone())));
        let items = l
            .into_iter()
            .map(|(v, l)| {
                let u = u.clone();
                Item::new(l).check(v == now).on(move |a, _| a.set_watch_quality(&u, &v))
            })
            .collect();
        a.items(c, items, Open { up: true, right: true, ..Open::default() });
    })
}

/// The picture of a stream: what is live, or the last still of it. In small pictures, the edges may be cut off. Without
/// a label, what it is in has its name already.
pub fn picture(s: &Stream, whole: bool, label: String) -> El<App> {
    let e = match (&s.video, &s.still) {
        (Some(v), _) => div("scene").body(Body::Video { of: v.clone(), cover: !whole }),
        (None, Some(p)) => div("scene").body(Body::Picture { of: p.clone(), cover: !whole }),
        _ => div("scene"),
    };
    if label.is_empty() { e.attr("aria-hidden", "true") } else { e.role("img").label(label) }
}

/// Where a stream is shown decides which buttons it carries.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum At {
    Panel,
    Window,
    Pop,
    Full,
}

/// Who shares what, in the corner of their picture. The name comes first, and in a small picture it is all there is.
pub fn label(a: &App, u: &Id, s: &Stream) -> El<App> {
    let tall = a.tiles.get(&(u.clone(), At::Window)).copied().unwrap_or(f32::MAX);
    let (small, tiny) = (tall < 150.0, tall < 70.0);
    let size = if small { 16.0 } else { 18.0 };
    let look = Look { size, room: a.room_here(u), talk: a.talking(u), ..Look::default() };
    span("vlab hide")
        .cls_if(small, "low")
        .kid((!tiny).then(|| face_with(a, u, look)))
        .kid(span("nmx").cls_if(small, "xs").kid(name(a, u)))
        .kid((!small).then(|| span("el ttl").kid(s.title.clone())))
}

/// One live picture with its controls.
fn tile(a: &App, u: &Id, at: At, show: bool, more: Option<El<App>>) -> Option<El<App>> {
    let s = info(a, u)?;
    let mut ov = div("ov bt").on(On::Click, |_, c| {
        // Clicks beside the buttons go to the picture.
        if c.boxes.is_empty() {
            c.pass();
        }
    });
    if &**u == ME {
        ov = ov.kid(span("f1"));
        if at == At::Window {
            ov = ov.kid(vb("eye-off", t!("Hide your stream")).click(|a, _| a.hide_self()));
        }
        ov = ov.kid(btn("s d", t!("Stop sharing")).click(|a, _| a.stop_share()));
    } else {
        ov = ov.kids(volume(a, u, s)).kid(span("f1")).kid(quality(a, u));
        if at == At::Window {
            let u = u.clone();
            ov = ov.kid(
                vb("monitor-off", t!("Stop watching"))
                    .label(t!("Stop watching {name}", name = a.name_here(&u)))
                    .click(move |a, _| a.unwatch(&u)),
            );
        }
        if !matches!(at, At::Pop | At::Full) {
            let u = u.clone();
            ov = ov.kid(vb("picture-in-picture-2", t!("Pop out")).click(move |a, c| {
                a.pop_out(&u);
                // Whoever uses the mouse may be in the middle of something else.
                if c.keyboard {
                    c.ask(warble_ui::Ask::Raise(format!("pop {u}")));
                }
            }));
        }
        ov = ov.kid(if at == At::Full {
            vb("minimize", t!("Exit full screen")).click(|a, _| a.full = None)
        } else {
            let u = u.clone();
            vb("maximize", t!("Full screen")).click(move |a, _| a.full = Some(u.clone()))
        });
    }
    let text = t!("{name} is sharing {title}", name = a.name_here(u), title = s.title);
    let who = u.clone();
    Some(
        div("vid")
            .cls_if(show, "show")
            .on(On::Size, move |a, c| _ = a.tiles.insert((who.clone(), at), c.rect.h))
            .kid(picture(s, true, text))
            .kid(match (s.far, s.small) {
                (true, _) => {
                    let who = a.name_here(u);
                    let l =
                        t!("You reach {name} only through a public relay, and those don’t carry streams.", name = who);
                    // The last picture may still be there, and these words have to be read over it.
                    Some(div("far").cls_if(s.still.is_some(), "dim").kid(l))
                }
                // Whatever plays does fit, also when nobody has said so yet.
                _ if s.unfit && s.video.as_ref().is_none_or(|v| v.serial() == 0) => {
                    Some(div("far dim").kid(t!("Update Warble on both computers to watch this.")))
                }
                (_, true) if &**u == ME => {
                    Some(div("far dim").kid(t!("This window is minimized, so the others see its last picture.")))
                }
                (_, true) => {
                    let l = t!("{name} has minimized this window. You see its last picture.", name = a.name_here(u));
                    Some(div("far dim").kid(l))
                }
                _ if &**u != ME && a.person(u).lost => {
                    let l = t!("Reconnecting to {name}. You see the last picture.", name = a.name_here(u));
                    Some(div("far dim").kid(l))
                }
                _ => None,
            })
            .kid((at == At::Window).then(|| label(a, u, s)))
            .kid(more)
            .kid(ov),
    )
}

/// A tile that takes a click and a double click, which fills the screen. For the keyboard and for screen readers, there is a
/// button over the picture that does the same. `back` says that a click leads back to all of them.
fn clicks(a: &App, u: &Id, at: At, back: bool, click: Option<impl Fn(&mut App) + 'static>) -> Option<El<App>> {
    let who = u.clone();
    let leads = click.is_some();
    let on = Rc::new(move |a: &mut App, c: &mut Cx| {
        if c.clicks == 2 {
            // The first click was only a part of this one, so leaving full screen leads to where things were before it.
            if let Some((wide, large, focus)) = a.unclicked.take() {
                (a.wide, a.large) = (wide, large);
                if let Some(g) = &mut a.grid {
                    g.focus = focus;
                }
            }
            a.full = Some(who.clone());
        } else {
            let now = (a.wide, a.large.clone(), a.grid.as_ref().and_then(|g| g.focus.clone()));
            a.unclicked = click.is_some().then_some(now);
            if let Some(f) = &click {
                f(a);
            }
        }
    });
    let over = leads.then(|| {
        let on = on.clone();
        let l = if back { t!("Back to grid") } else { focus(a, u) };
        button("over").label(l).click(move |a, c| on(a, c))
    });
    Some(tile(a, u, at, false, over)?.click(move |a, c| on(a, c)))
}

fn focus(a: &App, u: &Id) -> String {
    if &**u == ME { t!("Focus your stream") } else { t!("Focus {name}", name = a.name_here(u)) }
}

/// A stream you aren't watching is the same picture as one you are, held still and dimmed, with what a click does in the
/// middle of it. The person sharing isn't told until you click.
fn card(a: &App, u: &Id, go: String, icon: &'static str, on: impl Fn(&mut App, &mut Cx) + 'static) -> Option<El<App>> {
    let s = info(a, u)?;
    let me = &**u == ME;
    let l = if me {
        t!("Show your stream")
    } else {
        let l = format!("{go} {}, {}", a.name_here(u), s.title);
        side(a, u).map_or(l.clone(), |r| format!("{l}, {}", t!("in {name}", name = r)))
    };
    Some(
        button("card")
            .key(format!("card {u}"))
            .label(l)
            .kid(picture(s, false, String::new()))
            .kid(span(if icon == "play" { "go solid" } else { "go" }).kid(ic(icon, 14.0)).kid(go))
            .kid(
                span("vlab")
                    .kid(face_with(
                        a,
                        u,
                        Look { size: 18.0, room: a.room_here(u), talk: a.talking(u), ..Look::default() },
                    ))
                    .kid(span("nmx").kid(name(a, u)))
                    .kid(span("el ttl").kid(s.title.clone())),
            )
            .click(on),
    )
}

fn watch_card(a: &App, u: &Id) -> Option<El<App>> {
    let who = u.clone();
    card(a, u, t!("Watch"), "play", move |a, c| a.start_stream(&who, c.now))
}

/// The small picture of a stream while another one is large.
fn small(a: &App, u: &Id, at: At, on: impl Fn(&mut App) + 'static) -> Option<El<App>> {
    let s = info(a, u)?;
    let l = focus(a, u);
    let who = u.clone();
    Some(
        button("")
            .key(format!("small {u}"))
            .on(On::Size, move |a, c| _ = a.tiles.insert((who.clone(), at), c.rect.h))
            .label(l)
            .kid(picture(s, false, String::new()))
            .kid(
                span("vlab")
                    .kid(face_with(
                        a,
                        u,
                        Look { size: 16.0, room: a.room_here(u), talk: a.talking(u), ..Look::default() },
                    ))
                    .kid(span("el xs").kid(name(a, u))),
            )
            .click(move |a, _| on(a)),
    )
}

// ---- side by side ----

/// How streams are laid out: how wide each is, the columns, and the space above.
struct Grid {
    width: f32,
    columns: usize,
    above: f32,
    odd: bool,
}

/// Fits 16:9 pictures as large as they go, side by side when it is close. `cap` is the height of a caption under each.
/// `top` is the height of the buttons floating over the top right: pictures sit in the middle of the whole space, and only
/// make way when they would reach that high.
fn fit(n: usize, (w, h): (f32, f32), (px, pad): (f32, f32), cap: f32, gap: f32, top: f32) -> Grid {
    let (w, room) = (w - 2.0 * px, h - 2.0 * pad);
    let best = |h: f32| -> (usize, usize, f32) {
        let all: Vec<(usize, usize, f32)> = (1..=n.max(1))
            .map(|k| {
                let r = n.div_ceil(k).max(1);
                let (kf, rf) = (k as f32, r as f32);
                let across = (w - (kf - 1.0) * gap) / kf;
                let down = ((h - (rf - 1.0) * gap) / rf - cap) * 16.0 / 9.0;
                (k, r, ((across.min(down) / 16.0).floor() * 16.0).max(16.0))
            })
            .collect();
        let most = all.iter().fold(0.0f32, |m, x| m.max(x.2));
        all.into_iter().rfind(|x| x.2 >= most * 0.85).unwrap_or((1, 1, 16.0))
    };
    let tall = |(_, r, t): (usize, usize, f32)| r as f32 * (t * 9.0 / 16.0 + cap) + (r as f32 - 1.0) * gap;
    let a = best(room);
    let (g, above) =
        if top == 0.0 || pad + (room - tall(a)) / 2.0 >= top { (a, pad) } else { (best(room + pad - top), top) };
    // An odd number of pixels to share above and below would leave every picture half a pixel off.
    let free = h - above - pad - tall(g);
    Grid { width: g.2, columns: g.0, above, odd: free.round() as i64 % 2 != 0 }
}

fn fitted(a: &App, n: usize, key: &'static str, cap: f32, gap: f32, top: f32, kids: Vec<El<App>>) -> El<App> {
    let size = a.sizes.get(key).copied();
    let pad = if top > 0.0 { 14.0 } else { 8.0 };
    let e = div("sgrid").key(key).on(On::Size, move |a, c| {
        a.sizes.insert(key, (c.rect.w, c.rect.h));
    });
    let Some(size) = size else {
        return e.kid(div("").css("visibility:hidden").kids(kids));
    };
    let g = fit(n, size, (pad, pad), cap, gap, top);
    let e = if top > 0.0 { e.css(format!("padding-top:{}px", g.above)) } else { e };
    let w = g.columns as f32 * g.width + (g.columns as f32 - 1.0) * gap;
    let margin = if g.odd { 1 } else { 0 };
    e.kid(div("").css(format!("--tw:{}px;margin-top:{margin}px;width:{w}px", g.width)).kids(kids))
}

// ---- the panel beside the chat ----

/// Everything the panel has to show.
struct Shown {
    seen: Vec<Id>,
    rest: Vec<Id>,
    out: Vec<Id>,
    mine: bool,
}

fn shown(a: &App) -> Shown {
    let room = a.room(&a.cur).map(|_| a.cur.clone());
    let mine = a.streams()
        && match (&a.call, &a.voice) {
            (Some(c), _) => a.cur == crate::app::dm(&c.with),
            (None, Some(v)) => Some(&v.room) == room.as_ref(),
            _ => false,
        };
    let popped = |u: &Id| a.pops.iter().any(|(p, _)| p == u);
    Shown {
        seen: a.watch.iter().filter(|u| a.stream(u).is_some() && !popped(u)).cloned().collect(),
        rest: a.live(&a.cur).into_iter().filter(|u| !a.watch.contains(u)).collect(),
        out: a.pops.iter().map(|(u, _)| u.clone()).filter(|u| a.stream(u).is_some()).collect(),
        mine,
    }
}

/// Whether there is anything to put in the panel. It closes when there isn't.
pub fn any(a: &App) -> bool {
    let s = shown(a);
    s.mine || !(s.seen.is_empty() && s.rest.is_empty() && s.out.is_empty())
}

/// It is always on the right, and its left edge is what moves. Drag that edge for a bit more room, or hide the chat to
/// give streams all of it. Whatever you are watching stays here while you look at other rooms.
pub fn panel(a: &App) -> El<App> {
    let Shown { seen, rest, out, mine } = shown(a);
    let one = a.one;
    let wide = (a.wide || one) && !seen.is_empty();
    let mut all = seen.clone();
    if mine && a.mirror {
        all.push(ME.into());
    }
    let big = a.large.clone().filter(|u| wide && all.len() > 1 && all.contains(u));

    let captioned = |u: &Id, click: Option<Box<dyn Fn(&mut App)>>| -> Option<El<App>> {
        let s = info(a, u)?;
        let me = &**u == ME;
        let place = a
            .in_voice(u)
            .and_then(|v| if v.room != a.cur { a.room(&v.room).map(|r| r.name.clone()) } else { side(a, u) });
        let under = if me {
            watchers(a)
        } else {
            place.map_or(s.title.clone(), |p| format!("{}, {}", s.title, t!("in {name}", name = p)))
        };
        let point = click.is_some();
        let back = big.as_ref() == Some(u);
        let picture = clicks(a, u, At::Panel, back, click)?.css_if(point, "cursor:pointer");
        let u2 = u.clone();
        let end = if me {
            btn("s g soft", t!("Hide")).label(t!("Hide your stream")).click(|a, _| a.hide_self())
        } else {
            btn("s g soft", t!("Stop watching"))
                .label(t!("Stop watching {name}", name = a.name_here(u)))
                .click(move |a, _| a.unwatch(&u2))
        };
        let look =
            Look { size: 24.0, behind: Some("var(--bg)"), room: a.room_here(u), talk: a.talking(u), ..Look::default() };
        Some(
            div("").key(format!("one {u}")).css("min-width:0").kid(picture).kid(
                div("row")
                    .css("gap:9px;padding:10px 0 2px")
                    .kid(face_with(a, u, look))
                    .kid(
                        div("f1")
                            .kid(div("el b5").css("line-height:18px").kid(name(a, u)))
                            .kid(div("xs t3 el").kid(under)),
                    )
                    .kid(end),
            ),
        )
    };
    let mut cards: Vec<El<App>> = Vec::new();
    for u in &out {
        let u2 = u.clone();
        cards.extend(card(a, u, t!("Bring back"), "undo-2", move |a, _| a.pop_in(&u2)));
    }
    for u in &rest {
        cards.extend(watch_card(a, u));
    }

    let new = if wide { a.missed } else { 0 };
    let shape = (!seen.is_empty()).then(|| {
        let l = if wide { t!("Show chat") } else { t!("Hide chat") };
        let e = ib(if wide { "minimize-2" } else { "maximize-2" }, l).cls_if(new > 0, "fresh").click(|a, _| {
            a.large = None;
            if a.one { a.toggle_panel() } else { a.set_wide(!a.wide) }
        });
        let e = if new > 0 { e.label(t!("Show chat, {n} new", n = new)) } else { e };
        if wide { with_key(a, e, "Esc") } else { e }
    });
    let window = (seen.len() + rest.len() > 1)
        .then(|| ib("layout-grid", t!("Open in a window")).click(|a, _| a.open_streams_window()));
    let close = ib("x", if seen.is_empty() { t!("Close") } else { t!("Stop watching and close") })
        .click(|a, _| a.close_panel());
    let head =
        div("ph").key("head").kid(span("b6 f1").kid((!wide).then(|| t!("Streams")))).kid(shape).kid(window).kid(close);

    let width = if wide || one {
        "width:calc(100% - var(--sbw))".to_owned()
    } else {
        format!("width:min({}px,max(calc((100% - var(--sbw)) / 2),calc(100% - var(--sbw) - {CHAT}px)))", a.panel_width)
    };
    let watching = !seen.is_empty();
    let grip = div("grip")
        .key("grip")
        .on(On::Down, |a, c| {
            a.grabbed = a.sizes.get("panel").map_or(PANEL, |s| s.0);
            if c.clicks == 2 {
                a.set_wide(false);
                a.panel_width = PANEL;
            }
        })
        .on(On::Drag, move |a, c| {
            let w = a.grabbed + c.from.x - c.pointer.x;
            let room = a.size.0 - a.sidebar_width();
            if watching && w > room - CHAT / 2.0 {
                a.set_wide(true);
            } else {
                a.set_wide(false);
                a.panel_width = w.min(room - CHAT).max(320.0);
            }
        });
    let mut e = aside("pan")
        .cls_if(wide, "wide")
        .cls_if(one, "one")
        .label(t!("Streams"))
        .css(width)
        .on(On::Size, |a, c| {
            a.sizes.insert("panel", (c.rect.w, c.rect.h));
        })
        .kid(grip)
        .kid(head);
    if wide {
        e = match &big {
            Some(u) => {
                let one = captioned(u, Some(Box::new(|a| a.large = None))).into_iter().collect();
                e.kid(fitted(a, 1, "one stream", 38.0, 14.0, 44.0, one))
            }
            None => {
                let many = all.len() > 1;
                let kids = all
                    .iter()
                    .filter_map(|u| {
                        let u2 = u.clone();
                        captioned(u, many.then(|| Box::new(move |a: &mut App| a.large = Some(u2.clone())) as _))
                    })
                    .collect();
                e.kid(fitted(a, all.len(), "all streams", 38.0, 14.0, 44.0, kids))
            }
        };
        if big.is_some() || !cards.is_empty() {
            let others = all.iter().filter(|u| big.as_ref().is_some_and(|b| b != *u)).filter_map(|u| {
                let u2 = u.clone();
                small(a, u, At::Panel, move |a| a.large = Some(u2.clone()))
            });
            e = e.kid(div("thumbs").key("thumbs").kids(others.collect::<Vec<_>>()).kids(cards));
        }
        return e;
    }
    let hidden = mine && !a.mirror;
    let mut body = div("pb sc").key("list");
    for u in &seen {
        let u2 = u.clone();
        body = body.kid(captioned(
            u,
            Some(Box::new(move |a| {
                a.set_wide(true);
                a.large = Some(u2.clone());
            })),
        ));
    }
    if mine && a.mirror {
        body = body.kid(captioned(&ME.into(), None));
    }
    if !cards.is_empty() || hidden {
        let count = cards.len() + usize::from(hidden);
        let two = !seen.is_empty() || count > if one { 1 } else { 2 };
        let own = if hidden { card(a, &ME.into(), t!("Show"), "eye", |a, _| a.show_self()) } else { None };
        body = body.kid(div("cards").key("cards").cls_if(two, "two").kid(own).kids(cards));
    }
    e.kid(body)
}

/// A stream fills the screen from the main window, but not every desktop gives that one the keyboard then.
pub fn leave_full(a: &mut App, c: &mut Cx) {
    if a.full.is_some() && c.key() == Some(&Key::Escape) {
        a.full = None;
        c.take();
    }
}

// ---- pop-outs: windows that stay on top of games ----

/// What a window holds that shows one stream over everything else.
pub fn pop(a: &App, u: &Id) -> El<App> {
    let Some((_, p)) = a.pops.iter().find(|(x, _)| x == u) else { return div("") };
    let Some(s) = a.stream(u) else { return div("") };
    let see = p.opacity as f32 / 100.0;
    let frame = |e: El<App>| {
        // The window ends where the picture does, so of a shadow only the corners would be left.
        let around = div("popw").css("position:absolute;inset:0;box-shadow:none");
        around.kid(div("").css(format!("opacity:{see};height:100%")).kid(e))
    };
    if p.through {
        return frame(div("vid").css("aspect-ratio:auto;background:none").kid(picture(s, true, s.title.clone())));
    }
    let (u1, u2, u3, u4) = (u.clone(), u.clone(), u.clone(), u.clone());
    let clear = span("row see").css("gap:2px").tip(t!("Opacity")).kid(ic("eye", 16.0)).kid(
        slide(p.opacity as f32, (30.0, 100.0), t!("Opacity"), move |a, x| a.pop(&u1).opacity = x as u32)
            .css("width:56px"),
    );
    let top = div("ov tp")
        .kid(face_with(a, u, Look { size: 18.0, room: a.room_here(u), talk: a.talking(u), ..Look::default() }))
        .kid(
            span("el sm b5 f1")
                .kid(a.name_here(u))
                .kid(" ")
                .kid(span("").css("opacity:.75;font-weight:400").kid(s.title.clone())),
        )
        .kid(clear)
        .kid((!a.tops).then(|| on_top(a, true)))
        .kid(vb("mouse-pointer-click", t!("Let clicks pass through")).click(move |a, _| a.pop(&u2).through = true))
        .kid(vb("undo-2", t!("Back to Warble")).click(move |a, _| a.pop_in(&u3)))
        .kid(vb("x", t!("Close")).click(move |a, _| a.unwatch(&u4)));
    let Some(e) = tile(a, u, At::Pop, a.menu.is_some(), Some(top)) else { return div("") };
    // What lies under the picture would shine through it before the desktop does.
    let clear = see < 1.0 && (s.video.is_some() || s.still.is_some());
    let u5 = u.clone();
    frame(
        e.css("aspect-ratio:auto")
            .css_if(clear, "background:none")
            .on(On::Down, |_, c| c.ask(if c.right { Ask::WindowMenu } else { Ask::MoveWindow }))
            .click(move |a, c| {
                if c.clicks == 2 {
                    a.full = Some(u5.clone());
                }
            }),
    )
    .role("dialog")
    .label(format!("{}, {}", a.name_here(u), s.title))
    .kid(div("rz").on(On::Down, |_, c| c.ask(Ask::ResizeWindow(warble_ui::cx::Edge::SouthEast))))
}

/// The button that keeps a window above others. Where only the desktop can do that, it opens the desktop's menu for it.
fn on_top(a: &App, on: bool) -> El<App> {
    let b = vb("pin", t!("Keep on top"));
    if !a.tops {
        return b.on(On::Down, |_, c| c.ask(Ask::WindowMenu));
    }
    b.cls_if(on, "on").attr("aria-pressed", on.to_string()).click(|a, _| {
        if let Some(w) = &mut a.grid {
            w.top = !w.top;
        }
    })
}

/// Where clicks pass through a stream, this small button beside it is the way back.
pub fn pass_through(u: &Id) -> El<App> {
    let u = u.clone();
    button("toast")
        .css("padding:6px 10px;font-size:12.5px;gap:6px")
        .kid(ic("mouse-pointer-click", 14.0))
        .kid(t!("Clicks pass through. Turn off"))
        .click(move |a, _| a.pop(&u).through = false)
}

// ---- every stream in its own window ----

/// An ordinary window. It never changes size by itself. The streams refit to whatever size you give it.
pub fn window(a: &App, maximized: bool) -> El<App> {
    let Some(w) = &a.grid else { return div("") };
    let mut every = a.grid_order();
    if a.streams() && a.mirror {
        every.push(ME.into());
    }
    let watched = |u: &&Id| &***u == ME || a.watch.contains(u);
    let all: Vec<Id> = every.iter().filter(watched).cloned().collect();
    let rest: Vec<Id> = every.iter().filter(|u| !watched(u)).cloned().collect();
    let focus = w.focus.clone().filter(|u| all.contains(u));
    let mac = a.os == Os::Mac;
    let title = a.title_of(&w.room).unwrap_or_else(|| t!("Streams"));
    let n = every.len();
    let buttons = window_buttons(a, maximized);
    let bar = super::shell::grip(div("tb"))
        .cls_if(buttons.is_none(), "free")
        .kid(left_buttons(a, maximized))
        .kid(if mac { div("lights").attr("id", "window-buttons").css("width:81px") } else { app_icon(20.0) })
        .kid(span("el").kid(title))
        .kid(span("sm").css("opacity:.6").kid(if n == 1 { t!("1 stream") } else { t!("{n} streams", n = n) }))
        .kid(span("f1"))
        .kid(focus.as_ref().map(|_| {
            vb("layout-grid", t!("Back to grid")).click(|a, _| {
                if let Some(w) = &mut a.grid {
                    w.focus = None;
                }
            })
        }))
        .kid(on_top(a, w.top))
        .kid(vb("undo-2", t!("Move back to Warble")).click(|a, _| a.streams_back()))
        .kid(buttons);
    let mut e =
        section("swin").cls_if(maximized, "max").label(t!("Streams window")).css("position:absolute;inset:0").kid(bar);
    let look = |u: Option<Id>| {
        move |a: &mut App| {
            if let Some(w) = &mut a.grid {
                w.focus.clone_from(&u);
            }
        }
    };
    if let Some(u) = &focus {
        let big = clicks(a, u, At::Window, true, Some(look(None)));
        e = e.kid(
            div("f1").css("min-height:0;padding:0 8px 8px").kid(big.map(|e| e.css("height:100%;aspect-ratio:auto"))),
        );
    } else if all.is_empty() {
        let words = if rest.is_empty() { t!("Nobody is sharing right now") } else { t!("Pick a stream to watch") };
        e = e.kid(div("f1").css("display:grid;place-items:center;opacity:.7").kid(words));
    } else {
        let kids = all
            .iter()
            .filter_map(|u| {
                let one = clicks(a, u, At::Window, false, Some(look(Some(u.clone()))))?;
                let (u1, u2) = (u.clone(), u.clone());
                let over = a.drop_stream.as_ref() == Some(u);
                Some(
                    div("")
                        .key(u.clone())
                        .css("border-radius:var(--r3)")
                        .css_if(over, "box-shadow:0 0 0 2px #fff")
                        .attr_if(&**u != ME, "data-drag", format!("stream {u}"))
                        .on(On::Over, move |a, _| a.drop_stream = Some(u1.clone()))
                        .on(On::Leave, |a, _| a.drop_stream = None)
                        .on(On::Drop, move |a, c| {
                            a.drop_stream = None;
                            if let Some(w) = c.text.strip_prefix("stream ") {
                                a.order_streams(&w.into(), &u2);
                            }
                        })
                        .kid(one),
                )
            })
            .collect();
        e = e.kid(fitted(a, all.len(), "window", 0.0, 8.0, 0.0, kids));
    }
    if !rest.is_empty() || (focus.is_some() && all.len() > 1) {
        let others: Vec<El<App>> = all
            .iter()
            .filter(|u| focus.as_ref().is_some_and(|f| f != *u))
            .filter_map(|u| small(a, u, At::Window, look(Some(u.clone()))))
            .collect();
        let cards: Vec<El<App>> = rest.iter().filter_map(|u| watch_card(a, u)).collect();
        e = e.kid(div("thumbs").key("thumbs").kids(others).kids(cards));
    }
    e
}

// ---- the whole screen ----

/// Who else is talking over a full-screen stream, where the sidebar is out of sight. The person sharing lights up on their
/// own name instead. It never catches a click, and a name stays for a moment after someone stops, so it doesn't flicker.
fn talkers(a: &App, not: &Id) -> El<App> {
    div("tks").attr("aria-hidden", "true").kids(a.mates().into_iter().filter(|u| u != not && !a.person(u).blocked).map(
        |u| {
            let on = a.talking(&u);
            let look = Look { size: 24.0, room: a.voice_room(), talk: on, ..Look::default() };
            span("tk1")
                .key(u.clone())
                .cls_if(on, "on")
                .kid(span("").kid(face_with(a, &u, look)).kid(Element::new("b", "el").kid(a.name_here(&u))))
        },
    ))
}

pub fn full(a: &App) -> Option<El<App>> {
    let u = a.full.as_ref()?;
    let s = info(a, u)?;
    let top = div("ov tp")
        .css("padding:14px 16px 40px")
        .kid(face_in(a, u, a.room_here(u), 24.0))
        .kid(span("b6 el").kid(name(a, u)))
        .kid(span("el").css("opacity:.75").kid(s.title.clone()))
        .kid(span("f1"))
        .kid(vb("x", t!("Exit full screen")).click(|a, _| a.full = None));
    let e = tile(a, u, At::Full, a.menu.is_some(), Some(top))?.click(|a, c| {
        if c.clicks == 2 {
            a.full = None;
        }
    });
    let moved = |a: &mut App, c: &mut warble_ui::Cx| a.still = (c.now, false);
    Some(
        div("fullv")
            .attr("data-cover", "")
            .cls_if(a.still.1, "still")
            .on(On::Move, moved)
            .on(On::Enter, moved)
            .kid(e)
            .kid(a.prefs.show_talkers.then(|| talkers(a, u))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_streams() {
        // One stream takes all the space there is, in steps of 16 pixels.
        let g = fit(1, (1000.0, 600.0), (8.0, 8.0), 0.0, 8.0, 0.0);
        assert_eq!((g.columns, g.width), (1, 976.0));
        // Two wide ones go next to each other when that is as good as below each other.
        let g = fit(2, (1600.0, 700.0), (8.0, 8.0), 0.0, 8.0, 0.0);
        assert_eq!(g.columns, 2);
        let g = fit(2, (700.0, 900.0), (8.0, 8.0), 0.0, 8.0, 0.0);
        assert_eq!(g.columns, 1);
        // Nothing is ever smaller than a sliver, however tight it gets.
        assert_eq!(fit(9, (40.0, 20.0), (8.0, 8.0), 38.0, 14.0, 44.0).width, 16.0);
    }
}
