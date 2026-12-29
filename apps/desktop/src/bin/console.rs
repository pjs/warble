// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! `warble.com` on Windows: runs `Warble.exe` from a console and waits for it.
//!
//! An app with windows has no console there, so nothing would show and nobody would wait for commands such as
//! `warble bot test`. Consoles look for `warble.com` before `warble.exe`.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// Passes everything on as soon as it comes.
fn pass(mut from: impl Read, mut to: impl Write) {
    let mut b = [0; 4096];
    while let Ok(n @ 1..) = from.read(&mut b) {
        if to.write_all(&b[..n]).and_then(|()| to.flush()).is_err() {
            break;
        }
    }
}

fn main() {
    let app = std::env::current_exe().unwrap_or_default().with_file_name("Warble.exe");
    let mut c = Command::new(&app);
    c.args(std::env::args_os().skip(1));
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{} can't be started: {e}", app.display());
            std::process::exit(1);
        }
    };
    if let Some(i) = child.stdin.take() {
        std::thread::spawn(move || pass(std::io::stdin(), i));
    }
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let err = std::thread::spawn(move || err.map(|e| pass(e, std::io::stderr())));
    if let Some(o) = out {
        pass(o, std::io::stdout());
    }
    let _ = err.join();
    std::process::exit(child.wait().ok().and_then(|s| s.code()).unwrap_or(1));
}
