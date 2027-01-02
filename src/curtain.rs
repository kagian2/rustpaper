//! The lock screen: the wallpaper over everything, with the time, the date and
//! the song on it. The first key or movement of the mouse locks the PC, and
//! Windows asks for the password. `engine.rs` shows the wallpaper in the same
//! way as for the screensaver; here is what is written on it.

use std::{
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Globalization::*,
    Graphics::{Direct2D::Common::D2D1_COLOR_F, Dwm::DwmFlush},
    System::{Com::*, SystemInformation::GetLocalTime, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};
use windows_core::w;

use crate::{
    config, float,
    island::{self, Spring},
    media,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform,
};

static WISH: Mutex<Option<config::Curtain>> = Mutex::new(None);
static SHOWN: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
static WINDOW: AtomicIsize = AtomicIsize::new(0);

pub fn show(c: &config::Curtain) {
    static START: Once = Once::new();
    *WISH.lock().unwrap() = Some(c.clone());
    SHOWN.store(true, SeqCst);
    START.call_once(|| platform::keep("lock screen", run, || {}));
    wake();
}

pub fn hide() {
    if SHOWN.swap(false, SeqCst) {
        wake();
    }
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// Its window while it is there. The wallpaper has to stay behind that.
pub fn window() -> Option<HWND> {
    Some(HWND(WINDOW.load(SeqCst) as _)).filter(|h| !h.is_invalid() && SHOWN.load(SeqCst))
}

const SIZE: (f32, f32) = (900.0, 420.0);

struct Text {
    time: String,
    date: String,
    song: Option<(String, String)>,
}

/// "Thursday, 31 December" in the language and order of Windows.
fn date(now: &SYSTEMTIME) -> String {
    let mut order = [0u16; 80];
    let mut out = [0u16; 120];
    unsafe {
        // The long date, but nobody needs the year.
        let n = GetLocaleInfoEx(None, LOCALE_SMONTHDAY, Some(&mut order));
        let order = format!("dddd, {}\0", String::from_utf16_lossy(&order[..(n - 1).max(0) as usize]));
        let order: Vec<u16> = order.encode_utf16().collect();
        let n = GetDateFormatEx(None, ENUM_DATE_FORMATS_FLAGS(0), Some(now), windows_core::PCWSTR(order.as_ptr()), Some(&mut out), None);
        String::from_utf16_lossy(&out[..(n - 1).max(0) as usize])
    }
}

fn text(c: &config::Curtain) -> Text {
    let now = unsafe { GetLocalTime() };
    Text {
        time: island::clock_text(now.wHour, now.wMinute, c.hours24),
        date: if c.date { date(&now) } else { String::new() },
        song: media::now().filter(|t| c.song && t.playing && !t.title.is_empty()).map(|t| (t.title.clone(), t.artist.clone())),
    }
}

fn draw(c: &Canvas, t: &Text) -> Result<()> {
    const WHITE: D2D1_COLOR_F = paint::WHITE;
    let black = |a| D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a };
    let (w, _) = SIZE;
    // A soft edge, as nobody knows how bright the wallpaper is.
    let line = |text: &str, size: f32, weight: i32, y: f32, tall: f32, a: f32| -> Result<()> {
        for (dx, dy, s) in [(0.0, 2.0, 0.22), (0.0, 1.0, 0.18), (1.0, 1.0, 0.1), (-1.0, 1.0, 0.1), (0.0, 4.0, 0.08)] {
            c.line(text, size, weight, Align::Center, rect(20.0 + dx, y + dy, w - 40.0, tall), black(s))?;
        }
        c.line(text, size, weight, Align::Center, rect(20.0, y, w - 40.0, tall), faded(WHITE, a))
    };
    line(&t.date, 24.0, 600, 24.0, 36.0, 0.94)?;
    line(&t.time, 128.0, 600, 56.0, 160.0, 0.97)?;
    if let Some((title, artist)) = &t.song {
        let wide = c.line_width(title, 15.0, 600)?.max(c.line_width(artist, 13.0, 400)?).clamp(120.0, 340.0) + 74.0;
        let r = rect((w - wide) / 2.0, 260.0, wide, 60.0);
        c.pill(r, 20.0, black(0.36))?;
        c.outline(r, 20.0, 1.0, faded(WHITE, 0.14))?;
        c.glyph('\u{E8D6}', 20.0, rect(r.left + 14.0, r.top, 28.0, 60.0), faded(WHITE, 0.9))?;
        c.line(title, 15.0, 600, Align::Left, rect(r.left + 54.0, r.top + 9.0, wide - 70.0, 22.0), WHITE)?;
        c.line(artist, 13.0, 400, Align::Left, rect(r.left + 54.0, r.top + 30.0, wide - 70.0, 20.0), faded(WHITE, 0.76))?;
    }
    Ok(())
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    loop {
        float::touches();
        if SHOWN.load(SeqCst) {
            let hwnd = float::window(w!("RustPaper lock screen"), true)?;
            WINDOW.store(hwnd.0 as isize, SeqCst);
            let done = stay(hwnd);
            WINDOW.store(0, SeqCst);
            let _ = unsafe { DestroyWindow(hwnd) };
            done?;
            continue;
        }
        platform::rest(u32::MAX);
    }
}

fn stay(hwnd: HWND) -> Result<()> {
    let (m, k) = float::main_monitor();
    // As large as the monitor allows.
    let k = k * ((m.w() as f32 / k) / 1920.0).clamp(0.6, 1.6);
    let (w, h) = ((SIZE.0 * k) as i32, (SIZE.1 * k) as i32);
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), (m.l + m.r - w) / 2, m.t + m.h() * 9 / 100, w, h, SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::device()?, hwnd, (w as u32, h as u32), k)?;
    let wish = WISH.lock().unwrap().clone().unwrap_or_default();
    let mut seen = Spring { to: 1.0, ..Spring::new(0.0) };
    let mut last = Instant::now();
    layer.pose(1.0, 0.0, 0.0)?;
    layer.canvas.frame(|| draw(&layer.canvas, &text(&wish)))?;
    float::show(hwnd, true);
    while SHOWN.load(SeqCst) {
        float::touches();
        let now = Instant::now();
        // It comes together with the wallpaper, which takes a second.
        seen.step(now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03) * 0.5);
        layer.pose(1.0, 0.0, seen.at.min(1.0))?;
        if seen.still() {
            layer.canvas.frame(|| draw(&layer.canvas, &text(&wish)))?;
            platform::rest(Duration::from_secs(1).as_millis() as u32);
            last = Instant::now();
        } else {
            let _ = unsafe { DwmFlush() };
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_has_a_day_and_no_year() {
        let d = date(&SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 31, wDayOfWeek: 4, ..Default::default() });
        assert!(d.contains("31") && !d.contains("2026") && d.len() > 8, "{d}");
    }

    #[test]
    #[ignore]
    fn picture_of_the_lock_screen() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let c = Canvas::bare(paint::device().unwrap(), (900, 420), 1.0).unwrap();
        let mut t = text(&config::Curtain::default());
        t.song = Some(("No Idea".into(), "Don Toliver".into()));
        c.frame(|| draw(&c, &t)).unwrap();
        c.snapshot().unwrap().save(dir.join("curtain.png")).unwrap();
    }
}
