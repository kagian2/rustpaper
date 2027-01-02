//! RustPaper with an administrator's rights, if the user wants that.
//!
//! Windows keeps normal programs away from the windows and keys of those that
//! run as administrator. With the same rights RustPaper works with them like
//! with any other. Two rules keep that from being a way in for others:
//! - The program and all code it loads or runs is in a folder that only
//!   administrators can change, not where it was downloaded to.
//! - What it opens for the user is started by Explorer, with normal rights.

use std::{
    path::PathBuf,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::*,
    Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW},
    System::{Com::*, LibraryLoader::*, Threading::*, Variant::VARIANT},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BSTR, HSTRING, Interface, PCWSTR, w};

use crate::{config::local_dir, guard, platform};

const TASK: &str = "RustPaper";
const EXE: &str = "rustpaper.exe";
const DLL: &str = "rustpaper_taskbar.dll";
pub const FETCH: &str = "rustfetch.exe";
/// In our folder: where the program was before.
const FROM: &str = "from.txt";

/// When this RustPaper has ended, the one in the other place goes on.
pub static SWITCH: AtomicBool = AtomicBool::new(false);

/// Whether this process has an administrator's rights.
pub fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| guard::level(unsafe { GetCurrentProcess() }).is_some_and(|l| l >= 0x3000));
    *ON
}

pub fn folder() -> Result<PathBuf> {
    guard::folder()
}

pub fn installed() -> bool {
    folder().is_ok_and(|f| f.join(EXE).is_file())
}

/// Where to keep files whose code runs in this process or for it.
pub fn code_dir() -> Result<PathBuf> {
    if !on() {
        return Ok(local_dir());
    }
    let dir = folder()?.join("run");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// First thing in the program: only code from Windows and from our own folder,
/// whatever the user's environment says.
pub fn begin() {
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
        if !on() {
            return;
        }
        // These could name another browser to run.
        let odd: Vec<_> = std::env::vars_os().map(|v| v.0).filter(|k| k.to_string_lossy().to_uppercase().starts_with("WEBVIEW2_")).collect();
        for k in odd {
            std::env::remove_var(k);
        }
        // What Explorer and our part in it say to our windows, and commands
        // from a second copy. Windows would drop them all.
        let known = [w!("TaskbarCreated"), w!("SHELLHOOK")].map(|m| RegisterWindowMessageW(m));
        for m in known.into_iter().chain([WM_COPYDATA, WM_APP + 1, WM_APP + 5]) {
            if let Err(e) = ChangeWindowMessageFilter(m, MSGFLT_ADD) {
                log::warn!("message {m:#x}: {e}");
            }
        }
    }
}

/// Let normal programs talk to a window that stands in for one of Windows'.
pub fn open_window(hwnd: HWND) {
    if on() {
        for m in WM_USER..WM_USER + 0x700 {
            let _ = unsafe { ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None) };
        }
    }
}

/// Have Explorer start something, so it gets the user's normal rights.
pub fn start_normal(file: &str, args: &str, folder: &str, verb: &str) -> Result<()> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let mut hwnd = 0;
        let desktop = windows.FindWindowSW(&VARIANT::from(0i32), &VARIANT::default(), SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
        let browser: IShellBrowser = desktop.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
        let background: IDispatch = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = background.cast::<IShellFolderViewDual>()?.Application()?.cast()?;
        let text = |t: &str| VARIANT::from(BSTR::from(t));
        shell.ShellExecute(&BSTR::from(file), &text(args), &text(folder), &text(verb), &VARIANT::from(SW_SHOWNORMAL.0))?;
        Ok(())
    }
}

/// Ask Windows for the rights and set it up, or take it all back. Waits for
/// the user. Afterwards RustPaper has to start again.
pub fn set(to: bool) -> Result<()> {
    if to == on() {
        return Ok(());
    }
    if to {
        let who = format!("{}\\{}", std::env::var("USERDOMAIN")?, std::env::var("USERNAME")?);
        let boot = if platform::autostart() { "boot" } else { "no" };
        guard::elevated(&format!("admin on \"{who}\" {boot}"))?;
        // The task does that from now on.
        platform::set_autostart(false)?;
    } else {
        let boot = autostart();
        let from = std::fs::read_to_string(folder()?.join(FROM)).unwrap_or_default();
        remove()?;
        if boot && std::path::Path::new(&from).is_file() {
            platform::set_run(&from)?;
        }
        FORMER.set(from).ok();
    }
    SWITCH.store(true, SeqCst);
    Ok(())
}

static FORMER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Go on as the other one. This one has ended but for its process.
pub fn switch() -> Result<()> {
    match FORMER.get() {
        Some(from) => start_normal(from, "", "", "open"),
        None => run(),
    }
}

/// Start the installed RustPaper.
pub fn run() -> Result<()> {
    guard::tasks(&["/run", "/tn", TASK])
}

/// `rustpaper admin on <user> <boot>`, with an administrator's rights.
pub fn install(user: &str, boot: bool) -> Result<()> {
    ensure!(on(), "this needs an administrator");
    // The helper for the keys has nothing left to do.
    let _ = guard::remove();
    let (dir, me) = (folder()?, std::env::current_exe()?);
    std::fs::create_dir_all(&dir)?;
    for (from, to) in [(me.clone(), EXE), (me.with_file_name(DLL), DLL), (me.with_file_name(FETCH), FETCH)] {
        // Only a command for terminals, which copies made by hand may lack.
        if to == FETCH && !from.is_file() {
            continue;
        }
        let to = dir.join(to);
        // One that runs can be renamed, not overwritten.
        let old = to.with_extension("old");
        let _ = std::fs::remove_file(&old);
        if to.exists() {
            std::fs::rename(&to, &old)?;
        }
        std::fs::copy(&from, &to).with_context(|| format!("{} could not be copied", from.display()))?;
    }
    if me.parent() != Some(&dir) {
        std::fs::write(dir.join(FROM), me.to_string_lossy().as_bytes())?;
    }
    let made = plan(user, boot);
    if made.is_err() {
        let _ = std::fs::remove_file(dir.join(EXE));
    }
    made
}

fn plan(user: &str, boot: bool) -> Result<()> {
    let dir = folder()?;
    let file = dir.join("task.xml");
    let text = task(user, &dir.join(EXE).to_string_lossy(), boot);
    std::fs::write(&file, [0xFEFF].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect::<Vec<u8>>())?;
    let made = guard::tasks(&["/create", "/f", "/tn", TASK, "/xml", &file.to_string_lossy()]);
    let _ = std::fs::remove_file(file);
    BOOT.store(boot, SeqCst);
    made
}

static BOOT: LazyLock<AtomicBool> = LazyLock::new(|| {
    let text = guard::tasks_say(&["/query", "/tn", TASK, "/xml"]).unwrap_or_default();
    AtomicBool::new(text.contains("<LogonTrigger>"))
});

/// Whether Windows starts it when the user signs in.
pub fn autostart() -> bool {
    BOOT.load(SeqCst)
}

pub fn set_autostart(boot: bool) -> Result<()> {
    plan(&format!("{}\\{}", std::env::var("USERDOMAIN")?, std::env::var("USERNAME")?), boot)
}

fn remove() -> Result<()> {
    ensure!(on(), "this needs an administrator");
    guard::tasks(&["/delete", "/f", "/tn", TASK])?;
    let dir = folder()?;
    let _ = std::fs::remove_dir_all(dir.join("run"));
    for name in [EXE, DLL, FETCH, FROM] {
        let file = dir.join(name);
        // The one that runs right now is renamed, so it no longer counts as
        // installed, and goes when Windows starts again.
        if file.exists() && std::fs::remove_file(&file).is_err() {
            let old = file.with_extension("old");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&file, &old)?;
            unsafe { MoveFileExW(&HSTRING::from(old.as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT)? };
        }
    }
    Ok(())
}

/// Somebody started the downloaded copy, but the installed one is wanted.
/// True if that runs now, or did already.
pub fn hand_over() -> bool {
    if on() || !installed() || std::env::var_os("RUSTPAPER_HOME").is_some() {
        return false;
    }
    let there = || unsafe { FindWindowW(crate::ui::CONTROL_CLASS, None) }.is_ok();
    if there() {
        return true;
    }
    if let Err(e) = run() {
        log::warn!("the installed copy did not start: {e:#}");
        return false;
    }
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(10) {
        if there() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// A program that is part of Windows, by its full path.
pub fn system(name: &str) -> PathBuf {
    let mut dir = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut dir)) } as usize;
    PathBuf::from(String::from_utf16_lossy(&dir[..n])).join(name)
}

fn task(user: &str, exe: &str, boot: bool) -> String {
    let user = guard::safe(user);
    let trigger = if boot { format!("<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>") } else { String::new() };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts RustPaper as administrator, so that it works with every window.</Description></RegistrationInfo>
  {trigger}
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{}"</Command></Exec></Actions>
</Task>"#,
        guard::safe(exe)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_is_sound() {
        let t = task("PC\\Tom & Jerry", r"C:\Program Files\RustPaper\rustpaper.exe", true);
        assert!(t.contains("Tom &amp; Jerry") && t.contains("<LogonTrigger>") && t.contains(r#"<Command>"C:\Program Files\RustPaper\rustpaper.exe"</Command>"#));
        assert!(!task("a", "b", false).contains("Trigger"));
    }

    /// Opens a Notepad through Explorer and says which rights it has.
    #[test]
    #[ignore]
    fn starts_with_normal_rights() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        start_normal(&system("cmd.exe").to_string_lossy(), "/c whoami /groups > \"%TEMP%\\rp_rights.txt\"", "", "open").unwrap();
    }
}
