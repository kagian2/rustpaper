//! A ring of programs and useful things around the mouse. Hold the shortcut, flick towards one
//! and let go. A short press leaves it open, and a click chooses.

use std::{
    f32::consts::{PI, TAU},
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::ID2D1Bitmap, Direct3D11::ID3D11Device},
    System::{Com::*, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{
    board, config, deeds, float, icons, plugins,
    icons::Icon,
    island::Spring,
    keys,
    pack, paint::{self, Align, Canvas, Layer, faded, rect},
    platform, start, tap, theme,
};

/// The window, and where the icons are in it.
const SIDE: f32 = 400.0;
const FAR: f32 = 134.0;
const ICON: f32 = 48.0;
const ROUND: f32 = 184.0;
/// Closer to the middle than this is none of them.
const DEAD: f32 = 36.0;
pub const MOST: usize = 12;
/// Without a choice: this many programs, and these.
const FIRST: usize = 5;
const USEFUL: [&str; 5] = ["do:shot", "do:play", "do:mic", "do:clips", "do:windows"];
/// A shorter press leaves it open.
const TAP: Duration = Duration::from_millis(220);

#[derive(Clone, Default, PartialEq)]
struct Wish {
    apps: Vec<String>,
    /// Those of the dock, for when nothing was chosen.
    others: Vec<String>,
    key: String,
    size: u32,
}

static WISH: Mutex<Wish> = Mutex::new(Wish { apps: Vec::new(), others: Vec::new(), key: String::new(), size: 100 });
/// What is on it now, with their names, for the settings.
static SHOWN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static THREAD: AtomicU32 = AtomicU32::new(0);
static ASKED: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);

/// Where games are bought is no place one needs that quickly.
fn is_shop(id: &str) -> bool {
    let id = id.to_lowercase();
    ["epicgameslauncher", "microsoft.gamingapp", "xboxapp"].iter().any(|s| id.contains(s))
}

fn mix(programs: &[String]) -> Vec<String> {
    let programs = programs.iter().filter(|p| !is_shop(p)).take(FIRST).cloned();
    programs.chain(USEFUL.map(String::from)).collect()
}

pub fn shown() -> Vec<(String, String)> {
    SHOWN.lock().unwrap().clone()
}

/// Without anything chosen it takes some of `others` and useful things.
pub fn configure(c: &config::Wheel, others: &[String], key: &str) {
    let new = Wish { apps: c.apps.iter().take(MOST).cloned().collect(), others: others.to_vec(), key: key.into(), size: c.size.clamp(70, 160) };
    // Without a key nobody can open it, and it costs nothing.
    ON.store(!key.is_empty(), SeqCst);
    let changed = std::mem::replace(&mut *WISH.lock().unwrap(), new.clone()) != new;
    if changed {
        if THREAD.load(SeqCst) != 0 {
            wake();
        } else if ON.load(SeqCst) {
            // Read it now, so the first time is as quick as the others.
            begin();
        }
    }
}

fn begin() {
    static START: Once = Once::new();
    START.call_once(|| {
        platform::keep("app wheel", run, || {});
    });
}

pub fn open() {
    ASKED.store(true, SeqCst);
    // Alt alone would go to the menu of the window in use.
    tap::nothing();
    begin();
    wake();
}

/// Read names and icons again, if there are new ones.
pub fn fresh() {
    wake();
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

struct App {
    id: String,
    name: String,
    icon: Option<Icon>,
    sign: Option<char>,
}

/// Which one is in the direction of (x, y) from the middle. The first is on top.
fn at(x: f32, y: f32, n: usize) -> Option<usize> {
    if n == 0 || x.hypot(y) < DEAD {
        return None;
    }
    let turn = (x.atan2(-y) + TAU) % TAU;
    Some((turn / TAU * n as f32).round() as usize % n)
}

fn place(i: usize, n: usize) -> (f32, f32) {
    let a = i as f32 / n.max(1) as f32 * TAU - PI / 2.0;
    (SIDE / 2.0 + a.cos() * FAR, SIDE / 2.0 + a.sin() * FAR)
}

fn draw(c: &Canvas, apps: &[App], icons: &[Option<ID2D1Bitmap>], grow: &[Spring], over: Option<usize>, to: (f32, f32)) -> Result<()> {
    let skin = theme::skin(start::SHEET);
    let middle = SIDE / 2.0;
    let disc = |r: f32| rect(middle - r, middle - r, 2.0 * r, 2.0 * r);
    c.pill(disc(ROUND), ROUND, faded(skin.base, skin.pill(0.94)))?;
    c.outline(disc(ROUND - 0.5), ROUND - 0.5, 1.0, skin.mark(0.1))?;
    // Many of them are a little smaller.
    let tight = (9.6 / apps.len().max(1) as f32).clamp(0.82, 1.0);
    for (i, a) in apps.iter().enumerate() {
        let ((x, y), g) = (place(i, apps.len()), grow[i].at);
        if g > 0.01 {
            let r = (34.0 + 6.0 * g) * tight;
            c.pill(rect(x - r, y - r, 2.0 * r, 2.0 * r), 22.0 * tight, faded(skin.accent, 0.3 * g))?;
        }
        let s = ICON * tight * (1.0 + 0.16 * g);
        let r = rect(x - s / 2.0, y - s / 2.0, s, s);
        match (&icons[i], a.sign) {
            (Some(b), _) => c.show(b, r, 1.0),
            (None, Some(sign)) => {
                c.pill(r, s / 2.0, skin.mark(0.09 + 0.05 * g))?;
                c.glyph(sign, 20.0 * s / ICON, r, skin.text)?;
            }
            (None, None) => {
                c.pill(r, s * 0.24, skin.mark(0.1))?;
                let first = a.name.chars().next().unwrap_or('?').to_string();
                c.line(&first, 18.0, 600, Align::Center, r, skin.text)?;
            }
        }
    }
    c.pill(disc(DEAD + 14.0), DEAD + 14.0, skin.mark(0.05))?;
    let far = to.0.hypot(to.1);
    if far > 1.0 {
        // Which way the hand goes.
        let k = far.min(DEAD + 6.0) / far;
        c.pill(rect(middle + to.0 * k - 4.0, middle + to.1 * k - 4.0, 8.0, 8.0), 4.0, if over.is_some() { skin.accent } else { skin.mark(0.4) })?;
    }
    if apps.is_empty() {
        c.line("Choose apps in the settings", 12.0, 400, Align::Center, rect(middle - 100.0, middle - 60.0, 200.0, 20.0), skin.ink(0.7))?;
    }
    if let Some(a) = over.and_then(|i| apps.get(i)) {
        let wide = (c.line_width(&a.name, 13.0, 600)? + 28.0).min(180.0);
        let r = rect(middle - wide / 2.0, middle - 14.0, wide, 28.0);
        c.pill(r, 14.0, skin.raised)?;
        c.line(&a.name, 13.0, 600, Align::Center, rect(r.left + 10.0, r.top, wide - 20.0, 28.0), skin.text)?;
    }
    Ok(())
}

/// The site of an address on the web.
fn address(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("https://").or_else(|| id.strip_prefix("http://"))?;
    rest.split('/').next().map(|h| h.trim_start_matches("www."))
}

/// What a program is called; `all` are the known ones.
pub fn name(id: &str, all: &[(String, String)]) -> String {
    let known = all.iter().find(|a| a.1 == id).map(|a| a.0.clone());
    if let Some(site) = address(id) {
        return site.into();
    }
    known.unwrap_or_else(|| id.trim_end_matches(['\\', '/']).rsplit(['\\', '/', '!']).next().unwrap_or(id).trim_end_matches(".exe").trim_end_matches(".lnk").into())
}

/// Do what stands for this.
pub fn choose(id: &str) {
    if id.starts_with(deeds::MARK) {
        deeds::run(id);
    } else if id.starts_with(plugins::MARK) {
        plugins::act(id);
    } else if id.starts_with(board::MARK) {
        board::play(id);
    } else {
        icons::launch(id);
    }
}

/// Names and icons take a while, so they are read before anybody asks.
fn reader(asked: Receiver<(Vec<String>, Vec<String>)>, news: Sender<Vec<App>>) {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    while let Ok(ids) = asked.recv() {
        let (ids, others) = asked.try_iter().last().unwrap_or(ids);
        let all = icons::programs().unwrap_or_default();
        let ids = if ids.is_empty() { mix(&if others.is_empty() { start::first(&all) } else { others }) } else { ids };
        let name = |id: &str| name(id, &all);
        let apps: Vec<App> = ids
            .iter()
            .map(|id| match deeds::find(id) {
                Some(d) => App { id: id.clone(), name: d.name.into(), icon: None, sign: Some(d.sign) },
                None if id.starts_with(plugins::MARK) => {
                    let name = plugins::actions().into_iter().find(|a| a.0 == *id).map_or("Gone".into(), |a| a.1);
                    App { id: id.clone(), name, icon: None, sign: Some('\u{E74C}') }
                }
                None if id.starts_with(board::MARK) => App { id: id.clone(), name: id[board::MARK.len()..].into(), icon: None, sign: Some('\u{E767}') },
                None if address(id).is_some() => App { id: id.clone(), name: name(id), icon: None, sign: Some('\u{E774}') },
                None => App { id: id.clone(), name: name(id), icon: icons::load(id, 128).ok(), sign: None },
            })
            .collect();
        *SHOWN.lock().unwrap() = apps.iter().map(|a| (a.id.clone(), a.name.clone())).collect();
        if news.send(apps).is_err() {
            return;
        }
        wake();
    }
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper app wheel"), false)?;
    let (ask, asked) = channel();
    let (send, news) = channel();
    crate::load::spawn(move || reader(asked, send));
    let (mut apps, mut read): (Vec<App>, Option<(Vec<String>, Vec<String>, u32)>) = (Vec::new(), None);
    let mut device = None;
    loop {
        let wish = WISH.lock().unwrap().clone();
        let want = (wish.apps.clone(), wish.others.clone(), pack::turn());
        if read.as_ref() != Some(&want) {
            let _ = ask.send((want.0.clone(), want.1.clone()));
            read = Some(want);
        }
        if let Some(new) = news.try_iter().last() {
            apps = new;
        }
        if ASKED.swap(false, SeqCst) && ON.load(SeqCst) {
            // The very first time it is still reading.
            if apps.is_empty() {
                apps = news.recv_timeout(Duration::from_secs(3)).unwrap_or_default();
            }
            match session(hwnd, &mut apps, &wish, &mut device) {
                Ok(Some(i)) => choose(&apps[i].id),
                Ok(None) => {}
                Err(e) => log::warn!("app wheel: {e:#}"),
            }
            float::show(hwnd, false);
            float::touches();
            continue;
        }
        platform::rest(u32::MAX);
        float::touches();
    }
}

/// Until something is chosen, or nothing.
fn session(hwnd: HWND, apps: &mut [App], wish: &Wish, device: &mut Option<ID3D11Device>) -> Result<Option<usize>> {
    let began = Instant::now();
    let Some(mouse) = platform::cursor() else { return Ok(None) };
    for a in apps.iter_mut() {
        a.sign = deeds::find(&a.id).map(deeds::sign).or(a.sign);
    }
    let apps = &*apps;
    let (m, k) = float::monitor(mouse);
    let k = k * wish.size as f32 / 100.0;
    let side = (SIDE * k).round() as i32;
    let edge = ((ROUND + 6.0) * k) as i32;
    // All of it is on the screen, also with the mouse in a corner.
    let middle = (mouse.0.clamp(m.l + edge, (m.r - edge).max(m.l + edge)), mouse.1.clamp(m.t + edge, (m.b - edge).max(m.t + edge)));
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), middle.0 - side / 2, middle.1 - side / 2, side, side, SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::warm(device)?, hwnd, (side as u32, side as u32), k)?;
    let icons: Vec<_> = apps.iter().map(|a| a.icon.as_ref().and_then(|i| layer.canvas.bitmap(&i.px, i.w, i.h).ok())).collect();
    let mut grow = vec![Spring::new(0.0); apps.len()];
    // A flick starts where the mouse is, not where the ring had to go.
    let mut from = mouse;
    let mut over = None;
    let mut to = (0.0, 0.0);
    layer.pose(0.86, 0.0, 0.0)?;
    layer.canvas.frame(|| draw(&layer.canvas, apps, &icons, &grow, over, to))?;
    float::show(hwnd, true);
    let mut seen = Spring { to: 1.0, ..Spring::new(0.0) };
    log::debug!("app wheel: there after {:?}", began.elapsed());
    let vk = keys::parse(&wish.key).map(|k| VIRTUAL_KEY(k.1 as u16));
    // Opened by a command there is no key to let go of.
    let mut holding = vk.is_some_and(float::held);
    let mut was_down = float::held(VK_LBUTTON);
    let mut last = Instant::now();
    let chosen = loop {
        for _ in float::touches() {}
        let now = Instant::now();
        let step = now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.05);
        if let Some(p) = platform::cursor() {
            to = ((p.0 - from.0) as f32 / k, (p.1 - from.1) as f32 / k);
        }
        over = at(to.0, to.1, apps.len());
        if holding && !vk.is_some_and(float::held) {
            if began.elapsed() >= TAP || over.is_some() {
                break over;
            }
            // Now one points at them.
            (holding, from) = (false, middle);
        }
        let down = float::held(VK_LBUTTON);
        if down && !was_down {
            break over.filter(|_| to.0.hypot(to.1) < SIDE);
        }
        was_down = down;
        if float::held(VK_ESCAPE) || ASKED.swap(false, SeqCst) || crate::ui::away() || began.elapsed() > Duration::from_secs(30) {
            break None;
        }
        for (i, g) in grow.iter_mut().enumerate() {
            g.to = (over == Some(i)) as u8 as f32;
            g.step(step);
        }
        seen.step(step);
        layer.pose(0.86 + 0.14 * seen.at, 0.0, seen.at * 1.6)?;
        layer.canvas.frame(|| draw(&layer.canvas, apps, &icons, &grow, over, to))?;
    };
    seen.to = 0.0;
    let end = Instant::now();
    while seen.at > 0.05 && end.elapsed() < Duration::from_millis(140) {
        seen.step(0.012);
        layer.pose(0.9 + 0.1 * seen.at, 0.0, seen.at)?;
        std::thread::sleep(Duration::from_millis(6));
    }
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flick_chooses_what_it_points_at() {
        for n in 1..=MOST {
            for i in 0..n {
                let (x, y) = place(i, n);
                assert_eq!(at(x - SIDE / 2.0, y - SIDE / 2.0, n), Some(i), "{i} of {n}");
            }
        }
        assert_eq!((at(0.0, 10.0, 8), at(100.0, 0.0, 0)), (None, None));
        assert_eq!(at(-3.0, -100.0, 8), Some(0), "a little left of the top is still the top");
    }

    #[test]
    fn the_first_mix_has_no_shops() {
        let ids = ["a", r"C:\x\EpicGamesLauncher.exe", "shell:AppsFolder\\Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App", "b"].map(String::from);
        let all = mix(&ids);
        assert_eq!(all[..2], ["a", "b"]);
        assert!(all.len() <= MOST && all[2..].iter().all(|d| deeds::find(d).is_some()));
        assert_eq!(address("https://www.youtube.com/feed"), Some("youtube.com"));
    }

    #[test]
    #[ignore]
    fn picture_of_the_wheel() {
        theme::wear();
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let apps: Vec<App> = {
            // Those that people know, if they are here.
            let all = icons::programs().unwrap();
            let known = ["File Explorer", "Chrome", "Discord", "Steam", "Visual Studio Code"];
            let mut some: Vec<_> = known.iter().filter_map(|k| all.iter().find(|a| a.0.contains(k)).cloned()).collect();
            some.extend(all.into_iter().step_by(7));
            some.truncate(FIRST);
            some.extend(USEFUL.map(|u| (deeds::find(u).unwrap().name.to_string(), u.to_string())));
            some
        }.into_iter().map(|(name, id)| App { icon: icons::load(&id, 128).ok().filter(|_| !id.starts_with("do:")), sign: deeds::find(&id).map(|d| d.sign), id, name }).collect();
        let c = Canvas::bare(paint::device().unwrap(), (1200, 1200), 3.0).unwrap();
        let icons: Vec<_> = apps.iter().map(|a| a.icon.as_ref().and_then(|i| c.bitmap(&i.px, i.w, i.h).ok())).collect();
        let mut grow = vec![Spring::new(0.0); apps.len()];
        grow[1] = Spring::new(1.0);
        c.frame(|| draw(&c, &apps, &icons, &grow, Some(1), (80.0, -80.0))).unwrap();
        c.snapshot().unwrap().save(dir.join("wheel.png")).unwrap();
        grow[1] = Spring::new(0.0);
        c.frame(|| draw(&c, &apps, &icons, &grow, None, (0.0, 0.0))).unwrap();
        c.snapshot().unwrap().save(dir.join("wheel_calm.png")).unwrap();
    }
}
