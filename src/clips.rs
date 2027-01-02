//! Remembers what was copied, text, pictures and files, for the page of the
//! Start menu on Win+V.
//!
//! It stays in memory: nothing is written to disk or sent anywhere, and it is
//! gone when RustPaper ends. What password managers mark as secret is left
//! out, the same way Windows' own history does it.

use std::{
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use image::{ImageFormat, RgbaImage, imageops::FilterType};
use windows::Win32::{
    Foundation::*,
    System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*, Ole::*, Threading::GetCurrentProcessId},
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{PCWSTR, w};

use crate::{config, icons::Icon, start, tap};

#[derive(Clone, PartialEq)]
enum What {
    Text(String),
    /// A PNG file, and its size.
    Picture(Vec<u8>, (u32, u32)),
    Files(Vec<String>),
}

struct Clip {
    id: u64,
    what: What,
    when: Instant,
    /// Small and ready to draw.
    small: Option<Icon>,
}

/// The newest first.
static ALL: Mutex<Vec<Clip>> = Mutex::new(Vec::new());
static ON: AtomicBool = AtomicBool::new(false);
static KEEP: AtomicU32 = AtomicU32::new(100);
static LAST: AtomicU64 = AtomicU64::new(0);
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// All of them together take no more than this many bytes.
const ROOM: usize = 128 << 20;
const LONGEST: usize = 4 << 20;
/// How ids of clips begin, among those of programs and files.
pub const CLIP: &str = "clip:";
/// How large a small picture may be, in pixels.
const SMALL: (u32, u32) = (232, 132);

pub fn configure(c: &config::Clipboard) {
    static START: Once = Once::new();
    KEEP.store(c.keep.clamp(5, 1000), SeqCst);
    ON.store(c.on, SeqCst);
    if c.on {
        START.call_once(|| {
            crate::load::spawn(|| {
                if let Err(e) = run() {
                    log::warn!("clipboard history: {e:#}");
                }
            });
        });
        tidy(&mut ALL.lock().unwrap());
    } else {
        clear();
    }
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

/// Show them.
pub fn open() {
    start::clips();
}

impl What {
    fn size(&self) -> usize {
        match self {
            Self::Text(t) => t.len(),
            Self::Picture(p, _) => p.len(),
            Self::Files(f) => f.iter().map(String::len).sum(),
        }
    }

    /// One line about it.
    fn line(&self) -> String {
        match self {
            Self::Text(t) => {
                let mut line = String::new();
                for word in t.split_whitespace() {
                    if !line.is_empty() {
                        line.push(' ');
                    }
                    line.push_str(word);
                    if line.len() > 160 {
                        break;
                    }
                }
                line.chars().take(120).collect()
            }
            Self::Picture(_, (w, h)) => format!("Picture, {w} \u{D7} {h}"),
            Self::Files(f) => {
                let name = f.first().map_or("", |f| f.trim_end_matches('\\').rsplit('\\').next().unwrap_or(f));
                if f.len() > 1 { format!("{name} and {} more", f.len() - 1) } else { name.into() }
            }
        }
    }

    fn has(&self, words: &[String]) -> bool {
        let text = match self {
            Self::Text(t) => t.to_lowercase(),
            Self::Picture(..) => "picture image screenshot".into(),
            Self::Files(f) => f.join("\n").to_lowercase(),
        };
        words.iter().all(|w| text.contains(w))
    }
}

/// Name and id of those with these words in them.
pub fn list(typed: &str) -> Vec<(String, String)> {
    let words: Vec<String> = typed.to_lowercase().split_whitespace().map(String::from).collect();
    ALL.lock().unwrap().iter().filter(|c| c.what.has(&words)).map(|c| (c.what.line(), format!("{CLIP}{}", c.id))).collect()
}

/// Its sign, how long ago it was copied, and whether it has a picture.
pub fn about(id: &str) -> Option<(char, String, bool)> {
    let all = ALL.lock().unwrap();
    let c = all.iter().find(|c| id.strip_prefix(CLIP) == Some(&c.id.to_string()))?;
    let sign = match &c.what {
        What::Text(t) if t.starts_with("http://") || t.starts_with("https://") => '\u{E71B}',
        What::Text(_) => '\u{E8D2}',
        What::Picture(..) => '\u{E8B9}',
        What::Files(_) => '\u{E8A5}',
    };
    Some((sign, ago(c.when.elapsed()), c.small.is_some()))
}

fn ago(d: Duration) -> String {
    match d.as_secs() {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{} min", s / 60),
        s @ 3600..86400 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86400),
    }
}

pub fn small(id: &str) -> Option<Icon> {
    let all = ALL.lock().unwrap();
    let i = all.iter().find(|c| id.strip_prefix(CLIP) == Some(&c.id.to_string()))?.small.as_ref()?;
    Some(Icon { px: i.px.clone(), w: i.w, h: i.h })
}

pub fn forget(id: &str) {
    ALL.lock().unwrap().retain(|c| id.strip_prefix(CLIP) != Some(&c.id.to_string()));
}

pub fn clear() {
    ALL.lock().unwrap().clear();
}

/// Put it on the clipboard again, and into `window` if there is one.
pub fn take(id: &str, window: Option<HWND>) {
    let Some(what) = ALL.lock().unwrap().iter().find(|c| id.strip_prefix(CLIP) == Some(&c.id.to_string())).map(|c| c.what.clone()) else { return };
    let window = window.map(|w| w.0 as isize);
    crate::load::spawn(move || {
        if let Err(e) = write(&what) {
            log::warn!("clipboard: {e:#}");
            return;
        }
        let Some(window) = window.map(|w| HWND(w as _)) else { return };
        unsafe {
            // It gets the keyboard as the menu closes.
            let began = Instant::now();
            while GetForegroundWindow() != window && began.elapsed() < Duration::from_millis(500) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if GetForegroundWindow() != window {
                return;
            }
            // Enter or the Windows key may still be down.
            while began.elapsed() < Duration::from_millis(800) && [VK_LWIN, VK_RWIN, VK_RETURN, VK_SHIFT, VK_MENU].iter().any(|k| GetAsyncKeyState(k.0 as i32) < 0) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        tap::paste();
    });
}

/// Copy something of ours, and remember it like everything else.
fn put(what: What, small: Option<Icon>) -> Result<()> {
    write(&what)?;
    if on() {
        add(what, small);
    }
    Ok(())
}

pub fn put_text(text: &str) {
    if let Err(e) = put(What::Text(text.into()), None) {
        log::warn!("clipboard: {e:#}");
    }
}

/// For a moment only, and not to be remembered.
pub fn put_quietly(text: &str) {
    if let Err(e) = write(&What::Text(text.into())) {
        log::warn!("clipboard: {e:#}");
    }
}

pub fn text_now() -> Option<String> {
    let data = Board::open().ok()?.get(CF_UNICODETEXT.0 as u32)?;
    let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|c| *c != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

/// All that programs usually read, to be put back after using the clipboard.
pub fn keep() -> Vec<(u32, Vec<u8>)> {
    let names = [w!("PNG"), w!("HTML Format"), w!("Rich Text Format"), w!("Preferred DropEffect"), w!("ExcludeClipboardContentFromMonitorProcessing"), w!("CanIncludeInClipboardHistory")];
    let all = [CF_UNICODETEXT, CF_HDROP, CF_DIB].map(|f| f.0 as u32).into_iter().chain(names.map(format));
    let Ok(b) = Board::open() else { return Vec::new() };
    all.filter(|f| there(*f)).filter_map(|f| Some((f, b.get(f)?))).collect()
}

pub fn bring(all: Vec<(u32, Vec<u8>)>) {
    let Ok(b) = Board::open() else { return };
    let _ = unsafe { EmptyClipboard() };
    for (f, data) in all {
        if let Err(e) = b.set(f, &data) {
            log::debug!("clipboard: {e:#}");
        }
    }
}

/// A picture or text, and no files: Explorer itself would do nothing with it.
pub fn not_a_file() -> bool {
    let files = there(CF_HDROP.0 as u32) || [w!("FileGroupDescriptorW"), w!("FileGroupDescriptor"), w!("Shell IDList Array")].iter().any(|n| there(format(*n)));
    !files && (there(CF_DIB.0 as u32) || there(CF_UNICODETEXT.0 as u32) || there(format(w!("PNG"))))
}

/// What is there now as the inside of a file, and how the file ends.
pub fn as_file() -> Result<Option<(Vec<u8>, &'static str)>> {
    Ok(match read()? {
        Some((What::Picture(png, _), _)) => Some((png, ".png")),
        Some((What::Text(t), _)) => Some((t.into_bytes(), ".txt")),
        _ => None,
    })
}

/// Leave only the words on the clipboard. False when there are none.
pub fn make_plain() -> bool {
    let text = match Board::open() {
        // What a password manager copied is plain already, and stays secret.
        Ok(b) if secret(&b) => return there(CF_UNICODETEXT.0 as u32),
        Ok(b) => b.get(CF_UNICODETEXT.0 as u32),
        Err(_) => None,
    };
    let text: Vec<u16> = text.unwrap_or_default().chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|c| *c != 0).collect();
    if !text.is_empty() {
        put_text(&String::from_utf16_lossy(&text));
    }
    !text.is_empty()
}

pub fn put_files(files: Vec<String>) -> Result<()> {
    write(&What::Files(files))
}

pub fn put_picture(p: &RgbaImage) -> Result<()> {
    let mut png = std::io::Cursor::new(Vec::new());
    p.write_to(&mut png, ImageFormat::Png)?;
    put(What::Picture(png.into_inner(), p.dimensions()), Some(shrink(p)))
}

/// Drop the oldest ones there is no room for.
fn tidy(all: &mut Vec<Clip>) {
    all.truncate(KEEP.load(SeqCst) as usize);
    let mut sum = 0;
    let fits = all.iter().take_while(|c| {
        sum += c.what.size();
        sum <= ROOM
    });
    let n = fits.count();
    all.truncate(n);
}

fn add(what: What, small: Option<Icon>) {
    let mut all = ALL.lock().unwrap();
    // Copied again: it moves to the front.
    all.retain(|c| c.what != what);
    all.insert(0, Clip { id: LAST.fetch_add(1, SeqCst) + 1, what, when: Instant::now(), small });
    tidy(&mut all);
}

/// The clipboard, while it is ours to use.
struct Board;

impl Board {
    /// Only one program at a time may look, so it can take a few tries.
    fn open() -> Result<Self> {
        let owner = Some(HWND(WINDOW.load(SeqCst) as _)).filter(|w| !w.is_invalid());
        for _ in 0..20 {
            // A window of another thread cannot be the owner.
            let owner = owner.filter(|w| unsafe { GetWindowThreadProcessId(*w, None) == windows::Win32::System::Threading::GetCurrentThreadId() });
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        anyhow::bail!("another program keeps it busy")
    }

    fn get(&self, format: u32) -> Option<Vec<u8>> {
        unsafe {
            let m = HGLOBAL(GetClipboardData(format).ok()?.0);
            let size = GlobalSize(m);
            let p = GlobalLock(m) as *const u8;
            if p.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(p, size).to_vec();
            let _ = GlobalUnlock(m);
            Some(data)
        }
    }

    fn set(&self, format: u32, data: &[u8]) -> Result<()> {
        unsafe {
            let m = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
            let to = GlobalLock(m) as *mut u8;
            ensure!(!to.is_null(), "no memory");
            std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
            let _ = GlobalUnlock(m);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(m.0))) {
                let _ = GlobalFree(Some(m));
                return Err(e.into());
            }
        }
        Ok(())
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn format(name: PCWSTR) -> u32 {
    unsafe { RegisterClipboardFormatW(name) }
}

fn there(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

/// Its owner asks not to remember it, like password managers do.
fn secret(b: &Board) -> bool {
    let no = |name| {
        let f = format(name);
        there(f) && b.get(f).is_none_or(|v| v.iter().take(4).all(|b| *b == 0))
    };
    there(format(w!("ExcludeClipboardContentFromMonitorProcessing")))
        || there(format(w!("Clipboard Viewer Ignore")))
        || no(w!("CanIncludeInClipboardHistory"))
}

/// What is on the clipboard now, if it is something to remember.
fn read() -> Result<Option<(What, Option<Icon>)>> {
    enum Raw {
        Png(Vec<u8>),
        Dib(Vec<u8>),
    }
    let raw = {
        let b = Board::open()?;
        if secret(&b) {
            return Ok(None);
        }
        if there(CF_HDROP.0 as u32) {
            let files = unsafe {
                let drop = HDROP(GetClipboardData(CF_HDROP.0 as u32)?.0);
                (0..DragQueryFileW(drop, u32::MAX, None).min(500))
                    .map(|i| {
                        let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                        let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                        String::from_utf16_lossy(&name[..n])
                    })
                    .filter(|f| !f.is_empty())
                    .collect::<Vec<_>>()
            };
            return Ok((!files.is_empty()).then_some((What::Files(files), None)));
        }
        // Text first: a cell of a table is there as a picture as well.
        if there(CF_UNICODETEXT.0 as u32)
            && let Some(data) = b.get(CF_UNICODETEXT.0 as u32)
        {
            let units: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
            let text = String::from_utf16_lossy(&units);
            return Ok((!text.trim().is_empty() && text.len() <= LONGEST).then_some((What::Text(text), None)));
        }
        let png = format(w!("PNG"));
        if there(png) && let Some(d) = b.get(png) {
            Raw::Png(d)
        } else if there(CF_DIB.0 as u32) && let Some(d) = b.get(CF_DIB.0 as u32) {
            Raw::Dib(d)
        } else {
            return Ok(None);
        }
    };
    // The clipboard is free again while this takes its time.
    let picture = match &raw {
        Raw::Png(d) => image::load_from_memory_with_format(d, ImageFormat::Png)?,
        Raw::Dib(d) => image::load_from_memory_with_format(&bmp(d).context("odd picture")?, ImageFormat::Bmp)?,
    };
    let picture = picture.into_rgba8();
    let png = match raw {
        Raw::Png(d) => d,
        Raw::Dib(_) => {
            let mut out = std::io::Cursor::new(Vec::new());
            picture.write_to(&mut out, ImageFormat::Png)?;
            out.into_inner()
        }
    };
    let size = picture.dimensions();
    Ok(Some((What::Picture(png, size), Some(shrink(&picture)))))
}

fn shrink(p: &RgbaImage) -> Icon {
    let (w, h) = p.dimensions();
    let k = (SMALL.0 as f32 / w as f32).min(SMALL.1 as f32 / h as f32).min(1.0);
    let (w, h) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
    let mut px = image::imageops::resize(p, w, h, FilterType::Triangle).into_raw();
    for c in px.chunks_exact_mut(4) {
        let a = c[3] as u32;
        let by = |v: u8| (v as u32 * a / 255) as u8;
        (c[0], c[1], c[2]) = (by(c[2]), by(c[1]), by(c[0]));
    }
    Icon { px, w, h }
}

/// A file out of what programs put on the clipboard, which lacks the start.
fn bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |i: usize| Some(u32::from_le_bytes(dib.get(i..i + 4)?.try_into().ok()?));
    let head = u32_at(0)?;
    let (bits, packed, used) = (u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?), u32_at(16)?, u32_at(32)?);
    // After the short head follow three masks, or the palette.
    let masks = if head == 40 && packed == 3 { 12 } else { 0 };
    let palette = if used > 0 { used.min(256) } else if bits <= 8 { 1 << bits } else { 0 } * 4;
    let start = 14 + head + masks + palette;
    let mut out = Vec::with_capacity(dib.len() + 14);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(dib.len() as u32 + 14).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

/// From the bottom up, the way every program can read it.
fn dib(p: &RgbaImage) -> Vec<u8> {
    let (w, h) = p.dimensions();
    let mut out = Vec::with_capacity(40 + (w * h * 4) as usize);
    for v in [40, w, h, 1 | 32 << 16, 0, w * h * 4, 0, 0, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for row in p.rows().rev() {
        for c in row {
            // Many do not know transparency, so it is put on white.
            let a = c[3] as u32;
            let on = |v: u8| ((v as u32 * a + 255 * (255 - a)) / 255) as u8;
            out.extend_from_slice(&[on(c[2]), on(c[1]), on(c[0]), 255]);
        }
    }
    out
}

fn write(what: &What) -> Result<()> {
    let picture = match what {
        What::Picture(png, _) => Some(dib(&image::load_from_memory_with_format(png, ImageFormat::Png)?.into_rgba8())),
        _ => None,
    };
    let bytes = |t: &str| t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let b = Board::open()?;
    unsafe { EmptyClipboard()? };
    match what {
        What::Text(t) => b.set(CF_UNICODETEXT.0 as u32, &bytes(t)),
        What::Picture(png, _) => {
            b.set(CF_DIB.0 as u32, &picture.unwrap_or_default())?;
            b.set(format(w!("PNG")), png)
        }
        What::Files(files) => {
            // How far the names are from the start, a point, two switches.
            let mut data: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
            for f in files {
                data.extend(bytes(f));
            }
            data.extend([0, 0]);
            b.set(CF_HDROP.0 as u32, &data)
        }
    }
}

const READ: usize = 1;

fn run() -> Result<()> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperClips");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, ..Default::default() });
        let hwnd = CreateWindowExW(Default::default(), class, None, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(me), None)?;
        WINDOW.store(hwnd.0 as isize, SeqCst);
        AddClipboardFormatListener(hwnd)?;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // Some programs copy in several steps, and should not be disturbed.
            WM_CLIPBOARDUPDATE => drop(SetTimer(Some(hwnd), READ, 120, None)),
            WM_TIMER => {
                let _ = KillTimer(Some(hwnd), READ);
                let mut owner = 0;
                GetWindowThreadProcessId(GetClipboardOwner().unwrap_or_default(), Some(&mut owner));
                if on() && owner != GetCurrentProcessId() {
                    match read() {
                        Ok(Some((what, small))) => add(what, small),
                        Ok(None) => {}
                        Err(e) => log::debug!("clipboard: {e:#}"),
                    }
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}

/// Something to look at in pictures of the menu.
#[cfg(test)]
pub fn examples() {
    ON.store(true, SeqCst);
    clear();
    add(What::Files(vec![r"C:\Games\world backup.zip".into(), r"C:\Games\b".into()]), None);
    add(What::Text("https://github.com/kagian2/rustpaper/releases".into()), None);
    let p = RgbaImage::from_fn(640, 360, |x, y| image::Rgba([(x / 3) as u8, 90, (y / 2) as u8 + 60, 255]));
    add(What::Picture(vec![1], (1920, 1080)), Some(shrink(&p)));
    let p = RgbaImage::from_fn(300, 500, |x, y| image::Rgba([240, (x / 2) as u8, (y / 3) as u8, 255]));
    add(What::Picture(vec![2], (300, 500)), Some(shrink(&p)));
    add(What::Text("bind = SUPER, Return, exec, kitty\nbind = SUPER, Q, killactive and a long line that goes on and on".into()), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is copied comes back the same. Uses the real clipboard, so only
    /// on request, and puts back the text that was there.
    #[test]
    #[ignore]
    fn there_and_back() {
        let old = read().unwrap();
        let p = RgbaImage::from_fn(64, 48, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        p.write_to(&mut png, ImageFormat::Png).unwrap();
        for w in [What::Text("Zwölf\r\nlines".into()), What::Picture(png.into_inner(), (64, 48)), What::Files(vec![r"C:\Windows\win.ini".into(), r"C:\Windows".into()])] {
            write(&w).unwrap();
            assert!(read().unwrap().unwrap().0 == w);
        }
        if let Some((w, _)) = old {
            write(&w).unwrap();
        }
    }

    #[test]
    fn a_picture_survives_the_clipboard() {
        let mut p = RgbaImage::from_fn(7, 5, |x, y| image::Rgba([x as u8 * 30, y as u8 * 40, 90, 255]));
        let there = dib(&p);
        assert_eq!(image::load_from_memory_with_format(&bmp(&there).unwrap(), ImageFormat::Bmp).unwrap().into_rgba8(), p);
        p.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        assert_eq!(dib(&p)[40 + 4 * 7 * 4..][..3], [255, 255, 255], "clear parts become white");
        let s = shrink(&RgbaImage::new(1920, 1080));
        assert_eq!((s.w, s.h), (232, 130));
    }

    #[test]
    fn finds_and_describes() {
        let t = What::Text("  Hello\r\n\tthere  world ".into());
        assert_eq!(t.line(), "Hello there world");
        assert!(t.has(&["world".into(), "hello".into()]) && !t.has(&["you".into()]));
        assert_eq!(What::Files(vec![r"C:\a\b.png".into(), r"C:\c".into()]).line(), "b.png and 1 more");
        assert_eq!(ago(Duration::from_secs(7300)), "2 h");
    }
}
