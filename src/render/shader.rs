//! Shadertoy-style GLSL wallpapers, translated to HLSL by naga.
//!
//! Every shader is timed on the GPU. When it would use more than the user's
//! budget it lowers its own resolution, and raises it again when it can.

use anyhow::{Context, Result, anyhow};
use naga::{
    back::hlsl,
    front::glsl,
    valid::{Capabilities, ValidationFlags, Validator},
};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D11::*};

use super::{Frame, Wallpaper};
use crate::{
    config::Config,
    gpu::{Gpu, Surface, Timer},
};

const HEAD: &str = "#version 450 core
layout(location = 0) out vec4 rp_out;
layout(set = 0, binding = 0) uniform RpGlobals {
    vec4 rp_size; vec4 rp_clock; vec4 rp_mouse; vec4 rp_audio[16];
};
vec3 iResolution; float iTime; float iTimeDelta; int iFrame; vec4 iMouse;
// Loudness 0..1 at a pitch from 0 (bass) to 1 (treble).
float audio(float pitch) {
    int i = int(clamp(pitch, 0.0, 1.0) * 63.0);
    return rp_audio[i / 4][i % 4];
}
#line 1
";

const TAIL: &str = "
void main() {
    iResolution = rp_size.xyz; iTime = rp_clock.x; iTimeDelta = rp_clock.y;
    iFrame = int(rp_clock.z); iMouse = rp_mouse;
    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(color, vec2(gl_FragCoord.x, rp_size.y - gl_FragCoord.y));
    rp_out = vec4(color.rgb, 1.0);
}
";

/// Translate a `mainImage` shader. Returns HLSL and its entry point.
pub fn translate(code: &str) -> Result<(String, String)> {
    if code.contains("iChannel") {
        return Err(anyhow!("shaders that read iChannel textures are not supported"));
    }
    let src = format!("{}{code}{TAIL}", HEAD.replace("#line 1\n", ""));
    let options = glsl::Options::from(naga::ShaderStage::Fragment);
    let module = glsl::Frontend::default()
        .parse(&options, &src)
        .map_err(|e| anyhow!("{}", e.emit_to_string(&src)))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&module)
        .map_err(|e| anyhow!("{}", e.emit_to_string(&src)))?;
    let options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_0,
        // Direct3D 11 bounds-checks buffers itself; the extra code only costs time.
        restrict_indexing: false,
        force_loop_bounding: false,
        ..Default::default()
    };
    let mut out = String::new();
    let pipeline = hlsl::PipelineOptions::default();
    let names = hlsl::Writer::new(&mut out, &options, &pipeline).write(&module, &info, None)?;
    let entry = names.entry_point_names.into_iter().next().context("no entry point")??;
    Ok((out, entry))
}

#[repr(C)]
#[derive(Default)]
struct Globals {
    size: [f32; 4],
    clock: [f32; 4],
    mouse: [f32; 4],
    audio: [f32; 64 - 32],
    audio_high: [f32; 32],
}

pub struct Program {
    ps: ID3D11PixelShader,
    buffer: ID3D11Buffer,
}

impl Program {
    pub fn new(gpu: &Gpu, code: &str) -> Result<Self> {
        let (hlsl, entry) = translate(code)?;
        Ok(Self { ps: gpu.pixel_shader(&hlsl, &entry)?, buffer: gpu.constants(size_of::<Globals>())? })
    }

    pub fn draw(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        size: (u32, u32),
        (dt, count): (f32, u32),
        mouse: [f32; 2],
        f: &Frame,
    ) {
        let mut g = Globals {
            size: [size.0 as f32, size.1 as f32, 1.0, 0.0],
            clock: [f.time as f32, dt, count as f32, 0.0],
            mouse: [mouse[0], mouse[1], 0.0, 0.0],
            ..Default::default()
        };
        g.audio.copy_from_slice(&f.audio[..32]);
        g.audio_high.copy_from_slice(&f.audio[32..]);
        gpu.draw(target, size, &self.ps, (&self.buffer, &g), None);
    }
}

pub struct Shader {
    program: Program,
    surface: Surface,
    timer: Timer,
    governor: Scaler,
    full: (u32, u32),
    audio: bool,
    count: u32,
    ticks: u32,
    last_time: f64,
    mouse: [f32; 2],
}

impl Shader {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), code: &str) -> Result<Self> {
        Ok(Self {
            program: Program::new(gpu, code)?,
            surface: Surface::new(gpu, hwnd, size)?,
            timer: Timer::new(gpu)?,
            governor: Scaler::new(),
            full: size,
            audio: code.contains("audio("),
            count: 0,
            ticks: 0,
            last_time: 0.0,
            mouse: [0.0; 2],
        })
    }
}

impl Wallpaper for Shader {
    fn frame(&mut self, gpu: &Gpu, f: &Frame) -> Result<()> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.count > 0 && !self.ticks.is_multiple_of(self.governor.every) {
            return Ok(());
        }
        let s = self.governor.scale;
        let px = |full: u32| ((full as f64 * s).round() as u32).max(16);
        let size = (px(self.full.0), px(self.full.1));
        self.surface.resize(gpu, size)?;
        if let Some((x, y)) = f.cursor {
            self.mouse = [x as f32 / self.full.0 as f32, 1.0 - y as f32 / self.full.1 as f32];
        }
        let mouse = [self.mouse[0] * size.0 as f32, self.mouse[1] * size.1 as f32];
        let step = ((f.time - self.last_time) as f32, self.count);
        let (program, target) = (&self.program, self.surface.target()?);
        let took = self.timer.measure(gpu, || program.draw(gpu, target, size, step, mouse, f));
        self.surface.present()?;
        if let Some(seconds) = took {
            self.governor.record(seconds * f.fps as f64);
        }
        self.count = self.count.wrapping_add(1);
        self.last_time = f.time;
        Ok(())
    }

    fn configure(&mut self, config: &Config) {
        let p = &config.performance;
        self.governor.limit(p.render_scale as f64 / 100.0, p.gpu_budget as f64 / 100.0);
    }

    fn wants_audio(&self) -> bool {
        self.audio
    }

    fn load(&self) -> Option<(f64, f64)> {
        Some((self.governor.load, self.governor.scale))
    }
}

/// Keeps GPU time under budget: resolution goes down first, and once that is
/// at its floor, frames are skipped.
struct Scaler {
    scale: f64,
    /// Draw one of this many frames.
    every: u32,
    max: f64,
    budget: f64,
    load: f64,
    samples: Vec<f64>,
    window: usize,
}

const MIN_SCALE: f64 = 0.25;
/// Frames between decisions. The first one comes sooner, so a shader that is
/// far too heavy does not hog the GPU while it is being judged.
const WINDOW: usize = 20;
const FIRST_WINDOW: usize = 5;

impl Scaler {
    fn new() -> Self {
        Self {
            scale: 1.0,
            every: 1,
            max: 1.0,
            budget: 0.0,
            load: 0.0,
            samples: Vec::new(),
            window: FIRST_WINDOW,
        }
    }

    fn limit(&mut self, max: f64, budget: f64) {
        self.max = max.clamp(MIN_SCALE, 1.0);
        self.budget = budget.max(0.0);
        self.scale = self.scale.min(self.max);
        if self.budget == 0.0 {
            (self.scale, self.every) = (self.max, 1);
        }
        self.samples.clear();
    }

    /// `load` is what drawing every frame at the current scale would use.
    fn record(&mut self, load: f64) {
        self.samples.push(load / self.every as f64);
        if self.samples.len() < self.window {
            return;
        }
        self.window = WINDOW;
        // The median ignores frames that merely waited for another app.
        self.samples.sort_by(f64::total_cmp);
        self.load = self.samples[self.samples.len() / 2];
        self.samples.clear();
        if self.budget == 0.0 {
            return;
        }
        // Cost follows pixel count, so the scale follows its square root.
        let ideal = self.scale * (self.budget * 0.8 / self.load.max(1e-6)).sqrt();
        let next = ((ideal * 20.0).floor() / 20.0).clamp(MIN_SCALE, self.max);
        if self.load > self.budget {
            let left = self.load * (next / self.scale).powi(2);
            self.scale = next.min(self.scale);
            if left > self.budget {
                self.every = ((self.every as f64 * left / (self.budget * 0.8)).ceil() as u32).min(30);
            }
        } else if self.every > 1 {
            let fewer = (self.every as f64 * self.load / (self.budget * 0.8)).ceil().max(1.0) as u32;
            self.every = fewer.min(self.every);
        } else if self.load < self.budget * 0.5 && next > self.scale + 0.09 {
            self.scale = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the scaler against a pretend GPU whose full-size load is `cost`.
    /// Returns scale, frame divider, final load and number of changes.
    fn settle(cost: f64, budget: f64) -> (f64, u32, f64, u32) {
        let mut s = Scaler::new();
        s.limit(1.0, budget);
        let mut changes = 0;
        for i in 0..2000 {
            let before = (s.scale, s.every);
            // Now and then another app makes a frame wait.
            let spike = if i % 7 == 0 { 5.0 } else { 1.0 };
            s.record(cost * s.scale * s.scale * spike);
            changes += ((s.scale, s.every) != before) as u32;
        }
        (s.scale, s.every, cost * s.scale * s.scale / s.every as f64, changes)
    }

    #[test]
    fn cheap_shaders_keep_full_resolution() {
        let (scale, every, _, changes) = settle(0.02, 0.10);
        assert_eq!((scale, every, changes), (1.0, 1, 0));
    }

    #[test]
    fn heavy_shaders_settle_under_budget_without_flapping() {
        for cost in [0.12, 0.3, 0.9, 4.0, 20.0] {
            let (scale, every, load, changes) = settle(cost, 0.10);
            assert!(load <= 0.10, "{cost} settled at {scale}, 1/{every}: {load}");
            assert!(changes <= 3, "{cost} changed {changes} times");
        }
    }

    #[test]
    fn recovers_when_the_gpu_is_free_again() {
        let mut s = Scaler::new();
        s.limit(1.0, 0.10);
        (0..200).for_each(|_| s.record(20.0 * s.scale * s.scale));
        assert!(s.every > 1);
        (0..2000).for_each(|_| s.record(0.01 * s.scale * s.scale));
        assert_eq!((s.scale, s.every), (1.0, 1));
    }

    #[test]
    fn no_budget_means_no_scaling() {
        let (scale, every, ..) = settle(5.0, 0.0);
        assert_eq!((scale, every), (1.0, 1));
    }

    #[test]
    fn every_builtin_translates() {
        for (name, _, code) in crate::source::BUILTIN {
            translate(code).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn shadertoy_code_translates_and_errors_are_readable() {
        let toy = "void mainImage( out vec4 fragColor, in vec2 fragCoord ) {
            vec2 uv = fragCoord/iResolution.xy;
            vec3 col = 0.5 + 0.5*cos(iTime+uv.xyx+vec3(0,2,4));
            fragColor = vec4(col,1.0); }";
        translate(toy).unwrap();
        assert!(translate("void mainImage(out vec4 c, in vec2 p) { c = nope; }").is_err());
        let e = translate("void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p); }");
        assert!(e.unwrap_err().to_string().contains("iChannel"));
    }
}
