//! Simple Overlay, a separate program that shows FPS, temperatures and load
//! over games. RustPaper fetches it when asked, opens it and shows or hides
//! what it draws. It is not part of RustPaper and works without it.

use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use windows::Win32::{Foundation::*, System::Registry::*};
use windows_core::w;

use crate::{
    cmd::{self, Cmd},
    config::local_dir,
    icons, library, tap, wallrules,
};

const RELEASES: &str = "https://github.com/kagian2/simple-overlay/releases/download/";
/// The installed one, and the one that runs from any folder.
const NAMES: [&str; 3] = ["simple-overlay.exe", "simple overlay.exe", "simple.overlay.exe"];
const LARGEST: u64 = 100 << 20;

static BUSY: AtomicBool = AtomicBool::new(false);
static GOT: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static ERROR: Mutex<String> = Mutex::new(String::new());

/// What the settings window shows about it.
#[derive(Clone, Default, Serialize)]
pub struct Status {
    installed: bool,
    running: bool,
    busy: bool,
    got: u64,
    total: u64,
    error: String,
}

pub fn status() -> Status {
    static SEEN: Mutex<Option<(Instant, bool, bool)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap();
    if seen.is_none_or(|s| s.0.elapsed() > Duration::from_secs(1)) {
        *seen = Some((Instant::now(), installed().is_some(), running()));
    }
    let (_, installed, running) = seen.unwrap();
    Status {
        installed,
        running,
        busy: BUSY.load(SeqCst),
        got: GOT.load(SeqCst),
        total: TOTAL.load(SeqCst),
        error: ERROR.lock().unwrap().clone(),
    }
}

fn running() -> bool {
    wallrules::running().is_some_and(|all| NAMES.iter().any(|n| all.contains(*n)))
}

/// Where its setup put it.
fn installed() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\simple overlay");
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size)) };
    let end = buf.iter().position(|&c| c == 0)?;
    if r != ERROR_SUCCESS {
        return None;
    }
    let folder = String::from_utf16_lossy(&buf[..end]);
    Some(Path::new(folder.trim_matches('"')).join(NAMES[0])).filter(|p| p.is_file())
}

fn fail(e: &anyhow::Error) {
    log::warn!("overlay: {e:#}");
    *ERROR.lock().unwrap() = format!("{e:#}");
}

/// Fetch its newest setup, run it, and open it.
pub fn download() {
    if BUSY.swap(true, SeqCst) {
        return;
    }
    GOT.store(0, SeqCst);
    TOTAL.store(0, SeqCst);
    ERROR.lock().unwrap().clear();
    crate::load::spawn(|| {
        if let Err(e) = fetch() {
            fail(&e);
        }
        BUSY.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

fn fetch() -> Result<()> {
    let mut text = Vec::new();
    library::get(w!("api.github.com"), "/repos/kagian2/simple-overlay/releases/latest", |part| {
        text.extend_from_slice(part);
        ensure!(text.len() < 1 << 20, "the answer is too long");
        Ok(())
    })?;
    let (path, sha256, size) = setup(&serde_json::from_slice(&text)?).context("its newest release has no setup")?;
    TOTAL.store(size, SeqCst);
    let dir = local_dir();
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("simple-overlay-setup.exe");
    let done = install(&file, &path, &sha256);
    let _ = std::fs::remove_file(&file);
    done
}

/// Path, hash and size of the setup in what GitHub says about a release.
fn setup(release: &Value) -> Option<(String, String, u64)> {
    let a = release["assets"].as_array()?.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with("-setup.exe")))?;
    let url = a["browser_download_url"].as_str()?;
    let sha256 = a["digest"].as_str()?.strip_prefix("sha256:")?;
    let size = a["size"].as_u64()?;
    let good = url.starts_with(RELEASES) && sha256.len() == 64 && size < LARGEST;
    good.then(|| (url["https://github.com".len()..].to_string(), sha256.to_ascii_lowercase(), size))
}

fn install(file: &Path, path: &str, sha256: &str) -> Result<()> {
    let mut f = File::create(file)?;
    let hash = library::get(library::GITHUB, path, |part| {
        let got = GOT.fetch_add(part.len() as u64, SeqCst);
        ensure!(got < LARGEST, "much larger than expected");
        Ok(f.write_all(part)?)
    })?;
    drop(f);
    ensure!(hash == sha256, "the download was damaged");
    // With the user's normal rights, also when we have more.
    icons::start(&file.to_string_lossy(), "/S", w!("open"));
    let began = Instant::now();
    // The setup writes its entry last, and its own file is free once it ends.
    while installed().is_none() || std::fs::remove_file(file).is_err() {
        ensure!(began.elapsed() < Duration::from_secs(90), "its setup did not finish");
        std::thread::sleep(Duration::from_millis(300));
    }
    open();
    Ok(())
}

/// Its window, where the overlay is designed.
pub fn open() {
    match installed() {
        Some(exe) => icons::start(&exe.to_string_lossy(), "", w!("open")),
        None => fail(&anyhow::anyhow!("It is not installed. Open it from its icon beside the clock.")),
    }
}

/// Show or hide what it draws over games, with its own shortcut.
pub fn toggle() {
    if !running() {
        // It shows it by itself when it starts.
        match installed() {
            Some(exe) => icons::start(&exe.to_string_lossy(), "--minimized", w!("open")),
            None => crate::ui::ask_page("overlay"),
        }
        return;
    }
    match shortcut() {
        Some(keys) => tap::press(&keys),
        None => open(),
    }
}

fn shortcut() -> Option<Vec<u16>> {
    let file = Path::new(&std::env::var_os("APPDATA")?).join(r"com.kagian.simpleoverlay\config.json");
    let text = std::fs::read_to_string(file).ok()?;
    let config: Value = serde_json::from_str(&text).ok()?;
    keys(config["hotkeys"]["toggleOverlay"].as_str()?)
}

/// `Ctrl+Alt+O` as the codes of the keys.
fn keys(text: &str) -> Option<Vec<u16>> {
    let all: Option<Vec<u16>> = text
        .split('+')
        .map(|k| {
            let k = k.trim().to_ascii_lowercase();
            let short = k.strip_prefix("key").or(k.strip_prefix("digit")).unwrap_or(&k);
            Some(match (k.as_str(), short.as_bytes()) {
                ("ctrl" | "control" | "commandorcontrol", _) => 0x11,
                ("alt", _) => 0x12,
                ("shift", _) => 0x10,
                ("super" | "win" | "meta", _) => 0x5B,
                (_, [c]) if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as u16,
                (k, _) => 0x6F + k.strip_prefix('f')?.parse::<u16>().ok().filter(|n| (1..=24).contains(n))?,
            })
        })
        .collect();
    all.filter(|a| a.last().is_some_and(|&k| k > 0x12 && k != 0x5B))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_become_keys() {
        assert_eq!(keys("Ctrl+Alt+O").unwrap(), [0x11, 0x12, 0x4F]);
        assert_eq!(keys("Shift+F9").unwrap(), [0x10, 0x78]);
        assert_eq!(keys("Control+KeyP").unwrap(), [0x11, 0x50]);
        for bad in ["", "Ctrl", "Ctrl+Alt", "Ctrl+F99", "Ctrl+Home"] {
            assert!(keys(bad).is_none(), "{bad}");
        }
    }

    /// The real one, without running it.
    #[test]
    #[ignore = "uses the internet"]
    fn its_setup_can_be_fetched() {
        let mut text = Vec::new();
        library::get(w!("api.github.com"), "/repos/kagian2/simple-overlay/releases/latest", |p| Ok(text.extend_from_slice(p))).unwrap();
        let (path, sha256, size) = setup(&serde_json::from_slice(&text).unwrap()).unwrap();
        let mut got = 0;
        let hash = library::get(library::GITHUB, &path, |p| Ok(got += p.len() as u64)).unwrap();
        assert_eq!((hash, got), (sha256, size));
        println!("{path} {got}, installed {:?}, running {}, shortcut {:?}", installed(), running(), shortcut());
    }

    #[test]
    fn only_its_own_setup_counts() {
        let release = |url: &str, name: &str| {
            serde_json::json!({ "assets": [
                { "name": "simple.overlay.exe", "size": 5, "digest": "x", "browser_download_url": "x" },
                { "name": name, "size": 5, "digest": format!("sha256:{}", "AB".repeat(32)), "browser_download_url": url },
            ] })
        };
        let good = format!("{RELEASES}v1/a-setup.exe");
        let (path, hash, size) = setup(&release(&good, "a-setup.exe")).unwrap();
        assert_eq!((path.as_str(), hash, size), ("/kagian2/simple-overlay/releases/download/v1/a-setup.exe", "ab".repeat(32), 5));
        assert!(setup(&release("https://github.com/other/a-setup.exe", "a-setup.exe")).is_none());
        assert!(setup(&release(&good, "a.zip")).is_none());
        assert!(setup(&serde_json::json!({ "message": "rate limit" })).is_none());
    }
}
