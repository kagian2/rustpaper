//! Hold a key and pull a window by any part of it, or change its size with
//! the right button.
//!
//! Windows asks here about every movement of the mouse, which costs a little
//! each time. So the hook is only there while the key is down, and never
//! while a game has the screen.

use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering::SeqCst},
    },
    thread::Thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::Threading::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{
    config::{self, Hold},
    genie,
    geom::{Rect, visible_fraction},
    platform::{self, Stir, class_name},
    rules, switcher, tap, tile,
};

/// The key that is held for it, as `VIRTUAL_KEY`, or 0.
static KEY: AtomicU8 = AtomicU8::new(0);
/// A window is being pulled.
static BUSY: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static SIZING: AtomicBool = AtomicBool::new(false);
static WORKER: OnceLock<Thread> = OnceLock::new();
static BEGAN: Mutex<Option<(i32, i32)>> = Mutex::new(None);

/// Edges hold on to windows.
static SNAP: AtomicBool = AtomicBool::new(false);

pub fn configure(c: &config::Grab) {
    SNAP.store(c.snap, SeqCst);
    let key = match c.hold {
        Hold::Off => VIRTUAL_KEY(0),
        Hold::Alt => VK_MENU,
        Hold::Ctrl => VK_CONTROL,
        Hold::Shift => VK_SHIFT,
        Hold::Win => VK_LWIN,
    };
    KEY.store(key.0 as u8, SeqCst);
    if key.0 != 0 && WORKER.get().is_none() {
        let _ = WORKER.set(crate::load::spawn(work).thread().clone());
    }
}

pub fn on() -> bool {
    KEY.load(SeqCst) != 0
}

/// Whether this is the key to hold.
pub fn is_key(vk: VIRTUAL_KEY) -> bool {
    match VIRTUAL_KEY(KEY.load(SeqCst) as u16) {
        VK_MENU => matches!(vk, VK_LMENU | VK_RMENU),
        VK_CONTROL => matches!(vk, VK_LCONTROL | VK_RCONTROL),
        VK_SHIFT => matches!(vk, VK_LSHIFT | VK_RSHIFT),
        VK_LWIN => vk == VK_LWIN,
        _ => false,
    }
}

fn key_held() -> bool {
    let key = KEY.load(SeqCst);
    key != 0 && unsafe { GetAsyncKeyState(key as i32) } < 0
}

/// Whether a window was pulled since this was last asked.
pub fn pulled_once() -> bool {
    PULLED.swap(false, SeqCst)
}

static PULLED: AtomicBool = AtomicBool::new(false);
/// The key went down and not up again. Windows itself only knows after all
/// who listen were asked.
static DOWN: AtomicBool = AtomicBool::new(false);

pub fn key(down: bool) {
    DOWN.store(down, SeqCst);
}

/// The hook is needed as long as this says so.
pub fn wanted() -> bool {
    BUSY.load(SeqCst) || DOWN.load(SeqCst)
}

/// The window there, if it is one that may be moved.
fn window_at(p: POINT) -> Option<HWND> {
    unsafe {
        let h = GetAncestor(WindowFromPoint(p), GA_ROOT);
        let mut process = 0;
        GetWindowThreadProcessId(h, Some(&mut process));
        let style = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32);
        let system = matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
        // Menus and tips have no title. Our own settings may be moved too.
        let ours = !h.is_invalid() && !system && style.contains(WS_CAPTION) && !style.contains(WS_CHILD);
        // A click in a game is for the game.
        (ours && !rules::plain(h)).then_some(h)
    }
}

pub unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            // It was let go where nobody told us, like on the lock screen.
            if !key_held() && DOWN.swap(false, SeqCst) {
                tap::busy();
            }
            match wp.0 as u32 {
                WM_LBUTTONDOWN | WM_RBUTTONDOWN if !BUSY.load(SeqCst) && key_held() => {
                    let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
                    if let Some(h) = window_at(info.pt) {
                        *BEGAN.lock().unwrap() = Some((info.pt.x, info.pt.y));
                        WINDOW.store(h.0 as isize, SeqCst);
                        SIZING.store(wp.0 as u32 == WM_RBUTTONDOWN, SeqCst);
                        BUSY.store(true, SeqCst);
                        PULLED.store(true, SeqCst);
                        if let Some(w) = WORKER.get() {
                            w.unpark();
                        }
                        tap::busy();
                        return LRESULT(1);
                    }
                }
                WM_LBUTTONUP | WM_RBUTTONUP if BUSY.load(SeqCst) && SIZING.load(SeqCst) == (wp.0 as u32 == WM_RBUTTONUP) => {
                    BUSY.store(false, SeqCst);
                    tap::busy();
                    return LRESULT(1);
                }
                // The other button means nothing meanwhile.
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP if BUSY.load(SeqCst) => return LRESULT(1),
                _ => {}
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

fn work() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    loop {
        std::thread::park();
        if !BUSY.load(SeqCst) {
            continue;
        }
        let Some(from) = BEGAN.lock().unwrap().take() else { continue };
        let h = HWND(WINDOW.load(SeqCst) as _);
        // Until it is clear that this is more than a click.
        pull(h, from, SIZING.load(SeqCst));
        platform::hold(None);
        BUSY.store(false, SeqCst);
    }
}

/// Which edges move: those of the corner the mouse is nearest to. -1 is left
/// or top, 1 is right or bottom, 0 none, near the middle of the other two.
fn edges(r: RECT, (x, y): (i32, i32)) -> (i32, i32) {
    let third = |at: i32, from: i32, to: i32| match (at - from) * 3 / (to - from).max(1) {
        i32::MIN..=0 => -1,
        1 => 0,
        _ => 1,
    };
    let (a, b) = (third(x, r.left, r.right), third(y, r.top, r.bottom));
    if (a, b) == (0, 0) {
        return (if 2 * x < r.left + r.right { -1 } else { 1 }, if 2 * y < r.top + r.bottom { -1 } else { 1 });
    }
    (a, b)
}

/// The window's place once the mouse has gone that far.
fn pulled(r: RECT, edges: Option<(i32, i32)>, (dx, dy): (i32, i32), least: (i32, i32)) -> RECT {
    let Some((ex, ey)) = edges else {
        return RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
    };
    let mut n = r;
    match ex {
        -1 => n.left = (r.left + dx).min(r.right - least.0),
        1 => n.right = (r.right + dx).max(r.left + least.0),
        _ => {}
    }
    match ey {
        -1 => n.top = (r.top + dy).min(r.bottom - least.1),
        1 => n.bottom = (r.bottom + dy).max(r.top + least.1),
        _ => {}
    }
    n
}

/// Lines that hold on to an edge which comes near.
#[derive(Default)]
struct Lines {
    /// Where one is, and from where to where along it.
    left: Vec<(i32, i32, i32)>,
    right: Vec<(i32, i32, i32)>,
    top: Vec<(i32, i32, i32)>,
    bottom: Vec<(i32, i32, i32)>,
}

impl Lines {
    /// Those of monitors and of other windows, the ones in front first.
    fn new(rooms: &[Rect], windows: &[Rect]) -> Self {
        let mut l = Self::default();
        for r in rooms {
            l.left.push((r.l, r.t, r.b));
            l.right.push((r.r, r.t, r.b));
            l.top.push((r.t, r.l, r.r));
            l.bottom.push((r.b, r.l, r.r));
        }
        for (i, r) in windows.iter().enumerate() {
            // Nobody understands why a window sticks to one that is hidden.
            if visible_fraction(*r, &windows[..i]) < 0.15 {
                continue;
            }
            // Side by side, or in line with it.
            for x in [r.l, r.r] {
                l.left.push((x, r.t, r.b));
                l.right.push((x, r.t, r.b));
            }
            for y in [r.t, r.b] {
                l.top.push((y, r.l, r.r));
                l.bottom.push((y, r.l, r.r));
            }
        }
        l
    }

    /// How far to move an edge so that it lies on the nearest line, if one is
    /// within reach.
    fn near(all: &[(i32, i32, i32)], at: i32, (a, b): (i32, i32), reach: i32) -> Option<i32> {
        let along = all.iter().filter(|l| l.1 < b + reach && l.2 > a - reach);
        along.map(|l| l.0 - at).filter(|d| d.abs() <= reach).min_by_key(|d| d.abs())
    }

    /// How far to the side and down a window, as one sees it, has to go. Of
    /// one that changes its size only `edges` do.
    fn pull(&self, r: Rect, edges: Option<(i32, i32)>, reach: i32) -> (i32, i32) {
        let (across, down) = ((r.l, r.r), (r.t, r.b));
        let pick = |a: Option<i32>, b: Option<i32>, which: Option<i32>| match which {
            Some(-1) => a,
            Some(1) => b,
            Some(_) => None,
            None => a.into_iter().chain(b).min_by_key(|d| d.abs()),
        };
        let x = pick(Self::near(&self.left, r.l, down, reach), Self::near(&self.right, r.r, down, reach), edges.map(|e| e.0));
        let y = pick(Self::near(&self.top, r.t, across, reach), Self::near(&self.bottom, r.b, across, reach), edges.map(|e| e.1));
        (x.unwrap_or(0), y.unwrap_or(0))
    }
}

/// What may hold on to this window now.
fn lines(h: HWND) -> Lines {
    // One that is arranged goes to its place anyway.
    if !SNAP.load(SeqCst) || tile::holds(h) {
        return Lines::default();
    }
    let rooms: Vec<Rect> = platform::monitors()
        .iter()
        .map(|m| {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let at = POINT { x: (m.rect.l + m.rect.r) / 2, y: (m.rect.t + m.rect.b) / 2 };
            let _ = unsafe { GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info) };
            info.rcWork.into()
        })
        .collect();
    let windows: Vec<Rect> = switcher::shown().into_iter().filter(|w| *w != h).filter_map(|w| Some(genie::place(w)?.seen.into())).collect();
    Lines::new(&rooms, &windows)
}

/// How near an edge has to come, in pixels of the monitor there.
fn reach((x, y): (i32, i32)) -> i32 {
    let (mut dpi, mut same) = (96, 96);
    unsafe {
        let m = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(m, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
    }
    10 * dpi.max(96) as i32 / 96
}

/// Held meanwhile, nothing holds on to the window.
fn free() -> bool {
    let other = if VIRTUAL_KEY(KEY.load(SeqCst) as u16) == VK_SHIFT { VK_CONTROL } else { VK_SHIFT };
    unsafe { GetAsyncKeyState(other.0 as i32) < 0 }
}

/// The part of a window around what one sees of it: left, top, right, bottom.
fn border(h: HWND) -> [i32; 4] {
    genie::place(h).map_or([0; 4], |p| {
        [p.seen.left - p.all.left, p.seen.top - p.all.top, p.all.right - p.seen.right, p.all.bottom - p.seen.bottom].map(|v| v.clamp(0, 40))
    })
}

/// The same place, or one nearby where an edge lies on a line.
fn snapped(to: RECT, edges: Option<(i32, i32)>, [l, t, r, b]: [i32; 4], lines: &Lines, reach: i32) -> RECT {
    let (dx, dy) = lines.pull(Rect::new(to.left + l, to.top + t, to.right - r, to.bottom - b), edges, reach);
    let mut n = to;
    if edges.is_none_or(|e| e.0 == -1) { n.left += dx }
    if edges.is_none_or(|e| e.0 == 1) { n.right += dx }
    if edges.is_none_or(|e| e.1 == -1) { n.top += dy }
    if edges.is_none_or(|e| e.1 == 1) { n.bottom += dy }
    n
}

fn pull(h: HWND, from: (i32, i32), sizing: bool) {
    let mut r = RECT::default();
    unsafe {
        if GetWindowRect(h, &mut r).is_err() {
            return;
        }
        if !cfg!(test) {
            tap::activate(h);
        }
        // It may still be on its way somewhere.
        let zoomed = IsZoomed(h).as_bool();
        if zoomed && sizing {
            return;
        }
        // Wait for a real movement: a click should not take a window apart.
        while platform::cursor().is_none_or(|c| (c.0 - from.0).abs() + (c.1 - from.1).abs() < 5) {
            if !BUSY.load(SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        platform::hold(Some(h));
        platform::stirred(Stir::Held);
        tile::tell(tile::Word::Held(h.0 as isize));
        if zoomed {
            r = restore(h, r, from).unwrap_or(r);
        }
        let which = sizing.then(|| edges(r, from));
        let (mut asked, mut when) = (r, Instant::now());
        let lines = lines(h);
        // It is another one on a monitor with another scale.
        if !sizing {
            crate::wobble::held(h);
        }
        let (mut edge, mut large) = (border(h), (r.right - r.left, r.bottom - r.top));
        while BUSY.load(SeqCst) && IsWindow(Some(h)).as_bool() {
            if let Some((x, y)) = platform::cursor() {
                let mut to = pulled(r, which, (x - from.0, y - from.1), (220, 120));
                let mut now = RECT::default();
                let _ = GetWindowRect(h, &mut now);
                if !lines.left.is_empty() && !free() {
                    let size = (now.right - now.left, now.bottom - now.top);
                    if !sizing && size != large {
                        (edge, large) = (border(h), size);
                    }
                    // Moved, it is as large as it is there.
                    let whole = if sizing { to } else { RECT { right: to.left + size.0, bottom: to.top + size.1, ..to } };
                    let near = snapped(whole, which, edge, &lines, reach((x, y)));
                    to = if sizing { near } else { RECT { left: near.left, top: near.top, right: near.left + to.right - to.left, bottom: near.top + to.bottom - to.top } };
                }
                // A program that is slow to draw gets the next place when it
                // is done with this one, or it would lag further and further.
                let ready = !sizing || now == asked || when.elapsed() > Duration::from_millis(60);
                if to != asked && ready {
                    let still = if sizing { SET_WINDOW_POS_FLAGS(0) } else { SWP_NOSIZE };
                    if SetWindowPos(h, None, to.left, to.top, to.right - to.left, to.bottom - to.top, genie::QUIET | still).is_err() {
                        break;
                    }
                    (asked, when) = (to, Instant::now());
                }
            }
            if DwmFlush().is_err() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // The last movement may still be on its way to the program.
        let until = Instant::now() + Duration::from_millis(80);
        let mut now = RECT::default();
        while GetWindowRect(h, &mut now).is_ok() && now != asked && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        platform::hold(None);
        platform::stirred(Stir::LetGo);
        tile::tell(tile::Word::LetGo(h.0 as isize));
    }
}

/// Take a window out of its maximized state, so that the mouse stays on the
/// same part of it. Its new place.
unsafe fn restore(h: HWND, full: RECT, (x, y): (i32, i32)) -> Option<RECT> {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe {
        GetWindowPlacement(h, &mut p).ok()?;
        let n = p.rcNormalPosition;
        let (w, t) = (n.right - n.left, n.bottom - n.top);
        let part = (x - full.left) as f32 / (full.right - full.left).max(1) as f32;
        let down = (y - full.top) as f32 / (full.bottom - full.top).max(1) as f32;
        let (l, top) = (x - (w as f32 * part) as i32, y - (t as f32 * down) as i32);
        // It counts from the corner of the work area of its monitor.
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info);
        let (ox, oy) = (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top);
        let to = RECT { left: l, top, right: l + w, bottom: top + t };
        p.rcNormalPosition = RECT { left: to.left - ox, top: to.top - oy, right: to.right - ox, bottom: to.bottom - oy };
        p.showCmd = SW_SHOWNORMAL.0 as u32;
        SetWindowPlacement(h, &p).ok()?;
        Some(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: RECT = RECT { left: 100, top: 100, right: 400, bottom: 400 };

    /// Pulls a window on the second monitor about, as a hand would.
    #[test]
    #[ignore]
    fn follows_the_hand() {
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let m = platform::monitors().into_iter().find(|m| !m.primary).expect("a second monitor").rect;
            let (send, made) = std::sync::mpsc::channel();
            crate::load::spawn(move || {
                let h = CreateWindowExW(WS_EX_NOACTIVATE, windows_core::w!("STATIC"), windows_core::w!("RP pulled"), WS_OVERLAPPEDWINDOW, m.l + 300, m.t + 300, 800, 500, None, None, None, None).unwrap();
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                send.send(h.0 as isize).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    DispatchMessageW(&msg);
                }
            });
            let h = HWND(made.recv().unwrap() as _);
            std::thread::sleep(Duration::from_millis(200));
            let place = || {
                let mut r = RECT::default();
                GetWindowRect(h, &mut r).unwrap();
                r
            };
            let drag = |from: (i32, i32), by: (i32, i32), sizing: bool| {
                BUSY.store(true, SeqCst);
                *platform::MOUSE.lock().unwrap() = Some(from);
                let hand = crate::load::spawn(move || {
                    let mut worst = 0;
                    for i in 1..=60 {
                        let at = (from.0 + by.0 * i / 60, from.1 + by.1 * i / 60);
                        *platform::MOUSE.lock().unwrap() = Some(at);
                        std::thread::sleep(Duration::from_millis(8));
                        if !sizing && i > 10 {
                            let mut r = RECT::default();
                            let _ = GetWindowRect(HWND(WINDOW.load(SeqCst) as _), &mut r);
                            worst = worst.max((r.left + 100 - at.0).abs());
                        }
                    }
                    BUSY.store(false, SeqCst);
                    worst
                });
                WINDOW.store(h.0 as isize, SeqCst);
                pull(h, from, sizing);
                hand.join().unwrap()
            };
            let a = place();
            println!("at most {} pixels behind the hand", drag((a.left + 100, a.top + 200), (600, 240), false));
            let b = place();
            assert_eq!((b.left - a.left, b.top - a.top, b.right - b.left), (600, 240, a.right - a.left));
            drag((b.right - 10, b.bottom - 10), (200, 120), true);
            let c = place();
            assert_eq!((c.left, c.top, c.right - b.right, c.bottom - b.bottom), (b.left, b.top, 200, 120));
            // Out of being maximized, with the hand on the same part of it.
            let _ = ShowWindow(h, SW_SHOWMAXIMIZED);
            std::thread::sleep(Duration::from_millis(400));
            drag((m.l + m.w() / 2, m.t + 300), (100, 100), false);
            let d = place();
            assert!(!IsZoomed(h).as_bool() && (d.right - d.left) - (c.right - c.left) == 0, "{d:?}");
            assert!((d.left..d.right).contains(&(m.l + m.w() / 2 + 100)) && (d.top..d.bottom).contains(&(m.t + 400)), "{d:?}");
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            *platform::MOUSE.lock().unwrap() = None;
        }
    }

    #[test]
    fn the_nearest_edges_move() {
        assert_eq!(edges(R, (110, 390)), (-1, 1));
        assert_eq!(edges(R, (250, 110)), (0, -1));
        assert_eq!(edges(R, (260, 240)), (1, -1), "the middle takes a corner");
    }

    #[test]
    fn edges_hold_on() {
        let room = Rect::new(0, 0, 1000, 600);
        let l = Lines::new(&[room], &[Rect::new(600, 100, 900, 500), Rect::new(610, 110, 890, 490)]);
        let at = |l: i32, t: i32| RECT { left: l, top: t, right: l + 300, bottom: t + 200 };
        let none = [0; 4];
        assert_eq!(snapped(at(7, 250), None, none, &l, 10), at(0, 250), "the edge of the screen");
        assert_eq!(snapped(at(294, 394), None, none, &l, 10), at(300, 400), "beside the window, and at the bottom");
        assert_eq!(snapped(at(200, 250), None, none, &l, 10), at(200, 250), "too far away");
        // The second window is hidden behind the first.
        assert_eq!(snapped(at(312, 250), None, none, &l, 10), at(312, 250));
        // Only the edge that is pulled moves, and what one sees of it counts.
        let r = snapped(at(300, 250), Some((1, 0)), [8, 0, 8, 8], &l, 10);
        assert_eq!(r, RECT { right: 608, ..at(300, 250) });
        assert_eq!(snapped(at(5, 5), None, none, &Lines::default(), 10), at(5, 5));
    }

    #[test]
    fn moves_and_sizes() {
        assert_eq!(pulled(R, None, (5, -7), (10, 10)), RECT { left: 105, top: 93, right: 405, bottom: 393 });
        assert_eq!(pulled(R, Some((-1, 0)), (50, 50), (10, 10)), RECT { left: 150, ..R });
        assert_eq!(pulled(R, Some((1, 1)), (-900, 20), (200, 100)), RECT { right: 300, bottom: 420, ..R }, "it stays large enough to see");
    }
}
