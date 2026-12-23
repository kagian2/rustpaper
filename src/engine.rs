//! The wallpaper window and the governed render loop.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GetDC, PAINTSTRUCT, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::config::Config;
use crate::governor::{self, RenderDecision};
use crate::platform::{self, desktop};
use crate::render::{self, WallpaperBackend};

pub fn run(mut config: Config) -> Result<()> {
    let hwnd = create_wallpaper_window()?;

    let host = desktop::find_worker_w()?;
    desktop::attach_to_desktop(hwnd, host)?;
    log::info!("wallpaper window attached to desktop host {:?}", host);

    let (width, height) = primary_size();
    let mut policy = config.policy();
    let mut backend: Box<dyn WallpaperBackend> = render::build(&config.wallpaper.backend);
    log::info!("backend: {} @ {width}x{height}", backend.name());

    let start = Instant::now();
    let mut msg = MSG::default();
    let mut last_decision: Option<RenderDecision> = None;

    loop {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    crate::control::request_quit();
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if crate::control::quit_requested() {
            break;
        }

        if crate::control::take_reload() {
            match Config::load_or_create() {
                Ok(c) => {
                    policy = c.policy();
                    if c.wallpaper.backend != config.wallpaper.backend {
                        backend = render::build(&c.wallpaper.backend);
                        log::info!("reloaded backend: {}", backend.name());
                    }
                    config = c;
                    log::info!("config reloaded");
                }
                Err(e) => log::error!("reload failed: {e:#}"),
            }
        }

        let state = platform::sample_state(hwnd);
        let decision = governor::decide(state, policy, crate::control::user_paused());

        if last_decision != Some(decision) {
            match decision {
                RenderDecision::Render { fps } => log::info!("rendering at {fps} fps"),
                RenderDecision::Pause { reason } => log::info!("paused: {}", reason.as_str()),
            }
            last_decision = Some(decision);
        }

        match decision {
            RenderDecision::Render { fps } => {
                let frame_started = Instant::now();
                let t = start.elapsed().as_secs_f64();
                unsafe {
                    let hdc = GetDC(Some(hwnd));
                    if let Err(e) = backend.render(hdc, width, height, t) {
                        log::error!("render error: {e:#}");
                    }
                    ReleaseDC(Some(hwnd), hdc);
                }
                let budget = Duration::from_secs_f64(1.0 / fps as f64);
                let spent = frame_started.elapsed();
                if let Some(rest) = budget.checked_sub(spent) {
                    std::thread::sleep(rest);
                }
            }
            RenderDecision::Pause { .. } => {
                // Idle cheaply; still responsive to tray clicks via the pump.
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    Ok(())
}

fn create_wallpaper_window() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None).context("GetModuleHandleW")?;
        let class = w!("RustPaperWallpaper");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wallpaper_proc),
            hInstance: hinstance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let (w, h) = primary_size();
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("RustPaper"),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            w,
            h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .context("creating wallpaper window")?;
        Ok(hwnd)
    }
}

fn primary_size() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
        )
    }
}

extern "system" fn wallpaper_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        },
        WM_DESTROY => {
            crate::control::request_quit();
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
