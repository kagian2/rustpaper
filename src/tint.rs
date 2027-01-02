//! The colors of the theme in other programs: Windows Terminal, Visual Studio
//! Code and, for those who have changed them with a mod, Discord and Spotify.
//!
//! Each gets them in the way it is made for, as settings or a theme file. What
//! the user has set there stays, and all of ours can be taken out again.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, Once,
        mpsc::{Sender, channel},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::{
    admin, config,
    colors::Rgb,
    theme::{self, Palette, Tones},
};

/// What went wrong, for the settings page.
static WRONG: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn folder(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

/// What the user chose for Discord alone.
pub type Dress = Option<(Palette, config::Wear)>;

static DRESS: Mutex<Dress> = Mutex::new(None);

/// Bring them in line with the settings and the theme, away from the caller.
pub fn configure(c: &config::Tint, dress: Dress) {
    static WORK: Mutex<Option<Sender<(config::Tint, Tones, Dress)>>> = Mutex::new(None);
    static LAST: Mutex<Option<(config::Tint, Tones, Dress)>> = Mutex::new(None);
    static START: Once = Once::new();
    let new = (c.clone(), theme::tones(), dress);
    {
        let mut last = LAST.lock().unwrap();
        // Off since ever: nothing is there to take out.
        let idle = last.is_none() && *c == config::Tint::default();
        if last.as_ref() == Some(&new) {
            return;
        }
        *last = Some(new.clone());
        if idle {
            return;
        }
    }
    START.call_once(|| {
        let (send, asked) = channel::<(config::Tint, Tones, Dress)>();
        *WORK.lock().unwrap() = Some(send);
        crate::load::spawn(move || {
            let mut on = [false; 4];
            while let Ok(mut now) = asked.recv() {
                // A theme that is being chosen changes a few times.
                while let Ok(n) = asked.recv_timeout(Duration::from_millis(400)) {
                    now = n;
                }
                *DRESS.lock().unwrap() = now.2;
                apply(&now.0, &now.1, &mut on);
            }
        });
    });
    if let Some(w) = &*WORK.lock().unwrap() {
        let _ = w.send(new);
    }
}

/// `on`: which ones have ours, from what is known.
fn apply(c: &config::Tint, t: &Tones, on: &mut [bool; 4]) {
    let mut wrong = Vec::new();
    let all: [(&str, bool, fn(Option<&Tones>) -> Result<()>); 4] =
        [("terminal", c.terminal, terminal), ("code", c.code, code), ("discord", c.discord, discord), ("spotify", c.spotify, spotify)];
    for (i, (name, wanted, what)) in all.into_iter().enumerate() {
        if wanted || on[i] {
            match what(wanted.then_some(t)) {
                Ok(()) => log::debug!("{name}: colors {}", if wanted { "set" } else { "removed" }),
                Err(e) => {
                    log::warn!("{name}: {e:#}");
                    wrong.push((name.to_string(), format!("{e:#}")));
                }
            }
        }
        on[i] = wanted;
    }
    *WRONG.lock().unwrap() = wrong;
    crate::cmd::send(crate::cmd::Cmd::Report);
}

/// Take everything of ours out. RustPaper is being removed.
pub fn remove() {
    for (name, what) in [("terminal", terminal as fn(Option<&Tones>) -> Result<()>), ("code", code), ("discord", discord), ("spotify", spotify)] {
        if let Err(e) = what(None) {
            log::debug!("{name}: {e:#}");
        }
    }
}

/// For the settings page: which programs are here, and what went wrong.
pub fn report() -> Value {
    let wrong: Map<String, Value> = WRONG.lock().unwrap().iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    json!({
        "terminal": terminals().iter().any(|p| p.is_file()),
        "code": !codes().is_empty(),
        "discord": !discords().is_empty(),
        "spotify": spicetify().is_some(),
        "wrong": wrong,
    })
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn mix(a: [u8; 3], b: [u8; 3], k: f32) -> [u8; 3] {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * k).round() as u8)
}

/// The sixteen colors of a terminal, dark ones first.
fn sixteen(t: &Tones) -> [[u8; 3]; 16] {
    // Red to magenta keep their names, so that programs mean what they show.
    let hues = [[0xe0, 0x6c, 0x75], [0x8f, 0xc3, 0x7e], [0xe2, 0xb8, 0x6b], [0x61, 0xa6, 0xef], [0xc0, 0x7c, 0xdc], [0x56, 0xb9, 0xc4]];
    let ours = hues.map(|h| theme::clear_on(mix(h, t.accent, 0.16), t));
    let bright = ours.map(|c| theme::clear_on(mix(c, if t.light { [0; 3] } else { [255; 3] }, 0.24), t));
    let (dark, grey) = (mix(t.base, t.text, 0.16), mix(t.base, t.text, 0.55));
    let mut out = [[0; 3]; 16];
    out[0] = if t.light { t.text } else { dark };
    out[1..7].copy_from_slice(&ours);
    out[7] = if t.light { grey } else { mix(t.base, t.text, 0.85) };
    out[8] = grey;
    out[9..15].copy_from_slice(&bright);
    out[15] = if t.light { mix(t.base, t.text, 0.3) } else { t.text };
    out
}

/// Only if that is something else: programs watch these files.
fn write(file: &Path, text: &str) -> Result<bool> {
    if std::fs::read_to_string(file).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(file, text).with_context(|| format!("writing {}", file.display()))?;
    Ok(true)
}

// ---- Windows Terminal: a fragment, which is a file with settings that other
// programs may leave beside those of the user.

fn terminals() -> Vec<PathBuf> {
    let local = folder("LOCALAPPDATA");
    let packages = ["Microsoft.WindowsTerminal_8wekyb3d8bbwe", "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe"];
    let mut all: Vec<_> = packages.iter().map(|p| local.join("Packages").join(p).join(r"LocalState\settings.json")).collect();
    all.push(local.join(r"Microsoft\Windows Terminal\settings.json"));
    all
}

fn terminal(t: Option<&Tones>) -> Result<()> {
    let ours = folder("LOCALAPPDATA").join(r"Microsoft\Windows Terminal\Fragments\RustPaper");
    let files: Vec<_> = terminals().into_iter().filter(|p| p.is_file()).collect();
    let changed = match t {
        None if ours.exists() => {
            std::fs::remove_file(ours.join("colors.json"))?;
            let _ = std::fs::remove_dir(&ours);
            true
        }
        None => false,
        Some(t) => {
            ensure!(!files.is_empty(), "Windows Terminal has not been opened on this PC yet");
            let ids: Vec<String> = files.iter().flat_map(|f| profiles(&std::fs::read_to_string(f).unwrap_or_default())).collect();
            write(&ours.join("colors.json"), &serde_json::to_string_pretty(&fragment(t, &ids))?)?
        }
    };
    if changed {
        // It reads fragments when its own settings are written.
        for f in files {
            let f = std::fs::File::options().write(true).open(f)?;
            f.set_modified(std::time::SystemTime::now())?;
        }
    }
    Ok(())
}

/// The ids of all profiles in its settings.
fn profiles(settings: &str) -> Vec<String> {
    let mut all: Vec<String> = settings.split("\"guid\"").skip(1).filter_map(|p| {
        let id = p.split('"').nth(1)?;
        (id.len() == 38 && id.starts_with('{') && id.ends_with('}')).then(|| id.to_lowercase())
    }).collect();
    all.sort();
    all.dedup();
    all
}

fn fragment(t: &Tones, ids: &[String]) -> Value {
    const NAMES: [&str; 16] = [
        "black", "red", "green", "yellow", "blue", "purple", "cyan", "white",
        "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightPurple", "brightCyan", "brightWhite",
    ];
    let mut scheme = json!({
        "name": "RustPaper", "background": hex(t.base), "foreground": hex(t.text),
        "cursorColor": hex(t.accent), "selectionBackground": hex(mix(t.base, t.accent, 0.4)),
    });
    for (n, c) in NAMES.iter().zip(sixteen(t)) {
        scheme[n] = json!(hex(c));
    }
    json!({
        "profiles": ids.iter().map(|i| json!({ "updates": i, "colorScheme": "RustPaper" })).collect::<Vec<_>>(),
        "schemes": [scheme],
    })
}

// ---- Visual Studio Code and its relatives: one entry in the settings, which
// may have comments and whatever else the user wrote.

fn codes() -> Vec<PathBuf> {
    let all = ["Code", "Code - Insiders", "VSCodium", "Cursor", "Windsurf"];
    all.iter().map(|n| folder("APPDATA").join(n).join("User")).filter(|p| p.is_dir()).map(|p| p.join("settings.json")).collect()
}

fn code(t: Option<&Tones>) -> Result<()> {
    let all = codes();
    ensure!(t.is_none() || !all.is_empty(), "Visual Studio Code has not been opened on this PC yet");
    for file in all {
        let old = match std::fs::read(&file) {
            Ok(b) => String::from_utf8(b).context("its settings are not plain text")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && t.is_some() => "{\n}\n".into(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let bare = without(&old);
        let new = match t {
            Some(t) => with(&bare, &serde_json::to_string(&code_colors(t))?).with_context(|| format!("{} could not be read", file.display()))?,
            None => bare,
        };
        if new != old {
            // How it was before ours, should anybody ever need it.
            let kept = config::local_dir().join("code-settings-before.json");
            if t.is_some() && !old.contains(BEGIN) && !old.trim().is_empty() {
                let _ = write(&kept, &old);
            }
            write(&file, &new)?;
        }
    }
    Ok(())
}

const KEY: &str = "\"workbench.colorCustomizations\"";
/// Around what is ours. The entry `[*]` is for all themes.
const BEGIN: &str = "/* RustPaper */";
const END: &str = "/* end of RustPaper */";
/// The whole entry, if the user has none.
const MADE: &str = "\n    \"workbench.colorCustomizations\": {";

/// One step through JSON with comments: where the next piece ends, and
/// whether it says something. Strings and comments are one piece.
fn piece(s: &str, at: usize) -> Option<(usize, bool)> {
    let rest = &s[at..];
    let c = rest.chars().next()?;
    Some(match c {
        '"' => {
            let mut skip = false;
            let end = rest[1..].char_indices().find(|(_, c)| {
                let end = *c == '"' && !skip;
                skip = *c == '\\' && !skip;
                end
            })?;
            (at + 1 + end.0 + 1, true)
        }
        '/' if rest.starts_with("//") => (at + rest.find('\n').unwrap_or(rest.len()), false),
        '/' if rest.starts_with("/*") => (at + rest.find("*/")? + 2, false),
        c if c.is_whitespace() || c == '\u{feff}' => (at + c.len_utf8(), false),
        c => (at + c.len_utf8(), true),
    })
}

/// Right after the `{` of all settings, and of the one with the colors.
fn places(s: &str) -> Option<(usize, Option<usize>)> {
    let (mut at, mut deep, mut first, mut key, mut colors) = (0, 0, None, None, None);
    while at < s.len() {
        let (end, says) = piece(s, at)?;
        if says {
            match &s[at..end] {
                "{" | "[" => {
                    deep += 1;
                    if deep == 1 {
                        if first.is_some() || &s[at..end] == "[" {
                            return None;
                        }
                        first = Some(end);
                    }
                    if deep == 2 && key.take() == Some(KEY) && &s[at..end] == "{" {
                        colors = Some(end);
                    }
                }
                "}" | "]" => deep -= 1,
                ":" => {}
                t if deep == 1 => key = t.starts_with('"').then_some(t),
                _ => {}
            }
            if deep < 0 {
                return None;
            }
        }
        at = end;
    }
    (deep == 0).then_some((first?, colors))
}

/// Whether something follows there before the `}`.
fn more(s: &str, mut at: usize) -> Option<bool> {
    loop {
        let (end, says) = piece(s, at)?;
        if says {
            return Some(&s[at..end] != "}");
        }
        at = end;
    }
}

fn with(s: &str, colors: &str) -> Option<String> {
    let s = if s.trim().is_empty() { "{\n}\n" } else { s };
    let (first, there) = places(s)?;
    let comma = |at| more(s, at).map(|m| if m { "," } else { "" });
    let ours = |comma: &str| format!("{BEGIN}\"[*]\": {colors}{comma}{END}");
    Some(match there {
        Some(at) => format!("{}{}{}", &s[..at], ours(comma(at)?), &s[at..]),
        None => format!("{}{MADE}{}}}{}{}", &s[..first], ours(""), comma(first)?, &s[first..]),
    })
}

fn without(s: &str) -> String {
    let mut s = s.to_string();
    while let Some(a) = s.find(BEGIN) {
        let Some(b) = s[a..].find(END) else { break };
        s.replace_range(a..a + b + END.len(), "");
        // The entry was ours too, if nothing is left in it.
        let empty = |end: &str| s[..a].ends_with(MADE) && s[a..].starts_with(end);
        let end = if empty("},") { 2 } else if empty("}") { 1 } else { 0 };
        if end > 0 {
            s.replace_range(a - MADE.len()..a + end, "");
        }
    }
    s
}

fn code_colors(t: &Tones) -> Value {
    let s = |c: [u8; 3]| json!(hex(c));
    let clear = |c: [u8; 3], a: u8| json!(format!("{}{a:02x}", hex(c)));
    let deep = if t.light { mix(t.base, t.raised, 0.5) } else { mix(t.base, [0; 3], 0.25) };
    let mut m = Map::new();
    let mut set = |keys: &[&str], v: Value| keys.iter().for_each(|k| drop(m.insert(k.to_string(), v.clone())));
    set(&["editor.background", "editorGutter.background", "terminal.background", "tab.activeBackground", "breadcrumb.background", "panel.background"], s(t.base));
    set(&["sideBar.background", "sideBarSectionHeader.background", "activityBar.background", "titleBar.activeBackground", "titleBar.inactiveBackground",
        "statusBar.background", "statusBar.noFolderBackground", "editorGroupHeader.tabsBackground", "tab.inactiveBackground"], s(deep));
    set(&["editorWidget.background", "input.background", "dropdown.background", "quickInput.background", "menu.background", "notifications.background",
        "editorHoverWidget.background", "editorSuggestWidget.background"], s(t.raised));
    set(&["foreground", "editor.foreground", "sideBar.foreground", "sideBarTitle.foreground", "activityBar.foreground", "titleBar.activeForeground", "tab.activeForeground",
        "input.foreground", "dropdown.foreground", "menu.foreground", "terminal.foreground", "list.activeSelectionForeground"], s(t.text));
    set(&["statusBar.foreground", "tab.inactiveForeground", "activityBar.inactiveForeground", "titleBar.inactiveForeground", "descriptionForeground"], s(t.quiet));
    set(&["focusBorder", "activityBar.activeBorder", "tab.activeBorderTop", "panelTitle.activeBorder", "progressBar.background", "editorCursor.foreground", "terminalCursor.foreground"], s(t.accent));
    set(&["button.background", "badge.background", "activityBarBadge.background", "statusBarItem.remoteBackground"], s(t.accent));
    set(&["button.foreground", "badge.foreground", "activityBarBadge.foreground", "statusBarItem.remoteForeground"], s(t.on_accent));
    set(&["textLink.foreground", "list.highlightForeground", "editorLineNumber.activeForeground"], s(theme::clear_on(t.accent, t)));
    set(&["list.activeSelectionBackground", "list.inactiveSelectionBackground", "menu.selectionBackground"], clear(t.accent, 0x3a));
    set(&["list.hoverBackground", "editor.lineHighlightBackground"], clear(t.text, 0x0f));
    set(&["editor.selectionBackground", "terminal.selectionBackground"], clear(t.accent, 0x50));
    set(&["sideBar.border", "activityBar.border", "titleBar.border", "statusBar.border", "panel.border", "editorGroup.border", "tab.border", "editorGroupHeader.tabsBorder"], clear(t.text, 0x14));
    const NAMES: [&str; 8] = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];
    for (i, c) in sixteen(t).into_iter().enumerate() {
        m.insert(format!("terminal.ansi{}{}", if i > 7 { "Bright" } else { "" }, NAMES[i % 8]), s(c));
    }
    m.into()
}

// ---- Discord: a theme file for its mods. Whoever has none keeps Discord as it is.

fn discords() -> Vec<PathBuf> {
    let all = ["Vencord", "BetterDiscord", "vesktop", "Equicord"];
    all.iter().map(|n| folder("APPDATA").join(n)).filter(|p| p.is_dir()).map(|p| p.join(r"themes\RustPaper.theme.css")).collect()
}

fn discord(t: Option<&Tones>) -> Result<()> {
    let all = discords();
    ensure!(t.is_none() || !all.is_empty(), "Discord can only be colored with a mod like Vencord, which is not installed");
    for f in all {
        match t {
            Some(t) => drop(write(&f, &DRESS.lock().unwrap().as_ref().map_or_else(|| discord_css(t), |(p, w)| midnight(p, w)))?),
            None if f.exists() => std::fs::remove_file(f)?,
            None => {}
        }
    }
    Ok(())
}

fn discord_css(t: &Tones) -> String {
    let deep = if t.light { mix(t.base, t.raised, 0.5) } else { mix(t.base, [0; 3], 0.25) };
    let clear = |a: f32| format!("rgb({} {} {} / {a})", t.text[0], t.text[1], t.text[2]);
    let mut vars = String::new();
    let mut set = |names: &str, v: String| names.split(' ').for_each(|n| vars.push_str(&format!("  --{n}: {v} !important;\n")));
    set("background-base-lowest background-tertiary bg-base-tertiary", hex(deep));
    set("background-base-lower background-secondary background-secondary-alt bg-base-secondary", hex(mix(deep, t.base, 0.5)));
    set("background-base-low background-primary bg-base-primary chat-background-default", hex(t.base));
    set("background-surface-high background-surface-higher background-surface-highest background-floating modal-background channeltextarea-background input-background", hex(t.raised));
    set("text-default text-normal header-primary interactive-active text-strong", hex(t.text));
    set("text-muted text-subtle header-secondary interactive-normal channels-default", hex(t.quiet));
    set("text-link", hex(theme::clear_on(t.accent, t)));
    set("brand-500 brand-experiment button-filled-brand-background", hex(t.accent));
    set("brand-560 button-filled-brand-background-hover", hex(mix(t.accent, t.base, 0.15)));
    set("background-modifier-hover background-mod-subtle", clear(0.06));
    set("background-modifier-selected background-mod-normal", clear(0.1));
    set("border-subtle border-faint", clear(0.08));
    format!("/**\n * @name RustPaper\n * @author RustPaper\n * @version 1.0.0\n * @description The colors of your RustPaper theme. Written anew when they change.\n */\n\n.theme-dark, .theme-light, .visual-refresh {{\n{vars}}}\n")
}

/// Discord in the clothes of Midnight by refact0r (MIT), which its author
/// keeps in step with Discord: panels with air between them, and every
/// picture as it is. Only its settings are ours. See THIRD-PARTY.md.
fn midnight(p: &Palette, w: &config::Wear) -> String {
    let light = theme::bright(p.base) > theme::bright(p.text);
    let back = if light { mix(p.base, p.raised, 0.6) } else { mix(p.base, [0; 3], 0.35) };
    let (card, button) = (p.base, mix(p.base, p.raised, 0.8));
    let has = |what: &str| w.extras.iter().any(|e| e == what);
    let flag = |on: bool| if on { "on" } else { "off" };
    let gap = if has("tight") { 4 } else { 12 };
    let mut body = format!("  --font: '';\n  --code-font: '';\n  --gap: {gap}px;\n  --divider-thickness: 3px;\n  --border-thickness: 1px;\n  --radius-lg: {0}px;\n  --radius-md: {1}px;\n  --radius-sm: {2}px;\n", w.round.min(20), w.round.min(20) * 2 / 3, w.round.min(20) / 2);
    let mut put = |k: &str, v: &str| body += &format!("  --{k}: {v};\n");
    for (k, v) in [
        ("animations", flag(!has("still"))), ("list-item-transition", "0.15s ease"), ("dms-icon-svg-transition", "0.3s ease"), ("border-hover-transition", "0.15s ease"),
        ("top-bar-height", "var(--gap)"), ("top-bar-button-position", "titlebar"), ("top-bar-title-position", "off"), ("subtle-top-bar-title", "off"),
        ("custom-window-controls", flag(has("dots"))), ("window-control-size", "13px"),
        ("custom-dms-icon", "off"), ("custom-dms-background", "off"), ("background-image", "off"),
        ("transparency-tweaks", "off"), ("remove-bg-layer", "off"), ("panel-blur", "off"), ("bg-floating", "var(--bg-3)"),
        ("custom-chatbar", if has("split-chat") { "separated" } else { "off" }), ("chatbar-height", if has("split-chat") { "56px" } else { "47px" }),
        ("small-user-panel", flag(!has("big-panel"))),
    ] {
        put(k, v);
    }
    let mut root = String::from("  --colors: on;\n");
    let clear = |c: Rgb, a: f32| format!("rgb({} {} {} / {a})", c[0], c[1], c[2]);
    let mut put = |k: &str, v: String| root += &format!("  --{k}: {v};\n");
    let on = if theme::bright(p.accent) > 0.5 { mix(p.accent, [0; 3], 0.86) } else { [255; 3] };
    put("text-0", hex(on));
    for (i, k) in [0.0, 0.07, 0.16, 0.36, 0.58].into_iter().enumerate() {
        put(&format!("text-{}", i + 1), hex(mix(p.text, card, k)));
    }
    for (i, c) in [mix(button, p.text, 0.1), button, back, card].into_iter().enumerate() {
        put(&format!("bg-{}", i + 1), hex(c));
    }
    for (k, a) in [("hover", 0.06), ("active", 0.1), ("active-2", 0.16), ("message-hover", 0.025), ("border-light", 0.05), ("border", 0.08), ("border-hover", 0.12), ("button-border", 0.1)] {
        put(k, clear(p.text, a));
    }
    for i in 0..5 {
        let c = if i < 2 { p.accent } else { mix(p.accent, card, (i - 2) as f32 * 0.12) };
        put(&format!("accent-{}", i + 1), hex(c));
    }
    put("accent-new", hex(p.bad));
    for (k, c, a) in [("mention", p.accent, 0.12), ("mention-hover", p.accent, 0.07), ("reply", p.text, 0.08), ("reply-hover", p.text, 0.05)] {
        put(k, format!("linear-gradient(to right, {} 40%, transparent)", clear(c, a)));
    }
    // What these mean is known by heart, so they stay as Discord has them.
    for (k, c) in [("online", "#40a258"), ("dnd", "#d83a41"), ("idle", "#cc954c"), ("streaming", "#9147ff")] {
        put(k, c.into());
    }
    put("offline", hex(mix(p.text, card, 0.5)));
    for (name, h) in [("red", 20), ("green", 155), ("blue", 250), ("yellow", 85), ("purple", 305)] {
        for i in 0..5 {
            put(&format!("{name}-{}", i + 1), format!("oklch({}% 0.13 {h})", 75 - i * 5));
        }
    }
    format!("/**\n * @name RustPaper\n * @author RustPaper, with Midnight by refact0r\n * @version 2.0.0\n * @description Your RustPaper look for Discord, on top of Midnight by refact0r (MIT License). Written anew when it changes.\n * @source https://github.com/refact0r/midnight-discord\n */\n\n@import url('https://refact0r.github.io/midnight-discord/build/midnight.css');\n\nbody {{\n{body}}}\n\n:root {{\n{root}}}\n")
}

// ---- Spotify: a theme for Spicetify.

fn spicetify() -> Option<PathBuf> {
    Some(folder("APPDATA").join("spicetify")).filter(|p| p.is_dir())
}

fn spotify(t: Option<&Tones>) -> Result<()> {
    let Some(dir) = spicetify().map(|d| d.join(r"Themes\RustPaper")) else {
        ensure!(t.is_none(), "Spotify can only be colored with Spicetify, which is not installed");
        return Ok(());
    };
    match t {
        Some(t) => {
            write(&dir.join("color.ini"), &spotify_ini(t))?;
            write(&dir.join("user.css"), "/* Only the colors, from color.ini. */\n")?;
        }
        // As long as Spicetify is set to it, it has to stay.
        None if dir.exists() && !std::fs::read_to_string(dir.join(r"..\..\config-xpui.ini")).is_ok_and(|c| c.contains("RustPaper")) => std::fs::remove_dir_all(dir)?,
        None => {}
    }
    Ok(())
}

fn spotify_ini(t: &Tones) -> String {
    let deep = if t.light { mix(t.base, t.raised, 0.5) } else { mix(t.base, [0; 3], 0.25) };
    let c = |c: [u8; 3]| hex(c)[1..].to_string();
    let all = [
        ("text", c(t.text)), ("subtext", c(t.quiet)), ("main", c(t.base)), ("main-elevated", c(t.raised)), ("highlight", c(t.raised)),
        ("highlight-elevated", c(mix(t.raised, t.text, 0.08))), ("sidebar", c(deep)), ("player", c(deep)), ("card", c(t.raised)), ("shadow", c([0; 3])),
        ("selected-row", c(t.quiet)), ("button", c(t.accent)), ("button-active", c(mix(t.accent, t.text, 0.15))), ("button-disabled", c(mix(t.base, t.text, 0.3))),
        ("tab-active", c(t.raised)), ("notification", c(t.accent)), ("notification-error", c(t.bad)), ("misc", c(t.quiet)),
    ];
    format!("[rustpaper]\n{}", all.map(|(k, v)| format!("{k} = {v}\n")).concat())
}

/// Tell Spicetify to use it, which starts Spotify again.
pub fn apply_spotify() -> Result<()> {
    let tool = folder("LOCALAPPDATA").join(r"spicetify\spicetify.exe");
    if !tool.is_file() {
        bail!("Spicetify is not installed");
    }
    let tool = tool.display().to_string();
    // As the user: it refuses to run as administrator.
    let script = format!("/c \"\"{tool}\" config current_theme RustPaper color_scheme rustpaper && \"{tool}\" apply\"");
    admin::start_normal("cmd.exe", &script, "", "open")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tones() -> Tones {
        Tones { base: [20, 22, 28], raised: [36, 38, 46], text: [236, 236, 240], accent: [221, 122, 80], bad: [242, 112, 122], quiet: [160, 162, 170], on_accent: [16, 16, 18], light: false }
    }

    /// Without comments and commas at the end, as Visual Studio Code reads it.
    fn parse(s: &str) -> Value {
        let (mut out, mut at) = (String::new(), 0);
        while at < s.len() {
            let (end, says) = piece(s, at).unwrap();
            if says {
                if matches!(&s[at..end], "}" | "]") && out.ends_with(',') {
                    out.pop();
                }
                out.push_str(&s[at..end]);
            }
            at = end;
        }
        serde_json::from_str(out.trim_start_matches('\u{feff}')).unwrap_or_else(|e| panic!("{e}: {out}"))
    }

    #[test]
    fn settings_of_code_keep_everything_else() {
        let colors = serde_json::to_string(&code_colors(&tones())).unwrap();
        let all = [
            "{\n    \"workbench.colorTheme\": \"SynthWave 84\",\n    \"security.workspace.trust.untrustedFiles\": \"open\"\n}",
            "{\n}\n",
            "{}",
            "\u{feff}// mine: { \"a\"\r\n{\r\n  /* \"workbench.colorCustomizations\": { */ \"a\": [1, {\"b\": \"}\\\"\"}], // }\r\n}\r\n",
            "{ \"workbench.colorCustomizations\": { \"editor.background\": \"#123456\", // why\n }, \"z\": true }",
            "{ \"workbench.colorCustomizations\": {} }",
            "{ \"x\": { \"workbench.colorCustomizations\": { \"no\": 1 } } }",
        ];
        for s in all {
            let new = with(s, &colors).unwrap();
            assert_eq!(without(&new), s, "taken out again without a trace");
            let v = parse(&new);
            assert_eq!(v["workbench.colorCustomizations"]["[*]"]["editor.background"], "#14161c", "{new}");
            let mut old = parse(s);
            old["workbench.colorCustomizations"]["[*]"] = v["workbench.colorCustomizations"]["[*]"].clone();
            assert_eq!(old, v);
            // Once more with other colors.
            let again = with(&without(&new), "{}").unwrap();
            assert_eq!(without(&again), s);
        }
        // Nothing is written into what cannot be understood.
        for s in ["{", "[]", "{ \"a\": \"b }", "{} {}", "{ /* "] {
            assert!(with(s, &colors).is_none(), "{s}");
        }
    }

    #[test]
    fn terminal_gets_a_scheme_for_all_profiles() {
        let ids = profiles("{ \"list\": [ { \"guid\": \"{61C54BBD-c2c6-5271-96e7-009a87ff44bf}\" }, {\"guid\" : \"{61c54bbd-c2c6-5271-96e7-009a87ff44bf}\"}, {\"guid\": \"x\"} ] }");
        assert_eq!(ids, ["{61c54bbd-c2c6-5271-96e7-009a87ff44bf}"]);
        let f = fragment(&tones(), &ids);
        assert_eq!((f["profiles"][0]["colorScheme"].as_str(), f["schemes"][0]["background"].as_str()), (Some("RustPaper"), Some("#14161c")));
        assert_eq!(f["schemes"][0].as_object().unwrap().len(), 21);
    }

    #[test]
    fn mods_get_files_that_make_sense() {
        let css = discord_css(&tones());
        assert!(css.starts_with("/**\n * @name RustPaper") && css.matches('{').count() == css.matches('}').count() && css.contains("--brand-500: #dd7a50 !important;"));
        let css = midnight(&theme::palette("graphite").unwrap(), &config::Wear { round: 14, extras: vec!["dots".into()], ..Default::default() });
        assert!(css.starts_with("/**\n * @name RustPaper") && css.matches('{').count() == css.matches('}').count() && css.contains("--custom-window-controls: on;") && css.contains("--radius-lg: 14px;"));
        // Servers and people keep their pictures as they are.
        assert!(!css.contains("grayscale") && !css.contains("filter"));
        let ini = spotify_ini(&tones());
        assert!(ini.starts_with("[rustpaper]\ntext = ececf0\n") && ini.lines().skip(1).all(|l| l.split(" = ").nth(1).is_some_and(|v| v.len() == 6)));
    }
}
