//! Windows pour into the taskbar, rise out of it, and glide when maximized.
//!
//! The desktop compositor can show live pictures of any window in ours, also
//! of one that is made invisible. So the real window hides for a moment while
//! its picture moves in a clear window above. The whole movement is handed to
//! the compositor in advance, which then draws it at every refresh of the
//! screen, however busy this program or the PC is.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicU8, Ordering::SeqCst},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct3D11::ID3D11Device, DirectComposition::*, Dwm::*, Dxgi::IDXGIDevice, Gdi::*},
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::WindowsAndMessaging::*,
};
use windows_core::{BOOL, Interface, w};
use crate::{
    breaks::{self, Fire},
    config::{Appear, Curve, Flow},
    glass::{Dwm, Picture, unseen},
    paint::{Canvas, rect},
};

/// Seconds.
const LENGTH: f32 = 0.3;
/// How far `Bounce` goes past the end, as a part of the way.
const PAST: f32 = 1.0 / 27.0;

static CURVE: AtomicU8 = AtomicU8::new(0);

/// How movements of windows start and end.
pub fn configure(c: Curve) {
    CURVE.store(c as u8, SeqCst);
}

fn curve() -> Curve {
    [Curve::Smooth, Curve::Quick, Curve::Bounce][CURVE.load(SeqCst) as usize % 3]
}

/// Seconds that a movement takes.
fn length(speed: f32) -> f32 {
    LENGTH / speed * if curve() == Curve::Quick { 0.75 } else { 1.0 }
}
/// Width of what arrives at the taskbar.
const NECK: f32 = 44.0;

/// The windows that are moving, some more than once.
static MOVING: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Whether a window is on its way, or about to be.
pub fn moving(window: isize) -> bool {
    MOVING.lock().unwrap().contains(&window)
}

fn done(window: isize) {
    let mut all = MOVING.lock().unwrap();
    if let Some(i) = all.iter().position(|w| *w == window) {
        all.swap_remove(i);
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Move {
    /// From where the window was, into this point of the taskbar.
    Pour(Place, (i32, i32)),
    /// Out of that point, to wherever the window comes back.
    Rise((i32, i32)),
    /// From where it was to where it is now.
    Glide(Place),
    /// It was just opened.
    Open(Appear),
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Where the row of a window that is `y` pixels below its top is at time `t`
/// of 0 to 1: left edge, right edge, and how far down.
fn row(y: f32, t: f32, from: [f32; 4], to: (f32, f32)) -> (f32, f32, f32) {
    let [l, top, r, _] = from;
    let reach = (to.1 - top).max(1.0);
    // First the lower part narrows, then everything slides down that funnel.
    let bend = smooth(t / 0.45);
    let slide = ((t - 0.18) / 0.82).clamp(0.0, 1.0);
    let at = top + y + slide * slide * reach;
    let pull = smooth((at - top) / reach) * bend;
    let mix = |a: f32, b: f32| a + (b - a) * pull;
    (mix(l, to.0 - NECK / 2.0), mix(r, to.0 + NECK / 2.0), at)
}

struct Job {
    window: isize,
    what: Move,
    /// 1 is as fast as usual.
    speed: f32,
    motion: Flow,
}

/// Windows that change places together, see `tile.rs`.
#[derive(Clone, Copy, Debug)]
pub struct Shift {
    pub window: isize,
    /// Where it goes, with its invisible border.
    pub to: RECT,
}

enum Order {
    Play(Job),
    /// Of all of them at once, and how fast.
    Shift(Vec<Shift>, f32),
    /// Have a picture of this part of a window ready behind it, or none.
    Wait(Option<(isize, RECT, RECT)>),
    /// All windows of a monitor go, and others come. Says when the pictures
    /// are in place, and again when they have moved.
    Slide(Slide, f32, Sender<()>),
    Go,
    Arrived,
    /// How a window looks that may close next. It waits behind it.
    Ghost(Box<Ghost>),
    /// It has closed.
    Vanish(isize, Appear, f32),
}

/// One workspace makes room for another, see `spaces.rs`. The windows in front
/// come first.
#[derive(Clone, Debug)]
pub struct Slide {
    pub leave: Vec<isize>,
    pub come: Vec<isize>,
    pub monitor: RECT,
    /// Which way everything moves: -1 is to the left.
    pub way: i32,
}

/// What a window looked like, as BGRA.
pub struct Ghost {
    pub window: isize,
    pub at: RECT,
    pub px: Vec<u8>,
    /// How round its corners are, in pixels.
    pub round: f32,
}

/// A slide that has its pictures in place, exactly over the windows.
pub struct Ready {
    windows: Vec<isize>,
    told: Receiver<()>,
}

/// Get ready to slide the windows of a monitor away and others in. The real
/// ones may go as soon as this is there.
pub fn slide(s: Slide, speed: u32) -> Option<Ready> {
    prepare();
    let windows: Vec<isize> = s.leave.iter().chain(&s.come).copied().collect();
    MOVING.lock().unwrap().extend(&windows);
    let (tell, told) = channel();
    let ready = Ready { windows, told };
    let order = Order::Slide(s, speed.clamp(30, 300) as f32 / 100.0, tell);
    let sent = JOBS.lock().unwrap().as_ref().is_some_and(|j| j.send(order).is_ok());
    (sent && ready.told.recv_timeout(Duration::from_millis(600)).is_ok()).then_some(ready)
}

impl Ready {
    /// Move them, until they are there or `over` says that nobody waits.
    pub fn go(&self, over: impl Fn() -> bool) {
        if let Some(j) = JOBS.lock().unwrap().as_ref() {
            let _ = j.send(Order::Go);
        }
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && !over() {
            match self.told.recv_timeout(Duration::from_millis(4)) {
                Err(RecvTimeoutError::Timeout) => {}
                _ => return,
            }
        }
    }
}

/// The real ones are there by now, and the pictures go.
impl Drop for Ready {
    fn drop(&mut self) {
        self.windows.iter().for_each(|w| done(*w));
        if let Some(j) = JOBS.lock().unwrap().as_ref() {
            let _ = j.send(Order::Arrived);
        }
    }
}

/// Have the picture of a window behind it, for when it closes.
pub fn ghost(g: Ghost) {
    if let Some(j) = JOBS.lock().unwrap().as_ref() {
        let _ = j.send(Order::Ghost(Box::new(g)));
    }
}

/// That window has closed: its picture goes away softly.
pub fn vanish(window: isize, how: Appear, speed: u32) {
    if let Some(j) = JOBS.lock().unwrap().as_ref() {
        let _ = j.send(Order::Vanish(window, how, speed.clamp(30, 300) as f32 / 100.0));
    }
}

static JOBS: Mutex<Option<Sender<Order>>> = Mutex::new(None);

/// Make what takes long to make, so the first animation starts at once.
pub fn prepare() {
    let mut jobs = JOBS.lock().unwrap();
    if jobs.is_none() {
        let (send, get) = channel();
        *jobs = Some(send);
        crate::load::spawn(move || {
            if let Err(e) = run(get) {
                log::warn!("window animations: {e:#}");
            }
            MOVING.lock().unwrap().clear();
        });
    }
}

/// Whether this point is at the bottom of its monitor.
fn low((_, y): (i32, i32), m: RECT) -> bool {
    y > m.bottom - (m.bottom - m.top) / 5
}

/// Animate a window in the background, `speed` percent as fast as usual.
/// False when nothing can.
pub fn play(window: isize, what: Move, speed: u32, motion: Flow) -> bool {
    prepare();
    // Its own picture moving is no reason to move it again.
    if matches!(what, Move::Glide(_)) && moving(window) {
        return true;
    }
    // It pours down; towards a bar at another edge a window shrinks.
    let motion = match what {
        Move::Pour(_, to) | Move::Rise(to) if !low(to, crate::platform::monitor_at(to.0, to.1)) => Flow::Smooth,
        _ => motion,
    };
    MOVING.lock().unwrap().push(window);
    let job = Job { window, what, speed: speed.clamp(30, 300) as f32 / 100.0, motion };
    let sent = JOBS.lock().unwrap().as_ref().is_some_and(|j| j.send(Order::Play(job)).is_ok());
    if !sent {
        done(window);
    }
    sent
}

/// Move windows to new places, all in the same moment. One that is still on
/// its way turns off from where it is. False when they have to be moved by hand.
pub fn shift(all: Vec<Shift>, speed: u32) -> bool {
    prepare();
    MOVING.lock().unwrap().extend(all.iter().map(|s| s.window));
    SHIFTED.lock().unwrap().extend(all.iter().map(|s| (s.window, s.to)));
    let windows: Vec<isize> = all.iter().map(|s| s.window).collect();
    let order = Order::Shift(all, speed.clamp(30, 300) as f32 / 100.0);
    let sent = JOBS.lock().unwrap().as_ref().is_some_and(|j| j.send(order).is_ok());
    if !sent {
        windows.into_iter().for_each(done);
    }
    sent
}

/// Where windows were sent by [`shift`] and nobody has noticed yet.
static SHIFTED: Mutex<Vec<(isize, RECT)>> = Mutex::new(Vec::new());

/// Whether a window is in its new place because it was sent there, which has
/// been seen already. Says so once.
pub fn was_sent(window: isize, to: RECT) -> bool {
    let mut all = SHIFTED.lock().unwrap();
    let found = all.iter().any(|s| *s == (window, to));
    all.retain(|s| s.0 != window);
    found
}

/// This window is about to minimize. It is gone some pictures before anyone is
/// told, which looks like a flicker, so its picture already waits behind it.
/// `place` is where it is, without the pixels that others might see through.
pub fn wait(window: Option<(HWND, Place, RECT)>) {
    let order = window.map(|(h, place, part)| {
        let from = RECT {
            left: part.left - place.all.left,
            top: part.top - place.all.top,
            right: part.right - place.all.left,
            bottom: part.bottom - place.all.top,
        };
        (h.0 as isize, part, from)
    });
    if let Some(j) = JOBS.lock().unwrap().as_ref() {
        let _ = j.send(Order::Wait(order));
    }
}

/// End all animations; every window is back in place after this.
pub fn stop() {
    drop(JOBS.lock().unwrap().take());
    let until = Instant::now() + Duration::from_millis(400);
    while !MOVING.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    repair();
}

fn run(jobs: Receiver<Order>) -> Result<()> {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut shop = Shop::new()?;
    // Several can move at once, as when everything is minimized.
    let mut acts: Vec<Act> = Vec::new();
    let mut ghosts: Vec<Leaving> = Vec::new();
    let mut sliding: Option<Sliding> = None;
    loop {
        // Flames are drawn here, as often as screens show them.
        let burning = shop.burn(&mut ghosts).then(|| Instant::now() + Duration::from_millis(4));
        let next = match acts.iter().map(|a| a.end).chain(ghosts.iter().map(|s| s.end)).chain(sliding.iter().filter_map(|s| s.end)).chain(burning).min() {
            Some(end) => jobs.recv_timeout(end.saturating_duration_since(Instant::now())),
            None => jobs.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match next {
            Ok(Order::Wait(what)) => {
                shop.away();
                if let Some((window, part, from)) = what
                    && let Err(e) = shop.wait(HWND(window as _), part, from)
                {
                    log::debug!("no picture behind the window: {e:#}");
                }
            }
            Ok(Order::Slide(s, speed, tell)) => {
                shop.away();
                let ours: Vec<isize> = s.leave.iter().chain(&s.come).copied().collect();
                while let Some(i) = acts.iter().position(|a| ours.contains(&(a.window.0 as isize))) {
                    shop.finish(acts.swap_remove(i));
                }
                let began = Instant::now();
                match shop.slide(s, speed, tell) {
                    Ok(s) => {
                        log::debug!("a workspace may slide after {:?}", began.elapsed());
                        if let Some(old) = sliding.replace(s) {
                            shop.clear_stage(old.stage, Vec::new());
                        }
                    }
                    Err(e) => log::debug!("no slide: {e:#}"),
                }
            }
            Ok(Order::Go) => {
                if let Some(Err(e)) = sliding.as_mut().map(|s| shop.go(s)) {
                    log::debug!("no slide: {e:#}");
                }
            }
            Ok(Order::Arrived) => {
                if let Some(s) = sliding.take() {
                    // Not before the real ones are seen.
                    let _ = unsafe { DwmFlush() };
                    shop.clear_stage(s.stage, Vec::new());
                }
            }
            Ok(Order::Ghost(g)) => {
                shop.away();
                if let Err(e) = shop.haunt(*g) {
                    log::debug!("no picture of a window that may close: {e:#}");
                }
            }
            Ok(Order::Vanish(window, how, speed)) => match shop.vanish(window, how, speed) {
                Ok(Some(s)) => ghosts.push(s),
                Ok(None) => {}
                Err(e) => log::debug!("a window closes: {e:#}"),
            },
            Ok(Order::Play(job)) => {
                let window = job.window;
                crate::wobble::leave(window);
                let old = acts.iter().position(|a| a.window.0 as isize == window).map(|i| acts.swap_remove(i));
                let (what, began) = (job.what, Instant::now());
                match shop.start(job, old) {
                    Ok(act) => {
                        log::debug!("{what:?}: ready after {:?}", began.elapsed());
                        acts.push(act);
                    }
                    Err(e) => {
                        log::debug!("{what:?}: {e:#}");
                        done(window);
                    }
                }
                if shop.behind.as_ref().is_some_and(|b| b.0.0 as isize == window) {
                    // Until the moving one is surely on the screen. It has
                    // hardly moved by then.
                    std::thread::sleep(Duration::from_millis(16));
                    shop.away();
                }
            }
            Ok(Order::Shift(all, speed)) => {
                let began = Instant::now();
                let count = all.len();
                let windows: Vec<isize> = all.iter().map(|s| s.window).collect();
                windows.iter().for_each(|w| crate::wobble::leave(*w));
                // What waits behind one of them would stay where it was.
                if shop.behind.as_ref().is_some_and(|b| windows.contains(&(b.0.0 as isize))) {
                    shop.away();
                }
                match shop.shift(all, speed, &mut acts) {
                    Ok(()) => log::debug!("{count} windows move after {:?}", began.elapsed()),
                    Err(e) => log::debug!("windows change places: {e:#}"),
                }
                // Those that could not move were counted in as well.
                let mut all = MOVING.lock().unwrap();
                for w in windows {
                    let there = acts.iter().filter(|a| a.window.0 as isize == w).count();
                    while all.iter().filter(|m| **m == w).count() > there {
                        let i = all.iter().position(|m| *m == w).unwrap();
                        all.swap_remove(i);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                for a in acts {
                    shop.finish(a);
                }
                ghosts.into_iter().for_each(|s| shop.clear_stage(s.stage, Vec::new()));
                if let Some(s) = sliding {
                    shop.clear_stage(s.stage, Vec::new());
                }
                shop.away();
                return Ok(());
            }
        }
        let now = Instant::now();
        while let Some(i) = acts.iter().position(|a| a.end <= now) {
            shop.finish(acts.swap_remove(i));
        }
        while let Some(i) = ghosts.iter().position(|s| s.end <= now) {
            shop.clear_stage(ghosts.swap_remove(i).stage, Vec::new());
        }
        // Whoever asked for it shows the real ones now, and tells when.
        if let Some(s) = sliding.as_mut().filter(|s| s.end.is_some_and(|e| e <= now)) {
            s.end = None;
            let _ = s.tell.send(());
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            // The driver restarted; everything made with it is void.
            if shop.device.GetDeviceRemovedReason().is_err() {
                for a in acts.drain(..) {
                    shop.finish(a);
                }
                ghosts.drain(..).for_each(|s| shop.clear_stage(s.stage, Vec::new()));
                if let Some(s) = sliding.take() {
                    let _ = s.tell.send(());
                    shop.clear_stage(s.stage, Vec::new());
                }
                shop = Shop::new()?;
            }
        }
    }
}

/// Keeps a window invisible for as long as this lives.
pub struct Hidden {
    window: HWND,
    before: Before,
    /// Stay able to hide at once: a minimized window that comes back is busy,
    /// and would only take on the style after it has been seen.
    ready: bool,
}

/// How see-through a window was. It is also written on the window itself, so
/// that it can be put back even when RustPaper crashed meanwhile.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    Solid,
    Layered { key: u32, alpha: u8, flags: u32 },
}

const HIDDEN: windows_core::PCWSTR = w!("RustPaperHidden");
const READY: windows_core::PCWSTR = w!("RustPaperReady");

impl Before {
    fn pack(self) -> isize {
        match self {
            Self::Solid => 1,
            Self::Layered { key, alpha, flags } => 2 | (flags as isize & 0xff) << 8 | (alpha as isize) << 16 | (key as isize) << 24,
        }
    }

    fn unpack(v: isize) -> Self {
        match v & 0xff {
            2 => Self::Layered { key: (v >> 24) as u32, alpha: (v >> 16) as u8, flags: (v >> 8) as u32 & 0xff },
            _ => Self::Solid,
        }
    }

    unsafe fn restore(self, window: HWND, ready: bool) {
        unsafe {
            match self {
                Self::Layered { key, alpha, flags } => {
                    let _ = SetLayeredWindowAttributes(window, COLORREF(key), alpha, LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags));
                }
                Self::Solid => {
                    let _ = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA);
                    if !(ready && SetPropW(window, READY, Some(HANDLE(1 as _))).is_ok()) {
                        solid(window);
                    }
                }
            }
            let _ = RemovePropW(window, HIDDEN);
        }
    }
}

unsafe fn solid(window: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(window, GWL_EXSTYLE);
        SetWindowLongPtrW(window, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
    }
}

impl Hidden {
    pub fn new(window: HWND) -> Result<Self> {
        unsafe {
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE);
            let ours = !GetPropW(window, READY).is_invalid();
            let hidden = GetPropW(window, HIDDEN);
            let before = if !hidden.is_invalid() {
                // By somebody who has not put it back yet.
                Before::unpack(hidden.0 as isize)
            } else if !ours && ex as u32 & WS_EX_LAYERED.0 != 0 {
                let (mut key, mut alpha, mut flags) = Default::default();
                // Fails for windows that draw their own transparency.
                GetLayeredWindowAttributes(window, Some(&mut key), Some(&mut alpha), Some(&mut flags))?;
                Before::Layered { key: key.0, alpha, flags: flags.0 }
            } else {
                Before::Solid
            };
            // First of all, and refused where the rest would be too.
            SetPropW(window, HIDDEN, Some(HANDLE(before.pack() as _)))?;
            let hidden = Self { window, before, ready: false };
            let _ = RemovePropW(window, READY);
            if ex as u32 & WS_EX_LAYERED.0 == 0 {
                SetWindowLongPtrW(window, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            }
            SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA)?;
            Ok(hidden)
        }
    }
}

/// Let a minimized window hide at once when it comes back, see `Hidden`.
pub fn ready(window: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(window, GWL_EXSTYLE);
        if ex as u32 & WS_EX_LAYERED.0 == 0 && !moving(window.0 as isize) && SetPropW(window, READY, Some(HANDLE(1 as _))).is_ok() {
            SetWindowLongPtrW(window, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            let _ = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA);
        }
    }
}

/// This window is about to come back, on our own word. Hidden from the start
/// it cannot flash up in full before it rises.
pub fn veil(window: HWND) {
    unsafe {
        if IsIconic(window).as_bool() && !moving(window.0 as isize) && !GetPropW(window, READY).is_invalid() && GetPropW(window, HIDDEN).is_invalid() {
            if SetPropW(window, HIDDEN, Some(HANDLE(Before::Solid.pack() as _))).is_ok() {
                let _ = SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA);
            }
        }
    }
}

/// It did not come back after all.
pub fn unveil(window: HWND) {
    unsafe {
        if IsIconic(window).as_bool() && stray(window) {
            Before::Solid.restore(window, true);
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        unsafe { self.before.restore(self.window, self.ready) };
    }
}

/// Take back what keeps a minimized window ready, or hides it for no reason.
pub fn forget(window: HWND) {
    if moving(window.0 as isize) || crate::wobble::has(window) {
        return;
    }
    unsafe {
        let hidden = GetPropW(window, HIDDEN);
        if !hidden.is_invalid() {
            log::info!("a window was left invisible");
            Before::unpack(hidden.0 as isize).restore(window, false);
        }
        if !RemovePropW(window, READY).unwrap_or_default().is_invalid() {
            solid(window);
        }
    }
}

/// Whether nothing moves a window that is hidden.
pub fn stray(window: HWND) -> bool {
    !unsafe { GetPropW(window, HIDDEN) }.is_invalid() && !moving(window.0 as isize) && !crate::wobble::has(window)
}

/// Bring back whatever an earlier RustPaper, or a crash, left invisible.
pub fn repair() {
    unsafe extern "system" fn each(window: HWND, _: LPARAM) -> BOOL {
        unsafe {
            let hidden = GetPropW(window, HIDDEN);
            if !hidden.is_invalid() {
                Before::unpack(hidden.0 as isize).restore(window, false);
            }
            if !RemovePropW(window, READY).unwrap_or_default().is_invalid() {
                solid(window);
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(0));
    }
}

/// Where one sees a window, and how wide the invisible border is that it has
/// on the left and at the top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub seen: RECT,
    /// With that border. Up to date at once, while the other one lags.
    pub all: RECT,
    pub border: (i32, i32),
}

pub fn place(window: HWND) -> Option<Place> {
    let (mut r, mut all) = (RECT::default(), RECT::default());
    unsafe {
        if IsIconic(window).as_bool() {
            return None;
        }
        DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32).ok()?;
        GetWindowRect(window, &mut all).ok()?;
    }
    let border = ((r.left - all.left).clamp(0, 40), (r.top - all.top).clamp(0, 40));
    (r.right - r.left > 40 && r.bottom - r.top > 40 && r.left > -30000).then_some(Place { seen: r, all, border })
}

/// Where a window that is minimized comes back.
pub fn normal_place(window: HWND) -> Option<Place> {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(window, &mut p) }.ok()?;
    let all = p.rcNormalPosition;
    let info = |monitor| {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
        info
    };
    let m = info(unsafe { MonitorFromRect(&all, MONITOR_DEFAULTTONEAREST) });
    // Maximized, or as large as a restored window is, without its border.
    let seen = if p.showCmd == SW_SHOWMAXIMIZED.0 as u32 || p.flags.contains(WPF_RESTORETOMAXIMIZED) {
        m.rcWork
    } else {
        // It counts from the corner of the work area.
        let main = info(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) });
        let (x, y) = (main.rcWork.left - main.rcMonitor.left, main.rcWork.top - main.rcMonitor.top);
        RECT { left: all.left + x, top: all.top + y, right: all.right + x, bottom: all.bottom + y }
    };
    (seen.right - seen.left > 40 && seen.bottom - seen.top > 40).then_some(Place { seen, all: seen, border: (0, 0) })
}

/// A part of the picture, and what moves it.
struct Strip {
    _picture: Picture,
    holder: IDCompositionVisual2,
    matrix: Matrix,
    /// Where it begins and ends in the window.
    rows: (f32, f32),
}

enum Matrix {
    Flat(IDCompositionMatrixTransform),
    /// Narrower at one end, so many of them make one smooth outline.
    Tapered(IDCompositionMatrixTransform3D),
    /// A piece that may also turn.
    Turned(IDCompositionMatrixTransform),
}

impl Matrix {
    /// What there is to move: row and column of each.
    fn elements(&self) -> &'static [(i32, i32)] {
        match self {
            Self::Flat(_) => &[(0, 0), (1, 1), (2, 0), (2, 1)],
            Self::Turned(_) => &[(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)],
            Self::Tapered(_) => &[(0, 0), (1, 0), (3, 0), (1, 1), (3, 1), (1, 3)],
        }
    }

    unsafe fn set(&self, (row, column): (i32, i32), to: f32) -> windows_core::Result<()> {
        unsafe {
            match self {
                Self::Flat(m) | Self::Turned(m) => m.SetMatrixElement2(row, column, to),
                Self::Tapered(m) => m.SetMatrixElement2(row, column, to),
            }
        }
    }

    unsafe fn animate(&self, (row, column): (i32, i32), with: &IDCompositionAnimation) -> windows_core::Result<()> {
        unsafe {
            match self {
                Self::Flat(m) | Self::Turned(m) => m.SetMatrixElement(row, column, with),
                Self::Tapered(m) => m.SetMatrixElement(row, column, with),
            }
        }
    }
}

/// The matrix, in the order of [`Matrix::elements`], that puts a rectangle of
/// `w` by `h` between two lines: each has a left end, a right end and a height.
fn taper(w: f32, h: f32, a: (f32, f32, f32), b: (f32, f32, f32)) -> [f32; 6] {
    // How much further away its lower end is, as if it leaned back.
    let far = (a.1 - a.0) / (b.1 - b.0).max(0.01);
    [(a.1 - a.0) / w, (b.0 * far - a.0) / h, a.0, (b.2 * far - a.2) / h, a.2, (far - 1.0) / h]
}

/// The clear window one animation moves in.
struct Stage {
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    over: HWND,
}

impl Drop for Stage {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.over);
        }
    }
}

/// An animation under way.
struct Act {
    window: HWND,
    what: Move,
    motion: Flow,
    stage: Stage,
    strips: Vec<Strip>,
    hidden: Option<Hidden>,
    /// When it began, had it begun at the very start of the movement.
    began: Instant,
    length: Duration,
    end: Instant,
    /// Where it is seen at the beginning and at the end, if it only moves.
    track: Option<(RECT, RECT)>,
}

impl Act {
    /// Where one sees it now, if it only moves.
    fn seen(&self) -> Option<RECT> {
        let (from, to) = self.track?;
        let t = self.began.elapsed().as_secs_f32() / self.length.as_secs_f32().max(0.001);
        let [l, t, r, b] = glide(curve(), t, sides(from), sides(to)).map(|v| v.round() as i32);
        Some(RECT { left: l, top: t, right: r, bottom: b })
    }

    /// How far into the taskbar the window is by now, from 0 to 1.
    fn sunk(&self) -> f32 {
        let t = (self.began.elapsed().as_secs_f32() / self.length.as_secs_f32()).min(1.0);
        match self.what {
            Move::Glide(_) => 0.0,
            // Bouncing it may be a little above its place.
            what => sunk(curve(), what, self.motion, t).max(0.0),
        }
    }
}

/// Windows that go and come together.
struct Sliding {
    stage: Stage,
    _pictures: Vec<Picture>,
    going: IDCompositionVisual2,
    coming: IDCompositionVisual2,
    far: f32,
    long: f32,
    tell: Sender<()>,
    /// Once it moves, and until it is there.
    end: Option<Instant>,
}

/// The picture of a window that has closed.
struct Leaving {
    stage: Stage,
    canvas: Canvas,
    fire: Option<Fire>,
    long: f32,
    end: Instant,
}

/// What waits behind a window.
enum Behind {
    Live { _picture: Picture },
    /// A still one, on a visual of its own.
    Still { canvas: Canvas, base: IDCompositionVisual2, holder: IDCompositionVisual2, size: (i32, i32), px: Vec<u8>, round: f32 },
}

/// How much further a stage reaches than the window that closes on it.
const BELOW: i32 = 48;
/// The room around a picture that may fall apart, and below it.
const MARGIN: i32 = 220;
const DEEP: i32 = 420;

/// What all animations share.
struct Shop {
    device: ID3D11Device,
    dwm: Dwm,
    dev: IDCompositionDesktopDevice,
    /// Stages nobody uses now.
    spare: Vec<Stage>,
    /// Waits behind a window that may minimize next, see `wait`.
    behind: Option<(HWND, Stage, Behind)>,
}

impl Shop {
    fn new() -> Result<Self> {
        unsafe {
            let device = crate::paint::device()?;
            let dev: IDCompositionDesktopDevice = DCompositionCreateDevice3(&device.cast::<IDXGIDevice>()?)?;
            let mut shop = Self { device, dwm: Dwm::get()?, dev, spare: Vec::new(), behind: None };
            shop.spare = vec![shop.stage()?, shop.stage()?];
            Ok(shop)
        }
    }

    fn stage(&mut self) -> Result<Stage> {
        if let Some(s) = self.spare.pop() {
            return Ok(s);
        }
        unsafe {
            let me = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: w!("RustPaperGenie"), ..Default::default()
            });
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let over = CreateWindowExW(ex, w!("RustPaperGenie"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(me.into()), None)?;
            let _ = SetLayeredWindowAttributes(over, COLORREF(0), 255, LWA_ALPHA);
            unseen(over);
            let target = self.dev.CreateTargetForHwnd(over, true)?;
            let root = self.dev.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Stage { _target: target, root, over })
        }
    }

    fn wait(&mut self, window: HWND, part: RECT, from: RECT) -> Result<()> {
        let stage = self.stage()?;
        let result = unsafe {
            self.dwm.picture(stage.over, window, from, (from.right - from.left, from.bottom - from.top), &self.dev).and_then(|p| {
                stage.root.AddVisual(&p.visual, true, None)?;
                self.dev.Commit()?;
                let (w, h) = (part.right - part.left, part.bottom - part.top);
                SetWindowPos(stage.over, Some(window), part.left, part.top, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
                Ok(p)
            })
        };
        match result {
            Ok(p) => {
                self.behind = Some((window, stage, Behind::Live { _picture: p }));
                Ok(())
            }
            Err(e) => {
                self.clear_stage(stage, Vec::new());
                Err(e)
            }
        }
    }

    fn away(&mut self) {
        if let Some((_, stage, picture)) = self.behind.take() {
            self.clear_stage(stage, Vec::new());
            drop(picture);
        }
    }

    /// Pictures of all windows move in one piece, so it costs the same for one
    /// as for twenty.
    fn slide(&mut self, s: Slide, speed: f32, tell: Sender<()>) -> Result<Sliding> {
        let stage = self.stage()?;
        let m = s.monitor;
        let wide = (m.right - m.left) as f32;
        let mut pictures = Vec::new();
        let over = stage.over;
        let mut group = |windows: &[isize], at: f32| -> Result<IDCompositionVisual2> {
            unsafe {
                let group = self.dev.CreateVisual()?;
                for h in windows.iter().rev().map(|w| HWND(*w as _)) {
                    // One that waits in the taskbar has nothing to show.
                    let Some(p) = place(h) else { continue };
                    let (w, tall, (x, y)) = (p.seen.right - p.seen.left, p.seen.bottom - p.seen.top, p.border);
                    let Ok(picture) = self.dwm.picture(over, h, RECT { left: x, top: y, right: x + w, bottom: y + tall }, (w, tall), &self.dev) else { continue };
                    let holder = self.dev.CreateVisual()?;
                    holder.AddVisual(&picture.visual, true, None)?;
                    holder.SetOffsetX2((p.seen.left - m.left) as f32)?;
                    holder.SetOffsetY2((p.seen.top - m.top) as f32)?;
                    group.AddVisual(&holder, false, None)?;
                    pictures.push(picture);
                }
                group.SetOffsetX2(at)?;
                stage.root.AddVisual(&group, false, None)?;
                Ok(group)
            }
        };
        let far = wide * -s.way.signum() as f32;
        let made = group(&s.leave, 0.0).and_then(|a| Ok((a, group(&s.come, far)?)));
        let (going, coming) = match made {
            Ok(g) => g,
            Err(e) => {
                self.clear_stage(stage, Vec::new());
                return Err(e);
            }
        };
        unsafe {
            self.dev.Commit()?;
            // Above all windows, but below the dock and what else stays.
            SetWindowPos(over, Some(HWND_NOTOPMOST), m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            let _ = DwmFlush();
        }
        let _ = tell.send(());
        Ok(Sliding { stage, _pictures: pictures, going, coming, far, long: length(speed) * 1.1, tell, end: None })
    }

    fn go(&mut self, s: &mut Sliding) -> Result<()> {
        let (far, long) = (s.far, s.long);
        // Pulled too far, the edge of the next one would show.
        let how = if curve() == Curve::Bounce { Curve::Smooth } else { curve() };
        s.end = Some(Instant::now() + Duration::from_secs_f32(long) + Duration::from_millis(8));
        unsafe {
            s.going.SetOffsetX(&self.curve(long, |t| -far * arrive(how, t))?)?;
            s.coming.SetOffsetX(&self.curve(long, |t| far * (1.0 - arrive(how, t)))?)?;
            Ok(self.dev.Commit()?)
        }
    }

    fn haunt(&mut self, g: Ghost) -> Result<()> {
        let (w, h) = (g.at.right - g.at.left, g.at.bottom - g.at.top);
        ensure!(w > 40 && h > 40 && g.px.len() == (w * h * 4) as usize, "odd size");
        let window = HWND(g.window as _);
        let canvas = Canvas::bare(self.device.clone(), (w as u32, h as u32), 1.0)?;
        let picture = canvas.picture(&g.px, w as u32, h as u32)?;
        canvas.frame(|| canvas.fill(rect(0.0, 0.0, w as f32, h as f32), g.round, &picture))?;
        let stage = self.stage()?;
        let made = (|| unsafe {
            let (base, holder) = (self.dev.CreateVisual()?, self.dev.CreateVisual()?);
            holder.SetContent(canvas.swap())?;
            base.SetOffsetX2(MARGIN as f32)?;
            base.SetOffsetY2(MARGIN as f32)?;
            base.AddVisual(&holder, true, None)?;
            stage.root.AddVisual(&base, true, None)?;
            self.dev.Commit()?;
            SetWindowPos(stage.over, Some(window), g.at.left - MARGIN, g.at.top - MARGIN, w + 2 * MARGIN, h + MARGIN + DEEP, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            Ok((base, holder))
        })();
        match made {
            Ok((base, holder)) => {
                self.behind = Some((window, stage, Behind::Still { canvas, base, holder, size: (w, h), px: g.px, round: g.round }));
                Ok(())
            }
            Err(e) => {
                self.clear_stage(stage, Vec::new());
                Err(e)
            }
        }
    }

    fn vanish(&mut self, window: isize, how: Appear, speed: f32) -> Result<Option<Leaving>> {
        if !self.behind.as_ref().is_some_and(|b| b.0.0 as isize == window && matches!(b.2, Behind::Still { .. })) {
            return Ok(None);
        }
        let Some((_, stage, Behind::Still { canvas, base, holder, size, px, round })) = self.behind.take() else { return Ok(None) };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let long = length(speed) * 0.7 * breaks::slower(how);
        if breaks::burns(how) {
            match Fire::new(&self.device, how, &px, (size.0 as u32, size.1 as u32), round) {
                Ok(fire) => return Ok(Some(Leaving { stage, canvas, fire: Some(fire), long, end: Instant::now() + Duration::from_secs_f32(long) })),
                Err(e) => log::debug!("no flames: {e:#}"),
            }
        }
        let cuts = breaks::cuts(how, size);
        if !cuts.is_empty() {
            let made = unsafe { self.scatter(&canvas, &base, how, &cuts, size, long) };
            unsafe { base.RemoveVisual(&holder)? };
            unsafe { self.dev.Commit()? };
            let end = Instant::now() + if made.is_ok() { Duration::from_secs_f32(long) } else { Duration::ZERO };
            return made.map(|()| Some(Leaving { stage, canvas, fire: None, long, end }));
        }
        let animated = unsafe {
            (|| -> Result<()> {
                let m = self.dev.CreateMatrixTransform()?;
                let at = |t: f32| {
                    let [l, t, r, b] = apart(how, leave(t), [0.0, 0.0, w, h]);
                    [(r - l) / w, (b - t) / h, l, t]
                };
                for (k, (row, column)) in [(0, 0), (1, 1), (2, 0), (2, 1)].into_iter().enumerate() {
                    m.SetMatrixElement(row, column, &self.curve(long, |t| at(t)[k])?)?;
                }
                holder.SetTransform(&m)?;
                holder.cast::<IDCompositionVisual3>()?.SetOpacity(&self.curve(long, |t| 1.0 - smooth(t))?)?;
                Ok(self.dev.Commit()?)
            })()
        };
        let end = Instant::now() + if animated.is_ok() { Duration::from_secs_f32(long) } else { Duration::ZERO };
        animated.map(|()| Some(Leaving { stage, canvas, fire: None, long, end }))
    }

    /// The same picture many times, of each a part, and all go their ways.
    unsafe fn scatter(&self, canvas: &Canvas, base: &IDCompositionVisual2, how: Appear, cuts: &[[i32; 4]], size: (i32, i32), long: f32) -> Result<()> {
        unsafe {
            for (i, cut) in cuts.iter().enumerate() {
                let [l, t, r, b] = cut.map(|v| v as f32);
                let (inner, holder) = (self.dev.CreateVisual()?, self.dev.CreateVisual()?);
                inner.SetContent(canvas.swap())?;
                inner.SetClip2(&rect(l, t, r - l, b - t))?;
                inner.SetOffsetX2(-l)?;
                inner.SetOffsetY2(-t)?;
                holder.AddVisual(&inner, true, None)?;
                base.AddVisual(&holder, false, None)?;
                let matrix = self.matrix(&holder, how)?;
                let way = |t: f32| piece(how, i, *cut, size, [0.0, 0.0], leave(t));
                for (k, e) in matrix.elements().iter().enumerate() {
                    matrix.animate(*e, &self.curve(long, |t| way(t).0[k])?)?;
                }
                holder.cast::<IDCompositionVisual3>()?.SetOpacity(&self.curve(long, |t| way(t).1)?)?;
            }
            Ok(())
        }
    }

    /// What moves a part of a window that breaks.
    unsafe fn matrix(&self, holder: &IDCompositionVisual2, how: Appear) -> Result<Matrix> {
        unsafe {
            holder.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
            if how == Appear::Fold {
                let m = self.dev.CreateMatrixTransform3D()?;
                holder.SetEffect(&m)?;
                return Ok(Matrix::Tapered(m));
            }
            let m = self.dev.CreateMatrixTransform()?;
            holder.SetTransform(&m)?;
            Ok(Matrix::Turned(m))
        }
    }

    /// Draw those that burn. True if there are any.
    fn burn(&self, ghosts: &mut [Leaving]) -> bool {
        let mut any = false;
        for g in ghosts {
            let Some(fire) = &mut g.fire else { continue };
            let t = fire.began.get_or_insert_with(Instant::now).elapsed().as_secs_f32() / g.long;
            any = true;
            if let Err(e) = g.canvas.alone(|| fire.draw(g.canvas.swap(), t.min(1.0))) {
                log::debug!("flames: {e:#}");
                (g.fire, g.end) = (None, Instant::now());
            }
        }
        any
    }

    /// Begin, taking over from `old`, which moved the same window.
    fn start(&mut self, job: Job, old: Option<Act>) -> Result<Act> {
        let window = HWND(job.window as _);
        // A window that turns around goes on from where it is.
        let sunk = old.as_ref().map(|a| a.sunk());
        let stage = match self.stage() {
            Ok(s) => s,
            Err(e) => {
                if let Some(o) = old {
                    self.finish(o);
                }
                return Err(e);
            }
        };
        let now = Instant::now();
        let mut act =
            Act { window, what: job.what, motion: job.motion, stage, strips: Vec::new(), hidden: None, began: now, length: Duration::ZERO, end: now, track: None };
        let mut old = old;
        if let Some(o) = &mut old {
            act.hidden = o.hidden.take();
        }
        let result = unsafe { self.show(&mut act, job.speed, sunk) };
        // Its picture goes once the new one is there.
        if let Some(o) = old {
            self.clear(o);
        }
        match result {
            Ok(()) => Ok(act),
            Err(e) => {
                // Counted out by whoever asked.
                act.hidden = None;
                self.clear_stage(act.stage, act.strips);
                Err(e)
            }
        }
    }

    /// Everything takes its new place at once: first pictures stand where the
    /// windows are, then the windows themselves go, unseen, and then the
    /// pictures follow them.
    fn shift(&mut self, all: Vec<Shift>, speed: f32, acts: &mut Vec<Act>) -> Result<()> {
        struct Going {
            act: Act,
            from: RECT,
            to: RECT,
            matrix: IDCompositionMatrixTransform,
            holder: IDCompositionVisual2,
            before: RECT,
        }
        // The same for all of it, should the setting change meanwhile.
        let how = curve();
        let mut going: Vec<Going> = Vec::new();
        let mut old_acts = Vec::new();
        let now = Instant::now();
        let force = |s: &Shift| unsafe {
            let r = s.to;
            let _ = SetWindowPos(HWND(s.window as _), None, r.left, r.top, r.right - r.left, r.bottom - r.top, QUIET);
        };
        for s in &all {
            let window = HWND(s.window as _);
            let mut old = acts.iter().position(|a| a.window == window).map(|i| acts.swap_remove(i));
            let made = (|| -> Result<Going> {
                let p = place(window).context("not there")?;
                let from = old.as_ref().and_then(|o| o.seen()).unwrap_or(p.seen);
                let stage = self.stage()?;
                let (w, h) = (p.seen.right - p.seen.left, p.seen.bottom - p.seen.top);
                let (x, y) = p.border;
                unsafe {
                    let over = stage.over;
                    let picture = self.dwm.picture(over, window, RECT { left: x, top: y, right: x + w, bottom: y + h }, (w, h), &self.dev)?;
                    let holder = self.dev.CreateVisual()?;
                    holder.AddVisual(&picture.visual, true, None)?;
                    stage.root.AddVisual(&holder, false, None)?;
                    let matrix = self.dev.CreateMatrixTransform()?;
                    holder.SetTransform(&matrix)?;
                    // The stage covers both places, also on two monitors.
                    let room = room(how, from, s.to);
                    pose(&matrix, (w, h), local(from, room))?;
                    self.dev.Commit()?;
                    SetWindowPos(over, Some(HWND_TOPMOST), room.left, room.top, room.right - room.left, room.bottom - room.top, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
                    let strip = Strip { _picture: picture, holder: holder.clone(), matrix: Matrix::Flat(matrix.clone()), rows: (0.0, h as f32) };
                    let act = Act {
                        window, what: Move::Glide(p), motion: Flow::Smooth, stage, strips: vec![strip], hidden: None,
                        began: now, length: Duration::ZERO, end: now, track: None,
                    };
                    Ok(Going { act, from, to: s.to, matrix, holder, before: p.all })
                }
            })();
            match made {
                Ok(mut g) => {
                    g.act.hidden = old.as_mut().and_then(|o| o.hidden.take());
                    going.push(g);
                }
                Err(e) => {
                    log::debug!("a window moves without a picture: {e:#}");
                    force(s);
                }
            }
            old_acts.extend(old);
        }
        unsafe {
            let _ = DwmFlush();
        }
        for o in old_acts {
            self.clear(o);
        }
        for g in &mut going {
            if g.act.hidden.is_none() {
                g.act.hidden = Hidden::new(g.act.window).inspect_err(|e| log::debug!("{e:#}")).ok();
            }
            force(&Shift { window: g.act.window.0 as isize, to: g.to });
        }
        // Programs take their time to follow.
        let asked = Instant::now();
        let there = |g: &Going| {
            let mut r = RECT::default();
            unsafe { GetWindowRect(g.act.window, &mut r) }.is_err() || r == g.to || (r != g.before && asked.elapsed() > Duration::from_millis(30))
        };
        while asked.elapsed() < Duration::from_millis(90) && !going.iter().all(there) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let length = length(speed);
        let mut ready = Vec::new();
        for mut g in going {
            let result = (|| -> Result<()> {
                let p = place(g.act.window).context("gone")?;
                let (w, h) = (p.seen.right - p.seen.left, p.seen.bottom - p.seen.top);
                let (x, y) = p.border;
                let room = room(how, g.from, g.to);
                unsafe {
                    let over = g.act.stage.over;
                    let picture = self.dwm.picture(over, g.act.window, RECT { left: x, top: y, right: x + w, bottom: y + h }, (w, h), &self.dev)?;
                    g.holder.AddVisual(&picture.visual, true, None)?;
                    g.holder.RemoveVisual(&g.act.strips[0]._picture.visual)?;
                    let (a, b) = (local(g.from, room), local(p.seen, room));
                    let size = (w as f32, h as f32);
                    let at = |t: f32| {
                        let [l, t, r, b] = glide(how, t, a, b);
                        [(r - l) / size.0, (b - t) / size.1, l, t]
                    };
                    for (k, (row, column)) in [(0, 0), (1, 1), (2, 0), (2, 1)].into_iter().enumerate() {
                        g.matrix.SetMatrixElement(row, column, &self.curve(length, |t| at(t)[k])?)?;
                    }
                    g.act.strips[0]._picture = picture;
                }
                g.act.track = Some((g.from, p.seen));
                Ok(())
            })();
            match result {
                Ok(()) => ready.push(g.act),
                Err(e) => {
                    log::debug!("a window cannot be followed: {e:#}");
                    g.act.hidden = None;
                    self.clear_stage(g.act.stage, g.act.strips);
                }
            }
        }
        unsafe { self.dev.Commit()? };
        let now = Instant::now();
        for mut a in ready {
            a.began = now;
            a.length = Duration::from_secs_f32(length);
            a.end = now + a.length + Duration::from_millis(12);
            acts.push(a);
        }
        Ok(())
    }

    /// The window is where it goes, or gone.
    fn finish(&mut self, mut act: Act) {
        if let Some(h) = &mut act.hidden {
            h.ready = act.motion == Flow::Genie && matches!(act.what, Move::Pour(..)) && unsafe { IsIconic(act.window) }.as_bool();
        }
        // The real one is back before its picture goes.
        act.hidden = None;
        if !matches!(act.what, Move::Pour(..)) {
            unsafe {
                let _ = DwmFlush();
            }
        }
        self.clear(act);
    }

    fn clear(&mut self, act: Act) {
        done(act.window.0 as isize);
        self.clear_stage(act.stage, act.strips);
    }

    fn clear_stage(&mut self, stage: Stage, strips: Vec<Strip>) {
        unsafe {
            let _ = ShowWindow(stage.over, SW_HIDE);
            let _ = stage.root.RemoveAllVisuals();
            let _ = self.dev.Commit();
        }
        drop(strips);
        if self.spare.len() < 3 {
            self.spare.push(stage);
        }
    }

    unsafe fn show(&mut self, act: &mut Act, speed: f32, sunk_by: Option<f32>) -> Result<()> {
        let (window, what, motion, over) = (act.window, act.what, act.motion, act.stage.over);
        let asked = Instant::now();
        // In its new place it would flash up before it gets there.
        if act.hidden.is_none() && !matches!(what, Move::Pour(..)) {
            act.hidden = Some(Hidden::new(window)?);
        }
        let here = |not: Option<Place>| -> Result<Place> {
            loop {
                if let Some(r) = place(window).filter(|r| Some(r.seen) != not.map(|n| n.seen)) {
                    return Ok(r);
                }
                ensure!(asked.elapsed() < Duration::from_millis(80), "the window did not appear");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let (from, to, point) = match what {
            Move::Pour(r, p) => (r, r, p),
            Move::Rise(p) => {
                let r = here(None)?;
                (r, r, p)
            }
            Move::Open(_) => {
                let r = here(None)?;
                (r, r, (0, 0))
            }
            Move::Glide(old) => {
                let r = here(Some(old))?;
                (old, r, (0, 0))
            }
        };
        let (x, y) = to.border;
        let (from, to) = (from.seen, to.seen);
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: (to.left + to.right) / 2, y: (to.top + to.bottom) / 2 }, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            ensure!(GetMonitorInfoW(monitor, &mut info).as_bool(), "no monitor");
            let m = info.rcMonitor;
            // The picture is as large as the window is now.
            let (w, h) = (to.right - to.left, to.bottom - to.top);
            let pours = motion == Flow::Genie && !matches!(what, Move::Glide(_) | Move::Open(_));
            // More strips are a finer curve, but each is work for the compositor.
            let count = if pours { (h / 36).clamp(12, 30) } else { 1 };
            let cuts = match what {
                Move::Open(a) => breaks::cuts(a, (w, h)),
                _ => Vec::new(),
            };
            for [l, t, r, b] in &cuts {
                let Move::Open(a) = what else { break };
                let p = self.dwm.picture(over, window, RECT { left: x + l, top: y + t, right: x + r, bottom: y + b }, (r - l, b - t), &self.dev).context("no picture")?;
                let holder = self.dev.CreateVisual()?;
                holder.AddVisual(&p.visual, true, None)?;
                act.stage.root.AddVisual(&holder, false, None)?;
                let matrix = self.matrix(&holder, a)?;
                act.strips.push(Strip { _picture: p, holder, matrix, rows: (0.0, 0.0) });
            }
            for i in if cuts.is_empty() { 0..count } else { 0..0 } {
                let (y0, y1) = (h * i / count, h * (i + 1) / count);
                // They overlap a little, or lines show between them.
                let more = if i + 1 < count { 2 } else { 0 };
                let p = self.dwm.picture(over, window, RECT { left: x, top: y + y0, right: x + w, bottom: y + y1 + more }, (w, y1 + more - y0), &self.dev).context("no picture")?;
                let holder = self.dev.CreateVisual()?;
                holder.AddVisual(&p.visual, true, None)?;
                act.stage.root.AddVisual(&holder, false, None)?;
                let matrix = if pours {
                    let m = self.dev.CreateMatrixTransform3D()?;
                    holder.SetEffect(&m)?;
                    holder.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
                    Matrix::Tapered(m)
                } else {
                    let m = self.dev.CreateMatrixTransform()?;
                    holder.SetTransform(&m)?;
                    Matrix::Flat(m)
                };
                act.strips.push(Strip { _picture: p, holder, matrix, rows: (y0 as f32, y1 as f32) });
            }
            let local = |r: RECT| [r.left - m.left, r.top - m.top, r.right - m.left, r.bottom - m.top].map(|v| v as f32);
            let (from, to) = (local(from), local(to));
            let point = ((point.0 - m.left) as f32, (point.1 - m.top) as f32);
            let (w, h) = (w as f32, h as f32);
            let how = curve();
            let first = sunk_by.map_or(0.0, |s| resume(how, what, motion, s));
            let whole = length(speed) * if let Move::Open(a) = what { if a == Appear::Burn { 1.0 } else { breaks::slower(a).min(1.7) } } else { 1.0 };
            let length = whole * (1.0 - first);
            let part = |t: f32| first + (1.0 - first) * t;
            // Scale and place of a strip at any time from 0 to 1.
            let path = |rows: (f32, f32), t: f32| -> [f32; 6] {
                let t = part(t);
                if pours {
                    let line = |y| row(y, sunk(how, what, motion, t), from, point);
                    return taper(w, rows.1 - rows.0, line(rows.0), line(rows.1));
                }
                let [l, top, r, b] = match what {
                    Move::Glide(_) => glide(how, t, from, to),
                    Move::Open(a) => apart(a, sunk(how, what, motion, t), to),
                    _ => shrink(sunk(how, what, motion, t), from, point),
                };
                [(r - l) / w, (b - top) / h, l, top, 0.0, 0.0]
            };
            let fades = !pours && !matches!(what, Move::Glide(_));
            let seen = |t: f32| 1.0 - smooth((sunk(how, what, motion, part(t)) - 0.3) / 0.7);
            let size = (w as i32, h as i32);
            let path = |i: usize, rows: (f32, f32), t: f32| match (what, cuts.get(i)) {
                (Move::Open(a), Some(c)) => piece(a, i, *c, size, [to[0], to[1]], sunk(how, what, motion, part(t))).0,
                _ => path(rows, t),
            };
            let seen = |i: usize, t: f32| match (what, cuts.get(i)) {
                (Move::Open(a), Some(c)) => piece(a, i, *c, size, [0.0; 2], sunk(how, what, motion, part(t))).1,
                _ => seen(t),
            };
            for (i, s) in act.strips.iter().enumerate() {
                let at = path(i, s.rows, 0.0);
                for (k, e) in s.matrix.elements().iter().enumerate() {
                    s.matrix.set(*e, at[k])?;
                }
                if fades {
                    s.holder.cast::<IDCompositionVisual3>()?.SetOpacity2(seen(i, 0.0))?;
                }
            }
            self.dev.Commit()?;
            // What has reached the end of its way is no longer seen.
            let end = if pours { m.top + point.1 as i32 } else { m.bottom };
            let _ = SetWindowPos(over, Some(HWND_TOPMOST), m.left, m.top, m.right - m.left, end - m.top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            if act.hidden.is_none() {
                act.hidden = Hidden::new(window).ok();
            }
            for (i, s) in act.strips.iter().enumerate() {
                for (k, e) in s.matrix.elements().iter().enumerate() {
                    s.matrix.animate(*e, &self.curve(length, |t| path(i, s.rows, t)[k])?)?;
                }
                if fades {
                    s.holder.cast::<IDCompositionVisual3>()?.SetOpacity(&self.curve(length, |t| seen(i, t))?)?;
                }
            }
            self.dev.Commit()?;
            let now = Instant::now();
            act.length = Duration::from_secs_f32(whole);
            act.began = now.checked_sub(act.length.mul_f32(first)).unwrap_or(now);
            // One picture later than the compositor, which begins at the next.
            act.end = now + Duration::from_secs_f32(length) + Duration::from_millis(12);
            Ok(())
        }
    }

    /// Something that changes over `length` seconds, for the compositor.
    unsafe fn curve(&self, length: f32, f: impl Fn(f32) -> f32) -> Result<IDCompositionAnimation> {
        const PARTS: usize = 24;
        let step = 1.0 / PARTS as f32;
        let h = length * step;
        // Per second, from just inside the part, so corners stay corners.
        let slope = |a: f32, b: f32| (f(b) - f(a)) / ((b - a) * length);
        let near = step * 0.02;
        unsafe {
            let curve = self.dev.CreateAnimation()?;
            for i in 0..PARTS {
                let (a, b) = (i as f32 * step, (i + 1) as f32 * step);
                let (p, q, v, u) = (f(a), f(b), slope(a, a + near), slope(b - near, b));
                let d = (q - p) / h;
                curve.AddCubic((a * length) as f64, p, v, (3.0 * d - 2.0 * v - u) / h, (v + u - 2.0 * d) / (h * h))?;
            }
            curve.End(length as f64, f(1.0))?;
            Ok(curve)
        }
    }
}


/// Moves a window and nothing else, without waiting for its program.
pub const QUIET: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(SWP_NOZORDER.0 | SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0 | SWP_ASYNCWINDOWPOS.0);

fn sides(r: RECT) -> [f32; 4] {
    [r.left, r.top, r.right, r.bottom].map(|v| v as f32)
}

/// As seen from the corner of `room`.
fn local(r: RECT, room: RECT) -> [f32; 4] {
    [r.left - room.left, r.top - room.top, r.right - room.left, r.bottom - room.top].map(|v| v as f32)
}

fn around(a: RECT, b: RECT) -> RECT {
    RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

/// Everywhere a window comes by on its way, also when it goes too far.
fn room(how: Curve, from: RECT, to: RECT) -> RECT {
    if how != Curve::Bounce {
        return around(from, to);
    }
    let past = |a: i32, b: i32| {
        let more = (b - a) as f32 * PAST;
        b + if more < 0.0 { more.floor() } else { more.ceil() } as i32
    };
    let far = RECT { left: past(from.left, to.left), top: past(from.top, to.top), right: past(from.right, to.right), bottom: past(from.bottom, to.bottom) };
    around(around(from, to), far)
}

/// Put a picture of this size there.
unsafe fn pose(m: &IDCompositionMatrixTransform, (w, h): (i32, i32), [l, t, r, b]: [f32; 4]) -> windows_core::Result<()> {
    unsafe {
        m.SetMatrixElement2(0, 0, (r - l) / w as f32)?;
        m.SetMatrixElement2(1, 1, (b - t) / h as f32)?;
        m.SetMatrixElement2(2, 0, l)?;
        m.SetMatrixElement2(2, 1, t)
    }
}

/// Quick at once, then a long soft end.
fn arrive(how: Curve, t: f32) -> f32 {
    let left = 1.0 - t.clamp(0.0, 1.0);
    match how {
        Curve::Smooth => 1.0 - left.powi(4),
        Curve::Quick => 1.0 - left.powi(6),
        // There halfway, then a little too far (see `PAST`), and back.
        Curve::Bounce => 1.0 + left * left * (1.0 - 2.0 * left),
    }
}

/// Sets off at once and speeds away.
fn leave(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * (0.4 + 0.6 * t)
}

/// How far into the taskbar a window is at time `t` of its way, 0 to 1.
fn sunk(how: Curve, what: Move, motion: Flow, t: f32) -> f32 {
    match (what, motion) {
        (Move::Open(_), _) => 1.0 - arrive(how, t),
        (Move::Rise(_), Flow::Genie) => (1.0 - t).powi(2),
        (Move::Rise(_), Flow::Smooth) => 1.0 - arrive(how, t),
        (_, Flow::Genie) => t,
        (_, Flow::Smooth) => leave(t),
    }
}

/// The time at which a window is that far.
fn resume(how: Curve, what: Move, motion: Flow, far: f32) -> f32 {
    if matches!(what, Move::Glide(_)) {
        return 0.0;
    }
    let up = matches!(what, Move::Rise(_) | Move::Open(_));
    let (mut a, mut b) = (0.0, 1.0);
    for _ in 0..16 {
        let t = (a + b) / 2.0;
        if (sunk(how, what, motion, t) < far) != up { a = t } else { b = t }
    }
    // Never all of it: something should be seen to move.
    f32::min(a, 0.85)
}

/// A window on its way into the taskbar: 0 is in place, 1 is gone.
fn shrink(t: f32, from: [f32; 4], to: (f32, f32)) -> [f32; 4] {
    let (w, h) = (from[2] - from[0], from[3] - from[1]);
    let small = NECK * 2.0 / w.max(1.0);
    let scale = 1.0 + (small - 1.0) * t;
    let x = (from[0] + from[2]) / 2.0 * (1.0 - t) + to.0 * t;
    let bottom = from[3] + (to.1 - from[3]) * t;
    [x - w * scale / 2.0, bottom - h * scale, x + w * scale / 2.0, bottom]
}

/// A part of a window that breaks, in the order of its matrix, and how much of
/// it one sees: 0 is in place, 1 is gone.
fn piece(how: Appear, i: usize, cut: [i32; 4], size: (i32, i32), at: [f32; 2], t: f32) -> ([f32; 6], f32) {
    let (w, h) = (size.0 as f32, size.1 as f32);
    if how != Appear::Fold {
        let (mut m, seen) = breaks::part(how, i, cut, (w, h), t);
        (m[4], m[5]) = (m[4] + at[0], m[5] + at[1]);
        return (m, seen);
    }
    let line = |n: usize, y: i32| {
        let (l, r, down) = breaks::crease(y as f32 / h, n, (w, h), t);
        (l + at[0], r + at[0], down + at[1])
    };
    (taper(w, (cut[3] - cut[1]) as f32, line(i, cut[1]), line(i + 1, cut[3])), breaks::fold_seen(t))
}

/// A window that opens or closes: 0 is in place, 1 is gone.
fn apart(how: Appear, t: f32, [l, top, r, b]: [f32; 4]) -> [f32; 4] {
    let (small, down) = match how {
        Appear::Pop => (0.12, 0.0),
        Appear::Slide => (0.03, BELOW as f32 * 0.9),
        Appear::Zoom => (-0.28, 0.0),
        _ => (0.0, 0.0),
    };
    let (x, y) = ((r - l) * small / 2.0 * t, (b - top) * small / 2.0 * t);
    [l + x, top + y + down * t, r - x, b - y + down * t]
}

/// Between two places, quick at first and soft at the end.
fn glide(how: Curve, t: f32, from: [f32; 4], to: [f32; 4]) -> [f32; 4] {
    let at = arrive(how, t);
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * at)
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_core::HSTRING;

    #[test]
    fn tapered_strips_meet_their_corners() {
        let (a, b) = ((100.0, 900.0, 300.0), (350.0, 420.0, 340.0));
        let m = taper(800.0, 36.0, a, b);
        let put = |x: f32, y: f32| {
            let far = y * m[5] + 1.0;
            ((x * m[0] + y * m[1] + m[2]) / far, (y * m[3] + m[4]) / far)
        };
        for ((x, y), want) in [((0.0, 0.0), (100.0, 300.0)), ((800.0, 0.0), (900.0, 300.0)), ((0.0, 36.0), (350.0, 340.0)), ((800.0, 36.0), (420.0, 340.0))] {
            let got = put(x, y);
            assert!((got.0 - want.0).abs() < 0.1 && (got.1 - want.1).abs() < 0.1, "{got:?} not {want:?}");
        }
    }

    #[test]
    fn rows_start_in_place_and_end_in_the_taskbar() {
        let from = [100.0, 50.0, 900.0, 650.0];
        let to = (300.0, 1080.0);
        assert_eq!(row(0.0, 0.0, from, to), (100.0, 900.0, 50.0));
        assert_eq!(row(600.0, 0.0, from, to).2, 650.0);
        let (l, r, y) = row(0.0, 1.0, from, to);
        assert!(y >= to.1 && (l - 278.0).abs() < 0.01 && (r - 322.0).abs() < 0.01);
        // Rows stay in order.
        assert!((0..20).all(|t| row(10.0, t as f32 / 20.0, from, to).2 > row(4.0, t as f32 / 20.0, from, to).2));
    }

    #[test]
    fn shrinking_starts_in_place_and_ends_at_the_button() {
        let from = [100.0, 50.0, 900.0, 650.0];
        assert_eq!(shrink(leave(0.0), from, (300.0, 1080.0)), from);
        let [l, t, r, b] = shrink(leave(1.0), from, (300.0, 1080.0));
        assert!(((l + r) / 2.0 - 300.0).abs() < 0.1 && (r - l - 2.0 * NECK).abs() < 0.1 && b == 1080.0 && t > 1000.0);
    }

    #[test]
    fn turning_around_goes_on_from_there() {
        for (how, motion) in [Curve::Smooth, Curve::Quick, Curve::Bounce].into_iter().flat_map(|h| [(h, Flow::Smooth), (h, Flow::Genie)]) {
            for what in [Move::Rise((0, 0)), Move::Pour(Place { seen: RECT::default(), all: RECT::default(), border: (0, 0) }, (0, 0))] {
                for far in [0.2, 0.5, 0.7] {
                    assert!((sunk(how, what, motion, resume(how, what, motion, far)) - far).abs() < 0.01, "{how:?} {what:?} {motion:?} {far}");
                }
            }
        }
    }

    #[test]
    fn what_a_window_was_fits_on_it() {
        for b in [Before::Solid, Before::Layered { key: 0xffeedd, alpha: 200, flags: 3 }] {
            assert_eq!(Before::unpack(b.pack()), b);
        }
    }

    #[test]
    fn opening_ends_in_place_and_closing_stays_on_its_stage() {
        let at = [100.0, 50.0, 900.0, 650.0];
        for how in [Appear::Pop, Appear::Slide, Appear::Fade] {
            assert_eq!(apart(how, sunk(Curve::Smooth, Move::Open(how), Flow::Genie, 1.0), at), at);
            let [l, t, r, b] = apart(how, 1.0, at);
            assert!(l >= 100.0 && t >= 50.0 && r <= 900.0 && b <= 650.0 + BELOW as f32, "{how:?}");
        }
    }

    /// Every way to open and close on the second monitor, with a window of our
    /// own, filmed into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn film_of_opening_and_closing() {
        use crate::{geom::Rect, snip};
        unsafe {
            use windows::Win32::UI::HiDpi::*;
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let m = crate::platform::monitors().into_iter().find(|m| !m.primary).expect("a second monitor").rect;
            let (x, y, w, h) = (m.l + 1200, m.t + 300, 640, 400);
            let look = Rect::new(x - 160, y - 160, x + w + 160, y + h + 240);
            let (lw, lh) = (look.w() as u32, look.h() as u32);
            // A calm background, and a window with something to see.
            let ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let back = CreateWindowExW(ex | WS_EX_TOPMOST, w!("STATIC"), None, WS_POPUP | WS_VISIBLE | WINDOW_STYLE(5), look.l, look.t, lw as i32, lh as i32, None, None, None, None).unwrap();
            prepare();
            for how in [Appear::Pop, Appear::Zoom, Appear::Fold, Appear::Shatter, Appear::Burn, Appear::Glitch] {
                let text = HSTRING::from("The quick brown fox jumps over the lazy dog. ".repeat(60));
                let win = CreateWindowExW(ex | WS_EX_TOPMOST, w!("STATIC"), &text, WS_OVERLAPPEDWINDOW | WS_VISIBLE, x, y, w, h, None, None, None, None).unwrap();
                let pump = || {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                };
                let film = |took: &mut Vec<(u128, Vec<u8>)>, long: u64, began: Instant| {
                    while began.elapsed() < Duration::from_millis(long) {
                        pump();
                        let at = began.elapsed().as_millis();
                        took.push((at, snip::copy(look).unwrap()));
                        std::thread::sleep(Duration::from_millis(8));
                    }
                };
                for _ in 0..20 {
                    pump();
                    std::thread::sleep(Duration::from_millis(5));
                }
                let (mut open, mut close) = (Vec::new(), Vec::new());
                let began = Instant::now();
                assert!(play(win.0 as isize, Move::Open(how), 50, Flow::Smooth));
                film(&mut open, 1300, began);
                let px = snip::copy(Rect::new(x, y, x + w, y + h)).unwrap();
                ghost(Ghost { window: win.0 as isize, at: RECT { left: x, top: y, right: x + w, bottom: y + h }, px, round: 8.0 });
                std::thread::sleep(Duration::from_millis(250));
                let _ = DestroyWindow(win);
                let began = Instant::now();
                vanish(win.0 as isize, how, 50);
                film(&mut close, 1100, began);
                let long = (LENGTH / 0.5 * 1000.0 * breaks::slower(how)) as u128;
                let mut sheet = image::RgbaImage::new(6 * lw / 2, 2 * lh / 2);
                for (row, (film, long)) in [(open, long.min((LENGTH * 3400.0) as u128)), (close, long * 7 / 10)].into_iter().enumerate() {
                    for n in 0..6u32 {
                        let want = long * n as u128 / 5 + 20;
                        let Some((_, px)) = film.iter().min_by_key(|f| f.0.abs_diff(want)) else { continue };
                        for v in 0..lh / 2 {
                            for u in 0..lw / 2 {
                                let i = ((v * 2 * lw + u * 2) * 4) as usize;
                                sheet.put_pixel(n * lw / 2 + u, row as u32 * lh / 2 + v, image::Rgba([px[i + 2], px[i + 1], px[i], 255]));
                            }
                        }
                    }
                    println!("{how:?}: {} pictures", film.len());
                }
                sheet.save(dir.join(format!("film_{how:?}.png"))).unwrap();
            }
            let _ = DestroyWindow(back);
        }
    }

    #[test]
    fn only_bars_at_the_bottom_are_poured_into() {
        let m = RECT { left: 1920, top: 0, right: 4480, bottom: 1440 };
        assert!(low((3000, 1420), m) && !low((3000, 20), m) && !low((1940, 700), m));
    }

    #[test]
    fn gliding_starts_and_ends_in_place() {
        let (a, b) = ([10.0, 20.0, 300.0, 200.0], [0.0, 0.0, 1920.0, 1032.0]);
        for how in [Curve::Smooth, Curve::Quick, Curve::Bounce] {
            assert_eq!((glide(how, 0.0, a, b), glide(how, 1.0, a, b)), (a, b));
        }
    }

    #[test]
    fn bouncing_is_never_cut_off() {
        let (a, b) = (RECT { left: 100, top: 900, right: 500, bottom: 1000 }, RECT { left: 700, top: 10, right: 1900, bottom: 1030 });
        for (from, to) in [(a, b), (b, a)] {
            let r = sides(room(Curve::Bounce, from, to));
            let way: Vec<[f32; 4]> = (0..=200).map(|t| glide(Curve::Bounce, t as f32 / 200.0, sides(from), sides(to))).collect();
            assert!(way.iter().all(|w| w[0] >= r[0] && w[1] >= r[1] && w[2] <= r[2] && w[3] <= r[3]));
        }
        let most = (0..=300).map(|t| arrive(Curve::Bounce, t as f32 / 300.0)).fold(0.0, f32::max);
        assert!(most > 1.03 && most <= 1.0 + PAST + 1e-5, "{most}");
        assert_eq!(room(Curve::Smooth, a, b), around(a, b));
    }
}
