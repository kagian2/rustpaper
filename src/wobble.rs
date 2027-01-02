//! Windows wobble like jelly while they are dragged, and for a moment after.
//!
//! The window itself goes where Windows puts it, unseen. What one sees is a
//! live picture of it in a grid, and each crossing of that grid hangs on a
//! spring of its own. Near the mouse there is none: that part is always where
//! the hand is.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicIsize, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::{DirectComposition::*, Dwm::DwmFlush, Dxgi::IDXGIDevice},
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{Interface, w};

use crate::{
    genie::{self, Hidden},
    glass::{Dwm, Picture, unseen},
    platform,
};

/// Cells across and down.
const CELLS: usize = 5;
const POINTS: usize = CELLS + 1;
/// The farthest a crossing gets from its place, as a part of the window.
const FAR: f32 = 0.3;

/// 0 is off, 100 a lot.
static STRENGTH: AtomicU32 = AtomicU32::new(0);
/// The one that wobbles, and one that has to stop.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static STOP: AtomicIsize = AtomicIsize::new(0);
static ASK: Mutex<Option<Sender<isize>>> = Mutex::new(None);

pub fn configure(strength: u32) {
    STRENGTH.store(strength.min(100), SeqCst);
}

/// Somebody begins to drag this window.
pub fn held(window: HWND) {
    if STRENGTH.load(SeqCst) == 0 {
        return;
    }
    let mut ask = ASK.lock().unwrap();
    if ask.as_ref().is_none_or(|a| a.send(window.0 as isize).is_err()) {
        let (send, get) = channel();
        let _ = send.send(window.0 as isize);
        *ask = Some(send);
        crate::load::spawn(move || {
            if let Err(e) = run(get) {
                log::warn!("wobbly windows: {e:#}");
            }
        });
    }
}

/// Whether this one wobbles, and is unseen for that.
pub fn has(window: HWND) -> bool {
    !window.is_invalid() && WINDOW.load(SeqCst) == window.0 as isize
}

/// Something else moves this window now. It is there again when this returns.
pub fn leave(window: isize) {
    if WINDOW.load(SeqCst) != window || window == 0 {
        return;
    }
    STOP.store(window, SeqCst);
    let asked = Instant::now();
    while WINDOW.load(SeqCst) == window && asked.elapsed() < Duration::from_millis(120) {
        std::thread::sleep(Duration::from_millis(1));
    }
}

type Point = (f32, f32);

/// The crossings of a window of some size, as seen from its corner.
struct Jelly {
    size: Point,
    /// How loose each is, 0 to 1.
    loose: [f32; POINTS * POINTS],
    /// How far each is from its place, and how fast it goes.
    off: [Point; POINTS * POINTS],
    speed: [Point; POINTS * POINTS],
    strength: f32,
}

fn rest(i: usize, size: Point) -> Point {
    ((i % POINTS) as f32 / CELLS as f32 * size.0, (i / POINTS) as f32 / CELLS as f32 * size.1)
}

impl Jelly {
    /// Held at `hand`.
    fn new(size: Point, hand: Point, strength: f32) -> Self {
        let mut j = Self { size, loose: [0.0; POINTS * POINTS], off: [(0.0, 0.0); POINTS * POINTS], speed: [(0.0, 0.0); POINTS * POINTS], strength };
        j.grab(hand);
        j
    }

    /// The hand is somewhere else now.
    fn grab(&mut self, hand: Point) {
        let size = self.size;
        let long = (size.0 * size.0 + size.1 * size.1).sqrt();
        self.loose = std::array::from_fn(|i| {
            let (x, y) = rest(i, size);
            (((x - hand.0).powi(2) + (y - hand.1).powi(2)).sqrt() / long * 1.25).clamp(0.0, 1.0).powf(0.8)
        });
    }

    /// The window has moved this far, and that took `dt` seconds.
    fn step(&mut self, by: Point, dt: f32) {
        // Everything stays behind at first.
        let (wide, high) = (self.size.0 * FAR, self.size.1 * FAR);
        for o in &mut self.off {
            *o = ((o.0 - by.0).clamp(-wide, wide), (o.1 - by.1).clamp(-high, high));
        }
        let mut left = dt.clamp(0.0, 0.05);
        while left > 0.0 {
            let t = left.min(0.002);
            left -= t;
            for i in 0..self.off.len() {
                // What is farther away is slower to follow.
                let pace = 30.0 - 15.0 * self.loose[i] * (0.4 + 0.6 * self.strength);
                let (k, c) = (pace * pace, 2.0 * pace * (0.62 - 0.36 * self.strength));
                let (o, v) = (&mut self.off[i], &mut self.speed[i]);
                v.0 += (-k * o.0 - c * v.0) * t;
                v.1 += (-k * o.1 - c * v.1) * t;
                o.0 += v.0 * t;
                o.1 += v.1 * t;
            }
        }
    }

    fn at(&self, i: usize) -> Point {
        let (x, y) = rest(i, self.size);
        let much = self.loose[i] * (0.3 + 0.7 * self.strength);
        (x + self.off[i].0 * much, y + self.off[i].1 * much)
    }

    fn still(&self) -> bool {
        (0..self.off.len()).all(|i| {
            let (o, v) = (self.off[i], self.speed[i]);
            (o.0.abs().max(o.1.abs()) * self.loose[i] < 0.3) && v.0.abs().max(v.1.abs()) < 8.0
        })
    }
}

/// Row and column of what [`bend`] gives.
const ELEMENTS: [(i32, i32); 8] = [(0, 0), (1, 0), (3, 0), (0, 1), (1, 1), (3, 1), (0, 3), (1, 3)];

/// What puts a rectangle of `w` by `h` on any four corners, clockwise from the
/// top left one.
fn bend(w: f32, h: f32, [p0, p1, p2, p3]: [Point; 4]) -> [f32; 8] {
    let s = (p0.0 - p1.0 + p2.0 - p3.0, p0.1 - p1.1 + p2.1 - p3.1);
    let (d1, d2) = ((p1.0 - p2.0, p1.1 - p2.1), (p3.0 - p2.0, p3.1 - p2.1));
    let den = d1.0 * d2.1 - d2.0 * d1.1;
    let den = if den.abs() < 1e-3 { 1e-3 } else { den };
    let g = (s.0 * d2.1 - d2.0 * s.1) / den;
    let k = (d1.0 * s.1 - s.0 * d1.1) / den;
    [
        (p1.0 - p0.0 + g * p1.0) / w,
        (p3.0 - p0.0 + k * p3.0) / h,
        p0.0,
        (p1.1 - p0.1 + g * p1.1) / w,
        (p3.1 - p0.1 + k * p3.1) / h,
        p0.1,
        g / w,
        k / h,
    ]
}

struct Cell {
    _picture: Picture,
    matrix: IDCompositionMatrixTransform3D,
    size: Point,
    /// What was set last; only what changes is set again.
    was: [f32; 8],
}

struct Scene {
    dwm: Dwm,
    dev: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    over: HWND,
}

impl Drop for Scene {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.over) };
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

impl Scene {
    fn new() -> Result<Self> {
        unsafe {
            let dev: IDCompositionDesktopDevice = DCompositionCreateDevice3(&crate::paint::device()?.cast::<IDXGIDevice>()?)?;
            let me = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: w!("RustPaperWobble"), ..Default::default() });
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let over = CreateWindowExW(ex, w!("RustPaperWobble"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(me.into()), None)?;
            let _ = SetLayeredWindowAttributes(over, COLORREF(0), 255, LWA_ALPHA);
            unseen(over);
            let target = dev.CreateTargetForHwnd(over, true)?;
            let root = dev.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Self { dwm: Dwm::get()?, dev, _target: target, root, over })
        }
    }

    fn clear(&self) {
        unsafe {
            let _ = ShowWindow(self.over, SW_HIDE);
            let _ = self.root.RemoveAllVisuals();
            let _ = self.dev.Commit();
        }
    }

    fn cells(&self, window: HWND, (w, h): (i32, i32), border: (i32, i32)) -> Result<Vec<Cell>> {
        let mut all = Vec::new();
        let n = CELLS as i32;
        for (row, col) in (0..n).flat_map(|r| (0..n).map(move |c| (r, c))) {
            let (x0, x1, y0, y1) = (w * col / n, w * (col + 1) / n, h * row / n, h * (row + 1) / n);
            // They overlap a little, or lines show between them.
            let (mx, my) = (if col + 1 < n { 2 } else { 0 }, if row + 1 < n { 2 } else { 0 });
            let from = RECT { left: border.0 + x0, top: border.1 + y0, right: border.0 + x1 + mx, bottom: border.1 + y1 + my };
            unsafe {
                let picture = self.dwm.picture(self.over, window, from, (x1 - x0 + mx, y1 - y0 + my), &self.dev)?;
                let holder = self.dev.CreateVisual()?;
                holder.AddVisual(&picture.visual, true, None)?;
                let matrix = self.dev.CreateMatrixTransform3D()?;
                holder.SetEffect(&matrix)?;
                holder.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
                self.root.AddVisual(&holder, false, None)?;
                all.push(Cell { _picture: picture, matrix, size: ((x1 - x0) as f32, (y1 - y0) as f32), was: [f32::NAN; 8] });
            }
        }
        Ok(all)
    }

    fn pose(&self, cells: &mut [Cell], jelly: &Jelly, (x, y): Point) -> Result<()> {
        let put = |i: usize| {
            let p = jelly.at(i);
            (p.0 + x, p.1 + y)
        };
        for (i, c) in cells.iter_mut().enumerate() {
            let a = i / CELLS * POINTS + i % CELLS;
            let m = bend(c.size.0, c.size.1, [put(a), put(a + 1), put(a + POINTS + 1), put(a + POINTS)]);
            for (k, (row, col)) in ELEMENTS.into_iter().enumerate() {
                if c.was[k] != m[k] {
                    unsafe { c.matrix.SetMatrixElement2(row, col, m[k])? };
                }
            }
            c.was = m;
        }
        Ok(unsafe { self.dev.Commit()? })
    }
}

fn run(asks: Receiver<isize>) -> Result<()> {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut scene: Option<Scene> = None;
    let mut next = None;
    loop {
        match next.take().map_or_else(|| asks.recv_timeout(Duration::from_secs(20)), Ok) {
            Ok(window) => {
                let s = match scene.take() {
                    Some(s) => s,
                    None => Scene::new()?,
                };
                let h = HWND(window as _);
                STOP.store(0, SeqCst);
                let done = wobble(&s, h, &asks);
                WINDOW.store(0, SeqCst);
                s.clear();
                match done {
                    Ok(other) => (scene, next) = (Some(s), other),
                    Err(e) => {
                        log::debug!("a window does not wobble: {e:#}");
                        scene = Some(s);
                    }
                }
            }
            // Nothing is kept that is not needed.
            Err(RecvTimeoutError::Timeout) => scene = None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }
}

fn pressed(h: HWND) -> bool {
    platform::held(h) || unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 }
}

/// Gives another window that was taken before this one came to rest.
fn wobble(s: &Scene, h: HWND, asks: &Receiver<isize>) -> Result<Option<isize>> {
    let mut first = genie::place(h).context("not there")?;
    let wide = |p: &genie::Place| (p.seen.right - p.seen.left, p.seen.bottom - p.seen.top);
    let size = |p: &genie::Place| (p.all.right - p.all.left, p.all.bottom - p.all.top);
    // One that fills the screen gets its usual size when it is pulled away.
    let mut full = unsafe { IsZoomed(h) }.as_bool();
    // A click is no reason, and neither is a new size.
    let began = Instant::now();
    loop {
        let mut p = genie::place(h).context("gone")?;
        if full && !unsafe { IsZoomed(h) }.as_bool() {
            // Where one sees it is told a little late.
            std::thread::sleep(Duration::from_millis(40));
            full = false;
            p = genie::place(h).context("gone")?;
            first = p;
            break;
        }
        ensure!(size(&p) == size(&first), "it changes its size");
        if p.all != first.all {
            break;
        }
        ensure!(pressed(h) || began.elapsed() < Duration::from_millis(60), "only a click");
        std::thread::sleep(Duration::from_millis(3));
    }
    let (w, tall) = wide(&first);
    ensure!(!full && w > 120 && tall > 80, "too small");
    ensure!(!genie::moving(h.0 as isize), "something else moves it");
    let hand = |p: &genie::Place| {
        let mut mouse = POINT::default();
        let _ = unsafe { GetCursorPos(&mut mouse) };
        ((mouse.x - p.all.left - first.border.0).clamp(0, w) as f32, (mouse.y - p.all.top - first.border.1).clamp(0, tall) as f32)
    };
    let mut jelly = Jelly::new((w as f32, tall as f32), hand(&genie::place(h).context("gone")?), STRENGTH.load(SeqCst) as f32 / 100.0);
    let all = unsafe {
        let m = |i| GetSystemMetrics(i);
        (m(SM_XVIRTUALSCREEN), m(SM_YVIRTUALSCREEN), m(SM_CXVIRTUALSCREEN), m(SM_CYVIRTUALSCREEN))
    };
    // Where one sees it is told late; where it is, at once.
    let spot = |p: &genie::Place| ((p.all.left + first.border.0 - all.0) as f32, (p.all.top + first.border.1 - all.1) as f32);
    let mut cells = s.cells(h, (w, tall), first.border)?;
    let mut at = spot(&genie::place(h).context("gone")?);
    s.pose(&mut cells, &jelly, at)?;
    unsafe {
        SetWindowPos(s.over, Some(HWND_TOPMOST), all.0, all.1, all.2, all.3, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
        let _ = DwmFlush();
    }
    WINDOW.store(h.0 as isize, SeqCst);
    let hidden = Hidden::new(h)?;
    let mut last = Instant::now();
    let mut quiet = None;
    let result = (|| {
        loop {
            let _ = unsafe { DwmFlush() };
            let Some(p) = genie::place(h) else { return Ok(None) };
            if STOP.load(SeqCst) == h.0 as isize || size(&p) != size(&first) || unsafe { IsZoomed(h).as_bool() || !IsWindowVisible(h).as_bool() } {
                return Ok(None);
            }
            match asks.try_recv() {
                // Taken again, maybe somewhere else.
                Ok(again) if again == h.0 as isize => {
                    jelly.grab(hand(&p));
                    quiet = None;
                }
                Ok(other) => return Ok(Some(other)),
                Err(_) => {}
            }
            let now = Instant::now();
            let to = spot(&p);
            jelly.step((to.0 - at.0, to.1 - at.1), (now - last).as_secs_f32());
            (at, last) = (to, now);
            let still = jelly.still();
            if !still || quiet.is_none() {
                s.pose(&mut cells, &jelly, at)?;
                quiet = still.then_some(now);
            } else if !pressed(h) {
                return Ok(None);
            } else {
                // Held, but not moved.
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    })();
    // The real one is there before its picture goes.
    drop(hidden);
    let _ = unsafe { DwmFlush() };
    let _ = unsafe { DwmFlush() };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bent_picture_has_its_corners_there() {
        let to = [(10.0, 20.0), (230.0, 5.0), (250.0, 180.0), (-5.0, 160.0)];
        let m = bend(200.0, 150.0, to);
        for ((x, y), want) in [(0.0, 0.0), (200.0, 0.0), (200.0, 150.0), (0.0, 150.0)].into_iter().zip(to) {
            let far = x * m[6] + y * m[7] + 1.0;
            let got = ((x * m[0] + y * m[1] + m[2]) / far, (x * m[3] + y * m[4] + m[5]) / far);
            assert!((got.0 - want.0).abs() < 0.05 && (got.1 - want.1).abs() < 0.05, "{got:?} not {want:?}");
        }
    }

    #[test]
    fn jelly_lags_behind_and_comes_to_rest() {
        for strength in [0.1, 0.5, 1.0] {
            let mut j = Jelly::new((800.0, 600.0), (400.0, 10.0), strength);
            for _ in 0..30 {
                j.step((12.0, 3.0), 0.004);
            }
            let low = POINTS * POINTS - 1;
            assert!(j.at(low).0 < 795.0, "{strength}: {:?}", j.at(low));
            // What the hand holds hardly moves.
            let held = POINTS / 2;
            assert!((j.at(held).0 - rest(held, j.size).0).abs() < 45.0);
            let mut took = 0;
            while !j.still() {
                j.step((0.0, 0.0), 0.004);
                took += 1;
                assert!(took < 400, "{strength} never rests");
            }
            assert!((j.at(low).0 - 800.0).abs() < 1.0 && took > 20, "{strength} {took}");
        }
    }

    /// A window of our own on the second monitor is moved as if dragged.
    #[test]
    #[ignore]
    fn film_of_a_wobbling_window() {
        use crate::{geom::Rect, snip};
        use windows_core::HSTRING;
        unsafe {
            use windows::Win32::UI::HiDpi::*;
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            let m = platform::monitors().into_iter().find(|m| !m.primary).expect("a second monitor").rect;
            let look = Rect::new(m.l + 700, m.t + 150, m.l + 2100, m.t + 1050);
            let (lw, lh) = (look.w() as u32, look.h() as u32);
            let ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let back = CreateWindowExW(ex | WS_EX_TOPMOST, w!("STATIC"), None, WS_POPUP | WS_VISIBLE | WINDOW_STYLE(5), look.l, look.t, lw as i32, lh as i32, None, None, None, None).unwrap();
            let text = HSTRING::from("The quick brown fox jumps over the lazy dog. ".repeat(60));
            let (x, y) = (look.l + 100, look.t + 100);
            let win = CreateWindowExW(ex | WS_EX_TOPMOST, w!("STATIC"), &text, WS_OVERLAPPEDWINDOW | WS_VISIBLE, x, y, 640, 420, None, None, None, None).unwrap();
            let pump = || {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            };
            configure(70);
            platform::hold(Some(win));
            held(win);
            let began = Instant::now();
            let mut film = Vec::new();
            let filming = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let on = filming.clone();
            let camera = std::thread::spawn(move || {
                while on.load(SeqCst) {
                    film.push((began.elapsed().as_millis(), snip::copy(look).unwrap()));
                    std::thread::sleep(Duration::from_millis(5));
                }
                film
            });
            let (mut steps, mut slow, mut seen) = (0, 0, false);
            while began.elapsed() < Duration::from_millis(2200) {
                let t = began.elapsed().as_secs_f32();
                if t > 0.15 && t < 0.6 {
                    let go = ((t - 0.15) / 0.45).clamp(0.0, 1.0);
                    let go = go * go * (3.0 - 2.0 * go);
                    let _ = SetWindowPos(win, None, x + (560.0 * go) as i32, y + (200.0 * go) as i32, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
                } else if t >= 0.6 {
                    platform::hold(None);
                }
                seen |= WINDOW.load(SeqCst) == win.0 as isize;
                let b = Instant::now();
                pump();
                std::thread::sleep(Duration::from_millis(4));
                steps += 1;
                slow += (b.elapsed() > Duration::from_millis(20)) as u32;
            }
            filming.store(false, SeqCst);
            let film = camera.join().unwrap();
            println!("{} pictures, {steps} steps, {slow} slow", film.len());
            let mut sheet = image::RgbaImage::new(4 * lw / 2, 2 * lh / 2);
            for n in 0..8u32 {
                let want = [100u128, 300, 400, 500, 620, 700, 850, 1800][n as usize];
                let (_, px) = film.iter().min_by_key(|f| f.0.abs_diff(want)).unwrap();
                for (u, v) in (0..lh / 2).flat_map(|v| (0..lw / 2).map(move |u| (u, v))) {
                    let i = ((v * 2 * lw + u * 2) * 4) as usize;
                    sheet.put_pixel(n % 4 * lw / 2 + u, n / 4 * lh / 2 + v, image::Rgba([px[i + 2], px[i + 1], px[i], 255]));
                }
            }
            sheet.save(dir.join("wobble.png")).unwrap();
            let still_hidden = GetWindowLongPtrW(win, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0;
            let over = WINDOW.load(SeqCst);
            let _ = DestroyWindow(win);
            let _ = DestroyWindow(back);
            assert!(seen && over == 0 && !still_hidden, "{seen} {over} {still_hidden}");
        }
    }
}
