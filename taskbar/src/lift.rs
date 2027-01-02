//! Less room for the top of a folder window.
//!
//! Explorer gives the tabs, the address and the toolbar a fixed height,
//! whatever they really take. A look that needs less says so, and the list of
//! files moves up by that much.

use windows::Win32::{
    Foundation::*,
    UI::{HiDpi::GetDpiForWindow, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, w};

const ID: usize = 0x5250_4c46;

/// How a place changes: top, height. Full screen has no top to take from.
fn moved(list: bool, y: i32, high: i32, by: i32) -> Option<(i32, i32)> {
    if list { (y > by * 2).then_some((y - by, high + by)) } else { (high > by * 2).then_some((y, high - by)) }
}

fn is_list(h: HWND) -> Option<bool> {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut name) } as usize;
    match String::from_utf16_lossy(&name[..n]).as_str() {
        "ShellTabWindowClass" => Some(true),
        "Microsoft.UI.Content.DesktopChildSiteBridge" => Some(false),
        _ => None,
    }
}

/// How far it is from where Explorer wanted it.
fn lifted(h: HWND) -> i32 {
    unsafe { GetPropW(h, w!("RustPaperLift")).0 as isize as i32 }
}

fn remember(h: HWND, by: i32) {
    unsafe {
        if by == 0 {
            let _ = RemovePropW(h, w!("RustPaperLift"));
        } else {
            let _ = SetPropW(h, w!("RustPaperLift"), Some(HANDLE(by as isize as _)));
        }
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, units: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_WINDOWPOSCHANGING if lp.0 != 0 => {
                let p = &mut *(lp.0 as *mut WINDOWPOS);
                let (places, sizes) = (!p.flags.contains(SWP_NOMOVE), !p.flags.contains(SWP_NOSIZE));
                let list = is_list(h) == Some(true);
                if places && sizes {
                    let by = units as i32 * GetDpiForWindow(h) as i32 / 96;
                    let new = moved(list, p.y, p.cy, by);
                    (p.y, p.cy) = new.unwrap_or((p.y, p.cy));
                    remember(h, if new.is_some() { by } else { 0 });
                } else if list {
                    // Only half of it is new; the other half stays as it is.
                    p.y -= if places { lifted(h) } else { 0 };
                    p.cy += if sizes { lifted(h) } else { 0 };
                } else if sizes {
                    p.cy -= lifted(h);
                }
            }
            WM_NCDESTROY => {
                remember(h, 0);
                let _ = RemovePropW(h, w!("RustPaperLiftBy"));
                let _ = RemoveWindowSubclass(h, Some(proc), ID);
            }
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

/// For the windows of this thread, in units of 1/96 inch. 0 is as usual.
pub fn lift(by: u32) {
    unsafe extern "system" fn top(h: HWND, by: LPARAM) -> BOOL {
        unsafe {
            let (mut name, mut at) = ([0u16; 32], None);
            let n = GetClassNameW(h, &mut name) as usize;
            if String::from_utf16_lossy(&name[..n]) == "CabinetWClass" {
                while let Ok(c) = FindWindowExW(Some(h), at, None, None) {
                    at = Some(c);
                    if let Some(list) = is_list(c) {
                        one(h, c, list, by.0 as u32);
                    }
                }
            }
            true.into()
        }
    }
    unsafe {
        let _ = EnumThreadWindows(windows::Win32::System::Threading::GetCurrentThreadId(), Some(top), LPARAM(by as isize));
    }
}

unsafe fn one(parent: HWND, h: HWND, list: bool, by: u32) {
    unsafe {
        // What it was told last. Windows has a question for that, but not
        // every program can ask it.
        if GetPropW(h, w!("RustPaperLiftBy")).0 as usize == by as usize {
            return;
        }
        // Where Explorer wants it.
        let (mut r, was) = (RECT::default(), lifted(h));
        if GetWindowRect(h, &mut r).is_err() {
            return;
        }
        let mut at = POINT { x: r.left, y: r.top };
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(parent, &mut at);
        let (y, high) = if list { (at.y + was, r.bottom - r.top - was) } else { (at.y, r.bottom - r.top + was) };
        remember(h, 0);
        if by == 0 {
            let _ = RemovePropW(h, w!("RustPaperLiftBy"));
            let _ = RemoveWindowSubclass(h, Some(proc), ID);
        } else {
            let _ = SetPropW(h, w!("RustPaperLiftBy"), Some(HANDLE(by as usize as _)));
            let _ = SetWindowSubclass(h, Some(proc), ID, by as usize);
        }
        let _ = SetWindowPos(h, None, at.x, y, r.right - r.left, high, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_room_to_the_files() {
        assert_eq!(moved(true, 136, 500, 48), Some((88, 548)));
        assert_eq!(moved(false, 0, 134, 48), Some((0, 86)));
        // Full screen, and a top that is hidden.
        assert_eq!((moved(true, 0, 1440, 48), moved(false, 0, 0, 48)), (None, None));
    }

    #[test]
    fn a_window_goes_there_and_back() {
        unsafe {
            let h = |class, parent| CreateWindowExW(WINDOW_EX_STYLE(0), class, None, if parent == HWND::default() { WS_POPUP } else { WS_CHILD }, 0, 0, 900, 700, Some(parent), None, None, None).unwrap();
            for c in [w!("RpTestTop"), w!("ShellTabWindowClass")] {
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: c, ..Default::default() });
            }
            let top = h(w!("RpTestTop"), HWND::default());
            let list = h(w!("ShellTabWindowClass"), top);
            let put = |y, high| SetWindowPos(list, None, 0, y, 900, high, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            let now = || { let mut r = RECT::default(); GetWindowRect(list, &mut r).unwrap(); (r.top, r.bottom - r.top) };
            let by = 48 * GetDpiForWindow(list) as i32 / 96;
            put(200, 400);
            one(top, list, true, 48);
            assert_eq!(now(), (200 - by, 400 + by));
            one(top, list, true, 48);
            put(200, 300);
            assert_eq!(now(), (200 - by, 300 + by));
            put(0, 700);
            assert_eq!(now(), (0, 700));
            put(200, 300);
            one(top, list, true, 0);
            assert_eq!(now(), (200, 300));
            DestroyWindow(top).unwrap();
        }
    }

    unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }
}
