// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The layer behind Warble's interface. A screen is described with [`el`] and a style sheet, laid out by
//! [`layout`], and drawn by [`gpu`]. [`window`] connects it to the system's windows, keyboard, clipboard and
//! screen readers.

pub mod a11y;
mod blit;
mod clock;
pub mod color;
pub mod css;
pub mod cx;
pub mod draw;
pub mod edit;
pub mod el;
pub mod geom;
pub mod gpu;
pub mod layout;
pub mod paint;
#[cfg(target_os = "macos")]
mod panel;
mod quick;
pub mod soft;
pub mod stage;
pub mod style;
pub mod svg;
pub mod text;
pub mod touch;
pub mod tree;
pub mod ui;
pub mod window;

pub use color::Color;
pub use css::Sheet;
pub use cx::{Ask, Cx, Edge, Key, Mods, Press};
pub use el::{Anchor, Body, El, Hole, IntoKid, Kid, On, Picture};
pub use geom::{Point, Rect};
pub use gpu::Gpu;
pub use paint::{Painter, Scene};
pub use text::Text;
pub use ui::{Button, Event, Ui};
