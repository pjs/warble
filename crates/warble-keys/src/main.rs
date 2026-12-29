// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The talk key helper for Windows. A game that runs as administrator hides the keyboard from ordinary programs, so
//! this one runs as administrator instead of Warble. It watches only the shortcuts it was set up with, and tells Warble
//! only that one of them went down or up. It has no network access and opens no other files.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match warble_keys::helper::main(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Only Windows needs this.");
}
