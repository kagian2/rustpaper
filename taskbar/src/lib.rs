//! Restyles the Windows 11 taskbar from inside Explorer, for RustPaper.
//!
//! RustPaper loads this library into Explorer with a window hook ([`enter`]).
//! It then asks XAML diagnostics to report every element of the taskbar, keeps
//! the background shapes, and sets their brush, margin and corners. RustPaper
//! sends the wanted style to a small message window; when RustPaper goes away,
//! everything returns to how it was.
//!
//! This code runs in Explorer, so it never unwraps and gives up quietly.

mod bar;
mod files;
mod pane;
mod lift;
mod sizes;
mod skin;
mod xaml;

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    mem::ManuallyDrop,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::SeqCst},
};

use windows::Foundation::IPropertyValue;
use windows::Win32::{
    Foundation::*,
    System::Registry::*,
    System::{
        Com::*, DataExchange::COPYDATASTRUCT, LibraryLoader::*, Ole::{IObjectWithSite, IObjectWithSite_Impl},
    },
    Graphics::Gdi::ClientToScreen,
    UI::{Controls::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, BSTR, GUID, HRESULT, HSTRING, IInspectable, IUnknown, Interface, PCSTR, PCWSTR, Ref, implement, w};
use xaml::*;

const CLASS: GUID = GUID::from_u128(0x7d1c9a52_4f0e_4b7b_9b0e_5f2a6c1d8e24);
/// Raise the number with every change to this library: Explorer keeps the old
/// one until it restarts, and the new one works beside it.
const WINDOW: PCWSTR = w!("RustPaperTaskbar27");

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
            if m.message == RegisterWindowMessageW(w!("RustPaperTaskbarEnter27")) && !ENTERED.swap(true, SeqCst) {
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

/// The hook RustPaper sets on the threads of the desktop and of open folders
/// for as long as it shows menus of its own there.
///
/// # Safety
/// Called by Windows with the arguments of a `WH_GETMESSAGE` hook.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn desk(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == 0 && wp.0 == PM_REMOVE.0 as usize && lp.0 != 0 {
            let m = &mut *(lp.0 as *mut MSG);
            if matches!(m.message, WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP) && right(m) {
                m.message = WM_NULL;
            } else if (matches!(m.message, WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP | WM_KEYDOWN) || m.message == files::word()) && files::message(m) {
                m.message = WM_NULL;
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

/// Whether this right click is for RustPaper.
unsafe fn right(m: &MSG) -> bool {
    static OURS: AtomicBool = AtomicBool::new(false);
    unsafe {
        if m.message == WM_RBUTTONUP {
            if !OURS.swap(false, SeqCst) {
                return false;
            }
            if let Ok(w) = FindWindowW(w!("RustPaperMenu"), None) {
                let mut p = POINT { x: (m.lParam.0 & 0xffff) as i16 as i32, y: (m.lParam.0 >> 16 & 0xffff) as i16 as i32 };
                let _ = ClientToScreen(m.hwnd, &mut p);
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(w), WM_APP + 1, WPARAM(0), LPARAM((p.y as isize) << 16 | (p.x as isize & 0xffff)));
            }
            return true;
        }
        let shift = m.wParam.0 & 4 != 0;
        let ours = !shift && FindWindowW(w!("RustPaperMenu"), None).is_ok_and(|w| !GetPropW(w, w!("desk")).is_invalid()) && empty(m);
        OURS.store(ours, SeqCst);
        ours
    }
}

/// Nothing is at that place of the desktop.
unsafe fn empty(m: &MSG) -> bool {
    unsafe {
        let mut name = [0u16; 32];
        let n = GetClassNameW(m.hwnd, &mut name) as usize;
        match String::from_utf16_lossy(&name[..n]).as_str() {
            "SHELLDLL_DefView" => true,
            "SysListView32" => {
                let mut hit = LVHITTESTINFO { pt: POINT { x: (m.lParam.0 & 0xffff) as i16 as i32, y: (m.lParam.0 >> 16 & 0xffff) as i16 as i32 }, ..Default::default() };
                let i = SendMessageW(m.hwnd, LVM_HITTEST, None, Some(LPARAM(&mut hit as *mut _ as isize))).0;
                if i < 0 {
                    // As Explorer does it: nothing is chosen any more.
                    let none = LVITEMW { stateMask: LVIS_SELECTED, ..Default::default() };
                    SendMessageW(m.hwnd, LVM_SETITEMSTATE, Some(WPARAM(usize::MAX)), Some(LPARAM(&none as *const _ as isize)));
                }
                i < 0
            }
            _ => false,
        }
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
struct Factory(bool);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let site: IObjectWithSite = if self.0 { skin::Site.into() } else { Site.into() };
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
        if *class != CLASS && *class != skin::CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory(*class == skin::CLASS).into();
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
    /// `clear`, `tint`, or `gone` when RustPaper shows its own.
    mode: String,
    /// `#AARRGGBB`.
    color: String,
    margin: u32,
    radius: u32,
    /// Of the bar and the icons in it, in units of 1/96 inch.
    height: u32,
    icons: u32,
    /// Around each of them; not asked for but found.
    air: u32,
    /// A bar that hides itself moves the way RustPaper's own things do.
    quick: bool,
    /// Where RustPaper puts sharp icons.
    dir: String,
}

/// What Windows has.
const HEIGHT: u32 = 48;
const ICONS: u32 = 24;
/// Around an icon, at least and as Windows has it.
const AIR: (u32, u32) = (8, 20);

impl Style {
    /// `mode;color;margin;radius;height;icons;quick;folder`, or `off`.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(8, ';');
        let (mode, color) = (parts.next()?.to_string(), parts.next()?.to_string());
        let hex = color.strip_prefix('#')?;
        if !matches!(mode.as_str(), "clear" | "tint" | "gone") || hex.len() != 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut number = |low: u32, high: u32| parts.next()?.parse::<u32>().ok().map(|n| n.clamp(low, high));
        let (margin, radius) = (number(0, 40)?, number(0, 40)?);
        let height = number(32, 80)?;
        let (icons, quick) = (number(16, 48)?.min(height - 8), number(0, 1)? == 1);
        Some(Self { mode, color, margin, radius, height, icons, air: AIR.1, quick, dir: parts.next().unwrap_or("").into() })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// A background shape. They are hidden...
    Shape,
    /// ...and the panel around them gets the style.
    Panel,
    /// Everything on one taskbar.
    Frame,
    /// An app's button, its inside, and its icon.
    Button,
    Inside,
    Icon,
    /// All next to the clock, and one symbol of a program there.
    Side,
    Tray,
}

/// An element and what it was before.
struct Shape {
    handle: Handle,
    part: Part,
    before: HashMap<&'static str, Handle>,
    /// The file with its sharp icon, and that picture.
    shows: Option<(String, Handle)>,
    /// Explorer's own picture. Nobody else holds on to it.
    own: Option<IUnknown>,
}

/// Elements belong to the thread that made them; so does this.
#[derive(Default)]
struct State {
    window: isize,
    owner: isize,
    parents: HashMap<Handle, (Handle, bool)>,
    shapes: Vec<Shape>,
    style: Option<Style>,
    /// The icons RustPaper was last asked for.
    asked: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static NUMBERS: RefCell<HashMap<&'static str, u32>> = RefCell::default();
    static LEFT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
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
                let button = s.shapes.iter().any(|x| x.handle == element.handle && x.part == Part::Button);
                if let Some(at) = s.shapes.iter().position(|x| x.handle == element.handle) {
                    let mut shape = s.shapes.swap_remove(at);
                    // Explorer may keep it for another program.
                    if shape.shows.is_some()
                        && let Some(service) = service_()
                    {
                        undress(&service, &mut shape, &[]);
                    }
                }
                s.shapes.retain(|x| x.handle != element.handle);
                if button {
                    crowd(s.window);
                }
                return;
            }
            let kind = unsafe { text(element.kind) };
            s.parents.insert(element.handle, (relation.parent, kind == "Taskbar.TaskbarFrame"));
            let name = || unsafe { text(element.name) };
            let part = match kind.as_str() {
                "Windows.UI.Xaml.Shapes.Rectangle" if matches!(name().as_str(), "BackgroundFill" | "BackgroundStroke") => Part::Shape,
                "Taskbar.TaskbarFrame" => Part::Frame,
                "Taskbar.TaskListButton" => Part::Button,
                "Windows.UI.Xaml.Controls.Grid" if name() == "IconPanel" => Part::Inside,
                "Windows.UI.Xaml.Controls.Image" if name() == "Icon" => Part::Icon,
                "SystemTray.SystemTrayFrame" => Part::Side,
                "SystemTray.NotifyIconView" => Part::Tray,
                _ => return,
            };
            // The tray is not inside of it; the rest exists elsewhere too.
            if !matches!(part, Part::Frame | Part::Side | Part::Tray) && !in_taskbar(&s.parents, relation.parent) {
                return;
            }
            let (style, here) = (fitting(s.style.clone(), &s.shapes), s.window);
            let mut add = |handle, part| {
                let mut shape = Shape { handle, part, before: HashMap::new(), shows: None, own: None };
                dress(&mut shape, style.as_ref());
                s.shapes.push(shape);
            };
            add(element.handle, part);
            if part == Part::Button {
                crowd(here);
            }
            if part != Part::Shape {
                return;
            }
            if name() == "BackgroundFill" {
                add(relation.parent, Part::Panel);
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
    for _ in 0..24 {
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

fn get(s: &IVisualTreeService2, h: Handle, name: &'static str) -> Option<Handle> {
    let (i, mut value) = (index(s, h, name)?, 0);
    unsafe { s.GetProperty(h, i, &mut value) }.is_ok().then_some(value)
}

fn object(s: &IVisualTreeService2, h: Handle) -> Option<IUnknown> {
    let all: IXamlDiagnostics = s.cast().ok()?;
    let mut raw = std::ptr::null_mut();
    unsafe {
        all.GetIInspectableFromHandle(h, &mut raw).ok().ok()?;
        (!raw.is_null()).then(|| IUnknown::from_raw(raw))
    }
}

fn handle(s: &IVisualTreeService2, of: &IUnknown) -> Option<Handle> {
    let (all, of, mut h) = (s.cast::<IXamlDiagnostics>().ok()?, of.cast::<IInspectable>().ok()?, 0);
    unsafe { all.RegisterInstance(of.as_raw(), &mut h) }.is_ok().then_some(h).filter(|h| *h != 0)
}

fn brush(s: &IVisualTreeService2, style: &Style) -> Option<Handle> {
    let color = if style.mode == "tint" { &style.color } else { "#00000000" };
    make(s, "Windows.UI.Xaml.Media.SolidColorBrush", color)
}

/// The largest icons up to the wished size that leave room for all of them.
/// When they do not fit Explorer turns to tiny ones, whatever we say.
fn fit(wished: u32, buttons: usize, wide: u32, others: u32) -> (u32, u32) {
    let room = wide.saturating_sub(others) as usize / buttons.max(1);
    let icons = wished.min((room as u32).saturating_sub(AIR.0)).max(wished.min(ICONS));
    (icons, (room as u32).saturating_sub(icons).clamp(AIR.0, AIR.1))
}

/// What Start and the icons next to the clock take, and the search box if
/// there is one.
fn others() -> u32 {
    let (mut mode, mut size) = (0u32, 4u32);
    let at = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Search");
    let read = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, at, w!("SearchboxTaskbarMode"), RRF_RT_REG_DWORD, None, Some(&mut mode as *mut _ as _), Some(&mut size))
    };
    if read.is_ok() && mode < 2 { 380 } else { 560 }
}

fn fitting(style: Option<Style>, shapes: &[Shape]) -> Option<Style> {
    let buttons = shapes.iter().filter(|s| s.part == Part::Button).count();
    style.map(|s| {
        let (icons, air) = fit(s.icons, buttons, bar::wide(), others());
        Style { icons, air, ..s }
    })
}

/// Give an element what the style wants for it, and what it had before to all
/// else that was changed.
fn dress(shape: &mut Shape, style: Option<&Style>) -> usize {
    let Some(s) = service_() else { return 0 };
    let mut wanted: Vec<(&'static str, Option<Handle>)> = Vec::new();
    if let Some(style) = style.filter(|s| s.mode != "gone") {
        let (m, r) = (style.margin, style.radius);
        let double = |n: u32| make(&s, "Double", &n.to_string());
        let (tall, big) = (style.height != HEIGHT, style.icons != ICONS);
        // Explorer sets sizes of its own again and again. Limits win over them.
        let wide = |n| [("MinWidth", double(n)), ("MaxWidth", double(n))];
        let high = |n| [("MinHeight", double(n)), ("MaxHeight", double(n))];
        match shape.part {
            Part::Shape => wanted.push(("Opacity", double(0))),
            Part::Panel => wanted.extend([
                ("Background", brush(&s, style)),
                ("Margin", make(&s, "Windows.UI.Xaml.Thickness", &format!("{},{},{},{}", m * 2, m / 2, m * 2, m / 2))),
                ("CornerRadius", make(&s, "Windows.UI.Xaml.CornerRadius", &format!("{r},{r},{r},{r}"))),
            ]),
            Part::Frame | Part::Side if tall => wanted.extend(high(style.height)),
            // As much air around the icon as Windows leaves.
            Part::Button | Part::Inside if big => wanted.extend(wide(style.icons + style.air)),
            Part::Icon if big => wanted.extend(wide(style.icons).into_iter().chain(high(style.icons))),
            Part::Tray if style.height < HEIGHT => wanted.extend(high(style.height - 4)),
            _ => {}
        }
    }
    let mut keep: Vec<_> = wanted.iter().map(|w| w.0).collect();
    if keep.contains(&"MaxWidth") {
        // The picture stays until `pictures` has another one.
        keep.push("Source");
    }
    let done = undress(&s, shape, &keep);
    done + wanted.into_iter().filter(|(name, value)| set(&s, shape, name, *value).is_some()).count()
}

fn undress(s: &IVisualTreeService2, shape: &mut Shape, but: &[&str]) -> usize {
    let old: Vec<_> = shape.before.keys().copied().filter(|k| !but.contains(k)).collect();
    let done = old.len();
    let ours = shape.shows.as_ref().map(|s| s.1);
    for name in old {
        if name == "Source" && ours.is_some() && get(s, shape.handle, name) != ours {
            // Explorer has put another one there itself.
            shape.before.remove(name);
            (shape.shows, shape.own) = (None, None);
            continue;
        }
        let old = shape.before.remove(name).unwrap_or(0);
        if let Some(i) = index(s, shape.handle, name) {
            if name == "Source" {
                // Never leave a button empty: a sharp icon is fine in any size.
                // The old handle is only good for as long as somebody uses it.
                let old = shape.own.as_ref().and_then(|o| handle(s, o)).unwrap_or(0);
                if old != 0 {
                    note(4, unsafe { s.SetProperty(shape.handle, old, i) });
                }
                (shape.shows, shape.own) = (None, None);
                continue;
            }
            unsafe {
                if old == 0 || name.starts_with("M") && name != "Margin" || s.SetProperty(shape.handle, old, i).is_err() {
                    let _ = s.ClearProperty(shape.handle, i);
                }
            }
        }
    }
    done
}

/// The program a button is for, as Windows calls it.
fn program(s: &IVisualTreeService2, button: Handle) -> Option<String> {
    let value = get(s, button, "AutomationProperties.AutomationId")?;
    let text = object(s, value)?.cast::<IPropertyValue>().ok()?.GetString().ok()?.to_string();
    text.strip_prefix("Appid: ").map(str::to_string).filter(|t| !t.is_empty() && !t.contains('\n'))
}

/// The name RustPaper gives to the file with an icon.
fn file(id: &str, px: u32) -> String {
    let h = id.to_lowercase().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    format!("{h:016x}-{px}.png")
}

/// Explorer has only small icons and stretches them. Put sharp ones in their
/// place, and ask RustPaper for those that are not there yet.
fn pictures(shapes: &mut [Shape], style: Option<&Style>, buttons: &HashMap<Handle, Handle>) {
    let Some(style) = style.filter(|s| s.mode != "gone" && s.icons > ICONS && !s.dir.is_empty()) else { return };
    let Some(s) = service_() else { return };
    let px = style.icons * bar::dpi() / 96;
    let mut lacks = String::new();
    for shape in shapes.iter_mut().filter(|s| s.part == Part::Icon) {
        let id = buttons.get(&shape.handle).and_then(|b| program(&s, *b));
        let path = id.as_ref().map(|id| format!("{}\\{}", style.dir, file(id, px)));
        let now = get(&s, shape.handle, "Source");
        if shape.shows.as_ref().is_some_and(|o| Some(o.1) != now) {
            // Explorer has put its own there: that is the one to give back.
            shape.before.remove("Source");
            (shape.shows, shape.own) = (None, None);
        }
        if path.is_some() && shape.shows.as_ref().map(|s| &s.0) == path.as_ref() {
            continue;
        }
        match path.filter(|p| std::path::Path::new(p).exists()) {
            Some(p) => {
                let from = format!("file:///{}", p.replace('\\', "/").replace(' ', "%20"));
                let image = make(&s, "Windows.UI.Xaml.Media.Imaging.BitmapImage", &from);
                if shape.own.is_none() {
                    shape.own = now.filter(|n| *n != 0).and_then(|n| object(&s, n));
                }
                if set(&s, shape, "Source", image).is_some() {
                    shape.shows = get(&s, shape.handle, "Source").map(|n| (p, n));
                }
            }
            None => {
                // The button is for another program now.
                if shape.shows.is_some() {
                    let all: Vec<_> = shape.before.keys().copied().filter(|k| *k != "Source").collect();
                    undress(&s, shape, &all);
                }
                lacks.extend(id.map(|id| format!("{px} {id}\n")));
            }
        }
    }
    let (owner, asked) = STATE.with(|s| s.try_borrow().map_or((0, lacks.clone()), |s| (s.owner, s.asked.clone())));
    if !lacks.is_empty() && lacks != asked && owner != 0 && std::fs::write(format!("{}\\wanted.txt", style.dir), &lacks).is_ok() {
        let _ = unsafe { PostMessageW(Some(HWND(owner as _)), WM_APP + 5, WPARAM(0), LPARAM(0)) };
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                s.asked = lacks;
            }
        });
    }
}

/// The button around each icon.
fn around(shapes: &[Shape], parents: &HashMap<Handle, (Handle, bool)>) -> HashMap<Handle, Handle> {
    let button = |h: Handle| shapes.iter().any(|s| s.handle == h && s.part == Part::Button);
    let up = |mut at: Handle| {
        for _ in 0..8 {
            at = parents.get(&at)?.0;
            if button(at) {
                return Some(at);
            }
        }
        None
    };
    shapes.iter().filter(|s| s.part == Part::Icon).filter_map(|s| Some((s.handle, up(s.handle)?))).collect()
}

/// How many properties changed.
fn restyle(new: Option<Style>) -> usize {
    // Out of the state while XAML may call back into us.
    let Some((mut shapes, before, buttons)) = STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        if s.style == new {
            return None;
        }
        let before = std::mem::replace(&mut s.style, new.clone());
        s.asked.clear();
        let buttons = around(&s.shapes, &s.parents);
        Some((std::mem::take(&mut s.shapes), before, buttons))
    }) else {
        return 0;
    };
    let gone = |s: &Option<Style>| s.as_ref().is_some_and(|s| s.mode == "gone");
    if gone(&before) && !gone(&new) {
        back();
    }
    // The window first, or its inside is laid out for the old one.
    let ours = new.as_ref().filter(|s| s.mode != "gone");
    bar::shape(ours.map_or(HEIGHT, |s| s.height), ours.is_some_and(|s| s.quick));
    let fitted = fitting(new.clone(), &shapes);
    let done = shapes.iter_mut().map(|s| dress(s, fitted.as_ref())).sum();
    pictures(&mut shapes, fitted.as_ref(), &buttons);
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            let late = std::mem::replace(&mut s.shapes, shapes);
            s.shapes.extend(late);
        }
    });
    done
}

/// Explorer has laid its bar out anew, and may have given what is inside its
/// own height back. Ours goes on once that is over; a few times only, should
/// it insist.
fn again() {
    LEFT.with(|n| {
        let window = STATE.with(|s| s.try_borrow().map_or(0, |s| s.window));
        if n.get() > 0 && window != 0 {
            n.set(n.get() - 1);
            unsafe { SetTimer(Some(HWND(window as _)), 2, 120, None) };
        }
    });
}

/// There are more or fewer programs now; soon, as they often come together.
fn crowd(window: isize) {
    if window != 0 {
        unsafe { SetTimer(Some(HWND(window as _)), 2, 120, None) };
    }
}

/// Everything that has a size of ours again, or only the icons.
fn sizes(all: bool) {
    let Some((mut shapes, style, buttons)) = STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        let style = s.style.clone().filter(|s| s.mode != "gone" && (s.height != HEIGHT || s.icons != ICONS))?;
        let buttons = around(&s.shapes, &s.parents);
        Some((std::mem::take(&mut s.shapes), style, buttons))
    }) else {
        return;
    };
    let style = fitting(Some(style), &shapes);
    for s in shapes.iter_mut().filter(|s| all && !matches!(s.part, Part::Shape | Part::Panel)) {
        dress(s, style.as_ref());
    }
    pictures(&mut shapes, style.as_ref(), &buttons);
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            let late = std::mem::replace(&mut s.shapes, shapes);
            s.shapes.extend(late);
        }
    });
}

/// Show the taskbar again that RustPaper hid.
fn back() {
    unsafe {
        for h in bar::all() {
            let _ = ShowWindowAsync(h, SW_SHOWNOACTIVATE);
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
                if d.lpData.is_null() || d.cbData > 1024 {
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
                    LEFT.set(6);
                    DONE.store(restyle(style) as u64, SeqCst);
                    again();
                }
                LRESULT(0)
            }
            // How it went, for RustPaper's log.
            m if m == WM_APP + 1 => LRESULT(DONE.load(SeqCst) as isize),
            m if m == WM_APP + 2 => LRESULT(REFUSED.load(SeqCst) as isize),
            // More icons are there.
            m if m == WM_APP + 4 => {
                crowd(hwnd.0 as isize);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == 2 => {
                let _ = KillTimer(Some(hwnd), 2);
                sizes(true);
                LRESULT(0)
            }
            // RustPaper crashed or was stopped.
            WM_TIMER => {
                LEFT.set((LEFT.get() + 1).min(6));
                // Explorer gives a button to another program without a word.
                sizes(false);
                let owner = STATE.with(|s| s.try_borrow().map_or(0, |s| s.owner));
                if owner != 0 && !IsWindow(Some(HWND(owner as _))).as_bool() {
                    let _ = KillTimer(Some(hwnd), 1);
                    restyle(None);
                }
                // Monitors come and go.
                let style = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.style.clone()));
                if let Some(s) = style.filter(|s| s.mode != "gone") {
                    bar::shape(s.height, s.quick);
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
        let s = Style::parse("tint;#80102030;8;99;36;48;1").unwrap();
        assert_eq!((s.mode.as_str(), s.margin, s.radius), ("tint", 8, 40));
        // An icon always fits into its bar.
        assert_eq!((s.height, s.icons, s.quick), (36, 28, true));
        for bad in ["off", "", "tint;#fff;1;1;48;24;1", "paint;#80102030;8;8;48;24;1", "tint;#80102030;x;8;48;24;1", "tint;#8010203\u{e9};1;1;48;24;1", "tint;#80102030;8;8"] {
            assert!(Style::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn icons_have_the_names_rustpaper_gives_them() {
        assert_eq!(file("Microsoft.Windows.EXPLORER", 40), "fa15206a7cef8355-40.png");
    }

    #[test]
    fn all_icons_fit() {
        assert_eq!((fit(36, 10, 1920, 560), fit(18, 200, 1920, 560)), ((36, 20), (18, 8)));
        let (icons, air) = fit(36, 30, 1920, 560);
        assert!(icons == 36 && 30 * (icons + air) <= 1920 - 560);
        assert!(fit(48, 30, 1920, 560).0 < 48);
        assert_eq!(fit(48, 32, 1920, 380).0, 40);
    }

    #[test]
    fn only_shapes_in_the_taskbar_count() {
        let parents = HashMap::from([(1, (0, true)), (2, (1, false)), (3, (2, false)), (9, (8, false))]);
        assert!(in_taskbar(&parents, 3) && !in_taskbar(&parents, 9));
    }
}
