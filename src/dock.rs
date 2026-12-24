//! The dock: a small dark pill of large icons in place of Windows' taskbar on
//! the main monitor, and a second one with the tray and the time.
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
    Graphics::{Direct2D::{Common::*, ID2D1Bitmap}, Direct3D11::ID3D11Device, Dwm::DwmFlush, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Registry::*, SystemInformation::GetLocalTime, Threading::*},
    UI::{Accessibility::*, Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{
    cmd::{self, Cmd},
    colors,
    config::{self, Bar, Hide, Tray},
    icons::{self, Icon},
    island::{DAYS, MONTHS, Spring, clock_text},
    paint::{self, Align, Canvas, Layer, WHITE, faded, rect},
    platform,
    popup::{self, Popup, inside, row},
    shell,
    status::{self, Status},
    switcher, tap, tray,
};

/// Space around the icons, below the dock, and between icons in parts of one.
const PAD: f32 = 7.0;
const BELOW: f32 = 8.0;
const GAP: f32 = 0.13;
/// The window has room for menus above the dock.
const TALL: f32 = 420.0;
/// The mouse may leave for this long.
const GRACE: Duration = Duration::from_millis(260);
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
static THREAD: AtomicU32 = AtomicU32::new(0);
/// The Start menu is open, so the dock is there too.
static HOLD: AtomicBool = AtomicBool::new(false);
/// In pixels, from the edge of the screen; 0 without a dock.
static HEIGHT: AtomicI32 = AtomicI32::new(0);
/// Where each window has its icon.
static SPOTS: Mutex<Vec<(isize, (i32, i32))>> = Mutex::new(Vec::new());

pub fn configure(bar: &config::Taskbar, dock: &config::Dock, hours24: bool) {
    static START: Once = Once::new();
    let on = bar.style == Bar::Dock;
    *WISH.lock().unwrap() = Some(Wish { on, dock: dock.clone(), bar: bar.clone(), hours24 });
    if on {
        START.call_once(|| {
            std::thread::spawn(|| {
                if let Err(e) = run() {
                    log::error!("dock: {e:#}");
                }
                HEIGHT.store(0, SeqCst);
                bar_back();
            });
        });
    }
    if !on && mark().exists() {
        // Left behind by one that could not say goodbye.
        bar_back();
    }
    tray::configure(on && dock.tray != Tray::Off && may_host());
    wake();
}

/// Tests leave the user's taskbar and tray alone, unless told otherwise.
fn may_host() -> bool {
    !platform::tested() || std::env::var_os("RUSTPAPER_TRAY").is_some()
}

fn wake() {
    unsafe {
        let _ = PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// Keep it in sight, or no longer.
pub fn hold(on: bool) {
    if HOLD.swap(on, SeqCst) != on {
        wake();
    }
}

/// How much of the screen's lower edge it takes, if there is one.
pub fn height() -> Option<i32> {
    Some(HEIGHT.load(SeqCst)).filter(|h| *h > 0)
}

/// Where a window has its icon.
pub fn spot(window: isize) -> Option<(i32, i32)> {
    SPOTS.lock().unwrap().iter().find(|s| s.0 == window).map(|s| s.1)
}

/// RustPaper is closing.
pub fn leave() {
    LEFT.store(true, SeqCst);
    if WISH.lock().unwrap().take().is_some_and(|w| w.on) {
        // Nobody may be between looking and hiding it.
        drop(BAR.lock());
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

/// Out of sight, and out of the way of maximized windows.
fn bar_away() {
    let _alone = BAR.lock();
    if LEFT.load(SeqCst) {
        return;
    }
    let Some(bar) = platform::taskbar().filter(|_| may_host()) else { return };
    unsafe {
        if !IsWindowVisible(bar).as_bool() {
            return;
        }
        let state = bar_state(None);
        if state & ABS_AUTOHIDE == 0 {
            let _ = std::fs::write(mark(), "");
            bar_state(Some(state | ABS_AUTOHIDE));
        }
        let _ = ShowWindowAsync(bar, SW_HIDE);
    }
}

fn bar_back() {
    if !may_host() {
        return;
    }
    if let Some(bar) = platform::taskbar() {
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
    /// In lower case: what its windows call themselves, and its file.
    title: String,
    file: String,
}

enum News {
    /// All programs, and those on Windows' taskbar in their order.
    Apps(Vec<App>, Vec<App>),
    Icon(String, Icon),
    Status(Status),
}

enum Ask {
    Apps,
    Icon(String, i32),
    Status,
    Volume(i32),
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
            Ask::Icon(id, size) => icons::load(&id, size).map(|i| News::Icon(id, icons::trim(i))),
            Ask::Status => Ok(News::Status(status::read())),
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
fn belongs(running: &str, file: &str) -> bool {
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
    More,
    Quick,
    Clock,
    Small(usize),
    Choice(usize),
}

#[derive(Clone, PartialEq, Debug)]
enum Do {
    Open(String),
    Admin(String),
    Reveal(String),
    Pin(String),
    Close(Vec<isize>),
    Settings,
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
        x + self.more * self.reach * (d / 2.0 + (PI * d).sin() / (2.0 * PI))
    }
}

struct Dock {
    wish: Wish,
    /// The screen's width, and pixels in a unit.
    wide: f32,
    k: f32,
    origin: (i32, i32),
    apps: Vec<App>,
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
}

const SHEET: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.075, g: 0.075, b: 0.085, a: 1.0 };

impl Dock {
    fn new(wish: Wish) -> Self {
        Self {
            wish,
            wide: 1920.0,
            k: 1.0,
            origin: (0, 0),
            apps: Vec::new(),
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
        }
    }

    fn pins(&self) -> Vec<App> {
        let mine = &self.wish.dock.pins;
        if mine.is_empty() {
            return self.from_windows.clone();
        }
        mine.iter().filter_map(|p| self.apps.iter().chain(&self.from_windows).find(|a| a.id == *p).cloned()).collect()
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

    /// The size of an icon: as asked for, or what fits on the screen.
    fn size(&self) -> f32 {
        let asked = self.wish.dock.size.clamp(28, 96) as f32;
        let n = self.items.len().max(1) as f32;
        // The other pill needs its room, and growing takes some.
        let other = match self.wish.dock.tray {
            Tray::Off => 0.0,
            Tray::Corner => self.second_width() + 24.0,
            Tray::Beside => self.second_width() / 2.0 + 24.0,
        };
        let grows = (self.wish.dock.grow.clamp(100, 220) as f32 / 100.0 - 1.0) * REACH;
        asked.min((self.wide - 2.0 * other.max(24.0) - 2.0 * PAD) / ((n + grows) * (1.0 + GAP)))
    }

    fn high(&self) -> f32 {
        self.size() + 2.0 * PAD
    }

    fn lens(&self) -> Lens {
        let s = self.size();
        let more = (self.wish.dock.grow.clamp(100, 220) as f32 / 100.0 - 1.0) * self.near.at.max(0.0);
        Lens { mouse: self.focus, more, reach: REACH * s * (1.0 + GAP) }
    }

    /// The middle of each icon at rest, and how wide all of them are.
    fn rest(&self) -> (Vec<f32>, f32) {
        let cell = self.size() * (1.0 + GAP);
        let born = |i: &Item| i.born.at.clamp(0.0, 1.0);
        let all: f32 = self.items.iter().map(|i| cell * born(i)).sum();
        let mut x = (self.wide - all) / 2.0;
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
        let bottom = TALL - BELOW - PAD - jump;
        rect(lens.place(middle) + item.slide.at - s / 2.0, bottom - s, s, s)
    }

    /// The pill of icons.
    fn pill(&self) -> D2D_RECT_F {
        let (_, all) = self.rest();
        let (lens, m) = (self.lens(), self.wide / 2.0);
        let half = all / 2.0 + PAD - self.size() * GAP / 2.0;
        let (l, r) = (lens.place(m - half), lens.place(m + half));
        let h = self.high();
        rect(l, TALL - BELOW - h, r - l, h)
    }

    fn second_parts(&self) -> (f32, f32, f32) {
        let more = if self.small.is_empty() { 0.0 } else { 28.0 };
        (more, self.status.symbols().len() as f32 * 24.0 + 12.0, 54.0 + self.clock.1.len() as f32 * 6.0)
    }

    fn second_width(&self) -> f32 {
        let (more, quick, clock) = self.second_parts();
        more + quick + clock + 12.0
    }

    /// The parts of the second pill: small icons, status, time, and all of it.
    fn second(&self) -> Option<[D2D_RECT_F; 4]> {
        if self.wish.dock.tray == Tray::Off {
            return None;
        }
        let (more, quick, clock) = self.second_parts();
        let all = self.second_width();
        let x = match self.wish.dock.tray {
            Tray::Beside => self.pill().right + 8.0,
            _ => self.wide - all - 12.0,
        };
        let y = TALL - BELOW - LOW;
        let part = |from: f32, wide: f32| rect(x + 6.0 + from, y + 4.0, wide, LOW - 8.0);
        Some([part(0.0, more), part(more, quick), part(more + quick, clock), rect(x, y, all, LOW)])
    }

    /// Where the small icons are when they are open.
    fn shelf(&self) -> D2D_RECT_F {
        let Some([more, ..]) = self.second() else { return rect(0.0, 0.0, 0.0, 0.0) };
        let n = self.small.len();
        let (w, h) = (n.clamp(1, ACROSS) as f32 * SMALL + 12.0, n.div_ceil(ACROSS) as f32 * SMALL + 12.0);
        let x = ((more.left + more.right - w) / 2.0).clamp(8.0, self.wide - w - 8.0);
        rect(x, TALL - BELOW - LOW - 8.0 - h, w, h)
    }

    fn small_at(&self, i: usize) -> D2D_RECT_F {
        let s = self.shelf();
        rect(s.left + 6.0 + (i % ACROSS) as f32 * SMALL, s.top + 6.0 + (i / ACROSS) as f32 * SMALL, SMALL, SMALL)
    }

    /// Everything the mouse can be on.
    fn areas(&self) -> Vec<D2D_RECT_F> {
        let p = self.pill();
        // Down to the edge: nobody aims for the gap. Up to where icons grow.
        let up = self.size() * self.lens().more;
        let mut all = vec![rect(p.left - 4.0, p.top - up, p.right - p.left + 8.0, TALL - p.top + up)];
        if let Some([.., s]) = self.second() {
            all.push(rect(s.left, s.top, s.right - s.left, TALL - s.top));
        }
        if self.more.to > 0.0 {
            let s = self.shelf();
            all.push(D2D_RECT_F { bottom: s.bottom + 8.0, ..s });
        }
        if self.popup.open {
            all.push(self.popup.place);
        }
        all
    }

    fn at(&self, x: f32, y: f32) -> Option<Spot> {
        if self.popup.open && inside(self.popup.place, x, y) {
            return self.popup.at(x, y).map(Spot::Choice);
        }
        if self.more.to > 0.0 && inside(self.shelf(), x, y) {
            return (0..self.small.len()).find(|i| inside(self.small_at(*i), x, y)).map(Spot::Small);
        }
        if let Some([more, quick, clock, all]) = self.second() {
            for (r, s) in [(more, Spot::More), (quick, Spot::Quick), (clock, Spot::Clock)] {
                if (r.left..r.right).contains(&x) && y >= all.top {
                    return Some(s);
                }
            }
            if inside(all, x, y) {
                return Some(Spot::Pill);
            }
        }
        let p = self.pill();
        if !(p.left - 4.0..p.right + 4.0).contains(&x) {
            return None;
        }
        // Half of the gap belongs to each neighbour.
        let half = self.size() * GAP / 2.0;
        let (middles, _) = self.rest();
        let on = |i: usize| {
            let r = self.icon(i, middles[i]);
            (r.left - half..r.right + half).contains(&x) && y >= r.top - 2.0
        };
        (0..self.items.len()).find(|i| on(*i)).map(Spot::App).or((y >= p.top).then_some(Spot::Pill))
    }

    fn tick(&mut self) -> bool {
        let t = unsafe { GetLocalTime() };
        let date = format!("{} {} {}", &DAYS[t.wDayOfWeek as usize % 7][..3], t.wDay, &MONTHS[(t.wMonth as usize + 11) % 12][..3]);
        let now = (clock_text(t.wHour, t.wMinute, self.wish.hours24), date);
        now != std::mem::replace(&mut self.clock, now.clone())
    }

    fn color(&self) -> D2D1_COLOR_F {
        let t = &self.wish.bar;
        let ink = colors::parse(&t.color).map_or(SHEET, |[r, g, b]| D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 });
        faded(ink, t.opacity.clamp(20, 100) as f32 / 100.0)
    }

    fn draw(&self, layer: &Layer, art: &Art) -> Result<()> {
        let c = &layer.canvas;
        c.frame(|| {
            let (ink, line) = (self.color(), faded(WHITE, 0.11));
            let p = self.pill();
            let round = match self.wish.bar.radius {
                // As round as the icons in it, and the space around them.
                0 => self.size() * 0.23 + PAD,
                r => (r as f32).min(self.high() / 2.0),
            };
            c.pill(p, round, ink)?;
            c.outline(p, round, 1.0, line)?;
            let (middles, _) = self.rest();
            // What is dragged lies above the others.
            let held = self.drag.filter(|d| d.2).map(|d| d.0);
            let order = (0..self.items.len()).filter(|i| Some(*i) != held).chain(held);
            for i in order {
                let (item, mut r) = (&self.items[i], self.icon(i, middles[i]));
                if held == Some(i) {
                    let half = (r.right - r.left) / 2.0;
                    (r.left, r.right) = (self.mouse.0 - half, self.mouse.0 + half);
                }
                if self.pressed == Some(Spot::App(i)) && held.is_none() {
                    let s = (r.right - r.left) * 0.04;
                    r = D2D_RECT_F { left: r.left + s, top: r.top + 2.0 * s, right: r.right - s, bottom: r.bottom };
                }
                match art.icons.get(&item.app.id) {
                    Some(b) => c.show(b, r, 1.0),
                    None => c.pill(r, (r.right - r.left) * 0.23, faded(WHITE, 0.07))?,
                }
                if !item.windows.is_empty() || item.calls {
                    let front = item.windows.contains(&art.front);
                    let (w, x) = (if front { 14.0 } else { 4.0 }, (r.left + r.right) / 2.0);
                    let color = if item.calls { art.accent } else { faded(WHITE, if front { 0.95 } else { 0.55 }) };
                    c.pill(rect(x - w / 2.0, TALL - BELOW - 4.5, w, 3.0), 1.5, color)?;
                }
            }
            if let Some([more, quick, clock, all]) = self.second() {
                c.pill(all, LOW / 2.0, ink)?;
                c.outline(all, LOW / 2.0, 1.0, line)?;
                for (r, s) in [(more, Spot::More), (quick, Spot::Quick), (clock, Spot::Clock)] {
                    if self.spot == Some(s) && r.right > r.left {
                        c.pill(r, (r.bottom - r.top) / 2.0, faded(WHITE, if self.pressed == Some(s) { 0.14 } else { 0.08 }))?;
                    }
                }
                let ink = faded(WHITE, 0.92);
                if more.right > more.left {
                    c.glyph(if self.more.to > 0.0 { '\u{E70D}' } else { '\u{E70E}' }, 10.0, more, faded(WHITE, 0.75))?;
                }
                for (i, s) in self.status.symbols().into_iter().enumerate() {
                    c.glyph(s, 15.0, rect(quick.left + 6.0 + i as f32 * 24.0, quick.top, 24.0, quick.bottom - quick.top), ink)?;
                }
                let r = rect(clock.left + 8.0, clock.top - 1.0, clock.right - clock.left - 16.0, clock.bottom - clock.top + 2.0);
                c.line(&self.clock.1, 12.0, 400, Align::Left, r, faded(WHITE, 0.62))?;
                c.line(&self.clock.0, 13.0, 600, Align::Right, r, ink)?;
            }
            if self.more.at > 0.01 {
                let s = self.shelf();
                c.veil((self.more.at * 1.8).min(1.0), (1.0 - self.more.at) * 6.0, || {
                    c.pill(s, 14.0, D2D1_COLOR_F { a: 1.0, ..ink })?;
                    c.outline(s, 14.0, 1.0, line)?;
                    for (i, small) in self.small.iter().enumerate() {
                        let r = self.small_at(i);
                        if self.spot == Some(Spot::Small(i)) {
                            c.pill(rect(r.left + 2.0, r.top + 2.0, SMALL - 4.0, SMALL - 4.0), 8.0, faded(WHITE, 0.09))?;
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
            let chosen = match self.spot {
                Some(Spot::Choice(i)) => Some(i),
                _ => None,
            };
            self.popup.draw(c, chosen, self.pressed.is_some())
        })
    }

    fn draw_label(&self, c: &Canvas, middles: &[f32]) -> Result<()> {
        if self.label.at < 0.02 {
            return Ok(());
        }
        let (text, over) = match self.named {
            Some(Spot::App(i)) if i < self.items.len() => (self.items[i].app.name.as_str(), self.icon(i, middles[i])),
            Some(Spot::Small(i)) if i < self.small.len() => (self.small[i].tip.lines().next().unwrap_or(""), self.small_at(i)),
            _ => return Ok(()),
        };
        if text.is_empty() {
            return Ok(());
        }
        let wide = c.line_width(text, 12.5, 400)?.min(320.0) + 22.0;
        let x = ((over.left + over.right - wide) / 2.0).clamp(6.0, self.wide - wide - 6.0);
        let r = rect(x, over.top - 38.0, wide, 28.0);
        c.veil(self.label.at.min(1.0), 0.0, || {
            c.pill(r, 9.0, D2D1_COLOR_F { r: 0.135, g: 0.135, b: 0.145, a: 1.0 })?;
            c.outline(r, 9.0, 1.0, faded(WHITE, 0.1))?;
            c.line(text, 12.5, 400, Align::Left, rect(r.left + 11.0, r.top - 0.5, wide - 20.0, 28.0), faded(WHITE, 0.94))
        })
    }

    /// The menu of an icon, or of the free part of a pill.
    fn menu(&mut self, of: Spot) {
        let rows = match of {
            Spot::App(i) => {
                let Some(item) = self.items.get(i) else { return };
                let id = item.app.id.clone();
                let mut rows = vec![row(Do::Open(id.clone()), '\u{E8A7}', if item.windows.is_empty() { "Open" } else { "New window" })];
                rows.push(row(Do::Admin(id.clone()), '\u{E7EF}', "Run as administrator"));
                let file = Some(item.app.file.clone()).filter(|f| !f.is_empty() && !item.app.title.contains('!'));
                rows.extend(file.map(|f| row(Do::Reveal(f), '\u{E838}', "Open file location")));
                rows.push(match item.pinned {
                    true => row(Do::Pin(id), '\u{E77A}', "Remove from dock"),
                    false => row(Do::Pin(id), '\u{E718}', "Keep in dock"),
                });
                match item.windows.len() {
                    0 => {}
                    1 => rows.push(row(Do::Close(item.windows.clone()), '\u{E711}', "Close window")),
                    n => rows.push(row(Do::Close(item.windows.clone()), '\u{E711}', &format!("Close {n} windows"))),
                }
                rows
            }
            _ => vec![
                row(Do::Open("taskmgr.exe".into()), '\u{E9D9}', "Task Manager"),
                row(Do::Open("ms-settings:".into()), '\u{E713}', "Windows settings"),
                row(Do::Settings, '\u{E771}', "Dock settings"),
            ],
        };
        let (wide, h) = (208.0, popup::tall(rows.len()));
        let (x, top) = match of {
            Spot::App(i) => {
                let r = self.icon(i, self.rest().0[i]);
                ((r.left + r.right - wide) / 2.0, r.top)
            }
            _ => (self.mouse.0 - wide / 2.0, TALL - BELOW - self.high()),
        };
        self.popup.show(rows, wide, (x, top - 10.0 - h), rect(8.0, 0.0, self.wide - 16.0, TALL - 80.0));
        self.more.to = 0.0;
    }

    /// Move what is dragged to the place the mouse is at.
    fn pull(&mut self) {
        let Some((i, from, _)) = self.drag else { return };
        if (self.mouse.0 - from).abs() > 8.0 {
            self.drag = Some((i, from, true));
        }
        let Some((i, from, true)) = self.drag else { return };
        let (middles, _) = self.rest();
        let lens = self.lens();
        let pins = self.items.iter().filter(|x| x.pinned).count();
        let near = |j: &usize| (lens.place(middles[*j]) - self.mouse.0).abs() as i32;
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
        let last = item.windows.last().copied();
        match item.windows.iter().position(|h| *h == front) {
            _ if new || last.is_none() => {
                item.jumps = Some(Instant::now());
                icons::launch(&item.app.id);
            }
            Some(_) if item.windows.len() == 1 => shell::minimize(HWND(front as _)),
            // The one not seen for longest, so that each has its turn.
            Some(_) => tap::activate(HWND(last.unwrap() as _)),
            None => tap::activate(HWND(item.windows[0] as _)),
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
                    let _ = unsafe { PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
            }
            Do::Settings => crate::ui::ask_settings(),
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
        }
        match i {
            Input::Down => {
                self.pressed = spot;
                if let Some(Spot::App(i)) = spot {
                    self.drag = self.items[i].pinned.then_some((i, self.mouse.0, false));
                }
            }
            Input::Click => {
                let dragged = self.drag.take().is_some_and(|d| d.2);
                let pressed = self.pressed.take();
                if dragged {
                    return self.keep_pins();
                }
                match spot.filter(|_| pressed == spot) {
                    Some(Spot::App(i)) => self.choose(i, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0),
                    Some(Spot::Choice(i)) => {
                        self.popup.close();
                        if let Some(what) = self.popup.rows.get(i).map(|r| r.what.clone()) {
                            self.order(what);
                        }
                    }
                    Some(Spot::More) => self.more.to = 1.0 - self.more.to,
                    Some(Spot::Quick) => icons::launch("ms-actioncenter:controlcenter/&showFooter=true"),
                    Some(Spot::Clock) => icons::launch("ms-actioncenter:"),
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
                Some(Spot::Choice(_)) | None => {}
                Some(s) => self.menu(s),
            },
            Input::Middle => {
                if let Some(Spot::App(i)) = spot {
                    self.choose(i, true);
                }
            }
            Input::Wheel(by) => {
                if matches!(spot, Some(Spot::Quick)) {
                    let _ = ask.send(Ask::Volume(by));
                }
            }
        }
    }

    /// Follow the mouse; true if something looks different now.
    fn follow(&mut self, x: f32, y: f32) -> bool {
        let old = (self.mouse, self.spot);
        self.mouse = (x, y);
        let on = self.drag.is_some() || self.areas().first().is_some_and(|r| inside(*r, x, y)) && !self.popup.open;
        if on {
            self.focus = x;
        }
        self.near.to = if on { 1.0 } else { 0.0 };
        self.spot = self.at(x, y);
        self.pull();
        let named = self.spot.filter(|s| matches!(s, Spot::App(_) | Spot::Small(_)) && !self.popup.open && self.drag.is_none_or(|d| !d.2));
        if named.is_some() {
            self.named = named;
        }
        self.label.to = if named.is_some() { 1.0 } else { 0.0 };
        old != (self.mouse, self.spot)
    }

    fn springs(&mut self) -> impl Iterator<Item = &mut Spring> {
        let own = [&mut self.near, &mut self.label, &mut self.more, &mut self.popup.seen];
        own.into_iter().chain(self.items.iter_mut().flat_map(|i| [&mut i.born, &mut i.slide]))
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

    /// Publish where windows go when they minimize.
    fn tell(&self) {
        let (middles, _) = self.rest();
        let y = self.origin.1 + ((TALL - BELOW - PAD - self.size() * 0.5) * self.k) as i32;
        let at = |x: f32| self.origin.0 + (x * self.k) as i32;
        let spots = self.items.iter().zip(middles).flat_map(|(i, x)| i.windows.iter().map(move |h| (*h, (at(x), y))));
        *SPOTS.lock().unwrap() = spots.collect();
        HEIGHT.store(((self.high() + BELOW) * self.k) as i32, SeqCst);
    }
}

/// What is drawn with, besides the layer.
struct Art {
    icons: HashMap<String, ID2D1Bitmap>,
    accent: D2D1_COLOR_F,
    front: isize,
}

/// The monitor it is on, and pixels in a unit.
fn screen() -> (RECT, f32) {
    unsafe {
        let monitor = match platform::tested() {
            false => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
            true => MonitorFromWindow(platform::front(), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        (info.rcMonitor, dpi as f32 / 96.0)
    }
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, _: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && child == 0 {
        STIR.with_borrow_mut(|s| s.0 = true);
    }
}

/// How far the pill is from fully up when it is away.
fn deep(d: &Dock) -> f32 {
    (d.high() + BELOW + 6.0) * d.k
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        THREAD.store(GetCurrentThreadId(), SeqCst);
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
        let hook = |e| SetWinEventHook(e, e, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        let _hooks = [hook(EVENT_SYSTEM_FOREGROUND), hook(EVENT_OBJECT_CLOAKED), hook(EVENT_OBJECT_UNCLOAKED)];
        let (ask, asked) = channel();
        let (send, news) = channel();
        std::thread::spawn(move || finder(asked, send));

        let mut d = Dock::new(WISH.lock().unwrap().clone().unwrap_or_default());
        let mut pixels: HashMap<String, Arc<Icon>> = HashMap::new();
        let mut wanted: HashSet<String> = HashSet::new();
        let mut art = Art { icons: HashMap::new(), accent: D2D1_COLOR_F { r: 1.0, g: 0.62, b: 0.26, a: 1.0 }, front: 0 };
        let mut device: Option<ID3D11Device> = None;
        let mut layer: Option<Layer> = None;
        let (mut place, mut large) = (RECT::default(), 0);
        let mut seen = Spring::new(0.0);
        let (mut since, mut gone) = (Instant::now(), None::<Instant>);
        let mut out = Instant::now();
        let (mut look, mut fresh) = (Instant::now(), Instant::now());
        let mut last = Instant::now();
        let mut region = Vec::new();
        let mut stale = true;
        let mut blocked = false;
        let _ = ask.send(Ask::Apps);
        let _ = ask.send(Ask::Status);
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let mut redraw = false;
            // Settings.
            if let Some(w) = WISH.lock().unwrap().clone().filter(|w| *w != d.wish) {
                let was = std::mem::replace(&mut d.wish, w);
                (stale, redraw) = (true, true);
                look = Instant::now();
                if was.on && !d.wish.on {
                    let _ = ShowWindow(view, SW_HIDE);
                    let _ = ShowWindow(edge, SW_HIDE);
                    (seen, gone) = (Spring::new(0.0), None);
                    HEIGHT.store(0, SeqCst);
                    SPOTS.lock().unwrap().clear();
                    bar_back();
                }
            }
            if !d.wish.on {
                WaitMessage()?;
                continue;
            }
            for n in news.try_iter() {
                match n {
                    News::Apps(all, pins) => {
                        (d.apps, d.from_windows) = (all, pins);
                        // Programs that were unknown may have a name now.
                        stale = true;
                    }
                    News::Icon(id, i) => {
                        art.icons.remove(&id);
                        pixels.insert(id, Arc::new(i));
                    }
                    News::Status(s) => d.status = s,
                }
                redraw = true;
            }
            let up = seen.to > 0.0;
            // What is where.
            if Instant::now() >= look {
                look = Instant::now() + Duration::from_millis(1000);
                bar_away();
                let (r, k) = screen();
                if (r, k) != (place, d.k) {
                    (place, d.k, layer) = (r, k, None);
                    d.wide = (r.right - r.left) as f32 / k;
                    let tall = (TALL * k).ceil() as i32;
                    d.origin = (r.left, r.bottom - tall);
                    SetWindowPos(edge, Some(HWND_TOPMOST), r.left, r.bottom - 2, r.right - r.left, 2, SWP_NOACTIVATE)?;
                }
                let now = platform::filled(place);
                blocked = now;
                if blocked == IsWindowVisible(edge).as_bool() {
                    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | if blocked { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
                    let _ = SetWindowPos(edge, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                }
                redraw |= d.tick();
                if up {
                    let _ = ask.send(Ask::Status);
                    let small = tray::all();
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
            let calls = STIR.with_borrow_mut(|s| {
                stale |= std::mem::take(&mut s.0);
                std::mem::take(&mut s.1)
            });
            let front = platform::front().0 as isize;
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
                let all = switcher::shown();
                d.known.retain(|h, _| all.iter().any(|w| w.0 as isize == *h));
                let mut now = Vec::new();
                for w in all {
                    let h = w.0 as isize;
                    now.push((h, d.known.entry(h).or_insert_with(|| icons::identity(w)).clone()));
                }
                d.arrange(now);
                let unknown = d.items.iter().any(|i| d.apps.iter().all(|a| a.id != i.app.id));
                if unknown && !d.apps.is_empty() && fresh.elapsed() > Duration::from_secs(60) {
                    fresh = Instant::now();
                    let _ = ask.send(Ask::Apps);
                }
                d.tell();
                redraw = true;
            }
            for h in calls {
                for i in d.items.iter_mut().filter(|i| i.windows.contains(&h) && h != front) {
                    i.calls = true;
                    redraw = true;
                }
            }
            // As large as they ever get, so they stay sharp.
            let size = (d.size() * d.k * d.wish.dock.grow.clamp(100, 220) as f32 / 100.0 * 1.15).ceil() as i32;
            if size != large {
                large = size;
                wanted.clear();
            }
            for i in &d.items {
                if wanted.insert(i.app.id.clone()) {
                    let _ = ask.send(Ask::Icon(i.app.id.clone(), size));
                }
            }

            // In sight or not.
            let hold = HOLD.load(SeqCst);
            let mouse = platform::cursor().map_or((-9999.0, 0.0), |(x, y)| ((x - d.origin.0) as f32 / d.k, (y - d.origin.1) as f32 / d.k));
            let buttons = [VK_LBUTTON, VK_RBUTTON].iter().any(|b| GetAsyncKeyState(b.0 as i32) < 0);
            let over = up && (d.areas().iter().any(|r| inside(*r, mouse.0, mouse.1)) || mouse.1 >= TALL - 3.0 && mouse.1 < TALL && (0.0..d.wide).contains(&mouse.0));
            if over || d.drag.is_some() {
                out = Instant::now();
            } else if buttons && up {
                // A click elsewhere is a click elsewhere.
                d.popup.close();
                d.more.to = 0.0;
            }
            let free = d.wish.dock.hide == Hide::Covered && !blocked && {
                let p = d.pill();
                let px = |v: f32| (v * d.k) as i32;
                let r = crate::geom::Rect::new(
                    d.origin.0 + px(p.left), d.origin.1 + px(p.top), d.origin.0 + px(p.right), d.origin.1 + px(TALL));
                look = look.min(Instant::now() + Duration::from_millis(250));
                !platform::opaque_windows().iter().any(|w| w.l < r.r && w.r > r.l && w.t < r.b && w.b > r.t)
            };
            let tested = platform::tested() && std::env::var_os("RUSTPAPER_DOCK").is_some();
            let want = hold || free || tested || d.popup.open || d.more.to > 0.0
                || !blocked && (near_edge && !buttons || up && out.elapsed() < GRACE);
            if want && !up {
                let began = Instant::now();
                if layer.as_ref().is_none_or(|l| l.canvas.lost()) {
                    art.icons.clear();
                    let size = ((place.right - place.left) as u32, (TALL * d.k).ceil() as u32);
                    SetWindowPos(view, None, d.origin.0, d.origin.1, size.0 as i32, size.1 as i32, SWP_NOACTIVATE | SWP_NOZORDER)?;
                    let made = Layer::new(paint::warm(&mut device)?, view, size, d.k)?;
                    made.pose(1.0, 0.0, 0.0)?;
                    layer = Some(made);
                }
                d.tick();
                d.small = tray::all();
                look = Instant::now();
                out = Instant::now();
                redraw = true;
                if gone.take().is_some() {
                    seen.step(since.elapsed().as_secs_f32().min(2.0));
                } else {
                    seen = Spring::new(0.0);
                    (d.near, d.label) = (Spring::new(0.0), Spring::new(0.0));
                }
                (seen.to, since) = (1.0, Instant::now());
                log::debug!("dock: {} icons after {:?}", d.items.len(), began.elapsed());
            }
            let Some(l) = layer.as_mut().filter(|_| seen.to > 0.0 || gone.is_some()) else {
                let wait = look.saturating_duration_since(Instant::now()).as_millis() as u32 + 1;
                platform::rest(if stale { 1 } else { wait });
                last = Instant::now();
                continue;
            };
            let first = !up && seen.to > 0.0;

            // Moving.
            if seen.to > 0.0 {
                redraw |= d.follow(mouse.0, mouse.1);
                for i in INPUT.take() {
                    d.input(i, &ask);
                    redraw = true;
                }
            } else {
                INPUT.take();
            }
            let now = Instant::now();
            let moving = d.step(now.duration_since(last).as_secs_f32().min(0.05));
            last = now;
            if redraw || moving {
                for i in &d.items {
                    if !art.icons.contains_key(&i.app.id)
                        && let Some(p) = pixels.get(&i.app.id)
                    {
                        art.icons.insert(i.app.id.clone(), l.canvas.bitmap(&p.px, p.w, p.h)?);
                    }
                }
                if let Err(e) = d.draw(l, &art) {
                    log::warn!("dock: {e:#}");
                    let _ = ShowWindow(view, SW_HIDE);
                    (layer, seen, gone) = (None, Spring::new(0.0), None);
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                // Clicks beside the pills belong to whatever is below.
                let px = |v: f32| (v * d.k).round() as i32;
                let mut parts: Vec<[i32; 4]> = d.areas().iter().map(|r| [px(r.left), px(r.top) - 1, px(r.right) + 1, px(r.bottom) + 1]).collect();
                // Everything drawn has to be in there too.
                if d.label.at > 0.0 {
                    parts.push([0, px(TALL - BELOW - d.high() * 2.0 - 110.0), px(d.wide), px(TALL - BELOW - d.high())]);
                }
                if d.popup.seen.at > 0.0 {
                    let r = d.popup.place;
                    parts.push([px(r.left), px(r.top), px(r.right) + 1, px(r.bottom) + 8]);
                }
                if d.more.at > 0.0 {
                    let r = d.shelf();
                    parts.push([px(r.left), px(r.top), px(r.right) + 1, px(r.bottom) + 8]);
                }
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
                l.rise(seen, deep(&d))?;
                SetWindowPos(view, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            }
            if !want && seen.to > 0.0 {
                seen.step(since.elapsed().as_secs_f32().min(2.0));
                (seen.to, since) = (0.0, Instant::now());
                d.near.to = 0.0;
                d.label.to = 0.0;
                gone = Some(since + Duration::from_secs_f32(l.rise(seen, deep(&d))? * 0.85));
            }
            if gone.is_some_and(|g| Instant::now() >= g) {
                let _ = ShowWindow(view, SW_HIDE);
                (seen, gone) = (Spring::new(0.0), None);
                d.pressed = None;
                continue;
            }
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
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let (ask, asked) = channel();
            let (send, news) = channel();
            std::thread::spawn(move || finder(asked, send));
            ask.send(Ask::Status).unwrap();
            ask.send(Ask::Apps).unwrap();
            let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let layer = Layer::new(paint::device().unwrap(), hwnd, (1920, TALL as u32), 1.0).unwrap();
            let bar = config::Taskbar { style: Bar::Dock, opacity: 100, ..Default::default() };
            let mut d = Dock::new(Wish { on: true, bar, hours24: true, ..Default::default() });
            let Ok(News::Status(s)) = news.recv() else { panic!() };
            let Ok(News::Apps(all, pins)) = news.recv() else { panic!() };
            println!("{:?}", pins.iter().map(|p| &p.name).collect::<Vec<_>>());
            (d.status, d.apps, d.from_windows) = (s, all, pins);
            let open = switcher::shown();
            println!("{:?}", open.iter().map(|w| icons::identity(*w)).collect::<Vec<_>>());
            d.arrange(open.iter().map(|w| (w.0 as isize, icons::identity(*w))).collect());
            d.tick();
            let mut art = Art { icons: HashMap::new(), accent: WHITE, front: open.first().map_or(0, |w| w.0 as isize) };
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
            let (middles, _) = d.rest();
            d.follow(middles[6] + 9.0, TALL - 40.0);
            (d.near, d.label) = (Spring::new(1.0), Spring::new(1.0));
            save(&d, "hover");
            d.menu(Spot::App(6));
            d.popup.seen = Spring::new(1.0);
            (d.near, d.label) = (Spring::new(0.0), Spring::new(0.0));
            save(&d, "menu");
        }
    }
}
