//! A line of text at the bottom of the screen that goes away by itself.

use std::{
    sync::{
        Mutex, Once,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::Dwm::DwmFlush,
    System::{Com::*, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};
use windows_core::w;

use crate::{
    float,
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform, start, theme,
};

static SAY: Mutex<Option<String>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);
const TALL: f32 = 40.0;
const WIDEST: f32 = 560.0;

/// Show it where the mouse is.
pub fn say(text: impl Into<String>) {
    static START: Once = Once::new();
    let text = text.into();
    log::debug!("toast: {text}");
    *SAY.lock().unwrap() = Some(text);
    START.call_once(|| platform::keep("toast", run, || {}));
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

fn draw(c: &Canvas, text: &str, wide: f32) -> Result<()> {
    let skin = theme::skin(start::SHEET);
    let r = rect(0.0, 0.0, wide, TALL);
    c.pill(r, TALL / 2.0, faded(skin.base, skin.pill(0.95)))?;
    c.outline(r, TALL / 2.0, 1.0, skin.mark(0.1))?;
    c.line(text, 13.0, 600, Align::Center, rect(18.0, 0.0, wide - 36.0, TALL), skin.text)
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper message"), true)?;
    // Not part of the next screenshot or of a saved game.
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
    loop {
        float::touches();
        // Never above a game that has the screen for itself.
        let Some(text) = SAY.lock().unwrap().take() else {
            platform::rest(u32::MAX);
            continue;
        };
        if !platform::exclusive_game() {
            show(hwnd, &text)?;
            float::show(hwnd, false);
        }
    }
}

fn show(hwnd: HWND, text: &str) -> Result<()> {
    let (m, k) = platform::cursor().map_or_else(float::main_monitor, float::monitor);
    let device = paint::device()?;
    let wide = (Canvas::bare(device.clone(), (8, 8), 1.0)?.line_width(text, 13.0, 600)? + 40.0).clamp(90.0, WIDEST);
    let (w, h) = ((wide * k).ceil() as i32, (TALL * k).ceil() as i32);
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), (m.l + m.r - w) / 2, m.b - h - (96.0 * k) as i32, w, h, SWP_NOACTIVATE)? };
    let layer = Layer::new(device, hwnd, (w as u32, h as u32), k)?;
    layer.canvas.frame(|| draw(&layer.canvas, text, wide))?;
    layer.pose(0.94, 0.0, 0.0)?;
    float::show(hwnd, true);
    let mut s = Spring { to: 1.0, ..Spring::new(0.0) };
    // Longer ones take longer to read.
    let until = Instant::now() + Duration::from_millis(1700 + 35 * text.chars().count().min(90) as u64);
    let mut last = Instant::now();
    loop {
        float::touches();
        let now = Instant::now();
        if now > until || SAY.lock().unwrap().is_some() {
            s.to = 0.0;
        }
        s.step(now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03));
        layer.pose(0.94 + 0.06 * s.at, 0.0, s.at * 1.4)?;
        if s.to == 0.0 && s.at < 0.04 {
            return Ok(());
        }
        if s.still() {
            platform::rest(until.saturating_duration_since(now).as_millis().max(1) as u32);
            last = Instant::now();
        } else {
            let _ = unsafe { DwmFlush() };
        }
    }
}
