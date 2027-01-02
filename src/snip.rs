//! Screenshots: drag an area or click a window, then draw on it, copy its
//! text or pin it above everything. Takes the place of Windows' Snipping Tool.
//!
//! The screen is copied once when it opens, and that picture is what one
//! chooses from, so nothing moves meanwhile. Nothing leaves this PC: reading
//! the text is done by Windows itself.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D11::ID3D11Device,
            Dwm::*,
            Gdi::*,
        },
        System::{Com::*, LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime, Threading::GetCurrentThreadId},
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};
use windows_core::{BOOL, PCWSTR, w};
use windows_numerics::Matrix3x2;

use crate::{
    clips, config,
    float::{self, Touch},
    geom::Rect,
    icons,
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform, start, tap,
    theme::{self, Skin},
    toast,
};

type P = (f32, f32);

static ON: AtomicBool = AtomicBool::new(false);
static QUICK: AtomicBool = AtomicBool::new(true);
static SAVE: AtomicBool = AtomicBool::new(true);
static ASKED: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// Counts the small pictures in the corner: a new one sends the last away.
/// Asked for a color, not for a picture.
static COLOR: AtomicBool = AtomicBool::new(false);
static CORNER: AtomicU32 = AtomicU32::new(0);
/// One to draw on, from the corner.
static AGAIN: Mutex<Option<(Arc<Shot>, Rect)>> = Mutex::new(None);

pub fn configure(c: &config::Snip) {
    ON.store(c.on, SeqCst);
    QUICK.store(c.quick, SeqCst);
    SAVE.store(c.save, SeqCst);
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

/// It covers the screen now.
pub fn busy() -> bool {
    BUSY.load(SeqCst)
}

/// Choose something to copy, or leave if that is already open.
pub fn open() {
    ASKED.store(true, SeqCst);
    // The menu of the window in use would open for Alt alone.
    tap::nothing();
    begin();
}

/// Only the color under the mouse, with a click.
pub fn pick_color() {
    COLOR.store(true, SeqCst);
    open();
}

fn begin() {
    static START: Once = Once::new();
    START.call_once(|| platform::keep("screenshots", run, || BUSY.store(false, SeqCst)));
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// All screens at one moment.
struct Shot {
    /// BGRA, from the top.
    px: Vec<u8>,
    at: Rect,
    /// The front one first, in pixels of the picture.
    windows: Vec<Rect>,
    monitors: Vec<Rect>,
}

impl Shot {
    fn take() -> Result<Self> {
        let monitors: Vec<Rect> = platform::monitors().into_iter().map(|m| m.rect).collect();
        let at = monitors.iter().copied().reduce(Rect::union).context("no screen")?;
        let near = |r: Rect| Rect::new(r.l - at.l, r.t - at.t, r.r - at.l, r.b - at.t);
        let windows = windows().into_iter().filter_map(|r| r.intersect(at)).map(near).collect();
        Ok(Self { px: copy(at)?, at, windows, monitors: monitors.into_iter().map(near).collect() })
    }

    fn all(&self) -> Rect {
        Rect::new(0, 0, self.at.w(), self.at.h())
    }

    fn pixel(&self, x: i32, y: i32) -> [u8; 3] {
        let (x, y) = (x.clamp(0, self.at.w() - 1), y.clamp(0, self.at.h() - 1));
        let i = ((y * self.at.w() + x) * 4) as usize;
        [self.px[i + 2], self.px[i + 1], self.px[i]]
    }

    fn cut(&self, r: Rect) -> RgbaImage {
        let wide = self.at.w() as usize * 4;
        let mut out = Vec::with_capacity((r.w() * r.h() * 4) as usize);
        for y in r.t..r.b {
            let from = y as usize * wide + r.l as usize * 4;
            for p in self.px[from..from + r.w() as usize * 4].chunks_exact(4) {
                out.extend_from_slice(&[p[2], p[1], p[0], 255]);
            }
        }
        RgbaImage::from_raw(r.w() as u32, r.h() as u32, out).unwrap_or_default()
    }

    /// The window at a point, or else the whole monitor.
    fn under(&self, (x, y): P) -> Rect {
        let p = Rect::new(x as i32, y as i32, x as i32 + 1, y as i32 + 1);
        self.windows.iter().chain(&self.monitors).find(|r| r.contains(p)).copied().unwrap_or(self.all())
    }

    fn monitor(&self, (x, y): P) -> Rect {
        let p = Rect::new(x as i32, y as i32, x as i32 + 1, y as i32 + 1);
        self.monitors.iter().find(|r| r.contains(p)).copied().unwrap_or(self.all())
    }

    /// Pixels in a unit of 1/96 inch there.
    fn scale(&self, p: P) -> f32 {
        float::monitor((p.0 as i32 + self.at.l, p.1 as i32 + self.at.t)).1
    }
}

/// What is on the screen there, as BGRA from the top.
pub fn copy(at: Rect) -> Result<Vec<u8>> {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: at.w(),
                biHeight: -at.h(),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let made = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let done = made.map_err(anyhow::Error::from).and_then(|b| {
            let old = SelectObject(dc, b.into());
            let done = BitBlt(dc, 0, 0, at.w(), at.h(), Some(screen), at.l, at.t, SRCCOPY);
            let _ = GdiFlush();
            let mut px = std::slice::from_raw_parts(bits as *const u8, (at.w() * at.h() * 4) as usize).to_vec();
            px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            SelectObject(dc, old);
            let _ = DeleteObject(b.into());
            done?;
            Ok(px)
        });
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        done
    }
}

/// Where windows are on the screen, without the shadow, the front one first.
fn windows() -> Vec<Rect> {
    unsafe extern "system" fn each(h: HWND, all: LPARAM) -> BOOL {
        unsafe {
            let all = &mut *(all.0 as *mut Vec<Rect>);
            let style = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
            let mut id = 0;
            GetWindowThreadProcessId(h, Some(&mut id));
            let (mut hidden, mut r) = (0u32, RECT::default());
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut hidden as *mut _ as _, 4);
            // Ours above the desktop are often larger than what one sees.
            let ours = id == std::process::id() && style.contains(WS_EX_TOOLWINDOW);
            if IsWindowVisible(h).as_bool()
                && !IsIconic(h).as_bool()
                && hidden == 0
                && !ours
                && !style.contains(WS_EX_TRANSPARENT)
                && !matches!(platform::class_name(h).as_str(), "Progman" | "WorkerW")
                && DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32).is_ok()
                && r.right - r.left > 40
                && r.bottom - r.top > 24
            {
                all.push(Rect::new(r.left, r.top, r.right, r.bottom));
            }
        }
        true.into()
    }
    let mut all: Vec<Rect> = Vec::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)) };
    all
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tool {
    Pen,
    Arrow,
    Box,
    Marker,
    Text,
    Hide,
}

const TOOLS: [(Tool, char, &str); 6] = [
    (Tool::Pen, '\u{E76D}', "Draw"),
    (Tool::Arrow, '\u{E72A}', "Arrow"),
    (Tool::Box, '\u{E739}', "Box"),
    (Tool::Marker, '\u{E7E6}', "Highlight"),
    (Tool::Text, '\u{E8D2}', "Write"),
    (Tool::Hide, '\u{ED1A}', "Hide something"),
];
const COLORS: [D2D1_COLOR_F; 5] = [
    D2D1_COLOR_F { r: 1.0, g: 0.27, b: 0.23, a: 1.0 },
    D2D1_COLOR_F { r: 1.0, g: 0.8, b: 0.0, a: 1.0 },
    D2D1_COLOR_F { r: 0.19, g: 0.82, b: 0.35, a: 1.0 },
    D2D1_COLOR_F { r: 0.04, g: 0.52, b: 1.0, a: 1.0 },
    D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
];

/// Something drawn, in pixels of the shot. `k` pixels are a unit.
#[derive(Clone, Debug, PartialEq)]
struct Mark {
    tool: Tool,
    line: Vec<P>,
    text: String,
    color: usize,
    k: f32,
}

impl Mark {
    fn ends(&self) -> (P, P) {
        let first = self.line.first().copied().unwrap_or_default();
        (first, self.line.last().copied().unwrap_or(first))
    }

    /// Whether there is anything to see of it.
    fn real(&self) -> bool {
        let ((ax, ay), (bx, by)) = self.ends();
        match self.tool {
            Tool::Text => !self.text.trim().is_empty(),
            Tool::Pen => !self.line.is_empty(),
            Tool::Marker => self.line.len() > 1,
            _ => (ax - bx).abs().max((ay - by).abs()) > 3.0 * self.k,
        }
    }
}

fn between((ax, ay): P, (bx, by): P) -> D2D_RECT_F {
    D2D_RECT_F { left: ax.min(bx), top: ay.min(by), right: ax.max(bx), bottom: ay.max(by) }
}

/// Large squares of one color each, which nobody can read any more.
fn squares(shot: &Shot, r: Rect, side: i32) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((r.w() + side - 1) / side, (r.h() + side - 1) / side);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (mut sum, mut n) = ([0u32; 3], 0);
            for v in (r.t + y * side..(r.t + (y + 1) * side).min(r.b)).step_by(2) {
                for u in (r.l + x * side..(r.l + (x + 1) * side).min(r.r)).step_by(2) {
                    let p = shot.pixel(u, v);
                    (0..3).for_each(|i| sum[i] += p[i] as u32);
                    n += 1;
                }
            }
            // Fewer shades than there were: the exact mix would tell too much.
            let c = sum.map(|s| ((s / n.max(1)) / 24 * 24 + 8).min(255) as u8);
            out.extend_from_slice(&[c[2], c[1], c[0], 255]);
        }
    }
    (out, w as u32, h as u32)
}

fn draw_mark(c: &Canvas, m: &Mark, shot: &Shot) -> Result<()> {
    let (color, k) = (COLORS[m.color], m.k);
    let (from, to) = m.ends();
    match m.tool {
        Tool::Pen => c.stroke(&m.line, 4.0 * k, color)?,
        Tool::Marker => c.stroke(&m.line, 18.0 * k, faded(color, 0.38))?,
        Tool::Box => c.outline(between(from, to), 5.0 * k, 3.5 * k, color)?,
        Tool::Arrow => {
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let long = dx.hypot(dy).max(0.01);
            let (ux, uy) = (dx / long, dy / long);
            let head = (long * 0.4).min(18.0 * k);
            let side = |s: f32| (to.0 - ux * head - uy * head * 0.7 * s, to.1 - uy * head + ux * head * 0.7 * s);
            c.stroke(&[from, to], 4.0 * k, color)?;
            c.stroke(&[side(1.0), to], 4.0 * k, color)?;
            c.stroke(&[to, side(-1.0)], 4.0 * k, color)?;
        }
        Tool::Hide => {
            let b = between(from, to);
            let Some(r) = Rect::new(b.left as i32, b.top as i32, b.right as i32, b.bottom as i32).intersect(shot.all()) else { return Ok(()) };
            let side = ((16.0 * k) as i32).max(8);
            let (px, w, h) = squares(shot, r, side);
            let to = D2D_RECT_F { left: r.l as f32, top: r.t as f32, right: (r.l + w as i32 * side) as f32, bottom: (r.t + h as i32 * side) as f32 };
            unsafe {
                c.dc.PushAxisAlignedClip(&frame(r), D2D1_ANTIALIAS_MODE_ALIASED);
                c.dc.DrawBitmap(&c.bitmap(&px, w, h)?, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
                c.dc.PopAxisAlignedClip();
            }
        }
        Tool::Text => {
            let size = 22.0 * k;
            c.line(&m.text, size, 600, Align::Left, rect(from.0, from.1 - size * 0.7, 6000.0, size * 1.4), color)?;
        }
    }
    Ok(())
}

fn frame(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.l as f32, top: r.t as f32, right: r.r as f32, bottom: r.b as f32 }
}

/// The chosen part with everything that was drawn on it.
fn finished(shot: &Shot, area: Rect, marks: &[Mark]) -> Result<RgbaImage> {
    if marks.is_empty() {
        return Ok(shot.cut(area));
    }
    let c = Canvas::bare(paint::device()?, (8, 8), 1.0)?;
    c.render((area.w() as u32, area.h() as u32), || {
        unsafe { c.dc.SetTransform(&Matrix3x2::translation(-area.l as f32, -area.t as f32)) };
        c.show(&c.bitmap(&shot.px, shot.at.w() as u32, shot.at.h() as u32)?, frame(shot.all()), 1.0);
        marks.iter().try_for_each(|m| draw_mark(&c, m, shot))
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Tool(Tool),
    Color(usize),
    Undo,
    Text,
    Pin,
    Save,
    Close,
    Copy,
}

const TALL: f32 = 48.0;

/// The buttons under the chosen part, and how wide they are together.
fn buttons() -> (Vec<(Act, D2D_RECT_F)>, f32) {
    let (mut all, mut x) = (Vec::new(), 6.0);
    let mut add = |a: Act, w: f32| {
        all.push((a, rect(x, 6.0, w, 36.0)));
        x += w + if matches!(a, Act::Color(_)) { 0.0 } else { 2.0 };
        if matches!(a, Act::Tool(Tool::Hide) | Act::Color(4) | Act::Undo) {
            x += 10.0;
        }
    };
    TOOLS.iter().for_each(|t| add(Act::Tool(t.0), 36.0));
    (0..COLORS.len()).for_each(|i| add(Act::Color(i), 26.0));
    [(Act::Undo, 36.0), (Act::Text, 36.0), (Act::Pin, 36.0), (Act::Save, 36.0), (Act::Close, 36.0), (Act::Copy, 72.0)].into_iter().for_each(|(a, w)| add(a, w));
    (all, x + 4.0)
}

/// Words for a button, and its keys.
fn words(a: Act) -> (&'static str, &'static str) {
    match a {
        Act::Tool(t) => {
            let i = TOOLS.iter().position(|o| o.0 == t).unwrap_or(0);
            (TOOLS[i].2, ["1", "2", "3", "4", "5", "6"][i])
        }
        Act::Color(_) => ("Color", ""),
        Act::Undo => ("Undo", "Ctrl Z"),
        Act::Text => ("Copy the text in it", "Ctrl T"),
        Act::Pin => ("Pin above everything", "Ctrl P"),
        Act::Save => ("Save", "Ctrl S"),
        Act::Close => ("Close", "Esc"),
        Act::Copy => ("Copy", "Enter"),
    }
}

/// What came of it.
enum End {
    Nothing,
    /// Copied already; show it in the corner.
    Taken(Rect),
    Do(Act, Rect),
}

struct Session {
    /// Only a color is wanted.
    dropper: bool,
    shot: Arc<Shot>,
    mouse: P,
    /// Where the button went down, and what was chosen then.
    from: Option<(P, Rect, (i32, i32))>,
    area: Option<Rect>,
    /// The buttons are there.
    edit: bool,
    tool: Option<Tool>,
    color: usize,
    marks: Vec<Mark>,
    draft: Option<Mark>,
    over: Option<Act>,
    k: f32,
}

/// The sides one pulls at: -1 left or top, 1 right or bottom, both 0 moves it.
fn grip(a: Rect, (x, y): P, near: f32) -> Option<(i32, i32)> {
    let a = frame(a);
    if x < a.left - near || x > a.right + near || y < a.top - near || y > a.bottom + near {
        return None;
    }
    let side = |v: f32, low: f32, high: f32| if (v - high).abs() <= near { 1 } else if (v - low).abs() <= near { -1 } else { 0 };
    Some((side(x, a.left, a.right), side(y, a.top, a.bottom)))
}

fn pulled(was: Rect, (sx, sy): (i32, i32), (dx, dy): (i32, i32), all: Rect) -> Rect {
    if (sx, sy) == (0, 0) {
        let (dx, dy) = (dx.clamp(all.l - was.l, all.r - was.r), dy.clamp(all.t - was.t, all.b - was.b));
        return Rect::new(was.l + dx, was.t + dy, was.r + dx, was.b + dy);
    }
    let one = |low: i32, high: i32, s: i32, d: i32, (least, most): (i32, i32)| {
        let (a, b) = (low + if s < 0 { d } else { 0 }, high + if s > 0 { d } else { 0 });
        let (a, b) = (a.min(b).clamp(least, most - 1), a.max(b).clamp(least + 1, most));
        (a, b.max(a + 1))
    };
    let ((l, r), (t, b)) = (one(was.l, was.r, sx, dx, (all.l, all.r)), one(was.t, was.b, sy, dy, (all.t, all.b)));
    Rect::new(l, t, r, b)
}

/// What the keyboard and mouse did to the window over the screens.
#[derive(Clone, Copy, PartialEq, Debug)]
enum In {
    Move(P),
    Down(P),
    Up(P),
    Right,
    Twice(P),
    Key(u16),
    Char(char),
    /// Another window is in use now.
    Gone,
}

impl Session {
    fn new(shot: Arc<Shot>, mouse: P) -> Self {
        let k = shot.scale(mouse);
        Self { shot, mouse, from: None, area: None, edit: false, tool: None, dropper: false, color: 0, marks: Vec::new(), draft: None, over: None, k }
    }

    /// What would be taken now.
    fn target(&self) -> Rect {
        self.area.unwrap_or_else(|| self.shot.under(self.mouse))
    }

    /// The upper left corner of the buttons, on the monitor of the choice.
    fn bar(&self, a: Rect) -> P {
        let (_, wide) = buttons();
        let (w, h) = (wide * self.k, TALL * self.k);
        let gap = 12.0 * self.k;
        let m = frame(self.shot.monitor(((a.l + a.r) as f32 / 2.0, (a.t + a.b) as f32 / 2.0)));
        let a = frame(a);
        let y = if a.bottom + gap + h < m.bottom {
            a.bottom + gap
        } else if a.top - gap - h > m.top {
            a.top - gap - h
        } else {
            a.bottom.min(m.bottom) - gap - h
        };
        (((a.left + a.right - w) / 2.0).clamp(m.left + gap, (m.right - w - gap).max(m.left + gap)).round(), y.round())
    }

    fn button(&self, p: P) -> Option<Act> {
        let (x, y) = self.bar(self.area?);
        let p = ((p.0 - x) / self.k, (p.1 - y) / self.k);
        buttons().0.into_iter().find(|(_, r)| p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom).map(|b| b.0)
    }

    /// On the bar, but maybe between two of its buttons.
    fn on_bar(&self, p: P) -> bool {
        self.edit && self.area.is_some_and(|a| {
            let (x, y) = self.bar(a);
            p.0 >= x && p.1 >= y && p.0 < x + buttons().1 * self.k && p.1 < y + TALL * self.k
        })
    }

    fn keep_draft(&mut self) {
        if let Some(m) = self.draft.take().filter(Mark::real) {
            self.marks.push(m);
        }
    }

    fn act(&mut self, a: Act) -> Option<End> {
        self.keep_draft();
        match a {
            Act::Tool(t) => self.tool = (self.tool != Some(t)).then_some(t),
            Act::Color(i) => self.color = i,
            Act::Undo => drop(self.marks.pop()),
            Act::Close => return Some(End::Nothing),
            _ => return self.area.map(|r| End::Do(a, r)),
        }
        None
    }

    fn feed(&mut self, what: In, ctrl: bool) -> Option<End> {
        if self.dropper && matches!(what, In::Down(_)) {
            return self.key(VK_C, false);
        }
        match what {
            In::Gone => return Some(End::Nothing),
            In::Move(p) => {
                self.mouse = p;
                let all = self.shot.all();
                match self.from {
                    Some((a, was, sides)) if self.edit && self.draft.is_none() => {
                        self.area = Some(pulled(was, sides, ((p.0 - a.0) as i32, (p.1 - a.1) as i32), all));
                    }
                    Some((a, ..)) if !self.edit => {
                        let b = between(a, p);
                        let far = (a.0 - p.0).abs().max((a.1 - p.1).abs()) >= 5.0;
                        self.area = Rect::new(b.left as i32, b.top as i32, b.right as i32 + 1, b.bottom as i32 + 1).intersect(all).filter(|_| far);
                    }
                    Some(_) => {
                        if let Some(m) = self.draft.as_mut().filter(|m| m.tool != Tool::Text) {
                            match m.tool {
                                Tool::Pen | Tool::Marker => m.line.push(p),
                                _ => m.line = vec![m.line[0], p],
                            }
                        }
                    }
                    None => {
                        if !self.edit {
                            self.k = self.shot.scale(p);
                        }
                        self.over = if self.edit { self.button(p) } else { None };
                    }
                }
            }
            In::Down(p) if self.edit => {
                self.mouse = p;
                if let Some(a) = self.button(p) {
                    return self.act(a);
                }
                if self.on_bar(p) {
                    return None;
                }
                self.keep_draft();
                let area = self.area?;
                match self.tool {
                    Some(tool) => {
                        self.draft = Some(Mark { tool, line: vec![p], text: String::new(), color: self.color, k: self.k });
                        self.from = Some((p, area, (0, 0)));
                    }
                    None => self.from = grip(area, p, 9.0 * self.k).map(|g| (p, area, g)),
                }
            }
            In::Down(p) => {
                self.mouse = p;
                self.from = Some((p, self.shot.all(), (0, 0)));
            }
            In::Up(p) => {
                self.mouse = p;
                self.from.take()?;
                if self.edit {
                    if self.draft.as_ref().is_some_and(|m| m.tool != Tool::Text) {
                        self.keep_draft();
                    }
                    return None;
                }
                return self.choose(self.target(), ctrl);
            }
            In::Twice(_) if self.edit && self.tool.is_none() && !self.on_bar(self.mouse) => return self.act(Act::Copy),
            // The second click of two quick ones on a button.
            In::Twice(p) => return self.feed(In::Down(p), ctrl),
            In::Right if self.edit && self.tool.is_some() => {
                self.draft = None;
                self.tool = None;
            }
            In::Right => return Some(End::Nothing),
            In::Char(c) => {
                if let Some(m) = self.draft.as_mut().filter(|m| m.tool == Tool::Text) {
                    match c {
                        '\u{8}' => drop(m.text.pop()),
                        c if !c.is_control() && m.text.len() < 300 => m.text.push(c),
                        _ => {}
                    }
                }
            }
            In::Key(k) => return self.key(VIRTUAL_KEY(k), ctrl),
        }
        None
    }

    fn choose(&mut self, r: Rect, ctrl: bool) -> Option<End> {
        if QUICK.load(SeqCst) != ctrl {
            return Some(End::Taken(r));
        }
        (self.area, self.edit, self.over) = (Some(r), true, None);
        self.k = self.shot.scale(((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0));
        None
    }

    fn key(&mut self, k: VIRTUAL_KEY, ctrl: bool) -> Option<End> {
        let writes = self.draft.as_ref().is_some_and(|m| m.tool == Tool::Text);
        match k {
            VK_ESCAPE if writes => self.draft = None,
            VK_RETURN | VK_SPACE if self.dropper => return self.key(VK_C, false),
            VK_RETURN if writes => self.keep_draft(),
            _ if writes && !ctrl => {}
            VK_ESCAPE if self.edit && self.tool.is_some() => self.tool = None,
            VK_ESCAPE => return Some(End::Nothing),
            VK_RETURN if self.edit => return self.act(Act::Copy),
            VK_RETURN => return self.choose(self.shot.monitor(self.mouse), ctrl),
            VK_C if self.edit && ctrl => return self.act(Act::Copy),
            VK_C => {
                let [r, g, b] = self.shot.pixel(self.mouse.0 as i32, self.mouse.1 as i32);
                let name = format!("#{r:02X}{g:02X}{b:02X}");
                clips::put_text(&name);
                toast::say(format!("{name} copied"));
                return Some(End::Nothing);
            }
            VK_Z if self.edit && ctrl => return self.act(Act::Undo),
            VK_T if self.edit && ctrl => return self.act(Act::Text),
            VK_P if self.edit && ctrl => return self.act(Act::Pin),
            VK_S if self.edit && ctrl => return self.act(Act::Save),
            VIRTUAL_KEY(n @ 0x31..=0x36) if self.edit => return self.act(Act::Tool(TOOLS[n as usize - 0x31].0)),
            _ => {}
        }
        None
    }

    fn draw(&self, c: &Canvas, all: &ID2D1Bitmap, skin: &Skin) -> Result<()> {
        let k = self.k;
        let target = if self.dropper { self.shot.monitor(self.mouse) } else { self.target() };
        c.show(all, frame(self.shot.all()), 1.0);
        if self.dropper {
            return self.draw_lens(c, all, skin, target);
        }
        // Darker around what is chosen.
        let (s, t) = (frame(self.shot.all()), frame(target));
        let dark = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.46 };
        let shade = c.brush(dark)?;
        for r in [
            D2D_RECT_F { bottom: t.top, ..s },
            D2D_RECT_F { top: t.bottom, ..s },
            D2D_RECT_F { top: t.top, bottom: t.bottom, right: t.left, ..s },
            D2D_RECT_F { top: t.top, bottom: t.bottom, left: t.right, ..s },
        ] {
            unsafe { c.dc.FillRectangle(&r, &shade) };
        }
        unsafe { c.dc.PushAxisAlignedClip(&t, D2D1_ANTIALIAS_MODE_ALIASED) };
        let drawn = self.marks.iter().chain(&self.draft).try_for_each(|m| draw_mark(c, m, &self.shot));
        unsafe { c.dc.PopAxisAlignedClip() };
        drawn?;
        if let Some(m) = self.draft.as_ref().filter(|m| m.tool == Tool::Text) {
            // Where the next letter goes.
            let (size, at) = (22.0 * k, m.line[0]);
            let x = at.0 + c.line_width(&m.text, size, 600)? + 2.0 * k;
            c.pill(rect(x, at.1 - size * 0.6, 2.0 * k, size * 1.2), k, COLORS[m.color])?;
        }
        let edge = D2D_RECT_F { left: t.left - 2.0 * k, top: t.top - 2.0 * k, right: t.right + 2.0 * k, bottom: t.bottom + 2.0 * k };
        c.outline(edge, 3.0 * k, 2.0 * k, skin.accent)?;
        if self.edit {
            if self.tool.is_none() {
                let (mx, my) = ((t.left + t.right) / 2.0, (t.top + t.bottom) / 2.0);
                for (x, y) in [(t.left, t.top), (mx, t.top), (t.right, t.top), (t.left, my), (t.right, my), (t.left, t.bottom), (mx, t.bottom), (t.right, t.bottom)] {
                    c.pill(rect(x - 5.0 * k, y - 5.0 * k, 10.0 * k, 10.0 * k), 5.0 * k, paint::WHITE)?;
                    c.pill(rect(x - 3.5 * k, y - 3.5 * k, 7.0 * k, 7.0 * k), 3.5 * k, skin.accent)?;
                }
            }
            return self.draw_bar(c, skin, self.bar(target));
        }
        self.draw_lens(c, all, skin, target)?;
        if self.from.is_none() {
            let m = frame(self.shot.monitor(self.mouse));
            let text = if QUICK.load(SeqCst) { "Drag an area or click a window.  Enter takes the screen, C the color, Ctrl draws on it" } else { "Drag an area or click a window.  Enter takes the screen, C the color" };
            let w = c.line_width(text, 13.0 * k, 400)? + 36.0 * k;
            // Out of the way of the mouse.
            let y = if self.mouse.1 < m.top + 110.0 * k { m.bottom - 72.0 * k } else { m.top + 28.0 * k };
            let r = rect((m.left + m.right - w) / 2.0, y, w, 38.0 * k);
            c.pill(r, 19.0 * k, faded(skin.base, skin.pill(0.94)))?;
            c.line(text, 13.0 * k, 400, Align::Center, r, skin.ink(0.9))?;
        }
        Ok(())
    }

    /// The pixels around the mouse, larger, with their color and the size.
    fn draw_lens(&self, c: &Canvas, all: &ID2D1Bitmap, skin: &Skin, target: Rect) -> Result<()> {
        const SEEN: f32 = 13.0;
        let k = self.k;
        let m = frame(self.shot.monitor(self.mouse));
        let (w, h, side) = (118.0 * k, 158.0 * k, 104.0 * k);
        let (mut x, mut y) = (self.mouse.0 + 22.0 * k, self.mouse.1 + 22.0 * k);
        if x + w > m.right {
            x = self.mouse.0 - 22.0 * k - w;
        }
        if y + h > m.bottom {
            y = self.mouse.1 - 22.0 * k - h;
        }
        c.pill(rect(x, y, w, h), 14.0 * k, faded(skin.base, skin.pill(0.94)))?;
        let to = rect(x + 7.0 * k, y + 7.0 * k, side, side);
        let (px, py) = (self.mouse.0.floor(), self.mouse.1.floor());
        let from = rect(px - (SEEN - 1.0) / 2.0, py - (SEEN - 1.0) / 2.0, SEEN, SEEN);
        unsafe { c.dc.DrawBitmap(all, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, Some(&from), None) };
        let dot = side / SEEN;
        let mid = rect(to.left + dot * (SEEN - 1.0) / 2.0, to.top + dot * (SEEN - 1.0) / 2.0, dot, dot);
        c.outline(D2D_RECT_F { left: mid.left - k, top: mid.top - k, right: mid.right + k, bottom: mid.bottom + k }, 2.0 * k, 1.5 * k, skin.accent)?;
        let [r, g, b] = self.shot.pixel(px as i32, py as i32);
        let row = y + side + 12.0 * k;
        let now = D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 };
        c.pill(rect(x + 10.0 * k, row + 4.0 * k, 12.0 * k, 12.0 * k), 6.0 * k, now)?;
        c.outline(rect(x + 10.0 * k, row + 4.0 * k, 12.0 * k, 12.0 * k), 6.0 * k, k, skin.mark(0.25))?;
        c.line(&format!("#{r:02X}{g:02X}{b:02X}"), 12.0 * k, 600, Align::Left, rect(x + 28.0 * k, row, w - 34.0 * k, 20.0 * k), skin.text)?;
        if self.dropper {
            return c.line("Click copies it", 11.0 * k, 400, Align::Left, rect(x + 10.0 * k, row + 18.0 * k, w - 16.0 * k, 20.0 * k), skin.ink(0.7));
        }
        c.line(&format!("{} \u{D7} {}", target.w(), target.h()), 12.0 * k, 400, Align::Left, rect(x + 10.0 * k, row + 18.0 * k, w - 16.0 * k, 20.0 * k), skin.ink(0.7))
    }

    fn draw_bar(&self, c: &Canvas, skin: &Skin, (x, y): P) -> Result<()> {
        let (all, wide) = buttons();
        let k = self.k;
        let base = c.base();
        // From here on in units, from the corner of the bar.
        unsafe { c.dc.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y }) };
        let drawn = (|| {
            c.pill(rect(0.0, 0.0, wide, TALL), 16.0, faded(skin.base, skin.pill(0.97)))?;
            c.outline(rect(0.0, 0.0, wide, TALL), 16.0, 1.0, skin.mark(0.1))?;
            for (a, r) in &all {
                let over = self.over == Some(*a);
                match *a {
                    Act::Color(i) => {
                        let (mx, my, s) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0, if over { 8.5 } else { 7.5 });
                        if self.color == i {
                            c.outline(rect(mx - 12.0, my - 12.0, 24.0, 24.0), 12.0, 1.5, skin.mark(0.8))?;
                        }
                        c.pill(rect(mx - s, my - s, 2.0 * s, 2.0 * s), s, COLORS[i])?;
                    }
                    Act::Copy => {
                        c.pill(*r, 10.0, if over { faded(skin.accent, 0.88) } else { skin.accent })?;
                        c.line("Copy", 13.0, 600, Align::Center, *r, skin.on(skin.accent))?;
                    }
                    a => {
                        let used = matches!(a, Act::Tool(t) if self.tool == Some(t));
                        if used || over {
                            c.pill(*r, 10.0, if used { faded(skin.accent, 0.32) } else { skin.mark(0.1) })?;
                        }
                        let sign = match a {
                            Act::Tool(t) => TOOLS.iter().find(|o| o.0 == t).map_or(' ', |o| o.1),
                            Act::Undo => '\u{E7A7}',
                            Act::Text => '\u{E8C1}',
                            Act::Pin => '\u{E718}',
                            Act::Save => '\u{E74E}',
                            _ => '\u{E711}',
                        };
                        let faint = a == Act::Undo && self.marks.is_empty();
                        c.glyph(sign, 16.0, *r, if faint { skin.hint(0.35) } else { skin.ink(0.92) })?;
                    }
                }
            }
            for a in [Act::Color(0), Act::Undo, Act::Text] {
                if let Some((_, r)) = all.iter().find(|b| b.0 == a) {
                    c.pill(rect(r.left - 7.0, 14.0, 1.0, 20.0), 0.5, skin.mark(0.14))?;
                }
            }
            let Some((a, r)) = self.over.and_then(|a| all.iter().find(|b| b.0 == a)).filter(|b| !matches!(b.0, Act::Color(_))) else { return Ok(()) };
            let (text, key) = words(*a);
            let text = if key.is_empty() { text.to_string() } else { format!("{text}   {key}") };
            let w = c.line_width(&text, 12.0, 400)? + 20.0;
            let r = rect(((r.left + r.right - w) / 2.0).max(0.0), -32.0, w, 26.0);
            c.pill(r, 8.0, skin.raised)?;
            c.line(&text, 12.0, 400, Align::Center, r, skin.text)
        })();
        unsafe { c.dc.SetTransform(&base) };
        drawn
    }
}

thread_local! {
    static CAME: RefCell<Vec<In>> = const { RefCell::new(Vec::new()) };
    static POINTER: Cell<PCWSTR> = const { Cell::new(IDC_CROSS) };
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let p = ((lp.0 & 0xffff) as i16 as f32, (lp.0 >> 16 & 0xffff) as i16 as f32);
    let what = match msg {
        WM_MOUSEMOVE => In::Move(p),
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            In::Down(p)
        }
        WM_LBUTTONDBLCLK => In::Twice(p),
        WM_LBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
            In::Up(p)
        }
        WM_RBUTTONUP => In::Right,
        WM_KEYDOWN | WM_SYSKEYDOWN => In::Key(wp.0 as u16),
        WM_CHAR => In::Char(char::from_u32(wp.0 as u32).unwrap_or('\0')),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => In::Gone,
        WM_CLOSE => In::Gone,
        WM_SETCURSOR => unsafe {
            let _ = LoadCursorW(None, POINTER.get()).map(|c| SetCursor(Some(c)));
            return LRESULT(1);
        },
        WM_DPICHANGED => return LRESULT(0),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    CAME.with_borrow_mut(|c| c.push(what));
    LRESULT(0)
}

fn window() -> Result<HWND> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperSnip");
        RegisterClassW(&WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, ..Default::default() });
        Ok(CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP, class, w!("RustPaper screenshot"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?)
    }
}

fn came() -> Vec<In> {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    CAME.take()
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = window()?;
    let mut device = None;
    loop {
        came();
        let again = AGAIN.lock().unwrap().take();
        if ASKED.swap(false, SeqCst) || again.is_some() {
            if platform::exclusive_game() {
                // Showing anything would throw the player out of the game.
                if let Ok(shot) = Shot::take() {
                    let r = shot.monitor(platform::cursor().map_or((0.0, 0.0), |p| ((p.0 - shot.at.l) as f32, (p.1 - shot.at.t) as f32)));
                    hand_out(&Arc::new(shot), End::Taken(r), &[]);
                }
                continue;
            }
            BUSY.store(true, SeqCst);
            let before = platform::front();
            let done = session(hwnd, again, &mut device);
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
                // The screen is freed with the next small window otherwise.
                let _ = SetWindowPos(hwnd, None, 0, 0, 1, 1, SWP_NOACTIVATE | SWP_NOZORDER);
            }
            BUSY.store(false, SeqCst);
            match done {
                Ok((shot, end, marks, left)) => {
                    // Who changed windows meanwhile wants to be there.
                    if !left && !before.is_invalid() && before != hwnd {
                        tap::activate(before);
                    }
                    hand_out(&shot, end, &marks);
                }
                Err(e) => log::warn!("screenshot: {e:#}"),
            }
            continue;
        }
        platform::rest(u32::MAX);
    }
}

type Done = (Arc<Shot>, End, Vec<Mark>, bool);

fn session(hwnd: HWND, again: Option<(Arc<Shot>, Rect)>, device: &mut Option<ID3D11Device>) -> Result<Done> {
    let began = Instant::now();
    let (shot, area) = match again {
        Some((s, r)) => (s, Some(r)),
        None => (Arc::new(Shot::take()?), None),
    };
    let taken = began.elapsed();
    let (at, size) = (shot.at, (shot.at.w() as u32, shot.at.h() as u32));
    let mouse = platform::cursor().map_or((0.0, 0.0), |p| ((p.0 - at.l) as f32, (p.1 - at.t) as f32));
    let mut s = Session::new(shot.clone(), mouse);
    s.dropper = COLOR.swap(false, SeqCst) && area.is_none();
    if let Some(r) = area {
        (s.area, s.edit) = (Some(r), true);
        s.k = shot.scale(((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0));
    }
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), at.l, at.t, at.w(), at.h(), SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::warm(device)?, hwnd, size, 1.0)?;
    let c = &layer.canvas;
    let all = c.bitmap(&shot.px, size.0, size.1)?;
    let skin = theme::skin(start::SHEET);
    POINTER.set(IDC_CROSS);
    c.frame(|| s.draw(c, &all, &skin))?;
    layer.pose(1.0, 0.0, 1.0)?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    tap::activate(hwnd);
    log::debug!("screenshot: copied after {taken:?}, there after {:?}", began.elapsed());
    CAME.take();
    let mut left = false;
    loop {
        platform::rest(u32::MAX);
        if ASKED.swap(false, SeqCst) || crate::ui::away() {
            return Ok((shot, End::Nothing, Vec::new(), false));
        }
        let new = came();
        if new.is_empty() {
            continue;
        }
        let ctrl = float::held(VK_CONTROL);
        for what in new {
            left |= what == In::Gone;
            if let Some(end) = s.feed(what, ctrl) {
                return Ok((shot, end, s.marks, left));
            }
        }
        POINTER.set(pointer(&s));
        if unsafe { GetCapture() }.is_invalid() {
            let _ = unsafe { LoadCursorW(None, POINTER.get()).map(|c| SetCursor(Some(c))) };
        }
        c.frame(|| s.draw(c, &all, &skin))?;
        // Once per picture of the screen is enough.
        let _ = unsafe { DwmFlush() };
    }
}

fn pointer(s: &Session) -> PCWSTR {
    if !s.edit {
        return IDC_CROSS;
    }
    if s.on_bar(s.mouse) {
        return IDC_ARROW;
    }
    match s.tool {
        Some(Tool::Text) => IDC_IBEAM,
        Some(_) => IDC_CROSS,
        None => match s.area.and_then(|a| grip(a, s.mouse, 9.0 * s.k)) {
            None => IDC_ARROW,
            Some((0, 0)) => IDC_SIZEALL,
            Some((_, 0)) => IDC_SIZEWE,
            Some((0, _)) => IDC_SIZENS,
            Some((a, b)) if a == b => IDC_SIZENWSE,
            Some(_) => IDC_SIZENESW,
        },
    }
}

/// Do what was asked for, without anybody waiting for it.
fn hand_out(shot: &Arc<Shot>, end: End, marks: &[Mark]) {
    let (shot, marks) = (shot.clone(), marks.to_vec());
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let done = (|| match end {
            End::Nothing => Ok(()),
            End::Taken(r) => {
                let p = shot.cut(r);
                clips::put_picture(&p)?;
                let file = SAVE.load(SeqCst).then(|| save(&p)).transpose()?;
                corner(shot.clone(), r, p, file);
                Ok(())
            }
            End::Do(a, r) => {
                let p = finished(&shot, r, &marks)?;
                match a {
                    Act::Text => read_out(&p),
                    Act::Pin => {
                        pin(p, (shot.at.l + r.l, shot.at.t + r.t));
                        Ok(())
                    }
                    Act::Save => {
                        save(&p)?;
                        toast::say("Saved in Pictures, Screenshots");
                        Ok(())
                    }
                    _ => {
                        clips::put_picture(&p)?;
                        if SAVE.load(SeqCst) && !marks.is_empty() {
                            save(&p)?;
                        }
                        toast::say("Screenshot copied");
                        Ok(())
                    }
                }
            }
        })();
        if let Err(e) = done {
            log::warn!("screenshot: {e:#}");
            toast::say(format!("{e:#}"));
        }
    });
}

/// Where Windows keeps its own, too.
fn folder() -> Result<PathBuf> {
    unsafe {
        let at = SHGetKnownFolderPath(&FOLDERID_Screenshots, KF_FLAG_CREATE, None)
            .or_else(|_| SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_CREATE, None))
            .context("no folder for pictures")?;
        let path = PathBuf::from(at.to_string()?);
        CoTaskMemFree(Some(at.0 as _));
        Ok(path)
    }
}

/// A name nobody has yet, with the time in it.
pub fn free_name(dir: &std::path::Path, end: &str) -> PathBuf {
    let t = unsafe { GetLocalTime() };
    let name = format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let mut path = dir.join(format!("{name}.{end}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{name} ({n}).{end}"));
        n += 1;
    }
    path
}

fn save(p: &RgbaImage) -> Result<PathBuf> {
    let path = free_name(&folder()?, "png");
    p.save(&path).with_context(|| format!("could not save {}", path.display()))?;
    Ok(path)
}

fn bgra(p: &RgbaImage) -> Vec<u8> {
    let mut px = p.as_raw().clone();
    px.chunks_exact_mut(4).for_each(|c| c.swap(0, 2));
    px
}

/// The words in a picture, line by line. Windows reads them on this PC.
fn read_text(p: &RgbaImage) -> Result<String> {
    // Small letters are read better when they are larger.
    let most = OcrEngine::MaxImageDimension()?;
    let (w, h) = p.dimensions();
    ensure!(w <= most && h <= most, "This is too large to read, choose a smaller part");
    let k = if w.max(h) * 2 <= most && w as u64 * h as u64 <= 4_000_000 { 2 } else { 1 };
    // Its edges are missed without some room around them.
    let (w, h) = ((w * k).max(48), (h * k).max(48));
    let large = if k > 1 { image::imageops::resize(p, p.width() * k, p.height() * k, image::imageops::FilterType::CatmullRom) } else { p.clone() };
    let mut on = RgbaImage::from_pixel(w, h, *p.get_pixel(0, 0));
    image::imageops::replace(&mut on, &large, 0, 0);
    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra(&on))?;
    let map = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Bgra8, w as i32, h as i32)?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().context("Windows has no text recognition for your language yet. Add it under Language in the Windows settings")?;
    let lines = engine.RecognizeAsync(&map)?.join()?.Lines()?;
    let mut out = Vec::new();
    for l in lines {
        out.push(l.Text()?.to_string());
    }
    Ok(out.join("\r\n"))
}

fn read_out(p: &RgbaImage) -> Result<()> {
    let text = read_text(p)?;
    let n = text.split_whitespace().count();
    if n == 0 {
        toast::say("No text found in it");
    } else {
        clips::put_text(&text);
        toast::say(format!("{n} {} copied", if n == 1 { "word" } else { "words" }));
    }
    Ok(())
}

const SIGNS: [(char, &str); 5] = [('\u{E76D}', "Draw on it"), ('\u{E8C1}', "Copy its text"), ('\u{E718}', "Pin it"), ('\u{E838}', "Show the file"), ('\u{E711}', "Close")];

/// The size of the small picture in the corner.
fn small((w, h): (u32, u32)) -> P {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let k = (270.0 / w).min(170.0 / h).min(1.0);
    ((w * k).max(1.0), (h * k).max(1.0))
}

const PAD: f32 = 8.0;
/// Its window: never too small for the buttons.
fn corner_size(p: P) -> P {
    ((p.0 + 2.0 * PAD).max(212.0), p.1.max(56.0) + 2.0 * PAD)
}

fn corner_button(i: usize, (w, h): P) -> D2D_RECT_F {
    rect(w / 2.0 - 95.0 + 38.0 * i as f32, h / 2.0 - 18.0, 36.0, 36.0)
}

fn draw_corner(c: &Canvas, skin: &Skin, picture: &ID2D1Bitmap, p: P, seen: f32, over: Option<usize>) -> Result<()> {
    let (w, h) = corner_size(p);
    c.pill(rect(0.0, 0.0, w, h), 16.0, faded(skin.base, skin.pill(0.96)))?;
    let r = rect((w - p.0) / 2.0, (h - p.1) / 2.0, p.0, p.1);
    c.show(picture, r, 1.0);
    c.outline(rect(0.0, 0.0, w, h), 16.0, 1.0, skin.mark(0.12))?;
    if seen > 0.01 {
        c.pill(rect(4.0, 4.0, w - 8.0, h - 8.0), 12.0, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.55 * seen })?;
        for (i, (sign, name)) in SIGNS.iter().enumerate() {
            let b = corner_button(i, (w, h));
            if over == Some(i) {
                c.pill(b, 10.0, faded(paint::WHITE, 0.22 * seen))?;
                c.line(name, 12.0, 600, Align::Center, rect(0.0, b.bottom + 1.0, w, 18.0), faded(paint::WHITE, seen))?;
            }
            c.glyph(*sign, 17.0, b, faded(paint::WHITE, seen))?;
        }
    }
    Ok(())
}

/// Show it in the corner for a while, for whoever wants more than a copy.
fn corner(shot: Arc<Shot>, area: Rect, p: RgbaImage, file: Option<PathBuf>) {
    let turn = CORNER.fetch_add(1, SeqCst) + 1;
    crate::load::spawn(move || {
        if let Err(e) = stay(turn, shot, area, p, file) {
            log::warn!("screenshot in the corner: {e:#}");
        }
    });
}

fn stay(turn: u32, shot: Arc<Shot>, area: Rect, p: RgbaImage, file: Option<PathBuf>) -> Result<()> {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let hwnd = float::window(w!("RustPaper last screenshot"), false)?;
    let (m, k) = float::monitor((shot.at.l + (area.l + area.r) / 2, shot.at.t + (area.t + area.b) / 2));
    let size = small(p.dimensions());
    let (w, h) = corner_size(size);
    let (pw, ph) = ((w * k).round() as i32, (h * k).round() as i32);
    let gap = (20.0 * k) as i32;
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), m.r - pw - gap, m.b - ph - gap, pw, ph, SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::device()?, hwnd, (pw as u32, ph as u32), k)?;
    let skin = theme::skin(start::SHEET);
    let little = image::imageops::thumbnail(&p, ((size.0 * k) as u32).max(1), ((size.1 * k) as u32).max(1));
    let picture = layer.canvas.bitmap(&bgra(&little), little.width(), little.height())?;
    let (mut there, mut seen) = (Spring { to: 1.0, ..Spring::new(0.0) }, Spring::new(0.0));
    let (mut mouse, mut over, mut last, mut until) = (None, None, Instant::now(), Instant::now() + Duration::from_secs(6));
    let mut first = true;
    let pick = loop {
        let mut pick = None;
        for t in float::touches() {
            match t {
                Touch::Move(x, y) => mouse = Some((x as f32 / k, y as f32 / k)),
                Touch::Leave => mouse = None,
                Touch::Up(x, y) => {
                    let p = (x as f32 / k, y as f32 / k);
                    // Anywhere else on it means drawing on it.
                    pick = Some((0..SIGNS.len()).find(|i| inside(corner_button(*i, (w, h)), p)).unwrap_or(0));
                }
                Touch::Right => pick = Some(4),
                _ => {}
            }
        }
        let now = Instant::now();
        let step = now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03);
        if mouse.is_some() {
            until = now + Duration::from_secs(3);
        }
        if pick.is_some() || now > until || CORNER.load(SeqCst) != turn || crate::ui::away() || busy() {
            break pick;
        }
        let is = mouse.and_then(|p| (0..SIGNS.len()).find(|i| inside(corner_button(*i, (w, h)), p)));
        seen.to = mouse.is_some() as u8 as f32;
        let still = seen.still() && over == is && !first;
        over = is;
        if !still {
            seen.step(step);
            layer.canvas.frame(|| draw_corner(&layer.canvas, &skin, &picture, size, seen.at.clamp(0.0, 1.0), over))?;
        }
        if first {
            layer.pose(1.0, 40.0 * k, 0.0)?;
            float::show(hwnd, true);
            first = false;
        }
        if !there.still() {
            there.step(step);
            layer.pose(1.0, (1.0 - there.at) * 40.0 * k, there.at * 1.6)?;
        }
        if there.still() && seen.still() { platform::rest(120) } else { drop(unsafe { DwmFlush() }) }
    };
    match pick {
        Some(0) => {
            *AGAIN.lock().unwrap() = Some((shot, area));
            begin();
        }
        Some(1) => {
            crate::load::spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(e) = read_out(&p) {
                    toast::say(format!("{e:#}"));
                }
            });
        }
        Some(2) => pin(p, (shot.at.l + area.l, shot.at.t + area.t)),
        Some(3) => match &file {
            Some(f) => icons::reveal(&f.to_string_lossy()),
            None => match save(&p) {
                Ok(f) => icons::reveal(&f.to_string_lossy()),
                Err(e) => toast::say(format!("{e:#}")),
            },
        },
        _ => {}
    }
    let mut out = Spring { to: 0.0, ..Spring::new(1.0) };
    while out.at > 0.05 {
        out.step(0.012);
        layer.pose(1.0, (1.0 - out.at) * 24.0 * k, out.at)?;
        let _ = unsafe { DwmFlush() };
    }
    let _ = unsafe { DestroyWindow(hwnd) };
    Ok(())
}

fn inside(r: D2D_RECT_F, p: P) -> bool {
    p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom
}

/// Leave it above everything, where it was taken. Dragging moves it, the
/// wheel makes it larger or smaller, a right click closes it.
fn pin(p: RgbaImage, at: (i32, i32)) {
    crate::load::spawn(move || {
        if let Err(e) = pinned(p, at) {
            log::warn!("pinned screenshot: {e:#}");
        }
    });
}

fn pinned(p: RgbaImage, at: (i32, i32)) -> Result<()> {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let hwnd = float::window(w!("RustPaper pinned screenshot"), false)?;
    let (w, h) = (p.width() as f32, p.height() as f32);
    let k = float::monitor(at).1;
    let size = |zoom: f32| (((w * zoom).round() as i32).max(24), ((h * zoom).round() as i32).max(24));
    let (mut zoom, mut place) = (1.0f32, at);
    let mut layer = Layer::new(paint::device()?, hwnd, (size(zoom).0 as u32, size(zoom).1 as u32), 1.0)?;
    let px = bgra(&p);
    let mut picture = layer.canvas.bitmap(&px, p.width(), p.height())?;
    let (mut grabbed, mut over, mut dirty): (Option<((i32, i32), (i32, i32))>, bool, bool) = (None, false, true);
    let mut shown = false;
    loop {
        let (sw, sh) = size(zoom);
        if dirty {
            unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), place.0, place.1, sw, sh, SWP_NOACTIVATE)? };
            if layer.canvas.lost() {
                layer = Layer::new(paint::device()?, hwnd, (sw as u32, sh as u32), 1.0)?;
                picture = layer.canvas.bitmap(&px, p.width(), p.height())?;
            }
            let c = &layer.canvas;
            let (sw, sh) = (sw as f32, sh as f32);
            c.frame(|| {
                c.show(&picture, rect(0.0, 0.0, sw, sh), 1.0);
                c.outline(rect(0.0, 0.0, sw, sh), 2.0, k.max(1.0), D2D1_COLOR_F { r: 0.5, g: 0.5, b: 0.5, a: if over { 0.9 } else { 0.45 } })?;
                if over {
                    let r = rect(sw - 26.0 * k, 4.0 * k, 22.0 * k, 22.0 * k);
                    c.pill(r, 11.0 * k, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.7 })?;
                    c.glyph('\u{E711}', 10.0 * k, r, paint::WHITE)?;
                }
                Ok(())
            })?;
            if !shown {
                layer.pose(1.0, 0.0, 1.0)?;
                float::show(hwnd, true);
                shown = true;
            }
            dirty = false;
        }
        platform::rest(u32::MAX);
        for t in float::touches() {
            match t {
                Touch::Down(x, y) => {
                    if over && x as f32 > size(zoom).0 as f32 - 28.0 * k && (y as f32) < 28.0 * k {
                        let _ = unsafe { DestroyWindow(hwnd) };
                        return Ok(());
                    }
                    unsafe { SetCapture(hwnd) };
                    grabbed = platform::cursor().map(|c| (c, place));
                }
                Touch::Up(..) => {
                    let _ = unsafe { ReleaseCapture() };
                    grabbed = None;
                }
                Touch::Move(..) => {
                    dirty |= !std::mem::replace(&mut over, true);
                    if let (Some((from, was)), Some(now)) = (grabbed, platform::cursor()) {
                        place = (was.0 + now.0 - from.0, was.1 + now.1 - from.1);
                        let _ = unsafe { SetWindowPos(hwnd, None, place.0, place.1, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER) };
                    }
                }
                Touch::Leave => dirty |= std::mem::replace(&mut over, false),
                Touch::Wheel(n) => {
                    let was = size(zoom);
                    zoom = (zoom * 1.1f32.powi(n)).clamp((80.0 / w.max(h)).min(1.0), (6000.0 / w.max(h)).clamp(1.0, 4.0));
                    let now = size(zoom);
                    // It grows around its middle.
                    place = (place.0 + (was.0 - now.0) / 2, place.1 + (was.1 - now.1) / 2);
                    layer.resize((now.0 as u32, now.1 as u32))?;
                    dirty = true;
                }
                Touch::Right => {
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot() -> Shot {
        let px = (0..600).flat_map(|y| (0..800).flat_map(move |x| [(x / 4) as u8, (y / 3) as u8, if (x / 40 + y / 40) % 2 == 0 { 90 } else { 40 }, 255])).collect();
        Shot { px, at: Rect::new(-100, 50, 700, 650), windows: vec![Rect::new(100, 100, 300, 250), Rect::new(50, 50, 500, 400)], monitors: vec![Rect::new(0, 0, 800, 600)] }
    }

    #[test]
    fn a_click_takes_the_window_and_a_drag_the_area() {
        QUICK.store(true, SeqCst);
        let mut s = Session::new(Arc::new(shot()), (0.0, 0.0));
        s.feed(In::Move((120.0, 120.0)), false);
        assert_eq!(s.target(), Rect::new(100, 100, 300, 250), "the front one");
        s.feed(In::Move((400.0, 300.0)), false);
        assert_eq!(s.target(), Rect::new(50, 50, 500, 400));
        s.feed(In::Down((400.0, 300.0)), false);
        assert!(matches!(s.feed(In::Up((401.0, 300.0)), false), Some(End::Taken(r)) if r == Rect::new(50, 50, 500, 400)));
        s.feed(In::Down((300.0, 200.0)), false);
        s.feed(In::Move((10.0, 20.0)), false);
        assert!(matches!(s.feed(In::Up((10.0, 20.0)), false), Some(End::Taken(r)) if r == Rect::new(10, 20, 301, 201)));
        // With Ctrl one goes on with it.
        s.area = None;
        s.feed(In::Down((600.0, 500.0)), true);
        assert!(s.feed(In::Up((600.0, 500.0)), true).is_none() && s.edit);
        assert_eq!(s.area, Some(Rect::new(0, 0, 800, 600)));
    }

    #[test]
    fn drawing_writing_and_going_back() {
        let mut s = Session::new(Arc::new(shot()), (0.0, 0.0));
        (s.area, s.edit) = (Some(Rect::new(100, 100, 400, 300)), true);
        s.feed(In::Key(0x33), false);
        assert_eq!(s.tool, Some(Tool::Box));
        for i in [In::Down((150.0, 150.0)), In::Move((250.0, 200.0)), In::Up((250.0, 200.0))] {
            assert!(s.feed(i, false).is_none());
        }
        // A click that draws nothing leaves nothing.
        s.feed(In::Down((150.0, 150.0)), false);
        s.feed(In::Up((150.0, 150.0)), false);
        assert_eq!(s.marks.len(), 1);
        s.feed(In::Key(0x35), false);
        s.feed(In::Down((150.0, 250.0)), false);
        s.feed(In::Up((150.0, 250.0)), false);
        "Hey 1".chars().for_each(|c| drop(s.feed(In::Char(c), false)));
        // Its digits and letters are no shortcuts.
        s.feed(In::Key(0x31), false);
        s.feed(In::Key(VK_C.0), false);
        s.feed(In::Char('\u{8}'), false);
        s.feed(In::Key(VK_RETURN.0), false);
        assert_eq!((s.marks.len(), s.marks[1].text.as_str(), s.tool), (2, "Hey ", Some(Tool::Text)));
        s.feed(In::Key(VK_Z.0), true);
        assert_eq!(s.marks.len(), 1);
        assert!(s.feed(In::Key(VK_ESCAPE.0), false).is_none() && s.tool.is_none(), "the first Esc only puts the pen away");
        assert!(matches!(s.feed(In::Key(VK_RETURN.0), false), Some(End::Do(Act::Copy, _))));
    }

    #[test]
    fn it_can_be_pulled_but_not_off_the_screen() {
        let (r, all) = (Rect::new(100, 100, 200, 200), Rect::new(0, 0, 800, 600));
        assert_eq!(grip(r, (150.0, 150.0), 9.0), Some((0, 0)));
        assert_eq!((grip(r, (200.0, 102.0), 9.0), grip(r, (250.0, 150.0), 9.0)), (Some((1, -1)), None));
        assert_eq!(pulled(r, (0, 0), (-500, 20), all), Rect::new(0, 120, 100, 220));
        assert_eq!(pulled(r, (1, 0), (-150, 0), all), Rect::new(50, 100, 100, 200), "past the other side");
        assert_eq!(pulled(r, (1, 1), (9000, 9000), all), Rect::new(100, 100, 800, 600));
    }

    #[test]
    fn hidden_things_cannot_be_read() {
        let s = shot();
        let (px, w, h) = squares(&s, Rect::new(10, 10, 100, 60), 16);
        assert_eq!((w, h, px.len()), (6, 4, 96));
        assert!(px.chunks(4).all(|p| (p[0] as i32 - 8) % 24 == 0 && p[3] == 255));
    }

    #[test]
    fn buttons_do_not_overlap() {
        let (all, wide) = buttons();
        assert!(all.windows(2).all(|w| w[0].1.right <= w[1].1.left) && all.last().unwrap().1.right < wide);
        let p = corner_size(small((3000, 40)));
        assert!(corner_button(0, p).left >= 0.0 && corner_button(4, p).right <= p.0);
    }

    /// Needs a graphics card. What is drawn is in the picture, and only there.
    #[test]
    #[ignore]
    fn marks_are_part_of_the_picture() {
        let s = shot();
        let r = Rect::new(100, 100, 300, 200);
        let m = Mark { tool: Tool::Pen, line: vec![(150.0, 150.0), (200.0, 150.0)], text: String::new(), color: 4, k: 1.0 };
        let (plain, drawn) = (s.cut(r), finished(&s, r, &[m]).unwrap());
        assert_eq!(plain.dimensions(), drawn.dimensions());
        assert_eq!(drawn.get_pixel(75, 50).0, [255, 255, 255, 255]);
        assert_eq!(plain.get_pixel(5, 5), drawn.get_pixel(5, 5));
        assert_eq!(plain.get_pixel(75, 90), drawn.get_pixel(75, 90));
    }

    /// Windows reads what we wrote.
    #[test]
    #[ignore]
    fn reads_text() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let c = Canvas::bare(paint::device().unwrap(), (8, 8), 1.0).unwrap();
        let p = c.render((420, 90), || {
            c.pill(rect(-9.0, -9.0, 500.0, 200.0), 1.0, D2D1_COLOR_F { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })?;
            c.line("Hello from RustPaper", 15.0, 400, Align::Left, rect(12.0, 10.0, 400.0, 24.0), paint::WHITE)?;
            c.line("Second line 1234", 15.0, 400, Align::Left, rect(12.0, 46.0, 400.0, 24.0), paint::WHITE)
        }).unwrap();
        assert_eq!(read_text(&p).unwrap(), "Hello from RustPaper\r\nSecond line 1234");
    }

    #[test]
    #[ignore]
    fn picture_of_the_screenshot_tool() {
        theme::wear();
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let shot = Arc::new(shot());
        let c = Canvas::bare(paint::device().unwrap(), (800, 600), 1.0).unwrap();
        let all = c.bitmap(&shot.px, 800, 600).unwrap();
        let skin = theme::skin(start::SHEET);
        let mut s = Session::new(shot.clone(), (0.0, 0.0));
        s.k = 1.0;
        s.feed(In::Move((400.0, 300.0)), false);
        s.k = 1.0;
        c.frame(|| s.draw(&c, &all, &skin)).unwrap();
        c.snapshot().unwrap().save(dir.join("snip_choose.png")).unwrap();
        (s.area, s.edit, s.tool, s.over) = (Some(Rect::new(80, 60, 720, 430)), true, Some(Tool::Arrow), Some(Act::Text));
        let mark = |tool, line: &[P], color, text: &str| Mark { tool, line: line.to_vec(), text: text.into(), color, k: 1.0 };
        let wave: Vec<P> = (0..40).map(|i| (120.0 + i as f32 * 5.0, 110.0 + (i as f32 * 0.5).sin() * 16.0)).collect();
        s.marks = vec![
            mark(Tool::Pen, &wave, 0, ""), mark(Tool::Arrow, &[(400.0, 300.0), (560.0, 180.0)], 1, ""), mark(Tool::Box, &[(120.0, 200.0), (300.0, 300.0)], 3, ""),
            mark(Tool::Marker, &[(120.0, 350.0), (330.0, 352.0)], 2, ""), mark(Tool::Text, &[(400.0, 120.0)], 4, "Look at this"), mark(Tool::Hide, &[(420.0, 330.0), (600.0, 400.0)], 0, ""),
        ];
        c.frame(|| s.draw(&c, &all, &skin)).unwrap();
        c.snapshot().unwrap().save(dir.join("snip_edit.png")).unwrap();
        let p = shot.cut(shot.all());
        let size = small(p.dimensions());
        let (w, h) = corner_size(size);
        let c = Canvas::bare(paint::device().unwrap(), ((w * 2.0) as u32, (h * 2.0) as u32), 2.0).unwrap();
        let b = c.bitmap(&bgra(&p), p.width(), p.height()).unwrap();
        c.frame(|| draw_corner(&c, &skin, &b, size, 1.0, Some(1))).unwrap();
        c.snapshot().unwrap().save(dir.join("snip_corner.png")).unwrap();
    }
}
