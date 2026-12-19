//! Win32 glue: find mpv's embedded child window, keep it glued to the video
//! rectangle, and make it click-through so egui receives every mouse event.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    MoveWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_HIDE, SW_SHOW, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

/// Center the window on its monitor and shrink it if it does not fit the work area
/// (matters on scaled displays where the default size can spill off-screen).
pub fn fit_window(main: isize) {
    unsafe {
        let h = to_hwnd(main);
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return;
        }
        let mut wr: RECT = std::mem::zeroed();
        if GetWindowRect(h, &mut wr) == 0 {
            return;
        }
        let work = mi.rcWork;
        let ww = work.right - work.left;
        let wh = work.bottom - work.top;
        let w = (wr.right - wr.left).min(ww - 24);
        let hh = (wr.bottom - wr.top).min(wh - 24);
        let x = work.left + (ww - w) / 2;
        let y = work.top + (wh - hh) / 2;
        SetWindowPos(h, null_hwnd(), x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

// `HWND` is a pointer wrapper in current windows-sys; converting through
// `isize` keeps this module independent of the exact handle representation.
#[inline]
fn to_hwnd(v: isize) -> HWND {
    unsafe { std::mem::transmute_copy(&v) }
}

#[inline]
fn from_hwnd(v: HWND) -> isize {
    unsafe { std::mem::transmute_copy(&v) }
}

fn null_hwnd() -> HWND {
    unsafe { std::mem::zeroed() }
}

pub struct EmbedTarget {
    x: AtomicI32,
    y: AtomicI32,
    w: AtomicI32,
    h: AtomicI32,
    visible: AtomicBool,
}

pub struct Embed {
    target: Arc<EmbedTarget>,
}

impl Embed {
    pub fn new(main: isize) -> Self {
        let target = Arc::new(EmbedTarget {
            x: AtomicI32::new(0),
            y: AtomicI32::new(0),
            w: AtomicI32::new(0),
            h: AtomicI32::new(0),
            visible: AtomicBool::new(false),
        });

        let t = target.clone();
        thread::spawn(move || {
            let class: Vec<u16> = "mpv\0".encode_utf16().collect();
            let main = to_hwnd(main);

            let mut child: isize = 0;
            let mut styled = false;
            let mut last_focus_check = Instant::now() - Duration::from_secs(5);

            loop {
                if child == 0 || unsafe { IsWindow(to_hwnd(child)) } == 0 {
                    let found = unsafe {
                        FindWindowExW(main, null_hwnd(), class.as_ptr(), std::ptr::null())
                    };
                    child = from_hwnd(found);
                    styled = false;
                    if child == 0 {
                        thread::sleep(Duration::from_millis(120));
                        continue;
                    }
                }

                // While the main window is minimised its client origin is moved
                // off-screen; leave the embedded surface alone until it is
                // restored, otherwise mpv gets bogus window moves and flickers.
                if unsafe { IsIconic(main) } != 0 {
                    thread::sleep(Duration::from_millis(16));
                    continue;
                }

                if !styled {
                    let ex = unsafe { GetWindowLongPtrW(to_hwnd(child), GWL_EXSTYLE) };
                    let want = ex
                        | WS_EX_TRANSPARENT as isize
                        | WS_EX_NOACTIVATE as isize;
                    unsafe { SetWindowLongPtrW(to_hwnd(child), GWL_EXSTYLE, want) };
                    styled = true;
                }

                // Compare against the real window state: mpv shows/hides its own
                // window when playback starts and stops, so we re-assert ours.
                let visible = t.visible.load(Ordering::Relaxed);
                let is_visible = unsafe { IsWindowVisible(to_hwnd(child)) } != 0;
                if visible != is_visible {
                    unsafe {
                        ShowWindow(
                            to_hwnd(child),
                            if visible { SW_SHOW } else { SW_HIDE },
                        )
                    };
                }

                // mpv re-fits its window to the parent's whole client area whenever
                // the parent is moved/resized or playback restarts, so compare with
                // the real position every tick and push it back to our rectangle.
                let rect = (
                    t.x.load(Ordering::Relaxed),
                    t.y.load(Ordering::Relaxed),
                    t.w.load(Ordering::Relaxed),
                    t.h.load(Ordering::Relaxed),
                );
                if rect.2 > 0 && rect.3 > 0 {
                    let mut origin = POINT { x: 0, y: 0 };
                    let mut cur = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    unsafe {
                        ClientToScreen(main, &mut origin);
                        GetWindowRect(to_hwnd(child), &mut cur);
                    }
                    let want = RECT {
                        left: origin.x + rect.0,
                        top: origin.y + rect.1,
                        right: origin.x + rect.0 + rect.2,
                        bottom: origin.y + rect.1 + rect.3,
                    };
                    let off = cur.left != want.left
                        || cur.top != want.top
                        || cur.right != want.right
                        || cur.bottom != want.bottom;
                    if off {
                        unsafe {
                            MoveWindow(to_hwnd(child), rect.0, rect.1, rect.2, rect.3, 1)
                        };
                    }
                }

                // Never let the video surface steal keyboard focus from egui.
                if last_focus_check.elapsed() > Duration::from_millis(400) {
                    last_focus_check = Instant::now();
                    if unsafe { GetFocus() } == to_hwnd(child) {
                        unsafe { SetFocus(main) };
                    }
                }

                thread::sleep(Duration::from_millis(16));
            }
        });

        Self { target }
    }

    /// Rectangle in physical pixels, relative to the window's client area.
    pub fn set_rect(&self, x: i32, y: i32, w: i32, h: i32) {
        self.target.x.store(x, Ordering::Relaxed);
        self.target.y.store(y, Ordering::Relaxed);
        self.target.w.store(w.max(0), Ordering::Relaxed);
        self.target.h.store(h.max(0), Ordering::Relaxed);
    }

    pub fn set_visible(&self, visible: bool) {
        self.target.visible.store(visible, Ordering::Relaxed);
    }
}
