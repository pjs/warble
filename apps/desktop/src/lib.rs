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
mod model;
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

pub fn run() {}
