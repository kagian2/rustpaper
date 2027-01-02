//! Finds files by name while one types, over the folder in use: Ctrl+F there.
//! Every file is known already, see `index.rs`. Where it is not, the folder is
//! gone through, which takes a moment.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::Direct2D::ID2D1Bitmap,
    System::Com::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{
    find, geom::Rect, here, icons::{self, Icon},
    index::{self, Found},
    paint::{Align, Canvas, rect},
    panel::{self, Field, In, Page, Roll, Turn},
    platform, toast,
};

const WIDE: f32 = 680.0;
const HEAD: f32 = 56.0;
const ROW: f32 = 46.0;
const ROWS: usize = 9;
const FOOT: f32 = 34.0;
const MOST: usize = 200;

/// What was found for what, and how long ago it was asked for.
type Answer = (String, bool, Result<Vec<Found>, String>);

struct Seek {
    field: Field,
    /// The folder in use, if it has a place on a drive.
    folder: Option<PathBuf>,
    window: isize,
    at: Option<Rect>,
    /// Everywhere, and not only in the folder.
    all: bool,
    found: Vec<Found>,
    roll: Roll,
    wrong: String,
    answered: bool,
    ask: Sender<(String, bool)>,
    /// Goes up with every letter, so an old search stops.
    turn: Arc<AtomicU32>,
    answers: Receiver<Answer>,
    icons: HashMap<String, Option<ID2D1Bitmap>>,
    want: Sender<String>,
    pictures: Receiver<(String, Icon)>,
}

// Pictures belong to the device of the panel's thread, where it is drawn.
unsafe impl Send for Seek {}

/// Files with the same ending look the same, except programs and the like.
fn kind(f: &Found) -> String {
    if f.folder {
        return "folder".into();
    }
    let end = Path::new(&f.name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ["exe", "lnk", "ico", "url", "cur"].contains(&end.as_str()) { f.path.clone() } else { format!(".{end}") }
}

/// Go through a folder that is not known. Not forever.
fn walk(folder: &Path, typed: &str, still: impl Fn() -> bool) -> Vec<Found> {
    let words = index::fold(typed);
    let words: Vec<&str> = words.split_whitespace().collect();
    let (mut out, mut left, mut seen) = (Vec::new(), std::collections::VecDeque::from([folder.to_path_buf()]), 0);
    while let Some(f) = left.pop_front() {
        for e in std::fs::read_dir(f).into_iter().flatten().flatten() {
            seen += 1;
            let Ok(kind) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            let small = index::fold(&name);
            if words.iter().all(|w| small.contains(w)) {
                out.push(Found { path: e.path().to_string_lossy().into_owned(), folder: kind.is_dir(), size: if kind.is_dir() { 0 } else { e.metadata().map_or(0, |m| m.len()) }, name });
            }
            if kind.is_dir() {
                left.push_back(e.path());
            }
        }
        if out.len() >= MOST || seen > 300_000 || !still() {
            break;
        }
    }
    out.sort_by_key(|f| (!index::fold(&f.name).starts_with(words.first().unwrap_or(&"")), f.name.len()));
    out.truncate(MOST);
    out
}

fn look(typed: &str, folder: Option<&Path>, still: impl Fn() -> bool) -> Result<Vec<Found>> {
    match folder {
        // In a folder somebody chose nothing is too dull.
        Some(f) => Ok(index::find(typed, Some(f), |_| false, MOST).unwrap_or_else(|| walk(f, typed, still))),
        None => match index::find(typed, None, find::dull, MOST) {
            Some(f) => Ok(f),
            None => Ok(find::Files::open()?.find(typed)?.into_iter().map(|(name, path)| Found { folder: Path::new(&path).is_dir(), size: 0, name, path }).collect()),
        },
    }
}

/// Open it over the folder in use, or for everything.
pub fn open() {
    let front = platform::front().0 as isize;
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let front = HWND(front as _);
        let is = platform::class_name(front) == "CabinetWClass";
        let folder = is.then(|| here::at(front).and_then(|v| v.folder()).ok()).flatten();
        let mut r = RECT::default();
        let at = is.then(|| unsafe { GetWindowRect(front, &mut r) }.ok().map(|_| Rect::from(r))).flatten();
        panel::open(seek(folder, if is { front.0 as isize } else { 0 }, at));
    });
}

fn seek(folder: Option<PathBuf>, window: isize, at: Option<Rect>) -> Seek {
    let (ask, asked) = channel::<(String, bool)>();
    let (answer, answers) = channel();
    let turn = Arc::new(AtomicU32::new(0));
    let base = folder.clone();
    let now = turn.clone();
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        while let Ok(first) = asked.recv() {
            // Only the last letter counts.
            let (typed, all) = asked.try_iter().last().unwrap_or(first);
            let (mine, began) = (now.load(SeqCst), std::time::Instant::now());
            let long = || now.load(SeqCst) == mine && began.elapsed().as_secs() < 8;
            let found = look(&typed, base.as_deref().filter(|_| !all), long).map_err(|e| format!("{e:#}"));
            if answer.send((typed, all, found)).is_err() {
                return;
            }
            panel::wake();
        }
    });
    let (want, wanted) = channel::<String>();
    let (give, pictures) = channel();
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        for path in wanted {
            let kind = path.clone();
            let (key, file) = kind.split_once('\n').unwrap_or((&kind, &kind));
            if let Ok(i) = icons::load(file, 48) {
                if give.send((key.to_string(), i)).is_err() {
                    return;
                }
                panel::wake();
            }
        }
    });
    Seek {
        field: Field::default(),
        all: folder.is_none(),
        folder, window, at, ask, turn, answers, want, pictures,
        found: Vec::new(), roll: Roll::default(), wrong: String::new(), answered: false, icons: HashMap::new(),
    }
}

impl Seek {
    fn rows(&self) -> usize {
        self.found.len().min(ROWS)
    }

    fn search(&mut self) {
        self.roll = Roll::default();
        self.turn.fetch_add(1, SeqCst);
        if self.field.text.trim().is_empty() {
            (self.found, self.answered) = (Vec::new(), false);
        } else {
            let _ = self.ask.send((self.field.text.clone(), self.all));
        }
    }

    /// Open it, or with `show` the folder it is in.
    fn take(&self, show: bool) -> Turn {
        let Some(f) = self.found.get(self.roll.chosen).cloned() else { return Turn::Nothing };
        if !f.folder && !show {
            icons::launch(&f.path);
            return Turn::Close;
        }
        let window = self.window;
        crate::load::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let p = PathBuf::from(&f.path);
            let (to, choose) = if f.folder && !show { (p.as_path(), None) } else { (p.parent().unwrap_or(&p), Some(p.as_path())) };
            let here = window != 0 && here::at(HWND(window as _)).and_then(|v| v.go(to)).is_ok();
            if !here {
                match choose {
                    Some(c) => icons::start("explorer.exe", &format!("/select,\"{}\"", c.display()), windows_core::w!("open")),
                    None => icons::launch(&f.path),
                }
                return;
            }
            if let Some(c) = choose {
                for _ in 0..30 {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    if here::at(HWND(window as _)).and_then(|v| v.choose(c)).is_ok() {
                        break;
                    }
                }
            }
        });
        Turn::Close
    }

    /// Where it is, seen from the folder in use.
    fn place<'a>(&self, f: &'a Found) -> &'a str {
        let up = f.path.rsplit_once('\\').map_or("", |p| p.0);
        match &self.folder {
            Some(b) if !self.all => up.strip_prefix(b.to_str().unwrap_or("?").trim_end_matches('\\')).map_or(up, |r| r.trim_start_matches('\\')),
            _ => up,
        }
    }
}

impl Page for Seek {
    fn size(&self) -> (f32, f32) {
        let rows = if self.answered && self.found.is_empty() { 1 } else { self.rows() };
        (WIDE, HEAD + rows as f32 * ROW + if rows > 0 { 6.0 } else { 0.0 } + FOOT)
    }

    fn place(&self) -> Option<Rect> {
        self.at
    }

    fn input(&mut self, i: In) -> Turn {
        let row = |_: f32, y: f32| (y >= HEAD && y < HEAD + ROWS as f32 * ROW).then(|| ((y - HEAD) / ROW) as usize);
        if let Some(t) = self.roll.input(i, self.found.len(), ROWS, row) {
            return t;
        }
        match i {
            In::Key(VK_TAB, ..) if self.folder.is_some() => {
                self.all = !self.all;
                self.search();
                Turn::Draw
            }
            In::Key(VK_RETURN, ctrl, _) => self.take(ctrl),
            In::Key(VK_C, true, _) if self.found.get(self.roll.chosen).is_some() => {
                crate::clips::put_text(&self.found[self.roll.chosen].path);
                toast::say("The path is copied");
                Turn::Nothing
            }
            In::Down(x, y) => match row(x, y).map(|r| r + self.roll.first).filter(|r| *r < self.found.len()) {
                Some(r) => {
                    self.roll.chosen = r;
                    self.take(false)
                }
                None => Turn::Nothing,
            },
            In::Right(x, y) => match row(x, y).map(|r| r + self.roll.first).filter(|r| *r < self.found.len()) {
                Some(r) => {
                    self.roll.chosen = r;
                    self.take(true)
                }
                None => Turn::Nothing,
            },
            i => match self.field.input(i) {
                Some(true) => {
                    self.search();
                    Turn::Draw
                }
                Some(false) => Turn::Draw,
                None => Turn::Nothing,
            },
        }
    }

    fn tick(&mut self) -> Turn {
        let mut turn = Turn::Nothing;
        if let Some((typed, all, found)) = self.answers.try_iter().last()
            && typed == self.field.text
            && all == self.all
        {
            (self.found, self.wrong) = match found {
                Ok(f) => (f, String::new()),
                Err(e) => (Vec::new(), e),
            };
            self.answered = true;
            turn = Turn::Draw;
        }
        turn
    }

    fn draw(&mut self, c: &Canvas, skin: &crate::theme::Skin) -> Result<()> {
        for (key, i) in self.pictures.try_iter().collect::<Vec<_>>() {
            self.icons.insert(key, c.bitmap(&i.px, i.w, i.h).ok());
        }
        let (w, h) = self.size();
        c.glyph('\u{E721}', 17.0, rect(16.0, 0.0, 24.0, HEAD), skin.ink(0.7))?;
        let scope = if self.all { "Everywhere".into() } else { self.folder.as_ref().and_then(|f| f.file_name()).map_or("This folder".into(), |n| n.to_string_lossy().into_owned()) };
        let chip = (c.line_width(&scope, 12.0, 600)? + 24.0).min(220.0);
        let r = rect(w - chip - 14.0, 15.0, chip, 26.0);
        c.pill(r, 13.0, skin.mark(0.08))?;
        c.line(&scope, 12.0, 600, Align::Center, rect(r.left + 10.0, r.top, chip - 20.0, 26.0), skin.ink(0.8))?;
        self.field.draw(c, skin, rect(50.0, 8.0, w - chip - 80.0, HEAD - 16.0), 16.0, "Find a file by its name", true)?;
        for (i, f) in self.found.iter().enumerate().skip(self.roll.first).take(ROWS) {
            let y = HEAD + (i - self.roll.first) as f32 * ROW;
            if i == self.roll.chosen {
                c.pill(rect(8.0, y, w - 16.0, ROW - 2.0), 8.0, skin.mark(0.09))?;
            }
            let key = kind(f);
            match self.icons.get(&key) {
                Some(Some(b)) => c.show(b, rect(18.0, y + 10.0, 24.0, 24.0), 1.0),
                Some(None) => c.glyph(if f.folder { '\u{E8B7}' } else { '\u{E8A5}' }, 18.0, rect(18.0, y, 24.0, ROW - 2.0), skin.ink(0.6))?,
                None => {
                    let _ = self.want.send(format!("{key}\n{}", f.path));
                    self.icons.insert(key, None);
                }
            }
            c.line(&f.name, 13.5, 600, Align::Left, rect(54.0, y + 4.0, w - 160.0, 20.0), skin.ink(0.96))?;
            let up = self.place(f);
            c.line(if up.is_empty() { "In this folder" } else { up }, 11.5, 400, Align::Left, rect(54.0, y + 22.0, w - 160.0, 17.0), skin.ink(0.55))?;
            if f.size > 0 {
                c.line(&index::say(f.size), 12.0, 400, Align::Right, rect(w - 104.0, y, 86.0, ROW - 2.0), skin.ink(0.6))?;
            }
        }
        if self.answered && self.found.is_empty() {
            let text = if self.wrong.is_empty() { "No file has that name" } else { &self.wrong };
            c.line(text, 13.0, 400, Align::Center, rect(20.0, HEAD, w - 40.0, ROW), skin.ink(0.6))?;
        }
        let keys = if self.found.is_empty() { "" } else { "Enter opens   \u{2022}   Ctrl + Enter shows where it is" };
        c.line(keys, 11.5, 400, Align::Left, rect(18.0, h - FOOT, 400.0, FOOT), skin.ink(0.5))?;
        if self.folder.is_some() {
            c.line(if self.all { "Tab: only this folder" } else { "Tab: everywhere" }, 11.5, 400, Align::Right, rect(w - 220.0, h - FOOT, 202.0, FOOT), skin.ink(0.5))?;
        } else if self.found.len() >= MOST {
            c.line("The best 200", 11.5, 400, Align::Right, rect(w - 220.0, h - FOOT, 202.0, FOOT), skin.ink(0.5))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn walks_a_folder_it_does_not_know() {
        let dir = std::env::temp_dir().join("rustpaper-seek");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Worlds/old")).unwrap();
        for f in ["Worlds/old/my world.zip", "world.txt", "other.txt"] {
            std::fs::write(dir.join(f), "a").unwrap();
        }
        let names: Vec<_> = walk(&dir, "WORLD", || true).into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["Worlds", "world.txt", "my world.zip"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `RP_SHOTS`: how it looks.
    #[test]
    #[ignore]
    fn looks_right() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut s = seek(Some(root.join("src")), 0, None);
        "sh".chars().for_each(|c| _ = s.input(In::Letter(c)));
        let t = std::time::Instant::now();
        while s.tick() == Turn::Nothing && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!s.found.is_empty());
        panel::shot(&mut s, "seek");
        std::thread::sleep(Duration::from_millis(900));
        panel::shot(&mut s, "seek");
    }
}
