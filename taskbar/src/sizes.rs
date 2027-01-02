//! How much a folder holds, in the Size column of Explorer. Its list asks the
//! property store of each item, which says nothing for folders; then RustPaper
//! is asked, which knows.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering::SeqCst},
};

use windows::Win32::{
    Foundation::*,
    System::{Com::{*, StructuredStorage::PROPVARIANT}, DataExchange::COPYDATASTRUCT, LibraryLoader::*, Memory::*, SystemInformation::GetTickCount, Variant::*},
    UI::{Shell::{Common::*, PropertiesSystem::*, *}, WindowsAndMessaging::*},
};
use windows_core::{BSTR, GUID, HRESULT, Interface, PCWSTR, PWSTR, s, w};

/// System.Size
const SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
/// Of the messages to RustPaper.
const MARK: usize = 0x5250_535A;
/// Always in KB, which is hard to read for anything large.
const ALWAYS_KB: u32 = 4;

/// System.FileAttributes and System.ParsingPath
const ATTRIBUTES: PROPERTYKEY = PROPERTYKEY { fmtid: SIZE.fmtid, pid: 13 };
const PATH: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x28636aa6_953d_11d2_b5d6_00c04fd918d0), pid: 30 };
const FOLDER: u32 = 0x10;

type Value = unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT;
type Compare = unsafe extern "system" fn(*mut c_void, LPARAM, *const ITEMIDLIST, *const ITEMIDLIST) -> HRESULT;
type Alloc = unsafe extern "system" fn(*const PROPERTYKEY, *const c_void, u32, *mut PWSTR) -> HRESULT;
type Text = unsafe extern "system" fn(*const PROPERTYKEY, *const c_void, u32, PWSTR, u32) -> HRESULT;

static VALUE: AtomicUsize = AtomicUsize::new(0);
static COMPARE: AtomicUsize = AtomicUsize::new(0);
static ALLOC: AtomicUsize = AtomicUsize::new(0);
static TEXT: AtomicUsize = AtomicUsize::new(0);

/// The hook RustPaper sets on the threads of open folders, once for each.
///
/// # Safety
/// Called by Windows with the arguments of a `WH_GETMESSAGE` hook.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn sizes(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    static DONE: AtomicBool = AtomicBool::new(false);
    if code >= 0 && !DONE.swap(true, SeqCst) {
        let _ = begin();
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Who knows, while it runs.
fn who() -> Option<HWND> {
    static WHO: AtomicIsize = AtomicIsize::new(0);
    static ASKED: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let now = GetTickCount();
        if now.wrapping_sub(ASKED.load(SeqCst)) > 500 {
            WHO.store(FindWindowW(w!("RustPaperSizes"), None).map_or(0, |h| h.0 as isize), SeqCst);
            ASKED.store(now, SeqCst);
        }
    }
    let h = WHO.load(SeqCst);
    (h != 0).then_some(HWND(h as _))
}

thread_local! {
    /// Sorting asks for the same ones again and again.
    static KNOWN: RefCell<(u32, HashMap<Vec<u16>, u64>)> = RefCell::new((0, HashMap::new()));
}

fn ask(to: HWND, path: &[u16]) -> Option<u64> {
    let now = unsafe { GetTickCount() };
    let old = KNOWN.with(|k| {
        let mut k = k.try_borrow_mut().ok()?;
        if now.wrapping_sub(k.0) > 1500 {
            *k = (now, HashMap::new());
        }
        k.1.get(path).copied()
    });
    if old.is_some() {
        return old;
    }
    let d = COPYDATASTRUCT { dwData: MARK, cbData: (path.len() * 2) as u32, lpData: path.as_ptr() as _ };
    let mut answer = 0;
    unsafe { SendMessageTimeoutW(to, WM_COPYDATA, WPARAM(0), LPARAM(&d as *const _ as isize), SMTO_ABORTIFHUNG, 300, Some(&mut answer)) };
    // One more than it is, so nothing at all is not the same as no answer.
    let size = (answer as u64).checked_sub(1)?;
    KNOWN.with(|k| k.try_borrow_mut().map(|mut k| k.1.insert(path.to_vec(), size)).ok());
    Some(size)
}

unsafe extern "system" fn value(me: *mut c_void, key: *const PROPERTYKEY, out: *mut PROPVARIANT) -> HRESULT {
    unsafe {
        let real: Value = std::mem::transmute(VALUE.load(SeqCst));
        let r = real(me, key, out);
        if r.is_err() || key.is_null() || out.is_null() || *key != SIZE || !matches!((*out).vt(), VT_EMPTY | VT_NULL) {
            return r;
        }
        let size = || {
            let to = who()?;
            let get = |k: &PROPERTYKEY| {
                let mut v = PROPVARIANT::default();
                real(me, k, &mut v).is_ok().then_some(v)
            };
            let is = u32::try_from(&get(&ATTRIBUTES)?).ok()?;
            let path = BSTR::try_from(&get(&PATH)?).ok()?;
            (is & FOLDER != 0).then(|| ask(to, &path))?
        };
        if let Some(n) = size() {
            out.write(PROPVARIANT::from(n));
        }
        r
    }
}

/// Of a folder in this one, for sorting.
unsafe fn size(f: &IShellFolder2, item: *const ITEMIDLIST) -> Option<u64> {
    // A folder on a drive, and not a file that opens like one, as a zip does.
    const FOLDER: u32 = 0x2000_0000;
    const REAL: u32 = 0x4000_0000;
    const FILE: u32 = 0x0040_0000;
    unsafe {
        let mut is = FOLDER | REAL | FILE;
        f.GetAttributesOf(&[item], &mut is).ok()?;
        if is & (FOLDER | REAL | FILE) != FOLDER | REAL {
            return None;
        }
        let mut name = STRRET::default();
        f.GetDisplayNameOf(item, SHGDN_FORPARSING, &mut name).ok()?;
        let mut text = PWSTR::null();
        StrRetToStrW(&mut name, Some(item), &mut text).ok()?;
        let path = text.as_wide().to_vec();
        CoTaskMemFree(Some(text.0 as _));
        ask(who()?, &path)
    }
}

unsafe extern "system" fn compare(me: *mut c_void, how: LPARAM, a: *const ITEMIDLIST, b: *const ITEMIDLIST) -> HRESULT {
    unsafe {
        let real: Compare = std::mem::transmute(COMPARE.load(SeqCst));
        let column = (how.0 & 0xffff) as u32;
        // Column 0 is the name, and with either of the flags it asks whether
        // they are the same and not which comes first.
        if column != 0 && how.0 & 0x3000_0000 == 0 && !a.is_null() && !b.is_null() && who().is_some()
            && let Some(f) = IShellFolder2::from_raw_borrowed(&me)
        {
            let mut key = PROPERTYKEY::default();
            if f.MapColumnToSCID(column, &mut key).is_ok()
                && key == SIZE
                && let (Some(x), Some(y)) = (size(f, a), size(f, b))
                && x != y
            {
                return HRESULT(if x < y { 0xffff } else { 1 });
            }
        }
        real(me, how, a, b)
    }
}

unsafe extern "system" fn alloc(key: *const PROPERTYKEY, value: *const c_void, how: u32, out: *mut PWSTR) -> HRESULT {
    unsafe {
        let real: Alloc = std::mem::transmute(ALLOC.load(SeqCst));
        let ours = !key.is_null() && *key == SIZE && who().is_some();
        real(key, value, if ours { how & !ALWAYS_KB } else { how }, out)
    }
}

unsafe extern "system" fn text(key: *const PROPERTYKEY, value: *const c_void, how: u32, out: PWSTR, room: u32) -> HRESULT {
    unsafe {
        let real: Text = std::mem::transmute(TEXT.load(SeqCst));
        let ours = !key.is_null() && *key == SIZE && who().is_some();
        real(key, value, if ours { how & !ALWAYS_KB } else { how }, out, room)
    }
}

/// Write over an address that is not meant to change.
unsafe fn put(place: *mut usize, new: usize) -> Option<()> {
    unsafe {
        let mut old = PAGE_PROTECTION_FLAGS::default();
        VirtualProtect(place as _, 8, PAGE_READWRITE, &mut old).ok()?;
        (*(place as *const AtomicUsize)).store(new, SeqCst);
        let _ = VirtualProtect(place as _, 8, old, &mut old);
        Some(())
    }
}

/// Another function in the table that all stores of this kind share. Not if
/// somebody else, or an older one of us, was there before.
unsafe fn swap(place: *const usize, new: usize, keep: &AtomicUsize) -> Option<()> {
    unsafe {
        let (mut m, mut ours) = (HMODULE::default(), HMODULE::default());
        let from = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        GetModuleHandleExW(from, PCWSTR(*place as _), &mut m).ok()?;
        GetModuleHandleExW(from, PCWSTR(place as _), &mut ours).ok()?;
        if m != ours {
            return None;
        }
        keep.store(*place, SeqCst);
        put(place as _, new)
    }
}

fn begin() -> Option<()> {
    unsafe {
        let mut me = HMODULE::default();
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, PCWSTR(begin as *const () as _), &mut me).ok()?;
        let mut room = [0u16; 260];
        let n = windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut room)) as usize;
        room[n.min(259)] = 0;
        // Any item has one of these; they all share one table.
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(room.as_ptr()), None).ok()?;
        let folder: IShellFolder2 = item.GetParent().ok()?.BindToHandler(None, &BHID_SFObject).ok()?;
        let id = SHGetIDListFromObject(&item).ok()?;
        let store = folder.BindToObject::<_, IPropertyStoreFactory>(ILFindLastID(id), None).and_then(|f| f.GetPropertyStore::<_, IPropertyStore>(GPS_FASTPROPERTIESONLY, None));
        CoTaskMemFree(Some(id as _));
        swap(&store.ok()?.vtable().GetValue as *const _ as _, value as *const () as usize, &VALUE)?;
        swap(&folder.vtable().base__.CompareIDs as *const _ as _, compare as *const () as usize, &COMPARE);
        let lib = LoadLibraryW(w!("propsys.dll")).ok()?;
        ALLOC.store(GetProcAddress(lib, s!("PSFormatForDisplayAlloc"))? as usize, SeqCst);
        TEXT.store(GetProcAddress(lib, s!("PSFormatForDisplay"))? as usize, SeqCst);
        for m in [w!("explorerframe.dll"), w!("shell32.dll")] {
            late(m, b"PSFormatForDisplayAlloc", alloc as *const () as usize);
            late(m, b"PSFormatForDisplay", text as *const () as usize);
        }
        Some(())
    }
}

/// Put another function where a library keeps the address of this one, in its
/// list of those it looks up when it first needs them.
unsafe fn late(library: PCWSTR, name: &[u8], new: usize) -> Option<()> {
    unsafe {
        let base = GetModuleHandleW(library).ok()?.0 as *const u8;
        let read = |at: usize| (base.add(at) as *const u32).read_unaligned() as usize;
        let head = read(0x3c);
        let mut at = read(head + 24 + 112 + 13 * 8);
        while at != 0 && read(at + 4) != 0 {
            let (places, names) = (read(at + 12), read(at + 16));
            for i in 0.. {
                let entry = (base.add(names + i * 8) as *const u64).read_unaligned();
                if names == 0 || entry == 0 {
                    break;
                }
                if entry >> 63 == 0 && std::ffi::CStr::from_ptr(base.add(entry as usize + 2) as _).to_bytes() == name {
                    put(base.add(places + i * 8) as _, new);
                }
            }
            at += 32;
        }
        Some(())
    }
}
