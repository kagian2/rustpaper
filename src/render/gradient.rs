//! A lightweight animated gradient drawn with GDI `GradientFill`.
//!
//! This is intentionally cheap: it exists to show the engine working end to end
//! and to give the performance governor something live to throttle. It costs
//! almost nothing, which is the point — the governor's behaviour is visible in
//! Task Manager without a heavy backend muddying the picture.

use anyhow::Result;
use windows::Win32::Graphics::Gdi::{
    GRADIENT_FILL_RECT_V, GRADIENT_RECT, GradientFill, HDC, TRIVERTEX,
};

use super::WallpaperBackend;

pub struct GradientBackend;

impl GradientBackend {
    pub fn new() -> Self {
        GradientBackend
    }
}

impl WallpaperBackend for GradientBackend {
    fn name(&self) -> &str {
        "Animated gradient"
    }

    fn render(&mut self, hdc: HDC, width: i32, height: i32, t: f64) -> Result<()> {
        // Two colours drifting out of phase, giving a slow vertical sweep.
        let top = hue(t * 0.15);
        let bottom = hue(t * 0.15 + 2.0);

        let vertices = [
            trivertex(0, 0, top),
            trivertex(width, height, bottom),
        ];
        let mesh = [GRADIENT_RECT { UpperLeft: 0, LowerRight: 1 }];

        unsafe {
            let ok = GradientFill(
                hdc,
                &vertices,
                mesh.as_ptr() as *const core::ffi::c_void,
                mesh.len() as u32,
                GRADIENT_FILL_RECT_V,
            );
            if !ok.as_bool() {
                anyhow::bail!("GradientFill failed");
            }
        }
        Ok(())
    }
}

/// A smooth colour from a phase, as 8-bit RGB.
fn hue(phase: f64) -> (u8, u8, u8) {
    let r = (phase).sin() * 0.5 + 0.5;
    let g = (phase + 2.094).sin() * 0.5 + 0.5; // +120 degrees
    let b = (phase + 4.188).sin() * 0.5 + 0.5; // +240 degrees
    ((r * 110.0) as u8, (g * 90.0) as u8, (b * 150.0) as u8)
}

fn trivertex(x: i32, y: i32, (r, g, b): (u8, u8, u8)) -> TRIVERTEX {
    TRIVERTEX {
        x,
        y,
        // GDI gradient channels are 16-bit; the useful range is the high byte.
        Red: (r as u16) << 8,
        Green: (g as u16) << 8,
        Blue: (b as u16) << 8,
        Alpha: 0,
    }
}
