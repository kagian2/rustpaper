//! Everything that asks Windows a question.

pub mod desktop;

use std::{
    sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering::{Relaxed, SeqCst}},
    time::Duration,
};

use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{Power::*, Registry::*, SystemInformation::GetTickCount64, Threading::*},
    UI::{Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON}, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, PCWSTR, w};

use crate::{geom::Rect, governor::PowerSource};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Rect::new(r.left, r.top, r.right, r.bottom)
    }
}

/// Somebody pressed a key and waits for a menu. The threads of the graphics
/// driver count too, and with the rest of this program they would come after
/// a game that takes all of the CPU. For two seconds they come first.
pub fn hurry() {
    static UNTIL: AtomicU64 = AtomicU64::new(0);
    static BACK: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();
    const LONG: u64 = 2000;
    unsafe {
        let now = GetTickCount64();
        if UNTIL.swap(now + LONG, SeqCst) > now {
            return;
        }
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
    }
    let back = BACK.get_or_init(|| {
        let t = crate::load::spawn(|| loop {
            let left = UNTIL.load(SeqCst).saturating_sub(unsafe { GetTickCount64() });
            if left > 0 || HOLDS.load(SeqCst) > 0 {
                std::thread::sleep(Duration::from_millis(left.max(50)));
                continue;
            }
            unsafe {
                let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
            }
            // Another call may have come just before that.
            if UNTIL.load(SeqCst) > unsafe { GetTickCount64() } || HOLDS.load(SeqCst) > 0 {
                let _ = unsafe { SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) };
                continue;
            }
            std::thread::park();
        });
        t.thread().clone()
    });
    back.unpark();
}

static HOLDS: AtomicU32 = AtomicU32::new(0);

/// Hurry until it is dropped. A program started below normal priority would
/// keep that for as long as it runs, also a game.
pub struct Rush;

impl Rush {
    pub fn new() -> Self {
        HOLDS.fetch_add(1, SeqCst);
        hurry();
        Rush
    }
}

impl Drop for Rush {
    fn drop(&mut self) {
        HOLDS.fetch_sub(1, SeqCst);
    }
}

/// Run something for good on threads of its own. When the graphics driver
/// starts anew it may fail, and is begun again; its windows go with its thread.
pub fn keep(name: &'static str, run: fn() -> anyhow::Result<()>, failed: fn()) {
    // Found under its own name when the load is measured.
    let begin = move |f: Box<dyn FnOnce() -> anyhow::Result<()> + Send>| std::thread::Builder::new().name(name.into()).spawn(f).expect("starting a thread");
    begin(Box::new(move || {
        let mut wait = 1;
        loop {
            let began = std::time::Instant::now();
            match begin(Box::new(run)).join() {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(e)) => log::error!("{name}: {e:#}"),
                // The logger has told already.
                Err(_) => {}
            }
            failed();
            if began.elapsed() > Duration::from_secs(60) {
                wait = 1;
            }
            std::thread::sleep(Duration::from_secs(wait));
            wait = (wait * 2).min(60);
        }
    }));
}

/// Sleep until this thread gets a message, an event of a hook, or `ms` pass.
/// `MsgWaitForMultipleObjectsEx` sleeps through hook events, so a window that
/// was maximized would only be noticed at the next look around.
pub fn rest(ms: u32) {
    unsafe {
        // What came while the last things were done does not wake it any more.
        if GetQueueStatus(QS_ALLINPUT) >> 16 != 0 {
            return;
        }
        let timer = if ms == u32::MAX { 0 } else { SetTimer(None, 0, ms, None) };
        let _ = WaitMessage();
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
    }
}

/// Sleep through everything, events of hooks too: each of them ends any wait
/// that knows of messages, whatever it is told to wait for.
pub fn nap(ms: u32) {
    std::thread::sleep(std::time::Duration::from_millis(ms as u64));
}

/// Counted in milliseconds since Windows started; the largest is "now, and on".
static STIRRED: AtomicU64 = AtomicU64::new(0);

/// What a window did.
#[derive(Clone, Copy, PartialEq)]
pub enum Stir {
    /// Somebody took hold of one, and it moves until they let go.
    Held,
    LetGo,
    /// Came, went or changed places with another.
    Other,
}

pub fn stirred(how: Stir) {
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    if let Some(new) = stir(how, moving(), now) {
        STIRRED.store(new, Relaxed);
    }
}

fn stir(how: Stir, dragged: bool, now: u64) -> Option<u64> {
    match how {
        Stir::Held => Some(u64::MAX),
        // The bar for snapping comes while a window is dragged; that does not
        // end it.
        Stir::Other if dragged => None,
        _ => Some(now),
    }
}

/// The window that is dragged by a key and the mouse, see `grab.rs`.
static HELD: AtomicIsize = AtomicIsize::new(0);

pub fn hold(window: Option<HWND>) {
    HELD.store(window.map_or(0, |h| h.0 as isize), Relaxed);
}

pub fn held(window: HWND) -> bool {
    HELD.load(Relaxed) == window.0 as isize && !window.is_invalid()
}

/// Somebody holds a window and moves it. Whatever can wait does: the hand
/// notices the smallest delay.
pub fn moving() -> bool {
    HELD.load(Relaxed) != 0 || STIRRED.load(Relaxed) == u64::MAX && (tested() || unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0)
}

/// Changes whenever a window did something.
pub fn stirred_at() -> u64 {
    STIRRED.load(Relaxed)
}

/// How often to look at what is where: often while things happen, seldom once
/// they are quiet. Windows tells about nearly everything, but not all of it.
pub fn look_every() -> Duration {
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    Duration::from_millis(if now.saturating_sub(STIRRED.load(Relaxed)) < 3000 { 250 } else { 1000 })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// GDI device name, like `\\.\DISPLAY1`.
    pub id: String,
    pub rect: Rect,
    pub primary: bool,
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        unsafe {
            let out = &mut *(out.0 as *mut Vec<Monitor>);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut info.monitorInfo).as_bool() {
                let n = info.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
                out.push(Monitor {
                    id: String::from_utf16_lossy(&info.szDevice[..n]),
                    rect: info.monitorInfo.rcMonitor.into(),
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
        }
        true.into()
    }
    let mut out = Vec::<Monitor>::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn power_source() -> PowerSource {
    let mut s = SYSTEM_POWER_STATUS::default();
    match unsafe { GetSystemPowerStatus(&mut s) } {
        Ok(()) if s.ACLineStatus == 0 => PowerSource::Battery,
        Ok(()) if s.ACLineStatus == 1 => PowerSource::Ac,
        _ => PowerSource::Unknown,
    }
}

static NAMED: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| std::env::var("RUSTPAPER_FRONT").ok());

/// A test is running beside the user, who keeps the keyboard.
pub fn tested() -> bool {
    NAMED.is_some()
}

/// The window in use. Tests name one with `RUSTPAPER_FRONT`, as they cannot
/// and should not take the keyboard from the user.
pub fn front() -> HWND {
    unsafe {
        match &*NAMED {
            Some(n) => FindWindowW(None, &windows_core::HSTRING::from(n)).unwrap_or_default(),
            None => GetForegroundWindow(),
        }
    }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

/// Rectangles of every window that hides what is behind it.
pub fn opaque_windows() -> Vec<Rect> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        if let Some(r) = opaque_rect(hwnd) {
            unsafe { (*(out.0 as *mut Vec<Rect>)).push(r) };
        }
        true.into()
    }
    let mut out = Vec::<Rect>::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn opaque_rect(hwnd: HWND) -> Option<Rect> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        // Click-through windows are overlays (FPS counters, screen dimmers).
        if ex.contains(WS_EX_TRANSPARENT) {
            return None;
        }
        // Composited tool windows are overlays too; their contents may be clear.
        if ex.contains(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW) {
            return None;
        }
        if ex.contains(WS_EX_LAYERED) {
            let (mut alpha, mut flags) = (0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
            GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).ok()?;
            if flags.contains(LWA_COLORKEY) || (flags.contains(LWA_ALPHA) && alpha < 255) {
                return None;
            }
        }
        // Windows on other virtual desktops and suspended store apps are cloaked.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        if cloaked != 0 || matches!(class_name(hwnd).as_str(), "Progman" | "WorkerW") {
            return None;
        }
        let mut r = RECT::default();
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, 16)
            .or_else(|_| GetWindowRect(hwnd, &mut r))
            .ok()?;
        let r = Rect::from(r);
        (r.area() > 0).then_some(r)
    }
}

/// A game, video or presentation has taken over a screen.
pub fn fullscreen_app(monitors: &[Rect]) -> bool {
    unsafe {
        if matches!(
            SHQueryUserNotificationState(),
            Ok(QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
        ) {
            return true;
        }
        // Borderless games. A maximized window is not one: it only hides its
        // own monitor, which the occlusion check already handles.
        let fg = GetForegroundWindow();
        !fg.is_invalid()
            && !IsZoomed(fg).as_bool()
            && opaque_rect(fg).is_some_and(|r| monitors.iter().any(|m| r.contains(*m)))
    }
}

/// The window in use fills its monitor without a frame, like a game does.
/// Quick enough to ask between two keys.
pub fn game_in_front() -> bool {
    is_game(unsafe { GetForegroundWindow() })
}

/// Whether a window has its monitor for itself.
pub fn is_game(fg: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        if fg.is_invalid() || IsZoomed(fg).as_bool() || GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let m = monitor_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let fills = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        let mut process = 0;
        // The overview fills the screen too, and closes with the key that opened it.
        fills && !matches!(class_name(fg).as_str(), "Progman" | "WorkerW") && {
            GetWindowThreadProcessId(fg, Some(&mut process));
            // Without gaps and a taskbar, one that is arranged fills it as well.
            process != std::process::id() && !crate::tile::fills(fg)
        }
    }
}

/// A game has the screen for itself, so nothing can be shown above it. Asks
/// another program, which may take a while. False for borderless games.
pub fn exclusive_game() -> bool {
    unsafe { matches!(SHQueryUserNotificationState(), Ok(QUNS_RUNNING_D3D_FULL_SCREEN)) }
}

/// Windows' own taskbar on the main monitor. Ours takes its name while it
/// shows the dock, see `tray.rs`.
pub fn taskbar() -> Option<HWND> {
    let mut last = None;
    while let Ok(h) = unsafe { FindWindowExW(None, last, w!("Shell_TrayWnd"), None) } {
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
        if process != std::process::id() {
            return Some(h);
        }
        last = Some(h);
    }
    None
}

/// Whether what one sees on a monitor is something that fills all of it, like
/// a game. Maximized windows do not count.
pub fn filled(monitor: RECT) -> bool {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        unsafe {
            let (m, found) = &mut *(out.0 as *mut (Rect, bool));
            let Some(r) = opaque_rect(hwnd) else { return true.into() };
            let (x, y) = ((m.l + m.r) / 2, (m.t + m.b) / 2);
            if !(r.l..r.r).contains(&x) || !(r.t..r.b).contains(&y) {
                return true.into();
            }
            *found = r.contains(*m) && !IsZoomed(hwnd).as_bool();
            false.into()
        }
    }
    let mut look = (Rect::from(monitor), false);
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut look as *mut _ as isize));
    }
    look.1
}

/// The weather and news button sits at the left end of the taskbar.
pub fn widgets_left() -> bool {
    advanced(w!("TaskbarDa"), 1) != 0
}

const ADVANCED: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");

fn advanced(name: PCWSTR, usual: u32) -> u32 {
    let (mut v, mut size) = (usual, 4u32);
    unsafe {
        let _ = RegGetValueW(HKEY_CURRENT_USER, ADVANCED, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut size));
    }
    v
}

pub fn monitor_at(x: i32, y: i32) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info);
    }
    info.rcMonitor
}

/// The monitor a window is on.
pub fn monitor_at_window(h: HWND) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info);
    }
    info.rcMonitor
}

/// The taskbar's icons start at the left instead of the middle.
pub fn icons_left() -> bool {
    advanced(w!("TaskbarAl"), 1) == 0
}

/// Windows' own setting; Explorer follows it at once.
pub fn set_icons_left(left: bool) -> anyhow::Result<()> {
    let v = !left as u32;
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, ADVANCED, w!("TaskbarAl"), REG_DWORD.0, Some(&v as *const _ as _), 4).ok()? };
    Ok(())
}

/// A maximized window fills the main monitor.
pub fn maximized_on_main() -> bool {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        unsafe {
            let main = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let found = main && IsZoomed(hwnd).as_bool() && opaque_rect(hwnd).is_some();
            *(out.0 as *mut bool) |= found;
            (!found).into()
        }
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

/// Where tests say the mouse is.
#[cfg(test)]
pub static MOUSE: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

pub fn cursor() -> Option<(i32, i32)> {
    #[cfg(test)]
    if let Some(m) = *MOUSE.lock().unwrap() {
        return Some(m);
    }
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x, p.y))
}

/// Cursor position, when it is over the desktop rather than some window.
pub fn cursor_on_desktop() -> Option<(i32, i32)> {
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p).ok()?;
        let root = GetAncestor(WindowFromPoint(p), GA_ROOT);
        matches!(class_name(root).as_str(), "Progman" | "WorkerW").then_some((p.x, p.y))
    }
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("RustPaper");

pub fn autostart() -> bool {
    if crate::admin::on() && crate::admin::installed() {
        return crate::admin::autostart();
    }
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None).is_ok()
    }
}

/// What Windows starts, without an administrator's rights.
pub fn set_run(exe: &str) -> anyhow::Result<()> {
    let exe = wide(&format!("\"{exe}\""));
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ.0, Some(exe.as_ptr() as _), (exe.len() * 2) as u32).ok()? };
    Ok(())
}

pub fn set_autostart(on: bool) -> anyhow::Result<()> {
    if crate::admin::on() && crate::admin::installed() {
        return crate::admin::set_autostart(on);
    }
    unsafe {
        if on {
            set_run(&std::env::current_exe()?.to_string_lossy())?;
        } else if autostart() {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME).ok()?;
        }
    }
    Ok(())
}

pub fn steam_path() -> Option<std::path::PathBuf> {
    unsafe {
        let mut buf = [0u16; 512];
        let mut size = size_of_val(&buf) as u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Valve\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let n = buf.iter().position(|&c| c == 0)?;
        Some(String::from_utf16_lossy(&buf[..n]).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_letting_go_ends_a_drag() {
        assert_eq!(stir(Stir::Held, false, 5), Some(u64::MAX));
        assert_eq!((stir(Stir::Other, true, 5), stir(Stir::LetGo, true, 5)), (None, Some(5)));
        // Its end got lost, but nobody holds the button any more.
        assert_eq!(stir(Stir::Other, false, 5), Some(5));
    }

    /// What the regular looks around cost.
    #[test]
    #[ignore]
    fn cost_of_looking() {
        let time = |name: &str, f: &dyn Fn()| {
            let began = std::time::Instant::now();
            for _ in 0..50 {
                f();
            }
            println!("{name}: {:.0} us", began.elapsed().as_secs_f64() / 50.0 * 1e6);
        };
        let areas: Vec<Rect> = monitors().iter().map(|m| m.rect).collect();
        time("monitors", &|| drop(monitors()));
        time("opaque windows", &|| drop(opaque_windows()));
        time("full screen", &|| { let _ = fullscreen_app(&areas); });
        time("power", &|| { let _ = power_source(); });
        time("cursor", &|| { let _ = cursor_on_desktop(); });
    }
}
