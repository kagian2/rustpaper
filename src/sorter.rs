//! Downloads go into folders by their kind, a while after they are done.
//! Only what comes from now on; what was there before only when asked.

use std::{
    collections::HashMap,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};

use crate::{again, live, toast};

static ON: AtomicBool = AtomicBool::new(false);
/// Long enough to open it from the list of the browser.
const WAIT: Duration = Duration::from_secs(60);
const LOOK: Duration = Duration::from_secs(10);

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if on {
        START.call_once(|| drop(crate::load::spawn(run)));
    }
}

/// The folder for a file, by what is behind its last dot.
fn place(name: &str) -> Option<&'static str> {
    let (stem, end) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(match end.to_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "webp" | "bmp" | "svg" | "heic" | "avif" | "tif" | "tiff" | "ico" | "psd" | "raw" | "dng" => "Pictures",
        "mp4" | "mkv" | "mov" | "webm" | "avi" | "wmv" | "m4v" => "Videos",
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "opus" | "aac" | "wma" | "mid" => "Music",
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "odp" | "epub" => "Documents",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" | "iso" | "img" => "Archives",
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "appinstaller" | "bat" | "cmd" | "ps1" | "jar" | "apk" => "Programs",
        "ttf" | "otf" | "woff" | "woff2" => "Fonts",
        "crdownload" | "opdownload" | "part" | "partial" | "download" | "tmp" | "rustpaper" | "ini" | "lnk" | "url" | "!ut" | "bc!" | "aria2" => return None,
        _ => "Other",
    })
}

/// Files that lie in the folder itself and may be moved.
fn lying(folder: &Path) -> HashMap<PathBuf, u64> {
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
    all.filter_map(|e| {
        let m = e.metadata().ok()?;
        // Hidden and system files belong to somebody.
        let ours = m.is_file() && m.file_attributes() & 0x6 == 0 && place(&e.file_name().to_string_lossy()).is_some();
        ours.then(|| (e.path(), m.len()))
    })
    .collect()
}

/// Nobody writes or reads it at the moment.
fn free(f: &Path) -> bool {
    std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(f).is_ok() || f.metadata().is_ok_and(|m| m.permissions().readonly())
}

/// Parts of one download often have one name and lie beside it.
fn whole(f: &Path) -> bool {
    let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
    !["crdownload", "opdownload", "part", "partial", "download", "aria2", "!ut"].iter().any(|e| f.with_file_name(format!("{name}.{e}")).exists())
}

/// Where it went.
fn carry(f: &Path) -> Result<PathBuf> {
    let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let dir = f.parent().unwrap_or(f).join(place(&name).unwrap_or("Other"));
    ensure!(!dir.is_file(), "{} is a file", dir.display());
    std::fs::create_dir_all(&dir)?;
    let (stem, end) = name.rsplit_once('.').unwrap_or((&name, ""));
    let mut to = dir.join(&name);
    let mut n = 2;
    while to.exists() {
        to = dir.join(format!("{stem} ({n}).{end}"));
        n += 1;
    }
    std::fs::rename(f, &to)?;
    Ok(to)
}

/// Back to where they lay, and no empty folders stay.
fn back(all: Vec<(PathBuf, PathBuf)>) -> Result<()> {
    let mut wrong = 0;
    for (was, is) in &all {
        if was.exists() || std::fs::rename(is, was).is_err() {
            wrong += 1;
        } else if let Some(d) = is.parent() {
            // Does nothing while there is something in it.
            let _ = std::fs::remove_dir(d);
        }
    }
    ensure!(wrong == 0, "{wrong} of {} could not be moved", all.len());
    Ok(())
}

fn sort(files: Vec<PathBuf>) -> Vec<(PathBuf, PathBuf)> {
    files
        .into_iter()
        .filter_map(|f| match carry(&f) {
            Ok(to) => Some((f, to)),
            Err(e) => {
                log::warn!("downloads: {}: {e:#}", f.display());
                None
            }
        })
        .collect()
}

fn tell(done: Vec<(PathBuf, PathBuf)>) {
    let text = match &done[..] {
        [] => return,
        [(_, to)] => {
            let name = |p: Option<&Path>| p.and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy().into_owned();
            format!("{} is in {} now", name(Some(to)), name(to.parent()))
        }
        all => format!("{} downloads are sorted", all.len()),
    };
    let how = again::offer("The downloads are back where they were", move || back(done));
    toast::say(format!("{text}{how}"));
}

/// Everything that lies there, at once.
pub fn all() {
    static BUSY: Mutex<()> = Mutex::new(());
    crate::load::spawn(|| {
        let Ok(_one) = BUSY.try_lock() else { return };
        let Ok(folder) = live::downloads() else { return };
        let files: Vec<PathBuf> = lying(&folder).into_keys().filter(|f| whole(f) && free(f)).collect();
        if files.is_empty() {
            return toast::say("There is nothing to sort in Downloads");
        }
        tell(sort(files));
    });
}

/// What came since it began, and since when each has the size it has.
#[derive(Default)]
struct Book {
    old: Option<HashMap<PathBuf, u64>>,
    new: HashMap<PathBuf, (u64, Instant)>,
}

impl Book {
    /// Those whose time has come.
    fn look(&mut self, now: HashMap<PathBuf, u64>, at: Instant) -> Vec<PathBuf> {
        let Some(old) = &mut self.old else {
            self.old = Some(now);
            return Vec::new();
        };
        old.retain(|f, _| now.contains_key(f));
        self.new.retain(|f, _| now.contains_key(f));
        for (f, size) in now {
            if old.contains_key(&f) {
                continue;
            }
            let e = self.new.entry(f).or_insert((size, at));
            if e.0 != size {
                *e = (size, at);
            }
        }
        self.new.iter().filter(|(_, (_, since))| at.duration_since(*since) >= WAIT).map(|(f, _)| f.clone()).collect()
    }

    /// The user wants it there: it is never touched again.
    fn leave(&mut self, f: &Path) {
        self.new.remove(f);
        if let Some(o) = &mut self.old {
            o.insert(f.into(), 0);
        }
    }
}

fn run() {
    let mut book = Book::default();
    loop {
        if ON.load(SeqCst)
            && let Ok(folder) = live::downloads()
        {
            let due = book.look(lying(&folder), Instant::now());
            let ready: Vec<PathBuf> = due.into_iter().filter(|f| whole(f) && free(f)).collect();
            // Taken back, it stays.
            ready.iter().for_each(|f| book.leave(f));
            tell(sort(ready));
        } else {
            book = Book::default();
        }
        std::thread::sleep(LOOK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_and_takes_back() {
        let d = std::env::temp_dir().join("rustpaper-sorter");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Pictures")).unwrap();
        std::fs::create_dir_all(d.join("my folder")).unwrap();
        for f in ["a.PNG", "b.zip", "c.iso.part", "desktop.ini", "noend", "Pictures/a.PNG"] {
            std::fs::write(d.join(f), f).unwrap();
        }
        let files: Vec<_> = lying(&d).into_keys().collect();
        assert_eq!(files.len(), 2);
        let done = sort(files);
        assert!(d.join("Pictures/a (2).PNG").exists() && d.join("Archives/b.zip").exists() && !d.join("a.PNG").exists());
        back(done).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.PNG")).unwrap(), "a.PNG");
        // Ours is gone, the one with something in it is not.
        assert!(!d.join("Archives").exists() && d.join("Pictures/a.PNG").exists() && d.join("my folder").exists());
        let held = std::fs::File::open(d.join("b.zip")).unwrap();
        assert!(!free(&d.join("b.zip")));
        drop(held);
        assert!(free(&d.join("b.zip")) && whole(&d.join("b.zip")) && !whole(&d.join("c.iso")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn waits_until_it_is_done() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let now = |all: &[(&str, u64)]| all.iter().map(|(f, s)| (PathBuf::from(f), *s)).collect::<HashMap<_, _>>();
        let mut b = Book::default();
        assert!(b.look(now(&[("old.zip", 5)]), at(0)).is_empty());
        assert!(b.look(now(&[("old.zip", 5), ("new.zip", 5)]), at(10)).is_empty());
        // Still growing.
        assert!(b.look(now(&[("old.zip", 5), ("new.zip", 9)]), at(40)).is_empty());
        assert!(b.look(now(&[("old.zip", 5), ("new.zip", 9)]), at(80)).is_empty());
        assert_eq!(b.look(now(&[("old.zip", 5), ("new.zip", 9)]), at(101)), [PathBuf::from("new.zip")]);
        b.leave(Path::new("new.zip"));
        assert!(b.look(now(&[("old.zip", 5), ("new.zip", 9)]), at(300)).is_empty());
    }
}
