//! Windows that stay above others because the user wants it.
//!
//! That one was put there is written on the window itself, so that it can be
//! taken back even when RustPaper crashed meanwhile.

use std::time::{Duration, Instant};

use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
use windows_core::{BOOL, PCWSTR, w};

use crate::{platform, rules, switcher};

const MARK: PCWSTR = w!("RustPaperTop");

#[derive(Clone, Copy, PartialEq, Debug)]
enum Why {
    Key = 1,
    Rule = 2,
    /// A rule wants it there, but the user took it down.
    Not = 3,
}

fn mark(h: HWND) -> Option<Why> {
    match unsafe { GetPropW(h, MARK) }.0 as usize {
        1 => Some(Why::Key),
        2 => Some(Why::Rule),
        3 => Some(Why::Not),
        _ => None,
    }
}

/// Whether it is above others because of us.
pub fn on(h: HWND) -> bool {
    matches!(mark(h), Some(Why::Key | Why::Rule))
}

fn topmost(h: HWND) -> bool {
    unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

fn place(h: HWND, at: HWND) -> bool {
    // Without SWP_NOOWNERZORDER Windows says yes and does nothing.
    unsafe { SetWindowPos(h, Some(at), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS) }.is_ok()
}

fn up(h: HWND, why: Why) -> bool {
    // There by itself, and not ours to take down again.
    if mark(h).is_none() && topmost(h) {
        return false;
    }
    // First of all, and refused where the rest would be too: programs that
    // run as administrator.
    if unsafe { SetPropW(h, MARK, Some(HANDLE(why as isize as _))) }.is_err() {
        return false;
    }
    if !place(h, HWND_TOPMOST) {
        let _ = unsafe { RemovePropW(h, MARK) };
        return false;
    }
    // The first time a program asks for this, Windows may say yes and do
    // nothing. A window that is busy follows later.
    let began = Instant::now();
    while !topmost(h) && began.elapsed() < Duration::from_millis(40) {
        std::thread::sleep(Duration::from_millis(4));
    }
    topmost(h) || place(h, HWND_TOPMOST)
}

fn down(h: HWND) {
    if on(h) {
        place(h, HWND_NOTOPMOST);
    }
    let _ = unsafe { RemovePropW(h, MARK) };
}

/// Put the window in use above others, or back. Which one it was.
pub fn toggle() -> Option<HWND> {
    // It is above everything already, and nothing would get past it.
    if platform::game_in_front() {
        return None;
    }
    let front = platform::front();
    let owner = unsafe { GetAncestor(front, GA_ROOTOWNER) };
    let all = switcher::shown();
    // A dialog goes with the window it belongs to.
    let h = [owner, front].into_iter().find(|h| all.contains(h))?;
    if on(h) {
        down(h);
        if rules::of(h).is_some_and(|r| r.top) {
            let _ = unsafe { SetPropW(h, MARK, Some(HANDLE(Why::Not as isize as _))) };
        }
    } else if !up(h, Why::Key) {
        log::debug!("{} is not ours to keep on top", platform::class_name(h));
        return None;
    }
    Some(h)
}

/// Do what the rules say about a window.
pub fn follow(h: HWND) {
    let wanted = rules::of(h).is_some_and(|r| r.top);
    match mark(h) {
        // Not what fills its monitor: one could not get away from it.
        None if wanted && !fills(h) => drop(up(h, Why::Rule)),
        Some(Why::Rule | Why::Not) if !wanted => down(h),
        _ => {}
    }
}

fn fills(h: HWND) -> bool {
    let mut r = RECT::default();
    if unsafe { IsZoomed(h).as_bool() || GetWindowRect(h, &mut r).is_err() } {
        return false;
    }
    let m = platform::monitor_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

/// Take all of them down, also those an earlier RustPaper left there.
pub fn repair() {
    unsafe extern "system" fn each(h: HWND, _: LPARAM) -> BOOL {
        if mark(h).is_some() {
            down(h);
        }
        true.into()
    }
    let _ = unsafe { EnumWindows(Some(each), LPARAM(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a window of its own that is never shown.
    #[test]
    fn goes_up_and_comes_down_again() {
        unsafe {
            let h = CreateWindowExW(WS_EX_NOACTIVATE, w!("STATIC"), w!("RP top"), WS_OVERLAPPEDWINDOW, 0, 0, 200, 200, None, None, None, None).unwrap();
            assert!(!on(h));
            assert!(up(h, Why::Key));
            assert_eq!((mark(h), topmost(h)), (Some(Why::Key), true));
            down(h);
            assert!(!on(h) && !topmost(h) && mark(h).is_none());
            // One that is up there by itself stays there.
            place(h, HWND_TOPMOST);
            assert!(!up(h, Why::Rule) && mark(h).is_none());
            down(h);
            assert!(topmost(h));
            let _ = DestroyWindow(h);
        }
    }
}
