//! Icon packs: how the icons of programs look wherever RustPaper draws them,
//! in the dock, the Start menu, the app wheel, Alt+Tab and the menus.
//!
//! Either all of them are treated the same way, or pictures from a folder take
//! their place, found by the name of the program.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
};

use anyhow::{Context, Result, ensure};
use image::{RgbaImage, imageops};

use crate::{
    config::{self, Style},
    icons::{self, Icon},
    theme,
};

static WISH: Mutex<Option<config::Icons>> = Mutex::new(None);
/// The pictures of the pack in use, by name.
static FILES: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);
static TURN: AtomicU32 = AtomicU32::new(0);
const ENDS: [&str; 7] = ["png", "ico", "webp", "jpg", "jpeg", "bmp", "gif"];

/// True if icons look different from now on.
pub fn configure(c: &config::Icons) -> bool {
    let new = Some(c.clone());
    let old = std::mem::replace(&mut *WISH.lock().unwrap(), new.clone());
    if old == new {
        return false;
    }
    *FILES.lock().unwrap() = Some(files(&c.pack));
    // At the start nobody has any yet.
    if old.is_some() || *c != config::Icons::default() {
        TURN.fetch_add(1, SeqCst);
    }
    old.is_some()
}

/// The theme has new colors. True if icons have them too.
pub fn dyed() -> bool {
    let ours = WISH.lock().unwrap().as_ref().is_some_and(|w| w.style != Style::Original);
    if ours {
        TURN.fetch_add(1, SeqCst);
    }
    ours
}

/// Counts changes, for those who keep icons.
pub fn turn() -> u32 {
    TURN.load(SeqCst)
}

pub fn dir() -> PathBuf {
    config::Config::path().with_file_name("icons")
}

/// The folders there are.
pub fn list() -> Vec<String> {
    let all = std::fs::read_dir(dir()).into_iter().flatten().flatten();
    let mut all: Vec<String> = all.filter(|f| f.path().is_dir()).filter_map(|f| f.file_name().into_string().ok()).collect();
    all.sort_by_key(|n| n.to_lowercase());
    all.truncate(100);
    all
}

/// "Visual Studio Code" and "visual-studio-code" are the same.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn files(pack: &str) -> HashMap<String, PathBuf> {
    // Only a folder in ours, whatever the settings say.
    if pack.is_empty() || Path::new(pack).components().count() != 1 || pack.starts_with('.') {
        return HashMap::new();
    }
    let all = std::fs::read_dir(dir().join(pack)).into_iter().flatten().flatten().map(|f| f.path());
    let ours = all.filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| ENDS.contains(&e.to_lowercase().as_str())));
    ours.take(5000).filter_map(|p| Some((plain(p.file_stem()?.to_str()?), p.clone()))).collect()
}

/// What a file is called, without folder and end.
fn stem(of: &str) -> String {
    Path::new(of).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The picture for this program, if there is one of its own.
fn picture(of: &str, size: i32) -> Option<Icon> {
    let own = WISH.lock().unwrap().as_ref().and_then(|w| w.own.get(of).cloned()).map(PathBuf::from);
    let file = own.or_else(|| {
        let known = |n: &str| FILES.lock().unwrap().as_ref().and_then(|f| f.get(&plain(n)).cloned());
        if FILES.lock().unwrap().as_ref().is_none_or(|f| f.is_empty()) {
            return None;
        }
        // Programs are known by their name, or by that of their file.
        known(&stem(of)).or_else(|| known(&icons::title(of)?)).or_else(|| known(&stem(&icons::target(of)?)))
    })?;
    read(&file, size).inspect_err(|e| log::debug!("{}: {e:#}", file.display())).ok()
}

fn read(file: &Path, size: i32) -> Result<Icon> {
    ensure!(std::fs::metadata(file)?.len() < 16 << 20, "too large");
    let mut r = image::ImageReader::open(file)?.with_guessed_format()?;
    let mut most = image::Limits::default();
    (most.max_image_width, most.max_image_height, most.max_alloc) = (Some(4096), Some(4096), Some(128 << 20));
    r.limits(most);
    let p = r.decode().context("not a picture")?.to_rgba8();
    let side = p.width().max(p.height()).max(1);
    let k = size.clamp(16, 512) as f32 / side as f32;
    let (w, h) = ((p.width() as f32 * k).round().max(1.0) as u32, (p.height() as f32 * k).round().max(1.0) as u32);
    let p = imageops::resize(&p, w, h, imageops::FilterType::Lanczos3);
    let mut out = RgbaImage::new(size as u32, size as u32);
    imageops::replace(&mut out, &p, ((size as u32 - w) / 2) as i64, ((size as u32 - h) / 2) as i64);
    Ok(from(&out))
}

fn from(p: &RgbaImage) -> Icon {
    let px = p.pixels().flat_map(|p| {
        let [r, g, b, a] = p.0;
        let m = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
        [m(b), m(g), m(r), a]
    });
    Icon { px: px.collect(), w: p.width(), h: p.height() }
}

/// The icon of a program as it should look. `load` gets the usual one.
pub fn dress(of: &str, size: i32, load: impl FnOnce() -> Result<Icon>) -> Result<Icon> {
    if let Some(i) = picture(of, size) {
        return Ok(i);
    }
    load().map(treat)
}

/// In the chosen style.
pub fn treat(i: Icon) -> Icon {
    let style = WISH.lock().unwrap().as_ref().map(|w| w.style).unwrap_or_default();
    match style {
        Style::Original => i,
        Style::Tiles => tile(i, theme::tones().raised),
        Style::Mono => dye(i, theme::tones().text),
        Style::Accent => dye(i, theme::tones().accent),
    }
}

/// Light and dark stay, all in shades of one color.
fn dye(mut i: Icon, c: [u8; 3]) -> Icon {
    // A dark icon should not vanish: the lightest part of each is the color.
    let light = |p: &[u8; 4]| if p[3] == 0 { 0.0 } else { (p[0] as f32 * 0.114 + p[1] as f32 * 0.587 + p[2] as f32 * 0.299) / p[3] as f32 };
    let all = i.px.as_chunks::<4>().0;
    let (mut lo, mut hi) = (1.0f32, 0.0f32);
    for l in all.iter().filter(|p| p[3] > 128).map(light) {
        (lo, hi) = (lo.min(l), hi.max(l));
    }
    let flat = hi - lo < 0.08;
    for p in i.px.as_chunks_mut::<4>().0 {
        let k = if flat { 1.0 } else { 0.38 + 0.62 * ((light(p) - lo) / (hi - lo)).clamp(0.0, 1.0) };
        let a = p[3] as f32 / 255.0;
        *p = [(c[2] as f32 * k * a) as u8, (c[1] as f32 * k * a) as u8, (c[0] as f32 * k * a) as u8, p[3]];
    }
    i
}

/// How much of a pixel is inside of a square with round corners.
fn inside(x: f32, y: f32, side: f32, round: f32) -> f32 {
    let h = side / 2.0;
    let (dx, dy) = (((x - h).abs() - (h - round)).max(0.0), ((y - h).abs() - (h - round)).max(0.0));
    (round - dx.hypot(dy) + 0.5).clamp(0.0, 1.0)
}

fn gray(i: &Icon) -> bool {
    i.px.as_chunks::<4>().0.iter().all(|p| p[0].abs_diff(p[1]).max(p[1].abs_diff(p[2])) < 24)
}

/// All in the same shape: those that fill it are cut, others stand on a tile.
fn tile(i: Icon, back: [u8; 3]) -> Icon {
    // Enough to be seen on surfaces of the same theme.
    let back = back.map(|c| c.saturating_add(18));
    let i = icons::trim(i);
    // A black sign on a dark tile would be gone, and a white one on a light.
    let (mut light, mut seen) = (0.0, 0.0);
    for p in i.px.as_chunks::<4>().0 {
        light += p[0].max(p[1]).max(p[2]) as f32;
        seen += p[3] as f32;
    }
    let (sign, tile) = (light / seen.max(1.0), back.into_iter().max().unwrap_or(0) as f32 / 255.0);
    let back = match () {
        _ if sign < 0.3 && tile < 0.5 => [228, 228, 232],
        _ if sign > 0.93 && back.into_iter().min().unwrap_or(0) > 200 && gray(&i) => [58, 58, 64],
        _ => back,
    };
    let side = i.w.max(i.h).max(1);
    let round = side as f32 * 0.235;
    let solid = i.px.as_chunks::<4>().0.iter().filter(|p| p[3] > 200).count() as f32 / (i.w * i.h).max(1) as f32;
    let full = solid > 0.93;
    let art = if full { side } else { (side as f32 * 0.7) as u32 };
    let small = RgbaImage::from_raw(i.w, i.h, i.px).map(|p| if full { p } else { imageops::resize(&p, (i.w * art / side).max(1), (i.h * art / side).max(1), imageops::FilterType::Triangle) });
    let Some(small) = small else { return Icon { px: vec![0; (side * side * 4) as usize], w: side, h: side } };
    let (ox, oy) = ((side - small.width()) / 2, (side - small.height()) / 2);
    let mut px = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let k = inside(x as f32 + 0.5, y as f32 + 0.5, side as f32, round);
            let over = if x >= ox && y >= oy && x - ox < small.width() && y - oy < small.height() { small.get_pixel(x - ox, y - oy).0 } else { [0; 4] };
            // A little lighter towards the top.
            let lift = 1.0 + 0.14 * (0.5 - y as f32 / side as f32);
            let rest = 1.0 - over[3] as f32 / 255.0;
            // `over` is BGRA already, though the picture calls it otherwise.
            let mix = |n: usize| ((over[n] as f32 + back[2 - n] as f32 * lift * rest).min(255.0) * k) as u8;
            px.extend([mix(0), mix(1), mix(2), (255.0 * k) as u8]);
        }
    }
    Icon { px, w: side, h: side }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dot(c: [u8; 4], full: bool) -> Icon {
        let px = (0..64 * 64).flat_map(|n| {
            let (x, y) = (n % 64 - 32, n / 64 - 32);
            if full || x * x + y * y < 32 * 32 { c } else { [0; 4] }
        });
        Icon { px: px.collect(), w: 64, h: 64 }
    }

    #[test]
    fn styles_keep_pixels_sound() {
        for full in [false, true] {
            for i in [tile(dot([10, 200, 30, 255], full), [40, 40, 44]), dye(dot([10, 200, 30, 255], full), [221, 122, 80])] {
                assert_eq!(i.px.len(), (i.w * i.h * 4) as usize);
                assert!(i.px.as_chunks::<4>().0.iter().all(|p| p[..3].iter().all(|c| *c <= p[3])), "colors are multiplied with alpha");
                assert_eq!(i.px[3], 0, "round or empty in the corner");
                if full {
                    break;
                }
            }
        }
        let d = dye(dot([10, 200, 30, 255], false), [221, 122, 80]);
        assert_eq!(d.px.as_chunks::<4>().0[32 * 64 + 32], [80, 122, 221, 255], "a flat one gets the color itself");
    }

    #[test]
    fn a_sign_is_seen_on_its_tile() {
        let edge = |sign: [u8; 4], back| {
            let t = tile(dot(sign, false), back);
            t.px.as_chunks::<4>().0[(t.h / 2 * t.w + 2) as usize][1]
        };
        assert!(edge([4, 4, 4, 255], [40, 40, 44]) > 200, "black on light");
        assert!(edge([255, 255, 255, 255], [235, 235, 238]) < 90, "white on dark");
        assert!(edge([10, 200, 30, 255], [40, 40, 44]) < 90 && edge([10, 200, 30, 255], [235, 235, 238]) > 200, "others as the theme is");
    }

    #[test]
    fn a_pack_is_found_by_name() {
        assert_eq!(plain("Visual Studio Code"), plain("visual-studio_code"));
        let dir = dir().join("test-pack");
        std::fs::create_dir_all(&dir).unwrap();
        RgbaImage::from_pixel(20, 10, image::Rgba([255, 0, 0, 255])).save(dir.join("My App.png")).unwrap();
        std::fs::write(dir.join("Broken.png"), "nothing").unwrap();
        std::fs::write(dir.join("notes.txt"), "nothing").unwrap();
        let all = files("test-pack");
        assert_eq!(all.len(), 2);
        let i = read(&all["myapp"], 40).unwrap();
        assert_eq!((i.w, i.h, &i.px[..4], &i.px[(20 * 40 + 20) * 4..][..4]), (40, 40, &[0u8; 4][..], &[0u8, 0, 255, 255][..]));
        assert!(read(&all["broken"], 40).is_err());
        assert!(files("..").is_empty() && files(r"a\b").is_empty() && files("").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore]
    fn picture_of_the_styles() {
        theme::wear();
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let all = icons::programs().unwrap();
        let known = ["File Explorer", "Chrome", "Discord", "Steam", "Visual Studio Code", "Terminal", "Settings", "Calculator"];
        let ids: Vec<_> = known.iter().filter_map(|k| all.iter().find(|a| a.0.contains(k)).map(|a| a.1.clone())).collect();
        let mut out = RgbaImage::from_pixel(ids.len() as u32 * 110 + 10, 450, image::Rgba([28, 28, 32, 255]));
        for (row, style) in [Style::Original, Style::Tiles, Style::Mono, Style::Accent].into_iter().enumerate() {
            configure(&config::Icons { style, ..Default::default() });
            for (n, id) in ids.iter().enumerate() {
                let Ok(i) = icons::load(id, 96).map(icons::trim) else { continue };
                let mut p = RgbaImage::from_raw(i.w, i.h, i.px).unwrap();
                p.pixels_mut().for_each(|p| {
                    let [b, g, r, a] = p.0;
                    let m = |c: u8| if a == 0 { 0 } else { (c as u32 * 255 / a as u32).min(255) as u8 };
                    p.0 = [m(r), m(g), m(b), a];
                });
                imageops::overlay(&mut out, &imageops::resize(&p, 96, 96, imageops::FilterType::Triangle), 10 + n as i64 * 110, 10 + row as i64 * 110);
            }
        }
        out.save(PathBuf::from(std::env::var("RP_SHOTS").unwrap()).join("styles.png")).unwrap();
    }
}
