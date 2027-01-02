//! Gives a program of Windows another look from inside: Explorer's folders,
//! Settings, Notepad, Calculator and Task Manager.
//!
//! All of them are drawn by XAML. Its diagnostics load this library there. The
//! colors the program's own design is made of are replaced in one place, so
//! every state of every button follows, and a few elements get another shape.
//! Nothing of this stays once RustPaper is gone.
//!
//! What to do comes as text, one thing in each line:
//! `owner 123`, `lift 48`, `colors <ResourceDictionary …>`, `pane #191919 #1e1e2e` and
//! `set Grid#Name > Border | CornerRadius=8 | Background=#ff101010`.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::SeqCst},
    },
};

use windows::Win32::{
    Foundation::*,
    System::{Com::*, DataExchange::COPYDATASTRUCT, LibraryLoader::*, Ole::{IObjectWithSite, IObjectWithSite_Impl}, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};
use windows_core::{BSTR, GUID, HRESULT, HSTRING, IInspectable, IUnknown, Interface, PCWSTR, Ref, implement, w};

use crate::{text, xaml::*};

pub const CLASS: GUID = GUID::from_u128(0x2f6a1be4_93c7_4d55_8a10_c4e9b27d0a31);
/// Raise the number with every change here: a program keeps the library it has.
const WINDOW: PCWSTR = w!("RustPaperSkin3");

static SERVICE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Folders of Explorer and Notepad have the newer XAML.
static NEWER: AtomicBool = AtomicBool::new(false);
static WANTED: Mutex<String> = Mutex::new(String::new());
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn note(step: u64, r: HRESULT) -> bool {
    if r.is_err() {
        let _ = REFUSED.compare_exchange(0, step << 32 | r.0 as u32 as u64, SeqCst, SeqCst);
    }
    r.is_ok()
}

fn service() -> Option<IVisualTreeService2> {
    let raw = SERVICE.load(SeqCst);
    unsafe { IVisualTreeService2::from_raw_borrowed(&raw).cloned() }
}

#[implement(IObjectWithSite)]
pub struct Site;

impl IObjectWithSite_Impl for Site_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> windows_core::Result<()> {
        let Some(site) = site.as_ref() else { return Ok(()) };
        let service_: IVisualTreeService2 = site.cast()?;
        unsafe {
            // Never unloaded: the program keeps pointers to our code.
            let (mut me, flags) = (HMODULE::default(), GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN);
            let _ = GetModuleHandleExW(flags, PCWSTR(proc as *const u16), &mut me);
        }
        if !SERVICE.swap(service_.into_raw(), SeqCst).is_null() {
            return Ok(());
        }
        std::thread::spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let callback: IVisualTreeServiceCallback2 = Watcher.into();
            if let Some(s) = service() {
                let _ = s.AdviseVisualTreeChange(callback.into_raw());
            }
        });
        Ok(())
    }

    fn GetSite(&self, _: *const GUID, _: *mut *mut c_void) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}

/// `Grid#Name`, or `*` for any.
#[derive(Clone, Debug, PartialEq)]
struct One {
    kind: String,
    name: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Rule {
    /// From the element outwards.
    path: Vec<One>,
    sets: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Skin {
    owner: isize,
    colors: String,
    rules: Vec<Rule>,
    /// Colors of Explorer's list: what is there, and what it becomes.
    pane: Option<(u32, u32)>,
    /// The same for the page of Notepad.
    page: Option<(u32, u32)>,
    /// How much lower the top of a folder window is.
    lift: u32,
}

impl Skin {
    fn parse(text: &str) -> Self {
        let mut skin = Self::default();
        for line in text.lines() {
            let Some((what, rest)) = line.split_once(' ') else { continue };
            match what {
                "lift" => skin.lift = rest.trim().parse().unwrap_or(0).min(60),
                "owner" => skin.owner = rest.trim().parse().unwrap_or(0),
                "pane" | "page" => {
                    let mut c = rest.split(' ').map(|c| u32::from_str_radix(c.trim_start_matches('#'), 16).ok().map(|c| c | 1 << 24));
                    let both = c.next().flatten().zip(c.next().flatten());
                    *(if what == "pane" { &mut skin.pane } else { &mut skin.page }) = both;
                }
                "colors" => skin.colors = rest.into(),
                "set" => {
                    let mut parts = rest.split(" | ");
                    let path = parts.next().unwrap_or("").split(" > ").map(|p| {
                        let (kind, name) = p.trim().split_once('#').unwrap_or((p.trim(), ""));
                        One { kind: kind.into(), name: name.into() }
                    });
                    let mut path: Vec<_> = path.collect();
                    path.reverse();
                    let sets = parts.filter_map(|p| p.split_once('=')).map(|(a, b)| (a.trim().to_string(), b.trim().to_string())).collect();
                    skin.rules.push(Rule { path, sets });
                }
                _ => {}
            }
        }
        skin
    }
}

struct Element {
    parent: Handle,
    /// Without its namespace.
    kind: String,
    name: String,
}

fn fits(rule: &Rule, all: &HashMap<Handle, Element>, mut at: Handle) -> bool {
    for (i, one) in rule.path.iter().enumerate() {
        let Some(e) = all.get(&at) else { return false };
        if one.kind != "*" && one.kind != e.kind || !one.name.is_empty() && one.name != e.name {
            return false;
        }
        if i + 1 < rule.path.len() {
            at = e.parent;
        }
    }
    true
}

/// Elements belong to the thread that made them; so does this.
#[derive(Default)]
struct State {
    window: isize,
    all: HashMap<Handle, Element>,
    skin: Skin,
    /// What elements had before.
    before: HashMap<Handle, Vec<(String, Handle)>>,
    /// Our colors, while they are in.
    colors: Option<IUnknown>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static NUMBERS: RefCell<HashMap<(String, String), u32>> = RefCell::default();
    static VALUES: RefCell<HashMap<(String, String), IUnknown>> = RefCell::default();
}

#[implement(IVisualTreeServiceCallback2)]
struct Watcher;

impl IVisualTreeServiceCallback_Impl for Watcher_Impl {
    unsafe fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, change: i32) -> HRESULT {
        let mut first = false;
        let jobs = STATE.with(|s| {
            let Ok(mut s) = s.try_borrow_mut() else { return Vec::new() };
            if change != ADD {
                s.all.remove(&element.handle);
                s.before.remove(&element.handle);
                return Vec::new();
            }
            let (kind, name) = unsafe { (text(element.kind), text(element.name)) };
            let kind = kind.rsplit('.').next().unwrap_or("").to_string();
            s.all.insert(element.handle, Element { parent: relation.parent, kind, name });
            if (s.skin.page.is_some() || s.skin.lift != 0) && s.window != 0 {
                unsafe { SetTimer(Some(HWND(s.window as _)), 2, 60, None) };
            }
            if s.window == 0 {
                s.window = window();
                s.skin = WANTED.lock().map(|w| Skin::parse(&w)).unwrap_or_default();
                first = true;
            }
            wants(&s, element.handle)
        });
        // Out of the state: XAML may call back into us.
        if first {
            STATE.with(|s| {
                let w = s.try_borrow().map_or(0, |s| s.window);
                unsafe {
                    let _ = PostMessageW(Some(HWND(w as _)), WM_APP, WPARAM(1), LPARAM(0));
                    SetTimer(Some(HWND(w as _)), 1, 2000, None);
                }
            });
        }
        dress(element.handle, jobs);
        S_OK
    }
}

impl IVisualTreeServiceCallback2_Impl for Watcher_Impl {
    unsafe fn OnElementStateChanged(&self, _: Handle, _: i32, _: PCWSTR) -> HRESULT {
        S_OK
    }
}

fn wants(s: &State, h: Handle) -> Vec<(String, String)> {
    s.skin.rules.iter().filter(|r| fits(r, &s.all, h)).flat_map(|r| r.sets.iter().cloned()).collect()
}

/// The number of a property. They differ between kinds of elements.
fn index(s: &IVisualTreeService2, h: Handle, kind: &str, name: &str) -> Option<u32> {
    let key = (kind.to_string(), name.to_string());
    if let Some(i) = NUMBERS.with(|n| n.borrow().get(&key).copied()) {
        return Some(i);
    }
    let (mut n, mut m) = (0, 0);
    let (mut sources, mut values) = (std::ptr::null_mut(), std::ptr::null_mut());
    unsafe {
        if s.GetPropertyValuesChain(h, &mut n, &mut sources, &mut m, &mut values).is_err() || values.is_null() {
            return None;
        }
        let list = std::slice::from_raw_parts(values, m as usize);
        let found = list.iter().find(|v| text(v.name) == name).map(|v| v.index);
        CoTaskMemFree(Some(values as _));
        CoTaskMemFree(Some(sources));
        found.inspect(|i| {
            NUMBERS.with(|n| n.borrow_mut().insert(key, *i));
        })
    }
}

/// The type XAML has to read a plain value as.
fn kind_of(property: &str) -> &'static str {
    match property {
        "Background" | "Foreground" | "BorderBrush" | "Fill" | "Stroke" => "Media.SolidColorBrush",
        "Margin" | "Padding" | "BorderThickness" => "Thickness",
        "CornerRadius" => "CornerRadius",
        "Visibility" => "Visibility",
        "RequestedTheme" => "ElementTheme",
        "FontFamily" => "Media.FontFamily",
        "HorizontalAlignment" => "HorizontalAlignment",
        "VerticalAlignment" => "VerticalAlignment",
        _ => "Double",
    }
}

fn space() -> &'static str {
    if NEWER.load(SeqCst) { "Microsoft" } else { "Windows" }
}

fn value(s: &IVisualTreeService2, property: &str, value: &str) -> Option<Handle> {
    if value.starts_with('<') {
        let key = (property.to_string(), value.to_string());
        let object = VALUES.with(|v| v.borrow().get(&key).cloned()).or_else(|| {
            let o = read(value)?;
            VALUES.with(|v| v.borrow_mut().insert(key, o.clone()));
            Some(o)
        })?;
        let (all, of, mut h) = (s.cast::<IXamlDiagnostics>().ok()?, object.cast::<IInspectable>().ok()?, 0);
        return unsafe { note(6, all.RegisterInstance(of.as_raw(), &mut h)) }.then_some(h).filter(|h| *h != 0);
    }
    let kind = kind_of(property);
    let kind = if kind == "Double" { "Double".to_string() } else { format!("{}.UI.Xaml.{kind}", space()) };
    let (kind, value, mut out) = (BSTR::from(kind), BSTR::from(value), 0);
    let copy = |b: &BSTR| unsafe { std::mem::transmute_copy::<BSTR, std::mem::ManuallyDrop<BSTR>>(b) };
    unsafe { note(1, s.CreateInstance(copy(&kind), copy(&value), &mut out)).then_some(out) }
}

fn dress(h: Handle, jobs: Vec<(String, String)>) {
    let Some(s) = (!jobs.is_empty()).then(service).flatten() else { return };
    let Some(kind) = STATE.with(|s| s.try_borrow().ok()?.all.get(&h).map(|e| e.kind.clone())) else { return };
    for (name, text) in jobs {
        let Some(i) = index(&s, h, &kind, &name) else {
            note(5, E_NOINTERFACE);
            continue;
        };
        let Some(v) = value(&s, &name, &text) else { continue };
        let mut old = 0;
        if unsafe { s.GetProperty(h, i, &mut old) }.is_err() {
            old = 0;
        }
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                let had = s.before.entry(h).or_default();
                if !had.iter().any(|b| b.0 == name) {
                    had.push((name.clone(), old));
                }
            }
        });
        note(3, unsafe { s.SetProperty(h, v, i) });
    }
}

/// Take everything of ours off.
fn undress() {
    let Some(s) = service() else { return };
    let all = STATE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return Vec::new() };
        let before = std::mem::take(&mut s.before);
        before.into_iter().filter_map(|(h, b)| Some((h, s.all.get(&h)?.kind.clone(), b))).collect()
    });
    for (h, kind, before) in all {
        for (name, _) in before {
            if let Some(i) = index(&s, h, &kind, &name) {
                let _ = unsafe { s.ClearProperty(h, i) };
            }
        }
    }
}

// ---- The few things diagnostics do not reach, by their place in the tables
// of the interfaces. Both XAMLs have them at the same places.

fn slot<F: Copy>(of: &IUnknown, n: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    unsafe { std::mem::transmute_copy(&*(*(of.as_raw() as *const *const usize)).add(n)) }
}

fn query(of: &IUnknown, old: u128, new: u128) -> Option<IUnknown> {
    let (iid, mut out) = (GUID::from_u128(if NEWER.load(SeqCst) { new } else { old }), std::ptr::null_mut());
    unsafe {
        note(7, of.query(&iid, &mut out)).then(|| IUnknown::from_raw(out))
    }
}

fn given(step: u64, f: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Option<IUnknown> {
    let mut out = std::ptr::null_mut();
    (note(step, f(&mut out)) && !out.is_null()).then(|| unsafe { IUnknown::from_raw(out) })
}

/// Where the elements come from. Explorer has two libraries of one name, so
/// this asks an element.
unsafe fn library() -> Option<HMODULE> {
    unsafe {
        if !NEWER.load(SeqCst) {
            return GetModuleHandleW(w!("Windows.UI.Xaml.dll")).ok();
        }
        let all: IXamlDiagnostics = service()?.cast().ok()?;
        let some = STATE.with(|s| s.try_borrow().ok()?.all.iter().filter(|(_, e)| matches!(e.kind.as_str(), "Grid" | "Border")).map(|(h, _)| *h).next())?;
        let one = given(19, |out| all.GetIInspectableFromHandle(some, out))?;
        let (place, mut m) = (*(one.as_raw() as *const *const u16), HMODULE::default());
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        GetModuleHandleExW(flags, PCWSTR(place), &mut m).ok()?;
        Some(m)
    }
}

/// An object from its XAML.
fn read(xaml: &str) -> Option<IUnknown> {
    type Factory = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
    type Load = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
    unsafe {
        let m = library()?;
        let f: Factory = std::mem::transmute(GetProcAddress(m, windows_core::s!("DllGetActivationFactory"))?);
        let name = HSTRING::from(format!("{}.UI.Xaml.Markup.XamlReader", space()));
        let factory = given(10, |out| f(std::mem::transmute_copy(&name), out))?;
        let reader = query(&factory, 0x9891c6bd_534f_4955_b85a_8a8dc0dca602, 0x82a4cd9e_435e_5aeb_8c4f_300cece45cae)?;
        let text = HSTRING::from(xaml);
        given(11, |out| slot::<Load>(&reader, 6)(reader.as_raw(), std::mem::transmute_copy(&text), out))
    }
}

type Get = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
const DICTIONARY: (u128, u128) = (0xc1ea4f24_d6de_4191_8e3a_f48601f7489c, 0x1b690975_a710_5783_a6e1_15836f6186c2);

/// The list of color books the whole program uses.
fn books() -> Option<IUnknown> {
    unsafe {
        let all: IXamlDiagnostics = service()?.cast().ok()?;
        let app = given(12, |out| all.GetApplication(out))?;
        let app = query(&app, 0x74b861a1_7487_46a9_9a6e_c78b512726c5, 0x06a8f4e7_1146_55af_820d_ebd55643b021)?;
        let own = given(13, |out| slot::<Get>(&app, 6)(app.as_raw(), out))?;
        let own = query(&own, DICTIONARY.0, DICTIONARY.1)?;
        given(14, |out| slot::<Get>(&own, 8)(own.as_raw(), out))
    }
}

fn color(new: &str) {
    type Append = unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT;
    type Find = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32, *mut bool) -> HRESULT;
    type Remove = unsafe extern "system" fn(*mut c_void, u32) -> HRESULT;
    let Some(books) = books() else { return };
    let old = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.colors.take()));
    if old.is_none() && new.is_empty() {
        return;
    }
    unsafe {
        if let Some(old) = old {
            let (mut at, mut there) = (0, false);
            if note(15, slot::<Find>(&books, 9)(books.as_raw(), old.as_raw(), &mut at, &mut there)) && there {
                note(16, slot::<Remove>(&books, 12)(books.as_raw(), at));
            }
        }
        if let Some(book) = (!new.is_empty()).then(|| read(new)).flatten()
            && let Some(book) = query(&book, DICTIONARY.0, DICTIONARY.1)
            && note(17, slot::<Append>(&books, 13)(books.as_raw(), book.as_raw()))
        {
            STATE.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut() {
                    s.colors = Some(book);
                }
            });
        }
    }
    again();
}

/// Have everything ask for its colors again: they do when the theme changes.
fn again() {
    let Some(s) = service() else { return };
    // A window has no theme, but what is in it has.
    let mut todo: Vec<Handle> = STATE.with(|s| {
        let Ok(s) = s.try_borrow() else { return Vec::new() };
        s.all.iter().filter(|(_, e)| !s.all.contains_key(&e.parent)).map(|(h, _)| *h).collect()
    });
    while let Some(h) = todo.pop() {
        let Some((kind, under)) = STATE.with(|s| {
            let s = s.try_borrow().ok()?;
            Some((s.all.get(&h)?.kind.clone(), s.all.iter().filter(|(_, e)| e.parent == h).map(|(h, _)| *h).collect::<Vec<_>>()))
        }) else {
            continue;
        };
        let Some(i) = index(&s, h, &kind, "RequestedTheme") else {
            todo.extend(under);
            continue;
        };
        let mut old = 0;
        let had = unsafe { s.GetProperty(h, i, &mut old) }.is_ok() && old != 0;
        for theme in ["Light", "Dark"] {
            if let Some(v) = value(&s, "RequestedTheme", theme) {
                note(18, unsafe { s.SetProperty(h, v, i) });
            }
        }
        if !had || unsafe { s.SetProperty(h, old, i) }.is_err() {
            let _ = unsafe { s.ClearProperty(h, i) };
        }
    }
}

/// Every page of Notepad is a text field of the old kind and has its own
/// color. New ones come with every tab.
fn page() {
    crate::lift::lift(STATE.with(|s| s.try_borrow().map_or(0, |s| s.skin.lift)));
    let Some((old, new)) = STATE.with(|s| s.try_borrow().ok().map(|s| (s.skin.page.map_or(0, |p| p.0), s.skin.page.map_or(0, |p| p.1)))) else { return };
    unsafe extern "system" fn each(h: HWND, to: LPARAM) -> windows_core::BOOL {
        unsafe {
            let (mut name, mut process) = ([0u16; 32], 0);
            let n = GetClassNameW(h, &mut name) as usize;
            GetWindowThreadProcessId(h, Some(&mut process));
            if process == std::process::id() && String::from_utf16_lossy(&name[..n]) == "RichEditD2DPT" {
                let (new, prop) = (to.0 as usize, w!("RustPaperPage"));
                let had = GetPropW(h, prop).0 as usize;
                if new & 0xffff_ffff != had & 0xffff_ffff && (had != 0 || new & 0xffff_ffff != 0) {
                    let c = (if new as u32 != 0 { new as u32 } else { (had >> 32) as u32 }) & 0xff_ffff;
                    SendMessageW(h, WM_USER + 67, Some(WPARAM(0)), Some(LPARAM((c >> 16 | c & 0xff00 | (c & 255) << 16) as isize)));
                    if new as u32 != 0 {
                        let _ = SetPropW(h, prop, Some(HANDLE(new as _)));
                    } else {
                        let _ = RemovePropW(h, prop);
                    }
                }
            }
            true.into()
        }
    }
    unsafe extern "system" fn top(h: HWND, to: LPARAM) -> windows_core::BOOL {
        unsafe {
            let _ = EnumChildWindows(Some(h), Some(each), to);
            true.into()
        }
    }
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(top), LPARAM(((old as usize) << 32 | new as usize) as isize)) };
}

fn wear(new: Skin) {
    let (from, to) = new.pane.unwrap_or_default();
    crate::pane::paint(from, to);
    undress();
    let (colors, same) = (new.colors.clone(), STATE.with(|s| s.try_borrow().is_ok_and(|s| s.skin.colors == new.colors && s.colors.is_some() != new.colors.is_empty())));
    let all: Vec<_> = STATE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return Vec::new() };
        s.skin = new;
        s.all.keys().map(|h| (*h, wants(&s, *h))).filter(|(_, w)| !w.is_empty()).collect()
    });
    if !same {
        color(&colors);
    }
    for (h, jobs) in all {
        dress(h, jobs);
    }
    page();
}

fn window() -> isize {
    unsafe {
        let Ok(me) = GetModuleHandleW(None) else { return 0 };
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: WINDOW, ..Default::default() });
        let w = CreateWindowExW(WINDOW_EX_STYLE(0), WINDOW, WINDOW, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(me.into()), None);
        w.map_or(0, |w| w.0 as isize)
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COPYDATA if lp.0 != 0 => {
                let d = &*(lp.0 as *const COPYDATASTRUCT);
                if d.lpData.is_null() || d.cbData > 1 << 18 {
                    return LRESULT(0);
                }
                let bytes = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                if let Ok(mut w) = WANTED.lock() {
                    *w = String::from_utf8_lossy(bytes).into_owned();
                    NEWER.store(w.starts_with("newer"), SeqCst);
                }
                // XAML refuses calls from inside a sent message.
                let _ = PostMessageW(Some(hwnd), WM_APP, WPARAM(0), LPARAM(0));
                LRESULT(1)
            }
            WM_APP => {
                REFUSED.store(0, SeqCst);
                let new = WANTED.lock().map(|w| Skin::parse(&w)).unwrap_or_default();
                if new.owner != 0 {
                    SetTimer(Some(hwnd), 1, 2000, None);
                }
                wear(new);
                LRESULT(0)
            }
            m if m == WM_APP + 1 => LRESULT(STATE.with(|s| s.try_borrow().map_or(0, |s| s.before.len())) as isize),
            m if m == WM_APP + 2 => LRESULT(REFUSED.load(SeqCst) as isize),
            m if m == WM_APP + 3 => {
                print();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == 2 => {
                let _ = KillTimer(Some(hwnd), 2);
                page();
                LRESULT(0)
            }
            WM_TIMER => {
                page();
                let owner = STATE.with(|s| s.try_borrow().map_or(0, |s| s.skin.owner));
                if owner != 0 && !IsWindow(Some(HWND(owner as _))).as_bool() {
                    let _ = KillTimer(Some(hwnd), 1);
                    wear(Skin::default());
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// All elements, for whoever makes a look.
fn print() {
    if !cfg!(debug_assertions) {
        return;
    }
    let out = STATE.with(|s| {
        let Ok(s) = s.try_borrow() else { return String::new() };
        let (mut out, mut under) = (format!("wanted {:?}\nin {} with {} rules, changed {:?}\n", WANTED.lock().map(|w| w.chars().take(80).collect::<String>()), s.colors.is_some(), s.skin.rules.len(), s.before), HashMap::<Handle, Vec<Handle>>::new());
        for (h, e) in &s.all {
            under.entry(if s.all.contains_key(&e.parent) { e.parent } else { 0 }).or_default().push(*h);
        }
        let mut todo: Vec<(Handle, usize)> = under.get(&0).into_iter().flatten().map(|h| (*h, 0)).collect();
        while let Some((h, deep)) = todo.pop() {
            let e = &s.all[&h];
            out += &format!("{}{}{}{}\n", " ".repeat(deep), e.kind, if e.name.is_empty() { "" } else { "#" }, e.name);
            todo.extend(under.get(&h).into_iter().flatten().map(|h| (*h, deep + 1)));
        }
        out
    });
    let _ = std::fs::write(std::env::temp_dir().join(format!("rp-tree-{}-{}.txt", std::process::id(), unsafe { GetCurrentThreadId() })), out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_skins() {
        let s = Skin::parse("newer\nowner 12\ncolors <A b=\"c | d\"/>\nset Grid#Root > Border | CornerRadius=8 | Background=<B x=\"1\"/>\nset * | Opacity=1");
        assert_eq!((s.owner, s.colors.as_str(), s.rules.len()), (12, "<A b=\"c | d\"/>", 2));
        assert_eq!(s.rules[0].path, [One { kind: "Border".into(), name: "".into() }, One { kind: "Grid".into(), name: "Root".into() }]);
        assert_eq!(s.rules[0].sets, [("CornerRadius".into(), "8".into()), ("Background".into(), "<B x=\"1\"/>".into())]);
        assert_eq!(Skin::parse("lift 48\nowner 1").lift, 48);
        assert_eq!(Skin::parse("off"), Skin::default());
    }

    #[test]
    fn finds_elements_by_their_path() {
        let e = |parent, kind: &str, name: &str| Element { parent, kind: kind.into(), name: name.into() };
        let all = HashMap::from([(1, e(0, "Grid", "Root")), (2, e(1, "Border", "")), (3, e(2, "Border", "X"))]);
        let rule = |t: &str| Skin::parse(&format!("set {t} | Opacity=1")).rules.remove(0);
        assert!(fits(&rule("Grid#Root > Border"), &all, 2));
        assert!(!fits(&rule("Grid#Root > Border"), &all, 3));
        assert!(fits(&rule("Grid > * > Border#X"), &all, 3));
        assert!(!fits(&rule("Grid > Grid > Border"), &all, 2));
    }

    /// `RP_PID=1 RP_XAML=dll RP_SKIN=file cargo test -p rustpaper-taskbar attach -- --ignored`
    #[test]
    #[ignore]
    fn attach() {
        let var = |n: &str| std::env::var(n).unwrap();
        let xaml = HSTRING::from(var("RP_XAML"));
        let dll = HSTRING::from(var("RP_DLL"));
        let skin = HSTRING::from(std::fs::read_to_string(var("RP_SKIN")).unwrap());
        unsafe {
            let m = LoadLibraryExW(&xaml, None, LOAD_WITH_ALTERED_SEARCH_PATH).unwrap();
            let f: crate::Initialize = std::mem::transmute(GetProcAddress(m, windows_core::s!("InitializeXamlDiagnosticsEx")).unwrap());
            for i in 1..50 {
                let name = HSTRING::from(format!("{}VisualDiagConnection{i}", if var("RP_XAML").contains("Udk") { "WinUI" } else { "" }));
                let r = f(PCWSTR(name.as_ptr()), var("RP_PID").parse().unwrap(), PCWSTR::null(), PCWSTR(dll.as_ptr()), CLASS, PCWSTR(skin.as_ptr()));
                println!("{name} {r:?}");
                if r != HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                    break;
                }
            }
        }
    }
}
