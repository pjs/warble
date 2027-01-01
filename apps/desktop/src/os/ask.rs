// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What Warble has to say or ask before its own window is there. Linux has no windows for that. The programs that show
//! some may not be installed, so Warble draws one itself. A program can only have windows once, so another Warble does it.

use std::path::PathBuf;
use std::process::Command;

use warble_ui::window::{About, Due, Pasted, Program, Spec, State};
use warble_ui::{Color, Cx, El, Key, On, el};

use crate::live::prefs::Kept;
use crate::t;

/// What the other Warble ends with. Anything else means that it couldn't draw a window.
const YES: i32 = 10;
const NO: i32 = 11;

const WIDTH: f32 = 460.0;

/// Shows a text, and gets a yes or no if it is a question. Returns nothing if no window can be drawn.
pub fn ask(text: &str, question: bool) -> Option<bool> {
    answer(&[if question { "--ask" } else { "--say" }, text])
}

/// Shows a text with a button for what can be done about it, and one that closes it.
pub fn offer(text: &str, button: &str) -> Option<bool> {
    answer(&["--offer", text, button])
}

/// Shows a text until this is ended.
pub fn begin(text: &str) -> Option<std::process::Child> {
    Command::new(std::env::current_exe().ok()?).args(["--say", text]).spawn().ok()
}

fn answer(args: &[&str]) -> Option<bool> {
    let exe = std::env::current_exe().ok()?;
    match Command::new(exe).args(args).status().ok()?.code()? {
        YES => Some(true),
        NO => Some(false),
        _ => None,
    }
}

/// This is the other Warble.
pub fn show(text: String, question: Option<String>) -> i32 {
    let kept = Kept::load(&super::data_dir());
    let dark = match kept.prefs.theme {
        crate::app::Theme::System => super::look::is_dark(),
        t => t == crate::app::Theme::Dark,
    };
    let icon = image::load_from_memory(super::ICON).ok().map(|i| i.to_rgba8());
    let about = About { id: super::APP_ID, name: super::SCHEME, icon };
    let one = Asking { text, question, dark, begun: false, answer: None };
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
        el::button(format!("btn {class}")).attr("id", id).kid(label).click(move |a: &mut Self, _| a.answer = Some(yes))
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
        vec![("ask".into(), Spec { title: super::NAME.into(), size: self.size(), min: self.size(), ..Spec::default() })]
    }

    fn view(&mut self, _: &str, _: State) -> El<Self> {
        let foot = el::div("ft").kids(if let Some(yes) = &self.question {
            let no = if *yes == t!("Yes") { t!("No") } else { t!("Close") };
            vec![self.button("no", "g", no, false), self.button("ok", "p", yes.clone(), true)]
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
                    .label(super::NAME)
                    .css("max-width:none;height:100%;border-radius:0;box-shadow:none;animation:none")
                    .on(On::Down, |_, c| c.ask(warble_ui::Ask::MoveWindow))
                    .kid(el::div("hd").kid(el::h2("").kid(super::NAME)))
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

    fn pasted(&mut self, _: &str, _: Pasted) {}

    fn moved(&mut self, _: &str, _: (f32, f32), _: (f32, f32), _: bool) {}

    fn focused(&mut self, _: &str, _: bool) {}

    fn back(&self, _: &str) -> Color {
        Color::from_hex(if self.dark { "#262624" } else { "#FFFFFF" }).unwrap_or(Color::BLACK)
    }

    fn done(&self) -> bool {
        self.answer.is_some()
    }
}
