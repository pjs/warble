// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The windows that open over the app.

use std::rc::Rc;

use warble_core::is_blank;
use warble_sync::plain::plain;
use warble_ui::{Cx, El, Key, Kid, On};

use super::art::{Look, face, face_with, ic, ic_w, qr, room_art, still};
use super::bots;
use super::chat::{file_icon, own_emoji};
use super::parts::{Dialog, btn, btn_i, ck, ib, pick, pick_left, seg, sw, who as list_names};
use super::people::{bot_tag, new_tag};
use super::tags::{Body, Element, button, div, input, label, p as para, span};
use crate::app::{App, Net, Os, Place, Waiting, act};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, Door, Scan, since};
use crate::model::{Art, Att, Id, ME, Portrait, Role, Secret, SecretWords, Shut, Source};
use crate::os::NoCamera;
use crate::{dlg, links, t, when};

pub fn show(a: &App) -> Option<El<App>> {
    let d = a.dlg.as_ref()?;
    let e = match d {
        Dlg::Search(s) => super::search::search(a, s),
        Dlg::New { join, name, icon, link } => new(a, *join, name, icon, link),
        Dlg::JoinAs { door, name, face, step } => join_as(a, door, name, face, *step),
        Dlg::Waiting { id, room, names, admin } => waiting(a, id, room, names, *admin),
        Dlg::Invite { room, history, all, fresh } => invite(a, room, *history, *all, *fresh),
        Dlg::Side { room, side: of, name } => side(a, room, of.as_ref(), name),
        Dlg::Switch(to) => switch(a, Some(to), None),
        Dlg::SwitchCall { who } => switch(a, None, Some(who)),
        Dlg::Nick { room, name, face } => nick(a, room, name, face),
        Dlg::Code { room } => code(a, room),
        Dlg::Unlock { room, who, msg } => unlock(a, room, who, msg),
        Dlg::Leave { room, delete, own } => leave(a, room, *delete, *own),
        Dlg::LeaveOwn { room } => leave_own(a, room),
        Dlg::Hand { room, who, words, bad } => hand(a, room, who.as_ref(), words.as_ref(), *bad),
        Dlg::Remove { who, room, clear, since, too } => remove(a, who, room, *clear, *since, too),
        Dlg::Block { who } => block(a, who),
        Dlg::DeleteMessage { chat, msg } => delete_message(a, chat, msg),
        Dlg::DeleteRoom { room } => delete_room(a, room),
        Dlg::Image { chat, msg, at } => image(a, chat, msg, *at),
        Dlg::Share { kind, at, sound, quality } => share(a, *kind, *at, *sound, *quality),
        Dlg::ScreenBlocked => screen_blocked(),
        Dlg::MicBlocked => mic_blocked(a),
        Dlg::TalkCommands => talk_commands(),
        Dlg::TalkHelper { game } => talk_helper(a, game.as_ref()),
        Dlg::NewDm { text } => new_dm(a, text),
        Dlg::MyLink { ask } => my_link(a, *ask),
        Dlg::Verify { who, qr } => verify(a, who, *qr),
        Dlg::Scan(_) => scan(a),
        Dlg::Recovery { step, words, pass, .. } => recovery(a, *step, words, pass),
        Dlg::LinkDevice { step, words, digits } => link_device(a, *step, *words, digits),
        Dlg::RemoveDevice { id } => remove_device(a, id),
        Dlg::Reset { words } => reset(a, words),
        Dlg::Address => address(),
        Dlg::Export { history, pass, see } => export(a, *history, pass.as_ref().map(|p| p.as_str()), *see),
        Dlg::Import { pass, bad, .. } => import(a, pass, *bad),
        Dlg::Lock { why, pass, bad, .. } => lock(why, pass, *bad),
        Dlg::NewEmoji { room, name, face } => new_emoji(a, room, name, face),
        Dlg::OldWarble { room } => old(a, room),
        Dlg::Quit => quit(a),
        Dlg::NewBot(b) => bots::new_bot(a, b),
        Dlg::BotOn { id, rooms } => bots::turn_on(a, id, rooms),
        Dlg::BotRooms { id, rooms } => bots::rooms(a, id, rooms),
        Dlg::BotName { id, name } => bots::rename(name, id),
        Dlg::BotLog { id } => bots::log(a, id),
        Dlg::BotGone { id } => bots::gone(a, id),
        Dlg::RunAs => bots::run_as(a),
        Dlg::StopBeingBot => bots::stop_being(a),
    };
    Some(e.key(d.name()))
}

// ---- what they have in common ----

pub fn dialog(title: impl Into<String>, width: f32) -> Dialog {
    Dialog::new(title, act(|a, _| a.shut())).width(width)
}

/// The usual end of a dialog: a way out, and the one thing it is for.
pub struct Foot {
    no: String,
    skip: Option<crate::app::Act>,
    class: &'static str,
    off: bool,
    left: Option<El<App>>,
}

impl Foot {
    pub fn new() -> Self {
        Self { no: t!("Cancel"), skip: None, class: "p", off: false, left: None }
    }

    pub fn no(mut self, label: String) -> Self {
        self.no = label;
        self
    }

    pub fn skip(mut self, f: impl Fn(&mut App, &mut Cx) + 'static) -> Self {
        self.skip = Some(act(f));
        self
    }

    /// The step can't be undone.
    pub fn danger(mut self) -> Self {
        self.class = "d";
        self
    }

    pub fn off(mut self, off: bool) -> Self {
        self.off = off;
        self
    }

    pub fn left(mut self, e: Option<El<App>>) -> Self {
        self.left = e;
        self
    }

    pub fn ok(self, d: Dialog, label: String, f: impl Fn(&mut App, &mut Cx) + 'static) -> El<App> {
        let skip = self.skip.unwrap_or_else(|| act(|a, _| a.shut()));
        // They have names of their own, so that neither takes over the colors of something that was in its place before.
        let ok = btn(self.class, label).key("ok").attr("id", "ok").disabled(self.off).click(f);
        // Enter says yes, but never to something that can't be undone.
        let ok = if self.class == "p" && !self.off { ok.attr("data-first", "1") } else { ok };
        let no = btn("g", self.no).key("no").click(move |a, c| skip(a, c));
        d.foot(self.left).foot(span("f1").key("rest")).foot(no).foot(ok).show()
    }
}

/// Runs something when Enter is pressed in a field.
pub fn enter(e: El<App>, f: impl Fn(&mut App, &mut Cx) + 'static) -> El<App> {
    e.on(On::Key, move |a, c| {
        if c.key() == Some(&Key::Enter) {
            c.take();
            f(a, c);
        }
    })
}

/// The same as [`copy`], for something that must not stay in the system's clipboard history or go to other devices.
pub fn copy_secret(text: Secret, label: String, class: &str) -> El<App> {
    btn_i(class, "copy", label).click(move |a, c| {
        c.ask(warble_ui::Ask::CopySecret(text.to_string()));
        let t = a.toast(t!("Copied"));
        t.icon = Some("check");
        t.more = t!("Warble takes it off the clipboard again in two minutes.");
    })
}

/// A button that copies something and says so.
pub fn copy(text: impl Into<String>, label: String, class: &str) -> El<App> {
    let text = text.into();
    btn_i(class, "copy", label).click(move |a, c| {
        c.copy(text.clone());
        a.toast(t!("Copied")).icon = Some("check");
    })
}

fn link_box(url: &str, label: String) -> El<App> {
    let text = if url.is_empty() {
        span("t3 el f1").kid(t!("Making your link"))
    } else {
        span("mono el f1").attr("data-pick", "").kid(url)
    };
    div("row box").css("gap:8px;padding:6px 6px 6px 14px").kid(text).kid(copy(url, label, "p").disabled(url.is_empty()))
}

/// A field that is part of a box with other things in it.
pub fn bare_input(value: &str, hint: String, name: String) -> El<App> {
    input("", value, hint).label(name).css("border:0;background:none;flex:1;min-width:0")
}

const FACES: [&str; 7] = ["peak", "moon", "shroom", "cat", "frank", "planet", "leaf"];
const ICONS: [&str; 6] = ["moon-star", "flame", "waves", "dices", "hammer", "house"];

/// What a screen reader calls one of the pictures.
fn called(preset: &str) -> String {
    match preset {
        "peak" => t!("Mountain"),
        "moon" => t!("Moon"),
        "shroom" => t!("Mushroom"),
        "cat" => t!("Cat"),
        "frank" => t!("Two halves"),
        "planet" => t!("Planet"),
        "leaf" => t!("Leaf"),
        "moon-star" => t!("Moon and star"),
        "flame" => t!("Flame"),
        "waves" => t!("Waves"),
        "dices" => t!("Dice"),
        "hammer" => t!("Hammer"),
        "house" => t!("House"),
        other => other.to_owned(),
    }
}

/// A picture for yourself or for a room: a few that come with Warble, the first letter, or one of your own.
pub fn portraits(now: &Portrait, room: bool, name: &str, set: impl Fn(&mut App, Portrait) + 'static) -> El<App> {
    let set = Rc::new(set);
    let size = if room { 38.0 } else { 36.0 };
    let list: &[&'static str] = if room { &ICONS } else { &FACES };
    let round = if room { "var(--r2)" } else { "50%" };
    let one = |p: Portrait, label: String| {
        let on = p.is(now)
            || matches!((&p, now), (Portrait::Own(..), Portrait::Own(..)) | (Portrait::Kept(_), Portrait::Kept(_)));
        let ring = if on { "0 0 0 2px var(--pop),0 0 0 4px var(--t1)" } else { "none" };
        let show = portrait(&p, room, name, size);
        let set = set.clone();
        button("")
            .role("radio")
            .attr("aria-checked", on.to_string())
            .label(label)
            .css(format!("border-radius:{round};box-shadow:{ring}"))
            .kid(show)
            .click(move |a, _| set(a, p.clone()))
    };
    let own = matches!(now, Portrait::Own(..) | Portrait::Kept(_)).then(|| one(now.clone(), t!("Your picture")));
    let set2 = set.clone();
    div("row")
        .css("gap:8px;flex-wrap:wrap")
        .role("radiogroup")
        .label(if room { t!("Room icon") } else { t!("Picture") })
        .kids(list.iter().map(|n| one(Portrait::Preset(n), called(n))))
        .kid(one(Portrait::Letter, t!("First letter")))
        .kid(own)
        .kid(
            button("ib")
                .label(t!("Choose a picture"))
                .tip(t!("Choose a picture"))
                .css(format!(
                    "width:{size}px;height:{size}px;border-radius:{};background:var(--fill)",
                    if room { "var(--r2)" } else { "19px" }
                ))
                .kid(ic("image", 16.0))
                .click(move |a, _| {
                    let set = set2.clone();
                    a.pick_picture(move |a, p| set(a, p));
                }),
        )
}

/// How a picture looks before it belongs to anyone.
pub fn portrait(p: &Portrait, room: bool, name: &str, size: f32) -> El<App> {
    if room {
        let art = match p {
            Portrait::Letter => Art::Letter,
            Portrait::Preset(n) => Art::Icon(n),
            Portrait::Own(of, _) => Art::Picture(of.clone()),
            Portrait::Kept(a) => a.clone(),
        };
        return room_art(name, &art, size);
    }
    super::art::portrait(p, name, size)
}

// ---- rooms ----

fn new(a: &App, join: bool, name: &str, icon: &Portrait, link: &str) -> El<App> {
    let kind = links::find(link);
    let title = if join { t!("Join a room") } else { t!("New room") };
    let tabs = seg(
        &join,
        vec![(false, t!("Create"), None), (true, t!("Join with an invite"), None)],
        t!("New or join"),
        |a, j| {
            dlg!(a, Dlg::New { join, .. } => *join = j);
            a.asks.push(warble_ui::Ask::Focus("first".into(), false));
        },
    );
    let d = dialog(title, 440.0).kid(div("").kid(tabs));
    if !join {
        let d = d
            .kid(
                div("").key("make").kid(label("lab").kid(t!("Name"))).kid(enter(
                    input("in", name, t!("Thursday squad"))
                        .attr("id", "first")
                        .label(t!("Name"))
                        .field(|f| f.max = Some(40))
                        .on(On::Input, |a, c| dlg!(a, Dlg::New { name, .. } => name.clone_from(&c.text))),
                    |a, c| a.make_room(c),
                )),
            )
            .kid(div("").key("icon").kid(span("lab").kid(t!("Icon"))).kid(portraits(icon, true, name, |a, p| {
                dlg!(a, Dlg::New { icon, .. } => *icon = p);
            })));
        return Foot::new().off(is_blank(name)).ok(d, t!("Create room"), |a, c| a.make_room(c));
    }
    let typed = link.trim().len();
    let wrong = kind.is_none() && (typed > 12 || typed > 2 && !links::begins(link));
    let old = a.link_wrong.clone().filter(|_| !link.is_empty());
    let why = match &old {
        Some(w) => span("badt").kid(w.clone()),
        None if wrong => span("badt").kid(t!("That isn’t a Warble invite. Ask for the whole link.")),
        None => span("").kid(t!("Or click the link your friend sent you.")),
    };
    let paste = link.is_empty().then(|| {
        button("watch").css("position:absolute;right:6px;top:7px;height:22px").kid(t!("Paste")).click(|_, c| {
            c.focus("first");
            c.ask(warble_ui::Ask::Paste);
        })
    });
    let d = d.kid(
        div("")
            .key("join")
            .kid(label("lab").kid(t!("Invite link")))
            .kid(
                div("")
                    .css("position:relative")
                    .kid(enter(
                        input("in", link, format!("https://{}/#room/…", links::SITE))
                            .cls_if(wrong || old.is_some(), "bad")
                            .attr_if(wrong || old.is_some(), "aria-invalid", "true")
                            .attr("id", "first")
                            .label(t!("Invite link"))
                            .css("font-family:var(--mono);font-size:13px")
                            .on(On::Input, |a, c| {
                                a.link_wrong = None;
                                dlg!(a, Dlg::New { link, .. } => link.clone_from(&c.text));
                            }),
                        |a, c| a.open_typed_link(c),
                    ))
                    .kid(paste),
            )
            .kid(div("hint").css("margin-top:6px").kid(why)),
    );
    let off = kind.is_none() || old.is_some();
    Foot::new().off(off).ok(d, t!("Continue"), |a, c| a.open_typed_link(c))
}

fn door_face(name: &str) -> El<App> {
    room_art(name, &Art::Letter, 44.0)
}

/// Warble talks to nobody until you press Join.
fn join_as(a: &App, door: &Door, name: &str, who: &Portrait, step: u8) -> El<App> {
    if step == 2 {
        let text = if door.by.is_empty() {
            t!("Ask your friend for a new link to {room}.", room = door.room)
        } else {
            t!("Ask {name} for a new link to {room}.", name = door.by, room = door.room)
        };
        return dialog(t!("This invite was turned off"), 440.0)
            .sub(text)
            .icon(door_face(&door.room))
            .foot(span("f1"))
            .foot(btn("p", t!("Close")).click(|a, _| a.shut()))
            .show();
    }
    let d = dialog(door.room.clone(), 440.0).icon(door_face(&door.room));
    let d = if door.by.is_empty() { d } else { d.sub(t!("{name} invited you.", name = door.by)) };
    let d = d
        .kid(
            div("").css("margin-top:8px").kid(label("lab").kid(t!("Your name in this room"))).kid(enter(
                input("in", name, a.name(ME))
                    .attr("id", "first")
                    .label(t!("Your name in this room"))
                    .field(|f| f.max = Some(32))
                    .on(On::Input, |a, c| dlg!(a, Dlg::JoinAs { name, .. } => name.clone_from(&c.text))),
                |a, _| a.join_room(),
            )),
        )
        .kid(portraits(who, false, name, |a, p| dlg!(a, Dlg::JoinAs { face, .. } => *face = p)));
    if step == 1 {
        let w = a.waits_for(&door.id);
        let strange = w.is_some_and(|w| w.strange);
        let id: Id = door.id.as_str().into();
        // The room behind this is another one. Nobody should end up in its voice because they clicked too early.
        return d
            .stays()
            .kid(strange.then(|| div("hint warnt").css("margin-top:14px").kid(other_version())))
            .kid(w.is_some_and(|w| is_late(a, w)).then(|| div("hint").css("margin-top:14px").kid(no_answer(a))))
            .foot(span("spin"))
            .foot(span("t2 f1").kid(match w.and_then(|w| w.got) {
                Some(n) => getting(n),
                None => t!("Looking for someone in the room"),
            }))
            .foot(btn("g", t!("Cancel")).click(move |a, _| {
                a.stop_waiting(&id);
                dlg!(a, Dlg::JoinAs { step, .. } => *step = 0);
            }))
            .show();
    }
    Foot::new().off(is_blank(name)).ok(d, t!("Join room"), |a, _| a.join_room())
}

/// It goes on looking all the same, because they may update while it does.
fn other_version() -> String {
    t!("Someone is there, but their version of Warble doesn’t fit yours. Update Warble on both computers.")
}

fn getting(percent: u8) -> String {
    t!("Getting the room, {n}%", n = percent)
}

/// Whether an invite has been tried for so long that something may be wrong with it.
fn is_late(a: &App, w: &Waiting) -> bool {
    !w.strange && w.got.is_none() && w.late <= a.now
}

/// Nobody can tell whether the others are away or the invite is of no use any more.
fn no_answer(a: &App) -> String {
    if a.net == Net::Off {
        return t!("You’re offline. This goes on by itself when you’re back.");
    }
    t!("Nobody has answered yet. You can close this and get in once someone is online, or ask for a new link.")
}

fn waiting(a: &App, id: &Id, room: &str, names: &[String], admin: bool) -> El<App> {
    let (id, w) = (id.clone(), a.waits_for(id));
    let long = w.and_then(|w| w.since).is_some_and(|at| a.clock - at > 86_400_000);
    let strange = !admin && w.is_some_and(|w| w.strange);
    let late = !admin && w.is_some_and(|w| is_late(a, w));
    let got = w.and_then(|w| w.got);
    let title = if let Some(n) = got {
        getting(n)
    } else if !admin {
        t!("Waiting for a member to let you in")
    } else if names.is_empty() {
        t!("Waiting for an admin to let you in")
    } else {
        t!("Waiting for {names} to let you in", names = either(names))
    };
    dialog(room, 420.0)
        .sub(if got.is_some() {
            t!("You’re in. It’s a big room, so this takes a moment.")
        } else if admin {
            t!("An admin has to let you in.")
        } else if strange {
            other_version()
        } else {
            t!("Nobody from this room is online yet.")
        })
        .icon(door_face(room))
        .kid(div("box row").css("padding:14px 16px;gap:14px;margin-top:6px").kid(span("spin")).kid(
            div("f1").kid(div("b5").kid(title)).kid(
                (!late).then(|| div("t3 sm").kid(t!("You can close this. The room will appear in your sidebar."))),
            ),
        ))
        .kid(late.then(|| para("hint").kid(no_answer(a))))
        .kid(long.then(|| {
            para("hint")
                .kid(t!("It’s been a day. The invite may have been turned off, so ask your friend for a new one."))
        }))
        .foot(span("f1"))
        .foot(btn("g dt", t!("Stop waiting")).click(move |a, _| {
            a.shut();
            a.stop_waiting(&id);
            a.toast(t!("Stopped waiting"));
        }))
        .foot(btn("p", t!("Close")).click(|a, _| a.shut()))
        .show()
}

/// "Bob", "Bob or Alice", or "Bob, Alice or someone else".
fn either(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => t!("{a} or {b}", a = a, b = b),
        [a, b, ..] => t!("{a}, {b} or another admin", a = a, b = b),
    }
}

fn invite(a: &App, id: &Id, history: bool, all: bool, fresh: bool) -> El<App> {
    let Some(r) = a.room(id) else { return div("") };
    let url = a.invite_links.get(&(id.clone(), history)).cloned().unwrap_or_default();
    let links = a.invites.get(id).map_or(0, Vec::len);
    let relays = r.relays;
    let d = dialog(t!("Invite to {name}", name = r.name), 500.0)
        .sub(if fresh {
            t!("Send this to your friends. One click brings them here.")
        } else {
            t!("Send this link. One click brings your friend here.")
        })
        .kid(link_box(&url, t!("Copy invite")))
        .kid(div("row t3 sm ick").css("margin-top:-4px").kid(Element::new("i", "").kid(ic("clock", 16.0))).kid(
            if history {
                t!("Works for one person, for 7 days")
            } else {
                t!("Works for 7 days, as many times as you like")
            },
        ));
    let room = id.clone();
    let d = d.kid(r.history.then(|| {
        div("").key("history").css("padding:4px 0").kid(ck(
            history,
            div("")
                .css("display:contents")
                .kid(span("b5").kid(t!("Include history")))
                .kid(span("hint").css("display:block").kid(t!("They can read everything sent before they joined."))),
            move |a, on| {
                a.send(Cmd::Invite { room: room.clone(), history: on });
                dlg!(a, Dlg::Invite { history, .. } => *history = on);
            },
        ))
    }));
    let d = d.kid(
        div("row sm ick")
            .css(format!("align-items:flex-start;color:{}", if relays { "var(--t2)" } else { "var(--warnt)" }))
            .kid(Element::new("i", "").kid(ic(if relays { "info" } else { "triangle-alert" }, 16.0)))
            .kid(span("").kid(if relays {
                t!("Anyone who has this link can see your IP address, so only send it to people you trust.")
            } else {
                t!("Public relays are off, so anyone who has this link can see the IP address of everyone in the room.")
            })),
    );
    let d = d.kid((!fresh).then(|| {
        div("")
            .key("all")
            .kid(
                button("row t2 b5 sm ick")
                    .attr("aria-expanded", all.to_string())
                    .kid(Element::new("i", "").kid(ic(if all { "chevron-down" } else { "chevron-right" }, 16.0)))
                    .kid(if links == 1 { t!("1 active invite") } else { t!("{n} active invites", n = links) })
                    .click(|a, _| dlg!(a, Dlg::Invite { all, .. } => *all = !*all)),
            )
            .kid(all.then(|| div("rows").css("margin-top:6px").kids(invites(a, id, 20.0))))
    }));
    d.show()
}

/// The invites of a room that still work.
pub fn invites(a: &App, room: &Id, size: f32) -> Vec<El<App>> {
    let l = a.invites.get(room).map(Vec::as_slice).unwrap_or_default();
    if l.is_empty() {
        return vec![div("li t3 sm").css("min-height:0;padding:8px 0").kid(t!("No active invites"))];
    }
    l.iter()
        .map(|i| {
            let mut words = i.left.clone();
            if i.history {
                words += &t!(", with history");
            }
            words += ", ";
            words += &match i.used {
                0 => t!("not used yet"),
                1 => t!("used once"),
                n => t!("used {n} times", n = n),
            };
            let (r, id) = (room.clone(), i.id.clone());
            div("li")
                .key(i.id.clone())
                .css("min-height:46px;padding:8px 0")
                .kid(face(a, &i.by, size))
                .kid(
                    div("lt")
                        .kid(div("").kid(if &*i.by == ME { t!("Yours") } else { a.name_in(&i.by, room) }))
                        .kid(div("ld").kid(words)),
                )
                .kid(
                    (&*i.by == ME || a.admin(room))
                        .then(|| btn("s g dt", t!("Turn off")).click(move |a, _| a.turn_off_invite(&r, &id))),
                )
        })
        .collect()
}

/// What you would leave by going somewhere else.
fn leaving(a: &App, room: &Id) -> Option<String> {
    if let Some(c) = &a.call {
        return Some(t!("You’ll leave your call with {name}.", name = a.name(&c.with)));
    }
    let v = a.voice.as_ref().filter(|v| v.room != *room)?;
    Some(t!("You’ll leave voice in {name}.", name = a.room(&v.room)?.name))
}

fn side(a: &App, room: &Id, rename: Option<&Id>, name: &str) -> El<App> {
    let wanted = name.trim().to_lowercase();
    let taken = a.room(room).is_some_and(|r| r.sides().any(|s| Some(s) != rename && s.to_lowercase() == wanted));
    let d = dialog(if rename.is_some() { t!("Rename side room") } else { t!("New side room") }, 400.0);
    let d = if rename.is_some() {
        d
    } else {
        let mut text = t!("Friends can join it from the sidebar. It closes when everyone leaves.");
        if let Some(l) = leaving(a, room) {
            text += &format!(" {l}");
        }
        d.sub(text)
    };
    let d = d.kid(
        div("")
            .css("margin-top:4px")
            .kid(label("lab").kid(t!("Name")))
            .kid(enter(
                input("in", name, "")
                    .cls_if(taken, "bad")
                    .attr_if(taken, "aria-invalid", "true")
                    .attr("id", "first")
                    .label(t!("Name"))
                    .field(|f| f.max = Some(32))
                    .on(On::Input, |a, c| dlg!(a, Dlg::Side { name, .. } => name.clone_from(&c.text))),
                |a, _| a.save_side(),
            ))
            .kid(taken.then(|| {
                div("hint badt").css("margin-top:5px").kid(t!("There’s already a side room with that name."))
            })),
    );
    let label = if rename.is_some() { t!("Rename") } else { t!("Create") };
    Foot::new().off(wanted.is_empty() || taken).ok(d, label, |a, _| a.save_side())
}

fn switch(a: &App, to: Option<&Place>, call: Option<&Id>) -> El<App> {
    let place = |p: &Place| {
        if p.side.is_empty() { a.room(&p.room).map(|r| r.name.clone()).unwrap_or_default() } else { p.side.to_string() }
    };
    let text = if let Some(c) = &a.call {
        t!("This ends your call with {name}.", name = a.name(&c.with))
    } else {
        t!("You’ll leave voice in {name}.", name = a.voice.as_ref().map(place).unwrap_or_default())
    };
    let text = if a.streams() { format!("{text} {}", t!("Your screen won’t be shared any more.")) } else { text };
    let title = match (to, call) {
        (_, Some(u)) => t!("Call {name}?", name = a.name(u)),
        (Some(p), _) => t!("Switch to {name}?", name = place(p)),
        _ => String::new(),
    };
    let d = dialog(title, 400.0).sub(text);
    if let Some(u) = call.cloned() {
        return Foot::new().ok(d, t!("Call"), move |a, _| {
            a.shut();
            a.start_call(&u);
        });
    }
    let to = to.cloned();
    Foot::new().ok(d, t!("Switch"), move |a, _| {
        a.shut();
        if let Some(p) = &to {
            a.join(&p.room, &p.side);
        }
    })
}

fn nick(a: &App, room: &Id, name: &str, who: &Portrait) -> El<App> {
    let Some(r) = a.room(room) else { return div("") };
    let d = dialog(t!("Your name in {name}", name = r.name), 440.0)
        .sub(t!("Only this room sees it."))
        .kid(enter(
            input("in", name, a.name(ME))
                .attr("id", "first")
                .label(t!("Name"))
                .css("margin-top:6px")
                .field(|f| f.max = Some(32))
                .on(On::Input, |a, c| dlg!(a, Dlg::Nick { name, .. } => name.clone_from(&c.text))),
            |a, _| a.save_nick(false),
        ))
        .kid(portraits(who, false, name, |a, p| dlg!(a, Dlg::Nick { face, .. } => *face = p)));
    let left = (!r.nick.is_empty() || r.face.is_some())
        .then(|| btn("g", t!("Use {name}", name = a.name(ME))).click(|a, _| a.save_nick(true)));
    Foot::new().off(is_blank(name)).left(left).ok(d, t!("Save"), |a, _| a.save_nick(false))
}

fn fives(code: &str) -> El<App> {
    div("code5").kids(code.split(' ').map(|x| span("").kid(x)))
}

fn code(a: &App, room: &Id) -> El<App> {
    let c = a.codes.get(room).cloned().unwrap_or_default();
    let d = dialog(t!("Room code"), 440.0)
        .sub(t!("Read it out in voice. If everyone sees the same numbers, nobody is listening in."));
    let d = if c.is_empty() {
        d.kid(div("box t2").css("padding:16px;margin-top:6px").kid(t!("The code appears when a second person joins.")))
    } else {
        d.kid(fives(&c).cls("box").css("padding:20px 12px;margin-top:6px"))
    };
    d.kid(
        para("hint")
            .kid(t!("It changes when someone joins, leaves or adds a device, so compare it at the same moment.")),
    )
    .foot(span("f1"))
    .foot((!c.is_empty()).then(|| copy(c, t!("Copy code"), "")))
    .foot(btn("p", t!("Done")).click(|a, _| a.shut()))
    .show()
}

fn unlock(a: &App, room: &Id, who: &Id, msg: &Id) -> El<App> {
    let n = a.name_in(who, room);
    let (r, u, m) = (room.clone(), who.clone(), msg.clone());
    let d = dialog(t!("Share earlier messages with {name}?", name = n), 440.0)
        .sub(t!("{name} will be able to read everything sent before joining. You can’t undo this.", name = n));
    Foot::new().ok(d, t!("Share"), move |a, _| a.share_history(&r, &u, &m))
}

fn leave(a: &App, room: &Id, delete: bool, own: bool) -> El<App> {
    let Some(r) = a.room(room) else { return div("") };
    let bots: Vec<String> = r
        .members
        .iter()
        .filter(|(u, _)| a.person(u).bot.as_ref().is_some_and(|b| &*b.owner == ME))
        .map(|(u, _)| a.name_in(u, room))
        .collect();
    let last = a.is_last_in(room);
    let mut text = if last {
        t!("Nobody else is in it, so the room ends for good.")
    } else if own && r.members.iter().any(|(_, role)| *role == Role::Admin) {
        t!("Nobody will be the owner until you come back. The admins keep running the room.")
    } else if own {
        t!("Nobody will be the owner until you come back, and there are no admins to run the room.")
    } else {
        t!("You’ll need a new invite to come back.")
    };
    match bots.as_slice() {
        [] => {}
        [b] if !own => text += &format!(" {}", t!("{name} leaves with you.", name = b)),
        l if !own => text += &format!(" {}", t!("{names} leave with you.", names = list_names(l))),
        _ => {}
    }
    let id = room.clone();
    let d = dialog(t!("Leave {name}?", name = r.name), 430.0).sub(text).kid(
        div("").css("padding:4px 0").kid(ck(
            delete,
            div("")
                .css("display:contents")
                .kid(span("b5").kid(t!("Delete its history from your devices")))
                .kid((!last).then(|| span("hint").css("display:block").kid(t!("Everyone else keeps theirs.")))),
            |a, on| dlg!(a, Dlg::Leave { delete, .. } => *delete = on),
        )),
    );
    Foot::new().danger().ok(d, t!("Leave room"), move |a, _| a.leave_room(&id, delete))
}

fn delete_room(a: &App, room: &Id) -> El<App> {
    let name = a.room(room).map(|r| r.name.clone()).unwrap_or_default();
    let id = room.clone();
    let d = dialog(t!("Delete {name}?", name = name), 430.0)
        .sub(t!("Its messages and files go from all your devices. You can’t undo this."));
    Foot::new().danger().ok(d, t!("Delete"), move |a, _| a.delete_room(&id))
}

fn leave_own(a: &App, room: &Id) -> El<App> {
    let name = a.room(room).map(|r| r.name.clone()).unwrap_or_default();
    let (r1, r2) = (room.clone(), room.clone());
    let admins = a.room(room).is_some_and(|r| r.members.iter().any(|(_, role)| *role == Role::Admin));
    let sub = if admins {
        t!("You own {name}. Pick a new owner, or leave it to the admins.", name = name)
    } else {
        t!("You own {name}, and it has no admins. Without a new owner, nobody can run it.", name = name)
    };
    dialog(t!("Hand over the room first?"), 430.0)
        .sub(sub)
        .foot(btn("g", t!("Cancel")).click(|a, _| a.shut()))
        .foot(span("f1"))
        .foot(btn("dt", t!("Leave anyway")).click(move |a, c| {
            a.ask(c, Dlg::Leave { room: r1.clone(), delete: false, own: true });
        }))
        .foot(btn("p", t!("Choose an owner")).click(move |a, c| {
            a.ask(c, Dlg::Hand { room: r2.clone(), who: None, words: None, bad: false });
        }))
        .show()
}

fn hand(a: &App, room: &Id, to: Option<&Id>, words: Option<&SecretWords>, bad: bool) -> El<App> {
    let Some(r) = a.room(room) else { return div("") };
    if a.code_here {
        let d = dialog(t!("Save your recovery code first"), 440.0)
            .sub(t!("Handing over a room takes its 24 words, and you haven’t saved them yet."));
        let next = Dlg::Hand { room: room.clone(), who: None, words: None, bad: false };
        return Foot::new().ok(d, t!("Save it now"), move |a, c| a.ask(c, Dlg::recovery(Some(next.clone()))));
    }
    if let (Some(w), Some(u)) = (words, to) {
        let d = dialog(t!("Enter your recovery code"), 560.0)
            .sub(t!("This proves it’s you. {name} then accepts, and you become an admin.", name = a.name_in(u, room)));
        let d = d.kid(word_entry(w, 3, |a, f| {
            if let Some(Dlg::Hand { words: Some(w), bad, .. }) = &mut a.dlg {
                *bad = false;
                f(w);
            }
        }));
        let d = d.kid(bad.then(|| {
            div("hint badt")
                .role("alert")
                .css("margin-top:10px")
                .kid(t!("That isn’t your recovery code. Check the words."))
        }));
        return Foot::new().off(!full(w)).ok(d, t!("Hand over"), |a, _| a.hand_over());
    }
    let list = r.members.iter().filter(|(u, _)| &**u != ME && !a.is_bot(u)).map(|(u, role)| {
        let on = to == Some(u);
        let u2 = u.clone();
        button("mi")
            .key(u.clone())
            .role("radio")
            .attr("aria-checked", on.to_string())
            .css("min-height:40px")
            .kid(face_with(a, u, Look { size: 26.0, presence: true, behind: Some("var(--pop)"), ..Look::default() }))
            .kid(
                span("f1 row")
                    .css("gap:6px")
                    .kid(a.name_in(u, room))
                    .kid(new_tag(a, u))
                    .kid((*role > Role::Member).then(|| span("t3 sm").kid(t!("Admin")))),
            )
            .kid(span("rd").cls_if(on, "on"))
            .click(move |a, _| dlg!(a, Dlg::Hand { who, .. } => *who = Some(u2.clone())))
    });
    let d = dialog(t!("Choose a new owner"), 420.0)
        .kid(div("sc").css("max-height:300px;margin:4px -8px 0").role("radiogroup").kids(list));
    Foot::new().off(to.is_none()).ok(d, t!("Continue"), |a, c| {
        c.focus("first");
        dlg!(a, Dlg::Hand { words, .. } => *words = Some(vec![String::new(); 24].into()));
    })
}

/// Removing someone always turns off the room's invite links, because they may still have one.
fn remove(a: &App, u: &Id, room: &Id, clear: bool, how_far: usize, too: &[Id]) -> El<App> {
    let Some(r) = a.room(room) else { return div("") };
    let n = a.name_in(u, room);
    let owner = a.person(u).bot.as_ref().map(|b| b.owner.clone());
    let text = match &owner {
        Some(o) => t!("{name} stays. Only an admin can let the bot back in.", name = a.name_in(o, room)),
        None if clear => t!(
            "{name} keeps what others wrote, but gets nothing new. The room’s invite links stop working too.",
            name = n
        ),
        None => t!(
            "{name} keeps what they already have, but gets nothing new. The room’s invite links stop working too.",
            name = n
        ),
    };
    let bots = r.members.iter().map(|(b, _)| b).filter(|b| a.person(b).bot.as_ref().is_some_and(|x| x.owner == *u));
    let goes = bots.map(|b| {
        let keeps = a.person(b).bot.as_ref().is_some_and(|x| x.keeps);
        let why = if keeps {
            t!("It’s {name}’s bot, and it keeps this room going while everyone is away.", name = n)
        } else {
            t!("It’s {name}’s bot.", name = n)
        };
        div("row")
            .css("gap:10px;align-items:flex-start")
            .kid(face_with(a, b, Look { size: 20.0, behind: Some("var(--pop)"), ..Look::default() }))
            .kid(
                span("f1")
                    .kid(span("b5").kid(t!("{name} goes too", name = a.name_in(b, room))))
                    .kid(span("hint").css("display:block").kid(why)),
            )
    });
    let brought = a.brought(room, u);
    let others = brought.into_iter().map(|b| {
        let on = too.contains(&b);
        let words = div("")
            .css("display:contents")
            .kid(span("b5").kid(t!("Remove {name} too", name = a.name_in(&b, room))))
            .kid(" ")
            .kid(new_tag(a, &b))
            .kid(span("hint").css("display:block").kid(t!("{name} let them in.", name = n)));
        ck(on, words, move |a, on| {
            dlg!(a, Dlg::Remove { too, .. } => {
                too.retain(|x| *x != b);
                if on { too.push(b.clone()) }
            });
        })
    });
    let since: Vec<String> = since().into_iter().map(|(l, _)| l).collect();
    let words = div("")
        .css("display:contents")
        .kid(span("b5").kid(t!("Clear what they sent")))
        .kid(span("hint").css("display:block").kid(t!("Messages and files, for everyone.")));
    let wipe = div("row")
        .css("align-items:flex-start;gap:12px;min-height:38px")
        .kid(span("f1").kid(ck(clear, words, |a, on| dlg!(a, Dlg::Remove { clear, .. } => *clear = on))))
        .kid(clear.then(|| {
            let all = since.clone();
            pick(&since[how_far.min(3)], &since, &t!("Clear"), move |a, v| {
                let at = all.iter().position(|x| x == v).unwrap_or(1);
                dlg!(a, Dlg::Remove { since, .. } => *since = at);
            })
        }));
    let d = dialog(t!("Remove {name} from {room}?", name = n, room = r.name), 440.0)
        .sub(text)
        .kid(div("col").css("gap:14px;padding:6px 0 2px").kids(goes).kids(others).kid(wipe));
    Foot::new().danger().ok(d, t!("Remove"), |a, _| a.remove_people())
}

fn block(a: &App, u: &Id) -> El<App> {
    let n = a.name(u);
    let who = u.clone();
    let mut text = t!(
        "You won’t see or hear {name} anywhere, or get their messages, unless you unblock them. They aren’t told. In rooms you share they can still see and hear you.",
        name = n
    );
    if a.people.values().any(|p| p.bot.as_ref().is_some_and(|b| b.owner == *u)) {
        text = format!("{text} {}", t!("Their bots are blocked, too."));
    }
    let d = dialog(t!("Block {name}?", name = n), 440.0).sub(text);
    Foot::new().danger().ok(d, t!("Block"), move |a, _| {
        a.shut();
        a.block(&who);
    })
}

fn delete_message(a: &App, chat: &Id, msg: &Id) -> El<App> {
    let Some(m) = a.chat(chat).and_then(|c| c.msg(msg)) else { return div("") };
    let (c, id) = (chat.clone(), msg.clone());
    let room = a.room(chat).is_some();
    let d = dialog(t!("Delete this message?"), 440.0)
        .sub(if room { t!("It’s removed for everyone in the room.") } else { t!("It’s removed for both of you.") })
        .kid(
            div("box row")
                .css("gap:12px;padding:10px 12px;align-items:flex-start;margin-top:6px")
                .kid(face(a, &m.who, 24.0))
                .kid(span("f1").css("max-height:63px;overflow:hidden").kid(crate::format::line(m))),
        );
    Foot::new().danger().ok(d, t!("Delete"), move |a, _| {
        a.shut();
        a.delete_message(&c, &id);
    })
}

/// The next picture of the chat, or the one before.
fn beside(a: &App, back: bool) -> Option<(Id, usize)> {
    let Some(Dlg::Image { chat, msg, at }) = &a.dlg else { return None };
    let all = a.chat(chat)?.msgs.iter().flat_map(|m| m.files.iter().enumerate().map(move |(i, f)| (&m.id, i, f)));
    let shown = all.filter(|(.., f)| matches!(f, Att::Picture(f) if f.can_show()));
    let all: Vec<(&Id, usize)> = shown.map(|(m, i, _)| (m, i)).collect();
    let now = all.iter().position(|(m, i)| *m == msg && i == at)?;
    let to = if back { now.checked_sub(1)? } else { now + 1 };
    all.get(to).map(|(m, i)| ((*m).clone(), *i))
}

/// The picture that is open by itself, and those that the arrows lead to.
pub fn looked_at(a: &App) -> Vec<crate::app::FileAt> {
    let Some(Dlg::Image { chat, msg, at }) = &a.dlg else { return Vec::new() };
    let beside = [false, true].into_iter().filter_map(|back| beside(a, back));
    let all = std::iter::once((msg.clone(), *at)).chain(beside);
    all.map(|(m, i)| (chat.clone(), m, i)).collect()
}

fn turn_image(a: &mut App, back: bool) {
    let Some(to) = beside(a, back) else { return };
    dlg!(a, Dlg::Image { msg, at, .. } => (*msg, *at) = to);
}

fn image(a: &App, chat: &Id, msg: &Id, at: usize) -> El<App> {
    let Some(m) = a.chat(chat).and_then(|c| c.msg(msg)) else { return div("") };
    let Some(Att::Picture(f)) = m.files.get(at) else { return div("") };
    let (c, id, c3, id3) = (chat.clone(), msg.clone(), chat.clone(), msg.clone());
    let (w, h) = f.shape.unwrap_or((1280, 720));
    let ratio = w as f32 / h.max(1) as f32;
    // As large as fits, whichever side is the tight one.
    let width = (a.size.0 * 0.86).min(1080.0).min((a.size.1 - 140.0) * ratio);
    // The line above it has room for its words, however narrow the picture is.
    let whole = width.max((a.size.0 * 0.86).min(420.0));
    // At the edges of the window, where they stay however wide the pictures are.
    let aside = 14.0 - (a.size.0 - whole) / 2.0;
    let turn = |back: bool| {
        let (icon, what) =
            if back { ("chevron-left", t!("Previous picture")) } else { ("chevron-right", t!("Next picture")) };
        let none = beside(a, back).is_none();
        button("vb turn")
            .css(format!("{}:{aside}px", if back { "left" } else { "right" }))
            .disabled(none)
            .label(what.clone())
            .tip(what)
            .kid(ic(icon, 22.0))
            .click(move |a, _| turn_image(a, back))
    };
    let more = beside(a, true).is_some() || beside(a, false).is_some();
    let broken = f.shut == Some(Shut::Broken);
    div("scrim").css("background:rgba(12,12,11,.88);padding:0").on(On::Down, |a, _| a.shut()).kid(
        div("")
            .role("dialog")
            .label(f.name.clone())
            .attr("id", "dialog")
            .attr("tabindex", "-1")
            .css(format!("position:relative;width:{whole}px;color:#fff;outline:none"))
            .on(On::Down, |_, _| {})
            .on(On::Key, |a, c| {
                let back = match c.key() {
                    Some(Key::Left) => true,
                    Some(Key::Right) => false,
                    _ => return,
                };
                c.take();
                turn_image(a, back);
            })
            .kid(
                div("row")
                    .css("gap:10px;padding-bottom:12px")
                    .kid(face(a, &m.who, 28.0))
                    .kid(
                        span("f1")
                            .kid(span("b6").kid(f.name.clone()))
                            .kid(" ")
                            .kid(span("").css("opacity:.65").kid(when::size(f.size))),
                    )
                    .kid(
                        button("vb")
                            .label(t!("Save"))
                            .tip(t!("Save"))
                            .kid(ic("download", 16.0))
                            .click(move |a, _| a.save_file(&c, &id, at)),
                    )
                    .kid(button("vb").label(t!("Close")).tip(t!("Close")).kid(ic("x", 18.0)).click(|a, _| a.shut())),
            )
            .kid(
                div("")
                    .css(format!(
                        "position:relative;width:{width}px;margin:0 auto;aspect-ratio:{ratio};\
                         border-radius:var(--r3);overflow:hidden"
                    ))
                    // Nothing of the chat behind it shows where the picture will be.
                    .css_if(f.picture.is_none(), "background:#1a1a18")
                    .kid(match &f.picture {
                        Some(p) => still(p, "scene"),
                        // The arrows lead to pictures that aren't on this PC as well.
                        None => button("img")
                            .css("width:100%;height:100%")
                            .label(match f.shut {
                                Some(Shut::Huge) => t!("Show {name}", name = f.name),
                                Some(Shut::Broken) => t!("Save {name}", name = f.name),
                                None => t!("Download {name}", name = f.name),
                            })
                            .click(
                                move |a, _| {
                                    if broken { a.save_file(&c3, &id3, at) } else { a.get_file(&c3, &id3, at) }
                                },
                            )
                            .kid(super::chat::missing(a, f)),
                    }),
            )
            .kids(more.then(|| [turn(true), turn(false)]).into_iter().flatten()),
    )
}

// ---- sharing ----

fn screen_blocked() -> El<App> {
    let d = dialog(t!("Let Warble see your screen"), 440.0).sub(t!(
        "macOS has to allow this once. Turn on Warble under Screen & System Audio Recording. If macOS asks to reopen Warble, you’ll come straight back here."
    ));
    Foot::new().no(t!("Not now")).ok(d, t!("Open System Settings"), |a, _| {
        a.shut();
        a.send(Cmd::OpenSystemSettings("screen"));
    })
}

/// Some Linux desktops have no shortcut service. Warble never reads the keyboard itself, so the desktop runs these instead.
fn talk_commands() -> El<App> {
    let rows = [
        (t!("When you press the key"), "warble talk on"),
        (t!("When you let go"), "warble talk off"),
        (t!("If it only takes one"), "warble talk toggle"),
    ];
    let d = dialog(t!("Set your talk key in your desktop"), 460.0)
        .sub(t!(
            "Your desktop doesn’t pass shortcuts to apps. Open its keyboard settings and give these commands your key."
        ))
        .kid(div("opts").kids(rows.into_iter().map(|(l, c)| {
            div("li")
                .css("min-height:48px;padding:6px 0")
                .kid(div("lt").kid(div("").kid(l)))
                .kid(span("mono t2").css("font-size:13px").kid(c))
                .kid(copy(c, t!("Copy"), "s"))
        })));
    Foot::new().no(t!("Use voice activation")).ok(d, t!("I added them"), |a, _| {
        a.talk_commands = true;
        a.set(|p| p.push = true);
        a.shut();
    })
}

/// Windows hides the keyboard from ordinary apps while a game runs as administrator. Warble itself never runs that way.
fn talk_helper(a: &App, game: Option<&(Option<String>, String)>) -> El<App> {
    let title = match game.and_then(|g| g.0.as_deref()) {
        Some(g) if a.prefs.push => t!("{game} hides your talk key", game = g),
        Some(g) => t!("{game} hides your shortcuts", game = g),
        None => t!("Set up the talk key helper"),
    };
    // Whoever has said no for a game isn't asked again whenever it runs.
    let program = game.map(|g| g.1.clone()).filter(|p| !p.is_empty());
    let enough = move |a: &mut App, _: &mut Cx| {
        a.shut();
        if let Some(p) = program.clone() {
            a.set(|s| s.no_helper.push(p));
        }
    };
    if !a.admin {
        let text = if a.prefs.push {
            t!(
                "This game runs as administrator, so Windows keeps your keys from Warble. Only an administrator’s account can get around that, and yours isn’t one. In games like this, let Warble listen for your voice instead."
            )
        } else {
            t!(
                "Windows keeps your keys from Warble there, because this game runs as administrator. Only an administrator’s account can get around that, and yours isn’t one."
            )
        };
        return dialog(title, 440.0).sub(text).foot(btn("p", t!("OK")).attr("id", "ok").click(enough)).show();
    }
    let text = if game.is_some() {
        t!(
            "It runs as administrator, so Windows keeps your keys from Warble. A small helper can watch for the shortcuts you chose, and nothing else. Windows asks you once."
        )
    } else {
        t!(
            "Some games run as administrator, so Windows keeps your keys from Warble. A small helper can watch for the shortcuts you chose, and nothing else. Windows asks you once."
        )
    };
    let d = dialog(title, 440.0).sub(text);
    Foot::new().no(t!("Not now")).skip(enough).ok(d, t!("Set up helper"), |a, _| {
        a.shut();
        a.send(Cmd::InstallTalkHelper);
    })
}

fn share(a: &App, kind: Source, at: usize, sound: bool, quality: usize) -> El<App> {
    let list: Vec<_> = a.sources.iter().filter(|s| s.kind == kind).collect();
    let names = Dlg::qualities();
    let all: Vec<String> =
        names.iter().enumerate().map(|(i, (l, _))| if i == 0 { t!("Auto quality") } else { l.clone() }).collect();
    let left = if a.no_stream_sound {
        span("row t3 sm")
            .css("gap:8px")
            .tip(t!("Friends would hear themselves back"))
            .kid(ic("volume-x", 16.0))
            .kid(t!("Sound can’t be shared on this {pc}", pc = a.os.pc()))
    } else {
        label("row")
            .css("gap:10px")
            .kid(sw(sound, t!("Share sound"), |a, on| dlg!(a, Dlg::Share { sound, .. } => *sound = on)))
            .kid(span("").kid(if kind == Source::Screen { t!("Share computer sound") } else { t!("Share sound") }))
    };
    let choices = all.clone();
    let how = span("").tip(names[quality.min(3)].1.clone()).kid(pick_left(
        &all[quality.min(3)],
        &all,
        &t!("Quality"),
        move |a, v| {
            let at = choices.iter().position(|x| x == v).unwrap_or(0);
            dlg!(a, Dlg::Share { quality, .. } => *quality = at);
        },
    ));
    let tabs = seg(
        &kind,
        vec![
            (Source::Game, t!("Games"), Some("gamepad-2")),
            (Source::Window, t!("Windows"), Some("app-window")),
            (Source::Screen, t!("Screens"), Some("monitor")),
        ],
        t!("What to share"),
        |a, k| dlg!(a, Dlg::Share { kind, at, .. } => { *kind = k; *at = 0; }),
    );
    let cards = list.iter().enumerate().map(|(i, s)| {
        let on = i == at && !s.gone;
        let ring = if on { "inset 0 0 0 2px var(--t1)" } else { "inset 0 0 0 1px transparent" };
        button("")
            .key(s.id.clone())
            .role("radio")
            .attr("aria-checked", on.to_string())
            .css(format!("border-radius:var(--r3);padding:5px;box-shadow:{ring}"))
            .css_if(s.gone, "opacity:.4")
            .disabled(s.gone)
            .kid(
                div("")
                    .css("aspect-ratio:16/9;border-radius:8px;overflow:hidden;position:relative;box-shadow:0 0 0 1px var(--line);background:#0e0e0d")
                    .kid(match &s.still {
                        Some(p) => still(p, "scene"),
                        // Some windows give no picture before they are shared.
                        None => span("scene").css("display:grid;place-items:center;color:#8a8a86").kid(ic(
                            if kind == Source::Screen { "monitor" } else { "app-window" },
                            28.0,
                        )),
                    }),
            )
            .kid(div("el b5").css("padding:7px 4px 0").kid(s.title.clone()))
            .kid(div("xs t3").css("padding:0 4px 4px").kid(if s.gone { t!("Closed") } else { s.about.clone() }))
            .click(move |a, c| {
                dlg!(a, Dlg::Share { at, .. } => *at = i);
                if c.clicks > 1 {
                    a.start_share();
                }
            })
    });
    if list.first().is_some_and(|s| s.id == warble_screen::find::PICK) {
        // Here an app can't see what is open, so there is nothing to choose from until the desktop asks.
        let text = t!("Next, your desktop asks which window or screen to share.");
        return dialog(t!("Share your screen"), 560.0)
            .sub(text)
            .foot(left)
            .foot(span("f1"))
            .foot(how)
            .foot(btn("g", t!("Cancel")).click(|a, _| a.shut()))
            .foot(btn("p", t!("Share")).click(|a, _| a.start_share()))
            .show();
    }
    let none = list.is_empty().then(|| {
        div("t3 sm").css("grid-column:1/-1;padding:12px 6px").kid(match kind {
            Source::Game => t!("No games are running"),
            Source::Window => t!("No windows are open"),
            Source::Screen => t!("No screens found"),
        })
    });
    dialog(t!("Share your screen"), 640.0)
        .kid(div("row").css("justify-content:space-between;margin-top:2px").kid(tabs))
        .kid(
            div("")
                .css("display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px;min-height:156px;align-content:start")
                .role("radiogroup")
                .label(t!("Pick one"))
                .kids(cards)
                .kid(none),
        )
        .foot(left)
        .foot(span("f1"))
        .foot(how)
        .foot(btn("g", t!("Cancel")).click(|a, _| a.shut()))
        .foot(btn("p", t!("Share")).disabled(list.get(at).is_none_or(|s| s.gone)).click(|a, _| a.start_share()))
        .show()
}

fn mic_blocked(a: &App) -> El<App> {
    let title = match a.os {
        Os::Windows => t!("Windows is blocking your mic"),
        Os::Mac => t!("macOS is blocking your mic"),
        Os::Linux => t!("Your mic is blocked"),
    };
    let open = if a.os == Os::Mac { t!("Open System Settings") } else { t!("Open Settings") };
    let d = dialog(title, 440.0).sub(t!("Turn on microphone access for desktop apps, then come back here."));
    Foot::new().no(t!("Not now")).ok(d, open, |a, _| {
        a.shut();
        a.send(Cmd::OpenSystemSettings("mic"));
    })
}

// ---- people ----

fn new_dm(a: &App, text: &str) -> El<App> {
    let link = links::find(text);
    let want = plain(text.trim());
    let mut us: Vec<&Id> = a
        .people
        .iter()
        .filter(|(u, p)| &***u != ME && !p.blocked && plain(&p.name).contains(&want) && a.met(u))
        // Whoever only asks to write with you isn't someone you know.
        .filter(|(u, _)| !a.requests.contains(u))
        .map(|(u, _)| u)
        .collect();
    us.sort_by_cached_key(|u| (a.is_bot(u), warble_core::by_name(&a.name(u))));
    let none = (us.is_empty() && link.is_none()).then(|| {
        if want.is_empty() {
            t!("People from your rooms show here. To write to someone else, paste their link.")
        } else {
            t!("Nobody by that name in your rooms")
        }
    });
    let first = us.first().filter(|_| !want.is_empty()).map(|u| (*u).clone());
    let typed = link.clone().map(|(_, l)| l);
    let rows = us.into_iter().map(|u| {
        let room = a.rooms.iter().find(|(_, r)| r.role(u).is_some()).map(|(_, r)| r.name.clone());
        let u2 = u.clone();
        button("mi")
            .key(u.clone())
            .css("min-height:42px")
            .kid(face_with(a, u, Look { size: 28.0, presence: true, behind: Some("var(--pop)"), ..Look::default() }))
            .kid(
                span("f1 row")
                    .css("gap:7px")
                    .kid(span("el").kid(a.name(u)))
                    .kid(new_tag(a, u))
                    .kid(bot_tag(a, u, false)),
            )
            .kid(span("t3 sm el").css("max-width:170px").kid(room))
            .click(move |a, _| {
                a.shut();
                a.dm(&u2);
            })
    });
    let list = div("sc").css("height:292px;margin:0 -8px");
    let list = if let Some((kind, url)) = link {
        let room = kind == links::Kind::Room;
        list.kid(
            button("mi")
                .css("min-height:42px")
                .kid(ic("link", 16.0))
                .kid(span("").kid(if room { t!("Open this invite") } else { t!("Open this link") }))
                .click(move |a, c| a.follow(c, &url)),
        )
    } else {
        list.kids(rows)
    };
    dialog(t!("New message"), 420.0)
        .kid(enter(
            input("in", text, t!("A name, or someone’s link"))
                .attr("id", "first")
                .label(t!("Name or link"))
                .css("margin-top:4px")
                .on(On::Input, |a, c| dlg!(a, Dlg::NewDm { text } => text.clone_from(&c.text))),
            move |a, c| match (&typed, &first) {
                (Some(url), _) => a.follow(c, url),
                (None, Some(u)) => {
                    a.shut();
                    a.dm(u);
                }
                (None, None) => {}
            },
        ))
        .kid(list.kid(none.map(|l| para("t3").css("padding:12px").kid(l))))
        .foot(btn_i("g", "qr-code", t!("Your link")).click(|a, c| a.ask(c, Dlg::MyLink { ask: false })))
        .foot(btn_i("g", "camera", t!("Scan")).click(|a, c| a.ask(c, Dlg::Scan(Scan::Link))))
        .foot(span("f1"))
        .show()
}

fn my_link(a: &App, ask: bool) -> El<App> {
    let url = a.my_link.clone();
    let d = dialog(t!("Your link"), 420.0)
        .sub(t!("Anyone with it can ask to message you. It doesn’t show your IP address."))
        .kid(div("").css("display:grid;place-items:center;padding:10px 0 4px").kid(
            div("").css("box-shadow:0 0 0 1px var(--line);border-radius:var(--r3);background:#fff;padding:8px").kid(
                if url.is_empty() {
                    div("").css("width:172px;height:172px;display:grid;place-items:center").kid(span("spin"))
                } else {
                    qr(a.qr(&url), 172.0)
                },
            ),
        ))
        .kid(link_box(&url, t!("Copy")))
        .kid((url.is_empty() && a.link_waits).then(|| {
            para("hint").css("margin-top:8px").kid(t!(
                "Your link isn’t ready yet. Warble can’t reach the servers that keep your IP address out of it, and keeps trying."
            ))
        }));
    if ask {
        return d
            .foot(span("f1 sm t2").kid(t!("The old link stops working.")))
            .foot(btn("g", t!("Keep it")).click(|a, _| dlg!(a, Dlg::MyLink { ask } => *ask = false)))
            .foot(btn("d", t!("Reset")).click(|a, _| {
                dlg!(a, Dlg::MyLink { ask } => *ask = false);
                a.send(Cmd::NewDmLink);
                a.toast(t!("You have a new link")).icon = Some("check");
            }))
            .show();
    }
    d.foot(btn("g", t!("Reset link")).click(|a, _| dlg!(a, Dlg::MyLink { ask } => *ask = true)))
        .foot(span("f1"))
        .foot(btn("p", t!("Done")).click(|a, _| a.shut()))
        .show()
}

fn verify(a: &App, u: &Id, show: bool) -> El<App> {
    let n = a.name(u);
    let done = a.person(u).verified;
    let code = a.safety.get(u).cloned().unwrap_or_default();
    let inner = if show { qr(a.qr(&code.replace(' ', "")), 168.0) } else { fives(&code).css("font-size:19px") };
    let (u1, u2) = (u.clone(), u.clone());
    dialog(if done { t!("{name} is verified", name = n) } else { t!("Verify {name}", name = n) }, 460.0)
        .sub(if show {
            t!("In person, one of you presses Scan and points the camera at the other’s code. If it matches, you’re talking to the right person.")
        } else {
            t!("Compare these numbers in person or on a call. If they match, you’re talking to the right person.")
        })
        .kid(div("box").css("padding:20px 12px;margin-top:6px;height:208px;display:grid;place-items:center").kid(inner))
        .foot(
            btn_i("g", if show { "hash" } else { "qr-code" }, if show { t!("Numbers") } else { t!("QR code") })
                .click(|a, _| dlg!(a, Dlg::Verify { qr, .. } => *qr = !*qr)),
        )
        .foot(btn_i("g", "camera", t!("Scan")).click(move |a, c| a.ask(c, Dlg::Scan(Scan::Safety(u1.clone())))))
        .foot(span("f1"))
        .foot(if done {
            btn("", t!("Remove check")).click(move |a, _| a.set_verified(&u2, false))
        } else {
            btn("p", t!("They match")).click(move |a, _| a.set_verified(&u2, true))
        })
        .show()
}

fn scan(a: &App) -> El<App> {
    let corner = |right: bool, low: bool| {
        let (x, y) = (if right { "right" } else { "left" }, if low { "bottom" } else { "top" });
        span("").css(format!(
            "position:absolute;{x}:0;{y}:0;width:34px;height:34px;border-{x}:3px solid;border-{y}:3px solid;border-{y}-{x}-radius:12px"
        ))
    };
    let frame = div("")
        .css("width:176px;height:176px;position:relative;color:#fff")
        .kids([(false, false), (true, false), (false, true), (true, true)].map(|(r, l)| corner(r, l)));
    let words = a.no_camera.map_or_else(
        || t!("Hold the code inside the frame"),
        |why| match why {
            NoCamera::Missing => t!("No camera found"),
            NoCamera::Blocked => t!("Warble can’t use your camera"),
        },
    );
    let mut view = div("").css(
        "aspect-ratio:4/3;flex-shrink:0;border-radius:var(--r3);background:#1d1d1c;position:relative;overflow:hidden;display:grid;place-items:center;margin-top:6px",
    );
    if let Some(v) = &a.camera {
        view = view.kid(div("").css("position:absolute;inset:0").body(Body::Video { of: v.clone(), cover: true }));
    }
    dialog(t!("Scan a code"), 440.0)
        .sub(t!("The camera is only on while this is open. Nothing is saved."))
        .kid(view.kid(frame).kid(span("sm").css("position:absolute;bottom:16px;color:#fff").kid(words)))
        .foot(span("f1"))
        .foot(btn("", t!("Cancel")).click(|a, _| a.shut()))
        .show()
}

/// The same card rings inside the window and, when that is closed, as the system's own notification. Over a game it has a
/// window of its own.
pub fn ring(a: &App) -> Option<El<App>> {
    ring_at(a, &format!("left:calc(50% + {}px);top:60px", a.notices_from.unwrap_or_else(|| a.covered()) / 2.0 - 192.0))
}

/// How large the window is that has only this card in it, with room for its shadow.
pub const RING: (f32, f32) = (416.0, 104.0);

/// The same card in a window of its own, over a game.
pub fn ring_alone(a: &App) -> Option<El<App>> {
    ring_at(a, "right:16px;bottom:16px")
}

/// Where someone who is in voice goes away from when they answer.
pub fn leaves(a: &App) -> Option<String> {
    let v = a.voice.as_ref()?;
    let room = || a.room(&v.room).map(|r| r.name.clone()).unwrap_or_default();
    Some(t!("Answering leaves {name}", name = if v.side.is_empty() { room() } else { v.side.to_string() }))
}

fn ring_at(a: &App, place: &str) -> Option<El<App>> {
    let u = a.ringing.clone()?;
    let text = leaves(a).unwrap_or_else(|| t!("Calling you"));
    let small = "width:36px;height:36px;border-radius:var(--r2)";
    let (u1, u2) = (u.clone(), u.clone());
    let look = Look { size: 44.0, rings: true, ..Look::default() };
    Some(
        div("toast")
            .attr("data-over", "")
            .key("ring")
            .role("alertdialog")
            .label(t!("{name} is calling", name = a.name(&u)))
            .css(format!("position:absolute;{place};z-index:61;width:384px;padding:14px;max-width:none"))
            .kid(face_with(a, &u, look))
            .kid(
                div("f1")
                    .kid(div("b6 row").css("font-size:15px;gap:6px").kid(a.name(&u)).kid(new_tag(a, &u)))
                    .kid(div("t2 sm").kid(text)),
            )
            .kid(
                button("leave no")
                    .css(small)
                    .label(t!("Decline"))
                    .tip(t!("Decline"))
                    .kid(ic("phone-off", 16.0))
                    .click(move |a, _| a.decline(&u1)),
            )
            .kid(
                button("leave ans")
                    .css(small)
                    .label(t!("Answer"))
                    .tip(t!("Answer"))
                    .kid(ic("phone", 16.0))
                    .click(move |a, _| a.answer(&u2)),
            ),
    )
}

// ---- you: recovery, devices, backup ----

pub fn full(words: &[String]) -> bool {
    words.iter().all(|w| !w.trim().is_empty())
}

type Words = Rc<dyn Fn(&mut App, &dyn Fn(&mut Vec<String>))>;

/// A box for each word. Pasting all of them into one fills the rest.
pub fn word_entry(
    words: &[String],
    across: u8,
    edit: impl Fn(&mut App, &dyn Fn(&mut Vec<String>)) + 'static,
) -> El<App> {
    let edit: Words = Rc::new(edit);
    let list = bip39::Language::English.word_list();
    let boxes = words.iter().enumerate().map(|(i, w)| {
        // While someone is still at a word, only its start has to be right.
        let over = words[i + 1..].iter().any(|w| !w.is_empty());
        let fits = |x: &&str| if over { *x == w } else { x.starts_with(w.as_str()) };
        let bad = !w.is_empty() && !list.iter().any(fits);
        let edit = edit.clone();
        let next = i + 1 < words.len();
        div("row in")
            .cls_if(bad, "bad")
            .css("height:32px;padding:0 4px 0 8px;gap:6px")
            .kid(span("xs t3 num").css("width:16px;flex:none").kid((i + 1).to_string()))
            .kid(
                input("", w.clone(), "")
                    .attr("id", if i == 0 { "first".to_owned() } else { format!("word{i}") })
                    .label(t!("Word {n}", n = i + 1))
                    .attr("data-secret", "")
                    .attr_if(bad, "aria-invalid", "true")
                    .attr_if(bad, "aria-description", t!("This isn’t one of the words"))
                    .css("border:0;background:none;width:100%;min-width:0;font:500 13px/18px var(--mono)")
                    .on(On::Input, move |a, c| {
                        let mut typed: SecretWords =
                            c.text.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().into();
                        // Words that were written down often have numbers or commas around them.
                        if typed.len() > 1 {
                            typed = typed
                                .iter()
                                .map(|w| w.trim_matches(|c: char| !c.is_alphabetic()).to_owned())
                                .filter(|w| !w.is_empty())
                                .collect::<Vec<_>>()
                                .into();
                        }
                        let ends = c.text.ends_with(char::is_whitespace) && typed.len() == 1;
                        edit(a, &|w: &mut Vec<String>| {
                            if typed.len() > 1 {
                                let from = if typed.len() >= w.len() { 0 } else { i };
                                for (slot, t) in w[from..].iter_mut().zip(typed.iter()) {
                                    slot.clone_from(t);
                                }
                            } else {
                                w[i] = typed.first().cloned().unwrap_or_default();
                            }
                        });
                        // A space goes on to the next word, the way one would write them down.
                        if ends && next {
                            c.ask(warble_ui::Ask::Focus(format!("word{}", i + 1), true));
                        }
                    }),
            )
    });
    div("")
        .kid(
            div("")
                .css(format!(
                    "display:grid;grid-template-columns:repeat({across},minmax(0,1fr));gap:8px;margin-top:6px"
                ))
                .kids(boxes),
        )
        .kid(div("row").css("gap:6px;margin-top:12px").kid(btn_i("s", "copy", t!("Paste")).click(|_, c| {
            c.ask(warble_ui::Ask::Focus("first".into(), true));
            c.ask(warble_ui::Ask::Paste);
        })))
}

/// A code that nobody else may hear. Like [`words`], it is read once the keyboard is on it.
pub fn secret(code: &str, label: String) -> El<App> {
    div("").role("list").label(label).kid((!code.is_empty()).then(|| {
        span("one")
            .role("listitem")
            .attr("tabindex", "0")
            .label(code)
            .kid(span("").attr("aria-hidden", "true").kid(code.to_owned()))
    }))
}

/// Words that nobody else may hear. A screen reader would read plain text aloud as soon as the dialog opens, so they are a
/// list to go through with the arrow keys instead.
pub fn words(list: &[String], label: String) -> El<App> {
    div("words").role("list").label(label).attr("data-grid", "").kids(list.iter().enumerate().map(|(i, w)| {
        span("")
            .role("listitem")
            .attr("tabindex", "0")
            .label(format!("{} {w}", i + 1))
            .kid(Element::new("i", "").attr("aria-hidden", "true").kid((i + 1).to_string()))
            .kid(span("").attr("aria-hidden", "true").kid(w.clone()))
    }))
}

/// Which words are asked for.
pub const CHECK: [usize; 3] = [3, 11, 19];

/// What the system calls its own lock, where it has one.
pub fn lock_name(a: &App) -> String {
    match a.os {
        Os::Windows if a.has_lock() => "Windows Hello".into(),
        Os::Mac if a.has_lock() => "Touch ID".into(),
        _ => t!("a passphrase"),
    }
}

/// A passphrase nobody can guess needs at least this many letters.
pub const LONG: usize = 12;

fn recovery(a: &App, step: u8, words: &[Secret; 3], pass: &str) -> El<App> {
    let pc = a.os.pc();
    if step == 2 {
        let own = !a.has_lock();
        let lock = lock_name(a);
        let title = if own { t!("Choose a passphrase") } else { t!("Lock it with {lock}", lock = lock) };
        let d = dialog(title, 440.0).sub(if own {
            t!("Warble asks for it before anything that could let someone else be you, like adding a device or exporting a backup. Chat and calls never ask.")
        } else {
            t!("Warble asks for {lock} before anything that could let someone else be you, like adding a device or exporting a backup. Chat and calls never ask.", lock = lock)
        });
        if !own {
            let failed = a.lock_failed;
            return d
                .kid(failed.then(|| {
                    div("hint badt")
                        .css("margin-top:6px")
                        .kid(t!("{lock} didn’t lock it. Try again, or use a passphrase.", lock = lock))
                }))
                .foot(failed.then(|| {
                    btn("g", t!("Use a passphrase")).click(|a, c| {
                        a.no_lock = true;
                        c.focus("first");
                    })
                }))
                .foot(span("f1"))
                .foot(
                    btn("p", if failed { t!("Try again") } else { t!("Turn on") }).click(|a, _| a.lock_identity(None)),
                )
                .show();
        }
        let d = d.kid(
            div("")
                .kid(
                    div("row in")
                        .css("gap:2px;padding:0 4px 0 12px;margin-top:6px")
                        .kid(
                            bare_input(pass, t!("Four or more random words"), t!("Passphrase"))
                                .attr("id", "first")
                                .attr("data-secret", "")
                                .on(On::Input, |a, c| {
                                    dlg!(a, Dlg::Recovery { pass, .. } => *pass = c.text.clone().into());
                                }),
                        )
                        .kid(pass.is_empty().then(|| {
                            btn("s g", t!("Suggest one")).click(|a, _| {
                                let p = a.suggest();
                                dlg!(a, Dlg::Recovery { pass, .. } => *pass = p);
                            })
                        })),
                )
                .kid(
                    para("hint")
                        .css("margin-top:8px")
                        .kid(t!("If you skip this, any program you run could copy your identity.")),
                ),
        );
        return Foot::new().no(t!("Skip")).skip(|a, c| a.recovery_saved(c)).off(pass.chars().count() < LONG).ok(
            d,
            t!("Save"),
            |a, _| {
                let Some(Dlg::Recovery { pass, .. }) = &a.dlg else { return };
                let pass = pass.clone();
                a.lock_identity(Some(pass));
            },
        );
    }
    if step == 0 {
        let d = dialog(t!("Your recovery code"), 520.0)
            .sub(t!(
                "Write these 24 words on paper, in order. They bring you back if you lose this {pc}, and Warble can’t show them again.",
                pc = pc
            ))
            .kid(self::words(&a.seed, t!("Your recovery code")).cls("box").css("margin-top:6px"))
            .kid(
                div("row t3 sm")
                    .css("gap:7px")
                    .kid(ic("eye-off", 14.0))
                    .kid(t!("Hidden while you share your screen")),
            );
        return Foot::new().no(t!("Later")).left(Some(copy_secret(Secret::new(a.seed.join(" ")), t!("Copy"), "g"))).ok(
            d,
            t!("I wrote them down"),
            |a, c| {
                c.focus("first");
                dlg!(a, Dlg::Recovery { step, .. } => *step = 1);
            },
        );
    }
    let right = |j: usize| {
        let x = words[j].trim().to_lowercase();
        a.seed.get(CHECK[j]).map_or((false, false), |w| (x == *w, x.len() >= w.len() && x != *w))
    };
    let rows = CHECK.iter().enumerate().map(|(j, i)| {
        let (ok, bad) = right(j);
        div("row")
            .css("gap:12px;position:relative")
            .kid(label("t2").css("width:66px;flex:none;white-space:nowrap").kid(t!("Word {n}", n = i + 1)))
            .kid(
                input("in", words[j].as_str(), "")
                    .cls_if(bad, "bad")
                    .attr_if(bad, "aria-invalid", "true")
                    .attr("data-secret", "")
                    .attr("id", if j == 0 { "first".to_owned() } else { format!("check{j}") })
                    .label(t!("Word {n}", n = i + 1))
                    .attr_if(bad, "aria-description", t!("This isn’t the right word"))
                    .css("font-family:var(--mono);font-size:13.5px")
                    .on(On::Input, move |a, c| {
                        dlg!(a, Dlg::Recovery { words, .. } => words[j] = c.text.clone().into());
                    }),
            )
            .kid(span("okt").css("position:absolute;right:11px;top:10px").kid(ok.then(|| ic("check", 16.0))))
    });
    dialog(t!("Check three words"), 420.0)
        .kid(div("col").css("gap:10px;margin-top:6px").kids(rows))
        .foot(btn("g", t!("Back")).click(|a, _| dlg!(a, Dlg::Recovery { step, .. } => *step = 0)))
        .foot(span("f1"))
        .foot(btn("p", t!("Continue")).disabled(!(0..3).all(|j| right(j).0)).click(|a, c| {
            c.focus("first");
            if a.locked {
                a.recovery_saved(c);
            } else {
                dlg!(a, Dlg::Recovery { step, .. } => *step = 2);
            }
        }))
        .show()
}

fn lock(why: &str, pass: &str, bad: bool) -> El<App> {
    let d = dialog(t!("Enter your passphrase"), 420.0).sub(why).kid(
        div("")
            .css("margin-top:6px")
            .kid(enter(
                input("in", pass, "")
                    .cls_if(bad, "bad")
                    .attr_if(bad, "aria-invalid", "true")
                    .attr("id", "first")
                    .label(t!("Passphrase"))
                    .field(|f| f.secret = true)
                    .on(On::Input, |a, c| {
                        dlg!(a, Dlg::Lock { pass, bad, .. } => { *pass = c.text.clone().into(); *bad = false; });
                    }),
                |a, c| a.try_unlock(c),
            ))
            .kid(bad.then(|| div("hint badt").css("margin-top:6px").kid(t!("That isn’t your passphrase.")))),
    );
    Foot::new().skip(|a, c| a.back_from_lock(c)).off(pass.trim().is_empty()).ok(d, t!("Unlock"), |a, c| a.try_unlock(c))
}

/// Six boxes that read as one field, so typing and pasting both just work.
pub fn digits(value: &str, set: impl Fn(&mut App, &mut Cx, String) + 'static) -> El<App> {
    let v: Vec<char> = value.chars().collect();
    label("digits")
        .kid(input("", value, "").attr("id", "first").label(t!("Six digits")).field(|f| f.max = Some(7)).on(
            On::Input,
            move |a, c| {
                let v = c.text.chars().filter(char::is_ascii_digit).take(6).collect();
                set(a, c, v);
            },
        ))
        .kids((0..6).map(|i| {
            span("")
                .cls_if(i == v.len().min(5), "on")
                .cls_if(i == 3, "gp")
                .kid(v.get(i).map(ToString::to_string).unwrap_or_default())
        }))
}

fn link_device(a: &App, step: u8, as_words: bool, typed: &str) -> El<App> {
    if step == 2 {
        let d =
            dialog(t!("Those digits don’t match"), 420.0).sub(t!("Nothing was linked. Start again with a new code."));
        return Foot::new().ok(d, t!("New code"), |a, c| a.ask(c, Dlg::link()));
    }
    if step == 1 {
        return dialog(t!("Type the six digits"), 420.0)
            .sub(t!("Your other device is showing them now. If it isn’t, press Cancel."))
            .kid(div("").css("padding:10px 0 2px").kid(digits(typed, |a, c, v| a.type_digits(c, v))))
            .foot(span("f1"))
            .foot(btn("", t!("Cancel")).click(|a, _| a.shut()))
            .show();
    }
    let show = if as_words {
        words(&a.link_words, t!("Link a device")).css("width:100%;padding:12px 26px")
    } else {
        qr(a.qr(&a.link_words.join(" ")), 184.0)
    };
    let line = |icon: &'static str, text: String| div("row").css("gap:8px").kid(ic(icon, 14.0)).kid(text);
    dialog(t!("Link a device"), 440.0)
        .sub(t!("On the other device, open Warble and choose “I already use Warble”."))
        .kid(div("box").css("display:grid;place-items:center;min-height:216px;margin-top:6px").kid(show))
        .kid(
            div("col t3 sm")
                .css("gap:6px")
                .kid(line("shield-alert", t!("Never share this code. Nobody from Warble will ask for it.")))
                .kid(line("clock", t!("Works once, for the next {n} minutes", n = a.link_minutes))),
        )
        .foot(
            btn("g", if as_words { t!("Show the QR code") } else { t!("No camera? Use words") })
                .click(|a, _| dlg!(a, Dlg::LinkDevice { words, .. } => *words = !*words)),
        )
        .foot(span("f1"))
        .foot(span("spin"))
        .foot(span("t2 sm").kid(t!("Waiting for your device")))
        .show()
}

fn remove_device(a: &App, id: &Id) -> El<App> {
    let name = a.devices.iter().find(|d| d.id == *id).map(|d| d.name.clone()).unwrap_or_default();
    let id = id.clone();
    dialog(t!("Remove {name}?", name = name), 440.0)
        .sub(t!("It’s signed out and gets nothing new. If it was stolen, reset your identity instead."))
        .foot(btn("g", t!("It was stolen")).click(|a, c| {
            a.ask(c, Dlg::Reset { words: vec![String::new(); 24].into() });
        }))
        .foot(span("f1"))
        .foot(btn("g", t!("Cancel")).click(|a, _| a.shut()))
        .foot(btn("d", t!("Remove")).click(move |a, c| a.remove_device(c, &id)))
        .show()
}

fn reset(a: &App, words: &[String]) -> El<App> {
    let talks = a.voice.is_some() || a.call.is_some();
    let bots = a.bots.iter().any(|b| !b.fresh);
    let text = [
        Some(t!(
            "Use this if a device was stolen. Your other devices are signed out once they reach someone you share a room with, and you get a new recovery code. You keep your rooms, but your message link changes, so replace it wherever you’ve posted it."
        )),
        talks.then(|| t!("You also leave voice, and can join again right after.")),
        bots.then(|| t!("Your bots leave their rooms. You can turn them on again in Settings.")),
    ];
    let d = dialog(t!("Reset your identity"), 560.0)
        .sub(text.into_iter().flatten().collect::<Vec<_>>().join(" "))
        .kid(span("lab").css("margin:6px 0 -8px").kid(t!("Enter your recovery code")))
        .kid(word_entry(words, 3, |a, f| dlg!(a, Dlg::Reset { words } => f(words))));
    Foot::new().danger().off(!full(words)).ok(d, t!("Reset identity"), |a, c| a.reset_identity(c))
}

fn address() -> El<App> {
    let d = dialog(t!("Change this device’s address?"), 430.0).sub(t!(
        "People you no longer share a room with won’t be able to find it. Your friends reconnect automatically."
    ));
    Foot::new().ok(d, t!("Change address"), |a, c| {
        a.lock(c, t!("Warble wants to change this device’s address."), |a, _| {
            a.send(Cmd::NewAddress);
            a.shut();
            a.toast(t!("This device has a new address")).icon = Some("check");
        });
    })
}

fn export(a: &App, history: bool, pass: Option<&str>, see: bool) -> El<App> {
    let first = a.code_here && !a.code_saved;
    let lost = !a.code_here && !a.code_saved;
    let weak = pass.is_some_and(|p| p.chars().count() < LONG);
    let opts = div("opts")
        .kid(
            div("li")
                .kid(
                    div("lt")
                        .kid(div("").kid(t!("Include message history")))
                        .kid(div("ld").kid(t!("About {size}", size = when::size(a.history_size)))),
                )
                .kid(sw(history, t!("Include message history"), |a, on| {
                    dlg!(a, Dlg::Export { history, .. } => *history = on);
                })),
        )
        .kid((!lost).then(|| {
            div("li").kid(div("lt").kid(div("").kid(t!("Unlock it with")))).kid(seg(
                &pass.is_some(),
                vec![(false, t!("Recovery code"), None), (true, t!("Passphrase"), None)],
                t!("Unlock it with"),
                |a, p| dlg!(a, Dlg::Export { pass, .. } => *pass = p.then(Secret::default)),
            ))
        }));
    let d =
        dialog(t!("Export a backup"), 460.0).sub(t!("An encrypted file of your identity, rooms and people.")).kid(opts);
    // The backup doesn't hold the code, and one that nobody has written down can't open anything. So saving it comes first,
    // and afterwards this comes back.
    let d = if let Some(p) = pass.filter(|_| !first) {
        let hint = if p.is_empty() {
            t!("Four or more random words work well.")
        } else if weak {
            t!("Too easy to guess. Use four or more words.")
        } else {
            t!("Write it down. Without it, nobody can open this file.")
        };
        let end = if p.is_empty() {
            btn("s g", t!("Suggest one")).click(|a, _| {
                let s = a.suggest();
                dlg!(a, Dlg::Export { pass, see, .. } => { *pass = Some(s); *see = true; });
            })
        } else {
            ib(if see { "eye-off" } else { "eye" }, if see { t!("Hide") } else { t!("Show") })
                .click(|a, _| dlg!(a, Dlg::Export { see, .. } => *see = !*see))
        };
        d.kid(
            div("")
                .key("pass")
                .kid(
                    div("row in")
                        .css("gap:2px;padding:0 4px 0 12px")
                        .kid(
                            bare_input(p, t!("Passphrase"), t!("Passphrase"))
                                .attr("id", "first")
                                .attr("data-secret", "")
                                .field(|f| f.secret = !see)
                                .on(On::Input, |a, c| {
                                    dlg!(a, Dlg::Export { pass, .. } => *pass = Some(c.text.clone().into()));
                                }),
                        )
                        .kid(end),
                )
                .kid(para("hint").css("margin-top:8px").kid(hint)),
        )
    } else {
        d.kid(para("hint").key("code").kid(if first {
            t!("You haven’t saved your recovery code yet. Save it first, because the backup doesn’t contain it.")
        } else {
            t!("You’ll need your 24 words to open this file.")
        }))
    };
    let label = if first { t!("Save recovery code") } else { t!("Save file") };
    Foot::new().off(weak && !first).ok(d, label, move |a, c| {
        if first {
            let back = a.dlg.clone();
            return a.ask(c, Dlg::recovery(back));
        }
        a.export(c);
    })
}

/// The file you picked, the same in setup and in Settings.
pub fn backup_file(path: &std::path::Path, size: u64, saved: &str) -> El<App> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    div("row box")
        .css("gap:12px;padding:10px 8px 10px 14px;margin-bottom:14px")
        .kid(span("t2").kid(ic("hard-drive", 20.0)))
        .kid(div("f1").kid(div("el b5").kid(name)).kid(div("xs t3").kid(t!(
            "{size}, saved {when}",
            size = when::size(size),
            when = saved
        ))))
        .kid(btn("s g", t!("Change")).click(|a, _| a.pick_backup()))
}

fn import(a: &App, pass: &str, bad: bool) -> El<App> {
    let Some(Dlg::Import { path, size, saved, locked, .. }) = &a.dlg else { return div("") };
    let sub = if *locked { t!("You locked this one with a passphrase.") } else { t!("Your 24 words open this one.") };
    let name = if *locked { t!("Passphrase") } else { t!("Recovery code") };
    let secret = *locked;
    let d = dialog(t!("Open your backup"), 440.0).sub(sub).kid(
        div("")
            .css("margin-top:6px")
            .kid(backup_file(path, *size, saved))
            .kid(label("lab").kid(name.clone()))
            .kid(enter(
                input("in", pass, "")
                    .cls_if(bad, "bad")
                    .attr_if(bad, "aria-invalid", "true")
                    .attr("id", "first")
                    .label(name)
                    .attr("data-secret", "")
                    .field(|f| f.secret = secret)
                    .on(On::Input, |a, c| {
                        dlg!(a, Dlg::Import { pass, bad, .. } => { *pass = c.text.clone().into(); *bad = false; });
                    }),
                |a, _| a.import(),
            ))
            .kid(bad.then(|| div("hint badt").css("margin-top:6px").kid(t!("That doesn’t open this file.")))),
    );
    let d = if a.opening { d.foot(span("spin")) } else { d };
    Foot::new().off(pass.trim().is_empty() || a.opening).ok(d, t!("Open backup"), |a, _| a.import())
}

fn new_emoji(a: &App, room: &Id, name: &str, of: &Portrait) -> El<App> {
    // The new one would take the place of the other in everything that was written with it.
    let taken = a.room(room).is_some_and(|r| r.emoji.iter().any(|e| e.name == name));
    let fits = name.len() >= 2 && !taken && matches!(of, Portrait::Own(..));
    let hint = match name.len() {
        1 => Some(div("hint").css("margin-top:5px").kid(t!("Two letters or more."))),
        _ if taken => Some(div("hint badt").css("margin-top:5px").kid(t!("There’s already an emoji with that name."))),
        _ => None,
    };
    let show = match of {
        Portrait::Own(p, _) => own_emoji(name, p).css("width:48px;height:48px"),
        _ => ic_w("image-plus", 24.0, 1.55),
    };
    let (r, r2) = (room.clone(), room.clone());
    let d = dialog(t!("Add an emoji"), 400.0).kid(
        div("row")
            .css("gap:16px;margin-top:6px")
            .kid(
                button("ib")
                    .label(t!("Choose a picture"))
                    .css("width:72px;height:72px;border-radius:var(--r3);background:var(--fill)")
                    .kid(show)
                    .click(|a, _| a.pick_picture(|a, p| dlg!(a, Dlg::NewEmoji { face, .. } => *face = p))),
            )
            .kid(
                div("f1")
                    .kid(label("lab").kid(t!("Name")))
                    .kid(enter(
                        input("in", name, "")
                            .cls_if(taken, "bad")
                            .attr_if(taken, "aria-invalid", "true")
                            .attr("id", "first")
                            .label(t!("Name"))
                            .field(|f| f.max = Some(24))
                            .on(On::Input, |a, c| {
                                let n: String =
                                    c.text.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
                                dlg!(a, Dlg::NewEmoji { name, .. } => *name = n);
                            }),
                        move |a, _| {
                            if fits {
                                a.add_emoji(&r2);
                            }
                        },
                    ))
                    .kid(hint),
            ),
    );
    Foot::new().off(!fits).ok(d, t!("Add"), move |a, _| a.add_emoji(&r))
}

fn old(a: &App, room: &Id) -> El<App> {
    let who = a.chat(room).and_then(|c| c.old.clone()).map(|u| a.name_in(&u, room)).unwrap_or_default();
    let r = room.clone();
    let d = dialog(t!("{name}’s Warble is too old", name = who), 440.0).sub(t!(
        "The room is ready to move to a newer version, but {name} hasn’t updated for 30 days. If you move now, {name} has to update before coming back. Nothing is lost.",
        name = who
    ));
    Foot::new().no(t!("Wait for {name}", name = who)).ok(d, t!("Move without {name}", name = who), move |a, _| {
        a.shut();
        a.chat_mut(&r).old = None;
        a.send(Cmd::MoveRoomOn { room: r.clone() });
        let name = a.room(&r).map(|r| r.name.clone()).unwrap_or_default();
        a.toast(t!("{name} is up to date", name = name)).icon = Some("circle-check");
    })
}

fn quit(a: &App) -> El<App> {
    let text = if let (crate::app::View::Setup, Some((bot, _))) = (a.view, &a.filled.running) {
        t!("{name} is offline until you open it again.", name = a.name(bot))
    } else if a.voice.is_some() || a.call.is_some() {
        t!("You’ll leave voice, and friends can’t reach you until you open it again.")
    } else {
        t!("Friends can’t reach you until you open it again.")
    };
    let file = a.giving.then(|| t!("You’re still sending a file. It goes on once you open Warble again."));
    let wait = match a.chats.values().map(|c| c.waiting).sum() {
        0 => None,
        1 => Some(t!("1 message is still waiting. It can’t go out while Warble is closed.")),
        n => Some(t!("{n} messages are still waiting. They can’t go out while Warble is closed.", n = n)),
    };
    let text = [Some(text), wait, file].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let keep = match a.os {
        Os::Windows => t!("Keep it in the tray"),
        Os::Mac => t!("Keep it in the menu bar"),
        Os::Linux => t!("Keep it running"),
    };
    let d = dialog(t!("Quit Warble?"), 400.0).sub(text);
    Foot::new().left(Some(btn("g", keep).click(|a, _| a.hide()))).ok(d, t!("Quit"), |a, _| {
        a.shut();
        a.leave();
        a.quit = true;
    })
}

/// A picture for a file in a list.
pub fn thumb(f: &crate::model::File) -> El<App> {
    span("kth").kid(match &f.picture {
        Some(p) => Kid::El(still(p, "scene")),
        None => Kid::El(ic(file_icon(&f.name), 16.0)),
    })
}
