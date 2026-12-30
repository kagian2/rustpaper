//! Everything behind the window in use gets darker: a black see-through
//! window for each monitor, right behind that one. No other window is touched.

use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};
use windows_core::w;

use crate::{
    geom::Rect,
    platform::{self, class_name},
    rules,
};

/// To the thread that made it: monitors changed.
pub const WM_STIR: u32 = WM_APP + 26;

#[derive(Default)]
pub struct Dim {
    views: Vec<(Rect, HWND)>,
    /// Percent, now and where that goes.
    now: f32,
    to: f32,
    /// Out of the way of a game.
    away: bool,
}

impl Drop for Dim {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Dim {
    fn clear(&mut self) {
        for (_, h) in self.views.drain(..) {
            let _ = unsafe { DestroyWindow(h) };
        }
        (self.now, self.to) = (0.0, 0.0);
    }

    fn hide(&mut self) {
        for (_, h) in &self.views {
            let _ = unsafe { ShowWindow(*h, SW_HIDE) };
        }
        self.now = 0.0;
    }

    /// Get behind the window in use, `much` percent dark.
    pub fn look(&mut self, much: u32) {
        if much == 0 {
            if !self.views.is_empty() {
                self.clear();
            }
            return;
        }
        let front = platform::front();
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(front, Some(&mut process)) };
        let class = class_name(front);
        self.away = platform::game_in_front() || rules::game(front);
        if self.away {
            self.to = 0.0;
            return self.hide();
        }
        // Between two windows, or in a panel above them.
        if front.is_invalid() || process == std::process::id() || matches!(class.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "XamlExplorerHostIslandWindow") {
            return;
        }
        if matches!(class.as_str(), "Progman" | "WorkerW") || unsafe { IsIconic(front) }.as_bool() {
            self.to = 0.0;
            return;
        }
        let monitors: Vec<Rect> = platform::monitors().into_iter().map(|m| m.rect).collect();
        if !self.views.iter().map(|v| v.0).eq(monitors.iter().copied()) {
            self.clear();
            self.views = monitors.into_iter().filter_map(|r| Some((r, view()?))).collect();
        }
        // A dialog belongs together with its window.
        let owner = unsafe { GetAncestor(front, GA_ROOTOWNER) };
        let last = if unsafe { IsWindowVisible(owner) }.as_bool() { owner } else { front };
        let top = unsafe { GetWindowLongPtrW(last, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
        // Behind one that is always on top it would be so too.
        let after = if top { HWND_NOTOPMOST } else { last };
        self.to = much.min(80) as f32;
        for (r, h) in &self.views {
            // A game on another monitor.
            let game = platform::filled(RECT { left: r.l, top: r.t, right: r.r, bottom: r.b });
            unsafe {
                let there = !game && SetWindowPos(*h, Some(after), r.l, r.t, r.w(), r.h(), SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW).is_ok();
                if !there {
                    let _ = ShowWindow(*h, SW_HIDE);
                }
            }
        }
        self.paint();
    }

    /// The window in use moved. Only a game that begins or ends matters.
    pub fn moved(&mut self, much: u32) {
        if much > 0 && self.away != (platform::game_in_front() || rules::game(platform::front())) {
            self.look(much);
        }
    }

    fn paint(&self) {
        for (_, h) in &self.views {
            let _ = unsafe { SetLayeredWindowAttributes(*h, COLORREF(0), (self.now * 2.55) as u8, LWA_ALPHA) };
        }
    }

    /// One step towards how dark it should be. True while there are more.
    pub fn step(&mut self) -> bool {
        if self.now == self.to {
            return false;
        }
        self.now += (self.to - self.now).clamp(-5.0, 5.0);
        self.paint();
        if self.now == 0.0 {
            self.hide();
        }
        self.now != self.to
    }
}

fn view() -> Option<HWND> {
    unsafe {
        let me = GetModuleHandleW(None).ok()?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me, lpszClassName: w!("RustPaperDim"), hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0), ..Default::default()
        });
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let h = CreateWindowExW(ex, w!("RustPaperDim"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None).ok()?;
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        Some(h)
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_DISPLAYCHANGE => {
                let _ = PostThreadMessageW(GetCurrentThreadId(), WM_STIR, WPARAM(0), LPARAM(0));
            }
            // It is as large as its monitor, whatever the scale.
            WM_DPICHANGED => {}
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}
