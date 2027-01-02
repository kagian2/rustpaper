//! Small things Windows lacks.

use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Security::*,
    System::{Com::*, Power::*, Registry::*, Threading::*},
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, PCWSTR, w};

use crate::{again, clips, config, files, focus, here, icons, index, menu, net, platform, preview, seek, sizes, sorter, tap, toast};

static CAPS: AtomicBool = AtomicBool::new(false);

static PEEK: AtomicBool = AtomicBool::new(false);
static PASTE_FILE: AtomicBool = AtomicBool::new(false);
static AGAIN: AtomicBool = AtomicBool::new(false);
static FIND: AtomicBool = AtomicBool::new(false);

pub fn configure(c: &config::Handy) {
    CAPS.store(c.caps, SeqCst);
    PEEK.store(c.peek, SeqCst);
    PASTE_FILE.store(c.paste, SeqCst);
    AGAIN.store(c.again, SeqCst);
    again::configure(c.again);
    FIND.store(c.find, SeqCst);
    index::configure(c.sizes || c.find);
    sizes::configure(c.sizes);
    files::MORE.store(c.more, SeqCst);
    net::configure(c.net);
    sorter::configure(c.sort);
    focus::configure(c.stay, c.kill);
    follow(c.follow);
    if FETCH.swap(c.fetch as u8, SeqCst) != c.fetch as u8 {
        offer_fetch(c.fetch);
    }
}

static FETCH: AtomicU8 = AtomicU8::new(2);

/// In a folder of Windows' own where terminals look for programs, so nothing
/// has to be changed for them.
fn fetch_place() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").context("no folder")?).join(r"Microsoft\WindowsApps").join(crate::admin::FETCH))
}

/// Put the command there or take it away, if that is not done yet.
fn offer_fetch(on: bool) {
    crate::load::spawn(move || {
        let go = || -> Result<()> {
            let (from, to) = (std::env::current_exe()?.with_file_name(crate::admin::FETCH), fetch_place()?);
            let done = if on { !from.is_file() || std::fs::read(&from).ok() == std::fs::read(&to).ok() } else { !to.exists() };
            if done {
                return Ok(());
            }
            if !crate::admin::on() {
                return put_fetch(on);
            }
            // That folder belongs to the user, so it is done with their rights.
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
            crate::admin::start_normal(&std::env::current_exe()?.to_string_lossy(), if on { "fetch on" } else { "fetch off" }, "", "open")
        };
        if let Err(e) = go() {
            log::warn!("rustfetch: {e:#}");
        }
    });
}

pub fn put_fetch(on: bool) -> Result<()> {
    let to = fetch_place()?;
    if on {
        std::fs::copy(std::env::current_exe()?.with_file_name(crate::admin::FETCH), to)?;
    } else if to.exists() {
        std::fs::remove_file(to)?;
    }
    Ok(())
}

/// Whether any key means something in a list of files.
pub fn in_folders() -> bool {
    PEEK.load(SeqCst) || PASTE_FILE.load(SeqCst) || AGAIN.load(SeqCst) || FIND.load(SeqCst)
}

/// A key went down. True when it is ours and Explorer should not get it.
/// Called from the keyboard hook, so the work is done elsewhere.
pub fn folder_key(vk: VIRTUAL_KEY, shift: bool, ctrl: bool, other: bool, first: bool) -> bool {
    if other {
        return false;
    }
    match vk {
        VK_ESCAPE if preview::open() => preview::close(),
        VK_SPACE if !shift && !ctrl && PEEK.load(SeqCst) => {
            if preview::open() {
                if first && here::is_folder(platform::front()) {
                    preview::close();
                }
                return here::is_folder(platform::front());
            }
            // A space in the name that is being typed.
            if here::typing() {
                return false;
            }
            let Some(front) = here::list_in_use() else { return false };
            if first {
                preview::show(front);
            }
        }
        VK_F | VK_E | VK_F3 if !shift && ctrl == (vk != VK_F3) && FIND.load(SeqCst) => {
            if !here::is_folder(platform::front()) || platform::class_name(platform::front()) != "CabinetWClass" {
                return false;
            }
            if first {
                seek::open();
            }
        }
        VK_V if ctrl && !shift && PASTE_FILE.load(SeqCst) => {
            if !clips::not_a_file() || here::list_in_use().is_none() {
                return false;
            }
            if first {
                paste_file();
            }
        }
        VK_T if ctrl && shift && AGAIN.load(SeqCst) => {
            // It has no other meaning there.
            if platform::class_name(platform::front()) != "CabinetWClass" {
                return false;
            }
            if first {
                again::back();
            }
        }
        _ => {
            if !ctrl && (0x30..=0x5A).contains(&vk.0) && PEEK.load(SeqCst) {
                here::typed();
            }
            return false;
        }
    }
    true
}

/// The picture or text that was copied becomes a file in the folder in use.
pub fn paste_file() {
    let front = platform::front().0 as isize;
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let make = || -> Result<()> {
            let Some((data, end)) = clips::as_file()? else {
                toast::say("There is no picture or text to paste");
                return Ok(());
            };
            let front = HWND(front as _);
            anyhow::ensure!(here::is_folder(front), "open a folder first");
            let view = here::at(front)?;
            let p = free(&view.folder()?, if end == ".png" { "Picture" } else { "Text" }, end);
            std::fs::write(&p, data)?;
            let path = HSTRING::from(p.as_os_str());
            unsafe { SHChangeNotify(SHCNE_CREATE, SHCNF_PATHW, Some(path.as_ptr() as _), None) };
            // Once it is in the list, its name can be typed.
            for _ in 0..12 {
                std::thread::sleep(Duration::from_millis(90));
                if view.choose(&p).is_ok() && view.chosen().is_ok_and(|c| c.contains(&p)) {
                    if here::list_in_use() == Some(front) && let_go() {
                        tap::press(&[VK_F2.0]);
                    }
                    break;
                }
            }
            Ok(())
        };
        if let Err(e) = make() {
            toast::say(format!("Could not paste it here: {e:#}"));
        }
    });
}

/// Wait until no key of a shortcut is down any more. False if that takes long.
pub fn let_go() -> bool {
    let began = Instant::now();
    let held = || [VK_LWIN, VK_RWIN, VK_CONTROL, VK_SHIFT, VK_MENU].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
    while held() && began.elapsed() < Duration::from_millis(1500) {
        std::thread::sleep(Duration::from_millis(5));
    }
    !held()
}

/// Whether to tell when Caps Lock or Num Lock changes.
pub fn tells_locks() -> bool {
    CAPS.load(SeqCst)
}

/// One of those keys was pressed. Called once it is up again.
pub fn lock_changed(key: VIRTUAL_KEY) {
    // Only a thread that has never asked for keys gets to know how they are
    // now, and not how they were for it.
    crate::load::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        let on = unsafe { GetKeyState(key.0 as i32) } & 1 != 0;
        let name = match key {
            VK_CAPITAL => "Caps Lock",
            VK_NUMLOCK => "Num Lock",
            _ => "Scroll Lock",
        };
        toast::say(format!("{name} {}", if on { "on" } else { "off" }));
    });
}

/// How it was before we turned it on.
static BEFORE: Mutex<Option<bool>> = Mutex::new(None);

fn tracking() -> bool {
    let mut on = 0i32;
    let _ = unsafe { SystemParametersInfoW(SPI_GETACTIVEWINDOWTRACKING, 0, Some(&mut on as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    on != 0
}

fn track(on: bool) {
    // Not written down, so it is as before after the next start of Windows.
    let _ = unsafe { SystemParametersInfoW(SPI_SETACTIVEWINDOWTRACKING, 0, Some(on as usize as _), SPIF_SENDCHANGE) };
}

/// The window under the mouse gets the keyboard, without coming to the front.
fn follow(on: bool) {
    let mut before = BEFORE.lock().unwrap();
    match *before {
        None if on => {
            *before = Some(tracking());
            track(true);
        }
        Some(was) if !on => {
            track(was);
            *before = None;
        }
        _ => {}
    }
}

pub fn leave() {
    follow(false);
    AWAKE.store(false, SeqCst);
}

static AWAKE: AtomicBool = AtomicBool::new(false);

pub fn awake() -> bool {
    AWAKE.load(SeqCst)
}

/// The PC and its displays stay on until this is called again.
pub fn stay_awake() {
    let on = !AWAKE.fetch_xor(true, SeqCst);
    toast::say(if on { "The PC stays awake" } else { "The PC may sleep again" });
    if on {
        crate::load::spawn(|| unsafe {
            // Holds for as long as this thread is there.
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            while AWAKE.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
            }
            SetThreadExecutionState(ES_CONTINUOUS);
        });
    }
}

/// Paste only the words, without their looks.
pub fn paste_plain() {
    crate::load::spawn(|| {
        if !clips::make_plain() {
            return toast::say("There is no text to paste");
        }
        // The shortcut itself may still be down.
        if let_go() {
            tap::paste();
        }
    });
}

fn desktop() -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(p.to_string().unwrap_or_default());
        CoTaskMemFree(Some(p.0 as _));
        Ok(path)
    }
}

/// "name", or "name (2)" and so on, whichever is free.
fn free(dir: &std::path::Path, name: &str, end: &str) -> PathBuf {
    (1..).map(|i| dir.join(if i == 1 { format!("{name}{end}") } else { format!("{name} ({i}){end}") })).find(|p| !p.exists()).unwrap()
}

/// A new folder or text file on the desktop.
pub fn create(folder: bool) {
    let made = desktop().and_then(|d| {
        let p = if folder { free(&d, "New folder", "") } else { free(&d, "New text file", ".txt") };
        if folder { std::fs::create_dir(&p)? } else { std::fs::File::create_new(&p).map(drop)? }
        Ok(p)
    });
    match made {
        Ok(p) => {
            let p = HSTRING::from(p.as_os_str());
            unsafe { SHChangeNotify(if folder { SHCNE_MKDIR } else { SHCNE_CREATE }, SHCNF_PATHW, Some(p.as_ptr() as _), None) };
        }
        Err(e) => toast::say(format!("Could not create it: {e:#}")),
    }
}

pub const PASTE: usize = 0x701A;
pub const REFRESH: usize = 0x7103;
pub const ICONS: usize = 0x7402;

/// One of the commands in Explorer's own menu of the desktop.
pub fn desk(command: usize) {
    if let Some(v) = menu::view() {
        let _ = unsafe { PostMessageW(Some(v), WM_COMMAND, WPARAM(command), LPARAM(0)) };
    }
}

pub fn terminal() {
    // Windows 11 has it, others may not.
    icons::launch(if icons::target("wt.exe").is_some() || which("wt.exe") { "wt.exe" } else { "powershell.exe" });
}

fn which(name: &str) -> bool {
    std::env::var_os("LOCALAPPDATA").is_some_and(|d| PathBuf::from(d).join(r"Microsoft\WindowsApps").join(name).symlink_metadata().is_ok())
}

/// With this key, Explorer shows the full menu at once.
const CLASSIC: &str = r"Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}";

pub fn classic() -> bool {
    let mut key = HKEY::default();
    let there = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(format!(r"{CLASSIC}\InprocServer32")), None, KEY_READ, &mut key) }.is_ok();
    if there {
        let _ = unsafe { RegCloseKey(key) };
    }
    there
}

pub fn set_classic(on: bool) -> Result<()> {
    unsafe {
        if on {
            let path = HSTRING::from(format!(r"{CLASSIC}\InprocServer32"));
            // An empty default value: there is no such library.
            RegSetKeyValueW(HKEY_CURRENT_USER, &path, PCWSTR::null(), REG_SZ.0, Some(w!("").as_ptr() as _), 2).ok()?;
        } else {
            RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(CLASSIC)).ok()?;
        }
    }
    Ok(())
}

/// End Explorer and start it again. Open folders are closed.
pub fn restart_explorer() -> Result<()> {
    unsafe {
        let bar = platform::taskbar().context("Explorer is not running")?;
        let mut process = 0;
        GetWindowThreadProcessId(bar, Some(&mut process));
        let p = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION | PROCESS_SYNCHRONIZE, false, process)?;
        // The new one gets the rights the old one had, which may be fewer than
        // ours. Windows itself starts none after one that was ended.
        let (mut token, mut own) = (HANDLE::default(), HANDLE::default());
        let kept = OpenProcessToken(p, TOKEN_DUPLICATE | TOKEN_QUERY, &mut token)
            .and_then(|()| DuplicateTokenEx(token, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut own));
        let _ = CloseHandle(token);
        let done = TerminateProcess(p, 1);
        let _ = WaitForSingleObject(p, 5000);
        let _ = CloseHandle(p);
        done?;
        let own = own.0 as isize;
        crate::load::spawn(move || {
            let own = HANDLE(own as _);
            let started = kept.is_ok() && begin_explorer(own).is_ok();
            let _ = CloseHandle(own);
            // It asks for nothing more than that by itself.
            if !started && let Err(e) = std::process::Command::new(shell()).spawn() {
                log::error!("Explorer did not start again: {e}");
            }
            // One that did not get as far as its taskbar.
            std::thread::sleep(Duration::from_secs(8));
            if platform::taskbar().is_none() {
                log::warn!("Explorer has no taskbar yet, once more");
                let _ = std::process::Command::new(shell()).spawn();
            }
        });
        Ok(())
    }
}

fn shell() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("explorer.exe")
}

unsafe fn begin_explorer(token: HANDLE) -> Result<()> {
    unsafe {
        let mut line: Vec<u16> = shell().to_string_lossy().encode_utf16().chain([0]).collect();
        let info = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut new = PROCESS_INFORMATION::default();
        let flags = PROCESS_CREATION_FLAGS(0);
        CreateProcessWithTokenW(token, LOGON_WITH_PROFILE, None, Some(windows_core::PWSTR(line.as_mut_ptr())), flags, None, None, &info, &mut new)?;
        let _ = CloseHandle(new.hThread);
        let _ = CloseHandle(new.hProcess);
        Ok(())
    }
}

/// A key goes down and up again, for tests.
#[cfg(test)]
fn tick(key: VIRTUAL_KEY) {
    let code = unsafe { MapVirtualKeyW(key.0 as u32, MAPVK_VK_TO_VSC) } as u8;
    unsafe {
        keybd_event(key.0 as u8, code, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(key.0 as u8, code, KEYEVENTF_KEYUP, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_things_get_a_free_name() {
        let dir = std::env::temp_dir().join("rustpaper-handy");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("New folder")).unwrap();
        assert_eq!(free(&dir, "New folder", ""), dir.join("New folder (2)"));
        assert_eq!(free(&dir, "New text file", ".txt"), dir.join("New text file.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Scroll Lock, which does nothing in most programs, on and off again.
    #[test]
    #[ignore]
    fn a_new_thread_knows_the_locks() {
        let now = || crate::load::spawn(|| unsafe { GetKeyState(VK_SCROLL.0 as i32) } & 1).join().unwrap();
        let first = now();
        tick(VK_SCROLL);
        std::thread::sleep(Duration::from_millis(60));
        let second = now();
        tick(VK_SCROLL);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!((first != second, now()), (true, first));
    }

    /// Follows, and is as before after.
    #[test]
    #[ignore]
    fn focus_follows_and_stops() {
        let was = tracking();
        follow(true);
        let on = tracking();
        follow(false);
        assert_eq!((on, tracking()), (true, was));
    }

    #[test]
    #[ignore]
    fn stays_awake_and_not() {
        let state = || {
            let mut s = 0u32;
            let _ = unsafe { CallNtPowerInformation(SystemExecutionState, None, 0, Some(&mut s as *mut _ as _), 4) };
            s & ES_DISPLAY_REQUIRED.0 != 0
        };
        let before = state();
        stay_awake();
        std::thread::sleep(Duration::from_millis(200));
        let on = state();
        stay_awake();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!((on, state()), (true, before));
    }

    /// In a folder of its own that it opens: a copied picture becomes a file,
    /// the folder is closed and comes back.
    #[test]
    #[ignore]
    fn pastes_a_file_and_reopens_the_folder() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dir = std::env::temp_dir().canonicalize().unwrap().join("rustpaper-paste");
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        again::configure(true);
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let find = || {
            (0..60).find_map(|_| {
                wait(100);
                here::all().unwrap().into_iter().find(|o| o.view.folder().is_ok_and(|f| f == dir))
            })
        };
        std::process::Command::new("explorer.exe").arg(&dir).spawn().unwrap();
        let o = find().expect("no folder");
        wait(700);
        let front = platform::front().0 as isize == o.window;
        let kept = clips::keep();
        clips::put_picture(&image::RgbaImage::from_pixel(40, 30, image::Rgba([200, 30, 30, 255]))).unwrap();
        let ours = clips::not_a_file();
        paste_file();
        wait(1500);
        clips::bring(kept);
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let _ = unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(HWND(o.window as _), None), &mut info) };
        // Asked now: it is gone with the folder.
        let typed_in = platform::class_name(info.hwndFocus);
        println!("in front {front}, chosen {:?}, keyboard in {typed_in}", o.view.chosen());
        let made = image::open(dir.join("Picture.png")).map(|p| (p.width(), p.height()));
        // Out of the name, or it would not close.
        tap::press(&[VK_ESCAPE.0]);
        wait(200);
        unsafe { PostMessageW(Some(HWND(o.window as _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
        wait(900);
        let gone = !here::all().unwrap().iter().any(|a| a.window == o.window);
        again::back();
        let again = find();
        if let Some(a) = &again {
            unsafe { PostMessageW(Some(HWND(a.window as _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
        }
        wait(300);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(typed_in, "Edit");
        assert_eq!((ours, made.ok(), gone, again.is_some()), (true, Some((40, 30)), true, true));
    }
}
