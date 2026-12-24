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
    time::{Duration, Instant},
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
    /// When that frame belongs in the film, in seconds.
    at: Cell<f64>,
    /// The shortest time between two pictures so far.
    gap: Cell<f64>,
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
            Ok(Self { engine, error, frame: Cell::new(0), at: Cell::new(0.0), gap: Cell::new(0.0), seek: Cell::new(seek), wishes: RefCell::default() })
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
                let (at, was) = (pts as f64 / 1e7, self.at.get());
                self.at.set(at);
                let (gap, old) = (at - was, self.gap.get());
                if gap > 0.004 && gap < 0.2 && (old == 0.0 || gap < old) {
                    self.gap.set(gap);
                }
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

/// How evenly pictures follow each other, for the log.
#[derive(Default)]
struct Pace {
    last: Option<(Instant, f64)>,
    count: u32,
    /// Shown more than 8 ms before or after their time, next to the one before.
    uneven: u32,
    next: Option<Instant>,
}

/// How often to ask for a picture that is due any moment.
const ASK: Duration = Duration::from_millis(2);

impl Pace {
    /// Whether a new picture is to be shown at `step` seconds per picture.
    /// Leaving out every second one keeps a fast film even; following a beat
    /// of our own would not, as it drifts against the film's.
    fn wants(&self, at: f64, step: f64) -> bool {
        self.last.is_none_or(|(_, was)| at < was || at - was > step * 0.75 + 1e-4)
    }

    /// Nothing new was there. Ask again soon, or later if it takes long.
    fn waits(&mut self) {
        let long = self.last.is_none_or(|(t, _)| t.elapsed() > Duration::from_millis(150));
        self.next = Some(Instant::now() + if long { ASK * 5 } else { ASK });
    }

    /// The next picture to show is `after` seconds away.
    fn came(&mut self, after: f64) {
        self.next = Some(Instant::now() + Duration::from_secs_f64((after - 0.004).clamp(0.002, 0.1)));
    }

    fn shown(&mut self, at: f64) {
        let now = Instant::now();
        if let Some((then, was)) = self.last.replace((now, at)) {
            let (real, film) = (now.duration_since(then).as_secs_f64(), at - was);
            // Not after a pause or when the film starts over.
            if real < 0.25 && film > 0.0 {
                self.count += 1;
                self.uneven += ((real - film).abs() > 0.008) as u32;
            }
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
    pace: Pace,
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
            pace: Pace::default(),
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
    fn frame(&mut self, gpu: &Gpu, frame: &Frame) -> Result<()> {
        if self.decoder.is_none() {
            self.wake()?;
        }
        let Some(d) = &self.decoder else { return Ok(()) };
        if !d.tick()? || d.frame.get() == self.shown {
            self.pace.waits();
            return Ok(());
        }
        // The film may run faster or slower than it was made.
        let speed = (self.adjust.speed as f64 / 100.0).max(0.1);
        let at = d.at.get() / speed;
        let step = 1.0 / frame.fps as f64;
        let gap = d.gap.get() / speed;
        if self.shown > 0 && !self.pace.wants(at, step) {
            self.shown = d.frame.get();
            self.pace.waits();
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
        self.surface.present(gpu)?;
        self.pace.shown(at);
        // Skipped pictures are not worth waking up for.
        let skipped = if gap > 0.0 { (step * 0.75 / gap).floor() } else { 0.0 };
        self.pace.came(gap * (skipped + 1.0));
        Ok(())
    }

    fn set_paused(&mut self, paused: bool, _: bool) {
        self.playing = !paused;
        self.pace.last = None;
        self.wish();
    }

    fn adjust(&mut self, gpu: &Gpu, a: &Adjust) -> Result<()> {
        self.surface.tune(gpu, a)?;
        self.adjust = a.clone();
        self.shown = 0;
        self.wish();
        Ok(())
    }

    fn next(&self) -> Option<Instant> {
        self.pace.next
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
        log::debug!("{}: {} of {} pictures at the wrong moment", self.path.display(), self.pace.uneven, self.pace.count);
        self.rest();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_films_lose_every_second_picture() {
        let shown = |film: f64, cap: f64| {
            let mut p = Pace::default();
            let all = (0..120).map(|i| i as f64 / film).filter(|&at| {
                let yes = p.wants(at, 1.0 / cap);
                if yes {
                    p.shown(at);
                }
                yes
            });
            let all: Vec<f64> = all.collect();
            let gaps: Vec<f64> = all.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(gaps.iter().all(|g| (g - gaps[0]).abs() < 1e-6), "{film} at {cap}: {gaps:?}");
            (1.0 / gaps[0]).round()
        };
        assert_eq!(shown(60.0, 30.0), 30.0);
        assert_eq!(shown(59.94, 30.0), 30.0);
        assert_eq!(shown(30.0, 30.0), 30.0);
        assert_eq!(shown(24.0, 30.0), 24.0);
        assert_eq!(shown(60.0, 15.0), 15.0);
        assert_eq!(shown(60.0, 144.0), 60.0);
    }
}
