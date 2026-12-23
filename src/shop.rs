//! A small browser window on MotionBGs. The site's own download buttons work
//! as usual; whatever video they save goes straight into the library. RustPaper
//! hosts and copies nothing itself.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::Win32::{
    Foundation::*,
    Graphics::Dwm::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, Interface, PWSTR, w};

use crate::{
    cmd::{self, Cmd},
    config::local_dir,
    render::web,
};

const SITE: &str = "motionbgs.com";
const TITLE: &str = "MotionBGs: downloads go to your library";

struct Shop {
    hwnd: HWND,
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
}

thread_local! {
    static SHOP: RefCell<Option<Shop>> = const { RefCell::new(None) };
}

pub fn dir() -> PathBuf {
    local_dir().join("downloads")
}

/// A readable title for a file saved from the site.
pub fn title(path: &Path) -> Option<String> {
    if path.parent()? != dir() {
        return None;
    }
    // "ichigo-bankai.3840x2160.mp4"
    let name = path.file_stem()?.to_str()?.split('.').next()?.replace(['-', '_'], " ");
    let mut letters = name.trim().chars();
    let first = letters.next()?;
    Some(first.to_uppercase().chain(letters).collect())
}

/// The host of an https address, or nothing.
fn on_site(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    host == SITE || host.strip_suffix(SITE).is_some_and(|h| h.ends_with('.'))
}

/// A safe file name if this is something RustPaper plays, never a program.
fn wanted(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let stem: String = path
        .file_stem()?
        .to_str()?
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '-' })
        .take(100)
        .collect();
    (["mp4", "webm", "gif", "jpg", "jpeg", "png", "webp"].contains(&ext.as_str()) && !stem.trim().is_empty())
        .then(|| format!("{}.{ext}", stem.trim()))
}

fn page(tag: &str) -> Result<HSTRING> {
    ensure!(tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "bad tag {tag:?}");
    Ok(if tag.is_empty() { format!("https://{SITE}/") } else { format!("https://{SITE}/tag:{tag}/") }.into())
}

/// Open the site, or bring it forward. UI thread only.
pub fn show(tag: &str) -> Result<()> {
    let url = page(tag)?;
    let open = SHOP.with_borrow(|s| s.as_ref().map(|s| (s.hwnd, s.view.clone())));
    unsafe {
        if let Some((hwnd, view)) = open {
            view.Navigate(&url)?;
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            return Ok(());
        }
        std::fs::create_dir_all(dir()).context("creating the download folder")?;
        let instance = GetModuleHandleW(None)?.into();
        let dpi = GetDpiForSystem() as i32;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("RustPaperShop"),
            &HSTRING::from(TITLE),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280 * dpi / 96,
            820 * dpi / 96,
            None,
            None,
            Some(instance),
            None,
        )?;
        let dark = 1i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let opened = (|| {
            // Its own profile: the site never shares one with the settings page.
            let controller = web::controller(&web::environment("shop")?, hwnd)?;
            let view = controller.CoreWebView2()?;
            web::lock_down(&view)?;
            view.Settings()?.SetIsWebMessageEnabled(false)?;
            guard(&view, hwnd)?;
            view.Navigate(&url)?;
            Ok(Shop { hwnd, controller, view })
        })();
        match opened {
            Ok(s) => {
                SHOP.set(Some(s));
                fit(hwnd);
                Ok(())
            }
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                Err(e)
            }
        }
    }
}

unsafe fn text(get: impl FnOnce(*mut PWSTR) -> windows_core::Result<()>) -> String {
    let mut s = PWSTR::null();
    if get(&mut s).is_ok() { take_pwstr(s) } else { String::new() }
}

/// Stay on the site, and only let wallpapers be saved.
unsafe fn guard(view: &ICoreWebView2, hwnd: HWND) -> Result<()> {
    unsafe {
        let mut token = 0;
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let url = text(|p| args.Uri(p));
                if !on_site(&url) {
                    log::info!("shop: not leaving for {url}");
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        // The download buttons want a new tab. Ads do too, but those lead elsewhere.
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|view, args| {
                let (Some(view), Some(args)) = (view, args) else { return Ok(()) };
                let url = text(|p| args.Uri(p));
                if on_site(&url) {
                    view.Navigate(&HSTRING::from(url))?;
                }
                args.SetHandled(true)
            })),
            &mut token,
        )?;
        let hwnd = hwnd.0 as isize;
        view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let op = args.DownloadOperation()?;
                let url = text(|p| op.Uri(p));
                let name = wanted(Path::new(&text(|p| args.ResultFilePath(p))));
                let Some(name) = name.filter(|_| on_site(&url)) else {
                    log::warn!("shop: refused a download from {url}");
                    return args.SetCancel(true);
                };
                let path = dir().join(name);
                args.SetResultFilePath(&HSTRING::from(path.as_os_str()))?;
                let mut token = 0;
                op.add_StateChanged(
                    &StateChangedEventHandler::create(Box::new(move |op, _| {
                        let Some(op) = op else { return Ok(()) };
                        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
                        op.State(&mut state)?;
                        if state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
                            let added = title(&path).unwrap_or_default();
                            log::info!("shop: saved {}", path.display());
                            let _ = SetWindowTextW(HWND(hwnd as _), &HSTRING::from(format!("Added {added} to your library")));
                            cmd::send(Cmd::Downloaded(vec![path.to_string_lossy().into_owned()]));
                        }
                        Ok(())
                    })),
                    &mut token,
                )
            })),
            &mut token,
        )?;
    }
    Ok(())
}

fn fit(hwnd: HWND) {
    SHOP.with_borrow(|s| {
        if let Some(s) = s {
            unsafe {
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                let _ = s.controller.SetBounds(r);
            }
        }
    });
}

pub extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => fit(hwnd),
            WM_DESTROY => {
                // Closing shuts this browser down completely.
                if let Some(s) = SHOP.take() {
                    let _ = s.controller.Close();
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_site_itself_counts() {
        assert!(on_site("https://motionbgs.com/tag:anime/"));
        assert!(on_site("https://cdn.motionbgs.com/x.mp4"));
        for bad in ["http://motionbgs.com/", "https://evilmotionbgs.com/", "https://motionbgs.com.evil.net/", "https://a.net/?motionbgs.com", "https://motionbgs.com@evil.net/"] {
            assert!(!on_site(bad), "{bad}");
        }
    }

    #[test]
    fn programs_are_never_saved() {
        assert_eq!(wanted(Path::new(r"C:\d\ichigo.3840x2160.mp4")).unwrap(), "ichigo.3840x2160.mp4");
        assert!(wanted(Path::new(r"C:\d\setup.exe")).is_none());
        assert!(wanted(Path::new(r"C:\d\a.mp4.scr")).is_none());
        assert!(page("../x").is_err());
    }

    #[test]
    fn titles_read_well() {
        assert_eq!(title(&dir().join("bmw-m4_rain.3840x2160.mp4")).unwrap(), "Bmw m4 rain");
        assert!(title(Path::new(r"C:\x\a.mp4")).is_none());
    }
}
