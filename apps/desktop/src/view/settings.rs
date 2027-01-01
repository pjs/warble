// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The settings of the app and of a room.

use warble_keys::Help;
use warble_sync::plain::plain;
use warble_ui::{Ask, Cx, El, IntoKid, Key, On};

use super::art::{Look, app_icon, face, face_with, ic, ic_w, room_face};
use super::bots;
use super::chat::{asks, own_emoji};
use super::dialogs::{copy, enter, invites, portraits};
use super::parts::{btn, btn_i, caps, hidden, ib, ib_s, pick, pick_device, seg, slide, sw, with_key};
use super::people::{new_tag, open_person};
use super::tags::{Element, button, div, h1, h3, input, label, p as para, span};
use crate::app::{App, Field, Net, Open, Os, Prefs, Theme, VERSION, View, commit};
use crate::cmd::Cmd;
use crate::dialog::Dlg;
use crate::model::{Id, ME, Notify, Person, Role, Secret};
use crate::os::update::Stop;
use crate::{t, when};

const HOME: &str = "https://github.com/pjs/warble";
const PRIVACY: &str = "https://pjs.github.io/warble/privacy/";

type Tab = (&'static str, String, &'static str);

fn tabs() -> Vec<(String, Vec<Tab>)> {
    vec![
        (
            t!("You"),
            vec![
                ("profile", t!("Profile"), "user"),
                ("devices", t!("Devices"), "laptop"),
                ("bots", t!("Bots"), "bot"),
                ("recovery", t!("Recovery and backup"), "key-round"),
                ("blocked", t!("Blocked people"), "ban"),
            ],
        ),
        (
            t!("App"),
            vec![
                ("general", t!("General"), "sliders-horizontal"),
                ("look", t!("Appearance"), "palette"),
                ("voice", t!("Voice"), "mic"),
                ("share", t!("Screen sharing"), "monitor"),
                ("keys", t!("Shortcuts"), "keyboard"),
                ("notify", t!("Notifications"), "bell"),
                ("chats", t!("Chats and files"), "message-square"),
                ("connection", t!("Connection"), "network"),
                ("about", t!("About"), "info"),
            ],
        ),
    ]
}

fn room_tabs() -> Vec<Tab> {
    vec![
        ("general", t!("General"), "settings"),
        ("people", t!("Members"), "users"),
        ("invites", t!("Invites"), "link"),
        ("emoji", t!("Emoji"), "smile"),
        ("voice", t!("Voice"), "mic"),
        ("connection", t!("Connection"), "network"),
    ]
}

/// The pages, in place of the rooms. `go` opens one.
fn list(
    a: &App,
    groups: Vec<(String, Vec<Tab>)>,
    now: &str,
    rail: bool,
    go: fn(&mut App, &'static str),
) -> Vec<El<App>> {
    let back = |a: &mut App, _: &mut Cx| a.view = View::App;
    if rail {
        let back = with_key(a, ib_s("arrow-left", 18.0, t!("Back")), "Esc")
            .key("back")
            .css("width:36px;height:32px")
            .click(back);
        let rows = groups.into_iter().flat_map(|(h, l)| {
            let line = div("rsep").key(h);
            [line].into_iter().chain(l.into_iter().map(|(k, l, i)| {
                button("ri set-i")
                    .key(k)
                    .attr("id", format!("tab-{k}"))
                    .cls_if(k == now, "sel")
                    .label(l.clone())
                    .tip(l)
                    .attr_if(k == now, "aria-current", "page")
                    .kid(ic(i, 18.0))
                    .click(move |a, _| go(a, k))
            }))
        });
        return vec![
            div("col").css("padding:4px 0;align-items:center").kid(back),
            div("sb-list sc").attr("data-side", "").kids(rows),
        ];
    }
    vec![
        div("sb-top").kid(
            button("nr")
                .key("back")
                .kid(ic("arrow-left", 18.0))
                .kid(span("nm").kid(t!("Back")))
                .kid(span("kbd").kid("Esc"))
                .click(back),
        ),
        div("sb-list sc").kids(groups.into_iter().map(|(h, l)| {
            div("").key(h.clone()).kid(div("sb-h").css("margin-bottom:1px").kid(span("el").kid(h))).kids(
                l.into_iter().map(|(k, l, i)| {
                    button("nr")
                        .key(k)
                        .attr("id", format!("tab-{k}"))
                        .cls_if(k == now, "sel")
                        .attr_if(k == now, "aria-current", "page")
                        .kid(ic(i, 18.0))
                        .kid(span("nm").kid(l))
                        .click(move |a, _| go(a, k))
                }),
            )
        })),
    ]
}

pub fn nav(a: &App, rail: bool) -> Vec<El<App>> {
    list(a, tabs(), a.tab, rail, |a, k| a.settings(k))
}

pub fn room_nav(a: &App, rail: bool) -> Vec<El<App>> {
    let name = a.room(&a.room_set).map(|r| r.name.clone()).unwrap_or_default();
    list(a, vec![(name, room_tabs())], a.room_tab, rail, |a, k| {
        let room = a.room_set.clone();
        a.room_settings(k, &room);
    })
}

// ---- what every page is made of ----

fn page(title: String) -> Page {
    Page { inner: div("pg").kid(h1("").kid(title)), title: None }
}

struct Page {
    inner: El<App>,
    title: Option<String>,
}

impl Page {
    fn kid(mut self, k: impl IntoKid<App>) -> Self {
        self.inner = self.inner.kid(k);
        self
    }

    /// Starts the next group with a heading.
    fn head(mut self, title: String) -> Self {
        self.title = Some(title);
        self
    }

    fn group(mut self, rows: Vec<Option<El<App>>>) -> Self {
        let head = self.title.take().map(|t| h3("").kid(t));
        // Without rooms, for example, there is nothing to head.
        if rows.iter().all(Option::is_none) {
            return self;
        }
        self.inner = self.inner.kid(head).kid(div("grp").kids(rows));
        self
    }

    fn show(self) -> El<App> {
        div("set sc").kid(self.inner)
    }
}

/// One line: what it is about, more about it if needed, and the control.
fn line(title: impl IntoKid<App>, about: Option<String>, end: impl IntoKid<App>) -> Option<El<App>> {
    Some(div("li").kid(div("lt").kid(div("").kid(title)).kid(about.map(|d| div("ld").kid(d)))).kid(end))
}

fn switch(on: bool, title: String, about: Option<String>, set: fn(&mut Prefs, bool)) -> Option<El<App>> {
    line(title.clone(), about, sw(on, title, move |a, v| a.set(|p| set(p, v))))
}

/// A slider with its value next to it.
fn dial(
    value: u32,
    (min, max): (u32, u32),
    title: String,
    shown: String,
    wide: f32,
    set: fn(&mut App, u32),
) -> El<App> {
    div("row")
        .css("width:220px;gap:12px")
        .kid(slide(value as f32, (min as f32, max as f32), title, move |a, v| set(a, v as u32)))
        .kid(span("num t2").css(format!("flex:none;width:{wide}px;text-align:right;white-space:nowrap")).kid(shown))
}

/// Where the newest version is. A nightly is never called the latest one there.
pub const LATEST: &str = if crate::os::DEV {
    "https://github.com/pjs/warble/releases"
} else {
    "https://github.com/pjs/warble/releases/latest"
};

fn web(label: String, url: &'static str) -> El<App> {
    btn_i("", "external-link", label).click(move |a, c| a.browse(c, url))
}

fn notify_name(n: Notify, room: bool) -> String {
    match n {
        Notify::All => t!("Every message"),
        Notify::Mentions => t!("Mentions and replies"),
        Notify::Nothing if room => t!("Muted"),
        Notify::Nothing => t!("Nothing"),
    }
}

fn notify_pick(now: Notify, title: &str, room: bool, set: impl Fn(&mut App, Notify) + 'static) -> El<App> {
    const ALL: [Notify; 3] = [Notify::All, Notify::Mentions, Notify::Nothing];
    let l: Vec<String> = ALL.iter().map(|n| notify_name(*n, room)).collect();
    let l2 = l.clone();
    pick(&notify_name(now, room), &l, title, move |a, v| {
        if let Some(i) = l2.iter().position(|x| x == v) {
            set(a, ALL[i]);
        }
    })
}

/// A preference that is one of a few words. The words are kept in English and shown in your language.
fn words(now: &str, title: String, l: &[(&'static str, String)], set: fn(&mut Prefs, &str)) -> El<App> {
    let shown: Vec<String> = l.iter().map(|(_, s)| s.clone()).collect();
    let current = l.iter().find(|(k, _)| *k == now).map_or_else(|| now.to_owned(), |(_, s)| s.clone());
    let l = l.to_vec();
    pick(&current, &shown, &title, move |a, v| {
        if let Some((k, _)) = l.iter().find(|(_, s)| s == v) {
            a.set(|p| set(p, k));
        }
    })
}

// ---- the pages ----

pub fn settings(a: &App) -> El<App> {
    match a.tab {
        "profile" => profile(a),
        "devices" => devices(a),
        "bots" => my_bots(a),
        "recovery" => recovery(a),
        "blocked" => blocked(a),
        "general" => general(a),
        "look" => look(a),
        "voice" => voice(a),
        "share" => sharing(a),
        "keys" => keys(a),
        "notify" => notifications(a),
        "chats" => chats(a),
        "connection" => connection(a),
        _ => about(a),
    }
}

/// A field that is saved when you press Enter, leave it, or pause.
fn typed_in(a: &App, field: Field, now: &str, hint: &str, label: String) -> El<App> {
    let text = a.being_typed(&field).unwrap_or(now).to_owned();
    enter(input("in", text, hint.to_owned()).label(label), |a, _| a.done_typing())
        .on(On::Input, move |a, c| a.type_in(field.clone(), &c.text))
        .on(On::Blur, |a, _| a.done_typing())
}

fn profile(a: &App) -> El<App> {
    let name = a.name(ME);
    let head = div("row").css("gap:22px;margin-bottom:22px;align-items:flex-start").kid(face(a, ME, 84.0)).kid(
        div("f1")
            .kid(label("lab").kid(t!("Name")))
            .kid(
                typed_in(a, Field::Me, &name, "", t!("Name"))
                    .attr("id", "name")
                    .css("margin-bottom:16px")
                    .field(|f| f.max = Some(32)),
            )
            .kid(span("lab").kid(t!("Picture")))
            .kid(portraits(&a.my_face, false, &name, |a, p| a.set_face(p))),
    );
    let rooms = a.rooms.iter().filter(|(_, r)| r.out.is_none()).map(|(id, r)| {
        let i = id.clone();
        Some(
            div("li")
                .key(id.clone())
                .css("min-height:48px")
                .kid(room_face(a, id, 24.0))
                .kid(div("lt").kid(div("el").kid(r.name.clone())))
                .kid(span("t3 el").css("max-width:50%").kid(if r.nick.is_empty() {
                    name.clone()
                } else {
                    r.nick.clone()
                }))
                .kid(
                    btn("s g", t!("Change"))
                        .label(t!("Change your name in {name}", name = r.name))
                        .click(move |a, c| a.ask_nick(c, &i)),
                ),
        )
    });
    page(t!("Profile"))
        .kid(head)
        .head(t!("Your link"))
        .group(vec![line(
            t!("Let people message you"),
            Some(t!("For people outside your rooms. They send a request, and you decide.")),
            btn_i("", "qr-code", t!("Show link")).click(|a, c| a.ask(c, Dlg::MyLink { ask: false })),
        )])
        .head(t!("Your name in each room"))
        .group(rooms.collect())
        .show()
}

fn devices(a: &App) -> El<App> {
    let rows = a.devices.iter().map(|d| {
        let (i1, i2) = (d.id.clone(), d.id.clone());
        // A device that was only just linked hasn't said what it runs on.
        let mut about = if d.system.is_empty() { d.seen.clone() } else { format!("{}, {}", d.system, d.seen) };
        if d.old {
            about += &format!(". {}", t!("Is it still yours?"));
        }
        Some(
            div("li")
                .key(d.id.clone())
                .kid(span("t2").kid(ic_w(d.icon, 22.0, 1.5)))
                .kid(div("lt").kid(div("").kid(d.name.clone())).kid(div("ld").kid(about)))
                .kid(d.old.then(|| btn("s g", t!("Keep")).click(move |a, _| a.keep_device(&i1))))
                .kid((!d.here).then(|| {
                    let remove = t!("Remove {name}", name = d.name);
                    btn("s g dt", t!("Remove"))
                        .label(remove)
                        .click(move |a, c| a.ask(c, Dlg::RemoveDevice { id: i2.clone() }))
                })),
        )
    });
    page(t!("Devices"))
        .group(rows.collect())
        .kid(
            div("")
                .css("margin-top:12px")
                .kid(btn_i("", "plus", t!("Link a device")).click(|a, c| a.ask(c, Dlg::link()))),
        )
        .head(t!("This device"))
        .group(vec![line(
            t!("Network address"),
            Some(t!("Change it, and people you no longer share a room with can’t find this device.")),
            btn("", t!("Change")).click(|a, c| a.ask(c, Dlg::Address)),
        )])
        .show()
}

/// Your own bots, wherever they run. This is the only place to manage them.
fn my_bots(a: &App) -> El<App> {
    let pc = a.os.pc();
    let rows = a.bots.iter().map(|b| {
        let n = a.name(&b.id);
        let keeps = a.person(&b.id).bot.as_ref().is_some_and(|x| x.keeps);
        let about = if let Some(why) = b.broken.as_ref().filter(|_| b.fresh) {
            t!("Can’t start: {why}", why = why)
        } else if b.fresh {
            t!("New. Turn it on to pick its rooms.")
        } else if let Some(why) = &b.broken {
            t!("Stopped. {why}", why = why)
        } else {
            let host = if b.host.is_empty() { t!("This {pc}", pc = pc) } else { b.host.clone() };
            let place = match b.rooms.as_slice() {
                [] => t!("not in any rooms"),
                [r] => t!("in {name}", name = a.room(r).map(|r| r.name.clone()).unwrap_or_default()),
                l => t!("in {n} rooms", n = l.len()),
            };
            let more = if b.away {
                format!(". {}", t!("Can’t be reached right now."))
            } else if b.on && keeps {
                format!(". {}", t!("Keeps them going while you’re away."))
            } else {
                String::new()
            };
            format!("{host}, {place}{more}")
        };
        let (i1, i2) = (b.id.clone(), b.id.clone());
        let look = Look { size: 30.0, presence: true, behind: Some("var(--bg)"), ..Look::default() };
        Some(
            div("li")
                .key(b.id.clone())
                .kid(face_with(a, &b.id, look))
                .kid(div("lt").kid(div("el").kid(n.clone())).kid(div("ld").kid(about)))
                .kid(ib("ellipsis", t!("More about {name}", name = n)).attr("aria-haspopup", "menu").click(
                    move |a, c| {
                        let items = bots::manage(a, &i1);
                        a.items(c, items, Open { right: true, ..Open::default() });
                    },
                ))
                .kid(sw(b.on, n, move |a, on| a.flip_bot(&i2, on))),
        )
    });
    let p = page(t!("Bots"));
    let p = if a.bots.is_empty() {
        p.kid(para("t2").kid(t!(
            "A bot is a program that joins your rooms as a member. It can answer commands, play music, or keep a room going while everyone is away."
        )))
    } else {
        p.group(rows.collect())
    };
    let holder = a.bots.iter().find(|b| Some(&b.id) == a.holder.as_ref()).map(|b| a.name(&b.id));
    let mut all = vec![t!("Off")];
    let able: Vec<(Id, String)> =
        a.bots.iter().filter(|b| b.on && !b.fresh).map(|b| (b.id.clone(), a.name(&b.id))).collect();
    all.extend(able.iter().map(|(_, n)| n.clone()));
    let title = t!("Hold your direct messages");
    p.kid(
        div("")
            .css("margin-top:12px")
            .kid(btn_i("", "plus", t!("New bot")).click(|a, c| a.ask(c, Dlg::NewBot(Default::default())))),
    )
    .head(t!("While you’re offline"))
    .group(vec![line(
        title.clone(),
        Some(match &holder {
            Some(n) => t!("{name} keeps them locked. Only you can read them.", name = n),
            None => t!("Friends’ messages wait on their side until you’re both online."),
        }),
        pick(&holder.unwrap_or_else(|| t!("Off")), &all, &title, move |a, v| {
            a.holder = able.iter().find(|(_, n)| n == v).map(|(i, _)| i.clone());
            a.send(Cmd::HoldMessages(a.holder.clone()));
        }),
    )])
    .head(t!("On this {pc}", pc = pc))
    .group(vec![
        Some(
            div("li")
                .kid(
                    div("lt")
                        .kid(div("").kid(t!("Bots folder")))
                        .kid(div("ld").kid(span("mono").kid(a.bots_folder.clone()))),
                )
                .kid(btn("", t!("Open")).click(|a, _| {
                    a.send(Cmd::OpenBotsFolder(None));
                })),
        ),
        line(
            t!("Turn this {pc} into a bot", pc = pc),
            Some(t!("For a spare {pc} that stays on. It signs you out here.", pc = pc)),
            btn("", t!("Set up")).click(|a, c| a.ask(c, Dlg::RunAs)),
        ),
    ])
    .show()
}

fn recovery(a: &App) -> El<App> {
    let code = if a.code_saved {
        span("chip o").kid(ic("check", 14.0)).kid(t!("Saved"))
    } else if !a.code_here {
        span("chip w").kid(t!("Not saved"))
    } else {
        btn("p", t!("Save it now")).click(|a, c| a.ask(c, Dlg::recovery(None)))
    };
    page(t!("Recovery and backup"))
        .group(vec![line(
            t!("Recovery code"),
            Some(if a.code_saved {
                t!("Only you have it. Warble can’t show it again.")
            } else if !a.code_here && a.devices.len() > 1 {
                t!("You haven’t written it down yet. Only the device you started with can show it, so do it there.")
            } else if !a.code_here {
                t!("Nobody wrote it down before the device that knew it was gone. Export a backup, because without the code nothing else brings you back.")
            } else {
                t!("24 words that get you back in if you lose this {pc}. You haven’t saved yours yet.", pc = a.os.pc())
            }),
            code,
        )])
        .head(t!("Backup"))
        .group(vec![
            line(
                t!("Export a backup"),
                Some(t!("An encrypted file of your identity and rooms. You can include message history.")),
                btn("", t!("Export")).click(|a, c| {
                    let lost = !a.code_saved && !a.code_here;
                    a.ask(c, Dlg::Export { history: true, pass: lost.then(Secret::default), see: false });
                }),
            ),
            line(
                t!("Import a backup"),
                Some(t!("Brings back rooms and history from a backup file.")),
                btn("", t!("Choose file")).click(|a, _| a.pick_backup()),
            ),
        ])
        .head(t!("If a device is stolen"))
        .group(vec![line(
            t!("Reset your identity"),
            Some(t!("Signs out your other devices and gives you a new recovery code. You’ll need the current one.")),
            btn("dt", t!("Reset")).click(|a, c| a.ask(c, Dlg::Reset { words: vec![String::new(); 24].into() })),
        )])
        .kid(a.key_in_file.then(|| h3("").kid(t!("The key to your messages"))))
        .kid(a.key_in_file.then(|| {
            para("hint").kid(t!(
                "This {pc} has no password store that Warble can use, so the key is in a file beside your messages. Whoever can read your files can read them, too.",
                pc = a.os.pc()
            ))
        }))
        .show()
}

fn blocked(a: &App) -> El<App> {
    // The bots of someone who is blocked go with them.
    let along = |p: &Person| p.bot.as_ref().is_some_and(|b| a.person(&b.owner).blocked);
    let mut l: Vec<&Id> =
        a.people.iter().filter(|(_, p)| p.blocked && !p.renewed && !along(p)).map(|(u, _)| u).collect();
    l.sort_by_cached_key(|u| warble_core::by_name(&a.name(u)));
    let p = page(t!("Blocked people"));
    if l.is_empty() {
        let text = t!("You haven’t blocked anyone. To block someone, click their name.");
        return p.kid(para("t2").kid(text)).show();
    }
    p.group(
        l.into_iter()
            .map(|u| {
                let who = u.clone();
                Some(
                    div("li")
                        .key(u.clone())
                        .kid(face(a, u, 28.0))
                        .kid(
                            div("lt")
                                .kid(div("").kid(a.name(u)))
                                .kid(a.is_bot(u).then(|| div("ld").kid(bots::owner(a, u)))),
                        )
                        .kid(btn("", t!("Unblock")).click(move |a, _| a.unblock(&who, false))),
                )
            })
            .collect(),
    )
    .show()
}

/// What to know before an update that can't open what is here.
pub fn starts_fresh() -> String {
    t!("It can’t open the rooms and messages you have here, so you’d start fresh. The old data stays on this computer.")
}

/// Why the newest version isn't for this computer.
fn needs(above: &warble_update::Above) -> String {
    let version = above.version.clone();
    if cfg!(target_os = "macos") {
        // Every version of macOS has a name of its own number, and the rest says little.
        let system = format!("macOS {}", above.needs.trim_end_matches(".0"));
        t!("Warble {version} needs {system} or later.", version = version, system = system)
    } else if cfg!(windows) {
        t!("Warble {version} needs a newer Windows. Install what Windows Update offers.", version = version)
    } else {
        t!("Warble {version} needs a newer Linux than this one.", version = version)
    }
}

/// What to say after an update that couldn't be put in place.
fn held() -> String {
    if cfg!(target_os = "linux") {
        return t!("The last try didn’t work. This version stays until one comes that runs on this computer.");
    }
    t!("The last try didn’t work. Another program may be using Warble’s files.")
}

/// Why there is no new version here, or what to say if that isn't known.
pub fn no_update(why: Stop, else_: String) -> String {
    match why {
        Stop::Full => t!("There isn’t enough free space to install the update"),
        Stop::Shut => t!("Warble isn’t allowed to replace itself in its folder"),
        Stop::Unfit => t!("It doesn’t start on this computer, so this version stays"),
        Stop::Held => held().trim_end_matches('.').to_owned(),
        Stop::Other => else_,
    }
}

fn general(a: &App) -> El<App> {
    let p = &a.prefs;
    let languages = crate::text::languages();
    let shown: Vec<String> = languages.iter().map(|(_, n)| n.clone()).collect();
    let now = languages.iter().find(|(k, _)| *k == p.language).map_or_else(|| "English".into(), |(_, n)| n.clone());
    let stale = a.update.stale.then(|| {
        line(
            t!("You may be missing updates"),
            Some(match &a.update.seen {
                Some((who, v)) => {
                    t!(
                        "{name} already has Warble {version}, but the website hasn’t offered it to you.",
                        name = who,
                        version = v
                    )
                }
                None => t!("Warble hasn’t been able to check for updates for a while."),
            }),
            web(t!("Download it"), LATEST),
        )
    });
    let here = t!("Warble {version} beta", version = VERSION);
    let available = || t!("Warble {version} is available", version = a.update.newer.clone().unwrap_or_default());
    let (title, about, end) = match &a.update.ready {
        _ if a.update.own => (here, t!("This copy doesn’t update by itself."), span("")),
        None if a.update.newer.is_some() && a.update.coming => {
            (available(), t!("It’s being downloaded."), span("spin"))
        }
        None if let (Some(_), Some(why)) = (&a.update.newer, a.update.stop) => {
            let broke = if p.updates {
                t!("It couldn’t be downloaded. Warble tries again later")
            } else {
                t!("The download didn’t work")
            };
            let again = btn("", t!("Try again")).disabled(a.update.checking).click(|a, _| a.check_updates());
            // If it doesn't work from here, the website still has it.
            let end = if matches!(why, Stop::Shut | Stop::Other) {
                span("row").css("gap:8px").kid(again).kid(web(t!("Download it"), LATEST))
            } else {
                again
            };
            (available(), format!("{}.", no_update(why, broke)), end)
        }
        None if a.update.newer.is_some() => (
            available(),
            // On Linux it is a package. Elsewhere this copy lies somewhere by itself, and the installer has its own place.
            if a.update.keeps == Some(false) {
                starts_fresh()
            } else if cfg!(target_os = "linux") {
                t!("Install it over this one. Everything stays as it is.")
            } else {
                t!("Everything stays as it is, and you can delete this copy once the new one is installed.")
            },
            web(t!("Download it"), LATEST),
        ),
        Some(v) => (
            t!("Warble {version} is ready", version = v),
            if a.update.keeps == Some(false) {
                starts_fresh()
            } else if a.update.again {
                held()
            } else {
                t!("Installs when you restart Warble.")
            },
            {
                let now = btn("p", t!("Restart to update")).click(|a, _| {
                    a.send(Cmd::Restart);
                });
                // If it doesn't work from here, the website still has it.
                if a.update.again {
                    span("row").css("gap:8px").kid(web(t!("Download it"), LATEST)).kid(now)
                } else {
                    now
                }
            },
        ),
        None => (
            here,
            if a.update.checking {
                t!("Looking for a newer version.")
            } else if a.update.failed && a.update.clock {
                t!("Warble couldn’t check for updates. Look at the date and time of this computer.")
            } else if a.update.failed {
                format!("{}.", t!("Warble couldn’t check for updates"))
            } else if a.update.unsure {
                t!("Warble hasn’t checked for updates yet.")
            } else if let Some(above) = &a.update.above {
                needs(above)
            } else if a.update.old {
                t!("Warble hasn’t checked for updates in the last days.")
            } else if a.update.stale {
                t!("Last checked today.")
            } else {
                format!("{}.", t!("You have the latest version"))
            },
            btn("", t!("Check now")).disabled(a.update.checking).click(|a, _| a.check_updates()),
        ),
    };
    page(t!("General"))
        .group(vec![
            switch(p.login, t!("Start Warble when you sign in"), None, |p, v| p.login = v),
            switch(
                p.background,
                t!("Keep running when the window is closed"),
                Some(t!("So messages, files and calls can still reach you.")),
                |p, v| p.background = v,
            ),
            line(
                t!("Language"),
                None,
                pick(&now, &shown, &t!("Language"), move |a, v| {
                    if let Some((k, _)) = languages.iter().find(|(_, n)| n == v) {
                        a.set(|p| p.language.clone_from(k));
                    }
                }),
            ),
        ])
        .head(t!("Updates"))
        .group(vec![
            stale.flatten(),
            line(title, Some(about), end),
            (!a.update.own)
                .then(|| {
                    switch(
                        p.updates,
                        t!("Update automatically"),
                        Some(if p.updates {
                            t!("Checking for updates shows your IP address to GitHub.")
                        } else {
                            t!("You may miss security fixes.")
                        }),
                        |p, v| p.updates = v,
                    )
                })
                .flatten(),
        ])
        .show()
}

fn look(a: &App) -> El<App> {
    let p = &a.prefs;
    let system = match a.os {
        Os::Windows => "Windows".to_owned(),
        Os::Mac => "macOS".to_owned(),
        Os::Linux => t!("your desktop"),
    };
    page(t!("Appearance"))
        .group(vec![
            line(
                t!("Theme"),
                None,
                seg(
                    &p.theme,
                    vec![
                        (Theme::System, t!("System"), Some("laptop")),
                        (Theme::Light, t!("Light"), Some("sun")),
                        (Theme::Dark, t!("Dark"), Some("moon")),
                    ],
                    t!("Theme"),
                    |a, v| a.set(|p| p.theme = v),
                ),
            ),
            line(
                t!("Text size"),
                None,
                seg(
                    &p.large,
                    vec![(false, t!("Default"), None), (true, t!("Large"), None)],
                    t!("Text size"),
                    |a, v| a.set(|p| p.large = v),
                ),
            ),
        ])
        .head(t!("Accessibility"))
        .group(vec![
            switch(p.contrast, t!("High contrast"), Some(t!("Makes text and lines easier to see.")), |p, v| {
                p.contrast = v
            }),
            switch(
                a.calm(),
                t!("Reduce motion"),
                Some(t!("Follows {system} until you change it.", system = system)),
                |p, v| (p.calm, p.calm_set) = (v, true),
            ),
            switch(
                p.say_speaking,
                t!("Show “speaking” beside names"),
                Some(t!("As well as the green ring.")),
                |p, v| p.say_speaking = v,
            ),
        ])
        .show()
}

fn voice(a: &App) -> El<App> {
    let p = &a.prefs;
    let test = a.mic_test.is_some();
    let live = test || a.voice.is_some() || a.call.is_some();
    let level = if live { a.mic_test.unwrap_or(a.mic_level).clamp(0.0, 1.0) * 100.0 } else { 0.0 };
    let meter =
        |on: bool, css: &str| {
            div("meter").css(css).kid(on.then(|| {
                Element::new("i", "").css(format!("width:{level}%;animation:none;transition:width 60ms linear"))
            }))
        };
    // It keeps its width, so that a second click in the same place stops it again.
    let hear = btn("", if test { t!("Stop") } else { t!("Hear yourself") }).css("min-width:112px");
    let mic_test = div("li")
        .kid(
            div("lt")
                .kid(div("").kid(t!("Mic test")))
                .kid(meter(live, "margin-top:9px"))
                .kid(a.mic_silent().map(|s| div("ld").css("margin-top:8px").kid(s))),
        )
        .kid(hear.click(|a, _| a.toggle_mic_test()));
    let modes = seg(
        &p.push,
        vec![(false, t!("Voice activation"), None), (true, t!("Push to talk"), None)],
        t!("How you talk"),
        |a, push| a.set_push(push),
    );
    let mut talking = vec![line(t!("How you talk"), None, modes)];
    if p.push {
        talking.push(line(
            t!("Hold to talk"),
            if a.talk_commands {
                Some(t!("Set in your desktop’s keyboard settings."))
            } else {
                a.by_desk("Push to talk")
            },
            if a.talk_commands {
                btn("", t!("Show commands")).click(|a, c| a.ask(c, Dlg::TalkCommands))
            } else {
                capture(a, "Push to talk")
            },
        ));
        talking.push(line(
            t!("Keep sending after you let go"),
            None,
            dial(p.release, (0, 1000), t!("Release delay"), t!("{n} ms", n = p.release), 56.0, |a, v| {
                a.set(|p| p.release = (v + 25) / 50 * 50);
            }),
        ));
    } else {
        talking.push(switch(p.gate_auto, t!("Set sensitivity automatically"), None, |p, v| p.gate_auto = v));
        if !p.gate_auto {
            talking.push(Some(
                div("li").kid(
                    div("lt")
                        .kid(div("").kid(t!("Sensitivity")))
                        .kid(
                            div("")
                                .css("position:relative;margin-top:6px")
                                .kid(slide(p.gate as f32, (0.0, 100.0), t!("Sensitivity"), |a, v| {
                                    a.set(|p| p.gate = v as u32);
                                }))
                                .kid(div("meter").css("height:4px;margin-top:2px").kid(
                                    Element::new("i", "").css(format!(
                                        "background:var(--ok);width:{level}%;animation:none;transition:width 60ms linear"
                                    )),
                                )),
                        )
                        .kid(
                            div("ld")
                                .css("margin-top:6px")
                                .kid(if live {
                                    t!("Friends hear you when the green passes the handle.")
                                } else {
                                    t!("Press Hear yourself to see how loud you are. Friends hear you when the green passes the handle.")
                                }),
                        ),
                ),
            ));
        }
    }
    page(t!("Voice"))
        .group(vec![
            line(t!("Microphone"), None, pick_device(a, true)),
            line(t!("Speakers"), None, pick_device(a, false)),
            Some(mic_test),
        ])
        .head(t!("Talking"))
        .group(talking)
        .head(t!("Mic clean-up"))
        .group(vec![
            switch(p.noise, t!("Remove background noise"), None, |p, v| p.noise = v),
            switch(p.echo, t!("Cancel echo"), None, |p, v| p.echo = v),
            switch(p.gain, t!("Even out your volume"), None, |p, v| p.gain = v),
        ])
        .head(t!("In voice"))
        .group(vec![
            switch(p.duck, t!("Turn other apps down while people talk"), None, |p, v| p.duck = v),
            p.duck
                .then(|| {
                    line(
                        t!("By how much"),
                        None,
                        dial(p.duck_by, (0, 100), t!("By how much"), format!("{}%", p.duck_by), 40.0, |a, v| {
                            a.set(|p| p.duck_by = v);
                        }),
                    )
                })
                .flatten(),
            switch(p.show_talkers, t!("Show who’s talking on full-screen streams"), None, |p, v| p.show_talkers = v),
            switch(p.sounds, t!("Play sounds"), Some(t!("When people join or leave, and when you mute.")), |p, v| {
                p.sounds = v;
            }),
        ])
        .head(t!("Side rooms"))
        .group(vec![
            line(
                t!("Talk to the whole room"),
                Some(t!("Hold to talk to everyone without leaving your side room.")),
                capture(a, "Talk to the room"),
            ),
            switch(
                p.under,
                t!("Keep hearing the main room"),
                Some(t!("Plays quietly under your side room.")),
                |p, v| p.under = v,
            ),
        ])
        .show()
}

/// What a shortcut is called in your language.
pub fn key_name(k: &str) -> String {
    match k {
        "Push to talk" => t!("Push to talk"),
        "Talk to the room" => t!("Talk to the room"),
        "Mute" => t!("Mute"),
        "Deafen" => t!("Deafen"),
        "Share screen" => t!("Share screen"),
        _ => t!("Leave voice"),
    }
}

/// Click, then press a key or a mouse button.
fn capture(a: &App, which: &'static str) -> El<App> {
    let on = a.capture == Some(which);
    let v = a.key(which).to_owned();
    let said = match (on, v.is_empty()) {
        (true, _) => t!("Press a key"),
        (_, true) => t!("not set"),
        _ => v.clone(),
    };
    let inner = if on {
        span("t2").kid(t!("Press a key"))
    } else if v.is_empty() {
        span("t3").kid(t!("Not set"))
    } else {
        caps(a, &v)
    };
    button("pick")
        .attr("id", format!("key {which}"))
        .label(format!("{}, {said}", key_name(which)))
        .css("min-width:128px;justify-content:center;padding:0 10px")
        .css_if(on, "box-shadow:inset 0 0 0 1.5px var(--t2),0 0 0 3px var(--fill)")
        .kid(inner)
        .click(move |a, _| {
            if a.capture.is_none() {
                a.start_capture(Some(which));
            }
        })
        .on(On::Blur, move |a, _| {
            if a.capture == Some(which) {
                a.start_capture(None);
            }
        })
        .on(On::Key, move |a, c| {
            if a.capture != Some(which) {
                return;
            }
            c.take();
            match c.key() {
                Some(Key::Escape) => a.start_capture(None),
                Some(Key::Backspace) => a.captured(""),
                _ => {
                    if let Some(k) = c.press.as_ref().and_then(crate::keys::write) {
                        a.captured(&k);
                    }
                }
            }
        })
}

fn sharing(a: &App) -> El<App> {
    let p = &a.prefs;
    let names = Dlg::qualities();
    let keys = ["Auto", "Smooth", "Sharp", "Source"];
    let choices = keys.iter().zip(&names).map(|(k, (l, _))| ((*k).to_owned(), l.clone(), None)).collect();
    page(t!("Screen sharing"))
        .head(t!("When you share"))
        .group(vec![
            line(
                t!("Quality"),
                Some(t!("Auto adjusts to each friend’s connection.")),
                seg(&p.stream_quality, choices, t!("Quality"), |a, v| a.set(|p| p.stream_quality = v)),
            ),
            switch(
                p.stream_sound,
                t!("Share sound"),
                Some(t!("Only from what you share, not the rest of your {pc}.", pc = a.os.pc())),
                |p, v| p.stream_sound = v,
            ),
            switch(
                p.stream_cursor,
                t!("Show your cursor"),
                a.pointer_waits.then(|| t!("This counts from your next stream.")),
                |p, v| p.stream_cursor = v,
            ),
            switch(
                p.hardware,
                t!("Use your graphics card"),
                Some(if a.card_fails {
                    t!("Your graphics card can’t do this, so your processor does it.")
                } else {
                    t!("Keeps games running smoothly while you share.")
                }),
                |p, v| p.hardware = v,
            ),
        ])
        .head(t!("Pop-outs"))
        .group(vec![switch(p.remember_windows, t!("Remember their position"), None, |p, v| p.remember_windows = v)])
        .kid(para("hint").css("margin-top:12px").kid(if a.os == Os::Mac {
            // Games for a Mac rarely have a borderless mode.
            t!("If a full-screen game covers your pop-outs, run the game in a window.")
        } else {
            t!("If a full-screen game covers your pop-outs, switch the game to borderless mode.")
        }))
        .show()
}

fn notifications(a: &App) -> El<App> {
    let p = &a.prefs;
    let title = t!("Send notifications for");
    let rooms = a.rooms.iter().filter(|(_, r)| r.out.is_none()).map(|(id, r)| {
        let i = id.clone();
        Some(
            div("li")
                .key(id.clone())
                .kid(room_face(a, id, 26.0))
                .kid(div("lt").kid(div("el").kid(r.name.clone())))
                .kid(notify_pick(r.notify, &r.name, true, move |a, n| a.set_notify(&i, n))),
        )
    });
    let blocked = a.notes_blocked.then(|| {
        if a.os == Os::Linux {
            return line(
                t!("Your desktop doesn’t show notifications"),
                Some(t!("Nothing that shows them is running.")),
                None::<El<App>>,
            );
        }
        line(
            t!("macOS doesn’t show Warble’s notifications"),
            Some(t!("Turn on Warble under Notifications to see them.")),
            btn("", t!("Open System Settings")).click(|a, _| {
                a.send(Cmd::OpenSystemSettings("notes"));
            }),
        )
    });
    page(t!("Notifications"))
        .group(vec![
            blocked.flatten(),
            line(
                title.clone(),
                (!a.rooms.is_empty()).then(|| t!("You can choose differently for each room below.")),
                notify_pick(p.notify, &title, false, |a, n| a.set(|p| p.notify = n)),
            ),
            switch(p.quiet_in_games, t!("Stay quiet in full-screen games"), Some(t!("Calls still ring.")), |p, v| {
                p.quiet_in_games = v;
            }),
            switch(
                p.show_text,
                t!("Show message text"),
                Some(t!("When this is off, you only see who wrote and where.")),
                |p, v| p.show_text = v,
            ),
            switch(p.notify_sound, t!("Play a sound"), None, |p, v| p.notify_sound = v),
        ])
        .head(t!("Rooms"))
        .group(rooms.collect())
        .show()
}

fn chats(a: &App) -> El<App> {
    let p = &a.prefs;
    let auto =
        [("Never", t!("Never")), ("10 MB", "10 MB".into()), ("25 MB", "25 MB".into()), ("100 MB", "100 MB".into())];
    let daily = [
        ("250 MB a day", t!("250 MB a day")),
        ("1 GB a day", t!("1 GB a day")),
        ("5 GB a day", t!("5 GB a day")),
        ("No limit", t!("No limit")),
    ];
    let (l1, l2) = (t!("Download automatically up to"), t!("Limit per person"));
    let pg = page(t!("Chats and files"))
        .head(t!("Messages"))
        .group(vec![
            switch(
                p.enter_sends,
                t!("Send with Enter"),
                Some(if p.enter_sends {
                    t!("{keys} starts a new line.", keys = a.keys("Shift+Enter"))
                } else {
                    t!("Enter starts a new line. Use the send button or {keys} to send.", keys = a.keys("Ctrl+Enter"))
                }),
                |p, v| p.enter_sends = v,
            ),
            switch(
                p.spelling,
                t!("Check spelling"),
                Some(t!("This happens on your device. What you type goes nowhere.")),
                |p, v| p.spelling = v,
            ),
            switch(
                p.previews,
                t!("Link previews"),
                Some(t!("The site sees your IP address, but not your friends’.")),
                |p, v| p.previews = v,
            ),
            switch(
                p.embeds,
                t!("Play videos in the chat"),
                Some(t!("The site sees your IP address when you press play.")),
                |p, v| p.embeds = v,
            ),
        ])
        .head(t!("Files"))
        .group(vec![
            line(
                l1.clone(),
                Some(t!("Bigger files wait until you click them.")),
                words(&p.auto_download, l1, &auto, |p, v| v.clone_into(&mut p.auto_download)),
            ),
            line(
                l2.clone(),
                Some(t!("After that, their files wait until you click them.")),
                words(&p.daily, l2, &daily, |p, v| v.clone_into(&mut p.daily)),
            ),
        ]);
    space(a, pg).show()
}

/// What fills the disk, three ways. Clearing only takes files off this device.
fn space(a: &App, pg: Page) -> Page {
    let p = &a.prefs;
    let u = &a.usage;
    let title = t!("Space Warble can use");
    let sizes =
        [("No limit", t!("No limit")), ("50 GB", "50 GB".into()), ("20 GB", "20 GB".into()), ("10 GB", "10 GB".into())];
    let limit = p.disk.split(' ').next().and_then(|n| n.parse::<f64>().ok()).map(|n| n * 1e9);
    let used = when::size(u.total);
    let bar = match limit {
        None => div("ld").kid(t!("{size} free on this {pc}", size = when::size(u.free), pc = a.os.pc())),
        Some(l) => {
            let part = (u.total as f64 / l * 100.0).clamp(1.0, 100.0);
            div("")
                .css("height:6px;border-radius:3px;background:var(--fill2);margin-top:8px;overflow:hidden")
                .kid(div("").css(format!("width:{part}%;height:100%;background:var(--prim)")))
        }
    };
    let by = a.usage_by;
    let list = &u.parts[by.min(2)];
    let most = list.first().map_or(1, |x| x.1.all).max(1);
    let mut rows = vec![
        line(
            title.clone(),
            Some(t!(
                "When it’s full, old files are cleared, starting with whoever sent the most. Files you sent stay."
            )),
            words(&p.disk, title, &sizes, |p, v| v.clone_into(&mut p.disk)),
        ),
        Some(
            div("li")
                .kid(
                    div("lt")
                        .kid(div("").kid(match limit {
                            None => t!("Using {size}", size = used),
                            Some(_) => t!("Using {size} of {limit}", size = used, limit = p.disk),
                        }))
                        .kid(bar),
                )
                .kid(seg(
                    &by,
                    vec![(0, t!("Rooms"), None), (1, t!("People"), None), (2, t!("Types"), None)],
                    t!("Show space by"),
                    |a, v| a.usage_by = v,
                )),
        ),
    ];
    rows.extend(list.iter().map(|(what, used)| {
        let icon = |n: &'static str| span("t2").css("width:24px;display:grid;place-items:center").kid(ic(n, 18.0));
        let (show, name) = match (by, &**what) {
            (0, "direct") => (icon("message-square"), t!("Direct messages")),
            (0, r) => (room_face(a, r, 24.0), a.room(r).map(|r| r.name.clone()).unwrap_or_default()),
            (1, u) => (face(a, u, 24.0), if u == ME { t!("You") } else { a.name(u) }),
            (_, "video") => (icon("play"), t!("Videos")),
            (_, "picture") => (icon("image"), t!("Pictures")),
            (_, "audio") => (icon("audio-lines"), t!("Audio")),
            _ => (icon("file"), t!("Other files")),
        };
        let mine = by == 1 && &**what == ME;
        let (w, size) = (what.clone(), used.all);
        Some(
            div("li use")
                .key(format!("{by} {what}"))
                .css("min-height:48px;padding:8px 0")
                .kid(show)
                .kid(div("lt el").kid(name))
                .kid(span("ub").kid(Element::new("i", "").css(format!("width:{}%", size as f64 / most as f64 * 100.0))))
                .kid(span("num t2 ug").kid(if size == 0 { "0 MB".into() } else { when::size(size) }))
                .kid(
                    btn("s g", t!("Clear"))
                        .disabled(used.others == 0)
                        .css_if(mine, "visibility:hidden")
                        .click(move |a, _| a.clear_space(by, &w)),
                ),
        )
    }));
    pg.head(t!("Storage")).group(rows)
}

/// Only the keys you need in the middle of a game work everywhere. The rest would take shortcuts away from other apps.
fn keys(a: &App) -> El<App> {
    let one = |k: &'static str| {
        let again = (a.desk_gave(k) == Some("")).then(|| {
            btn("s g", t!("Ask again")).click(|a, _| {
                a.send(Cmd::AskKeys);
            })
        });
        line(key_name(k), a.by_desk(k), again)?.kid(capture(a, k)).into()
    };
    let mut any: Vec<_> = ["Push to talk", "Talk to the room", "Mute", "Deafen"].map(one).into_iter().collect();
    if a.os == Os::Windows {
        any.push(line(
            t!("In games that run as administrator"),
            Some(match a.helper {
                Help::Asking => t!("Windows is asking you about the helper now."),
                Help::There => t!("The helper watches only the shortcuts above."),
                Help::Old => t!("The helper still has your earlier shortcuts, so it’s off until you update it."),
                Help::No if a.admin => t!("Windows blocks shortcuts there. A small helper fixes that."),
                Help::No => t!(
                    "Windows blocks shortcuts there. Only an administrator’s account can have the helper that fixes that."
                ),
            }),
            match a.helper {
                Help::Asking => None,
                Help::There => Some(btn("", t!("Remove helper")).click(|a, _| {
                    a.send(Cmd::RemoveTalkHelper);
                })),
                Help::Old => Some(btn("", t!("Update helper")).click(|a, _| {
                    a.send(Cmd::InstallTalkHelper);
                })),
                Help::No => a
                    .admin
                    .then(|| btn("", t!("Set up")).click(|a, c| a.ask(c, Dlg::TalkHelper { game: None }))),
            },
        ));
    }
    let fixed = [
        (t!("Search"), "Ctrl+K"),
        (t!("Search the open chat"), "Ctrl+F"),
        (t!("Show or hide the sidebar"), "Ctrl+B"),
        (t!("Settings"), "Ctrl+,"),
        (t!("Next or previous room"), "Alt+↓ ↑"),
        (t!("Edit your last message"), "↑"),
        (t!("New line"), "Shift+Enter"),
    ];
    let mut here: Vec<_> = ["Share screen", "Leave voice"].map(one).into_iter().collect();
    here.extend(fixed.map(|(l, k)| line(l, None, caps(a, k)).map(|e| e.css("min-height:46px;padding:8px 0"))));
    if a.desk_keys.is_some() && !crate::os::may_ask(&a.prefs) {
        any.push(line(
            t!("In other apps"),
            Some(t!("Your desktop has to allow these shortcuts. It asks you the next time you’re in voice.")),
            btn("", t!("Set up")).click(|a, _| a.set(|p| p.ask_desk = true)),
        ));
    }
    if a.desk_keys.as_ref().is_some_and(|d| d.opens) {
        any.push(line(
            t!("Your desktop’s own list"),
            Some(t!("Your desktop gives out these shortcuts and can change them.")),
            btn("", t!("Open")).click(|a, _| {
                a.send(Cmd::OpenDeskKeys);
            }),
        ));
    }
    let mut hint = if a.desk_keys.is_some() {
        t!("Click a shortcut, then press a key or controller button. Your desktop takes no mouse buttons.")
    } else {
        t!("Click a shortcut, then press a key, mouse button or controller button.")
    };
    match a.os {
        Os::Mac => hint += &format!(" {}", t!("The first time, macOS asks you to allow it.")),
        // Where the desktop hasn't allowed them yet, the row above says so.
        Os::Linux if a.desk_keys.is_none() || crate::os::may_ask(&a.prefs) => {
            hint += &format!(" {}", t!("Your desktop may ask you to allow it."))
        }
        Os::Linux | Os::Windows => {}
    }
    page(t!("Shortcuts"))
        .head(t!("Work in any app, even in games"))
        .group(any)
        .kid(para("hint").css("margin-top:10px").kid(hint))
        .head(t!("Work only in Warble"))
        .group(here)
        .show()
}

fn connection(a: &App) -> El<App> {
    let p = &a.prefs;
    let mut us: Vec<&Id> = a
        .people
        .iter()
        .filter(|(u, x)| &***u != ME && x.on && !x.how.is_empty() && !a.is_bot(u) && a.knows(u))
        .map(|(u, _)| u)
        .collect();
    us.sort_by_key(|u| a.person(u).ms);
    let rows = us.into_iter().map(|u| {
        let x = a.person(u);
        let icon = if x.how == t!("Same network") {
            "house"
        } else if x.how == t!("Direct") {
            "arrow-up-down"
        } else if x.how == t!("Relay") {
            "server"
        } else if x.how == t!("Reconnecting") {
            "wifi-off"
        } else {
            "users"
        };
        let ms = (x.ms > 0).then(|| t!("{n} ms", n = x.ms));
        let tone = if x.ms > 80 { "var(--warnt)" } else { "var(--t3)" };
        Some(
            div("li")
                .key(u.clone())
                .css("min-height:48px;padding:8px 0")
                .kid(face(a, u, 26.0))
                .kid(div("lt").kid(div("").kid(a.name(u))))
                .kid(span("row t2").css("gap:8px;width:190px").kid(ic(icon, 16.0)).kid(x.how.clone()))
                .kid(span("num").css(format!("width:56px;text-align:right;color:{tone}")).kid(ms)),
        )
    });
    let rows: Vec<_> = rows.collect();
    let none = rows.is_empty().then(|| div("li t3").kid(t!("Nobody is online right now")));
    let limits = [
        ("No limit", t!("No limit")),
        ("20 Mbps", "20 Mbps".into()),
        ("10 Mbps", "10 Mbps".into()),
        ("5 Mbps", "5 Mbps".into()),
    ];
    let title = t!("Upload limit for this");
    page(t!("Connection"))
        .head(t!("How you’re connected"))
        .group(rows.into_iter().chain([none]).collect())
        .kid(
            para("hint")
                .css("margin-top:10px")
                .kid(t!("Relays only pass along encrypted data. They can’t hear or read anything.")),
        )
        .head(t!("Improve connections"))
        .group(vec![
            a.lan_blocked
                .then(|| {
                    line(
                        t!("macOS keeps Warble off your local network"),
                        Some(t!("Friends in the same home may connect less directly.")),
                        btn("", t!("Open System Settings")).click(|a, _| {
                            a.send(Cmd::OpenSystemSettings("network"));
                        }),
                    )
                })
                .flatten(),
            switch(
                p.forward,
                t!("Help friends connect through you"),
                Some(t!("For when two of them can’t reach each other directly, or one shares a stream with many.")),
                |p, v| p.forward = v,
            ),
            p.forward
                .then(|| {
                    line(title.clone(), None, words(&p.upload, title, &limits, |p, v| v.clone_into(&mut p.upload)))
                })
                .flatten(),
            switch(
                p.open_port,
                t!("Open a port on your router"),
                Some(t!("Makes direct connections more likely.")),
                |p, v| p.open_port = v,
            ),
        ])
        .show()
}

fn about(a: &App) -> El<App> {
    let from = if a.update.own {
        t!("Version {version} beta", version = VERSION) + &commit()
    } else {
        t!("Version {version} beta, from GitHub", version = VERSION) + &commit()
    };
    page(t!("About"))
        .kid(
            div("row abt")
                .kid(app_icon(72.0))
                .kid(
                    div("")
                        .kid(div("").css("font:600 22px/28px var(--sans);letter-spacing:-.02em").kid(crate::os::NAME))
                        .kid(div("t2").kid(from)),
                )
                .kid(span("f1"))
                .kid(copy(
                    format!("{} {VERSION} beta{}, GitHub, {}", crate::os::NAME, commit(), a.system),
                    t!("Copy details"),
                    "",
                )),
        )
        .group(vec![
            line(
                t!("Free and open source"),
                Some(t!("GPL-3.0-or-later. Made by the Warble contributors.")),
                web(t!("Source code"), HOME),
            ),
            line(t!("What’s new"), None, web(t!("Release notes"), "https://github.com/pjs/warble/releases")),
            line(
                t!("Privacy"),
                Some(t!("End-to-end encrypted, with no account, ads or tracking.")),
                web(t!("Privacy policy"), PRIVACY),
            ),
            line(
                t!("Security"),
                Some(t!("Built on published standards. It hasn’t had an independent audit.")),
                web(t!("How it’s reviewed"), "https://github.com/pjs/warble#privacy-and-security"),
            ),
            line(
                t!("Report a problem"),
                None,
                web(t!("Open a report"), "https://github.com/pjs/warble/issues/new/choose"),
            ),
        ])
        .show()
}

// ---- a room ----

pub fn room_settings(a: &App) -> El<App> {
    let id = a.room_set.clone();
    let Some(r) = a.room(&id) else { return div("set") };
    let ok = a.admin(&id);
    let locked = |css: &str| {
        (!ok).then(|| {
            div("bar")
                .css(css)
                .kid(ic("lock", 16.0))
                .kid(span("f1").kid(t!("Only the owner and admins can change these.")))
        })
    };
    let flip = |on: bool, title: String, about: String, set: fn(&mut crate::model::Room, bool)| {
        let i = id.clone();
        let s = sw(on, title.clone(), move |a, v| a.set_room(&i, |r| set(r, v))).disabled(!ok);
        line(title, Some(about), s)
    };
    let low = "margin-bottom:16px";
    match a.room_tab {
        "people" => page(t!("Members")).kid(members(a, &id)).show(),
        "invites" => {
            let i = id.clone();
            let limits: Vec<String> = [25, 50, 100, 250].iter().map(u32::to_string).chain([t!("None")]).collect();
            let now = if r.limit == 0 { t!("None") } else { r.limit.to_string() };
            let title = t!("Member limit");
            let i2 = id.clone();
            page(t!("Invites"))
                .kid(
                    div("")
                        .css(low)
                        .kid(btn_i("p", "user-plus", t!("New invite")).click(move |a, c| a.open_invite(c, &i))),
                )
                .group(invites(a, &id, 24.0).into_iter().map(Some).collect())
                .kid((!ok).then(|| div("").css("height:16px")))
                .kid(locked(low))
                .head(t!("Joining"))
                .group(vec![
                    flip(
                        r.approve,
                        t!("Approve new members"),
                        t!("They wait until the owner or an admin lets them in."),
                        |r, v| r.approve = v,
                    ),
                    flip(
                        r.history,
                        t!("Let members share earlier messages"),
                        if r.history {
                            t!("New members can’t see them until someone shares them.")
                        } else {
                            t!("New members only see what’s sent after they join.")
                        },
                        |r, v| r.history = v,
                    ),
                    line(
                        title.clone(),
                        (r.limit == 0 || r.limit > 100).then(|| t!("Rooms this big haven’t been tested.")),
                        pick(&now, &limits, &title, move |a, v| {
                            let n = v.parse().unwrap_or(0);
                            a.set_room(&i2, |r| r.limit = n);
                        })
                        .disabled(!ok),
                    ),
                ])
                .show()
        }
        "emoji" => {
            let i = id.clone();
            let rows = r.emoji.iter().map(|e| {
                let (r, n) = (id.clone(), e.name.clone());
                Some(
                    div("li")
                        .key(e.name.clone())
                        .css("min-height:48px;padding:8px 0")
                        .kid(own_emoji(&e.name, &e.picture).css("width:26px;height:26px"))
                        .kid(div("lt").kid(div("mono").css("font-size:13px").kid(format!(":{}:", e.name))))
                        .kid(ok.then(|| {
                            ib("trash-2", t!("Delete {name}", name = e.name)).click(move |a, _| a.delete_emoji(&r, &n))
                        })),
                )
            });
            let none = r.emoji.is_empty().then(|| div("li t3").kid(t!("No emoji yet")));
            page(t!("Emoji"))
                .group(rows.chain([none]).collect())
                .kid(ok.then(|| {
                    div("").css("margin-top:12px").kid(btn_i("", "plus", t!("Add emoji")).click(move |a, c| {
                        let name = String::new();
                        a.ask(c, Dlg::NewEmoji { room: i.clone(), name, face: Default::default() });
                    }))
                }))
                .show()
        }
        "voice" => {
            let i = id.clone();
            page(t!("Voice"))
                .kid(locked(low))
                .group(vec![line(
                    t!("Quality"),
                    Some(t!("The highest anyone sends. Slower connections get less automatically.")),
                    div("row")
                        .css("width:240px;gap:12px")
                        .kid(
                            slide(r.rate as f32, (32.0, 256.0), t!("Voice quality"), move |a, v| {
                                let v = (v as u32 + 8) / 16 * 16;
                                a.set_room(&i, |r| r.rate = v);
                            })
                            .disabled(!ok),
                        )
                        .kid(
                            span("num t2")
                                .css("width:72px;text-align:right;white-space:nowrap")
                                .kid(t!("{n} kbps", n = r.rate)),
                        ),
                )])
                .show()
        }
        "connection" => {
            let (i1, i2) = (id.clone(), id.clone());
            let own = a.own_relay || !r.relay.is_empty();
            let empty = a.being_typed(&Field::Relay(id.clone())).unwrap_or(&r.relay).is_empty();
            let field = own.then(|| {
                div("li")
                    .kid(
                        typed_in(a, Field::Relay(i1), &r.relay, "relay.example.org", t!("Relay address"))
                            .attr("id", "relay")
                            .disabled(!ok),
                    )
                    .kid(
                        btn("", if a.testing { t!("Testing") } else { t!("Test") })
                            .css("min-width:72px")
                            .disabled(empty || a.testing)
                            .click(|a, _| a.test_relay()),
                    )
            });
            let title = t!("Use your own relay");
            page(t!("Connection"))
                .kid(locked(low))
                .group(vec![
                    flip(
                        r.relays,
                        t!("Use public relays"),
                        if r.relays {
                            t!("Only when members can’t connect any other way. Relays can’t hear or read anything.")
                        } else {
                            t!("About 1 in 10 pairs of members can’t connect without one, and invites show everyone’s IP address.")
                        },
                        |r, v| r.relays = v,
                    ),
                    line(
                        title.clone(),
                        Some(t!("Warble tries it before the public ones.")),
                        sw(own, title, move |a, v| {
                            a.own_relay = v;
                            if v {
                                a.asks.push(Ask::Focus("relay".into(), false));
                            } else {
                                a.set_room(&i2, |r| r.relay.clear());
                            }
                        })
                        .disabled(!ok),
                    ),
                    field,
                ])
                .show()
        }
        _ => room_general(a, &id, r, ok, locked(low)),
    }
}

fn room_general(a: &App, id: &Id, r: &crate::model::Room, ok: bool, locked: Option<El<App>>) -> El<App> {
    let own = r.role(ME) == Some(Role::Owner);
    let i = || id.clone();
    let (i1, i2, i3, i4, i5, i6, i7) = (i(), i(), i(), i(), i(), i(), i());
    let icon = ok.then(|| {
        div("").css("display:contents").kid(span("lab").kid(t!("Icon"))).kid(portraits(
            &a.room_portrait(id),
            true,
            &r.name,
            move |a, p| a.set_room_icon(&i1, p),
        ))
    });
    let head = div("row").css("gap:22px;margin-bottom:24px;align-items:flex-start").kid(room_face(a, id, 84.0)).kid(
        div("f1")
            .kid(label("lab").kid(t!("Name")))
            .kid(
                typed_in(a, Field::Room(i2), &r.name, "", t!("Name"))
                    .attr("id", "room-name")
                    .css("margin-bottom:16px")
                    .disabled(!ok)
                    .field(|f| f.max = Some(40)),
            )
            .kid(icon),
    );
    let title = t!("Notifications");
    let hand = own.then(|| {
        if let Some(u) = &r.offered {
            let alone = a.net == Net::Off || !r.members.iter().any(|(u, _)| &**u != ME && a.person(u).on);
            let mut back = btn("", t!("Take back")).disabled(alone).click(move |a, _| a.take_back(&i6));
            // It may have been accepted long ago, and nobody has told this PC yet.
            if alone {
                back = back.tip(t!("Nobody from this room is online yet."));
            }
            return line(
                t!("Hand over the room"),
                Some(t!("{name} still has to accept.", name = a.name_in(u, id))),
                back,
            );
        }
        line(
            t!("Hand over the room"),
            Some(t!("Pick a new owner. You’ll need your recovery code.")),
            btn("", t!("Hand over"))
                .click(move |a, c| a.ask(c, Dlg::Hand { room: i6.clone(), who: None, words: None, bad: false })),
        )
    });
    page(t!("General"))
        .kid(locked)
        .kid(head)
        .head(t!("For you"))
        .group(vec![
            line(title.clone(), None, notify_pick(r.notify, &title, true, move |a, n| a.set_notify(&i3, n))),
            Some(
                div("li")
                    .kid(div("lt").kid(div("").kid(t!("Your name here"))))
                    .kid(span("t3").kid(if r.nick.is_empty() { a.name(ME) } else { r.nick.clone() }))
                    .kid(btn("", t!("Change")).click(move |a, c| a.ask_nick(c, &i4))),
            ),
            line(
                t!("Room code"),
                Some(t!("Check that nobody is listening in.")),
                btn("", t!("Show")).click(move |a, c| a.ask(c, Dlg::Code { room: i5.clone() })),
            ),
        ])
        .head(t!("Leave"))
        .group(vec![
            hand.flatten(),
            line(
                t!("Leave this room"),
                None,
                btn("dt", t!("Leave")).click(move |a, c| {
                    a.ask_leave(c, &i7);
                }),
            ),
        ])
        .show()
}

/// The first letter large, for a sentence that starts a line.
fn large(text: &str) -> String {
    let mut c = text.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

fn members(a: &App, id: &Id) -> El<App> {
    let Some(r) = a.room(id) else { return div("") };
    let want = plain(a.find_member.trim());
    let own = r.role(ME) == Some(Role::Owner);
    let mut us: Vec<&(Id, Role)> = r.members.iter().filter(|(u, _)| plain(&a.name_in(u, id)).contains(&want)).collect();
    us.sort_by_key(|(u, _)| a.is_bot(u));
    let alone = own && us.len() > 1 && !r.members.iter().any(|(_, x)| *x == Role::Admin);
    let knocks = if a.admin(id) { r.knocks.as_slice() } else { &[] };
    let i = id.clone();
    let mut e = div("").css("display:contents");
    e = e.kid(alone.then(|| {
        div("bar")
            .css("margin:24px 0 14px;padding:10px 14px")
            .kid(ic("crown", 16.0))
            .kid(span("f1").kid(t!("Make someone an admin, so the room isn’t stuck if you’re away.")))
    }));
    e = e.kid(
        div("row")
            .css("gap:8px;margin-bottom:14px")
            .css_if(!alone, "margin-top:24px")
            .kid(
                input("in", a.find_member.clone(), t!("Find a member"))
                    .attr("id", "find-member")
                    .label(t!("Find a member"))
                    .on(On::Input, |a, c| a.find_member.clone_from(&c.text)),
            )
            .kid(btn_i("p", "user-plus", t!("Invite")).css("height:36px").click(move |a, c| a.open_invite(c, &i))),
    );
    if !knocks.is_empty() {
        let rows = knocks.iter().map(|k| {
            let (r1, u1, r2, u2) = (id.clone(), k.who.clone(), id.clone(), k.who.clone());
            let name = a.name_in(&k.who, id);
            div("li")
                .key(k.who.clone())
                .css("min-height:54px;padding:8px 0")
                .kid(face(a, &k.who, 30.0))
                .kid(
                    div("lt")
                        .kid(div("row").css("gap:6px").kid(name.clone()).kid(new_tag(a, &k.who)))
                        .kid(div("ld").kid(large(&asks(a, k, id)))),
                )
                .kid(
                    btn("s g", t!("Don’t let in"))
                        .label(t!("Don’t let {name} in", name = name))
                        .click(move |a, _| a.keep_out(&r1, &u1)),
                )
                .kid(
                    btn("s", t!("Let in"))
                        .label(t!("Let {name} in", name = name))
                        .click(move |a, _| a.let_in(&r2, &u2)),
                )
        });
        e = e
            .kid(h3("").css("margin-top:26px").kid(t!("Waiting to join")))
            .kid(div("grp").css("margin-bottom:22px").kids(rows))
            .kid(h3("").kid(t!("Members")));
    }
    let rows = us.into_iter().map(|(u, role)| {
        let p = a.person(u);
        let me = &**u == ME;
        let small =
            if p.bot.is_some() { Some(bots::owner(a, u)) } else { p.fresh.then(|| t!("Same name as someone else")) };
        let note = a.note_of(u);
        let about = match &p.bot {
            Some(_) if !a.up(u) => Some(t!("Turned off")),
            Some(b) if b.keeps => Some(t!("Keeps this room going")),
            Some(b) => Some(b.about.clone()),
            None if !a.up(u) => Some(a.last_seen(u)),
            None => (!note.is_empty()).then_some(note),
        };
        let (u1, r1) = (u.clone(), id.clone());
        let look = Look { size: 30.0, room: id, presence: true, behind: Some("var(--bg)"), ..Look::default() };
        div("li")
            .key(u.clone())
            .css("min-height:54px;padding:8px 0")
            .kid(face_with(a, u, look))
            .kid(
                div("lt")
                    .kid(
                        div("row")
                            .css("gap:6px")
                            .kid(a.name_in(u, id))
                            .kid(me.then(|| span("t3 b4").kid(t!("(you)"))))
                            .kid(p.verified.then(|| {
                                span("okt").tip(t!("Verified")).label(t!("Verified")).kid(ic("shield-check", 14.0))
                            }))
                            .kid(small.map(|s| span("t3 sm b4").css("margin-left:2px").kid(s))),
                    )
                    .kid(about.map(|s| div("ld").kid(s)))
                    .kid((a.up(u) && p.bot.is_none()).then(|| hidden(t!("Online")))),
            )
            .kid(match role {
                Role::Owner => Some(span("t3 sm").kid(t!("Owner"))),
                Role::Admin => Some(span("t3 sm").kid(t!("Admin"))),
                Role::Member => None,
            })
            .kid(ib("ellipsis", t!("More about {name}", name = a.name_in(u, id))).click(move |a, c| {
                open_person(a, c, &u1, Some(&r1), Open { right: true, ..Open::default() });
            }))
    });
    e.kid(div("grp").kids(rows))
}
