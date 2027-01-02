//! The wallpaper library: a fixed selection that each user's own copy fetches
//! from MotionBGs. None of the files are part of RustPaper or hosted by it.

use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use windows::Win32::{Networking::WinHttp::*, Security::Cryptography::*, Storage::FileSystem::GetDiskFreeSpaceExW};
use windows_core::{HSTRING, PCWSTR, w};

use crate::{
    cmd::{self, Cmd},
    config::{Config, local_dir},
};

pub const GITHUB: PCWSTR = w!("github.com");
const MOTIONBGS: PCWSTR = w!("motionbgs.com");
/// Files fetched at once.
const WORKERS: usize = 3;

#[derive(Debug, Deserialize)]
pub struct Entry {
    pub file: String,
    pub title: String,
    pub category: String,
    /// Where on MotionBGs.
    url: String,
    /// About; the site may replace a file with a better one.
    pub bytes: u64,
}

impl Entry {
    fn path(&self) -> PathBuf {
        // Together with what the user saves from the site by hand.
        crate::shop::dir().join(&self.file)
    }
}

/// The first few of the list come by themselves on the first start.
const STARTERS: usize = 10;
/// The library. What follows it in the list is the optional part.
const LIBRARY: usize = 150;
static CATALOG: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let read = |text| serde_json::from_str::<Vec<Entry>>(text).expect("built-in catalog");
    let mut all = read(include_str!("../library/motionbgs.json"));
    all.extend(read(include_str!("../library/motionbgs-more.json")));
    all
});
static BY_NAME: LazyLock<HashMap<&str, &Entry>> = LazyLock::new(|| CATALOG.iter().map(|e| (e.file.as_str(), e)).collect());
/// The part of the list that the current download covers.
static GOAL: Mutex<Range<usize>> = Mutex::new(0..0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static GOT: AtomicU64 = AtomicU64::new(0);
static ERROR: Mutex<String> = Mutex::new(String::new());

/// What the settings window shows about the library.
#[derive(Serialize)]
pub struct Progress {
    pub running: bool,
    pub have: usize,
    pub count: usize,
    /// Bytes on disk or on their way, and all there are.
    pub got: u64,
    pub total: u64,
    pub error: String,
}

/// Versions up to 0.4 kept another set of clips here.
fn old_dir() -> PathBuf {
    local_dir().join("library")
}

/// Drop wallpapers that earlier versions came with.
pub fn tidy(config: &mut Config) -> bool {
    let old = old_dir();
    let gone = |s: &String| s.starts_with("builtin:") || Path::new(s).starts_with(&old);
    let w = &mut config.wallpaper;
    if std::mem::take(&mut w.rotate_favorites) {
        w.playing = "*".into();
    }
    let before = (w.library.len(), w.monitors.len(), w.default.clone());
    w.library.retain(|s| !gone(s));
    w.monitors.retain(|_, s| !gone(s));
    if w.default.is_empty() || gone(&w.default) {
        w.default = w.library.first().cloned().unwrap_or_default();
    }
    before != (w.library.len(), w.monitors.len(), w.default.clone())
}

/// Delete the files behind them.
pub fn delete_old() {
    let old = old_dir();
    for f in std::fs::read_dir(&old).into_iter().flatten().flatten() {
        if f.path().extension().is_some_and(|e| e == "mp4" || e == "part") {
            let _ = std::fs::remove_file(f.path());
        }
    }
    // Stays if the user keeps something else in it.
    let _ = std::fs::remove_dir(&old);
}

/// The catalog entry behind a downloaded file.
pub fn entry(path: &Path) -> Option<&'static Entry> {
    let name = path.file_name()?.to_str()?;
    BY_NAME.get(name).copied().filter(|e| e.path() == path)
}

/// The names of the files that are here. Asking for the whole folder is much
/// quicker than for each of a thousand files.
fn present() -> HashSet<String> {
    let files = std::fs::read_dir(crate::shop::dir()).into_iter().flatten().flatten();
    files.filter(|f| f.metadata().is_ok_and(|m| m.len() > 0)).filter_map(|f| f.file_name().into_string().ok()).collect()
}

/// Of the library, and of the optional part.
pub fn progress() -> [Progress; 2] {
    let (here, goal) = (present(), GOAL.lock().unwrap().clone());
    [0..LIBRARY, LIBRARY..CATALOG.len()].map(|part| {
        // The last download was of this part, or of the start of it.
        let last = goal.start == part.start && !goal.is_empty();
        let running = last && RUNNING.load(SeqCst);
        let list = &CATALOG[if running { goal.clone() } else { part }];
        let done = || list.iter().filter(|e| here.contains(&e.file));
        Progress {
            running,
            have: done().count(),
            count: list.len(),
            got: done().map(|e| e.bytes).sum::<u64>() + if running { GOT.load(SeqCst) } else { 0 },
            total: list.iter().map(|e| e.bytes).sum(),
            error: if last { ERROR.lock().unwrap().clone() } else { String::new() },
        }
    })
}

pub fn stop() {
    STOP.store(true, SeqCst);
}

fn goal() -> &'static [Entry] {
    &CATALOG[GOAL.lock().unwrap().clone()]
}

/// Fetch everything that is missing, in the background.
pub fn download() {
    begin(0..LIBRARY);
}

/// The same for the optional part.
pub fn more() {
    begin(LIBRARY..CATALOG.len());
}

/// The wallpapers RustPaper starts out with.
pub fn starters() {
    begin(0..STARTERS);
}

fn begin(part: Range<usize>) {
    if RUNNING.swap(true, SeqCst) {
        return;
    }
    *GOAL.lock().unwrap() = part;
    STOP.store(false, SeqCst);
    GOT.store(0, SeqCst);
    ERROR.lock().unwrap().clear();
    crate::load::spawn(|| {
        match fetch_all() {
            // Without a connection, the next start tries again.
            Ok(()) => cmd::send(Cmd::Started),
            Err(e) => {
                log::error!("library: {e:#}");
                *ERROR.lock().unwrap() = format!("{e:#}");
            }
        }
        RUNNING.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

fn fetch_all() -> Result<()> {
    let dir = crate::shop::dir();
    std::fs::create_dir_all(&dir).context("creating the library folder")?;
    let here = present();
    let (have, missing): (Vec<&Entry>, Vec<&Entry>) = goal().iter().partition(|e| here.contains(&e.file));
    // Already here, but perhaps taken off the list.
    add(&have);
    let need: u64 = missing.iter().map(|e| e.bytes).sum();
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }?;
    ensure!(
        free > need + (1 << 30),
        "the library needs {:.1} GB of free space, and this drive has {:.1} GB",
        (need + (1 << 30)) as f64 / 1e9,
        free as f64 / 1e9
    );
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(|| {
                while let Some(e) = missing.get(next.fetch_add(1, SeqCst)) {
                    match fetch(e) {
                        Ok(()) => add(&[e]),
                        Err(_) if STOP.load(SeqCst) => return,
                        Err(err) => {
                            log::warn!("library: {}: {err:#}", e.file);
                            failed.lock().unwrap().get_or_insert(err);
                        }
                    }
                }
            });
        }
    });
    match failed.into_inner().unwrap() {
        Some(e) => Err(e.context("Some wallpapers did not download, try again")),
        None => Ok(()),
    }
}

fn add(entries: &[&Entry]) {
    if !entries.is_empty() {
        cmd::send(Cmd::Downloaded(entries.iter().map(|e| e.path().to_string_lossy().into_owned()).collect()));
    }
}

fn is_mp4(path: &Path) -> bool {
    let mut head = [0; 8];
    File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head[4..] == b"ftyp"
}

/// One file, checked before it gets its real name.
fn fetch(e: &Entry) -> Result<()> {
    let part = e.path().with_extension("part");
    let mut last = None;
    for wait in [0, 2, 6] {
        std::thread::sleep(Duration::from_secs(wait));
        if STOP.load(SeqCst) {
            break;
        }
        let mut got = 0;
        let result = File::create(&part).map_err(Into::into).and_then(|mut f| {
            get(MOTIONBGS, &e.url, |chunk| {
                ensure!(!STOP.load(SeqCst), "stopped");
                got += chunk.len() as u64;
                ensure!(got <= e.bytes * 4, "much larger than expected");
                GOT.fetch_add(chunk.len() as u64, SeqCst);
                Ok(f.write_all(chunk)?)
            })?;
            ensure!(is_mp4(&part), "that was not a video");
            Ok(())
        });
        // From here on the file counts as on disk, or not at all.
        let result = result.and_then(|()| Ok(std::fs::rename(&part, e.path())?));
        GOT.fetch_sub(got, SeqCst);
        match result {
            Ok(()) => return Ok(()),
            Err(err) => last = Some(err),
        }
    }
    let _ = std::fs::remove_file(&part);
    Err(last.unwrap_or_else(|| anyhow::anyhow!("stopped")))
}

/// Closes a WinHTTP handle when it goes out of scope.
struct Handle(*mut std::ffi::c_void);

impl Handle {
    fn new(h: *mut std::ffi::c_void) -> Result<Self> {
        if h.is_null() { Err(windows_core::Error::from_thread().into()) } else { Ok(Self(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// HTTPS GET, handing the body out in pieces. Returns its SHA-256 in hex.
pub fn get(host: PCWSTR, path: &str, mut each: impl FnMut(&[u8]) -> Result<()>) -> Result<String> {
    unsafe {
        let site = host.to_string()?;
        let session = Handle::new(WinHttpOpen(
            w!("RustPaper"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0,
        ))?;
        let host = Handle::new(WinHttpConnect(session.0, host, INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        // Redirects are followed, but never from HTTPS to HTTP.
        let request = Handle::new(WinHttpOpenRequest(
            host.0, w!("GET"), &HSTRING::from(path), None, None, std::ptr::null(), WINHTTP_FLAG_SECURE,
        ))?;
        let offline = || format!("{site} could not be reached");
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).with_context(offline)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).with_context(offline)?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some(&mut status as *mut _ as _),
            &mut size,
            std::ptr::null_mut(),
        )?;
        if status != 200 {
            bail!("{site} answered with error {status}");
        }
        let mut length = 0u32;
        let known = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some(&mut length as *mut _ as _),
            &mut size,
            std::ptr::null_mut(),
        )
        .is_ok();
        let mut total = 0;
        let mut hash = Sha256::new()?;
        let mut buffer = vec![0u8; 256 << 10];
        loop {
            let mut n = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr() as _, buffer.len() as u32, &mut n)
                .context("the connection dropped")?;
            if n == 0 {
                ensure!(!known || total == length as u64, "the connection dropped");
                return hash.finish();
            }
            total += n as u64;
            let chunk = &buffer[..n as usize];
            hash.add(chunk)?;
            each(chunk)?;
        }
    }
}

/// Fetch a zip file from GitHub and unpack it into the folder `to`.
pub fn unpack(url: &str, sha256: &str, to: &Path, mut each: impl FnMut(u64)) -> Result<()> {
    let zip = to.join("download.zip");
    let mut f = File::create(&zip)?;
    let hash = get(GITHUB, url, |chunk| {
        each(chunk.len() as u64);
        Ok(f.write_all(chunk)?)
    })?;
    drop(f);
    ensure!(hash == sha256, "the download was damaged");
    // Part of Windows since 10; by full path, so nothing else can pose as it.
    let tar = crate::admin::system("tar.exe");
    let done = crate::render::mpv::quiet(&tar).arg("-xf").arg(&zip).arg("-C").arg(to).status()?;
    ensure!(done.success(), "the archive could not be unpacked");
    Ok(std::fs::remove_file(zip)?)
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Result<Self> {
        let mut h = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0).ok()? };
        Ok(Self(h))
    }

    fn add(&mut self, data: &[u8]) -> Result<()> {
        Ok(unsafe { BCryptHashData(self.0, data, 0).ok()? })
    }

    fn finish(self) -> Result<String> {
        let mut out = [0u8; 32];
        unsafe { BCryptFinishHash(self.0, &mut out, 0).ok()? };
        Ok(out.iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_like_everyone_else() {
        let mut h = Sha256::new().unwrap();
        h.add(b"a").unwrap();
        h.add(b"bc").unwrap();
        assert_eq!(h.finish().unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn catalog_is_complete_and_safe() {
        let mut names = std::collections::HashSet::new();
        assert_eq!(CATALOG.len(), LIBRARY + 1000);
        for e in CATALOG.iter() {
            // These become file names and web addresses.
            assert!(e.file.ends_with(".mp4") && e.file.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c)), "{}", e.file);
            assert!(names.insert(e.file.to_lowercase()), "twice: {}", e.file);
            assert!(e.url.starts_with("/dl/4k/") && e.bytes > 0, "{}", e.file);
            assert!(!e.title.is_empty() && !e.category.is_empty(), "{}", e.file);
        }
    }

    /// What the settings window asks for all the time must stay quick.
    #[test]
    #[ignore = "writes a thousand files"]
    fn a_full_library_is_counted_quickly() {
        assert!(std::env::var_os("RUSTPAPER_HOME").is_some());
        std::fs::create_dir_all(crate::shop::dir()).unwrap();
        for e in CATALOG.iter() {
            std::fs::write(e.path(), b"x").unwrap();
        }
        let began = std::time::Instant::now();
        let [library, more] = progress();
        let counted = began.elapsed();
        let paths: Vec<_> = CATALOG.iter().map(|e| e.path()).collect();
        let began = std::time::Instant::now();
        assert!(paths.iter().all(|p| entry(p).is_some()));
        println!("counted in {counted:?}, all looked up in {:?}", began.elapsed());
        assert_eq!((library.have, more.have, library.count, more.count), (150, 1000, 150, 1000));
    }

    #[test]
    fn only_its_own_folder_counts() {
        let e = &CATALOG[0];
        assert!(entry(&e.path()).is_some());
        assert!(entry(&Path::new(r"C:\elsewhere").join(&e.file)).is_none());
    }

    #[test]
    fn old_wallpapers_leave_and_own_ones_stay() {
        let mut c = Config::default();
        let old = old_dir().join("orion.mp4").to_string_lossy().into_owned();
        c.wallpaper.library = vec![old.clone(), r"C:\mine.mp4".into()];
        c.wallpaper.default = "builtin:drive".into();
        c.wallpaper.monitors.insert("a".into(), old);
        c.wallpaper.monitors.insert("b".into(), r"C:\b.png".into());
        assert!(tidy(&mut c));
        assert_eq!(c.wallpaper.library, [r"C:\mine.mp4"]);
        assert_eq!((c.source_for("a"), c.source_for("b")), (r"C:\mine.mp4", r"C:\b.png"));
        assert!(!tidy(&mut c));
    }
}
