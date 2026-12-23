//! Still pictures (drawn once, then free) and animated GIFs.

use std::{fs::File, io::BufReader, path::Path};

use anyhow::{Context, Result};
use image::{AnimationDecoder, Frames, RgbaImage, codecs::gif::GifDecoder, imageops::FilterType};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D11::*};

use super::{Frame, Wallpaper, place, place_adjusted};
use crate::{
    config::{Adjust, Fit},
    gpu::{Gpu, Surface},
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
        };
        quad.adjust(gpu, &Adjust::default())?;
        Ok(quad)
    }

    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        let dst = self.surface.size;
        let (s, o) = place_adjusted(self.src, dst, self.fit, a);
        self.place = [s[0] / dst.0 as f32, s[1] / dst.1 as f32, o[0], o[1]];
        self.surface.tune(gpu, a)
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

pub struct Still {
    quad: Quad,
    pixels: Option<RgbaImage>,
}

impl Still {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        let img = image::ImageReader::open(path)?
            .with_guessed_format()?
            .decode()
            .with_context(|| format!("decoding {}", path.display()))?;
        // Shrink big photos properly here; the GPU only does small corrections.
        let (scale, _) = place((img.width(), img.height()), size, fit);
        let want = |dst: u32, s: f32| (dst as f32 / s).ceil() as u32;
        let (w, h) = (want(size.0, scale[0]), want(size.1, scale[1]));
        let img = if img.width() > w || img.height() > h {
            img.resize_exact(w.min(img.width()), h.min(img.height()), FilterType::CatmullRom)
        } else {
            img
        };
        let pixels = img.into_rgba8();
        let quad = Quad::new(gpu, hwnd, size, pixels.dimensions(), fit)?;
        Ok(Self { quad, pixels: Some(pixels) })
    }
}

impl Wallpaper for Still {
    fn frame(&mut self, gpu: &Gpu, _: &Frame) -> Result<()> {
        // The pixels live on the GPU from here on.
        match self.pixels.take() {
            Some(p) => self.quad.show(gpu, &p),
            // Asked again only after a change.
            None => self.quad.draw(gpu),
        }
    }
    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.quad.adjust(gpu, a)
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
        if f.time < self.next_at {
            return Ok(());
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
}
