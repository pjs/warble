// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeps the player of a site where its place in the chat is.

use raw_window_handle::RawWindowHandle;
use warble_embed::{News, Place, Player, Video};
use warble_ui::Hole;

use super::{Live, Wake};
use crate::app::{App, View};
use crate::t;

/// How round the corners of a card are.
const ROUND: f32 = 12.0;

/// The video that plays in the chat.
pub struct Playing {
    pub video: Video,
    /// The link it is from.
    pub link: String,
    pub player: Option<Player>,
}

impl Live {
    /// Whether what happens in the main window can be seen by whoever sits in front of it.
    pub fn in_front(&self) -> bool {
        // On Windows, the player takes the keyboard away from the window that it is in.
        self.focused.contains("main") || self.tube_types
    }

    /// The video ends when its chat, its message or the window is gone.
    pub fn end_tube(&mut self, a: &mut App) {
        a.tube.take_if(|t| {
            let there = a.chats.get(&t.chat).is_some_and(|c| c.msg(&t.key.0).is_some());
            a.cur != t.chat || a.view != View::App || a.hidden || !a.prefs.embeds || !there
        });
        if a.tube.is_none() && self.tube.take().is_some() {
            self.tube_types = false;
        }
    }

    pub fn place_tube(&mut self, a: &App, on: RawWindowHandle, hole: Option<&Hole>, scale: f32) {
        let Some(t) = &mut self.tube else { return };
        let Some(h) = hole else {
            if let Some(p) = &t.player {
                p.place(None);
            }
            return;
        };
        let p = match &mut t.player {
            Some(p) => p,
            none => {
                let wake = self.wake.clone();
                let tell = move |n| wake.wake(Wake::Tube(n));
                match Player::open(on, &t.video, &self.dir.join("player"), tell) {
                    Ok(p) => none.insert(p),
                    Err(e) => {
                        log::warn!("no player: {e}");
                        return self.wake.wake(Wake::Tube(News::Gone));
                    }
                }
            }
        };
        let area = |r: &warble_ui::Rect| [r.x, r.y, r.w, r.h].map(|v| v * scale);
        let full = a.tube.as_ref().is_some_and(|t| t.full);
        p.place(Some(&Place {
            rect: area(&h.rect),
            seen: area(&h.seen),
            under: h.under.iter().map(area).collect(),
            round: if full { 0.0 } else { ROUND * scale },
        }));
    }

    /// Someone clicked next to the player.
    pub fn leave_tube(&mut self) {
        if std::mem::take(&mut self.tube_types)
            && let Some(p) = self.tube.as_ref().and_then(|t| t.player.as_ref())
        {
            p.let_go();
        }
    }

    pub fn on_tube(&mut self, a: &mut App, n: News) {
        let Some(t) = &mut a.tube else { return };
        match n {
            News::Ready => t.ready = true,
            News::Full(on) => t.full = on,
            News::Focus(on) => self.tube_types = on,
            News::Shortcut(k, shift) => {
                self.leave_tube();
                a.asks.push(warble_ui::Ask::Press(warble_ui::Press {
                    key: warble_ui::Key::Char(k.to_string()),
                    plain: Some(k),
                    mods: warble_ui::Mods { ctrl: true, shift, ..Default::default() },
                    repeat: false,
                    text: None,
                }));
            }
            News::Open(link) => a.asks.push(warble_ui::Ask::Open(link)),
            News::Gone => {
                a.tube = None;
                let Some(t) = self.tube.take() else { return };
                let toast = a.toast(t!("The video can’t be played here"));
                toast.icon = Some("circle-alert");
                let b = crate::app::act(move |a: &mut App, c| a.browse(c, &t.link));
                toast.button = Some((t!("Open in your browser"), b));
            }
        }
    }
}
