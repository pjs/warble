// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Whether a Linux desktop is set to dark. Only the desktop portal knows, which works the same way on all of them.

use warble_ui::window::Waker;
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{OwnedValue, Value};

use super::{News, tell};
use crate::live::Wake;

const TO: &str = "org.freedesktop.portal.Desktop";
const AT: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const SPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// Tells how the desktop is set now, and again whenever that changes.
pub fn watch(wake: Waker<Wake>) {
    let _ = std::thread::Builder::new().name("look".into()).spawn(move || {
        if let Err(e) = follow(&wake) {
            log::info!("this desktop doesn't say whether it is dark: {e}");
        }
    });
}

/// How it is set right now.
pub fn is_dark() -> bool {
    Connection::session().and_then(|bus| ask(&bus)).unwrap_or(false)
}

fn ask(bus: &Connection) -> zbus::Result<bool> {
    let ask = |how: &str| bus.call_method(Some(TO), AT, Some(SETTINGS), how, &(SPACE, KEY));
    // Older portals only know the second one.
    let m = ask("ReadOne").or_else(|_| ask("Read"))?;
    Ok(dark(&m.body().deserialize::<OwnedValue>()?.into()))
}

fn follow(wake: &Waker<Wake>) -> zbus::Result<()> {
    let bus = Connection::session()?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(SETTINGS)?
        .member("SettingChanged")?
        .path(AT)?
        .arg(0, SPACE)?
        .build();
    // Listens before it asks, so that no change is missed in between.
    let changes = MessageIterator::for_match_rule(rule, &bus, Some(8))?;
    match ask(&bus) {
        Ok(yes) => tell(wake, News::Dark(yes)),
        Err(e) => log::info!("this desktop doesn't say whether it is dark: {e}"),
    }
    for m in changes.flatten() {
        let body = m.body();
        let Ok((_, key, v)) = body.deserialize::<(&str, &str, Value<'_>)>() else { continue };
        if key == KEY {
            tell(wake, News::Dark(dark(&v)));
        }
    }
    Ok(())
}

/// 1 is dark, 2 is light, and 0 is no wish. Some portals wrap the number twice.
fn dark(v: &Value<'_>) -> bool {
    match v {
        Value::Value(v) => dark(v),
        Value::U32(n) => *n == 1,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_portal_says() {
        assert!(dark(&Value::U32(1)));
        assert!(!dark(&Value::U32(0)) && !dark(&Value::U32(2)) && !dark(&Value::from("1")));
        assert!(dark(&Value::Value(Box::new(Value::Value(Box::new(Value::U32(1)))))));
    }
}
