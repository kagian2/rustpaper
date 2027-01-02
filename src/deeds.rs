//! What the app wheel can do besides starting programs.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::SeqCst},
};

use serde_json::json;

use crate::{
    board, clips,
    cmd::{self, Cmd},
    handy, icons, menu, mini, overview, picker, quick, replay, scratch, shell, snip, spaces, start,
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

pub const ALL: [Deed; 53] = [
    deed("shot", '\u{E722}', "Screenshot"),
    deed("replay", '\u{E7C8}', "Save the last seconds"),
    deed("board", '\u{E767}', "Soundboard"),
    deed("play", '\u{E768}', "Play or pause"),
    deed("next", '\u{E893}', "Next song"),
    deed("previous", '\u{E892}', "Previous song"),
    deed("mic", '\u{E720}', "Mute microphone"),
    deed("mute", '\u{E74F}', "Mute sound"),
    deed("mixer", '\u{E9E9}', "Volume mixer"),
    deed("overlay", '\u{E950}', "Game overlay"),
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
    deed("curtain", '\u{E72E}', "Lock screen"),
    deed("color", '\u{EF3C}', "Pick a color"),
    deed("mini", '\u{E8A7}', "Small live view"),
    deed("awake", '\u{E7E8}', "Keep awake"),
    deed("plain", '\u{E77F}', "Paste as plain text"),
    deed("fix", '\u{E8D2}', "Fix what I typed"),
    deed("again", '\u{E7A7}', "Reopen what I closed"),
    deed("who", '\u{E9D9}', "Who is using this file?"),
    deed("find", '\u{E721}', "Find a file"),
    deed("convert", '\u{E895}', "Convert a file"),
    deed("rename", '\u{E8AC}', "Rename many files"),
    deed("phone", '\u{E8EA}', "Send to phone"),
    deed("shelf", '\u{E7B8}', "Put files on the shelf"),
    deed("sort", '\u{E8CB}', "Sort downloads"),
    deed("end", '\u{E711}', "End the program in use"),
    deed("paste-file", '\u{E8E5}', "Paste as a file"),
    deed("space-next", '\u{E76C}', "Next workspace"),
    deed("space-previous", '\u{E76B}', "Previous workspace"),
    deed("folder", '\u{E8F4}', "New folder"),
    deed("file", '\u{E8A5}', "New text file"),
    deed("paste", '\u{E77F}', "Paste"),
    deed("refresh", '\u{E72C}', "Refresh"),
    deed("icons", '\u{E7B3}', "Show or hide icons"),
    deed("terminal", '\u{E756}', "Terminal"),
    deed("display", '\u{E7F4}', "Display settings"),
    deed("explorer", '\u{E777}', "Restart Explorer"),
    deed("more", '\u{E712}', "More options"),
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
        "mute" => drop(crate::load::spawn(|| {
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
            status::tune(&[String::new()], Tune::Quiet);
        })),
        "mixer" => quick::mixer(),
        "overlay" => crate::hud::toggle(),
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
        "sleep" => drop(crate::load::spawn(|| unsafe { windows::Win32::System::Power::SetSuspendState(false, false, false) })),
        "curtain" => cmd::send(Cmd::Curtain),
        "color" => snip::pick_color(),
        "mini" => mini::toggle(),
        "awake" => handy::stay_awake(),
        "explorer" => {
            if let Err(e) = handy::restart_explorer() {
                log::warn!("Explorer: {e:#}");
            }
        }
        "plain" => handy::paste_plain(),
        "fix" => crate::fix::typing(),
        "again" => crate::again::back(),
        "who" => crate::who::ask(),
        "find" => crate::seek::open(),
        "convert" => crate::convert::ask(),
        "rename" => crate::rename::ask(),
        "phone" => crate::phone::ask(),
        "shelf" => crate::shelf::ask(),
        "sort" => crate::sorter::all(),
        "end" => crate::focus::end(),
        "paste-file" => handy::paste_file(),
        "space-next" | "space-previous" if spaces::on() => spaces::hop(spaces::Hop::Step { back: id.ends_with("previous"), along: false }),
        "folder" => handy::create(true),
        "file" => handy::create(false),
        "paste" => handy::desk(handy::PASTE),
        "refresh" => handy::desk(handy::REFRESH),
        "icons" => handy::desk(handy::ICONS),
        "terminal" => handy::terminal(),
        "display" => open("ms-settings:display"),
        "more" => menu::theirs(),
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
    crate::load::spawn(|| {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut all = icons::programs().unwrap_or_default();
        all.sort_by_key(|a| a.0.to_lowercase());
        *PROGRAMS.lock().unwrap() = Some(all.iter().map(|(name, id)| json!([id, name])).collect());
        cmd::send(Cmd::Report);
        // The file each of them starts takes a little longer to find out.
        let files = all.iter().filter_map(|(name, id)| Some(json!([crate::apps::file(id)?, name]))).collect();
        *FILES.lock().unwrap() = Some(files);
        READING.store(false, SeqCst);
        cmd::send(Cmd::Report);
    });
}

static FILES: Mutex<Option<serde_json::Value>> = Mutex::new(None);

/// The file name of each program, and its name.
pub fn files() -> Option<serde_json::Value> {
    FILES.lock().unwrap().clone()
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
