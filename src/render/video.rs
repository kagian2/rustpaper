//! Video through Media Foundation. Frames are decoded by the GPU's video
//! engine and copied straight to the screen without touching main memory.
//!
//! Screens showing the same file share one decoder.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};

use anyhow::{Result, bail};
use windows::Win32::{
    Foundation::{HWND, RECT, S_OK},
    Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Media::MediaFoundation::*,
    System::Com::*,
};
use windows_core::{BSTR, Interface, implement};

use super::{Frame, Wallpaper, place_adjusted};
use crate::{
    config::{Adjust, Config, Fit},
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

struct Decoder {
    engine: IMFMediaEngine,
    error: Arc<AtomicU32>,
    /// Counts decoded frames, so each screen knows if it has the newest.
    frame: Cell<u64>,
    /// Where to continue, once the file is open far enough to seek.
    seek: Cell<f64>,
    /// What each screen wants: whether to play, and how loud.
    wishes: RefCell<HashMap<Screen, (bool, u32)>>,
}

/// A screen's window handle, as a map key.
type Screen = isize;

thread_local! {
    static OPEN: RefCell<Vec<(PathBuf, usize, Weak<Decoder>)>> = const { RefCell::new(Vec::new()) };
}

impl Decoder {
    /// The decoder already playing this file, or a new one starting at `seek`.
    fn get(manager: &IMFDXGIDeviceManager, path: &Path, seek: f64) -> Result<Rc<Self>> {
        OPEN.with_borrow_mut(|open| {
            open.retain(|o| o.2.strong_count() > 0);
            let device = manager.as_raw() as usize;
            if let Some(d) = open.iter().find(|o| o.0 == path && o.1 == device).and_then(|o| o.2.upgrade())
                && d.error.load(Relaxed) == 0
            {
                return Ok(d);
            }
            let d = Rc::new(Self::new(manager, path, seek)?);
            open.push((path.into(), device, Rc::downgrade(&d)));
            Ok(d)
        })
    }

    fn new(manager: &IMFDXGIDeviceManager, path: &Path, seek: f64) -> Result<Self> {
        unsafe {
            let error = Arc::new(AtomicU32::new(0));
            let events: IMFMediaEngineNotify = Events(error.clone()).into();
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 3)?;
            let attrs = attrs.unwrap();
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &events)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, manager)?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attrs)?;
            engine.SetLoop(true)?;
            engine.SetMuted(true)?;
            engine.SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;
            engine.Play()?;
            Ok(Self { engine, error, frame: Cell::new(0), seek: Cell::new(seek), wishes: RefCell::default() })
        }
    }

    fn wish(&self, who: Screen, wish: Option<(bool, u32)>) {
        let mut all = self.wishes.borrow_mut();
        match wish {
            Some(w) => drop(all.insert(who, w)),
            None => drop(all.remove(&who)),
        }
        if all.is_empty() {
            return; // About to close.
        }
        let volume = all.values().map(|w| w.1).max().unwrap_or(0);
        unsafe {
            let _ = self.engine.SetVolume(volume as f64 / 100.0);
            let _ = self.engine.SetMuted(volume == 0);
            let play = all.values().any(|w| w.0);
            if let Err(e) = if play { self.engine.Play() } else { self.engine.Pause() } {
                log::warn!("video pause/play: {e}");
            }
        }
    }

    /// Take the next frame if it is time for one. False until there is any.
    fn tick(&self) -> Result<bool> {
        match self.error.load(Relaxed) {
            0 => {}
            3 => bail!("the video is damaged or could not be decoded"),
            4 => bail!("the file is not a video Windows can play"),
            n => bail!("video playback failed (error {n})"),
        }
        unsafe {
            // Nothing to show until the first frame is decoded.
            if self.engine.GetReadyState() < MF_MEDIA_ENGINE_READY_HAVE_CURRENT_DATA.0 as u16 {
                return Ok(self.frame.get() > 0);
            }
            // Without a decoder for the picture, Windows plays just the sound.
            if !self.engine.HasVideo().as_bool() {
                bail!("Windows found no picture it can decode");
            }
            if self.seek.get() > 0.0 {
                let _ = self.engine.SetCurrentTime(self.seek.take());
                return Ok(false);
            }
            // Called raw to tell "new frame" from "same as before"; both are successes.
            let mut pts = 0;
            if (self.engine.vtable().OnVideoStreamTick)(self.engine.as_raw(), &mut pts) == S_OK {
                self.frame.set(self.frame.get() + 1);
            }
        }
        Ok(self.frame.get() > 0)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

pub struct Video {
    /// None while resting.
    decoder: Option<Rc<Decoder>>,
    manager: IMFDXGIDeviceManager,
    path: PathBuf,
    surface: Surface,
    fit: Fit,
    id: Screen,
    shown: u64,
    playing: bool,
    volume: u32,
    position: f64,
    adjust: Adjust,
}

impl Video {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        let mut v = Self {
            decoder: None,
            manager: gpu.video.clone(),
            path: path.into(),
            surface: Surface::new(gpu, hwnd, size)?,
            fit,
            id: hwnd.0 as isize,
            shown: 0,
            playing: true,
            volume: 0,
            position: 0.0,
            adjust: Adjust::default(),
        };
        v.wake()?;
        Ok(v)
    }

    fn wake(&mut self) -> Result<()> {
        if self.decoder.is_none() {
            self.decoder = Some(Decoder::get(&self.manager, &self.path, self.position)?);
            self.shown = 0;
        }
        self.wish();
        Ok(())
    }

    fn wish(&self) {
        if let Some(d) = &self.decoder {
            d.wish(self.id, Some((self.playing, self.volume)));
            let rate = self.adjust.speed as f64 / 100.0;
            unsafe {
                // The default counts when the file is still opening.
                let _ = d.engine.SetDefaultPlaybackRate(rate);
                let _ = d.engine.SetPlaybackRate(rate);
            }
        }
    }
}

impl Wallpaper for Video {
    fn frame(&mut self, gpu: &Gpu, _: &Frame) -> Result<()> {
        if self.decoder.is_none() {
            self.wake()?;
        }
        let Some(d) = &self.decoder else { return Ok(()) };
        if !d.tick()? || d.frame.get() == self.shown {
            return Ok(());
        }
        unsafe {
            let (mut w, mut h) = (0, 0);
            d.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
            if w == 0 || h == 0 {
                return Ok(());
            }
            let (dw, dh) = self.surface.size;
            let (scale, offset) = place_adjusted((w, h), (dw, dh), self.fit, &self.adjust);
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
            d.engine.TransferVideoFrame(&self.surface.texture()?, Some(&src), &dst, Some(&black))?;
            self.shown = d.frame.get();
        }
        self.surface.present(gpu)
    }

    fn set_paused(&mut self, paused: bool, _: bool) {
        self.playing = !paused;
        self.wish();
    }

    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.surface.tune(gpu, a)?;
        self.adjust = a.clone();
        self.shown = 0;
        self.wish();
        Ok(())
    }

    fn ready(&self) -> bool {
        self.shown > 0
    }

    fn configure(&mut self, config: &Config) {
        self.volume = config.wallpaper.volume.min(100);
        self.wish();
    }

    /// Give the decoder's video memory back. The last frame stays on screen.
    fn rest(&mut self) {
        if let Some(d) = self.decoder.take() {
            self.position = unsafe { d.engine.GetCurrentTime() };
            d.wish(self.id, None);
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.rest();
    }
}
