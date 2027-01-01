// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Small windows that stay in sight on a Mac while another program fills the screen.
//!
//! There, a Mac shows only panels. Winit doesn't make those, and what is open can't become one, because the system watches it
//! by then. So winit gets a panel when it asks for room for its next window. Where that doesn't work, the window is one as
//! ever, and hides behind what fills the screen.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use objc2::runtime::{AnyClass, AnyObject, Imp, NSZone, Sel};
use objc2::{ClassType, MainThreadOnly, define_class, ffi, msg_send, sel};
use objc2_app_kit::{NSPanel, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask};

define_class!(
    /// A panel that takes the keyboard as winit's windows do.
    // SAFETY: a panel asks nothing of what is built on it, and this one adds neither variables nor anything to clean up.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "WarblePanel"]
    struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_be_key(&self) -> bool {
            true
        }
    }
);

/// Whether the next window that winit makes is a panel.
static NEXT: AtomicBool = AtomicBool::new(false);

/// Makes room for a new window of winit's kind: for a panel in its place, or for a window as ever.
extern "C-unwind" fn alloc(kind: &AnyClass, _: Sel, zone: *mut c_void) -> *mut AnyObject {
    let zone = zone.cast::<NSZone>();
    if NEXT.swap(false, Relaxed) {
        // SAFETY: this is how every object is made, and whoever asked for it sets it up as a window, which a panel is.
        return unsafe { msg_send![Panel::class(), allocWithZone: zone] };
    }
    // SAFETY: winit's kind is built on a window, so this is where the call goes without this function.
    unsafe { msg_send![super(kind, NSWindow::class().metaclass()), allocWithZone: zone] }
}

/// Lets winit's next window be a panel.
pub(crate) fn next() {
    type Alloc = extern "C-unwind" fn(&AnyClass, Sel, *mut c_void) -> *mut AnyObject;
    static READY: OnceLock<bool> = OnceLock::new();
    let ready = *READY.get_or_init(|| {
        // Winit's kind is there since the first window. Without it, or built on something else, everything stays as it is.
        let Some(kind) = AnyClass::get(c"WinitWindow") else { return false };
        if kind.superclass() != Some(NSWindow::class()) {
            return false;
        }
        let of = std::ptr::from_ref(kind.metaclass()).cast_mut();
        // SAFETY: the function takes and gives what the types say, and that is what this method has on every kind of object.
        unsafe {
            let alloc = std::mem::transmute::<Alloc, Imp>(alloc);
            ffi::class_addMethod(of, sel!(allocWithZone:), alloc, c"@@:^{_NSZone=}".as_ptr()).as_bool()
        }
    });
    NEXT.store(ready, Relaxed);
}

/// Keeps a window in sight on every desktop, and a panel over what fills the screen as well. One that is `aloof` leaves the
/// keyboard to the others.
pub(crate) fn over_all(window: &NSWindow, aloof: bool) {
    // If winit made none after all, the next one is a window again.
    NEXT.store(false, Relaxed);
    if let Some(panel) = window.downcast_ref::<NSPanel>() {
        window.setStyleMask(window.styleMask() | NSWindowStyleMask::NonactivatingPanel);
        panel.setBecomesKeyOnlyIfNeeded(aloof);
        window.setHidesOnDeactivate(false);
    } else {
        log::warn!("a small window can't be shown over a program that fills the screen");
    }
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
}
