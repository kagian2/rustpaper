//! Interactive wallpapers: fluids, rain and the others people know from Lively.
//! They are web pages by several authors; each PC fetches them from where the
//! authors publish them, checked against known hashes.

use std::{
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    cmd::{self, Cmd},
    library,
};

#[derive(Deserialize)]
struct Pack {
    id: String,
    author: String,
    url: String,
    bytes: u64,
    sha256: String,
}

static PACKS: LazyLock<Vec<Pack>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../library/interactive.json")).expect("built-in list"));
static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static GOT: AtomicU64 = AtomicU64::new(0);
static ERROR: Mutex<String> = Mutex::new(String::new());

fn dir() -> PathBuf {
    crate::shop::dir().join("interactive")
}

/// The folders of a pack that hold a wallpaper; most are one themselves.
fn wallpapers(p: &Pack) -> Vec<PathBuf> {
    let home = dir().join(&p.id);
    if home.join("LivelyInfo.json").is_file() {
        return vec![home];
    }
    let inside = std::fs::read_dir(&home).into_iter().flatten().flatten().map(|d| d.path());
    inside.filter(|d| d.join("LivelyInfo.json").is_file()).collect()
}

/// Whether this wallpaper came from here.
pub fn ours(source: &Path) -> bool {
    source.starts_with(dir())
}

/// Who made it, for the pages that do not say.
pub fn author(source: &Path) -> Option<String> {
    if !ours(source) {
        return None;
    }
    let text = std::fs::read_to_string(source.join("LivelyInfo.json")).ok()?;
    let info: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let pack = source.strip_prefix(dir()).ok()?.iter().next()?.to_str()?;
    let known = PACKS.iter().find(|p| p.id == pack && p.id != "classics").map(|p| p.author.clone());
    known.or_else(|| Some(info["Author"].as_str()?.to_string()))
}

#[derive(Serialize)]
pub struct Progress {
    running: bool,
    have: usize,
    count: usize,
    got: u64,
    total: u64,
    error: String,
}

pub fn progress() -> Progress {
    let have: Vec<&Pack> = PACKS.iter().filter(|p| !wallpapers(p).is_empty()).collect();
    Progress {
        running: RUNNING.load(SeqCst),
        have: have.len(),
        count: PACKS.len(),
        got: have.iter().map(|p| p.bytes).sum::<u64>() + GOT.load(SeqCst),
        total: PACKS.iter().map(|p| p.bytes).sum(),
        error: ERROR.lock().unwrap().clone(),
    }
}

/// The one on its way is still finished, they are small.
pub fn stop() {
    STOP.store(true, SeqCst);
}

/// Fetch what is missing, in the background.
pub fn download() {
    if RUNNING.swap(true, SeqCst) {
        return;
    }
    STOP.store(false, SeqCst);
    ERROR.lock().unwrap().clear();
    crate::load::spawn(|| {
        for p in PACKS.iter() {
            if STOP.load(SeqCst) {
                break;
            }
            if wallpapers(p).is_empty()
                && let Err(e) = fetch(p)
            {
                log::warn!("interactive wallpapers: {}: {e:#}", p.id);
                *ERROR.lock().unwrap() = format!("Some did not download, try again: {e:#}");
            }
            GOT.store(0, SeqCst);
            let found = wallpapers(p).iter().map(|d| d.to_string_lossy().into_owned()).collect();
            cmd::send(Cmd::Downloaded(found));
        }
        RUNNING.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

fn fetch(p: &Pack) -> Result<()> {
    let home = dir().join(&p.id);
    let new = home.with_extension("new");
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    let done = library::unpack(&p.url, &p.sha256, &new, |n| {
        GOT.fetch_add(n, SeqCst);
    });
    let done = done.and_then(|()| {
        // Whatever is left of an earlier try.
        let _ = std::fs::remove_dir_all(&home);
        Ok(std::fs::rename(&new, &home)?)
    });
    if done.is_err() {
        let _ = std::fs::remove_dir_all(&new);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_complete_and_safe() {
        for p in PACKS.iter() {
            assert!(p.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "{}", p.id);
            assert!(p.url.starts_with('/') && p.url.contains("/releases/download/") && p.url.ends_with(".zip"));
            assert!(p.sha256.len() == 64 && p.bytes > 0 && !p.author.is_empty());
        }
        assert!(!ours(Path::new(r"C:\elsewhere\rain")));
    }
}
