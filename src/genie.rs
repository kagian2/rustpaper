//! Minimized windows pour into the taskbar.
//!
//! The desktop compositor can show live pictures of any window in ours. A
//! clear window over the monitor shows the minimized one in thin strips, and
//! each strip moves by itself. The compositor does all the drawing.

use std::{
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};
use windows_core::w;

const STRIPS: i32 = 72;
const LENGTH: f32 = 0.36;
/// Width of what arrives at the taskbar.
const NECK: f32 = 44.0;

static BUSY: AtomicBool = AtomicBool::new(false);

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Where strip `i` is at time `t` of 0 to 1: left, top, right, bottom.
/// `None` once it is inside the taskbar.
fn strip(i: i32, t: f32, from: [f32; 4], to: (f32, f32)) -> Option<[f32; 4]> {
    let [l, top, r, bottom] = from;
    let reach = (to.1 - top).max(1.0);
    // First the lower part narrows, then everything slides down that funnel.
    let bend = smooth(t / 0.45);
    let slide = ((t - 0.18) / 0.82).clamp(0.0, 1.0);
    let slide = slide * slide * reach;
    let at = |i: i32| top + (bottom - top) * i as f32 / STRIPS as f32 + slide;
    let (y0, y1) = (at(i), at(i + 1).min(to.1));
    if y0 >= to.1 {
        return None;
    }
    let pull = smooth(((y0 + y1) / 2.0 - top) / reach) * bend;
    let mix = |a: f32, b: f32| a + (b - a) * pull;
    Some([mix(l, to.0 - NECK / 2.0), y0, mix(r, to.0 + NECK / 2.0), y1])
}

/// Animate a window from where it was into the point `to`, in the background.
pub fn pour(window: isize, from: RECT, to: (i32, i32)) {
    if BUSY.swap(true, SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = unsafe { play(HWND(window as _), from, to) } {
            log::debug!("minimizing: {e:#}");
        }
        BUSY.store(false, SeqCst);
    });
}

unsafe fn play(window: HWND, from: RECT, to: (i32, i32)) -> Result<()> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: to.0, y: to.1 - 2 }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        ensure!(GetMonitorInfoW(monitor, &mut info).as_bool(), "no monitor");
        let m = info.rcMonitor;
        let me = GetModuleHandleW(None)?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: w!("RustPaperGenie"), ..Default::default()
        });
        let over = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("RustPaperGenie"), None, WS_POPUP, m.left, m.top, m.right - m.left, m.bottom - m.top, None, None, Some(me.into()), None,
        )?;
        let mut strips = Vec::new();
        let result = (|| {
            for _ in 0..STRIPS {
                strips.push(DwmRegisterThumbnail(over, window)?);
            }
            let size = DwmQueryThumbnailSourceSize(strips[0])?;
            ensure!(size.cx > 8 && size.cy > 8, "the window has no picture");
            let from = [from.left - m.left, from.top - m.top, from.right - m.left, from.bottom - m.top].map(|v| v as f32);
            let to = ((to.0 - m.left) as f32, (to.1 - m.top) as f32);
            let start = Instant::now();
            let mut shown = false;
            loop {
                let t = start.elapsed().as_secs_f32() / LENGTH;
                if t >= 1.0 {
                    return Ok(());
                }
                for (i, h) in strips.iter().enumerate() {
                    let i = i as i32;
                    let to = strip(i, t, from, to);
                    let [l, top, r, b] = to.unwrap_or_default().map(|v| v.round() as i32);
                    let p = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                        rcDestination: RECT { left: l, top, right: r, bottom: b },
                        rcSource: RECT { left: 0, top: size.cy * i / STRIPS, right: size.cx, bottom: size.cy * (i + 1) / STRIPS },
                        opacity: 255,
                        fVisible: (b > top && r > l).into(),
                        ..Default::default()
                    };
                    DwmUpdateThumbnailProperties(*h, &p)?;
                }
                if !shown {
                    shown = true;
                    let _ = SetLayeredWindowAttributes(over, COLORREF(0), 255, LWA_ALPHA);
                    let _ = ShowWindow(over, SW_SHOWNOACTIVATE);
                }
                if DwmFlush().is_err() {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
        })();
        for s in strips {
            let _ = DwmUnregisterThumbnail(s);
        }
        let _ = DestroyWindow(over);
        result
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_start_in_place_and_end_in_the_taskbar() {
        let from = [100.0, 50.0, 900.0, 650.0];
        let to = (300.0, 1080.0);
        assert_eq!(strip(0, 0.0, from, to).unwrap()[..2], [100.0, 50.0]);
        assert_eq!(strip(STRIPS - 1, 0.0, from, to).unwrap()[3], 650.0);
        assert!((0..STRIPS).all(|i| strip(i, 1.0, from, to).is_none()));
        for t in 0..20 {
            let all: Vec<_> = (0..STRIPS).filter_map(|i| strip(i, t as f32 / 20.0, from, to)).collect();
            // No gaps, and nothing below the target.
            assert!(all.windows(2).all(|w| (w[0][3] - w[1][1]).abs() < 0.01 && w[1][3] <= to.1 + 0.01));
        }
    }

    /// Shows on the desktop: `RP_WINDOW=<handle> RP_FROM=l,t,r,b RP_TO=x,y`
    #[test]
    #[ignore]
    fn pour_a_window() {
        let n = |k: &str| std::env::var(k).unwrap().split(',').map(|v| v.parse::<i32>().unwrap()).collect::<Vec<_>>();
        let (f, t) = (n("RP_FROM"), n("RP_TO"));
        let from = RECT { left: f[0], top: f[1], right: f[2], bottom: f[3] };
        let start = Instant::now();
        let r = unsafe { play(HWND(n("RP_WINDOW")[0] as isize as _), from, (t[0], t[1])) };
        println!("poured {r:?} in {:?}", start.elapsed());
    }
}
