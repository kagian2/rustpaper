//! The dock: a small dark pill of large icons in place of Windows' taskbar on
//! the main monitor, and a second one with the tray and the time. Or, from edge
//! to edge, a taskbar with the same parts; see `Dock::full`.
//!
//! Windows' own taskbar is only hidden, never closed, and our library inside
//! Explorer shows it again should RustPaper disappear. Hidden, the dock is a
//! line of two pixels at the edge of the screen that waits for the mouse, and
//! does nothing else.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    f32::consts::PI,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, ID2D1Bitmap}, Direct3D11::ID3D11Device, Dwm::*, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Registry::*, SystemInformation::GetLocalTime, Threading::*},
    UI::{Accessibility::*, Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, w};

use crate::{
    calendar::{self, Calendar, Part},
    cmd::{self, Cmd},
    colors,
    config::{self, Bar, Dates, Edge, Hide, Piece, Tray},
    games, glass,
    icons::{self, Icon},
    island::{DAYS, MONTHS, Spring, clock_text},
    paint::{self, Align, Canvas, Layer, faded, rect},
    pack, peek::Peek,
    platform,
    popup::{self, Popup, inside, row},
    rules, sensors, shell, start,
    media::{self, Track},
    mixer::{self, Mixer},
    status::{self, Status, Tune, Voice},
    switcher, tap,
    theme::{self, Skin},
    tray, weather,
};

/// Space around the icons, below the dock, and between icons in parts of one.
const BELOW: f32 = 8.0;
/// Between icons, as a part of one: at most, and when room is short.
const GAP: f32 = 0.13;
const TIGHT: f32 = 0.06;
/// The window has room for menus above the dock, and beside one that stands at
/// a side.
const TALL: f32 = 500.0;
const SIDE: f32 = 900.0;
/// Over a film or an app that fills the screen, the mouse has to stay at the
/// edge for this long.
const PUSH: Duration = Duration::from_millis(250);
/// The same over what may be a game, where the edge often moves the view.
const SHOVE: Duration = Duration::from_millis(700);
/// The mouse may leave for this long.
const GRACE: Duration = Duration::from_millis(260);
/// The mouse rests on an icon for this long before its windows show, and on
/// the next one once they do. They stay for a moment without it.
const REST: Duration = Duration::from_millis(240);
const NEXT: Duration = Duration::from_millis(60);
const STAY: Duration = Duration::from_millis(220);
/// How far the growing reaches, in icons.
const REACH: f32 = 2.6;
/// The tray's pill, and one of its small icons when they are open.
const LOW: f32 = 40.0;
const SMALL: f32 = 36.0;
const ACROSS: usize = 5;
/// Windows: a window asks for attention.
const FLASH: u32 = HSHELL_REDRAW | 0x8000;

#[derive(Clone, PartialEq, Default)]
struct Wish {
    on: bool,
    dock: config::Dock,
    bar: config::Taskbar,
    hours24: bool,
}

static WISH: Mutex<Option<Wish>> = Mutex::new(None);
/// One bar on each monitor that has one; the first is on the main monitor.
struct Seat {
    thread: AtomicU32,
    /// How much of its edge it takes in pixels, 0 without a bar.
    high: AtomicI32,
    /// Where each window has its icon.
    spots: Mutex<Vec<(isize, (i32, i32))>>,
    /// The window Explorer keeps room for, where, and what was left then.
    kept: Mutex<Option<(isize, RECT, RECT)>>,
}

impl Seat {
    const fn new() -> Self {
        Self { thread: AtomicU32::new(0), high: AtomicI32::new(0), spots: Mutex::new(Vec::new()), kept: Mutex::new(None) }
    }
}

const SEATS: usize = 4;
static ALL: [Seat; SEATS] = [const { Seat::new() }; SEATS];
/// The Start menu is open, so the dock is there too.
static HOLD: AtomicBool = AtomicBool::new(false);
/// What goes away does so this much faster than it came.
pub const HASTE: f32 = 1.9;
static FITS: AtomicU32 = AtomicU32::new(0);
/// The color of a bar from edge to edge, and whether it is that and no glass.
static DYE: Mutex<([u8; 3], bool)> = Mutex::new(([16, 16, 19], false));
static BAND: Mutex<Option<Band>> = Mutex::new(None);

/// A bar from edge to edge while it is in sight, for what lies behind it and
/// on it. All in pixels.
#[derive(Clone, Copy, PartialEq)]
pub struct Band {
    pub window: isize,
    pub at: RECT,
    /// Its corners, or none when it reaches the edges.
    pub round: Option<f32>,
    /// Where its right part and its left part leave it free.
    pub free: (i32, i32),
    /// When it last came or went, and which of the two: 1 or 0.
    pub moves: (Instant, f32),
    /// How far it is from there when it is away: to the right, and down.
    pub way: (f32, f32),
    pub k: f32,
}

pub fn band() -> Option<Band> {
    *BAND.lock().unwrap()
}

fn set_band(new: Option<Band>) {
    if std::mem::replace(&mut *BAND.lock().unwrap(), new) != new {
        glass::wake();
        crate::strip::wake();
    }
}

/// Whether the icons of a bar from edge to edge begin at the left.
pub fn left() -> bool {
    WISH.lock().unwrap().as_ref().is_some_and(|w| w.on && w.bar.style != Bar::Dock) && platform::icons_left()
}

pub fn dye(color: [u8; 3], solid: bool) {
    if std::mem::replace(&mut *DYE.lock().unwrap(), (color, solid)) != (color, solid) {
        DYED.store(true, SeqCst);
        wake();
    }
}
static DYED: AtomicBool = AtomicBool::new(false);
/// Monitors, the main one first, and where each has its bar.
fn seats(dock: &config::Dock) -> Vec<(platform::Monitor, Edge)> {
    let mut all = platform::monitors();
    all.sort_by_key(|m| (!m.primary, m.id.clone()));
    let edge = |m: &platform::Monitor| match dock.edges.get(&m.id).copied() {
        // One is always there, or nobody would find the way back.
        None | Some(Edge::Off) if m.primary => Edge::Bottom,
        e => e.unwrap_or(Edge::Off),
    };
    all.truncate(SEATS);
    all.into_iter().map(|m| (edge(&m), m)).map(|(e, m)| (m, e)).collect()
}

/// Where the one on the main monitor is.
fn edge() -> Option<Edge> {
    // Not while holding the lock: looking at monitors takes a moment.
    let dock = WISH.lock().unwrap().as_ref().filter(|w| w.on)?.dock.clone();
    if dock.edges.is_empty() {
        return Some(Edge::Bottom);
    }
    seats(&dock).first().map(|s| s.1)
}

/// Where the one on the main monitor is, and how much it takes there.
pub fn side() -> Option<(Edge, i32)> {
    let high = ALL[0].high.load(SeqCst);
    edge().filter(|_| high > 0).map(|e| (e, high))
}

/// What a bar that is usually in sight takes from the top of the main monitor.
pub fn above() -> i32 {
    let there = WISH.lock().unwrap().as_ref().is_some_and(|w| w.on && (if w.bar.style == Bar::Dock { w.dock.hide } else { w.bar.hide }) != Hide::Edge);
    side().filter(|s| there && s.0 == Edge::Top).map_or(0, |s| s.1)
}

fn run_at<const N: usize>() -> Result<()> {
    run(N)
}

fn failed<const N: usize>() {
    ALL[N].high.store(0, SeqCst);
    if N == 0 {
        bar_back();
    }
}

pub fn configure(bar: &config::Taskbar, dock: &config::Dock, hours24: bool) {
    static START: Once = Once::new();
    let on = bar.style != Bar::Off;
    *WISH.lock().unwrap() = Some(Wish { on, dock: dock.clone(), bar: bar.clone(), hours24 });
    if on {
        START.call_once(|| {
            platform::keep("dock", run_at::<0>, failed::<0>);
        });
        static MORE: [Once; 3] = [const { Once::new() }; 3];
        let more = if dock.edges.is_empty() { 0 } else { seats(dock).iter().skip(1).rposition(|s| s.1 != Edge::Off).map_or(0, |i| i + 1) };
        for (i, once) in MORE.iter().enumerate().take(more) {
            once.call_once(|| match i {
                0 => platform::keep("dock 2", run_at::<1>, failed::<1>),
                1 => platform::keep("dock 3", run_at::<2>, failed::<2>),
                _ => platform::keep("dock 4", run_at::<3>, failed::<3>),
            });
        }
    }
    if !on && mark().exists() {
        // Left behind by one that could not say goodbye.
        bar_back();
    }
    let has = |p| on && holds(dock, p);
    tray::configure(has(Piece::Tray) && may_host());
    media::watch(media::DOCK, has(Piece::Music));
    weather::configure(has(Piece::Weather));
    wake();
}

fn holds(dock: &config::Dock, p: Piece) -> bool {
    dock.tray != Tray::Off && (dock.left.contains(&p) || dock.right.contains(&p))
}

/// The song is part of the bar, so it needs no place of its own on it.
pub fn shows_song(dock: &config::Dock) -> bool {
    holds(dock, Piece::Music)
}

/// Tests leave the user's taskbar and tray alone, unless told otherwise.
fn may_host() -> bool {
    !platform::tested() || std::env::var_os("RUSTPAPER_TRAY").is_some()
}

/// Programs to pin or to let go, by the Start menu.
static TOGGLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn toggle(id: &str) {
    TOGGLED.lock().unwrap().push(id.into());
    wake();
}

/// Whether there is one.
pub fn on() -> bool {
    WISH.lock().unwrap().as_ref().is_some_and(|w| w.on)
}

/// Whether this was pinned to it.
pub fn has(id: &str) -> bool {
    WISH.lock().unwrap().as_ref().is_some_and(|w| w.dock.pins.iter().any(|p| p == id))
}

pub fn wake() {
    for s in &ALL {
        if let id @ 1.. = s.thread.load(SeqCst) {
            let _ = unsafe { PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// The colors changed.
pub fn dyed() {
    wake();
}

/// Keep it in sight, or no longer.
pub fn hold(on: bool) {
    if HOLD.swap(on, SeqCst) != on {
        wake();
    }
}

/// The size of the largest icons there is room for, if one asks for more.
pub fn fits() -> Option<u32> {
    Some(FITS.load(SeqCst)).filter(|f| *f > 0)
}

/// How much of the screen's lower edge it takes, if there is one: nothing if
/// it is at another edge.
pub fn height() -> Option<i32> {
    side().map(|(e, h)| if e == Edge::Bottom { h } else { 0 })
}

/// Where a window has its icon.
pub fn spot(window: isize) -> Option<(i32, i32)> {
    // Those of other monitors only have the windows that are there.
    ALL.iter().rev().find_map(|a| a.spots.lock().unwrap().iter().find(|s| s.0 == window).map(|s| s.1))
}

/// RustPaper is closing.
pub fn leave() {
    LEFT.store(true, SeqCst);
    if WISH.lock().unwrap().take().is_some_and(|w| w.on) {
        // Nobody may be between looking and hiding it.
        drop(BAR.lock());
        set_band(None);
        for i in 0..SEATS {
            room(i, None);
        }
        bar_back();
    }
}

static LEFT: AtomicBool = AtomicBool::new(false);
static BAR: Mutex<()> = Mutex::new(());

/// Written while Windows' taskbar hides itself only because of us.
fn mark() -> std::path::PathBuf {
    config::local_dir().join("taskbar-stayed")
}

fn bar_state(new: Option<u32>) -> u32 {
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: platform::taskbar().unwrap_or_default(), ..Default::default() };
    unsafe {
        if let Some(s) = new {
            d.lParam = LPARAM(s as isize);
            SHAppBarMessage(ABM_SETSTATE, &mut d);
        }
        SHAppBarMessage(ABM_GETSTATE, &mut d) as u32
    }
}

/// Take Windows' taskbar out of sight, at once and without waiting for
/// anybody. True if it was in sight.
fn bar_out() -> bool {
    let Ok(_alone) = BAR.try_lock() else { return false };
    if LEFT.load(SeqCst) || !may_host() || !WISH.lock().unwrap().as_ref().is_some_and(|w| w.on) {
        return false;
    }
    let (ours, _) = bars();
    let there: Vec<HWND> = ours.into_iter().filter(|b| unsafe { IsWindowVisible(*b) }.as_bool()).collect();
    for b in &there {
        let _ = unsafe { ShowWindowAsync(*b, SW_HIDE) };
    }
    !there.is_empty()
}

/// Windows' taskbars where we have one, and the others.
fn bars() -> (Vec<HWND>, Vec<HWND>) {
    let dock = WISH.lock().unwrap().as_ref().filter(|w| w.on).map(|w| w.dock.clone());
    let places: Vec<_> = dock.filter(|d| !d.edges.is_empty()).map_or(vec![], |d| seats(&d)).into_iter().filter(|s| s.1 != Edge::Off).map(|s| s.0.rect).collect();
    let (mut ours, mut theirs): (Vec<HWND>, Vec<HWND>) = (platform::taskbar().into_iter().collect(), vec![]);
    let mut last = None;
    while let Ok(h) = unsafe { FindWindowExW(None, last, w!("Shell_SecondaryTrayWnd"), None) } {
        last = Some(h);
        let m = platform::monitor_at_window(h);
        if places.iter().any(|p| (p.l, p.t) == (m.left, m.top)) { ours.push(h) } else { theirs.push(h) }
    }
    (ours, theirs)
}

/// Out of the way of maximized windows too.
fn bar_away() {
    let _alone = BAR.lock();
    // Another style may have been chosen since this was asked for.
    if LEFT.load(SeqCst) || !WISH.lock().unwrap().as_ref().is_some_and(|w| w.on) {
        return;
    }
    if !may_host() || platform::taskbar().is_none() {
        return;
    }
    static FIRST: Once = Once::new();
    // After a crash the room may still be taken; this makes Explorer count anew.
    FIRST.call_once(|| {
        if mark().exists() {
            bar_state(Some(bar_state(None) & !ABS_AUTOHIDE));
        }
    });
    let state = bar_state(None);
    if state & ABS_AUTOHIDE == 0 {
        let _ = std::fs::write(mark(), "");
        bar_state(Some(state | ABS_AUTOHIDE));
    }
    let (ours, theirs) = bars();
    for (all, how) in [(ours, SW_HIDE), (theirs, SW_SHOWNOACTIVATE)] {
        for b in all {
            if unsafe { IsWindowVisible(b) }.as_bool() == (how == SW_HIDE) {
                let _ = unsafe { ShowWindowAsync(b, how) };
            }
        }
    }
}

/// Explorer shows its taskbar again when it starts anew, and now and then.
unsafe extern "system" fn bar_shown(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && matches!(platform::class_name(hwnd).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") && bar_out() {
        log::debug!("dock: Windows' taskbar came back, and is away again");
    }
}

fn push() -> Duration {
    let app = matches!(platform::class_name(platform::front()).as_str(), "Chrome_WidgetWin_1" | "MozillaWindowClass" | "ApplicationFrameWindow" | "CabinetWClass");
    if app { PUSH } else { SHOVE }
}

/// Whether the line at the edge gets the mouse, or lies below something.
fn reachable(edge: HWND, r: RECT) -> bool {
    [1, 2, 3].iter().all(|i| unsafe { WindowFromPoint(POINT { x: r.left + (r.right - 1 - r.left) * i / 4, y: r.top + (r.bottom - 1 - r.top) * i / 4 }) } == edge)
}

/// What a bar of this thickness takes of a monitor.
fn strip_of(m: RECT, edge: Edge, high: i32) -> RECT {
    match edge {
        Edge::Top => RECT { bottom: m.top + high, ..m },
        Edge::Left => RECT { right: m.left + high, ..m },
        Edge::Right => RECT { left: m.right - high, ..m },
        _ => RECT { top: m.bottom - high, ..m },
    }
}

/// And what it leaves.
fn left_of(m: RECT, edge: Edge, high: i32) -> RECT {
    match edge {
        Edge::Top => RECT { top: m.top + high, ..m },
        Edge::Left => RECT { left: m.left + high, ..m },
        Edge::Right => RECT { right: m.right - high, ..m },
        _ => RECT { bottom: m.bottom - high, ..m },
    }
}

fn work_area(m: RECT) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromRect(&m, MONITOR_DEFAULTTOPRIMARY), &mut info);
    }
    info.rcWork
}

/// Maximized windows end where a bar begins that is always there. Waits for
/// Explorer, which also gives the room back should we disappear. Without a
/// wish it is given back.
fn room(seat: usize, want: Option<(isize, RECT, Edge, i32)>) {
    let _alone = BAR.lock();
    if !may_host() {
        return;
    }
    let mut kept = ALL[seat].kept.lock().unwrap();
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
    let want = want.filter(|w| w.3 > 0 && w.1.right > w.1.left && !LEFT.load(SeqCst));
    unsafe {
        let Some((window, m, edge, high)) = want else {
            if let Some((was, m, ends)) = kept.take() {
                d.hWnd = HWND(was as _);
                SHAppBarMessage(ABM_REMOVE, &mut d);
                // Explorer does not take back what was set past it.
                if work_area(m) == ends && ends != m {
                    let mut work = m;
                    let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut work as *mut _ as _), SPIF_SENDCHANGE);
                }
                log::debug!("dock: room given back, {:?}", work_area(m));
                refit(m);
            }
            return;
        };
        d.hWnd = HWND(window as _);
        d.uEdge = match edge {
            Edge::Top => ABE_TOP,
            Edge::Left => ABE_LEFT,
            Edge::Right => ABE_RIGHT,
            _ => ABE_BOTTOM,
        };
        if kept.as_ref().is_none_or(|k| k.0 != window) {
            d.uCallbackMessage = WM_APP + 41;
            SHAppBarMessage(ABM_NEW, &mut d);
        }
        let mut ends = left_of(m, edge, high);
        *kept = Some((window, m, ends));
        d.rc = strip_of(m, edge, high);
        SHAppBarMessage(ABM_SETPOS, &mut d);
        if work_area(m) != ends {
            // It did not listen. Telling everybody would make it undo this.
            log::debug!("dock: room is {:?} and not {ends:?}", work_area(m));
            let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut ends as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        refit(m);
    }
}

/// Windows that are maximized already keep their size when the room changes.
fn refit(m: RECT) {
    unsafe extern "system" fn each(hwnd: HWND, m: LPARAM) -> BOOL {
        unsafe {
            let m = *(m.0 as *const RECT);
            let mut r = RECT::default();
            let here = platform::monitor_at_window(hwnd) == m;
            if here && IsWindowVisible(hwnd).as_bool() && IsZoomed(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && GetWindowRect(hwnd, &mut r).is_ok() {
                let work = work_area(m);
                // They reach over the edges by the width of their frame.
                let frame = [m.left - r.left, m.top - r.top, r.right - m.right, r.bottom - m.bottom].into_iter().filter(|f| (0..=32).contains(f)).max();
                if let Some(f) = frame {
                    let to = RECT { left: work.left - f, top: work.top - f, right: work.right + f, bottom: work.bottom + f };
                    if to != r {
                        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                        let _ = SetWindowPos(hwnd, None, to.left, to.top, to.right - to.left, to.bottom - to.top, flags);
                    }
                }
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&m as *const _ as isize));
    }
}

fn bar_back() {
    if !may_host() {
        return;
    }
    let _alone = BAR.lock();
    let (ours, theirs) = bars();
    for bar in ours.into_iter().chain(theirs) {
        let _ = unsafe { ShowWindowAsync(bar, SW_SHOWNOACTIVATE) };
    }
    if std::fs::remove_file(mark()).is_ok() {
        bar_state(Some(bar_state(None) & !ABS_AUTOHIDE));
    }
}

/// A program Windows knows, with what tells its windows apart.
#[derive(Clone, Default, Debug, PartialEq)]
struct App {
    /// What `icons.rs` takes.
    id: String,
    name: String,
    /// In lower case: what its windows call themselves, and its file. For a
    /// game that is its folder, with a `\` at the end.
    title: String,
    file: String,
}

enum News {
    /// All programs, and those on Windows' taskbar in their order.
    Apps(Vec<App>, Vec<App>),
    Icon(String, Icon),
    Status(Status),
    /// How loud each program is.
    Voices(Vec<Voice>),
    /// How loud this one is now, if it has sound at all.
    Loud(String, Option<u32>),
    /// Whose window this is.
    Who(isize, (String, String)),
}

enum Ask {
    Apps,
    /// Keep so much of this monitor free, see `room`.
    Room(usize, Option<(isize, RECT, Edge, i32)>),
    /// Of a program, in this size, or what this window of it shows.
    Icon(String, i32, isize),
    Status,
    Volume(i32),
    Voices,
    /// Change programs by their files. The first is what to call it in the
    /// answer, if one is wanted.
    Tune(Option<String>, Vec<String>, Tune),
    /// Look after Windows' taskbar; Explorer may be busy and let us wait.
    Bar,
}

/// How many numbers there are, and the room for each.
const LOADS: usize = 3;
const LOAD: f32 = 56.0;

/// Short names, and how much of each is in use, from 0 to 1.
fn loads(r: Option<&sensors::Reading>) -> [(&'static str, Option<f32>); LOADS] {
    [
        ("CPU", r.map(|r| r.cpu / 100.0)),
        ("GPU", r.and_then(|r| r.gpu).map(|g| g / 100.0)),
        ("RAM", r.filter(|r| r.memory.1 > 0).map(|r| r.memory.0 as f32 / r.memory.1 as f32)),
    ]
}

/// The dock may never wait for anybody. Say so if it did.
fn lap(since: &mut Instant, what: &str) {
    let took = since.elapsed();
    if took > Duration::from_millis(80) {
        log::debug!("dock: {what} took {took:?}");
    }
    *since = Instant::now();
}

/// Everything that takes long.
fn finder(asked: Receiver<Ask>, news: Sender<News>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    while let Ok(a) = asked.recv() {
        let found = match a {
            Ask::Apps => icons::programs().map(|all| {
                let all: Vec<App> = all
                    .into_iter()
                    .map(|(name, id)| {
                        let title = id.trim_start_matches("shell:AppsFolder\\").to_lowercase();
                        let file = icons::target(&id).unwrap_or_default().to_lowercase();
                        App { id, name, title, file }
                    })
                    .collect();
                let pinned = pinned(&all, &favorites(), &links());
                News::Apps(all, pinned)
            }),
            Ask::Icon(id, size, window) => {
                let own = Some(HWND(window as _)).filter(|h| !h.is_invalid()).and_then(icons::of_window).filter(|i| i.w >= 32);
                own.map_or_else(|| icons::load(&id, size), Ok).map(|i| News::Icon(id, icons::trim(i)))
            }
            Ask::Bar => {
                bar_away();
                continue;
            }
            Ask::Room(seat, want) => {
                room(seat, want);
                continue;
            }
            Ask::Status => Ok(News::Status(status::read())),
            Ask::Voices => Ok(News::Voices(status::voices())),
            Ask::Tune(of, files, how) => {
                let now = status::tune(&files, how);
                match of {
                    Some(id) => Ok(News::Loud(id, now)),
                    None => {
                        let _ = news.send(News::Status(status::read()));
                        Ok(News::Voices(status::voices()))
                    }
                }
            }
            Ask::Volume(by) => {
                status::turn(by);
                Ok(News::Status(status::read()))
            }
        };
        match found {
            Ok(n) => {
                if news.send(n).is_err() {
                    return;
                }
                wake();
            }
            Err(e) => log::debug!("dock: {e:#}"),
        }
    }
}

/// Finds out whose windows those are. One that is just starting can take long
/// to say so.
fn knower(asked: Receiver<isize>, news: Sender<News>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    while let Ok(h) = asked.recv() {
        if news.send(News::Who(h, icons::identity(HWND(h as _)))).is_err() {
            return;
        }
        wake();
    }
}

/// Windows' own list of what is on its taskbar, in a form it does not explain.
fn favorites() -> Vec<u8> {
    let mut data = vec![0u8; 1 << 20];
    let mut size = data.len() as u32;
    let path = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband");
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, path, w!("Favorites"), RRF_RT_REG_BINARY, None, Some(data.as_mut_ptr() as _), Some(&mut size)) };
    data.truncate(if r.is_ok() { size as usize } else { 0 });
    data
}

/// The files behind it: name, path, and what each leads to.
fn links() -> Vec<App> {
    let Some(dir) = std::env::var_os("APPDATA") else { return Vec::new() };
    let dir = std::path::Path::new(&dir).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path());
    files
        .filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
        .filter_map(|f| {
            let id = f.to_string_lossy().into_owned();
            let file = icons::target(&id).unwrap_or_default().to_lowercase();
            Some(App { name: f.file_stem()?.to_string_lossy().into_owned(), title: String::new(), file, id })
        })
        .collect()
}

/// What is on the taskbar: the ids and file names in Windows' list say in
/// which order.
fn pinned(all: &[App], list: &[u8], links: &[App]) -> Vec<App> {
    let find_in = |list: &[u8], text: &str| {
        let text: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        list.windows(text.len()).position(|w| w == text)
    };
    let find = |text: &str| find_in(list, text);
    let mut found: Vec<(usize, App)> = Vec::new();
    for l in links {
        let Some(at) = find(&format!("{}.lnk", l.name)) else { continue };
        // The program's id follows the name of its file.
        let from = &list[at + 2 * l.name.encode_utf16().count() + 10..];
        let from = &from[..find_in(from, ".lnk").unwrap_or(from.len()).min(700).min(from.len())];
        let said = all.iter().filter(|a| !a.title.contains('!')).find(|a| find_in(from, a.id.trim_start_matches("shell:AppsFolder\\")).is_some());
        // Two programs may share a name, but lie in different places.
        let same = |a: &&App| if l.file.is_empty() || a.file.is_empty() { a.name == l.name } else { a.file == l.file };
        let known = all.iter().filter(same).max_by_key(|a| a.name == l.name);
        found.push((at, said.or(known).unwrap_or(l).clone()));
    }
    for a in all.iter().filter(|a| a.title.contains('!')) {
        if let Some(at) = find(a.id.trim_start_matches("shell:AppsFolder\\")).filter(|_| found.iter().all(|f| f.1.id != a.id)) {
            found.push((at, a.clone()));
        }
    }
    found.sort_by_key(|f| f.0);
    found.into_iter().map(|f| f.1).collect()
}

/// Whether a running file is the one a program starts, or a newer version of
/// it in a folder below: many programs update themselves like that.
pub fn belongs(running: &str, file: &str) -> bool {
    if file.ends_with('\\') {
        return running.starts_with(file);
    }
    let Some((dir, name)) = file.rsplit_once('\\') else { return false };
    running == file || running.strip_prefix(dir).is_some_and(|r| r.starts_with('\\') && r.ends_with(&format!("\\{name}")))
}

/// The program a window belongs to. One we cannot name still gets a place.
fn whose(all: &[App], (title, file): &(String, String)) -> App {
    let (t, f) = (title.to_lowercase(), file.to_lowercase());
    if f.ends_with(r"\explorer.exe") && t.is_empty()
        && let Some(a) = all.iter().find(|a| a.title == "microsoft.windows.explorer")
    {
        return a.clone();
    }
    let by_title = all.iter().find(|a| !t.is_empty() && a.title == t);
    // Some programs are there more than once, with a longer name for each use.
    let by_file = || all.iter().filter(|a| belongs(&f, &a.file)).min_by_key(|a| (a.file != f, a.name.len()));
    by_title.or_else(by_file).cloned().unwrap_or_else(|| {
        let name = std::path::Path::new(file).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let id = if title.contains('!') { format!("shell:AppsFolder\\{title}") } else { file.clone() };
        App { id, name, title: t, file: f }
    })
}

struct Item {
    app: App,
    pinned: bool,
    /// The one in front first.
    windows: Vec<isize>,
    /// Grows from nothing when it is new.
    born: Spring,
    /// Where it comes from when the order changes.
    slide: Spring,
    /// It was started, and jumps until it is there.
    jumps: Option<Instant>,
    /// It wants something.
    calls: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    App(usize),
    /// The free part of either pill.
    Pill,
    Start,
    More,
    Quick,
    /// Load of the PC.
    Stats,
    /// The sign for sound, and what is in the panel above it.
    Sound,
    /// What is playing, and the weather.
    Music,
    Weather,
    Voice(mixer::Part),
    Clock,
    Small(usize),
    Choice(usize),
    /// One of the windows above an icon, and whether it is the cross.
    Window(usize, bool),
    Day(Part),
}

#[derive(Clone, PartialEq, Debug)]
enum Do {
    Open(String),
    Admin(String),
    Reveal(String),
    Pin(String),
    Close(Vec<isize>),
    End(Vec<isize>),
    Settings,
    /// Open what is different for this program: its place in the row.
    Windows(String),
    Rule(rules::About, rules::What),
    /// Its page in the settings, by file name.
    Look(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Input {
    Down,
    Click,
    Double,
    Right,
    Middle,
    Wheel(i32),
}

thread_local! {
    static INPUT: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
    /// Windows came or went; which ones call for attention.
    static STIR: RefCell<(bool, Vec<isize>)> = const { RefCell::new((false, Vec::new())) };
    /// Explorer started anew.
    static REBORN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The mouse is at the edge.
    static EDGE: RefCell<bool> = const { RefCell::new(false) };
}

/// How the row of icons bends around the mouse. All in units, from the middle
/// of the screen.
#[derive(Clone, Copy)]
struct Lens {
    mouse: f32,
    /// How much larger the icon under it is, and how far that reaches.
    more: f32,
    reach: f32,
    /// How far the others move away: as `more`, or as much as there is room.
    push: f32,
}

/// See `Dock::fit`. The last is what the small pill takes from the right.
#[derive(Clone, Copy)]
struct Fit {
    size: f32,
    gap: f32,
    push: f32,
    right: f32,
}

impl Lens {
    /// How large something is at `x`.
    fn size(&self, x: f32) -> f32 {
        let d = (x - self.mouse) / self.reach;
        if d.abs() >= 1.0 { 1.0 } else { 1.0 + self.more * (PI * d / 2.0).cos().powi(2) }
    }

    /// Where something at `x` moves to. What is under the mouse stays there,
    /// so nothing runs away from it.
    fn place(&self, x: f32) -> f32 {
        let d = ((x - self.mouse) / self.reach).clamp(-1.0, 1.0);
        x + self.more.min(self.push) * self.reach * (d / 2.0 + (PI * d).sin() / (2.0 * PI))
    }
}

struct Dock {
    wish: Wish,
    /// Which monitor it is on, and at which edge.
    seat: usize,
    edge: Edge,
    /// The icons of a bar from edge to edge begin at the left.
    left: bool,
    /// Its color.
    dye: ([u8; 3], bool),
    /// The Start menu was open when the button went down.
    started: bool,
    /// How long its edge of the screen is, and pixels in a unit.
    wide: f32,
    k: f32,
    origin: (i32, i32),
    apps: Vec<App>,
    games: Arc<Vec<games::Game>>,
    from_windows: Vec<App>,
    items: Vec<Item>,
    known: HashMap<isize, (String, String)>,
    status: Status,
    small: Vec<tray::Small>,
    clock: (String, String),
    mouse: (f32, f32),
    /// Where along the icons it is or left them, and how much that shows.
    focus: f32,
    near: Spring,
    spot: Option<Spot>,
    pressed: Option<Spot>,
    /// Where a drag began, and whether it is one by now.
    drag: Option<(usize, f32, bool)>,
    /// The name above an icon.
    label: Spring,
    named: Option<Spot>,
    popup: Popup<Do>,
    /// The small icons are open.
    more: Spring,
    calendar: Calendar,
    mixer: Mixer,
    reading: Option<sensors::Reading>,
    track: Option<Track>,
    sky: Option<weather::Sky>,
    /// How loud a program is after one turned the wheel on it, and since when.
    loud: Option<(String, String, Instant)>,
    peek: Peek,
    /// The icon the mouse is on, and since when. `None` once it was clicked:
    /// what one wanted is done.
    rests: Option<(String, Option<Instant>)>,
    /// When the mouse was last on an icon with windows, or on those.
    busy: Instant,
    /// When Windows' panel for sound and network was last there, when it was
    /// asked for, and whether it should go as soon as it is there.
    panel: Option<Instant>,
    asked: Option<Instant>,
    unwanted: bool,
    /// When the button went down.
    since: Instant,
    /// Where the button went down, and on which program.
    down: (f32, f32),
    held: String,
}

/// How long the volume of a program stands in place of its name.
const LOUD: Duration = Duration::from_millis(1600);

const SHEET: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.075, g: 0.075, b: 0.085, a: 1.0 };

fn solid([r, g, b]: [u8; 3]) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
}

impl Dock {
    fn new(wish: Wish) -> Self {
        Self {
            wish,
            seat: 0,
            edge: Edge::Bottom,
            track: None,
            sky: None,
            left: false,
            dye: ([16, 16, 19], false),
            started: false,
            wide: 1920.0,
            k: 1.0,
            origin: (0, 0),
            apps: Vec::new(),
            games: Default::default(),
            from_windows: Vec::new(),
            items: Vec::new(),
            known: HashMap::new(),
            status: status::NONE,
            small: Vec::new(),
            clock: Default::default(),
            mouse: (-999.0, 0.0),
            focus: 0.0,
            near: Spring::new(0.0),
            spot: None,
            pressed: None,
            drag: None,
            label: Spring::new(0.0),
            named: None,
            popup: Popup::none(),
            more: Spring::new(0.0),
            calendar: Calendar::new(),
            mixer: Mixer::new(),
            reading: None,
            loud: None,
            peek: Peek::new(),
            rests: None,
            busy: Instant::now(),
            panel: None,
            asked: None,
            unwanted: false,
            since: Instant::now(),
            down: (0.0, 0.0),
            held: String::new(),
        }
    }

    fn pins(&self) -> Vec<App> {
        let mine = &self.wish.dock.pins;
        if mine.is_empty() {
            return self.from_windows.clone();
        }
        mine.iter().filter_map(|p| self.apps.iter().chain(&self.from_windows).find(|a| a.id == *p).cloned()).collect()
    }

    /// Games are programs as well, and come after them.
    fn play(&mut self) {
        self.apps.retain(|a| !games::is(&a.id));
        self.apps.extend(self.games.iter().map(|g| App { id: g.id.clone(), name: g.name.clone(), title: String::new(), file: g.folder.clone() }));
    }

    /// Pin a program that may not have an icon here yet, or let it go.
    fn toggle(&mut self, id: &str) {
        if self.items.iter().all(|i| i.app.id != id) {
            let Some(app) = self.apps.iter().find(|a| a.id == id).cloned() else { return };
            let born = Spring { to: 1.0, ..Spring::new(0.3) };
            self.items.push(Item { app, pinned: false, windows: Vec::new(), born, slide: Spring::new(0.0), jumps: None, calls: false });
        }
        self.pin(id);
    }

    /// Bring the icons in line with what is pinned and open. `windows` come
    /// from front to back.
    fn arrange(&mut self, windows: Vec<(isize, (String, String))>) {
        let mut next: Vec<(App, bool, Vec<isize>)> = self.pins().into_iter().map(|a| (a, true, Vec::new())).collect();
        let mut others: Vec<(App, bool, Vec<isize>)> = Vec::new();
        for (h, who) in windows {
            let app = whose(&self.apps, &who);
            let same = |x: &&mut (App, bool, Vec<isize>)| x.0.id == app.id || x.0.title.is_empty() && belongs(&who.1.to_lowercase(), &x.0.file);
            match next.iter_mut().chain(others.iter_mut()).find(same) {
                Some(x) => x.2.push(h),
                None => others.push((app, false, vec![h])),
            }
        }
        // Those that are only open stay in the order they came.
        let place = |a: &App| self.items.iter().position(|i| i.app.id == a.id).unwrap_or(usize::MAX);
        others.sort_by_key(|o| (place(&o.0), o.2.iter().min().copied()));
        next.extend(others);
        let first = self.items.is_empty();
        let mut old = std::mem::take(&mut self.items);
        for (app, pinned, windows) in next {
            let was = old.iter().position(|i| i.app.id == app.id).map(|i| old.swap_remove(i));
            self.items.push(match was {
                Some(i) => {
                    let jumps = i.jumps.filter(|_| windows.len() <= i.windows.len());
                    Item { app, pinned, windows, jumps, ..i }
                }
                None => {
                    let born = Spring { to: 1.0, ..Spring::new(if first { 1.0 } else { 0.3 }) };
                    Item { app, pinned, windows, born, slide: Spring::new(0.0), jumps: None, calls: false }
                }
            });
        }
    }

    // All below is worked out for a bar at the bottom of a window that is
    // `wide` and TALL, and turned to the edge it is really at by `out`.

    /// It stands at a side of the screen.
    fn upright(&self) -> bool {
        matches!(self.edge, Edge::Left | Edge::Right)
    }

    /// How large the window is.
    fn window(&self) -> (f32, f32) {
        if self.upright() { (SIDE, self.wide) } else { (self.wide, TALL) }
    }

    /// Where something of the bar really is.
    fn out(&self, r: D2D_RECT_F) -> D2D_RECT_F {
        let (near, far) = (TALL - r.bottom, TALL - r.top);
        match self.edge {
            Edge::Top => D2D_RECT_F { top: near, bottom: far, ..r },
            Edge::Left => D2D_RECT_F { left: near, right: far, top: r.left, bottom: r.right },
            Edge::Right => D2D_RECT_F { left: SIDE - far, right: SIDE - near, top: r.left, bottom: r.right },
            _ => r,
        }
    }

    /// The way back, for the mouse: along the bar, and across.
    fn along(&self, (x, y): (f32, f32)) -> (f32, f32) {
        match self.edge {
            Edge::Top => (x, TALL - y),
            Edge::Left => (y, TALL - x),
            Edge::Right => (y, TALL - SIDE + x),
            _ => (x, y),
        }
    }

    /// Where a panel of this size goes: its middle at `u` along the bar, and
    /// `off` away from the edge.
    fn beside(&self, u: f32, off: f32, (w, h): (f32, f32)) -> D2D_RECT_F {
        let mid = |size: f32| (u - size / 2.0).min(self.wide - size - 12.0).max(12.0);
        match self.edge {
            Edge::Top => rect(mid(w), off, w, h),
            Edge::Left => rect(off, mid(h), w, h),
            Edge::Right => rect(SIDE - off - w, mid(h), w, h),
            _ => rect(mid(w), TALL - off - h, w, h),
        }
    }

    /// A panel and the gap between it and the bar.
    fn reach(&self, r: D2D_RECT_F, by: f32) -> D2D_RECT_F {
        match self.edge {
            Edge::Top => D2D_RECT_F { top: r.top - by, ..r },
            Edge::Left => D2D_RECT_F { left: r.left - by, ..r },
            Edge::Right => D2D_RECT_F { right: r.right + by, ..r },
            _ => D2D_RECT_F { bottom: r.bottom + by, ..r },
        }
    }

    /// From there it comes, in pixels.
    fn way(&self) -> (f32, f32) {
        let deep = (self.high() + self.below() + 6.0) * self.k;
        match self.edge {
            Edge::Top => (0.0, -deep),
            Edge::Left => (-deep, 0.0),
            Edge::Right => (deep, 0.0),
            _ => (0.0, deep),
        }
    }

    /// How far panels are from the edge.
    fn off(&self) -> f32 {
        self.below() + self.low() + 8.0
    }

    /// A taskbar from edge to edge, instead of the pills of the dock.
    fn full(&self) -> bool {
        !matches!(self.wish.bar.style, Bar::Dock | Bar::Off)
    }

    fn hide(&self) -> Hide {
        if self.full() { self.wish.bar.hide } else { self.wish.dock.hide }
    }

    /// Between it and the edge of the screen.
    fn below(&self) -> f32 {
        if self.full() { self.wish.bar.margin.min(40) as f32 } else { BELOW }
    }

    fn asked(&self) -> f32 {
        if self.full() {
            return (self.wish.bar.icons.clamp(16, 64) as f32).min(self.high() - 8.0);
        }
        self.wish.dock.size.clamp(28, 96) as f32
    }

    /// Around the icons.
    fn pad(&self) -> f32 {
        if self.full() {
            return 8.0;
        }
        self.wish.dock.pad.clamp(2, 40) as f32
    }

    /// How much larger the icon under the mouse gets, in parts of one.
    fn grows(&self) -> f32 {
        if self.full() { 0.0 } else { self.wish.dock.grow.clamp(100, 220) as f32 / 100.0 - 1.0 }
    }

    fn tray(&self) -> Tray {
        if self.full() { Tray::Corner } else { self.wish.dock.tray }
    }

    /// The Start button of a bar from edge to edge, and its width.
    fn start_wide(&self) -> f32 {
        if self.full() { (self.high() - 4.0).min(56.0) } else { 0.0 }
    }

    fn start(&self) -> Option<D2D_RECT_F> {
        let (w, p) = (self.start_wide(), self.pill());
        let (_, all) = self.rest();
        self.full().then(|| rect(self.middle(all) - all / 2.0 - w - 2.0, p.top + 4.0, w, self.high() - 8.0))
    }

    /// How the icons and the small pill share the screen. The icons are in
    /// the middle, and move over for the small pill before they get smaller.
    fn fit(&self) -> Fit {
        let (asked, pad, n) = (self.asked(), self.pad(), self.items.len().max(1) as f32);
        if self.full() {
            let edge = self.wish.bar.margin.min(40) as f32;
            let right = self.second_width() + edge + 12.0;
            let room = (self.wide - right - edge - self.lead() - self.start_wide() - 20.0).max(40.0);
            let gap = (room / (n * asked) - 1.0).clamp(TIGHT, (16.0 / asked).max(GAP));
            return Fit { size: asked.min(room / (n * (1.0 + gap))), gap, push: 0.0, right };
        }
        let right = match (self.wish.dock.tray, self.second_width()) {
            (Tray::Off, _) | (_, 0.0) => 12.0,
            (Tray::Corner, w) => w + 24.0,
            (Tray::Beside, w) => w + 20.0,
        };
        let room = (self.wide - self.lead() - right - 2.0 * pad).max(40.0);
        let gap = (room / (n * asked) - 1.0).clamp(TIGHT, GAP);
        let size = asked.min(room / (n * (1.0 + gap)));
        // Growing pushes the others away, as far as there is room.
        let cell = size * (1.0 + gap);
        let push = ((room - n * cell) / (REACH * cell)).max(0.0);
        Fit { size, gap, push, right }
    }

    /// The size of an icon: as asked for, or what fits on the screen.
    fn size(&self) -> f32 {
        self.fit().size
    }

    fn high(&self) -> f32 {
        if self.full() {
            return self.wish.bar.height.clamp(32, 96) as f32;
        }
        self.size() + 2.0 * self.pad()
    }

    fn lens(&self) -> Lens {
        let f = self.fit();
        let most = self.grows().min(if self.full() { 0.0 } else { f.push + 0.14 });
        Lens { mouse: self.focus, more: most * self.near.at.max(0.0), push: f.push, reach: REACH * f.size * (1.0 + f.gap) }
    }

    /// The middle of the row, when it is `all` wide.
    fn middle(&self, all: f32) -> f32 {
        let f = self.fit();
        if self.full() {
            let (edge, start) = (self.wish.bar.margin.min(40) as f32 + 6.0, self.start_wide() + 2.0);
            let first = edge + self.lead() + start + all / 2.0;
            // Together with the Start button they are in the middle.
            return if self.left { first } else { ((self.wide + start) / 2.0).min(self.wide - f.right - all / 2.0).max(first) };
        }
        let grows = self.grows().min(f.push) * REACH * f.size * (1.0 + f.gap) / 2.0;
        let half = all / 2.0 + self.pad() + grows;
        let most = self.wide - f.right - half;
        (self.wide / 2.0).min(most).max((self.lead() + half).min((self.wide / 2.0).max(self.lead() + half)))
    }

    /// The middle of each icon at rest, and how wide all of them are.
    fn rest(&self) -> (Vec<f32>, f32) {
        let f = self.fit();
        let cell = f.size * (1.0 + f.gap);
        let born = |i: &Item| i.born.at.clamp(0.0, 1.0);
        let all: f32 = self.items.iter().map(|i| cell * born(i)).sum();
        let mut x = self.middle(all) - all / 2.0;
        let middles = self.items.iter().map(|i| {
            let w = cell * born(i);
            x += w;
            x - w / 2.0
        });
        (middles.collect(), all)
    }

    /// Where an icon is now.
    fn icon(&self, i: usize, middle: f32) -> D2D_RECT_F {
        let (lens, item) = (self.lens(), &self.items[i]);
        let s = self.size() * lens.size(middle) * item.born.at.clamp(0.0, 1.0);
        let jump = item.jumps.map_or(0.0, |j| {
            let t = j.elapsed().as_secs_f32();
            (PI * t / 0.42).sin().abs() * self.size() * 0.42 * (1.0 - t / 2.6).max(0.0)
        });
        let under = if self.full() { (self.high() - self.size()) / 2.0 } else { self.pad() };
        // Not out of a bar that is not much larger.
        let jump = if self.full() { jump.min(under + 6.0) } else { jump };
        let bottom = TALL - self.below() - under - jump;
        rect(lens.place(middle) + item.slide.at - s / 2.0, bottom - s, s, s)
    }

    /// The pill of icons.
    fn pill(&self) -> D2D_RECT_F {
        if self.full() {
            let m = self.below();
            return rect(m, TALL - m - self.high(), self.wide - 2.0 * m, self.high());
        }
        let (_, all) = self.rest();
        let (lens, m, f) = (self.lens(), self.middle(all), self.fit());
        let half = all / 2.0 + self.pad() - f.size * f.gap / 2.0;
        let (l, r) = (lens.place(m - half), lens.place(m + half));
        let h = self.high();
        rect(l, TALL - self.below() - h, r - l, h)
    }

    /// What lies at one of its ends, and how long each part is there.
    fn parts(&self, left: bool) -> Vec<(Piece, f32)> {
        if self.tray() == Tray::Off {
            return vec![];
        }
        let (stacked, upright) = (self.stacked(), self.upright());
        let long = |p: Piece| match p {
            Piece::Stats if self.wish.dock.stats => LOADS as f32 * self.load_one() + 4.0,
            Piece::Tray if !self.small.is_empty() => 28.0,
            Piece::Signs => self.status.symbols().len() as f32 * self.sign() + 12.0,
            Piece::Clock if upright => if self.clock.1.is_empty() { 34.0 } else { 52.0 },
            Piece::Clock => {
                let more = if self.wish.dock.seconds { 20.0 } else { 0.0 };
                match (stacked, self.clock.1.is_empty()) {
                    (true, false) => 80.0 + more,
                    (true, true) => 64.0 + more,
                    _ => 54.0 + more + self.clock.1.len() as f32 * 6.0,
                }
            }
            Piece::Music if self.track.is_some() => if upright { 48.0 } else { 188.0 },
            Piece::Weather if self.sky.is_some() => if upright { 48.0 } else { 64.0 },
            _ => 0.0,
        };
        let all = if left { &self.wish.dock.left } else { &self.wish.dock.right };
        all.iter().map(|p| (*p, long(*p))).filter(|p| p.1 > 0.0).collect()
    }

    /// With enough height the small pill is as tall as the dock, with the date
    /// below the time.
    fn stacked(&self) -> bool {
        self.upright() || if self.full() { self.high() >= 44.0 } else { self.asked() + 2.0 * self.pad() >= 58.0 }
    }

    /// How tall the small pill is.
    fn low(&self) -> f32 {
        if self.full() { self.high() } else if self.stacked() { self.high().max(LOW) } else { LOW }
    }

    /// The width of one sign for network, sound and battery.
    fn sign(&self) -> f32 {
        if self.stacked() { 28.0 } else { 24.0 }
    }

    /// The width of one load.
    fn load_one(&self) -> f32 {
        if self.upright() { 46.0 } else if self.stacked() { 38.0 } else { LOAD }
    }

    fn group_width(&self, left: bool) -> f32 {
        let all: f32 = self.parts(left).iter().map(|p| p.1).sum();
        if all > 0.0 { all + 12.0 } else { 0.0 }
    }

    fn second_width(&self) -> f32 {
        self.group_width(false)
    }

    /// What the group at the left end takes from the icons.
    fn lead(&self) -> f32 {
        match (self.group_width(true), self.tray()) {
            (0.0, _) => if self.full() { 0.0 } else { 12.0 },
            (w, Tray::Beside) => w + 20.0,
            (w, _) => w + if self.full() { 6.0 } else { 24.0 },
        }
    }

    /// The pill at one of its ends, as at the bottom.
    fn group(&self, left: bool) -> Option<D2D_RECT_F> {
        let all = self.group_width(left);
        let x = match (self.tray(), left) {
            _ if all == 0.0 => return None,
            (_, true) if self.full() => self.below() + 2.0,
            (_, false) if self.full() => self.wide - all - self.below() - 2.0,
            (Tray::Beside, true) => self.pill().left - 8.0 - all,
            (Tray::Beside, false) => self.pill().right + 8.0,
            (_, true) => 12.0,
            _ => self.wide - all - 12.0,
        };
        let low = self.low();
        Some(rect(x, TALL - self.below() - low, all, low))
    }

    /// All parts of both, as at the bottom.
    fn pieces(&self) -> Vec<(Piece, D2D_RECT_F)> {
        let mut all = vec![];
        for left in [true, false] {
            let Some(g) = self.group(left) else { continue };
            let mut x = g.left + 6.0;
            for (p, long) in self.parts(left) {
                all.push((p, rect(x, g.top + 4.0, long, g.bottom - g.top - 8.0)));
                x += long;
            }
        }
        all
    }

    fn piece(&self, p: Piece) -> Option<D2D_RECT_F> {
        self.pieces().into_iter().find(|x| x.0 == p).map(|x| x.1)
    }

    /// The middle of a part along the bar.
    fn over(&self, p: Piece) -> f32 {
        self.piece(p).map_or(self.wide, |r| (r.left + r.right) / 2.0)
    }

    /// Where the small icons are when they are open.
    fn shelf(&self) -> D2D_RECT_F {
        let n = self.small.len();
        let (w, h) = (n.clamp(1, ACROSS) as f32 * SMALL + 12.0, n.div_ceil(ACROSS) as f32 * SMALL + 12.0);
        self.beside(self.over(Piece::Tray), self.off(), (w, h))
    }

    fn small_at(&self, i: usize) -> D2D_RECT_F {
        let s = self.shelf();
        rect(s.left + 6.0 + (i % ACROSS) as f32 * SMALL, s.top + 6.0 + (i / ACROSS) as f32 * SMALL, SMALL, SMALL)
    }

    /// Where the calendar is when it is open: above the clock.
    fn month(&self) -> D2D_RECT_F {
        let at = if self.tray() == Tray::Corner && !self.upright() && self.over(Piece::Clock) > self.wide / 2.0 { self.wide } else { self.over(Piece::Clock) };
        self.beside(at, self.off(), (calendar::WIDE, calendar::TALL))
    }

    /// The sign for sound, as at the bottom, and the panel above it.
    fn sound(&self) -> Option<D2D_RECT_F> {
        let signs = self.piece(Piece::Signs)?;
        self.status.volume?;
        Some(rect(signs.left + 6.0 + self.sign(), signs.top, self.sign(), signs.bottom - signs.top))
    }

    fn mixing(&self) -> D2D_RECT_F {
        let Some(s) = self.sound() else { return rect(0.0, 0.0, 0.0, 0.0) };
        self.beside((s.left + s.right) / 2.0, self.off(), (mixer::WIDE, self.mixer.tall()))
    }

    /// The line the hand is on.
    fn tuning(&self) -> Option<usize> {
        match self.pressed {
            Some(Spot::Voice(mixer::Part::Line(i))) => Some(i),
            _ => None,
        }
    }

    /// The files of the program behind an icon, as sound knows them.
    fn files(&self, i: usize) -> Vec<String> {
        let item = &self.items[i];
        let mut all: Vec<String> = item.windows.iter().filter_map(|h| self.known.get(h)).map(|k| k.1.clone()).collect();
        all.push(item.app.file.clone());
        all.retain(|f| !f.is_empty());
        all.sort();
        all.dedup();
        all
    }

    /// The windows above an icon, and the way there.
    fn peeking(&self) -> D2D_RECT_F {
        self.reach(self.peek.place, 12.0 + self.size() * self.lens().more)
    }

    /// Everything the mouse can be on.
    fn areas(&self) -> Vec<D2D_RECT_F> {
        let p = self.pill();
        // Down to the edge: nobody aims for the gap. Up to where icons grow.
        let up = self.size() * self.lens().more;
        let mut all = vec![self.out(rect(p.left - 4.0, p.top - up, p.right - p.left + 8.0, TALL - p.top + up))];
        for s in [true, false].into_iter().filter(|_| !self.full()).filter_map(|l| self.group(l)) {
            all.push(self.out(rect(s.left, s.top, s.right - s.left, TALL - s.top)));
        }
        if self.more.to > 0.0 {
            all.push(self.reach(self.shelf(), 8.0));
        }
        if self.popup.open {
            all.push(self.popup.place);
        }
        if self.calendar.open {
            all.push(self.reach(self.month(), 8.0));
        }
        if self.mixer.open {
            all.push(self.reach(self.mixing(), 8.0));
        }
        if self.peek.open {
            all.push(self.peeking());
        }
        all
    }

    fn at(&self, x: f32, y: f32) -> Option<Spot> {
        if self.popup.open && inside(self.popup.place, x, y) {
            return self.popup.at(x, y).map(Spot::Choice);
        }
        if self.calendar.open && inside(self.month(), x, y) {
            return Some(Spot::Day(Calendar::at(self.month(), x, y)));
        }
        if self.mixer.open && inside(self.mixing(), x, y) {
            return Some(Spot::Voice(self.mixer.at(self.mixing(), x, y)));
        }
        if self.peek.open && inside(self.peek.place, x, y) {
            return self.peek.at(x, y).map(|(i, cross)| Spot::Window(i, cross));
        }
        if self.more.to > 0.0 && inside(self.shelf(), x, y) {
            return (0..self.small.len()).find(|i| inside(self.small_at(*i), x, y)).map(Spot::Small);
        }
        let (x, y) = self.along((x, y));
        for left in [true, false] {
            let Some(all) = self.group(left).filter(|a| y >= a.top) else { continue };
            let on = |r: &D2D_RECT_F| (r.left..r.right).contains(&x);
            if self.sound().is_some_and(|r| on(&r)) {
                return Some(Spot::Sound);
            }
            if let Some((p, _)) = self.pieces().into_iter().find(|p| on(&p.1)) {
                return Some(match p {
                    Piece::Stats => Spot::Stats,
                    Piece::Tray => Spot::More,
                    Piece::Signs => Spot::Quick,
                    Piece::Clock => Spot::Clock,
                    Piece::Music => Spot::Music,
                    Piece::Weather => Spot::Weather,
                });
            }
            if inside(all, x, y) {
                return Some(Spot::Pill);
            }
        }
        let p = self.pill();
        if self.start().is_some_and(|r| y >= p.top && (r.left..r.right + 2.0).contains(&x) || self.left && y >= p.top && x < r.right) {
            return Some(Spot::Start);
        }
        if !(p.left - 4.0..p.right + 4.0).contains(&x) {
            return None;
        }
        // Half of the gap belongs to each neighbour.
        let half = self.size() * self.fit().gap / 2.0;
        let (middles, _) = self.rest();
        let on = |i: usize| {
            let r = self.icon(i, middles[i]);
            (r.left - half..r.right + half).contains(&x) && y >= if self.full() { p.top } else { r.top - 2.0 }
        };
        (0..self.items.len()).find(|i| on(*i)).map(Spot::App).or((y >= p.top).then_some(Spot::Pill))
    }

    fn tick(&mut self) -> bool {
        let t = unsafe { GetLocalTime() };
        let date = match self.wish.dock.date {
            Dates::Words => format!("{} {} {}", &DAYS[t.wDayOfWeek as usize % 7][..3], t.wDay, &MONTHS[(t.wMonth as usize + 11) % 12][..3]),
            Dates::Numbers => format!("{:02}.{:02}.{}", t.wDay, t.wMonth, t.wYear),
            Dates::Iso => format!("{}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
            Dates::Off => String::new(),
        };
        let mut time = clock_text(t.wHour, t.wMinute, self.wish.hours24);
        if self.wish.dock.seconds {
            // Before what stands behind the time, as in 2:11 PM.
            let at = time.find(' ').unwrap_or(time.len());
            time.insert_str(at, &format!(":{:02}", t.wSecond));
        }
        let now = (time, date);
        now != std::mem::replace(&mut self.clock, now.clone())
    }

    /// The colors, on the one that was chosen for the dock.
    fn skin(&self) -> Skin {
        let skin = theme::skin(SHEET);
        if self.full() {
            return skin.over(solid(self.dye.0));
        }
        colors::parse(&self.wish.dock.color).map_or(skin, |[r, g, b]| skin.over(D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }))
    }

    fn draw(&self, layer: &Layer, art: &Art) -> Result<()> {
        let c = &layer.canvas;
        c.frame(|| {
            let skin = &self.skin();
            let clear = self.wish.bar.opacity.clamp(20, 100) as f32 / 100.0;
            // What has text on it must not get lost on the wallpaper. Dark
            // signs would be lost on a dark one too.
            let low = faded(skin.base, skin.pill(clear));
            let (ink, line) = (if skin.is_light() { low } else { faded(skin.base, clear) }, skin.mark(0.11));
            let p = self.pill();
            let full = self.full();
            let (ink, line, low) = if full {
                let a = match self.wish.bar.style {
                    _ if self.dye.1 => 1.0,
                    Bar::Tint => self.wish.bar.opacity.min(100) as f32 / 100.0,
                    // There is glass on the main monitor only.
                    _ if self.seat > 0 => 0.9,
                    // Glass lies behind it.
                    _ => 0.0,
                };
                (faded(skin.base, a.max(0.005)), skin.mark(if a > 0.0 && self.below() > 0.0 { 0.11 } else { 0.0 }), faded(skin.base, 0.0))
            } else {
                (ink, line, low)
            };
            let round = match self.wish.bar.radius {
                _ if full && self.below() == 0.0 => 0.0,
                r if full => (r as f32).min(self.high() / 2.0),
                // As round as the icons in it, and the space around them.
                0 => (self.size() * 0.23 + self.pad()).min(self.high() / 2.0),
                r => (r as f32).min(self.high() / 2.0),
            };
            c.pill(self.out(p), round, ink)?;
            c.outline(self.out(p), round, 1.0, line)?;
            let (middles, _) = self.rest();
            if let Some(r) = self.start().map(|r| self.out(r)) {
                if self.spot == Some(Spot::Start) || self.started {
                    c.pill(r, 6.0, skin.mark(if self.pressed == Some(Spot::Start) { 0.14 } else { 0.08 }))?;
                }
                let s = (self.high() * 0.2).clamp(8.0, 12.0);
                let (x, y) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                for (i, j) in [(-1.0, -1.0), (0.0, -1.0), (-1.0, 0.0), (0.0, 0.0)] {
                    c.pill(rect(x + i * (s + 1.0) + 0.5, y + j * (s + 1.0) + 0.5, s, s), 2.0, skin.accent)?;
                }
            }
            // What is dragged lies above the others.
            let held = self.drag.filter(|d| d.2).map(|d| d.0);
            let order = (0..self.items.len()).filter(|i| Some(*i) != held).chain(held);
            for i in order {
                let (item, mut r) = (&self.items[i], self.icon(i, middles[i]));
                if held == Some(i) {
                    let half = (r.right - r.left) / 2.0;
                    let u = self.along(self.mouse).0;
                    (r.left, r.right) = (u - half, u + half);
                }
                if self.pressed == Some(Spot::App(i)) && held.is_none() {
                    let s = (r.right - r.left) * 0.04;
                    r = D2D_RECT_F { left: r.left + s, top: r.top + 2.0 * s, right: r.right - s, bottom: r.bottom };
                }
                let front = item.windows.contains(&art.front);
                if full && held != Some(i) {
                    let a = if self.spot == Some(Spot::App(i)) { 0.12 } else if front { 0.09 } else { 0.0 };
                    if a > 0.0 {
                        let s = (self.high() - self.size() - 6.0).clamp(4.0, 12.0) / 2.0;
                        let half = (self.size() * self.fit().gap / 2.0 - 1.0).min(s + 2.0);
                        c.pill(self.out(rect(middles[i] - self.size() / 2.0 - half, p.top + 3.0, self.size() + 2.0 * half, self.high() - 6.0)), 6.0, skin.mark(a))?;
                    }
                }
                match art.icons.get(&item.app.id) {
                    Some(b) => c.show(b, self.out(r), 1.0),
                    None => c.pill(self.out(r), (r.right - r.left) * 0.23, skin.mark(0.07))?,
                }
                if !item.windows.is_empty() || item.calls {
                    let (w, x) = (if front { 14.0 } else { 4.0 }, (r.left + r.right) / 2.0);
                    let color = if item.calls { skin.call(art.accent) } else { skin.mark(if front { 0.95 } else { 0.55 }) };
                    c.pill(self.out(rect(x - w / 2.0, TALL - self.below() - 4.5, w, 3.0)), 1.5, color)?;
                }
            }
            for all in [true, false].into_iter().filter_map(|l| self.group(l)) {
                let round = if full { 10.0 } else if self.stacked() { round } else { LOW / 2.0 };
                c.pill(self.out(all), round, low)?;
                c.outline(self.out(all), round, 1.0, line)?;
            }
            let round = if full { 10.0 } else if self.stacked() { round } else { LOW / 2.0 };
            for (p, r) in self.pieces() {
                self.draw_piece(c, p, r, round, art, skin)?;
            }
            if self.more.at > 0.01 {
                let s = self.shelf();
                c.veil((self.more.at * 1.8).min(1.0), (1.0 - self.more.at) * 6.0, || {
                    c.pill(s, 14.0, skin.base)?;
                    c.outline(s, 14.0, 1.0, line)?;
                    for (i, small) in self.small.iter().enumerate() {
                        let r = self.small_at(i);
                        if self.spot == Some(Spot::Small(i)) {
                            c.pill(rect(r.left + 2.0, r.top + 2.0, SMALL - 4.0, SMALL - 4.0), 8.0, skin.mark(0.09))?;
                        }
                        if let Some(icon) = &small.icon {
                            let b = c.bitmap(&icon.px, icon.w, icon.h)?;
                            c.show(&b, rect(r.left + 9.0, r.top + 9.0, 18.0, 18.0), 1.0);
                        }
                    }
                    Ok(())
                })?;
            }
            self.draw_label(c, &middles)?;
            let over = match self.spot {
                Some(Spot::Window(i, cross)) => Some((i, cross)),
                _ => None,
            };
            self.peek.draw(c, over, art.front, skin)?;
            let day = match self.spot {
                Some(Spot::Day(p)) => Some(p),
                _ => None,
            };
            self.calendar.draw(c, self.month(), day, skin)?;
            let part = match self.spot {
                Some(Spot::Voice(p)) => Some(p),
                _ => None,
            };
            self.mixer.draw(c, self.mixing(), part, self.tuning(), skin, |id, r| art.icons.get(id).map(|b| c.show(b, r, 1.0)).is_some())?;
            let chosen = match self.spot {
                Some(Spot::Choice(i)) => Some(i),
                _ => None,
            };
            self.popup.draw(c, &theme::skin(SHEET), chosen, self.pressed.is_some(), |id, r| Ok(if let Some(b) = art.icons.get(id) { c.show(b, r, 1.0) }))
        })
    }

    fn draw_label(&self, c: &Canvas, middles: &[f32]) -> Result<()> {
        if self.label.at < 0.02 {
            return Ok(());
        }
        let loud = self.loud.as_ref().filter(|l| l.2.elapsed() < LOUD);
        let sky;
        let (text, over) = match self.named {
            Some(Spot::App(i)) if i < self.items.len() && loud.is_some_and(|l| l.0 == self.items[i].app.id) => {
                (loud.map_or("", |l| l.1.as_str()), self.icon(i, middles[i]))
            }
            Some(Spot::App(i)) if i < self.items.len() => (self.items[i].app.name.as_str(), self.icon(i, middles[i])),
            Some(Spot::Weather) if self.sky.is_some() => {
                sky = self.sky.as_ref().unwrap().text();
                (sky.as_str(), self.piece(Piece::Weather).unwrap_or(rect(0.0, 0.0, 0.0, 0.0)))
            }
            Some(Spot::Small(i)) if i < self.small.len() => (self.small[i].tip.lines().next().unwrap_or(""), self.small_at(i)),
            _ => return Ok(()),
        };
        if text.is_empty() {
            return Ok(());
        }
        let wide = c.line_width(text, 12.5, 400)?.min(320.0) + 22.0;
        let r = if matches!(self.named, Some(Spot::Small(_))) {
            rect((over.left + over.right - wide) / 2.0, (over.top - 38.0).max(2.0), wide, 28.0)
        } else {
            self.beside((over.left + over.right) / 2.0, TALL - over.top + 10.0, (wide, 28.0))
        };
        let skin = theme::skin(SHEET);
        c.veil(self.label.at.min(1.0), 0.0, || {
            c.pill(r, 9.0, skin.raised)?;
            c.outline(r, 9.0, 1.0, skin.mark(0.1))?;
            c.line(text, 12.5, 400, Align::Left, rect(r.left + 11.0, r.top - 0.5, wide - 20.0, 28.0), skin.ink(0.94))
        })
    }

    /// One part beside the apps. `r` is where it is at the bottom.
    fn draw_piece(&self, c: &Canvas, p: Piece, r: D2D_RECT_F, round: f32, art: &Art, skin: &Skin) -> Result<()> {
        let at = self.out(r);
        let (wide, tall) = (at.right - at.left, at.bottom - at.top);
        let bend = (round - 4.0).min(tall / 2.0).min(wide / 2.0);
        let ink = if skin.own { skin.text } else { skin.ink(0.92) };
        let dull = if skin.own { ink } else { skin.ink(0.62) };
        let spot = match p {
            Piece::Stats => Spot::Stats,
            Piece::Tray => Spot::More,
            Piece::Signs => Spot::Quick,
            Piece::Clock => Spot::Clock,
            Piece::Music => Spot::Music,
            Piece::Weather => Spot::Weather,
        };
        let mark = |s: Spot| skin.mark(if self.pressed == Some(s) { 0.14 } else { 0.08 });
        if self.spot == Some(spot) {
            c.pill(at, bend, mark(spot))?;
        }
        // One of several things in a row: where, and its middle.
        let cell = |from: f32, long: f32| {
            let r = self.out(rect(r.left + from, r.top, long, r.bottom - r.top));
            (r, (r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0)
        };
        let (x, y) = ((at.left + at.right) / 2.0, (at.top + at.bottom) / 2.0);
        match p {
            Piece::Stats => {
                for (i, (name, share)) in loads(self.reading.as_ref()).into_iter().enumerate() {
                    let one = self.load_one();
                    let (at, x, y) = cell(if self.upright() { 2.0 } else { 6.0 } + i as f32 * one, if self.upright() { one } else { one - 8.0 });
                    let text = share.map_or("\u{2013}".into(), |s| format!("{:.0}", s * 100.0));
                    let bar = if self.stacked() {
                        c.line(name, 10.0, 400, Align::Center, rect(x - 17.0, y - 21.0, 34.0, 14.0), dull)?;
                        c.line(&text, 14.0, 600, Align::Center, rect(x - 17.0, y - 7.0, 34.0, 18.0), ink)?;
                        rect(x - 13.0, y + 15.0, 26.0, 3.0)
                    } else {
                        c.line(name, 10.0, 400, Align::Left, rect(at.left, y - 13.0, 28.0, 14.0), dull)?;
                        c.line(&text, 11.0, 600, Align::Right, rect(at.right - 24.0, y - 13.0, 24.0, 14.0), ink)?;
                        rect(at.left, y + 4.0, at.right - at.left, 3.0)
                    };
                    c.pill(bar, 1.5, skin.mark(0.16))?;
                    if let Some(s) = share.filter(|s| *s > 0.01) {
                        let color = if s > 0.9 { skin.bad } else { skin.accent };
                        c.pill(D2D_RECT_F { right: bar.left + ((bar.right - bar.left) * s.min(1.0)).max(3.0), ..bar }, 1.5, color)?;
                    }
                }
                Ok(())
            }
            Piece::Tray => {
                // Towards where they open.
                let signs = match self.edge {
                    Edge::Top => ['\u{E70E}', '\u{E70D}'],
                    Edge::Left => ['\u{E76B}', '\u{E76C}'],
                    Edge::Right => ['\u{E76C}', '\u{E76B}'],
                    _ => ['\u{E70D}', '\u{E70E}'],
                };
                c.glyph(signs[if self.more.to > 0.0 { 0 } else { 1 }], 10.0, at, if skin.own { ink } else { skin.ink(0.75) })
            }
            Piece::Signs => {
                if let Some(r) = self.sound().filter(|_| self.spot == Some(Spot::Sound) || self.mixer.open) {
                    c.pill(self.out(r), 12.0, mark(Spot::Sound))?;
                }
                for (i, s) in self.status.symbols().into_iter().enumerate() {
                    c.glyph(s, if self.stacked() { 18.0 } else { 15.0 }, cell(6.0 + i as f32 * self.sign(), self.sign()).0, ink)?;
                }
                Ok(())
            }
            Piece::Clock => {
                let (time, date) = &self.clock;
                if !self.stacked() {
                    let r = rect(at.left + 8.0, at.top - 1.0, wide - 16.0, tall + 2.0);
                    c.line(date, 12.0, 400, Align::Left, r, dull)?;
                    return c.line(time, 13.0, 600, if date.is_empty() { Align::Center } else { Align::Right }, r, ink);
                }
                // As large as there is room for.
                let fit = |text: &str, most: f32| ((wide - 4.0) / (text.chars().count().max(1) as f32 * 0.55)).min(most);
                if date.is_empty() {
                    return c.line(time, fit(time, 17.0), 600, Align::Center, rect(at.left - 4.0, y - 12.0, wide + 8.0, 24.0), ink);
                }
                c.line(time, fit(time, 17.0), 600, Align::Center, rect(at.left - 4.0, y - 21.0, wide + 8.0, 24.0), ink)?;
                c.line(date, fit(date, 11.5), 400, Align::Center, rect(at.left - 4.0, y + 2.0, wide + 8.0, 18.0), dull)
            }
            Piece::Music => {
                let Some(t) = &self.track else { return Ok(()) };
                let size = (tall - 8.0).min(wide - 8.0).clamp(16.0, 36.0);
                let left = if self.upright() { x - size / 2.0 } else { at.left + 6.0 };
                let r = rect(left, y - size / 2.0, size, size);
                match &art.cover {
                    Some((_, b)) => c.show_round(b, r, 7.0, if t.playing { 1.0 } else { 0.55 })?,
                    None => {
                        c.pill(r, 7.0, skin.mark(0.1))?;
                        c.glyph('\u{E8D6}', size * 0.45, r, dull)?;
                    }
                }
                if self.spot == Some(Spot::Music) {
                    c.pill(r, 7.0, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.5 })?;
                    c.glyph(if t.playing { '\u{E769}' } else { '\u{E768}' }, 14.0, r, paint::WHITE)?;
                }
                if self.upright() {
                    return Ok(());
                }
                let (left, room) = (r.right + 9.0, at.right - r.right - 17.0);
                if tall < 32.0 || t.artist.is_empty() {
                    return c.line(&t.title, 12.5, 600, Align::Left, rect(left, y - 10.0, room, 20.0), ink);
                }
                c.line(&t.title, 12.5, 600, Align::Left, rect(left, y - 17.0, room, 18.0), ink)?;
                c.line(&t.artist, 11.5, 400, Align::Left, rect(left, y, room, 16.0), dull)
            }
            Piece::Weather => {
                let Some(s) = &self.sky else { return Ok(()) };
                let text = format!("{}\u{B0}", s.now);
                if self.upright() {
                    weather::draw(c, s.kind, rect(x - 11.0, y - 20.0, 22.0, 22.0), ink, skin.accent)?;
                    return c.line(&text, 12.5, 600, Align::Center, rect(x - 18.0, y + 2.0, 38.0, 18.0), ink);
                }
                weather::draw(c, s.kind, rect(at.left + 6.0, y - 11.0, 22.0, 22.0), ink, skin.accent)?;
                c.line(&text, 13.0, 600, Align::Left, rect(at.left + 33.0, y - 11.0, wide - 34.0, 22.0), ink)
            }
        }
    }

    /// The menu of an icon, or of the free part of a pill.
    fn menu(&mut self, of: Spot) {
        let mut head = None;
        let rows = match of {
            Spot::App(i) => {
                let Some(item) = self.items.get(i) else { return };
                let id = item.app.id.clone();
                let mut rows = vec![row(Do::Open(id.clone()), '\u{E8A7}', if item.windows.is_empty() { "Open" } else { "New window" })];
                let file = Some(item.app.file.clone()).filter(|f| !f.is_empty() && !item.app.title.contains('!'));
                if games::is(&id) {
                    // One at a time, and its launcher starts it.
                    rows.clear();
                    if item.windows.is_empty() {
                        rows.push(row(Do::Open(id.clone()), '\u{E768}', "Play"));
                    }
                    rows.extend(file.map(|f| row(Do::Open(f), '\u{E838}', "Open its folder")));
                } else {
                    rows.push(row(Do::Admin(id.clone()), '\u{E7EF}', "Run as administrator"));
                    rows.extend(file.map(|f| row(Do::Reveal(f), '\u{E838}', "Open file location")));
                }
                rows.push(match item.pinned {
                    true => row(Do::Pin(id), '\u{E77A}', if self.full() { "Unpin" } else { "Remove from dock" }),
                    false => row(Do::Pin(id), '\u{E718}', if self.full() { "Pin" } else { "Keep in dock" }),
                });
                match item.windows.len() {
                    0 => {}
                    1 => rows.push(row(Do::Close(item.windows.clone()), '\u{E711}', "Close window")),
                    n => rows.push(row(Do::Close(item.windows.clone()), '\u{E711}', &format!("Close {n} windows"))),
                }
                if !item.windows.is_empty() {
                    rows.push(row(Do::End(item.windows.clone()), '\u{E733}', "End task"));
                }
                if let Some(about) = self.about(i) {
                    if crate::skins::known(about.app()) {
                        rows.push(row(Do::Look(about.app().into()), '\u{E790}', "App look"));
                    }
                    rows.push(row(Do::Windows(item.app.id.clone()), '\u{E7C4}', "Window options"));
                }
                rows.push(row(Do::Open("taskmgr.exe".into()), '\u{E9D9}', "Task Manager"));
                head = Some((item.app.name.clone(), item.app.id.clone()));
                rows
            }
            _ => {
                let mut rows = vec![row(Do::Open("taskmgr.exe".into()), '\u{E9D9}', "Task Manager")];
                if of == Spot::Start {
                    rows.push(row(Do::Open("explorer.exe".into()), '\u{E838}', "File Explorer"));
                    rows.push(row(Do::Open("wt.exe".into()), '\u{E756}', "Terminal"));
                }
                if of == Spot::Clock {
                    rows.push(row(Do::Open("ms-actioncenter:".into()), '\u{EA8F}', "Notifications"));
                }
                rows.push(row(Do::Open("ms-settings:".into()), '\u{E713}', "Windows settings"));
                rows.push(row(Do::Settings, '\u{E771}', if self.full() { "Taskbar settings" } else { "Dock settings" }));
                rows
            }
        };
        let (wide, h) = (216.0, popup::tall(rows.len()) + if head.is_some() { popup::HEAD } else { 0.0 });
        let (u, off) = match of {
            Spot::App(i) => {
                let r = self.icon(i, self.rest().0[i]);
                ((r.left + r.right) / 2.0, (TALL - r.top).max(self.below() + self.high()))
            }
            _ => (self.along(self.mouse).0, self.below() + self.high()),
        };
        let r = self.beside(u, off + 10.0, (wide, h));
        self.calendar.close();
        self.mixer.close();
        self.peek.close();
        self.popup.show(head, rows, wide, (r.left, r.top), self.room());
        self.more.to = 0.0;
    }

    fn about(&self, i: usize) -> Option<rules::About> {
        let item = self.items.get(i)?;
        rules::about(item.windows.first().map(|h| HWND(*h as _)), &item.app.file)
    }

    /// What may be different for the windows of a program, where its menu was.
    fn options(&mut self, i: usize) {
        use rules::What;
        let Some(about) = self.about(i) else { return };
        let all = [(What::Float, "Never tile this app"), (What::Plain, "Leave this app alone"), (What::Top, "Keep on top")];
        let sign = |on| if on { '\u{E73A}' } else { '\u{E739}' };
        let rows: Vec<_> = all.into_iter().filter(|a| about.may(a.0)).map(|(w, text)| row(Do::Rule(about.clone(), w), sign(about.on(w)), text)).collect();
        let (head, was) = (self.popup.head.clone(), self.popup.place);
        let h = popup::tall(rows.len()) + if head.is_some() { popup::HEAD } else { 0.0 };
        let top = if self.edge == Edge::Bottom { was.bottom - h } else { was.top };
        self.popup.show(head, rows, was.right - was.left, (was.left, top), self.room());
    }

    /// Where menus may be.
    fn room(&self) -> D2D_RECT_F {
        let (w, h) = self.window();
        if self.edge == Edge::Bottom { rect(8.0, 0.0, w - 16.0, h - 80.0) } else { rect(8.0, 8.0, w - 16.0, h - 16.0) }
    }

    /// Move what is dragged to the place the mouse is at.
    fn pull(&mut self) {
        let Some((i, from, _)) = self.drag else { return };
        let along = self.along(self.mouse).0;
        if (along - from).abs() > 16.0 {
            self.drag = Some((i, from, true));
        }
        let Some((i, from, true)) = self.drag else { return };
        let (middles, _) = self.rest();
        let lens = self.lens();
        let pins = self.items.iter().filter(|x| x.pinned).count();
        let near = |j: &usize| (lens.place(middles[*j]) - along).abs() as i32;
        let Some(to) = (0..pins).min_by_key(near).filter(|t| *t != i) else { return };
        let item = self.items.remove(i);
        self.items.insert(to, item);
        // Those that made room glide there.
        let (a, b) = (i.min(to), i.max(to));
        let step = middles[1] - middles[0];
        for j in (a..=b).filter(|j| *j != to) {
            self.items[j].slide.at += if to > i { step } else { -step };
        }
        self.drag = Some((to, from, true));
        self.pressed = Some(Spot::App(to));
    }

    fn keep_pins(&mut self) {
        let pins: Vec<String> = self.items.iter().filter(|i| i.pinned).map(|i| i.app.id.clone()).collect();
        self.wish.dock.pins = pins.clone();
        if let Some(w) = &mut *WISH.lock().unwrap() {
            w.dock.pins = pins.clone();
        }
        cmd::send(Cmd::Change("dock".into(), "pins".into(), pins.into()));
    }

    fn pin(&mut self, id: &str) {
        if let Some(i) = self.items.iter_mut().find(|i| i.app.id == id) {
            i.pinned = !i.pinned;
        }
        // Those that are only open come last.
        self.items.sort_by_key(|i| !i.pinned);
        self.items.retain(|i| i.pinned || !i.windows.is_empty());
        self.keep_pins();
    }

    /// A click on a program: start it, show it, or put it away.
    fn choose(&mut self, i: usize, new: bool) {
        let front = platform::front().0 as isize;
        let Some(item) = self.items.get_mut(i) else { return };
        item.calls = false;
        match in_front(&item.windows, front) {
            _ if new || item.windows.is_empty() => {
                // A double click means it once.
                if new || item.jumps.is_none_or(|j| j.elapsed() > Duration::from_millis(1500)) {
                    item.jumps = Some(Instant::now());
                    icons::launch(&item.app.id);
                }
            }
            // The windows above the icon are there to choose another one.
            Some(h) => shell::minimize(HWND(h as _)),
            None => tap::activate(HWND(item.windows[0] as _)),
        }
    }

    /// The icon that was pressed. It grows and moves under the mouse in the
    /// meantime, so another one may be there by now.
    fn meant(&self, pressed: Option<Spot>) -> Option<usize> {
        let near = (self.mouse.0 - self.down.0).abs() < 16.0 && (self.mouse.1 - self.down.1).abs() < 24.0;
        match pressed {
            Some(Spot::App(_)) if near => self.items.iter().position(|i| i.app.id == self.held),
            _ => None,
        }
    }

    fn order(&mut self, what: Do) {
        match what {
            Do::Open(id) => {
                if let Some(i) = self.items.iter_mut().find(|i| i.app.id == id) {
                    i.jumps = Some(Instant::now());
                }
                icons::launch(&id);
            }
            Do::Admin(id) => icons::launch_as_admin(&id),
            Do::Reveal(file) => icons::reveal(&file),
            Do::Pin(id) => self.pin(&id),
            Do::Close(all) => {
                for h in all {
                    shell::close(HWND(h as _));
                }
            }
            Do::End(all) => all.into_iter().for_each(icons::end),
            Do::Settings => crate::ui::ask_settings(),
            Do::Windows(id) => {
                if let Some(i) = self.items.iter().position(|i| i.app.id == id) {
                    self.options(i);
                }
            }
            Do::Look(app) => crate::ui::ask_look(&app),
            Do::Rule(about, what) => cmd::send(Cmd::Change("rules".into(), "apps".into(), serde_json::json!(about.turn(what)))),
        }
    }

    /// Windows' panel for sound and network, or away with it. A click outside
    /// closes it too, but not always, and it may be gone before we look.
    fn quick(&mut self, down: Option<Instant>) {
        if let Some(p) = panel() {
            return shut(p);
        }
        // It takes a moment to come, and may have gone with this very click.
        if self.asked.is_some_and(|a| a.elapsed() < Duration::from_millis(900)) && self.panel.is_none_or(|p| Some(p) < self.asked) {
            self.unwanted = !self.unwanted;
            return;
        }
        let just = |p: Instant| down.is_some_and(|d| d.saturating_duration_since(p) < Duration::from_millis(250));
        if !self.panel.take().is_some_and(just) {
            (self.asked, self.unwanted) = (Some(Instant::now()), false);
            icons::launch("ms-actioncenter:controlcenter/&showFooter=true");
        }
    }

    /// Show the windows of the icon the mouse rests on, or put them away.
    fn peep(&mut self, layer: &Layer, on: HWND) -> Result<bool> {
        let was = (self.peek.open, self.peek.of.clone());
        // A click on one of the windows is not over when the button goes down.
        let still = matches!(self.pressed, None | Some(Spot::Window(..)));
        let free = self.drag.is_none() && still && !self.popup.open && !self.calendar.open && !self.mixer.open && self.more.to == 0.0;
        let there = match self.spot {
            Some(Spot::App(i)) if free => self.items.get(i).filter(|x| !x.windows.is_empty()).map(|x| (i, x.app.id.clone())),
            _ => None,
        };
        if let Some((i, id)) = there {
            self.busy = Instant::now();
            if self.rests.as_ref().is_none_or(|r| r.0 != id) {
                self.rests = Some((id.clone(), Some(Instant::now())));
            }
            let wait = if self.peek.open { NEXT } else { REST };
            let due = matches!(&self.rests, Some((_, Some(t))) if t.elapsed() >= wait);
            if due && !self.peek.shows(&id, &self.items[i].windows) {
                let r = self.icon(i, self.rest().0[i]);
                let off = self.below() + self.high() + self.size() * self.lens().more + 10.0;
                self.show_windows(i, (r.left + r.right) / 2.0, off, on, layer)?;
            }
        } else if self.peek.open && free && inside(self.peeking(), self.mouse.0, self.mouse.1) {
            self.busy = Instant::now();
            // One of them may have been closed.
            let of = self.peek.of.clone();
            match self.items.iter().position(|x| x.app.id == of && !x.windows.is_empty()) {
                None => self.peek.close(),
                Some(i) if !self.peek.shows(&of, &self.items[i].windows) => {
                    let p = self.peek.place;
                    let (u, v) = self.along(((p.left + p.right) / 2.0, (p.top + p.bottom) / 2.0));
                    let half = if self.upright() { p.right - p.left } else { p.bottom - p.top } / 2.0;
                    self.show_windows(i, u, TALL - v - half, on, layer)?;
                }
                Some(_) => {}
            }
        } else {
            self.rests = None;
            if self.peek.open && (!free || self.busy.elapsed() > STAY) {
                self.peek.close();
            }
        }
        let over = match self.spot {
            Some(Spot::Window(i, _)) => Some(i),
            _ => None,
        };
        self.peek.look(over, on);
        if !self.peek.is_clear() {
            if !self.peek.open && self.peek.seen.at < 0.01 {
                self.peek.clear();
            }
            self.peek.pose(layer)?;
        }
        Ok(was != (self.peek.open, self.peek.of.clone()))
    }

    /// The windows of a program: their middle at `u`, and `off` from the edge.
    fn show_windows(&mut self, i: usize, u: f32, off: f32, on: HWND, layer: &Layer) -> Result<()> {
        let (id, windows) = (self.items[i].app.id.clone(), self.items[i].windows.clone());
        let mut peek = std::mem::replace(&mut self.peek, Peek::new());
        let wide = if self.upright() { SIDE - off - 16.0 } else { self.wide - 16.0 };
        let shown = peek.show(&id, &windows, |w, h| self.beside(u, off, (w, h)), wide + 16.0, on, layer);
        self.peek = peek;
        shown
    }

    /// Something was clicked, so the windows need not show again for it.
    fn enough(&mut self) {
        self.peek.close();
        if let Some(r) = &mut self.rests {
            r.1 = None;
        }
    }

    fn input(&mut self, i: Input, ask: &Sender<Ask>) {
        let spot = self.at(self.mouse.0, self.mouse.1);
        let screen = (self.origin.0 + (self.mouse.0 * self.k) as i32, self.origin.1 + (self.mouse.1 * self.k) as i32);
        if matches!(i, Input::Down | Input::Right | Input::Middle) {
            if self.popup.open && !matches!(spot, Some(Spot::Choice(_))) {
                self.popup.close();
                if i == Input::Down {
                    return;
                }
            }
            if self.more.to > 0.0 && !matches!(spot, Some(Spot::Small(_) | Spot::More)) {
                self.more.to = 0.0;
            }
            if self.calendar.open && !matches!(spot, Some(Spot::Day(_) | Spot::Clock)) {
                self.calendar.close();
            }
            if self.mixer.open && !matches!(spot, Some(Spot::Voice(_) | Spot::Sound)) {
                self.mixer.close();
            }
        }
        match i {
            Input::Down => {
                self.pressed = spot;
                self.since = Instant::now();
                self.down = self.mouse;
                self.started = spot == Some(Spot::Start) && HOLD.load(SeqCst);
                self.slide(ask);
                if let Some(Spot::App(i)) = spot {
                    self.held = self.items[i].app.id.clone();
                    self.drag = self.items[i].pinned.then_some((i, self.along(self.mouse).0, false));
                }
            }
            Input::Click => {
                let dragged = self.drag.take().is_some_and(|d| d.2);
                let pressed = self.pressed.take();
                if dragged {
                    return self.keep_pins();
                }
                let spot = match self.meant(pressed) {
                    Some(i) => Some(Spot::App(i)),
                    None => spot.filter(|_| pressed == spot),
                };
                match spot {
                    Some(Spot::App(i)) => {
                        self.enough();
                        self.choose(i, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
                    }
                    Some(Spot::Window(i, cross)) => {
                        let Some(h) = self.peek.window(i) else { return };
                        if cross {
                            return self.order(Do::Close(vec![h]));
                        }
                        tap::activate(HWND(h as _));
                        self.enough();
                    }
                    Some(Spot::Day(p)) => self.calendar.press(p),
                    Some(Spot::Choice(i)) => {
                        self.popup.close();
                        if let Some(what) = self.popup.rows.get(i).map(|r| r.what.clone()) {
                            self.order(what);
                        }
                    }
                    Some(Spot::More) => self.more.to = 1.0 - self.more.to,
                    // The press may have closed it already, being one beside it.
                    Some(Spot::Start) if std::mem::take(&mut self.started) => {
                        if HOLD.load(SeqCst) && start::on() {
                            start::toggle();
                        }
                    }
                    Some(Spot::Start) if start::on() => start::toggle(),
                    Some(Spot::Start) => tap::press(&[VK_LWIN.0]),
                    Some(Spot::Quick) if crate::quick::on() => crate::quick::from_dock(self.since),
                    Some(Spot::Quick) => self.quick(Some(self.since)),
                    Some(Spot::Stats) => icons::launch("taskmgr.exe"),
                    Some(Spot::Music) => media::press(media::Button::Toggle),
                    Some(Spot::Weather) => weather::open(),
                    Some(Spot::Sound) if self.mixer.open => self.mixer.close(),
                    Some(Spot::Sound) => {
                        let _ = ask.send(Ask::Voices);
                        self.calendar.close();
                        self.mixer.show();
                    }
                    Some(Spot::Voice(mixer::Part::Sign(i))) => {
                        if let Some(v) = self.mixer.voices.get(i) {
                            let _ = ask.send(Ask::Tune(None, vec![v.file.clone()], Tune::Quiet));
                        }
                    }
                    Some(Spot::Voice(mixer::Part::Settings)) => {
                        self.mixer.close();
                        self.order(Do::Open("ms-settings:apps-volume".into()));
                    }
                    Some(Spot::Voice(_)) => {}
                    Some(Spot::Clock) => if self.calendar.open { self.calendar.close() } else { self.calendar.show() },
                    Some(Spot::Small(i)) => {
                        if let Some(s) = self.small.get(i) {
                            s.press(tray::Press::Left, screen);
                        }
                    }
                    Some(Spot::Pill) | None => {}
                }
            }
            Input::Double => {
                if let Some(Spot::Small(i)) = spot
                    && let Some(s) = self.small.get(i)
                {
                    s.press(tray::Press::Double, screen);
                }
            }
            Input::Right => match spot {
                Some(Spot::Small(i)) => {
                    if let Some(s) = self.small.get(i) {
                        s.press(tray::Press::Right, screen);
                    }
                }
                Some(Spot::Choice(_) | Spot::Day(_) | Spot::Voice(_)) | None => {}
                Some(Spot::Window(..)) => {
                    let of = self.items.iter().position(|x| x.app.id == self.peek.of);
                    if let Some(i) = of {
                        self.menu(Spot::App(i));
                    }
                }
                Some(s) => self.menu(s),
            },
            Input::Middle => {
                if let Some(Spot::Window(i, _)) = spot
                    && let Some(h) = self.peek.window(i)
                {
                    self.order(Do::Close(vec![h]));
                }
                if let Some(Spot::App(i)) = spot {
                    self.choose(i, true);
                }
            }
            Input::Wheel(by) => {
                match spot {
                    Some(Spot::Quick | Spot::Sound) => {
                        let _ = ask.send(Ask::Volume(by));
                        if self.mixer.open {
                            let _ = ask.send(Ask::Voices);
                        }
                    }
                    Some(Spot::Music) => media::press(if by > 0 { media::Button::Previous } else { media::Button::Next }),
                    Some(Spot::Voice(mixer::Part::Line(i) | mixer::Part::Sign(i))) => {
                        if let Some(v) = self.mixer.voices.get(i) {
                            let _ = ask.send(Ask::Tune(None, vec![v.file.clone()], Tune::By(by)));
                        }
                    }
                    Some(Spot::App(i)) => {
                        // The name comes back in place of its windows, with
                        // how loud it is.
                        self.enough();
                        let files = self.files(i);
                        // Two and a half in a hundred, five for a usual wheel.
                        let by = if by.abs() == 1 { by * 3 } else { by * 5 / 2 };
                        let _ = ask.send(Ask::Tune(Some(self.items[i].app.id.clone()), files, Tune::By(by)));
                    }
                    _ => {}
                }
                if matches!(spot, Some(Spot::Day(_))) {
                    self.calendar.turn(-by.signum());
                }
            }
        }
    }

    /// The hand is on a line and moves it.
    fn slide(&mut self, ask: &Sender<Ask>) -> bool {
        let Some(i) = self.tuning() else { return false };
        let to = Mixer::loud_at(self.mixing(), i, self.mouse.0);
        let Some(v) = self.mixer.voices.get_mut(i).filter(|v| v.volume != to || v.quiet) else { return false };
        (v.volume, v.quiet) = (to, false);
        let _ = ask.send(Ask::Tune(None, vec![v.file.clone()], Tune::To(to)));
        true
    }

    /// How loud a program is now.
    fn heard(&mut self, id: String, loud: Option<u32>) {
        let Some(item) = self.items.iter().find(|i| i.app.id == id) else { return };
        let text = match loud {
            Some(v) => format!("{}  {v}%", item.app.name),
            None => format!("{} plays no sound", item.app.name),
        };
        self.loud = Some((id, text, Instant::now()));
    }

    /// Follow the mouse; true if something looks different now.
    fn follow(&mut self, x: f32, y: f32) -> bool {
        let old = (self.mouse, self.spot);
        self.mouse = (x, y);
        let on = self.drag.is_some() || self.areas().first().is_some_and(|r| inside(*r, x, y)) && !self.popup.open;
        if on {
            self.focus = self.along((x, y)).0;
        }
        // The icon stays large while one looks at its windows.
        self.near.to = if on || self.peek.open && inside(self.peeking(), x, y) { 1.0 } else { 0.0 };
        self.spot = self.at(x, y);
        self.pull();
        let named = self.spot.filter(|s| matches!(s, Spot::App(_) | Spot::Small(_) | Spot::Weather) && !self.popup.open && self.drag.is_none_or(|d| !d.2));
        // Its windows say more than its name.
        let named = named.filter(|_| !self.peek.open);
        if named.is_some() {
            self.named = named;
        }
        self.label.to = if named.is_some() { 1.0 } else { 0.0 };
        old != (self.mouse, self.spot)
    }

    fn springs(&mut self) -> impl Iterator<Item = &mut Spring> {
        let own = [&mut self.near, &mut self.label, &mut self.more, &mut self.popup.seen, &mut self.peek.seen, &mut self.mixer.seen];
        own.into_iter().chain(self.calendar.springs()).chain(self.items.iter_mut().flat_map(|i| [&mut i.born, &mut i.slide]))
    }

    /// One step of everything that moves. True while something does.
    fn step(&mut self, seconds: f32) -> bool {
        let mut moving = false;
        for s in self.springs().filter(|s| !s.still()) {
            s.step(seconds);
            moving = true;
        }
        for i in &mut self.items {
            i.jumps = i.jumps.filter(|j| j.elapsed() < Duration::from_millis(2520));
            moving |= i.jumps.is_some();
        }
        moving
    }

    /// The small icons, without those nobody wants.
    fn shown_small(&self) -> Vec<tray::Small> {
        let mut all = tray::all();
        all.retain(|s| !self.wish.dock.quiet.contains(&s.program()));
        all
    }

    /// The song and the weather, if it shows them. True if they changed.
    fn news(&mut self, layer: &Layer, art: &mut Art) -> bool {
        let (song, sky) = (holds(&self.wish.dock, Piece::Music), holds(&self.wish.dock, Piece::Weather));
        let track = if song { media::now() } else { None };
        let key = |t: &Option<Track>| t.as_ref().map(|t| (t.title.clone(), t.artist.clone(), t.playing, t.cover_id));
        let mut new = key(&track) != key(&self.track);
        if track.as_ref().map(|t| t.cover_id) != art.cover.as_ref().map(|c| c.0) {
            let picture = track.as_ref().and_then(|t| Some((t.cover_id, t.cover.as_ref()?)));
            art.cover = picture.and_then(|(id, p)| {
                let px: Vec<u8> = p.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
                Some((id, layer.canvas.bitmap(&px, p.width(), p.height()).ok()?))
            });
        }
        self.track = track;
        let sky = if sky { weather::now() } else { None };
        new |= sky != self.sky;
        self.sky = sky;
        new
    }

    /// Publish where windows go when they minimize.
    fn tell(&self) {
        let (middles, _) = self.rest();
        let y = TALL - self.below() - self.pad() - self.size() * 0.5;
        let at = |x: f32| {
            let r = self.out(rect(x, y, 0.0, 0.0));
            (self.origin.0 + (r.left * self.k) as i32, self.origin.1 + (r.top * self.k) as i32)
        };
        let spots = self.items.iter().zip(middles).flat_map(|(i, x)| i.windows.iter().map(move |h| (*h, at(x))));
        *ALL[self.seat].spots.lock().unwrap() = spots.collect();
        ALL[self.seat].high.store(((self.high() + self.below()) * self.k) as i32, SeqCst);
        if self.seat > 0 {
            return;
        }
        // For the settings: the largest icons that fit now.
        let full = self.size() < self.asked() - 0.5;
        FITS.store(if full { self.size() as u32 } else { 0 }, SeqCst);
    }
}

/// What is drawn with, besides the layer.
struct Art {
    cover: Option<(u32, ID2D1Bitmap)>,
    icons: HashMap<String, ID2D1Bitmap>,
    accent: D2D1_COLOR_F,
    front: isize,
}

/// Which of these windows is in use, itself or through a dialog of it.
fn in_front(windows: &[isize], front: isize) -> Option<isize> {
    let owner = unsafe { GetAncestor(HWND(front as _), GA_ROOTOWNER) }.0 as isize;
    [front, owner].into_iter().find(|h| *h != 0 && windows.contains(h) && !unsafe { IsIconic(HWND(*h as _)) }.as_bool())
}

/// Windows' panel for sound and network, if it is open.
fn panel() -> Option<HWND> {
    unsafe {
        let h = FindWindowW(w!("ControlCenterWindow"), None).ok().filter(|h| IsWindowVisible(*h).as_bool())?;
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        (cloaked == 0).then_some(h)
    }
}

/// It listens to Escape while it has the keyboard, which it may not.
fn shut(panel: HWND) {
    if platform::front() != panel {
        tap::activate(panel);
    }
    tap::escape();
}

/// The monitor it is on, pixels in a unit, and its edge.
fn screen(seat: usize, dock: &config::Dock) -> (RECT, f32, Edge) {
    unsafe {
        let (rect, edge) = if platform::tested() {
            // `RUSTPAPER_EDGE` is for tests, which may not change the settings.
            let edge = match std::env::var("RUSTPAPER_EDGE").as_deref() { Ok("top") => Edge::Top, Ok("left") => Edge::Left, Ok("right") => Edge::Right, _ => Edge::Bottom };
            (platform::monitor_at_window(platform::front()), edge)
        } else if seat == 0 && dock.edges.is_empty() {
            (platform::monitor_at(0, 0), Edge::Bottom)
        } else {
            match seats(dock).into_iter().nth(seat) {
                Some((m, e)) => (RECT { left: m.rect.l, top: m.rect.t, right: m.rect.r, bottom: m.rect.b }, e),
                None => (RECT::default(), Edge::Off),
            }
        };
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(MonitorFromRect(&rect, MONITOR_DEFAULTTOPRIMARY), MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        (rect, dpi as f32 / 96.0, edge)
    }
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, _: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && child == 0 {
        STIR.with_borrow_mut(|s| s.0 = true);
    }
}

/// Show it above everything, also other windows that stay on top.
fn raise(view: HWND) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
        let _ = SetWindowPos(view, Some(HWND_TOPMOST), 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
        let _ = SetWindowPos(view, Some(HWND_TOP), 0, 0, 0, 0, flags);
    }
}

fn run(seat: usize) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Seldom at work, and then before a game that takes all of the CPU.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        ALL[seat].thread.store(GetCurrentThreadId(), SeqCst);
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperDock");
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS, lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let view = CreateWindowExW(ex | WS_EX_NOREDIRECTIONBITMAP, class, w!("RustPaper dock"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        // As good as invisible, but there for the mouse.
        let edge = CreateWindowExW(ex | WS_EX_LAYERED, class, w!("RustPaper dock edge"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        SetLayeredWindowAttributes(edge, COLORREF(0), 1, LWA_ALPHA)?;
        // Tells about new and closed windows, and those that call.
        let _ = RegisterShellHookWindow(view);
        // It stays when one window shows itself in full.
        let _ = DwmSetWindowAttribute(view, DWMWA_EXCLUDED_FROM_PEEK, &BOOL(1) as *const _ as _, 4);
        let hook = |e| SetWinEventHook(e, e, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        let _hooks = [hook(EVENT_SYSTEM_FOREGROUND), hook(EVENT_OBJECT_CLOAKED), hook(EVENT_OBJECT_UNCLOAKED)];
        let (ask, asked) = channel();
        let (send, news) = channel();
        let (who, whom) = channel();
        let tell = send.clone();
        crate::load::spawn(move || knower(whom, tell));
        crate::load::spawn(move || finder(asked, send));
        // Asked for, but not known yet.
        let mut strange: HashSet<isize> = HashSet::new();

        // Off at first if it was turned off meanwhile.
        let wishes = || {
            let mut w = WISH.lock().unwrap().clone()?;
            w.on &= screen(seat, &w.dock).2 != Edge::Off;
            Some(w)
        };
        let mut d = Dock::new(wishes().unwrap_or_default());
        d.seat = seat;
        let mut pixels: HashMap<String, Arc<Icon>> = HashMap::new();
        let mut wanted: HashSet<String> = HashSet::new();
        let mut dressed = pack::turn();
        let mut art = Art { cover: None, icons: HashMap::new(), accent: D2D1_COLOR_F { r: 1.0, g: 0.62, b: 0.26, a: 1.0 }, front: 0 };
        let mut device: Option<ID3D11Device> = None;
        let mut layer: Option<Layer> = None;
        let (mut place, mut large) = (RECT::default(), 0);
        let mut line = RECT::default();
        let mut seen = Spring::new(0.0);
        let (mut since, mut gone) = (Instant::now(), None::<Instant>);
        let mut out = Instant::now();
        let (mut look, mut fresh) = (Instant::now(), Instant::now());
        let mut last = Instant::now();
        let mut metered = Instant::now();
        let mut region = Vec::new();
        let mut stale = true;
        let mut blocked = false;
        // The line at the edge does not get the mouse, so ask where it is.
        let mut deaf = false;
        // Since when the mouse is at the edge.
        let mut pushed = None::<Instant>;
        // Whether no window lies on its place, for what, and since when.
        let mut clear = None::<((u64, crate::geom::Rect), Instant, bool)>;
        // Tells when Explorer, this process, shows its taskbar.
        let mut watched = (0, HWINEVENTHOOK::default());
        let mut held = false;
        // Where the mouse was when Start closed. It may lie on the dock, which
        // goes all the same.
        let mut dismissed = None::<(f32, f32)>;
        // When to look whether it can really be seen.
        let mut check = None::<Instant>;
        let mut dyed = theme::turn();
        let _ = ask.send(Ask::Apps);
        let _ = ask.send(Ask::Status);
        let _ = ask.send(Ask::Bar);
        games::look();
        let mut played = 0;
        let mut first_look = true;
        let (mut heard, mut around) = (d.wish.clone(), Instant::now());
        loop {
            let mut msg = MSG::default();
            let mut time = Instant::now();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            lap(&mut time, "messages");
            let mut redraw = std::mem::replace(&mut dyed, theme::turn()) != dyed;
            // Settings.
            // Not held any longer than that: putting the taskbar back asks for it.
            let wish = WISH.lock().unwrap().clone();
            let changed = wish.as_ref().is_some_and(|w| *w != heard) || Instant::now() >= around;
            if changed {
                // Monitors come and go too.
                around = Instant::now() + Duration::from_secs(3);
                heard = wish.unwrap_or_default();
            }
            if let Some(w) = changed.then(wishes).flatten().filter(|w| *w != d.wish) {
                let was = std::mem::replace(&mut d.wish, w);
                (stale, redraw) = (true, true);
                look = Instant::now();
                if was.on && !d.wish.on {
                    d.peek.close();
                    d.peek.look(None, view);
                    let _ = ShowWindow(view, SW_HIDE);
                    let _ = ShowWindow(edge, SW_HIDE);
                    (seen, gone) = (Spring::new(0.0), None);
                    ALL[seat].high.store(0, SeqCst);
                    ALL[seat].spots.lock().unwrap().clear();
                    let _ = ask.send(Ask::Room(seat, None));
                    if seat == 0 {
                        set_band(None);
                        bar_back();
                    } else {
                        // Only the one of Windows on this monitor.
                        let _ = ask.send(Ask::Bar);
                    }
                }
            }
            if !d.wish.on {
                platform::rest(if seat == 0 { u32::MAX } else { 3000 });
                continue;
            }
            if let Some(all) = games::news(&mut played) {
                d.games = all;
                d.play();
                (stale, redraw) = (true, true);
            }
            if std::mem::replace(&mut dressed, pack::turn()) != pack::turn() {
                art.icons.clear();
                pixels.clear();
                wanted.clear();
                (stale, redraw) = (true, true);
            }
            // Before all programs are known, their pins would get lost.
            let ready = d.apps.len() > d.games.len();
            for id in if ready && seat == 0 { std::mem::take(&mut *TOGGLED.lock().unwrap()) } else { Vec::new() } {
                d.toggle(&id);
                (stale, redraw) = (true, true);
            }
            for n in news.try_iter() {
                match n {
                    News::Apps(all, pins) => {
                        (d.apps, d.from_windows) = (all, pins);
                        d.play();
                        // Programs that were unknown may have a name now.
                        stale = true;
                    }
                    News::Icon(id, i) => {
                        art.icons.remove(&id);
                        pixels.insert(id, Arc::new(i));
                    }
                    News::Status(s) => d.status = s,
                    News::Voices(mut all) => {
                        for v in &mut all {
                            // By the name people know, and its icon there.
                            if let Some(i) = (0..d.items.len()).find(|i| !v.file.is_empty() && d.files(*i).contains(&v.file)) {
                                (v.name, v.icon) = (d.items[i].app.name.clone(), d.items[i].app.id.clone());
                            } else if let Some(a) = d.apps.iter().find(|a| !v.file.is_empty() && a.file == v.file) {
                                (v.name, v.icon) = (a.name.clone(), a.id.clone());
                            }
                        }
                        let held = d.tuning();
                        d.mixer.take(all, held);
                    }
                    News::Loud(id, v) => d.heard(id, v),
                    News::Who(h, name) => {
                        strange.remove(&h);
                        d.known.insert(h, name);
                        stale = true;
                    }
                }
                redraw = true;
            }
            if DYED.swap(false, SeqCst) || first_look {
                first_look = false;
                d.dye = *DYE.lock().unwrap();
                redraw = true;
            }
            let mut up = seen.to > 0.0;
            if REBORN.take() {
                look = Instant::now();
            }
            // What is where.
            if Instant::now() >= look {
                look = Instant::now() + Duration::from_millis(1000);
                if bar_out() {
                    let _ = ask.send(Ask::Bar);
                }
                let mut explorer = 0;
                if let Some(bar) = platform::taskbar() {
                    GetWindowThreadProcessId(bar, Some(&mut explorer));
                }
                if explorer != 0 && explorer != watched.0 {
                    let _ = UnhookWinEvent(watched.1);
                    let e = EVENT_OBJECT_SHOW;
                    watched = (explorer, SetWinEventHook(e, e, None, Some(bar_shown), explorer, 0, WINEVENT_OUTOFCONTEXT));
                    let _ = ask.send(Ask::Bar);
                }
                let (r, k, e) = screen(seat, &d.wish.dock);
                if (r, k, e) != (place, d.k, d.edge) && e != Edge::Off {
                    let _ = ShowWindow(view, SW_HIDE);
                    (seen, gone) = (Spring::new(0.0), None);
                    (place, d.k, d.edge, layer) = (r, k, e, None);
                    d.peek = Peek::new();
                    d.wide = if d.upright() { r.bottom - r.top } else { r.right - r.left } as f32 / k;
                    let px = |v: f32| (v * k).ceil() as i32;
                    d.origin = match e {
                        Edge::Right => (r.right - px(SIDE), r.top),
                        Edge::Top | Edge::Left => (r.left, r.top),
                        _ => (r.left, r.bottom - px(TALL)),
                    };
                    line = strip_of(r, e, 2);
                    SetWindowPos(edge, Some(HWND_TOPMOST), line.left, line.top, line.right - line.left, line.bottom - line.top, SWP_NOACTIVATE)?;
                    d.tell();
                    redraw = true;
                }
                let left = d.full() && platform::icons_left();
                redraw |= std::mem::replace(&mut d.left, left) != left;
                blocked = platform::filled(place);
                let kept = if d.hide() == Hide::Never { ((d.high() + d.below()) * d.k).ceil() as i32 } else { 0 };
                let was = ALL[seat].kept.try_lock().map_or(true, |k| k.is_some() == (kept > 0) && k.is_none_or(|k| k.1 == place && k.2 == left_of(place, d.edge, kept) && work_area(place) == k.2));
                if !was {
                    let _ = ask.send(Ask::Room(seat, (kept > 0).then_some((edge.0 as isize, place, d.edge, kept))));
                }
                up = seen.to > 0.0;
                if blocked == IsWindowVisible(edge).as_bool() {
                    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | if blocked { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
                    let _ = SetWindowPos(edge, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                }
                if !up && gone.is_none() {
                    // Others on top may have come above it.
                    deaf = blocked || !reachable(edge, line) && (deaf || {
                        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                        let _ = SetWindowPos(edge, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                        let _ = SetWindowPos(edge, Some(HWND_TOP), 0, 0, 0, 0, flags);
                        !reachable(edge, line)
                    });
                }
                redraw |= d.tick();
                if up {
                    let _ = ask.send(Ask::Status);
                    if d.mixer.open {
                        let _ = ask.send(Ask::Voices);
                    }
                    let small = d.shown_small();
                    let same = small.len() == d.small.len()
                        && small.iter().zip(&d.small).all(|(a, b)| a.same(b) && a.tip == b.tip && match (&a.icon, &b.icon) {
                            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                            _ => false,
                        });
                    if !same {
                        (d.small, redraw) = (small, true);
                    }
                }
            }
            lap(&mut time, "looking around");
            let calls = STIR.with_borrow_mut(|s| {
                stale |= std::mem::take(&mut s.0);
                std::mem::take(&mut s.1)
            });
            lap(&mut time, "stir");
            let front = platform::front().0 as isize;
            if up && let Some(p) = panel() {
                d.panel = Some(Instant::now());
                if std::mem::take(&mut d.unwanted) {
                    shut(p);
                }
            }
            lap(&mut time, "panel");
            if front != art.front {
                art.front = front;
                redraw = true;
                look = look.min(Instant::now() + Duration::from_millis(60));
                for i in d.items.iter_mut().filter(|i| i.windows.contains(&front)) {
                    i.calls = false;
                }
            }
            let near_edge = EDGE.take();
            if stale && !d.drag.is_some_and(|g| g.2) {
                stale = false;
                let mut all = switcher::shown();
                if seat > 0 {
                    // The one on the main monitor has them all.
                    all.retain(|w| platform::monitor_at_window(*w) == place);
                }
                lap(&mut time, "list");
                d.known.retain(|h, _| all.iter().any(|w| w.0 as isize == *h));
                let mut now = Vec::new();
                for w in all {
                    let h = w.0 as isize;
                    match d.known.get(&h) {
                        Some(name) => now.push((h, name.clone())),
                        None => {
                            if strange.insert(h) {
                                let _ = who.send(h);
                            }
                        }
                    }
                }
                lap(&mut time, "known");
                d.arrange(now);
                lap(&mut time, "arrange");
                let unknown = d.items.iter().any(|i| d.apps.iter().all(|a| a.id != i.app.id));
                if unknown && !d.apps.is_empty() && fresh.elapsed() > Duration::from_secs(60) {
                    fresh = Instant::now();
                    let _ = ask.send(Ask::Apps);
                    games::look();
                }
                d.tell();
                lap(&mut time, "tell");
                redraw = true;
            }
            for h in calls {
                for i in d.items.iter_mut().filter(|i| i.windows.contains(&h) && h != front) {
                    i.calls = true;
                    redraw = true;
                }
            }
            // As large as they ever get, so they stay sharp.
            let size = (d.size() * d.k * if d.full() { 1.0 } else { (d.grows() + 1.0) * 1.15 }).ceil() as i32;
            if size != large {
                large = size;
                wanted.clear();
            }
            for i in &d.items {
                if wanted.insert(i.app.id.clone()) {
                    // Not in the Start menu: Minecraft would look like Java.
                    let known = i.app.id.starts_with("shell:") || i.app.id.ends_with(".lnk") || games::is(&i.app.id);
                    let window = i.windows.first().copied().filter(|_| !known).unwrap_or(0);
                    let _ = ask.send(Ask::Icon(i.app.id.clone(), size, window));
                }
            }

            for v in d.mixer.voices.iter().filter(|v| d.mixer.open && v.icon.contains(['\\', ':'])) {
                if wanted.insert(v.icon.clone()) {
                    let _ = ask.send(Ask::Icon(v.icon.clone(), size, 0));
                }
            }

            lap(&mut time, "placing windows");

            // In sight or not.
            let hold = HOLD.load(SeqCst);
            let closed = std::mem::replace(&mut held, hold) && !hold;
            let mouse = platform::cursor().map_or((-9999.0, 0.0), |(x, y)| ((x - d.origin.0) as f32 / d.k, (y - d.origin.1) as f32 / d.k));
            // Tests may not move the mouse; they say what it rests on.
            let mouse = if !platform::tested() { mouse } else {
                match std::env::var("RUSTPAPER_REST").as_deref() {
                    Ok("sound") => {
                        if !d.mixer.open && up {
                            let _ = ask.send(Ask::Voices);
                            d.mixer.show();
                        }
                        mouse
                    }
                    Ok("clock") => {
                        if !d.calendar.open && up {
                            d.calendar.show();
                        }
                        mouse
                    }
                    Ok(_) if up && d.peek.open && std::env::var_os("RUSTPAPER_CARD").is_some() => {
                        let p = d.peek.place;
                        // Its picture or its cross.
                        if std::env::var("RUSTPAPER_CARD").is_ok_and(|c| c == "cross") { (p.right - 21.0, p.top + 20.0) } else { (p.left + 60.0, (p.top + p.bottom) / 2.0) }
                    }
                    Ok(name) if up => match d.items.iter().position(|i| i.app.name.contains(name)) {
                        Some(i) => {
                            let r = d.out(rect(d.rest().0[i], TALL - d.below() - 20.0, 0.0, 0.0));
                            (r.left, r.top)
                        },
                        None => mouse,
                    },
                    _ => mouse,
                }
            };
            let buttons = [VK_LBUTTON, VK_RBUTTON].iter().any(|b| GetAsyncKeyState(b.0 as i32) < 0);
            if closed {
                // It goes together with the Start menu.
                out = Instant::now().checked_sub(GRACE).unwrap_or(out);
                // Unless something in it was just clicked.
                if !buttons && d.drag.is_none() {
                    dismissed = Some(mouse);
                    d.popup.close();
                    d.calendar.close();
                    d.mixer.close();
                    d.more.to = 0.0;
                }
            }
            if hold || !up && gone.is_none() && dismissed.is_some_and(|m| (m.0 - mouse.0).abs() + (m.1 - mouse.1).abs() > 6.0) {
                dismissed = None;
            }
            let touching = near_edge
                || !platform::tested() && platform::cursor().is_some_and(|(x, y)| (line.left..line.right).contains(&x) && (line.top..line.bottom).contains(&y));
            pushed = if touching { pushed.or(Some(Instant::now())) } else { None };
            // A game that hides the mouse or holds it means something else.
            let near_edge = dismissed.is_none()
                && pushed.is_some_and(|p| !blocked || p.elapsed() >= push() && !switcher::mouse_is_held());
            let (u, v) = d.along(mouse);
            let over = up && dismissed.is_none() && (d.areas().iter().any(|r| inside(*r, mouse.0, mouse.1)) || (TALL - 3.0..TALL).contains(&v) && (0.0..d.wide).contains(&u));
            if over || d.drag.is_some() || d.tuning().is_some() {
                out = Instant::now();
            } else if buttons && up {
                // A click elsewhere is a click elsewhere.
                d.popup.close();
                d.calendar.close();
                d.mixer.close();
                d.more.to = 0.0;
            }
            let free = d.hide() == Hide::Never && !blocked || d.hide() == Hide::Covered && !blocked && {
                let p = d.pill();
                let px = |v: f32| (v * d.k) as i32;
                let p = d.out(D2D_RECT_F { bottom: TALL, ..p });
                let r = crate::geom::Rect::new(d.origin.0 + px(p.left), d.origin.1 + px(p.top), d.origin.0 + px(p.right), d.origin.1 + px(p.bottom));
                let every = platform::look_every();
                look = look.min(Instant::now() + every);
                // Going through all windows is most of what the dock costs, so
                // only when one of them did something, or it was a while ago.
                let key = (platform::stirred_at(), r);
                if clear.as_ref().is_none_or(|c| c.0 != key || c.1.elapsed() >= every) {
                    let none = !platform::opaque_windows().iter().any(|w| w.l < r.r && w.r > r.l && w.t < r.b && w.b > r.t);
                    clear = Some((key, Instant::now(), none));
                }
                clear.as_ref().is_some_and(|c| c.2)
            };
            let tested = platform::tested() && std::env::var_os("RUSTPAPER_DOCK").is_some();
            let want = !crate::ui::away() && !crate::snip::busy() && (hold && seat == 0 || free || tested || d.popup.open || d.more.to > 0.0 || d.calendar.open || d.mixer.open
                || near_edge && !buttons || up && out.elapsed() < GRACE);
            if want && !up {
                platform::hurry();
                let began = Instant::now();
                if layer.as_ref().is_none_or(|l| l.canvas.lost()) {
                    art.icons.clear();
                    let (w, h) = d.window();
                    let size = ((w * d.k).ceil() as u32, (h * d.k).ceil() as u32);
                    SetWindowPos(view, None, d.origin.0, d.origin.1, size.0 as i32, size.1 as i32, SWP_NOACTIVATE | SWP_NOZORDER)?;
                    let made = Layer::new(paint::warm(&mut device)?, view, size, d.k)?;
                    made.pose(1.0, 0.0, 0.0)?;
                    layer = Some(made);
                }
                d.tick();
                d.small = d.shown_small();
                look = Instant::now();
                out = Instant::now();
                redraw = true;
                if gone.take().is_some() {
                    seen.step((since.elapsed().as_secs_f32() * HASTE).min(2.0));
                } else {
                    seen = Spring::new(0.0);
                    (d.near, d.label) = (Spring::new(0.0), Spring::new(0.0));
                }
                (seen.to, since) = (1.0, Instant::now());
                log::debug!("dock: {} icons after {:?}", d.items.len(), began.elapsed());
            }
            let Some(l) = layer.as_mut().filter(|_| seen.to > 0.0 || gone.is_some()) else {
                let wait = look.saturating_duration_since(Instant::now()).as_millis() as u32 + 1;
                // Asking is so cheap that nobody notices.
                let wait = wait.min(if pushed.is_some() { 50 } else if deaf { 100 } else { u32::MAX });
                if HOLD.load(SeqCst) == held {
                    platform::rest(if stale { 1 } else { wait });
                }
                last = Instant::now();
                continue;
            };
            let first = !up && seen.to > 0.0;

            // Moving.
            if seen.to > 0.0 {
                redraw |= d.follow(mouse.0, mouse.1);
                redraw |= d.slide(&ask);
                // The name comes back after how loud it is.
                if d.loud.as_ref().is_some_and(|l| l.2.elapsed() >= LOUD) {
                    d.loud = None;
                    redraw = true;
                }
                for i in INPUT.take() {
                    d.input(i, &ask);
                    redraw = true;
                }
            } else {
                INPUT.take();
                d.peek.close();
                d.spot = None;
            }
            redraw |= d.peep(l, view).unwrap_or_else(|e| {
                log::warn!("dock: windows of a program: {e:#}");
                d.peek.close();
                d.peek.clear();
                true
            });
            if seat > 0 {
                // Only the main one has glass behind it.
            } else if d.full() && (seen.to > 0.0 || gone.is_some()) {
                let b = d.out(d.pill());
                let px = |v: f32| (v * d.k).round() as i32;
                let (_, all) = d.rest();
                let m = d.middle(all);
                let first = d.group(true).map_or(d.pill().left, |g| g.right);
                let last = d.group(false).map_or(d.pill().right, |g| g.left);
                let free = if d.left { (m + all / 2.0, last) } else { (first, d.start().map_or(last, |s| s.left)) };
                let free = if d.upright() { (0, 0) } else { (d.origin.0 + px(free.0), d.origin.0 + px(free.1)) };
                set_band(Some(Band {
                    window: view.0 as isize,
                    at: RECT { left: d.origin.0 + px(b.left), top: d.origin.1 + px(b.top), right: d.origin.0 + px(b.right), bottom: d.origin.1 + px(b.bottom) },
                    round: (d.below() > 0.0).then(|| (d.wish.bar.radius as f32).min(d.high() / 2.0) * d.k),
                    free,
                    moves: (since, seen.to),
                    way: d.way(),
                    k: d.k,
                }));
            } else {
                set_band(None);
            }
            if seen.to > 0.0 && d.piece(Piece::Stats).is_some() && metered.elapsed() > Duration::from_millis(if d.reading.is_none() { 150 } else { 1000 }) {
                metered = Instant::now();
                let new = sensors::now();
                redraw |= loads(new.as_ref()) != loads(d.reading.as_ref());
                d.reading = new;
            }
            redraw |= d.news(l, &mut art);
            let now = Instant::now();
            let moving = d.step(now.duration_since(last).as_secs_f32().min(0.05));
            last = now;
            if redraw || moving {
                for id in d.items.iter().map(|i| &i.app.id).chain(d.mixer.voices.iter().map(|v| &v.icon)) {
                    if !art.icons.contains_key(id)
                        && let Some(p) = pixels.get(id)
                    {
                        art.icons.insert(id.clone(), l.canvas.bitmap(&p.px, p.w, p.h)?);
                    }
                }
                if let Err(e) = d.draw(l, &art) {
                    log::warn!("dock: {e:#}");
                    let _ = ShowWindow(view, SW_HIDE);
                    d.peek = Peek::new();
                    (layer, seen, gone) = (None, Spring::new(0.0), None);
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                // Clicks beside the pills belong to whatever is below.
                let px = |v: f32| (v * d.k).round() as i32;
                let mut parts: Vec<[i32; 4]> = d.areas().iter().map(|r| [px(r.left), px(r.top) - 1, px(r.right) + 1, px(r.bottom) + 1]).collect();
                // Everything drawn has to be in there too.
                if d.label.at > 0.0 {
                    let deep = d.high() * 2.0 + if d.upright() { 380.0 } else { 110.0 };
                    let r = d.out(rect(0.0, TALL - d.below() - deep, d.wide, deep - d.high()));
                    parts.push([px(r.left), px(r.top), px(r.right), px(r.bottom)]);
                }
                if d.popup.seen.at > 0.0 {
                    let r = d.popup.place;
                    parts.push([px(r.left), px(r.top), px(r.right) + 1, px(r.bottom) + 8]);
                }
                let mut open = vec![];
                if d.more.at > 0.0 {
                    open.push(d.shelf());
                }
                if d.calendar.seen.at > 0.0 {
                    open.push(d.month());
                }
                if d.mixer.seen.at > 0.0 {
                    open.push(d.mixing());
                }
                if d.peek.seen.at > 0.0 {
                    open.push(d.peek.place);
                }
                parts.extend(open.iter().map(|r| [px(r.left), px(r.top), px(r.right) + 1, px(r.bottom) + 14]));
                if parts != region {
                    let all = CreateRectRgn(0, 0, 0, 0);
                    for p in &parts {
                        let one = CreateRectRgn(p[0], p[1], p[2], p[3]);
                        CombineRgn(Some(all), Some(all), Some(one), RGN_OR);
                        let _ = DeleteObject(one.into());
                    }
                    SetWindowRgn(view, Some(all), false);
                    region = parts;
                }
            }
            if first {
                l.slide(seen, d.way(), 1.0)?;
                raise(view);
                check = Some(Instant::now() + Duration::from_millis(50));
            }
            if up && check.is_some_and(|c| Instant::now() >= c) {
                // Others put themselves on top too, just when Start opens.
                let p = d.out(d.pill());
                let (x, y) = (d.origin.0 + ((p.left + p.right) / 2.0 * d.k) as i32, d.origin.1 + ((p.top + p.bottom) / 2.0 * d.k) as i32);
                let there = WindowFromPoint(POINT { x, y });
                let hidden = !IsWindowVisible(view).as_bool();
                check = Some(Instant::now() + Duration::from_millis(250));
                if there != view && (hidden || GetWindowLongPtrW(there, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0) {
                    log::debug!("dock: hidden {hidden}, or below {}", platform::class_name(there));
                    raise(view);
                }
            }
            if !want && seen.to > 0.0 {
                seen.step(since.elapsed().as_secs_f32().min(2.0));
                (seen.to, since) = (0.0, Instant::now());
                d.near.to = 0.0;
                d.label.to = 0.0;
                gone = Some(since + Duration::from_secs_f32(l.slide(seen, d.way(), HASTE)? * 0.85));
                check = None;
            }
            if gone.is_some_and(|g| Instant::now() >= g) {
                let _ = ShowWindow(view, SW_HIDE);
                (seen, gone) = (Spring::new(0.0), None);
                if seat == 0 {
                    set_band(None);
                }
                d.pressed = None;
                d.peek.clear();
                continue;
            }
            lap(&mut time, "drawing");
            if moving {
                let _ = DwmFlush();
            } else {
                // The mouse may leave without a word.
                platform::rest(if over || gone.is_some() { 40 } else { 80 });
                last = Instant::now();
            }
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    thread_local! {
        static SHELL: u32 = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
        static CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    }
    let put = |i| INPUT.with_borrow_mut(|all| all.push(i));
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                EDGE.set(true);
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
                });
            }
            WM_MOUSELEAVE => {}
            WM_LBUTTONDOWN => {
                SetCapture(hwnd);
                put(Input::Down);
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                put(Input::Click);
            }
            WM_LBUTTONDBLCLK => {
                // The second click of two, which also counts as one.
                SetCapture(hwnd);
                put(Input::Double);
                put(Input::Down);
            }
            WM_RBUTTONUP => put(Input::Right),
            WM_MBUTTONUP => put(Input::Middle),
            WM_MOUSEWHEEL => put(Input::Wheel((wp.0 >> 16) as i16 as i32 / 60)),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            m if m == SHELL.with(|s| *s) => {
                let calls = wp.0 as u32 == FLASH;
                if calls || matches!(wp.0 as u32, HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED) {
                    STIR.with_borrow_mut(|s| {
                        s.0 = true;
                        if calls {
                            s.1.push(lp.0);
                        }
                    });
                }
            }
            m if m == CREATED.with(|c| *c) => REBORN.set(true),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, title: &str, file: &str) -> App {
        App { id: format!("shell:AppsFolder\\{title}"), name: name.into(), title: title.to_lowercase(), file: file.into() }
    }

    fn some() -> Vec<App> {
        vec![
            app("Discord", "com.squirrel.Discord", r"c:\d\discord.exe"),
            app("File Explorer", "Microsoft.Windows.Explorer", ""),
            app("Notepad", "Microsoft.Notepad_8!App", ""),
            app("Chrome", "Chrome", r"c:\c\chrome.exe"),
        ]
    }

    fn dock(n: usize) -> Dock {
        let mut d = Dock::new(Wish { on: true, ..Default::default() });
        d.apps = some();
        d.from_windows = some()[..n].to_vec();
        d.arrange(vec![(1, ("Chrome".into(), String::new())), (2, (String::new(), r"C:\D\Discord.exe".into())), (3, ("Chrome".into(), String::new()))]);
        d
    }

    #[test]
    fn windows_find_their_program() {
        let all = some();
        let name = |t: &str, f: &str| whose(&all, &(t.into(), f.into())).name;
        assert_eq!(name("", r"C:\Windows\explorer.exe"), "File Explorer");
        assert_eq!(name("Microsoft.Notepad_8!App", r"C:\x\Notepad.exe"), "Notepad");
        assert_eq!(name("chrome", ""), "Chrome");
        assert_eq!(name("something", r"C:\D\Discord.exe"), "Discord");
        assert_eq!(name("", r"C:\D\app-1.0.9\Discord.exe"), "Discord");
        
        assert!(!belongs(r"c:\d2\discord.exe", r"c:\d\discord.exe"));
        assert_eq!(name("", r"C:\Games\Hollow Knight.exe"), "Hollow Knight");
    }

    #[test]
    fn icons_are_pinned_first_then_open() {
        let d = dock(3);
        let names: Vec<_> = d.items.iter().map(|i| (i.app.name.as_str(), i.pinned, i.windows.len())).collect();
        assert_eq!(names, [("Discord", true, 1), ("File Explorer", true, 0), ("Notepad", true, 0), ("Chrome", false, 2)]);
    }

    #[test]
    fn windows_find_their_game() {
        let mut d = dock(1);
        let game = |i: usize, folder: &str| games::Game { id: format!("steam://rungameid/{i}"), name: format!("Game {i}"), folder: folder.into(), ..Default::default() };
        d.games = Arc::new(vec![game(1, r"c:\s\common\robots\"), game(2, ""), game(3, r"c:\s\common\boats\")]);
        d.play();
        d.toggle("steam://rungameid/1");
        assert!(d.items.iter().any(|i| i.app.name == "Game 1" && i.pinned && i.windows.is_empty()));
        d.arrange(vec![(5, (String::new(), r"C:\S\common\Robots\bin\r.exe".into())), (6, (String::new(), r"C:\S\common\boats\b.exe".into())), (7, (String::new(), r"C:\S\common\robots2\b.exe".into()))]);
        let of = |h: isize| d.items.iter().find(|i| i.windows.contains(&h)).unwrap().app.name.as_str();
        assert_eq!((of(5), of(6), of(7)), ("Game 1", "Game 3", "b"));
        // A new list does not leave the old ones behind.
        d.games = Arc::default();
        d.play();
        assert_eq!(d.apps.len(), 4);
    }

    #[test]
    fn the_order_comes_from_windows() {
        let text = |t: &str| t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let list = [vec![7, 7, 7], text("Microsoft.Notepad_8!App"), vec![1], text("Discord.lnk"), text("Tool.lnk")].concat();
        let link = |n: &str| App { id: format!("{n}.lnk"), name: n.into(), ..Default::default() };
        let names: Vec<_> = pinned(&some(), &list, &[link("Tool"), link("Discord")]).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["Notepad", "Discord", "Tool"]);
    }

    #[test]
    fn grows_around_the_mouse_without_running_away() {
        let mut d = dock(3);
        let still = d.pill();
        let (middles, _) = d.rest();
        assert!((still.left + still.right - d.wide).abs() < 0.01);
        d.near = Spring::new(1.0);
        (d.mouse, d.focus) = ((middles[1], TALL - 30.0), middles[1]);
        let r = d.icon(1, middles[1]);
        assert!(((r.left + r.right) / 2.0 - middles[1]).abs() < 0.01);
        assert!((r.right - r.left - 52.0 * 1.45).abs() < 0.1);
        assert_eq!(d.at(d.mouse.0, d.mouse.1), Some(Spot::App(1)));
        // Neighbours never overlap, wherever the mouse is.
        for x in (0..60).map(|i| still.left + i as f32 * 5.0) {
            d.focus = x;
            let all: Vec<_> = (0..4).map(|i| d.icon(i, middles[i])).collect();
            assert!(all.windows(2).all(|p| p[0].right < p[1].left + 0.01), "{x}");
            assert!(all[0].left > d.pill().left + 3.0 && all[3].right < d.pill().right - 3.0, "{x}");
        }
    }

    #[test]
    fn icons_get_the_size_one_asks_for() {
        let mut d = dock(3);
        let many = (0..20).map(|i| App { id: format!("app {i}"), name: format!("App {i}"), title: format!("app {i}"), ..some()[0].clone() });
        (d.from_windows, d.apps) = (many.collect(), Vec::new());
        d.arrange(Vec::new());
        assert_eq!(d.items.len(), 20);
        d.items.iter_mut().for_each(|i| i.born = Spring::new(1.0));
        d.clock = ("12:00".into(), "Tue 29 Dec".into());
        d.wish.dock.grow = 140;
        let mut last = 0.0;
        for size in [32, 40, 48, 56, 64, 70] {
            d.wish.dock.size = size;
            assert!((d.size() - size as f32).abs() < 0.1, "{size}: {}", d.size());
            assert!(d.high() > last);
            last = d.high();
        }
        // Whatever the size, nothing leaves the screen or lies on the clock.
        for (size, tray) in [(32, Tray::Corner), (70, Tray::Corner), (96, Tray::Corner), (96, Tray::Beside), (60, Tray::Beside), (96, Tray::Off)] {
            (d.wish.dock.size, d.wish.dock.tray) = (size, tray);
            for near in [0.0, 1.0] {
                d.near = Spring::new(near);
                for x in (0..64).map(|i| i as f32 * 30.0) {
                    d.focus = x;
                    let p = d.pill();
                    let end = d.group(false).map_or(d.wide, |s| if s.right > d.wide { 0.0 } else { s.left });
                    assert!(p.left > 2.0 && p.right < end, "{size} {tray:?} at {x}: {} to {}, then {end}", p.left, p.right);
                }
            }
        }
    }

    #[test]
    fn the_clock_opens_the_calendar() {
        let mut d = dock(3);
        d.clock = ("12:00".into(), "Fri 25 Dec".into());
        let (ask, _asked) = channel();
        let clock = d.piece(Piece::Clock).unwrap();
        d.mouse = ((clock.left + clock.right) / 2.0, clock.top + 5.0);
        let press = |d: &mut Dock| {
            d.input(Input::Down, &ask);
            d.input(Input::Click, &ask);
        };
        press(&mut d);
        assert!(d.calendar.open);
        let m = d.month();
        assert!(m.top >= 0.0 && m.right <= d.wide);
        // Inside it nothing closes it; the clock does, and so does the desk.
        d.mouse = (m.left + 20.0, m.bottom - 20.0);
        press(&mut d);
        assert!(d.calendar.open);
        d.mouse = ((clock.left + clock.right) / 2.0, clock.top + 5.0);
        press(&mut d);
        assert!(!d.calendar.open);
    }

    #[test]
    fn a_taskbar_from_edge_to_edge() {
        let mut d = dock(3);
        d.clock = ("12:00".into(), "Tue 29 Dec".into());
        d.wish.bar = config::Taskbar { style: Bar::Tint, ..Default::default() };
        let many = (0..30).map(|i| App { id: format!("app {i}"), name: format!("App {i}"), title: format!("app {i}"), ..some()[0].clone() });
        for n in [3, 30] {
            if n == 30 {
                (d.from_windows, d.apps) = (many.clone().collect(), Vec::new());
                d.arrange(Vec::new());
                d.items.iter_mut().for_each(|i| i.born = Spring::new(1.0));
            }
            for (height, icons, margin) in [(48, 24, 0), (48, 48, 0), (32, 16, 0), (96, 64, 8), (40, 64, 4)] {
                (d.wish.bar.height, d.wish.bar.icons, d.wish.bar.margin) = (height, icons, margin);
                for left in [false, true] {
                    d.left = left;
                    let (p, s, (middles, _)) = (d.pill(), d.start().unwrap(), d.rest());
                    let all = d.group(false).unwrap();
                    assert_eq!((p.left, p.right, p.bottom - p.top), (margin as f32, 1920.0 - margin as f32, height as f32));
                    let size = d.icon(0, middles[0]).right - d.icon(0, middles[0]).left;
                    let mut last = s.right;
                    for i in 0..d.items.len() {
                        let r = d.icon(i, middles[i]);
                        // All alike, in a row, and inside of the bar.
                        assert!((r.right - r.left - size).abs() < 0.01 && r.left >= last && r.top > p.top && r.bottom < p.bottom, "{n} {height} {icons} {left}: {i}");
                        last = r.right;
                        assert_eq!(d.at((r.left + r.right) / 2.0, TALL - 1.0 - margin as f32), Some(Spot::App(i)));
                    }
                    assert!(s.left >= p.left && last < all.left && all.right <= p.right, "{n} {height} {icons} {left}: {last} {}", all.left);
                    assert_eq!(d.at((s.left + s.right) / 2.0, p.bottom - 1.0), Some(Spot::Start));
                    if n == 3 {
                        assert_eq!(size, (icons as f32).min(height as f32 - 8.0), "as large as one asked for");
                    }
                }
            }
        }
    }

    const EDGES: [(Edge, &str); 4] = [(Edge::Bottom, "bottom"), (Edge::Top, "top"), (Edge::Left, "left"), (Edge::Right, "right")];

    fn full_of_parts(edge: Edge, style: Bar) -> Dock {
        let mut d = dock(3);
        (d.edge, d.wide) = (edge, if matches!(edge, Edge::Left | Edge::Right) { 1080.0 } else { 1920.0 });
        d.wish.bar = config::Taskbar { style, ..Default::default() };
        d.clock = ("12:00".into(), "Fri 25 Dec".into());
        d.status = Status { volume: Some(40), net: status::Net::Cable, battery: Some((80, false)) };
        d.sky = Some(weather::tests::some());
        d.track = Some(Track { title: "A song with a long name".into(), artist: "Somebody".into(), playing: true, position: 0.0, length: 0.0, seen: Instant::now(), cover_id: 1, cover: None });
        d.wish.dock.left = vec![Piece::Weather, Piece::Music];
        d
    }

    #[test]
    fn works_at_every_edge() {
        let (ask, _asked) = channel();
        for (edge, name) in EDGES {
            for style in [Bar::Dock, Bar::Tint] {
                let mut d = full_of_parts(edge, style);
                let (w, h) = d.window();
                let whole = |r: D2D_RECT_F| r.left >= 0.0 && r.top >= 0.0 && r.right <= w + 0.01 && r.bottom <= h + 0.01 && r.right > r.left && r.bottom > r.top;
                let middle = |r: D2D_RECT_F| ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                let mut bar: Vec<(Spot, D2D_RECT_F)> = (0..d.items.len()).map(|i| (Spot::App(i), d.out(d.icon(i, d.rest().0[i])))).collect();
                for (p, r) in d.pieces() {
                    let spot = match p { Piece::Stats => Spot::Stats, Piece::Tray => Spot::More, Piece::Signs => continue, Piece::Clock => Spot::Clock, Piece::Music => Spot::Music, Piece::Weather => Spot::Weather };
                    bar.push((spot, d.out(r)));
                }
                assert!(bar.len() >= 7, "{name}");
                for (i, (spot, r)) in bar.iter().enumerate() {
                    assert!(whole(*r), "{name} {spot:?} {r:?}");
                    assert_eq!(d.at(middle(*r).0, middle(*r).1), Some(*spot), "{name}");
                    for (other, b) in &bar[i + 1..] {
                        assert!(r.right <= b.left || b.right <= r.left || r.bottom <= b.top || b.bottom <= r.top, "{name} {spot:?} lies on {other:?}");
                    }
                }
                // There and back again.
                let (u, v) = d.along((d.out(rect(300.0, 444.0, 0.0, 0.0)).left, d.out(rect(300.0, 444.0, 0.0, 0.0)).top));
                assert!((u - 300.0).abs() < 0.01 && (v - 444.0).abs() < 0.01, "{name} {u} {v}");
                // Panels lie beside the bar, never on it, and in sight.
                let p = d.out(d.pill());
                d.calendar.show();
                d.mouse = middle(bar[0].1);
                d.input(Input::Right, &ask);
                assert!(d.popup.open);
                for r in [d.month(), d.popup.place, d.mixing()] {
                    assert!(whole(r), "{name} {r:?}");
                    assert!(r.right <= p.left || p.right <= r.left || r.bottom <= p.top || p.bottom <= r.top, "{name} {r:?} {p:?}");
                }
                // Nothing is between the bar and its panels.
                d.popup.close();
                let m = d.month();
                let toward = match edge { Edge::Top => ((m.left + m.right) / 2.0, m.top - 4.0), Edge::Left => (m.left - 4.0, (m.top + m.bottom) / 2.0), Edge::Right => (m.right + 4.0, (m.top + m.bottom) / 2.0), _ => ((m.left + m.right) / 2.0, m.bottom + 4.0) };
                d.calendar.open = true;
                assert!(d.areas().iter().any(|a| inside(*a, toward.0, toward.1)), "{name}");
            }
        }
    }

    /// The real bar at `RUSTPAPER_EDGE` of the monitor with the window named in
    /// `RUSTPAPER_FRONT`, for eight seconds.
    #[test]
    #[ignore]
    fn stands_at_an_edge() {
        assert!(platform::tested(), "RUSTPAPER_FRONT is missing");
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let style = if std::env::var("RP_BAR").as_deref() == Ok("bar") { Bar::Tint } else { Bar::Dock };
        let bar = config::Taskbar { style, ..Default::default() };
        let dock = config::Dock { left: vec![Piece::Weather, Piece::Music], seconds: true, ..Default::default() };
        weather::place("52.5, 13.4");
        configure(&bar, &dock, true);
        std::thread::sleep(Duration::from_secs(8));
        println!("high {} side {:?} above {}", ALL[0].high.load(SeqCst), side(), above());
        assert!(ALL[0].high.load(SeqCst) > 20);
        configure(&config::Taskbar { style: Bar::Off, ..bar }, &dock, true);
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(ALL[0].high.load(SeqCst), 0);
    }

    #[test]
    fn the_rest_of_a_monitor() {
        let m = RECT { left: 1920, top: 0, right: 4480, bottom: 1440 };
        for (edge, _) in EDGES {
            let (a, b) = (strip_of(m, edge, 60), left_of(m, edge, 60));
            let size = |r: RECT| (r.right - r.left) * (r.bottom - r.top);
            assert_eq!(size(a) + size(b), size(m));
        }
    }

    /// At each edge, as dock and as bar, into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_the_edges() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            theme::wear();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            for (edge, name) in EDGES {
                for (style, kind) in [(Bar::Dock, "dock"), (Bar::Tint, "bar")] {
                    let mut d = full_of_parts(edge, style);
                    let (w, h) = d.window();
                    let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
                    let layer = Layer::new(paint::device().unwrap(), hwnd, (w as u32, h as u32), 1.0).unwrap();
                    let mut art = Art { cover: None, icons: HashMap::new(), accent: paint::WHITE, front: 1 };
                    for i in &d.items {
                        let id = match i.app.name.as_str() { "Discord" => "discord.exe", "Notepad" => "notepad.exe", "Chrome" => "chrome.exe", _ => "explorer.exe" };
                        if let Ok(p) = icons::load(id, 88).map(icons::trim) {
                            art.icons.insert(i.app.id.clone(), layer.canvas.bitmap(&p.px, p.w, p.h).unwrap());
                        }
                    }
                    d.calendar.show();
                    d.calendar.seen = Spring::new(1.0);
                    let r = d.out(d.icon(1, d.rest().0[1]));
                    d.follow((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                    (d.near, d.label) = (Spring::new(1.0), Spring::new(1.0));
                    d.draw(&layer, &art).unwrap();
                    layer.canvas.snapshot().unwrap().save(dir.join(format!("edge_{name}_{kind}.png"))).unwrap();
                }
            }
        }
    }

    /// What is in the dock on this computer, and whether Windows knows it.
    #[test]
    #[ignore]
    fn lists_the_real_dock() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        let (send, asked) = channel();
        let (out, news) = channel();
        send.send(Ask::Apps).unwrap();
        drop(send);
        finder(asked, out);
        let Ok(News::Apps(all, pins)) = news.recv() else { panic!() };
        let mut d = Dock::new(Wish::default());
        (d.apps, d.from_windows) = (all, pins);
        d.arrange(switcher::shown().into_iter().map(|w| (w.0 as isize, icons::identity(w))).collect());
        for i in &d.items {
            let known = icons::load(&i.app.id, 32).is_ok();
            println!("{} | pinned {} | known {known} | {} | {}", i.app.name, i.pinned, i.app.id, i.app.file);
            for h in &i.windows {
                let mut r = RECT::default();
                let _ = unsafe { GetWindowRect(HWND(*h as _), &mut r) };
                println!("      {} {}x{} min {}", platform::class_name(HWND(*h as _)), r.right - r.left, r.bottom - r.top, unsafe { IsIconic(HWND(*h as _)) }.as_bool());
            }
        }
    }

    #[test]
    fn a_click_is_for_the_icon_that_was_pressed() {
        let mut d = dock(4);
        let (middles, _) = d.rest();
        d.mouse = ((middles[1] + middles[2]) / 2.0 - 2.0, TALL - 30.0);
        d.down = d.mouse;
        d.held = d.items[1].app.id.clone();
        // The neighbor has grown to where the mouse is.
        d.mouse.0 += 4.0;
        assert_eq!(d.meant(Some(Spot::App(1))), Some(1));
        d.mouse.0 += 40.0;
        assert_eq!(d.meant(Some(Spot::App(1))), None);
        assert_eq!((in_front(&[5, 7], 7), in_front(&[5], 7)), (Some(7), None));
    }

    #[test]
    fn dragging_changes_the_order() {
        let mut d = dock(3);
        let (middles, _) = d.rest();
        d.drag = Some((0, middles[0], false));
        d.mouse.0 = middles[2] + 400.0;
        d.pull();
        assert_eq!(d.items.iter().map(|i| i.app.name.as_str()).collect::<Vec<_>>(), ["File Explorer", "Notepad", "Discord", "Chrome"]);
        assert_eq!(d.drag.map(|g| g.0), Some(2));
    }

    /// Saves how it looks into `RP_SHOTS`, with what is really there.
    #[test]
    #[ignore]
    fn picture_of_the_dock() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            theme::wear();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let (ask, asked) = channel();
            let (send, news) = channel();
            crate::load::spawn(move || finder(asked, send));
            ask.send(Ask::Status).unwrap();
            ask.send(Ask::Apps).unwrap();
            let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let layer = Layer::new(paint::device().unwrap(), hwnd, (1920, TALL as u32), 1.0).unwrap();
            let style = match std::env::var("RP_BAR").as_deref() { Ok("tint") => Bar::Tint, Ok("clear") => Bar::Clear, _ => Bar::Dock };
            let number = |n: &str, or| std::env::var(n).map_or(or, |v| v.parse().unwrap());
            let bar = config::Taskbar { style, opacity: 100, height: number("RP_HIGH", 48), icons: number("RP_ICONS", 24), ..Default::default() };
            let mut d = Dock::new(Wish { on: true, bar, hours24: true, ..Default::default() });
            let Ok(News::Status(s)) = news.recv() else { panic!() };
            let Ok(News::Apps(all, pins)) = news.recv() else { panic!() };
            println!("{:?}", pins.iter().map(|p| &p.name).collect::<Vec<_>>());
            (d.status, d.apps, d.from_windows) = (s, all, pins);
            let open = switcher::shown();
            println!("{:?}", open.iter().map(|w| icons::identity(*w)).collect::<Vec<_>>());
            d.arrange(open.iter().map(|w| (w.0 as isize, icons::identity(*w))).collect());
            d.tick();
            let mut art = Art { cover: None, icons: HashMap::new(), accent: paint::WHITE, front: open.first().map_or(0, |w| w.0 as isize) };
            for i in &d.items {
                match icons::load(&i.app.id, 88).map(icons::trim) {
                    Ok(p) => drop(art.icons.insert(i.app.id.clone(), layer.canvas.bitmap(&p.px, p.w, p.h).unwrap())),
                    Err(e) => println!("{}: {e}", i.app.id),
                }
            }
            let save = |d: &Dock, name: &str| {
                d.draw(&layer, &art).unwrap();
                layer.canvas.snapshot().unwrap().save(dir.join(format!("dock_{name}.png"))).unwrap();
            };
            save(&d, "rest");
            // As clear as it is at first.
            d.wish.bar.opacity = config::Taskbar::default().opacity;
            save(&d, "clear");
            d.wish.bar.opacity = 100;
            (d.wish.dock.size, d.wish.dock.grow) = (80, 140);
            println!("{} icons of {}", d.items.len(), d.size());
            save(&d, "large");
            let (middles, _) = d.rest();
            d.follow(middles[6] + 9.0, TALL - 40.0);
            d.near = Spring::new(1.0);
            save(&d, "large_hover");
            d.near = Spring::new(0.0);
            (d.wish.dock.size, d.wish.dock.grow) = (52, 145);
            let (middles, _) = d.rest();
            d.follow(middles[6] + 9.0, TALL - 40.0);
            (d.near, d.label) = (Spring::new(1.0), Spring::new(1.0));
            save(&d, "hover");
            d.menu(Spot::App(6));
            d.popup.seen = Spring::new(1.0);
            (d.near, d.label) = (Spring::new(0.0), Spring::new(0.0));
            save(&d, "menu");
            d.popup = Popup::none();
            d.calendar.show();
            d.calendar.seen = Spring::new(1.0);
            let i = d.items.iter().position(|i| !i.windows.is_empty()).unwrap();
            d.show_windows(i, d.rest().0[i], 80.0, hwnd, &layer).unwrap();
            d.peek.seen = Spring::new(1.0);
            d.spot = Some(Spot::Window(0, true));
            save(&d, "calendar");
            d.peek.close();
            d.peek.clear();
            d.calendar = Calendar::new();
            let voice = |name: &str, file: &str, icon: &str, volume, quiet| Voice { name: name.into(), file: file.into(), icon: icon.into(), volume, quiet, out: String::new() };
            let id = d.items[i].app.id.clone();
            let all = vec![voice("Speakers", "", "", 62, false), voice("A game", "a", &id, 80, false), voice("Discord", "b", "", 35, false), voice("A browser", "c", &id, 40, true)];
            d.mixer.take(all, None);
            d.mixer.show();
            d.mixer.seen = Spring::new(1.0);
            d.spot = Some(Spot::Voice(mixer::Part::Line(1)));
            d.loud = Some((id, "A game  80%".into(), Instant::now()));
            (d.named, d.label) = (Some(Spot::App(i)), Spring::new(1.0));
            save(&d, "mixer");
        }
    }
}
