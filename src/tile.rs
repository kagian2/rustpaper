//! Windows side by side with gaps between them, arranged by themselves.
//!
//! Each monitor has a tree: a leaf is a window, and every branch cuts its
//! room in two. A new window takes half of the one that was in use. What is
//! small, belongs to another window or cannot be resized is left alone.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{Com::*, Threading::*},
    UI::{Accessibility::*, Input::KeyboardAndMouse::IsWindowEnabled, Shell::*, WindowsAndMessaging::*},
};

use crate::{
    cmd::{self, Cmd},
    config,
    genie::{self, Shift},
    geom::Rect,
    platform::{self, class_name},
    switcher, tap,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Word {
    /// Use the window next to this one.
    Go(Way),
    /// Change places with it.
    Carry(Way),
    /// Move the line between them.
    Push(Way),
    /// Let this window float, or put it back among the others.
    Float,
    /// Arrange the windows of this monitor, or stop doing so.
    Monitor,
    /// Somebody took hold of a window with the mouse, or let go of it.
    Held(isize),
    LetGo(isize),
    /// Something happened to some window.
    Look,
}

/// From the command line.
pub fn parse(words: &[&str]) -> Option<Word> {
    let way = match *words.first()? {
        "float" if words.len() == 1 => return Some(Word::Float),
        "monitor" if words.len() == 1 => return Some(Word::Monitor),
        "left" => Way::Left,
        "right" => Way::Right,
        "up" => Way::Up,
        "down" => Way::Down,
        _ => return None,
    };
    match words[1..] {
        [] => Some(Word::Go(way)),
        ["move"] => Some(Word::Carry(way)),
        ["size"] => Some(Word::Push(way)),
        _ => None,
    }
}

static WORDS: Mutex<Vec<Word>> = Mutex::new(Vec::new());
static THREAD: AtomicU32 = AtomicU32::new(0);
static CONFIG: Mutex<Option<(config::Tiling, u32)>> = Mutex::new(None);
static ON: AtomicBool = AtomicBool::new(false);

/// `speed` is that of all animations, in percent.
pub fn configure(c: &config::Tiling, speed: u32) {
    static START: Once = Once::new();
    *CONFIG.lock().unwrap() = Some((c.clone(), speed));
    ON.store(c.on, SeqCst);
    if c.on {
        START.call_once(|| drop(std::thread::spawn(run)));
    }
    tell(Word::Look);
}

/// Whether the shortcuts for it work now.
pub fn on() -> bool {
    ON.load(SeqCst)
}

pub fn tell(w: Word) {
    let id = THREAD.load(SeqCst);
    if id == 0 {
        return;
    }
    let mut words = WORDS.lock().unwrap();
    if w != Word::Look || !words.contains(&Word::Look) {
        words.push(w);
    }
    drop(words);
    unsafe {
        let _ = PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// Every window goes back to where it was before. RustPaper ends.
pub fn stop() {
    ON.store(false, SeqCst);
    *CONFIG.lock().unwrap() = None;
    tell(Word::Look);
    let until = Instant::now() + Duration::from_millis(400);
    while !DONE.load(SeqCst) && THREAD.load(SeqCst) != 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// No window is where we put it.
static DONE: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Leaf(isize),
    Cut {
        /// The two are beside each other, and not one above the other.
        beside: bool,
        /// How much of the room the first one has.
        share: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

/// Never smaller than this part of the room.
const LEAST: f32 = 0.12;

impl Node {
    fn windows(&self, out: &mut Vec<isize>) {
        match self {
            Self::Leaf(w) => out.push(*w),
            Self::Cut { a, b, .. } => {
                a.windows(out);
                b.windows(out);
            }
        }
    }

    fn has(&self, window: isize) -> bool {
        match self {
            Self::Leaf(w) => *w == window,
            Self::Cut { a, b, .. } => a.has(window) || b.has(window),
        }
    }

    /// Where every window goes.
    fn arrange(&self, room: Rect, gap: i32, out: &mut Vec<(isize, Rect)>) {
        match self {
            Self::Leaf(w) => out.push((*w, room)),
            Self::Cut { beside, share, a, b } => {
                let (x, y) = halves(room, *beside, *share, gap);
                a.arrange(x, gap, out);
                b.arrange(y, gap, out);
            }
        }
    }

    /// Put a window into the room of another one, on this side of it, or
    /// without a side where there is more room.
    fn split(&mut self, at: isize, new: isize, side: Option<Way>, room: Rect, gap: i32) -> bool {
        match self {
            Self::Leaf(w) if *w == at => {
                let beside = side.map_or(room.w() >= room.h(), |s| matches!(s, Way::Left | Way::Right));
                let (old, new) = (Box::new(Self::Leaf(at)), Box::new(Self::Leaf(new)));
                let first = matches!(side, Some(Way::Left | Way::Up));
                let (a, b) = if first { (new, old) } else { (old, new) };
                *self = Self::Cut { beside, share: 0.5, a, b };
                true
            }
            Self::Leaf(_) => false,
            Self::Cut { beside, share, a, b } => {
                let (x, y) = halves(room, *beside, *share, gap);
                a.split(at, new, side, x, gap) || b.split(at, new, side, y, gap)
            }
        }
    }

    /// Without this window; its room goes to the one beside it.
    fn without(self, window: isize) -> Option<Self> {
        match self {
            Self::Leaf(w) => (w != window).then_some(self),
            Self::Cut { beside, share, a, b } => match (a.without(window), b.without(window)) {
                (Some(a), Some(b)) => Some(Self::Cut { beside, share, a: Box::new(a), b: Box::new(b) }),
                (a, b) => a.or(b),
            },
        }
    }

    fn swap(&mut self, x: isize, y: isize) {
        match self {
            Self::Leaf(w) if *w == x => *w = y,
            Self::Leaf(w) if *w == y => *w = x,
            Self::Leaf(_) => {}
            Self::Cut { a, b, .. } => {
                a.swap(x, y);
                b.swap(x, y);
            }
        }
    }

    /// Move the line on this side of a window by so many pixels, to the right
    /// or down if positive. False if there is no line but the edge.
    fn push(&mut self, window: isize, side: Way, by: i32, room: Rect, gap: i32) -> bool {
        let Self::Cut { beside, share, a, b } = self else { return false };
        let (x, y) = halves(room, *beside, *share, gap);
        let first = a.has(window);
        // The nearest line is the innermost.
        if first && a.push(window, side, by, x, gap) || !first && b.push(window, side, by, y, gap) {
            return true;
        }
        let ours = match side {
            Way::Right => *beside && first,
            Way::Left => *beside && !first,
            Way::Down => !*beside && first,
            Way::Up => !*beside && !first,
        };
        if ours && (first || b.has(window)) {
            let whole = if *beside { room.w() } else { room.h() } - gap;
            *share = (*share + by as f32 / whole.max(1) as f32).clamp(LEAST, 1.0 - LEAST);
            return true;
        }
        false
    }
}

fn halves(r: Rect, beside: bool, share: f32, gap: i32) -> (Rect, Rect) {
    if beside {
        let at = r.l + ((r.w() - gap) as f32 * share).round() as i32;
        (Rect::new(r.l, r.t, at, r.b), Rect::new(at + gap, r.t, r.r, r.b))
    } else {
        let at = r.t + ((r.h() - gap) as f32 * share).round() as i32;
        (Rect::new(r.l, r.t, r.r, at), Rect::new(r.l, at + gap, r.r, r.b))
    }
}

/// The nearest of these in that direction.
fn next_to(from: Rect, way: Way, all: impl Iterator<Item = (isize, Rect)>) -> Option<isize> {
    let mid = |r: Rect| ((r.l + r.r) / 2, (r.t + r.b) / 2);
    let (x, y) = mid(from);
    let far = |r: Rect| {
        let (rx, ry) = mid(r);
        // How far along, and how much the two miss each other sideways.
        let (along, aside) = match way {
            Way::Left => (from.l - r.r, (from.t - r.b).max(r.t - from.b).max(0)),
            Way::Right => (r.l - from.r, (from.t - r.b).max(r.t - from.b).max(0)),
            Way::Up => (from.t - r.b, (from.l - r.r).max(r.l - from.r).max(0)),
            Way::Down => (r.t - from.b, (from.l - r.r).max(r.l - from.r).max(0)),
        };
        let ahead = match way {
            Way::Left => rx < x,
            Way::Right => rx > x,
            Way::Up => ry < y,
            Way::Down => ry > y,
        };
        let off = if matches!(way, Way::Left | Way::Right) { (ry - y).abs() } else { (rx - x).abs() };
        // They may overlap a little, as with programs that refuse to be small.
        (ahead && along > -60 && aside == 0).then_some(along.max(0) * 8 + off)
    };
    // Two that are equally near: the upper or left one, not whichever comes first.
    all.filter_map(|(w, r)| Some((w, (far(r)?, r.t, r.l)))).min_by_key(|a| a.1).map(|a| a.0)
}

/// Which side of a window this point is nearest to.
fn side(r: Rect, (x, y): (i32, i32)) -> Way {
    let (dx, dy) = ((2 * x - r.l - r.r) as f32 / r.w().max(1) as f32, (2 * y - r.t - r.b) as f32 / r.h().max(1) as f32);
    match (dx.abs() > dy.abs(), dx < 0.0, dy < 0.0) {
        (true, true, _) => Way::Left,
        (true, false, _) => Way::Right,
        (_, _, true) => Way::Up,
        _ => Way::Down,
    }
}

/// A tree belongs to a monitor and a virtual desktop.
type Place = (String, u128);

#[derive(Default)]
struct Tiler {
    trees: HashMap<Place, Node>,
    /// Where windows were before we moved them.
    before: HashMap<isize, WINDOWPLACEMENT>,
    /// Those the user wants to float, and those that cannot be moved.
    loose: HashSet<isize>,
    /// Where each was sent, and how often it was asked.
    told: HashMap<isize, (RECT, u32)>,
    held: Option<isize>,
    /// The last one in use on each monitor, which a new one goes beside.
    used: HashMap<Place, isize>,
    desktops: Option<IVirtualDesktopManager>,
    config: config::Tiling,
    speed: u32,
}

struct Screen {
    place: Place,
    room: Rect,
    whole: Rect,
}

fn frame(window: HWND) -> Option<(Rect, RECT)> {
    genie::place(window).map(|p| (Rect::new(p.seen.left, p.seen.top, p.seen.right, p.seen.bottom), p.all))
}

/// Something with a frame one can pull at, standing by itself.
fn fits(h: HWND) -> bool {
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        let mut process = 0;
        GetWindowThreadProcessId(h, Some(&mut process));
        style.contains(WS_THICKFRAME)
            && style.contains(WS_MAXIMIZEBOX)
            && !owned
            && !ex.contains(WS_EX_TOPMOST)
            && process != std::process::id()
            && IsWindowEnabled(h).as_bool()
            // Tests leave the user's windows alone.
            && (!platform::tested() || switcher::title(h).starts_with("RP "))
    }
}

impl Tiler {
    fn screens(&self, desktop: u128) -> Vec<Screen> {
        let all = platform::monitors();
        let c = &self.config;
        all.into_iter()
            .filter(|m| c.on && !c.skip.contains(&m.id))
            .map(|m| {
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                unsafe {
                    let at = POINT { x: (m.rect.l + m.rect.r) / 2, y: (m.rect.t + m.rect.b) / 2 };
                    let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info);
                }
                let w = info.rcWork;
                let edge = c.edge.min(200) as i32;
                Screen { place: (m.id, desktop), room: Rect::new(w.left + edge, w.top + edge, w.right - edge, w.bottom - edge), whole: m.rect }
            })
            .collect()
    }

    /// Which virtual desktop a window is on.
    fn desktop(&self, h: HWND) -> Option<u128> {
        unsafe { self.desktops.as_ref()?.GetWindowDesktopId(h) }.ok().map(|g| g.to_u128()).filter(|d| *d != 0)
    }

    fn gap(&self) -> i32 {
        self.config.gap.min(200) as i32
    }

    fn rects(&self, screens: &[Screen]) -> Vec<(isize, Rect)> {
        let mut out = Vec::new();
        for s in screens {
            if let Some(t) = self.trees.get(&s.place) {
                t.arrange(s.room, self.gap(), &mut out);
            }
        }
        out
    }

    /// Notice what came and went, and put everything in its place.
    fn look(&mut self) {
        let shown = switcher::shown();
        if !self.config.on {
            return self.leave();
        }
        // Nothing moves under a game.
        if platform::game_in_front() {
            return;
        }
        // All that is shown is on the same desktop, except what is on all.
        let desktop = shown.iter().find_map(|h| self.desktop(*h)).unwrap_or(0);
        let screens = self.screens(desktop);
        let center = |r: Rect| ((r.l + r.r) / 2, (r.t + r.b) / 2);
        let mut here: Vec<(isize, usize)> = Vec::new();
        for h in &shown {
            let w = h.0 as isize;
            if self.loose.contains(&w) || !fits(*h) || unsafe { IsIconic(*h) }.as_bool() {
                continue;
            }
            let Some((seen, _)) = frame(*h) else { continue };
            let (x, y) = center(seen);
            // On its way it counts as where it goes.
            let kept = (genie::moving(w) || self.held == Some(w)).then(|| screens.iter().position(|s| self.trees.get(&s.place).is_some_and(|t| t.has(w)))).flatten();
            let at = kept.or_else(|| screens.iter().position(|s| (s.whole.l..s.whole.r).contains(&x) && (s.whole.t..s.whole.b).contains(&y)));
            if let Some(i) = at {
                here.push((w, i));
            }
        }
        // Gone, small, loose or on another monitor.
        let known: Vec<Place> = self.trees.keys().cloned().collect();
        for place in known {
            let mut inside = Vec::new();
            self.trees[&place].windows(&mut inside);
            let at = screens.iter().position(|s| s.place == place);
            for w in inside {
                let stays = match at {
                    Some(i) => here.contains(&(w, i)),
                    // On another desktop it waits there; an unknown monitor was turned off.
                    None => place.1 != desktop && unsafe { IsWindow(Some(HWND(w as _))) }.as_bool() && !here.iter().any(|x| x.0 == w),
                };
                if !stays {
                    self.take_out(&place, w);
                }
            }
        }
        let front = platform::front().0 as isize;
        for (w, i) in here.iter().rev() {
            let s = &screens[*i];
            if self.trees.get(&s.place).is_none_or(|t| !t.has(*w)) {
                self.put_in(s, *w, None, None);
            }
        }
        if let Some((w, i)) = here.iter().find(|x| x.0 == front) {
            self.used.insert(screens[*i].place.clone(), *w);
        }
        self.settle(&screens);
        self.before.retain(|w, _| unsafe { IsWindow(Some(HWND(*w as _))) }.as_bool());
        self.told.retain(|w, _| unsafe { IsWindow(Some(HWND(*w as _))) }.as_bool());
        self.loose.retain(|w| unsafe { IsWindow(Some(HWND(*w as _))) }.as_bool());
    }

    fn take_out(&mut self, place: &Place, w: isize) {
        if let Some(t) = self.trees.remove(place).and_then(|t| t.without(w)) {
            self.trees.insert(place.clone(), t);
        }
        self.told.remove(&w);
    }

    /// Beside `at`, or beside the one that was used last.
    fn put_in(&mut self, s: &Screen, w: isize, at: Option<isize>, side: Option<Way>) {
        let gap = self.gap();
        let h = HWND(w as _);
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if unsafe { GetWindowPlacement(h, &mut p) }.is_ok() {
            self.before.entry(w).or_insert(p);
            if p.showCmd == SW_SHOWMAXIMIZED.0 as u32 {
                // Filling the screen it would only cover the others.
                p.showCmd = SW_SHOWNOACTIVATE.0 as u32;
                p.flags = WPF_ASYNCWINDOWPLACEMENT;
                let _ = unsafe { SetWindowPlacement(h, &p) };
            }
        }
        let Some(tree) = self.trees.get_mut(&s.place) else {
            self.trees.insert(s.place.clone(), Node::Leaf(w));
            return;
        };
        let mut all = Vec::new();
        tree.arrange(s.room, gap, &mut all);
        let largest = || all.iter().max_by_key(|a| a.1.area()).map(|a| a.0);
        let used = self.used.get(&s.place).copied().filter(|u| *u != w && tree.has(*u));
        if let Some(at) = at.filter(|a| tree.has(*a)).or(used).or_else(largest) {
            tree.split(at, w, side, s.room, gap);
        }
    }

    /// Send every window to its place that is not there.
    fn settle(&mut self, screens: &[Screen]) {
        let mut go = Vec::new();
        for (w, want) in self.rects(screens) {
            let h = HWND(w as _);
            if self.held == Some(w) || genie::moving(w) || unsafe { IsZoomed(h) }.as_bool() && self.told.contains_key(&w) {
                continue;
            }
            let Some((seen, all)) = frame(h) else { continue };
            let to = RECT {
                left: want.l - (seen.l - all.left).clamp(0, 40),
                top: want.t - (seen.t - all.top).clamp(0, 40),
                right: want.r + (all.right - seen.r).clamp(0, 40),
                bottom: want.b + (all.bottom - seen.b).clamp(0, 40),
            };
            if all == to {
                self.told.insert(w, (to, 0));
                continue;
            }
            match self.told.get_mut(&w) {
                // It has its own mind, or was on its way to another monitor
                // and changed its size for that.
                Some((old, times)) if *old == to => {
                    *times += 1;
                    if *times <= 2 {
                        let _ = unsafe { SetWindowPos(h, None, to.left, to.top, to.right - to.left, to.bottom - to.top, genie::QUIET) };
                    }
                }
                _ => {
                    self.told.insert(w, (to, 0));
                    go.push(Shift { window: w, to });
                }
            }
        }
        if go.is_empty() {
            return;
        }
        DONE.store(false, SeqCst);
        // Refused by programs that run as administrator, unless we do too.
        go.retain(|s| {
            let r = s.to;
            let h = HWND(s.window as _);
            let ours = unsafe { SetWindowPos(h, None, 0, 0, 0, 0, genie::QUIET | SWP_NOMOVE | SWP_NOSIZE) }.is_ok();
            if !ours {
                log::debug!("{} cannot be arranged, {r:?}", class_name(h));
                self.loose.insert(s.window);
            }
            ours
        });
        if !genie::shift(go.clone(), self.speed) {
            for s in go {
                let r = s.to;
                let _ = unsafe { SetWindowPos(HWND(s.window as _), None, r.left, r.top, r.right - r.left, r.bottom - r.top, genie::QUIET) };
            }
        }
    }

    /// Everything back to where it was.
    fn leave(&mut self) {
        for (w, mut p) in self.before.drain() {
            if self.told.contains_key(&w) {
                p.flags |= WPF_ASYNCWINDOWPLACEMENT;
                let h = HWND(w as _);
                unsafe {
                    if p.showCmd != SW_SHOWMAXIMIZED.0 as u32 {
                        p.showCmd = if IsIconic(h).as_bool() { SW_SHOWMINNOACTIVE } else { SW_SHOWNOACTIVATE }.0 as u32;
                    }
                    let _ = SetWindowPlacement(h, &p);
                }
            }
        }
        self.trees.clear();
        self.told.clear();
        self.loose.clear();
        self.used.clear();
        DONE.store(true, SeqCst);
    }

    /// The tree a window is in.
    fn of(&self, w: isize) -> Option<Place> {
        self.trees.iter().find(|t| t.1.has(w)).map(|t| t.0.clone())
    }

    fn hear(&mut self, word: Word) {
        let front = platform::front();
        let w = front.0 as isize;
        let desktop = self.desktop(front).or_else(|| switcher::shown().iter().find_map(|h| self.desktop(*h))).unwrap_or(0);
        let screens = self.screens(desktop);
        let gap = self.gap();
        let rects = self.rects(&screens);
        let mine = rects.iter().find(|r| r.0 == w).map(|r| r.1);
        match word {
            Word::Look => {}
            Word::Go(way) => {
                // Also from a window that floats, and from the desktop.
                let from = mine.or_else(|| frame(front).map(|f| f.0));
                let to = match from {
                    Some(r) => next_to(r, way, rects.iter().copied().filter(|r| r.0 != w)),
                    None => rects.first().map(|r| r.0),
                };
                if let Some(to) = to {
                    tap::activate(HWND(to as _));
                }
            }
            Word::Carry(way) => {
                let (Some(r), Some(from)) = (mine, self.of(w)) else { return };
                let to = next_to(r, way, rects.iter().copied().filter(|r| r.0 != w));
                match to.and_then(|to| Some((to, self.of(to)?))) {
                    Some((to, place)) if place == from => {
                        if let Some(t) = self.trees.get_mut(&from) {
                            t.swap(w, to);
                        }
                    }
                    Some((to, place)) => {
                        // Onto the other monitor, on the side it comes from.
                        self.take_out(&from, w);
                        let near = match way {
                            Way::Left => Way::Right,
                            Way::Right => Way::Left,
                            Way::Up => Way::Down,
                            Way::Down => Way::Up,
                        };
                        if let Some(s) = screens.iter().find(|s| s.place == place) {
                            self.put_in(s, w, Some(to), Some(near));
                        }
                    }
                    None => {
                        let there = next_to(r, way, screens.iter().enumerate().filter(|s| s.1.place != from).map(|(i, s)| (i as isize, s.room)));
                        if let Some(s) = there.and_then(|i| screens.get(i as usize)) {
                            self.take_out(&from, w);
                            self.put_in(s, w, None, None);
                        }
                    }
                }
            }
            Word::Push(way) => {
                let Some(place) = self.of(w) else { return };
                let Some(s) = screens.iter().find(|s| s.place == place) else { return };
                let Some(t) = self.trees.get_mut(&place) else { return };
                let step = if matches!(way, Way::Left | Way::Right) { s.room.w() } else { s.room.h() } / 20;
                let by = if matches!(way, Way::Left | Way::Up) { -step } else { step };
                // The line on that side, or at the edge of the screen the other one.
                let other = match way {
                    Way::Left => Way::Right,
                    Way::Right => Way::Left,
                    Way::Up => Way::Down,
                    Way::Down => Way::Up,
                };
                let _ = t.push(w, way, by, s.room, gap) || t.push(w, other, by, s.room, gap);
            }
            Word::Float => {
                if self.loose.remove(&w) {
                    return;
                }
                if let Some(place) = self.of(w) {
                    self.take_out(&place, w);
                    self.loose.insert(w);
                    // In the middle, a bit smaller, so one sees it floats.
                    if let (Some(s), Some((seen, all))) = (screens.iter().find(|s| s.place == place), frame(front)) {
                        let (bw, bh) = ((all.right - all.left) - seen.w(), (all.bottom - all.top) - seen.h());
                        let (wide, tall) = (s.room.w() * 6 / 10 + bw, s.room.h() * 7 / 10 + bh);
                        let (x, y) = ((s.room.l + s.room.r - wide) / 2, (s.room.t + s.room.b - tall) / 2);
                        genie::shift(vec![Shift { window: w, to: RECT { left: x, top: y, right: x + wide, bottom: y + tall } }], self.speed);
                    }
                }
            }
            Word::Monitor => {
                let Some((x, y)) = frame(front).map(|f| ((f.0.l + f.0.r) / 2, (f.0.t + f.0.b) / 2)).or_else(platform::cursor) else { return };
                let id = platform::monitors().into_iter().find(|m| (m.rect.l..m.rect.r).contains(&x) && (m.rect.t..m.rect.b).contains(&y)).map(|m| m.id);
                let Some(id) = id else { return };
                let mut skip = self.config.skip.clone();
                if skip.contains(&id) { skip.retain(|s| *s != id) } else { skip.push(id.clone()) }
                self.config.skip = skip.clone();
                cmd::send(Cmd::Change("tiling".into(), "skip".into(), serde_json::json!(skip)));
            }
            Word::Held(w) => self.held = Some(w),
            Word::LetGo(w) => {
                self.held = None;
                self.dropped(w, &screens, &rects);
            }
        }
    }

    /// The user put a window somewhere, or pulled at its edge.
    fn dropped(&mut self, w: isize, screens: &[Screen], rects: &[(isize, Rect)]) {
        let Some(place) = self.of(w) else { return };
        let Some((seen, all)) = frame(HWND(w as _)) else { return };
        let Some((to, _)) = self.told.remove(&w) else { return };
        let (Some(slot), Some(s)) = (rects.iter().find(|r| r.0 == w).map(|r| r.1), screens.iter().find(|s| s.place == place)) else { return };
        let gap = self.gap();
        let resized = (all.right - all.left - (to.right - to.left)).abs() > 4 || (all.bottom - all.top - (to.bottom - to.top)).abs() > 4;
        let monitor = platform::cursor().and_then(|(x, y)| screens.iter().find(|s| (s.whole.l..s.whole.r).contains(&x) && (s.whole.t..s.whole.b).contains(&y)));
        // Another monitor may have made it larger or smaller on the way.
        if resized && monitor.is_some_and(|m| m.place == place) && (seen.l == slot.l || seen.r == slot.r || seen.t == slot.t || seen.b == slot.b) {
            if let Some(t) = self.trees.get_mut(&place) {
                for (side, by) in [(Way::Left, seen.l - slot.l), (Way::Right, seen.r - slot.r), (Way::Up, seen.t - slot.t), (Way::Down, seen.b - slot.b)] {
                    if by != 0 {
                        t.push(w, side, by, s.room, gap);
                    }
                }
            }
            return;
        }
        let Some((x, y)) = platform::cursor() else { return };
        let Some(m) = monitor else { return };
        let under = rects.iter().find(|r| r.0 != w && (r.1.l..r.1.r).contains(&x) && (r.1.t..r.1.b).contains(&y));
        match under {
            Some((at, r)) => {
                self.take_out(&place, w);
                self.put_in(m, w, Some(*at), Some(side(*r, (x, y))));
            }
            None if m.place != place => {
                self.take_out(&place, w);
                self.put_in(m, w, None, None);
            }
            None => {}
        }
    }
}

/// Something about a window as a whole, and not a button in it.
unsafe extern "system" fn event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || hwnd.is_invalid() {
        return;
    }
    // Buttons and lists come and go all the time, and tell about it.
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd && event != EVENT_OBJECT_DESTROY {
        return;
    }
    tell(match event {
        EVENT_SYSTEM_MOVESIZESTART => Word::Held(hwnd.0 as isize),
        EVENT_SYSTEM_MOVESIZEEND => Word::LetGo(hwnd.0 as isize),
        _ => Word::Look,
    });
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let mut t = Tiler { desktops: unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok(), ..Default::default() };
    let mut hooks: Vec<HWINEVENTHOOK> = Vec::new();
    WORDS.lock().unwrap().push(Word::Look);
    loop {
        let (c, speed) = CONFIG.lock().unwrap().clone().unwrap_or_default();
        if c.on != !hooks.is_empty() {
            unsafe {
                if c.on {
                    for (from, to) in [
                        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                        (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
                        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
                    ] {
                        hooks.push(SetWinEventHook(from, to, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
                    }
                } else {
                    for h in hooks.drain(..) {
                        let _ = UnhookWinEvent(h);
                    }
                }
            }
        }
        (t.config, t.speed) = (c, if speed == 0 { 100 } else { speed });
        let words = std::mem::take(&mut *WORDS.lock().unwrap());
        let began = Instant::now();
        for w in &words {
            if t.config.on {
                t.hear(*w);
            }
        }
        // A window that just came is often not in its first place yet.
        if words == [Word::Look] {
            std::thread::sleep(Duration::from_millis(12));
        }
        t.look();
        if began.elapsed() > Duration::from_millis(60) {
            log::debug!("tiling: {words:?} took {:?}", began.elapsed());
        }
        if WORDS.lock().unwrap().is_empty() {
            // Maximized windows that come back tell nobody.
            platform::rest(if t.config.on { 500 } else { u32::MAX });
        }
        pump();
    }
}

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: Rect = Rect { l: 0, t: 0, r: 1000, b: 610 };

    fn made(count: isize) -> Node {
        let mut n = Node::Leaf(1);
        for w in 2..=count {
            assert!(n.split(w - 1, w, None, ROOM, 10));
        }
        n
    }

    fn all(n: &Node) -> HashMap<isize, Rect> {
        let mut out = Vec::new();
        n.arrange(ROOM, 10, &mut out);
        out.into_iter().collect()
    }

    #[test]
    fn reads_the_command_line() {
        assert_eq!(parse(&["left"]), Some(Word::Go(Way::Left)));
        assert_eq!(parse(&["up", "size"]), Some(Word::Push(Way::Up)));
        assert_eq!(parse(&["monitor"]), Some(Word::Monitor));
        assert!(["", "over", "float"].iter().all(|w| parse(&[w, "move"]).is_none()) && parse(&[]).is_none());
    }

    #[test]
    fn new_windows_wind_inwards() {
        let r = all(&made(4));
        assert_eq!(r[&1], Rect::new(0, 0, 495, 610));
        assert_eq!(r[&2], Rect::new(505, 0, 1000, 300));
        assert_eq!(r[&3], Rect::new(505, 310, 748, 610));
        assert_eq!(r[&4], Rect::new(758, 310, 1000, 610));
    }

    #[test]
    fn the_neighbor_gets_the_room() {
        let n = made(3).without(2).unwrap();
        assert_eq!(all(&n)[&3], Rect::new(505, 0, 1000, 610));
        assert_eq!(n.without(1).unwrap(), Node::Leaf(3));
        assert_eq!(Node::Leaf(3).without(3), None);
    }

    #[test]
    fn lines_move_and_stop() {
        let mut n = made(3);
        assert!(n.push(3, Way::Up, -60, ROOM, 10));
        assert_eq!(all(&n)[&2].b, 240);
        assert!(n.push(2, Way::Left, 99, ROOM, 10));
        assert_eq!(all(&n)[&1].r, 594);
        assert!(!n.push(1, Way::Left, 50, ROOM, 10), "that is the edge of the screen");
        assert!(!n.push(2, Way::Up, 50, ROOM, 10));
        assert!(n.push(1, Way::Right, 9000, ROOM, 10));
        assert!(all(&n)[&2].w() > 100);
    }

    #[test]
    fn finds_the_window_beside() {
        let r = all(&made(4));
        let next = |w: isize, way| next_to(r[&w], way, r.iter().map(|r| (*r.0, *r.1)).filter(|x| x.0 != w));
        assert_eq!(next(1, Way::Right), Some(2));
        assert_eq!(next(4, Way::Left), Some(3));
        assert_eq!(next(3, Way::Left), Some(1));
        assert_eq!(next(4, Way::Up), Some(2));
        assert_eq!(next(1, Way::Left), None);
        assert_eq!(next(2, Way::Up), None);
    }

    #[test]
    fn a_window_goes_to_the_side_it_is_dropped_on() {
        let r = Rect::new(0, 0, 200, 100);
        assert_eq!([(10, 50), (190, 50), (100, 5), (100, 95)].map(|p| side(r, p)), [Way::Left, Way::Right, Way::Up, Way::Down]);
        let mut n = made(2);
        n = n.without(2).unwrap();
        n.split(1, 2, Some(Way::Up), ROOM, 10);
        assert_eq!(all(&n)[&2], Rect::new(0, 0, 1000, 300));
    }

    #[test]
    fn swapping_keeps_the_rooms() {
        let mut n = made(3);
        let before = all(&n);
        n.swap(1, 3);
        let after = all(&n);
        assert_eq!((after[&1], after[&3], after[&2]), (before[&3], before[&1], before[&2]));
    }
}
