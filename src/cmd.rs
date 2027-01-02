//! Messages to the engine thread, from the tray, settings window, command line
//! and Windows itself.

use std::{
    collections::VecDeque,
    sync::{Mutex, OnceLock},
};

use windows::Win32::{Foundation::HANDLE, System::Threading::*};

use crate::config::Adjust;

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// `None` means every monitor.
    Set { source: String, monitor: Option<String> },
    Add(String),
    /// A file for the soundboard.
    Sound(String),
    Remove(String),
    Import,
    /// Fetch the wallpaper library, or stop doing so.
    Download(bool),
    /// Fetch the large optional part of it.
    More,
    /// Library files that are ready to use.
    Downloaded(Vec<String>),
    /// Settings changed in the window: section, key, value. Without a key, the
    /// value holds several of them.
    Change(String, String, serde_json::Value),
    /// The same while a slider moves. It is not written to disk.
    Slide(String, String, serde_json::Value),
    Autostart(bool),
    Pause(Option<bool>),
    Next,
    /// One monitor's next or previous wallpaper: the one at this point, or all.
    Step { back: bool, at: Option<(i32, i32)> },
    /// Open the picker for the monitor at this point.
    Pick((i32, i32)),
    /// What was picked. `covered`: the picker hides the change from view.
    Take { source: String, monitor: String, back: bool, covered: bool },
    Mute,
    /// Add what is on screen to the favorites, or take it out.
    Like,
    Reload,
    /// Windows moved around; check visibility now instead of at the next tick.
    Look,
    /// Change how one wallpaper looks; `None` puts it back.
    Adjust { source: String, adjust: Option<Adjust>, save: bool },
    /// One of the settings a web wallpaper brings itself; `None` resets all.
    Property { source: String, change: Option<(String, serde_json::Value)>, save: bool },
    /// Save, use or drop a look of the whole desktop.
    Profile { name: String, how: Keep },
    /// Save a setup as a file: which one, or none for how it is now.
    Pack { name: Option<String>, to: String },
    /// A setup from a file, with its wallpaper.
    Setup { name: String, look: serde_json::Value, wallpaper: Option<String> },
    /// Begin the screensaver now.
    Saver,
    /// A picture for the icon of this program.
    Icon { app: String, file: String },
    /// The same for a folder, where it can also be a color.
    Folder { path: String, look: String },
    /// Show the lock screen now.
    Curtain,
    /// Get the interactive wallpapers, or stop doing so.
    Extras(bool),
    Favorite(String, bool),
    /// Take another wallpaper program off this PC.
    Uninstall(String),
    /// Wallpapers that have a new place: old and new.
    Moved(Vec<(String, String)>),
    Notice(String),
    /// Copy how it looks now, and open the page to send it.
    SendLook,
    /// Look for a new version now.
    Update,
    /// Quit and start again.
    Restart,
    /// All settings back to how they came. Wallpapers stay.
    Reset,
    /// The first wallpapers are here.
    Started,
    Locked(bool),
    DisplayOff(bool),
    /// The settings window wants fresh numbers.
    Report,
    /// Measure what each part costs.
    Load,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Keep {
    Save,
    Use,
    Drop,
}

static QUEUE: Mutex<VecDeque<Cmd>> = Mutex::new(VecDeque::new());
static WAKE: OnceLock<usize> = OnceLock::new();

/// Signalled whenever a command is waiting.
pub fn wake_event() -> HANDLE {
    HANDLE(*WAKE.get_or_init(|| unsafe { CreateEventW(None, false, false, None).expect("event").0 as usize }) as _)
}

pub fn send(cmd: Cmd) {
    QUEUE.lock().unwrap().push_back(cmd);
    unsafe {
        let _ = SetEvent(wake_event());
    }
}

pub fn next() -> Option<Cmd> {
    QUEUE.lock().unwrap().pop_front()
}

pub const HELP: &str = "\
RustPaper: live wallpapers that stay off your GPU

  rustpaper                             start, or open settings if running
  rustpaper set <wallpaper> [monitor]   monitor is a number, 1 for DISPLAY1
  rustpaper pause | resume | next | previous | reload | settings | quit
  rustpaper pick [next|previous|take|close]
                                        open the picker, or steer it
  rustpaper start | overview | clipboard
                                        open or close one of them
  rustpaper profile <name>              use a saved look of the desktop
  rustpaper profile save|drop <name>    save the one of now, or forget one
  rustpaper saver                       begin the screensaver now
  rustpaper tile left|right|up|down [move|size]
                                        use the window there, change places
                                        with it, or move the line between
  rustpaper tile float | monitor        let the window in use float, or stop
                                        arranging windows on its monitor
  rustpaper tile fill                   let it fill the monitor for a moment
  rustpaper space <n>|next|previous [move]
                                        go to a workspace of the monitor with
                                        the mouse, or send the window there
  rustpaper lock                        show the lock screen
  rustpaper fix|reopen                  correct what was just typed, open again
                                        what was closed last
  rustpaper color|mini|awake            copy a color, a small live view of the
                                        window in use, keep the PC awake
  rustpaper explorer                    restart Explorer
  rustpaper find                        find any file by its name
  rustpaper convert|rename|phone|shelf  for the files chosen in a folder: make
                                        another kind, new names, to the phone,
                                        into the island
  rustpaper sort                        put downloads into folders by kind
  rustpaper top                         keep the window in use above others
  rustpaper snip                        take a screenshot
  rustpaper board                       open the soundboard
  rustpaper replay                      save the last seconds of a game
  rustpaper scratch                     bring up the chosen program, or send
                                        it away
  rustpaper load                        write into the log what each part of
                                        RustPaper costs the processor
  rustpaper snapshot <shader> <out.png> render one frame to a file

<wallpaper> is an image, GIF, video, .html or .glsl file, a web address, a
Lively or Wallpaper Engine project folder.";

/// Parse command-line words meant for a running copy. `settings` is not here
/// because the UI thread handles it.
pub fn parse(words: &[&str]) -> Option<Cmd> {
    Some(match words {
        ["set", source] => Cmd::Set { source: source.to_string(), monitor: None },
        ["set", source, n] => {
            let n: u32 = n.parse().ok()?;
            Cmd::Set { source: source.to_string(), monitor: Some(format!(r"\\.\DISPLAY{n}")) }
        }
        ["pause"] => Cmd::Pause(Some(true)),
        ["resume"] => Cmd::Pause(Some(false)),
        ["next"] => Cmd::Next,
        ["previous"] => Cmd::Step { back: true, at: None },
        ["profile", name] => Cmd::Profile { name: name.to_string(), how: Keep::Use },
        ["profile", "save", name] => Cmd::Profile { name: name.to_string(), how: Keep::Save },
        ["profile", "drop", name] => Cmd::Profile { name: name.to_string(), how: Keep::Drop },
        ["saver"] => Cmd::Saver,
        ["lock"] => Cmd::Curtain,
        ["reload"] => Cmd::Reload,
        ["load"] => Cmd::Load,
        ["quit"] => Cmd::Quit,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        let set = |m: Option<&str>| Cmd::Set { source: "a b.mp4".into(), monitor: m.map(Into::into) };
        assert_eq!(parse(&["set", "a b.mp4"]), Some(set(None)));
        assert_eq!(parse(&["set", "a b.mp4", "2"]), Some(set(Some(r"\\.\DISPLAY2"))));
        assert_eq!(parse(&["set", "a b.mp4", "two"]), None);
        assert_eq!(parse(&["resume"]), Some(Cmd::Pause(Some(false))));
        assert_eq!(parse(&["frobnicate"]), None);
        let profile = |name: &str, how| Some(Cmd::Profile { name: name.into(), how });
        assert_eq!(parse(&["profile", "At work"]), profile("At work", Keep::Use));
        assert_eq!(parse(&["profile", "save", "At work"]), profile("At work", Keep::Save));
        assert_eq!(parse(&["profile"]), None);
    }
}
