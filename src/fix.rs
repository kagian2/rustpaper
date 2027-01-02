//! Puts right what was typed with Caps Lock on, or with the keyboard of
//! another language. Only when asked to: nothing that is typed is watched.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    System::DataExchange::GetClipboardSequenceNumber,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{clips, handy, platform, tap, toast};

/// A key by its place on the keyboard, and whether Shift is down.
type Stroke = (u32, bool);

/// All keys that write something.
fn strokes() -> impl Iterator<Item = Stroke> {
    (0x02..=0x0D).chain(0x10..=0x1B).chain(0x1E..=0x29).chain(0x2B..=0x35).chain([0x39, 0x56]).flat_map(|k| [(k, false), (k, true)])
}

/// What a key writes. Accents wait in Windows for the next one.
fn write((place, shift): Stroke, on: HKL) -> (i32, String) {
    let mut keys = [0u8; 256];
    if shift {
        keys[VK_SHIFT.0 as usize] = 0x80;
    }
    let mut out = [0u16; 8];
    let n = unsafe { ToUnicodeEx(MapVirtualKeyExW(place, MAPVK_VSC_TO_VK_EX, Some(on)), place, &keys, &mut out, 0, Some(on)) };
    (n, String::from_utf16_lossy(&out[..n.clamp(0, 8) as usize]))
}

/// How every sign of a keyboard is typed.
struct Board {
    id: isize,
    signs: HashMap<char, Vec<Stroke>>,
}

fn one(text: &str) -> Option<char> {
    let mut all = text.chars();
    all.next().filter(|c| all.next().is_none() && !c.is_control())
}

impl Board {
    fn new(id: HKL) -> Self {
        let mut signs = HashMap::new();
        let mut accents = Vec::new();
        for s in strokes() {
            match write(s, id) {
                (n, _) if n < 0 => {
                    accents.push(s);
                    // Nothing may be left waiting.
                    write((0x39, false), id);
                }
                (_, text) => drop(one(&text).map(|c| signs.entry(c).or_insert(vec![s]))),
            }
        }
        for a in accents {
            for s in strokes() {
                write(a, id);
                let (n, text) = write(s, id);
                if n < 0 {
                    write((0x39, false), id);
                } else if let Some(c) = one(&text) {
                    signs.entry(c).or_insert(vec![a, s]);
                }
            }
        }
        Self { id: id.0 as isize, signs }
    }

    fn has(&self, word: &str) -> bool {
        word.chars().all(|c| !c.is_alphabetic() || self.signs.contains_key(&c))
    }

    /// The same keys on another keyboard.
    fn as_on(&self, text: &str, to: &Board) -> String {
        let on = HKL(to.id as _);
        let mut out = String::new();
        for c in text.chars() {
            match self.signs.get(&c).filter(|_| !c.is_whitespace()) {
                Some(all) => all.iter().for_each(|s| out.push_str(&write(*s, on).1)),
                None => {
                    // An accent that waits stands for itself.
                    out.push_str(write((0x39, false), on).1.trim_end_matches(' '));
                    out.push(c);
                }
            }
        }
        out.push_str(write((0x39, false), on).1.trim_end_matches(' '));
        out
    }
}

/// "hELLO", or "HELLO".
fn turned(word: &str) -> bool {
    let mut letters = word.chars().filter(|c| c.is_lowercase() || c.is_uppercase());
    let Some(first) = letters.next() else { return false };
    let rest: Vec<char> = letters.collect();
    !rest.is_empty() && rest.iter().all(|c| c.is_uppercase()) && (first.is_lowercase() || first.is_uppercase())
}

fn turn(text: &str) -> String {
    let mut out: Vec<char> = text.chars().flat_map(|c| if c.is_lowercase() { c.to_uppercase().collect::<Vec<_>>() } else { c.to_lowercase().collect() }).collect();
    // Greek has another s at the end of a word.
    for i in 0..out.len() {
        let letter = |i: Option<usize>| i.and_then(|i| out.get(i)).is_some_and(|c| c.is_alphabetic());
        if out[i] == 'σ' && letter(i.checked_sub(1)) && !letter(Some(i + 1)) {
            out[i] = 'ς';
        }
    }
    out.into_iter().collect()
}

/// Where the last words begin for which this holds.
fn last(text: &str, is: impl Fn(&str) -> bool) -> usize {
    let mut from = text.len();
    for word in text.split_inclusive(char::is_whitespace).rev() {
        if !is(word.trim()) {
            break;
        }
        from -= word.len();
    }
    from
}

#[derive(Debug, PartialEq)]
enum How {
    Case,
    /// To the keyboard with this id.
    Keys(isize),
}

/// `all`: the keyboards there are, the one in use first. `whole`: somebody
/// chose this text, so all of it is meant and not just its end.
fn repair(text: &str, all: &[Board], whole: bool) -> Option<(String, How)> {
    let cased = |w: &str| turned(w) || w.chars().filter(|c| c.is_alphabetic()).count() < 2;
    let from = if whole { 0 } else { last(text, cased) };
    if text[from..].split_whitespace().any(turned) && text[from..].split_whitespace().all(cased) {
        return Some((format!("{}{}", &text[..from], turn(&text[from..])), How::Case));
    }
    let word = text.split_whitespace().rev().find(|w| w.chars().any(char::is_alphabetic))?;
    let typed = all.iter().position(|b| if whole { b.has(text) } else { b.has(word) })?;
    let from = if whole { 0 } else { last(text, |w| all[typed].has(w)) };
    // The next one that makes something else out of it.
    (1..all.len()).map(|i| &all[(typed + i) % all.len()]).find_map(|to| {
        let new = all[typed].as_on(&text[from..], to);
        (new != text[from..]).then(|| (format!("{}{new}", &text[..from]), How::Keys(to.id)))
    })
}

fn boards(first: HKL) -> Vec<Board> {
    let mut all = [HKL::default(); 16];
    let n = unsafe { GetKeyboardLayoutList(Some(&mut all)) }.clamp(0, 16) as usize;
    let mut all = all[..n].to_vec();
    all.sort_by_key(|k| *k != first);
    all.into_iter().map(Board::new).collect()
}

/// Ctrl and Insert also copies, and does not end a program in a terminal.
fn copy() -> Option<String> {
    let before = unsafe { GetClipboardSequenceNumber() };
    tap::press(&[VK_CONTROL.0, VK_INSERT.0]);
    let began = Instant::now();
    while unsafe { GetClipboardSequenceNumber() } == before {
        if began.elapsed() > Duration::from_millis(350) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    std::thread::sleep(Duration::from_millis(30));
    // Without a choice, some editors copy the whole line with its end.
    clips::text_now().filter(|t| !t.trim().is_empty() && !t.ends_with('\n'))
}

/// What is chosen in the window in use, or the line up to the cursor.
pub fn typing() {
    crate::load::spawn(|| {
        if !handy::let_go() {
            return;
        }
        let front = platform::front();
        if matches!(platform::class_name(front).as_str(), "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS" | "Progman" | "WorkerW") || platform::game_in_front() {
            return toast::say("Text cannot be corrected here");
        }
        let kept = clips::keep();
        let (thread, mut info) = (unsafe { GetWindowThreadProcessId(front, None) }, GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() });
        let _ = unsafe { GetGUIThreadInfo(thread, &mut info) };
        let whole = copy();
        let text = whole.clone().or_else(|| {
            tap::press(&[VK_SHIFT.0, VK_HOME.0]);
            std::thread::sleep(Duration::from_millis(40));
            copy()
        });
        let Some(text) = text.filter(|t| t.len() < 200_000) else {
            clips::bring(kept);
            return toast::say("Put the cursor behind the text, or choose it first");
        };
        let all = boards(unsafe { GetKeyboardLayout(thread) });
        match repair(&text, &all, whole.is_some()) {
            Some((new, how)) if platform::front() == front => {
                clips::put_quietly(&new);
                tap::paste();
                match how {
                    How::Case if unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0 => tap::press(&[VK_CAPITAL.0]),
                    How::Case => {}
                    How::Keys(to) => {
                        let to_window = if info.hwndFocus.is_invalid() { front } else { info.hwndFocus };
                        let _ = unsafe { PostMessageW(Some(to_window), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(to)) };
                    }
                }
                // The program takes it when it gets to it.
                std::thread::sleep(Duration::from_millis(400));
            }
            Some(_) => {}
            None => {
                if whole.is_none() {
                    tap::press(&[VK_RIGHT.0]);
                }
                toast::say(if all.len() < 2 { "Nothing to correct. Add a second keyboard language in Windows to change between them." } else { "Nothing to correct here" });
            }
        }
        clips::bring(kept);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two small keyboards, without asking Windows.
    fn two() -> Option<[Board; 2]> {
        // Only what this PC has can be asked.
        let all = boards(HKL::default());
        let find = |lang: isize| all.iter().position(|b| b.id & 0x3ff == lang);
        let (en, el) = (find(9)?, find(8)?);
        let mut all: Vec<Option<Board>> = all.into_iter().map(Some).collect();
        Some([all[en].take()?, all[el].take()?])
    }

    #[test]
    fn caps_lock_is_turned() {
        let fix = |t| repair(t, &[], false).map(|r| r.0);
        assert_eq!(fix("hELLO wORLD").as_deref(), Some("Hello World"));
        assert_eq!(fix("This is fine, bUT THIS IS NOT").as_deref(), Some("This is fine, But this is not"));
        assert_eq!(fix("ΤΟΥΣ ΦΙΛΟΥΣ").as_deref(), Some("τους φιλους"));
        assert_eq!(fix("all is well"), None);
        assert_eq!(fix(""), None);
    }

    #[test]
    fn the_other_keyboard() {
        let Some(all) = crate::load::spawn(two).join().unwrap() else { return println!("this PC has no Greek and English keyboard") };
        let [en, el] = [all[0].id, all[1].id];
        crate::load::spawn(move || {
            let fix = |t, whole| repair(t, &all, whole);
            assert_eq!(fix("geia soy", false), Some(("γεια σου".into(), How::Keys(el))));
            assert_eq!(fix("καλα, geia", false).unwrap().0, "καλα, γεια");
            assert_eq!(fix("ηελλο", false), Some(("hello".into(), How::Keys(en))));
            assert_eq!(fix("kal;hm;era", true).unwrap().0, "καλήμέρα");
            assert_eq!(fix("καλημέρα", true).unwrap().0, "kalhm;era");
        })
        .join()
        .unwrap();
    }

    /// In a text box of its own, on the second monitor.
    #[test]
    #[ignore]
    fn corrects_a_real_text_box() {
        let out = std::env::temp_dir().join("rustpaper-fix.txt");
        let run = format!("Add-Type -AssemblyName System.Windows.Forms
            $f = New-Object System.Windows.Forms.Form; $f.Text = 'RP fix'; $f.StartPosition = 'Manual'; $f.SetBounds(2300, 200, 500, 200)
            $t = New-Object System.Windows.Forms.TextBox; $t.Width = 400; $t.Text = 'Well, hELLO wORLD'; $f.Controls.Add($t)
            $f.add_Shown({{ $f.Activate(); $t.Focus(); $t.SelectionStart = 99 }})
            $n = New-Object System.Windows.Forms.Timer; $n.Interval = 200; $n.add_Tick({{ [IO.File]::WriteAllText('{}', $t.Text) }}); $n.Start()
            $e = New-Object System.Windows.Forms.Timer; $e.Interval = 9000; $e.add_Tick({{ $f.Close() }}); $e.Start(); [System.Windows.Forms.Application]::Run($f)", out.display());
        let mut child = std::process::Command::new("powershell.exe").args(["-NoProfile", "-STA", "-Command", &run]).spawn().unwrap();
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        for _ in 0..80 {
            wait(50);
            if crate::switcher::title(platform::front()) == "RP fix" {
                break;
            }
        }
        wait(400);
        assert_eq!(crate::switcher::title(platform::front()), "RP fix");
        let before = clips::text_now();
        typing();
        wait(1700);
        let first = std::fs::read_to_string(&out).unwrap_or_default();
        typing();
        wait(1700);
        let second = std::fs::read_to_string(&out).unwrap_or_default();
        let after = clips::text_now();
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&out);
        println!("{first} | {second}");
        assert_eq!((first.as_str(), before == after), ("Well, Hello World", true));
    }
}
