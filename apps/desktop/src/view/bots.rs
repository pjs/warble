// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What bots ask and answer in a chat, and the dialogs for your own bots.

use std::rc::Rc;

use warble_core::is_blank;
use warble_ui::{El, Key, On};

use super::art::{face, ic, ic_w, room_face, still};
use super::chat::{Called, text};
use super::dialogs::{Foot, copy, dialog, enter};
use super::parts::{btn, btn_i, ib, pick_named, seg, with_key};
use super::setup::Step;
use super::tags::{button, div, input, label, p as para, span};
use crate::app::{App, Choose, Form, Item, Os};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, NewBot};
use crate::model::{Att, Command, Filled, Id, Kind, ME, Msg, MyBot, Param, Question};
use crate::{dlg, t, when};

/// One label says both things that matter: this is a bot, and whose it is.
pub fn owner(a: &App, u: &str) -> String {
    match &a.person(u).bot {
        Some(b) if &*b.owner == ME => t!("Your bot"),
        Some(b) => t!("{name}’s bot", name = a.name(&b.owner)),
        None => String::new(),
    }
}

/// The bots in a chat.
pub fn here(a: &App, id: &Id) -> Vec<Id> {
    let all: Vec<Id> = match a.with(id) {
        Some(u) => vec![u],
        None => a.room(id).map(|r| r.members.iter().map(|(u, _)| u.clone()).collect()).unwrap_or_default(),
    };
    all.into_iter().filter(|u| a.is_bot(u)).collect()
}

/// Every command the bots in a chat answer to, bot by bot.
pub fn commands(a: &App, id: &Id) -> Vec<(Id, Command)> {
    here(a, id)
        .into_iter()
        .filter(|u| a.up(u))
        .flat_map(|u| {
            let l = a.person(&u).bot.as_ref().map(|b| b.commands.clone()).unwrap_or_default();
            l.into_iter().map(move |c| (u.clone(), c))
        })
        .collect()
}

// ---- a question from a bot ----

/// Whether a field holds something it can't take.
pub fn wrong(f: &Param, v: &str) -> bool {
    let v = v.trim();
    match f.kind {
        Kind::Number { min, max } => !v.is_empty() && !v.parse::<i64>().is_ok_and(|n| n >= min && n <= max),
        Kind::When => !v.is_empty() && when::read(v, when::now()).is_none(),
        _ => false,
    }
}

/// Whether every field that has to be filled in is, and with something that makes sense.
pub fn filled(fields: &[Param], values: &[String]) -> bool {
    fields.iter().enumerate().all(|(i, f)| {
        let v = values.get(i).map_or("", |v| v.trim());
        (f.optional || !v.is_empty()) && !wrong(f, v)
    })
}

/// What goes to the bot.
pub fn fill(f: &Param, v: &str) -> Filled {
    let v = v.trim();
    match f.kind {
        Kind::Person if !v.is_empty() => Filled::Person(v.into()),
        Kind::File if !v.is_empty() => Filled::File(v.into()),
        Kind::When => when::read(v, when::now()).map_or_else(|| Filled::Text(String::new()), Filled::Time),
        _ => Filled::Text(v.to_owned()),
    }
}

/// How a value reads in a message.
pub fn said(a: &App, chat: &str, v: &Filled) -> String {
    match v {
        Filled::Text(s) => s.clone(),
        Filled::Person(p) => a.name_in(p, chat),
        Filled::File(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        Filled::Time(t) => when::moment(*t, when::now()),
    }
}

/// The people a field can name.
fn people(a: &App, chat: &str) -> Vec<(String, String)> {
    let all: Vec<Id> = match a.with(chat) {
        Some(u) => vec![ME.into(), u],
        None => a.room(chat).map(|r| r.members.iter().map(|(u, _)| u.clone()).collect()).unwrap_or_default(),
    };
    let mut all: Vec<(String, String)> = all
        .into_iter()
        .map(|u| {
            let name = a.name_in(&u, chat);
            let name = if a.person(&u).fresh { format!("{name} ({})", t!("New")) } else { name };
            (u.to_string(), name)
        })
        .collect();
    all.sort_by_cached_key(|x| warble_core::by_name(&x.1));
    all
}

/// The same fields serve a bot's question and its commands.
fn field(a: &App, chat: &str, f: &Param, v: &str, id: String, set: impl Fn(&mut App, String) + 'static) -> El<App> {
    let set = Rc::new(set);
    let bad = wrong(f, v);
    let s = set.clone();
    let control = match f.kind {
        Kind::Pick => {
            // What may be left out can also be taken back.
            let none = (f.optional && f.start.is_empty()).then(|| (String::new(), t!("None")));
            let all = none.into_iter().chain(f.options.iter().map(|o| (o.clone(), o.clone())));
            pick_named(v, all.collect(), v, &f.name, move |a, v| s(a, v.to_owned())).attr("id", id)
        }
        Kind::Switch => {
            let l = vec![("yes".to_owned(), t!("Yes"), None), ("no".to_owned(), t!("No"), None)];
            seg(&v.to_owned(), l, f.name.clone(), move |a, v| s(a, v)).attr("id", id)
        }
        Kind::Person => {
            let hint = if f.hint.is_empty() { t!("Choose") } else { f.hint.clone() };
            pick_named(v, people(a, chat), &hint, &f.name, move |a, v| s(a, v.to_owned())).attr("id", id)
        }
        Kind::File => {
            let name = std::path::Path::new(v).file_name().map(|n| n.to_string_lossy().into_owned());
            button("pick")
                .attr("id", id)
                .kid(span("el").kid(name.unwrap_or_else(|| t!("Choose file"))))
                .kid(ic("paperclip", 14.0))
                .click(move |a, _| {
                    let s = s.clone();
                    a.choose.push(Choose::File(Rc::new(move |a, p| s(a, p.display().to_string()))));
                })
        }
        Kind::When => {
            let hint = if f.hint.is_empty() { t!("Tomorrow, {time}", time = when::evening()) } else { f.hint.clone() };
            input("in", v, hint)
                .cls_if(bad, "bad")
                .attr("id", id)
                .attr_if(bad, "aria-invalid", "true")
                .label(f.name.clone())
                .on(On::Input, move |a, c| s(a, c.text.clone()))
        }
        _ => input("in", v, f.hint.clone())
            .cls_if(bad, "bad")
            .attr("id", id)
            .attr_if(bad, "aria-invalid", "true")
            .label(f.name.clone())
            .on(On::Input, move |a, c| s(a, c.text.clone())),
    };
    let limits = match f.kind {
        Kind::Number { min, max } if bad => Some(div("hint badt bfe").kid(t!("{min} to {max}", min = min, max = max))),
        Kind::When if bad => Some(div("hint badt bfe").kid(t!("Such as tomorrow, {time}", time = when::evening()))),
        _ => None,
    };
    div("bf")
        .cls_if(matches!(f.kind, Kind::Number { .. }), "nm")
        .cls_if(matches!(f.kind, Kind::When), "wh")
        .kid(label("lab").kid(f.name.clone()).kid(f.optional.then(|| span("t3").kid(format!(", {}", t!("optional"))))))
        .kid(control)
        .kid(limits)
}

/// The beginning of a long answer. All of it is there again when someone changes it.
fn short(s: &str) -> String {
    const MOST: usize = 300;
    match s.char_indices().nth(MOST) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s.to_owned(),
    }
}

/// Changes a question in place.
fn change(a: &mut App, chat: &str, msg: &str, n: usize, f: impl FnOnce(&mut Question)) {
    if let Some(Att::Ask(q)) = a.chat_mut(chat).msg_mut(msg).and_then(|m| m.files.get_mut(n)) {
        f(q);
    }
}

/// It only asks. Nobody joins or opens anything until they press the button themselves.
pub fn question(a: &App, m: &Msg, chat: &Id, n: usize, q: &Question) -> El<App> {
    let own = a.person(&m.who).bot.as_ref().map(|b| a.name(&b.owner)).unwrap_or_default();
    // Nobody hears an answer once the bot isn't here any more, or you aren't.
    let gone = a.is_closed(chat) || own.is_empty();
    let shut = q.closed.is_some() || gone;
    let at = (chat.clone(), m.id.clone());
    let mut b = div("bqb").kid(div("").kid(div("b6").kid(q.title.clone())).kid(
        (!q.text.is_empty()).then(|| div("t2").css("margin-top:1px").kid(text(&q.text, false, &Called::new(a, chat)))),
    ));
    if !q.choices.is_empty() {
        b = b.kid(div("col").css("gap:6px").kids(q.choices.iter().enumerate().map(|(i, o)| {
            let on = o.who.iter().any(|u| &**u == ME);
            let (c, m) = at.clone();
            let some = &o.who[..o.who.len().min(3)];
            button("bqo")
                .key(o.text.clone())
                .cls_if(on, "on")
                .cls_if(shut && q.won == Some(i), "won")
                .attr("aria-pressed", on.to_string())
                .disabled(shut)
                .kid(span("rd").cls_if(on, "on"))
                .kid(span("f1 el").css("text-align:left").kid(o.text.clone()))
                .kid(
                    (!some.is_empty())
                        .then(|| span("faces").kids(some.iter().map(|u| face(a, u, 18.0).key(u.clone())))),
                )
                .kid(span("num t3 bqn").kid(if o.who.is_empty() { String::new() } else { o.who.len().to_string() }))
                .click(move |a, _| {
                    change(a, &c, &m, n, |q| {
                        for (j, o) in q.choices.iter_mut().enumerate() {
                            o.who.retain(|u| &**u != ME);
                            if j == i && !on {
                                o.who.push(ME.into());
                            }
                        }
                    });
                    a.send(Cmd::Vote { chat: c.clone(), msg: m.clone(), choice: (!on).then_some(i) });
                })
        })));
    }
    if !q.fields.is_empty() && q.sent.is_none() {
        let fields = q.fields.iter().enumerate().map(|(i, f)| {
            let (c, m) = at.clone();
            let v = q.draft.get(i).map_or(f.start.as_str(), String::as_str);
            field(a, chat, f, v, format!("q {} {n} {i}", at.1), move |a, v| {
                change(a, &c, &m, n, |q| {
                    if q.draft.len() < q.fields.len() {
                        q.draft = q.fields.iter().map(|f| f.start.clone()).collect();
                    }
                    q.draft[i] = v;
                });
            })
        });
        let ready = if q.draft.is_empty() {
            filled(&q.fields, &q.fields.iter().map(|f| f.start.clone()).collect::<Vec<_>>())
        } else {
            filled(&q.fields, &q.draft)
        };
        let (c, m) = at.clone();
        let send = Rc::new(move |a: &mut App| {
            let mut values = Vec::new();
            change(a, &c, &m, n, |q| {
                if q.draft.is_empty() {
                    q.draft = q.fields.iter().map(|f| f.start.clone()).collect();
                }
                values = q.fields.iter().zip(&q.draft).map(|(f, v)| fill(f, v)).collect();
            });
            let sent = values.iter().map(|v| said(a, &c, v)).collect();
            change(a, &c, &m, n, |q| (q.sent, q.was) = (Some(sent), None));
            a.send(Cmd::Answer { chat: c.clone(), msg: m.clone(), values });
        });
        let go = send.clone();
        let done = btn("s p", t!("Send answer")).disabled(!ready || shut).click(move |a, _| go(a));
        let all = div("col").css("gap:12px").kids(fields).kid(div("row").kid(span("f1")).kid(done));
        b = b.kid(all.on(On::Key, move |a, c| {
            if c.typing && ready && !shut && c.key() == Some(&Key::Enter) {
                send(a);
            } else {
                c.pass();
            }
        }));
    }
    if let Some(s) = &q.sent {
        let (c, m) = at.clone();
        let said: Vec<&str> = s.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
        let said = short(&said.join(", "));
        let again = btn("s g", t!("Change")).click(move |a, _| change(a, &c, &m, n, |q| q.was = q.sent.take()));
        b = b.kid(div("bqs").kid(ic("check", 16.0)).kid(span("f1").kid(said)).kid((!shut).then_some(again)));
    }
    let (icon, about) = match &q.closed {
        Some(why) => ("lock", why.clone()),
        None if gone => ("lock", t!("Closed")),
        None if q.only => ("eye-off", t!("Only you see this. Your answer goes to {name}’s bot.", name = own)),
        None if !q.open => ("eye-off", t!("Your answer goes to {name}’s bot. Nobody else sees it.", name = own)),
        None => ("eye", t!("Everyone here sees the answers.")),
    };
    let voice = q.voice.clone().filter(|_| !shut).map(|r| {
        if a.voice.as_ref().is_some_and(|v| v.room == r) {
            span("t3").kid(t!("You’re in voice"))
        } else {
            btn_i("s", "volume-2", t!("Join voice")).click(move |a, c| a.ask_join(c, &r, &"".into()))
        }
    });
    let stream = q.stream.clone().filter(|u| !shut && a.stream(u).is_some()).map(|u| {
        if a.watch.contains(&u) {
            span("t3").kid(t!("You’re watching"))
        } else {
            btn_i("s", "play", t!("Watch")).click(move |a, c| a.start_stream(&u, c.now))
        }
    });
    // Whoever answers hears who sees it before they do.
    let heard = [&*q.text, &about].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
    b = b.role("group").label(heard);
    b = b.kid(div("row t3 bqf").css("gap:7px").kid(ic(icon, 14.0)).kid(span("f1").kid(about)).kid(voice).kid(stream));
    div("bq")
        .kid(
            (q.pictured || q.picture.is_some()).then(|| {
                div("").css("position:relative;height:132px").kid(q.picture.as_ref().map(|p| still(p, "scene")))
            }),
        )
        .kid(b)
}

// ---- commands ----

/// What a command's field offers while someone types in it.
pub fn suggestions(f: &Form) -> Vec<String> {
    let Some(i) = f.focus.filter(|_| !f.done) else { return Vec::new() };
    let (Some(p), Some(v)) = (f.command.params.get(i), f.values.get(i)) else { return Vec::new() };
    if p.kind == Kind::Pick {
        return Vec::new();
    }
    if p.suggests {
        // The bot has looked at what is typed already.
        return p.options.iter().filter(|x| *x != v).cloned().collect();
    }
    let want = v.trim().to_lowercase();
    p.options.iter().filter(|x| *x != v && x.to_lowercase().contains(&want)).cloned().collect()
}

fn run(a: &mut App, c: &mut warble_ui::Cx) {
    let Some(f) = &a.form else { return };
    if !filled(&f.command.params, &f.values) {
        return;
    }
    let f = a.form.take().unwrap_or_default();
    a.run_command(&f);
    c.focus("composer");
}

fn take(a: &mut App, x: &str) {
    if let Some(f) = &mut a.form {
        if let Some(i) = f.focus {
            x.clone_into(&mut f.values[i]);
        }
        (f.hi, f.done) = (0, true);
    }
}

/// A command you picked takes over the message box until you send it or press Esc.
pub fn form(a: &App) -> El<App> {
    let Some(f) = &a.form else { return div("") };
    let list = suggestions(f);
    let n = list.len().max(1);
    let hints = (!list.is_empty()).then(|| {
        div("sugg").key("hints").role("listbox").label(t!("Suggestions")).kids(list.iter().enumerate().map(|(i, x)| {
            let on = i == f.hi % n;
            let v = x.clone();
            button("mi")
                .key(x.clone())
                .role("option")
                .attr("aria-selected", on.to_string())
                .attr("data-keep-focus", "")
                .cls_if(on, "hov")
                .kid(ic("search", 16.0))
                .kid(span("el").kid(x.clone()))
                .on(On::Enter, move |a, _| {
                    if let Some(f) = &mut a.form {
                        f.hi = i;
                    }
                })
                .click(move |a, _| take(a, &v))
        }))
    });
    let quit = |a: &mut App, c: &mut warble_ui::Cx| {
        a.form = None;
        c.focus("composer");
    };
    let fields = f.command.params.iter().enumerate().map(|(i, p)| {
        let e = field(a, &f.chat, p, &f.values[i], format!("form {i}"), move |a, v| {
            let Some(f) = &mut a.form else { return };
            f.values[i].clone_from(&v);
            (f.hi, f.done) = (0, false);
            let p = &f.command.params[i];
            let what = p.suggests.then(|| Cmd::Typing {
                chat: f.chat.clone(),
                bot: f.bot.clone(),
                command: f.command.name.clone(),
                param: p.name.clone(),
                text: v,
            });
            if let Some(w) = what {
                a.send(w);
            }
        });
        div("").css("display:contents").key(p.name.clone()).kid(e).on(On::Focus, move |a, c| {
            if let Some(f) = a.form.as_mut().filter(|f| f.focus != Some(i)) {
                (f.focus, f.done) = (Some(i), false);
            }
            c.pass();
        })
    });
    let off = !filled(&f.command.params, &f.values);
    div("cf0")
        .key("form")
        .kid(hints)
        .kid(
            div("row")
                .css("gap:8px")
                .kid(face(a, &f.bot, 20.0))
                .kid(span("b6").kid(format!("/{}", f.command.name)))
                .kid(span("t2 el f1").kid(f.command.about.clone()))
                .kid(with_key(a, ib("x", t!("Cancel")), "Esc").click(quit)),
        )
        .kid(
            div("cff").kids(fields).kid(
                button("send")
                    .attr("id", "form-send")
                    .label(t!("Send"))
                    .tip(t!("Send"))
                    .attr("data-key", a.keys("Enter"))
                    .disabled(off)
                    .kid(ic_w("arrow-up", 18.0, 2.0))
                    .click(run),
            ),
        )
        .on(On::Key, move |a, c| {
            let list = a.form.as_ref().map(suggestions).unwrap_or_default();
            let n = list.len();
            let hi = a.form.as_ref().map_or(0, |f| f.hi);
            let turn = |a: &mut App, by: usize| {
                if let Some(f) = &mut a.form {
                    f.hi = (f.hi + by) % n;
                }
            };
            match c.key() {
                Some(Key::Down) if n > 0 => turn(a, 1),
                Some(Key::Up) if n > 0 => turn(a, n - 1),
                Some(Key::Enter) if n > 0 => take(a, &list[hi % n]),
                // On a button, it presses that.
                Some(Key::Enter) if c.typing => run(a, c),
                Some(Key::Escape) if n > 0 => {
                    if let Some(f) = &mut a.form {
                        f.done = true;
                    }
                }
                Some(Key::Escape) => quit(a, c),
                _ => return,
            }
            c.take();
        })
}

// ---- your own bots ----

fn bot<'a>(a: &'a App, id: &Id) -> Option<&'a MyBot> {
    a.bots.iter().find(|b| b.id == *id)
}

/// The menu on one of your bots.
pub fn manage(a: &App, id: &Id) -> Vec<Item> {
    let Some(b) = bot(a, id) else { return Vec::new() };
    let i = || id.clone();
    let (i1, i2, i3, i4, i5) = (i(), i(), i(), i(), i());
    let mut l = Vec::new();
    if !b.fresh {
        l.push(Item::new(t!("Rooms")).icon("message-square").on(move |a, c| {
            let rooms = bot(a, &i1).map(|b| b.rooms.clone()).unwrap_or_default();
            a.ask(c, Dlg::BotRooms { id: i1.clone(), rooms });
        }));
    }
    l.push(Item::new(t!("Log")).icon("scroll-text").on(move |a, c| a.ask(c, Dlg::BotLog { id: i2.clone() })));
    l.push(Item::new(t!("Rename")).icon("pencil").on(move |a, c| {
        let name = a.name(&i3);
        a.ask(c, Dlg::BotName { id: i3.clone(), name });
    }));
    if b.host.is_empty() {
        l.push(Item::new(t!("Open folder")).icon("folder-open").on(move |a, _| {
            a.send(Cmd::OpenBotsFolder(Some(i4.clone())));
        }));
    }
    l.push(Item::sep());
    l.push(Item::new(t!("Remove")).icon("trash-2").danger().on(move |a, c| a.ask(c, Dlg::BotGone { id: i5.clone() })));
    l
}

fn rooms_of(d: &mut Option<Dlg>) -> Option<&mut Vec<Id>> {
    match d {
        Some(Dlg::NewBot(b)) => Some(&mut b.rooms),
        Some(Dlg::BotOn { rooms, .. } | Dlg::BotRooms { rooms, .. }) => Some(rooms),
        _ => None,
    }
}

/// The rooms a bot may be in.
fn room_list(a: &App, picked: &[Id]) -> El<App> {
    let all = a.rooms.iter().filter(|(_, r)| r.out.is_none());
    if all.clone().next().is_none() {
        return para("t2").kid(t!("You aren’t in a room yet."));
    }
    div("lbt").kid(span("lab").kid(t!("Rooms"))).kid(div("sc bqr").kids(all.map(|(id, r)| {
        let on = picked.contains(id);
        let i = id.clone();
        button("mi")
            .key(id.clone())
            .role("checkbox")
            .attr("aria-checked", on.to_string())
            .kid(room_face(a, id, 22.0))
            .kid(span("f1 el").css("text-align:left").kid(r.name.clone()))
            .kid(span("ck").cls_if(on, "on").kid(ic_w("check", 14.0, 2.6)))
            .click(move |a, _| {
                if let Some(l) = rooms_of(&mut a.dlg) {
                    if on { l.retain(|x| *x != i) } else { l.push(i.clone()) }
                }
            })
    })))
}

/// The languages a new bot can start in.
pub const LANGUAGES: [&str; 3] = ["Python", "JavaScript", "Rust"];

/// Made on this computer, a new bot starts turned off. For another one, you get a code to type there, and approve it
/// when it asks.
pub fn new_bot(a: &App, b: &NewBot) -> El<App> {
    let pc = a.os.pc();
    let name = b.name.trim().to_owned();
    match b.step {
        3 => {
            let d = dialog(t!("{host} wants to run {name}", host = b.host, name = name), 440.0)
                .sub(t!("It used the code you just made. If that wasn’t you, don’t allow it."))
                .kid(
                    div("box row")
                        .css("gap:14px;padding:14px 16px;margin-top:6px")
                        .kid(span("t2").kid(ic_w("server", 22.0, 1.5)))
                        .kid(
                            div("f1")
                                .kid(div("b5").kid(b.host.clone()))
                                .kid(div("t3 sm").kid(b.host_about.clone())),
                        ),
                );
            let refuse = |a: &mut App, _: &mut warble_ui::Cx| {
                a.send(Cmd::AllowBot(false));
                a.shut();
            };
            Foot::new().no(t!("Don’t allow")).skip(refuse).ok(d, t!("Allow"), |a, _| a.allow_bot())
        }
        2 => dialog(t!("Type this on the other computer"), 460.0)
            .sub(t!(
                "In Warble there, choose “I already use Warble”, then “Run my bot”. If you’re signed in there, open Settings, Bots instead. For Docker or Unraid, paste it into the container’s settings."
            ))
            .kid(
                div("box row")
                    .css("gap:8px;padding:14px 12px 14px 20px;margin-top:6px")
                    .kid(span("f1 bcode").kid(b.code.as_str()))
                    .kid(copy(b.code.as_str(), t!("Copy"), "p")),
            )
            .kid(div("row t3 sm").css("gap:8px").kid(ic("clock", 14.0)).kid(t!("Works once, for the next hour")))
            .foot(span("spin"))
            .foot(span("t2 sm f1").kid(t!("Waiting for the other computer")))
            .foot(btn("g", t!("Cancel")).click(|a, _| {
                a.send(Cmd::AllowBot(false));
                a.shut();
            }))
            .show(),
        1 => {
            let d = dialog(t!("Where should {name} be?", name = name), 440.0)
                .sub(t!("It can read everything in the rooms you pick, and so can whoever runs that computer."))
                .kid(room_list(a, &b.rooms));
            Foot::new()
                .no(t!("Back"))
                .skip(|a, c| {
                    dlg!(a, Dlg::NewBot(b) => b.step = 0);
                    c.focus("first");
                })
                .off(b.rooms.is_empty())
                .ok(d, t!("Get a code"), |a, c| {
                    a.lock(c, t!("Warble wants to add a bot."), |a, _| {
                        let Some(Dlg::NewBot(b)) = &mut a.dlg else { return };
                        b.step = 2;
                        let (name, rooms) = (b.name.trim().to_owned(), b.rooms.clone());
                        a.send(Cmd::BotCode { name, rooms });
                    });
                })
        }
        _ => {
            let next = |a: &mut App, _: &mut warble_ui::Cx| {
                let Some(Dlg::NewBot(b)) = &mut a.dlg else { return };
                if is_blank(&b.name) {
                    return;
                }
                if b.away {
                    b.step = 1;
                } else {
                    let b = b.clone();
                    a.make_bot(b.name.trim(), LANGUAGES[b.language]);
                }
            };
            let place = |away: bool, icon: &'static str, title: String, about: String| {
                let on = b.away == away;
                button("choice")
                    .role("radio")
                    .attr("aria-checked", on.to_string())
                    .css("padding:10px 14px")
                    .kid(ic(icon, 20.0))
                    .kid(
                        span("f1")
                            .kid(span("").css("display:block").kid(title))
                            .kid(span("t3 sm").kid(about)),
                    )
                    .kid(span("rd").cls_if(on, "on"))
                    .click(move |a, _| dlg!(a, Dlg::NewBot(b) => b.away = away))
            };
            let first = input("in", b.name.clone(), "Scorekeeper")
                .attr("id", "first")
                .label(t!("Name"))
                .field(|f| f.max = Some(32))
                .on(On::Input, |a, c| dlg!(a, Dlg::NewBot(b) => b.name.clone_from(&c.text)));
            let languages = LANGUAGES.iter().enumerate().map(|(i, l)| (i, (*l).to_owned(), None)).collect();
            let d = dialog(t!("New bot"), 440.0)
                .kid(div("").kid(label("lab").kid(t!("Name"))).kid(enter(first, next)))
                .kid(
                    div("").kid(span("lab").kid(t!("Where it runs"))).kid(
                        div("col")
                            .role("radiogroup")
                            .label(t!("Where it runs"))
                            .css("gap:6px")
                            .kid(place(
                                false,
                                if a.os == Os::Mac { "laptop" } else { "monitor" },
                                t!("This {pc}", pc = pc),
                                t!("Online while this {pc} is on", pc = pc),
                            ))
                            .kid(place(
                                true,
                                "server",
                                t!("Another computer"),
                                t!("A spare PC, a NAS or a Raspberry Pi that stays on"),
                            )),
                    ),
                )
                .kid((!b.away).then(|| {
                    div("")
                        .kid(span("lab").kid(t!("Language")))
                        .kid(seg(&b.language, languages, t!("Language"), |a, v| {
                            dlg!(a, Dlg::NewBot(b) => b.language = v);
                        }))
                        .kid(para("hint").css("margin-top:8px").kid(t!(
                            "You get a small working bot to change, with a guide that AI coding tools can follow."
                        )))
                }));
            let ok = if b.away { t!("Continue") } else { t!("Create bot") };
            Foot::new().off(name.is_empty()).ok(d, ok, next)
        }
    }
}

/// Turning a bot on is always a person's choice, made here. The first time, Warble says what a bot can do.
pub fn turn_on(a: &App, id: &Id, picked: &[Id]) -> El<App> {
    let name = a.name(id);
    let d = dialog(t!("Turn on {name}?", name = name), 440.0)
        .sub(t!(
            "A bot is a program with full access to this {pc}. Only turn on ones you made or trust.",
            pc = a.os.pc()
        ))
        .kid(room_list(a, picked));
    let i = id.clone();
    Foot::new().off(picked.is_empty()).ok(d, t!("Turn on"), move |a, c| {
        let i = i.clone();
        a.lock(c, t!("Warble wants to turn on {name}.", name = a.name(&i)), move |a, _| {
            let rooms = rooms_of(&mut a.dlg).cloned().unwrap_or_default();
            a.shut();
            a.start_bot(&i, rooms);
        });
    })
}

pub fn rooms(a: &App, id: &Id, picked: &[Id]) -> El<App> {
    let d = dialog(t!("Rooms {name} is in", name = a.name(id)), 440.0)
        .sub(t!("People in a room don’t see which others it’s in."))
        .kid(room_list(a, picked));
    let i = id.clone();
    Foot::new().ok(d, t!("Save"), move |a, _| {
        let rooms = rooms_of(&mut a.dlg).cloned().unwrap_or_default();
        a.bot_rooms(&i, rooms);
        a.shut();
    })
}

pub fn rename(name: &str, id: &Id) -> El<App> {
    let save = |i: Id| {
        move |a: &mut App, _: &mut warble_ui::Cx| {
            let Some(Dlg::BotName { name, .. }) = &a.dlg else { return };
            let name = name.trim().to_owned();
            if !name.is_empty() {
                a.name_bot(&i, &name);
                a.shut();
            }
        }
    };
    let field = input("in", name, "")
        .attr("id", "first")
        .label(t!("Name"))
        .field(|f| f.max = Some(32))
        .on(On::Input, |a, c| dlg!(a, Dlg::BotName { name, .. } => name.clone_from(&c.text)));
    let d = dialog(t!("Rename bot"), 400.0).kid(enter(field, save(id.clone())));
    Foot::new().off(is_blank(name)).ok(d, t!("Rename"), save(id.clone()))
}

pub fn log(a: &App, id: &Id) -> El<App> {
    let lines = bot(a, id).map(|b| b.log.as_slice()).unwrap_or_default();
    let all = lines.iter().map(|(w, t)| format!("{w}  {t}")).collect::<Vec<_>>().join("\n");
    dialog(t!("{name}’s log", name = a.name(id)), 560.0)
        .kid(div("box mono sc blog").attr("tabindex", "0").attr("id", "log").stick().kids(
            lines.iter().enumerate().map(|(i, (when, what))| {
                div("row")
                    .key(i.to_string())
                    .css("gap:16px;align-items:flex-start")
                    .kid(span("t3").css("flex:none;width:62px").kid(when.clone()))
                    .kid(span("f1").kid(what.clone()))
            }),
        ))
        .foot(span("f1"))
        .foot(copy(all, t!("Copy"), ""))
        .foot(btn("p", t!("Done")).click(|a, _| a.shut()))
        .show()
}

/// This computer signs the bot out and is nobody's again.
pub fn stop_being(a: &App) -> El<App> {
    let name = a.filled.running.as_ref().map(|(id, _)| a.name(id)).unwrap_or_default();
    let pc = a.os.pc();
    let d = dialog(t!("Stop running {name} here?", name = name), 440.0)
        .sub(t!("It goes offline. To run it on this {pc} again, you need a new code from your own {pc}.", pc = pc));
    Foot::new().danger().ok(d, t!("Stop it"), |a, c| {
        a.shut();
        a.send(Cmd::StopBeingBot);
        a.setup_step(c, Step::Back);
    })
}

pub fn gone(a: &App, id: &Id) -> El<App> {
    let name = a.name(id);
    let b = bot(a, id).cloned().unwrap_or_default();
    let keeps = a.person(id).bot.as_ref().is_some_and(|x| x.keeps) && !b.rooms.is_empty();
    let mut about =
        if b.rooms.is_empty() { t!("It leaves Warble for good.") } else { t!("It leaves its rooms for good.") };
    if keeps {
        about += &format!(" {}", t!("Those rooms go quiet when everyone is offline."));
    } else if b.host.is_empty() {
        about += &format!(" {}", t!("Its folder stays on this {pc}.", pc = a.os.pc()));
    }
    if a.holder.as_ref() == Some(id) {
        about += &format!(" {}", t!("It also stops holding your direct messages."));
    }
    let i = id.clone();
    let d = dialog(t!("Remove {name}?", name = name), 430.0).sub(about);
    Foot::new().danger().ok(d, t!("Remove"), move |a, c| {
        let i = i.clone();
        a.lock(c, t!("Warble wants to remove {name}.", name = a.name(&i)), move |a, _| {
            let name = a.name(&i);
            a.shut();
            let here = a.bots.iter().any(|b| b.id == i && b.host.is_empty());
            a.remove_bot(&i);
            let t = a.toast(t!("{name} removed", name = name));
            if here {
                t.more = t!("Its folder is still in your bots folder.");
            }
        });
    })
}

/// Makes this computer run a bot, for a spare one that stays on.
pub fn run_as(a: &App) -> El<App> {
    let pc = a.os.pc();
    if !a.code_here && !a.code_saved && a.devices.len() < 2 {
        let d = dialog(t!("You couldn’t get back in"), 440.0).sub(t!(
            "Nobody has your recovery code, and this {pc} is your only device. Link another one first.",
            pc = pc
        ));
        return d.foot(span("f1")).foot(btn("p", t!("Close")).click(|a, _| a.shut())).show();
    }
    if a.code_here {
        let d = dialog(t!("Save your recovery code first"), 440.0).sub(t!(
            "Turning this {pc} into a bot deletes your identity from it. The code is how you get back in.",
            pc = pc
        ));
        return Foot::new().ok(d, t!("Save it now"), |a, c| a.ask(c, Dlg::recovery(Some(Dlg::RunAs))));
    }
    let d = dialog(t!("Turn this {pc} into your bot?", pc = pc), 440.0).sub(t!(
        "Once the bot’s code works, you’re signed out here, and your identity and messages are deleted from this {pc}.",
        pc = pc
    ));
    Foot::new().ok(d, t!("Continue"), |a, c| {
        a.shut();
        a.leave();
        a.view = crate::app::View::Setup;
        a.filled = super::setup::Filled { signed: true, ..Default::default() };
        a.setup_step(c, super::setup::Step::Bot);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_checked() {
        let n = Param { name: "Sides".into(), kind: Kind::Number { min: 2, max: 100 }, ..Param::default() };
        assert!(!wrong(&n, ""));
        assert!(!wrong(&n, " 20 "));
        assert!(wrong(&n, "1"));
        assert!(wrong(&n, "2d6"));
        let o = Param { optional: true, ..Param::default() };
        assert!(filled(&[n.clone(), o.clone()], &["6".into(), String::new()]));
        assert!(!filled(&[n, o], &[String::new(), String::new()]));
    }
}
