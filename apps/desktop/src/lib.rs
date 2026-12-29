// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Warble's desktop app.

mod acts;
mod app;
mod cmd;
mod codes;
#[cfg(any(test, feature = "demo"))]
pub mod demo;
mod dialog;
mod emoji;
mod format;
mod keys;
mod links;
mod live;
mod model;
mod os;
mod start;
mod text;
mod view;
mod when;

use std::rc::Rc;

use warble_ui::Sheet;

/// How everything looks.
pub(crate) fn sheet() -> Rc<Sheet> {
    thread_local!(static SHEET: Rc<Sheet> = Rc::new(Sheet::parse(include_str!("style.css"))));
    SHEET.with(Rc::clone)
}

/// Runs what was asked for, and returns the code to end with.
pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The same program also is the helper that opens pictures, locked away from everything else.
    if args.iter().any(|a| a == warble_media::HELPER) {
        return warble_media::helper();
    }
    start::run(&args)
}
