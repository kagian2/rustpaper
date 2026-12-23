//! Configuration, persisted as TOML at `%APPDATA%\RustPaper\config.toml`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::governor::GovernorPolicy;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub wallpaper: WallpaperConfig,
    pub performance: PerformanceConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperConfig {
    /// Which built-in backend to run. v0.1 ships `gradient`; `video`, `web` and
    /// `shader` are reserved for upcoming backends.
    pub backend: String,
    /// Optional source path for backends that take one (video file, html, etc).
    pub source: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceConfig {
    pub max_fps: u32,
    pub battery_fps: u32,
    pub pause_on_fullscreen: bool,
    pub pause_when_occluded: bool,
    pub pause_on_battery: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            wallpaper: WallpaperConfig::default(),
            performance: PerformanceConfig::default(),
        }
    }
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self { backend: "gradient".to_string(), source: None }
    }
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        let p = GovernorPolicy::default();
        Self {
            max_fps: p.max_fps,
            battery_fps: p.battery_fps,
            pause_on_fullscreen: p.pause_on_fullscreen,
            pause_when_occluded: p.pause_when_occluded,
            pause_on_battery: p.pause_on_battery,
        }
    }
}

impl Config {
    pub fn policy(&self) -> GovernorPolicy {
        GovernorPolicy {
            max_fps: self.performance.max_fps,
            battery_fps: self.performance.battery_fps,
            pause_on_fullscreen: self.performance.pause_on_fullscreen,
            pause_when_occluded: self.performance.pause_when_occluded,
            pause_on_battery: self.performance.pause_on_battery,
        }
    }

    /// `%APPDATA%\RustPaper\config.toml`.
    pub fn path() -> Result<PathBuf> {
        let dir = dirs::config_dir().context("no config directory for this user")?;
        Ok(dir.join("RustPaper").join("config.toml"))
    }

    /// Load config, writing out a default file the first time.
    pub fn load_or_create() -> Result<Self> {
        let path = Self::path()?;
        if !path.exists() {
            let cfg = Config::default();
            cfg.save()?;
            log::info!("wrote default config to {}", path.display());
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let cfg = toml::from_str(&text)
            .with_context(|| format!("parsing {}", path.display()))?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("serializing config")?;
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
}
