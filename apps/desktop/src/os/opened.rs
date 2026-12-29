// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A Mac never starts an app twice. It tells the one that runs which link was opened, or that its icon was clicked.

use std::ffi::CString;
use std::sync::{Mutex, PoisonError};

use objc2::encode::Encode;
use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, Message, sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSURL};
use warble_ui::window::Waker;

use super::{News, tell};
use crate::live::Wake;

static TO: Mutex<Option<Waker<Wake>>> = Mutex::new(None);

fn say(n: News) {
    if let Some(w) = &*TO.lock().unwrap_or_else(PoisonError::into_inner) {
        tell(w, n);
    }
}

extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    for u in urls {
        // A file is opened by its path, and everything else is a link.
        let what = if u.isFileURL() { u.path() } else { u.absoluteString() };
        if let Some(l) = what {
            say(News::Link(l.to_string()));
        }
    }
}

extern "C-unwind" fn reopen(_: &AnyObject, _: Sel, _: &NSApplication, _: Bool) -> Bool {
    say(News::Open);
    Bool::NO
}

/// Winit answers for the app, and leaves these two out. They have to be there before it runs.
pub fn listen(wake: Waker<Wake>) {
    let Some(main) = MainThreadMarker::new() else { return };
    *TO.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
    let app = NSApplication::sharedApplication(main);
    let Some(delegate) = app.delegate() else { return };
    let class: *const AnyClass = AsRef::<AnyObject>::as_ref(&*delegate).class();
    let yes = Bool::ENCODING;
    // SAFETY: both functions take and return just what the system hands over for these names, and the class is one that
    // was made while the program runs, so it can still grow.
    unsafe {
        type Urls = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>);
        type Again = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication, Bool) -> Bool;
        let add = |name: Sel, f: Imp, types: String| {
            let types = CString::new(types).expect("there is no zero in it");
            class_addMethod(class.cast_mut(), name, f, types.as_ptr()).as_bool()
        };
        let one = add(sel!(application:openURLs:), std::mem::transmute::<Urls, Imp>(open_urls), "v@:@@".into());
        let two = add(
            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            std::mem::transmute::<Again, Imp>(reopen),
            format!("{yes}@:@{yes}"),
        );
        if !one || !two {
            log::warn!("links can't be opened in the Warble that runs");
        }
    }
    // The app remembers what its delegate can do, so it has to look again.
    let same = delegate.retain();
    app.setDelegate(None);
    app.setDelegate(Some(&same));
}
