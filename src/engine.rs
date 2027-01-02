//! The render thread: one window per monitor, each drawn only when it is due
//! and only when somebody can see it.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{Com::*, Threading::*},
    UI::WindowsAndMessaging::*,
};

use crate::{
    audio, click, cursors, quick, wheel,
    cmd::{self, Cmd, Keep},
    apps, colors,
    config::{self, Adjust, Config, Slot, Theme, Transition},
    geom::{Rect, visible_fraction},
    governor::{self, PauseReason, RenderDecision, SystemState},
    gpu::Gpu,
    board, clips, dock, hours, lyrics, plugins, setup, extras, genie, grab, guard, island, library, overview, picker, replay, rules, scratch, snip, start, strip, switcher, tap, theme, tile,
    platform::{self, Monitor, desktop::Desktop},
    parallax::{self, Drift, Ear}, profiles,
    render::{self, Frame, Wallpaper, web::Browser},
    saver, shop,
    source::{self, Media},
    curtain, folders, fonts, handy, pack, tint, lights, menu, mini, notes, shell, spaces,
    thumbs::{self, Size},
    times, ui, update, wallrules, widgets,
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
/// How long the screensaver takes to come.
const FADE: Duration = Duration::from_millis(1200);

/// All icons of programs have to be read again.
fn redress() {
    switcher::fresh();
    quick::fresh();
    wheel::fresh();
    menu::fresh();
    dock::dyed();
}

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
    /// How far the picture follows the mouse.
    drift: Drift,
    /// Clicks its page does not know about yet.
    taps: Vec<click::Tap>,
}

/// The screensaver: the same wallpapers again, in front of everything.
struct Cover {
    screens: Vec<Screen>,
    show: saver::Show,
    /// Since when all of them have a picture.
    seen: Option<Instant>,
    /// Monitors came or went.
    stale: bool,
    /// The lock screen, and not only the screensaver.
    curtain: bool,
}

impl Screen {
    fn new(id: String, area: Rect, source: String, fps: u32) -> Self {
        let now = Instant::now();
        Self {
            id,
            area,
            title: source.clone(),
            source,
            frame: HWND::default(),
            hwnd: HWND::default(),
            wallpaper: None,
            has_sound: false,
            error: None,
            decision: RenderDecision::Render { fps },
            drawn: false,
            due: now,
            clock: 0.0,
            ticked: now,
            speed: 1.0,
            frames: 0,
            hidden: None,
            entrance: None,
            drift: Drift::default(),
            taps: Vec::new(),
        }
    }

    /// Pause or go on, if that is anything new.
    fn obey(&mut self, decision: RenderDecision) {
        if decision == self.decision {
            return;
        }
        log::info!("{}: {decision:?}", self.id);
        let was = std::mem::replace(&mut self.decision, decision);
        let pausing = |d| matches!(d, RenderDecision::Pause { .. });
        if (pausing(was), hidden(was)) != (pausing(decision), hidden(decision))
            && let Some(w) = &mut self.wallpaper
        {
            w.set_paused(pausing(decision), hidden(decision));
        }
        self.ticked = Instant::now();
        self.due = self.ticked;
        self.hidden = hidden(decision).then(|| self.hidden.unwrap_or(self.ticked));
    }

    /// It is seen, and its picture would move with the mouse.
    fn rests(&self) -> bool {
        self.drawn
            && matches!(self.decision, RenderDecision::Render { .. })
            && self.wallpaper.as_ref().is_some_and(|w| w.is_static() && w.drifts())
    }

    fn wants_taps(&self) -> bool {
        matches!(self.decision, RenderDecision::Render { .. }) && self.wallpaper.as_ref().is_some_and(|w| w.wants_taps())
    }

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
        (first || (rendering && !(self.drawn && w.is_static() && !self.drift.moving()))).then_some(self.due)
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
    /// The screensaver, while it is shown: the same again in front of all.
    saver: Option<Cover>,
    idle: saver::Idle,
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
    /// The notice is about something that went wrong.
    failed: bool,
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
    /// The entry of the schedule that holds, and the day it began.
    slot: Option<(Slot, i64)>,
    /// Wallpapers that belong to a program.
    rules: wallrules::Watch,
    ear: Ear,
    clicks: click::Clicks,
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
        saver: None,
        idle: Default::default(),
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
        failed: false,
        history: Vec::new(),
        side: 1,
        pointer: None,
        volume: 50,
        covered: None,
        color: None,
        still: None,
        backdrop: None,
        slot: None,
        rules: Default::default(),
        ear: Ear::default(),
        clicks: Default::default(),
        shelf: None,
    };
    e.share();
    let result = e.main_loop();
    start::leave();
    dock::leave();
    spaces::leave();
    notes::leave();
    mini::leave();
    handy::leave();
    tile::stop();
    scratch::leave();
    shell::leave();
    cursors::restore();
    e.saver = None;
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
                    Cmd::Quit => {
                        hours::flush();
                        return Ok(());
                    }
                    Cmd::Restart => {
                        hours::flush();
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
                self.follow_rules();
                self.schedule();
                self.look();
                look_at = Instant::now() + if self.locked || self.display_off { AWAY } else { platform::look_every() };
            }
            self.render();
            self.save_screen();
            let mut next = self.screens.iter().filter_map(Screen::next).min().unwrap_or(look_at).min(look_at);
            let motion = &self.config.motion;
            let length = Duration::from_millis(motion.duration.clamp(100, 3000) as u64);
            if self.screens.iter().any(|s| s.entrance.is_some()) {
                for s in &mut self.screens {
                    s.enter(motion.transition, length);
                }
                next = next.min(Instant::now() + Duration::from_millis(6));
            }
            next = next.min(self.listen().unwrap_or(next));
            if let Some(c) = &self.saver {
                // A key may go to somebody else, and is noticed by looking.
                let often = Instant::now() + if self.display_off { AWAY } else { Duration::from_millis(100) };
                next = c.screens.iter().filter_map(Screen::next).fold(next.min(often), Instant::min);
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
        // Wallpapers that nobody sees do not draw, and would not notice.
        if self.gpu.lost() {
            log::warn!("GPU was reset; starting over");
            self.reset_gpu();
        }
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
            self.saver.iter_mut().for_each(|c| c.stale = true);
        }
        let every = self.config.wallpaper.rotate_minutes as u64 * 60;
        let held = self.paused || self.rules.app().is_some() || self.saver.is_some();
        if every > 0 && !held && self.rotated.elapsed().as_secs() >= every {
            self.step(false, None);
        }

        let covers = platform::opaque_windows();
        let areas: Vec<Rect> = self.monitors.iter().map(|m| m.rect).collect();
        let fullscreen = platform::fullscreen_app(&areas);
        let power = platform::power_source();
        let policy = self.config.policy();
        let mut rested = false;
        self.watch_idle(fullscreen);
        let away = self.locked || self.display_off;
        let behind = self.saver.as_ref().is_some_and(|c| c.seen.is_some_and(|t| t.elapsed() > FADE));
        for s in &mut self.screens {
            let state = SystemState {
                fullscreen_app_active: fullscreen,
                wallpaper_occluded: behind || visible_fraction(s.area, &covers) < SLIVER,
                session_idle: away,
                power,
            };
            let mut decision = governor::decide(state, policy, self.paused);
            if self.rules.pauses() && matches!(decision, RenderDecision::Render { .. }) {
                decision = RenderDecision::Pause { reason: PauseReason::Rule };
            }
            // A piece of the desktop came into sight behind a window that is
            // being dragged. Waking the player now would make that stutter.
            if hidden(s.decision) && !hidden(decision) && platform::moving() {
                decision = s.decision;
            }
            s.obey(decision);
            if s.hidden.is_some_and(|t| t.elapsed() > REST) {
                s.hidden = None;
                if let Some(w) = &mut s.wallpaper {
                    log::debug!("{}: resting", s.id);
                    w.rest();
                    rested = true;
                }
            }
        }
        for s in self.saver.iter_mut().flat_map(|c| &mut c.screens) {
            let state = SystemState { fullscreen_app_active: false, wallpaper_occluded: false, session_idle: away, power };
            s.obey(governor::decide(state, policy, self.paused));
        }
        // Read back from the disk while a game loads, Start would be late.
        let c = &self.config;
        let ready = c.start.on || c.switcher.on || c.taskbar.style != config::Bar::Off;
        if rested && !ready && self.screens.iter().all(|s| hidden(s.decision)) {
            // Most of the memory was for playing; a game may have it.
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
        let audible = self.screens.iter().chain(self.saver.iter().flat_map(|c| &c.screens)).any(|s| {
            matches!(s.decision, RenderDecision::Render { .. })
                && s.wallpaper.as_ref().is_some_and(|w| w.wants_audio())
        });
        audio::listen(audio::WALLPAPER, audible);
        widgets::look(self.desktop, &self.monitors, &covers, self.locked || self.display_off, fullscreen && policy.pause_on_fullscreen);
        crate::fall::look(self.desktop, &self.monitors, &covers, self.locked || self.display_off, fullscreen && policy.pause_on_fullscreen);
        plugins::look(self.desktop, &self.monitors, &covers, self.locked || self.display_off, fullscreen && policy.pause_on_fullscreen);
        picker::configure(None, Some(self.screens.iter().any(|s| !hidden(s.decision))));
    }

    /// What the user chose for a screen, though a rule may show another one.
    fn chosen(&self, id: &str) -> &str {
        if id == "all" { &self.config.wallpaper.default } else { self.config.source_for(id) }
    }

    /// What belongs on each screen now: its name, place and wallpaper.
    fn wanted(&self) -> Vec<(String, Rect, String)> {
        let source = |id: &str| self.rules.shows().unwrap_or(self.chosen(id)).to_string();
        if self.config.wallpaper.span && self.monitors.len() > 1 {
            let all = self.monitors.iter().map(|m| m.rect).reduce(Rect::union).unwrap();
            vec![("all".into(), all, source("all"))]
        } else {
            self.monitors.iter().map(|m| (m.id.clone(), m.rect, source(&m.id))).collect()
        }
    }

    /// Show what belongs to a program that runs, or what was there before.
    fn follow_rules(&mut self) {
        if self.locked || self.display_off {
            return;
        }
        let usable = |w: &str| source::resolve(w).is_ok();
        if self.rules.look(&self.config.rules.apps, Instant::now(), wallrules::running, usable) {
            log::info!("rule for {:?}: {:?}, pause {}", self.rules.app(), self.rules.shows(), self.rules.pauses());
            // The next change by itself is not due the moment this is over.
            self.rotated = Instant::now();
            self.sync();
        }
    }

    /// Have pictures follow the mouse. When to come back, if it is known;
    /// while the mouse rests, Windows wakes this thread when it moves.
    fn listen(&mut self) -> Option<Instant> {
        if !self.screens.iter().any(Screen::rests) {
            self.ear.close();
            return None;
        }
        if self.ear.heard() {
            let at = platform::cursor_on_desktop();
            let mut any = false;
            for s in self.screens.iter_mut().filter(|s| s.rests()) {
                if let Some(p) = parallax::inside(s.area, at)
                    && s.drift.aim(p, (s.area.w(), s.area.h()))
                {
                    any = true;
                    s.due = Instant::now();
                }
            }
            if any {
                return Some(Instant::now());
            }
            self.ear.wait();
        }
        if self.screens.iter().any(|s| s.rests() && s.drift.moving()) {
            return None;
        }
        self.ear.open();
        self.ear.next()
    }

    /// Begin the screensaver when nobody has been there for long enough.
    fn watch_idle(&mut self, fullscreen: bool) {
        if let Some(c) = &self.saver {
            c.screens.iter().for_each(|s| saver::raise(s.frame));
            saver::look();
            return;
        }
        let (c, curtain) = (&self.config.saver, &self.config.curtain);
        // Whichever is first; both at once make no sense.
        let locks = curtain.on && (!c.on || curtain.minutes <= c.minutes);
        let (on, minutes) = if locks { (true, curtain.minutes) } else { (c.on, c.minutes) };
        if !on || self.locked || self.display_off {
            self.idle = Default::default();
            return;
        }
        let ours = self.config.wallpaper.volume > 0 && self.screens.iter().any(|s| s.has_sound);
        if self.idle.due(saver::clock(), minutes, || saver::signs(fullscreen, ours)) {
            self.cover(false, locks);
        }
    }

    /// Begin the screensaver.
    fn cover(&mut self, by_hand: bool, curtain: bool) {
        let Some(desktop) = self.desktop.filter(|_| self.saver.is_none() && !self.locked && !self.display_off) else { return };
        let mut show = saver::Show::new(by_hand);
        show.at_once = curtain;
        if curtain {
            curtain::show(&self.config.curtain);
        }
        let wanted = self.wanted();
        let mut quiet = self.config.clone();
        quiet.wallpaper.volume = 0;
        if quiet.performance.gpu_budget > 0 {
            quiet.performance.gpu_budget = (quiet.performance.gpu_budget / wanted.len().max(1) as u32).max(1);
        }
        let mut screens = Vec::new();
        for (id, area, source) in wanted {
            let mut s = Screen::new(format!("{id} (screensaver)"), area, source, self.config.policy().max_fps);
            let mut ready = || -> Result<()> {
                let item = source::resolve(&s.source)?.with(self.config.wallpaper.props.get(&s.source));
                s.frame = saver::window(area, false)?;
                s.hwnd = desktop.create_window(s.frame)?;
                if desktop.layered() {
                    unsafe { SetLayeredWindowAttributes(s.hwnd, COLORREF(0), 0, LWA_ALPHA)? };
                }
                let size = (area.w() as u32, area.h() as u32);
                s.wallpaper = Some(render::open(&self.gpu, &mut self.browser, s.hwnd, size, &item.media, &quiet)?);
                self.adjust(&mut s)?;
                draw(&self.gpu, &mut s, 30, self.epoch, None)?;
                unsafe {
                    let _ = ShowWindow(s.hwnd, SW_SHOWNA);
                }
                Ok(())
            };
            if let Err(e) = ready() {
                log::warn!("{}: {}: {e:#}", s.id, s.source);
                // Black is better than nothing at all.
                s = Screen::new(s.id.clone(), area, String::new(), 1);
                match saver::window(area, true) {
                    Ok(w) => s.frame = w,
                    Err(e) => log::error!("{e:#}"),
                }
            }
            screens.push(s);
        }
        screens.iter().for_each(|s| saver::raise(s.frame));
        show.front(screens.first().map(|s| s.frame));
        log::info!("the {} begins", if curtain { "lock screen" } else { "screensaver" });
        self.saver = Some(Cover { screens, show, seen: None, stale: false, curtain });
    }

    /// Fade the screensaver in, and end it when somebody is back.
    fn save_screen(&mut self) {
        let Some(c) = &mut self.saver else { return };
        if self.locked {
            return self.wake();
        }
        if c.show.locking() || c.show.ended() || c.stale && c.curtain && !self.display_off {
            if c.show.lock(self.config.saver.lock || c.curtain) {
                self.wake();
            }
            return;
        }
        if c.stale && !self.display_off {
            // It begins again at once, on the monitors there are now.
            return self.wake();
        }
        let since = match c.seen {
            Some(t) => t.elapsed(),
            None if c.show.age() > PATIENCE || c.screens.iter().all(|s| s.wallpaper.as_ref().is_none_or(|w| w.ready())) => {
                c.seen = Some(Instant::now());
                Duration::ZERO
            }
            None => return,
        };
        // Once more after its end, for the last step.
        if since < FADE * 2 {
            let alpha = (since.as_secs_f32() / FADE.as_secs_f32()).min(1.0);
            for s in c.screens.iter().filter(|s| !s.hwnd.is_invalid()) {
                unsafe {
                    let _ = SetLayeredWindowAttributes(s.hwnd, COLORREF(0), (alpha * 255.0) as u8, LWA_ALPHA);
                }
            }
        }
    }

    /// End the screensaver.
    fn wake(&mut self) {
        saver::leave();
        curtain::hide();
        self.saver = None;
        // The wallpapers go on at once, and not at the next look around.
        cmd::send(Cmd::Look);
    }

    /// Save, use or drop a look of the whole desktop.
    fn profile(&mut self, name: &str, how: Keep) {
        let Some(name) = profiles::name(name) else {
            self.notice = format!("A name needs 1 to {} letters", profiles::NAME);
            return;
        };
        match how {
            Keep::Save => {
                let all = &self.config.profiles;
                if !all.contains_key(&name) && all.len() >= profiles::MOST {
                    self.notice = format!("There are {} profiles already, which is the most", profiles::MOST);
                    return;
                }
                let look = profiles::take(&self.config);
                self.config.profiles.insert(name, look);
                self.save();
            }
            Keep::Drop => {
                if self.config.profiles.remove(&name).is_some() {
                    self.save();
                }
            }
            Keep::Use => {
                let Some(look) = profiles::find(&self.config, &name) else {
                    self.notice = format!("There is no profile named {name}");
                    return;
                };
                let mut new = profiles::put(&self.config, &look);
                let main = self.monitors.iter().find(|m| m.primary).map(|m| m.id.clone());
                crate::gallery::here(&mut new, main.as_deref());
                let refit = new.wallpaper.fit != self.config.wallpaper.fit;
                self.config = new;
                self.save();
                self.share();
                if refit {
                    // As if each were another one: the new comes in over the old.
                    self.screens.iter_mut().for_each(|s| s.source.clear());
                }
                self.rotated = Instant::now();
                self.sync();
            }
        }
    }

    /// Make the open windows match the settings, touching only what changed.
    fn sync(&mut self) {
        let Some(desktop) = self.desktop else { return };
        let wanted = self.wanted();
        self.screens.retain(|s| wanted.iter().any(|w| (&w.0, w.1) == (&s.id, s.area)));

        for (id, area, source) in wanted {
            let old = self.screens.iter().position(|s| s.id == id);
            if old.is_some_and(|i| self.screens[i].source == source) {
                continue;
            }
            let now = Instant::now();
            let mut s = Screen::new(id, area, source, self.config.policy().max_fps);
            s.frame = old.map(|i| std::mem::take(&mut self.screens[i].frame)).unwrap_or_default();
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
        self.paint();
        shell::wish(shell::Wish {
            taskbar: t.clone(),
            windows: w.clone(),
            glass: self.config.glass.clone(),
            rules: self.config.rules.clone(),
            looks: self.config.looks.clone(),
            tones: crate::theme::tones(),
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
                let moved = w.drifts();
                w.configure(c);
                if w.is_static() && (moved || w.drifts()) {
                    (s.drawn, s.due) = (false, Instant::now());
                }
            }
        }
    }

    fn render(&mut self) {
        let now = Instant::now();
        let mut cursor = None;
        if self.screens.iter().any(|s| s.wants_taps() && s.due <= now) {
            let at = *cursor.get_or_insert_with(platform::cursor_on_desktop);
            for (down, p) in self.clicks.look(at) {
                // Whoever has the press gets its end, wherever that is.
                for s in self.screens.iter_mut().filter(|s| s.wants_taps() && (!down || parallax::inside(s.area, Some(p)).is_some())) {
                    s.taps.push((down, (p.0 - s.area.l, p.1 - s.area.t)));
                }
            }
        } else if !self.screens.iter().any(Screen::wants_taps) {
            self.clicks.stop();
        }
        for s in self.screens.iter_mut().chain(self.saver.iter_mut().flat_map(|c| &mut c.screens)) {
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
        if self.saver.is_some() {
            self.wake();
        }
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

    /// Give everything of ours the colors of the theme.
    fn paint(&self) {
        if theme::paint(&self.config.look, self.color.as_ref().and_then(|c| c.1)) {
            dock::dyed();
            if pack::dyed() {
                redress();
            }
        }
        let worn = crate::skins::wear(&self.config.looks, "Discord.exe");
        tint::configure(&config::Tint { discord: self.config.tint.discord || worn.is_some(), ..self.config.tint.clone() }, worn);
    }

    /// Tell the other parts of the program about their settings.
    fn share(&self) {
        if pack::configure(&self.config.icons) {
            redress();
        }
        if fonts::configure(&self.config.look.font) {
            dock::dyed();
        }
        self.paint();
        folders::configure(&self.config.folders);
        // A part that is off leaves its keys to others.
        let mut keys = self.config.keys.clone();
        if !self.config.board.on {
            keys.board.clear();
        }
        if !self.config.replay.on {
            keys.replay.clear();
        }
        ui::set_keys(&keys, board::keys(&self.config.board));
        picker::configure(Some(self.config.motion.hold), None);
        island::configure(&self.config.island);
        island::set_pace(self.config.windows.speed);
        crate::fall::configure(&self.config.falling);
        widgets::configure(&self.config.widgets, self.config.island.hours24);
        dock::configure(&self.config.taskbar, &self.config.dock, self.config.island.hours24);
        crate::weather::place(&self.config.general.place);
        strip::configure(self.config.taskbar.music && !dock::shows_song(&self.config.dock));
        switcher::configure(&self.config.switcher);
        clips::configure(&self.config.clipboard);
        snip::configure(&self.config.snip);
        board::configure(&self.config.board);
        replay::configure(&self.config.replay);
        hours::configure(&self.config.hours);
        lyrics::configure(&self.config.lyrics);
        plugins::configure(&self.config.plugins);
        start::configure(&self.config.start, self.config.island.hours24);
        rules::configure(&self.config.rules);
        genie::configure(self.config.windows.curve);
        crate::wobble::configure(self.config.windows.wobble);
        scratch::configure(&self.config.scratch, self.config.windows.speed);
        tile::configure(&self.config.tiling, self.config.windows.speed);
        spaces::configure(&self.config.spaces, self.config.windows.speed);
        notes::configure(&self.config.notes);
        menu::configure(&self.config.menu);
        crate::again::set_key(&self.config.keys.again);
        handy::configure(&self.config.handy);
        overview::configure(self.config.overview.on);
        quick::configure(self.config.dock.quick);
        let pins = [&self.config.dock.pins, &self.config.start.pins].into_iter().find(|p| !p.is_empty()).cloned().unwrap_or_default();
        wheel::configure(&self.config.wheel, &pins, &self.config.keys.wheel);
        cursors::configure(&self.config.cursors);
        grab::configure(&self.config.grab);
        tap::configure(&self.config);
        update::keep(self.config.general.update);
        render::fit::configure(self.config.performance.fit);
    }

    /// Start the playlist whose time has come, once, so choosing another one
    /// by hand holds until the next.
    fn schedule(&mut self) {
        let w = &self.config.wallpaper;
        let due = times::due_now(&w.schedule, &self.config.general.place);
        if due == self.slot {
            return;
        }
        self.slot = due.clone();
        let Some((due, _)) = due.filter(|d| d.0.list != w.playing) else { return };
        self.config.wallpaper.playing = due.list;
        self.save();
        self.enter_playlist();
    }

    /// Switch to the chosen playlist where something else is showing.
    fn enter_playlist(&mut self) {
        let list = self.playable();
        if self.screens.iter().any(|s| !list.iter().any(|l| l == self.chosen(&s.id))) && !list.is_empty() {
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
            let was = self.chosen(&s.id).to_string();
            let here = library.iter().position(|l| *l == was);
            let jump = if shuffle && library.len() > 1 { random() % (library.len() - 1) } else { 0 };
            let count = library.len();
            let first = here.map_or(0, |i| i + 1) + jump;
            let playable = |l: &&String| source::resolve(l).is_ok();
            let next = if back {
                let before = self.history.iter().rposition(|h| h.0 == s.id).map(|i| self.history.remove(i).1);
                let last = here.unwrap_or(0) + count.saturating_sub(1);
                before
                    .filter(|b| *b != was && playable(&b))
                    .or_else(|| (0..count).map(|k| &library[(last + count - k) % count]).find(playable).cloned())
            } else {
                self.history.push((s.id.clone(), was));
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
            self.fail(format!("Settings could not be saved: {e:#}"));
        }
    }

    fn fail(&mut self, why: String) {
        (self.notice, self.failed) = (why, true);
    }

    fn handle(&mut self, c: Cmd) {
        if !matches!(c, Cmd::Report | Cmd::Downloaded(_) | Cmd::Slide(..) | Cmd::Adjust { save: false, .. } | Cmd::Property { save: false, .. }) {
            log::debug!("{c:?}");
            self.notice.clear();
            self.failed = false;
        }
        match c {
            Cmd::Set { source, monitor } => {
                if let Err(e) = source::resolve(&source) {
                    log::error!("{source}: {e:#}");
                    self.fail(format!("{e:#}"));
                } else {
                    self.rules.waive();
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
                Err(e) => self.fail(format!("{e:#}")),
            },
            Cmd::Remove(source) => {
                // Our own download; a wallpaper still on screen keeps its file.
                let w = &self.config.wallpaper;
                let used = w.default == source || w.monitors.values().any(|m| *m == source) || self.screens.iter().any(|s| s.source == source);
                let saved = shop::title(source.as_ref()).is_some();
                if !used && (saved || library::entry(source.as_ref()).is_some()) {
                    let _ = std::fs::remove_file(&source);
                }
                let made = std::path::Path::new(&source).parent() == Some(&source::scenes());
                if !used && (made || extras::ours(source.as_ref())) {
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
            Cmd::Extras(true) => extras::download(),
            Cmd::Extras(false) => extras::stop(),
            Cmd::Download(true) => library::download(),
            Cmd::Download(false) => library::stop(),
            Cmd::More => library::more(),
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
            Cmd::Sound(file) => {
                self.config.board.sounds = board::with(&self.config.board, file);
                self.share();
                self.save();
            }
            Cmd::Change(section, key, value) => {
                if let Err(e) = self.change(&section, &key, value, true) {
                    self.fail(format!("{e:#}"));
                }
            }
            Cmd::Slide(section, key, value) => {
                // The page has it already, and does not wait for an answer.
                if let Err(e) = self.change(&section, &key, value, false) {
                    log::debug!("{section}.{key}: {e:#}");
                }
                return;
            }
            Cmd::Autostart(on) => {
                if let Err(e) = platform::set_autostart(on) {
                    self.fail(format!("Could not change startup: {e:#}"));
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
                        self.fail(format!("{e:#}"));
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
                if let Some(p) = item.as_ref().ok().and_then(|i| i.media.props()) {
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
                let old = std::mem::take(&mut self.config);
                self.config.profiles = old.profiles;
                let old = old.wallpaper;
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
            Cmd::Next | Cmd::Step { .. } if self.rules.shows().is_some() => {
                self.notice = format!("While {} runs, its wallpaper stays", self.rules.app().unwrap_or_default());
            }
            Cmd::Next => self.step(false, None),
            Cmd::Step { back, at } => self.step(back, at),
            Cmd::Profile { name, how } => self.profile(&name, how),
            Cmd::SendLook => {
                let main = self.monitors.iter().find(|m| m.primary).map(|m| m.id.clone());
                crate::clips::put_text(&crate::gallery::mine(&self.config, main.as_deref()));
                crate::load::spawn(|| {
                    const PAGE: &str = "https://github.com/kagian2/rustpaper/issues/new?title=Look:%20&body=Name%3A%20%0AMade%20by%3A%20%0A%0APaste%20the%20look%20here%20(it%20is%20already%20copied)%3A%0A%0A";
                    if let Err(e) = crate::apps::open(PAGE, "") {
                        cmd::send(Cmd::Notice(format!("{e:#}")));
                    }
                });
            }
            Cmd::Pack { name, to } => {
                let look = name.as_ref().and_then(|n| profiles::find(&self.config, n)).unwrap_or_else(|| profiles::take(&self.config));
                let shown = self.monitors.iter().find(|m| m.primary).map(|m| self.config.source_for(&m.id).to_string()).unwrap_or_default();
                let config = self.config.clone();
                // A large wallpaper takes a while.
                crate::load::spawn(move || {
                    let to = std::path::PathBuf::from(to);
                    let title = name.unwrap_or_else(|| to.file_stem().unwrap_or_default().to_string_lossy().into_owned());
                    cmd::send(Cmd::Notice(match setup::export(&config, &title, &look, &shown, &to) {
                        Ok("") => "The setup is saved. Send the file to anyone with RustPaper.".into(),
                        Ok(but) => format!("The setup is saved, {but}"),
                        Err(e) => format!("{e:#}"),
                    }));
                });
            }
            Cmd::Setup { name, look, wallpaper } => {
                if let Some(w) = wallpaper {
                    self.config.wallpaper.library.push(w);
                }
                // The way back.
                let before = profiles::take(&self.config);
                self.config.profiles.insert("Before the last file".into(), before);
                let name = std::iter::once(name.clone()).chain((2..).map(|i| format!("{name} {i}"))).find(|n| !self.config.profiles.contains_key(n)).unwrap_or(name);
                self.config.profiles.insert(name.clone(), look);
                self.profile(&name, Keep::Use);
                self.notice = format!("{name} is in use. How it was before is saved under Setups.");
            }
            Cmd::Icon { app, file } => {
                self.config.icons.own.insert(app, file);
                self.save();
                self.share();
            }
            Cmd::Folder { path, look } => {
                self.config.folders.own.insert(path, look);
                self.save();
                self.share();
            }
            Cmd::Saver => self.cover(true, false),
            Cmd::Load => crate::load::report(),
            Cmd::Curtain => {
                self.cover(true, true);
                // Whatever is there instead, it has to lock.
                if !self.locked && !self.saver.as_ref().is_some_and(|c| c.curtain) {
                    let _ = unsafe { windows::Win32::System::Shutdown::LockWorkStation() };
                }
            }
            Cmd::Pick(at) => match self.deck(at) {
                Some(d) => picker::show(d),
                None => picker::cancel(),
            },
            Cmd::Take { source, monitor, back, covered } => {
                self.rules.waive();
                if self.screens.iter().any(|s| s.id == monitor) {
                    self.history.push((monitor.clone(), self.chosen(&monitor).to_string()));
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
                    self.fail(format!("{e:#}"));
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
                    self.config.profiles.values_mut().for_each(|p| profiles::moved(p, &old, &new));
                    let ruled = self.config.rules.apps.iter_mut().map(|r| &mut r.wallpaper);
                    let shown = w.monitors.values_mut().chain([&mut w.default]).chain(ruled);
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

    /// Without `save` a slider is still moving.
    fn change(&mut self, section: &str, key: &str, value: serde_json::Value, save: bool) -> Result<()> {
        let mut all = serde_json::to_value(&self.config)?;
        let part = all.get_mut(section).context("unknown setting")?;
        put(part, key, value)?;
        self.config = serde_json::from_value(all)?;
        self.share();
        if !save {
            self.sync();
            return Ok(());
        }
        self.save();
        if key == "playing" {
            self.enter_playlist();
        }
        if section == "wallpaper" && key == "fit" {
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
                let saved = shop::title(source.as_ref()).is_some();
                let author = extras::author(source.as_ref());
                let made = std::path::Path::new(source).parent() == Some(&source::scenes());
                let own = if made { "Made here" } else if author.is_some() { "Interactive" } else if saved { "MotionBGs" } else { "Yours" };
                json!({
                    "source": source,
                    // Taking it out of the library deletes the file.
                    "ours": ours.is_some() || saved || extras::ours(source.as_ref()),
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
        let [download, more] = library::progress();
        let coming = download.running || more.running;
        let screens: Vec<_> = self
            .screens
            .iter()
            .map(|s| {
                let (status, active) = match (&s.error, s.decision) {
                    (Some(e), _) => (e.clone(), false),
                    _ if s.source.is_empty() && coming => ("The first one is on its way".into(), false),
                    _ if s.source.is_empty() => ("No wallpaper yet, pick one below".into(), false),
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
                    "primary": self.monitors.iter().any(|m| m.primary && m.id == s.id),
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
                "download": download,
                "more": more,
                "overlay": crate::hud::status(),
                "extras": extras::progress(),
                "notes": notes::problem(),
                "menu": menu::problem(),
                "menu_first": menu::FIRST.map(|f| [f, crate::deeds::find(f).map_or("", |d| d.name)]),
                "classic": handy::classic(),
                "awake": handy::awake(),
                "packs": pack::list(),
                "tint": tint::report(),
                "fonts": fonts::report(&self.config.look),
                "folders": folders::report(&self.config.folders),
                "config": self.config,
                "paused": self.paused,
                "autostart": platform::autostart(),
                "guard": guard::installed(),
                "admin": crate::admin::on(),
                "icons_left": platform::icons_left(),
                "notice": self.notice,
                "failed": self.failed,
                "broken": config::BROKEN.load(std::sync::atomic::Ordering::SeqCst),
                "defaults": *DEFAULTS,
                "memory": ui::memory(),
                "asking": ui::asking(),
                "running": apps::running(),
                "deeds": crate::deeds::list(),
                "programs": crate::deeds::programs(),
                "program_files": crate::deeds::files(),
                "wheel": wheel::shown(),
                "sounds": board::list(),
                "outs": board::outs(),
                "replay": replay::status(),
                "hours": hours::report(),
                "plugins": plugins::list(),
                "plugin_actions": plugins::actions(),
                "dock_fits": dock::fits(),
                "tray": crate::tray::programs(),
                "taken": ui::taken_keys(),
                "apps": apps::installed(),
                "translucent": apps::translucent_runs(),
                "lights": lights::status(),
                "update": update::status(),
                "profiles": self.config.profiles.keys().collect::<Vec<_>>(),
                "gallery": crate::gallery::all(),
                "sun": times::today(&self.config.general.place),
                "ruled": self.rules.app(),
                "color": self.color.as_ref().and_then(|c| c.1).map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}")),
                "version": env!("CARGO_PKG_VERSION"),
                "themes": theme::list(),
                "skin": theme::page(),
            })
            .to_string(),
        );
    }
}

/// What the settings window goes back to.
static DEFAULTS: std::sync::LazyLock<serde_json::Value> =
    std::sync::LazyLock::new(|| serde_json::to_value(Config::default()).unwrap_or_default());

/// Set one key of a part of the settings, or, without a key, each one in `value`.
fn put(part: &mut serde_json::Value, key: &str, value: serde_json::Value) -> Result<()> {
    let all = match value {
        serde_json::Value::Object(all) if key.is_empty() => all,
        value => [(key.to_string(), value)].into_iter().collect(),
    };
    for (key, value) in all {
        *part.get_mut(&key).context("unknown setting")? = value;
    }
    Ok(())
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
    if w.drifts() {
        if let Some(at) = cursor {
            s.drift.aim(at, (s.area.w(), s.area.h()));
        }
        s.drift.step(now);
    }
    let taps = std::mem::take(&mut s.taps);
    w.frame(gpu, &Frame { time: s.clock, fps, cursor, drift: s.drift.at, taps: &taps, audio: &bands })?;
    let next = w.next();
    s.drawn = true;
    s.frames += 1;
    let step = 1.0 / fps as f64;
    let beat = (now.duration_since(epoch).as_secs_f64() / step + 0.5).floor() + 1.0;
    s.due = next.unwrap_or(epoch + Duration::from_secs_f64(beat * step));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_one_or_several_keys() {
        let mut part = json!({ "style": "off", "opacity": 45, "radius": 3 });
        put(&mut part, "opacity", json!(60)).unwrap();
        put(&mut part, "", json!({ "style": "dock", "radius": 0 })).unwrap();
        assert_eq!(part, json!({ "style": "dock", "opacity": 60, "radius": 0 }));
        assert!(put(&mut part, "new", json!(1)).is_err() && put(&mut part, "", json!(1)).is_err());
        // Objects are values too, like those of a widget.
        put(&mut part, "style", json!({ "on": true })).unwrap();
        assert_eq!(part["style"]["on"], true);
        assert!(DEFAULTS["look"]["accent"].is_string());
        // For looking at the settings page without the program.
        if let Ok(to) = std::env::var("RP_SHOTS") {
            std::fs::write(std::path::Path::new(&to).join("defaults.json"), DEFAULTS.to_string()).unwrap();
        }
    }
}
