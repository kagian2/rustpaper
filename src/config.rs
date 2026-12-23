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
    /// Files, folders and addresses the user added.
    pub library: Vec<String>,
    /// The first wallpapers have been fetched.
    pub started: bool,
    pub monitors: BTreeMap<String, String>,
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
    fn reads_v0_1_files() {
        let old = "[wallpaper]\nbackend = \"gradient\"\n[performance]\nmax_fps = 60\nbattery_fps = 24\n";
        let c: Config = toml::from_str(old).unwrap();
        assert_eq!(c.performance.max_fps, 60);
        assert_eq!(c.wallpaper.default, "");
    }
}
