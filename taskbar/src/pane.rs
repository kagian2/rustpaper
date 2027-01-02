//! The list of files in Explorer, the tree next to it and the lists of Task
//! Manager are not XAML. They
//! are painted into a picture first and copied to the window at the end. The
//! copy is made with our colors: the dark grey behind everything becomes the
//! one of the theme, and the brighter something is the less it changes. So
//! text, icons and previews stay as they are.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};

use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Memory::*},
    UI::WindowsAndMessaging::*,
};
use windows_core::{BOOL, PCWSTR, w};

/// What is there and what it becomes, as `0x1rrggbb`; 0 for nothing to do.
static FROM: AtomicU32 = AtomicU32::new(0);
static TO: AtomicU32 = AtomicU32::new(0);
static COPY: AtomicUsize = AtomicUsize::new(0);

const WINDOWS: [&str; 2] = ["CabinetWClass", "TaskManagerWindow"];

type Copy_ = unsafe extern "system" fn(HDC, i32, i32, i32, i32, HDC, i32, i32, ROP_CODE) -> BOOL;

pub fn paint(from: u32, to: u32) {
    if to != 0 {
        enter();
    }
    let new = (from, to);
    if (FROM.swap(from, SeqCst), TO.swap(to, SeqCst)) != new {
        unsafe {
            let _ = EnumWindows(Some(fresh), LPARAM(0));
        }
    }
}

unsafe extern "system" fn fresh(h: HWND, _: LPARAM) -> BOOL {
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(h, Some(&mut process));
        if process == std::process::id() && WINDOWS.contains(&class(h).as_str()) {
            let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE);
        }
        true.into()
    }
}

fn class(h: HWND) -> String {
    let mut name = [0u16; 40];
    let n = unsafe { GetClassNameW(h, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n])
}

fn ours(h: HWND) -> bool {
    unsafe { matches!(class(h).as_str(), "DirectUIHWND" | "SysTreeView32" | "SysListView32" | "SysHeader32" | "CvChartWindow") && WINDOWS.contains(&class(GetAncestor(h, GA_ROOT)).as_str()) }
}

/// One color of a pixel.
fn blend(v: u32, from: u32, to: u32, bright: u32) -> u32 {
    // Full at the grey and below, none at white.
    let keep = 255 - bright.max(from).min(255);
    let all = (255 - from).max(1);
    (v as i32 + (to as i32 - from as i32) * keep as i32 / all as i32).clamp(0, 255) as u32
}

fn recolor(px: &mut [u32], from: u32, to: u32) {
    let part = |c: u32| [c >> 16 & 255, c >> 8 & 255, c & 255];
    let (f, t) = (part(from), part(to));
    let mut last = (u32::MAX, 0);
    for p in px {
        // Most of it is one color.
        if *p != last.0 {
            let c = part(*p);
            let bright = c[0].max(c[1]).max(c[2]);
            let [r, g, b] = std::array::from_fn(|i| blend(c[i], f[i], t[i], bright));
            last = (*p, *p & 0xff00_0000 | r << 16 | g << 8 | b);
        }
        *p = last.1;
    }
}

unsafe extern "system" fn copy(to: HDC, x: i32, y: i32, w: i32, h: i32, from: HDC, sx: i32, sy: i32, how: ROP_CODE) -> BOOL {
    unsafe {
        let real: Copy_ = std::mem::transmute(COPY.load(SeqCst));
        let (old, new) = (FROM.load(SeqCst), TO.load(SeqCst));
        if new != 0 && how == SRCCOPY && w > 0 && h > 0 && w < 8192 && h < 8192 && !from.is_invalid() && ours(WindowFromDC(to)) {
            let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let mine = CreateCompatibleDC(Some(to));
            if let Ok(b) = CreateDIBSection(Some(to), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                let before = SelectObject(mine, b.into());
                let mut done = real(mine, 0, 0, w, h, from, sx, sy, SRCCOPY);
                if done.as_bool() {
                    let _ = GdiFlush();
                    recolor(std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize), old & 0xff_ffff, new & 0xff_ffff);
                    done = real(to, x, y, w, h, mine, 0, 0, SRCCOPY);
                }
                SelectObject(mine, before);
                let _ = DeleteObject(b.into());
                let _ = DeleteDC(mine);
                if done.as_bool() {
                    return done;
                }
            } else {
                let _ = DeleteDC(mine);
            }
        }
        real(to, x, y, w, h, from, sx, sy, how)
    }
}

/// Have those who paint these windows copy with us.
fn enter() {
    if COPY.load(SeqCst) != 0 {
        return;
    }
    unsafe {
        let Ok(gdi) = GetModuleHandleW(w!("gdi32.dll")) else { return };
        let Some(real) = windows::Win32::System::LibraryLoader::GetProcAddress(gdi, windows_core::s!("BitBlt")) else { return };
        COPY.store(real as usize, SeqCst);
        for m in [w!("dui70.dll"), w!("uxtheme.dll"), w!("duser.dll"), w!("comctl32.dll"), w!("explorerframe.dll"), PCWSTR::null()] {
            swap(m, b"BitBlt", copy as *const () as usize);
        }
    }
}

/// Put another function where a library keeps the address of this one.
unsafe fn swap(library: PCWSTR, name: &[u8], new: usize) -> Option<()> {
    unsafe {
        let base = GetModuleHandleW(library).ok()?.0 as *const u8;
        let read = |at: usize| (base.add(at) as *const u32).read_unaligned() as usize;
        let head = read(0x3c);
        // The import directory of a 64-bit file.
        let (mut at, size) = (read(head + 24 + 112 + 8), read(head + 24 + 112 + 12));
        let end = at + size;
        while at != 0 && at < end && read(at + 12) != 0 {
            let (names, places) = (read(at), read(at + 16));
            for i in 0.. {
                let entry = (base.add(names + i * 8) as *const u64).read_unaligned();
                if names == 0 || entry == 0 {
                    break;
                }
                if entry >> 63 != 0 {
                    continue;
                }
                let there = std::ffi::CStr::from_ptr(base.add(entry as usize + 2) as _);
                if there.to_bytes() == name {
                    let place = base.add(places + i * 8) as *mut usize;
                    let mut old = PAGE_PROTECTION_FLAGS::default();
                    VirtualProtect(place as _, 8, PAGE_READWRITE, &mut old).ok()?;
                    (*(place as *const AtomicUsize)).store(new, SeqCst);
                    let _ = VirtualProtect(place as _, 8, old, &mut old);
                }
            }
            at += 20;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ground_changes_and_text_stays() {
        let mut px = [0x191919, 0xffffff, 0xffffcc44, 0x191919];
        recolor(&mut px, 0x191919, 0x1e1e2e);
        assert_eq!(px, [0x1e1e2e, 0xffffff, 0xffffcc44, 0x1e1e2e]);
        let mut px = [0x191919, 0x2d2d2d];
        recolor(&mut px, 0x191919, 0);
        assert_eq!(px[0], 0);
        assert!(px[1] > 0x101010 && px[1] < 0x1a1a1a);
    }
}
