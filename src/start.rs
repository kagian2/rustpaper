//! A small Start menu on the Windows key: type to find a program, Enter to
//! start it. Chosen programs come first; a right click adds or removes one.
//!
//! The Start button of the taskbar and Win with another key stay Windows' own.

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

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, *}, Dwm::DwmFlush, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Power::SetSuspendState, Shutdown::LockWorkStation, Threading::*},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::w;
use windows_numerics::Matrix3x2;

use crate::{
    cmd::{self, Cmd},
    config,
    icons::{self, Icon},
    island::Spring,
    paint::{self, Align, Layer, WHITE, faded, rect},
    platform, tap,
};

/// In units of 1/96 inch.
const W: f32 = 640.0;
const H: f32 = 580.0;
const EDGE: f32 = 24.0;
const TOP: f32 = 88.0;
const FOOT: f32 = 60.0;
const COLUMNS: usize = 6;
const CELL: (f32, f32) = ((W - 2.0 * EDGE) / COLUMNS as f32, 100.0);
/// Name lists change when programs are installed.
const FRESH: Duration = Duration::from_secs(60);

static TOGGLE: AtomicBool = AtomicBool::new(false);
static CONFIG: Mutex<Option<config::Start>> = Mutex::new(None);
static WAKE: LazyLock<usize> =
    LazyLock::new(|| unsafe { CreateEventW(None, false, false, None).expect("event").0 as usize });

pub fn configure(c: &config::Start) {
    static START: Once = Once::new();
    *CONFIG.lock().unwrap() = Some(c.clone());
    if c.on {
        START.call_once(|| {
            std::thread::spawn(|| {
                if let Err(e) = run() {
                    log::error!("start menu: {e:#}");
                }
            });
        });
        wake();
    }
}

fn wake() {
    unsafe {
        let _ = SetEvent(HANDLE(*WAKE as _));
    }
}

pub fn toggle() {
    TOGGLE.store(true, SeqCst);
    wake();
}

fn pins() -> Vec<String> {
    CONFIG.lock().unwrap().as_ref().map(|c| c.pins.clone()).unwrap_or_default()
}

/// Name and id.
type App = (String, String);

enum News {
    Apps(Vec<App>),
    Icon(String, Icon),
}

/// Reads names and icons, which takes seconds the first time.
fn reader(asked: Receiver<i32>, news: Sender<News>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut known: Vec<String> = Vec::new();
    while let Ok(size) = asked.recv() {
        let all = match icons::programs() {
            Ok(a) => a,
            Err(e) => {
                log::warn!("start menu: {e:#}");
                continue;
            }
        };
        let _ = news.send(News::Apps(all.clone()));
        wake();
        for (_, id) in all {
            if !known.contains(&id)
                && let Ok(i) = icons::load(&id, size)
            {
                known.push(id.clone());
                if news.send(News::Icon(id, i)).is_err() {
                    return;
                }
                wake();
            }
        }
    }
}

/// Which programs to show, best first: those chosen, then the rest by name.
fn find<'a>(all: &'a [App], pins: &[String], typed: &str) -> Vec<&'a App> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        let first = pins.iter().filter_map(|p| all.iter().find(|a| a.1 == *p));
        return first.chain(all.iter().filter(|a| !pins.contains(&a.1))).collect();
    }
    let rank = |a: &App| {
        let n = a.0.to_lowercase();
        if n.starts_with(&typed) {
            Some(0)
        } else if n.split([' ', '-', '.', '(']).any(|w| w.starts_with(&typed)) {
            Some(1)
        } else if n.split(' ').filter_map(|w| w.chars().next()).collect::<String>().starts_with(&typed) {
            Some(2)
        } else {
            n.contains(&typed).then_some(3)
        }
    };
    let mut hits: Vec<_> = all.iter().filter_map(|a| Some((rank(a)?, !pins.contains(&a.1), a))).collect();
    // Stable, so names stay in order.
    hits.sort_by_key(|h| (h.0, h.1));
    hits.into_iter().map(|h| h.2).collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Power {
    Settings,
    Lock,
    Sleep,
    Restart,
    Off,
}

const POWERS: [(Power, char, &str); 5] = [
    (Power::Settings, '\u{E713}', "Settings"),
    (Power::Lock, '\u{E72E}', "Lock"),
    (Power::Sleep, '\u{E708}', "Sleep"),
    (Power::Restart, '\u{E777}', "Restart"),
    (Power::Off, '\u{E7E8}', "Shut down"),
];

fn power_place(i: usize) -> D2D_RECT_F {
    rect(W - EDGE - (POWERS.len() - i) as f32 * 40.0 + 4.0, H - FOOT + 12.0, 36.0, 36.0)
}

fn power(p: Power) {
    let system = |args: &str| {
        let exe = std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into()) + r"\System32\shutdown.exe";
        use std::os::windows::process::CommandExt;
        // Without force: programs with unsaved work may still object.
        if let Err(e) = std::process::Command::new(exe).args(args.split(' ')).creation_flags(CREATE_NO_WINDOW.0).spawn() {
            log::warn!("start menu: {e}");
        }
    };
    unsafe {
        match p {
            Power::Settings => drop(icons::launch("ms-settings:")),
            Power::Lock => drop(LockWorkStation()),
            Power::Sleep => drop(SetSuspendState(false, false, false)),
            Power::Restart => system("/r /t 0"),
            Power::Off => system("/s /t 0"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Input {
    Letter(char),
    Key(u16),
    Move(f32, f32),
    Click(f32, f32),
    Right(f32, f32),
    Wheel(f32),
    Away,
}

thread_local! {
    static INPUT: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
struct Menu {
    apps: Vec<App>,
    icons: HashMap<String, Icon>,
    typed: String,
    chosen: usize,
    scroll: Option<Spring>,
    /// Asked once whether to really do it.
    sure: Option<Power>,
    mouse: (f32, f32),
}

enum Act {
    Nothing,
    Redraw,
    Close,
    Launch(String),
    Power(Power),
    Pin(String),
}

impl Menu {
    fn found(&self) -> Vec<&App> {
        find(&self.apps, &pins(), &self.typed)
    }

    fn scrolled(&self) -> f32 {
        self.scroll.map_or(0.0, |s| s.at)
    }

    fn limit(&self, count: usize) -> f32 {
        (count.div_ceil(COLUMNS) as f32 * CELL.1 - (H - TOP - FOOT)).max(0.0)
    }

    fn cell(&self, x: f32, y: f32) -> Option<usize> {
        if !(TOP..H - FOOT).contains(&y) || !(EDGE..W - EDGE).contains(&x) {
            return None;
        }
        let row = ((y - TOP + self.scrolled()) / CELL.1) as usize;
        let i = row * COLUMNS + (((x - EDGE) / CELL.0) as usize).min(COLUMNS - 1);
        (i < self.found().len()).then_some(i)
    }

    fn roll(&mut self, to: f32, count: usize) {
        let limit = self.limit(count);
        self.scroll.get_or_insert(Spring::new(0.0)).to = to.clamp(0.0, limit);
    }

    fn input(&mut self, i: Input) -> Act {
        let count = self.found().len();
        let power_at = |x: f32, y: f32| {
            (0..POWERS.len()).find(|i| {
                let r = power_place(*i);
                (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
            })
        };
        match i {
            Input::Letter(c) => {
                if c == '\u{8}' {
                    self.typed.pop();
                } else if !c.is_control() && self.typed.chars().count() < 60 {
                    self.typed.push(c);
                }
                (self.chosen, self.scroll, self.sure) = (0, None, None);
                Act::Redraw
            }
            Input::Key(k) => {
                let last = count.saturating_sub(1);
                match VIRTUAL_KEY(k) {
                    VK_ESCAPE if self.typed.is_empty() => return Act::Close,
                    VK_ESCAPE => (self.typed, self.chosen, self.scroll) = (String::new(), 0, None),
                    VK_RETURN => {
                        // Like the Run window for what is no program here.
                        let run = Some(self.typed.trim().to_string()).filter(|t| !t.is_empty());
                        return self.found().get(self.chosen).map(|a| a.1.clone()).or(run).map_or(Act::Nothing, Act::Launch);
                    }
                    VK_RIGHT | VK_TAB => self.chosen = (self.chosen + 1).min(last),
                    VK_LEFT => self.chosen = self.chosen.saturating_sub(1),
                    VK_DOWN => self.chosen = (self.chosen + COLUMNS).min(last),
                    VK_UP => self.chosen = self.chosen.checked_sub(COLUMNS).unwrap_or(self.chosen),
                    _ => return Act::Nothing,
                }
                // Keep it in sight.
                let row = (self.chosen / COLUMNS) as f32 * CELL.1;
                let now = self.scroll.map_or(0.0, |s| s.to);
                let room = H - TOP - FOOT - CELL.1;
                self.roll(now.clamp((row - room).max(0.0), row), count);
                Act::Redraw
            }
            Input::Move(x, y) => {
                self.mouse = (x, y);
                if let Some(i) = self.cell(x, y) {
                    self.chosen = i;
                }
                Act::Redraw
            }
            Input::Wheel(n) => {
                let now = self.scroll.map_or(0.0, |s| s.to);
                self.roll(now - n * CELL.1, count);
                Act::Redraw
            }
            Input::Click(x, y) => {
                if let Some(i) = self.cell(x, y) {
                    return Act::Launch(self.found()[i].1.clone());
                }
                let Some(i) = power_at(x, y) else {
                    self.sure = None;
                    return Act::Redraw;
                };
                let p = POWERS[i].0;
                if matches!(p, Power::Restart | Power::Off) && self.sure != Some(p) {
                    self.sure = Some(p);
                    return Act::Redraw;
                }
                Act::Power(p)
            }
            Input::Right(x, y) => self.cell(x, y).map_or(Act::Nothing, |i| Act::Pin(self.found()[i].1.clone())),
            Input::Away => Act::Close,
        }
    }

    fn draw(&self, layer: &Layer, brushes: &mut HashMap<String, ID2D1BitmapBrush>) -> Result<()> {
        let c = &layer.canvas;
        let (all, pins) = (self.found(), pins());
        let grey = faded(WHITE, 0.6);
        c.frame(|| {
            c.pill(rect(0.0, 0.0, W, H), 22.0, D2D1_COLOR_F { r: 0.075, g: 0.075, b: 0.085, a: 0.96 })?;
            c.outline(rect(0.0, 0.0, W, H), 22.0, 1.0, faded(WHITE, 0.1))?;
            c.pill(rect(EDGE, 24.0, W - 2.0 * EDGE, 44.0), 12.0, faded(WHITE, 0.07))?;
            c.glyph('\u{E721}', 15.0, rect(EDGE + 6.0, 24.0, 36.0, 44.0), grey)?;
            let line = rect(EDGE + 44.0, 24.0, W - 2.0 * EDGE - 60.0, 44.0);
            if self.typed.is_empty() {
                c.text("Search programs", 15.0, false, Align::Left, rect(line.left + 6.0, line.top, 300.0, 44.0), faded(WHITE, 0.5))?;
            } else {
                c.text(&self.typed, 15.0, false, Align::Left, line, WHITE)?;
            }
            let wide = if self.typed.is_empty() { 0.0 } else { c.width(&self.typed, 15.0)?.min(line.right - line.left) };
            c.pill(rect(line.left + wide + 1.0, 36.0, 1.5, 20.0), 0.7, faded(WHITE, 0.85))?;

            unsafe { c.dc.PushAxisAlignedClip(&rect(0.0, TOP, W, H - TOP - FOOT), D2D1_ANTIALIAS_MODE_ALIASED) };
            let from = self.scrolled();
            for (i, (name, id)) in all.iter().enumerate() {
                let (x, y) = (EDGE + (i % COLUMNS) as f32 * CELL.0, TOP + (i / COLUMNS) as f32 * CELL.1 - from);
                if y + CELL.1 < TOP || y > H - FOOT {
                    continue;
                }
                if i == self.chosen {
                    c.pill(rect(x + 3.0, y + 2.0, CELL.0 - 6.0, CELL.1 - 4.0), 12.0, faded(WHITE, 0.1))?;
                }
                let at = (x + CELL.0 / 2.0 - 20.0, y + 16.0);
                if !brushes.contains_key(id)
                    && let Some(p) = self.icons.get(id)
                {
                    brushes.insert(id.clone(), c.picture(&p.px, p.w, p.h)?);
                }
                if let (Some(b), Some(p)) = (brushes.get(id), self.icons.get(id)) {
                    unsafe {
                        b.SetTransform(&Matrix3x2 {
                            M11: 40.0 / p.w as f32, M12: 0.0, M21: 0.0, M22: 40.0 / p.h as f32, M31: at.0, M32: at.1,
                        });
                        c.dc.FillRectangle(&rect(at.0, at.1, 40.0, 40.0), b);
                    }
                } else {
                    c.pill(rect(at.0, at.1, 40.0, 40.0), 10.0, faded(WHITE, 0.08))?;
                }
                c.text(name, 12.0, false, Align::Center, rect(x + 6.0, y + 64.0, CELL.0 - 12.0, 22.0), faded(WHITE, 0.92))?;
                if self.typed.is_empty() && pins.contains(id) {
                    c.pill(rect(x + CELL.0 - 16.0, y + 10.0, 5.0, 5.0), 2.5, faded(WHITE, 0.45))?;
                }
            }
            if all.is_empty() && !self.typed.is_empty() {
                let text = format!("No program found. Enter runs \u{201C}{}\u{201D}", self.typed.trim());
                c.text(&text, 14.0, false, Align::Center, rect(EDGE, TOP + 120.0, W - 2.0 * EDGE, 30.0), grey)?;
            }
            unsafe { c.dc.PopAxisAlignedClip() };

            c.pill(rect(EDGE, H - FOOT, W - 2.0 * EDGE, 1.0), 0.0, faded(WHITE, 0.08))?;
            let mut hint = "Right click puts a program first".to_string();
            for (i, (p, code, name)) in POWERS.iter().enumerate() {
                let r = power_place(i);
                let over = (r.left..r.right).contains(&self.mouse.0) && (r.top..r.bottom).contains(&self.mouse.1);
                let sure = self.sure == Some(*p);
                if over || sure {
                    c.pill(r, 10.0, if sure { D2D1_COLOR_F { r: 0.78, g: 0.2, b: 0.2, a: 1.0 } } else { faded(WHITE, 0.1) })?;
                }
                c.glyph(*code, 16.0, r, faded(WHITE, if over || sure { 1.0 } else { 0.75 }))?;
                if sure {
                    hint = format!("Click again: {}", name.to_lowercase());
                } else if over && self.sure.is_none() {
                    hint = name.to_string();
                }
            }
            c.text(&hint, 12.5, false, Align::Left, rect(EDGE, H - FOOT + 12.0, 330.0, 36.0), grey)
        })
    }
}

/// Where the menu goes: over the Start button, on the monitor in use.
fn place() -> (i32, i32, i32, i32, f32) {
    unsafe {
        let monitor = platform::cursor().map_or_else(
            || MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY),
            |(x, y)| MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTOPRIMARY),
        );
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        let (m, free) = (info.rcMonitor, info.rcWork);
        let k = (dpi as f32 / 96.0).min((m.bottom - m.top) as f32 * 0.86 / H);
        let (w, h) = ((W * k) as i32, (H * k) as i32);
        let gap = (12.0 * k) as i32;
        // A taskbar that hides leaves no room for itself in the free area.
        let bottom = free.bottom.min(m.bottom - (60.0 * k) as i32);
        let x = if platform::icons_left() { m.left + gap } else { (m.left + m.right - w) / 2 };
        (x, bottom - h - gap, w, h, k)
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperStart");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(ex, class, w!("RustPaper start"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        let (ask, asked) = channel();
        let (send, news) = channel();
        std::thread::spawn(move || reader(asked, send));
        // As big as they are drawn, so they stay sharp.
        let size = |k: f32| (40.0 * k).round() as i32;
        let _ = ask.send(size(place().4));
        let mut read = Instant::now();

        let mut menu = Menu::default();
        // Opening should not wait for the graphics driver and the fonts.
        let mut device = None;
        let first = Layer::new(paint::warm(&mut device)?, hwnd, (64, 64), 1.0)?;
        menu.draw(&first, &mut HashMap::new())?;
        drop(first);
        let mut open: Option<(Layer, HashMap<String, ID2D1BitmapBrush>)> = None;
        // 0 is gone, 1 is there.
        let mut seen = Spring::new(0.0);
        let mut before = HWND::default();
        let mut last = Instant::now();
        let mut again = false;
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut redraw = std::mem::take(&mut again);
            for n in news.try_iter() {
                match n {
                    News::Apps(a) => menu.apps = a,
                    News::Icon(id, i) => drop(menu.icons.insert(id, i)),
                }
                redraw = true;
            }
            let mut close = false;
            if TOGGLE.swap(false, SeqCst) {
                if open.is_some() && seen.to > 0.0 {
                    close = true;
                } else {
                    let began = Instant::now();
                    let (x, y, w, h, k) = place();
                    before = GetForegroundWindow();
                    (menu.typed, menu.chosen, menu.scroll, menu.sure, menu.mouse) = (String::new(), 0, None, None, (-1.0, -1.0));
                    INPUT.take();
                    SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE)?;
                    let layer = Layer::new(paint::warm(&mut device)?, hwnd, (w as u32, h as u32), k)?;
                    layer.pose(1.0, 0.0, 0.0)?;
                    open = Some((layer, HashMap::new()));
                    seen = Spring { to: 1.0, ..Spring::new(0.0) };
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    if !SetForegroundWindow(hwnd).as_bool() {
                        tap::activate(hwnd);
                    }
                    log::debug!("start menu: there after {:?}", began.elapsed());
                    (last, redraw) = (Instant::now(), true);
                    if read.elapsed() > FRESH {
                        read = Instant::now();
                        let _ = ask.send(size(k));
                    }
                }
            }
            for i in INPUT.take() {
                if open.is_none() || seen.to == 0.0 {
                    break;
                }
                match menu.input(i) {
                    Act::Nothing => {}
                    Act::Redraw => redraw = true,
                    Act::Close => {
                        close = true;
                        // Back to where one was, unless another window was chosen.
                        if i != Input::Away && !before.is_invalid() {
                            let _ = SetForegroundWindow(before);
                        }
                    }
                    Act::Launch(what) => {
                        // While we are in front, so the new program may be too.
                        icons::launch(&what);
                        close = true;
                    }
                    Act::Power(p) => {
                        power(p);
                        close = true;
                    }
                    Act::Pin(id) => {
                        let mut all = pins();
                        match all.iter().position(|p| *p == id) {
                            Some(i) => drop(all.remove(i)),
                            None => all.push(id),
                        }
                        if let Some(c) = &mut *CONFIG.lock().unwrap() {
                            c.pins = all.clone();
                        }
                        cmd::send(Cmd::Change("start".into(), "pins".into(), all.into()));
                        redraw = true;
                    }
                }
            }
            if close {
                seen.to = 0.0;
            }
            let mut moving = false;
            if let Some((layer, brushes)) = &mut open {
                let now = Instant::now();
                let step = now.duration_since(last).as_secs_f32().min(0.05);
                last = now;
                seen.step(step);
                if let Some(s) = &mut menu.scroll
                    && !s.still()
                {
                    s.step(step);
                    (redraw, moving) = (true, true);
                }
                let k = layer.canvas.scale;
                let done = if redraw { menu.draw(layer, brushes) } else { Ok(()) }
                    .and_then(|()| layer.pose(1.0, (1.0 - seen.at) * 28.0 * k, seen.at));
                if let Err(e) = done {
                    // The graphics driver may be restarting.
                    log::warn!("start menu: {e:#}");
                    (seen, close) = (Spring::new(0.0), true);
                }
                moving |= !seen.still();
                if (seen.to == 0.0 && seen.at < 0.02) || (close && !moving) {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    seen = Spring::new(0.0);
                    open = None;
                    moving = false;
                }
            }
            if moving {
                let _ = DwmFlush();
            } else {
                MsgWaitForMultipleObjectsEx(Some(&[HANDLE(*WAKE as _)]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                last = Instant::now();
            }
            again |= false;
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || unsafe {
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let k = W / r.right.max(1) as f32;
        ((lp.0 & 0xffff) as i16 as f32 * k, (lp.0 >> 16 & 0xffff) as i16 as f32 * k)
    };
    let i = match msg {
        WM_CHAR => char::from_u32(wp.0 as u32).filter(|c| !c.is_control() || *c == '\u{8}').map(Input::Letter),
        WM_KEYDOWN => Some(Input::Key(wp.0 as u16)),
        WM_MOUSEMOVE => Some(point()).map(|(x, y)| Input::Move(x, y)),
        WM_LBUTTONUP => Some(point()).map(|(x, y)| Input::Click(x, y)),
        WM_RBUTTONUP => Some(point()).map(|(x, y)| Input::Right(x, y)),
        WM_MOUSEWHEEL => Some(Input::Wheel((wp.0 >> 16) as i16 as f32 / 120.0)),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => Some(Input::Away),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    if let Some(i) = i {
        INPUT.with_borrow_mut(|all| all.push(i));
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> Vec<App> {
        ["Counter-Strike 2", "Discord", "Notepad", "OBS Studio", "Steam", "Visual Studio Code"]
            .map(|n| (n.to_string(), format!("id {n}"))).to_vec()
    }

    #[test]
    fn finds_what_one_means() {
        let all = apps();
        let names = |typed: &str, pins: &[String]| find(&all, pins, typed).into_iter().map(|a| a.0.clone()).collect::<Vec<_>>();
        assert_eq!(names("st", &[])[..3], ["Steam", "Counter-Strike 2", "OBS Studio"]);
        assert_eq!(names("vsc", &[]), ["Visual Studio Code"]);
        assert_eq!(names("DISC ", &[]), ["Discord"]);
        assert_eq!(names("", &["id Steam".into(), "gone".into()])[..2], ["Steam", "Counter-Strike 2"]);
        assert_eq!(names("", &[]).len(), 6);
    }

    /// Saves how it looks into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_the_menu() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let layer = Layer::new(paint::device().unwrap(), hwnd, (W as u32 * 2, H as u32 * 2), 2.0).unwrap();
            let mut m = Menu { apps: icons::programs().unwrap().into_iter().take(40).collect(), chosen: 1, mouse: (-1.0, -1.0), ..Default::default() };
            let began = Instant::now();
            for (_, id) in m.apps.clone() {
                if let Ok(i) = icons::load(&id, 80) {
                    m.icons.insert(id, i);
                }
            }
            println!("{} icons in {:?}", m.icons.len(), began.elapsed());
            m.draw(&layer, &mut HashMap::new()).unwrap();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            layer.canvas.snapshot().unwrap().save(dir.join("start.png")).unwrap();
        }
    }

    #[test]
    fn shutting_down_takes_two_clicks() {
        let mut m = Menu { apps: apps(), ..Default::default() };
        let r = power_place(4);
        let (x, y) = (r.left + 5.0, r.top + 5.0);
        assert!(matches!(m.input(Input::Click(x, y)), Act::Redraw) && m.sure == Some(Power::Off));
        assert!(matches!(m.input(Input::Click(x, y)), Act::Power(Power::Off)));
        m.input(Input::Click(5.0, 5.0));
        assert!(m.sure.is_none());
    }

    #[test]
    fn keys_choose_and_start() {
        let mut m = Menu { apps: apps(), ..Default::default() };
        m.input(Input::Key(VK_RIGHT.0));
        assert!(matches!(m.input(Input::Key(VK_RETURN.0)), Act::Launch(id) if id == "id Discord"));
        "calc".chars().for_each(|c| drop(m.input(Input::Letter(c))));
        assert!(matches!(m.input(Input::Key(VK_RETURN.0)), Act::Launch(id) if id == "calc"));
        assert!(matches!(m.input(Input::Key(VK_ESCAPE.0)), Act::Redraw) && m.typed.is_empty());
        assert!(matches!(m.input(Input::Key(VK_ESCAPE.0)), Act::Close));
    }
}
