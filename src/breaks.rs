//! Windows that open and close in pieces, or in flames. All of it is a picture
//! of the window; the window itself has nothing to do with it.

use std::{f32::consts::PI, time::Instant};

use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::{
    Direct3D11::*,
    Dxgi::{Common::*, *},
};
use windows_core::{PCSTR, s};

use crate::{config::Appear, gpu};

/// How often it takes as long as the usual ways.
pub fn slower(how: Appear) -> f32 {
    match how {
        Appear::Shatter => 1.9,
        Appear::Burn => 2.3,
        Appear::Glitch => 1.3,
        Appear::Fold => 1.15,
        _ => 1.0,
    }
}

/// Always the same for the same number, 0 to 1.
fn dice(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
    x = (x ^ x >> 15).wrapping_mul(0x85eb_ca6b);
    x = (x ^ x >> 13).wrapping_mul(0xc2b2_ae35);
    ((x ^ x >> 16) >> 8) as f32 / 0xff_ffff as f32
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The parts of a window of this size, or none if it stays whole.
pub fn cuts(how: Appear, (w, h): (i32, i32)) -> Vec<[i32; 4]> {
    let (across, down) = match how {
        Appear::Fold => (1, 4),
        Appear::Glitch => (1, 14),
        Appear::Shatter => ((w / 150).clamp(4, 8), (h / 130).clamp(3, 6)),
        _ => return Vec::new(),
    };
    let mut all = Vec::new();
    for y in 0..down {
        for x in 0..across {
            all.push([w * x / across, h * y / down, w * (x + 1) / across, h * (y + 1) / down]);
        }
    }
    all
}

/// Where a part is: 0 is in place, 1 is gone. The matrix of a flat picture,
/// row by row, and how much of it one sees.
pub fn part(how: Appear, i: usize, cut: [i32; 4], (w, _): (f32, f32), t: f32) -> ([f32; 6], f32) {
    let [l, top, r, b] = cut.map(|v| v as f32);
    let i = i as u32;
    let t = t.clamp(0.0, 1.0);
    match how {
        Appear::Shatter => {
            // One after the other, and then it falls.
            let late = dice(i) * 0.3;
            let t = ((t - late) / (1.0 - late)).max(0.0);
            let (cx, cy) = ((r - l) / 2.0, (b - top) / 2.0);
            let (sin, cos) = ((dice(i + 100) - 0.5) * 2.6 * t).sin_cos();
            let x = ((l + cx) / w - 0.5) * 170.0 * t + (dice(i + 200) - 0.5) * 70.0 * t;
            let y = (-70.0 - 50.0 * dice(i + 300)) * t + 420.0 * t * t;
            let at = (l + cx + x - cx * cos + cy * sin, top + cy + y - cx * sin - cy * cos);
            ([cos, sin, -sin, cos, at.0, at.1], 1.0 - smooth((t - 0.45) / 0.55))
        }
        Appear::Glitch => {
            let beat = (t * 12.0) as u32;
            let jump = (dice(i * 31 + beat * 977) - 0.5) * 130.0 * t.sqrt();
            let gone = t >= 1.0 || dice(i * 17 + beat * 131 + 7) < t * 0.75;
            let jump = if t <= 0.0 { 0.0 } else { jump };
            ([1.0, 0.0, 0.0, 1.0, l + jump, top], if gone { 0.0 } else { 1.0 })
        }
        _ => ([1.0, 0.0, 0.0, 1.0, l, top], 1.0 - smooth(t)),
    }
}

/// For a window that folds: the line `part` of 0 to 1 below its top.
/// Left end, right end and height.
pub fn crease(part: f32, line: usize, (w, h): (f32, f32), t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let lean = (t * PI / 2.0).sin() * 0.06 * w;
    let inset = if line % 2 == 1 { lean } else { -lean * 0.25 };
    (inset, w - inset, h / 2.0 + (part - 0.5) * h * (1.0 - t))
}

pub fn fold_seen(t: f32) -> f32 {
    1.0 - smooth((t - 0.55) / 0.45)
}

const SHADER: &str = r"
cbuffer C : register(b0) { float2 size; float t; float mode; float round_; float seed; float2 pad; };
Texture2D pic : register(t0);
SamplerState smp : register(s0);
float hash(float2 p) { p = frac(p * float2(123.34, 456.21)); p += dot(p, p + 45.32); return frac(p.x * p.y); }
float noise(float2 p) {
    float2 i = floor(p), f = frac(p); f = f * f * (3 - 2 * f);
    return lerp(lerp(hash(i), hash(i + float2(1, 0)), f.x), lerp(hash(i + float2(0, 1)), hash(i + float2(1, 1)), f.x), f.y);
}
float cloud(float2 p) { return noise(p) * .5 + noise(p * 2.1 + 7) * .27 + noise(p * 4.3 + 3) * .15 + noise(p * 9.1) * .08; }
float inside(float2 px) {
    float2 d = abs(px - size / 2) - size / 2 + round_;
    return saturate(.5 - (length(max(d, 0)) + min(max(d.x, d.y), 0) - round_));
}
float4 burn(float2 uv, float2 px) {
    float n = cloud(px / 95 + seed);
    float k = n * .62 + (1 - uv.y) * .5 - (t * 1.06 + .1);
    float m = inside(px);
    float3 c = pic.Sample(smp, uv).rgb;
    float there = smoothstep(0, .008, k);
    c *= smoothstep(-.01, .1, k);
    // The edge glows, and flickers a little.
    float live = saturate(t * 12) * saturate((1 - t) * 9);
    float hot = k > 0 ? exp(-k * 48) : exp(k * 75);
    hot *= live * (.75 + .5 * noise(px / 14 + float2(0, t * 40)));
    float3 glow = float3(1.5, .5, .09) * hot + float3(1, .95, .6) * pow(hot, 6) * .7;
    // Sparks where it has just been.
    float2 cell = floor(px / 5);
    float spark = step(.985, hash(cell + floor(t * 22))) * saturate(k * 9 + 1) * step(k, 0) * live;
    glow += float3(1.2, .55, .15) * spark;
    return float4(saturate(c * there + glow), there) * m;
}
float4 glitch(float2 uv, float2 px) {
    float beat = floor(t * 14);
    float row = floor(uv.y * 16 + hash(float2(beat, 3)) * 2);
    float amp = sqrt(t) * .11;
    float off = (hash(float2(row, beat + seed)) - .5) * 2 * amp * step(.35, hash(float2(row + 9, beat)));
    float split = .004 + t * .01;
    float2 a = uv + float2(off, 0);
    float2 r = a + float2(split, 0), b = a - float2(split, 0);
    float3 c = float3(pic.Sample(smp, r).r, pic.Sample(smp, a).g, pic.Sample(smp, b).b);
    float3 on = float3(r.x > 0 && r.x < 1, a.x > 0 && a.x < 1, b.x > 0 && b.x < 1);
    c *= on;
    float keep = step(t * t * 1.1, hash(float2(row + 31, beat + 5)));
    float lines = 1 - .25 * t * step(.5, frac(px.y / 4));
    return float4(c * lines, max(on.r, max(on.g, on.b))) * keep * inside(px);
}
float4 main(float4 pos : SV_Position) : SV_Target {
    float2 px = pos.xy, uv = px / size;
    return mode < .5 ? burn(uv, px) : glitch(uv, px);
}
";
const VERTEX: &str = r"float4 main(uint i : SV_VertexID) : SV_Position { float2 p = float2((i << 1) & 2, i & 2); return float4(p * float2(2, -2) + float2(-1, 1), 0, 1); }";

/// A picture that a shader takes apart, drawn by us again and again.
pub struct Fire {
    device: ID3D11Device,
    /// Commands are written here, so nobody else's are disturbed.
    later: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    view: ID3D11ShaderResourceView,
    smp: ID3D11SamplerState,
    buffer: ID3D11Buffer,
    values: [f32; 8],
    pub began: Option<Instant>,
}

pub fn burns(how: Appear) -> bool {
    matches!(how, Appear::Burn | Appear::Glitch)
}

/// Compiled once.
fn code() -> Result<&'static (Vec<u8>, Vec<u8>)> {
    static CODE: std::sync::OnceLock<Option<(Vec<u8>, Vec<u8>)>> = std::sync::OnceLock::new();
    let made = CODE.get_or_init(|| {
        let both = gpu::compile(VERTEX, s!("main"), s!("vs_5_0")).and_then(|v| Ok((v, gpu::compile(SHADER, PCSTR(c"main".as_ptr() as _), s!("ps_5_0"))?)));
        both.inspect_err(|e| log::warn!("window animations: {e:#}")).ok()
    });
    made.as_ref().context("no shader")
}

impl Fire {
    /// `px` is BGRA.
    pub fn new(device: &ID3D11Device, how: Appear, px: &[u8], (w, h): (u32, u32), round: f32) -> Result<Self> {
        ensure!(px.len() == (w * h * 4) as usize, "odd size");
        let (vs, ps) = code()?;
        unsafe {
            let (mut later, mut vertex, mut pixel, mut texture, mut view, mut smp, mut buffer) = (None, None, None, None, None, None, None);
            device.CreateDeferredContext(0, Some(&mut later))?;
            device.CreateVertexShader(vs, None, Some(&mut vertex))?;
            device.CreatePixelShader(ps, None, Some(&mut pixel))?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8X8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
            device.CreateTexture2D(&desc, Some(&data), Some(&mut texture))?;
            device.CreateShaderResourceView(texture.as_ref().context("no texture")?, None, Some(&mut view))?;
            let clamp = D3D11_TEXTURE_ADDRESS_CLAMP;
            let linear = D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: clamp, AddressV: clamp, AddressW: clamp, MaxLOD: f32::MAX, ..Default::default() };
            device.CreateSamplerState(&linear, Some(&mut smp))?;
            let desc = D3D11_BUFFER_DESC { ByteWidth: 32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            device.CreateBuffer(&desc, None, Some(&mut buffer))?;
            Ok(Self {
                device: device.clone(),
                later: later.context("no context")?,
                vertex: vertex.context("no shader")?,
                pixel: pixel.context("no shader")?,
                view: view.context("no view")?,
                smp: smp.context("no sampler")?,
                buffer: buffer.context("no buffer")?,
                values: [w as f32, h as f32, 0.0, (how == Appear::Glitch) as u8 as f32, round, (w * 7 + h) as f32 % 53.0, 0.0, 0.0],
                began: None,
            })
        }
    }

    /// At `t` of 0 to 1. Nobody else may draw with the device meanwhile.
    pub fn draw(&mut self, swap: &IDXGISwapChain1, t: f32) -> Result<()> {
        self.values[2] = t;
        let (w, h) = (self.values[0], self.values[1]);
        unsafe {
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut target = None;
            self.device.CreateRenderTargetView(&back, None, Some(&mut target))?;
            let c = &self.later;
            c.UpdateSubresource(&self.buffer, 0, None, self.values.as_ptr() as _, 32, 0);
            c.OMSetRenderTargets(Some(&[target]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
            c.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vertex, None);
            c.PSSetShader(&self.pixel, None);
            c.PSSetShaderResources(0, Some(&[Some(self.view.clone())]));
            c.PSSetSamplers(0, Some(&[Some(self.smp.clone())]));
            c.PSSetConstantBuffers(0, Some(&[Some(self.buffer.clone())]));
            c.Draw(3, 0);
            let mut list = None;
            c.FinishCommandList(false, Some(&mut list))?;
            self.device.GetImmediateContext()?.ExecuteCommandList(&list.context("no commands")?, true);
            swap.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Appear; 3] = [Appear::Fold, Appear::Shatter, Appear::Glitch];

    #[test]
    fn parts_are_the_whole_window() {
        for how in ALL {
            for size in [(200, 90), (1337, 771), (2560, 1440)] {
                let all = cuts(how, size);
                assert!(all.len() > 3 && all.len() <= 48, "{how:?} {}", all.len());
                assert_eq!(all.iter().map(|[l, t, r, b]| (r - l) * (b - t)).sum::<i32>(), size.0 * size.1, "{how:?}");
            }
        }
        assert!(cuts(Appear::Pop, (800, 600)).is_empty() && cuts(Appear::Burn, (800, 600)).is_empty());
    }

    #[test]
    fn parts_begin_in_place_and_end_unseen() {
        let size = (900.0, 600.0);
        for how in [Appear::Shatter, Appear::Glitch] {
            for (i, c) in cuts(how, (900, 600)).into_iter().enumerate() {
                let (m, seen) = part(how, i, c, size, 0.0);
                assert_eq!((m, seen), ([1.0, 0.0, 0.0, 1.0, c[0] as f32, c[1] as f32], 1.0), "{how:?} {i}");
                assert!(part(how, i, c, size, 1.0).1 < 0.001, "{how:?} {i}");
            }
        }
        assert_eq!(crease(0.25, 1, size, 0.0), (0.0, 900.0, 150.0));
        assert!((crease(1.0, 4, size, 1.0).2 - 300.0).abs() < 0.01 && fold_seen(1.0) < 0.001 && fold_seen(0.0) == 1.0);
    }

    /// Some moments of the two that are drawn, into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_the_flames() {
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let shot = image::open(std::env::var("RP_WALL").unwrap()).unwrap().resize_to_fill(640, 400, image::imageops::FilterType::Triangle).into_rgba8();
        let px: Vec<u8> = shot.pixels().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        let device = crate::paint::device().unwrap();
        for (how, name) in [(Appear::Burn, "burn"), (Appear::Glitch, "glitch")] {
            let canvas = crate::paint::Canvas::bare(device.clone(), (640, 400), 1.0).unwrap();
            let mut fire = Fire::new(&device, how, &px, (640, 400), 8.0).unwrap();
            let mut sheet = image::RgbaImage::from_pixel(1920, 800, image::Rgba([30, 50, 90, 255]));
            for (n, t) in [0.0, 0.2, 0.4, 0.6, 0.8, 0.95].into_iter().enumerate() {
                fire.draw(canvas.swap(), t).unwrap();
                let s = canvas.snapshot().unwrap();
                let (x, y) = (n as u32 % 3 * 640, n as u32 / 3 * 400);
                for (px, py, c) in s.enumerate_pixels() {
                    let to = sheet.get_pixel_mut(x + px, y + py);
                    for k in 0..3 {
                        to[k] = (c[k] as u32 + to[k] as u32 * (255 - c[3] as u32) / 255).min(255) as u8;
                    }
                }
            }
            sheet.save(dir.join(format!("{name}.png"))).unwrap();
        }
    }
}
