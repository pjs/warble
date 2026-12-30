// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Windows tells every program about raw input. Nothing is blocked, so the game still gets it.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use windows::Win32::Devices::HumanInterfaceDevice::{
    HID_USAGE_GENERIC_KEYBOARD, HID_USAGE_GENERIC_MOUSE, HID_USAGE_PAGE_GENERIC,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevation, TokenElevationType,
    TokenElevationTypeLimited,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_CHAR, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE,
    RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_STYLE, GWLP_USERDATA, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, HWND_MESSAGE, MSG,
    PostThreadMessageW, RegisterClassW, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_QUIT, WNDCLASSW,
    WS_CAPTION,
};
use windows::core::{Result, w};

type Tell = Box<dyn FnMut(&str, bool) + Send>;

/// Hears keys and mouse buttons until it is dropped.
pub struct Listener {
    what: (bool, bool),
    thread: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Listener {
    pub fn start(keys: bool, mouse: bool, tell: impl FnMut(&str, bool) + Send + 'static) -> Result<Self> {
        let (tx, rx) = channel();
        let tell: Tell = Box::new(tell);
        let run = move || {
            if let Err(e) = listen(keys, mouse, tell, &tx) {
                let _ = tx.send(Err(e));
            }
        };
        let join = std::thread::Builder::new().name("shortcuts".into()).spawn(run)?;
        let thread = rx.recv().unwrap_or_else(|_| Err(windows::core::Error::from_thread()))?;
        Ok(Self { what: (keys, mouse), thread, join: Some(join) })
    }

    pub fn what(&self) -> (bool, bool) {
        self.what
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the thread ends its loop on this, whatever else it does.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn listen(keys: bool, mouse: bool, tell: Tell, ready: &Sender<Result<u32>>) -> Result<()> {
    let mut tell = tell;
    let name = w!("WarbleShortcuts");
    // SAFETY: the class and the window belong to this thread, and `tell` lives longer than the window.
    unsafe {
        let me = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: me.into(),
            lpszClassName: name,
            ..Default::default()
        };
        // A second time it is there already, which is fine.
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            name,
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(me.into()),
            None,
        )?;
        SetWindowLongPtrW(window, GWLP_USERDATA, (&raw mut tell) as isize);
        let device = |usage, on: bool| RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: usage,
            dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
            hwndTarget: if on { window } else { HWND::default() },
        };
        let all = [(HID_USAGE_GENERIC_KEYBOARD, keys), (HID_USAGE_GENERIC_MOUSE, mouse)];
        let size = size_of::<RAWINPUTDEVICE>() as u32;
        let on: Vec<_> = all.iter().filter(|a| a.1).map(|a| device(a.0, true)).collect();
        RegisterRawInputDevices(&on, size)?;
        let _ = ready.send(Ok(GetCurrentThreadId()));
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&m);
        }
        let off: Vec<_> = all.iter().filter(|a| a.1).map(|a| device(a.0, false)).collect();
        let _ = RegisterRawInputDevices(&off, size);
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        DestroyWindow(window)
    }
}

unsafe extern "system" fn on_message(window: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_INPUT {
        // SAFETY: the pointer is the `tell` of `listen`, which runs on this very thread, or nothing.
        let tell = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *mut Tell).as_mut() };
        if let Some(tell) = tell {
            // SAFETY: a raw input message carries this handle.
            if let Some((name, down)) = unsafe { read(HRAWINPUT(l.0 as *mut c_void)) } {
                tell(&name, down);
            }
        }
    }
    // SAFETY: every message ends here, as Windows wants it.
    unsafe { DefWindowProcW(window, m, w, l) }
}

unsafe fn read(h: HRAWINPUT) -> Option<(String, bool)> {
    let mut r = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: the buffer is as large as `size` says. Keyboards and mice never send more than that.
    let n = unsafe {
        GetRawInputData(h, RID_INPUT, Some((&raw mut r).cast()), &mut size, size_of::<RAWINPUTHEADER>() as u32)
    };
    if n == u32::MAX || n == 0 {
        return None;
    }
    if r.header.dwType == RIM_TYPEKEYBOARD.0 {
        // SAFETY: the type says which part of the union is there.
        let k = unsafe { r.data.keyboard };
        Some((name(k.VKey, k.MakeCode, u32::from(k.Flags) & 2 != 0)?, u32::from(k.Flags) & 1 == 0))
    } else if r.header.dwType == RIM_TYPEMOUSE.0 {
        // SAFETY: as above.
        let b = unsafe { r.data.mouse.Anonymous.Anonymous.usButtonFlags };
        let (n, down) = match b & 0x3f0 {
            0x10 => ("Middle mouse", true),
            0x20 => ("Middle mouse", false),
            0x40 => ("Mouse 4", true),
            0x80 => ("Mouse 4", false),
            0x100 => ("Mouse 5", true),
            0x200 => ("Mouse 5", false),
            _ => return None,
        };
        Some((n.into(), down))
    } else {
        None
    }
}

/// What the settings call a key.
fn name(key: u16, scan: u16, second: bool) -> Option<String> {
    Some(match key {
        // Shift has no mark for its side, only a place on the keyboard.
        // SAFETY: a plain lookup.
        0x10 if unsafe { MapVirtualKeyW(scan.into(), MAPVK_VSC_TO_VK_EX) } == 0xa1 => "Right Shift".into(),
        0x10 | 0xa0 => "Left Shift".into(),
        0xa1 => "Right Shift".into(),
        0x11 if second => "Right Ctrl".into(),
        0x11 | 0xa2 => "Left Ctrl".into(),
        0xa3 => "Right Ctrl".into(),
        0x12 if second => "Right Alt".into(),
        0x12 | 0xa4 => "Left Alt".into(),
        0xa5 => "Right Alt".into(),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0d if second => "Num Enter".into(),
        0x0d => "Enter".into(),
        0x13 => "Pause".into(),
        0x14 => "Caps Lock".into(),
        0x1b => "Escape".into(),
        0x20 => "Space".into(),
        // Without its mark, an arrow is a number pad key while Num Lock is off.
        0x2d if !second => "Num 0".into(),
        0x23 if !second => "Num 1".into(),
        0x28 if !second => "Num 2".into(),
        0x22 if !second => "Num 3".into(),
        0x25 if !second => "Num 4".into(),
        0x0c => "Num 5".into(),
        0x27 if !second => "Num 6".into(),
        0x24 if !second => "Num 7".into(),
        0x26 if !second => "Num 8".into(),
        0x21 if !second => "Num 9".into(),
        0x21 => "Page Up".into(),
        0x22 => "Page Down".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2c => "Print Screen".into(),
        0x2d => "Insert".into(),
        0x2e => "Delete".into(),
        0x5d => "Menu".into(),
        0x60..=0x69 => format!("Num {}", key - 0x60),
        0x6a => "Num *".into(),
        0x6b => "Num +".into(),
        0x6d => "Num -".into(),
        0x6f => "Num /".into(),
        0x70..=0x87 => format!("F{}", key - 0x70 + 1),
        0x91 => "Scroll Lock".into(),
        0xff => return None,
        _ => {
            // The top bit marks keys that wait for a second one, such as an accent.
            // SAFETY: a plain lookup.
            let c = unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_CHAR) } & 0x7fff_ffff;
            let c = char::from_u32(c).filter(|c| !c.is_control())?;
            c.to_uppercase().to_string()
        }
    })
}

/// Looks out for games that run as administrator.
pub struct Peek(Arc<AtomicBool>);

impl Peek {
    pub fn start(mut tell: impl FnMut(Option<String>) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let end = stop.clone();
        let _ = std::thread::Builder::new().name("games".into()).spawn(move || {
            while !end.load(Ordering::Relaxed) {
                if let Some(game) = hides_keys() {
                    tell(game);
                    // Once is enough.
                    return;
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        });
        Self(stop)
    }
}

impl Drop for Peek {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Whether a window fills its screen the way games do. One with a title bar can lie over all of it by chance.
fn is_full(w: HWND) -> bool {
    let (mut r, mut m) =
        (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
    // SAFETY: both structs are as large as they say.
    let ok = unsafe {
        GetWindowRect(w, &mut r).is_ok()
            && GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut m).as_bool()
            && GetWindowLongPtrW(w, GWL_STYLE) as u32 & WS_CAPTION.0 != WS_CAPTION.0
    };
    let s = m.rcMonitor;
    ok && r.left <= s.left && r.top <= s.top && r.right >= s.right && r.bottom >= s.bottom
}

/// The title of the game in front, if it fills the screen and runs as administrator while this program doesn't.
fn hides_keys() -> Option<Option<String>> {
    // SAFETY: every handle is checked before it is used, and closed again.
    unsafe {
        let w = GetForegroundWindow();
        if w.is_invalid() || !is_full(w) {
            return None;
        }
        let mut id = 0;
        GetWindowThreadProcessId(w, Some(&mut id));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let high = is_elevated(p);
        let _ = CloseHandle(p);
        // An ordinary program isn't even allowed to look at the rights of one that has more.
        if !high.unwrap_or(true) {
            return None;
        }
        let mut t = [0; 128];
        let n = GetWindowTextW(w, &mut t);
        let title = String::from_utf16_lossy(&t[..n.max(0) as usize]).trim().to_owned();
        Some((!title.is_empty()).then_some(title))
    }
}

/// Whether this account can have programs that run as administrator, which the helper has to be.
pub fn is_admin() -> bool {
    let mut token = HANDLE::default();
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut n = 0;
    // SAFETY: the buffer is as large as it says, and the token is closed again. The process's own handle needs no closing.
    unsafe {
        let me = GetCurrentProcess();
        if OpenProcessToken(me, TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let size = size_of::<TOKEN_ELEVATION_TYPE>() as u32;
        let r = GetTokenInformation(token, TokenElevationType, Some((&raw mut kind).cast()), size, &mut n);
        let _ = CloseHandle(token);
        // An administrator's programs run with less at first. For anyone else there is nothing more to get.
        r.is_err() || kind == TokenElevationTypeLimited || is_elevated(me).unwrap_or(true)
    }
}

unsafe fn is_elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    let mut e = TOKEN_ELEVATION::default();
    let mut n = 0;
    // SAFETY: the buffer is as large as it says, and the token is closed again.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let r = GetTokenInformation(token, TokenElevation, Some((&raw mut e).cast()), size, &mut n);
        let _ = CloseHandle(token);
        r.ok()?;
    }
    Some(e.TokenIsElevated != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(name(0x4d, 0x32, false).as_deref(), Some("M"));
        assert_eq!(name(0x74, 0x3f, false).as_deref(), Some("F5"));
        assert_eq!(name(0x11, 0x1d, true).as_deref(), Some("Right Ctrl"));
        assert_eq!(name(0x10, 0x36, false).as_deref(), Some("Right Shift"));
        assert_eq!(name(0x65, 0x4c, false).as_deref(), Some("Num 5"));
        assert_eq!(name(0xff, 0, false), None);
    }

    #[test]
    fn starts_and_stops() {
        for _ in 0..2 {
            let l = Listener::start(true, true, |_, _| {}).unwrap();
            assert_eq!(l.what(), (true, true));
        }
    }
}
