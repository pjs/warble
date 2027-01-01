// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! On Wayland the desktop watches the keys. It asks once which shortcuts Warble may have, and says when one is used.

use std::sync::Arc;

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut};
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

enum Order {
    Bind(Vec<Combo>),
    /// Show the desktop's own list.
    Open,
}

pub struct Portal {
    to: mpsc::UnboundedSender<Order>,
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

/// What the desktop knows a shortcut by. A desktop keeps its first answer for each of them, so one with another key goes
/// by another name. Otherwise nobody would ever be asked about the new key.
fn id(name: &str, trigger: &str) -> String {
    let key: String = trigger.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    format!("{name}-{key}")
}

/// Which of the shortcuts a desktop means.
fn which(id: &str) -> Option<usize> {
    NAMES.iter().position(|(n, _)| id.strip_prefix(n).is_some_and(|r| r.is_empty() || r.starts_with('-')))
}

/// Writes a key the way Warble does. GNOME says `Press <Control><Shift>m`, in the language of the desktop.
fn plain(theirs: &str) -> String {
    let theirs = theirs.trim();
    let Some(at) = theirs.find('<') else { return theirs.strip_prefix("Press ").unwrap_or(theirs).to_owned() };
    let mut out = String::new();
    let mut rest = &theirs[at..];
    while let Some((m, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
        out += match m {
            "Control" | "Primary" => "Ctrl",
            m => m,
        };
        out.push('+');
        rest = after;
    }
    let mut key = rest.chars();
    match (key.next(), key.next()) {
        (Some(k), None) => out.extend(k.to_uppercase()),
        _ => out += &rest.replace('_', " "),
    }
    out
}

/// What the desktop calls the key of each shortcut that was asked for.
fn given(wanted: &[usize], got: &[Shortcut]) -> Vec<(usize, String)> {
    let key = |i: usize| got.iter().find(|s| which(s.id()) == Some(i)).map(|s| plain(s.trigger_description()));
    wanted.iter().map(|i| (*i, key(*i).unwrap_or_default())).collect()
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
                shared.let_go();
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
        // From then on, it has to know of every change, also back to the usual keys.
        if p.on && (p.may_ask || self.asked.is_some()) && self.asked.as_ref() != Some(&p.want) {
            self.asked = Some(p.want.clone());
            let _ = self.to.send(Order::Bind(p.want.clone()));
        }
    }

    pub fn ask_again(&mut self, p: &Plan) {
        self.asked = None;
        self.plan(p);
    }

    pub fn open(&self) {
        let _ = self.to.send(Order::Open);
    }
}

async fn serve(
    shared: &Shared,
    mut orders: mpsc::UnboundedReceiver<Order>,
    on: &std::sync::atomic::AtomicBool,
) -> ashpd::Result<()> {
    // The line that ashpd keeps for everybody would stop working with this thread, so this one has its own.
    let line = ashpd::zbus::Connection::session().await?;
    // A program that isn't in a sandbox says who it is, so that the desktop can remember what was allowed.
    if let Ok(id) = ashpd::AppID::try_from(app_id())
        && let Err(e) = ashpd::register_host_app_with_connection(line.clone(), id).await
    {
        log::debug!("the desktop doesn't take the app's name: {e}");
    }
    let portal = GlobalShortcuts::with_connection(line).await?;
    if portal.version() == 0 {
        return Err(ashpd::Error::PortalNotFound("org.freedesktop.portal.GlobalShortcuts".try_into()?));
    }
    let mut down = portal.receive_activated().await?.fuse();
    let mut up = portal.receive_deactivated().await?.fuse();
    let mut changes = portal.receive_shortcuts_changed().await?.fuse();
    let opens = portal.version() >= 2;
    let mut session = None;
    let mut wanted = vec![];
    let find = |id: &str| which(id).filter(|_| on.load(std::sync::atomic::Ordering::Relaxed));
    loop {
        tokio::select! {
            order = orders.recv() => {
                let want = match order {
                    None => return Ok(()),
                    Some(Order::Bind(w)) => w,
                    Some(Order::Open) => {
                        if let Some(s) = &session
                            && let Err(e) = portal.configure_shortcuts(s, None, Default::default()).await
                        {
                            log::info!("the desktop doesn't show its shortcuts: {e}");
                        }
                        continue;
                    }
                };
                if let Some(s) = session.take() {
                    shared.let_go();
                    let _ = ashpd::desktop::Session::close(&s).await;
                }
                // Controllers don't go through the desktop, and it takes no buttons of the mouse.
                wanted = want.iter().enumerate().filter(|(_, c)| c.is_set() && !c.is_controller()).map(|c| c.0).collect();
                let list: Vec<NewShortcut> = NAMES
                    .iter()
                    .zip(&want)
                    .filter_map(|((name, about), c)| {
                        let t = trigger(c)?;
                        Some(NewShortcut::new(id(name, &t), *about).preferred_trigger(t.as_str()))
                    })
                    .collect();
                let mut keys = given(&wanted, &[]);
                if !list.is_empty() {
                    let s = portal.create_session(Default::default()).await?;
                    match portal.bind_shortcuts(&s, &list, None, BindShortcutsOptions::default()).await {
                        Ok(r) => match r.response() {
                            Ok(b) => {
                                log::info!("the desktop gave Warble {} of {} shortcuts", b.shortcuts().len(), list.len());
                                keys = given(&wanted, b.shortcuts());
                            }
                            Err(e) => log::info!("the shortcuts were turned down: {e}"),
                        },
                        Err(e) => log::warn!("the desktop takes no shortcuts: {e}"),
                    }
                    session = Some(s);
                }
                shared.tell(Heard::Given { keys, opens: opens && session.is_some() });
            }
            Some(e) = changes.next() => {
                shared.tell(Heard::Given { keys: given(&wanted, e.shortcuts()), opens: opens && session.is_some() });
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

    #[test]
    fn reads_what_a_desktop_calls_a_key() {
        for (theirs, ours) in [
            ("Press <Control><Shift>m", "Ctrl+Shift+M"),
            ("Press F7", "F7"),
            ("Appuyez sur <Alt>Page_Up", "Alt+Page Up"),
            ("Ctrl+Shift+M", "Ctrl+Shift+M"),
            ("", ""),
            ("<", "<"),
        ] {
            assert_eq!(plain(theirs), ours);
        }
    }

    #[test]
    fn a_new_key_is_a_new_shortcut_for_the_desktop() {
        assert_eq!(id("push-to-talk", "CTRL+SHIFT+m"), "push-to-talk-CTRL-SHIFT-m");
        assert_ne!(id("mute", "F8"), id("mute", "F9"));
        for (i, (name, _)) in NAMES.iter().enumerate() {
            assert_eq!(which(&id(name, "ALT+Page_Up")), Some(i));
            assert_eq!(which(name), Some(i));
        }
        assert_eq!((which("mutes"), which("")), (None, None));
    }
}
