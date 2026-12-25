//! Settings, stored as TOML in `%APPDATA%\RustPaper\config.toml`.
//! `RUSTPAPER_HOME` moves settings, cache and log into one other folder.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::governor::GovernorPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    /// Fill the screen, cropping what does not fit.
    #[default]
    Cover,
    /// Show everything, with black bars.
    Contain,
    Stretch,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub wallpaper: Wallpaper,
    pub performance: Performance,
    pub look: Look,
    pub motion: Motion,
    pub keys: Keys,
    pub island: Island,
    pub picker: Picker,
    pub taskbar: Taskbar,
    pub dock: Dock,
    pub switcher: Switcher,
    pub start: Start,
    pub windows: Windows,
    pub tiling: Tiling,
    pub overview: Overview,
    pub grab: Grab,
    pub clipboard: Clipboard,
    pub glass: Glass,
    pub general: General,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// The first steps have been shown.
    pub welcomed: bool,
    /// Fetch new versions by itself.
    pub update: bool,
    /// Keyboard and other lights follow the wallpaper, through OpenRGB.
    pub lights: bool,
}

impl Default for General {
    fn default() -> Self {
        Self { welcomed: false, update: true, lights: false }
    }
}

/// From this time of day on, play this list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    /// `HH:MM`
    pub at: String,
    pub list: String,
}

impl Slot {
    /// Minutes since midnight.
    pub fn minute(&self) -> Option<u32> {
        let (h, m) = self.at.split_once(':')?;
        let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    }
}

/// The entry that holds at this minute; yesterday's last one before the first.
pub fn slot_at(slots: &[Slot], now: u32) -> Option<&Slot> {
    let timed = || slots.iter().filter_map(|s| Some((s.minute()?, s)));
    let due = timed().filter(|s| s.0 <= now).max_by_key(|s| s.0);
    due.or_else(|| timed().max_by_key(|s| s.0)).map(|s| s.1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Graphite,
    Glass,
}

/// How the settings window looks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub theme: Theme,
    /// `#rrggbb`, or `auto` to take it from the wallpaper.
    pub accent: String,
    /// Glass only, 0 to 100: blur, darkness, and how far the edges bend light.
    pub frost: u32,
    pub tint: u32,
    pub bend: u32,
    /// Width of a wallpaper in the library, in pixels.
    pub tile: u32,
    pub names: bool,
}

impl Default for Look {
    fn default() -> Self {
        let accent = "#dd7a50".into();
        Self { theme: Theme::Graphite, accent, frost: 35, tint: 45, bend: 60, tile: 168, names: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transition {
    None,
    Fade,
    #[default]
    Slide,
    Grow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hold {
    Off,
    #[default]
    Alt,
    Ctrl,
    Shift,
    Win,
}

/// Switching wallpapers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Motion {
    pub transition: Transition,
    /// Milliseconds.
    pub duration: u32,
    /// Held while scrolling on the desktop.
    pub hold: Hold,
}

impl Default for Motion {
    fn default() -> Self {
        Self { transition: Transition::Slide, duration: 600, hold: Hold::Alt }
    }
}

/// The row of wallpapers while scrolling on the desktop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picker {
    /// Percent.
    pub size: u32,
    /// Degrees the cards lean, 0 to 25.
    pub slant: u32,
    /// How dark the desktop gets, 0 to 90.
    pub dim: u32,
    pub names: bool,
    /// The chosen card grows until it is the wallpaper.
    pub zoom: bool,
}

impl Default for Picker {
    fn default() -> Self {
        Self { size: 100, slant: 10, dim: 55, names: true, zoom: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bar {
    /// The way Windows draws it.
    #[default]
    Off,
    Clear,
    Tint,
    Blur,
    /// Liquid glass; see [`Glass`].
    Glass,
    /// Our own instead: a small pill of large icons, see [`struct@Dock`].
    Dock,
}

/// How windows go into the taskbar and come back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flow {
    /// Shrink towards their button and fade.
    #[default]
    Smooth,
    /// Pour like liquid.
    Genie,
}

/// Title bars, where the app lets Windows draw them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Titles {
    #[default]
    Off,
    Color,
    Glass,
}

impl<'de> Deserialize<'de> for Titles {
    /// Up to version 0.8.0 this was only on or off.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Old {
            On(bool),
            Name(String),
        }
        Ok(match Old::deserialize(d)? {
            Old::On(true) => Self::Color,
            Old::Name(n) if n == "color" => Self::Color,
            Old::Name(n) if n == "glass" => Self::Glass,
            _ => Self::Off,
        })
    }
}

/// How the liquid glass of the taskbar and title bars looks, in percent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Glass {
    pub frost: u32,
    pub bend: u32,
    pub tint: u32,
}

impl Default for Glass {
    fn default() -> Self {
        Self { frost: 15, bend: 70, tint: 25 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Taskbar {
    pub style: Bar,
    /// `#rrggbb`, or `auto` to take it from the wallpaper.
    pub color: String,
    /// Percent.
    pub opacity: u32,
    /// Space around it in pixels, so it floats, and how round it is.
    pub margin: u32,
    pub radius: u32,
    /// The Windows look while a maximized window is on the main monitor.
    pub solid: bool,
    /// Cover, title and artist of what is playing, on the taskbar.
    pub music: bool,
    /// Of the bar and of the icons in it, in units of 1/96 inch. Windows has
    /// 48 and 24.
    pub height: u32,
    pub icons: u32,
    /// One that hides itself slides like ours do.
    pub quick: bool,
}

/// Our own bar of apps, for [`Bar::Dock`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    /// `#rrggbb`, or `auto` for the dark one.
    pub color: String,
    /// Of the icons, in units of 1/96 inch.
    pub size: u32,
    /// How large the one under the mouse gets, in percent.
    pub grow: u32,
    pub hide: Hide,
    pub tray: Tray,
    /// Programs that are always there, the way `icons.rs` names them. Empty
    /// is the same as on Windows' taskbar.
    pub pins: Vec<String>,
}

impl Default for Dock {
    fn default() -> Self {
        Self { color: "auto".into(), size: 52, grow: 145, hide: Hide::Edge, tray: Tray::Corner, pins: Vec::new() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hide {
    /// It comes when the mouse is at the edge of the screen.
    #[default]
    Edge,
    /// It is there until a window needs the room.
    Covered,
}

/// The second, small pill: sound, network, small icons and the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tray {
    #[default]
    Corner,
    Beside,
    Off,
}

/// Our own Alt+Tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Switcher {
    pub on: bool,
    /// Percent.
    pub size: u32,
}

impl Default for Switcher {
    fn default() -> Self {
        Self { on: false, size: 100 }
    }
}

/// Windows arrange themselves side by side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tiling {
    pub on: bool,
    /// Monitors where they do not, like `\\.\DISPLAY2`.
    pub skip: Vec<String>,
    /// Pixels between windows, and to the edges of the screen.
    pub gap: u32,
    pub edge: u32,
}

impl Default for Tiling {
    fn default() -> Self {
        Self { on: false, skip: Vec::new(), gap: 10, edge: 12 }
    }
}

/// All windows spread out next to each other, on Win+Tab.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overview {
    pub on: bool,
}

/// Pull windows by any part of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grab {
    /// Held meanwhile.
    pub hold: Hold,
}

impl Default for Grab {
    fn default() -> Self {
        Self { hold: Hold::Off }
    }
}

/// What was copied, on Win+V. It is never written to disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Clipboard {
    pub on: bool,
    /// How many to remember.
    pub keep: u32,
}

impl Default for Clipboard {
    fn default() -> Self {
        Self { on: false, keep: 100 }
    }
}

/// Our own Start menu, on the Windows key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Start {
    pub on: bool,
    /// Programs that come first, the way `icons.rs` names them.
    pub pins: Vec<String>,
}

impl Default for Taskbar {
    fn default() -> Self {
        Self { style: Bar::Off, color: "auto".into(), opacity: 45, margin: 0, radius: 0, solid: false, music: false, height: 48, icons: 24, quick: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Corners {
    #[default]
    Default,
    Round,
    Small,
    Square,
}

/// App windows and the colors of Windows itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Windows {
    /// A colored line around windows, brightest on the one in use.
    pub borders: bool,
    /// Title bars in the same color, or of glass.
    pub titles: Titles,
    /// `#rrggbb`, or `auto` to take it from the wallpaper.
    pub color: String,
    pub corners: Corners,
    /// How solid windows are while another one is in use, in percent.
    pub fade: u32,
    /// How solid File Explorer is, also while in use.
    pub explorer: u32,
    /// Windows move into the taskbar and out of it, and glide when maximized.
    pub animate: bool,
    pub motion: Flow,
    /// How fast everything of ours moves, in percent.
    pub speed: u32,
    /// Windows' accent color and lock screen follow the wallpaper.
    pub accent: bool,
    pub lock: bool,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            borders: false,
            titles: Titles::Off,
            color: "auto".into(),
            corners: Corners::Default,
            fade: 100,
            explorer: 100,
            animate: false,
            motion: Flow::Smooth,
            speed: 100,
            accent: false,
            lock: false,
        }
    }
}

/// Shortcuts that work everywhere, like `Ctrl+Alt+Right`. Empty is off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub next: String,
    pub previous: String,
    pub pause: String,
    pub mute: String,
    pub favorite: String,
    /// Open the picker.
    pub pick: String,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            next: "Ctrl+Win+Alt+Right".into(),
            previous: "Ctrl+Win+Alt+Left".into(),
            pause: "Ctrl+Win+Alt+P".into(),
            mute: "Ctrl+Win+Alt+U".into(),
            favorite: "Ctrl+Win+Alt+F".into(),
            pick: "Ctrl+Win+Alt+W".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Show {
    Always,
    /// Only while no window is in its place, and briefly for a new song.
    #[default]
    Free,
}

/// The pill at the top of the main monitor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Island {
    pub on: bool,
    pub show: Show,
    /// Percent.
    pub size: u32,
    pub shade: u32,
    /// Pixels from the top edge.
    pub gap: u32,
    pub music: bool,
    pub bars: bool,
    pub clock: bool,
    pub date: bool,
    pub hours24: bool,
}

impl Default for Island {
    fn default() -> Self {
        Self {
            on: true,
            show: Show::Free,
            size: 100,
            shade: 100,
            gap: 8,
            music: true,
            bars: true,
            clock: true,
            date: true,
            hours24: true,
        }
    }
}

/// Changes to one wallpaper. 0 is unchanged, except where noted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Adjust {
    /// -100 to 100.
    pub brightness: i32,
    pub contrast: i32,
    pub color: i32,
    pub warmth: i32,
    /// 0 to 100.
    pub blur: i32,
    /// Percent; 100 is unchanged.
    pub speed: i32,
    pub zoom: i32,
    /// -100 to 100: which part to show when some of it is cut off.
    pub x: i32,
    pub y: i32,
}

impl Default for Adjust {
    fn default() -> Self {
        Self { brightness: 0, contrast: 0, color: 0, warmth: 0, blur: 0, speed: 100, zoom: 100, x: 0, y: 0 }
    }
}

impl Adjust {
    pub fn clamped(self) -> Self {
        let both = |v: i32| v.clamp(-100, 100);
        Self {
            brightness: both(self.brightness),
            contrast: both(self.contrast),
            color: both(self.color),
            warmth: both(self.warmth),
            blur: self.blur.clamp(0, 100),
            speed: self.speed.clamp(25, 200),
            zoom: self.zoom.clamp(100, 300),
            x: both(self.x),
            y: both(self.y),
        }
    }

    /// Whether the picture needs an extra pass on the GPU.
    pub fn recolors(&self) -> bool {
        (self.brightness, self.contrast, self.color, self.warmth, self.blur) != (0, 0, 0, 0, 0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Wallpaper {
    /// Used on every monitor without an entry in `monitors`. Empty until the
    /// first wallpaper is there.
    pub default: String,
    /// Stretch one wallpaper across all monitors.
    pub span: bool,
    pub fit: Fit,
    /// 0 to 100. Video sound; 0 is muted.
    pub volume: u32,
    /// Move to the next library item this often. 0 is off.
    pub rotate_minutes: u32,
    pub shuffle: bool,
    /// What `playing` was up to 0.7: only the favorites.
    #[serde(skip_serializing)]
    pub rotate_favorites: bool,
    /// Files, folders and addresses the user added.
    pub library: Vec<String>,
    pub favorites: Vec<String>,
    /// Named selections, which one switching goes through (`*` for the
    /// favorites, empty for everything), and when that changes by itself.
    pub playlists: BTreeMap<String, Vec<String>>,
    pub playing: String,
    pub schedule: Vec<Slot>,
    /// The first wallpapers have been fetched.
    pub started: bool,
    pub monitors: BTreeMap<String, String>,
    pub adjust: BTreeMap<String, Adjust>,
    /// Changed values of the settings a web wallpaper brings itself.
    pub props: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Performance {
    pub max_fps: u32,
    pub battery_fps: u32,
    pub pause_on_fullscreen: bool,
    pub pause_when_occluded: bool,
    pub pause_on_battery: bool,
    /// Render resolution for shaders, 25 to 100 percent.
    pub render_scale: u32,
    /// Shaders lower their own resolution to stay under this share of the GPU.
    /// 0 turns the limit off.
    pub gpu_budget: u32,
    /// Make copies of films that fit the screen; see `render/fit.rs`.
    pub fit: bool,
}

impl Default for Wallpaper {
    fn default() -> Self {
        Self {
            default: String::new(),
            started: false,
            span: false,
            fit: Fit::Cover,
            volume: 0,
            rotate_minutes: 0,
            shuffle: false,
            rotate_favorites: false,
            favorites: Vec::new(),
            playlists: BTreeMap::new(),
            playing: String::new(),
            schedule: Vec::new(),
            adjust: BTreeMap::new(),
            props: BTreeMap::new(),
            library: Vec::new(),
            monitors: BTreeMap::new(),
        }
    }
}

impl Default for Performance {
    fn default() -> Self {
        let p = GovernorPolicy::default();
        Self {
            max_fps: p.max_fps,
            battery_fps: p.battery_fps,
            pause_on_fullscreen: p.pause_on_fullscreen,
            pause_when_occluded: p.pause_when_occluded,
            pause_on_battery: p.pause_on_battery,
            render_scale: 100,
            gpu_budget: 10,
            fit: true,
        }
    }
}

fn base(var: &str) -> PathBuf {
    match std::env::var_os("RUSTPAPER_HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var_os(var).unwrap_or_default()).join("RustPaper"),
    }
}

/// Cache, log and browser profile: things that are safe to delete.
pub fn local_dir() -> PathBuf {
    base("LOCALAPPDATA")
}

impl Config {
    pub fn path() -> PathBuf {
        base("APPDATA").join("config.toml")
    }

    pub fn policy(&self) -> GovernorPolicy {
        let p = &self.performance;
        GovernorPolicy {
            max_fps: p.max_fps.clamp(1, 360),
            battery_fps: p.battery_fps.clamp(1, 360),
            pause_on_fullscreen: p.pause_on_fullscreen,
            pause_when_occluded: p.pause_when_occluded,
            pause_on_battery: p.pause_on_battery,
        }
    }

    pub fn source_for(&self, monitor: &str) -> &str {
        self.wallpaper.monitors.get(monitor).unwrap_or(&self.wallpaper.default)
    }

    pub fn load() -> Result<Self> {
        let path = Self::path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cfg = Config::default();
                cfg.save()?;
                return Ok(cfg);
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Like [`load`](Self::load), but a broken file is set aside, not fatal.
    pub fn load_or_reset() -> Self {
        Self::load().unwrap_or_else(|e| {
            let path = Self::path();
            log::error!("{e:#}; keeping it as config.toml.bad and using defaults");
            let _ = std::fs::rename(&path, path.with_extension("toml.bad"));
            Config::default()
        })
    }

    /// Written to a temporary file first, so a crash cannot truncate settings.
    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        std::fs::create_dir_all(path.parent().context("config path has no folder")?)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_with_monitor_names() {
        let mut c = Config::default();
        c.wallpaper.monitors.insert(r"\\.\DISPLAY2".into(), r"C:\a b\c.mp4".into());
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back.source_for(r"\\.\DISPLAY2"), r"C:\a b\c.mp4");
        assert_eq!(back.source_for(r"\\.\DISPLAY1"), "");
    }

    #[test]
    fn adjustments_survive_and_stay_in_range() {
        let mut c = Config::default();
        let a = Adjust { blur: 900, zoom: 1, speed: 50, ..Default::default() }.clamped();
        assert_eq!((a.blur, a.zoom, a.speed), (100, 100, 50));
        c.wallpaper.adjust.insert(r"C:\a b.mp4".into(), a.clone());
        c.look.theme = Theme::Glass;
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back.wallpaper.adjust[r"C:\a b.mp4"], a);
        assert_eq!(back.look.theme, Theme::Glass);
        assert!(!Adjust::default().recolors());
    }

    #[test]
    fn reads_v0_1_files() {
        let old = "[wallpaper]\nbackend = \"gradient\"\n[performance]\nmax_fps = 60\nbattery_fps = 24\n";
        let c: Config = toml::from_str(old).unwrap();
        assert_eq!(c.performance.max_fps, 60);
        assert_eq!(c.wallpaper.default, "");
    }

    #[test]
    fn schedules_wrap_around_midnight() {
        let slot = |at: &str, list: &str| Slot { at: at.into(), list: list.into() };
        let day = [slot("19:30", "night"), slot("07:00", "day"), slot("25:00", "bad")];
        let at = |m| slot_at(&day, m).map(|s| s.list.as_str());
        assert_eq!((at(0), at(420), at(1169), at(1170)), (Some("night"), Some("day"), Some("day"), Some("night")));
        assert_eq!(slot_at(&[], 5), None);
    }
}
