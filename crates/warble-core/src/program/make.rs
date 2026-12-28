// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Makes the folder of a new bot: a small one that works, the helper library, and the guide.

use std::path::{Path, PathBuf};

use super::run::FILE;
use crate::Res;
use crate::bots::slug;

const GUIDE: &str = include_str!("../../../../bots/AGENTS.md");
/// Tools that look for their own file find the same guide.
const POINTER: &str = "Read @AGENTS.md first. It explains how this bot works and how to try it.\n";

/// The line of the guide that a new bot gets with the real path.
const PATH: &str = "If `warble` isn't found, use the full path of the program.";

const PYTHON: [(&str, &str); 2] = [
    ("bot.py", include_str!("../../../../bots/new/python/bot.py")),
    ("warble.py", include_str!("../../../../bots/python/warble.py")),
];
const JAVASCRIPT: [(&str, &str); 3] = [
    ("bot.js", include_str!("../../../../bots/new/javascript/bot.js")),
    ("warble.js", include_str!("../../../../bots/javascript/warble.js")),
    ("warble.d.ts", include_str!("../../../../bots/javascript/warble.d.ts")),
];
const RUST: [(&str, &str); 4] = [
    ("src/main.rs", include_str!("../../../../bots/new/rust/main.rs")),
    ("warble-bot/Cargo.toml", include_str!("../../../../bots/rust/Cargo.toml")),
    ("warble-bot/src/lib.rs", include_str!("../../../../bots/rust/src/lib.rs")),
    ("warble-bot/src/messages.rs", include_str!("../../../../bots/rust/src/messages.rs")),
];

/// How to call this program where it isn't in the search path.
fn own_name() -> Option<String> {
    let exe = match std::env::var_os("APPIMAGE") {
        Some(p) => PathBuf::from(p),
        None => std::env::current_exe().ok()?,
    };
    // On Windows, the app itself has no console to write to. The small program beside it has.
    let exe = Some(exe.with_extension("com")).filter(|p| cfg!(windows) && p.is_file()).unwrap_or(exe);
    Some(exe.display().to_string())
}

/// Makes a bot in a folder of its own, named after it. Gives the folder.
pub fn new_bot(dir: &Path, name: &str, language: &str) -> Res<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The bot needs a name".into());
    }
    let (files, run): (&[(&str, &str)], _) = match &*language.to_lowercase() {
        "python" => (&PYTHON, "python bot.py"),
        "javascript" => (&JAVASCRIPT, "node bot.js"),
        "rust" => (&RUST, "cargo run --release --quiet"),
        _ => return Err("A new bot can be in Python, JavaScript or Rust".into()),
    };
    let slug = slug(name);
    let to = dir.join(&slug);
    if to.exists() {
        return Err(crate::Fail::Said(format!("There is a folder named {slug} already")));
    }
    let write = |path: &str, text: &str| {
        let path = to.join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(&to))?;
        std::fs::write(path, text)
    };
    for (path, text) in files {
        write(path, text)?;
    }
    if files.len() == RUST.len() {
        write("Cargo.toml", &manifest(&slug))?;
    }
    let guide = match own_name() {
        Some(n) => GUIDE.replace(PATH, &format!("If `warble` isn't found, use `{n}`.")),
        None => GUIDE.to_owned(),
    };
    write("AGENTS.md", &guide)?;
    write("CLAUDE.md", POINTER)?;
    write(".gitignore", "/data\n/target\n__pycache__/\n.venv/\nnode_modules/\n")?;
    // This goes last, because it is what makes it a bot.
    write(FILE, &about(name, run))?;
    Ok(to)
}

fn about(name: &str, run: &str) -> String {
    let name = toml::Value::from(name);
    format!("name = {name}\ndescription = \"Picks one of several things\"\nicon = \"bot\"\nrun = \"{run}\"\n")
}

fn manifest(slug: &str) -> String {
    // The name of a Rust package has only plain letters, and doesn't begin with a digit.
    let plain: String = slug.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let plain = plain.trim_matches('-');
    let name = if plain.starts_with(|c: char| c.is_ascii_alphabetic()) { plain } else { "my-bot" };
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nwarble-bot = {{ path = \"warble-bot\" }}\n\n\
         # The bot stands on its own, also inside a folder with other Rust programs.\n[workspace]\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_bot_in_every_language() {
        let dir = std::env::temp_dir().join(format!("warble-new-{}", std::process::id()));
        for l in ["Python", "JavaScript", "Rust"] {
            let to = new_bot(&dir, &format!("My \"{l}\" Bot"), l).unwrap();
            let t = super::super::read_toml(&to).unwrap();
            assert_eq!(t.name, format!("My \"{l}\" Bot"));
            let guide = std::fs::read_to_string(to.join("AGENTS.md")).unwrap();
            assert!(guide.contains("isn't found, use `") && !guide.contains(PATH));
        }
        assert!(new_bot(&dir, "my python bot", "python").unwrap_err().to_string().contains("already"));
        assert!(new_bot(&dir, "x", "cobol").is_err());
        assert!(manifest("77").contains("name = \"my-bot\""));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
