//! A large look at the chosen file while Space is pressed once: pictures,
//! films, sound, documents, text and folders. Explorer keeps the keyboard, so
//! the arrow keys go on to the next file.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, ensure};
use image::{AnimationDecoder, RgbaImage, imageops::FilterType};
use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Foundation::Uri,
    Media::{Core::MediaSource, Playback::MediaPlayer},
    Storage::{FileAccessMode, StorageFile, Streams::{DataReader, InMemoryRandomAccessStream}},
    Win32::{
        Foundation::*,
        Globalization::*,
        Graphics::{Direct2D::{Common::D2D_RECT_F, ID2D1Bitmap}, Dwm::*, Gdi::*},
        System::{Com::*, Threading::*},
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};
use windows_core::{HSTRING, w};

use crate::{
    config::{Config, Fit},
    float::{self, Touch},
    geom::Rect,
    gpu::Gpu,
    here,
    icons::{self, Icon},
    island::Spring,
    paint::{self, Align, Layer, faded, rect},
    platform,
    render::{Frame, Wallpaper, video::Video},
    start, tap, theme,
};

static OPEN: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// The window of Explorer it belongs to, while one is asked for.
static FOR: AtomicIsize = AtomicIsize::new(0);
/// The next thing to show, with the number of the look it is for.
static NEXT: Mutex<Option<(u32, Content)>> = Mutex::new(None);
static TURN: AtomicU32 = AtomicU32::new(0);

const EDGE: f32 = 10.0;
const BAR: f32 = 50.0;
const LINE: f32 = 19.0;
/// How much of a text is read.
const TEXT: usize = 256 << 10;
const PAGES: u32 = 20;

pub fn open() -> bool {
    OPEN.load(SeqCst)
}

pub fn close() {
    OPEN.store(false, SeqCst);
    wake();
}

/// Show what is chosen in this window. Quick, for the keyboard hook.
pub fn show(of: HWND) {
    static START: Once = Once::new();
    FOR.store(of.0 as isize, SeqCst);
    START.call_once(|| platform::keep("preview", run, || OPEN.store(false, SeqCst)));
    wake();
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

struct Line {
    /// Where the line of the file begins.
    number: Option<u32>,
    text: String,
}

enum Body {
    Picture(Icon),
    /// With how long each one is seen.
    Moving(Vec<(Icon, Duration)>),
    Film,
    Sound(Option<Icon>),
    Text { lines: Vec<Line>, numbers: bool },
    /// Names, and whether they are folders.
    List(Vec<(String, bool)>),
    Page(Icon),
    Card(Option<Icon>),
}

struct Content {
    file: PathBuf,
    name: String,
    about: String,
    body: Body,
    /// How large the inside wants to be, in units.
    size: (f32, f32),
    /// Another page of the document that is shown already.
    more: bool,
}

fn ending(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n} bytes"),
        1024..1_048_576 => format!("{} KB", n / 1024),
        1_048_576..1_073_741_824 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", n as f64 / 1_073_741_824.0),
    }
}

fn date(t: SystemTime) -> Option<String> {
    let t = t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos() / 100 + 116_444_736_000_000_000;
    unsafe {
        use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
        let (mut all, mut here) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        FileTimeToSystemTime(&FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }, &mut all).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &all, &mut here).ok()?;
        let mut out = [0u16; 80];
        let n = GetDateFormatEx(None, DATE_SHORTDATE, Some(&here), None, Some(&mut out), None) as usize;
        Some(String::from_utf16_lossy(&out[..n.saturating_sub(1)]))
    }
}

/// As large as fits, and never larger than it is.
fn fit((w, h): (f32, f32), (mw, mh): (f32, f32)) -> (f32, f32) {
    let k = (mw / w).min(mh / h).min(1.0);
    ((w * k).max(1.0), (h * k).max(1.0))
}

fn ready(p: RgbaImage) -> Icon {
    let (w, h) = p.dimensions();
    let mut px = p.into_raw();
    for c in px.as_chunks_mut::<4>().0 {
        let a = c[3] as u32;
        let by = |v: u8| (v as u32 * a / 255) as u8;
        *c = [by(c[2]), by(c[1]), by(c[0]), c[3]];
    }
    Icon { px, w, h }
}

/// No more pixels than are seen.
fn small(p: RgbaImage, (mw, mh): (u32, u32)) -> RgbaImage {
    let (w, h) = p.dimensions();
    let (tw, th) = fit((w as f32, h as f32), (mw as f32, mh as f32));
    if (tw as u32) < w { image::imageops::resize(&p, (tw as u32).max(1), (th as u32).max(1), FilterType::Triangle) } else { p }
}

/// The picture Windows has for a file, without its icon if `only`.
fn shell(file: &Path, size: i32, only: bool) -> Result<Icon> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None)?;
        let how = SIIGBF_BIGGERSIZEOK | if only { SIIGBF_THUMBNAILONLY } else { SIIGBF_RESIZETOFIT };
        let b = item.GetImage(SIZE { cx: size, cy: size }, how)?;
        let icon = icons::pixels(b, 4096);
        let _ = DeleteObject(b.into());
        icon
    }
}

/// Width and height as the file says it, for films.
fn measures(file: &Path) -> Option<((u32, u32), u64)> {
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None).ok()?;
        let n = |k: &PROPERTYKEY| item.GetUInt32(k).ok();
        // {64440491-4C8B-11D1-8B70-080036B11A03}
        let media = windows_core::GUID::from_u128(0x64440491_4c8b_11d1_8b70_080036b11a03);
        let sound = windows_core::GUID::from_u128(0x64440490_4c8b_11d1_8b70_080036b11a03);
        let (w, h) = (n(&PROPERTYKEY { fmtid: media, pid: 3 }).unwrap_or(0), n(&PROPERTYKEY { fmtid: media, pid: 4 }).unwrap_or(0));
        let long = item.GetUInt64(&PROPERTYKEY { fmtid: sound, pid: 3 }).unwrap_or(0) / 10_000_000;
        Some(((w, h), long))
    }
}

fn time(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// The start of a file as words, if it has any.
fn words(d: &[u8], cut: bool) -> Option<String> {
    if let Some(r) = d.strip_prefix(&[0xFF, 0xFE]) {
        return Some(String::from_utf16_lossy(&r.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()));
    }
    let d = d.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(d);
    if d.iter().any(|b| *b == 0) {
        return None;
    }
    match std::str::from_utf8(d) {
        Ok(t) => return Some(t.into()),
        // Only the last sign is cut in two.
        Err(e) if cut && d.len() - e.valid_up_to() < 4 => return Some(String::from_utf8_lossy(&d[..e.valid_up_to()]).into()),
        Err(_) => {}
    }
    // Something else than words has many signs that nobody types.
    let odd = d.iter().filter(|b| **b < 32 && !matches!(b, 9 | 10 | 12 | 13 | 27)).count();
    if odd * 50 > d.len() {
        return None;
    }
    let mut out = vec![0u16; d.len()];
    let n = unsafe { MultiByteToWideChar(old_page(), MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), d, Some(&mut out)) };
    (n > 0).then(|| String::from_utf16_lossy(&out[..n as usize]))
}

/// The signs older programs here wrote with. Windows itself may use UTF-8 by
/// now, and then the keyboards tell which language it was.
fn old_page() -> u32 {
    let of = |lang: u32| {
        let mut n = [0u16; 8];
        let got = unsafe { GetLocaleInfoW(lang, LOCALE_IDEFAULTANSICODEPAGE, Some(&mut n)) } as usize;
        String::from_utf16_lossy(&n[..got.saturating_sub(1)]).parse::<u32>().ok().filter(|p| !matches!(*p, 0 | CP_UTF8))
    };
    let acp = unsafe { GetACP() };
    if acp != CP_UTF8 {
        return acp;
    }
    let mut all = [HKL::default(); 16];
    let n = unsafe { GetKeyboardLayoutList(Some(&mut all)) }.clamp(0, 16) as usize;
    let pages: Vec<u32> = all[..n].iter().filter_map(|k| of(k.0 as usize as u32 & 0xffff)).collect();
    pages.iter().copied().find(|p| *p != 1252).unwrap_or(1252)
}

/// Lines no longer than `wide` signs.
fn wrap(text: &str, wide: usize) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line: Vec<char> = line.replace('\t', "    ").chars().filter(|c| !c.is_control()).collect();
        let mut rest = &line[..];
        let mut number = Some(i as u32 + 1);
        loop {
            // After a word where there is one.
            let n = if rest.len() <= wide { rest.len() } else { rest[..wide].iter().rposition(|c| *c == ' ').filter(|p| *p > wide / 2).map_or(wide, |p| p + 1) };
            out.push(Line { number: number.take(), text: rest[..n].iter().collect() });
            rest = &rest[n..];
            if rest.is_empty() || out.len() > 20_000 {
                break;
            }
        }
    }
    out
}

/// `room`: the most the inside can be, in units, and `k` pixels to one.
fn read(file: &Path, room: (f32, f32), k: f32) -> Result<Content> {
    let m = file.metadata()?;
    let name = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut about: Vec<String> = Vec::new();
    let end = ending(file);
    let px = ((room.0 * k) as u32, (room.1 * k) as u32);
    let body;
    let mut size = (420.0, 260.0);
    let of = |i: &Icon| (i.w as f32 / k, i.h as f32 / k);
    if m.is_dir() {
        let mut all: Vec<(String, bool)> = std::fs::read_dir(file)?.flatten().take(5000).map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().is_ok_and(|t| t.is_dir()))).collect();
        all.sort_by_key(|(n, d)| (!d, n.to_lowercase()));
        let dirs = all.iter().filter(|a| a.1).count();
        let many = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        about.push(format!("{}, {}", many(dirs, "folder"), many(all.len() - dirs, "file")));
        size = (460.0, (all.len() as f32 * 26.0 + 12.0).clamp(160.0, room.1.min(620.0)));
        body = Body::List(all);
    } else {
        match end.as_str() {
            "gif" => {
                let frames = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(std::fs::File::open(file)?))?.into_frames();
                let (mut all, mut sum) = (Vec::new(), 0);
                for f in frames {
                    let f = f?;
                    let long = Duration::from(f.delay()).max(Duration::from_millis(20));
                    let i = ready(small(f.into_buffer(), px));
                    sum += i.px.len();
                    all.push((i, long));
                    if sum > 160 << 20 {
                        break;
                    }
                }
                let first = all.first().context("an empty picture")?;
                size = of(&first.0);
                about.push(format!("{} × {}", first.0.w, first.0.h));
                body = if all.len() > 1 { Body::Moving(all) } else { Body::Picture(all.remove(0).0) };
            }
            "png" | "jpg" | "jpeg" | "jfif" | "webp" | "bmp" | "ico" => {
                use image::ImageDecoder;
                let mut r = image::ImageReader::open(file)?.with_guessed_format()?;
                let mut most = image::Limits::default();
                most.max_alloc = Some(1 << 30);
                r.limits(most);
                let mut d = r.into_decoder()?;
                // Photos of phones lie on their side.
                let turned = d.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
                let mut p = image::DynamicImage::from_decoder(d)?;
                p.apply_orientation(turned);
                about.push(format!("{} × {}", p.width(), p.height()));
                let i = ready(small(p.into_rgba8(), px));
                size = of(&i);
                body = Body::Picture(i);
            }
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "wmv" | "avi" => {
                let ((w, h), long) = measures(file).unwrap_or_default();
                let (w, h) = if w == 0 || h == 0 { (1280, 720) } else { about.push(format!("{w} × {h}")); (w, h) };
                if long > 0 {
                    about.push(time(long));
                }
                // Small ones are made larger, so there is something to see.
                let f = fit((w as f32 * 8.0, h as f32 * 8.0), (room.0, room.1));
                size = fit(f, ((w as f32 / k).max(960.0), (h as f32 / k).max(600.0)));
                body = Body::Film;
            }
            "mp3" | "wav" | "flac" | "m4a" | "aac" | "wma" | "ogg" | "opus" => {
                let long = measures(file).map_or(0, |m| m.1);
                if long > 0 {
                    about.push(time(long));
                }
                body = Body::Sound(shell(file, 512, true).ok());
                size = (380.0, 380.0);
            }
            "pdf" => {
                let (page, n) = page(file, 0, px)?;
                size = of(&page);
                about.push(if n == 1 { "1 page".into() } else { format!("{n} pages") });
                body = Body::Page(page);
            }
            _ => {
                let mut start = Vec::new();
                use std::io::Read;
                std::fs::File::open(file)?.take(TEXT as u64).read_to_end(&mut start)?;
                let program = matches!(end.as_str(), "exe" | "dll" | "msi" | "zip" | "7z" | "rar" | "iso" | "jar");
                if let Some(t) = words(&start, start.len() == TEXT).filter(|t| !program && !t.trim().is_empty()) {
                    let numbers = !matches!(end.as_str(), "txt" | "md" | "log" | "srt" | "lrc" | "rtf" | "");
                    size.0 = room.0.min(860.0);
                    let wide = ((size.0 - if numbers { 78.0 } else { 36.0 }) / 7.15) as usize;
                    let lines = wrap(&t, wide);
                    size.1 = (lines.len() as f32 * LINE + 24.0).clamp(140.0, room.1);
                    about.push(format!("{}{} lines", t.lines().count(), if start.len() == TEXT { "+" } else { "" }));
                    body = Body::Text { lines, numbers };
                } else if let Ok(i) = shell(file, px.0.min(px.1).min(1600) as i32, true) {
                    // Photos, documents and others Windows knows how to draw.
                    let i = ready_shell(i, px);
                    size = of(&i);
                    body = Body::Picture(i);
                } else {
                    if let Some(d) = crate::apps::described(&file.display().to_string()).filter(|_| matches!(end.as_str(), "exe" | "dll")) {
                        about.push(d);
                    }
                    body = Body::Card(icons::original(&file.display().to_string(), 256).ok());
                }
            }
        }
        about.push(bytes(m.len()));
    }
    about.extend(m.modified().ok().and_then(date));
    let (w, h) = fit(size, room);
    Ok(Content { file: file.into(), name, about: about.join("  ·  "), body, size: (w.max(340.0), h.max(120.0)), more: false })
}

fn ready_shell(i: Icon, (mw, mh): (u32, u32)) -> Icon {
    if i.w <= mw && i.h <= mh {
        return i;
    }
    let (w, h) = fit((i.w as f32, i.h as f32), (mw as f32, mh as f32));
    match RgbaImage::from_raw(i.w, i.h, i.px) {
        Some(p) => Icon { px: image::imageops::resize(&p, w as u32, h as u32, FilterType::Triangle).into_raw(), w: w as u32, h: h as u32 },
        None => Icon { px: vec![0; 4], w: 1, h: 1 },
    }
}

/// One page of a document, and how many there are.
fn page(file: &Path, n: u32, (mw, mh): (u32, u32)) -> Result<(Icon, u32)> {
    let f = StorageFile::GetFileFromPathAsync(&HSTRING::from(file.as_os_str()))?.join()?;
    let stream = f.OpenAsync(FileAccessMode::Read)?.join()?;
    let doc = PdfDocument::LoadFromStreamAsync(&stream)?.join()?;
    let page = doc.GetPage(n)?;
    let s = page.Size()?;
    let wide = ((mh as f32 * s.Width / s.Height.max(1.0)).min(mw as f32) as u32).clamp(64, 1800);
    let (to, how) = (InMemoryRandomAccessStream::new()?, PdfPageRenderOptions::new()?);
    how.SetDestinationWidth(wide)?;
    page.RenderWithOptionsToStreamAsync(&to, &how)?.join()?;
    let size = to.Size()?;
    ensure!((1..64 << 20).contains(&size), "an odd page");
    let r = DataReader::CreateDataReader(&to.GetInputStreamAt(0)?)?;
    r.LoadAsync(size as u32)?.join()?;
    let mut data = vec![0u8; size as usize];
    r.ReadBytes(&mut data)?;
    Ok((ready(image::load_from_memory(&data)?.into_rgba8()), doc.PageCount()?))
}

/// Follows what is chosen in Explorer, and reads it.
fn follow(front: HWND, turn: u32, room: (f32, f32), k: f32) {
    // Explorer's folders do not answer any other kind of thread.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut last: Option<PathBuf> = None;
    let on = || TURN.load(SeqCst) == turn && open();
    let tell = |c: Content| {
        *NEXT.lock().unwrap() = Some((turn, c));
        wake();
    };
    let (mut view, asked, mut passed) = (None, Instant::now(), false);
    while on() {
        if view.is_none() {
            view = here::at(front).inspect_err(|e| log::debug!("preview: {e:#}")).ok();
        }
        // The folder may have changed, and others have been chosen.
        let answer = view.as_ref().context("no folder").and_then(|v| v.chosen());
        #[cfg(test)]
        if last.is_none() {
            println!("{answer:?}");
        }
        // One that is busy is asked again, for a while.
        if answer.is_err() && last.is_none() && asked.elapsed() < Duration::from_millis(900) {
            view = None;
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        match answer.ok().and_then(|c| c.into_iter().next()) {
            Some(f) if last.as_ref() != Some(&f) => {
                last = Some(f.clone());
                let began = Instant::now();
                let c = read(&f, room, k).or_else(|e| {
                    log::debug!("preview of a {} file: {e:#}", ending(&f));
                    card(&f)
                });
                let Ok(c) = c else { continue };
                log::debug!("preview: a {} file after {:?}", ending(&f), began.elapsed());
                let pages = matches!(c.body, Body::Page(_));
                tell(c);
                // The other pages, one by one.
                let same = || view.as_ref().and_then(|v| v.chosen().ok()).is_some_and(|c| c.first() == Some(&f));
                for n in 1..if pages { PAGES } else { 1 } {
                    while on() && NEXT.lock().unwrap().is_some() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if !on() || !same() {
                        break;
                    }
                    let Ok((p, _)) = page(&f, n, ((room.0 * k) as u32, (room.1 * k) as u32)) else { break };
                    tell(Content { file: f.clone(), name: String::new(), about: String::new(), body: Body::Page(p), size: (0.0, 0.0), more: true });
                }
            }
            None if last.is_none() => {
                // The key does what it always does: it chooses the file that
                // has the frame around it, if there is one.
                if !std::mem::replace(&mut passed, true) {
                    log::debug!("preview: nothing is chosen yet");
                    tap::press(&[VK_SPACE.0]);
                } else if asked.elapsed() > Duration::from_millis(600) {
                    close();
                }
            }
            None => view = None,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(70));
    }
}

/// Only what it is, for what cannot be read.
fn card(f: &Path) -> Result<Content> {
    let m = f.metadata()?;
    let about = [(!m.is_dir()).then(|| bytes(m.len())), m.modified().ok().and_then(date)].into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
    let name = f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into_owned());
    Ok(Content { file: f.into(), name, about, body: Body::Card(icons::original(&f.display().to_string(), 256).ok()), size: (420.0, 260.0), more: false })
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper preview"), false)?;
    loop {
        float::touches();
        let front = FOR.swap(0, SeqCst);
        if front == 0 {
            platform::rest(u32::MAX);
            continue;
        }
        OPEN.store(true, SeqCst);
        platform::hurry();
        let done = session(hwnd, HWND(front as _));
        OPEN.store(false, SeqCst);
        TURN.fetch_add(1, SeqCst);
        float::show(hwnd, false);
        NEXT.lock().unwrap().take();
        if let Err(e) = done {
            log::warn!("preview: {e:#}");
        }
    }
}

/// A film, in a window of its own above the other one.
struct Film {
    hwnd: HWND,
    video: Video,
    began: Instant,
    seen: bool,
}

impl Drop for Film {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn film(gpu: &Gpu, file: &Path, at: Rect) -> Result<Film> {
    unsafe {
        let hwnd = float::window(w!("RustPaper film"), false)?;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), at.l, at.t, at.w(), at.h(), SWP_NOACTIVATE);
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
        let made = Video::new(gpu, hwnd, (at.w() as u32, at.h() as u32), file, Fit::Contain);
        let mut video = made.inspect_err(|_| drop(DestroyWindow(hwnd)))?;
        let mut c = Config::default();
        c.wallpaper.volume = 70;
        c.wallpaper.parallax = 0;
        video.configure(&c);
        Ok(Film { hwnd, video, began: Instant::now(), seen: false })
    }
}

fn sound(file: &Path) -> Result<MediaPlayer> {
    let uri = Uri::CreateUri(&HSTRING::from(format!("file:///{}", file.display().to_string().replace('\\', "/").replace('%', "%25").replace('#', "%23"))))?;
    let p = MediaPlayer::new()?;
    // Not a song for the keys of the keyboard and the island.
    p.CommandManager()?.SetIsEnabled(false)?;
    p.SetVolume(0.7)?;
    p.SetSource(&MediaSource::CreateFromUri(&uri)?)?;
    p.Play()?;
    Ok(p)
}

/// What is shown now, ready to be drawn.
struct Now {
    c: Content,
    /// One for each page or picture.
    all: Vec<(ID2D1Bitmap, f32, f32)>,
    tall: f32,
    /// How far down it is rolled.
    roll: Spring,
    frame: usize,
    turn: Instant,
}

const GAP: f32 = 10.0;

fn measure(c: &Content, (w, h): (f32, f32), all: &[(ID2D1Bitmap, f32, f32)]) -> f32 {
    match &c.body {
        Body::Text { lines, .. } => lines.len() as f32 * LINE + 24.0,
        Body::List(l) => l.len() as f32 * 26.0 + 12.0,
        Body::Page(_) => all.iter().map(|a| a.2 * w / a.1 + GAP).sum::<f32>() - GAP,
        _ => h,
    }
}

fn session(hwnd: HWND, front: HWND) -> Result<()> {
    let mut r = RECT::default();
    // The desktop is as large as all monitors: there, the mouse says which.
    let middle = if crate::platform::class_name(front) == "CabinetWClass" && unsafe { GetWindowRect(front, &mut r) }.is_ok() {
        ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
    } else {
        platform::cursor().unwrap_or_default()
    };
    let (m, k) = float::monitor(middle);
    let room = (m.w() as f32 / k * 0.78 - 2.0 * EDGE, m.h() as f32 / k * 0.8 - BAR - EDGE);
    let turn = TURN.fetch_add(1, SeqCst) + 1;
    let of = front.0 as isize;
    crate::load::spawn(move || follow(HWND(of as _), turn, room, k));
    let front_now = platform::front();
    let (mut layer, mut now): (Option<Layer>, Option<Now>) = (None, None);
    let mut gpu: Option<Gpu> = None;
    let (mut movie, mut song): (Option<Film>, Option<MediaPlayer>) = (None, None);
    let mut at = Rect::default();
    let mut seen = Spring { to: 1.0, ..Spring::new(0.0) };
    let (mut last, mut stale) = (Instant::now(), false);
    let mut drawn = Instant::now();
    loop {
        for t in float::touches() {
            if let (Touch::Wheel(n), Some(s)) = (t, &mut now) {
                let most = (s.tall - s.c.size.1).max(0.0);
                s.roll.to = (s.roll.to - n as f32 * 76.0).clamp(0.0, most);
            }
        }
        // The film covers the other one and gets the wheel for it.
        let mouse = [VK_LBUTTON, VK_RBUTTON].into_iter().any(float::held);
        let (x, y) = platform::cursor().unwrap_or_default();
        let on_it = layer.is_some() && (at.l..at.r).contains(&x) && (at.t..at.b).contains(&y);
        let other = platform::front() != front_now;
        // A click into the folder may choose another file.
        let beside = mouse && !on_it && unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } != front;
        if other || beside || crate::ui::away() {
            OPEN.store(false, SeqCst);
        }
        if !open() {
            seen.to = 0.0;
            // Sound ends at once.
            (movie, song) = (None, None);
        }
        let came = NEXT.lock().unwrap().take_if(|n| n.0 == turn).map(|n| n.1).filter(|_| open());
        if let Some(c) = came {
            let first = layer.is_none();
            if c.more {
                if let (Some(s), Some(l), Body::Page(p)) = (&mut now, &layer, &c.body) && s.c.file == c.file {
                    s.all.push((l.canvas.bitmap(&p.px, p.w, p.h)?, p.w as f32, p.h as f32));
                    s.tall = measure(&s.c, s.c.size, &s.all);
                    stale = true;
                }
            } else {
                (movie, song) = (None, None);
                let (w, h) = (((c.size.0 + 2.0 * EDGE) * k).ceil() as i32, ((c.size.1 + EDGE + BAR) * k).ceil() as i32);
                at = Rect { l: (m.l + m.r - w) / 2, t: (m.t + m.b - h) / 2, r: 0, b: 0 };
                (at.r, at.b) = (at.l + w, at.t + h);
                unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), at.l, at.t, w, h, SWP_NOACTIVATE)? };
                match &mut layer {
                    Some(l) => l.resize((w as u32, h as u32))?,
                    None => layer = Some(Layer::new(paint::device()?, hwnd, (w as u32, h as u32), k)?),
                }
                let canvas = &layer.as_ref().unwrap().canvas;
                let one = |i: &Icon| Ok::<_, anyhow::Error>((canvas.bitmap(&i.px, i.w, i.h)?, i.w as f32, i.h as f32));
                let all = match &c.body {
                    Body::Picture(i) | Body::Page(i) => vec![one(i)?],
                    Body::Moving(f) => f.iter().map(|f| one(&f.0)).collect::<Result<_>>()?,
                    Body::Sound(i) | Body::Card(i) => i.iter().map(one).collect::<Result<_>>()?,
                    _ => Vec::new(),
                };
                if matches!(c.body, Body::Film) {
                    if gpu.is_none() {
                        gpu = Some(Gpu::new()?);
                    }
                    let v = |v: f32| (v * k).round() as i32;
                    let inside = Rect { l: at.l + v(EDGE), t: at.t + v(EDGE), r: at.l + v(EDGE + c.size.0), b: at.t + v(EDGE + c.size.1) };
                    movie = film(gpu.as_ref().unwrap(), &c.file, inside).inspect_err(|e| log::debug!("preview of a film: {e:#}")).ok();
                }
                if matches!(c.body, Body::Sound(_)) {
                    song = sound(&c.file).inspect_err(|e| log::debug!("preview of a sound: {e:#}")).ok();
                }
                let tall = measure(&c, c.size, &all);
                now = Some(Now { c, all, tall, roll: Spring::new(0.0), frame: 0, turn: Instant::now() });
                stale = true;
                if first {
                    last = Instant::now();
                }
            }
        }
        let t = Instant::now();
        let took = t.duration_since(std::mem::replace(&mut last, t)).as_secs_f32().min(0.03);
        let (Some(l), Some(s)) = (&layer, &mut now) else {
            if !open() {
                return Ok(());
            }
            platform::rest(15);
            continue;
        };
        if !s.roll.still() {
            s.roll.step(took);
            stale = true;
        }
        if let Body::Moving(f) = &s.c.body && s.turn.elapsed() >= f[s.frame].1 {
            (s.frame, s.turn, stale) = ((s.frame + 1) % f.len(), t, true);
        }
        let played = song.as_ref().and_then(|p| {
            let a = p.PlaybackSession().ok()?;
            let long = a.NaturalDuration().ok()?.Duration;
            (long > 0).then(|| (a.Position().map_or(0, |p| p.Duration) as f32 / long as f32, long as u64 / 10_000_000))
        });
        stale |= played.is_some() && drawn.elapsed() > Duration::from_millis(33);
        if stale {
            draw(l, s, played)?;
            (stale, drawn) = (false, t);
        }
        let moves = !seen.still();
        if moves {
            seen.step(took);
            l.pose(0.94 + 0.06 * seen.at, 0.0, seen.at * 1.5)?;
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                float::show(hwnd, true);
            }
        }
        if seen.to == 0.0 && seen.at < 0.04 {
            return Ok(());
        }
        let mut next = if open() { 40 } else { 1 };
        if let (Some(f), Some(g)) = (&mut movie, &gpu) {
            let frame = Frame { time: f.began.elapsed().as_secs_f64(), fps: 60, cursor: None, drift: [0.0; 2], taps: &[], audio: &[0.0; 64] };
            if let Err(e) = f.video.frame(g, &frame) {
                log::debug!("preview of a film: {e:#}");
                movie = None;
                stale = true;
            } else {
                if !f.seen && f.video.ready() && !moves {
                    f.seen = true;
                    float::show(f.hwnd, true);
                }
                next = f.video.next().map_or(8, |n| n.saturating_duration_since(Instant::now()).as_millis() as u32).clamp(1, 16);
            }
        }
        if let Body::Moving(f) = &s.c.body {
            next = next.min(f[s.frame].1.saturating_sub(s.turn.elapsed()).as_millis() as u32).max(1);
        }
        if moves || !s.roll.still() {
            let _ = unsafe { DwmFlush() };
        } else {
            platform::rest(if played.is_some() { next.min(33) } else { next });
            last = Instant::now();
        }
    }
}

/// `played`: how much of a sound, and how long it is in seconds.
fn draw(l: &Layer, s: &Now, played: Option<(f32, u64)>) -> Result<()> {
    let (c, skin) = (&l.canvas, theme::skin(start::SHEET));
    let (w, h) = s.c.size;
    let inside = rect(EDGE, EDGE, w, h);
    let middle = |b: &(ID2D1Bitmap, f32, f32), most: (f32, f32), up: f32| -> D2D_RECT_F {
        let (bw, bh) = fit((b.1, b.2), most);
        rect(EDGE + (w - bw) / 2.0, EDGE + (h - bh) / 2.0 - up, bw, bh)
    };
    c.frame(|| {
        let all = rect(0.0, 0.0, w + 2.0 * EDGE, h + EDGE + BAR);
        c.pill(all, 14.0, faded(skin.base, 1.0))?;
        c.outline(all, 14.0, 1.0, skin.mark(0.1))?;
        let down = s.roll.at;
        c.within(inside, || {
            match &s.c.body {
                Body::Picture(_) | Body::Moving(_) => c.show(&s.all[s.frame].0, middle(&s.all[s.frame], (w, h), 0.0), 1.0),
                Body::Film => c.pill(inside, 8.0, skin.mark(0.05))?,
                Body::Sound(_) | Body::Card(_) => {
                    let large = if matches!(s.c.body, Body::Sound(_)) { 250.0 } else { 128.0 };
                    match s.all.first() {
                        Some(b) => {
                            // Covers are larger than that, icons are not.
                            let k = (large / b.1).min(large / b.2);
                            let (bw, bh) = (b.1 * k, b.2 * k);
                            c.show(&b.0, rect(EDGE + (w - bw) / 2.0, EDGE + (h - bh) / 2.0 - 12.0, bw, bh), 1.0);
                        }
                        None => c.glyph(if large > 200.0 { '\u{EC4F}' } else { '\u{E8A5}' }, 72.0, rect(EDGE, EDGE, w, h - 24.0), skin.ink(0.6))?,
                    }
                    if let Some((p, long)) = played {
                        let (x, y, wide) = (EDGE + 40.0, EDGE + h - 34.0, w - 80.0);
                        c.pill(rect(x, y, wide, 4.0), 2.0, skin.mark(0.14))?;
                        c.pill(rect(x, y, (wide * p.clamp(0.0, 1.0)).max(4.0), 4.0), 2.0, skin.accent)?;
                        c.line(&time((p * long as f32) as u64), 11.0, 400, Align::Left, rect(x, y + 8.0, 80.0, 16.0), skin.ink(0.6))?;
                        c.line(&time(long), 11.0, 400, Align::Right, rect(x + wide - 80.0, y + 8.0, 80.0, 16.0), skin.ink(0.6))?;
                    }
                }
                Body::Text { lines, numbers } => {
                    let first = ((down - 12.0) / LINE).max(0.0) as usize;
                    let left = if *numbers { 60.0 } else { 18.0 };
                    for (i, line) in lines.iter().enumerate().skip(first).take((h / LINE) as usize + 3) {
                        let y = EDGE + 12.0 + i as f32 * LINE - down;
                        if let (true, Some(n)) = (*numbers, line.number) {
                            c.code(&n.to_string(), Align::Right, rect(EDGE, y, 44.0, LINE), skin.ink(0.35))?;
                        }
                        c.code(&line.text, Align::Left, rect(EDGE + left, y, w - left, LINE), skin.ink(0.92))?;
                    }
                }
                Body::List(list) => {
                    let first = ((down - 6.0) / 26.0).max(0.0) as usize;
                    for (i, (name, folder)) in list.iter().enumerate().skip(first).take((h / 26.0) as usize + 3) {
                        let y = EDGE + 6.0 + i as f32 * 26.0 - down;
                        c.glyph(if *folder { '\u{E8B7}' } else { '\u{E8A5}' }, 14.0, rect(EDGE + 10.0, y, 20.0, 26.0), if *folder { skin.accent } else { skin.ink(0.6) })?;
                        c.line(name, 13.0, 400, Align::Left, rect(EDGE + 40.0, y, w - 56.0, 26.0), skin.ink(0.92))?;
                    }
                    if list.is_empty() {
                        c.line("This folder is empty", 13.0, 400, Align::Center, inside, skin.ink(0.6))?;
                    }
                }
                Body::Page(_) => {
                    let mut y = EDGE - down;
                    for b in &s.all {
                        let tall = b.2 * w / b.1;
                        if y < EDGE + h && y + tall > EDGE {
                            c.show(&b.0, rect(EDGE, y, w, tall), 1.0);
                        }
                        y += tall + GAP;
                    }
                }
            }
            if s.tall > h + 1.0 {
                let tall = (h * h / s.tall).max(28.0);
                c.pill(rect(EDGE + w - 6.0, EDGE + (h - tall) * down / (s.tall - h), 4.0, tall), 2.0, skin.mark(0.3))?;
            }
            Ok(())
        })?;
        let y = EDGE + h;
        let keys = if w > 480.0 { 150.0 } else { 0.0 };
        c.line(&s.c.name, 13.0, 600, Align::Left, rect(EDGE + 6.0, y + 6.0, w - 12.0 - keys, 20.0), skin.ink(1.0))?;
        c.line(&s.c.about, 12.0, 400, Align::Left, rect(EDGE + 6.0, y + 25.0, w - 12.0 - keys, 18.0), skin.ink(0.62))?;
        if keys > 0.0 {
            c.line("Arrow keys for the next", 11.5, 400, Align::Right, rect(EDGE + w - keys - 6.0, y + 6.0, keys, 20.0), skin.ink(0.45))?;
            c.line("Space closes", 11.5, 400, Align::Right, rect(EDGE + w - keys - 6.0, y + 25.0, keys, 18.0), skin.ink(0.45))?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_told_from_others() {
        assert_eq!(words(b"\xEF\xBB\xBFhello", false).as_deref(), Some("hello"));
        assert_eq!(words(b"\xFF\xFEh\0i\0", false).as_deref(), Some("hi"));
        assert_eq!(words(b"MZ\0\0", false), None);
        // The last letter is cut in two.
        assert_eq!(words("γεια".as_bytes().split_last().unwrap().1, true).as_deref(), Some("γει"));
        assert!(words(&[1, 2, 3, 4, 5, 200, 201], false).is_none());
    }

    #[test]
    fn long_lines_go_on_below() {
        let l = wrap("one two three\nfour", 9);
        let all: Vec<_> = l.iter().map(|l| (l.number, l.text.as_str())).collect();
        assert_eq!(all, [(Some(1), "one two "), (None, "three"), (Some(2), "four")]);
        assert_eq!(wrap(&"x".repeat(25), 10).len(), 3);
    }

    #[test]
    fn sizes_and_times() {
        assert_eq!((bytes(12), bytes(2048), bytes(3 << 20)), ("12 bytes".into(), "2 KB".into(), "3.0 MB".into()));
        assert_eq!((time(65), time(3700)), ("1:05".into(), "1:01:40".into()));
        assert_eq!(fit((4000.0, 2000.0), (1000.0, 1000.0)), (1000.0, 500.0));
        assert_eq!(fit((40.0, 20.0), (1000.0, 1000.0)), (40.0, 20.0));
    }

    /// Draws each file of the folder RP_PEEK into RP_SHOTS, without a window.
    #[test]
    #[ignore]
    fn pictures_of_files() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let to = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        for f in std::fs::read_dir(std::env::var("RP_PEEK").unwrap()).unwrap().flatten().map(|e| e.path()) {
            let began = Instant::now();
            let c = match read(&f, (1400.0, 900.0), 1.0) {
                Ok(c) => c,
                Err(e) => {
                    println!("{}: {e:#}", f.display());
                    card(&f).unwrap()
                }
            };
            println!("{} {:?} {:?} {}", c.name, c.size, began.elapsed(), c.about);
            let hwnd = float::window(w!("RustPaper preview test"), false).unwrap();
            let size = ((c.size.0 + 2.0 * EDGE) as u32, (c.size.1 + EDGE + BAR) as u32);
            let l = Layer::new(paint::device().unwrap(), hwnd, size, 1.0).unwrap();
            let all: Vec<_> = match &c.body {
                Body::Picture(i) | Body::Page(i) => vec![i],
                Body::Moving(f) => f.iter().map(|f| &f.0).collect(),
                Body::Sound(i) | Body::Card(i) => i.iter().collect(),
                _ => Vec::new(),
            };
            let all: Vec<_> = all.iter().map(|i| (l.canvas.bitmap(&i.px, i.w, i.h).unwrap(), i.w as f32, i.h as f32)).collect();
            let tall = measure(&c, c.size, &all);
            let name = c.name.clone();
            let s = Now { c, all, tall, roll: Spring::new(0.0), frame: 0, turn: Instant::now() };
            draw(&l, &s, matches!(s.c.body, Body::Sound(_)).then_some((0.3, 215))).unwrap();
            l.canvas.snapshot().unwrap().save(to.join(format!("peek-{name}.png"))).unwrap();
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }

    /// With a folder opened for it: RP_PEEK, whose files are shown one after
    /// the other on the second monitor. RP_SHOTS gets what was seen.
    #[test]
    #[ignore]
    fn follows_explorer() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let (dir, to) = (PathBuf::from(std::env::var("RP_PEEK").unwrap()), PathBuf::from(std::env::var("RP_SHOTS").unwrap()));
        let before: Vec<isize> = here::all().unwrap().iter().map(|o| o.tab).collect();
        std::process::Command::new("explorer.exe").arg(&dir).spawn().unwrap();
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let mut found = None;
        for _ in 0..60 {
            wait(100);
            found = here::all().unwrap().into_iter().find(|o| !before.contains(&o.tab) && o.view.place().is_ok_and(|p| Path::new(&p) == dir));
            if found.is_some() {
                break;
            }
        }
        let o = found.expect("no new folder");
        let h = HWND(o.window as _);
        unsafe { SetWindowPos(h, None, 2000, 200, 1100, 800, SWP_NOZORDER | SWP_NOACTIVATE).unwrap() };
        wait(600);
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        for (i, f) in files.iter().enumerate() {
            o.view.choose(f).unwrap();
            if i == 0 {
                show(h);
            }
            wait(if ending(f) == "mp4" { 2500 } else { 900 });
            assert_eq!(o.view.chosen().unwrap(), [f.clone()]);
            assert!(open(), "{}", f.display());
            let (m, _) = float::monitor((2500, 600));
            let mut px = crate::snip::copy(m).unwrap();
            px.chunks_exact_mut(4).for_each(|p| (p.swap(0, 2), p[3] = 255).1);
            RgbaImage::from_raw(m.w() as u32, m.h() as u32, px).unwrap().save(to.join(format!("live-{i}.png"))).unwrap();
        }
        close();
        wait(600);
        let shown = unsafe { FindWindowW(None, w!("RustPaper preview")).is_ok_and(|h| IsWindowVisible(h).as_bool()) };
        // The same folder, without a preview, is closed again.
        unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
        assert!(!shown);
    }
}
