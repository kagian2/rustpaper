//! Makes another kind of file out of one: pictures, films and sound, or one
//! small enough to be sent on Discord. The original always stays. All of it
//! with what Windows has; films are encoded by the graphics card.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, codecs::jpeg::JpegEncoder, imageops::FilterType};
use windows::{
    Media::{MediaProperties::*, Transcoding::*},
    Storage::StorageFile,
    Win32::{
        Foundation::{GENERIC_READ, HWND},
        Graphics::Imaging::*,
        System::Com::*,
    },
};
use windows_core::HSTRING;
use windows_future::{AsyncActionProgressHandler, AsyncActionWithProgressCompletedHandler};

use crate::{clips, files, here, index, live, platform, toast};

/// What Discord takes from people who do not pay, and a little less.
const DISCORD: u64 = 10 << 20;
const AIM: u64 = DISCORD - (DISCORD >> 5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Picture,
    Film,
    Sound,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum To {
    Is(&'static str),
    Small,
}

fn ending(f: &Path) -> String {
    f.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn kind(f: &Path) -> Option<Kind> {
    Some(match ending(f).as_str() {
        "png" | "jpg" | "jpeg" | "jfif" | "webp" | "bmp" | "gif" | "ico" | "heic" | "heif" | "avif" | "tif" | "tiff" | "jxl" | "dng" | "cr2" | "nef" | "arw" => Kind::Picture,
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "wmv" | "avi" | "3gp" | "ts" | "mts" | "m2ts" => Kind::Film,
        "mp3" | "m4a" | "aac" | "wav" | "flac" | "wma" | "ogg" | "opus" | "aiff" => Kind::Sound,
        _ => return None,
    })
}

/// What can be made of these.
fn ways(files: &[PathBuf]) -> Vec<(To, char, String)> {
    let Some(k) = files.first().and_then(|f| kind(f)).filter(|k| files.iter().all(|f| kind(f) == Some(*k))) else { return Vec::new() };
    let same = |e: &str| files.iter().all(|f| ending(f).replace("jpeg", "jpg") == e);
    let all: &[(&str, &str)] = match k {
        Kind::Picture => &[("png", "PNG"), ("jpg", "JPG"), ("webp", "WebP"), ("ico", "Icon (ICO)")],
        Kind::Film => &[("mp4", "MP4"), ("mp3", "Only the sound (MP3)")],
        Kind::Sound => &[("mp3", "MP3"), ("m4a", "M4A"), ("wav", "WAV"), ("flac", "FLAC")],
    };
    let sign = match k {
        Kind::Picture => '\u{E91B}',
        Kind::Film => '\u{E714}',
        Kind::Sound => '\u{E8D6}',
    };
    let mut out: Vec<_> = all.iter().filter(|a| !same(a.0)).map(|a| (To::Is(a.0), if a.0 == "mp3" { '\u{E8D6}' } else { sign }, a.1.to_string())).collect();
    if files.iter().any(|f| f.metadata().is_ok_and(|m| m.len() > DISCORD)) {
        out.push((To::Small, '\u{E8F2}', "Small enough for Discord".into()));
    }
    out
}

/// A place beside the original that nobody has.
fn beside(from: &Path, add: &str, end: &str) -> PathBuf {
    let stem = from.file_stem().unwrap_or_default().to_string_lossy();
    let mut to = from.with_file_name(format!("{stem}{add}.{end}"));
    let mut n = 2;
    while to.exists() {
        to = from.with_file_name(format!("{stem}{add} ({n}).{end}"));
        n += 1;
    }
    to
}

// ---- Pictures

/// Turned the way the camera was held.
fn picture(f: &Path) -> Result<DynamicImage> {
    let ours = || -> Result<DynamicImage> {
        let mut d = ImageReader::open(f)?.with_guessed_format()?.into_decoder()?;
        let turn = d.orientation()?;
        let mut p = DynamicImage::from_decoder(d)?;
        p.apply_orientation(turn);
        Ok(p)
    };
    ours().or_else(|_| theirs(f))
}

/// With what Windows can read: pictures of phones and cameras.
fn theirs(f: &Path) -> Result<DynamicImage> {
    unsafe {
        let all: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let d = all.CreateDecoderFromFilename(&HSTRING::from(f.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).context("Windows cannot read this picture")?;
        let c = all.CreateFormatConverter()?;
        c.Initialize(&d.GetFrame(0)?, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        c.GetSize(&mut w, &mut h)?;
        ensure!(w as u64 * h as u64 <= 200_000_000, "the picture is too large");
        let mut px = vec![0; (w * h * 4) as usize];
        c.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        Ok(DynamicImage::ImageRgba8(image::RgbaImage::from_raw(w, h, px).context("an odd picture")?))
    }
}

/// On white, for kinds that cannot be seen through.
fn solid(p: &DynamicImage) -> DynamicImage {
    if !p.color().has_alpha() {
        return DynamicImage::ImageRgb8(p.to_rgb8());
    }
    let mut out = image::RgbImage::new(p.width(), p.height());
    for (o, i) in out.pixels_mut().zip(p.to_rgba8().pixels()) {
        let a = i[3] as u32;
        *o = image::Rgb([0, 1, 2].map(|n| ((i[n] as u32 * a + 255 * (255 - a)) / 255) as u8));
    }
    DynamicImage::ImageRgb8(out)
}

fn jpg(p: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    p.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality))?;
    Ok(out)
}

fn draw(from: &Path, to: To) -> Result<(Vec<u8>, &'static str)> {
    let p = picture(from)?;
    let mut out = std::io::Cursor::new(Vec::new());
    let end = match to {
        To::Is("jpg") => return Ok((jpg(&solid(&p), 92)?, "jpg")),
        To::Small => {
            let p = solid(&p);
            let mut side = p.width().max(p.height());
            loop {
                let small = if side < p.width().max(p.height()) { p.resize(side, side, FilterType::Lanczos3) } else { p.clone() };
                for q in [90, 80] {
                    let out = jpg(&small, q)?;
                    if out.len() as u64 <= AIM {
                        return Ok((out, "jpg"));
                    }
                }
                side = side * 3 / 4;
            }
        }
        To::Is("ico") => {
            let p = if p.width() > 256 || p.height() > 256 { p.resize(256, 256, FilterType::Lanczos3) } else { p };
            DynamicImage::ImageRgba8(p.to_rgba8()).write_to(&mut out, ImageFormat::Ico)?;
            "ico"
        }
        To::Is("webp") => {
            DynamicImage::ImageRgba8(p.to_rgba8()).write_to(&mut out, ImageFormat::WebP)?;
            "webp"
        }
        _ => {
            p.write_to(&mut out, ImageFormat::Png)?;
            "png"
        }
    };
    Ok((out.into_inner(), end))
}

// ---- Films and sound

#[derive(Debug, Clone, Copy, PartialEq)]
struct Shape {
    w: u32,
    h: u32,
    /// Bits a second.
    film: u32,
    sound: u32,
}

/// As good as fits in so many bytes.
fn squeezed((w, h): (u32, u32), secs: f64, bytes: u64) -> Result<Shape> {
    let all = bytes as f64 * 8.0 / secs.max(0.5) * 0.96;
    let sound = if all > 900_000.0 { 128_000 } else { 96_000 };
    let film = all - sound as f64;
    ensure!(film > 90_000.0, "it is too long for that");
    // Fewer pixels look better than blocks.
    let most = [(4_500_000.0, 1080), (1_600_000.0, 720), (800_000.0, 540), (400_000.0, 480), (200_000.0, 360), (0.0, 240)];
    let short = most.iter().find(|m| film >= m.0).map_or(240, |m| m.1).min(w.min(h));
    let k = short as f64 / w.min(h).max(1) as f64;
    let even = |v: u32| ((v as f64 * k / 2.0).round() as u32 * 2).max(16);
    Ok(Shape { w: even(w), h: even(h), film: film.min(12_000_000.0) as u32, sound })
}

fn opened(f: &Path) -> Result<StorageFile> {
    Ok(StorageFile::GetFileFromPathAsync(&HSTRING::from(f.as_os_str()))?.join()?)
}

/// Width and height as they are stored, seconds, and bits a second. A film of
/// a phone held upright lies on its side, and Windows turns it, also the
/// shape that is asked for.
fn about(f: &StorageFile) -> Result<((u32, u32), f64, u32)> {
    let p = f.Properties()?.GetVideoPropertiesAsync()?.join()?;
    let secs = Duration::from(p.Duration()?).as_secs_f64();
    let (w, h) = (p.Width()?, p.Height()?);
    Ok(((w, h), secs, p.Bitrate()?))
}

/// `stop` ends it, `told` hears how far it is.
fn transcode(from: &Path, to: &Path, how: &MediaEncodingProfile, stop: &AtomicBool, told: impl Fn(f32) + Send + 'static) -> Result<()> {
    std::fs::write(to, b"")?;
    let t = MediaTranscoder::new()?;
    t.SetHardwareAccelerationEnabled(true)?;
    t.SetAlwaysReencode(true)?;
    let ready = t.PrepareFileTranscodeAsync(&opened(from)?, &opened(to)?, how)?.join()?;
    if !ready.CanTranscode()? {
        bail!(match ready.FailureReason()? {
            TranscodeFailureReason::CodecNotFound => "Windows has no codec for it",
            _ => "Windows cannot convert it",
        });
    }
    let go = ready.TranscodeAsync()?;
    go.SetProgress(&AsyncActionProgressHandler::new(move |_, p| {
        told(*p as f32 / 100.0);
        Ok(())
    }))?;
    let (done, wait) = std::sync::mpsc::channel();
    go.SetCompleted(&AsyncActionWithProgressCompletedHandler::new(move |_, _| {
        let _ = done.send(());
        Ok(())
    }))?;
    while wait.recv_timeout(Duration::from_millis(200)).is_err() {
        if stop.load(SeqCst) {
            go.Cancel()?;
        }
    }
    Ok(go.GetResults()?)
}

fn sound(end: &str) -> Result<MediaEncodingProfile> {
    let q = AudioEncodingQuality::High;
    Ok(match end {
        "m4a" => MediaEncodingProfile::CreateM4a(q)?,
        "wav" => MediaEncodingProfile::CreateWav(q)?,
        "flac" => MediaEncodingProfile::CreateFlac(q)?,
        _ => MediaEncodingProfile::CreateMp3(q)?,
    })
}

fn film(s: Shape, silent: bool) -> Result<MediaEncodingProfile> {
    let p = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p)?;
    let v = p.Video()?;
    v.SetWidth(s.w)?;
    v.SetHeight(s.h)?;
    v.SetBitrate(s.film)?;
    if silent {
        p.SetAudio(None)?;
    } else {
        p.Audio()?.SetBitrate(s.sound)?;
    }
    Ok(p)
}

/// Encode one into `to`. Gives back whether it is as small as asked.
fn encode(from: &Path, to: &Path, what: To, k: Kind, stop: &AtomicBool, told: Arc<dyn Fn(f32) + Send + Sync>) -> Result<()> {
    let once = |how: &MediaEncodingProfile| {
        let told = told.clone();
        transcode(from, to, how, stop, move |p| told(p))
    };
    let (size, secs, bits) = about(&opened(from)?)?;
    match (k, what) {
        (_, To::Is(end)) if end != "mp4" => once(&sound(end)?),
        (Kind::Film, To::Is(_)) => {
            // Better codecs need fewer bits than this one for the same.
            let film_bits = (bits as f64 * 1.3).clamp(1_500_000.0, 80_000_000.0) as u32;
            let even = |v: u32| (v / 2 * 2).max(16);
            once(&film(Shape { w: even(size.0), h: even(size.1), film: film_bits, sound: 192_000 }, false)?)
        }
        (Kind::Film, To::Small) => {
            let mut aim = AIM;
            for _ in 0..4 {
                once(&film(squeezed(size, secs, aim)?, false)?)?;
                let is = to.metadata()?.len();
                if is <= DISCORD - (DISCORD >> 7) {
                    return Ok(());
                }
                // Encoders do not keep to what they are told that well.
                aim = (aim as f64 * AIM as f64 / is as f64 * 0.97) as u64;
            }
            bail!("it does not get small enough")
        }
        _ => {
            let all = AIM as f64 * 8.0 / secs_of(from)?.max(1.0);
            ensure!(all > 48_000.0, "it is too long for that");
            let p = sound("mp3")?;
            // What MP3 has steps for.
            let step = [320, 256, 192, 160, 128, 96, 80, 64, 48].into_iter().map(|k| k * 1000).find(|k| *k as f64 <= all).unwrap_or(48_000);
            p.Audio()?.SetBitrate(step)?;
            once(&p)?;
            ensure!(to.metadata()?.len() <= DISCORD, "it does not get small enough");
            Ok(())
        }
    }
}

fn secs_of(f: &Path) -> Result<f64> {
    let p = opened(f)?.Properties()?.GetMusicPropertiesAsync()?.join()?;
    Ok(Duration::from(p.Duration()?).as_secs_f64())
}

// ---- All of it

fn convert(from: &Path, what: To, stop: &AtomicBool, told: Arc<dyn Fn(f32) + Send + Sync>) -> Result<PathBuf> {
    let k = kind(from).context("there is nothing to make of it")?;
    let add = if what == To::Small { " small" } else { "" };
    if k == Kind::Picture {
        let (data, end) = draw(from, what)?;
        let to = beside(from, add, end);
        std::fs::write(&to, data)?;
        return Ok(to);
    }
    let end = match (what, k) {
        (To::Is(e), _) => e,
        (To::Small, Kind::Film) => "mp4",
        _ => "mp3",
    };
    // Under another name until it is whole.
    let half = beside(from, " (converting)", end);
    let done = encode(from, &half, what, k, stop, told).and_then(|_| {
        ensure!(half.metadata()?.len() > 0, "nothing came out");
        let to = beside(from, add, end);
        std::fs::rename(&half, &to)?;
        Ok(to)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&half);
    }
    done
}

static STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// Let somebody choose what to make of what is chosen in the folder in use.
pub fn ask() {
    let front = platform::front().0 as isize;
    let at = platform::cursor().unwrap_or_default();
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if let Err(e) = choose(HWND(front as _), at) {
            toast::say(format!("Could not convert: {e:#}"));
        }
    });
}

fn choose(front: HWND, at: (i32, i32)) -> Result<()> {
    // Once more stops what is going on.
    if let Some(s) = STOP.lock().unwrap().as_ref() {
        let s = s.clone();
        files::ask(at, vec![files::Row { sign: '\u{E711}', text: "Stop converting".into(), off: false }], move |_| s.store(true, SeqCst));
        return Ok(());
    }
    ensure!(here::is_folder(front), "choose a file in a folder first");
    let all = here::at(front)?.chosen()?;
    ensure!(!all.is_empty(), "choose a file first");
    let ways = ways(&all);
    ensure!(!ways.is_empty(), "choose pictures, films or sound, and only one kind at a time");
    let name = if all.len() == 1 { all[0].file_name().unwrap_or_default().to_string_lossy().into_owned() } else { format!("{} files", all.len()) };
    let mut rows = vec![files::Row { sign: '\u{E895}', text: format!("Convert {name} to"), off: true }];
    rows.extend(ways.iter().map(|w| files::Row { sign: w.1, text: w.2.clone(), off: false }));
    let front = front.0 as isize;
    files::ask(at, rows, move |i| {
        let Some(w) = i.checked_sub(1).and_then(|i| ways.get(i)) else { return };
        let to = w.0;
        crate::load::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            go(all, to, front);
        });
    });
    Ok(())
}

fn go(all: Vec<PathBuf>, to: To, front: isize) {
    let stop = Arc::new(AtomicBool::new(false));
    *STOP.lock().unwrap() = Some(stop.clone());
    let work = Arc::new(live::Work::new("Converting", "Starting"));
    let (mut done, mut wrong) = (Vec::new(), None);
    let count = all.len();
    for (i, f) in all.iter().enumerate() {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (w, began) = (work.clone(), Instant::now());
        let told: Arc<dyn Fn(f32) + Send + Sync> = Arc::new(move |p| {
            let left = began.elapsed().as_secs_f32() * (1.0 - p) / p.max(0.01);
            let left = if p > 0.05 { format!(", {} left", if left > 90.0 { format!("{:.0} min", left / 60.0) } else { format!("{left:.0} s") }) } else { String::new() };
            w.at(format!("{name}{left}"), Some((i as f32 + p) / count as f32));
        });
        told(0.0);
        match convert(f, to, &stop, told) {
            Ok(t) => done.push(t),
            Err(_) if stop.load(SeqCst) => break,
            Err(e) => {
                log::warn!("convert: {}: {e:#}", f.display());
                wrong = Some(format!("{}: {e:#}", f.file_name().unwrap_or_default().to_string_lossy()));
            }
        }
    }
    *STOP.lock().unwrap() = None;
    drop(work);
    if stop.load(SeqCst) {
        return toast::say("Converting was stopped");
    }
    let size = |f: &PathBuf| index::say(f.metadata().map_or(0, |m| m.len()));
    let names: Vec<String> = done.iter().map(|d| d.to_string_lossy().into_owned()).collect();
    // To be sent at once.
    let copied = to == To::Small && !done.is_empty() && clips::put_files(names).is_ok();
    let tail = if copied { ". Copied, paste it in the chat" } else { "" };
    match (&done[..], wrong) {
        ([], Some(e)) => toast::say(format!("Could not convert {e}")),
        (d, Some(e)) => toast::say(format!("{} converted, but not {e}", d.len())),
        ([one], None) => toast::say(format!("{} is ready, {}{tail}", one.file_name().unwrap_or_default().to_string_lossy(), size(one))),
        (d, None) => toast::say(format!("{} files are ready{tail}", d.len())),
    }
    // Show it, if the folder is still there.
    if let Some(f) = done.last()
        && let Ok(v) = here::at(HWND(front as _))
        && v.folder().is_ok_and(|p| Some(p.as_path()) == f.parent())
    {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(150));
            if v.choose(f).is_ok() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("rustpaper-convert").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn quiet() -> Arc<dyn Fn(f32) + Send + Sync> {
        Arc::new(|_| {})
    }

    #[test]
    fn makes_other_pictures() {
        let d = place("pictures");
        let from = d.join("a b.png");
        let mut p = image::RgbaImage::from_pixel(400, 300, image::Rgba([200, 30, 30, 255]));
        p.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        p.save(&from).unwrap();
        for (end, size) in [("jpg", (400, 300)), ("webp", (400, 300)), ("ico", (256, 192)), ("png", (400, 300))] {
            let to = convert(&from, To::Is(end), &AtomicBool::new(false), quiet()).unwrap();
            assert_eq!(ending(&to), end);
            let p = image::open(&to).unwrap();
            assert_eq!((p.width(), p.height()), size, "{end}");
        }
        // The original is never written over.
        assert!(d.join("a b (2).png").exists());
        let white = image::open(d.join("a b.jpg")).unwrap().to_rgb8().get_pixel(0, 0).0;
        assert!(white[1] > 90, "{white:?}");
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert_eq!(theirs(&from).unwrap().to_rgba8().get_pixel(9, 9).0, [200, 30, 30, 255]);
    }

    #[test]
    fn knows_what_fits() {
        // A minute of 1080p, and a clip that is long.
        assert_eq!(squeezed((1920, 1080), 60.0, AIM).unwrap().h, 540);
        assert_eq!(squeezed((1920, 1080), 10.0, AIM).unwrap().h, 1080);
        let tall = squeezed((1080, 1920), 200.0, AIM).unwrap();
        assert!(tall.w < tall.h && tall.w % 2 == 0 && tall.h % 2 == 0, "{tall:?}");
        assert!(squeezed((1920, 1080), 3600.0, AIM).is_err());
        assert!(ways(&[PathBuf::from("a.png"), PathBuf::from("b.mp3")]).is_empty());
        assert!(ways(&[PathBuf::from("a.jpeg")]).iter().all(|w| w.0 != To::Is("jpg")));
    }

    /// `RP_FILM`: a film to try it with. It is copied first.
    #[test]
    #[ignore]
    fn makes_films_small() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let d = place("films");
        let source = PathBuf::from(std::env::var("RP_FILM").unwrap());
        let from = d.join(format!("film.{}", ending(&source)));
        std::fs::copy(&source, &from).unwrap();
        let was = about(&opened(&from).unwrap()).unwrap();
        println!("{} {was:?}", index::say(from.metadata().unwrap().len()));
        for to in [To::Small, To::Is("mp3"), To::Is("mp4")] {
            let t = Instant::now();
            match convert(&from, to, &AtomicBool::new(false), quiet()) {
                Ok(f) => println!("{to:?}: {} {:?} in {:.1} s", index::say(f.metadata().unwrap().len()), about(&opened(&f).unwrap()).unwrap(), t.elapsed().as_secs_f32()),
                Err(e) => println!("{to:?}: {e:#}"),
            }
        }
        assert!(std::fs::read_dir(&d).unwrap().flatten().all(|f| !f.file_name().to_string_lossy().contains("converting")));
    }
}
