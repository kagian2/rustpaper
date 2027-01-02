//! The wallpaper RustPaper shows now, as a small picture, and its colors.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

use windows::Win32::{
    Foundation::GENERIC_READ,
    Graphics::{Gdi::*, Imaging::*},
    System::Com::*,
};
use windows_core::HSTRING;

use crate::{Rgb, art::Picture};

/// What the settings say this monitor shows.
fn shown(settings: &str, monitor: &str) -> Option<String> {
    let part = |name: &str| settings.lines().skip_while(move |l| l.trim() != name).skip(1).take_while(|l| !l.trim().starts_with('[')).filter_map(|l| l.split_once('=')).collect::<Vec<_>>();
    let bare = |t: &str| {
        let t = t.trim();
        if t.starts_with('"') { t.trim_matches('"').replace(r"\\", r"\") } else { t.trim_matches('\'').to_string() }
    };
    let mine = part("[wallpaper.monitors]").into_iter().find(|(k, _)| bare(k) == monitor).map(|(_, v)| bare(v));
    mine.or_else(|| part("[wallpaper]").into_iter().find(|(k, _)| k.trim() == "default").map(|(_, v)| bare(v))).filter(|w| !w.is_empty())
}

fn main_monitor() -> String {
    unsafe {
        for i in 0.. {
            let mut d = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if !EnumDisplayDevicesW(None, i, &mut d, 0).as_bool() {
                break;
            }
            if d.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE) {
                let n = d.DeviceName.iter().position(|c| *c == 0).unwrap_or(0);
                return String::from_utf16_lossy(&d.DeviceName[..n]);
            }
        }
    }
    String::new()
}

/// RustPaper keeps a small picture of each wallpaper under this name.
fn small(source: &str) -> Option<PathBuf> {
    let mut h = DefaultHasher::new();
    source.hash(&mut h);
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"RustPaper\thumbs");
    [format!("{:016x}.jpg", h.finish()), format!("{:016x}-big.jpg", h.finish())].into_iter().map(|n| dir.join(n)).find(|f| std::fs::metadata(f).is_ok_and(|m| m.len() > 0))
}

/// Width and the pixels of a picture file.
fn read(file: &Path) -> windows_core::Result<(usize, Vec<Rgb>)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let d = f.CreateDecoderFromFilename(&HSTRING::from(file), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let c = f.CreateFormatConverter()?;
        c.Initialize(&d.GetFrame(0)?, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        c.GetSize(&mut w, &mut h)?;
        let mut px = vec![0u8; (w * h * 3) as usize];
        c.CopyPixels(std::ptr::null(), w * 3, &mut px)?;
        Ok((w as usize, px.chunks_exact(3).map(|p| [p[0], p[1], p[2]]).collect()))
    }
}

pub struct Wall {
    wide: usize,
    px: Vec<Rgb>,
}

/// The one on the main monitor, if RustPaper has a picture of it.
pub fn now() -> Option<Wall> {
    let settings = std::fs::read_to_string(PathBuf::from(std::env::var_os("APPDATA")?).join(r"RustPaper\config.toml")).ok()?;
    let (wide, px) = read(&small(&shown(&settings, &main_monitor())?)?).ok()?;
    (wide > 0 && px.len() >= wide).then_some(Wall { wide, px })
}

impl Wall {
    /// Its middle, in this many squares.
    pub fn picture(&self, w: usize, h: usize) -> Picture {
        let (sw, sh) = (self.wide as f32, (self.px.len() / self.wide) as f32);
        let scale = (sw / w as f32).min(sh / h as f32);
        let (left, top) = ((sw - scale * w as f32) / 2.0, (sh - scale * h as f32) / 2.0);
        let span = |at: usize, from: f32, most: f32| {
            let a = (from + at as f32 * scale).clamp(0.0, most - 1.0) as usize;
            a..((from + (at + 1) as f32 * scale).min(most) as usize).max(a + 1)
        };
        let one = |x: usize, y: usize| {
            let (mut sum, mut n) = ([0u32; 3], 0);
            for v in span(y, top, sh) {
                for u in span(x, left, sw) {
                    let p = self.px[v * self.wide + u];
                    (0..3).for_each(|i| sum[i] += p[i] as u32);
                    n += 1;
                }
            }
            Some(sum.map(|s| (s / n.max(1)) as u8))
        };
        (0..h).map(|y| (0..w).map(|x| one(x, y)).collect()).collect()
    }

    /// The two colors it is remembered by.
    pub fn colors(&self) -> Option<(Rgb, Rgb)> {
        let mut bins = [[0f32; 4]; 24];
        for p in self.px.iter().step_by(7) {
            let [r, g, b] = p.map(|v| v as f32 / 255.0);
            let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
            let weight = (hi - lo) * hi;
            if weight < 0.05 {
                continue;
            }
            let hue = if hi == r { (g - b) / (hi - lo) } else if hi == g { 2.0 + (b - r) / (hi - lo) } else { 4.0 + (r - g) / (hi - lo) };
            let bin = &mut bins[(hue.rem_euclid(6.0) * 4.0) as usize % 24];
            bin[3] += weight;
            [r, g, b].into_iter().enumerate().for_each(|(i, v)| bin[i] += v * weight);
        }
        let all: f32 = bins.iter().map(|b| b[3]).sum();
        if all < self.px.len() as f32 / 7.0 * 0.01 {
            return None;
        }
        // As strong as it can be in this hue.
        let pure = |b: &[f32; 4]| {
            let c = [b[0] / b[3], b[1] / b[3], b[2] / b[3]];
            let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]) * 0.6);
            c.map(|v| ((v - lo).max(0.0) / (hi - lo).max(0.01) * 205.0 + 50.0) as u8)
        };
        let first = (0..24).max_by(|a, b| bins[*a][3].total_cmp(&bins[*b][3]))?;
        let far = |i: usize| { let d = i.abs_diff(first); d.min(24 - d) };
        let second = (0..24).filter(|i| far(*i) >= 3 && bins[*i][3] > all * 0.04).max_by(|a, b| bins[*a][3].total_cmp(&bins[*b][3]));
        let a = pure(&bins[first]);
        Some((a, second.map_or(a.map(|v| v + ((255 - v) as f32 * 0.55) as u8), |s| pure(&bins[s]))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_is_shown() {
        let t = "[wallpaper]\ndefault = 'C:\\a.mp4'\nlibrary = []\n\n[wallpaper.monitors]\n'\\\\.\\DISPLAY1' = 'C:\\b = c.mp4'\n[look]\n";
        assert_eq!(shown(t, r"\\.\DISPLAY1").as_deref(), Some(r"C:\b = c.mp4"));
        assert_eq!(shown(t, r"\\.\DISPLAY2").as_deref(), Some(r"C:\a.mp4"));
        assert_eq!(shown("[look]\n", "x"), None);
    }

    #[test]
    fn finds_the_colors_of_a_picture() {
        let px: Vec<Rgb> = (0..3200).map(|i| if i % 80 < 50 { [200, 20, 30] } else if i % 80 < 70 { [20, 60, 190] } else { [90; 3] }).collect();
        let w = Wall { wide: 80, px };
        let (a, b) = w.colors().unwrap();
        assert!(a[0] > 200 && a[2] < 110 && b[2] > 200 && b[0] < 110, "{a:?} {b:?}");
        let p = w.picture(20, 10);
        assert_eq!((p.len(), p[0].len()), (10, 20));
        assert!(Wall { wide: 10, px: vec![[77; 3]; 400] }.colors().is_none());
    }
}
