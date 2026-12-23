//! Windows platform layer: everything that talks to Win32 lives here so the
//! rest of the crate stays testable.

pub mod desktop;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow,
};
use windows::Win32::System::Power::GetSystemPowerStatus;
use windows::Win32::System::Power::SYSTEM_POWER_STATUS;
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, IsWindowVisible,
};

use crate::governor::{PowerSource, SystemState};

/// Sample the live machine state for the governor. `wallpaper` is the HWND of
/// our wallpaper window (so we never count it against itself).
pub fn sample_state(wallpaper: HWND) -> SystemState {
    SystemState {
        fullscreen_app_active: fullscreen_app_active(),
        wallpaper_occluded: wallpaper_occluded(wallpaper),
        session_idle: false, // TODO(v0.2): WTS session + monitor-power notifications.
        power: power_source(),
    }
}

/// Uses the shell's own notion of whether a fullscreen/presentation app owns the
/// screen. This is what the taskbar uses to hide itself, so it matches reality
/// for games, fullscreen video and slideshows.
fn fullscreen_app_active() -> bool {
    unsafe {
        match SHQueryUserNotificationState() {
            Ok(state) => {
                state == QUNS_BUSY
                    || state == QUNS_RUNNING_D3D_FULL_SCREEN
                    || state == QUNS_PRESENTATION_MODE
            }
            Err(_) => false,
        }
    }
}

fn power_source() -> PowerSource {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut status).is_ok() {
            match status.ACLineStatus {
                0 => PowerSource::Battery,
                1 => PowerSource::Ac,
                _ => PowerSource::Unknown,
            }
        } else {
            PowerSource::Unknown
        }
    }
}

/// True when the primary monitor (where the wallpaper lives) is fully covered by
/// an opaque foreground window, so none of the wallpaper is visible and there is
/// nothing to gain from rendering.
fn wallpaper_occluded(wallpaper: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == wallpaper {
            return false;
        }
        if !IsWindowVisible(fg).as_bool() {
            return false;
        }

        // Ignore the shell itself (desktop, taskbar); it doesn't hide wallpaper.
        let class = class_name(fg);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return false;
        }

        let mut win = RECT::default();
        if GetWindowRect(fg, &mut win).is_err() {
            return false;
        }
        let Some(mon) = primary_monitor_rect(wallpaper) else {
            return false;
        };

        // The foreground window must cover the whole monitor rect.
        win.left <= mon.left
            && win.top <= mon.top
            && win.right >= mon.right
            && win.bottom >= mon.bottom
    }
}

fn primary_monitor_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            Some(info.rcMonitor)
        } else {
            None
        }
    }
}

fn class_name(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}
