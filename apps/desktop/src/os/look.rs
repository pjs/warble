// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How a Linux desktop is set: whether it is dark or without animations, and where the buttons of a window are. Only the desktop portal knows,
//! which works the same way on all of them.

use warble_ui::window::Waker;
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{OwnedValue, Value};

use super::{News, tell};
use crate::live::Wake;
use crate::model::Buttons;

const TO: &str = "org.freedesktop.portal.Desktop";
const AT: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const DARK: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");
/// The first is for every desktop, but it is new. GNOME and others have had the second one for long.
const CALM: [(&str, &str); 2] =
    [("org.freedesktop.appearance", "reduced-motion"), ("org.gnome.desktop.interface", "enable-animations")];
const BUTTONS: (&str, &str) = ("org.gnome.desktop.wm.preferences", "button-layout");

/// Tells how the desktop is set now, and again whenever that changes.
pub fn watch(wake: Waker<Wake>) {
    let _ = std::thread::Builder::new().name("look".into()).spawn(move || {
        if let Err(e) = follow(&wake) {
            log::info!("this desktop doesn't say how it is set: {e}");
        }
    });
}

/// How it is set right now.
pub fn is_dark() -> bool {
    Connection::session().and_then(|bus| ask(&bus, DARK)).is_ok_and(|v| dark(&v))
}

/// Whether the windows of this desktop go by that setting. On others it can be there as well, but it means nothing.
fn has_buttons() -> bool {
    let is = |d: &str| d.eq_ignore_ascii_case("GNOME") || d.eq_ignore_ascii_case("Pantheon");
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(is))
}

fn ask(bus: &Connection, what: (&str, &str)) -> zbus::Result<Value<'static>> {
    let ask = |how: &str| bus.call_method(Some(TO), AT, Some(SETTINGS), how, &what);
    // Older portals only know the second one.
    let m = ask("ReadOne").or_else(|_| ask("Read"))?;
    Ok(m.body().deserialize::<OwnedValue>()?.into())
}

fn follow(wake: &Waker<Wake>) -> zbus::Result<()> {
    let bus = Connection::session()?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(SETTINGS)?
        .member("SettingChanged")?
        .path(AT)?
        .build();
    // Listens before it asks, so that no change is missed in between.
    let changes = MessageIterator::for_match_rule(rule, &bus, Some(8))?;
    match ask(&bus, DARK) {
        Ok(v) => tell(wake, News::Dark(dark(&v))),
        Err(e) => log::info!("this desktop doesn't say whether it is dark: {e}"),
    }
    let mut still = CALM.map(|what| ask(&bus, what).is_ok_and(|v| calm(&v)));
    tell(wake, News::Calm(still.contains(&true)));
    let has_buttons = has_buttons();
    let place = |v: &Value<'_>| {
        if let Some(b) = buttons(v).filter(|_| has_buttons) {
            tell(wake, News::Buttons(b));
        }
    };
    if let Ok(v) = ask(&bus, BUTTONS) {
        place(&v);
    }
    for m in changes.flatten() {
        let body = m.body();
        let Ok((space, key, v)) = body.deserialize::<(&str, &str, Value<'_>)>() else { continue };
        if (space, key) == DARK {
            tell(wake, News::Dark(dark(&v)));
        } else if (space, key) == BUTTONS {
            place(&v);
        } else if let Some(i) = CALM.iter().position(|c| *c == (space, key)) {
            still[i] = calm(&v);
            tell(wake, News::Calm(still.contains(&true)));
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

/// 1 is less motion. The older setting is the other way around: whether there are animations.
fn calm(v: &Value<'_>) -> bool {
    match v {
        Value::Value(v) => calm(v),
        Value::U32(n) => *n == 1,
        Value::Bool(moves) => !moves,
        _ => false,
    }
}

fn buttons(v: &Value<'_>) -> Option<Buttons> {
    match v {
        Value::Value(v) => buttons(v),
        Value::Str(s) => Some(Buttons::read(s)),
        _ => None,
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

        assert!(calm(&Value::U32(1)) && calm(&Value::Value(Box::new(Value::Bool(false)))));
        assert!(!calm(&Value::U32(0)) && !calm(&Value::Bool(true)) && !calm(&Value::from("1")));

        use crate::model::Button::{Close, Maximize, Minimize};
        let read = |s: &'static str| buttons(&Value::Value(Box::new(Value::from(s)))).unwrap();
        assert_eq!(read(":minimize,maximize,close"), Buttons::default());
        assert_eq!(read("appmenu:close"), Buttons(vec![], vec![Close]));
        assert_eq!(read("close, minimize:icon,maximize"), Buttons(vec![Close, Minimize], vec![Maximize]));
        assert_eq!(read("close"), Buttons(vec![Close], vec![]));
        assert_eq!(read(""), Buttons(vec![], vec![]));
        assert_eq!(buttons(&Value::U32(1)), None);
    }
}
