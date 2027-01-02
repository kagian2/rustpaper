//! Shows this PC and its desktop in the terminal, next to a picture in the
//! colors of the desktop. Reads only; nothing is sent anywhere.

mod art;
mod facts;
mod logos;
mod wall;

use std::io::{IsTerminal, Write};

use windows::Win32::System::Console::*;

type Rgb = [u8; 3];

const HELP: &str = "\
rustfetch: this PC and its desktop, in the terminal

  rustfetch                     your wallpaper beside what there is to know
  rustfetch --logo <name>       something else in its place:
                                  wallpaper, letters (the wallpaper in letters)
                                  fuji, katana, city, skull, crab, cat, alien, heart
                                  windows, ten, seven, paper, sword, kitten, none
                                  random
  rustfetch --color <color>     #rrggbb, rainbow or off
  rustfetch --save              with --logo or --color: use them from now on
  rustfetch --all               look at all pictures
  rustfetch --json              for scripts

To see it in each new terminal, put rustfetch into your PowerShell profile.";

/// Bright enough to be read on a dark terminal.
fn lift([r, g, b]: Rgb) -> Rgb {
    let bright = (r as u32 * 3 + g as u32 * 6 + b as u32) / 10;
    if bright >= 110 {
        return [r, g, b];
    }
    let by = (110 - bright) as f32 / (255 - bright) as f32;
    [r, g, b].map(|c| (c as f32 + (255.0 - c as f32) * by) as u8)
}

fn hue(h: f32) -> Rgb {
    let c = |o: f32| {
        let k = (h * 6.0 + o) % 6.0;
        ((1.0 - 0.55 * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0) as u8
    };
    [c(5.0), c(3.0), c(1.0)]
}

fn parse(c: &str) -> Option<Rgb> {
    let n = u32::from_str_radix(c.trim_start_matches('#'), 16).ok().filter(|_| c.trim_start_matches('#').len() == 6)?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

enum Ink {
    Off,
    Rainbow,
    /// From here to there, over the logo.
    Fade(Rgb, Rgb),
}

impl Ink {
    fn at(&self, part: f32) -> Option<Rgb> {
        match self {
            Self::Off => None,
            Self::Rainbow => Some(hue(part.fract())),
            Self::Fade(a, b) => Some([0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * part) as u8)),
        }
    }
}

fn paint(out: &mut String, text: &str, c: Option<Rgb>, bold: bool) {
    match c {
        Some([r, g, b]) => out.push_str(&format!("\x1b[{}38;2;{r};{g};{b}m{text}\x1b[0m", if bold { "1;" } else { "" })),
        None => out.push_str(text),
    }
}

fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most { text.into() } else { text.chars().take(most.saturating_sub(1)).chain(['\u{2026}']).collect() }
}

/// A logo of letters, in the colors of `ink`.
fn colored(logo: &[&str], ink: &Ink) -> Vec<(String, usize)> {
    let wide = logo.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let part = |x: usize, y: usize| (x as f32 / wide.max(1) as f32 + y as f32 / logo.len().max(1) as f32) / 2.0;
    logo.iter()
        .enumerate()
        .map(|(y, l)| {
            let (mut out, mut run) = (String::new(), String::new());
            // A few letters share a color, or there would be more codes than logo.
            for (x, c) in l.chars().enumerate() {
                run.push(c);
                if x % 3 == 2 {
                    paint(&mut out, &std::mem::take(&mut run), ink.at(part(x, y)), false);
                }
            }
            paint(&mut out, &run, ink.at(part(l.chars().count(), y)), false);
            (out, l.chars().count())
        })
        .collect()
}

/// How full something is, if the text says so at its end.
fn full(text: &str) -> Option<u32> {
    text.strip_suffix("%)")?.rsplit_once('(')?.1.parse().ok().filter(|p| *p <= 100)
}

fn bar(out: &mut String, percent: u32) {
    const LONG: u32 = 12;
    let on = (percent * LONG).div_ceil(100);
    for i in 0..LONG {
        // Green, yellow, then red, as it fills up.
        let t = i as f32 / (LONG - 1) as f32;
        let c = if t < 0.55 { [80 + (170.0 * t / 0.55) as u8, 220, 120] } else { [250, 220 - (150.0 * (t - 0.55) / 0.45) as u8, 105] };
        paint(out, "\u{2501}", Some(if i < on { c } else { [72, 74, 84] }), false);
    }
}

/// The picture and the facts beside each other, or only the facts where there
/// is no room for both.
fn page(logo: &[(String, usize)], facts: &[(&str, String)], ink: &Ink, width: usize) -> String {
    let wide = logo.iter().map(|l| l.1).max().unwrap_or(0);
    let wide = if wide + 44 > width { 0 } else { wide };
    let logo = if wide == 0 { &[] } else { logo };
    let plain = matches!(ink, Ink::Off);
    let names = facts.iter().skip(1).map(|f| f.0.chars().count()).max().unwrap_or(0) + 2;
    let room = width.saturating_sub(wide + if wide > 0 { 5 } else { 1 } + names + 1).max(16);
    let mut lines: Vec<String> = Vec::new();
    for (i, (name, text)) in facts.iter().enumerate() {
        let mut l = String::new();
        if i == 0 {
            let (me, pc) = text.split_once('@').unwrap_or((text, ""));
            paint(&mut l, me, ink.at(0.0), true);
            if !pc.is_empty() {
                l.push('@');
                paint(&mut l, pc, ink.at(1.0), true);
            }
            lines.push(l);
            let (mut l, n) = (String::new(), text.chars().count());
            (0..n).for_each(|x| paint(&mut l, "\u{2500}", ink.at(x as f32 / n as f32), false));
            lines.push(l);
            continue;
        }
        paint(&mut l, &format!("{name:<names$}"), ink.at(i as f32 / facts.len() as f32), true);
        let text = cut(text, room);
        l += &text;
        if let Some(p) = full(&text).filter(|_| !plain && text.chars().count() + 14 <= room) {
            l += "  ";
            bar(&mut l, p);
        }
        lines.push(l);
    }
    if !plain {
        lines.push(String::new());
        for row in [40, 100] {
            lines.push((0..8).map(|c| format!("\x1b[{}m   ", row + c)).collect::<String>() + "\x1b[0m");
        }
    }
    let tall = logo.len().max(lines.len());
    let (above, before) = ((tall - logo.len()) / 2, (tall - lines.len()) / 2);
    let mut out = String::from("\n");
    for y in 0..tall {
        if wide > 0 {
            out.push_str("  ");
            let (l, n) = y.checked_sub(above).and_then(|i| logo.get(i)).map_or(("", 0), |l| (&l.0, l.1));
            out.push_str(l);
            out.push_str(&" ".repeat(wide - n + 3));
        } else {
            out.push(' ');
        }
        out.push_str(y.checked_sub(before).and_then(|i| lines.get(i)).map_or("", |l| l));
        out.push('\n');
    }
    out.push('\n');
    out
}

/// A logo by its name, and the name it had in the end.
fn logo(name: &str, wall: Option<&wall::Wall>, ink: &Ink) -> Option<Vec<(String, usize)>> {
    let plain = matches!(ink, Ink::Off);
    // One without colors gets those of everything else here.
    let picture = |w: &wall::Wall, wide: usize, high: usize| {
        let p = w.picture(wide, high);
        if w.colors().is_some() { p } else { art::dipped(p, |t| ink.at(t)) }
    };
    match (name, wall) {
        ("wallpaper", Some(w)) => Some(art::lines(&picture(w, 38, 36), plain)),
        ("letters", Some(w)) => Some(art::letters(&picture(w, 42, 38), plain)),
        ("wallpaper" | "letters", None) => logo("windows", None, ink),
        _ => art::find(name).map(|p| art::lines(&p, plain)).or_else(|| logos::find(name).map(|l| colored(&l, ink))),
    }
}

/// What was chosen with `--save`: a logo and a color, each on its line.
fn choices() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"RustPaper\rustfetch.txt")
}

fn json(facts: &[(&str, String)]) -> String {
    let safe = |t: &str| t.chars().map(|c| match c {
        '"' => "\\\"".into(),
        '\\' => "\\\\".into(),
        c if c.is_control() => " ".into(),
        c => c.to_string(),
    }).collect::<String>();
    let all: Vec<String> = facts.iter().map(|(n, t)| format!("  \"{}\": \"{}\"", if n.is_empty() { "User" } else { n }, safe(t))).collect();
    format!("{{\n{}\n}}\n", all.join(",\n"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str);
    if args.iter().any(|a| ["--help", "-h", "help", "/?"].contains(&a.as_str())) {
        return println!("{HELP}");
    }
    let (mut width, mut plain) = (100, !std::io::stdout().is_terminal() || std::env::var_os("NO_COLOR").is_some());
    unsafe {
        let _ = SetConsoleOutputCP(65001);
        if let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) {
            let mut mode = CONSOLE_MODE(0);
            if GetConsoleMode(h, &mut mode).is_ok() {
                plain |= SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_err();
            }
            let mut about = CONSOLE_SCREEN_BUFFER_INFO::default();
            if GetConsoleScreenBufferInfo(h, &mut about).is_ok() {
                width = (about.srWindow.Right - about.srWindow.Left + 1).max(40) as usize;
            }
        }
    }
    let facts = facts::all();
    if args.iter().any(|a| a == "--json") {
        print!("{}", json(&facts));
        return;
    }
    let saved = std::fs::read_to_string(choices()).unwrap_or_default();
    let mut saved = saved.lines().map(str::trim);
    let (was_logo, was_color) = (saved.next().unwrap_or(""), saved.next().unwrap_or(""));
    let color = after("--color").unwrap_or(was_color);
    let wall = wall::now();
    let ink = match color {
        "off" => Ink::Off,
        "rainbow" => Ink::Rainbow,
        // Asked for, it is given also where it goes into a file.
        c if parse(c).is_some() => {
            plain &= after("--color").is_none();
            let c = lift(parse(c).unwrap_or_default());
            Ink::Fade(c, c.map(|v| v + ((255 - v) as f32 * 0.45) as u8))
        }
        _ => {
            // Of the wallpaper, or of Windows unless that is gray.
            let strong = |c: &Rgb| c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0) > 40;
            let (a, b) = wall.as_ref().and_then(|w| w.colors()).or_else(|| facts::accent().filter(strong).map(|c| (c, c.map(|v| v + ((255 - v) as f32 * 0.45) as u8)))).unwrap_or(([88, 166, 255], [198, 120, 255]));
            Ink::Fade(lift(a), lift(b))
        }
    };
    let ink = if plain && std::env::var_os("FORCE_COLOR").is_none() { Ink::Off } else { ink };
    let every = || ["wallpaper", "letters"].into_iter().chain(art::NAMES).chain(logos::ALL.map(|l| l.0));
    let mut out = String::new();
    if args.iter().any(|a| a == "--all") {
        for name in every().filter(|n| *n != "none") {
            out += &format!("\n  {name}\n\n");
            for (l, _) in logo(name, wall.as_ref(), &ink).unwrap_or_default() {
                out += &format!("  {l}\n");
            }
        }
    } else {
        let name = after("--logo").unwrap_or(if was_logo.is_empty() { "wallpaper" } else { was_logo }).to_lowercase();
        let all: Vec<&str> = every().filter(|n| *n != "none").collect();
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.subsec_nanos() as usize / 100);
        let name = if name == "random" { all[time % all.len()].to_string() } else { name };
        let Some(logo) = logo(&name, wall.as_ref(), &ink) else {
            eprintln!("There is no such logo. There are {} and random.", every().collect::<Vec<_>>().join(", "));
            std::process::exit(1);
        };
        out = page(&logo, &facts, &ink, width);
        if args.iter().any(|a| a == "--save") {
            let file = choices();
            let _ = file.parent().map(std::fs::create_dir_all);
            out += &match std::fs::write(&file, format!("{}\n{color}\n", after("--logo").unwrap_or(was_logo))) {
                Ok(()) => "  Saved. From now on rustfetch looks like this.\n\n".to_string(),
                Err(e) => format!("  Could not save that: {e}\n\n"),
            };
        }
    }
    // Whoever reads it may have gone.
    let _ = std::io::stdout().write_all(out.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(t: &str) -> String {
        let (mut out, mut code) = (String::new(), false);
        for c in t.chars() {
            match c {
                '\x1b' => code = true,
                'm' if code => code = false,
                c if !code => out.push(c),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn fits_the_terminal() {
        let facts = vec![("", "me@pc".to_string()), ("System", "Windows 11 ".repeat(20)), ("Memory", "1 GB of 2 GB (50%)".into())];
        for name in logos::ALL.map(|l| l.0).into_iter().chain(art::NAMES) {
            for width in [40, 60, 80, 120, 200] {
                for ink in [Ink::Off, Ink::Rainbow] {
                    let p = bare(&page(&logo(name, None, &ink).unwrap(), &facts, &ink, width));
                    let most = p.lines().map(|l| l.trim_end().chars().count()).max().unwrap();
                    assert!(most <= width, "{name}: {most} of {width}\n{p}");
                    assert!(p.contains("me@pc") && p.contains("Memory"));
                }
            }
        }
        assert_eq!((full("3 GB of 9 GB (46%)"), full("(x%)"), full("12%")), (Some(46), None, None));
        assert!(logos::find("nothing like it").is_none());
    }

    #[test]
    fn writes_what_others_can_read() {
        let j = json(&[("", "a\"b".into()), ("Shell", "C:\\x".into())]);
        assert_eq!(j, "{\n  \"User\": \"a\\\"b\",\n  \"Shell\": \"C:\\\\x\"\n}\n");
        assert_eq!((parse("#ff8000"), parse("red"), lift([0, 0, 0])), (Some([255, 128, 0]), None, [110; 3]));
    }

    #[test]
    fn finds_something_out() {
        let t = std::time::Instant::now();
        let all = facts::all();
        for need in ["System", "Processor", "Memory"] {
            assert!(all.iter().any(|f| f.0 == need && !f.1.is_empty()), "{need}");
        }
        assert!(t.elapsed().as_millis() < 1500, "{:?}", t.elapsed());
    }
}
