// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everything about one person, and the lists of people.

use warble_sync::plain::plain;
use warble_ui::{Cx, El, Key, On};

use super::art::{Look, face_with, ic};
use super::bots;
use super::parts::{btn, btn_i, hidden, ib_s, kbd, slide, sw};
use super::tags::{button, div, input, p as para, span};
use crate::app::{App, Item, Net, Open, Popup, dm};
use crate::dialog::Dlg;
use crate::model::{Id, ME, Notify, Person, Role};
use crate::t;

/// The small status text beside a name. With `fit`, a status shows only where there is room to read it, and steps aside
/// instead of being cut to a few letters.
pub fn note(a: &App, u: &str, fit: bool) -> El<App> {
    let text = a.note_of(u);
    let n = text.chars().count();
    let tipped = |e: El<App>| if n > 14 { e.tip(text.clone()) } else { e };
    if fit {
        let want = (n as f32 * 6.6).ceil().min(72.0);
        return span("f1 ntw")
            .cls_if(text.is_empty(), "no")
            .kid(super::tags::i(""))
            .kid(tipped(span("el nt").css(format!("flex-basis:{want}px"))).kid(text.clone()));
    }
    tipped(span("f1 el nt")).kid(text.clone())
}

/// One label says both things that matter: this is a bot, and whose it is. Narrow rows only have room for the first.
pub fn bot_tag(a: &App, u: &str, short: bool) -> Option<El<App>> {
    a.person(u).bot.as_ref()?;
    let whose = bots::owner(a, u);
    Some(if short { span("chip").tip(whose).kid(t!("Bot")) } else { span("chip own").kid(span("el").kid(whose)) })
}

/// Someone you met only now whose name looks like that of someone you know. Every list of people shows it, so that
/// nobody takes one for the other.
pub fn new_tag(a: &App, u: &str) -> Option<El<App>> {
    a.person(u).fresh.then(|| span("chip w").tip(t!("Same name as someone else")).kid(t!("New")))
}

/// Setting your own: type a line and press Enter, or pick a common one. It clears itself after an hour unless you say
/// otherwise.
pub fn note_edit(a: &App) -> El<App> {
    let text = a.note.trim().to_owned();
    let saved = a.me.note.clone();
    let clear = if a.me.clear.is_empty() { t!("1 hour") } else { a.me.clear.clone() };
    let changed = text != saved;
    let field = input("", a.note.clone(), t!("Set a status"))
        .attr("id", "note")
        .label(t!("Your status"))
        .field(|f| f.max = Some(60))
        .on(On::Input, |a, c| a.note.clone_from(&c.text))
        .on(On::Key, |a, c| {
            if c.key() == Some(&Key::Enter) {
                let n = a.note.clone();
                a.save_note(&n, true);
                c.take();
            }
        });
    let save = if changed && !(text.is_empty() && saved.is_empty()) {
        let label = if text.is_empty() { t!("Clear") } else { t!("Save") };
        Some(btn("xs p", label).click(|a, _| {
            let n = a.note.clone();
            a.save_note(&n, true);
        }))
    } else if saved.is_empty() {
        None
    } else {
        Some(ib_s("x", 14.0, t!("Clear status")).click(|a, _| a.save_note("", false)))
    };
    let row = div("row ntr");
    let row = if text.is_empty() {
        row.kids([t!("Be right back"), t!("Getting food"), t!("In a match")].into_iter().map(|q| {
            let n = q.clone();
            button("ntc q").kid(q).click(move |a, _| a.save_note(&n, true))
        }))
    } else {
        // One that is on already says until when.
        let when = Some(&clear).filter(|c| !changed && c.starts_with(&t!("Until {time}", time = "")));
        row.kid(span("t3 xs f1").kid(when.cloned().unwrap_or_else(|| t!("Clear after")))).kids(
            [t!("30 min"), t!("1 hour"), t!("1 day"), t!("Never")].into_iter().map(|c| {
                let (on, v) = (c == clear, c.clone());
                button("ntc")
                    .cls_if(on, "on")
                    .attr("aria-pressed", on.to_string())
                    .kid(c)
                    .click(move |a, _| a.me.clear.clone_from(&v))
            }),
        )
    };
    div("").kid(div("in row nte").kid(ic("message-circle", 16.0)).kid(field).kid(save)).kid(row)
}

/// One popover for a person, the same wherever their name or face is clicked.
pub fn open_person(a: &mut App, c: &Cx, u: &Id, room: Option<&Id>, o: Open) {
    let width = Some(if &**u == ME { 288.0 } else { 268.0 });
    a.open_named(c, Popup::Person { who: u.clone(), room: room.cloned() }, Open { width, ..o }, t!("Person"));
}

/// A line of the popover.
fn line(icon: &'static str, label: impl Into<String>) -> El<App> {
    button("mi").kid(ic(icon, 16.0)).kid(span("f1 el").kid(label.into()))
}

fn sep() -> El<App> {
    div("msep").css("margin:3px 8px")
}

pub fn person(a: &App, u: &Id, room: Option<&Id>) -> El<App> {
    let p = a.person(u);
    let me = &**u == ME;
    let mine = p.bot.as_ref().is_some_and(|b| &*b.owner == ME);
    let on = a.up(u);
    let place = a.in_voice(u);
    let on_call = a.call.as_ref().is_some_and(|c| c.with == *u);
    let role = room.and_then(|r| a.role(r, u));
    // An admin can't touch the owner, nor another admin unless they own the room.
    let own_role = room.and_then(|r| a.role(r, ME)).unwrap_or_default();
    let over = role.is_some() && !me && own_role > Role::Member && role < Some(own_role);
    let name = room.map_or_else(|| p.name.clone(), |r| a.name_in(u, r));

    let mark = if p.blocked { Some(span("chip w").kid(t!("Blocked"))) } else { new_tag(a, u) };
    let status = if me {
        t!("Online")
    } else if p.asked {
        t!("Hasn’t accepted yet")
    } else if mine {
        if on { t!("Online") } else { t!("Turned off") }
    } else if on {
        reached(p)
    } else {
        if p.seen.is_empty() { t!("Offline") } else { t!("Offline, last seen {when}", when = p.seen) }
    };
    let status = match role {
        Some(Role::Owner) => format!("{} · {status}", t!("Owner")),
        Some(Role::Admin) => format!("{} · {status}", t!("Admin")),
        _ => status,
    };
    let look = Look {
        size: 40.0,
        room: room.map_or("", |r| r),
        presence: !p.asked,
        behind: Some("var(--pop)"),
        ..Look::default()
    };
    let top =
        div("row").css("gap:12px;padding:9px 8px 10px").kid(face_with(a, u, look)).kid(
            div("f1")
                .kid(
                    div("row b6")
                        .css("gap:5px;font-size:15px")
                        .kid(span("el").kid(name))
                        .kid(p.verified.then(|| {
                            span("okt").tip(t!("Verified")).label(t!("Verified")).kid(ic("shield-check", 16.0))
                        }))
                        .kid(mark)
                        .kid(bot_tag(a, u, false)),
                )
                .kid(div("xs t3 el").kid(status)),
        );
    let mut e = div("").kid(top);

    if me {
        e = e.kid(note_edit(a)).kid(div("msep"));
        if let Some(r) = room {
            let r = r.clone();
            e = e.kid(line("pencil", t!("Name in this room")).click(move |a, c| a.ask_nick(c, &r)));
        }
        return e.kid(line("user", t!("Edit profile")).click(|a, _| a.settings("profile")));
    }
    if let Some(b) = &p.bot {
        let text = if b.keeps {
            t!("Keeps this room going while people are away.")
        } else if b.about.is_empty() {
            String::new()
        } else if b.commands.is_empty() {
            format!("{}.", b.about)
        } else {
            format!("{}. {}", b.about, t!("Type / to see its commands."))
        };
        e = e.kid((!text.is_empty()).then(|| div("ntf").kid(text)));
    }
    let n = a.note_of(u);
    e = e.kid((!n.is_empty()).then(|| div("ntf").kid(n)));

    let remove = |danger: &'static str| {
        let (u, r) = (u.clone(), room.cloned().unwrap_or_default());
        line(danger, t!("Remove from room")).cls("dg").click(move |a, c| a.ask(c, Dlg::remove(&u, &r)))
    };
    if p.blocked {
        let who = u.clone();
        e = e.kid(div("pbl").kid(t!("You don’t see or hear {name} anywhere.", name = p.name))).kid(
            div("row")
                .css("padding:0 8px 8px")
                .kid(btn("s f1", t!("Unblock")).click(move |a, _| a.unblock(&who, false))),
        );
        if over {
            e = e.kid(sep()).kid(remove("user-minus"));
        }
        return e;
    }

    if place.is_some() || on_call {
        let (u1, u2, u3) = (u.clone(), u.clone(), u.clone());
        let v = p.volume;
        let reset = button("num t3").kid(format!("{v}%")).click(move |a, _| a.set_volume(&u1, 100));
        let reset = if v == 100 { reset } else { reset.tip(t!("Reset to 100%")) };
        e = e.kid(
            div("")
                .css("padding:2px 8px 8px")
                .kid(div("row sm").css("justify-content:space-between").kid(span("t2").kid(t!("Volume"))).kid(reset))
                .kid(slide(v as f32, (0.0, 200.0), t!("Volume for {name}", name = p.name), move |a, x| {
                    a.set_volume(&u2, x as u32);
                }))
                .kid(
                    div("row sm")
                        .css("justify-content:space-between;margin-top:10px")
                        .kid(span("t2").kid(t!("Mute for me")))
                        .kid(sw(p.hush, t!("Mute {name} for me", name = p.name), move |a, on| a.set_hush(&u3, on))),
                ),
        );
    }

    let (u1, u2) = (u.clone(), u.clone());
    let calls = p.bot.is_none() && on && !p.asked && a.net != Net::Off && !on_call;
    e = e
        .kid(
            div("row")
                .css("gap:6px;padding:2px 8px 8px")
                .kid(btn_i("s f1", "message-square", t!("Message")).click(move |a, _| a.dm(&u1)))
                .kid(calls.then(|| {
                    btn_i("s f1", "phone", t!("Call")).click(move |a, c| {
                        a.menu = None;
                        a.ask_call(c, &u2);
                    })
                })),
        )
        .kid(sep());
    if let Some(s) = p.stream.as_ref().filter(|_| !a.watch.contains(u)) {
        let u = u.clone();
        e = e.kid(line("monitor-play", t!("Watch {title}", title = s.title)).click(move |a, _| a.watch(&u)));
    }
    let id = dm(u);
    if !p.asked && a.chat(&id).is_some_and(|c| c.has_words()) {
        let here = a.cur == id;
        e = e.kid(
            line("search", t!("Search messages"))
                .kid(here.then(|| kbd(a, "Ctrl+F")))
                .click(move |a, c| a.open_search(c, Some(id.clone()))),
        );
    }
    if mine {
        e = e.kid(line("settings", t!("Bot settings")).click(|a, _| a.settings("bots")));
    }
    if let Some(b) = p.bot.as_ref().filter(|b| !mine && !b.commands.is_empty()) {
        let (who, quiet) = (u.clone(), b.quiet);
        let l = if quiet { t!("Unmute its questions") } else { t!("Mute its questions") };
        e = e.kid(line(if quiet { "bell" } else { "bell-off" }, l).click(move |a, _| a.quiet_bot(&who, !quiet)));
    }
    if p.bot.is_none() {
        let who = u.clone();
        let l = if p.verified { t!("Safety number") } else { t!("Verify") };
        e = e.kid(line("shield-check", l).click(move |a, c| a.ask(c, Dlg::verify(&who))));
    }
    // Someone in your own voice can be moved to another part of the same room.
    if let (Some(at), Some(v), true) = (&place, &a.voice, over)
        && at.room == v.room
    {
        let room_name = a.room(&at.room).map(|r| r.name.clone()).unwrap_or_default();
        let to: Vec<Id> = a
            .room(&at.room)
            .map(|r| r.voice.iter().map(|(n, _)| n.clone()).filter(|n| *n != at.side).collect())
            .unwrap_or_default();
        for side in to {
            let place = if side.is_empty() { room_name.clone() } else { side.to_string() };
            let (u, r, person) = (u.clone(), at.room.clone(), p.name.clone());
            e = e.kid(line("move-right", t!("Move to {name}", name = place)).key(format!("move {side}")).click(
                move |a, _| {
                    a.move_to(&u, &r, &side);
                    a.menu = None;
                    a.toast(t!("{name} moved to {place}", name = person, place = place));
                },
            ));
        }
    }
    if let (true, Some(r)) = (over, room) {
        if p.fresh {
            let u = u.clone();
            e = e.kid(line("check", t!("Clear the New mark")).click(move |a, _| a.allow_same_name(&u)));
        }
        if p.bot.is_none() {
            let (u, r, is) = (u.clone(), r.clone(), role == Some(Role::Admin));
            let l = if is { t!("Remove as admin") } else { t!("Make admin") };
            e = e.kid(line("crown", l).click(move |a, _| a.set_admin(&r, &u, !is)));
        }
    }
    if p.bot.is_none() {
        let who = u.clone();
        e = e.kid(line("ban", t!("Block")).cls("dg").click(move |a, c| a.ask(c, Dlg::Block { who: who.clone() })));
    }
    if over {
        e = e.kid(remove("user-minus"));
    }
    e
}

pub fn room_items(a: &App, id: &Id) -> Vec<Item> {
    let Some(r) = a.room(id) else { return Vec::new() };
    let i = || id.clone();
    if r.out.is_some() {
        let i = i();
        return vec![
            Item::new(t!("Delete room"))
                .icon("trash-2")
                .danger()
                .on(move |a, c| a.ask(c, Dlg::DeleteRoom { room: i.clone() })),
        ];
    }
    let mine = a.voice.as_ref().is_some_and(|v| v.room == *id);
    let mut out = Vec::new();
    if !mine {
        let i = i();
        out.push(Item::new(t!("Join voice")).icon("volume-2").on(move |a, c| a.ask_join(c, &i, &"".into())));
    }
    let notify = [
        (Notify::All, t!("Every message")),
        (Notify::Mentions, t!("Mentions and replies")),
        (Notify::Nothing, t!("Muted")),
    ]
    .into_iter()
    .map(|(n, l)| {
        let i = i();
        Item::new(l).check(r.notify == n).on(move |a, _| a.set_notify(&i, n))
    })
    .collect();
    let (i1, i2, i3, i4, i5, i6) = (i(), i(), i(), i(), i(), i());
    let quiet = r.muted;
    out.extend([
        Item::new(t!("New side room"))
            .icon("corner-down-right")
            .on(move |a, c| a.ask(c, Dlg::Side { room: i1.clone(), side: None, name: String::new() })),
        Item::sep(),
        Item::new(t!("Search this room"))
            .icon("search")
            .key(if a.cur == *id { "Ctrl+F" } else { "" })
            .on(move |a, c| a.open_search(c, Some(i2.clone()))),
        Item::new(t!("Invite people")).icon("user-plus").on(move |a, c| a.open_invite(c, &i3)),
        Item::new(t!("Name in this room")).icon("pencil").on(move |a, c| a.ask_nick(c, &i4)),
        Item::new(t!("Notifications")).icon(if quiet { "bell-off" } else { "bell" }).sub(notify),
        Item::new(t!("Room settings")).icon("settings").on(move |a, _| a.room_settings("general", &i5)),
        Item::sep(),
        Item::new(t!("Leave room")).icon("log-out").danger().on(move |a, c| {
            a.ask_leave(c, &i6);
        }),
    ]);
    out
}

/// A search box only appears once the list is long enough to need it.
const LONG: usize = 15;

/// Reads like the people in the sidebar: a name, then what they are up to right beside it. The right edge is only ever a
/// role. People first, whoever is around on top, then bots.
pub fn members(a: &App, room: &Id, find: &str) -> El<App> {
    let Some(r) = a.room(room) else { return div("") };
    let want = plain(find.trim());
    let mut all: Vec<&(Id, Role)> = r
        .members
        .iter()
        .filter(|(u, _)| want.is_empty() || format!(" {}", plain(&a.name_in(u, room))).contains(&format!(" {want}")))
        .collect();
    all.sort_by_key(|(u, _)| (a.is_bot(u), !a.up(u)));
    let bots_from = all.iter().position(|(u, _)| a.is_bot(u)).unwrap_or(all.len());
    let row = |(u, role): &&(Id, Role)| {
        let p = a.person(u);
        let up = a.up(u);
        let doing = if p.bot.is_some() {
            bots::owner(a, u)
        } else if p.fresh {
            // Nothing they write about themselves may hide this.
            t!("Same name as someone else")
        } else if !up {
            a.last_seen(u)
        } else {
            a.note_of(u)
        };
        let role = match role {
            Role::Owner => Some(t!("Owner")),
            Role::Admin if p.bot.is_none() => Some(t!("Admin")),
            _ => None,
        };
        let me = &**u == ME;
        let (u1, r1) = (u.clone(), room.clone());
        button("mi")
            .key(u.clone())
            .cls_if(!up, "away")
            .kid(face_with(
                a,
                u,
                Look { size: 24.0, room, presence: true, behind: Some("var(--pop)"), ..Look::default() },
            ))
            .kid(span("el mn").kid(a.name_in(u, room)).kid(me.then(|| span("t3").kid(format!(" {}", t!("(you)"))))))
            .kid((up && p.bot.is_none()).then(|| hidden(t!("Online"))))
            .kid(span("el nt").kid(doing))
            .kid(role.map(|l| span("me").kid(l)))
            .click(move |a, c| open_person(a, c, &u1, Some(&r1), Open::default()))
    };
    let first = all.first().map(|(u, _)| u.clone());
    let r2 = room.clone();
    let search = (r.members.len() > LONG).then(|| {
        input("mq", find, t!("Find a member"))
            .attr("id", "find-member")
            .attr("data-first", "")
            .label(t!("Find a member"))
            .on(On::Input, |a, c| {
                if let Some(Popup::Members { find, .. }) = a.menu.as_mut().map(|m| &mut m.what) {
                    find.clone_from(&c.text);
                }
            })
            .on(On::Key, move |a, c| {
                if let (Some(Key::Enter), Some(u)) = (c.key(), &first) {
                    c.take();
                    open_person(a, c, u, Some(&r2), Open::default());
                }
            })
    });
    let line = (bots_from > 0 && bots_from < all.len()).then(|| div("msep").key("bots"));
    div("mlist").kid(search).kid(
        div("sc")
            .attr("data-grid", "")
            .kids(all[..bots_from].iter().map(row))
            .kid(line)
            .kids(all[bots_from..].iter().map(row))
            .kid(all.is_empty().then(|| div("t3 mno").kid(t!("No results for “{text}”", text = find.trim())))),
    )
}

/// How you reach someone who is online or in a call with you, and how long it takes.
pub fn reached(p: &Person) -> String {
    match p.ms {
        _ if p.how.is_empty() && !p.on => t!("Reconnecting"),
        _ if p.how.is_empty() => t!("Online"),
        0 => p.how.clone(),
        ms => t!("{how}, {ms} ms", how = p.how, ms = ms),
    }
}

/// How you reach everyone you are talking with.
pub fn connections(a: &App) -> El<App> {
    let others: Vec<Id> = match (&a.call, &a.voice) {
        (Some(c), _) => vec![c.with.clone()],
        (None, Some(v)) => a.room(&v.room).map(|r| r.channel(&v.side).to_vec()).unwrap_or_default(),
        _ => Vec::new(),
    };
    let others: Vec<Id> = others.into_iter().filter(|u| &**u != ME).collect();
    // One whose link only just broke may come back by itself.
    let lost = others.iter().find(|u| a.person(u).lost && a.person(u).how.is_empty()).cloned();
    let used = if lost.is_some() { 230 } else { 96 };
    let rows = others.iter().map(|u| {
        let p = a.person(u);
        let how = if p.lost {
            t!("You can’t hear each other")
        } else if p.how == t!("Direct") {
            format!("{}, {}", p.how, p.detail)
        } else if p.how.is_empty() && !p.on {
            t!("Reconnecting")
        } else {
            p.how.clone()
        };
        let look = Look { size: 24.0, behind: Some("var(--pop)"), ..Look::default() };
        let far = p.ms > 80;
        div("row")
            .key(u.clone())
            .css("gap:10px;padding:6px 8px")
            .kid(face_with(a, u, look))
            .kid(div("f1").kid(div("el").kid(p.name.clone())).kid(div("xs t3").kid(how)))
            .kid(if p.lost {
                span("").css("color:var(--warnt)").kid(ic("wifi-off", 16.0))
            } else {
                span("sm num").cls_if(!far, "t2").css_if(far, "color:var(--warnt)").kid(t!("{n} ms", n = p.ms))
            })
    });
    let fix = lost.zip(a.voice.clone()).map(|(u, v)| {
        let why = t!("Both of your routers block direct connections, and nobody else online can pass it on.");
        let act = if a.admin(&v.room) {
            btn("s", t!("Use public relays")).click(move |a, _| a.use_relays(&v.room, &u))
        } else {
            para("").kid(t!("An admin can turn on public relays for this room."))
        };
        div("cfix").kid(para("").kid(why)).kid(act)
    });
    div("")
        .kid(div("mh").kid(t!("How you reach everyone")))
        .kid(div("sc").css(format!("max-height:max(92px,calc(var(--room,600px) - {used}px))")).kids(rows))
        .kid(fix)
        .kid(others.is_empty().then(|| div("t3 sm").css("padding:4px 8px 8px").kid(t!("Nobody else is here yet"))))
        .kid(div("msep"))
        .kid(line("network", t!("Connection settings")).click(|a, _| a.settings("connection")))
}
