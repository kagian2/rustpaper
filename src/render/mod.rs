//! Wallpaper backends.
//!
//! A backend knows how to draw one frame onto the wallpaper window. v0.1 ships a
//! GDI [`gradient`] backend to prove the full pipeline (desktop attach → render
//! loop → governor). The GPU-heavy backends that make RustPaper a real Wallpaper
//! Engine / Lively replacement — video, web (HTML/JS), and GLSL/WGSL shaders —
//! implement this same trait and drop in behind it.

pub mod gradient;

use anyhow::Result;
use windows::Win32::Graphics::Gdi::HDC;

/// One pluggable wallpaper source.
pub trait WallpaperBackend {
    /// Human-readable name, shown in the tray tooltip.
    fn name(&self) -> &str;

    /// Draw a single frame. `t` is seconds since the backend started, so
    /// animated backends can advance without tracking their own clock.
    ///
    /// `hdc` is the device context of the wallpaper window; `width`/`height` are
    /// its pixel size. Backends that render on the GPU will later ignore `hdc`
    /// and present to their own swapchain bound to the same HWND.
    fn render(&mut self, hdc: HDC, width: i32, height: i32, t: f64) -> Result<()>;
}

/// Build the backend named in config. Unknown names fall back to the gradient.
pub fn build(name: &str) -> Box<dyn WallpaperBackend> {
    match name {
        "gradient" => Box::new(gradient::GradientBackend::new()),
        other => {
            log::warn!("backend '{other}' not implemented yet; using gradient");
            Box::new(gradient::GradientBackend::new())
        }
    }
}
