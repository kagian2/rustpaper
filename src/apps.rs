//! The programs RustPaper takes over from, and taking them off this PC when
//! their owner asks for it.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use windows::{
    ApplicationModel::Package,
    Management::Deployment::PackageManager,
    Win32::{
        Foundation::ERROR_SUCCESS,
        Storage::EnhancedStorage::{PKEY_FileDescription, PKEY_Link_Arguments, PKEY_Link_TargetParsingPath},
        System::{Com::*, Registry::*},
        UI::{Shell::{IShellItem2, SHCreateItemFromParsingName, ShellExecuteW}, WindowsAndMessaging::SW_SHOWNORMAL},
    },
};
use windows_core::{HSTRING, PCWSTR, PWSTR, w};

use crate::{
    cmd::{self, Cmd},
    icons,
    platform::wide,
    shop, switcher,
};

/// How a program leaves.
#[derive(Clone)]
enum Way {
    /// Its own uninstaller.
    Run(String),
    Steam,
    /// The full name of a Store package.
    Store(String),
}

#[derive(Clone, Serialize)]
pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    /// `asked` once its uninstaller is on its way.
    pub asked: bool,
    #[serde(skip)]
    way: Way,
}

/// Name here, display name of its uninstaller, name of its Store package.
const KNOWN: [(&str, &str, &str, &str); 3] = [
    ("lively", "Lively Wallpaper", "Lively Wallpaper", "rocksdanister.LivelyWallpaper"),
    ("engine", "Wallpaper Engine", "Wallpaper Engine", ""),
    ("translucent", "TranslucentTB", "TranslucentTB", "TranslucentTB"),
];

static FOUND: Mutex<(Vec<App>, Option<Instant>)> = Mutex::new((Vec::new(), None));
static ASKED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// What is installed, as of a few seconds ago. The first call knows nothing.
pub fn installed() -> Option<Vec<App>> {
    static LOOKING: AtomicBool = AtomicBool::new(false);
    let found = FOUND.lock().unwrap();
    if found.1.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) && !LOOKING.swap(true, SeqCst) {
        crate::load::spawn(|| {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let apps = look();
            *FOUND.lock().unwrap() = (apps, Some(Instant::now()));
            LOOKING.store(false, SeqCst);
        });
    }
    found.1?;
    let asked = ASKED.lock().unwrap();
    Some(found.0.iter().cloned().map(|a| App { asked: asked.contains(&a.id), ..a }).collect())
}

/// A program with a window, for the settings to choose from.
#[derive(Clone, PartialEq, Serialize)]
pub struct Running {
    /// File name, like `game.exe`.
    pub exe: String,
    pub name: String,
    /// The way `icons.rs` names it.
    pub app: String,
}

/// Programs with a window, as of a few seconds ago. Only the open settings
/// ask, and nothing is looked at when nobody does.
pub fn running() -> Vec<Running> {
    static LOOKING: AtomicBool = AtomicBool::new(false);
    static NOW: Mutex<(Vec<Running>, Option<Instant>)> = Mutex::new((Vec::new(), None));
    let now = NOW.lock().unwrap();
    if now.1.is_none_or(|t| t.elapsed() > Duration::from_secs(4)) && !LOOKING.swap(true, SeqCst) {
        let before = now.0.clone();
        crate::load::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let all = windowed(&before);
            *NOW.lock().unwrap() = (all, Some(Instant::now()));
            LOOKING.store(false, SeqCst);
        });
    }
    now.0.clone()
}

/// `before` has names that need not be looked up again.
fn windowed(before: &[Running]) -> Vec<Running> {
    let mut all: Vec<Running> = Vec::new();
    for window in switcher::shown() {
        let Some(path) = icons::program(window) else { continue };
        let exe = path.rsplit('\\').next().unwrap_or_default().to_string();
        // Windows shows many Store apps through the same program.
        let ours = std::env::current_exe().is_ok_and(|e| e == Path::new(&path));
        if ours || exe.eq_ignore_ascii_case("ApplicationFrameHost.exe") || all.iter().any(|r| r.exe.eq_ignore_ascii_case(&exe)) {
            continue;
        }
        let app = icons::source(window).unwrap_or_else(|| path.clone());
        let known = before.iter().find(|r| r.app == app).map(|r| r.name.clone());
        let name = known.or_else(|| described(&path)).unwrap_or_else(|| exe.trim_end_matches(".exe").to_string());
        all.push(Running { exe, name, app });
    }
    all.sort_by_cached_key(|r| r.name.to_lowercase());
    all
}

/// The file name of what an entry of the Start menu starts, like `game.exe`.
pub fn file(id: &str) -> Option<String> {
    let bare = id.trim_start_matches("shell:AppsFolder\\");
    if let Some((family, app)) = bare.split_once('!') {
        let all = PackageManager::new().ok()?.FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family)).ok()?;
        let dir = all.into_iter().next()?.InstalledPath().ok()?;
        return started(&std::fs::read_to_string(Path::new(&dir.to_string()).join("AppxManifest.xml")).ok()?, app);
    }
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(id), None).ok()?;
        let text = |key| {
            let t = item.GetString(key).ok()?;
            let s = t.to_string().ok();
            CoTaskMemFree(Some(t.0 as _));
            s
        };
        target(&text(&PKEY_Link_TargetParsingPath)?, &text(&PKEY_Link_Arguments).unwrap_or_default())
    }
}

/// The program behind a shortcut. Some start themselves through a helper that
/// looks for updates first.
fn target(path: &str, args: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next()?;
    let real = args.split_once("--processStart").map(|a| {
        let rest = a.1.trim_start_matches(['=', ' ']);
        rest.strip_prefix('"').map_or_else(|| rest.split(' ').next(), |r| r.split('"').next()).unwrap_or_default()
    });
    let name = real.filter(|r| !r.is_empty()).unwrap_or(name);
    name.to_ascii_lowercase().ends_with(".exe").then(|| name.to_string())
}

/// The file an app of a Store package starts, from its manifest.
fn started(manifest: &str, app: &str) -> Option<String> {
    let word = |tag: &str, name: &str| {
        let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        tag.get(at..)?.split('"').next().map(String::from)
    };
    let flat = manifest.replace(['\r', '\n', '\t'], " ");
    let tag = flat.split("<Application ").skip(1).map(|t| format!(" {}", t.split('>').next().unwrap_or_default())).find(|t| word(t, "Id").is_some_and(|i| i == app))?;
    target(&word(&tag, "Executable")?, "")
}

/// What a program calls itself.
pub fn described(path: &str) -> Option<String> {
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let text = item.GetString(&PKEY_FileDescription).ok()?;
        let name = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as _));
        name.map(|n| n.trim().chars().take(60).collect::<String>()).filter(|n| !n.is_empty())
    }
}

fn look() -> Vec<App> {
    let entries = uninstallers();
    let packages = packages().unwrap_or_default();
    let find = |&(id, name, shown, package): &(&'static str, &'static str, &str, &str)| {
        let store = packages.iter().find(|p| !package.is_empty() && p.0.ends_with(package)).map(|p| Way::Store(p.1.clone()));
        let way = store.or_else(|| {
            let e = entries.iter().find(|e| e.0.starts_with(shown))?;
            Some(if id == "engine" && e.1.contains("steam://") { Way::Steam } else { Way::Run(e.1.clone()) })
        })?;
        Some(App { id, name, asked: false, way })
    };
    KNOWN.iter().filter_map(find).collect()
}

/// Display name and uninstall command of every classic program.
fn uninstallers() -> Vec<(String, String)> {
    let mut all = Vec::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            unsafe {
                let mut key = HKEY::default();
                let path = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall");
                if RegOpenKeyExW(root, path, None, KEY_READ | view, &mut key) != ERROR_SUCCESS {
                    continue;
                }
                for i in 0.. {
                    let (mut name, mut n) = ([0u16; 256], 256);
                    if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None) != ERROR_SUCCESS {
                        break;
                    }
                    let value = |v: PCWSTR| {
                        let mut buf = [0u16; 1024];
                        let mut size = size_of_val(&buf) as u32;
                        let r = RegGetValueW(key, PCWSTR(name.as_ptr()), v, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size));
                        let end = buf.iter().position(|&c| c == 0)?;
                        (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..end]))
                    };
                    if let (Some(n), Some(u)) = (value(w!("DisplayName")), value(w!("UninstallString"))) {
                        all.push((n, u));
                    }
                }
                let _ = RegCloseKey(key);
            }
        }
    }
    all
}

/// Name and full name of this user's Store apps.
fn packages() -> Result<Vec<(String, String)>> {
    let name = |p: Package| {
        let id = p.Id()?;
        windows_core::Result::Ok((id.Name()?.to_string_lossy(), id.FullName()?.to_string_lossy()))
    };
    // An empty user means whoever runs this, and needs no administrator.
    let all = PackageManager::new()?.FindPackagesByUserSecurityId(&HSTRING::new())?;
    Ok(all.into_iter().filter_map(|p| name(p).ok()).collect())
}

/// Program and arguments of an uninstall command.
fn split(command: &str) -> Option<(&str, &str)> {
    if let Some(rest) = command.trim().strip_prefix('"') {
        return rest.split_once('"').map(|(a, b)| (a, b.trim()));
    }
    // Without quotes the path may still have spaces in it.
    let end = command.to_ascii_lowercase().find(".exe")? + 4;
    Some((command[..end].trim(), command.get(end..)?.trim()))
}

/// Like a double click.
pub fn open(what: &str, with: &str) -> Result<()> {
    if crate::admin::on() {
        return crate::admin::start_normal(what, with, "", "open");
    }
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(what), &HSTRING::from(with), None, SW_SHOWNORMAL) };
    ensure!(r.0 as usize > 32, "Windows could not open {what}");
    Ok(())
}

/// Uninstall any program, by its name and id in the Start menu. Where we do
/// not know how, Windows shows its own list.
pub fn remove(name: &str, id: &str) {
    let (name, id) = (name.to_string(), id.to_string());
    crate::load::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let result = (|| {
            // Only Store apps have a `!` in there.
            if let Some((family, _)) = id.trim_start_matches("shell:AppsFolder\\").split_once('!') {
                let all = PackageManager::new()?.FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family))?;
                let package = all.into_iter().next().context("no such package")?.Id()?.FullName()?;
                let done = PackageManager::new()?.RemovePackageAsync(&package)?.join()?;
                let e = done.ExtendedErrorCode()?;
                ensure!(e.is_ok(), "{}", e.message());
                return Ok(());
            }
            let all = uninstallers();
            let command = known(&all, &name).context("no uninstaller by that name")?;
            let (exe, args) = split(command).context("an odd uninstaller")?;
            open(exe, args)
        })();
        if let Err(e) = result {
            log::info!("uninstalling {name}: {e:#}");
            let _ = open("ms-settings:appsfeatures", "");
        }
    });
}

/// The uninstaller of a program: under its very name, or with a version after.
fn known<'a>(all: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let name = name.to_lowercase();
    let versioned = |n: &str| {
        let rest = n.to_lowercase().strip_prefix(&name)?.trim_start().trim_start_matches(['(', 'v']).chars().next()?;
        rest.is_ascii_digit().then_some(())
    };
    let exact = all.iter().find(|e| e.0.to_lowercase() == name);
    exact.or_else(|| all.iter().find(|e| versioned(&e.0).is_some())).map(|e| e.1.as_str())
}

/// Uninstall one of them, in the background. Wallpapers in `ours` that live in
/// its folders move out first.
pub fn uninstall(id: &str, ours: Vec<String>) {
    let app = FOUND.lock().unwrap().0.iter().find(|a| a.id == id).cloned();
    let Some(app) = app else { return };
    ASKED.lock().unwrap().push(app.id);
    crate::load::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let result = rescue(&app, ours).and_then(|()| match &app.way {
            Way::Run(command) => {
                let (exe, args) = split(command).context("its uninstaller is missing")?;
                ensure!(Path::new(exe).is_file(), "its uninstaller is missing");
                open(exe, args)
            }
            Way::Steam => open("steam://uninstall/431960", ""),
            Way::Store(package) => {
                let done = PackageManager::new()?.RemovePackageAsync(&HSTRING::from(package))?.join()?;
                let e = done.ExtendedErrorCode()?;
                if e.is_err() {
                    bail!("{}", e.message());
                }
                Ok(())
            }
        });
        if let Err(e) = result {
            log::error!("uninstalling {}: {e:#}", app.name);
            cmd::send(Cmd::Notice(format!("{} is still installed: {e:#}", app.name)));
        }
        ASKED.lock().unwrap().retain(|a| *a != app.id);
        FOUND.lock().unwrap().1 = None;
        cmd::send(Cmd::Report);
    });
}

/// Where a program keeps wallpapers.
fn homes(id: &str) -> Vec<PathBuf> {
    match id {
        "lively" => crate::source::lively_folders(),
        "engine" => crate::source::engine_folders(),
        _ => Vec::new(),
    }
}

/// Copy the wallpapers we play out of a program's folders.
fn rescue(app: &App, ours: Vec<String>) -> Result<()> {
    let homes = homes(app.id);
    let to = shop::dir().join(app.id);
    let mut moved = Vec::new();
    for source in ours {
        let path = Path::new(&source);
        let Some(home) = homes.iter().find(|h| path.starts_with(h)) else { continue };
        let name = path.strip_prefix(home)?;
        let new = to.join(name);
        copy(path, &new).with_context(|| format!("{} could not be copied", path.display()))?;
        moved.push((source, new.to_string_lossy().into_owned()));
    }
    if !moved.is_empty() {
        cmd::send(Cmd::Moved(moved));
    }
    Ok(())
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_file() {
        if let Some(up) = to.parent() {
            std::fs::create_dir_all(up)?;
        }
        return std::fs::copy(from, to).map(drop);
    }
    std::fs::create_dir_all(to)?;
    for f in std::fs::read_dir(from)? {
        let f = f?;
        // Links could lead anywhere.
        if !f.file_type()?.is_symlink() {
            copy(&f.path(), &to.join(f.file_name()))?;
        }
    }
    Ok(())
}

/// Whether TranslucentTB is styling the taskbar right now, as we would.
pub fn translucent_runs() -> bool {
    let name = wide("TTB_WorkerWindow");
    unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowW(PCWSTR(name.as_ptr()), None).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_file_behind_an_entry() {
        assert_eq!(target(r"C:\Apps\Discord\Update.exe", "--processStart Discord.exe").as_deref(), Some("Discord.exe"));
        assert_eq!(target(r"C:\Apps\x\Update.exe", "--processStart=\"My App.exe\"").as_deref(), Some("My App.exe"));
        assert_eq!((target(r"C:\a b\Game.EXE", "").as_deref(), target(r"C:\help.chm", "")), (Some("Game.EXE"), None));
        let m = "<Applications><Application Id=\"One\" Executable=\"a.exe\"/><Application\r\n Id=\"App\"\r\n Executable=\"Notepad\\Notepad.exe\" EntryPoint=\"x\">";
        assert_eq!((started(m, "App").as_deref(), started(m, "One").as_deref(), started(m, "Two")), (Some("Notepad.exe"), Some("a.exe"), None));
    }

    /// `cargo test what_programs_start -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn what_programs_start() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let began = Instant::now();
        let all = icons::programs().unwrap();
        let known: Vec<_> = all.iter().map(|(n, id)| (n, file(id))).collect();
        println!("{} of {} in {:?}", known.iter().filter(|k| k.1.is_some()).count(), known.len(), began.elapsed());
        known.iter().filter(|k| k.1.is_none() || ["Discord", "Notepad", "Settings", "Calculator"].contains(&k.0.as_str())).for_each(|k| println!("{k:?}"));
    }

    #[test]
    fn finds_the_right_uninstaller() {
        let all = [("Steamless Tool", "a"), ("OBS Studio 32", "b"), ("Steam", "c")].map(|(a, b)| (a.to_string(), b.to_string()));
        assert_eq!((known(&all, "steam"), known(&all, "OBS Studio"), known(&all, "Steaml")), (Some("c"), Some("b"), None));
    }

    #[test]
    fn splits_uninstall_commands() {
        assert_eq!(split(r#""C:\A b\u.exe" /X"#), Some((r"C:\A b\u.exe", "/X")));
        assert_eq!(split(r"C:\A b\u.EXE /X"), Some((r"C:\A b\u.EXE", "/X")));
        assert_eq!(split("nothing"), None);
    }

    #[test]
    fn copies_folders() {
        let t = std::env::temp_dir().join(format!("rustpaper-copy-{}", std::process::id()));
        std::fs::create_dir_all(t.join(r"a\b")).unwrap();
        std::fs::write(t.join(r"a\b\c.txt"), "x").unwrap();
        copy(&t.join("a"), &t.join(r"z\a")).unwrap();
        assert_eq!(std::fs::read(t.join(r"z\a\b\c.txt")).unwrap(), b"x");
        std::fs::remove_dir_all(t).unwrap();
    }

    /// Only looks: `cargo test lists_apps -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn lists_apps() {
        for a in look() {
            let way = match &a.way {
                Way::Run(c) => format!("runs {:?}", split(c)),
                Way::Steam => "asks Steam".into(),
                Way::Store(p) => format!("removes {p}"),
            };
            println!("found {}: {way}", a.name);
        }
        println!("found TranslucentTB at work: {}", translucent_runs());
        let began = Instant::now();
        let all = windowed(&[]);
        println!("{} programs with a window in {:?}", all.len(), began.elapsed());
        all.iter().for_each(|r| println!("  {} = {} ({})", r.exe, r.name, r.app));
    }
}
