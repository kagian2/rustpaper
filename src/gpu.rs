//! The one Direct3D 11 device everything shares, plus swap chains and timing.

use anyhow::{Context, Result, anyhow, bail};
use image::RgbaImage;
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct3D::{Fxc::*, *},
        Direct3D11::*,
        Dxgi::{Common::*, *},
    },
    Media::MediaFoundation::*,
};
use windows_core::{Interface, PCSTR, s};

use crate::config::Adjust;

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    /// Hands the device to Media Foundation for hardware video decoding.
    pub video: IMFDXGIDeviceManager,
    factory: IDXGIFactory2,
    fullscreen_vs: ID3D11VertexShader,
}

/// Color changes and blur, applied to a finished picture.
const TUNE: &str = "
cbuffer Tune : register(b0) { float brightness, contrast, color, warmth; float2 radius; float lod, pad; float2 pixel, pad2; };
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float4 main(float4 pos : SV_Position) : SV_Target {
    float2 uv = pos.xy * pixel;
    float3 c = 0;
    if (lod < 0) c = tex.SampleLevel(smp, uv, 0).rgb;
    else {
        // Points on a spiral, each reading an already smaller copy.
        float total = 0;
        for (int i = 0; i < 24; i++) {
            float r = sqrt((i + 0.5) / 24.0), a = i * 2.399963;
            float w = exp(-2.0 * r * r);
            c += w * tex.SampleLevel(smp, uv + float2(cos(a), sin(a)) * r * radius, lod).rgb;
            total += w;
        }
        c /= total;
    }
    c *= 1 + brightness;
    c = (c - 0.5) * (1 + contrast) + 0.5;
    c = lerp(dot(c, float3(0.2126, 0.7152, 0.0722)), c, 1 + color);
    c *= float3(1 + 0.22 * warmth, 1, 1 - 0.22 * warmth);
    return float4(saturate(c), 1);
}";

const VS: &str = "float4 main(uint i : SV_VertexID) : SV_Position {
    return float4(i == 1 ? 3 : -1, i == 2 ? -3 : 1, 0, 1); }";

impl Gpu {
    pub fn new() -> Result<Self> {
        let began = std::time::Instant::now();
        unsafe {
            log::debug!("creating the GPU device");
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                    // Threads of the driver's own only cost here: a third of the
                    // processor time without them, and steadier pictures.
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("no Direct3D 11 GPU available")?;
            let (device, ctx) = (device.unwrap(), ctx.unwrap());
            // The video decoder uses the device from its own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

            log::debug!("device ready after {:?}", began.elapsed());

            let dxgi: IDXGIDevice1 = device.cast()?;
            // Lose every scheduling contest against games and other apps.
            if let Err(e) = dxgi.SetGPUThreadPriority(-7) {
                log::warn!("could not lower GPU priority: {e}");
            }
            dxgi.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;

            MFStartup(MF_VERSION, MFSTARTUP_FULL).context("Media Foundation is missing")?;
            let (mut token, mut video) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut video)?;
            let video = video.unwrap();
            video.ResetDevice(&device, token)?;

            log::debug!("video ready after {:?}", began.elapsed());

            let mut vs = None;
            device.CreateVertexShader(&compile(VS, s!("main"), s!("vs_5_0"))?, None, Some(&mut vs))?;
            Ok(Self { device, ctx, video, factory, fullscreen_vs: vs.unwrap() })
        }
    }

    /// The driver restarted or the GPU went away; everything must be rebuilt.
    pub fn lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    pub fn pixel_shader(&self, hlsl: &str, entry: &str) -> Result<ID3D11PixelShader> {
        let entry = format!("{entry}\0");
        let code = compile(hlsl, PCSTR(entry.as_ptr()), s!("ps_5_0"))?;
        let mut ps = None;
        unsafe { self.device.CreatePixelShader(&code, None, Some(&mut ps))? };
        Ok(ps.unwrap())
    }

    pub fn constants(&self, size: usize) -> Result<ID3D11Buffer> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size.next_multiple_of(16) as u32,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut b = None;
        unsafe { self.device.CreateBuffer(&desc, None, Some(&mut b))? };
        Ok(b.unwrap())
    }

    /// Smooth, without repeating at the edges.
    pub fn sampler(&self) -> Result<ID3D11SamplerState> {
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe { self.device.CreateSamplerState(&desc, Some(&mut sampler))? };
        Ok(sampler.unwrap())
    }

    pub fn texture(&self, w: u32, h: u32) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let desc = tex_desc(w, h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_SHADER_RESOURCE);
        let (mut tex, mut view) = (None, None);
        unsafe {
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.device.CreateShaderResourceView(&tex, None, Some(&mut view))?;
            Ok((tex, view.unwrap()))
        }
    }

    /// Run a pixel shader over the whole target.
    pub fn draw<T>(
        &self,
        target: &ID3D11RenderTargetView,
        (w, h): (u32, u32),
        ps: &ID3D11PixelShader,
        (buffer, data): (&ID3D11Buffer, &T),
        texture: Option<(&ID3D11ShaderResourceView, &ID3D11SamplerState)>,
    ) {
        let c = &self.ctx;
        unsafe {
            c.UpdateSubresource(buffer, 0, None, data as *const T as _, 0, 0);
            c.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: w as f32,
                Height: h as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.fullscreen_vs, None);
            c.PSSetShader(ps, None);
            c.PSSetConstantBuffers(0, Some(&[Some(buffer.clone())]));
            if let Some((view, sampler)) = texture {
                c.PSSetShaderResources(0, Some(&[Some(view.clone())]));
                c.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
            }
            c.Draw(3, 0);
        }
    }

    /// Render once into memory and read the pixels back.
    pub fn offscreen(
        &self,
        w: u32,
        h: u32,
        draw: impl FnOnce(&ID3D11RenderTargetView),
    ) -> Result<RgbaImage> {
        unsafe {
            let desc = tex_desc(w, h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_RENDER_TARGET);
            let (mut tex, mut rtv, mut staging) = (None, None, None);
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            draw(rtv.as_ref().unwrap());

            let desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..desc
            };
            self.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.unwrap();
            self.ctx.CopyResource(&staging, &tex);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h as usize {
                let row = (map.pData as *const u8).add(y * map.RowPitch as usize);
                out.extend_from_slice(std::slice::from_raw_parts(row, w as usize * 4));
            }
            self.ctx.Unmap(&staging, 0);
            out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            RgbaImage::from_raw(w, h, out).ok_or_else(|| anyhow!("bad readback size"))
        }
    }

    /// Have a picture painted in the decoder's own format and read it back:
    /// all of the brightness, then the colors.
    pub fn nv12(&self, (w, h): (u32, u32), draw: impl FnOnce(&ID3D11Texture2D) -> Result<()>) -> Result<Vec<u8>> {
        unsafe {
            let desc = tex_desc(w, h, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET);
            let (mut tex, mut staging) = (None, None);
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            draw(&tex)?;
            let desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..desc
            };
            self.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.unwrap();
            self.ctx.CopyResource(&staging, &tex);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let mut out = Vec::with_capacity((w * h * 3 / 2) as usize);
            for y in 0..(h * 3 / 2) as usize {
                let row = (map.pData as *const u8).add(y * map.RowPitch as usize);
                out.extend_from_slice(std::slice::from_raw_parts(row, w as usize));
            }
            self.ctx.Unmap(&staging, 0);
            Ok(out)
        }
    }
}

fn tex_desc(w: u32, h: u32, format: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BindFlags: bind.0 as u32,
        ..Default::default()
    }
}

pub fn compile(src: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    unsafe {
        let blob = |b: &ID3DBlob| {
            std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
        };
        let (mut code, mut errors) = (None, None);
        let r = D3DCompile(
            src.as_ptr() as _,
            src.len(),
            None,
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        );
        match (r, code) {
            (Ok(()), Some(c)) => Ok(blob(&c)),
            (r, _) => bail!(
                "shader did not compile: {}",
                errors.map(|e| String::from_utf8_lossy(&blob(&e)).into_owned()).unwrap_or(format!("{r:?}"))
            ),
        }
    }
}

/// A swap chain on a wallpaper window. It may be smaller than the window;
/// Windows scales it up for free during composition.
pub struct Surface {
    swap: IDXGISwapChain1,
    target: Option<ID3D11RenderTargetView>,
    pub size: (u32, u32),
    tune: Option<Tune>,
}

/// The picture is drawn here first when it needs changes.
struct Tune {
    texture: ID3D11Texture2D,
    target: ID3D11RenderTargetView,
    view: ID3D11ShaderResourceView,
    ps: ID3D11PixelShader,
    buffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    adjust: Adjust,
}

impl Tune {
    fn new(gpu: &Gpu, (w, h): (u32, u32), adjust: &Adjust) -> Result<Self> {
        let mut desc = tex_desc(w, h, FORMAT, D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET);
        desc.MipLevels = 0;
        desc.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32;
        let (mut tex, mut target, mut view) = (None, None, None);
        unsafe {
            gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let texture = tex.unwrap();
            gpu.device.CreateRenderTargetView(&texture, None, Some(&mut target))?;
            gpu.device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
            Ok(Self {
                texture,
                target: target.unwrap(),
                view: view.unwrap(),
                ps: gpu.pixel_shader(TUNE, "main")?,
                buffer: gpu.constants(48)?,
                sampler: gpu.sampler()?,
                adjust: adjust.clone(),
            })
        }
    }

    fn apply(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32)) {
        let a = &self.adjust;
        let part = |v: i32| v as f32 / 100.0;
        // The same share of the screen at every resolution.
        let radius = part(a.blur) * part(a.blur) * size.1 as f32 * 0.09;
        let (w, h) = (size.0 as f32, size.1 as f32);
        let lod = if a.blur > 0 { (radius / 3.0).max(1.0).log2() } else { -1.0 };
        let data: [f32; 12] = [
            part(a.brightness), part(a.contrast), part(a.color), part(a.warmth),
            radius / w, radius / h, lod, 0.0,
            1.0 / w, 1.0 / h, 0.0, 0.0,
        ];
        unsafe {
            if a.blur > 0 {
                gpu.ctx.OMSetRenderTargets(None, None);
                gpu.ctx.GenerateMips(&self.view);
            }
            gpu.draw(target, size, &self.ps, (&self.buffer, &data), Some((&self.view, &self.sampler)));
            gpu.ctx.PSSetShaderResources(0, Some(&[None]));
        }
    }
}

impl Surface {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32)) -> Result<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | DXGI_USAGE_SHADER_INPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap = unsafe { gpu.factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None) }
            .context("creating the swap chain")?;
        let mut s = Self { swap, target: None, size, tune: None };
        s.bind(gpu)?;
        Ok(s)
    }

    fn bind(&mut self, gpu: &Gpu) -> Result<()> {
        unsafe { gpu.device.CreateRenderTargetView(&self.swap.GetBuffer::<ID3D11Texture2D>(0)?, None, Some(&mut self.target))? };
        Ok(())
    }

    /// Change colors or blur from the next frame on. Costs nothing when unused.
    pub fn tune(&mut self, gpu: &Gpu, adjust: &Adjust) -> Result<()> {
        match &mut self.tune {
            _ if !adjust.recolors() => self.tune = None,
            Some(t) => t.adjust = adjust.clone(),
            None => self.tune = Some(Tune::new(gpu, self.size, adjust)?),
        }
        Ok(())
    }

    pub fn texture(&self) -> Result<ID3D11Texture2D> {
        match &self.tune {
            Some(t) => Ok(t.texture.clone()),
            None => Ok(unsafe { self.swap.GetBuffer(0)? }),
        }
    }

    pub fn target(&self) -> Result<&ID3D11RenderTargetView> {
        match &self.tune {
            Some(t) => Ok(&t.target),
            None => self.target.as_ref().context("surface has no target"),
        }
    }

    pub fn resize(&mut self, gpu: &Gpu, size: (u32, u32)) -> Result<()> {
        if size == self.size {
            return Ok(());
        }
        self.target = None;
        unsafe {
            gpu.ctx.OMSetRenderTargets(None, None);
            gpu.ctx.Flush();
            self.swap.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        self.size = size;
        if let Some(t) = &self.tune {
            self.tune = Some(Tune::new(gpu, size, &t.adjust)?);
        }
        self.bind(gpu)
    }

    pub fn present(&self, gpu: &Gpu) -> Result<()> {
        if let (Some(t), Some(target)) = (&self.tune, &self.target) {
            t.apply(gpu, target, self.size);
        }
        unsafe { self.swap.Present(0, DXGI_PRESENT(0)).ok() }.context("presenting a frame")
    }
}

/// Measures how long the GPU really spends on a frame, without stalling.
pub struct Timer {
    span: ID3D11Query,
    marks: [ID3D11Query; 2],
    waiting: bool,
}

impl Timer {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        let make = |kind| -> Result<ID3D11Query> {
            let mut q = None;
            let desc = D3D11_QUERY_DESC { Query: kind, MiscFlags: 0 };
            unsafe { gpu.device.CreateQuery(&desc, Some(&mut q))? };
            Ok(q.unwrap())
        };
        Ok(Self {
            span: make(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
            marks: [make(D3D11_QUERY_TIMESTAMP)?, make(D3D11_QUERY_TIMESTAMP)?],
            waiting: false,
        })
    }

    /// Time `draw`. Returns seconds from an earlier frame once available.
    pub fn measure(&mut self, gpu: &Gpu, draw: impl FnOnce()) -> Option<f64> {
        let done = if self.waiting { self.read(gpu) } else { None };
        if self.waiting {
            draw();
            return None;
        }
        unsafe {
            gpu.ctx.Begin(&self.span);
            gpu.ctx.End(&self.marks[0]);
            draw();
            gpu.ctx.End(&self.marks[1]);
            gpu.ctx.End(&self.span);
        }
        self.waiting = true;
        done.filter(|s| *s >= 0.0)
    }

    /// Results that are not ready leave the output untouched (still zero).
    fn read(&mut self, gpu: &Gpu) -> Option<f64> {
        unsafe {
            let mut span = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
            let mut t = [0u64; 2];
            gpu.ctx.GetData(&self.span, Some(&mut span as *mut _ as _), size_of_val(&span) as u32, 0).ok()?;
            for (q, t) in self.marks.iter().zip(&mut t) {
                gpu.ctx.GetData(q, Some(t as *mut u64 as _), 8, 0).ok()?;
            }
            if span.Frequency == 0 || t[0] == 0 || t[1] == 0 {
                return None;
            }
            self.waiting = false;
            if span.Disjoint.as_bool() {
                return Some(-1.0);
            }
            Some(t[1].saturating_sub(t[0]) as f64 / span.Frequency as f64)
        }
    }
}
