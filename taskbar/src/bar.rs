//! The windows of the taskbars: how tall they are, and how they slide in and
//! out when Windows hides them.
//!
//! Windows moves one that hides itself in about 14 steps of 30 ms. We see each
//! step before it happens, do the whole way at the pace of the screen when the
//! first one comes, and leave nothing to do for the others.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmFlush, Gdi::*},
    System::Threading::GetCurrentThreadId,
    UI::{HiDpi::GetDpiForWindow, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, w};

use crate::HEIGHT;

const ID: usize = 0x5250;
const IN: Duration = Duration::from_millis(170);
const OUT: Duration = Duration::from_millis(140);

thread_local! {
    /// The height asked for, and whether we slide.
    static WISH: Cell<(u32, bool)> = const { Cell::new((HEIGHT, false)) };
    /// We are moving one ourselves.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// The taskbars of this thread. RustPaper has windows of that name too.
pub fn all() -> Vec<HWND> {
    let mut bars = Vec::new();
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut last = None;
        while let Ok(h) = unsafe { FindWindowExW(None, last, class, None) } {
            if unsafe { GetWindowThreadProcessId(h, None) == GetCurrentThreadId() } {
                bars.push(h);
            }
            last = Some(h);
        }
    }
    bars
}

/// Of the sharpest screen with a bar.
pub fn dpi() -> u32 {
    all().into_iter().map(|h| unsafe { GetDpiForWindow(h) }).max().unwrap_or(96).max(96)
}

/// The narrowest bar, in units of 1/96 inch.
pub fn wide() -> u32 {
    let wide = |h: HWND| (rect(h).right - rect(h).left).max(0) as u32 * 96 / unsafe { GetDpiForWindow(h) }.max(96);
    all().into_iter().map(wide).min().unwrap_or(1920)
}

fn screen(h: HWND) -> MONITORINFO {
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m);
    }
    m
}

fn tall(h: HWND, height: u32) -> i32 {
    (height * unsafe { GetDpiForWindow(h) }.max(96)).div_ceil(96) as i32
}

fn rect(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    r
}

fn hides() -> bool {
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 & ABS_AUTOHIDE != 0 }
}

/// Make all bars this tall. Asking again finds those of new monitors.
pub fn shape(height: u32, quick: bool) {
    let before = WISH.replace((height, quick));
    let ours = height != HEIGHT || quick;
    if !ours && before == (HEIGHT, false) {
        return;
    }
    for h in all() {
        unsafe {
            if ours {
                let _ = SetWindowSubclass(h, Some(proc), ID, 0);
            }
            let (r, m, high) = (rect(h), screen(h).rcMonitor, tall(h, height));
            // Only those at the bottom, where Windows 11 has them.
            let shown = r.bottom == m.bottom;
            if r.bottom - r.top != high && r.bottom >= m.bottom && (height != HEIGHT || before.0 != HEIGHT) {
                BUSY.set(true);
                let y = if shown { m.bottom - high } else { r.top };
                let _ = SetWindowPos(h, None, r.left, y, r.right - r.left, high, SWP_NOZORDER | SWP_NOACTIVATE);
                BUSY.set(false);
            }
            if height != HEIGHT || before.0 != HEIGHT {
                room(h, high);
            }
            if !ours {
                let _ = RemoveWindowSubclass(h, Some(proc), ID);
            }
        }
    }
}

/// Maximized windows end where the bar begins.
fn room(h: HWND, high: i32) {
    if hides() {
        return;
    }
    let m = screen(h);
    let mut work = m.rcWork;
    work.bottom = m.rcMonitor.bottom - high;
    if work.bottom != m.rcWork.bottom && m.rcWork.bottom > m.rcMonitor.top {
        unsafe {
            let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut work as *mut _ as _), SPIF_SENDCHANGE);
        }
    }
}

/// Where a bar is after part `t` of its way, slower towards the end.
fn along(from: i32, to: i32, t: f32) -> i32 {
    from + ((to - from) as f32 * (1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3))).round() as i32
}

fn slide(h: HWND, x: i32, from: i32, to: i32) {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), Default::default());
    }
    if !on.as_bool() || from == to {
        return;
    }
    let (start, long) = (Instant::now(), if to < from { IN } else { OUT });
    BUSY.set(true);
    let mut last = from;
    while start.elapsed() < long {
        let y = along(from, to, start.elapsed().as_secs_f32() / long.as_secs_f32());
        if y != last {
            last = y;
            unsafe {
                let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING);
            }
        }
        // Waits for the next picture; a screen that is off has none.
        if unsafe { DwmFlush() }.is_err() {
            break;
        }
    }
    BUSY.set(false);
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    let done = unsafe { DefSubclassProc(h, msg, wp, lp) };
    if msg == WM_WINDOWPOSCHANGING && lp.0 != 0 {
        let p = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
        let ((height, quick), r, m) = (WISH.get(), rect(h), screen(h).rcMonitor);
        // At another edge it is not the one we know.
        if r.bottom < m.bottom {
            return done;
        }
        let high = tall(h, height);
        let (top, away) = (m.bottom - high, m.bottom - tall(h, 2).max(2));
        // Where Explorer would show its own.
        let usual = p.flags.0 & SWP_NOSIZE.0 == 0 && p.cy == tall(h, HEIGHT) && p.y == m.bottom - p.cy;
        if height != HEIGHT || BUSY.get() {
            // Explorer insists on its own height just before.
            p.flags.0 &= !SWP_NOSIZE.0;
            (p.cx, p.cy) = (r.right - r.left, high);
        }
        if usual && height != HEIGHT {
            crate::again();
        }
        if BUSY.get() || p.flags.0 & SWP_NOMOVE.0 != 0 {
            return done;
        }
        // Shown is one step to its place, hiding many to beyond it.
        if usual || height != HEIGHT && p.y < top {
            p.y = top;
        }
        if quick && unsafe { IsWindowVisible(h) }.as_bool() {
            if p.y > top && p.y < away {
                slide(h, r.left, r.top, away);
                p.y = away;
            } else if p.y == top && r.top >= away {
                slide(h, r.left, r.top, top);
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrives_and_never_turns_back() {
        let way: Vec<i32> = (0..=20).map(|i| along(1078, 1032, i as f32 / 20.0)).collect();
        assert_eq!((way[0], way[20]), (1078, 1032));
        assert!(way.windows(2).all(|w| w[1] <= w[0]));
    }
}
