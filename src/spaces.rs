//! Workspaces: each monitor has several sets of windows, and shows one of them.
//!
//! The windows of the others are cloaked, which is what Windows itself does
//! with those on another virtual desktop: they go on as before, but nobody sees
//! them. That one is away is written on the window itself, so it can be brought
//! back even when RustPaper crashed meanwhile.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::c_void,
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{Com::*, Threading::*},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, w};

use crate::{
    config, float,
    genie::{self, Slide},
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform, rules, scratch, start, switcher, tap, theme, tile,
};

/// What a shortcut asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hop {
    /// Show this one.
    Go(u32),
    /// Put the window in use there, and stay.
    Send(u32),
    /// The one after this or before it, perhaps together with that window.
    Step { back: bool, along: bool },
}

impl Hop {
    /// For the helper; a number never changes its meaning.
    pub fn number(self) -> usize {
        match self {
            Hop::Go(n) => n as usize,
            Hop::Send(n) => 10 + n as usize,
            Hop::Step { back, along } => 20 + back as usize * 2 + along as usize,
        }
    }

    pub fn from(n: usize) -> Option<Self> {
        Some(match n {
            1..=9 => Hop::Go(n as u32),
            11..=19 => Hop::Send(n as u32 - 10),
            20..24 => Hop::Step { back: n & 2 != 0, along: n & 1 != 0 },
            _ => return None,
        })
    }

    /// Together with the Windows key.
    pub fn keys(vk: u16, shift: bool, ctrl: bool, alt: bool) -> Option<Self> {
        match (vk, ctrl, alt) {
            (0x31..=0x39, false, false) => {
                let n = vk as u32 - 0x30;
                // The helper does not know how many there are.
                (n <= COUNT.load(SeqCst)).then_some(if shift { Hop::Send(n) } else { Hop::Go(n) })
            }
            (0x25 | 0x27, true, false) => Some(Hop::Step { back: vk == 0x25, along: shift }),
            _ => None,
        }
    }
}

/// From the command line.
pub fn parse(words: &[&str]) -> Option<Hop> {
    let (first, along) = match *words {
        [f] => (f, false),
        [f, "move"] => (f, true),
        _ => return None,
    };
    match first {
        "next" => Some(Hop::Step { back: false, along }),
        "previous" => Some(Hop::Step { back: true, along }),
        n => n.parse().ok().filter(|n| (1..=9).contains(n)).map(|n| if along { Hop::Send(n) } else { Hop::Go(n) }),
    }
}

static WISH: Mutex<Option<(config::Spaces, u32)>> = Mutex::new(None);
static ON: AtomicBool = AtomicBool::new(false);
static COUNT: AtomicU32 = AtomicU32::new(9);
static THREAD: AtomicU32 = AtomicU32::new(0);
static HOPS: Mutex<VecDeque<Hop>> = Mutex::new(VecDeque::new());
/// Windows of workspaces that are not in sight.
static AWAY: Mutex<Option<HashSet<isize>>> = Mutex::new(None);
/// Which one each monitor shows, if it is not the first.
static NOW: Mutex<BTreeMap<String, u32>> = Mutex::new(BTreeMap::new());
/// Nothing is away.
static DONE: AtomicBool = AtomicBool::new(true);

/// On a window that is away: how it was made so.
const MARK: PCWSTR = w!("RustPaperSpace");
const CLOAKED: isize = 1;
const HIDDEN: isize = 2;

/// `speed` is that of all animations, in percent.
pub fn configure(c: &config::Spaces, speed: u32) {
    static START: Once = Once::new();
    static LOOK: Once = Once::new();
    let mut left = false;
    // Whatever an earlier RustPaper left behind.
    LOOK.call_once(|| left = !marked().is_empty());
    COUNT.store(c.count.clamp(2, 9), SeqCst);
    ON.store(c.on, SeqCst);
    *WISH.lock().unwrap() = Some((config::Spaces { count: c.count.clamp(2, 9), ..c.clone() }, speed));
    if c.on || left {
        START.call_once(|| drop(crate::load::spawn(run)));
    }
    wake();
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

/// Whether a window is on a workspace that is not in sight.
pub fn away(h: HWND) -> bool {
    AWAY.lock().unwrap().as_ref().is_some_and(|a| a.contains(&(h.0 as isize)))
}

fn now(monitor: &str) -> u32 {
    NOW.lock().unwrap().get(monitor).copied().unwrap_or(1)
}

/// Tells the workspaces of a monitor apart. The first has nothing special.
pub fn mark(monitor: &str) -> u128 {
    (now(monitor) as u128 - 1) << 120
}

pub fn hop(h: Hop) {
    if on() {
        HOPS.lock().unwrap().push_back(h);
        wake();
    }
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// Everything is in sight again. RustPaper ends.
pub fn leave() {
    ON.store(false, SeqCst);
    wake();
    let until = Instant::now() + Duration::from_millis(1000);
    while !DONE.load(SeqCst) && THREAD.load(SeqCst) != 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// All windows with our mark.
fn marked() -> Vec<isize> {
    every().into_iter().filter(|h| !unsafe { GetPropW(*h, MARK) }.is_invalid()).map(|h| h.0 as isize).collect()
}

/// Every window there is, from front to back.
fn every() -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        unsafe { (*(out.0 as *mut Vec<HWND>)).push(h) };
        true.into()
    }
    let mut all = Vec::<HWND>::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)) };
    all
}

/// How Windows' own shell cloaks windows. It has no name in any header, but
/// has been the same since Windows 10.
#[derive(Default)]
struct Cloak(Option<IUnknown>);

const IMMERSIVE: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
const VIEWS: GUID = GUID::from_u128(0x1841c6d7_4f9d_42c0_af41_8747538f10e5);

/// The function in this place of an object's table.
unsafe fn method(of: &IUnknown, at: usize) -> *const c_void {
    unsafe { *(*(of.as_raw() as *const *const *const c_void)).add(at) }
}

impl Cloak {
    fn views(&mut self) -> windows_core::Result<IUnknown> {
        if let Some(v) = &self.0 {
            return Ok(v.clone());
        }
        unsafe {
            let shell: IServiceProvider = CoCreateInstance(&IMMERSIVE, None, CLSCTX_LOCAL_SERVER)?;
            let mut raw = std::ptr::null_mut();
            (Interface::vtable(&shell).QueryService)(shell.as_raw(), &VIEWS, &VIEWS, &mut raw).ok()?;
            let views = IUnknown::from_raw(raw);
            self.0 = Some(views.clone());
            Ok(views)
        }
    }

    fn put(&mut self, h: HWND, on: bool) -> windows_core::Result<()> {
        unsafe {
            let views = self.views()?;
            let mut raw = std::ptr::null_mut();
            let get: unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT = std::mem::transmute(method(&views, 6));
            get(views.as_raw(), h, &mut raw).ok()?;
            let view = IUnknown::from_raw(raw);
            let cloak: unsafe extern "system" fn(*mut c_void, u32, i32) -> HRESULT = std::mem::transmute(method(&view, 12));
            cloak(view.as_raw(), 1, if on { 2 } else { 0 }).ok()
        }
    }

    /// The same, but once more if Explorer has started anew.
    fn set(&mut self, h: HWND, on: bool) -> bool {
        for _ in 0..2 {
            match self.put(h, on) {
                Ok(()) => return true,
                Err(e) => {
                    log::debug!("cloak {}: {e}", platform::class_name(h));
                    self.0 = None;
                }
            }
        }
        false
    }

    fn hide(&mut self, h: HWND) {
        unsafe {
            // Refused where the rest would be too.
            if SetPropW(h, MARK, Some(HANDLE(CLOAKED as _))).is_err() {
                return;
            }
            if !(self.set(h, true) && is_cloaked(h)) {
                let _ = SetPropW(h, MARK, Some(HANDLE(HIDDEN as _)));
                let _ = ShowWindowAsync(h, SW_HIDE);
            }
        }
    }

    fn show(&mut self, h: HWND) {
        unsafe {
            match GetPropW(h, MARK).0 as isize {
                CLOAKED => drop(self.set(h, false)),
                HIDDEN => drop(ShowWindowAsync(h, SW_SHOWNA)),
                _ => return,
            }
            let _ = RemovePropW(h, MARK);
        }
    }
}

fn is_cloaked(h: HWND) -> bool {
    let mut v = 0u32;
    let _ = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut _ as _, 4) };
    v != 0
}

fn monitor_of(h: HWND) -> Option<platform::Monitor> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info) };
    platform::monitors().into_iter().find(|m| m.rect == info.rcMonitor.into())
}

fn ours(h: HWND) -> bool {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
    process == std::process::id()
}

/// Whether it stays where it is, whatever workspace is shown: games, what is
/// above everything else, and our own windows.
fn stays(h: HWND) -> bool {
    let top = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
    top || ours(h) || scratch::holds(h) || rules::plain(h) || platform::tested() && !switcher::title(h).starts_with("RP ")
}

/// These, and the dialogs that belong to them, from front to back.
fn family(of: &[HWND]) -> Vec<isize> {
    let owned = |h: HWND| unsafe {
        let mut up = h;
        for _ in 0..8 {
            if of.contains(&up) {
                return true;
            }
            match GetWindow(up, GW_OWNER) {
                Ok(o) if !o.is_invalid() => up = o,
                _ => return false,
            }
        }
        false
    };
    every().into_iter().filter(|h| of.contains(h) || unsafe { IsWindowVisible(*h) }.as_bool() && !is_cloaked(*h) && owned(*h)).map(|h| h.0 as isize).collect()
}

#[derive(Default)]
struct Spaces {
    cloak: Cloak,
    /// The windows of those that are not in sight, from front to back.
    kept: HashMap<(String, u32), Vec<isize>>,
    config: config::Spaces,
    speed: u32,
}

impl Spaces {
    /// The windows one sees on a monitor.
    fn here(&self, m: &platform::Monitor) -> Vec<HWND> {
        switcher::shown().into_iter().filter(|h| !stays(*h) && monitor_of(*h).is_some_and(|o| o.id == m.id)).collect()
    }

    fn used(&self, id: &str) -> Vec<bool> {
        let now = now(id);
        (1..=self.config.count).map(|n| n == now || self.kept.get(&(id.to_string(), n)).is_some_and(|k| !k.is_empty())).collect()
    }

    fn hop(&mut self, h: Hop) {
        let front = unsafe { GetAncestor(platform::front(), GA_ROOTOWNER) };
        let held = Some(front).filter(|f| !f.is_invalid() && switcher::shown().contains(f) && !stays(*f));
        let along = matches!(h, Hop::Send(_) | Hop::Step { along: true, .. });
        let under = || {
            let (x, y) = platform::cursor()?;
            platform::monitors().into_iter().find(|m| (m.rect.l..m.rect.r).contains(&x) && (m.rect.t..m.rect.b).contains(&y))
        };
        // Where the window is that goes along, or else where the mouse is.
        let place = if platform::tested() { monitor_of(platform::front()) } else if along { held.and_then(monitor_of) } else { under() };
        let Some(m) = place else { return };
        let count = self.config.count;
        let from = now(&m.id);
        let to = match h {
            Hop::Go(n) | Hop::Send(n) => n,
            Hop::Step { back, .. } => (from + if back { count - 2 } else { 0 }) % count + 1,
        };
        if to <= count && to != from {
            // It moves together with the windows.
            if !matches!(h, Hop::Send(_)) {
                self.sign(&m, to);
            }
            match h {
                Hop::Send(_) => {
                    let Some(w) = held else { return };
                    self.send(&m, w, to, from);
                }
                _ => self.go(&m, to, held.filter(|_| along)),
            }
        }
        self.sign(&m, now(&m.id));
    }

    fn sign(&self, m: &platform::Monitor, now: u32) {
        if self.config.sign {
            sign(Sign { at: ((m.rect.l + m.rect.r) / 2, (m.rect.t + m.rect.b) / 2), used: self.used(&m.id), now });
        }
    }

    /// Show another one, and perhaps take a window along.
    fn go(&mut self, m: &platform::Monitor, to: u32, along: Option<HWND>) {
        let from = now(&m.id);
        let taken = along.map(|a| family(&[a])).unwrap_or_default();
        let leave: Vec<isize> = family(&self.here(m)).into_iter().filter(|w| !taken.contains(w)).collect();
        let mut come = self.kept.remove(&(m.id.clone(), to)).unwrap_or_default();
        come.retain(|w| unsafe { IsWindow(Some(HWND(*w as _))) }.as_bool());
        if to == 1 {
            NOW.lock().unwrap().remove(&m.id);
        } else {
            NOW.lock().unwrap().insert(m.id.clone(), to);
        }
        self.swap(m, &leave, &come, if to > from { -1 } else { 1 });
        self.kept.insert((m.id.clone(), from), leave);
        let next = along.or_else(|| come.iter().map(|w| HWND(*w as _)).find(|h| !unsafe { IsIconic(*h) }.as_bool()));
        focus(next);
    }

    fn send(&mut self, m: &platform::Monitor, w: HWND, to: u32, from: u32) {
        let all = family(&[w]);
        self.swap(m, &all, &[], if to > from { 1 } else { -1 });
        let there = self.kept.entry((m.id.clone(), to)).or_default();
        there.splice(0..0, all);
        focus(self.here(m).into_iter().find(|h| !unsafe { IsIconic(*h) }.as_bool()));
    }

    fn swap(&mut self, m: &platform::Monitor, leave: &[isize], come: &[isize], way: i32) {
        let began = Instant::now();
        {
            let mut away = AWAY.lock().unwrap();
            let away = away.get_or_insert_default();
            away.extend(leave);
            away.retain(|w| !come.contains(w));
        }
        DONE.store(false, SeqCst);
        let slides = self.config.slide && !(leave.is_empty() && come.is_empty()) && HOPS.lock().unwrap().is_empty();
        let slide = slides.then(|| {
            let r = m.rect;
            let monitor = RECT { left: r.l, top: r.t, right: r.r, bottom: r.b };
            genie::slide(Slide { leave: leave.to_vec(), come: come.to_vec(), monitor, way }, self.speed)
        });
        for w in leave {
            self.cloak.hide(HWND(*w as _));
        }
        let ready = began.elapsed();
        let slide = slide.flatten();
        if let Some(s) = &slide {
            s.go(|| !HOPS.lock().unwrap().is_empty() || !on());
        }
        // The lowest first, so that none is seen above one it is behind.
        for w in come.iter().rev() {
            self.cloak.show(HWND(*w as _));
        }
        drop(slide);
        tile::tell(tile::Word::Look);
        log::debug!("workspace: {} go and {} come in {:?}, ready after {ready:?}", leave.len(), come.len(), began.elapsed());
    }

    /// Somebody used a window that is away: go where it is.
    fn called(&mut self, w: isize) {
        let Some((id, n)) = self.kept.iter().find(|k| k.1.contains(&w)).map(|k| k.0.clone()) else { return };
        let Some(m) = platform::monitors().into_iter().find(|m| m.id == id) else { return };
        self.go(&m, n, None);
        focus(Some(HWND(w as _)));
        self.sign(&m, n);
    }

    /// What is on workspaces that are no more comes back.
    fn tidy(&mut self) {
        let there: Vec<String> = platform::monitors().into_iter().map(|m| m.id).collect();
        // While the display is off there may be none.
        if there.is_empty() {
            return;
        }
        let count = self.config.count;
        let gone: Vec<_> = self.kept.keys().filter(|(id, n)| !there.contains(id) || *n > count).cloned().collect();
        for key in gone {
            for w in self.kept.remove(&key).unwrap_or_default().into_iter().rev() {
                if let Some(a) = AWAY.lock().unwrap().as_mut() {
                    a.remove(&w);
                }
                self.cloak.show(HWND(w as _));
            }
        }
        NOW.lock().unwrap().retain(|id, n| there.contains(id) && *n <= count);
        let mut lost = Vec::new();
        for all in self.kept.values_mut() {
            all.retain(|w| {
                let fine = unsafe { IsWindow(Some(HWND(*w as _))) }.as_bool();
                if !fine {
                    lost.push(*w);
                }
                fine
            });
        }
        if let Some(a) = AWAY.lock().unwrap().as_mut() {
            a.retain(|w| !lost.contains(w));
        }
    }

    /// All windows in sight, and every monitor on its first one.
    fn end(&mut self) {
        AWAY.lock().unwrap().take();
        NOW.lock().unwrap().clear();
        for w in self.kept.drain().flat_map(|k| k.1).collect::<Vec<_>>().into_iter().rev().chain(marked().into_iter().rev()) {
            self.cloak.show(HWND(w as _));
        }
        DONE.store(true, SeqCst);
    }
}

/// Give a window the keyboard, or the desktop, or nobody would have it.
fn focus(h: Option<HWND>) {
    if platform::tested() {
        return;
    }
    match h {
        Some(h) => tap::activate(h),
        None => unsafe {
            tap::nothing();
            if let Ok(d) = FindWindowW(w!("Progman"), None) {
                let _ = SetForegroundWindow(d);
            }
        },
    }
}

/// Windows that came to the front although they are away.
static CALLED: Mutex<Option<isize>> = Mutex::new(None);

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || h.is_invalid() {
        return;
    }
    let owner = unsafe { GetAncestor(h, GA_ROOTOWNER) };
    if let Some(w) = [h, owner].into_iter().find(|w| away(*w)) {
        *CALLED.lock().unwrap() = Some(w.0 as isize);
    }
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let mut s = Spaces::default();
        // Left by one that crashed.
        s.end();
        let mut hook = None;
        loop {
            let (config, speed) = WISH.lock().unwrap().clone().unwrap_or_default();
            (s.config, s.speed) = (config, speed);
            let on = on();
            match hook.take() {
                None if on => hook = Some(SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)),
                Some(h) if !on => {
                    let _ = UnhookWinEvent(h);
                }
                h => hook = h,
            }
            if !on {
                HOPS.lock().unwrap().clear();
                s.end();
            } else {
                s.tidy();
                loop {
                    // One by one: a slide is over when there is another.
                    let next = HOPS.lock().unwrap().pop_front();
                    let Some(h) = next else { break };
                    s.hop(h);
                    // Our own doing brought windows to the front.
                    CALLED.lock().unwrap().take();
                }
            }
            platform::rest(if on { 3000 } else { u32::MAX });
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let called = CALLED.lock().unwrap().take();
            if let Some(w) = called.filter(|w| on && away(HWND(*w as _)) && HOPS.lock().unwrap().is_empty()) {
                // Windows gives the keyboard to the next one by itself when the
                // one in use closes, which means nothing.
                let front = GetAncestor(platform::front(), GA_ROOTOWNER);
                if front.0 as isize == w {
                    s.called(w);
                }
            }
        }
    }
}

/// What the small sign shows.
struct Sign {
    at: (i32, i32),
    used: Vec<bool>,
    now: u32,
}

static SIGN: Mutex<Option<Sign>> = Mutex::new(None);
static SIGNS: AtomicU32 = AtomicU32::new(0);

fn sign(s: Sign) {
    static START: Once = Once::new();
    *SIGN.lock().unwrap() = Some(s);
    START.call_once(|| platform::keep("workspace sign", signs, || {}));
    let _ = unsafe { PostThreadMessageW(SIGNS.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

const TALL: f32 = 44.0;
const DOT: f32 = 26.0;
/// Of the one in sight, which is wider the more it is there.
const WIDE: f32 = 40.0;

fn wide(count: usize) -> f32 {
    count as f32 * DOT + (WIDE - DOT) + 20.0
}

fn draw(c: &Canvas, used: &[bool], there: &[Spring]) -> Result<()> {
    let skin = theme::skin(start::SHEET);
    let r = rect(0.0, 0.0, wide(used.len()), TALL);
    c.pill(r, TALL / 2.0, faded(skin.base, skin.pill(0.95)))?;
    c.outline(r, TALL / 2.0, 1.0, skin.mark(0.1))?;
    let mut x = 10.0;
    for (i, (used, s)) in used.iter().zip(there).enumerate() {
        let k = s.at.clamp(0.0, 1.0);
        let w = DOT + (WIDE - DOT) * k;
        if k > 0.01 {
            c.pill(rect(x + 2.0, 9.0, w - 4.0, TALL - 18.0), 13.0, faded(skin.accent, k))?;
        }
        let text = if k > 0.5 { skin.on(skin.accent) } else { skin.ink(if *used { 0.95 } else { 0.42 }) };
        c.line(&(i + 1).to_string(), 13.0, if *used { 600 } else { 400 }, Align::Center, rect(x, 0.0, w, TALL), text)?;
        x += w;
    }
    Ok(())
}

fn signs() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        SIGNS.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper workspace"), true)?;
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
    loop {
        float::touches();
        let Some(s) = SIGN.lock().unwrap().take() else {
            platform::rest(u32::MAX);
            continue;
        };
        show(hwnd, s)?;
        float::show(hwnd, false);
    }
}

fn show(hwnd: HWND, mut s: Sign) -> Result<()> {
    let (m, k) = float::monitor(s.at);
    let (w, h) = ((wide(s.used.len()) * k).ceil() as i32, (TALL * k).ceil() as i32);
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), (m.l + m.r - w) / 2, m.t + (72.0 * k) as i32, w, h, SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::device()?, hwnd, (w as u32, h as u32), k)?;
    let mut there: Vec<Spring> = (1..=s.used.len() as u32).map(|n| Spring::new((n == s.now) as u8 as f32)).collect();
    let mut seen = Spring { to: 1.0, ..Spring::new(0.0) };
    let mut until = Instant::now() + Duration::from_millis(900);
    let mut last = Instant::now();
    let mut first = true;
    loop {
        float::touches();
        let next = SIGN.lock().unwrap().take();
        if let Some(n) = next {
            if n.at != s.at || n.used.len() != s.used.len() {
                *SIGN.lock().unwrap() = Some(n);
                return Ok(());
            }
            s = n;
            (seen.to, until) = (1.0, Instant::now() + Duration::from_millis(900));
        }
        there.iter_mut().enumerate().for_each(|(i, t)| t.to = (i as u32 + 1 == s.now) as u8 as f32);
        let now = Instant::now();
        if now > until {
            seen.to = 0.0;
        }
        let step = now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03);
        seen.step(step);
        there.iter_mut().for_each(|t| t.step(step));
        layer.canvas.frame(|| draw(&layer.canvas, &s.used, &there))?;
        layer.pose(0.92 + 0.08 * seen.at, 0.0, seen.at * 1.4)?;
        if std::mem::take(&mut first) {
            float::show(hwnd, true);
        }
        if seen.to == 0.0 && seen.at < 0.04 {
            return Ok(());
        }
        if seen.still() && there.iter().all(Spring::still) {
            platform::rest(until.saturating_duration_since(now).as_millis().max(1) as u32);
            last = Instant::now();
        } else {
            let _ = unsafe { DwmFlush() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_words() {
        COUNT.store(5, SeqCst);
        assert_eq!(Hop::keys(0x33, false, false, false), Some(Hop::Go(3)));
        assert_eq!(Hop::keys(0x33, true, false, false), Some(Hop::Send(3)));
        assert_eq!(Hop::keys(0x39, false, false, false), None, "Windows may have the others");
        assert_eq!(Hop::keys(0x25, true, true, false), Some(Hop::Step { back: true, along: true }));
        assert_eq!((Hop::keys(0x33, false, true, false), Hop::keys(0x25, false, false, false)), (None, None));
        assert_eq!(parse(&["4", "move"]), Some(Hop::Send(4)));
        assert_eq!((parse(&["next"]), parse(&["0"]), parse(&["next", "x"])), (Some(Hop::Step { back: false, along: false }), None, None));
        for n in 0..40 {
            assert!(Hop::from(n).is_none_or(|h| h.number() == n));
        }
    }

    /// Windows of our own on the second monitor go away and come back.
    #[test]
    #[ignore]
    fn windows_are_cloaked_and_come_back() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let m = platform::monitors().into_iter().find(|m| !m.primary).unwrap().rect;
            let h = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_APPWINDOW, w!("STATIC"), w!("RP away"), WS_OVERLAPPEDWINDOW, m.l + 200, m.t + 200, 500, 300, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let pump = |ms| {
                let until = Instant::now() + Duration::from_millis(ms);
                while Instant::now() < until {
                    float::touches();
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            pump(400);
            let mut c = Cloak::default();
            let began = Instant::now();
            println!("cloak: {:?} in {:?}", c.put(h, true), began.elapsed());
            println!("cloaked: {}", is_cloaked(h));
            println!("uncloak: {:?}, {}", c.put(h, false), is_cloaked(h));
            c.hide(h);
            pump(50);
            assert!(is_cloaked(h) || !IsWindowVisible(h).as_bool());
            assert_eq!(marked(), [h.0 as isize]);
            c.show(h);
            pump(50);
            assert!(!is_cloaked(h) && IsWindowVisible(h).as_bool() && marked().is_empty());
            let _ = DestroyWindow(h);
        }
    }

    /// Windows of another program on the second monitor. Needs
    /// RUSTPAPER_FRONT="RP one".
    #[test]
    #[ignore]
    fn they_slide() {
        assert!(platform::tested());
        crate::float::touches();
        theme::wear();
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let m = platform::monitors().into_iter().find(|m| !m.primary).unwrap();
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing
             Add-Type 'using System.Windows.Forms; public class Q : Form {{ protected override bool ShowWithoutActivation {{ get {{ return true; }} }} }}' -ReferencedAssemblies System.Windows.Forms
             $all = foreach ($n in @(@('one',100,'SteelBlue'), @('two',900,'IndianRed'), @('three',1500,'SeaGreen'))) {{
               $f = New-Object Q; $f.Text = 'RP ' + $n[0]; $f.StartPosition = 'Manual'; $f.BackColor = $n[2]
               $f.SetBounds({} + $n[1], {} + 200, 700, 600); $f.Show(); $f }}
             $t = New-Object System.Windows.Forms.Timer; $t.Interval = 14000; $t.add_Tick({{ [System.Windows.Forms.Application]::Exit() }}); $t.Start()
             [System.Windows.Forms.Application]::Run()",
            m.rect.l, m.rect.t
        );
        let mut child = std::process::Command::new("powershell.exe").args(["-NoProfile", "-STA", "-Command", &script]).spawn().unwrap();
        let named = |n: &str| switcher::shown().into_iter().any(|h| switcher::title(h) == n);
        let until = Instant::now() + Duration::from_secs(6);
        while !(named("RP one") && named("RP two") && named("RP three")) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(400));
        let seen = || ["RP one", "RP two", "RP three"].map(named);
        let shot = |name: &str| {
            let px = crate::snip::copy(m.rect).unwrap();
            let (w, h) = ((m.rect.r - m.rect.l) as u32, (m.rect.b - m.rect.t) as u32);
            let mut i = image::RgbaImage::from_raw(w, h, px).unwrap();
            i.pixels_mut().for_each(|p| (p.0.swap(0, 2), p.0[3] = 255).1);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            image::imageops::thumbnail(&i, w / 3, h / 3).save(dir.join(name)).unwrap();
        };
        let all = seen();
        configure(&config::Spaces { on: true, ..Default::default() }, 40);
        std::thread::sleep(Duration::from_millis(400));
        // The one in use goes to the second workspace.
        hop(Hop::Send(2));
        std::thread::sleep(Duration::from_millis(1200));
        let sent = seen();
        // `front` still finds it by its name, so it says which monitor.
        hop(Hop::Go(2));
        std::thread::sleep(Duration::from_millis(330));
        shot("slide.png");
        std::thread::sleep(Duration::from_millis(1100));
        let second = seen();
        shot("second.png");
        // Four at once.
        for n in [1, 3, 2, 1] {
            hop(Hop::Go(n));
        }
        std::thread::sleep(Duration::from_millis(1500));
        let first = seen();
        leave();
        std::thread::sleep(Duration::from_millis(300));
        let end = seen();
        shot("end.png");
        let left = marked().len();
        let _ = child.kill();
        println!("{all:?} sent {sent:?} second {second:?} first {first:?} end {end:?} left {left}");
        assert_eq!((all, sent, second, first, end, left), ([true; 3], [false, true, true], [true, false, false], [false, true, true], [true; 3], 0));
    }
}
