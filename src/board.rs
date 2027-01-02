//! A soundboard: short sounds on a small panel, on keys and on the app wheel.
//!
//! One hears them oneself. For friends to hear them as well, they are mixed
//! with the microphone into a virtual cable, if the user has one: RustPaper
//! brings no driver. The microphone is only open while that is turned on.

use std::{
    collections::{HashMap, VecDeque},
    f32::consts::TAU,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::Dwm::DwmFlush,
    System::{Com::*, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{
    config::{self, Sound},
    float::{self, Touch},
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform,
    sound::{self, RATE},
    start,
    status::{self, Device, Way},
    tap, theme, toast,
};

/// Before the name of a sound, among those of programs.
pub const MARK: &str = "sound:";
/// Seconds.
const LONGEST: u32 = 60;

/// Those RustPaper makes itself, so everybody may use them: file and name.
pub const OWN: [(&str, &str); 6] =
    [("*horn", "Air horn"), ("*boom", "Boom"), ("*drums", "Ba dum tss"), ("*fail", "Sad trombone"), ("*ding", "Ding"), ("*wrong", "Wrong")];

static NOW: Mutex<Option<config::Board>> = Mutex::new(None);
static ON: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);

/// A sound while it plays.
struct Voice {
    name: String,
    all: Arc<Vec<f32>>,
    at: usize,
    loud: f32,
}

/// For the user, and for friends.
static EARS: Mutex<Vec<Voice>> = Mutex::new(Vec::new());
static FRIENDS: Mutex<Vec<Voice>> = Mutex::new(Vec::new());
static PLAYING: AtomicBool = AtomicBool::new(false);
static SENDING: AtomicBool = AtomicBool::new(false);
static KEPT: LazyLock<Mutex<HashMap<String, Arc<Vec<f32>>>>> = LazyLock::new(Default::default);

fn settings() -> config::Board {
    NOW.lock().unwrap().clone().unwrap_or_default()
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

pub fn configure(c: &config::Board) {
    let new = Some(c.clone());
    if std::mem::replace(&mut *NOW.lock().unwrap(), new.clone()) == new {
        return;
    }
    ON.store(c.on, SeqCst);
    KEPT.lock().unwrap().retain(|f, _| c.on && c.sounds.iter().any(|s| s.file == *f));
    if !c.on {
        stop();
    } else if !c.send.is_empty() && !SENDING.swap(true, SeqCst) {
        crate::load::spawn(|| {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let mut told = String::new();
            loop {
                let c = settings();
                if !c.on || c.send.is_empty() {
                    break;
                }
                if let Err(e) = send(&c.send) {
                    // Headphones that come and go are nothing to talk about each time.
                    let e = format!("{e:#}");
                    if e != told {
                        log::warn!("soundboard for friends: {e}");
                        told = e;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            SENDING.store(false, SeqCst);
        });
    }
}

/// The sounds with a key of their own.
pub fn keys(c: &config::Board) -> Vec<(String, String)> {
    let all = c.sounds.iter().filter(|s| c.on && !s.key.is_empty());
    all.map(|s| (s.name.clone(), s.key.clone())).collect()
}

/// All of them, the way the app wheel names them.
pub fn list() -> Vec<(String, String)> {
    settings().sounds.iter().filter(|_| on()).map(|s| (format!("{MARK}{}", s.name), s.name.clone())).collect()
}

fn read(file: &str) -> Result<Arc<Vec<f32>>> {
    if let Some(all) = KEPT.lock().unwrap().get(file) {
        return Ok(all.clone());
    }
    let all = Arc::new(if file.starts_with('*') { make(file) } else { sound::decode(&PathBuf::from(file), LONGEST)? });
    KEPT.lock().unwrap().insert(file.into(), all.clone());
    Ok(all)
}

/// Whether a file can be played.
pub fn check(file: &str) -> Result<()> {
    let all = sound::decode(&PathBuf::from(file), LONGEST)?;
    anyhow::ensure!(!all.is_empty(), "there is no sound in it");
    Ok(())
}

/// With a file more, under a name that is free.
pub fn with(c: &config::Board, file: String) -> Vec<config::Sound> {
    let stem = PathBuf::from(&file).file_stem().map(|s| s.to_string_lossy().chars().take(36).collect::<String>()).unwrap_or_default();
    let stem = if stem.trim().is_empty() { "Sound".to_string() } else { stem.trim().to_string() };
    let free = |n: &String| !c.sounds.iter().any(|s| s.name == *n);
    let name = std::iter::once(stem.clone()).chain((2..).map(|i| format!("{stem} {i}"))).find(free).unwrap_or_default();
    c.sounds.iter().cloned().chain([config::Sound { name, file, ..Default::default() }]).collect()
}

/// Play it, from the start if it plays already.
pub fn play(name: &str) {
    let name = name.trim_start_matches(MARK).to_string();
    let c = settings();
    if !c.on {
        return;
    }
    let Some(s) = c.sounds.iter().find(|s| s.name == name).cloned() else { return };
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let all = match read(&s.file) {
            Ok(a) => a,
            Err(e) => {
                log::warn!("soundboard: {}: {e:#}", s.file);
                return toast::say(format!("{}: {e:#}", s.name));
            }
        };
        let loud = (c.volume.min(100) * s.volume.min(200)) as f32 / 10_000.0;
        let voice = |loud| Voice { name: name.clone(), all: all.clone(), at: 0, loud };
        let put = |to: &Mutex<Vec<Voice>>, loud| {
            let mut to = to.lock().unwrap();
            to.retain(|v| v.name != name);
            to.push(voice(loud));
        };
        if SENDING.load(SeqCst) {
            put(&FRIENDS, loud);
        }
        put(&EARS, loud);
        listen();
        wake();
    });
}

pub fn stop() {
    EARS.lock().unwrap().clear();
    FRIENDS.lock().unwrap().clear();
}

/// How far each one that plays is, from 0 to 1.
fn playing() -> Vec<(String, f32)> {
    EARS.lock().unwrap().iter().map(|v| (v.name.clone(), v.at as f32 / v.all.len().max(1) as f32)).collect()
}

/// Add them to what is in `out`, and drop those that ended.
fn mix(voices: &mut Vec<Voice>, out: &mut [f32]) {
    for v in voices.iter_mut() {
        let rest = &v.all[v.at.min(v.all.len())..];
        for (o, s) in out.iter_mut().zip(rest) {
            *o += s * v.loud;
        }
        v.at += out.len();
    }
    voices.retain(|v| v.at < v.all.len());
    if !voices.is_empty() {
        // Several at once must not crackle.
        out.iter_mut().for_each(|o| *o = soft(*o));
    }
}

/// Leaves quiet sound alone and bends what is too loud.
fn soft(v: f32) -> f32 {
    let a = v.abs();
    if a <= 0.8 { v } else { v.signum() * (0.8 + 0.2 * ((a - 0.8) / 0.2).tanh()) }
}

/// Play what is there on the speakers. They are let go soon after.
fn listen() {
    if PLAYING.swap(true, SeqCst) {
        return;
    }
    crate::load::spawn(|| {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let done = (|| -> Result<()> {
            let mut out = sound::Out::open(None)?;
            let mut idle = Instant::now();
            while idle.elapsed() < Duration::from_secs(4) {
                out.fill(|room| {
                    let mut all = EARS.lock().unwrap();
                    if !all.is_empty() {
                        idle = Instant::now();
                    }
                    mix(&mut all, room);
                })?;
            }
            Ok(())
        })();
        if let Err(e) = done {
            log::warn!("soundboard: {e:#}");
            EARS.lock().unwrap().clear();
        }
        PLAYING.store(false, SeqCst);
        // One may have come as this ended.
        if !EARS.lock().unwrap().is_empty() {
            listen();
        }
    });
}

/// What waits between a microphone and a cable, whose clocks differ a little.
#[derive(Default)]
struct Queue(VecDeque<f32>);

impl Queue {
    const MOST: usize = RATE as usize * 2 * 45 / 1000;
    const GOOD: usize = RATE as usize * 2 * 15 / 1000 / 2 * 2;

    fn put(&mut self, s: &[f32]) {
        self.0.extend(s);
        if self.0.len() > Self::MOST {
            self.0.drain(..self.0.len() - Self::GOOD);
        }
    }

    fn give(&mut self, out: &mut [f32]) {
        let n = self.0.len().min(out.len()) / 2 * 2;
        for (o, s) in out.iter_mut().zip(self.0.drain(..n)) {
            *o = s;
        }
    }
}

/// The other end of this cable, where programs find a microphone.
fn is_end_of(mic: &Device, cable: &Device) -> bool {
    let kind = |d: &Device| d.name.split_once('(').map(|n| n.1.trim_end_matches(')').to_string());
    kind(mic).is_some_and(|m| kind(cable) == Some(m))
}

pub fn is_cable(name: &str) -> bool {
    let name = name.to_lowercase();
    ["cable", "voicemeeter", "virtual audio"].iter().any(|c| name.contains(c))
}

/// Microphone and sounds together, until the settings change.
fn send(to: &str) -> Result<()> {
    let outs = status::devices(Way::Out);
    let cable = outs.iter().find(|d| d.id == to).ok_or_else(|| anyhow::anyhow!("the cable is not there"))?;
    // One that is used as the microphone everywhere would hear itself.
    let mics = status::devices(Way::In);
    let real = |d: &&Device| !is_end_of(d, cable) && !is_cable(&d.name);
    let mic = mics.iter().filter(real).find(|d| d.on).or_else(|| mics.iter().find(real));
    let mut from = mic.map(|m| sound::In::open(sound::From::Mic(Some(&m.id)))).transpose()?;
    let mut out = sound::Out::open(Some(to))?;
    log::info!("soundboard: {} and the sounds go to {}", mic.map_or("no microphone", |m| &m.name), cable.name);
    let mut queue = Queue::default();
    let mut looked = Instant::now();
    loop {
        if let Some(m) = &mut from {
            m.take(0, |s, _| queue.put(s))?;
        }
        out.fill(|room| {
            queue.give(room);
            mix(&mut FRIENDS.lock().unwrap(), room);
        })?;
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            let c = settings();
            if !c.on || c.send != to {
                return Ok(());
            }
        }
    }
}

/// Devices the sounds can go to, for the settings: id, name, whether it is a cable.
pub fn outs() -> Vec<(String, String, bool)> {
    static SEEN: Mutex<Option<(Instant, Vec<(String, String, bool)>)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    if let Some((_, all)) = seen.as_ref().filter(|s| s.0.elapsed() < Duration::from_secs(5)) {
        return all.clone();
    }
    let all: Vec<_> = status::devices(Way::Out).into_iter().filter(|d| !d.on).map(|d| (d.id, d.name.clone(), is_cable(&d.name))).collect();
    *seen = Some((Instant::now(), all.clone()));
    all
}

/// Noise that is the same each time.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}

/// The sounds of our own, from nothing but numbers.
fn make(file: &str) -> Vec<f32> {
    let long = match file {
        "*horn" => 1.5,
        "*boom" => 2.0,
        "*drums" => 1.7,
        "*fail" => 2.9,
        "*ding" => 1.6,
        _ => 0.9,
    };
    let n = (long * RATE as f32) as usize;
    let mut noise = Noise(0x1234_5678);
    let mut turns = [0.0f32; 5];
    let (mut low, mut slow) = (0.0f32, 0.0f32);
    let mut out = Vec::with_capacity(n * 2);
    let step = 1.0 / RATE as f32;
    // How loud something is so long after it was hit.
    let hit = |t: f32, at: f32, fall: f32| if t < at { 0.0 } else { (-(t - at) / fall).exp() * ((t - at) / 0.002).min(1.0) };
    for i in 0..n {
        let t = i as f32 * step;
        let hiss = noise.next();
        let mut wave = |k: usize, f: f32| {
            turns[k] = (turns[k] + f * step).fract();
            turns[k]
        };
        let v = match file {
            "*horn" => {
                // Three short ones and a long one.
                let part = [(0.0, 0.13), (0.18, 0.13), (0.36, 0.13), (0.56, 0.9)].iter().any(|(a, l)| t >= *a && t < a + l);
                let to = part as u8 as f32;
                slow += (to - slow) * 0.004;
                let sum: f32 = [466.0, 554.0, 699.0].iter().enumerate().map(|(k, f)| wave(k, f * (1.0 - 0.03 * (-t * 30.0).exp())) * 2.0 - 1.0).sum();
                low += (sum - low) * 0.42;
                (low * 0.9).tanh() * slow * 0.75
            }
            "*boom" => {
                let f = 38.0 + 120.0 * (-t * 14.0).exp();
                let s = (wave(0, f) * TAU).sin();
                low += (hiss - low) * 0.05;
                (s * 2.6).tanh() * hit(t, 0.0, 0.55) * 0.9 + low * hit(t, 0.0, 0.25) * 1.2
            }
            "*drums" => {
                let tom = |k: usize, at: f32, f: f32, wave: &mut dyn FnMut(usize, f32) -> f32| {
                    (wave(k, f * (1.0 + 0.7 * hit(t, at, 0.03))) * TAU).sin() * hit(t, at, 0.12)
                };
                low += (hiss - low) * 0.55;
                let bright = hiss - low;
                tom(0, 0.0, 180.0, &mut wave) + tom(1, 0.2, 130.0, &mut wave) + (wave(2, 60.0) * TAU).sin() * hit(t, 0.52, 0.1) + bright * hit(t, 0.52, 0.33) * 0.8
            }
            "*fail" => {
                let notes = [(0.0, 233.1), (0.45, 220.0), (0.9, 207.7), (1.35, 196.0)];
                let (at, f) = *notes.iter().rev().find(|n| t >= n.0).unwrap_or(&notes[0]);
                let last = at > 1.0;
                let shake = 1.0 + (t * TAU * 5.5).sin() * if last { 0.022 } else { 0.004 };
                let s = wave(0, f * shake * if last { 1.0 - 0.05 * (t - at) } else { 1.0 }) * 2.0 - 1.0;
                let age = t - at;
                let open = if last { 0.1 + 0.05 * (t * TAU * 5.5).sin() } else { 0.12 * (1.0 - (-age * 30.0).exp()) };
                low += (s - low) * open;
                slow += (low - slow) * 0.35;
                let end = if last { (1.0 - (age - 0.9) / 0.6).clamp(0.0, 1.0) } else { (1.0 - (age - 0.34) / 0.08).clamp(0.0, 1.0) };
                (slow * 2.2).tanh() * (age / 0.03).min(1.0) * end * 0.8
            }
            "*ding" => [(1318.5, 0.0, 0.5), (1975.5, 0.09, 0.6)].iter().enumerate().map(|(k, (f, at, fall))| {
                let ring = (wave(2 * k, *f) * TAU).sin() + 0.3 * (wave(2 * k + 1, f * 2.76) * TAU).sin() * hit(t, *at, 0.08);
                ring * hit(t, *at, *fall) * 0.42
            }).sum(),
            _ => {
                let s: f32 = [146.8, 155.6].iter().enumerate().map(|(k, f)| if wave(k, *f) < 0.5 { 0.5 } else { -0.5 }).sum();
                low += (s - low) * 0.25;
                low * (t / 0.01).min(1.0) * ((long - t) / 0.05).clamp(0.0, 1.0) * 0.8
            }
        };
        let v = soft(v * 0.9);
        out.extend([v, v]);
    }
    // Nothing ends with a click.
    let fade = (RATE as usize / 50) * 2;
    let len = out.len();
    out[len - fade..].iter_mut().enumerate().for_each(|(i, v)| *v *= 1.0 - i as f32 / fade as f32);
    out
}

/// The panel: open it, or close it.
pub fn open() {
    if !on() {
        return toast::say("Turn on the soundboard in the settings first");
    }
    ASKED.store(true, SeqCst);
    tap::nothing();
    static START: Once = Once::new();
    START.call_once(|| platform::keep("soundboard", run, || {}));
    wake();
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

const PAD: f32 = 14.0;
const HEAD: f32 = 46.0;
const CELL: (f32, f32) = (128.0, 62.0);
const GAP: f32 = 8.0;
const ACROSS: usize = 4;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    Pad(usize),
    Stop,
    Settings,
}

fn size(n: usize) -> (f32, f32) {
    let across = n.clamp(3, ACROSS) as f32;
    let down = n.div_ceil(n.clamp(3, ACROSS)).max(1) as f32;
    (2.0 * PAD + across * (CELL.0 + GAP) - GAP, HEAD + down * (CELL.1 + GAP) - GAP + PAD)
}

fn cell(i: usize, n: usize) -> windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
    let across = n.clamp(3, ACROSS);
    rect(PAD + (i % across) as f32 * (CELL.0 + GAP), HEAD + (i / across) as f32 * (CELL.1 + GAP), CELL.0, CELL.1)
}

fn at((x, y): (f32, f32), n: usize) -> Option<Spot> {
    let inside = |r: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    let w = size(n).0;
    if inside(rect(w - 80.0, 8.0, 32.0, 32.0)) {
        return Some(Spot::Stop);
    }
    if inside(rect(w - 44.0, 8.0, 32.0, 32.0)) {
        return Some(Spot::Settings);
    }
    (0..n).find(|i| inside(cell(*i, n))).map(Spot::Pad)
}

fn draw(c: &Canvas, sounds: &[Sound], playing: &[(String, f32)], over: Option<Spot>, volume: u32) -> Result<()> {
    let skin = theme::skin(start::SHEET);
    let (w, h) = size(sounds.len());
    c.pill(rect(0.0, 0.0, w, h), 20.0, faded(skin.base, skin.pill(0.96)))?;
    c.outline(rect(0.0, 0.0, w, h), 20.0, 1.0, skin.mark(0.1))?;
    c.line("Soundboard", 14.0, 600, Align::Left, rect(PAD + 4.0, 8.0, 120.0, 32.0), skin.text)?;
    c.line(&format!("{volume}%"), 12.0, 400, Align::Right, rect(w - 150.0, 8.0, 60.0, 32.0), skin.ink(0.6))?;
    for (spot, sign, x) in [(Spot::Stop, '\u{E71A}', w - 80.0), (Spot::Settings, '\u{E713}', w - 44.0)] {
        let r = rect(x, 8.0, 32.0, 32.0);
        if over == Some(spot) {
            c.pill(r, 10.0, skin.mark(0.1))?;
        }
        let used = spot != Spot::Stop || !playing.is_empty();
        c.glyph(sign, 14.0, r, if used { skin.ink(0.9) } else { skin.hint(0.35) })?;
    }
    if sounds.is_empty() {
        c.line("Add sounds in the settings", 13.0, 400, Align::Center, cell(1, 3), skin.ink(0.7))?;
    }
    for (i, s) in sounds.iter().enumerate() {
        let r = cell(i, sounds.len());
        c.pill(r, 12.0, skin.mark(if over == Some(Spot::Pad(i)) { 0.13 } else { 0.07 }))?;
        let far = playing.iter().find(|p| p.0 == s.name).map(|p| p.1);
        if let Some(far) = far {
            // It fills from the left as it plays.
            unsafe { c.dc.PushAxisAlignedClip(&rect(r.left, r.top, CELL.0 * far, CELL.1), windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            let done = c.pill(r, 12.0, faded(skin.accent, 0.34));
            unsafe { c.dc.PopAxisAlignedClip() };
            done?;
        }
        let up = if s.key.is_empty() { 0.0 } else { 9.0 };
        c.line(&s.name, 13.0, 600, Align::Center, rect(r.left + 8.0, r.top - up, CELL.0 - 16.0, CELL.1), skin.text)?;
        if !s.key.is_empty() {
            c.line(&s.key.replace('+', " + "), 11.0, 400, Align::Center, rect(r.left + 8.0, r.top + 28.0, CELL.0 - 16.0, 24.0), skin.ink(0.6))?;
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper soundboard"), false)?;
    loop {
        if ASKED.swap(false, SeqCst) && on() {
            if let Err(e) = session(hwnd) {
                log::warn!("soundboard: {e:#}");
            }
            float::show(hwnd, false);
        }
        float::touches();
        platform::rest(u32::MAX);
    }
}

fn session(hwnd: HWND) -> Result<()> {
    let Some(mouse) = platform::cursor() else { return Ok(()) };
    let mut c = settings();
    let (m, k) = float::monitor(mouse);
    let (w, h) = size(c.sounds.len());
    let (pw, ph) = ((w * k).round() as i32, (h * k).round() as i32);
    let gap = (12.0 * k) as i32;
    let x = (mouse.0 - pw / 2).clamp(m.l + gap, (m.r - pw - gap).max(m.l + gap));
    let y = (mouse.1 - ph / 2).clamp(m.t + gap, (m.b - ph - gap).max(m.t + gap));
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, pw, ph, SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::device()?, hwnd, (pw as u32, ph as u32), k)?;
    let (mut over, mut dirty) = (None, true);
    let mut there = Spring { to: 1.0, ..Spring::new(0.0) };
    let (mut last, mut was_down) = (Instant::now(), float::held(VK_LBUTTON));
    let n = c.sounds.len();
    layer.pose(0.94, 0.0, 0.0)?;
    let mut shown = false;
    let settings = loop {
        let mut open = false;
        for t in float::touches() {
            let unit = |x: i32, y: i32| (x as f32 / k, y as f32 / k);
            match t {
                Touch::Move(x, y) => {
                    let now = at(unit(x, y), n);
                    dirty |= now != std::mem::replace(&mut over, now);
                }
                Touch::Leave => dirty |= over.take().is_some(),
                Touch::Down(x, y) => match at(unit(x, y), n) {
                    Some(Spot::Pad(i)) => play(&c.sounds[i].name),
                    Some(Spot::Stop) => stop(),
                    Some(Spot::Settings) => open = true,
                    None => {}
                },
                Touch::Wheel(by) => {
                    c.volume = (c.volume as i32 + by * 5).clamp(0, 100) as u32;
                    crate::cmd::send(crate::cmd::Cmd::Change("board".into(), "volume".into(), c.volume.into()));
                    EARS.lock().unwrap().iter_mut().chain(FRIENDS.lock().unwrap().iter_mut()).for_each(|v| {
                        let own = c.sounds.iter().find(|s| s.name == v.name).map_or(100, |s| s.volume);
                        v.loud = (c.volume * own) as f32 / 10_000.0;
                    });
                    dirty = true;
                }
                _ => {}
            }
        }
        let down = float::held(VK_LBUTTON);
        let outside = platform::cursor().is_some_and(|p| p.0 < x || p.1 < y || p.0 >= x + pw || p.1 >= y + ph);
        if open || (down && !was_down && outside) || float::held(VK_ESCAPE) || ASKED.swap(false, SeqCst) || crate::ui::away() || !on() {
            break open;
        }
        was_down = down;
        let now = Instant::now();
        there.step(now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03));
        let playing = playing();
        if dirty || !playing.is_empty() {
            layer.canvas.frame(|| draw(&layer.canvas, &c.sounds, &playing, over, c.volume))?;
            // Once more when the last one ended.
            dirty = !playing.is_empty();
        }
        if !shown {
            float::show(hwnd, true);
            shown = true;
        }
        if !there.still() {
            layer.pose(0.94 + 0.06 * there.at, 0.0, there.at * 1.6)?;
        }
        if there.still() && !dirty { platform::rest(30) } else { drop(unsafe { DwmFlush() }) }
    };
    let mut out = Spring { to: 0.0, ..Spring::new(1.0) };
    while out.at > 0.05 {
        out.step(0.014);
        layer.pose(0.94 + 0.06 * out.at, 0.0, out.at)?;
        let _ = unsafe { DwmFlush() };
    }
    if settings {
        crate::ui::ask_settings();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_sounds_are_loud_but_clean() {
        for (file, name) in OWN {
            let all = make(file);
            let peak = all.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            let power = (all.iter().map(|v| v * v).sum::<f32>() / all.len() as f32).sqrt();
            assert!((0.25..=1.0).contains(&peak), "{name}: peak {peak}");
            assert!(power > 0.03, "{name}: {power}");
            assert!(all.len() % 2 == 0 && all.iter().all(|v| v.is_finite()) && all[0].abs() < 0.1 && all[all.len() - 1].abs() < 0.01, "{name}");
        }
    }

    #[test]
    fn several_at_once_do_not_crackle() {
        let v = |n: usize, loud| Voice { name: n.to_string(), all: Arc::new(vec![0.9; n]), at: 0, loud };
        let mut all = vec![v(8, 1.0), v(4, 1.0), v(8, 0.5)];
        let mut out = [0.0; 6];
        mix(&mut all, &mut out);
        assert!(out.iter().all(|o| *o > 0.8 && *o <= 1.0));
        assert_eq!(all.len(), 2);
        let mut out = [0.0; 6];
        mix(&mut all, &mut out);
        assert!(all.is_empty() && out[3] == 0.0);
        assert_eq!((soft(0.5), soft(-0.5)), (0.5, -0.5));
    }

    #[test]
    fn a_microphone_never_falls_behind() {
        let mut q = Queue::default();
        for _ in 0..50 {
            q.put(&[0.1; 960]);
        }
        assert!(q.0.len() <= Queue::MOST && q.0.len() % 2 == 0);
        let mut out = vec![0.0; 48_000];
        q.give(&mut out);
        assert!(out[0] == 0.1 && out[47_999] == 0.0 && q.0.is_empty());
        let d = |name: &str| Device { id: String::new(), name: name.into(), on: false };
        assert!(is_end_of(&d("CABLE Output (VB-Audio Virtual Cable)"), &d("CABLE Input (VB-Audio Virtual Cable)")));
        assert!(!is_end_of(&d("Microphone (Yeti)"), &d("CABLE Input (VB-Audio Virtual Cable)")) && !is_cable("Speakers (Realtek)"));
    }

    #[test]
    fn every_pad_can_be_hit() {
        for n in 0..=13 {
            let (w, h) = size(n);
            for i in 0..n {
                let r = cell(i, n);
                assert_eq!(at((r.left + 5.0, r.top + 5.0), n), Some(Spot::Pad(i)));
                assert!(r.right <= w && r.bottom <= h);
            }
        }
    }

    /// Files Windows can read come back as they were.
    #[test]
    #[ignore]
    fn reads_a_file_and_writes_all_of_our_own() {
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        for (file, _) in OWN {
            let all = make(file);
            let path = dir.join(format!("{}.wav", &file[1..]));
            std::fs::write(&path, sound::wav(&all)).unwrap();
            let back = sound::decode(&path, 60).unwrap();
            assert!(back.len().abs_diff(all.len()) < 4800, "{} and {}", back.len(), all.len());
            assert!((back[20_000] - all[20_000]).abs() < 0.01);
        }
        assert!(sound::decode(&dir.join("nothing.wav"), 60).is_err());
    }

    #[test]
    #[ignore]
    fn picture_of_the_soundboard() {
        theme::wear();
        let dir = PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let mut c = config::Board::default();
        c.sounds[0].key = "Ctrl+Alt+1".into();
        c.sounds.push(Sound { name: "A name that is much too long for it".into(), file: String::new(), volume: 100, key: String::new() });
        let (w, h) = size(c.sounds.len());
        let canvas = Canvas::bare(paint::device().unwrap(), ((w * 2.0) as u32, (h * 2.0) as u32), 2.0).unwrap();
        canvas.frame(|| draw(&canvas, &c.sounds, &[("Boom".into(), 0.6)], Some(Spot::Pad(2)), 80)).unwrap();
        canvas.snapshot().unwrap().save(dir.join("board.png")).unwrap();
    }
}
