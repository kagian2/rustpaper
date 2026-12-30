//! Mouse pointers in our own colors, and a ring where one clicks.
//!
//! Windows keeps its own pointers in the registry, which is never touched:
//! ours only take their place until they are put back or the user signs out.

use std::{
    f32::consts::TAU,
    path::{Path, PathBuf},
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::Direct2D::Common::D2D1_COLOR_F,
    System::Registry::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, w};

use crate::{
    colors::Rgb,
    config, float,
    geom::Rect,
    paint::{self, Layer, WHITE, faded, rect},
    platform, theme,
};

/// Id, fill at the top and at the bottom, and the line around it.
pub const PACKS: [(&str, Rgb, Rgb, Rgb); 8] = [
    ("ink", [24, 24, 28], [24, 24, 28], [255, 255, 255]),
    ("paper", [255, 255, 255], [236, 236, 240], [20, 20, 24]),
    ("azure", [120, 205, 255], [38, 118, 246], [255, 255, 255]),
    ("sakura", [255, 196, 218], [240, 104, 158], [255, 255, 255]),
    ("matrix", [150, 255, 170], [16, 176, 74], [4, 26, 12]),
    ("ember", [255, 206, 96], [240, 82, 44], [40, 10, 6]),
    ("violet", [212, 188, 255], [128, 82, 240], [255, 255, 255]),
    ("mint", [196, 255, 236], [30, 190, 160], [6, 40, 36]),
];

static PACK: Mutex<Option<String>> = Mutex::new(None);
static RIPPLES: AtomicBool = AtomicBool::new(false);
static WATCHER: AtomicU32 = AtomicU32::new(0);

/// Tells that ours are in place, also after a crash.
fn mark() -> PathBuf {
    config::local_dir().join("cursors.on")
}

pub fn configure(c: &config::Cursors) {
    let pack = PACKS.iter().any(|p| p.0 == c.pack).then(|| c.pack.clone());
    let mut now = PACK.lock().unwrap();
    if *now != pack {
        *now = pack.clone();
        std::thread::spawn(move || {
            // One after the other, and only what is still wanted.
            static TURN: Mutex<()> = Mutex::new(());
            let _turn = TURN.lock().unwrap();
            if *PACK.lock().unwrap() != pack {
                return;
            }
            match pack {
                Some(p) => {
                    if let Err(e) = wear(&p) {
                        log::warn!("pointers: {e:#}");
                        restore();
                    }
                }
                None => restore(),
            }
        });
    } else if pack.is_none() && mark().exists() {
        // From a time that ended badly.
        restore();
    }
    drop(now);
    RIPPLES.store(c.ripples, SeqCst);
    if c.ripples {
        static START: Once = Once::new();
        START.call_once(|| {
            platform::keep("click rings", ripples, || {});
        });
        let _ = unsafe { PostThreadMessageW(WATCHER.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// Windows' own again.
pub fn restore() {
    if mark().exists() {
        unsafe {
            let _ = SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        let _ = std::fs::remove_file(mark());
    }
}

type P = (f32, f32);

/// What a pointer is made of, in a square of 32.
enum Part {
    /// From here to there, this thick.
    Bar(P, P, f32),
    /// Corners in order, softened by this much.
    Shape(&'static [P], f32),
    /// Middle, radius, thickness, and from where to where it goes in turns.
    Ring(P, f32, f32, (f32, f32)),
}

use Part::*;

const ARROW: &[P] = &[(3.2, 3.2), (3.2, 20.6), (8.6, 16.0), (16.0, 15.6)];

impl Part {
    /// How far a point is outside of it; less than 0 is inside.
    fn far(&self, (x, y): P) -> f32 {
        match self {
            Bar(a, b, r) => {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let long = dx * dx + dy * dy;
                let t = if long == 0.0 { 0.0 } else { (((x - a.0) * dx + (y - a.1) * dy) / long).clamp(0.0, 1.0) };
                (x - a.0 - dx * t).hypot(y - a.1 - dy * t) - r
            }
            Shape(all, soft) => {
                let (mut least, mut inside) = (f32::MAX, false);
                for i in 0..all.len() {
                    let (a, b) = (all[i], all[(i + 1) % all.len()]);
                    least = least.min(Bar(a, b, 0.0).far((x, y)));
                    if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                        inside = !inside;
                    }
                }
                if inside { -least - soft } else { least - soft }
            }
            Ring(m, r, thick, (from, long)) => {
                let (dx, dy) = (x - m.0, y - m.1);
                let turn = (dx.atan2(-dy) / TAU - from).rem_euclid(1.0);
                if turn <= *long {
                    return (dx.hypot(dy) - r).abs() - thick;
                }
                let end = |t: f32| (m.0 + (t * TAU).sin() * r, m.1 - (t * TAU).cos() * r);
                let near = |p: P| (x - p.0).hypot(y - p.1);
                near(end(*from)).min(near(end(from + long))) - thick
            }
        }
    }
}

/// Two arrow heads and a line between them, `(dx, dy)` being the way.
fn both_ways(d: P) -> Vec<Part> {
    let m = (16.0, 16.0);
    let far = 9.5;
    let mut all = vec![Bar((m.0 - d.0 * far, m.1 - d.1 * far), (m.0 + d.0 * far, m.1 + d.1 * far), 1.3)];
    for way in [-1.0, 1.0] {
        let tip = (m.0 + d.0 * far * way, m.1 + d.1 * far * way);
        for side in [-1.0, 1.0] {
            let back = (tip.0 - (d.0 * way + d.1 * side) * 3.6, tip.1 - (d.1 * way - d.0 * side) * 3.6);
            all.push(Bar(tip, back, 1.3));
        }
    }
    all
}

/// Windows' number for it, its parts, and the point that clicks. A second
/// list, if any, turns: that many pictures of it.
fn all() -> Vec<(u32, Vec<Part>, P, Option<(P, f32)>)> {
    const S: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let arrow = || Shape(ARROW, 0.9);
    let mut cross = both_ways((1.0, 0.0));
    cross.extend(both_ways((0.0, 1.0)));
    let hand = vec![
        Bar((12.0, 6.0), (12.0, 18.0), 1.9), Bar((15.8, 13.2), (15.8, 18.0), 1.8), Bar((19.3, 14.0), (19.3, 18.5), 1.7), Bar((22.5, 15.4), (22.5, 19.5), 1.6),
        Bar((6.6, 16.4), (11.0, 21.5), 1.8), Shape(&[(12.0, 17.0), (22.4, 17.5), (22.4, 22.0), (20.6, 26.6), (13.4, 26.6), (10.0, 21.5)], 1.6),
    ];
    let middle = (16.0, 16.0);
    vec![
        (32512, vec![arrow()], (2.5, 2.5), None),
        (32513, vec![Bar((16.0, 7.0), (16.0, 25.0), 0.9), Bar((13.0, 6.0), (19.0, 6.0), 0.9), Bar((13.0, 26.0), (19.0, 26.0), 0.9)], middle, None),
        (32514, vec![], middle, Some((middle, 8.0))),
        (32515, vec![Bar((16.0, 6.0), (16.0, 26.0), 0.8), Bar((6.0, 16.0), (26.0, 16.0), 0.8)], middle, None),
        (32642, both_ways((S, S)), middle, None),
        (32643, both_ways((S, -S)), middle, None),
        (32644, both_ways((1.0, 0.0)), middle, None),
        (32645, both_ways((0.0, 1.0)), middle, None),
        (32646, cross, middle, None),
        (32648, vec![Ring(middle, 8.0, 1.4, (0.0, 1.0)), Bar((10.4, 10.4), (21.6, 21.6), 1.4)], middle, None),
        (32649, hand, (12.0, 5.0), None),
        (32650, vec![arrow()], (2.5, 2.5), Some(((22.0, 21.0), 5.0))),
    ]
}

/// One picture as BGRA, not multiplied, top row first.
fn picture(parts: &[Part], size: usize, pack: &(&str, Rgb, Rgb, Rgb)) -> Vec<u8> {
    let k = 32.0 / size as f32;
    // The line around it is as thick as a pixel and a half at the least.
    let line = 1.2f32.max(1.4 * k);
    let far = |p: P| parts.iter().map(|q| q.far(p)).fold(f32::MAX, f32::min);
    let cover = |d: f32| (0.5 - d / k).clamp(0.0, 1.0);
    let mut px = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let p = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
            let d = far(p);
            let (fill, all) = (cover(d), cover(d - line));
            let shade = 0.3 * (1.0 - (far((p.0 - 0.6, p.1 - 1.2)) - line) / 2.6).clamp(0.0, 1.0);
            let t = ((p.1 - 4.0) / 22.0).clamp(0.0, 1.0);
            let alpha = all + shade * (1.0 - all);
            for i in [2, 1, 0] {
                let inner = pack.1[i] as f32 * (1.0 - t) + pack.2[i] as f32 * t;
                let c = inner * fill + pack.3[i] as f32 * (1.0 - fill);
                px.push(if alpha > 0.0 { (c * all / alpha).round() as u8 } else { 0 });
            }
            px.push((alpha * 255.0).round() as u8);
        }
    }
    px
}

/// The file format of Windows' pointers.
fn cur(px: &[u8], size: usize, hot: (u16, u16)) -> Vec<u8> {
    let mask = size.div_ceil(32) * 4 * size;
    let mut f = Vec::new();
    let word = |f: &mut Vec<u8>, v: u16| f.extend(v.to_le_bytes());
    let long = |f: &mut Vec<u8>, v: u32| f.extend(v.to_le_bytes());
    [0, 2, 1].into_iter().for_each(|v| word(&mut f, v));
    f.extend([size as u8, size as u8, 0, 0]);
    word(&mut f, hot.0);
    word(&mut f, hot.1);
    long(&mut f, (40 + px.len() + mask) as u32);
    long(&mut f, 22);
    long(&mut f, 40);
    long(&mut f, size as u32);
    long(&mut f, 2 * size as u32);
    word(&mut f, 1);
    word(&mut f, 32);
    long(&mut f, 0);
    long(&mut f, px.len() as u32);
    [0; 4].into_iter().for_each(|v| long(&mut f, v));
    // The bottom row comes first.
    px.chunks(size * 4).rev().for_each(|row| f.extend(row));
    f.resize(f.len() + mask, 0);
    f
}

/// Several of them one after the other, each for this many 60ths of a second.
fn ani(all: &[Vec<u8>], each: u32) -> Vec<u8> {
    let chunk = |name: &[u8; 4], data: &[u8]| {
        let mut c = name.to_vec();
        c.extend((data.len() as u32).to_le_bytes());
        c.extend(data);
        if data.len() % 2 == 1 {
            c.push(0);
        }
        c
    };
    let n = all.len() as u32;
    let head: Vec<u8> = [36, n, n, 0, 0, 0, 0, each, 1].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
    let mut list = b"fram".to_vec();
    all.iter().for_each(|f| list.extend(chunk(b"icon", f)));
    let mut body = b"ACON".to_vec();
    body.extend(chunk(b"anih", &head));
    body.extend(chunk(b"LIST", &list));
    chunk(b"RIFF", &body)
}

const FRAMES: usize = 24;

fn files(pack: &(&str, Rgb, Rgb, Rgb), size: usize, to: &Path) -> Result<Vec<(u32, PathBuf)>> {
    std::fs::create_dir_all(to)?;
    let mut done = Vec::new();
    for (id, mut parts, hot, turns) in all() {
        let hot = [hot.0, hot.1].map(|v| (v * size as f32 / 32.0) as u16);
        let (file, data) = match turns {
            None => (to.join(format!("{id}.cur")), cur(&picture(&parts, size, pack), size, (hot[0], hot[1]))),
            Some((m, r)) => {
                let frames: Vec<_> = (0..FRAMES).map(|i| {
                    parts.push(Ring(m, r, r * 0.2, (i as f32 / FRAMES as f32, 0.7)));
                    let px = picture(&parts, size, pack);
                    parts.pop();
                    cur(&px, size, (hot[0], hot[1]))
                }).collect();
                (to.join(format!("{id}.ani")), ani(&frames, 2))
            }
        };
        std::fs::write(&file, data)?;
        done.push((id, file));
    }
    Ok(done)
}

/// As large as the user has them.
fn size() -> usize {
    let (mut v, mut n) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, w!(r"Control Panel\Cursors"), w!("CursorBaseSize"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) };
    let base = if r.is_ok() && v >= 32 { v as f32 } else { 32.0 };
    let normal = unsafe { GetSystemMetrics(SM_CXCURSOR) } as f32;
    ((base * normal / 32.0) as usize).clamp(32, 192)
}

fn wear(id: &str) -> Result<()> {
    let began = Instant::now();
    let Some(pack) = PACKS.iter().find(|p| p.0 == id) else { return Ok(()) };
    let size = size();
    let files = files(pack, size, &config::local_dir().join("cursors"))?;
    let mut all = Vec::new();
    for (id, file) in files {
        let h = unsafe { LoadImageW(None, &HSTRING::from(file.as_path()), IMAGE_CURSOR, size as i32, size as i32, LR_LOADFROMFILE)? };
        all.push((id, HCURSOR(h.0)));
    }
    std::fs::write(mark(), "")?;
    let mut ok = 0;
    for (id, h) in &all {
        // It takes the pointer and keeps it.
        ok += unsafe { SetSystemCursor(*h, SYSTEM_CURSOR_ID(*id)) }.is_ok() as usize;
    }
    ensure!(ok == all.len(), "Windows took {ok} of {}", all.len());
    log::info!("pointers: {id}, {size} pixels, in {:?}", began.elapsed());
    Ok(())
}

/// The color of a click: the one of the pack, or of the theme.
fn color() -> D2D1_COLOR_F {
    let pack = PACK.lock().unwrap().clone();
    match pack.and_then(|p| PACKS.iter().find(|x| x.0 == p)).filter(|p| !["ink", "paper"].contains(&p.0)) {
        Some(p) => {
            let [r, g, b] = p.2.map(|v| v as f32 / 255.0);
            D2D1_COLOR_F { r, g, b, a: 1.0 }
        }
        None => theme::skin(crate::start::SHEET).accent,
    }
}

const SIDE: f32 = 96.0;
const LONG: f32 = 0.38;

fn ring(c: &paint::Canvas, t: f32, small: bool, ink: D2D1_COLOR_F) -> Result<()> {
    let m = SIDE / 2.0;
    let out = 1.0 - (1.0 - t).powi(3);
    let r = 6.0 + out * if small { 22.0 } else { 34.0 };
    let gone = (1.0 - t).powf(1.4);
    let disc = |r: f32| rect(m - r, m - r, 2.0 * r, 2.0 * r);
    c.pill(disc(r), r, faded(ink, 0.2 * gone))?;
    // Light under it, so it is seen on its own color too.
    c.outline(disc(r + 1.0), r + 1.0, 1.0, faded(WHITE, 0.35 * gone))?;
    c.outline(disc(r), r, 1.0 + 2.0 * gone, faded(ink, 0.95 * gone))
}

/// Looks at the buttons instead of listening to every move of the mouse, of
/// which gaming mice make thousands a second.
fn ripples() -> Result<()> {
    WATCHER.store(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }, SeqCst);
    let hwnd = float::window(w!("RustPaper click"), true)?;
    let mut device = None;
    let mut layer: Option<(Layer, i32)> = None;
    let mut was = [false; 2];
    // When it was pressed, and with which button.
    let mut now: Option<(Instant, bool)> = None;
    let (mut looked, mut game) = (Instant::now() - Duration::from_secs(9), false);
    let mut ink = WHITE;
    loop {
        float::touches();
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            let all: Vec<Rect> = platform::monitors().iter().map(|m| m.rect).collect();
            game = platform::fullscreen_app(&all);
        }
        if !RIPPLES.load(SeqCst) || game || crate::ui::away() {
            float::show(hwnd, false);
            (now, layer) = (None, None);
            platform::rest(if RIPPLES.load(SeqCst) { 1000 } else { u32::MAX });
            continue;
        }
        let down = [VK_LBUTTON, VK_RBUTTON].map(float::held);
        let hit = (0..2).find(|i| down[*i] && !was[*i]);
        was = down;
        if let (Some(b), Some(p)) = (hit, platform::cursor()) {
            let k = float::monitor(p).1;
            let side = (SIDE * k) as i32;
            if layer.as_ref().is_none_or(|l| l.1 != side || l.0.canvas.lost()) {
                // A window has only one at a time.
                drop(layer.take());
                unsafe { SetWindowPos(hwnd, None, 0, 0, side, side, SWP_NOACTIVATE | SWP_NOZORDER)? };
                layer = Some((Layer::new(paint::warm(&mut device)?, hwnd, (side as u32, side as u32), k)?, side));
            }
            ink = color();
            unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), p.0 - side / 2, p.1 - side / 2, side, side, SWP_NOACTIVATE | SWP_NOREDRAW)? };
            if let Some((l, _)) = &layer {
                l.pose(1.0, 0.0, 1.0)?;
                l.canvas.frame(|| ring(&l.canvas, 0.0, b == 1, ink))?;
            }
            float::show(hwnd, true);
            now = Some((Instant::now(), b == 1));
        }
        match (&now, &layer) {
            (Some((since, small)), Some((l, _))) => {
                let t = since.elapsed().as_secs_f32() / LONG;
                if t < 1.0 {
                    l.canvas.frame(|| ring(&l.canvas, t, *small, ink))?;
                } else {
                    float::show(hwnd, false);
                    now = None;
                }
            }
            _ => platform::rest(12),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_reads_our_files() {
        let dir = std::env::temp_dir().join(format!("rp_cursors_{}", std::process::id()));
        for size in [32, 48] {
            for (id, file) in files(&PACKS[2], size, &dir).unwrap() {
                let h = unsafe { LoadImageW(None, &HSTRING::from(file.as_path()), IMAGE_CURSOR, size as i32, size as i32, LR_LOADFROMFILE) }.unwrap();
                let mut info = ICONINFO::default();
                unsafe {
                    GetIconInfo(HICON(h.0), &mut info).unwrap();
                    let _ = DestroyCursor(HCURSOR(h.0));
                }
                assert!((info.xHotspot as usize) < size && !info.fIcon.as_bool(), "{id}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_point_that_clicks_is_on_the_pointer() {
        for (id, parts, hot, turns) in all() {
            if turns.is_none() {
                let d = parts.iter().map(|p| p.far(hot)).fold(f32::MAX, f32::min);
                assert!(d < 1.2, "{id}: {d}");
            }
        }
    }

    #[test]
    #[ignore]
    fn picture_of_the_pointers() {
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let one = 72;
        let mut sheet = image::RgbaImage::from_fn(12 * 80, 8 * 80, |x, _| if x / 80 % 2 == 0 { image::Rgba([40, 44, 60, 255]) } else { image::Rgba([210, 214, 224, 255]) });
        for (y, p) in PACKS.iter().enumerate() {
            for (x, (_, mut parts, _, turns)) in all().into_iter().enumerate() {
                if let Some((m, r)) = turns {
                    parts.push(Ring(m, r, r * 0.2, (0.1, 0.7)));
                }
                let mut px = picture(&parts, one, p);
                px.as_chunks_mut::<4>().0.iter_mut().for_each(|c| c.swap(0, 2));
                let i = image::RgbaImage::from_raw(one as u32, one as u32, px).unwrap();
                image::imageops::overlay(&mut sheet, &i, x as i64 * 80 + 4, y as i64 * 80 + 4);
            }
        }
        sheet.save(dir.join("pointers.png")).unwrap();
        for p in &PACKS {
            for (name, n) in [("arrow", 0), ("hand", 10)] {
                let mut px = picture(&all()[n].1, 256, p);
                px.as_chunks_mut::<4>().0.iter_mut().for_each(|c| c.swap(0, 2));
                image::RgbaImage::from_raw(256, 256, px).unwrap().save(dir.join(format!("pointer_{}_{name}.png", p.0))).unwrap();
            }
        }
    }
}
