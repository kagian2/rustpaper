//! A panel one can type into: it takes the keyboard, and gives it back when it
//! closes. What is in it is a [`Page`]; only one is open at a time.

use std::{
    cell::RefCell,
    sync::{
        Mutex, Once,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::Common::D2D_RECT_F, Dwm::DwmFlush},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{
    clips, float,
    geom::Rect,
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform, start, tap,
    theme::{self, Skin},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum In {
    Letter(char),
    /// A key, and whether Ctrl and Shift are down.
    Key(VIRTUAL_KEY, bool, bool),
    Move(f32, f32),
    Down(f32, f32),
    Right(f32, f32),
    /// How far, and whether upwards is more than nothing.
    Wheel(f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    Nothing,
    Draw,
    Close,
}

pub trait Page: Send {
    fn size(&self) -> (f32, f32);
    fn input(&mut self, i: In) -> Turn;
    /// Called all the time: whether something came from elsewhere.
    fn tick(&mut self) -> Turn;
    fn draw(&mut self, c: &Canvas, skin: &Skin) -> Result<()>;
    /// Where it opens; None for the middle of the monitor with the mouse.
    fn place(&self) -> Option<Rect> {
        None
    }
}

static NEXT: Mutex<Option<Box<dyn Page>>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);

pub fn open(p: impl Page + 'static) {
    static START: Once = Once::new();
    *NEXT.lock().unwrap() = Some(Box::new(p));
    START.call_once(|| platform::keep("panel", run, || {}));
    wake();
}

/// Something came for the page that is open.
pub fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

thread_local! {
    static INPUT: RefCell<Vec<In>> = const { RefCell::new(Vec::new()) };
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp.0 & 0xffff) as i16 as f32, (lp.0 >> 16 & 0xffff) as i16 as f32);
    let held = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let what = match msg {
        WM_CHAR => match char::from_u32(wp.0 as u32) {
            Some(c) if !c.is_control() => In::Letter(c),
            _ => return LRESULT(0),
        },
        WM_KEYDOWN => In::Key(VIRTUAL_KEY(wp.0 as u16), held(VK_CONTROL), held(VK_SHIFT)),
        WM_MOUSEMOVE => In::Move(x, y),
        WM_LBUTTONDOWN => In::Down(x, y),
        WM_RBUTTONUP => In::Right(x, y),
        WM_MOUSEWHEEL => In::Wheel((wp.0 >> 16) as i16 as f32 / 120.0),
        WM_DPICHANGED => return LRESULT(0),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    INPUT.with_borrow_mut(|i| i.push(what));
    LRESULT(0)
}

fn window() -> Result<HWND> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperPanel");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() });
        Ok(CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP, class, w!("RustPaper panel"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?)
    }
}

fn inputs() -> Vec<In> {
    unsafe {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    INPUT.take()
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = window()?;
    loop {
        inputs();
        let Some(p) = NEXT.lock().unwrap().take() else {
            platform::rest(u32::MAX);
            continue;
        };
        let before = platform::front();
        let done = session(hwnd, p);
        // Whoever had the keyboard gets it back, unless somebody else took it.
        if platform::front() == hwnd {
            tap::activate(before);
        }
        float::show(hwnd, false);
        done?;
    }
}

fn session(hwnd: HWND, mut p: Box<dyn Page>) -> Result<()> {
    let (w, h) = p.size();
    let (m, k) = match p.place() {
        Some(r) => (r, float::monitor(((r.l + r.r) / 2, (r.t + r.b) / 2)).1),
        None => platform::cursor().map_or_else(float::main_monitor, float::monitor),
    };
    let (pw, ph) = ((w * k).ceil() as i32, (h * k).ceil() as i32);
    // A little above the middle, where one looks first.
    let (x, y) = ((m.l + m.r - pw) / 2, m.t + ((m.h() - ph).max(0) as f32 * 0.38) as i32);
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, pw, ph, SWP_NOACTIVATE)? };
    let mut layer = Layer::new(paint::device()?, hwnd, (pw as u32, ph as u32), k)?;
    let mut size = (w, h);
    let draw = |p: &mut Box<dyn Page>, c: &Canvas, (w, h): (f32, f32)| {
        let skin = theme::skin(start::SHEET);
        c.frame(|| {
            let all = rect(0.0, 0.0, w, h);
            c.pill(all, 14.0, faded(skin.base, skin.pill(0.97)))?;
            c.outline(all, 14.0, 1.0, skin.mark(0.1))?;
            p.draw(c, &skin)
        })
    };
    p.tick();
    draw(&mut p, &layer.canvas, size)?;
    layer.pose(0.97, 0.0, 0.0)?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    tap::activate(hwnd);
    let mut seen = Spring { to: 1.0, ..Spring::new(0.0) };
    let (mut last, began) = (Instant::now(), Instant::now());
    loop {
        let mut turn = Turn::Nothing;
        for i in inputs() {
            let s = |v: f32| v / k;
            let i = match i {
                In::Move(x, y) => In::Move(s(x), s(y)),
                In::Down(x, y) => In::Down(s(x), s(y)),
                In::Right(x, y) => In::Right(s(x), s(y)),
                i => i,
            };
            if seen.to == 0.0 {
                continue;
            }
            let t = if i == In::Key(VK_ESCAPE, false, false) { Turn::Close } else { p.input(i) };
            if t == Turn::Close || turn == Turn::Nothing {
                turn = t;
            }
        }
        if seen.to > 0.0 && turn != Turn::Close {
            let t = p.tick();
            if t != Turn::Nothing {
                turn = t;
            }
        }
        let other = began.elapsed() > Duration::from_millis(400) && platform::front() != hwnd;
        if turn == Turn::Close || other || crate::ui::away() || NEXT.lock().unwrap().is_some() {
            seen.to = 0.0;
        }
        if turn == Turn::Draw {
            if p.size() != size {
                size = p.size();
                let tall = (size.1 * k).ceil() as i32;
                unsafe { SetWindowPos(hwnd, None, 0, 0, pw, tall, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER)? };
                layer.resize((pw as u32, tall as u32))?;
            }
            draw(&mut p, &layer.canvas, size)?;
        }
        if seen.to == 0.0 && seen.at < 0.05 {
            return Ok(());
        }
        let t = Instant::now();
        let took = t.duration_since(std::mem::replace(&mut last, t)).as_secs_f32().min(0.03);
        if seen.still() {
            platform::rest(if began.elapsed() < Duration::from_millis(500) { 50 } else { 500 });
            last = Instant::now();
        } else {
            seen.step(if seen.to == 0.0 { took * 1.6 } else { took });
            layer.pose(0.97 + 0.03 * seen.at, 0.0, seen.at * 1.5)?;
            let _ = unsafe { DwmFlush() };
        }
    }
}

/// One line that is typed.
#[derive(Debug, Clone, Default)]
pub struct Field {
    pub text: String,
    /// Between letters, counted in letters; the two ends of what is chosen.
    at: usize,
    from: usize,
}

impl Field {
    pub fn new(text: &str) -> Self {
        let n = text.chars().count();
        Self { text: text.into(), at: n, from: 0 }
    }

    fn byte(&self, n: usize) -> usize {
        self.text.char_indices().nth(n).map_or(self.text.len(), |c| c.0)
    }

    fn put(&mut self, new: &str) {
        let (a, b) = (self.at.min(self.from), self.at.max(self.from));
        let (x, y) = (self.byte(a), self.byte(b));
        self.text.replace_range(x..y, new);
        self.at = a + new.chars().count();
        self.from = self.at;
    }

    fn word(&self, back: bool) -> usize {
        let all: Vec<char> = self.text.chars().collect();
        let mut i = self.at;
        if back {
            while i > 0 && !all[i - 1].is_alphanumeric() {
                i -= 1;
            }
            while i > 0 && all[i - 1].is_alphanumeric() {
                i -= 1;
            }
        } else {
            while i < all.len() && all[i].is_alphanumeric() {
                i += 1;
            }
            while i < all.len() && !all[i].is_alphanumeric() {
                i += 1;
            }
        }
        i
    }

    /// Whether it was meant for this, and whether the text is another now.
    pub fn input(&mut self, i: In) -> Option<bool> {
        let n = self.text.chars().count();
        let old = self.text.clone();
        let go = |s: &mut Self, to: usize, shift: bool| {
            s.at = to.min(n);
            if !shift {
                s.from = s.at;
            }
        };
        match i {
            In::Letter(c) => self.put(c.encode_utf8(&mut [0; 4])),
            In::Key(VK_LEFT, ctrl, shift) => {
                let to = if ctrl { self.word(true) } else if self.at != self.from && !shift { self.at.min(self.from) } else { self.at.saturating_sub(1) };
                go(self, to, shift);
            }
            In::Key(VK_RIGHT, ctrl, shift) => {
                let to = if ctrl { self.word(false) } else if self.at != self.from && !shift { self.at.max(self.from) } else { self.at + 1 };
                go(self, to, shift);
            }
            In::Key(VK_HOME, _, shift) => go(self, 0, shift),
            In::Key(VK_END, _, shift) => go(self, n, shift),
            In::Key(k @ (VK_BACK | VK_DELETE), ctrl, _) => {
                if self.at == self.from {
                    self.from = match (k, ctrl) {
                        (VK_BACK, true) => self.word(true),
                        (VK_BACK, _) => self.at.saturating_sub(1),
                        (_, true) => self.word(false),
                        _ => (self.at + 1).min(n),
                    };
                }
                self.put("");
            }
            In::Key(VK_A, true, _) => (self.from, self.at) = (0, n),
            In::Key(k @ (VK_C | VK_X), true, _) => {
                let (a, b) = (self.byte(self.at.min(self.from)), self.byte(self.at.max(self.from)));
                if a < b {
                    clips::put_text(&self.text[a..b]);
                    if k == VK_X {
                        self.put("");
                    }
                }
            }
            In::Key(VK_V, true, _) => {
                let t = clips::text_now().unwrap_or_default();
                self.put(t.lines().next().unwrap_or_default().trim_matches(char::is_control));
            }
            _ => return None,
        }
        Some(self.text != old)
    }

    pub fn draw(&self, c: &Canvas, skin: &Skin, r: D2D_RECT_F, size: f32, hint: &str, mine: bool) -> Result<()> {
        let wide = r.right - r.left;
        let width = |n: usize| if n == 0 { Ok(0.0) } else { c.line_width(&format!("{}\u{200B}", &self.text[..self.byte(n)]), size, 400) };
        let caret = width(self.at)?;
        // What is typed stays in sight.
        let push = (caret - wide + 4.0).max(0.0);
        c.within(r, || {
            if self.text.is_empty() {
                c.line(hint, size, 400, Align::Left, r, skin.ink(0.45))?;
            }
            let (h, middle) = (size * 1.5, (r.top + r.bottom) / 2.0);
            if self.at != self.from && mine {
                let (a, b) = (width(self.at.min(self.from))?, width(self.at.max(self.from))?);
                c.pill(rect(r.left + a - push, middle - h / 2.0, b - a, h), 3.0, faded(skin.accent, 0.35))?;
            }
            c.line(&self.text, size, 400, Align::Left, rect(r.left - push, r.top, 4000.0, r.bottom - r.top), skin.ink(1.0))?;
            if mine {
                c.pill(rect(r.left + caret - push, middle - h / 2.0, 1.5, h), 0.0, skin.accent)?;
            }
            Ok(())
        })
    }
}

/// A list that is longer than its window.
#[derive(Debug, Clone, Copy, Default)]
pub struct Roll {
    pub chosen: usize,
    pub first: usize,
    /// Where the mouse was; it only chooses when it moves.
    mouse: (f32, f32),
}

impl Roll {
    pub fn input(&mut self, i: In, count: usize, rows: usize, at: impl Fn(f32, f32) -> Option<usize>) -> Option<Turn> {
        let most = count.saturating_sub(1);
        match i {
            In::Key(VK_DOWN, ..) => self.chosen = (self.chosen + 1).min(most),
            In::Key(VK_UP, ..) => self.chosen = self.chosen.saturating_sub(1),
            In::Key(VK_NEXT, ..) => self.chosen = (self.chosen + rows).min(most),
            In::Key(VK_PRIOR, ..) => self.chosen = self.chosen.saturating_sub(rows),
            In::Wheel(n) => {
                self.first = (self.first as f32 - n * 3.0).clamp(0.0, count.saturating_sub(rows) as f32) as usize;
                self.chosen = self.chosen.clamp(self.first, (self.first + rows).max(1) - 1).min(most);
                return Some(Turn::Draw);
            }
            In::Move(x, y) => {
                let old = (std::mem::replace(&mut self.mouse, (x, y)), self.chosen);
                if let Some(n) = at(x, y).map(|n| n + self.first).filter(|n| *n < count)
                    && old.0 != (0.0, 0.0)
                    && old.0 != (x, y)
                {
                    self.chosen = n;
                }
                return Some(if self.chosen != old.1 { Turn::Draw } else { Turn::Nothing });
            }
            _ => return None,
        }
        self.first = self.first.clamp((self.chosen + 1).saturating_sub(rows), self.chosen);
        Some(Turn::Draw)
    }
}

/// Draw a page into a picture, to look at it.
#[cfg(test)]
pub fn shot(p: &mut dyn Page, name: &str) {
    let (w, h) = p.size();
    let c = Canvas::bare(paint::device().unwrap(), (w as u32, h as u32), 1.0).unwrap();
    let skin = theme::skin(start::SHEET);
    let px = c
        .render((w as u32, h as u32), || {
            c.pill(rect(0.0, 0.0, w, h), 14.0, skin.base)?;
            p.draw(&c, &skin)
        })
        .unwrap();
    px.save(format!("{}/{name}.png", std::env::var("RP_SHOTS").unwrap())).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(f: &mut Field, k: VIRTUAL_KEY, ctrl: bool, shift: bool) -> Option<bool> {
        f.input(In::Key(k, ctrl, shift))
    }

    #[test]
    fn a_line_is_typed_and_changed() {
        let mut f = Field::default();
        "my wörld map".chars().for_each(|c| _ = f.input(In::Letter(c)));
        key(&mut f, VK_LEFT, true, false);
        key(&mut f, VK_LEFT, true, true);
        assert_eq!(f.input(In::Letter('X')), Some(true));
        assert_eq!(f.text, "my Xmap");
        key(&mut f, VK_HOME, false, false);
        assert_eq!(key(&mut f, VK_BACK, false, false), Some(false));
        key(&mut f, VK_DELETE, true, false);
        assert_eq!(f.text, "Xmap");
        key(&mut f, VK_A, true, false);
        f.input(In::Letter('é'));
        assert_eq!(key(&mut f, VK_RETURN, false, false), None);
        assert_eq!(f.text, "é");
        // What is there at first is chosen, so typing replaces it.
        let mut f = Field::new("old name");
        f.input(In::Letter('n'));
        assert_eq!(f.text, "n");
    }

    #[test]
    fn a_list_follows_what_is_chosen() {
        let mut r = Roll::default();
        for _ in 0..12 {
            r.input(In::Key(VK_DOWN, false, false), 30, 10, |_, _| None);
        }
        assert_eq!((r.chosen, r.first), (12, 3));
        r.input(In::Wheel(1.0), 30, 10, |_, _| None);
        assert_eq!((r.chosen, r.first), (9, 0));
        // A mouse that lies there does not choose.
        r.input(In::Move(5.0, 5.0), 30, 10, |_, _| Some(2));
        assert_eq!(r.chosen, 9);
        r.input(In::Move(5.0, 6.0), 30, 10, |_, _| Some(2));
        assert_eq!(r.chosen, 2);
    }
}
