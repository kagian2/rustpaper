//! Alt+Tab: live pictures of all windows in one panel. A short tap switches
//! at once without showing anything.
//!
//! The keys come from `tap.rs`. The compositor draws the pictures of the
//! windows; here only the panel behind them is drawn, while something moves.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, *}, Direct3D11::ID3D11Device, DirectComposition::*, Dwm::*, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, Interface, w};
use windows_numerics::Matrix3x2;

use crate::{
    config, genie,
    glass::{Dwm, Picture, unseen},
    icons::{self, Icon},
    island::Spring,
    paint::{self, Align, Layer, WHITE, faded, rect},
    platform::{self, class_name},
    tap,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Word {
    Next,
    Previous,
    Up,
    Down,
    Take,
    Close,
    /// Close the chosen window.
    Quit,
}

/// Only shown when the keys are held longer than this.
const TAP: Duration = Duration::from_millis(110);

static OPEN: AtomicBool = AtomicBool::new(false);
static WORDS: Mutex<Vec<Word>> = Mutex::new(Vec::new());
static CONFIG: Mutex<Option<config::Switcher>> = Mutex::new(None);
/// The program behind a window, by its handle, and the icons of programs.
type Icons = (HashMap<isize, String>, HashMap<String, Icon>);
static ICONS: LazyLock<Mutex<Icons>> = LazyLock::new(Default::default);

/// Finds icons, which can take a while, and wakes the panel for each.
fn reader(asked: Receiver<Vec<isize>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(windows) = asked.recv() {
        // Handles are used again for other windows.
        ICONS.lock().unwrap().0.retain(|h, _| windows.contains(h));
        for h in windows {
            if ICONS.lock().unwrap().0.contains_key(&h) {
                continue;
            }
            let Some(source) = icons::source(HWND(h as _)) else { continue };
            if !ICONS.lock().unwrap().1.contains_key(&source) {
                let Ok(icon) = icons::load(&source, 32) else { continue };
                ICONS.lock().unwrap().1.insert(source.clone(), icon);
            }
            ICONS.lock().unwrap().0.insert(h, source);
            unsafe {
                let _ = SetEvent(HANDLE(*WAKE as _));
            }
        }
    }
}

static WAKE: LazyLock<usize> =
    LazyLock::new(|| unsafe { CreateEventW(None, false, false, None).expect("event").0 as usize });

pub fn configure(c: &config::Switcher) {
    static START: Once = Once::new();
    *CONFIG.lock().unwrap() = Some(c.clone());
    if c.on {
        START.call_once(|| {
            std::thread::spawn(|| {
                if let Err(e) = run() {
                    log::error!("switcher: {e:#}");
                }
                // Alt+Tab goes back to Windows.
                tap::no_tab();
            });
        });
    }
}

pub fn open() -> bool {
    OPEN.load(SeqCst)
}

pub fn begin(backwards: bool) {
    WORDS.lock().unwrap().clear();
    OPEN.store(true, SeqCst);
    tell(if backwards { Word::Previous } else { Word::Next });
}

pub fn tell(word: Word) {
    WORDS.lock().unwrap().push(word);
    unsafe {
        let _ = SetEvent(HANDLE(*WAKE as _));
    }
}

/// Windows one can switch to, the last used first.
fn windows() -> Vec<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        unsafe {
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            let wanted = IsWindowVisible(hwnd).as_bool()
                && cloaked == 0
                && !ex.contains(WS_EX_TOOLWINDOW)
                && (!owned || ex.contains(WS_EX_APPWINDOW))
                && !ex.contains(WS_EX_NOACTIVATE)
                && GetWindowTextLengthW(hwnd) > 0
                && !matches!(class_name(hwnd).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd");
            if wanted {
                (*(out.0 as *mut Vec<HWND>)).push(hwnd);
            }
        }
        true.into()
    }
    let mut all = Vec::<HWND>::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize));
    }
    // What is minimized was not used last, whatever Windows says.
    let (up, down): (Vec<_>, Vec<_>) = all.into_iter().partition(|h| unsafe { !IsIconic(*h).as_bool() });
    up.into_iter().chain(down).collect()
}

/// Space around the panel's contents and between the cards, and the line with
/// the name above a picture.
const EDGE: f32 = 16.0;
const PAD: f32 = 10.0;
const NAME: f32 = 34.0;

/// Where a card is: x, y, width, height.
type Card = [f32; 4];

/// Put cards of these shapes (width by height) into rows, no wider and taller
/// than `room`. Gives the size of the panel too.
fn arrange(shapes: &[f32], room: (f32, f32), size: f32) -> (Vec<Card>, (f32, f32)) {
    let mut tall = 170.0 * size;
    loop {
        let mut rows: Vec<Vec<f32>> = vec![vec![]];
        let inner = room.0 - 2.0 * EDGE;
        for s in shapes {
            let wide = (tall * s).clamp(tall * 0.8, tall * 1.9) + 2.0 * PAD;
            let row = rows.last_mut().unwrap();
            if !row.is_empty() && row.iter().sum::<f32>() + wide > inner {
                rows.push(vec![wide]);
            } else {
                row.push(wide);
            }
        }
        let line = tall + NAME + 2.0 * PAD;
        let height = rows.len() as f32 * line + 2.0 * EDGE;
        if height > room.1 && tall > 40.0 {
            tall *= 0.9;
            continue;
        }
        let sum = |r: &Vec<f32>| r.iter().sum::<f32>();
        let widest = rows.iter().map(sum).fold(0.0, f32::max);
        let mut cards = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let mut x = EDGE + (widest - sum(row)) / 2.0;
            for wide in row {
                cards.push([x, EDGE + i as f32 * line, *wide, line]);
                x += wide;
            }
        }
        return (cards, (widest + 2.0 * EDGE, height));
    }
}

/// The card above or below another one.
fn beside(cards: &[Card], now: usize, down: bool) -> usize {
    let [x, y, w, _] = cards[now];
    let mid = x + w / 2.0;
    let other = |c: &Card| if down { c[1] > y + 1.0 } else { c[1] < y - 1.0 };
    let far = |c: &Card| ((c[1] - y).abs() * 100.0 + (c[0] + c[2] / 2.0 - mid).abs()) as i32;
    (0..cards.len()).filter(|i| other(&cards[*i])).min_by_key(|i| far(&cards[*i])).unwrap_or(now)
}

struct Item {
    window: isize,
    title: String,
    icon: Option<ID2D1BitmapBrush>,
    _picture: Option<Picture>,
}

struct Shown {
    layer: Layer,
    items: Vec<Item>,
    cards: Vec<Card>,
    scale: f32,
    size: (i32, i32),
    /// Where the light around the chosen card is.
    ring: [Spring; 4],
    seen: Spring,
}

thread_local! {
    /// Where the mouse is and whether it clicked.
    static MOUSE: RefCell<(Option<(f32, f32)>, bool)> = const { RefCell::new((None, false)) };
}

fn title(h: HWND) -> String {
    let mut text = [0u16; 200];
    // Asks Windows, not the program, which may hang.
    let n = unsafe { InternalGetWindowText(h, &mut text) };
    String::from_utf16_lossy(&text[..n.max(0) as usize])
}

impl Shown {
    fn new(device: ID3D11Device, hwnd: HWND, windows: &[HWND], chosen: usize, config: &config::Switcher) -> Result<Self> {
        unsafe {
            let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let m = info.rcMonitor;
            let (mut dpi, mut other) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other);
            let scale = dpi as f32 / 96.0;
            let shapes: Vec<f32> = windows
                .iter()
                .map(|h| {
                    let mut r = RECT::default();
                    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                    let _ = GetWindowRect(*h, &mut r);
                    if IsIconic(*h).as_bool() && GetWindowPlacement(*h, &mut p).is_ok() {
                        r = p.rcNormalPosition;
                    }
                    (r.right - r.left).max(1) as f32 / (r.bottom - r.top).max(1) as f32
                })
                .collect();
            let room = ((m.right - m.left) as f32 / scale * 0.86, (m.bottom - m.top) as f32 / scale * 0.86);
            let (cards, (w, h)) = arrange(&shapes, room, config.size.clamp(50, 200) as f32 / 100.0);
            let size = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
            let at = ((m.left + m.right - size.0) / 2, (m.top + m.bottom - size.1) / 2);
            SetWindowPos(hwnd, Some(HWND_TOPMOST), at.0, at.1, size.0, size.1, SWP_NOACTIVATE)?;

            let layer = Layer::new(device, hwnd, (size.0 as u32, size.1 as u32), scale)?;
            let dev = &layer.dev;
            let make3: IDCompositionDevice3 = dev.cast()?;
            let dwm = Dwm::get()?;

            let mut items = Vec::new();
            for (window, [x, y, w, h]) in windows.iter().zip(&cards) {
                // A minimized window has no picture, only its icon.
                let picture = if IsIconic(*window).as_bool() { None } else { genie::place(*window) }.and_then(|p| {
                    let (wide, tall) = ((p.seen.right - p.seen.left) as f32, (p.seen.bottom - p.seen.top) as f32);
                    let (dx, dy) = (p.seen.left - p.all.left, p.seen.top - p.all.top);
                    let from = RECT { left: dx, top: dy, right: dx + wide as i32, bottom: dy + tall as i32 };
                    let live = dwm.picture(hwnd, *window, from, dev).ok()?;
                    let (bw, bh) = ((w - 2.0 * PAD) * scale, (h - NAME - 2.0 * PAD) * scale);
                    let k = (bw / wide).min(bh / tall);
                    let (left, top) = ((x + PAD) * scale + (bw - wide * k) / 2.0, (y + PAD + NAME) * scale + (bh - tall * k) / 2.0);
                    let holder = dev.CreateVisual().ok()?;
                    holder.SetTransform2(&Matrix3x2 { M11: k, M22: k, M31: left, M32: top, ..Default::default() }).ok()?;
                    let clip = make3.CreateRectangleClip().ok()?;
                    round(&clip, wide, tall, 8.0 * scale / k).ok()?;
                    holder.SetClip(&clip).ok()?;
                    holder.AddVisual(&live.visual, true, None).ok()?;
                    layer.root.AddVisual(&holder, true, &layer.back).ok()?;
                    Some(live)
                });
                items.push(Item { window: window.0 as isize, title: title(*window), icon: None, _picture: picture });
            }
            let ring = cards[chosen].map(Spring::new);
            Ok(Self { layer, items, cards, scale, size, ring, seen: Spring { to: 1.0, ..Spring::new(0.0) } })
        }
    }

    /// Take the icons that are there by now. True if one is new.
    fn load_icons(&mut self) -> bool {
        let icons = ICONS.lock().unwrap();
        let mut new = false;
        for (item, [x, y, _, _]) in self.items.iter_mut().zip(&self.cards).filter(|i| i.0.icon.is_none()) {
            let Some(i) = icons.0.get(&item.window).and_then(|s| icons.1.get(s)) else { continue };
            item.icon = self.layer.canvas.picture(&i.px, i.w, i.h).ok();
            if let Some(b) = &item.icon {
                let (kx, ky) = (18.0 / i.w as f32, 18.0 / i.h as f32);
                unsafe { b.SetTransform(&Matrix3x2 { M11: kx, M12: 0.0, M21: 0.0, M22: ky, M31: x + PAD + 2.0, M32: y + PAD + 6.0 }) };
                new = true;
            }
        }
        new
    }

    fn draw(&self) -> Result<()> {
        let c = &self.layer.canvas;
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        c.frame(|| {
            c.pill(rect(0.0, 0.0, w, h), 20.0, D2D1_COLOR_F { r: 0.075, g: 0.075, b: 0.085, a: 0.94 })?;
            c.outline(rect(0.0, 0.0, w, h), 20.0, 1.0, faded(WHITE, 0.1))?;
            let [x, y, rw, rh] = self.ring.map(|s| s.at);
            c.pill(rect(x, y, rw, rh), 14.0, faded(WHITE, 0.1))?;
            c.outline(rect(x, y, rw, rh), 14.0, 2.0, faded(WHITE, 0.85))?;
            for (item, [x, y, w, h]) in self.items.iter().zip(&self.cards) {
                // The name does not jump when the icon arrives.
                let left = x + PAD + 28.0;
                if let Some(icon) = &item.icon {
                    unsafe { c.dc.FillRectangle(&rect(x + PAD + 2.0, y + PAD + 6.0, 18.0, 18.0), icon) };
                }
                c.text(&item.title, 13.0, false, Align::Left, rect(left, y + PAD, x + w - PAD - 2.0 - left, 30.0), faded(WHITE, 0.92))?;
                if item._picture.is_none() {
                    let r = rect(x + PAD, y + PAD + NAME, w - 2.0 * PAD, h - NAME - 2.0 * PAD);
                    c.pill(r, 8.0, faded(WHITE, 0.05))?;
                    c.text("Minimized", 12.0, false, Align::Center, r, faded(WHITE, 0.55))?;
                }
            }
            Ok(())
        })
    }

    /// One step of what moves. False when all is still.
    fn step(&mut self, seconds: f32, chosen: usize) -> Result<bool> {
        for (s, to) in self.ring.iter_mut().zip(self.cards[chosen]) {
            s.to = to;
            s.step(seconds);
        }
        self.seen.step(seconds);
        let moving = self.ring.iter().chain([&self.seen]).any(|s| !s.still());
        self.draw()?;
        self.layer.pose(0.96 + 0.04 * self.seen.at, 0.0, self.seen.at)?;
        Ok(moving)
    }

    fn under(&self, (x, y): (f32, f32)) -> Option<usize> {
        let (x, y) = (x / self.scale, y / self.scale);
        self.cards.iter().position(|c| (c[0]..c[0] + c[2]).contains(&x) && (c[1]..c[1] + c[3]).contains(&y))
    }
}

/// A clip with round corners.
pub fn round(clip: &IDCompositionRectangleClip, w: f32, h: f32, r: f32) -> windows_core::Result<()> {
    unsafe {
        clip.SetLeft2(0.0)?;
        clip.SetTop2(0.0)?;
        clip.SetRight2(w)?;
        clip.SetBottom2(h)?;
        clip.SetTopLeftRadiusX2(r)?;
        clip.SetTopLeftRadiusY2(r)?;
        clip.SetTopRightRadiusX2(r)?;
        clip.SetTopRightRadiusY2(r)?;
        clip.SetBottomLeftRadiusX2(r)?;
        clip.SetBottomLeftRadiusY2(r)?;
        clip.SetBottomRightRadiusX2(r)?;
        clip.SetBottomRightRadiusY2(r)
    }
}

fn window() -> Result<HWND> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperSwitcher");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(ex, class, w!("RustPaper switcher"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        unseen(hwnd);
        Ok(hwnd)
    }
}

/// Wait for more words, `ms` at most.
fn wait(ms: u32) {
    unsafe {
        MsgWaitForMultipleObjectsEx(Some(&[HANDLE(*WAKE as _)]), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let hwnd = window()?;
        let (ask, asked) = channel();
        std::thread::spawn(move || reader(asked));
        // The first time should be as quick as any other.
        let mut device = None;
        let all = windows();
        let _ = ask.send(all.iter().map(|h| h.0 as isize).collect());
        let _ = Shown::new(paint::warm(&mut device)?, hwnd, &all[..all.len().min(1)], 0, &Default::default()).and_then(|s| s.draw());
        loop {
            wait(INFINITE);
            if !open() {
                continue;
            }
            let config = CONFIG.lock().unwrap().clone().unwrap_or_default();
            let taken = session(hwnd, &config, &mut device, &ask).unwrap_or_else(|e| {
                log::warn!("switcher: {e:#}");
                None
            });
            let _ = ShowWindow(hwnd, SW_HIDE);
            OPEN.store(false, SeqCst);
            if let Some(h) = taken {
                tap::activate(h);
            }
        }
    }
}

/// From the first Tab until the keys are let go. The window to switch to.
fn session(
    hwnd: HWND, config: &config::Switcher, device: &mut Option<ID3D11Device>, ask: &Sender<Vec<isize>>,
) -> Result<Option<HWND>> {
    let mut all = windows();
    if all.is_empty() {
        return Ok(None);
    }
    // Before the first Tab: the window in use, or nothing if that is the desktop.
    let front = unsafe { GetAncestor(platform::front(), GA_ROOTOWNER) };
    let mut at: i64 = match all.iter().position(|h| *h == front) {
        // Windows that always stay on top come before it otherwise.
        Some(i) => {
            all[..=i].rotate_right(1);
            0
        }
        None => -1,
    };
    let began = Instant::now();
    let _ = ask.send(all.iter().map(|h| h.0 as isize).collect());
    let mut shown: Option<Shown> = None;
    let mut last = Instant::now();
    let mut moving = true;
    MOUSE.set((None, false));
    let mut rested = None;
    loop {
        let words = std::mem::take(&mut *WORDS.lock().unwrap());
        let mut done = unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } >= 0;
        for word in words {
            let count = all.len() as i64;
            match word {
                Word::Next => at = (at + 1) % count,
                Word::Previous => at = if at < 0 { count - 1 } else { (at + count - 1) % count },
                Word::Up | Word::Down => {
                    if let Some(s) = &shown {
                        at = beside(&s.cards, at.max(0) as usize, word == Word::Down) as i64;
                    }
                }
                Word::Take => done = true,
                Word::Close => return Ok(None),
                Word::Quit => {
                    let h = all.remove(at.max(0) as usize);
                    unsafe {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    if all.is_empty() {
                        return Ok(None);
                    }
                    at = at.clamp(0, all.len() as i64 - 1);
                    shown = None;
                }
            }
            moving = true;
        }
        let (mouse, clicked) = MOUSE.replace((MOUSE.with_borrow(|m| m.0), false));
        if let Some(s) = &shown {
            // Where the mouse happens to be when it opens is no choice.
            let first = *rested.get_or_insert(mouse);
            if let Some(i) = mouse.filter(|m| Some(*m) != first).and_then(|m| s.under(m)) {
                moving |= at != i as i64;
                if clicked || Some(mouse) != rested {
                    at = i as i64;
                }
                rested = Some(mouse);
            }
            done |= clicked;
        }
        let chosen = at.max(0) as usize;
        if done {
            return Ok(all.get(chosen).copied());
        }
        if shown.is_none() {
            if began.elapsed() < TAP {
                wait((TAP - began.elapsed().min(TAP)).as_millis() as u32 + 1);
                continue;
            }
            let mut s = Shown::new(paint::warm(device)?, hwnd, &all, chosen, config).context("panel")?;
            s.load_icons();
            s.step(0.0, chosen)?;
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            log::debug!("switcher: {} windows, there after {:?}", all.len(), began.elapsed());
            shown = Some(s);
            last = Instant::now();
        }
        moving |= shown.as_mut().is_some_and(Shown::load_icons);
        if let Some(s) = shown.as_mut().filter(|_| moving) {
            let now = Instant::now();
            moving = s.step(now.duration_since(last).as_secs_f32().min(0.05), chosen)?;
            last = now;
            unsafe {
                let _ = DwmFlush();
            }
            wait(0);
        } else {
            wait(50);
            last = Instant::now();
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || ((lp.0 & 0xffff) as i16 as f32, (lp.0 >> 16 & 0xffff) as i16 as f32);
    match msg {
        WM_MOUSEMOVE => MOUSE.with_borrow_mut(|m| m.0 = Some(point())),
        WM_LBUTTONUP => MOUSE.set((Some(point()), true)),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything but showing it: windows out of sight, a picture into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn panel_out_of_sight() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let all: Vec<HWND> = [(900, 500), (400, 700), (1200, 400)]
                .map(|(w, h)| CreateWindowExW(ex, w!("STATIC"), w!("A window of the test"), WS_POPUP, -9000, -9000, w, h, None, None, None, None).unwrap())
                .to_vec();
            for h in &all {
                let _ = ShowWindow(*h, SW_SHOWNOACTIVATE);
            }
            let hwnd = window().unwrap();
            let mut kept = None;
            let began = Instant::now();
            drop(Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all[..1], 0, &Default::default()).unwrap());
            println!("warm after {:?}", began.elapsed());
            let began = Instant::now();
            let mut s = Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all, 0, &Default::default()).unwrap();
            s.step(0.0, 0).unwrap();
            println!("ready after {:?}, live pictures {}", began.elapsed(), s.items.iter().filter(|i| i._picture.is_some()).count());
            let mut frames = 0;
            while s.step(1.0 / 60.0, 1).unwrap() {
                frames += 1;
                assert!(frames < 200, "never comes to rest");
            }
            println!("at rest after {frames} frames");
            assert!(s.items.iter().all(|i| i._picture.is_some()));
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            s.layer.canvas.snapshot().unwrap().save(dir.join("switcher.png")).unwrap();
        }
    }

    #[test]
    fn cards_fit_and_never_overlap() {
        for n in [1, 2, 7, 25, 60] {
            let shapes: Vec<f32> = (0..n).map(|i| [1.78, 0.6, 1.2, 3.5][i % 4]).collect();
            let (cards, (w, h)) = arrange(&shapes, (1650.0, 930.0), 1.0);
            assert_eq!(cards.len(), n);
            assert!(w <= 1650.0 && h <= 930.0, "{n}: {w} by {h}");
            for (i, a) in cards.iter().enumerate() {
                assert!(a[0] >= 0.0 && a[0] + a[2] <= w + 0.1 && a[1] + a[3] <= h);
                for b in &cards[i + 1..] {
                    assert!(a[1] != b[1] || a[0] + a[2] <= b[0] + 0.1);
                }
            }
        }
    }

    #[test]
    fn up_and_down_find_the_nearest_row() {
        let cards = [[0.0, 0.0, 100.0, 50.0], [100.0, 0.0, 100.0, 50.0], [50.0, 50.0, 100.0, 50.0], [0.0, 100.0, 200.0, 50.0]];
        assert_eq!((beside(&cards, 0, true), beside(&cards, 2, true), beside(&cards, 3, false)), (2, 3, 2));
        assert_eq!((beside(&cards, 0, false), beside(&cards, 3, true)), (0, 3));
    }
}
