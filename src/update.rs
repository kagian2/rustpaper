//! Updates from RustPaper's releases on GitHub. A new version is fetched and
//! checked in the background, then takes the place of the program's files and
//! runs from the next start.

use std::{
    path::Path,
    sync::{Mutex, atomic::{AtomicBool, Ordering::SeqCst}},
    time::Duration,
};

use anyhow::{Context, Result, ensure};

use crate::{
    cmd::{self, Cmd},
    config::local_dir,
    library,
};

const RELEASES: &str = "/kagian2/rustpaper/releases";

static WANTED: AtomicBool = AtomicBool::new(false);
static CHECKING: AtomicBool = AtomicBool::new(false);
/// The version waiting for the next start, and what the settings page says.
static READY: Mutex<String> = Mutex::new(String::new());
static STATUS: Mutex<String> = Mutex::new(String::new());
/// Start again after quitting.
pub static AGAIN: AtomicBool = AtomicBool::new(false);

/// Look for updates now and then, while this is on.
pub fn keep(on: bool) {
    static START: std::sync::Once = std::sync::Once::new();
    WANTED.store(on, SeqCst);
    if on {
        START.call_once(|| {
            crate::load::spawn(|| {
                // Starting Windows is busy enough.
                std::thread::sleep(Duration::from_secs(60));
                loop {
                    if WANTED.load(SeqCst) {
                        check();
                    }
                    std::thread::sleep(Duration::from_secs(6 * 3600));
                }
            });
        });
    }
}

pub fn check_now() {
    crate::load::spawn(check);
}

pub fn status() -> (String, String) {
    (READY.lock().unwrap().clone(), STATUS.lock().unwrap().clone())
}

fn say(text: String) {
    *STATUS.lock().unwrap() = text;
    cmd::send(Cmd::Report);
}

fn check() {
    if CHECKING.swap(true, SeqCst) {
        return;
    }
    say("Looking for a new version".into());
    match find() {
        Ok(None) => say("This is the newest version".into()),
        Ok(Some((version, file, sha256))) => {
            say(format!("Getting {version}"));
            match install(&version, &file, &sha256) {
                Ok(()) => {
                    log::info!("{version} is ready for the next start");
                    *READY.lock().unwrap() = version.clone();
                    say(format!("{version} runs from the next start"));
                }
                Err(e) => {
                    log::error!("update: {e:#}");
                    say(format!("{version} could not be installed: {e:#}"));
                }
            }
        }
        Err(e) => {
            log::info!("update: {e:#}");
            say(format!("{e:#}"));
        }
    }
    CHECKING.store(false, SeqCst);
}

fn number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|p| p.parse().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

/// Version, file name and hash from a line of `SHA256SUMS.txt`.
fn read(line: &str) -> Option<(String, String, String)> {
    // A star before the name says that the file was read as it is.
    let (hash, file) = line.split_once("  ").or_else(|| line.split_once(" *"))?;
    let version = file.trim().strip_prefix("RustPaper-")?.strip_suffix("-windows-x64.zip")?;
    number(version)?;
    let good = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    good.then(|| (version.into(), file.trim().into(), hash.to_ascii_lowercase()))
}

fn find() -> Result<Option<(String, String, String)>> {
    let mut text = Vec::new();
    library::get(library::GITHUB, &format!("{RELEASES}/latest/download/SHA256SUMS.txt"), |c| {
        text.extend_from_slice(c);
        ensure!(text.len() < 10_000, "the list of files is too long");
        Ok(())
    })?;
    let text = String::from_utf8_lossy(&text);
    let new = text.lines().find_map(read).context("the newest release has no file for this PC")?;
    let here = READY.lock().unwrap().clone();
    let here = number(if here.is_empty() { env!("CARGO_PKG_VERSION") } else { &here });
    Ok((number(&new.0) > here).then_some(new))
}

fn install(version: &str, file: &str, sha256: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let home = exe.parent().context("no folder")?;
    let new = crate::admin::code_dir()?.join("update");
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    library::unpack(&format!("{RELEASES}/download/v{version}/{file}"), sha256, &new, |_| {})?;
    let from = new.join("RustPaper");
    ensure!(from.join("rustpaper.exe").is_file(), "the download has no program in it");
    replace(&from, home, &exe)?;
    let _ = std::fs::remove_dir_all(&new);
    Ok(())
}

/// Put new files in place. Windows lets a running program be renamed, not
/// overwritten. When anything fails, the old files come back.
fn replace(from: &Path, home: &Path, exe: &Path) -> Result<()> {
    let mut done = Vec::new();
    let result = (|| {
        for f in std::fs::read_dir(from)? {
            let f = f?.path();
            if !f.is_file() {
                continue;
            }
            let name = f.file_name().context("no name")?;
            let to = if name == "rustpaper.exe" { exe.to_path_buf() } else { home.join(name) };
            let mut old = to.clone().into_os_string();
            old.push(".old");
            let old = std::path::PathBuf::from(old);
            if to.exists() {
                std::fs::rename(&to, &old).with_context(|| format!("{} cannot be replaced", to.display()))?;
            }
            done.push((to.clone(), old));
            std::fs::copy(&f, &to)?;
        }
        Ok(())
    })();
    if result.is_err() {
        for (to, old) in done {
            if old.exists() {
                let _ = std::fs::remove_file(&to);
                let _ = std::fs::rename(old, to);
            }
        }
    }
    result
}

/// Delete what the last update replaced.
pub fn tidy() {
    // Copies of the taskbar library; the one Explorer uses cannot be deleted.
    let code = crate::admin::code_dir().unwrap_or_else(|_| local_dir());
    for f in std::fs::read_dir(code).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.starts_with("taskbar-") && name.ends_with(".dll") {
            let _ = std::fs::remove_file(f.path());
        }
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(home) = exe.parent() else { return };
    for name in ["rustpaper.exe", "rustpaper_taskbar.dll", "rustfetch.exe", "README.md", "LICENSE"] {
        let _ = std::fs::remove_file(home.join(format!("{name}.old")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list_of_files() {
        let hash = "ab".repeat(32);
        let line = format!("{hash}  RustPaper-0.10.2-windows-x64.zip");
        assert_eq!(read(&line).unwrap().0, "0.10.2");
        assert_eq!(read(&line.replace("  ", " *")), read(&line));
        for bad in ["", "x  RustPaper-1.0.0-windows-x64.zip", &format!("{hash}  RustPaper-1.0/../2-windows-x64.zip")] {
            assert!(read(bad).is_none(), "{bad}");
        }
        assert!(number("0.10.2") > number("0.9.9"));
    }

    #[test]
    fn replaces_files_and_puts_them_back() {
        let t = std::env::temp_dir().join(format!("rustpaper-update-{}", std::process::id()));
        let (from, home) = (t.join("new"), t.join("app"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(home.join("README.md.old")).unwrap();
        let exe = home.join("mine.exe");
        for (f, text) in [(from.join("rustpaper.exe"), "2"), (exe.clone(), "1")] {
            std::fs::write(f, text).unwrap();
        }
        replace(&from, &home, &exe).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert_eq!((read(&exe), read(&home.join("mine.exe.old"))), ("2".into(), "1".into()));
        // A folder in the way of the backup makes this fail.
        std::fs::write(from.join("README.md"), "2").unwrap();
        std::fs::write(home.join("README.md"), "1").unwrap();
        std::fs::write(from.join("rustpaper.exe"), "3").unwrap();
        assert!(replace(&from, &home, &exe).is_err());
        assert_eq!((read(&exe), read(&home.join("README.md"))), ("2".into(), "1".into()));
        std::fs::remove_dir_all(t).unwrap();
    }
}
