//! Snow, leaves or petals that fall on the desktop and settle on windows and
//! the dock.
//!
//! It all lies between the wallpaper and the icons, so windows cover it by
//! themselves and nobody has to read through it. What lies on a window is
//! just above its edge, still on the desktop.

use std::{
    f32::consts::TAU,
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct3D11::ID3D11Device, DirectComposition::*, Dxgi::IDXGIDevice},
    System::{Com::*, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};
use windows_core::Interface;

use crate::{
    config::{self, Fall},
    dock, genie,
    geom::{Rect, visible_fraction},
    paint::{self, Canvas, rect},
    platform::{Monitor, desktop::Desktop},
    switcher, widgets,
};

/// Pictures in a second. They are slow, and each one costs a little.
const BEAT: Duration = Duration::from_millis(33);
/// How often to look where windows are.
const LOOK: Duration = Duration::from_millis(250);
/// Size of the picture of one flake.
const SIDE: usize = 48;
/// Pixels of a window's edge with one height, and the most of it.
const CELL: f32 = 4.0;
const DEEP: f32 = 20.0;
const HIGH: usize = 32;

/// Less than this of a monitor in sight is nothing.
const SLIVER: f64 = 0.02;

#[derive(Clone, Default, PartialEq)]
struct Plan {
    desktop: Option<Desktop>,
    what: config::Falling,
    /// Monitors, and whether something of them is in sight.
    rooms: Vec<(Rect, bool)>,
    game: bool,
}

static CONFIG: Mutex<Option<config::Falling>> = Mutex::new(None);
static PLAN: LazyLock<Mutex<Plan>> = LazyLock::new(Default::default);
static THREAD: AtomicU32 = AtomicU32::new(0);
static STALE: AtomicBool = AtomicBool::new(false);
static WINDOWS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

pub fn configure(c: &config::Falling) {
    *CONFIG.lock().unwrap() = Some(c.clone());
}

/// From the engine, whenever it looked around.
pub fn look(desktop: Option<Desktop>, monitors: &[Monitor], covers: &[Rect], away: bool, game: bool) {
    let Some(what) = CONFIG.lock().unwrap().clone() else { return };
    let mut plan = PLAN.lock().unwrap();
    if what.what == Fall::Off && plan.what.what == Fall::Off {
        return;
    }
    let rooms = monitors.iter().map(|m| (m.rect, !away && !game && visible_fraction(m.rect, covers) > SLIVER)).collect();
    let new = Plan { desktop, what, rooms, game };
    let order = WINDOWS.lock().unwrap().iter().all(|h| desktop.is_some_and(|d| d.holds(HWND(*h as _))));
    if !order {
        STALE.store(true, SeqCst);
    }
    if *plan == new && order {
        return;
    }
    *plan = new;
    drop(plan);
    static START: Once = Once::new();
    START.call_once(|| crate::platform::keep("falling snow", run, || THREAD.store(0, SeqCst)));
    let thread = THREAD.load(SeqCst);
    if thread != 0 {
        let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// An edge that something can lie on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ledge {
    key: isize,
    l: f32,
    r: f32,
    y: f32,
}

/// What can be lain on, on this monitor and as seen from its corner.
fn ledges(m: Rect) -> Vec<Ledge> {
    let mut all: Vec<Ledge> = switcher::shown()
        .into_iter()
        .filter(|h| !genie::moving(h.0 as isize) && !unsafe { IsZoomed(*h) }.as_bool())
        .filter_map(|h| {
            let r = genie::place(h)?.seen;
            Some(Ledge { key: h.0 as isize, l: (r.left - m.l + 6) as f32, r: (r.right - m.l - 6) as f32, y: (r.top - m.t) as f32 })
        })
        .collect();
    if let Some(b) = dock::band().filter(|b| b.moves.1 > 0.5) {
        let edge = b.round.unwrap_or(0.0) as i32;
        all.push(Ledge { key: b.window, l: (b.at.left - m.l + edge) as f32, r: (b.at.right - m.l - edge) as f32, y: (b.at.top - m.t) as f32 });
    }
    let (w, h) = (m.w() as f32, m.h() as f32);
    all.retain(|l| l.r.min(w) - l.l.max(0.0) > 60.0 && l.y > 24.0 && l.y < h);
    all
}

/// Good enough for snow.
struct Dice(u32);

impl Dice {
    fn roll(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1 << 24) as f32
    }

    fn between(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.roll()
    }
}

#[derive(Clone, Copy, Debug)]
struct Flake {
    x: f32,
    y: f32,
    /// Besides the falling: what it was pushed with.
    push: (f32, f32),
    fall: f32,
    size: f32,
    sway: f32,
    pace: f32,
    phase: f32,
    turn: f32,
    spin: f32,
    look: usize,
    /// It does not come again.
    once: bool,
    /// On which edge it lies, and for how much longer.
    lies: Option<(isize, f32)>,
}

struct Pile {
    on: Ledge,
    high: Vec<f32>,
    stale: bool,
}

/// All of it on one monitor.
struct World {
    what: Fall,
    size: (f32, f32),
    scale: f32,
    count: usize,
    flakes: Vec<Flake>,
    piles: Vec<Pile>,
    dice: Dice,
    wind: f32,
}

impl World {
    fn new(c: &config::Falling, size: (f32, f32), scale: f32) -> Self {
        let area = size.0 * size.1 / (1920.0 * 1080.0) / (scale * scale);
        let most = if c.what == Fall::Snow { 320.0 } else { 90.0 };
        let count = (most * c.amount.clamp(5, 100) as f32 / 100.0 * area).clamp(8.0, 340.0) as usize;
        let mut w = Self { what: c.what, size, scale, count, flakes: Vec::new(), piles: Vec::new(), dice: Dice(0x9E37_79B9 ^ size.0 as u32), wind: 0.0 };
        for _ in 0..count {
            let mut f = w.fresh();
            f.y = w.dice.between(-0.2, 1.0) * size.1;
            w.flakes.push(f);
        }
        w
    }

    /// One that begins above the screen.
    fn fresh(&mut self) -> Flake {
        let (d, s) = (&mut self.dice, self.scale);
        // Most are small and far away.
        let near = d.roll().powi(2);
        let (size, fall, sway) = match self.what {
            Fall::Leaves => (21.0 + 19.0 * near, 48.0 + 34.0 * near, d.between(20.0, 46.0)),
            Fall::Petals => (14.0 + 12.0 * near, 34.0 + 26.0 * near, d.between(14.0, 34.0)),
            _ => (5.0 + 11.0 * near, 30.0 + 52.0 * near, d.between(4.0, 15.0)),
        };
        let (width, looks) = (self.size.0, looks(self.what));
        Flake {
            x: d.between(-0.04, 1.04) * width,
            y: -30.0 * s - d.roll() * 60.0,
            push: (0.0, 0.0),
            fall: fall * s,
            size: size * s,
            sway: sway * s,
            pace: d.between(0.7, 1.6),
            phase: d.roll() * TAU,
            turn: d.roll() * TAU,
            spin: d.between(-1.4, 1.4),
            look: (d.roll() * looks as f32) as usize % looks,
            once: false,
            lies: None,
        }
    }

    /// Windows are there now. What lay on one that moved falls off.
    fn settle(&mut self, now: &[Ledge]) {
        for p in std::mem::take(&mut self.piles) {
            if now.contains(&p.on) {
                self.piles.push(p);
                continue;
            }
            self.shake(&p);
        }
        for l in now {
            if !self.piles.iter().any(|p| p.on == *l) {
                let cells = ((l.r - l.l) / CELL).max(1.0) as usize;
                self.piles.push(Pile { on: *l, high: vec![0.0; cells], stale: false });
            }
        }
        for f in &mut self.flakes {
            if let Some((key, _)) = f.lies
                && !now.iter().any(|l| l.key == key && (l.y - f.y).abs() < 1.0 && f.x >= l.l && f.x <= l.r)
            {
                f.lies = None;
                f.push = (self.dice.between(-60.0, 60.0), self.dice.between(-60.0, 10.0));
                f.y += 2.0;
            }
        }
    }

    fn shake(&mut self, p: &Pile) {
        let extra = self.flakes.iter().filter(|f| f.once).count();
        let whole: f32 = p.high.iter().sum();
        let many = ((whole / 12.0) as usize).min(60usize.saturating_sub(extra));
        for _ in 0..many {
            let i = (self.dice.roll() * p.high.len() as f32) as usize % p.high.len();
            if p.high[i] < 0.5 {
                continue;
            }
            let mut f = self.fresh();
            f.x = p.on.l + i as f32 * CELL;
            f.y = p.on.y + 2.0;
            f.push = (self.dice.between(-70.0, 70.0), self.dice.between(-50.0, 40.0));
            f.once = true;
            self.flakes.push(f);
        }
    }

    fn step(&mut self, dt: f32, time: f32) {
        // A breath of wind now and then.
        self.wind = ((time * 0.11).sin() + (time * 0.037 + 1.0).sin()) * 9.0 * self.scale;
        let mut again = 0;
        let mut i = 0;
        while i < self.flakes.len() {
            let f = &mut self.flakes[i];
            if let Some((_, left)) = &mut f.lies {
                *left -= dt;
                let gone = *left <= 0.0;
                if gone {
                    self.flakes.swap_remove(i);
                } else {
                    i += 1;
                }
                continue;
            }
            f.phase += f.pace * dt;
            f.push = (f.push.0 * (1.0 - 1.5 * dt), f.push.1 * (1.0 - 1.5 * dt));
            let before = f.y;
            f.x += (f.phase.sin() * f.sway + self.wind * f.fall / (50.0 * self.scale) + f.push.0) * dt;
            f.y += (f.fall * (1.0 + 0.25 * (f.phase * 1.3).cos()) + f.push.1) * dt;
            f.turn += f.spin * dt * (1.0 + f.phase.cos());
            // Only from above, and not in front of everything: some pass by.
            let (x, y) = (f.x, f.y);
            let on = self.piles.iter_mut().find(|p| {
                x > p.on.l && x < p.on.r && {
                    let top = p.on.y - p.high.get(((x - p.on.l) / CELL) as usize).copied().unwrap_or(0.0);
                    before <= top + 1.0 && y >= top
                }
            });
            let out = y > self.size.1 + 30.0 || x < -80.0 || x > self.size.0 + 80.0;
            if let Some(p) = on {
                again += !f.once as usize;
                if self.what == Fall::Snow {
                    let size = f.size;
                    lay(p, x, size);
                    self.flakes.swap_remove(i);
                } else {
                    f.once = true;
                    f.y = p.on.y;
                    f.lies = Some((p.on.key, 25.0 + 30.0 * (f.phase.sin() + 1.0)));
                    i += 1;
                }
            } else if out {
                again += !f.once as usize;
                self.flakes.swap_remove(i);
            } else {
                i += 1;
            }
        }
        // What lies there is in addition, up to a point.
        for _ in 0..again {
            let f = self.fresh();
            if self.flakes.len() < self.count * 2 + 60 {
                self.flakes.push(f);
            }
        }
        // Lost to that limit; they come back as room is made.
        let falling = self.flakes.iter().filter(|f| !f.once).count();
        if falling < self.count && self.flakes.len() < self.count * 2 {
            let f = self.fresh();
            self.flakes.push(f);
        }
    }

    /// Snow melts slowly, so it never gets higher and higher.
    fn melt(&mut self, dt: f32) {
        for p in &mut self.piles {
            for h in &mut p.high {
                let less = (*h * 0.0025 + 0.003) * dt;
                *h = (*h - less).max(0.0);
            }
        }
    }
}

/// One more flake on the pile. It slides down what is steep.
fn lay(p: &mut Pile, x: f32, size: f32) {
    let n = p.high.len() as isize;
    let at = ((x - p.on.l) / CELL) as isize;
    let wide = (size / CELL).ceil() as isize + 2;
    for d in -wide..=wide {
        let i = at + d;
        if i < 0 || i >= n {
            continue;
        }
        let much = 1.0 - (d as f32 / (wide as f32 + 1.0)).powi(2);
        // Less at both ends, as it falls off there.
        let end = (i.min(n - 1 - i) as f32 * CELL / 14.0).min(1.0);
        let most = DEEP * (0.25 + 0.75 * end);
        let h = &mut p.high[i as usize];
        *h += size * 0.3 * much * (1.0 - *h / most).max(0.0);
    }
    for i in (at - wide - 1).max(1)..(at + wide + 2).min(n - 1) {
        let i = i as usize;
        p.high[i] += ((p.high[i - 1] + p.high[i + 1]) / 2.0 - p.high[i]) * 0.3;
    }
    p.stale = true;
}

/// A pile as premultiplied BGRA, `HIGH` rows, the edge at the bottom.
fn heap(high: &[f32], w: usize) -> Vec<u8> {
    let mut px = vec![0; w * HIGH * 4];
    for x in 0..w {
        let at = x as f32 / CELL - 0.5;
        let (i, t) = (at.floor(), at - at.floor());
        let get = |i: f32| high.get((i.max(0.0) as usize).min(high.len().saturating_sub(1))).copied().unwrap_or(0.0);
        let h = get(i) * (1.0 - t) + get(i + 1.0) * t;
        if h < 0.3 {
            continue;
        }
        for y in 0..HIGH {
            let up = (HIGH - y) as f32;
            let a = (h - up + 1.0).clamp(0.0, 1.0) * 0.97;
            if a <= 0.0 {
                continue;
            }
            // A little blue where it is deep.
            let deep = ((h - up) / DEEP).clamp(0.0, 1.0);
            let c = [255.0, 252.0 - 14.0 * deep, 249.0 - 26.0 * deep];
            let o = (y * w + x) * 4;
            for k in 0..3 {
                px[o + k] = (c[k] * a) as u8;
            }
            px[o + 3] = (255.0 * a) as u8;
        }
    }
    px
}

/// How many pictures there are of each.
fn looks(what: Fall) -> usize {
    match what {
        Fall::Leaves => 4,
        Fall::Petals => 3,
        _ => 1,
    }
}

/// One of them, `SIDE` by `SIDE`, premultiplied BGRA.
fn sprite(what: Fall, look: usize) -> Vec<u8> {
    let mut px = vec![0; SIDE * SIDE * 4];
    let half = SIDE as f32 / 2.0;
    for (i, out) in px.chunks_exact_mut(4).enumerate() {
        // -1 to 1 both ways.
        let (x, y) = (((i % SIDE) as f32 + 0.5 - half) / half, ((i / SIDE) as f32 + 0.5 - half) / half);
        let soft = |d: f32| (0.5 - d * half).clamp(0.0, 1.0);
        let (rgb, a) = match what {
            Fall::Leaves => {
                // Two arcs that meet in points, a stem and veins.
                let bend = x + 0.12 * (y * 2.0).sin();
                let long = (y + 0.1) / 0.8;
                let wide = [0.44, 0.36, 0.5, 0.4][look] * (1.0 - long * long).max(0.0) * (1.0 - 0.25 * long);
                let toothed = wide * (1.0 + 0.08 * (y * 38.0).sin());
                let leaf = soft(bend.abs() - toothed) * (long.abs() < 1.0) as u8 as f32;
                let stem = soft(bend.abs() - 0.028) * (y > 0.5 && y < 0.95) as u8 as f32;
                let rib = (1.0 - (bend.abs() - 0.015).max(0.0) * 26.0).clamp(0.0, 1.0);
                let vein = (1.0 - (((y + bend.abs() * 0.9) * 5.2).fract() - 0.5).abs() * 14.0).clamp(0.0, 1.0) * 0.45;
                let c = [[214.0, 98.0, 32.0], [226.0, 156.0, 44.0], [168.0, 52.0, 30.0], [196.0, 122.0, 40.0]][look];
                let light = 1.0 + 0.16 * bend.signum() - 0.3 * rib.max(vein) + 0.1 * -y;
                (c.map(|v: f32| v * light), leaf.max(stem))
            }
            Fall::Petals => {
                let long = y / 0.86;
                let wide = [0.5, 0.42, 0.56][look] * (1.0 - long.abs().powf(2.2)).max(0.0) * (1.0 - 0.22 * long);
                // The notch at the tip.
                let notch = (y + 0.86 - 0.3 * (1.0 - (x.abs() * 6.0).min(1.0))).min(1.0);
                let a = soft(x.abs() - wide) * (notch * half).clamp(0.0, 1.0);
                let warm = (y * 0.5 + 0.5).clamp(0.0, 1.0);
                ([255.0, 214.0 - 52.0 * warm, 226.0 - 32.0 * warm].map(|v| v * (1.0 - 0.05 * x)), a * 0.95)
            }
            _ => {
                let d = (x * x + y * y).sqrt();
                let a = (1.0 - d).clamp(0.0, 1.0);
                ([255.0; 3], (a * 1.9).min(1.0).powf(1.5))
            }
        };
        for k in 0..3 {
            out[k] = (rgb[2 - k].clamp(0.0, 255.0) * a) as u8;
        }
        out[3] = (a * 255.0) as u8;
    }
    px
}

/// What moves a picture of `SIDE` so that it is this flake: a matrix, row by
/// row, and how solid it is.
fn pose(f: &Flake, what: Fall) -> ([f32; 6], f32) {
    let half = SIDE as f32 / 2.0;
    let k = f.size / SIDE as f32;
    // Leaves and petals also turn towards us and away.
    let (sin, cos) = if what == Fall::Snow { (0.0, 1.0) } else { f.turn.sin_cos() };
    let lean = if what == Fall::Snow { 1.0 } else if f.lies.is_some() { 0.45 } else { 0.45 + 0.55 * (f.phase * 1.7).cos().abs() };
    let m = if f.lies.is_some() {
        // Flat on the edge.
        let way = if sin < 0.0 { -1.0 } else { 1.0 };
        [cos * 0.3 * k, way * 0.42 * k, way * k, -cos * 0.1 * k]
    } else {
        [cos * k * lean, sin * k * lean, -sin * k, cos * k]
    };
    let up = if f.lies.is_some() { f.size * 0.2 } else { 0.0 };
    let (x, y) = (f.x - half * (m[0] + m[2]), f.y - up - half * (m[1] + m[3]));
    let left = f.lies.map_or(1.0, |l| (l.1 / 3.0).clamp(0.0, 1.0));
    let far = if what == Fall::Snow { (0.5 + f.size / 20.0).min(1.0) } else { 1.0 };
    ([m[0], m[1], m[2], m[3], x, y], left * far)
}

struct Sprite {
    visual: IDCompositionVisual2,
    matrix: IDCompositionMatrixTransform,
    look: usize,
    shown: bool,
    /// What was set last: the matrix, the place and how solid.
    was: ([f32; 6], f32),
}

struct Heap {
    on: Ledge,
    canvas: Canvas,
    visual: IDCompositionVisual2,
}

/// One monitor.
struct View {
    room: Rect,
    hwnd: HWND,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    world: World,
    sprites: Vec<Sprite>,
    heaps: Vec<Heap>,
    seen: bool,
    on: bool,
}

impl Drop for View {
    fn drop(&mut self) {
        WINDOWS.lock().unwrap().retain(|h| *h != self.hwnd.0 as isize);
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

struct Tools {
    d3d: ID3D11Device,
    dev: IDCompositionDesktopDevice,
    what: Fall,
    looks: Vec<Canvas>,
}

impl Tools {
    fn new(what: Fall) -> Result<Self> {
        let d3d = paint::device()?;
        let dev = unsafe { DCompositionCreateDevice3(&d3d.cast::<IDXGIDevice>()?)? };
        let looks = (0..looks(what)).map(|n| picture(&d3d, &sprite(what, n), (SIDE, SIDE))).collect::<Result<_>>()?;
        Ok(Self { d3d, dev, what, looks })
    }
}

fn picture(d3d: &ID3D11Device, px: &[u8], (w, h): (usize, usize)) -> Result<Canvas> {
    let canvas = Canvas::bare(d3d.clone(), (w as u32, h as u32), 1.0)?;
    put(&canvas, px, (w, h))?;
    Ok(canvas)
}

fn put(canvas: &Canvas, px: &[u8], (w, h): (usize, usize)) -> Result<()> {
    let brush = canvas.picture(px, w as u32, h as u32)?;
    canvas.frame(|| canvas.fill(rect(0.0, 0.0, w as f32, h as f32), 0.0, &brush))
}

impl View {
    fn new(t: &Tools, desktop: &Desktop, c: &config::Falling, room: Rect) -> Result<Self> {
        let hwnd = desktop.create_widget(room)?;
        WINDOWS.lock().unwrap().push(hwnd.0 as isize);
        let made = (|| unsafe {
            let target = t.dev.CreateTargetForHwnd(hwnd, true)?;
            let root = t.dev.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok((target, root))
        })();
        let (target, root) = match made {
            Ok(m) => m,
            Err(e) => {
                WINDOWS.lock().unwrap().retain(|h| *h != hwnd.0 as isize);
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        let world = World::new(c, (room.w() as f32, room.h() as f32), widgets::dpi(room));
        Ok(Self { room, hwnd, _target: target, root, world, sprites: Vec::new(), heaps: Vec::new(), seen: false, on: false })
    }

    fn draw(&mut self, t: &Tools) -> Result<()> {
        unsafe {
            for (i, f) in self.world.flakes.iter().enumerate() {
                if i == self.sprites.len() {
                    let visual = t.dev.CreateVisual()?;
                    let matrix = t.dev.CreateMatrixTransform()?;
                    visual.SetTransform(&matrix)?;
                    visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                    self.sprites.push(Sprite { visual, matrix, look: usize::MAX, shown: false, was: ([f32::NAN; 6], f32::NAN) });
                }
                let s = &mut self.sprites[i];
                if s.look != f.look {
                    s.visual.SetContent(t.looks[f.look % t.looks.len()].swap())?;
                    s.look = f.look;
                }
                if !s.shown {
                    self.root.AddVisual(&s.visual, false, None)?;
                    s.shown = true;
                }
                let (m, a) = pose(f, self.world.what);
                // Each of these is a call; most have nothing new to say.
                for (k, (row, col)) in [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)].into_iter().enumerate() {
                    if s.was.0[k] != m[k] {
                        s.matrix.SetMatrixElement2(row, col, m[k])?;
                    }
                }
                if s.was.1 != a {
                    s.visual.cast::<IDCompositionVisual3>()?.SetOpacity2(a)?;
                }
                s.was = (m, a);
            }
            for s in self.sprites.iter_mut().skip(self.world.flakes.len()).filter(|s| s.shown) {
                self.root.RemoveVisual(&s.visual)?;
                s.shown = false;
            }
        }
        Ok(())
    }

    /// The piles look different now.
    fn heap(&mut self, t: &Tools, again: bool) -> Result<()> {
        let piles = &mut self.world.piles;
        let root = &self.root;
        self.heaps.retain(|h| {
            let keep = piles.iter().any(|p| p.on == h.on);
            if !keep {
                let _ = unsafe { root.RemoveVisual(&h.visual) };
            }
            keep
        });
        for p in piles.iter_mut().filter(|p| p.stale || again && p.high.iter().any(|h| *h > 0.0)) {
            p.stale = false;
            let w = ((p.on.r - p.on.l) as usize).max(1);
            let px = heap(&p.high, w);
            if let Some(h) = self.heaps.iter().find(|h| h.on == p.on) {
                put(&h.canvas, &px, (w, HIGH))?;
                continue;
            }
            let canvas = picture(&t.d3d, &px, (w, HIGH))?;
            unsafe {
                let visual = t.dev.CreateVisual()?;
                visual.SetContent(canvas.swap())?;
                visual.SetOffsetX2(p.on.l)?;
                visual.SetOffsetY2(p.on.y - HIGH as f32 + 1.0)?;
                self.root.AddVisual(&visual, false, None)?;
                self.heaps.push(Heap { on: p.on, canvas, visual });
            }
        }
        Ok(())
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let mut tools: Option<Tools> = None;
    let mut views: Vec<View> = Vec::new();
    let mut amount = 0;
    let began = Instant::now();
    let (mut last, mut looked, mut heaped, mut melted) = (began, began, began, began);
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        let plan = PLAN.lock().unwrap().clone();
        let stale = STALE.swap(false, SeqCst);
        let lost = tools.as_ref().is_some_and(|t| t.what != plan.what.what || unsafe { t.d3d.GetDeviceRemovedReason() }.is_err());
        let desktop = plan.desktop.filter(Desktop::alive).filter(|_| plan.what.what != Fall::Off);
        if lost || amount != plan.what.amount || desktop.is_none() {
            views.clear();
            amount = plan.what.amount;
        }
        if lost || desktop.is_none() {
            tools = None;
        }
        // Those of an Explorer that has ended are gone already.
        views.retain(|v| plan.rooms.iter().any(|r| r.0 == v.room) && unsafe { IsWindow(Some(v.hwnd)) }.as_bool());
        if let Some(desktop) = desktop {
            for (room, seen) in &plan.rooms {
                let i = match views.iter().position(|v| v.room == *room) {
                    Some(i) => i,
                    None if !seen => continue,
                    None => {
                        if tools.is_none() {
                            tools = Some(Tools::new(plan.what.what)?);
                        }
                        let Some(t) = &tools else { continue };
                        views.push(View::new(t, &desktop, &plan.what, *room)?);
                        views.len() - 1
                    }
                };
                let v = &mut views[i];
                v.seen = *seen;
                if stale && !desktop.holds(v.hwnd) {
                    desktop.raise_widget(v.hwnd)?;
                }
                if v.on == plan.game {
                    v.on = !plan.game;
                    let _ = unsafe { ShowWindow(v.hwnd, if v.on { SW_SHOWNA } else { SW_HIDE }) };
                }
            }
        }
        let mut wait = u32::MAX;
        if let Some(t) = tools.as_ref().filter(|_| views.iter().any(|v| v.seen)) {
            let now = Instant::now();
            let dt = (now - last).as_secs_f32().min(0.1);
            last = now;
            let look = now - looked > LOOK;
            let heap = now - heaped > Duration::from_millis(400);
            // Gone a little, everywhere.
            let melt = now - melted > Duration::from_secs(5);
            for v in views.iter_mut().filter(|v| v.seen) {
                if look {
                    v.world.settle(&if plan.what.settle { ledges(v.room) } else { Vec::new() });
                }
                v.world.step(dt, began.elapsed().as_secs_f32());
                if melt {
                    v.world.melt(5.0);
                }
                v.draw(t)?;
                if heap || look {
                    // Those of windows that moved go at once.
                    let fresh = v.world.piles.iter().any(|p| p.stale);
                    if heap && fresh || melt || v.heaps.iter().any(|h| !v.world.piles.iter().any(|p| p.on == h.on)) {
                        v.heap(t, melt)?;
                    }
                }
            }
            unsafe { t.dev.Commit()? };
            looked = if look { now } else { looked };
            heaped = if heap { now } else { heaped };
            melted = if melt { now } else { melted };
            wait = BEAT.saturating_sub(now.elapsed()).as_millis().max(1) as u32;
        }
        unsafe { MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(what: Fall) -> World {
        World::new(&config::Falling { what, amount: 60, settle: true }, (1280.0, 720.0), 1.0)
    }
    const WINDOW: Ledge = Ledge { key: 7, l: 300.0, r: 900.0, y: 400.0 };

    #[test]
    fn snow_piles_up_and_falls_off_when_the_window_moves() {
        let mut w = world(Fall::Snow);
        w.settle(&[WINDOW]);
        for n in 0..8000 {
            w.step(0.025, n as f32 * 0.025);
        }
        let p = &w.piles[0];
        let most = p.high.iter().fold(0.0f32, |a, b| a.max(*b));
        assert!(most > 2.0 && most <= DEEP, "{most}");
        assert!(p.stale && w.flakes.iter().filter(|f| !f.once).count().abs_diff(w.count) < 4);
        let before = w.flakes.len();
        let moved = Ledge { l: 340.0, r: 940.0, ..WINDOW };
        w.settle(&[moved]);
        assert!(w.flakes.len() > before + 5 && w.piles.len() == 1 && w.piles[0].high.iter().all(|h| *h == 0.0));
        for n in 0..3000 {
            w.step(0.025, n as f32 * 0.025);
        }
        assert!(w.flakes.iter().all(|f| !f.once), "they fall off the screen");
    }

    #[test]
    fn leaves_lie_there_for_a_while() {
        for what in [Fall::Leaves, Fall::Petals] {
            let mut w = world(what);
            w.settle(&[WINDOW]);
            for n in 0..3000 {
                w.step(0.025, n as f32 * 0.025);
                assert!(w.flakes.len() <= w.count * 2 + 60);
            }
            let lie = w.flakes.iter().filter(|f| f.lies.is_some()).count();
            assert!(lie > 2, "{what:?} {lie}");
            assert!(w.flakes.iter().filter(|f| f.lies.is_some()).all(|f| f.y == WINDOW.y));
            w.settle(&[]);
            assert!(w.flakes.iter().all(|f| f.lies.is_none()));
        }
    }

    #[test]
    fn snow_melts() {
        let mut p = Pile { on: WINDOW, high: vec![0.0; 150], stale: false };
        (0..4000).for_each(|n| lay(&mut p, 300.0 + (n * 37 % 600) as f32, 7.0));
        assert!(p.high.iter().all(|h| *h <= DEEP), "never more than fits");
        let mut w = world(Fall::Snow);
        w.piles = vec![p];
        (0..1000).for_each(|_| w.melt(5.0));
        assert!(w.piles[0].high.iter().all(|h| *h < 0.5));
    }

    /// The real desktop of the second monitor, with a window of ours to settle
    /// on, which then moves. Pictures only where nobody else's window is.
    #[test]
    #[ignore]
    fn snows_on_the_second_monitor() {
        use windows::Win32::{System::Threading::*, UI::HiDpi::*};
        use windows_core::w;
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let all: Vec<Monitor> = crate::platform::monitors().into_iter().filter(|m| !m.primary).collect();
            let m = all[0].rect;
            let covers = crate::platform::opaque_windows();
            // A place with nothing above it.
            let spot = (0..6).flat_map(|y| (0..8).map(move |x| (x, y))).map(|(x, y)| Rect::new(m.l + 60 + x * 220, m.t + 60 + y * 130, m.l + 860 + x * 220, m.t + 560 + y * 130)).find(|r| visible_fraction(*r, &covers) > 0.999 && r.r < m.r && r.b < m.b);
            println!("free place: {spot:?}, {:.2} of the monitor in sight", visible_fraction(m, &covers));
            let at = spot.unwrap_or(Rect::new(m.l + 60, m.t + 60, m.l + 860, m.t + 560));
            let style = WS_POPUP | WS_VISIBLE | WINDOW_STYLE(5);
            let win = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_APPWINDOW, w!("STATIC"), w!("A test of RustPaper"), style, at.l + 150, at.t + 200, 420, 200, None, None, None, None).unwrap();
            let pump = |long: u64| {
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(long) {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let shoot = |name: &str| {
                if spot.is_none() {
                    return;
                }
                let px = crate::snip::copy(at).unwrap();
                let (w, h) = (at.w() as u32, at.h() as u32);
                image::RgbaImage::from_fn(w, h, |x, y| {
                    let i = ((y * w + x) * 4) as usize;
                    image::Rgba([px[i + 2], px[i + 1], px[i], 255])
                })
                .save(dir.join(name))
                .unwrap();
            };
            let used = || {
                let (mut a, mut b, mut k, mut u) = Default::default();
                GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).unwrap();
                let t = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
                (t(k) + t(u)) as f64 / 10_000.0
            };
            let desktop = Desktop::find().unwrap();
            configure(&config::Falling { what: Fall::Snow, amount: 60, settle: true });
            look(Some(desktop), &all, &[], false, false);
            pump(3000);
            let (c, t) = (used(), Instant::now());
            pump(30_000);
            println!("{:.1} ms of work in a second", (used() - c) / t.elapsed().as_secs_f64());
            shoot("snow_live.png");
            let _ = SetWindowPos(win, None, at.l + 230, at.t + 260, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            pump(500);
            shoot("snow_moved.png");
            // A game takes the screen: no work at all.
            look(Some(desktop), &all, &[], false, true);
            pump(300);
            let c = used();
            pump(3000);
            println!("{:.1} ms in three seconds of a game", used() - c);
            assert!(WINDOWS.lock().unwrap().iter().all(|h| !IsWindowVisible(HWND(*h as _)).as_bool()));
            configure(&config::Falling::default());
            look(Some(desktop), &all, &[], false, false);
            pump(300);
            assert!(WINDOWS.lock().unwrap().is_empty());
            let _ = DestroyWindow(win);
        }
    }

    /// All three on a wallpaper with two windows, into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_what_falls() {
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let wall = image::open(std::env::var("RP_WALL").unwrap()).unwrap().resize_to_fill(1280, 720, image::imageops::FilterType::Triangle).into_rgba8();
        let device = paint::device().unwrap();
        let canvas = Canvas::bare(device, (1280, 720), 1.0).unwrap();
        for what in [Fall::Snow, Fall::Leaves, Fall::Petals] {
            let mut w = world(what);
            let other = Ledge { key: 8, l: 60.0, r: 420.0, y: 560.0 };
            w.settle(&[WINDOW, other]);
            for n in 0..4000 {
                w.step(0.025, n as f32 * 0.025);
            }
            let bgra: Vec<u8> = wall.pixels().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
            let back = canvas.picture(&bgra, 1280, 720).unwrap();
            let looks: Vec<_> = (0..looks(what)).map(|n| canvas.bitmap(&sprite(what, n), SIDE as u32, SIDE as u32).unwrap()).collect();
            let out = canvas
                .render((1280, 720), || {
                    canvas.fill(rect(0.0, 0.0, 1280.0, 720.0), 0.0, &back)?;
                    for p in &w.piles {
                        let wide = (p.on.r - p.on.l) as usize;
                        let b = canvas.bitmap(&heap(&p.high, wide), wide as u32, HIGH as u32)?;
                        canvas.show(&b, rect(p.on.l, p.on.y - HIGH as f32 + 1.0, wide as f32, HIGH as f32), 1.0);
                    }
                    for f in &w.flakes {
                        let (m, a) = pose(f, what);
                        canvas.posed(m, || canvas.show(&looks[f.look], rect(0.0, 0.0, SIDE as f32, SIDE as f32), a));
                    }
                    for l in [WINDOW, other] {
                        let c = windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { r: 0.12, g: 0.12, b: 0.13, a: 1.0 };
                        canvas.pill(rect(l.l - 6.0, l.y, l.r - l.l + 12.0, 150.0), 8.0, c)?;
                    }
                    Ok(())
                })
                .unwrap();
            out.save(dir.join(format!("fall_{what:?}.png"))).unwrap();
        }
    }
}
