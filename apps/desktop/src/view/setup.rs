// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! First launch: a name, a mic check you can skip, two choices, done.

use warble_core::is_blank;
use warble_ui::{Cx, El, IntoKid, Kid, On};

use super::art::{face, ic, mark};
use super::dialogs::{backup_file, enter, full, portrait, portraits, word_entry};
use super::parts::{btn, btn_i, pick_device, sw};
use super::tags::{Element, button, div, h1, input, label, p as para, span};
use crate::app::{App, Os};
use crate::cmd::Cmd;
use crate::dialog::{Dlg, Scan};
use crate::model::{Secret, SecretWords};
use crate::t;

/// Where in the setup you are.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Step {
    #[default]
    Start,
    /// What is saved here is being opened, so whether anyone is signed in isn't known yet.
    Opening,
    /// It can't be opened. Someone may well be signed in, so nobody can start anew here.
    Shut,
    Name,
    Mic,
    Reach,
    /// You already use Warble. How do you want to sign in?
    Back,
    /// The 12 words another device shows.
    Words,
    Code,
    Backup,
    /// The digits to type on the other device.
    Digits,
    /// The code for a bot.
    Bot,
    /// This computer runs a bot now.
    Running,
}

/// What is filled in along the way.
#[derive(Clone, Default)]
pub struct Filled {
    pub name: String,
    pub words: SecretWords,
    pub bot: Secret,
    /// Looks for your other device, or waits for you to approve the bot there.
    pub asking: bool,
    /// It found the one that the bot's code is from, so now you have to approve it there.
    pub found: bool,
    pub digits: Secret,
    pub backup: Option<(std::path::PathBuf, u64, String)>,
    /// Why it did not work.
    pub wrong: Option<String>,
    /// What is saved here is damaged, so only a restart helps.
    pub broken: bool,
    /// The bot that runs here: its id, and how many rooms it is in.
    pub running: Option<(crate::model::Id, usize)>,
    /// This device was linked to your others. All that is left is whether it starts with the computer.
    pub linked: bool,
    /// Someone is still signed in here, until the code for the bot has worked.
    pub signed: bool,
}

fn go(step: Step) -> impl Fn(&mut App, &mut Cx) {
    move |a, c| a.setup_step(c, step)
}

fn screen(key: &'static str, wide: bool, kids: Vec<El<App>>) -> El<App> {
    // The page with the most on it starts higher up, so that its buttons are in sight in a small window, too.
    let tall = key == "backup";
    // A screen reader says what the step is about when it comes up.
    let text = |i: usize| {
        let mut out = String::new();
        plain(kids.get(i)?, &mut out);
        Some(out)
    };
    let (name, about) = (text(0).unwrap_or_default(), text(1).unwrap_or_default());
    let page = div("st stp").attr("id", STEP).role("group").label(name).attr("aria-description", about);
    div("setup").kid(page.attr("tabindex", "-1").key(key).cls_if(tall, "tall").css_if(wide, "width:560px").kids(kids))
}

/// The page of a step, to put the keyboard there.
pub const STEP: &str = "step";

/// The words in an element.
fn plain(e: &El<App>, out: &mut String) {
    for k in &e.kids {
        match k {
            Kid::Text(t) => out.push_str(t),
            Kid::El(e) => plain(e, out),
            Kid::None => {}
        }
    }
}

fn title(text: String) -> El<App> {
    h1("").kid(text)
}

fn under(text: impl IntoKid<App>, space: f32) -> El<App> {
    para("t2").css(format!("margin:6px 0 {space}px")).kid(text)
}

/// The dots for the three steps, and the buttons.
fn foot(at: usize, back: Step, label: String, off: bool, on: impl Fn(&mut App, &mut Cx) + 'static) -> El<App> {
    let dots = div("dots")
        .attr("aria-hidden", "true")
        .kids((1..4).map(|i| Element::new("i", if i == at { "on" } else { "" })));
    div("row")
        .css("margin-top:34px")
        .kid(dots)
        .kid(span("f1"))
        .kid(btn("g", t!("Back")).click(go(back)))
        .kid(btn("p", label).disabled(off).click(on))
}

fn back(to: Step) -> El<App> {
    btn("g", t!("Back")).css("margin-left:-12px").click(go(to))
}

/// Something takes a while, and can be stopped.
fn waiting(what: String) -> El<App> {
    div("row").kid(span("f1")).kid(span("spin")).kid(span("t2 sm").role("status").kid(what)).kid(
        btn("g", t!("Cancel")).click(|a, _| {
            a.filled.asking = false;
            a.send(Cmd::StopLinking);
        }),
    )
}

fn row(title: String, about: Option<String>, end: impl IntoKid<App>) -> El<App> {
    div("li").kid(div("lt").kid(div("").kid(title)).kid(about.map(|d| div("ld").kid(d)))).kid(end)
}

/// Warble's mark, with everything else in the middle below it.
fn welcome() -> El<App> {
    div("st")
        .css("text-align:center")
        .kid(div("").css("display:grid;place-items:center;margin-bottom:26px").kid(mark(104.0)))
}

pub fn setup(a: &App) -> El<App> {
    let f = &a.filled;
    let pc = a.os.pc();
    match a.step {
        Step::Opening => div("setup").kid(welcome()),
        Step::Shut => div("setup").kid(
            welcome()
                .kid(title(t!("Warble couldn’t open what is saved here")))
                .kid(
                    para("t2")
                        .css("font-size:16px;line-height:24px;margin:8px 0 30px;text-wrap:balance")
                        .role("alert")
                        .kid(f.wrong.clone()),
                )
                .kid(btn("p lg", if f.broken { t!("Restart") } else { t!("Try again") }).css("width:260px").click(
                    |a, _| {
                        (a.again, a.quit) = (true, true);
                    },
                )),
        ),
        Step::Start => div("setup").attr("data-first", "").kid(
            welcome()
                .kid(title(t!("Talk with your friends")))
                .kid(
                    para("t2")
                        .css("font-size:16px;line-height:24px;margin:8px 0 30px;text-wrap:balance")
                        .kid(t!("Voice, chat and screen sharing, straight from your computer to theirs.")),
                )
                .kid(
                    div("col")
                        .css("gap:8px;align-items:center")
                        .kid(btn("p lg", t!("Get started")).css("width:260px").click(go(Step::Name)))
                        .kid(btn("g lg", t!("I already use Warble")).css("width:260px").click(go(Step::Back))),
                ),
        ),
        Step::Name => {
            let name = f.name.clone();
            let none = is_blank(&name);
            let field = input("in", name.clone(), "")
                .attr("id", "first")
                .label(t!("Name"))
                .css("height:40px;font-size:15px")
                .field(|f| f.max = Some(32))
                .on(On::Input, |a, c| a.filled.name.clone_from(&c.text));
            screen(
                "name",
                false,
                vec![
                    title(t!("What should friends call you?")),
                    under(t!("No email or password. You can change this later."), 26.0),
                    div("row").css("gap:18px;margin-bottom:22px").kid(portrait(&a.my_face, false, &name, 72.0)).kid(
                        div("f1").kid(label("lab").kid(t!("Name"))).kid(enter(field, |a, c| {
                            if !is_blank(&a.filled.name) {
                                a.setup_step(c, Step::Mic);
                            }
                        })),
                    ),
                    portraits(&a.my_face, false, &name, |a, p| a.my_face = p),
                    foot(1, Step::Start, t!("Continue"), none, go(Step::Mic)),
                ],
            )
        }
        Step::Mic => {
            let test = a.mic_test.is_some();
            let level = a.mic_test.unwrap_or_default().clamp(0.0, 1.0) * 100.0;
            let heard = test && a.mic_heard;
            let meter = div("meter").kid(test.then(|| {
                Element::new("i", "").css(format!("width:{level}%;animation:none;transition:width 60ms linear"))
            }));
            let none = a.mics.is_empty();
            let words = if none {
                t!("There’s no microphone here yet. You can plug one in at any time.")
            } else if heard {
                t!("Sounds good. Friends will hear you clearly.")
            } else if test {
                a.mic_silent().unwrap_or_else(|| t!("Let’s make sure your mic works."))
            } else {
                t!("Press Test mic first, to make sure that it works.")
            };
            screen(
                "mic",
                false,
                vec![
                    title(t!("Say something")),
                    under(words, 26.0),
                    div("grp")
                        .kid(row(t!("Microphone"), None, pick_device(a, true)))
                        .kid(
                            div("li").kid(div("lt").kid(meter)).kid(
                                btn("", if test { t!("Stop") } else { t!("Test mic") })
                                    .disabled(none && !test)
                                    .click(|a, _| a.toggle_mic_test()),
                            ),
                        )
                        .kid(row(t!("Speakers"), None, pick_device(a, false))),
                    foot(2, Step::Name, t!("Continue"), false, go(Step::Reach)),
                ],
            )
        }
        Step::Reach => {
            let quit = match a.os {
                Os::Windows => t!("You can quit from the icon next to the clock."),
                Os::Mac => t!("You can quit from the menu bar."),
                Os::Linux => t!("You can quit from Warble’s menu."),
            };
            let (l1, l2) = (t!("Start Warble when you sign in"), t!("Keep running when the window is closed"));
            screen(
                "reach",
                false,
                vec![
                    title(t!("Stay within reach")),
                    under(t!("There’s no server, so friends reach you while Warble is running."), 26.0),
                    div("grp").kid(row(l1.clone(), None, sw(a.prefs.login, l1, |a, v| a.set(|p| p.login = v)))).kid(
                        row(l2.clone(), Some(quit), sw(a.prefs.background, l2, |a, v| a.set(|p| p.background = v))),
                    ),
                    // Windows asks as soon as the network is in use, and it doesn't say why.
                    if a.os == Os::Windows && !f.linked {
                        para("t3 sm").css("margin-top:12px").kid(t!(
                            "Windows may ask about its firewall next. If you allow it, friends connect to you faster."
                        ))
                    } else {
                        div("").css("display:none")
                    },
                    if f.linked {
                        let finish = btn("p", t!("Finish")).click(|a, _| a.finish_linked());
                        div("row").css("margin-top:34px").kid(span("f1")).kid(finish)
                    } else {
                        foot(3, Step::Mic, t!("Finish"), false, |a, _| a.finish_setup())
                    },
                ],
            )
        }
        Step::Back => {
            let one = |icon: &'static str, l: String, d: String, to: Step| {
                button("choice")
                    .kid(ic(icon, 20.0))
                    .kid(span("f1").kid(span("b6").css("display:block").kid(l)).kid(span("t3 sm").kid(d)))
                    .kid(span("t3").kid(ic("chevron-right", 16.0)))
                    .click(go(to))
            };
            screen(
                "back",
                false,
                vec![
                    title(t!("Welcome back")),
                    under(t!("How do you want to sign in on this {pc}?", pc = pc), 24.0),
                    div("col")
                        .css("gap:8px")
                        .kid(one(
                            "smartphone",
                            t!("From another device"),
                            t!("Scan or type a code from a device you use"),
                            Step::Words,
                        ))
                        .kid(one("hard-drive", t!("Backup file"), t!("Brings your rooms back too"), Step::Backup))
                        .kid(one(
                            "key-round",
                            t!("Recovery code only"),
                            t!("Brings back you, but not your rooms"),
                            Step::Code,
                        ))
                        .kid(one("bot", t!("Run my bot"), t!("For a spare {pc} that stays on", pc = pc), Step::Bot)),
                    div("").css("margin-top:26px").kid(back(Step::Start)),
                ],
            )
        }
        Step::Backup => {
            let file = match &f.backup {
                Some((path, size, saved)) => backup_file(path, *size, saved),
                None => div("row box")
                    .css("gap:12px;padding:10px 8px 10px 14px;margin-bottom:14px")
                    .kid(span("t2").kid(ic("hard-drive", 20.0)))
                    .kid(div("f1 t2").kid(t!("Pick the .wbk file you saved")))
                    .kid(btn("s", t!("Choose file")).click(|a, _| a.pick_backup())),
            };
            let off = !full(&f.words) || f.backup.is_none() || a.opening;
            let open = |a: &mut App| {
                let Some((path, ..)) = a.filled.backup.clone() else { return };
                let words = Secret::new(a.filled.words.join(" "));
                a.send(Cmd::Restore { path, secret: words });
            };
            screen(
                "backup",
                true,
                vec![
                    title(t!("Open your backup")),
                    under(
                        t!(
                            "Enter the recovery code you had when you made it. If you chose a passphrase, pick the file and Warble asks for it."
                        ),
                        22.0,
                    ),
                    file,
                    enter(
                        word_entry(&f.words, if a.size.0 < 600.0 { 3 } else { 4 }, |a, f| other_words(a, f)),
                        move |a, _| {
                            if !off {
                                open(a);
                            }
                        },
                    ),
                    wrong(a),
                    div("row")
                        .css("margin-top:28px")
                        .kid(back(Step::Back))
                        .kid(span("f1"))
                        .kid(a.opening.then(|| span("spin").css("margin-right:12px")))
                        .kid(btn("p", t!("Open backup")).disabled(off).click(move |a, _| open(a))),
                ],
            )
        }
        Step::Words | Step::Code => {
            let link = a.step == Step::Words;
            let on = move |a: &mut App| {
                let words = Secret::new(a.filled.words.join(" "));
                if link {
                    a.link_here(words)
                } else {
                    a.send(Cmd::Recover(words))
                };
            };
            let camera = link.then(|| {
                btn_i("s g", "camera", t!("Scan the QR code instead"))
                    .css("margin:8px 0 0 -10px")
                    .click(|a, c| a.ask(c, Dlg::Scan(Scan::Device)))
            });
            screen(
                if link { "words" } else { "code" },
                true,
                vec![
                    title(if link { t!("Type the 12 words") } else { t!("Enter your recovery code") }),
                    under(
                        if link {
                            t!("On your other device, open Settings, Devices, Link a device.")
                        } else {
                            t!("All 24 words, in order.")
                        },
                        22.0,
                    ),
                    enter(
                        div("")
                            .kid(word_entry(&f.words, if a.size.0 < 600.0 { 3 } else { 4 }, |a, f| other_words(a, f)))
                            .kid(camera),
                        move |a, _| {
                            if full(&a.filled.words) && !a.filled.asking {
                                on(a);
                            }
                        },
                    ),
                    wrong(a),
                    if f.asking {
                        waiting(t!("Looking for your other device")).css("margin-top:28px;gap:8px")
                    } else {
                        div("row")
                            .css("margin-top:28px")
                            .kid(back(Step::Back))
                            .kid(span("f1"))
                            .kid(btn("p", t!("Continue")).disabled(!full(&f.words)).click(move |a, _| on(a)))
                    },
                ],
            )
        }
        Step::Digits => screen(
            "digits",
            false,
            vec![
                title(t!("Type this on your other device")),
                under(
                    t!("Warble is asking for these six digits there. Only type them on a device that’s yours."),
                    24.0,
                ),
                div("big6").kid(f.digits.as_str()),
                div("row")
                    .css("margin-top:30px;gap:8px")
                    .kid(back(Step::Words))
                    .kid(span("f1"))
                    .kid(span("spin"))
                    .kid(span("t2 sm").kid(t!("Waiting for your other device"))),
            ],
        ),
        Step::Bot => {
            let run = |a: &mut App, _: &mut Cx| {
                (a.filled.asking, a.filled.found) = (true, false);
                a.filled.wrong = None;
                a.send(Cmd::RunBot(a.filled.bot.clone()));
            };
            let connect = move |a: &mut App, c: &mut Cx| {
                if a.filled.bot.len() < 14 || a.filled.asking {
                    return;
                }
                if a.filled.signed {
                    a.lock(c, t!("Warble wants to sign you out of this {pc}.", pc = a.os.pc()), run);
                } else {
                    run(a, c);
                }
            };
            let field = input("in mono", f.bot.as_str(), "XXXX-XXXX-XXXX")
                .attr("id", "first")
                .label(t!("Code"))
                .attr("data-secret", "")
                .css("height:40px;font-size:15px")
                .disabled(f.asking)
                .on(On::Input, |a, c| {
                    let letters: Vec<char> =
                        c.text.to_uppercase().chars().filter(char::is_ascii_alphanumeric).take(12).collect();
                    a.filled.wrong = None;
                    a.filled.bot = Secret::new(
                        letters.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-"),
                    );
                });
            let foot = if f.asking {
                let what = if f.found {
                    t!("Approve this on your own {pc}", pc = pc)
                } else {
                    t!("Looking for your own {pc}", pc = pc)
                };
                waiting(what).css("margin-top:30px;gap:8px")
            } else {
                div("row")
                    .css("margin-top:30px;gap:8px")
                    .kid(if f.signed {
                        // Nothing has happened yet, so this leads back to where the person came from.
                        btn("g", t!("Back")).css("margin-left:-12px").click(|a: &mut App, _| {
                            a.filled = Filled::default();
                            a.settings("bots");
                        })
                    } else {
                        back(Step::Back)
                    })
                    .kid(span("f1"))
                    .kid(btn("p", t!("Connect")).disabled(f.bot.len() < 14).click(connect))
            };
            screen(
                "bot",
                false,
                vec![
                    title(t!("Type your bot’s code")),
                    under(
                        t!("On your own {pc}, open Settings, Bots, New bot and pick Another computer.", pc = pc),
                        24.0,
                    ),
                    div("").kid(label("lab").kid(t!("Code"))).kid(enter(field, connect)),
                    // Nobody answers to a mistyped code, and looking for it takes as long as it takes.
                    if f.asking && !f.found {
                        let words =
                            t!("Check that this is the code on your own {pc}, and leave it open there.", pc = pc);
                        div("hint").css("margin-top:10px").kid(words)
                    } else {
                        wrong(a)
                    },
                    foot,
                ],
            )
        }
        // A computer that runs a bot is signed in as the bot, never as its owner, so there are no rooms to read here.
        Step::Running => {
            let Some((id, rooms)) = &f.running else { return div("setup") };
            let owner = a.person(id).bot.as_ref().map(|b| a.name(&b.owner)).unwrap_or_default();
            let place = if *rooms == 1 { t!("1 room") } else { t!("{n} rooms", n = rooms) };
            let l = t!("Start when this {pc} starts", pc = pc);
            let log = id.clone();
            screen(
                "running",
                false,
                vec![
                    face(a, id, 72.0),
                    title(t!("{name} is running here", name = a.name(id))).css("margin-top:20px"),
                    under(
                        t!(
                            "Connected as {name}’s bot, in {rooms}. You can close this window, and manage it from Warble on your own {pc}.",
                            name = owner,
                            rooms = place,
                            pc = pc
                        ),
                        26.0,
                    ),
                    div("grp").kid(row(l.clone(), None, sw(a.prefs.login, l, |a, v| a.set(|p| p.login = v)))),
                    div("row")
                        .css("margin-top:30px;gap:8px")
                        .kid(btn("g", t!("Use this {pc} myself", pc = pc)).css("margin-left:-12px").click(|a, c| {
                            a.ask(c, Dlg::StopBeingBot);
                        }))
                        .kid(span("f1"))
                        .kid(btn("", t!("Show log")).click(move |a, c| a.ask(c, Dlg::BotLog { id: log.clone() }))),
                ],
            )
        }
    }
}

/// What was wrong with the last ones says nothing about these.
fn other_words(a: &mut App, change: &dyn Fn(&mut Vec<String>)) {
    change(&mut a.filled.words);
    a.filled.wrong = None;
}

fn wrong(a: &App) -> El<App> {
    match &a.filled.wrong {
        Some(w) => div("hint badt").css("margin-top:10px").kid(w.clone()),
        None => div("").css("display:none"),
    }
}
