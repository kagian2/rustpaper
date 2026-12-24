//! Icons and names of programs, as Windows itself shows them.

use anyhow::{Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Storage::EnhancedStorage::PKEY_AppUserModel_ID,
    System::{Com::{StructuredStorage::PropVariantToStringAlloc, *}, Threading::*},
    UI::{
        Shell::{PropertiesSystem::*, *},
        WindowsAndMessaging::GetWindowThreadProcessId,
    },
};
use windows_core::{HSTRING, PWSTR};

/// Pixels as BGRA, already multiplied with their alpha.
pub struct Icon {
    pub px: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// The icon of a file, or of `shell:AppsFolder\<id>`. Takes a while.
pub fn load(of: &str, size: i32) -> Result<Icon> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(of), None)?;
        // Without scaling up, Windows puts small icons into a frame.
        let bitmap = item.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK | SIIGBF_SCALEUP)?;
        let icon = pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        icon
    }
}

unsafe fn pixels(bitmap: HBITMAP) -> Result<Icon> {
    unsafe {
        let mut b = BITMAP::default();
        ensure!(GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _)) != 0, "no bitmap");
        let (w, h) = (b.bmWidth, b.bmHeight.abs());
        ensure!((1..=512).contains(&w) && (1..=512).contains(&h), "odd size");
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        ensure!(lines == h, "no pixels");
        // Old icons come without any alpha.
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        }
        multiply(&mut px);
        Ok(Icon { px, w: w as u32, h: h as u32 })
    }
}

/// Some icons come with plain colors, which would give them bright edges.
fn multiply(px: &mut [u8]) {
    let all = px.as_chunks_mut::<4>().0;
    if all.iter().any(|p| p[..3].iter().any(|c| *c > p[3])) {
        for [b, g, r, a] in all {
            for c in [b, g, r] {
                *c = ((*c as u32 * *a as u32 + 127) / 255) as u8;
            }
        }
    }
}

/// What to give to [`load`] for the program behind a window.
pub fn source(window: HWND) -> Option<String> {
    unsafe {
        let id = || -> windows_core::Result<String> {
            let store: IPropertyStore = SHGetPropertyStoreForWindow(window)?;
            let value = store.GetValue(&PKEY_AppUserModel_ID)?;
            let text = PropVariantToStringAlloc(&value)?;
            let id = text.to_string().unwrap_or_default();
            CoTaskMemFree(Some(text.0 as _));
            Ok(id)
        };
        let id = id().unwrap_or_default();
        // Only Store apps have a `!` in there, others may use an id that leads nowhere.
        if id.contains('!') {
            return Some(format!("shell:AppsFolder\\{id}"));
        }
        program(window)
    }
}

/// The path of the program behind a window.
pub fn program(window: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut n = path.len() as u32;
        let got = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut n);
        let _ = CloseHandle(process);
        got.ok()?;
        Some(String::from_utf16_lossy(&path[..n as usize]))
    }
}

/// Every program in the Start menu: its name, and what [`load`] and
/// [`launch`] take.
pub fn programs() -> Result<Vec<(String, String)>> {
    let mut all = Vec::new();
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let mut n = 0;
            if items.Next(&mut next, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(item) = next[0].take() else { break };
            let text = |kind| -> Option<String> {
                let t = item.GetDisplayName(kind).ok()?;
                let s = t.to_string().ok();
                CoTaskMemFree(Some(t.0 as _));
                s
            };
            let (Some(name), Some(id)) = (text(SIGDN_NORMALDISPLAY), text(SIGDN_PARENTRELATIVEPARSING)) else { continue };
            if is_program(&name, &id) {
                all.push((name, format!("shell:AppsFolder\\{id}")));
            }
        }
    }
    all.sort_by_cached_key(|a| a.0.to_lowercase());
    all.dedup_by(|a, b| a.0 == b.0);
    Ok(all)
}

/// Installers also put manuals, web links and uninstallers there.
fn is_program(name: &str, id: &str) -> bool {
    let (n, i) = (name.to_lowercase(), id.to_lowercase());
    let other = ["uninstall", "readme", "release notes", "documentation", "license", " website", " manual", "faqs"];
    !other.iter().any(|w| n.contains(w))
        && !i.starts_with("http")
        && ![".chm", ".txt", ".html", ".htm", ".url", ".pdf", ".rtf"].iter().any(|e| i.ends_with(e))
}

pub fn launch(what: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let r = unsafe { ShellExecuteW(None, windows_core::w!("open"), &HSTRING::from(what), None, None, SW_SHOWNORMAL) };
    if r.0 as usize <= 32 {
        log::warn!("could not start {what}: {}", r.0 as usize);
    }
    r.0 as usize > 32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manuals_are_no_programs() {
        assert!(is_program("Steam", "Valve.Steam.Client"));
        assert!(!is_program("Uninstall Steam", "x") && !is_program("7-Zip Help", "{6D80}\\7-Zip\\7-zip.chm"));
        assert!(!is_program("Visit us", "https://example.org"));
    }

    #[test]
    fn colors_end_up_multiplied() {
        let mut plain = [255, 200, 0, 128, 10, 10, 10, 255];
        multiply(&mut plain);
        assert_eq!(plain, [128, 100, 0, 128, 10, 10, 10, 255]);
        let before = plain;
        multiply(&mut plain);
        assert_eq!(plain, before);
    }

    #[test]
    fn finds_programs_with_icons() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let all = programs().unwrap();
        assert!(all.len() > 5, "{}", all.len());
        assert!(all.iter().take(8).filter(|a| load(&a.1, 48).is_ok()).count() > 4);
    }
}
