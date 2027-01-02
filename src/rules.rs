//! What is different for the windows of single programs: what the user said
//! about them, and a guess which of them are games.
//!
//! Asked about every window again and again, so what is known about one is
//! kept. A program is only ever asked for its file name, and never read.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

use crate::{
    config::{self, Rule},
    genie, icons,
    platform::{self, class_name},
};

/// What a window belongs to.
struct Known {
    /// In small letters.
    path: String,
    name: String,
    game: bool,
}

static RULES: RwLock<Vec<Rule>> = RwLock::new(Vec::new());
/// By window and process: Windows gives the numbers of both out again.
static KNOWN: Mutex<Option<HashMap<(isize, u32), Arc<Known>>>> = Mutex::new(None);

pub fn configure(c: &config::Rules) {
    RULES.write().unwrap().clone_from(&c.apps);
}

fn known(h: HWND) -> Option<Arc<Known>> {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
    if process == 0 {
        return None;
    }
    let key = (h.0 as isize, process);
    if let Some(k) = KNOWN.lock().unwrap().as_ref().and_then(|all| all.get(&key)) {
        return Some(k.clone());
    }
    let mut file = icons::program(h).unwrap_or_default();
    let mut sure = true;
    if file.to_lowercase().ends_with(r"\applicationframehost.exe") {
        // Windows lends Store apps this frame. The app itself comes into it a
        // moment later.
        match inside(h, process).and_then(icons::program) {
            Some(f) => file = f,
            None => sure = false,
        }
    }
    let path = file.to_lowercase();
    let game = looks_like_game(&path, &class_name(h));
    let k = Arc::new(Known { game, path, name: file.rsplit('\\').next().unwrap_or_default().into() });
    if sure {
        let mut all = KNOWN.lock().unwrap();
        let all = all.get_or_insert_default();
        if all.len() >= 256 {
            all.retain(|k, _| unsafe { IsWindow(Some(HWND(k.0 as _))) }.as_bool());
        }
        all.insert(key, k.clone());
    }
    Some(k)
}

/// The window of another program inside a frame.
fn inside(frame: HWND, process: u32) -> Option<HWND> {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> windows_core::BOOL {
        unsafe {
            let (frame, found) = &mut *(out.0 as *mut (u32, Option<HWND>));
            let mut process = 0;
            GetWindowThreadProcessId(h, Some(&mut process));
            if process != *frame {
                *found = Some(h);
            }
            found.is_none().into()
        }
    }
    let mut look = (process, None);
    let _ = unsafe { EnumChildWindows(Some(frame), Some(each), LPARAM(&mut look as *mut _ as isize)) };
    look.1
}

/// Where stores put games, and what the windows of the usual engines are
/// called. Better to miss one than to take a tool for a game.
fn looks_like_game(path: &str, class: &str) -> bool {
    const FOLDERS: [&str; 9] = [
        r"\steamapps\common\", r"\epic games\", r"\gog games\", r"\gog galaxy\games\", r"\riot games\", r"\xboxgames\", r"\ea games\",
        r"\origin games\", r"\ubisoft game launcher\games\",
    ];
    const TOOLS: [&str; 22] = [
        r"\epic games\launcher\", r"\epic games\ue_", r"\epic games\directxredist\", r"\riot games\riot client\", r"\steamworks shared\",
        r"\common\wallpaper_engine\", r"\common\steamvr\", r"\common\blender\", r"\common\obs studio\", r"\common\aseprite\", r"\common\krita\",
        r"\common\godot engine\", r"\common\soundpad\", r"\common\displayfusion\", r"\common\borderless gaming\", r"\common\lossless scaling\",
        r"\common\sourcefilmmaker\", r"\common\vtube studio\", r"\common\rpg maker", r"\common\gamemaker", r"\unrealeditor.exe", r"\ue4editor.exe",
    ];
    if TOOLS.iter().any(|t| path.contains(t)) {
        return false;
    }
    FOLDERS.iter().any(|f| path.contains(f))
        || matches!(class, "UnrealWindow" | "UnityWndClass" | "Valve001" | "LWJGL")
        // Minecraft, by way of Java.
        || class == "GLFW30" && path.ends_with(r"\javaw.exe")
}

/// The same program, whatever way it is written.
pub fn same(rule: &str, name: &str) -> bool {
    !name.is_empty() && rule.rsplit(['\\', '/']).next().is_some_and(|r| r.trim().to_lowercase() == name.to_lowercase())
}

/// What the user wants for the program of a window.
pub fn of(h: HWND) -> Option<Rule> {
    if RULES.read().unwrap().is_empty() {
        return None;
    }
    let k = known(h)?;
    RULES.read().unwrap().iter().find(|r| same(&r.app, &k.name)).cloned()
}

/// A rule that asks for nothing says: this is like all others, and no game.
fn blank(r: &Rule) -> bool {
    *r == Rule { app: r.app.clone(), ..Default::default() }
}

fn left_alone(rule: Option<&Rule>, game: bool) -> bool {
    match rule {
        Some(r) => r.plain || game && !blank(r),
        None => game,
    }
}

/// Whether it is likely a game, also one in a window of its own.
pub fn game(h: HWND) -> bool {
    known(h).is_some_and(|k| k.game) && !of(h).is_some_and(|r| blank(&r))
}

/// Never touched, because the user says so or because it is likely a game.
pub fn plain(h: HWND) -> bool {
    left_alone(of(h).as_ref(), known(h).is_some_and(|k| k.game))
}

/// Not for tiling.
pub fn loose(h: HWND) -> bool {
    plain(h) || of(h).is_some_and(|r| r.float || r.top)
}

/// The path of its program in small letters, or nothing.
pub fn path(h: HWND) -> String {
    known(h).map(|k| k.path.clone()).unwrap_or_default()
}

/// The file name of its program, or nothing.
pub fn name(h: HWND) -> String {
    known(h).map(|k| k.name.clone()).unwrap_or_default()
}

/// What a menu says about a program, and changes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum What {
    Float,
    Plain,
    Top,
}

/// A program and how it is treated now.
#[derive(Clone, PartialEq, Debug)]
pub struct About {
    rule: Rule,
    game: bool,
}

/// By one of its windows, or by its file.
pub fn about(window: Option<HWND>, file: &str) -> Option<About> {
    let (name, game) = match window.and_then(known) {
        Some(k) => (k.name.clone(), k.game),
        None => (file.rsplit('\\').next()?.to_string(), looks_like_game(&file.to_lowercase(), "")),
    };
    if name.is_empty() {
        return None;
    }
    let rule = RULES.read().unwrap().iter().find(|r| same(&r.app, &name)).cloned();
    // One that says "no game" is there from here on, see `turned`.
    let game = game && !rule.as_ref().is_some_and(blank);
    Some(About { rule: rule.unwrap_or(Rule { app: name, ..Default::default() }), game })
}

impl About {
    pub fn app(&self) -> &str {
        &self.rule.app
    }

    pub fn on(&self, what: What) -> bool {
        match what {
            What::Float => self.rule.float,
            What::Plain => self.rule.plain || self.game,
            What::Top => self.rule.top,
        }
    }

    /// Whether it can be changed: next to other wishes there is no way to say
    /// that something is no game.
    pub fn may(&self, what: What) -> bool {
        what != What::Plain || !self.game || blank(&Rule { plain: false, ..self.rule.clone() })
    }

    fn turned(&self, what: What) -> Rule {
        let mut r = self.rule.clone();
        match what {
            What::Float => r.float = !r.float,
            What::Plain => r.plain = !self.on(what),
            What::Top => r.top = !r.top,
        }
        r
    }

    /// All rules, with this one the other way round.
    pub fn turn(&self, what: What) -> Vec<Rule> {
        let mut all = RULES.read().unwrap().clone();
        let new = self.turned(what);
        let keep = !blank(&new) || self.game && what == What::Plain;
        let at = all.iter().position(|r| same(&r.app, &new.app));
        match (at, keep) {
            (Some(i), true) => all[i] = new,
            (Some(i), false) => drop(all.remove(i)),
            (None, true) => all.push(new),
            (None, false) => {}
        }
        all
    }
}

fn info(m: HMONITOR) -> MONITORINFO {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(m, &mut info) };
    info
}

fn dpi(m: HMONITOR) -> u32 {
    let (mut x, mut y) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    x.max(48)
}

/// The middle of a room, as large as it was but at most `part` of the room.
fn middle((w, h): (i32, i32), scale: f32, room: RECT, part: f32) -> RECT {
    let most = |v: i32, all: i32| ((v as f32 * scale) as i32).min((all as f32 * part) as i32).max(1);
    let (w, h) = (most(w, room.right - room.left), most(h, room.bottom - room.top));
    let (x, y) = ((room.left + room.right - w) / 2, (room.top + room.bottom - h) / 2);
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// Where a window goes to be in the middle of this monitor. On one with
/// another scale it gets that much larger or smaller.
pub fn center(h: HWND, m: HMONITOR, part: f32) -> Option<RECT> {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(h, &mut p) }.ok()?;
    let r = p.rcNormalPosition;
    let from = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    Some(middle((r.right - r.left, r.bottom - r.top), dpi(m) as f32 / dpi(from) as f32, info(m).rcWork, part))
}

/// Where it is once it is neither minimized nor maximized.
pub fn set_normal(h: HWND, to: RECT, show: SHOW_WINDOW_CMD) -> windows_core::Result<()> {
    // It counts from the corner of the work area of its monitor.
    let i = info(unsafe { MonitorFromRect(&to, MONITOR_DEFAULTTONEAREST) });
    let (x, y) = (i.rcWork.left - i.rcMonitor.left, i.rcWork.top - i.rcMonitor.top);
    let p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        flags: WPF_ASYNCWINDOWPLACEMENT,
        showCmd: show.0 as u32,
        rcNormalPosition: RECT { left: to.left - x, top: to.top - y, right: to.right - x, bottom: to.bottom - y },
        ..Default::default()
    };
    unsafe { SetWindowPlacement(h, &p) }
}

/// See that a window gets where it was sent: on a monitor with another scale
/// programs change their size once more. Takes a moment.
pub fn settle(h: HWND, to: RECT) {
    let mut now = RECT::default();
    let still = |now: &mut RECT| unsafe { !IsIconic(h).as_bool() && !IsZoomed(h).as_bool() && !platform::moving() && GetWindowRect(h, now).is_ok() };
    std::thread::sleep(Duration::from_millis(150));
    if !still(&mut now) || now == to {
        return;
    }
    let _ = unsafe { SetWindowPos(h, None, to.left, to.top, to.right - to.left, to.bottom - to.top, genie::QUIET) };
    std::thread::sleep(Duration::from_millis(150));
    // It has a size of its own.
    if still(&mut now) {
        let (x, y) = ((to.left + to.right - now.right + now.left) / 2, (to.top + to.bottom - now.bottom + now.top) / 2);
        if (x - now.left).abs() + (y - now.top).abs() > 4 {
            let _ = unsafe { SetWindowPos(h, None, x, y, 0, 0, genie::QUIET | SWP_NOSIZE) };
        }
    }
}

/// A window has opened: put it on the monitor the user wants it on.
pub fn send(h: HWND, monitor: &str) {
    let Some(m) = platform::monitors().into_iter().find(|m| m.id == monitor).map(|m| m.rect) else { return };
    let (h, monitor) = (h.0 as isize, unsafe { MonitorFromPoint(POINT { x: (m.l + m.r) / 2, y: (m.t + m.b) / 2 }, MONITOR_DEFAULTTONEAREST) }.0 as isize);
    // Not worth holding anybody up for.
    crate::load::spawn(move || unsafe {
        let (h, m) = (HWND(h as _), HMONITOR(monitor as _));
        if MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) == m {
            return;
        }
        let (zoomed, gone) = (IsZoomed(h).as_bool(), IsIconic(h).as_bool());
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let all = info(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)).rcMonitor;
        // A game that has a whole monitor chose it itself.
        if !zoomed && !gone && r.left <= all.left && r.top <= all.top && r.right >= all.right && r.bottom >= all.bottom {
            return;
        }
        let Some(to) = center(h, m, 1.0) else { return };
        if gone {
            let _ = set_normal(h, to, SW_SHOWMINNOACTIVE);
        } else if zoomed {
            let _ = set_normal(h, to, SW_SHOWNOACTIVATE);
            let _ = set_normal(h, to, SW_SHOWMAXIMIZED);
        } else if SetWindowPos(h, None, to.left, to.top, to.right - to.left, to.bottom - to.top, genie::QUIET).is_ok() {
            settle(h, to);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_are_found_by_folder_and_engine() {
        for path in [
            r"d:\steamlibrary\steamapps\common\hades\hades.exe", r"c:\program files\epic games\fortnite\x64\game.exe", r"c:\riot games\league of legends\game\league of legends.exe",
            r"c:\xboxgames\forza\content\forza.exe",
        ] {
            assert!(looks_like_game(path, "Any"), "{path}");
        }
        for path in [
            r"c:\program files (x86)\epic games\launcher\portal\binaries\win64\epicgameslauncher.exe", r"c:\program files\epic games\ue_5.6\engine\binaries\win64\unrealeditor.exe",
            r"c:\steam\steamapps\common\wallpaper_engine\ui32.exe", r"c:\program files (x86)\steam\steam.exe", r"c:\windows\explorer.exe", "",
        ] {
            assert!(!looks_like_game(path, "Any"), "{path}");
        }
        assert!(looks_like_game(r"c:\x\a.exe", "UnityWndClass") && looks_like_game(r"c:\x\javaw.exe", "GLFW30"));
        assert!(!looks_like_game(r"c:\x\imhex.exe", "GLFW30"));
        assert!(!looks_like_game(r"c:\epic games\launcher\epicgameslauncher.exe", "UnrealWindow"));
    }

    #[test]
    fn names_match_in_any_case() {
        assert!(same("Game.EXE", "game.exe") && same(r"C:\a\game.exe", "Game.exe"));
        assert!(!same("", "") && !same("game", "game.exe") && !same("a.exe", "aa.exe"));
    }

    #[test]
    fn a_wish_goes_before_the_guess() {
        let blank = Rule { app: "a.exe".into(), ..Default::default() };
        let paper = Rule { wallpaper: "pause".into(), ..blank.clone() };
        assert!(left_alone(None, true) && !left_alone(None, false));
        assert!(!left_alone(Some(&blank), true), "the user says it is none");
        assert!(left_alone(Some(&paper), true), "a wallpaper for a game says nothing about its windows");
        assert!(!left_alone(Some(&paper), false) && left_alone(Some(&Rule { plain: true, ..blank }), false));
    }

    #[test]
    fn menus_turn_rules_around() {
        let a = About { rule: Rule { app: "zz-test.exe".into(), ..Default::default() }, game: false };
        assert_eq!(a.turn(What::Float).len(), 1);
        let on = About { rule: a.turned(What::Float), game: false };
        assert!(on.on(What::Float) && on.turn(What::Float).is_empty());
        // A game is no longer left alone by a rule that asks for nothing.
        let game = About { game: true, ..a };
        assert!(game.on(What::Plain) && game.may(What::Plain));
        assert!(blank(&game.turn(What::Plain)[0]));
        let both = About { rule: Rule { wallpaper: "pause".into(), ..game.rule.clone() }, game: true };
        assert!(!both.may(What::Plain) && both.may(What::Top));
    }

    #[test]
    fn the_middle_fits_the_monitor() {
        let room = RECT { left: 1000, top: 0, right: 3000, bottom: 1000 };
        assert_eq!(middle((800, 600), 1.0, room, 0.8), RECT { left: 1600, top: 200, right: 2400, bottom: 800 });
        let large = middle((1500, 900), 1.5, room, 0.8);
        assert_eq!((large.right - large.left, large.bottom - large.top), (1600, 800));
    }
}
