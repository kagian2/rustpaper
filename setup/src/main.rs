//! Installs RustPaper for the user who runs it, without an administrator's
//! rights, and takes it away again. The files to install are at the end of
//! this program, see [`pack`].
//!
//!     RustPaper-Setup.exe                 asks, then installs
//!     RustPaper-Setup.exe /S              without a question, for winget
//!     uninstall.exe [/S]                  removes it
//!     rustpaper-setup pack <folder> <to>  makes the setup out of a folder

#![windows_subsystem = "windows"]

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::{
    Foundation::*,
    System::{Com::*, LibraryLoader::GetModuleHandleW, Registry::*, Threading::*},
    UI::{Controls::*, Shell::*, WindowsAndMessaging::*},
};
use windows_core::{BOOL, HRESULT, HSTRING, Interface, PCWSTR, w};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MARK: &[u8; 8] = b"RPFILES1";
const EXE: &str = "rustpaper.exe";
const REMOVER: &str = "uninstall.exe";
/// All that is ever put there, and so all that is ever deleted.
const FILES: [&str; 6] = [EXE, "rustpaper_taskbar.dll", "rustfetch.exe", "README.md", "LICENSE", "THIRD-PARTY.md"];
const ENTRY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustPaper");
const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const LARGEST: u64 = 200 << 20;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let quiet = words.iter().any(|w| w.eq_ignore_ascii_case("/S") || w.eq_ignore_ascii_case("/silent"));
    let me = std::env::current_exe().unwrap_or_default();
    let remover = me.file_name().is_some_and(|n| n.eq_ignore_ascii_case(REMOVER));
    let done = match words[..] {
        ["pack", from, to] => pack(&me, from.as_ref(), to.as_ref()),
        // A copy elsewhere, as a running program cannot delete itself.
        ["remove", dir, data, ..] => remove(dir.as_ref(), data == "all", quiet),
        _ if remover => leave(&me, quiet),
        _ => install(&me, quiet),
    };
    if let Err(e) = done {
        if !quiet && words.first() != Some(&"pack") {
            let text = HSTRING::from(format!("{e:#}"));
            unsafe { MessageBoxW(None, &text, w!("RustPaper Setup"), MB_ICONERROR) };
        }
        std::process::exit(1);
    }
}

// ---- The files

/// This program, then each file as the length of its name, the name, its size
/// and itself, then where that began and the mark.
fn pack(me: &Path, from: &Path, to: &Path) -> Result<()> {
    let mut all = std::fs::read(me)?;
    ensure!(!all.ends_with(MARK), "this one is packed already");
    let start = all.len() as u64;
    for name in FILES {
        let data = std::fs::read(from.join(name)).with_context(|| format!("reading {name}"))?;
        all.extend((name.len() as u32).to_le_bytes());
        all.extend(name.as_bytes());
        all.extend((data.len() as u64).to_le_bytes());
        all.extend(data);
    }
    all.extend(start.to_le_bytes());
    all.extend(MARK);
    Ok(std::fs::write(to, all)?)
}

fn unpack(me: &Path) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let mut f = File::open(me)?;
    let end = f.seek(SeekFrom::End(0))?;
    let mut tail = [0; 16];
    f.seek(SeekFrom::End(-16))?;
    f.read_exact(&mut tail)?;
    ensure!(tail[8..] == *MARK, "this setup has no files in it, please download it again");
    let start = u64::from_le_bytes(tail[..8].try_into()?);
    ensure!(start < end && end - start < LARGEST, "this setup is damaged, please download it again");
    f.seek(SeekFrom::Start(start))?;
    let mut data = vec![0; (end - 16 - start) as usize];
    f.read_exact(&mut data)?;
    let (mut rest, mut all) = (&data[..], Vec::new());
    while !rest.is_empty() {
        let mut take = |n: usize| -> Result<&[u8]> {
            let (part, more) = rest.split_at_checked(n).context("this setup is damaged, please download it again")?;
            rest = more;
            Ok(part)
        };
        let n = u32::from_le_bytes(take(4)?.try_into()?) as usize;
        let name = take(n)?.to_vec();
        let name = FILES.into_iter().find(|f| f.as_bytes() == name).context("this setup is damaged, please download it again")?;
        let size = u64::from_le_bytes(take(8)?.try_into()?) as usize;
        all.push((name, take(size)?.to_vec()));
    }
    ensure!(all.len() == FILES.len(), "this setup is damaged, please download it again");
    Ok(all)
}

/// Windows lets a running program be renamed, not overwritten.
fn put(dir: &Path, files: &[(&str, Vec<u8>)]) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, data) in files {
        let (to, new) = (dir.join(name), dir.join(format!("{name}.new")));
        File::create(&new).and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all())).with_context(|| format!("{name} could not be written"))?;
        if to.exists() && std::fs::remove_file(&to).is_err() {
            let old = to.with_extension("old");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&to, &old).with_context(|| format!("{name} is in use"))?;
        }
        std::fs::rename(&new, &to)?;
    }
    Ok(())
}

// ---- Installing

fn known(folder: &windows_core::GUID) -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(folder, KF_FLAG_CREATE, None)?;
        let path = PathBuf::from(p.to_string()?);
        CoTaskMemFree(Some(p.0 as _));
        Ok(path)
    }
}

fn home() -> Result<PathBuf> {
    Ok(known(&FOLDERID_UserProgramFiles)?.join("RustPaper"))
}

fn link() -> Result<PathBuf> {
    Ok(known(&FOLDERID_Programs)?.join("RustPaper.lnk"))
}

fn install(me: &Path, quiet: bool) -> Result<()> {
    let files = unpack(me)?;
    let dir = home()?;
    // The one that runs as administrator lies elsewhere.
    let high = known(&FOLDERID_ProgramFiles)?.join("RustPaper").join(EXE);
    let there = dir.join(EXE).is_file() || high.is_file();
    let mut boot = !there;
    if !quiet {
        let (head, text, go) = if there {
            (format!("Update RustPaper to {VERSION}"), "Your settings and wallpapers stay as they are.", "Update")
        } else {
            (format!("Install RustPaper {VERSION}"), "It is only installed for you and needs no administrator. You can remove it at any time in Windows' settings.", "Install")
        };
        match ask(&head, text, go, if there { None } else { Some(("Start with Windows", true)) })? {
            Some(checked) => boot = checked,
            None => return Ok(()),
        }
    }
    stop()?;
    put(&dir, &files)?;
    // Without the files it is small, and all that is needed to go again.
    std::fs::copy(me, dir.join(REMOVER))?;
    cut(&dir.join(REMOVER))?;
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let exe = dir.join(EXE);
    shortcut(&exe, &link()?)?;
    enter(&dir)?;
    if boot && !there {
        value(RUN, w!("RustPaper"), &format!("\"{}\"", exe.display()))?;
    }
    if high.is_file() {
        let who = format!("{}\\{}", std::env::var("USERDOMAIN")?, std::env::var("USERNAME")?);
        ensure!(!who.contains('"'), "the name of the user is not usable");
        // It knows how to put itself there, and keeps whether it starts with Windows.
        let boots = String::from_utf8_lossy(&quietly(&system("schtasks.exe")?).args(["/query", "/tn", "RustPaper", "/xml"]).output()?.stdout).contains("<LogonTrigger>");
        let done = open(&exe, &format!("admin on \"{who}\"{}", if boots { " boot" } else { "" }), w!("runas"), true);
        if done.is_err() {
            // Nobody answered. The one from before goes on.
            open(&exe, "", w!("open"), false)?;
        }
        done.context("The files are ready, but Windows did not allow the change")?;
    }
    open(&exe, "", w!("open"), false)
}

/// Without the files at the end.
fn cut(file: &Path) -> Result<()> {
    let mut f = File::options().read(true).write(true).open(file)?;
    let mut tail = [0; 16];
    f.seek(SeekFrom::End(-16))?;
    f.read_exact(&mut tail)?;
    if tail[8..] == *MARK {
        f.set_len(u64::from_le_bytes(tail[..8].try_into()?))?;
    }
    Ok(())
}

fn quietly(program: &Path) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW.0);
    c
}

fn system(name: &str) -> Result<PathBuf> {
    Ok(known(&FOLDERID_System)?.join(name))
}

/// Ask the running RustPaper to end, so that it can put the taskbar back.
fn stop() -> Result<()> {
    let runs = || unsafe { FindWindowW(w!("RustPaperControl"), None) }.ok();
    let Some(window) = runs() else { return Ok(()) };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    let data = b"quit";
    let data = windows::Win32::System::DataExchange::COPYDATASTRUCT { dwData: 0, cbData: data.len() as u32, lpData: data.as_ptr() as _ };
    unsafe { SendMessageTimeoutW(window, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 5000, None) };
    let began = Instant::now();
    while runs().is_some() {
        ensure!(began.elapsed() < Duration::from_secs(90), "RustPaper is still running. Close it from its icon beside the clock, then try again.");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Its window is gone a moment before the program is.
    if let Ok(p) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        unsafe {
            WaitForSingleObject(p, 10_000);
            let _ = CloseHandle(p);
        }
    }
    Ok(())
}

fn open(exe: &Path, args: &str, how: PCWSTR, wait: bool) -> Result<()> {
    let (file, args) = (HSTRING::from(exe.as_os_str()), HSTRING::from(args));
    let folder = HSTRING::from(exe.parent().unwrap_or(exe).as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: how,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        lpDirectory: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)?;
        let mut code = 0;
        if wait {
            WaitForSingleObject(info.hProcess, 60_000);
            GetExitCodeProcess(info.hProcess, &mut code)?;
        }
        let _ = CloseHandle(info.hProcess);
        ensure!(code == 0, "it ended with {code}");
    }
    Ok(())
}

fn shortcut(exe: &Path, at: &Path) -> Result<()> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(exe.as_os_str()))?;
        l.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(exe).as_os_str()))?;
        l.SetDescription(w!("Wallpapers and the look of your desktop"))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(at.as_os_str()), true)?;
    }
    Ok(())
}

fn value(key: PCWSTR, name: PCWSTR, text: &str) -> Result<()> {
    let text = HSTRING::from(text);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0, Some(text.as_ptr() as _), (text.len() as u32 + 1) * 2).ok()? };
    Ok(())
}

/// What Windows' list of programs shows.
fn enter(dir: &Path) -> Result<()> {
    let at = |n: &str| dir.join(n).display().to_string();
    value(ENTRY, w!("DisplayName"), "RustPaper")?;
    value(ENTRY, w!("DisplayVersion"), VERSION)?;
    value(ENTRY, w!("Publisher"), "kagian2")?;
    value(ENTRY, w!("DisplayIcon"), &at(EXE))?;
    value(ENTRY, w!("InstallLocation"), &dir.display().to_string())?;
    value(ENTRY, w!("URLInfoAbout"), "https://github.com/kagian2/rustpaper")?;
    value(ENTRY, w!("UninstallString"), &format!("\"{}\"", at(REMOVER)))?;
    value(ENTRY, w!("QuietUninstallString"), &format!("\"{}\" /S", at(REMOVER)))?;
    let size: u64 = FILES.iter().filter_map(|f| Some(dir.join(f).metadata().ok()?.len())).sum();
    for (name, n) in [(w!("EstimatedSize"), (size >> 10) as u32), (w!("NoModify"), 1), (w!("NoRepair"), 1)] {
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_DWORD.0, Some(&n as *const u32 as _), 4).ok()? };
    }
    Ok(())
}

// ---- Leaving

fn leave(me: &Path, quiet: bool) -> Result<()> {
    let dir = me.parent().context("no folder")?;
    let mut data = false;
    if !quiet {
        match ask("Remove RustPaper", "Windows will look the way it did before.", "Remove", Some(("Also delete my settings and downloaded wallpapers", false)))? {
            Some(checked) => data = checked,
            None => return Ok(()),
        }
    }
    let copy = std::env::temp_dir().join(format!("rustpaper-remove-{}.exe", std::process::id()));
    std::fs::copy(me, &copy)?;
    quietly(&copy).arg("remove").arg(dir).arg(if data { "all" } else { "keep" }).args(quiet.then_some("/S")).spawn()?;
    Ok(())
}

fn remove(dir: &Path, data: bool, quiet: bool) -> Result<()> {
    ensure!(dir.join(REMOVER).is_file() && dir.ends_with("RustPaper"), "RustPaper is not there");
    stop()?;
    let high = known(&FOLDERID_ProgramFiles)?.join("RustPaper").join(EXE);
    if high.is_file() {
        bail!("RustPaper runs as administrator. Turn that off in its settings under Shortcuts first, then remove it.");
    }
    // Colors in other programs and the font of Windows. Only the font, if it
    // was changed, needs the question of Windows.
    let exe = dir.join(EXE);
    if exe.is_file() && open(&exe, "tidy", w!("open"), true).is_err() {
        let _ = open(&exe, "tidy", w!("runas"), true);
    }
    let began = Instant::now();
    clear(dir, || {
        std::thread::sleep(Duration::from_millis(200));
        began.elapsed() < Duration::from_secs(5)
    });
    let _ = std::fs::remove_file(link()?);
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, ENTRY);
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("RustPaper"));
    }
    if data {
        for f in [&FOLDERID_LocalAppData, &FOLDERID_RoamingAppData] {
            let _ = std::fs::remove_dir_all(known(f)?.join("RustPaper"));
        }
    }
    if !quiet {
        unsafe { MessageBoxW(None, w!("RustPaper is removed."), w!("RustPaper Setup"), MB_ICONINFORMATION) };
    }
    Ok(())
}

/// Only what was put there. Anything else in the folder keeps it.
fn clear(dir: &Path, mut again: impl FnMut() -> bool) {
    let mut names: Vec<String> = FILES.iter().chain([&REMOVER]).map(|f| f.to_string()).collect();
    names.extend(["rustpaper.old".into(), "rustpaper_taskbar.old".into(), "rustfetch.old".into()]);
    loop {
        // The remover that started this one takes a moment to end.
        names.retain(|n| dir.join(n).exists() && std::fs::remove_file(dir.join(n)).is_err());
        if names.is_empty() || !again() {
            break;
        }
    }
    let _ = std::fs::remove_dir(dir);
}

// ---- The question

/// One question with a button that does it. `None` if the user would rather
/// not, else whether the box was checked.
fn ask(head: &str, text: &str, go: &str, check: Option<(&str, bool)>) -> Result<Option<bool>> {
    let (head, text, go) = (HSTRING::from(head), HSTRING::from(text), HSTRING::from(go));
    let box_ = check.map(|c| HSTRING::from(c.0));
    let buttons = [TASKDIALOG_BUTTON { nButtonID: 100, pszButtonText: PCWSTR(go.as_ptr()) }];
    let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW;
    if check.is_some_and(|c| c.1) {
        flags |= TDF_VERIFICATION_FLAG_CHECKED;
    }
    extern "system" fn front(h: HWND, msg: TASKDIALOG_NOTIFICATIONS, _: WPARAM, _: LPARAM, _: isize) -> HRESULT {
        if msg == TDN_CREATED {
            let _ = unsafe { SetForegroundWindow(h) };
        }
        S_OK
    }
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hInstance: unsafe { GetModuleHandleW(None)? }.into(),
        dwFlags: flags,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("RustPaper Setup"),
        // winresource gives the icon this number.
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: PCWSTR(1 as _) },
        pszMainInstruction: PCWSTR(head.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: 1,
        pButtons: buttons.as_ptr(),
        nDefaultButton: 100,
        pszVerificationText: box_.as_ref().map_or(PCWSTR::null(), |b| PCWSTR(b.as_ptr())),
        pfCallback: Some(front),
        ..Default::default()
    };
    let (mut button, mut checked) = (0, BOOL(0));
    unsafe { TaskDialogIndirect(&config, Some(&mut button), None, Some(&mut checked))? };
    Ok((button == 100).then_some(checked.as_bool()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_and_unpacked() {
        let d = std::env::temp_dir().join(format!("rp-installer-{}", std::process::id()));
        let (from, to) = (d.join("from"), d.join("RustPaper"));
        std::fs::create_dir_all(&from).unwrap();
        for (i, f) in FILES.iter().enumerate() {
            std::fs::write(from.join(f), vec![i as u8; i * 1000]).unwrap();
        }
        let (me, out) = (d.join("me.exe"), d.join("setup.exe"));
        std::fs::write(&me, b"the program itself").unwrap();
        assert!(unpack(&me).is_err());
        pack(&me, &from, &out).unwrap();
        assert!(pack(&out, &from, &d.join("twice.exe")).is_err());
        let files = unpack(&out).unwrap();
        put(&to, &files).unwrap();
        // Again over the first, with one of them in use.
        let used = File::options().read(true).open(to.join(EXE)).unwrap();
        put(&to, &files).unwrap();
        drop(used);
        for f in FILES {
            assert_eq!(std::fs::read(to.join(f)).unwrap(), std::fs::read(from.join(f)).unwrap());
        }
        cut(&out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&me).unwrap());
        let mut bad = std::fs::read(&me).unwrap();
        bad.extend(u64::MAX.to_le_bytes());
        bad.extend(MARK);
        std::fs::write(&out, bad).unwrap();
        assert!(unpack(&out).is_err());
        // Something of the user's own is never deleted.
        std::fs::write(to.join("mine.txt"), "x").unwrap();
        clear(&to, || false);
        assert_eq!(std::fs::read_dir(&to).unwrap().flatten().map(|f| f.file_name()).collect::<Vec<_>>(), ["mine.txt"]);
        std::fs::remove_dir_all(d).unwrap();
    }
}
