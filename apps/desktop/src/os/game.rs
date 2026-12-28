// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Whether a game fills the screen, so that notifications stay quiet.

#[cfg(target_os = "windows")]
pub fn is_game_in_front() -> bool {
    use windows::Win32::UI::Shell::{
        QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    // SAFETY: it only asks.
    let s = unsafe { SHQueryUserNotificationState() };
    s.is_ok_and(|s| [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&s))
}

/// The app in front says itself whether it is a game.
#[cfg(target_os = "macos")]
pub fn is_game_in_front() -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSString, ns_string};
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    let bundle = front.and_then(|a| a.bundleURL()).and_then(|u| NSBundle::bundleWithURL(&u));
    let kind = bundle.and_then(|b| b.objectForInfoDictionaryKey(ns_string!("LSApplicationCategoryType")));
    kind.and_then(|k| k.downcast::<NSString>().ok()).is_some_and(|k| k.to_string().contains("games"))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn is_game_in_front() -> bool {
    game_mode() || full_screen().unwrap_or(false)
}

/// Many games tell the system that they run, which also works on Wayland.
#[cfg(all(unix, not(target_os = "macos")))]
fn game_mode() -> bool {
    let ask = || -> zbus::Result<i32> {
        let bus = zbus::blocking::Connection::session()?;
        let on =
            zbus::blocking::fdo::DBusProxy::new(&bus)?.name_has_owner("com.feralinteractive.GameMode".try_into()?)?;
        if !on {
            return Ok(0);
        }
        let p = zbus::blocking::Proxy::new(
            &bus,
            "com.feralinteractive.GameMode",
            "/com/feralinteractive/GameMode",
            "com.feralinteractive.GameMode",
        )?;
        p.get_property("ClientCount")
    };
    ask().is_ok_and(|n| n > 0)
}

/// X11 says whether the window in front fills the screen.
#[cfg(all(unix, not(target_os = "macos")))]
fn full_screen() -> Option<bool> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty()) {
        return None;
    }
    let (c, screen) = x11rb::connect(None).ok()?;
    let root = c.setup().roots.get(screen)?.root;
    let atom = |n: &str| Some(c.intern_atom(false, n.as_bytes()).ok()?.reply().ok()?.atom);
    let (active, state, full) =
        (atom("_NET_ACTIVE_WINDOW")?, atom("_NET_WM_STATE")?, atom("_NET_WM_STATE_FULLSCREEN")?);
    let w = c.get_property(false, root, active, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?.value32()?.next()?;
    let s = c.get_property(false, w, state, AtomEnum::ATOM, 0, 64).ok()?.reply().ok()?;
    Some(s.value32()?.any(|a| a == full))
}
