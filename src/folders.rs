//! Folders in another style and color, all of them or single ones.
//!
//! We draw the pictures and tell Windows where they are, in the places it has
//! for that, so they show in every program. What was there before is kept in
//! `folders-before.json` and comes back when this is turned off.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use image::{Rgba, RgbaImage, imageops::FilterType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows::Win32::{
    System::{Com::*, Registry::*},
    UI::Shell::*,
};
use windows_core::{HSTRING, PWSTR};

use crate::{
    config::{self, local_dir},
    fonts::Place,
    colors::Rgb,
    theme,
};

/// What one can choose, in the order of the settings.
const STYLES: [&str; 5] = ["soft", "flat", "glass", "dark", "line"];
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// Numbers 3 and 4 are a folder, closed and open.
const ICONS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Shell Icons";
/// "none" shows the folder itself instead of a look into it, which Windows
/// always draws in yellow.
const INSIDE: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\Bags\AllFolders\Shell";

// ---- Drawing

fn mix(a: [f32; 3], b: [f32; 3], k: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

fn round(x: f32, y: f32, [l, t, r, b]: [f32; 4], radius: f32) -> bool {
    if x < l || x > r || y < t || y > b {
        return false;
    }
    let (dx, dy) = ((l + radius - x).max(x - r + radius).max(0.0), (t + radius - y).max(y - b + radius).max(0.0));
    dx * dx + dy * dy <= radius * radius
}

/// The back with its tab, made smaller by `less` on all sides.
fn back(x: f32, y: f32, less: f32) -> bool {
    let (l, r, b) = (0.055 + less, 0.945 - less, 0.845 - less);
    if round(x, y, [l, 0.225 + less, r, b], 0.055 - less.min(0.04)) {
        return true;
    }
    // The tab ends in a soft slope.
    let down = ((y - 0.13 - less) / 0.1).clamp(0.0, 1.0);
    let end = 0.37 - less + 0.11 * down * down * (3.0 - 2.0 * down);
    x < end && round(x, y, [l, 0.13 + less, 0.6, 0.5], 0.055 - less.min(0.04))
}

const FRONT: [f32; 4] = [0.055, 0.315, 0.945, 0.865];

/// The color at a point, from 0 to 1, and how much of it there is.
fn color(style: &str, c: [f32; 3], x: f32, y: f32, pixel: f32) -> ([f32; 3], f32) {
    let (white, black) = ([1.0; 3], [0.0; 3]);
    let front = round(x, y, FRONT, 0.06);
    let behind = back(x, y, 0.0);
    // A line that is never thinner than a pixel.
    let thin = pixel.max(0.012);
    let edge = front && !round(x, y - thin, FRONT, 0.06);
    let foot = front && !round(x, y + thin, FRONT, 0.06);
    let slope = ((x - 0.055) * 0.35 + (y - 0.315) * 1.1).clamp(0.0, 1.0);
    match style {
        "flat" if front => (c, 1.0),
        "flat" if behind => (mix(c, black, 0.28), 1.0),
        "glass" if front => {
            let (under, there): (_, f32) = if behind { (mix(c, black, 0.3), 1.0) } else { (c, 0.0) };
            let pane = mix(mix(c, white, 0.72), mix(c, white, 0.3), slope);
            let k = if edge { 0.95 } else { 0.5 };
            let pane = if edge { mix(c, white, 0.78) } else { pane };
            (if there > 0.0 { mix(under, pane, k) } else { pane }, there.max(k))
        }
        "glass" if behind => (mix(mix(c, white, 0.08), mix(c, black, 0.3), ((y - 0.13) * 3.0).clamp(0.0, 1.0)), 1.0),
        "dark" if front => {
            let gray = mix([0.255, 0.258, 0.275], [0.15, 0.152, 0.165], slope);
            (if edge { mix(gray, white, 0.2) } else if foot { mix(gray, black, 0.25) } else { gray }, 1.0)
        }
        "dark" if behind => (mix(c, black, ((y - 0.13) * 1.2).clamp(0.0, 0.3)), 1.0),
        "line" => {
            let wide = (pixel * 1.25).max(0.038);
            let [l, t, r, b] = FRONT;
            let whole = behind || front;
            let inner = back(x, y, wide) || round(x, y, [l + wide, t + wide, r - wide, b - wide], 0.03);
            let fold = front && (y - t) < wide;
            if whole && (!inner || fold) { (c, 1.0) } else { (c, if whole { 0.16 } else { 0.0 }) }
        }
        _ if front => {
            let body = mix(mix(c, white, 0.34), c, slope);
            (if edge { mix(body, white, 0.4) } else if foot { mix(c, black, 0.16) } else { body }, 1.0)
        }
        _ if behind => (mix(mix(c, black, 0.14), mix(c, black, 0.34), ((y - 0.13) * 3.0).clamp(0.0, 1.0)), 1.0),
        _ => (c, 0.0),
    }
}

fn draw(style: &str, c: Rgb, size: u32) -> RgbaImage {
    let c = c.map(|v| v as f32 / 255.0);
    let n = if size <= 64 { 6 } else { 4 };
    let pixel = 1.0 / size as f32;
    RgbaImage::from_fn(size, size, |px, py| {
        let (mut sum, mut all) = ([0.0; 3], 0.0);
        for i in 0..n * n {
            let at = |p: u32, k: u32| (p as f32 + (k as f32 + 0.5) / n as f32) * pixel;
            let (rgb, a) = color(style, c, at(px, i % n), at(py, i / n), pixel);
            (0..3).for_each(|k| sum[k] += rgb[k] * a);
            all += a;
        }
        if all == 0.0 {
            return Rgba([0; 4]);
        }
        let [r, g, b] = sum.map(|s| (s / all * 255.0).round() as u8);
        Rgba([r, g, b, (all / (n * n) as f32 * 255.0).round() as u8])
    })
}

fn png(i: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    i.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// A file with one picture in each size.
fn ico(all: &[RgbaImage]) -> Result<Vec<u8>> {
    let pictures = all.iter().map(png).collect::<Result<Vec<_>>>()?;
    let mut out = vec![0, 0, 1, 0, all.len() as u8, 0];
    let mut at = 6 + 16 * all.len() as u32;
    for (i, p) in all.iter().zip(&pictures) {
        // 0 stands for 256.
        out.extend([i.width() as u8, i.height() as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((p.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        at += p.len() as u32;
    }
    pictures.iter().for_each(|p| out.extend(p));
    Ok(out)
}

fn base64(data: &[u8]) -> String {
    const ALL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len() / 3 * 4 + 4);
    for part in data.chunks(3) {
        let n = part.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - part.len()));
        for i in 0..4 {
            out.push(if i <= part.len() { ALL[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// `auto` is the accent color.
fn rgb(text: &str) -> Rgb {
    let n = text.strip_prefix('#').filter(|t| t.len() == 6).and_then(|t| u32::from_str_radix(t, 16).ok());
    n.map_or_else(|| theme::tones().accent, |n| [(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn style(name: &str) -> &str {
    STYLES.into_iter().find(|s| *s == name).unwrap_or(STYLES[0])
}

/// What is in the file depends on its name alone: Windows remembers pictures
/// by their names.
fn file(what: &str, c: Rgb) -> Result<PathBuf> {
    let dir = local_dir().join("folders");
    let to = dir.join(format!("{what}-{:02x}{:02x}{:02x}.ico", c[0], c[1], c[2]));
    if !to.is_file() {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&to, ico(&SIZES.map(|s| draw(what, c, s)))?)?;
    }
    Ok(to)
}

/// An own picture, as an icon.
fn from_picture(of: &Path) -> Result<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (of, of.metadata()?.len(), of.metadata()?.modified()?).hash(&mut h);
    let dir = local_dir().join("folders");
    let to = dir.join(format!("own-{:016x}.ico", h.finish()));
    if !to.is_file() {
        let p = image::ImageReader::open(of)?.with_guessed_format()?.decode()?.into_rgba8();
        let all = SIZES.map(|s| {
            let k = s as f32 / p.width().max(p.height()) as f32;
            let (w, h) = (((p.width() as f32 * k).round() as u32).clamp(1, s), ((p.height() as f32 * k).round() as u32).clamp(1, s));
            let mut whole = RgbaImage::new(s, s);
            image::imageops::overlay(&mut whole, &image::imageops::resize(&p, w, h, FilterType::CatmullRom), (s - w) as i64 / 2, (s - h) as i64 / 2);
            whole
        });
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&to, ico(&all)?)?;
    }
    Ok(to)
}

// ---- Telling Windows

#[derive(Default, Serialize, Deserialize, PartialEq, Clone, Debug)]
#[serde(default)]
struct Before {
    /// Set while all folders are ours: what the three places held.
    all: Option<[Option<String>; 3]>,
    /// What the switches of Explorer were, by their names here.
    switches: BTreeMap<String, Option<u32>>,
    /// Single folders: the icon they had, and its number.
    own: BTreeMap<String, (String, i32)>,
}

fn before_path() -> PathBuf {
    local_dir().join("folders-before.json")
}

impl Before {
    fn load() -> Self {
        std::fs::read_to_string(before_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save(&self) -> Result<()> {
        Ok(std::fs::write(before_path(), serde_json::to_string(self)?)?)
    }
}

/// Our name for it, its key for this user, its name there, and its value when it is on.
const SWITCHES: [(&str, &str, &str, u32); 3] = [
    ("compact", r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "UseCompactMode", 1),
    ("home", r"Software\Classes\CLSID\{f874310e-b6b7-47dc-bc84-b9e6b38f5903}", "System.IsPinnedToNameSpaceTree", 0),
    ("gallery", r"Software\Classes\CLSID\{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}", "System.IsPinnedToNameSpaceTree", 0),
];

fn number(p: &Place, key: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4);
    let key = HSTRING::from(format!("{}{key}", p.1));
    unsafe { RegGetValueW(p.0, &key, &HSTRING::from(name), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) }.is_ok().then_some(v)
}

fn set_number(p: &Place, key: &str, name: &str, to: Option<u32>) -> Result<()> {
    let Some(v) = to else { return p.drop(key, name) };
    let key = HSTRING::from(format!("{}{key}", p.1));
    unsafe { RegSetKeyValueW(p.0, &key, &HSTRING::from(name), REG_DWORD.0, Some(&v as *const _ as _), 4) }.ok()?;
    Ok(())
}

/// Where the three are: for all users, and for this one.
struct Places {
    icons: Place,
    inside: Place,
}

impl Places {
    fn windows() -> Self {
        Self { icons: Place(HKEY_LOCAL_MACHINE, String::new()), inside: Place(HKEY_CURRENT_USER, String::new()) }
    }

    fn each(&self) -> [(&Place, &'static str, &'static str); 3] {
        [(&self.icons, ICONS, "3"), (&self.icons, ICONS, "4"), (&self.inside, INSIDE, "Logo")]
    }

    fn now(&self) -> Result<[Option<String>; 3]> {
        let [a, b, c] = self.each().map(|(p, key, name)| p.get(key, name));
        Ok([a?, b?, c?])
    }

    fn set(&self, to: &[Option<String>; 3]) -> Result<()> {
        for ((p, key, name), v) in self.each().into_iter().zip(to) {
            match v {
                Some(v) => p.put(key, name, v)?,
                None => p.drop(key, name)?,
            }
        }
        Ok(())
    }
}

/// The icon of a single folder, from its `desktop.ini`.
fn icon_of(folder: &str) -> Option<(String, i32)> {
    let mut buf = [0u16; 1024];
    let mut s = SHFOLDERCUSTOMSETTINGS {
        dwSize: size_of::<SHFOLDERCUSTOMSETTINGS>() as u32, dwMask: FCSM_ICONFILE, pszIconFile: PWSTR(buf.as_mut_ptr()), cchIconFile: buf.len() as u32,
        ..Default::default()
    };
    unsafe { SHGetSetFolderCustomSettings(&mut s, &HSTRING::from(folder), FCS_READ) }.ok()?;
    let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
    (n > 0).then(|| (String::from_utf16_lossy(&buf[..n]), s.iIconIndex))
}

fn set_icon(folder: &str, icon: &str, index: i32) -> Result<()> {
    let mut text: Vec<u16> = icon.encode_utf16().chain([0]).collect();
    let mut s = SHFOLDERCUSTOMSETTINGS {
        dwSize: size_of::<SHFOLDERCUSTOMSETTINGS>() as u32, dwMask: FCSM_ICONFILE,
        // None at all takes the line away.
        pszIconFile: if icon.is_empty() { PWSTR::null() } else { PWSTR(text.as_mut_ptr()) },
        iIconIndex: index, ..Default::default()
    };
    unsafe { SHGetSetFolderCustomSettings(&mut s, &HSTRING::from(folder), FCS_FORCEWRITE) }?;
    Ok(())
}

static PROBLEM: Mutex<String> = Mutex::new(String::new());
/// What was asked for last, with the accent color of then.
static WISH: Mutex<Option<(config::Folders, Rgb)>> = Mutex::new(None);
static BUSY: Mutex<()> = Mutex::new(());

/// Called often; does something only when there is something new.
pub fn configure(c: &config::Folders) {
    let wish = (c.clone(), theme::tones().accent);
    let mut last = WISH.lock().unwrap();
    if last.as_ref() == Some(&wish) {
        return;
    }
    *last = Some(wish);
    drop(last);
    crate::load::spawn(|| {
        // Of several changes in a row only the last one counts.
        let old = WISH.lock().unwrap().clone();
        std::thread::sleep(Duration::from_millis(700));
        let _one = BUSY.lock().unwrap();
        let Some((c, _)) = WISH.lock().unwrap().clone().filter(|w| Some(w) == old.as_ref()) else { return };
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let done = apply(&c, &Places::windows());
        *PROBLEM.lock().unwrap() = done.err().map(|e| { log::warn!("folders: {e:#}"); format!("{e:#}") }).unwrap_or_default();
        crate::cmd::send(crate::cmd::Cmd::Report);
    });
}

/// As it was before RustPaper, for the uninstaller.
pub fn restore() -> Result<()> {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    apply(&config::Folders::default(), &Places::windows())
}

fn apply(c: &config::Folders, places: &Places) -> Result<()> {
    let mut before = Before::load();
    let mut first = Ok(());
    let mut wrong = |e: anyhow::Error| if first.is_ok() { first = Err(e) };
    // Single ones.
    for (folder, icon) in before.own.clone() {
        if !c.own.contains_key(&folder) {
            // One that is gone needs nothing.
            if Path::new(&folder).is_dir() && let Err(e) = set_icon(&folder, &icon.0, icon.1) {
                wrong(e.context(format!("{folder} keeps its picture")));
                continue;
            }
            before.own.remove(&folder);
            before.save()?;
        }
    }
    for (folder, what) in &c.own {
        let done = (|| {
            ensure!(Path::new(folder).is_dir(), "it is not there");
            let to = if what == "auto" || what.starts_with('#') { file(style(&c.style), rgb(what))? } else { from_picture(Path::new(what))? };
            let (to, now) = (to.to_string_lossy().into_owned(), icon_of(folder));
            if now.as_ref().is_some_and(|n| n.0.eq_ignore_ascii_case(&to)) {
                return Ok(());
            }
            if !before.own.contains_key(folder) {
                before.own.insert(folder.clone(), now.unwrap_or_default());
                before.save()?;
            }
            set_icon(folder, &to, 0)
        })();
        if let Err(e) = done {
            wrong(e.context(format!("{folder} keeps its picture")));
        }
    }
    for ((name, key, value, on), wanted) in SWITCHES.into_iter().zip([c.compact, c.no_home, c.no_gallery]) {
        let done = (|| {
            if wanted {
                let now = number(&places.inside, key, value);
                if !before.switches.contains_key(name) {
                    before.switches.insert(name.into(), now);
                    before.save()?;
                }
                if now != Some(on) {
                    set_number(&places.inside, key, value, Some(on))?;
                }
            } else if let Some(was) = before.switches.get(name).copied() {
                set_number(&places.inside, key, value, was)?;
                before.switches.remove(name);
                before.save()?;
            }
            anyhow::Ok(())
        })();
        if let Err(e) = done {
            wrong(e);
        }
    }
    // All of them.
    let done = (|| {
        let now = places.now()?;
        let to = if c.on {
            let f = Some(file(style(&c.style), rgb(&c.color))?.to_string_lossy().into_owned());
            if before.all.is_none() {
                before.all = Some(now.clone());
                before.save()?;
            }
            [f.clone(), f, Some("none".into())]
        } else {
            let Some(was) = before.all.clone() else { return Ok(()) };
            was
        };
        if now != to {
            places.set(&to).context("Windows did not allow it. RustPaper has to run as administrator for this")?;
            // Every program asks for its pictures again.
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        }
        if !c.on {
            before.all = None;
            before.save()?;
        }
        anyhow::Ok(())
    })();
    if let Err(e) = done {
        wrong(e);
    }
    first
}

/// For the settings: how each style looks in the chosen color.
pub fn report(c: &config::Folders) -> Value {
    static DRAWN: Mutex<Option<(Rgb, Value)>> = Mutex::new(None);
    let color = rgb(&c.color);
    let mut drawn = DRAWN.lock().unwrap();
    if drawn.as_ref().is_none_or(|d| d.0 != color) {
        let all = STYLES.iter().filter_map(|s| Some((s.to_string(), Value::from(format!("data:image/png;base64,{}", base64(&png(&draw(s, color, 96)).ok()?)))))).collect();
        *drawn = Some((color, Value::Object(all)));
    }
    json!({ "styles": drawn.as_ref().map(|d| d.1.clone()), "problem": *PROBLEM.lock().unwrap() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_base64() {
        assert_eq!([&b""[..], b"f", b"fo", b"foo", b"foob"].map(base64), ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg=="]);
    }

    #[test]
    fn icons_have_every_size() {
        let all = SIZES.map(|s| draw("soft", [90, 120, 200], s));
        let d = ico(&all).unwrap();
        assert_eq!((d[4], d[6], d[6 + 16 * 8]), (9, 16, 0));
        let largest = image::load_from_memory_with_format(&d, image::ImageFormat::Ico).unwrap();
        assert_eq!(largest.width(), 256);
        for s in STYLES {
            let i = draw(s, [90, 120, 200], 32);
            assert!(i.get_pixel(0, 0)[3] == 0 && i.get_pixel(16, 20)[3] > 20, "{s}");
        }
    }

    /// Everything in a place of its own in the registry, and one real folder.
    #[test]
    fn puts_things_back() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let key = format!(r"Software\RustPaperTest{}\", std::process::id());
        let places = Places { icons: Place(HKEY_CURRENT_USER, key.clone()), inside: Place(HKEY_CURRENT_USER, key.clone()) };
        places.icons.put(ICONS, "3", "mine.ico").unwrap();
        let was = places.now().unwrap();
        let dir = std::env::temp_dir().join(format!("rp-folders-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_string_lossy().into_owned();
        let c = config::Folders { on: true, color: "#8090a0".into(), own: [(folder.clone(), "#ff0000".into())].into(), compact: true, no_home: true, ..Default::default() };
        apply(&c, &places).unwrap();
        let now = places.now().unwrap();
        assert!(now[0].as_ref().is_some_and(|f| f.ends_with("-8090a0.ico") && Path::new(f).is_file()) && now[2].as_deref() == Some("none"), "{now:?}");
        let all = || SWITCHES.map(|s| number(&places.inside, s.1, s.2));
        assert_eq!(all(), [Some(1), Some(0), None]);
        assert!(icon_of(&folder).unwrap().0.ends_with("-ff0000.ico"));
        apply(&c, &places).unwrap();
        apply(&config::Folders::default(), &places).unwrap();
        assert_eq!((places.now().unwrap(), all()), (was, [None; 3]));
        assert_eq!((icon_of(&folder), Before::load()), (None, Before::default()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key.trim_end_matches('\\'))) };
    }

    /// Files `folders.png` into `RP_SHOTS`.
    #[test]
    #[ignore]
    fn picture_of_the_folders() {
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let mut all = RgbaImage::from_pixel(1100, 720, Rgba([32, 32, 34, 255]));
        for (row, c) in [[92, 156, 230], [200, 204, 210], [222, 90, 110]].into_iter().enumerate() {
            for (i, s) in STYLES.iter().enumerate() {
                let (x, y) = (i as i64 * 216 + 10, row as i64 * 236 + 6);
                let mut at = x;
                image::imageops::overlay(&mut all, &draw(s, c, 128), x, y);
                for size in [64, 48, 32, 20, 16] {
                    image::imageops::overlay(&mut all, &draw(s, c, size), at, y + 140);
                    at += size as i64 + 5;
                }
            }
        }
        all.save(dir.join("folders.png")).unwrap();
    }
}
