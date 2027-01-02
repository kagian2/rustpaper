//! The rest of the desktop: taskbar, borders and corners of app windows,
//! Windows' accent color and the lock screen.
//!
//! One thread does all of it, so nothing here can hold up a wallpaper. What
//! was there before is kept in `windows-before.json` and comes back when a
//! setting is turned off.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use windows::{
    Storage::StorageFile,
    System::UserProfile::LockScreen,
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        System::{Com::*, DataExchange::COPYDATASTRUCT, LibraryLoader::*, Threading::*},
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
};
use windows_core::{BOOL, HSTRING, PCSTR, PCWSTR, s, w};

use crate::{
    colors::{self, Rgb},
    config::{self, Appear, Bar, Corners, Titles, local_dir},
    dim::{self, Dim},
    dock,
    genie::{self, Ghost, Move, Place},
    geom::Rect,
    glass,
    platform::{self, class_name},
    rules, skins, snip, spaces, tile, top,
};

/// What the desktop should look like.
#[derive(Clone, PartialEq)]
pub struct Wish {
    pub taskbar: config::Taskbar,
    pub windows: config::Windows,
    pub glass: config::Glass,
    /// Read through `rules.rs`; here to notice that they changed.
    pub rules: config::Rules,
    pub looks: config::Looks,
    /// Of the theme, for apps that get a color.
    pub tones: crate::theme::Tones,
    /// Taken from the wallpaper on the main monitor.
    pub color: Option<Rgb>,
    /// A still of it.
    pub picture: Option<PathBuf>,
}

static WISH: Mutex<Option<Wish>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);
const WM_WISH: u32 = WM_APP + 20;
const WM_LEAVE: u32 = WM_APP + 21;
/// Something about a window changed: wParam is the window, lParam the event.
const WM_WINDOW: u32 = WM_APP + 22;
/// Minimize this window, or bring it back, with its animation prepared.
const WM_MINIMIZE: u32 = WM_APP + 23;
/// The Windows key went down: a shortcut may move the window in use.
const WM_KEY: u32 = WM_APP + 24;
/// Keep the window in use above others, or no longer.
const WM_TOP: u32 = WM_APP + 25;
/// Close this window, or only be ready for that, if lParam is 1.
const WM_SHUT: u32 = WM_APP + 30;
/// How long a picture of a window that may close is good enough.
const GHOST: Duration = Duration::from_millis(700);
/// How long after that everything stays ready.
const KEY: Duration = Duration::from_millis(1500);
/// Events tell about everything; this often it is looked at to be sure.
const SURE: Duration = Duration::from_secs(5);
/// How often to try to get into one Explorer before leaving it alone.
const TRIES: u32 = 5;

pub fn wish(new: Wish) {
    static START: std::sync::Once = std::sync::Once::new();
    let mut now = WISH.lock().unwrap();
    if now.as_ref() == Some(&new) {
        return;
    }
    *now = Some(new);
    drop(now);
    START.call_once(|| {
        crate::load::spawn(run);
    });
    unsafe {
        let _ = PostThreadMessageW(THREAD.load(SeqCst), WM_WISH, WPARAM(0), LPARAM(0));
    }
}

/// Minimize a window, prepared better than when others do it.
pub fn minimize(window: HWND) {
    if unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_MINIMIZE, WPARAM(window.0 as usize), LPARAM(0)) }.is_err() {
        let _ = unsafe { ShowWindowAsync(window, SW_MINIMIZE) };
    }
}

/// Close a window, prepared better than when others do it.
pub fn close(window: HWND) {
    if unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_SHUT, WPARAM(window.0 as usize), LPARAM(0)) }.is_err() {
        let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// The window in use is asked to close.
pub fn closing() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_SHUT, WPARAM(0), LPARAM(1)) };
}

/// The window in use stays above others from now on, or no longer.
pub fn keep_on_top() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_TOP, WPARAM(0), LPARAM(0)) };
}

/// The color of windows, for what else has to do with them.
pub fn tone() -> Rgb {
    let wish = WISH.lock().unwrap();
    wish.as_ref().and_then(|w| colors::parse(&w.windows.color).or(w.color)).unwrap_or([200, 200, 205])
}

pub fn key_down() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_KEY, WPARAM(0), LPARAM(0)) };
}

/// Put the taskbar and all windows back. Waits for it, but not forever.
pub fn leave() {
    let id = THREAD.load(SeqCst);
    if id != 0 && unsafe { PostThreadMessageW(id, WM_LEAVE, WPARAM(0), LPARAM(0)) }.is_ok() {
        let until = Instant::now() + Duration::from_secs(2);
        while THREAD.load(SeqCst) != 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// How Windows looked before RustPaper changed it.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Before {
    accent: Option<(u32, u32)>,
    lock: Option<String>,
}

fn before_path() -> PathBuf {
    local_dir().join("windows-before.json")
}

impl Before {
    fn load() -> Self {
        std::fs::read_to_string(before_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save(&self) {
        if let Err(e) = serde_json::to_string(self).map_err(Into::into).and_then(|t| std::fs::write(before_path(), t)) {
            log::warn!("remembering how Windows looked: {e}");
        }
    }
}

/// An app window we changed.
#[derive(Default)]
struct Touched {
    /// Border, corners and title bar as last set.
    set: (u32, i32, u32, u32),
    /// What is behind it now, and which backdrop and dark mode it had before.
    glass: Option<(DWM_SYSTEMBACKDROP_TYPE, (u32, u32))>,
    /// Percent; moves to its goal in small steps.
    clear: f32,
    /// Its program draws itself in a theme. See `skins.rs`.
    worn: bool,
    /// A folder window.
    explorer: bool,
    ours: bool,
    /// It is animated: by us when it minimizes or pours, by Windows
    /// otherwise, which knows of it before anything can be seen.
    still: bool,
    /// Windows' own animations are off right now, as ours come next.
    quiet: bool,
    /// It is minimized, as far as we were told, and when that or its size
    /// changed. Windows may still be moving it.
    gone: bool,
    changed: Option<Instant>,
    /// Not ours to animate: it runs as administrator, or draws its own
    /// transparency. Windows' own animation stays.
    native: bool,
    /// It has a frame to dress. Some apps have none, but still minimize.
    framed: bool,
    /// Left alone but for the sign that it is on top.
    plain: bool,
    /// Where it is, and where on the taskbar the user clicked for it.
    place: Option<Place>,
    button: Option<i32>,
}

struct Shell {
    wish: Wish,
    before: Before,
    windows: HashMap<isize, Touched>,
    front: isize,
    /// The window in use, while the mouse is where one minimizes it.
    hovered: isize,
    /// Where the mouse was last, over which window in use, and since when.
    mouse: ((i32, i32), isize, Instant),
    /// When the Windows key went down.
    key: Option<Instant>,
    /// Whether minimized windows are invisible for now.
    veiled: bool,
    /// The style each taskbar has, and who was told.
    taskbar: Option<String>,
    /// Failed tries to get into this Explorer, and when the next one is due.
    failed: (u32, u32, Instant),
    accent: Option<Rgb>,
    lock: Option<PathBuf>,
    dim: Dim,
    /// Windows that have opened already, so they may be anywhere.
    opened: HashSet<isize>,
    /// Those that are open now. Closed ones may come back.
    here: HashSet<isize>,
    /// The one whose picture waits behind it, as it may close, and since when.
    ghost: Option<(isize, Instant)>,
    /// Windows whose app is not in them yet, and since when.
    empty: HashMap<isize, Instant>,
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Animations start here, and must not wait behind busy programs.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let mut msg = MSG::default();
        // Makes the message queue before anyone posts to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let hook = |from, to| SetWinEventHook(from, to, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        let _hooks = [
            hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            hook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW),
            hook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY),
            hook(EVENT_OBJECT_HIDE, EVENT_OBJECT_HIDE),
            // Store apps are there long before they can be seen.
            hook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED),
            hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            hook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
        ];
        // Where the window in use goes; asked for one process at a time, as
        // every move of anything would be a flood.
        let mut follow: Option<(u32, HWINEVENTHOOK)> = None;
        let Some(wish) = WISH.lock().unwrap().clone() else { return };
        let mut s = Shell {
            wish,
            before: Before::load(),
            windows: HashMap::new(),
            front: platform::front().0 as isize,
            hovered: 0,
            mouse: ((0, 0), 0, Instant::now()),
            key: None,
            veiled: false,
            taskbar: None,
            failed: (0, 0, Instant::now()),
            accent: None,
            lock: None,
            dim: Dim::default(),
            opened: HashSet::new(),
            here: HashSet::new(),
            ghost: None,
            empty: HashMap::new(),
        };
        genie::repair();
        repair();
        top::repair();
        s.all();
        let tested = std::env::var_os("RUSTPAPER_FRONT").is_some();
        let mut look = Instant::now() + SURE;
        // Each movement of the mouse is told too, hundreds of times a second,
        // and is no news: what depends on it is looked at now and then.
        let (mut news, mut again, mut hovered, mut was_dragged) = (true, Instant::now(), Instant::now(), false);
        loop {
            // Each step of a window that is dragged would wake us up, a
            // thousand times a second with a fast mouse.
            let dragged = platform::moving();
            if dragged {
                s.unhover();
            }
            news |= std::mem::replace(&mut was_dragged, dragged) != dragged || look <= Instant::now();
            let process = if !news {
                follow.map_or(0, |f| f.0)
            } else if fills(HWND(s.front as _)) {
                0
            } else if (s.wish.windows.animate || s.wish.windows.dim > 0) && !dragged { process(s.front) } else { 0 };
            if follow.map_or(0, |f| f.0) != process {
                if let Some((_, h)) = follow.take() {
                    let _ = UnhookWinEvent(h);
                }
                if process != 0 {
                    let e = EVENT_OBJECT_LOCATIONCHANGE;
                    follow = Some((process, SetWinEventHook(e, e, None, Some(event), process, 0, WINEVENT_OUTOFCONTEXT)));
                }
            }
            let moving = s.fade() | s.dim.step();
            let watch = s.wish.taskbar.style != Bar::Off || s.wish.windows.animate || s.wish.windows.dim > 0 || !s.wish.looks.on.is_empty();
            let left = look.saturating_duration_since(Instant::now()).as_millis() as u32 + 1;
            // Should the word of its end get lost.
            if dragged {
                again = Instant::now() + Duration::from_millis(200);
            } else if news || again <= Instant::now() || hovered.elapsed() >= Duration::from_millis(40) {
                hovered = Instant::now();
                let (a, b) = (s.hover().unwrap_or(u32::MAX), s.veils().unwrap_or(u32::MAX));
                again = Instant::now() + Duration::from_millis(a.min(b).min(60_000) as u64);
            }
            news = false;
            let left = left.min(again.saturating_duration_since(Instant::now()).as_millis() as u32 + 1);
            platform::rest(if moving { 10 } else if watch { left } else { u32::MAX });
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                // Our own alarm clock says nothing new.
                news |= msg.message != WM_TIMER;
                match msg.message {
                    WM_WISH => {
                        if let Some(w) = WISH.lock().unwrap().clone() {
                            if w.taskbar != s.wish.taskbar {
                                s.failed.1 = 0;
                            }
                            s.wish = w;
                        }
                        s.all();
                    }
                    WM_LEAVE => {
                        genie::stop();
                        s.undo_windows();
                        top::repair();
                        let _ = tell_taskbar("off");
                        THREAD.store(0, SeqCst);
                        return;
                    }
                    WM_TOP => {
                        if let Some(h) = top::toggle() {
                            s.dress(h.0 as isize);
                            tile::tell(tile::Word::Look);
                        }
                    }
                    dim::WM_STIR => look = Instant::now(),
                    WM_KEY => s.key = Some(Instant::now()),
                    WM_MINIMIZE => {
                        let h = msg.wParam.0 as isize;
                        let hwnd = HWND(h as _);
                        s.dress(h);
                        s.place(h);
                        if s.hovered != h && s.prepare(h) {
                            // Until its picture is surely behind it.
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
                    }
                    WM_SHUT => {
                        let ready = msg.lParam.0 == 1;
                        let h = if ready { platform::front().0 as isize } else { msg.wParam.0 as isize };
                        if s.haunt(h) && !ready {
                            // Until it is surely behind the window.
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        if !ready {
                            let _ = PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    WM_WINDOW => {
                        s.window(msg.wParam.0 as isize, msg.lParam.0 as u32);
                        // Once more when it has settled: an event can be ahead
                        // of what it tells about.
                        look = look.min(Instant::now() + Duration::from_millis(300));
                    }
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
            // Only the mouse moved: let more of that come together.
            if !news && !moving && again > Instant::now() && look > Instant::now() {
                platform::nap(8);
            }
            if watch && !dragged && look <= Instant::now() {
                look = Instant::now() + if tested { Duration::from_millis(400) } else { SURE };
                if tested {
                    s.front = platform::front().0 as isize;
                }
                s.filled();
                s.taskbar();
                s.dim.look(s.wish.windows.dim);
                s.moved(s.front);
                // Where it is may only be known now.
                news = true;
                // Explorer has just started, and its taskbar is not ready.
                if (1..TRIES).contains(&s.failed.1) {
                    look = look.min(s.failed.2.max(Instant::now()));
                }
                if s.settle() || !s.empty.is_empty() {
                    look = look.min(Instant::now() + Duration::from_millis(200));
                }
                for hwnd in s.windows.keys().map(|h| HWND(*h as _)).filter(|h| genie::stray(*h)) {
                    // On purpose, see `veils`.
                    if !(s.veiled && IsIconic(hwnd).as_bool()) {
                        genie::forget(hwnd);
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    // Moves are only reported for the program in use. Which of its windows is in
    // front may not be known yet, so any will do, but not the parts of one.
    let part = || matches!(event, EVENT_OBJECT_LOCATIONCHANGE | EVENT_OBJECT_HIDE) && unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd;
    if object == OBJID_WINDOW.0 && child == 0 && !hwnd.is_invalid() && !part() {
        unsafe {
            let _ = PostThreadMessageW(GetCurrentThreadId(), WM_WINDOW, WPARAM(hwnd.0 as usize), LPARAM(event as isize));
        }
    }
}

/// Whether this is a window of an app, with a frame around it.
fn is_app(hwnd: HWND) -> bool {
    has_frame(hwnd) && minimizes(hwnd)
}

fn has_frame(hwnd: HWND) -> bool {
    let style = WINDOW_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32);
    style.contains(WS_CAPTION) || style.contains(WS_THICKFRAME)
}

/// Whether this is a window that can go into the taskbar.
fn minimizes(hwnd: HWND) -> bool {
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if !IsWindowVisible(hwnd).as_bool()
            || style.contains(WS_CHILD)
            || !(has_frame(hwnd) || style.contains(WS_MINIMIZEBOX))
            || ex.contains(WS_EX_TOOLWINDOW)
            || GetAncestor(hwnd, GA_ROOT) != hwnd
        {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        let shell = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "XamlExplorerHostIslandWindow"];
        cloaked == 0 && !shell.contains(&class_name(hwnd).as_str())
    }
}

/// Whether this is a game or film that fills its monitor: it goes nowhere.
fn fills(hwnd: HWND) -> bool {
    let mut r = RECT::default();
    if has_frame(hwnd) || unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
        return false;
    }
    let m = platform::monitor_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

fn inside(r: RECT, (x, y): (i32, i32)) -> bool {
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}

/// Where along a taskbar the cursor is, if it is on one.
fn on_taskbar() -> Option<i32> {
    let (x, y) = platform::cursor()?;
    // What lies under the mouse takes long to ask for, where it is does not.
    let near = |class: PCWSTR| unsafe {
        let mut h = HWND::default();
        loop {
            h = match FindWindowExW(None, Some(h), class, None) {
                Ok(n) if !n.is_invalid() => n,
                _ => return false,
            };
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_ok() && inside(r, (x, y)) && IsWindowVisible(h).as_bool() {
                return true;
            }
        }
    };
    if !near(w!("Shell_TrayWnd")) && !near(w!("Shell_SecondaryTrayWnd")) {
        return None;
    }
    let under = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    matches!(class_name(under).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd").then_some(x)
}

fn put(hwnd: HWND, what: DWMWINDOWATTRIBUTE, value: u32) -> bool {
    // Refused for programs that run as administrator.
    unsafe { DwmSetWindowAttribute(hwnd, what, &value as *const _ as _, 4) }.is_ok()
}

/// What Windows puts behind a window: a blur of what is there, or nothing. It
/// belongs to the window, so it moves with it and costs next to nothing.
fn behind(hwnd: HWND, t: &mut Touched, want: Option<DWM_SYSTEMBACKDROP_TYPE>) {
    if want == t.glass.map(|g| g.0) {
        return;
    }
    let get = |what| {
        let mut v = 0u32;
        unsafe { DwmGetWindowAttribute(hwnd, what, &mut v as *mut _ as _, 4) }.ok().map(|_| v)
    };
    let before = t.glass.map(|g| g.1).unwrap_or_else(|| (get(DWMWA_SYSTEMBACKDROP_TYPE).unwrap_or(0), get(DWMWA_USE_IMMERSIVE_DARK_MODE).unwrap_or(0)));
    t.glass = want.map(|w| (w, before));
    let (backdrop, dark) = want.map_or(before, |w| (w.0 as u32, 1));
    put(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop);
    put(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, dark);
}

/// Turn Windows' own animations of a window off or on.
fn quiet(hwnd: HWND, t: &mut Touched, on: bool) {
    if t.still && !t.native && t.quiet != on && put(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, on as u32) {
        t.quiet = on;
        if on && unsafe { IsIconic(hwnd) }.as_bool() {
            genie::ready(hwnd);
        }
    }
}

/// Whether the mouse is on the button that minimizes a window.
fn on_minimize(hwnd: HWND, seen: RECT, (x, y): (i32, i32)) -> bool {
    let scale = |v: i32| v * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96) as i32 / 96;
    let (across, down) = (seen.right - x, y - seen.top);
    if !(0..scale(200)).contains(&across) || !(0..scale(48)).contains(&down) {
        return false;
    }
    let mut hit = 0;
    let at = (x as u16 as isize) | (y as u16 as isize) << 16;
    unsafe { SendMessageTimeoutW(hwnd, WM_NCHITTEST, WPARAM(0), LPARAM(at), SMTO_ABORTIFHUNG, 15, Some(&mut hit)) };
    match hit as u32 {
        HTMINBUTTON => true,
        HTMAXBUTTON | HTCLOSE => false,
        // Apps that draw their own buttons do not say, but put them where all do.
        _ => (scale(88)..scale(156)).contains(&across),
    }
}

/// The same for the one that closes it.
fn on_close(hwnd: HWND, seen: RECT, (x, y): (i32, i32)) -> bool {
    let scale = |v: i32| v * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96) as i32 / 96;
    (-scale(8)..scale(48)).contains(&(seen.right - x)) && (-scale(8)..scale(48)).contains(&(y - seen.top))
}

/// Whether the mouse may be on the cross of one of these. Quick: what lies
/// under it is not looked at.
fn any_cross(mut all: impl Iterator<Item = isize>, mouse: (i32, i32)) -> bool {
    all.any(|h| {
        let (hwnd, mut r) = (HWND(h as _), RECT::default());
        unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() && on_close(hwnd, r, mouse)
    })
}

/// Whether nothing of another program lies over a window.
fn uncovered(hwnd: HWND) -> bool {
    let Some(place) = genie::place(hwnd) else { return false };
    let mut above = hwnd;
    // So many windows are never above it, unless they change meanwhile.
    for _ in 0..500 {
        above = match unsafe { GetWindow(above, GW_HWNDPREV) } {
            Ok(a) if !a.is_invalid() => a,
            _ => return true,
        };
        if is_app(above) && !unsafe { IsIconic(above) }.as_bool() && genie::place(above).is_some_and(|p| {
            let (a, b) = (p.seen, place.seen);
            a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
        }) {
            return false;
        }
    }
    false
}

/// Whether a window takes orders from us; those of administrators do not.
fn obeys(hwnd: HWND) -> bool {
    unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Whether a window mixes itself with the desktop in a way we cannot undo.
fn draws_through(hwnd: HWND) -> bool {
    unsafe {
        GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0 && GetLayeredWindowAttributes(hwnd, None, None, None).is_err()
    }
}

/// Blend two colors, `t` of the second.
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t) as u8)
}

/// Whether any setting does something to windows.
fn changes(w: &config::Windows) -> bool {
    w.borders || w.titles != Titles::Off || w.corners != Corners::Default || w.fade < 100 || w.explorer < 100 || w.animate || w.wobble > 0
}

/// The border of a window that stays on top: amber or blue, whichever is less
/// like the color of the other borders.
fn sign_color(color: Rgb) -> Rgb {
    let far = |c: &Rgb| (0..3).map(|i| (c[i] as i32 - color[i] as i32).pow(2)).sum::<i32>();
    [[255, 184, 56], [84, 190, 255]].into_iter().max_by_key(far).unwrap_or(color)
}

impl Shell {
    fn all(&mut self) {
        if self.wish.windows.animate {
            genie::prepare();
        }
        self.each_window();
        self.taskbar();
        if let Err(e) = self.accent() {
            log::warn!("accent color: {e:#}");
        }
        if let Err(e) = self.lock_screen() {
            log::warn!("lock screen: {e:#}");
        }
        self.dim.look(self.wish.windows.dim);
    }

    fn color(&self, setting: &str) -> Rgb {
        colors::parse(setting).or(self.wish.color).unwrap_or([200, 200, 205])
    }

    fn each_window(&mut self) {
        unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
            unsafe { (*(out.0 as *mut Vec<isize>)).push(hwnd.0 as isize) };
            true.into()
        }
        if !changes(&self.wish.windows) && self.wish.looks.on.is_empty() {
            let gone: Vec<isize> = self.windows.keys().copied().filter(|h| !top::on(HWND(*h as _))).collect();
            for h in gone {
                self.undo(h);
            }
        }
        let mut found = Vec::<isize>::new();
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
        }
        if self.opened.is_empty() {
            self.opened.extend(&found);
            self.here.extend(found.iter().filter(|h| minimizes(HWND(**h as _))));
        }
        for h in found {
            self.dress(h);
        }
    }

    /// Look again at windows whose app was not in them yet, or only just came:
    /// some set their own background once more when they are ready.
    fn filled(&mut self) {
        for (h, since) in std::mem::take(&mut self.empty) {
            let hwnd = HWND(h as _);
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                continue;
            }
            let unknown = skins::unknown(hwnd);
            if !unknown {
                self.dress(h);
            }
            if since.elapsed() < Duration::from_secs(if unknown { 10 } else { 4 }) {
                self.empty.entry(h).or_insert(since);
            }
        }
    }

    /// A window can be seen, perhaps for the first time.
    fn open(&mut self, h: isize) {
        let hwnd = HWND(h as _);
        if self.opened.contains(&h) || !minimizes(hwnd) || unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.is_invalid()) {
            return;
        }
        if let Some(r) = rules::of(hwnd).filter(|r| !r.monitor.is_empty()) {
            self.opened.insert(h);
            rules::send(hwnd, &r.monitor);
        }
    }

    /// It can be seen and could not before: let it come in softly.
    fn appear(&mut self, h: isize) {
        let hwnd = HWND(h as _);
        let w = &self.wish.windows;
        if !w.animate || self.here.contains(&h) || !is_app(hwnd) {
            return;
        }
        self.here.insert(h);
        let fine = w.opens != Appear::Off
            && !unsafe { IsIconic(hwnd) }.as_bool()
            && !genie::moving(h)
            && !spaces::away(hwnd)
            && !rules::plain(hwnd)
            && !draws_through(hwnd)
            && may_move();
        if fine {
            genie::play(h, Move::Open(w.opens), w.speed, w.motion);
        }
    }

    /// The window behind the one in use whose cross the mouse is on.
    fn about_to_close(&self, (x, y): (i32, i32)) -> Option<isize> {
        if !any_cross(self.windows.iter().filter(|(h, t)| **h != self.front && t.framed).map(|w| *w.0), (x, y)) {
            return None;
        }
        let under = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
        let h = under.0 as isize;
        let known = h != self.front && self.windows.contains_key(&h);
        (known && genie::place(under).is_some_and(|p| on_close(under, p.seen, (x, y)))).then_some(h)
    }

    /// Have a picture of the window in use behind it, which stays for a moment
    /// when it closes.
    fn haunt(&mut self, h: isize) -> bool {
        let hwnd = HWND(h as _);
        if self.ghost.is_some_and(|g| g.0 == h && g.1.elapsed() < GHOST) {
            return true;
        }
        let w = &self.wish.windows;
        let ours = w.animate && w.opens != Appear::Off && self.windows.get(&h).is_some_and(|t| t.framed && !t.native && !t.plain && t.clear >= 100.0);
        if !ours || genie::moving(h) || platform::moving() || !may_move() || platform::front() != hwnd && !uncovered(hwnd) {
            return false;
        }
        let Some(place) = genie::place(hwnd) else { return false };
        // Only what is on the screen can be seen there.
        let r = place.seen;
        let m = platform::monitor_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let at = RECT { left: r.left.max(m.left), top: r.top.max(m.top), right: r.right.min(m.right), bottom: r.bottom.min(m.bottom) };
        let Ok(px) = snip::copy(Rect::from(at)) else { return false };
        let round = if self.wish.windows.corners == Corners::Square || unsafe { IsZoomed(hwnd) }.as_bool() {
            0.0
        } else {
            8.0 * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0
        };
        let first = self.ghost.is_none_or(|g| g.0 != h);
        if first {
            log::debug!("may close: its picture is ready");
            self.calm();
            self.unhover();
        }
        if let Some(t) = self.windows.get_mut(&h) {
            quiet(hwnd, t, true);
        }
        genie::ghost(Ghost { window: h, at, px, round });
        self.ghost = Some((h, Instant::now()));
        true
    }

    /// It will not close now.
    fn calm(&mut self) {
        let Some((h, _)) = self.ghost.take() else { return };
        genie::wait(None);
        let hwnd = HWND(h as _);
        if let Some(t) = self.windows.get_mut(&h).filter(|_| self.hovered != h && !unsafe { IsIconic(hwnd) }.as_bool()) {
            quiet(hwnd, t, false);
        }
    }

    /// A window went away.
    fn vanished(&mut self, h: isize) {
        self.here.remove(&h);
        if self.ghost.is_some_and(|g| g.0 == h) {
            self.ghost = None;
            log::debug!("closed: {:?}", self.wish.windows.opens);
            genie::vanish(h, self.wish.windows.opens, self.wish.windows.speed);
            // It may only be hidden, and come back.
            if let Some(t) = self.windows.get_mut(&h) {
                quiet(HWND(h as _), t, false);
            }
        }
    }

    fn window(&mut self, h: isize, event: u32) {
        match event {
            EVENT_OBJECT_DESTROY => {
                self.vanished(h);
                self.windows.remove(&h);
                self.opened.remove(&h);
            }
            EVENT_OBJECT_HIDE => {
                if !spaces::away(HWND(h as _)) {
                    self.vanished(h);
                }
            }
            EVENT_SYSTEM_MINIMIZESTART => {
                self.minimize(h);
                self.changed(h, true);
            }
            EVENT_SYSTEM_MINIMIZEEND => {
                self.rise(h);
                self.changed(h, false);
                self.dress(h);
            }
            EVENT_OBJECT_LOCATIONCHANGE => {
                self.moved(h);
                self.dim.moved(self.wish.windows.dim);
            }
            EVENT_SYSTEM_MOVESIZESTART => {
                let hwnd = HWND(h as _);
                if !genie::moving(h) && !rules::plain(hwnd) && !draws_through(hwnd) && may_move() {
                    crate::wobble::held(hwnd);
                }
            }
            // Where it is now, without an animation from where it was.
            EVENT_SYSTEM_MOVESIZEEND => self.place(h),
            EVENT_SYSTEM_FOREGROUND => {
                let old = std::mem::replace(&mut self.front, h);
                self.dress(old);
                self.dress(h);
                self.moved(h);
                if self.ghost.is_some_and(|g| g.0 != h && unsafe { IsWindowVisible(HWND(g.0 as _)) }.as_bool()) {
                    self.calm();
                }
                self.dim.look(self.wish.windows.dim);
                if let (Some(x), Some(t)) = (on_taskbar(), self.windows.get_mut(&h)) {
                    t.button = Some(x);
                }
            }
            _ => {
                self.appear(h);
                self.open(h);
                self.dress(h);
            }
        }
    }

    /// Give one window its border, corners and title bar.
    fn dress(&mut self, h: isize) {
        let hwnd = HWND(h as _);
        if !minimizes(hwnd) {
            return;
        }
        top::follow(hwnd);
        let color = self.color(&self.wish.windows.color);
        let plain = rules::plain(hwnd);
        // Even a game may show that the user keeps it on top.
        let sign = top::on(hwnd) && !rules::of(hwnd).is_some_and(|r| r.plain);
        let w = if plain { config::Windows::default() } else { self.wish.windows.clone() };
        let framed = has_frame(hwnd);
        if framed && !self.wish.looks.on.is_empty() && skins::unknown(hwnd) {
            self.empty.entry(h).or_insert_with(Instant::now);
        }
        let worn = (!plain && framed).then(|| skins::inside(hwnd)).flatten();
        let worn = worn.and_then(|(app, process)| {
            let l = skins::wear(&self.wish.looks, &rules::name(hwnd));
            skins::follow(app, process, l.as_ref());
            Some((app, process, l?))
        });
        if !sign && !changes(&w) && worn.is_none() {
            return self.undo(h);
        }
        // Without a frame there is only something to do when it minimizes.
        if !framed && !w.animate && !self.windows.contains_key(&h) {
            return;
        }
        let front = h == self.front;
        let border = match (w.borders, front) {
            _ if sign => colors::bgr(sign_color(color)),
            (false, _) => DWMWA_COLOR_DEFAULT,
            (true, true) => colors::bgr(color),
            (true, false) => colors::bgr(mix(color, [52, 52, 56], 0.8)),
        };
        let corners = match w.corners {
            Corners::Default => DWMWCP_DEFAULT,
            Corners::Round => DWMWCP_ROUND,
            Corners::Small => DWMWCP_ROUNDSMALL,
            Corners::Square => DWMWCP_DONOTROUND,
        };
        let (title, text) = match w.titles {
            _ if let Some((_, _, l)) = &worn => (if l.1.clear > 0 { DWMWA_COLOR_NONE } else { colors::bgr(skins::ground(&l.0)) }, colors::bgr(l.0.text)),
            Titles::Off => (DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT),
            Titles::Color => (colors::bgr(mix(color, [18, 18, 20], if front { 0.72 } else { 0.86 })), DWMWA_COLOR_DEFAULT),
            Titles::Glass if glass::has_title(hwnd) => (DWMWA_COLOR_NONE, 0xffffff),
            Titles::Glass => (DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT),
        };
        let new = (border, corners.0, title, text);
        let t = self.windows.entry(h).or_insert(Touched {
            clear: 100.0,
            explorer: platform::class_name(hwnd) == "CabinetWClass",
            framed,
            set: (DWMWA_COLOR_DEFAULT, 0, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT),
            ..Default::default()
        });
        t.plain = plain;
        if t.still != w.animate {
            t.still = w.animate;
            t.gone = unsafe { IsIconic(hwnd) }.as_bool();
            let gone = w.motion == config::Flow::Genie && t.gone;
            // Asked first, or it would be left without any animation.
            t.native = draws_through(hwnd) || !obeys(hwnd) || !put(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, (t.still && gone) as u32);
            t.quiet = t.still && gone && !t.native;
            if t.native {
                log::debug!("{} keeps Windows' animations", class_name(hwnd));
            }
            if !t.still {
                genie::forget(hwnd);
            } else if t.quiet {
                genie::ready(hwnd);
            }
        }
        if !t.framed {
            if t.place.is_none() {
                self.place(h);
            }
            return;
        }
        let old = std::mem::replace(&mut t.set, new);
        let want = match &worn {
            // A frame that Windows lends has its own.
            Some((app, _, l)) if app.newer() || *app == skins::App::Tasks => Some(if l.1.clear > 0 { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE }),
            Some(_) => None,
            None => (title == DWMWA_COLOR_NONE).then_some(DWMSBT_TRANSIENTWINDOW),
        };
        let first = worn.is_some() && !t.worn;
        t.worn = worn.is_some();
        behind(hwnd, t, want);
        if let (Some(w), true) = (want, t.worn) {
            put(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, w.0 as u32);
            put(hwnd, DWMWA_CAPTION_COLOR, new.2);
        }
        if first {
            self.empty.insert(h, Instant::now());
        }
        if old.0 != new.0 {
            put(hwnd, DWMWA_BORDER_COLOR, new.0);
        }
        if old.1 != new.1 {
            put(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, new.1 as u32);
        }
        if old.2 != new.2 {
            put(hwnd, DWMWA_CAPTION_COLOR, new.2);
        }
        if old.3 != new.3 {
            put(hwnd, DWMWA_TEXT_COLOR, new.3);
        }
        if self.windows.get(&h).is_some_and(|t| t.place.is_none()) {
            self.place(h);
        }
    }

    /// Remember where a window is; once it minimizes, that is gone.
    fn place(&mut self, h: isize) {
        let hwnd = HWND(h as _);
        if !self.wish.windows.animate || genie::moving(h) {
            return;
        }
        if let (Some(t), Some(r)) = (self.windows.get_mut(&h), genie::place(hwnd)) {
            t.place = Some(r);
        }
    }

    /// The window in use went somewhere, perhaps by being maximized.
    fn moved(&mut self, h: isize) {
        let hwnd = HWND(h as _);
        if genie::moving(h) {
            // Sent there by tiling: the next move begins here.
            if let Some(now) = genie::place(hwnd)
                && genie::was_sent(h, now.all)
                && let Some(t) = self.windows.get_mut(&h)
            {
                t.place = Some(now);
            }
            return;
        }
        let Some(t) = self.windows.get(&h).filter(|_| self.wish.windows.animate) else { return };
        let Some(now) = genie::place(hwnd) else { return };
        // Maximized, restored or snapped: suddenly another size. Whether it is
        // maximized is only known some time after this.
        let far = |old: &Place| {
            let size = |r: RECT| (r.right - r.left, r.bottom - r.top);
            let (a, b) = (size(old.all), size(now.all));
            (a.0 - b.0).abs() + (a.1 - b.1).abs() > 120
        };
        let sent = genie::was_sent(h, now.all);
        if let Some(old) = t.place.filter(far)
            && !sent
            && t.quiet
            && t.framed
            && may_move()
            && !dragged(hwnd)
            && is_app(hwnd)
        {
            genie::play(h, Move::Glide(old), self.wish.windows.speed, self.wish.windows.motion);
        }
        if let Some(t) = self.windows.get_mut(&h) {
            let size = |r: RECT| (r.right - r.left, r.bottom - r.top);
            let same = t.place.is_some_and(|p| p.all == now.all);
            if t.place.is_some_and(|p| size(p.all) != size(now.all)) {
                t.changed = Some(Instant::now());
            }
            t.place = Some(now);
            if !same && self.hovered == h {
                self.unhover();
            }
            if !same && self.ghost.is_some_and(|g| g.0 == h) {
                self.calm();
            }
        }
    }

    /// Have everything ready when the mouse gets to where windows minimize.
    /// Returns when to look at the mouse again, if at all.
    fn hover(&mut self) -> Option<u32> {
        let h = self.front;
        let ours = self.windows.get(&h).filter(|t| self.wish.windows.animate && t.still && !t.native && t.framed);
        let hwnd = HWND(h as _);
        // Just minimized, but the word of it is still to come; its picture has
        // to stay until the animation begins.
        if self.hovered == h && ours.is_some_and(|t| !t.gone) && unsafe { IsIconic(hwnd) }.as_bool() {
            return Some(40);
        }
        // On its way, or back sooner than we are told.
        if ours.is_some_and(|t| t.gone || t.changed.is_some_and(|c| c.elapsed() < Duration::from_millis(350))) {
            self.unhover();
            return Some(120);
        }
        let Some(place) = ours.and_then(|t| t.place).filter(|_| !unsafe { IsIconic(hwnd) }.as_bool()) else {
            self.unhover();
            return None;
        };
        let mouse = platform::cursor()?;
        // A shortcut comes a moment after the key.
        if let Some(k) = self.key {
            if k.elapsed() < KEY {
                if self.hovered != h {
                    self.prepare(h);
                }
                return Some(KEY.saturating_sub(k.elapsed()).as_millis() as u32 + 1);
            }
            self.key = None;
            self.mouse.1 = 0;
        }
        let (was, over, since) = self.mouse;
        let same = (was, over) == (mouse, h);
        if !same {
            // Asked again as long as it moves.
            self.mouse = (mouse, if genie::moving(h) { 0 } else { h }, Instant::now());
            let shut = on_close(hwnd, place.seen, mouse);
            if shut {
                self.haunt(h);
            } else if let Some(other) = self.about_to_close(mouse) {
                self.haunt(other);
            } else {
                self.calm();
            }
            let on = platform::tested() && std::env::var_os("RUSTPAPER_HOVER").is_some() || !shut && (on_minimize(hwnd, place.seen, mouse) || on_taskbar().is_some());
            if !on {
                self.unhover();
            } else if self.hovered != h {
                self.prepare(h);
            }
        }
        // What the window shows may change while the mouse rests there.
        if let Some(g) = self.ghost.filter(|g| same && g.1.elapsed() >= GHOST && since.elapsed() < Duration::from_secs(6)) {
            self.ghost = Some((g.0, g.1 - GHOST));
            self.haunt(g.0);
        }
        // Nobody gets anywhere and clicks sooner than this.
        Some(if !same || since.elapsed() < Duration::from_secs(1) { 40 } else { 120 })
    }

    /// A window that comes back is seen in full before anyone is told. With
    /// the mouse on the taskbar one may be about to, so those that wait there
    /// are invisible until it leaves. Returns when to look again.
    fn veils(&mut self) -> Option<u32> {
        // The dock tells us itself.
        let may = self.wish.windows.animate && self.wish.taskbar.style == Bar::Off;
        let waiting = |t: &&Touched| t.gone && t.quiet;
        if !may || !self.windows.values().any(|t| waiting(&t)) {
            self.veiled = false;
            return None;
        }
        let on = platform::tested() && std::env::var_os("RUSTPAPER_HOVER").is_some() || on_taskbar().is_some();
        if on || self.veiled {
            for h in self.windows.iter().filter(|(_, t)| waiting(t)).map(|(h, _)| HWND(*h as _)) {
                if on { genie::veil(h) } else { genie::unveil(h) }
            }
        }
        self.veiled = on;
        Some(80)
    }

    /// Have a window ready to minimize: Windows' animation is off, and its
    /// picture waits behind it. False if it is not ours to animate.
    fn prepare(&mut self, h: isize) -> bool {
        let hwnd = HWND(h as _);
        let ours = self.windows.get(&h).is_some_and(|t| self.wish.windows.animate && t.still && !t.native && t.framed);
        if !ours || genie::moving(h) || !may_move() || unsafe { IsIconic(hwnd) }.as_bool() {
            return false;
        }
        self.unhover();
        let t = self.windows.get_mut(&h).unwrap();
        // Asked again: what is known may be from before it was moved.
        let Some(place) = genie::place(hwnd) else { return false };
        t.place = Some(place);
        self.hovered = h;
        quiet(hwnd, t, true);
        // Not where the window is round, or lets others through.
        if t.clear >= 100.0 {
            let scale = |v: i32| v * unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96) as i32 / 96;
            let (r, edge) = (place.seen, scale(8));
            let top = if t.glass.is_some() { scale(40) } else { edge };
            let part = RECT { left: r.left + edge, top: r.top + top, right: r.right - edge, bottom: r.bottom - edge };
            if part.right > part.left && part.bottom > part.top {
                genie::wait(Some((hwnd, place, part)));
            }
        }
        true
    }

    fn changed(&mut self, h: isize, gone: bool) {
        if let Some(t) = self.windows.get_mut(&h) {
            (t.gone, t.changed) = (gone, Some(Instant::now()));
        }
    }

    fn unhover(&mut self) {
        let h = std::mem::take(&mut self.hovered);
        if h == 0 {
            return;
        }
        genie::wait(None);
        self.mouse.1 = 0;
        let hwnd = HWND(h as _);
        if let Some(t) = self.windows.get_mut(&h).filter(|_| !unsafe { IsIconic(hwnd) }.as_bool() && !genie::moving(h)) {
            quiet(hwnd, t, false);
        }
    }

    /// Windows moves all windows but those about to minimize, and those that
    /// have to pour out of the taskbar again. Only once an animation is over:
    /// this would cut it off. True if one is still under way.
    fn settle(&mut self) -> bool {
        let pours = self.wish.windows.motion == config::Flow::Genie;
        let mut later = false;
        for (h, t) in &mut self.windows {
            let hwnd = HWND(*h as _);
            let gone = unsafe { IsIconic(hwnd) }.as_bool();
            t.gone = gone;
            if t.quiet != (gone && pours) && *h != self.hovered && !self.ghost.is_some_and(|g| g.0 == *h) && t.still && !t.native {
                if genie::moving(*h) {
                    later = true;
                } else {
                    quiet(hwnd, t, gone && pours);
                }
            }
        }
        later
    }

    /// Where a window is or was, and the point of the taskbar it goes to or
    /// comes from. Nothing if it is not ours to animate.
    fn way(&mut self, h: isize) -> Option<(Place, (i32, i32))> {
        if !self.wish.windows.animate || !may_move() {
            return None;
        }
        // Windows does it, if we did not see it coming.
        let t = self.windows.get_mut(&h).filter(|t| t.quiet)?;
        // One that was minimized all the time was not seen anywhere yet.
        let from = t.place.or_else(|| genie::normal_place(HWND(h as _)))?;
        let r = from.seen;
        let screen = platform::monitor_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        // A game: nothing may touch it.
        if !t.framed && r.left <= screen.left && r.top <= screen.top && r.right >= screen.right && r.bottom >= screen.bottom {
            return None;
        }
        // The dock knows exactly.
        if let Some(to) = dock::spot(h).filter(|p| (screen.left..screen.right).contains(&p.0) && (screen.top..=screen.bottom).contains(&p.1)) {
            return Some((from, to));
        }
        t.button = on_taskbar().or(t.button).filter(|x| (screen.left..screen.right).contains(x));
        // Otherwise about where the icons are.
        let guess = screen.left + (screen.right - screen.left) * if platform::icons_left() { 20 } else { 50 } / 100;
        Some((from, (t.button.unwrap_or(guess), screen.bottom)))
    }

    fn minimize(&mut self, h: isize) {
        if let Some((from, to)) = self.way(h) {
            genie::play(h, Move::Pour(from, to), self.wish.windows.speed, self.wish.windows.motion);
        }
    }

    fn rise(&mut self, h: isize) {
        let rises = self.way(h).is_some_and(|(_, from)| genie::play(h, Move::Rise(from), self.wish.windows.speed, self.wish.windows.motion));
        if !rises && genie::stray(HWND(h as _)) {
            genie::forget(HWND(h as _));
        }
    }

    /// Move windows towards how see-through they should be. True while any does.
    fn fade(&mut self) -> bool {
        let idle = self.wish.windows.fade.clamp(30, 100) as f32;
        let folder = self.wish.windows.explorer.clamp(50, 100) as f32;
        let mut moving = false;
        for (h, t) in &mut self.windows {
            let to = if *h == self.front || t.plain { 100.0 } else { idle }.min(if t.explorer { folder } else { 100.0 });
            if t.clear == to || !t.framed {
                continue;
            }
            // One in the taskbar is kept invisible, and would come back solid.
            let hwnd = HWND(*h as _);
            if unsafe { IsIconic(hwnd) }.as_bool() {
                continue;
            }
            if genie::moving(*h) || genie::stray(hwnd) || crate::wobble::has(hwnd) {
                moving = true;
                continue;
            }
            t.clear += (to - t.clear).clamp(-3.0, 3.0);
            moving |= t.clear != to;
            unsafe { see_through(HWND(*h as _), t) };
        }
        moving
    }

    fn undo_windows(&mut self) {
        for h in self.windows.keys().copied().collect::<Vec<_>>() {
            self.undo(h);
        }
    }

    /// Leave a window as it was before us.
    fn undo(&mut self, h: isize) {
        if let Some(mut t) = self.windows.remove(&h) {
            let hwnd = HWND(h as _);
            if t.set.0 != DWMWA_COLOR_DEFAULT {
                put(hwnd, DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT);
            }
            if t.set.1 != 0 {
                put(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, 0);
            }
            if t.set.2 != DWMWA_COLOR_DEFAULT {
                put(hwnd, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT);
            }
            if t.set.3 != DWMWA_COLOR_DEFAULT {
                put(hwnd, DWMWA_TEXT_COLOR, DWMWA_COLOR_DEFAULT);
            }
            if t.still {
                put(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, 0);
                genie::forget(hwnd);
            }
            behind(hwnd, &mut t, None);
            t.clear = 100.0;
            unsafe { see_through(hwnd, &mut t) };
        }
    }

    fn taskbar(&mut self) {
        let t = &self.wish.taskbar;
        let solid = t.solid && t.style != Bar::Dock && platform::maximized_on_main();
        let off = t.style == Bar::Off;
        let style = if off { "off".to_string() } else { self.style() };
        self.tell(&style);
        let t = &self.wish.taskbar;
        // Behind a bar that is not clear nobody would see it.
        let blur = t.style == Bar::Blur;
        let glass = glass::Wish {
            bar: !off && !solid && (blur || t.style == Bar::Glass),
            color: match t.color.as_str() {
                c if blur && c != "auto" => self.color(c),
                c => mix(self.color(if blur || t.style == Bar::Glass { c } else { "auto" }), [16, 16, 19], 0.6),
            },
            // Windows' own is one flat color as soon as its window is not in use.
            look: match blur {
                true => config::Glass { frost: 70, bend: 0, tint: t.opacity.min(80) },
                false => self.wish.glass.clone(),
            },
        };
        dock::dye(match (t.style, t.color.as_str()) {
            (Bar::Clear, _) => [16, 16, 19],
            (Bar::Tint, c) if c != "auto" => self.color(c),
            _ => glass.color,
        }, solid);
        glass::wish(glass);
    }

    /// Give all taskbars this style. True if they have it.
    fn tell(&mut self, style: &str) -> bool {
        // A new Explorer knows nothing yet, and neither does the taskbar of a
        // new monitor; each listens with a window of its own.
        let known = |style: &str| Some(listeners()).filter(|l| !l.is_empty()).map(|l| format!("{l:?} {style}"));
        let now = known(style);
        if (now.is_some() && now == self.taskbar) || (style == "off" && now.is_none()) {
            return true;
        }
        let explorer = platform::taskbar().map_or(0, |b| process(b.0 as isize));
        if explorer == 0 {
            return false;
        }
        let (whose, tries, next) = self.failed;
        let tries = if whose == explorer { tries } else { 0 };
        if tries >= TRIES || (tries > 0 && Instant::now() < next) {
            return false;
        }
        match tell_taskbar(style) {
            Ok(_) => {
                self.taskbar = known(style);
                self.failed.1 = 0;
                true
            }
            Err(e) => {
                // One that has just started may not have its taskbar yet.
                if tries == 0 || tries + 1 == TRIES {
                    log::warn!("taskbar: {e:#}");
                }
                self.taskbar = None;
                self.failed = (explorer, tries + 1, Instant::now() + Duration::from_secs(1 << tries));
                false
            }
        }
    }

    fn style(&self) -> String {
        // Ours takes its place; Explorer only has to bring its own back
        // should we disappear.
        "gone;#00000000;0;0;48;24;0;".into()
    }

    fn accent(&mut self) -> Result<()> {
        if !self.wish.windows.accent {
            self.accent = None;
            if let Some((start, accent)) = self.before.accent.take() {
                set_accent(start, accent)?;
                self.before.save();
            }
            return Ok(());
        }
        let Some(color) = self.wish.color.filter(|c| self.accent != Some(*c)) else { return Ok(()) };
        if self.before.accent.is_none() {
            self.before.accent = Some(get_accent()?);
            self.before.save();
        }
        self.accent = Some(color);
        // White text sits on it, so not too light.
        let c = 0xff00_0000 | colors::bgr(mix(color, [0, 0, 0], 0.22));
        set_accent(c, c)
    }

    fn lock_screen(&mut self) -> Result<()> {
        let set = |file: &str| -> Result<()> {
            let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(file))?.join()?;
            LockScreen::SetImageFileAsync(&file)?.join()?;
            Ok(())
        };
        if !self.wish.windows.lock {
            self.lock = None;
            if let Some(old) = self.before.lock.take() {
                self.before.save();
                if !old.is_empty() {
                    set(&old)?;
                }
            }
            return Ok(());
        }
        let Some(picture) = self.wish.picture.clone().filter(|p| self.lock.as_ref() != Some(p)) else { return Ok(()) };
        if self.before.lock.is_none() {
            let old = LockScreen::OriginalImageFile().and_then(|u| u.RawUri());
            let old = old.map(|p| local_path(&p.to_string_lossy())).unwrap_or_default();
            // Empty means there is nothing to go back to, as with Spotlight.
            self.before.lock = Some(if std::path::Path::new(&old).is_file() { old } else { String::new() });
            self.before.save();
        }
        self.lock = Some(picture.clone());
        set(&picture.to_string_lossy())
    }
}

/// Whether the user wants Windows to animate anything.
fn may_move() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), Default::default());
    }
    on.as_bool()
}

/// The user holds the window; it already goes where they pull it.
fn dragged(h: HWND) -> bool {
    if platform::held(h) {
        return true;
    }
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut info).is_ok() && info.flags.contains(GUI_INMOVESIZE) }
}

fn process(h: isize) -> u32 {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(HWND(h as _), Some(&mut id)) };
    id
}

/// The path in a `file:///` address, or the text itself.
fn local_path(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file:///") else { return uri.into() };
    let (mut out, mut i, b) = (Vec::new(), 0, rest.as_bytes());
    while i < b.len() {
        let code = rest.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], code) {
            (b'%', Some(c)) => {
                out.push(c);
                i += 3;
            }
            (c, _) => {
                out.push(if c == b'/' { b'\\' } else { c });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const CLEAR: PCWSTR = w!("RustPaperClear");

/// Make windows solid again that one of us left see-through.
fn repair() {
    unsafe extern "system" fn each(hwnd: HWND, _: LPARAM) -> BOOL {
        unsafe {
            if !GetPropW(hwnd, CLEAR).is_invalid() {
                see_through(hwnd, &mut Touched { clear: 100.0, ours: true, ..Default::default() });
            }
        }
        true.into()
    }
    let _ = unsafe { EnumWindows(Some(each), LPARAM(0)) };
}

unsafe fn see_through(hwnd: HWND, t: &mut Touched) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let layered = ex as u32 & WS_EX_LAYERED.0 != 0;
        if t.clear >= 100.0 {
            if t.ours && layered {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
                let _ = RemovePropW(hwnd, CLEAR);
            }
            t.ours = false;
            return;
        }
        // Windows that already do this by themselves are left alone.
        if layered && !t.ours {
            return;
        }
        if !layered {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            // Should we not get to put it back, the next one of us does.
            let _ = SetPropW(hwnd, CLEAR, Some(HANDLE(1 as _)));
            t.ours = true;
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), (t.clear * 2.55) as u8, LWA_ALPHA);
    }
}

/// Our library inside Explorer; the number is its version.
const BAR: PCWSTR = w!("RustPaperTaskbar27");

/// One for every thread of Explorer that draws a taskbar.
fn listeners() -> Vec<isize> {
    let (mut all, mut last) = (Vec::new(), None);
    while let Ok(w) = unsafe { FindWindowExW(Some(HWND_MESSAGE), last, BAR, None) } {
        all.push(w.0 as isize);
        last = Some(w);
    }
    all
}

/// Sharp icons it asked for are there.
pub fn icons_made() {
    for w in listeners() {
        let _ = unsafe { PostMessageW(Some(HWND(w as _)), WM_APP + 4, WPARAM(0), LPARAM(0)) };
    }
}

/// Where it listens.
fn taskbar_window() -> Option<HWND> {
    unsafe { FindWindowExW(Some(HWND_MESSAGE), None, BAR, None).ok() }
}

fn tell_taskbar(style: &str) -> Result<usize> {
    if taskbar_window().is_none() {
        if style == "off" {
            return Ok(0);
        }
        enter_explorer()?;
    }
    let all = listeners();
    let mut changed = 0;
    unsafe {
        let me = FindWindowW(crate::ui::CONTROL_CLASS, None).unwrap_or_default();
        for w in all.iter().map(|w| HWND(*w as _)) {
            let d = COPYDATASTRUCT { dwData: 0, cbData: style.len() as u32, lpData: style.as_ptr() as _ };
            let data = LPARAM(&d as *const _ as isize);
            SendMessageTimeoutW(w, WM_COPYDATA, WPARAM(me.0 as usize), data, SMTO_ABORTIFHUNG, 1000, None);
            // It puts the style on right after it got it.
            let ask = |m| {
                let mut answer = 0;
                SendMessageTimeoutW(w, m, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, Some(&mut answer));
                answer
            };
            std::thread::sleep(Duration::from_millis(30));
            changed += ask(WM_APP + 1);
            let refused = ask(WM_APP + 2);
            if refused != 0 {
                log::warn!("taskbar: step {} was refused with {:#010x}", refused >> 32, refused as u32);
            }
        }
    }
    log::debug!("taskbar: {style}, {changed} properties");
    ensure!(!all.is_empty(), "the taskbar did not answer");
    Ok(changed)
}

/// Get our library loaded into Explorer's taskbar thread.
/// Our library for Explorer, where Explorer may load it from.
pub fn library() -> Result<std::path::PathBuf> {
    let from = std::env::current_exe()?.with_file_name("rustpaper_taskbar.dll");
    let bytes = std::fs::read(&from).with_context(|| format!("{} is missing", from.display()))?;
    // Explorer keeps the file open, so it uses a copy: updates stay possible.
    let mark = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
    let dir = crate::admin::code_dir()?;
    std::fs::create_dir_all(&dir)?;
    let copy = dir.join(format!("taskbar-{mark:016x}.dll"));
    if std::fs::metadata(&copy).map_or(true, |m| m.len() != bytes.len() as u64) {
        std::fs::write(&copy, bytes)?;
    }
    Ok(copy)
}

fn enter_explorer() -> Result<()> {
    unsafe {
        let bar = platform::taskbar().context("there is no taskbar")?;
        let content = FindWindowExW(Some(bar), None, w!("Windows.UI.Composition.DesktopWindowContentBridge"), None);
        ensure!(content.is_ok(), "only the Windows 11 taskbar can be changed");
        let copy = library()?;
        let library = LoadLibraryW(&HSTRING::from(copy.as_os_str()))?;
        let result = (|| {
            let enter = GetProcAddress(library, s!("enter")).context("a damaged library")?;
            let enter: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(enter);
            let thread = GetWindowThreadProcessId(bar, None);
            let hook = SetWindowsHookExW(WH_CALLWNDPROC, Some(enter), Some(library.into()), thread)?;
            let message = RegisterWindowMessageW(w!("RustPaperTaskbarEnter27"));
            SendMessageTimeoutW(bar, message, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, None);
            let _ = UnhookWindowsHookEx(hook);
            for _ in 0..100 {
                if taskbar_window().is_some() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            bail!("this version of Windows did not let RustPaper in")
        })();
        let _ = FreeLibrary(library);
        result
    }
}

#[repr(C)]
#[derive(Default)]
struct Preference {
    start: u32,
    accent: u32,
}

/// Windows' own function behind the color page of its settings; it has no name.
fn uxtheme(number: usize) -> Result<unsafe extern "system" fn(*mut Preference, BOOL) -> i32> {
    unsafe {
        let m = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let f = GetProcAddress(m, PCSTR(number as *const u8)).context("this Windows has no way to set its color")?;
        Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(*mut Preference, BOOL) -> i32>(f))
    }
}

fn get_accent() -> Result<(u32, u32)> {
    let mut p = Preference::default();
    let r = unsafe { uxtheme(120)?(&mut p, false.into()) };
    ensure!(r >= 0, "error {r:#x}");
    Ok((p.start, p.accent))
}

fn set_accent(start: u32, accent: u32) -> Result<()> {
    let r = unsafe { uxtheme(122)?(&mut Preference { start, accent }, true.into()) };
    ensure!(r >= 0, "error {r:#x}");
    Ok(())
}

#[cfg(test)]
mod tests {
    /// What it takes to be told of 500 moves of the mouse a second, woken by
    /// each or after a nap.
    #[test]
    #[ignore]
    fn cost_of_being_told() {
        use std::sync::atomic::AtomicU32;
        static TOLD: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn told(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
            TOLD.fetch_add(1, SeqCst);
        }
        windows_core::link!("kernel32.dll" "system" fn QueryThreadCycleTime(thread: windows::Win32::Foundation::HANDLE, cycles: *mut u64) -> BOOL);
        let cycles = || {
            let mut c = 0;
            let _ = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
            c as f64
        };
        let e = EVENT_OBJECT_LOCATIONCHANGE;
        // How many cycles are a millisecond.
        let (t, c) = (Instant::now(), cycles());
        while t.elapsed() < Duration::from_millis(200) {}
        let per_ms = (cycles() - c) / 200.0;
        let mine = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None) }.unwrap().0 as isize;
        std::thread::spawn(move || {
            loop {
                unsafe { windows::Win32::UI::Accessibility::NotifyWinEvent(e, HWND(mine as _), OBJID_CURSOR.0, 0) };
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(2) {
                    std::thread::yield_now();
                }
            }
        });
        let _hook = unsafe { SetWinEventHook(e, e, None, Some(told), std::process::id(), 0, WINEVENT_OUTOFCONTEXT) };
        for ms in [0, 8, 15, 0, 8, 15] {
            TOLD.store(0, SeqCst);
            let (began, before, mut msg, mut looks) = (Instant::now(), cycles(), MSG::default(), 0);
            while began.elapsed() < Duration::from_secs(4) {
                platform::rest(50);
                if ms > 0 {
                    platform::nap(ms);
                }
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {}
                looks += 1;
            }
            println!("nap of {ms}: {:.2} ms of a core per second, told {} a second, {} looks", (cycles() - before) / per_ms / 4.0, TOLD.load(SeqCst) / 4, looks / 4);
        }
    }

    /// What is asked again and again while the mouse moves.
    #[test]
    #[ignore]
    fn cost_of_hovering() {
        let time = |name: &str, f: &dyn Fn()| {
            let began = Instant::now();
            for _ in 0..200 {
                f();
            }
            println!("{name}: {:.0} us", began.elapsed().as_secs_f64() / 200.0 * 1e6);
        };
        let front = platform::front();
        time("cursor", &|| { let _ = platform::cursor(); });
        time("front", &|| { let _ = platform::front(); });
        time("under the mouse", &|| { let (x, y) = platform::cursor().unwrap(); unsafe { let _ = WindowFromPoint(POINT { x, y }); } });
        time("on the taskbar", &|| { let _ = on_taskbar(); });
        let all: Vec<isize> = crate::switcher::shown().iter().map(|h| h.0 as isize).collect();
        println!("{} windows", all.len());
        time("any cross", &|| { any_cross(all.iter().copied(), platform::cursor().unwrap()); });
        time("place", &|| { let _ = genie::place(front); });
        time("is an app", &|| { let _ = is_app(front); });
        time("minimize button", &|| { let p = genie::place(front).unwrap(); let _ = on_minimize(front, p.seen, platform::cursor().unwrap()); });
        time("has a title", &|| { let _ = glass::has_title(front); });
        time("class", &|| { let _ = class_name(front); });
        time("rules", &|| { let _ = rules::plain(front); });
    }

    use super::*;

    /// Only looks; `cargo test accent_reads -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn accent_reads() {
        let (start, accent) = get_accent().unwrap();
        println!("start {start:08x} accent {accent:08x}");
    }

    /// Changes the real taskbar until the next call: `RP_BAR='blur;#80102030;0;0' ...`
    #[test]
    #[ignore]
    fn dress_the_taskbar() {
        let start = Instant::now();
        let r = tell_taskbar(&std::env::var("RP_BAR").unwrap());
        let ask = |m| unsafe { SendMessageW(taskbar_window().unwrap_or_default(), m, None, None).0 };
        println!("refused {:#x}", ask(WM_APP + 2));
        println!("{r:?} in {:?}", start.elapsed());
    }

    #[test]
    fn the_sign_differs_from_other_borders() {
        assert_eq!(sign_color([221, 122, 80]), [84, 190, 255]);
        assert_eq!(sign_color([60, 120, 240]), [255, 184, 56]);
    }

    #[test]
    fn mixes_colors() {
        assert_eq!(mix([0, 100, 200], [100, 0, 200], 0.5), [50, 50, 200]);
    }

    #[test]
    fn reads_file_addresses() {
        assert_eq!(local_path("file:///C:/My%20Pictures/a.jpg"), r"C:\My Pictures\a.jpg");
        assert_eq!(local_path(r"C:\100%.jpg"), r"C:\100%.jpg");
    }
}
