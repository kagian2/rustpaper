//! The UI thread: tray icon, settings window, and Windows notifications.
//!
//! It is separate from the engine so an open menu or a window being dragged
//! never freezes the wallpaper.

use std::{
    cell::RefCell,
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
    config::Keys,
    crisp, guard,
    keys, picker,
    platform::{self, Stir, wide},
    render::web,
    shell, shop, tap, theme,
    thumbs,
};

pub const CONTROL_CLASS: PCWSTR = w!("RustPaperControl");
const WM_TRAY: u32 = WM_APP + 1;
const WM_STATE: u32 = WM_APP + 2;
const WM_SHOP: u32 = WM_APP + 3;
const WM_KEYS: u32 = WM_APP + 4;
/// From our library inside Explorer: it lacks icons.
const WM_ICONS: u32 = WM_APP + 5;
const TIMER_REPORT: usize = 1;

static CONTROL: AtomicIsize = AtomicIsize::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<String> = Mutex::new(String::new());
static SHOP_TAG: Mutex<String> = Mutex::new(String::new());
/// The shortcuts, and those of single sounds with their names.
type All = (Keys, Vec<(String, String)>);
static KEYS: Mutex<Option<All>> = Mutex::new(None);
static TAKEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
static AWAY: AtomicBool = AtomicBool::new(false);

struct Settings {
    hwnd: HWND,
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
    /// The state the page has.
    shown: String,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static IN_USE: RefCell<Option<All>> = const { RefCell::new(None) };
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

/// The page may show something else than what is, so tell it all again.
static RESEND: AtomicBool = AtomicBool::new(false);

/// Windows is asking the user about the helper.
static ASKING: AtomicBool = AtomicBool::new(false);
/// The page waits for keys that become a shortcut, so ours must not act.
static RECORDING: AtomicBool = AtomicBool::new(false);
/// What the settings window remembers for the next time: its size, and
/// whatever its page keeps. Loaded when first needed.
static MEMORY: Mutex<Option<Value>> = Mutex::new(None);

pub fn asking() -> bool {
    ASKING.load(SeqCst)
}

pub fn memory() -> Value {
    let read = || {
        let text = std::fs::read_to_string(memory_file()).ok()?;
        serde_json::from_str(&text).ok().filter(Value::is_object)
    };
    MEMORY.lock().unwrap().get_or_insert_with(|| read().unwrap_or_else(|| serde_json::json!({}))).clone()
}

fn memory_file() -> std::path::PathBuf {
    crate::config::local_dir().join("window.json")
}

fn remember(key: &str, value: Value) {
    let mut all = memory();
    all[key] = value;
    if let Err(e) = std::fs::write(memory_file(), all.to_string()) {
        log::warn!("settings window: {e}");
    }
    *MEMORY.lock().unwrap() = Some(all);
}

/// Locked, or the display is off.
pub fn away() -> bool {
    AWAY.load(SeqCst)
}

pub fn set_keys(k: &Keys, sounds: Vec<(String, String)>) {
    let new = Some((k.clone(), sounds));
    let mut now = KEYS.lock().unwrap();
    if *now != new {
        *now = new;
        tell(WM_KEYS);
    }
}

/// Which shortcuts another program already uses.
pub fn taken_keys() -> Vec<String> {
    TAKEN.lock().unwrap().clone()
}

fn tell(message: u32) {
    unsafe {
        let _ = PostMessageW(Some(control()), message, WPARAM(0), LPARAM(0));
    }
}

/// Take the shortcuts.
fn use_keys(hwnd: HWND) {
    if RECORDING.load(SeqCst) {
        return;
    }
    let Some(k) = KEYS.lock().unwrap().clone() else { return };
    if IN_USE.replace(Some(k.clone())).as_ref() != Some(&k) {
        register(hwnd, &k);
    }
}

/// Let go of the shortcuts while the page waits for one, or take them again.
fn record(on: bool) {
    if RECORDING.swap(on, SeqCst) == on {
        return;
    }
    if let Some(k) = IN_USE.take().filter(|_| on) {
        for (i, ..) in list(&k) {
            unsafe {
                let _ = UnregisterHotKey(Some(control()), i as i32);
            }
        }
    }
    if !on {
        tell(WM_KEYS);
    }
}

/// Of the first sound; the others follow.
const SOUNDS: usize = 100;

fn register(hwnd: HWND, k: &All) {
    let mut taken = Vec::new();
    // There may have been more sounds before.
    (SOUNDS..SOUNDS + 200).for_each(|i| drop(unsafe { UnregisterHotKey(Some(hwnd), i as i32) }));
    for (i, name, text) in list(k) {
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

fn list((k, sounds): &All) -> Vec<(usize, String, &str)> {
    let ours = [("next", &k.next), ("previous", &k.previous), ("pause", &k.pause), ("mute", &k.mute), ("favorite", &k.favorite), ("pick", &k.pick),
        ("top", &k.top), ("scratch", &k.scratch), ("mic", &k.mic), ("quick", &k.quick), ("wheel", &k.wheel), ("board", &k.board), ("replay", &k.replay),
        ("color", &k.color), ("mini", &k.mini), ("plain", &k.plain), ("awake", &k.awake), ("curtain", &k.curtain), ("fix", &k.fix), ("again", &k.again),
        ("find", &k.find), ("phone", &k.phone)];
    let ours = ours.into_iter().enumerate().map(|(i, (name, text))| (i, name.to_string(), text.as_str()));
    ours.chain(sounds.iter().take(200).enumerate().map(|(i, (name, text))| (SOUNDS + i, format!("sound:{name}"), text.as_str()))).collect()
}

/// Give the settings window new contents. Callable from any thread.
pub fn show_state(json: String) {
    *STATE.lock().unwrap() = json;
    unsafe {
        let _ = PostMessageW(Some(control()), WM_STATE, WPARAM(0), LPARAM(0));
    }
}

pub fn start(open_settings: bool) {
    crate::load::spawn(move || {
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
        guard::mark();
        tray(NIM_ADD);
        // Settings may have arrived before there was a window.
        tell(WM_KEYS);
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        let _ = RegisterPowerSettingNotification(
            HANDLE(hwnd.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE,
        );
        for (from, to) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            // Other desktops, and apps from the Store.
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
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
    _: HWINEVENTHOOK, event: u32, window: HWND, _: i32, _: i32, _: u32, _: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        tap::fronted(window);
        crate::focus::came(window);
    }
    platform::stirred(match event {
        EVENT_SYSTEM_MOVESIZESTART => Stir::Held,
        EVENT_SYSTEM_MOVESIZEEND => Stir::LetGo,
        _ => Stir::Other,
    });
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
            WM_ICONS => crisp::wanted(shell::icons_made),
            WM_STATE => SETTINGS.with_borrow_mut(|s| {
                // The page works through all of it each time.
                let state = STATE.lock().unwrap();
                if let Some(s) = s.as_mut().filter(|s| RESEND.swap(false, SeqCst) || s.shown != *state) {
                    let _ = s.view.PostWebMessageAsJson(&HSTRING::from(state.as_str()));
                    s.shown.clone_from(&state);
                }
                if let Some(s) = s.as_ref().filter(|s| !s.shown.is_empty())
                    && let Some(open) = ASKED.lock().unwrap().take()
                {
                    let _ = s.view.PostWebMessageAsJson(&HSTRING::from(serde_json::json!({ "open": open }).to_string()));
                }
            }),
            WM_SHOP => {
                let tag = SHOP_TAG.lock().unwrap().clone();
                if let Err(e) = shop::show(&tag) {
                    log::error!("shop: {e:#}");
                }
            }
            WM_TIMER => {
                let seen = SETTINGS.with_borrow(|s| s.as_ref().is_some_and(|s| !IsIconic(s.hwnd).as_bool()));
                if seen {
                    cmd::send(Cmd::Report);
                }
            }
            WM_KEYS => use_keys(hwnd),
            guard::WM_SAID => guard::said(wp.0),
            WM_HOTKEY => match wp.0 {
                0 => cmd::send(Cmd::Step { back: false, at: None }),
                1 => cmd::send(Cmd::Step { back: true, at: None }),
                2 => cmd::send(Cmd::Pause(None)),
                3 => cmd::send(Cmd::Mute),
                4 => cmd::send(Cmd::Like),
                5 => picker::command("open"),
                6 => shell::keep_on_top(),
                7 => crate::scratch::toggle(),
                8 => crate::volume::toggle_mic(),
                9 => crate::quick::toggle(),
                10 => crate::wheel::open(),
                11 => crate::board::open(),
                12 => crate::replay::save(),
                13 => crate::snip::pick_color(),
                14 => crate::mini::toggle(),
                15 => crate::handy::paste_plain(),
                16 => crate::handy::stay_awake(),
                17 => cmd::send(Cmd::Curtain),
                18 => crate::fix::typing(),
                19 => crate::again::back(),
                i if i >= SOUNDS => {
                    let name = IN_USE.with_borrow(|k| k.as_ref().and_then(|k| k.1.get(i - SOUNDS)).map(|s| s.0.clone()));
                    if let Some(name) = name {
                        crate::board::play(&name);
                    }
                }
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
                    None if words == ["start"] => crate::start::toggle(),
                    None if words == ["top"] => shell::keep_on_top(),
                    None if words == ["quick"] => crate::quick::toggle(),
                    None if words == ["wheel"] => crate::wheel::open(),
                    None if words == ["snip"] => crate::snip::open(),
                    None if words == ["board"] => crate::board::open(),
                    None if words == ["replay"] => crate::replay::save(),
                    None if words == ["color"] => crate::snip::pick_color(),
                    None if words == ["mini"] => crate::mini::toggle(),
                    None if words == ["fix"] => crate::fix::typing(),
                    None if words == ["reopen"] => crate::again::back(),
                    None if matches!(words[..], ["find" | "phone" | "sort" | "convert" | "rename"]) => crate::deeds::run(&format!("do:{}", words[0])),
                    None if words == ["awake"] => crate::handy::stay_awake(),
                    None if words == ["explorer"] => crate::deeds::run("do:explorer"),
                    None if words == ["scratch"] => crate::scratch::toggle(),
                    None if words == ["overview"] && crate::overview::on() => crate::overview::toggle(),
                    None if words == ["clipboard"] && crate::clips::on() => crate::start::clips(),
                    None if words[0] == "tile" && crate::tile::on() => match crate::tile::parse(&words[1..]) {
                        Some(w) => crate::tile::tell(w),
                        None => return LRESULT(0),
                    },
                    None if words[0] == "space" && crate::spaces::on() => match crate::spaces::parse(&words[1..]) {
                        Some(h) => crate::spaces::hop(h),
                        None => return LRESULT(0),
                    },
                    None if words[0] == "pick" => picker::command(words.get(1).unwrap_or(&"open")),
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

/// Have the settings window opened, from any thread.
pub fn ask_settings() {
    unsafe {
        if let Ok(w) = FindWindowW(CONTROL_CLASS, None) {
            let _ = PostMessageW(Some(w), WM_TRAY, WPARAM(0), LPARAM(WM_LBUTTONUP as isize));
        }
    }
}

/// What the page shall open once it is there.
static ASKED: Mutex<Option<Value>> = Mutex::new(None);

/// The same, on one of its pages.
pub fn ask_page(page: &str) {
    ask(serde_json::json!({ "page": page }));
}

/// With the look of a program, by its file name.
pub fn ask_look(app: &str) {
    ask(serde_json::json!({ "page": "looks", "app": app }));
}

fn ask(what: Value) {
    remember("page", what["page"].clone());
    *ASKED.lock().unwrap() = Some(what);
    ask_settings();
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
            if let Ok(w) = FindWindowW(CONTROL_CLASS, None) {
                let _ = PostMessageW(Some(w), WM_STATE, WPARAM(0), LPARAM(0));
            }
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

/// As large as it was the last time, if that still fits on the screen.
fn window_size(dpi: i32) -> (i32, i32) {
    let last = memory();
    let mut room = RECT::default();
    let _ = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut room as *mut _ as _), Default::default()) };
    let side = |key: &str, usual: i64, least: i32, most: i32| {
        let wanted = last["size"][key].as_i64().unwrap_or(usual).clamp(0, 10_000) as i32 * dpi / 96;
        wanted.min(if most > 0 { most } else { i32::MAX }).max(least * dpi / 96)
    };
    (side("w", 1120, 760, room.right - room.left), side("h", 760, 520, room.bottom - room.top))
}

fn remember_size(hwnd: HWND) {
    unsafe {
        // The normal size, also while it is maximized or minimized.
        let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut place).is_ok() {
            let (r, dpi) = (place.rcNormalPosition, GetDpiForWindow(hwnd).max(96) as i32);
            remember("size", serde_json::json!({ "w": (r.right - r.left) * 96 / dpi, "h": (r.bottom - r.top) * 96 / dpi }));
        }
    }
}

/// Before the page is there, and where it is not yet when the window grows.
fn behind(hwnd: HWND, page: Option<&ICoreWebView2Controller>) {
    let [r, g, b] = theme::base().unwrap_or([0x14, 0x14, 0x15]);
    let dark = !theme::base().is_some_and(theme::is_light) as i32;
    unsafe {
        let brush = CreateSolidBrush(COLORREF(crate::colors::bgr([r, g, b])));
        let old = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush.0 as isize);
        let _ = DeleteObject(HGDIOBJ(old as _));
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        if let Some(c) = page.and_then(|p| p.cast::<ICoreWebView2Controller2>().ok()) {
            let _ = c.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: r, G: g, B: b });
        }
    }
}

fn open_settings() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let dpi = GetDpiForSystem() as i32;
        let size = window_size(dpi);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("RustPaperSettings"),
            w!("RustPaper"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            size.0,
            size.1,
            None,
            None,
            Some(instance),
            None,
        )?;
        behind(hwnd, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let opened = (|| {
            let controller = web::controller(&web::environment("settings")?, hwnd)?;
            behind(hwnd, Some(&controller));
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
            Ok(Settings { hwnd, controller, view, shown: String::new() })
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
        "ready" => {
            // From inside the page's own message; nobody else holds it now.
            SETTINGS.with_borrow_mut(|s| s.iter_mut().for_each(|s| s.shown.clear()));
            Cmd::Report
        }
        "set" => Cmd::Set { source: text("source")?, monitor: text("monitor").ok() },
        "add" => Cmd::Add(text("source")?),
        "remove" => Cmd::Remove(text("source")?),
        "import" => Cmd::Import,
        "download" => Cmd::Download(m["on"] == true),
        "download-more" => Cmd::More,
        "overlay-get" => {
            crate::hud::download();
            Cmd::Report
        }
        "overlay-open" => {
            crate::hud::open();
            Cmd::Report
        }
        "overlay-toggle" => {
            crate::hud::toggle();
            Cmd::Report
        }
        "change" => {
            let (section, key, value) = (text("section")?, text("key").unwrap_or_default(), m["value"].clone());
            if m["save"] == false { Cmd::Slide(section, key, value) } else { Cmd::Change(section, key, value) }
        }
        "record" => {
            record(m["on"] == true);
            return Ok(());
        }
        "remember" => {
            remember("page", m["value"].clone());
            return Ok(());
        }
        "adjust" => Cmd::Adjust {
            source: text("source")?,
            adjust: serde_json::from_value(m["adjust"].clone()).context("bad adjustment")?,
            save: m["save"] == true,
        },
        "property" => Cmd::Property {
            source: text("source")?,
            change: m["name"].as_str().map(|n| (n.to_string(), m["value"].clone())).filter(|c| !c.1.is_null()),
            save: m["save"] == true,
        },
        "extras" => Cmd::Extras(m["on"] != false),
        "profile-save" => Cmd::Profile { name: text("name")?, how: cmd::Keep::Save },
        "profile-use" => Cmd::Profile { name: text("name")?, how: cmd::Keep::Use },
        "profile-drop" => Cmd::Profile { name: text("name")?, how: cmd::Keep::Drop },
        "saver" => Cmd::Saver,
        "curtain" => Cmd::Curtain,
        "uninstall" => Cmd::Uninstall(text("app")?),
        "update" => Cmd::Update,
        "restart" => Cmd::Restart,
        "favorite" => Cmd::Favorite(text("source")?, m["on"] == true),
        "reset" => Cmd::Reset,
        "plugin-example" => {
            crate::plugins::example()?;
            Cmd::Report
        }
        what @ ("folder" | "theme-folder" | "plugin-folder" | "clips-folder") => {
            let dir = match what {
                "folder" => shop::dir(),
                "theme-folder" => theme::dir(),
                "clips-folder" => crate::replay::folder()?,
                _ => crate::plugins::dir(),
            };
            std::fs::create_dir_all(&dir)?;
            crate::icons::start(&dir.to_string_lossy(), "", w!("open"));
            return Ok(());
        }
        "theme-import" => {
            theme_file(None);
            return Ok(());
        }
        // The page says which one is chosen; its colors are those in use.
        "theme-export" => {
            theme_file(Some(serde_json::from_str::<Value>(&STATE.lock().unwrap())?["config"]["look"]["colors"].as_str().unwrap_or_default().into()));
            return Ok(());
        }
        "caption" => {
            // The title bar joins whatever the page looks like at the top.
            let color = text("color")?;
            let rgb = u32::from_str_radix(color.strip_prefix('#').unwrap_or_default(), 16)?;
            let bgr = (rgb & 0xff) << 16 | rgb & 0xff00 | rgb >> 16 & 0xff;
            SETTINGS.with_borrow(|s| {
                if let Some(s) = s {
                    // The page has other colors now, so what is behind it too.
                    behind(s.hwnd, Some(&s.controller));
                    let dark = !theme::is_light([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8]) as i32;
                    let _ = unsafe { DwmSetWindowAttribute(s.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4) };
                    let _ = unsafe { DwmSetWindowAttribute(s.hwnd, DWMWA_CAPTION_COLOR, &bgr as *const _ as _, 4) };
                }
            });
            return Ok(());
        }
        "autostart" => Cmd::Autostart(m["on"] == true),
        what @ ("guard" | "admin") => {
            let (on, admin) = (m["on"] == true, what == "admin");
            // Windows asks the user, which takes as long as it takes.
            if ASKING.swap(true, SeqCst) {
                return Ok(());
            }
            crate::load::spawn(move || {
                let done = if admin { crate::admin::set(on) } else { guard::set(on) };
                ASKING.store(false, SeqCst);
                // The switch may show what did not happen.
                RESEND.store(true, SeqCst);
                match done {
                    Ok(()) if admin => cmd::send(Cmd::Restart),
                    Ok(()) => {}
                    Err(e) => cmd::send(Cmd::Notice(format!("{e:#}"))),
                }
                cmd::send(Cmd::Report);
            });
            return Ok(());
        }
        "icons" => {
            crate::platform::set_icons_left(m["left"] == true)?;
            Cmd::Report
        }
        "pause" => Cmd::Pause(None),
        "next" => Cmd::Next,
        "shop" => {
            // Opened from the message loop; a browser cannot start inside another's event.
            *SHOP_TAG.lock().unwrap() = text("tag")?;
            unsafe { PostMessageW(Some(control()), WM_SHOP, WPARAM(0), LPARAM(0))? };
            return Ok(());
        }
        "fonts" => {
            crate::fonts::read_all();
            return Ok(());
        }
        "system-font" => {
            let name = text("name")?;
            Cmd::Notice(match crate::fonts::set_system(&name) {
                Ok(()) if name.is_empty() => "Windows has its own font again. Sign out and in to see it.".into(),
                Ok(()) => format!("{name} is the font of Windows now. Sign out and in to see it."),
                Err(e) => format!("The font was not changed: {e:#}"),
            })
        }
        "classic" => {
            if let Err(e) = crate::handy::set_classic(m["on"] == true) {
                return Err(e);
            }
            Cmd::Report
        }
        "explorer" => {
            crate::handy::restart_explorer()?;
            Cmd::Report
        }
        "icon" => {
            let app = text("app")?;
            pick_file(w!("Pictures"), w!("*.png;*.ico;*.webp;*.jpg;*.jpeg;*.bmp;*.gif"), |file| cmd::send(Cmd::Icon { app, file }));
            return Ok(());
        }
        "own-folder" => {
            pick_folder(|path| cmd::send(Cmd::Folder { path, look: "auto".into() }));
            return Ok(());
        }
        "folder-picture" => {
            let path = text("path")?;
            pick_file(w!("Pictures"), w!("*.png;*.ico;*.webp;*.jpg;*.jpeg;*.bmp;*.gif"), |look| cmd::send(Cmd::Folder { path, look }));
            return Ok(());
        }
        "deed" => {
            crate::deeds::run(&text("id")?);
            return Ok(());
        }
        "awake" => {
            crate::handy::stay_awake();
            Cmd::Report
        }
        "icons-folder" => {
            let d = crate::pack::dir();
            std::fs::create_dir_all(&d)?;
            crate::icons::launch(&d.display().to_string());
            Cmd::Report
        }
        "note" => {
            crate::notes::example()?;
            return Ok(());
        }
        "spotify" => {
            crate::tint::apply_spotify()?;
            return Ok(());
        }
        "programs" => {
            crate::deeds::read_programs();
            return Ok(());
        }
        "hours-forget" => {
            crate::hours::forget(&text("id")?);
            Cmd::Report
        }
        "setup-export" => {
            setup_file(Some(text("name").ok()));
            return Ok(());
        }
        "looks" => {
            crate::gallery::refresh();
            return Ok(());
        }
        "look-send" => Cmd::SendLook,
        "setup-import" => {
            setup_file(None);
            return Ok(());
        }
        "scene" => {
            let monitor = text("monitor").ok();
            let make = move |path: String| match crate::source::make_scene(path.as_ref()) {
                Ok(source) => {
                    cmd::send(Cmd::Add(source.clone()));
                    cmd::send(Cmd::Set { source, monitor });
                }
                Err(e) => cmd::send(Cmd::Notice(format!("RustPaper cannot use this picture: {e:#}"))),
            };
            match text("source") {
                Ok(path) => drop(crate::load::spawn(move || make(path))),
                Err(_) => pick_file(w!("Pictures"), w!("*.png;*.jpg;*.jpeg;*.bmp;*.webp"), make),
            }
            return Ok(());
        }
        "sound-play" => {
            crate::board::play(&text("name")?);
            return Ok(());
        }
        "sound-add" => {
            pick_file(w!("Sounds"), w!("*.mp3;*.wav;*.m4a;*.aac;*.flac;*.wma;*.ogg;*.opus;*.mp4"), |path| match crate::board::check(&path) {
                Ok(()) => cmd::send(Cmd::Sound(path)),
                Err(e) => cmd::send(Cmd::Notice(format!("Windows cannot play this file: {e:#}"))),
            });
            return Ok(());
        }
        "phone-files" => {
            pick_many(|files| crate::phone::send(files));
            return Ok(());
        }
        "browse" => {
            const ALL: PCWSTR = w!("*.mp4;*.m4v;*.mov;*.mkv;*.webm;*.wmv;*.avi;*.gif;*.png;*.jpg;*.jpeg;*.bmp;*.webp;*.html;*.htm;*.glsl;*.frag;project.json;LivelyInfo.json");
            pick_file(w!("Wallpapers"), ALL, |path| cmd::send(Cmd::Add(path)));
            return Ok(());
        }
        other => anyhow::bail!("unknown action {other:?}"),
    });
    Ok(())
}

fn pick_file(kind: PCWSTR, ends: PCWSTR, then: impl FnOnce(String) + Send + 'static) {
    let (kind, ends) = unsafe { (HSTRING::from_wide(kind.as_wide()), HSTRING::from_wide(ends.as_wide())) };
    pick_with(move |d| unsafe { d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(kind.as_ptr()), pszSpec: PCWSTR(ends.as_ptr()) }]) }, then);
}

fn pick_folder(then: impl FnOnce(String) + Send + 'static) {
    pick_with(|d| unsafe { d.SetOptions(d.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM) }, then);
}

fn pick_many(then: impl FnOnce(Vec<std::path::PathBuf>) + Send + 'static) {
    let owner = SETTINGS.with_borrow(|s| s.as_ref().map_or(0, |s| s.hwnd.0 as isize));
    crate::load::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows_core::Result<Vec<std::path::PathBuf>> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            d.SetOptions(d.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM)?;
            d.Show(Some(HWND(owner as _)))?;
            let all = d.GetResults()?;
            (0..all.GetCount()?)
                .map(|i| {
                    let name = all.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                    let path = name.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(name.0 as _));
                    Ok(path.into())
                })
                .collect()
        })();
        // An error here is almost always just Cancel.
        if let Ok(files) = picked {
            then(files);
        }
    });
}

/// The file dialog gets its own thread; it must not run inside a page event.
fn pick_with(how: impl FnOnce(&IFileOpenDialog) -> windows_core::Result<()> + Send + 'static, then: impl FnOnce(String) + Send + 'static) {
    let owner = SETTINGS.with_borrow(|s| s.as_ref().map_or(0, |s| s.hwnd.0 as isize));
    crate::load::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows_core::Result<String> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            how(&d)?;
            d.Show(Some(HWND(owner as _)))?;
            let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as _));
            Ok(path)
        })();
        // An error here is almost always just Cancel.
        if let Ok(path) = picked {
            then(path);
        }
    });
}

/// Take a setup from a file, or save one, or with no name how it looks now.
fn setup_file(save: Option<Option<String>>) {
    let Some(name) = save else {
        return pick_file(w!("RustPaper setups"), w!("*.rustpaper"), |path| {
            cmd::send(match crate::setup::import(path.as_ref()) {
                Ok(f) => Cmd::Setup { name: f.name, look: f.look, wallpaper: f.wallpaper },
                Err(e) => Cmd::Notice(format!("RustPaper cannot use this file: {e}")),
            });
        });
    };
    let owner = SETTINGS.with_borrow(|s| s.as_ref().map_or(0, |s| s.hwnd.0 as isize));
    crate::load::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = (|| -> windows_core::Result<String> {
            let d: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("RustPaper setups"), pszSpec: w!("*.rustpaper") }])?;
            d.SetDefaultExtension(w!("rustpaper"))?;
            let title = name.as_deref().unwrap_or("My setup");
            d.SetFileName(&HSTRING::from(title.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], " ")))?;
            d.Show(Some(HWND(owner as _)))?;
            let path = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let text = path.to_string().unwrap_or_default();
            CoTaskMemFree(Some(path.0 as _));
            Ok(text)
        })();
        // An error here is almost always just Cancel.
        if let Ok(to) = picked {
            cmd::send(Cmd::Pack { name, to });
        }
    });
}

/// Take a theme from a file, or save the one in use, which is the one with this
/// id.
fn theme_file(save: Option<String>) {
    let owner = SETTINGS.with_borrow(|s| s.as_ref().map_or(0, |s| s.hwnd.0 as isize));
    crate::load::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let title = save.map(|id| theme::title(&id));
        let picked = (|| -> windows_core::Result<String> {
            let d: IFileDialog = match &title {
                Some(_) => CoCreateInstance::<_, IFileSaveDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?.cast()?,
                None => CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?.cast()?,
            };
            d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Themes"), pszSpec: w!("*.toml") }])?;
            d.SetDefaultExtension(w!("toml"))?;
            if let Some((name, _)) = &title {
                d.SetFileName(&HSTRING::from(name.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], " ")))?;
            }
            d.Show(Some(HWND(owner as _)))?;
            let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as _));
            Ok(path)
        })();
        // An error here is almost always just Cancel.
        let Ok(path) = picked else { return };
        let done = match title {
            Some((_, author)) => theme::export(path.as_ref(), &author).map(|()| "The theme is saved. Send the file to anyone with RustPaper.".to_string()),
            // Whoever takes a theme wants to see it.
            None => theme::import(path.as_ref()).map(|(id, name)| {
                cmd::send(Cmd::Change("look".into(), "colors".into(), id.into()));
                format!("Added {name}")
            }).map_err(|e| anyhow::anyhow!("RustPaper cannot use this file: {e}")),
        };
        cmd::send(Cmd::Notice(done.unwrap_or_else(|e| format!("{e:#}"))));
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
                record(false);
                remember_size(hwnd);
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
