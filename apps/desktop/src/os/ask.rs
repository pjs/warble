// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What Warble has to say or ask before its own window is there. Another Warble shows it. Linux has no windows for that,
//! and the programs that show some may not be installed, so that one draws the window itself, which a program can only do
//! once. A Mac does have them, but leaves them on the screen when the program that asked is gone. The other Warble notices
//! that, and takes its question away.

use std::io::Read;
use std::process::{Child, Command, Stdio};

use crate::t;

/// What the other Warble ends with. Anything else means that it couldn't show anything.
const YES: i32 = 10;
const NO: i32 = 11;

/// Shows a text, and gets a yes or no if it is a question. Returns nothing if that isn't possible.
pub fn ask(text: &str, question: bool) -> Option<bool> {
    answer(&[if question { "--ask" } else { "--say" }, text])
}

/// Shows a text with a button for what can be done about it, and one that closes it.
pub fn offer(text: &str, button: &str) -> Option<bool> {
    answer(&["--offer", text, button])
}

/// Shows a text until this is ended.
pub fn begin(text: &str) -> Option<Child> {
    start(&["--say", text])
}

/// It closes together with this Warble, however that ends, or once what it gets from here does.
fn start(args: &[&str]) -> Option<Child> {
    Command::new(std::env::current_exe().ok()?).args(args).stdin(Stdio::piped()).spawn().ok()
}

fn answer(args: &[&str]) -> Option<bool> {
    let mut other = start(args)?;
    let _here = other.stdin.take();
    match other.wait().ok()?.code()? {
        YES => Some(true),
        NO => Some(false),
        _ => None,
    }
}

/// Runs `then` once the Warble that asked is gone.
fn when_alone(mut asker: impl Read + Send + 'static, then: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut asker, &mut std::io::sink());
        then();
    });
}

/// What the other button says.
fn no(yes: &str) -> String {
    if yes == t!("Yes") { t!("No") } else { t!("Close") }
}

pub use sys::show;

/// A Mac's own windows for this.
#[cfg(target_os = "macos")]
mod sys {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2_core_foundation::{
        CFDictionary, CFRetained, CFString, CFUserNotification, kCFUserNotificationAlertHeaderKey,
        kCFUserNotificationAlertMessageKey, kCFUserNotificationAlternateButtonTitleKey,
        kCFUserNotificationCautionAlertLevel, kCFUserNotificationDefaultButtonTitleKey,
        kCFUserNotificationDefaultResponse, kCFUserNotificationStopAlertLevel,
    };
    let icon = image::load_from_memory(super::ICON).ok().map(|i| i.to_rgba8());
    let about = About { id: super::APP_ID, name: super::SCHEME, icon };
    let one = Asking { text, question, dark, begun: false, answer: None };
    match warble_ui::window::run(crate::sheet(), about, warble_ui::window::Ahead::start(), |_| one) {
        Ok(a) if a.answer == Some(true) => YES,
        Ok(_) => NO,
        Err(e) => {
            log::warn!("no window can be drawn: {e}");
            1
        }
    }
}

    use super::{NO, YES, no, when_alone};

    /// How often it looks whether anyone still waits for the answer, in seconds.
    const LOOK: f64 = 0.2;

    /// This is the other Warble.
    pub fn show(text: String, question: Option<String>) -> i32 {
        let alone = Arc::new(AtomicBool::new(false));
        let gone = alone.clone();
        when_alone(std::io::stdin(), move || gone.store(true, Ordering::Relaxed));
        // SAFETY: these names are there for as long as the program runs.
        let (header, message, first, second) = unsafe {
            (
                kCFUserNotificationAlertHeaderKey,
                kCFUserNotificationAlertMessageKey,
                kCFUserNotificationDefaultButtonTitleKey,
                kCFUserNotificationAlternateButtonTitleKey,
            )
        };
        let (Some(header), Some(message), Some(first), Some(second)) = (header, message, first, second) else {
            return 1;
        };
        let mut says = vec![(header, CFString::from_str(super::super::NAME)), (message, CFString::from_str(&text))];
        if let Some(yes) = &question {
            says.push((first, CFString::from_str(yes)));
            says.push((second, CFString::from_str(&no(yes))));
        }
        let question = question.is_some();
        let (keys, values): (Vec<&CFString>, Vec<&CFString>) = says.iter().map(|(k, v)| (*k, &**v)).unzip();
        let says: CFRetained<CFDictionary<CFString, CFString>> = CFDictionary::from_slices(&keys, &values);
        let level = if question { kCFUserNotificationCautionAlertLevel } else { kCFUserNotificationStopAlertLevel };
        let mut wrong = 0;
        // SAFETY: the dictionary has strings for strings, as it should, and the number is only written to.
        let shown = unsafe { CFUserNotification::new(None, 0.0, level, &raw mut wrong, Some(says.as_opaque())) };
        let Some(shown) = shown.filter(|_| wrong == 0) else { return 1 };
        loop {
            let mut answer = 0;
            // SAFETY: the number is only written to.
            if unsafe { shown.receive_response(LOOK, &raw mut answer) } == 0 {
                // The last two bits say which button it was.
                return if question && answer & 3 == kCFUserNotificationDefaultResponse { YES } else { NO };
            }
            if alone.load(Ordering::Relaxed) {
                shown.cancel();
                return NO;
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::path::PathBuf;

    use warble_ui::window::{About, Due, Pasted, Program, Spec, State};
    use warble_ui::{Color, Cx, El, Key, On, el};

    use super::super as os;
    use super::{NO, YES, no, when_alone};
    use crate::live::prefs::Kept;
    use crate::t;

    const WIDTH: f32 = 460.0;

    /// This is the other Warble.
    pub fn show(text: String, question: Option<String>) -> i32 {
        let kept = Kept::load(&os::data_dir());
        let dark = match kept.prefs.theme {
            crate::app::Theme::System => os::look::is_dark(),
            t => t == crate::app::Theme::Dark,
        };
        let icon = image::load_from_memory(os::ICON).ok().map(|i| i.to_rgba8());
        let about = About { id: os::APP_ID, name: os::SCHEME, icon };
        let one = Asking { text, question, dark, begun: false, answer: None };
        when_alone(std::io::stdin(), || std::process::exit(NO));
        match warble_ui::window::run(crate::sheet(), about, |_| one) {
            Ok(a) if a.answer == Some(true) => YES,
            Ok(_) => NO,
            Err(e) => {
                log::warn!("no window can be drawn: {e}");
                1
            }
        }
    }

    struct Asking {
        text: String,
        /// What agrees to it.
        question: Option<String>,
        dark: bool,
        begun: bool,
        answer: Option<bool>,
    }

    impl Asking {
        fn button(&self, id: &str, class: &str, label: String, yes: bool) -> El<Self> {
            el::button(format!("btn {class}"))
                .attr("id", id)
                .kid(label)
                .click(move |a: &mut Self, _| a.answer = Some(yes))
        }

        /// About as high as the text needs it.
        fn size(&self) -> (f32, f32) {
            let lines = self.text.chars().count() / 54 + 1;
            (WIDTH, 142.0 + 21.0 * lines as f32)
        }
    }

    impl Program for Asking {
        type Wake = ();

        fn windows(&self) -> Vec<(String, Spec)> {
            vec![(
                "ask".into(),
                Spec { title: os::NAME.into(), size: self.size(), min: self.size(), ..Spec::default() },
            )]
        }

        fn view(&mut self, _: &str, _: State) -> El<Self> {
            let foot = el::div("ft").kids(if let Some(yes) = &self.question {
                vec![self.button("no", "g", no(yes), false), self.button("ok", "p", yes.clone(), true)]
            } else {
                vec![self.button("ok", "p", t!("Close"), false)]
            });
            el::div("wb os-linux")
                .cls_if(self.dark, "dark")
                .on(On::Key, |a: &mut Self, c| {
                    if c.key() == Some(&Key::Escape) {
                        a.answer = Some(false);
                    }
                })
                .kid(
                    el::div("dlg")
                        .role("alertdialog")
                        .label(os::NAME)
                        .css("max-width:none;height:100%;border-radius:0;box-shadow:none;animation:none")
                        .on(On::Down, |_, c| c.ask(warble_ui::Ask::MoveWindow))
                        .kid(el::div("hd").kid(el::h2("").kid(os::NAME)))
                        .kid(el::div("bd sc f1").kid(el::p("t2").kid(self.text.clone())))
                        .kid(foot),
                )
        }

        fn woken(&mut self, (): ()) {}

        fn tick(&mut self, c: &mut Cx) -> Due {
            if !std::mem::replace(&mut self.begun, true) {
                c.ask(warble_ui::Ask::Focus("ok".into(), false));
            }
            Due::default()
        }

        fn close(&mut self, _: &str) {
            self.answer = Some(false);
        }

        fn files_over(&mut self, _: &str, _: &[PathBuf]) {}

        fn files_dropped(&mut self, _: &str, _: Vec<PathBuf>) {}

        fn pasted(&mut self, _: &str, _: &str, _: Pasted) {}

        fn moved(&mut self, _: &str, _: (f32, f32), _: (f32, f32), _: bool) {}

        fn focused(&mut self, _: &str, _: bool) {}

        fn back(&self, _: &str) -> Color {
            Color::from_hex(if self.dark { "#262624" } else { "#FFFFFF" }).unwrap_or(Color::BLACK)
        }

        fn done(&self) -> bool {
            self.answer.is_some()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Only a Warble that waits for the answer keeps its question on the screen.
    #[test]
    fn a_question_goes_with_whoever_asked() {
        let (asks, asker) = std::io::pipe().unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        when_alone(asks, move || tell.send(()).unwrap());
        assert!(told.recv_timeout(Duration::from_millis(200)).is_err(), "it still waits");
        drop(asker);
        told.recv_timeout(Duration::from_secs(10)).expect("it is gone");
    }
}
