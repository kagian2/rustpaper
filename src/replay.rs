//! The last half minute of a game as a film, saved with one key.
//!
//! The graphics card has a part that only encodes video, and does that here
//! all the time; what comes out stays in memory and nothing is written until
//! the key is pressed. Only the picture of the screen is looked at, never the
//! game itself. Sound is kept as it is and encoded when saving.

use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    path::PathBuf,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct3D::*,
        Direct3D11::*,
        Dxgi::{Common::*, *},
        Gdi::*,
    },
    Media::MediaFoundation::*,
    System::{Com::*, Performance::*, Threading::*, Variant::VARIANT},
    UI::{Shell::*, WindowsAndMessaging::{GetForegroundWindow, IsZoomed}},
};
use windows_core::{BOOL, HSTRING, Interface};

use crate::{
    config, platform, rules, snip,
    sound::{self, RATE, SECOND},
    toast, ui,
};

static NOW: Mutex<Option<config::Replay>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
static SAVING: AtomicBool = AtomicBool::new(false);
/// Frames taken since the start, for tests and the log.
static TAKEN: AtomicU32 = AtomicU32::new(0);
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

/// One encoded picture.
#[derive(Clone)]
struct Packet {
    data: Arc<Vec<u8>>,
    time: i64,
    /// It can be shown without those before it.
    key: bool,
}

/// What a film of the last seconds is made of.
struct Kept {
    pictures: VecDeque<Packet>,
    header: Vec<u8>,
    size: (u32, u32),
    fps: u32,
    rate: u32,
    sound: Arc<Mutex<Track>>,
    mic: Option<Arc<Mutex<Track>>>,
    game: String,
    /// The most seconds it holds.
    keep: u32,
    /// When the last recording ended.
    ended: Instant,
}

/// How long the last film stays once the game is left.
const STAYS: Duration = Duration::from_secs(600);

pub fn configure(c: &config::Replay) {
    static BEGIN: Once = Once::new();
    *NOW.lock().unwrap() = Some(c.clone());
    if c.on {
        BEGIN.call_once(|| drop(std::thread::Builder::new().name("instant replay".into()).spawn(watch)));
    } else {
        // Nothing stays that nobody asked for any more.
        *KEPT.lock().unwrap() = None;
    }
}

fn settings() -> config::Replay {
    NOW.lock().unwrap().clone().unwrap_or_default()
}

pub fn on() -> bool {
    settings().on
}

/// For the settings: whether it records, and what went wrong.
pub fn status() -> (bool, String) {
    (RUNNING.load(SeqCst), LAST_ERROR.lock().unwrap().clone())
}

fn wanted(c: &config::Replay) -> bool {
    c.on && !ui::away() && (!c.games || in_game())
}

/// Many play in a maximized window. One that fills the screen need not be known.
fn in_game() -> bool {
    let front = unsafe { GetForegroundWindow() };
    platform::game_in_front() || unsafe { IsZoomed(front) }.as_bool() && rules::game(front)
}

fn watch() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    loop {
        let c = settings();
        if !wanted(&c) {
            let mut kept = KEPT.lock().unwrap();
            if kept.as_ref().is_some_and(|k| k.ended.elapsed() > STAYS) {
                *kept = None;
            }
        }
        if wanted(&c) {
            RUNNING.store(true, SeqCst);
            let done = record(&c);
            RUNNING.store(false, SeqCst);
            match done {
                Ok(()) => LAST_ERROR.lock().unwrap().clear(),
                Err(e) => {
                    let e = format!("{e:#}");
                    if std::mem::replace(&mut *LAST_ERROR.lock().unwrap(), e.clone()) != e {
                        log::warn!("instant replay: {e}");
                    }
                    std::thread::sleep(Duration::from_secs(3));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
}

/// Now, in units of 100 ns, on the clock that sound devices use.
fn clock() -> i64 {
    static PER: std::sync::LazyLock<i64> = std::sync::LazyLock::new(|| {
        let mut f = 1;
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f
    });
    let mut n = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut n) };
    (n as i128 * SECOND as i128 / *PER as i128) as i64
}

/// The last seconds of a sound source. What it did not play is silence.
struct Track {
    /// Pairs of left and right, going round.
    ring: Vec<i16>,
    /// The number of the next pair since the clock began.
    next: i64,
    /// Time that was cut out, and whether that goes on now.
    skip: i64,
    still: bool,
}

impl Track {
    fn new(seconds: u32) -> Self {
        Self { ring: vec![0; (seconds * RATE * 2) as usize], next: 0, skip: 0, still: false }
    }

    fn number(time: i64) -> i64 {
        (time as i128 * RATE as i128 / SECOND as i128) as i64
    }

    fn room(&self) -> i64 {
        self.ring.len() as i64 / 2
    }

    fn put(&mut self, all: &[f32], time: i64) {
        if self.still {
            return;
        }
        let at = Self::number(time - self.skip);
        // Heard before the break and only told now.
        if at < self.next - RATE as i64 / 5 {
            return;
        }
        // Its clock is not quite ours; only a real gap is one.
        if (at - self.next).abs() > RATE as i64 / 20 {
            let room = self.room();
            for i in self.next.max(at - room)..at {
                let k = (i.rem_euclid(room) * 2) as usize;
                self.ring[k..k + 2].fill(0);
            }
            self.next = at;
        }
        let room = self.room();
        for p in all.chunks_exact(2) {
            let k = (self.next.rem_euclid(room) * 2) as usize;
            self.ring[k] = (p[0].clamp(-1.0, 1.0) * 32767.0) as i16;
            self.ring[k + 1] = (p[1].clamp(-1.0, 1.0) * 32767.0) as i16;
            self.next += 1;
        }
    }

    /// So many pairs from a time on.
    fn get(&self, from: i64, n: usize) -> Vec<i16> {
        let (first, room) = (Self::number(from), self.room());
        (first..first + n as i64)
            .flat_map(|i| {
                let k = (i.rem_euclid(room) * 2) as usize;
                if i < self.next && i >= self.next - room { [self.ring[k], self.ring[k + 1]] } else { [0, 0] }
            })
            .collect()
    }
}

/// Fill a track until `stop`, with whatever device is in use.
fn hear(from: sound::From<'static>, track: Arc<Mutex<Track>>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        while !stop.load(SeqCst) {
            let done = (|| -> Result<()> {
                let mut i = sound::In::open(from)?;
                while !stop.load(SeqCst) {
                    i.take(200, |s, when| track.lock().unwrap().put(s, when))?;
                }
                Ok(())
            })();
            if let Err(e) = done {
                log::debug!("instant replay, sound: {e:#}");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });
}

/// The graphics card and output that show this monitor.
fn output(monitor: HMONITOR) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1()?;
        for a in 0.. {
            let Ok(card) = f.EnumAdapters1(a) else { break };
            for o in 0.. {
                let Ok(out) = card.EnumOutputs(o) else { break };
                if out.GetDesc()?.Monitor == monitor {
                    return Ok((card, out.cast()?));
                }
            }
        }
        bail!("no graphics card shows this monitor")
    }
}

/// At most this high, in even numbers, as encoders want them.
fn fit((w, h): (u32, u32), most: u32) -> (u32, u32) {
    let k = if most > 0 && h.min(w) > most { most as f64 / h.min(w) as f64 } else { 1.0 };
    let even = |v: u32| ((v as f64 * k / 2.0).round() as u32 * 2).max(64);
    (even(w), even(h))
}

fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

fn picture_type(format: &windows_core::GUID, size: (u32, u32), fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

/// The encoder of the graphics card.
struct Encoder {
    it: IMFTransform,
    events: IMFMediaEventGenerator,
    manager: IMFDXGIDeviceManager,
    /// How many pictures it asked for, and how many it has.
    asked: u32,
    inside: u32,
    fps: u32,
    drained: bool,
}

impl Encoder {
    fn new(device: &ID3D11Device, luid: LUID, size: (u32, u32), fps: u32, rate: u32) -> Result<Self> {
        unsafe {
            let (mut reset, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut reset, &mut manager)?;
            let manager = manager.context("no video device")?;
            manager.ResetDevice(device, reset)?;
            let kind = |f| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: f };
            let (from, to) = (kind(MFVideoFormat_NV12), kind(MFVideoFormat_H264));
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.unwrap();
            attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, std::slice::from_raw_parts(&luid as *const _ as *const u8, size_of::<LUID>()))?;
            let (mut all, mut n) = (std::ptr::null_mut(), 0);
            MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, Some(&from), Some(&to), &attrs, &mut all, &mut n)?;
            let found: Vec<IMFActivate> = (0..n as usize).filter_map(|i| std::ptr::read(all.add(i))).collect();
            CoTaskMemFree(Some(all as _));
            let it: IMFTransform = found.first().context("this graphics card cannot encode video")?.ActivateObject()?;
            let a = it.GetAttributes()?;
            a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            it.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let out = picture_type(&MFVideoFormat_H264, size, fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            let api: Option<ICodecAPI> = it.cast().ok();
            let set = |k, v: u32| {
                if let Some(Err(e)) = api.as_ref().map(|a| a.SetValue(k, &VARIANT::from(v))) {
                    log::debug!("instant replay, encoder setting {k:?}: {e}");
                }
            };
            set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32);
            set(&CODECAPI_AVEncCommonMeanBitRate, rate);
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            set(&CODECAPI_AVEncMPVGOPSize, fps);
            it.SetOutputType(0, &out, 0).context("the encoder does not take this size")?;
            it.SetInputType(0, &picture_type(&MFVideoFormat_NV12, size, fps)?, 0).context("the encoder does not take pictures of the screen")?;
            it.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            it.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { events: it.cast()?, it, manager, asked: 0, inside: 0, fps, drained: false })
        }
    }

    fn put(&mut self, picture: &ID3D11Texture2D, time: i64) -> Result<()> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, picture, 0, false)?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buffer)?;
            s.SetSampleTime(time)?;
            s.SetSampleDuration(SECOND / self.fps as i64)?;
            self.it.ProcessInput(0, &s, 0)?;
        }
        self.asked -= 1;
        self.inside += 1;
        Ok(())
    }

    /// What is finished, without waiting.
    fn take(&mut self, mut each: impl FnMut(Packet)) -> Result<()> {
        unsafe {
            loop {
                let e = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => e,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                    Err(e) => return Err(e.into()),
                };
                e.GetStatus()?.ok()?;
                match MF_EVENT_TYPE(e.GetType()? as i32) {
                    t if t == METransformNeedInput => self.asked += 1,
                    t if t == METransformDrainComplete => self.drained = true,
                    t if t == METransformHaveOutput => {
                        let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
                        let mut status = 0;
                        let done = self.it.ProcessOutput(0, &mut out, &mut status);
                        let sample = ManuallyDrop::take(&mut out[0].pSample);
                        drop(ManuallyDrop::take(&mut out[0].pEvents));
                        if let Err(e) = &done
                            && e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                        {
                            self.it.SetOutputType(0, &self.it.GetOutputAvailableType(0, 0)?, 0)?;
                            continue;
                        }
                        done?;
                        self.inside = self.inside.saturating_sub(1);
                        let Some(s) = sample else { continue };
                        let b = s.ConvertToContiguousBuffer()?;
                        let (mut p, mut n) = (std::ptr::null_mut(), 0);
                        b.Lock(&mut p, None, Some(&mut n))?;
                        let data = Arc::new(std::slice::from_raw_parts(p, n as usize).to_vec());
                        b.Unlock()?;
                        let key = s.GetUINT32(&MFSampleExtension_CleanPoint).is_ok_and(|v| v != 0);
                        each(Packet { data, time: s.GetSampleTime()?, key });
                    }
                    _ => {}
                }
            }
        }
    }

    /// What a player has to know before the first picture.
    fn header(&self) -> Option<Vec<u8>> {
        unsafe {
            let t = self.it.GetOutputCurrentType(0).ok()?;
            let mut all = vec![0; t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()? as usize];
            t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut all, None).ok()?;
            Some(all).filter(|a| !a.is_empty())
        }
    }
}

/// Things of Media Foundation may go from one thread to another.
struct Late(#[allow(dead_code)] IMFTransform, #[allow(dead_code)] IMFMediaEventGenerator, #[allow(dead_code)] IMFDXGIDeviceManager);
unsafe impl Send for Late {}

impl Drop for Encoder {
    /// The encoder works on threads of its own. NVIDIA's takes the whole
    /// program down when it is let go while one of them still does something,
    /// so it finishes first and is let go a while later.
    fn drop(&mut self) {
        unsafe {
            let _ = self.it.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if self.it.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).is_ok() {
                let began = Instant::now();
                self.drained = false;
                while !self.drained && began.elapsed() < Duration::from_millis(800) {
                    if self.take(|_| ()).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            let _ = self.it.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        let late = Late(self.it.clone(), self.events.clone(), self.manager.clone());
        std::thread::spawn(move || {
            let late = late;
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            std::thread::sleep(Duration::from_millis(1500));
            if let Ok(s) = late.0.cast::<IMFShutdown>() {
                let _ = unsafe { s.Shutdown() };
            }
            std::thread::sleep(Duration::from_millis(1500));
            drop(late);
        });
    }
}

/// The same out of the first picture, which repeats it.
fn header_in(data: &[u8]) -> Vec<u8> {
    let starts: Vec<usize> = data.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| i).collect();
    let mut out = Vec::new();
    for (k, at) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(data.len());
        if data.get(at + 3).is_some_and(|b| matches!(b & 31, 7 | 8)) {
            out.extend([0, 0, 0, 1]);
            let part = &data[at + 3..end];
            // The zero in front of the next one is not part of this.
            out.extend(part.strip_suffix(&[0]).unwrap_or(part));
        }
    }
    out
}

/// The mouse pointer as a picture of its own.
struct Pointer {
    picture: Option<(ID3D11Texture2D, (u32, u32))>,
    at: (i32, i32),
    seen: bool,
}

/// To BGRA. Windows has three kinds of pointers.
fn pointer_pixels(data: &[u8], s: &DXGI_OUTDUPL_POINTER_SHAPE_INFO) -> (Vec<u8>, (u32, u32)) {
    let (w, pitch) = (s.Width as usize, s.Pitch as usize);
    let mono = s.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
    let h = if mono { s.Height as usize / 2 } else { s.Height as usize };
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            if mono {
                let bit = |row: usize| data.get(row * pitch + x / 8).is_some_and(|b| b >> (7 - x % 8) & 1 == 1);
                out.extend(match (bit(y), bit(y + h)) {
                    (false, false) => [0, 0, 0, 255],
                    (false, true) => [255; 4],
                    (true, false) => [0; 4],
                    // It would turn around what is below: grey is seen on both.
                    (true, true) => [128, 128, 128, 255],
                });
            } else {
                let p = data.get(y * pitch + x * 4..y * pitch + x * 4 + 4).unwrap_or(&[0; 4]);
                let mut p = [p[0], p[1], p[2], p[3]];
                if s.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
                    let dark = p[0] == 0 && p[1] == 0 && p[2] == 0;
                    p[3] = if p[3] == 0 || !dark { 255 } else { 0 };
                }
                out.extend(p);
            }
        }
    }
    (out, (w as u32, h as u32))
}

/// Takes the picture of a monitor and makes it what an encoder wants.
struct Camera {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    copy: IDXGIOutputDuplication,
    screen: ID3D11Texture2D,
    video: ID3D11VideoDevice,
    how: ID3D11VideoContext1,
    list: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    size: (u32, u32),
    out: (u32, u32),
    pointer: Pointer,
    /// Where the encoder reads from, one after the other.
    pool: Vec<ID3D11Texture2D>,
    turn: usize,
}

const POOL: usize = 8;

impl Camera {
    fn new(monitor: HMONITOR, most: u32) -> Result<(Self, LUID)> {
        unsafe {
            let (card, out) = output(monitor)?;
            let mut device = None;
            D3D11CreateDevice(
                &card,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device = device.context("no graphics device")?;
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // A copy that waits behind a busy game would come too late.
            let _ = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(5);
            let context = device.GetImmediateContext()?;
            let copy = out.DuplicateOutput(&device).context("Windows does not let the screen be recorded now")?;
            let d = copy.GetDesc();
            let size = (d.ModeDesc.Width, d.ModeDesc.Height);
            let turned = match d.Rotation {
                DXGI_MODE_ROTATION_ROTATE90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
                DXGI_MODE_ROTATION_ROTATE180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
                DXGI_MODE_ROTATION_ROTATE270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
                _ => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
            };
            // The picture arrives the way the panel hangs, not the way one sees it.
            let raw = if matches!(d.Rotation, DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270) { (size.1, size.0) } else { size };
            let to = fit(size, most);
            let make = |(w, h): (u32, u32), format, bind: D3D11_BIND_FLAG| -> Result<ID3D11Texture2D> {
                let mut t = None;
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT, BindFlags: bind.0 as u32, ..Default::default()
                };
                device.CreateTexture2D(&desc, None, Some(&mut t))?;
                t.context("no texture")
            };
            let screen = make(raw, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)?;
            let pool = (0..POOL).map(|_| make(to, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET)).collect::<Result<_>>()?;
            let video: ID3D11VideoDevice = device.cast()?;
            let how: ID3D11VideoContext1 = context.cast()?;
            let list = video.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: raw.0, InputHeight: raw.1, OutputWidth: to.0, OutputHeight: to.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                ..Default::default()
            })?;
            let processor = video.CreateVideoProcessor(&list, 0)?;
            for s in 0..2 {
                how.VideoProcessorSetStreamFrameFormat(&processor, s, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                how.VideoProcessorSetStreamAutoProcessingMode(&processor, s, false);
                how.VideoProcessorSetStreamColorSpace1(&processor, s, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            }
            how.VideoProcessorSetStreamRotation(&processor, 0, turned != D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, turned);
            how.VideoProcessorSetStreamAlpha(&processor, 1, true, 1.0);
            how.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let luid = card.GetDesc1()?.AdapterLuid;
            let pointer = Pointer { picture: None, at: (0, 0), seen: false };
            Ok((Self { device, context, copy, screen, video, how, list, processor, size, out: to, pointer, pool, turn: 0 }, luid))
        }
    }

    /// Whether anything changed on the screen since the last time.
    fn look(&mut self) -> Result<bool> {
        unsafe {
            let (mut info, mut got) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            match self.copy.AcquireNextFrame(0, &mut info, &mut got) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                r => r?,
            }
            let done = (|| -> Result<bool> {
                let mut new = info.LastMouseUpdateTime != 0;
                if new {
                    self.pointer.seen = info.PointerPosition.Visible.as_bool();
                    self.pointer.at = (info.PointerPosition.Position.x, info.PointerPosition.Position.y);
                }
                if info.PointerShapeBufferSize > 0 {
                    let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
                    let (mut n, mut s) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
                    self.copy.GetFramePointerShape(data.len() as u32, data.as_mut_ptr() as _, &mut n, &mut s)?;
                    let (px, size) = pointer_pixels(&data, &s);
                    self.pointer.picture = self.upload(&px, size).ok().map(|t| (t, size));
                }
                if info.LastPresentTime != 0
                    && let Some(t) = got.as_ref().and_then(|g| g.cast::<ID3D11Texture2D>().ok())
                {
                    self.context.CopyResource(&self.screen, &t);
                    new = true;
                }
                Ok(new)
            })();
            drop(got);
            self.copy.ReleaseFrame()?;
            done
        }
    }

    fn upload(&self, px: &[u8], (w, h): (u32, u32)) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT, BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32, ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, Some(&data), Some(&mut t))? };
        t.context("no texture")
    }

    fn view(&self, t: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { FourCC: 0, ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
        let mut v = None;
        unsafe { self.video.CreateVideoProcessorInputView(t, &self.list, &desc, Some(&mut v))? };
        v.context("no view")
    }

    /// The screen of now, the size of the film.
    fn shoot(&mut self) -> Result<ID3D11Texture2D> {
        unsafe {
            let target = self.pool[self.turn % POOL].clone();
            self.turn += 1;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
            let mut to = None;
            self.video.CreateVideoProcessorOutputView(&target, &self.list, &desc, Some(&mut to))?;
            let stream = |v: ID3D11VideoProcessorInputView| D3D11_VIDEO_PROCESSOR_STREAM { Enable: BOOL(1), pInputSurface: ManuallyDrop::new(Some(v)), ..Default::default() };
            let mut all = vec![stream(self.view(&self.screen)?)];
            if let Some((t, (w, h))) = self.pointer.picture.as_ref().filter(|_| self.pointer.seen) {
                let (kx, ky) = (self.out.0 as f64 / self.size.0 as f64, self.out.1 as f64 / self.size.1 as f64);
                let (x, y) = self.pointer.at;
                // Only the part on the screen may be asked for.
                let (l, t_, r, b) = (x.max(0), y.max(0), (x + *w as i32).min(self.size.0 as i32), (y + *h as i32).min(self.size.1 as i32));
                if r > l && b > t_ {
                    let from = RECT { left: l - x, top: t_ - y, right: r - x, bottom: b - y };
                    let on = |v: i32, k: f64| (v as f64 * k).round() as i32;
                    let to = RECT { left: on(l, kx), top: on(t_, ky), right: on(r, kx).max(on(l, kx) + 1), bottom: on(b, ky).max(on(t_, ky) + 1) };
                    self.how.VideoProcessorSetStreamSourceRect(&self.processor, 1, true, Some(&from));
                    self.how.VideoProcessorSetStreamDestRect(&self.processor, 1, true, Some(&to));
                    all.push(stream(self.view(t)?));
                }
            }
            let done = self.how.VideoProcessorBlt(&self.processor, to.as_ref().context("no view")?, 0, &all);
            for s in &mut all {
                ManuallyDrop::drop(&mut s.pInputSurface);
            }
            done?;
            Ok(target)
        }
    }
}

/// Wakes at even times, more exactly than sleeping.
struct Metronome(HANDLE);

impl Metronome {
    fn new() -> Result<Self> {
        Ok(Self(unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? }))
    }

    fn until(&self, time: i64) {
        let left = time - clock();
        if left > 0 {
            unsafe {
                let _ = SetWaitableTimer(self.0, &-left, 0, None, None, false);
                WaitForSingleObject(self.0, 100);
            }
        }
    }
}

impl Drop for Metronome {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Whether to go on, only wait a little, or stop.
#[derive(Clone, Copy, PartialEq)]
enum Go {
    On,
    Wait,
    Stop,
}

/// Keep the last seconds until that is not wanted any more.
fn record(c: &config::Replay) -> Result<()> {
    let front = unsafe { GetForegroundWindow() };
    let monitor = unsafe { MonitorFromWindow(front, MONITOR_DEFAULTTOPRIMARY) };
    let game = crate::hours::playing().unwrap_or("Desktop".into());
    film(c, monitor, game.clone(), || {
        if settings() != *c || !c.on || ui::away() {
            Go::Stop
        } else if !c.games {
            Go::On
        } else if !in_game() {
            Go::Wait
        } else if unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) } != monitor || crate::hours::playing().is_some_and(|g| g != game) {
            Go::Stop
        } else {
            Go::On
        }
    })
}

/// Go on after a break, as if there had been none.
fn resume(tracks: &[&Arc<Mutex<Track>>], skip: i64) {
    for t in tracks {
        let mut t = t.lock().unwrap();
        (t.skip, t.still) = (skip, false);
    }
}

fn film(c: &config::Replay, monitor: HMONITOR, game: String, goes_on: impl Fn() -> Go) -> Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE)? };
    let (mut camera, luid) = Camera::new(monitor, c.height)?;
    let fps = c.fps.clamp(24, 120);
    let rate = (camera.out.0 as f64 * camera.out.1 as f64 * fps as f64 * 0.13) as u32;
    let mut encoder = Encoder::new(&camera.device, luid, camera.out, fps, rate)?;
    let keep = c.seconds.clamp(10, 300);
    let step = SECOND / fps as i64;
    let track = || Arc::new(Mutex::new(Track::new(keep + 4)));
    // The same game as a moment ago: its film goes on.
    let (sound, mic, mut skip, had) = {
        let mut kept = KEPT.lock().unwrap();
        let same = |k: &&mut Kept| k.size == camera.out && k.fps == fps && k.rate == rate && k.keep == keep && k.mic.is_some() == c.mic && k.game == game;
        match kept.as_mut().filter(same).filter(|k| !k.pictures.is_empty()) {
            Some(k) => (k.sound.clone(), k.mic.clone(), clock() - k.pictures[k.pictures.len() - 1].time - step, k.pictures.len()),
            None => {
                let (sound, mic) = (track(), c.mic.then(track));
                *kept = Some(Kept { pictures: VecDeque::new(), header: Vec::new(), size: camera.out, fps, rate, sound: sound.clone(), mic: mic.clone(), game, keep, ended: Instant::now() });
                (sound, mic, 0, 0)
            }
        }
    };
    let tracks: Vec<_> = std::iter::once(&sound).chain(&mic).collect();
    resume(&tracks, skip);
    let stop = Arc::new(AtomicBool::new(false));
    hear(sound::From::Speakers, sound.clone(), stop.clone());
    if let Some(m) = &mic {
        hear(sound::From::Mic(None), m.clone(), stop.clone());
    }
    log::info!("instant replay: {} x {} at {fps} fps, the last {keep} s{}", camera.out.0, camera.out.1, if had > 0 { ", goes on" } else { "" });
    let done = (|| -> Result<()> {
        let beat = Metronome::new()?;
        let (mut due, mut shot, mut looked, mut first) = (clock(), 0i64, Instant::now(), true);
        // Since when it waits.
        let mut waits: Option<i64> = None;
        loop {
            beat.until(due);
            let now = clock();
            // Late ones are left out and not caught up on.
            due = if now - due > step * 3 { now + step } else { due + step };
            let mut came = Vec::new();
            encoder.take(|p| came.push(p))?;
            if !came.is_empty()
                && let Some(k) = KEPT.lock().unwrap().as_mut()
            {
                if std::mem::take(&mut first) {
                    let header = encoder.header().unwrap_or_else(|| header_in(&came[0].data));
                    if !k.header.is_empty() && k.header != header {
                        // What this encoder makes does not fit to the rest.
                        k.pictures.clear();
                    }
                    k.header = header;
                }
                k.pictures.extend(came);
                tidy(&mut k.pictures, now - skip - keep as i64 * SECOND);
            }
            if waits.is_none() {
                let changed = camera.look()?;
                // A still picture needs no new ones, only one now and then.
                if (changed || now - shot > SECOND / 2) && encoder.asked > 0 && encoder.inside < POOL as u32 - 2 {
                    let p = camera.shoot()?;
                    encoder.put(&p, now - skip)?;
                    TAKEN.fetch_add(1, SeqCst);
                    shot = now;
                }
            } else {
                due = now + SECOND / 10;
            }
            // Quick to notice that the game is back.
            if looked.elapsed() > Duration::from_millis(if waits.is_some() { 90 } else { 250 }) {
                looked = Instant::now();
                match goes_on() {
                    Go::On => {
                        if let Some(since) = waits.take() {
                            skip += clock() - since;
                            resume(&tracks, skip);
                            RUNNING.store(true, SeqCst);
                        }
                    }
                    Go::Wait => {
                        if waits.is_none() {
                            waits = Some(clock());
                            tracks.iter().for_each(|t| t.lock().unwrap().still = true);
                            RUNNING.store(false, SeqCst);
                        }
                        if waits.is_some_and(|w| clock() - w > 60 * SECOND) {
                            return Ok(());
                        }
                    }
                    Go::Stop => return Ok(()),
                }
            }
        }
    })();
    stop.store(true, SeqCst);
    tracks.iter().for_each(|t| t.lock().unwrap().still = true);
    if let Some(k) = KEPT.lock().unwrap().as_mut() {
        k.ended = Instant::now();
    }
    done
}

/// Drop what is older, but never what the first one kept is made from.
fn tidy(all: &mut VecDeque<Packet>, oldest: i64) {
    while let Some(next) = all.iter().skip(1).position(|p| p.key).map(|i| i + 1) {
        if all[next].time > oldest {
            break;
        }
        all.drain(..next);
    }
}

pub fn folder() -> Result<PathBuf> {
    unsafe {
        let at = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_CREATE, None)?;
        let path = PathBuf::from(at.to_string()?).join("RustPaper clips");
        CoTaskMemFree(Some(at.0 as _));
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }
}

/// Write down what just happened.
pub fn save() {
    if !on() {
        return toast::say("Turn on instant replay in the settings first");
    }
    if SAVING.swap(true, SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let done = folder().and_then(|f| write(&f));
        match done {
            Ok((path, long)) => {
                log::info!("instant replay: saved {}", path.display());
                toast::say(format!("The last {} seconds are saved", (long as f64 / SECOND as f64).round()));
            }
            Err(e) => {
                log::warn!("instant replay: {e:#}");
                toast::say(format!("{e:#}"));
            }
        }
        SAVING.store(false, SeqCst);
    });
}

fn mixed(a: Vec<i16>, b: Option<Vec<i16>>) -> Vec<i16> {
    let Some(b) = b else { return a };
    a.into_iter().zip(b).map(|(a, b)| a.saturating_add(b)).collect()
}

/// The file, and how long it is.
fn write(dir: &std::path::Path) -> Result<(PathBuf, i64)> {
    let nothing = || if settings().games { "Nothing to save yet. It records while a game fills the screen" } else { "Nothing to save yet" };
    // Copied quickly, so recording goes on meanwhile.
    let (pictures, header, size, fps, rate, sound, game) = {
        let kept = KEPT.lock().unwrap();
        let k = kept.as_ref().with_context(nothing)?;
        let first = k.pictures.iter().position(|p| p.key).with_context(nothing)?;
        let pictures: Vec<Packet> = k.pictures.iter().skip(first).cloned().collect();
        ensure!(pictures.len() > 5, nothing());
        let (from, to) = (pictures[0].time, pictures[pictures.len() - 1].time + SECOND / k.fps as i64);
        let n = Track::number(to - from) as usize;
        let sound = mixed(k.sound.lock().unwrap().get(from, n), k.mic.as_ref().map(|m| m.lock().unwrap().get(from, n)));
        (pictures, k.header.clone(), k.size, k.fps, k.rate, sound, k.game.clone())
    };
    let name: String = game.trim().chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c) && !c.is_control()).take(40).collect();
    let name = name.trim();
    let dir = if name.is_empty() { dir.to_path_buf() } else { dir.join(name.trim_end_matches('.')) };
    std::fs::create_dir_all(&dir)?;
    let path = snip::free_name(&dir, "mp4");
    let long = pictures[pictures.len() - 1].time - pictures[0].time;
    let done = mux(&path, &pictures, &header, size, fps, rate, &sound);
    if done.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    done.with_context(|| format!("could not save {}", path.display()))?;
    Ok((path, long))
}

fn sample(data: &[u8], time: i64, long: i64) -> Result<IMFSample> {
    unsafe {
        let b = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut p = std::ptr::null_mut();
        b.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        b.Unlock()?;
        b.SetCurrentLength(data.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        s.SetSampleTime(time)?;
        s.SetSampleDuration(long)?;
        Ok(s)
    }
}

/// Pictures go in as they are, and only the sound is encoded.
fn mux(path: &std::path::Path, pictures: &[Packet], header: &[u8], size: (u32, u32), fps: u32, rate: u32, pcm: &[i16]) -> Result<()> {
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.unwrap();
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attrs)?;
        let v = picture_type(&MFVideoFormat_H264, size, fps)?;
        v.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
        v.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        v.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, header)?;
        let film = writer.AddStream(&v)?;
        writer.SetInputMediaType(film, &v, None)?;
        let kind = |format: &windows_core::GUID, bytes: u32| -> Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, format)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
            Ok(t)
        };
        let heard = writer.AddStream(&kind(&MFAudioFormat_AAC, 24_000)?)?;
        let input = kind(&MFAudioFormat_PCM, RATE * 4)?;
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        writer.SetInputMediaType(heard, &input, None)?;
        writer.BeginWriting()?;
        let zero = pictures[0].time;
        // Sound comes in pieces of a tenth of a second, in step with the pictures.
        let mut pieces = pcm.chunks(RATE as usize / 10 * 2).enumerate().peekable();
        for (i, p) in pictures.iter().enumerate() {
            let end = pictures.get(i + 1).map_or(p.time + SECOND / fps as i64, |n| n.time);
            while let Some((n, s)) = pieces.next_if(|(n, _)| *n as i64 * SECOND / 10 <= p.time - zero) {
                let bytes = std::slice::from_raw_parts(s.as_ptr() as *const u8, s.len() * 2);
                writer.WriteSample(heard, &sample(bytes, n as i64 * SECOND / 10, s.len() as i64 / 2 * SECOND / RATE as i64)?)?;
            }
            let s = sample(&p.data, p.time - zero, (end - p.time).max(1))?;
            if p.key {
                s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            writer.WriteSample(film, &s)?;
        }
        writer.Finalize()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_lands_where_it_was_heard() {
        let mut t = Track::new(2);
        let start = 1000 * SECOND;
        t.put(&[0.5; 9600], start);
        // A little early or late is still in one piece.
        t.put(&[0.25; 9600], start + SECOND / 10 + 30_000);
        assert_eq!(t.next, Track::number(start) + 9600);
        // Nothing for half a second: silence.
        t.put(&[1.0; 960], start + 7 * SECOND / 10);
        let all = t.get(start, 48_000);
        let at = |tenth: usize| all[tenth * 9600 + 200];
        assert_eq!((at(0), at(1), at(4), at(7), at(9)), (16383, 8191, 0, 32767, 0));
        // What is older than the ring is gone, and not something else.
        t.put(&[0.1; 9600], start + 30 * SECOND);
        assert!(t.get(start, 4800).iter().all(|v| *v == 0));
        assert!(t.get(start + 29 * SECOND, 40_000).iter().all(|v| *v == 0));
        assert_eq!(t.get(start + 30 * SECOND, 100)[0], 3276);
    }

    #[test]
    fn a_film_always_begins_with_a_whole_picture() {
        let p = |i: i64| Packet { data: Arc::new(vec![]), time: i * SECOND, key: i % 5 == 0 };
        let mut all: VecDeque<Packet> = (0..30).map(p).collect();
        tidy(&mut all, 13 * SECOND);
        assert_eq!((all[0].time, all[0].key, all.len()), (10 * SECOND, true, 20));
        tidy(&mut all, 99 * SECOND);
        assert_eq!(all[0].time, 25 * SECOND, "the last whole one stays");
    }

    #[test]
    fn sizes_are_even_and_not_larger() {
        assert_eq!(fit((2560, 1440), 1080), (1920, 1080));
        assert_eq!(fit((1920, 1080), 1080), (1920, 1080));
        assert_eq!(fit((3440, 1440), 1080), (2580, 1080));
        assert_eq!(fit((1080, 1920), 1080), (1080, 1920), "a monitor on its side");
        assert_eq!(fit((2560, 1440), 0), (2560, 1440));
    }

    #[test]
    fn finds_the_header_in_a_picture() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9];
        assert_eq!(header_in(&data), [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3]);
    }

    #[test]
    fn all_kinds_of_pointers() {
        let mut s = DXGI_OUTDUPL_POINTER_SHAPE_INFO { Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32, Width: 8, Height: 2, Pitch: 1, ..Default::default() };
        let (px, size) = pointer_pixels(&[0b0011_1111, 0b0100_0000], &s);
        assert_eq!((size, &px[..4], &px[4..8], &px[8..12]), ((8, 1), &[0, 0, 0, 255][..], &[255; 4][..], &[0; 4][..]));
        (s.Type, s.Height, s.Width, s.Pitch) = (DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32, 1, 2, 8);
        assert_eq!(pointer_pixels(&[9, 9, 9, 0, 0, 0, 0, 255], &s).0, [9, 9, 9, 255, 0, 0, 0, 0]);
    }

    /// Records the monitor at `RP_AT` (its left edge) for some seconds and
    /// saves it below `RP_SHOTS`.
    #[test]
    #[ignore]
    fn records_a_monitor() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let x: i32 = std::env::var("RP_AT").map_or(0, |v| v.parse().unwrap());
        let long: u64 = std::env::var("RP_LONG").map_or(8, |v| v.parse().unwrap());
        let c = config::Replay { on: true, games: false, seconds: 10, ..Default::default() };
        *NOW.lock().unwrap() = Some(c.clone());
        let monitor = unsafe { MonitorFromPoint(POINT { x: x + 9, y: 9 }, MONITOR_DEFAULTTONEAREST) };
        let began = Instant::now();
        let cpu = || {
            let (mut a, mut b, mut k, mut u) = Default::default();
            unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).unwrap() };
            (k.dwLowDateTime as u64 + u.dwLowDateTime as u64) as f64 / 1e7
        };
        let was = cpu();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(long));
            NOW.lock().unwrap().as_mut().unwrap().on = false;
        });
        // Away from the game for a while, which must not be in the film.
        let gone = std::env::var("RP_GONE").ok().map(|v| v.parse::<u64>().unwrap());
        for _ in 0..std::env::var("RP_TIMES").map_or(1, |v| v.parse().unwrap()) {
            let start = Instant::now();
            film(&c, monitor, "Test".into(), || match start.elapsed().as_secs() {
                _ if !settings().on => Go::Stop,
                s if gone.is_some_and(|g| s >= g && s < g + 3) => Go::Wait,
                s if gone.is_some_and(|g| s >= g + 5) => Go::Stop,
                _ => Go::On,
            })
            .unwrap();
        }
        println!("{} pictures in {:?}, {:.2}% of one core", TAKEN.load(SeqCst), began.elapsed(), (cpu() - was) / began.elapsed().as_secs_f64() * 100.0);
        let k = KEPT.lock().unwrap().as_ref().map(|k| k.pictures.iter().map(|p| p.data.len()).sum::<usize>() >> 10);
        let began = Instant::now();
        let (path, took) = write(std::env::var("RP_SHOTS").unwrap().as_ref()).unwrap();
        println!("{} s, {k:?} KB in memory, written in {:?}\n{}", took as f64 / SECOND as f64, began.elapsed(), path.display());
    }
}
