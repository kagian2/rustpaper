//! Small previews for the settings window, made once and cached on disk.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::SeqCst},
};

use anyhow::{Context, Result, bail};
use image::{DynamicImage, RgbaImage, imageops::FilterType};
use windows::Win32::{
    Foundation::SIZE,
    Graphics::Gdi::*,
    System::Com::*,
    UI::Shell::*,
};
use windows_core::HSTRING;

use crate::{
    cmd::{self, Cmd},
    config::local_dir,
    gpu::Gpu,
    render::{Frame, mpv, shader::Program},
    source::{Item, Media},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Size {
    Small,
    /// Behind the glass theme and in the picker.
    Big,
    /// For the lock screen.
    Full,
}

impl Size {
    fn about(self) -> (&'static str, (u32, u32)) {
        match self {
            Size::Small => ("", (480, 270)),
            Size::Big => ("-big", (1280, 720)),
            Size::Full => ("-full", (2560, 1440)),
        }
    }
}

pub struct Missing {
    path: PathBuf,
    item: Item,
    size: (u32, u32),
}

static BUSY: AtomicBool = AtomicBool::new(false);

pub fn dir() -> PathBuf {
    local_dir().join("thumbs")
}

/// File name of a finished thumbnail. Otherwise queues it in `missing`.
pub fn lookup(source: &str, item: &Item, size: Size, missing: &mut Vec<Missing>) -> Option<String> {
    let mut h = DefaultHasher::new();
    source.hash(&mut h);
    if let Media::Shader(code) = &item.media {
        code.hash(&mut h);
    }
    let name = format!("{:016x}{}.jpg", h.finish(), size.about().0);
    let path = dir().join(&name);
    match std::fs::metadata(&path) {
        // An empty file marks something that has no preview.
        Ok(m) => (m.len() > 0).then_some(name),
        Err(_) => {
            missing.push(Missing { path, item: item.clone(), size: size.about().1 });
            None
        }
    }
}

pub fn generate(missing: Vec<Missing>) {
    if missing.is_empty() || BUSY.swap(true, SeqCst) {
        return;
    }
    crate::load::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let _ = std::fs::create_dir_all(dir());
        let mut gpu = None;
        for Missing { path, item, size } in missing {
            let made = make(&item, &mut gpu, size)
                .and_then(|i| Ok(i.resize_to_fill(size.0, size.1, FilterType::Triangle).into_rgb8().save(&path)?));
            if let Err(e) = made {
                log::info!("no preview for {}: {e:#}", item.title);
                let _ = std::fs::write(&path, "");
            }
        }
        BUSY.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

fn make(item: &Item, gpu: &mut Option<Gpu>, (w, h): (u32, u32)) -> Result<DynamicImage> {
    if let Some(p) = &item.preview {
        return open(p);
    }
    match &item.media {
        Media::Shader(code) => {
            if gpu.is_none() {
                *gpu = Some(Gpu::new()?);
            }
            Ok(snapshot(gpu.as_ref().unwrap(), code, w, h)?.into())
        }
        Media::Image(p) | Media::Gif(p) | Media::Scene { picture: p, .. } => open(p),
        Media::Video(p) => shell_thumbnail(p, (w, h)).or_else(|_| mpv::still(p)),
        Media::Page { .. } | Media::Url(_) => bail!("web pages have none"),
    }
}

fn open(path: &Path) -> Result<DynamicImage> {
    Ok(image::ImageReader::open(path)?.with_guessed_format()?.decode()?)
}

/// One frame of a shader, with made-up music for those that listen.
pub fn snapshot(gpu: &Gpu, code: &str, w: u32, h: u32) -> Result<RgbaImage> {
    let program = Program::new(gpu, code)?;
    let audio = std::array::from_fn(|i| {
        let x = i as f32 / 63.0;
        (0.85 - 0.6 * x) * (0.65 + 0.35 * (x * 31.0).sin() * (x * 12.0).cos())
    });
    let frame = Frame { time: 12.0, fps: 30, cursor: None, drift: [0.0; 2], taps: &[], audio: &audio };
    let centre = [w as f32 / 2.0, h as f32 / 2.0];
    gpu.offscreen(w, h, |t| program.draw(gpu, t, (w, h), (0.033, 360), centre, &frame))
}

/// The same video preview Explorer shows.
fn shell_thumbnail(path: &Path, (w, h): (u32, u32)) -> Result<DynamicImage> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let size = SIZE { cx: w as i32, cy: h as i32 };
        let bitmap = item.GetImage(size, SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY)?;
        let mut info = BITMAP::default();
        GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as _));
        let (w, h) = (info.bmWidth, info.bmHeight.abs());
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let rows = GetDIBits(dc, bitmap, 0, h as u32, Some(px.as_mut_ptr() as _), &mut header, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let _ = DeleteObject(bitmap.into());
        if rows != h {
            bail!("could not read the thumbnail");
        }
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        Ok(RgbaImage::from_raw(w as u32, h as u32, px).context("thumbnail size")?.into())
    }
}
