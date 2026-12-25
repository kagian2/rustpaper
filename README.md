# RustPaper

Live wallpapers for Windows that stay off your GPU. A 5 MB program, written in Rust, that dresses up the taskbar and your windows too.

![The settings window in the liquid glass theme](docs/settings.png)

## Why it is light

- **Covered means stopped.** Each monitor is checked on its own. When windows hide the desktop, that wallpaper stops drawing completely, even if it takes several windows side by side to cover it.
- **Shaders get a budget.** RustPaper times every shader on the GPU. If one would use more than 10% (you choose the number), it lowers its own resolution, then its frame rate.
- **Video stays on the GPU.** Frames are decoded by the video engine and go straight to the screen.
- **Films get to fit your screen.** Once, while you are away, RustPaper makes a copy of the 4K film that is playing with exactly the pixels your monitor has. It looks the same and takes far less to decode. The original stays, the copies get 3 GB at most, and a switch in the settings turns it off.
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

Download the zip from [Releases](https://github.com/kagian2/rustpaper/releases), unpack it anywhere and run `rustpaper.exe`. The first start walks you through the settings and can uninstall Lively Wallpaper, Wallpaper Engine and TranslucentTB for you. It needs 64-bit Windows 10 or 11.

The program is not code signed, so SmartScreen may warn you the first time, and the first start can take several seconds while your antivirus looks at it.

Click the tray icon for settings. Right-click it to pause, skip to the next wallpaper or quit.

## What it plays

| | |
| --- | --- |
| Video | MP4, MOV, MKV, WebM, WMV, AVI. If Windows cannot decode one (HEVC without its add-on, for example), [mpv](https://mpv.io) plays it |
| Images | PNG, JPEG, WebP, BMP, animated GIF |
| Web | HTML files and web addresses |
| Shaders | Shadertoy-style GLSL (`.glsl`, `.frag`), single pass, no textures |
| Lively | Web, video, GIF and picture wallpapers, with their own settings, audio, song and system data |
| Wallpaper Engine | Video and web projects, with their own settings |

## Getting wallpapers

The wallpapers come from [MotionBGs](https://motionbgs.com). Your PC downloads them directly from there; RustPaper is not connected with the site and hosts none of its files.

- **Browse MotionBGs** opens the site in a small window: thousands of anime, game, car and samurai loops. Use the site's own download button and the wallpaper lands in your library.
- **The first ten** arrive by themselves when you start RustPaper for the first time (270 MB).
- **Download library** adds the rest of a list of 150 (3.8 GB), all 4K: anime girls, anime, games, cars and samurai.
- **Interactive wallpapers** adds the ones people know from Lively: fluids, rain, snow, matrix rain, music visualizers and more (70 MB). Each has its own settings.
- **Import from other apps** finds installed Lively and Wallpaper Engine wallpapers. Files stay where they are.

## Switching and the island

- **Hold Alt and scroll on the desktop** to open the picker. Scroll to a wallpaper and let go of Alt to use it; right-click to cancel. The key, card size, slant and darkness are yours to change.
- **Playlists.** Put wallpapers in named lists, play one, or have a list start at a set time of day.
- **The island** sits at the top of your main monitor with the clock, the date and what is playing. Rest the cursor on it for the cover, progress and controls. It works with every player that shows up in Windows' own media controls, stays out of the way of windows and fullscreen games, and can be resized, faded or turned off.
- **Shortcuts** for the picker, next, previous, pause, mute and favorite: Ctrl+Win+Alt with W, Right, Left, P, U and F, until you choose your own.

## The rest of the desktop

All of this is off until you turn it on, and turning it off brings back what you had.

- **Taskbar** (Windows 11): clear, blurred, tinted or liquid glass, with a color you choose or one from the wallpaper. You choose how tall it is and how large its icons are, and one that hides itself slides in and out in a sixth of a second. It can also show the song that is playing: click to pause, scroll for the next one.
- **Dock**, instead of the taskbar: a pill in the middle that is just as wide as its large icons, which grow under the mouse. Tray icons, network, sound and the time have a small pill of their own. It starts with the programs you pinned in Windows. Rest on one to see its windows, on a window to see it in full, and click to open or close it. Drag to reorder, middle click for another window, right click for the rest, such as ending it or Task Manager. The clock opens a calendar, the sound symbol the volume of each app, and scrolling on an app changes only its volume. It hides until the mouse reaches the edge, or until nothing covers it.
- **App windows**: colored borders, colored or glass title bars, corner shape and see-through windows that are not in use. Windows shrink or pour into the taskbar when minimized, at the full refresh rate of the screen. File Explorer can be see-through. Programs that run as administrator keep the animations of Windows.
- **Alt+Tab**: live pictures of all windows in one panel on the main monitor, the last used first, also above borderless games. Tab and the arrow keys choose, a click goes straight to a window, and its cross or Delete closes it. A short tap switches at once.
- **Window tiling**: windows share the screen side by side with a gap between them, and slide to their new place when one opens, closes or moves. Win+Arrows goes to the window there, Win+Shift+Arrows moves it, Win+Alt+Arrows makes it larger or smaller, Win+T lets it float, and Win+Y turns tiling on or off for that monitor. Drop a window on another to split that one. Dialogs, small windows and games are left alone.
- **Overview** on Win+Tab: every window of every monitor spread out, live. Click one to go to it, middle click to close it.
- **Drag from anywhere**: hold a key and drag any part of a window to move it, or drag with the right button to change its size.
- **Clipboard history** on Win+V or in the Start menu: the text, pictures and files you copied, with search. It stays in memory on this PC, is never saved, and skips what password managers mark as secret.
- **Start menu**: a clock, the date and twelve programs, on the Windows key and the main monitor. Type to find any other, a file, a Windows setting such as `cmd`, or the answer to a sum. Ctrl+Right turns to a page that asks Google, Ctrl+Left goes back; Enter starts it, Ctrl+Shift+Enter as administrator. Middle click pins, right click opens the folder, runs as administrator or uninstalls. Your name has account settings, lock, switch user and sign out. Hold Shift for a restart into recovery. The Start button still opens the one of Windows.
- **One speed for every animation**, from half to three times as fast. Keys work at once, also while something still moves.
- **Glass**: the taskbar frosts and magnifies what is really behind it, live, and you choose how much. Title bars get the frosted glass of Windows, which costs the graphics card next to nothing. Title bars that an app draws itself, as Chrome, Discord and Explorer do, stay as they are.
- **Accent color and lock screen** follow the wallpaper.
- **Keyboard and PC lights** follow it too, through [OpenRGB](https://openrgb.org) with its server turned on.

The taskbar style works by loading a small library, `rustpaper_taskbar.dll`, into Explorer. Some antivirus programs may ask about that. Nothing is loaded while the style is set to the Windows default.

Alt+Tab, the Start menu, tiling, the overview, the clipboard history and dragging from anywhere listen to the keyboard while they are on. They only look for their own keys; nothing you type is stored or sent anywhere, with one exception: what you type on the Google page of the Start menu goes to Google, for its suggestions. File search asks the index Windows already has.

## Making it yours

- **Every wallpaper has its own look.** Brightness, contrast, color, warmth, blur, speed, zoom and position, changed live and remembered per wallpaper. Unused, they cost nothing; with a strong blur, a 4K clip on two monitors went from 9% to 14% GPU.
- **Two themes for the settings window.** Graphite is plain and dark. Liquid glass puts your wallpaper behind panels that bend and blur it, with sliders for frost, shade and edge refraction.
- **Accent color** of your choice, or taken from the wallpaper.
- **Favorites, search and picture size** in the library.
- **Automatic change** every few minutes to once a day, in order or at random, from everything, your favorites or a playlist.

![The graphite theme](docs/graphite.png)

Also included: a different wallpaper per monitor or one across all of them, sound for one video at a time, and start with Windows.

### Not supported yet

- Wallpaper Engine **scene** and application wallpapers. Scenes use a private format and are a large part of its Workshop.
- Clicks and keyboard in web wallpapers. Mouse movement works.
- Browsing the Steam Workshop, a wallpaper editor, and rules per app.
- Styling Windows' own Start menu.

## Command line

```
rustpaper set <wallpaper> [monitor]    file, folder, or address
rustpaper pause | resume | next | previous | reload | settings | quit
rustpaper pick [next | previous | take | close]
rustpaper start | overview | clipboard
rustpaper tile left | right | up | down [move | size]
rustpaper tile float | monitor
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

## Updates

RustPaper looks for a new version on GitHub every six hours, checks the download against its published checksum and uses it from the next start. You can turn this off under **Settings, General**. It sends nothing about you or your PC.

## Removing it

Turn off **Start with Windows** and whatever you changed under **Desktop**, quit RustPaper, and delete the program and those two folders.

## Building

```
cargo build --release --workspace
cargo test --workspace
```

`src/engine.rs` is the render loop, `src/governor.rs` decides who may draw, `src/render/` has one file per kind of wallpaper, and `src/platform/desktop.rs` gets windows behind the icons. `src/shell.rs` looks after windows and colors, `src/genie.rs` animates them, `src/glass.rs` makes the glass, `src/switcher.rs`, `src/start.rs`, `src/dock.rs` and `src/strip.rs` are Alt+Tab, the Start menu, the dock and the song on the taskbar, `src/tray.rs` collects the tray icons for the dock, `src/crisp.rs` makes sharp icons for the normal taskbar, `src/tile.rs`, `src/overview.rs`, `src/grab.rs`, `src/clips.rs` and `src/mixer.rs` are tiling, the overview, dragging from anywhere, the clipboard history and the volume of each app, `src/tap.rs` listens for their keys, and `taskbar/` is the library that runs in Explorer.

## License

MIT. See [LICENSE](LICENSE). That covers the program, not the wallpapers it downloads. The interactive wallpapers belong to their authors (Dabjulmaros, PavelDoGreat, parambirs, khuong, rocksdanister, BigWings, and those named in the classics pack) under their own licenses.
