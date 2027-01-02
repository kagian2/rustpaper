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
    pub spaces: Spaces,
    pub notes: Notes,
    pub menu: Menu,
    pub curtain: Curtain,
    pub handy: Handy,
    pub icons: Icons,
    pub folders: Folders,
    pub tint: Tint,
    pub looks: Looks,
    pub overview: Overview,
    pub grab: Grab,
    pub clipboard: Clipboard,
    pub snip: Snip,
    pub board: Board,
    pub replay: Replay,
    pub hours: Hours,
    pub lyrics: Lyrics,
    pub plugins: Plugins,
    pub glass: Glass,
    pub rules: Rules,
    pub scratch: Scratch,
    pub saver: Saver,
    pub widgets: Widgets,
    pub falling: Falling,
    pub wheel: Wheel,
    pub cursors: Cursors,
    /// Saved looks of the whole desktop: the parts of these settings they set.
    pub profiles: BTreeMap<String, serde_json::Value>,
    pub general: General,
}

/// What is different for single programs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub apps: Vec<Rule>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    /// File name of the program, like `game.exe`, in any case.
    pub app: String,
    /// Not tiled.
    pub float: bool,
    /// Never touched: no tiling, border, title color or fading.
    pub plain: bool,
    /// Its windows stay above others.
    pub top: bool,
    /// Where its windows open, like `\\.\DISPLAY2`. Empty is anywhere.
    pub monitor: String,
    /// While it runs: a wallpaper, `pause`, or empty for no change.
    pub wallpaper: String,
}

/// One program that a shortcut brings up over everything and sends away.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scratch {
    /// The way `icons.rs` names it. Empty is off.
    pub app: String,
}

/// A ring of programs and other things around the mouse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wheel {
    /// The way `icons.rs` names them, a file, folder or address, or one of
    /// `deeds.rs`. Empty is a good mix.
    pub apps: Vec<String>,
    /// Percent.
    pub size: u32,
}

impl Default for Wheel {
    fn default() -> Self {
        Self { apps: Vec::new(), size: 100 }
    }
}

/// The mouse pointer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cursors {
    /// See `cursors.rs`. Empty leaves Windows' own.
    pub pack: String,
    /// A ring where one clicks.
    pub ripples: bool,
}

/// The wallpaper fills the screens while nobody is there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saver {
    pub on: bool,
    pub minutes: u32,
    /// Lock the PC when it ends.
    pub lock: bool,
}

impl Default for Saver {
    fn default() -> Self {
        Self { on: false, minutes: 10, lock: false }
    }
}

/// Things on the desktop, above the wallpaper and below the icons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Widgets {
    pub clock: Widget,
    /// Moves with the music.
    pub bars: Widget,
    pub stats: Widget,
    pub song: Widget,
    /// How long games were played this week.
    pub games: Widget,
    pub lyrics: Widget,
    /// The same ones again, for further monitors.
    pub more: Vec<More>,
}

/// A second clock, and so on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct More {
    /// Like the names in `Widgets`.
    pub what: String,
    pub at: Widget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Widget {
    pub on: bool,
    /// Its middle, in percent of the monitor.
    pub x: u32,
    pub y: u32,
    /// Percent.
    pub size: u32,
    /// Empty is the main one.
    pub monitor: String,
    /// For the clock: its design, and its color. Empty is white.
    pub face: Face,
    pub color: String,
}

/// What falls on the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fall {
    #[default]
    Off,
    Snow,
    Leaves,
    Petals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Falling {
    pub what: Fall,
    /// Percent.
    pub amount: u32,
    /// It lies on windows and the dock for a while.
    pub settle: bool,
}

impl Default for Falling {
    fn default() -> Self {
        Self { what: Fall::Off, amount: 50, settle: true }
    }
}

/// The designs of the clock on the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Face {
    /// The time and the date.
    #[default]
    Large,
    Thin,
    /// Hours above minutes.
    Stacked,
    /// The day of the week, large.
    Weekday,
    Words,
    /// Time and date beside each other.
    Line,
    Serif,
    Flip,
    Hands,
    Ring,
    Dots,
    Segments,
    Terminal,
}

impl Default for Widget {
    fn default() -> Self {
        Self { on: false, x: 50, y: 50, size: 100, monitor: String::new(), face: Face::Large, color: String::new() }
    }
}

impl Default for Widgets {
    fn default() -> Self {
        let at = |x, y| Widget { x, y, ..Default::default() };
        Self { clock: at(50, 28), bars: at(50, 80), stats: at(86, 20), song: at(14, 84), games: at(86, 60), lyrics: at(50, 90), more: Vec::new() }
    }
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
    /// `latitude, longitude`, only for sunrise and sunset. It is never sent.
    pub place: String,
}

impl Default for General {
    fn default() -> Self {
        Self { welcomed: false, update: true, lights: false, place: String::new() }
    }
}

/// From this time of day on, play this list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    /// `HH:MM`, or `sunrise` and `sunset`, also with minutes like `sunset+30`.
    pub at: String,
    pub list: String,
    /// Days it holds on, 1 for Monday to 7 for Sunday. Empty is every day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<u8>,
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
    /// Colors of everything of ours: empty for the original ones, `wallpaper`,
    /// the id of a theme, or `file:` and the name of an own one.
    pub colors: String,
    /// Keep `accent` with a theme.
    pub keep: bool,
    /// The font of everything of ours, or empty for the usual one.
    pub font: String,
}

impl Default for Look {
    fn default() -> Self {
        let accent = "#dd7a50".into();
        Self { theme: Theme::Graphite, accent, frost: 35, tint: 45, bend: 60, tile: 168, names: true, colors: String::new(), keep: false, font: String::new() }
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
    /// One that hides itself slides like ours do. Only for Windows' own.
    pub quick: bool,
    pub hide: Hide,
}

/// Our own bar of apps, for [`Bar::Dock`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    /// `#rrggbb`, or `auto` for the dark one.
    pub color: String,
    /// Of the icons, in units of 1/96 inch.
    pub size: u32,
    /// Space around the icons, in the same units. It makes the dock taller.
    pub pad: u32,
    /// How large the one under the mouse gets, in percent.
    pub grow: u32,
    pub hide: Hide,
    pub tray: Tray,
    /// Programs that are always there, the way `icons.rs` names them. Empty
    /// is the same as on Windows' taskbar.
    pub pins: Vec<String>,
    /// Load of the PC beside the clock.
    pub stats: bool,
    /// Our own panel instead of Windows' for network, sound and the like.
    pub quick: bool,
    /// Where it is, by monitor like `\\.\DISPLAY2`: at the bottom of the
    /// main one, and nowhere else, if nothing is said.
    pub edges: BTreeMap<String, Edge>,
    /// What lies at each of its ends besides the apps.
    pub left: Vec<Piece>,
    pub right: Vec<Piece>,
    pub seconds: bool,
    pub date: Dates,
    /// Tray icons nobody wants to see, by the file of their program.
    pub quiet: Vec<String>,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            color: "auto".into(), size: 52, pad: 10, grow: 145, hide: Hide::Edge, tray: Tray::Corner, pins: Vec::new(), stats: true, quick: true,
            edges: BTreeMap::new(), left: Vec::new(), right: vec![Piece::Stats, Piece::Tray, Piece::Signs, Piece::Clock], seconds: false, date: Dates::Words,
            quiet: Vec::new(),
        }
    }
}

/// An edge of a monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    /// There is no bar.
    Off,
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

/// What a bar can show besides apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Piece {
    /// Load of processor, graphics and memory.
    Stats,
    /// Opens the small icons of programs.
    Tray,
    /// Network, sound and battery.
    Signs,
    Clock,
    /// What is playing.
    Music,
    Weather,
}

/// The date below the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dates {
    /// Sat 2 Jan
    #[default]
    Words,
    /// 02.01.2027
    Numbers,
    /// 2027-01-02
    Iso,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hide {
    /// It comes when the mouse is at the edge of the screen.
    #[default]
    Edge,
    /// It is there until a window needs the room.
    Covered,
    /// Always there, and windows leave the room for it.
    Never,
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
    pub style: Cards,
}

/// How Alt+Tab shows the windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cards {
    /// In rows, each as wide as its window.
    #[default]
    Panel,
    /// All the same size.
    Grid,
    /// Names only.
    List,
    /// One in the middle, the others turned away beside it.
    Flow,
    /// One behind the other.
    Stack,
}

impl Cards {
    /// Windows float in space, and not on a panel.
    pub fn deep(self) -> bool {
        matches!(self, Self::Flow | Self::Stack)
    }
}

impl Default for Switcher {
    fn default() -> Self {
        Self { on: false, size: 100, style: Cards::Panel }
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
    pub layout: Layout,
    /// Show where a window that is dragged will go.
    pub preview: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// Each new window halves the one in use.
    #[default]
    Halves,
    /// One large window, and the others in a stack beside it.
    Main,
    Columns,
}


impl Default for Tiling {
    fn default() -> Self {
        Self { on: false, skip: Vec::new(), gap: 10, edge: 12, layout: Layout::Halves, preview: true }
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
    /// Edges of the screen and of other windows hold on to them.
    pub snap: bool,
}

impl Default for Grab {
    fn default() -> Self {
        Self { hold: Hold::Off, snap: true }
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

/// Our own screenshots, on Win+Shift+S and Print Screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snip {
    pub on: bool,
    /// Copy at once, instead of first showing the tools to draw with.
    pub quick: bool,
    /// Also write each to the folder of screenshots.
    pub save: bool,
}

impl Default for Snip {
    fn default() -> Self {
        Self { on: false, quick: true, save: true }
    }
}

/// The last seconds of a game, to be saved as a film.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Replay {
    pub on: bool,
    pub seconds: u32,
    /// Only while a game fills the screen.
    pub games: bool,
    /// At most this many lines; 0 is as many as the monitor has.
    pub height: u32,
    pub fps: u32,
    /// The microphone too.
    pub mic: bool,
}

impl Default for Replay {
    fn default() -> Self {
        Self { on: false, seconds: 30, games: true, height: 1080, fps: 60, mic: false }
    }
}

/// How long games are played.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hours {
    pub on: bool,
    /// A line about it when a new week begins.
    pub weekly: bool,
}

impl Default for Hours {
    fn default() -> Self {
        Self { on: false, weekly: true }
    }
}

/// Widgets that others made, by the name of their folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plugins {
    pub apps: BTreeMap<String, Plugin>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plugin {
    pub on: bool,
    /// What it asked for when it was turned on.
    pub allows: Vec<String>,
    pub at: Widget,
}

/// The words of songs. A website learns their names, so it is off at first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lyrics {
    pub on: bool,
    pub island: bool,
}

impl Default for Lyrics {
    fn default() -> Self {
        Self { on: false, island: true }
    }
}

/// Short sounds to play, for oneself and for friends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    pub on: bool,
    /// Percent.
    pub volume: u32,
    /// The device where they go together with the microphone, by its id.
    /// Empty is nowhere.
    pub send: String,
    pub sounds: Vec<Sound>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sound {
    /// There is only one with each name.
    pub name: String,
    /// A file, or one of `board.rs` that starts with a star.
    pub file: String,
    /// Percent.
    pub volume: u32,
    pub key: String,
}

impl Default for Sound {
    fn default() -> Self {
        Self { name: String::new(), file: String::new(), volume: 100, key: String::new() }
    }
}

impl Default for Board {
    fn default() -> Self {
        let sounds = crate::board::OWN.iter().map(|(file, name)| Sound { name: name.to_string(), file: file.to_string(), ..Default::default() });
        Self { on: false, volume: 80, send: String::new(), sounds: sounds.collect() }
    }
}

/// Our own Start menu, on the Windows key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Start {
    pub on: bool,
    /// Programs that come first, the way `icons.rs` names them.
    pub pins: Vec<String>,
    /// Installed games are found, and have a page.
    pub games: bool,
    pub style: Opens,
}

/// How the Start menu looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Opens {
    #[default]
    Card,
    /// All programs on the whole screen.
    Full,
    /// A narrow list.
    List,
    /// Large colored fields.
    Tiles,
    /// In the middle of the screen.
    Small,
}

impl Default for Start {
    fn default() -> Self {
        Self { on: false, pins: Vec::new(), games: true, style: Opens::Card }
    }
}

impl Default for Taskbar {
    fn default() -> Self {
        Self { style: Bar::Off, color: "auto".into(), opacity: 45, margin: 0, radius: 0, solid: false, music: false, height: 48, icons: 24, quick: true, hide: Hide::Never }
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

/// How movements of windows start and end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Curve {
    #[default]
    Smooth,
    Quick,
    /// A little too far, and back.
    Bounce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Corner {
    #[default]
    TopRight,
    TopLeft,
    Top,
    BottomRight,
    BottomLeft,
}

/// Notifications in our own look.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notes {
    pub on: bool,
    pub corner: Corner,
    /// How long one stays.
    pub seconds: u32,
    /// Percent.
    pub size: u32,
    /// Also above games that Windows does not notice.
    pub games: bool,
}

impl Default for Notes {
    fn default() -> Self {
        Self { on: false, corner: Corner::TopRight, seconds: 6, size: 100, games: false }
    }
}

/// The menu of the desktop.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Menu {
    pub on: bool,
    /// That of files and folders as well.
    pub files: bool,
    /// Programs and deeds, from the top. Without any there is a useful mix.
    pub items: Vec<String>,
}

/// The lock screen before that of Windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Curtain {
    /// By itself after some minutes, too.
    pub on: bool,
    pub minutes: u32,
    pub hours24: bool,
    pub date: bool,
    pub song: bool,
}

impl Default for Curtain {
    fn default() -> Self {
        Self { on: false, minutes: 10, hours24: true, date: true, song: true }
    }
}

/// Small things, see `handy.rs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Handy {
    /// Space shows a file large.
    pub peek: bool,
    /// Ctrl+V in a folder makes a file of a copied picture or text.
    pub paste: bool,
    /// Remember what was closed, to open it again.
    pub again: bool,
    /// Tell when Caps Lock or Num Lock changes.
    pub caps: bool,
    /// The window under the mouse gets the keyboard.
    pub follow: bool,
    /// How large folders are, in Explorer's column for it.
    pub sizes: bool,
    /// Ctrl+F in a folder finds files at once.
    pub find: bool,
    /// Ours in the menu of files: convert, rename, send to the phone.
    pub more: bool,
    /// Tell when the internet is gone.
    pub net: bool,
    /// Downloads go into folders by their kind.
    pub sort: bool,
    /// Programs cannot come to the front while one types.
    pub stay: bool,
    /// Alt+F4 ends the program.
    pub kill: bool,
    /// `rustfetch` in every terminal.
    pub fetch: bool,
}

impl Default for Handy {
    fn default() -> Self {
        Self { peek: true, paste: true, again: true, caps: false, follow: false, sizes: true, find: true, more: true, net: true, sort: false, stay: false, kill: false, fetch: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    #[default]
    Original,
    /// All in the same shape.
    Tiles,
    /// In shades of the color of text.
    Mono,
    /// In shades of the accent.
    Accent,
}

/// See `pack.rs`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Icons {
    pub style: Style,
    /// A folder with pictures.
    pub pack: String,
    /// Single programs and their picture.
    pub own: BTreeMap<String, String>,
}

/// How folders look, in Windows itself. See `folders.rs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folders {
    /// All of them.
    pub on: bool,
    pub style: String,
    /// `auto` for the accent color, or `#rrggbb`.
    pub color: String,
    /// Single ones: a color like above, or the path of a picture.
    pub own: BTreeMap<String, String>,
    /// Explorer puts its rows closer together.
    pub compact: bool,
    /// Left out at the left of Explorer.
    pub no_home: bool,
    pub no_gallery: bool,
}

impl Default for Folders {
    fn default() -> Self {
        Self { on: false, style: "soft".into(), color: "auto".into(), own: BTreeMap::new(), compact: false, no_home: false, no_gallery: false }
    }
}

/// Programs in the clothes of a theme. See `skins.rs`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looks {
    /// The programs that have a look at all, by file name.
    pub on: Vec<String>,
    /// For each of them that has none of its own.
    pub wear: Wear,
    pub wears: Vec<Wear>,
}

/// How one of them looks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wear {
    /// File name of the program, and empty for the one of all.
    pub app: String,
    /// A theme by its id, `wallpaper`, or empty for the one RustPaper has.
    pub theme: String,
    /// `#rrggbb`, or empty for the one of the theme.
    pub accent: String,
    /// How round corners are, 0 to 20.
    pub round: u32,
    /// How much of what is behind can be seen, in percent.
    pub clear: u32,
    /// What only this program has, by name. Others mean nothing.
    pub extras: Vec<String>,
}

impl Default for Wear {
    fn default() -> Self {
        Self { app: String::new(), theme: "graphite".into(), accent: String::new(), round: 10, clear: 0, extras: Vec::new() }
    }
}

/// Other programs that get the colors of the theme.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tint {
    pub terminal: bool,
    pub code: bool,
    pub discord: bool,
    pub spotify: bool,
}

/// How windows open and close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appear {
    /// The way Windows does it.
    Off,
    #[default]
    Pop,
    Slide,
    Fade,
    /// Out of the screen, and back into it.
    Zoom,
    Fold,
    /// Falls apart.
    Shatter,
    Burn,
    Glitch,
}

/// Several sets of windows on each monitor, one of them in sight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spaces {
    pub on: bool,
    /// How many each monitor has, 2 to 9.
    pub count: u32,
    /// They slide to the side; otherwise they change at once.
    pub slide: bool,
    /// Show for a moment which one it is.
    pub sign: bool,
}

impl Default for Spaces {
    fn default() -> Self {
        Self { on: false, count: 5, slide: true, sign: true }
    }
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
    /// How they open and close, if they are animated at all.
    pub opens: Appear,
    /// How much they wobble while dragged, in percent. 0 is not at all.
    pub wobble: u32,
    /// How fast everything of ours moves, in percent.
    pub speed: u32,
    pub curve: Curve,
    /// How much darker everything behind the window in use is, 0 to 80.
    pub dim: u32,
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
            opens: Appear::Pop,
            wobble: 0,
            speed: 100,
            curve: Curve::Smooth,
            dim: 0,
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
    /// Mute the microphone.
    pub mic: String,
    /// Keep the window in use above the others.
    pub top: String,
    /// See [`Scratch`].
    pub scratch: String,
    pub quick: String,
    /// See [`Wheel`].
    pub wheel: String,
    /// See [`Board`].
    pub board: String,
    /// See [`Replay`].
    pub replay: String,
    /// Copy the color under the mouse.
    pub color: String,
    /// A small live view of the window in use.
    pub mini: String,
    /// Paste text without its looks.
    pub plain: String,
    /// Keep the PC awake, or not any more.
    pub awake: String,
    /// Put right what was typed with Caps Lock or the wrong keyboard.
    pub fix: String,
    /// Open again what was closed last.
    pub again: String,
    /// Find any file.
    pub find: String,
    /// Send what is chosen to the phone.
    pub phone: String,
    /// See [`Curtain`].
    pub curtain: String,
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
            mic: "Ctrl+Win+Alt+M".into(),
            top: "Ctrl+Win+Alt+T".into(),
            scratch: "Ctrl+Win+Alt+S".into(),
            quick: "Ctrl+Win+Alt+A".into(),
            wheel: "Alt+Q".into(),
            board: "Ctrl+Alt+B".into(),
            replay: "Alt+F8".into(),
            color: "Ctrl+Win+Alt+C".into(),
            mini: "Ctrl+Win+Alt+V".into(),
            plain: "Ctrl+Win+Alt+X".into(),
            awake: String::new(),
            fix: "Ctrl+Win+Alt+G".into(),
            again: "Ctrl+Win+Alt+Z".into(),
            find: "Ctrl+Win+Alt+E".into(),
            phone: String::new(),
            curtain: "Ctrl+Win+Alt+L".into(),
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
    /// Show the volume while it changes, and that the microphone is off.
    pub volume: bool,
    /// Load of the PC in the open one.
    pub stats: bool,
    /// Timers, the to-do list and what was copied, in the open one.
    pub more: bool,
    /// Downloads, calls, recordings and headsets.
    pub live: bool,
    /// Files dropped onto it stay there until they are needed.
    pub shelf: bool,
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
            volume: true,
            stats: true,
            more: true,
            live: true,
            shelf: true,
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
    /// How far pictures and films move with the mouse, 0 to 100.
    pub parallax: u32,
    /// Web wallpapers get clicks on the empty desktop.
    pub clicks: bool,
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
            parallax: 0,
            clicks: false,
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

/// The settings could not be read, and were set aside.
pub static BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
        Self::parse(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// One value that is not understood, as from a newer version, loses only
    /// itself and not all the others.
    fn parse(text: &str) -> Result<Self> {
        let whole = match toml::from_str(text) {
            Ok(c) => return Ok(c),
            Err(e) => e,
        };
        let Ok(table) = text.parse::<toml::Table>() else { return Err(whole.into()) };
        let mut good = toml::Table::new();
        for (section, value) in table {
            let Some(keys) = value.as_table() else { continue };
            let mut kept = toml::Table::new();
            for (key, value) in keys {
                let one = toml::Table::from_iter([(key.clone(), value.clone())]);
                let all = toml::Table::from_iter([(section.clone(), toml::Value::Table(one))]);
                if all.try_into::<Self>().is_ok() {
                    kept.insert(key.clone(), value.clone());
                } else {
                    log::warn!("settings: {section}.{key} is not understood, using the default");
                }
            }
            good.insert(section, toml::Value::Table(kept));
        }
        Ok(good.try_into()?)
    }

    /// Like [`load`](Self::load), but a broken file is set aside, not fatal.
    pub fn load_or_reset() -> Self {
        Self::load().unwrap_or_else(|e| {
            let path = Self::path();
            log::error!("{e:#}; keeping it as config.toml.bad and using defaults");
            let _ = std::fs::rename(&path, path.with_extension("toml.bad"));
            BROKEN.store(true, std::sync::atomic::Ordering::SeqCst);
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
    fn one_unknown_value_keeps_the_rest() {
        let c = Config::parse("[taskbar]\nstyle = \"from-the-future\"\nopacity = 70\n[tiling]\non = true\n").unwrap();
        assert_eq!((c.taskbar.style, c.taskbar.opacity, c.tiling.on), (Bar::Off, 70, true));
        assert!(Config::parse("[taskbar\nstyle").is_err());
    }

    #[test]
    fn reads_v0_1_files() {
        let old = "[wallpaper]\nbackend = \"gradient\"\n[performance]\nmax_fps = 60\nbattery_fps = 24\n";
        let c: Config = toml::from_str(old).unwrap();
        assert_eq!(c.performance.max_fps, 60);
        assert_eq!(c.wallpaper.default, "");
    }
}
