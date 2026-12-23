//! The downloadable wallpaper library: a fixed list of freely licensed 4K
//! loops from this project's GitHub releases, and a selection that each user's
//! own copy fetches from MotionBGs. Nothing of the latter is hosted here.

use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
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
    config::local_dir,
};

pub const GITHUB: PCWSTR = w!("github.com");
const MOTIONBGS: PCWSTR = w!("motionbgs.com");
const FOLDER: &str = "/kagian2/rustpaper/releases/download/library-1/";
/// Files fetched at once.
const WORKERS: usize = 3;

#[derive(Debug, Deserialize)]
pub struct Entry {
    pub file: String,
    pub title: String,
    #[serde(default = "motionbgs")]
    pub category: String,
    #[serde(default = "motionbgs")]
    pub credit: String,
    /// Empty when the source states none.
    #[serde(default)]
    pub license: String,
    /// Where on MotionBGs; empty for our own release.
    #[serde(default)]
    url: String,
    pub bytes: u64,
    pub sha256: String,
}

fn motionbgs() -> String {
    "MotionBGs".into()
}

impl Entry {
    fn path(&self) -> PathBuf {
        // Together with what the user saves from the site by hand.
        if self.url.is_empty() { dir() } else { crate::shop::dir() }.join(&self.file)
    }

    pub fn about(&self) -> String {
        if self.license.is_empty() { self.credit.clone() } else { format!("{}, {}", self.credit, self.license) }
    }
}

static CATALOG: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    [include_str!("../library/motionbgs.json"), include_str!("../library/catalog.json")]
        .iter()
        .flat_map(|list| serde_json::from_str::<Vec<Entry>>(list).expect("built-in catalog"))
        .collect()
});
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

pub fn dir() -> PathBuf {
    local_dir().join("library")
}

/// The catalog entry behind a downloaded file.
pub fn entry(path: &Path) -> Option<&'static Entry> {
    let name = path.file_name()?.to_str()?;
    CATALOG.iter().find(|e| e.file == name && e.path() == path)
}

fn present(e: &Entry) -> bool {
    std::fs::metadata(e.path()).is_ok_and(|m| m.len() == e.bytes)
}

pub fn progress() -> Progress {
    let done: Vec<&Entry> = CATALOG.iter().filter(|e| present(e)).collect();
    let running = RUNNING.load(SeqCst);
    let on_disk: u64 = done.iter().map(|e| e.bytes).sum();
    Progress {
        running,
        have: done.len(),
        count: CATALOG.len(),
        got: on_disk + if running { GOT.load(SeqCst) } else { 0 },
        total: CATALOG.iter().map(|e| e.bytes).sum(),
        error: ERROR.lock().unwrap().clone(),
    }
}

pub fn stop() {
    STOP.store(true, SeqCst);
}

/// Fetch everything that is missing, in the background.
pub fn download() {
    if RUNNING.swap(true, SeqCst) {
        return;
    }
    STOP.store(false, SeqCst);
    GOT.store(0, SeqCst);
    ERROR.lock().unwrap().clear();
    std::thread::spawn(|| {
        if let Err(e) = fetch_all() {
            log::error!("library: {e:#}");
            *ERROR.lock().unwrap() = format!("{e:#}");
        }
        RUNNING.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

fn fetch_all() -> Result<()> {
    for d in [dir(), crate::shop::dir()] {
        std::fs::create_dir_all(d).context("creating the library folder")?;
    }
    let (have, missing): (Vec<&Entry>, Vec<&Entry>) = CATALOG.iter().partition(|e| present(e));
    // Already here, but perhaps taken off the list.
    add(&have);
    let need: u64 = missing.iter().map(|e| e.bytes).sum();
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir().as_os_str()), Some(&mut free), None, None) }?;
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

/// One file, checked against the catalog before it gets its real name.
fn fetch(e: &Entry) -> Result<()> {
    let part = e.path().with_extension("part");
    let (host, from) =
        if e.url.is_empty() { (GITHUB, format!("{FOLDER}{}", e.file)) } else { (MOTIONBGS, e.url.clone()) };
    let mut last = None;
    for wait in [0, 2, 6] {
        std::thread::sleep(Duration::from_secs(wait));
        if STOP.load(SeqCst) {
            break;
        }
        let mut got = 0;
        let result = File::create(&part).map_err(Into::into).and_then(|mut f| {
            let hash = get(host, &from, |chunk| {
                ensure!(!STOP.load(SeqCst), "stopped");
                got += chunk.len() as u64;
                ensure!(got <= e.bytes, "larger than expected");
                GOT.fetch_add(chunk.len() as u64, SeqCst);
                Ok(f.write_all(chunk)?)
            })?;
            ensure!(got == e.bytes && hash == e.sha256, "the download was damaged");
            Ok(())
        });
        // From here on the file counts as on disk, or not at all.
        let result = result.and_then(|()| Ok(std::fs::rename(&part, e.path())?));
        GOT.fetch_sub(got.min(e.bytes), SeqCst);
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
        let mut hash = Sha256::new()?;
        let mut buffer = vec![0u8; 256 << 10];
        loop {
            let mut n = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr() as _, buffer.len() as u32, &mut n)
                .context("the connection dropped")?;
            if n == 0 {
                return hash.finish();
            }
            let chunk = &buffer[..n as usize];
            hash.add(chunk)?;
            each(chunk)?;
        }
    }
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
        assert!(!CATALOG.is_empty());
        for e in CATALOG.iter() {
            // These become file names and web addresses.
            assert!(e.file.ends_with(".mp4") && e.file.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c)), "{}", e.file);
            assert!(names.insert(&e.file), "twice: {}", e.file);
            assert!(e.sha256.len() == 64 && e.bytes > 0, "{}", e.file);
            assert!(![&e.title, &e.category, &e.credit].iter().any(|t| t.is_empty()), "{}", e.file);
        }
    }

    #[test]
    fn only_its_own_folder_counts() {
        for e in [&CATALOG[0], CATALOG.last().unwrap()] {
            assert!(entry(&e.path()).is_some());
            assert!(entry(&Path::new(r"C:\elsewhere").join(&e.file)).is_none());
            // Ours always names a license; theirs is fetched from their site only.
            assert_eq!(e.url.is_empty(), !e.license.is_empty());
            assert!(e.url.is_empty() || e.url.starts_with("/dl/"));
        }
    }
}
