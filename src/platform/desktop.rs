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
use windows_core::{BOOL, w};

use crate::geom::Rect;

#[derive(Debug, Clone, Copy)]
pub struct Desktop {
    host: HWND,
    /// The icon view to stay below, when it shares our host.
    icons: Option<HWND>,
}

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
