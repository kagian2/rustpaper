//! Files one needs in a moment: dropped onto the island, and dragged out of it
//! where they belong. Only their places are kept, never copies.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, Ole::*},
    UI::{Input::KeyboardAndMouse::GetAsyncKeyState, Input::KeyboardAndMouse::VK_LBUTTON, Shell::{Common::ITEMIDLIST, *}, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, w};

use crate::{config, here, icons, island, platform, toast};

/// More than that is a folder, not a shelf.
const MOST: usize = 60;

static ON: AtomicBool = AtomicBool::new(false);
static LIST: LazyLock<Mutex<Vec<PathBuf>>> = LazyLock::new(|| {
    let all: Vec<PathBuf> = std::fs::read(place()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    Mutex::new(all.into_iter().filter(|f| f.exists()).collect())
});
/// `None` while it is being read, and for what has none.
static PICTURES: LazyLock<Mutex<HashMap<PathBuf, Option<Arc<icons::Icon>>>>> = LazyLock::new(Default::default);

fn place() -> PathBuf {
    config::local_dir().join("shelf.json")
}

pub fn configure(on: bool) {
    ON.store(on, SeqCst);
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

pub fn list() -> Vec<PathBuf> {
    LIST.lock().unwrap().clone()
}

fn change(how: impl FnOnce(&mut Vec<PathBuf>)) {
    let mut all = LIST.lock().unwrap();
    let was = all.clone();
    how(&mut all);
    if *all != was {
        let done = serde_json::to_vec(&*all).map_err(std::io::Error::other).and_then(|b| std::fs::write(place(), b));
        if let Err(e) = done {
            log::warn!("shelf: {e}");
        }
        PICTURES.lock().unwrap().retain(|f, _| all.contains(f));
        drop(all);
        island::poke();
    }
}

/// The newest come first.
pub fn add(files: Vec<PathBuf>) {
    change(|all| {
        all.retain(|f| !files.contains(f));
        all.splice(0..0, files);
        all.truncate(MOST);
    });
}

pub fn take_off(files: &[PathBuf]) {
    change(|all| all.retain(|f| !files.contains(f)));
}

pub fn clear() {
    change(Vec::clear);
}

/// Put there what is chosen in the folder in use.
pub fn ask() {
    let front = platform::front().0 as isize;
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let front = HWND(front as _);
        let files = if here::is_folder(front) { here::at(front).and_then(|v| v.chosen()).unwrap_or_default() } else { Vec::new() };
        match files.len() {
            _ if !on() => return toast::say("The shelf is off. Turn it on in the settings under Island"),
            0 => return toast::say("Choose files in a folder first"),
            1 => toast::say("On the shelf. Drag it out of the island where you need it"),
            n => toast::say(format!("{n} files are on the shelf. Drag them out of the island where you need them")),
        }
        add(files);
    });
}

/// What it looks like, once that is known.
pub fn picture(of: &Path) -> Option<Arc<icons::Icon>> {
    let mut all = PICTURES.lock().unwrap();
    if let Some(p) = all.get(of) {
        return p.clone();
    }
    all.insert(of.into(), None);
    let of = of.to_path_buf();
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        match icons::preview(&of.to_string_lossy(), 96) {
            Ok(p) => {
                PICTURES.lock().unwrap().insert(of, Some(Arc::new(p)));
                island::poke();
            }
            Err(e) => log::warn!("shelf: no picture of {}: {e:#}", of.display()),
        }
    });
    None
}

/// Files are on their way with the mouse. Windows shows a picture of them then.
pub fn carried() -> bool {
    unsafe {
        GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0
            && FindWindowW(w!("SysDragImage"), None).is_ok_and(|h| IsWindowVisible(h).as_bool())
    }
}

/// Let files be dropped onto a window, also by programs with fewer rights.
pub fn accept(window: HWND) {
    // What a drop is made of; the second has no name in the headers.
    const PARTS: [u32; 3] = [WM_DROPFILES, 0x49, WM_COPYDATA];
    unsafe {
        for m in PARTS {
            let _ = ChangeWindowMessageFilterEx(window, m, MSGFLT_ALLOW, None);
        }
        DragAcceptFiles(window, true);
    }
}

/// The files of a `WM_DROPFILES`.
pub fn dropped(wp: WPARAM) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    unsafe {
        let drop = HDROP(wp.0 as _);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let all = (0..n.min(MOST as u32)).map(|i| {
            let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let long = DragQueryFileW(drop, i, Some(&mut name)) as usize;
            PathBuf::from(std::ffi::OsString::from_wide(&name[..long]))
        });
        let all = all.collect();
        DragFinish(drop);
        all
    }
}

fn data(files: &[PathBuf]) -> Result<IDataObject> {
    unsafe {
        let ids: Vec<*const ITEMIDLIST> = files.iter().map(|f| ILCreateFromPathW(&HSTRING::from(f.as_path())) as *const _).filter(|p: &*const ITEMIDLIST| !p.is_null()).collect();
        let made = if ids.is_empty() { None } else { Some(SHCreateShellItemArrayFromIDLists(&ids)) };
        for id in ids {
            ILFree(Some(id));
        }
        Ok(made.context("the files are gone")??.BindToHandler(None, &BHID_DataObject)?)
    }
}

/// Carry files away from `window`, until the mouse button is up. What was
/// dropped somewhere leaves the shelf.
pub fn drag(window: HWND, files: Vec<PathBuf>) -> Result<()> {
    unsafe {
        OleInitialize(None)?;
        let effect = data(&files).and_then(|d| Ok(SHDoDragDrop(Some(window), &d, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK)?));
        OleUninitialize();
        log::debug!("shelf: {} files went, {effect:?}", files.len());
        if effect?.0 & (DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK).0 != 0 {
            take_off(&files);
        } else {
            // A folder that moves them says nothing, but then they are gone.
            crate::load::spawn(move || {
                for wait in [300, 1500, 6000] {
                    std::thread::sleep(Duration::from_millis(wait));
                    let gone: Vec<_> = files.iter().filter(|f| !f.exists()).cloned().collect();
                    take_off(&gone);
                }
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_has_a_picture() {
        // All at once, as on the shelf.
        let all = ["Cargo.toml", "LICENSE", "README.md", "ui", "src", "Cargo.lock"].map(|f| std::thread::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let f = std::path::absolute(f).unwrap();
            let p = icons::preview(&f.to_string_lossy(), 96).unwrap_or_else(|e| panic!("{}: {e:#}", f.display()));
            let seen = p.px.chunks_exact(4).filter(|p| p[3] > 40).count();
            assert!(seen > 300, "{} {}x{} shows {seen}", f.display(), p.w, p.h);
        }));
        for t in all {
            t.join().unwrap();
        }
    }

    #[test]
    fn keeps_what_it_gets() {
        let dir = std::env::temp_dir().join("rustpaper shelf test");
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = ["a.txt", "ä ö.txt", "c.txt"].iter().map(|n| dir.join(n)).collect();
        for f in &files {
            std::fs::write(f, "x").unwrap();
        }
        clear();
        add(files[..2].to_vec());
        add(vec![files[2].clone(), files[0].clone()]);
        assert_eq!(list(), [files[2].clone(), files[0].clone(), files[1].clone()]);
        let kept: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(place()).unwrap()).unwrap();
        assert_eq!(kept, list());
        // What other programs get to see of them.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let d = data(&files).unwrap();
            let want = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
            let mut got = d.GetData(&want).unwrap();
            let drop = HDROP(got.u.hGlobal.0);
            assert_eq!(DragQueryFileW(drop, u32::MAX, None), 3);
            let mut name = [0u16; 400];
            let long = DragQueryFileW(drop, 1, Some(&mut name)) as usize;
            assert_eq!(PathBuf::from(String::from_utf16_lossy(&name[..long])), files[1]);
            ReleaseStgMedium(&mut got);
        }
        take_off(&files[..1]);
        assert_eq!(list().len(), 2);
        clear();
        assert!(list().is_empty() && data(&[dir.join("no")]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
