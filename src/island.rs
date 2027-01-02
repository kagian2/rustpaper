//! The pill at the top of the screen: clock, music and its controls.
//!
//! It has its own small window and draws only while something moves. Hidden,
//! or showing just the time, it does no work between minutes.

use std::{
    cell::RefCell,
    path::PathBuf,
    sync::{
        Mutex, Once,
        atomic::{AtomicIsize, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct2D::{Common::*, *},
        Gdi::*,
    },
    System::{Com::*, LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime, Threading::GetCurrentThreadId},
    UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::{
    audio,
    config::{self, Show},
    geom::Rect,
    live, lyrics, phone, shelf,
    media::{self, Button, Track},
    paint::{Align, Canvas, faded, rect},
    platform,
    popup::inside,
    sensors::{self, Reading},
    clips, theme, timer, todo, ui,
    volume::{self, About, Sound},
};

/// The window, in units of 1/96 inch before scaling. The pill moves inside it.
const W: f32 = 440.0;
const H: f32 = 580.0;
const LOOK: Duration = Duration::from_millis(250);
/// How long a new song stays in sight when windows are in the way.
const PEEK: Duration = Duration::from_secs(4);
/// And how long the volume.
const LOUD: Duration = Duration::from_millis(1500);
/// Height of the row with the load of the PC.
const STATS: f32 = 56.0;
/// Of the tabs below it, and what they show.
const TABS: f32 = 40.0;
const PAGE: f32 = 122.0;
/// Of something that goes on, like a download, and how many of them fit.
const LINE: f32 = 40.0;
const LINES: usize = 3;
const ROW: f32 = 28.0;
/// What fits on a page.
const ROWS: usize = 4;
const CHIPS: [u64; 4] = [5, 15, 25, 60];

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Tab {
    #[default]
    Today,
    Tasks,
    Copied,
    Shelf,
}

const ALL_TABS: [(Tab, char, &str); 4] = [(Tab::Today, '\u{E787}', "Today"), (Tab::Tasks, '\u{E73E}', "To do"), (Tab::Copied, '\u{E77F}', "Copied"), (Tab::Shelf, '\u{E7B8}', "Shelf")];
/// Files next to each other on the shelf, and how wide each is.
const FILES: usize = 5;
const FILE: f32 = 72.0;

/// What a click in the lower half does.
#[derive(Clone, PartialEq, Debug)]
enum Press {
    Tab(Tab),
    Timer(u64),
    Stop,
    Tick(usize),
    Clear,
    Copy(String),
    /// What goes on, by its number.
    Live(usize),
    /// On the shelf: a file, its cross, and what can be done with all.
    File(PathBuf),
    Off(PathBuf),
    All(Whole),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Whole {
    Drag,
    Copy,
    Phone,
    Clear,
}

static CONFIG: Mutex<Option<config::Island>> = Mutex::new(None);

/// Its window, once there is one.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

pub fn configure(c: &config::Island) {
    *CONFIG.lock().unwrap() = Some(c.clone());
    volume::follow(c.on && c.volume);
    live::configure(c.on && c.live);
    shelf::configure(c.on && c.more && c.shelf);
    if c.on {
        begin();
    }
}

/// A timer is over. Whoever started one sees that, also with the island off.
pub fn ring() {
    begin();
}

/// Start it, or wake it up.
fn begin() {
    static START: Once = Once::new();
    START.call_once(|| {
        crate::load::spawn(|| {
            if let Err(e) = run() {
                log::error!("island: {e:#}");
            }
        });
    });
    let _ = unsafe { PostMessageW(Some(HWND(WINDOW.load(SeqCst) as _)).filter(|h| !h.is_invalid()), WM_NULL, WPARAM(0), LPARAM(0)) };
}

fn config() -> config::Island {
    CONFIG.lock().unwrap().clone().unwrap_or_default()
}

static THREAD: AtomicU32 = AtomicU32::new(0);

/// Have it look around now; something is new.
pub fn poke() {
    let thread = THREAD.load(SeqCst);
    if thread != 0 {
        let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// How fast everything of ours moves, in percent.
static PACE: AtomicU32 = AtomicU32::new(100);

pub fn set_pace(percent: u32) {
    PACE.store(percent.clamp(50, 400), SeqCst);
}

/// 1 is as fast as usual.
pub fn pace() -> f32 {
    PACE.load(SeqCst) as f32 / 100.0
}

/// A value on a spring: quick, with a touch of overshoot.
#[derive(Clone, Copy)]
pub struct Spring {
    pub at: f32,
    pub to: f32,
    pub speed: f32,
}

impl Spring {
    pub fn new(at: f32) -> Self {
        Self { at, to: at, speed: 0.0 }
    }

    pub fn step(&mut self, seconds: f32) {
        self.advance(seconds * pace());
    }

    fn advance(&mut self, seconds: f32) {
        // Small steps stay stable at any frame rate.
        let n = (seconds / 0.004).ceil().max(1.0);
        for _ in 0..n as u32 {
            let dt = seconds / n;
            self.speed += ((self.to - self.at) * 560.0 - self.speed * 39.0) * dt;
            self.at += self.speed * dt;
        }
        if (self.to - self.at).abs() < 0.002 && self.speed.abs() < 0.02 {
            *self = Self::new(self.to);
        }
    }

    pub fn still(&self) -> bool {
        self.at == self.to && self.speed == 0.0
    }
}

#[derive(Default)]
struct Mouse {
    over: bool,
    clicked: Option<(f32, f32)>,
    at: (f32, f32),
    /// Where the button went down, and that the mouse moved on from there.
    down: Option<(f32, f32)>,
    pulls: bool,
    /// Turns of the wheel, and that files were dropped.
    rolled: i32,
    got: bool,
}

thread_local! {
    static MOUSE: RefCell<Mouse> = RefCell::default();
}

pub struct Paint {
    pub canvas: Canvas,
    pub cover: Option<(u32, ID2D1BitmapBrush, D2D1_COLOR_F)>,
}

impl std::ops::Deref for Paint {
    type Target = Canvas;

    fn deref(&self) -> &Canvas {
        &self.canvas
    }
}

impl Paint {
    pub fn load_cover(&mut self, t: Option<&Track>) -> Result<()> {
        let Some((id, image)) = t.and_then(|t| Some((t.cover_id, t.cover.as_ref()?))) else {
            self.cover = None;
            return Ok(());
        };
        if self.cover.as_ref().is_some_and(|c| c.0 == id) {
            return Ok(());
        }
        let (w, h) = image.dimensions();
        let mut px = image.as_raw().clone();
        let (mut sum, mut total) = ([0f32; 3], 0f32);
        for [r, g, b, a] in px.as_chunks_mut::<4>().0 {
            let (hi, lo) = ((*r).max(*g).max(*b) as f32, (*r).min(*g).min(*b) as f32);
            // Lively pixels count the most.
            let weight = (hi - lo).powi(2) + 1.0;
            for (s, v) in sum.iter_mut().zip([*r, *g, *b]) {
                *s += v as f32 * weight;
            }
            total += weight;
            (*r, *b, *a) = (*b, *r, 255);
        }
        // As bright as it can be without changing the hue.
        let top = sum.iter().fold(1.0, |a: f32, b| a.max(*b)) / total;
        let mut c = sum.map(|s| s / total / top);
        let light = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        if light < 0.45 {
            let mix = (0.45 - light) / (1.0 - light);
            c = c.map(|v| v + (1.0 - v) * mix);
        }
        self.cover = Some((id, self.picture(&px, w, h)?, D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a: 1.0 }));
        Ok(())
    }

    pub fn draw_cover(&self, x: f32, y: f32, size: f32, radius: f32, alpha: f32, ink: D2D1_COLOR_F) -> Result<()> {
        let r = rect(x, y, size, size);
        let Some((_, brush, _)) = &self.cover else {
            self.pill(r, radius, faded(ink, 0.16 * alpha))?;
            return self.text("♪", size * 0.5, true, Align::Center, r, faded(ink, 0.7 * alpha));
        };
        unsafe {
            let k = size / 192.0;
            brush.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
            brush.SetOpacity(alpha.clamp(0.0, 1.0));
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, brush);
        }
        Ok(())
    }

    fn bars(&self, x: f32, y: f32, levels: &[f32; 5], tall: f32, c: D2D1_COLOR_F) -> Result<()> {
        for (i, l) in levels.iter().enumerate() {
            let h = 3.0 + l * (tall - 3.0);
            self.pill(rect(x + i as f32 * 5.0, y - h / 2.0, 3.0, h), 1.5, c)?;
        }
        Ok(())
    }
}

/// Where the buttons are when open, from the middle of the pill: x and radius.
const BUTTONS: [(Button, f32); 3] = [(Button::Previous, -64.0), (Button::Toggle, 0.0), (Button::Next, 64.0)];
const BUTTONS_Y: f32 = 142.0;
/// In the icon font of Windows.
const MIC: char = '\u{E720}';
const MIC_OFF: char = '\u{F781}';

struct Island {
    hwnd: HWND,
    paint: Option<Paint>,
    area: Rect,
    config: config::Island,
    w: Spring,
    h: Spring,
    /// 0 is above the edge of the screen, 1 is in place.
    shown: Spring,
    /// 0 is small, 1 is open.
    open: Spring,
    /// What is left of a timer. Then for a moment how long it was, and how far
    /// the pill has grown to say so.
    timer: Option<String>,
    over: Option<Duration>,
    ring: Spring,
    levels: [f32; 5],
    /// 1 is showing the volume instead of the rest.
    loud: Spring,
    /// Where its line ends, 0 to 1.
    level: Spring,
    loud_at: Option<Instant>,
    sound: Sound,
    /// Load of the PC while it is open.
    reading: Option<Reading>,
    track: Option<Track>,
    /// The last song, still drawn while the pill folds away.
    peek: Option<Instant>,
    /// A line of the song, and how wide it is.
    verse: Option<(String, f32)>,
    minute: (u16, u16),
    /// Which change of the colors it shows.
    dyed: u32,
    /// When the windows around were last looked at, and what was found.
    around: Option<Instant>,
    game: bool,
    free: bool,
    at_edge: u32,
    region: (i32, i32, i32, i32),
    tab: Tab,
    /// What goes on, and what just happened, for which the pill grows.
    live: Vec<live::Item>,
    news: Option<live::News>,
    tell: Spring,
    /// Files are carried close by, and right above it.
    carry: Spring,
    catch: bool,
    /// The first file in sight.
    first: usize,
}

pub fn clock_text(hour: u16, minute: u16, hours24: bool) -> String {
    let h = if hours24 { hour } else { (hour + 11) % 12 + 1 };
    format!("{h}:{minute:02}")
}

/// The day of the month so many days from this one, at most a week away.
fn near_day(year: u16, month: u16, day: u16, by: i32) -> i32 {
    let long = |m: u16| match m {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let (d, last) = (day as i32 + by, long(month));
    if d < 1 { d + long(if month == 1 { 12 } else { month - 1 }) } else if d > last { d - last } else { d }
}

fn length_text(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
pub const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

impl Island {
    fn scale(&self) -> f32 {
        self.paint.as_ref().map_or(1.0, |p| p.scale)
    }

    /// Move to the main monitor at the right size.
    fn settle(&mut self) -> Result<()> {
        let Some(m) = platform::monitors().into_iter().find(|m| m.primary) else { return Ok(()) };
        let c = config();
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: m.rect.l, y: m.rect.t }, MONITOR_DEFAULTTOPRIMARY);
            let (mut dpi, mut same) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
            let scale = dpi as f32 / 96.0 * c.size.clamp(70, 160) as f32 / 100.0;
            let (w, h) = ((W * scale).ceil() as i32, (H * scale).ceil() as i32);
            let (x, y) = (m.rect.l + (m.rect.w() - w) / 2, m.rect.t + crate::dock::above());
            let area = Rect::new(x, y, x + w, y + h);
            let lost = self.paint.as_ref().is_some_and(|p| p.lost());
            if area != self.area || self.paint.is_none() || lost {
                self.area = area;
                self.paint = None;
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE)?;
                self.paint = Some(Paint { canvas: Canvas::new(self.hwnd, (w as u32, h as u32), scale)?, cover: None });
                self.region = Default::default();
            }
        }
        self.config = c;
        Ok(())
    }

    /// Decide what to show, four times a second. True if that calls for drawing.
    fn look(&mut self) -> Result<bool> {
        // What is where takes the most time to find out.
        let around = self.around.is_none_or(|t| t.elapsed() + Duration::from_millis(20) >= platform::look_every());
        if around || self.config != config() || self.paint.as_ref().is_none_or(|p| p.lost()) {
            self.settle()?;
            let monitors: Vec<Rect> = platform::monitors().iter().map(|m| m.rect).collect();
            self.game = platform::fullscreen_app(&monitors);
        }
        let c = self.config.clone();
        let over = timer::over();
        let quiet = !c.on && over.is_none() || ui::away() || self.game;
        media::watch(media::ISLAND, c.on && c.music);
        let new = if c.music { media::now() } else { None };
        let song = |t: &Option<Track>| t.as_ref().map(|t| (t.title.clone(), t.artist.clone()));
        let mut changed = song(&new) != song(&self.track)
            || new.as_ref().map(|t| (t.playing, t.cover_id)) != self.track.as_ref().map(|t| (t.playing, t.cover_id));
        if new.as_ref().is_some_and(|t| t.playing) && song(&new) != song(&self.track) {
            self.peek = Some(Instant::now());
        }
        self.track = new;
        let verse = self.track.as_ref().filter(|t| t.playing && lyrics::in_island()).and_then(lyrics::of).map(|v| v.line).filter(|l| !l.is_empty());
        if verse.as_ref() != self.verse.as_ref().map(|v| &v.0) {
            changed = true;
            let wide = |t: &str| self.paint.as_ref().and_then(|p| p.line_width(t, 13.0, 600).ok()).unwrap_or(300.0);
            self.verse = verse.map(|t| { let w = wide(&t); (t, w) });
        }
        let left = timer::left().map(timer::short);
        changed |= left != self.timer || over != self.over;
        let (live, news) = if c.on { (live::now(), live::news()) } else { Default::default() };
        // What it was stays, for the time it takes to fade.
        changed |= live != self.live || news.is_some() != (self.tell.to > 0.0) || news.is_some() && news != self.news;
        self.tell.to = news.is_some() as u8 as f32;
        (self.live, self.news) = (live, news.or(self.news.take()));
        (self.timer, self.over) = (left, over);
        let t = unsafe { GetLocalTime() };
        changed |= std::mem::replace(&mut self.dyed, theme::turn()) != self.dyed;
        changed |= std::mem::replace(&mut self.minute, (t.wHour, t.wMinute)) != (t.wHour, t.wMinute);

        let sound = volume::now();
        if sound.news != self.sound.news {
            self.loud_at = Some(Instant::now());
        }
        changed |= sound != self.sound;
        self.sound = sound;
        let loud = self.loud_at.is_some_and(|t| t.elapsed() < LOUD);
        let reading = if c.stats && self.open.to > 0.0 { sensors::now() } else { None };
        if reading.is_some() && reading != self.reading {
            changed = true;
            self.reading = reading;
        }

        let over = MOUSE.with_borrow(|m| m.over) || self.catch;
        let s = self.scale();
        let middle = (self.area.l + self.area.r) / 2;
        let half = (110.0 * s) as i32;
        let place = Rect::new(middle - half, self.area.t, middle + half, self.area.t + ((c.gap as f32 + 36.0) * s) as i32);
        if around {
            self.free = c.show == Show::Always || platform::opaque_windows().iter().all(|w| w.intersect(place).is_none());
            self.around = Some(Instant::now());
        }
        let free = self.free;
        self.carry(quiet, s);
        // Resting the cursor against the top edge brings it out.
        let edge = platform::cursor().is_some_and(|(x, y)| y <= self.area.t && (place.l..place.r).contains(&x));
        self.at_edge = if edge { self.at_edge + 1 } else { 0 };
        if self.at_edge == 2 || (over && self.shown.to > 0.0) {
            self.peek = Some(Instant::now() - PEEK + Duration::from_millis(900));
        }
        let peeking = self.peek.is_some_and(|p| p.elapsed() < PEEK);
        let content = c.clock || c.date || self.track.is_some() || self.timer.is_some() || self.sound.mic_off || self.running().is_some();
        let level = if self.sound.quiet { 0.0 } else { self.sound.level as f32 / 100.0 };
        if self.shown.at == 0.0 {
            // Nobody sees it change.
            (self.loud, self.level) = (Spring::new(loud as u8 as f32), Spring::new(level));
            self.reading = None;
        }
        self.level.to = level;
        self.shown.to = if !quiet && (loud || self.carry.to > 0.0 || content && (free || peeking) || self.over.is_some() || self.tell.to > 0.0) { 1.0 } else { 0.0 };
        // On its way out it stays what it was.
        if loud || over || self.shown.to > 0.0 {
            self.loud.to = (loud && !over && self.over.is_none()) as u8 as f32;
        }
        Ok(changed)
    }

    fn aim(&mut self) {
        let over = (MOUSE.with_borrow(|m| m.over) || self.catch) && self.shown.to > 0.0;
        if over && self.over.take().is_some() {
            timer::hush();
        }
        self.open.to = over as u8 as f32;
        if over && self.tell.to > 0.0 {
            live::hush();
            self.tell.to = 0.0;
        }
        self.ring.to = self.over.is_some() as u8 as f32;
        let c = &self.config;
        let sign = if self.sound.mic_off { 24.0 } else { 0.0 };
        let (stats, wide) = if c.stats || c.more { (if c.stats { STATS } else { 0.0 }, 400.0) } else { (0.0, 260.0) };
        let stats = stats + if c.more { TABS + PAGE } else { 0.0 } + self.lines();
        let wide = if self.live.is_empty() { wide } else { 400.0 };
        (self.w.to, self.h.to) = match (over, &self.track) {
            _ if self.over.is_some() => (236.0, 72.0),
            (false, _) if self.carry.to > 0.0 => (236.0, 56.0),
            (false, _) if self.tell.to > 0.0 && self.loud.to == 0.0 => (320.0, 64.0),
            (true, Some(_)) => (400.0, stats + if c.clock || c.date || self.timer.is_some() || self.sound.mic_off { 206.0 } else { 176.0 }),
            (true, None) => (wide, stats + if self.timer.is_some() { 134.0 } else { 112.0 }),
            _ if self.loud.to > 0.0 => (if self.sound.about == About::Speakers { 232.0 } else { 172.0 }, 36.0),
            (false, Some(_)) if let Some((_, wide)) = &self.verse => ((wide.ceil() + 106.0 + sign + self.timer_room()).min(W - 12.0), 36.0),
            // The cover and the bars take 84 of it.
            (false, t) => {
                let words = match (c.clock, c.date) {
                    (true, true) => 146.0,
                    (true, false) => 62.0,
                    (false, true) => 92.0,
                    (false, false) => 0.0,
                };
                (words + sign + if t.is_some() { 96.0 } else { 36.0 } + self.timer_room(), 36.0)
            }
        };
    }

    /// What the timer, and what goes on, take at the right of the small pill.
    fn timer_room(&self) -> f32 {
        self.timer.as_ref().map_or(0.0, |t| 26.0 + 7.6 * t.len() as f32) + self.live_room()
    }

    fn live_room(&self) -> f32 {
        self.running().map_or(0.0, |i| 26.0 + 7.8 * i.short().len() as f32)
    }

    /// What the small pill says of all that goes on. A headset is only worth
    /// a word when it comes or runs low.
    fn running(&self) -> Option<&live::Item> {
        self.live.iter().find(|i| i.kind != live::Kind::Headset)
    }

    /// The height of what goes on, in the open one.
    fn lines(&self) -> f32 {
        self.live.len().min(LINES) as f32 * LINE
    }

    /// Where the first of them is.
    fn lines_at(&self) -> (f32, f32) {
        let (c, r) = (&self.config, self.pill());
        let below = if c.stats { STATS } else { 0.0 } + if c.more { TABS + PAGE } else { 0.0 };
        (r.left + 14.0, r.top + self.h.to - below - self.lines() - 4.0)
    }

    fn playing(&self) -> bool {
        self.track.as_ref().is_some_and(|t| t.playing)
    }

    fn frame(&mut self, seconds: f32) -> Result<()> {
        for s in [&mut self.w, &mut self.h, &mut self.shown, &mut self.open, &mut self.ring, &mut self.tell, &mut self.loud, &mut self.level, &mut self.carry] {
            s.step(seconds);
        }
        let bands = audio::bands();
        let live = self.playing() && self.config.bars;
        for (i, l) in self.levels.iter_mut().enumerate() {
            let part = &bands[[4, 12, 20, 29, 39][i]..][..8];
            let loud = part.iter().fold(0f32, |a, b| a.max(*b));
            let to = if live { ((loud - 0.25) * 1.5).clamp(0.0, 1.0) } else { 0.0 };
            *l += (to - *l) * (seconds * 18.0).min(1.0);
        }
        self.click();
        let Some(mut p) = self.paint.take() else { return Ok(()) };
        let done = self.draw(&mut p);
        self.paint = Some(p);
        done
    }

    /// The pill, in window units.
    fn pill(&self) -> D2D_RECT_F {
        let y = self.config.gap as f32 * self.shown.at - (self.h.at + 6.0) * (1.0 - self.shown.at);
        rect((W - self.w.at) / 2.0, y, self.w.at.max(1.0), self.h.at.max(1.0))
    }

    /// Files that are dragged to the top of the screen bring it out, and those
    /// above it open the shelf.
    fn carry(&mut self, quiet: bool, s: f32) {
        let at = platform::cursor().filter(|_| !quiet && shelf::on() && shelf::carried());
        let middle = (self.area.l + self.area.r) / 2;
        let near = at.filter(|(x, y)| ((x - middle).abs() as f32) < 320.0 * s && *y >= self.area.t && ((y - self.area.t) as f32) < 200.0 * s);
        self.carry.to = near.is_some() as u8 as f32;
        let r = self.pill();
        self.catch = self.shown.to > 0.0 && near.is_some_and(|(x, y)| {
            let (x, y) = ((x - middle) as f32 / s + W / 2.0, (y - self.area.t) as f32 / s);
            x > r.left && x < r.right && y < r.bottom
        });
        if self.catch {
            (self.tab, self.first) = (Tab::Shelf, 0);
        }
    }

    /// Something on the shelf goes with the mouse. This lasts until it is there.
    fn pull(&mut self, (x, y): (f32, f32)) {
        let press = self.presses().into_iter().find(|p| inside(p.1, x, y)).map(|p| p.0);
        let files = match press {
            Some(Press::File(f)) => vec![f],
            Some(Press::All(Whole::Drag)) => shelf::list(),
            _ => return,
        };
        if let Err(e) = shelf::drag(self.hwnd, files) {
            log::warn!("island: {e:#}");
        }
    }

    fn click(&mut self) {
        let (down, rolled, got) = MOUSE.with_borrow_mut(|m| {
            let down = if std::mem::take(&mut m.pulls) { m.down.take() } else { None };
            (down, std::mem::take(&mut m.rolled), std::mem::take(&mut m.got))
        });
        if got {
            (self.tab, self.first) = (Tab::Shelf, 0);
        }
        if self.tab == Tab::Shelf {
            let last = shelf::list().len().saturating_sub(FILES) as i32;
            self.first = (self.first as i32 - rolled).clamp(0, last) as usize;
        }
        if let Some(at) = down.filter(|_| self.open.to > 0.0) {
            return self.pull(at);
        }
        let Some((x, y)) = MOUSE.with_borrow_mut(|m| m.clicked.take()) else { return };
        if self.open.to > 0.0 && let Some((p, _)) = self.presses().into_iter().find(|p| inside(p.1, x, y)) {
            return self.press(p);
        }
        if self.track.is_none() || self.open.to == 0.0 {
            return;
        }
        let top = self.pill().top;
        for (b, dx) in BUTTONS {
            if (x - W / 2.0 - dx).abs() < 28.0 && (y - top - BUTTONS_Y).abs() < 24.0 {
                media::press(b);
                self.track = media::now();
            }
        }
    }

    fn press(&mut self, p: Press) {
        match p {
            Press::Tab(t) => self.tab = t,
            Press::Timer(minutes) => timer::start(Duration::from_secs(minutes * 60)),
            Press::Stop => timer::stop(),
            Press::Tick(i) => todo::tick(i),
            Press::Clear => todo::clear_done(),
            Press::Copy(id) => clips::take(&id, None),
            Press::File(f) => open(f.to_string_lossy().into()),
            Press::Off(f) => shelf::take_off(&[f]),
            Press::All(Whole::Drag) => {}
            Press::All(Whole::Copy) => {
                let files = shelf::list().iter().map(|f| f.to_string_lossy().into()).collect();
                crate::toast::say(match clips::put_files(files) {
                    Ok(()) => "Copied. Paste them with Ctrl+V".into(),
                    Err(e) => format!("Could not copy them: {e:#}"),
                });
            }
            Press::All(Whole::Phone) => phone::send(shelf::list()),
            Press::All(Whole::Clear) => shelf::clear(),
            Press::Live(n) => {
                let Some(what) = self.live.get(n).map(|i| i.open.clone()).filter(|o| !o.is_empty()) else { return };
                open(what);
            }
        }
    }

    /// Where the page below the tabs begins, from its left end and top.
    fn page(&self) -> (f32, f32) {
        let r = self.pill();
        let left = r.left + 20.0;
        (left, r.top + self.h.to - PAGE)
    }

    /// Everything in the lower half that can be clicked.
    fn presses(&self) -> Vec<(Press, D2D_RECT_F)> {
        let (x, y) = self.lines_at();
        let lines = self.live.iter().take(LINES).enumerate().filter(|(_, i)| !i.open.is_empty());
        let lines = lines.map(|(n, _)| (Press::Live(n), rect(x, y + n as f32 * LINE, self.w.to - 28.0, LINE)));
        if !self.config.more {
            return lines.collect();
        }
        let lines = lines.collect::<Vec<_>>();
        let (x, y) = self.page();
        let wide = self.w.to - 40.0;
        let each = wide / tabs().len() as f32;
        let mut all: Vec<_> = tabs().iter().enumerate().map(|(i, t)| (Press::Tab(t.0), rect(x + i as f32 * each, y - TABS + 4.0, each, 30.0))).collect();
        match self.tab {
            Tab::Today => {
                let n = CHIPS.len() + self.timer.is_some() as usize;
                let chip = (wide - 6.0 * (n - 1) as f32) / n as f32;
                let at = |i: usize| rect(x + i as f32 * (chip + 6.0), y + 74.0, chip, 32.0);
                all.extend(CHIPS.iter().enumerate().map(|(i, m)| (Press::Timer(*m), at(i))));
                if self.timer.is_some() {
                    all.push((Press::Stop, at(CHIPS.len())));
                }
            }
            Tab::Tasks => {
                let tasks = todo::list();
                all.extend((0..tasks.len().min(ROWS)).map(|i| (Press::Tick(i), rect(x, y + i as f32 * ROW, wide, ROW))));
                // Over the last row, which then says how many more there are.
                if tasks.iter().any(|t| t.done) {
                    all.insert(0, (Press::Clear, rect(x + wide - 84.0, y + PAGE - 38.0, 84.0, 26.0)));
                }
            }
            Tab::Copied => all.extend(clips::list("").into_iter().take(ROWS).enumerate().map(|(i, c)| (Press::Copy(c.1), rect(x, y + i as f32 * ROW, wide, ROW)))),
            Tab::Shelf => {
                let files = shelf::list();
                for (i, f) in files.iter().skip(self.first).take(FILES).enumerate() {
                    let r = rect(x + i as f32 * FILE, y, FILE, 78.0);
                    all.push((Press::Off(f.clone()), rect(r.right - 21.0, r.top + 1.0, 20.0, 20.0)));
                    all.push((Press::File(f.clone()), r));
                }
                if !files.is_empty() {
                    let chip = (wide - 18.0) / 4.0;
                    all.extend([Whole::Drag, Whole::Copy, Whole::Phone, Whole::Clear].into_iter().enumerate().map(|(i, w)| (Press::All(w), rect(x + i as f32 * (chip + 6.0), y + 82.0, chip, 28.0))));
                }
            }
        }
        all.extend(lines);
        all
    }

    fn lower(&self, p: &Paint, alpha: f32) -> Result<()> {
        let skin = skin();
        let mouse = MOUSE.with_borrow(|m| m.at);
        let (ink, dim) = (faded(skin.ink(0.95), alpha), faded(skin.ink(0.6), alpha));
        let (x, y) = self.page();
        let wide = self.w.to - 40.0;
        let presses = self.presses();
        let over = presses.iter().find(|q| inside(q.1, mouse.0, mouse.1)).map(|q| q.0.clone());
        let tasks = if self.tab == Tab::Tasks { todo::list() } else { Vec::new() };
        for (press, r) in presses {
            let on = over.as_ref() == Some(&press);
            let high = r.bottom - r.top;
            match press {
                Press::Tab(t) => {
                    let (_, sign, name) = ALL_TABS[ALL_TABS.iter().position(|a| a.0 == t).unwrap_or(0)];
                    let mine = self.tab == t;
                    if mine || on {
                        p.pill(rect(r.left + 2.0, r.top, r.right - r.left - 4.0, high), 15.0, faded(skin.mark(if mine { 0.13 } else { 0.07 }), alpha))?;
                    }
                    let c = if mine { ink } else { dim };
                    let half = (r.left + r.right) / 2.0;
                    let text = p.line_width(name, 12.5, 600)?;
                    p.glyph(sign, 12.0, rect(half - text / 2.0 - 22.0, r.top, 18.0, high), c)?;
                    p.line(name, 12.5, 600, Align::Left, rect(half - text / 2.0 + 2.0, r.top, text + 8.0, high), c)?;
                }
                Press::Timer(_) | Press::Stop => {
                    p.pill(r, 16.0, faded(skin.mark(if on { 0.16 } else { 0.09 }), alpha))?;
                    let text = match press {
                        Press::Timer(60) => "1 hour".into(),
                        Press::Timer(m) => format!("{m} min"),
                        _ => "Stop".into(),
                    };
                    p.line(&text, 12.5, 600, Align::Center, r, if press == Press::Stop { faded(skin.bad, alpha) } else { ink })?;
                }
                Press::Tick(i) => {
                    if on {
                        p.pill(r, 9.0, faded(skin.mark(0.08), alpha))?;
                    }
                    let Some(t) = tasks.get(i) else { continue };
                    let round = rect(r.left + 6.0, r.top + 6.0, 16.0, 16.0);
                    if t.done {
                        p.pill(round, 8.0, faded(skin.accent, alpha))?;
                        p.glyph('\u{E73E}', 9.0, round, faded(skin.on(skin.accent), alpha))?;
                    } else {
                        p.outline(round, 8.0, 1.5, dim)?;
                    }
                    p.line(&t.text, 13.0, 400, Align::Left, rect(r.left + 32.0, r.top, wide - 40.0, ROW), if t.done { dim } else { ink })?;
                }
                Press::Clear => {
                    p.pill(r, 13.0, faded(skin.raised, alpha))?;
                    p.pill(r, 13.0, faded(skin.mark(if on { 0.16 } else { 0.09 }), alpha))?;
                    p.line("Clear done", 11.5, 600, Align::Center, r, ink)?;
                }
                Press::Live(_) => {}
                // With the file, which comes after it.
                Press::Off(_) => {}
                Press::File(f) => {
                    let cross = Press::Off(f.clone());
                    let off = over.as_ref() == Some(&cross);
                    if on || off {
                        p.pill(r, 10.0, faded(skin.mark(0.08), alpha))?;
                    }
                    let middle = (r.left + r.right) / 2.0;
                    if let Some(i) = shelf::picture(&f) {
                        // As large as fits, in its own shape.
                        let k = 42.0 / i.w.max(i.h) as f32;
                        let (w, h) = (i.w as f32 * k, i.h as f32 * k);
                        p.show(&p.bitmap(&i.px, i.w, i.h)?, rect(middle - w / 2.0, r.top + 29.0 - h / 2.0, w, h), alpha);
                    }
                    let name = f.file_name().unwrap_or(f.as_os_str()).to_string_lossy();
                    p.line(&name, 11.0, 400, Align::Center, rect(r.left + 3.0, r.top + 55.0, FILE - 6.0, 18.0), ink)?;
                    if on || off {
                        let c = rect(r.right - 21.0, r.top + 1.0, 20.0, 20.0);
                        p.pill(c, 10.0, faded(skin.raised, alpha))?;
                        p.glyph('\u{E711}', 8.0, c, if off { faded(skin.bad, alpha) } else { ink })?;
                    }
                }
                Press::All(w) => {
                    p.pill(r, 14.0, faded(skin.mark(if on { 0.16 } else { 0.09 }), alpha))?;
                    let n = shelf::list().len();
                    let text = match w {
                        Whole::Drag if n == 1 => "Drag it".into(),
                        Whole::Drag => format!("Drag all {n}"),
                        Whole::Copy => "Copy".into(),
                        Whole::Phone => "To phone".into(),
                        Whole::Clear => "Clear".into(),
                    };
                    p.line(&text, 12.0, 600, Align::Center, r, ink)?;
                }
                Press::Copy(id) => {
                    if on {
                        p.pill(r, 9.0, faded(skin.mark(0.08), alpha))?;
                    }
                    let Some((sign, ago, _)) = clips::about(&id) else { continue };
                    let name = clips::list("").into_iter().find(|c| c.1 == id).map(|c| c.0).unwrap_or_default();
                    p.glyph(sign, 13.0, rect(r.left + 4.0, r.top, 20.0, ROW), dim)?;
                    p.line(&name, 13.0, 400, Align::Left, rect(r.left + 32.0, r.top, wide - 100.0, ROW), ink)?;
                    p.line(if on { "Copy" } else { &ago }, 11.5, 400, Align::Right, rect(r.right - 62.0, r.top, 56.0, ROW), dim)?;
                }
            }
        }
        let empty = |a: &str, b: &str| -> Result<()> {
            p.line(a, 13.0, 600, Align::Center, rect(x, y + 26.0, wide, 20.0), ink)?;
            p.line(b, 12.0, 400, Align::Center, rect(x, y + 48.0, wide, 20.0), dim)
        };
        match self.tab {
            Tab::Today => {
                // This week, Monday first.
                let t = unsafe { GetLocalTime() };
                let today = (t.wDayOfWeek as i32 + 6) % 7;
                let each = wide / 7.0;
                for i in 0..7 {
                    let r = rect(x + i as f32 * each, y + 4.0, each, 58.0);
                    let mine = i == today;
                    let round = rect((r.left + r.right) / 2.0 - 16.0, r.top + 22.0, 32.0, 32.0);
                    if mine {
                        p.pill(round, 16.0, faded(skin.accent, alpha))?;
                    }
                    p.line(&DAYS[(i as usize + 1) % 7][..3], 11.0, 400, Align::Center, rect(r.left, r.top, each, 18.0), dim)?;
                    let day = near_day(t.wYear, t.wMonth, t.wDay, i - today);
                    p.line(&day.to_string(), 13.0, 600, Align::Center, round, if mine { faded(skin.on(skin.accent), alpha) } else { ink })?;
                }
            }
            Tab::Tasks if tasks.is_empty() => empty("Nothing to do", "Type todo and a few words in the Start menu")?,
            Tab::Tasks if tasks.len() > ROWS => p.line(&format!("{} more", tasks.len() - ROWS), 11.0, 400, Align::Left, rect(x + 6.0, y + PAGE - 12.0 - 2.0, 80.0, 14.0), dim)?,
            Tab::Copied if !clips::on() => empty("Clipboard history is off", "Turn it on in the settings under Clipboard")?,
            Tab::Copied if clips::list("").is_empty() => empty("Nothing copied yet", "Copy something, then click it here to use it again")?,
            Tab::Shelf if self.catch => {
                let r = rect(x, y + 2.0, wide, PAGE - 14.0);
                p.pill(r, 14.0, faded(skin.raised, alpha))?;
                p.outline(r, 14.0, 1.5, faded(skin.accent, alpha))?;
                empty("Let go to keep it here", "Drag it out again where you need it")?
            }
            Tab::Shelf if shelf::list().is_empty() => empty("Nothing on the shelf", "Drag files to the top of the screen and drop them here")?,
            _ => {}
        }
        Ok(())
    }

    fn draw(&mut self, p: &mut Paint) -> Result<()> {
        p.load_cover(self.track.as_ref())?;
        let r = self.pill();
        p.frame(|| self.contents(p, r))?;
        // Clicks beside the pill belong to whatever is below. The part above
        // it, up to the screen's edge, counts as the pill.
        let s = p.scale;
        let region = if self.shown.at < 0.02 && self.shown.to == 0.0 {
            (0, 0, 0, 0)
        } else {
            let pad = 2.0;
            (((r.left - pad) * s) as i32, 0, ((r.right + pad) * s) as i32, ((r.bottom + pad) * s) as i32)
        };
        if region != self.region {
            self.region = region;
            unsafe { SetWindowRgn(self.hwnd, Some(CreateRectRgn(region.0, region.1, region.2, region.3)), false) };
        }
        Ok(())
    }

    fn contents(&self, p: &Paint, r: D2D_RECT_F) -> Result<()> {
        let c = &self.config;
        let (x, y, w, h) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
        let radius = (h / 2.0).min(18.0 + 20.0 * self.open.at.clamp(0.0, 1.2));
        let skin = skin();
        let ink = skin.text;
        p.pill(r, radius, faded(skin.base, skin.pill(c.shade.clamp(40, 100) as f32 / 100.0)))?;
        unsafe {
            let edge = D2D1_ROUNDED_RECT {
                rect: rect(x + 0.5, y + 0.5, w - 1.0, h - 1.0), radiusX: radius - 0.5, radiusY: radius - 0.5,
            };
            p.dc.DrawRoundedRectangle(&edge, &p.brush(skin.mark(0.1))?, 1.0, None);
            // Nothing sticks out while the pill changes size.
            p.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let small = (1.0 - self.open.at.max(self.ring.at).max(self.tell.at).max(self.carry.at) * 2.5).min(1.0);
        let carry = (self.carry.at - self.open.at.max(self.ring.at) * 2.0).min(1.0);
        if carry > 0.0 {
            p.glyph('\u{E7B8}', 20.0, rect(x + 22.0, y, 24.0, h), faded(skin.accent, carry))?;
            p.line("Drop it here for later", 14.0, 600, Align::Left, rect(x + 58.0, y, w - 70.0, h), faded(ink, carry))?;
        }
        let loud = small.min((self.loud.at - 0.35) / 0.65);
        let small = small.min(1.0 - self.loud.at * 2.5);
        if loud > 0.0 {
            self.loudness(p, r, loud)?;
        }
        let large = (self.open.at - 0.35) / 0.65;
        let time = clock_text(self.minute.0, self.minute.1, c.hours24);
        let today = unsafe { GetLocalTime() };
        let (day, month) = (DAYS[today.wDayOfWeek as usize % 7], MONTHS[(today.wMonth as usize + 11) % 12]);
        let dim = if skin.own { skin.ink(0.68) } else { D2D1_COLOR_F { r: 0.68, g: 0.68, b: 0.7, a: 1.0 } };
        let bars = p.cover.as_ref().map_or(ink, |c| skin.seen(c.2));
        let rings = (self.ring.at - 0.35) / 0.65;
        if rings > 0.0 {
            // While it fades it no longer knows how long that was.
            let long = self.over.map_or(String::new(), |d| timer::say(d));
            p.glyph('\u{EA8F}', 22.0, rect(x + 20.0, y, 28.0, h), faded(ink, rings))?;
            p.text("Time is up", 16.0, true, Align::Left, rect(x + 62.0, y + h / 2.0 - 22.0, w - 76.0, 24.0), faded(ink, rings))?;
            p.text(&long, 13.0, false, Align::Left, rect(x + 62.0, y + h / 2.0 + 1.0, w - 76.0, 20.0), faded(dim, rings))?;
        }
        let tells = (self.tell.at - 0.35) / 0.65 * (1.0 - self.open.at.max(self.ring.at).clamp(0.0, 1.0));
        if tells > 0.0 && let Some(n) = &self.news {
            self.sign(p, n.kind, 20.0, rect(x + 18.0, y, 28.0, h), faded(ink, tells), tells)?;
            let room = w - 76.0 - if n.part.is_some() { 40.0 } else { 0.0 };
            p.line(&n.title, 14.5, 600, Align::Left, rect(x + 58.0, y + h / 2.0 - 21.0, room, 22.0), faded(ink, tells))?;
            p.line(&n.about, 12.5, 400, Align::Left, rect(x + 58.0, y + h / 2.0 + 1.0, room, 18.0), faded(dim, tells))?;
            if let Some(part) = n.part {
                self.circle(p, x + w - 34.0, y + h / 2.0, 13.0, part, if n.kind == live::Kind::Headset && part <= 0.2 { skin.bad } else { ink }, tells)?;
                if part >= 1.0 {
                    p.glyph('\u{E73E}', 11.0, rect(x + w - 47.0, y + h / 2.0 - 13.0, 26.0, 26.0), faded(ink, tells))?;
                }
            }
        }
        if small > 0.0 {
            // The timer has the right end for itself.
            let room = self.timer_room();
            let w = w - room;
            if let Some(t) = &self.timer {
                p.glyph('\u{E916}', 13.0, rect(x + w - 5.0, y, 16.0, 36.0), faded(dim, small))?;
                p.text(t, 14.0, true, Align::Left, rect(x + w + 16.0, y, room, 36.0), faded(ink, small))?;
            }
            if let Some(i) = self.running() {
                let x = x + w + room - self.live_room();
                let box_ = rect(x - 6.0, y, 18.0, 36.0);
                match i.part {
                    Some(part) => self.circle(p, x + 3.0, y + 18.0, 6.5, part, ink, small)?,
                    None => self.sign(p, i.kind, 13.0, box_, faded(dim, small), small)?,
                }
                p.text(&i.short(), 14.0, true, Align::Left, rect(x + 16.0, y, self.live_room(), 36.0), faded(ink, small))?;
            }
            let date = format!("{} {} {}", &day[..3], today.wDay, &month[..3]);
            // Time on the left and date on the right, between cover and bars.
            let (mut from, mut to) = (x + 18.0, x + w - 18.0);
            if self.track.is_some() {
                p.draw_cover(x + 7.0, y + 6.0, 24.0, 7.0, small, ink)?;
                p.bars(x + w - 37.0, y + 18.0, &self.levels, 18.0, faded(bars, small))?;
                (from, to) = (x + 43.0, x + w - 49.0);
            }
            if self.sound.mic_off {
                to -= 24.0;
                p.glyph(MIC_OFF, 14.0, rect(to + 6.0, y, 20.0, 36.0), faded(ink, 0.8 * small))?;
            }
            let r = rect(from, y, (to - from).max(1.0), 36.0);
            let (time_at, date_at) = if c.clock && c.date { (Align::Left, Align::Right) } else { (Align::Center, Align::Center) };
            let verse = self.verse.as_ref().filter(|_| self.track.is_some());
            if let Some((line, _)) = verse {
                p.line(line, 13.0, 600, Align::Center, r, faded(ink, small))?;
            }
            if c.clock && verse.is_none() {
                p.text(&time, 14.0, true, time_at, r, faded(ink, small))?;
            }
            if c.date && verse.is_none() {
                p.text(&date, 13.0, false, date_at, r, faded(dim, small))?;
            }
        }
        if large > 0.0 {
            let white = faded(ink, large);
            let dim = faded(dim, large);
            if let Some(t) = &self.track {
                p.draw_cover(x + 20.0, y + 18.0, 60.0, 14.0, large, ink)?;
                p.text(&t.title, 15.0, true, Align::Left, rect(x + 94.0, y + 24.0, w - 160.0, 24.0), white)?;
                p.text(&t.artist, 13.0, false, Align::Left, rect(x + 94.0, y + 47.0, w - 160.0, 22.0), dim)?;
                p.bars(x + w - 44.0, y + 48.0, &self.levels, 26.0, faded(bars, large))?;
                if t.length > 0.0 {
                    let at = t.at();
                    let line = w - 136.0;
                    p.text(&length_text(at), 11.0, false, Align::Left, rect(x + 22.0, y + 92.0, 46.0, 16.0), dim)?;
                    p.text(&length_text(t.length), 11.0, false, Align::Right, rect(x + w - 68.0, y + 92.0, 46.0, 16.0), dim)?;
                    p.pill(rect(x + 68.0, y + 98.0, line, 4.0), 2.0, faded(ink, 0.2 * large))?;
                    let done = (line * (at / t.length) as f32).max(4.0);
                    p.pill(rect(x + 68.0, y + 98.0, done, 4.0), 2.0, white)?;
                }
                let mouse = MOUSE.with_borrow(|m| m.at);
                for (b, dx) in BUTTONS {
                    let (bx, by) = (x + w / 2.0 + dx, y + BUTTONS_Y);
                    if (mouse.0 - bx).abs() < 28.0 && (mouse.1 - by).abs() < 24.0 {
                        p.pill(rect(bx - 24.0, by - 20.0, 48.0, 40.0), 20.0, faded(ink, 0.12 * large))?;
                    }
                    match b {
                        Button::Toggle if t.playing => {
                            p.pill(rect(bx - 8.0, by - 10.0, 5.5, 20.0), 2.0, white)?;
                            p.pill(rect(bx + 2.5, by - 10.0, 5.5, 20.0), 2.0, white)?;
                        }
                        Button::Toggle => p.arrow(bx + 1.5, by, 15.0, white)?,
                        _ => {
                            let way = dx.signum();
                            p.arrow(bx - 5.0 * way, by, 9.0 * way, white)?;
                            p.arrow(bx + 6.0 * way, by, 9.0 * way, white)?;
                        }
                    }
                }
                let date = format!("{day}, {} {month}", today.wDay);
                let line = match (c.clock, c.date) {
                    (true, true) => format!("{time}   {date}"),
                    (true, false) => time,
                    (false, true) => date,
                    (false, false) => String::new(),
                };
                let line = self.timer.as_ref().map_or(line.clone(), |t| format!("{line}   {t} left").trim().into());
                p.text(&line, 13.0, false, Align::Center, rect(x + 20.0, y + 172.0, w - 40.0, 20.0), dim)?;
                if self.sound.mic_off {
                    p.glyph(MIC_OFF, 14.0, rect(x + 20.0, y + 172.0, 20.0, 20.0), faded(ink, 0.8 * large))?;
                }
            } else {
                p.text(&time, 44.0, true, Align::Center, rect(x, y + 14.0, w, 54.0), white)?;
                let date = format!("{day}, {} {month}", today.wDay);
                p.text(&date, 14.0, false, Align::Center, rect(x, y + 70.0, w, 22.0), dim)?;
                if let Some(t) = &self.timer {
                    p.text(&format!("{t} left"), 14.0, true, Align::Center, rect(x, y + 94.0, w, 22.0), white)?;
                }
                if self.sound.mic_off {
                    p.glyph(MIC_OFF, 15.0, rect(x + 20.0, y + 70.0, 20.0, 22.0), faded(ink, 0.8 * large))?;
                }
            }
            self.going_on(p, large.min(1.0))?;
            if c.stats {
                let below = if c.more { TABS + PAGE } else { 0.0 };
                self.stats(p, x, y + self.h.to - below - STATS - 2.0, w, large)?;
            }
            if c.more {
                self.lower(p, large.min(1.0))?;
            }
        }
        unsafe { p.dc.PopAxisAlignedClip() };
        Ok(())
    }

    fn sign(&self, p: &Paint, kind: live::Kind, size: f32, r: D2D_RECT_F, c: D2D1_COLOR_F, alpha: f32) -> Result<()> {
        let sign = match kind {
            live::Kind::Call => '\u{E717}',
            live::Kind::Download => '\u{E896}',
            live::Kind::Headset => '\u{E7F6}',
            live::Kind::Work => '\u{E895}',
            live::Kind::Net => '\u{F384}',
            live::Kind::Recording => {
                let d = size * 0.72;
                let round = rect((r.left + r.right - d) / 2.0, (r.top + r.bottom - d) / 2.0, d, d);
                return p.pill(round, d / 2.0, faded(skin().bad, alpha));
            }
        };
        p.glyph(sign, size, r, c)
    }

    /// A ring that closes as something gets done.
    #[allow(clippy::too_many_arguments)]
    fn circle(&self, p: &Paint, x: f32, y: f32, radius: f32, part: f32, c: D2D1_COLOR_F, alpha: f32) -> Result<()> {
        let thick = (radius / 4.5).max(2.0);
        p.outline(rect(x - radius, y - radius, radius * 2.0, radius * 2.0), radius, thick, faded(c, 0.22 * alpha))?;
        let part = part.clamp(0.0, 1.0);
        if part <= 0.0 {
            return Ok(());
        }
        // It begins at the top. A whole one would end where it began, and be none.
        let turn = part.min(0.9995) * std::f32::consts::TAU;
        let r = radius - thick / 2.0;
        unsafe {
            let shape = p.dc.GetFactory()?.CreatePathGeometry()?;
            let sink = shape.Open()?;
            sink.BeginFigure(Vector2 { X: x, Y: y - r }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: Vector2 { X: x + r * turn.sin(), Y: y - r * turn.cos() },
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if part > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            p.dc.DrawGeometry(&shape, &p.brush(faded(c, alpha))?, thick, None);
        }
        Ok(())
    }

    /// Downloads and the like, each in a line of the open one.
    fn going_on(&self, p: &Paint, alpha: f32) -> Result<()> {
        let skin = skin();
        let mouse = MOUSE.with_borrow(|m| m.at);
        let (x, y) = self.lines_at();
        let wide = self.w.to - 28.0;
        let (ink, dim) = (faded(skin.ink(0.95), alpha), faded(skin.ink(0.6), alpha));
        for (n, i) in self.live.iter().take(LINES).enumerate() {
            let r = rect(x, y + n as f32 * LINE, wide, LINE);
            if !i.open.is_empty() && inside(r, mouse.0, mouse.1) {
                p.pill(r, 11.0, faded(skin.mark(0.08), alpha))?;
            }
            self.sign(p, i.kind, 15.0, rect(r.left + 8.0, r.top, 24.0, LINE), ink, alpha)?;
            let about = p.line_width(&i.about, 12.5, 400)?.ceil() + 2.0;
            let end = r.right - 10.0 - if i.part.is_some() { 26.0 } else { 0.0 };
            p.line(&i.about, 12.5, 400, Align::Right, rect(end - about, r.top, about, LINE), dim)?;
            p.line(&i.name, 13.0, 600, Align::Left, rect(r.left + 42.0, r.top, (end - about - 12.0 - r.left - 42.0).max(1.0), LINE), ink)?;
            if let Some(part) = i.part {
                let low = i.kind == live::Kind::Headset && part <= 0.2;
                self.circle(p, r.right - 17.0, r.top + LINE / 2.0, 7.5, part, if low { skin.bad } else { skin.text }, alpha)?;
            }
        }
        Ok(())
    }

    /// The small pill while the volume changes, or the microphone did.
    fn loudness(&self, p: &Paint, r: D2D_RECT_F, alpha: f32) -> Result<()> {
        let (x, y, w) = (r.left, r.top, r.right - r.left);
        let ink = skin().text;
        let white = faded(ink, alpha);
        let s = &self.sound;
        if s.about != About::Speakers {
            let (sign, text) = match (s.about, s.mic_off) {
                (About::NoMic, _) => (MIC, "No microphone"),
                (_, true) => (MIC_OFF, "Microphone off"),
                _ => (MIC, "Microphone on"),
            };
            p.glyph(sign, 15.0, rect(x + 12.0, y, 24.0, 36.0), white)?;
            return p.text(text, 13.0, true, Align::Center, rect(x + 32.0, y, w - 44.0, 36.0), white);
        }
        let quiet = s.quiet || s.level == 0;
        let sign = match s.level {
            _ if quiet => '\u{E74F}',
            1..=33 => '\u{E993}',
            34..=66 => '\u{E994}',
            _ => '\u{E995}',
        };
        p.glyph(sign, 15.0, rect(x + 13.0, y, 24.0, 36.0), white)?;
        let line = rect(x + 46.0, y + 15.5, w - 98.0, 5.0);
        p.pill(line, 2.5, faded(ink, 0.2 * alpha))?;
        let done = (line.right - line.left) * self.level.at.clamp(0.0, 1.0);
        if done > 1.0 {
            p.pill(D2D_RECT_F { right: line.left + done.max(5.0), ..line }, 2.5, white)?;
        }
        let text = if s.quiet { "Off".to_string() } else { s.level.to_string() };
        p.text(&text, 13.0, true, Align::Right, rect(x + w - 50.0, y, 32.0, 36.0), white)
    }

    fn stats(&self, p: &Paint, x: f32, y: f32, w: f32, alpha: f32) -> Result<()> {
        let skin = skin();
        let cells = sensors::cells(self.reading.as_ref());
        let wide = (w - 40.0) / cells.len() as f32;
        for (i, (name, value)) in cells.iter().enumerate() {
            let left = x + 20.0 + i as f32 * wide;
            p.line(name, 11.0, 400, Align::Center, rect(left, y, wide, 16.0), faded(skin.ink(0.55), alpha))?;
            p.line(value, 13.0, 600, Align::Center, rect(left, y + 17.0, wide, 20.0), faded(skin.ink(0.95), alpha))?;
        }
        Ok(())
    }
}

fn open(what: String) {
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if let Err(e) = crate::apps::open(&what, "") {
            log::warn!("island: {e:#}");
        }
    });
}

/// The tabs that are on.
fn tabs() -> &'static [(Tab, char, &'static str)] {
    if shelf::on() { &ALL_TABS } else { &ALL_TABS[..3] }
}

fn skin() -> theme::Skin {
    theme::skin(D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let instance = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperIsland");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class, &HSTRING::from("RustPaper island"), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance), None,
        )?;
        WINDOW.store(hwnd.0 as isize, SeqCst);
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let mut i = Island {
            hwnd,
            paint: None,
            area: Rect::default(),
            config: config(),
            w: Spring::new(92.0),
            h: Spring::new(36.0),
            shown: Spring::new(0.0),
            open: Spring::new(0.0),
            timer: None,
            over: None,
            ring: Spring::new(0.0),
            levels: [0.0; 5],
            loud: Spring::new(0.0),
            level: Spring::new(0.0),
            loud_at: None,
            // What happened before is no news.
            sound: volume::now(),
            reading: None,
            track: None,
            peek: None, verse: None,
            minute: (99, 99),
            dyed: 0,
            around: None,
            game: false,
            free: false,
            at_edge: 0,
            region: Default::default(),
            tab: Tab::default(),
            live: Vec::new(), news: None, tell: Spring::new(0.0),
            carry: Spring::new(0.0), catch: false, first: 0,
        };
        shelf::accept(hwnd);
        let (mut look_at, mut last) = (Instant::now(), Instant::now());
        let mut visible = false;
        loop {
            let mut msg = MSG::default();
            let mut touched = false;
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                touched |= (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&msg.message) || msg.message == WM_MOUSELEAVE;
                DispatchMessageW(&msg);
            }
            if Instant::now() >= look_at || volume::now() != i.sound {
                let old = i.config.clone();
                match i.look() {
                    Ok(changed) => touched |= changed || old != i.config,
                    Err(e) => {
                        // The graphics driver may be restarting.
                        log::warn!("island: {e:#}");
                        i.paint = None;
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
                look_at = Instant::now() + if i.carry.to > 0.0 { LOOK / 8 } else { LOOK };
            }
            i.aim();
            let moving = ![i.w, i.h, i.shown, i.open, i.ring, i.tell, i.loud, i.level, i.carry].iter().all(Spring::still);
            let in_sight = i.shown.at > 0.0 || i.shown.to > 0.0;
            if in_sight != visible {
                visible = in_sight;
                let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                if visible {
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    touched = true;
                } else {
                    MOUSE.with_borrow_mut(|m| m.over = false);
                }
            }
            let dancing = visible && i.playing() && i.config.bars;
            audio::listen(audio::ISLAND, dancing);
            let settling = i.levels.iter().any(|l| *l > 0.01);
            let counting = visible && i.open.to > 0.0 && i.playing();
            let draw = visible && (moving || touched || dancing || settling || counting);
            if draw {
                let now = Instant::now();
                let step = now.duration_since(last).as_secs_f32().min(0.05);
                last = now;
                if let Err(e) = i.frame(step) {
                    log::warn!("island: {e:#}");
                    i.paint = None;
                }
            } else {
                last = Instant::now();
            }
            // Full speed only while it changes shape; the bars need less.
            let wait = if moving && visible {
                Duration::from_millis(1)
            } else if draw && (dancing || settling) {
                Duration::from_millis(30)
            } else {
                look_at.saturating_duration_since(Instant::now())
            };
            // Switched off it sleeps until `begin`.
            let off = !config().on && !i.config.on && !visible && timer::over().is_none();
            MsgWaitForMultipleObjectsEx(None, if off { u32::MAX } else { wait.as_millis() as u32 }, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let point = || {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            let k = W / r.right.max(1) as f32;
            ((lp.0 & 0xffff) as i16 as f32 * k, (lp.0 >> 16 & 0xffff) as i16 as f32 * k)
        };
        match msg {
            WM_MOUSEMOVE => MOUSE.with_borrow_mut(|m| {
                m.at = point();
                if wp.0 & 1 != 0 && m.down.is_some_and(|d| (d.0 - m.at.0).abs().max((d.1 - m.at.1).abs()) > 5.0) {
                    m.pulls = true;
                }
                if !m.over {
                    m.over = true;
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
                    });
                }
            }),
            WM_MOUSELEAVE => MOUSE.with_borrow_mut(|m| *m = Mouse { at: (-99.0, -99.0), ..Default::default() }),
            WM_LBUTTONDOWN => MOUSE.with_borrow_mut(|m| m.down = Some(point())),
            WM_LBUTTONUP => MOUSE.with_borrow_mut(|m| (m.clicked, m.down) = (Some(point()), None)),
            WM_MOUSEWHEEL => MOUSE.with_borrow_mut(|m| m.rolled += if (wp.0 >> 16) as i16 > 0 { 1 } else { -1 }),
            WM_DROPFILES => {
                let files = shelf::dropped(wp);
                log::info!("island: {} files for the shelf", files.len());
                shelf::add(files);
                MOUSE.with_borrow_mut(|m| m.got = true);
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_read_well() {
        assert_eq!(clock_text(0, 5, false), "12:05");
        assert_eq!(clock_text(13, 0, false), "1:00");
        assert_eq!(clock_text(13, 0, true), "13:00");
        assert_eq!([near_day(2026, 12, 29, 3), near_day(2026, 12, 29, -1), near_day(2027, 1, 1, -3), near_day(2028, 3, 1, -1), near_day(2027, 3, 2, -2)], [1, 28, 29, 29, 28]);
        assert_eq!((length_text(65.9), length_text(3725.0)), ("1:05".into(), "1:02:05".into()));
    }

    /// Saves how the timer looks into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_the_timer() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, w!("STATIC"), None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let k = 2.0;
            let song = Track { title: "A song".into(), artist: "Somebody".into(), playing: true, position: 50.0, length: 200.0, seen: Instant::now(), cover_id: 0, cover: None };
            for (name, sung, date, timer, over, open) in [
                ("clock", false, false, Some("4:31"), false, false), ("date", false, true, Some("1:04:31"), false, false), ("song", true, true, Some("14:31"), false, false),
                ("open", false, true, Some("4:31"), false, true), ("open_song", true, true, Some("4:31"), false, true), ("over", true, true, None, true, false), ("none", true, true, None, false, false),
            ] {
                let mut i = Island {
                    hwnd,
                    paint: None,
                    area: Rect::default(),
                    config: config::Island { on: true, clock: true, date, ..Default::default() },
                    w: Spring::new(92.0),
                    h: Spring::new(36.0),
                    shown: Spring::new(1.0),
                    open: Spring::new(0.0),
                    timer: timer.map(Into::into),
                    over: over.then_some(Duration::from_secs(5400)),
                    ring: Spring::new(0.0),
                    levels: [0.5; 5],
                    track: sung.then(|| song.clone()),
                    peek: None, verse: None,
                    minute: (13, 45),
                    dyed: 0,
                    loud: Spring::new(0.0),
                    level: Spring::new(0.0),
                    loud_at: None,
                    sound: volume::now(),
                    reading: None,
                    around: None,
                    game: false,
                    free: true,
                    at_edge: 0,
                    region: Default::default(),
                    tab: Tab::default(),
            live: Vec::new(), news: None, tell: Spring::new(0.0), carry: Spring::new(0.0), catch: false, first: 0,
                };
                MOUSE.with_borrow_mut(|m| m.over = open);
                i.shown.to = 1.0;
                i.aim();
                for s in [&mut i.w, &mut i.h, &mut i.open, &mut i.ring] {
                    *s = Spring::new(s.to);
                }
                let mut p = Paint { canvas: Canvas::new(hwnd, ((W * k) as u32, (H * k) as u32), k).unwrap(), cover: None };
                i.draw(&mut p).unwrap();
                p.snapshot().unwrap().save(dir.join(format!("island_{name}.png"))).unwrap();
            }
        }
    }

    /// Files `live_*.png` into `RP_SHOTS`. Opens no window.
    #[test]
    #[ignore]
    fn picture_of_what_goes_on() {
        theme::wear();
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let d3d = crate::paint::device().unwrap();
        let item = |kind, name: &str, about: &str, part, open: &str| live::Item { kind, name: name.into(), about: about.into(), part, open: open.into() };
        let all = vec![
            item(live::Kind::Call, "In a call on Discord", "12:31", None, "a"), item(live::Kind::Download, "A game with quite a long name that goes on", "34% of 61.2 GB", Some(0.34), "a"),
            item(live::Kind::Headset, "EDIFIER W820NB", "20%", Some(0.2), ""),
        ];
        let news = |kind, title: &str, about: &str, part| live::News { kind, title: title.into(), about: about.into(), part, at: Instant::now() };
        let song = Track { title: "A song".into(), artist: "Somebody".into(), playing: true, position: 50.0, length: 200.0, seen: Instant::now(), cover_id: 0, cover: None };
        let call = all[..1].to_vec();
        for (name, live, news, song, open, more) in [
            ("call", call.clone(), None, None, false, true), ("load", all[1..].to_vec(), None, Some(song.clone()), false, true),
            ("recording", vec![item(live::Kind::Recording, "Recording with OBS", "1:04:31", None, "")], None, None, false, true),
            ("done", Vec::new(), Some(news(live::Kind::Download, "holiday pictures.zip", "Downloaded", Some(1.0))), None, false, true),
            ("headset", call, Some(news(live::Kind::Headset, "EDIFIER W820NB", "Connected, 80%", Some(0.8))), None, false, true),
            ("open", all.clone(), None, None, true, true), ("open_song", all.clone(), None, Some(song), true, true), ("open_short", all, None, None, true, false),
        ] {
            let mut i = Island {
                hwnd: HWND::default(), paint: None, area: Rect::default(),
                config: config::Island { on: true, more, stats: more, ..Default::default() },
                w: Spring::new(92.0), h: Spring::new(36.0), shown: Spring::new(1.0), open: Spring::new(0.0),
                timer: None, over: None, ring: Spring::new(0.0), levels: [0.5; 5], track: song, peek: None, verse: None,
                minute: (13, 45), dyed: 0, loud: Spring::new(0.0), level: Spring::new(0.0), loud_at: None,
                sound: Sound { level: 40, quiet: false, mic_off: false, news: 0, about: About::Speakers },
                reading: None, around: None, game: false, free: true, at_edge: 0, region: Default::default(), tab: Tab::Today,
                tell: Spring::new(news.is_some() as u8 as f32), live, news, carry: Spring::new(0.0), catch: false, first: 0,
            };
            MOUSE.with_borrow_mut(|m| m.over = open);
            i.shown.to = 1.0;
            i.aim();
            for s in [&mut i.w, &mut i.h, &mut i.open, &mut i.ring, &mut i.tell] {
                *s = Spring::new(s.to);
            }
            let p = Paint { canvas: Canvas::bare(d3d.clone(), ((W * 2.0) as u32, (H * 2.0) as u32), 2.0).unwrap(), cover: None };
            p.frame(|| i.contents(&p, i.pill())).unwrap();
            let r = i.pill();
            assert!(r.bottom + 32.0 - i.config.gap as f32 <= H, "{name} is too high");
            let shot = p.snapshot().unwrap();
            image::imageops::crop_imm(&shot, 0, 0, (W * 2.0) as u32, (r.bottom * 2.0) as u32 + 16).to_image().save(dir.join(format!("live_{name}.png"))).unwrap();
        }
        MOUSE.with_borrow_mut(|m| m.over = false);
    }

    #[test]
    fn springs_arrive_at_any_frame_rate() {
        for fps in [20.0, 60.0, 144.0] {
            let mut s = Spring { to: 400.0, ..Spring::new(92.0) };
            for _ in 0..(fps * 1.5) as u32 {
                s.step(1.0 / fps);
                assert!(s.at < 420.0);
            }
            assert!(s.still(), "{} at {fps}", s.at);
        }
    }

    /// Files into `RP_SHOTS`. Opens no window.
    #[test]
    #[ignore]
    fn picture_of_the_island() {
        theme::wear();
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let cover = image::RgbaImage::from_fn(192, 192, |x, y| image::Rgba([220 - (x / 2) as u8, 90 + (y / 3) as u8, 120, 255]));
        let song = Track {
            title: "Weightless".into(), artist: "Marconi Union".into(), playing: true, position: 73.0, length: 494.0,
            seen: Instant::now(), cover_id: 1, cover: Some(std::sync::Arc::new(cover)),
        };
        let reading = Reading {
            cpu: 23.0, gpu: Some(61.0), heat: Some(64.0), video: Some((5_400 << 20, 12 << 30)), memory: (14_900 << 20, 32 << 30),
            down: 1_240_000.0, ..Default::default()
        };
        let sound = |level, quiet, mic_off, about| Sound { level, quiet, mic_off, news: 0, about };
        let usual = sound(40, false, false, About::Speakers);
        let muted = Sound { mic_off: true, ..usual };
        let d3d = crate::paint::device().unwrap();
        let cases: [(&str, bool, bool, Sound, bool); 11] = [
            // Name, open, showing the volume, the sound, with a song.
            ("small", false, false, usual, false),
            ("small_mic", false, false, muted, false),
            ("small_song_mic", false, false, muted, true),
            ("loud", false, true, sound(64, false, false, About::Speakers), true),
            ("quiet", false, true, sound(64, true, false, About::Speakers), true),
            ("mic_off", false, true, sound(64, false, true, About::Mic), true),
            ("mic_on", false, true, sound(64, false, false, About::Mic), true),
            ("no_mic", false, true, sound(64, false, false, About::NoMic), true),
            ("open", true, false, usual, false),
            ("open_song", true, false, usual, true),
            ("open_song_mic", true, false, muted, true),
        ];
        let mut sheet = image::RgbaImage::new(1980, 960);
        for (n, (_, open, loud, sound, with)) in cases.into_iter().enumerate() {
            let canvas = Canvas::bare(d3d.clone(), ((W * 1.5) as u32, (H * 1.5) as u32), 1.5).unwrap();
            let mut p = Paint { canvas, cover: None };
            let mut i = Island {
                hwnd: HWND::default(), paint: None, area: Rect::default(), config: config::Island::default(), w: Spring::new(0.0),
                h: Spring::new(0.0), shown: Spring::new(1.0), open: Spring::new(open as u8 as f32), levels: [0.4, 0.9, 0.6, 0.75, 0.3],
                loud: Spring::new(loud as u8 as f32), level: Spring::new(if sound.quiet { 0.0 } else { sound.level as f32 / 100.0 }), loud_at: None,
                sound, reading: Some(reading.clone()), track: with.then(|| song.clone()), peek: None, verse: None, minute: (21, 47), around: None, dyed: 0, timer: None, over: None, ring: Spring::new(0.0),
                game: false, free: true, at_edge: 0, region: Default::default(), tab: [Tab::Today, Tab::Tasks, Tab::Copied][n % 3], live: Vec::new(), news: None, tell: Spring::new(0.0), carry: Spring::new(0.0), catch: false, first: 0,
            };
            MOUSE.with_borrow_mut(|m| m.over = open);
            i.aim();
            (i.w, i.h) = (Spring::new(i.w.to), Spring::new(i.h.to));
            p.load_cover(i.track.as_ref()).unwrap();
            let r = i.pill();
            p.frame(|| i.contents(&p, r)).unwrap();
            let shot = p.snapshot().unwrap();
            let (x, y) = if n < 8 { (n as i64 % 4 * 440 - 100, n as i64 / 4 * 90) } else { ((n as i64 - 8) * 660 - 30, 220) };
            let part = if n < 8 { image::imageops::crop_imm(&shot, 110, 0, 440, 80).to_image() } else { shot };
            image::imageops::replace(&mut sheet, &part, if n < 8 { x + 100 } else { x + 30 }, y);
        }
        sheet.save(dir.join("island.png")).unwrap();
        // Large ones, with something on every page.
        clips::examples();
        shelf::configure(true);
        shelf::add(["Cargo.toml", "README.md", "ui", "assets", "LICENSE", "src"].iter().map(|f| std::path::absolute(f).unwrap()).collect());
        for f in shelf::list() {
            shelf::picture(&f);
        }
        std::thread::sleep(Duration::from_millis(1500));
        for (text, done) in [("Record the clips", false), ("Back up the world", false), ("Order a new mouse", false), ("Update the drivers", true)].into_iter().rev() {
            todo::add(text);
            if done {
                todo::tick(0);
            }
        }
        for (name, open, tab) in [("today", true, Tab::Today), ("tasks", true, Tab::Tasks), ("copied", true, Tab::Copied), ("shelf", true, Tab::Shelf), ("pill", false, Tab::Today)] {
            let canvas = Canvas::bare(d3d.clone(), ((W * 3.0) as u32, (H * 3.0) as u32), 3.0).unwrap();
            let mut p = Paint { canvas, cover: None };
            let mut i = Island {
                hwnd: HWND::default(), paint: None, area: Rect::default(), config: config::Island::default(), w: Spring::new(0.0), h: Spring::new(0.0),
                shown: Spring::new(1.0), open: Spring::new(open as u8 as f32), levels: [0.4, 0.9, 0.6, 0.75, 0.3], loud: Spring::new(0.0), level: Spring::new(0.0),
                loud_at: None, sound: usual, reading: Some(reading.clone()), track: Some(song.clone()), peek: None, verse: None, minute: (21, 47), around: None, dyed: 0,
                timer: None, over: None, ring: Spring::new(0.0), game: false, free: true, at_edge: 0, region: Default::default(), tab, live: Vec::new(), news: None, tell: Spring::new(0.0), carry: Spring::new(0.0), catch: false, first: 0,
            };
            MOUSE.with_borrow_mut(|m| *m = Mouse { over: open, at: (-9.0, -9.0), ..Default::default() });
            i.aim();
            (i.w, i.h) = (Spring::new(i.w.to), Spring::new(i.h.to));
            p.load_cover(i.track.as_ref()).unwrap();
            let r = i.pill();
            p.frame(|| i.contents(&p, r)).unwrap();
            p.snapshot().unwrap().save(dir.join(format!("island_big_{name}.png"))).unwrap();
        }
    }
}
