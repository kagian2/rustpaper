//! RustPaper — a fast, GPU-friendly live wallpaper engine for Windows.
//!
//! See the README for the project's goals and roadmap. This is the v0.1
//! foundation: it attaches a render window to the desktop, runs a governed
//! render loop that gets out of the way of games and saves power, and exposes
//! controls from the system tray.

// Don't pop a console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod control;
mod engine;
mod governor;
mod platform;
mod render;
mod tray;

use anyhow::Result;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let config = config::Config::load_or_create()?;
    log::info!("RustPaper {} starting", env!("CARGO_PKG_VERSION"));

    let tray_hwnd = tray::install()?;

    let result = engine::run(config);

    tray::remove(tray_hwnd);
    if let Err(e) = &result {
        log::error!("exited with error: {e:#}");
    }
    result
}
