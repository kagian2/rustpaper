//! Video through Media Foundation. Frames are decoded by the GPU's video
//! engine and copied straight to the screen without touching main memory.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};

use anyhow::{Result, bail};
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Media::MediaFoundation::*,
    System::Com::*,
};
use windows_core::{BSTR, implement};

use super::{Frame, Wallpaper, place};
use crate::{
    config::{Config, Fit},
    gpu::{Gpu, Surface},
};

#[implement(IMFMediaEngineNotify)]
struct Events(Arc<AtomicU32>);

impl IMFMediaEngineNotify_Impl for Events_Impl {
    fn EventNotify(&self, event: u32, code: usize, _: u32) -> windows_core::Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            self.0.store((code as u32).max(1), Relaxed);
        }
        Ok(())
    }
}

pub struct Video {
    engine: IMFMediaEngine,
    surface: Surface,
    error: Arc<AtomicU32>,
    fit: Fit,
    shown: i64,
}

impl Video {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        unsafe {
            let error = Arc::new(AtomicU32::new(0));
            let events: IMFMediaEngineNotify = Events(error.clone()).into();
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 3)?;
            let attrs = attrs.unwrap();
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &events)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &gpu.video)?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attrs)?;
            engine.SetLoop(true)?;
            engine.SetMuted(true)?;
            engine.SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;
            engine.Play()?;
            Ok(Self { engine, surface: Surface::new(gpu, hwnd, size)?, error, fit, shown: -1 })
        }
    }
}

impl Wallpaper for Video {
    fn frame(&mut self, _: &Gpu, _: &Frame) -> Result<()> {
        match self.error.load(Relaxed) {
            0 => {}
            3 => bail!("the video is damaged or could not be decoded"),
            4 => bail!("the file is not a video Windows can play"),
            n => bail!("video playback failed (error {n})"),
        }
        unsafe {
            // Nothing to show until the first frame is decoded.
            if self.engine.GetReadyState() < MF_MEDIA_ENGINE_READY_HAVE_CURRENT_DATA.0 as u16 {
                return Ok(());
            }
            let Ok(pts) = self.engine.OnVideoStreamTick() else { return Ok(()) };
            if pts == self.shown {
                return Ok(());
            }
            let (mut w, mut h) = (0, 0);
            self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
            if w == 0 || h == 0 {
                return Ok(());
            }
            let (dw, dh) = self.surface.size;
            let (scale, offset) = place((w, h), (dw, dh), self.fit);
            // Cropping happens on the source side, black bars on the target side.
            let clip = |s: f32, o: f32| (o.max(0.0), (o + s).min(1.0));
            let (l, r) = clip(scale[0], offset[0]);
            let (t, b) = clip(scale[1], offset[1]);
            let to = |v: f32, s: f32, o: f32, d: u32| ((v - o) / s * d as f32).round() as i32;
            let src = MFVideoNormalizedRect { left: l, top: t, right: r, bottom: b };
            let dst = RECT {
                left: to(l, scale[0], offset[0], dw),
                top: to(t, scale[1], offset[1], dh),
                right: to(r, scale[0], offset[0], dw),
                bottom: to(b, scale[1], offset[1], dh),
            };
            let black = MFARGB { rgbAlpha: 255, ..Default::default() };
            self.engine.TransferVideoFrame(&self.surface.texture()?, Some(&src), &dst, Some(&black))?;
            self.shown = pts;
        }
        self.surface.present()
    }

    fn set_paused(&mut self, paused: bool, _: bool) {
        let r = unsafe { if paused { self.engine.Pause() } else { self.engine.Play() } };
        if let Err(e) = r {
            log::warn!("video pause/play: {e}");
        }
    }

    fn configure(&mut self, config: &Config) {
        let v = config.wallpaper.volume.min(100);
        unsafe {
            let _ = self.engine.SetVolume(v as f64 / 100.0);
            let _ = self.engine.SetMuted(v == 0);
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}
