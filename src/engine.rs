//! The render thread: one window per monitor, each drawn only when it is due
//! and only when somebody can see it.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use windows::Win32::{
    Foundation::*,
    System::{Com::*, Threading::*},
    UI::WindowsAndMessaging::*,
};

use crate::{
    audio,
    cmd::{self, Cmd},
    config::{Adjust, Config, Theme},
    geom::{Rect, visible_fraction},
    governor::{self, PauseReason, RenderDecision, SystemState},
    gpu::Gpu,
    library,
    platform::{self, Monitor, desktop::Desktop},
    render::{self, Frame, Wallpaper, web::Browser},
    shop,
    source::{self, Media},
    thumbs, ui,
};

/// How often visibility is checked when nothing prompts it sooner.
const LOOK: Duration = Duration::from_millis(250);
/// A wallpaper hidden this long gives its video memory back.
const REST: Duration = Duration::from_secs(20);
/// Slivers smaller than this (rounded corners, a hidden taskbar's edge) do not
/// count as seeing the wallpaper.
const SLIVER: f64 = 0.004;

struct Screen {
    id: String,
    area: Rect,
    source: String,
    title: String,
    hwnd: HWND,
    wallpaper: Option<Box<dyn Wallpaper>>,
    has_sound: bool,
    error: Option<String>,
    decision: RenderDecision,
    drawn: bool,
    due: Instant,
    /// Visible playback time, and when it was last advanced.
    clock: f64,
    ticked: Instant,
    /// How fast that clock runs.
    speed: f64,
    frames: u32,
    /// Since when nobody can see it.
    hidden: Option<Instant>,
}

impl Screen {
    fn close(&mut self) {
        if self.clock > 0.0 {
            let load = self.wallpaper.as_ref().and_then(|w| w.load());
            log::debug!(
                "{}: closing {} after {} frames in {:.1}s ({:.1} fps), load and scale {load:.3?}",
                self.id, self.source, self.frames, self.clock, self.frames as f64 / self.clock
            );
        }
        self.wallpaper = None;
        self.clock = 0.0;
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }

    /// When this screen next needs the GPU, if at all.
    fn next(&self) -> Option<Instant> {
        let w = self.wallpaper.as_ref()?;
        let rendering = matches!(self.decision, RenderDecision::Render { .. });
        // A paused but visible wallpaper still needs its first frame.
        let first = !self.drawn && !hidden(self.decision);
        (first || (rendering && !(self.drawn && w.is_static()))).then_some(self.due)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.close();
    }
}

fn hidden(d: RenderDecision) -> bool {
    use PauseReason::*;
    matches!(d, RenderDecision::Pause { reason: FullscreenApp | Occluded | SessionIdle })
}

struct Engine {
    // Dropped first: wallpapers must go before the device they draw with.
    screens: Vec<Screen>,
    browser: Browser,
    gpu: Gpu,
    desktop: Option<Desktop>,
    monitors: Vec<Monitor>,
    config: Config,
    paused: bool,
    locked: bool,
    display_off: bool,
    epoch: Instant,
    rotated: Instant,
    timer: HANDLE,
    notice: String,
}

pub fn run(config: Config) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Games and apps come first on the CPU too.
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
    let timer = unsafe {
        CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?
    };
    let mut config = config;
    if library::tidy(&mut config)
        && let Err(e) = config.save()
    {
        log::error!("saving settings: {e:#}");
    }
    library::delete_old();
    if !config.wallpaper.started {
        library::starters();
    }
    let mut e = Engine {
        screens: Vec::new(),
        browser: Browser::default(),
        gpu: Gpu::new()?,
        desktop: None,
        monitors: Vec::new(),
        config,
        paused: false,
        locked: false,
        display_off: false,
        epoch: Instant::now(),
        rotated: Instant::now(),
        timer,
        notice: String::new(),
    };
    let result = e.main_loop();
    e.screens.clear();
    if let Some(d) = &e.desktop {
        d.restore();
    }
    result
}

impl Engine {
    fn main_loop(&mut self) -> Result<()> {
        let mut look_at = Instant::now();
        loop {
            while let Some(c) = cmd::next() {
                match c {
                    Cmd::Quit => return Ok(()),
                    Cmd::Look => look_at = Instant::now(),
                    c => {
                        self.handle(c);
                        look_at = Instant::now();
                    }
                }
            }
            let now = Instant::now();
            if now >= look_at {
                self.look();
                look_at = Instant::now() + if self.locked || self.display_off { LOOK * 8 } else { LOOK };
            }
            self.render();
            let next = self.screens.iter().filter_map(Screen::next).min().unwrap_or(look_at).min(look_at);
            self.wait(next);
        }
    }

    fn wait(&self, until: Instant) {
        let ticks = until.saturating_duration_since(Instant::now()).as_nanos() as i64 / 100;
        unsafe {
            if ticks > 0 && SetWaitableTimer(self.timer, &-ticks, 0, None, None, false).is_ok() {
                MsgWaitForMultipleObjectsEx(
                    Some(&[self.timer, cmd::wake_event()]),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
            // WebView2 delivers its events through this thread's messages.
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// Check what is visible and decide what each screen may do.
    fn look(&mut self) {
        // Explorer restarted and took our windows with it.
        if self.desktop.is_none_or(|d| !d.alive()) {
            self.screens.clear();
            self.desktop = match Desktop::find() {
                Ok(d) => {
                    log::info!("desktop: {d:?}");
                    Some(d)
                }
                Err(e) => {
                    log::debug!("waiting for the desktop: {e:#}");
                    return;
                }
            };
        }
        let monitors = platform::monitors();
        if monitors.is_empty() {
            return; // Mid display change.
        }
        if monitors != self.monitors || self.screens.is_empty() {
            log::info!("monitors: {monitors:?}");
            self.monitors = monitors;
            self.screens.clear();
            self.sync();
        }
        let every = self.config.wallpaper.rotate_minutes as u64 * 60;
        if every > 0 && !self.paused && self.rotated.elapsed().as_secs() >= every {
            self.rotate();
        }

        let covers = platform::opaque_windows();
        let areas: Vec<Rect> = self.monitors.iter().map(|m| m.rect).collect();
        let fullscreen = platform::fullscreen_app(&areas);
        let power = platform::power_source();
        let policy = self.config.policy();
        for s in &mut self.screens {
            let state = SystemState {
                fullscreen_app_active: fullscreen,
                wallpaper_occluded: visible_fraction(s.area, &covers) < SLIVER,
                session_idle: self.locked || self.display_off,
                power,
            };
            let decision = governor::decide(state, policy, self.paused);
            if decision != s.decision {
                log::info!("{}: {decision:?}", s.id);
                let was = std::mem::replace(&mut s.decision, decision);
                let pausing = |d| matches!(d, RenderDecision::Pause { .. });
                if (pausing(was), hidden(was)) != (pausing(decision), hidden(decision))
                    && let Some(w) = &mut s.wallpaper
                {
                    w.set_paused(pausing(decision), hidden(decision));
                }
                s.ticked = Instant::now();
                s.due = s.ticked;
                s.hidden = hidden(decision).then(|| s.hidden.unwrap_or(s.ticked));
            }
            if s.hidden.is_some_and(|t| t.elapsed() > REST) {
                s.hidden = None;
                if let Some(w) = &mut s.wallpaper {
                    log::debug!("{}: resting", s.id);
                    w.rest();
                }
            }
        }
        let audible = self.screens.iter().any(|s| {
            matches!(s.decision, RenderDecision::Render { .. })
                && s.wallpaper.as_ref().is_some_and(|w| w.wants_audio())
        });
        audio::listen(audible);
    }

    /// Make the open windows match the settings, touching only what changed.
    fn sync(&mut self) {
        let Some(desktop) = self.desktop else { return };
        let span = self.config.wallpaper.span && self.monitors.len() > 1;
        let wanted: Vec<(String, Rect, String)> = if span {
            let all = self.monitors.iter().map(|m| m.rect).reduce(Rect::union).unwrap();
            vec![("all".into(), all, self.config.wallpaper.default.clone())]
        } else {
            self.monitors
                .iter()
                .map(|m| (m.id.clone(), m.rect, self.config.source_for(&m.id).to_string()))
                .collect()
        };
        self.screens.retain(|s| wanted.iter().any(|w| (&w.0, w.1) == (&s.id, s.area)));

        for (id, area, source) in wanted {
            let old = self.screens.iter().position(|s| s.id == id);
            if old.is_some_and(|i| self.screens[i].source == source) {
                continue;
            }
            let now = Instant::now();
            let mut s = Screen {
                id,
                area,
                title: source.clone(),
                source,
                hwnd: HWND::default(),
                wallpaper: None,
                has_sound: false,
                error: None,
                decision: RenderDecision::Render { fps: self.config.policy().max_fps },
                drawn: false,
                due: now,
                clock: 0.0,
                ticked: now,
                speed: 1.0,
                frames: 0,
                hidden: None,
            };
            if s.source.is_empty() {
                s.title = "No wallpaper".into();
            } else if let Err(e) = self.open(&desktop, &mut s) {
                log::error!("{}: {}: {e:#}", s.id, s.source);
                s.close();
                s.error = Some(format!("{e:#}"));
            } else {
                log::info!("{}: opened {} in {:?}", s.id, s.source, now.elapsed());
            }
            match old {
                Some(i) => self.screens[i] = s,
                None => self.screens.push(s),
            }
        }
        self.configure();
    }

    fn open(&mut self, desktop: &Desktop, s: &mut Screen) -> Result<()> {
        let item = source::resolve(&s.source)?;
        s.title = item.title;
        s.has_sound = matches!(item.media, Media::Video(_) | Media::Page { .. } | Media::Url(_));
        s.hwnd = desktop.create_window(s.area)?;
        let size = (s.area.w() as u32, s.area.h() as u32);
        s.wallpaper =
            Some(render::open(&self.gpu, &mut self.browser, s.hwnd, size, &item.media, &self.config)?);
        self.adjust(s)?;
        // Draw before showing, so there is no flash of an empty window.
        draw(&self.gpu, s, 30, self.epoch, None)?;
        unsafe {
            let _ = ShowWindow(s.hwnd, SW_SHOWNA);
        }
        Ok(())
    }

    /// Show the user's changes to this screen's wallpaper.
    fn adjust(&self, s: &mut Screen) -> Result<()> {
        let a = self.config.wallpaper.adjust.get(&s.source).cloned().unwrap_or_default().clamped();
        s.speed = a.speed as f64 / 100.0;
        // Also redraws a wallpaper that is paused or a still picture.
        s.drawn = false;
        s.due = Instant::now();
        match &mut s.wallpaper {
            Some(w) => w.adjust(&self.gpu, &a),
            None => Ok(()),
        }
    }

    /// Hand settings to open wallpapers. Only one may make sound, and shaders
    /// on several monitors share one GPU budget.
    fn configure(&mut self) {
        let shaders = self.screens.iter().filter(|s| s.wallpaper.as_ref().is_some_and(|w| w.load().is_some()));
        let shaders = shaders.count().max(1) as u32;
        let mut loud = self.config.clone();
        if loud.performance.gpu_budget > 0 {
            loud.performance.gpu_budget = (loud.performance.gpu_budget / shaders).max(1);
        }
        let mut silent = loud.clone();
        silent.wallpaper.volume = 0;
        let mut taken = false;
        for s in &mut self.screens {
            let c = if s.has_sound && !taken { &loud } else { &silent };
            taken |= s.has_sound;
            if let Some(w) = &mut s.wallpaper {
                w.configure(c);
            }
        }
    }

    fn render(&mut self) {
        let now = Instant::now();
        let mut cursor = None;
        for i in 0..self.screens.len() {
            let s = &mut self.screens[i];
            if s.next().is_none_or(|t| t > now) {
                continue;
            }
            let fps = match s.decision {
                RenderDecision::Render { fps } => fps,
                _ => 30,
            };
            let at = *cursor.get_or_insert_with(platform::cursor_on_desktop);
            if let Err(e) = draw(&self.gpu, s, fps, self.epoch, at) {
                if self.gpu.lost() {
                    log::warn!("GPU was reset; starting over");
                    return self.reset_gpu();
                }
                log::error!("{}: {e:#}", s.id);
                s.close();
                s.error = Some(format!("{e:#}"));
            }
        }
    }

    fn reset_gpu(&mut self) {
        self.screens.clear();
        match Gpu::new() {
            Ok(g) => self.gpu = g,
            // The next look tries again: the old device still reports as lost.
            Err(e) => {
                log::error!("GPU not back yet: {e:#}");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn library(&self) -> Vec<String> {
        self.config.wallpaper.library.clone()
    }

    fn rotate(&mut self) {
        self.rotated = Instant::now();
        let w = &self.config.wallpaper;
        let mut library = self.library();
        if w.rotate_favorites && library.iter().any(|l| w.favorites.contains(l)) {
            library.retain(|l| w.favorites.contains(l));
        }
        let shuffle = w.shuffle;
        for s in &self.screens {
            let here = library.iter().position(|l| *l == s.source);
            let jump = if shuffle && library.len() > 1 { random() % (library.len() - 1) } else { 0 };
            let at = here.map_or(0, |i| i + 1) + jump;
            let next = (0..library.len())
                .map(|k| &library[(at + k) % library.len()])
                .find(|l| source::resolve(l).is_ok());
            if let Some(n) = next {
                if s.id == "all" {
                    self.config.wallpaper.default = n.clone();
                } else {
                    self.config.wallpaper.monitors.insert(s.id.clone(), n.clone());
                }
            }
        }
        self.save();
        self.sync();
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save() {
            log::error!("saving settings: {e:#}");
            self.notice = format!("Settings could not be saved: {e:#}");
        }
    }

    fn handle(&mut self, c: Cmd) {
        if !matches!(c, Cmd::Report | Cmd::Downloaded(_) | Cmd::Adjust { save: false, .. }) {
            log::debug!("{c:?}");
            self.notice.clear();
        }
        match c {
            Cmd::Set { source, monitor } => {
                if let Err(e) = source::resolve(&source) {
                    log::error!("{source}: {e:#}");
                    self.notice = format!("{e:#}");
                } else {
                    let w = &mut self.config.wallpaper;
                    match monitor.filter(|_| !w.span) {
                        Some(m) => drop(w.monitors.insert(m, source)),
                        None => {
                            w.monitors.clear();
                            w.default = source;
                        }
                    }
                    self.save();
                    // Picking the same thing again retries a failed one.
                    self.screens.retain(|s| s.error.is_none());
                    self.sync();
                }
            }
            Cmd::Add(source) => match source::resolve(&source) {
                Ok(_) => {
                    let lib = &mut self.config.wallpaper.library;
                    if !lib.contains(&source) {
                        lib.push(source);
                    }
                    self.save();
                }
                Err(e) => self.notice = format!("{e:#}"),
            },
            Cmd::Remove(source) => {
                // Our own download; a wallpaper still on screen keeps its file.
                let w = &self.config.wallpaper;
                let used = w.default == source || w.monitors.values().any(|m| *m == source);
                let saved = shop::title(source.as_ref()).is_some();
                if !used && (saved || library::entry(source.as_ref()).is_some()) {
                    let _ = std::fs::remove_file(&source);
                }
                self.config.wallpaper.library.retain(|s| *s != source);
                self.config.wallpaper.favorites.retain(|s| *s != source);
                self.config.wallpaper.adjust.remove(&source);
                self.save();
            }
            Cmd::Import => {
                let (found, skipped) = source::scan_installed();
                let lib = &mut self.config.wallpaper.library;
                let before = lib.len();
                for f in found {
                    if !lib.contains(&f) {
                        lib.push(f);
                    }
                }
                let added = lib.len() - before;
                self.notice = match (added, skipped) {
                    (0, 0) => "Nothing new found".into(),
                    (a, 0) => format!("Added {a}"),
                    (a, s) => format!("Added {a}, skipped {s} of a type RustPaper cannot play"),
                };
                self.save();
            }
            Cmd::Download(true) => library::download(),
            Cmd::Download(false) => library::stop(),
            Cmd::Downloaded(files) => {
                let lib = &mut self.config.wallpaper.library;
                lib.extend(files.into_iter().filter(|f| !lib.contains(f)).collect::<Vec<_>>());
                if self.config.wallpaper.default.is_empty()
                    && let Some(first) = self.config.wallpaper.library.first()
                {
                    self.config.wallpaper.default = first.clone();
                    self.sync();
                }
                self.save();
            }
            Cmd::Change(section, key, value) => {
                if let Err(e) = self.change(&section, &key, value) {
                    self.notice = format!("{e:#}");
                }
            }
            Cmd::Autostart(on) => {
                if let Err(e) = platform::set_autostart(on) {
                    self.notice = format!("Could not change startup: {e:#}");
                }
            }
            Cmd::Adjust { source, adjust, save } => {
                let all = &mut self.config.wallpaper.adjust;
                match adjust.map(Adjust::clamped).filter(|a| *a != Adjust::default()) {
                    Some(a) => drop(all.insert(source.clone(), a)),
                    None => drop(all.remove(&source)),
                }
                let mut screens = std::mem::take(&mut self.screens);
                for s in screens.iter_mut().filter(|s| s.source == source) {
                    if let Err(e) = self.adjust(s) {
                        log::error!("{}: {e:#}", s.id);
                        self.notice = format!("{e:#}");
                    }
                }
                self.screens = screens;
                if save {
                    self.save();
                }
            }
            Cmd::Favorite(source, on) => {
                let all = &mut self.config.wallpaper.favorites;
                all.retain(|s| *s != source);
                if on {
                    all.push(source);
                }
                self.save();
            }
            Cmd::Reset => {
                let old = std::mem::take(&mut self.config).wallpaper;
                let w = &mut self.config.wallpaper;
                (w.default, w.monitors, w.library) = (old.default, old.monitors, old.library);
                (w.favorites, w.started) = (old.favorites, old.started);
                self.save();
                self.screens.clear();
                self.sync();
            }
            Cmd::Started => {
                self.config.wallpaper.started = true;
                self.save();
            }
            Cmd::Pause(on) => self.paused = on.unwrap_or(!self.paused),
            Cmd::Next => self.rotate(),
            Cmd::Reload => match Config::load() {
                Ok(c) => {
                    self.config = c;
                    self.screens.clear();
                    self.sync();
                }
                Err(e) => {
                    log::error!("{e:#}");
                    self.notice = format!("{e:#}");
                }
            },
            Cmd::Locked(on) => self.locked = on,
            Cmd::DisplayOff(on) => self.display_off = on,
            Cmd::Report | Cmd::Look | Cmd::Quit => {}
        }
        ui::set_paused(self.paused);
        if ui::settings_open() {
            self.report();
        }
    }

    fn change(&mut self, section: &str, key: &str, value: serde_json::Value) -> Result<()> {
        let mut all = serde_json::to_value(&self.config)?;
        *all.get_mut(section).and_then(|s| s.get_mut(key)).context("unknown setting")? = value;
        self.config = serde_json::from_value(all)?;
        self.save();
        if key == "fit" {
            self.screens.clear();
        }
        self.rotated = Instant::now();
        self.sync();
        Ok(())
    }

    fn report(&self) {
        let library = self.library();
        let mut thumbs = Vec::new();
        let library: Vec<_> = library
            .iter()
            .map(|source| {
                let item = source::resolve(source);
                let thumb = item.as_ref().ok().and_then(|i| thumbs::lookup(source, i, false, &mut thumbs));
                let ours = library::entry(source.as_ref());
                let own = if shop::title(source.as_ref()).is_some() { "MotionBGs" } else { "Yours" };
                json!({
                    "source": source,
                    "group": ours.map_or(own, |e| &e.category),
                    "about": ours.map(|_| "MotionBGs"),
                    "title": item.as_ref().map_or(source.as_str(), |i| i.title.as_str()),
                    "kind": item.as_ref().map_or("Missing", |i| i.media.kind()),
                    "thumb": thumb,
                })
            })
            .collect();
        let mut picture = |s: &Screen, big| {
            let item = source::resolve(&s.source).ok()?;
            thumbs::lookup(&s.source, &item, big, &mut thumbs)
        };
        let glass = self.config.look.theme == Theme::Glass;
        let screens: Vec<_> = self
            .screens
            .iter()
            .map(|s| {
                let (status, active) = match (&s.error, s.decision) {
                    (Some(e), _) => (e.clone(), false),
                    _ if s.source.is_empty() => ("The first one is on its way".into(), false),
                    (_, RenderDecision::Pause { reason }) => (format!("Paused, {}", reason.as_str()), false),
                    _ if s.wallpaper.as_ref().is_some_and(|w| w.is_static()) => ("Still image, no GPU use".into(), true),
                    _ if s.wallpaper.as_ref().is_some_and(|w| w.note().is_some()) => {
                        (s.wallpaper.as_ref().and_then(|w| w.note()).unwrap_or_default().into(), true)
                    }
                    (_, RenderDecision::Render { fps }) => (format!("Up to {fps} fps"), true),
                };
                let load = s.wallpaper.as_ref().and_then(|w| w.load());
                json!({
                    "thumb": picture(s, false),
                    "backdrop": glass.then(|| picture(s, true)).flatten(),
                    "id": s.id, "title": s.title, "source": s.source,
                    "x": s.area.l, "y": s.area.t, "w": s.area.w(), "h": s.area.h(),
                    "status": status, "active": active, "failed": s.error.is_some(),
                    "gpu": load.map(|l| l.0), "scale": load.map(|l| l.1),
                })
            })
            .collect();
        thumbs::generate(thumbs);
        ui::show_state(
            json!({
                "screens": screens,
                "library": library,
                "download": library::progress(),
                "config": self.config,
                "paused": self.paused,
                "autostart": platform::autostart(),
                "notice": self.notice,
                "version": env!("CARGO_PKG_VERSION"),
            })
            .to_string(),
        );
    }
}

/// Good enough to pick a wallpaper; seeded by the system each time.
fn random() -> usize {
    use std::hash::{BuildHasher, Hasher, RandomState};
    RandomState::new().build_hasher().finish() as usize
}

/// Draw one frame and schedule the next on a shared beat, so several monitors
/// wake the CPU once instead of once each.
fn draw(gpu: &Gpu, s: &mut Screen, fps: u32, epoch: Instant, cursor: Option<(i32, i32)>) -> Result<()> {
    let now = Instant::now();
    if s.drawn {
        s.clock += now.duration_since(s.ticked).as_secs_f64().min(0.25) * s.speed;
    }
    s.ticked = now;
    let cursor = cursor
        .map(|(x, y)| (x - s.area.l, y - s.area.t))
        .filter(|(x, y)| (0..s.area.w()).contains(x) && (0..s.area.h()).contains(y));
    let bands = audio::bands();
    let Some(w) = &mut s.wallpaper else { return Ok(()) };
    w.frame(gpu, &Frame { time: s.clock, fps, cursor, audio: &bands })?;
    s.drawn = true;
    s.frames += 1;
    let step = 1.0 / fps as f64;
    let beat = (now.duration_since(epoch).as_secs_f64() / step + 0.5).floor() + 1.0;
    s.due = epoch + Duration::from_secs_f64(beat * step);
    Ok(())
}
