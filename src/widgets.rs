//! Things on the desktop, above the wallpaper and below the icons: a large
//! clock, bars that move with the music, the load of the PC, and the song.
//!
//! They only show; clicks go to the desktop. The engine says where each one
//! belongs and whether anybody can see it. One nobody sees does nothing at
//! all, and the others draw only when there is something new.

use std::{
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct2D::{Common::*, *},
        Direct3D11::ID3D11Device,
        DirectComposition::*,
        Dxgi::IDXGIDevice,
        Gdi::*,
    },
    System::{Com::*, SystemInformation::GetLocalTime, Threading::GetCurrentThreadId},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use windows_core::Interface;
use windows_numerics::{Matrix3x2, Vector2};

use crate::{
    audio, colors,
    config::{self, Face, Widget},
    faces,
    geom::{Rect, visible_fraction},
    hours,
    island::{DAYS, Paint, Spring},
    lyrics::{self, Verse},
    media::{self, Track},
    paint::{self, Align, Canvas, WHITE, faded, rect},
    platform::{Monitor, desktop::Desktop},
    sensors::{self, Reading},

};

/// Room for the shadow around each, in units of 1/96 inch.
const EDGE: f32 = 30.0;
/// Between two pictures of the bars.
const BEAT: Duration = Duration::from_millis(33);
/// A player that was not listened to for a while needs a moment to answer.
const ANSWER: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Clock(Face),
    Bars,
    Stats,
    Song,
    Games,
    Lyrics,
}

impl Kind {
    /// Without the edge.
    fn size(self) -> (f32, f32) {
        match self {
            Self::Clock(f) => faces::size(f),
            Self::Bars => (636.0, 120.0),
            Self::Stats => (232.0, 226.0),
            Self::Song => (380.0, 88.0),
            Self::Games => (260.0, 214.0),
            Self::Lyrics => (900.0, 100.0),
        }
    }

    /// Where it goes on this monitor.
    fn place(self, w: &Widget, m: Rect, scale: f32) -> Rect {
        let (wide, high) = self.size();
        let (wide, high) = (((wide + 2.0 * EDGE) * scale) as i32, ((high + 2.0 * EDGE) * scale) as i32);
        // Only its shadow may go over the edge of the screen.
        let over = (EDGE * scale) as i32;
        let at = |from: i32, to: i32, percent: u32, long: i32| {
            let start = from + (to - from) * percent.min(100) as i32 / 100 - long / 2;
            start.min(to + over - long).max(from - over)
        };
        let (x, y) = (at(m.l, m.r, w.x, wide), at(m.t, m.b, w.y, high));
        Rect::new(x, y, x + wide, y + high)
    }
}

#[derive(Clone, PartialEq, Debug)]
struct Spot {
    kind: Kind,
    /// There can be one on each monitor: which of them this is.
    copy: usize,
    at: Rect,
    scale: f32,
    seen: bool,
    ink: D2D1_COLOR_F,
}

#[derive(Clone, Default, PartialEq)]
struct Plan {
    desktop: Option<Desktop>,
    spots: Vec<Spot>,
    /// A game runs: not even the last picture stays, as it would be wrong soon.
    game: bool,
    /// For the clock.
    now: faces::Now,
}

static CONFIG: Mutex<Option<(config::Widgets, bool)>> = Mutex::new(None);
static PLAN: LazyLock<Mutex<Plan>> = LazyLock::new(Default::default);
/// The windows there are, for a look at them from outside.
static WINDOWS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
static THREAD: AtomicU32 = AtomicU32::new(0);
static STALE: AtomicBool = AtomicBool::new(false);

pub fn configure(c: &config::Widgets, hours24: bool) {
    *CONFIG.lock().unwrap() = Some((c.clone(), hours24));
}

/// Something is new, like the song.
pub fn poke() {
    let thread = THREAD.load(SeqCst);
    if thread != 0 {
        let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

fn each(c: &config::Widgets) -> Vec<(Kind, usize, &Widget)> {
    let named = [("clock", Kind::Clock(c.clock.face), &c.clock), ("bars", Kind::Bars, &c.bars), ("stats", Kind::Stats, &c.stats), ("song", Kind::Song, &c.song), ("games", Kind::Games, &c.games), ("lyrics", Kind::Lyrics, &c.lyrics)];
    let kind = |m: &config::More| if m.what == "clock" { Some(Kind::Clock(m.at.face)) } else { named.iter().find(|n| n.0 == m.what).map(|n| n.1) };
    let more = c.more.iter().enumerate().filter_map(|(i, m)| Some((kind(m)?, i + 1, &m.at)));
    named.iter().map(|n| (n.1, 0, n.2)).chain(more).collect()
}

pub fn dpi(m: Rect) -> f32 {
    let (mut dpi, mut same) = (96, 96);
    unsafe {
        let at = MonitorFromPoint(POINT { x: m.l, y: m.t }, MONITOR_DEFAULTTOPRIMARY);
        let _ = GetDpiForMonitor(at, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
    }
    dpi as f32 / 96.0
}

/// Where each one that is on belongs, and whether something of it is in sight.
fn spots(c: &config::Widgets, monitors: &[Monitor], covers: &[Rect], away: bool, dpi: impl Fn(Rect) -> f32) -> Vec<Spot> {
    let on = each(c).into_iter().filter(|(_, _, w)| w.on);
    on.filter_map(|(kind, copy, w)| {
        // One whose monitor is unplugged waits on the main one, and a second
        // one until it is back.
        let named = monitors.iter().find(|m| m.id == w.monitor);
        if copy > 0 && named.is_none() {
            return None;
        }
        let m = named.or_else(|| monitors.iter().find(|m| m.primary)).or(monitors.first())?.rect;
        let scale = dpi(m) * w.size.clamp(40, 300) as f32 / 100.0;
        let at = kind.place(w, m, scale);
        let edge = (EDGE * scale) as i32;
        let inner = Rect::new(at.l + edge, at.t + edge, at.r - edge, at.b - edge);
        let seen = !away && visible_fraction(inner, covers) > 0.01;
        let ink = colors::parse(&w.color).map_or(WHITE, |[r, g, b]| D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 });
        Some(Spot { kind, copy, at, scale, seen, ink })
    })
    .collect()
}

/// From the engine, whenever it looked around. `away`: locked or the display
/// is off.
pub fn look(desktop: Option<Desktop>, monitors: &[Monitor], covers: &[Rect], away: bool, game: bool) {
    let Some((c, hours24)) = CONFIG.lock().unwrap().clone() else { return };
    let mut plan = PLAN.lock().unwrap();
    let mut new = Plan { desktop, spots: spots(&c, monitors, covers, away || game, dpi), game, ..Default::default() };
    if new.spots.is_empty() && plan.spots.is_empty() {
        return;
    }
    if new.spots.iter().any(|s| matches!(s.kind, Kind::Clock(_))) {
        new.now = now(hours24);
    }
    // A piece of the desktop behind a window that is being dragged can wait.
    if crate::platform::moving() {
        for s in &mut new.spots {
            s.seen &= plan.spots.iter().any(|o| (o.kind, o.copy) == (s.kind, s.copy) && o.seen);
        }
    }
    // Explorer or a new wallpaper may have changed the order.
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
    START.call_once(|| crate::platform::keep("widgets", run, || THREAD.store(0, SeqCst)));
    poke();
}

fn now(hours24: bool) -> faces::Now {
    let t = unsafe { GetLocalTime() };
    faces::Now { hour: t.wHour, minute: t.wMinute, weekday: t.wDayOfWeek, day: t.wDay, month: t.wMonth, year: t.wYear, hours24 }
}

struct Shown {
    spot: Spot,
    hwnd: HWND,
    /// Whether the window is on.
    on: bool,
    paint: Paint,
    _target: IDCompositionTarget,
    /// 0 is not there, 1 is.
    there: Spring,
    /// What the last picture was of.
    drawn: Option<String>,
    /// Since when somebody sees it.
    since: Instant,
}

impl Drop for Shown {
    fn drop(&mut self) {
        WINDOWS.lock().unwrap().retain(|h| *h != self.hwnd.0 as isize);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// What they have to show.
#[derive(Default)]
struct Facts {
    now: faces::Now,
    reading: Option<Reading>,
    track: Option<Track>,
    levels: Vec<f32>,
    week: hours::Week,
    verse: Option<Verse>,
}

/// Kept as long as one of them is on.
struct Tools {
    d3d: ID3D11Device,
    dcomp: IDCompositionDevice,
}

impl Tools {
    fn new() -> Result<Self> {
        let d3d = paint::device()?;
        let dcomp = unsafe { DCompositionCreateDevice(&d3d.cast::<IDXGIDevice>()?)? };
        Ok(Self { d3d, dcomp })
    }
}

impl Shown {
    fn new(tools: &Tools, desktop: &Desktop, spot: Spot) -> Result<Self> {
        let hwnd = desktop.create_widget(spot.at)?;
        WINDOWS.lock().unwrap().push(hwnd.0 as isize);
        let made = (|| unsafe {
            let size = (spot.at.w() as u32, spot.at.h() as u32);
            let canvas = Canvas::bare(tools.d3d.clone(), size, spot.scale)?;
            let target = tools.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = tools.dcomp.CreateVisual()?;
            visual.SetContent(canvas.swap())?;
            target.SetRoot(&visual)?;
            tools.dcomp.Commit()?;
            Ok((canvas, target))
        })();
        match made {
            Ok((canvas, target)) => {
                Ok(Self { spot, hwnd, on: false, paint: Paint { canvas, cover: None }, _target: target, there: Spring::new(0.0), drawn: None, since: Instant::now() })
            }
            Err(e) => {
                WINDOWS.lock().unwrap().retain(|h| *h != hwnd.0 as isize);
                let _ = unsafe { DestroyWindow(hwnd) };
                Err(e)
            }
        }
    }

    /// Draw it if that would look different. True while it moves by itself.
    fn draw(&mut self, facts: &Facts, seconds: f32) -> Result<bool> {
        let there = match self.spot.kind {
            Kind::Song => facts.track.is_some(),
            Kind::Bars => facts.levels.iter().any(|l| *l > 0.0),
            Kind::Stats => facts.reading.is_some(),
            Kind::Clock(_) | Kind::Games => true,
            Kind::Lyrics => facts.track.as_ref().is_some_and(|t| t.playing) && facts.verse.is_some(),
        };
        self.there.to = there as u8 as f32;
        self.there.step(seconds);
        let what = match self.spot.kind {
            Kind::Clock(_) => format!("{:?} {:?}", facts.now, self.spot.ink),
            Kind::Stats => format!("{:?}", rows(facts.reading.as_ref())),
            Kind::Song => format!("{:?}", facts.track.as_ref().map(|t| (&t.title, &t.artist, t.playing, t.cover_id))),
            Kind::Bars => String::new(),
            Kind::Games => format!("{:?}", facts.week),
            Kind::Lyrics => format!("{:?}", facts.verse.as_ref().map(|v| (v.n, &v.line, &v.next))),
        };
        let moves = !self.there.still();
        let dancing = self.spot.kind == Kind::Bars && there;
        if !moves && !dancing && self.drawn.as_ref() == Some(&what) {
            return Ok(false);
        }
        // What leaves is drawn as it was, not without a name.
        if self.spot.kind == Kind::Song && there {
            self.paint.load_cover(facts.track.as_ref())?;
        }
        let p = &self.paint;
        p.frame(|| contents(p, &self.spot, facts, self.there.at))?;
        // Not before the last step is drawn is it as it should be.
        self.drawn = (!moves).then_some(what);
        Ok(moves || self.drawn.is_none())
    }
}

/// How often a shadow lies on itself: a wide one that calms what is behind,
/// and a narrow one for the edges.
type Shade = (u32, u32);
const LARGE: Shade = (2, 2);
/// Thin strokes leave little of a shadow once it is soft.
const SMALL: Shade = (4, 4);

/// Draw something with a soft shadow, so that white can be read on white.
fn lifted(c: &Canvas, alpha: f32, (wide, narrow): Shade, draw: impl FnOnce() -> Result<()>) -> Result<()> {
    unsafe {
        let screen = c.dc.GetTarget()?;
        let list = c.dc.CreateCommandList()?;
        c.dc.SetTarget(&list);
        let drawn = draw();
        c.dc.SetTarget(&screen);
        list.Close()?;
        drawn?;
        let set = |e: &ID2D1Effect, what: D2D1_SHADOW_PROP, v: &[f32]| {
            let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v));
            e.SetValue(what.0 as u32, D2D1_PROPERTY_TYPE_UNKNOWN, bytes)
        };
        c.veil(alpha, 0.0, || {
            // It was recorded at its final size.
            c.dc.SetTransform(&Matrix3x2::identity());
            for (blur, down, dark, times) in [(9.0, 1.5, 0.42, wide), (1.8, 0.6, 0.42, narrow)] {
                let shadow = c.dc.CreateEffect(&CLSID_D2D1Shadow)?;
                shadow.SetInput(0, &list, true);
                set(&shadow, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION, &[blur * c.scale])?;
                set(&shadow, D2D1_SHADOW_PROP_COLOR, &[0.0, 0.0, 0.0, dark])?;
                let at = Vector2 { X: 0.0, Y: down * c.scale };
                let shadow = shadow.GetOutput()?;
                for _ in 0..times {
                    c.dc.DrawImage(&shadow, Some(&at), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                }
            }
            c.dc.DrawImage(&list, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            c.dc.SetTransform(&c.base());
            Ok(())
        })
    }
}

/// Names, values, and how full a line below them is.
fn rows(r: Option<&Reading>) -> Vec<(&'static str, String, Option<f32>)> {
    let Some(r) = r else { return Vec::new() };
    let part = |(used, all): (u64, u64)| used as f32 / all.max(1) as f32;
    let mut out = vec![("CPU", format!("{:.0}%", r.cpu), Some(r.cpu / 100.0))];
    if let Some(g) = r.gpu {
        let heat = r.heat.map_or(String::new(), |h| format!("{h:.0}°   "));
        out.push(("GPU", format!("{heat}{g:.0}%"), Some(g / 100.0)));
    }
    out.push(("RAM", sensors::room(r.memory.0), Some(part(r.memory))));
    out.extend(r.video.map(|v| ("VRAM", sensors::room(v.0), Some(part(v)))));
    out.push(("Download", sensors::speed(r.down), None));
    out.push(("Upload", sensors::speed(r.up), None));
    out
}

fn contents(p: &Paint, spot: &Spot, f: &Facts, there: f32) -> Result<()> {
    let kind = spot.kind;
    let alpha = there.clamp(0.0, 1.0);
    if alpha == 0.0 {
        return Ok(());
    }
    let (w, h) = kind.size();
    let (x, y) = (EDGE, EDGE);
    if kind == Kind::Bars {
        return bars(p, &f.levels, x, y + h / 2.0, h, alpha);
    }
    if kind == Kind::Song {
        lifted(p, alpha, (1, 1), || p.draw_cover(x, y, h, 14.0, 1.0, WHITE))?;
    }
    lifted(p, alpha, if matches!(kind, Kind::Clock(_)) { LARGE } else { SMALL }, || match kind {
        Kind::Clock(face) => faces::draw(p, face, &f.now, (x, y), spot.ink),
        Kind::Stats => {
            let mut y = y;
            for (name, value, full) in rows(f.reading.as_ref()) {
                p.line(name, 14.0, 500, Align::Left, rect(x, y, w, 22.0), faded(WHITE, 0.88))?;
                p.line(&value, 15.0, 600, Align::Right, rect(x, y, w, 22.0), WHITE)?;
                if let Some(full) = full {
                    p.pill(rect(x, y + 27.0, w, 3.0), 1.5, faded(WHITE, 0.28))?;
                    p.pill(rect(x, y + 27.0, (w * full.clamp(0.0, 1.0)).max(3.0), 3.0), 1.5, WHITE)?;
                    y += 43.0;
                } else {
                    y += 27.0;
                }
            }
            Ok(())
        }
        Kind::Games => games(p, &f.week, x, y, w),
        Kind::Lyrics => {
            let Some(v) = &f.verse else { return Ok(()) };
            let size = (32.0 * w / p.line_width(&v.line, 32.0, 600)?.max(w)).max(20.0);
            p.line(&v.line, size, 600, Align::Center, rect(x, y, w, 50.0), WHITE)?;
            p.line(&v.next, 18.0, 500, Align::Center, rect(x, y + 58.0, w, 28.0), faded(WHITE, 0.72))
        }
        _ => {
            let Some(t) = &f.track else { return Ok(()) };
            let (left, wide) = (x + h + 18.0, w - h - 18.0);
            let top = if t.artist.is_empty() { y + 28.0 } else { y + 15.0 };
            p.line(&t.title, 22.0, 600, Align::Left, rect(left, top, wide, 32.0), WHITE)?;
            p.line(&t.artist, 16.0, 500, Align::Left, rect(left, y + 47.0, wide, 24.0), faded(WHITE, 0.92))
        }
    })
}

/// The days of this week, and what was played the most.
fn games(p: &Paint, week: &hours::Week, x: f32, y: f32, w: f32) -> Result<()> {
    const TALL: f32 = 72.0;
    let all: u32 = week.days.iter().sum();
    p.line("Games this week", 14.0, 500, Align::Left, rect(x, y, w, 22.0), faded(WHITE, 0.88))?;
    p.line(&if all < 60 { "None yet".into() } else { hours::long(all as u64) }, 15.0, 600, Align::Right, rect(x, y, w, 22.0), WHITE)?;
    let most = week.days.iter().copied().max().unwrap_or(0).max(3600) as f32;
    let each = (w + 12.0) / 7.0;
    for (i, d) in week.days.iter().enumerate() {
        let (left, wide) = (x + i as f32 * each, each - 12.0);
        let h = (TALL * *d as f32 / most).max(3.0);
        let now = i == week.today;
        p.pill(rect(left, y + 32.0 + TALL - h, wide, h), h.min(8.0) / 2.0, faded(WHITE, if now { 1.0 } else if *d < 60 { 0.28 } else { 0.62 }))?;
        p.line(&DAYS[(i + 1) % 7][..1], 12.0, if now { 600 } else { 500 }, Align::Center, rect(left - 6.0, y + 108.0, each, 18.0), faded(WHITE, if now { 1.0 } else { 0.8 }))?;
    }
    for (i, (name, d)) in week.top.iter().enumerate() {
        let top = y + 136.0 + i as f32 * 26.0;
        p.line(name, 14.0, 500, Align::Left, rect(x, top, w - 90.0, 22.0), faded(WHITE, 0.92))?;
        p.line(&hours::long(*d as u64), 14.0, 600, Align::Right, rect(x + w - 90.0, top, 90.0, 22.0), WHITE)?;
    }
    Ok(())
}

/// One for each band of the music, around the middle line `y`.
fn bars(p: &Paint, levels: &[f32], x: f32, y: f32, tall: f32, alpha: f32) -> Result<()> {
    const WIDE: f32 = 5.0;
    let step = 9.95;
    let row = |more: f32, down: f32, c: D2D1_COLOR_F| -> Result<()> {
        // One brush for all of them; making it takes longer than drawing.
        let brush = p.brush(c)?;
        for (i, l) in levels.iter().enumerate() {
            let h = WIDE + l * (tall - WIDE);
            let r = rect(x + i as f32 * step - more, y - h / 2.0 - more + down, WIDE + 2.0 * more, h + 2.0 * more);
            let round = WIDE / 2.0 + more;
            unsafe { p.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: round, radiusY: round }, &brush) };
        }
        Ok(())
    };
    // A shadow of its own that costs next to nothing, thirty times a second.
    for (more, dark) in [(5.0, 0.05), (3.0, 0.08), (1.2, 0.14)] {
        row(more, 1.0, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: dark * alpha })?;
    }
    row(0.0, 0.0, faded(WHITE, 0.95 * alpha))
}

/// Follow the bands, a little smoother than they are.
fn dance(levels: &mut Vec<f32>, bands: &audio::Bands, playing: bool, seconds: f32) {
    levels.resize(bands.len(), 0.0);
    let near = |i: usize| bands[i.min(bands.len() - 1)];
    for (i, l) in levels.iter_mut().enumerate() {
        let loud = near(i) * 0.5 + (near(i.saturating_sub(1)) + near(i + 1)) * 0.25;
        let to = if playing { ((loud - 0.22) * 1.5).clamp(0.0, 1.0) } else { 0.0 };
        *l += (to - *l) * (seconds * 16.0).min(1.0);
        if !playing && *l < 0.004 {
            *l = 0.0;
        }
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let mut tools: Option<Tools> = None;
        let mut all: Vec<Shown> = Vec::new();
        let mut facts = Facts::default();
        let mut last = Instant::now();
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let plan = PLAN.lock().unwrap().clone();
            if tools.as_ref().is_some_and(|t| t.d3d.GetDeviceRemovedReason().is_err()) {
                all.clear();
                tools = None;
            }
            arrange(&mut all, &mut tools, &plan)?;

            let seen = |k: Kind| plan.spots.iter().any(|s| s.kind == k && s.seen);
            let listens = seen(Kind::Song) || seen(Kind::Bars) || seen(Kind::Lyrics) && lyrics::on();
            media::watch(media::WIDGETS, listens);
            let mut wait = u32::MAX;
            facts.now = plan.now;
            if seen(Kind::Stats) {
                let new = sensors::now();
                wait = wait.min(if new.is_some() { 1000 } else { 350 });
                facts.reading = new.or(facts.reading.take());
            }
            if seen(Kind::Games) {
                facts.week = hours::this_week();
                wait = wait.min(60_000);
            }
            if listens {
                let new = media::now();
                let fresh = all.iter().filter(|a| a.spot.seen && matches!(a.spot.kind, Kind::Song | Kind::Bars | Kind::Lyrics)).any(|a| a.since.elapsed() < ANSWER);
                if new.is_some() || !fresh {
                    facts.track = new;
                } else {
                    wait = wait.min(ANSWER.as_millis() as u32);
                }
            }
            if seen(Kind::Lyrics) {
                facts.verse = facts.track.as_ref().and_then(lyrics::of);
                if let Some(v) = facts.verse.as_ref().filter(|_| facts.track.as_ref().is_some_and(|t| t.playing)) {
                    wait = wait.min((v.left * 1000.0).clamp(20.0, 60_000.0) as u32);
                }
            }
            let playing = seen(Kind::Bars) && facts.track.as_ref().is_some_and(|t| t.playing);
            audio::listen(audio::WIDGETS, playing);
            let step = last.elapsed().as_secs_f32().min(0.05);
            last = Instant::now();
            if seen(Kind::Bars) {
                dance(&mut facts.levels, &audio::bands(), playing, step);
                if playing || facts.levels.iter().any(|l| *l > 0.0) {
                    wait = wait.min(BEAT.as_millis() as u32);
                }
            }
            for a in all.iter_mut().filter(|a| a.spot.seen) {
                if a.draw(&facts, step)? && a.spot.kind != Kind::Bars {
                    wait = wait.min(12);
                }
            }
            MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

/// Make the windows match the plan.
fn arrange(all: &mut Vec<Shown>, tools: &mut Option<Tools>, plan: &Plan) -> Result<()> {
    let wanted = |a: &Shown| plan.spots.iter().any(|s| (s.kind, s.copy) == (a.spot.kind, a.spot.copy));
    // Those of an Explorer that has ended are gone already.
    all.retain(|a| wanted(a) && unsafe { IsWindow(Some(a.hwnd)) }.as_bool());
    let stale = STALE.swap(false, SeqCst);
    let Some(desktop) = plan.desktop.filter(Desktop::alive) else {
        all.clear();
        return Ok(());
    };
    for spot in &plan.spots {
        let i = match all.iter().position(|a| (a.spot.kind, a.spot.copy) == (spot.kind, spot.copy)) {
            Some(i) => i,
            // No memory for one that nobody sees yet.
            None if !spot.seen => continue,
            None => {
                if tools.is_none() {
                    *tools = Some(Tools::new()?);
                }
                let Some(t) = tools else { continue };
                all.push(Shown::new(t, &desktop, Spot { seen: false, ..spot.clone() })?);
                all.len() - 1
            }
        };
        let a = &mut all[i];
        if (a.spot.at, a.spot.scale) != (spot.at, spot.scale) {
            desktop.move_widget(a.hwnd, spot.at)?;
            a.paint.canvas.resize((spot.at.w() as u32, spot.at.h() as u32))?;
            a.paint.canvas.scale = spot.scale;
            a.drawn = None;
        }
        if stale && !desktop.holds(a.hwnd) {
            desktop.raise_widget(a.hwnd)?;
        }
        if spot.seen && !a.spot.seen {
            a.since = Instant::now();
        }
        a.spot = spot.clone();
        if a.on == plan.game {
            a.on = !plan.game;
            let _ = unsafe { ShowWindow(a.hwnd, if a.on { SW_SHOWNA } else { SW_HIDE }) };
        }
    }
    if plan.spots.is_empty() {
        *tools = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const NOW: faces::Now = faces::Now { hour: 21, minute: 47, weekday: 3, day: 24, month: 9, year: 2027, hours24: true };
    const FACES: [Face; 13] = [
        Face::Large, Face::Thin, Face::Stacked, Face::Weekday, Face::Words, Face::Line, Face::Serif, Face::Flip, Face::Hands, Face::Ring, Face::Dots,
        Face::Segments, Face::Terminal,
    ];

    /// Every clock on one sheet into `RP_SHOTS`, on a wallpaper from `RP_WALL`.
    #[test]
    #[ignore]
    fn picture_of_the_clocks() {
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let d3d = paint::device().unwrap();
        for (name, now) in [("24", NOW), ("12", faces::Now { hours24: false, hour: 22, minute: 58, weekday: 3, day: 30, ..NOW })] {
            let mut sheet = match std::env::var("RP_WALL") {
                Ok(w) => image::open(w).unwrap().resize_to_fill(2400, 1700, image::imageops::FilterType::Triangle).into_rgba8(),
                _ => image::RgbaImage::from_pixel(2400, 1700, image::Rgba([70, 90, 120, 255])),
            };
            let (mut x, mut y, mut row) = (0, 0, 0);
            for f in FACES {
                let (w, h) = faces::size(f);
                let (w, h) = ((w + 2.0 * EDGE) as u32, (h + 2.0 * EDGE) as u32);
                let mut p = Paint { canvas: Canvas::bare(d3d.clone(), (w, h), 1.0).unwrap(), cover: None };
                p.load_cover(None).unwrap();
                let spot = Spot { kind: Kind::Clock(f), copy: 0, at: Rect::default(), scale: 1.0, seen: true, ink: WHITE };
                if x + w > 2400 {
                    (x, y, row) = (0, y + row, 0);
                }
                let back = image::imageops::crop_imm(&sheet, x, y, w, h).to_image();
                let px: Vec<u8> = back.pixels().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
                let back = p.bitmap(&px, w, h).unwrap();
                p.frame(|| {
                    p.show(&back, rect(0.0, 0.0, w as f32, h as f32), 1.0);
                    contents(&p, &spot, &Facts { now, ..Default::default() }, 1.0)
                })
                .unwrap();
                image::imageops::overlay(&mut sheet, &p.snapshot().unwrap(), x as i64, y as i64);
                (x, row) = (x + w, row.max(h));
            }
            sheet.save(dir.join(format!("clocks_{name}.png"))).unwrap();
        }
    }

    fn monitors() -> Vec<Monitor> {
        let m = |id: &str, l, primary| Monitor { id: id.into(), rect: Rect::new(l, 0, l + 1920, 1080), primary };
        vec![m("a", -1920, false), m("b", 0, true)]
    }

    #[test]
    fn they_stay_on_their_monitor() {
        let mut c = config::Widgets::default();
        c.clock = Widget { on: true, x: 100, y: 0, monitor: "a".into(), ..Default::default() };
        c.song = Widget { on: true, monitor: "gone".into(), ..Default::default() };
        let all = spots(&c, &monitors(), &[], false, |_| 1.0);
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].at.r, all[0].at.t), (30, -30), "only the shadow reaches over the edge");
        assert_eq!((all[1].at.l + all[1].at.r) / 2, 960, "on the main one, as its own is gone");
        assert!(all.iter().all(|s| s.seen));
        // The same one again on the other monitor.
        let more = |what: &str, monitor: &str| config::More { what: what.into(), at: Widget { on: true, monitor: monitor.into(), ..Default::default() } };
        c.more = vec![more("song", "a"), more("song", "gone"), more("odd", "a")];
        let all = spots(&c, &monitors(), &[], false, |_| 1.0);
        assert_eq!(all.iter().map(|s| (s.kind, s.copy)).collect::<Vec<_>>(), [(Kind::Clock(Face::Large), 0), (Kind::Song, 0), (Kind::Song, 1)]);
        assert_eq!((all[2].at.l + all[2].at.r) / 2, -960);
    }

    #[test]
    fn nobody_sees_a_covered_one() {
        let mut c = config::Widgets::default();
        (c.clock.on, c.stats.on) = (true, true);
        let seen = |covers: &[Rect], away| spots(&c, &monitors(), covers, away, |_| 1.0).iter().map(|s| s.seen).collect::<Vec<_>>();
        assert_eq!(seen(&[], false), [true, true]);
        assert_eq!(seen(&[], true), [false, false]);
        assert_eq!(seen(&[Rect::new(0, 0, 1400, 1080)], false), [false, true]);
    }

    #[test]
    fn bars_come_to_rest() {
        let mut levels = Vec::new();
        for _ in 0..30 {
            dance(&mut levels, &[0.9; 64], true, 0.033);
        }
        assert!(levels.iter().all(|l| *l > 0.9));
        for _ in 0..30 {
            dance(&mut levels, &[0.9; 64], false, 0.033);
        }
        assert!(levels.iter().all(|l| *l == 0.0));
    }

    pub fn cover() -> image::RgbaImage {
        image::RgbaImage::from_fn(192, 192, |x, y| {
            let far = ((x as f32 - 130.0).hypot(y as f32 - 70.0) / 150.0).min(1.0);
            image::Rgba([(235.0 - 150.0 * far) as u8, (120.0 - 70.0 * far) as u8, (90.0 + 60.0 * far) as u8, 255])
        })
    }

    pub fn song() -> Track {
        Track {
            title: "Weightless".into(), artist: "Marconi Union".into(), playing: true, position: 73.0, length: 494.0,
            seen: Instant::now(), cover_id: 1, cover: Some(std::sync::Arc::new(cover())),
        }
    }

    pub fn reading() -> Reading {
        Reading {
            cpu: 23.0, gpu: Some(61.0), card: String::new(), heat: Some(64.0), video: Some((5_400 << 20, 12 << 30)),
            memory: (14_900 << 20, 32 << 30), down: 1_240_000.0, up: 86_000.0,
        }
    }

    /// Files into `RP_SHOTS`: all four on a wallpaper from `RP_WALL`, on
    /// white and on black. Opens no window.
    #[test]
    #[ignore]
    fn picture_of_the_widgets() {
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let photos = std::env::var("RP_WALL").unwrap_or_default();
        let photos = photos.split(';').filter(|p| !p.is_empty()).map(|p| image::open(p).unwrap().resize_to_fill(1920, 1080, image::imageops::FilterType::Triangle).into_rgba8());
        let plain = [255, 0].map(|v| image::RgbaImage::from_pixel(1920, 1080, image::Rgba([v, v, v, 255])));
        let facts = Facts {
            now: NOW, reading: Some(reading()), track: Some(song()),
            levels: (0..64).map(|i| (0.45 + 0.4 * (i as f32 * 0.7).sin() * (i as f32 * 0.23).cos()) * (1.0 - i as f32 / 90.0)).collect(),
            week: hours::Week { days: [3000, 7200, 0, 5400, 1200, 0, 0], today: 4, top: vec![("Tin Robots 2".into(), 9000), ("The Long Road to the Lighthouse".into(), 4000), ("Fern".into(), 900)] },
            verse: Some(Verse { n: 3, line: "This is the line that is sung right now".into(), next: "And this one comes after it".into(), left: 2.0 }),
        };
        let mut c = config::Widgets::default();
        for w in [&mut c.clock, &mut c.bars, &mut c.stats, &mut c.song, &mut c.games, &mut c.lyrics] {
            w.on = true;
        }
        let main = [Monitor { id: "a".into(), rect: Rect::new(0, 0, 1920, 1080), primary: true }];
        let d3d = paint::device().unwrap();
        for (n, wall) in plain.into_iter().chain(photos).enumerate() {
            let mut whole = wall.clone();
            for spot in spots(&c, &main, &[], false, |_| 1.0) {
                let (w, h) = (spot.at.w() as u32, spot.at.h() as u32);
                let mut p = Paint { canvas: Canvas::bare(d3d.clone(), (w, h), 1.0).unwrap(), cover: None };
                p.load_cover(facts.track.as_ref()).unwrap();
                let (l, t) = (spot.at.l, spot.at.t);
                let mut px = Vec::new();
                for y in 0..h as i32 {
                    for x in 0..w as i32 {
                        let [r, g, b, _] = wall.get_pixel((x + l).clamp(0, 1919) as u32, (y + t).clamp(0, 1079) as u32).0;
                        px.extend([b, g, r, 255]);
                    }
                }
                let back = p.bitmap(&px, w, h).unwrap();
                p.frame(|| {
                    p.show(&back, rect(0.0, 0.0, w as f32, h as f32), 1.0);
                    contents(&p, &spot, &facts, 1.0)
                })
                .unwrap();
                image::imageops::overlay(&mut whole, &p.snapshot().unwrap(), l as i64, t as i64);
            }
            whole.save(dir.join(format!("widgets_{n}.png"))).unwrap();
        }
    }

    /// How long the thread works for one picture of each, at 4K sizes.
    #[test]
    #[ignore]
    fn cost_of_a_picture() {
        let d3d = paint::device().unwrap();
        let facts = Facts {
            now: NOW, reading: Some(reading()), track: Some(song()), levels: vec![0.6; 64], ..Default::default()
        };
        for kind in [Kind::Clock(Face::Large), Kind::Bars, Kind::Stats, Kind::Song] {
            let (w, h) = kind.size();
            let size = (((w + 2.0 * EDGE) * 2.0) as u32, ((h + 2.0 * EDGE) * 2.0) as u32);
            let mut p = Paint { canvas: Canvas::bare(d3d.clone(), size, 2.0).unwrap(), cover: None };
            p.load_cover(facts.track.as_ref()).unwrap();
            let mut took = Duration::ZERO;
            for _ in 0..100 {
                std::thread::sleep(BEAT);
                let began = Instant::now();
                p.frame(|| contents(&p, &Spot { kind, copy: 0, at: Rect::default(), scale: 2.0, seen: true, ink: WHITE }, &facts, 1.0)).unwrap();
                took += began.elapsed();
            }
            println!("{kind:?}: {:?}", took / 100);
        }
    }

    /// The same layers as on the desktop, in a window far outside of all
    /// screens, to see whether Windows puts them together the right way. The
    /// first picture stays black, also where the wallpaper is: Windows does
    /// not print a window without a bitmap of its own.
    #[test]
    #[ignore]
    fn layers_like_the_desktop() {
        layers(WS_EX_NOREDIRECTIONBITMAP, "layers");
        layers(WINDOW_EX_STYLE(0), "layers_plain");
    }

    fn layers(raised: WINDOW_EX_STYLE, name: &str) {
        windows_core::link!("user32.dll" "system" fn PrintWindow(window: HWND, dc: HDC, flags: u32) -> windows_core::BOOL);
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_core::w;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let me = GetModuleHandleW(None).unwrap().into();
            let ex = raised | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let (x, y) = (-9000, -9000);
            let host = CreateWindowExW(ex, w!("STATIC"), w!("A test of RustPaper"), WS_POPUP, x, y, 700, 300, None, None, Some(me), None).unwrap();
            let style = WS_CHILD | WS_VISIBLE;
            let icons = CreateWindowExW(WS_EX_LAYERED, w!("STATIC"), w!("icons"), style, 0, 0, 60, 60, Some(host), None, Some(me), None).unwrap();
            SetLayeredWindowAttributes(icons, COLORREF(0), 255, LWA_ALPHA).unwrap();
            let _ = ShowWindow(host, SW_SHOWNOACTIVATE);
            let desktop = Desktop::of(host, icons);
            let area = Rect::new(x, y, x + 700, y + 300);
            let frame = desktop.create_frame(area).unwrap();
            let wall = desktop.create_window(frame).unwrap();
            let gpu = crate::gpu::Gpu::new().unwrap();
            let blue = r"void mainImage(out vec4 c, in vec2 p) { c = vec4(0.1, 0.3, 0.9, 1.0); }";
            let mut shader = crate::render::open(&gpu, &mut Default::default(), wall, (700, 300), &crate::source::Media::Shader(blue.into()), &Default::default()).unwrap();
            let _ = ShowWindow(wall, SW_SHOWNA);
            let _ = ShowWindow(frame, SW_SHOWNA);
            let tools = Tools::new().unwrap();
            let spot = Spot { kind: Kind::Clock(Face::Large), copy: 0, at: Rect::new(x + 40, y + 20, x + 620, y + 258), scale: 1.0, seen: true, ink: WHITE };
            let mut shown = Shown::new(&tools, &desktop, spot).unwrap();
            let _ = ShowWindow(shown.hwnd, SW_SHOWNA);
            assert!(desktop.holds(shown.hwnd));
            let later = desktop.create_frame(area).unwrap();
            assert!(!desktop.holds(shown.hwnd), "a new wallpaper came between");
            desktop.raise_widget(shown.hwnd).unwrap();
            assert!(desktop.holds(shown.hwnd));
            DestroyWindow(later).unwrap();
            let facts = Facts { now: NOW, ..Default::default() };
            for i in 0..60 {
                let audio = audio::SILENCE;
                shader.frame(&gpu, &crate::render::Frame { time: i as f64 / 30.0, fps: 30, cursor: None, audio: &audio, drift: Default::default(), taps: Default::default() }).unwrap();
                shown.draw(&facts, 0.016).unwrap();
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: 700, biHeight: -300, biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            SelectObject(dc, bmp.into());
            assert!(PrintWindow(host, dc, 2).as_bool());
            let px = std::slice::from_raw_parts(bits as *const [u8; 4], 700 * 300);
            let shot = image::RgbaImage::from_fn(700, 300, |x, y| {
                let [b, g, r, _] = px[(y * 700 + x) as usize];
                image::Rgba([r, g, b, 255])
            });
            shot.save(PathBuf::from(std::env::var("RP_SHOTS").unwrap()).join(format!("{name}.png"))).unwrap();
            drop(shown);
            let _ = DestroyWindow(host);
        }
    }
}
