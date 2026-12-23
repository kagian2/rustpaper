//! Attaching a window to the Windows desktop, behind the icons.
//!
//! Windows paints the desktop wallpaper on a window of class `WorkerW` (or
//! sometimes directly on `Progman`). The trick, used by Lively and Wallpaper
//! Engine alike, is to ask `Progman` to spawn a `WorkerW` by sending it the
//! undocumented message `0x052C`, then reparent our own render window onto that
//! `WorkerW`. Our window then sits above the solid wallpaper but below the
//! desktop icons.

use std::sync::atomic::{AtomicIsize, Ordering};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, SMTO_NORMAL, SendMessageTimeoutW,
};
use windows::core::{BOOL, w};

/// The undocumented Progman message that forces a WorkerW to be created.
const WM_SPAWN_WORKERW: u32 = 0x052C;

/// Find (creating if needed) the WorkerW window that the wallpaper is drawn on,
/// and return its handle so a render window can be parented to it.
pub fn find_worker_w() -> Result<HWND> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).context("desktop Progman not found")?;

        // Ask Progman to create the WorkerW behind the icons. We ignore the
        // result; on some builds the message is a no-op and Progman is used
        // directly as the parent (handled by the fallback below).
        let _ = SendMessageTimeoutW(
            progman,
            WM_SPAWN_WORKERW,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            1000,
            None,
        );

        // Walk top-level windows looking for the WorkerW that is the sibling of
        // the one hosting SHELLDLL_DefView (the desktop icon view).
        FOUND_WORKERW.store(0, Ordering::SeqCst);
        let _ = EnumWindows(Some(enum_proc), LPARAM(0));
        let found = FOUND_WORKERW.load(Ordering::SeqCst);
        if found != 0 {
            return Ok(HWND(found as *mut _));
        }

        // Fallback: no detached WorkerW on this configuration, parent to Progman
        // directly. This is the pre-WorkerW behaviour and still works.
        log::warn!("no WorkerW found, falling back to Progman as wallpaper host");
        Ok(progman)
    }
}

static FOUND_WORKERW: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn enum_proc(top: HWND, _: LPARAM) -> BOOL {
    unsafe {
        // Does this top-level window host the desktop icon view?
        let defview = FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None);
        if defview.map(|h| !h.is_invalid()).unwrap_or(false) {
            // The wallpaper WorkerW is the next sibling of class WorkerW.
            if let Ok(worker) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
                if !worker.is_invalid() {
                    FOUND_WORKERW.store(worker.0 as isize, Ordering::SeqCst);
                    return BOOL(0); // stop enumerating
                }
            }
        }
        BOOL(1) // keep going
    }
}

/// Parent `child` onto `host` so it renders as part of the desktop.
pub fn attach_to_desktop(child: HWND, host: HWND) -> Result<()> {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::SetParent;
        SetParent(child, Some(host)).context("SetParent onto desktop host failed")?;
    }
    if host.is_invalid() {
        bail!("desktop host handle is invalid");
    }
    Ok(())
}
