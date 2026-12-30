//! A picture that moves: depth with the mouse, a slow camera, and weather in
//! front of it. One pass over the screen, and what is turned off costs nothing.

use std::path::Path;

use anyhow::Result;
use image::RgbaImage;
use serde_json::{Map, Value, json};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D11::*};

use super::{Frame, Wallpaper, image::fitted, place_adjusted, shader::Scaler};
use crate::{
    config::{Adjust, Config, Fit},
    gpu::{Gpu, Surface, Timer},
};

/// Name, words, and how much of it a new one has.
const KNOBS: [(&str, &str, u32); 9] = [
    ("depth", "Depth with the mouse", 60),
    ("sway", "Slow camera", 40),
    ("rain", "Rain", 0),
    ("snow", "Snow", 0),
    ("sparks", "Glowing dust", 30),
    ("fog", "Fog", 0),
    ("glow", "Glow of bright parts", 30),
    ("music", "Move with the music", 0),
    ("speed", "Speed", 50),
];

/// What can be changed, the way Lively writes it, so that the settings show it
/// like that of any other wallpaper.
pub fn knobs(values: &Map<String, Value>) -> Value {
    let one = |(name, text, usual): &(&str, &str, u32)| {
        let v = values.get(*name).and_then(Value::as_f64).unwrap_or(*usual as f64).clamp(0.0, 100.0);
        (name.to_string(), json!({ "type": "slider", "text": text, "min": 0, "max": 100, "value": v }))
    };
    Value::Object(KNOBS.iter().map(one).collect())
}

const PS: &str = "
cbuffer G : register(b0) {
    float2 scale; float2 offset;
    float2 size; float time; float bass;
    float2 drift; float depth; float sway;
    float rain; float snow; float sparks; float fog;
    float glow; float music; float2 rest;
};
Texture2D tex : register(t0);
SamplerState smp : register(s0);

float hash(float2 p) { p = frac(p * float2(123.34, 456.21)); p += dot(p, p + 45.32); return frac(p.x * p.y); }
float noise(float2 p) {
    float2 i = floor(p), f = frac(p); f = f * f * (3 - 2 * f);
    return lerp(lerp(hash(i), hash(i + float2(1, 0)), f.x), lerp(hash(i + float2(0, 1)), hash(i + 1), f.x), f.y);
}
float3 look(float2 uv) { float4 c = tex.SampleLevel(smp, uv, 0); return c.rgb * c.a; }

float4 main(float4 pos : SV_Position) : SV_Target {
    float2 s = pos.xy / size;
    float2 uv = pos.xy * scale + offset;
    if (any(uv < 0) || any(uv > 1)) return float4(0, 0, 0, 1);
    // What stands lower is most often nearer.
    float near = 0.25 + 0.75 * pow(s.y, 1.4);
    float2 cam = drift * depth * 0.018;
    cam += sway * 0.010 * float2(sin(time * 0.21), 0.6 * sin(time * 0.17 + 1.3));
    float zoom = sway * 0.018 * (0.5 + 0.5 * sin(time * 0.11)) + music * bass * 0.022;
    // Cut a little smaller, so that no edge comes into sight.
    float room = depth * 0.018 + sway * 0.028 + music * 0.022;
    float2 span = scale * size;
    float2 at = (s - 0.5) * (1 - 2 * room);
    at = at * (1 - zoom * near) + cam * near;
    uv = offset + span * (at + 0.5);
    float3 c = look(uv);
    float2 p = float2(s.x * size.x / size.y, s.y);

    [branch] if (glow > 0) {
        float3 sum = 0;
        [unroll] for (int i = 0; i < 10; i++) {
            float a = i * 2.399963; float r = 0.006 + 0.0035 * i;
            float3 t = look(uv + float2(cos(a) * size.y / size.x, sin(a)) * r * span);
            sum += max(t - 0.45, 0) * (1 - 0.06 * i);
        }
        c += sum * 0.14 * glow * (0.85 + 0.15 * sin(time * 0.7) + 1.2 * music * bass);
    }
    [branch] if (fog > 0) {
        float2 q = p * float2(1.6, 3.2) + float2(time * 0.045, 0);
        float n = noise(q) * 0.55 + noise(q * 2.1 + time * 0.03) * 0.3 + noise(q * 4.3 - time * 0.02) * 0.15;
        float a = saturate(fog * 1.15 * smoothstep(0.18, 0.72, n) * smoothstep(0.1, 0.95, s.y));
        c = lerp(c, lerp(float3(0.72, 0.76, 0.82), look(offset + span * 0.5), 0.25), a);
    }
    [branch] if (sparks > 0) {
        [unroll] for (int l = 0; l < 3; l++) {
            float2 q = (p + cam * (1.2 + l)) * (5.0 + l * 4.0) + float2(sin(time * 0.2 + l) * 0.4, time * (0.16 + 0.07 * l));
            float2 id = floor(q); float h = hash(id + l * 17.0);
            float2 o = 0.25 + 0.5 * float2(hash(id + 3.1), hash(id + 7.7)) - frac(q);
            float on = step(1 - sparks * 0.5, h) * (0.35 + 0.65 * sin(time * (0.6 + h) + h * 40));
            float d = dot(o, o);
            c += float3(1.0, 0.78, 0.48) * max(on, 0) * (0.0009 / (d + 0.0012) - 0.0028) * smoothstep(0.24, 0.02, d) * (1 + 1.5 * music * bass);
        }
    }
    [branch] if (rain > 0) {
        [unroll] for (int l = 0; l < 3; l++) {
            float2 q = float2((p.x + p.y * 0.10 + cam.x * (1 + l)) * (70 - l * 18), p.y * (2.6 - l * 0.5) - time * (3.4 + l * 0.5));
            float col = floor(q.x); q.y += hash(float2(col, l)) * 9;
            float2 id = float2(col, floor(q.y)); float2 f = frac(q);
            float on = step(1 - rain * 0.75, hash(id + l * 5.0));
            float streak = smoothstep(0.5, 0.0, abs(f.x - 0.5) * (4.0 - l * 0.6)) * smoothstep(0.0, 0.75, f.y) * smoothstep(1.0, 0.9, f.y);
            c += on * streak * (0.10 + 0.05 * l) * float3(0.80, 0.90, 1.0);
        }
        c *= 1 - 0.10 * rain;
    }
    [branch] if (snow > 0) {
        [unroll] for (int l = 0; l < 5; l++) {
            float k = 17.0 - l * 3.0;
            float2 q = (p + cam * (0.5 + l * 0.8)) * k;
            q.y -= time * (0.75 + 0.18 * l); q.x += sin(time * 0.35 + l * 1.7) * 0.6 + sin(q.y * 0.6 + l) * 0.25;
            float2 id = floor(q); float h = hash(id + l * 11.0);
            float2 o = 0.3 + 0.4 * float2(hash(id + 1.7), hash(id + 9.2)) - frac(q);
            float r = 0.05 + 0.09 * h;
            c = lerp(c, 0.97, step(1 - snow * 0.8, hash(id - 4.4 - l)) * smoothstep(r, r * 0.35, length(o)) * (0.35 + 0.11 * l));
        }
    }
    return float4(saturate(c), 1);
}";

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
struct Globals {
    place: [f32; 4],
    size: [f32; 2],
    time: f32,
    bass: f32,
    drift: [f32; 2],
    depth: f32,
    sway: f32,
    rain: f32,
    snow: f32,
    sparks: f32,
    fog: f32,
    glow: f32,
    music: f32,
    _rest: [f32; 2],
}

pub struct Scene {
    surface: Surface,
    ps: ID3D11PixelShader,
    buffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    pixels: Option<RgbaImage>,
    src: (u32, u32),
    full: (u32, u32),
    fit: Fit,
    adjust: Adjust,
    g: Globals,
    speed: f32,
    /// Runs as fast as it is set to.
    clock: f64,
    last: f64,
    timer: Timer,
    governor: Scaler,
    ticks: u32,
    dirty: bool,
}

impl Scene {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, props: &Value, fit: Fit) -> Result<Self> {
        let pixels = fitted(path, size, fit)?;
        let src = pixels.dimensions();
        let (texture, view) = gpu.texture(src.0, src.1)?;
        let mut s = Self {
            surface: Surface::new(gpu, hwnd, size)?,
            ps: gpu.pixel_shader(PS, "main")?,
            buffer: gpu.constants(size_of::<Globals>())?,
            sampler: gpu.sampler()?,
            texture,
            view,
            pixels: Some(pixels),
            src,
            full: size,
            fit,
            adjust: Adjust::default(),
            g: Globals::default(),
            speed: 1.0,
            clock: 0.0,
            last: 0.0,
            timer: Timer::new(gpu)?,
            governor: Scaler::new(),
            ticks: 0,
            dirty: true,
        };
        for (name, d) in props.as_object().into_iter().flatten() {
            s.property(name, d);
        }
        Ok(s)
    }

    /// Something moves without anybody doing anything.
    fn alive(&self) -> bool {
        let g = &self.g;
        g.sway + g.rain + g.snow + g.sparks + g.fog + g.glow + g.music > 0.0
    }

    fn paint(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32)) {
        gpu.draw(target, size, &self.ps, (&self.buffer, &self.g), Some((&self.view, &self.sampler)));
    }
}

impl Wallpaper for Scene {
    fn frame(&mut self, gpu: &Gpu, f: &Frame) -> Result<()> {
        if let Some(p) = self.pixels.take() {
            unsafe { gpu.ctx.UpdateSubresource(&self.texture, 0, None, p.as_ptr() as _, p.width() * 4, 0) };
        }
        self.clock += (f.time - self.last).clamp(0.0, 0.5) * self.speed as f64;
        self.last = f.time;
        self.ticks = self.ticks.wrapping_add(1);
        if !self.dirty && !self.ticks.is_multiple_of(self.governor.every) {
            return Ok(());
        }
        let px = |full: u32| ((full as f64 * self.governor.scale).round() as u32).max(16);
        let size = (px(self.full.0), px(self.full.1));
        let (s, o) = place_adjusted(self.src, self.full, self.fit, &self.adjust);
        let loud = f.audio[..8].iter().sum::<f32>() / 8.0;
        let old = self.g;
        // It hits at once and leaves slowly.
        let loud = if self.g.music > 0.0 { ((loud - 0.3) * 1.6).clamp(0.0, 1.0) } else { 0.0 };
        self.g.bass = if loud > old.bass { old.bass + (loud - old.bass) * 0.6 } else { old.bass + (loud - old.bass) * 0.14 };
        self.g.place = [s[0] / size.0 as f32, s[1] / size.1 as f32, o[0], o[1]];
        self.g.size = [size.0 as f32, size.1 as f32];
        self.g.drift = f.drift;
        // Large numbers lose their fine steps on the graphics card.
        self.g.time = if self.alive() { (self.clock % 7200.0) as f32 } else { 0.0 };
        if !self.dirty && self.g == old {
            return Ok(());
        }
        self.dirty = false;
        self.surface.resize(gpu, size)?;
        let mut timer = std::mem::replace(&mut self.timer, Timer::new(gpu)?);
        let target = self.surface.target()?.clone();
        let took = timer.measure(gpu, || self.paint(gpu, &target, size));
        self.timer = timer;
        self.surface.present(gpu)?;
        if let Some(seconds) = took {
            self.governor.record(seconds * f.fps as f64);
        }
        Ok(())
    }

    fn configure(&mut self, config: &Config) {
        let p = &config.performance;
        self.governor.limit(p.render_scale as f64 / 100.0, p.gpu_budget as f64 / 100.0);
        self.dirty = true;
    }

    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.adjust = a.clone();
        self.dirty = true;
        self.surface.tune(gpu, a)
    }

    fn property(&mut self, name: &str, definition: &Value) {
        let v = definition["value"].as_f64().or_else(|| definition["value"].as_str()?.parse().ok()).unwrap_or(0.0).clamp(0.0, 100.0) as f32 / 100.0;
        let g = &mut self.g;
        *match name {
            "depth" => &mut g.depth,
            "sway" => &mut g.sway,
            "rain" => &mut g.rain,
            "snow" => &mut g.snow,
            "sparks" => &mut g.sparks,
            "fog" => &mut g.fog,
            "glow" => &mut g.glow,
            "music" => &mut g.music,
            "speed" => &mut self.speed,
            _ => return,
        } = if name == "speed" { v * 2.0 } else { v };
        self.dirty = true;
    }

    fn wants_audio(&self) -> bool {
        self.g.music > 0.0
    }

    fn drifts(&self) -> bool {
        self.g.depth > 0.0
    }

    fn load(&self) -> Option<(f64, f64)> {
        Some((self.governor.load, self.governor.scale))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    /// Files into `RP_SHOTS`, and what each costs on this graphics card.
    /// `RP_WALL` is a picture. Opens no window that anybody sees.
    #[test]
    #[ignore]
    fn picture_of_scenes() {
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let wall = std::env::var("RP_WALL").unwrap();
        let size = (2560, 1440);
        let gpu = Gpu::new().unwrap();
        let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows_core::w!("STATIC"), None, WS_POPUP, 0, 0, 2560, 1440, None, None, None, None).unwrap() };
        let mut audio = crate::audio::SILENCE;
        audio.fill(0.9);
        let mut sheet = RgbaImage::new(1920, 1080);
        for (n, on) in [&[][..], &["rain"], &["snow"], &["fog"], &["sparks", "glow"], &["depth", "sway", "rain", "snow", "sparks", "fog", "glow", "music"]].iter().enumerate() {
            let none = knobs(&KNOBS.iter().map(|k| (k.0.to_string(), json!(if on.contains(&k.0) { 70 } else if k.0 == "speed" { 50 } else { 0 }))).collect());
            let mut s = Scene::new(&gpu, hwnd, size, wall.as_ref(), &none, Fit::Cover).unwrap();
            s.configure(&Config { performance: crate::config::Performance { gpu_budget: 0, ..Default::default() }, ..Default::default() });
            for i in 0..12 {
                s.frame(&gpu, &Frame { time: 20.0 + i as f64 / 60.0, fps: 60, cursor: None, drift: [1.0, -1.0], taps: &[], audio: &audio }).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            let shot = gpu.offscreen(size.0, size.1, |t| s.paint(&gpu, t, size)).unwrap();
            assert!([(0, 0), (2559, 0), (0, 1439), (2559, 1439)].iter().all(|p| shot.get_pixel(p.0, p.1).0[3] == 255));
            println!("{on:?}: {:.2} % of the graphics card at 60 fps, 1440p", s.governor.load * 100.0);
            let small = image::imageops::resize(&shot, 640, 360, image::imageops::FilterType::Triangle);
            image::imageops::replace(&mut sheet, &small, n as i64 % 3 * 640, n as i64 / 3 * 360);
            if n == 5 || n == 1 {
                shot.save(dir.join(format!("scene_{n}.png"))).unwrap();
            }
        }
        sheet.save(dir.join("scenes.png")).unwrap();
    }

    /// Without anything that moves there is nothing to draw.
    #[test]
    fn knobs_keep_to_their_range() {
        let k = knobs(&json!({ "rain": 500, "snow": "x", "odd": 3 }).as_object().unwrap().clone());
        assert_eq!((k["rain"]["value"].as_f64(), k["snow"]["value"].as_f64(), k.get("odd")), (Some(100.0), Some(0.0), None));
        assert_eq!(size_of::<Globals>() % 16, 0);
    }
}
