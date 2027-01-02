# RustPaper

Live wallpapers for Windows that stay off your GPU. A 9 MB program, written in Rust, that dresses up the taskbar and your windows too.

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

Download the setup from [Releases](https://github.com/kagian2/rustpaper/releases/latest) and run it. It installs RustPaper only for you and needs no administrator. Prefer no installer? Unpack the zip anywhere and run `rustpaper.exe`.

The first start walks you through the settings and can uninstall Lively Wallpaper, Wallpaper Engine and TranslucentTB for you. It needs 64-bit Windows 10 or 11.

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
- **Optional library download** adds 1,000 more in 4K (27 GB): games, anime, superheroes, cars, cyberpunk, samurai and landscapes. You can stop it and go on later.
- **Interactive wallpapers** adds the ones people know from Lively: fluids, rain, snow, matrix rain, music visualizers and more (70 MB). Each has its own settings.
- **Bring a picture to life** gives any picture depth with the mouse, a slow camera, rain, snow, fog, glow and glowing dust, each with a slider.
- **Import from other apps** finds installed Lively and Wallpaper Engine wallpapers. Files stay where they are.

## Switching and the island

- **Hold Alt and scroll on the desktop** to open the picker. Scroll to a wallpaper and let go of Alt to use it; right-click to cancel. The key, card size, slant and darkness are yours to change.
- **Playlists.** Put wallpapers in named lists, play one, or have a list start at a set time of day, on certain days only, or with sunrise and sunset. For the sun, type in where you are; that stays on your PC.
- **A wallpaper for a program.** While a game or app runs, show its own wallpaper or pause all of them. Afterwards everything is as you had it.
- **The island** sits at the top of your main monitor with the clock, the date and what is playing. Rest the cursor on it for the cover, progress and controls. It works with every player that shows up in Windows' own media controls, stays out of the way of windows and fullscreen games, and can be resized, faded or turned off. It also shows what goes on: downloads in your browser and on Steam, calls, recordings with OBS, and the battery of Bluetooth headsets. When a download is done or a headset connects it grows for a moment to say so. And it is a shelf: drop files on it, go anywhere, and drag them out again.
- **Shortcuts** for the picker, next, previous, pause, mute and favorite: Ctrl+Win+Alt with W, Right, Left, P, U and F, until you choose your own.

## The rest of the desktop

All of this is off until you turn it on, and turning it off brings back what you had.

- **Taskbar**: clear, blurred, tinted or liquid glass, with a color you choose or one from the wallpaper. It is RustPaper's own, from edge to edge, with the same menus, window previews, calendar and volume mixer as the dock. You choose how tall it is, how large its icons are, and whether it is always there, hides behind windows or waits for the mouse at the edge. It can also show the song that is playing: click to pause, scroll for the next one.
- **Dock**, instead of the taskbar: a pill in the middle that is just as wide as its large icons, which grow under the mouse. Tray icons, network, sound and the time have a small pill of their own. It starts with the programs you pinned in Windows. Rest on one to see its windows, on a window to see it in full, and click to open or close it. Drag to reorder, middle click for another window, right click for the rest, such as ending it or Task Manager. The clock opens a calendar, the sound symbol the volume of each app, and scrolling on an app changes only its volume. It hides until the mouse reaches the edge, or until nothing covers it. Put it at any edge, on each monitor its own, and drag its parts to where you want them: PC load, music, weather, tray, sound and network, clock. The weather comes from [open-meteo.com](https://open-meteo.com), which is told the place you typed, rounded to about 10 km, and nothing is asked while that part is not on the bar.
- **App windows**: colored borders, colored or glass title bars, corner shape and see-through windows that are not in use. Windows grow, rise, fade, zoom, fold, glitch, fall to pieces or burn when they open and close, wobble like jelly while you drag them if you like, and shrink or pour into the taskbar when minimized, at the full refresh rate of the screen. File Explorer can be see-through. Programs that run as administrator keep the animations of Windows.
- **Alt+Tab**: live pictures of all windows in one panel on the main monitor, the last used first, also above borderless games. Tab and the arrow keys choose, a click goes straight to a window, and its cross or Delete closes it. A short tap switches at once. Five styles: a panel, a grid, a list, cover flow and a stack.
- **Window tiling**: windows share the screen side by side with a gap between them, and slide to their new place when one opens, closes or moves. Win+Arrows goes to the window there, Win+Shift+Arrows moves it, Win+Alt+Arrows makes it larger or smaller, Win+T lets it float, and Win+Y turns tiling on or off for that monitor. Drop a window on another to split that one. Dialogs, small windows and games are left alone.
- **Workspaces**: up to nine sets of windows on each monitor, and each monitor changes on its own. Win and a number goes there, with Shift the window goes there, and Win+Ctrl+Left or Right goes to the next one. They work with tiling.
- **Notifications** of all apps in the look of RustPaper, in the corner you choose. Click one to open what it is about, right click to remove it. They have no buttons and no replies. Do not disturb works as before, and what you missed waits in the list of Windows.
- **Right-click menus**: a right click on the empty desktop opens a menu of your own with apps, folders and actions. Files and folders get one in the same look, with everything your programs add to it and without "Show more options". Shift and a right click opens the one of Windows.
- **Icons**: all apps in one shape, one color or your accent color, a pack of pictures, or your own picture for a single app. They show in the dock, the Start menu, the app wheel, Alt+Tab and the menus. Icons on the desktop stay as they are.
- **App looks**: give File Explorer, Task Manager, Windows Settings, Notepad, Calculator and Discord a theme, each its own. The apps draw it themselves: RustPaper changes the colors, corners and bars inside them, so icons keep their colors, text stays sharp and moving a window costs nothing extra. Choose a theme, an accent, how round corners are and how much shows through, and what only that app has, like an Explorer toolbar in the middle without words, Settings without tips, or round keys in Calculator. Discord needs Vencord and builds on [Midnight](https://github.com/refact0r/midnight-discord) by refact0r; server icons stay as they are. Uncheck an app, or quit RustPaper, and it looks as before. Right click an app in the dock to get there. In Explorer, address, search and tools can share one line, or the toolbar can go.
- **Folders**: every folder in the accent color or one you choose, in five styles, and a color or picture of its own for single ones. Explorer can also put its rows closer together and leave out Home and Gallery.
- **Same colors elsewhere**: Windows Terminal and Visual Studio Code take the colors of your theme, and get theirs back when you turn it off. Discord and Spotify can too, but only with the unofficial mods Vencord or BetterDiscord and Spicetify. Those can break with any update, and Discord forbids them.
- **Fonts**: one for RustPaper, and one for Windows. The second needs administrator rights and shows after you sign in again.
- **Lock screen**: your wallpaper with the time, the date and the song, on Ctrl+Win+Alt+L or after some minutes. The first key or movement locks the PC, and Windows asks for your PIN as always. Win+L still goes straight to the one of Windows.
- **Look into files**: press Space on a file in a folder or on the desktop for a large look at it, with the arrow keys for the next one. Pictures, films, music, PDF, text, code and folders, without opening a program.
- **Paste as a file**: Ctrl + V in a folder turns a copied picture or text into a file, and its name can be typed at once.
- **Reopen what was closed**: Ctrl + Shift + T in a folder, or Ctrl + Win + Alt + Z anywhere, brings back the last closed folder, tab or app.
- **Who is using this?** in the right-click menu of a file names the programs that keep Windows from deleting it, and closes them.
- **Fix what you typed**: Ctrl + Win + Alt + G puts right a text typed with Caps Lock on or with the keyboard of another language.
- **Folder sizes** in Explorer's own Size column, and you can sort by them.
- **Find any file** while you type: Ctrl + F in a folder, Ctrl + Win + Alt + E anywhere, or the Start menu. As administrator RustPaper reads the list of files of the drive itself, about five seconds for three million files, and follows every change. Otherwise it asks the search of Windows.
- **Convert files** from their right-click menu: pictures, films and sound to other kinds, or small enough for Discord's 10 MB, encoded by the graphics card. The original stays.
- **Rename many files** with a pattern such as `Trip ##`, or by replacing a part of the names. You see all new names first, and one key takes it back.
- **Send to phone**: scan a code with the phone's camera, no app and no account. The phone can send files back. They go straight through your own network, unencrypted, under an address nobody can guess that closes ten minutes after the last use. As administrator RustPaper opens the firewall for your network during that time.
- **Sort downloads** into folders by kind, by themselves or with one button, and one key takes it back.
- **Sound per app**: the volume page of the quick settings also chooses the speakers or headphones for each program. Windows remembers it.
- **No internet?** The island says whether it is your router or what is behind it, and when your ping jumps. For that it pings 1.1.1.1 every four seconds; you can turn it off.
- **Alt + F4 that means it** ends a program at once, and **nothing steals the keyboard** while you type or play. Both are off at first.
- **`rustfetch`** in any terminal shows your PC beside your wallpaper in pixels, in its colors, or beside a mountain, a katana, a city, a crab and more (`rustfetch --all`).
- **Handy things**: copy a color from the screen, a small live view of any window, paste only the text, keep the PC awake, a sign for Caps Lock, a restart of Explorer from the app wheel, and the keyboard for the window under the mouse.
- **Overview** on Win+Tab: every window of every monitor spread out, live. Click one to go to it, middle click to close it.
- **Drag from anywhere**: hold a key and drag any part of a window to move it, or drag with the right button to change its size.
- **Clipboard history** on Win+V or in the Start menu: the text, pictures and files you copied, with search. It stays in memory on this PC, is never saved, and skips what password managers mark as secret.
- **Start menu**: a clock, the date and twelve programs, on the Windows key and the main monitor. Type to find any other, a file, a Windows setting such as `cmd`, or the answer to a sum. Ctrl+Right turns to a page that asks Google, Ctrl+Left goes back; Enter starts it, Ctrl+Shift+Enter as administrator. Middle click pins, right click opens the folder, runs as administrator or uninstalls. Your name has account settings, lock, switch user and sign out. Hold Shift for a restart into recovery. The Start button still opens the one of Windows. Five styles: a card, the full screen, a list, tiles and a small one.
- **Screenshots** on Win+Shift+S and Print Screen: click a window or drag an area, then draw, hide, write, copy the text in it or pin it above everything. Reading text happens on this PC.
- **Instant replay**: a key saves the last moments of a game as a video, with its sound. The graphics card's own encoder does the work, the recording waits in memory, and nothing is written until you ask.
- **Soundboard**: short sounds on a panel, on the app wheel or on keys of their own. For friends in voice chat it needs a virtual cable that you install yourself.
- **Game stats**: how long you play, by day and by game, in one file on this PC.
- **Game overlay**: FPS, temperatures and load over your games, with [Simple Overlay](https://github.com/kagian2/simple-overlay). One button downloads it, checks it and sets it up; then you show or hide it from the settings or the app wheel. It is a separate program with its own administrator prompt and sensor driver.
- **Lyrics** in the island or on the wallpaper, line by line. Off at first, because it sends the name and artist of each song to [lrclib.net](https://lrclib.net).
- **Plugins**: widgets and wheel actions as small web pages. Each sees only its own folder, and the sites and facts you agreed to. *Make an example* in the settings writes one to start from.
- **Setup files**: a whole look with its colors and wallpaper as one file for somebody else. They hold pictures and videos, never programs.
- **Looks**: twelve whole desktops with a picture of each, used with one click and undone with another. The list can grow on GitHub, and *Send yours* copies your look, without anything about you or your PC, and opens the page for it.
- **Clocks on the desktop** in thirteen designs, from words to flip cards to a terminal, in any color, along with music bars, PC load, the song, games and lyrics.
- **Snow, autumn leaves or cherry petals** fall behind your windows, settle on top of them and on the dock, and fall off when you move a window. They stop while a game has the screen.
- **Profiles** save all of this under a name, together with your wallpapers, and bring it back with a click or `rustpaper profile <name>`. The library, shortcuts, rules and what you pinned stay as they are.
- **Screensaver**: after some minutes without you, the wallpaper fills every monitor until you press a key or move the mouse, and can lock the PC then. It stays away while you play, watch or listen, and the display still goes off when Windows is set to.
- **One speed for every animation**, from half to three times as fast. Keys work at once, also while something still moves.
- **Glass**: the taskbar frosts and magnifies what is really behind it, live, and you choose how much. Title bars get the frosted glass of Windows, which costs the graphics card next to nothing. Title bars that an app draws itself, as Chrome, Discord and Explorer do, stay as they are.
- **Accent color and lock screen** follow the wallpaper.
- **Keyboard and PC lights** follow it too, through [OpenRGB](https://openrgb.org) with its server turned on.

While RustPaper shows a taskbar or dock of its own, the one of Windows is hidden, and it comes back when you quit or choose the Windows default. To bring it back even after a crash, a small library, `rustpaper_taskbar.dll`, is loaded into Explorer. Some antivirus programs may ask about that. Nothing is loaded while the style is set to the Windows default.

Alt+Tab, the Start menu, tiling, the overview, the clipboard history and dragging from anywhere listen to the keyboard while they are on. They only look for their own keys; nothing you type is stored or sent anywhere, with one exception: what you type on the Google page of the Start menu goes to Google, for its suggestions. File search asks the index Windows already has.

Windows keeps the keys and windows of programs that run as administrator away from normal ones, so there Windows' own Alt+Tab opens. Two switches under **Shortcuts** change that, both off at first, and Windows asks you once for either:

- **Run RustPaper as administrator** moves the program to `Program Files`, where only administrators can change it, and adds a task named `RustPaper` to Task Scheduler. Everything then works with those programs too. What you open from the dock and the Start menu keeps normal rights.
- **Only the keys, with a small helper** leaves RustPaper as it is and adds a copy with a task named `RustPaper keys`. It only listens to the keys while such a program is in front, reads no settings, writes no files, and ends with RustPaper.

## Making it yours

- **Every wallpaper has its own look.** Brightness, contrast, color, warmth, blur, speed, zoom and position, changed live and remembered per wallpaper. Unused, they cost nothing; with a strong blur, a 4K clip on two monitors went from 9% to 14% GPU.
- **Two themes for the settings window.** Graphite is plain and dark. Liquid glass puts your wallpaper behind panels that bend and blur it, with sliders for frost, shade and edge refraction.
- **Colors for everything RustPaper draws.** Twenty-one themes such as Catppuccin, Tokyo Night, Nord and Gruvbox, colors made from your wallpaper, or your own in a small text file you can share. Without one, everything looks as before. Colors by [these projects](THIRD-PARTY.md).
- **Accent color** of your choice, or taken from the wallpaper.
- **Parallax**: pictures and films move a little with the mouse. Nothing is drawn for it while the mouse rests.
- **Favorites, search and picture size** in the library.
- **Automatic change** every few minutes to once a day, in order or at random, from everything, your favorites or a playlist.

![The graphite theme](docs/graphite.png)

Also included: a different wallpaper per monitor or one across all of them, sound for one video at a time, and start with Windows.

### Not supported yet

- Wallpaper Engine **scene** and application wallpapers. Scenes use a private format and are a large part of its Workshop.
- The keyboard in web wallpapers. The mouse works, and clicks do too if you turn them on: those on the empty desktop, not on icons or windows.
- Browsing the Steam Workshop.
- Styling Windows' own Start menu.

## Command line

```
rustpaper set <wallpaper> [monitor]    file, folder, or address
rustpaper pause | resume | next | previous | reload | settings | quit
rustpaper pick [next | previous | take | close]
rustpaper start | overview | clipboard | saver
rustpaper profile <name> | save <name> | drop <name>
rustpaper tile left | right | up | down [move | size]
rustpaper tile float | monitor
rustpaper space <n> | next | previous [move]
rustpaper fix | reopen | shelf
rustfetch
rustpaper lock | color | mini | awake | explorer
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

If you turned on **Run RustPaper as administrator** or the helper, turn it off first. Then remove RustPaper in Windows' settings under **Apps**; it asks whether your settings and downloaded wallpapers should go too.

With the zip: turn off **Start with Windows** and whatever you changed under **Desktop**, quit RustPaper, run `rustpaper tidy`, which takes its colors out of other programs and gives Windows its font and folders back, and delete the program and those two folders.

## Building

```
cargo build --release --workspace
cargo test --workspace
```

`src/engine.rs` is the render loop, `src/governor.rs` decides who may draw, `src/render/` has one file per kind of wallpaper, and `src/platform/desktop.rs` gets windows behind the icons. `src/shell.rs` looks after windows and colors, `src/genie.rs` animates them, `src/glass.rs` makes the glass, `src/switcher.rs`, `src/start.rs`, `src/dock.rs` and `src/strip.rs` are Alt+Tab, the Start menu, the dock and the song on the taskbar, `src/tray.rs` collects the tray icons for the dock, `src/crisp.rs` makes sharp icons for the normal taskbar, `src/wallrules.rs`, `src/times.rs`, `src/profiles.rs`, `src/parallax.rs`, `src/click.rs` and `src/saver.rs` are wallpapers for programs, the schedule and the sun, saved looks, movement with the mouse, clicks in web wallpapers and the screensaver, `src/tile.rs`, `src/overview.rs`, `src/grab.rs`, `src/clips.rs` and `src/mixer.rs` are tiling, the overview, dragging from anywhere, the clipboard history and the volume of each app, `src/tap.rs` listens for their keys, `src/hud.rs` fetches and opens Simple Overlay, `src/spaces.rs`, `src/notes.rs`, `src/menu.rs` with `src/files.rs`, `src/looks.rs` with `src/film.rs` and `src/zones.rs`, `src/curtain.rs`, `src/mini.rs` and `src/handy.rs` are workspaces, notifications, the right-click menus, the looks of apps, the lock screen, the small live view and the rest, `src/pack.rs`, `src/tint.rs` and `src/fonts.rs` are icons, the colors of other programs and fonts, `taskbar/` is the library that runs in Explorer, and `setup/` is the installer.

## License

MIT. See [LICENSE](LICENSE). That covers the program, not the wallpapers it downloads. The interactive wallpapers belong to their authors (Dabjulmaros, PavelDoGreat, parambirs, khuong, rocksdanister, BigWings, and those named in the classics pack) under their own licenses.
