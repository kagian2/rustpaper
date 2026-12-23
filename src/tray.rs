//! System-tray icon and its right-click menu.
//!
//! A hidden message window owns the icon. Its window procedure shares the main
//! thread's message pump with the wallpaper window, so there is only ever one
//! loop running in [`crate::engine`].

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::config::Config;
use crate::control;

/// Private message the shell posts to us for tray-icon events.
const WM_TRAY: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;

/// Register the tray window class, create the hidden window, and add the icon.
pub fn install() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None).context("GetModuleHandleW")?;

        let class = w!("RustPaperTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_proc),
            hInstance: hinstance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("RustPaper"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
        .context("creating tray window")?;

        let icon = LoadIconW(None, IDI_APPLICATION).context("LoadIconW")?;

        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        write_tip(&mut data.szTip, "RustPaper — running");

        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            anyhow::bail!("Shell_NotifyIcon(NIM_ADD) failed");
        }
        Ok(hwnd)
    }
}

/// Remove the icon on shutdown.
pub fn remove(hwnd: HWND) {
    unsafe {
        let data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn write_tip(dst: &mut [u16; 128], text: &str) {
    let src: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    dst[..src.len()].copy_from_slice(&src);
    dst[src.len()] = 0;
}

extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let event = (lparam.0 as u32) & 0xFFFF;
            match event {
                x if x == WM_RBUTTONUP || x == WM_CONTEXTMENU => unsafe { show_menu(hwnd) },
                x if x == WM_LBUTTONDBLCLK => control::toggle_pause(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };

        let pause_label = if control::user_paused() {
            w!("Resume wallpaper")
        } else {
            w!("Pause wallpaper")
        };
        let _ = AppendMenuW(menu, MF_STRING, control::CMD_TOGGLE_PAUSE, pause_label);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, control::CMD_OPEN_CONFIG, w!("Open config file"));
        let _ = AppendMenuW(menu, MF_STRING, control::CMD_RELOAD, w!("Reload config"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, control::CMD_QUIT, w!("Quit RustPaper"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);

        // Required so the menu dismisses when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        handle_command(cmd.0 as usize);
    }
}

fn handle_command(cmd: usize) {
    match cmd {
        control::CMD_TOGGLE_PAUSE => control::toggle_pause(),
        control::CMD_OPEN_CONFIG => open_config(),
        control::CMD_RELOAD => control::request_reload(),
        control::CMD_QUIT => {
            control::request_quit();
            unsafe { PostQuitMessage(0) };
        }
        _ => {}
    }
}

fn open_config() {
    let Ok(path) = Config::path() else { return };
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}
