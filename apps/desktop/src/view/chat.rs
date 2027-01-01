// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A conversation: its messages, what happened in between, and the box to write in.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::rc::Rc;

use warble_sync::plain::plain;
use warble_ui::el::Ink;
use warble_ui::{Ask, Cx, El, Key, Kid, On, Picture};

use super::art::{Look, face, face_in, face_with, ic, ic_w, initial, room_face, still};
use super::bots;
use super::parts::{btn, btn_i, ib, ib_s, slide, who, with_key};
use super::people::{bot_tag, new_tag, note, open_person};
use super::tags::{Body, Element, button, div, h1, p as para, span, textarea};
use crate::acts::chat::LONGEST;
use crate::app::{App, EmojiFor, Item, Net, Open, Popup, dm};
use crate::cmd::Cmd;
use crate::dialog::Dlg;
use crate::format::{self, Block, EVERYONE, Piece};
use crate::model::{Att, File, Have, Id, Link, ME, Msg, Notice, Play, Shut, Wait};
use crate::text::apart;
use crate::{emoji, t, when};

// ---- the text of a message ----

/// A room's own emoji.
pub fn own_emoji(name: &str, of: &Picture) -> El<App> {
    span("emo")
        .role("img")
        .label(name)
        .attr("data-copy", format!(":{name}:"))
        .body(Body::Picture { of: of.clone(), cover: true })
}

/// One emoji: a letter from the font, or `:name:` for one of the room's own.
fn emo(a: &App, e: &str, room: &str) -> Option<El<App>> {
    let name = e.strip_prefix(':')?.strip_suffix(':')?;
    let own = a.room(room)?.emoji.iter().find(|x| x.name == name)?;
    Some(own_emoji(name, &own.picture))
}

/// Everyone who can be mentioned in a chat.
fn names(a: &App, chat: &str) -> Vec<(String, Id)> {
    if let Some(r) = a.room(chat) {
        let mut l: Vec<_> = r.members.iter().map(|(u, _)| (a.name_in(u, chat), u.clone())).collect();
        if !r.nick.is_empty() {
            l.push((r.nick.clone(), ME.into()));
        }
        // Someone who goes by another name in this room may have been mentioned by their own.
        let known: HashSet<(&str, &str)> = l.iter().map(|(n, u)| (&**n, &**u)).collect();
        let own = r.members.iter().map(|(u, _)| (&*a.person(u).name, u));
        let own = own.filter(|(n, u)| !n.is_empty() && !known.contains(&(*n, &***u)));
        let own: Vec<_> = own.map(|(n, u)| (n.to_owned(), u.clone())).collect();
        l.extend(own);
        l.push((EVERYONE.into(), Id::default()));
        l
    } else {
        a.with(chat).into_iter().chain([Id::from(ME)]).map(|u| (a.name(&u), u)).collect()
    }
}

/// Only what they are called.
pub fn names_in(a: &App, chat: &str) -> Vec<String> {
    names(a, chat).into_iter().map(|(n, _)| n).collect()
}

/// The names that matter for what was said in a chat. They are only put together when a text may have one in it, and then
/// once for all of them.
pub struct Called<'a> {
    a: &'a App,
    chat: &'a Id,
    all: OnceCell<(Vec<String>, Vec<Id>)>,
    mine: OnceCell<Vec<String>>,
}

impl<'a> Called<'a> {
    pub fn new(a: &'a App, chat: &'a Id) -> Self {
        Self { a, chat, all: OnceCell::new(), mine: OnceCell::new() }
    }

    /// What everyone is called who can be mentioned, and who each of them is.
    fn all(&self, text: &str) -> (&[String], &[Id]) {
        if !text.contains('@') {
            return (&[], &[]);
        }
        let all = self.all.get_or_init(|| names(self.a, self.chat).into_iter().unzip());
        (&all.0, &all.1)
    }

    /// Whether a text names you.
    pub fn is_me(&self, text: &str) -> bool {
        if !text.contains('@') {
            return false;
        }
        let mine = self.mine.get_or_init(|| self.a.own_names(self.chat));
        // Of two names that begin alike, the longer one counts.
        let names = [self.all(text).0, mine].concat();
        format::named(text, &names).into_iter().any(|n| mine.iter().any(|m| m.to_lowercase() == n.to_lowercase()))
    }
}

fn inline(text: &str, called: &Called) -> Vec<Kid<App>> {
    let (a, chat, (names, ids)) = (called.a, called.chat, called.all(text));
    let mut out: Vec<Kid<App>> = Vec::new();
    for (r, piece) in format::pieces(text, names) {
        let whole = &text[r.clone()];
        let (before, after) = piece.marks();
        let inner = &whole[before..whole.len() - after];
        out.push(match piece {
            Piece::Plain | Piece::Letter => Kid::Text(inner.into()),
            Piece::Code | Piece::LongCode => Kid::El(Element::new("code", "").kid(inner)),
            Piece::Bold => Kid::El(Element::new("strong", "").css("font-weight:650").kids(inline(inner, called))),
            Piece::Strike => Kid::El(Element::new("s", "").kids(inline(inner, called))),
            Piece::Italic => Kid::El(Element::new("em", "").kids(inline(inner, called))),
            Piece::Emoji => emo(a, whole, chat).map_or_else(|| Kid::Text(whole.into()), Kid::El),
            Piece::Name => {
                // Two may be called the same but for the capitals.
                let same = |n: &String| n.to_lowercase() == whole[1..].to_lowercase();
                let found = names.iter().position(|n| *n == whole[1..]).or_else(|| names.iter().position(same));
                let u = found.map_or_else(|| ME.into(), |i| ids[i].clone());
                if u.is_empty() {
                    out.push(Kid::El(span("at").cls_if(r.start == 0, "st").kid(whole)));
                    continue;
                }
                let me = &*u == ME;
                let room = a.room(chat).is_some().then(|| chat.clone());
                Kid::El(
                    button("at")
                        .cls_if(!me, "other")
                        .cls_if(r.start == 0, "st")
                        .kid(whole)
                        .click(move |a, c| open_person(a, c, &u, room.as_ref(), Open::default())),
                )
            }
            Piece::Link => {
                let url = whole.to_owned();
                Kid::El(button("url").kid(whole).click(move |a, c| a.follow(c, &url)))
            }
        });
    }
    out
}

pub fn text(text: &str, edited: bool, called: &Called) -> El<App> {
    let mut e = div("txt").attr("data-pick", "");
    for b in format::blocks(text) {
        e = match b {
            Block::Code(c) => e.kid(span("pre").kid(c)),
            Block::QuotedCode(l) => e.kid(span("q").kid(span("pre").kid(l.join("\n")))),
            Block::Quote(q) => e.kid(span("q").kids(inline(q, called))),
            Block::Lines(l) => e.kids(inline(l, called)),
        };
    }
    e.kid(edited.then(|| span("ed").kid(t!("(edited)"))))
}

// ---- files, pictures, clips and links ----

/// The ending of a name always shows, however long the rest is, so nothing can pretend to be another kind of file.
pub fn file_name(name: &str, class: &str) -> El<App> {
    let at = name.rfind('.').filter(|i| *i > 0).unwrap_or(name.len());
    div(format!("fn b5 {class}")).attr("title", name).kid(span("el").kid(&name[..at])).kid(span("").kid(&name[at..]))
}

fn ending(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

/// Only these ever open. Pictures, sound and video open inside Warble, and documents in your usual app. Warble also
/// takes in notices about its updates, which only its maintainer can sign. Anything else can only be saved.
pub fn opens(name: &str) -> bool {
    matches!(
        ending(name).as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "mp3"
            | "ogg"
            | "wav"
            | "flac"
            | "m4a"
            | "mp4"
            | "webm"
            | "mov"
            | "pdf"
            | "txt"
            | "warble-notice"
    )
}

/// Whether a file is a picture or a video, going by its name.
pub fn has_picture(name: &str) -> bool {
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "mp4", "webm", "mov", "mkv"].contains(&&*ending(name))
}

pub fn file_icon(name: &str) -> &'static str {
    match ending(name).as_str() {
        "zip" | "7z" | "rar" | "gz" => "file-archive",
        "pdf" | "txt" => "file-text",
        _ => "file",
    }
}

/// How large a picture shows in the chat.
pub fn shown((w, h): (u32, u32)) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let k = (432.0 / w).min(324.0 / h).min(1.0);
    let wide = (w * k).round().max(48.0);
    // One that is very narrow or very flat is cut off, so that it never fills the chat or shrinks to a line.
    (wide, (w / h).clamp(wide / 324.0, wide / 48.0))
}

/// Starts a file in the chat, or lets it wait.
fn turn(chat: &Id, m: &Msg, n: usize, on: bool) -> impl Fn(&mut App, &mut Cx) + 'static {
    let (c, m) = (chat.clone(), m.id.clone());
    move |a, cx| {
        a.play(&c, &m, n, on);
        // The space bar goes on with it.
        cx.focus(format!("play {m} {n}"));
    }
}

/// How far something is that plays, how long it is, and a way to go on somewhere else.
fn progress(p: &Play, length: f64, m: &Msg, n: usize) -> [El<App>; 2] {
    let (m, whole) = (m.id.clone(), (length * 10.0).max(1.0) as f32);
    let at = p.at.clamp(0.0, length.max(0.0));
    [
        slide((at * 10.0) as f32, (0.0, whole), t!("Position"), move |a, to| a.seek(&m, n, f64::from(to) / 10.0))
            .css("--thin:1;flex:1;min-width:0;width:auto"),
        span("xs num").css("flex:none").kid(format!("{} / {}", when::length(at), when::length(length))),
    ]
}

/// What lies over a clip that plays: the button to pause it, how far it is, and how long.
fn playing(p: &Play, length: f64, chat: &Id, m: &Msg, n: usize) -> El<App> {
    let (icon, label) = if p.paused { ("play", t!("Play")) } else { ("pause", t!("Pause")) };
    div("vid show")
        .css("position:absolute;inset:0;background:none;border-radius:0;aspect-ratio:auto;height:100%")
        .click(turn(chat, m, n, p.paused))
        .kid(
            div("ov bt")
                .kid(
                    button("vb")
                        .attr("id", format!("play {} {n}", m.id))
                        .label(label)
                        .click(turn(chat, m, n, p.paused))
                        .kid(ic(icon, 16.0)),
                )
                .kids(progress(p, length, m, n)),
        )
}

fn play_button(label: String, on: impl Fn(&mut App, &mut Cx) + 'static) -> El<App> {
    button("play").label(label).click(on).kid(ic("play", 22.0))
}

fn attachment(a: &App, m: &Msg, chat: &Id, n: usize) -> El<App> {
    // What keeps its shape needs a box around it, or it stays as tall as it would be with enough room.
    let whole = |e: El<App>| div("").css("width:100%").kid(e);
    let at = (chat.clone(), m.id.clone(), n);
    let e = match &m.files[n] {
        Att::Picture(f) => whole(picture(a, m, chat, n, f)),
        Att::Clip(f) => whole(clip(a, m, chat, n, f)),
        Att::Link(l) => link(a, m, chat, n, l),
        Att::Ask(q) => bots::question(a, m, chat, n, q),
        Att::File(f) => return file(a, m, chat, n, f),
    };
    e.on(On::Soon, move |a, c| a.close_by(at.clone(), c.value > 0.0))
}

/// How far a download is, for everyone who can't see it turn.
fn coming(f: &File, part: f32) -> El<App> {
    span("spin")
        .role("progressbar")
        .label(t!("Downloading {name}", name = f.name))
        .attr("aria-valuenow", format!("{:.0}", (part * 100.0).floor()))
}

/// What stands in for a picture that isn't on this PC: how large it is, and whether it can come.
pub fn missing(a: &App, f: &File) -> El<App> {
    let (icon, words) = match &f.have {
        Have::Coming(who, part) => (coming(f, *part), t!("Downloading from {name}", name = a.name(who))),
        Have::Nowhere => {
            (span("").kid(ic("clock", 16.0)), t!("{size}, not available right now", size = when::size(f.size)))
        }
        Have::There => (span("").kid(ic("download", 16.0)), when::size(f.size)),
        Have::Here | Have::Saved => match f.shut {
            Some(Shut::Huge) => (
                span("").kid(ic("image", 16.0)),
                t!("Very large picture, {size}. Click to show it.", size = when::size(f.size)),
            ),
            Some(Shut::Broken) => {
                (span("").kid(ic("download", 16.0)), t!("Warble can’t show this picture. Click to save it."))
            }
            // It is only being opened.
            None => return span("spin"),
        },
    };
    span("away").kid(icon).kid(words)
}

fn picture(a: &App, m: &Msg, chat: &Id, n: usize, f: &File) -> El<App> {
    let (w, ratio) = shown(f.shape.unwrap_or((360, 203)));
    let (c1, m1, c2, m2) = (chat.clone(), m.id.clone(), chat.clone(), m.id.clone());
    let e = button("img").css(format!("width:{w}px;max-width:100%;aspect-ratio:{ratio}"));
    if !f.can_show() {
        let coming = matches!(f.have, Have::Coming(..));
        let broken = f.shut == Some(Shut::Broken);
        let on = move |a: &mut App, _: &mut Cx| {
            if broken { a.save_file(&c1, &m1, n) } else { a.get_file(&c1, &m1, n) }
        };
        let e = if coming { e } else { e.click(on) };
        let l = match f.have {
            Have::Coming(..) => f.name.clone(),
            Have::Nowhere => {
                format!("{}, {}", f.name, t!("{size}, not available right now", size = when::size(f.size)))
            }
            _ => match f.shut {
                Some(Shut::Huge) => t!("Show {name}", name = f.name),
                Some(Shut::Broken) => t!("Save {name}", name = f.name),
                None => t!("Download {name}", name = f.name),
            },
        };
        return e.label(l).kid(missing(a, f)).menu(move |a, c| {
            let (c, m, cx) = (c2.clone(), m2.clone(), c);
            let item = if coming {
                Item::new(t!("Stop download")).icon("x").on(move |a, _| a.stop_file(&c, &m, n))
            } else {
                Item::new(t!("Save as")).icon("download").on(move |a, _| a.save_file(&c, &m, n))
            };
            a.items(cx, vec![item], Open::default());
        });
    }
    let e = e
        .label(t!("Open {name}", name = f.name))
        .click(move |a, c| a.ask(c, Dlg::Image { chat: c1.clone(), msg: m1.clone(), at: n }))
        .menu(move |a, c| {
            let open = Dlg::Image { chat: c2.clone(), msg: m2.clone(), at: n };
            let (c3, m3, c4, m4) = (c2.clone(), m2.clone(), c2.clone(), m2.clone());
            let items = vec![
                Item::new(t!("Open")).icon("maximize-2").on(move |a, c| a.ask(c, open.clone())),
                Item::new(t!("Copy image")).icon("copy").on(move |a, _| a.copy_picture(&c3, &m3, n)),
                Item::new(t!("Save as")).icon("download").on(move |a, _| a.save_file(&c4, &m4, n)),
            ];
            a.items(c, items, Open::default());
        });
    match &f.picture {
        Some(p) => e.kid(still(p, "scene")),
        None => e.kid(span("spin")),
    }
}

fn clip(a: &App, m: &Msg, chat: &Id, n: usize, f: &File) -> El<App> {
    let play = a.playing.get(&(m.id.clone(), n));
    let on = play.is_some_and(|p| !p.paused);
    let (w, ratio) = f.shape.map_or((432.0, 16.0 / 9.0), shown);
    let (c1, m1) = (chat.clone(), m.id.clone());
    let e = div("img clip").css(format!("width:{w}px;max-width:100%;aspect-ratio:{ratio}")).menu(move |a, c| {
        let (c3, m3, c4, m4) = (c1.clone(), m1.clone(), c1.clone(), m1.clone());
        let items = vec![
            Item::new(if on { t!("Pause") } else { t!("Play") })
                .icon(if on { "pause" } else { "play" })
                .on(move |a, _| a.play(&c3, &m3, n, !on)),
            Item::new(t!("Save as")).icon("download").on(move |a, _| a.save_file(&c4, &m4, n)),
        ];
        a.items(c, items, Open::default());
    });
    let e = match (play.and_then(|p| p.video.clone()), &f.picture) {
        (Some(v), _) => e.kid(div("scene").body(Body::Video { of: v, cover: true })),
        (None, Some(p)) => e.kid(still(p, "scene")),
        _ => e,
    };
    let length = f.length.unwrap_or_default();
    let e = match play {
        Some(p) => e.kid(playing(p, length, chat, m, n)),
        None => e
            .kid(play_button(t!("Play {name}", name = f.name), turn(chat, m, n, true)))
            .kid(f.length.map(|l| span("dur num").kid(when::length(l)))),
    };
    let (c, id) = (chat.clone(), m.id.clone());
    e.kid(
        button("vb save")
            .label(t!("Save {name}", name = f.name))
            .tip(t!("Save as"))
            .click(move |a, _| a.save_file(&c, &id, n))
            .kid(ic("download", 16.0)),
    )
}

fn link(a: &App, m: &Msg, chat: &Id, n: usize, l: &Link) -> El<App> {
    let web = {
        let url = l.url.clone();
        move |a: &mut App, c: &mut Cx| a.browse(c, &url)
    };
    if !l.plays {
        return div("lkc")
            .css("width:400px")
            .kid(match &l.still {
                Some(s) => Some(still(s, "").css("aspect-ratio:16/9")),
                // It keeps its place while it isn't open, or everything would move.
                None => l.pictured.then(|| div("").css("aspect-ratio:16/9")),
            })
            .kid(
                div("cap")
                    .kid(div("xs t3").kid(l.site.clone()))
                    .kid(button("b6").css("text-align:left").kid(l.title.clone()).click(web))
                    .kid((!l.text.is_empty()).then(|| div("t2 sm").css("margin-top:2px").kid(l.text.clone()))),
            );
    }
    let key = (m.id.clone(), n);
    let tube = a.tube.as_ref().filter(|t| t.key == key);
    let play = a.playing.get(&key);
    let screen = div("").css("position:relative;aspect-ratio:16/9;background:#0e0e0d");
    let screen = match (play.and_then(|p| p.video.clone()), &l.still) {
        (Some(v), _) => screen.kid(div("scene").body(Body::Video { of: v, cover: true })),
        (None, Some(p)) => screen.kid(still(p, "scene")),
        _ => screen,
    };
    let length = l.length.unwrap_or_default();
    let screen = match (tube, play) {
        // The player of the site goes over the picture. Until it has something to show, a circle turns.
        (Some(t), _) => screen
            .kid((!t.ready).then(|| div("play").kid(span("spin"))))
            .kid((!t.full).then(|| div("").css("position:absolute;inset:0").body(Body::Hole("tube".into())))),
        (None, Some(p)) => screen.kid(playing(p, length, chat, m, n)),
        _ => screen
            .kid(play_button(t!("Play {name}", name = l.title), turn(chat, m, n, true)))
            .kid(l.length.map(|l| span("dur num").kid(when::length(l)))),
    };
    let end = tube.map(|_| button("lk").css("flex:none").kid(t!("Stop")).click(turn(chat, m, n, false)));
    div("lkc").kid(screen).kid(
        div("cap").kid(div("b6").kid(l.title.clone())).kid(
            div("row t3 sm")
                .css("justify-content:space-between;gap:14px")
                .kid(span("el f1").kid(l.text.clone()))
                .kid(end)
                .kid(
                    button("lk row")
                        .css("gap:5px;flex:none")
                        .kid(t!("Watch on {site}", site = l.site))
                        .kid(ic("external-link", 14.0))
                        .click(web),
                ),
        ),
    )
}

fn file(a: &App, m: &Msg, chat: &Id, n: usize, f: &File) -> El<App> {
    let here = matches!(f.have, Have::Here | Have::Saved);
    let saved = f.have == Have::Saved;
    let can = opens(&f.name);
    let act = |what: fn(&mut App, &Id, &Id, usize)| {
        let (c, m) = (chat.clone(), m.id.clone());
        move |a: &mut App, _: &mut Cx| what(a, &c, &m, n)
    };
    let size = when::size(f.size);
    let line = match &f.have {
        // A big one takes long enough to wonder how far it is.
        Have::Coming(who, part) if f.size > 25_000_000 => {
            let part = format!("{:.0}", (part * 100.0).floor());
            t!("Downloading from {name}, {part}%", name = a.name(who), part = part)
        }
        Have::Coming(who, _) => t!("Downloading from {name}", name = a.name(who)),
        Have::Nowhere => t!("{size}, not available right now", size = size),
        _ => f.length.map_or(size.clone(), |l| format!("{}, {size}", when::length(l))),
    };
    let play = a.playing.get(&(m.id.clone(), n));
    let end = match &f.have {
        Have::Coming(_, part) => coming(f, *part).css("margin:6px"),
        Have::Nowhere => span("t3")
            .css("padding:6px")
            .tip(t!("Downloads automatically when someone who has it is online"))
            .kid(ic("clock", 16.0)),
        Have::There => {
            ib("download", t!("Download")).label(t!("Download {name}", name = f.name)).click(act(App::get_file))
        }
        _ if can && f.length.is_none() => {
            btn("s", t!("Open")).label(t!("Open {name}", name = f.name)).click(act(App::open_file))
        }
        Have::Saved => {
            btn("s", t!("Show in folder")).label(t!("Show {name} in folder", name = f.name)).click(act(App::show_file))
        }
        Have::Here => btn("s", t!("Save")).label(t!("Save {name}", name = f.name)).click(act(App::save_file)),
    };
    let e = div("file")
        .kid(match (f.length, play.is_some_and(|p| !p.paused)) {
            (Some(_), true) => ib("pause", t!("Pause")).click(turn(chat, m, n, false)),
            (Some(_), false) => ib("play", t!("Play")).click(turn(chat, m, n, true)),
            _ => span("t2").kid(ic_w(file_icon(&f.name), 22.0, 1.5)),
        })
        .kid(div("f1").kid(file_name(&f.name, "")).kid(match (play, f.length) {
            (Some(p), Some(l)) => div("row t3").css("gap:10px").kids(progress(p, l, m, n)),
            _ => div("xs t3").kid(line),
        }))
        .kid(end);
    let coming = matches!(f.have, Have::Coming(..));
    if !here && !coming {
        return e;
    }
    let (c, m) = (chat.clone(), m.id.clone());
    e.menu(move |a, cx| {
        let act = |what: fn(&mut App, &Id, &Id, usize)| {
            let (c, m) = (c.clone(), m.clone());
            move |a: &mut App, _: &mut Cx| what(a, &c, &m, n)
        };
        let mut items = Vec::new();
        if coming {
            items.push(Item::new(t!("Stop download")).icon("x").on(act(App::stop_file)));
            a.items(cx, items, Open::default());
            return;
        }
        if can {
            items.push(Item::new(t!("Open")).icon("external-link").on(act(App::open_file)));
        }
        items.push(Item::new(t!("Save as")).icon("download").on(act(App::save_file)));
        if saved {
            items.push(Item::new(t!("Show in folder")).icon("folder-open").on(act(App::show_file)));
        }
        a.items(cx, items, Open::default());
    })
}

// ---- one message ----

/// What a message is waiting for.
fn waits_for(a: &App, w: &Wait) -> String {
    match w {
        Wait::Net => t!("Waiting for your connection"),
        Wait::Versions => t!("Waiting until everyone here has updated Warble"),
        Wait::Until(ms) => {
            t!("Your clock was wrong, so others can’t see this until {date}", date = when::day_ahead(*ms, a.clock))
        }
        Wait::Never => t!("Not sent"),
        Wait::Slowed => t!("Still on its way"),
        // Someone is there, so it only takes its time, as through a slow relay.
        _ if a.waits(&a.cur).is_none() => t!("Still on its way"),
        Wait::Anyone => t!("Waiting for someone to come online"),
        Wait::Person(u) if a.person(u).asked => t!("Waiting for {name} to accept", name = a.name(u)),
        Wait::Person(u) => t!("Waiting for {name} to come online", name = a.name(u)),
    }
}

/// Says that once under the last of a run, and fades away when someone has it.
fn waits(a: &App, m: &Msg, w: &Wait) -> El<App> {
    let e = div("row xs t3 mw")
        .cls_if(a.clock - m.at < 60_000, "soon")
        .cls_if(m.got, "got")
        .kid(ic(if *w == Wait::Never { "triangle-alert" } else { "clock" }, 12.0))
        .kid(span("el").kid(waits_for(a, w)));
    match w {
        Wait::Anyone => e.tip(t!("Only you have it until then")),
        // Out of the room, or with someone who is blocked, the reason is plain to see already.
        Wait::Never if a.room(&a.cur).is_some_and(|r| r.out.is_none()) => {
            e.tip(t!("You weren’t in the room when you wrote this"))
        }
        _ => e,
    }
}

fn message_menu(a: &App, m: &Msg, chat: &Id) -> Vec<Item> {
    let (text, id) = (m.text.clone(), m.id.clone());
    let copy = Item::new(t!("Copy text")).icon("copy").on(move |a, c| {
        c.copy(text.clone());
        a.toast(t!("Text copied")).icon = Some("check");
    });
    if a.is_closed(chat) {
        return vec![copy];
    }
    let (c1, m1, c2, m2, c3, m3) = (chat.clone(), id.clone(), chat.clone(), id.clone(), chat.clone(), id.clone());
    let mut out = vec![
        Item::new(t!("Reply")).icon("reply").on(move |a, c| a.reply(c, &c1, &m1)),
        Item::new(t!("React")).icon("smile").stay().on(move |a, _| {
            let to = EmojiFor::Message(c2.clone(), m2.clone());
            a.menus += 1;
            if let Some(m) = &mut a.menu {
                m.what = Popup::Emoji { find: String::new(), to };
                (m.width, m.label, m.serial) = (Some(324.0), t!("Emoji"), a.menus);
                m.sub.clear();
            }
        }),
    ];
    if !m.text.is_empty() {
        out.push(copy);
    }
    let me = &*m.who == ME;
    if me && !m.text.is_empty() {
        out.push(Item::new(t!("Edit")).icon("pencil").on(move |a, c| a.edit_message(c, &c3, &m3)));
    }
    if me || a.admin(chat) {
        let (c, m) = (chat.clone(), id);
        out.push(Item::sep());
        out.push(
            Item::new(t!("Delete for everyone"))
                .icon("trash-2")
                .danger()
                .on(move |a, cx| a.ask(cx, Dlg::DeleteMessage { chat: c.clone(), msg: m.clone() })),
        );
    }
    out
}

fn pick_emoji(a: &mut App, c: &Cx, to: EmojiFor, o: Open) {
    let what = Popup::Emoji { find: String::new(), to };
    a.open_named(c, what, Open { width: Some(324.0), ..o }, t!("Emoji"));
}

pub fn message(m: &Msg, called: &Called, first: bool, last: bool) -> Option<El<App>> {
    let (a, chat) = (called.a, called.chat);
    if a.person(&m.who).blocked {
        return None;
    }
    let me = &*m.who == ME;
    let conv = a.chat(chat)?;
    let room = a.room(chat).is_some().then(|| chat.clone());
    let gone = a.is_closed(chat);
    let re = m.re.as_ref().and_then(|r| conv.answered(r));
    let to_me = !me && (called.is_me(&m.text) || re.is_some_and(|r| &*r.who == ME));
    let (c, id, of) = (chat.clone(), m.id.clone(), m.id.clone());
    let outer = Element::new("article", "m")
        .key(m.id.clone())
        .attr("id", format!("m-{}", m.id))
        .attr("data-hold", "")
        .attr("tabindex", "0")
        .attr("data-roam", "")
        .cls_if(first, "first")
        .cls_if(to_me, "men")
        .cls_if(a.hit.as_ref().is_some_and(|(h, _)| *h == m.id), "hit")
        .cls_if(re.is_some(), "hasrp")
        .cls_if(a.hover.as_ref() == Some(&m.id), "hov")
        .menu(move |a, cx| {
            let Some(m) = a.chat(&c).and_then(|x| x.msg(&id)).cloned() else { return };
            let items = message_menu(a, &m, &c);
            a.items(cx, items, Open::default());
        })
        .on(On::Near, move |a, c| {
            if c.value > 0.0 {
                a.away.remove(&of);
            } else {
                a.away.insert(of.clone(), c.rect.h);
            }
        });
    // All that counts of one that is far away is the room it takes, and how it stands to the next one.
    let wanted = a.hit.as_ref().is_some_and(|(h, _)| *h == m.id) || conv.edit.as_ref().is_some_and(|(i, _)| *i == m.id);
    if let Some(h) = a.away.get(&m.id).filter(|_| !wanted) {
        let marks = (!m.reactions.is_empty()).then(|| div("rx").css("display:none"));
        return Some(outer.far().css(format!("height:{h}px")).kid(marks));
    }
    let name = |u: &str| room.as_ref().map_or_else(|| a.name(u), |r| a.name_in(u, r));
    let editing = conv.edit.as_ref().filter(|(i, _)| *i == m.id).map(|(_, t)| t);
    let person = |u: &Id| {
        let (u, r) = (u.clone(), room.clone());
        move |a: &mut App, c: &mut Cx| open_person(a, c, &u, r.as_ref(), Open::default())
    };

    let gutter = div("gut").kid(if first {
        button("")
            .label(name(&m.who))
            .css("border-radius:50%;display:block")
            .kid(face_in(a, &m.who, chat, 28.0))
            .click(person(&m.who))
    } else {
        let soon = a.clock - m.at < 60_000;
        Element::new("time", "").kid(if soon { String::new() } else { when::short(m.at) })
    });

    let mut inner = div("f1");
    if let Some(r) = re {
        let (c, id) = (chat.clone(), r.id.clone());
        inner = inner.kid(
            button("rp")
                .key("re")
                .label(t!("Jump to the message"))
                .kid(face_in(a, &r.who, chat, 16.0))
                .kid(span("b5 el by").kid(name(&r.who)))
                .kid(span("el").kid(format::line(r)))
                .click(move |a, cx| a.jump(cx, &c, &id)),
        );
    } else if let Some(id) = m.re.clone() {
        let c = chat.clone();
        inner = inner.kid(if conv.more {
            button("rp")
                .key("re")
                .label(t!("Jump to the message"))
                .kid(span("el").kid(t!("An earlier message")))
                .click(move |a, cx| a.jump(cx, &c, &id))
        } else {
            // It was deleted, or it is from before you came.
            div("rp").key("re").kid(span("el").kid(t!("The original message isn’t here")))
        });
    }
    if first {
        inner = inner.kid(
            div("who")
                .key("who")
                .kid(button("el").kid(name(&m.who)).click(person(&m.who)))
                .kid(new_tag(a, &m.who))
                .kid(bot_tag(a, &m.who, false))
                .kid(Element::new("time", "").kid(a.said(m.at))),
        );
    }
    if let Some(t) = editing {
        inner = inner.kid(edit_box(a, t, chat).key("edit"));
    } else if !m.text.is_empty() {
        // The text goes over about this many letters of a line.
        let wide = ((a.size.0 - 330.0).clamp(240.0, 690.0) / 7.0) as usize;
        let short = format::start(&m.text, wide);
        let whole = a.unfolded.contains(&m.id);
        let shows = short.as_ref().filter(|_| !whole).unwrap_or(&m.text);
        inner = inner.kid(text(shows, m.edited, called).key("text")).kid(short.is_some().then(|| {
            let id = m.id.clone();
            button("lk")
                .key("fold")
                .css("display:block;margin-top:2px")
                .attr("aria-expanded", whole.to_string())
                .kid(if whole { t!("Show less") } else { t!("Show more") })
                .click(move |a, cx| {
                    let place = format!("m-{id}");
                    if a.unfolded.remove(&id) {
                        cx.ask(Ask::Show(place));
                    } else {
                        a.unfolded.insert(id.clone());
                        cx.ask(Ask::Stay(place));
                    }
                })
        }));
    }
    if !m.files.is_empty() {
        inner = inner.kid(div("att").key("files").kids((0..m.files.len()).map(|n| attachment(a, m, chat, n))));
    }
    if let Some(there) = m.held {
        let who = a.with(chat).map(|u| a.name(&u)).unwrap_or_default();
        inner = inner.kid(
            div("row xs t3")
                .key("held")
                .css("gap:5px;margin-top:1px")
                .kid(ic(if there { "check" } else { "lock" }, 12.0))
                .kid(if there { t!("Delivered") } else { t!("Held by {name}’s bot", name = who) }),
        );
    }
    if let (Some(w), true) = (&m.wait, last) {
        inner = inner.kid(waits(a, m, w).key("wait"));
    }
    if !m.reactions.is_empty() {
        let (c, id) = (chat.clone(), m.id.clone());
        let add = (!gone).then(|| {
            button("add").label(t!("Add a reaction")).kid(ic("smile", 16.0)).click(move |a, cx| {
                pick_emoji(a, cx, EmojiFor::Message(c.clone(), id.clone()), Open { right: true, ..Open::default() });
            })
        });
        inner = inner.kid(
            div("rx")
                .key("rx")
                .kids(m.reactions.iter().map(|(e, us)| {
                    let mine = us.iter().any(|u| &**u == ME);
                    let l: Vec<String> = us.iter().map(|u| if &**u == ME { t!("You") } else { name(u) }).collect();
                    let (c, id, e2) = (chat.clone(), m.id.clone(), e.clone());
                    button(if mine { "me" } else { "" })
                        .key(e.clone())
                        .attr("aria-pressed", mine.to_string())
                        .disabled(gone)
                        .tip(who(&l))
                        .kid(emo(a, e, chat).unwrap_or_else(|| span("").css("font-size:15px").kid(e.clone())))
                        .kid(span("num").kid(us.len().to_string()))
                        .click(move |a, _| a.react(&c, &id, &e2))
                }))
                .kid(add),
        );
    }

    let bar = (editing.is_none() && !gone).then(|| {
        let quick = ["👍", "😂"].map(|e| {
            let (c, id) = (chat.clone(), m.id.clone());
            button("ib")
                .label(t!("React {emoji}", emoji = e))
                .css("font-size:15px")
                .kid(e)
                .click(move |a, _| a.react(&c, &id, e))
        });
        let (c1, m1, c2, m2, c3, m3, c4, m4) = (
            chat.clone(),
            m.id.clone(),
            chat.clone(),
            m.id.clone(),
            chat.clone(),
            m.id.clone(),
            chat.clone(),
            m.id.clone(),
        );
        let right = Open { right: true, ..Open::default() };
        div("mbar")
            .key("bar")
            .attr("data-keep-focus", "")
            .kids(quick)
            .kid(ib("smile", t!("React")).attr("data-react", "1").click(move |a, c| {
                pick_emoji(a, c, EmojiFor::Message(c1.clone(), m1.clone()), right);
            }))
            .kid(ib("reply", t!("Reply")).click(move |a, c| a.reply(c, &c2, &m2)))
            .kid(
                (me && !m.text.is_empty())
                    .then(|| ib("pencil", t!("Edit")).click(move |a, c| a.edit_message(c, &c3, &m3))),
            )
            .kid(ib("ellipsis", t!("More")).attr("aria-haspopup", "menu").click(move |a, c| {
                let Some(m) = a.chat(&c4).and_then(|x| x.msg(&m4)).cloned() else { return };
                let items = message_menu(a, &m, &c4);
                a.items(c, items, right);
            }))
    });

    Some(outer.label(spoken(a, m, name(&m.who), re.map(|r| name(&r.who)))).kid(gutter).kid(inner).kid(bar))
}

/// A message as a screen reader says it, with what others see around the words.
fn spoken(a: &App, m: &Msg, who: String, re: Option<String>) -> String {
    let mut all = vec![who, when::short(m.at)];
    all.extend(re.map(|r| t!("in reply to {name}", name = r)));
    let mut said = format!("{}: {}", all.join(", "), format::aloud(m));
    let mut add = |s: String| {
        said.push_str(", ");
        said.push_str(&s);
    };
    if !m.text.trim().is_empty() && !m.files.is_empty() {
        add(format::files(m));
    }
    let have = m.files.iter().filter_map(|f| match f {
        Att::File(f) | Att::Picture(f) | Att::Clip(f) => Some(&f.have),
        _ => None,
    });
    let (mut coming, mut gone) = (false, false);
    have.for_each(|h| (coming, gone) = (coming || matches!(h, Have::Coming(..)), gone || *h == Have::Nowhere));
    if coming {
        add(t!("downloading"));
    }
    if gone {
        add(t!("not available right now"));
    }
    if m.edited {
        add(t!("edited"));
    }
    for (e, who) in &m.reactions {
        add(format!("{} {}", emoji::spoken(e), who.len()));
    }
    if let Some(w) = m.wait.as_ref().filter(|_| !m.got) {
        add(waits_for(a, w));
    }
    said
}

/// The menu of a box for messages. For a word that may be misspelled, it offers what may have been meant.
fn box_menu(a: &mut App, c: &mut Cx, id: &'static str, text: &str) {
    let names = names_in(a, &a.cur);
    let put = move |c: &mut Cx, r: std::ops::Range<usize>, new: &str| {
        c.focus(id);
        c.ask(Ask::Select(id.into(), r));
        c.ask(Ask::Type(new.to_owned()));
    };
    let mut items = vec![];
    let at = c.letter.filter(|_| a.prefs.spelling);
    let word = at.and_then(|at| format::words(text, &names).into_iter().find(|r| (r.start..=r.end).contains(&at)));
    if let Some(r) = word
        && let Some(Some(hints)) = a.spelled.get(&text[r.clone()])
    {
        for h in hints {
            let (r, h2) = (r.clone(), h.clone());
            items.push(Item::new(h).on(move |_, c| put(c, r.clone(), &h2)));
        }
        let word = text[r].to_owned();
        items.push(Item::new(t!("Add to dictionary")).on(move |a, c| {
            a.spelled.insert(word.clone(), None);
            a.send(Cmd::AddWord(word.clone()));
            c.focus(id);
        }));
        items.push(Item::sep());
    }
    let (sel, all) = (c.sel.clone(), 0..text.len());
    if let Some(s) = text.get(sel.clone()).filter(|s| !s.is_empty()) {
        let (s1, s2) = (s.to_owned(), s.to_owned());
        items.push(Item::new(t!("Cut")).key("Ctrl+X").on(move |_, c| {
            c.copy(s1.clone());
            put(c, sel.clone(), "");
        }));
        items.push(Item::new(t!("Copy")).key("Ctrl+C").on(move |_, c| {
            c.copy(s2.clone());
            c.focus(id);
        }));
    }
    items.push(Item::new(t!("Paste")).key("Ctrl+V").on(move |_, c| {
        c.focus(id);
        c.ask(Ask::Paste);
    }));
    if !text.is_empty() {
        items.push(Item::new(t!("Select all")).key("Ctrl+A").on(move |_, c| {
            c.focus(id);
            c.ask(Ask::Select(id.into(), all.clone()));
        }));
    }
    a.items(c, items, Open::default());
}

fn edit_box(a: &App, text: &str, chat: &Id) -> El<App> {
    let marks = ink(a, text, &names_in(a, chat), text.len());
    let t2 = text.to_owned();
    div("cmp")
        .css("margin:4px 0 6px;border-radius:var(--r3)")
        .kid(
            textarea("", text, "")
                .attr("id", "edit")
                .label(t!("Edit message"))
                .css("padding:9px 13px")
                .field(|f| (f.ink, f.max) = (marks, Some(LONGEST)))
                .menu(move |a, c| box_menu(a, c, "edit", &t2))
                .on(On::Input, |a, c| {
                    let chat = a.cur.clone();
                    if let Some((_, t)) = &mut a.chat_mut(&chat).edit {
                        t.clone_from(&c.text);
                    }
                })
                .on(On::Key, |a, c| a.edit_key(c)),
        )
        .kid(
            div("row")
                .css("gap:6px;padding:0 8px 8px;justify-content:flex-end")
                .kid(btn("s g", t!("Cancel")).click(|a, c| a.stop_edit(c)))
                .kid(btn("s p", t!("Save")).click(|a, c| a.save_edit(c))),
        )
}

/// The picker for emoji. The room's own come first.
pub fn emojis(a: &App, find: &str, to: &EmojiFor) -> El<App> {
    let q = find.trim().to_lowercase();
    let chat = match to {
        EmojiFor::Message(c, _) | EmojiFor::Draft(c) => c,
    };
    let to = Rc::new(to.clone());
    let one = |e: &str, l: String, show: El<App>, css: &str| {
        let (to, e2) = (to.clone(), e.to_owned());
        show.key(e.to_owned())
            .label(emoji::spoken(e))
            .tip(format!(":{l}:"))
            .css(css)
            .attr("data-keep-focus", "")
            .click(move |a, c| a.pick_emoji(c, &to, &e2))
    };
    let grid = |l: &[&str]| {
        div("row").css("flex-wrap:wrap").kids(
            l.iter().map(|e| one(e, emoji::name(e), button("ib").kid(*e), "width:37px;height:36px;font-size:20px")),
        )
    };
    let head = |t: String| div("mh").css("padding-left:4px").kid(t);
    let own: Vec<El<App>> = a
        .room(chat)
        .map(|r| r.emoji.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|e| e.name.contains(&q))
        .map(|e| {
            one(
                &format!(":{}:", e.name),
                e.name.clone(),
                button("ib").kid(own_emoji(&e.name, &e.picture)),
                "width:37px;height:36px",
            )
        })
        .collect();
    let any = !own.is_empty();
    // Enter takes the first one that was found.
    let mut first = a
        .room(chat)
        .and_then(|r| r.emoji.iter().find(|e| !q.is_empty() && e.name.contains(&q)))
        .map(|e| format!(":{}:", e.name));
    let list = div("sc").css("height:252px;margin-top:4px").attr("id", "emoji-list").attr("data-grid", "");
    let mut list = list.on(On::Scroll, |a, c| {
        c.same = c.scroll.y >= 300.0;
        if !c.same {
            a.emoji_rows += 1;
        }
    });
    if any {
        list = list.kid(head(t!("This room"))).kid(div("row").css("flex-wrap:wrap").kids(own));
    }
    if q.is_empty() {
        list = list.kid(head(t!("Used often"))).kid(grid(&a.often.iter().map(String::as_str).collect::<Vec<_>>()));
        // The rest is put in as you get there, because there are almost two thousand.
        let mut room = 150 * (a.emoji_rows + 1);
        for (name, l) in a.emoji_groups() {
            if room == 0 {
                break;
            }
            let n = l.len().min(room);
            room -= n;
            list = list.kid(head(name)).kid(grid(&l[..n]));
        }
    } else {
        let found: Vec<&str> = emoji::find(&q, 80).iter().map(|e| e.as_str()).collect();
        first = first.or_else(|| found.first().map(|e| (*e).to_owned()));
        if !found.is_empty() {
            list = list.kid(head(t!("Emoji"))).kid(grid(&found));
        } else if !any {
            list = list.kid(div("t3 sm").css("padding:8px").kid(t!("No emoji by that name")));
        }
    }
    div("")
        .css("padding:3px")
        .kid(
            div("row in").css("height:32px;gap:8px;padding:0 9px").kid(ic("search", 14.0)).kid(
                super::tags::input("", find, t!("Find an emoji"))
                    .attr("id", "find-emoji")
                    .attr("data-first", "")
                    .label(t!("Find an emoji"))
                    .css("border:0;background:none;flex:1;min-width:0")
                    .on(On::Input, |a, c| {
                        if let Some(Popup::Emoji { find, .. }) = a.menu.as_mut().map(|m| &mut m.what) {
                            find.clone_from(&c.text);
                        }
                    })
                    .on(On::Key, move |a, c| {
                        if let (Some(Key::Enter), Some(e)) = (c.key(), &first) {
                            c.take();
                            a.pick_emoji(c, &to, e);
                        }
                    }),
            ),
        )
        .kid(list)
}

// ---- notices ----

/// Why someone at the door is there: a friend's invite, or coming back after being removed.
pub fn asks(a: &App, k: &crate::model::Knock, room: &str) -> String {
    match &k.back {
        Some((by, when)) if &**by == ME => t!("wants to come back. You removed them {when}.", when = when),
        Some((by, when)) => {
            t!("wants to come back. {name} removed them {when}.", name = a.name_in(by, room), when = when)
        }
        None if &*k.by == ME => t!("wants to join with your invite."),
        None => t!("wants to join with {name}’s invite.", name = a.name_in(&k.by, room)),
    }
}

/// Puts names in bold into a sentence, where it has them in braces.
pub fn bold(text: &str, names: &[(&str, String)]) -> Vec<Kid<App>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        let Some(j) = rest[i..].find('}') else { break };
        if i > 0 {
            out.push(Kid::Text(rest[..i].into()));
        }
        let key = &rest[i + 1..i + j];
        match names.iter().find(|(k, _)| k.trim_start_matches('=') == key) {
            Some((k, v)) if k.starts_with('=') => out.push(Kid::Text((*apart(v)).into())),
            Some((_, v)) => out.push(Kid::El(Element::new("b", "").kid(&*apart(v)))),
            None => {}
        }
        rest = &rest[i + j + 1..];
    }
    if !rest.is_empty() {
        out.push(Kid::Text(rest.into()));
    }
    out
}

/// Where it says that someone joined, the last time if they were gone in between.
fn last_came<'a>(msgs: &'a [Msg], who: &Id) -> Option<&'a Id> {
    let came = |m: &&Msg| matches!(&m.notice, Some(Notice::Joined { who: w, .. }) if w == who);
    msgs.iter().rfind(came).map(|m| &m.id)
}

/// Whether you came after someone else, and so have nothing earlier to share.
fn came_later(msgs: &[Msg], than: &Msg) -> bool {
    let me = |m: &Msg| matches!(&m.notice, Some(Notice::Joined { who, open: false, .. }) if &**who == ME);
    msgs.iter().any(|m| me(m) && m.at > than.at)
}

fn notice(a: &App, m: &Msg, chat: &Id, n: &Notice) -> El<App> {
    let lk = |l: String| button("lk").kid(l);
    let name = |u: &Id| a.name_in(u, chat);
    let (icon, words, more): (&'static str, Vec<Kid<App>>, Option<El<App>>) = match n {
        Notice::Joined { who, by, like, open } => {
            let mut words = if &**by == ME {
                bold(&t!("{who} joined with your invite."), &[("who", name(who))])
            } else {
                bold(&t!("{who} joined with {by}’s invite."), &[("who", name(who)), ("=by", name(by))])
            };
            if let Some(l) = like {
                words.push(Kid::Text(format!(" {}", t!("That name looks like {name}’s.", name = l)).into()));
            }
            let more = if *open {
                Some(
                    span("t3 row")
                        .css("gap:4px;display:inline-flex;vertical-align:bottom")
                        .kid(ic("check", 14.0))
                        .kid(t!("Can see earlier messages")),
                )
            } else if &**who != ME
                && a.room(chat).is_some_and(|r| r.history && r.out.is_none() && r.role(who).is_some())
                && a.chat(chat).is_some_and(|c| last_came(&c.msgs, who) == Some(&m.id) && !came_later(&c.msgs, m))
            {
                let (c, u, id) = (chat.clone(), who.clone(), m.id.clone());
                Some(lk(t!("Share earlier messages")).click(move |a, cx| {
                    a.ask(cx, Dlg::Unlock { room: c.clone(), who: u.clone(), msg: id.clone() });
                }))
            } else {
                None
            };
            ("user-plus", words, more)
        }
        Notice::BotAdded { who, by } => {
            ("bot", bold(&t!("{by} added {who} (bot)."), &[("by", name(by)), ("who", name(who))]), None)
        }
        Notice::DeviceAdded { who } => ("laptop", bold(&t!("{who} added a device."), &[("who", name(who))]), None),
        Notice::DeviceGone { who } => ("laptop", bold(&t!("{who} removed a device."), &[("who", name(who))]), None),
        Notice::Reset { who } if &**who == ME => {
            ("shield-alert", vec![Kid::Text(t!("You reset your identity.").into())], None)
        }
        Notice::Reset { who } => {
            let u = who.clone();
            (
                "shield-alert",
                bold(&t!("{who} reset their identity. Check it’s really them."), &[("who", name(who))]),
                Some(lk(t!("Verify")).click(move |a, c| a.ask(c, Dlg::verify(&u)))),
            )
        }
        Notice::Removed { who, by, cleared, link } => {
            let mut words = bold(&t!("{by} removed "), &[("by", name(by))]);
            for (i, u) in who.iter().enumerate() {
                if i > 0 {
                    let gap = if i + 1 == who.len() { t!(" and ") } else { ", ".to_owned() };
                    words.push(Kid::Text(gap.into()));
                }
                words.push(Kid::El(Element::new("b", "").kid(name(u))));
            }
            let mut end = String::new();
            if *cleared {
                end += &t!(" and cleared what they sent");
            }
            end += ".";
            // Once there is another one, nothing is left to do.
            let link = *link && !a.invites.get(chat).is_some_and(|l| l.iter().any(|i| &*i.by == ME));
            if link {
                end += &format!(" {}", t!("Your invite link stopped working."));
            }
            words.push(Kid::Text(end.into()));
            let c = chat.clone();
            let more = link.then(|| lk(t!("Make a new one")).click(move |a, cx| a.new_link(cx, &c)));
            ("user-minus", words, more)
        }
        Notice::Left { who } => ("log-out", bold(&t!("{who} left."), &[("who", name(who))]), None),
        Notice::Named { who, new, .. } if &**who == ME => {
            ("user", bold(&t!("You are now called {name}."), &[("name", new.clone())]), None)
        }
        Notice::Named { old, new, .. } => {
            ("user", bold(&t!("{old} is now called {name}."), &[("old", old.clone()), ("name", new.clone())]), None)
        }
        Notice::Owner { who } => ("crown", bold(&t!("{who} is now the owner."), &[("who", name(who))]), None),
        Notice::Overruled { who, by, role } => {
            let start = if *role {
                t!(
                    "{by} changed what {who} can do before hearing what someone else had changed. It doesn’t count any more."
                )
            } else {
                t!("{by} removed {who} before hearing what someone else had changed. It doesn’t count any more.")
            };
            let names: Vec<String> = who.iter().map(name).collect();
            ("triangle-alert", bold(&start, &[("by", name(by)), ("who", self::who(&names))]), None)
        }
        Notice::TwoWays { who } => {
            let text = t!("A device of {who} sent two different messages as one. Both are here, and it starts over.");
            ("triangle-alert", bold(&text, &[("who", name(who))]), None)
        }
        Notice::Newer { who } => {
            let words = if &**who == ME {
                vec![Kid::Text(t!("You sent something this version can’t show. Update to see it.").into())]
            } else {
                let text = t!("{who} sent something this version can’t show. Update to see it.");
                bold(&text, &[("who", name(who))])
            };
            ("download", words, None)
        }
        Notice::Call { who, length } => (
            "phone",
            vec![Kid::Text(t!("Call with {name}, {time}", name = a.name(who), time = when::lasted(*length)).into())],
            None,
        ),
        Notice::Called { who } => ("phone", bold(&t!("You called {who}."), &[("who", name(who))]), None),
        Notice::TurnedDown { who } => {
            let u = who.clone();
            let more =
                (a.call.is_none() && a.up(who)).then(|| lk(t!("Call back")).click(move |a, c| a.ask_call(c, &u)));
            ("phone-missed", bold(&t!("You declined a call from {who}."), &[("who", name(who))]), more)
        }
        Notice::Missed { who, out } => {
            let words = if *out {
                bold(&t!("{who} didn’t answer."), &[("who", name(who))])
            } else {
                bold(&t!("Missed call from {who}."), &[("who", name(who))])
            };
            let u = who.clone();
            let more = (a.call.is_none() && a.up(who)).then(|| {
                lk(if *out { t!("Call again") } else { t!("Call back") }).click(move |a, c| a.ask_call(c, &u))
            });
            ("phone-missed", words, more)
        }
        Notice::Made { by } => {
            let words = if &**by == ME {
                vec![Kid::Text(t!("You made this room.").into())]
            } else {
                bold(&t!("{who} made this room."), &[("who", name(by))])
            };
            ("sparkles", words, None)
        }
    };
    Element::new("article", "sys")
        .key(m.id.clone())
        .attr("id", format!("m-{}", m.id))
        .attr("data-hold", "")
        .kid(span("gi").kid(ic(icon, 18.0)))
        .kid(
            span("f1")
                .kids(words)
                // Spaces, unlike a margin, stay behind when the link goes to the next line.
                .kid(
                    more.is_some()
                        .then(|| span("").attr("aria-hidden", "true").css("letter-spacing:2.5px").kid("\u{a0}")),
                )
                .kid(" ")
                .kid(more)
                // A time goes to the next line as a whole.
                .kid(span("xs t3 tm").kid(a.said(m.at).replace(' ', "\u{a0}"))),
        )
}

// ---- the whole chat ----

/// How much there can be above the end of a chat before the oldest of it goes again. It is far more than any window shows,
/// so what is left always fills it.
const FULL: f32 = 5000.0;

/// How far apart two messages can be and still belong together, in milliseconds.
const APART: i64 = 7 * 60_000;

fn hello(a: &App, u: &Id) -> El<App> {
    let name = a.name(u);
    let text = if a.person(u).asked {
        t!("Say hello. {name} gets it as a request, and can accept or delete it.", name = name)
    } else if a.is_bot(u) {
        t!("Say something to it, or type / to see what it can do.")
    } else {
        t!("Say hello. Only the two of you can read this.")
    };
    div("hello")
        .kid(face(a, u, 56.0))
        .kid(h1("serif").css("font-size:28px;line-height:36px;margin:16px 0 4px").kid(name))
        .kid(para("t2").kid(text))
}

fn fresh(a: &App, id: &Id) -> El<App> {
    let (r1, r2) = (id.clone(), id.clone());
    let name = a.room(id).map(|r| r.name.clone()).unwrap_or_default();
    div("hello")
        .kid(room_face(a, id, 56.0))
        .kid(
            h1("serif")
                .css("font-size:30px;line-height:38px;margin:16px 0 4px")
                .kid(t!("{name} is ready", name = name)),
        )
        .kid(
            para("t2")
                .css("margin-bottom:16px")
                .kid(t!("It’s just you so far. Send your friends an invite and they’ll show up here.")),
        )
        .kid(
            div("row")
                .css("gap:8px")
                .kid(btn_i("p", "user-plus", t!("Invite people")).click(move |a, c| a.open_invite(c, &r1)))
                .kid(btn("", t!("Room settings")).click(move |a, _| a.room_settings("general", &r2))),
        )
}

/// The messages, with the days and what is new between them.
fn log(a: &App, id: &Id) -> Vec<El<App>> {
    let Some(chat) = a.chat(id) else { return Vec::new() };
    let mut out = Vec::new();
    let from = chat.msgs.len().saturating_sub(a.shown);
    let mut before: Option<&Msg> = None;
    let called = Called::new(a, id);
    let mut days = when::Headings::default();
    for (i, m) in chat.msgs.iter().enumerate().skip(from) {
        if let Some(d) = days.next(m.at, a.clock) {
            before = None;
            out.push(div("day").key(format!("day{d}")).kid(when::day(m.at, a.clock)));
        }
        if chat.new.as_ref() == Some(&m.id) {
            before = None;
            let here = id.clone();
            out.push(div("day new").key("new").kid(t!("New")).on(On::Above, move |a, c| {
                a.above = c.value > 0.0;
                if !a.above {
                    a.chat_mut(&here).missed = 0;
                }
            }));
        }
        if let Some(n) = &m.notice {
            before = None;
            out.push(notice(a, m, id, n));
            continue;
        }
        let first = before.is_none_or(|b| b.who != m.who || m.re.is_some() || (m.at - b.at).abs() > APART);
        before = Some(m);
        let last = chat.msgs.get(i + 1).is_none_or(|n| n.wait != m.wait || n.who != m.who);
        out.extend(message(m, &called, first, last));
    }
    out
}

pub fn chat(a: &App) -> El<App> {
    let id = a.cur.clone();
    let room = a.room(&id);
    let with = a.with(&id);
    let empty = a.chat(&id).is_none_or(|c| c.msgs.is_empty());
    let first = a.chat(&id).filter(|c| c.missed > 0).and_then(|c| {
        let new = c.new.as_ref()?;
        let drawn = c.msgs.iter().rev().take(a.shown).any(|m| m.id == *new);
        (a.above || !drawn).then(|| (c.missed, new.clone()))
    });
    let missed = first.map(|(n, first)| {
        let c = id.clone();
        button("late")
            .key("missed")
            .kid(span("").kid(if n == 1 { t!("New message") } else { t!("{n} new messages", n = n) }))
            .kid(span("lk").css("padding:0 6px;flex:none").kid(if n == 1 {
                t!("Jump to it")
            } else {
                t!("Jump to them")
            }))
            .click(move |a, cx| {
                a.chat_mut(&c).missed = 0;
                a.jump(cx, &c, &first);
            })
    });
    let late = a.chat(&id).filter(|_| missed.is_none()).and_then(|c| c.late.clone()).map(|(n, from, first)| {
        let names: Vec<String> = from.iter().map(|u| a.name_in(u, &id)).collect();
        let c = id.clone();
        button("late")
            .key("late")
            .kid(span("el").kid(if n == 1 {
                t!("An earlier message from {name}", name = who(&names))
            } else {
                t!("{n} earlier messages from {names}", n = n, names = who(&names))
            }))
            .kid(span("lk").css("padding:0 6px;flex:none").kid(if n == 1 {
                t!("Jump to it")
            } else {
                t!("Jump to them")
            }))
            .click(move |a, cx| {
                let chat = a.chat_mut(&c);
                (chat.late, chat.jumped) = (None, Some(first.clone()));
                a.jump(cx, &c, &first);
            })
    });
    // As long as not everything here is known, an empty chat may only be one that is still on its way.
    let intro = match (&with, room) {
        _ if !a.told => None,
        (Some(u), _) if empty => Some(hello(a, u)),
        (None, Some(r)) if r.members.len() == 1 && r.out.is_none() => Some(fresh(a, &id)),
        _ => None,
    };
    let reads = with.as_ref().and_then(|u| Some((u, a.person(u).bot.as_ref()?))).map(|(_, b)| {
        let words = if &*b.owner == ME {
            vec![Kid::Text(t!("This is your bot.").into())]
        } else {
            let o = a.name(&b.owner);
            bold(&t!("{who} can read this chat, because it’s {name}’s bot.", name = o), &[("who", o.clone())])
        };
        div("sys").key("reads").kid(span("gi").kid(ic("eye", 18.0))).kid(span("f1").kids(words))
    });
    let (c2, c3) = (id.clone(), id.clone());
    let list = div(if a.tools { "msgs sc fmt" } else { "msgs sc" })
        .key(format!("msgs {id}"))
        .attr("id", "messages")
        .stick()
        .open_if(a.chat(&id).is_some_and(|c| c.later))
        .on(On::Scroll, move |a, c| {
            // Hardly any turn of the wheel changes more than where things are.
            c.same = !(c.scroll.x < 1200.0 && a.older(&c2));
            if c.scroll.y < 400.0 {
                a.newer(&c2);
            }
        })
        .on(On::End, move |a, c| {
            let near = c.scroll.y <= warble_ui::ui::NEAR;
            let was = (a.far, a.below);
            a.far = if near { 0 } else { a.far.max(1) };
            if near {
                a.below = 0;
            }
            c.same = was == (a.far, a.below);
            // Everything that is loaded costs time with every letter that someone types.
            if near && c.scroll.x > FULL && a.chat(&c3).is_some_and(|c| !c.later && c.edit.is_none()) {
                a.newest(&c3);
                c.same = false;
            }
        })
        .kid(
            div("in3")
                .role("log")
                .label(t!("Messages"))
                .kid(intro.map(|e| e.key("intro")))
                .kid(reads)
                .kids(log(a, &id)),
        );
    div("chat").css("display:contents").kid(missed).kid(late).kid(list).kid(dock(a, &id))
}

/// The box to write in, and whatever wants an answer above it.
fn dock(a: &App, id: &Id) -> El<App> {
    let room = a.room(id);
    let conv = a.chat(id);
    let admin = a.admin(id);
    let bar = |warn: bool, icon: &'static str, words: Vec<Kid<App>>| {
        div("bar").cls_if(warn, "w").role("status").kid(ic(icon, 16.0)).kid(span("f1").kids(words))
    };
    let one = |t: String| vec![Kid::Text(t.into())];
    let mut e = div("dock").key("dock");
    if a.far > 0 || conv.is_some_and(|c| c.later) {
        let (new, here) = (a.far == 2, id.clone());
        let b = button("latest")
            .key("latest")
            .cls_if(new, "new")
            .label(t!("Jump to the newest message"))
            .kid(new.then(|| if a.below > 1 { t!("{n} new messages", n = a.below) } else { t!("New message") }))
            .kid(ic("arrow-down", 16.0))
            .click(move |a, c| {
                (a.far, a.below) = (0, 0);
                a.newest(&here);
                c.ask(Ask::ScrollEnd("messages".into()));
            });
        e = e.kid(if new { b } else { b.tip(t!("Newest message")) });
    }
    if a.net == Net::Off {
        e = e.kid(bar(true, "wifi-off", one(t!("You’re offline. Messages send when you’re back."))).key("offline"));
    }
    if let Some(off) = &a.clock_off {
        let (pc, time) = (a.os.pc(), off.by.clone());
        let text = match (off.sure, off.ahead) {
            // With one or two others, nobody can say whose clock is wrong.
            (false, _) => t!(
                "Your {pc}’s clock and your friends’ are {time} apart, so new messages may be missing or in the wrong place.",
                pc = pc,
                time = time
            ),
            (true, true) => {
                t!("Your {pc}’s clock looks wrong. It’s {time} ahead of your friends’.", pc = pc, time = time)
            }
            (true, false) => {
                t!("Your {pc}’s clock looks wrong. It’s {time} behind your friends’.", pc = pc, time = time)
            }
        };
        let fix = btn("s", t!("Use their time")).click(|a, _| {
            a.clock_off = None;
            a.send(Cmd::FixClock);
            a.toast(t!("Your messages go by your friends’ time now")).icon = Some("circle-check");
        });
        e = e.kid(bar(true, "clock", one(text)).key("clock").kid(off.sure.then_some(fix)));
    }
    let knocks = room.filter(|_| admin).map(|r| r.knocks.as_slice()).unwrap_or_default();
    match knocks {
        [] => {}
        [k] => {
            let name = a.name_in(&k.who, id);
            let mut words = vec![Kid::El(Element::new("b", "").kid(name.clone()))];
            words.push(Kid::Text(format!(" {}", asks(a, k, id)).into()));
            let (r1, u1, r2, u2) = (id.clone(), k.who.clone(), id.clone(), k.who.clone());
            e = e.kid(
                bar(false, "user-plus", words)
                    .key("knock")
                    .kid(
                        btn("s g", t!("Don’t let in"))
                            .label(t!("Don’t let {name} in", name = name))
                            .click(move |a, _| a.keep_out(&r1, &u1)),
                    )
                    .kid(
                        btn("s p", t!("Let in"))
                            .label(t!("Let {name} in", name = name))
                            .click(move |a, _| a.let_in(&r2, &u2)),
                    ),
            );
        }
        many => {
            let names: Vec<String> = many.iter().map(|k| a.name_in(&k.who, id)).collect();
            let r = id.clone();
            e = e.kid(
                bar(false, "user-plus", bold(&t!("{who} are waiting to join."), &[("who", who(&names))]))
                    .key("knock")
                    .kid(btn("s", t!("See who")).click(move |a, _| a.room_settings("people", &r))),
            );
        }
    }
    if let Some(u) = conv.and_then(|c| c.flood.clone()).filter(|_| admin) {
        let (c, r, u2) = (id.clone(), id.clone(), u.clone());
        let words = bold(&t!("{who} has been flooding this room for 10 minutes."), &[("who", a.name_in(&u, id))]);
        e = e.kid(
            bar(true, "triangle-alert", words)
                .key("flood")
                .kid(btn("s g", t!("Ignore")).click(move |a, _| {
                    let c = a.chat_mut(&c);
                    c.ignored = c.flood.take();
                }))
                .kid(btn("s", t!("Remove and clear")).click(move |a, cx| a.ask(cx, Dlg::remove_and_clear(&u2, &r)))),
        );
    }
    if let Some(u) = room.and_then(|r| r.offer.as_ref()) {
        let (r1, r2) = (id.clone(), id.clone());
        let words = bold(&t!("{who} wants to hand you this room. You’d be the owner."), &[("who", a.name_in(u, id))]);
        e = e.kid(
            bar(false, "crown", words)
                .key("offer")
                .kid(btn("s g", t!("No thanks")).click(move |a, _| a.own(&r1, false)))
                .kid(btn("s p", t!("Accept")).click(move |a, _| a.own(&r2, true))),
        );
    }
    if let Some(u) = conv.and_then(|c| c.old.as_ref()) {
        let r = id.clone();
        let text = t!("{name} needs to update Warble to stay in this room.", name = a.name_in(u, id));
        e = e.kid(
            bar(true, "refresh-cw", one(text))
                .key("old")
                .kid(btn("s", t!("What’s this?")).click(move |a, c| a.ask(c, Dlg::OldWarble { room: r.clone() }))),
        );
    }
    if let Some(u) = conv.filter(|c| !c.moved).and_then(|c| c.newer.as_ref()) {
        let text = t!("{name} uses a newer version of Warble. Update to see everything.", name = a.name_in(u, id));
        e = e.kid(bar(false, "download", one(text)).key("newer").kid(update_button(a, "s")));
    }
    if a.comes_back(id) {
        let room = id.clone();
        return e.kid(
            div("cmp row gone")
                .key("gone")
                .kid(span("f1 t2").kid(t!("You asked to come back to this room.")))
                .kid(btn("", t!("Show request")).click(move |a, c| a.ask_waiting(c, &room))),
        );
    }
    if let Some(by) = room.and_then(|r| r.out.as_ref()) {
        let r = id.clone();
        let text = if **by == *ME {
            t!("You left this room. You can still read what was sent before.")
        } else {
            t!("{name} removed you from this room. You can still read what was sent before.", name = a.name_in(by, id))
        };
        return e.kid(
            div("cmp row gone")
                .key("gone")
                .kid(span("f1 t2").kid(text))
                .kid(btn("", t!("Delete room")).click(move |a, c| a.ask(c, Dlg::DeleteRoom { room: r.clone() }))),
        );
    }
    if conv.is_some_and(|c| c.moved) {
        let text = if room.is_some() {
            t!("This room has moved to a newer version of Warble. Update to rejoin.")
        } else {
            t!("This chat has moved to a newer version of Warble. Update to go on.")
        };
        return e.kid(div("cmp row gone").key("gone").kid(span("f1 t2").kid(text)).kid(update_button(a, "p")));
    }
    // Each chat has a box of its own, so nothing that was typed in another one can be brought back here.
    e.kid(composer(a, id).key(format!("composer {id}")))
}

fn update_button(a: &App, look: &'static str) -> El<App> {
    // One that can't open what is here says so in the settings first.
    if a.update.ready.is_some() && a.update.keeps != Some(false) {
        btn(look, t!("Restart to update")).click(|a, _| {
            a.send(Cmd::Restart);
        })
    } else {
        btn(look, t!("Update")).click(|a, _| {
            a.settings("general");
            a.check_updates();
        })
    }
}

// ---- writing ----

/// The box shows formatting as you type. Letters keep their width, so the caret always lines up. The word that ends at the
/// caret isn't done yet, so nothing is wrong with it.
fn ink(a: &App, text: &str, names: &[String], caret: usize) -> Vec<Ink> {
    let mut out = Vec::new();
    for (r, p) in format::pieces(text, names) {
        let class = match p {
            Piece::Bold => "bold",
            Piece::Strike => "strike",
            Piece::Italic => "italic",
            Piece::Code | Piece::LongCode => "code",
            Piece::Name => {
                out.push(Ink { range: r, class: "at" });
                continue;
            }
            Piece::Letter => {
                out.push(Ink { range: r.start..r.start + 1, class: "mark" });
                continue;
            }
            _ => continue,
        };
        let (a, b) = p.marks();
        out.push(Ink { range: r.start..r.start + a, class: "mark" });
        out.push(Ink { range: r.start + a..r.end - b, class });
        out.push(Ink { range: r.end - b..r.end, class: "mark" });
    }
    if a.prefs.spelling {
        let wrong = |r: &std::ops::Range<usize>| matches!(a.spelled.get(&text[r.clone()]), Some(Some(_)));
        let all = format::words(text, names).into_iter().filter(|r| r.end != caret && wrong(r));
        out.extend(all.map(|range| Ink { range, class: "wrong" }));
    }
    out
}

/// What the message box offers for what is being typed.
pub enum Offer {
    Nothing,
    /// Names after an @. The first letter to replace is where the @ is.
    People(usize, Vec<Id>),
    /// Emoji after a colon: what goes in, and its name.
    Emoji(usize, Vec<(String, String)>),
    Commands(Vec<(Id, crate::model::Command)>),
    /// Why there is no such command.
    None(String),
}

/// What stands between this letter and the caret, if a word begins with it.
fn after(text: &str, letter: char) -> Option<(usize, &str)> {
    let (before, rest) = text.rsplit_once(letter)?;
    // As in a message that is sent, a bracket or a quotation mark can stand before it, but no letter.
    let free = if letter == '@' { |c| !warble_core::marks::in_word(c) } else { char::is_whitespace };
    before.chars().next_back().is_none_or(free).then_some((before.len(), rest))
}

/// The same, if it is still that word.
fn word(text: &str, letter: char) -> Option<(usize, &str)> {
    after(text, letter).filter(|(_, rest)| rest.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

pub fn offer(a: &App, id: &Id) -> Offer {
    let Some(c) = a.chat(id) else { return Offer::Nothing };
    if a.shut.as_ref() == Some(&c.draft) {
        return Offer::Nothing;
    }
    let text = c.draft.get(..a.caret).unwrap_or(&c.draft);
    if let (Some((at, w)), Some(r)) = (after(text, '@'), a.room(id)) {
        let w = w.to_lowercase();
        // Names can have more than one word. Once a whole one is there, what follows is the rest of the message.
        let whole = |u: &Id| {
            let is = |n: String| w.strip_prefix(&n.to_lowercase()).is_some_and(|more| more.starts_with(' '));
            is(a.name_in(u, id)) || is(a.name(u))
        };
        if !r.members.iter().any(|(u, _)| whole(u)) {
            let l: Vec<Id> = r
                .members
                .iter()
                .map(|(u, _)| u.clone())
                .filter(|u| &**u != ME && plain(&a.name_in(u, id)).starts_with(&plain(&w)))
                .collect();
            if !l.is_empty() {
                return Offer::People(at, l);
            }
        }
    }
    if let Some((at, w)) = word(text, ':').filter(|(_, w)| w.chars().count() >= 2) {
        let w = w.to_lowercase();
        let own = a.room(id).map(|r| r.emoji.as_slice()).unwrap_or_default();
        let mut l: Vec<(String, String)> =
            own.iter().filter(|e| e.name.contains(&w)).map(|e| (format!(":{}:", e.name), e.name.clone())).collect();
        l.extend(emoji::find(&w, 6).iter().map(|e| (e.as_str().to_owned(), emoji::name(e.as_str()))));
        l.truncate(6);
        if !l.is_empty() {
            return Offer::Emoji(at, l);
        }
    }
    // A name can have more than one word, such as `/poll start`.
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | ' ');
    if let Some(w) = c.draft.strip_prefix('/').filter(|w| !w.starts_with(' ') && w.chars().all(part)) {
        let w = w.to_lowercase();
        let all = bots::commands(a, id);
        let l: Vec<_> = all.iter().filter(|(_, c)| c.name.starts_with(&w)).cloned().collect();
        if !l.is_empty() {
            return Offer::Commands(l);
        }
        if !w.is_empty() && !w.contains(' ') {
            let nap = bots::here(a, id).into_iter().find(|u| {
                let p = a.person(u);
                !a.up(u) && p.bot.as_ref().is_some_and(|b| b.commands.iter().any(|c| c.name.starts_with(&w)))
            });
            if let Some(u) = nap {
                return Offer::None(t!("{name} is offline", name = a.name(&u)));
            }
            if !all.is_empty() {
                return Offer::None(t!("No bot here knows /{name}", name = w));
            }
        }
    }
    Offer::Nothing
}

fn offers(a: &App, id: &Id, o: &Offer) -> Option<El<App>> {
    let row = |i: usize, n: usize| {
        let on = i == a.hi % n;
        button("mi")
            .role("option")
            .attr("aria-selected", on.to_string())
            .attr("data-keep-focus", "")
            .attr_if(on, "id", "picked")
            .cls_if(on, "hov")
            .on(On::Enter, move |a, _| a.hi = i)
            .click(move |a, c| {
                a.hi = i;
                a.take_offer(c);
            })
    };
    Some(match o {
        Offer::Nothing => return None,
        Offer::None(why) => div("sugg t3 nocmd").role("status").kid(why.clone()),
        Offer::People(_, l) => {
            div("sugg sc").role("listbox").label(t!("Mention someone")).kids(l.iter().enumerate().map(|(i, u)| {
                let look = Look { size: 22.0, room: id, presence: true, behind: Some("var(--pop)"), ..Look::default() };
                row(i, l.len())
                    .key(u.clone())
                    .kid(face_with(a, u, look))
                    .kid(span("").kid(a.name_in(u, id)))
                    .kid(new_tag(a, u))
                    .kid(if a.is_bot(u) { span("nt").kid(bots::owner(a, u)) } else { note(a, u, false) })
            }))
        }
        Offer::Emoji(_, l) => {
            div("sugg").role("listbox").label(t!("Emoji")).kids(l.iter().enumerate().map(|(i, (e, name))| {
                let show = emo(a, e, id).map_or_else(|| Kid::Text(e.as_str().into()), Kid::El);
                row(i, l.len())
                    .key(e.clone())
                    .kid(span("").css("width:22px;font-size:18px;text-align:center").kid(show))
                    .kid(span("").kid(format!(":{name}:")))
            }))
        }
        Offer::Commands(l) => {
            let mut e = div("sugg slash sc").role("listbox").label(t!("Bot commands"));
            for (i, (u, c)) in l.iter().enumerate() {
                if i == 0 || l[i - 1].0 != *u {
                    let look = Look { size: 18.0, room: id, behind: Some("var(--pop)"), ..Look::default() };
                    e = e.kid(
                        div("mh row")
                            .css("gap:7px")
                            .kid(face_with(a, u, look))
                            .kid(span("el").kid(a.name_in(u, id)))
                            .kid(new_tag(a, u))
                            .kid(span("b4 el").kid(bots::owner(a, u))),
                    );
                }
                e = e.kid(
                    row(i, l.len())
                        .key(format!("{u} {}", c.name))
                        .kid(span("b5").kid(format!("/{}", c.name)))
                        .kid(span("t3 f1 el").kid(c.about.clone())),
                );
            }
            e
        }
    })
}

fn composer(a: &App, id: &Id) -> El<App> {
    if a.form.as_ref().is_some_and(|f| f.chat == *id) {
        return div("cmp").kid(bots::form(a));
    }
    let conv = a.chat(id).cloned().unwrap_or_default();
    let v = conv.draft.clone();
    let name = a.with(id).map_or_else(|| a.room(id).map(|r| r.name.clone()).unwrap_or_default(), |u| a.name(&u));
    let re = conv.reply.as_ref().and_then(|r| conv.answered(r));
    let offer = offer(a, id);
    let drop = a.files_over;
    let quiet = matches!(offer, Offer::Nothing | Offer::None(_));

    let tool = |icon: &'static str, label: String, key: Option<&str>, wrap: (&'static str, &'static str)| {
        let e = ib(icon, label).attr("data-keep-focus", "").click(move |a, c| a.wrap(c, wrap.0, wrap.1));
        if let Some(k) = key { with_key(a, e, k) } else { e }
    };
    let tools = ((a.sel || a.tools) && quiet).then(|| {
        div("fmtb")
            .key("tools")
            .role("toolbar")
            .label(t!("Formatting"))
            .kid(tool("bold", t!("Bold"), Some("Ctrl+B"), format::BOLD))
            .kid(tool("italic", t!("Italic"), Some("Ctrl+I"), format::ITALIC))
            .kid(tool("strikethrough", t!("Strikethrough"), None, format::STRIKE))
            .kid(tool("quote", t!("Quote"), None, format::QUOTE))
            .kid(tool("code", t!("Code"), None, format::CODE))
            .kid(tool("square-code", t!("Code block"), None, format::CODES))
    });
    let reply = re.map(|r| {
        div("cbar")
            .key("reply")
            .kid(ic("reply", 14.0))
            .kid(
                span("f1 el")
                    .kid(t!("Replying to "))
                    .kid(Element::new("b", "").css("color:var(--t1);font-weight:600").kid(a.name_in(&r.who, id)))
                    .kid(" ")
                    .kid(span("t3").kid(format::line(r))),
            )
            .kid(ib_s("x", 14.0, t!("Cancel reply")).click(|a, _| {
                let c = a.cur.clone();
                a.chat_mut(&c).reply = None;
            }))
    });
    let files = (!conv.files.is_empty()).then(|| {
        div("pend sc").key("files").kids(conv.files.iter().enumerate().map(|(i, f)| {
            let show = match &f.picture {
                Some(p) => div("shot").kid(still(p, "scene")),
                None if f.opening && has_picture(&f.name) => div("shot").kid(span("spin")),
                None => div("file")
                    .css("width:220px;height:56px")
                    .kid(ic(file_icon(&f.name), 20.0))
                    .kid(div("f1").kid(file_name(&f.name, "sm")).kid(div("xs t3").kid(if f.opening {
                        "\u{a0}".to_owned()
                    } else {
                        when::size(f.size)
                    }))),
            };
            div("").css("position:relative").kid(show).kid(
                button("ib")
                    .label(t!("Remove {name}", name = f.name))
                    .css("position:absolute;right:-7px;top:-7px;width:20px;height:20px;border-radius:10px;background:var(--prim);color:var(--primt)")
                    .kid(ic_w("x", 12.0, 2.4))
                    .click(move |a, _| {
                        let c = a.cur.clone();
                        let files = &mut a.chat_mut(&c).files;
                        if i < files.len() {
                            let f = files.remove(i);
                            a.send(Cmd::Unattach(f.path));
                        }
                    }),
            )
        }))
    });

    let ready = !format::is_empty(&v) || !conv.files.is_empty();
    let (c1, c2) = (id.clone(), id.clone());
    let marks = ink(a, &v, &names_in(a, id), a.caret);
    let v2 = v.clone();
    let hint = t!("Message {name}", name = name);
    let field = textarea("", v, hint.clone())
        .attr("id", "composer")
        .attr("aria-activedescendant", "picked")
        .label(hint)
        .field(|f| f.ink = marks)
        .menu(move |a, c| box_menu(a, c, "composer", &v2))
        .on(On::Input, |a, c| a.typed(c))
        .on(On::Select, |a, c| {
            a.sel = !c.sel.is_empty();
            a.selected.clone_from(&c.sel);
            a.caret = c.sel.end;
        })
        .on(On::Focus, |a, _| a.shut = None)
        .on(On::Blur, |a, _| {
            a.sel = false;
            let c = a.cur.clone();
            a.shut = Some(a.chat_mut(&c).draft.clone());
        })
        .on(On::Key, |a, c| a.compose_key(c));
    let line = div("line")
        .key("line")
        .kid(
            ib_s("plus", 18.0, t!("Add a picture or file"))
                .attr("data-plus", "1")
                .attr("id", "add")
                .attr("aria-haspopup", "menu")
                .click(move |a, c| {
                    let mut items = vec![
                        Item::new(t!("Picture or video")).icon("image").on(|a, _| a.pick_files(true)),
                        Item::new(t!("File")).icon("paperclip").on(|a, _| a.pick_files(false)),
                        Item::new(t!("Code block")).icon("square-code").on(|a, c| a.wrap(c, "```\n", "\n```")),
                    ];
                    if !bots::commands(a, &c1).is_empty() {
                        items.push(Item::new(t!("Bot command")).icon("bot").key("/").on(|a, c| {
                            let id = a.cur.clone();
                            a.chat_mut(&id).draft = "/".into();
                            a.caret = 1;
                            a.shut = None;
                            c.focus("composer");
                        }));
                    }
                    a.items(c, items, Open { up: true, ..Open::default() });
                }),
        )
        .kid(div("tx").kid(field))
        .kid(super::parts::pressed(ib_s("type", 18.0, t!("Formatting")), a.tools).attr("data-keep-focus", "").click(
            |a, c| {
                a.tools = !a.tools;
                c.focus("composer");
            },
        ))
        .kid(ib_s("smile", 18.0, t!("Emoji")).click(move |a, c| {
            pick_emoji(a, c, EmojiFor::Draft(c2.clone()), Open { up: true, ..Open::default() });
        }))
        .kid(
            button("send")
                .label(t!("Send"))
                .tip(t!("Send"))
                .attr("data-key", a.keys(if a.prefs.enter_sends { "Enter" } else { "Ctrl+Enter" }))
                .attr("data-keep-focus", "")
                .disabled(!ready)
                .kid(ic_w(if ready { "arrow-up" } else { "corner-down-left" }, 18.0, if ready { 2.0 } else { 1.55 }))
                .click(|a, c| a.post(c)),
        );
    div("cmp")
        .cls_if(drop, "dropon")
        .kid(drop.then(|| {
            div("dropz").key("drop").attr("aria-hidden", "true").kid(ic("upload", 18.0)).kid(t!("Drop to add"))
        }))
        .kid(tools)
        .kid(offers(a, id, &offer).map(|e| e.key("offers")))
        .kid(reply)
        .kid(files)
        .kid(line)
}

// ---- the other pages ----

fn choice(icon: &'static str, label: String) -> El<App> {
    button("choice").kid(ic(icon, 20.0)).kid(span("f1 b6").kid(label)).kid(span("t3").kid(ic("chevron-right", 16.0)))
}

pub fn home(a: &App) -> El<App> {
    let (title, text) = if a.back {
        (
            // With only the recovery code, the name comes later, from a room or another device.
            a.own_name().map_or_else(|| t!("Welcome back"), |n| t!("Welcome back, {name}", name = n)),
            t!(
                "Your rooms still know you. Ask a friend in each one for an invite, and you’ll be the same member as before."
            ),
        )
    } else {
        (a.greeting(), t!("Make a room for your group, or join one with an invite."))
    };
    let join = choice("link", t!("Join with an invite")).click(|a, c| a.ask(c, Dlg::join_room()));
    let col = div("col").css("gap:8px");
    let col = if a.back {
        col.kid(join)
            .kid(choice("hard-drive", t!("Open a backup file")).click(|a, _| a.pick_backup()))
            .kid(choice("laptop", t!("Remove a lost device")).click(|a, _| a.settings("devices")))
    } else {
        col.kid(choice("plus", t!("New room")).click(|a, c| a.ask(c, Dlg::new_room()))).kid(join)
    };
    div("empty").kid(
        div("")
            .css("width:420px;max-width:100%")
            .attr("id", "home")
            .attr("tabindex", "-1")
            .role("group")
            .label(title.clone())
            .attr("aria-description", text.clone())
            .kid(h1("").kid(title))
            .kid(para("t2").css("margin:6px 0 26px").kid(text))
            .kid(col),
    )
}

/// Someone who isn't a contact yet shows as a letter. Their picture only loads once you accept.
fn stranger(a: &App, u: &Id, size: f32) -> El<App> {
    let p = a.person(u);
    let font = (size * 0.44).round();
    span("av")
        .css(format!("width:{size}px;height:{size}px;border-radius:50%"))
        .attr("aria-hidden", "true")
        .kid(Element::new("i", "").css(format!("--c:{};font-size:{font}px", p.color)).kid(initial(&p.name)))
}

/// Says so if a stranger goes by the name of someone you know.
fn namesake(a: &App, u: &Id) -> Option<String> {
    a.namesake(u).map(|(who, n)| {
        if &*who == ME {
            t!("They go by the same name as you.")
        } else {
            t!("You already know {name}. This may be someone else.", name = n)
        }
    })
}

/// One request opens straight away. Several open as a list, and clicking one shows everything they wrote.
pub fn requests(a: &App) -> El<App> {
    let open = match a.requests.as_slice() {
        [] => return div("empty").kid(para("t3").kid(t!("No message requests"))),
        [one] => Some(one.clone()),
        l => a.request.clone().filter(|u| l.contains(u)),
    };
    let sent = |u: &Id| -> Vec<Msg> {
        a.chat(&dm(u)).map(|c| c.msgs.iter().filter(|m| m.who == *u).cloned().collect()).unwrap_or_default()
    };
    let Some(u) = open else {
        return div("msgs sc").kid(
            div("in3 rqs")
                .kid(h1("serif").kid(t!("{n} message requests", n = a.requests.len())))
                .kid(para("t2").kid(t!("They have your link. They won’t know you’ve read these until you accept.")))
                .kids(a.requests.iter().map(|v| {
                    let m = sent(v).into_iter().next().unwrap_or_default();
                    let (u1, u2, u3) = (v.clone(), v.clone(), v.clone());
                    div("rqr")
                        .key(v.clone())
                        .kid(
                            button("rqo")
                                .label(t!("Read {name}’s request", name = a.name(v)))
                                .click(move |a, _| a.request = Some(u1.clone())),
                        )
                        .kid(stranger(a, v, 36.0))
                        .kid(
                            div("rqt")
                                .kid(
                                    div("who")
                                        .kid(Element::new("b", "el").kid(a.name(v)))
                                        .kid(Element::new("time", "").kid(a.said(m.at))),
                                )
                                .kid(div("rqx").kid(m.text))
                                .kid(namesake(a, v).map(|t| div("rqk").kid(t))),
                        )
                        .kid(
                            btn("s g", t!("Delete"))
                                .label(t!("Delete {name}’s request", name = a.name(v)))
                                .click(move |a, _| a.refuse(&u2)),
                        )
                        .kid(
                            btn("s", t!("Accept"))
                                .label(t!("Accept {name}’s request", name = a.name(v)))
                                .click(move |a, _| a.accept(&u3)),
                        )
                })),
        );
    };
    let name = a.name(&u);
    let (u1, u2, u3) = (u.clone(), u.clone(), u.clone());
    div("chat")
        .css("display:contents")
        .kid(
            div("msgs sc").kid(
                div("in3")
                    .kid(
                        div("hello")
                            .kid(stranger(a, &u, 56.0))
                            .kid(
                                h1("serif")
                                    .css("font-size:28px;line-height:36px;margin:16px 0 4px")
                                    .kid(t!("{name} wants to message you", name = name)),
                            )
                            .kid(para("t2").kid(t!(
                                "They have your link. You share no rooms. Until you accept, they can only send plain text."
                            )))
                            .kid(namesake(a, &u).map(|t| para("rqk").kid(t))),
                    )
                    .kids(sent(&u).into_iter().enumerate().map(|(i, m)| {
                        Element::new("article", if i > 0 { "m" } else { "m first" })
                            .kid(div("gut").kid((i == 0).then(|| stranger(a, &u, 28.0))))
                            .kid(
                                div("f1")
                                    .kid((i == 0).then(|| {
                                        div("who")
                                            .kid(
                                                Element::new("b", "el")
                                                    .css("font-weight:600;font-size:14.5px")
                                                    .kid(name.clone()),
                                            )
                                            .kid(Element::new("time", "").kid(a.said(m.at)))
                                    }))
                                    .kid(div("txt").attr("data-pick", "").kid(m.text)),
                            )
                    })),
            ),
        )
        .kid(
            div("dock").kid(
                div("cmp row")
                    .css("padding:14px 14px 14px 18px;gap:8px")
                    .kid(span("f1 t2").kid(t!("They won’t know you’ve read this until you accept.")))
                    .kid(btn("dt g", t!("Block")).click(move |a, c| a.ask(c, Dlg::Block { who: u1.clone() })))
                    .kid(btn("", t!("Delete")).click(move |a, _| a.refuse(&u2)))
                    .kid(btn("p", t!("Accept")).click(move |a, _| a.accept(&u3))),
            ),
        )
}
