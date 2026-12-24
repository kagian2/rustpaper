//! Liquid glass behind the taskbar and on title bars.
//!
//! The desktop compositor can give us a live picture of everything behind a
//! window. A pane shows that picture several times, each one cut a little
//! smaller and stretched a little less, which bends it towards the edges like
//! thick glass. The compositor does all of this by itself: nothing is captured
//! and no frame is drawn here unless a pane changes its size.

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

use crate::{colors::Rgb, config, genie, paint::{self, Canvas, WHITE, faded, rect}, platform::{self, class_name}, shell};

/// What title bars are painted with below the glass; the glass shows only
/// what is brighter, which is their text and buttons.
pub const TITLE: Rgb = [14, 14, 16];

#[derive(Clone, PartialEq)]
pub struct Wish {
    /// Space around the taskbar and its corners.
    pub bar: Option<(u32, u32)>,
    pub titles: bool,
    pub color: Rgb,
    pub look: config::Glass,
}

static WISH: Mutex<Option<Wish>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);
const WM_WISH: u32 = WM_APP + 30;
const WM_WAKE: u32 = WM_APP + 31;
/// When a new picture is aimed again, in milliseconds after the first time.
const SETTLE: [u64; 5] = [40, 120, 300, 700, 1300];

/// A window starts or ends an animation: its title goes, or comes back.
pub fn wake() {
    let id = THREAD.load(SeqCst);
    if id != 0 {
        unsafe {
            let _ = PostThreadMessageW(id, WM_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn wish(new: Wish) {
    let mut now = WISH.lock().unwrap();
    if now.as_ref() == Some(&new) {
        return;
    }
    let on = new.bar.is_some() || new.titles;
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

impl Dwm {
    /// A live picture of the part `from` of a window, as a visual for `on`.
    pub fn picture(&self, on: HWND, of: HWND, from: RECT, dev: &IDCompositionDesktopDevice) -> Result<Picture> {
        let (mut raw, mut id) = (std::ptr::null_mut(), 0);
        let p = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: RECT { left: 0, top: 0, right: from.right - from.left, bottom: from.bottom - from.top },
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

const RINGS: usize = 10;
/// Taken into the picture on each side, so blur has something to reach for.
const SPARE: i32 = 40;

struct Ring {
    live: Option<Picture>,
    /// Moves the picture when the pane is not where it was aimed for.
    shift: IDCompositionVisual2,
    inner: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
}

/// Which corners are round: the whole shape, or only its top.
#[derive(Clone, Copy, PartialEq)]
struct Shape {
    size: (i32, i32),
    radius: f32,
    top_only: bool,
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
    root: IDCompositionVisual2,
    rings: Vec<Ring>,
    /// Cuts the glass out, and frosts all of it at once.
    edge: IDCompositionRectangleClip,
    blur: IDCompositionGaussianBlurEffect,
    canvas: Canvas,
    light: IDCompositionVisual2,
    /// The title bar whose text shows on the glass.
    text: Option<(HWND, RECT, Picture, IDCompositionVisual2)>,
    shape: Option<(Shape, config::Glass, Rgb)>,
    at: RECT,
    /// Where the pictures are aimed: the place it comes to rest at.
    rest: RECT,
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
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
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
            let mut rings = Vec::new();
            let mut last: Option<IDCompositionVisual> = None;
            for _ in 0..RINGS {
                let (outer, inner, shift) = (dev.CreateVisual()?, dev.CreateVisual()?, dev.CreateVisual()?);
                inner.AddVisual(&shift, true, None)?;
                let clip = make3.CreateRectangleClip()?;
                outer.SetClip(&clip)?;
                outer.AddVisual(&inner, true, None)?;
                soft.AddVisual(&outer, true, last.as_ref())?;
                last = Some(outer.cast()?);
                rings.push(Ring { live: None, inner, shift, clip });
            }
            let light = dev.CreateVisual()?;
            light.SetContent(canvas.swap())?;
            root.AddVisual(&light, true, &glass)?;
            Ok(Self {
                hwnd, dwm, dev, _target: target, root, rings, edge, blur, canvas, light, text: None, shape: None,
                at: RECT::default(), rest: RECT::default(), without: Vec::new(), shown: false, again: SETTLE.len(), since: Instant::now(),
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

    /// Put the pane at `at`, on its way to or from `rest`.
    fn show(&mut self, at: RECT, rest: RECT, radius: f32, title: Option<HWND>, w: &Wish, without: Vec<isize>) -> Result<()> {
        let size = (at.right - at.left, at.bottom - at.top);
        let shape = Shape { size, radius, top_only: title.is_some() };
        let (moved, new) = (self.at != at,  self.shape.as_ref() != Some(&(shape, w.look.clone(), w.color)));
        let away = self.rest != rest || self.without != without;
        unsafe {
            if new {
                self.cut(shape, w).context("cut")?;
                self.shape = Some((shape, w.look.clone(), w.color));
            }
            let old = self.text.as_ref().map(|t| (t.0, t.1.right - t.1.left, t.1.bottom - t.1.top));
            let relabel = old != title.map(|t| (t, size.0, size.1));
            (self.at, self.rest, self.without) = (at, rest, without);
            if relabel {
                self.label(title)?;
            }
            if moved || away || new || relabel || self.due() {
                // What to leave out only works once the compositor has shown the
                // pane, which can take most of a second.
                let fresh = away || new || relabel;
                // Aiming is slow, so not while it slides.
                if fresh || !moved && self.due() {
                    (self.again, self.since) = if fresh { (0, Instant::now()) } else { (self.again + 1, self.since) };
                    self.aim(fresh)?;
                }
                for r in &self.rings {
                    r.shift.SetOffsetX2((rest.left - at.left) as f32)?;
                    r.shift.SetOffsetY2((rest.top - at.top) as f32)?;
                }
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

    /// Point the live pictures at what is behind.
    fn due(&self) -> bool {
        SETTLE.get(self.again).is_some_and(|t| self.since.elapsed().as_millis() as u64 >= *t)
    }

    unsafe fn aim(&mut self, fresh: bool) -> Result<()> {
        let (at, size) = (self.rest, (self.at.right - self.at.left, self.at.bottom - self.at.top));
        let hidden: Vec<HWND> = self.without.iter().map(|h| HWND(*h as _)).collect();
        let from = RECT { left: at.left - SPARE, top: at.top - SPARE, right: at.right + SPARE, bottom: at.bottom + SPARE };
        let big = SIZE { cx: size.0 + 2 * SPARE, cy: size.1 + 2 * SPARE };
        unsafe {
            let mut new = Vec::new();
            if fresh {
                // One that is already there does not turn to another place, so
                // each gets a new one.
                for _ in &self.rings {
                    let (mut raw, mut id) = (std::ptr::null_mut(), 0);
                    (self.dwm.make)(self.hwnd, self.dev.as_raw(), &mut raw, &mut id).ok()?;
                    new.push(Picture { visual: IDCompositionVisual2::from_raw(raw), id });
                }
            }
            // Each call waits for the next picture of the compositor.
            let ids: Vec<isize> = if fresh { new.iter().map(|p| p.id).collect() } else { self.rings.iter().filter_map(|r| Some(r.live.as_ref()?.id)).collect() };
            for id in ids {
                (self.dwm.aim)(id, std::ptr::null(), 0, hidden.as_ptr(), hidden.len() as u32, &from, &big, 1).ok()?;
            }
            for (r, new) in self.rings.iter_mut().zip(new) {
                r.shift.RemoveAllVisuals()?;
                r.shift.AddVisual(&new.visual, true, None)?;
                r.live = Some(new);
            }
        }
        Ok(())
    }

    /// Shape the lens and draw the light on its edge.
    unsafe fn cut(&mut self, s: Shape, wish: &Wish) -> Result<()> {
        let (w, h) = (s.size.0 as f32, s.size.1 as f32);
        for (k, r) in self.rings.iter().enumerate() {
            let (outline, m) = ring(k, (w, h), wish.look.bend, s.top_only);
            // The outermost goes on past the edge, for the blur to use.
            let more = if k == 0 { SPARE as f32 / 2.0 } else { 0.0 };
            let [l, t, right, b] = outline;
            unsafe {
                shape(&r.clip, [l - more, t - more, right + more, b + more], (s.radius - l).max(0.0) + more, s.top_only)?;
                r.inner.SetTransform2(&m)?;
            }
        }
        unsafe {
            shape(&self.edge, [0.0, 0.0, w, h], s.radius, s.top_only)?;
            // A little always, so the steps of the lens do not show.
            self.blur.SetStandardDeviation2(0.6 + wish.look.frost.min(100) as f32 * 0.16)?;
        }
        let canvas = &mut self.canvas;
        canvas.resize((s.size.0 as u32, s.size.1 as u32))?;
        let c = wish.color.map(|v| v as f32 / 255.0);
        let tint = D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a: wish.look.tint.min(100) as f32 / 100.0 };
        canvas.frame(|| unsafe {
            // Without round lower corners the shape simply goes on below.
            let tall = if s.top_only { h + s.radius + 4.0 } else { h };
            canvas.pill(rect(0.0, 0.0, w, tall), s.radius, tint)?;
            let line = |inset: f32, wide: f32, stops: &[(f32, f32)], to: Vector2| -> Result<()> {
                let stops: Vec<_> = stops.iter().map(|&(position, a)| D2D1_GRADIENT_STOP { position, color: faded(WHITE, a) }).collect();
                let target: &ID2D1RenderTarget = &canvas.dc;
                let stops = target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let ends = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: to };
                let brush = target.CreateLinearGradientBrush(&ends, None, &stops)?;
                let r = (s.radius - inset).max(0.0);
                let shape = D2D1_ROUNDED_RECT { rect: rect(inset, inset, w - 2.0 * inset, tall - 2.0 * inset), radiusX: r, radiusY: r };
                canvas.dc.DrawRoundedRectangle(&shape, &brush, wide, None);
                Ok(())
            };
            // Light from the upper left, and a weaker reflection opposite.
            line(0.5, 1.0, &[(0.0, 0.62), (0.3, 0.2), (0.7, 0.12), (1.0, 0.42)], Vector2 { X: w, Y: h * 2.0 })?;
            line(2.0, 2.0, &[(0.0, 0.16), (0.5, 0.0), (1.0, 0.07)], Vector2 { X: 0.0, Y: tall })
        })
    }

    /// Lift the text and buttons of a window's title bar onto the glass.
    unsafe fn label(&mut self, of: Option<HWND>) -> Result<()> {
        unsafe {
            if let Some((_, _, _, v)) = self.text.take() {
                let _ = self.root.RemoveVisual(&v);
            }
            let Some(of) = of else { return Ok(()) };
            // The picture counts from the invisible border around the window.
            let mut all = RECT::default();
            GetWindowRect(of, &mut all)?;
            let (x, y) = (self.at.left - all.left, self.at.top - all.top);
            let from = RECT { left: x, top: y, right: x + self.at.right - self.at.left, bottom: y + self.at.bottom - self.at.top };
            let live = self.dwm.picture(self.hwnd, of, from, &self.dev)?;
            let holder = self.dev.CreateVisual()?;
            holder.AddVisual(&live.visual, true, None)?;
            let matrix = self.dev.cast::<IDCompositionDevice3>()?.CreateColorMatrixEffect()?;
            // Bright becomes solid, the color below becomes clear.
            let base = TITLE.iter().map(|v| *v as f32 / 255.0).sum::<f32>();
            let (gain, up) = (0.62, 1.9);
            let m = D2D_MATRIX_5X4_F {
                Anonymous: D2D_MATRIX_5X4_F_0 {
                    m: [up, 0., 0., gain, 0., up, 0., gain, 0., 0., up, gain, 0., 0., 0., 0., 0., 0., 0., -(base + 0.03) * gain],
                },
            };
            matrix.SetMatrix(&m)?;
            matrix.SetClampOutput(true)?;
            holder.SetEffect(&matrix.cast::<IDCompositionEffect>()?)?;
            self.root.AddVisual(&holder, true, &self.light)?;
            self.text = Some((of, from, live, holder));
        }
        Ok(())
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn shape(c: &IDCompositionRectangleClip, [l, t, r, b]: [f32; 4], round: f32, top_only: bool) -> Result<()> {
    let low = if top_only { 0.0 } else { round };
    unsafe {
        c.SetLeft2(l)?;
        c.SetTop2(t)?;
        c.SetRight2(r)?;
        c.SetBottom2(b)?;
        c.SetTopLeftRadiusX2(round)?;
        c.SetTopLeftRadiusY2(round)?;
        c.SetTopRightRadiusX2(round)?;
        c.SetTopRightRadiusY2(round)?;
        c.SetBottomLeftRadiusX2(low)?;
        c.SetBottomLeftRadiusY2(low)?;
        c.SetBottomRightRadiusX2(low)?;
        c.SetBottomRightRadiusY2(low)?;
    }
    Ok(())
}

/// Outline of ring `k` from the edge inwards, and how the picture lies in it.
fn ring(k: usize, (w, h): (f32, f32), bend: u32, top_only: bool) -> ([f32; 4], Matrix3x2) {
    let t = k as f32 / (RINGS - 1) as f32;
    let deep = (h * 0.32).min(18.0);
    let (inset, shift) = (deep * t, h * 0.45 * bend.min(100) as f32 / 100.0 * (1.0 - t) * (1.0 - t));
    let low = if top_only { inset * 0.5 } else { inset };
    let outline = [inset, inset, w - inset, h - low];
    let (cx, cy) = (w / 2.0, h / 2.0);
    // At its outline a ring shows what lies `shift` further in.
    let scale = |half: f32| (half - inset).max(1.0) / (half - inset - shift).max(half * 0.12).max(1.0);
    let (sx, sy) = (scale(cx), scale(cy));
    let spare = SPARE as f32;
    let m = Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: cx - sx * (cx + spare), M32: cy - sy * (cy + spare) };
    (outline, m)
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
    static FRONT: Cell<isize> = const { Cell::new(0) };
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let ours = event != EVENT_OBJECT_LOCATIONCHANGE || hwnd.0 as isize == FRONT.get() || is_bar(hwnd);
    if ours {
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

fn hook(event_: u32, process: u32) -> HWINEVENTHOOK {
    unsafe { SetWinEventHook(event_, event_, None, Some(event), process, 0, WINEVENT_OUTOFCONTEXT) }
}

/// The title bar of a window on the screen, as far as one sees it. `None`
/// where the app draws its own.
fn title_bar(h: HWND) -> Option<RECT> {
    unsafe {
        if h.is_invalid() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let style = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        if !style.contains(WS_CAPTION) || style.contains(WS_CHILD) || ex.contains(WS_EX_TOOLWINDOW) {
            return None;
        }
        let mut frame = RECT::default();
        DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut _ as _, size_of::<RECT>() as u32).ok()?;
        let mut info = TITLEBARINFO { cbSize: size_of::<TITLEBARINFO>() as u32, ..Default::default() };
        GetTitleBarInfo(h, &mut info).ok()?;
        let mut client = POINT::default();
        let _ = ClientToScreen(h, &mut client);
        let bottom = info.rcTitleBar.bottom;
        let high = bottom - frame.top;
        if client.y < bottom - 1 || !(16..=90).contains(&high) || frame.right - frame.left < 120 {
            return None;
        }
        Some(RECT { bottom, ..frame })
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
    title: Option<Pane>,
    followed: u32,
    follow: Option<Hooks>,
    failed: bool,
}

impl Glass {
    fn update(&mut self, w: &Wish) -> Result<()> {
        if self.shop.as_ref().is_some_and(|s| unsafe { s.device.GetDeviceRemovedReason() }.is_err()) {
            log::info!("glass: the graphics driver restarted");
            *self = Self::default();
        }
        self.taskbars(w)?;
        self.title(w)
    }

    fn settling(&self) -> bool {
        self.bars.iter().map(|b| &b.1).chain(&self.title).any(|p| p.shown && p.again < SETTLE.len())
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
                if !there || seen < 8 {
                    pane.hide();
                    continue;
                }
                let scale = GetDpiForWindow(bar).max(96) as f32 / 96.0;
                let (x, y) = ((margin as f32 * 2.0 * scale) as i32, (margin as f32 / 2.0 * scale) as i32);
                let at = RECT { left: r.left + x, top: r.top + y, right: r.right - x, bottom: r.bottom - y };
                let radius = (radius as f32 * scale).min((at.bottom - at.top) as f32 / 2.0);
                let up = (r.bottom - m.bottom).max(0) - (m.top - r.top).max(0);
                let rest = RECT { top: at.top - up, bottom: at.bottom - up, ..at };
                pane.show(at, rest, radius, None, w, vec![key, pane.hwnd.0 as isize])?;
                if GetWindow(bar, GW_HWNDNEXT).ok() != Some(pane.hwnd) {
                    let _ = SetWindowPos(pane.hwnd, Some(bar), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
        }
        Ok(())
    }

    fn title(&mut self, w: &Wish) -> Result<()> {
        if !w.titles {
            self.title = None;
            self.follow = None;
            return Ok(());
        }
        let front = platform::front();
        FRONT.set(front.0 as isize);
        let id = process(front);
        if self.followed != id || self.follow.is_none() {
            self.followed = id;
            self.follow = Some(Hooks(if id == 0 { vec![] } else { vec![hook(EVENT_OBJECT_LOCATIONCHANGE, id)] }));
        }
        let bar = title_bar(front);
        let bar = bar.filter(|_| genie::moving() != front.0 as isize && id != std::process::id() && !shell::dragged(front));
        let Some(at) = bar else {
            if let Some(p) = &mut self.title {
                p.hide();
            }
            return Ok(());
        };
        if self.title.is_none() {
            self.title = Some(self.pane()?);
        }
        let Some(pane) = &mut self.title else { return Ok(()) };
        unsafe {
            // Everything in front of the window is not behind the glass.
            let mut without = vec![front.0 as isize, pane.hwnd.0 as isize];
            let mut h = front;
            while let Ok(above) = GetWindow(h, GW_HWNDPREV)
                && without.len() < 200
            {
                if IsWindowVisible(above).as_bool() && above != pane.hwnd {
                    without.push(above.0 as isize);
                }
                h = above;
            }
            let scale = GetDpiForWindow(front).max(96) as f32 / 96.0;
            let round = if IsZoomed(front).as_bool() { 0.0 } else { 8.0 * scale };
            pane.show(at, at, round, Some(front), w, without)?;
            // Right above the window, below everything that was above it.
            if GetWindow(front, GW_HWNDPREV).ok() != Some(pane.hwnd) {
                let above = GetWindow(front, GW_HWNDPREV).unwrap_or(HWND_TOP);
                let _ = SetWindowPos(pane.hwnd, Some(above), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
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
        // Following a dragged window late would show.
        let _ = windows::Win32::System::Threading::SetThreadPriority(
            windows::Win32::System::Threading::GetCurrentThread(),
            windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
        );
        let mut g = Glass::default();
        let mut hooks: Option<(u32, Hooks)> = None;
        loop {
            let Some(w) = WISH.lock().unwrap().clone() else { return };
            let on = (w.bar.is_some() || w.titles) && !g.failed;
            if on {
                let explorer = bars().first().map_or(0, |b| process(*b));
                if hooks.as_ref().map(|h| h.0) != Some(explorer) {
                    let mut all = vec![hook(EVENT_SYSTEM_FOREGROUND, 0), hook(EVENT_SYSTEM_MINIMIZESTART, 0)];
                    if explorer != 0 {
                        all.push(hook(EVENT_OBJECT_LOCATIONCHANGE, explorer));
                    }
                    hooks = Some((explorer, Hooks(all)));
                }
            } else {
                hooks = None;
            }
            if let Err(e) = g.update(&w) {
                log::warn!("glass: {e:#}");
                // The driver may have restarted; once more, then give up.
                let again = !g.bars.is_empty() || g.title.is_some();
                g = Glass { failed: !again, ..Default::default() };
            }
            let wait = match on {
                _ if genie::moving() != 0 => 15,
                true if g.settling() => 30,
                true if g.title.is_some() && shell::dragged(platform::front()) => 60,
                true => 200,
                false => u32::MAX,
            };
            let until = Instant::now() + std::time::Duration::from_millis(wait as u64);
            // Most events are about things that do not matter here.
            while !DIRTY.replace(false) {
                let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
                if left == 0 {
                    break;
                }
                MsgWaitForMultipleObjectsEx(None, if on { left } else { u32::MAX }, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_WISH {
                        g.failed = false;
                    }
                    if matches!(msg.message, WM_WISH | WM_WAKE) {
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
    fn the_middle_is_flat_and_the_edge_bends() {
        let size = (800.0, 48.0);
        let (outline, m) = ring(RINGS - 1, size, 60, false);
        assert!((m.M11 - 1.0).abs() < 1e-4 && (m.M22 - 1.0).abs() < 1e-4);
        assert_eq!((m.M31, m.M32), (-(SPARE as f32), -(SPARE as f32)));
        assert!(outline[1] > 0.0 && outline[3] < 48.0);
        let all: Vec<_> = (0..RINGS).map(|k| ring(k, size, 60, false)).collect();
        assert!(all.windows(2).all(|r| r[0].0[1] < r[1].0[1] && r[0].1.M22 > r[1].1.M22));
        assert!(all.iter().all(|r| r.1.M22.is_finite() && r.1.M22 < 10.0));
    }

    #[test]
    fn no_bend_is_a_plain_window() {
        for k in 0..RINGS {
            assert!((ring(k, (300.0, 32.0), 0, true).1.M22 - 1.0).abs() < 1e-4);
        }
    }

    /// Shows glass on the title bar of the window called `RP_TITLE`.
    #[test]
    #[ignore]
    fn glass_on_a_title() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let h = FindWindowW(None, &windows_core::HSTRING::from(std::env::var("RP_TITLE").unwrap())).unwrap();
            for (a, c) in [(DWMWA_CAPTION_COLOR, crate::colors::bgr(TITLE)), (DWMWA_TEXT_COLOR, 0xffffff)] {
                DwmSetWindowAttribute(h, a, &c as *const _ as _, 4).unwrap();
            }
            let w = Wish { bar: None, titles: true, color: [40, 30, 30], look: config::Glass::default() };
            let at = title_bar(h).unwrap();
            let shop = Workshop::new().unwrap();
            let mut all = vec![Pane::new(&shop).unwrap()];
            let _ = ShowWindow(all[0].hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(all[0].hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            // Two bars and the title itself, as in use.
            for (y, high, radius, text) in [(40, 48, 24.0, false), (100, 48, 24.0, false), (0, at.bottom - at.top, 8.0, true)] {
                let mut q = Pane::new(&shop).unwrap();
                let list = vec![q.hwnd.0 as isize, h.0 as isize];
                let x = if y == 100 { 90 } else { 0 };
                let to = RECT { left: at.left + x, right: at.right + x, top: at.top + y, bottom: at.top + y + high };
                q.show(to, to, radius, text.then_some(h), &w, list).unwrap();
                for _ in 0..2 {
                    let _ = SetWindowPos(q.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                all.push(q);
            }
            for step in 0..60 {
                if step == 30 {
                    let _ = SetWindowPos(h, None, at.left + 53, at.top + 20, 330, 150, SWP_NOZORDER | SWP_NOACTIVATE);
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                for q in &mut all[1..] {
                    let (mut to, without) = (q.at, q.without.clone());
                    let (radius, text) = (q.shape.as_ref().unwrap().0.radius, q.text.as_ref().map(|t| t.0));
                    if step == 30 {
                        to = if text.is_some() { title_bar(h).unwrap() } else { RECT { left: to.left + 60, right: to.right + 20, ..to } };
                    }
                    q.show(to, to, radius, text, &w, without).unwrap();
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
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
            let w = Wish { bar: Some((5, 22)), titles: false, color: [40, 30, 30], look: config::Glass::default() };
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
