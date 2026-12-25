//! Liquid glass behind the taskbar.
//!
//! The desktop compositor can give us a live picture of everything behind a
//! window. A pane shows that picture a little larger and frosted, with light on
//! its edge. The compositor does all of this by itself: nothing is captured and
//! no frame is drawn here unless a pane changes its size.
//!
//! Every live picture makes the compositor draw the desktop once more at each
//! refresh. With ten of them, for a lens that bends towards its edges, a fast
//! screen lost most of its refreshes, so there is one, and only while the bar
//! is in sight. Title bars use what Windows has for them, see `shell`.

use std::time::Instant;
use std::{
    cell::Cell,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::{Common::*, *}, Direct3D11::ID3D11Device, DirectComposition::*, Dwm::*, Dxgi::IDXGIDevice, Gdi::*},
    System::{Com::*, LibraryLoader::*, Threading::GetCurrentThreadId},
    UI::{Accessibility::*, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};
use windows_core::{HRESULT, Interface, PCSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::{colors::Rgb, config, paint::{self, Canvas, WHITE, faded, rect}, platform::{self, class_name}};

#[derive(Clone, PartialEq)]
pub struct Wish {
    /// Space around the taskbar and its corners.
    pub bar: Option<(u32, u32)>,
    pub color: Rgb,
    pub look: config::Glass,
}

static WISH: Mutex<Option<Wish>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);
const WM_WISH: u32 = WM_APP + 30;
/// When a new picture is aimed again, in milliseconds after the first time.
const SETTLE: [u64; 5] = [40, 120, 300, 700, 1300];

pub fn wish(new: Wish) {
    let mut now = WISH.lock().unwrap();
    if now.as_ref() == Some(&new) {
        return;
    }
    let on = new.bar.is_some();
    *now = Some(new);
    drop(now);
    match THREAD.load(SeqCst) {
        0 if on => {
            static START: std::sync::Once = std::sync::Once::new();
            START.call_once(|| drop(std::thread::spawn(run)));
        }
        0 => {}
        id => unsafe {
            let _ = PostThreadMessageW(id, WM_WISH, WPARAM(0), LPARAM(0));
        },
    }
}

type MakePicture = unsafe extern "system" fn(HWND, *mut c_void, *mut *mut c_void, *mut isize) -> HRESULT;
type AimPicture = unsafe extern "system" fn(isize, *const HWND, u32, *const HWND, u32, *const RECT, *const SIZE, u32) -> HRESULT;
type MakeWindow =
    unsafe extern "system" fn(HWND, HWND, u32, *const DWM_THUMBNAIL_PROPERTIES, *mut c_void, *mut *mut c_void, *mut isize) -> HRESULT;

/// Functions of the compositor that have no name, only a number.
#[derive(Clone, Copy)]
pub struct Dwm {
    make: MakePicture,
    aim: AimPicture,
    window: MakeWindow,
}

impl Dwm {
    pub fn get() -> Result<Self> {
        unsafe {
            let m = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let f = |n: usize| GetProcAddress(m, PCSTR(n as *const u8)).context("this Windows cannot show glass");
            type F = unsafe extern "system" fn() -> isize;
            Ok(Self {
                make: std::mem::transmute::<F, MakePicture>(f(163)?),
                aim: std::mem::transmute::<F, AimPicture>(f(164)?),
                window: std::mem::transmute::<F, MakeWindow>(f(147)?),
            })
        }
    }
}

/// Show one window in full and all others as glass, or end that. The
/// compositor does it, as when the mouse is on a picture of Windows' taskbar.
pub fn reveal(window: HWND, above: HWND, on: bool) {
    type Reveal = unsafe extern "system" fn(u32, HWND, HWND, u32, *const RECT) -> HRESULT;
    unsafe {
        let Ok(m) = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        let Some(f) = GetProcAddress(m, PCSTR(113 as _)) else { return };
        let f: Reveal = std::mem::transmute(f);
        // 3: a window, and not the desktop.
        let r = f(on as u32, window, above, 3, std::ptr::null());
        if r.is_err() {
            log::debug!("a window could not be shown in full: {r:?}");
        }
    }
}

impl Dwm {
    /// A live picture of the part `from` of a window in this size, as a
    /// visual for `on`.
    pub fn picture(&self, on: HWND, of: HWND, from: RECT, size: (i32, i32), dev: &IDCompositionDesktopDevice) -> Result<Picture> {
        let (mut raw, mut id) = (std::ptr::null_mut(), 0);
        let p = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: RECT { left: 0, top: 0, right: size.0.max(1), bottom: size.1.max(1) },
            rcSource: from,
            opacity: 255,
            fVisible: true.into(),
            ..Default::default()
        };
        unsafe {
            (self.window)(on, of, 2, &p, dev.as_raw(), &mut raw, &mut id).ok()?;
            Ok(Picture { visual: IDCompositionVisual2::from_raw(raw), id })
        }
    }

    /// The same, much smaller than the window and still easy to read. The
    /// compositor only looks at a few of the pixels it shrinks away, and what
    /// it skips flickers. So this is the average of several pictures, each a
    /// part of a pixel beside the other. Also gives the visual to show.
    pub fn small(&self, on: HWND, of: HWND, from: RECT, size: (i32, i32), dev: &IDCompositionDesktopDevice) -> Result<(Vec<Picture>, IDCompositionVisual2)> {
        let times = (from.right - from.left) as f32 / size.0.max(1) as f32;
        let places: &[(f32, f32)] = if times < 1.7 { &[(0.0, 0.0)] } else { &[(-0.125, -0.375), (0.375, -0.125), (-0.375, 0.125), (0.125, 0.375)] };
        let mut all = Vec::new();
        unsafe {
            let holder = dev.CreateVisual()?;
            for (i, (x, y)) in places.iter().enumerate() {
                let p = self.picture(on, of, from, size, dev)?;
                let one = dev.CreateVisual()?;
                one.SetTransform2(&Matrix3x2 { M11: 1.0, M22: 1.0, M31: *x, M32: *y, ..Default::default() })?;
                // The second hides half of the first, the third a third of both.
                one.cast::<IDCompositionVisual3>()?.SetOpacity2(1.0 / (i + 1) as f32)?;
                one.AddVisual(&p.visual, true, None)?;
                holder.AddVisual(&one, false, None)?;
                all.push(p);
            }
            Ok((all, holder))
        }
    }
}

pub struct Picture {
    pub visual: IDCompositionVisual2,
    id: isize,
}

impl Drop for Picture {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.id);
        }
    }
}

/// Taken into the picture on each side, so blur has something to reach for.
const SPARE: i32 = 40;

#[derive(Clone, Copy, PartialEq)]
struct Shape {
    size: (i32, i32),
    radius: f32,
    /// From edge to edge of the screen, so only its top is an edge.
    full: bool,
    /// How much picture there is on the left and above. None from beyond the
    /// screen: that is black, and blur would spread it into the pane.
    spare: (i32, i32),
}

/// The part of the screen a pane at `at` shows.
fn behind(at: RECT, screen: RECT) -> RECT {
    RECT {
        left: (at.left - SPARE).max(screen.left),
        top: (at.top - SPARE).max(screen.top),
        right: (at.right + SPARE).min(screen.right),
        bottom: (at.bottom + SPARE).min(screen.bottom),
    }
}

/// Shared by all panes; making it takes a fifth of a second.
#[derive(Clone)]
struct Workshop {
    dwm: Dwm,
    device: ID3D11Device,
    dev: IDCompositionDesktopDevice,
}

impl Workshop {
    fn new() -> Result<Self> {
        let device = paint::device()?;
        let dev = unsafe { DCompositionCreateDevice3(&device.cast::<IDXGIDevice>()?)? };
        Ok(Self { dwm: Dwm::get()?, device, dev })
    }
}

struct Pane {
    hwnd: HWND,
    dwm: Dwm,
    dev: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    live: Option<Picture>,
    /// All of the picture, without the tint and the light in front of it.
    glass: IDCompositionVisual3,
    inner: IDCompositionVisual2,
    /// Moves the picture when the pane is not where it was aimed for.
    shift: IDCompositionVisual2,
    /// Cuts the glass out, and frosts all of it at once.
    edge: IDCompositionRectangleClip,
    blur: IDCompositionGaussianBlurEffect,
    canvas: Canvas,
    shape: Option<(Shape, config::Glass, Rgb)>,
    at: RECT,
    /// Where the pictures are aimed: the place it comes to rest at.
    rest: RECT,
    /// What is behind there.
    from: RECT,
    without: Vec<isize>,
    shown: bool,
    /// Aiming again although nothing changed, see `SETTLE`.
    /// How many of those are done, since when.
    again: usize,
    since: Instant,
}

impl Pane {
    fn new(shop: &Workshop) -> Result<Self> {
        unsafe {
            let Workshop { dwm, device, dev } = shop.clone();
            let me = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: w!("RustPaperGlass"), ..Default::default() });
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(ex, w!("RustPaperGlass"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(me.into()), None)?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            unseen(hwnd);
            let canvas = Canvas::bare(device, (8, 8), 1.0)?;
            let make3: IDCompositionDevice3 = dev.cast()?;
            let target = dev.CreateTargetForHwnd(hwnd, true)?;
            let root = dev.CreateVisual()?;
            target.SetRoot(&root)?;
            let (glass, soft) = (dev.CreateVisual()?, dev.CreateVisual()?);
            let edge = make3.CreateRectangleClip()?;
            let blur = make3.CreateGaussianBlurEffect()?;
            blur.SetBorderMode(D2D1_BORDER_MODE_HARD)?;
            glass.SetClip(&edge)?;
            soft.SetEffect(&blur.cast::<IDCompositionEffect>()?)?;
            glass.AddVisual(&soft, true, None)?;
            root.AddVisual(&glass, true, None)?;
            let (inner, shift) = (dev.CreateVisual()?, dev.CreateVisual()?);
            inner.AddVisual(&shift, true, None)?;
            soft.AddVisual(&inner, true, None)?;
            let light = dev.CreateVisual()?;
            light.SetContent(canvas.swap())?;
            root.AddVisual(&light, true, &glass)?;
            Ok(Self {
                hwnd, dwm, dev, _target: target, live: None, glass: glass.cast()?, inner, shift, edge, blur, canvas, shape: None,
                at: RECT::default(), rest: RECT::default(), from: RECT::default(), without: Vec::new(), shown: false, again: SETTLE.len(), since: Instant::now(),
            })
        }
    }

    fn hide(&mut self) {
        if std::mem::take(&mut self.shown) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    /// Put the pane at `at`, on its way to or from `rest` on `screen`.
    /// A `radius` of `None` fills it from edge to edge.
    fn show(&mut self, at: RECT, rest: RECT, screen: RECT, radius: Option<f32>, w: &Wish, without: Vec<isize>) -> Result<()> {
        let size = (at.right - at.left, at.bottom - at.top);
        let from = behind(rest, screen);
        let shape = Shape { size, radius: radius.unwrap_or(0.0), full: radius.is_none(), spare: (rest.left - from.left, rest.top - from.top) };
        let (moved, new) = (self.at != at, self.shape.as_ref() != Some(&(shape, w.look.clone(), w.color)));
        let away = self.rest != rest || self.from != from;
        // A menu or a hint that opens in front only has to be left out too.
        let covered = self.without != without;
        unsafe {
            if new {
                self.cut(shape, w).context("cut")?;
                self.shape = Some((shape, w.look.clone(), w.color));
            }
            (self.at, self.rest, self.from, self.without) = (at, rest, from, without);
            if moved || away || new || covered || self.due() {
                // What to leave out only works once the compositor has shown the
                // pane, which can take most of a second.
                let fresh = away || new;
                // Aiming is slow, so not while it slides.
                if fresh || !moved && (covered || self.due()) {
                    (self.again, self.since) = if fresh || covered { (0, Instant::now()) } else { (self.again + 1, self.since) };
                    if self.live.is_none() {
                        self.appear()?;
                    }
                    self.aim(fresh)?;
                }
                self.shift.SetOffsetX2((rest.left - at.left) as f32)?;
                self.shift.SetOffsetY2((rest.top - at.top) as f32)?;
                self.dev.Commit()?;
                let _ = SetWindowPos(self.hwnd, None, at.left, at.top, size.0, size.1, SWP_NOACTIVATE | SWP_NOZORDER);
            }
            if !self.shown {
                self.shown = true;
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                // The first time it takes a while; later only to be sure.
                self.since = Instant::now();
                self.again = if self.again < SETTLE.len() { 0 } else { SETTLE.len() - 2 };
            }
        }
        Ok(())
    }

    /// The first picture still has the pane itself in it, and jumps when that
    /// is left out. It comes in once that is over; the tint is there at once.
    unsafe fn appear(&self) -> Result<()> {
        unsafe {
            let a = self.dev.CreateAnimation()?;
            a.AddCubic(0.0, 0.0, 0.0, 0.0, 0.0)?;
            a.AddCubic(0.32, 0.0, 5.0, 0.0, 0.0)?;
            a.End(0.52, 1.0)?;
            Ok(self.glass.SetOpacity(&a)?)
        }
    }

    /// Point the live pictures at what is behind.
    fn due(&self) -> bool {
        SETTLE.get(self.again).is_some_and(|t| self.since.elapsed().as_millis() as u64 >= *t)
    }

    unsafe fn aim(&mut self, fresh: bool) -> Result<()> {
        let from = self.from;
        let hidden: Vec<HWND> = self.without.iter().map(|h| HWND(*h as _)).collect();
        let big = SIZE { cx: from.right - from.left, cy: from.bottom - from.top };
        unsafe {
            // One that is already there does not turn to another place.
            let new = if fresh || self.live.is_none() {
                let (mut raw, mut id) = (std::ptr::null_mut(), 0);
                (self.dwm.make)(self.hwnd, self.dev.as_raw(), &mut raw, &mut id).ok()?;
                Some(Picture { visual: IDCompositionVisual2::from_raw(raw), id })
            } else {
                None
            };
            let Some(id) = new.as_ref().or(self.live.as_ref()).map(|p| p.id) else { return Ok(()) };
            // Waits for the next picture of the compositor.
            (self.dwm.aim)(id, std::ptr::null(), 0, hidden.as_ptr(), hidden.len() as u32, &from, &big, 1).ok()?;
            if let Some(new) = new {
                self.shift.RemoveAllVisuals()?;
                self.shift.AddVisual(&new.visual, true, None)?;
                self.live = Some(new);
            }
        }
        Ok(())
    }

    /// Shape the lens and draw the light on its edge.
    unsafe fn cut(&mut self, s: Shape, wish: &Wish) -> Result<()> {
        let (w, h) = (s.size.0 as f32, s.size.1 as f32);
        unsafe {
            shape(&self.edge, [0.0, 0.0, w, h], s.radius)?;
            self.inner.SetTransform2(&lens((w, h), wish.look.bend, s.spare))?;
            self.blur.SetStandardDeviation2(0.6 + wish.look.frost.min(100) as f32 * 0.16)?;
        }
        let canvas = &mut self.canvas;
        canvas.resize((s.size.0 as u32, s.size.1 as u32))?;
        let c = wish.color.map(|v| v as f32 / 255.0);
        let tint = D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a: wish.look.tint.min(100) as f32 / 100.0 };
        canvas.frame(|| unsafe {
            canvas.pill(rect(0.0, 0.0, w, h), s.radius, tint)?;
            let brush = |stops: &[(f32, f32)], to: Vector2| -> Result<ID2D1LinearGradientBrush> {
                let stops: Vec<_> = stops.iter().map(|&(position, a)| D2D1_GRADIENT_STOP { position, color: faded(WHITE, a) }).collect();
                let target: &ID2D1RenderTarget = &canvas.dc;
                let stops = target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let ends = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: to };
                Ok(target.CreateLinearGradientBrush(&ends, None, &stops)?)
            };
            if s.full {
                let across = |y: f32, wide: f32, stops: &[(f32, f32)]| -> Result<()> {
                    let brush = brush(stops, Vector2 { X: w, Y: 0.0 })?;
                    canvas.dc.DrawLine(Vector2 { X: 0.0, Y: y }, Vector2 { X: w, Y: y }, &brush, wide, None);
                    Ok(())
                };
                across(0.5, 1.0, &[(0.0, 0.42), (0.35, 0.24), (0.7, 0.2), (1.0, 0.34)])?;
                return across(2.0, 2.0, &[(0.0, 0.08), (1.0, 0.06)]);
            }
            let line = |inset: f32, wide: f32, stops: &[(f32, f32)], to: Vector2| -> Result<()> {
                let brush = brush(stops, to)?;
                let r = (s.radius - inset).max(0.0);
                let shape = D2D1_ROUNDED_RECT { rect: rect(inset, inset, w - 2.0 * inset, h - 2.0 * inset), radiusX: r, radiusY: r };
                canvas.dc.DrawRoundedRectangle(&shape, &brush, wide, None);
                Ok(())
            };
            // Light from the upper left, and a weaker reflection opposite.
            line(0.5, 1.0, &[(0.0, 0.62), (0.3, 0.2), (0.7, 0.12), (1.0, 0.42)], Vector2 { X: w, Y: h * 2.0 })?;
            line(2.0, 2.0, &[(0.0, 0.16), (0.5, 0.0), (1.0, 0.07)], Vector2 { X: 0.0, Y: h })
        })
    }

}

impl Drop for Pane {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn shape(c: &IDCompositionRectangleClip, [l, t, r, b]: [f32; 4], round: f32) -> Result<()> {
    unsafe {
        c.SetLeft2(l)?;
        c.SetTop2(t)?;
        c.SetRight2(r)?;
        c.SetBottom2(b)?;
        c.SetTopLeftRadiusX2(round)?;
        c.SetTopLeftRadiusY2(round)?;
        c.SetTopRightRadiusX2(round)?;
        c.SetTopRightRadiusY2(round)?;
        c.SetBottomLeftRadiusX2(round)?;
        c.SetBottomLeftRadiusY2(round)?;
        c.SetBottomRightRadiusX2(round)?;
        c.SetBottomRightRadiusY2(round)?;
    }
    Ok(())
}

/// How the picture lies in the pane: a little larger than what is behind, as
/// under a lens.
fn lens((w, h): (f32, f32), bend: u32, spare: (i32, i32)) -> Matrix3x2 {
    let k = 1.0 + 0.35 * bend.min(100) as f32 / 100.0;
    let (cx, cy) = (w / 2.0, h / 2.0);
    // Along its length a bar would show things far from where they are.
    let kx = 1.0 + (k - 1.0) * (h / w).min(1.0);
    Matrix3x2 { M11: kx, M12: 0.0, M21: 0.0, M22: k, M31: cx - kx * (cx + spare.0 as f32), M32: cy - k * (cy + spare.1 as f32) }
}

#[repr(C)]
struct Attribute {
    kind: u32,
    data: *mut c_void,
    size: u32,
}

/// Keep one of our windows out of the pictures, or glass would show glass.
pub fn unseen(hwnd: HWND) {
    type Set = unsafe extern "system" fn(HWND, *mut Attribute) -> windows_core::BOOL;
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
        let Some(f) = GetProcAddress(user32, PCSTR(c"SetWindowCompositionAttribute".as_ptr() as _)) else { return };
        let set = std::mem::transmute::<unsafe extern "system" fn() -> isize, Set>(f);
        let mut on = 1i32;
        let _ = set(hwnd, &mut Attribute { kind: 13, data: &mut on as *mut _ as _, size: 4 });
    }
}

thread_local! {
    static DIRTY: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    let matters = match event {
        EVENT_SYSTEM_FOREGROUND => true,
        // Some window went above or below others.
        EVENT_OBJECT_REORDER => hwnd == unsafe { GetDesktopWindow() },
        _ => object == OBJID_WINDOW.0 && child == 0 && is_bar(hwnd),
    };
    if matters {
        DIRTY.set(true);
    }
}

fn is_bar(h: HWND) -> bool {
    matches!(class_name(h).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

fn bars() -> Vec<HWND> {
    let mut all = Vec::new();
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut last = None;
        while let Ok(h) = unsafe { FindWindowExW(None, last, class, None) } {
            all.push(h);
            last = Some(h);
        }
    }
    all
}

fn hook(from: u32, to: u32, process: u32) -> HWINEVENTHOOK {
    // Our own changes to the order are no news.
    unsafe { SetWinEventHook(from, to, None, Some(event), process, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) }
}

/// Whether something else is where the middle of a taskbar is, as a game in
/// full screen is.
fn covered(bar: HWND, r: RECT) -> bool {
    unsafe {
        let top = GetWindowLongPtrW(bar, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        !top && GetAncestor(WindowFromPoint(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }), GA_ROOT) != bar
    }
}

/// Whether Windows draws the title bar of this window, and not the app.
pub fn has_title(h: HWND) -> bool {
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        if !style.contains(WS_CAPTION) || style.contains(WS_CHILD) || ex.contains(WS_EX_TOOLWINDOW) {
            return false;
        }
        let mut frame = RECT::default();
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut _ as _, size_of::<RECT>() as u32).is_err() {
            return false;
        }
        let mut info = TITLEBARINFO { cbSize: size_of::<TITLEBARINFO>() as u32, ..Default::default() };
        if GetTitleBarInfo(h, &mut info).is_err() {
            return false;
        }
        let mut client = POINT::default();
        let _ = ClientToScreen(h, &mut client);
        let bottom = info.rcTitleBar.bottom;
        let high = bottom - frame.top;
        client.y >= bottom - 1 && (16..=90).contains(&high)
    }
}

struct Hooks(Vec<HWINEVENTHOOK>);

impl Drop for Hooks {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

fn process(h: HWND) -> u32 {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut id)) };
    id
}

#[derive(Default)]
struct Glass {
    shop: Option<Workshop>,
    bars: Vec<(isize, Pane)>,
    failed: bool,
    /// A taskbar is there, but something is in front of it.
    waits: bool,
}

impl Glass {
    fn update(&mut self, w: &Wish) -> Result<()> {
        if self.shop.as_ref().is_some_and(|s| unsafe { s.device.GetDeviceRemovedReason() }.is_err()) {
            log::info!("glass: the graphics driver restarted");
            *self = Self::default();
        }
        self.taskbars(w)
    }

    fn settling(&self) -> bool {
        self.bars.iter().any(|(_, p)| p.shown && p.again < SETTLE.len())
    }

    fn pane(&mut self) -> Result<Pane> {
        if self.shop.is_none() {
            self.shop = Some(Workshop::new()?);
        }
        Pane::new(self.shop.as_ref().context("no graphics device")?)
    }

    fn taskbars(&mut self, w: &Wish) -> Result<()> {
        let Some((margin, radius)) = w.bar else {
            self.bars.clear();
            return Ok(());
        };
        self.waits = false;
        let all = bars();
        self.bars.retain(|(h, _)| all.iter().any(|b| b.0 as isize == *h));
        for bar in all {
            let key = bar.0 as isize;
            if !self.bars.iter().any(|b| b.0 == key) {
                let pane = self.pane()?;
                self.bars.push((key, pane));
            }
            let Some((_, pane)) = self.bars.iter_mut().find(|b| b.0 == key) else { continue };
            let mut r = RECT::default();
            unsafe {
                let monitor = MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(monitor, &mut info);
                let there = GetWindowRect(bar, &mut r).is_ok() && IsWindowVisible(bar).as_bool();
                let m = info.rcMonitor;
                let seen = r.bottom.min(m.bottom) - r.top.max(m.top);
                // Hidden by itself, all but a thin line of it.
                let away = !there || seen < 8;
                if away || covered(bar, r) {
                    self.waits |= !away;
                    pane.hide();
                    continue;
                }
                let scale = GetDpiForWindow(bar).max(96) as f32 / 96.0;
                let (x, y) = ((margin as f32 * 2.0 * scale) as i32, (margin as f32 / 2.0 * scale) as i32);
                let at = RECT { left: r.left + x, top: r.top + y, right: r.right - x, bottom: r.bottom - y };
                let radius = (margin > 0).then(|| (radius as f32 * scale).min((at.bottom - at.top) as f32 / 2.0));
                let up = (r.bottom - m.bottom).max(0) - (m.top - r.top).max(0);
                let rest = RECT { top: at.top - up, bottom: at.bottom - up, ..at };
                pane.show(at, rest, m, radius, w, vec![key, pane.hwnd.0 as isize])?;
                // Directly below the bar, whatever comes to the front.
                if GetWindow(bar, GW_HWNDNEXT).ok() != Some(pane.hwnd) {
                    let _ = SetWindowPos(pane.hwnd, Some(bar), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
        }
        Ok(())
    }

}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), SeqCst);
        // Following the bar late would show.
        let _ = windows::Win32::System::Threading::SetThreadPriority(
            windows::Win32::System::Threading::GetCurrentThread(),
            windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
        );
        let mut g = Glass::default();
        let mut hooks: Option<(u32, Hooks)> = None;
        let mut told = Instant::now();
        loop {
            let Some(w) = WISH.lock().unwrap().clone() else { return };
            let on = w.bar.is_some() && !g.failed;
            if on {
                let explorer = bars().first().map_or(0, |b| process(*b));
                if hooks.as_ref().map(|h| h.0) != Some(explorer) {
                    let mut all = vec![
                        hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0),
                        hook(EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER, 0),
                    ];
                    if explorer != 0 {
                        all.push(hook(EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, explorer));
                        all.push(hook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, explorer));
                    }
                    hooks = Some((explorer, Hooks(all)));
                }
            } else {
                hooks = None;
            }
            if let Err(e) = g.update(&w) {
                log::warn!("glass: {e:#}");
                // The driver may have restarted; once more, then give up.
                let again = !g.bars.is_empty();
                g = Glass { failed: !again, ..Default::default() };
            }
            let wait = match on {
                true if g.settling() => 30,
                // Explorer takes a while to show its bar again or to put it in
                // front, and says nothing when it is done.
                true if told.elapsed().as_millis() < 2500 => 50,
                true if g.waits => 400,
                // Events tell everything; this is only to be sure.
                true => 4000,
                false => u32::MAX,
            };
            let until = Instant::now() + std::time::Duration::from_millis(wait as u64);
            // Most events are about things that do not matter here.
            while !DIRTY.replace(false) {
                let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
                if left == 0 {
                    break;
                }
                platform::rest(if on { left } else { u32::MAX });
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_WISH {
                        g.failed = false;
                        told = Instant::now();
                        DIRTY.set(true);
                    }
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lens_grows_from_the_middle() {
        let at = |m: Matrix3x2, y: f32| y * m.M22 + m.M32;
        let (flat, bent) = (lens((800.0, 48.0), 0, (SPARE, SPARE)), lens((800.0, 48.0), 100, (SPARE, SPARE)));
        assert_eq!((at(flat, SPARE as f32), at(flat, SPARE as f32 + 48.0)), (0.0, 48.0));
        assert!((at(bent, SPARE as f32 + 24.0) - 24.0).abs() < 1e-3 && at(bent, SPARE as f32) < -4.0);
        // It still covers the whole pane.
        assert!(at(bent, 0.0) < 0.0 && at(bent, 48.0 + 2.0 * SPARE as f32) > 48.0);
    }

    #[test]
    fn nothing_from_beyond_the_screen() {
        let screen = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let from = behind(RECT { left: 0, top: 1032, right: 1920, bottom: 1080 }, screen);
        assert_eq!(from, RECT { left: 0, top: 1032 - SPARE, right: 1920, bottom: 1080 });
        // At the bottom edge the picture still reaches the end of the pane.
        let m = lens((1920.0, 48.0), 100, (0, SPARE));
        assert!((48 + SPARE) as f32 * m.M22 + m.M32 >= 48.0 && m.M31 <= 0.0);
    }

    /// A stand-in taskbar slides in at the bottom of the monitor at `RP_AT`
    /// ("x,y,width,height"), twice, with glass behind it.
    #[test]
    #[ignore]
    fn glass_behind_a_bar() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let at: Vec<i32> = std::env::var("RP_AT").unwrap().split(',').map(|v| v.parse().unwrap()).collect();
            let (x, wide, end) = (at[0], at[2], at[1] + at[3]);
            let me = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: w!("Shell_SecondaryTrayWnd"), ..Default::default() });
            let ex = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
            let bar = CreateWindowExW(ex, w!("Shell_SecondaryTrayWnd"), None, WS_POPUP, x, end - 2, wide, 48, None, None, Some(me.into()), None).unwrap();
            let _ = SetLayeredWindowAttributes(bar, COLORREF(0), 1, LWA_ALPHA);
            let _ = ShowWindow(bar, SW_SHOWNOACTIVATE);
            let w = Wish { bar: Some(std::env::var("RP_FLOAT").map_or((0, 0), |_| (5, 22))), color: [40, 30, 30], look: config::Glass::default() };
            let mut g = Glass::default();
            let mut slide = |from: i32, to: i32, hold: u64| {
                let start = Instant::now();
                let mut slowest = 0;
                while (start.elapsed().as_millis() as u64) < 200 + hold {
                    let t = (start.elapsed().as_millis() as f32 / 200.0).min(1.0);
                    let top = end - (from as f32 + (to - from) as f32 * t) as i32;
                    let _ = SetWindowPos(bar, None, x, top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    let one = Instant::now();
                    g.update(&w).unwrap();
                    slowest = slowest.max(one.elapsed().as_millis());
                    let _ = DwmFlush();
                }
                println!("BAR {from} to {to}: slowest update {slowest} ms");
            };
            for _ in 0..2 {
                slide(2, 48, 2200);
                slide(48, 2, 300);
            }
        }
    }
}
