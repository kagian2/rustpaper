# RustPaper

A fast, GPU-friendly live wallpaper and Windows customization engine, written in Rust.

RustPaper aims to be an open replacement for **Lively Wallpaper** and **Wallpaper Engine** — and eventually a broader Windows customization suite (taskbar, shell, theming) — with one priority above all others: **performance**. A live wallpaper should cost almost nothing when you can't even see it.

> **Why this exists:** on a machine as capable as a 3080 Ti, existing wallpaper apps can still pin the GPU, because they keep rendering at full frame rate even when a game, a fullscreen video, or a maximized window is covering the desktop. RustPaper's design starts from a performance governor that refuses to waste the GPU.

---

## Status: v0.1 — foundation

This is an early but **real, working** foundation, not a mockup. What runs today:

- **Desktop attach** — renders a window behind the desktop icons using the `WorkerW` technique (the same approach Lively and Wallpaper Engine use), with a Progman fallback.
- **Performance governor** — the core of the project. Each tick it samples the machine and decides whether to render and at what FPS:
  - **Pauses** completely when a fullscreen app (game / video / presentation) owns the screen.
  - **Pauses** when the wallpaper's monitor is fully covered by an opaque window — nothing visible, nothing rendered.
  - **Throttles** FPS on battery (configurable), or pauses entirely if you prefer.
  - Honors a hard **user FPS cap**.
  - Logic is pure and unit-tested (`cargo test`).
- **Pluggable backends** — wallpapers implement a `WallpaperBackend` trait. v0.1 ships a cheap animated GDI gradient so you can *watch the governor work in Task Manager*; GPU backends plug in behind the same trait.
- **System tray** — pause/resume, open the config file, reload config, quit.
- **TOML config** at `%APPDATA%\RustPaper\config.toml`, created on first run.

## Build & run

Requires a recent stable Rust toolchain on Windows.

```sh
cargo run            # debug, with a console + logs
cargo build --release
cargo test           # governor logic tests
```

The release build is windowed (no console). Right-click the tray icon for controls.

## Configuration

`%APPDATA%\RustPaper\config.toml` (edit via the tray → *Open config file*, then *Reload config*):

```toml
[wallpaper]
backend = "gradient"   # gradient | (video, web, shader — coming)
# source = "C:/path/to/wallpaper"

[performance]
max_fps = 60
battery_fps = 24
pause_on_fullscreen = true
pause_when_occluded = true
pause_on_battery = false
```

## Architecture

```
src/
  governor.rs      pure render-or-pause decision logic (+ tests)
  config.rs        TOML config, maps to a GovernorPolicy
  control.rs       shared pause/quit/reload flags
  engine.rs        wallpaper window + governed render loop
  tray.rs          hidden control window, tray icon + menu
  platform/
    mod.rs         Win32 state sampling (fullscreen, occlusion, power)
    desktop.rs     WorkerW discovery + reparenting
  render/
    mod.rs         WallpaperBackend trait + backend factory
    gradient.rs    v0.1 GDI animated gradient backend
```

The governor is deliberately decoupled from Win32 so the hard part — *deciding not to burn the GPU* — can be tested and reasoned about on its own.

## Roadmap

Toward Lively / Wallpaper Engine parity, then beyond. Ordered roughly by priority.

**Wallpaper backends**
- [ ] GPU backend via `wgpu` (replace GDI; WGSL/GLSL shader wallpapers)
- [ ] Video wallpapers with hardware-accelerated decode (Media Foundation / DXVA)
- [ ] Web/HTML+JS wallpapers (WebView2), with the same governor gating
- [ ] Application/emulator-style wallpapers
- [ ] Audio-reactive wallpapers (WASAPI loopback capture)

**Parity & platform**
- [ ] Multi-monitor, per-monitor wallpapers, spanning
- [ ] Playlists / rotation, per-app profiles and rules
- [ ] A proper settings GUI (library, previews, live controls)
- [ ] Import Wallpaper Engine / Lively projects where feasible
- [ ] Autostart, single-instance, update checks

**Performance (ongoing — the whole point)**
- [ ] Session lock / display-off detection (WTS + power notifications)
- [ ] Per-window occlusion via DWM cloaking & real occlusion queries
- [ ] Idle detection, FPS matching to monitor refresh, VRR awareness

**Windows customization (the "true customization experience")**
- [ ] Taskbar styling (transparency, segments, position)
- [ ] Start/shell tweaks, accent and theming
- [ ] Widgets / overlays layered with the wallpaper

## License

MIT — see [LICENSE](LICENSE).
