//! Keys while a program that runs as administrator is in front.
//!
//! Windows keeps those keys from normal programs, so Alt+Tab and the Windows
//! key would bring up what Windows itself has. If the user wants it, and says
//! yes to Windows' question once, a copy of this program is put where only
//! administrators can change it, with a task that starts it with their rights.
//! It does nothing but listen to the keys, only while such a program is in
//! front, and tells the RustPaper that runs normally which of them were meant
//! for it. It reads no settings, writes no files, and ends with RustPaper.

use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{
        Once,
        atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::{
    Foundation::*,
    Security::*,
    System::{SystemInformation::GetTickCount64, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::{HSTRING, PCWSTR, w};

use crate::{
    tap::{self, Say},
    ui,
};

const TASK: &str = "RustPaper keys";
/// On RustPaper's control window: which parts are on.
const PARTS: PCWSTR = w!("RustPaperKeys");
/// From the helper to that window. Like the numbers in it, this never changes.
pub const WM_SAID: u32 = WM_APP + 60;

/// This is the helper.
static HELPING: AtomicBool = AtomicBool::new(false);
/// The helper's: RustPaper's control window, and its process.
static MASTER: AtomicIsize = AtomicIsize::new(0);
static PROCESS: AtomicUsize = AtomicUsize::new(0);
/// The helper's: Alt+Tab goes on.
static ROUND: AtomicBool = AtomicBool::new(false);
/// When the helper began the last Alt+Tab.
static FAR: AtomicU64 = AtomicU64::new(0);

pub fn helping() -> bool {
    HELPING.load(SeqCst)
}

pub fn round() -> bool {
    ROUND.load(SeqCst)
}

fn master() -> HWND {
    HWND(MASTER.load(SeqCst) as _)
}

pub fn parts() -> usize {
    unsafe { GetPropW(master(), PARTS) }.0 as usize
}

/// Alt was let go where the helper does not look.
pub fn end() {
    ROUND.store(false, SeqCst);
}

/// Tell RustPaper.
pub fn pass(what: Say) {
    match what {
        Say::Begin(_) => ROUND.store(true, SeqCst),
        // A new press of Alt ends whatever RustPaper went on with by itself.
        Say::Ready | Say::Tell(crate::switcher::Word::Take | crate::switcher::Word::Close) => ROUND.store(false, SeqCst),
        _ => {}
    }
    unsafe {
        // It may put a window in front of this one.
        let _ = AllowSetForegroundWindow(PROCESS.load(SeqCst) as u32);
        let _ = PostMessageW(Some(master()), WM_SAID, WPARAM(what.number()), LPARAM(0));
    }
}

/// The helper said something.
pub fn said(number: usize) {
    if let Some(s) = Say::from(number) {
        if matches!(s, Say::Begin(_)) {
            FAR.store(unsafe { GetTickCount64() }, SeqCst);
        }
        if matches!(s, Say::Tell(crate::switcher::Word::Take | crate::switcher::Word::Close)) {
            near();
        }
        s.act();
    }
}

/// The keys of this Alt+Tab are the helper's to see, and it says when they
/// are let go. Not forever, should it be gone.
pub fn far() -> bool {
    let since = FAR.load(SeqCst);
    since != 0 && unsafe { GetTickCount64() } - since < 20_000
}

pub fn near() {
    FAR.store(0, SeqCst);
}

/// Whether the program in front has more rights than usual, so that only the
/// helper gets the keys. Asked for every key.
pub fn needed() -> bool {
    static LAST: AtomicIsize = AtomicIsize::new(0);
    static ANSWER: AtomicBool = AtomicBool::new(false);
    let front = unsafe { GetForegroundWindow() };
    if LAST.swap(front.0 as isize, SeqCst) != front.0 as isize {
        ANSWER.store(raised(front), SeqCst);
    }
    ANSWER.load(SeqCst)
}

fn raised(window: HWND) -> bool {
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(window, Some(&mut id));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return false };
        let answer = level(process).is_some_and(|l| l > 0x2000);
        let _ = CloseHandle(process);
        answer
    }
}

/// How much a process may do: 0x2000 is normal, 0x3000 an administrator.
pub fn level(process: HANDLE) -> Option<u32> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        // Aligned for the pointer it begins with.
        let mut room = [0u64; 16];
        let mut long = 0;
        let got = GetTokenInformation(token, TokenIntegrityLevel, Some(room.as_mut_ptr() as _), size_of_val(&room) as u32, &mut long);
        let _ = CloseHandle(token);
        got.ok()?;
        let label = &*(room.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        Some(*GetSidSubAuthority(label.Label.Sid, count.checked_sub(1)? as u32))
    }
}

/// `rustpaper guard`: the helper itself.
pub fn help() -> Result<()> {
    unsafe {
        // One that belongs to a RustPaper that just closed ends in a moment.
        let mutex = CreateMutexW(None, false, w!("RustPaper.Keys"))?;
        let got = WaitForSingleObject(mutex, 5000);
        ensure!(got == WAIT_OBJECT_0 || got == WAIT_ABANDONED, "another helper is running");
        let began = Instant::now();
        let window = loop {
            if let Ok(h) = FindWindowW(ui::CONTROL_CLASS, None) {
                break h;
            }
            ensure!(began.elapsed() < Duration::from_secs(10), "RustPaper is not running");
            std::thread::sleep(Duration::from_millis(100));
        };
        let mut id = 0;
        GetWindowThreadProcessId(window, Some(&mut id));
        let process = OpenProcess(PROCESS_SYNCHRONIZE, false, id)?.0 as usize;
        PROCESS.store(id as usize, SeqCst);
        MASTER.store(window.0 as isize, SeqCst);
        HELPING.store(true, SeqCst);
        std::thread::spawn(tap::listen);
        WaitForSingleObject(HANDLE(process as _), INFINITE);
    }
    Ok(())
}

pub fn folder() -> Result<PathBuf> {
    // From Windows and not from the environment, which anybody can change.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let text = path.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as _));
        Ok(PathBuf::from(text?).join("RustPaper"))
    }
}

fn copy() -> Result<PathBuf> {
    Ok(folder()?.join("rustpaper-keys.exe"))
}

pub fn installed() -> bool {
    copy().is_ok_and(|f| f.is_file())
}

pub fn tasks(with: &[&str]) -> Result<()> {
    tasks_say(with).map(drop)
}

pub fn tasks_say(with: &[&str]) -> Result<String> {
    const NO_WINDOW: u32 = 0x0800_0000;
    let done = Command::new(crate::admin::system("schtasks.exe")).args(with).creation_flags(NO_WINDOW).output()?;
    ensure!(done.status.success(), "schtasks: {}", String::from_utf8_lossy(&done.stderr).trim());
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// Settings changed, or RustPaper started.
pub fn configure() {
    static BEGIN: Once = Once::new();
    if helping() || crate::platform::tested() {
        return;
    }
    mark();
    if installed() {
        BEGIN.call_once(begin);
    }
}

/// Write down what is on, for the helper.
pub fn mark() {
    unsafe {
        if let Ok(h) = FindWindowW(ui::CONTROL_CLASS, None) {
            let mut id = 0;
            GetWindowThreadProcessId(h, Some(&mut id));
            if id == std::process::id() {
                let _ = SetPropW(h, PARTS, Some(HANDLE(tap::parts() as _)));
            }
        }
    }
}

fn begin() {
    // As an administrator itself, RustPaper gets every key.
    if level(unsafe { GetCurrentProcess() }).is_some_and(|l| l >= 0x3000) {
        return;
    }
    std::thread::spawn(|| match tasks(&["/run", "/tn", TASK]) {
        Ok(()) => log::debug!("keys: the helper was started"),
        Err(e) => log::warn!("keys: the helper did not start: {e:#}"),
    });
}

/// Turn it on or off. Windows asks the user, and this waits for the answer.
pub fn set(on: bool) -> Result<()> {
    let who = format!("{}\\{}", std::env::var("USERDOMAIN")?, std::env::var("USERNAME")?);
    elevated(&if on { format!("guard on \"{who}\"") } else { "guard off".into() })?;
    if on {
        begin();
    }
    Ok(())
}

/// Run this program once more, with an administrator's rights, and wait.
pub fn elevated(with: &str) -> Result<()> {
    unsafe {
        let exe = HSTRING::from(std::env::current_exe()?.as_os_str());
        let with = HSTRING::from(with);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(with.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        match ShellExecuteExW(&mut info) {
            // The user said no.
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => bail!("Nothing was changed, because Windows was told no"),
            r => r?,
        }
        WaitForSingleObject(info.hProcess, 30_000);
        let mut code = 1;
        GetExitCodeProcess(info.hProcess, &mut code)?;
        let _ = CloseHandle(info.hProcess);
        ensure!(code == 0, "Windows did not let RustPaper set this up");
    }
    Ok(())
}

/// `rustpaper guard on <user>`, with an administrator's rights.
pub fn install(user: &str) -> Result<()> {
    // Another one may be running from there.
    remove()?;
    let to = copy()?;
    std::fs::create_dir_all(folder()?)?;
    std::fs::copy(std::env::current_exe()?, &to).context("the copy")?;
    let file = folder()?.join("keys.xml");
    let text: Vec<u8> = [0xFEFF].into_iter().chain(task(user, &to.to_string_lossy()).encode_utf16()).flat_map(u16::to_le_bytes).collect();
    std::fs::write(&file, text)?;
    let made = tasks(&["/create", "/f", "/tn", TASK, "/xml", &file.to_string_lossy()]);
    let _ = std::fs::remove_file(file);
    if made.is_err() {
        let _ = std::fs::remove_file(to);
    }
    made
}

/// `rustpaper guard off`
pub fn remove() -> Result<()> {
    let _ = tasks(&["/end", "/tn", TASK]);
    let _ = tasks(&["/delete", "/f", "/tn", TASK]);
    let file = copy()?;
    let began = Instant::now();
    while file.exists() && std::fs::remove_file(&file).is_err() {
        ensure!(began.elapsed() < Duration::from_secs(5), "{} is in use", file.display());
        std::thread::sleep(Duration::from_millis(100));
    }
    // Only if nothing else is in there.
    let _ = std::fs::remove_dir(folder()?);
    Ok(())
}

pub fn safe(t: &str) -> String {
    t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn task(user: &str, exe: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Lets RustPaper's Alt+Tab and Start menu open while a program that runs as administrator is in front.</Description></RegistrationInfo>
  <Principals><Principal id="Author"><UserId>{}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{}"</Command><Arguments>guard</Arguments></Exec></Actions>
</Task>"#,
        safe(user),
        safe(exe)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_who_is_an_administrator() {
        let mine = level(unsafe { GetCurrentProcess() }).unwrap();
        assert!((0x1000..=0x4000).contains(&mine), "{mine:x}");
    }

    #[test]
    fn the_task_is_sound() {
        let t = task("PC\\Tom & Jerry", r"C:\Program Files\RustPaper\rustpaper-keys.exe");
        assert!(t.contains("Tom &amp; Jerry") && t.contains(r#"<Command>"C:\Program Files\RustPaper\rustpaper-keys.exe"</Command>"#));
    }
}
