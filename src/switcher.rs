//! Alt+Tab: live pictures of all windows in one panel. A short tap switches
//! at once without showing anything.
//!
//! The keys come from `tap.rs`. The compositor draws the pictures of the
//! windows; here only the panel behind them is drawn, while something moves.

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, *}, Direct3D11::ID3D11Device, DirectComposition::*, Dwm::*, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Accessibility::*, Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, Interface, PCWSTR, w};
use windows_numerics::Matrix3x2;

use crate::{
    config::{self, Cards}, genie, guard,
    glass::{Dwm, Picture, unseen},
    icons::{self, Icon},
    island::Spring,
    paint::{self, Align, Layer, faded, rect},
    platform::{self, class_name},
    popup::inside,
    tap, theme,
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

/// Only shown when the keys are held longer than this, and only made ready
/// when they are held longer than that.
const TAP: Duration = Duration::from_millis(55);
const EARLY: Duration = Duration::from_millis(12);
/// Memory and driver go cold when this was not used for a while.
const COLD: Duration = Duration::from_secs(5);
/// Sizes of icons: beside a name, and in place of a picture.
const SMALL: i32 = 32;
const LARGE: i32 = 96;

/// One round is from the first Tab until the keys are let go. Each has a
/// number, so that what belongs to one never ends up in the next.
struct Keys {
    last: u32,
    /// The one going on, or 0.
    round: u32,
    /// The one whose panel is on the screen.
    seen: u32,
    words: Vec<(u32, Word)>,
}
static KEYS: Mutex<Keys> = Mutex::new(Keys { last: 0, round: 0, seen: 0, words: Vec::new() });
/// Switches without a panel, on a thread that never does anything else.
static HAND: Mutex<Option<Sender<Vec<Word>>>> = Mutex::new(None);
/// Where that went last, as Windows is late to tell.
static WENT: Mutex<Option<(isize, Instant)>> = Mutex::new(None);
/// Alt went down, so Tab may follow.
static SOON: AtomicBool = AtomicBool::new(false);
static CONFIG: Mutex<Option<config::Switcher>> = Mutex::new(None);
/// The program behind a window, by its handle, and the icons of programs by size.
type Icons = (HashMap<isize, String>, HashMap<(String, i32), Icon>);
static ICONS: LazyLock<Mutex<Icons>> = LazyLock::new(Default::default);
/// A window, and the size of the icon it needs.
type Ask = Vec<(isize, i32)>;

/// Finds icons, which can take a while, and wakes the panel for each.
fn reader(asked: Receiver<Ask>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(windows) = asked.recv() {
        // Handles are used again for other windows.
        ICONS.lock().unwrap().0.retain(|h, _| unsafe { IsWindow(Some(HWND(*h as _))) }.as_bool());
        for (h, size) in windows {
            let known = ICONS.lock().unwrap().0.get(&h).cloned();
            let Some(source) = known.or_else(|| icons::source(HWND(h as _)).map(|s| if icons::hosts(&s) { format!("{s}#{h}") } else { s })) else { continue };
            let key = (source.clone(), size);
            let there = ICONS.lock().unwrap().1.contains_key(&key);
            if !there {
                let file = source.split('#').next().unwrap_or(&source);
                let own = if file == source { None } else { icons::of_window(HWND(h as _)) };
                let Some(icon) = own.or_else(|| icons::load(file, size).ok()) else { continue };
                ICONS.lock().unwrap().1.insert(key, icon);
            }
            let new = ICONS.lock().unwrap().0.insert(h, source).is_none();
            if new || !there {
                wake();
            }
        }
    }
}

static THREAD: AtomicU32 = AtomicU32::new(0);

/// A message and not an event: only those also let the thread notice hooks
/// while it sleeps, see `platform::rest`.
fn wake() {
    unsafe {
        let _ = PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// Icons look different now.
pub fn fresh() {
    ICONS.lock().unwrap().1.clear();
}

pub fn configure(c: &config::Switcher) {
    static START: Once = Once::new();
    *CONFIG.lock().unwrap() = Some(c.clone());
    if c.on {
        START.call_once(|| {
            // Until it is ready again, Alt+Tab is Windows' own.
            platform::keep("switcher", run, || tap::alive(tap::Part::Tab, false));
        });
    }
}

pub fn open() -> bool {
    KEYS.lock().unwrap().round != 0
}

pub fn begin(backwards: bool) {
    let mut k = KEYS.lock().unwrap();
    k.last += 1;
    k.round = k.last;
    let round = k.round;
    k.words.push((round, if backwards { Word::Previous } else { Word::Next }));
    drop(k);
    wake();
}

/// Called with every key while a round goes on, so nothing here may wait.
pub fn tell(word: Word) {
    let mut k = KEYS.lock().unwrap();
    let round = k.round;
    if round == 0 {
        return;
    }
    if matches!(word, Word::Take | Word::Close) {
        k.round = 0;
        if k.seen != round {
            let said: Vec<Word> = k.words.iter().filter(|w| w.0 == round).map(|w| w.1).collect();
            // Not those of a panel that is just closing.
            k.words.retain(|w| w.0 != round);
            drop(k);
            if word == Word::Take
                && let Some(h) = &*HAND.lock().unwrap()
            {
                let _ = h.send(said);
            }
            return wake();
        }
    }
    k.words.push((round, word));
    drop(k);
    wake();
}

/// Alt went down: be ready for Tab.
pub fn soon() {
    SOON.store(true, SeqCst);
    wake();
}

/// This round is over.
fn over(round: u32) {
    let mut k = KEYS.lock().unwrap();
    if k.round == round {
        k.round = 0;
    }
    k.words.retain(|w| w.0 > round);
}

/// End a round before its panel shows; false if somebody else did.
fn claim(round: u32) -> bool {
    let mut k = KEYS.lock().unwrap();
    k.round == round && std::mem::take(&mut k.round) != 0
}

/// All windows, and which of them is in use: -1 for none, as on the desktop.
fn lineup() -> (Vec<HWND>, i64) {
    let went = WENT.lock().unwrap().filter(|w| w.1.elapsed() < Duration::from_millis(400)).map(|w| w.0);
    let front = platform::front();
    if went.is_none() {
        used(front);
    }
    let all = windows();
    let Some(first) = all.first().copied() else { return (all, -1) };
    if went == Some(first.0 as isize) || belongs(front, first) {
        return (all, 0);
    }
    // An overlay or the dock may be in front; what one sees below it counts.
    let desktop = front.is_invalid() || matches!(class_name(front).as_str(), "Progman" | "WorkerW");
    let at = if desktop || unsafe { IsIconic(first) }.as_bool() { -1 } else { 0 };
    (all, at)
}

fn step(at: i64, count: i64, word: Word) -> i64 {
    match word {
        Word::Next => (at + 1) % count,
        Word::Previous if at < 0 => count - 1,
        Word::Previous => (at + count - 1) % count,
        _ => at,
    }
}

/// Where a tap goes that said this.
fn pick(said: &[Word]) -> Option<HWND> {
    let (all, at) = lineup();
    if all.is_empty() {
        return None;
    }
    let at = said.iter().fold(at, |at, w| step(at, all.len() as i64, *w));
    all.get(at.max(0) as usize).copied()
}

fn hand(taps: Receiver<Vec<Word>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
    while let Ok(said) = taps.recv() {
        let began = Instant::now();
        if let Some(h) = pick(&said) {
            go(h);
            log::debug!("switcher: tap to {} after {:?}", class_name(h), began.elapsed());
        }
    }
}

fn go(h: HWND) {
    *WENT.lock().unwrap() = Some((h.0 as isize, Instant::now()));
    used(h);
    tap::activate(h);
}

/// Windows by when they were last in use, the newest first.
static RECENT: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Note that a window is in use, and what it belongs to: a dialog has no card
/// of its own.
fn used(window: HWND) {
    let mut chain = vec![];
    let mut next = Some(window);
    while let Some(h) = next.filter(|h| !h.is_invalid() && chain.len() < 8) {
        chain.push(h.0 as isize);
        next = unsafe { GetWindow(h, GW_OWNER) }.ok();
    }
    let mut r = RECENT.lock().unwrap();
    r.retain(|h| !chain.contains(h));
    r.splice(0..0, chain);
    r.truncate(300);
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    used(hwnd);
}

/// The last used first. `there` comes from front to back, `true` for what is
/// minimized or always on top: its place there says nothing, so it goes last
/// unless it is known when it was used.
fn order(there: &[(isize, bool)], recent: &[isize]) -> Vec<isize> {
    let mut all = there.to_vec();
    all.sort_by_key(|(h, odd)| (recent.iter().position(|r| r == h).unwrap_or(usize::MAX), *odd));
    all.into_iter().map(|a| a.0).collect()
}

/// Windows one can switch to, the last used first.
fn windows() -> Vec<HWND> {
    let all: Vec<(isize, bool)> = shown().into_iter().map(|h| (h.0 as isize, unsafe { odd(h) })).collect();
    let sorted = order(&all, &RECENT.lock().unwrap());
    sorted.into_iter().map(|h| HWND(h as _)).collect()
}

/// Its place among other windows says nothing about when it was used.
unsafe fn odd(h: HWND) -> bool {
    unsafe { IsIconic(h).as_bool() || GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Every window with a place on the taskbar, from front to back.
pub fn shown() -> Vec<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        unsafe {
            // Asking for the length would wait for our own windows to answer.
            if !IsWindowVisible(hwnd).as_bool() || InternalGetWindowText(hwnd, &mut [0; 4]) == 0 {
                return true.into();
            }
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
            // Some programs hide the window that owns the one people see.
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid() && IsWindowVisible(o).as_bool());
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            let wanted = cloaked == 0
                && !crate::spaces::away(hwnd)
                && !ex.contains(WS_EX_TOOLWINDOW)
                && (ex.contains(WS_EX_APPWINDOW) || !owned && !ex.contains(WS_EX_NOACTIVATE))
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
    all
}

/// Always the main monitor, wherever the window in use is. Only tests may show
/// it elsewhere, beside the window they brought.
fn screen(front: HWND) -> HMONITOR {
    unsafe {
        if cfg!(test) || platform::tested() {
            return MonitorFromWindow(front, MONITOR_DEFAULTTOPRIMARY);
        }
        MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
    }
}

/// The part of a window's picture that people see, without the invisible
/// border. None if there is no picture.
pub fn view(on: HWND, window: HWND) -> Option<RECT> {
    unsafe {
        if !IsIconic(window).as_bool() {
            let p = genie::place(window)?;
            let (x, y) = (p.seen.left - p.all.left, p.seen.top - p.all.top);
            return Some(RECT { left: x, top: y, right: x + p.seen.right - p.seen.left, bottom: y + p.seen.bottom - p.seen.top });
        }
        // Windows keeps the last picture, but only this tells its size.
        let id = DwmRegisterThumbnail(on, window).ok()?;
        let size = DwmQueryThumbnailSourceSize(id);
        let _ = DwmUnregisterThumbnail(id);
        let size = size.ok()?;
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(window, &mut p).ok()?;
        let n = p.rcNormalPosition;
        let filled = p.flags.contains(WPF_RESTORETOMAXIMIZED).then(|| {
            let dpi = GetDpiForWindow(window);
            GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        });
        last_view((size.cx, size.cy), (n.right - n.left, n.bottom - n.top), filled)
    }
}

/// The same for a minimized window, from the size of its picture and its size
/// when it is back, or the border it has when it comes back maximized.
fn last_view((w, h): (i32, i32), normal: (i32, i32), filled: Option<i32>) -> Option<RECT> {
    let (x, y) = match filled {
        Some(border) => (border, border),
        None => (Some((normal.0 - w) / 2).filter(|b| (0..=40).contains(b)).unwrap_or(0), 0),
    };
    // Of a window that was never seen, Windows makes up a small picture.
    let shape = |(w, h): (i32, i32)| w as f32 / h.max(1) as f32;
    let like = (shape((w, h)) / shape(normal) - 1.0).abs() < 0.12 && w * 5 > normal.0 * 2;
    (w > 40 && h > 40 && if filled.is_some() { w > 300 } else { like }).then_some(RECT { left: x, top: y, right: x + w, bottom: y + h })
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

/// All of one shape, in as many columns as look best.
fn grid(count: usize, room: (f32, f32), size: f32) -> (Vec<Card>, (f32, f32)) {
    let mut wide = 300.0 * size;
    loop {
        let (w, h) = (wide + 2.0 * PAD, wide * 0.62 + NAME + 2.0 * PAD);
        let fit = (((room.0 - 2.0 * EDGE) / w) as usize).max(1);
        // Wider than tall, like the screen.
        let across = (1..=fit).find(|a| *a as f32 * w >= count.div_ceil(*a) as f32 * h * 1.5).unwrap_or(fit).min(count.max(1));
        let rows = count.div_ceil(across);
        if rows as f32 * h + 2.0 * EDGE > room.1 && wide > 70.0 {
            wide *= 0.9;
            continue;
        }
        let cards = (0..count).map(|i| [EDGE + (i % across) as f32 * w, EDGE + (i / across) as f32 * h, w, h]).collect();
        return (cards, (across as f32 * w + 2.0 * EDGE, rows as f32 * h + 2.0 * EDGE));
    }
}

/// A line for each.
fn list(count: usize, room: (f32, f32), size: f32) -> (Vec<Card>, (f32, f32)) {
    let wide = (440.0 * size).clamp(300.0, room.0);
    let tall = (46.0f32).min((room.1 - 2.0 * EDGE) / count.max(1) as f32);
    let cards = (0..count).map(|i| [EDGE, EDGE + i as f32 * tall, wide - 2.0 * EDGE, tall]).collect();
    (cards, (wide, count as f32 * tall + 2.0 * EDGE))
}

// ---- In space

type M4 = [[f32; 4]; 4];

fn times(a: M4, b: M4) -> M4 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|i| a[r][i] * b[i][c]).sum()))
}

fn moved(x: f32, y: f32, z: f32) -> M4 {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, y, z, 1.0]]
}

/// Around its upright middle, by an angle.
fn turned(a: f32) -> M4 {
    let (s, c) = a.sin_cos();
    [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Where a window stands, `p` places behind the chosen one: across, down, away
/// (all in widths of a window), how far it is turned, and how clear it is.
fn stand(style: Cards, p: f32) -> ([f32; 3], f32, f32) {
    match style {
        Cards::Stack if p < 0.0 => ([-0.35 * p, 0.12 * -p, 0.5 * -p], 0.32, (1.0 + p * 1.6).clamp(0.0, 1.0)),
        Cards::Stack => ([-0.17 * p, -0.085 * p, -0.34 * p], 0.32, (7.0 - p).clamp(0.0, 1.0)),
        _ => {
            let near = p.clamp(-1.0, 1.0);
            ([near * 0.62 + (p - near) * 0.24, 0.0, -0.42 * near.abs()], -near * 1.05, (6.0 - p.abs()).clamp(0.0, 1.0))
        }
    }
}

/// From the corner of a picture of `w` by `h` to the screen.
fn lens(style: Cards, p: f32, (w, h): (f32, f32), unit: f32, (mx, my): (f32, f32)) -> (M4, f32) {
    let ([x, y, z], angle, clear) = stand(style, p);
    let far = unit * 2.6;
    let eye = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, -1.0 / far], [0.0, 0.0, 0.0, 1.0]];
    let all = [turned(angle), moved(x * unit, y * unit, z * unit), eye, moved(mx, my, 0.0)];
    (all.into_iter().fold(moved(-w / 2.0, -h / 2.0, 0.0), times), clear)
}

/// Where a point of the picture is seen.
fn seen_at(m: &M4, x: f32, y: f32) -> (f32, f32) {
    let v: [f32; 4] = std::array::from_fn(|c| x * m[0][c] + y * m[1][c] + m[3][c]);
    (v[0] / v[3], v[1] / v[3])
}

/// The chosen one is `i`, with `spot` on the way there: how many places behind
/// it is. In the stack the last follows the first.
fn behind(style: Cards, i: usize, spot: f32, count: usize) -> f32 {
    let p = i as f32 - spot;
    if style != Cards::Stack {
        return p;
    }
    let p = p.rem_euclid(count as f32);
    if p > count as f32 - 1.0 && count > 1 { p - count as f32 } else { p }
}

/// One of them, in space.
struct Plate {
    holder: IDCompositionVisual2,
    size: (f32, f32),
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
    /// Without one its icon is shown large.
    picture: Option<Vec<Picture>>,
    /// Only a name in a list.
    plain: bool,
}

impl Item {
    fn size(&self) -> i32 {
        if self.picture.is_some() || self.plain { SMALL } else { LARGE }
    }

    /// Where its icon goes on a card: left, top and size.
    fn place(&self, [x, y, w, h]: Card) -> (f32, f32, f32) {
        if self.plain {
            let size = 24f32.min(h * 0.6);
            return (x + 12.0, y + (h - size) / 2.0, size);
        }
        if self.picture.is_some() {
            return (x + PAD + 2.0, y + PAD + 6.0, 18.0);
        }
        let (bw, bh) = (w - 2.0 * PAD, h - NAME - 2.0 * PAD);
        let size = 64f32.min(bw * 0.6).min(bh * 0.6);
        (x + PAD + (bw - size) / 2.0, y + PAD + NAME + (bh - size) / 2.0, size)
    }
}

struct Shown {
    // Dropped in this order: what outlives the layer crashes.
    /// Names and icons, which only change when an icon arrives.
    names: Option<ID2D1CommandList>,
    items: Vec<Item>,
    /// What it took the place of, until that is off the screen.
    gone: Vec<Item>,
    layer: Layer,
    cards: Vec<Card>,
    scale: f32,
    size: (i32, i32),
    /// Where the light around the chosen card is.
    ring: [Spring; 4],
    seen: Spring,
    /// The card under the mouse, and whether it is on the cross.
    over: Option<(usize, bool)>,
    style: Cards,
    /// For styles in space: each window, how wide they are, which one is in
    /// the middle, and the order they lie in now.
    plates: Vec<Option<Plate>>,
    unit: f32,
    spot: Spring,
    order: Vec<usize>,
}

/// Closes the window of a card.
fn cross([x, y, w, _]: Card) -> D2D_RECT_F {
    rect(x + w - PAD - 24.0, y + PAD + 3.0, 24.0, 24.0)
}

thread_local! {
    /// Where the mouse clicked since this was last looked at. It only ever
    /// takes a window; the keys alone move the light.
    static CLICK: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
    /// Where it is, for the crosses only.
    static MOUSE: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
}

pub fn title(h: HWND) -> String {
    let mut text = [0u16; 200];
    // Asks Windows, not the program, which may hang.
    let n = unsafe { InternalGetWindowText(h, &mut text) };
    String::from_utf16_lossy(&text[..n.max(0) as usize])
}

impl Shown {
    /// `old` is what it takes the place of while the panel is open.
    fn new(
        device: ID3D11Device, hwnd: HWND, windows: &[HWND], monitor: HMONITOR, chosen: usize, config: &config::Switcher, old: Option<Shown>,
    ) -> Result<Self> {
        // Right after signing in there may be none.
        anyhow::ensure!(chosen < windows.len(), "no windows");
        unsafe {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let m = info.rcMonitor;
            let (mut dpi, mut other) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other);
            let scale = dpi as f32 / 96.0;
            let views: Vec<Option<RECT>> = windows.iter().map(|h| view(hwnd, *h)).collect();
            let shape = |v: &Option<RECT>| v.map_or(1.5, |r| (r.right - r.left) as f32 / (r.bottom - r.top).max(1) as f32);
            let shapes: Vec<f32> = views.iter().map(shape).collect();
            let room = ((m.right - m.left) as f32 / scale * 0.94, (m.bottom - m.top) as f32 / scale * 0.92);
            let (style, much) = (config.style, config.size.clamp(50, 200) as f32 / 100.0);
            let (cards, (w, h)) = match style {
                Cards::Panel => arrange(&shapes, room, much),
                Cards::Grid => grid(windows.len(), room, much),
                Cards::List => list(windows.len(), room, much),
                Cards::Flow | Cards::Stack => {
                    let (w, h) = ((m.right - m.left) as f32 / scale, (m.bottom - m.top) as f32 / scale);
                    (vec![[0.0, 0.0, w, h]; windows.len()], (w, h))
                }
            };
            let size = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
            let at = ((m.left + m.right - size.0) / 2, (m.top + m.bottom - size.1) / 2);
            SetWindowPos(hwnd, Some(HWND_TOPMOST), at.0, at.1, size.0, size.1, SWP_NOACTIVATE)?;

            // Keeping the layer means no moment without any contents.
            let (layer, seen, gone) = match old.filter(|o| !o.layer.canvas.lost()) {
                Some(mut o) => {
                    o.layer.root.RemoveAllVisuals()?;
                    o.layer.root.AddVisual(&o.layer.back, true, None)?;
                    o.layer.resize((size.0 as u32, size.1 as u32))?;
                    (o.layer, o.seen, o.items)
                }
                None => (Layer::new(device, hwnd, (size.0 as u32, size.1 as u32), scale)?, Spring { to: 1.0, ..Spring::new(0.0) }, vec![]),
            };
            let dev = &layer.dev;
            let make3: IDCompositionDevice3 = dev.cast()?;
            let dwm = Dwm::get()?;

            let mut items = Vec::new();
            let mut plates = Vec::new();
            let unit = (w * 0.42).min(h * 0.95) * (0.7 + 0.3 * much).min(1.15) * scale;
            for ((window, from), [x, y, w, h]) in windows.iter().zip(views).zip(&cards) {
                if style.deep() {
                    let plate = from.and_then(|from| {
                        let (wide, tall) = ((from.right - from.left) as f32, (from.bottom - from.top) as f32);
                        let k = (unit / wide).min(unit * 0.66 / tall);
                        let size = ((wide * k).round(), (tall * k).round());
                        let (live, small) = dwm.small(hwnd, *window, from, (size.0 as i32, size.1 as i32), dev).ok()?;
                        let holder = dev.CreateVisual().ok()?;
                        let clip = make3.CreateRectangleClip().ok()?;
                        round(&clip, size.0, size.1, 10.0 * scale).ok()?;
                        holder.SetClip(&clip).ok()?;
                        holder.AddVisual(&small, true, None).ok()?;
                        Some((live, Plate { holder, size }))
                    });
                    let (picture, plate) = plate.unzip();
                    plates.push(plate);
                    items.push(Item { window: window.0 as isize, title: title(*window), icon: None, picture, plain: false });
                    continue;
                }
                if style == Cards::List {
                    items.push(Item { window: window.0 as isize, title: title(*window), icon: None, picture: None, plain: true });
                    continue;
                }
                let picture = from.and_then(|from| {
                    let (wide, tall) = ((from.right - from.left) as f32, (from.bottom - from.top) as f32);
                    let (bw, bh) = ((w - 2.0 * PAD) * scale, (h - NAME - 2.0 * PAD) * scale);
                    let k = (bw / wide).min(bh / tall);
                    let (left, top) = ((x + PAD) * scale + (bw - wide * k) / 2.0, (y + PAD + NAME) * scale + (bh - tall * k) / 2.0);
                    // In the size it is seen at, and on whole pixels: shrunk
                    // afterwards it would lose most of what is in it.
                    let (wide, tall) = ((wide * k).round(), (tall * k).round());
                    let (live, small) = dwm.small(hwnd, *window, from, (wide as i32, tall as i32), dev).ok()?;
                    let holder = dev.CreateVisual().ok()?;
                    holder.SetTransform2(&Matrix3x2 { M11: 1.0, M22: 1.0, M31: left.round(), M32: top.round(), ..Default::default() }).ok()?;
                    let clip = make3.CreateRectangleClip().ok()?;
                    round(&clip, wide, tall, 8.0 * scale).ok()?;
                    holder.SetClip(&clip).ok()?;

                    holder.AddVisual(&small, true, None).ok()?;
                    layer.root.AddVisual(&holder, true, &layer.back).ok()?;
                    Some(live)
                });
                items.push(Item { window: window.0 as isize, title: title(*window), icon: None, picture, plain: false });
            }
            let ring = cards[chosen].map(Spring::new);
            let spot = Spring::new(chosen as f32);
            Ok(Self { layer, items, cards, scale, size, names: None, ring, seen, gone, over: None, style, plates, unit, spot, order: Vec::new() })
        }
    }

    /// Which icons it needs.
    fn wants(&self) -> Ask {
        self.items.iter().map(|i| (i.window, i.size())).collect()
    }

    /// Take the icons that are there by now. True if one is new.
    fn load_icons(&mut self) -> bool {
        let icons = ICONS.lock().unwrap();
        let mut new = false;
        for (item, card) in self.items.iter_mut().zip(&self.cards).filter(|i| i.0.icon.is_none()) {
            let Some(i) = icons.0.get(&item.window).and_then(|s| icons.1.get(&(s.clone(), item.size()))) else { continue };
            item.icon = self.layer.canvas.picture(&i.px, i.w, i.h).ok();
            if let Some(b) = &item.icon {
                let (x, y, size) = item.place(*card);
                let (kx, ky) = (size / i.w as f32, size / i.h as f32);
                unsafe { b.SetTransform(&Matrix3x2 { M11: kx, M12: 0.0, M21: 0.0, M22: ky, M31: x, M32: y }) };
                new = true;
            }
        }
        if new {
            self.names = None;
        }
        new
    }

    /// Setting text is slow, so it is done once and not for every frame.
    fn record(&self) -> Result<ID2D1CommandList> {
        let c = &self.layer.canvas;
        unsafe {
            let list = c.dc.CreateCommandList()?;
            c.dc.SetTarget(&list);
            c.dc.BeginDraw();
            c.dc.SetTransform(&Matrix3x2::identity());
            let drawn = self.write();
            c.dc.SetTarget(None);
            c.dc.EndDraw(None, None)?;
            drawn?;
            list.Close()?;
            Ok(list)
        }
    }

    fn write(&self) -> Result<()> {
        let c = &self.layer.canvas;
        let skin = theme::skin(SHEET);
        if self.style.deep() {
            return Ok(());
        }
        for (item, card) in self.items.iter().zip(&self.cards) {
            let [x, y, w, h] = *card;
            // The name does not jump when the icon arrives.
            let left = x + PAD + if item.picture.is_some() { 28.0 } else { 4.0 };
            let (left, top, tall) = if item.plain { (x + 48.0, y, h) } else { (left, y + PAD, 30.0) };
            let wide = x + w - PAD - 30.0 - left;
            if item.picture.is_none() && !item.plain {
                c.pill(rect(x + PAD, y + PAD + NAME, w - 2.0 * PAD, h - NAME - 2.0 * PAD), 8.0, skin.mark(0.05))?;
            }
            if let Some(icon) = &item.icon {
                let (x, y, size) = item.place(*card);
                unsafe { c.dc.FillRectangle(&rect(x, y, size, size), icon) };
            }
            if wide > 10.0 {
                c.text(&item.title, 13.0, false, Align::Left, rect(left, top, wide, tall), skin.ink(0.92))?;
            }
        }
        Ok(())
    }

    fn draw(&mut self) -> Result<()> {
        if self.names.is_none() {
            self.names = Some(self.record()?);
        }
        let c = &self.layer.canvas;
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let skin = theme::skin(SHEET);
        c.frame(|| {
            c.pill(rect(0.0, 0.0, w, h), 20.0, faded(skin.base, 0.94))?;
            c.outline(rect(0.0, 0.0, w, h), 20.0, 1.0, skin.mark(0.1))?;
            let [x, y, rw, rh] = self.ring.map(|s| s.at);
            c.pill(rect(x, y, rw, rh), 14.0, skin.mark(0.1))?;
            c.outline(rect(x, y, rw, rh), 14.0, 2.0, skin.ring(0.85))?;
            if let Some(names) = &self.names {
                unsafe { c.dc.DrawImage(names, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
            }
            for (i, card) in self.cards.iter().enumerate() {
                let r = cross(*card);
                let (here, on) = self.over.filter(|o| o.0 == i).map_or((false, false), |o| (true, o.1));
                if on {
                    c.pill(r, 7.0, skin.bad)?;
                }
                c.glyph('\u{E8BB}', 9.0, r, if on { faded(skin.on(skin.bad), 0.95) } else { skin.ink(if here { 0.95 } else { 0.5 }) })?;
            }
            Ok(())
        })
    }

    /// Behind the windows that float: the desktop, darker, and the name of the
    /// chosen one.
    fn night(&self, chosen: usize) -> Result<()> {
        let c = &self.layer.canvas;
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let skin = theme::skin(SHEET);
        c.frame(|| {
            c.pill(rect(0.0, 0.0, w, h), 0.0, faded(skin.base, 0.72))?;
            let item = &self.items[chosen];
            let wide = (c.line_width(&item.title, 17.0, 600)? + 2.0).min(w * 0.6);
            let (left, top) = ((w - wide - 42.0) / 2.0, h * 0.5 + self.unit / self.scale * 0.33 + 34.0);
            if let Some(icon) = &item.icon {
                let (x, y, k) = (left, top, 30.0 / item.size() as f32);
                unsafe {
                    icon.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
                    c.dc.FillRectangle(&rect(x, y, 30.0, 30.0), icon);
                }
            }
            c.line(&item.title, 17.0, 600, Align::Left, rect(left + 42.0, top, wide, 30.0), skin.ink(0.96))?;
            if item.picture.is_none() {
                let u = self.unit / self.scale;
                let r = rect((w - u) / 2.0, h * 0.47 - u * 0.31, u, u * 0.62);
                c.pill(r, 12.0, skin.raised)?;
            }
            Ok(())
        })
    }

    fn middle(&self) -> (f32, f32) {
        (self.size.0 as f32 / 2.0, self.size.1 as f32 * 0.47)
    }

    /// Put each window where it stands in space now.
    fn float(&mut self, seconds: f32, chosen: usize) -> Result<bool> {
        let count = self.plates.len() as f32;
        let mut to = chosen as f32;
        if self.style == Cards::Stack {
            // The short way around.
            to = self.spot.to + (to - self.spot.to + count / 2.0).rem_euclid(count) - count / 2.0;
        }
        self.spot.to = to;
        self.spot.step(seconds);
        let at: Vec<f32> = (0..self.plates.len()).map(|i| behind(self.style, i, self.spot.at, self.plates.len())).collect();
        let mut order: Vec<usize> = (0..at.len()).filter(|i| self.plates[*i].is_some()).collect();
        // The farthest first.
        let depth = |p: f32| if self.style == Cards::Stack { p } else { p.abs() };
        order.sort_by(|a, b| depth(at[*b]).total_cmp(&depth(at[*a])));
        unsafe {
            if order != self.order {
                self.layer.root.RemoveAllVisuals()?;
                self.layer.root.AddVisual(&self.layer.back, true, None)?;
                let mut below = self.layer.back.clone();
                for p in order.iter().filter_map(|i| self.plates[*i].as_ref()) {
                    self.layer.root.AddVisual(&p.holder, true, &below)?;
                    below = p.holder.clone();
                }
                self.order = order;
            }
            for (plate, p) in self.plates.iter().zip(&at).filter_map(|(a, p)| Some((a.as_ref()?, *p))) {
                let (m, clear) = lens(self.style, p, plate.size, self.unit, self.middle());
                let v: IDCompositionVisual3 = plate.holder.cast()?;
                v.SetTransform2(&std::mem::transmute::<M4, windows_numerics::Matrix4x4>(m))?;
                v.SetOpacity2(clear)?;
            }
        }
        self.seen.step(seconds);
        let moving = !self.spot.still() || !self.seen.still();
        self.night(chosen)?;
        self.layer.pose(1.0, 0.0, self.seen.at * 2.0)?;
        if !moving {
            self.gone.clear();
        }
        Ok(moving)
    }

    /// One step of what moves. False when all is still.
    fn step(&mut self, seconds: f32, chosen: usize) -> Result<bool> {
        if self.style.deep() {
            return self.float(seconds, chosen);
        }
        for (s, to) in self.ring.iter_mut().zip(self.cards[chosen]) {
            s.to = to;
            s.step(seconds);
        }
        self.seen.step(seconds);
        let moving = self.ring.iter().chain([&self.seen]).any(|s| !s.still());
        self.draw()?;
        // Clear to see well before it stands still.
        self.layer.pose(0.96 + 0.04 * self.seen.at, 0.0, self.seen.at * 2.0)?;
        if !moving {
            self.gone.clear();
        }
        Ok(moving)
    }

    /// The card there, and whether it is its cross.
    fn under(&self, (x, y): (f32, f32)) -> Option<(usize, bool)> {
        if self.style.deep() {
            // The one in front of the others first.
            let hit = self.order.iter().rev().find(|i| {
                let Some(p) = &self.plates[**i] else { return false };
                let (m, clear) = lens(self.style, behind(self.style, **i, self.spot.at, self.plates.len()), p.size, self.unit, self.middle());
                let ends = [(0.0, 0.0), (p.size.0, 0.0), p.size, (0.0, p.size.1)].map(|e| seen_at(&m, e.0, e.1));
                // Inside of all four sides.
                clear > 0.3 && (0..4).all(|i| {
                    let (a, b) = (ends[i], ends[(i + 1) % 4]);
                    (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0) >= 0.0
                })
            });
            return hit.map(|i| (*i, false));
        }
        let (x, y) = (x / self.scale, y / self.scale);
        let i = self.cards.iter().position(|c| (c[0]..c[0] + c[2]).contains(&x) && (c[1]..c[1] + c[3]).contains(&y))?;
        Some((i, inside(cross(self.cards[i]), x, y)))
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

const SHEET: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.075, g: 0.075, b: 0.085, a: 1.0 };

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

/// Wait for more words, for `ms` at most or until `timer` rings.
fn wait(ms: u32, timer: Option<HANDLE>) {
    unsafe {
        MsgWaitForMultipleObjectsEx(timer.as_ref().map(std::slice::from_ref), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
    pump();
}

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Seldom at work, and then before a game that takes all of the CPU.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let hwnd = window()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
        // Others are up to 16 ms late.
        let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
        let (ask, asked) = channel::<Ask>();
        crate::load::spawn(move || reader(asked));
        let (send, taps) = channel();
        *HAND.lock().unwrap() = Some(send);
        crate::load::spawn(move || hand(taps));
        // From now on it is known what is used when; until now only what
        // lies above what.
        let e = EVENT_SYSTEM_FOREGROUND;
        let hook = SetWinEventHook(e, e, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT);
        if hook.is_invalid() {
            log::warn!("switcher: cannot see which window is used");
        }
        let all = windows();
        RECENT.lock().unwrap().extend(all.iter().map(|h| h.0 as isize));
        used(platform::front());
        // The first time should be as quick as any other.
        let mut device = None;
        let _ = ask.send(all.iter().map(|h| (h.0 as isize, SMALL)).collect());
        let _ = Shown::new(paint::warm(&mut device)?, hwnd, &all[..all.len().min(1)], screen(HWND::default()), 0, &Default::default(), None)
            .and_then(|mut s| s.draw());
        tap::alive(tap::Part::Tab, true);
        let (mut newest, mut done, mut warmed) = (0, 0, Instant::now());
        loop {
            let round = loop {
                let round = KEYS.lock().unwrap().round;
                if round != 0 && round != done {
                    break round;
                }
                platform::rest(u32::MAX);
                pump();
                if SOON.swap(false, SeqCst) && warmed.elapsed() > COLD {
                    let _ = paint::warm(&mut device)
                        .and_then(|d| Shown::new(d, hwnd, &windows().into_iter().take(1).collect::<Vec<_>>(), screen(HWND::default()), 0, &Default::default(), None))
                        .and_then(|mut s| s.draw());
                    warmed = Instant::now();
                }
                // Have the icon of a new program before it is needed.
                let now = RECENT.lock().unwrap().first().copied().unwrap_or(0);
                if now != newest {
                    newest = now;
                    let _ = ask.send(vec![(now, SMALL)]);
                }
            };
            let config = CONFIG.lock().unwrap().clone().unwrap_or_default();
            let held = || guard::far() || GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            let mut shown = None;
            let before = platform::front();
            let taken = session(round, hwnd, &config, &mut device, &ask, timer, &held, &mut shown);
            // A game that had to let go of the mouse gets it back.
            let taken = taken.or(Some(before).filter(|_| platform::front() == hwnd));
            let _ = ShowWindow(hwnd, SW_HIDE);
            over(round);
            done = round;
            warmed = Instant::now();
            if let Some(h) = taken {
                go(h);
            }
            // Taking the panel apart can wait until the switch is done.
            drop(shown);
        }
    }
}

/// From the first Tab until the keys are let go. The window to switch to.
#[allow(clippy::too_many_arguments)]
fn session(
    round: u32, hwnd: HWND, config: &config::Switcher, device: &mut Option<ID3D11Device>, ask: &Sender<Ask>, timer: HANDLE, held: &dyn Fn() -> bool,
    shown: &mut Option<Shown>,
) -> Option<HWND> {
    let began = Instant::now();
    let monitor = screen(platform::front());
    let (mut all, mut at) = lineup();
    if all.is_empty() {
        return None;
    }
    let ring = |after: Duration| unsafe {
        let due = -(after.saturating_sub(began.elapsed()).as_nanos() as i64 / 100).max(1);
        let _ = SetWaitableTimer(timer, &due, 0, None, None, false);
    };
    let mut heard = 0;
    // On the screen; until then it is only being made ready.
    let mut visible = false;
    // Without a panel the keys still switch.
    let mut broken = false;
    let mut stale = true;
    let mut last = Instant::now();
    let mut moving = true;
    CLICK.take();
    MOUSE.take();
    // A button may be down from before, in a game.
    let mut pressed = true;
    loop {
        let (words, on) = {
            let k = KEYS.lock().unwrap();
            let words: Vec<Word> = k.words.iter().filter(|w| w.0 == round).skip(heard).map(|w| w.1).collect();
            (words, k.round == round)
        };
        heard += words.len();
        // Let go before there was a panel, so it is done already.
        if !on && !visible {
            return None;
        }
        let mut done = !held();
        let mut quit = None;
        for word in words {
            let count = all.len() as i64;
            match word {
                Word::Next | Word::Previous => at = step(at, count, word),
                Word::Up | Word::Down => {
                    // The cards of a panel that is no longer right may be fewer.
                    if config.style.deep() {
                        at = step(at, count, if word == Word::Down { Word::Next } else { Word::Previous });
                    } else if let Some(s) = shown.as_ref().filter(|_| !stale) {
                        at = beside(&s.cards, at.max(0) as usize, word == Word::Down) as i64;
                    }
                }
                Word::Take => done = true,
                Word::Close => return None,
                Word::Quit => quit = Some(at.max(0) as usize),
            }
            moving = true;
        }
        let click = CLICK.take();
        if let Some(s) = shown.as_mut().filter(|_| visible && !stale) {
            if click.is_some() && s.style.deep() && click.and_then(|c| s.under(c)).is_none() {
                // Beside all of them, as there is no panel to click beside.
                return None;
            }
            match click.and_then(|c| s.under(c)) {
                Some((i, true)) => quit = Some(i),
                Some((i, false)) => return all.get(i).copied(),
                None => {}
            }
            let over = MOUSE.get().and_then(|m| s.under(m));
            moving |= over != std::mem::replace(&mut s.over, over);
            // A click beside the panel. Only a hook would tell at once, and
            // that would slow down the mouse everywhere.
            let down = unsafe { [VK_LBUTTON, VK_RBUTTON].iter().any(|b| GetAsyncKeyState(b.0 as i32) < 0) };
            if down && !pressed && platform::cursor().is_some_and(|(x, y)| unsafe { WindowFromPoint(POINT { x, y }) } != hwnd) {
                return None;
            }
            pressed = down;
        }
        if let Some(i) = quit.filter(|i| *i < all.len()) {
            let h = all.remove(i);
            unsafe {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            if all.is_empty() {
                return None;
            }
            // The light stays on the same window, unless that was it.
            at = if (i as i64) < at { at - 1 } else { at }.clamp(0, all.len() as i64 - 1);
            stale = true;
        }
        if done {
            if !visible && !claim(round) {
                return None;
            }
            return all.get(at.max(0) as usize).copied();
        }
        if !visible && began.elapsed() < EARLY {
            ring(EARLY);
            wait(50, Some(timer));
            continue;
        }
        // Windows may close by themselves.
        let chosen = all.get(at.max(0) as usize).copied();
        let before = all.len();
        all.retain(|h| unsafe { IsWindowVisible(*h) }.as_bool());
        if all.is_empty() {
            return None;
        }
        if all.len() != before {
            let same = all.iter().position(|h| Some(*h) == chosen);
            at = same.map_or(at.min(all.len() as i64 - 1), |i| i as i64);
            stale = true;
        }
        let chosen = at.max(0) as usize;

        if stale && !broken {
            let made = paint::warm(device).and_then(|d| Shown::new(d, hwnd, &all, monitor, chosen, config, shown.take()));
            match made {
                Ok(mut s) => {
                    let _ = ask.send(s.wants());
                    s.load_icons();
                    broken = s.step(0.0, chosen).inspect_err(|e| log::warn!("switcher: {e:#}")).is_err();
                    *shown = Some(s);
                }
                Err(e) => {
                    log::warn!("switcher: {e:#}");
                    broken = true;
                }
            }
            if !visible {
                log::debug!("switcher: {} windows, ready after {:?}", all.len(), began.elapsed());
            }
            stale = false;
            moving = true;
            last = Instant::now();
            // Keys that came meanwhile.
            pump();
            continue;
        }
        let Some(s) = shown.as_mut().filter(|_| !broken) else {
            wait(50, None);
            continue;
        };
        if !visible {
            if began.elapsed() < TAP {
                ring(TAP);
                wait(50, Some(timer));
                continue;
            }
            {
                let mut k = KEYS.lock().unwrap();
                if k.round != round {
                    return None;
                }
                k.seen = round;
            }
            s.ring = s.cards[chosen].map(Spring::new);
            s.spot = Spring::new(chosen as f32);
            s.load_icons();
            broken = s.step(0.0, chosen).is_err();
            // Again on top: a game may have put itself there since.
            raise(hwnd);
            if !platform::tested() && (mouse_is_held() || tap::exclusive()) {
                // Games keep the mouse for as long as they have the keyboard, and
                // some also keep everything else off the screen.
                tap::activate(hwnd);
                let _ = unsafe { ClipCursor(None) };
            }
            log::debug!("switcher: there after {:?}", began.elapsed());
            visible = true;
            last = Instant::now();
        }
        moving |= s.load_icons();
        if moving {
            let now = Instant::now();
            match s.step(now.duration_since(last).as_secs_f32().min(0.05), chosen) {
                Ok(m) => moving = m,
                Err(e) => {
                    log::warn!("switcher: {e:#}");
                    broken = true;
                }
            }
            last = now;
            unsafe {
                let _ = DwmFlush();
            }
            pump();
        } else {
            wait(40, None);
            last = Instant::now();
        }
    }
}

/// Whether a game hides the mouse or keeps it in one place.
pub fn mouse_is_held() -> bool {
    unsafe {
        let mut c = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        let hidden = GetCursorInfo(&mut c).is_ok() && c.flags.0 == 0;
        let (mut r, all) = (RECT::default(), [SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN].map(|m| GetSystemMetrics(m)));
        let clipped = GetClipCursor(&mut r).is_ok() && (r.right - r.left < all[0] || r.bottom - r.top < all[1]);
        hidden || clipped
    }
}

/// Show the panel above everything, also other windows that stay on top.
fn raise(hwnd: HWND) {
    unsafe {
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, flags);
    }
}

/// `window` is `to`, or a dialog of it.
fn belongs(window: HWND, to: HWND) -> bool {
    let mut h = window;
    for _ in 0..8 {
        if h == to {
            return true;
        }
        match unsafe { GetWindow(h, GW_OWNER) } {
            Ok(o) if !o.is_invalid() => h = o,
            _ => break,
        }
    }
    false
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || ((lp.0 & 0xffff) as i16 as f32, (lp.0 >> 16 & 0xffff) as i16 as f32);
    match msg {
        WM_LBUTTONUP => CLICK.set(Some(point())),
        WM_MOUSEMOVE => {
            if MOUSE.replace(Some(point())).is_none() {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = unsafe { TrackMouseEvent(&mut t) };
            }
        }
        WM_MOUSELEAVE => MOUSE.set(None),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long the panel takes for the windows that are open now, never
    /// shown; alone, and while other parts draw as well.
    #[test]
    #[ignore]
    fn cost_of_the_panel() {
        use std::sync::atomic::AtomicBool;
        static STOP: AtomicBool = AtomicBool::new(false);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let (all, hwnd) = (windows(), window().unwrap());
        let mut kept = None;
        let mut round = |name: &str| {
            let (mut make, mut first, mut later) = (vec![], vec![], vec![]);
            for _ in 0..25 {
                let t = Instant::now();
                let mut s = Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all, screen(all[0]), 0, &Default::default(), None).unwrap();
                make.push(t.elapsed());
                let t = Instant::now();
                s.step(0.0, 0).unwrap();
                first.push(t.elapsed());
                let t = Instant::now();
                s.step(0.01, 1).unwrap();
                later.push(t.elapsed());
                std::thread::sleep(Duration::from_millis(20));
            }
            for (what, mut v) in [("made", make), ("first picture", first), ("next picture", later)] {
                v.sort();
                println!("{name}: {what} {:?}, slow {:?}", v[12], v[23]);
            }
        };
        println!("{} windows", all.len());
        round("alone");
        let others: Vec<_> = (0..3)
            .map(|_| {
                crate::load::spawn(|| {
                    let c = paint::Canvas::bare(paint::device().unwrap(), (1920, 400), 1.0).unwrap();
                    while !STOP.load(SeqCst) {
                        c.frame(|| {
                            for i in 0..30 {
                                c.text("Some words here", 14.0, false, Align::Left, rect(i as f32 * 40.0, 10.0, 200.0, 30.0), paint::WHITE)?;
                            }
                            Ok(())
                        })
                        .unwrap();
                        std::thread::sleep(Duration::from_millis(4));
                    }
                })
            })
            .collect();
        round("with others");
        STOP.store(true, SeqCst);
        others.into_iter().for_each(|t| t.join().unwrap());
    }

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
            drop(Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all[..1], screen(all[0]), 0, &Default::default(), None).unwrap());
            println!("warm after {:?}", began.elapsed());
            let began = Instant::now();
            let mut s = Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all, screen(all[0]), 0, &Default::default(), None).unwrap();
            s.step(0.0, 0).unwrap();
            println!("ready after {:?}, live pictures {}", began.elapsed(), s.items.iter().filter(|i| i.picture.is_some()).count());
            let mut frames = 0;
            while s.step(1.0 / 60.0, 1).unwrap() {
                frames += 1;
                assert!(frames < 200, "never comes to rest");
            }
            println!("at rest after {frames} frames");
            assert!(s.items.iter().all(|i| i.picture.is_some()));
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            s.layer.canvas.snapshot().unwrap().save(dir.join("switcher.png")).unwrap();
            // Made anew while open, and taken apart: once a crash.
            let icon = Icon { px: vec![200; 32 * 32 * 4], w: 32, h: 32 };
            ICONS.lock().unwrap().1.insert(("test".into(), SMALL), icon);
            ICONS.lock().unwrap().0.extend(all.iter().map(|h| (h.0 as isize, "test".to_string())));
            for i in 0..40 {
                let mut n = Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all[i % 2..], screen(all[0]), 0, &Default::default(), Some(s)).unwrap();
                n.step(0.0, 1).unwrap();
                assert!(n.load_icons());
                while n.step(1.0 / 60.0, 1).unwrap() {}
                drop(n);
                s = Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all, screen(all[0]), 0, &Default::default(), None).unwrap();
                s.step(0.0, 0).unwrap();
            }
        }
    }

    /// Saves how it looks into `RP_SHOTS`, with windows that are never shown.
    #[test]
    #[ignore]
    fn picture_of_the_panel() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            theme::wear();
            let make = |name| CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), name, WS_POPUP, -9000, -9000, 900, 500, None, None, None, None).unwrap();
            let all = [make(w!("A game")), make(w!("Notes for the weekend")), make(w!("Music"))];
            let mut s = Shown::new(paint::device().unwrap(), window().unwrap(), &all, screen(all[0]), 0, &Default::default(), None).unwrap();
            s.over = Some((0, true));
            while s.step(1.0 / 60.0, 1).unwrap() {}
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            s.layer.canvas.snapshot().unwrap().save(dir.join("panel.png")).unwrap();
        }
    }

    #[test]
    fn floating_windows_stand_right() {
        let size = (800.0, 500.0);
        for style in [Cards::Flow, Cards::Stack] {
            let corner = |p: f32, x, y| seen_at(&lens(style, p, size, 800.0, (960.0, 500.0)).0, x, y);
            // The farther away, the smaller.
            let tall = |p: f32| corner(p, 0.0, 500.0).1 - corner(p, 0.0, 0.0).1 + corner(p, 800.0, 500.0).1 - corner(p, 800.0, 0.0).1;
            assert!(tall(0.0) > tall(1.0), "{style:?}");
            assert!(corner(0.0, 800.0, 0.0).0 > corner(0.0, 0.0, 0.0).0);
        }
        let middle = seen_at(&lens(Cards::Flow, 0.0, size, 800.0, (960.0, 500.0)).0, 400.0, 250.0);
        assert!((middle.0 - 960.0).abs() < 0.1 && (middle.1 - 500.0).abs() < 0.1);
        // The one before the chosen one is the last of the stack.
        assert_eq!(behind(Cards::Stack, 0, 1.0, 5), 4.0);
        assert!((behind(Cards::Stack, 0, 0.3, 5) + 0.3).abs() < 1e-5);
        assert_eq!(behind(Cards::Flow, 0, 1.0, 5), -1.0);
    }

    #[test]
    fn grids_and_lists_fit() {
        for n in [1, 2, 5, 12, 40] {
            for (cards, (w, h)) in [grid(n, (1800.0, 990.0), 1.0), list(n, (1800.0, 990.0), 1.0)] {
                assert!(cards.len() == n && w <= 1800.0 && h <= 991.0, "{n}: {w} {h}");
                assert!(cards.iter().all(|c| c[0] + c[2] <= w && c[1] + c[3] <= h + 0.5));
            }
        }
    }

    /// Each style on the second monitor, with windows of the test.
    #[test]
    #[ignore]
    fn styles_on_the_second_monitor() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            theme::wear();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let m = platform::monitors().into_iter().find(|m| !m.primary).expect("a second monitor").rect;
            extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                unsafe { DefWindowProcW(h, m, w, l) }
            }
            let me = GetModuleHandleW(None).unwrap().into();
            let mut all = vec![];
            for (i, (color, w, h)) in [(0x6b4a2eu32, 1200, 700), (0x3c8c4a, 900, 900), (0x3a3ac0, 1400, 800), (0xb08030, 700, 500), (0x888888, 1600, 900), (0x50b0d0, 1000, 600)].into_iter().enumerate() {
                let class: Vec<u16> = format!("RustPaperTest{i}\0").encode_utf16().collect();
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: me, lpszClassName: PCWSTR(class.as_ptr()), hbrBackground: CreateSolidBrush(COLORREF(color)), ..Default::default() });
                let name: Vec<u16> = ["Notes for the weekend", "A game", "Music", "Holiday pictures", "A very long name of a document that somebody wrote", "Mail"][i].encode_utf16().chain([0]).collect();
                let h = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, PCWSTR(class.as_ptr()), PCWSTR(name.as_ptr()), WS_POPUP, m.l + 40 * i as i32, m.t + 40, w, h, None, None, Some(me), None).unwrap();
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                all.push(h);
            }
            let nap = |ms: u64| {
                let until = Instant::now() + Duration::from_millis(ms);
                while Instant::now() < until {
                    wait(5, None);
                }
            };
            nap(300);
            let hwnd = window().unwrap();
            let mut kept = None;
            for (style, name) in [(Cards::Grid, "grid"), (Cards::List, "list"), (Cards::Flow, "flow"), (Cards::Stack, "stack")] {
                let config = config::Switcher { style, ..Default::default() };
                let began = Instant::now();
                let mut s = Shown::new(paint::warm(&mut kept).unwrap(), hwnd, &all, screen(all[0]), 0, &config, None).unwrap();
                s.step(0.0, 0).unwrap();
                let made = began.elapsed();
                raise(hwnd);
                let (mut frames, mut slow) = (0, Duration::ZERO);
                while { let t = Instant::now(); let more = s.step(1.0 / 144.0, 2).unwrap(); slow = slow.max(t.elapsed()); more } {
                    frames += 1;
                    assert!(frames < 400, "{name} never rests");
                    let _ = DwmFlush();
                    if frames == 12 {
                        grab(m).save(dir.join(format!("alt-{name}-way.png"))).unwrap();
                    }
                }
                nap(100);
                println!("{name}: made in {made:?}, {frames} frames, slowest {slow:?}");
                let middle = (s.size.0 as f32 / 2.0, s.size.1 as f32 * 0.47);
                if style.deep() {
                    assert_eq!(s.under(middle), Some((2, false)));
                    assert_eq!(s.under((3.0, 3.0)), None);
                }
                grab(m).save(dir.join(format!("alt-{name}.png"))).unwrap();
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            for h in all {
                let _ = DestroyWindow(h);
            }
        }
    }

    /// The real thing on the second monitor, above a window like a borderless
    /// game. Shows windows, but never presses keys or switches to one.
    #[test]
    #[ignore]
    fn panel_above_a_game() {
        struct Print;
        impl log::Log for Print {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, r: &log::Record) {
                println!("{}", r.args());
            }
            fn flush(&self) {}
        }
        let _ = log::set_logger(&Print).map(|_| log::set_max_level(log::LevelFilter::Debug));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let m = platform::monitors().into_iter().find(|m| !m.primary).expect("a second monitor").rect;
            let (send, made) = channel();
            let (close, closing) = channel::<isize>();
            crate::load::spawn(move || {
                let ex = WS_EX_NOACTIVATE | WS_EX_APPWINDOW;
                let (x, y) = (m.l + 200, m.t + 200);
                let make = |ex, name: PCWSTR, style, x, y, w, h| CreateWindowExW(ex, w!("STATIC"), name, style, x, y, w, h, None, None, None, None).unwrap().0 as isize;
                let game = make(ex | WS_EX_TOPMOST, w!("RustPaper test game"), WS_POPUP, m.l, m.t, m.r - m.l, m.b - m.t);
                let all = [
                    game,
                    make(ex, w!("Minimized"), WS_OVERLAPPEDWINDOW, x, y, 900, 600),
                    make(ex, w!("Plain"), WS_OVERLAPPEDWINDOW, x + 300, y + 100, 500, 700),
                    make(ex, w!("Never seen"), WS_OVERLAPPEDWINDOW, x, y, 900, 600),
                    make(ex, w!("Goes away"), WS_OVERLAPPEDWINDOW, x + 90, y + 90, 700, 500),
                ];
                for i in [1, 2, 4, 0] {
                    let _ = ShowWindow(HWND(all[i] as _), SW_SHOWNOACTIVATE);
                }
                let mut left = 0;
                loop {
                    wait(10, None);
                    left += 1;
                    if left == 30 {
                        for i in [1, 3] {
                            let _ = ShowWindow(HWND(all[i] as _), SW_SHOWMINNOACTIVE);
                        }
                    }
                    if left == 50 {
                        send.send(all).unwrap();
                    }
                    if let Ok(h) = closing.try_recv() {
                        let _ = DestroyWindow(HWND(h as _));
                    }
                }
            });
            let all = made.recv().unwrap();
            let began = Instant::now();
            let exclusive = platform::exclusive_game();
            println!("exclusive {exclusive}: {:?}", began.elapsed());
            let began = Instant::now();
            println!("in front {}: {:?}", platform::game_in_front(), began.elapsed());

            let hwnd = window().unwrap();
            THREAD.store(GetCurrentThreadId(), SeqCst);
            let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).unwrap();
            let (ask, asked) = channel::<Ask>();
            crate::load::spawn(move || reader(asked));
            let mut device = None;
            let _ = Shown::new(paint::warm(&mut device).unwrap(), hwnd, &windows()[..1], screen(HWND::default()), 0, &Default::default(), None)
                .and_then(|mut s| s.draw());
            for i in [4, 3, 2, 1, 0] {
                used(HWND(all[i] as _));
            }
            assert_eq!(windows()[..5], all.map(|h| HWND(h as _)));

            let held = AtomicBool::new(true);
            // A quick tap goes to the window before, minimized or not.
            let began = Instant::now();
            let mut shown = None;
            assert_eq!(pick(&[Word::Next]), Some(HWND(all[1] as _)));
            println!("tap after {:?}", began.elapsed());

            for round in 0..3 {
                held.store(true, SeqCst);
                begin(round == 2);
                let id = KEYS.lock().unwrap().round;
                let taken = std::thread::scope(|s| {
                    s.spawn(|| {
                        let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));
                        let hwnd = FindWindowW(w!("RustPaperSwitcher"), None).unwrap();
                        sleep(600);
                        assert!(IsWindowVisible(hwnd).as_bool());
                        let mut above = GetWindow(hwnd, GW_HWNDPREV);
                        while let Ok(h) = above {
                            assert_ne!(h.0 as isize, all[0], "the game is above");
                            above = GetWindow(h, GW_HWNDPREV);
                        }
                        if round == 0 {
                            grab(m).save(dir.join("switcher_live1.png")).unwrap();
                            tell(Word::Next);
                            tell(Word::Next);
                            close.send(all[4]).unwrap();
                            sleep(500);
                            grab(m).save(dir.join("switcher_live2.png")).unwrap();
                        }
                        held.store(false, SeqCst);
                    });
                    session(id, hwnd, &Default::default(), &mut device, &ask, timer, &|| held.load(SeqCst), &mut shown)
                });
                over(id);
                let _ = ShowWindow(hwnd, SW_HIDE);
                shown = None;
                match round {
                    0 => assert_eq!(taken, Some(HWND(all[3] as _))),
                    1 => assert_eq!(taken, Some(HWND(all[1] as _))),
                    _ => assert_eq!(taken, windows().last().copied()),
                }
            }
        }
    }

    unsafe fn grab(m: crate::geom::Rect) -> image::RgbaImage {
        unsafe {
            let (w, h) = (m.r - m.l, m.b - m.t);
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(dc, bitmap.into());
            let _ = BitBlt(dc, 0, 0, w, h, Some(screen), m.l, m.t, SRCCOPY);
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let mut px = vec![0u8; (w * h * 4) as usize];
            SelectObject(dc, old);
            GetDIBits(dc, bitmap, 0, h as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            image::RgbaImage::from_raw(w as u32, h as u32, px).unwrap()
        }
    }

    /// However quickly the keys come, each round goes where it said.
    #[test]
    fn quick_taps_never_get_lost_or_mixed() {
        let (send, taps) = channel();
        *HAND.lock().unwrap() = Some(send);
        begin(false);
        tell(Word::Take);
        assert!(!open());
        begin(false);
        tell(Word::Next);
        tell(Word::Take);
        begin(true);
        tell(Word::Close);
        assert_eq!(taps.try_iter().collect::<Vec<_>>(), [vec![Word::Next], vec![Word::Next, Word::Next]]);
        // With a panel in sight it is the panel's; the next tap is not.
        begin(false);
        let first = KEYS.lock().unwrap().round;
        KEYS.lock().unwrap().seen = first;
        tell(Word::Take);
        begin(false);
        tell(Word::Take);
        assert_eq!(taps.try_iter().count(), 1);
        assert_eq!(KEYS.lock().unwrap().words, [(first, Word::Next), (first, Word::Take)]);
        over(first);
        assert!(KEYS.lock().unwrap().words.is_empty() && !claim(first));
        *HAND.lock().unwrap() = None;
        assert_eq!((step(-1, 3, Word::Next), step(-1, 3, Word::Previous), step(2, 3, Word::Next)), (0, 2, 0));
    }

    #[test]
    fn the_last_used_come_first() {
        let there = [(1, true), (2, false), (3, false), (4, true)];
        // Known ones by use, also minimized ones; then as they lie, odd ones last.
        assert_eq!(order(&there, &[4, 9, 3]), [4, 3, 2, 1]);
        assert_eq!(order(&there, &[]), [2, 3, 1, 4]);
        assert!(order(&[], &[1]).is_empty());
    }

    #[test]
    fn minimized_windows_show_their_last_picture() {
        let whole = |r: Option<RECT>| r.map(|r| (r.left, r.top, r.right, r.bottom));
        assert_eq!(whole(last_view((886, 493), (900, 500), None)), Some((7, 0, 893, 493)));
        assert_eq!(whole(last_view((2560, 1440), (900, 500), Some(8))), Some((8, 8, 2568, 1448)));
        // Never seen: a picture Windows made up.
        assert_eq!(whole(last_view((200, 113), (900, 500), None)), None);
        assert_eq!(whole(last_view((200, 113), (900, 500), Some(8))), None);
        assert_eq!(whole(last_view((0, 0), (0, 0), None)), None);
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
