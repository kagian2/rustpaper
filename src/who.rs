//! Which programs keep a file or folder busy, so that it cannot be deleted or
//! renamed, and closes them.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, RestartManager::*, Threading::*},
    UI::WindowsAndMessaging::*,
};
use windows_core::{BOOL, HSTRING, PCWSTR, PWSTR};

use crate::{files, here, platform, status, toast};

/// Looking further into a folder would take too long.
const MOST: usize = 4000;

#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub process: u32,
    pub name: String,
    /// Windows needs it, or runs it by itself.
    pub system: bool,
}

/// The files themselves, and those in the folders.
fn inside(all: &[PathBuf]) -> Vec<PathBuf> {
    let (mut out, mut wait) = (Vec::new(), all.to_vec());
    let until = Instant::now() + Duration::from_secs(3);
    while let Some(p) = wait.pop() {
        if out.len() >= MOST || Instant::now() > until {
            break;
        }
        // A link may lead back to where it is.
        let Ok(kind) = p.symlink_metadata().map(|m| m.file_type()) else { continue };
        if kind.is_dir() {
            wait.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
        } else if kind.is_file() {
            out.push(p);
        }
    }
    out
}

pub fn uses(all: &[PathBuf]) -> Result<Vec<User>> {
    let files: Vec<HSTRING> = inside(all).iter().map(|p| HSTRING::from(p.as_os_str())).collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    unsafe {
        let (mut session, mut key) = (0, [0u16; CCH_RM_SESSION_KEY as usize + 1]);
        RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())).ok()?;
        let found = (|| -> Result<Vec<RM_PROCESS_INFO>> {
            let names: Vec<PCWSTR> = files.iter().map(|f| PCWSTR(f.as_ptr())).collect();
            RmRegisterResources(session, Some(&names), None, None).ok()?;
            let (mut need, mut why) = (0, 0);
            let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
            // There may be more of them by the time it is asked again.
            for _ in 0..5 {
                let mut n = list.len() as u32;
                match RmGetList(session, &mut need, &mut n, Some(list.as_mut_ptr()), &mut why) {
                    ERROR_SUCCESS => {
                        list.truncate(n as usize);
                        return Ok(list);
                    }
                    ERROR_MORE_DATA => list.resize(need as usize + 4, RM_PROCESS_INFO::default()),
                    e => e.ok()?,
                }
            }
            anyhow::bail!("they change too quickly")
        })();
        let _ = RmEndSession(session);
        let mut seen = HashSet::new();
        Ok(found?
            .into_iter()
            .filter(|p| seen.insert(p.Process.dwProcessId))
            .map(|p| {
                let n = p.strAppName.iter().position(|c| *c == 0).unwrap_or(p.strAppName.len());
                let name = String::from_utf16_lossy(&p.strAppName[..n]);
                User { process: p.Process.dwProcessId, name, system: [RmCritical, RmService, RmExplorer].contains(&p.ApplicationType) }
            })
            .collect())
    }
}

/// Windows of a program that can be asked to close.
fn windows_of(process: u32) -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, all: LPARAM) -> BOOL {
        unsafe { (*(all.0 as *mut Vec<HWND>)).push(h) };
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)) };
    all.retain(|h| unsafe {
        let mut p = 0;
        GetWindowThreadProcessId(*h, Some(&mut p));
        p == process && IsWindowVisible(*h).as_bool() && GetWindow(*h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) as u8 == 0
    });
    all
}

/// Ask it to close; one without windows is ended. True once it is gone.
fn close(u: &User) -> Result<bool> {
    unsafe {
        let p = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, u.process)?;
        let windows = windows_of(u.process);
        let done = if windows.is_empty() {
            TerminateProcess(p, 1)
        } else {
            windows.iter().for_each(|h| drop(PostMessageW(Some(*h), WM_CLOSE, WPARAM(0), LPARAM(0))));
            Ok(())
        };
        // It may ask about something that is not saved.
        let gone = WaitForSingleObject(p, 4000) == WAIT_OBJECT_0;
        let _ = CloseHandle(p);
        done?;
        Ok(gone)
    }
}

fn short(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Show who uses what is chosen in the folder in use, in a menu at the mouse.
pub fn ask() {
    let front = platform::front().0 as isize;
    let at = platform::cursor().unwrap_or_default();
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if let Err(e) = look(HWND(front as _), at) {
            toast::say(format!("Could not find out: {e:#}"));
        }
    });
}

fn look(front: HWND, at: (i32, i32)) -> Result<()> {
    ensure!(here::is_folder(front), "choose a file in a folder first");
    let chosen = here::at(front)?.chosen()?;
    ensure!(!chosen.is_empty(), "choose a file first");
    show(chosen, at)
}

fn show(chosen: Vec<PathBuf>, at: (i32, i32)) -> Result<()> {
    let what = if chosen.len() == 1 { short(&chosen[0]) } else { format!("{} files", chosen.len()) };
    let users = uses(&chosen)?;
    if users.is_empty() {
        toast::say(format!("Nobody uses {what}"));
        return Ok(());
    }
    let mut rows = vec![files::Row { sign: '\u{E946}', text: format!("{what} is used by"), off: true }];
    rows.extend(users.iter().map(|u| {
        let (sign, how) = if u.system { ('\u{E72E}', "") } else if windows_of(u.process).is_empty() { ('\u{E711}', "End ") } else { ('\u{E711}', "Close ") };
        let file = status::file_of(u.process).map(|f| short(Path::new(&f))).filter(|f| !f.eq_ignore_ascii_case(&u.name)).map(|f| format!("  ({f})")).unwrap_or_default();
        files::Row { sign, text: format!("{how}{}{file}", u.name), off: u.system }
    }));
    files::ask(at, rows, move |i| {
        let Some(u) = i.checked_sub(1).and_then(|i| users.get(i)).cloned() else { return };
        crate::load::spawn(move || match close(&u) {
            Ok(true) if uses(&chosen).is_ok_and(|u| u.is_empty()) => toast::say(format!("{what} is free")),
            Ok(true) => toast::say(format!("{} is closed, but others still use {what}", u.name)),
            Ok(false) => toast::say(format!("{} is still open. It may be asking you something.", u.name)),
            Err(e) => toast::say(format!("{} cannot be closed: {e:#}", u.name)),
        });
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_who_has_a_file_open() {
        let dir = std::env::temp_dir().join("rustpaper-who");
        std::fs::create_dir_all(dir.join("deep")).unwrap();
        let file = dir.join("deep").join("a.txt");
        std::fs::write(&file, "a").unwrap();
        assert_eq!(uses(std::slice::from_ref(&file)).unwrap(), []);
        let open = std::fs::File::open(&file).unwrap();
        // The folder above is asked about, as Explorer would.
        let all = uses(std::slice::from_ref(&dir)).unwrap();
        assert!(all.iter().any(|u| u.process == std::process::id()), "{all:?}");
        drop(open);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Opens a file in a hidden program of our own, and ends that.
    #[test]
    fn ends_who_has_no_window() {
        let file = std::env::temp_dir().join("rustpaper-who-end.txt");
        std::fs::write(&file, "a").unwrap();
        let hold = format!("$f = [IO.File]::Open('{}', 'Open', 'Read', 'None'); Start-Sleep 30", file.display());
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("powershell.exe").args(["-NoProfile", "-Command", &hold]).creation_flags(CREATE_NO_WINDOW.0).spawn().unwrap();
        let began = Instant::now();
        let mut all = Vec::new();
        while all.is_empty() && began.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(100));
            all = uses(std::slice::from_ref(&file)).unwrap();
        }
        assert_eq!(all.iter().map(|u| (u.process, u.system)).collect::<Vec<_>>(), [(child.id(), false)]);
        assert!(close(&all[0]).unwrap());
        let _ = child.wait();
        std::fs::remove_file(&file).unwrap();
    }

    /// The menu of a file that we use ourselves, on the second monitor.
    #[test]
    #[ignore]
    fn shows_who() {
        let file = std::env::temp_dir().join("rustpaper-who-menu.txt");
        std::fs::write(&file, "a").unwrap();
        let _open = std::fs::File::open(&file).unwrap();
        show(vec![file.clone()], (2600, 400)).unwrap();
        std::thread::sleep(Duration::from_millis(900));
        let mut px = crate::snip::copy(crate::geom::Rect { l: 2580, t: 380, r: 3020, b: 560 }).unwrap();
        px.chunks_exact_mut(4).for_each(|p| (p.swap(0, 2), p[3] = 255).1);
        let to = PathBuf::from(std::env::var("RP_SHOTS").unwrap()).join("who.png");
        image::RgbaImage::from_raw(440, 180, px).unwrap().save(to).unwrap();
        // The menu ends with this process; no key is pressed for it.
        let _ = std::fs::remove_file(&file);
    }
}
