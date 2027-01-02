//! Icons and names of programs, as Windows itself shows them.

use anyhow::{Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Storage::{
        EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_Link_TargetParsingPath},
        Packaging::Appx::GetApplicationUserModelId,
    },
    System::{Com::{StructuredStorage::PropVariantToStringAlloc, *}, Threading::*},
    UI::{
        Shell::{PropertiesSystem::*, *},
        WindowsAndMessaging::GetWindowThreadProcessId,
    },
};
use windows_core::{HSTRING, PWSTR};

use crate::{games, pack};

/// Pixels as BGRA, already multiplied with their alpha.
pub struct Icon {
    pub px: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// The icon of a file, or of `shell:AppsFolder\<id>`, in the chosen style.
/// Takes a while.
pub fn load(of: &str, size: i32) -> Result<Icon> {
    if games::is(of) {
        return games::icon(of, size);
    }
    pack::dress(of, size, || original(of, size))
}

/// What Windows calls it.
pub fn title(of: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(of), None).ok()?;
        let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let text = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as _));
        text
    }
}

/// The icon a program comes with.
pub fn original(of: &str, size: i32) -> Result<Icon> {
    let icon = read(of, size)?;
    // Better a little soft than tiny in a box.
    if size > 48 && framed(&icon) { read(of, 48) } else { Ok(icon) }
}

/// Windows puts icons that are too small for a size into a faint frame.
fn framed(i: &Icon) -> bool {
    let alpha = |x: u32, y: u32| i.px[((y * i.w + x) * 4 + 3) as usize];
    i.w > 16 && i.h > 16 && (0x10..0x60).contains(&alpha(i.w / 2, 0)) && alpha(i.w / 2, 3) == 0 && (0x10..0x60).contains(&alpha(0, i.h / 2)) && alpha(3, i.h / 2) == 0
}

/// What is in a file, as far as Windows can show it, or else its icon.
pub fn preview(of: &str, size: i32) -> Result<Icon> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(of), None)?;
        let Ok(bitmap) = item.GetImage(SIZE { cx: size, cy: size }, SIIGBF_THUMBNAILONLY) else { return load(of, size) };
        let icon = pixels(bitmap, 512);
        let _ = DeleteObject(bitmap.into());
        icon
    }
}

fn read(of: &str, size: i32) -> Result<Icon> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(of), None)?;
        // Without scaling up, Windows puts small icons into a frame.
        let image = || item.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK | SIIGBF_SCALEUP);
        let mut bitmap = image();
        // While another thread reads the same one.
        for wait in [5, 20, 80, 300] {
            if bitmap.as_ref().is_err_and(|e| e.code() == windows_core::HRESULT(0x8000000Au32 as i32)) {
                std::thread::sleep(std::time::Duration::from_millis(wait));
                bitmap = image();
            }
        }
        let bitmap = bitmap?;
        let icon = pixels(bitmap, 512);
        let _ = DeleteObject(bitmap.into());
        icon
    }
}

/// `most`: how wide or high it may be.
pub unsafe fn pixels(bitmap: HBITMAP, most: u32) -> Result<Icon> {
    unsafe {
        let mut b = BITMAP::default();
        ensure!(GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _)) != 0, "no bitmap");
        let (w, h) = (b.bmWidth, b.bmHeight.abs());
        ensure!((1..=most as i32).contains(&w) && (1..=most as i32).contains(&h), "odd size");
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

/// Whether this program only runs others, which then have a face of their own:
/// Minecraft is Java.
pub fn hosts(file: &str) -> bool {
    let f = file.to_lowercase();
    ["\\javaw.exe", "\\java.exe", "\\pythonw.exe", "\\python.exe"].iter().any(|e| f.ends_with(e))
}

/// The large icon a window gives itself.
pub fn of_window(window: HWND) -> Option<Icon> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let mut icon = 0usize;
        // The program may hang.
        SendMessageTimeoutW(window, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut icon));
        if icon == 0 {
            icon = GetClassLongPtrW(window, GCLP_HICON);
        }
        let mut info = ICONINFO::default();
        GetIconInfo(HICON(icon as _), &mut info).ok()?;
        let icon = pixels(info.hbmColor, 512).ok();
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        icon.map(pack::treat)
    }
}

/// What to give to [`load`] for the program behind a window.
pub fn source(window: HWND) -> Option<String> {
    let id = id(window);
    // Only Store apps have a `!` in there, others may use an id that leads nowhere.
    if id.contains('!') {
        return Some(format!("shell:AppsFolder\\{id}"));
    }
    program(window)
}

/// What a window says it belongs to, which is often nothing.
fn id(window: HWND) -> String {
    let read = || -> windows_core::Result<String> {
        unsafe {
            let store: IPropertyStore = SHGetPropertyStoreForWindow(window)?;
            let value = store.GetValue(&PKEY_AppUserModel_ID)?;
            let text = PropVariantToStringAlloc(&value)?;
            let id = text.to_string().unwrap_or_default();
            CoTaskMemFree(Some(text.0 as _));
            Ok(id)
        }
    };
    read().unwrap_or_default()
}

/// Whose window it is: the name Windows has for the program, if it has one,
/// and its path.
pub fn identity(window: HWND) -> (String, String) {
    let mut name = id(window);
    if name.is_empty() {
        // Newer programs of Windows, like Notepad, only have it as a whole.
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let (mut text, mut n) = ([0u16; 256], 256);
                if GetApplicationUserModelId(process, &mut n, Some(PWSTR(text.as_mut_ptr()))).is_ok() {
                    name = String::from_utf16_lossy(&text[..(n as usize).saturating_sub(1)]);
                }
                let _ = CloseHandle(process);
            }
        }
    }
    (name, program(window).unwrap_or_default())
}

/// Without the empty edge that some icons have and others do not, so that all
/// look equally large. Stays a square.
pub fn trim(icon: Icon) -> Icon {
    let (w, h) = (icon.w as usize, icon.h as usize);
    let seen = |x: usize, y: usize| icon.px[(y * w + x) * 4 + 3] > 16;
    let rows: Vec<usize> = (0..h).filter(|y| (0..w).any(|x| seen(x, *y))).collect();
    let columns: Vec<usize> = (0..w).filter(|x| (0..h).any(|y| seen(*x, y))).collect();
    let (Some(t), Some(b), Some(l), Some(r)) = (rows.first(), rows.last(), columns.first(), columns.last()) else { return icon };
    let size = (b - t).max(r - l) + 1;
    // Small ones are meant to be; nothing gets more than this larger.
    let size = size.max(w.min(h) * 3 / 4);
    if size >= w.min(h) {
        return icon;
    }
    let left = ((l + r + 1).saturating_sub(size) / 2).min(w - size);
    let top = ((t + b + 1).saturating_sub(size) / 2).min(h - size);
    let px = (top..top + size).flat_map(|y| icon.px[(y * w + left) * 4..(y * w + left + size) * 4].iter().copied()).collect();
    Icon { px, w: size as u32, h: size as u32 }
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

/// Start a program, or open what else Windows knows. On a thread of its own,
/// as Windows may take long, or ask the user first.
pub fn launch(what: &str) {
    start(what, "", windows_core::w!("open"));
}

/// The same as administrator; Windows asks for that.
pub fn launch_as_admin(what: &str) {
    start(what, "", windows_core::w!("runas"));
}

pub fn start(what: &str, with: &str, how: windows_core::PCWSTR) {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
    // While we are in front, so the new program may be too.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let (id, how) = (what.to_string(), how.0 as usize);
    let (what, with) = games::command(what).unwrap_or_else(|| (what.to_string(), with.to_string()));
    crate::load::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (file, args) = (HSTRING::from(&what), HSTRING::from(&with));
        // Many programs look for their files where they were started.
        let path = std::path::Path::new(&what);
        let folder = path.parent().filter(|_| path.is_absolute() && !what.to_lowercase().ends_with(".lnk")).map(HSTRING::from).unwrap_or_default();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // Without this Windows goes on in the background, and gives up on
            // the program when this thread ends.
            fMask: SEE_MASK_NOASYNC,
            lpVerb: windows_core::PCWSTR(how as _),
            lpFile: windows_core::PCWSTR(file.as_ptr()),
            lpParameters: windows_core::PCWSTR(args.as_ptr()),
            lpDirectory: if folder.is_empty() { windows_core::PCWSTR::null() } else { windows_core::PCWSTR(folder.as_ptr()) },
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _rush = crate::platform::Rush::new();
        if crate::admin::on() {
            // Not with our rights, unless Windows asks the user first.
            match crate::admin::start_normal(&what, &with, &folder.to_string(), &info.lpVerb.to_string().unwrap_or_default()) {
                Ok(()) => {
                    log::debug!("started {what}");
                    games::started(&id);
                }
                Err(e) => log::warn!("could not start {what}: {e:#}"),
            }
            return;
        }
        match ShellExecuteExW(&mut info) {
            Ok(()) => {
                log::debug!("started {what}");
                games::started(&id);
            }
            // The user said no.
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {}
            Err(e) => log::warn!("could not start {what}: {e}"),
        }
    });
}

/// The file behind an entry of the Start menu. Store apps have none.
pub fn target(of: &str) -> Option<String> {
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(of), None).ok()?;
        let text = item.GetString(&PKEY_Link_TargetParsingPath).ok()?;
        let path = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as _));
        path.filter(|p| !p.is_empty())
    }
}

/// End the program behind a window at once, as the Task Manager does.
pub fn end(window: isize) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn other(h: HWND, out: LPARAM) -> windows_core::BOOL {
        unsafe {
            let (frame, found) = &mut *(out.0 as *mut (u32, u32));
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != *frame {
                *found = pid;
            }
            (pid == *frame).into()
        }
    }
    let h = HWND(window as _);
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let file = program(h).unwrap_or_default().to_lowercase();
        if file.ends_with(r"\applicationframehost.exe") {
            // Windows lends Store apps this frame; the app itself is inside.
            let mut look = (pid, 0);
            let _ = EnumChildWindows(Some(h), Some(other), LPARAM(&mut look as *mut _ as isize));
            pid = look.1;
        }
        // The desktop and the taskbar live in Explorer too.
        if pid == 0 || pid == GetCurrentProcessId() || file.ends_with(r"\explorer.exe") {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            return;
        }
        let ended = OpenProcess(PROCESS_TERMINATE, false, pid).and_then(|p| {
            let r = TerminateProcess(p, 1);
            let _ = CloseHandle(p);
            r
        });
        if let Err(e) = ended {
            log::warn!("could not end {file}: {e}");
        }
    }
}

/// Show the file in its folder.
pub fn reveal(file: &str) {
    let file = file.to_string();
    crate::load::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let item = ILCreateFromPathW(&HSTRING::from(&file));
        if !item.is_null() {
            let _ = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
        }
    });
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
    fn empty_edges_go() {
        let mut px = vec![0u8; 100 * 100 * 4];
        for (x, y) in (10..90).flat_map(|x| (12..88).map(move |y| (x, y))) {
            px[(y * 100 + x) * 4 + 3] = 255;
        }
        let i = trim(Icon { px, w: 100, h: 100 });
        assert_eq!((i.w, i.h, i.px.len(), i.px[3], i.px[2 * 80 * 4 + 3]), (80, 80, 80 * 80 * 4, 0, 255));
        assert_eq!(trim(Icon { px: vec![255; 16], w: 2, h: 2 }).w, 2);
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
