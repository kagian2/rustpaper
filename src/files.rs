//! Draws the menu of files and folders. Explorer makes it, see
//! `taskbar/src/files.rs`, and does what was chosen; the desktop's own menu is
//! in `menu.rs`, whose thread this runs on.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::D2D_RECT_F, ID2D1Bitmap}, Dwm::DwmFlush},
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, w};

use crate::{
    float::{self, Touch},
    geom::Rect,
    island::Spring,
    paint::{self, Align, Layer, rect},
    platform::{self, class_name},
    popup, start, theme,
};

const AIR: f32 = 8.0;
const EDGE: f32 = 6.0;
const ROW: f32 = 31.0;
const LINE: f32 = 9.0;
/// The row of large signs on top.
const TOP: f32 = 54.0;
/// More menus out of menus nobody needs.
const DEEP: usize = 4;

/// One entry, as Explorer has it.
#[derive(Debug, Clone, PartialEq, Default)]
struct Entry {
    id: u32,
    line: bool,
    off: bool,
    ticked: bool,
    main: bool,
    /// Another menu comes out of it.
    sub: u32,
    name: String,
    keys: String,
    verb: String,
    picture: Option<(u32, u32, Vec<u8>)>,
    /// One of ours.
    sign: Option<char>,
}

impl Entry {
    fn sign(&self) -> Option<char> {
        self.sign.or_else(|| sign(&self.verb))
    }
}

/// An entry of a menu that is not Explorer's.
pub struct Row {
    pub sign: char,
    pub text: String,
    pub off: bool,
}

type Then = Box<dyn FnOnce(usize) + Send>;
static ASKED: Mutex<Option<((i32, i32), Vec<Row>, Then)>> = Mutex::new(None);

/// Let somebody choose one of these.
pub fn ask(at: (i32, i32), rows: Vec<Row>, then: impl FnOnce(usize) + Send + 'static) {
    *ASKED.lock().unwrap() = Some((at, rows, Box::new(then)));
    crate::menu::begin();
}

/// What was asked for with [`ask`], if anything.
pub fn asked(windows: &mut Vec<HWND>) -> Result<bool> {
    let Some((at, rows, then)) = ASKED.lock().unwrap().take() else { return Ok(false) };
    let all = rows.into_iter().enumerate().map(|(i, r)| Entry { id: i as u32, off: r.off, name: r.text, sign: Some(r.sign), ..Default::default() }).collect();
    let done = play(windows, Sheet { window: 0, token: 0, which: 0, at, all }, || false);
    for h in windows.iter() {
        float::show(*h, false);
    }
    if let Some(i) = done? {
        then(i as usize);
    }
    Ok(true)
}

/// Our own entry among those of Explorer.
const WHO: u32 = u32::MAX - 7;
const CONVERT: u32 = WHO - 1;
const RENAME: u32 = WHO - 2;
const PHONE: u32 = WHO - 3;
const SHELF: u32 = WHO - 4;
pub static MORE: AtomicBool = AtomicBool::new(true);

#[derive(Debug, PartialEq)]
pub struct Sheet {
    window: isize,
    token: u32,
    which: u32,
    at: (i32, i32),
    all: Vec<Entry>,
}

thread_local! {
    static SHEETS: RefCell<Vec<Sheet>> = const { RefCell::new(Vec::new()) };
    static LISTS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    /// Windows with folders that nobody has looked into yet.
    static NEW: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// Read what our library in Explorer sent. It comes from a program with fewer
/// rights, so nothing in it is taken for granted.
fn read(window: isize, d: &[u8]) -> Option<Sheet> {
    struct Bytes<'a>(&'a [u8]);
    impl<'a> Bytes<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (a, b) = self.0.split_at_checked(n)?;
            self.0 = b;
            Some(a)
        }
        fn number(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn text(&mut self) -> Option<String> {
            let n = self.number()? as usize;
            Some(String::from_utf8_lossy(self.take(n)?).into_owned())
        }
    }
    let mut b = Bytes(d);
    let (token, which) = (b.number()?, b.number()?);
    let at = (b.number()? as i32, b.number()? as i32);
    let mut all: Vec<Entry> = Vec::new();
    while !b.0.is_empty() && all.len() < 200 {
        let (id, kind, sub, w, h) = (b.number()?, b.number()?, b.number()?, b.number()?, b.number()?);
        let (name, verb) = (b.text()?, b.text()?);
        let picture = match (w, h) {
            (0, _) | (_, 0) => None,
            (1..=64, 1..=64) => Some((w, h, b.take((w * h * 4) as usize)?.to_vec())),
            _ => return None,
        };
        let line = kind & 1 != 0;
        if line && all.last().is_none_or(|e| e.line) {
            continue;
        }
        let (name, keys) = name.split_once('\t').map_or((name.as_str(), ""), |(a, b)| (a, b));
        let clean = |t: &str| t.replace("&&", "\u{1}").replace('&', "").replace('\u{1}', "&").chars().filter(|c| !c.is_control()).take(120).collect::<String>();
        all.push(Entry { id, line, off: kind & 2 != 0, ticked: kind & 4 != 0, main: kind & 8 != 0, sub, name: clean(name), keys: clean(keys), verb: verb.to_lowercase(), picture, sign: None });
    }
    while all.last().is_some_and(|e| e.line) {
        all.pop();
    }
    Some(Sheet { window, token, which, at, all })
}

/// For the window procedure of `menu.rs`.
pub fn sent(from: WPARAM, lp: LPARAM) -> bool {
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    let Some(d) = (unsafe { (lp.0 as *const COPYDATASTRUCT).as_ref() }) else { return false };
    if d.dwData != 0x5250_4631 || d.lpData.is_null() || d.cbData > 4 << 20 {
        return false;
    }
    let bytes = unsafe { std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize) };
    let Some(s) = read(from.0 as isize, bytes) else { return false };
    SHEETS.with_borrow_mut(|all| all.push(s));
    true
}

pub fn waiting() -> bool {
    SHEETS.with_borrow(|s| s.iter().any(|s| s.which == 0))
}

fn word() -> u32 {
    static WORD: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("RustPaperFiles")) });
    *WORD
}

/// Tell Explorer: 2 that this was chosen, 3 that this menu is wanted, 4 that it
/// is over.
fn tell(s: &Sheet, what: usize, id: u32) {
    let _ = unsafe { PostMessageW(Some(HWND(s.window as _)), word(), WPARAM((s.token as usize) << 8 | what), LPARAM(id as isize)) };
}

/// A list of files came, or a window with folders is in front. Some lists are
/// visible from the start, and nobody says that they are shown.
unsafe extern "system" fn news(_: HWINEVENTHOOK, event: u32, h: HWND, object: i32, _: i32, thread: u32, _: u32) {
    if event == EVENT_OBJECT_DESTROY || object != OBJID_WINDOW.0 {
        return;
    }
    match class_name(h).as_str() {
        "SHELLDLL_DefView" => LISTS.with_borrow_mut(|l| l.push(thread)),
        "CabinetWClass" if event == EVENT_SYSTEM_FOREGROUND => NEW.with_borrow_mut(|n| n.push(h.0 as isize)),
        _ => return,
    }
    // This runs while the thread waits, which it would go on doing.
    let _ = unsafe { PostThreadMessageW(windows::Win32::System::Threading::GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0)) };
}

struct Ear(HWINEVENTHOOK);

impl Ear {
    fn new(from: u32, to: u32, process: u32) -> Self {
        Self(unsafe { SetWinEventHook(from, to, None, Some(news), process, 0, WINEVENT_OUTOFCONTEXT) })
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

/// Our library, on every thread of Explorer that shows a folder.
pub struct Folders<H> {
    hooks: HashMap<u32, H>,
    _front: Ear,
    /// Not all folders are in the process that has the desktop.
    processes: HashMap<u32, Ear>,
}

impl<H> Folders<H> {
    pub fn new() -> Self {
        let mut last = None;
        while let Ok(h) = unsafe { FindWindowExW(None, last, w!("CabinetWClass"), None) } {
            NEW.with_borrow_mut(|n| n.push(h.0 as isize));
            last = Some(h);
        }
        Self { hooks: HashMap::new(), _front: Ear::new(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0), processes: HashMap::new() }
    }

    /// Folders that were opened since.
    pub fn follow(&mut self, hook: impl Fn(u32) -> Result<H>) {
        unsafe extern "system" fn inner(h: HWND, _: LPARAM) -> BOOL {
            if class_name(h) == "SHELLDLL_DefView" {
                let thread = unsafe { GetWindowThreadProcessId(h, None) };
                LISTS.with_borrow_mut(|l| l.push(thread));
            }
            true.into()
        }
        for h in NEW.take() {
            let (h, mut process) = (HWND(h as _), 0);
            unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
            if process == 0 {
                continue;
            }
            // First listen, then look: whatever comes between is not missed.
            if !self.processes.contains_key(&process) {
                self.processes.retain(|p, _| running(*p));
                self.processes.insert(process, Ear::new(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, process));
            }
            let _ = unsafe { EnumChildWindows(Some(h), Some(inner), LPARAM(0)) };
        }
        for t in LISTS.take() {
            // The desktop is a list as well and has its own.
            let desk = crate::menu::view().map_or(0, |v| unsafe { GetWindowThreadProcessId(v, None) });
            if t == desk || self.hooks.contains_key(&t) {
                continue;
            }
            // Those that are gone.
            self.hooks.retain(|t, _| alive(*t));
            match hook(t) {
                Ok(h) => {
                    log::debug!("menu of files: on {} threads", self.hooks.len() + 1);
                    self.hooks.insert(t, h);
                }
                Err(e) => log::warn!("menu of files: {e:#}"),
            }
        }
    }
}

fn running(process: u32) -> bool {
    use windows::Win32::System::Threading::*;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, process) else { return false };
        let there = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(h);
        there
    }
}

fn alive(thread: u32) -> bool {
    use windows::Win32::System::Threading::*;
    unsafe {
        let Ok(h) = OpenThread(THREAD_SYNCHRONIZE, false, thread) else { return false };
        let there = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(h);
        there
    }
}

/// The sign of a command that every Windows has, whatever its language.
fn sign(verb: &str) -> Option<char> {
    Some(match verb {
        "cut" => '\u{E8C6}',
        "copy" => '\u{E8C8}',
        "paste" => '\u{E77F}',
        "pastelink" => '\u{E71B}',
        "delete" => '\u{E74D}',
        "rename" => '\u{E8AC}',
        "properties" => '\u{E946}',
        "link" => '\u{E71B}',
        "open" | "explore" => '\u{E8E5}',
        "opennewwindow" => '\u{E78B}',
        "opennewtab" => '\u{E8A7}',
        "edit" => '\u{E70F}',
        "print" => '\u{E749}',
        "runas" | "runasuser" => '\u{E7EF}',
        "refresh" => '\u{E72C}',
        "undo" => '\u{E7A7}',
        "redo" => '\u{E7A6}',
        "copyaspath" => '\u{E8C8}',
        "windows.share" | "windows.modernshare" => '\u{E72D}',
        "pintohome" | "pintostartscreen" | "taskbarpin" => '\u{E718}',
        "unpinfromhome" | "taskbarunpin" => '\u{E77A}',
        "previousversions" => '\u{E81C}',
        _ => return None,
    })
}

/// Those that stand on top as large signs, in this order.
const LARGE: [&str; 6] = ["cut", "copy", "paste", "rename", "delete", "properties"];

struct Level {
    hwnd: HWND,
    layer: Layer,
    k: f32,
    at: Rect,
    sheet: Sheet,
    /// Entries in the row on top, and those below it with their place.
    top: Vec<usize>,
    rows: Vec<(usize, f32)>,
    /// Height of all rows, of what is seen of them, and how far it is rolled.
    long: f32,
    room: f32,
    roll: f32,
    wide: f32,
    pictures: Vec<Option<ID2D1Bitmap>>,
    over: Option<usize>,
    /// The entry whose menu is open beside this one.
    out: Option<usize>,
    seen: Spring,
    stale: bool,
}

/// What stands on top, what below, and how high that is. `large`: there is a
/// row on top at all.
fn arrange(all: &[Entry], large: bool) -> (Vec<usize>, Vec<(usize, f32)>, f32) {
    let top: Vec<usize> = if large { LARGE.iter().filter_map(|v| all.iter().position(|e| e.verb == *v && e.sub == 0)).collect() } else { Vec::new() };
    let top = if top.len() < 2 { Vec::new() } else { top };
    let (mut rows, mut y): (Vec<(usize, f32)>, f32) = (Vec::new(), 0.0);
    for (i, e) in all.iter().enumerate().filter(|(i, _)| !top.contains(i)) {
        // What stood between two lines may be on top now.
        if e.line && rows.last().is_none_or(|r| all[r.0].line) {
            continue;
        }
        rows.push((i, y));
        y += if e.line { LINE } else { ROW };
    }
    if rows.last().is_some_and(|r| all[r.0].line) {
        rows.pop();
        y -= LINE;
    }
    (top, rows, y)
}

impl Level {
    /// `beside`: the entry it comes out of, on the screen.
    fn new(hwnd: HWND, sheet: Sheet, beside: Option<Rect>) -> Result<Self> {
        let (m, k) = float::monitor(beside.map_or(sheet.at, |b| ((b.l + b.r) / 2, (b.t + b.b) / 2)));
        let (top, rows, long) = arrange(&sheet.all, sheet.which == 0);
        let widest = sheet.all.iter().filter(|e| !e.line).map(|e| e.name.chars().count() + e.keys.chars().count()).max().unwrap_or(0) as f32;
        let wide = (widest * 6.9 + 84.0).clamp(if top.is_empty() { 170.0 } else { 268.0 }, 380.0);
        let head = if top.is_empty() { 0.0 } else { TOP };
        let room = long.min((m.h() as f32 / k - 2.0 * AIR - 2.0 * EDGE - head).max(ROW));
        let (w, h) = (((wide + 2.0 * AIR) * k).ceil() as i32, ((room + head + 2.0 * EDGE + 2.0 * AIR) * k).ceil() as i32);
        let air = (AIR * k) as i32;
        let (x, y) = match beside {
            Some(b) if b.r + w - 2 * air <= m.r => (b.r - air, b.t - air - (EDGE * k) as i32),
            Some(b) => (b.l + air - w, b.t - air - (EDGE * k) as i32),
            None => (if sheet.at.0 - air + w > m.r { sheet.at.0 + air - w } else { sheet.at.0 - air }, if sheet.at.1 - air + h > m.b { sheet.at.1 + air - h } else { sheet.at.1 - air }),
        };
        let (x, y) = (x.min(m.r - w + air).max(m.l - air), y.min(m.b - h + air).max(m.t - air));
        unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE)? };
        let layer = Layer::new(paint::device()?, hwnd, (w as u32, h as u32), k)?;
        layer.pose(1.0, 0.0, 1.0)?;
        let pictures = sheet.all.iter().map(|e| e.picture.as_ref().and_then(|p| layer.canvas.bitmap(&p.2, p.0, p.1).ok())).collect();
        Ok(Self {
            hwnd, layer, k, at: Rect { l: x, t: y, r: x + w, b: y + h }, sheet, top, rows, long, room, roll: 0.0, wide, pictures, over: None, out: None,
            seen: Spring { to: 1.0, ..Spring::new(0.0) }, stale: true,
        })
    }

    fn head(&self) -> f32 {
        if self.top.is_empty() { 0.0 } else { TOP }
    }

    fn body(&self) -> D2D_RECT_F {
        rect(AIR, AIR, self.wide, self.room + self.head() + 2.0 * EDGE)
    }

    /// Where an entry is, in units of this window.
    fn place(&self, i: usize) -> D2D_RECT_F {
        if let Some(n) = self.top.iter().position(|t| *t == i) {
            let w = (self.wide - 2.0 * EDGE) / self.top.len() as f32;
            return rect(AIR + EDGE + n as f32 * w, AIR + EDGE, w, TOP - 8.0);
        }
        let y = self.rows.iter().find(|r| r.0 == i).map_or(0.0, |r| r.1);
        let tall = if self.sheet.all[i].line { LINE } else { ROW };
        rect(AIR + EDGE, AIR + EDGE + self.head() + y - self.roll, self.wide - 2.0 * EDGE, tall)
    }

    fn on_screen(&self, r: D2D_RECT_F) -> Rect {
        let v = |v: f32| (v * self.k) as i32;
        Rect { l: self.at.l + v(r.left - EDGE), t: self.at.t + v(r.top), r: self.at.l + v(r.right + EDGE), b: self.at.t + v(r.bottom) }
    }

    fn holds(&self, (x, y): (i32, i32)) -> bool {
        popup::inside(self.body(), (x - self.at.l) as f32 / self.k, (y - self.at.t) as f32 / self.k)
    }

    fn at(&self, (x, y): (i32, i32)) -> Option<usize> {
        let (x, y) = ((x - self.at.l) as f32 / self.k, (y - self.at.t) as f32 / self.k);
        let from = AIR + EDGE + self.head();
        let rows = self.rows.iter().map(|r| r.0).filter(|_| (from..from + self.room).contains(&y));
        self.top.iter().copied().chain(rows).find(|i| !self.sheet.all[*i].line && popup::inside(self.place(*i), x, y))
    }

    /// The next entry from the one that is chosen, for the arrow keys.
    fn step(&mut self, by: i32) {
        let all: Vec<usize> = self.top.iter().copied().chain(self.rows.iter().map(|r| r.0)).filter(|i| !self.sheet.all[*i].line && !self.sheet.all[*i].off).collect();
        if all.is_empty() {
            return;
        }
        let n = all.len() as i32;
        let now = self.over.and_then(|o| all.iter().position(|i| *i == o)).map_or(if by > 0 { -1 } else { n }, |p| p as i32);
        let i = all[(now + by).rem_euclid(n) as usize];
        self.over = Some(i);
        if let Some(r) = self.rows.iter().find(|r| r.0 == i) {
            self.roll = self.roll.min(r.1).max(r.1 + ROW - self.room);
        }
        self.stale = true;
    }

    fn draw(&mut self, pressed: bool) -> Result<()> {
        let (c, skin) = (&self.layer.canvas, theme::skin(start::SHEET));
        let body = self.body();
        c.frame(|| {
            c.veil((self.seen.at * 1.8).min(1.0), (1.0 - self.seen.at) * 6.0, || {
                c.pill(body, 12.0, skin.raised)?;
                c.outline(body, 12.0, 1.0, skin.mark(0.1))?;
                let ink = |e: &Entry, on: bool| skin.ink(if e.off { 0.34 } else if on { 1.0 } else { 0.86 });
                for i in &self.top {
                    let (r, e, on) = (self.place(*i), &self.sheet.all[*i], self.over == Some(*i));
                    if on && !e.off {
                        c.pill(r, 8.0, skin.mark(if pressed { 0.13 } else { 0.08 }))?;
                    }
                    c.glyph(e.sign().unwrap_or(' '), 16.0, rect(r.left, r.top + 5.0, r.right - r.left, 22.0), ink(e, on))?;
                    c.line(&e.name, 10.0, 400, Align::Center, rect(r.left + 1.0, r.top + 27.0, r.right - r.left - 2.0, 16.0), ink(e, on))?;
                }
                if !self.top.is_empty() && !self.rows.is_empty() {
                    c.pill(rect(body.left + EDGE + 4.0, body.top + EDGE + TOP - 5.0, self.wide - 2.0 * EDGE - 8.0, 1.0), 0.0, skin.mark(0.08))?;
                }
                let from = AIR + EDGE + self.head();
                for (i, _) in &self.rows {
                    let (r, e) = (self.place(*i), &self.sheet.all[*i]);
                    if r.top < from - 1.0 || r.bottom > from + self.room + 1.0 {
                        continue;
                    }
                    if e.line {
                        c.pill(rect(r.left + 4.0, (r.top + LINE / 2.0).floor(), r.right - r.left - 8.0, 1.0), 0.0, skin.mark(0.08))?;
                        continue;
                    }
                    let on = self.over == Some(*i) || self.out == Some(*i);
                    if on && !e.off {
                        c.pill(r, 8.0, skin.mark(if pressed && self.over == Some(*i) { 0.13 } else { 0.08 }))?;
                    }
                    let ink = ink(e, on);
                    let place = rect(r.left + 11.0, r.top + (ROW - 16.0) / 2.0, 16.0, 16.0);
                    match (&self.pictures[*i], e.sign()) {
                        _ if e.ticked => c.glyph('\u{E73E}', 13.0, rect(r.left + 9.0, r.top, 20.0, ROW), ink)?,
                        (_, Some(s)) => c.glyph(s, 14.0, rect(r.left + 9.0, r.top, 20.0, ROW), ink)?,
                        (Some(b), None) => c.show(b, place, if e.off { 0.4 } else { 1.0 }),
                        _ => {}
                    }
                    let keys = if e.keys.is_empty() { 0.0 } else { e.keys.chars().count() as f32 * 7.0 + 8.0 };
                    let room = r.right - r.left - 38.0 - keys - if e.sub != 0 { 24.0 } else { 10.0 };
                    c.line(&e.name, 13.0, if e.main { 600 } else { 400 }, Align::Left, rect(r.left + 38.0, r.top, room, ROW), ink)?;
                    if keys > 0.0 {
                        c.line(&e.keys, 12.0, 400, Align::Right, rect(r.right - keys - 10.0, r.top, keys, ROW), skin.ink(0.5))?;
                    }
                    if e.sub != 0 {
                        c.glyph('\u{E76C}', 10.0, rect(r.right - 24.0, r.top, 16.0, ROW), ink)?;
                    }
                }
                // There is more than fits.
                if self.long > self.room + 1.0 {
                    let tall = (self.room * self.room / self.long).max(24.0);
                    let y = from + (self.room - tall) * self.roll / (self.long - self.room);
                    c.pill(rect(body.right - 5.0, y, 3.0, tall), 1.5, skin.mark(0.25))?;
                }
                Ok(())
            })
        })
    }
}

/// Which of our keys went down since the last look.
#[derive(Default)]
struct Keys(HashMap<u16, bool>);

impl Keys {
    fn new_down(&mut self, k: VIRTUAL_KEY) -> bool {
        let now = float::held(k);
        !std::mem::replace(self.0.entry(k.0).or_insert(now), now) && now
    }
}

/// One menu, from the click to the choice. `windows` are kept for the next.
pub fn session(windows: &mut Vec<HWND>, off: impl Fn() -> bool) -> Result<()> {
    let Some(mut first) = SHEETS.with_borrow_mut(|s| {
        let i = s.iter().rposition(|s| s.which == 0)?;
        let one = s.swap_remove(i);
        s.clear();
        Some(one)
    }) else { return Ok(()) };
    let over = Sheet { all: Vec::new(), ..Sheet { window: first.window, token: first.token, which: 0, at: first.at, all: Vec::new() } };
    // Files that can be deleted, and not the empty part of a folder.
    if first.all.iter().any(|e| e.verb == "delete" && !e.off) {
        first.all.push(Entry { line: true, ..Default::default() });
        let more: &[(u32, &str, char)] = &[(CONVERT, "Convert to", '\u{E895}'), (RENAME, "Rename with a pattern", '\u{E8AC}'), (PHONE, "Send to phone", '\u{E8EA}'), (SHELF, "Put on the shelf", '\u{E7B8}')];
        let more = more.iter().filter(|m| MORE.load(SeqCst) && (m.0 != SHELF || crate::shelf::on())).chain(&[(WHO, "Who is using this?", '\u{E9D9}')]);
        first.all.extend(more.map(|m| Entry { id: m.0, name: m.1.into(), sign: Some(m.2), ..Default::default() }));
    }
    let done = play(windows, first, off);
    for h in windows.iter() {
        float::show(*h, false);
    }
    match &done {
        Ok(Some(id @ SHELF..=WHO)) => {
            tell(&over, 4, 0);
            match *id {
                CONVERT => crate::convert::ask(),
                RENAME => crate::rename::ask(),
                PHONE => crate::phone::ask(),
                SHELF => crate::shelf::ask(),
                _ => crate::who::ask(),
            }
        }
        Ok(Some(id)) => tell(&over, 2, *id),
        _ => tell(&over, 4, 0),
    }
    done.map(drop)
}

fn play(windows: &mut Vec<HWND>, first: Sheet, off: impl Fn() -> bool) -> Result<Option<u32>> {
    while windows.len() < DEEP {
        windows.push(float::window(w!("RustPaper file menu"), false)?);
    }
    if first.all.is_empty() {
        return Ok(None);
    }
    let front = platform::front();
    let mut levels = vec![Level::new(windows[0], first, None)?];
    let (mut chosen, mut closing, mut last, mut free) = (None, false, Instant::now(), false);
    let mut was = platform::cursor().unwrap_or_default();
    // The menu that was asked for, from which level and entry, and since when
    // the mouse is on an entry.
    let mut asked: Option<(usize, usize)> = None;
    let mut rests = Instant::now();
    let mut keys = Keys::default();
    loop {
        let (mut up, mut wheel) = (false, 0);
        for t in float::touches() {
            match t {
                Touch::Up(..) => up = true,
                Touch::Wheel(n) => wheel += n,
                _ => {}
            }
        }
        let at = platform::cursor().unwrap_or_default();
        let here = levels.iter().rposition(|l| l.holds(at));
        if at != was || wheel != 0 {
            was = at;
            if let Some(n) = here {
                let l = &mut levels[n];
                if wheel != 0 && l.long > l.room {
                    l.roll = (l.roll - wheel as f32 * 3.0 * ROW).clamp(0.0, l.long - l.room);
                    l.stale = true;
                }
                let over = l.at(at);
                if over != l.over {
                    (l.over, l.stale, rests) = (over, true, Instant::now());
                }
            }
            for (_, l) in levels.iter_mut().enumerate().filter(|(n, l)| Some(*n) != here && l.over.is_some()) {
                (l.over, l.stale) = (None, true);
            }
        }
        // By keys, while the mouse rests.
        let mut open = false;
        let n = levels.len() - 1;
        for (k, by) in [(VK_DOWN, 1), (VK_UP, -1)] {
            if keys.new_down(k) {
                levels[n].step(by);
            }
        }
        let enter = keys.new_down(VK_RETURN);
        if keys.new_down(VK_RIGHT) || enter {
            open = levels[n].over.is_some_and(|i| levels[n].sheet.all[i].sub != 0);
        }
        if keys.new_down(VK_LEFT) && n > 0 {
            float::show(levels[n].hwnd, false);
            levels.pop();
            let l = &mut levels[n - 1];
            (l.over, l.out, l.stale) = (l.out, None, true);
            rests = Instant::now() + Duration::from_secs(3600);
        }
        let n = levels.len() - 1;
        let focus = here.unwrap_or(n);
        // A menu comes out where the mouse rests, or at once with a click.
        let level = if open { n } else { focus };
        let l = &levels[level];
        let e = l.over.map(|i| (i, &l.sheet.all[i]));
        if let Some((i, e)) = e {
            let ready = open || up && here.is_some() || here.is_some() && rests.elapsed() > Duration::from_millis(130);
            if ready && !closing && l.out != Some(i) && asked != Some((level, i)) {
                if e.sub != 0 && !e.off && level + 1 < DEEP {
                    tell(&l.sheet, 3, e.sub);
                    asked = Some((level, i));
                } else {
                    asked = None;
                }
                // What was out here belongs to another entry.
                for l in levels.drain(level + 1..) {
                    float::show(l.hwnd, false);
                }
                (levels[level].out, levels[level].stale) = (None, true);
            }
        }
        let came: Vec<Sheet> = SHEETS.with_borrow_mut(|s| s.extract_if(.., |s| s.which != 0).collect());
        for s in came {
            let Some((level, i)) = asked.filter(|(l, i)| levels.get(*l).is_some_and(|l| l.sheet.token == s.token && l.sheet.all[*i].sub == s.which)) else { continue };
            asked = None;
            if s.all.is_empty() {
                continue;
            }
            let beside = levels[level].on_screen(levels[level].place(i));
            let mut new = Level::new(windows[level + 1], s, Some(beside))?;
            if here.is_none() {
                new.step(1);
            }
            (levels[level].out, levels[level].stale) = (Some(i), true);
            levels.truncate(level + 1);
            levels.push(new);
        }
        if up || enter {
            let from = if enter { levels.len() - 1 } else { focus };
            let l = &levels[from];
            if let Some(e) = l.over.map(|i| &l.sheet.all[i]).filter(|e| !e.off && e.sub == 0 && (enter || here.is_some())) {
                chosen = Some(e.id);
                closing = true;
            }
        }
        let down = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].into_iter().any(float::held);
        if float::held(VK_ESCAPE) || down && free && here.is_none() || waiting() || platform::front() != front || off() || crate::ui::away() {
            closing = true;
        }
        free |= !down;
        let now = Instant::now();
        let took = now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03);
        let pressed = float::held(VK_LBUTTON);
        let mut still = true;
        for l in &mut levels {
            if closing {
                l.seen.to = 0.0;
            }
            if l.stale || pressed || !l.seen.still() || up {
                l.seen.step(took);
                l.draw(pressed)?;
                l.stale = false;
                if !unsafe { IsWindowVisible(l.hwnd) }.as_bool() {
                    float::show(l.hwnd, true);
                }
            }
            still &= l.seen.still();
        }
        // What was chosen happens at once; nobody waits for the fading.
        if closing && (chosen.is_some() || waiting() || levels.iter().all(|l| l.seen.at < 0.04)) {
            return Ok(chosen);
        }
        if still {
            platform::rest(12);
            last = Instant::now();
        } else {
            let _ = unsafe { DwmFlush() };
        }
    }
}

/// Make the first menu quick as well.
pub fn warm() -> Result<()> {
    paint::device().context("no graphics device").map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(all: &[(u32, u32, u32, (u32, u32), &str, &str)]) -> Vec<u8> {
        let mut b: Vec<u8> = [7u32, 0, 100, -50i32 as u32].iter().flat_map(|v| v.to_le_bytes()).collect();
        for (id, kind, sub, (w, h), name, verb) in all {
            b.extend([*id, *kind, *sub, *w, *h].iter().flat_map(|v| v.to_le_bytes()));
            for t in [name, verb] {
                b.extend((t.len() as u32).to_le_bytes());
                b.extend(t.as_bytes());
            }
            b.extend(vec![9u8; (w * h * 4) as usize]);
        }
        b
    }

    #[test]
    fn reads_what_explorer_sends_and_nothing_broken() {
        let b = bytes(&[
            (0, 1, 0, (0, 0), "", ""), (1, 8, 0, (0, 0), "&Open", "open"), (0, 1, 0, (0, 0), "", ""), (0, 1, 0, (0, 0), "", ""),
            (2, 2, 0, (16, 16), "Rock && Roll\tCtrl+R", ""), (3, 0, 1, (0, 0), "Send to", ""), (0, 1, 0, (0, 0), "", ""),
        ]);
        let s = read(5, &b).unwrap();
        assert_eq!((s.token, s.at, s.all.len()), (7, (100, -50), 4));
        assert_eq!((s.all[0].name.as_str(), s.all[0].main, s.all[1].line), ("Open", true, true));
        assert_eq!((s.all[2].name.as_str(), s.all[2].keys.as_str(), s.all[2].off), ("Rock & Roll", "Ctrl+R", true));
        assert!(s.all[2].picture.is_some() && s.all[3].sub == 1);
        // Cut off anywhere, it is refused or shorter, but never a crash.
        for n in 0..b.len() {
            let _ = read(5, &b[..n]);
        }
        assert!(read(5, &bytes(&[(1, 0, 0, (4000, 4000), "x", "")])[..60]).is_none());
        assert!(read(5, &[255; 64]).is_none());
    }

    #[test]
    fn signs_stand_on_top_and_leave_no_double_lines() {
        let e = |verb: &str| Entry { verb: verb.into(), name: verb.into(), ..Default::default() };
        let line = || Entry { line: true, ..Default::default() };
        let all = [e("open"), line(), e("cut"), e("copy"), line(), e("delete"), e("link"), line(), e("properties")];
        let (top, rows, long) = arrange(&all, true);
        assert_eq!(top, [2, 3, 5, 8]);
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1, 6]);
        assert_eq!(long, 2.0 * ROW + LINE);
        // Below another menu everything stays in its row.
        assert_eq!(arrange(&all, false).0.len(), 0);
    }

    /// A right click on a real folder, `RP_FOLDER=window x y` within its list.
    /// Keeps a picture of the menu, and of one that comes out of it.
    #[test]
    #[ignore]
    fn opens_in_a_folder() {
        let Ok(all) = std::env::var("RP_FOLDER") else { return };
        let n: Vec<isize> = all.split(' ').map(|v| v.parse().unwrap()).collect();
        unsafe extern "system" fn list(h: HWND, out: LPARAM) -> BOOL {
            let inside = class_name(h) == "DirectUIHWND" && unsafe { GetParent(h) }.is_ok_and(|p| class_name(p) == "SHELLDLL_DefView");
            if inside && unsafe { IsWindowVisible(h) }.as_bool() {
                unsafe { *(out.0 as *mut HWND) = h };
            }
            true.into()
        }
        theme::wear();
        let mut h = HWND::default();
        let _ = unsafe { EnumChildWindows(Some(HWND(n[0] as _)), Some(list), LPARAM(&mut h as *mut _ as isize)) };
        println!("list {h:?} thread {}", unsafe { GetWindowThreadProcessId(h, None) });
        let wish = |files| crate::menu::configure(&crate::config::Menu { files, ..Default::default() });
        wish(true);
        std::thread::sleep(Duration::from_millis(1200));
        println!("problem {:?}", crate::menu::problem());
        let at = LPARAM(n[2] << 16 | n[1]);
        if std::env::var("RP_REAL").is_ok() {
            let mut p = POINT { x: n[1] as i32, y: n[2] as i32 };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(h, &mut p);
                let _ = SetCursorPos(p.x, p.y);
                std::thread::sleep(Duration::from_millis(150));
                if WindowFromPoint(p) != h {
                    return println!("another window is there");
                }
                mouse_event(MOUSEEVENTF_RIGHTDOWN, 0, 0, 0, 0);
                std::thread::sleep(Duration::from_millis(60));
                mouse_event(MOUSEEVENTF_RIGHTUP, 0, 0, 0, 0);
            }
        } else { unsafe {
            let _ = PostMessageW(Some(h), WM_RBUTTONDOWN, WPARAM(2), at);
            std::thread::sleep(Duration::from_millis(60));
            let _ = PostMessageW(Some(h), WM_RBUTTONUP, WPARAM(0), at);
        } }
        let began = Instant::now();
        let ours = || unsafe { FindWindowW(w!("RustPaperFloat"), w!("RustPaper file menu")) }.ok().filter(|h| unsafe { IsWindowVisible(*h) }.as_bool());
        while ours().is_none() && began.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("there {:?} after {:?}", ours(), began.elapsed());
        std::thread::sleep(Duration::from_millis(400));
        if let Some(m) = ours() {
            let mut r = RECT::default();
            let _ = unsafe { GetWindowRect(m, &mut r) };
            let mut px = crate::snip::copy(r.into()).unwrap();
            px.chunks_exact_mut(4).for_each(|p| (p.swap(0, 2), p[3] = 255).1);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            image::RgbaImage::from_raw((r.right - r.left) as u32, (r.bottom - r.top) as u32, px).unwrap().save(dir.join("menu-files.png")).unwrap();
        }
        wish(false);
        std::thread::sleep(Duration::from_millis(500));
        assert!(ours().is_none());
    }
}
