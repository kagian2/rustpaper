//! Everything that asks Windows a question.

pub mod desktop;

use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{Power::*, Registry::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, PCWSTR, w};

use crate::{geom::Rect, governor::PowerSource};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Rect::new(r.left, r.top, r.right, r.bottom)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// GDI device name, like `\\.\DISPLAY1`.
    pub id: String,
    pub rect: Rect,
    pub primary: bool,
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        unsafe {
            let out = &mut *(out.0 as *mut Vec<Monitor>);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut info.monitorInfo).as_bool() {
                let n = info.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
                out.push(Monitor {
                    id: String::from_utf16_lossy(&info.szDevice[..n]),
                    rect: info.monitorInfo.rcMonitor.into(),
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
        }
        true.into()
    }
    let mut out = Vec::<Monitor>::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn power_source() -> PowerSource {
    let mut s = SYSTEM_POWER_STATUS::default();
    match unsafe { GetSystemPowerStatus(&mut s) } {
        Ok(()) if s.ACLineStatus == 0 => PowerSource::Battery,
        Ok(()) if s.ACLineStatus == 1 => PowerSource::Ac,
        _ => PowerSource::Unknown,
    }
}

/// The window in use. Tests name one with `RUSTPAPER_FRONT`, as they cannot
/// and should not take the keyboard from the user.
pub fn front() -> HWND {
    static NAMED: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| std::env::var("RUSTPAPER_FRONT").ok());
    unsafe {
        match &*NAMED {
            Some(n) => FindWindowW(None, &windows_core::HSTRING::from(n)).unwrap_or_default(),
            None => GetForegroundWindow(),
        }
    }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

/// Rectangles of every window that hides what is behind it.
pub fn opaque_windows() -> Vec<Rect> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        if let Some(r) = opaque_rect(hwnd) {
            unsafe { (*(out.0 as *mut Vec<Rect>)).push(r) };
        }
        true.into()
    }
    let mut out = Vec::<Rect>::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn opaque_rect(hwnd: HWND) -> Option<Rect> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        // Click-through windows are overlays (FPS counters, screen dimmers).
        if ex.contains(WS_EX_TRANSPARENT) {
            return None;
        }
        // Composited tool windows are overlays too; their contents may be clear.
        if ex.contains(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW) {
            return None;
        }
        if ex.contains(WS_EX_LAYERED) {
            let (mut alpha, mut flags) = (0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
            GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).ok()?;
            if flags.contains(LWA_COLORKEY) || (flags.contains(LWA_ALPHA) && alpha < 255) {
                return None;
            }
        }
        // Windows on other virtual desktops and suspended store apps are cloaked.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        if cloaked != 0 || matches!(class_name(hwnd).as_str(), "Progman" | "WorkerW") {
            return None;
        }
        let mut r = RECT::default();
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, 16)
            .or_else(|_| GetWindowRect(hwnd, &mut r))
            .ok()?;
        let r = Rect::from(r);
        (r.area() > 0).then_some(r)
    }
}

/// A game, video or presentation has taken over a screen.
pub fn fullscreen_app(monitors: &[Rect]) -> bool {
    unsafe {
        if matches!(
            SHQueryUserNotificationState(),
            Ok(QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
        ) {
            return true;
        }
        // Borderless games. A maximized window is not one: it only hides its
        // own monitor, which the occlusion check already handles.
        let fg = GetForegroundWindow();
        !fg.is_invalid()
            && !IsZoomed(fg).as_bool()
            && opaque_rect(fg).is_some_and(|r| monitors.iter().any(|m| r.contains(*m)))
    }
}

pub fn monitor_at(x: i32, y: i32) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info);
    }
    info.rcMonitor
}

/// The taskbar's icons start at the left instead of the middle.
pub fn icons_left() -> bool {
    let (mut v, mut size) = (1u32, 4u32);
    unsafe {
        let path = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
        let _ = RegGetValueW(HKEY_CURRENT_USER, path, w!("TaskbarAl"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut size));
    }
    v == 0
}

/// A maximized window fills the main monitor.
pub fn maximized_on_main() -> bool {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        unsafe {
            let main = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let found = main && IsZoomed(hwnd).as_bool() && opaque_rect(hwnd).is_some();
            *(out.0 as *mut bool) |= found;
            (!found).into()
        }
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

pub fn cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x, p.y))
}

/// Cursor position, when it is over the desktop rather than some window.
pub fn cursor_on_desktop() -> Option<(i32, i32)> {
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p).ok()?;
        let root = GetAncestor(WindowFromPoint(p), GA_ROOT);
        matches!(class_name(root).as_str(), "Progman" | "WorkerW").then_some((p.x, p.y))
    }
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("RustPaper");

pub fn autostart() -> bool {
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None).is_ok()
    }
}

pub fn set_autostart(on: bool) -> anyhow::Result<()> {
    unsafe {
        if on {
            let exe = wide(&format!("\"{}\"", std::env::current_exe()?.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ.0,
                Some(exe.as_ptr() as _),
                (exe.len() * 2) as u32,
            )
            .ok()?;
        } else if autostart() {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME).ok()?;
        }
    }
    Ok(())
}

pub fn steam_path() -> Option<std::path::PathBuf> {
    unsafe {
        let mut buf = [0u16; 512];
        let mut size = size_of_val(&buf) as u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Valve\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let n = buf.iter().position(|&c| c == 0)?;
        Some(String::from_utf16_lossy(&buf[..n]).into())
    }
}
