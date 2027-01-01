// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! `warble bot`: making and trying bots without a window.
//!
//! Turning one on and picking its rooms is left out on purpose. Only a person does that, in Warble itself.

use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::run::{self, FILE};
use super::{make, pretend, read_toml};
use crate::bots::slug;

/// `BOT` stands for how it was called.
const HELP: &str = "\
Makes and tries bots. A bot is turned on in Warble, under Settings, Bots.

  BOT new <name>        Makes a small bot that works. It is in Python, or in another language with
                               --javascript or --rust.
  BOT check             Looks for mistakes in bot.toml and starts the program once.
  BOT test [step]...    Runs the bot in a pretend room. Each step is something someone does there, such as
                               \"/roll 2d6\" or \"hello\". Without steps, it reads them line by line. It ends with
                               exit code 1 if something went wrong.
  BOT logs              Shows the end of the bot's log.
  BOT restart           Starts the bot again if it is on.

They work on the bot in this folder, or on another one with --in <folder>. AGENTS.md in the folder of a new bot explains
the rest.";

/// Where Warble keeps things.
pub struct Places {
    /// The folder with all bots.
    pub bots: PathBuf,
    /// The folders with Warble's own data.
    pub data: Vec<PathBuf>,
    /// How these commands are called, which depends on the program.
    pub called: &'static str,
}

/// Runs a command. Gives the exit code.
pub fn run(mut args: Vec<String>, places: &Places) -> i32 {
    let at = args.iter().position(|a| a == "--in").filter(|i| i + 1 < args.len());
    let dir = at.map(|i| PathBuf::from(args.drain(i..i + 2).nth(1).unwrap_or_default()));
    let what = if args.is_empty() { String::new() } else { args.remove(0) };
    let done = match &*what {
        "new" => new(args, &dir.unwrap_or_else(|| places.bots.clone()), places.called),
        "check" | "test" | "logs" | "restart" => find(dir, places).and_then(|dir| match &*what {
            "check" => check(&dir),
            "test" => test(&dir, args),
            "logs" => logs(&dir, places),
            _ => restart(&dir),
        }),
        "" | "help" | "--help" | "-h" => {
            println!("{}", HELP.replace("BOT", places.called));
            Ok(())
        }
        _ => Err(format!("BOT doesn't know {what}.\n\n{HELP}").replace("BOT", places.called)),
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{e}");
            }
            1
        }
    }
}

/// The folder of the bot that is meant: a path, or its name in the folder with all bots.
fn find(dir: Option<PathBuf>, places: &Places) -> Result<PathBuf, String> {
    let given = dir.unwrap_or_else(|| ".".into());
    let own = places.bots.join(slug(&given.to_string_lossy()));
    let dir = if given.join(FILE).is_file() || !own.join(FILE).is_file() { given } else { own };
    let dir = std::path::absolute(&dir).map_err(|e| e.to_string())?;
    if dir.join(FILE).is_file() {
        return Ok(dir);
    }
    Err(format!("There is no bot.toml in {}. Go to the folder of the bot, or name it with --in.", dir.display()))
}

fn new(args: Vec<String>, dir: &Path, called: &str) -> Result<(), String> {
    let (options, words): (Vec<String>, Vec<String>) = args.into_iter().partition(|a| a.starts_with("--"));
    let language = match options.iter().map(|s| &**s).collect::<Vec<_>>()[..] {
        [] | ["--python"] => "python",
        ["--javascript"] => "javascript",
        ["--rust"] => "rust",
        _ => return Err("A new bot can be in --python, --javascript or --rust.".into()),
    };
    let to = make::new_bot(dir, &words.join(" "), language).map_err(super::text)?;
    println!("The bot is in {}", to.display());
    println!("Try it with: {called} test --in \"{}\" \"/pick pizza, soup\"", to.display());
    println!("To use it in a room, turn it on in Warble, under Settings, Bots.");
    Ok(())
}

fn block<T>(f: impl Future<Output = T>) -> Result<T, String> {
    let r = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build();
    Ok(r.map_err(|e| e.to_string())?.block_on(f))
}

fn check(dir: &Path) -> Result<(), String> {
    let t = read_toml(dir)?;
    run::check(dir, &t)?;
    println!("bot.toml is fine.");
    if block(pretend::test(dir, std::iter::empty()))? { Ok(()) } else { Err(String::new()) }
}

fn test(dir: &Path, steps: Vec<String>) -> Result<(), String> {
    let ok = if steps.is_empty() {
        if std::io::stdin().is_terminal() {
            println!(
                "Write what Alice says or does, one line at a time. Ctrl+{} ends it.",
                if cfg!(windows) { "Z" } else { "D" }
            );
        }
        block(pretend::test(dir, std::io::stdin().lock().lines().map_while(Result::ok)))?
    } else {
        block(pretend::test(dir, steps.into_iter()))?
    };
    if ok { Ok(()) } else { Err(String::new()) }
}

/// Where the log of a bot is, below the folder with its data.
pub const LOG: &str = "program.log";

fn logs(dir: &Path, places: &Places) -> Result<(), String> {
    let name = dir.file_name().map(|n| slug(&n.to_string_lossy())).unwrap_or_default();
    // A bot beside its owner has a folder of its own. On a machine that is only a bot, there is just one log.
    let all = places.data.iter().flat_map(|d| [d.join("bots").join(&name).join(LOG), d.join(LOG)]);
    let Some(log) = all.into_iter().find(|p| p.is_file()) else {
        return Err("There is no log yet. The bot writes one once it is turned on in Warble.".into());
    };
    let s = std::fs::read(&log).map_err(|e| e.to_string())?;
    let s = String::from_utf8_lossy(&s);
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(200)..].iter().for_each(|l| println!("{l}"));
    Ok(())
}

/// Warble starts a bot again whenever one of its files is saved, so this is all it takes.
fn restart(dir: &Path) -> Result<(), String> {
    let f = std::fs::File::options().append(true).open(dir.join(FILE)).map_err(|e| e.to_string())?;
    f.set_modified(SystemTime::now()).map_err(|e| e.to_string())?;
    println!("If the bot is on, it starts again in a moment.");
    Ok(())
}
