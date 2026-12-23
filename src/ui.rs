//! The UI thread: tray icon, settings window, and Windows notifications.
//!
//! It is separate from the engine so an open menu or a window being dragged
//! never freezes the wallpaper.

use std::{
    cell::{Cell, RefCell},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst},
    },
};

use anyhow::{Context, Result};
use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{
        Com::*, DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW, Power::*,
        RemoteDesktop::*, SystemServices::GUID_CONSOLE_DISPLAY_STATE,
    },
    UI::{Accessibility::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::Common::COMDLG_FILTERSPEC, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, Interface, PCWSTR, w};

use crate::{
    cmd::{self, Cmd},
    config::{Hold, Keys},
    keys,
    platform::{self, wide},
    render::web,
    shop,
    thumbs,
};

pub const CONTROL_CLASS: PCWSTR = w!("RustPaperControl");
const WM_TRAY: u32 = WM_APP + 1;
const WM_STATE: u32 = WM_APP + 2;
const WM_SHOP: u32 = WM_APP + 3;
const WM_KEYS: u32 = WM_APP + 4;
const TIMER_REPORT: usize = 1;
const TIMER_HOLD: usize = 2;

static CONTROL: AtomicIsize = AtomicIsize::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<String> = Mutex::new(String::new());
static SHOP_TAG: Mutex<String> = Mutex::new(String::new());
static KEYS: Mutex<Option<(Keys, Hold)>> = Mutex::new(None);
static TAKEN: Mutex<Vec<&str>> = Mutex::new(Vec::new());
static DESKTOP_SEEN: AtomicBool = AtomicBool::new(false);
static AWAY: AtomicBool = AtomicBool::new(false);

struct Settings {
    hwnd: HWND,
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static IN_USE: RefCell<Option<Keys>> = const { RefCell::new(None) };
    static WHEEL: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static SCROLLED: Cell<(u32, i32)> = const { Cell::new((0, 0)) };
    static TASKBAR_CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

pub fn settings_open() -> bool {
    OPEN.load(SeqCst)
}

fn control() -> HWND {
    HWND(CONTROL.load(SeqCst) as _)
}

pub fn set_paused(on: bool) {
    if PAUSED.swap(on, SeqCst) != on {
        tray(NIM_MODIFY);
    }
}

/// Locked, or the display is off.
pub fn away() -> bool {
    AWAY.load(SeqCst)
}

pub fn set_keys(k: &Keys, hold: Hold) {
    let new = Some((k.clone(), hold));
    let mut now = KEYS.lock().unwrap();
    if *now != new {
        *now = new;
        tell(WM_KEYS);
    }
}

/// Which shortcuts another program already uses.
pub fn taken_keys() -> Vec<&'static str> {
    TAKEN.lock().unwrap().clone()
}

pub fn set_desktop_seen(on: bool) {
    if DESKTOP_SEEN.swap(on, SeqCst) != on {
        tell(WM_KEYS);
    }
}

fn tell(message: u32) {
    unsafe {
        let _ = PostMessageW(Some(control()), message, WPARAM(0), LPARAM(0));
    }
}

/// Take the shortcuts, and watch for the held key while there is a desktop to
/// scroll on. Looking now and then costs less than listening to every key.
fn use_keys(hwnd: HWND) {
    let Some((k, hold)) = KEYS.lock().unwrap().clone() else { return };
    if IN_USE.replace(Some(k.clone())).as_ref() != Some(&k) {
        register(hwnd, &k);
    }
    unsafe {
        if hold != Hold::Off && DESKTOP_SEEN.load(SeqCst) {
            SetTimer(Some(hwnd), TIMER_HOLD, 40, None);
        } else {
            let _ = KillTimer(Some(hwnd), TIMER_HOLD);
            watch_wheel(false);
        }
    }
}

fn register(hwnd: HWND, k: &Keys) {
    let mut taken = Vec::new();
    for (i, (name, text)) in list(k).into_iter().enumerate() {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), i as i32);
            if let Some((mods, vk)) = keys::parse(text)
                && RegisterHotKey(Some(hwnd), i as i32, mods | MOD_NOREPEAT, vk).is_err()
            {
                log::warn!("the shortcut {text} is used by another program");
                taken.push(name);
            }
        }
    }
    *TAKEN.lock().unwrap() = taken;
}

fn list(k: &Keys) -> [(&'static str, &str); 5] {
    [("next", &k.next), ("previous", &k.previous), ("pause", &k.pause), ("mute", &k.mute), ("favorite", &k.favorite)]
}

fn held() -> bool {
    let vk = match KEYS.lock().unwrap().as_ref().map(|k| k.1) {
        Some(Hold::Alt) => VK_MENU,
        Some(Hold::Ctrl) => VK_CONTROL,
        Some(Hold::Shift) => VK_SHIFT,
        Some(Hold::Win) => VK_LWIN,
        _ => return false,
    };
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

/// Only while the key is down, so the mouse is never slowed otherwise.
fn watch_wheel(on: bool) {
    unsafe {
        match (on, WHEEL.get()) {
            (true, None) => WHEEL.set(SetWindowsHookExW(WH_MOUSE_LL, Some(wheel), None, 0).ok()),
            (false, Some(h)) => {
                let _ = UnhookWindowsHookEx(h);
                WHEEL.set(None);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn wheel(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32
            && wp.0 as u32 == WM_MOUSEWHEEL
            && held()
            && let Some(at) = platform::cursor_on_desktop()
        {
            let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let turned = (info.mouseData >> 16) as i16 as i32;
            let (last, sum) = SCROLLED.get();
            // Touchpads send many small turns.
            let sum = if sum.signum() == -turned.signum() { turned } else { sum + turned };
            if sum.abs() >= 120 && info.time.wrapping_sub(last) > 140 {
                SCROLLED.set((info.time, 0));
                cmd::send(Cmd::Step { back: sum > 0, at: Some(at) });
                // An unused key, so letting go opens no menu.
                keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
            } else {
                SCROLLED.set((last, sum.clamp(-120, 120)));
            }
            return LRESULT(1);
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

/// Give the settings window new contents. Callable from any thread.
pub fn show_state(json: String) {
    *STATE.lock().unwrap() = json;
    unsafe {
        let _ = PostMessageW(Some(control()), WM_STATE, WPARAM(0), LPARAM(0));
    }
}

pub fn start(open_settings: bool) {
    std::thread::spawn(move || {
        if let Err(e) = run(open_settings) {
            log::error!("tray: {e:#}");
        }
    });
}

fn run(open_settings: bool) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let instance = GetModuleHandleW(None)?.into();
        let icon = LoadIconW(Some(instance), PCWSTR(1 as _))?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(control_proc),
            hInstance: instance,
            lpszClassName: CONTROL_CLASS,
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(settings_proc),
            hInstance: instance,
            lpszClassName: w!("RustPaperSettings"),
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: CreateSolidBrush(COLORREF(0x151414)),
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(shop::window_proc),
            hInstance: instance,
            lpszClassName: w!("RustPaperShop"),
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: CreateSolidBrush(COLORREF(0x151414)),
            ..Default::default()
        });
        // A real (hidden) window: message-only ones miss TaskbarCreated.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW, CONTROL_CLASS, w!("RustPaper"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None,
        )?;
        CONTROL.store(hwnd.0 as isize, SeqCst);
        tray(NIM_ADD);
        // Settings may have arrived before there was a window.
        tell(WM_KEYS);
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        let _ = RegisterPowerSettingNotification(
            HANDLE(hwnd.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE,
        );
        for (from, to) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ] {
            SetWinEventHook(from, to, None, Some(window_moved), 0, 0, WINEVENT_OUTOFCONTEXT);
        }
        if open_settings {
            show_settings();
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

pub fn remove_tray() {
    tray(NIM_DELETE);
}

fn tray(action: NOTIFY_ICON_MESSAGE) {
    unsafe {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: control(),
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: GetModuleHandleW(None)
                .and_then(|m| LoadIconW(Some(m.into()), PCWSTR(1 as _)))
                .unwrap_or_default(),
            ..Default::default()
        };
        let tip = wide(if PAUSED.load(SeqCst) { "RustPaper, paused" } else { "RustPaper" });
        d.szTip[..tip.len()].copy_from_slice(&tip);
        if !Shell_NotifyIconW(action, &d).as_bool() {
            log::debug!("tray icon action {action:?} failed");
        }
    }
}

unsafe extern "system" fn window_moved(
    _: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32,
) {
    cmd::send(Cmd::Look);
}

extern "system" fn control_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TRAY => match lp.0 as u32 {
                WM_LBUTTONUP => show_settings(),
                WM_RBUTTONUP => menu(hwnd),
                _ => {}
            },
            WM_STATE => SETTINGS.with_borrow(|s| {
                if let Some(s) = s {
                    let _ = s.view.PostWebMessageAsJson(&HSTRING::from(STATE.lock().unwrap().as_str()));
                }
            }),
            WM_SHOP => {
                let tag = SHOP_TAG.lock().unwrap().clone();
                if let Err(e) = shop::show(&tag) {
                    log::error!("shop: {e:#}");
                }
            }
            WM_TIMER if wp.0 == TIMER_HOLD => watch_wheel(held() && platform::cursor_on_desktop().is_some()),
            WM_TIMER => cmd::send(Cmd::Report),
            WM_KEYS => use_keys(hwnd),
            WM_HOTKEY => match wp.0 {
                0 => cmd::send(Cmd::Step { back: false, at: None }),
                1 => cmd::send(Cmd::Step { back: true, at: None }),
                2 => cmd::send(Cmd::Pause(None)),
                3 => cmd::send(Cmd::Mute),
                4 => cmd::send(Cmd::Like),
                _ => {}
            },
            WM_COPYDATA => {
                let d = &*(lp.0 as *const COPYDATASTRUCT);
                let bytes = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                let text = String::from_utf8_lossy(bytes);
                let words: Vec<&str> = text.split('\n').collect();
                match cmd::parse(&words) {
                    Some(c) => cmd::send(c),
                    // Not from inside the sender's blocking SendMessage.
                    None if words == ["settings"] => {
                        let _ = PostMessageW(Some(hwnd), WM_TRAY, WPARAM(0), LPARAM(WM_LBUTTONUP as isize));
                    }
                    None => return LRESULT(0),
                }
                return LRESULT(1);
            }
            WM_WTSSESSION_CHANGE => match wp.0 as u32 {
                l @ (WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) => {
                    AWAY.store(l == WTS_SESSION_LOCK, SeqCst);
                    cmd::send(Cmd::Locked(l == WTS_SESSION_LOCK));
                }
                _ => {}
            },
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => {
                let s = &*(lp.0 as *const POWERBROADCAST_SETTING);
                if s.PowerSetting == GUID_CONSOLE_DISPLAY_STATE {
                    cmd::send(Cmd::DisplayOff(s.Data[0] == 0));
                }
                return LRESULT(1);
            }
            WM_ENDSESSION if wp.0 != 0 => cmd::send(Cmd::Quit),
            m if m == TASKBAR_CREATED.with(|t| *t) => tray(NIM_ADD),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

unsafe fn menu(hwnd: HWND) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let pause = if PAUSED.load(SeqCst) { w!("Resume") } else { w!("Pause") };
        for (id, text) in [(1, w!("Settings")), (2, pause), (3, w!("Next wallpaper")), (0, w!("")), (4, w!("Quit"))] {
            let _ = AppendMenuW(m, if id == 0 { MF_SEPARATOR } else { MF_STRING }, id, text);
        }
        let _ = SetMenuDefaultItem(m, 1, 0);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Without this the menu stays open when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        match picked.0 {
            1 => show_settings(),
            2 => cmd::send(Cmd::Pause(None)),
            3 => cmd::send(Cmd::Next),
            4 => cmd::send(Cmd::Quit),
            _ => {}
        }
    }
}

fn show_settings() {
    unsafe {
        if let Some(hwnd) = SETTINGS.with_borrow(|s| s.as_ref().map(|s| s.hwnd)) {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            return;
        }
        // Opening pumps messages, so a second click can arrive halfway.
        if OPEN.swap(true, SeqCst) {
            return;
        }
        if let Err(e) = open_settings() {
            OPEN.store(false, SeqCst);
            log::error!("settings: {e:#}");
            let text = HSTRING::from(format!(
                "The settings window could not open.\n\n{e:#}\n\nWallpapers keep running, and you can edit {} instead.",
                crate::config::Config::path().display()
            ));
            MessageBoxW(None, &text, w!("RustPaper"), MB_ICONERROR);
        }
    }
}

fn open_settings() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let dpi = GetDpiForSystem() as i32;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("RustPaperSettings"),
            w!("RustPaper"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1120 * dpi / 96,
            760 * dpi / 96,
            None,
            None,
            Some(instance),
            None,
        )?;
        let dark = 1i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let opened = (|| {
            let controller = web::controller(&web::environment("settings")?, hwnd)?;
            controller.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 255, R: 0x14, G: 0x14, B: 0x15,
            })?;
            let view = controller.CoreWebView2()?;
            web::lock_down(&view)?;
            std::fs::create_dir_all(thumbs::dir()).context("creating the preview folder")?;
            view.cast::<ICoreWebView2_3>()?.SetVirtualHostNameToFolderMapping(
                w!("thumbs.rustpaper"),
                &HSTRING::from(thumbs::dir().as_os_str()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
            )?;
            web::on_message(&view, |m| {
                if let Err(e) = from_page(&m) {
                    log::warn!("settings message {m}: {e:#}");
                }
            })?;
            view.NavigateToString(&HSTRING::from(include_str!("../ui/index.html")))?;
            Ok(Settings { hwnd, controller, view })
        })();
        match opened {
            Ok(s) => {
                SETTINGS.set(Some(s));
                fit_page(hwnd);
                SetTimer(Some(control()), TIMER_REPORT, 1000, None);
                Ok(())
            }
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                Err(e)
            }
        }
    }
}

fn from_page(message: &str) -> Result<()> {
    let m: Value = serde_json::from_str(message)?;
    let text = |k: &str| m[k].as_str().map(str::to_string).with_context(|| format!("missing {k}"));
    cmd::send(match m["do"].as_str().unwrap_or_default() {
        "ready" => Cmd::Report,
        "set" => Cmd::Set { source: text("source")?, monitor: text("monitor").ok() },
        "add" => Cmd::Add(text("source")?),
        "remove" => Cmd::Remove(text("source")?),
        "import" => Cmd::Import,
        "download" => Cmd::Download(m["on"] == true),
        "change" => Cmd::Change(text("section")?, text("key")?, m["value"].clone()),
        "adjust" => Cmd::Adjust {
            source: text("source")?,
            adjust: serde_json::from_value(m["adjust"].clone()).context("bad adjustment")?,
            save: m["save"] == true,
        },
        "favorite" => Cmd::Favorite(text("source")?, m["on"] == true),
        "reset" => Cmd::Reset,
        "folder" => {
            std::fs::create_dir_all(shop::dir())?;
            unsafe {
                ShellExecuteW(None, w!("open"), &HSTRING::from(shop::dir().as_os_str()), None, None, SW_SHOWNORMAL);
            }
            return Ok(());
        }
        "caption" => {
            // The title bar joins whatever the page looks like at the top.
            let color = text("color")?;
            let rgb = u32::from_str_radix(color.strip_prefix('#').unwrap_or_default(), 16)?;
            let bgr = (rgb & 0xff) << 16 | rgb & 0xff00 | rgb >> 16 & 0xff;
            SETTINGS.with_borrow(|s| {
                if let Some(s) = s {
                    let _ = unsafe { DwmSetWindowAttribute(s.hwnd, DWMWA_CAPTION_COLOR, &bgr as *const _ as _, 4) };
                }
            });
            return Ok(());
        }
        "autostart" => Cmd::Autostart(m["on"] == true),
        "pause" => Cmd::Pause(None),
        "next" => Cmd::Next,
        "shop" => {
            // Opened from the message loop; a browser cannot start inside another's event.
            *SHOP_TAG.lock().unwrap() = text("tag")?;
            unsafe { PostMessageW(Some(control()), WM_SHOP, WPARAM(0), LPARAM(0))? };
            return Ok(());
        }
        "browse" => {
            pick_file();
            return Ok(());
        }
        other => anyhow::bail!("unknown action {other:?}"),
    });
    Ok(())
}

/// The file dialog gets its own thread; it must not run inside a page event.
fn pick_file() {
    let owner = SETTINGS.with_borrow(|s| s.as_ref().map_or(0, |s| s.hwnd.0 as isize));
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows_core::Result<String> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            d.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("Wallpapers"),
                pszSpec: w!("*.mp4;*.m4v;*.mov;*.mkv;*.webm;*.wmv;*.avi;*.gif;*.png;*.jpg;*.jpeg;*.bmp;*.webp;*.html;*.htm;*.glsl;*.frag;project.json;LivelyInfo.json"),
            }])?;
            d.Show(Some(HWND(owner as _)))?;
            let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as _));
            Ok(path)
        })();
        // An error here is almost always just Cancel.
        if let Ok(path) = picked {
            cmd::send(Cmd::Add(path));
        }
    });
}

fn fit_page(hwnd: HWND) {
    SETTINGS.with_borrow(|s| {
        if let Some(s) = s {
            unsafe {
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                let _ = s.controller.SetBounds(r);
            }
        }
    });
}

extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => fit_page(hwnd),
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 760 * dpi / 96, y: 520 * dpi / 96 };
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(control()), TIMER_REPORT);
                // Closing shuts the browser down, so settings cost nothing when closed.
                if let Some(s) = SETTINGS.take() {
                    let _ = s.controller.Close();
                }
                OPEN.store(false, SeqCst);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}
