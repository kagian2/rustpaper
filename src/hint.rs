//! A soft rectangle where a window that is dragged will go, see `tile.rs`.

use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};
use windows_core::w;

use crate::{
    colors::{self, Rgb},
    geom::Rect,
};

/// How solid it is, of 255.
const SOLID: f32 = 84.0;

struct View {
    hwnd: HWND,
    brush: HBRUSH,
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(self.brush.into());
        }
    }
}

/// Exists only during a drag, on one thread.
#[derive(Default)]
pub struct Hint {
    view: Option<View>,
    now: [f32; 4],
    to: [f32; 4],
    seen: f32,
    wanted: bool,
}

impl Hint {
    /// Go there, right behind the window that is dragged.
    pub fn show(&mut self, r: Rect, color: Rgb, behind: HWND) {
        self.to = [r.l, r.t, r.r, r.b].map(|v| v as f32);
        if !self.wanted {
            // It comes where it is needed, and does not fly in from the last place.
            self.now = self.to;
        }
        self.wanted = true;
        if self.view.is_none() {
            self.view = view(color);
        }
        if let Some(v) = &self.view {
            self.put(v, Some(behind));
        }
    }

    /// There is nothing to show for now.
    pub fn fade(&mut self) {
        self.wanted = false;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn put(&self, v: &View, behind: Option<HWND>) {
        let [l, t, r, b] = self.now.map(|v| v.round() as i32);
        let z = if behind.is_some() { SET_WINDOW_POS_FLAGS(0) } else { SWP_NOZORDER };
        let _ = unsafe { SetWindowPos(v.hwnd, behind, l, t, r - l, b - t, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW | z) };
    }

    /// One step of its way. True while there are more.
    pub fn step(&mut self) -> bool {
        let Some(v) = &self.view else { return false };
        let goal = if self.wanted { SOLID } else { 0.0 };
        let far = self.now.iter().zip(&self.to).any(|(a, b)| a != b);
        if far {
            for (a, b) in self.now.iter_mut().zip(self.to) {
                *a = if (b - *a).abs() < 1.5 { b } else { *a + (b - *a) * 0.34 };
            }
            self.put(v, None);
        }
        if self.seen != goal {
            self.seen += (goal - self.seen).clamp(-21.0, 21.0);
            let _ = unsafe { SetLayeredWindowAttributes(v.hwnd, COLORREF(0), self.seen as u8, LWA_ALPHA) };
        }
        if self.seen == 0.0 && !self.wanted {
            self.clear();
            return false;
        }
        far || self.seen != goal
    }
}

fn view(color: Rgb) -> Option<View> {
    unsafe {
        let me = GetModuleHandleW(None).ok()?.into();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: w!("RustPaperHint"), ..Default::default() });
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, w!("RustPaperHint"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None).ok()?;
        let brush = CreateSolidBrush(COLORREF(colors::bgr(color)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, brush.0 as isize);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as _, 4);
        Some(View { hwnd, brush })
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => {
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                FillRect(HDC(wp.0 as _), &r, HBRUSH(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as _));
                LRESULT(1)
            }
            // It gets its size from us, on any monitor.
            WM_DPICHANGED => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
