//! The menu of the desktop: a right click beside all icons opens ours.
//!
//! Explorer owns the desktop, so our library in it (`taskbar/`) looks at right
//! clicks before Explorer does, and hands on those that hit nothing. With Shift
//! held, on an icon, or without RustPaper, everything is as it always was.

use std::{
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::SeqCst},
    },
    time::Instant,
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct2D::ID2D1Bitmap, Dwm::DwmFlush},
    System::{Com::*, LibraryLoader::*, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{PCWSTR, s, w};

use crate::{
    board, config, deeds, files,
    float::{self, Touch},
    icons, pack, paint::{self, Layer, rect},
    platform, plugins, popup::{self, Popup, Row}, shell, start, theme, wheel,
};

/// More would not fit on a small screen.
const MOST: usize = 16;
const WIDE: f32 = 236.0;
/// Around the menu, which moves a little as it comes.
const AIR: f32 = 8.0;
/// Explorer's library tells where the click was.
const WM_CLICK: u32 = WM_APP + 1;

/// What is in it when nobody has chosen anything.
pub const FIRST: [&str; 11] = [
    "do:another", "do:wallpaper", "do:folder", "do:file", "do:paste", "do:refresh", "do:icons", "do:terminal", "do:display", "do:settings", "do:more",
];

static WISH: Mutex<Option<config::Menu>> = Mutex::new(None);
static THREAD: AtomicU32 = AtomicU32::new(0);
static CLICK: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// Where the menu was opened last, for that of Windows.
static AT: Mutex<(i32, i32)> = Mutex::new((0, 0));
static EXPLORER: AtomicBool = AtomicBool::new(false);
static LIBRARY: AtomicIsize = AtomicIsize::new(0);
static WRONG: Mutex<String> = Mutex::new(String::new());

/// The thread draws what others ask for as well.
pub fn begin() {
    static START: Once = Once::new();
    START.call_once(|| platform::keep("desktop menu", run, || {}));
    wake();
}

pub fn configure(c: &config::Menu) {
    let new = Some(c.clone());
    let changed = std::mem::replace(&mut *WISH.lock().unwrap(), new.clone()) != new;
    if c.on || c.files {
        begin();
    }
    if changed {
        wake();
    }
}

pub fn problem() -> String {
    WRONG.lock().unwrap().clone()
}

/// Icons look different now.
pub fn fresh() {
    wake();
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// The menu of Windows at the same place.
pub fn theirs() {
    let (x, y) = *AT.lock().unwrap();
    let Some(view) = view() else { return };
    unsafe {
        let list = FindWindowExW(Some(view), None, w!("SysListView32"), None).unwrap_or(view);
        let _ = SetForegroundWindow(GetAncestor(view, GA_ROOT));
        let _ = PostMessageW(Some(view), WM_CONTEXTMENU, WPARAM(list.0 as usize), LPARAM((y as isize) << 16 | (x as isize & 0xffff)));
    }
}

/// The part of the desktop that holds the icons and knows their commands.
pub fn view() -> Option<HWND> {
    for class in [w!("Progman"), w!("WorkerW")] {
        let mut last = None;
        while let Ok(h) = unsafe { FindWindowExW(None, last, class, None) } {
            if let Ok(v) = unsafe { FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), None) } {
                return Some(v);
            }
            last = Some(h);
        }
    }
    None
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

fn hook(thread: u32) -> Result<Hook> {
    unsafe {
        if LIBRARY.load(SeqCst) == 0 {
            // It stays: Explorer uses it for as long as the hook is there.
            LIBRARY.store(LoadLibraryW(&windows_core::HSTRING::from(shell::library()?.as_os_str()))?.0 as isize, SeqCst);
        }
        let library = HMODULE(LIBRARY.load(SeqCst) as _);
        let desk = GetProcAddress(library, s!("desk")).context("a damaged library")?;
        let desk: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(desk);
        Ok(Hook(SetWindowsHookExW(WH_GETMESSAGE, Some(desk), Some(library.into()), thread)?))
    }
}

/// Explorer's library looks for a window of this class.
const CLASS: PCWSTR = w!("RustPaperMenu");

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    static AGAIN: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    if msg == WM_CLICK {
        *CLICK.lock().unwrap() = Some((lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32));
        return LRESULT(0);
    }
    if msg == WM_COPYDATA {
        return LRESULT(files::sent(wp, lp) as isize);
    }
    if msg == *AGAIN {
        EXPLORER.store(true, SeqCst);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn ears() -> Result<HWND> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: CLASS, ..Default::default() });
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, CLASS, WS_POPUP, 0, 0, 0, 0, None, None, Some(me), None)?;
        let _ = ChangeWindowMessageFilterEx(h, WM_CLICK, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(h, RegisterWindowMessageW(w!("TaskbarCreated")), MSGFLT_ALLOW, None);
        Ok(h)
    }
}

struct Item {
    id: String,
    sign: char,
    name: String,
    icon: Option<ID2D1Bitmap>,
    px: Option<icons::Icon>,
}

/// Names and pictures, before anybody opens it.
fn read(c: &config::Menu) -> Vec<Item> {
    let ids: Vec<String> = if c.items.is_empty() { FIRST.map(String::from).to_vec() } else { c.items.iter().take(MOST).cloned().collect() };
    let all = if ids.iter().any(|i| deeds::find(i).is_none()) { icons::programs().unwrap_or_default() } else { Vec::new() };
    let item = |id: String| match deeds::find(&id) {
        Some(d) => Item { sign: deeds::sign(d), name: d.name.into(), icon: None, px: None, id },
        None if id.starts_with(plugins::MARK) => {
            let name = plugins::actions().into_iter().find(|a| a.0 == id).map_or("Gone".into(), |a| a.1);
            Item { sign: '\u{E74C}', name, icon: None, px: None, id }
        }
        None if id.starts_with(board::MARK) => Item { sign: '\u{E767}', name: id[board::MARK.len()..].into(), icon: None, px: None, id },
        None => Item { sign: '\0', name: wheel::name(&id, &all), icon: None, px: icons::load(&id, 40).ok(), id },
    };
    ids.into_iter().filter(|i| !i.starts_with(deeds::MARK) || deeds::find(i).is_some()).map(item).collect()
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
    }
    let hwnd = float::window(w!("RustPaper menu"), false)?;
    let mut on: Option<(HWND, Option<Hook>)> = None;
    let mut folders: Option<files::Folders<Hook>> = None;
    let mut sheets = Vec::new();
    let mut items = Vec::new();
    let mut known = None;
    loop {
        float::touches();
        let wish = WISH.lock().unwrap().clone().unwrap_or_default();
        let now = Some((wish.clone(), pack::turn()));
        if known != now {
            items = if wish.on { read(&wish) } else { Vec::new() };
            known = now;
        }
        let any = wish.on || wish.files;
        if !any {
            folders = None;
            if let Some((ears, hook)) = on.take() {
                drop(hook);
                let _ = unsafe { DestroyWindow(ears) };
            }
        } else if on.is_none() || EXPLORER.swap(false, SeqCst) {
            let ears = match on.take() {
                Some((e, _)) => e,
                None => ears()?,
            };
            let desk = || {
                let view = view().context("there is no desktop")?;
                hook(unsafe { GetWindowThreadProcessId(view, None) })
            };
            let hook = desk();
            folders = None;
            *WRONG.lock().unwrap() = hook.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default();
            if let Err(e) = &hook {
                log::warn!("desktop menu: {e:#}");
            }
            on = Some((ears, hook.ok()));
        }
        if let Some((ears, _)) = &on {
            // Our library in Explorer looks for these.
            for (name, set) in [(w!("desk"), wish.on), (w!("files"), wish.files)] {
                unsafe {
                    if set {
                        let _ = SetPropW(*ears, name, Some(HANDLE(1 as _)));
                    } else {
                        let _ = RemovePropW(*ears, name);
                    }
                }
            }
            if !wish.files {
                folders = None;
            } else {
                if folders.is_none() {
                    files::warm()?;
                }
                folders.get_or_insert_with(files::Folders::new).follow(hook);
            }
        }
        if files::asked(&mut sheets)? {
            continue;
        }
        if files::waiting() {
            if let Err(e) = files::session(&mut sheets, || !WISH.lock().unwrap().as_ref().is_some_and(|w| w.files)) {
                log::warn!("menu of files: {e:#}");
            }
            continue;
        }
        let click = CLICK.lock().unwrap().take();
        if let Some(at) = click {
            if let Some(id) = session(hwnd, at, &mut items)? {
                log::debug!("desktop menu: {id}");
                wheel::choose(&id);
            }
            continue;
        }
        platform::rest(u32::MAX);
    }
}

fn session(hwnd: HWND, at: (i32, i32), items: &mut [Item]) -> Result<Option<String>> {
    let began = Instant::now();
    *AT.lock().unwrap() = at;
    let (m, k) = float::monitor(at);
    let (w, h) = (((WIDE + 2.0 * AIR) * k).ceil() as i32, ((popup::tall(items.len()) + 2.0 * AIR) * k).ceil() as i32);
    let air = (AIR * k) as i32;
    // To the left or upwards where there is no room, like any menu.
    let x = if at.0 - air + w > m.r { at.0 + air - w } else { at.0 - air };
    let y = if at.1 - air + h > m.b { at.1 + air - h } else { at.1 - air };
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), x.max(m.l), y.max(m.t), w, h, SWP_NOACTIVATE)? };
    let layer = Layer::new(paint::device()?, hwnd, (w as u32, h as u32), k)?;
    let c = &layer.canvas;
    for i in items.iter_mut() {
        i.icon = i.px.as_ref().and_then(|p| c.bitmap(&p.px, p.w, p.h).ok());
        // The microphone's sign changes, for one.
        i.sign = deeds::find(&i.id).map_or(i.sign, deeds::sign);
    }
    let mut menu = Popup::none();
    let rows = items.iter().enumerate().map(|(i, it)| Row { what: i, icon: it.sign, text: it.name.clone() }).collect();
    menu.show(None, rows, WIDE, (AIR, AIR), rect(AIR, AIR, WIDE, h as f32 / k - 2.0 * AIR));
    layer.pose(1.0, 0.0, 1.0)?;
    let skin = theme::skin(start::SHEET);
    let (mut over, mut chosen, mut last, mut first) = (None, None, Instant::now(), true);
    // The click that opened it is over already.
    let mut free = false;
    loop {
        for t in float::touches() {
            match t {
                Touch::Move(x, y) | Touch::Down(x, y) => over = menu.at(x as f32 / k, y as f32 / k),
                Touch::Up(x, y) if menu.open => {
                    if let Some(i) = menu.at(x as f32 / k, y as f32 / k) {
                        chosen = Some(menu.rows[i].what);
                        menu.close();
                    }
                }
                Touch::Leave => over = None,
                _ => {}
            }
        }
        let down = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].into_iter().any(float::held);
        let (cx, cy) = platform::cursor().unwrap_or_default();
        let outside = !popup::inside(menu.place, (cx - x.max(m.l)) as f32 / k, (cy - y.max(m.t)) as f32 / k);
        let off = !WISH.lock().unwrap().as_ref().is_some_and(|w| w.on);
        let another = CLICK.lock().unwrap().is_some();
        if menu.open && (float::held(VK_ESCAPE) || down && free && outside || another || off || crate::ui::away()) {
            menu.close();
        }
        free |= !down;
        let now = Instant::now();
        menu.seen.step(now.duration_since(std::mem::replace(&mut last, now)).as_secs_f32().min(0.03));
        if !menu.open && (menu.seen.at < 0.04 || another) {
            float::show(hwnd, false);
            return Ok(chosen.map(|i| items[i].id.clone()));
        }
        let pressed = float::held(VK_LBUTTON);
        c.frame(|| {
            menu.draw(c, &skin, over, pressed, |_, _| Ok(()))?;
            c.veil((menu.seen.at * 1.8).min(1.0), (1.0 - menu.seen.at) * 6.0, || {
                for (i, it) in items.iter().enumerate() {
                    if let Some(b) = &it.icon {
                        let r = menu.row(i);
                        c.show(b, rect(r.left + 10.0, r.top + 8.0, 20.0, 20.0), 1.0);
                    }
                }
                Ok(())
            })
        })?;
        if std::mem::take(&mut first) {
            float::show(hwnd, true);
            log::debug!("desktop menu after {:?}", began.elapsed());
        }
        if menu.seen.still() {
            platform::rest(15);
            last = Instant::now();
        } else {
            let _ = unsafe { DwmFlush() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_in_it_exists() {
        assert!(FIRST.iter().all(|f| deeds::find(f).is_some()));
        let c = config::Menu { on: true, files: false, items: vec!["do:nonsense".into(), "do:lock".into(), "https://github.com/x".into()] };
        let names: Vec<_> = read(&c).into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["Lock", "github.com"]);
    }

    /// A right click on nothing, sent to the real desktop: our menu opens
    /// there. Without RustPaper running.
    #[test]
    #[ignore]
    fn opens_on_the_desktop() {
        theme::wear();
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        configure(&config::Menu { on: true, ..Default::default() });
        std::thread::sleep(std::time::Duration::from_millis(700));
        println!("problem: {:?}", problem());
        let ours = || unsafe { FindWindowW(w!("RustPaperFloat"), w!("RustPaper menu")) }.ok().filter(|h| unsafe { IsWindowVisible(*h) }.as_bool());
        let list = unsafe { FindWindowExW(Some(view().unwrap()), None, w!("SysListView32"), None).unwrap() };
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(list, &mut r) };
        // On the second monitor, at its right edge, where no icons are.
        let m = platform::monitors().into_iter().find(|m| !m.primary).unwrap().rect;
        let (x, y) = (m.r - 700, m.b - 700);
        let at = LPARAM(((y - r.top) as isize) << 16 | (x - r.left) as isize & 0xffff);
        unsafe {
            let _ = PostMessageW(Some(list), WM_RBUTTONDOWN, WPARAM(2), at);
            let _ = PostMessageW(Some(list), WM_RBUTTONUP, WPARAM(0), at);
        }
        std::thread::sleep(std::time::Duration::from_millis(600));
        let there = ours();
        if let Some(h) = there {
            let mut r = RECT::default();
            let _ = unsafe { GetWindowRect(h, &mut r) };
            let mut px = crate::snip::copy(r.into()).unwrap();
            px.chunks_exact_mut(4).for_each(|p| (p.swap(0, 2), p[3] = 255).1);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            image::RgbaImage::from_raw((r.right - r.left) as u32, (r.bottom - r.top) as u32, px).unwrap().save(dir.join("menu-live.png")).unwrap();
        }
        configure(&config::Menu::default());
        std::thread::sleep(std::time::Duration::from_millis(400));
        println!("there {there:?}");
        assert!(there.is_some() && unsafe { FindWindowW(CLASS, None) }.is_err());
    }
}
