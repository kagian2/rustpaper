//! Log to `%LOCALAPPDATA%\RustPaper\rustpaper.log`, and to the console in
//! debug builds. Past 1 MB the log moves to `rustpaper.old.log` at next start.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use log::{Level, LevelFilter, Log, Metadata, Record};

struct Logger {
    file: Option<Mutex<File>>,
    began: Instant,
}

const LIMIT: u64 = 1024 * 1024;

static BEGAN: LazyLock<Instant> = LazyLock::new(Instant::now);

pub fn start() {
    LazyLock::force(&BEGAN);
    let dir = crate::config::local_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("rustpaper.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LIMIT) {
        let _ = std::fs::rename(&path, dir.join("rustpaper.old.log"));
    }
    let file = OpenOptions::new().create(true).append(true).open(path).ok().map(Mutex::new);
    if log::set_boxed_logger(Box::new(Logger { file, began: Instant::now() })).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
    std::panic::set_hook(Box::new(|info| {
        log::error!("crashed: {info}");
        crate::genie::repair();
        again();
    }));
}

/// The program that is running for good; not one that copies a film.
pub static STAYS: AtomicBool = AtomicBool::new(false);
/// For the copy that follows one that crashed.
pub const AGAIN: &str = "RUSTPAPER_AGAIN";

/// After a crash another copy goes on, and puts back what was changed. Not
/// when it was right at the start, where that would never end.
fn again() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !STAYS.load(SeqCst) || BEGAN.elapsed() < Duration::from_secs(30) || ONCE.swap(true, SeqCst) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        if std::process::Command::new(exe).env(AGAIN, "1").spawn().is_ok() {
            // Windows would keep this one for seconds to write a report, with
            // all of its windows still there.
            unsafe {
                let _ = TerminateProcess(GetCurrentProcess(), 1);
            }
        }
    }
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= if m.target().starts_with("rustpaper") { Level::Debug } else { Level::Warn }
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let line = format!("{:9.3} {:5} {}\n", self.began.elapsed().as_secs_f64(), r.level(), r.args());
        if let Some(f) = &self.file {
            let _ = f.lock().unwrap_or_else(|e| e.into_inner()).write_all(line.as_bytes());
        }
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
    }

    fn flush(&self) {}
}
