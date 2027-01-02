//! Video through Media Foundation. Frames are decoded by the GPU's video
//! engine and copied straight to the screen without touching main memory.
//!
//! Silent films play from a [`Reel`], which is far lighter. Windows' media
//! engine does the ones with sound, and what the reel refuses. Screens showing
//! the same file share one decoder.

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
    Graphics::Dxgi::Common::{DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT_B8G8R8A8_UNORM},
    Media::MediaFoundation::*,
    System::Com::*,
};
use windows_core::{BSTR, Interface, implement};

use super::{
    Frame, fit, Wallpaper, place_adjusted,
    reel::{self, Projector, Reel},
};
use crate::{
    config::{Adjust, Config, Fit},
    gpu::{Gpu, Surface},
    parallax,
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
    /// The furthest off so far, in seconds.
    worst: f64,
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
                self.worst = self.worst.max((real - film).abs());
            }
        }
    }
}

enum Film {
    /// Nothing is open.
    Resting,
    Reel(Rc<Reel>, Option<Projector>),
    Engine(Rc<Decoder>),
}

pub struct Video {
    film: Film,
    /// What plays: the file itself, or a copy that fits this screen.
    file: PathBuf,
    /// The better one, on its way in.
    coming: Option<(PathBuf, Option<Rc<Reel>>)>,
    /// When the choice of files was last looked at; see [`fit::news`].
    news: Option<u32>,
    fps: u32,
    /// Only the media engine will do for this file.
    heavy: bool,
    /// How often something did not play, and when to try it once more. A game
    /// that takes all of the graphics card is no reason to stay with the slow
    /// player, or to throw a good copy away.
    fails: u32,
    again: Option<Instant>,
    /// Do without the copy until then.
    plain: bool,
    /// Whether the file has sound, once that mattered.
    sound: Option<bool>,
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
    parallax: u32,
    drift: [f32; 2],
}

impl Video {
    pub fn new(gpu: &Gpu, hwnd: HWND, size: (u32, u32), path: &Path, fit: Fit) -> Result<Self> {
        Ok(Self {
            film: Film::Resting,
            file: path.into(),
            coming: None,
            news: None,
            fps: 30,
            heavy: std::env::var_os("RUSTPAPER_ENGINE").is_some(),
            fails: 0,
            again: None,
            plain: false,
            sound: None,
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
            parallax: 0,
            drift: [0.0; 2],
        })
    }

    fn wake(&mut self) -> Result<()> {
        self.shown = 0;
        if !self.heavy && (self.volume == 0 || !self.has_sound()) {
            self.file = self.best();
            let mut open = Reel::get(&self.manager, &self.file, self.position);
            if open.is_err() && self.file != self.path {
                self.drop_copy();
                open = Reel::get(&self.manager, &self.path, self.position);
            }
            match open {
                Ok(r) => self.film = Film::Reel(r, None),
                Err(e) => {
                    log::info!("{}: {e:#}; using the media engine", self.path.display());
                    self.heavy = true;
                    self.failed();
                }
            }
        }
        if matches!(self.film, Film::Resting) {
            self.film = Film::Engine(Decoder::get(&self.manager, &self.path, self.position)?);
        }
        self.wish();
        Ok(())
    }

    /// How large a film of this shape is on the screen, all of it.
    fn full(&self, size: (u32, u32)) -> (u32, u32) {
        let (scale, _) = place_adjusted(size, self.surface.size, self.fit, &self.adjust);
        let to = |d: u32, s: f32| (d as f32 / s).round() as u32;
        (to(self.surface.size.0, scale[0]), to(self.surface.size.1, scale[1]))
    }

    /// Try again later, and less and less often.
    fn failed(&mut self) {
        self.fails += 1;
        self.again = (self.fails <= 5).then(|| Instant::now() + Duration::from_secs(20 << (2 * self.fails.min(5) - 2)));
    }

    fn best(&self) -> PathBuf {
        if self.plain {
            return self.path.clone();
        }
        fit::copy(&self.path, self.fps, |size| self.full(size)).unwrap_or_else(|| self.path.clone())
    }

    /// A copy that never plays is worth nothing.
    fn drop_copy(&mut self) {
        self.failed();
        log::warn!("{} does not play, {} times now", self.file.display(), self.fails);
        if self.fails > 3 {
            let _ = std::fs::remove_file(&self.file);
        }
        self.plain = true;
        self.file = self.path.clone();
    }

    /// Say what would fit this screen, and go over to it once it is there: in
    /// the middle of the film, at the very picture that is due.
    fn follow(&mut self, r: &Rc<Reel>) -> Result<bool> {
        let news = fit::news();
        if self.news.replace(news) != Some(news) {
            let best = self.best();
            self.coming = (best != self.file).then_some((best, None));
            let from = r.shape().size;
            let want = fit::Want { film: self.path.clone(), from, size: self.full(from), fps: self.fps };
            fit::want(self.id, (self.file == self.path).then_some(want));
        }
        // Copies count from their first picture on.
        let at = r.position() - r.start();
        let Some((file, reel)) = &mut self.coming else { return Ok(false) };
        let Some(new) = reel else {
            // Early in the film, so the end does not come in between.
            if at < 1.0 {
                match Reel::get(&self.manager, file, at + 0.4) {
                    Ok(n) => {
                        n.play(self.id, Some(false));
                        *reel = Some(n);
                    }
                    Err(e) => {
                        log::warn!("{}: {e:#}", file.display());
                        self.coming = None;
                    }
                }
            }
            return Ok(false);
        };
        if !new.runs() && new.first().is_none_or(|first| at + 0.001 < first) {
            return Ok(false);
        }
        r.play(self.id, None);
        self.file = std::mem::take(file);
        self.film = Film::Reel(new.clone(), None);
        self.coming = None;
        self.shown = 0;
        fit::want(self.id, None);
        log::debug!("{} goes on with {}", self.path.display(), self.file.display());
        self.wish();
        Ok(true)
    }

    fn has_sound(&mut self) -> bool {
        *self.sound.get_or_insert_with(|| reel::has_sound(&self.path))
    }

    fn wish(&self) {
        let rate = self.adjust.speed as f64 / 100.0;
        match &self.film {
            Film::Resting => {}
            Film::Reel(r, _) => {
                r.play(self.id, Some(self.playing));
                r.set_rate(rate.max(0.1));
            }
            Film::Engine(d) => {
                d.wish(self.id, Some((self.playing, self.volume)));
                unsafe {
                    // The default counts when the file is still opening.
                    let _ = d.engine.SetDefaultPlaybackRate(rate);
                    let _ = d.engine.SetPlaybackRate(rate);
                }
            }
        }
    }

    /// The part of a film of this size to show, 0..1, and where on the screen.
    fn cut(&self, size: (u32, u32)) -> (MFVideoNormalizedRect, RECT) {
        let (dw, dh) = self.surface.size;
        let at = place_adjusted(size, (dw, dh), self.fit, &self.adjust);
        let (scale, offset) = parallax::moved(at, self.parallax, self.drift, self.fit == Fit::Contain);
        // Cropping happens on the source side, black bars on the target side.
        let clip = |s: f32, o: f32| (o.max(0.0), (o + s).min(1.0));
        let (l, r) = clip(scale[0], offset[0]);
        let (t, b) = clip(scale[1], offset[1]);
        let to = |v: f32, s: f32, o: f32, d: u32| ((v - o) / s * d as f32).round() as i32;
        let dst = RECT {
            left: to(l, scale[0], offset[0], dw),
            top: to(t, scale[1], offset[1], dh),
            right: to(r, scale[0], offset[0], dw),
            bottom: to(b, scale[1], offset[1], dh),
        };
        (MFVideoNormalizedRect { left: l, top: t, right: r, bottom: b }, dst)
    }

    fn reel_frame(&mut self, gpu: &Gpu, frame: &Frame) -> Result<()> {
        let step = 1.0 / frame.fps as f64;
        let Film::Reel(r, _) = &self.film else { return Ok(()) };
        let mut r = r.clone();
        let mut n = r.tick(step)?;
        if n != self.shown && self.follow(&r)? {
            let Film::Reel(new, _) = &self.film else { return Ok(()) };
            r = new.clone();
            n = r.tick(step)?;
        }
        self.pace.next = r.next();
        if n == self.shown {
            return Ok(());
        }
        let Film::Reel(_, projector) = &mut self.film else { return Ok(()) };
        let mut projector = projector.take();
        let shape = r.shape();
        let (part, dst) = self.cut(shape.size);
        let at = |v: f32, size: u32, first: u32| (v * size as f32).round() as i32 + first as i32;
        let src = RECT {
            left: at(part.left, shape.size.0, shape.left),
            top: at(part.top, shape.size.1, shape.top),
            right: at(part.right, shape.size.0, shape.left),
            bottom: at(part.bottom, shape.size.1, shape.top),
        };
        if projector.as_ref().is_none_or(|p| !p.fits(shape, self.surface.size)) {
            projector = Some(Projector::new(gpu, shape, self.surface.size, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)?);
        }
        let p = projector.as_mut().unwrap();
        let target = self.surface.texture()?;
        r.picture(|texture, layer| p.show(texture, layer, src, dst, &target, 0))?;
        self.shown = n;
        let at = r.at();
        self.film = Film::Reel(r, projector);
        self.surface.present(gpu)?;
        self.pace.shown(at / (self.adjust.speed as f64 / 100.0).max(0.1));
        Ok(())
    }
}

impl Wallpaper for Video {
    fn frame(&mut self, gpu: &Gpu, frame: &Frame) -> Result<()> {
        if std::mem::replace(&mut self.fps, frame.fps) != frame.fps {
            self.news = None;
        }
        // Seen with the next picture; a film needs no more of them for that.
        self.drift = frame.drift;
        if self.again.is_some_and(|t| t <= Instant::now()) {
            self.again = None;
            self.plain = false;
            self.news = None;
            if std::mem::take(&mut self.heavy) && matches!(self.film, Film::Engine(_)) && (self.volume == 0 || !self.has_sound()) {
                log::debug!("{}: back to the quick player", self.path.display());
                self.rest();
            }
        }
        if matches!(self.film, Film::Resting) {
            self.wake()?;
        }
        if matches!(self.film, Film::Reel(..)) {
            let done = self.reel_frame(gpu, frame);
            if let Err(e) = &done
                && !gpu.lost()
            {
                self.rest();
                if self.file != self.path {
                    self.drop_copy();
                } else {
                    log::info!("{}: {e:#}; using the media engine", self.path.display());
                    self.heavy = true;
                    self.failed();
                }
                return self.wake();
            }
            return done;
        }
        let Film::Engine(d) = &self.film else { return Ok(()) };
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
            let (src, dst) = self.cut((w, h));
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
        // Zoomed in, a larger copy may be right.
        self.news = None;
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

    fn drifts(&self) -> bool {
        self.parallax > 0
    }

    fn configure(&mut self, config: &Config) {
        self.volume = config.wallpaper.volume.min(100);
        if std::mem::replace(&mut self.parallax, config.wallpaper.parallax) != self.parallax {
            self.shown = 0;
        }
        // Sound came on, or went off: the other player takes over in place.
        let right = match self.film {
            Film::Resting => true,
            Film::Reel(..) => self.volume == 0 || !self.has_sound(),
            Film::Engine(_) => self.heavy || (self.volume > 0 && self.has_sound()),
        };
        if right {
            self.wish();
        } else {
            self.rest();
            self.pace = Pace::default();
        }
    }

    /// Give the decoder's video memory back. The last frame stays on screen.
    fn rest(&mut self) {
        if let Some((_, Some(r))) = self.coming.take() {
            r.play(self.id, None);
        }
        self.news = None;
        match std::mem::replace(&mut self.film, Film::Resting) {
            Film::Resting => {}
            Film::Reel(r, _) => {
                self.position = r.position();
                r.play(self.id, None);
            }
            Film::Engine(d) => {
                self.position = unsafe { d.engine.GetCurrentTime() };
                d.wish(self.id, None);
            }
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        log::debug!(
            "{}: {} of {} pictures at the wrong moment, worst {:.1} ms",
            self.path.display(), self.pace.uneven, self.pace.count, self.pace.worst * 1000.0
        );
        self.rest();
        fit::want(self.id, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `RP_FILM` for `RP_SECS` into a window nobody sees and prints what
    /// that costs. `RUSTPAPER_ENGINE=1` compares with the media engine.
    #[test]
    #[ignore]
    fn cost_of_playing() {
        use windows::Win32::{System::Threading::*, UI::WindowsAndMessaging::*, Foundation::FILETIME};
        let film = PathBuf::from(std::env::var("RP_FILM").unwrap());
        let env = |k: &str, d: f64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let size = (env("RP_W", 2560.0) as u32, env("RP_H", 1440.0) as u32);
        let cpu = || unsafe {
            let mut t = [FILETIME::default(); 4];
            let [a, b, k, u] = &mut t;
            GetProcessTimes(GetCurrentProcess(), a, b, k, u).unwrap();
            [k, u].iter().map(|t| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e7).sum::<f64>()
        };
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0), windows_core::w!("STATIC"), None, WS_POPUP, 0, 0, size.0 as i32, size.1 as i32, None, None, None, None,
            ).unwrap();
            // Like the engine.
            SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS).unwrap();
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST).unwrap();
            let gpu = Gpu::new().unwrap();
            fit::configure(std::env::var_os("RP_FIT").is_some());
            let mut v = Video::new(&gpu, hwnd, size, &film, Fit::Cover).unwrap();
            let timer = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).unwrap();
            let bands = crate::audio::SILENCE;
            let mut calls = 0;
            let mut run = |v: &mut Video, secs: f64| {
                let began = Instant::now();
                while began.elapsed().as_secs_f64() < secs {
                    v.frame(&gpu, &Frame { time: 0.0, fps: env("RP_FPS", 30.0) as u32, cursor: None, drift: [0.0; 2], taps: &[], audio: &bands }).unwrap();
                    calls += 1;
                    let left = v.next().unwrap_or(Instant::now() + ASK).saturating_duration_since(Instant::now());
                    if !left.is_zero() {
                        SetWaitableTimer(timer, &-(left.as_nanos() as i64 / 100), 0, None, None, false).unwrap();
                        WaitForSingleObject(timer, INFINITE);
                    }
                }
                println!("plays {} at {:?}", v.file.display(), if let Film::Reel(r, _) = &v.film { r.position() } else { -1.0 });
                (calls, v.pace.count, v.pace.uneven, v.pace.worst)
            };
            run(&mut v, 2.0);
            if std::env::var_os("RP_FIT").is_some_and(|v| v == "now") {
                std::thread::spawn(fit::make_all).join().unwrap();
            }
            println!("pid {}", std::process::id());
            let (secs, before) = (env("RP_SECS", 10.0), cpu());
            let (a, b) = (run(&mut v, 0.0), run(&mut v, secs));
            println!(
                "{:.2}% of a core, {:.0} calls/s, {:.1} pictures/s, {} uneven, worst {:.1} ms off",
                (cpu() - before) / secs * 100.0, (b.0 - a.0) as f64 / secs, (b.1 - a.1) as f64 / secs, b.2 - a.2, b.3 * 1000.0
            );
        }
    }

    /// Two screens with the short film `RP_FILM` both go over to one copy.
    #[test]
    #[ignore]
    fn two_screens_share_a_copy() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let film = PathBuf::from(std::env::var("RP_FILM").unwrap());
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap() };
        let gpu = Gpu::new().unwrap();
        fit::configure(true);
        let mut all: Vec<Video> = [(1920, 1080), (2560, 1440)].map(|size: (u32, u32)| {
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0), windows_core::w!("STATIC"), None, WS_POPUP, 0, 0, size.0 as i32, size.1 as i32, None, None, None, None,
                )
            };
            Video::new(&gpu, hwnd.unwrap(), size, &film, Fit::Cover).unwrap()
        }).into();
        let run = |all: &mut Vec<Video>, secs: u64| {
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(secs) {
                for v in all.iter_mut() {
                    v.frame(&gpu, &Frame { time: 0.0, fps: 30, cursor: None, drift: [0.0; 2], taps: &[], audio: &crate::audio::SILENCE }).unwrap();
                }
                std::thread::sleep(ASK);
            }
        };
        run(&mut all, 1);
        std::thread::spawn(fit::make_all).join().unwrap();
        run(&mut all, 14);
        let Film::Reel(a, _) = &all[0].film else { panic!("no reel") };
        assert!(matches!(&all[1].film, Film::Reel(b, _) if Rc::ptr_eq(a, b)));
        assert!(all.iter().all(|v| v.file != film && v.file == all[0].file && v.shown > 0));
        println!("{} uneven of {}", all[0].pace.uneven + all[1].pace.uneven, all[0].pace.count + all[1].pace.count);
    }

    /// The same picture of `RP_FILM` from the media engine, from the reel and
    /// from the copy `RP_COPY`: how alike they are, and saved to `RP_SHOTS`.
    #[test]
    #[ignore]
    fn all_ways_look_the_same() {
        use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
        let var = |k: &str| PathBuf::from(std::env::var(k).unwrap());
        let (film, size) = (var("RP_FILM"), (2560, 1440));
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap() };
        let gpu = Gpu::new().unwrap();
        let texture = |t: &ID3D11RenderTargetView| unsafe { t.GetResource().unwrap().cast::<ID3D11Texture2D>().unwrap() };
        let all = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
        let d = Decoder::new(&gpu.video, &film, 0.0).unwrap();
        while !d.tick().unwrap() {
            std::thread::sleep(ASK);
        }
        let part = MFVideoNormalizedRect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
        let old = gpu.offscreen(size.0, size.1, |t| unsafe {
            d.engine.TransferVideoFrame(&texture(t), Some(&part), &all, None).unwrap();
        }).unwrap();
        for file in [film, var("RP_COPY")] {
            let r = Reel::get(&gpu.video, &file, 0.0).unwrap();
            r.play(1, Some(true));
            while r.tick(0.001).unwrap() == 0 {
                std::thread::sleep(ASK);
            }
            let s = r.shape();
            let src = RECT { left: 0, top: 0, right: s.size.0 as i32, bottom: s.size.1 as i32 };
            let mut p = Projector::new(&gpu, s, size, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709).unwrap();
            let new = gpu.offscreen(size.0, size.1, |t| {
                r.picture(|x, layer| p.show(x, layer, src, all, &texture(t), 0)).unwrap();
            }).unwrap();
            println!("{:.3} against {:.3}, {}: {:.1} dB", r.at(), d.at.get(), file.display(), fit::likeness(&old, &new));
            let name = file.file_stem().unwrap().to_string_lossy().into_owned() + "-seen.png";
            new.save(var("RP_SHOTS").join(name)).unwrap();
        }
        old.save(var("RP_SHOTS").join("engine-seen.png")).unwrap();
    }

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
