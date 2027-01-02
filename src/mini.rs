//! A small live picture of any window, above all others: the video, stream or
//! chat one wants to see while doing something else.

use std::sync::Mutex;

use anyhow::{Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW},
    UI::{WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{float, genie, platform, switcher, tap, toast};

/// Windows that have one, and that.
static ALL: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());
const MOST: usize = 4;

/// One of the window in use, or it goes away again.
pub fn toggle() {
    let front = unsafe { GetAncestor(platform::front(), GA_ROOTOWNER) };
    if !switcher::shown().contains(&front) {
        return toast::say("Use the window first that you want to see small");
    }
    let mut all = ALL.lock().unwrap();
    if let Some(i) = all.iter().position(|a| a.0 == front.0 as isize) {
        let (_, small) = all.remove(i);
        let _ = unsafe { PostMessageW(Some(HWND(small as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        return;
    }
    if all.len() >= MOST {
        return toast::say(format!("There are {MOST} already"));
    }
    all.push((front.0 as isize, 0));
    let of = front.0 as isize;
    crate::load::spawn(move || {
        if let Err(e) = show(HWND(of as _)) {
            log::warn!("small view: {e:#}");
            toast::say("This window cannot be shown small");
        }
        ALL.lock().unwrap().retain(|a| a.0 != of);
    });
}

pub fn leave() {
    for (_, small) in ALL.lock().unwrap().drain(..) {
        let _ = unsafe { PostMessageW(Some(HWND(small as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// What the window should do, kept on the window itself.
const WM_GROW: u32 = WM_APP + 1;
const WM_BACK: u32 = WM_APP + 2;

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // All of it can be dragged.
            WM_NCHITTEST => return LRESULT(HTCAPTION as isize),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_NCLBUTTONDBLCLK => drop(PostMessageW(None, WM_BACK, WPARAM(0), LPARAM(0))),
            WM_NCRBUTTONUP => drop(DestroyWindow(hwnd)),
            WM_MOUSEWHEEL => drop(PostMessageW(None, WM_GROW, WPARAM(wp.0 >> 16 & 0xffff), LPARAM(0))),
            WM_DPICHANGED => {}
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

/// As wide as wanted, with the shape of the window it shows.
fn fit(wide: i32, (w, h): (i32, i32)) -> (i32, i32) {
    let wide = wide.min(wide * wide * 9 / 10 * w / (wide * h).max(1)).max(60);
    (wide, (wide * h / w.max(1)).max(34))
}

struct Thumb(isize);

impl Drop for Thumb {
    fn drop(&mut self) {
        let _ = unsafe { DwmUnregisterThumbnail(self.0) };
    }
}

fn show(of: HWND) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let place = genie::place(of);
        let r = place.map(|p| p.seen);
        ensure!(r.is_some(), "it is minimized");
        let r = r.unwrap();
        let border = place.unwrap().border;
        let shape = |r: RECT| (r.right - r.left, r.bottom - r.top);
        let mut size = shape(r);
        let (m, k) = float::monitor(((r.left + r.right) / 2, (r.top + r.bottom) / 2));
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperMini");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, style: CS_DBLCLKS, hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(GetStockObject(BLACK_BRUSH).0), hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() });
        let mut wide = (380.0 * k) as i32;
        let (w, h) = fit(wide, size);
        let edge = (24.0 * k) as i32;
        let up = ALL.lock().unwrap().len() as i32 - 1;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("RustPaper small view"), WS_POPUP,
            m.r - w - edge, m.b - h - edge - (56.0 * k) as i32 - up * (h + edge / 2), w, h, None, None, Some(me), None,
        )?;
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
        let thumb = Thumb(DwmRegisterThumbnail(hwnd, of)?);
        let draw = |to: (i32, i32), of: (i32, i32)| {
            let (x, y) = border;
            DwmUpdateThumbnailProperties(thumb.0, &DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                rcDestination: RECT { left: 0, top: 0, right: to.0, bottom: to.1 },
                rcSource: RECT { left: x, top: y, right: x + of.0, bottom: y + of.1 },
                opacity: 255,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
            })
        };
        draw((w, h), size)?;
        if let Some(a) = ALL.lock().unwrap().iter_mut().find(|a| a.0 == of.0 as isize) {
            a.1 = hwnd.0 as isize;
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        // Its shape may change, and it may be closed.
        SetTimer(Some(hwnd), 1, 500, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let mut resize = false;
            match msg.message {
                WM_GROW => {
                    let up = msg.wParam.0 as i16 > 0;
                    wide = (wide as f32 * if up { 1.12 } else { 1.0 / 1.12 }) as i32;
                    wide = wide.clamp((160.0 * k) as i32, (m.r - m.l) * 2 / 3);
                    resize = true;
                }
                WM_BACK => {
                    tap::activate(of);
                    let _ = DestroyWindow(hwnd);
                }
                WM_TIMER => {
                    if !IsWindow(Some(of)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    } else if let Some(p) = genie::place(of).filter(|p| shape(p.seen) != size) {
                        size = shape(p.seen);
                        resize = true;
                    }
                }
                _ => {
                    DispatchMessageW(&msg);
                }
            }
            if resize {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let (w, h) = fit(wide, size);
                // The corner next to that of the screen stays.
                let _ = SetWindowPos(hwnd, None, r.right - w, r.bottom - h, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
                let _ = draw((w, h), size);
            }
        }
        
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn it_has_the_shape_of_the_window() {
        assert_eq!(fit(380, (1920, 1080)), (380, 213));
        let (w, h) = fit(380, (500, 1500));
        assert!(w * 3 - h < 4 && h <= 380, "{w} {h}: a tall one is not as wide");
    }

    /// Of a window named by RUSTPAPER_FRONT; it goes with the second press.
    #[test]
    #[ignore]
    fn shows_a_window() {
        let mut child = std::process::Command::new("powershell.exe").args(["-NoProfile", "-STA", "-Command",
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing
             $f = New-Object System.Windows.Forms.Form; $f.Text = 'RP one'; $f.BackColor = 'SteelBlue'; $f.StartPosition = 'Manual'; $f.SetBounds(2300, 200, 900, 600)
             $l = New-Object System.Windows.Forms.Label; $l.Text = 'live'; $l.Font = New-Object System.Drawing.Font('Segoe UI', 90); $l.AutoSize = $true; $f.Controls.Add($l)
             $t = New-Object System.Windows.Forms.Timer; $t.Interval = 7000; $t.add_Tick({ $f.Close() }); $t.Start(); [System.Windows.Forms.Application]::Run($f)"]).spawn().unwrap();
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(50));
            if switcher::shown().contains(&platform::front()) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
        toggle();
        std::thread::sleep(Duration::from_millis(500));
        let ours = || unsafe { FindWindowW(w!("RustPaperMini"), None) }.ok();
        let h = ours().unwrap();
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(h, &mut r) };
        let mut px = crate::snip::copy(r.into()).unwrap();
        px.chunks_exact_mut(4).for_each(|p| (p.swap(0, 2), p[3] = 255).1);
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        image::RgbaImage::from_raw((r.right - r.left) as u32, (r.bottom - r.top) as u32, px).unwrap().save(dir.join("mini.png")).unwrap();
        unsafe {
            let _ = PostMessageW(Some(h), WM_MOUSEWHEEL, WPARAM(120 << 16), LPARAM(0));
        }
        std::thread::sleep(Duration::from_millis(200));
        let mut large = RECT::default();
        let _ = unsafe { GetWindowRect(h, &mut large) };
        toggle();
        std::thread::sleep(Duration::from_millis(200));
        let gone = ours().is_none();
        let _ = child.kill();
        println!("{r:?} {large:?}");
        assert!(gone && large.right - large.left > r.right - r.left && large.right == r.right);
    }
}
