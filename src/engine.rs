//! The render thread: one window per monitor, each drawn only when it is due
//! and only when somebody can see it.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{Com::*, SystemInformation::GetLocalTime, Threading::*},
    UI::WindowsAndMessaging::*,
};

use crate::{
    audio,
    cmd::{self, Cmd},
    apps, colors,
    config::{Adjust, Config, Slot, Theme, Transition, slot_at},
    geom::{Rect, visible_fraction},
    governor::{self, PauseReason, RenderDecision, SystemState},
    gpu::Gpu,
    clips, dock, extras, grab, island, library, overview, picker, start, strip, switcher, tap, tile,
    platform::{self, Monitor, desktop::Desktop},
    render::{self, Frame, Wallpaper, web::Browser},
    shop,
    source::{self, Media, Props},
    lights, shell,
    thumbs::{self, Size},
    ui, update,
};

/// How often to look around while the PC is locked or the display off.
const AWAY: Duration = Duration::from_secs(2);
/// A wallpaper hidden this long gives its video memory back.
const REST: Duration = Duration::from_secs(20);
/// A new wallpaper gets this long to show its first picture.
const PATIENCE: Duration = Duration::from_millis(1200);
/// Slivers smaller than this (rounded corners, a hidden taskbar's edge) do not
/// count as seeing the wallpaper.
const SLIVER: f64 = 0.004;

/// The wallpaper on its way out.
struct Leaving {
    hwnd: HWND,
    /// Dropped before its window is.
    wallpaper: Option<Box<dyn Wallpaper>>,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.wallpaper = None;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

struct Entrance {
    leaving: Leaving,
    asked: Instant,
    /// Set once there is a picture.
    began: Option<Instant>,
    /// 1 comes from the right, -1 from the left.
    side: i32,
    /// Where a growing circle starts, from the top left of the monitor.
    from: (i32, i32),
}

struct Screen {
    id: String,
    area: Rect,
    source: String,
    title: String,
    /// Fixed on the monitor; holds this wallpaper and one that is leaving.
    frame: HWND,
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
    entrance: Option<Entrance>,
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
        self.entrance = None;
        self.wallpaper = None;
        self.clock = 0.0;
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
        // Without a wallpaper, the one Windows has shows through.
        if !self.frame.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.frame, SW_HIDE);
            }
        }
    }

    /// Move the new wallpaper in by one step. The old one goes when it is done.
    fn enter(&mut self, how: Transition, length: Duration) {
        let Some(e) = &mut self.entrance else { return };
        let now = Instant::now();
        let ready = self.wallpaper.as_ref().is_none_or(|w| w.ready()) || e.asked.elapsed() > PATIENCE;
        let began = match e.began {
            Some(b) => b,
            None if ready => *e.began.insert(now),
            None => return,
        };
        let t = (now.duration_since(began).as_secs_f64() / length.as_secs_f64().max(0.001)).min(1.0);
        // Quick start, long soft landing.
        let at = 1.0 - (1.0 - t).powi(4);
        let (w, h) = (self.area.w(), self.area.h());
        let slide = |hwnd, x| unsafe {
            let _ = SetWindowPos(hwnd, None, x, 0, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        };
        unsafe {
            let alpha = if how == Transition::Fade { (at * 255.0) as u8 } else { 255 };
            if t < 1.0 && !hidden(self.decision) {
                match how {
                    Transition::Slide => {
                        let new = ((1.0 - at) * w as f64) as i32;
                        slide(self.hwnd, new * e.side);
                        // One pixel behind the new one, so there is never a gap.
                        slide(e.leaving.hwnd, (new - w + 1) * e.side);
                    }
                    Transition::Grow => {
                        let far = |v: i32, size: i32| v.max(size - v) as f64;
                        let r = (at * far(e.from.0, w).hypot(far(e.from.1, h))) as i32 + 1;
                        let (x, y) = e.from;
                        SetWindowRgn(self.hwnd, Some(CreateEllipticRgn(x - r, y - r, x + r, y + r)), false);
                    }
                    _ => {}
                }
                let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
                return;
            }
            SetWindowRgn(self.hwnd, None, false);
            slide(self.hwnd, 0);
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        self.entrance = None;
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
        if !self.frame.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.frame);
            }
        }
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
    /// Where the user came from, to go back: monitor and wallpaper.
    history: Vec<(String, String)>,
    /// For the next change: from which side, and where the cursor was.
    side: i32,
    pointer: Option<(i32, i32)>,
    /// The volume to go back to after muting.
    volume: u32,
    /// The picker hides this screen until the new wallpaper has a picture.
    covered: Option<String>,
    /// The main wallpaper and its color, and a still of it for the lock screen.
    color: Option<(String, Option<colors::Rgb>)>,
    still: Option<std::path::PathBuf>,
    /// What the overview shows behind the windows, once all of it is there.
    backdrop: Option<Vec<(Rect, String)>>,
    slot: Option<Slot>,
    /// The library as the settings window shows it: for which sources, and when.
    shelf: Option<(Vec<String>, serde_json::Value, Instant)>,
}

/// Looking at every file of the library takes a tenth of a second.
const SHELF: Duration = Duration::from_secs(20);

pub fn run(config: Config) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Games and apps come first on the CPU too.
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        // This thread does little, but has to do it on time.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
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
        history: Vec::new(),
        side: 1,
        pointer: None,
        volume: 50,
        covered: None,
        color: None,
        still: None,
        backdrop: None,
        slot: None,
        shelf: None,
    };
    e.share();
    let result = e.main_loop();
    start::leave();
    dock::leave();
    tile::stop();
    shell::leave();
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
                    Cmd::Restart => {
                        update::AGAIN.store(true, std::sync::atomic::Ordering::SeqCst);
                        return Ok(());
                    }
                    Cmd::Look => look_at = Instant::now(),
                    c => {
                        self.handle(c);
                        look_at = Instant::now();
                    }
                }
            }
            let now = Instant::now();
            if now >= look_at {
                self.schedule();
                self.look();
                look_at = Instant::now() + if self.locked || self.display_off { AWAY } else { platform::look_every() };
            }
            self.render();
            let mut next = self.screens.iter().filter_map(Screen::next).min().unwrap_or(look_at).min(look_at);
            let motion = &self.config.motion;
            let length = Duration::from_millis(motion.duration.clamp(100, 3000) as u64);
            if self.screens.iter().any(|s| s.entrance.is_some()) {
                for s in &mut self.screens {
                    s.enter(motion.transition, length);
                }
                next = next.min(Instant::now() + Duration::from_millis(6));
            }
            // Only the one that changed: another may rest, and would never say
            // that it is ready.
            if let Some(id) = &self.covered
                && self.screens.iter().filter(|s| s.id == *id).all(|s| s.wallpaper.as_ref().is_none_or(|w| w.ready()))
            {
                self.covered = None;
                picker::arrived();
            }
            self.wait(next);
        }
    }

    /// Everything there is to choose from, for the monitor at `at`.
    fn deck(&self, at: (i32, i32)) -> Option<picker::Deck> {
        let under = Rect::new(at.0, at.1, at.0 + 1, at.1 + 1);
        let area = self.monitors.iter().map(|m| m.rect).find(|r| r.contains(under))?;
        let s = self.screens.iter().find(|s| s.area.contains(under))?;
        let mut missing = Vec::new();
        let cards: Vec<picker::Card> = self
            .playable()
            .into_iter()
            .filter_map(|source| {
                let item = source::resolve(&source).ok()?;
                let mut pictures = Vec::new();
                for size in [Size::Big, Size::Small] {
                    pictures.extend(thumbs::lookup(&source, &item, size, &mut missing).map(|f| thumbs::dir().join(f)));
                }
                Some(picker::Card { source, title: item.title, pictures })
            })
            .collect();
        thumbs::generate(missing);
        Some(picker::Deck {
            monitor: s.id.clone(),
            area,
            now: cards.iter().position(|c| c.source == s.source).unwrap_or(0),
            cards,
            free: visible_fraction(area, &platform::opaque_windows()) > 0.9 && s.area == area,
            look: self.config.picker.clone(),
        })
    }

    /// What switching goes through: a playlist, the favorites or everything.
    fn playable(&self) -> Vec<String> {
        let w = &self.config.wallpaper;
        let mut library = w.library.clone();
        let chosen = if w.playing == "*" { Some(&w.favorites) } else { w.playlists.get(&w.playing) };
        // An empty list would leave nothing to switch to.
        if let Some(c) = chosen.filter(|c| library.iter().any(|l| c.contains(l))) {
            library.retain(|l| c.contains(l));
        }
        library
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
            self.step(false, None);
        }

        let covers = platform::opaque_windows();
        let areas: Vec<Rect> = self.monitors.iter().map(|m| m.rect).collect();
        let fullscreen = platform::fullscreen_app(&areas);
        let power = platform::power_source();
        let policy = self.config.policy();
        let mut rested = false;
        for s in &mut self.screens {
            let state = SystemState {
                fullscreen_app_active: fullscreen,
                wallpaper_occluded: visible_fraction(s.area, &covers) < SLIVER,
                session_idle: self.locked || self.display_off,
                power,
            };
            let mut decision = governor::decide(state, policy, self.paused);
            // A piece of the desktop came into sight behind a window that is
            // being dragged. Waking the player now would make that stutter.
            if hidden(s.decision) && !hidden(decision) && platform::moving() {
                decision = s.decision;
            }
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
                    rested = true;
                }
            }
        }
        if rested && self.screens.iter().all(|s| hidden(s.decision)) {
            // Most of the memory was for playing; a game may have it.
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
        let audible = self.screens.iter().any(|s| {
            matches!(s.decision, RenderDecision::Render { .. })
                && s.wallpaper.as_ref().is_some_and(|w| w.wants_audio())
        });
        audio::listen(audio::WALLPAPER, audible);
        picker::configure(None, Some(self.screens.iter().any(|s| !hidden(s.decision))));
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
                frame: old.map(|i| std::mem::take(&mut self.screens[i].frame)).unwrap_or_default(),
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
                entrance: None,
            };
            if s.source.is_empty() {
                s.title = "No wallpaper".into();
            } else if let Err(e) = self.open(&desktop, &mut s, old) {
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
        self.dress();
    }

    /// Have the taskbar, windows and Windows itself match the main wallpaper.
    fn dress(&mut self) {
        let (t, w) = (&self.config.taskbar, &self.config.windows);
        let main = self.monitors.iter().find(|m| m.primary).map(|m| m.id.as_str()).unwrap_or_default();
        let source = self.screens.iter().find(|s| s.id == main).or(self.screens.first()).map(|s| s.source.clone());
        let stale = |s: &String| self.color.as_ref().is_none_or(|c| c.0 != *s || c.1.is_none()) || (w.lock && self.still.is_none());
        // The rest of the desktop does not need a wallpaper.
        if let Some(source) = source.filter(|s| !s.is_empty() && stale(s)) {
            let mut missing = Vec::new();
            let item = source::resolve(&source).ok();
            let mut file = |size| {
                let name = item.as_ref().and_then(|i| thumbs::lookup(&source, i, size, &mut missing))?;
                Some(thumbs::dir().join(name))
            };
            let color = file(Size::Small).and_then(|f| colors::of_file(&f));
            self.still = if w.lock { file(Size::Full) } else { None };
            thumbs::generate(missing);
            self.color = Some((source, color));
        }
        if self.config.overview.on {
            let shown: Vec<(Rect, String)> =
                self.monitors.iter().filter_map(|m| Some((m.rect, self.screens.iter().find(|s| s.area.contains(m.rect))?.source.clone()))).collect();
            if self.backdrop.as_ref() != Some(&shown) {
                let mut missing = Vec::new();
                let mut file = |s: &String| source::resolve(s).ok().and_then(|i| thumbs::lookup(s, &i, Size::Big, &mut missing)).map(|n| thumbs::dir().join(n));
                overview::behind(shown.iter().filter_map(|(r, s)| Some((*r, file(s)?))).collect());
                // Those that are still being made are there the next time.
                self.backdrop = missing.is_empty().then_some(shown);
                thumbs::generate(missing);
            }
        }
        lights::show(self.color.as_ref().and_then(|c| c.1).filter(|_| self.config.general.lights));
        start::color(self.color.as_ref().and_then(|c| c.1));
        shell::wish(shell::Wish {
            taskbar: t.clone(),
            windows: w.clone(),
            glass: self.config.glass.clone(),
            color: self.color.as_ref().and_then(|c| c.1),
            picture: self.still.clone(),
        });
    }

    fn open(&mut self, desktop: &Desktop, s: &mut Screen, old: Option<usize>) -> Result<()> {
        let item = source::resolve(&s.source)?.with(self.config.wallpaper.props.get(&s.source));
        s.title = item.title;
        s.has_sound = matches!(item.media, Media::Video(_) | Media::Page { .. } | Media::Url(_));
        if s.frame.is_invalid() {
            s.frame = desktop.create_frame(s.area)?;
        }
        s.hwnd = desktop.create_window(s.frame)?;
        let size = (s.area.w() as u32, s.area.h() as u32);
        s.wallpaper =
            Some(render::open(&self.gpu, &mut self.browser, s.hwnd, size, &item.media, &self.config)?);
        self.adjust(s)?;
        // Draw before showing, so there is no flash of an empty window.
        draw(&self.gpu, s, 30, self.epoch, None)?;
        if self.config.motion.transition != Transition::None
            && desktop.layered()
            && let Some(old) = old.map(|i| &mut self.screens[i]).filter(|o| !hidden(o.decision))
            && let Some(mut w) = old.wallpaper.take()
        {
            // Its last picture stays while it leaves.
            w.set_paused(true, false);
            let leaving = Leaving { hwnd: std::mem::take(&mut old.hwnd), wallpaper: Some(w) };
            let from = self.pointer.map(|(x, y)| (x - s.area.l, y - s.area.t));
            let inside = |p: &(i32, i32)| (0..s.area.w()).contains(&p.0) && (0..s.area.h()).contains(&p.1);
            s.entrance = Some(Entrance {
                leaving,
                asked: Instant::now(),
                began: None,
                side: self.side,
                from: from.filter(inside).unwrap_or((s.area.w() / 2, s.area.h() / 2)),
            });
            unsafe { SetLayeredWindowAttributes(s.hwnd, COLORREF(0), 0, LWA_ALPHA)? };
        }
        unsafe {
            let _ = ShowWindow(s.hwnd, SW_SHOWNA);
            let _ = ShowWindow(s.frame, SW_SHOWNA);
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

    /// Tell the other parts of the program about their settings.
    fn share(&self) {
        ui::set_keys(&self.config.keys);
        picker::configure(Some(self.config.motion.hold), None);
        island::configure(&self.config.island);
        island::set_pace(self.config.windows.speed);
        dock::configure(&self.config.taskbar, &self.config.dock, self.config.island.hours24);
        strip::configure(self.config.taskbar.music);
        switcher::configure(&self.config.switcher);
        clips::configure(&self.config.clipboard);
        start::configure(&self.config.start, self.config.island.hours24);
        tile::configure(&self.config.tiling, self.config.windows.speed);
        overview::configure(self.config.overview.on);
        grab::configure(self.config.grab.hold);
        tap::configure(&self.config);
        update::keep(self.config.general.update);
        render::fit::configure(self.config.performance.fit);
    }

    /// Start the playlist whose time has come, once, so choosing another one
    /// by hand holds until the next.
    fn schedule(&mut self) {
        let now = unsafe { GetLocalTime() };
        let now = now.wHour as u32 * 60 + now.wMinute as u32;
        let w = &self.config.wallpaper;
        let due = slot_at(&w.schedule, now).cloned();
        if due == self.slot {
            return;
        }
        self.slot = due.clone();
        let Some(due) = due.filter(|d| d.list != w.playing) else { return };
        self.config.wallpaper.playing = due.list;
        self.save();
        self.enter_playlist();
    }

    /// Switch to the chosen playlist where something else is showing.
    fn enter_playlist(&mut self) {
        let list = self.playable();
        if self.screens.iter().any(|s| !list.contains(&s.source)) && !list.is_empty() {
            self.step(false, None);
        }
    }

    /// Change the wallpaper on the monitor at `at`, or on all of them.
    fn step(&mut self, back: bool, at: Option<(i32, i32)>) {
        self.rotated = Instant::now();
        let w = &self.config.wallpaper;
        let library = self.playable();
        let shuffle = w.shuffle;
        for s in &self.screens {
            if at.is_some_and(|(x, y)| !s.area.contains(Rect::new(x, y, x + 1, y + 1))) {
                continue;
            }
            let here = library.iter().position(|l| *l == s.source);
            let jump = if shuffle && library.len() > 1 { random() % (library.len() - 1) } else { 0 };
            let count = library.len();
            let first = here.map_or(0, |i| i + 1) + jump;
            let playable = |l: &&String| source::resolve(l).is_ok();
            let next = if back {
                let before = self.history.iter().rposition(|h| h.0 == s.id).map(|i| self.history.remove(i).1);
                let last = here.unwrap_or(0) + count.saturating_sub(1);
                before
                    .filter(|b| *b != s.source && playable(&b))
                    .or_else(|| (0..count).map(|k| &library[(last + count - k) % count]).find(playable).cloned())
            } else {
                self.history.push((s.id.clone(), s.source.clone()));
                (0..count).map(|k| &library[(first + k) % count]).find(playable).cloned()
            };
            if let Some(n) = next {
                if s.id == "all" {
                    self.config.wallpaper.default = n.clone();
                } else {
                    self.config.wallpaper.monitors.insert(s.id.clone(), n.clone());
                }
            }
        }
        if self.history.len() > 100 {
            self.history.remove(0);
        }
        self.save();
        (self.side, self.pointer) = (if back { -1 } else { 1 }, at);
        self.sync();
        (self.side, self.pointer) = (1, None);
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save() {
            log::error!("saving settings: {e:#}");
            self.notice = format!("Settings could not be saved: {e:#}");
        }
    }

    fn handle(&mut self, c: Cmd) {
        if !matches!(c, Cmd::Report | Cmd::Downloaded(_) | Cmd::Adjust { save: false, .. } | Cmd::Property { save: false, .. }) {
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
                if !used && extras::ours(source.as_ref()) {
                    let _ = std::fs::remove_dir_all(&source);
                }
                self.config.wallpaper.props.remove(&source);
                self.config.wallpaper.library.retain(|s| *s != source);
                self.config.wallpaper.favorites.retain(|s| *s != source);
                self.config.wallpaper.playlists.values_mut().for_each(|l| l.retain(|s| *s != source));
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
            Cmd::Extras => extras::download(),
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
            Cmd::Property { source, change, save } => {
                let all = &mut self.config.wallpaper.props;
                match &change {
                    Some((name, value)) => drop(all.entry(source.clone()).or_default().insert(name.clone(), value.clone())),
                    None => drop(all.remove(&source)),
                }
                let item = source::resolve(&source).map(|i| i.with(all.get(&source)));
                if let Ok(Media::Page { props: Props::Lively(p) | Props::WallpaperEngine(p), .. }) = item.map(|i| i.media) {
                    let same = |s: &&mut Screen| s.source == source;
                    for w in self.screens.iter_mut().filter(same).filter_map(|s| s.wallpaper.as_mut()) {
                        for (name, definition) in p.as_object().into_iter().flatten() {
                            if change.as_ref().is_none_or(|c| c.0 == *name) {
                                w.property(name, definition);
                            }
                        }
                    }
                }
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
                self.config.general.welcomed = true;
                let w = &mut self.config.wallpaper;
                (w.default, w.monitors, w.library) = (old.default, old.monitors, old.library);
                (w.favorites, w.started, w.playlists) = (old.favorites, old.started, old.playlists);
                self.save();
                self.share();
                self.screens.clear();
                self.sync();
            }
            Cmd::Started => {
                self.config.wallpaper.started = true;
                self.save();
            }
            Cmd::Pause(on) => self.paused = on.unwrap_or(!self.paused),
            Cmd::Next => self.step(false, None),
            Cmd::Step { back, at } => self.step(back, at),
            Cmd::Pick(at) => match self.deck(at) {
                Some(d) => picker::show(d),
                None => picker::cancel(),
            },
            Cmd::Take { source, monitor, back, covered } => {
                if let Some(s) = self.screens.iter().find(|s| s.id == monitor) {
                    self.history.push((s.id.clone(), s.source.clone()));
                }
                self.rotated = Instant::now();
                self.covered = covered.then(|| monitor.clone());
                if monitor == "all" {
                    self.config.wallpaper.default = source;
                } else {
                    self.config.wallpaper.monitors.insert(monitor, source);
                }
                self.save();
                self.side = if back { -1 } else { 1 };
                let usual = self.config.motion.transition;
                if covered {
                    self.config.motion.transition = Transition::None;
                }
                self.sync();
                self.config.motion.transition = usual;
                self.side = 1;
            }
            Cmd::Mute => {
                let now = &mut self.config.wallpaper.volume;
                if *now > 0 {
                    self.volume = std::mem::take(now);
                } else {
                    *now = self.volume;
                }
                self.save();
                self.configure();
            }
            Cmd::Like => {
                let at = platform::cursor().unwrap_or_default();
                let under = Rect::new(at.0, at.1, at.0 + 1, at.1 + 1);
                let s = self.screens.iter().find(|s| s.area.contains(under)).or(self.screens.first());
                if let Some(source) = s.map(|s| s.source.clone()).filter(|s| !s.is_empty()) {
                    let on = !self.config.wallpaper.favorites.contains(&source);
                    self.handle(Cmd::Favorite(source, on));
                }
            }
            Cmd::Reload => match Config::load() {
                Ok(c) => {
                    self.config = c;
                    self.share();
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
            // Previews may just have become ready.
            Cmd::Report => self.dress(),
            Cmd::Look | Cmd::Quit | Cmd::Restart => {}
            Cmd::Notice(text) => self.notice = text,
            Cmd::Update => update::check_now(),
            Cmd::Uninstall(id) => {
                let w = &self.config.wallpaper;
                let mut ours = w.library.clone();
                ours.extend(w.monitors.values().cloned().chain([w.default.clone()]));
                ours.sort();
                ours.dedup();
                apps::uninstall(&id, ours);
            }
            Cmd::Moved(all) => {
                let w = &mut self.config.wallpaper;
                for (old, new) in all {
                    let lists = [&mut w.library, &mut w.favorites].into_iter().chain(w.playlists.values_mut());
                    let shown = w.monitors.values_mut().chain([&mut w.default]);
                    for s in lists.flatten().chain(shown).filter(|s| **s == old) {
                        s.clone_from(&new);
                    }
                    if let Some(a) = w.adjust.remove(&old) {
                        w.adjust.insert(new.clone(), a);
                    }
                    if let Some(p) = w.props.remove(&old) {
                        w.props.insert(new, p);
                    }
                }
                self.save();
                self.sync();
            }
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
        self.share();
        if key == "playing" {
            self.enter_playlist();
        }
        if key == "fit" {
            self.screens.clear();
        }
        self.rotated = Instant::now();
        self.sync();
        Ok(())
    }

    /// The library for the settings window, looked at again when it changed.
    fn shelf(&mut self, thumbs: &mut Vec<thumbs::Missing>) -> serde_json::Value {
        let sources = &self.config.wallpaper.library;
        if let Some((_, all, _)) = self.shelf.as_ref().filter(|s| s.0 == *sources && s.2.elapsed() < SHELF) {
            return all.clone();
        }
        let before = thumbs.len();
        let all: serde_json::Value = sources
            .iter()
            .map(|source| {
                let item = source::resolve(source);
                let thumb = item.as_ref().ok().and_then(|i| thumbs::lookup(source, i, Size::Small, thumbs));
                let ours = library::entry(source.as_ref());
                let author = extras::author(source.as_ref());
                let own = if author.is_some() { "Interactive" } else if shop::title(source.as_ref()).is_some() { "MotionBGs" } else { "Yours" };
                json!({
                    "source": source,
                    "group": ours.map_or(own, |e| &e.category),
                    "about": ours.map(|_| "MotionBGs".to_string()).or(author),
                    "title": item.as_ref().map_or(source.as_str(), |i| i.title.as_str()),
                    "kind": item.as_ref().map_or("Missing", |i| i.media.kind()),
                    "thumb": thumb,
                })
            })
            .collect();
        // Previews being made should show up as they come.
        self.shelf = (thumbs.len() == before).then(|| (sources.clone(), all.clone(), Instant::now()));
        all
    }

    fn report(&mut self) {
        let mut thumbs = Vec::new();
        let library = self.shelf(&mut thumbs);
        let mut picture = |s: &Screen, size| {
            let item = source::resolve(&s.source).ok()?;
            thumbs::lookup(&s.source, &item, size, &mut thumbs)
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
                    "thumb": picture(s, Size::Small),
                    "choices": source::resolve(&s.source).map(|i| i.with(self.config.wallpaper.props.get(&s.source)).choices()).ok(),
                    "backdrop": glass.then(|| picture(s, Size::Big)).flatten(),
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
                "monitors": self.monitors.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
                "download": library::progress(),
                "extras": extras::progress(),
                "config": self.config,
                "paused": self.paused,
                "autostart": platform::autostart(),
                "icons_left": platform::icons_left(),
                "notice": self.notice,
                "taken": ui::taken_keys(),
                "apps": apps::installed(),
                "translucent": apps::translucent_runs(),
                "lights": lights::status(),
                "update": update::status(),
                "color": self.color.as_ref().and_then(|c| c.1).map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}")),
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
    let next = w.next();
    s.drawn = true;
    s.frames += 1;
    let step = 1.0 / fps as f64;
    let beat = (now.duration_since(epoch).as_secs_f64() / step + 0.5).floor() + 1.0;
    s.due = next.unwrap_or(epoch + Duration::from_secs_f64(beat * step));
    Ok(())
}
