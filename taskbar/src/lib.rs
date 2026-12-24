//! Restyles the Windows 11 taskbar from inside Explorer, for RustPaper.
//!
//! RustPaper loads this library into Explorer with a window hook ([`enter`]).
//! It then asks XAML diagnostics to report every element of the taskbar, keeps
//! the background shapes, and sets their brush, margin and corners. RustPaper
//! sends the wanted style to a small message window; when RustPaper goes away,
//! everything returns to how it was.
//!
//! This code runs in Explorer, so it never unwraps and gives up quietly.

mod xaml;

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    mem::ManuallyDrop,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::SeqCst},
};

use windows::Win32::{
    Foundation::*,
    System::{
        Com::*, DataExchange::COPYDATASTRUCT, LibraryLoader::*, Ole::{IObjectWithSite, IObjectWithSite_Impl},
    },
    UI::WindowsAndMessaging::*,
};
use windows_core::{BOOL, BSTR, GUID, HRESULT, HSTRING, IUnknown, Interface, PCSTR, PCWSTR, Ref, implement, w};
use xaml::*;

const CLASS: GUID = GUID::from_u128(0x7d1c9a52_4f0e_4b7b_9b0e_5f2a6c1d8e10);
/// Raise the number with every change to this library: Explorer keeps the old
/// one until it restarts, and the new one works beside it.
const WINDOW: PCWSTR = w!("RustPaperTaskbar11");

/// Properties changed by the last style, and the first refusal: step and code.
static DONE: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Pass a result on, keeping the first error for RustPaper's log.
fn note(step: u64, r: HRESULT) -> bool {
    if r.is_err() {
        let _ = REFUSED.compare_exchange(0, step << 32 | r.0 as u32 as u64, SeqCst, SeqCst);
    }
    r.is_ok()
}

static ENTERED: AtomicBool = AtomicBool::new(false);
/// Kept for as long as Explorer runs.
static SERVICE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// The hook RustPaper sets on the taskbar's thread to get this library loaded.
///
/// # Safety
/// Called by Windows with the arguments of a `WH_CALLWNDPROC` hook.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn enter(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && lp.0 != 0 {
            let m = &*(lp.0 as *const CWPSTRUCT);
            if m.message == RegisterWindowMessageW(w!("RustPaperTaskbarEnter11")) && !ENTERED.swap(true, SeqCst) {
                std::thread::spawn(|| {
                    if connect().is_none() {
                        ENTERED.store(false, SeqCst);
                    }
                });
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

type Initialize = unsafe extern "system" fn(PCWSTR, u32, PCWSTR, PCWSTR, GUID, PCWSTR) -> HRESULT;

/// Have XAML diagnostics load us again, this time with a connection.
fn connect() -> Option<()> {
    unsafe {
        let mut me = HMODULE::default();
        // Never unloaded: Explorer keeps pointers to our code.
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN;
        GetModuleHandleExW(flags, PCWSTR(enter as *const u16), &mut me).ok()?;
        let mut path = [0u16; 1024];
        let n = GetModuleFileNameW(Some(me), &mut path) as usize;
        if n == 0 || n >= path.len() {
            return None;
        }
        let xaml = LoadLibraryExW(w!("Windows.UI.Xaml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let f = GetProcAddress(xaml, PCSTR(c"InitializeXamlDiagnosticsEx".as_ptr() as _))?;
        let f: Initialize = std::mem::transmute(f);
        // Other tools may hold the first names.
        for i in 1..50 {
            let name = HSTRING::from(format!("VisualDiagConnection{i}"));
            let r = f(PCWSTR(name.as_ptr()), std::process::id(), PCWSTR::null(), PCWSTR(path.as_ptr()), CLASS, PCWSTR::null());
            if r.is_ok() {
                return Some(());
            }
            if r != HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                return None;
            }
        }
        None
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let site: IObjectWithSite = Site.into();
        unsafe { site.query(iid, out).ok() }
    }

    fn LockServer(&self, _: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(class: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if class.is_null() || iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        if *class != CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory.into();
        f.query(iid, out)
    }
}

#[implement(IObjectWithSite)]
struct Site;

impl IObjectWithSite_Impl for Site_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> windows_core::Result<()> {
        let Some(site) = site.as_ref() else { return Ok(()) };
        let service: IVisualTreeService2 = site.cast()?;
        if !SERVICE.swap(service.into_raw(), SeqCst).is_null() {
            return Ok(());
        }
        // Reports arrive on the interface's own thread; asking from there
        // would wait for itself.
        std::thread::spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let callback: IVisualTreeServiceCallback2 = Watcher.into();
            if let Some(s) = service_() {
                let _ = s.AdviseVisualTreeChange(callback.into_raw());
            }
        });
        Ok(())
    }

    fn GetSite(&self, _: *const GUID, _: *mut *mut c_void) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

fn service_() -> Option<IVisualTreeService2> {
    let raw = SERVICE.load(SeqCst);
    unsafe { IVisualTreeService2::from_raw_borrowed(&raw).cloned() }
}

#[derive(Clone, Debug, PartialEq)]
struct Style {
    /// `clear`, `tint`, `blur`, or `gone` when RustPaper shows its own.
    mode: String,
    /// `#AARRGGBB`.
    color: String,
    margin: u32,
    radius: u32,
}

impl Style {
    /// `mode;color;margin;radius`, or `off`.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(';');
        let (mode, color) = (parts.next()?.to_string(), parts.next()?.to_string());
        let hex = color.strip_prefix('#')?;
        if !matches!(mode.as_str(), "clear" | "tint" | "blur" | "gone") || hex.len() != 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut number = || parts.next()?.parse::<u32>().ok().map(|n| n.min(40));
        Some(Self { mode, color, margin: number()?, radius: number()? })
    }
}

/// A background shape and what it was before.
struct Shape {
    handle: Handle,
    /// The panel around the shapes, which gets the style; the shapes are hidden.
    panel: bool,
    before: HashMap<&'static str, Handle>,
}

/// Elements belong to the thread that made them; so does this.
#[derive(Default)]
struct State {
    window: isize,
    owner: isize,
    parents: HashMap<Handle, (Handle, bool)>,
    shapes: Vec<Shape>,
    style: Option<Style>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static NUMBERS: RefCell<HashMap<&'static str, u32>> = RefCell::default();
    static NEXT: RefCell<Option<Option<Style>>> = const { RefCell::new(None) };
}

unsafe fn text(p: *const u16) -> String {
    if p.is_null() { String::new() } else { unsafe { PCWSTR(p).to_string().unwrap_or_default() } }
}

#[implement(IVisualTreeServiceCallback2)]
struct Watcher;

impl IVisualTreeServiceCallback_Impl for Watcher_Impl {
    unsafe fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, change: i32) -> HRESULT {
        // Changing something here can report again; the inner report waits
        // for nobody and is skipped.
        STATE.with(|s| {
            let Ok(mut s) = s.try_borrow_mut() else { return };
            if change != ADD {
                s.parents.remove(&element.handle);
                s.shapes.retain(|x| x.handle != element.handle);
                return;
            }
            let kind = unsafe { text(element.kind) };
            s.parents.insert(element.handle, (relation.parent, kind == "Taskbar.TaskbarFrame"));
            if kind != "Windows.UI.Xaml.Shapes.Rectangle" {
                return;
            }
            let name = unsafe { text(element.name) };
            if !matches!(name.as_str(), "BackgroundFill" | "BackgroundStroke") || !in_taskbar(&s.parents, relation.parent) {
                return;
            }
            let style = s.style.clone();
            let mut add = |handle, panel| {
                let mut shape = Shape { handle, panel, before: HashMap::new() };
                if let Some(style) = &style {
                    dress(&mut shape, style);
                }
                s.shapes.push(shape);
            };
            add(element.handle, false);
            if name == "BackgroundFill" {
                add(relation.parent, true);
            }
            if s.window == 0 {
                s.window = window();
            }
        });
        S_OK
    }
}

impl IVisualTreeServiceCallback2_Impl for Watcher_Impl {
    unsafe fn OnElementStateChanged(&self, _: Handle, _: i32, _: PCWSTR) -> HRESULT {
        S_OK
    }
}

fn in_taskbar(parents: &HashMap<Handle, (Handle, bool)>, mut at: Handle) -> bool {
    for _ in 0..12 {
        match parents.get(&at) {
            Some((_, true)) => return true,
            Some((up, _)) => at = *up,
            None => return false,
        }
    }
    false
}

fn make(s: &IVisualTreeService2, kind: &str, value: &str) -> Option<Handle> {
    let (kind, value) = (BSTR::from(kind), BSTR::from(value));
    let mut out = 0;
    // Both strings stay ours and are freed here.
    let copy = |b: &BSTR| unsafe { std::mem::transmute_copy::<BSTR, ManuallyDrop<BSTR>>(b) };
    unsafe { note(1, s.CreateInstance(copy(&kind), copy(&value), &mut out)).then_some(out) }
}

/// Find a property by its name in the list of all of an element's properties.
/// Asking for its number directly needs names Windows does not document.
fn index(s: &IVisualTreeService2, h: Handle, name: &'static str) -> Option<u32> {
    // The numbers stay the same, and no name here means two properties.
    if let Some(i) = NUMBERS.with(|n| n.borrow().get(name).copied()) {
        return Some(i);
    }
    let (mut n, mut m) = (0, 0);
    let (mut sources, mut values) = (std::ptr::null_mut(), std::ptr::null_mut());
    unsafe {
        if !note(2, s.GetPropertyValuesChain(h, &mut n, &mut sources, &mut m, &mut values)) || values.is_null() {
            return None;
        }
        // Who owns the strings is not documented, so they are not freed. This
        // happens once for each of a few properties.
        let list = std::slice::from_raw_parts(values, m as usize);
        let found = list.iter().find(|v| text(v.name) == name).map(|v| v.index);
        CoTaskMemFree(Some(values as _));
        CoTaskMemFree(Some(sources));
        match found {
            Some(i) => drop(NUMBERS.with(|n| n.borrow_mut().insert(name, i))),
            None => drop(note(5, HRESULT(i32::MIN | m as i32))),
        }
        found
    }
}

/// Set one property of a shape, remembering what it was.
fn set(s: &IVisualTreeService2, shape: &mut Shape, name: &'static str, value: Option<Handle>) -> Option<()> {
    let (value, i) = (value?, index(s, shape.handle, name)?);
    if !shape.before.contains_key(name) {
        let mut old = 0;
        // Without an old value, clearing the property brings the default back.
        if unsafe { s.GetProperty(shape.handle, i, &mut old) }.is_err() {
            old = 0;
        }
        shape.before.insert(name, old);
    }
    unsafe { note(3, s.SetProperty(shape.handle, value, i)).then_some(()) }
}

fn brush(s: &IVisualTreeService2, style: &Style) -> Option<Handle> {
    // Blur comes from the window itself, which has to show through then.
    let color = if style.mode == "tint" { &style.color } else { "#00000000" };
    make(s, "Windows.UI.Xaml.Media.SolidColorBrush", color)
}

#[repr(C)]
struct Accent {
    state: u32,
    flags: u32,
    /// Alpha, blue, green, red.
    color: u32,
    animation: u32,
}

#[repr(C)]
struct Attribute {
    kind: u32,
    data: *mut Accent,
    size: u32,
}

/// Blur what is behind the taskbar windows, or stop doing so.
fn blur(style: Option<&Style>) {
    type Set = unsafe extern "system" fn(HWND, *mut Attribute) -> BOOL;
    let argb = style.and_then(|s| u32::from_str_radix(s.color.get(1..)?, 16).ok());
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
        // Not documented, and what Windows' own acrylic menus used.
        let Some(set) = GetProcAddress(user32, PCSTR(c"SetWindowCompositionAttribute".as_ptr() as _)) else { return };
        let set: Set = std::mem::transmute(set);
        // Without any color Windows draws it black.
        let color = argb.map(|c| (c & 0xff00_ff00 | (c & 0xff) << 16 | c >> 16 & 0xff).max(0x0100_0000));
        for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut last = None;
            while let Ok(h) = FindWindowExW(None, last, class, None) {
                last = Some(h);
                let mut accent = Accent { state: if color.is_some() { 4 } else { 0 }, flags: 2, color: color.unwrap_or(0), animation: 0 };
                let mut attribute = Attribute { kind: 19, data: &mut accent, size: size_of::<Accent>() as u32 };
                let _ = set(h, &mut attribute);
                if color.is_none() {
                    // Has the taskbar set its own effects up again.
                    let _ = PostMessageW(Some(h), WM_DWMCOMPOSITIONCHANGED, WPARAM(1), LPARAM(0));
                }
            }
        }
    }
}

fn dress(shape: &mut Shape, style: &Style) -> usize {
    let Some(s) = service_() else { return 0 };
    if style.mode == "gone" {
        return undress(shape);
    }
    let panel = shape.panel;
    let mut put = |name, value| set(&s, shape, name, value).is_some() as usize;
    if !panel {
        return put("Opacity", make(&s, "Double", "0"));
    }
    let (m, r) = (style.margin, style.radius);
    put("Background", brush(&s, style))
        + put("Margin", make(&s, "Windows.UI.Xaml.Thickness", &format!("{},{},{},{}", m * 2, m / 2, m * 2, m / 2)))
        + put("CornerRadius", make(&s, "Windows.UI.Xaml.CornerRadius", &format!("{r},{r},{r},{r}")))
}

fn undress(shape: &mut Shape) -> usize {
    let Some(s) = service_() else { return 0 };
    let done = shape.before.len();
    for (name, old) in shape.before.drain() {
        if let Some(i) = index(&s, shape.handle, name) {
            unsafe {
                if old == 0 || s.SetProperty(shape.handle, old, i).is_err() {
                    let _ = s.ClearProperty(shape.handle, i);
                }
            }
        }
    }
    done
}

/// How many properties changed.
fn restyle(new: Option<Style>) -> usize {
    // Out of the state while XAML may call back into us.
    let blurs = |s: &Option<Style>| s.as_ref().is_some_and(|s| s.mode == "blur");
    let Some((mut shapes, before)) = STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        if s.style == new {
            return None;
        }
        let before = std::mem::replace(&mut s.style, new.clone());
        Some((std::mem::take(&mut s.shapes), before))
    }) else {
        return 0;
    };
    let gone = |s: &Option<Style>| s.as_ref().is_some_and(|s| s.mode == "gone");
    if gone(&before) && !gone(&new) {
        back();
    }
    if blurs(&new) || blurs(&before) {
        blur(new.as_ref().filter(|s| s.mode == "blur"));
    }
    let done = shapes.iter_mut().map(|s| match &new {
        Some(style) => dress(s, style),
        None => undress(s),
    });
    let done = done.sum();
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            let late = std::mem::replace(&mut s.shapes, shapes);
            s.shapes.extend(late);
        }
    });
    done
}

/// Show the taskbar again that RustPaper hid.
fn back() {
    unsafe {
        // RustPaper has a window of that name too; only Explorer's counts.
        let mut last = None;
        while let Ok(bar) = FindWindowExW(None, last, w!("Shell_TrayWnd"), None) {
            let mut process = 0;
            GetWindowThreadProcessId(bar, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId() {
                let _ = ShowWindowAsync(bar, SW_SHOWNOACTIVATE);
            }
            last = Some(bar);
        }
    }
}

/// Where RustPaper sends the style.
fn window() -> isize {
    unsafe {
        let Ok(me) = GetModuleHandleW(None) else { return 0 };
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: WINDOW, ..Default::default() });
        let w = CreateWindowExW(
            WINDOW_EX_STYLE(0), WINDOW, WINDOW, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(me.into()), None,
        );
        w.map_or(0, |w| w.0 as isize)
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COPYDATA if lp.0 != 0 => {
                let d = &*(lp.0 as *const COPYDATASTRUCT);
                if d.lpData.is_null() || d.cbData > 256 {
                    return LRESULT(0);
                }
                let bytes = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                let style = Style::parse(&String::from_utf8_lossy(bytes));
                STATE.with(|s| {
                    if let Ok(mut s) = s.try_borrow_mut() {
                        s.owner = wp.0 as isize;
                    }
                });
                if style.is_some() {
                    SetTimer(Some(hwnd), 1, 2000, None);
                } else {
                    let _ = KillTimer(Some(hwnd), 1);
                }
                // XAML refuses calls from inside a sent message.
                NEXT.with(|n| *n.borrow_mut() = Some(style));
                let _ = PostMessageW(Some(hwnd), WM_APP, WPARAM(0), LPARAM(0));
                LRESULT(1)
            }
            WM_APP => {
                if let Some(style) = NEXT.with(|n| n.borrow_mut().take()) {
                    REFUSED.store(0, SeqCst);
                    DONE.store(restyle(style) as u64, SeqCst);
                }
                LRESULT(0)
            }
            // How it went, for RustPaper's log.
            m if m == WM_APP + 1 => LRESULT(DONE.load(SeqCst) as isize),
            m if m == WM_APP + 2 => LRESULT(REFUSED.load(SeqCst) as isize),
            // RustPaper crashed or was stopped.
            WM_TIMER => {
                let owner = STATE.with(|s| s.try_borrow().map_or(0, |s| s.owner));
                if owner != 0 && !IsWindow(Some(HWND(owner as _))).as_bool() {
                    let _ = KillTimer(Some(hwnd), 1);
                    restyle(None);
                }
                // Windows takes the blur off now and then, and monitors come.
                let style = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.style.clone()));
                if let Some(s) = style.filter(|s| s.mode == "blur") {
                    blur(Some(&s));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_styles() {
        let s = Style::parse("blur;#80102030;8;99").unwrap();
        assert_eq!((s.mode.as_str(), s.margin, s.radius), ("blur", 8, 40));
        for bad in ["off", "", "blur;#fff;1;1", "paint;#80102030;8;8", "blur;#80102030;x;8", "tint;#8010203\u{e9};1;1"] {
            assert!(Style::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_shapes_in_the_taskbar_count() {
        let parents = HashMap::from([(1, (0, true)), (2, (1, false)), (3, (2, false)), (9, (8, false))]);
        assert!(in_taskbar(&parents, 3) && !in_taskbar(&parents, 9));
    }
}
