// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A Mac asks before an app may reach the local network. Without that, friends in the same home aren't found there, and
//! nothing says so: what Warble sends just never arrives. The system's own list of services does give a reason, so
//! this looks there for Warble's own kind now and then.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;
use std::time::{Duration, Instant};

use warble_ui::window::Waker;

use super::{News, tell};
use crate::live::Wake;

/// The same name as in `warble-net`, and in the app's `Info.plist`.
const KIND: &CStr = c"_warble._udp";
/// `kDNSServiceErr_PolicyDenied`
const DENIED: i32 = -65570;
/// How long an answer may take.
const LOOK: Duration = Duration::from_secs(10);
/// How often to look while it isn't allowed, so that the hint goes soon after it is.
const AGAIN: Duration = Duration::from_secs(30);

type Reply =
    extern "C" fn(*mut c_void, u32, u32, i32, *const c_char, *const c_char, *const c_char, context: *mut c_void);

unsafe extern "C" {
    fn DNSServiceBrowse(
        out: *mut *mut c_void,
        flags: u32,
        interface: u32,
        kind: *const c_char,
        domain: *const c_char,
        reply: Reply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRefSockFD(service: *mut c_void) -> i32;
    fn DNSServiceProcessResult(service: *mut c_void) -> i32;
    fn DNSServiceRefDeallocate(service: *mut c_void);
}

extern "C" fn reply(
    _: *mut c_void,
    _: u32,
    _: u32,
    error: i32,
    _: *const c_char,
    _: *const c_char,
    _: *const c_char,
    context: *mut c_void,
) {
    // SAFETY: it is the place that `denied` handed over, and it only gets here from inside of that.
    unsafe { *context.cast::<Option<i32>>() = Some(error) };
}

/// Whether the system refuses to look. It says nothing as long as nobody has answered its question.
fn denied() -> bool {
    let mut said: Option<i32> = None;
    let context = (&raw mut said).cast();
    let mut service = std::ptr::null_mut();
    // SAFETY: the name ends with a zero, and what the reply writes to lives longer than the service, which is let go
    // of below.
    let r = unsafe { DNSServiceBrowse(&raw mut service, 0, 0, KIND.as_ptr(), null(), reply, context) };
    if r != 0 || service.is_null() {
        return r == DENIED;
    }
    let until = Instant::now() + LOOK;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        // SAFETY: the service is there until it is let go of.
        let mut fd = libc::pollfd { fd: unsafe { DNSServiceRefSockFD(service) }, events: libc::POLLIN, revents: 0 };
        // SAFETY: it is one place, as the count says.
        let ready = unsafe { libc::poll(&raw mut fd, 1, left.as_millis() as i32) };
        // SAFETY: there is something to read, so this doesn't wait. It calls `reply` on this thread.
        if ready <= 0 || unsafe { DNSServiceProcessResult(service) } != 0 {
            break;
        }
        // SAFETY: only `reply` writes to it, and that has returned.
        if unsafe { (&raw const said).read() }.is_some() {
            break;
        }
    }
    // SAFETY: nothing uses the service after this.
    unsafe { DNSServiceRefDeallocate(service) };
    said == Some(DENIED)
}

/// Tells whenever the system begins or stops to keep Warble off the local network.
pub fn watch(wake: Waker<Wake>) {
    let _ = std::thread::Builder::new().name("nearby".into()).spawn(move || {
        let (mut told, mut wait) = (false, Duration::from_secs(60));
        loop {
            let now = denied();
            if now != told {
                told = now;
                tell(&wake, News::Nearby(!now));
            }
            std::thread::sleep(if now { AGAIN } else { wait });
            wait = (wait * 2).min(Duration::from_secs(3600));
        }
    });
}
