// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Rooms without a server.
//!
//! Every member keeps the whole room: who is in it ([`members`]), what was said ([`log`]), and the keys. Two devices
//! that meet hand each other what they lack, and end up with the same room, however long they were apart.

pub mod call;
pub mod cards;
pub mod log;
pub mod members;
mod pieces;
pub mod plain;
pub mod room;
pub mod store;
pub mod tree;
