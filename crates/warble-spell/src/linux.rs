// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The Hunspell dictionaries that are installed. Warble brings an English one, in case there is none.

use std::path::{Path, PathBuf};

use spellbook::Dictionary;

const ENGLISH: (&str, &str) = (include_str!("../english/en_US.aff"), include_str!("../english/en_US.dic"));

pub struct Sys {
    all: Vec<Dictionary>,
    /// The file with the words someone added, and those words.
    own: PathBuf,
    words: Vec<String>,
}

/// The folders that Linux systems keep dictionaries in.
fn folders() -> Vec<PathBuf> {
    let var = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty());
    let mut out: Vec<PathBuf> = var("DICPATH").iter().flat_map(std::env::split_paths).collect();
    let home =
        var("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(var("HOME")?).join(".local/share")));
    let all = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for d in home.into_iter().chain(std::env::split_paths(&all)).chain(["/usr/share".into()]) {
        out.extend(["hunspell", "myspell", "myspell/dicts"].map(|s| d.join(s)));
    }
    out
}

/// The dictionary for a language such as `de-AT`. One for another country is better than none.
fn find(language: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let name = language.replace('-', "_");
    let short = name.split('_').next().unwrap_or_default();
    let there = |n: &str| {
        let at = |f: &PathBuf| f.join(format!("{n}.dic"));
        folders.iter().map(at).find(|p| p.is_file() && p.with_extension("aff").is_file())
    };
    let any = || {
        let mut all: Vec<PathBuf> = vec![];
        for f in folders {
            let files = std::fs::read_dir(f).into_iter().flatten().flatten().map(|f| f.path());
            all.extend(files.filter(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                let rest = name.strip_prefix(short).and_then(|r| r.strip_suffix(".dic"));
                rest.is_some_and(|r| r.starts_with('_')) && p.with_extension("aff").is_file()
            }));
        }
        // The country that a language is named after comes first, as in `de_DE`.
        let own = format!("{short}_{}", short.to_uppercase());
        all.sort_by_key(|p| (!p.file_stem().is_some_and(|s| s.to_string_lossy() == own), p.clone()));
        all.into_iter().next()
    };
    there(&name).or_else(|| there(short)).or_else(any)
}

/// Older dictionaries aren't in Unicode. The first of their two files says what they are in.
fn read(dic: &Path) -> Result<Dictionary, String> {
    let get = |p: &Path| std::fs::read(p).map_err(|e| e.to_string());
    let (aff, dic) = (get(&dic.with_extension("aff"))?, get(dic)?);
    let set = aff.split(|b| *b == b'\n').find_map(|l| l.strip_prefix(b"SET "));
    let set = String::from_utf8_lossy(set.unwrap_or(b"ISO8859-1")).trim().to_lowercase();
    let set = set.strip_prefix("microsoft-").unwrap_or(&set);
    let code = encoding_rs::Encoding::for_label(set.as_bytes()).ok_or_else(|| format!("nobody knows {set}"))?;
    let (aff, dic) = (code.decode(&aff).0, code.decode(&dic).0);
    Dictionary::new(&aff, &dic).map_err(|e| e.to_string())
}

fn dictionaries(languages: &[String], folders: &[PathBuf]) -> Vec<Dictionary> {
    let mut out = vec![];
    let mut seen = vec![];
    for l in languages {
        let english = l.split(['-', '_']).next().is_some_and(|l| l.eq_ignore_ascii_case("en"));
        let Some(p) = find(l, folders) else {
            if english && !seen.contains(&PathBuf::new()) {
                seen.push(PathBuf::new());
                out.extend(Dictionary::new(ENGLISH.0, ENGLISH.1).ok());
            }
            continue;
        };
        if seen.contains(&p) {
            continue;
        }
        match read(&p) {
            Ok(d) => out.push(d),
            Err(e) => log::warn!("the dictionary {} can't be used: {e}", p.display()),
        }
        seen.push(p);
    }
    out
}

impl Sys {
    pub fn open(own: PathBuf) -> Self {
        let mut languages: Vec<String> =
            sys_locale::get_locales().filter(|l| !matches!(l.as_str(), "C" | "POSIX" | "")).collect();
        if languages.is_empty() {
            languages.push("en-US".into());
        }
        Self::with(own, &languages, &folders())
    }

    fn with(own: PathBuf, languages: &[String], folders: &[PathBuf]) -> Self {
        let words = std::fs::read_to_string(&own).unwrap_or_default().lines().map(str::to_owned).collect();
        Self { all: dictionaries(languages, folders), own, words }
    }
}

impl super::Checks for Sys {
    fn is_right(&self, word: &str) -> bool {
        self.all.is_empty()
            || self.all.iter().any(|d| d.check(word))
            || self.words.iter().any(|w| w.to_lowercase() == word.to_lowercase())
    }

    fn hints(&self, word: &str) -> Vec<String> {
        let mut out = vec![];
        for d in &self.all {
            let mut some = vec![];
            d.suggest(word, &mut some);
            out.extend(some);
        }
        out
    }

    fn add(&mut self, word: &str) {
        self.words.push(word.to_owned());
        if let Err(e) = std::fs::write(&self.own, self.words.join("\n") + "\n") {
            log::warn!("a word can't be kept: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Checks, check};

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("warble-spell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn english_comes_along() {
        let d = temp("en");
        let mut s = Sys::with(d.join("words"), &["en-GB".into()], &[]);
        for w in ["friend", "Friends", "don't", "voice"] {
            assert!(s.is_right(w), "{w}");
        }
        let c = check(&s, "freind".into());
        assert!(c.wrong.unwrap().contains(&"friend".to_owned()));
        assert!(check(&s, "don’t".into()).wrong.is_none());
        assert!(check(&s, "dont’t".into()).wrong.unwrap().iter().all(|h| !h.contains('\'')));
        // A word that was added stays, also the next time.
        assert!(!s.is_right("glorp"));
        s.add("Glorp");
        assert!(s.is_right("glorp"));
        assert!(Sys::with(d.join("words"), &["en-US".into()], &[]).is_right("Glorp"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn finds_what_is_installed() {
        let d = temp("find");
        for n in ["de_DE", "de_AT", "fr"] {
            std::fs::write(d.join(format!("{n}.aff")), "SET ISO8859-1\nTRY abc\n").unwrap();
            // An ä in Latin-1, which isn't Unicode.
            std::fs::write(d.join(format!("{n}.dic")), b"2\nK\xe4se\nBrot\n").unwrap();
        }
        let f = [d.clone()];
        let name = |l: &str| find(l, &f).map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(name("de-AT").as_deref(), Some("de_AT.dic"));
        assert_eq!(name("de-CH").as_deref(), Some("de_DE.dic"));
        assert_eq!(name("fr-CA").as_deref(), Some("fr.dic"));
        assert_eq!(name("es-ES"), None);
        let s = Sys::with(d.join("words"), &["de-CH".into()], &f);
        assert!(s.is_right("Käse") && !s.is_right("Kase"));
        // Without a dictionary for any of someone's languages, nothing is wrong.
        assert!(Sys::with(d.join("words"), &["es-ES".into()], &f).is_right("queso"));
        std::fs::remove_dir_all(d).unwrap();
    }
}
