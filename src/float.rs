//! A small window of ours above all others, for the panels that come and go.
//! It never takes the keyboard from the program in use.

use std::cell::RefCell;

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{PCWSTR, w};

use crate::{geom::Rect, platform};

/// What the mouse did, in pixels from the corner of the window.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Touch {
    Move(i32, i32),
    Down(i32, i32),
    Up(i32, i32),
    Wheel(i32),
    /// The right button was let go.
    Right,
    Leave,
}

thread_local! {
    static TOUCHES: RefCell<Vec<Touch>> = const { RefCell::new(Vec::new()) };
}

/// Hidden at first. `through`: the mouse does not notice it.
pub fn window(name: PCWSTR, through: bool) -> Result<HWND> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperFloat");
        // Only the first one on this thread or another gets to do it.
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() });
        let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        if through {
            ex |= WS_EX_TRANSPARENT | WS_EX_LAYERED;
        }
        let hwnd = CreateWindowExW(ex, class, name, WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        if through {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        Ok(hwnd)
    }
}

/// Handle what arrived, and tell what the mouse did.
pub fn touches() -> Vec<Touch> {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    TOUCHES.take()
}

/// The monitor at a point, and how many pixels a unit of 1/96 inch has there.
pub fn monitor((x, y): (i32, i32)) -> (Rect, f32) {
    unsafe {
        let m = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut info);
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        let r = info.rcMonitor;
        (Rect::new(r.left, r.top, r.right, r.bottom), dpi as f32 / 96.0)
    }
}

pub fn main_monitor() -> (Rect, f32) {
    let r = platform::monitors().into_iter().find(|m| m.primary).map_or(Rect::default(), |m| m.rect);
    monitor((r.l, r.t))
}

pub fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(key.0 as i32) < 0 }
}

pub fn show(hwnd: HWND, on: bool) {
    unsafe {
        if on {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let _ = ShowWindow(hwnd, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp.0 & 0xffff) as i16 as i32, (lp.0 >> 16 & 0xffff) as i16 as i32);
    let what = match msg {
        WM_MOUSEMOVE => {
            let mut e = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = unsafe { TrackMouseEvent(&mut e) };
            Touch::Move(x, y)
        }
        WM_LBUTTONDOWN => Touch::Down(x, y),
        WM_LBUTTONUP => Touch::Up(x, y),
        WM_MOUSEWHEEL => Touch::Wheel((wp.0 >> 16) as i16 as i32 / 120),
        WM_RBUTTONUP => Touch::Right,
        WM_MOUSELEAVE => Touch::Leave,
        // Whoever moves it also says how large it is there.
        WM_DPICHANGED => return LRESULT(0),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    TOUCHES.with_borrow_mut(|t| t.push(what));
    LRESULT(0)
}
