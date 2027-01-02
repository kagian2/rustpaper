//! The menu of files and folders. Explorer makes it here as it always does,
//! with everything programs add to it; RustPaper only draws it and says what
//! was chosen.

use std::{cell::RefCell, sync::OnceLock};

use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::*, Ole::IObjectWithSite},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::{IUnknown, Interface, PCSTR, PCWSTR, PSTR, w};

/// A window of the shell hands out its browser for this message.
const GET_BROWSER: u32 = WM_USER + 7;
const FIRST: u32 = 1;
const LAST: u32 = 0x7fff;
/// More would be a damaged menu.
const MOST: i32 = 200;

struct Open {
    menu: IContextMenu,
    all: HMENU,
    /// Menus in it that were told about, and their place in the one above.
    subs: Vec<(HMENU, u32)>,
    window: HWND,
    at: POINT,
    token: u32,
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.all) };
    }
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// Where the right button went down, on which window.
    static DOWN: RefCell<Option<(isize, POINT)>> = const { RefCell::new(None) };
}

/// What RustPaper says to a window of Explorer, and the window to itself.
pub fn word() -> u32 {
    static WORD: OnceLock<u32> = OnceLock::new();
    *WORD.get_or_init(|| unsafe { RegisterWindowMessageW(w!("RustPaperFiles")) })
}

fn class(h: HWND) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n])
}

/// The window of RustPaper that draws, if it wants this menu.
fn drawer() -> Option<HWND> {
    let mut last = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, last, w!("RustPaperMenu"), None) {
            if !GetPropW(h, w!("files")).is_invalid() {
                return Some(h);
            }
            last = Some(h);
        }
    }
    None
}

/// The list of files this is in, if it is one.
fn list(h: HWND) -> Option<HWND> {
    if !matches!(class(h).as_str(), "DirectUIHWND" | "SysListView32" | "SHELLDLL_DefView") {
        return None;
    }
    let mut at = h;
    for _ in 0..4 {
        if class(at) == "SHELLDLL_DefView" {
            return Some(at);
        }
        at = unsafe { GetParent(at) }.ok()?;
    }
    None
}

fn point(m: &MSG) -> POINT {
    let mut p = POINT { x: (m.lParam.0 & 0xffff) as i16 as i32, y: (m.lParam.0 >> 16 & 0xffff) as i16 as i32 };
    let _ = unsafe { ClientToScreen(m.hwnd, &mut p) };
    p
}

/// Whether RustPaper shows a menu of files now.
fn shown() -> bool {
    let mut last = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, last, w!("RustPaperFloat"), w!("RustPaper file menu")) {
            if IsWindowVisible(h).as_bool() {
                return true;
            }
            last = Some(h);
        }
    }
    false
}

/// A right click, a key, or word from RustPaper. True if nobody else shall get it.
pub fn message(m: &MSG) -> bool {
    match m.message {
        // The keys of an open menu are not for the files behind it: Enter would
        // open them. RustPaper sees them by itself.
        WM_KEYDOWN => matches!(m.wParam.0, 0x0d | 0x1b | 0x25..=0x28) && shown(),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            // Explorer selects what is there. With Shift its own menu comes.
            let ours = m.wParam.0 & 4 == 0 && list(m.hwnd).is_some() && drawer().is_some();
            DOWN.set(ours.then(|| (m.hwnd.0 as isize, point(m))));
            false
        }
        WM_RBUTTONUP => {
            let Some((h, from)) = DOWN.take() else { return false };
            let to = point(m);
            let (x, y) = unsafe { (GetSystemMetrics(SM_CXDRAG).max(4), GetSystemMetrics(SM_CYDRAG).max(4)) };
            // Pulled with the right button: that is something else.
            if h != m.hwnd.0 as isize || (to.x - from.x).abs() > x || (to.y - from.y).abs() > y {
                return false;
            }
            let _ = unsafe { PostMessageW(Some(m.hwnd), word(), WPARAM(1), LPARAM((to.y as isize) << 16 | (to.x as isize & 0xffff))) };
            true
        }
        w if w == word() => {
            let token = (m.wParam.0 >> 8) as u32;
            match m.wParam.0 & 0xff {
                1 => {
                    let at = POINT { x: m.lParam.0 as i16 as i32, y: (m.lParam.0 >> 16) as i16 as i32 };
                    if open(m.hwnd, at).is_none() {
                        // Then as if we were not there.
                        let _ = unsafe { PostMessageW(Some(m.hwnd), WM_CONTEXTMENU, WPARAM(m.hwnd.0 as usize), m.lParam) };
                    }
                }
                2 => {
                    let one = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.take_if(|o| o.token == token)));
                    if let Some(o) = one {
                        choose(&o, m.lParam.0 as u32);
                    }
                }
                3 => drop(more(token, m.lParam.0 as usize)),
                _ => drop(OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.take_if(|o| o.token == token)))),
            }
            true
        }
        _ => false,
    }
}

fn view(h: HWND) -> Option<IShellView> {
    unsafe {
        let list = list(h)?;
        let mut at = list;
        for _ in 0..8 {
            at = GetParent(at).ok()?;
            if !matches!(class(at).as_str(), "ShellTabWindowClass" | "CabinetWClass" | "Progman" | "WorkerW") {
                continue;
            }
            let raw = SendMessageW(at, GET_BROWSER, None, None).0 as *mut std::ffi::c_void;
            // It is lent, not given.
            let Some(browser) = IShellBrowser::from_raw_borrowed(&raw) else { continue };
            let view = browser.QueryActiveShellView().ok()?;
            // Another tab may be the active one.
            return (view.GetWindow().ok()? == list).then_some(view);
        }
        None
    }
}

fn open(h: HWND, at: POINT) -> Option<()> {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    unsafe {
        // What we hold here must not outlive this library.
        let mut me = HMODULE::default();
        let _ = GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, PCWSTR(open as *const () as _), &mut me);
        let to = drawer()?;
        let view = view(h)?;
        let some = view.cast::<IFolderView>().ok()?.ItemCount(SVGIO_SELECTION).unwrap_or(0) > 0;
        let menu: IContextMenu = view.GetItemObject(if some { SVGIO_SELECTION } else { SVGIO_BACKGROUND }).ok()?;
        if let Ok(s) = menu.cast::<IObjectWithSite>() {
            let _ = s.SetSite(&view.cast::<IUnknown>().ok()?);
        }
        let all = CreatePopupMenu().ok()?;
        let mut o = Open { menu, all, subs: Vec::new(), window: h, at, token: COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0xff_ffff };
        let how = CMF_EXPLORE | if some { CMF_CANRENAME | CMF_ITEMMENU } else { CMF_NORMAL };
        if o.menu.QueryContextMenu(all, 0, FIRST, LAST, how).is_err() {
            return None;
        }
        begin(&o, all, 0);
        let bytes = write(&mut o, all);
        let sent = send(to, &o, 0, &bytes);
        OPEN.with(|k| if let Ok(mut k) = k.try_borrow_mut() { *k = Some(o) });
        sent
    }
}

/// Have a menu filled that programs fill when it opens.
fn begin(o: &Open, menu: HMENU, place: u32) {
    unsafe {
        let (w, l) = (WPARAM(menu.0 as usize), LPARAM(place as isize));
        if let Ok(m) = o.menu.cast::<IContextMenu3>() {
            let _ = m.HandleMenuMsg2(WM_INITMENUPOPUP, w, l, None);
        } else if let Ok(m) = o.menu.cast::<IContextMenu2>() {
            let _ = m.HandleMenuMsg(WM_INITMENUPOPUP, w, l);
        }
    }
}

fn more(token: u32, which: usize) -> Option<()> {
    let mut o = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.take_if(|o| o.token == token)))?;
    let sent = (|| {
        let (menu, place) = *o.subs.get(which.checked_sub(1)?)?;
        begin(&o, menu, place);
        let bytes = write(&mut o, menu);
        send(drawer()?, &o, which, &bytes)
    })();
    OPEN.with(|k| if let Ok(mut k) = k.try_borrow_mut() { *k = Some(o) });
    sent
}

fn send(to: HWND, o: &Open, which: usize, bytes: &[u8]) -> Option<()> {
    let mut all = Vec::with_capacity(bytes.len() + 24);
    for v in [o.token, which as u32, o.at.x as u32, o.at.y as u32] {
        all.extend(v.to_le_bytes());
    }
    all.extend(bytes);
    let d = COPYDATASTRUCT { dwData: 0x5250_4631, cbData: all.len() as u32, lpData: all.as_ptr() as _ };
    let mut answer = 0;
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        SendMessageTimeoutW(to, WM_COPYDATA, WPARAM(o.window.0 as usize), LPARAM(&d as *const _ as isize), SMTO_ABORTIFHUNG, 1000, Some(&mut answer));
    }
    (answer == 1).then_some(())
}

fn verb(o: &Open, id: u32) -> String {
    let mut text = [0u16; 128];
    let ok = (FIRST..=LAST).contains(&id) && unsafe { o.menu.GetCommandString((id - FIRST) as usize, GCS_VERBW, None, PSTR(text.as_mut_ptr() as _), 127) }.is_ok();
    let n = text.iter().position(|c| *c == 0).unwrap_or(0);
    if ok { String::from_utf16_lossy(&text[..n]) } else { String::new() }
}

/// Every entry: id, kind, menu below it, width and height of its picture, then
/// name and verb with their length, then the picture.
fn write(o: &mut Open, menu: HMENU) -> Vec<u8> {
    let mut out = Vec::new();
    unsafe {
        for i in 0..GetMenuItemCount(Some(menu)).clamp(0, MOST) {
            let mut text = [0u16; 260];
            let mut m = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP,
                dwTypeData: windows_core::PWSTR(text.as_mut_ptr()),
                cch: 259,
                ..Default::default()
            };
            if GetMenuItemInfoW(menu, i as u32, true, &mut m).is_err() {
                continue;
            }
            let line = m.fType.contains(MFT_SEPARATOR);
            let name = String::from_utf16_lossy(&text[..(m.cch as usize).min(259)]);
            if !line && name.is_empty() {
                continue;
            }
            let sub = if m.hSubMenu.is_invalid() {
                0
            } else {
                o.subs.push((m.hSubMenu, i as u32));
                o.subs.len() as u32
            };
            let verb = if line || sub != 0 { String::new() } else { verb(o, m.wID) };
            let kind = line as u32
                | (m.fState.0 & (MFS_DISABLED.0 | MFS_GRAYED.0) != 0) as u32 * 2
                | m.fState.contains(MFS_CHECKED) as u32 * 4
                | m.fState.contains(MFS_DEFAULT) as u32 * 8;
            let picture = picture(m.hbmpItem);
            let (w, h) = picture.as_ref().map_or((0, 0), |p| (p.0, p.1));
            for v in [m.wID, kind, sub, w, h] {
                out.extend(v.to_le_bytes());
            }
            for t in [name, verb] {
                out.extend((t.len() as u32).to_le_bytes());
                out.extend(t.as_bytes());
            }
            out.extend(picture.map(|p| p.2).unwrap_or_default());
        }
    }
    out
}

fn picture(b: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // The first few numbers stand for signs of Windows.
    if (b.0 as isize) < 32 {
        return None;
    }
    unsafe {
        let mut i = BITMAP::default();
        if GetObjectW(b.into(), size_of::<BITMAP>() as i32, Some(&mut i as *mut _ as _)) == 0 || !(8..=64).contains(&i.bmWidth) || !(8..=64).contains(&i.bmHeight) {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: i.bmWidth, biHeight: -i.bmHeight, biPlanes: 1, biBitCount: 32, ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (i.bmWidth * i.bmHeight * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, b, 0, i.bmHeight as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 {
            return None;
        }
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        Some((i.bmWidth as u32, i.bmHeight as u32, px))
    }
}

fn choose(o: &Open, id: u32) {
    if !(FIRST..=LAST).contains(&id) {
        return;
    }
    unsafe {
        if verb(o, id) == "rename" {
            // The list does that itself.
            use windows::Win32::UI::Input::KeyboardAndMouse::VK_F2;
            let _ = PostMessageW(Some(o.window), WM_KEYDOWN, WPARAM(VK_F2.0 as usize), LPARAM(0x003c_0001));
            let _ = PostMessageW(Some(o.window), WM_KEYUP, WPARAM(VK_F2.0 as usize), LPARAM(0xc03c_0001u32 as i32 as isize));
            return;
        }
        let n = (id - FIRST) as usize;
        let i = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: 0x4000 | 0x2000_0000,
            hwnd: GetAncestor(o.window, GA_ROOT),
            lpVerb: PCSTR(n as _),
            lpVerbW: PCWSTR(n as _),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: o.at,
            ..Default::default()
        };
        let _ = o.menu.InvokeCommand(&i as *const _ as *const CMINVOKECOMMANDINFO);
    }
}
