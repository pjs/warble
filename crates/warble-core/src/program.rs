// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The program behind a bot.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use warble_crypto::Hash;
use warble_sync::log::What;
use warble_sync::store::Op;

use crate::Res;
use crate::api::Command;
use crate::files::FileId;
use crate::node::Node;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Toml {
    pub name: String,
    pub description: String,
    pub icon: String,
    pub run: Vec<String>,
}

pub struct Program {
    pub toml: Toml,
    pub commands: Vec<Command>,
    pub broken: Option<String>,
    pub log: Vec<(i64, String)>,
}

impl Program {
    pub async fn stop(self) {}
}

pub fn read_toml(_: &Path) -> Result<Toml, String> {
    Err("not yet".into())
}

pub fn new_bot(_: &Path, _: &str, _: &str) -> Res<PathBuf> {
    Err("not yet".into())
}

impl Node {
    pub fn start_program(&mut self) {}
    pub fn restart_program(&mut self) {}
    pub fn program_tick(&mut self) -> Res {
        Ok(())
    }
    pub fn file_for_program(&mut self, _: &FileId) {}
    pub fn program_rooms(&mut self, _: &Hash) {}
    pub fn program_hears(&mut self, _: &Hash, _: &Hash, _: &Op, _: &What) {}
    pub fn on_typing(&mut self, _: &Hash, _: &Hash, _: &Hash, _: String, _: String, _: String) {}
}
