//! The wallpaper picker: hold a key and scroll on the desktop, let go to take
//! the one in the middle. A click takes the card under the cursor, a right
//! click changes nothing. Opened by a shortcut it stays until one of those, or
//! Enter or Esc.
//!
//! Two threads: one watches the held key and the wheel and must always answer
//! at once, the other draws. Closed, the picker owns no graphics memory.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Condvar, LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::Direct2D::{Common::*, *},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{Interface, w};
use windows_numerics::Matrix3x2;

use crate::{
    cmd::{self, Cmd},
    config::{self, Hold},
    geom::Rect,
    island::Spring,
    paint::{Align, Canvas, WHITE, faded, rect},
    platform,
};

/// Give the graphics memory back this long after the last use.
const KEEP: Duration = Duration::from_secs(15);
const ZOOM: f32 = 0.42;
/// How long to wait for the real wallpaper behind the enlarged picture.
const PATIENCE: Duration = Duration::from_millis(1500);

#[derive(Clone)]
pub struct Card {
    pub source: String,
    pub title: String,
    /// Best first.
    pub pictures: Vec<PathBuf>,
}

pub struct Deck {
    pub monitor: String,
    pub area: Rect,
    pub cards: Vec<Card>,
    pub now: usize,
    /// Nothing is in front of the desktop, so the card may fill the screen.
    pub free: bool,
    pub look: config::Picker,
}

static DECK: Mutex<Option<Deck>> = Mutex::new(None);
static HOLD: Mutex<(Hold, bool)> = Mutex::new((Hold::Off, false));
static OPEN: AtomicBool = AtomicBool::new(false);
/// Wheel turns nobody has looked at yet; 120 is one notch.
static TURNS: AtomicI32 = AtomicI32::new(0);
/// Opened by a shortcut: stays without a held key.
static STICKY: AtomicBool = AtomicBool::new(false);
/// 0 takes the one in the middle, 1 is a left click, 2 closes.
static CLICK: Mutex<Option<(u8, i32, i32)>> = Mutex::new(None);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static WAKE: LazyLock<usize> =
    LazyLock::new(|| unsafe { CreateEventW(None, false, false, None).expect("event").0 as usize });
/// The chosen wallpaper is on screen, below the picker.
static ARRIVED: AtomicBool = AtomicBool::new(false);

fn wake() {
    unsafe {
        let _ = SetEvent(HANDLE(*WAKE as _));
    }
}

/// Which key to watch, and whether any desktop is in sight to scroll on.
pub fn configure(hold: Option<Hold>, seen: Option<bool>) {
    static START: Once = Once::new();
    let mut now = HOLD.lock().unwrap();
    let new = (hold.unwrap_or(now.0), seen.unwrap_or(now.1));
    if *now == new {
        return;
    }
    *now = new;
    drop(now);
    START.call_once(|| {
        std::thread::spawn(watch);
        std::thread::spawn(|| {
            if let Err(e) = run() {
                log::error!("picker: {e:#}");
            }
        });
    });
    nudge();
}

/// The engine's answer to [`Cmd::Pick`].
pub fn show(deck: Deck) {
    if deck.cards.is_empty() {
        return cancel();
    }
    *DECK.lock().unwrap() = Some(deck);
    wake();
}

/// From the shortcut and the command line: open, or steer what is open.
pub fn command(word: &str) {
    if !OPEN.load(SeqCst) {
        if word == "open"
            && let Some(at) = platform::cursor()
            && HOOK_THREAD.load(SeqCst) != 0
        {
            STICKY.store(true, SeqCst);
            OPEN.store(true, SeqCst);
            nudge();
            cmd::send(Cmd::Pick(at));
        }
        return;
    }
    match word {
        "next" => drop(TURNS.fetch_sub(120, SeqCst)),
        "previous" => drop(TURNS.fetch_add(120, SeqCst)),
        "take" => *CLICK.lock().unwrap() = Some((0, 0, 0)),
        _ => *CLICK.lock().unwrap() = Some((2, 0, 0)),
    }
}

/// Have the hook thread look again now.
fn nudge() {
    unsafe {
        let _ = PostThreadMessageW(HOOK_THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// There is nothing to choose from.
pub fn cancel() {
    TURNS.store(0, SeqCst);
    STICKY.store(false, SeqCst);
    OPEN.store(false, SeqCst);
}

/// The picker covers the screen until the engine calls this.
pub fn arrived() {
    ARRIVED.store(true, SeqCst);
    wake();
}

fn held() -> bool {
    if STICKY.load(SeqCst) {
        return true;
    }
    let vk = match HOLD.lock().unwrap().0 {
        Hold::Alt => VK_MENU,
        Hold::Ctrl => VK_CONTROL,
        Hold::Shift => VK_SHIFT,
        Hold::Win => VK_LWIN,
        Hold::Off => return false,
    };
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

/// Look at the key now and then while there is a desktop, and listen to the
/// mouse only while it is down, so the mouse is never slowed otherwise.
fn watch() {
    unsafe {
        HOOK_THREAD.store(GetCurrentThreadId(), SeqCst);
        // A late answer makes the cursor stutter.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let mut hook: Option<HHOOK> = None;
        loop {
            let (hold, seen) = *HOLD.lock().unwrap();
            let open = OPEN.load(SeqCst);
            let idle = !open && (hold == Hold::Off || !seen);
            let want = !idle && (open || (held() && platform::cursor_on_desktop().is_some()));
            match (want, hook) {
                (true, None) => {
                    hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), None, 0).ok();
                    // The first turn of the wheel is probably next.
                    wake();
                }
                (false, Some(h)) => {
                    let _ = UnhookWindowsHookEx(h);
                    hook = None;
                }
                _ => {}
            }
            let wait = if idle { INFINITE } else { 40 };
            MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
        }
    }
}

unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let open = OPEN.load(SeqCst);
            match wp.0 as u32 {
                WM_MOUSEWHEEL if held() => {
                    let at = if open { Some((0, 0)) } else { platform::cursor_on_desktop() };
                    if let Some(at) = at {
                        TURNS.fetch_add((info.mouseData >> 16) as i16 as i32, SeqCst);
                        if !OPEN.swap(true, SeqCst) {
                            cmd::send(Cmd::Pick(at));
                            // An unused key, so letting go opens no menu.
                            keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                            keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                        }
                        wake();
                        return LRESULT(1);
                    }
                }
                b @ (WM_LBUTTONDOWN | WM_RBUTTONDOWN) if open => {
                    let kind = if b == WM_LBUTTONDOWN { 1 } else { 2 };
                    *CLICK.lock().unwrap() = Some((kind, info.pt.x, info.pt.y));
                    wake();
                    return LRESULT(1);
                }
                WM_LBUTTONUP | WM_RBUTTONUP if open => return LRESULT(1),
                _ => {}
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

/// Pictures to load, the most wanted first, and the ones that are ready.
#[derive(Default)]
struct Loads {
    wanted: Vec<(usize, Vec<PathBuf>)>,
    ready: Vec<(usize, Option<image::RgbaImage>)>,
    on: bool,
}

static LOADS: Mutex<Loads> = Mutex::new(Loads { wanted: Vec::new(), ready: Vec::new(), on: false });
static MORE: Condvar = Condvar::new();

fn load() {
    let mut l = LOADS.lock().unwrap();
    while l.on {
        if l.wanted.is_empty() {
            l = MORE.wait(l).unwrap();
            continue;
        }
        let (i, files) = l.wanted.remove(0);
        drop(l);
        let picture = files.iter().find_map(|f| {
            let mut p = image::ImageReader::open(f).ok()?.with_guessed_format().ok()?.decode().ok()?.into_rgba8();
            for px in p.as_chunks_mut::<4>().0 {
                (px[0], px[2], px[3]) = (px[2], px[0], 255);
            }
            Some(p)
        });
        l = LOADS.lock().unwrap();
        l.ready.push((i, picture));
        wake();
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Shape {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    /// Sideways per pixel of height.
    lean: f32,
}

impl Shape {
    fn mix(self, to: Shape, t: f32) -> Shape {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Shape {
            x: m(self.x, to.x),
            y: m(self.y, to.y),
            w: m(self.w, to.w),
            h: m(self.h, to.h),
            radius: m(self.radius, to.radius),
            lean: m(self.lean, to.lean),
        }
    }

    fn holds(&self, x: f32, y: f32) -> bool {
        let (dx, dy) = (x - self.x, y - self.y);
        (dx + self.lean * dy).abs() < self.w / 2.0 && dy.abs() < self.h / 2.0
    }
}

/// Sizes that follow from the monitor and the settings.
#[derive(Clone, Copy)]
struct Layout {
    middle: (f32, f32),
    tall: f32,
    wide: f32,
    narrow: f32,
    gap: f32,
    lean: f32,
}

impl Layout {
    fn new(area: Rect, look: &config::Picker) -> Self {
        let tall = area.h() as f32 * 0.32 * look.size.clamp(50, 180) as f32 / 100.0;
        // Never wider than half the screen, for tall monitors.
        let tall = tall.min(area.w() as f32 * 0.5 * 9.0 / 16.0);
        Self {
            middle: (area.w() as f32 / 2.0, area.h() as f32 * 0.48),
            tall,
            wide: tall * 16.0 / 9.0,
            narrow: tall * 0.36,
            gap: tall * 0.035,
            lean: (look.slant.min(25) as f32).to_radians().tan(),
        }
    }

    /// Width of a card `d` places from the middle.
    fn width(&self, d: f32) -> f32 {
        let t = (1.0 - d.abs()).clamp(0.0, 1.0);
        self.narrow + (self.wide - self.narrow) * t * t * (3.0 - 2.0 * t)
    }

    /// Cards around position `p`: place and shape, for as far as the screen goes.
    fn cards(&self, p: f32) -> Vec<(i64, Shape)> {
        let k = p.floor() as i64;
        let width = |i: i64| self.width(i as f32 - p);
        let step = |a: i64, b: i64| (width(a) + width(b)) / 2.0 + self.gap;
        // The point between two cards that is in the middle of the screen now.
        let start = self.middle.0 - (p - k as f32) * step(k, k + 1);
        let shape = |i, x| {
            (i, Shape { x, y: self.middle.1, w: width(i), h: self.tall, radius: self.tall * 0.05, lean: self.lean })
        };
        let edge = self.middle.0 * 2.0 + self.wide;
        let mut out = vec![shape(k, start)];
        for way in [-1, 1] {
            let (mut i, mut x) = (k, start);
            while x > -self.wide && x < edge {
                x += way as f32 * step(i, i + way);
                i += way;
                out.push(shape(i, x));
            }
        }
        out
    }
}

/// Which card is at `i`, if any. A long row goes round, a short one ends.
fn wrap(i: i64, count: usize) -> Option<usize> {
    if count >= ROUND { Some(i.rem_euclid(count as i64) as usize) } else { usize::try_from(i).ok().filter(|i| *i < count) }
}
const ROUND: usize = 24;

enum Phase {
    Choosing,
    /// The chosen card grows until it fills the screen; then the rest fades.
    Taking { from: Shape, since: Instant, covered: Option<Instant> },
    /// Everything fades away.
    Leaving,
}

struct Session {
    deck: Deck,
    layout: Layout,
    at: Spring,
    /// Where the wheel points; between cards on a touchpad.
    turned: f32,
    shown: Spring,
    phase: Phase,
    chosen: i64,
}

struct Picker {
    hwnd: HWND,
    canvas: Option<(Canvas, Rect)>,
    pictures: HashMap<usize, Option<ID2D1BitmapBrush>>,
    session: Option<Session>,
    used: Instant,
}

impl Picker {
    fn prepare(&mut self, area: Rect) -> Result<()> {
        if self.canvas.as_ref().is_some_and(|(c, a)| *a == area && !c.lost()) {
            return Ok(());
        }
        self.pictures.clear();
        self.canvas = None;
        unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), area.l, area.t, area.w(), area.h(), SWP_NOACTIVATE)? };
        self.canvas = Some((Canvas::new(self.hwnd, (area.w() as u32, area.h() as u32), 1.0)?, area));
        Ok(())
    }

    fn begin(&mut self, deck: Deck) -> Result<()> {
        self.prepare(deck.area)?;
        self.pictures.clear();
        {
            let mut l = LOADS.lock().unwrap();
            (l.wanted, l.ready) = (Vec::new(), Vec::new());
            if !std::mem::replace(&mut l.on, true) {
                for _ in 0..3 {
                    std::thread::spawn(load);
                }
            }
        }
        *CLICK.lock().unwrap() = None;
        self.session = Some(Session {
            layout: Layout::new(deck.area, &deck.look),
            at: Spring::new(deck.now as f32),
            turned: deck.now as f32,
            shown: Spring { to: 1.0, ..Spring::new(0.0) },
            phase: Phase::Choosing,
            chosen: deck.now as i64,
            deck,
        });
        Ok(())
    }

    /// One frame. False when the picker is done.
    fn frame(&mut self, seconds: f32) -> Result<bool> {
        let Some((canvas, area)) = &self.canvas else { return Ok(false) };
        let Some(s) = &mut self.session else { return Ok(false) };
        let count = s.deck.cards.len();
        let turns = TURNS.swap(0, SeqCst);
        if let Phase::Choosing = s.phase {
            s.turned -= turns as f32 / 120.0;
            if count < ROUND {
                s.turned = s.turned.clamp(0.0, count as f32 - 1.0);
            }
            s.at.to = s.turned.round();
            let click = CLICK.lock().unwrap().take();
            let mut take = (!held()).then_some(s.at.to as i64);
            let mut cancel = false;
            match click {
                Some((1, x, y)) => {
                    let (x, y) = ((x - area.l) as f32, (y - area.t) as f32);
                    let cards = s.layout.cards(s.at.at);
                    take = cards.iter().find(|c| c.1.holds(x, y) && wrap(c.0, count).is_some()).map(|c| c.0);
                    cancel = take.is_none();
                }
                Some((0, ..)) => take = Some(s.at.to as i64),
                Some(_) => cancel = true,
                None => {}
            }
            if cancel {
                s.phase = Phase::Leaving;
            } else if let Some(i) = take {
                s.chosen = i;
                s.at.to = i as f32;
                let card = wrap(i, count).context("no card there")?;
                if card == s.deck.now {
                    s.phase = Phase::Leaving;
                } else {
                    let zoom = s.deck.free && s.deck.look.zoom && matches!(self.pictures.get(&card), Some(Some(_)));
                    if zoom {
                        let from = s.layout.cards(s.at.at).into_iter().find(|c| c.0 == i).map(|c| c.1);
                        let from = from.context("the card is out of sight")?;
                        s.phase = Phase::Taking { from, since: Instant::now(), covered: None };
                        ARRIVED.store(false, SeqCst);
                    } else {
                        s.phase = Phase::Leaving;
                    }
                    if !zoom {
                        choose(s, card, false);
                    }
                }
            }
        }
        if let Phase::Leaving = s.phase {
            s.shown.to = 0.0;
        }
        s.at.step(seconds);
        s.shown.step(seconds);

        // Pictures for what is in sight, and a little beyond.
        let around = s.layout.cards(s.at.at);
        let mut near: Vec<(i64, usize)> = around.iter().filter_map(|c| Some((c.0, wrap(c.0, count)?))).collect();
        for e in [near.iter().map(|n| n.0).min(), near.iter().map(|n| n.0).max()].into_iter().flatten() {
            near.extend((e - 4..=e + 4).filter_map(|i| Some((i, wrap(i, count)?))));
        }
        near.sort_by_key(|n| ((n.0 as f32 - s.at.to).abs() * 16.0) as i32);
        {
            let mut l = LOADS.lock().unwrap();
            for (i, p) in std::mem::take(&mut l.ready) {
                let brush = p.and_then(|p| canvas.picture(p.as_raw(), p.width(), p.height()).ok());
                if let Some(b) = brush.as_ref().and_then(|b| b.cast::<ID2D1BitmapBrush1>().ok()) {
                    unsafe { b.SetInterpolationMode1(D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC) };
                }
                self.pictures.insert(i, brush);
            }
            l.wanted.clear();
            for (_, i) in near {
                if !self.pictures.contains_key(&i) && !l.wanted.iter().any(|w| w.0 == i) {
                    l.wanted.push((i, s.deck.cards[i].pictures.clone()));
                }
            }
            if !l.wanted.is_empty() {
                MORE.notify_all();
            }
        }
        if self.pictures.len() > 60 {
            let keep: Vec<usize> = around.iter().filter_map(|c| wrap(c.0, count)).collect();
            self.pictures.retain(|i, _| keep.contains(i));
        }

        let size = (area.w() as f32, area.h() as f32);
        let mut start = None;
        if let Phase::Taking { since, covered, .. } = &mut s.phase
            && since.elapsed().as_secs_f32() >= ZOOM
            && covered.is_none()
        {
            // Nobody sees the desktop now: the time to change it.
            *covered = Some(Instant::now());
            start = wrap(s.chosen, count);
        }
        canvas.frame(|| draw(canvas, s, &around, &self.pictures, size))?;
        if let Some(card) = start {
            choose(s, card, true);
        }
        Ok(match &s.phase {
            Phase::Leaving => s.shown.at > 0.01,
            Phase::Taking { covered: Some(c), .. } => {
                let ready = ARRIVED.load(SeqCst) || c.elapsed() > PATIENCE;
                if ready && s.shown.to == 1.0 {
                    s.shown.to = 0.0;
                }
                s.shown.to == 1.0 || s.shown.at > 0.01
            }
            _ => true,
        })
    }

    fn end(&mut self) {
        self.session = None;
        TURNS.store(0, SeqCst);
        STICKY.store(false, SeqCst);
        OPEN.store(false, SeqCst);
        self.used = Instant::now();
        self.pictures.clear();
        let mut l = LOADS.lock().unwrap();
        *l = Loads::default();
        MORE.notify_all();
    }
}

/// Tell the engine. `covered`: the picker hides the change.
fn choose(s: &Session, card: usize, covered: bool) {
    cmd::send(Cmd::Take {
        source: s.deck.cards[card].source.clone(),
        monitor: s.deck.monitor.clone(),
        back: (s.chosen as f32) < s.deck.now as f32,
        covered,
    });
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 8.0 * t.powi(4) } else { 1.0 - (-2.0 * t + 2.0).powi(4) / 2.0 }
}

fn draw(
    c: &Canvas,
    s: &Session,
    around: &[(i64, Shape)],
    pictures: &HashMap<usize, Option<ID2D1BitmapBrush>>,
    (w, h): (f32, f32),
) -> Result<()> {
    let shown = s.shown.at.clamp(0.0, 1.0);
    let grown = match &s.phase {
        Phase::Taking { since, .. } => ease(since.elapsed().as_secs_f32() / ZOOM),
        _ => 0.0,
    };
    let others = shown * (1.0 - grown * 2.5).clamp(0.0, 1.0);
    let dark = D2D1_COLOR_F { r: 0.02, g: 0.02, b: 0.03, a: s.deck.look.dim.min(90) as f32 / 100.0 };
    if others > 0.0 {
        c.pill(rect(0.0, 0.0, w, h), 0.0, faded(dark, others))?;
    }
    let count = s.deck.cards.len();
    let paint = |i: i64, shape: Shape, alpha: f32| -> Result<()> {
        let Some(card) = wrap(i, count) else { return Ok(()) };
        // How much this one is the chosen one.
        let near = (1.0 - (i as f32 - s.at.at).abs()).clamp(0.0, 1.0).max(grown);
        let brush = pictures.get(&card).and_then(|b| b.as_ref());
        self::card(c, shape, brush, alpha, 0.5 * (1.0 - near))?;
        if near > 0.0 && grown == 0.0 && brush.is_none() {
            let r = rect(shape.x - shape.w / 2.0, shape.y - 20.0, shape.w, 40.0);
            c.text("No preview", shape.h * 0.05, false, Align::Center, r, faded(WHITE, 0.6 * alpha * near))?;
        }
        Ok(())
    };
    // They rise into place one after another, from the middle out.
    for (i, shape) in around {
        let taken = *i == s.chosen && grown > 0.0;
        if others <= 0.0 || taken {
            continue;
        }
        let far = (*i as f32 - s.at.at).abs();
        let own = ((shown * (1.0 + far * 0.12)) - far * 0.12).clamp(0.0, 1.0);
        let shape = Shape { y: shape.y + (1.0 - own) * h * 0.06, ..*shape };
        paint(*i, shape, own.min(others))?;
    }
    if let Phase::Taking { from, .. } = &s.phase {
        let full = Shape { x: w / 2.0, y: h / 2.0, w: w + 2.0, h: h + 2.0, radius: 0.0, lean: 0.0 };
        paint(s.chosen, from.mix(full, grown), shown)?;
    }
    if others > 0.0 && s.deck.look.names {
        let l = &s.layout;
        let i = s.at.at.round();
        // Names swap while no card is in the middle.
        let clear = (1.0 - (s.at.at - i).abs() * 3.0).clamp(0.0, 1.0) * others;
        if let Some(card) = wrap(i as i64, count) {
            let (big, small) = (l.tall * 0.075, l.tall * 0.045);
            let y = l.middle.1 + l.tall / 2.0 + l.tall * 0.09;
            c.text(&s.deck.cards[card].title, big, true, Align::Center, rect(0.0, y, w, big * 1.5), faded(WHITE, clear))?;
            let place = format!("{} of {count}", card + 1);
            c.text(&place, small, false, Align::Center, rect(0.0, y + big * 1.6, w, small * 1.6), faded(WHITE, 0.65 * clear))?;
        }
    }
    Ok(())
}

/// A leaning card with an upright picture.
fn card(c: &Canvas, s: Shape, picture: Option<&ID2D1BitmapBrush>, alpha: f32, shade: f32) -> Result<()> {
    unsafe {
        let lean = Matrix3x2 { M11: 1.0, M12: 0.0, M21: -s.lean, M22: 1.0, M31: s.lean * s.y, M32: 0.0 };
        c.dc.SetTransform(&lean);
        let r = rect(s.x - s.w / 2.0, s.y - s.h / 2.0, s.w, s.h);
        let shape = D2D1_ROUNDED_RECT { rect: r, radiusX: s.radius, radiusY: s.radius };
        match picture {
            Some(b) => {
                let size = b.GetBitmap()?.GetPixelSize();
                let (iw, ih) = (size.width as f32, size.height as f32);
                let k = (s.h / ih).max((s.w + s.lean.abs() * s.h) / iw);
                let (x, y) = (s.x - iw * k / 2.0, s.y - ih * k / 2.0);
                b.SetTransform(&Matrix3x2 {
                    M11: k, M12: 0.0, M21: s.lean * k, M22: k, M31: x + s.lean * (y - s.y), M32: y,
                });
                b.SetOpacity(alpha);
                c.dc.FillRoundedRectangle(&shape, b);
                if shade > 0.0 {
                    let black = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: shade * alpha };
                    c.dc.FillRoundedRectangle(&shape, &c.brush(black)?);
                }
            }
            None => {
                let grey = D2D1_COLOR_F { r: 0.13, g: 0.13, b: 0.15, a: 1.0 };
                c.dc.FillRoundedRectangle(&shape, &c.brush(faded(grey, alpha))?);
            }
        }
        if s.radius > 0.5 {
            c.dc.DrawRoundedRectangle(&shape, &c.brush(faded(WHITE, 0.16 * alpha))?, 1.0, None);
        }
        c.dc.SetTransform(&c.base());
    }
    Ok(())
}

fn window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperPicker");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        Ok(CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class, w!("RustPaper picker"), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance), None,
        )?)
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let hwnd = window()?;
        let mut p = Picker { hwnd, canvas: None, pictures: HashMap::new(), session: None, used: Instant::now() };
        let mut last = Instant::now();
        let mut keys = false;
        loop {
            if let Some(deck) = DECK.lock().unwrap().take() {
                match p.begin(deck) {
                    Ok(()) => {
                        last = Instant::now();
                        p.frame(0.0)?;
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                    Err(e) => {
                        log::error!("picker: {e:#}");
                        p.canvas = None;
                        p.end();
                    }
                }
            }
            if p.session.is_some() {
                let now = Instant::now();
                let step = now.duration_since(last).as_secs_f32().min(0.05);
                last = now;
                // Waits for the screen by itself.
                let more = p.frame(step).unwrap_or_else(|e| {
                    log::warn!("picker: {e:#}");
                    p.canvas = None;
                    false
                });
                if !more {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    p.end();
                }
            } else {
                let keep = if p.canvas.is_some() { KEEP.saturating_sub(p.used.elapsed()).as_millis() as u32 + 1 } else { INFINITE };
                let woken = MsgWaitForMultipleObjectsEx(Some(&[HANDLE(*WAKE as _)]), keep, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                if woken == WAIT_TIMEOUT {
                    p.canvas = None;
                } else if woken == WAIT_OBJECT_0 && !OPEN.load(SeqCst) && held() {
                    // The key is down over the desktop: get ready.
                    p.used = Instant::now();
                    if let Some((x, y)) = platform::cursor() {
                        let here = Rect::new(x, y, x + 1, y + 1);
                        if let Some(m) = platform::monitors().into_iter().find(|m| m.rect.contains(here)) {
                            let _ = p.prepare(m.rect);
                        }
                    }
                }
            }
            // Arrows, Enter and Esc belong to the picker while it stays open.
            if keys != (p.session.is_some() && STICKY.load(SeqCst)) {
                keys = !keys;
                for (i, k) in [VK_RIGHT, VK_LEFT, VK_RETURN, VK_ESCAPE].into_iter().enumerate() {
                    if keys {
                        let _ = RegisterHotKey(None, i as i32 + 1, HOT_KEY_MODIFIERS(0), k.0 as u32);
                    } else {
                        let _ = UnregisterHotKey(None, i as i32 + 1);
                    }
                }
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY {
                    command(["next", "previous", "take", "close"][(msg.wParam.0 - 1).min(3)]);
                }
                DispatchMessageW(&msg);
            }
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout::new(Rect::new(0, 0, 1920, 1080), &config::Picker::default())
    }

    #[test]
    fn the_chosen_card_is_in_the_middle() {
        for p in [0.0, 7.0, 149.0] {
            let cards = layout().cards(p);
            let (_, mid) = cards.iter().find(|c| c.0 == p as i64).unwrap();
            assert!((mid.x - 960.0).abs() < 0.01 && (mid.w - layout().wide).abs() < 0.01);
            // To both edges and without holes or overlaps.
            let mut xs: Vec<_> = cards.iter().map(|c| (c.1.x - c.1.w / 2.0, c.1.x + c.1.w / 2.0)).collect();
            xs.sort_by(|a, b| a.0.total_cmp(&b.0));
            assert!(xs[0].0 < 0.0 && xs.last().unwrap().1 > 1920.0);
            assert!(xs.windows(2).all(|w| (w[1].0 - w[0].1 - layout().gap).abs() < 0.01));
        }
    }

    #[test]
    fn cards_move_without_jumps() {
        let x = |p: f32, i| layout().cards(p).into_iter().find(|c| c.0 == i).unwrap().1.x;
        for step in 0..200 {
            let p = 3.0 + step as f32 / 100.0;
            assert!((x(p, 4) - x(p + 0.01, 4)).abs() < 15.0, "at {p}");
        }
    }

    #[test]
    fn long_rows_go_round() {
        assert_eq!((wrap(-1, 150), wrap(150, 150)), (Some(149), Some(0)));
        assert_eq!((wrap(-1, 5), wrap(5, 5), wrap(4, 5)), (None, None, Some(4)));
    }

    #[test]
    fn clicks_follow_the_lean() {
        let s = Shape { x: 100.0, y: 100.0, w: 40.0, h: 80.0, radius: 0.0, lean: 0.5 };
        assert!(s.holds(100.0, 100.0) && s.holds(130.0, 65.0) && !s.holds(70.0, 65.0));
    }

    /// Draws into a window that is never shown and saves pictures to look at:
    /// `RP_LOOK=<folder with jpgs> cargo test look_at_the_picker -- --ignored`
    #[test]
    #[ignore]
    fn look_at_the_picker() {
        let from = PathBuf::from(std::env::var("RP_LOOK").unwrap());
        let mut files: Vec<_> = std::fs::read_dir(from).unwrap().flatten().map(|f| f.path()).collect();
        files.retain(|f| f.to_string_lossy().ends_with(".jpg") && f.metadata().unwrap().len() > 0);
        files.sort();
        let cards = files.into_iter().take(60).enumerate();
        let cards = cards.map(|(i, f)| Card { source: i.to_string(), title: format!("Wallpaper {i}"), pictures: vec![f] }).collect();
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let mut p = Picker { hwnd: window().unwrap(), canvas: None, pictures: HashMap::new(), session: None, used: Instant::now() };
        let look = config::Picker::default();
        STICKY.store(true, SeqCst);
        OPEN.store(true, SeqCst);
        p.begin(Deck { monitor: "x".into(), area: Rect::new(0, 0, 1920, 1080), cards, now: 5, free: true, look }).unwrap();
        let out = std::env::temp_dir().join("rustpaper-look");
        std::fs::create_dir_all(&out).unwrap();
        let (mut slowest, mut n) = (Duration::ZERO, 0);
        let mut frames = |p: &mut Picker, count: usize, name: &str| {
            for _ in 0..count {
                let t = Instant::now();
                p.frame(1.0 / 60.0).unwrap();
                std::thread::sleep(Duration::from_millis(16).saturating_sub(t.elapsed()));
                n += 1;
                if n > 30 {
                    slowest = slowest.max(t.elapsed());
                }
            }
            let c = &p.canvas.as_ref().unwrap().0;
            c.snapshot().unwrap().save(out.join(format!("{name}.png"))).unwrap();
        };
        frames(&mut p, 6, "1-opening");
        frames(&mut p, 60, "2-open");
        command("next");
        frames(&mut p, 5, "3-moving");
        (0..6).for_each(|_| command("next"));
        frames(&mut p, 6, "4-fast");
        frames(&mut p, 60, "5-there");
        command("take");
        frames(&mut p, 13, "6-growing");
        frames(&mut p, 20, "7-covered");
        arrived();
        frames(&mut p, 6, "8-fading");
        println!("slowest frame {slowest:?}, saved in {}", out.display());
    }
}
