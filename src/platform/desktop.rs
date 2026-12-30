//! Putting windows behind the desktop icons.
//!
//! Message `0x052C` makes Explorer split the desktop into layers. What it
//! produces depends on the Windows version:
//!
//! * **Raised desktop** (Windows 11 24H2 and later): `Progman` itself holds the
//!   icon view and, below it, a child `WorkerW` with the static wallpaper. Ours
//!   goes in `Progman`, directly under the icon view.
//! * **Classic**: a separate top-level `WorkerW` sits behind the icons, and ours
//!   goes inside it.

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::*, System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*,
};
use windows_core::{BOOL, PCWSTR, w};

use crate::geom::Rect;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Desktop {
    host: HWND,
    /// The icon view to stay below, when it shares our host.
    icons: Option<HWND>,
}

/// Windows' handles are the same on every thread.
unsafe impl Send for Desktop {}

const WIDGET: PCWSTR = w!("RustPaperWidget");

impl Desktop {
    pub fn find() -> Result<Self> {
        unsafe {
            let progman = FindWindowW(w!("Progman"), None).context("Explorer is not running")?;
            SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);

            let raised = GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32
                & WS_EX_NOREDIRECTIONBITMAP.0
                != 0;
            if raised {
                let icons = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
                    .context("no icon view on the desktop")?;
                return Ok(Self { host: progman, icons: Some(icons) });
            }

            let mut host = HWND::default();
            let _ = EnumWindows(Some(find_classic), LPARAM(&mut host as *mut _ as isize));
            if host.is_invalid() {
                bail!("Explorer did not create a wallpaper layer");
            }
            Ok(Self { host, icons: None })
        }
    }

    /// A stand-in, for tests.
    #[cfg(test)]
    pub fn of(host: HWND, icons: HWND) -> Self {
        Self { host, icons: Some(icons) }
    }

    pub fn alive(&self) -> bool {
        unsafe { IsWindow(Some(self.host)).as_bool() }
    }

    /// Create a frame covering `area` (screen coordinates), below the icons.
    /// Wallpapers live inside, so one sliding in never shows on the next monitor.
    pub fn create_frame(&self, area: Rect) -> Result<HWND> {
        unsafe {
            let mut o = RECT::default();
            GetWindowRect(self.host, &mut o)?;
            let at = Rect::new(area.l - o.left, area.t - o.top, area.r - o.left, area.b - o.top);
            self.window(self.host, at, self.icons.unwrap_or(HWND_TOP))
        }
    }

    /// Whether windows here can fade.
    pub fn layered(&self) -> bool {
        self.icons.is_some()
    }

    /// A window for one wallpaper, filling a frame and above any earlier one.
    pub fn create_window(&self, frame: HWND) -> Result<HWND> {
        unsafe {
            let mut r = RECT::default();
            GetClientRect(frame, &mut r)?;
            self.window(frame, r.into(), HWND_TOP)
        }
    }

    /// From the screen to the inside of our host.
    fn inside(&self, area: Rect) -> Result<Rect> {
        let mut o = RECT::default();
        unsafe { GetWindowRect(self.host, &mut o)? };
        Ok(Rect::new(area.l - o.left, area.t - o.top, area.r - o.left, area.b - o.top))
    }

    /// A hidden window for something small above the wallpapers, for
    /// DirectComposition to draw in.
    pub fn create_widget(&self, area: Rect) -> Result<HWND> {
        unsafe {
            let at = self.inside(area)?;
            let instance = GetModuleHandleW(None)?.into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wallpaper_proc), hInstance: instance, lpszClassName: WIDGET, ..Default::default() });
            let ex = WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | if self.layered() { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
            let hwnd = CreateWindowExW(
                ex, WIDGET, w!("RustPaper widget"), WS_CHILD | WS_DISABLED, at.l, at.t, at.w(), at.h(), Some(self.host), None, Some(instance), None,
            )
            .context("creating a window on the desktop")?;
            if self.layered() {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            }
            self.raise_widget(hwnd)?;
            Ok(hwnd)
        }
    }

    pub fn move_widget(&self, hwnd: HWND, area: Rect) -> Result<()> {
        let at = self.inside(area)?;
        Ok(unsafe { SetWindowPos(hwnd, None, at.l, at.t, at.w(), at.h(), SWP_NOZORDER | SWP_NOACTIVATE)? })
    }

    pub fn raise_widget(&self, hwnd: HWND) -> Result<()> {
        let below = self.icons.unwrap_or(HWND_TOP);
        Ok(unsafe { SetWindowPos(hwnd, Some(below), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)? })
    }

    /// Whether it still is there, with nothing but others of its kind between
    /// it and the icons.
    pub fn holds(&self, hwnd: HWND) -> bool {
        let mut at = hwnd;
        for _ in 0..64 {
            match unsafe { GetWindow(at, GW_HWNDPREV) } {
                Ok(h) if Some(h) == self.icons => return true,
                Ok(h) if super::class_name(h) == "RustPaperWidget" => at = h,
                Ok(_) => return false,
                // The first of all, or gone.
                Err(_) => return self.icons.is_none() && unsafe { IsWindow(Some(at)) }.as_bool(),
            }
        }
        false
    }

    fn window(&self, parent: HWND, at: Rect, below: HWND) -> Result<HWND> {
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = w!("RustPaperWallpaper");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wallpaper_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            // The raised desktop only composites layered children.
            let ex = WS_EX_NOACTIVATE | if self.layered() { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
            let style = WS_CHILD | WS_DISABLED | WS_CLIPCHILDREN;
            let hwnd = CreateWindowExW(
                ex, class, w!("RustPaper wallpaper"), style, at.l, at.t, at.w(), at.h(), Some(parent), None, Some(instance), None,
            )
            .context("creating the wallpaper window")?;
            if self.layered() {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            }
            SetWindowPos(hwnd, Some(below), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
            Ok(hwnd)
        }
    }

    /// Repaint the ordinary Windows wallpaper after our windows are gone.
    pub fn restore(&self) {
        if self.icons.is_none() {
            unsafe {
                let _ = SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, None, SPIF_UPDATEINIFILE);
            }
        }
    }
}

unsafe extern "system" fn wallpaper_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, msg, w, l) }
}

unsafe extern "system" fn find_classic(top: HWND, out: LPARAM) -> BOOL {
    unsafe {
        if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok()
            && let Ok(worker) = FindWindowExW(None, Some(top), w!("WorkerW"), None)
        {
            *(out.0 as *mut HWND) = worker;
            return false.into();
        }
        true.into()
    }
}
