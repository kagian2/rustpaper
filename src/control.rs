//! Cross-thread / cross-wndproc control flags.
//!
//! The window procedures run inside `DispatchMessage` on the main thread while
//! the render loop also runs on the main thread between message pumps, so these
//! are shared through simple atomics rather than channels.

use std::sync::atomic::{AtomicBool, Ordering};

pub static USER_PAUSED: AtomicBool = AtomicBool::new(false);
pub static QUIT: AtomicBool = AtomicBool::new(false);
pub static RELOAD: AtomicBool = AtomicBool::new(false);

pub fn user_paused() -> bool {
    USER_PAUSED.load(Ordering::Relaxed)
}
pub fn toggle_pause() {
    USER_PAUSED.fetch_xor(true, Ordering::Relaxed);
}
pub fn request_quit() {
    QUIT.store(true, Ordering::Relaxed);
}
pub fn quit_requested() -> bool {
    QUIT.load(Ordering::Relaxed)
}
pub fn request_reload() {
    RELOAD.store(true, Ordering::Relaxed);
}
pub fn take_reload() -> bool {
    RELOAD.swap(false, Ordering::Relaxed)
}

// Tray menu command identifiers.
pub const CMD_TOGGLE_PAUSE: usize = 1;
pub const CMD_OPEN_CONFIG: usize = 2;
pub const CMD_RELOAD: usize = 3;
pub const CMD_QUIT: usize = 4;
