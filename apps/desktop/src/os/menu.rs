// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a Mac shows in its menu bar while Warble is in front. macOS takes ⌘Q, ⌘H, ⌘W and ⌘M from these lines, so without
//! them those keys do nothing.

use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem as Own, Submenu};

use crate::t;

/// What a line asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Line {
    NewRoom,
    Join,
    Settings,
    Keys,
    About,
    Quit,
    Report,
    /// The same as these keys in the window, together with Command: a letter, and whether Shift is held.
    Press(char, bool),
}

const LINES: [(&str, Line); 14] = [
    ("app new room", Line::NewRoom),
    ("app join", Line::Join),
    ("app settings", Line::Settings),
    ("app keys", Line::Keys),
    ("app about", Line::About),
    ("app quit", Line::Quit),
    ("app report", Line::Report),
    ("app undo", Line::Press('z', false)),
    ("app redo", Line::Press('z', true)),
    ("app cut", Line::Press('x', false)),
    ("app copy", Line::Press('c', false)),
    ("app paste", Line::Press('v', false)),
    ("app all", Line::Press('a', false)),
    ("app search", Line::Press('k', false)),
];

pub fn line(id: &str) -> Option<Line> {
    LINES.iter().find(|l| l.0 == id).map(|l| l.1)
}

fn item(id: &str, label: String, keys: &str) -> Box<dyn IsMenuItem> {
    let keys = (!keys.is_empty()).then(|| keys.parse::<Accelerator>()).and_then(Result::ok);
    Box::new(MenuItem::with_id(id, label, true, keys))
}

/// Puts the menus there. They stay as long as this does.
pub fn show() -> Menu {
    let own = |i: Own| -> Box<dyn IsMenuItem> { Box::new(i) };
    let gap = || own(Own::separator());
    let app = [
        item("app new room", t!("New room"), ""),
        item("app join", t!("Join with an invite"), ""),
        gap(),
        item("app settings", t!("Settings"), "Cmd+Comma"),
        item("app keys", t!("Keyboard shortcuts"), ""),
        item("app about", t!("About {app}", app = super::NAME), ""),
        gap(),
        own(Own::hide(Some(&t!("Hide {app}", app = super::NAME)))),
        own(Own::hide_others(Some(&t!("Hide others")))),
        own(Own::show_all(Some(&t!("Show all")))),
        gap(),
        item("app quit", t!("Quit {app}", app = super::NAME), "Cmd+KeyQ"),
    ];
    let file = [own(Own::close_window(Some(&t!("Close window"))))];
    let edit = [
        item("app undo", t!("Undo"), "Cmd+KeyZ"),
        item("app redo", t!("Redo"), "Cmd+Shift+KeyZ"),
        gap(),
        item("app cut", t!("Cut"), "Cmd+KeyX"),
        item("app copy", t!("Copy"), "Cmd+KeyC"),
        item("app paste", t!("Paste"), "Cmd+KeyV"),
        item("app all", t!("Select all"), "Cmd+KeyA"),
        gap(),
        item("app search", t!("Search"), "Cmd+KeyK"),
    ];
    let view = [own(Own::fullscreen(Some(&t!("Full screen"))))];
    let window = [own(Own::minimize(Some(&t!("Minimize")))), own(Own::zoom(Some(&t!("Zoom"))))];
    let help = [item("app report", t!("Open a report"), "")];
    let all = Menu::new();
    let add = |name: String, lines: &[Box<dyn IsMenuItem>]| {
        let m = Submenu::new(name, true);
        for l in lines {
            m.append(&**l)?;
        }
        all.append(&m)?;
        Ok::<_, tray_icon::menu::Error>(m)
    };
    let made = || {
        add(super::NAME.into(), &app)?;
        add(t!("File"), &file)?;
        add(t!("Edit"), &edit)?;
        add(t!("View"), &view)?;
        Ok::<_, tray_icon::menu::Error>((add(t!("Window"), &window)?, add(t!("Help"), &help)?))
    };
    let made = made().map_err(|e| log::warn!("the menu bar is not complete: {e}"));
    all.init_for_nsapp();
    if let Ok((window, help)) = made {
        window.set_as_windows_menu_for_nsapp();
        help.set_as_help_menu_for_nsapp();
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shortcut_can_be_read() {
        for k in ["Cmd+Comma", "Cmd+KeyQ", "Cmd+Shift+KeyZ"] {
            assert!(k.parse::<Accelerator>().is_ok(), "{k}");
        }
        assert_eq!(line("app redo"), Some(Line::Press('z', true)));
        assert_eq!(line("quit"), None);
    }
}
