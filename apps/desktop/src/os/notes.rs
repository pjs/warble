// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Notifications.

use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use warble_ui::style::Family;
use warble_ui::svg::Svgs;
use warble_ui::text::{Face, Fit, Run};
use warble_ui::window::Waker;
use warble_ui::{Color, Picture, Text};

use super::{News, tell};
use crate::app::App;
use crate::live::Wake;
use crate::model::{Art, Id};
use crate::t;
use crate::view::art::initial;

/// What a notification says.
#[derive(Clone, Default)]
pub struct Note {
    /// A new one with the same id takes the place of the old one.
    pub id: String,
    pub title: String,
    pub text: String,
    /// The chat that opens on a click.
    pub chat: Option<Id>,
    /// The message to answer or jump to.
    pub msg: Option<String>,
    pub face: Look,
}

/// How someone looks in the round place for their picture.
#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "macOS shows the app's own icon"))]
#[derive(Clone, Default)]
pub struct Look {
    art: Art,
    /// What stands there without a picture.
    letter: String,
    /// The colour behind it.
    color: String,
}

impl Look {
    pub fn of(a: &App, who: &str, room: &str) -> Self {
        let letter = initial(&a.name_in(who, room));
        Self { art: a.art_in(who, room).clone(), letter, color: a.person(who).color.clone() }
    }

    /// The picture as a small file.
    #[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "macOS shows the app's own icon"))]
    fn png(&self) -> Option<Vec<u8>> {
        let i = match &self.art {
            Art::Picture(p) => match p.at(0.0).0 {
                Picture::Pixels { width, height, data, .. } => {
                    let all = image::RgbaImage::from_raw(*width, *height, data.to_vec())?;
                    image::imageops::resize(&all, FACE, FACE, image::imageops::FilterType::Triangle)
                }
                Picture::Svg(s) => {
                    let r = Svgs::default().draw(s, FACE, FACE)?;
                    let mut i = image::RgbaImage::from_raw(r.width, r.height, r.data)?;
                    // Such a picture fills all of it, and only its rim could let something through.
                    i.pixels_mut().for_each(|p| p.0[3] = 255);
                    i
                }
                Picture::Moving(_) => return None,
            },
            _ => self.draw_letter()?,
        };
        let mut out = std::io::Cursor::new(vec![]);
        i.write_to(&mut out, image::ImageFormat::Png).ok()?;
        Some(out.into_inner())
    }

    /// The same as in the window: a dark tone of the colour on the colour itself.
    #[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "macOS shows the app's own icon"))]
    fn draw_letter(&self) -> Option<image::RgbaImage> {
        let back = Color::from_hex(self.color.trim_start_matches('#'))?;
        let ink = back.mix(0.26, Color::from_u8(28, 27, 24, 255), 0.74);
        let size = FACE as f32;
        let face = Face {
            family: Family::Sans,
            size: size * 0.44,
            weight: 500,
            italic: false,
            line: size,
            spacing: 0.0,
            tabular: false,
            color: ink,
            underline: false,
            strike: false,
        };
        // Warble's own letters are there at once. The system's have to be looked for.
        let mut text = Text::new(!self.letter.is_ascii());
        let set = text.layout(&[Run { text: self.letter.as_str().into(), face, node: 0, space: None }], Fit::default());
        let line = set.lines.first()?;
        let mut i = image::RgbaImage::from_pixel(FACE, FACE, bytes(back));
        for g in &line.glyphs {
            let (key, x, y) = Text::key(g, 1.0, g.x + (size - line.width) / 2.0, line.baseline + g.y);
            let Some(b) = text.bitmap(key) else { continue };
            let each = if b.color { 4 } else { 1 };
            for (n, dot) in b.data.chunks_exact(each).enumerate() {
                let n = n as i32;
                let at = (x + b.left + n % b.width as i32, y - b.top + n / b.width as i32);
                let Some(under) = i.get_pixel_mut_checked(at.0 as u32, at.1 as u32) else { continue };
                // An emoji has colours of its own.
                let (over, much) =
                    if b.color { (image::Rgba([dot[0], dot[1], dot[2], 255]), dot[3]) } else { (bytes(ink), dot[0]) };
                for (u, o) in under.0.iter_mut().zip(over.0) {
                    *u = ((u32::from(*u) * u32::from(255 - much) + u32::from(o) * u32::from(much)) / 255) as u8;
                }
            }
        }
        Some(i)
    }
}

#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "macOS shows the app's own icon"))]
fn bytes(c: Color) -> image::Rgba<u8> {
    image::Rgba(c.array().map(|v| (v * 255.0).round() as u8))
}

/// How many pixels wide and high these pictures are.
#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "macOS shows the app's own icon"))]
const FACE: u32 = 96;
/// A Mac takes a notification off the screen after about five seconds, but a call rings for longer. So it comes up again
/// until it is answered or swiped away.
const CALL_AGAIN: Duration = Duration::from_secs(7);
/// The buttons, as the system hands them back.
const REPLY: &str = "reply";
const MUTE: &str = "mute";
const ANSWER: &str = "answer";
const DECLINE: &str = "decline";

/// What a notification is about.
#[derive(Clone, Debug)]
enum About {
    Nothing,
    Message(Id, Option<String>),
    Call(Id),
}

impl About {
    /// What a click means, on one of the buttons or on the notification itself.
    fn clicked(&self, button: &str) -> News {
        match (self, button) {
            (Self::Message(c, Some(m)), REPLY) => News::Reply(c.clone(), m.clone()),
            (Self::Message(c, _), MUTE) => News::MuteRoom(c.clone()),
            (Self::Message(c, m), _) => News::Chat(c.clone(), m.clone()),
            (Self::Call(u), ANSWER) => News::Answer(u.clone(), true),
            (Self::Call(u), DECLINE) => News::Answer(u.clone(), false),
            (Self::Call(_) | Self::Nothing, _) => News::Open,
        }
    }

    fn buttons(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::Message(c, Some(_)) if c.starts_with('@') => vec![(REPLY, t!("Reply"))],
            Self::Message(_, Some(_)) => vec![(REPLY, t!("Reply")), (MUTE, t!("Mute room"))],
            Self::Call(_) => vec![(ANSWER, t!("Answer")), (DECLINE, t!("Decline"))],
            Self::Message(..) | Self::Nothing => vec![],
        }
    }
}

/// One notification, ready for the system.
#[derive(Clone)]
struct Ready {
    id: String,
    title: String,
    text: String,
    /// Who it is from.
    #[cfg_attr(target_os = "macos", expect(dead_code, reason = "macOS shows the app's own icon"))]
    face: Look,
    about: About,
}

enum Do {
    Show(Box<Ready>),
    /// The same, unless someone has taken the old one away.
    Change(Box<Ready>),
    Close(String),
    /// All of them.
    Clear,
    #[cfg(not(windows))]
    Look,
}

/// Shows notifications from a thread of its own, because some desktops take their time.
pub struct Notes(std::sync::mpsc::Sender<Do>);

impl Notes {
    pub fn start(wake: Waker<Wake>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Do>();
        let _ = std::thread::Builder::new().name("notes".into()).spawn(move || {
            let mut sys = sys::Sys::new(wake);
            // A call that still rings, and when it comes up again.
            let mut rings: Option<(Ready, Instant)> = None;
            loop {
                let next = match &rings {
                    Some((_, at)) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                let d = match next {
                    Ok(d) => d,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        rings = rings.filter(|(r, _)| sys.has(&r.id)).map(|(r, _)| {
                            sys.show(r.clone(), false);
                            (r, Instant::now() + CALL_AGAIN)
                        });
                        continue;
                    }
                };
                match d {
                    Do::Show(r) => {
                        if cfg!(target_os = "macos") && matches!(r.about, About::Call(_)) {
                            rings = Some(((*r).clone(), Instant::now() + CALL_AGAIN));
                        }
                        sys.show(*r, false);
                    }
                    Do::Change(r) if sys.has(&r.id) => sys.show(*r, true),
                    Do::Change(_) => {}
                    Do::Close(id) => {
                        rings = rings.filter(|(r, _)| r.id != id);
                        sys.close(&id);
                    }
                    Do::Clear => {
                        rings = None;
                        for id in sys.all() {
                            sys.close(&id);
                        }
                    }
                    #[cfg(not(windows))]
                    Do::Look => sys.look(),
                }
            }
        });
        Self(tx)
    }

    pub fn show(&self, n: Note) {
        let _ = self.0.send(Do::Show(Box::new(ready(n))));
    }

    /// Shows this in place of the one with the same id, if that is still there.
    pub fn change(&self, n: Note) {
        let _ = self.0.send(Do::Change(Box::new(ready(n))));
    }

    pub fn call(&self, who: &Id, name: String, text: String, face: Look) {
        let about = About::Call(who.clone());
        let r = Ready { id: format!("call {who}"), title: name, text, face, about };
        let _ = self.0.send(Do::Show(Box::new(r)));
    }

    pub fn end_call(&self, who: &Id) {
        self.close(format!("call {who}"));
    }

    pub fn close(&self, id: String) {
        let _ = self.0.send(Do::Close(id));
    }

    /// Takes all of them away.
    pub fn clear(&self) {
        let _ = self.0.send(Do::Clear);
    }

    /// Finds out whether the system shows them.
    #[cfg_attr(windows, expect(clippy::unused_self, reason = "Windows doesn't say so"))]
    pub fn look(&self) {
        #[cfg(not(windows))]
        let _ = self.0.send(Do::Look);
    }
}

/// Text as it stands in XML, without the letters that can't.
#[cfg(any(target_os = "windows", test))]
fn escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' | '\t' => out.push(c),
            '\0'..=' ' if c != ' ' => {}
            '\u{fffe}' | '\u{ffff}' => {}
            _ => out.push(c),
        }
    }
    out
}

fn ready(n: Note) -> Ready {
    let about = n.chat.map_or(About::Nothing, |c| About::Message(c, n.msg));
    Ready { id: n.id, title: n.title, text: n.text, face: n.face, about }
}

/// Where the pictures next to notifications are written, because the system wants a file. It is emptied at every start.
pub fn faces() -> std::path::PathBuf {
    super::data_dir().join("faces")
}

/// Writes a picture where the system can read it.
#[cfg(not(target_os = "macos"))]
fn face_file(png: &[u8]) -> Option<std::path::PathBuf> {
    let dir = faces();
    let to = dir.join(format!("{}.png", warble_crypto::Hash::of("warble face", &[png]).short()));
    if !to.exists() {
        std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&to, png)).ok()?;
    }
    Some(to)
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use zbus::zvariant::Value;

    use super::{About, Ready, Wake, Waker, face_file, tell};

    const TO: &str = "org.freedesktop.Notifications";
    const AT: &str = "/org/freedesktop/Notifications";

    #[derive(Default)]
    struct Shown {
        /// What each notification on the screen is about, by the number the desktop gave it.
        about: HashMap<u32, About>,
        ids: HashMap<String, u32>,
    }

    pub struct Sys {
        wake: Waker<Wake>,
        bus: Option<zbus::blocking::Connection>,
        shown: Arc<Mutex<Shown>>,
        /// Some desktops read the text as markup.
        markup: bool,
    }

    impl Sys {
        pub fn new(wake: Waker<Wake>) -> Self {
            Self { wake, bus: None, shown: Arc::default(), markup: false }
        }

        fn connect(&mut self) -> Result<(), Box<dyn std::error::Error>> {
            let bus = zbus::blocking::Connection::session()?;
            let can: Vec<String> =
                bus.call_method(Some(TO), AT, Some(TO), "GetCapabilities", &())?.body().deserialize()?;
            self.markup = can.iter().any(|c| c == "body-markup");
            let rule =
                zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(TO)?.path(AT)?.build();
            let heard = zbus::blocking::MessageIterator::for_match_rule(rule, &bus, Some(32))?;
            let (wake, shown) = (self.wake.clone(), self.shown.clone());
            std::thread::Builder::new().name("notes heard".into()).spawn(move || {
                for m in heard.flatten() {
                    let member = m.header().member().map(|m| m.as_str().to_owned()).unwrap_or_default();
                    if member == "ActionInvoked" {
                        let Ok((n, what)) = m.body().deserialize::<(u32, String)>() else { continue };
                        let about = shown.lock().ok().and_then(|s| s.about.get(&n).cloned());
                        if let Some(a) = about {
                            tell(&wake, a.clicked(&what));
                        }
                    } else if member == "ActivationToken" {
                        // It comes right before the click that it belongs to.
                        let Ok((n, t)) = m.body().deserialize::<(u32, String)>() else { continue };
                        if shown.lock().is_ok_and(|s| s.about.contains_key(&n)) {
                            tell(&wake, crate::os::News::Token(t));
                        }
                    } else if member == "NotificationClosed" {
                        let Ok((n, _)) = m.body().deserialize::<(u32, u32)>() else { continue };
                        if let Ok(mut s) = shown.lock() {
                            s.about.remove(&n);
                            s.ids.retain(|_, x| *x != n);
                        }
                    }
                }
            })?;
            self.bus = Some(bus);
            Ok(())
        }

        /// Nothing may be there that shows any, or it came or went since the last time.
        pub fn look(&mut self) {
            let there = match &self.bus {
                Some(bus) => bus.call_method(Some(TO), AT, Some(TO), "GetCapabilities", &()).is_ok(),
                None => self.connect().is_ok(),
            };
            tell(&self.wake, crate::os::News::Notes(there));
        }

        /// This one takes the place of the one before by itself, so it doesn't matter if it is shown again.
        pub fn show(&mut self, r: Ready, _again: bool) {
            if self.bus.is_none()
                && let Err(e) = self.connect()
            {
                log::info!("this desktop shows no notifications: {e}");
            }
            let Some(bus) = &self.bus else { return };
            let old = self.shown.lock().ok().and_then(|s| s.ids.get(&r.id).copied()).filter(|_| !r.id.is_empty());
            let mut actions = vec!["default".to_owned(), String::new()];
            for (id, label) in r.about.buttons() {
                actions.extend([id.to_owned(), label]);
            }
            let call = matches!(r.about, About::Call(_));
            let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
            hints.insert("desktop-entry", crate::os::APP_ID.into());
            hints.insert("category", if call { "call.incoming" } else { "im.received" }.into());
            // Warble plays its own sounds.
            hints.insert("suppress-sound", true.into());
            if call {
                hints.insert("urgency", 2u8.into());
            }
            if let Some(f) = r.face.png().as_deref().and_then(face_file) {
                hints.insert("image-path", f.display().to_string().into());
            }
            let text = if self.markup {
                r.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
            } else {
                r.text
            };
            let wait = if call { 0i32 } else { -1 };
            let body = (crate::os::NAME, old.unwrap_or(0), crate::os::SCHEME, r.title, text, actions, hints, wait);
            let sent = bus.call_method(Some(TO), AT, Some(TO), "Notify", &body);
            match sent.and_then(|m| m.body().deserialize::<u32>()) {
                Ok(n) => {
                    if let Ok(mut s) = self.shown.lock() {
                        s.about.insert(n, r.about);
                        if !r.id.is_empty() {
                            s.ids.insert(r.id, n);
                        }
                    }
                }
                Err(e) => log::warn!("a notification can't be shown: {e}"),
            }
        }

        pub fn has(&self, id: &str) -> bool {
            self.shown.lock().is_ok_and(|s| s.ids.contains_key(id))
        }

        pub fn all(&self) -> Vec<String> {
            self.shown.lock().map(|s| s.ids.keys().cloned().collect()).unwrap_or_default()
        }

        pub fn close(&mut self, id: &str) {
            let n = self.shown.lock().ok().and_then(|mut s| s.ids.remove(id));
            if let (Some(n), Some(bus)) = (n, &self.bus) {
                let _ = bus.call_method(Some(TO), AT, Some(TO), "CloseNotification", &(n,));
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod sys {
    use std::collections::HashMap;

    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
    use windows::core::{HSTRING, IInspectable, Interface, Result};

    use super::{About, Ready, Wake, Waker, escaped, face_file, tell};

    /// Windows finds a notification again by its tag and its group.
    const GROUP: &str = "warble";

    pub struct Sys {
        wake: Waker<Wake>,
        /// The ones that weren't taken away.
        shown: HashMap<String, ToastNotification>,
    }

    /// A tag has at most 64 letters.
    fn tag(id: &str) -> HSTRING {
        HSTRING::from(&warble_crypto::Hash::of("warble note", &[id.as_bytes()]).hex()[..32])
    }

    fn xml(r: &Ready) -> String {
        let call = matches!(r.about, About::Call(_));
        let call = if call { " scenario=\"incomingCall\" useButtonStyle=\"true\"" } else { "" };
        let face = r.face.png().as_deref().and_then(face_file).map(|f| {
            let (f, alt) = (escaped(&f.display().to_string()), escaped(&r.title));
            format!("<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"file:///{f}\" alt=\"{alt}\"/>")
        });
        let buttons = r.about.buttons().into_iter();
        let button = |(id, l): (&str, String)| {
            let look = match id {
                super::ANSWER => " hint-buttonStyle=\"Success\"",
                super::DECLINE => " hint-buttonStyle=\"Critical\"",
                _ => "",
            };
            format!("<action content=\"{}\" arguments=\"{id}\"{look}/>", escaped(&l))
        };
        let buttons: String = buttons.map(button).collect();
        format!(
            "<toast{call}><visual><binding template=\"ToastGeneric\">{}<text>{}</text><text>{}</text></binding></visual>\
             <audio silent=\"true\"/><actions>{buttons}</actions></toast>",
            face.unwrap_or_default(),
            escaped(&r.title),
            escaped(&r.text),
        )
    }

    impl Sys {
        pub fn new(wake: Waker<Wake>) -> Self {
            // Nobody answers to those of an earlier run any more, and what they say may be gone.
            let all = || ToastNotificationManager::History()?.ClearWithId(&HSTRING::from(crate::os::APP_ID));
            if let Err(e) = all() {
                log::debug!("no notification to take away: {e}");
            }
            Self { wake, shown: HashMap::new() }
        }

        fn make(&self, r: &Ready, again: bool) -> Result<ToastNotification> {
            let x = XmlDocument::new()?;
            x.LoadXml(&HSTRING::from(xml(r)))?;
            let t = ToastNotification::CreateToastNotification(&x)?;
            if !r.id.is_empty() {
                t.SetTag(&tag(&r.id))?;
                t.SetGroup(&HSTRING::from(GROUP))?;
            }
            t.SetSuppressPopup(again)?;
            let (wake, about) = (self.wake.clone(), r.about.clone());
            t.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, what| {
                let what = what.as_ref().and_then(|w| w.cast::<ToastActivatedEventArgs>().ok());
                let button = what.and_then(|w| w.Arguments().ok()).map(|b| b.to_string());
                tell(&wake, about.clicked(button.as_deref().unwrap_or_default()));
                Ok(())
            }))?;
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(crate::os::APP_ID))?.Show(&t)?;
            Ok(t)
        }

        /// With `again`, it only takes the place of the one before and doesn't pop up another time.
        pub fn show(&mut self, r: Ready, again: bool) {
            match self.make(&r, again) {
                Ok(_) if r.id.is_empty() => {}
                Ok(t) => _ = self.shown.insert(r.id, t),
                Err(e) => log::warn!("a notification can't be shown: {e}"),
            }
        }

        pub fn has(&self, id: &str) -> bool {
            self.shown.contains_key(id)
        }

        pub fn all(&self) -> Vec<String> {
            self.shown.keys().cloned().collect()
        }

        /// Takes it off the screen, and out of the list of those that nobody has looked at.
        pub fn close(&mut self, id: &str) {
            let Some(t) = self.shown.remove(id) else { return };
            let app = HSTRING::from(crate::os::APP_ID);
            let hide = || ToastNotificationManager::CreateToastNotifierWithId(&app)?.Hide(&t);
            let forget =
                || ToastNotificationManager::History()?.RemoveGroupedTagWithId(&tag(id), &HSTRING::from(GROUP), &app);
            for r in [hide(), forget()] {
                if let Err(e) = r {
                    log::debug!("no notification to take away: {e}");
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AnyThread, DefinedClass, define_class, msg_send};
    use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
        UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
        UNNotificationDismissActionIdentifier, UNNotificationInterruptionLevel, UNNotificationPresentationOptions,
        UNNotificationRequest, UNNotificationResponse, UNNotificationSettings, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    use super::{About, Ready, Wake, Waker, tell};

    type Shown = Arc<Mutex<HashMap<String, About>>>;

    struct Heard {
        wake: Waker<Wake>,
        shown: Shown,
    }

    define_class!(
        // SAFETY: NSObject has no rules for its subclasses, and the class has no Drop.
        #[unsafe(super(NSObject))]
        #[name = "WarbleNotes"]
        #[ivars = Heard]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn clicked(&self, _: &UNUserNotificationCenter, r: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
                let id = r.notification().request().identifier().to_string();
                let button = r.actionIdentifier().to_string();
                let about = self.ivars().shown.lock().ok().and_then(|mut s| s.remove(&id));
                // SAFETY: the system sets it once, before the program starts.
                let away = button == unsafe { UNNotificationDismissActionIdentifier }.to_string();
                if let Some(a) = about.filter(|_| !away) {
                    tell(&self.ivars().wake, a.clicked(&button));
                }
                done.call(());
            }

            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn shown(
                &self,
                _: &UNUserNotificationCenter,
                _: &UNNotification,
                how: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                how.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
            }
        }
    );

    impl Delegate {
        fn new(wake: Waker<Wake>, shown: Shown) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Heard { wake, shown });
            // SAFETY: a plain init.
            unsafe { msg_send![super(this), init] }
        }
    }

    pub struct Sys {
        wake: Waker<Wake>,
        center: Option<(Retained<UNUserNotificationCenter>, Retained<Delegate>)>,
        shown: Shown,
        next: u64,
        asked: Cell<bool>,
        /// The system said no when it was asked in this run. Until someone changes that, it may go on saying that nobody has
        /// decided yet.
        refused: Arc<AtomicBool>,
    }

    impl Sys {
        pub fn new(wake: Waker<Wake>) -> Self {
            let (shown, to) = (Shown::default(), wake.clone());
            // Outside of an app bundle there is no notification centre, and asking for it would end the program.
            let center = NSBundle::mainBundle().bundleIdentifier().map(|_| {
                let c = UNUserNotificationCenter::currentNotificationCenter();
                let d = Delegate::new(wake, shown.clone());
                c.setDelegate(Some(ProtocolObject::from_ref(&*d)));
                // Nobody answers to those of an earlier run any more, and what they say may be gone.
                c.removeAllDeliveredNotifications();
                (c, d)
            });
            Self { wake: to, center, shown, next: 0, asked: Cell::new(false), refused: Arc::default() }
        }

        /// The system asks for leave with the first notification, not at the first start.
        fn ask(&self, c: &UNUserNotificationCenter) {
            if self.asked.replace(true) {
                return;
            }
            let set = |id: &str, about: &About| {
                let actions: Vec<_> = about
                    .buttons()
                    .into_iter()
                    .map(|(id, label)| {
                        let how = match id {
                            super::MUTE | super::DECLINE => UNNotificationActionOptions::empty(),
                            _ => UNNotificationActionOptions::Foreground,
                        };
                        UNNotificationAction::actionWithIdentifier_title_options(
                            &NSString::from_str(id),
                            &NSString::from_str(&label),
                            how,
                        )
                    })
                    .collect();
                UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                    &NSString::from_str(id),
                    &NSArray::from_retained_slice(&actions),
                    &NSArray::new(),
                    // Whoever swipes a call away doesn't want to see it again.
                    match about {
                        About::Call(_) => UNNotificationCategoryOptions::CustomDismissAction,
                        _ => UNNotificationCategoryOptions::empty(),
                    },
                )
            };
            let some = || Some(String::new());
            c.setNotificationCategories(&NSSet::from_retained_slice(&[
                set("room", &About::Message("r".into(), some())),
                set("direct", &About::Message("@".into(), some())),
                set("call", &About::Call("@".into())),
            ]));
            let (wake, refused) = (self.wake.clone(), self.refused.clone());
            let done = RcBlock::new(move |yes: Bool, e: *mut NSError| {
                refused.store(!yes.as_bool(), Ordering::Relaxed);
                if !yes.as_bool() {
                    // SAFETY: the system hands over an error or nothing, and it lives through this call.
                    let why = unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string());
                    log::info!(
                        "the system shows no notifications of Warble: {}",
                        why.as_deref().unwrap_or("not allowed")
                    );
                }
                tell(&wake, crate::os::News::Notes(yes.as_bool()));
            });
            c.requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Badge,
                &done,
            );
        }

        /// Whoever said no once, or left while the system was asking, isn't asked again.
        pub fn look(&self) {
            let Some((c, _)) = &self.center else { return };
            let (wake, refused) = (self.wake.clone(), self.refused.clone());
            let done = RcBlock::new(move |s: std::ptr::NonNull<UNNotificationSettings>| {
                // SAFETY: the system hands them over, and they live through this call.
                let may = match unsafe { s.as_ref() }.authorizationStatus() {
                    UNAuthorizationStatus::Denied => false,
                    UNAuthorizationStatus::NotDetermined => !refused.load(Ordering::Relaxed),
                    _ => true,
                };
                tell(&wake, crate::os::News::Notes(may));
            });
            c.getNotificationSettingsWithCompletionHandler(&done);
        }

        /// With `again`, it only takes the place of the one before and doesn't pop up another time.
        pub fn show(&mut self, r: Ready, again: bool) {
            let Some((c, _)) = &self.center else { return };
            self.ask(c);
            let n = UNMutableNotificationContent::new();
            n.setTitle(&NSString::from_str(&r.title));
            n.setBody(&NSString::from_str(&r.text));
            let kind = match &r.about {
                About::Nothing | About::Message(_, None) => "",
                About::Message(c, _) if c.starts_with('@') => "direct",
                About::Message(..) => "room",
                About::Call(_) => "call",
            };
            n.setCategoryIdentifier(&NSString::from_str(kind));
            if again {
                n.setInterruptionLevel(UNNotificationInterruptionLevel::Passive);
            }
            self.next += 1;
            let id = if r.id.is_empty() { format!("note {}", self.next) } else { r.id };
            if let Ok(mut s) = self.shown.lock() {
                s.insert(id.clone(), r.about);
            }
            let q = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &n, None);
            c.addNotificationRequest_withCompletionHandler(&q, None);
        }

        pub fn has(&self, id: &str) -> bool {
            self.shown.lock().is_ok_and(|s| s.contains_key(id))
        }

        pub fn all(&self) -> Vec<String> {
            self.shown.lock().map(|s| s.keys().cloned().collect()).unwrap_or_default()
        }

        pub fn close(&mut self, id: &str) {
            if let Ok(mut s) = self.shown.lock() {
                s.remove(id);
            }
            let Some((c, _)) = &self.center else { return };
            c.removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(&[NSString::from_str(id)]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_someone_writes_is_only_text() {
        assert_eq!(escaped("<b> & \"x\"\u{0}\u{1b}\n"), "&lt;b&gt; &amp; &quot;x&quot;\n");
    }

    #[test]
    fn buttons() {
        let room = About::Message("r1".into(), Some("m".into()));
        assert_eq!(room.buttons().iter().map(|b| b.0).collect::<Vec<_>>(), [REPLY, MUTE]);
        assert!(matches!(room.clicked("default"), News::Chat(c, Some(m)) if &*c == "r1" && m == "m"));
        assert!(matches!(room.clicked(REPLY), News::Reply(..)));
        assert!(matches!(room.clicked(MUTE), News::MuteRoom(_)));
        assert_eq!(About::Message("@x".into(), Some("m".into())).buttons().len(), 1);
        assert!(matches!(About::Call("x".into()).clicked(DECLINE), News::Answer(_, false)));
        assert!(matches!(About::Nothing.clicked("default"), News::Open));
    }

    /// Everyone has a face there, not only those with a photo of their own.
    #[test]
    fn everyone_has_a_face() {
        let look = |art, letter: &str| Look { art, letter: letter.into(), color: "#CFDDB8".into() };
        let photo =
            Picture::Pixels { id: 1, width: 2, height: 2, data: std::sync::Arc::new([9, 90, 200, 255].repeat(4)) };
        let all = [
            ("letter", look(Art::Letter, "M")),
            ("other", look(Art::Letter, "Ж")),
            ("own", look(Art::Picture(crate::view::art::preset_picture("cat").unwrap()), "M")),
            ("photo", look(Art::Picture(photo), "M")),
        ];
        for (name, l) in all {
            let png = l.png().unwrap_or_else(|| panic!("{name}: no picture"));
            if let Some(dir) = std::env::var_os("WARBLE_PICTURES") {
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}.png")), &png).unwrap();
            }
            let i = image::load_from_memory(&png).unwrap().into_rgba8();
            assert_eq!(i.dimensions(), (FACE, FACE), "{name}");
            assert!(i.pixels().all(|p| p.0[3] == 255), "{name}");
            let tones: std::collections::HashSet<_> = i.pixels().collect();
            assert_eq!(tones.len() == 1, name == "photo", "{name}: {} tones", tones.len());
        }
        assert!(Look::default().png().is_none());
    }
}
