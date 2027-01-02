//! One program that a shortcut brings up in the middle of the monitor in use,
//! and sends away again. Away it is only minimized, so whatever happens to
//! RustPaper, it is still on the taskbar.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::Com::*,
    UI::WindowsAndMessaging::*,
};

use crate::{
    config, dock,
    genie::{self, Shift},
    icons,
    platform::{self, class_name},
    rules, shell, switcher, tap, tile,
};

/// How much of the monitor it takes at most.
const PART: f32 = 0.8;
/// A program that was started gets this long to show a window.
const PATIENCE: Duration = Duration::from_secs(20);

/// The program, and how fast windows move, in percent.
static WISH: Mutex<(String, u32)> = Mutex::new((String::new(), 100));
/// Its window, once it was brought up.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The file of the program while it starts.
static COMING: Mutex<Option<String>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
/// Where that window was before.
static BEFORE: Mutex<Option<(isize, WINDOWPLACEMENT)>> = Mutex::new(None);

pub fn configure(c: &config::Scratch, speed: u32) {
    let old = std::mem::replace(&mut *WISH.lock().unwrap(), (c.app.clone(), speed));
    if old.0 != c.app {
        leave();
    }
}

/// Whether a window is this one, which tiling leaves alone.
pub fn holds(h: HWND) -> bool {
    WINDOW.load(SeqCst) == h.0 as isize && !h.is_invalid() || COMING.lock().unwrap().as_ref().is_some_and(|f| dock::belongs(&rules::path(h), f))
}

/// Its window is one like all others again, and where it was.
pub fn leave() {
    let window = WINDOW.swap(0, SeqCst);
    let Some((w, mut p)) = BEFORE.lock().unwrap().take().filter(|b| b.0 == window) else { return };
    let h = HWND(w as _);
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            p.flags |= WPF_ASYNCWINDOWPLACEMENT;
            if IsIconic(h).as_bool() {
                p.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
            } else if p.showCmd != SW_SHOWMAXIMIZED.0 as u32 {
                p.showCmd = SW_SHOWNOACTIVATE.0 as u32;
            }
            let _ = SetWindowPlacement(h, &p);
        }
    }
}

/// The shortcut was pressed.
pub fn toggle() {
    if WISH.lock().unwrap().0.is_empty() || BUSY.swap(true, SeqCst) {
        return;
    }
    // Other programs are asked, and one may have to start.
    crate::load::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        turn();
        *COMING.lock().unwrap() = None;
        BUSY.store(false, SeqCst);
    });
}

/// What tells its windows from others, in small letters.
struct Wanted {
    title: String,
    file: String,
}

impl Wanted {
    fn new(app: &str) -> Self {
        let id = app.strip_prefix(r"shell:AppsFolder\");
        let file = if id.is_some() || app.to_lowercase().ends_with(".lnk") { icons::target(app).unwrap_or_default() } else { app.into() };
        Self { title: id.unwrap_or_default().to_lowercase(), file: file.to_lowercase() }
    }

    /// Its windows, the one in front first.
    fn windows(&self) -> Vec<HWND> {
        let all: Vec<HWND> = switcher::shown().into_iter().filter(|h| !ours(*h)).collect();
        let named: Vec<HWND> = all.iter().copied().filter(|h| !self.title.is_empty() && icons::identity(*h).0.to_lowercase() == self.title).collect();
        if !named.is_empty() {
            return named;
        }
        all.into_iter().filter(|h| dock::belongs(&rules::path(*h), &self.file)).collect()
    }
}

fn ours(h: HWND) -> bool {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
    process == std::process::id()
}

fn monitor() -> HMONITOR {
    let front = platform::front();
    let on_window = !front.is_invalid() && !matches!(class_name(front).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
    unsafe {
        if on_window {
            return MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST);
        }
        let (x, y) = platform::cursor().unwrap_or_default();
        MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)
    }
}

fn turn() {
    let app = WISH.lock().unwrap().0.clone();
    // It would be thrown out of the screen it has for itself.
    if platform::exclusive_game() {
        return;
    }
    let wanted = Wanted::new(&app);
    let all = wanted.windows();
    let front = platform::front();
    let owner = unsafe { GetAncestor(front, GA_ROOTOWNER) };
    if let Some(h) = all.iter().find(|h| [front, owner].contains(h) && !unsafe { IsIconic(**h) }.as_bool()) {
        return shell::minimize(*h);
    }
    let on = monitor();
    let last = HWND(WINDOW.load(SeqCst) as _);
    if let Some(h) = all.iter().find(|h| **h == last).or(all.first()) {
        return bring(*h, on);
    }
    *COMING.lock().unwrap() = Some(wanted.file.clone()).filter(|f| !f.is_empty());
    icons::launch(&app);
    let began = Instant::now();
    while began.elapsed() < PATIENCE && WISH.lock().unwrap().0 == app {
        std::thread::sleep(Duration::from_millis(100));
        let Some(h) = wanted.windows().first().copied() else { continue };
        if platform::exclusive_game() {
            return;
        }
        bring(h, on);
        // The first one is often only a picture that says it is loading.
        std::thread::sleep(Duration::from_millis(1200));
        if unsafe { IsWindow(Some(h)) }.as_bool() {
            return;
        }
    }
}

fn bring(h: HWND, on: HMONITOR) {
    let w = h.0 as isize;
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let zoomed = unsafe {
        let known = GetWindowPlacement(h, &mut p).is_ok();
        let mut before = BEFORE.lock().unwrap();
        if known && before.is_none_or(|b| b.0 != w) {
            *before = Some((w, p));
        }
        IsZoomed(h).as_bool()
    };
    if WINDOW.swap(w, SeqCst) != w {
        tile::tell(tile::Word::Look);
    }
    let to = rules::center(h, on, PART);
    let Some(to) = to else { return tap::activate(h) };
    if unsafe { IsIconic(h) }.as_bool() {
        // It rises right where it belongs. Refused for administrators.
        let _ = rules::set_normal(h, to, SW_SHOWMINNOACTIVE);
        tap::activate(h);
    } else {
        tap::activate(h);
        let speed = WISH.lock().unwrap().1;
        if zoomed {
            let _ = rules::set_normal(h, to, SW_SHOWNOACTIVATE);
        } else if !genie::shift(vec![Shift { window: w, to }], speed) {
            let _ = unsafe { SetWindowPos(h, None, to.left, to.top, to.right - to.left, to.bottom - to.top, genie::QUIET) };
        }
    }
    let began = Instant::now();
    std::thread::sleep(Duration::from_millis(60));
    while genie::moving(w) && began.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    rules::settle(h, to);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_a_program_by_its_file() {
        let w = Wanted::new(r"C:\Apps\Music\Music.exe");
        assert_eq!((w.title.as_str(), w.file.as_str()), ("", r"c:\apps\music\music.exe"));
        assert!(dock::belongs(r"c:\apps\music\app-2.0\music.exe", &w.file) && !dock::belongs(r"c:\apps\other\music.exe", &w.file));
        assert!(!dock::belongs("", ""), "an unknown program is not every program");
    }
}
