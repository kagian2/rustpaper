//! Still pictures (drawn once, then free) and animated GIFs.

use std::{fs::File, io::BufReader, path::Path};

use anyhow::{Context, Result};
use image::{AnimationDecoder, Frames, RgbaImage, codecs::gif::GifDecoder, imageops::FilterType};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D11::*};

use super::{Frame, Wallpaper, place, place_adjusted};
use crate::{
    config::{Adjust, Config, Fit},
    gpu::{Gpu, Surface},
    parallax,
};

const PS: &str = "
cbuffer Place : register(b0) { float2 scale; float2 offset; };
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float4 main(float4 pos : SV_Position) : SV_Target {
    float2 size; tex.GetDimensions(size.x, size.y);
    float2 uv = pos.xy * scale + offset;
    if (any(uv < 0) || any(uv > 1)) return float4(0, 0, 0, 1);
    float4 c = tex.Sample(smp, uv);
    return float4(c.rgb * c.a, 1);
}";

struct Quad {
    surface: Surface,
    ps: ID3D11PixelShader,
    buffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    place: [f32; 4],
    src: (u32, u32),
    fit: Fit,
    adjust: Adjust,
    parallax: u32,
    drift: [f32; 2],
}

impl Quad {
    fn new(gpu: &Gpu, hwnd: HWND, dst: (u32, u32), src: (u32, u32), fit: Fit) -> Result<Self> {
        let (texture, view) = gpu.texture(src.0, src.1)?;
        let mut quad = Self {
            surface: Surface::new(gpu, hwnd, dst)?,
            ps: gpu.pixel_shader(PS, "main")?,
            buffer: gpu.constants(16)?,
            sampler: gpu.sampler()?,
            texture,
            view,
            place: [0.0; 4],
            src,
            fit,
            adjust: Adjust::default(),
            parallax: 0,
            drift: [0.0; 2],
        };
        quad.adjust(gpu, &Adjust::default())?;
        Ok(quad)
    }

    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.adjust = a.clone();
        self.arrange();
        self.surface.tune(gpu, a)
    }

    fn arrange(&mut self) {
        let dst = self.surface.size;
        let at = place_adjusted(self.src, dst, self.fit, &self.adjust);
        let (s, o) = parallax::moved(at, self.parallax, self.drift, self.fit == Fit::Contain);
        self.place = [s[0] / dst.0 as f32, s[1] / dst.1 as f32, o[0], o[1]];
    }

    fn set_parallax(&mut self, strength: u32) {
        if std::mem::replace(&mut self.parallax, strength) != strength {
            self.arrange();
        }
    }

    /// True if the picture has to be drawn again for that.
    fn drift(&mut self, to: [f32; 2]) -> bool {
        let new = self.parallax > 0 && std::mem::replace(&mut self.drift, to) != to;
        if new {
            self.arrange();
        }
        new
    }

    fn show(&self, gpu: &Gpu, pixels: &RgbaImage) -> Result<()> {
        unsafe {
            gpu.ctx.UpdateSubresource(&self.texture, 0, None, pixels.as_ptr() as _, pixels.width() * 4, 0);
        }
        self.draw(gpu)
    }

    fn draw(&self, gpu: &Gpu) -> Result<()> {
        let texture = Some((&self.view, &self.sampler));
        gpu.draw(self.surface.target()?, self.surface.size, &self.ps, (&self.buffer, &self.place), texture);
        self.surface.present(gpu)
    }
}

/// A picture from a file, no larger than this screen needs it.
pub fn fitted(path: &Path, size: (u32, u32), fit: Fit) -> Result<RgbaImage> {
    let img = image::ImageReader::open(path)?
        .with_guessed_format()?
        .decode()
        .with_context(|| format!("decoding {}", path.display()))?;
    // Shrink big photos properly here; the GPU only does small corrections.
    let (scale, _) = place((img.width(), img.height()), size, fit);
    let want = |dst: u32, s: f32| (dst as f32 / s).ceil() as u32;
    let (w, h) = (want(size.0, scale[0]), want(size.1, scale[1]));
    let large = img.width() > w || img.height() > h;
    let img = if large { img.resize_exact(w.min(img.width()), h.min(img.height()), FilterType::CatmullRom) } else { img };
    Ok(img.into_rgba8())
}

pub struct Still {
    quad: Quad,
    pixels: Option<RgbaImage>,
}

impl Still {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        let pixels = fitted(path, size, fit)?;
        let quad = Quad::new(gpu, hwnd, size, pixels.dimensions(), fit)?;
        Ok(Self { quad, pixels: Some(pixels) })
    }
}

impl Wallpaper for Still {
    fn frame(&mut self, gpu: &Gpu, f: &Frame) -> Result<()> {
        self.quad.drift(f.drift);
        // The pixels live on the GPU from here on.
        match self.pixels.take() {
            Some(p) => self.quad.show(gpu, &p),
            // Asked again only after a change, or while it moves.
            None => self.quad.draw(gpu),
        }
    }
    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.quad.adjust(gpu, a)
    }
    fn configure(&mut self, config: &Config) {
        self.quad.set_parallax(config.wallpaper.parallax);
    }
    fn drifts(&self) -> bool {
        self.quad.parallax > 0
    }
    fn is_static(&self) -> bool {
        true
    }
}

/// Decoded one frame at a time, so long GIFs do not fill memory.
pub struct Gif {
    quad: Quad,
    path: std::path::PathBuf,
    frames: Frames<'static>,
    next_at: f64,
}

fn gif_frames(path: &Path) -> Result<Frames<'static>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(GifDecoder::new(BufReader::new(file))?.into_frames())
}

impl Gif {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        let first = gif_frames(path)?.next().context("the GIF is empty")??;
        let quad = Quad::new(gpu, hwnd, size, first.buffer().dimensions(), fit)?;
        Ok(Self { quad, path: path.into(), frames: gif_frames(path)?, next_at: 0.0 })
    }
}

impl Wallpaper for Gif {
    fn frame(&mut self, gpu: &Gpu, f: &Frame) -> Result<()> {
        let moved = self.quad.drift(f.drift);
        if f.time < self.next_at {
            return if moved { self.quad.draw(gpu) } else { Ok(()) };
        }
        let frame = match self.frames.next() {
            Some(Ok(frame)) => frame,
            // The end, or a damaged tail: start over.
            _ => {
                self.frames = gif_frames(&self.path)?;
                self.frames.next().context("the GIF is empty")??
            }
        };
        let (n, d) = frame.delay().numer_denom_ms();
        // Browsers treat near-zero delays as 100 ms; GIFs are made for that.
        let ms = Some(n as f64 / d as f64).filter(|ms| *ms > 10.0).unwrap_or(100.0);
        self.next_at = f.time.max(self.next_at + ms / 1000.0).min(f.time + ms / 1000.0);
        self.quad.show(gpu, frame.buffer())
    }
    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.quad.adjust(gpu, a)
    }
    fn configure(&mut self, config: &Config) {
        self.quad.set_parallax(config.wallpaper.parallax);
    }
    fn drifts(&self) -> bool {
        self.quad.parallax > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    /// Draws into a window nobody sees, and reads back what would be there.
    #[test]
    #[ignore]
    fn moves_with_the_mouse() {
        let size = (1920, 1080);
        let gpu = Gpu::new().unwrap();
        let hwnd = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), windows_core::w!("STATIC"), None, WS_POPUP, 0, 0, 1920, 1080, None, None, None, None).unwrap()
        };
        let file = std::env::temp_dir().join(format!("rustpaper-parallax-{}.png", std::process::id()));
        // Brighter to the right in red, and downwards in green.
        RgbaImage::from_fn(size.0, size.1, |x, y| image::Rgba([(x * 255 / 1920) as u8, 40 + (y * 200 / 1080) as u8, 200, 255])).save(&file).unwrap();
        let mut w = Still::new(&gpu, hwnd, size, &file, Fit::Cover).unwrap();
        let _ = std::fs::remove_file(&file);
        let frame = |drift| Frame { time: 0.0, fps: 30, cursor: None, drift, taps: &[], audio: &crate::audio::SILENCE };
        let look = |w: &mut Still, drift| {
            w.frame(&gpu, &frame(drift)).unwrap();
            let q = &w.quad;
            let shot = gpu.offscreen(size.0, size.1, |t| gpu.draw(t, size, &q.ps, (&q.buffer, &q.place), Some((&q.view, &q.sampler)))).unwrap();
            [(0, 0), (960, 540), (1919, 1079)].map(|(x, y)| shot.get_pixel(x, y).0)
        };
        let off = look(&mut w, [1.0, 1.0]);
        assert!(!w.drifts() && off == look(&mut w, [0.0, 0.0]), "off means off");
        let mut c = Config::default();
        c.wallpaper.parallax = 100;
        w.configure(&c);
        assert!(w.drifts());
        let all = [-1.0, 0.0, 1.0].map(|d| look(&mut w, [d, d]));
        println!("{off:?}\n{all:?}");
        for [first, middle, last] in all {
            assert!(first[2] == 200 && last[2] == 200 && middle[2] == 200, "an edge shows");
        }
        // 4 percent of the width each way, a little less as it is zoomed in.
        let red = all.map(|a| a[1][0] as i32);
        assert!((red[1] - 127).abs() <= 1 && (7..=11).contains(&(red[2] - red[1])) && (7..=11).contains(&(red[1] - red[0])), "{red:?}");
        let began = std::time::Instant::now();
        for i in 0..300 {
            w.frame(&gpu, &frame([i as f32 / 300.0, 0.0])).unwrap();
        }
        println!("{:.0} us a frame", began.elapsed().as_secs_f64() / 300.0 * 1e6);
    }
}
