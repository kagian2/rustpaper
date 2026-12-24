//! Log to `%LOCALAPPDATA%\RustPaper\rustpaper.log`, and to the console in
//! debug builds. Past 1 MB the log moves to `rustpaper.old.log` at next start.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::Mutex,
    time::Instant,
};

use log::{Level, LevelFilter, Log, Metadata, Record};

struct Logger {
    file: Option<Mutex<File>>,
    began: Instant,
}

const LIMIT: u64 = 1024 * 1024;

pub fn start() {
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
    }));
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
