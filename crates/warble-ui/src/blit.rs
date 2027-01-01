// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Puts pixels straight into a window, as long as there is no graphics card to do it.

use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

/// Whether [`show`] knows the way into this window. On Windows, nothing shows through what it draws.
pub fn can(on: &Window, clear: bool) -> bool {
    match on.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(_)) => !clear,
        Ok(RawWindowHandle::Xlib(_) | RawWindowHandle::Wayland(_)) => true,
        _ => false,
    }
}

/// Shows pixels until the graphics card does. What a window shows has to be kept until something else is shown.
#[derive(Default)]
pub struct Blit {
    #[cfg(all(unix, not(target_os = "macos")))]
    wayland: Option<wayland::Way>,
}

impl Blit {
    /// Shows these pixels in a window, blue first. Says whether that worked.
    #[cfg(windows)]
    pub fn show(&mut self, on: &Window, all: &[[u8; 4]], w: u32, h: u32) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GdiFlush, GetDC, ReleaseDC, SetDIBitsToDevice,
        };
        let Ok(RawWindowHandle::Win32(to)) = on.window_handle().map(|h| h.as_raw()) else { return false };
        if all.is_empty() || all.len() != (w * h) as usize {
            return false;
        }
        let to = HWND(to.hwnd.get() as *mut std::ffi::c_void);
        let about = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                // The first row is the top one.
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the window is open, and there are as many pixels as the header says.
        unsafe {
            let dc = GetDC(Some(to));
            if dc.is_invalid() {
                return false;
            }
            let rows =
                SetDIBitsToDevice(dc, 0, 0, w, h, 0, 0, 0, h, all.as_ptr().cast(), &raw const about, DIB_RGB_COLORS);
            let _ = GdiFlush();
            ReleaseDC(Some(to), dc);
            rows != 0
        }
    }

    /// Shows these pixels in a window, blue first. Says whether that worked.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub fn show(&mut self, on: &Window, all: &[[u8; 4]], w: u32, h: u32) -> bool {
        if all.is_empty() || all.len() != (w * h) as usize {
            return false;
        }
        if !matches!(on.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_))) {
            return x11(on, all, w, h);
        }
        let shown = match &mut self.wayland {
            Some(way) if way.of == on.id() => way.show(all, w, h),
            none => wayland::Way::to(on).and_then(|way| none.insert(way).show(all, w, h)),
        };
        shown.inspect_err(|e| log::warn!("the first picture can't be shown: {e}")).is_ok()
    }

    /// A Mac opens its graphics card quickly.
    #[cfg(target_os = "macos")]
    pub fn show(&mut self, _: &Window, _: &[[u8; 4]], _: u32, _: u32) -> bool {
        false
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn x11(on: &Window, all: &[[u8; 4]], w: u32, h: u32) -> bool {
    use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    use x11_dl::xlib::{Xlib, ZPixmap};
    let (Ok(to), Ok(there)) = (on.window_handle(), on.display_handle()) else { return false };
    let (RawWindowHandle::Xlib(to), RawDisplayHandle::Xlib(there)) = (to.as_raw(), there.as_raw()) else {
        return false;
    };
    let (Some(there), Ok(x)) = (there.display, Xlib::open()) else { return false };
    if all.is_empty() || all.len() != (w * h) as usize {
        return false;
    }
    let there = there.as_ptr().cast();
    // SAFETY: the window and the connection are open as long as `on` lives. The image only borrows the pixels, so they are
    // taken out of it before it goes.
    unsafe {
        let mut about = std::mem::zeroed();
        if (x.XGetWindowAttributes)(there, to.window, &raw mut about) == 0 || about.depth < 24 {
            return false;
        }
        let data = all.as_ptr().cast_mut().cast();
        let depth = about.depth as u32;
        let image = (x.XCreateImage)(there, about.visual, depth, ZPixmap, 0, data, w, h, 32, (w * 4) as i32);
        if image.is_null() {
            return false;
        }
        (*image).byte_order = x11_dl::xlib::LSBFirst;
        let gc = (x.XCreateGC)(there, to.window, 0, std::ptr::null_mut());
        (x.XPutImage)(there, to.window, gc, image, 0, 0, 0, 0, w, h);
        (x.XFreeGC)(there, gc);
        (*image).data = std::ptr::null_mut();
        (x.XDestroyImage)(image);
        (x.XFlush)(there);
    }
    true
}

#[cfg(all(unix, not(target_os = "macos")))]
mod wayland {
    use std::io::Write;
    use std::os::fd::AsFd;

    use wayland_backend::client::{Backend, ObjectId};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_buffer::WlBuffer;
    use wayland_client::protocol::wl_registry::WlRegistry;
    use wayland_client::protocol::wl_shm::{Format, WlShm};
    use wayland_client::protocol::wl_shm_pool::WlShmPool;
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
    use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use winit::window::{Window, WindowId};

    type Res<T> = Result<T, Box<dyn std::error::Error>>;

    pub struct Nothing;

    impl Dispatch<WlRegistry, GlobalListContents> for Nothing {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    wayland_client::delegate_noop!(Nothing: ignore WlShm);
    wayland_client::delegate_noop!(Nothing: ignore WlShmPool);
    wayland_client::delegate_noop!(Nothing: ignore WlBuffer);

    /// The way into a window on Wayland, which reads the pixels from memory that both sides can see.
    pub struct Way {
        all: Connection,
        queue: EventQueue<Nothing>,
        shm: WlShm,
        surface: WlSurface,
        pub of: WindowId,
        /// The last two pictures. The desktop may still be looking at them.
        kept: Vec<WlBuffer>,
    }

    impl Way {
        pub fn to(w: &Window) -> Res<Self> {
            let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) =
                (w.display_handle()?.as_raw(), w.window_handle()?.as_raw())
            else {
                return Err("this isn't Wayland".into());
            };
            // SAFETY: both belong to the window, which outlives this.
            let (all, surface) = unsafe {
                let all = Connection::from_backend(Backend::from_foreign_display(d.display.as_ptr().cast()));
                (all, ObjectId::from_ptr(WlSurface::interface(), s.surface.as_ptr().cast())?)
            };
            let surface = WlSurface::from_id(&all, surface)?;
            let (globals, queue) = registry_queue_init::<Nothing>(&all)?;
            let shm = globals.bind(&queue.handle(), 1..=1, ())?;
            Ok(Self { all, queue, shm, surface, of: w.id(), kept: vec![] })
        }

        pub fn show(&mut self, pixels: &[[u8; 4]], w: u32, h: u32) -> Res<()> {
            let bytes: &[u8] = bytemuck::cast_slice(pixels);
            let (w, h, size) = (i32::try_from(w)?, i32::try_from(h)?, i32::try_from(bytes.len())?);
            let mut file = std::fs::File::from(rustix::fs::memfd_create("warble", rustix::fs::MemfdFlags::CLOEXEC)?);
            file.write_all(bytes)?;
            let at = self.queue.handle();
            let pool = self.shm.create_pool(file.as_fd(), size, &at, ());
            let buffer = pool.create_buffer(0, w, h, w * 4, Format::Argb8888, &at, ());
            pool.destroy();
            self.surface.attach(Some(&buffer), 0, 0);
            self.surface.damage(0, 0, i32::MAX, i32::MAX);
            self.surface.commit();
            self.all.flush()?;
            self.kept.push(buffer);
            while self.kept.len() > 2 {
                self.kept.remove(0).destroy();
            }
            Ok(())
        }
    }

    impl Drop for Way {
        fn drop(&mut self) {
            self.kept.drain(..).for_each(|b| b.destroy());
            let _ = self.all.flush();
        }
    }
}
