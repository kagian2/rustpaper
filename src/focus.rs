//! Programs that push themselves to the front while one types or plays. They
//! go back behind, and blink in the dock. Also ends the program in use when
//! Alt+F4 should not only ask.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::SeqCst};

use windows::Win32::{
    Foundation::*,
    System::{Diagnostics::ToolHelp::*, SystemInformation::GetTickCount, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{icons, platform, tap, toast};

static STAY: AtomicBool = AtomicBool::new(false);
static KILL: AtomicBool = AtomicBool::new(false);
/// When a letter was typed last, and when a key that may open something.
static TYPED: AtomicU32 = AtomicU32::new(0);
static MEANT: AtomicU32 = AtomicU32::new(0);
/// When we brought a window to the front ourselves.
static OURS: AtomicU32 = AtomicU32::new(0);
/// Whether the window in use is a game, asked now and then.
static GAME: AtomicBool = AtomicBool::new(false);
static FRONT: AtomicIsize = AtomicIsize::new(0);

pub fn configure(stay: bool, kill: bool) {
    STAY.store(stay, SeqCst);
    KILL.store(kill, SeqCst);
}

fn now() -> u32 {
    unsafe { GetTickCount() }.max(1)
}

fn ago(t: &AtomicU32) -> u32 {
    let t = t.load(SeqCst);
    if t == 0 { u32::MAX } else { now().wrapping_sub(t) }
}

/// A window comes to the front because we want it.
pub fn ours() {
    OURS.store(now(), SeqCst);
}

/// A key went down; called from the keyboard hook.
pub fn key(vk: VIRTUAL_KEY, combo: bool) {
    if !STAY.load(SeqCst) {
        return;
    }
    let plain = matches!(vk.0, 0x30..=0x5A | 0x60..=0x6F | 0xBA..=0xE2) || matches!(vk, VK_SPACE | VK_BACK | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_SHIFT | VK_LSHIFT | VK_RSHIFT);
    if plain && !combo {
        if ago(&TYPED) > 700 {
            GAME.store(platform::game_in_front(), SeqCst);
        }
        TYPED.store(now(), SeqCst);
        // From here on it says whether there was a click since.
        for k in [VK_LBUTTON, VK_RBUTTON] {
            let _ = unsafe { GetAsyncKeyState(k.0 as i32) };
        }
    } else {
        MEANT.store(now(), SeqCst);
    }
}

fn process(h: HWND) -> u32 {
    let mut p = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
    p
}

/// Who started a program.
fn parent(of: u32) -> u32 {
    unsafe {
        let Ok(all) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return 0 };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = 0;
        let mut more = Process32FirstW(all, &mut e).is_ok();
        while more && found == 0 {
            if e.th32ProcessID == of {
                found = e.th32ParentProcessID;
            }
            more = Process32NextW(all, &mut e).is_ok();
        }
        let _ = CloseHandle(all);
        found
    }
}

/// Parts of Windows are where they are for a reason.
const WINDOWS: [&str; 16] = [
    "explorer.exe", "consent.exe", "lockapp.exe", "logonui.exe", "searchhost.exe", "startmenuexperiencehost.exe", "shellexperiencehost.exe", "textinputhost.exe",
    "applicationframehost.exe", "credentialuibroker.exe", "taskmgr.exe", "dwm.exe", "csrss.exe", "winlogon.exe", "screenclippinghost.exe", "snippingtool.exe",
];

fn base(h: HWND) -> String {
    icons::program(h).unwrap_or_default().rsplit('\\').next().unwrap_or_default().to_lowercase()
}

/// A window came to the front.
pub fn came(h: HWND) {
    let was = HWND(FRONT.swap(h.0 as isize, SeqCst) as _);
    if !STAY.load(SeqCst) || was.is_invalid() || was == h || h.is_invalid() {
        return;
    }
    let clicked = [VK_LBUTTON, VK_RBUTTON].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } != 0);
    let game = GAME.load(SeqCst);
    // In a game one clicks all the time, and never opens something with it.
    let typing = ago(&TYPED) < 1500 && (game || !clicked);
    if !typing || ago(&MEANT) < 1500 || ago(&OURS) < 1500 {
        return;
    }
    let (a, b) = (process(was), process(h));
    let there = unsafe { IsWindow(Some(was)).as_bool() && IsWindowVisible(was).as_bool() && IsWindowEnabled(was).as_bool() && (game || !IsIconic(was).as_bool()) };
    if a == b || b == 0 || b == unsafe { GetCurrentProcessId() } || a == unsafe { GetCurrentProcessId() } || !there {
        return;
    }
    let (from, to) = (was.0 as isize, h.0 as isize);
    crate::load::spawn(move || {
        let (was, h) = (HWND(from as _), HWND(to as _));
        let name = base(h);
        if WINDOWS.contains(&name.as_str()) || WINDOWS.contains(&base(was).as_str()) || name.is_empty() || parent(b) == a {
            return;
        }
        if platform::front() != h {
            return;
        }
        FRONT.store(from, SeqCst);
        tap::activate(was);
        let f = FLASHWINFO { cbSize: size_of::<FLASHWINFO>() as u32, hwnd: h, dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG, uCount: 5, dwTimeout: 0 };
        let _ = unsafe { FlashWindowEx(&f) };
        let title = crate::apps::described(&icons::program(h).unwrap_or_default()).unwrap_or(name);
        log::info!("focus: {title} came to the front by itself");
        toast::say(format!("{title} wanted to come to the front"));
    });
}

// ---- Alt+F4

/// Those that ask at the next start why they were ended, and close quickly
/// anyway.
const POLITE: [&str; 9] = ["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "zen.exe", "librewolf.exe", "arc.exe"];

fn windows_of(p: u32) -> usize {
    unsafe extern "system" fn each(h: HWND, all: LPARAM) -> windows_core::BOOL {
        unsafe { (*(all.0 as *mut Vec<HWND>)).push(h) };
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)) };
    all.retain(|h| unsafe { process(*h) == p && IsWindowVisible(*h).as_bool() && GetWindow(*h, GW_OWNER).map_or(true, |o| o.is_invalid()) && !GetWindowTextLengthW(*h).eq(&0) });
    all.len()
}

/// Something in it is not saved, as many editors say in their title.
fn unsaved(title: &str) -> bool {
    let t = title.trim();
    t.starts_with(['*', '\u{25CF}', '\u{2022}']) || t.split(" - ").next().is_some_and(|f| f.ends_with(['*', '\u{25CF}']))
}

/// Whether Alt+F4 in this window ends the program. Quick enough for the hook.
pub fn ends() -> bool {
    KILL.load(SeqCst)
}

/// End the program in use, or ask it where that would do harm.
pub fn end() {
    let h = platform::front().0 as isize;
    crate::load::spawn(move || {
        let h = HWND(h as _);
        let (name, p) = (base(h), process(h));
        let ask = || drop(unsafe { PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0)) });
        let title = crate::switcher::title(h);
        if p == 0 || p == unsafe { GetCurrentProcessId() } || name.is_empty() || WINDOWS.contains(&name.as_str()) || POLITE.contains(&name.as_str()) || unsaved(&title) || windows_of(p) > 1 {
            return ask();
        }
        // Its picture is taken first, or it would be gone before it can burn.
        std::thread::sleep(std::time::Duration::from_millis(60));
        unsafe {
            let done = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, p).and_then(|o| {
                // Critical ones would take Windows with them.
                let mut critical = windows_core::BOOL(0);
                let q = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p)?;
                let known = IsProcessCritical(q, &mut critical);
                let _ = CloseHandle(q);
                known?;
                let r = if critical.as_bool() { Err(E_ACCESSDENIED.into()) } else { TerminateProcess(o, 1) };
                let _ = CloseHandle(o);
                r
            });
            match done {
                Ok(()) => log::info!("Alt+F4: {name} was ended"),
                Err(e) => {
                    log::debug!("Alt+F4: {name}: {e}");
                    ask();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_what_is_not_saved() {
        for t in ["*notes.txt - Notepad", "\u{25CF} main.rs - rustpaper - Visual Studio Code", "main.rs* - Studio"] {
            assert!(unsaved(t), "{t}");
        }
        for t in ["Minecraft 1.21.4", "a * b - Calculator", ""] {
            assert!(!unsaved(t), "{t}");
        }
    }

    #[test]
    fn knows_who_started_it() {
        let mut c = std::process::Command::new("cmd.exe").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert_eq!(parent(c.id()), std::process::id());
        let _ = c.kill();
        let _ = c.wait();
    }
}
