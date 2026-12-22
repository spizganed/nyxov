//! The note on Windows: a layered window over the monitor of the foreground
//! window, kept out of every capture.

use std::error::Error;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use nyxov_core::config::Corner;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetMonitorInfoW,
    HBITMAP, HDC, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, SelectObject,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, MSG,
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostThreadMessageW,
    QS_ALLINPUT, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, ShowWindow, ULW_ALPHA,
    UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WM_NULL, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::{Image, MARGIN, Note, SLOT, draw, place};
use crate::lock;

/// The id of the note thread, for [`wake`].
static THREAD: AtomicU32 = AtomicU32::new(0);

/// Interrupt [`wait`]. Too early (no window yet) it does nothing, and `wait`
/// sees the new note by itself.
pub fn wake() {
    // SAFETY: posts a message without pointers. A wrong thread id is an error.
    let _ = unsafe {
        PostThreadMessageW(
            THREAD.load(Ordering::Relaxed),
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
        )
    };
}

/// Serve the window until `until` or a new note.
pub fn wait(until: Instant) {
    while lock(&SLOT).next.is_none() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let mut msg = MSG::default();
        // SAFETY: no handles, and msg is a valid MSG for each call.
        unsafe {
            let millis = left.as_millis() as u32 + 1;
            MsgWaitForMultipleObjectsEx(None, millis, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: a valid bitmap of ours, no longer selected in a DC.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

struct Dc(HDC);

impl Drop for Dc {
    fn drop(&mut self) {
        // SAFETY: a valid memory DC of ours.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// A note on the screen. Its drop, on the thread that opened it, closes it.
pub struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: a window of this thread. An error means it is gone already.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

impl Window {
    pub fn open(corner: Corner, note: Note) -> Result<Self, Box<dyn Error>> {
        // SAFETY: no preconditions. It affects only this thread.
        unsafe {
            THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut dpi_y) = (96, 96);
        // SAFETY: without a foreground window this gives the primary monitor.
        // info has its size set, and the pointers are to live locals.
        unsafe {
            let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            GetMonitorInfoW(monitor, &mut info).ok()?;
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y)?;
        }
        let scale = dpi as f32 / 96.0;
        let image = draw(note, scale)?;
        let r = info.rcMonitor;
        let (x, y) = place(
            corner,
            [r.left, r.top, r.right - r.left, r.bottom - r.top],
            (image.width, image.height),
            (MARGIN * scale) as i32,
        );

        // SAFETY: a system window class and static strings.
        let window = Self(unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TRANSPARENT,
                w!("STATIC"),
                w!("nyxov-note"),
                WS_POPUP,
                x,
                y,
                image.width,
                image.height,
                None,
                None,
                None,
                None,
            )
        }?);
        if std::env::var_os("NYXOV_OVERLAY_EXCLUDE").is_none_or(|v| v != "0") {
            // SAFETY: a valid window of this process.
            if let Err(e) = unsafe { SetWindowDisplayAffinity(window.0, WDA_EXCLUDEFROMCAPTURE) } {
                // Before Windows 10 2004. The note shows, also in the clip.
                log::warn!("on-screen note: not kept out of the capture: {e}");
            }
        }
        window.paint(&image, x, y)?;
        // SAFETY: a valid window of this thread.
        let _ = unsafe { ShowWindow(window.0, SW_SHOWNOACTIVATE) };
        Ok(window)
    }

    /// Give `image` to the system, which keeps its own copy.
    fn paint(&self, image: &Image, x: i32, y: i32) -> Result<(), Box<dyn Error>> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: image.width,
                // Negative: rows from the top.
                biHeight: -image.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: info describes a 32-bit bitmap, and bits is a live local.
        let bitmap =
            Bitmap(unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }?);
        // SAFETY: on success bits has width * height * 4 bytes, the size of
        // `pixels`.
        unsafe {
            std::ptr::copy_nonoverlapping(image.pixels.as_ptr(), bits.cast(), image.pixels.len());
        }
        // Declared after the bitmap: the DC goes first and lets go of it.
        // SAFETY: no preconditions.
        let dc = Dc(unsafe { CreateCompatibleDC(None) });
        if dc.0.is_invalid() {
            return Err("no memory DC".into());
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE {
            cx: image.width,
            cy: image.height,
        };
        // SAFETY: valid handles of ours, and pointers to live locals.
        unsafe {
            SelectObject(dc.0, bitmap.0.into());
            UpdateLayeredWindow(
                self.0,
                None,
                Some(&POINT { x, y }),
                Some(&size),
                Some(dc.0),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
        }
        Ok(())
    }
}
