// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What there is to share on this computer, and how a share of it begins.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::picture::Slot;
use crate::share::{Curtain, Line, News, Quality, Share};
use crate::{Res, Shot, sys};

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Kind {
    Game,
    #[default]
    Window,
    Screen,
}

/// A game, a window or a screen that can be shared.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// Names it until it closes.
    pub id: String,
    pub kind: Kind,
    /// Empty for a screen.
    pub title: String,
    /// The program it belongs to.
    pub app: String,
    pub size: (u32, u32),
    /// What it shows now, small.
    pub still: Option<Shot>,
}

/// How large a still is at most.
pub(crate) const STILL: (u32, u32) = (480, 270);

/// The id for whatever the system lets someone pick.
pub const PICK: &str = "pick";

/// Whether the system shows its own list and tells no app what there is.
pub fn system_picks() -> bool {
    sys::system_picks()
}

/// Everything there is to share, with the games first. It takes a moment.
pub fn list() -> Res<Vec<Found>> {
    let mut all = sys::list()?;
    all.sort_by_key(|f| f.kind);
    Ok(all)
}

/// Whether the sound of what is shared can go along without the voices of the call.
pub fn shares_sound() -> bool {
    sys::shares_sound()
}

pub struct What<'a> {
    pub id: &'a str,
    pub kind: Kind,
    pub quality: Quality,
    pub sound: bool,
    /// Whether the mouse pointer is in the picture.
    pub cursor: bool,
    /// Keeps what nobody else may see out of it, from the first picture on.
    pub curtain: &'a Curtain,
}

/// Whether this computer lets Warble see the screen. Asks for it where the system wants to be asked.
pub fn allowed() -> bool {
    sys::allowed()
}

impl Share {
    /// Shares something from the list. It waits while the system lets the person pick.
    pub fn start(w: What, line: Arc<dyn Line>, sound: Arc<dyn warble_voice::Line>, news: Sender<News>) -> Res<Self> {
        let slot = Arc::new(Slot::default());
        let mut share = Self::new(slot.clone(), w.kind == Kind::Game, w.quality, w.curtain.clone(), line, news)?;
        share.set(w.quality, w.sound);
        let hear = share.hear(sound);
        share.keep(sys::start(&w, slot, hear)?);
        Ok(share)
    }
}

/// Whether a program is likely to be a game, from where it is installed.
pub(crate) fn is_game_path(path: &str) -> bool {
    let p = path.to_lowercase().replace('\\', "/");
    let homes = [
        "/steamapps/common/",
        "/epic games/",
        "/gog games/",
        "/gog galaxy/games/",
        "/riot games/",
        "/battle.net/",
        "/ubisoft game launcher/games/",
        "/ea games/",
        "/origin games/",
        "/xboxgames/",
        "/itch/apps/",
        "/.minecraft/",
        "/games/",
    ];
    let tools = ["steamwebhelper", "epicgameslauncher", "galaxyclient", "riotclient", "battle.net.exe", "launcher"];
    homes.iter().any(|h| p.contains(h)) && !tools.iter().any(|t| p.rsplit('/').next().is_some_and(|f| f.contains(t)))
}

/// Programs that fill the screen without being a game.
pub(crate) fn fills_screens(app: &str) -> bool {
    let a = app.to_lowercase();
    let others = [
        "firefox",
        "chrom",
        "brave",
        "edge",
        "opera",
        "vivaldi",
        "safari",
        "vlc",
        "mpv",
        "totem",
        "celluloid",
        "kodi",
        "plex",
        "spotify",
        "code",
        "explorer",
        "obs",
        "teams",
        "zoom",
        "powerpnt",
        "soffice",
        "terminal",
        "remmina",
        "mstsc",
        "photos",
        "video.ui",
        "warble",
    ];
    others.iter().any(|o| a.contains(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_live_in_known_places() {
        assert!(is_game_path(r"C:\Program Files (x86)\Steam\steamapps\common\Hollow Crown\crown.exe"));
        assert!(is_game_path("/home/carol/.local/share/Steam/steamapps/common/Hollow Crown/crown.x86_64"));
        assert!(!is_game_path(r"C:\Program Files\Epic Games\Launcher\Portal\Binaries\EpicGamesLauncher.exe"));
        assert!(!is_game_path("/usr/bin/gedit"));
    }
}
