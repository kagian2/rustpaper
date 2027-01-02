//! What is playing, at a free end of the taskbar: cover, title and artist.
//! A click plays or pauses, the wheel changes the song.
//!
//! A window of its own just above the taskbar, that follows it when it hides.

use std::{
    cell::RefCell,
    sync::{
        Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::Direct2D::Common::D2D1_COLOR_F,
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Accessibility::*, Controls::WM_MOUSELEAVE, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{
    dock,
    geom::Rect,
    island::Paint,
    media::{self, Button, Track},
    paint::{Align, Canvas, WHITE, faded, rect},
    platform, ui,
};

/// In units of 1/96 inch.
const WIDTH: f32 = 216.0;

static ON: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);

/// The bar below it moved.
pub fn wake() {
    if let id @ 1.. = THREAD.load(SeqCst) {
        let _ = unsafe { PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if on {
        START.call_once(|| {
            crate::load::spawn(|| {
                if let Err(e) = run() {
                    log::error!("music on the taskbar: {e:#}");
                }
            });
        });
    }
}

#[derive(Default)]
struct Mouse {
    over: bool,
    presses: Vec<Button>,
    /// Something about the taskbar changed.
    moved: bool,
}

thread_local! {
    static MOUSE: RefCell<Mouse> = RefCell::default();
}

struct Bar {
    window: HWND,
    at: Rect,
    /// Of ours, where nothing else is.
    free: Option<(i32, i32)>,
}

fn bar() -> Option<Bar> {
    if let Some(b) = dock::band() {
        // Once it has come.
        let there = b.moves.1 > 0.0 && b.moves.0.elapsed() > Duration::from_millis(280);
        return there.then(|| Bar { window: HWND(b.window as _), at: b.at.into(), free: Some(b.free) });
    }
    unsafe {
        let window = platform::taskbar()?;
        let mut r = RECT::default();
        GetWindowRect(window, &mut r).ok()?;
        // Explorer takes it from the top while something fills the screen; ours
        // must not stay there alone.
        let on_top = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 && !platform::game_in_front();
        (on_top && IsWindowVisible(window).as_bool() && r.right - r.left > r.bottom - r.top).then_some(Bar { window, at: r.into(), free: None })
    }
}

/// Beside the tray, or at the left end when that is free.
fn spot(bar: &Bar, k: f32) -> Rect {
    let wide = (WIDTH * k) as i32;
    let gap = (10.0 * k) as i32;
    if let Some((l, r)) = bar.free {
        // At the end that lies at the edge or beside the tray.
        let left = if dock::left() { r - wide - gap } else { l + gap };
        return Rect::new(left, bar.at.t, left + wide, bar.at.b);
    }
    let left = if platform::icons_left() || platform::widgets_left() {
        let mut tray = RECT::default();
        let end = unsafe {
            FindWindowExW(Some(bar.window), None, w!("TrayNotifyWnd"), None)
                .and_then(|t| GetWindowRect(t, &mut tray))
                .map_or(bar.at.r - (220.0 * k) as i32, |_| tray.left)
        };
        end - wide - gap
    } else {
        bar.at.l + gap
    };
    Rect::new(left, bar.at.t, left + wide, bar.at.b)
}

/// Whether `mine` is above `other` among all windows.
fn above(mine: HWND, other: HWND) -> bool {
    let mut at = mine;
    for _ in 0..500 {
        match unsafe { GetWindow(at, GW_HWNDNEXT) } {
            Ok(h) if h == other => return true,
            Ok(h) if !h.is_invalid() => at = h,
            _ => return false,
        }
    }
    false
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && platform::class_name(hwnd) == "Shell_TrayWnd" {
        MOUSE.with_borrow_mut(|m| m.moved = true);
    }
}

fn draw(p: &Paint, t: &Track, tall: f32, over: bool) -> Result<()> {
    p.frame(|| {
        let mid = tall / 2.0;
        // Nearly nothing still catches the mouse; nothing would not.
        p.pill(rect(0.0, 4.0, WIDTH, tall - 8.0), 8.0, faded(WHITE, if over { 0.09 } else { 0.005 }))?;
        let size = (tall - 16.0).clamp(16.0, 34.0);
        p.draw_cover(8.0, mid - size / 2.0, size, 7.0, if t.playing { 1.0 } else { 0.55 }, WHITE)?;
        if over {
            let r = rect(8.0, mid - size / 2.0, size, size);
            p.pill(r, 7.0, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.5 })?;
            p.glyph(if t.playing { '\u{E769}' } else { '\u{E768}' }, 14.0, r, WHITE)?;
        }
        let (x, w) = (16.0 + size, WIDTH - size - 24.0);
        if tall < 40.0 || t.artist.is_empty() {
            p.text(&t.title, 13.0, true, Align::Left, rect(x, 0.0, w, tall), WHITE)
        } else {
            p.text(&t.title, 13.0, true, Align::Left, rect(x, mid - 17.0, w, 18.0), WHITE)?;
            p.text(&t.artist, 11.5, false, Align::Left, rect(x, mid, w, 16.0), faded(WHITE, 0.68))
        }
    })
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperStrip");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(ex, class, w!("RustPaper music"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        let mut paint: Option<Paint> = None;
        let (mut at, mut shown, mut drawn) = (Rect::default(), false, None);
        let (mut hook, mut hooked) = (HWINEVENTHOOK::default(), 0);
        let mut looked = Instant::now() - Duration::from_secs(9);
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let on = ON.load(SeqCst);
            let (over, presses, moved) = MOUSE.with_borrow_mut(|m| (m.over, std::mem::take(&mut m.presses), std::mem::take(&mut m.moved)));
            presses.into_iter().for_each(media::press);
            media::watch(media::STRIP, on);
            let bar = bar().filter(|_| on && !ui::away());
            // Explorer may restart with another number.
            let mut process = 0;
            if let Some(b) = &bar {
                GetWindowThreadProcessId(b.window, Some(&mut process));
            }
            if process != hooked {
                if !hook.is_invalid() {
                    let _ = UnhookWinEvent(hook);
                }
                hooked = process;
                hook = if process == 0 {
                    Default::default()
                } else {
                    SetWinEventHook(EVENT_OBJECT_REORDER, EVENT_OBJECT_LOCATIONCHANGE, None, Some(event), process, 0, WINEVENT_OUTOFCONTEXT)
                };
            }
            let track = media::now();
            match (&bar, &track) {
                (Some(b), Some(t)) if b.free.is_none_or(|(l, r)| (r - l) as f32 > (WIDTH + 24.0) * GetDpiForWindow(b.window).max(96) as f32 / 96.0) => {
                    let k = GetDpiForWindow(b.window).max(96) as f32 / 96.0;
                    let new = spot(b, k);
                    let resized = (new.w(), new.h()) != (at.w(), at.h()) || paint.as_ref().is_none_or(|p| p.lost());
                    if new != at || moved || looked.elapsed() > Duration::from_millis(240) {
                        looked = Instant::now();
                        let raise = !above(hwnd, b.window);
                        if new != at || raise {
                            let flags = if raise { SWP_NOACTIVATE } else { SWP_NOACTIVATE | SWP_NOZORDER };
                            SetWindowPos(hwnd, Some(HWND_TOPMOST), new.l, new.t, new.w(), new.h(), flags)?;
                        }
                        at = new;
                    }
                    if resized {
                        paint = Some(Paint { canvas: Canvas::new(hwnd, (new.w() as u32, new.h() as u32), k)?, cover: None });
                        drawn = None;
                    }
                    let look = (t.title.clone(), t.artist.clone(), t.playing, t.cover_id, over);
                    if drawn.as_ref() != Some(&look)
                        && let Some(p) = &mut paint
                    {
                        let done = p.load_cover(Some(t)).and_then(|()| draw(p, t, new.h() as f32 / k, over));
                        match done {
                            Ok(()) => drawn = Some(look),
                            Err(e) => {
                                log::warn!("music on the taskbar: {e:#}");
                                paint = None;
                                std::thread::sleep(Duration::from_secs(1));
                            }
                        }
                    }
                    if !shown {
                        shown = true;
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                }
                _ if shown => {
                    shown = false;
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                _ => {}
            }
            platform::rest(if on { 250 } else { 1000 });
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => MOUSE.with_borrow_mut(|m| {
                if !std::mem::replace(&mut m.over, true) {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
                    });
                }
            }),
            WM_MOUSELEAVE => MOUSE.with_borrow_mut(|m| m.over = false),
            WM_LBUTTONUP => MOUSE.with_borrow_mut(|m| m.presses.push(Button::Toggle)),
            WM_MOUSEWHEEL => {
                let up = (wp.0 >> 16) as i16 > 0;
                MOUSE.with_borrow_mut(|m| m.presses.push(if up { Button::Previous } else { Button::Next }));
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_song() {
        let canvas = Canvas::bare(crate::paint::device().unwrap(), (432, 96), 2.0).unwrap();
        let mut p = Paint { canvas, cover: None };
        let t = Track {
            title: "A song with quite a long name".into(), artist: "Somebody".into(), playing: true, position: 0.0, length: 0.0,
            seen: Instant::now(), cover_id: 1, cover: Some(std::sync::Arc::new(image::RgbaImage::from_pixel(192, 192, image::Rgba([200, 60, 90, 255])))),
        };
        p.load_cover(Some(&t)).unwrap();
        draw(&p, &t, 48.0, true).unwrap();
        let shot = p.snapshot().unwrap();
        assert!(shot.pixels().any(|p| p.0[0] > 240 && p.0[1] > 240), "no text");
        if let Ok(dir) = std::env::var("RP_SHOTS") {
            shot.save(std::path::PathBuf::from(dir).join("strip.png")).unwrap();
        }
    }
}
