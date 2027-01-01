// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The window: its top bar, the sidebar, and the voice card at the bottom of it.

use warble_ui::{Ask, El, On};

use super::art::{Look, face_with, faces, ic, ic_w, room_face, wave};
use super::parts::{btn, btn_i, cap, hidden, ib, ib_s, kbd, left_buttons, pressed, who, window_buttons, with_key};
use super::people::{bot_tag, new_tag, note, open_person, reached, room_items};
use super::tags::{Element, button, div, header, i as italic, main, nav, span};
use super::{chat, settings, setup, streams};
use crate::app::{App, Item, Net, Open, Os, Popup, Theme, VERSION, View, dm};
use crate::cmd::Cmd;
use crate::dialog::Dlg;
use crate::model::{Id, ME};
use crate::t;

/// Watching a stream is one small icon at the end of the person's line. It turns green while you watch, and shows a
/// crossed-out screen when you point at it to stop. That waits until the pointer has left once, so a click to watch never
/// looks like "off".
fn watch_button(a: &App, u: &Id) -> Option<El<App>> {
    let s = a.stream(u)?;
    let on = a.watch.contains(u);
    let name = a.name_here(u);
    let label = if on {
        t!("Stop watching {name}", name = name)
    } else {
        t!("Watch {name}, {title}", name = name, title = s.title)
    };
    let tip =
        if on { t!("Stop watching") } else { t!("Watch {title}, {quality}", title = s.title, quality = s.quality) };
    let (u1, u2) = (u.clone(), u.clone());
    Some(
        button("ib wt")
            .cls_if(on, "on")
            .cls_if(a.just.contains(u), "just")
            .label(label)
            .tip(tip)
            .kid(span("wn").kid(ic("monitor", 14.0)))
            .kid(on.then(|| span("ws").kid(ic("monitor-off", 14.0))))
            .on(On::Leave, move |a, _| {
                a.just.remove(&u1);
            })
            .click(move |a, _| {
                if on {
                    a.just.remove(&u2);
                    a.unwatch(&u2);
                } else {
                    a.just.insert(u2.clone());
                    a.watch(&u2);
                }
            }),
    )
}

fn speaking(a: &App) -> El<App> {
    if a.prefs.say_speaking { span("xs okt b5").kid(t!("speaking")) } else { hidden(t!("speaking")) }
}

/// One person in voice: face, name, why they are quiet, and on the right only what you can press.
fn voice_person(a: &App, u: &Id, room: &Id, side: &Id) -> El<App> {
    let me = &**u == ME;
    let p = a.person(u);
    let (mute, deaf) = if me { (a.mute || a.deaf, a.deaf) } else { (p.mute, p.deaf) };
    let stream = if p.blocked || me { None } else { p.stream.as_ref() };
    // One icon says why you can't hear someone, and it always sits right after their name.
    let off = if p.blocked {
        Some(("ban", t!("Blocked")))
    } else if p.lost {
        Some(("wifi-off", t!("Reconnecting")))
    } else if p.hush {
        Some(("volume-x", t!("Muted for you")))
    } else if deaf {
        Some(("headphone-off", t!("Deafened")))
    } else if mute {
        Some(("mic-off", t!("Muted")))
    } else {
        None
    };
    let shares = if me { a.streams() } else { stream.is_some() };
    let talk = a.talking(u);
    let (u1, r1) = (u.clone(), room.clone());
    let (u2, r2) = (u.clone(), room.clone());
    let name = a.name_in(u, room);
    let row = button("vp")
        .cls_if(me, "me")
        .cls_if(!side.is_empty(), "in2")
        .click(move |a, c| open_person(a, c, &u1, Some(&r1), Open { side: true, ..Open::default() }))
        .menu(move |a, c| open_person(a, c, &u2, Some(&r2), Open::default()))
        .kid(face_with(a, u, Look { size: 20.0, room, talk, ..Look::default() }))
        .kid(span("el").css("flex:0 1 auto").kid(name.clone()))
        .kid(off.as_ref().map(|(i, _)| ic(i, 14.0)))
        .kid(off.map(|(_, l)| hidden(l)))
        .kid(new_tag(a, u))
        .kid(bot_tag(a, u, true))
        .kid(note(a, u, true))
        .kid(talk.then(|| speaking(a)))
        .kid(shares.then(|| hidden(t!("sharing"))))
        .kid((me && a.streams()).then(|| span("").css("margin-right:2px;display:grid").kid(ic("monitor-up", 14.0))))
        .kid(stream.map(|_| span("").css("width:18px;flex:none")));
    let row =
        div("rw keep").key(u.clone()).css("position:relative").kid(row).kid(stream.and_then(|_| watch_button(a, u)));
    if a.admin(room) || me { row.attr("data-drag", format!("{room}:{u}|{name}")) } else { row }
}

/// Someone who isn't in voice and watches a stream. That gives them the keys of the call, so they are listed as well.
fn watcher(a: &App, u: &Id, room: &Id) -> El<App> {
    let (u1, r1) = (u.clone(), room.clone());
    let (u2, r2) = (u.clone(), room.clone());
    let row = button("vp")
        .cls_if(&**u == ME, "me")
        .click(move |a, c| open_person(a, c, &u1, Some(&r1), Open { side: true, ..Open::default() }))
        .menu(move |a, c| open_person(a, c, &u2, Some(&r2), Open::default()))
        .kid(face_with(a, u, Look { size: 20.0, room, ..Look::default() }))
        .kid(span("el").css("flex:0 1 auto").kid(a.name_in(u, room)))
        .kid(new_tag(a, u))
        .kid(ic("eye", 14.0))
        .kid(span("xs t3").css("flex:none").kid(t!("watching")));
    div("rw keep").key(format!("watches {u}")).css("position:relative").kid(row)
}

/// Joining works the same for a room and its side rooms: a click only looks, and Join joins.
fn join(a: &App, room: &Id, side: &Id) -> El<App> {
    let name =
        if side.is_empty() { a.room(room).map(|r| r.name.clone()).unwrap_or_default() } else { side.to_string() };
    let (r, s) = (room.clone(), side.clone());
    let e = button("watch jn")
        .label(t!("Join voice in {name}", name = name))
        .kid(ic("volume-2", 14.0))
        .kid(t!("Join"))
        .click(move |a, c| a.ask_join(c, &r, &s));
    if a.mute || a.deaf { e.tip(t!("Join muted")) } else { e }
}

/// The people under a room.
fn fold(open: bool, kids: Vec<El<App>>) -> El<App> {
    let e = div("rfold").cls_if(open, "o").inert(!open).kid(div("").kid(div("ppl").kids(kids)));
    if open { e } else { e.attr("aria-hidden", "true") }
}

/// Someone who is dragged onto a room or a side room moves there.
fn drop_zone(e: El<App>, room: &Id, side: &Id) -> El<App> {
    let (r1, s1) = (room.clone(), side.clone());
    let (r2, s2) = (room.clone(), side.clone());
    e.on(On::Over, move |a, c| {
        let ours = c.text.split_once(':').is_some_and(|(r, _)| r == &*r1);
        a.drop = ours.then(|| (r1.clone(), s1.clone()));
    })
    .on(On::Drop, move |a, c| {
        a.drop = None;
        let Some((from, rest)) = c.text.split_once(':') else { return };
        let who: Id = rest.split('|').next().unwrap_or_default().into();
        if from == &*r2 && a.in_voice(&who).is_some_and(|p| p.side != s2) {
            a.move_to(&who, &r2, &s2);
        }
    })
}

pub fn room(a: &App, id: &Id) -> El<App> {
    let Some(r) = a.room(id) else { return div("") };
    let sel = a.cur == *id && a.view == View::App;
    let talkers: Vec<Id> = r.talkers().cloned().collect();
    let can = !talkers.is_empty();
    let open = a.unfolded(id);
    let (unread, at) = a.unread(id);
    let quiet = r.muted;
    let un = (unread > 0 || at > 0 || !r.knocks.is_empty()) && !quiet;
    let none: Id = "".into();
    let joins = a.net != Net::Off && !a.is_closed(id) && !a.here(id, "");
    let over = a.drop.as_ref().filter(|(x, _)| x == id).map(|(_, s)| s.clone());

    let (i1, i2, i3) = (id.clone(), id.clone(), id.clone());
    let line = button("nr")
        .cls_if(sel, "sel")
        .cls_if(un, "un")
        .cls_if((quiet || r.out.is_some()) && !sel, "mut")
        .cls_if(over.as_deref() == Some(""), "drop")
        .attr("data-room", id.to_string())
        .attr("id", format!("chat {id}"))
        .attr_if(sel, "aria-current", "true")
        .click(move |a, c| a.look(&i1, c.now))
        .menu(move |a, c| {
            let items = room_items(a, &i2);
            a.items(c, items, Open::default());
        })
        .kid(room_face(a, id, 20.0))
        .kid(span("nm").kid(r.name.clone()))
        .kid(un.then(|| hidden(t!("New messages"))))
        .kid(
            span("rt row")
                .css("gap:6px")
                .kid(quiet.then(|| ic("bell-off", 14.0)))
                .kid(a.comes_back(id).then(|| span("spin").css("width:13px;height:13px")))
                .kid((can && !open).then(|| faces(a, &talkers)))
                .kid((at > 0).then(|| {
                    let label = if at == 1 { t!("1 mention") } else { t!("{n} mentions", n = at) };
                    span("badge").label(label).kid(cap(at, 99))
                })),
        );
    let arrow = can.then(|| {
        let label = if open { t!("Fold {name}", name = r.name) } else { t!("See who is in {name}", name = r.name) };
        button("fx")
            .label(label)
            .attr("aria-expanded", open.to_string())
            .kid(italic(if open { "dn" } else { "" }).kid(ic("chevron-right", 16.0)))
            .click(move |a, _| {
                let open = a.unfolded(&i3);
                a.folds.insert(i3.clone(), !open);
            })
    });
    let head = div("rw")
        .cls_if(can, "cf")
        .cls(if joins { "cj" } else { "keep" })
        .cls_if(open || sel, "op")
        .kid(line)
        .kid(arrow)
        .kid(joins.then(|| join(a, id, &none)));
    let mut kids: Vec<El<App>> = r.channel("").iter().map(|u| voice_person(a, u, id, &none)).collect();
    if can {
        kids.extend(r.watchers.iter().map(|u| watcher(a, u, id)));
    }
    for side in r.sides() {
        let (i4, i5, s5, i6, s6) = (id.clone(), id.clone(), side.clone(), id.clone(), side.clone());
        let more = if a.here(id, side) {
            ib("ellipsis", t!("Side room menu")).attr("aria-haspopup", "menu").click(move |a, c| {
                let items = side_items(a, &i6, &s6);
                a.items(c, items, Open::default());
            })
        } else {
            join(a, id, side)
        };
        let line = div("sr")
            .css_if(over.as_ref() == Some(side), "background:var(--okb)")
            .menu(move |a, c| {
                let items = side_items(a, &i5, &s5);
                a.items(c, items, Open::default());
            })
            .kid(span("cr").kid(ic("corner-down-right", 14.0)))
            .kid(button("f1 el b5").css("color:var(--t1);text-align:left;height:100%").kid(side.clone()).click(
                move |a, _| {
                    if a.cur != i4 || a.view != View::App || a.wide {
                        a.go(&i4);
                    }
                },
            ))
            .kid(more);
        kids.push(
            div("")
                .key(format!("side {side}"))
                .kid(drop_zone(line, id, side))
                .kids(r.channel(side).iter().map(|u| voice_person(a, u, id, side))),
        );
    }
    div("").key(id.clone()).kid(drop_zone(head, id, &none)).kid(fold(open, kids))
}

pub fn side_items(a: &App, room: &Id, side: &Id) -> Vec<Item> {
    let (r, s) = (room.clone(), side.clone());
    let (r2, s2) = (room.clone(), side.clone());
    let first = if a.here(room, side) {
        let name = a.room(room).map(|r| r.name.clone()).unwrap_or_default();
        Item::new(t!("Back to {name}", name = name)).icon("undo-2").on(move |a, _| a.join(&r, &"".into()))
    } else {
        Item::new(t!("Join")).icon("volume-2").on(move |a, c| a.ask_join(c, &r, &s))
    };
    vec![
        first,
        Item::new(t!("Rename"))
            .icon("pencil")
            .on(move |a, c| a.ask(c, Dlg::Side { room: r2.clone(), side: Some(s2.clone()), name: s2.to_string() })),
    ]
}

/// Why you can't hear the friend you are on a call with, if you can't.
fn call_off(a: &App, u: &str) -> Option<(&'static str, String)> {
    let c = a.call.as_ref().filter(|c| &*c.with == u && c.since.is_some())?;
    let p = a.person(&c.with);
    if p.hush {
        Some(("volume-x", t!("Muted for you")))
    } else if p.deaf {
        Some(("headphone-off", t!("Deafened")))
    } else if p.mute {
        Some(("mic-off", t!("Muted")))
    } else {
        None
    }
}

/// How long you have been on, as 4:07 or 1:04:07.
pub fn lasted(seconds: f64) -> String {
    let n = seconds.max(0.0) as u64;
    let (h, m, s) = (n / 3600, n / 60 % 60, n % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn dm_row(a: &App, u: &Id) -> El<App> {
    let id = dm(u);
    let p = a.person(u);
    let sel = a.cur == id && a.view == View::App;
    let (unread, at) = a.unread(&id);
    let on_call = a.call.as_ref().is_some_and(|c| c.with == *u);
    let talk = on_call && a.call.as_ref().is_some_and(|c| c.since.is_some()) && a.talking(u);
    let calls = p.on && p.bot.is_none() && !p.asked && a.net != Net::Off && !on_call;
    let (i1, u2, u3) = (id.clone(), u.clone(), u.clone());
    let row = button("nr")
        .cls_if(sel, "sel")
        .cls_if(unread > 0 || at > 0, "un")
        .attr("id", format!("chat {id}"))
        .attr_if(sel, "aria-current", "true")
        .click(move |a, _| a.go(&i1))
        .menu(move |a, c| open_person(a, c, &u2, None, Open::default()))
        .kid(face_with(a, u, Look { size: 20.0, presence: !talk && !p.asked, talk, ..Look::default() }))
        .kid(span("nm").css("flex:0 1 auto").kid(p.name.clone()))
        .kid((!p.asked).then(|| hidden(if p.on { t!("Online") } else { t!("Offline") })))
        .kid((unread > 0 || at > 0).then(|| hidden(t!("New messages"))))
        .kid(new_tag(a, u))
        .kid(bot_tag(a, u, true))
        .kid(call_off(a, u).map(|(i, l)| span("t2").tip(l).css("display:grid").kid(ic(i, 14.0))))
        .kid(talk.then(|| speaking(a)))
        .kid(note(a, u, true))
        .kid(span("rt row").kid(if on_call {
            Some(span("okt").kid(ic("phone", 14.0)))
        } else {
            (at > 0).then(|| span("badge").kid(cap(at, 99)))
        }));
    div("rw")
        .key(u.clone())
        .kid(row)
        .kid(calls.then(|| span("acts").kid(ib("phone", t!("Call")).click(move |a, c| a.ask_call(c, &u3)))))
}

pub fn voice_card(a: &App) -> Option<El<App>> {
    if let Some(c) = &a.call {
        let answered = c.since.is_some();
        let p = a.person(&c.with);
        let id = dm(&c.with);
        let lost = answered && (p.lost || a.net != Net::Ok);
        let sub = match (answered, a.net == Net::Ok) {
            (false, _) => t!("Calling"),
            (true, false) => t!("Reconnecting"),
            (true, true) if p.lost => t!("Can’t reach {name}", name = a.name(&c.with)),
            _ => reached(p),
        };
        return Some(
            div("vcard")
                .kid(
                    button("go")
                        .click(move |a, _| a.go(&id))
                        .kid(span(if answered { "okt" } else { "t3" }).kid(wave(a, "card", 22.0)))
                        .kid(
                            span("f1")
                                .kid(
                                    span("row")
                                        .css("gap:6px")
                                        .kid(span("el b6").kid(p.name.clone()))
                                        .kid(new_tag(a, &c.with)),
                                )
                                .kid(span("sub").css_if(lost, "color:var(--warnt)").kid(sub)),
                        ),
                )
                .kid(share_button(a))
                .kid(hang_up(t!("End call"), t!("End call")))
                .kid(mic_row(a)),
        );
    }
    let v = a.voice.as_ref()?;
    let room = a.room(&v.room)?;
    let rec = a.net != Net::Ok;
    let mut lost: Vec<&Id> = room.channel(&v.side).iter().filter(|u| a.person(u).lost).collect();
    lost.extend(a.missing.iter().filter(|m| !lost.contains(m)).collect::<Vec<_>>());
    let bad = if rec {
        None
    } else if let [u] = lost[..] {
        Some(t!("Can’t reach {name}", name = a.name(u)))
    } else if !lost.is_empty() {
        Some(t!("Can’t reach {n} people", n = lost.len()))
    } else {
        a.slow.then(|| t!("Slow connection"))
    };
    let warn = rec || bad.is_some();
    let sub = if rec {
        t!("Reconnecting")
    } else if let Some(b) = bad {
        b
    } else if room.channel(&v.side).iter().all(|u| &**u == ME) && v.side.is_empty() {
        // There is no connection that could be good.
        t!("Nobody else is here yet")
    } else if v.side.is_empty() {
        t!("Good connection")
    } else {
        t!("In {name}", name = room.name)
    };
    let title = if v.side.is_empty() { room.name.clone() } else { v.side.to_string() };
    let (r1, r2) = (v.room.clone(), v.room.clone());
    let conn = button("sub el")
        .css("display:block;max-width:100%")
        .css_if(warn, "color:var(--warnt)")
        .attr("data-conn", "1")
        .kid(sub)
        .click(|a, c| {
            let o = Open { width: Some(268.0), up: true, from: Some("vcard"), ..Open::default() };
            a.open_named(c, Popup::Connections, o, t!("Connections"));
        });
    let conn = if rec { conn } else { conn.tip(t!("How you reach everyone")) };
    Some(
        div("vcard")
            .kid(
                button("go")
                    .css("flex:none")
                    .label(t!("Go to {name}", name = room.name))
                    .click(move |a, _| a.go(&r1))
                    .kid(span(if rec { "t3" } else { "okt" }).kid(wave(a, "card", 22.0))),
            )
            .kid(
                div("f1")
                    .css("margin-left:7px")
                    .kid(button("el b6").css("display:block;max-width:100%").kid(title).click(move |a, _| a.go(&r2)))
                    .kid(conn),
            )
            .kid(share_button(a))
            .kid(with_key(a, hang_up(t!("Leave voice"), t!("Leave")), a.key("Leave voice")))
            .kid(mic_row(a)),
    )
}

fn hang_up(label: String, tip: String) -> El<App> {
    button("leave").label(label).tip(tip).kid(ic("phone-off", 16.0)).click(|a, _| a.leave())
}

/// A blocked mic says so, with the way to fix it right there. A missing one only says so.
fn mic_row(a: &App) -> Option<El<App>> {
    if a.mics.is_empty() && !a.mic_blocked {
        return Some(div("shr bad").role("status").kid(span("f1 el").kid(t!("No microphone found"))));
    }
    a.mic_blocked.then(|| {
        let text = if a.call.is_some() { t!("They can’t hear you") } else { t!("Nobody can hear you") };
        div("shr bad")
            .role("alert")
            .kid(span("f1 el").kid(text))
            .kid(button("watch").label(t!("Fix your mic")).kid(t!("Fix")).click(|a, c| a.ask(c, Dlg::MicBlocked)))
    })
}

/// While you share, this button is the whole sign of it: it fills in, its tip names what is shared, and its menu stops it.
pub fn share_button(a: &App) -> El<App> {
    match &a.share {
        Some(s) => pressed(ib("monitor-up", t!("Sharing {title}", title = s.stream.title)), true)
            .cls("live")
            .attr("aria-haspopup", "menu")
            .click(|a, c| {
                let items = share_items(a);
                a.items(c, items, Open { up: true, ..Open::default() });
            }),
        None => with_key(a, ib("monitor-up", t!("Share screen")), a.key("Share screen")).click(|a, c| a.open_share(c)),
    }
}

/// Who watches your stream, in words.
pub fn watchers(a: &App) -> String {
    let names: Vec<String> = a.share.iter().flat_map(|s| &s.stream.watched_by).map(|u| a.name(u)).collect();
    match names.len() {
        0 => t!("Nobody is watching"),
        1 => t!("{name} is watching", name = names[0]),
        _ => t!("{names} are watching", names = who(&names)),
    }
}

pub fn share_items(a: &App) -> Vec<Item> {
    let Some(s) = &a.share else { return Vec::new() };
    let quality = [t!("Auto"), t!("Smooth"), t!("Sharp"), t!("Source")]
        .into_iter()
        .map(|q| {
            Item::new(q.clone()).check(s.stream.quality == q).on(move |a, _| a.set_share(|s| s.quality.clone_from(&q)))
        })
        .collect();
    let sound = if s.stream.sound { (t!("Turn sound off"), "volume-x") } else { (t!("Turn sound on"), "volume-2") };
    let mirror = if a.mirror {
        Item::new(t!("Hide your stream")).icon("eye-off").on(|a, _| a.hide_self())
    } else {
        Item::new(t!("Show your stream")).icon("eye").on(|a, _| a.show_self())
    };
    let mut l = vec![
        Item::head(format!("{}\n{}", t!("Sharing {title}", title = s.stream.title), watchers(a))),
        Item::new(t!("Quality")).icon("sliders-horizontal").value(s.stream.quality.clone()).sub(quality),
        mirror,
        Item::new(t!("Share something else")).icon("monitor").on(|a, c| a.open_share(c)),
        Item::sep(),
        Item::new(t!("Stop sharing")).icon("monitor-x").danger().on(|a, _| a.stop_share()),
    ];
    // Some systems give out no sound, so there is none to turn on.
    if !a.no_stream_sound {
        l.insert(2, Item::new(sound.0).icon(sound.1).on(|a, _| a.set_share(|s| s.sound = !s.sound)));
    }
    l
}

fn device_items(a: &App, mic: bool) -> Vec<Item> {
    let list = if mic { &a.mics } else { &a.speakers };
    let now = if mic { &a.prefs.mic } else { &a.prefs.speakers };
    let mut out = vec![Item::head(if mic { t!("Microphone") } else { t!("Speakers") })];
    let one = |shown: String, name: String| {
        Item::new(shown).check(name == *now).on(move |a, _| {
            a.set(|p| name.clone_into(if mic { &mut p.mic } else { &mut p.speakers }));
        })
    };
    out.push(one(t!("System default"), String::new()));
    out.extend(list.iter().map(|d| one(d.clone(), d.clone())));
    out.push(Item::sep());
    if mic {
        out.push(Item::new(t!("Voice activation")).check(!a.prefs.push).on(|a, _| a.set(|p| p.push = false)));
        out.push(Item::new(t!("Push to talk")).check(a.prefs.push).on(|a, c| a.use_push(c)));
        out.push(Item::sep());
    }
    out.push(Item::new(t!("Voice settings")).icon("settings").on(|a, _| a.settings("voice")));
    out
}

fn account(a: &mut App, c: &warble_ui::Cx) {
    let themes = [(t!("System"), Theme::System), (t!("Light"), Theme::Light), (t!("Dark"), Theme::Dark)]
        .into_iter()
        .map(|(l, th)| Item::new(l).check(a.prefs.theme == th).on(move |a, _| a.set(|p| p.theme = th)))
        .collect();
    let items = vec![
        Item { line: crate::app::Line::Note, ..Item::default() },
        Item::sep(),
        Item::new(t!("Edit profile")).icon("user").on(|a, _| a.settings("profile")),
        Item::new(t!("Your link")).icon("qr-code").on(|a, c| a.ask(c, Dlg::MyLink { ask: false })),
        Item::new(t!("Link a device")).icon("smartphone").on(|a, c| a.ask(c, Dlg::link())),
        Item::sep(),
        Item::new(t!("Theme")).icon("palette").sub(themes),
    ];
    a.items(c, items, Open { up: true, width: Some(288.0), ..Open::default() });
}

fn me_bar(a: &App, rail: bool) -> Vec<El<App>> {
    let bad = a.mic_blocked;
    let muted = a.mute || a.deaf;
    let label = if bad {
        t!("Your mic is blocked")
    } else if a.mics.is_empty() {
        t!("No microphone found")
    } else if muted {
        t!("Unmute")
    } else {
        t!("Mute")
    };
    // That it is pressed says the rest to a screen reader.
    let said = if bad || a.mics.is_empty() { label.clone() } else { t!("Mute") };
    let mic = ib(if muted || bad { "mic-off" } else { "mic" }, said)
        .tip(label)
        .cls_if(muted || bad, "off")
        .cls_if((muted || bad) && a.talking_muted, "heard")
        .attr("aria-pressed", muted.to_string())
        .click(move |a, c| if bad { a.ask(c, Dlg::MicBlocked) } else { a.toggle_mute() })
        .menu(|a, c| {
            let items = device_items(a, true);
            a.items(c, items, Open::default());
        });
    let mic = if bad { mic } else { with_key(a, mic, a.key("Mute")) };
    let ear = ib(if a.deaf { "headphone-off" } else { "headphones" }, t!("Deafen"))
        .tip(if a.deaf { t!("Undeafen") } else { t!("Deafen") })
        .cls_if(a.deaf, "off")
        .attr("aria-pressed", a.deaf.to_string())
        .click(|a, _| a.toggle_deaf())
        .menu(|a, c| {
            let items = device_items(a, false);
            a.items(c, items, Open::default());
        });
    let ear = with_key(a, ear, a.key("Deafen"));
    let gear =
        with_key(a, ib("settings", t!("Settings")), "Ctrl+,").cls_if(a.view == View::Settings, "on").click(|a, c| {
            match a.view {
                // The second click of a double click doesn't close it again.
                View::Settings if c.clicks > 1 => {}
                View::Settings => a.view = View::App,
                _ => a.settings("profile"),
            }
        });
    let name = a.name(ME);
    let look = Look { size: 26.0, presence: true, ..Look::default() };
    if rail {
        let tip = if a.me.note.is_empty() { name.clone() } else { format!("{name}, {}", a.me.note) };
        let me = button("ri")
            .attr("id", "account")
            .label(t!("{name}, account", name = name))
            .tip(tip)
            .kid(face_with(a, ME, look))
            .attr("aria-haspopup", "menu")
            .click(|a, c| account(a, c));
        return vec![mic, ear, gear, me];
    }
    let words = span("f1")
        .css("text-align:left")
        .kid(span("el b5").css("display:block").kid(name))
        .kid((!a.me.note.is_empty()).then(|| span("el xs t3").css("display:block").kid(a.me.note.clone())));
    vec![
        div("mebar")
            .kid(
                button("who")
                    .attr("id", "account")
                    .kid(face_with(a, ME, look))
                    .kid(words)
                    .attr("aria-haspopup", "menu")
                    .click(|a, c| account(a, c)),
            )
            .kid(mic)
            .kid(ear)
            .kid(gear),
    ]
}

fn reminder(a: &App) -> Option<El<App>> {
    let used = !a.rooms.is_empty() || !a.dms.is_empty();
    (used && a.code_here && !a.code_later && a.voice.is_none() && a.call.is_none()).then(|| {
        div("note")
            .kid(div("b6").kid(t!("Save your recovery code")))
            .kid(
                div("t2")
                    .css("margin:1px 0 8px")
                    .kid(t!("24 words that bring you back if you lose this {pc}.", pc = a.os.pc())),
            )
            .kid(
                div("row")
                    .css("gap:6px")
                    .kid(btn("s p", t!("Save it now")).click(|a, c| a.open_recovery(c)))
                    .kid(btn("s g", t!("Later")).click(|a, _| a.code_later = true)),
            )
    })
}

/// Collapsed, the room you are in keeps its people right below it, so the ring still shows who is talking.
fn rail_people(a: &App, room: &Id) -> Option<El<App>> {
    let v = a.voice.as_ref()?;
    let all = a.room(room)?.channel(&v.side).to_vec();
    let top = if all.len() > 6 { &all[..5] } else { &all[..] };
    let more = all.len() - top.len();
    Some(
        div("rpl")
            .kids(top.iter().map(|u| {
                let p = a.person(u);
                let me = &**u == ME;
                let (mute, deaf) = if me { (a.mute, a.deaf) } else { (p.mute, p.deaf) };
                let off = if deaf { Some(t!("deafened")) } else { mute.then(|| t!("muted")) };
                let tip = off.as_ref().map_or_else(|| p.name.clone(), |o| format!("{}, {o}", p.name));
                let (u1, r1, u2, r2) = (u.clone(), room.clone(), u.clone(), room.clone());
                button(if off.is_some() { "off" } else { "" })
                    .key(u.clone())
                    .label(p.name.clone())
                    .tip(tip)
                    .kid(face_with(a, u, Look { size: 20.0, talk: a.talking(u), ..Look::default() }))
                    .click(move |a, c| open_person(a, c, &u1, Some(&r1), Open { side: true, ..Open::default() }))
                    .menu(move |a, c| open_person(a, c, &u2, Some(&r2), Open::default()))
            }))
            .kid((more > 0).then(|| {
                button("more")
                    .label(t!("Show everyone"))
                    .tip(t!("Show everyone"))
                    .kid(format!("+{more}"))
                    .click(|a, _| a.rail = false)
            })),
    )
}

/// One tile of the folded sidebar.
struct Tile {
    id: Id,
    face: El<App>,
    name: String,
    unread: bool,
    at: u32,
    voice: bool,
}

fn tile(a: &App, x: Tile) -> El<App> {
    let sel = a.cur == x.id && a.view == View::App;
    let id = x.id.clone();
    let new = (x.unread || x.at > 0).then(|| t!("New messages"));
    button("ri")
        .attr("id", format!("chat {}", x.id))
        .key(x.id)
        .cls_if(sel, "sel")
        .attr_if(sel, "aria-current", "true")
        .label([x.name.clone()].into_iter().chain(new).collect::<Vec<_>>().join(", "))
        .tip(x.name)
        .kid(x.unread.then(|| span("ud")))
        .kid(x.face)
        .kid(x.voice.then(|| span("vd").kid(ic_w("volume-2", 10.0, 2.6))))
        .kid((x.at > 0).then(|| span("badge").kid(cap(x.at, 9))))
        .click(move |a, _| a.go(&id))
}

fn rail(a: &App) -> Vec<El<App>> {
    let mut foot = div("col").css("align-items:center;gap:4px;padding:8px 0;width:100%").kid(update_row(a, true));
    if a.voice.is_some() || a.call.is_some() {
        let (name, id) = match (&a.call, &a.voice) {
            (Some(c), _) => (a.name(&c.with), dm(&c.with)),
            (None, Some(v)) => {
                let room = a.room(&v.room).map(|r| r.name.clone()).unwrap_or_default();
                (if v.side.is_empty() { room } else { v.side.to_string() }, v.room.clone())
            }
            (None, None) => (String::new(), a.home()),
        };
        foot = foot
            .kid(
                button("ri okt")
                    .label(t!("In voice"))
                    .tip(name)
                    .kid(wave(a, "rail", 22.0))
                    .click(move |a, _| a.go(&id)),
            )
            .kid(share_button(a))
            .kid(hang_up(t!("Leave voice"), t!("Leave")).css("margin:0"))
            .kid(div("rsep"));
    }
    foot = foot.kids(me_bar(a, true));
    match a.view {
        View::Settings => return vec![div("sidel").css("display:contents").kids(settings::nav(a, true)), foot],
        View::Room => return vec![div("sidel").css("display:contents").kids(settings::room_nav(a, true)), foot],
        _ => {}
    }
    let big = "width:36px;height:32px";
    let top = div("col")
        .css("padding:4px 0;gap:1px;align-items:center")
        .kid(with_key(a, ib_s("search", 18.0, t!("Search")), "Ctrl+K").css(big).click(|a, c| a.open_search(c, None)))
        .kid(ib_s("plus", 18.0, t!("New room")).css(big).click(|a, c| a.ask(c, Dlg::new_room())));
    let mut list = div("sb-list sc");
    for (id, r) in &a.rooms {
        let mine = a.voice.as_ref().is_some_and(|v| v.room == *id);
        let (unread, at) = a.unread(id);
        let x = Tile {
            id: id.clone(),
            face: room_face(a, id, 26.0),
            name: r.name.clone(),
            unread: (unread > 0 || at > 0) && !r.muted,
            at,
            voice: !mine && r.talkers().next().is_some(),
        };
        let i = id.clone();
        let e = tile(a, x).menu(move |a, c| {
            let items = room_items(a, &i);
            a.items(c, items, Open::default());
        });
        list = list.kid(
            div(if mine { "rgrp" } else { "rone" })
                .key(id.clone())
                .kid(e)
                .kid(mine.then(|| rail_people(a, id)).flatten()),
        );
    }
    for w in a.waits_in_line() {
        let (id, name) = (w.id.clone(), w.room.clone());
        list = list.kid(
            button("ri")
                .key(format!("wait {id}"))
                .label(t!("Waiting to join {name}", name = name))
                .tip(t!("Waiting to join {name}", name = name))
                .kid(span("").css("opacity:.55").kid(super::art::room_art(&name, &w.art, 26.0)))
                .click(move |a, c| a.ask_waiting(c, &id)),
        );
    }
    list = list.kid(div("rsep"));
    if !a.requests.is_empty() {
        let name = if a.requests.len() > 1 { t!("Message requests") } else { t!("Message request") };
        list = list.kid(tile(
            a,
            Tile {
                id: "req".into(),
                face: ic("user-plus", 18.0),
                name,
                unread: true,
                at: a.requests.len() as u32,
                voice: false,
            },
        ));
    }
    for u in &a.dms {
        let id = dm(u);
        let (unread, at) = a.unread(&id);
        let on_call = a.call.as_ref().is_some_and(|c| c.with == *u && c.since.is_some());
        let off = call_off(a, u);
        let look = if on_call {
            Look { size: 26.0, presence: !a.talking(u), talk: a.talking(u), ..Look::default() }
        } else {
            Look { size: 26.0, presence: true, ..Look::default() }
        };
        let mut face = face_with(a, u, look);
        if on_call {
            face = span("").css(if off.is_some() { "opacity:.5" } else { "opacity:1" }).kid(face);
        }
        let name = off.map_or_else(|| a.name(u), |(_, why)| format!("{}, {}", a.name(u), why.to_lowercase()));
        let who = u.clone();
        list = list.kid(
            tile(a, Tile { id, face, name, unread: unread > 0 || at > 0, at, voice: false })
                .menu(move |a, c| open_person(a, c, &who, None, Open::default())),
        );
    }
    vec![top, div("rsep"), list, foot]
}

/// Open and collapsed are one panel that slides, in step with the streams panel on the right. What is inside keeps its
/// full width and is uncovered, so nothing in it wraps or squeezes on the way.
fn side(a: &App) -> El<App> {
    let label = if a.view == View::App { t!("Rooms and messages") } else { t!("Settings") };
    // A file goes to the chat that is open, so one that is let go on another room here doesn't go anywhere.
    nav("side").cls_if(a.rail, "railc").label(label).attr("data-no-files", "").kid(if a.rail {
        div("sidec").key("rail").cls_if(a.slid, "fresh").kids(rail(a))
    } else {
        div("sidec").key("open").cls_if(a.slid, "fresh").kids(rooms(a))
    })
}

fn rooms(a: &App) -> Vec<El<App>> {
    let mut out = match a.view {
        View::Settings => settings::nav(a, false),
        View::Room => settings::room_nav(a, false),
        _ => {
            let top = div("sb-top").kid(
                button("nr")
                    .kid(ic("search", 18.0))
                    .kid(span("nm").kid(t!("Search")))
                    .kid(kbd(a, "Ctrl+K"))
                    .click(|a, c| a.open_search(c, None)),
            );
            let heading = |l: String, plus: String, f: fn(&mut App, &mut warble_ui::Cx)| {
                div("sb-h").kid(span("f1").attr("role", "heading").kid(l)).kid(ib("plus", plus).click(f))
            };
            let hint = |l: String| div("t3 sm").css("padding:2px 8px").kid(l);
            let mut list = div("sb-list sc")
                .kid(heading(t!("Rooms"), t!("New room"), |a, c| a.ask(c, Dlg::new_room())))
                .kids(a.rooms.iter().map(|(id, _)| room(a, id)))
                .kid(
                    (a.rooms.is_empty() && a.waiting.is_empty()).then(|| hint(t!("Rooms you make or join show here"))),
                );
            for w in a.waits_in_line() {
                let id = w.id.clone();
                list = list.kid(
                    button("nr mut")
                        .key(format!("wait {id}"))
                        .label(t!("Waiting to join {name}", name = w.room))
                        .kid(super::art::room_art(&w.room, &w.art, 20.0))
                        .kid(span("nm").kid(w.room.clone()))
                        .kid(span("rt row").kid(span("spin").css("width:13px;height:13px")))
                        .click(move |a, c| a.ask_waiting(c, &id)),
                );
            }
            list = list.kid(heading(t!("Direct messages"), t!("New message"), |a, c| a.ask(c, Dlg::new_dm())));
            if !a.requests.is_empty() {
                let many = a.requests.len() > 1;
                list = list.kid(
                    button("nr un")
                        .cls_if(&*a.cur == "req" && a.view == View::App, "sel")
                        .kid(ic("user-plus", 18.0))
                        .kid(span("nm").kid(if many { t!("Message requests") } else { t!("Message request") }))
                        .kid(span("badge").kid(a.requests.len().to_string()))
                        .click(|a, _| a.go(&"req".into())),
                );
            }
            list = list
                .kids(a.dms.iter().map(|u| dm_row(a, u)))
                .kid(a.dms.is_empty().then(|| hint(t!("Messages with one person show here"))));
            vec![top, list]
        }
    };
    out.push(
        div("sb-bot").key("foot").kid(update_row(a, false)).kid(reminder(a)).kid(voice_card(a)).kids(me_bar(a, false)),
    );
    out
}

/// Opens the streams on the right. While they are in their own window, it brings them back.
fn live(a: &App, n: usize) -> El<App> {
    let label = if n == 1 { t!("1 stream") } else { t!("{n} streams", n = n) };
    let tip = match &a.grid {
        Some(g) if g.hidden => t!("Show the streams window"),
        Some(_) => t!("Bring the streams back here"),
        None => label.clone(),
    };
    let rest = label.trim_start_matches(&n.to_string()).to_owned();
    button("btn s g")
        .key("live")
        .css_if(a.panel, "background:var(--fill2)")
        .attr("aria-pressed", a.panel.to_string())
        .label(label)
        .tip(tip)
        .kid(ic("monitor", 16.0))
        .kid(span("").kid(n.to_string()).kid(span("hl").kid(rest)))
        .click(|a, c| {
            if c.clicks < 2 {
                a.toggle_streams()
            }
        })
}

fn join_top(a: &App, id: &Id, sides: &[Id]) -> El<App> {
    let quiet = a.mute || a.deaf;
    let label = if quiet { t!("Join muted") } else { t!("Join voice") };
    let (first, rest) = label.split_once(' ').map_or((label.as_str(), ""), |(f, r)| (f, r));
    let words = span("jt").kid(first.to_owned()).kid(span("hl").kid(format!(" {rest}")));
    let i = id.clone();
    let b = button("btn s p")
        .key("join")
        .label(label.clone())
        .tip(label.clone())
        .kid(ic("volume-2", 16.0))
        .kid(words)
        .click(move |a, c| a.ask_join(c, &i, &"".into()));
    if sides.is_empty() {
        // Without its words, the button would otherwise stand on the line of a text that isn't there.
        return span("").key("voice").css("display:flex;margin-left:4px").kid(b);
    }
    let (i, sides) = (id.clone(), sides.to_vec());
    span("split").key("voice").css("margin-left:4px").kid(b).kid(
        button("btn s p")
            .label(t!("Pick a side room"))
            .attr("aria-haspopup", "menu")
            .kid(ic("chevron-down", 14.0))
            .click(move |a, c| {
                let name = a.room(&i).map(|r| r.name.clone()).unwrap_or_default();
                let r = i.clone();
                let mut items = vec![Item::new(name).face(&i).on(move |a, c| a.ask_join(c, &r, &"".into()))];
                items.extend(sides.iter().map(|s| {
                    let (r, s) = (i.clone(), s.clone());
                    Item::new(s.to_string()).icon("corner-down-right").on(move |a, c| a.ask_join(c, &r, &s))
                }));
                a.items(c, items, Open { right: true, ..Open::default() });
            }),
    )
}

fn title(a: &App, id: &Id) -> El<App> {
    let i = id.clone();
    button("title")
        .attr("id", "title")
        .attr("aria-haspopup", "menu")
        .kid(room_face(a, id, 20.0))
        .kid(span("el b6").kid(a.room(id).map(|r| r.name.clone()).unwrap_or_default()))
        .kid(ic("chevron-down", 14.0))
        .click(move |a, c| {
            let items = room_items(a, &i);
            a.items(c, items, Open { width: Some(232.0), ..Open::default() });
        })
}

/// What comes and goes in here has a name of its own. Without one, a click on a button that moved along at that moment
/// would get lost.
fn head(a: &App) -> Vec<El<App>> {
    let plain = |l: String| span("b6").css("padding-left:6px").kid(l);
    match a.view {
        View::Setup => return Vec::new(),
        View::Settings => return vec![plain(t!("Settings"))],
        View::Room => {
            let id = &a.room_set;
            let name = a.room(id).map(|r| r.name.clone()).unwrap_or_default();
            return vec![span("b6 row").css("padding-left:6px;gap:8px").kid(room_face(a, id, 20.0)).kid(name)];
        }
        View::App => {}
    }
    if &*a.cur == "home" {
        return Vec::new();
    }
    if &*a.cur == "req" {
        let many = a.requests.len() > 1;
        if let Some(u) = a.request.as_ref().filter(|u| many && a.requests.contains(u)) {
            return vec![
                button("title t3")
                    .css("flex:none;white-space:nowrap")
                    .kid(t!("Message requests"))
                    .click(|a, _| a.go(&"req".into())),
                span("t3 crs").kid("/"),
                span("b6 el").css("padding-left:8px").kid(a.name(u)),
            ];
        }
        return vec![plain(if many { t!("Message requests") } else { t!("Message request") })];
    }
    if let Some(u) = a.with(&a.cur) {
        return head_dm(a, &u);
    }
    let id = a.cur.clone();
    let Some(r) = a.room(&id) else { return Vec::new() };
    if a.is_closed(&id) {
        return vec![title(a, &id), span("f1")];
    }
    let mine = a.voice.as_ref().is_some_and(|v| v.room == id);
    let shown = a.live(&id).len() + usize::from(a.streams() && mine);
    let n = r.members.len();
    let sides: Vec<Id> = r.sides().cloned().collect();
    let (i1, i2) = (id.clone(), id.clone());
    let mut out = vec![
        title(a, &id),
        button("btn s g")
            .attr("data-mem", "1")
            .attr("id", "members")
            .css("color:var(--t3);font-weight:400")
            .kid(if n == 1 { t!("Only you") } else { t!("{n} members", n = n) })
            .click(move |a, c| {
                let what = Popup::Members { room: i1.clone(), find: String::new() };
                a.open_named(c, what, Open { width: Some(288.0), ..Open::default() }, t!("Members"));
            }),
        span("f1"),
    ];
    if shown > 0 {
        out.push(live(a, shown));
    }
    out.push(
        button("btn s g")
            .key("invite")
            .label(t!("Invite"))
            .tip(t!("Invite"))
            .kid(ic("user-plus", 16.0))
            .kid(span("hl").kid(t!("Invite")))
            .click(move |a, c| a.open_invite(c, &i2)),
    );
    if !mine && a.net != Net::Off {
        out.push(join_top(a, &id, &sides));
    }
    out
}

fn head_dm(a: &App, u: &Id) -> Vec<El<App>> {
    let p = a.person(u);
    let call = a.call.as_ref().filter(|c| c.with == *u);
    let who = u.clone();
    let mut out = vec![
        button("title")
            .attr("id", "title")
            .attr("aria-haspopup", "dialog")
            .kid(face_with(a, u, Look { size: 20.0, presence: !p.asked, behind: Some("var(--bg)"), ..Look::default() }))
            .kid(span("el b6").kid(p.name.clone()))
            .kid(p.verified.then(|| span("okt").label(t!("Verified")).kid(ic("shield-check", 14.0))))
            .kid(new_tag(a, u))
            .kid(bot_tag(a, u, false))
            .kid(ic("chevron-down", 14.0))
            .click(move |a, c| open_person(a, c, &who, None, Open::default())),
    ];
    let say = match call {
        Some(c) => Some(match c.since {
            Some(at) => span("num").kid(lasted(a.now - at)),
            None => span("").kid(t!("Calling")),
        }),
        None if !p.on => Some(span("").kid(a.last_seen(u))),
        None => Some(a.note_of(u)).filter(|n| !n.is_empty()).map(|n| span("").kid(n)),
    };
    out.extend(say.map(|s| span("t3 sm el").key("say").css("padding-left:3px").kid(s)));
    out.push(span("f1").key("rest"));
    if p.on && p.bot.is_none() && !p.asked && a.net != Net::Off {
        if call.is_some() {
            if a.streams() || p.stream.is_some() {
                out.push(live(a, usize::from(a.streams()) + usize::from(p.stream.is_some())));
            }
        } else {
            let who = u.clone();
            out.push(btn_i("s g", "phone", t!("Call")).key("call").click(move |a, c| a.ask_call(c, &who)));
        }
    }
    out
}

/// Everything the app menu holds: behind the name on Windows and Linux, in the menu bar on a Mac.
pub fn app_items() -> Vec<Item> {
    vec![
        Item::new(t!("New room")).icon("plus").on(|a, c| a.ask(c, Dlg::new_room())),
        Item::new(t!("Join with an invite")).icon("link").on(|a, c| a.ask(c, Dlg::join_room())),
        Item::sep(),
        Item::new(t!("Settings")).icon("settings").key("Ctrl+,").on(|a, _| a.settings("profile")),
        Item::new(t!("Keyboard shortcuts")).icon("keyboard").on(|a, _| a.settings("keys")),
        Item::new(t!("About {app}", app = crate::os::NAME)).icon("info").on(|a, _| a.settings("about")),
        Item::sep(),
        Item::new(t!("Quit {app}", app = crate::os::NAME)).icon("power").on(|a, c| a.ask(c, Dlg::Quit)),
    ]
}

fn app_menu(a: &mut App, c: &warble_ui::Cx) {
    a.items(c, app_items(), Open { width: Some(232.0), ..Open::default() });
}

/// Dragging an empty stretch of the top bar moves the window. A double click makes it larger or smaller.
pub fn grip(e: El<App>) -> El<App> {
    e.on(On::Down, |_, c| {
        c.ask(match c.clicks {
            _ if c.right => Ask::WindowMenu,
            2 => Ask::Maximize,
            _ => Ask::MoveWindow,
        });
    })
}

/// The window as a whole.
pub fn shell(a: &App) -> El<App> {
    let setup = a.view == View::Setup;
    let mac = a.os == Os::Mac;
    let rail = a.rail && !setup;
    // First thing in the window and always in the same spot, open or collapsed, on every page.
    let toggle = (!setup).then(|| {
        let e =
            with_key(a, ib_s("panel-left", 18.0, if rail { t!("Show sidebar") } else { t!("Hide sidebar") }), "Ctrl+B")
                .click(|a, c| {
                    if c.clicks < 2 {
                        a.toggle_rail()
                    }
                });
        if mac { e } else { e.menu(|a, c| app_menu(a, c)) }
    });
    let word = if mac || rail {
        None
    } else if setup {
        Some(span("word").kid(crate::os::NAME))
    } else {
        Some(
            button("word")
                .attr("id", "app-menu")
                .label(t!("Warble menu"))
                .attr("aria-haspopup", "menu")
                .tip(t!("Menu"))
                .kid(crate::os::NAME)
                .click(|a, c| app_menu(a, c)),
        )
    };
    // macOS draws its three buttons there.
    let lights = mac.then(|| div("lights").attr("id", "window-buttons").css("width:81px"));
    let left = left_buttons(a, a.maximized);
    let lead = grip(div("lead")).cls_if(setup, "bare").cls_if(left.is_some(), "wide");
    let lead = lead.kid(lights).kid(left.map(|e| e.key("left"))).kid(toggle).kid(word);
    let bare = setup || (a.view == View::App && &*a.cur == "home");
    let fill = setup || a.view != View::App || matches!(&*a.cur, "home" | "req");
    let buttons = window_buttons(a, a.maximized);
    let top = grip(div("head"))
        .cls_if(bare, "bare")
        .cls_if(buttons.is_none(), "free")
        .kids(head(a))
        .kid(fill.then(|| span("f1").key("fill")))
        .kid(buttons.map(|e| e.key("buttons")));

    let mut body = div("body");
    if setup {
        body = body.kid(setup::setup(a));
    } else {
        let over = a.narrow && !a.rail;
        body = body.kid(side(a)).kid(over.then(|| div("cover").key("cover").on(On::Down, |a, _| a.rail = true)));
        body = match a.view {
            // Each page scrolls by itself, so none opens where another one was left.
            View::Settings => body.kid(settings::settings(a).key(format!("settings {}", a.tab))),
            View::Room => body.kid(settings::room_settings(a).key(format!("room {} {}", a.room_set, a.room_tab))),
            _ => {
                let streams = a.panel && (a.one || (a.wide && !a.watch.is_empty()));
                let inside = match &*a.cur {
                    "home" => chat::home(a),
                    "req" => chat::requests(a),
                    _ => chat::chat(a),
                };
                body.kid(
                    main("main")
                        .key("main")
                        .cls_if(streams, "off")
                        .css(format!("--mw:{}px", a.chat_width))
                        .inert(streams)
                        .kid(inside.key(a.cur.clone())),
                )
                .kid(a.panel.then(|| streams::panel(a).key("panel")))
            }
        };
    }
    div("win").role("application").label(crate::os::NAME).kid(header("chrome").kid(lead).kid(top)).kid(body)
}

/// A waiting update sits in one spot at the bottom of the sidebar, on every page.
fn update_row(a: &App, rail: bool) -> Option<El<App>> {
    if a.update.stale {
        let l = t!("You may be missing updates");
        return Some(if rail {
            button("ri").label(l.clone()).tip(l).kid(ic("circle-alert", 18.0)).click(|a, _| a.settings("general"))
        } else {
            button("nr").kid(ic("circle-alert", 18.0)).kid(span("nm").kid(l)).click(|a, _| a.settings("general"))
        });
    }
    if a.update.ready.is_none() && a.update.newer.is_some() && !a.update.coming {
        let l = t!("Update available");
        return Some(if rail {
            button("ri").label(l.clone()).tip(l).kid(ic("download", 18.0)).click(|a, _| a.settings("general"))
        } else {
            button("nr").kid(ic("download", 18.0)).kid(span("nm").kid(l)).click(|a, _| a.settings("general"))
        });
    }
    let next = a.update.ready.as_ref()?;
    let open = |a: &mut App, c: &mut warble_ui::Cx| {
        a.open_named(c, Popup::Update, Open { up: true, width: Some(292.0), ..Open::default() }, t!("Update"));
    };
    let l = t!("Update ready");
    Some(if rail {
        button("ri").attr("id", "update").label(l.clone()).tip(l).kid(ic("download", 18.0)).click(open)
    } else {
        button("nr")
            .attr("id", "update")
            .kid(ic("download", 18.0))
            .kid(span("nm").kid(l))
            .kid(span("t3 xs").kid(next.clone()))
            .click(open)
    })
}

pub fn update_card(a: &App) -> El<App> {
    let next = a.update.ready.clone().unwrap_or_else(|| VERSION.into());
    let text = if a.update.keeps == Some(false) {
        super::settings::starts_fresh()
    } else if a.voice.is_some() || a.call.is_some() {
        t!("You’ll drop out of voice for a few seconds, then rejoin automatically.")
    } else if a.update.keeps.is_none() {
        t!("Takes a few seconds. A test version can’t always open what an older one saved.")
    } else {
        t!("Takes a few seconds. Your rooms stay as they are.")
    };
    div("")
        .css("padding:11px")
        .kid(div("b6").kid(t!("Warble {version} is ready", version = next)))
        .kid(Element::new("p", "t2 sm").css("margin:3px 0 12px").kid(text))
        .kid(
            div("row")
                .css("gap:6px")
                .kid(btn("s p", t!("Restart to update")).click(|a, _| {
                    a.menu = None;
                    a.send(Cmd::Restart);
                }))
                .kid(btn("s g", t!("Later")).click(|a, _| a.menu = None)),
        )
}
