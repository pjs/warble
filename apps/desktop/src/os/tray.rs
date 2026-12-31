// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The icon in the tray or the menu bar, and its menu.

use warble_ui::window::Waker;

use super::News;
use crate::app::App;
use crate::live::Wake;
use crate::t;

/// What the menu depends on.
#[derive(Clone, Debug, Default, PartialEq)]
struct Now {
    mute: bool,
    deaf: bool,
    sharing: bool,
    voice: bool,
    /// Where you are in voice.
    place: String,
    unread: u32,
}

impl Now {
    fn of(a: &App) -> Self {
        let room = a.voice.as_ref().and_then(|v| a.room(&v.room)).map(|r| r.name.clone());
        Self {
            mute: a.mute || a.deaf,
            deaf: a.deaf,
            sharing: a.share.is_some(),
            voice: a.voice.is_some() || a.call.is_some(),
            place: room.or_else(|| a.call.as_ref().map(|c| a.name(&c.with))).unwrap_or_default(),
            unread: a.chats.iter().map(|(id, c)| if id.starts_with('@') { c.unread } else { c.at }).sum(),
        }
    }

    fn tip(&self) -> String {
        if self.place.is_empty() { super::NAME.into() } else { t!("Warble, in {room}", room = self.place) }
    }

    /// The lines of the menu. An empty one is a line between them.
    fn lines(&self) -> Vec<(&'static str, String)> {
        let mut l = vec![
            ("open", t!("Open {app}", app = super::NAME)),
            ("", String::new()),
            ("mute", if self.mute { t!("Unmute") } else { t!("Mute") }),
            ("deafen", if self.deaf { t!("Undeafen") } else { t!("Deafen") }),
        ];
        if self.sharing {
            l.push(("unshare", t!("Stop sharing")));
        }
        if self.voice {
            l.push(("leave", t!("Leave voice")));
        }
        l.extend([("", String::new()), ("settings", t!("Settings")), ("quit", t!("Quit {app}", app = super::NAME))]);
        l
    }
}

fn news(id: &str) -> Option<News> {
    Some(match id {
        "open" => News::Open,
        "mute" => News::Mute,
        "deafen" => News::Deafen,
        "unshare" => News::StopSharing,
        "leave" => News::Leave,
        "settings" => News::Settings,
        "quit" => News::Quit,
        _ => return None,
    })
}

/// The icon, 32 pixels wide. A Mac has one of its own for its menu bar.
const TRAY: &[u8] = if super::DEV {
    include_bytes!("../../assets/app/dev/tray-32.png")
} else {
    include_bytes!("../../assets/app/tray-32.png")
};

fn pixels(png: &[u8]) -> Option<image::RgbaImage> {
    Some(image::load_from_memory(png).ok()?.to_rgba8())
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::{MenuItem, StandardItem};

    use super::{News, Now, TRAY, Wake, Waker, news, pixels};
    use crate::os::tell;

    struct Icon {
        wake: Waker<Wake>,
        now: Now,
        there: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl ksni::Tray for Icon {
        fn id(&self) -> String {
            crate::os::APP_ID.into()
        }
        fn title(&self) -> String {
            crate::os::NAME.into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let Some(i) = pixels(TRAY) else { return vec![] };
            let (width, height) = (i.width() as i32, i.height() as i32);
            let data = i.pixels().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
            vec![ksni::Icon { width, height, data }]
        }
        fn status(&self) -> ksni::Status {
            if self.now.unread > 0 { ksni::Status::NeedsAttention } else { ksni::Status::Active }
        }
        fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icon_pixmap()
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip { title: self.now.tip(), ..ksni::ToolTip::default() }
        }
        fn activate(&mut self, _: i32, _: i32, token: Option<String>) {
            token.into_iter().for_each(|t| tell(&self.wake, News::Token(t)));
            tell(&self.wake, News::Open);
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let line = |(id, label): (&'static str, String)| {
                if id.is_empty() {
                    return MenuItem::Separator;
                }
                let activate = Box::new(move |t: &mut Self, token: Option<String>| {
                    if let Some(n) = news(id) {
                        token.into_iter().for_each(|k| tell(&t.wake, News::Token(k)));
                        tell(&t.wake, n);
                    }
                });
                StandardItem { label, activate, ..StandardItem::default() }.into()
            };
            self.now.lines().into_iter().map(line).collect()
        }
        fn tray_available(&self) {
            self.there.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        fn tray_unavailable(&self, _: ksni::Error) -> bool {
            self.there.store(false, std::sync::atomic::Ordering::Relaxed);
            // It comes back when the desktop has a tray again.
            true
        }
    }

    pub struct Tray {
        h: Handle<Icon>,
        now: Now,
        there: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl Tray {
        pub fn start(wake: Waker<Wake>) -> Option<Self> {
            // Only a desktop without a tray says so. One that has a tray stays silent.
            let there = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let icon = Icon { wake, now: Now::default(), there: there.clone() };
            // A desktop without a tray, such as plain GNOME, may get one later.
            let h = icon.assume_sni_available(true).spawn();
            let h = h.map_err(|e| log::info!("this desktop has no tray: {e}")).ok()?;
            Some(Self { h, now: Now::default(), there })
        }

        pub fn show(&mut self, a: &crate::app::App) {
            let now = Now::of(a);
            if now != self.now {
                self.now = now.clone();
                self.h.update(move |i| i.now = now);
            }
        }

        pub fn is_there(&self) -> bool {
            self.there.load(std::sync::atomic::Ordering::Relaxed)
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod sys {
    use std::sync::Arc;

    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::{News, Now, TRAY, Wake, Waker, news, pixels};
    use crate::os::tell;

    pub struct Tray {
        icon: TrayIcon,
        now: Now,
    }

    fn menu(now: &Now) -> Menu {
        let m = Menu::new();
        for (id, label) in now.lines() {
            let done = if id.is_empty() {
                m.append(&PredefinedMenuItem::separator())
            } else {
                m.append(&MenuItem::with_id(id, label, true, None))
            };
            if let Err(e) = done {
                log::warn!("a line of the tray's menu is missing: {e}");
            }
        }
        m
    }

    impl Tray {
        pub fn start(wake: Waker<Wake>) -> Option<Self> {
            let mac = cfg!(target_os = "macos");
            let png: &[u8] = if mac { include_bytes!("../../assets/app/menu-bar.png") } else { TRAY };
            let i = pixels(png)?;
            let (w, h) = i.dimensions();
            let to = wake.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
                let n = news(&e.id.0);
                #[cfg(target_os = "macos")]
                let n = n.or_else(|| crate::os::menu::line(&e.id.0).map(News::Menu));
                if let Some(n) = n {
                    tell(&to, n);
                }
            })));
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e
                    && !cfg!(target_os = "macos")
                {
                    tell(&wake, News::Open);
                }
            }));
            let now = Now::default();
            let picture = Icon::from_rgba(i.into_raw(), w, h).ok()?;
            let icon = TrayIconBuilder::new();
            #[cfg(target_os = "macos")]
            let icon = icon.with_icon_templated(picture);
            #[cfg(target_os = "windows")]
            let icon = icon.with_icon(picture);
            let icon = icon
                .with_tooltip(now.tip())
                .with_menu(Box::new(menu(&now)))
                .with_menu_on_left_click(mac)
                .build()
                .map_err(|e| log::warn!("there is no tray icon: {e}"))
                .ok()?;
            Some(Self { icon, now })
        }

        pub fn show(&mut self, a: &crate::app::App) {
            let now = Now::of(a);
            if now != self.now {
                self.icon.set_menu(Some(Box::new(menu(&now))));
                let _ = self.icon.set_tooltip(Some(now.tip()));
                self.now = now;
            }
        }

        pub fn is_there(&self) -> bool {
            true
        }
    }
}

pub use sys::Tray;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_fits_what_happens() {
        let ids = |n: &Now| n.lines().iter().map(|l| l.0).collect::<Vec<_>>();
        assert_eq!(ids(&Now::default()), ["open", "", "mute", "deafen", "", "settings", "quit"]);
        let n = Now { sharing: true, voice: true, place: "Night Owls".into(), ..Now::default() };
        assert!(ids(&n).contains(&"leave") && ids(&n).contains(&"unshare"));
        assert_eq!(n.tip(), "Warble, in Night Owls");
        for (id, _) in n.lines().iter().filter(|l| !l.0.is_empty()) {
            assert!(news(id).is_some(), "{id}");
        }
    }
}
