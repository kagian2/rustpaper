//! A calm Start menu on the Windows key: the time, a few chosen programs, and
//! whatever one types. Everything else waits behind "All apps".
//!
//! The Start button of the taskbar and Win with another key stay Windows' own.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, *}, Dwm::DwmFlush, Gdi::*},
    System::{
        Com::*, LibraryLoader::GetModuleHandleW, Power::SetSuspendState, Registry::*, RemoteDesktop::*, Shutdown::LockWorkStation,
        SystemInformation::GetLocalTime, Threading::*,
    },
    UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::w;
use windows_numerics::Matrix3x2;

use crate::{
    apps, clips,
    cmd::{self, Cmd},
    colors::Rgb,
    config::{self, Edge, Opens}, dock,
    find::{self, Kind, kind},
    games, hours,
    icons::{self, Icon},
    island::{DAYS, MONTHS, Spring, clock_text},
    pack, paint::{self, Align, Canvas, Layer, WHITE, faded, rect},
    platform,
    popup::{self, Popup, inside, row},
    sums, tap,
    theme::{self, Skin},
    timer, todo,
};

/// In units of 1/96 inch.
const W: f32 = 616.0;
const H: f32 = 452.0;
/// Text and icons start here, and end as far from the right.
const LINE: f32 = 56.0;
const FOOT: f32 = 64.0;
/// The chosen programs: where they start, and one of them.
const COLUMNS: usize = 6;
const CELL: (f32, f32) = (92.0, 100.0);
const ICON: f32 = 44.0;
const ROW: f32 = 44.0;
const SMALL: f32 = 28.0;
/// And for what was copied, where pictures need some room.
const CLIP: f32 = 58.0;
/// A game with its name, and its cover. The outer covers line up with the text
/// above.
const TILE: (f32, f32) = (104.0, 200.0);
const COVER: (f32, f32) = (88.0, 132.0);
/// Marks the id of a game when its cover is meant.
const ART: &str = "cover ";
/// How many programs are chosen for those who did not choose any.
const FEW: usize = COLUMNS * 2;
/// Name lists change when programs are installed.
const FRESH: Duration = Duration::from_secs(60);

const NORMAL: i32 = 400;
const LIGHT: i32 = 300;

/// How often the key was pressed and not looked at yet.
static TOGGLE: AtomicU32 = AtomicU32::new(0);
/// The Windows key went down, so it will open in a moment.
static SOON: AtomicBool = AtomicBool::new(false);
static CONFIG: Mutex<Option<config::Start>> = Mutex::new(None);
/// A 24-hour clock, and the color of the wallpaper.
static LOOK: Mutex<(bool, Option<Rgb>)> = Mutex::new((true, None));
static WAKE: LazyLock<usize> =
    LazyLock::new(|| unsafe { CreateEventW(None, false, false, None).expect("event").0 as usize });

pub fn configure(c: &config::Start, hours24: bool) {
    static START: Once = Once::new();
    *CONFIG.lock().unwrap() = Some(c.clone());
    LOOK.lock().unwrap().0 = hours24;
    games::configure(c.games, c.on || dock::on());
    if c.on || clips::on() {
        START.call_once(|| {
            // Until it is ready again, the key is Windows' own.
            platform::keep("start menu", run, || tap::alive(tap::Part::Start, false));
        });
        wake();
    }
}

/// Whether there is one of ours.
pub fn on() -> bool {
    CONFIG.lock().unwrap().as_ref().is_some_and(|c| c.on)
}

pub fn color(c: Option<Rgb>) {
    LOOK.lock().unwrap().1 = c;
}

/// The color of the wallpaper.
pub fn tint() -> D2D1_COLOR_F {
    let color = LOOK.lock().unwrap().1;
    color.map_or(WHITE, |[r, g, b]| D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 })
}

pub fn wake() {
    unsafe {
        let _ = SetEvent(HANDLE(*WAKE as _));
    }
}

pub fn toggle() {
    if crate::ui::away() {
        return;
    }
    if CONFIG.lock().unwrap().as_ref().is_some_and(|c| c.on) {
        TOGGLE.fetch_add(1, SeqCst);
        wake();
    }
}

/// Open it with what was copied, or close it there.
pub fn clips() {
    COPIED.store(true, SeqCst);
    TOGGLE.fetch_add(1, SeqCst);
    wake();
}

static COPIED: AtomicBool = AtomicBool::new(false);

/// Draw it already, so that it is there the moment the key is let go.
pub fn soon() {
    SOON.store(true, SeqCst);
    wake();
}

/// When it last began to close.
static CLOSED: Mutex<Option<Instant>> = Mutex::new(None);

/// It was open until a moment ago.
pub fn just_left() -> bool {
    CLOSED.lock().unwrap().is_some_and(|c| c.elapsed() < Duration::from_millis(600))
}

/// RustPaper is closing.
pub fn leave() {
    release();
}

fn pins() -> Vec<String> {
    CONFIG.lock().unwrap().as_ref().map(|c| c.pins.clone()).unwrap_or_default()
}

/// Name and id.
type App = (String, String);

enum News {
    /// All programs, and the few to begin with.
    Apps(Vec<App>, Vec<String>),
    Icon(String, i32, Icon),
    /// For what was typed: files, and what others ask Google.
    Files(String, Vec<App>),
    Asks(String, Vec<String>),
}

/// An icon and its size, or `None` for the names of all programs.
type Ask = Option<(String, i32)>;

/// Reads names and icons, as that can take long.
fn reader(asked: Receiver<Ask>, news: Sender<News>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut todo: Vec<Ask> = Vec::new();
    loop {
        if todo.is_empty() {
            let Ok(a) = asked.recv() else { return };
            todo.push(a);
        }
        // The newest first: that is what one looks at now.
        todo.extend(asked.try_iter());
        let found = match todo.pop().flatten() {
            None => icons::programs().map(|all| {
                let few = suggest(&all, &used(), &on_taskbar());
                News::Apps(all, few)
            }),
            Some((id, size)) => match id.strip_prefix(ART) {
                Some(game) => games::cover(game, size * 3),
                None => icons::load(&find::icon(&id), size),
            }
            .map(|i| News::Icon(id, size, i)),
        };
        match found {
            Ok(n) => {
                if news.send(n).is_err() {
                    return;
                }
                wake();
            }
            Err(e) => log::debug!("start menu: {e:#}"),
        }
    }
}

/// Looks for files, or for what others ask Google, on a thread of its own as
/// either may take a moment. What was typed, and whether it is for Google.
fn seeker(asked: Receiver<(String, bool)>, news: Sender<News>) {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut index: Option<find::Files> = None;
    while let Ok(first) = asked.recv() {
        // Only the last letter counts.
        let (typed, web) = asked.try_iter().last().unwrap_or(first);
        let found = if web {
            find::suggestions(&typed).map(|a| News::Asks(typed, a))
        } else {
            (|| {
                if let Some(all) = crate::index::find(&typed, None, find::dull, 40) {
                    return Ok(News::Files(typed.clone(), all.into_iter().map(|f| (f.name, f.path)).collect()));
                }
                if index.is_none() {
                    index = Some(find::Files::open()?);
                }
                Ok(News::Files(typed.clone(), index.as_ref().unwrap().find(&typed)?))
            })()
        };
        match found {
            Ok(n) => {
                if news.send(n).is_err() {
                    return;
                }
                wake();
            }
            Err(e) => {
                log::debug!("search: {e:#}");
                // It may have been restarted.
                index = None;
            }
        }
    }
}

/// How often programs were started from Windows' own menu, by id. Windows
/// counts that itself, unless told not to.
fn used() -> HashMap<String, u32> {
    let path = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist\{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}\Count");
    let mut all = HashMap::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, path, None, KEY_READ, &mut key).is_err() {
            return all;
        }
        for i in 0.. {
            let (mut name, mut n) = ([0u16; 1024], 1024);
            let (mut data, mut size) = ([0u8; 256], 256);
            let r = RegEnumValueW(key, i, Some(windows_core::PWSTR(name.as_mut_ptr())), &mut n, None, None, Some(data.as_mut_ptr()), Some(&mut size));
            if r == ERROR_MORE_DATA {
                continue;
            }
            if r.is_err() {
                break;
            }
            if size >= 8 {
                let count = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                all.insert(rot13(&String::from_utf16_lossy(&name[..n as usize])), count);
            }
        }
        let _ = RegCloseKey(key);
    }
    all
}

/// Windows writes the names there like this.
fn rot13(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'a'..='m' | 'A'..='M' => (c as u8 + 13) as char,
            'n'..='z' | 'N'..='Z' => (c as u8 - 13) as char,
            _ => c,
        })
        .collect()
}

/// Names of the programs that were put on the taskbar.
fn on_taskbar() -> Vec<String> {
    let Some(dir) = std::env::var_os("APPDATA") else { return Vec::new() };
    let dir = std::path::Path::new(&dir).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files.filter_map(|f| Some(f.path().file_stem()?.to_string_lossy().into_owned())).collect()
}

/// What most people want at hand, best first.
const COMMON: [&str; 24] = [
    "File Explorer", "Google Chrome", "Opera GX Browser", "Opera Browser", "Firefox", "Brave", "Vivaldi",
    "Discord", "Steam", "Spotify", "Epic Games Launcher", "XBOX", "Visual Studio Code", "OBS Studio", "Settings",
    "Terminal", "Notepad", "Photos", "Media Player", "Calculator", "Paint", "Snipping Tool", "Microsoft Store", "Microsoft Edge",
];

/// A good first choice: often used, then common ones, those on the taskbar
/// before others, then the rest of the taskbar.
/// The programs to begin with, before anybody chose some.
pub fn first(all: &[App]) -> Vec<String> {
    suggest(all, &used(), &on_taskbar())
}

fn suggest(all: &[App], used: &HashMap<String, u32>, taskbar: &[String]) -> Vec<String> {
    let mut best: Vec<_> = all
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let count = used.get(a.1.trim_start_matches("shell:AppsFolder\\")).copied().unwrap_or(0);
            let common = COMMON.iter().position(|c| c.eq_ignore_ascii_case(&a.0));
            let there = taskbar.iter().any(|t| t.eq_ignore_ascii_case(&a.0));
            // Once or twice says nothing.
            let often = if count > 2 { count } else { 0 };
            (often > 0 || there || common.is_some())
                .then(|| ((std::cmp::Reverse(often), common.is_none(), !there, common.unwrap_or(0), i), a.1.clone()))
        })
        .collect();
    best.sort();
    best.into_iter().take(FEW).map(|b| b.1).collect()
}

/// The part of a name one needs below an icon.
fn short(name: &str) -> &str {
    if name == "Visual Studio Code" {
        return "VS Code";
    }
    // Some carry their version.
    let version = |w: &str| w.contains('.') && w.starts_with(|c: char| c.is_ascii_digit());
    let name = name.rsplit_once(' ').filter(|n| version(n.1)).map_or(name, |n| n.0);
    let n = ["Google ", "Microsoft "].iter().find_map(|s| name.strip_prefix(s)).unwrap_or(name);
    [" Browser", " Launcher"].iter().find_map(|s| n.strip_suffix(s)).unwrap_or(n)
}

/// What a name is sorted under.
fn letter(name: &str) -> char {
    name.chars().next().and_then(|c| c.to_uppercase().next()).filter(|c| c.is_alphabetic()).unwrap_or('#')
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Power {
    Lock,
    Sleep,
    Restart,
    Recovery,
    Off,
    SignOut,
    Switch,
}

/// What the small menus can do.
#[derive(Clone, PartialEq, Debug)]
enum Do {
    Power(Power),
    Open(String),
    Admin(String),
    Reveal(String),
    Pin(String),
    /// The same for our dock.
    Dock(String),
    /// See `timer.rs`.
    Timer(String),
    /// Text for the clipboard.
    Copy(String),
    /// Something copied before: into the window one came from, only onto the
    /// clipboard, or out of the list.
    Paste(String),
    Again(String),
    Forget(String),
    ForgetAll,
    /// Name and id. Asks once more first.
    Uninstall(String, String),
}

fn power(p: Power) {
    let system = |args: &'static str| {
        crate::load::spawn(move || {
            let exe = crate::admin::system("shutdown.exe").to_string_lossy().into_owned();
            use std::os::windows::process::CommandExt;
            // Without force: programs with unsaved work may still object.
            let done = std::process::Command::new(&exe).args(args.split(' ')).creation_flags(CREATE_NO_WINDOW.0).status();
            if !done.as_ref().is_ok_and(|s| s.success()) {
                log::warn!("start menu: shutdown {args}: {done:?}");
                // Some accounts may only do this as administrator.
                if args.contains("/o") {
                    icons::start(&exe, args, w!("runas"));
                }
            }
        });
    };
    unsafe {
        match p {
            Power::Lock => drop(LockWorkStation()),
            // Only returns when the PC is awake again.
            Power::Sleep => drop(crate::load::spawn(|| SetSuspendState(false, false, false))),
            Power::Restart => system("/r /t 0"),
            // The blue page with repair tools, as with Shift in Windows.
            Power::Recovery => system("/r /o /t 0"),
            Power::Off => system("/s /t 0"),
            Power::SignOut => system("/l"),
            // To the page where one chooses who signs in; everything stays open.
            Power::Switch => {
                if let Err(e) = WTSDisconnectSession(None, WTS_CURRENT_SESSION, false) {
                    log::warn!("start menu: {e}");
                    let _ = LockWorkStation();
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Input {
    Letter(char),
    Key(u16),
    /// And whether the button is down.
    Move(f32, f32, bool),
    Down(f32, f32),
    Click(f32, f32),
    Right(f32, f32),
    Middle(f32, f32),
    /// Enter with Ctrl and Shift.
    Admin,
    /// To the page for Google, or back from there.
    Page(bool),
    /// Whether it is down.
    Shift(bool),
    Wheel(f32),
    /// The mouse left.
    Out,
    /// Another window was chosen.
    Away,
}

thread_local! {
    static INPUT: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum View {
    Home,
    Found,
    All,
    /// For questions to Google.
    Web,
    /// What was copied.
    Clips,
    Games,
}

/// Something one can choose.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    App(usize),
    /// To all apps, or back from there.
    All,
    /// To what was copied, or back from there.
    Clips,
    /// The same for games.
    Games,
    User,
    Power,
    Choice(usize),
    /// Which of the letters.
    Letter(usize),
}

struct Menu {
    f: Form,
    /// Colors of tiles, from their icons.
    hues: RefCell<HashMap<String, D2D1_COLOR_F>>,
    apps: Vec<App>,
    few: Vec<String>,
    /// Last played first; and all that typing finds, if there are any.
    games: Vec<App>,
    /// Seconds played, by the id of the game.
    totals: HashMap<String, u64>,
    both: Vec<App>,
    /// Their page is shown.
    play: bool,
    /// How their names break into lines, and the size of the letters.
    names: RefCell<HashMap<String, (Vec<String>, f32)>>,
    icons: HashMap<String, Icon>,
    typed: String,
    /// What there is for that; see `find.rs` for the ids.
    found: Vec<App>,
    /// The last files and questions, and what they were for.
    files: (String, Vec<App>),
    asks: (String, Vec<String>),
    web: bool,
    all: bool,
    clips: bool,
    /// It opened right there, so there is no way back.
    direct: bool,
    /// The small menu, and what it belongs to.
    popup: Popup<Do>,
    of: Option<Spot>,
    /// The user was asked whether they mean it.
    sure: bool,
    shift: bool,
    spot: Option<Spot>,
    pressed: Option<Spot>,
    mouse: Option<(f32, f32)>,
    scroll: Spring,
    /// The view fades in.
    turn: Spring,
    clock: (String, String),
    skin: Skin,
    user: String,
}

enum Act {
    Nothing,
    Redraw,
    Close,
    Do(Do),
}

/// How large it is in one of its styles, and where things are.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Form {
    style: Opens,
    w: f32,
    h: f32,
    /// Where text begins and ends.
    l: f32,
    r: f32,
    /// The top of the large line: the clock, what is typed, or the name of a page.
    head: f32,
    /// The links above the programs, the programs, and the lists of other pages.
    links: f32,
    grid: f32,
    list: f32,
    foot: f32,
    columns: usize,
    cell: (f32, f32),
    icon: f32,
    /// Games in a row.
    across: usize,
}

impl Form {
    /// For a monitor of this size, of which something takes `bar` at the bottom.
    fn of(style: Opens, (w, h): (f32, f32), bar: f32) -> Self {
        let card = Self {
            style, w: W, h: H, l: LINE, r: W - LINE, head: 44.0, links: 124.0, grid: 180.0, list: 120.0, foot: FOOT, columns: COLUMNS, cell: CELL, icon: ICON, across: 5,
        };
        match style {
            Opens::Card => card,
            Opens::Full => {
                let columns = ((w * 0.72 / 140.0) as usize).clamp(4, 10);
                let wide = columns as f32 * 140.0;
                let (l, head) = ((w - wide) / 2.0 + 34.0, (h * 0.07).max(44.0));
                Self {
                    w, h, l, r: w - l, head, links: head + 80.0, grid: head + 144.0, list: head + 84.0, foot: bar + FOOT + 12.0, columns, cell: (140.0, 136.0), icon: 72.0,
                    across: ((wide - 40.0) / TILE.0) as usize, ..card
                }
            }
            Opens::List => Self {
                w: 380.0, h: 580.0, l: 44.0, r: 336.0, head: 24.0, links: 78.0, grid: 118.0, list: 92.0, columns: 1, cell: (W, ROW), icon: SMALL, across: 2, ..card
            },
            Opens::Tiles => Self { w: 660.0, h: 600.0, l: 42.0, r: 618.0, grid: 176.0, columns: 4, cell: (TILED, TILED), icon: 40.0, ..card },
            Opens::Small => Self { w: 480.0, h: 396.0, l: 40.0, r: 440.0, head: 24.0, links: 78.0, grid: 120.0, list: 92.0, columns: 4, cell: (100.0, CELL.1), across: 4, ..card },
        }
    }

    fn wide(&self) -> f32 {
        self.r - self.l
    }

    /// Where lists end.
    fn end(&self) -> f32 {
        self.h - self.foot
    }

    /// The link at the right, above the programs.
    fn all(&self) -> D2D_RECT_F {
        rect(self.r - 84.0, self.links, 96.0, 32.0)
    }

    /// To what was copied, left of that.
    fn clips(&self) -> D2D_RECT_F {
        rect(self.r - 184.0, self.links, 96.0, 32.0)
    }

    /// To the games, left of all that.
    fn games(&self) -> D2D_RECT_F {
        let right = if clips::on() { self.clips().left } else { self.all().left } - 4.0;
        rect(right - 72.0, self.links, 72.0, 32.0)
    }

    /// The arrow back from all apps.
    fn back(&self) -> D2D_RECT_F {
        rect(self.l - 12.0, self.head + 10.0, 36.0, 36.0)
    }

    fn user(&self) -> D2D_RECT_F {
        rect(self.l - 8.0, self.end() + 10.0, 168.0, 40.0)
    }

    fn power(&self) -> D2D_RECT_F {
        rect(self.r - 26.0, self.end() + 12.0, 36.0, 36.0)
    }

    /// Where small menus may be.
    fn room(&self) -> D2D_RECT_F {
        rect(8.0, 8.0, self.w - 16.0, self.h - 16.0)
    }

    /// Where the letters beside all apps begin.
    fn letters(&self) -> f32 {
        self.r + 20.0
    }

    /// There is no room for a large clock.
    fn tight(&self) -> bool {
        matches!(self.style, Opens::List | Opens::Small)
    }
}

/// A place for a tile, with the gap beside it.
const TILED: f32 = 116.0;
/// How many places each tile of a row takes.
const WIDE: [[u32; 4]; 3] = [[2, 1, 1, 1], [1, 1, 1, 2], [1, 2, 1, 1]];

impl Menu {
    fn new() -> Self {
        Self {
            f: Form::of(Opens::Card, (1920.0, 1080.0), 0.0),
            hues: RefCell::default(),
            apps: Vec::new(),
            few: Vec::new(),
            games: Vec::new(),
            totals: HashMap::new(),
            both: Vec::new(),
            play: false,
            names: RefCell::default(),
            icons: HashMap::new(),
            typed: String::new(),
            found: Vec::new(),
            files: Default::default(),
            asks: Default::default(),
            web: false,
            all: false,
            clips: false,
            direct: false,
            popup: Popup::none(),
            of: None,
            sure: false,
            shift: false,
            spot: None,
            pressed: None,
            mouse: None,
            scroll: Spring::new(0.0),
            turn: Spring::new(1.0),
            clock: Default::default(),
            skin: theme::skin(SHEET),
            user: std::env::var("USERNAME").unwrap_or_default(),
        }
    }

    /// As it is when it opens.
    fn reset(&mut self) {
        (self.all, self.shift, self.spot, self.pressed, self.mouse) = (false, false, None, None, None);
        self.typed.clear();
        (self.web, self.clips, self.direct, self.play) = (false, false, false, false);
        (self.files, self.asks) = Default::default();
        self.search();
        (self.scroll, self.turn, self.popup) = (Spring::new(0.0), Spring::new(1.0), Popup::none());
        self.skin = theme::skin(SHEET);
        self.tick();
    }

    /// Read the clock; whether it shows something else now.
    fn tick(&mut self) -> bool {
        let t = unsafe { GetLocalTime() };
        let date = format!("{}, {} {}", DAYS[t.wDayOfWeek as usize % 7], t.wDay, MONTHS[(t.wMonth as usize + 11) % 12]);
        let now = (clock_text(t.wHour, t.wMinute, LOOK.lock().unwrap().0), date);
        let new = now != self.clock;
        self.clock = now;
        new
    }

    fn view(&self) -> View {
        match (self.typed.is_empty(), self.all) {
            _ if self.clips => View::Clips,
            _ if self.web => View::Web,
            (false, _) => View::Found,
            _ if self.play => View::Games,
            (_, true) => View::All,
            _ => View::Home,
        }
    }

    /// What is typed decides what there is.
    fn typing(&self) -> bool {
        matches!(self.view(), View::Found | View::Web | View::Clips)
    }

    /// Put together what there is for the typed text.
    fn search(&mut self) {
        let typed = self.typed.trim().to_string();
        let on = match self.spot {
            Some(Spot::App(i)) if i > 0 => self.found.get(i).map(|a| a.1.clone()),
            _ => None,
        };
        self.found.clear();
        if self.clips {
            self.found = clips::list(&typed);
            if let Some(i) = on.and_then(|id| self.found.iter().position(|a| a.1 == id)) {
                self.spot = Some(Spot::App(i));
            }
            return;
        }
        if typed.is_empty() {
            return;
        }
        if self.web {
            self.found.push((typed.clone(), find::google(&typed)));
            let more = self.asks.1.iter().filter(|a| !a.eq_ignore_ascii_case(&typed));
            self.found.extend(more.map(|a| (a.clone(), find::google(a))));
        } else {
            self.found.extend(timer::offers(&typed));
            self.found.extend(todo::offers(&typed));
            if let Some(a) = sums::answer(&typed) {
                self.found.push((format!("= {a}"), find::SUM.to_string() + &a.replace(',', "")));
            }
            let mut apps = find::programs(if self.games.is_empty() { &self.apps } else { &self.both }, &pins(), &typed);
            // Files come after them and should not be out of sight.
            apps.truncate(12);
            if apps.is_empty() && self.found.is_empty() && find::runs(&typed) {
                self.found.push((format!("Run \u{201C}{typed}\u{201D}"), typed.clone()));
            }
            self.found.extend(apps);
            // Those for fewer letters stay until the new ones are there.
            let low = typed.to_lowercase();
            let fits = |name: &str| low.split_whitespace().all(|w| name.to_lowercase().contains(w));
            self.found.extend(self.files.1.iter().filter(|f| self.files.0 == typed || fits(&f.0)).cloned());
            self.found.push((format!("Search Google for \u{201C}{typed}\u{201D}"), find::google(&typed)));
        }
        // Files come late; what is chosen stays chosen.
        if let Some(i) = on.and_then(|id| self.found.iter().position(|a| a.1 == id)) {
            self.spot = Some(Spot::App(i));
        }
    }

    /// Put games among the programs, in place of those that are the same.
    fn mix(&mut self) {
        let is_game = |a: &App| self.games.iter().any(|g| games::same(g, a));
        self.both = self.apps.iter().filter(|a| !is_game(a)).chain(&self.games).cloned().collect();
        self.both.sort_by_cached_key(|a| a.0.to_lowercase());
        self.search();
    }

    /// Another list of games.
    fn take(&mut self, all: &[games::Game]) {
        let on = match self.spot {
            Some(Spot::App(i)) if self.view() == View::Games => self.games.get(i).map(|g| g.1.clone()),
            _ => None,
        };
        self.games = all.iter().map(|g| (g.name.clone(), g.id.clone())).collect();
        self.totals = hours::all_totals();
        self.names.borrow_mut().clear();
        if let Some(id) = on {
            self.popup.close();
            self.spot = self.games.iter().position(|g| g.1 == id).map(Spot::App);
        }
        if self.games.is_empty() && self.play {
            self.play(false);
        }
        self.mix();
    }

    /// To the games, or back.
    fn play(&mut self, on: bool) -> Act {
        if on && self.games.is_empty() {
            return Act::Nothing;
        }
        self.popup.close();
        (self.play, self.web, self.all, self.spot) = (on, false, false, None);
        self.turn();
        Act::Redraw
    }

    /// Covers far from what is in sight, once there are many.
    fn far(&self) -> Vec<String> {
        let covers = self.icons.keys().filter(|k| k.starts_with(ART));
        if covers.clone().count() < 60 {
            return Vec::new();
        }
        let near = |i: usize| (-2.0 * self.f.h..3.0 * self.f.h).contains(&self.place(i).top);
        let near: HashSet<&str> = self.games.iter().enumerate().filter(|(i, _)| near(*i)).map(|(_, g)| g.1.as_str()).collect();
        covers.filter(|k| !near.contains(&k[ART.len()..])).cloned().collect()
    }

    /// To what was copied, or back.
    fn copied(&mut self, on: bool) {
        self.popup.close();
        (self.clips, self.web, self.all, self.play) = (on, false, false, false);
        self.typed.clear();
        self.spot = None;
        self.search();
        self.spot = (on && !self.found.is_empty()).then_some(Spot::App(0));
        self.turn();
    }

    /// To the page for Google, or back, with the same text.
    fn page(&mut self, web: bool) -> Act {
        if self.web == web || self.clips {
            return Act::Nothing;
        }
        self.popup.close();
        (self.web, self.all, self.play, self.spot) = (web, false, false, None);
        self.search();
        self.spot = (!self.typed.is_empty()).then_some(Spot::App(0));
        self.turn();
        Act::Redraw
    }

    /// The programs on the first page.
    fn chosen(&self) -> Vec<String> {
        let pins = pins();
        if pins.is_empty() { self.few.clone() } else { pins }
    }

    fn shown(&self) -> Vec<&App> {
        match self.view() {
            View::Home => {
                let first = self.chosen();
                let mut all: Vec<&App> = first.iter().filter_map(|p| self.apps.iter().chain(&self.games).find(|a| a.1 == *p)).collect();
                if self.f.style == Opens::Full {
                    // There is room for all of them.
                    all.extend(self.apps.iter().filter(|a| !first.contains(&a.1)));
                }
                all
            }
            View::Found | View::Web | View::Clips => self.found.iter().collect(),
            View::All => self.apps.iter().collect(),
            View::Games => self.games.iter().collect(),
        }
    }

    /// The first program of each letter.
    fn letters(&self) -> Vec<(char, usize)> {
        let mut all: Vec<(char, usize)> = Vec::new();
        for (i, a) in self.apps.iter().enumerate() {
            let l = letter(&a.0);
            if all.iter().all(|x| x.0 != l) {
                all.push((l, i));
            }
        }
        all
    }

    fn letter_place(&self, i: usize, count: usize) -> D2D_RECT_F {
        let tall = ((self.f.end() - self.f.list) / count.max(1) as f32).min(20.0);
        rect(self.f.letters(), self.f.list + i as f32 * tall, 20.0, tall)
    }

    /// How many are in a row, how tall it is, and where the first one starts.
    fn lines(&self) -> (usize, f32, f32) {
        match self.view() {
            View::Home => (self.f.columns, self.f.cell.1, self.f.grid),
            View::Clips => (1, CLIP, self.f.list),
            View::Games => (self.f.across, TILE.1, self.f.list),
            _ => (1, ROW, self.f.list),
        }
    }

    fn place(&self, i: usize) -> D2D_RECT_F {
        let (columns, tall, top) = self.lines();
        let y = top + (i / columns) as f32 * tall - self.scroll.at;
        if self.f.style == Opens::Tiles && self.view() == View::Home {
            let row = WIDE[i / 4 % 3];
            let before: u32 = row[..i % 4].iter().sum();
            return rect(self.f.l + before as f32 * TILED, y, row[i % 4] as f32 * TILED - 4.0, TILED - 4.0);
        }
        if columns == 1 {
            rect(self.f.l - 12.0, y, self.f.wide() + 24.0, tall)
        } else {
            let wide = if self.view() == View::Games { TILE.0 } else { self.f.cell.0 };
            rect((self.f.w - columns as f32 * wide) / 2.0 + (i % columns) as f32 * wide, y, wide, tall)
        }
    }

    fn at(&self, x: f32, y: f32) -> Option<Spot> {
        if self.popup.open {
            if inside(self.popup.place, x, y) {
                return self.popup.at(x, y).map(Spot::Choice);
            }
            // The button that opened it closes it.
            return [(self.f.power(), Spot::Power), (self.f.user(), Spot::User)].into_iter().find(|b| self.of == Some(b.1) && inside(b.0, x, y)).map(|b| b.1);
        }
        if inside(self.f.user(), x, y) {
            return Some(Spot::User);
        }
        if inside(self.f.power(), x, y) {
            return Some(Spot::Power);
        }
        let view = self.view();
        if (view == View::Home && inside(self.f.all(), x, y)) || (view == View::All && inside(self.f.back(), x, y)) {
            return Some(Spot::All);
        }
        if (view == View::Home && clips::on() && inside(self.f.clips(), x, y)) || (view == View::Clips && !self.direct && inside(self.f.back(), x, y)) {
            return Some(Spot::Clips);
        }
        if (view == View::Home && !self.games.is_empty() && inside(self.f.games(), x, y)) || (view == View::Games && inside(self.f.back(), x, y)) {
            return Some(Spot::Games);
        }
        let top = self.lines().2;
        if !(top..self.f.end()).contains(&y) {
            return None;
        }
        if view == View::All && x >= self.f.letters() - 8.0 {
            let n = self.letters().len();
            let tall = self.letter_place(0, n).bottom - self.f.list;
            return Some(((y - top) / tall) as usize).filter(|i| *i < n).map(Spot::Letter);
        }
        (0..self.shown().len()).find(|i| inside(self.place(*i), x, y)).map(Spot::App)
    }

    fn roll(&mut self, to: f32) {
        let (columns, tall, top) = self.lines();
        let all = self.shown().len().div_ceil(columns) as f32 * tall;
        self.scroll.to = to.clamp(0.0, (all - (self.f.end() - top)).max(0.0));
    }

    /// Another view: from its top, and fading in.
    fn turn(&mut self) {
        (self.scroll, self.turn.at, self.turn.to, self.turn.speed) = (Spring::new(0.0), 0.0, 1.0, 0.0);
        self.pressed = None;
    }

    /// The small menu of the power button, the user or a program.
    fn open(&mut self, of: Spot, at: Option<(f32, f32)>) {
        let above = |r: D2D_RECT_F, rows: usize| r.top - 8.0 - popup::tall(rows);
        let mut head = None;
        let (rows, wide, corner) = match of {
            Spot::User => {
                let rows = vec![
                    row(Do::Open("ms-settings:yourinfo".into()), '\u{E77B}', "Account settings"),
                    row(Do::Open("ms-settings:".into()), '\u{E713}', "Windows settings"),
                    row(Do::Power(Power::Lock), '\u{E72E}', "Lock"),
                    row(Do::Power(Power::Switch), '\u{E748}', "Switch user"),
                    row(Do::Power(Power::SignOut), '\u{F3B1}', "Sign out"),
                ];
                (rows, 196.0, (self.f.user().left, above(self.f.user(), 5)))
            }
            Spot::App(i) => {
                let Some((name, id)) = self.shown().get(i).map(|a| (*a).clone()) else { return };
                head = Some((short(&name).to_string(), id.clone()));
                let pinned = self.chosen().contains(&id);
                let mut rows = vec![row(Do::Open(id.clone()), '\u{E8A7}', "Open")];
                match kind(&id) {
                    Kind::Sum | Kind::Web | Kind::Timer => return,
                    Kind::Game => {
                        rows = vec![row(Do::Open(id.clone()), '\u{E768}', "Play")];
                        if let Some(g) = games::find(&id).filter(|g| !g.folder.is_empty()) {
                            rows.push(row(Do::Open(g.folder), '\u{E838}', "Open its folder"));
                        }
                        rows.push(match pinned {
                            true => row(Do::Pin(id.clone()), '\u{E77A}', "Unpin from Start"),
                            false => row(Do::Pin(id.clone()), '\u{E718}', "Pin to Start"),
                        });
                        if dock::on() {
                            rows.push(match dock::has(&id) {
                                true => row(Do::Dock(id), '\u{E77A}', "Remove from dock"),
                                false => row(Do::Dock(id), '\u{E718}', "Keep in dock"),
                            });
                        }
                    }
                    Kind::Clip => {
                        head = None;
                        rows = vec![
                            row(Do::Paste(id.clone()), '\u{E77F}', "Paste"),
                            row(Do::Again(id.clone()), '\u{E8C8}', "Copy again"),
                            row(Do::Forget(id), '\u{E74D}', "Remove"),
                            row(Do::ForgetAll, '\u{E894}', "Remove all"),
                        ];
                    }
                    Kind::Tool => {
                        if !id.starts_with("ms-") {
                            rows.push(row(Do::Admin(id), '\u{E7EF}', "Run as administrator"));
                        }
                    }
                    Kind::File => {
                        rows.push(row(Do::Reveal(id.clone()), '\u{E838}', "Open file location"));
                        rows.push(row(Do::Copy(id), '\u{E8C8}', "Copy path"));
                    }
                    Kind::App => {
                        rows.push(row(Do::Admin(id.clone()), '\u{E7EF}', "Run as administrator"));
                        if let Some(file) = icons::target(&id) {
                            rows.push(row(Do::Reveal(file), '\u{E838}', "Open file location"));
                        }
                        rows.push(match pinned {
                            true => row(Do::Pin(id.clone()), '\u{E77A}', "Unpin"),
                            false => row(Do::Pin(id.clone()), '\u{E718}', "Pin"),
                        });
                        rows.push(row(Do::Uninstall(name, id), '\u{E74D}', "Uninstall"));
                    }
                }
                // Beside what it belongs to, never on top of it.
                let (r, wide) = (self.place(i), 216.0);
                let tall = popup::tall(rows.len()) + popup::HEAD;
                let corner = if self.lines().0 > 1 {
                    let right = r.right - 8.0;
                    (if right + wide > self.f.room().right { r.left + 8.0 - wide } else { right }, r.top + 4.0)
                } else {
                    let x = at.map_or(self.f.l + 44.0, |a| a.0 - 24.0);
                    (x, if r.bottom + 4.0 + tall > self.f.room().bottom && r.top - 4.0 - tall > self.f.room().top { r.top - 4.0 - tall } else { r.bottom + 4.0 })
                };
                (rows, wide, corner)
            }
            _ => {
                let rows = vec![
                    row(Do::Power(Power::Lock), '\u{E72E}', "Lock"),
                    row(Do::Power(Power::Sleep), '\u{E708}', "Sleep"),
                    row(Do::Power(Power::Restart), '\u{E777}', "Restart"),
                    row(Do::Power(Power::Off), '\u{E7E8}', "Shut down"),
                ];
                (rows, 192.0, (self.f.power().right - 192.0, above(self.f.power(), 4)))
            }
        };
        self.popup.show(head, rows, wide, corner, self.f.room());
        (self.of, self.sure) = (Some(of), false);
        self.shift(self.shift);
    }

    /// With Shift, Restart leads to the repair tools.
    fn shift(&mut self, on: bool) -> bool {
        self.shift = on;
        let (what, text) = if on { (Power::Recovery, "Restart to recovery") } else { (Power::Restart, "Restart") };
        let row = self.popup.rows.iter_mut().find(|r| matches!(r.what, Do::Power(Power::Restart | Power::Recovery)));
        row.map(|r| (r.what, r.text) = (Do::Power(what), text.into())).is_some()
    }

    fn act(&mut self, s: Spot) -> Act {
        match s {
            Spot::App(i) => {
                return self.shown().get(i).map_or(Act::Nothing, |a| match a.1.strip_prefix(find::SUM) {
                    Some(answer) => Act::Do(Do::Copy(answer.into())),
                    None if kind(&a.1) == Kind::Clip => Act::Do(Do::Paste(a.1.clone())),
                    None if kind(&a.1) == Kind::Timer => Act::Do(Do::Timer(a.1.clone())),
                    None => Act::Do(Do::Open(a.1.clone())),
                });
            }
            Spot::Choice(i) => {
                let Some(row) = self.popup.rows.get_mut(i) else { return Act::Nothing };
                if matches!(row.what, Do::Uninstall(..)) && !std::mem::replace(&mut self.sure, true) {
                    row.text = "Really uninstall it?".into();
                    return Act::Redraw;
                }
                let what = row.what.clone();
                self.popup.close();
                return Act::Do(what);
            }
            Spot::All => {
                self.all = !self.all;
                self.spot = None;
                self.turn();
            }
            Spot::Clips => self.copied(!self.clips),
            Spot::Games => return self.play(!self.play),
            Spot::Power | Spot::User if self.popup.open => self.popup.close(),
            Spot::Power | Spot::User => self.open(s, None),
            Spot::Letter(i) => {
                if let Some(l) = self.letters().get(i) {
                    self.roll(l.1 as f32 * ROW);
                }
            }
        }
        Act::Redraw
    }

    fn write(&mut self, c: char) -> Act {
        let before = self.view();
        match c {
            '\u{8}' => drop(self.typed.pop()),
            // Ctrl and Backspace.
            '\u{7f}' => self.typed.clear(),
            ' ' if self.typed.is_empty() => return Act::Nothing,
            c if !c.is_control() && self.typed.chars().count() < 60 => self.typed.push(c),
            _ => return Act::Nothing,
        }
        self.popup.close();
        self.scroll = Spring::new(0.0);
        self.spot = (!self.typed.is_empty()).then_some(Spot::App(0));
        self.search();
        if self.view() != before {
            // From all apps, clearing the search leads home.
            (self.all, self.play) = (false, false);
            self.turn();
        }
        Act::Redraw
    }

    fn key(&mut self, k: VIRTUAL_KEY) -> Act {
        if self.popup.open {
            let n = self.popup.rows.len();
            let now = match self.spot {
                Some(Spot::Choice(i)) => Some(i),
                _ => None,
            };
            match k {
                VK_ESCAPE | VK_LEFT => {
                    self.popup.close();
                    self.spot = self.of;
                }
                VK_DOWN | VK_TAB => self.spot = Some(Spot::Choice(now.map_or(0, |i| (i + 1) % n))),
                VK_UP => self.spot = Some(Spot::Choice(now.map_or(n - 1, |i| (i + n - 1) % n))),
                VK_RETURN => return self.spot.map_or(Act::Nothing, |s| self.act(s)),
                _ => return Act::Nothing,
            }
            return Act::Redraw;
        }
        let view = self.view();
        let count = self.shown().len();
        let columns = self.lines().0;
        let page = ((self.f.end() - self.f.list) / ROW) as usize;
        let play = view == View::Home && !self.games.is_empty();
        let above = if view == View::Games { Spot::Games } else { Spot::All };
        let app = |i: usize| if count == 0 { None } else { Some(Spot::App(i.min(count - 1))) };
        let on = match self.spot {
            Some(Spot::App(i)) => Some(i),
            _ => None,
        };
        self.spot = match (k, self.spot) {
            (VK_ESCAPE, _) => {
                match view {
                    View::Home => return Act::Close,
                    View::Clips => {
                        if !self.typed.is_empty() {
                            self.typed.clear();
                            self.search();
                            self.spot = app(0);
                        } else if self.direct {
                            return Act::Close;
                        } else {
                            self.copied(false);
                        }
                        return Act::Redraw;
                    }
                    View::Found => {
                        self.typed.clear();
                        self.search();
                    }
                    View::Web => return self.page(false),
                    View::All | View::Games => {}
                }
                (self.all, self.play) = (false, false);
                self.turn();
                None
            }
            (VK_RETURN, spot) => {
                if let Some(s) = spot.filter(|s| !matches!(s, Spot::App(i) if *i >= count)) {
                    return self.act(s);
                }
                if view == View::Clips {
                    return Act::Nothing;
                }
                // Like the Run window for what is no program here.
                let run = self.typed.trim();
                return if run.is_empty() { Act::Nothing } else { Act::Do(Do::Open(run.into())) };
            }
            (VK_DELETE, Some(Spot::App(i))) if view == View::Clips => {
                return self.found.get(i).map_or(Act::Nothing, |a| Act::Do(Do::Forget(a.1.clone())));
            }
            (VK_APPS, _) => {
                let Some(i) = on else { return Act::Nothing };
                self.open(Spot::App(i), None);
                Some(Spot::Choice(0))
            }
            (VK_TAB, spot) => match spot {
                None => app(0),
                Some(Spot::App(_)) if !self.typing() => Some(above),
                Some(Spot::All) if clips::on() && view == View::Home => Some(Spot::Clips),
                Some(Spot::All | Spot::Clips) if play => Some(Spot::Games),
                Some(Spot::App(_) | Spot::All | Spot::Clips | Spot::Games) => Some(Spot::User),
                Some(Spot::User) => Some(Spot::Power),
                _ => app(0),
            },
            (VK_HOME, _) => app(0),
            (VK_END, _) => app(count),
            (VK_NEXT, _) if columns == 1 => app(on.map_or(0, |i| i + page)),
            (VK_PRIOR, _) if columns == 1 => app(on.map_or(0, |i| i.saturating_sub(page))),
            (VK_NEXT, _) if view == View::Games => app(on.map_or(0, |i| i + columns)),
            (VK_PRIOR, _) if view == View::Games => app(on.map_or(0, |i| i.saturating_sub(columns))),
            (VK_DOWN | VK_RIGHT | VK_UP | VK_LEFT, None) => app(0),
            (VK_DOWN, Some(Spot::App(i))) => match i / columns < count.saturating_sub(1) / columns {
                true => app(i + columns),
                false if (i % columns) * 2 < columns => Some(Spot::User),
                false => Some(Spot::Power),
            },
            (VK_UP, Some(Spot::App(i))) => match i.checked_sub(columns) {
                None if !self.typing() => Some(above),
                up => app(up.unwrap_or(i)),
            },
            (VK_RIGHT, Some(Spot::App(i))) if columns > 1 => app(i + 1),
            (VK_LEFT, Some(Spot::App(i))) if columns > 1 => app(i.saturating_sub(1)),
            (VK_DOWN, Some(Spot::All | Spot::Clips | Spot::Games)) => app(0),
            (VK_LEFT, Some(Spot::Clips)) if play => Some(Spot::Games),
            (VK_LEFT, Some(Spot::All)) if play && !clips::on() => Some(Spot::Games),
            (VK_RIGHT, Some(Spot::Games)) if play => Some(if clips::on() { Spot::Clips } else { Spot::All }),
            (VK_LEFT, Some(Spot::All)) if clips::on() && view == View::Home => Some(Spot::Clips),
            (VK_RIGHT, Some(Spot::Clips)) => Some(Spot::All),
            (VK_UP, Some(Spot::User | Spot::Power)) => app(count),
            (VK_RIGHT, Some(Spot::User)) => Some(Spot::Power),
            (VK_LEFT, Some(Spot::Power)) => Some(Spot::User),
            _ => return Act::Nothing,
        };
        // Keep it in sight.
        if let Some(Spot::App(i)) = self.spot {
            let (columns, tall, top) = self.lines();
            let row = (i / columns) as f32 * tall;
            self.roll(self.scroll.to.clamp((row + tall - (self.f.end() - top)).max(0.0), row));
        }
        Act::Redraw
    }

    fn input(&mut self, i: Input) -> Act {
        match i {
            Input::Letter(c) => return self.write(c),
            Input::Key(k) => return self.key(VIRTUAL_KEY(k)),
            Input::Move(x, y, down) => {
                // Windows also reports the mouse when only the window moved.
                if self.mouse.replace((x, y)).is_none_or(|m| m == (x, y)) {
                    return Act::Nothing;
                }
                let at = self.at(x, y);
                // Sliding along the letters.
                if let (true, Some(Spot::Letter(_)), Some(s @ Spot::Letter(_))) = (down, self.pressed, at)
                    && self.spot != at
                {
                    self.spot = at;
                    return self.act(s);
                }
                // Enter still needs to know which one while typing.
                let next = if self.typing() && !self.popup.open { at.or(self.spot) } else { at };
                if next == self.spot {
                    return Act::Nothing;
                }
                self.spot = next;
            }
            Input::Out => {
                if self.typing() || self.spot.is_none() {
                    return Act::Nothing;
                }
                self.spot = None;
            }
            Input::Wheel(n) => {
                let far = match self.view() {
                    View::Home => self.f.cell.1,
                    View::Games => TILE.1,
                    _ => ROW * 3.0,
                };
                self.roll(self.scroll.to - n * far);
            }
            Input::Down(x, y) => {
                self.pressed = self.at(x, y);
                if self.popup.open && self.pressed.is_none() && !inside(self.popup.place, x, y) {
                    self.popup.close();
                    self.spot = None;
                }
                if let Some(s @ Spot::Letter(_)) = self.pressed {
                    return self.act(s);
                }
            }
            Input::Click(x, y) => {
                // Only where the button went down, as everywhere else.
                let at = self.at(x, y).filter(|s| self.pressed == Some(*s));
                self.pressed = None;
                return match at {
                    // Beside everything, as on a desktop.
                    None if self.f.style == Opens::Full && !self.popup.open && self.at(x, y).is_none() => Act::Close,
                    Some(Spot::Letter(_)) | None => Act::Redraw,
                    Some(s) => self.act(s),
                };
            }
            Input::Right(x, y) => {
                // Also straight from one program to the next.
                self.popup.open = false;
                match self.at(x, y) {
                    Some(s @ Spot::App(_)) => {
                        self.open(s, Some((x, y)));
                        self.spot = None;
                    }
                    _ => self.popup.close(),
                }
            }
            Input::Middle(x, y) => {
                return match self.at(x, y) {
                    Some(Spot::App(i)) => {
                        self.shown().get(i).filter(|a| matches!(kind(&a.1), Kind::App | Kind::Game)).map_or(Act::Nothing, |a| Act::Do(Do::Pin(a.1.clone())))
                    }
                    _ => Act::Nothing,
                };
            }
            // A launcher starts it, with the rights it has itself.
            Input::Admin if matches!(self.spot, Some(Spot::App(i)) if self.shown().get(i).is_some_and(|a| matches!(kind(&a.1), Kind::Game | Kind::Timer))) => {
                return Act::Nothing;
            }
            Input::Admin => {
                let app = match self.spot {
                    Some(Spot::App(i)) => self.shown().get(i).map(|a| a.1.clone()).filter(|a| matches!(kind(a), Kind::App | Kind::Tool)),
                    _ => None,
                };
                let typed = Some(self.typed.trim().to_string()).filter(|t| !t.is_empty());
                return app.or(typed).map_or(Act::Nothing, |a| Act::Do(Do::Admin(a)));
            }
            Input::Shift(on) => {
                if on == self.shift || !self.shift(on) {
                    return Act::Nothing;
                }
            }
            // Games are one step to the left, Google is one to the right.
            Input::Page(right) => return match (self.view(), right) {
                (View::Home | View::All, false) => self.play(true),
                (View::Games, _) => if right { self.play(false) } else { Act::Nothing },
                _ => self.page(right),
            },
            Input::Away => return Act::Close,
        }
        Act::Redraw
    }

    /// Programs in sight that have no icon yet.
    fn wanted(&self) -> Vec<String> {
        let near = self.scroll.at - self.scroll.to;
        let seen = |r: D2D_RECT_F| (r.bottom > 0.0 && r.top < self.f.h) || (r.bottom + near > 0.0 && r.top + near < self.f.h);
        let shown = self.shown().into_iter().enumerate();
        let drawn = |id: &str| !matches!(kind(id), Kind::Sum | Kind::Web | Kind::Clip | Kind::Timer);
        let what = |id: &String| if self.view() == View::Games { ART.to_string() + id } else { id.clone() };
        // A menu shows the icon of what it is about.
        let head = self.popup.head.iter().map(|h| h.1.clone());
        let ids = shown.filter(|(i, a)| seen(self.place(*i)) && drawn(&a.1)).map(|(_, a)| what(&a.1)).chain(head);
        ids.filter(|id| !self.icons.contains_key(id)).collect()
    }

    /// One quiet line of help at the bottom.
    fn hint(&self) -> String {
        match self.view() {
            View::Games if let Some(t) = self.hours() => t,
            _ => self.help().into(),
        }
    }

    /// How long the chosen game was played.
    fn hours(&self) -> Option<String> {
        let Some(Spot::App(i)) = self.spot else { return None };
        self.totals.get(&self.games.get(i)?.1).filter(|t| **t >= 60).map(|t| format!("{} played", hours::long(*t)))
    }

    fn help(&self) -> &'static str {
        match self.view() {
            View::Found => "Ctrl \u{2192} for Google",
            View::Web => "Ctrl \u{2190} for apps and files",
            View::Clips if self.found.is_empty() => "",
            View::Clips => "Enter pastes, Delete removes",
            View::Games if self.spot.is_none() => "Last played first",
            _ if matches!(self.spot, Some(Spot::App(_))) => "Right-click for more",
            _ => "Type to search",
        }
    }

    fn draw(&self, layer: &Layer, brushes: &mut HashMap<String, ID2D1BitmapBrush>) -> Result<()> {
        let c = &layer.canvas;
        c.frame(|| {
            if self.f.style == Opens::Full {
                c.pill(rect(0.0, 0.0, self.f.w, self.f.h), 0.0, faded(self.skin.base, 0.9))?;
            } else {
                c.pill(rect(0.0, 0.0, self.f.w, self.f.h), 20.0, self.skin.base)?;
                c.outline(rect(0.0, 0.0, self.f.w, self.f.h), 20.0, 1.0, self.skin.mark(0.09))?;
            }
            c.veil(self.turn.at, (1.0 - self.turn.at) * 8.0, || match self.view() {
                View::Home => self.draw_home(c, brushes),
                View::Games => self.draw_games(c, brushes),
                v => self.draw_list(c, v, brushes),
            })?;
            self.draw_foot(c)?;
            let chosen = match self.spot {
                Some(Spot::Choice(i)) => Some(i),
                _ => None,
            };
            self.popup.draw(c, &self.skin, chosen, self.pressed.is_some(), |id, r| self.draw_icon(c, brushes, id, (r.left, r.top), r.right - r.left))
        })
    }

    /// How clear one of the programs is: all but one step back while a menu is
    /// about that one.
    fn clear(&self, i: usize) -> f32 {
        match self.of {
            Some(Spot::App(j)) if j != i && self.popup.head.is_some() => 1.0 - 0.65 * self.popup.seen.at.clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    /// What is under something chosen.
    fn under(&self, c: &Canvas, s: Spot, r: D2D_RECT_F, radius: f32) -> Result<bool> {
        let about = matches!(self.of, Some(Spot::App(_))) && self.popup.open;
        let on = if about && matches!(s, Spot::App(_)) { self.of == Some(s) } else { self.spot == Some(s) };
        if on {
            c.pill(r, radius, self.skin.mark(if self.pressed == Some(s) { 0.12 } else { 0.07 }))?;
        }
        Ok(on)
    }

    fn draw_icon(&self, c: &Canvas, brushes: &mut HashMap<String, ID2D1BitmapBrush>, id: &str, (x, y): (f32, f32), size: f32) -> Result<()> {
        let sign = match kind(id) {
            Kind::Sum => Some('\u{E8EF}'),
            Kind::Web => Some('\u{E721}'),
            Kind::Timer if id.starts_with(todo::TODO) => Some('\u{E73E}'),
            Kind::Timer => Some('\u{E916}'),
            _ => None,
        };
        if let Some(g) = sign {
            return c.glyph(g, size * 0.6, rect(x, y, size, size), self.skin.ink(0.7));
        }
        let Some(p) = self.icons.get(id) else {
            return c.pill(rect(x, y, size, size), size * 0.24, self.skin.mark(0.06));
        };
        if !brushes.contains_key(id) {
            brushes.insert(id.into(), c.picture(&p.px, p.w, p.h)?);
        }
        unsafe {
            let b = &brushes[id];
            b.SetTransform(&Matrix3x2 { M11: size / p.w as f32, M12: 0.0, M21: 0.0, M22: size / p.h as f32, M31: x, M32: y });
            c.dc.FillRectangle(&rect(x, y, size, size), b);
        }
        Ok(())
    }

    fn draw_home(&self, c: &Canvas, brushes: &mut HashMap<String, ID2D1BitmapBrush>) -> Result<()> {
        // Large digits keep some room at their left.
        if self.f.tight() {
            c.line(&self.clock.0, 36.0, LIGHT, Align::Left, rect(self.f.l - 2.0, self.f.head, 200.0, 50.0), self.skin.text)?;
            c.line(&self.clock.1, 13.0, NORMAL, Align::Right, rect(self.f.r - 180.0, self.f.head + 8.0, 180.0, 40.0), self.skin.ink(0.6))?;
        } else {
            c.line(&self.clock.0, 76.0, LIGHT, Align::Left, rect(self.f.l - 5.0, self.f.head - 16.0, 420.0, 100.0), self.skin.text)?;
            c.line(&self.clock.1, 15.0, NORMAL, Align::Left, rect(self.f.l, self.f.links, 320.0, 32.0), self.skin.ink(0.6))?;
        }
        let over = self.under(c, Spot::All, self.f.all(), 8.0)?;
        let ink = self.skin.ink(if over { 0.95 } else { 0.6 });
        c.line("All apps", 13.0, NORMAL, Align::Right, rect(self.f.all().left, self.f.all().top, 66.0, 32.0), ink)?;
        c.glyph('\u{E76C}', 9.0, rect(self.f.all().right - 26.0, self.f.all().top + 1.0, 14.0, 32.0), ink)?;
        if clips::on() {
            let ink = self.skin.ink(if self.under(c, Spot::Clips, self.f.clips(), 8.0)? { 0.95 } else { 0.6 });
            c.line("Clipboard", 13.0, NORMAL, Align::Center, self.f.clips(), ink)?;
        }
        if !self.games.is_empty() {
            let r = self.f.games();
            let ink = self.skin.ink(if self.under(c, Spot::Games, r, 8.0)? { 0.95 } else { 0.6 });
            c.line("Games", 13.0, NORMAL, Align::Center, r, ink)?;
        }
        self.clipped(c, self.f.grid, || {
            for (i, (name, id)) in self.shown().into_iter().enumerate() {
                let r = self.place(i);
                if r.bottom < self.f.grid || r.top > self.f.end() {
                    continue;
                }
                if self.f.style == Opens::Tiles {
                    c.veil(self.clear(i), 0.0, || self.draw_tile(c, brushes, name, id, i, r))?;
                    continue;
                }
                if self.f.style == Opens::List {
                    let on = self.under(c, Spot::App(i), r, 10.0)?;
                    c.veil(self.clear(i), 0.0, || {
                        self.draw_icon(c, brushes, id, (self.f.l, r.top + (ROW - SMALL) / 2.0), SMALL)?;
                        c.line(name, 14.0, NORMAL, Align::Left, rect(self.f.l + 44.0, r.top, self.f.wide() - 44.0, ROW), self.skin.ink(if on { 1.0 } else { 0.82 }))
                    })?;
                    continue;
                }
                self.under(c, Spot::App(i), rect(r.left + 4.0, r.top, self.f.cell.0 - 8.0, self.f.cell.1 - 8.0), 14.0)?;
                c.veil(self.clear(i), 0.0, || {
                    self.draw_icon(c, brushes, id, (r.left + (self.f.cell.0 - self.f.icon) / 2.0, r.top + 12.0), self.f.icon)?;
                    c.line(short(name), 12.0, NORMAL, Align::Center, rect(r.left + 2.0, r.top + self.f.icon + 20.0, self.f.cell.0 - 4.0, 20.0), self.skin.ink(0.82))
                })?;
            }
            Ok(())
        })
    }

    /// A tile in the color of its icon.
    fn draw_tile(&self, c: &Canvas, brushes: &mut HashMap<String, ID2D1BitmapBrush>, name: &str, id: &str, i: usize, r: D2D_RECT_F) -> Result<()> {
        let known = self.hues.borrow().get(id).copied();
        let hue = known.or_else(|| {
            let h = hue(self.icons.get(id)?);
            self.hues.borrow_mut().insert(id.into(), h);
            Some(h)
        });
        let plain = self.skin.raised;
        let over = |k: f32| {
            let h = hue.unwrap_or(plain);
            D2D1_COLOR_F { r: plain.r + (h.r - plain.r) * k, g: plain.g + (h.g - plain.g) * k, b: plain.b + (h.b - plain.b) * k, a: 1.0 }
        };
        let on = self.spot == Some(Spot::App(i)) || self.of == Some(Spot::App(i)) && self.popup.open;
        c.pill(r, 10.0, over(if on { 0.55 } else { 0.38 }))?;
        if on {
            c.outline(r, 10.0, 1.5, self.skin.ink(0.5))?;
        }
        let size = self.f.icon;
        self.draw_icon(c, brushes, id, ((r.left + r.right - size) / 2.0, r.top + 26.0), size)?;
        c.line(short(name), 12.0, NORMAL, Align::Left, rect(r.left + 10.0, r.bottom - 27.0, r.right - r.left - 18.0, 20.0), self.skin.ink(0.95))
    }

    fn draw_games(&self, c: &Canvas, brushes: &mut HashMap<String, ID2D1BitmapBrush>) -> Result<()> {
        let over = self.under(c, Spot::Games, self.f.back(), 10.0)?;
        c.glyph('\u{E76B}', 15.0, self.f.back(), self.skin.ink(if over { 0.95 } else { 0.6 }))?;
        c.line("Games", 34.0, LIGHT, Align::Left, rect(self.f.l + 36.0, self.f.head, 400.0, 56.0), self.skin.text)?;
        self.clipped(c, self.f.list, || {
            for (i, (name, id)) in self.games.iter().enumerate() {
                let r = self.place(i);
                if r.bottom < self.f.list || r.top > self.f.end() {
                    continue;
                }
                let on = self.under(c, Spot::App(i), rect(r.left, r.top, TILE.0, TILE.1 - 4.0), 14.0)?;
                c.veil(self.clear(i), 0.0, || {
                    let at = rect(r.left + 8.0, r.top + 8.0, COVER.0, COVER.1);
                    c.pill(at, 8.0, self.skin.mark(0.06))?;
                    let key = ART.to_string() + id;
                    if let Some(p) = self.icons.get(&key) {
                        if !brushes.contains_key(&key) {
                            brushes.insert(key.clone(), c.picture(&p.px, p.w, p.h)?);
                        }
                        let b = &brushes[&key];
                        unsafe {
                            b.SetTransform(&Matrix3x2 { M11: COVER.0 / p.w as f32, M12: 0.0, M21: 0.0, M22: COVER.1 / p.h as f32, M31: at.left, M32: at.top });
                            c.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: at, radiusX: 8.0, radiusY: 8.0 }, b);
                        }
                    }
                    c.outline(at, 8.0, 1.0, self.skin.mark(0.08))?;
                    if !self.names.borrow().contains_key(name) {
                        let lines = broken(name, COVER.0 + 4.0, |t, size| c.line_width(t, size, NORMAL))?;
                        self.names.borrow_mut().insert(name.clone(), lines);
                    }
                    let names = self.names.borrow();
                    let (lines, size) = &names[name];
                    let tall = (size * 1.3).round();
                    for (n, text) in lines.iter().enumerate() {
                        let place = rect(at.left, at.bottom + 7.0 + (16.0 - tall) / 2.0 + n as f32 * tall, COVER.0 + 8.0, tall);
                        c.line(text, *size, NORMAL, Align::Left, place, self.skin.ink(if on { 1.0 } else { 0.82 }))?;
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })
    }

    /// Two sentences as lines that fit.
    fn told(&self, text: [&str; 2]) -> Vec<String> {
        let most = if self.f.wide() < 420.0 { 42 } else { 80 };
        let mut lines = vec![];
        for t in text {
            lines.push(String::new());
            for word in t.split(' ') {
                let last = lines.last_mut().unwrap();
                if !last.is_empty() && last.len() + word.len() >= most {
                    lines.push(word.into());
                } else {
                    *last = format!("{last} {word}").trim().into();
                }
            }
        }
        lines
    }

    fn clipped(&self, c: &Canvas, top: f32, draw: impl FnOnce() -> Result<()>) -> Result<()> {
        unsafe {
            c.dc.PushAxisAlignedClip(&rect(0.0, top, self.f.w, self.f.end() - top), D2D1_ANTIALIAS_MODE_ALIASED);
            let drawn = draw();
            c.dc.PopAxisAlignedClip();
            drawn
        }
    }

    fn draw_list(&self, c: &Canvas, view: View, brushes: &mut HashMap<String, ID2D1BitmapBrush>) -> Result<()> {
        let shown = self.shown();
        // What is typed takes the place of the clock.
        let head = rect(self.f.l - 2.0, self.f.head, self.f.wide(), 56.0);
        if view == View::Clips && self.typed.is_empty() {
            let left = if self.direct { self.f.l - 2.0 } else { self.f.l + 36.0 };
            if !self.direct {
                let over = self.under(c, Spot::Clips, self.f.back(), 10.0)?;
                c.glyph('\u{E76B}', 15.0, self.f.back(), self.skin.ink(if over { 0.95 } else { 0.6 }))?;
            }
            c.line("Clipboard", 34.0, LIGHT, Align::Left, rect(left, head.top, 400.0, 56.0), self.skin.text)?;
            if shown.is_empty() {
                for (i, text) in self.told(["What you copy shows up here.", "It stays on this PC, and is forgotten when RustPaper closes."]).iter().enumerate() {
                    c.line(text, 13.0, NORMAL, Align::Left, rect(self.f.l, self.f.list + 4.0 + i as f32 * 22.0, self.f.wide(), 22.0), self.skin.ink(0.5))?;
                }
            }
        } else if view != View::All {
            if view == View::Web {
                c.line("Google", 13.0, NORMAL, Align::Left, rect(self.f.l, self.f.head - 18.0, 200.0, 20.0), self.skin.ink(0.6))?;
                if self.typed.is_empty() {
                    c.line("Ask anything", 34.0, LIGHT, Align::Left, rect(head.left + 8.0, head.top, 400.0, 56.0), self.skin.hint(0.3))?;
                    for (i, text) in self.told(["Enter opens the results in your browser.", "What you type on this page goes to Google for suggestions."]).iter().enumerate() {
                        c.line(text, 13.0, NORMAL, Align::Left, rect(self.f.l, self.f.list + 4.0 + i as f32 * 22.0, self.f.wide(), 22.0), self.skin.ink(0.5))?;
                    }
                }
            }
            let room = head.right - head.left - 4.0;
            let wide = c.line_width(&self.typed, 34.0, LIGHT)?;
            // The end of a long text matters most.
            let from = head.left - (wide - room).max(0.0);
            unsafe { c.dc.PushAxisAlignedClip(&head, D2D1_ANTIALIAS_MODE_ALIASED) };
            let drawn = c.line(&self.typed, 34.0, LIGHT, Align::Left, rect(from, head.top, wide + 40.0, 56.0), self.skin.text);
            unsafe { c.dc.PopAxisAlignedClip() };
            drawn?;
            // On whole pixels, or it looks smeared.
            let x = ((from + wide + 3.0) * c.scale).round() / c.scale;
            c.pill(rect(x, head.top + 11.0, 2.0, 36.0), 0.0, self.skin.accent)?;
        } else {
            let over = self.under(c, Spot::All, self.f.back(), 10.0)?;
            c.glyph('\u{E76B}', 15.0, self.f.back(), self.skin.ink(if over { 0.95 } else { 0.6 }))?;
            c.line("All apps", 34.0, LIGHT, Align::Left, rect(self.f.l + 36.0, head.top, 400.0, 56.0), self.skin.text)?;
        }

        self.clipped(c, self.f.list, || {
            for (i, (name, id)) in shown.iter().enumerate() {
                let r = self.place(i);
                if r.bottom < self.f.list || r.top > self.f.end() {
                    continue;
                }
                let on = self.under(c, Spot::App(i), r, 10.0)?;
                let ink = self.skin.ink(if on { 1.0 } else { 0.82 });
                if view == View::Clips {
                    c.veil(self.clear(i), 0.0, || self.draw_clip(c, brushes, name, id, r, ink))?;
                    continue;
                }
                c.veil(self.clear(i), 0.0, || {
                    self.draw_icon(c, brushes, id, (self.f.l, r.top + (ROW - SMALL) / 2.0), SMALL)?;
                    let room = self.f.wide() - 84.0;
                    let folder;
                    // What the name alone does not tell.
                    let note = match kind(id) {
                        Kind::Sum => "Enter copies it",
                        Kind::File => {
                            folder = id.rsplit('\\').nth(1).unwrap_or("").to_string();
                            &folder
                        }
                        Kind::Tool => "Windows",
                        Kind::Game => games::store(id).unwrap_or(""),
                        _ => "",
                    };
                    let mut wide = room;
                    if !note.is_empty() {
                        let far = c.line_width(note, 12.0, NORMAL)?.min(room * 0.35) + 2.0;
                        c.line(note, 12.0, NORMAL, Align::Right, rect(self.f.l + 44.0 + room - far, r.top, far, ROW), self.skin.ink(0.45))?;
                        wide -= far + 14.0;
                    }
                    c.line(name, 14.0, NORMAL, Align::Left, rect(self.f.l + 44.0, r.top, wide, ROW), ink)
                })?;
                if on && self.typing() && !self.popup.open {
                    c.glyph('\u{E751}', 12.0, rect(r.right - 36.0, r.top, 24.0, ROW), self.skin.ink(0.5))?;
                }
                let l = letter(name);
                if view == View::All && (i == 0 || letter(&shown[i - 1].0) != l) {
                    c.line(&l.to_string(), 12.0, NORMAL, Align::Center, rect(self.f.l - 36.0, r.top, 20.0, ROW), self.skin.ink(0.45))?;
                }
            }
            Ok(())
        })?;
        if view == View::All {
            let all = self.letters();
            for (i, (l, _)) in all.iter().enumerate() {
                let r = self.letter_place(i, all.len());
                let ink = self.skin.ink(if self.spot == Some(Spot::Letter(i)) { 1.0 } else { 0.45 });
                // Taller than its place, which is less than a line of text.
                let r = rect(r.left, r.top - 6.0, 20.0, r.bottom - r.top + 12.0);
                c.line(&l.to_string(), 10.5, NORMAL, Align::Center, r, ink)?;
            }
        }
        Ok(())
    }

    /// Something that was copied: a picture as such, all else as text.
    fn draw_clip(&self, c: &Canvas, brushes: &mut HashMap<String, ID2D1BitmapBrush>, name: &str, id: &str, r: D2D_RECT_F, ink: D2D1_COLOR_F) -> Result<()> {
        let Some((sign, ago, small)) = clips::about(id) else { return Ok(()) };
        let room = rect(self.f.l, r.top + 7.0, 78.0, CLIP - 14.0);
        if small && !brushes.contains_key(id)
            && let Some(p) = clips::small(id)
        {
            brushes.insert(id.into(), c.picture(&p.px, p.w, p.h)?);
        }
        let mut left = self.f.l + 44.0;
        match brushes.get(id).filter(|_| small) {
            Some(b) => unsafe {
                let size = b.GetBitmap()?.GetPixelSize();
                let (w, h) = (size.width.max(1) as f32, size.height.max(1) as f32);
                let k = ((room.right - room.left) / w).min((room.bottom - room.top) / h);
                let at = rect(room.left, (room.top + room.bottom - h * k) / 2.0, w * k, h * k);
                b.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: at.left, M32: at.top });
                c.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: at, radiusX: 5.0, radiusY: 5.0 }, b);
                left = self.f.l + 94.0;
            },
            None => c.glyph(sign, 16.0, rect(self.f.l, r.top, 28.0, CLIP), self.skin.ink(0.7))?,
        }
        let end = self.f.r;
        c.line(&ago, 12.0, NORMAL, Align::Right, rect(end - 60.0, r.top, 60.0, CLIP), self.skin.ink(0.45))?;
        c.line(name, 14.0, NORMAL, Align::Left, rect(left, r.top, end - 72.0 - left, CLIP), ink)
    }

    fn draw_foot(&self, c: &Canvas) -> Result<()> {
        let mid = (self.f.user().top + self.f.user().bottom) / 2.0;
        let name = c.line_width(&self.user, 13.0, NORMAL)?.min(110.0);
        self.under(c, Spot::User, D2D_RECT_F { right: self.f.l + 40.0 + name + 10.0, ..self.f.user() }, 12.0)?;
        c.pill(rect(self.f.l, mid - 14.0, 28.0, 28.0), 14.0, self.skin.mark(0.12))?;
        let initial: String = self.user.chars().take(1).flat_map(char::to_uppercase).collect();
        c.line(&initial, 13.0, 500, Align::Center, rect(self.f.l, mid - 14.0, 28.0, 27.0), self.skin.ink(0.9))?;
        c.line(&self.user, 13.0, NORMAL, Align::Left, rect(self.f.l + 40.0, mid - 16.0, 112.0, 32.0), self.skin.ink(0.82))?;
        // Beside the name of the user there is no room for more.
        if self.f.w > 500.0 {
            c.line(&self.hint(), 12.0, NORMAL, Align::Center, rect(self.f.w / 2.0 - 100.0, mid - 16.0, 200.0, 32.0), self.skin.ink(0.45))?;
        }
        let on = self.under(c, Spot::Power, self.f.power(), 10.0)? || self.popup.open && self.of == Some(Spot::Power);
        c.glyph('\u{E7E8}', 16.0, self.f.power(), self.skin.ink(if on { 1.0 } else { 0.7 }))
    }
}

/// The color an icon has most of, as people see it.
fn hue(icon: &Icon) -> D2D1_COLOR_F {
    let (mut sum, mut all) = ([0f32; 3], 0f32);
    for p in icon.px.chunks_exact(4).step_by(7) {
        let [b, g, r, a] = [p[0], p[1], p[2], p[3]].map(f32::from);
        let (low, high) = (b.min(g).min(r), b.max(g).max(r));
        // Gray counts little beside a color.
        let much = a / 255.0 * (0.05 + (high - low) / 255.0);
        for (s, v) in sum.iter_mut().zip([r, g, b]) {
            *s += v / 255.0 * much;
        }
        all += much;
    }
    let [r, g, b] = sum.map(|s| s / all.max(0.001));
    D2D1_COLOR_F { r, g, b, a: 1.0 }
}

/// A name in up to three lines, with smaller letters if it needs them. Only
/// the last line may still be too long.
fn broken(name: &str, room: f32, wide: impl Fn(&str, f32) -> Result<f32>) -> Result<(Vec<String>, f32)> {
    let mut last = (Vec::new(), 12.0);
    for (size, most) in [(12.0, 2), (12.0, 3), (11.0, 3), (10.0, 3)] {
        let (mut lines, mut fits) = (vec![String::new()], true);
        for word in name.split_whitespace() {
            let line = lines.last().unwrap();
            let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            let inside = wide(&longer, size)? <= room;
            fits &= inside || !line.is_empty() && wide(word, size)? <= room;
            if inside || line.is_empty() || lines.len() == most {
                fits &= inside;
                *lines.last_mut().unwrap() = longer;
            } else {
                lines.push(word.into());
            }
        }
        last = (lines, size);
        if fits {
            break;
        }
    }
    Ok(last)
}

pub const SHEET: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.082, g: 0.082, b: 0.09, a: 1.0 };

/// The taskbar that is told to stay in sight, or 0.
static HELD: AtomicIsize = AtomicIsize::new(0);
/// Marks it, for the next RustPaper should this one crash.
const MARK: windows_core::PCWSTR = w!("RustPaperStart");
/// Tells a taskbar that hides itself that something of its own opened (1) or
/// closed (0), like the calendar. Not documented. It slides in and stays
/// without taking the keyboard, and hides again by its own rules.
const FLYOUT: u32 = WM_USER + 0xF6;

/// Have the taskbar stay in sight.
fn hold(bar: HWND, menu: HWND) {
    unsafe {
        if HELD.swap(bar.0 as isize, SeqCst) == 0 {
            let _ = SetPropW(bar, MARK, Some(HANDLE(menu.0)));
            let _ = PostMessageW(Some(bar), FLYOUT, WPARAM(1), LPARAM(0));
        }
        // Under a game that fills the screen it would slide in unseen.
        if GetWindowLongPtrW(bar, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
            let _ = SetWindowPos(bar, Some(menu), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

fn release() {
    dock::hold(false);
    let bar = HWND(HELD.swap(0, SeqCst) as _);
    if !bar.is_invalid() {
        unmark(bar);
    }
}

fn unmark(bar: HWND) {
    unsafe {
        let _ = RemovePropW(bar, MARK);
        let _ = PostMessageW(Some(bar), FLYOUT, WPARAM(0), LPARAM(0));
        // It would look after half a second whether to hide. This is the timer
        // it waits for.
        let _ = PostMessageW(Some(bar), WM_TIMER, WPARAM(2), LPARAM(0));
    }
}

fn bars() -> Vec<HWND> {
    let mut all = Vec::new();
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut last = None;
        while let Ok(h) = unsafe { FindWindowExW(None, last, class, None) } {
            all.push(h);
            last = Some(h);
        }
    }
    all
}

/// The taskbar at the bottom of a monitor, and how tall it is.
fn bar_on(monitor: HMONITOR, m: RECT) -> Option<(HWND, i32)> {
    bars().into_iter().find_map(|h| unsafe {
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        // Hidden, only its top edge is still on its own monitor.
        let top = POINT { x: (r.left + r.right) / 2, y: r.top };
        let here = MonitorFromPoint(top, MONITOR_DEFAULTTONEAREST) == monitor && r.top > (m.top + m.bottom) / 2;
        here.then_some((h, r.bottom - r.top))
    })
}

struct Place {
    form: Form,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    k: f32,
    bar: Option<HWND>,
}

/// Above the taskbar, always on the main monitor. Only tests show it beside
/// the window they brought.
fn place() -> Place {
    unsafe {
        let monitor = match platform::tested() {
            false => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
            true => MonitorFromWindow(platform::front(), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        let m = info.rcMonitor;
        let dock = dock::height();
        let bar = bar_on(monitor, m).filter(|_| dock.is_none());
        let dpi = dpi as f32 / 96.0;
        let style = CONFIG.lock().unwrap().as_ref().map_or(Opens::Card, |c| c.style);
        let size = ((m.right - m.left) as f32 / dpi, (m.bottom - m.top) as f32 / dpi);
        let below = dock.unwrap_or(bar.map_or(0, |b| b.1));
        let form = Form::of(style, size, below as f32 / dpi);
        let k = if style == Opens::Full { dpi } else { dpi.min((m.bottom - m.top) as f32 * 0.86 / form.h) };
        let (mut x, mut y, w, h) = spot(&form, m, below, k, if dock.is_none() { platform::icons_left() } else { dock::left() });
        if !matches!(style, Opens::Full | Opens::Small)
            && let Some((edge, high)) = dock::side()
        {
            // Beside a bar at another edge.
            let gap = (12.0 * k) as i32;
            match edge {
                Edge::Top => y = m.top + high + gap,
                Edge::Left => (x, y) = (m.left + high + gap, (m.top + m.bottom - h) / 2),
                Edge::Right => (x, y) = (m.right - high - gap - w, (m.top + m.bottom - h) / 2),
                _ => {}
            }
        }
        WIDTH.set(form.w);
        Place { form, x, y, w, h, k, bar: bar.map(|b| b.0) }
    }
}

thread_local! {
    /// How wide it is in the numbers it is drawn with.
    static WIDTH: Cell<f32> = const { Cell::new(W) };
}

fn spot(f: &Form, m: RECT, bar: i32, k: f32, left: bool) -> (i32, i32, i32, i32) {
    let (w, h, gap) = ((f.w * k) as i32, (f.h * k) as i32, (12.0 * k) as i32);
    let middle = (m.left + m.right - w) / 2;
    match f.style {
        Opens::Full => (m.left, m.top, m.right - m.left, m.bottom - m.top),
        Opens::Small => (middle, m.top + (m.bottom - m.top - h) * 2 / 5, w, h),
        _ => (if left { m.left + gap } else { middle }, m.bottom - bar - gap - h, w, h),
    }
}

/// Start something as typed, which may be a program and what to tell it.
fn start_line(what: &str) {
    match what.split_once(' ') {
        Some((program, rest)) if kind(what) == Kind::App && !what.contains(r"shell:") && !std::path::Path::new(what).exists() => {
            icons::start(program, rest, w!("open"));
        }
        _ => icons::launch(what),
    }
}

/// Milliseconds until the clock changes.
fn minute() -> u32 {
    let t = unsafe { GetLocalTime() };
    60_050u32.saturating_sub(t.wSecond as u32 * 1000 + t.wMilliseconds as u32).max(50)
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Seldom at work, and then before a game that takes all of the CPU.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperStart");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(ex, class, w!("RustPaper start"), WS_POPUP, 0, 0, 1, 1, None, None, Some(me), None)?;
        for b in bars() {
            if !GetPropW(b, MARK).is_invalid() {
                unmark(b);
            }
        }
        let (ask, asked) = channel();
        let (send, news) = channel();
        let (seek, sought) = channel();
        let mut looked = (String::new(), false);
        let more = send.clone();
        crate::load::spawn(move || seeker(sought, more));
        crate::load::spawn(move || reader(asked, send));
        // As big as they are drawn, so they stay sharp.
        let pixels = |p: &Place| (p.form.icon.max(ICON) * p.k).round() as i32;
        let mut size = pixels(&place());
        let mut dressed = pack::turn();
        let mut known: HashSet<String> = HashSet::new();
        let _ = ask.send(None);
        games::look();
        let mut played = 0;
        let mut read = Instant::now();

        let mut menu = Menu::new();
        menu.reset();
        // Opening should not wait for the graphics driver and the fonts.
        let mut device = None;
        let first = Layer::new(paint::warm(&mut device)?, hwnd, (64, 64), 1.0)?;
        menu.draw(&first, &mut HashMap::new())?;
        drop(first);
        // Stays when it closes, so the next time only takes a drawing.
        let mut made: Option<(Layer, HashMap<String, ID2D1BitmapBrush>, (i32, i32, i32, i32))> = None;
        let mut open = false;
        tap::alive(tap::Part::Start, true);
        // Drawn already, as the key is down.
        let mut fresh = None::<Instant>;
        // 0 is gone, 1 is there. The compositor moves it, this only knows how far.
        let mut seen = Spring::new(0.0);
        let (mut since, mut gone) = (Instant::now(), None::<Instant>);
        let (mut before, mut bar) = (HWND::default(), None);
        // It has not had the keyboard yet since then.
        let mut firm = None::<Instant>;
        let mut last = Instant::now();
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut redraw = false;
            for n in news.try_iter() {
                fresh = None;
                match n {
                    News::Apps(a, few) => {
                        (menu.apps, menu.few) = (a, few);
                        menu.mix();
                    }
                    News::Files(typed, f) if !menu.web && typed == menu.typed.trim() => {
                        menu.files = (typed, f);
                        menu.search();
                    }
                    News::Asks(typed, a) if menu.web && typed == menu.typed.trim() => {
                        menu.asks = (typed, a);
                        menu.search();
                    }
                    News::Files(..) | News::Asks(..) => continue,
                    // For another monitor.
                    News::Icon(_, s, _) if s != size => continue,
                    News::Icon(id, _, i) => {
                        if let Some((_, brushes, _)) = &mut made {
                            brushes.remove(&id);
                        }
                        menu.hues.borrow_mut().remove(&id);
                        menu.icons.insert(id, i);
                    }
                }
                redraw = true;
            }
            if let Some(all) = games::news(&mut played) {
                menu.take(&all);
                (fresh, redraw) = (None, true);
            }
            let mut close = false;
            let mut after = None;
            let soon = SOON.swap(false, SeqCst);
            let toggle = TOGGLE.load(SeqCst) > 0;
            if toggle {
                TOGGLE.fetch_sub(1, SeqCst);
            }
            let copied = toggle && COPIED.swap(false, SeqCst);
            if copied && open && seen.to > 0.0 && !menu.clips {
                // From the first page over to there.
                menu.copied(true);
                redraw = true;
            } else if toggle && open && seen.to > 0.0 {
                close = true;
                if !before.is_invalid() && !platform::tested() {
                    let _ = SetForegroundWindow(before);
                }
            } else if toggle || soon && !open {
                let began = Instant::now();
                let ready = (|| {
                    if fresh.take().is_some_and(|f| f.elapsed() < Duration::from_secs(1)) && !copied {
                        return Ok(());
                    }
                    let p = place();
                    let turned = std::mem::replace(&mut dressed, pack::turn()) != pack::turn();
                    if pixels(&p) != size || turned {
                        size = pixels(&p);
                        menu.icons.clear();
                        menu.hues.borrow_mut().clear();
                        known.clear();
                        made = None;
                    }
                    bar = p.bar;
                    menu.f = p.form;
                    menu.reset();
                    if copied {
                        menu.copied(true);
                        (menu.direct, menu.turn) = (true, Spring::new(1.0));
                    }
                    if made.as_ref().is_none_or(|m| m.0.canvas.lost() || m.2 != (p.x, p.y, p.w, p.h)) {
                        made = None;
                        let layer = Layer::new(paint::warm(&mut device)?, hwnd, (p.w as u32, p.h as u32), p.k)?;
                        layer.pose(1.0, 0.0, 0.0)?;
                        made = Some((layer, HashMap::new(), (p.x, p.y, p.w, p.h)));
                    }
                    let (layer, brushes, _) = made.as_mut().unwrap();
                    menu.draw(layer, brushes)
                })();
                if toggle {
                    let shown = ready.and_then(|()| {
                        let (layer, _, (x, y, w, h)) = made.as_ref().unwrap();
                        INPUT.take();
                        // One that is still closing turns around where it is.
                        if open {
                            let haste = if gone.is_some() { dock::HASTE } else { 1.0 };
                            seen.step((since.elapsed().as_secs_f32() * haste).min(2.0));
                        } else {
                            seen = Spring::new(0.0);
                        }
                        seen.to = 1.0;
                        // Moving before it is shown, or it would be there and jump.
                        layer.rise(seen, 24.0 * layer.canvas.scale)?;
                        // On top again each time: a game may have come above it.
                        SetWindowPos(hwnd, Some(HWND_TOPMOST), *x, *y, *w, *h, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
                        anyhow::Ok(())
                    });
                    (last, since, gone) = (Instant::now(), Instant::now(), None);
                    let front = GetForegroundWindow();
                    if front != hwnd {
                        before = front;
                    }
                    let drawn = began.elapsed();
                    firm = Some(last);
                    match shown {
                        Ok(()) => {
                            open = true;
                            dock::hold(true);
                            // Behind the dock it is hidden, and stays so.
                            if let Some(bar) = bar.filter(|_| dock::height().is_none()) {
                                hold(bar, hwnd);
                            }
                            if !platform::tested() && !SetForegroundWindow(hwnd).as_bool() {
                                tap::activate(hwnd);
                            }
                            if crate::switcher::mouse_is_held() {
                                // A game may keep it in one place.
                                let _ = ClipCursor(None);
                            }
                        }
                        Err(e) => {
                            log::warn!("start menu: {e:#}");
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            (open, made, seen) = (false, None, Spring::new(0.0));
                            release();
                        }
                    }
                    log::debug!("start menu: there after {:?}, drawn after {drawn:?}", began.elapsed());
                    games::look();
                    if read.elapsed() > FRESH {
                        read = Instant::now();
                        let _ = ask.send(None);
                    }
                } else if ready.is_ok() {
                    fresh = Some(Instant::now());
                } else {
                    made = None;
                }
            }
            for i in INPUT.take() {
                if !open || seen.to == 0.0 || close {
                    break;
                }
                // Not the user: a game takes the keyboard back at once.
                if i == Input::Away && since.elapsed() < Duration::from_millis(300) && GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 {
                    firm = Some(since);
                    continue;
                }
                match menu.input(i) {
                    Act::Nothing => {}
                    Act::Redraw => redraw = true,
                    Act::Close => {
                        close = true;
                        // Back to where one was, unless another window was chosen.
                        if i != Input::Away && !before.is_invalid() && !platform::tested() {
                            let _ = SetForegroundWindow(before);
                        }
                    }
                    Act::Do(Do::Pin(id)) => {
                        // From what is there now, also when that was our choice.
                        let mut all = menu.chosen();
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
                    Act::Do(Do::Dock(id)) => {
                        dock::toggle(&id);
                        redraw = true;
                    }
                    Act::Do(what @ (Do::Forget(_) | Do::ForgetAll)) => {
                        match what {
                            Do::Forget(id) => clips::forget(&id),
                            _ => clips::clear(),
                        }
                        let at = menu.spot;
                        menu.search();
                        let left = menu.found.len();
                        menu.spot = match at {
                            Some(Spot::App(i)) if left > 0 => Some(Spot::App(i.min(left - 1))),
                            _ => None,
                        };
                        menu.roll(menu.scroll.to);
                        redraw = true;
                    }
                    Act::Do(Do::Paste(id)) => {
                        close = true;
                        if !before.is_invalid() && !platform::tested() {
                            let _ = SetForegroundWindow(before);
                        }
                        clips::take(&id, Some(before).filter(|b| !b.is_invalid() && !platform::tested()));
                    }
                    // Once it is on its way out: Windows may take its time.
                    Act::Do(what) => (close, after) = (true, Some(what)),
                }
            }
            let now = (menu.typed.trim().to_string(), menu.web);
            if now != looked {
                // One letter is in the name of nearly everything.
                if now.0.chars().count() > if now.1 { 0 } else { 1 } {
                    let _ = seek.send(now.clone());
                }
                looked = now;
            }
            redraw |= open && menu.tick();
            for id in menu.far() {
                menu.icons.remove(&id);
                known.remove(&id);
                if let Some((_, brushes, _)) = &mut made {
                    brushes.remove(&id);
                }
            }
            // Also while closed: the first page should be ready.
            for id in menu.wanted().into_iter().rev() {
                if known.insert(id.clone()) {
                    let _ = ask.send(Some((id, size)));
                }
            }
            let mut moving = false;
            let mut failed = false;
            if let Some((layer, brushes, _)) = made.as_mut().filter(|_| open) {
                let now = Instant::now();
                let step = now.duration_since(last).as_secs_f32().min(0.05);
                last = now;
                for s in [&mut menu.scroll, &mut menu.turn, &mut menu.popup.seen] {
                    if !s.still() {
                        s.step(step);
                        (redraw, moving) = (true, true);
                    }
                }
                let mut done = if redraw { menu.draw(layer, brushes) } else { Ok(()) };
                if close && seen.to > 0.0 && done.is_ok() {
                    *CLOSED.lock().unwrap() = Some(now);
                    release();
                    seen.step(since.elapsed().as_secs_f32().min(2.0));
                    (seen.to, since) = (0.0, now);
                    // The end of the curve is too faint to wait for.
                    done = layer.rise_at(seen, 24.0 * layer.canvas.scale, dock::HASTE).map(|long| gone = Some(now + Duration::from_secs_f32(long * 0.8)));
                }
                if let Err(e) = done {
                    // The graphics driver may be restarting.
                    log::warn!("start menu: {e:#}");
                    failed = true;
                }
            }
            match after {
                Some(Do::Open(what)) => start_line(&what),
                Some(Do::Copy(text)) => find::copy(&text),
                Some(Do::Admin(what)) => icons::launch_as_admin(&what),
                Some(Do::Reveal(file)) => icons::reveal(&file),
                Some(Do::Uninstall(name, id)) => apps::remove(&name, &id),
                Some(Do::Power(p)) => power(p),
                Some(Do::Again(id)) => clips::take(&id, None),
                Some(Do::Timer(id)) => if !todo::choose(&id) { timer::choose(&id) },
                Some(Do::Pin(_) | Do::Dock(_) | Do::Paste(_) | Do::Forget(_) | Do::ForgetAll) | None => {}
            }
            if failed || gone.is_some_and(|g| Instant::now() >= g) {
                let _ = ShowWindow(hwnd, SW_HIDE);
                (open, seen, gone, moving) = (false, Spring::new(0.0), None, false);
                // Covers are large, and their page is seldom the next one.
                menu.play = false;
                menu.icons.retain(|id, _| !id.starts_with(ART));
                known.retain(|id| !id.starts_with(ART));
                if let Some((_, brushes, _)) = &mut made {
                    brushes.retain(|id, _| !id.starts_with(ART));
                }
                if failed {
                    made = None;
                }
                release();
            }
            if TOGGLE.load(SeqCst) > 0 {
                continue;
            }
            if open && gone.is_none() && !platform::tested() {
                // Whoever was in front may take it back, or come above it.
                if GetForegroundWindow() == hwnd {
                    firm = None;
                } else if let Some(f) = firm {
                    if f.elapsed() < Duration::from_secs(2) {
                        tap::activate(hwnd);
                    } else {
                        log::debug!("start menu: {} keeps the keyboard", platform::class_name(GetForegroundWindow()));
                        firm = None;
                    }
                }
                if let Some((_, _, (x, y, w, h))) = &made {
                    let there = WindowFromPoint(POINT { x: x + w / 2, y: y + h / 2 });
                    if there != hwnd && GetWindowLongPtrW(there, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 {
                        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                        let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, flags);
                    }
                }
            }
            if moving {
                let _ = DwmFlush();
            } else {
                let wait = match (gone, open) {
                    (Some(g), _) => g.saturating_duration_since(Instant::now()).as_millis() as u32 + 1,
                    (_, true) => minute().min(if firm.is_some() { 30 } else { 250 }),
                    _ => INFINITE,
                };
                MsgWaitForMultipleObjectsEx(Some(&[HANDLE(*WAKE as _)]), wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                last = Instant::now();
            }
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || unsafe {
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let k = WIDTH.get() / r.right.max(1) as f32;
        ((lp.0 & 0xffff) as i16 as f32 * k, (lp.0 >> 16 & 0xffff) as i16 as f32 * k)
    };
    let (x, y) = point();
    let i = match msg {
        WM_CHAR => char::from_u32(wp.0 as u32).map(Input::Letter),
        WM_KEYDOWN if wp.0 as u16 == VK_SHIFT.0 => Some(Input::Shift(true)),
        WM_KEYUP if wp.0 as u16 == VK_SHIFT.0 => Some(Input::Shift(false)),
        WM_KEYDOWN if wp.0 as u16 == VK_RETURN.0 && unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_SHIFT.0 as i32) < 0 } => {
            Some(Input::Admin)
        }
        WM_KEYDOWN if matches!(VIRTUAL_KEY(wp.0 as u16), VK_LEFT | VK_RIGHT) && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 => {
            Some(Input::Page(wp.0 as u16 == VK_RIGHT.0))
        }
        WM_KEYDOWN => Some(Input::Key(wp.0 as u16)),
        WM_MOUSEMOVE => {
            if !INSIDE.replace(true) {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = unsafe { TrackMouseEvent(&mut t) };
            }
            Some(Input::Move(x, y, wp.0 & 1 != 0))
        }
        WM_MOUSELEAVE => {
            INSIDE.set(false);
            Some(Input::Out)
        }
        WM_LBUTTONDOWN => {
            unsafe { SetCapture(hwnd) };
            Some(Input::Down(x, y))
        }
        WM_LBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
            Some(Input::Click(x, y))
        }
        WM_RBUTTONUP => Some(Input::Right(x, y)),
        WM_MBUTTONUP => Some(Input::Middle(x, y)),
        WM_MOUSEWHEEL => Some(Input::Wheel((wp.0 >> 16) as i16 as f32 / 120.0)),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => Some(Input::Away),
        // Alt and F4: the window itself stays for next time.
        WM_CLOSE => Some(Input::Away),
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

    fn card() -> Form {
        Form::of(Opens::Card, (1920.0, 1080.0), 0.0)
    }

    const STYLES: [(Opens, &str); 5] = [(Opens::Card, "card"), (Opens::Full, "full"), (Opens::List, "list"), (Opens::Tiles, "tiles"), (Opens::Small, "small")];

    #[test]
    fn every_style_works() {
        for (style, _) in STYLES {
            for size in [(1920.0, 1080.0), (2560.0, 1440.0), (1280.0, 720.0)] {
                let f = Form::of(style, size, 48.0);
                let mut m = Menu { f, ..menu() };
                m.reset();
                m.take(&games::examples());
                let all = [f.all(), f.games(), f.user(), f.power(), m.place(0)];
                assert!(all.iter().all(|r| r.left >= 0.0 && r.right <= f.w && r.top >= 0.0 && r.bottom <= f.h), "{style:?} {all:?}");
                // Nothing lies on something else.
                for (i, a) in all.iter().enumerate() {
                    for b in &all[i + 1..] {
                        assert!(a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top, "{style:?} {a:?} {b:?}");
                    }
                }
                let n = m.shown().len();
                assert!(n > 1 && (1..n).all(|i| m.place(i - 1).right <= m.place(i).left || m.place(i - 1).bottom <= m.place(i).top));
                assert!(matches!(click(&mut m, f.all()), Act::Redraw) && m.view() == View::All);
                assert!(matches!(click(&mut m, f.back()), Act::Redraw) && m.view() == View::Home);
                assert!(matches!(click(&mut m, f.games()), Act::Redraw) && m.view() == View::Games);
                let at = m.at(middle(m.place(1)).0, middle(m.place(1)).1);
                assert_eq!(at, Some(Spot::App(1)), "{style:?}");
                m.key(VK_ESCAPE);
                m.key(VK_DOWN);
                m.key(VK_DOWN);
                assert!(m.spot.is_some());
                assert!(matches!(click(&mut m, f.power()), Act::Redraw) && m.popup.open);
                let p = m.popup.place;
                assert!(p.left >= 0.0 && p.top >= 0.0 && p.right <= f.w && p.bottom <= f.h, "{style:?}");
            }
        }
    }

    /// Each style with the programs of this PC, into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_the_styles() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            theme::wear();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let apps = icons::programs().unwrap();
            let few = suggest(&apps, &used(), &on_taskbar());
            for (style, name) in STYLES.into_iter().skip(1) {
                let f = Form::of(style, (1920.0, 1080.0), 72.0);
                let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
                let layer = Layer::new(paint::device().unwrap(), hwnd, (f.w as u32, f.h as u32), 1.0).unwrap();
                let mut m = Menu { f, apps: apps.clone(), few: few.clone(), ..Menu::new() };
                m.f = f;
                m.reset();
                m.take(&games::examples());
                let mut brushes = HashMap::new();
                let mut save = |m: &mut Menu, page: &str| {
                    for id in m.wanted() {
                        let i = match id.strip_prefix(ART) {
                            Some(game) => games::cover(game, 132),
                            None => icons::load(&id, f.icon.max(ICON) as i32),
                        };
                        if let Ok(i) = i {
                            m.icons.insert(id, i);
                        }
                    }
                    let began = Instant::now();
                    m.draw(&layer, &mut brushes).unwrap();
                    println!("{name} {page}: {:?}", began.elapsed());
                    layer.canvas.snapshot().unwrap().save(dir.join(format!("st_{name}_{page}.png"))).unwrap();
                };
                m.spot = Some(Spot::App(1));
                save(&mut m, "home");
                m.open(Spot::App(1), None);
                (m.popup.seen, m.spot) = (Spring::new(1.0), Some(Spot::Choice(1)));
                save(&mut m, "menu");
                m.popup = Popup::none();
                m.play(true);
                m.turn = Spring::new(1.0);
                save(&mut m, "games");
                m.play(false);
                "no".chars().for_each(|c| drop(m.input(Input::Letter(c))));
                m.turn = Spring::new(1.0);
                save(&mut m, "found");
                m.typed.clear();
                m.search();
                (m.all, m.spot) = (true, None);
                save(&mut m, "all");
                m.all = false;
                m.page(true);
                m.turn = Spring::new(1.0);
                save(&mut m, "web");
            }
        }
    }

    fn menu() -> Menu {
        let few = apps().into_iter().map(|a| a.1).collect();
        Menu { apps: apps(), few, ..Menu::new() }
    }

    fn middle(r: D2D_RECT_F) -> (f32, f32) {
        ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0)
    }

    fn click(m: &mut Menu, r: D2D_RECT_F) -> Act {
        let (x, y) = middle(r);
        m.input(Input::Down(x, y));
        m.input(Input::Click(x, y))
    }

    #[test]
    fn finds_what_one_means() {
        let all = apps();
        let names = |typed: &str| find::programs(&all, &["id Counter-Strike 2".into()], typed).into_iter().map(|a| a.0).collect::<Vec<_>>();
        assert_eq!(names("st")[..3], ["Steam", "Counter-Strike 2", "OBS Studio"]);
        assert_eq!(names("vsc"), ["Visual Studio Code"]);
        assert_eq!(names("DISC "), ["Discord"]);
    }

    #[test]
    fn suggests_sensible_programs() {
        let all: Vec<App> = ["Character Map", "Notepad", "Rare Tool", "Steam", "Discord"]
            .map(|n| (n.to_string(), format!("shell:AppsFolder\\{n}"))).to_vec();
        let used = HashMap::from([("Rare Tool".to_string(), 9), ("Character Map".to_string(), 1)]);
        let names: Vec<_> = suggest(&all, &used, &["discord".into()]).into_iter().map(|i| i.split('\\').nth(1).unwrap().to_string()).collect();
        assert_eq!(names, ["Rare Tool", "Discord", "Steam", "Notepad"]);
        assert_eq!(rot13("Zvpebfbsg.Rkcybere"), "Microsoft.Explorer");
        assert_eq!((short("Opera GX Browser"), short("Google Chrome"), short("IntelliJ IDEA 2026.2.3")), ("Opera GX", "Chrome", "IntelliJ IDEA"));
    }

    #[test]
    fn sits_above_the_taskbar() {
        let m = RECT { left: 1920, top: 0, right: 4480, bottom: 1440 };
        let (x, y, w, h) = spot(&card(), m, 48, 1.0, false);
        assert_eq!((x + w / 2, y + h), (3200, 1440 - 48 - 12));
        assert_eq!(spot(&card(), m, 0, 2.0, true).0, 1920 + 24);
    }

    #[test]
    fn shutting_down_is_behind_the_power_button() {
        let mut m = menu();
        assert!(matches!(click(&mut m, card().power()), Act::Redraw) && m.popup.open);
        // Shift makes it lead to the repair tools, and back.
        m.input(Input::Shift(true));
        assert_eq!(m.popup.rows[2].what, Do::Power(Power::Recovery));
        m.input(Input::Shift(false));
        assert_eq!(m.popup.rows[2].what, Do::Power(Power::Restart));
        let off = m.popup.row(3);
        assert!(matches!(click(&mut m, off), Act::Do(Do::Power(Power::Off))));
        // A click elsewhere only closes the choices.
        click(&mut m, card().power());
        let r = m.place(0);
        assert!(matches!(click(&mut m, r), Act::Redraw) && !m.popup.open);
        // Enter alone chooses none of them.
        m.spot = Some(Spot::Power);
        m.input(Input::Key(VK_RETURN.0));
        m.input(Input::Key(VK_DOWN.0));
        assert_eq!(m.spot, Some(Spot::Choice(0)));
    }

    #[test]
    fn programs_have_a_menu() {
        let mut m = menu();
        let (x, y) = middle(m.place(1));
        assert!(matches!(m.input(Input::Middle(x, y)), Act::Do(Do::Pin(id)) if id == "id Discord"));
        assert!(matches!(m.input(Input::Right(x, y)), Act::Redraw) && m.popup.open);
        // Uninstalling takes a second click.
        let last = m.popup.row(m.popup.rows.len() - 1);
        assert!(matches!(click(&mut m, last), Act::Redraw));
        assert!(matches!(click(&mut m, last), Act::Do(Do::Uninstall(name, _)) if name == "Discord"));
        assert!(matches!(click(&mut m, card().user()), Act::Redraw) && m.popup.open);
        assert!(matches!(click(&mut m, card().user()), Act::Redraw) && !m.popup.open);
        "calc".chars().for_each(|c| drop(m.input(Input::Letter(c))));
        assert!(matches!(m.input(Input::Admin), Act::Do(Do::Admin(id)) if id == "calc"));
    }

    #[test]
    fn keys_choose_and_start() {
        let mut m = menu();
        let press = |m: &mut Menu, k: VIRTUAL_KEY| m.input(Input::Key(k.0));
        assert!(matches!(press(&mut m, VK_RETURN), Act::Nothing));
        press(&mut m, VK_RIGHT);
        press(&mut m, VK_RIGHT);
        assert!(matches!(press(&mut m, VK_RETURN), Act::Do(Do::Open(id)) if id == "id Discord"));
        // Every part can be reached.
        let mut seen = Vec::new();
        for _ in 0..4 {
            press(&mut m, VK_TAB);
            seen.push(m.spot.unwrap());
        }
        assert_eq!(seen, [Spot::All, Spot::User, Spot::Power, Spot::App(0)]);
        press(&mut m, VK_UP);
        press(&mut m, VK_RETURN);
        assert_eq!(m.view(), View::All);
        "calc".chars().for_each(|c| drop(m.input(Input::Letter(c))));
        assert!(matches!(press(&mut m, VK_RETURN), Act::Do(Do::Open(id)) if id == "calc"));
        assert!(matches!(press(&mut m, VK_ESCAPE), Act::Redraw) && m.view() == View::Home);
        assert!(matches!(press(&mut m, VK_ESCAPE), Act::Close));
    }

    #[test]
    fn typing_chooses_the_best_one() {
        let mut m = menu();
        m.input(Input::Letter(' '));
        assert_eq!(m.view(), View::Home);
        m.input(Input::Letter('s'));
        // The mouse was there already and does not count.
        let (x, y) = middle(m.place(1));
        m.input(Input::Move(x, y, false));
        assert_eq!(m.spot, Some(Spot::App(0)));
        assert!(matches!(m.input(Input::Key(VK_RETURN.0)), Act::Do(Do::Open(id)) if id == "id Steam"));
        m.input(Input::Move(x, y + 1.0, false));
        assert_eq!(m.spot, Some(Spot::App(1)));
        m.input(Input::Letter('\u{8}'));
        assert_eq!((m.view(), m.spot), (View::Home, None));
    }

    #[test]
    fn letters_lead_to_their_programs() {
        let mut m = menu();
        m.apps = (0..52).map(|i| (format!("{}{i}", (b'A' + i as u8 / 2) as char), i.to_string())).collect();
        m.all = true;
        assert_eq!(m.letters().len(), 26);
        let (x, y) = middle(m.letter_place(5, 26));
        m.input(Input::Down(x, y));
        assert_eq!(m.scroll.to, 10.0 * ROW);
        // Letting go over a program does not start it.
        let (a, b) = middle(m.place(11));
        assert!(matches!(m.input(Input::Click(a, b)), Act::Redraw));
    }

    #[test]
    fn sums_and_google() {
        let mut m = menu();
        "12*7".chars().for_each(|c| drop(m.input(Input::Letter(c))));
        assert_eq!(m.shown()[0].0, "= 84");
        assert!(matches!(m.input(Input::Key(VK_RETURN.0)), Act::Do(Do::Copy(t)) if t == "84"));
        // The same text on the other page, and back.
        m.input(Input::Page(true));
        assert_eq!((m.view(), m.shown().len()), (View::Web, 1));
        assert!(matches!(m.input(Input::Key(VK_RETURN.0)), Act::Do(Do::Open(u)) if u.ends_with("q=12%2A7")));
        m.input(Input::Key(VK_ESCAPE.0));
        assert_eq!((m.view(), m.shown()[0].0.as_str()), (View::Found, "= 84"));
        // Files come later and change nothing about what is chosen.
        m.typed = "disc".into();
        m.spot = Some(Spot::App(0));
        m.search();
        let last = m.found.len() - 1;
        m.spot = Some(Spot::App(last));
        m.files = ("disc".into(), vec![("disc.txt".into(), r"C:\a\disc.txt".into())]);
        m.search();
        assert_eq!((m.spot, kind(&m.found[last].1)), (Some(Spot::App(last + 1)), Kind::File));
        // A menu says what it is about and leaves that in sight.
        m.typed.clear();
        m.reset();
        let r = m.place(1);
        let (x, y) = middle(r);
        m.input(Input::Right(x, y));
        assert_eq!(m.popup.head.as_ref().map(|h| h.0.as_str()), Some("Discord"));
        assert!(m.popup.place.left > (r.left + r.right + ICON) / 2.0 && m.clear(1) == 1.0);
    }

    #[test]
    fn games_have_a_page() {
        let mut m = menu();
        let press = |m: &mut Menu, k: VIRTUAL_KEY| m.input(Input::Key(k.0));
        // Without any there is no way there.
        assert!(matches!(m.input(Input::Page(false)), Act::Nothing));
        let game = |n: usize| games::Game { id: format!("steam://rungameid/{n}"), name: format!("Game {n}"), ..Default::default() };
        let mut all: Vec<_> = (1..13).map(game).collect();
        all[0].name = "COUNTER-STRIKE 2".into();
        m.take(&all);
        assert!(matches!(click(&mut m, card().games()), Act::Redraw) && m.view() == View::Games);
        let r = m.place(1);
        assert!(matches!(click(&mut m, r), Act::Do(Do::Open(id)) if id == "steam://rungameid/2"));
        // Rows of five, by keys as well.
        m.spot = None;
        for k in [VK_DOWN, VK_DOWN, VK_RIGHT] {
            press(&mut m, k);
        }
        assert!(matches!(press(&mut m, VK_RETURN), Act::Do(Do::Open(id)) if id == "steam://rungameid/7"));
        assert!(m.scroll.to > 0.0 && m.wanted()[0].starts_with(ART));
        // The one chosen stays chosen when the list changes.
        all.remove(0);
        m.take(&all);
        assert_eq!(m.spot, Some(Spot::App(5)));
        press(&mut m, VK_UP);
        press(&mut m, VK_UP);
        assert_eq!(m.spot, Some(Spot::Games));
        press(&mut m, VK_RETURN);
        assert_eq!(m.view(), View::Home);
        assert!(matches!(m.input(Input::Page(false)), Act::Redraw) && m.view() == View::Games);
        assert!(matches!(press(&mut m, VK_ESCAPE), Act::Redraw) && m.view() == View::Home);
        for _ in 0..3 {
            press(&mut m, VK_TAB);
        }
        assert_eq!(m.spot, Some(Spot::Games));
        // Gone while one looks at them.
        m.play(true);
        m.take(&[]);
        assert_eq!(m.view(), View::Home);
    }

    #[test]
    fn typing_finds_games_once() {
        let mut m = menu();
        let game = |n: &str, i: usize| games::Game { id: format!("steam://rungameid/{i}"), name: n.into(), ..Default::default() };
        m.take(&[game("Counter-Strike 2", 730), game("Stone Garden", 5)]);
        "counter".chars().for_each(|c| drop(m.input(Input::Letter(c))));
        let hits: Vec<_> = m.shown().iter().filter(|a| a.0 == "Counter-Strike 2").map(|a| a.1.clone()).collect();
        assert_eq!(hits, ["steam://rungameid/730"]);
        assert!(matches!(m.input(Input::Admin), Act::Nothing));
        m.typed = "ston".into();
        m.search();
        assert_eq!(m.shown()[0].0, "Stone Garden");
        m.typed = "timer 90 s".into();
        m.search();
        assert_eq!(m.shown()[0].0, "Start a timer for 1 minute 30 seconds");
        m.spot = Some(Spot::App(0));
        assert!(matches!(m.input(Input::Key(VK_RETURN.0)), Act::Do(Do::Timer(id)) if id == "timer:90"));
    }

    #[test]
    fn names_break_where_words_end() {
        // Each letter half as wide as it is tall.
        let lines = |n: &str| broken(n, 90.0, |t, size| Ok(t.chars().count() as f32 * size / 2.0)).unwrap();
        assert_eq!(lines("Fern"), (vec!["Fern".to_string()], 12.0));
        assert_eq!(lines("Tin Robots of the Sea"), (vec!["Tin Robots of".into(), "the Sea".into()], 12.0));
        assert_eq!(lines("PLAYERUNKNOWNS ISLE").1, 12.0);
        assert_eq!(lines("PLAYERUNKNOWNERS ISLE").1, 11.0);
        let name = "One very long name of a game that never seems to come to its end at all";
        let (long, size) = lines(name);
        assert_eq!((long.len(), size, long.join(" ").as_str()), (3, 10.0, name));
    }

    /// Saves how each part looks into `RP_SHOTS`, at 1x and 2x.
    #[test]
    #[ignore]
    fn picture_of_the_menu() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            theme::wear();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let apps = icons::programs().unwrap();
            let few = suggest(&apps, &used(), &on_taskbar());
            for k in [1.0f32, 2.0] {
                let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
                let layer = Layer::new(paint::device().unwrap(), hwnd, ((W * k) as u32, (H * k) as u32), k).unwrap();
                let mut m = Menu { apps: apps.clone(), few: few.clone(), ..Menu::new() };
                LOOK.lock().unwrap().1 = Some([232, 150, 96]);
                m.reset();
                let mut brushes = HashMap::new();
                let mut save = |m: &mut Menu, name: &str| {
                    for id in m.wanted() {
                        let i = match id.strip_prefix(ART) {
                            Some(game) => games::cover(game, (ICON * k) as i32 * 3),
                            None => icons::load(&id, (ICON * k) as i32),
                        };
                        if let Ok(i) = i {
                            m.icons.insert(id, i);
                        }
                    }
                    m.draw(&layer, &mut brushes).unwrap();
                    layer.canvas.snapshot().unwrap().save(dir.join(format!("start_{name}_{k}x.png"))).unwrap();
                };
                save(&mut m, "home");
                let pins = apps.iter().filter(|a| ["Steam", "Discord", "Notepad", "Settings", "OBS Studio"].contains(&a.0.as_str())).map(|a| a.1.clone()).collect();
                *CONFIG.lock().unwrap() = Some(config::Start { on: true, pins, ..Default::default() });
                m.spot = Some(Spot::App(1));
                save(&mut m, "pins");
                *CONFIG.lock().unwrap() = None;
                for (of, name) in [(Spot::Power, "power"), (Spot::User, "user"), (Spot::App(1), "app")] {
                    m.open(of, None);
                    (m.popup.seen, m.spot) = (Spring::new(1.0), Some(Spot::Choice(1)));
                    save(&mut m, name);
                }
                m.popup = Popup::none();
                "st".chars().for_each(|c| drop(m.input(Input::Letter(c))));
                m.turn = Spring::new(1.0);
                save(&mut m, "found");
                m.files = ("st".into(), vec![("Steam notes with a rather long name for a file.txt".into(), r"C:\Users\Public\Documents\Steam notes.txt".into())]);
                m.search();
                m.open(Spot::App(1), None);
                m.popup.seen = Spring::new(1.0);
                save(&mut m, "found_menu");
                m.popup = Popup::none();
                "range thing".chars().for_each(|c| drop(m.input(Input::Letter(c))));
                save(&mut m, "none");
                m.typed = "15% of 1280".into();
                m.search();
                save(&mut m, "sum");
                m.typed = "minecraft".into();
                m.asks.1 = ["minecraft skins", "minecraft server hosting", "minecraft java edition"].map(String::from).to_vec();
                m.page(true);
                m.turn = Spring::new(1.0);
                save(&mut m, "web");
                m.typed.clear();
                m.search();
                save(&mut m, "web_empty");
                m.web = false;
                clips::examples();
                save(&mut m, "home_clips");
                m.copied(true);
                m.turn = Spring::new(1.0);
                save(&mut m, "clips");
                m.open(Spot::App(1), None);
                m.popup.seen = Spring::new(1.0);
                save(&mut m, "clips_menu");
                m.popup = Popup::none();
                "git".chars().for_each(|c| drop(m.input(Input::Letter(c))));
                assert_eq!(m.shown().len(), 1);
                save(&mut m, "clips_found");
                clips::clear();
                m.typed.clear();
                m.direct = true;
                m.search();
                save(&mut m, "clips_none");
                m.copied(false);
                (m.all, m.spot) = (true, None);
                save(&mut m, "all");
                m.scroll = Spring::new(700.0);
                save(&mut m, "all2");
                m.reset();
                m.take(&games::examples());
                save(&mut m, "home_games");
                clips::examples();
                m.spot = Some(Spot::Games);
                save(&mut m, "home_games_clips");
                clips::clear();
                m.play(true);
                m.turn = Spring::new(1.0);
                save(&mut m, "games");
                m.spot = Some(Spot::App(2));
                m.scroll = Spring::new(150.0);
                save(&mut m, "games2");
                m.open(Spot::App(6), None);
                m.popup.seen = Spring::new(1.0);
                save(&mut m, "games_menu");
                m.popup = Popup::none();
                "fern".chars().for_each(|c| drop(m.input(Input::Letter(c))));
                m.turn = Spring::new(1.0);
                save(&mut m, "games_found");
                m.typed = "timer 1:30".into();
                m.search();
                save(&mut m, "timer");
            }
        }
    }
}
