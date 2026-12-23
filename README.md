# RustPaper

Live wallpapers for Windows that stay off your GPU. One 4 MB program, written in Rust.

![The settings window in the liquid glass theme](docs/settings.png)

## Why it is light

- **Covered means stopped.** Each monitor is checked on its own. When windows hide the desktop, that wallpaper stops drawing completely, even if it takes several windows side by side to cover it.
- **Shaders get a budget.** RustPaper times every shader on the GPU. If one would use more than 10% (you choose the number), it lowers its own resolution, then its frame rate.
- **Video stays on the GPU.** Frames are decoded by the video engine and go straight to the screen.
- **One file, one decoder.** The same video on two monitors is decoded once, and a video hidden for 20 seconds gives its decoder memory back to your game.
- **Games come first.** It asks Windows for the lowest GPU priority and pauses for fullscreen apps, a locked PC or a sleeping display.
- **Still images are drawn once.** After that they cost nothing.

Measured on an RTX 3080 Ti with a 1080p and a 1440p monitor:

| | GPU (3D) | CPU (one core) |
| --- | --- | --- |
| Any wallpaper, covered by windows | 0% | 0.1% |
| Still image on both monitors | 0% | 0.1% |
| 4K 60 fps video plus a second video | 13 to 16%, and 37 to 58% of the video decoder | 21 to 28% |
| Same 4K clip on both monitors | 9%, and 13% of the video decoder | 13% |
| A shader built to overload the GPU, limit at 10% | 9 to 13% | 1 to 5% |
| The island while its bars move | about 3% | 4% |

These are shares of whatever speed the GPU runs at. On an idle desktop it slows down to save power, and the same video can then read 20% or more.

Web wallpapers run in Edge WebView2 and cost what the page costs: two that were tested used 6% and 19% GPU, and several hundred MB of memory.

## Install

Download the zip from [Releases](https://github.com/kagian2/rustpaper/releases), unpack it anywhere and run `rustpaper.exe`. It needs 64-bit Windows 10 or 11.

The program is not code signed, so SmartScreen may warn you the first time, and the first start can take several seconds while your antivirus looks at it.

Click the tray icon for settings. Right-click it to pause, skip to the next wallpaper or quit.

## What it plays

| | |
| --- | --- |
| Video | MP4, MOV, MKV, WebM, WMV, AVI. If Windows cannot decode one (HEVC without its add-on, for example), [mpv](https://mpv.io) plays it |
| Images | PNG, JPEG, WebP, BMP, animated GIF |
| Web | HTML files and web addresses |
| Shaders | Shadertoy-style GLSL (`.glsl`, `.frag`), single pass, no textures |
| Lively | Web, video, GIF and picture wallpapers, with their default properties and audio data |
| Wallpaper Engine | Video and web projects |

## Getting wallpapers

The wallpapers come from [MotionBGs](https://motionbgs.com). Your PC downloads them directly from there; RustPaper is not connected with the site and hosts none of its files.

- **Browse MotionBGs** opens the site in a small window: thousands of anime, game, car and samurai loops. Use the site's own download button and the wallpaper lands in your library.
- **The first ten** arrive by themselves when you start RustPaper for the first time (270 MB).
- **Download library** adds the rest of a list of 150 (3.8 GB), all 4K: anime girls, anime, games, cars and samurai.
- **Import from other apps** finds installed Lively and Wallpaper Engine wallpapers. Files stay where they are.

## Switching and the island

- **Hold Alt and scroll on the desktop** to flip through your wallpapers, one monitor at a time. Pick another key, and slide, grow or fade, at the speed you like.
- **The island** sits at the top of your main monitor with the clock, the date and what is playing. Rest the cursor on it for the cover, progress and controls. It works with every player that shows up in Windows' own media controls, stays out of the way of windows and fullscreen games, and can be resized, faded or turned off.
- **Shortcuts** for next, previous, pause, mute and favorite: Ctrl+Win+Alt with Right, Left, P, U and F, until you choose your own.

## Making it yours

- **Every wallpaper has its own look.** Brightness, contrast, color, warmth, blur, speed, zoom and position, changed live and remembered per wallpaper. Unused, they cost nothing; with a strong blur, a 4K clip on two monitors went from 9% to 14% GPU.
- **Two themes for the settings window.** Graphite is plain and dark. Liquid glass puts your wallpaper behind panels that bend and blur it, with sliders for frost, shade and edge refraction.
- **Accent color** of your choice, or taken from the wallpaper.
- **Favorites, search and picture size** in the library.
- **Automatic change** every few minutes to once a day, in order or at random, from everything or just your favorites.

![The graphite theme](docs/graphite.png)

Also included: a different wallpaper per monitor or one across all of them, sound for one video at a time, and start with Windows.

### Not supported yet

- Wallpaper Engine **scene** and application wallpapers. Scenes use a private format and are a large part of its Workshop.
- Changing the properties a Lively or Wallpaper Engine wallpaper defines itself. Lively and Wallpaper Engine defaults are used.
- Clicks and keyboard in web wallpapers. Mouse movement works.
- Lively's system information and now-playing data.
- Browsing the Steam Workshop, a wallpaper editor, named playlists, and rules per app.
- Taskbar, window and Start menu customization.

## Command line

```
rustpaper set <wallpaper> [monitor]    file, folder, or address
rustpaper pause | resume | next | previous | reload | settings | quit
rustpaper snapshot <shader> <out.png>
```

These control the copy that is already running, so they work from scripts and Task Scheduler.

## Writing a shader

```glsl
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    fragColor = vec4(uv, 0.5 + 0.5 * sin(iTime), 1.0) * (0.5 + audio(0.1));
}
```

`iResolution`, `iTime`, `iTimeDelta`, `iFrame` and `iMouse.xy` work as on Shadertoy. `audio(pitch)` is the loudness of what is playing, with pitch from 0 (bass) to 1 (treble).

## Files

- Settings: `%APPDATA%\RustPaper\config.toml`. Run `rustpaper reload` after editing by hand.
- Downloaded wallpapers, log, previews and browser data: `%LOCALAPPDATA%\RustPaper`

The first time a video needs mpv, RustPaper downloads version 0.42.0 (66 MB) from [mpv's own releases](https://github.com/mpv-player/mpv/releases), checks it and keeps it in that second folder.

To remove RustPaper, turn off **Start with Windows**, quit it, and delete the program and those two folders.

## Building

```
cargo build --release
cargo test
```

`src/engine.rs` is the render loop, `src/governor.rs` decides who may draw, `src/render/` has one file per kind of wallpaper, and `src/platform/desktop.rs` gets windows behind the icons.

## License

MIT. See [LICENSE](LICENSE). That covers the program, not the wallpapers it downloads.
