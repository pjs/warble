// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The search: chats, messages, files, links, and things to do.

use warble_sync::plain::{letters, plain};
use warble_ui::{Ask, Cx, El, IntoKid, Key, Kid, On};

use super::art::{Look, face_with, ic, room_face};
use super::dialogs::thumb;
use super::parts::{btn, ib};
use super::people::{bot_tag, new_tag};
use super::tags::{Element, button, div, input, span};
use crate::app::{Act, App, Os, Theme, act, dm};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, Find, Search};
use crate::model::{Att, Id, ME, Msg};
use crate::text::apart;
use crate::{dlg, format, t, when};

const KINDS: [Find; 4] = [Find::All, Find::Messages, Find::Files, Find::Links];

fn kind_name(k: Find) -> String {
    match k {
        Find::All => t!("All"),
        Find::Messages => t!("Messages"),
        Find::Files => t!("Files"),
        Find::Links => t!("Links"),
    }
}

/// One line of what was found.
struct Hit {
    key: String,
    face: El<App>,
    title: Vec<Kid<App>>,
    /// The person or bot it is, for the labels.
    who: Option<Id>,
    /// The chat that Enter looks in.
    into: Option<Id>,
    /// What it says, where, and when, for messages, files and links.
    text: Option<(Vec<Kid<App>>, String, String)>,
    on: Act,
}

enum Row {
    Head(String),
    Hit(Hit),
}

fn called(a: &App, id: &Id) -> String {
    match a.with(id) {
        Some(u) => a.name(&u),
        None => a.room(id).map(|r| r.name.clone()).unwrap_or_default(),
    }
}

fn chat_face(a: &App, id: &Id, size: f32) -> El<App> {
    match a.with(id) {
        Some(u) => face_with(a, &u, Look { size, presence: true, behind: Some("var(--pop)"), ..Look::default() }),
        None => room_face(a, id, size),
    }
}

/// The start of any word counts.
fn starts(text: &str, want: &str) -> bool {
    want.is_empty() || format!(" {}", plain(text)).contains(&format!(" {want}"))
}

/// What someone looks for, with one space between the words however many they typed.
pub fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text around what was found, which is marked. If the words aren't next to each other, that is the first one.
fn mark(text: &str, want: &str) -> Vec<Kid<App>> {
    let (from, letters): (Vec<usize>, Vec<char>) = letters(text).unzip();
    let place = |want: &str| {
        let want: Vec<char> = want.chars().collect();
        letters.windows(want.len().max(1)).position(|w| w == want).map(|n| (n, want))
    };
    let Some((n, want)) = place(want).or_else(|| want.split(' ').find_map(place)) else {
        return vec![text.into_kid()];
    };
    // One letter of the text can stand for two, and is marked as a whole.
    // So is an accent that is a letter of its own in the text.
    let (at, last) = (from[n], from[n + want.len() - 1]);
    let end = from[n + want.len()..].iter().find(|f| **f > last).copied().unwrap_or(text.len());
    let mut from = 0;
    if at > 56 {
        let near = (at - 40..at).find(|i| text.is_char_boundary(*i)).unwrap_or(at);
        from = text[near..at].find(' ').map_or(near, |i| near + i + 1);
    }
    let before = format!("{}{}", if from > 0 { "…" } else { "" }, &text[from..at]);
    vec![before.into_kid(), Element::new("mark", "").kid(&text[at..end]).into_kid(), text[end..].into_kid()]
}

fn has(text: &str, want: &str) -> bool {
    let text = plain(text);
    want.split(' ').all(|w| text.contains(w))
}

fn icon(name: &'static str) -> El<App> {
    span("t2").css("width:22px;display:grid;place-items:center").kid(ic(name, 16.0))
}

/// Newest first, with the day beside the time once it isn't today.
fn time(a: &App, at: i64) -> String {
    if when::days(at, a.clock) == 0 {
        when::clock(at)
    } else {
        format!("{}, {}", when::day(at, a.clock), when::clock(at))
    }
}

fn found(a: &App, s: &Search) -> Vec<Row> {
    let want = words(&plain(&s.text));
    let all = s.kind == Find::All;
    let one = s.one.as_ref();
    let lead = |n: &str| !want.is_empty() && plain(n).starts_with(&want);
    // Someone who only has your link stays out of search until you accept them.
    let met = |id: &Id| a.with(id).is_none_or(|u| !a.requests.contains(&u) && a.met(&u) && !a.person(&u).blocked);
    let inside =
        |id: &Id| a.chat(id).is_some_and(|c| c.has_words()) && a.with(id).is_none_or(|u| !a.requests.contains(&u));
    let near = |id: &Id| {
        let (unread, at) = a.unread(id);
        i64::from(*id == a.cur) * 10_000
            + i64::from(at) * 100
            + i64::from(unread > 0) * 10
            + i64::from(a.with(id).is_none())
    };

    let mut names: Vec<Id> = a.rooms.iter().map(|(r, _)| r.clone()).collect();
    let mut people: Vec<Id> = a.people.keys().filter(|u| &***u != ME).map(|u| dm(u)).filter(met).collect();
    people.sort_by_cached_key(|id| warble_core::by_name(&called(a, id)));
    names.extend(people);
    names.retain(|id| starts(&called(a, id), &want));

    let chat = |id: &Id, go: bool| {
        let i = id.clone();
        Hit {
            key: id.to_string(),
            face: chat_face(a, id, 22.0),
            title: vec![called(a, id).into_kid()],
            who: a.with(id),
            into: (!go).then(|| id.clone()),
            text: None,
            on: act(move |a, _| match a.with(&i) {
                Some(u) => a.dm(&u),
                None => a.go(&i),
            }),
        }
    };
    let mut chats: Vec<&Id> = names.iter().filter(|id| inside(id)).collect();
    chats.sort_by_key(|id| (std::cmp::Reverse(lead(&called(a, id))), -near(id)));
    let chats: Vec<Hit> =
        chats.into_iter().take(if want.is_empty() { 4 } else { 3 }).map(|id| chat(id, false)).collect();
    let mut more: Vec<&Id> = names.iter().filter(|id| !want.is_empty() && all && !inside(id)).collect();
    more.sort_by_key(|id| std::cmp::Reverse(lead(&called(a, id))));
    let more: Vec<Hit> = more.into_iter().take(4).map(|id| chat(id, true)).collect();

    let mut said: Vec<(&Id, &Msg)> = Vec::new();
    for (id, c) in &a.chats {
        if one.map_or_else(|| met(id), |o| o == id) {
            said.extend(c.msgs.iter().map(|m| (id, m)));
        }
    }
    for (id, m) in &a.found {
        let there = a.chat(id).is_some_and(|c| c.msg(&m.id).is_some());
        if !there && one.map_or_else(|| met(id), |o| o == id) {
            said.push((id, m));
        }
    }
    said.retain(|(_, m)| m.notice.is_none() && !m.who.is_empty() && !a.person(&m.who).blocked);
    said.sort_by_key(|(_, m)| std::cmp::Reverse(m.at));

    let jump = |id: &Id, m: &Msg| {
        let (i, m) = (id.clone(), m.id.clone());
        act(move |a: &mut App, c: &mut Cx| a.jump(c, &i, &m))
    };
    let place = |id: &Id, m: &Msg| match (one, a.with(id)) {
        (Some(_), _) => String::new(),
        (None, None) => called(a, id),
        (None, Some(_)) if &*m.who == ME => t!("to {name}", name = called(a, id)),
        _ => t!("Direct message"),
    };
    let from = |id: &Id, m: &Msg| {
        let name = a.name_in(&m.who, id);
        if one.is_some() || a.with(id).is_some() {
            name
        } else {
            t!("{name} in {room}", name = name, room = called(a, id))
        }
    };
    // One letter is in nearly every message, but in Chinese and Japanese it can be a whole word, and so can an emoji.
    let word = |c: char| matches!(c as u32, 0x2190..=0x2BFF | 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0x1F000..);
    let long = want.chars().count() > usize::from(one.is_none()) || want.chars().any(word);
    let hits: Vec<Hit> = if long || (want.is_empty() && s.kind == Find::Messages) {
        said.iter()
            .filter(|(_, m)| !m.text.is_empty() && has(&m.text, &want))
            .take(if one.is_some() || !all { 50 } else { 6 })
            .map(|(id, m)| Hit {
                key: format!("{id} {}", m.id),
                face: super::art::face_in(a, &m.who, id, 28.0),
                title: vec![a.name_in(&m.who, id).into_kid()],
                who: None,
                into: None,
                text: Some((mark(&format::plain(&m.text), &want), place(id, m), time(a, m.at))),
                on: jump(id, m),
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut files = Vec::new();
    let mut links = Vec::new();
    for (id, m) in &said {
        for (n, f) in m.files.iter().enumerate() {
            let (Att::File(f) | Att::Picture(f) | Att::Clip(f)) = f else { continue };
            if f.name.is_empty() || !has(&f.name, &want) || files.len() >= 50 {
                continue;
            }
            let at = (Id::clone(id), m.id.clone(), n);
            let show = thumb(f).on(On::Soon, move |a: &mut App, c| {
                // Its message may be on the screen too, so it doesn't go away from there.
                if c.value > 0.0 {
                    a.close_by(at.clone(), true);
                }
            });
            files.push(Hit {
                key: format!("f{id} {} {}", m.id, f.name),
                face: show,
                title: mark(&f.name, &want),
                who: None,
                into: None,
                text: Some((
                    vec![format!("{}, {}", apart(&from(id, m)), when::size(f.size)).into_kid()],
                    String::new(),
                    time(a, m.at),
                )),
                on: jump(id, m),
            });
        }
        let Some(url) = format::first_link(&m.text) else { continue };
        let about = m.files.iter().find_map(|f| if let Att::Link(l) = f { Some(l) } else { None });
        let title = about.map_or_else(|| url.to_owned(), |l| l.title.clone());
        if links.len() >= 50 || !(has(url, &want) || has(&title, &want)) {
            continue;
        }
        let site = url.trim_start_matches("https://").trim_start_matches("http://").split('/').next().unwrap_or(url);
        let show = match about.and_then(|l| l.still.as_ref()) {
            Some(p) => span("kth").kid(super::art::still(p, "scene")),
            None => span("kth").kid(ic("link", 16.0)),
        };
        links.push(Hit {
            key: format!("l{id} {}", m.id),
            face: show,
            title: mark(&title, &want),
            who: None,
            into: None,
            text: Some((vec![format!("{}, {site}", apart(&from(id, m))).into_kid()], String::new(), time(a, m.at))),
            on: jump(id, m),
        });
    }

    let mut out = Vec::new();
    let mut group = |head: String, hits: Vec<Hit>| {
        if !hits.is_empty() {
            out.push(Row::Head(head));
            out.extend(hits.into_iter().map(Row::Hit));
        }
    };
    let head = |k: Find| match (want.is_empty(), k) {
        (false, k) => kind_name(k),
        (true, Find::Messages) => t!("Recent messages"),
        (true, Find::Files) => t!("Recent files"),
        (true, _) => t!("Recent links"),
    };
    let first = |mut l: Vec<Hit>, n: usize| {
        l.truncate(n);
        l
    };
    if one.is_none() {
        group(t!("Search in"), chats);
    }
    match s.kind {
        Find::Messages => group(head(Find::Messages), first(hits, 50)),
        Find::Files => group(head(Find::Files), files),
        Find::Links => group(head(Find::Links), links),
        Find::All if !want.is_empty() => {
            group(head(Find::Messages), hits);
            group(head(Find::Files), first(files, 3));
            group(head(Find::Links), first(links, 3));
            group(t!("Go to"), more);
            if one.is_none() {
                group(t!("Actions"), actions(a, &want));
            }
        }
        Find::All if one.is_some() => {
            group(head(Find::Files), first(files, 4));
            group(head(Find::Links), first(links, 3));
        }
        Find::All => group(t!("Actions"), actions(a, "")),
    }
    // A chat that is not the open one can be opened from here.
    if let Some(o) = one.filter(|o| want.is_empty() && !(a.view == crate::app::View::App && a.cur == **o)) {
        let mut h = chat(o, true);
        h.face = icon("message-square");
        h.title = vec![t!("Open {name}", name = called(a, o)).into_kid()];
        h.who = None;
        out.insert(0, Row::Hit(h));
    }
    out
}

fn actions(a: &App, want: &str) -> Vec<Hit> {
    let mut l: Vec<(&'static str, String, bool, Act)> = vec![
        ("plus", t!("New room"), true, act(|a, c| a.ask(c, Dlg::new_room()))),
        ("link", t!("Join with an invite"), true, act(|a, c| a.ask(c, Dlg::join_room()))),
    ];
    if a.voice.is_some() || a.call.is_some() {
        l.push(("monitor-up", t!("Share screen"), false, act(|a, c| a.open_share(c))));
    }
    if a.voice.is_some() {
        l.push(("phone-off", t!("Leave voice"), false, act(|a, _| a.leave())));
    }
    let mute = if a.mute { t!("Unmute") } else { t!("Mute") };
    l.extend([
        ("mic-off", mute, false, act(|a, _| a.toggle_mute())),
        ("message-circle", t!("Set a status"), false, act(|a, c| a.open_status(c))),
        ("settings", t!("Settings"), true, act(|a, _| a.settings("profile"))),
        ("keyboard", t!("Keyboard shortcuts"), false, act(|a, _| a.settings("keys"))),
        (
            "palette",
            t!("Switch theme"),
            false,
            act(|a, _| {
                let dark = a.dark();
                a.set(|p| p.theme = if dark { Theme::Light } else { Theme::Dark });
            }),
        ),
        ("qr-code", t!("Your link"), false, act(|a, c| a.ask(c, Dlg::MyLink { ask: false }))),
    ]);
    l.into_iter()
        .filter(|(_, n, usual, _)| if want.is_empty() { *usual } else { starts(n, want) })
        .map(|(i, n, _, on)| Hit {
            key: n.clone(),
            face: icon(i),
            title: vec![n.into_kid()],
            who: None,
            into: None,
            text: None,
            on,
        })
        .collect()
}

/// Looks only in one chat, or in all of them again.
fn only(a: &mut App, c: &mut Cx, one: Option<Id>, keep: bool) {
    dlg!(a, Dlg::Search(s) => {
        s.one = one;
        s.at = 0;
        if !keep {
            s.text.clear();
        }
    });
    look(a);
    c.focus("first");
}

fn turn(a: &mut App, c: &mut Cx, kind: Find) {
    dlg!(a, Dlg::Search(s) => {
        s.kind = kind;
        s.at = 0;
    });
    look(a);
    c.focus("first");
}

/// Asks for what is not loaded here.
fn look(a: &mut App) {
    if let Some(Dlg::Search(s)) = &a.dlg {
        let (text, one) = (words(&s.text), s.one.clone());
        a.found.clear();
        a.send(Cmd::Search { text, chat: one });
    }
}

fn run(a: &mut App, c: &mut Cx, into: Option<&Id>, on: &Act) {
    if let Some(i) = into {
        return only(a, c, Some(i.clone()), false);
    }
    a.shut();
    on(a, c);
}

fn cap(words: impl IntoKid<App>) -> El<App> {
    Element::new("kbd", "cap").kid(words)
}

pub fn search(a: &App, s: &Search) -> El<App> {
    let rows = found(a, s);
    let hits: Vec<&Hit> = rows.iter().filter_map(|r| if let Row::Hit(h) = r { Some(h) } else { None }).collect();
    let n = hits.len();
    let at = s.at % n.max(1);
    let now = hits.get(at).map(|h| (h.into.clone(), h.on.clone()));
    let into = now.as_ref().and_then(|(i, _)| i.clone());
    let all = s.kind == Find::All;
    let typed = !s.text.trim().is_empty();

    let hint = match s.kind {
        Find::All => t!("Search"),
        Find::Messages => t!("Search messages"),
        Find::Files => t!("Search files"),
        Find::Links => t!("Search links"),
    };
    let kind = s.kind;
    let (len, one) = (s.text.len(), s.one.clone());
    let field = input("", s.text.clone(), hint.clone())
        .attr("id", "first")
        .attr("aria-activedescendant", "picked")
        .label(match &s.one {
            Some(o) => t!("{what} in {name}", what = hint, name = called(a, o)),
            None => hint,
        })
        .on(On::Input, |a, c| {
            dlg!(a, Dlg::Search(s) => {
                s.text.clone_from(&c.text);
                s.at = 0;
            });
            look(a);
        })
        .on(On::Key, move |a, c| {
            let plain = !c.mods.shift && !c.mods.ctrl && !c.mods.meta && !c.mods.alt;
            let step = |by: usize| (at + by) % n.max(1);
            let next = |by: usize| {
                let i = KINDS.iter().position(|k| *k == kind).unwrap_or(0);
                KINDS[(i + by) % KINDS.len()]
            };
            match c.key() {
                // Tab goes into the chat that is picked, the way a browser's address bar goes into a site.
                Some(Key::Tab) if !c.mods.shift => {
                    let Some(i) = &into else { return };
                    only(a, c, Some(i.clone()), false);
                }
                Some(Key::Right) if plain && c.sel.is_empty() && c.sel.end == len => turn(a, c, next(1)),
                Some(Key::Left) if plain && len == 0 => turn(a, c, next(KINDS.len() - 1)),
                Some(Key::Backspace) if one.is_some() && len == 0 => only(a, c, None, false),
                Some(k @ (Key::Down | Key::Up)) => {
                    let to = if *k == Key::Down { step(1) } else { step(n.max(1) - 1) };
                    dlg!(a, Dlg::Search(s) => s.at = to);
                    c.ask(Ask::ScrollTo("picked".into()));
                }
                Some(Key::Enter) => {
                    if let Some((into, on)) = &now {
                        run(a, c, into.as_ref(), on);
                    }
                }
                _ => return,
            }
            c.take();
        });
    let inside = s.one.as_ref().map(|o| {
        span("kin").kid(chat_face(a, o, 18.0)).kid(span("el").kid(called(a, o))).kid(
            button("")
                .label(t!("Search all chats"))
                .tip(t!("Search all chats"))
                .kid(ic("x", 14.0))
                .click(|a, c| only(a, c, None, true)),
        )
    });
    let tabs = div("kt").role("tablist").label(t!("Type")).kids(KINDS.iter().map(|k| {
        let k = *k;
        button("")
            .role("tab")
            .attr("aria-selected", (k == s.kind).to_string())
            .kid(kind_name(k))
            .click(move |a, c| turn(a, c, k))
    }));

    let into_name = hits.get(at).and_then(|h| h.into.as_ref()).map(|i| called(a, i));
    let own = usize::from(rows.first().is_some_and(|r| matches!(r, Row::Hit(_))));
    let none = (n <= own).then(|| {
        let place = [(!all).then(|| kind_name(s.kind)), s.one.as_ref().map(|o| called(a, o))];
        let place = place.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let text = match (typed, s.kind, &s.one) {
            (true, ..) if place.is_empty() => t!("No results for “{text}”", text = s.text.trim()),
            (true, ..) => t!("No results for “{text}” in {place}", text = s.text.trim(), place = place),
            (_, Find::Files, _) => t!("No files yet"),
            (_, Find::Links, _) => t!("No links yet"),
            (_, Find::Messages, _) => t!("No messages yet"),
            (_, _, Some(o)) => t!("Search messages, files and links in {name}", name = called(a, o)),
            _ => String::new(),
        };
        div("kno").key("none").kid(div(if typed { "" } else { "t3" }).kid(text)).kid(
            (typed && (s.one.is_some() || !all)).then(|| {
                btn("s g soft", t!("Search all")).click(|a, c| {
                    turn(a, c, Find::All);
                    only(a, c, None, true);
                })
            }),
        )
    });

    let mut i = 0;
    let list = rows.into_iter().map(|r| match r {
        Row::Head(h) => div("mh").key(format!("head {h}")).kid(h),
        Row::Hit(h) => {
            let (this, on) = (i, i == at);
            i += 1;
            let (into, go) = (h.into.clone(), h.on);
            let e = button("mi")
                .role("option")
                .key(h.key)
                .cls_if(h.text.is_some(), "kmsg")
                .cls_if(on, "hov")
                .attr_if(on, "id", "picked")
                .attr("aria-selected", on.to_string())
                .kid(h.face)
                .on(On::Move, move |a, _| dlg!(a, Dlg::Search(s) => s.at = this))
                .click(move |a, c| run(a, c, into.as_ref(), &go));
            match h.text {
                Some((text, place, time)) => e.kid(
                    span("f1 km")
                        .kid(
                            span("row kl")
                                .kid(span("b5 el").kids(h.title))
                                .kid((!place.is_empty()).then(|| span("t3 el").kid(place)))
                                .kid(span("f1"))
                                .kid(Element::new("time", "t3").css("flex:none;white-space:nowrap").kid(time)),
                        )
                        .kid(span("t2 el kx").kids(text)),
                ),
                None => e
                    .kid(
                        span("f1 row")
                            .css("gap:7px;min-width:0")
                            .kid(span("el").kids(h.title))
                            .kid(h.who.as_ref().and_then(|u| new_tag(a, u)))
                            .kid(h.who.as_ref().and_then(|u| bot_tag(a, u, false))),
                    )
                    .kid(span("ken").kid(on.then(|| cap(ic("corner-down-left", 13.0))))),
            }
        }
    });
    let list: Vec<El<App>> = list.collect();
    let foot = div("kf")
        .kid(span("").kid(t!("Close")).kid(cap("Esc")))
        .kid(
            span("")
                .kid(t!("Change type"))
                .kid(s.text.is_empty().then(|| cap(ic("arrow-left", 13.0))))
                .kid(cap(ic("arrow-right", 13.0))),
        )
        .kid(span("f1"))
        .kid(match into_name {
            Some(n) => Some(span("kfr").kid(span("el").kid(t!("Search in {name}", name = n))).kid(cap("Tab"))),
            None if s.one.is_some() && s.text.is_empty() => {
                Some(span("kfr").kid(t!("Search all chats")).kid(cap(if a.os == Os::Mac {
                    "Delete"
                } else {
                    "Backspace"
                })))
            }
            None => None,
        });
    div("scrim").on(On::Down, |a, _| a.shut()).kid(
        div("dlg kpal")
            .role("dialog")
            .label(t!("Search"))
            .attr("id", "dialog")
            .kid(div("kq").kid(inside).kid(field).kid(ib("x", t!("Close")).click(|a, _| a.shut())))
            .kid(tabs)
            .kid(div("ls sc").attr("id", "found").role("listbox").label(t!("Results")).kids(list).kid(none))
            .kid(foot)
            .on(On::Down, |_, _| {}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_match_from_their_start() {
        assert!(starts("Night Owls", "ow"));
        assert!(starts("Night Owls", "night o"));
        assert!(!starts("Night Owls", "wls"));
        assert!(starts("Zum Köln-Treffen", "koln"));
    }

    #[test]
    fn spaces_between_words_do_not_count() {
        assert_eq!(words("  bring   the map "), "bring the map");
        assert!(has("Bring the\nbig map", "bring the map"));
        assert!(!has("Bring the big map", "bring your map"));
        assert!(has("Anything", ""));
    }

    #[test]
    fn what_was_found_is_marked() {
        let marked = |text: &str, want: &str| {
            mark(text, want).into_iter().find_map(|k| match k {
                Kid::El(e) => e.kids.iter().find_map(|k| if let Kid::Text(t) = k { Some(t.to_string()) } else { None }),
                _ => None,
            })
        };
        assert_eq!(marked("Off to Köln!", "koln").as_deref(), Some("Köln"));
        assert_eq!(marked("Große Straße", "strass").as_deref(), Some("Straß"));
        assert_eq!(marked("Bring the big map", "map bring").as_deref(), Some("map"));
        assert_eq!(marked("Nothing here", "map bring"), None);
        assert_eq!(marked("Ko\u{308}ln", "koln").as_deref(), Some("Ko\u{308}ln"));
        assert_eq!(marked("Cafe\u{301} Olé", "cafe").as_deref(), Some("Cafe\u{301}"));
        assert_eq!(marked("Off to I\u{307}stanbul", "istan").as_deref(), Some("I\u{307}stan"));
        assert_eq!(marked("Köln", "bonn"), None);
        assert_eq!(marked("Köln", ""), None);
    }

    #[cfg(feature = "demo")]
    #[test]
    fn one_letter_can_be_a_word() {
        let mut a = crate::demo::screen("main", (1440.0, 900.0), false).unwrap().app;
        let id = a.cur.clone();
        let m = a.chat_mut(&id).msgs.iter_mut().rfind(|m| !m.text.is_empty() && m.notice.is_none()).unwrap();
        m.text = "我喜欢猫 and don’t 😀".into();
        let key = format!("{id} {}", m.id);
        let finds = |text: &str| {
            let s = Search { text: text.into(), ..Search::default() };
            found(&a, &s).iter().any(|r| matches!(r, Row::Hit(h) if h.key == key))
        };
        for (text, there) in [("猫", true), ("😀", true), ("don't", true), ("狗", false), ("n", false)] {
            assert_eq!(finds(text), there, "{text}");
        }
    }
}
