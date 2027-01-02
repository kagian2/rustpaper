//! Sharp icons for Windows' taskbar. Explorer only has small ones and would
//! stretch them; our library inside of it asks for each program in the size it
//! is shown at, and gets a file.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::HWND,
    System::Com::*,
    UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath},
};
use windows_core::HSTRING;

use crate::{
    config,
    icons::{self, Icon},
    switcher,
};

/// What cannot be had, and is not looked for again.
static NONE: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Programs get new icons now and then.
const OLD: Duration = Duration::from_secs(7 * 24 * 3600);

pub fn dir() -> PathBuf {
    config::local_dir().join("taskbar")
}

/// Its library makes the same name.
fn name(id: &str, px: u32) -> String {
    let h = id.to_lowercase().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    format!("{h:016x}-{px}.png")
}

/// The library wrote down what it lacks. `done` is called if some of it is
/// there now.
pub fn wanted(done: fn()) {
    crate::load::spawn(move || {
        let mut none = NONE.lock().unwrap();
        let none = none.get_or_insert_with(|| {
            tidy(&dir());
            HashSet::new()
        });
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let list = std::fs::read_to_string(dir().join("wanted.txt")).unwrap_or_default();
        let mut made = 0;
        for line in list.lines() {
            let Some((px, id)) = line.split_once(' ').and_then(|(p, id)| Some((p.parse::<u32>().ok()?.clamp(16, 256), id))) else { continue };
            let file = dir().join(name(id, px));
            if none.contains(line) || file.exists() {
                continue;
            }
            match make(id, px, &file) {
                Ok(()) => made += 1,
                Err(e) => {
                    log::debug!("no sharp icon for {id}: {e:#}");
                    none.insert(line.into());
                }
            }
        }
        unsafe { CoUninitialize() };
        if made > 0 {
            log::debug!("taskbar: {made} sharp icons");
            done();
        }
    });
}

fn tidy(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > OLD));
        if old && f.path().extension().is_some_and(|e| e == "png") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

fn make(id: &str, px: u32, to: &Path) -> Result<()> {
    let load = |size| {
        icons::original(&format!("shell:AppsFolder\\{id}"), size).or_else(|e| match program(id) {
            Some(file) => icons::original(&file, size),
            None => Err(e),
        })
    };
    // Large first, as empty edges are cut off.
    let large = load(256.min(px as i32 * 4)).and_then(|i| if framed(&i) { load(px as i32) } else { Ok(i) });
    let icon = match large {
        Ok(i) => icons::trim(i),
        // Not in the Start menu, so it is what its window says.
        Err(_) => of_window(id, px)?,
    };
    let part = to.with_extension("part");
    fit(icon, px)?.save_with_format(&part, image::ImageFormat::Png)?;
    Ok(std::fs::rename(part, to)?)
}

/// The file, if that is what the program is called after. Windows writes its
/// own folders as numbers: `{1AC14E77-…}\dxdiag.exe`.
fn program(id: &str) -> Option<String> {
    if Path::new(id).is_absolute() {
        return Some(id.into());
    }
    let (folder, rest) = id.strip_prefix('{')?.split_once("}\\")?;
    unsafe {
        let folder = CLSIDFromString(&HSTRING::from(format!("{{{folder}}}"))).ok()?;
        let path = SHGetKnownFolderPath(&folder, KF_FLAG_DEFAULT, None).ok()?;
        let at = path.to_string();
        CoTaskMemFree(Some(path.0 as _));
        Some(format!("{}\\{rest}", at.ok()?))
    }
}

/// Windows puts icons that are too small for the size into the middle of a
/// thin frame.
fn framed(i: &Icon) -> bool {
    let (w, h) = (i.w as usize, i.h as usize);
    let clear = |x: usize, y: usize| i.px[(y * w + x) * 4 + 3] == 0;
    // How much of a ring this far from the edge is clear.
    let ring = |d: usize| {
        let all: Vec<_> = (d..w - d).flat_map(|x| [clear(x, d), clear(x, h - 1 - d)]).chain((d..h - d).flat_map(|y| [clear(d, y), clear(w - 1 - d, y)])).collect();
        all.iter().filter(|c| **c).count() * 100 / all.len()
    };
    w >= 48 && h >= 48 && (0..4).any(|d| ring(d) < 5) && ring(8) == 100
}

fn of_window(id: &str, px: u32) -> Result<Icon> {
    let same = |h: &HWND| {
        let (name, file) = icons::identity(*h);
        name.eq_ignore_ascii_case(id) || file.eq_ignore_ascii_case(id)
    };
    let window = switcher::shown().into_iter().find(same).context("nothing known")?;
    let icon = icons::of_window(window).context("the window has none")?;
    // Explorer's own is as good as a small one.
    ensure!(icon.w * 5 >= px * 4, "too small");
    Ok(icon)
}

/// In exactly this size, with plain colors as files have them.
fn fit(icon: Icon, px: u32) -> Result<image::RgbaImage> {
    let mut all = image::RgbaImage::from_raw(icon.w, icon.h, icon.px).context("odd icon")?;
    if (icon.w, icon.h) != (px, px) {
        // Still multiplied, or clear parts would leave dark edges.
        all = image::imageops::resize(&all, px, px, image::imageops::FilterType::CatmullRom);
    }
    for p in all.pixels_mut() {
        let [b, g, r, a] = p.0;
        let plain = |c: u8| if a == 0 { 0 } else { (c as u32 * 255 / a as u32).min(255) as u8 };
        p.0 = [plain(r), plain(g), plain(b), a];
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_have_files() {
        let dx = program(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\dxdiag.exe").unwrap().to_lowercase();
        assert!(dx.ends_with(r"\system32\dxdiag.exe"), "{dx}");
        assert_eq!((program(r"C:\a.exe").as_deref(), program("Microsoft.Windows.Explorer")), (Some(r"C:\a.exe"), None));
    }

    #[test]
    fn frames_are_noticed() {
        let picture = |f: fn(usize, usize) -> bool| {
            let px = (0..96 * 96).flat_map(|i| [0, 0, 0, if f(i % 96, i / 96) { 60 } else { 0 }]).collect();
            Icon { px, w: 96, h: 96 }
        };
        assert!(framed(&picture(|x, y| x == 0 || y == 0 || x == 95 || y == 95 || middle_only(x, y))));
        assert!(!framed(&picture(|_, _| true)) && !framed(&picture(middle_only)));
        fn middle_only(x: usize, y: usize) -> bool {
            (32..64).contains(&x) && (32..64).contains(&y)
        }
    }

    #[test]
    fn icons_get_the_size_and_plain_colors() {
        // Half see-through red, multiplied, as BGRA.
        let icon = Icon { px: [0, 0, 128, 128].repeat(64 * 64), w: 64, h: 64 };
        let out = fit(icon, 40).unwrap();
        assert_eq!((out.dimensions(), out.get_pixel(20, 20).0), ((40, 40), [255, 0, 0, 128]));
        // The library in Explorer has the same numbers in its test.
        assert_eq!(name("Microsoft.Windows.Explorer", 40), "fa15206a7cef8355-40.png");
    }
}
