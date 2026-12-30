//! What the app wheel can do besides starting programs.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::SeqCst},
};

use serde_json::json;

use crate::{
    board, clips,
    cmd::{self, Cmd},
    icons, overview, picker, quick, replay, scratch, shell, snip, start,
    status::{self, Tune},
    tap, volume,
};

/// Before the name of one in the settings.
pub const MARK: &str = "do:";

pub struct Deed {
    pub id: &'static str,
    pub sign: char,
    pub name: &'static str,
}

const fn deed(id: &'static str, sign: char, name: &'static str) -> Deed {
    Deed { id, sign, name }
}

pub const ALL: [Deed; 25] = [
    deed("shot", '\u{E722}', "Screenshot"),
    deed("replay", '\u{E7C8}', "Save the last seconds"),
    deed("board", '\u{E767}', "Soundboard"),
    deed("play", '\u{E768}', "Play or pause"),
    deed("next", '\u{E893}', "Next song"),
    deed("previous", '\u{E892}', "Previous song"),
    deed("mic", '\u{E720}', "Mute microphone"),
    deed("mute", '\u{E74F}', "Mute sound"),
    deed("mixer", '\u{E9E9}', "Volume mixer"),
    deed("quick", '\u{E9F5}', "Quick settings"),
    deed("clips", '\u{F0E3}', "Clipboard"),
    deed("windows", '\u{E7C4}', "All windows"),
    deed("desktop", '\u{E7F4}', "Show desktop"),
    deed("top", '\u{E718}', "Keep on top"),
    deed("scratch", '\u{E8A7}', "Scratchpad"),
    deed("task", '\u{E9D9}', "Task Manager"),
    deed("downloads", '\u{E896}', "Downloads"),
    deed("wallpaper", '\u{E8B9}', "Pick wallpaper"),
    deed("another", '\u{E72A}', "Next wallpaper"),
    deed("pause", '\u{E769}', "Pause wallpaper"),
    deed("dark", '\u{E708}', "Dark mode"),
    deed("settings", '\u{E713}', "RustPaper settings"),
    deed("system", '\u{E770}', "Windows settings"),
    deed("lock", '\u{E72E}', "Lock"),
    deed("sleep", '\u{E708}', "Sleep"),
];

pub fn find(id: &str) -> Option<&'static Deed> {
    let id = id.strip_prefix(MARK)?;
    ALL.iter().find(|d| d.id == id)
}

/// The sign of it now.
pub fn sign(d: &Deed) -> char {
    if d.id == "mic" && volume::now().mic_off { '\u{F781}' } else { d.sign }
}

pub fn run(id: &str) {
    let open = icons::launch;
    // The keys of a keyboard for these reach every player.
    let (play, next, previous) = (0xB3, 0xB0, 0xB1);
    match id.trim_start_matches(MARK) {
        "shot" if snip::on() => snip::open(),
        "shot" => open("ms-screenclip:"),
        "replay" => replay::save(),
        "board" => board::open(),
        "play" => tap::press(&[play]),
        "next" => tap::press(&[next]),
        "previous" => tap::press(&[previous]),
        "mic" => volume::toggle_mic(),
        "mute" => drop(std::thread::spawn(|| {
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
            status::tune(&[String::new()], Tune::Quiet);
        })),
        "mixer" => quick::mixer(),
        "quick" => quick::toggle(),
        "clips" if clips::on() => start::clips(),
        "windows" if overview::on() => overview::toggle(),
        // The Windows key and D.
        "desktop" => tap::press(&[0x5B, 0x44]),
        "top" => shell::keep_on_top(),
        "scratch" => scratch::toggle(),
        "task" => open("taskmgr.exe"),
        "downloads" => open("shell:Downloads"),
        "wallpaper" => picker::command("open"),
        "another" => cmd::send(Cmd::Step { back: false, at: None }),
        "pause" => cmd::send(Cmd::Pause(None)),
        "dark" => quick::turn_dark(),
        "settings" => crate::ui::ask_settings(),
        "system" => open("ms-settings:"),
        "lock" => drop(unsafe { windows::Win32::System::Shutdown::LockWorkStation() }),
        "sleep" => drop(std::thread::spawn(|| unsafe { windows::Win32::System::Power::SetSuspendState(false, false, false) })),
        other => log::warn!("app wheel: {other} is turned off, or unknown"),
    }
}

/// For the settings page.
pub fn list() -> serde_json::Value {
    ALL.iter().map(|d| json!([format!("{MARK}{}", d.id), d.name])).collect()
}

/// All programs, once the settings page wants them.
static PROGRAMS: Mutex<Option<serde_json::Value>> = Mutex::new(None);

pub fn read_programs() {
    static READING: AtomicBool = AtomicBool::new(false);
    if READING.swap(true, SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut all = icons::programs().unwrap_or_default();
        all.sort_by_key(|a| a.0.to_lowercase());
        *PROGRAMS.lock().unwrap() = Some(all.into_iter().map(|(name, id)| json!([id, name])).collect());
        READING.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

pub fn programs() -> Option<serde_json::Value> {
    PROGRAMS.lock().unwrap().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_deed_is_there_once() {
        for (i, d) in ALL.iter().enumerate() {
            assert!(ALL[i + 1..].iter().all(|o| o.id != d.id && o.name != d.name), "{}", d.id);
            assert!(find(&format!("{MARK}{}", d.id)).is_some());
        }
        assert!(find("shot").is_none(), "a program could have that name");
    }
}
