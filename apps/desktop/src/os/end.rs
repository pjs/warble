// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Windows shuts down, or someone signs out. It tells every window and ends the programs right after that, so whoever
//! talks with this person would wait for them for a while.

use warble_core::Core;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, MSG,
    RegisterClassW, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ENDSESSION, WNDCLASSW,
};
use windows::core::{Result, w};

/// Saves everything and says goodbye when Windows is about to end this program. That works from a thread of its own, also
/// while the windows are busy.
pub fn watch(core: Core) {
    let run = move || {
        if let Err(e) = listen(&core) {
            log::warn!("nobody hears when Windows shuts down: {e}");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("warble-end".into()).spawn(run) {
        log::warn!("nobody hears when Windows shuts down: {e}");
    }
}

fn listen(core: &Core) -> Result<()> {
    let name = w!("WarbleEnd");
    // SAFETY: the class and the window belong to this thread, which runs until the program ends, and so does `core`.
    unsafe {
        let me = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: me.into(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassW(&raw const class);
        // It is never shown. A window that is only for messages wouldn't hear of the end.
        let (none, me) = (WINDOW_EX_STYLE(0), Some(me.into()));
        let window = CreateWindowExW(none, name, None, WINDOW_STYLE(0), 0, 0, 0, 0, None, None, me, None)?;
        SetWindowLongPtrW(window, GWLP_USERDATA, std::ptr::from_ref(core) as isize);
        let mut m = MSG::default();
        while GetMessageW(&raw mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&raw const m);
        }
    }
    Ok(())
}

unsafe extern "system" fn on_message(window: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_ENDSESSION && w.0 != 0 {
        // SAFETY: the pointer is the `core` of `listen`, which is still there, or nothing.
        if let Some(core) = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Core).as_ref() } {
            log::info!("Windows ends Warble");
            core.close();
            crate::start::settled(&super::data_dir());
        }
        return LRESULT(0);
    }
    // SAFETY: what came is passed on as it is.
    unsafe { DefWindowProcW(window, m, w, l) }
}
