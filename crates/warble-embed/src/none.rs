// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Linux has no web engine that every system comes with, so videos open in the browser there.

use std::path::Path;

use raw_window_handle::RawWindowHandle;

use crate::{News, Place, Video};

pub fn works() -> bool {
    false
}

pub enum Player {}

impl Player {
    pub fn open(_: RawWindowHandle, video: &Video, _: &Path, _: Box<dyn Fn(News)>) -> Result<Self, String> {
        Err(format!("there is no player for {}", video.player()))
    }

    pub fn place(&self, _: Option<&Place>) {
        match *self {}
    }

    pub fn let_go(&self) {
        match *self {}
    }
}
