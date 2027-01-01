// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Warble without a window. It is always signed in as a bot, never as a person, so nobody looks online who isn't.
//!
//! It has no page for settings either. The bot is managed from its owner's own Warble, and what happens here is written
//! to the output in plain words.

mod settings;

use std::io::{IsTerminal, Write};
use std::path::Path;

use settings::Settings;
use tokio::io::{AsyncBufReadExt, BufReader};
use warble_core::api::Linking;
use warble_core::bots::Tell;
use warble_core::program::cli;
use warble_core::{Cmd, Config, Core, Event, Fail};

const HELP: &str = "\
Warble without a window. It runs one of your bots on a machine that stays on.

  warble-headless            Starts the bot. The first time, it needs a code.
  warble-headless bot ...    Makes and tries bots. See: warble-headless bot help
  warble-headless --version  Says which version this is

To get a code, open Warble on your PC and go to Settings, Bots, New bot, Another computer.

These settings can be in the environment, or in warble.toml in the data folder under the name in brackets:

  WARBLE_CODE [code]  The code from your PC
  WARBLE_NAME [name]  What this machine is called, if not by its own name
  WARBLE_BOTS [bots]  The folder with your bots, usually Warble/bots in the home folder
  WARBLE_BOT  [bot]   Which folder in there has the program of this bot, if there are several
  WARBLE_DATA         The folder for Warble's own data";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None => start(),
        Some("bot") => {
            let s = Settings::load();
            cli::run(
                args[1..].to_vec(),
                &cli::Places { bots: s.bots, data: vec![s.data], called: "warble-headless bot" },
            )
        }
        Some("--version" | "-V") => {
            println!("Warble {VERSION}");
            0
        }
        Some("--help" | "-h" | "help") => {
            println!("{HELP}");
            0
        }
        Some(other) => {
            eprintln!("Warble doesn't know {other}.\n\n{HELP}");
            2
        }
    };
    std::process::exit(code);
}

fn say(text: &str) {
    println!("{text}");
    let _ = std::io::stdout().flush();
}

fn start() -> i32 {
    let s = Settings::load();
    for w in &s.wrong {
        say(w);
    }
    if let Ok(filter) = std::env::var("WARBLE_LOG") {
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init();
    }
    if let Err(e) = std::fs::create_dir_all(&s.data) {
        say(&format!("Warble can't use its data folder {}: {e}", s.data.display()));
        return 1;
    }
    settings::hide(&s.data, 0o700);
    // Two copies would get in each other's way.
    let _lock = match settings::lock(&s.data) {
        Ok(Some(l)) => l,
        Ok(None) => {
            say(&format!("Warble is running already with the data in {}", s.data.display()));
            return 1;
        }
        Err(e) => {
            say(&format!("Warble can't use its data folder {}: {e}", s.data.display()));
            return 1;
        }
    };
    let key = match settings::key(&s.data) {
        Ok(k) => k,
        Err(e) => {
            say(&format!("Warble can't read its key in {}: {e}", s.data.display()));
            return 1;
        }
    };
    let config = Config {
        dir: s.data.clone(),
        key: *key,
        machine: warble_core::Machine { name: s.name.clone(), system: std::env::consts::OS.into() },
        bots: s.bots.clone(),
        outside: std::env::var_os("WARBLE_INSIDE").is_none(),
        crowd: warble_core::CROWD,
        port: s.port,
        beside: false,
        program: s.bot.as_ref().map(|b| s.bots.join(b)),
    };
    let (core, events) = match Core::start(config) {
        Ok(c) => c,
        Err(e) => {
            say(&format!("Warble can't open its data in {}: {e}", s.data.display()));
            if matches!(e, Fail::Old) {
                say("Nothing was changed there. To start fresh, move that data away, or use another folder.");
            }
            return 1;
        }
    };
    say(&format!("Warble {VERSION} on {}", s.name));
    let run = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let fine = match run {
        Ok(rt) => rt.block_on(watch(&core, events, &s)),
        Err(e) => {
            say(&format!("Warble can't start: {e}"));
            false
        }
    };
    core.close();
    // A question for a code may still wait for its answer.
    std::process::exit(i32::from(!fine))
}

/// Waits until someone wants this to stop.
async fn asked_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// The nightly adds the number of its build.
const VERSION: &str = match option_env!("WARBLE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

const WHERE: &str = "In Warble on your PC, go to Settings, Bots, New bot, Another computer.";

struct Watch {
    /// The code from the settings, which is tried once.
    code: Option<String>,
    asks: bool,
    name: String,
    rooms: Vec<(warble_crypto::Hash, String)>,
    online: Option<bool>,
}

/// Goes on until someone wants it to stop. Gives whether that is why it ended, and not something that broke, so that
/// whatever looks after this machine knows when to start it again.
async fn watch(core: &Core, mut events: tokio::sync::mpsc::UnboundedReceiver<Event>, s: &Settings) -> bool {
    // The machine is there to be reached, so it opens a port if the router lets it.
    core.send(Cmd::OpenPort(true));
    let mut w = Watch {
        code: s.code.clone(),
        asks: std::io::stdin().is_terminal(),
        name: String::new(),
        rooms: vec![],
        online: None,
    };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let stop = asked_to_stop();
    tokio::pin!(stop);
    let mut wants = false;
    loop {
        tokio::select! {
            () = &mut stop => {
                say("Stopping");
                return true;
            }
            l = lines.next_line(), if wants => match l {
                Ok(Some(l)) if l.trim().is_empty() => {}
                Ok(Some(l)) => {
                    wants = false;
                    say("Looking for your PC");
                    core.send(Cmd::RunBot(l.trim().to_owned()));
                }
                _ => {
                    wants = false;
                    w.asks = false;
                }
            },
            e = events.recv() => match e {
                Some(e) => wants |= w.hear(core, e, &s.data),
                None => {
                    say("Warble has stopped, because something in it broke");
                    return false;
                }
            },
        }
    }
}

impl Watch {
    /// Says what happened. Gives whether it takes a code from someone at the keyboard now.
    fn hear(&mut self, core: &Core, e: Event, data: &Path) -> bool {
        match e {
            Event::Fresh => {
                self.name.clear();
                self.rooms.clear();
                if let Some(c) = self.code.take() {
                    say("Looking for your PC. Keep Warble open there, with the code on the screen.");
                    core.send(Cmd::RunBot(c));
                    return false;
                }
                return self.want("This machine isn't anyone's bot yet, so it needs a code.");
            }
            Event::Linking(Linking::Wrong) => return self.want("This isn't a code for a bot."),
            Event::Linking(Linking::Failed) => {
                return self.want("This code has expired, or it wasn't approved on your PC. Make a new one.");
            }
            Event::Bots(Tell::Waiting) => say("Waiting for you to approve this on your PC"),
            Event::Bots(Tell::Log(line)) => say(&line),
            Event::Me(me) if me.name != self.name => {
                self.name.clone_from(&me.name);
                say(&format!("This is {} now. You manage it from Warble on your PC.", me.name));
                say(&format!("Everything it needs to stay {} is in {}", me.name, data.display()));
            }
            Event::Room(r) => {
                let known = self.rooms.iter_mut().find(|x| x.0 == r.id);
                match known {
                    Some(k) if k.1 == r.settings.name => {}
                    Some(k) => k.1.clone_from(&r.settings.name),
                    None => {
                        say(&format!("In the room {}", r.settings.name));
                        self.rooms.push((r.id, r.settings.name.clone()));
                    }
                }
            }
            Event::RoomGone(id) => {
                if let Some(i) = self.rooms.iter().position(|r| r.0 == id) {
                    say(&format!("No longer in the room {}", self.rooms.remove(i).1));
                }
            }
            Event::CantStart => say(&format!(
                "Warble can't start. Nothing was deleted. Check that there is free space and that it may write to {}.",
                data.display()
            )),
            Event::CantOpen(n) => {
                say(&format!("{n} of its rooms can't be opened. They are damaged or from another version."))
            }
            Event::CantSave(true) => say(&format!(
                "Nothing can be saved in {}, so new messages don't come. Check that there is free space and that Warble may write there.",
                data.display()
            )),
            Event::CantSave(false) => say("Things can be saved again"),
            Event::Online(on) if self.online != Some(on) => {
                if !on {
                    say("There is no network here. Warble goes on trying.");
                } else if self.online.is_some() {
                    say("The network is back");
                }
                self.online = Some(on);
            }
            _ => {}
        }
        false
    }

    fn want(&self, why: &str) -> bool {
        if self.asks {
            say(&format!("{why} {WHERE}\nType the code here:"));
        } else {
            say(&format!("{why} {WHERE} Then put the code into WARBLE_CODE and start this again."));
        }
        self.asks
    }
}
