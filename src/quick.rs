//! Quick settings: network, Bluetooth, sound, brightness and a few switches
//! in one panel above the dock. What takes long to find out or to change is
//! done by a second thread, so the panel opens at once and never waits.

use std::{
    collections::HashMap,
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::{
    Devices::Radios::*,
    Networking::Connectivity::NetworkInformation,
    Win32::{
        Devices::Display::*,
        Foundation::*,
        Graphics::{Direct2D::{Common::*, ID2D1Bitmap}, Gdi::*},
        System::{Com::*, Power::*, Registry::*, Shutdown::LockWorkStation, Threading::GetCurrentThreadId},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};
use windows_core::{HSTRING, PCWSTR, w};

use crate::{
    cmd::{self, Cmd},
    float::{self, Touch},
    icons::{self, Icon},
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform,
    popup::inside,
    start,
    status::{self, Device, Net, Status, Tune, Voice, Way},
    theme::{self, Skin},
    volume,
};

const WIDE: f32 = 348.0;
const EDGE: f32 = 14.0;
const GAP: f32 = 8.0;
const BIG: f32 = 60.0;
const LINE: f32 = 40.0;
const SMALL: f32 = 68.0;
const FOOT: f32 = 44.0;
/// Room for the dock below it, when that says nothing.
const ABOVE: f32 = 78.0;
/// The page for sound: its head, a device, one in an open list, a program.
const HEAD: f32 = 44.0;
const DEVICE: f32 = 44.0;
const ENTRY: f32 = 34.0;
const APP: f32 = 48.0;
/// More of them would not fit on a small screen.
const APPS: usize = 7;
const ENTRIES: usize = 8;

static ON: AtomicBool = AtomicBool::new(true);
static MIXER: AtomicBool = AtomicBool::new(false);
/// The page for sound is open, and the worker looks at that too.
static SOUNDS: AtomicBool = AtomicBool::new(false);
static ICONS: LazyLock<Mutex<HashMap<String, Icon>>> = LazyLock::new(Default::default);
static THREAD: AtomicU32 = AtomicU32::new(0);
static ASKED: AtomicU32 = AtomicU32::new(0);
static CLOSED: Mutex<Option<Instant>> = Mutex::new(None);

/// Icons look different now.
pub fn fresh() {
    ICONS.lock().unwrap().clear();
}

pub fn configure(on: bool) {
    ON.store(on, SeqCst);
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

/// Open it, or close it again. It is made when it is first wanted.
pub fn toggle() {
    static START: Once = Once::new();
    ASKED.fetch_add(1, SeqCst);
    START.call_once(|| {
        platform::keep("quick settings", run, || {});
    });
    wake();
}

/// Open it at the page for sound.
pub fn mixer() {
    MIXER.store(true, SeqCst);
    toggle();
}

/// From the wheel, where nobody waits for the answer.
pub fn turn_dark() {
    crate::load::spawn(|| {
        if let Err(e) = set_dark(!dark()) {
            log::warn!("dark mode: {e:#}");
        }
    });
}

/// From the sign in the dock, pressed at `since`. That press may have closed
/// the panel already, being one beside it.
pub fn from_dock(since: Instant) {
    let closed = *CLOSED.lock().unwrap();
    if closed.is_none_or(|c| c < since) {
        toggle();
    }
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// All it shows.
#[derive(Clone, PartialEq, Debug)]
struct Facts {
    status: Status,
    /// Its name.
    network: String,
    /// None without the hardware for it.
    wifi: Option<bool>,
    bluetooth: Option<bool>,
    loud: Option<u32>,
    quiet: bool,
    /// Percent, of the first monitor that can say.
    bright: Option<u32>,
    dark: bool,
    mic_off: bool,
    awake: bool,
    /// These only while the page for sound is open.
    voices: Vec<Voice>,
    outs: Vec<Device>,
    ins: Vec<Device>,
    mic: Option<u32>,
}

impl Default for Facts {
    fn default() -> Self {
        Self {
            status: status::NONE, network: String::new(), wifi: None, bluetooth: None, loud: None, quiet: false, bright: None, dark: true,
            mic_off: false, awake: false, voices: Vec::new(), outs: Vec::new(), ins: Vec::new(), mic: None,
        }
    }
}

static FACTS: LazyLock<Mutex<Facts>> = LazyLock::new(Default::default);
/// The PC may not fall asleep, nor turn its screens off.
static AWAKE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Network,
    Bluetooth,
    Sound,
    Loud,
    Bright,
    Switch(Switch),
    Lock,
    Settings,
    /// To the page for sound, and back.
    Mixer,
    Back,
    SoundSettings,
    /// The device in use, which opens the list, and one of that list.
    Device(Way),
    Entry(Way, usize),
    Mic,
    MicLoud,
    AppSign(usize),
    App(usize),
    /// Where it is heard.
    AppOut(usize),
}

impl Part {
    /// One drags along these.
    fn is_line(self) -> bool {
        matches!(self, Self::Loud | Self::Bright | Self::MicLoud | Self::App(_))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Switch {
    Dark,
    Mic,
    Awake,
    Night,
    Shot,
    Pause,
    Next,
    Project,
}

const SWITCHES: [(Switch, char, &str); 8] = [
    (Switch::Dark, '\u{E708}', "Dark mode"),
    (Switch::Mic, '\u{E720}', "Microphone"),
    (Switch::Awake, '\u{EC32}', "Stay awake"),
    (Switch::Night, '\u{F08C}', "Night light"),
    (Switch::Shot, '\u{E722}', "Screenshot"),
    (Switch::Pause, '\u{E769}', "Wallpaper"),
    (Switch::Next, '\u{E893}', "Next one"),
    (Switch::Project, '\u{EBC6}', "Project"),
];

enum Order {
    Look,
    Radio(RadioKind, bool),
    Loud(u32),
    Bright(u32),
    Dark(bool),
    MicLoud(u32),
    Voice(String, Tune),
    Choose(String),
    /// Where a program is heard.
    Send(String, String),
}

struct Quick {
    facts: Facts,
    over: Option<Part>,
    pressed: Option<Part>,
    /// The page for sound, and which list is open there.
    sounds: bool,
    list: Option<Way>,
    icons: HashMap<String, ID2D1Bitmap>,
}

impl Quick {
    fn lines(&self) -> Vec<Part> {
        [self.facts.loud.map(|_| Part::Loud), self.facts.bright.map(|_| Part::Bright)].into_iter().flatten().collect()
    }

    fn devices(&self, way: Way) -> &[Device] {
        let all = if way == Way::In { &self.facts.ins } else { &self.facts.outs };
        &all[..all.len().min(ENTRIES)]
    }

    /// Those with a line of their own; the first voice is the speakers.
    fn apps(&self) -> &[Voice] {
        let all = self.facts.voices.get(1..).unwrap_or_default();
        &all[..all.len().min(APPS)]
    }

    /// The page for sound: its parts, and how tall it is.
    fn sound_places(&self) -> (Vec<(Part, D2D_RECT_F)>, f32) {
        let inner = WIDE - 2.0 * EDGE;
        let mut all = vec![(Part::Back, rect(EDGE - 4.0, EDGE - 4.0, 32.0, 32.0)), (Part::SoundSettings, rect(WIDE - EDGE - 28.0, EDGE - 4.0, 32.0, 32.0))];
        let mut y = EDGE - 4.0 + HEAD - 4.0;
        for way in [Way::Out, Way::In] {
            all.push((Part::Device(way), rect(EDGE, y, inner, DEVICE)));
            y += DEVICE + 4.0;
            if self.list == Some(way) {
                for i in 0..self.devices(way).len() {
                    all.push((Part::Entry(way, i), rect(EDGE, y, inner, ENTRY)));
                    y += ENTRY;
                }
                y += 4.0;
            }
            let (sign, line, there) = match way {
                Way::Out => (Part::Sound, Part::Loud, self.facts.loud.is_some()),
                Way::In => (Part::Mic, Part::MicLoud, self.facts.mic.is_some()),
            };
            if there {
                all.push((sign, rect(EDGE, y + 4.0, 32.0, 32.0)));
                all.push((line, rect(EDGE + 38.0, y, inner - 38.0, LINE)));
                y += LINE;
            }
            y += 8.0;
        }
        y += 26.0;
        for i in 0..self.apps().len() {
            all.push((Part::AppSign(i), rect(EDGE, y + 8.0, 32.0, 32.0)));
            if self.apps()[i].file != status::SYSTEM {
                all.push((Part::AppOut(i), rect(WIDE - EDGE - 30.0, y + 19.0, 30.0, 30.0)));
            }
            all.push((Part::App(i), rect(EDGE + 38.0, y, inner - 72.0, APP)));
            y += APP;
        }
        if self.apps().is_empty() {
            y += 32.0;
        }
        (all, y + EDGE - 6.0)
    }

    fn tall(&self) -> f32 {
        if self.sounds {
            return self.sound_places().1;
        }
        EDGE + BIG + GAP + self.lines().len() as f32 * LINE + GAP + 2.0 * (SMALL + GAP) + FOOT
    }

    /// Every part and its place, from the corner of the panel.
    fn places(&self) -> Vec<(Part, D2D_RECT_F)> {
        if self.sounds {
            return self.sound_places().0;
        }
        let inner = WIDE - 2.0 * EDGE;
        let half = (inner - GAP) / 2.0;
        let mut all = vec![
            (Part::Network, rect(EDGE, EDGE, half, BIG)),
            (Part::Bluetooth, rect(EDGE + half + GAP, EDGE, half, BIG)),
        ];
        let mut y = EDGE + BIG + GAP;
        for l in self.lines() {
            if l == Part::Loud {
                all.push((Part::Sound, rect(EDGE, y + 4.0, 32.0, 32.0)));
            }
            // Beside the volume is the way to everything else about sound.
            let less = if l == Part::Loud { 36.0 } else { 0.0 };
            all.push((l, rect(EDGE + 38.0, y, inner - 38.0 - less, LINE)));
            if l == Part::Loud {
                all.push((Part::Mixer, rect(WIDE - EDGE - 32.0, y + 4.0, 32.0, 32.0)));
            }
            y += LINE;
        }
        y += GAP;
        let quarter = (inner - 3.0 * GAP) / 4.0;
        for (i, (s, ..)) in SWITCHES.iter().enumerate() {
            let (across, down) = ((i % 4) as f32, (i / 4) as f32);
            all.push((Part::Switch(*s), rect(EDGE + across * (quarter + GAP), y + down * (SMALL + GAP), quarter, SMALL)));
        }
        y += 2.0 * (SMALL + GAP);
        all.push((Part::Settings, rect(WIDE - EDGE - 32.0, y, 32.0, 32.0)));
        all.push((Part::Lock, rect(WIDE - EDGE - 68.0, y, 32.0, 32.0)));
        all
    }

    fn at(&self, x: f32, y: f32) -> Option<Part> {
        self.places().into_iter().find(|p| inside(p.1, x, y)).map(|p| p.0)
    }

    /// The line itself, and how far along a point is, in percent.
    fn track(r: D2D_RECT_F) -> D2D_RECT_F {
        rect(r.left, (r.top + r.bottom) / 2.0 - 3.0, r.right - r.left - 42.0, 6.0)
    }

    /// The one of a program has its name above it.
    fn track_of(part: Part, r: D2D_RECT_F) -> D2D_RECT_F {
        let t = Self::track(r);
        if matches!(part, Part::App(_)) { rect(t.left, r.top + 31.0, t.right - t.left, 6.0) } else { t }
    }

    fn along(&self, part: Part, x: f32) -> Option<u32> {
        let t = Self::track_of(part, self.places().into_iter().find(|p| p.0 == part)?.1);
        Some((((x - t.left) / (t.right - t.left)).clamp(0.0, 1.0) * 100.0).round() as u32)
    }

    fn is_on(&self, s: Switch) -> bool {
        match s {
            Switch::Dark => self.facts.dark,
            Switch::Mic => !self.facts.mic_off,
            Switch::Awake => self.facts.awake,
            _ => false,
        }
    }

    fn draw(&self, c: &Canvas) -> Result<()> {
        let skin = theme::skin(start::SHEET);
        let ground = rect(0.0, 0.0, WIDE, self.tall());
        c.pill(ground, 22.0, skin.base)?;
        c.outline(rect(0.5, 0.5, WIDE - 1.0, self.tall() - 1.0), 21.5, 1.0, skin.mark(0.1))?;
        let f = &self.facts;
        let line = |part: Part, r: D2D_RECT_F, to: u32, dull: bool| {
            let t = Self::track_of(part, r);
            c.pill(t, 3.0, skin.mark(0.14))?;
            let x = t.left + (t.right - t.left) * to as f32 / 100.0;
            c.pill(D2D_RECT_F { right: x.max(t.left + 6.0), ..t }, 3.0, if dull { skin.mark(0.3) } else { skin.accent })?;
            let size = if self.pressed == Some(part) { 16.0 } else { 14.0 };
            c.pill(rect(x - size / 2.0, t.top + 3.0 - size / 2.0, size, size), size / 2.0, skin.text)?;
            c.line(&to.to_string(), 12.0, 400, Align::Right, rect(r.right - 36.0, t.top + 3.0 - 10.0, 34.0, 20.0), skin.ink(0.62))
        };
        for (part, r) in self.places() {
            let over = self.over == Some(part);
            let down = self.pressed == Some(part);
            match part {
                Part::Network | Part::Bluetooth => {
                    let (sign, name, state, on) = if part == Part::Network {
                        let state = match (f.status.net, f.network.is_empty()) {
                            (Net::None, _) => "Not connected".into(),
                            (Net::Cable, true) => "Cable".into(),
                            (_, true) => "Connected".into(),
                            _ => f.network.clone(),
                        };
                        (f.status.symbols()[0], if matches!(f.status.net, Net::Wifi(_)) { "Wi-Fi" } else { "Network" }, state, f.status.net != Net::None)
                    } else {
                        let state = match f.bluetooth {
                            None => "Not on this PC",
                            Some(true) => "On",
                            Some(false) => "Off",
                        };
                        ('\u{E702}', "Bluetooth", state.to_string(), f.bluetooth == Some(true))
                    };
                    tile(c, &skin, r, 14.0, false, over, down)?;
                    let disc = rect(r.left + 11.0, r.top + 13.0, 34.0, 34.0);
                    let fill = if on { skin.accent } else { skin.mark(0.12) };
                    c.pill(disc, 17.0, fill)?;
                    c.glyph(sign, 15.0, disc, if on { skin.on(skin.accent) } else { skin.ink(0.7) })?;
                    let text = r.right - r.left - 64.0;
                    c.line(name, 13.0, 600, Align::Left, rect(r.left + 55.0, r.top + 12.0, text, 18.0), skin.text)?;
                    c.line(&state, 11.5, 400, Align::Left, rect(r.left + 55.0, r.top + 30.0, text, 17.0), skin.ink(0.62))?;
                }
                Part::Mixer | Part::Back | Part::SoundSettings => {
                    if over {
                        c.pill(r, 9.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    c.glyph(if part == Part::Back { '\u{E72B}' } else { '\u{E713}' }, 14.0, r, skin.ink(0.85))?;
                }
                Part::Device(way) => {
                    let open = self.list == Some(way);
                    tile(c, &skin, r, 12.0, false, over || open, down)?;
                    c.glyph(if way == Way::In { '\u{E720}' } else { '\u{E7F5}' }, 15.0, rect(r.left + 4.0, r.top, 32.0, DEVICE), skin.ink(0.9))?;
                    let wide = r.right - r.left - 38.0 - 36.0;
                    let all = self.devices(way);
                    let name = all.iter().find(|d| d.on).map_or(if way == Way::In { "No microphone" } else { "No speakers" }, |d| &d.name);
                    c.line(if way == Way::In { "Input" } else { "Output" }, 11.0, 400, Align::Left, rect(r.left + 38.0, r.top + 5.0, wide, 16.0), skin.ink(0.62))?;
                    c.line(name, 12.5, 600, Align::Left, rect(r.left + 38.0, r.top + 20.0, wide, 18.0), skin.text)?;
                    if !all.is_empty() {
                        c.glyph(if open { '\u{E70E}' } else { '\u{E70D}' }, 10.0, rect(r.right - 34.0, r.top, 32.0, DEVICE), skin.ink(0.75))?;
                    }
                }
                Part::Entry(way, i) => {
                    let d = &self.devices(way)[i];
                    if over {
                        c.pill(r, 9.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    if d.on {
                        c.glyph('\u{E73E}', 12.0, rect(r.left + 4.0, r.top, 32.0, ENTRY), skin.accent)?;
                    }
                    c.line(&d.name, 12.5, if d.on { 600 } else { 400 }, Align::Left, rect(r.left + 38.0, r.top, r.right - r.left - 48.0, ENTRY), skin.ink(0.94))?;
                }
                Part::Mic => {
                    if over {
                        c.pill(r, 9.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    c.glyph(if f.mic_off { '\u{F781}' } else { '\u{E720}' }, 15.0, r, skin.ink(if f.mic_off { 0.5 } else { 0.9 }))?;
                }
                Part::MicLoud => line(part, r, f.mic.unwrap_or(0), f.mic_off)?,
                Part::AppSign(i) => {
                    let v = &self.apps()[i];
                    if over {
                        c.pill(r, 9.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    let quiet = v.quiet || v.volume == 0;
                    match self.icons.get(&v.icon).filter(|_| !quiet) {
                        Some(b) => c.show(b, rect(r.left + 4.0, r.top + 4.0, 24.0, 24.0), 1.0),
                        None => c.glyph(if quiet { '\u{E74F}' } else { '\u{E767}' }, 15.0, r, skin.ink(if quiet { 0.5 } else { 0.9 }))?,
                    }
                }
                Part::AppOut(_) => {
                    if over {
                        c.pill(r, 8.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    c.glyph('\u{E7F5}', 12.0, r, skin.ink(if over { 0.9 } else { 0.5 }))?;
                }
                Part::App(i) => {
                    let v = &self.apps()[i];
                    let ink = skin.ink(if v.quiet { 0.55 } else { 0.94 });
                    let out = f.outs.iter().find(|d| !v.out.is_empty() && d.id == v.out).map(|d| d.name.split(" (").next().unwrap_or(&d.name));
                    let text = out.map_or(v.name.clone(), |o| format!("{}  \u{2192}  {o}", v.name));
                    c.line(&text, 12.5, 400, Align::Left, rect(r.left, r.top + 7.0, r.right - r.left - 42.0, 18.0), ink)?;
                    line(part, r, v.volume, v.quiet)?;
                }
                Part::Sound => {
                    if over {
                        c.pill(r, 9.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    c.glyph(if f.quiet || f.loud == Some(0) { '\u{E74F}' } else { '\u{E767}' }, 15.0, r, skin.ink(if f.quiet { 0.5 } else { 0.9 }))?;
                }
                Part::Loud | Part::Bright => {
                    let to = if part == Part::Loud { f.loud } else { f.bright }.unwrap_or(0);
                    if part == Part::Bright {
                        c.glyph('\u{E706}', 15.0, rect(EDGE, r.top + 4.0, 32.0, 32.0), skin.ink(0.9))?;
                    }
                    line(part, r, to, part == Part::Loud && f.quiet)?;
                }
                Part::Switch(s) => {
                    let (_, sign, name) = SWITCHES[SWITCHES.iter().position(|x| x.0 == s).unwrap_or(0)];
                    let on = self.is_on(s);
                    tile(c, &skin, r, 12.0, on, over, down)?;
                    let ink = if on { skin.on(skin.accent) } else { skin.ink(0.9) };
                    let sign = if s == Switch::Mic && !on { '\u{F781}' } else { sign };
                    c.glyph(sign, 17.0, rect(r.left, r.top + 11.0, r.right - r.left, 24.0), ink)?;
                    c.line(name, 11.0, 400, Align::Center, rect(r.left + 2.0, r.top + 40.0, r.right - r.left - 4.0, 18.0), if on { ink } else { skin.ink(0.72) })?;
                }
                Part::Lock | Part::Settings => {
                    if over {
                        c.pill(r, 9.0, skin.mark(if down { 0.14 } else { 0.08 }))?;
                    }
                    c.glyph(if part == Part::Lock { '\u{E72E}' } else { '\u{E713}' }, 14.0, r, skin.ink(0.8))?;
                }
            }
        }
        if self.sounds {
            c.line("Sound", 14.0, 600, Align::Center, rect(EDGE + 40.0, EDGE - 4.0, WIDE - 2.0 * EDGE - 80.0, 32.0), skin.text)?;
            let below = self.sound_places();
            let top = below.0.iter().find(|p| p.0 == Part::AppSign(0)).map_or(below.1 - EDGE + 6.0 - 32.0, |p| p.1.top - 8.0);
            c.line("Apps", 11.5, 600, Align::Left, rect(EDGE + 4.0, top - 24.0, 200.0, 18.0), skin.ink(0.62))?;
            if self.apps().is_empty() {
                c.line("Nothing is playing sound", 12.5, 400, Align::Left, rect(EDGE + 4.0, top, 280.0, 24.0), skin.ink(0.62))?;
            }
            return Ok(());
        }
        let foot = match f.status.battery {
            Some((p, true)) => format!("{p}%, charging"),
            Some((p, false)) => format!("{p}% battery"),
            None => "Plugged in".into(),
        };
        c.line(&foot, 12.0, 400, Align::Left, rect(EDGE + 4.0, self.tall() - FOOT, 180.0, 32.0), skin.ink(0.62))
    }
}

fn tile(c: &Canvas, skin: &Skin, r: D2D_RECT_F, radius: f32, on: bool, over: bool, down: bool) -> Result<()> {
    let k = if down { 0.13 } else if over { 0.1 } else { 0.06 };
    c.pill(r, radius, if on { faded(skin.accent, if down { 0.8 } else if over { 0.9 } else { 1.0 }) } else { skin.mark(k) })
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper quick settings"), false)?;
    let (send, orders) = channel();
    crate::load::spawn(move || worker(orders));
    let mut device = None;
    loop {
        if ASKED.swap(0, SeqCst) % 2 == 1 {
            let done = session(hwnd, &send, &mut device);
            SOUNDS.store(false, SeqCst);
            float::show(hwnd, false);
            if let Err(e) = done {
                log::warn!("quick settings: {e:#}");
            }
            float::touches();
            continue;
        }
        platform::rest(u32::MAX);
        float::touches();
    }
}

fn session(hwnd: HWND, send: &Sender<Order>, device: &mut Option<windows::Win32::Graphics::Direct3D11::ID3D11Device>) -> Result<()> {
    let began = Instant::now();
    let sounds = MIXER.swap(false, SeqCst);
    SOUNDS.store(sounds, SeqCst);
    let _ = send.send(Order::Look);
    let mut q = Quick { facts: FACTS.lock().unwrap().clone(), over: None, pressed: None, sounds, list: None, icons: HashMap::new() };
    let (m, k) = float::main_monitor();
    let above = crate::dock::height().map_or(ABOVE * k, |h| h as f32 + 12.0 * k) as i32;
    let place = |q: &Quick| {
        let (w, h) = ((WIDE * k).ceil() as i32, (q.tall() * k).ceil() as i32);
        let (x, y, gap) = (m.r - w - (12.0 * k) as i32, (m.b - h - above).max(m.t + 8), (12.0 * k) as i32);
        // Beside a bar that is not at the bottom.
        match crate::dock::side() {
            Some((crate::config::Edge::Top, high)) => (x, m.t + high + gap, w, h),
            Some((crate::config::Edge::Left, high)) => (m.l + high + gap, y, w, h),
            Some((crate::config::Edge::Right, high)) => (x - high, y, w, h),
            _ => (x, y, w, h),
        }
    };
    let mut at = place(&q);
    let put = |p: (i32, i32, i32, i32)| unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), p.0, p.1, p.2, p.3, SWP_NOACTIVATE) };
    put(at)?;
    let mut layer = Layer::new(paint::warm(device)?, hwnd, (at.2 as u32, at.3 as u32), k)?;
    layer.pose(1.0, 0.0, 0.0)?;
    layer.canvas.frame(|| q.draw(&layer.canvas))?;
    float::show(hwnd, true);
    let mut seen = Spring { to: 1.0, ..Spring::new(0.0) };
    layer.rise(seen, 16.0 * k)?;
    log::debug!("quick settings: there after {:?}", began.elapsed());
    let mut looked = Instant::now();
    // The press that opened it is no press beside it.
    let mut was_down = true;
    let mut last_sent = Instant::now();
    let mut close = false;
    while !close {
        platform::rest(if q.pressed.is_some() { 8 } else { 40 });
        let mut redraw = false;
        for t in float::touches() {
            let unit = |x: i32, y: i32| (x as f32 / k, y as f32 / k);
            match t {
                Touch::Right => {}
                Touch::Move(x, y) => {
                    let (x, y) = unit(x, y);
                    if let Some(p) = q.pressed.filter(|p| p.is_line()) {
                        redraw |= tune(&mut q, p, x, send, &mut last_sent, false);
                    } else {
                        let over = q.at(x, y);
                        redraw |= over != std::mem::replace(&mut q.over, over);
                    }
                }
                Touch::Down(x, y) => {
                    let (x, y) = unit(x, y);
                    q.pressed = q.at(x, y);
                    if let Some(p) = q.pressed.filter(|p| p.is_line()) {
                        tune(&mut q, p, x, send, &mut last_sent, true);
                        unsafe { SetCapture(hwnd) };
                    }
                    redraw = true;
                }
                Touch::Up(x, y) => {
                    let (x, y) = unit(x, y);
                    let was = q.pressed.take();
                    match was {
                        Some(p) if p.is_line() => {
                            tune(&mut q, p, x, send, &mut last_sent, true);
                            let _ = unsafe { ReleaseCapture() };
                        }
                        Some(p) if q.at(x, y) == Some(p) => close |= press(&mut q, p, send),
                        _ => {}
                    }
                    redraw = true;
                }
                Touch::Wheel(by) if q.over.is_some_and(|p| p.is_line() && p != Part::Loud) => {
                    let part = q.over.unwrap_or(Part::Loud);
                    if let Some(v) = value(&mut q, part) {
                        let to = (*v as i32 + by * 4).clamp(0, 100) as u32;
                        change(&mut q, part, to, send);
                        last_sent = Instant::now();
                        redraw = true;
                    }
                }
                Touch::Wheel(by) => {
                    if let Some(v) = q.facts.loud {
                        let to = (v as i32 + by * 4).clamp(0, 100) as u32;
                        (q.facts.loud, q.facts.quiet) = (Some(to), false);
                        let _ = send.send(Order::Loud(to));
                        redraw = true;
                    }
                }
                Touch::Leave => redraw |= q.over.take().is_some(),
            }
        }
        // A click elsewhere is a click elsewhere, and Escape needs no keyboard
        // of our own.
        let down = float::held(VK_LBUTTON) || float::held(VK_RBUTTON);
        if down && !was_down && platform::cursor().is_some_and(|(x, y)| unsafe { WindowFromPoint(POINT { x, y }) } != hwnd) {
            close = true;
        }
        was_down = down;
        close |= float::held(VK_ESCAPE) || ASKED.swap(0, SeqCst) % 2 == 1 || crate::ui::away();
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            let _ = send.send(Order::Look);
        }
        let new = FACTS.lock().unwrap().clone();
        if q.pressed.is_none() && last_sent.elapsed() > Duration::from_millis(600) && new != q.facts {
            q.facts = new;
            redraw = true;
        }
        if q.sounds {
            for (file, icon) in ICONS.lock().unwrap().iter() {
                if !q.icons.contains_key(file)
                    && let Ok(b) = layer.canvas.bitmap(&icon.px, icon.w, icon.h)
                {
                    q.icons.insert(file.clone(), b);
                    redraw = true;
                }
            }
        }
        if !close && place(&q) != at {
            at = place(&q);
            put(at)?;
            layer.resize((at.2 as u32, at.3 as u32))?;
            redraw = true;
        }
        if redraw && !close {
            layer.canvas.frame(|| q.draw(&layer.canvas))?;
        }
    }
    *CLOSED.lock().unwrap() = Some(Instant::now());
    seen = Spring { to: 0.0, ..Spring::new(1.0) };
    let long = layer.rise_at(seen, 10.0 * k, 1.8)?;
    std::thread::sleep(Duration::from_secs_f32(long.min(0.3)));
    Ok(())
}

/// The hand moved one of the lines.
fn tune(q: &mut Quick, part: Part, x: f32, send: &Sender<Order>, last: &mut Instant, now: bool) -> bool {
    let Some(to) = q.along(part, x) else { return false };
    let Some(old) = value(q, part) else { return false };
    let new = std::mem::replace(old, to) != to;
    // Monitors take their time for each step.
    let pace = Duration::from_millis(if part == Part::Bright { 90 } else { 15 });
    if now || new && last.elapsed() > pace {
        *last = Instant::now();
        change(q, part, to, send);
    }
    new
}

/// What a line shows.
fn value(q: &mut Quick, part: Part) -> Option<&mut u32> {
    match part {
        Part::Loud => q.facts.loud.as_mut(),
        Part::Bright => q.facts.bright.as_mut(),
        Part::MicLoud => q.facts.mic.as_mut(),
        Part::App(i) => q.facts.voices.get_mut(i + 1).map(|v| &mut v.volume),
        _ => None,
    }
}

fn change(q: &mut Quick, part: Part, to: u32, send: &Sender<Order>) {
    if let Some(v) = value(q, part) {
        *v = to;
    }
    let order = match part {
        Part::Loud => {
            q.facts.quiet = false;
            Order::Loud(to)
        }
        Part::MicLoud => Order::MicLoud(to),
        Part::App(i) => {
            let Some(v) = q.facts.voices.get_mut(i + 1) else { return };
            v.quiet = false;
            Order::Voice(v.file.clone(), Tune::To(to))
        }
        _ => Order::Bright(to),
    };
    let _ = send.send(order);
}

/// True if that closes the panel.
fn press(q: &mut Quick, part: Part, send: &Sender<Order>) -> bool {
    let open = |what: &str| {
        icons::launch(what);
        true
    };
    let f = &mut q.facts;
    match part {
        Part::Network if f.wifi.is_some() => open("ms-availablenetworks:"),
        Part::Network => open("ms-settings:network-status"),
        Part::Bluetooth => match f.bluetooth {
            Some(on) => {
                f.bluetooth = Some(!on);
                let _ = send.send(Order::Radio(RadioKind::Bluetooth, !on));
                false
            }
            None => open("ms-settings:bluetooth"),
        },
        Part::Sound => {
            f.quiet = !f.quiet;
            status::tune(&[String::new()], Tune::Quiet);
            false
        }
        Part::Loud | Part::Bright | Part::MicLoud | Part::App(_) => false,
        Part::Mixer | Part::Back => {
            (q.sounds, q.list, q.over) = (part == Part::Mixer, None, None);
            SOUNDS.store(q.sounds, SeqCst);
            let _ = send.send(Order::Look);
            false
        }
        Part::SoundSettings => open("ms-settings:sound"),
        Part::Device(way) => {
            q.list = Some(way).filter(|w| q.list != Some(*w) && !q.devices(way).is_empty());
            false
        }
        Part::Entry(way, i) => {
            let all = if way == Way::In { &mut f.ins } else { &mut f.outs };
            if let Some(id) = all.get(i).map(|d| d.id.clone()) {
                all.iter_mut().for_each(|d| d.on = d.id == id);
                let _ = send.send(Order::Choose(id));
            }
            q.list = None;
            false
        }
        Part::Mic => {
            f.mic_off = !f.mic_off;
            volume::toggle_mic();
            false
        }
        Part::AppOut(i) => {
            let Some(v) = f.voices.get(i + 1) else { return false };
            let now = f.outs.iter().position(|d| d.id == v.out);
            let tick = |on| if on { '\u{E73E}' } else { ' ' };
            let mut rows = vec![crate::files::Row { sign: '\u{E767}', text: format!("Hear {} on", v.name), off: true }];
            rows.push(crate::files::Row { sign: tick(now.is_none()), text: "The same as the others".into(), off: false });
            rows.extend(f.outs.iter().enumerate().map(|(i, d)| crate::files::Row { sign: tick(now == Some(i)), text: d.name.clone(), off: false }));
            let (file, ids, send) = (v.file.clone(), f.outs.iter().map(|d| d.id.clone()).collect::<Vec<_>>(), send.clone());
            crate::files::ask(crate::platform::cursor().unwrap_or_default(), rows, move |i| {
                let id = i.checked_sub(2).and_then(|i| ids.get(i)).cloned().unwrap_or_default();
                let _ = send.send(Order::Send(file, id));
            });
            false
        }
        Part::AppSign(i) => {
            if let Some(v) = f.voices.get_mut(i + 1) {
                v.quiet = !v.quiet;
                let _ = send.send(Order::Voice(v.file.clone(), Tune::Quiet));
            }
            false
        }
        Part::Lock => {
            let _ = unsafe { LockWorkStation() };
            true
        }
        Part::Settings => open("ms-settings:"),
        Part::Switch(s) => match s {
            Switch::Dark => {
                f.dark = !f.dark;
                let _ = send.send(Order::Dark(f.dark));
                false
            }
            Switch::Mic => {
                f.mic_off = !f.mic_off;
                volume::toggle_mic();
                false
            }
            Switch::Awake => {
                f.awake = !f.awake;
                stay_awake(f.awake);
                false
            }
            Switch::Night => open("ms-settings:nightlight"),
            Switch::Shot => {
                crate::deeds::run("shot");
                true
            }
            Switch::Pause => {
                cmd::send(Cmd::Pause(None));
                false
            }
            Switch::Next => {
                cmd::send(Cmd::Step { back: false, at: None });
                false
            }
            Switch::Project => open("ms-settings-displays-topology:projection"),
        },
    }
}

/// Windows counts it for the thread that asks, and this one stays.
fn stay_awake(on: bool) {
    AWAKE.store(on, SeqCst);
    let more = if on { ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { EXECUTION_STATE(0) };
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | more) };
}

const LOOKS: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");

fn dark() -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, LOOKS, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) };
    r.is_ok() && v == 0
}

fn set_dark(on: bool) -> Result<()> {
    let v = (!on) as u32;
    unsafe {
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            RegSetKeyValueW(HKEY_CURRENT_USER, LOOKS, name, REG_DWORD.0, Some(&v as *const _ as _), 4).ok()?;
        }
        let what = HSTRING::from("ImmersiveColorSet");
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(what.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None);
    }
    Ok(())
}

fn radios() -> Vec<(RadioKind, Radio)> {
    let all = Radio::GetRadiosAsync().and_then(|a| a.join());
    all.map(|v| v.into_iter().filter_map(|r| Some((r.Kind().ok()?, r))).collect()).unwrap_or_default()
}

/// Do something with every monitor that can be talked to.
fn monitors(mut each: impl FnMut(HANDLE) -> bool) {
    for m in platform::monitors() {
        unsafe {
            let h = MonitorFromPoint(POINT { x: m.rect.l, y: m.rect.t }, MONITOR_DEFAULTTONEAREST);
            let mut n = 0;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n).is_err() || n == 0 {
                continue;
            }
            let mut all = vec![PHYSICAL_MONITOR::default(); n as usize];
            if GetPhysicalMonitorsFromHMONITOR(h, &mut all).is_err() {
                continue;
            }
            let done = all.iter().any(|p| each(p.hPhysicalMonitor));
            let _ = DestroyPhysicalMonitors(&all);
            if done {
                return;
            }
        }
    }
}

fn read_bright() -> Option<u32> {
    let mut found = None;
    monitors(|h| {
        let (mut low, mut now, mut high) = (0, 0, 0);
        if unsafe { GetMonitorBrightness(h, &mut low, &mut now, &mut high) } != 0 && high > low {
            found = Some((now.saturating_sub(low) * 100 + (high - low) / 2) / (high - low));
        }
        found.is_some()
    });
    found
}

fn set_bright(to: u32) {
    monitors(|h| {
        let (mut low, mut now, mut high) = (0, 0, 0);
        unsafe {
            if GetMonitorBrightness(h, &mut low, &mut now, &mut high) != 0 && high > low {
                SetMonitorBrightness(h, low + to * (high - low) / 100);
            }
        }
        false
    });
}

/// Only the same program's older place is out of date.
fn same_voice(a: &Order, b: &Order) -> bool {
    match (a, b) {
        (Order::Voice(a, how), Order::Voice(b, _)) => a == b && !matches!(how, Tune::Quiet),
        _ => true,
    }
}

fn worker(orders: Receiver<Order>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // Asking monitors takes a tenth of a second, and it seldom changes.
    let mut bright: Option<(Instant, Option<u32>)> = None;
    while let Ok(first) = orders.recv() {
        // Only the last place of a line counts.
        let mut all = vec![first];
        while let Ok(o) = orders.try_recv() {
            if all.last().is_some_and(|l| std::mem::discriminant(l) == std::mem::discriminant(&o) && !matches!(o, Order::Radio(..) | Order::Voice(_, Tune::Quiet) | Order::Choose(_) | Order::Send(..)) && same_voice(l, &o)) {
                all.pop();
            }
            all.push(o);
        }
        for o in all {
            let done = match o {
                Order::Look => Ok(()),
                Order::Loud(to) => {
                    status::tune(&[String::new()], Tune::To(to));
                    Ok(())
                }
                Order::Bright(to) => {
                    set_bright(to);
                    bright = Some((Instant::now(), Some(to)));
                    Ok(())
                }
                Order::MicLoud(to) => status::set_mic_level(to).map_err(Into::into),
                Order::Voice(file, how) => {
                    status::tune(&[file], how);
                    Ok(())
                }
                Order::Choose(id) => status::choose(&id).context("choosing the sound device"),
                Order::Send(file, id) => status::send(&file, &id).context("sending a program to another device"),
                Order::Dark(on) => set_dark(on),
                Order::Radio(kind, on) => (|| {
                    let r = radios().into_iter().find(|r| r.0 == kind).context("no such radio")?.1;
                    let state = if on { RadioState::On } else { RadioState::Off };
                    let answer = r.SetStateAsync(state)?.join()?;
                    anyhow::ensure!(answer == RadioAccessStatus::Allowed, "Windows did not allow it: {answer:?}");
                    Ok(())
                })(),
            };
            if let Err(e) = done {
                log::warn!("quick settings: {e:#}");
            }
        }
        if bright.is_none_or(|b| b.0.elapsed() > Duration::from_secs(30)) {
            bright = Some((Instant::now(), read_bright()));
        }
        let r = radios();
        let radio = |k: RadioKind| r.iter().find(|r| r.0 == k).and_then(|r| Some(r.1.State().ok()? == RadioState::On));
        let voices = status::voices();
        let voice = voices.iter().find(|v| v.file.is_empty()).cloned();
        let sounds = SOUNDS.load(SeqCst);
        if sounds {
            for v in voices.iter().filter(|v| v.icon.contains('\\')) {
                if !ICONS.lock().unwrap().contains_key(&v.icon)
                    && let Ok(i) = icons::load(&v.icon, 48)
                {
                    ICONS.lock().unwrap().insert(v.icon.clone(), i);
                }
            }
        }
        let devices = |way| if sounds { status::devices(way) } else { Vec::new() };
        let new = Facts {
            status: status::read(),
            network: NetworkInformation::GetInternetConnectionProfile().and_then(|p| p.ProfileName()).map(|n| n.to_string()).unwrap_or_default(),
            wifi: radio(RadioKind::WiFi),
            bluetooth: radio(RadioKind::Bluetooth),
            loud: voice.as_ref().map(|v| v.volume),
            quiet: voice.is_some_and(|v| v.quiet),
            bright: bright.and_then(|b| b.1),
            dark: dark(),
            mic_off: volume::now().mic_off,
            awake: AWAKE.load(SeqCst),
            outs: devices(Way::Out),
            ins: devices(Way::In),
            mic: sounds.then(status::mic_level).flatten(),
            voices: if sounds { voices } else { Vec::new() },
        };
        *FACTS.lock().unwrap() = new;
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Quick {
        let status = Status { volume: Some(45), net: Net::Wifi(4), battery: None };
        let facts = Facts { status, network: "Lighthouse".into(), wifi: Some(true), bluetooth: Some(true), loud: Some(45), bright: Some(70), ..Default::default() };
        Quick { facts, over: Some(Part::Switch(Switch::Shot)), pressed: None, sounds: false, list: None, icons: HashMap::new() }
    }

    #[test]
    fn everything_has_its_own_place() {
        for (loud, bright) in [(Some(5), Some(5)), (None, Some(5)), (None, None)] {
            let mut q = example();
            (q.facts.loud, q.facts.bright) = (loud, bright);
            let all = q.places();
            for (i, (p, a)) in all.iter().enumerate() {
                assert!(a.left >= EDGE - 0.1 && a.right <= WIDE - EDGE + 0.1 && a.bottom <= q.tall(), "{p:?}");
                assert_eq!(q.at((a.left + a.right) / 2.0, (a.top + a.bottom) / 2.0), Some(*p));
                for (o, b) in &all[i + 1..] {
                    assert!(a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top, "{p:?} lies on {o:?}");
                }
            }
        }
    }

    fn sounds() -> Quick {
        let voice = |name: &str, volume, quiet| Voice { name: name.into(), file: name.into(), icon: String::new(), volume, quiet, out: String::new() };
        let device = |name: &str, on| Device { id: name.into(), name: name.into(), on };
        let mut q = example();
        (q.sounds, q.over, q.list) = (true, None, Some(Way::In));
        q.facts.voices = vec![voice("", 45, false), voice("Discord", 80, false), voice("Minecraft", 60, false), Voice { out: "Monitor".into(), ..voice("Spotify", 35, false) }, voice("System sounds", 100, false)];
        q.facts.outs = vec![device("Headphones (USB)", true), device("Monitor", false)];
        q.facts.ins = vec![device("Microphone (USB)", true), device("Headset microphone", false), device("Webcam", false)];
        q.facts.mic = Some(72);
        q
    }

    #[test]
    fn the_page_for_sound_has_a_place_for_everything() {
        for (list, apps) in [(None, 5), (Some(Way::In), 5), (Some(Way::Out), 1), (None, 0)] {
            let mut q = sounds();
            q.list = list;
            q.facts.voices.truncate(apps);
            let all = q.places();
            for (i, (p, a)) in all.iter().enumerate() {
                assert!(a.left >= EDGE - 4.1 && a.right <= WIDE - EDGE + 4.1 && a.bottom <= q.tall(), "{p:?}");
                assert_eq!(q.at((a.left + a.right) / 2.0, (a.top + a.bottom) / 2.0), Some(*p));
                assert!(all[i + 1..].iter().all(|(_, b)| a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top), "{p:?}");
            }
        }
    }

    #[test]
    fn programs_are_told_apart() {
        let mut q = sounds();
        let (send, orders) = channel();
        change(&mut q, Part::App(2), 50, &send);
        assert!(matches!(orders.recv().unwrap(), Order::Voice(f, Tune::To(50)) if f == "Spotify"));
        assert!((q.facts.voices[3].volume, q.facts.voices[3].quiet) == (50, false));
        press(&mut q, Part::Entry(Way::In, 2), &send);
        assert!(matches!(orders.recv().unwrap(), Order::Choose(id) if id == "Webcam"));
        assert!(q.facts.ins[2].on && !q.facts.ins[0].on && q.list.is_none());
    }

    #[test]
    fn a_line_goes_from_none_to_all() {
        let q = example();
        assert_eq!((q.along(Part::Loud, 0.0), q.along(Part::Bright, 999.0)), (Some(0), Some(100)));
    }

    #[test]
    #[ignore]
    fn picture_of_quick_settings() {
        theme::wear();
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let q = example();
        let c = Canvas::bare(paint::device().unwrap(), ((WIDE * 3.0) as u32, (q.tall() * 3.0) as u32), 3.0).unwrap();
        c.frame(|| q.draw(&c)).unwrap();
        c.snapshot().unwrap().save(dir.join("quick.png")).unwrap();
        for (name, list) in [("sound", None), ("sound_list", Some(Way::In))] {
            let mut q = sounds();
            (q.list, q.over) = (list, Some(Part::AppSign(1)));
            let c = Canvas::bare(paint::device().unwrap(), ((WIDE * 3.0) as u32, (q.tall() * 3.0) as u32), 3.0).unwrap();
            c.frame(|| q.draw(&c)).unwrap();
            c.snapshot().unwrap().save(dir.join(format!("quick_{name}.png"))).unwrap();
        }
    }

    /// What this PC says.
    #[test]
    #[ignore]
    fn reads_this_pc() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let t = Instant::now();
        println!("radios {:?} in {:?}", radios().iter().map(|r| (r.0, r.1.State())).collect::<Vec<_>>(), t.elapsed());
        let t = Instant::now();
        println!("bright {:?} in {:?}, dark {}, {:?}", read_bright(), t.elapsed(), dark(), status::read());
        println!("out {:?}\nin {:?} at {:?}, {:?}", status::devices(Way::Out), status::devices(Way::In), status::mic_level(), status::voices().iter().map(|v| v.name.clone()).collect::<Vec<_>>());
    }
}
