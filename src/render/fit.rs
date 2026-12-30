//! Copies of films that fit the screen. A 4K film on a smaller screen makes
//! the GPU decode pixels nobody sees, for as long as it plays. So once, while
//! nobody uses the PC, a second RustPaper makes a copy with exactly the
//! pixels and pictures that are shown, and that one plays from then on. The
//! original stays as it is.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    sync::{
        Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::{
    Foundation::RECT,
    Graphics::Direct3D11::*,
    Media::MediaFoundation::*,
    System::{Com::*, Threading::*, Variant::VARIANT},
    UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
};
use windows_core::{HSTRING, Interface};

use super::{mpv, reel::{self, Projector}};
use crate::{
    config::local_dir,
    governor::PowerSource,
    gpu::Gpu,
    platform,
};

/// Room for the copies; the ones not used for longest go first.
const ROOM: u64 = 3 << 30;
/// Nobody touched the PC for this many seconds. Tests, which share it with
/// somebody, say how many with `RUSTPAPER_IDLE`.
static IDLE: LazyLock<u32> =
    LazyLock::new(|| std::env::var("RUSTPAPER_IDLE").ok().and_then(|s| s.parse().ok()).unwrap_or(60));
/// Copies with more than this share of the pixels are not worth it.
const WORTH: f64 = 0.7;

type Size = (u32, u32);

/// What a screen shows: a film, the size at which one of its pixels is one of
/// the screen's, and pictures a second.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub film: PathBuf,
    /// Size of the film itself.
    pub from: Size,
    pub size: Size,
    pub fps: u32,
}

static ON: AtomicBool = AtomicBool::new(false);
/// Goes up whenever there may be another file to play.
static NEWS: AtomicU32 = AtomicU32::new(0);
static WANTS: Mutex<Option<HashMap<isize, Want>>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

pub fn dir() -> PathBuf {
    local_dir().join("fit")
}

pub fn configure(on: bool) {
    if ON.swap(on, SeqCst) != on {
        NEWS.fetch_add(1, SeqCst);
        CHANGED.notify_all();
    }
    static START: std::sync::Once = std::sync::Once::new();
    if on {
        START.call_once(|| {
            std::thread::spawn(run);
        });
    }
}

pub fn news() -> u32 {
    NEWS.load(SeqCst)
}

/// Tell what the screen `who` shows, so there will be a copy of it.
pub fn want(who: isize, what: Option<Want>) {
    let mut all = WANTS.lock().unwrap();
    let all = all.get_or_insert_default();
    let same = all.get(&who) == what.as_ref();
    match what {
        Some(w) => drop(all.insert(who, w)),
        None => drop(all.remove(&who)),
    }
    if !same {
        CHANGED.notify_all();
    }
}

/// Films are told apart by name, size and date.
fn key(film: &Path) -> Option<String> {
    let m = std::fs::metadata(film).ok()?;
    let mut h = DefaultHasher::new();
    (film, m.len(), m.modified().ok()?).hash(&mut h);
    Some(format!("{:016x}", h.finish()))
}

/// Size and most pictures a second in the name of a copy.
fn parse(name: &str, key: &str) -> Option<(Size, u32)> {
    let mut parts = name.strip_prefix(key)?.strip_prefix('-')?.strip_suffix(".mp4")?.split('-');
    let (w, h) = parts.next()?.split_once('x')?;
    let fps = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some(((w.parse().ok()?, h.parse().ok()?), fps))
}

fn name(key: &str, (w, h): Size, fps: u32) -> String {
    format!("{key}-{w}x{h}-{fps}.mp4")
}

/// The smallest copy that is good enough. `needs` says how large a film with
/// the shape of the given size has to be on this screen.
pub fn copy(film: &Path, fps: u32, needs: impl Fn(Size) -> Size) -> Option<PathBuf> {
    if !ON.load(SeqCst) {
        return None;
    }
    let key = key(film)?;
    let files = std::fs::read_dir(dir()).ok()?.flatten();
    let good = files.filter_map(|f| {
        let (size, most) = parse(f.file_name().to_str()?, &key)?;
        let need = needs(size);
        // Even numbers only, so one pixel may be missing.
        let fits = size.0 + 2 > need.0 && size.1 + 2 > need.1 && most >= fps;
        // An empty file marks a film that would not become a copy.
        (fits && f.metadata().ok()?.len() > 0).then(|| (size.0 as u64 * size.1 as u64, f.path()))
    });
    let best = good.min()?.1;
    if let Ok(f) = std::fs::File::options().write(true).open(&best) {
        // Remembers when it was last used.
        let _ = f.set_modified(SystemTime::now());
    }
    Some(best)
}

/// One copy for each film, large enough for every screen that shows it.
fn jobs(wants: impl Iterator<Item = Want>) -> Vec<Want> {
    let mut all: Vec<Want> = Vec::new();
    for w in wants {
        match all.iter_mut().find(|a| a.film == w.film) {
            Some(a) => {
                a.size = (a.size.0.max(w.size.0), a.size.1.max(w.size.1));
                a.fps = a.fps.max(w.fps);
            }
            None => all.push(w),
        }
    }
    all.retain_mut(|w| {
        w.size = (w.size.0.next_multiple_of(2), w.size.1.next_multiple_of(2));
        let pixels = |s: Size| s.0 as f64 * s.1 as f64;
        w.size.0 >= 320 && w.size.1 >= 180 && pixels(w.size) < pixels(w.from) * WORTH
    });
    all
}

/// Nobody is here, nothing important runs, and it does not drain a battery.
fn quiet() -> bool {
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let idle = unsafe {
        let _ = GetLastInputInfo(&mut last);
        windows::Win32::System::SystemInformation::GetTickCount().wrapping_sub(last.dwTime)
    };
    let monitors: Vec<_> = platform::monitors().iter().map(|m| m.rect).collect();
    idle >= *IDLE * 1000
        && platform::power_source() != PowerSource::Battery
        && !platform::fullscreen_app(&monitors)
        && !platform::game_in_front()
}

fn run() {
    for f in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
        // Left behind by a copy that was cut off.
        if f.path().extension().is_some_and(|e| e == "part") {
            let _ = std::fs::remove_file(f.path());
        }
    }
    loop {
        let job = {
            let mut wants = WANTS.lock().unwrap();
            loop {
                let open = ON.load(SeqCst).then(|| {
                    let all = jobs(wants.iter().flat_map(|w| w.values().cloned()));
                    all.into_iter().find(|w| {
                        key(&w.film).is_some_and(|k| {
                            let files = std::fs::read_dir(dir()).into_iter().flatten().flatten();
                            !files.filter_map(|f| parse(f.file_name().to_str()?, &k)).any(|(s, fps)| {
                                s.0 >= w.size.0 && s.1 >= w.size.1 && fps >= w.fps
                            })
                        })
                    })
                });
                match open.flatten() {
                    Some(j) => break j,
                    None => wants = CHANGED.wait(wants).unwrap(),
                }
            }
        };
        if !quiet() {
            // Wanted or not may change meanwhile; both are looked at again.
            std::thread::sleep(Duration::from_secs(20));
            continue;
        }
        match make(&job) {
            Ok(true) => {
                tidy(ROOM);
                NEWS.fetch_add(1, SeqCst);
            }
            Ok(false) => std::thread::sleep(Duration::from_secs(20)),
            Err(e) => {
                log::warn!("no copy of {}: {e:#}", job.film.display());
                // Not again and again.
                let marked = key(&job.film).map(|k| std::fs::write(dir().join(name(&k, job.size, job.fps)), ""));
                if !matches!(marked, Some(Ok(()))) {
                    std::thread::sleep(Duration::from_secs(600));
                }
            }
        }
    }
}

/// Make one copy in a process of its own, which can be stopped at any time
/// and takes its memory with it. False if someone came back.
fn make(w: &Want) -> Result<bool> {
    let key = key(&w.film).context("the film is gone")?;
    std::fs::create_dir_all(dir())?;
    let to = dir().join(name(&key, w.size, w.fps));
    let part = to.with_extension("part");
    log::debug!("copying {} at {}x{}", w.film.display(), w.size.0, w.size.1);
    let began = std::time::Instant::now();
    let mut child = mpv::quiet(&std::env::current_exe()?)
        .creation_flags(CREATE_NO_WINDOW.0 | IDLE_PRIORITY_CLASS.0)
        .arg("fit")
        .args([&w.film, &part])
        .args([w.size.0, w.size.1, w.fps].map(|n| n.to_string()))
        .spawn()?;
    // Ends with this program, too.
    let tied = mpv::tie(&child);
    let done = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if tied.is_err() || !ON.load(SeqCst) || !quiet() || began.elapsed() > Duration::from_secs(1200) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let result = match done {
        Some(s) if s.success() => std::fs::rename(&part, &to).map(|()| true).map_err(Into::into),
        Some(s) => Err(anyhow::anyhow!("the copy did not work out ({s})")),
        None => Ok(false),
    };
    let _ = std::fs::remove_file(&part);
    if matches!(result, Ok(true)) {
        log::info!("a copy of {} that fits the screen, in {:?}", w.film.display(), began.elapsed());
    }
    result
}

/// Make every copy that is wanted, no matter who is here.
#[cfg(test)]
pub fn make_all() {
    for w in jobs(WANTS.lock().unwrap().iter().flat_map(|w| w.values().cloned())) {
        std::fs::create_dir_all(dir()).unwrap();
        let to = dir().join(name(&key(&w.film).unwrap(), w.size, w.fps));
        let part = to.with_extension("part");
        let n = |n: u32| n.to_string();
        work(&[w.film.to_str().unwrap(), part.to_str().unwrap(), &n(w.size.0), &n(w.size.1), &n(w.fps)]).unwrap();
        std::fs::rename(&part, &to).unwrap();
        println!("made {}", to.display());
    }
    NEWS.fetch_add(1, SeqCst);
}

fn tidy(room: u64) {
    let files = std::fs::read_dir(dir()).into_iter().flatten().flatten();
    let mut all: Vec<_> = files.filter_map(|f| f.metadata().ok().map(|m| (m.modified().ok(), m.len(), f.path()))).collect();
    all.sort();
    let mut total: u64 = all.iter().map(|f| f.1).sum();
    for (_, size, path) in all {
        if total <= room {
            break;
        }
        // One that is playing cannot be deleted, and stays.
        if std::fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

/// The other process: `rustpaper fit <film> <copy> <width> <height> <fps>`.
pub fn work(args: &[&str]) -> Result<()> {
    let [film, to, w, h, fps] = args else { bail!("fit needs a film, a copy, its width, height and fps") };
    let (size, fps) = ((w.parse()?, h.parse()?), fps.parse::<u32>()?);
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    let gpu = Gpu::new()?;
    let kept = encode(&gpu, Path::new(film), Path::new(to), size, fps)?;
    compare(&gpu, Path::new(film), Path::new(to), size, &kept)
}

const FIRST: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// A film read from start to end.
struct Film {
    reader: IMFSourceReader,
    kind: IMFMediaType,
    /// Decoders tell where the picture really is with the first one.
    shape: reel::Shape,
    first: Option<(IMFSample, i64)>,
}

impl Film {
    fn open(gpu: &Gpu, path: &Path) -> Result<Self> {
        let reader = reel::reader(&gpu.video, path, None)?;
        let first = Self::read(&reader, true)?;
        ensure!(first.is_some(), "the film has no pictures");
        let kind = unsafe { reader.GetCurrentMediaType(FIRST)? };
        let shape = reel::shape(&kind)?;
        Ok(Self { reader, kind, shape, first })
    }

    fn read(r: &IMFSourceReader, begins: bool) -> Result<Option<(IMFSample, i64)>> {
        loop {
            let (mut flags, mut time, mut sample) = (0, 0, None);
            unsafe { r.ReadSample(FIRST, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))? };
            let has = |f: MF_SOURCE_READER_FLAG| flags & f.0 as u32 != 0;
            ensure!(!has(MF_SOURCE_READERF_ERROR), "the film is damaged");
            ensure!(begins || !has(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED), "a film that changes its size");
            if let Some(s) = sample {
                return Ok(Some((s, time)));
            }
            if has(MF_SOURCE_READERF_ENDOFSTREAM) {
                return Ok(None);
            }
        }
    }

    /// The next picture and its time, None at the end.
    fn next(&mut self) -> Result<Option<(IMFSample, i64)>> {
        if self.first.is_some() { Ok(self.first.take()) } else { Self::read(&self.reader, false) }
    }
}

fn whole(s: reel::Shape) -> RECT {
    let (l, t) = (s.left as i32, s.top as i32);
    RECT { left: l, top: t, right: l + s.size.0 as i32, bottom: t + s.size.1 as i32 }
}

fn full((w, h): Size) -> RECT {
    RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }
}

/// Returns the times of the pictures that went into the copy.
fn encode(gpu: &Gpu, film: &Path, to: &Path, size: Size, fps: u32) -> Result<Vec<i64>> {
    unsafe {
        let mut film = Film::open(gpu, film)?;
        let (from, shape) = (film.kind.clone(), film.shape);
        let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
        let rate = from.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(pair(30, 1));
        let speed = ((rate >> 32) as f64 / (rate as u32).max(1) as f64).clamp(1.0, 240.0);

        let kind = |format| -> Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, format)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // The same numbers mean the same colors in the copy.
            let (matrix, range) = shape.meaning();
            t.SetUINT32(&MF_MT_YUV_MATRIX, matrix)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range)?;
            for k in [&MF_MT_VIDEO_PRIMARIES, &MF_MT_TRANSFER_FUNCTION] {
                if let Ok(v) = from.GetUINT32(k) {
                    t.SetUINT32(k, v)?;
                }
            }
            Ok(t)
        };
        let out = kind(&MFVideoFormat_H264)?;
        // About what a disc has; only the parts that move take it all.
        let pixels = size.0 as f64 * size.1 as f64 * speed.min(fps as f64);
        out.SetUINT32(&MF_MT_AVG_BITRATE, (pixels * 0.2) as u32)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        let input = kind(&MFVideoFormat_NV12)?;

        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 4)?;
        let attrs = attrs.unwrap();
        attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &gpu.video)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        let _ = std::fs::remove_file(to);
        let file = MFCreateFile(MF_ACCESSMODE_READWRITE, MF_OPENMODE_DELETE_IF_EXIST, MF_FILEFLAGS_NONE, &HSTRING::from(to.as_os_str()))?;
        let writer = MFCreateSinkWriterFromURL(None, &file, &attrs).context("creating the copy")?;
        let stream = writer.AddStream(&out).context("no such copy")?;
        writer.SetInputMediaType(stream, &input, None).context("no encoder")?;
        // The processor would take minutes for what the GPU does in seconds.
        let mut encoder: Option<IMFTransform> = None;
        let mut p = std::ptr::null_mut();
        writer.GetServiceForStream(stream, &windows_core::GUID::zeroed(), &IMFTransform::IID, &mut p).context("no word from the encoder")?;
        if !p.is_null() {
            encoder = Some(IMFTransform::from_raw(p));
        }
        let hardware = encoder.as_ref().and_then(|e| e.GetAttributes().ok()).is_some_and(|a| {
            a.GetUINT32(&MF_TRANSFORM_ASYNC).is_ok_and(|v| v != 0)
        });
        ensure!(hardware, "this GPU encodes no video");
        if let Some(api) = encoder.as_ref().and_then(|e| e.cast::<ICodecAPI>().ok()) {
            let set = |k, v: u32| {
                if let Err(e) = api.SetValue(k, &VARIANT::from(v)) {
                    log::debug!("encoder setting {k:?}: {e}");
                }
            };
            set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32);
            set(&CODECAPI_AVEncCommonMeanBitRate, (pixels * 0.2) as u32);
            // Nothing to hold back or put in order while playing.
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            set(&CODECAPI_AVEncVideoMaxNumRefFrame, 1);
            // Quick to go on from any place.
            set(&CODECAPI_AVEncMPVGOPSize, (speed.min(fps as f64) * 2.0).round() as u32);
        }
        writer.BeginWriting().context("starting the encoder")?;

        let mut allocator = std::ptr::null_mut();
        MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut allocator)?;
        let allocator = IMFVideoSampleAllocatorEx::from_raw(allocator);
        allocator.SetDirectXManager(&gpu.video)?;
        let mut kind = None;
        MFCreateAttributes(&mut kind, 2)?;
        let kind = kind.unwrap();
        kind.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        kind.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
        allocator.InitializeSampleAllocatorEx(2, 12, &kind, &input).context("no room for pictures")?;

        let mut projector = Projector::new(gpu, shape, size, shape.colors)?;
        let mut kept: Vec<i64> = Vec::new();
        let step = 1e7 / fps as f64 * 0.75 + 1000.0;
        let length = 1e7 / speed;
        // Written once the next one is known, as it lasts until then.
        let mut held: Option<(IMFSample, i64)> = None;
        let mut end = 0;
        while let Some((s, time)) = film.next()? {
            end = time + length as i64;
            if kept.last().is_some_and(|&was| (time - was) as f64 <= step) {
                continue;
            }
            let sample = loop {
                match allocator.AllocateSample() {
                    Ok(s) => break s,
                    // All of them are with the encoder.
                    Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => std::thread::sleep(Duration::from_millis(2)),
                    Err(e) => return Err(e.into()),
                }
            };
            let (picture, layer) = reel::texture(&s)?;
            let (target, at) = reel::texture(&sample)?;
            projector.show(&picture, layer, whole(shape), full(size), &target, at).context("scaling")?;
            // The writer takes a buffer that says it is empty at its word.
            let buffer = sample.GetBufferByIndex(0)?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            if let Some((h, was)) = held.replace((sample, time)) {
                h.SetSampleDuration(time - was)?;
                writer.WriteSample(stream, &h).context("encoding")?;
            }
            held.as_ref().unwrap().0.SetSampleTime(time - kept.first().unwrap_or(&time))?;
            kept.push(time);
        }
        let (h, was) = held.context("the film has no pictures")?;
        h.SetSampleDuration(end - was)?;
        writer.WriteSample(stream, &h)?;
        writer.Finalize().context("finishing the copy")?;
        ensure!(end > 20_000_000, "too short to be worth it");
        Ok(kept)
    }
}

/// Look at pictures of both: a driver may do anything, but nobody should see
/// a difference.
fn compare(gpu: &Gpu, film: &Path, copy: &Path, size: Size, kept: &[i64]) -> Result<()> {
    let (mut a, mut b) = (Film::open(gpu, film)?, Film::open(gpu, copy)?);
    let (from, to) = (a.shape, b.shape);
    ensure!((to.size, to.colors) == (size, from.colors), "the copy came out as {to:?}, from {from:?}");
    let mut paint = Projector::new(gpu, from, size, from.colors)?;
    let mut again = Projector::new(gpu, to, size, from.colors)?;
    let every = (kept.len() / 8).max(1);
    let (mut worst, mut count) = (f64::MAX, 0);
    while let Some((s, time)) = b.next()? {
        let Some(&wanted) = kept.get(count) else { bail!("the copy has too many pictures") };
        ensure!((time - (wanted - kept[0])).abs() < 20_000, "a picture at the wrong time");
        let original = loop {
            let (s, t) = a.next()?.context("the copy is longer than the film")?;
            if t == wanted {
                break s;
            }
        };
        if count % every == every / 2 {
            let look = |p: &mut Projector, s: &IMFSample, area| -> Result<Vec<u8>> {
                let (t, layer) = reel::texture(s)?;
                gpu.nv12(size, |target| p.show(&t, layer, area, full(size), target, 0))
            };
            let (x, y) = (look(&mut paint, &original, whole(from))?, look(&mut again, &s, whole(to))?);
            let likeness = likeness(&x, &y);
            log::debug!("picture {count}: {likeness:.1} dB");
            worst = worst.min(likeness);
        }
        count += 1;
    }
    ensure!(count == kept.len(), "the copy has {count} pictures instead of {}", kept.len());
    println!("{count} pictures, at least {worst:.1} dB alike");
    ensure!(worst > 36.0, "only {worst:.1} dB alike");
    Ok(())
}

/// Peak signal to noise, in dB. Above 40 nobody can tell.
pub fn likeness(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(x, y)| (x.abs_diff(*y) as u64).pow(2)).sum();
    10.0 * (255.0 * 255.0 * a.len() as f64 / sum.max(1) as f64).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(film: &str, size: Size, fps: u32) -> Want {
        Want { film: film.into(), from: (3840, 2160), size, fps }
    }

    /// Copies `RP_FILM` to `RP_OUT` at `RP_W` by `RP_H`.
    #[test]
    #[ignore]
    fn copies_a_film() {
        let v = |k: &str| std::env::var(k).unwrap();
        let (film, out, w, h) = (v("RP_FILM"), v("RP_OUT"), v("RP_W"), v("RP_H"));
        let began = std::time::Instant::now();
        work(&[&film, &out, &w, &h, "30"]).unwrap();
        println!("in {:.1?}, {} KB", began.elapsed(), std::fs::metadata(out).unwrap().len() >> 10);
    }

    #[test]
    fn one_copy_serves_all_screens() {
        let all = [want("a", (1920, 1080), 30), want("b", (3840, 2160), 30), want("a", (2560, 1439), 60), want("c", (200, 100), 30)];
        assert_eq!(jobs(all.into_iter()), [want("a", (2560, 1440), 60)]);
    }

    #[test]
    fn names_tell_what_a_copy_is() {
        assert_eq!(parse(&name("abc", (1920, 1080), 30), "abc"), Some(((1920, 1080), 30)));
        assert_eq!(parse("abc-1920x1080-30.part", "abc"), None);
        assert_eq!(parse(&name("abd", (1920, 1080), 30), "abc"), None);
    }

    #[test]
    fn likeness_counts_differences() {
        assert!(likeness(&[10; 100], &[10; 100]) > 60.0);
        assert!((likeness(&[10; 100], &[11; 100]) - 48.13).abs() < 0.01);
    }
}
