//! The pill at the top of the screen: clock, music and its controls.
//!
//! It has its own small window and draws only while something moves. Hidden,
//! or showing just the time, it does no work between minutes.

use std::{
    cell::RefCell,
    sync::{Mutex, Once},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct2D::{Common::*, *},
        Direct3D::*,
        Direct3D11::*,
        DirectComposition::*,
        DirectWrite::*,
        Dxgi::{Common::*, *},
        Gdi::*,
    },
    System::{Com::*, LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime},
    UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, Interface, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::{
    audio,
    config::{self, Show},
    geom::Rect,
    media::{self, Button, Track},
    platform, ui,
};

/// The window, in units of 1/96 inch before scaling. The pill moves inside it.
const W: f32 = 440.0;
const H: f32 = 220.0;
const LOOK: Duration = Duration::from_millis(250);
/// How long a new song stays in sight when windows are in the way.
const PEEK: Duration = Duration::from_secs(4);

static CONFIG: Mutex<Option<config::Island>> = Mutex::new(None);

pub fn configure(c: &config::Island) {
    static START: Once = Once::new();
    *CONFIG.lock().unwrap() = Some(c.clone());
    if c.on {
        START.call_once(|| {
            std::thread::spawn(|| {
                if let Err(e) = run() {
                    log::error!("island: {e:#}");
                }
            });
        });
    }
}

fn config() -> config::Island {
    CONFIG.lock().unwrap().clone().unwrap_or_default()
}

/// A value on a spring: quick, with a touch of overshoot.
#[derive(Clone, Copy)]
struct Spring {
    at: f32,
    to: f32,
    speed: f32,
}

impl Spring {
    fn new(at: f32) -> Self {
        Self { at, to: at, speed: 0.0 }
    }

    fn step(&mut self, seconds: f32) {
        // Small steps stay stable at any frame rate.
        let n = (seconds / 0.004).ceil().max(1.0);
        for _ in 0..n as u32 {
            let dt = seconds / n;
            self.speed += ((self.to - self.at) * 330.0 - self.speed * 29.0) * dt;
            self.at += self.speed * dt;
        }
        if (self.to - self.at).abs() < 0.002 && self.speed.abs() < 0.02 {
            *self = Self::new(self.to);
        }
    }

    fn still(&self) -> bool {
        self.at == self.to && self.speed == 0.0
    }
}

#[derive(Default)]
struct Mouse {
    over: bool,
    clicked: Option<(f32, f32)>,
    at: (f32, f32),
}

thread_local! {
    static MOUSE: RefCell<Mouse> = RefCell::default();
}

struct Paint {
    d3d: ID3D11Device,
    dc: ID2D1DeviceContext,
    d2d: ID2D1Factory1,
    write: IDWriteFactory,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    swap: IDXGISwapChain1,
    scale: f32,
    cover: Option<(u32, ID2D1BitmapBrush, D2D1_COLOR_F)>,
}

const WHITE: D2D1_COLOR_F = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn faded(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a.clamp(0.0, 1.0), ..c }
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
}

impl Paint {
    fn new(hwnd: HWND, scale: f32) -> Result<Self> {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d = d3d.context("no graphics device")?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let swap = factory.CreateSwapChainForComposition(
                &d3d,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: (W * scale).ceil() as u32,
                    Height: (H * scale).ceil() as u32,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                },
                None,
            )?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            dcomp.Commit()?;
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = d2d.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { d3d, dc, d2d, write, _dcomp: dcomp, _target: target, swap, scale, cover: None })
        }
    }

    fn brush(&self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        Ok(unsafe { self.dc.CreateSolidColorBrush(&c, None)? })
    }

    fn pill(&self, r: D2D_RECT_F, radius: f32, c: D2D1_COLOR_F) -> Result<()> {
        unsafe { self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &self.brush(c)?) };
        Ok(())
    }

    fn text(&self, text: &str, size: f32, bold: bool, align: Align, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
            let f = self.write.CreateTextFormat(
                w!("Segoe UI Variable Display"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            let cut = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            f.SetTrimming(&cut, &self.write.CreateEllipsisTrimmingSign(&f)?)?;
            let text: Vec<u16> = text.encode_utf16().collect();
            let brush = self.brush(c)?;
            self.dc.DrawText(
                &text, &f, &r, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    /// A triangle with soft corners, pointing right, or left for `size` < 0.
    fn arrow(&self, x: f32, y: f32, size: f32, c: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            let shape = self.d2d.CreatePathGeometry()?;
            let sink = shape.Open()?;
            let (h, v) = (size * 0.5, size.abs() * 0.56);
            sink.BeginFigure(Vector2 { X: x - h, Y: y - v }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2 { X: x + h, Y: y });
            sink.AddLine(Vector2 { X: x - h, Y: y + v });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            let b = self.brush(c)?;
            let round = self.d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES1 { lineJoin: D2D1_LINE_JOIN_ROUND, ..Default::default() },
                None,
            )?;
            self.dc.FillGeometry(&shape, &b, None);
            self.dc.DrawGeometry(&shape, &b, 2.5, &round);
        }
        Ok(())
    }

    fn load_cover(&mut self, t: Option<&Track>) -> Result<()> {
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
        unsafe {
            let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
            let target: &ID2D1RenderTarget = &self.dc;
            let bitmap = target.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(px.as_ptr() as _),
                w * 4,
                &D2D1_BITMAP_PROPERTIES { pixelFormat: format, dpiX: 96.0, dpiY: 96.0 },
            )?;
            let brush = target.CreateBitmapBrush(&bitmap, None, None)?;
            self.cover = Some((id, brush, D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a: 1.0 }));
        }
        Ok(())
    }

    fn draw_cover(&self, x: f32, y: f32, size: f32, radius: f32, alpha: f32) -> Result<()> {
        let r = rect(x, y, size, size);
        let Some((_, brush, _)) = &self.cover else {
            self.pill(r, radius, faded(WHITE, 0.16 * alpha))?;
            return self.text("♪", size * 0.5, true, Align::Center, r, faded(WHITE, 0.7 * alpha));
        };
        unsafe {
            let k = size / 192.0;
            brush.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
            brush.SetOpacity(alpha.clamp(0.0, 1.0));
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, brush);
        }
        Ok(())
    }

    fn bars(&self, x: f32, y: f32, levels: &[f32; 5], tall: f32, alpha: f32) -> Result<()> {
        let c = faded(self.cover.as_ref().map_or(WHITE, |c| c.2), alpha);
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
    levels: [f32; 5],
    track: Option<Track>,
    /// The last song, still drawn while the pill folds away.
    peek: Option<Instant>,
    minute: (u16, u16),
    at_edge: u32,
    region: (i32, i32, i32, i32),
}

pub fn clock_text(hour: u16, minute: u16, hours24: bool) -> String {
    let h = if hours24 { hour } else { (hour + 11) % 12 + 1 };
    format!("{h}:{minute:02}")
}

fn length_text(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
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
            let (x, y) = (m.rect.l + (m.rect.w() - w) / 2, m.rect.t);
            let area = Rect::new(x, y, x + w, y + h);
            let lost = self.paint.as_ref().is_some_and(|p| p.d3d.GetDeviceRemovedReason().is_err());
            if area != self.area || self.paint.is_none() || lost {
                self.area = area;
                self.paint = None;
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE)?;
                self.paint = Some(Paint::new(self.hwnd, scale)?);
                self.region = Default::default();
            }
        }
        self.config = c;
        Ok(())
    }

    /// Decide what to show, four times a second. True if that calls for drawing.
    fn look(&mut self) -> Result<bool> {
        self.settle()?;
        let c = self.config.clone();
        let monitors: Vec<Rect> = platform::monitors().iter().map(|m| m.rect).collect();
        let quiet = !c.on || ui::away() || platform::fullscreen_app(&monitors);
        media::watch(c.on && c.music);
        let new = if c.music { media::now() } else { None };
        let song = |t: &Option<Track>| t.as_ref().map(|t| (t.title.clone(), t.artist.clone()));
        let mut changed = song(&new) != song(&self.track)
            || new.as_ref().map(|t| (t.playing, t.cover_id)) != self.track.as_ref().map(|t| (t.playing, t.cover_id));
        if new.as_ref().is_some_and(|t| t.playing) && song(&new) != song(&self.track) {
            self.peek = Some(Instant::now());
        }
        self.track = new;
        let t = unsafe { GetLocalTime() };
        changed |= std::mem::replace(&mut self.minute, (t.wHour, t.wMinute)) != (t.wHour, t.wMinute);

        let over = MOUSE.with_borrow(|m| m.over);
        let s = self.scale();
        let middle = (self.area.l + self.area.r) / 2;
        let half = (110.0 * s) as i32;
        let place = Rect::new(middle - half, self.area.t, middle + half, self.area.t + ((c.gap as f32 + 36.0) * s) as i32);
        let free = c.show == Show::Always || platform::opaque_windows().iter().all(|w| w.intersect(place).is_none());
        // Resting the cursor against the top edge brings it out.
        let edge = platform::cursor().is_some_and(|(x, y)| y <= self.area.t && (place.l..place.r).contains(&x));
        self.at_edge = if edge { self.at_edge + 1 } else { 0 };
        if self.at_edge == 2 || (over && self.shown.to > 0.0) {
            self.peek = Some(Instant::now() - PEEK + Duration::from_millis(900));
        }
        let peeking = self.peek.is_some_and(|p| p.elapsed() < PEEK);
        let content = c.clock || self.track.is_some();
        self.shown.to = if !quiet && content && (free || peeking) { 1.0 } else { 0.0 };
        Ok(changed)
    }

    fn aim(&mut self) {
        let over = MOUSE.with_borrow(|m| m.over) && self.shown.to > 0.0;
        self.open.to = over as u8 as f32;
        let c = &self.config;
        (self.w.to, self.h.to) = match (over, &self.track) {
            (true, Some(_)) => (400.0, 176.0),
            (true, None) => (260.0, 112.0),
            (false, Some(_)) if c.clock => (196.0, 36.0),
            (false, Some(_)) => (96.0, 36.0),
            (false, None) if c.date => (190.0, 36.0),
            (false, None) => (92.0, 36.0),
        };
    }

    fn playing(&self) -> bool {
        self.track.as_ref().is_some_and(|t| t.playing)
    }

    fn frame(&mut self, seconds: f32) -> Result<()> {
        for s in [&mut self.w, &mut self.h, &mut self.shown, &mut self.open] {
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

    fn click(&mut self) {
        let Some((x, y)) = MOUSE.with_borrow_mut(|m| m.clicked.take()) else { return };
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

    fn draw(&mut self, p: &mut Paint) -> Result<()> {
        p.load_cover(self.track.as_ref())?;
        let r = self.pill();
        unsafe {
            let surface: IDXGISurface = p.swap.GetBuffer(0)?;
            let target = p.dc.CreateBitmapFromDxgiSurface(
                &surface,
                Some(&D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                }),
            )?;
            p.dc.SetTarget(&target);
            p.dc.BeginDraw();
            p.dc.SetTransform(&Matrix3x2 { M11: p.scale, M12: 0.0, M21: 0.0, M22: p.scale, M31: 0.0, M32: 0.0 });
            p.dc.Clear(None);
            let drawn = self.contents(p, r);
            p.dc.SetTarget(None);
            p.dc.EndDraw(None, None)?;
            drawn?;
            p.swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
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
        p.pill(r, radius, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: c.shade.clamp(40, 100) as f32 / 100.0 })?;
        unsafe {
            let edge = D2D1_ROUNDED_RECT {
                rect: rect(x + 0.5, y + 0.5, w - 1.0, h - 1.0), radiusX: radius - 0.5, radiusY: radius - 0.5,
            };
            p.dc.DrawRoundedRectangle(&edge, &p.brush(faded(WHITE, 0.1))?, 1.0, None);
            // Nothing sticks out while the pill changes size.
            p.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let small = 1.0 - self.open.at * 2.5;
        let large = (self.open.at - 0.35) / 0.65;
        let time = clock_text(self.minute.0, self.minute.1, c.hours24);
        let today = unsafe { GetLocalTime() };
        let (day, month) = (DAYS[today.wDayOfWeek as usize % 7], MONTHS[(today.wMonth as usize + 11) % 12]);
        let dim = D2D1_COLOR_F { r: 0.68, g: 0.68, b: 0.7, a: 1.0 };
        if small > 0.0 {
            if self.track.is_some() {
                p.draw_cover(x + 7.0, y + 6.0, 24.0, 7.0, small)?;
                if c.clock {
                    p.text(&time, 14.0, true, Align::Center, rect(x, y, w, 36.0), faded(WHITE, small))?;
                }
                p.bars(x + w - 37.0, y + 18.0, &self.levels, 18.0, small)?;
            } else if c.date {
                let date = format!("{} {} {}", &day[..3], today.wDay, &month[..3]);
                p.text(&time, 14.0, true, Align::Left, rect(x + 18.0, y, 70.0, 36.0), faded(WHITE, small))?;
                p.text(&date, 13.0, false, Align::Right, rect(x + w - 118.0, y, 100.0, 36.0), faded(dim, small))?;
            } else {
                p.text(&time, 14.0, true, Align::Center, rect(x, y, w, 36.0), faded(WHITE, small))?;
            }
        }
        if large > 0.0 {
            let white = faded(WHITE, large);
            let dim = faded(dim, large);
            if let Some(t) = &self.track {
                p.draw_cover(x + 20.0, y + 18.0, 60.0, 14.0, large)?;
                p.text(&t.title, 15.0, true, Align::Left, rect(x + 94.0, y + 24.0, w - 160.0, 24.0), white)?;
                p.text(&t.artist, 13.0, false, Align::Left, rect(x + 94.0, y + 47.0, w - 160.0, 22.0), dim)?;
                p.bars(x + w - 44.0, y + 48.0, &self.levels, 26.0, large)?;
                if t.length > 0.0 {
                    let at = t.at();
                    let line = w - 136.0;
                    p.text(&length_text(at), 11.0, false, Align::Left, rect(x + 22.0, y + 92.0, 46.0, 16.0), dim)?;
                    p.text(&length_text(t.length), 11.0, false, Align::Right, rect(x + w - 68.0, y + 92.0, 46.0, 16.0), dim)?;
                    p.pill(rect(x + 68.0, y + 98.0, line, 4.0), 2.0, faded(WHITE, 0.2 * large))?;
                    let done = (line * (at / t.length) as f32).max(4.0);
                    p.pill(rect(x + 68.0, y + 98.0, done, 4.0), 2.0, white)?;
                }
                let mouse = MOUSE.with_borrow(|m| m.at);
                for (b, dx) in BUTTONS {
                    let (bx, by) = (x + w / 2.0 + dx, y + BUTTONS_Y);
                    if (mouse.0 - bx).abs() < 28.0 && (mouse.1 - by).abs() < 24.0 {
                        p.pill(rect(bx - 24.0, by - 20.0, 48.0, 40.0), 20.0, faded(WHITE, 0.12 * large))?;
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
            } else {
                p.text(&time, 44.0, true, Align::Center, rect(x, y + 14.0, w, 54.0), white)?;
                let date = format!("{day}, {} {month}", today.wDay);
                p.text(&date, 14.0, false, Align::Center, rect(x, y + 70.0, w, 22.0), dim)?;
            }
        }
        unsafe { p.dc.PopAxisAlignedClip() };
        Ok(())
    }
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
        let mut i = Island {
            hwnd,
            paint: None,
            area: Rect::default(),
            config: config(),
            w: Spring::new(92.0),
            h: Spring::new(36.0),
            shown: Spring::new(0.0),
            open: Spring::new(0.0),
            levels: [0.0; 5],
            track: None,
            peek: None,
            minute: (99, 99),
            at_edge: 0,
            region: Default::default(),
        };
        let (mut look_at, mut last) = (Instant::now(), Instant::now());
        let mut visible = false;
        loop {
            let mut msg = MSG::default();
            let mut touched = false;
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                touched |= (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&msg.message) || msg.message == WM_MOUSELEAVE;
                DispatchMessageW(&msg);
            }
            if Instant::now() >= look_at {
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
                look_at = Instant::now() + LOOK;
            }
            i.aim();
            let moving = ![i.w, i.h, i.shown, i.open].iter().all(Spring::still);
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
            let wait = if i.config.on || visible { wait } else { Duration::from_millis(500) };
            MsgWaitForMultipleObjectsEx(None, wait.as_millis() as u32, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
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
                if !m.over {
                    m.over = true;
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
                    });
                }
            }),
            WM_MOUSELEAVE => MOUSE.with_borrow_mut(|m| *m = Mouse { at: (-99.0, -99.0), ..Default::default() }),
            WM_LBUTTONUP => MOUSE.with_borrow_mut(|m| m.clicked = Some(point())),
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
        assert_eq!((length_text(65.9), length_text(3725.0)), ("1:05".into(), "1:02:05".into()));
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
}
