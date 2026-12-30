//! All windows at once, spread out over their monitors, on Win+Tab. A click
//! goes to one.
//!
//! The compositor shows live pictures of the windows, which set off from where
//! the windows are. Behind them is the wallpaper, out of focus.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, *}, Direct3D11::ID3D11Device, DirectComposition::*, Dwm::DwmFlush, Gdi::*},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{Interface, w};
use windows_numerics::Matrix3x2;

use crate::{
    genie,
    geom::Rect,
    glass::{Dwm, Picture, unseen},
    icons::{self, Icon},
    island::Spring,
    paint::{self, Align, Layer, WHITE, faded, rect},
    platform,
    popup::inside,
    switcher::{self, round, title, view},
    tap, theme,
    tile::Way,
};

static ON: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicU32 = AtomicU32::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// A still of the wallpaper on each monitor.
static BEHIND: Mutex<Vec<(Rect, PathBuf)>> = Mutex::new(Vec::new());

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if on {
        START.call_once(|| {
            std::thread::spawn(|| {
                if let Err(e) = run() {
                    log::warn!("overview: {e:#}");
                    ON.store(false, SeqCst);
                }
            });
        });
    }
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

pub fn behind(all: Vec<(Rect, PathBuf)>) {
    *BEHIND.lock().unwrap() = all;
    wake();
}

/// Open it, or close it again.
pub fn toggle() {
    ASKED.fetch_add(1, SeqCst);
    wake();
}

fn wake() {
    unsafe {
        let _ = PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// Space around everything and between windows, and the line with a name.
const EDGE: f32 = 48.0;
/// Above and below, where the island and the dock are.
const ENDS: f32 = 92.0;
const GAP: f32 = 28.0;
const NAME: f32 = 34.0;

/// Left, top, width, height.
type Spot = [f32; 4];

/// Spread windows out, each as large as fits, all shrunk alike. They stay
/// roughly where they are to each other: what is left stays left.
fn spread(windows: &[Spot], (w, h): (f32, f32), k: f32) -> Vec<Spot> {
    let n = windows.len();
    let (edge, ends, gap, name) = (EDGE * k, ENDS * k, GAP * k, NAME * k);
    let mut best: (f32, Vec<Vec<usize>>) = (0.0, Vec::new());
    let mut down: Vec<usize> = (0..n).collect();
    down.sort_by(|a, b| (windows[*a][1] + windows[*a][3] / 2.0).total_cmp(&(windows[*b][1] + windows[*b][3] / 2.0)));
    for count in 1..=n {
        let mut rows: Vec<Vec<usize>> = Vec::new();
        let mut left = down.as_slice();
        for r in 0..count {
            let take = left.len().div_ceil(count - r);
            let (row, rest) = left.split_at(take);
            rows.push(row.to_vec());
            left = rest;
        }
        for r in &mut rows {
            r.sort_by(|a, b| (windows[*a][0] + windows[*a][2] / 2.0).total_cmp(&(windows[*b][0] + windows[*b][2] / 2.0)));
        }
        let across = rows.iter().map(|r| {
            let sum: f32 = r.iter().map(|i| windows[*i][2]).sum();
            (w - 2.0 * edge - (r.len() - 1) as f32 * gap) / sum.max(1.0)
        });
        let tall: f32 = rows.iter().map(|r| r.iter().map(|i| windows[*i][3]).fold(0.0, f32::max)).sum();
        let along = (h - 2.0 * ends - (count - 1) as f32 * gap - count as f32 * name) / tall.max(1.0);
        let scale = across.fold(along, f32::min).min(0.92);
        if scale > best.0 {
            best = (scale, rows);
        }
    }
    let (scale, rows) = best;
    let mut out = vec![[0.0; 4]; n];
    let heights: Vec<f32> = rows.iter().map(|r| r.iter().map(|i| windows[*i][3] * scale).fold(0.0, f32::max)).collect();
    let all = heights.iter().sum::<f32>() + rows.len() as f32 * name + rows.len().saturating_sub(1) as f32 * gap;
    let mut y = (h - all) / 2.0;
    for (r, tall) in rows.iter().zip(heights) {
        let wide: f32 = r.iter().map(|i| windows[*i][2] * scale).sum::<f32>() + (r.len() - 1) as f32 * gap;
        let mut x = (w - wide) / 2.0;
        for i in r {
            let (iw, ih) = (windows[*i][2] * scale, windows[*i][3] * scale);
            out[*i] = [x.round(), (y + name + (tall - ih) / 2.0).round(), iw.round().max(1.0), ih.round().max(1.0)];
            x += iw + gap;
        }
        y += name + tall + gap;
    }
    out
}

struct Item {
    window: isize,
    title: String,
    icon: Option<ID2D1BitmapBrush>,
    /// The part of the window people see.
    from: RECT,
    /// In full size, for as long as it moves.
    full: Picture,
    /// Moves and shrinks the picture.
    holder: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    /// Sharp in the size it is seen at, once it stands still.
    fine: Option<(Vec<Picture>, IDCompositionVisual2)>,
    at: [Spring; 4],
    /// Where the window is, or `None` for one that is minimized.
    home: Option<Spot>,
    cell: Spot,
}

/// What there is on one monitor.
struct Board {
    // The pictures go before the layer they are in.
    items: Vec<Item>,
    behind: Option<ID2D1Bitmap>,
    layer: Layer,
    hwnd: HWND,
    area: RECT,
    scale: f32,
    seen: Spring,
}

impl Drop for Board {
    fn drop(&mut self) {
        self.items.clear();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn wide(r: RECT) -> (f32, f32) {
    ((r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

impl Board {
    fn new(device: ID3D11Device, monitor: HMONITOR, area: RECT, windows: &[HWND], stills: &[(Rect, Still)]) -> Result<Self> {
        unsafe {
            let (mut dpi, mut other) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other);
            let scale = dpi as f32 / 96.0;
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            let me = GetModuleHandleW(None)?.into();
            let hwnd = CreateWindowExW(ex, w!("RustPaperOverview"), w!("RustPaper overview"), WS_POPUP, area.left, area.top, w, h, None, None, Some(me), None)?;
            unseen(hwnd);
            let layer = Layer::new(device, hwnd, (w as u32, h as u32), scale)?;
            let still = stills.iter().find(|s| (s.0.l, s.0.t) == (area.left, area.top)).or(stills.first());
            let behind = still.and_then(|s| layer.canvas.bitmap(&s.1.0, s.1.1, s.1.2).ok());
            let mut b = Self { items: Vec::new(), behind, layer, hwnd, area, scale, seen: Spring::new(0.0) };
            b.fill(windows)?;
            Ok(b)
        }
    }

    /// Take these windows, from front to back. Those already here go on from
    /// where they are.
    fn fill(&mut self, windows: &[HWND]) -> Result<()> {
        let dwm = Dwm::get()?;
        let dev = self.layer.dev.clone();
        let make: IDCompositionDevice3 = dev.cast()?;
        let mut old: HashMap<isize, Item> = std::mem::take(&mut self.items).into_iter().map(|i| (i.window, i)).collect();
        for h in windows {
            if let Some(i) = old.remove(&(h.0 as isize)) {
                self.items.push(i);
                continue;
            }
            let made = (|| -> Result<Option<Item>> {
                let Some(from) = view(self.hwnd, *h) else { return Ok(None) };
                let (w, t) = wide(from);
                let home = genie::place(*h).map(|p| [(p.seen.left - self.area.left) as f32, (p.seen.top - self.area.top) as f32, w, t]);
                let full = dwm.picture(self.hwnd, *h, from, (w as i32, t as i32), &dev)?;
                unsafe {
                    let holder = dev.CreateVisual()?;
                    let clip = make.CreateRectangleClip()?;
                    holder.SetClip(&clip)?;
                    holder.AddVisual(&full.visual, true, None)?;
                    Ok(Some(Item {
                        window: h.0 as isize, title: title(*h), icon: None, from, full, holder, clip, fine: None,
                        at: [0.0; 4].map(Spring::new), home, cell: [0.0; 4],
                    }))
                }
            })();
            match made {
                Ok(i) => self.items.extend(i),
                Err(e) => log::debug!("overview: {e:#}"),
            }
        }
        for (_, i) in old {
            unsafe {
                let _ = self.layer.root.RemoveVisual(&i.holder);
            }
        }
        let (w, h) = wide(self.area);
        let sizes: Vec<Spot> = self.items.iter().map(|i| i.home.unwrap_or_else(|| {
            let (iw, ih) = wide(i.from);
            // Minimized ones go last, where the taskbar is.
            [(w - iw) / 2.0, h, iw, ih]
        })).collect();
        for (i, cell) in self.items.iter_mut().zip(spread(&sizes, (w, h), self.scale)) {
            let fresh = i.cell == [0.0; 4];
            if i.cell != cell {
                Self::coarse(i);
            }
            i.cell = cell;
            if fresh {
                let [x, y, w, h] = cell;
                // Out of nowhere it only grows a little.
                i.at = i.home.unwrap_or([x + w * 0.06, y + h * 0.06 + 30.0, w * 0.88, h * 0.88]).map(Spring::new);
            }
            for (s, to) in i.at.iter_mut().zip(cell) {
                s.to = to;
            }
        }
        // From back to front, each above the one before.
        for i in self.items.iter().rev() {
            unsafe {
                let _ = self.layer.root.RemoveVisual(&i.holder);
                self.layer.root.AddVisual(&i.holder, false, None)?;
            }
        }
        Ok(())
    }

    /// Back to the picture that can be moved.
    fn coarse(i: &mut Item) {
        if let Some((_, v)) = i.fine.take() {
            unsafe {
                let _ = i.holder.RemoveVisual(&v);
                let _ = i.holder.AddVisual(&i.full.visual, true, None);
            }
        }
    }

    /// One step of what moves. False when all is still.
    fn step(&mut self, seconds: f32, leaving: bool) -> Result<bool> {
        let mut moving = !self.seen.still();
        self.seen.step(seconds);
        let far = self.seen.at.clamp(0.0, 1.0);
        unsafe {
            self.layer.back.cast::<IDCompositionVisual3>()?.SetOpacity2(far)?;
            for i in &mut self.items {
                let quiet = i.at.iter().all(|s| (s.at - s.to).abs() < 0.3 && s.speed.abs() < 8.0);
                if quiet {
                    i.at = i.at.map(|s| Spring::new(s.to));
                } else {
                    i.at.iter_mut().for_each(|s| s.step(seconds));
                    moving = true;
                }
                let [x, y, w, h] = i.at.map(|s| s.at);
                let (fw, fh) = wide(i.from);
                if quiet && !leaving && i.fine.is_none() {
                    let size = (w as i32, h as i32);
                    if let Ok(f) = Dwm::get()?.small(self.hwnd, HWND(i.window as _), i.from, size, &self.layer.dev) {
                        i.holder.RemoveVisual(&i.full.visual)?;
                        i.holder.AddVisual(&f.1, true, None)?;
                        i.fine = Some(f);
                    }
                }
                let (kx, ky) = if i.fine.is_some() { (1.0, 1.0) } else { (w / fw.max(1.0), h / fh.max(1.0)) };
                i.holder.SetTransform2(&Matrix3x2 { M11: kx, M12: 0.0, M21: 0.0, M22: ky, M31: x, M32: y })?;
                // The corners keep their size while the picture shrinks.
                round(&i.clip, w / kx, h / ky, 9.0 * self.scale / kx)?;
                if i.home.is_none() {
                    i.holder.cast::<IDCompositionVisual3>()?.SetOpacity2(far)?;
                }
            }
            self.layer.dev.Commit()?;
        }
        Ok(moving)
    }

    fn draw(&self, chosen: Option<isize>, over: Option<(isize, bool)>) -> Result<()> {
        let c = &self.layer.canvas;
        let k = self.scale;
        let (w, h) = wide(self.area);
        let all = rect(0.0, 0.0, w / k, h / k);
        // Names lie on the wallpaper, made darker, whatever the theme.
        let dark = D2D1_COLOR_F { r: 0.06, g: 0.06, b: 0.07, a: 1.0 };
        let skin = theme::skin(dark).over(dark);
        c.frame(|| {
            c.pill(all, 0.0, dark)?;
            if let Some(b) = &self.behind {
                // Cut to the shape of the monitor, as the wallpaper is.
                let size = unsafe { b.GetSize() };
                let by = (all.right / size.width).max(all.bottom / size.height);
                let (bw, bh) = (size.width * by, size.height * by);
                c.show(b, rect((all.right - bw) / 2.0, (all.bottom - bh) / 2.0, bw, bh), 1.0);
                c.pill(all, 0.0, D2D1_COLOR_F { r: 0.03, g: 0.03, b: 0.04, a: 0.5 })?;
            }
            if self.items.is_empty() {
                return c.line("No windows here", 18.0, 400, Align::Center, rect(0.0, all.bottom / 2.0 - 20.0, all.right, 40.0), faded(WHITE, 0.6));
            }
            for i in &self.items {
                let [x, y, w, h] = i.cell.map(|v| v / k);
                let on = chosen == Some(i.window);
                if on {
                    c.outline(rect(x - 5.0, y - 5.0, w + 10.0, h + 10.0), 13.0, 3.0, skin.ring(0.92))?;
                }
                let top = y - NAME;
                let mut left = x + 2.0;
                if let Some(b) = &i.icon {
                    let size = unsafe { b.GetBitmap()?.GetPixelSize() };
                    let r = rect(left, top + 5.0, 18.0, 18.0);
                    unsafe {
                        b.SetTransform(&Matrix3x2 { M11: 18.0 / size.width as f32, M12: 0.0, M21: 0.0, M22: 18.0 / size.height as f32, M31: r.left, M32: r.top });
                        c.dc.FillRectangle(&r, b);
                    }
                }
                left += 26.0;
                let here = over.filter(|o| o.0 == i.window);
                let end = x + w - if here.is_some() || on { 28.0 } else { 0.0 };
                if end - left > 12.0 {
                    c.line(&i.title, 13.0, 400, Align::Left, rect(left, top, end - left, 28.0), faded(WHITE, if on { 1.0 } else { 0.85 }))?;
                }
                if here.is_some() || on {
                    let r = cross(i.cell.map(|v| v / k));
                    let closing = here.is_some_and(|o| o.1);
                    if closing {
                        c.pill(r, 7.0, skin.bad)?;
                    }
                    c.glyph('\u{E8BB}', 9.0, r, faded(if closing { skin.on(skin.bad) } else { WHITE }, 0.95))?;
                }
            }
            Ok(())
        })
    }

    /// The window there, and whether it is its cross.
    fn at(&self, (x, y): (f32, f32)) -> Option<(isize, bool)> {
        let (x, y) = (x / self.scale, y / self.scale);
        self.items.iter().find_map(|i| {
            let cell = i.cell.map(|v| v / self.scale);
            let [cx, cy, w, h] = cell;
            inside(rect(cx, cy - NAME, w, h + NAME), x, y).then(|| (i.window, inside(cross(cell), x, y)))
        })
    }
}

/// Closes a window.
fn cross([x, y, w, _]: Spot) -> D2D_RECT_F {
    rect(x + w - 24.0, y - NAME + 2.0, 24.0, 24.0)
}

#[derive(Clone, Copy, Debug)]
enum Input {
    Key(u16),
    Move(isize, f32, f32),
    Out,
    Click(isize, f32, f32),
    Middle(isize, f32, f32),
    /// Another window has the keyboard now.
    Away,
}

thread_local! {
    static INPUT: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
}

/// Soft pixels, their width and height.
type Still = (Vec<u8>, u32, u32);

/// A wallpaper out of focus. Small, for a blur has nothing small in it.
fn soften(file: &std::path::Path) -> Result<Still> {
    let p = image::open(file)?.resize(320, 180, image::imageops::FilterType::Triangle).blur(4.0).into_rgba8();
    let (w, h) = p.dimensions();
    let mut px = p.into_raw();
    px.chunks_exact_mut(4).for_each(|c| c.swap(0, 2));
    Ok((px, w, h))
}

fn load_icons(asked: Receiver<Vec<isize>>, found: Sender<(isize, Icon)>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(all) = asked.recv() {
        for w in all {
            let h = HWND(w as _);
            let own = |s: &String| if icons::hosts(s) { icons::of_window(h) } else { None };
            if let Some(i) = icons::source(h).and_then(|s| own(&s).or_else(|| icons::load(&s, 32).ok())) {
                if found.send((w, i)).is_err() {
                    return;
                }
                wake();
            }
        }
    }
}

/// The nearest cell in that direction, also on another monitor.
fn next(cells: &[(isize, [f32; 4])], now: isize, way: Way) -> Option<isize> {
    let mid = |c: &[f32; 4]| (c[0] + c[2] / 2.0, c[1] + c[3] / 2.0);
    let (x, y) = mid(&cells.iter().find(|c| c.0 == now)?.1);
    let far = |c: &[f32; 4]| {
        let (cx, cy) = mid(c);
        let (along, aside) = match way {
            Way::Left => (x - cx, cy - y),
            Way::Right => (cx - x, cy - y),
            Way::Up => (y - cy, cx - x),
            Way::Down => (cy - y, cx - x),
        };
        (along > 4.0).then_some(along + aside.abs() * 2.5)
    };
    cells.iter().filter(|c| c.0 != now).filter_map(|c| Some((c.0, far(&c.1)?))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|c| c.0)
}

fn monitors() -> Vec<(HMONITOR, RECT)> {
    let all = platform::monitors().into_iter().filter(|m| !platform::tested() || !m.primary);
    all.map(|m| {
        let r = m.rect;
        let at = POINT { x: (r.l + r.r) / 2, y: (r.t + r.b) / 2 };
        (unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) }, RECT { left: r.l, top: r.t, right: r.r, bottom: r.b })
    }).collect()
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let me = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc), hInstance: me, lpszClassName: w!("RustPaperOverview"), hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
        });
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let (ask, asked) = channel();
    let (send, icons) = channel();
    std::thread::spawn(move || load_icons(asked, send));
    let mut known: HashMap<isize, Icon> = HashMap::new();
    let mut device = None;
    paint::warm(&mut device)?;
    let mut stills: Vec<(Rect, Still)> = Vec::new();
    let mut read: Vec<(Rect, PathBuf)> = Vec::new();
    loop {
        // While there is time.
        let now = BEHIND.lock().unwrap().clone();
        if now != read {
            stills = now.iter().filter_map(|(r, f)| Some((*r, soften(f).inspect_err(|e| log::debug!("overview: {e:#}")).ok()?))).collect();
            read = now;
        }
        if ASKED.swap(0, SeqCst) % 2 == 1 && on() {
            if let Err(e) = session(&mut device, &stills, &ask, &icons, &mut known) {
                log::warn!("overview: {e:#}");
            }
            continue;
        }
        platform::rest(u32::MAX);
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

/// From the moment it opens until it is gone.
fn session(
    device: &mut Option<ID3D11Device>, stills: &[(Rect, Still)], ask: &Sender<Vec<isize>>, icons: &Receiver<(isize, Icon)>, known: &mut HashMap<isize, Icon>,
) -> Result<()> {
    let began = Instant::now();
    let on_monitor = |all: &[HWND], m: HMONITOR| -> Vec<HWND> {
        all.iter().copied().filter(|h| unsafe { MonitorFromWindow(*h, MONITOR_DEFAULTTONEAREST) } == m).collect()
    };
    let mut windows = switcher::shown();
    let monitors = monitors();
    let mut boards = Vec::new();
    for (m, area) in &monitors {
        boards.push(Board::new(paint::warm(device)?, *m, *area, &on_monitor(&windows, *m), stills)?);
    }
    known.retain(|w, _| unsafe { IsWindow(Some(HWND(*w as _))) }.as_bool());
    let missing = |windows: &[HWND], known: &HashMap<isize, Icon>| windows.iter().map(|h| h.0 as isize).filter(|w| !known.contains_key(w)).collect::<Vec<_>>();
    let _ = ask.send(missing(&windows, known));
    INPUT.take();
    let before = platform::front();
    let mut chosen = windows.iter().map(|h| h.0 as isize).find(|w| *w == before.0 as isize);
    let mut over: Option<(isize, bool)> = None;
    let give = |boards: &mut Vec<Board>, known: &HashMap<isize, Icon>| {
        for b in boards {
            for i in b.items.iter_mut().filter(|i| i.icon.is_none()) {
                i.icon = known.get(&i.window).and_then(|p| b.layer.canvas.picture(&p.px, p.w, p.h).ok());
            }
        }
    };
    give(&mut boards, known);
    for b in &mut boards {
        b.seen.to = 1.0;
        b.draw(chosen, None)?;
        b.step(0.0, false)?;
    }
    unsafe {
        for b in &boards {
            let _ = ShowWindow(b.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(b.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        }
        if let Some(b) = boards.first().filter(|_| !platform::tested()) {
            tap::activate(b.hwnd);
        }
    }
    log::debug!("overview: {} windows after {:?}", windows.len(), began.elapsed());
    INPUT.take();
    let ours: Vec<HWND> = boards.iter().map(|b| b.hwnd).collect();
    let (mut last, mut looked) = (Instant::now(), Instant::now());
    let mut leaving = false;
    let mut redraw = false;
    loop {
        pump();
        let mut take: Option<Option<isize>> = None;
        if ASKED.swap(0, SeqCst) % 2 == 1 && !leaving {
            take = Some(None);
        }
        for i in INPUT.take() {
            if leaving {
                break;
            }
            let at = |boards: &[Board], w: isize, x, y| boards.iter().find(|b| b.hwnd.0 as isize == w).and_then(|b| b.at((x, y)));
            let mut quit = None;
            match i {
                Input::Key(k) => match VIRTUAL_KEY(k) {
                    VK_ESCAPE => take = Some(None),
                    VK_RETURN | VK_SPACE => take = Some(chosen),
                    VK_DELETE => quit = chosen,
                    k @ (VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_TAB) => {
                        let cells: Vec<(isize, Spot)> = boards.iter().flat_map(|b| b.items.iter().map(|i| {
                            let [x, y, w, h] = i.cell;
                            (i.window, [x + b.area.left as f32, y + b.area.top as f32, w, h])
                        })).collect();
                        chosen = match (chosen, k) {
                            (Some(c), VK_TAB) => {
                                let at = cells.iter().position(|x| x.0 == c).unwrap_or(0);
                                cells.get((at + 1) % cells.len().max(1)).map(|c| c.0)
                            }
                            (Some(c), k) => next(&cells, c, match k {
                                VK_LEFT => Way::Left,
                                VK_RIGHT => Way::Right,
                                VK_UP => Way::Up,
                                _ => Way::Down,
                            }).or(Some(c)),
                            (None, _) => cells.first().map(|c| c.0),
                        };
                        redraw = true;
                    }
                    _ => {}
                },
                Input::Move(w, x, y) => {
                    let now = at(&boards, w, x, y);
                    if now != over {
                        over = now;
                        chosen = now.map(|n| n.0).or(chosen);
                        redraw = true;
                    }
                }
                Input::Out => redraw |= over.take().is_some(),
                Input::Click(w, x, y) => match at(&boards, w, x, y) {
                    Some((w, true)) => quit = Some(w),
                    Some((w, false)) => take = Some(Some(w)),
                    None => take = Some(None),
                },
                Input::Middle(w, x, y) => quit = at(&boards, w, x, y).map(|a| a.0),
                Input::Away => {
                    // From one monitor to the other is no reason.
                    let front = unsafe { GetForegroundWindow() };
                    if !front.is_invalid() && !ours.contains(&front) {
                        take = Some(None);
                    }
                }
            }
            if let Some(w) = quit {
                let _ = unsafe { PostMessageW(Some(HWND(w as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                looked = Instant::now() - Duration::from_millis(200);
            }
        }
        if let Some(to) = take {
            leaving = true;
            let elsewhere = unsafe { !ours.contains(&GetForegroundWindow()) };
            let target = to.map(|w| HWND(w as _)).or(Some(before).filter(|_| !elsewhere)).filter(|h| !h.is_invalid());
            if let Some(h) = target.filter(|_| !platform::tested()) {
                tap::activate(h);
            }
            for b in &mut boards {
                b.seen.to = 0.0;
                for i in &mut b.items {
                    Board::coarse(i);
                    // Where it is now: it may have been moved meanwhile.
                    if let Some(home) = i.home {
                        i.at.iter_mut().zip(home).for_each(|(s, to)| s.to = to);
                    }
                }
                // The chosen one is in front of all others there as well.
                if let Some(i) = to.and_then(|w| b.items.iter().find(|i| i.window == w)) {
                    unsafe {
                        let _ = b.layer.root.RemoveVisual(&i.holder);
                        let _ = b.layer.root.AddVisual(&i.holder, false, None);
                    }
                }
            }
        }
        for (w, i) in icons.try_iter() {
            known.insert(w, i);
            redraw = true;
        }
        if !leaving && looked.elapsed() > Duration::from_millis(250) {
            looked = Instant::now();
            let now = switcher::shown();
            let set = |v: &[HWND]| {
                let mut v: Vec<isize> = v.iter().map(|h| h.0 as isize).collect();
                v.sort();
                v
            };
            if set(&now) != set(&windows) {
                // In the old order, or everything would change places.
                let mut all: Vec<HWND> = windows.iter().copied().filter(|h| now.contains(h)).collect();
                all.extend(now.iter().copied().filter(|h| !windows.contains(h)));
                windows = all;
                for (b, (m, _)) in boards.iter_mut().zip(&monitors) {
                    b.fill(&on_monitor(&windows, *m))?;
                }
                let _ = ask.send(missing(&windows, known));
                if chosen.is_some_and(|c| !windows.iter().any(|h| h.0 as isize == c)) {
                    chosen = None;
                }
                over = None;
                redraw = true;
            }
        }
        if redraw && !leaving {
            redraw = false;
            give(&mut boards, known);
            for b in &boards {
                b.draw(chosen, over)?;
            }
        }
        let now = Instant::now();
        let seconds = now.duration_since(last).as_secs_f32().min(0.05);
        last = now;
        let mut moving = false;
        for b in &mut boards {
            moving |= b.step(seconds, leaving)?;
        }
        if leaving && !moving {
            return Ok(());
        }
        if moving {
            let _ = unsafe { DwmFlush() };
        } else {
            unsafe { MsgWaitForMultipleObjectsEx(None, 250, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            last = Instant::now();
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp.0 & 0xffff) as i16 as f32, (lp.0 >> 16 & 0xffff) as i16 as f32);
    let id = hwnd.0 as isize;
    let i = match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => Input::Key(wp.0 as u16),
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = unsafe { TrackMouseEvent(&mut t) };
            Input::Move(id, x, y)
        }
        WM_MOUSELEAVE => Input::Out,
        WM_LBUTTONUP => Input::Click(id, x, y),
        WM_MBUTTONUP => Input::Middle(id, x, y),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => Input::Away,
        WM_CLOSE => Input::Key(VK_ESCAPE.0),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    INPUT.with_borrow_mut(|all| all.push(i));
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(windows: &[Spot], room: (f32, f32)) -> Vec<Spot> {
        let out = spread(windows, room, 1.0);
        for (n, [x, y, w, h]) in out.iter().copied().enumerate() {
            assert!(x >= 0.0 && y >= NAME && x + w <= room.0 && y + h <= room.1, "{out:?}");
            assert!((w / h - windows[n][2] / windows[n][3]).abs() < 0.1, "keeps its shape");
            for o in &out[n + 1..] {
                let apart = x + w <= o[0] || o[0] + o[2] <= x || y + h <= o[1] - NAME || o[1] + o[3] <= y - NAME;
                assert!(apart, "{out:?}");
            }
        }
        out
    }

    #[test]
    fn windows_never_overlap() {
        let room = (1920.0, 1080.0);
        check(&[[0.0, 0.0, 1920.0, 1080.0]], room);
        let out = check(&[[900.0, 0.0, 800.0, 600.0], [0.0, 100.0, 800.0, 600.0]], room);
        assert!(out[1][0] < out[0][0], "the left one stays left");
        let many: Vec<Spot> = (0..17).map(|i| [i as f32 * 60.0, i as f32 * 30.0, 500.0 + i as f32 * 80.0, 900.0 - i as f32 * 30.0]).collect();
        check(&many, room);
        assert!(spread(&[], room, 1.0).is_empty());
    }

    #[test]
    fn arrows_find_the_next_one() {
        let cells = [(1, [0.0, 0.0, 100.0, 100.0]), (2, [200.0, 0.0, 100.0, 100.0]), (3, [0.0, 200.0, 100.0, 100.0])];
        assert_eq!(next(&cells, 1, Way::Right), Some(2));
        assert_eq!(next(&cells, 1, Way::Down), Some(3));
        assert_eq!(next(&cells, 1, Way::Left), None);
        assert_eq!(next(&cells, 3, Way::Up), Some(1));
    }
}
