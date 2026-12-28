// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The elements every screen is made of.

use warble_ui::el;
pub use warble_ui::el::Body;

use crate::app::App;

pub type Element = warble_ui::El<App>;

macro_rules! tags {
    ($($name:ident)*) => { $(
        pub fn $name(class: impl Into<String>) -> Element {
            el::$name(class)
        }
    )* };
}

tags!(div span button p h1 h2 h3 i nav main header label aside section);

pub fn input(class: impl Into<String>, value: impl Into<String>, hint: impl Into<String>) -> Element {
    el::input(class, value, hint)
}

pub fn textarea(class: impl Into<String>, value: impl Into<String>, hint: impl Into<String>) -> Element {
    el::textarea(class, value, hint)
}
