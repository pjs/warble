// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! On Wayland the desktop watches the keys. It asks once which shortcuts Warble may have, and says when one is used.

use std::sync::Arc;

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use futures_util::StreamExt as _;
use tokio::sync::mpsc;

use crate::Combo;
use crate::keys::{Heard, Plan, Shared};

/// What the desktop calls the shortcuts, and what people read there.
const NAMES: [(&str, &str); 4] = [
    ("push-to-talk", "Push to talk"),
    ("talk-to-the-room", "Talk to the room"),
    ("mute", "Mute"),
    ("deafen", "Deafen"),
];

pub struct Portal {
    to: mpsc::UnboundedSender<Vec<Combo>>,
    asked: Option<Vec<Combo>>,
    on: Arc<std::sync::atomic::AtomicBool>,
}

/// Writes a shortcut the way desktops do. They take no mouse or controller buttons.
fn trigger(c: &Combo) -> Option<String> {
    let mut chars = c.key.chars();
    let key = match (chars.next(), chars.next()) {
        (Some(k), None) if k.is_ascii_alphanumeric() => k.to_lowercase().to_string(),
        (Some('F'), Some(n)) if n.is_ascii_digit() => c.key.clone(),
        _ => match &*c.key {
            "Space" => "space".into(),
            "Page Up" => "Page_Up".into(),
            "Page Down" => "Page_Down".into(),
            "Right Ctrl" => "Control_R".into(),
            "Left Ctrl" => "Control_L".into(),
            "Right Alt" => "Alt_R".into(),
            "Caps Lock" => "Caps_Lock".into(),
            k @ ("Up" | "Down" | "Left" | "Right" | "Home" | "End" | "Insert" | "Delete" | "Pause") => (*k).into(),
            _ => return None,
        },
    };
    let mods = [(c.ctrl, "CTRL+"), (c.alt, "ALT+"), (c.shift, "SHIFT+")];
    Some(mods.iter().filter(|m| m.0).map(|m| m.1).collect::<String>() + &key)
}

impl Portal {
    pub fn start(shared: Arc<Shared>) -> Self {
        let (to, orders) = mpsc::unbounded_channel();
        let on = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let counts = on.clone();
        let run = move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(r) => r,
                Err(e) => return log::warn!("no shortcuts outside of the window: {e}"),
            };
            if let Err(e) = rt.block_on(serve(&shared, orders, &counts)) {
                log::info!("this desktop gives apps no shortcuts: {e}");
                shared.tell(Heard::Nothing);
            }
        };
        if let Err(e) = std::thread::Builder::new().name("shortcuts".into()).spawn(run) {
            log::warn!("no shortcuts outside of the window: {e}");
        }
        Self { to, asked: None, on }
    }

    pub fn plan(&mut self, p: &Plan) {
        self.on.store(p.on, std::sync::atomic::Ordering::Relaxed);
        // The desktop shows a window of its own the first time, so this waits until someone is in voice and wants it.
        if p.on && p.may_ask && self.asked.as_ref() != Some(&p.want) {
            self.asked = Some(p.want.clone());
            let _ = self.to.send(p.want.clone());
        }
    }
}

async fn serve(
    shared: &Shared,
    mut orders: mpsc::UnboundedReceiver<Vec<Combo>>,
    on: &std::sync::atomic::AtomicBool,
) -> ashpd::Result<()> {
    // A program that isn't in a sandbox says who it is, so that the desktop can remember what was allowed.
    if let Ok(id) = ashpd::AppID::try_from(app_id())
        && let Err(e) = ashpd::register_host_app(id).await
    {
        log::debug!("the desktop doesn't take the app's name: {e}");
    }
    let portal = GlobalShortcuts::new().await?;
    if portal.version() == 0 {
        return Err(ashpd::Error::PortalNotFound("org.freedesktop.portal.GlobalShortcuts".try_into()?));
    }
    let mut down = portal.receive_activated().await?.fuse();
    let mut up = portal.receive_deactivated().await?.fuse();
    let mut session = None;
    let find =
        |id: &str| NAMES.iter().position(|n| n.0 == id).filter(|_| on.load(std::sync::atomic::Ordering::Relaxed));
    loop {
        tokio::select! {
            want = orders.recv() => {
                let Some(want) = want else { return Ok(()) };
                if let Some(s) = session.take() {
                    let _ = ashpd::desktop::Session::close(&s).await;
                }
                let s = portal.create_session(Default::default()).await?;
                let list: Vec<NewShortcut> = NAMES
                    .iter()
                    .zip(&want)
                    .filter(|(_, c)| c.is_set())
                    .map(|((id, name), c)| {
                        let t = trigger(c);
                        NewShortcut::new(*id, *name).preferred_trigger(t.as_deref())
                    })
                    .collect();
                match portal.bind_shortcuts(&s, &list, None, BindShortcutsOptions::default()).await {
                    Ok(r) => match r.response() {
                        Ok(b) => log::info!("the desktop gave Warble {} shortcuts", b.shortcuts().len()),
                        Err(e) => log::info!("the shortcuts were turned down: {e}"),
                    },
                    Err(e) => log::warn!("the desktop takes no shortcuts: {e}"),
                }
                session = Some(s);
            }
            Some(e) = down.next() => if let Some(i) = find(e.shortcut_id()) { shared.shortcut(i, true) },
            Some(e) = up.next() => if let Some(i) = find(e.shortcut_id()) { shared.shortcut(i, false) },
        }
    }
}

fn app_id() -> &'static str {
    if option_env!("WARBLE_CHANNEL").is_some_and(|c| c.eq_ignore_ascii_case("dev")) {
        "io.github.pjs.warble.dev"
    } else {
        "io.github.pjs.warble"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers() {
        for (c, t) in [
            ("Ctrl+Shift+M", Some("CTRL+SHIFT+m")),
            ("F5", Some("F5")),
            ("Alt+Page Up", Some("ALT+Page_Up")),
            ("Mouse 4", None),
        ] {
            assert_eq!(trigger(&Combo::read(c)).as_deref(), t);
        }
    }
}
