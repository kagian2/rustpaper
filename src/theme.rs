//! Colors of everything RustPaper draws itself. Without a theme each part has
//! the ones it was made with.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::{
    cmd::{self, Cmd},
    colors::{self, Rgb},
    config,
    paint::{WHITE, faded},
};

/// What a theme is made of. Lines, quiet text and what is under the mouse are
/// `text`, more or less see-through.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Palette {
    pub base: Rgb,
    pub raised: Rgb,
    pub text: Rgb,
    pub accent: Rgb,
    pub bad: Rgb,
}

#[derive(Clone, Debug)]
struct Theme {
    id: String,
    name: String,
    author: String,
    colors: Palette,
}

const fn rgb(n: u32) -> Rgb {
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

const fn set_of([base, raised, text, accent, bad]: [u32; 5]) -> Palette {
    Palette { base: rgb(base), raised: rgb(raised), text: rgb(text), accent: rgb(accent), bad: rgb(bad) }
}

/// Id, name, author and colors. See THIRD-PARTY.md.
const PRESETS: [(&str, &str, &str, Palette); 23] = [
    ("graphite", "Graphite", "RustPaper", set_of([0x1c1d20, 0x303238, 0xf0f1f4, 0xc8ced8, 0xff6b6b])),
    ("onyx", "Onyx", "RustPaper", set_of([0x0c0c0e, 0x222327, 0xeef0f3, 0xcdd2da, 0xff6b6b])),
    ("catppuccin-mocha", "Catppuccin Mocha", "Catppuccin", set_of([0x1e1e2e, 0x313244, 0xcdd6f4, 0xcba6f7, 0xf38ba8])),
    ("catppuccin-macchiato", "Catppuccin Macchiato", "Catppuccin", set_of([0x24273a, 0x363a4f, 0xcad3f5, 0xc6a0f6, 0xed8796])),
    ("catppuccin-latte", "Catppuccin Latte", "Catppuccin", set_of([0xeff1f5, 0xdce0e8, 0x4c4f69, 0x8839ef, 0xd20f39])),
    ("tokyo-night", "Tokyo Night", "Enkia", set_of([0x1a1b26, 0x292e42, 0xc0caf5, 0x7aa2f7, 0xf7768e])),
    ("rose-pine", "Rosé Pine", "Rosé Pine", set_of([0x191724, 0x26233a, 0xe0def4, 0xebbcba, 0xeb6f92])),
    ("nord", "Nord", "Sven Greb", set_of([0x2e3440, 0x3b4252, 0xeceff4, 0x88c0d0, 0xbf616a])),
    ("gruvbox", "Gruvbox", "morhetz", set_of([0x282828, 0x3c3836, 0xebdbb2, 0xfabd2f, 0xfb4934])),
    ("dracula", "Dracula", "Dracula Theme", set_of([0x282a36, 0x44475a, 0xf8f8f2, 0xbd93f9, 0xff5555])),
    ("everforest", "Everforest", "sainnhe", set_of([0x2d353b, 0x343f44, 0xd3c6aa, 0xa7c080, 0xe67e80])),
    ("kanagawa", "Kanagawa", "Tommaso Laurenzi", set_of([0x1f1f28, 0x2a2a37, 0xdcd7ba, 0x7e9cd8, 0xe46876])),
    ("one-dark", "One Dark", "GitHub", set_of([0x282c34, 0x3a404b, 0xabb2bf, 0x61afef, 0xe06c75])),
    ("night-owl", "Night Owl", "Sarah Drasner", set_of([0x011627, 0x122d42, 0xd6deeb, 0x82aaff, 0xef5350])),
    ("solarized-dark", "Solarized Dark", "Ethan Schoonover", set_of([0x002b36, 0x073642, 0x93a1a1, 0x268bd2, 0xdc322f])),
    ("solarized-light", "Solarized Light", "Ethan Schoonover", set_of([0xfdf6e3, 0xeee8d5, 0x073642, 0x268bd2, 0xdc322f])),
    ("sakura", "Sakura", "RustPaper", set_of([0x24171f, 0x3a2632, 0xfbe9f1, 0xff8fbb, 0xff5f6d])),
    ("azure", "Azure", "RustPaper", set_of([0x0b1626, 0x16273f, 0xe3efff, 0x4fb3ff, 0xff6470])),
    ("matrix", "Matrix", "RustPaper", set_of([0x050c08, 0x0f1f15, 0xd2f7dc, 0x3ddc74, 0xff5c5c])),
    ("ember", "Ember", "RustPaper", set_of([0x1c1210, 0x30201b, 0xfbeadf, 0xff8a4c, 0xff5252])),
    ("lavender", "Lavender", "RustPaper", set_of([0x17142a, 0x262143, 0xebe7ff, 0xa48bff, 0xff6b88])),
    ("black", "Black", "RustPaper", set_of([0x000000, 0x141414, 0xf2f2f2, 0xf2f2f2, 0xff5c5c])),
    ("neon", "Neon", "RustPaper", set_of([0x0d0b1a, 0x1c1836, 0xe9e6ff, 0x00e5ff, 0xff3b6b])),
];

/// Small menus and labels, and what closes a window, without a theme.
const INK: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.135, g: 0.135, b: 0.145, a: 1.0 };
const RED: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.77, g: 0.17, b: 0.11, a: 1.0 };
const DARK: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.06, g: 0.06, b: 0.07, a: 1.0 };

/// Contrast that text needs, and that signs and marks need.
const READ: f32 = 4.5;
const SEE: f32 = 3.0;

type Tone = [f32; 3];

fn tone(c: Rgb) -> Tone {
    c.map(|v| v as f32 / 255.0)
}

fn color([r, g, b]: Tone) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a: 1.0 }
}

fn of(c: D2D1_COLOR_F) -> Tone {
    [c.r, c.g, c.b]
}

fn bytes(c: Tone) -> Rgb {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// `b` over `a`, so much of it.
fn mix(a: Tone, b: Tone, k: f32) -> Tone {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

/// How bright it looks, as WCAG 2 counts it.
fn light(c: Tone) -> f32 {
    let [r, g, b] = c.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// From 1 to 21.
fn contrast(a: Tone, b: Tone) -> f32 {
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// How bright a color looks, from 0 to 1.
pub fn bright([r, g, b]: Rgb) -> f32 {
    (r as f32 * 0.299 + g as f32 * 0.587 + b as f32 * 0.114) / 255.0
}

/// The least of 0 to 1 that is enough, or 1.
fn enough(ok: impl Fn(f32) -> bool) -> f32 {
    let (mut no, mut yes) = (0, 100);
    while yes - no > 1 {
        let half = (no + yes) / 2;
        if ok(half as f32 / 100.0) { yes = half } else { no = half }
    }
    yes as f32 / 100.0
}

/// How clear text has to be on all of these.
fn least(text: Tone, on: &[Tone], need: f32) -> f32 {
    enough(|k| on.iter().all(|s| contrast(mix(*s, text, k), *s) >= need + 0.05))
}

/// Moved towards the text until it can be told from all of these.
fn readable(c: Tone, text: Tone, on: &[Tone], need: f32) -> Tone {
    let ok = |c: Tone| on.iter().all(|s| contrast(c, *s) >= need);
    (0..=100).map(|k| mix(c, text, k as f32 / 100.0)).find(|c| ok(*c)).unwrap_or(text)
}

/// A surface, and the same under the mouse.
fn both(surface: Tone, text: Tone) -> [Tone; 2] {
    [surface, mix(surface, text, 0.1)]
}

/// What a part draws with, taken once when it begins to draw.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Skin {
    pub base: D2D1_COLOR_F,
    /// Small menus and labels above it.
    pub raised: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub bad: D2D1_COLOR_F,
    /// Text and hints are at least this clear.
    least: f32,
    faint: f32,
    /// There is a theme.
    pub own: bool,
}

impl Skin {
    fn new(p: &Palette) -> Self {
        let (text, [b, h]) = (tone(p.text), both(tone(p.base), tone(p.text)));
        let on = [b, h, tone(p.raised)];
        let [base, raised, text_, accent, bad] = [p.base, p.raised, p.text, p.accent, p.bad].map(|c| color(tone(c)));
        Self { base, raised, text: text_, accent, bad, least: least(text, &on, READ), faint: least(text, &on, SEE), own: true }
    }

    /// Text to be read.
    pub fn ink(&self, a: f32) -> D2D1_COLOR_F {
        faded(self.text, a.max(self.least))
    }

    /// Text that may be missed, like that of an empty field.
    pub fn hint(&self, a: f32) -> D2D1_COLOR_F {
        faded(self.text, a.max(self.faint))
    }

    /// Lines, and what is under the mouse.
    pub fn mark(&self, a: f32) -> D2D1_COLOR_F {
        faded(self.text, a)
    }

    /// Around what is chosen.
    pub fn ring(&self, a: f32) -> D2D1_COLOR_F {
        if self.own { self.accent } else { faded(self.text, a) }
    }

    /// Text or a sign on something of this color.
    pub fn on(&self, fill: D2D1_COLOR_F) -> D2D1_COLOR_F {
        if !self.own {
            // Dark on a light color, white on a dark one.
            return if fill.r * 0.3 + fill.g * 0.59 + fill.b * 0.11 > 0.55 { DARK } else { WHITE };
        }
        self.clearest(fill)
    }

    /// The theme's own dark or light, or else a plain one.
    fn clearest(&self, on: D2D1_COLOR_F) -> D2D1_COLOR_F {
        let far = |c: &D2D1_COLOR_F| contrast(of(*c), of(on));
        let best = |a, b| if far(&b) > far(&a) { b } else { a };
        let own = best(self.text, self.base);
        if far(&own) >= READ { own } else { best(WHITE, color([0.0; 3])) }
    }

    /// The same on another surface, like one the user chose.
    pub fn over(self, surface: D2D1_COLOR_F) -> Self {
        let base = D2D1_COLOR_F { a: 1.0, ..surface };
        if !self.own || base == self.base {
            return Self { base, ..self };
        }
        let text = self.clearest(base);
        let on = both(of(base), of(text));
        let accent = color(readable(of(self.accent), of(text), &on[..1], SEE));
        Self { base, text, accent, least: least(of(text), &on, READ), faint: least(of(text), &on, SEE), ..self }
    }

    pub fn is_light(&self) -> bool {
        light(of(self.base)) > light(of(self.text))
    }

    /// How solid something with text has to be, whatever is behind it.
    pub fn pill(&self, a: f32) -> f32 {
        if !self.own {
            return a;
        }
        let (base, text) = (of(self.base), of(self.text));
        a.max(enough(|k| [[0.0; 3], [1.0; 3]].iter().all(|b| contrast(text, mix(*b, base, k)) >= READ)))
    }

    /// A color from elsewhere, seen well on the base.
    pub fn seen(&self, c: D2D1_COLOR_F) -> D2D1_COLOR_F {
        if self.own { color(readable(of(c), of(self.text), &[of(self.base)], SEE)) } else { c }
    }

    /// What wants attention: not in the color of all other marks.
    pub fn call(&self, plain: D2D1_COLOR_F) -> D2D1_COLOR_F {
        match self.own {
            false => plain,
            true if contrast(of(self.accent), of(self.text)) < 1.2 => self.bad,
            true => self.accent,
        }
    }
}

/// `None` is the original look.
static NOW: Mutex<Option<Palette>> = Mutex::new(None);
/// Counts changes, for those who have to draw again.
static TURN: AtomicU32 = AtomicU32::new(0);

pub fn turn() -> u32 {
    TURN.load(SeqCst)
}

/// True if that is new.
fn set(p: Option<Palette>) -> bool {
    let new = std::mem::replace(&mut *NOW.lock().unwrap(), p) != p;
    if new {
        TURN.fetch_add(1, SeqCst);
    }
    new
}

/// The colors now, for a part that is `plain` without a theme.
pub fn skin(plain: D2D1_COLOR_F) -> Skin {
    let now = *NOW.lock().unwrap();
    now.as_ref().map(Skin::new).unwrap_or_else(|| Skin {
        base: plain, raised: INK, text: WHITE, accent: crate::start::tint(), bad: RED, least: 0.0, faint: 0.0, own: false,
    })
}

/// Follow the settings and the color of the wallpaper. True if something
/// changed. Cheap if not.
pub fn paint(look: &config::Look, wallpaper: Option<Rgb>) -> bool {
    /// A new wallpaper has no color for a moment.
    static LAST: Mutex<Option<Rgb>> = Mutex::new(None);
    static SAID: Mutex<String> = Mutex::new(String::new());
    let wallpaper = {
        let mut last = LAST.lock().unwrap();
        *last = wallpaper.or(*last);
        *SEEN.lock().unwrap() = *last;
        *last
    };
    let mut wrong = String::new();
    let p = match look.colors.as_str() {
        "" => None,
        "wallpaper" => wallpaper.map(from_color),
        id => find(id).map_err(|e| wrong = format!("The theme could not be used, so these are the original colors: {e}")).ok().map(|t| t.colors),
    };
    if std::mem::replace(&mut *SAID.lock().unwrap(), wrong.clone()) != wrong && !wrong.is_empty() {
        log::warn!("{id}: {wrong}", id = look.colors);
        cmd::send(Cmd::Notice(wrong));
    }
    let accent = colors::parse(&look.accent).or(wallpaper).filter(|_| look.keep);
    set(p.map(|p| match accent {
        Some(accent) => Palette { accent, ..p }.mended(),
        None => p,
    }))
}

impl Palette {
    /// The same with another accent.
    pub fn with(self, accent: Rgb) -> Self {
        Self { accent, ..self }.mended()
    }

    /// With an accent that can be seen.
    fn mended(self) -> Self {
        let c = readable(tone(self.accent), tone(self.text), &[tone(self.base), tone(self.raised)], SEE);
        Self { accent: bytes(c), ..self }
    }
}

/// `h` in turns of the wheel.
fn hsl(h: f32, s: f32, l: f32) -> Rgb {
    let a = s * l.min(1.0 - l);
    bytes([0.0, 8.0, 4.0].map(|n| {
        let k = (n + h * 12.0) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    }))
}

/// All colors from that of a wallpaper.
fn from_color(c: Rgb) -> Palette {
    let [r, g, b] = tone(c);
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    let d = hi - lo;
    let (h, s) = if d * 255.0 < 12.0 {
        (0.0, 0.0)
    } else {
        let h = if hi == r { (g - b) / d } else if hi == g { 2.0 + (b - r) / d } else { 4.0 + (r - g) / d };
        (h.rem_euclid(6.0) / 6.0, d / (1.0 - (hi + lo - 1.0).abs()))
    };
    let at = |most: f32, l| hsl(h, s.min(most), l);
    Palette { base: at(0.3, 0.09), raised: at(0.26, 0.16), text: at(0.3, 0.93), accent: c, bad: rgb(0xf2707a) }.mended()
}

// Files with themes, also from strangers: colors and two names, nothing else.

/// The largest file, and the most of them.
const LARGE: u64 = 16 * 1024;
const MANY: usize = 64;
/// How long the folder is not looked at again.
const FRESH: Duration = Duration::from_secs(5);
const NAME: usize = 40;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    format: i64,
    name: String,
    author: String,
    base: String,
    raised: String,
    text: String,
    accent: String,
    bad: String,
}

pub fn dir() -> PathBuf {
    config::Config::path().with_file_name("themes")
}

/// Control characters, and those that turn or hide text.
fn odd(c: char) -> bool {
    c.is_control() || matches!(c, '\u{61C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
}

fn parse(text: &str) -> Result<(String, String, Palette)> {
    let f: File = toml::from_str(text.trim_start_matches('\u{FEFF}')).ok().context("this is not a theme")?;
    match f.format {
        1 => {}
        0 => bail!("this is not a theme"),
        _ => bail!("it is made for a newer RustPaper"),
    }
    let (name, author) = (f.name.trim(), f.author.trim());
    ensure!(!name.is_empty() && name.chars().count() <= NAME, "its name must have 1 to {NAME} letters");
    ensure!(author.chars().count() <= NAME, "the name of its author is too long");
    ensure!(!name.chars().chain(author.chars()).any(odd), "its name has characters that cannot be shown");
    let color = |what: &str, c: &str| colors::parse(c).with_context(|| format!("{what} must be a color like #1e1e2e"));
    let p = Palette {
        base: color("base", &f.base)?,
        raised: color("raised", &f.raised)?,
        text: color("text", &f.text)?,
        accent: color("accent", &f.accent)?,
        bad: color("bad", &f.bad)?,
    };
    ensure!([p.base, p.raised].iter().all(|s| contrast(tone(p.text), tone(*s)) >= READ), "its text would be hard to read");
    Ok((name.into(), author.into(), p.mended()))
}

fn read(path: &Path) -> Result<(String, String, Palette)> {
    ensure!(path.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml")), "it must be a .toml file");
    ensure!(std::fs::symlink_metadata(path).context("it is not there")?.is_file(), "it is not a file");
    let mut all = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(LARGE + 1).read_to_end(&mut all)).context("it cannot be read")?;
    ensure!(all.len() as u64 <= LARGE, "it is too large");
    parse(std::str::from_utf8(&all).ok().context("this is not a theme")?)
}

fn write(name: &str, author: &str, p: &Palette) -> String {
    let [base, raised, text, accent, bad] = [p.base, p.raised, p.text, p.accent, p.bad].map(hex);
    toml::to_string(&File { format: 1, name: name.into(), author: author.into(), base, raised, text, accent, bad }).unwrap_or_default()
}

/// Name of a file without `.toml`, and what is in it.
type Own = (String, Result<Theme, String>);
static OWN: Mutex<Option<(Instant, Vec<Own>)>> = Mutex::new(None);

/// One of the user's own as the text of its file.
pub fn text(id: &str) -> Option<String> {
    find(id).ok().map(|t| write(&t.name, &t.author, &t.colors))
}

fn scan(dir: &Path) -> Vec<Own> {
    let paths = std::fs::read_dir(dir).into_iter().flatten().take(1000).flatten().map(|e| e.path());
    let mut all: Vec<_> = paths.filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"))).collect();
    all.sort();
    all.truncate(MANY);
    let one = |p: PathBuf| {
        let stem = p.file_stem()?.to_str().filter(|s| !s.chars().any(odd))?.to_string();
        let theme = read(&p).map(|(name, author, colors)| Theme { id: format!("file:{stem}"), name, author, colors });
        Some((stem, theme.map_err(|e| e.to_string())))
    };
    all.into_iter().filter_map(one).collect()
}

/// The user's own themes; looked for again if that is some time ago.
fn own<T>(with: impl FnOnce(&[Own]) -> T) -> T {
    let mut own = OWN.lock().unwrap();
    if own.as_ref().is_none_or(|o| o.0.elapsed() >= FRESH) {
        *own = Some((Instant::now(), scan(&dir())));
    }
    with(own.as_ref().map_or(&[], |o| &o.1))
}

fn presets() -> impl Iterator<Item = Theme> {
    PRESETS.iter().map(|(id, name, author, colors)| Theme { id: id.to_string(), name: name.to_string(), author: author.to_string(), colors: *colors })
}

fn find(id: &str) -> Result<Theme, String> {
    match id.strip_prefix("file:") {
        // Compared, and never made part of a path.
        Some(stem) => own(|all| all.iter().find(|o| o.0 == stem).map(|o| o.1.clone())).unwrap_or(Err("its file is gone".into())),
        None => presets().find(|t| t.id == id).ok_or("this version does not have it".into()),
    }
}

/// A file name that is safe everywhere.
fn stem(name: &str) -> String {
    let plain = name.to_lowercase().replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let mut s = plain.split('-').filter(|w| !w.is_empty()).collect::<Vec<_>>().join("-");
    // Windows keeps names like con and com1 for itself.
    if s.len() < 5 {
        s = format!("theme-{s}").trim_end_matches('-').into();
    }
    s
}

/// Take a file from anywhere into the folder, written anew; returns the id
/// and name of the theme.
pub fn import(from: &Path) -> Result<(String, String)> {
    let done = import_to(from, &dir());
    *OWN.lock().unwrap() = None;
    done
}

fn import_to(from: &Path, dir: &Path) -> Result<(String, String)> {
    let (name, author, p) = read(from)?;
    std::fs::create_dir_all(dir).context("the folder for themes cannot be made")?;
    let first = stem(&name);
    let there = scan(dir);
    let text = write(&name, &author, &p);
    for n in 1..=MANY {
        let stem = if n == 1 { first.clone() } else { format!("{first}-{n}") };
        // The same one twice stays one.
        if there.iter().any(|o| o.0 == stem && o.1.as_ref().is_ok_and(|t| (&t.name, &t.author, t.colors) == (&name, &author, p))) {
            return Ok((format!("file:{stem}"), name));
        }
        ensure!(there.len() < MANY, "there are {MANY} themes already");
        // Never over another one.
        match std::fs::File::create_new(dir.join(format!("{stem}.toml"))) {
            Ok(mut f) => {
                f.write_all(text.as_bytes()).context("it cannot be saved")?;
                return Ok((format!("file:{stem}"), name));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).context("it cannot be saved"),
        }
    }
    bail!("there are too many with this name")
}

/// The name and author of the colors in use, as a start for a file.
pub fn title(id: &str) -> (String, String) {
    match id {
        "" => ("Original".into(), "RustPaper".into()),
        "wallpaper" => ("My wallpaper".into(), String::new()),
        id => find(id).map_or(("My theme".into(), String::new()), |t| (t.name, t.author)),
    }
}

/// The colors in use as the text of a file for others.
pub fn share(name: &str, author: &str) -> String {
    let tidy = |s: &str| s.chars().filter(|c| !odd(*c)).take(NAME).collect::<String>().trim().to_string();
    let s = skin(color(tone(rgb(0x131316))));
    let [base, raised, text, accent, bad] = [s.base, s.raised, s.text, s.accent, s.bad].map(|c| bytes(of(c)));
    let name = Some(tidy(name)).filter(|n| !n.is_empty()).unwrap_or("My theme".into());
    write(&name, &tidy(author), &Palette { base, raised, text, accent, bad })
}

/// Save them there.
pub fn export(to: &Path, author: &str) -> Result<()> {
    let name = to.file_stem().unwrap_or_default().to_string_lossy();
    std::fs::write(to, share(&name, author)).context("the theme could not be saved")?;
    *OWN.lock().unwrap() = None;
    Ok(())
}

// For the settings window.

/// All themes to choose from.
pub fn list() -> Value {
    let own: Vec<Theme> = own(|all| all.iter().filter_map(|o| o.1.clone().ok()).collect());
    let one = |t: Theme| {
        let p = t.colors;
        json!({
            "id": t.id, "name": t.name, "author": t.author,
            "base": hex(p.base), "raised": hex(p.raised), "text": hex(p.text), "accent": hex(p.accent), "bad": hex(p.bad),
        })
    };
    presets().chain(own).map(one).collect()
}

/// Plain colors for others, also without a theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tones {
    pub base: Rgb,
    pub raised: Rgb,
    pub text: Rgb,
    pub accent: Rgb,
    pub bad: Rgb,
    /// Less important text.
    pub quiet: Rgb,
    pub on_accent: Rgb,
    pub light: bool,
}

pub fn tones() -> Tones {
    let s = skin(crate::start::SHEET);
    let [base, raised, text, accent, bad] = [s.base, s.raised, s.text, s.accent, s.bad].map(of);
    let quiet = mix(base, text, least(text, &[base, raised], READ).max(0.62));
    let b = bytes;
    Tones { base: b(base), raised: b(raised), text: b(text), accent: b(accent), bad: b(bad), quiet: b(quiet), on_accent: b(of(s.on(s.accent))), light: light(base) > light(text) }
}

/// The color the wallpaper had last.
static SEEN: Mutex<Option<Rgb>> = Mutex::new(None);

/// A theme by its id, `wallpaper`, or empty for the one in use.
pub fn palette(id: &str) -> Option<Palette> {
    match id {
        "" => *NOW.lock().unwrap(),
        "wallpaper" => SEEN.lock().unwrap().map(from_color),
        id => find(id).ok().map(|t| t.colors),
    }
}

/// Such that one can read it on all surfaces.
pub fn clear_on(c: Rgb, t: &Tones) -> Rgb {
    bytes(readable(tone(c), tone(t.text), &[tone(t.base), tone(t.raised)], READ + 0.05))
}

/// Colors for the page, ready for CSS, or null without a theme.
pub fn page() -> Value {
    NOW.lock().unwrap().as_ref().map(css).into()
}

fn css(p: &Palette) -> Value {
    let [base, raised, text, accent] = [p.base, p.raised, p.text, p.accent].map(tone);
    let bright = light(base) > light(text);
    let card = mix(base, raised, 0.5);
    let deep = if bright { card } else { mix(base, [0.0; 3], 0.25) };
    let hover = mix(raised, text, 0.08);
    let quiet = least(text, &[base, raised, card, deep], READ);
    let solid = |c: Tone| hex(bytes(c));
    let clear = |a: f32| format!("rgb({} {} {} / {a:.2})", p.text[0], p.text[1], p.text[2]);
    let s = Skin::new(p);
    json!({
        "page": solid(base),
        "raised": solid(raised),
        "card": solid(card),
        "deep": solid(deep),
        "hover": solid(hover),
        "track": solid(mix(raised, text, 0.14)),
        "line": clear(if bright { 0.14 } else { 0.08 }),
        "soft": clear(quiet.max(0.72)),
        "mute": clear(quiet.max(0.6)),
        "text": solid(text),
        "accent": solid(accent),
        "on_accent": solid(of(s.on(s.accent))),
        "bad": solid(readable(tone(p.bad), text, &[base, card, raised], READ + 0.05)),
        "light": bright,
        "shade": format!("{},{},{}", p.base[0], p.base[1], p.base[2]),
    })
}

/// The base, for windows before their page is there.
pub fn base() -> Option<Rgb> {
    NOW.lock().unwrap().map(|p| p.base)
}

/// Whether text on it has to be dark.
pub fn is_light(c: Rgb) -> bool {
    light(tone(c)) > 0.18
}

/// For tests that make pictures: wear the theme in `RP_THEME`.
#[cfg(test)]
pub fn wear() {
    if let Ok(id) = std::env::var("RP_THEME") {
        let p = if id == "wallpaper" { from_color([221, 122, 80]) } else { find(&id).unwrap().colors };
        set(Some(p));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.075, g: 0.075, b: 0.085, a: 1.0 };

    /// The presets, and what wallpapers of all hues give.
    fn all() -> Vec<Palette> {
        let hues = (0..24).flat_map(|h| [(0.9, 0.6), (0.4, 0.7), (0.05, 0.8)].map(|(s, l)| from_color(hsl(h as f32 / 24.0, s, l))));
        PRESETS.iter().map(|p| p.3).chain(hues).chain([from_color([200, 200, 205])]).collect()
    }

    fn seen(c: D2D1_COLOR_F, on: D2D1_COLOR_F) -> f32 {
        contrast(mix(of(on), of(c), c.a), of(on))
    }

    #[test]
    fn without_a_theme_nothing_changes() {
        let s = Skin { base: SHEET, raised: INK, text: WHITE, accent: WHITE, bad: RED, least: 0.0, faint: 0.0, own: false };
        for a in (0..=100).map(|a| a as f32 / 100.0) {
            assert!([s.ink(a), s.hint(a), s.mark(a), s.ring(a)].iter().all(|c| *c == faded(WHITE, a)));
            assert_eq!(s.pill(a), a);
        }
        // What the parts had in them before there were themes.
        assert_eq!(s.raised, D2D1_COLOR_F { r: 0.135, g: 0.135, b: 0.145, a: 1.0 });
        assert_eq!((s.on(s.bad), s.bad), (WHITE, D2D1_COLOR_F { r: 0.77, g: 0.17, b: 0.11, a: 1.0 }));
        assert_eq!(s.on(WHITE), D2D1_COLOR_F { r: 0.06, g: 0.06, b: 0.07, a: 1.0 });
        let own = D2D1_COLOR_F { r: 0.9, g: 0.9, b: 0.2, a: 1.0 };
        assert_eq!(s.over(own), Skin { base: own, ..s });
        assert_eq!((s.seen(own), s.call(own)), (own, own));
    }

    #[test]
    fn every_theme_reads_well() {
        for p in all() {
            let s = Skin::new(&p);
            let under = |a| color(mix(of(s.base), of(s.text), a));
            for on in [s.base, s.raised, under(0.08)] {
                assert!(seen(s.ink(0.0), on) >= 4.5, "{p:?}");
                assert!(seen(s.hint(0.0), on) >= 3.0, "{p:?}");
            }
            assert!(seen(s.accent, s.base) >= 3.0 && seen(s.accent, s.raised) >= 3.0, "{p:?}");
            assert!(seen(s.on(s.accent), s.accent) >= 4.5 && seen(s.on(s.bad), s.bad) >= 4.5, "{p:?}");
            // Over a white and a black wallpaper, however clear the dock is.
            for behind in [[0.0; 3], [1.0; 3]] {
                assert!(seen(s.text, color(mix(behind, of(s.base), s.pill(0.2)))) >= 4.5, "{p:?}");
            }
            // On whatever color the user gave the dock.
            for own in [[0.0; 3], [1.0; 3], [0.5; 3], [0.9, 0.2, 0.1], [0.1, 0.3, 0.9]] {
                let o = s.over(color(own));
                assert!(seen(o.text, o.base) >= 4.5 && seen(o.accent, o.base) >= 3.0, "{p:?} {own:?}");
            }
        }
        assert_eq!(PRESETS.iter().filter(|p| Skin::new(&p.3).is_light()).count(), 2);
    }

    #[test]
    fn the_page_gets_colors_that_read() {
        for p in all() {
            let v = css(&p);
            let get = |k: &str| tone(colors::parse(v[k].as_str().unwrap()).unwrap());
            let quiet = |k: &str| v[k].as_str().unwrap().rsplit(' ').next().unwrap().trim_end_matches(')').parse::<f32>().unwrap();
            for on in ["page", "card", "raised", "deep"].map(get) {
                for k in ["soft", "mute"] {
                    assert!(contrast(mix(on, get("text"), quiet(k)), on) >= 4.5, "{k} {p:?}");
                }
                assert!(contrast(get("bad"), on) >= 4.5 || on == get("deep"), "{p:?}");
            }
            assert!(contrast(get("on_accent"), get("accent")) >= 4.5, "{p:?}");
        }
        let latte = css(&palette("catppuccin-latte").unwrap());
        assert_eq!((&latte["light"], &latte["shade"], &latte["page"]), (&json!(true), &json!("239,241,245"), &json!("#eff1f5")));
    }

    #[test]
    fn follows_the_wallpaper() {
        let p = from_color(rgb(0xdd7a50));
        assert_eq!([p.base, p.raised, p.text, p.accent].map(hex), ["#1e1410", "#33251e", "#f3ebe8", "#dd7a50"]);
        let grey = from_color([200, 200, 205]);
        assert!(grey.base[0] == grey.base[2] && grey.text[0] == grey.text[2]);
    }

    const GOOD: &str = "format = 1\nname = \"My theme\"\nauthor = \"someone\"\nbase = \"#1e1e2e\"\nraised = \"#313244\"\ntext = \"#cdd6f4\"\naccent = \"#CBA6F7\"\nbad = \"#f38ba8\"\nfont = \"x\"\n";

    #[test]
    fn strangers_files_are_checked() {
        let (name, author, p) = parse(GOOD).unwrap();
        assert_eq!((name.as_str(), author.as_str(), p), ("My theme", "someone", palette("catppuccin-mocha").unwrap()));
        assert!(parse(&format!("\u{FEFF}{GOOD}")).is_ok());
        assert!(parse(&GOOD.replace("author = \"someone\"\n", "")).is_ok());
        for (from, to) in [
            ("#1e1e2e", "#+1e1e2"),
            ("#1e1e2e", "red"),
            ("#1e1e2e", "#1e1e2é"),
            ("\"#1e1e2e\"", "7"),
            ("bad = \"#f38ba8\"\n", ""),
            ("format = 1", "format = 2"),
            ("format = 1", "format = \"1\""),
            ("format = 1\n", ""),
            ("My theme", ""),
            ("My theme", "a\u{202E}b"),
            ("My theme", "a\\u0007b"),
            ("someone", "a\\nb"),
            ("My theme", "a name that goes on and on and on and on and on"),
            // Hard to read.
            ("#cdd6f4", "#55556a"),
            ("#313244", "#c0c0d0"),
        ] {
            assert!(parse(&GOOD.replace(from, to)).is_err(), "{to:?}");
        }
        // An accent nobody could see is mended, and markup is only a name.
        let p = parse(&GOOD.replace("#CBA6F7", "#1e1e2f").replace("My theme", "<b>x</b>")).unwrap();
        assert!(contrast(tone(p.2.accent), tone(p.2.raised)) >= 3.0 && p.0 == "<b>x</b>");
        for junk in ["", "[[[[", "format = 1", &"[".repeat(9000), &"a.".repeat(8000)] {
            assert!(parse(junk).is_err());
        }
        assert_eq!([" Con ", "Café Noir!", "..\\..\\x", "日本", "com1"].map(stem), ["theme-con", "caf-noir", "theme-x", "theme", "theme-com1"]);
    }

    #[test]
    fn files_come_in_and_go_out() {
        let t = std::env::temp_dir().join(format!("rustpaper-themes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (dir, from) = (t.join("themes"), t.join("some file.toml"));
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(&from, GOOD).unwrap();
        assert_eq!(import_to(&from, &dir).unwrap(), ("file:my-theme".into(), "My theme".into()));
        // Written anew, without what else was in it.
        let kept = std::fs::read_to_string(dir.join("my-theme.toml")).unwrap();
        assert!(!kept.contains("font") && kept.contains("#cba6f7"));
        assert_eq!(import_to(&from, &dir).unwrap().0, "file:my-theme");
        // Another one of that name does not take its place.
        std::fs::write(&from, GOOD.replace("#f38ba8", "#ff0000")).unwrap();
        assert_eq!(import_to(&from, &dir).unwrap().0, "file:my-theme-2");
        assert_eq!(std::fs::read_to_string(dir.join("my-theme.toml")).unwrap(), kept);
        std::fs::write(&from, format!("{GOOD}# {}", "x".repeat(17 * 1024))).unwrap();
        assert!(import_to(&from, &dir).is_err());
        assert!(import_to(&t.join("not there.toml"), &dir).is_err() && import_to(&dir, &dir).is_err());
        std::fs::write(dir.join("broken.toml"), "nonsense").unwrap();
        std::fs::create_dir(dir.join("folder.toml")).unwrap();
        let all = scan(&dir);
        assert_eq!(all.iter().filter(|o| o.1.is_ok()).count(), 2);
        assert_eq!(all.len(), 4);
        std::fs::remove_dir_all(&t).unwrap();
        // What goes out can come in.
        for p in PRESETS.map(|p| p.3) {
            assert_eq!(parse(&write("A \"b\" \\ c", "", &p)).unwrap(), ("A \"b\" \\ c".into(), String::new(), p));
        }
        let (name, _, p) = parse(&share("\u{202E}", "me")).unwrap();
        assert_eq!((name.as_str(), hex(p.base).as_str()), ("My theme", "#131316"));
    }

    #[test]
    fn unknown_themes_are_not_fatal() {
        assert!(find("from-the-future").is_err() && find("file:..\\config").is_err() && find("neon").is_ok());
        let c: config::Config = toml::from_str("[look]\ntheme = \"glass\"\n").unwrap();
        assert_eq!((c.look.colors.as_str(), c.look.keep), ("", false));
    }
}
