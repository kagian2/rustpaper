//! Silent films with as little as possible: Media Foundation reads the file,
//! the GPU's video engine decodes it a few pictures ahead, and each one is
//! shown at its time in the film. Nothing runs in between: no sound clock, no
//! asking whether something is new.
//!
//! Screens showing the same file share one reel.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::RECT,
    Graphics::{
        Direct3D11::*,
        Dxgi::Common::*,
    },
    Media::MediaFoundation::*,
    System::Com::StructuredStorage::PROPVARIANT,
};
use windows_core::{GUID, HRESULT, HSTRING, Interface, Ref, implement};

use crate::gpu::Gpu;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// Pictures decoded ahead. They bridge the moment the film starts over, and
/// come in bursts, so the GPU rests longer in between.
const AHEAD: usize = 4;
/// How soon to look again when the decoder is late.
const LATE: Duration = Duration::from_millis(3);
/// A decoder silent for this long will not come back.
const DEAD: Duration = Duration::from_secs(4);

/// One decoded picture; `at` counts on when the film starts over.
#[derive(Clone)]
pub struct Shot {
    sample: IMFSample,
    pub at: f64,
}

#[derive(Default)]
struct Inbox {
    shots: VecDeque<Shot>,
    /// Requests not answered yet.
    asked: usize,
    /// The end was reached; the next request has to go back first.
    ended: bool,
    failed: Option<HRESULT>,
    /// Film time where the current round began, and where its last picture ends.
    round: f64,
    end: f64,
    /// The first picture of this round is still to come; it follows the last
    /// one at once, whatever time the file gives it.
    fresh: bool,
    /// Where the round before this one began.
    before: f64,
    /// The time of the first picture, which is not always 0.
    start: f64,
    /// Pictures before this only lead up to the place to continue from.
    from: f64,
    /// The picture's size or colors changed.
    changed: bool,
}

/// Filled from Media Foundation's threads.
#[implement(IMFSourceReaderCallback)]
struct Arrivals(Arc<Mutex<Inbox>>);

impl IMFSourceReaderCallback_Impl for Arrivals_Impl {
    fn OnReadSample(&self, status: HRESULT, _: u32, flags: u32, time: i64, sample: Ref<IMFSample>) -> windows_core::Result<()> {
        let mut i = self.0.lock().unwrap();
        i.asked = i.asked.saturating_sub(1);
        if status.is_err() {
            i.failed = Some(status);
        }
        i.changed |= flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0;
        if let Some(s) = sample.as_ref() {
            let time = time as f64 / 1e7;
            if i.end == 0.0 && i.from == 0.0 {
                i.start = time;
            }
            if std::mem::take(&mut i.fresh) {
                (i.round, i.start) = (i.round - time, time);
            }
            let at = i.round + time;
            let length = unsafe { s.GetSampleDuration() }.unwrap_or(333_333) as f64 / 1e7;
            i.end = i.end.max(at + length);
            if at + length > i.from {
                i.shots.push_back(Shot { sample: s.clone(), at });
            }
        }
        i.ended |= flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> windows_core::Result<()> {
        Ok(())
    }
}

/// Where the picture is inside a decoded one, and what its numbers mean.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    pub left: u32,
    pub top: u32,
    pub size: (u32, u32),
    /// Of the whole texture, with the rows decoders add.
    coded: (u32, u32),
    pub colors: DXGI_COLOR_SPACE_TYPE,
}

impl Shape {
    /// Matrix and range, the way media types name them.
    pub fn meaning(&self) -> (u32, u32) {
        let old = matches!(self.colors, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601 | DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601);
        let full = matches!(self.colors, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709 | DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601);
        let range = if full { MFNominalRange_0_255 } else { MFNominalRange_16_235 };
        (if old { 2 } else { 1 }, range.0 as u32)
    }
}

/// Refuses what needs more than a plain copy to the screen.
pub fn shape(t: &IMFMediaType) -> Result<Shape> {
    unsafe {
        let pair = |k: &GUID| t.GetUINT64(k).ok().map(|v| ((v >> 32) as u32, v as u32));
        let coded = pair(&MF_MT_FRAME_SIZE).context("a film without a size")?;
        ensure!(coded.0 > 0 && coded.1 > 0, "a film without a size");
        ensure!(pair(&MF_MT_PIXEL_ASPECT_RATIO).is_none_or(|p| p.0 == p.1), "pixels that are not square");
        ensure!(t.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) == 0, "a film on its side");
        // 15 and 16 are the two ways of HDR.
        ensure!(!matches!(t.GetUINT32(&MF_MT_TRANSFER_FUNCTION), Ok(15 | 16)), "an HDR film");
        let mut area = MFVideoArea::default();
        let bytes = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, size_of::<MFVideoArea>());
        let area = t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).ok().map(|()| area);
        let (left, top, size) = match area {
            Some(a) if a.Area.cx > 0 && a.Area.cy > 0 => {
                (a.OffsetX.value.max(0) as u32, a.OffsetY.value.max(0) as u32, (a.Area.cx as u32, a.Area.cy as u32))
            }
            _ => (0, 0, coded),
        };
        // Films that do not say are taken the way everybody takes them.
        let old = match t.GetUINT32(&MF_MT_YUV_MATRIX) {
            Ok(1) => false,
            Ok(2) => true,
            Ok(n) if n > 2 => anyhow::bail!("colors of kind {n}"),
            _ => size.1 <= 576,
        };
        let full = t.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
        let colors = match (old, full) {
            (false, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            (false, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
            (true, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
            (true, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
        };
        Ok(Shape { left, top, size, coded, colors })
    }
}

/// A reader that decodes on the GPU.
pub fn reader(manager: &IMFDXGIDeviceManager, path: &Path, callback: Option<&IMFSourceReaderCallback>) -> Result<IMFSourceReader> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 4)?;
        let attrs = attrs.unwrap();
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        if let Some(c) = callback {
            attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, c)?;
        }
        let r = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(VIDEO, true)?;
        // Only 8 bits; deeper films go to the player that can map them.
        let native = r.GetNativeMediaType(VIDEO, 0)?;
        let depth = native.GetUINT32(&MF_MT_VIDEO_PROFILE).unwrap_or(0);
        ensure!(native.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_HEVC || depth != 2, "10 bits per color");
        shape(&native)?;
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        r.SetCurrentMediaType(VIDEO, None, &t).context("no decoder for this film")?;
        // Our own copies have their pictures in order, so the decoder need not
        // keep some back to sort them. Other films would come out mixed up.
        if path.starts_with(super::fit::dir()) {
            let mut p = std::ptr::null_mut();
            let decoder = r.GetServiceForStream(VIDEO, &GUID::zeroed(), &IMFTransform::IID, &mut p).map(|()| IMFTransform::from_raw(p));
            if let Err(e) = decoder.and_then(|d| d.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)) {
                log::debug!("the decoder keeps its pictures: {e}");
            }
        }
        Ok(r)
    }
}

pub fn has_sound(path: &Path) -> bool {
    unsafe {
        let r = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None);
        r.is_ok_and(|r| r.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0).is_ok())
    }
}

type Open = Vec<(PathBuf, usize, Weak<Reel>)>;

thread_local! {
    static OPEN: RefCell<Open> = const { RefCell::new(Vec::new()) };
}

pub struct Reel {
    reader: IMFSourceReader,
    inbox: Arc<Mutex<Inbox>>,
    shape: Cell<Shape>,
    /// What is on screen, and how many there were.
    now: RefCell<Option<Shot>>,
    count: Cell<u64>,
    /// Film time at some moment. None while paused or waiting for a picture.
    clock: Cell<Option<(Instant, f64)>>,
    rate: Cell<f64>,
    next: Cell<Option<Instant>>,
    /// Since when a picture is overdue.
    dry: Cell<Option<Instant>>,
    /// What each screen wants, by window.
    playing: RefCell<HashMap<isize, bool>>,
}

impl Reel {
    /// The reel already playing this file, or a new one starting at `from`.
    pub fn get(manager: &IMFDXGIDeviceManager, path: &Path, from: f64) -> Result<Rc<Self>> {
        OPEN.with_borrow_mut(|open| {
            open.retain(|o| o.2.strong_count() > 0);
            let device = manager.as_raw() as usize;
            let same = open.iter().find(|o| o.0 == path && o.1 == device).and_then(|o| o.2.upgrade());
            if let Some(r) = same.filter(|r| r.inbox.lock().unwrap().failed.is_none()) {
                return Ok(r);
            }
            let r = Rc::new(Self::new(manager, path, from)?);
            open.push((path.into(), device, Rc::downgrade(&r)));
            Ok(r)
        })
    }

    fn new(manager: &IMFDXGIDeviceManager, path: &Path, from: f64) -> Result<Self> {
        let inbox = Arc::new(Mutex::new(Inbox { from, ..Default::default() }));
        let callback: IMFSourceReaderCallback = Arrivals(inbox.clone()).into();
        let reader = reader(manager, path, Some(&callback))?;
        let shape = shape(&unsafe { reader.GetCurrentMediaType(VIDEO)? })?;
        let r = Self {
            reader,
            inbox,
            shape: Cell::new(shape),
            now: RefCell::default(),
            count: Cell::new(0),
            clock: Cell::new(None),
            rate: Cell::new(1.0),
            next: Cell::new(None),
            dry: Cell::new(None),
            playing: RefCell::default(),
        };
        if from > 0.0 {
            r.go_to(from)?;
        }
        r.ask()?;
        Ok(r)
    }

    fn go_to(&self, at: f64) -> Result<()> {
        let at = PROPVARIANT::from((at * 1e7) as i64);
        Ok(unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &at)? })
    }

    /// Have the next pictures decoded, several at once.
    fn ask(&self) -> Result<()> {
        let count = {
            let mut i = self.inbox.lock().unwrap();
            if i.ended {
                if i.asked > 0 {
                    return Ok(());
                }
                i.ended = false;
                (i.before, i.round, i.from, i.fresh) = (i.round, i.end, 0.0, true);
                drop(i);
                self.go_to(0.0)?;
                i = self.inbox.lock().unwrap();
            }
            let have = i.shots.len() + i.asked;
            if have > AHEAD / 2 {
                return Ok(());
            }
            i.asked += AHEAD - have;
            AHEAD - have
        };
        for _ in 0..count {
            unsafe { self.reader.ReadSample(VIDEO, 0, None, None, None, None)? };
        }
        Ok(())
    }

    /// What each screen wants; the film runs while one of them wants it to.
    pub fn play(&self, who: isize, wish: Option<bool>) {
        let mut all = self.playing.borrow_mut();
        match wish {
            Some(w) => drop(all.insert(who, w)),
            None => drop(all.remove(&who)),
        }
        if !all.values().any(|p| *p) {
            self.clock.set(None);
        }
    }

    pub fn set_rate(&self, rate: f64) {
        if self.rate.replace(rate) != rate {
            self.clock.set(None);
        }
    }

    /// Film time of the picture on screen, from the start of the file.
    pub fn position(&self) -> f64 {
        let at = self.now.borrow().as_ref().map_or(0.0, |s| s.at);
        let i = self.inbox.lock().unwrap();
        at - if at >= i.round { i.round } else { i.before }
    }

    /// Another screen shows it already.
    pub fn runs(&self) -> bool {
        self.count.get() > 0
    }

    /// The time the file gives its first picture.
    pub fn start(&self) -> f64 {
        self.inbox.lock().unwrap().start
    }

    /// Film time of the next picture, once there is one.
    pub fn first(&self) -> Option<f64> {
        // Going to a place in the middle takes more than the first few.
        let _ = self.ask();
        self.inbox.lock().unwrap().shots.front().map(|s| s.at)
    }

    pub fn next(&self) -> Option<Instant> {
        self.next.get()
    }

    pub fn shape(&self) -> Shape {
        self.shape.get()
    }

    /// Go on to the picture that is due, at most every `step` seconds.
    /// Returns its number, 0 before the first.
    pub fn tick(&self, step: f64) -> Result<u64> {
        self.ask()?;
        let now = Instant::now();
        let mut i = self.inbox.lock().unwrap();
        if let Some(e) = i.failed {
            return Err(windows_core::Error::from_hresult(e)).context("the film could not be decoded");
        }
        let playing = self.playing.borrow().values().any(|p| *p);
        let first = self.count.get() == 0;
        if !playing && !first {
            self.dry.set(None);
            self.next.set(Some(now + Duration::from_millis(100)));
            return Ok(self.count.get());
        }
        let Some(front) = i.shots.front() else {
            // Some drivers go quiet instead of failing.
            let since = self.dry.get().unwrap_or(now);
            self.dry.set(Some(since));
            ensure!(now.duration_since(since) < DEAD, "the decoder stopped");
            // Late: carry on from here instead of hurrying after the clock.
            if self.clock.get().is_some_and(|(t, at)| self.now.borrow().as_ref().is_some_and(|s| {
                now.duration_since(t).as_secs_f64() * self.rate.get() + at > s.at + 0.25
            })) {
                self.clock.set(None);
            }
            self.next.set(Some(now + LATE));
            return Ok(self.count.get());
        };
        self.dry.set(None);
        let rate = self.rate.get();
        let (began, base) = match self.clock.get() {
            Some(c) => c,
            None => {
                let c = (now, front.at);
                self.clock.set(Some(c));
                c
            }
        };
        // Waking up a little early must not cost a whole round.
        let film = base + now.duration_since(began).as_secs_f64() * rate + 0.0005;
        let shown = self.now.borrow().as_ref().map(|s| s.at);
        let mut new = None;
        while i.shots.front().is_some_and(|s| s.at <= film) {
            let s = i.shots.pop_front().unwrap();
            // Leaving out every second one keeps a fast film even; following a
            // beat of our own would not, as it drifts against the film's.
            if shown.is_none_or(|was| s.at - was > step * rate * 0.75 + 1e-4) {
                new = Some(s);
            }
        }
        let last = new.as_ref().map(|s| s.at).or(shown).unwrap_or(0.0);
        // Pictures that will be left out are not worth waking up for.
        let due = i.shots.iter().find(|s| s.at - last > step * rate * 0.75 + 1e-4);
        let wait = due.map(|s| Duration::from_secs_f64((s.at - film).max(0.0) / rate));
        let have = i.shots.len();
        let changed = std::mem::take(&mut i.changed);
        drop(i);
        // Known only as far as decoded; past that, the film's beat goes on.
        let beat = Duration::from_secs_f64(step.max(0.002));
        self.next.set(Some(now + wait.unwrap_or(if have > 0 { beat } else { LATE })));
        if changed {
            self.shape.set(shape(&unsafe { self.reader.GetCurrentMediaType(VIDEO)? })?);
        }
        if let Some(s) = new {
            *self.now.borrow_mut() = Some(s);
            self.count.set(self.count.get() + 1);
        }
        self.ask()?;
        Ok(self.count.get())
    }

    /// Film time of the picture on screen, counting on over all rounds.
    pub fn at(&self) -> f64 {
        self.now.borrow().as_ref().map_or(0.0, |s| s.at)
    }

    /// Hand the current picture to `show`: texture and the layer in it.
    pub fn picture<R>(&self, show: impl FnOnce(&ID3D11Texture2D, u32) -> Result<R>) -> Result<R> {
        let now = self.now.borrow();
        let s = now.as_ref().context("no picture yet")?;
        let (texture, layer) = texture(&s.sample)?;
        show(&texture, layer)
    }
}

pub fn texture(s: &IMFSample) -> Result<(ID3D11Texture2D, u32)> {
    unsafe {
        let b: IMFDXGIBuffer = s.GetBufferByIndex(0)?.cast().context("the film was not decoded on the GPU")?;
        let mut t = std::ptr::null_mut();
        b.GetResource(&ID3D11Texture2D::IID, &mut t)?;
        Ok((ID3D11Texture2D::from_raw(t), b.GetSubresourceIndex()?))
    }
}

/// The GPU's own unit for scaling and converting decoded pictures.
pub struct Projector {
    device: ID3D11VideoDevice,
    ctx: ID3D11VideoContext1,
    list: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    shape: Shape,
    to: ((u32, u32), DXGI_COLOR_SPACE_TYPE),
    /// Views are made once for every picture the decoder goes round in.
    views: Vec<(ID3D11Texture2D, u32, ID3D11VideoProcessorInputView)>,
    outs: Vec<(ID3D11Texture2D, u32, ID3D11VideoProcessorOutputView)>,
}

impl Projector {
    pub fn new(gpu: &Gpu, shape: Shape, size: (u32, u32), colors: DXGI_COLOR_SPACE_TYPE) -> Result<Self> {
        unsafe {
            let device: ID3D11VideoDevice = gpu.device.cast()?;
            let ctx: ID3D11VideoContext1 = gpu.ctx.cast()?;
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: shape.coded.0,
                InputHeight: shape.coded.1,
                OutputWidth: size.0,
                OutputHeight: size.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            let list = device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = device.CreateVideoProcessor(&list, 0)?;
            ctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // No "enhancements" from the driver: they cost, and change the look.
            ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            ctx.VideoProcessorSetStreamColorSpace1(&processor, 0, shape.colors);
            ctx.VideoProcessorSetOutputColorSpace1(&processor, colors);
            Ok(Self { device, ctx, list, processor, shape, to: (size, colors), views: Vec::new(), outs: Vec::new() })
        }
    }

    /// Whether it still fits what is to be shown.
    pub fn fits(&self, shape: Shape, size: (u32, u32)) -> bool {
        (self.shape, self.to.0) == (shape, size)
    }

    /// Put the part `src` of the picture at `dst` in the layer `to` of the
    /// target, black around it.
    pub fn show(&mut self, texture: &ID3D11Texture2D, layer: u32, src: RECT, dst: RECT, target: &ID3D11Texture2D, to: u32) -> Result<()> {
        unsafe {
            if !self.views.iter().any(|v| v.0 == *texture && v.1 == layer) {
                // A decoder that starts over brings new textures.
                if self.views.len() >= 64 {
                    self.views.clear();
                }
                let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: layer },
                    },
                    ..Default::default()
                };
                let mut view = None;
                self.device.CreateVideoProcessorInputView(texture, &self.list, &desc, Some(&mut view))?;
                self.views.push((texture.clone(), layer, view.unwrap()));
            }
            if !self.outs.iter().any(|o| o.0 == *target && o.1 == to) {
                if self.outs.len() >= 16 {
                    self.outs.clear();
                }
                let desc = if to == 0 {
                    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() }
                } else {
                    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2DArray: D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: to, ArraySize: 1 },
                        },
                    }
                };
                let mut view = None;
                self.device.CreateVideoProcessorOutputView(target, &self.list, &desc, Some(&mut view))?;
                self.outs.push((target.clone(), to, view.unwrap()));
            }
            let out = &self.outs.iter().find(|o| o.0 == *target && o.1 == to).unwrap().2;
            let view = &self.views.iter().find(|v| v.0 == *texture && v.1 == layer).unwrap().2;
            let c = &self.ctx;
            c.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&src));
            c.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&dst));
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::transmute_copy(view),
                ..Default::default()
            };
            Ok(c.VideoProcessorBlt(&self.processor, out, 0, &[stream])?)
        }
    }}

#[cfg(test)]
mod cost {
    use super::*;

    fn private() -> usize {
        use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut m as *mut _ as _, size_of_val(&m) as u32).unwrap() };
        m.PrivateUsage >> 20
    }

    /// Memory of a playing film. RP_FILM; in RUSTPAPER_HOME/fit it counts as one of ours.
    #[test]
    #[ignore]
    fn cost_of_a_film() {
        let gpu = Gpu::new().unwrap();
        println!("device {} MB", private());
        let film = PathBuf::from(std::env::var("RP_FILM").unwrap());
        let r = Reel::get(&gpu.video, &film, 0.0).unwrap();
        println!("open {} MB", private());
        r.play(1, Some(true));
        let (began, mut last) = (Instant::now(), -1.0);
        while began.elapsed() < Duration::from_secs(std::env::var("RP_FOR").map_or(3, |v| v.parse().unwrap())) {
            r.tick(1.0 / 30.0).unwrap();
            for s in &r.inbox.lock().unwrap().shots {
                assert!(s.at >= last, "{} after {last}", s.at);
            }
            last = r.now.borrow().as_ref().map_or(-1.0, |s| s.at);
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("playing {} MB, {} pictures", private(), r.count.get());
    }
}
