//! The folder in use: where it is and what is chosen in it. Asks Explorer,
//! which answers from its own process, so nothing here belongs into a hook.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering::SeqCst},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, SystemInformation::GetTickCount, Variant::VARIANT},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, Interface, w};

use crate::platform::{self, class_name};

/// The window of a folder, or the desktop, whose list of files has the
/// keyboard. Quick, and not while a name is being typed.
pub fn list_in_use() -> Option<HWND> {
    unsafe {
        let front = platform::front();
        if !is_folder(front) {
            return None;
        }
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(GetWindowThreadProcessId(front, None), &mut info).ok()?;
        matches!(class_name(info.hwndFocus).as_str(), "DirectUIHWND" | "SysListView32").then_some(front)
    }
}

pub fn is_folder(h: HWND) -> bool {
    matches!(class_name(h).as_str(), "CabinetWClass" | "Progman" | "WorkerW")
}

static TYPED: AtomicU32 = AtomicU32::new(0);

/// A letter was typed, which finds a file by its name.
pub fn typed() {
    TYPED.store(unsafe { GetTickCount() }, SeqCst);
}

pub fn typing() -> bool {
    unsafe { GetTickCount() }.wrapping_sub(TYPED.load(SeqCst)) < 1100
}

pub struct View(IShellBrowser);

/// A folder that is open.
pub struct Open {
    pub window: isize,
    /// The tab it is in.
    pub tab: isize,
    pub view: View,
}

/// The tab of a window that is seen.
pub fn tab(window: HWND) -> isize {
    unsafe { FindWindowExW(Some(window), None, w!("ShellTabWindowClass"), None) }.map_or(0, |t| t.0 as isize)
}

fn name(item: &IShellItem, how: SIGDN) -> Option<String> {
    unsafe {
        let n = item.GetDisplayName(how).ok()?;
        let text = n.to_string().ok();
        CoTaskMemFree(Some(n.0 as _));
        text
    }
}

fn windows() -> Result<IShellWindows> {
    Ok(unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)? })
}

fn browser(of: &IDispatch) -> Result<IShellBrowser> {
    Ok(unsafe { of.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)? })
}

/// All folders that are open, in all tabs. This thread needs COM.
pub fn all() -> Result<Vec<Open>> {
    unsafe {
        let list = windows()?;
        let one = |i: i32| -> Result<Open> {
            let d = list.Item(&VARIANT::from(i))?;
            let window = d.cast::<IWebBrowser2>()?.HWND()?.0;
            let b = browser(&d)?;
            Ok(Open { window, tab: b.GetWindow()?.0 as isize, view: View(b) })
        };
        Ok((0..list.Count()?.min(200)).filter_map(|i| one(i).ok()).collect())
    }
}

/// What a window shows: a folder in its tab in front, or the desktop.
pub fn at(window: HWND) -> Result<View> {
    if class_name(window) != "CabinetWClass" {
        let mut h = 0;
        let desk = unsafe { windows()?.FindWindowSW(&VARIANT::from(0i32), &VARIANT::default(), SWC_DESKTOP, &mut h, SWFO_NEEDDISPATCH)? };
        return Ok(View(browser(&desk)?));
    }
    let front = tab(window);
    let mut all: Vec<_> = all()?.into_iter().filter(|o| o.window == window.0 as isize).collect();
    let i = all.iter().position(|o| o.tab == front).unwrap_or(0);
    anyhow::ensure!(i < all.len(), "this folder does not answer");
    Ok(all.swap_remove(i).view)
}

impl View {
    /// The name Windows has for the folder, which is a path for most.
    pub fn place(&self) -> Result<String> {
        unsafe {
            let item: IShellItem = self.0.QueryActiveShellView()?.cast::<IFolderView2>()?.GetFolder()?;
            name(&item, SIGDN_DESKTOPABSOLUTEPARSING).context("a folder without a name")
        }
    }

    /// Where files can be put.
    pub fn folder(&self) -> Result<PathBuf> {
        unsafe {
            let item: IShellItem = self.0.QueryActiveShellView()?.cast::<IFolderView2>()?.GetFolder()?;
            let p = PathBuf::from(name(&item, SIGDN_FILESYSPATH).context("files cannot be put here")?);
            anyhow::ensure!(p.is_dir(), "files cannot be put here");
            Ok(p)
        }
    }

    /// The files that are chosen, in the order of the list.
    pub fn chosen(&self) -> Result<Vec<PathBuf>> {
        unsafe {
            let view: IFolderView = self.0.QueryActiveShellView()?.cast()?;
            if view.ItemCount(SVGIO_SELECTION)? == 0 {
                return Ok(Vec::new());
            }
            let all: IShellItemArray = view.Items(SVGIO_SELECTION)?;
            Ok((0..all.GetCount()?.min(500)).filter_map(|i| name(&all.GetItemAt(i).ok()?, SIGDN_FILESYSPATH)).map(Into::into).collect())
        }
    }

    /// Show another folder in the same tab.
    pub fn go(&self, folder: &std::path::Path) -> Result<()> {
        unsafe {
            let id = ILCreateFromPathW(&HSTRING::from(folder.as_os_str()));
            anyhow::ensure!(!id.is_null(), "it is gone");
            let done = self.0.BrowseObject(id, SBSP_ABSOLUTE | SBSP_SAMEBROWSER);
            ILFree(Some(id));
            Ok(done?)
        }
    }

    /// Choose a file, once it is in the list.
    pub fn choose(&self, file: &std::path::Path) -> Result<()> {
        unsafe {
            let view = self.0.QueryActiveShellView()?;
            let whole = ILCreateFromPathW(&HSTRING::from(file.as_os_str()));
            anyhow::ensure!(!whole.is_null(), "it is gone");
            let how = SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0;
            let done = view.SelectItem(ILFindLastID(whole), how as u32);
            ILFree(Some(whole));
            Ok(done?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prints every open folder and what is chosen in it.
    #[test]
    #[ignore]
    fn open_folders() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let began = std::time::Instant::now();
        let all = all().unwrap();
        println!("{} after {:?}", all.len(), began.elapsed());
        for o in &all {
            let t = std::time::Instant::now();
            println!("{:x} {:x} {:?} {:?} {:?}", o.window, o.tab, o.view.place(), o.view.chosen(), t.elapsed());
        }
        let desk = at(HWND::default()).unwrap();
        println!("desktop {:?}", desk.folder());
        assert!(desk.folder().is_ok());
    }
}
