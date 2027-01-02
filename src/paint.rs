//! Drawing for the windows RustPaper puts on top of the desktop: shapes, text
//! and pictures with Direct2D, into a window that is clear where nothing is.

use anyhow::{Context, Result};
use crate::{fonts, island::{Spring, pace}};
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct2D::{Common::*, *},
        Direct3D::*,
        Direct3D11::*,
        DirectComposition::*,
        DirectWrite::*,
        Dwm::DwmFlush,
        Dxgi::{Common::*, *},
    },
};
use windows_core::{HSTRING, Interface, PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

pub struct Canvas {
    d3d: ID3D11Device,
    pub dc: ID2D1DeviceContext,
    d2d: ID2D1Factory1,
    write: IDWriteFactory,
    /// Shows it in a window, unless someone else does.
    _shown: Option<(IDCompositionDevice, IDCompositionTarget)>,
    wait: u32,
    swap: IDXGISwapChain1,
    pub scale: f32,
}

const PIXELS: D2D1_PIXEL_FORMAT =
    D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
pub const WHITE: D2D1_COLOR_F = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

pub fn faded(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a.clamp(0.0, 1.0), ..c }
}

/// The family drawn for small text, or the one for large.
fn cut(size: f32) -> PCWSTR {
    if size < 20.0 { w!("Segoe UI Variable Text") } else { w!("Segoe UI Variable Display") }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A canvas that the compositor fades and moves as a whole.
pub struct Layer {
    pub canvas: Canvas,
    pub dev: IDCompositionDesktopDevice,
    pub root: IDCompositionVisual2,
    pub back: IDCompositionVisual2,
    _target: IDCompositionTarget,
    size: (f32, f32),
}

impl Layer {
    /// Covers all of `hwnd`, which is `w` by `h` pixels. Quick with a device
    /// from [`warm`].
    pub fn new(device: ID3D11Device, hwnd: HWND, (w, h): (u32, u32), scale: f32) -> Result<Self> {
        unsafe {
            let dev: IDCompositionDesktopDevice = DCompositionCreateDevice3(&device.cast::<IDXGIDevice>()?)?;
            let target = dev.CreateTargetForHwnd(hwnd, true)?;
            let root = dev.CreateVisual()?;
            target.SetRoot(&root)?;
            let canvas = Canvas::bare(device, (w, h), scale)?;
            let back = dev.CreateVisual()?;
            back.SetContent(canvas.swap())?;
            root.AddVisual(&back, true, None)?;
            Ok(Self { canvas, dev, root, back, _target: target, size: (w as f32, h as f32) })
        }
    }

    /// Fades and rises with `s`, 0 is gone and `down` pixels lower, 1 is
    /// there. The compositor does it alone; returns how many seconds it takes.
    pub fn rise(&self, s: Spring, down: f32) -> Result<f32> {
        self.rise_at(s, down, 1.0)
    }

    /// The same, so many times as fast: what goes away should not be waited for.
    pub fn rise_at(&self, s: Spring, down: f32, haste: f32) -> Result<f32> {
        glide(&self.dev, &self.root, s, down, haste)
    }

    /// Comes from `way` pixels to the right and down, in place of from below.
    pub fn slide(&self, s: Spring, way: (f32, f32), haste: f32) -> Result<f32> {
        glide_from(&self.dev, &self.root, s, way, haste)
    }

    pub fn resize(&mut self, (w, h): (u32, u32)) -> Result<()> {
        self.size = (w as f32, h as f32);
        self.canvas.resize((w, h))
    }

    /// Shrunk by `k` around the middle, `down` pixels lower, and see-through.
    pub fn pose(&self, k: f32, down: f32, alpha: f32) -> Result<()> {
        let (w, h) = self.size;
        unsafe {
            self.root.SetTransform2(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: w * (1.0 - k) / 2.0, M32: h * (1.0 - k) / 2.0 + down })?;
            self.root.cast::<IDCompositionVisual3>()?.SetOpacity2(alpha.clamp(0.0, 1.0))?;
            self.dev.Commit()?;
        }
        Ok(())
    }
}

/// See [`Layer::rise_at`]; for any visual.
pub fn glide(dev: &IDCompositionDesktopDevice, root: &IDCompositionVisual2, s: Spring, down: f32, haste: f32) -> Result<f32> {
    glide_from(dev, root, s, (0.0, down), haste)
}

/// The same from any side.
pub fn glide_from(dev: &IDCompositionDesktopDevice, root: &IDCompositionVisual2, mut s: Spring, (right, down): (f32, f32), haste: f32) -> Result<f32> {
    // It moves along one of the two.
    let across = right != 0.0;
    let down = if across { right } else { down };
    const STEP: f32 = 1.0 / 120.0;
    // Clear to see long before it stands still.
    const SOON: f32 = 1.8;
    // Its speed is per second of its own time.
    let pace = pace() * haste;
    let take = STEP / haste;
    let mut long = 0.0;
    unsafe {
        let (fade, slide) = (dev.CreateAnimation()?, dev.CreateAnimation()?);
        let add = |a: &IDCompositionAnimation, from: f32, p: f32, v: f32, q: f32, u: f32| {
            let d = (q - p) / take;
            a.AddCubic(from as f64, p, v, (3.0 * d - 2.0 * v - u) / take, (v + u - 2.0 * d) / (take * take))
        };
        while !s.still() && long < 2.0 {
            let was = s;
            s.step(STEP);
            add(&slide, long, (1.0 - was.at) * down, -was.speed * pace * down, (1.0 - s.at) * down, -s.speed * pace * down)?;
            // It swings past the end a little, which fading must not.
            let [(p, v), (q, u)] = [was, s].map(|s| {
                let a = s.at * SOON;
                if (0.0..1.0).contains(&a) { (a, s.speed * pace * SOON) } else { (a.clamp(0.0, 1.0), 0.0) }
            });
            add(&fade, long, p, v, q, u)?;
            long += take;
        }
        slide.End(long as f64, (1.0 - s.to) * down)?;
        fade.End(long as f64, s.to)?;
        if across {
            root.SetOffsetX(&slide)?;
            root.SetOffsetY2(0.0)?;
        } else {
            root.SetOffsetY(&slide)?;
            root.SetOffsetX2(0.0)?;
        }
        root.cast::<IDCompositionVisual3>()?.SetOpacity(&fade)?;
        dev.Commit()?;
    }
    Ok(long)
}

/// What everything that draws shares: a graphics device costs 16 MB and 20 ms
/// for each part that has its own.
#[derive(Clone)]
struct Shared {
    d3d: ID3D11Device,
    factory: ID2D1Factory1,
    d2d: ID2D1Device,
}

// Direct3D is told to protect itself, and Direct2D has a lock for all that
// comes from one factory made for many threads.
unsafe impl Send for Shared {}

static SHARED: std::sync::Mutex<Option<Shared>> = std::sync::Mutex::new(None);

fn shared() -> Result<Shared> {
    let mut kept = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = kept.as_ref().filter(|s| unsafe { s.d3d.GetDeviceRemovedReason() }.is_ok()) {
        return Ok(s.clone());
    }
    let mut d3d = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            // The driver would start a dozen threads for each device.
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?;
        let d3d = d3d.context("no graphics device")?;
        let _ = d3d.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
        let d2d = factory.CreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
        let s = Shared { d3d, factory, d2d };
        *kept = Some(s.clone());
        Ok(s)
    }
}

/// While this is there, nobody else draws. Direct2D takes the same lock for
/// each call by itself; a swap chain does not, and would come in between.
struct Alone(ID2D1Multithread);

impl Alone {
    fn new(factory: &ID2D1Factory1) -> Result<Self> {
        let m: ID2D1Multithread = factory.cast()?;
        unsafe { m.Enter() };
        Ok(Self(m))
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        unsafe { self.0.Leave() };
    }
}

/// The device in `kept`, or the present one if there is none or the driver
/// restarted.
pub fn warm(kept: &mut Option<ID3D11Device>) -> Result<ID3D11Device> {
    if kept.as_ref().is_none_or(|d| unsafe { d.GetDeviceRemovedReason() }.is_err()) {
        *kept = Some(device()?);
    }
    kept.clone().context("no device")
}

/// The graphics device of all windows. The wallpapers have another, which
/// comes after everything else.
pub fn device() -> Result<ID3D11Device> {
    Ok(shared()?.d3d)
}

impl Canvas {
    /// Covers all of `hwnd`, which is `w` by `h` pixels.
    pub fn new(hwnd: HWND, size: (u32, u32), scale: f32) -> Result<Self> {
        let mut c = Self::bare(device()?, size, scale)?;
        unsafe {
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&c.device()?)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            visual.SetContent(&c.swap)?;
            target.SetRoot(&visual)?;
            dcomp.Commit()?;
            c._shown = Some((dcomp, target));
            c.wait = 1;
        }
        Ok(c)
    }

    fn device(&self) -> Result<IDXGIDevice> {
        Ok(self.d3d.cast()?)
    }

    /// While this runs nobody else draws with the device.
    pub fn alone<T>(&self, does: impl FnOnce() -> Result<T>) -> Result<T> {
        let _alone = Alone::new(&self.d2d)?;
        does()
    }

    pub fn swap(&self) -> &IDXGISwapChain1 {
        &self.swap
    }

    pub fn resize(&mut self, (w, h): (u32, u32)) -> Result<()> {
        unsafe {
            self.dc.SetTarget(None);
            let _alone = Alone::new(&self.d2d)?;
            self.swap.ResizeBuffers(0, w.max(1), h.max(1), DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        Ok(())
    }

    /// Not in any window yet, for [`Canvas::swap`] to be put somewhere.
    pub fn bare(d3d: ID3D11Device, (w, h): (u32, u32), scale: f32) -> Result<Self> {
        unsafe {
            let all = shared()?;
            anyhow::ensure!(all.d3d == d3d, "the graphics driver restarted");
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let _alone = Alone::new(&all.factory)?;
            let swap = factory.CreateSwapChainForComposition(
                &d3d,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: w,
                    Height: h,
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
            let dc = all.d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { d3d, dc, d2d: all.factory.clone(), write, _shown: None, wait: 0, swap, scale })
        }
    }

    /// Whether the graphics driver restarted, so everything here is void.
    pub fn lost(&self) -> bool {
        unsafe { self.d3d.GetDeviceRemovedReason().is_err() }
    }

    /// Draw one frame, in units of 1/96 inch, and wait for the screen.
    pub fn frame(&self, draw: impl FnOnce() -> Result<()>) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = {
                let _alone = Alone::new(&self.d2d)?;
                self.swap.GetBuffer(0)?
            };
            let target = self.dc.CreateBitmapFromDxgiSurface(
                &surface,
                Some(&D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: PIXELS,
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                }),
            )?;
            self.dc.SetTarget(&target);
            self.dc.BeginDraw();
            self.dc.SetTransform(&self.base());
            self.dc.Clear(None);
            let drawn = draw();
            self.dc.SetTarget(None);
            self.dc.EndDraw(None, None)?;
            drawn?;
            drop((target, surface));
            {
                let _alone = Alone::new(&self.d2d)?;
                self.swap.Present(0, DXGI_PRESENT(0)).ok()?;
            }
            // Not in there, or everyone else would wait for the screen too.
            if self.wait > 0 {
                let _ = DwmFlush();
            }
        }
        Ok(())
    }

    /// Draw something of `w` by `h` pixels that no window shows.
    pub fn render(&self, (w, h): (u32, u32), draw: impl FnOnce() -> Result<()>) -> Result<image::RgbaImage> {
        unsafe {
            let size = D2D_SIZE_U { width: w, height: h };
            let kind = |options| D2D1_BITMAP_PROPERTIES1 { pixelFormat: PIXELS, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() };
            let target = self.dc.CreateBitmap(size, None, 0, &kind(D2D1_BITMAP_OPTIONS_TARGET))?;
            self.dc.SetTarget(&target);
            self.dc.BeginDraw();
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.Clear(None);
            let drawn = draw();
            self.dc.SetTarget(None);
            self.dc.EndDraw(None, None)?;
            drawn?;
            let read = self.dc.CreateBitmap(size, None, 0, &kind(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW))?;
            read.CopyFromBitmap(None, &target, None)?;
            let m = read.Map(D2D1_MAP_OPTIONS_READ)?;
            let out = image::RgbaImage::from_fn(w, h, |x, y| {
                let p = std::slice::from_raw_parts(m.bits.add((y * m.pitch + x * 4) as usize), 4);
                // Without the share of what is behind it.
                let on = |v: u8| if p[3] == 0 { 0 } else { (v as u32 * 255 / p[3] as u32).min(255) as u8 };
                image::Rgba([on(p[2]), on(p[1]), on(p[0]), p[3]])
            });
            read.Unmap()?;
            Ok(out)
        }
    }

    /// A line through these points, with round ends and soft corners.
    pub fn stroke(&self, line: &[(f32, f32)], wide: f32, c: D2D1_COLOR_F) -> Result<()> {
        let at = |p: (f32, f32)| Vector2 { X: p.0, Y: p.1 };
        let Some((first, rest)) = line.split_first() else { return Ok(()) };
        if rest.iter().all(|p| p == first) {
            return self.pill(rect(first.0 - wide / 2.0, first.1 - wide / 2.0, wide, wide), wide / 2.0, c);
        }
        unsafe {
            let shape = self.d2d.CreatePathGeometry()?;
            let sink = shape.Open()?;
            sink.BeginFigure(at(*first), D2D1_FIGURE_BEGIN_HOLLOW);
            for w in rest.windows(2) {
                let mid = ((w[0].0 + w[1].0) / 2.0, (w[0].1 + w[1].1) / 2.0);
                sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: at(w[0]), point2: at(mid) });
            }
            sink.AddLine(at(rest[rest.len() - 1]));
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            let round = self.d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES1 { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, ..Default::default() },
                None,
            )?;
            self.dc.DrawGeometry(&shape, &self.brush(c)?, wide, &round);
        }
        Ok(())
    }

    /// What was drawn last, to look at in tests.
    #[cfg(test)]
    pub fn snapshot(&self) -> Result<image::RgbaImage> {
        unsafe {
            // The last frame moved to the back of a two-buffer chain is buffer 1.
            let shown: ID3D11Texture2D = self.swap.GetBuffer(1)?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            shown.GetDesc(&mut d);
            (d.Usage, d.BindFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, 0);
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut copy = None;
            self.d3d.CreateTexture2D(&d, None, Some(&mut copy))?;
            let _alone = Alone::new(&self.d2d)?;
            let (copy, context) = (copy.context("no texture")?, self.d3d.GetImmediateContext()?);
            context.CopyResource(&copy, &shown);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let out = image::RgbaImage::from_fn(d.Width, d.Height, |x, y| {
                let p = std::slice::from_raw_parts((m.pData as *const u8).add((y * m.RowPitch + x * 4) as usize), 4);
                // On a mid grey, where the desktop would be.
                let on = |v: u8| v.saturating_add(((255 - p[3]) as u32 * 110 / 255) as u8);
                image::Rgba([on(p[2]), on(p[1]), on(p[0]), 255])
            });
            context.Unmap(&copy, 0);
            Ok(out)
        }
    }

    /// Draw turned and moved by this matrix, row by row.
    #[cfg(test)]
    pub fn posed(&self, m: [f32; 6], draw: impl FnOnce()) {
        unsafe {
            let (mut before, [a, b, c, d, x, y]) = (Matrix3x2::identity(), m);
            self.dc.GetTransform(&mut before);
            self.dc.SetTransform(&(Matrix3x2 { M11: a, M12: b, M21: c, M22: d, M31: x, M32: y } * before));
            draw();
            self.dc.SetTransform(&before);
        }
    }

    pub fn base(&self) -> Matrix3x2 {
        Matrix3x2 { M11: self.scale, M12: 0.0, M21: 0.0, M22: self.scale, M31: 0.0, M32: 0.0 }
    }

    /// A brush that paints with a picture, from BGRA pixels.
    pub fn picture(&self, px: &[u8], w: u32, h: u32) -> Result<ID2D1BitmapBrush> {
        anyhow::ensure!(px.len() == (w * h * 4) as usize, "bad picture size");
        unsafe {
            let target: &ID2D1RenderTarget = &self.dc;
            let bitmap = target.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(px.as_ptr() as _),
                w * 4,
                &D2D1_BITMAP_PROPERTIES { pixelFormat: PIXELS, dpiX: 96.0, dpiY: 96.0 },
            )?;
            Ok(target.CreateBitmapBrush(&bitmap, None, None)?)
        }
    }

    /// A picture to be drawn at changing sizes, from BGRA pixels.
    pub fn bitmap(&self, px: &[u8], w: u32, h: u32) -> Result<ID2D1Bitmap> {
        Ok(unsafe { self.picture(px, w, h)?.GetBitmap()? })
    }

    pub fn show(&self, b: &ID2D1Bitmap, r: D2D_RECT_F, alpha: f32) {
        unsafe { self.dc.DrawBitmap(b, Some(&r), alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None) };
    }

    /// The same with round corners.
    pub fn show_round(&self, b: &ID2D1Bitmap, r: D2D_RECT_F, radius: f32, alpha: f32) -> Result<()> {
        unsafe {
            let size = b.GetSize();
            let to = Matrix3x2 { M11: (r.right - r.left) / size.width, M12: 0.0, M21: 0.0, M22: (r.bottom - r.top) / size.height, M31: r.left, M32: r.top };
            let more = D2D1_BRUSH_PROPERTIES { opacity: alpha, transform: to };
            let brush = self.dc.CreateBitmapBrush(b, None, Some(&more))?;
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &brush);
        }
        Ok(())
    }

    pub fn brush(&self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        Ok(unsafe { self.dc.CreateSolidColorBrush(&c, None)? })
    }

    pub fn pill(&self, r: D2D_RECT_F, radius: f32, c: D2D1_COLOR_F) -> Result<()> {
        unsafe { self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &self.brush(c)?) };
        Ok(())
    }

    /// Fill it with a picture, which begins at the corner of the canvas.
    pub fn fill(&self, r: D2D_RECT_F, radius: f32, with: &ID2D1BitmapBrush) -> Result<()> {
        unsafe { self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, with) };
        Ok(())
    }

    pub fn text(&self, text: &str, size: f32, bold: bool, align: Align, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        self.write_in(&self.face(w!("Segoe UI Variable Display"), size, weight)?, text, align, r, c)
    }

    /// Like [`Canvas::text`], with the cut of the font made for its size.
    pub fn line(&self, text: &str, size: f32, weight: i32, align: Align, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        self.write_in(&self.face(cut(size), size, DWRITE_FONT_WEIGHT(weight))?, text, align, r, c)
    }

    /// A line in a font of its own. The usual one is the user's.
    pub fn letters(&self, font: PCWSTR, text: &str, size: f32, weight: i32, align: Align, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        let (usual, weight) = (unsafe { font.as_wide() == cut(99.0).as_wide() }, DWRITE_FONT_WEIGHT(weight));
        let face = if usual {
            self.face(font, size, weight)?
        } else {
            unsafe { self.write.CreateTextFormat(font, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))? }
        };
        self.write_in(&face, text, align, r, c)
    }

    /// A line of a file, in letters that are all as wide.
    pub fn code(&self, text: &str, align: Align, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        self.write_in(&self.face(w!("Consolas"), 13.0, DWRITE_FONT_WEIGHT_NORMAL)?, text, align, r, c)
    }

    /// Draw, but nothing outside of `r`.
    pub fn within(&self, r: D2D_RECT_F, draw: impl FnOnce() -> Result<()>) -> Result<()> {
        unsafe { self.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
        let done = draw();
        unsafe { self.dc.PopAxisAlignedClip() };
        done
    }

    /// Text of several lines, as many as fit into `r`.
    pub fn para(&self, text: &str, size: f32, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            let f = self.face(cut(size), size, DWRITE_FONT_WEIGHT_NORMAL)?;
            let cut = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_WORD, ..Default::default() };
            f.SetTrimming(&cut, &self.write.CreateEllipsisTrimmingSign(&f)?)?;
            let text: Vec<u16> = text.encode_utf16().collect();
            let o = D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
            self.dc.DrawText(&text, &f, &r, &self.brush(c)?, o, DWRITE_MEASURING_MODE_NATURAL);
        }
        Ok(())
    }

    fn face(&self, family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<IDWriteTextFormat> {
        let (style, wide) = (DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL);
        // Signs stay what they are.
        let signs = [w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")].iter().any(|s| unsafe { s.as_wide() == family.as_wide() });
        let family = if signs { HSTRING::from_wide(unsafe { family.as_wide() }) } else { fonts::ours(family) };
        Ok(unsafe { self.write.CreateTextFormat(&family, None, weight, style, wide, size, w!(""))? })
    }

    fn write_in(&self, f: &IDWriteTextFormat, text: &str, align: Align, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            let cut = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            f.SetTrimming(&cut, &self.write.CreateEllipsisTrimmingSign(f)?)?;
            let text: Vec<u16> = text.encode_utf16().collect();
            let brush = self.brush(c)?;
            self.dc.DrawText(
                &text, f, &r, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    /// A line around the inside of `r`.
    pub fn outline(&self, r: D2D_RECT_F, radius: f32, wide: f32, c: D2D1_COLOR_F) -> Result<()> {
        let h = wide / 2.0;
        let r = D2D_RECT_F { left: r.left + h, top: r.top + h, right: r.right - h, bottom: r.bottom - h };
        unsafe { self.dc.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius - h, radiusY: radius - h }, &self.brush(c)?, wide, None) };
        Ok(())
    }

    /// A symbol from the icon font of Windows, in the middle of `r`.
    pub fn glyph(&self, code: char, size: f32, r: D2D_RECT_F, c: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            let mut fonts = None;
            self.write.GetSystemFontCollection(&mut fonts, false)?;
            let (mut at, mut there) = (0, windows_core::BOOL(0));
            fonts.context("no fonts")?.FindFamilyName(w!("Segoe Fluent Icons"), &mut at, &mut there)?;
            let family = if there.as_bool() { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
            let f = self.write.CreateTextFormat(
                family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""),
            )?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let text: Vec<u16> = code.to_string().encode_utf16().collect();
            self.dc.DrawText(&text, &f, &r, &self.brush(c)?, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
        }
        Ok(())
    }

    /// How wide a [`Canvas::line`] gets.
    pub fn line_width(&self, text: &str, size: f32, weight: i32) -> Result<f32> {
        self.measure(&self.face(cut(size), size, DWRITE_FONT_WEIGHT(weight))?, text)
    }

    /// Draw something see-through as a whole, and `down` lower.
    pub fn veil(&self, alpha: f32, down: f32, draw: impl FnOnce() -> Result<()>) -> Result<()> {
        if alpha >= 1.0 && down == 0.0 {
            return draw();
        }
        unsafe {
            let base = self.base();
            self.dc.SetTransform(&Matrix3x2 { M32: base.M32 + down * self.scale, ..base });
            let all = rect(-9999.0, -9999.0, 19999.0, 19999.0);
            self.dc.PushLayer(&D2D1_LAYER_PARAMETERS1 { contentBounds: all, maskTransform: Matrix3x2::identity(), opacity: alpha.clamp(0.0, 1.0), ..Default::default() }, None);
            let drawn = draw();
            self.dc.PopLayer();
            self.dc.SetTransform(&base);
            drawn
        }
    }

    fn measure(&self, f: &IDWriteTextFormat, text: &str) -> Result<f32> {
        unsafe {
            let text: Vec<u16> = text.encode_utf16().collect();
            let mut m = DWRITE_TEXT_METRICS::default();
            self.write.CreateTextLayout(&text, f, 9999.0, 99.0)?.GetMetrics(&mut m)?;
            Ok(m.widthIncludingTrailingWhitespace)
        }
    }

    /// A triangle with soft corners, pointing right, or left for `size` < 0.
    pub fn arrow(&self, x: f32, y: f32, size: f32, c: D2D1_COLOR_F) -> Result<()> {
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
}

#[cfg(test)]
mod cost {
    use super::*;
    use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};

    fn private() -> usize {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut m as *mut _ as _, size_of_val(&m) as u32).unwrap() };
        m.PrivateUsage / 1024
    }

    /// Every part draws from a thread of its own, and all share one device.
    #[test]
    #[ignore]
    fn nobody_draws_into_the_picture_of_another() {
        let all: Vec<_> = (0..8u32)
            .map(|n| {
                crate::load::spawn(move || {
                    let mut c = Canvas::bare(device().unwrap(), (300, 200), 1.0).unwrap();
                    let v = 0.1 + n as f32 * 0.1;
                    for i in 0..400u32 {
                        let (w, h) = (300 + i % 7 * n, 200 + i % 5);
                        if i % 9 == 0 {
                            c.resize((w, h)).unwrap();
                        }
                        c.frame(|| {
                            let full = rect(-9.0, -9.0, 900.0, 900.0);
                            c.pill(full, 1.0, D2D1_COLOR_F { r: v, g: 1.0 - v, b: v, a: 1.0 })?;
                            let g = (i % 200) as u8 | 1;
                            let px = [g, g, g, 255].repeat(64 * 64);
                            c.show(&c.bitmap(&px, 64, 64)?, rect(10.0, 10.0, 64.0, 64.0), 1.0);
                            c.text("Some words", 16.0, true, Align::Left, rect(90.0, 10.0, 150.0, 30.0), WHITE)
                        })
                        .unwrap();
                        if i % 40 == 0 {
                            let p = c.snapshot().unwrap();
                            let at = *p.get_pixel(5, p.height() - 5);
                            let near = |a: u8, b: f32| (a as f32 - b * 255.0).abs() < 2.5;
                            assert!(near(at[0], v) && near(at[1], 1.0 - v) && near(at[2], v), "{n}, {i}: {at:?}");
                            let inside = p.get_pixel(40, 40)[0];
                            assert!((inside as i32 - ((i % 200) | 1) as i32).abs() <= 2, "{n}, {i}: {inside}");
                        }
                    }
                })
            })
            .collect();
        for t in all {
            t.join().unwrap();
        }
    }

    /// What every further graphics device takes, bare and drawn with.
    #[test]
    #[ignore]
    fn cost_of_devices() {
        let mut kept = Vec::new();
        let mut before = private();
        println!("at first {before} KB");
        for i in 0..5 {
            let began = std::time::Instant::now();
            let d = device().unwrap();
            let took = began.elapsed();
            let bare = private();
            let c = Canvas::bare(d.clone(), (800, 600), 1.0).unwrap();
            c.frame(|| { c.pill(D2D_RECT_F { left: 9.0, top: 9.0, right: 99.0, bottom: 99.0 }, 8.0, D2D1_COLOR_F { r: 0.5, g: 0.5, b: 0.5, a: 0.5 })?; c.text("Hello", 13.0, false, Align::Left, D2D_RECT_F { left: 9.0, top: 9.0, right: 99.0, bottom: 99.0 }, D2D1_COLOR_F { r: 0.5, g: 0.5, b: 0.5, a: 0.5 }) }).unwrap();
            let drawn = private();
            println!("device {i}: {} KB in {took:?}, drawn with {} KB more", bare - before, drawn as isize - bare as isize);
            unsafe { d.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>().unwrap().Trim() };
            println!("   after a trim {} KB", private() as isize - drawn as isize);
            before = private();
            kept.push((d, c));
        }
        kept.clear();
        println!("all gone: {} KB", private());
    }
}
