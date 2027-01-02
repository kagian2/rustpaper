//! How much each folder holds, in Explorer's Size column. Explorer asks
//! through our library in it, see `taskbar/src/sizes.rs`; `index.rs` knows.

use std::{
    path::PathBuf,
    sync::{
        Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::*, Threading::GetCurrentThreadId},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, PCWSTR, s, w};

use crate::{files, index, platform, shell};

/// Explorer's library looks for a window of this class.
const CLASS: PCWSTR = w!("RustPaperSizes");
const MARK: usize = 0x5250_535A;

static ON: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);

pub fn configure(on: bool) {
    static START: Once = Once::new();
    let was = ON.swap(on, SeqCst);
    if on {
        START.call_once(|| platform::keep("folder sizes", run, || {}));
    }
    if was != on {
        let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA
        && let Some(d) = unsafe { (lp.0 as *const COPYDATASTRUCT).as_ref() }
        && d.dwData == MARK
        && !d.lpData.is_null()
        && d.cbData < 65536
    {
        let text = unsafe { std::slice::from_raw_parts(d.lpData as *const u16, d.cbData as usize / 2) };
        // One more, as 0 is no answer.
        return LRESULT(index::size(&PathBuf::from(String::from_utf16_lossy(text))).map_or(0, |n| n as isize + 1));
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn ears() -> Result<HWND> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: CLASS, ..Default::default() });
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, CLASS, WS_POPUP, 0, 0, 0, 0, None, None, Some(me), None)?;
        let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
        Ok(h)
    }
}

/// It only has to get in; what it changes there stays until Explorer ends,
/// and does nothing while this window is gone.
struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

fn hook(library: HMODULE, thread: u32) -> Result<Hook> {
    unsafe {
        let enter = GetProcAddress(library, s!("sizes")).context("a damaged library")?;
        let enter: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(enter);
        let h = Hook(SetWindowsHookExW(WH_GETMESSAGE, Some(enter), Some(library.into()), thread)?);
        let _ = PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0));
        Ok(h)
    }
}

/// Lists that are open show what is new.
fn refresh() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

fn run() -> Result<()> {
    THREAD.store(unsafe { GetCurrentThreadId() }, SeqCst);
    let mut window = None;
    let mut folders: Option<files::Folders<Hook>> = None;
    let mut library = HMODULE::default();
    loop {
        if ON.load(SeqCst) != window.is_some() {
            if let Some(w) = window.take() {
                let _ = unsafe { DestroyWindow(w) };
                folders = None;
                refresh();
            } else {
                if library.is_invalid() {
                    // It stays: Explorer uses it as well.
                    library = unsafe { LoadLibraryW(&HSTRING::from(shell::library()?.as_os_str()))? };
                }
                window = Some(ears()?);
                folders = Some(files::Folders::new());
            }
        }
        if let Some(f) = &mut folders {
            f.follow(|t| hook(library, t));
        }
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
        platform::rest(u32::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::{Graphics::Gdi::*, Storage::Xps::*, System::Com::*};

    /// Explorer's list in a window of ours on the second monitor, with our
    /// library in this process: `cargo test -- --ignored sizes_in_a_list`.
    /// Needs `cargo build -p rustpaper-taskbar`.
    #[test]
    #[ignore]
    fn sizes_in_a_list() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
            let dir = std::env::temp_dir().join("rustpaper-sizes");
            let _ = std::fs::remove_dir_all(&dir);
            for (name, kb) in [("large", 9000), ("middle", 1200), ("small", 3), ("empty", 0)] {
                std::fs::create_dir_all(dir.join(name).join("in it")).unwrap();
                std::fs::write(dir.join(name).join("in it/a.bin"), vec![1; kb * 1024]).unwrap();
            }
            std::fs::write(dir.join("file.bin"), vec![1; 2 << 20]).unwrap();
            // Counted before, as if the index knew them.
            if std::env::var("RP_LATE").is_err() {
                let _ = ["large", "middle", "small", "empty"].map(|n| index::size(&dir.join(n)));
                std::thread::sleep(Duration::from_millis(300));
            }
            let shots = std::env::var("RP_SHOTS").unwrap();
            let dll = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("rustpaper_taskbar.dll");
            let lib = LoadLibraryW(&HSTRING::from(dll.as_os_str())).unwrap();
            let enter: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(GetProcAddress(lib, s!("sizes")).unwrap());
            let _ears = ears().unwrap();
            LoadLibraryW(w!("explorerframe.dll")).unwrap();
            enter(0, WPARAM(0), LPARAM(0));
            let h = CreateWindowExW(WS_EX_NOACTIVATE, w!("STATIC"), w!("sizes"), WS_POPUP | WS_VISIBLE, 2100, 200, 900, 360, None, None, None, None).unwrap();
            let b: IExplorerBrowser = CoCreateInstance(&ExplorerBrowser, None, CLSCTX_INPROC_SERVER).unwrap();
            let look = FOLDERSETTINGS { ViewMode: FVM_DETAILS.0 as u32, fFlags: 0 };
            b.Initialize(h, &RECT { left: 0, top: 0, right: 900, bottom: 360 }, Some(&look)).unwrap();
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None).unwrap();
            b.BrowseToObject(&item, 0).unwrap();
            let pump = |ms| {
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(ms) {
                    let mut m = MSG::default();
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            pump(2500);
            let view: IFolderView2 = b.GetCurrentView().unwrap();
            let size = PROPERTYKEY { fmtid: windows_core::GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
            view.SetSortColumns(&[SORTCOLUMN { propkey: size, direction: SORT_DESCENDING }]).unwrap();
            pump(1200);
            let names: Vec<String> = (0..view.ItemCount(SVGIO_ALLVIEW).unwrap())
                .map(|i| {
                    let item: IShellItem = view.GetItem(i).unwrap();
                    item.GetDisplayName(SIGDN_NORMALDISPLAY).unwrap().to_string().unwrap()
                })
                .collect();
            let screen = GetDC(None);
            let (dc, map) = (CreateCompatibleDC(Some(screen)), CreateCompatibleBitmap(screen, 900, 360));
            SelectObject(dc, map.into());
            let _ = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2));
            let mut info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: 900, biHeight: -360, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let mut px = vec![0u8; 900 * 360 * 4];
            GetDIBits(dc, map, 0, 360, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
            px.chunks_exact_mut(4).for_each(|p| {
                p.swap(0, 2);
                p[3] = 255;
            });
            image::RgbaImage::from_raw(900, 360, px).unwrap().save(format!("{shots}/sizes.png")).unwrap();
            b.Destroy().unwrap();
            DestroyWindow(h).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            println!("{names:?}");
            // Files come first when the largest do, as in Windows.
            assert_eq!(names, ["file.bin", "large", "middle", "small", "empty"]);
        }
    }
}
