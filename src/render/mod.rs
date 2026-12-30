//! Wallpaper engines. Each one draws into its own desktop window.

pub mod fit;
pub mod image;
pub mod mpv;
pub mod reel;
pub mod scene;
pub mod shader;
pub mod video;
pub mod web;

use std::time::Instant;

use anyhow::Result;
use windows::Win32::Foundation::HWND;

use crate::{
    audio::Bands,
    config::{Adjust, Config, Fit},
    gpu::Gpu,
    source::Media,
};

pub struct Frame<'a> {
    /// Seconds of visible playback; stands still while paused.
    pub time: f64,
    pub fps: u32,
    /// Cursor over the desktop, in pixels from the wallpaper's top left.
    pub cursor: Option<(i32, i32)>,
    /// How far the picture has moved with the mouse, -1 to 1 each way.
    pub drift: [f32; 2],
    /// Presses and releases of the mouse on the empty desktop, and where.
    pub taps: &'a [(bool, (i32, i32))],
    pub audio: &'a Bands,
}

pub trait Wallpaper {
    fn frame(&mut self, gpu: &Gpu, frame: &Frame) -> Result<()>;
    fn set_paused(&mut self, _paused: bool, _hidden: bool) {}
    fn configure(&mut self, _config: &Config) {}
    /// The user's changes to this wallpaper; also before the first frame.
    fn adjust(&mut self, _gpu: &Gpu, _adjust: &Adjust) -> Result<()> {
        Ok(())
    }
    /// The user changed one of the settings the page brings itself.
    fn property(&mut self, _name: &str, _definition: &serde_json::Value) {}
    /// There is a picture to show.
    fn ready(&self) -> bool {
        true
    }
    /// Hidden for a while: let go of what can be had back quickly.
    fn rest(&mut self) {}
    /// When to call `frame` again, if not at the next beat of the frame rate.
    fn next(&self) -> Option<Instant> {
        None
    }
    /// One frame is all there will ever be.
    fn is_static(&self) -> bool {
        false
    }
    fn wants_audio(&self) -> bool {
        false
    }
    /// Moves with the mouse, as set.
    fn drifts(&self) -> bool {
        false
    }
    /// Takes clicks on the desktop, as set.
    fn wants_taps(&self) -> bool {
        false
    }
    /// Something the user should know while it lasts.
    fn note(&self) -> Option<&'static str> {
        None
    }
    /// Share of GPU time in use (0..=1) and current render scale.
    fn load(&self) -> Option<(f64, f64)> {
        None
    }
}

pub fn open(
    gpu: &Gpu,
    web: &mut web::Browser,
    hwnd: HWND,
    size: (u32, u32),
    media: &Media,
    config: &Config,
) -> Result<Box<dyn Wallpaper>> {
    let mut w: Box<dyn Wallpaper> = match media {
        Media::Shader(code) => Box::new(shader::Shader::new(gpu, hwnd, size, code)?),
        Media::Image(p) => Box::new(image::Still::new(gpu, hwnd, size, p, config.wallpaper.fit)?),
        Media::Scene { picture, props } => Box::new(scene::Scene::new(gpu, hwnd, size, picture, props, config.wallpaper.fit)?),
        Media::Gif(p) => Box::new(image::Gif::new(gpu, hwnd, size, p, config.wallpaper.fit)?),
        Media::Video(p) => Box::new(mpv::Clip::new(gpu, hwnd, size, p, config.wallpaper.fit)?),
        Media::Page { .. } | Media::Url(_) => Box::new(web.open(hwnd, size, media)?),
    };
    w.configure(config);
    Ok(w)
}

/// Where a picture lands: `scale` and `offset` map screen 0..1 to picture 0..1.
/// Values outside 0..1 are the black bars of [`Fit::Contain`].
pub fn place(src: (u32, u32), dst: (u32, u32), fit: Fit) -> ([f32; 2], [f32; 2]) {
    let ratio = (dst.0 as f32 / dst.1 as f32) / (src.0 as f32 / src.1 as f32);
    let scale = match fit {
        Fit::Stretch => [1.0, 1.0],
        Fit::Cover => [ratio.min(1.0), (1.0 / ratio).min(1.0)],
        Fit::Contain => [ratio.max(1.0), (1.0 / ratio).max(1.0)],
    };
    (scale, [(1.0 - scale[0]) / 2.0, (1.0 - scale[1]) / 2.0])
}

/// [`place`], zoomed in and moved to the part the user wants to see.
pub fn place_adjusted(src: (u32, u32), dst: (u32, u32), fit: Fit, a: &Adjust) -> ([f32; 2], [f32; 2]) {
    let scale = place(src, dst, fit).0.map(|s| s * 100.0 / a.zoom as f32);
    let at = |s: f32, move_to: i32| (1.0 - s) * (0.5 + move_to as f32 / 200.0);
    (scale, [at(scale[0], a.x), at(scale[1], a.y)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crops_and_contain_letterboxes() {
        // A square picture on a 2:1 screen.
        let (scale, offset) = place((100, 100), (200, 100), Fit::Cover);
        assert_eq!((scale, offset), ([1.0, 0.5], [0.0, 0.25]));
        let (scale, offset) = place((100, 100), (200, 100), Fit::Contain);
        assert_eq!((scale, offset), ([2.0, 1.0], [-0.5, 0.0]));
        assert_eq!(place((1, 9), (16, 9), Fit::Stretch).0, [1.0, 1.0]);
        let a = Adjust { zoom: 200, x: 100, y: -100, ..Default::default() };
        assert_eq!(place_adjusted((16, 9), (16, 9), Fit::Cover, &a), ([0.5, 0.5], [0.5, 0.0]));
        assert_eq!(place_adjusted((4, 3), (8, 3), Fit::Cover, &Adjust::default()), place((4, 3), (8, 3), Fit::Cover));
    }
}
