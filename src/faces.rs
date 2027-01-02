//! The designs of the large clock on the desktop.

use std::f32::consts::{FRAC_PI_2, TAU};

use anyhow::Result;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows_core::{PCWSTR, w};

use crate::{
    config::Face,
    island::{DAYS, MONTHS, clock_text},
    paint::{Align, Canvas, WHITE, faded, rect},
};

const DARK: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.07, g: 0.07, b: 0.08, a: 0.94 };
const SEGOE: PCWSTR = w!("Segoe UI Variable Display");

/// What it is now, and how to say it.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Now {
    pub hour: u16,
    pub minute: u16,
    /// Sunday is 0, January 1.
    pub weekday: u16,
    pub day: u16,
    pub month: u16,
    pub year: u16,
    pub hours24: bool,
}

impl Now {
    fn weekday(&self) -> &'static str {
        DAYS[self.weekday as usize % 7]
    }

    fn month(&self) -> &'static str {
        MONTHS[(self.month as usize + 11) % 12]
    }

    /// The hour as the clock has it, always with two digits.
    fn hour(&self) -> u16 {
        if self.hours24 { self.hour % 24 } else { (self.hour + 11) % 12 + 1 }
    }

    /// Without what stands behind it, as in 9:47 PM.
    fn short(&self) -> String {
        clock_text(self.hour, self.minute, self.hours24).split(' ').next().unwrap_or("").into()
    }
}

/// Without the room for the shadow.
pub fn size(f: Face) -> (f32, f32) {
    match f {
        Face::Large => (340.0, 178.0),
        Face::Thin => (440.0, 200.0),
        Face::Stacked => (210.0, 270.0),
        Face::Weekday => (720.0, 168.0),
        Face::Words => (460.0, 176.0),
        Face::Line => (430.0, 92.0),
        Face::Serif => (420.0, 176.0),
        Face::Flip => (372.0, 176.0),
        Face::Hands => (280.0, 280.0),
        Face::Ring => (260.0, 260.0),
        Face::Dots => (420.0, 150.0),
        Face::Segments => (400.0, 168.0),
        Face::Terminal => (400.0, 116.0),
    }
}

/// Air between the letters.
fn spaced(text: &str) -> String {
    text.chars().flat_map(|c| [c, '\u{2002}']).collect::<String>().trim_end().into()
}

fn number(n: u16) -> String {
    const SMALL: [&str; 20] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen",
        "sixteen", "seventeen", "eighteen", "nineteen",
    ];
    const TENS: [&str; 6] = ["", "", "twenty", "thirty", "forty", "fifty"];
    match (n as usize / 10, n as usize % 10) {
        (0 | 1, _) => SMALL[n as usize].into(),
        (t, 0) => TENS[t % 6].into(),
        (t, o) => format!("{} {}", TENS[t % 6], SMALL[o]),
    }
}

fn words(now: &Now) -> (String, String) {
    let minute = match now.minute {
        0 => "o\u{2019}clock".into(),
        m @ 1..=9 => format!("oh {}", number(m)),
        m => number(m),
    };
    (number((now.hour + 11) % 12 + 1), minute)
}

/// Part of a circle, from the top and to the right. `from` and `to` are 0 to 1.
fn arc(c: &Canvas, (x, y): (f32, f32), r: f32, (from, to): (f32, f32), wide: f32, color: D2D1_COLOR_F) -> Result<()> {
    let n = ((to - from) * 120.0).ceil().max(1.0) as usize;
    let line = (0..=n).map(|i| {
        let (s, k) = ((from + (to - from) * i as f32 / n as f32) * TAU - FRAC_PI_2).sin_cos();
        (x + k * r, y + s * r)
    });
    c.stroke(&line.collect::<Vec<_>>(), wide, color)
}

/// Five wide and seven high, a bit for each dot, the left one highest.
const DIGITS: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
    [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
    [0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110],
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
    [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
];

/// Which of the seven strokes: top, upper left, upper right, middle, lower
/// left, lower right, bottom.
const STROKES: [u8; 10] = [0b1110111, 0b0010010, 0b1011101, 0b1011011, 0b0111010, 0b1101011, 0b1101111, 0b1010010, 0b1111111, 0b1111011];

fn digit(c: &Canvas, n: usize, (x, y): (f32, f32), (w, h): (f32, f32), thick: f32, color: D2D1_COLOR_F) -> Result<()> {
    let (gap, half) = (1.5, (h - thick) / 2.0);
    let flat = |down: f32| rect(x + thick / 2.0 + gap, y + down, w - thick - 2.0 * gap, thick);
    let tall = |right: f32, down: f32| rect(x + right, y + down + thick / 2.0 + gap, thick, half - 2.0 * gap);
    let all: [D2D_RECT_F; 7] = [flat(0.0), tall(0.0, 0.0), tall(w - thick, 0.0), flat(half), tall(0.0, half), tall(w - thick, half), flat(h - thick)];
    for (i, r) in all.into_iter().enumerate() {
        let on = STROKES[n % 10] >> (6 - i) & 1 == 1;
        // The others can be seen a little, as on a real one.
        c.pill(r, thick / 2.0, if on { color } else { faded(color, 0.1) })?;
    }
    Ok(())
}

pub fn draw(c: &Canvas, f: Face, now: &Now, (x, y): (f32, f32), ink: D2D1_COLOR_F) -> Result<()> {
    let (w, h) = size(f);
    let long = format!("{}, {} {}", now.weekday(), now.day, now.month());
    let two = |n: u16| format!("{n:02}");
    match f {
        Face::Large => {
            c.line(&clock_text(now.hour, now.minute, now.hours24), if now.hours24 { 128.0 } else { 84.0 }, 500, Align::Center, rect(x, y, w, 136.0), ink)?;
            c.line(&long, 23.0, 500, Align::Center, rect(x, y + 142.0, w, 32.0), ink)
        }
        Face::Thin => {
            c.letters(SEGOE, &now.short(), 158.0, 200, Align::Center, rect(x - 20.0, y - 8.0, w + 40.0, 170.0), ink)?;
            c.letters(SEGOE, &spaced(&long), 15.0, 400, Align::Center, rect(x, y + 168.0, w, 28.0), ink)
        }
        Face::Stacked => {
            c.letters(SEGOE, &two(now.hour()), 148.0, 700, Align::Left, rect(x, y - 24.0, w + 20.0, 150.0), ink)?;
            c.letters(SEGOE, &two(now.minute), 148.0, 200, Align::Left, rect(x, y + 88.0, w + 20.0, 150.0), ink)?;
            c.line(&format!("{} {}", now.weekday(), now.day), 18.0, 500, Align::Left, rect(x + 8.0, y + 238.0, w, 28.0), ink)
        }
        Face::Weekday => {
            let day = spaced(&now.weekday().to_uppercase());
            c.letters(w!("Bahnschrift"), &day, 78.0, 600, Align::Center, rect(x - 30.0, y, w + 60.0, 92.0), ink)?;
            c.letters(w!("Bahnschrift"), &spaced(&format!("{} {} {}", now.day, now.month(), now.year)), 18.0, 400, Align::Center, rect(x, y + 98.0, w, 26.0), ink)?;
            c.letters(w!("Bahnschrift"), &format!("\u{2013}  {}  \u{2013}", clock_text(now.hour, now.minute, now.hours24)), 22.0, 400, Align::Center, rect(x, y + 134.0, w, 30.0), ink)
        }
        Face::Words => {
            let (hour, minute) = words(now);
            c.letters(SEGOE, &hour, 84.0, 700, Align::Left, rect(x, y - 10.0, w + 20.0, 96.0), ink)?;
            c.letters(SEGOE, &minute, 60.0, 300, Align::Left, rect(x + 2.0, y + 70.0, w + 20.0, 70.0), ink)?;
            c.line(&long, 17.0, 500, Align::Left, rect(x + 5.0, y + 144.0, w, 28.0), faded(ink, 0.9))
        }
        Face::Line => {
            let time = clock_text(now.hour, now.minute, now.hours24);
            let size = if now.hours24 { 76.0 } else { 56.0 };
            c.letters(SEGOE, &time, size, 600, Align::Right, rect(x - 20.0, y, 232.0, h), ink)?;
            c.pill(rect(x + 230.0, y + 14.0, 3.0, h - 28.0), 1.5, ink)?;
            c.line(now.weekday(), 24.0, 600, Align::Left, rect(x + 252.0, y + 13.0, 180.0, 34.0), ink)?;
            c.line(&format!("{} {}", now.day, now.month()), 19.0, 400, Align::Left, rect(x + 252.0, y + 46.0, 180.0, 30.0), faded(ink, 0.92))
        }
        Face::Serif => {
            c.letters(w!("Georgia"), &now.short(), 124.0, 400, Align::Center, rect(x, y - 6.0, w, 142.0), ink)?;
            c.letters(w!("Georgia"), &long, 21.0, 400, Align::Center, rect(x, y + 138.0, w, 34.0), ink)
        }
        Face::Flip => {
            for (i, text) in [two(now.hour()), two(now.minute)].iter().enumerate() {
                let r = rect(x + i as f32 * 194.0, y, 178.0, h);
                c.pill(r, 22.0, DARK)?;
                c.letters(SEGOE, text, 136.0, 700, Align::Center, rect(r.left - 10.0, y - 6.0, 198.0, h + 4.0), ink)?;
                c.pill(rect(r.left, y + h / 2.0 - 1.5, 178.0, 3.0), 0.0, D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.85 })?;
            }
            Ok(())
        }
        Face::Hands => {
            let (mx, my, r) = (x + w / 2.0, y + h / 2.0, w / 2.0);
            let at = |part: f32, far: f32| {
                let (s, k) = (part * TAU - FRAC_PI_2).sin_cos();
                (mx + k * far, my + s * far)
            };
            for i in 0..60 {
                let (part, large) = (i as f32 / 60.0, i % 5 == 0);
                c.stroke(&[at(part, r - if large { 16.0 } else { 7.0 }), at(part, r - 2.0)], if large { 4.0 } else { 1.5 }, faded(ink, if large { 1.0 } else { 0.7 }))?;
            }
            c.line(&format!("{} {}", &now.weekday()[..3], now.day), 15.0, 600, Align::Center, rect(mx - 50.0, my + 44.0, 100.0, 22.0), faded(ink, 0.9))?;
            let minute = now.minute as f32 / 60.0;
            c.stroke(&[(mx, my), at((now.hour % 12) as f32 / 12.0 + minute / 12.0, r * 0.52)], 9.0, ink)?;
            c.stroke(&[(mx, my), at(minute, r * 0.8)], 5.0, ink)?;
            c.pill(rect(mx - 8.0, my - 8.0, 16.0, 16.0), 8.0, ink)
        }
        Face::Ring => {
            let middle = (x + w / 2.0, y + h / 2.0);
            let (minute, day) = (now.minute as f32 / 60.0, (now.hour as f32 * 60.0 + now.minute as f32) / 1440.0);
            arc(c, middle, 124.0, (0.0, 1.0), 8.0, faded(ink, 0.2))?;
            arc(c, middle, 124.0, (0.0, minute.max(0.002)), 8.0, ink)?;
            // The day goes around inside.
            arc(c, middle, 110.0, (0.0, 1.0), 3.0, faded(ink, 0.14))?;
            arc(c, middle, 110.0, (0.0, day.max(0.002)), 3.0, faded(ink, 0.75))?;
            c.letters(SEGOE, &now.short(), 66.0, 600, Align::Center, rect(x, y + 76.0, w, 84.0), ink)?;
            c.line(&format!("{}, {} {}", &now.weekday()[..3], now.day, &now.month()[..3]), 17.0, 500, Align::Center, rect(x, y + 156.0, w, 26.0), faded(ink, 0.9))
        }
        Face::Dots => {
            const STEP: f32 = 15.0;
            let (hour, minute) = (now.hour() as usize, now.minute as usize);
            let round = |col: f32, row: f32, a: f32| c.pill(rect(x + 8.0 + col * STEP, y + row * STEP, 11.0, 11.0), 5.5, faded(ink, a));
            for (col, n) in [(0.0, hour / 10), (6.0, hour % 10), (15.0, minute / 10), (21.0, minute % 10)] {
                for (row, line) in DIGITS[n].iter().enumerate() {
                    for i in 0..5 {
                        round(col + i as f32, row as f32, if line >> (4 - i) & 1 == 1 { 1.0 } else { 0.13 })?;
                    }
                }
            }
            round(12.5, 2.0, 1.0)?;
            round(12.5, 4.0, 1.0)?;
            c.line(&long, 16.0, 500, Align::Center, rect(x, y + 114.0, w, 28.0), ink)
        }
        Face::Segments => {
            let (hour, minute) = (now.hour() as usize, now.minute as usize);
            for (left, n) in [(6.0, hour / 10), (100.0, hour % 10), (224.0, minute / 10), (318.0, minute % 10)] {
                digit(c, n, (x + left, y), (76.0, 130.0), 13.0, ink)?;
            }
            for down in [38.0, 80.0] {
                c.pill(rect(x + 193.0, y + down, 14.0, 14.0), 4.0, ink)?;
            }
            for i in 0..7u16 {
                let today = (now.weekday + 6) % 7 == i;
                c.letters(w!("Bahnschrift"), &DAYS[(i as usize + 1) % 7][..3].to_uppercase(), 13.0, if today { 700 } else { 400 }, Align::Center, rect(x + i as f32 * w / 7.0, y + 142.0, w / 7.0, 22.0), faded(ink, if today { 1.0 } else { 0.45 }))?;
            }
            Ok(())
        }
        Face::Terminal => {
            let mono = w!("Cascadia Mono");
            let green = D2D1_COLOR_F { r: 0.45, g: 0.9, b: 0.55, a: 1.0 };
            let sign = if (ink.r, ink.g, ink.b) == (WHITE.r, WHITE.g, WHITE.b) { green } else { ink };
            c.letters(mono, "$ date", 18.0, 400, Align::Left, rect(x, y, w, 26.0), sign)?;
            c.letters(mono, &clock_text(now.hour, now.minute, now.hours24), 46.0, 600, Align::Left, rect(x, y + 26.0, w, 58.0), ink)?;
            c.letters(mono, &format!("{} {} {} {}", &now.weekday()[..3], now.day, &now.month()[..3], now.year), 18.0, 400, Align::Left, rect(x, y + 86.0, w, 28.0), faded(ink, 0.9))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_the_time() {
        let at = |hour, minute| words(&Now { hour, minute, ..Default::default() });
        assert_eq!(at(21, 47), ("nine".into(), "forty seven".into()));
        assert_eq!(at(0, 0), ("twelve".into(), "o\u{2019}clock".into()));
        assert_eq!(at(13, 5), ("one".into(), "oh five".into()));
        assert_eq!(at(12, 30), ("twelve".into(), "thirty".into()));
        for m in 0..60 {
            assert!(!at(1, m).1.is_empty());
        }
        let n = Now { hour: 0, minute: 5, ..Default::default() };
        assert_eq!((n.hour(), Now { hours24: true, ..n }.hour(), Now { hour: 13, ..n }.short()), (12, 0, "1:05".into()));
    }
}
