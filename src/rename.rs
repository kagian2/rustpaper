//! New names for many files at once, seen before anything changes.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{System::Com::*, UI::Input::KeyboardAndMouse::*};

use crate::{
    again, geom::Rect, here,
    paint::{Align, Canvas, faded, rect},
    panel::{self, Field, In, Page, Roll, Turn},
    platform, toast,
};

const WIDE: f32 = 720.0;
const HEAD: f32 = 116.0;
const ROW: f32 = 28.0;
const ROWS: usize = 12;
const FOOT: f32 = 40.0;

/// Name without what is behind the last dot, and that.
fn split(name: &str, folder: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && !folder => name.split_at(i),
        _ => (name, ""),
    }
}

/// `*` is the old name and `#` the number, each one a digit of it. Without
/// either all files would get the same name, so a number comes behind it.
fn named(pattern: &str, old: &str, n: usize, count: usize) -> String {
    let pattern = if pattern.trim().is_empty() { "*" } else { pattern };
    let mut out = String::new();
    let mut digits = 0;
    let number = |digits: usize| format!("{n:0digits$}");
    for c in pattern.chars().chain(['\0']) {
        if c == '#' {
            digits += 1;
            continue;
        }
        if digits > 0 {
            out += &number(std::mem::take(&mut digits));
        }
        match c {
            '*' => out += old,
            '\0' => {}
            c => out.push(c),
        }
    }
    if count > 1 && !pattern.contains(['*', '#']) {
        out = format!("{} {}", out.trim_end(), number(count.to_string().len()));
    }
    out.trim().into()
}

/// Every place of `what`, whether its letters are large or small.
fn replaced(text: &str, what: &str, with: &str) -> String {
    if what.is_empty() {
        return text.into();
    }
    let all: Vec<char> = text.chars().collect();
    let what: Vec<char> = what.chars().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let (mut out, mut i) = (String::new(), 0);
    while i < all.len() {
        if i + what.len() <= all.len() && all[i..i + what.len()].iter().zip(&what).all(|(a, b)| same(*a, *b)) {
            out += with;
            i += what.len();
        } else {
            out.push(all[i]);
            i += 1;
        }
    }
    out
}

/// What is wrong with a name, if anything.
fn wrong(name: &str) -> Option<&'static str> {
    let stem = name.split('.').next().unwrap_or_default().to_uppercase();
    let device = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) || stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit());
    if name.is_empty() || name.starts_with('.') && name.len() == 1 {
        Some("empty")
    } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.ends_with(['.', ' ']) || device {
        Some("not allowed")
    } else if name.encode_utf16().count() > 250 {
        Some("too long")
    } else {
        None
    }
}

/// The new name of each, and what speaks against it.
fn plan(files: &[PathBuf], folders: &HashSet<PathBuf>, [pattern, what, with]: [&str; 3]) -> Vec<(String, Option<&'static str>)> {
    let mut out: Vec<(String, Option<&'static str>)> = files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let name = f.file_name().unwrap_or_default().to_string_lossy();
            let (stem, end) = split(&name, folders.contains(f));
            let new = replaced(&named(pattern, stem, i + 1, files.len()), what, with);
            let new = if new.trim().is_empty() { String::new() } else { format!("{}{end}", new.trim()) };
            let bad = wrong(&new);
            (new, bad)
        })
        .collect();
    let small = |p: &Path| p.to_string_lossy().to_lowercase();
    let ours: HashSet<String> = files.iter().map(|f| small(f)).collect();
    let mut taken = HashSet::new();
    for (f, o) in files.iter().zip(&mut out) {
        let to = f.with_file_name(&o.0);
        if o.1.is_none() && (!taken.insert(small(&to)) || !ours.contains(&small(&to)) && to.exists()) {
            o.1 = Some("taken");
        }
    }
    out
}

/// Rename them all, or none. Names may change places, so first each one gets
/// a name that nobody has.
pub fn rename(all: &[(PathBuf, PathBuf)]) -> Result<()> {
    let between = |i: usize, p: &Path| p.with_file_name(format!("~rustpaper {} {i}", std::process::id()));
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut go = || -> Result<()> {
        for (i, (from, _)) in all.iter().enumerate() {
            let m = between(i, from);
            std::fs::rename(from, &m).with_context(|| from.file_name().unwrap_or_default().to_string_lossy().into_owned())?;
            done.push((from.clone(), m));
        }
        for (i, (from, to)) in all.iter().enumerate() {
            // Windows would write over a file that came in the meantime.
            ensure!(!to.exists(), "{} is there already", to.display());
            std::fs::rename(between(i, from), to)?;
            done[i].1 = to.clone();
        }
        Ok(())
    };
    let r = go();
    if r.is_err() {
        // Those that are done may have the old name of another one.
        for (i, d) in done.iter_mut().enumerate() {
            let m = between(i, &d.0);
            if d.1 != m && std::fs::rename(&d.1, &m).is_ok() {
                d.1 = m;
            }
        }
        for (from, now) in done {
            let _ = std::fs::rename(now, from);
        }
    }
    r
}

struct Rename {
    files: Vec<PathBuf>,
    folders: HashSet<PathBuf>,
    fields: [Field; 3],
    mine: usize,
    new: Vec<(String, Option<&'static str>)>,
    roll: Roll,
    at: Option<Rect>,
}

/// For what is chosen in the folder in use.
pub fn ask() {
    let front = platform::front();
    let (front, mut r) = (front.0 as isize, windows::Win32::Foundation::RECT::default());
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let front = windows::Win32::Foundation::HWND(front as _);
        let files = || -> Result<Vec<PathBuf>> {
            ensure!(here::is_folder(front), "choose files in a folder first");
            let all = here::at(front)?.chosen()?;
            ensure!(!all.is_empty(), "choose files first");
            Ok(all)
        };
        match files() {
            Ok(files) => {
                let is = platform::class_name(front) == "CabinetWClass";
                let at = is.then(|| unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(front, &mut r) }.ok().map(|_| Rect::from(r))).flatten();
                panel::open(page(files, at));
            }
            Err(e) => toast::say(format!("Could not rename: {e:#}")),
        }
    });
}

fn page(files: Vec<PathBuf>, at: Option<Rect>) -> Rename {
    let folders = files.iter().filter(|f| f.is_dir()).cloned().collect();
    let mut p = Rename { files, folders, fields: [Field::new("*"), Field::default(), Field::default()], mine: 0, new: Vec::new(), roll: Roll::default(), at };
    p.plan();
    p
}

impl Rename {
    fn plan(&mut self) {
        let [a, b, c] = &self.fields;
        self.new = plan(&self.files, &self.folders, [&a.text, &b.text, &c.text]);
    }

    /// How many get another name, and how many cannot.
    fn count(&self) -> (usize, usize) {
        let bad = self.new.iter().filter(|n| n.1.is_some()).count();
        let other = self.files.iter().zip(&self.new).filter(|(f, n)| f.file_name().is_some_and(|f| f.to_string_lossy() != n.0)).count();
        (other, bad)
    }

    fn go(&self) -> Turn {
        let (other, bad) = self.count();
        if other == 0 || bad > 0 {
            return Turn::Nothing;
        }
        let all: Vec<(PathBuf, PathBuf)> = self.files.iter().zip(&self.new).map(|(f, n)| (f.clone(), f.with_file_name(&n.0))).filter(|(a, b)| a != b).collect();
        crate::load::spawn(move || match rename(&all) {
            Ok(()) => {
                let back: Vec<_> = all.into_iter().map(|(a, b)| (b, a)).collect();
                let keys = again::offer("The old names are back", move || rename(&back));
                toast::say(format!("{} renamed{keys}", if other == 1 { "1 file".into() } else { format!("{other} files") }));
            }
            Err(e) => toast::say(format!("Nothing was renamed: {e:#}")),
        });
        Turn::Close
    }

    fn field(&self, i: usize) -> windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
        match i {
            0 => rect(16.0, 34.0, 320.0, 34.0),
            1 => rect(352.0, 34.0, 168.0, 34.0),
            _ => rect(536.0, 34.0, 168.0, 34.0),
        }
    }
}

impl Page for Rename {
    fn size(&self) -> (f32, f32) {
        (WIDE, HEAD + self.files.len().min(ROWS) as f32 * ROW + 8.0 + FOOT)
    }

    fn place(&self) -> Option<Rect> {
        self.at
    }

    fn input(&mut self, i: In) -> Turn {
        // The list only rolls; nothing in it is chosen.
        if matches!(i, In::Wheel(_) | In::Key(VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR, ..)) {
            return self.roll.input(i, self.files.len(), ROWS, |_, _| None).unwrap_or(Turn::Nothing);
        }
        match i {
            In::Key(VK_TAB, _, back) => {
                self.mine = (self.mine + if back { 2 } else { 1 }) % 3;
                Turn::Draw
            }
            In::Key(VK_RETURN, ..) => self.go(),
            In::Down(x, y) => match (0..3).find(|i| crate::popup::inside(self.field(*i), x, y)) {
                Some(i) => {
                    self.mine = i;
                    Turn::Draw
                }
                None => Turn::Nothing,
            },
            i => match self.fields[self.mine].input(i) {
                Some(true) => {
                    self.plan();
                    Turn::Draw
                }
                Some(false) => Turn::Draw,
                None => Turn::Nothing,
            },
        }
    }

    fn tick(&mut self) -> Turn {
        Turn::Nothing
    }

    fn draw(&mut self, c: &Canvas, skin: &crate::theme::Skin) -> Result<()> {
        let (w, h) = self.size();
        for (i, (label, hint)) in [("New name", "Trip ##"), ("Replace", "nothing"), ("With", "nothing")].iter().enumerate() {
            let r = self.field(i);
            c.line(label, 12.0, 600, Align::Left, rect(r.left + 2.0, 12.0, 160.0, 18.0), skin.ink(0.75))?;
            c.pill(r, 8.0, skin.mark(0.07))?;
            if i == self.mine {
                c.outline(r, 8.0, 1.5, skin.accent)?;
            }
            self.fields[i].draw(c, skin, rect(r.left + 10.0, r.top, r.right - r.left - 20.0, 34.0), 14.0, hint, i == self.mine)?;
        }
        c.line("*  is the old name,  #  a number,  ##  one with two digits", 11.5, 400, Align::Left, rect(18.0, 74.0, 420.0, 18.0), skin.ink(0.55))?;
        let half = (w - 60.0) / 2.0;
        for (i, (f, (new, bad))) in self.files.iter().zip(&self.new).enumerate().skip(self.roll.first).take(ROWS) {
            let y = HEAD - 12.0 + (i - self.roll.first) as f32 * ROW;
            let old = f.file_name().unwrap_or_default().to_string_lossy();
            let same = old == new.as_str();
            c.line(&old, 12.5, 400, Align::Left, rect(18.0, y, half - 8.0, ROW), skin.ink(if same { 0.45 } else { 0.7 }))?;
            c.glyph('\u{E72A}', 10.0, rect(18.0 + half, y, 20.0, ROW), skin.ink(0.45))?;
            let side = if bad.is_some() { 76.0 } else { 0.0 };
            c.line(if new.is_empty() { "\u{2013}" } else { new }, 12.5, if same { 400 } else { 600 }, Align::Left, rect(w - 18.0 - half + 6.0, y, half - 8.0 - side, ROW), if bad.is_some() { skin.bad } else { skin.ink(if same { 0.45 } else { 0.96 }) })?;
            if let Some(b) = bad {
                c.line(b, 11.5, 400, Align::Right, rect(w - 18.0 - side, y, side, ROW), skin.bad)?;
            }
        }
        let (other, bad) = self.count();
        let text = match (other, bad) {
            (_, 1) => "1 name does not work".into(),
            (_, b) if b > 1 => format!("{b} names do not work"),
            (0, _) => "No name changes yet".into(),
            (1, _) => "Enter renames 1 file".into(),
            (n, _) => format!("Enter renames {n} files"),
        };
        c.pill(rect(0.0, h - FOOT, w, 1.0), 0.0, faded(skin.text, 0.08))?;
        c.line(&text, 12.0, 600, Align::Left, rect(18.0, h - FOOT, 400.0, FOOT), skin.ink(if other > 0 && bad == 0 { 0.95 } else { 0.55 }))?;
        c.line("Tab goes to the next field", 11.5, 400, Align::Right, rect(w - 260.0, h - FOOT, 242.0, FOOT), skin.ink(0.5))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_patterns() {
        assert_eq!(named("Trip ##", "IMG_1", 7, 20), "Trip 07");
        assert_eq!(named("Trip", "IMG_1", 7, 120), "Trip 007");
        assert_eq!(named("Trip", "IMG_1", 1, 1), "Trip");
        assert_eq!(named("* (#)", "IMG_1", 7, 20), "IMG_1 (7)");
        assert_eq!(named("", "IMG_1", 7, 20), "IMG_1");
        assert_eq!(replaced("IMG_img.Img", "img", "x"), "x_x.x");
        assert_eq!((split("a.tar.gz", false), split(".env", false), split("v1.2", true)), (("a.tar", ".gz"), (".env", ""), ("v1.2", "")));
        assert_eq!([wrong("a?.txt"), wrong("nul.txt"), wrong("ok.txt"), wrong("")], [Some("not allowed"), Some("not allowed"), None, Some("empty")]);
    }

    #[test]
    fn renames_all_or_none() {
        let dir = std::env::temp_dir().join("rustpaper-rename");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = |n: &str| dir.join(n);
        let read = |n: &str| std::fs::read_to_string(p(n)).unwrap();
        for n in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(p(n), n).unwrap();
        }
        // Two change places, which one after the other would not work.
        rename(&[(p("a.txt"), p("b.txt")), (p("b.txt"), p("a.txt"))]).unwrap();
        assert_eq!((read("a.txt"), read("b.txt")), ("b.txt".into(), "a.txt".into()));
        // One cannot be, so nothing changes, and nothing is written over.
        assert!(rename(&[(p("a.txt"), p("new.txt")), (p("b.txt"), p("c.txt"))]).is_err());
        assert_eq!((read("a.txt"), read("b.txt"), read("c.txt")), ("b.txt".into(), "a.txt".into(), "c.txt".into()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        let files = vec![p("a.txt"), p("b.txt")];
        let plan = plan(&files, &HashSet::new(), ["c", "", ""]);
        assert_eq!(plan, [("c 1.txt".into(), None), ("c 2.txt".into(), None)]);
        let plan = super::plan(&files, &HashSet::new(), ["*", "a", "c"]);
        assert_eq!(plan, [("c.txt".into(), Some("taken")), ("b.txt".into(), None)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `RP_SHOTS`: how it looks.
    #[test]
    #[ignore]
    fn looks_right() {
        let files = (0..9).map(|i| PathBuf::from(format!(r"C:\Pictures\IMG_20261224_{}.jpg", 1000 + i * 37))).collect();
        let mut p = page(files, None);
        "Christmas ##".chars().for_each(|c| _ = p.input(In::Letter(c)));
        panel::shot(&mut p, "rename");
    }
}
