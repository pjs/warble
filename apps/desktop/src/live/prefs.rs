// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What this computer remembers between starts, apart from everything that is in the encrypted database. It is only about
//! how the app looks and behaves, so it is a plain file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app::Prefs;

/// Where a window was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub maximized: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    pub prefs: Prefs,
    /// The rooms, in the order they are listed.
    pub order: Vec<String>,
    /// The chat that was open last.
    pub last: String,
    /// The windows by name.
    pub spots: BTreeMap<String, Spot>,
    pub often: Vec<String>,
    pub rail: bool,
    pub panel: f32,
    /// Your own stream is shown to you.
    pub mirror: bool,
    /// Whoever was muted when Warble ended still is when it starts, so that nobody is heard who doesn't expect it.
    pub mute: bool,
    pub deaf: bool,
    /// How see-through a pop-out is, in percent.
    pub opacity: u32,
    /// Where files were saved to.
    pub saved: BTreeMap<String, PathBuf>,
    /// The bots' folder, if it is another one than usual.
    pub bots: Option<PathBuf>,
    /// The app has said once that it keeps running after its window closes.
    pub said_hidden: bool,
    /// Warble has put itself among the programs that start with the computer.
    pub starts: bool,
    /// It was linked to other devices, and nobody has said yet whether it starts with the computer.
    pub linked: bool,
    /// The room and side room to go back to after an update, and when that was.
    pub rejoin: Option<(String, String, i64)>,
    pub talk_commands: bool,
    /// Someone is signed in here, so there has to be a database.
    pub signed: bool,
    #[serde(skip)]
    pub dirty: bool,
    /// The newest ones couldn't be read, so the ones before are the only ones for now.
    #[serde(skip)]
    before: bool,
}

const NAME: &str = "settings.json";
/// The ones before. After a power cut the newest may be empty, and these have been on the disk for longer.
const LAST: &str = "settings.last.json";

impl Kept {
    pub fn load(dir: &Path) -> Self {
        let read = |name: &str| {
            let text = std::fs::read_to_string(dir.join(name)).ok()?;
            serde_json::from_str(&text).inspect_err(|e| log::warn!("{name} can't be read: {e}")).ok()
        };
        if let Some(k) = read(NAME) {
            return k;
        }
        let last = read(LAST);
        if last.is_none() && std::fs::rename(dir.join(NAME), dir.join("settings.old.json")).is_ok() {
            log::warn!("the settings start anew");
        }
        Self { before: last.is_some(), ..last.unwrap_or_default() }
    }

    /// Writes them twice, so that the ones before don't keep either what was just taken out.
    pub fn save_both(&mut self, dir: &Path) {
        self.save(dir);
        self.save(dir);
    }

    /// Writes a new file first, so that a crash never leaves half of one behind.
    pub fn save(&mut self, dir: &Path) {
        self.dirty = false;
        while self.saved.len() > 5000 {
            self.saved.pop_first();
        }
        let temp = dir.join("settings.new.json");
        let done = serde_json::to_string_pretty(self)
            .map_err(std::io::Error::other)
            .and_then(|t| std::fs::write(&temp, t))
            .and_then(|()| {
                if !std::mem::take(&mut self.before) {
                    let _ = std::fs::rename(dir.join(NAME), dir.join(LAST));
                }
                std::fs::rename(&temp, dir.join(NAME))
            });
        if let Err(e) = done {
            log::warn!("the settings can't be kept: {e}");
        }
    }
}

/// The shortcuts keep the names the app knows them by.
pub mod keys {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::app::Prefs;

    pub fn serialize<S: Serializer>(of: &[(&'static str, String)], s: S) -> Result<S::Ok, S::Error> {
        of.iter().map(|(n, k)| (*n, k)).collect::<BTreeMap<_, _>>().serialize(s)
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Vec<(&'static str, String)>, D::Error> {
        let mut kept = BTreeMap::<String, String>::deserialize(d)?;
        Ok(Prefs::default().keys.into_iter().map(|(n, k)| (n, kept.remove(n).unwrap_or(k))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Theme;

    #[test]
    fn remembers() {
        let dir = std::env::temp_dir().join(format!("warble-prefs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Kept::load(&dir).prefs, Prefs::default());
        let mut k = Kept::default();
        k.prefs.theme = Theme::Dark;
        k.prefs.keys[0].1 = "F8".into();
        k.saved.insert("ab".into(), "/tmp/x".into());
        (k.mute, k.deaf) = (true, true);
        k.save(&dir);
        let l = Kept::load(&dir);
        assert!(l.mute && l.deaf, "nobody is heard who was muted before");
        assert_eq!(l.prefs, k.prefs);
        assert_eq!(l.saved, k.saved);
        // A file from another version may lack things or have too many.
        std::fs::write(dir.join(NAME), r#"{"prefs":{"calm":true,"keys":{"Mute":"","New":"F1"}},"later":1}"#).unwrap();
        let l = Kept::load(&dir);
        assert!(l.prefs.calm && l.prefs.echo);
        assert_eq!(l.prefs.keys.len(), 6);
        assert_eq!(l.prefs.keys[2].1, "");
        std::fs::write(dir.join(NAME), "{").unwrap();
        assert_eq!(Kept::load(&dir).prefs, Prefs::default());
        // After a power cut, the ones before are still there.
        k.save(&dir);
        k.save(&dir);
        std::fs::write(dir.join(NAME), "").unwrap();
        let mut l = Kept::load(&dir);
        assert_eq!(l.prefs, k.prefs);
        // Nor does an empty file ever take their place.
        l.save(&dir);
        std::fs::write(dir.join(NAME), "").unwrap();
        assert_eq!(Kept::load(&dir).prefs, k.prefs);
        // What is to be forgotten is in neither of them.
        k.saved.clear();
        k.save_both(&dir);
        for f in [NAME, LAST] {
            assert!(!std::fs::read_to_string(dir.join(f)).unwrap().contains("/tmp/x"), "{f}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
