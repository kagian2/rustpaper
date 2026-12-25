//! The month the dock shows above its clock: only days, no messages.

use anyhow::Result;
use windows::Win32::{Globalization::*, Graphics::Direct2D::Common::*, System::SystemInformation::GetLocalTime};
use windows_core::PCWSTR;

use crate::{
    island::{DAYS, MONTHS, Spring},
    paint::{Align, Canvas, WHITE, faded, rect},
    popup::inside,
};

pub const WIDE: f32 = 308.0;
pub const TALL: f32 = 344.0;
const EDGE: f32 = 14.0;
const CELL: f32 = 40.0;
/// Where the names of the days and the first week are.
const NAMES: f32 = 74.0;
const WEEKS: f32 = 96.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    Title,
    Back,
    On,
    Free,
}

pub struct Calendar {
    pub open: bool,
    pub seen: Spring,
    /// Year and month in sight, and today.
    month: (i32, i32),
    today: (i32, i32, i32),
    /// How far the month still has to slide, in months.
    slide: Spring,
    /// The day a week begins with, 0 is Sunday.
    first: i32,
}

/// Day of the week of the first of a month, 0 is Sunday.
fn starts(year: i32, month: i32) -> i32 {
    let (y, m) = if month < 3 { (year - 1, month + 12) } else { (year, month) };
    // Zeller's rule, which counts from Saturday.
    (1 + 13 * (m + 1) / 5 + y + y / 4 - y / 100 + y / 400 + 6).rem_euclid(7)
}

fn days(year: i32, month: i32) -> i32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `by` months later.
fn later((year, month): (i32, i32), by: i32) -> (i32, i32) {
    let n = year * 12 + month - 1 + by;
    (n.div_euclid(12), n.rem_euclid(12) + 1)
}

/// What Windows is set to: 0 is Monday there.
fn first_day() -> i32 {
    let mut day = 0u32;
    // As a number, in the space of two letters.
    let text = unsafe { std::slice::from_raw_parts_mut(&mut day as *mut u32 as *mut u16, 2) };
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK | LOCALE_RETURN_NUMBER, Some(text)) };
    if n == 0 { 1 } else { (day as i32 + 1) % 7 }
}

impl Calendar {
    pub fn new() -> Self {
        Self { open: false, seen: Spring::new(0.0), month: (2000, 1), today: (2000, 1, 1), slide: Spring::new(0.0), first: 1 }
    }

    pub fn show(&mut self) {
        let t = unsafe { GetLocalTime() };
        self.today = (t.wYear as i32, t.wMonth as i32, t.wDay as i32);
        (self.month, self.first) = ((self.today.0, self.today.1), first_day());
        (self.open, self.seen.to, self.slide) = (true, 1.0, Spring::new(0.0));
    }

    pub fn close(&mut self) {
        (self.open, self.seen.to) = (false, 0.0);
    }

    pub fn springs(&mut self) -> [&mut Spring; 2] {
        [&mut self.seen, &mut self.slide]
    }

    /// Go on by some months.
    pub fn turn(&mut self, by: i32) {
        let to = later(self.month, by);
        if (1900..2200).contains(&to.0) {
            self.month = to;
            self.slide.at = (self.slide.at + by as f32).clamp(-1.0, 1.0);
        }
    }

    pub fn press(&mut self, p: Part) {
        match p {
            Part::Back => self.turn(-1),
            Part::On => self.turn(1),
            Part::Title => {
                let by = (self.today.0 - self.month.0) * 12 + self.today.1 - self.month.1;
                self.turn(by);
            }
            Part::Free => {}
        }
    }

    fn part(p: Part, at: D2D_RECT_F) -> D2D_RECT_F {
        let y = at.top + 18.0;
        match p {
            Part::Back => rect(at.right - EDGE - 72.0, y, 36.0, 36.0),
            Part::On => rect(at.right - EDGE - 36.0, y, 36.0, 36.0),
            Part::Title => rect(at.left + EDGE - 2.0, y - 4.0, 190.0, 44.0),
            Part::Free => at,
        }
    }

    /// What is at a point, when all of it is at `at`.
    pub fn at(at: D2D_RECT_F, x: f32, y: f32) -> Part {
        [Part::Back, Part::On, Part::Title].into_iter().find(|p| inside(Self::part(*p, at), x, y)).unwrap_or(Part::Free)
    }

    pub fn draw(&self, c: &Canvas, at: D2D_RECT_F, over: Option<Part>, accent: D2D1_COLOR_F, sheet: D2D1_COLOR_F) -> Result<()> {
        if self.seen.at < 0.01 {
            return Ok(());
        }
        c.veil((self.seen.at * 1.8).min(1.0), (1.0 - self.seen.at) * 14.0, || {
            c.pill(at, 18.0, sheet)?;
            c.outline(at, 18.0, 1.0, faded(WHITE, 0.1))?;
            if let Some(p) = over.filter(|p| *p != Part::Free) {
                c.pill(Self::part(p, at), 10.0, faded(WHITE, 0.08))?;
            }
            let (year, month, day) = self.today;
            let title = rect(at.left + EDGE + 6.0, at.top + 14.0, 190.0, 26.0);
            c.line(&format!("{} {}", MONTHS[self.month.1 as usize - 1], self.month.0), 17.0, 600, Align::Left, title, WHITE)?;
            let now = format!("{}, {day} {}", DAYS[((starts(year, month) + day - 1) % 7) as usize], MONTHS[month as usize - 1]);
            c.line(&now, 12.0, 400, Align::Left, rect(title.left, at.top + 38.0, 190.0, 18.0), faded(WHITE, 0.6))?;
            c.glyph('\u{E76B}', 11.0, Self::part(Part::Back, at), faded(WHITE, 0.85))?;
            c.glyph('\u{E76C}', 11.0, Self::part(Part::On, at), faded(WHITE, 0.85))?;
            for i in 0..7 {
                let name = &DAYS[((i + self.first) % 7) as usize][..2];
                c.line(name, 11.5, 400, Align::Center, rect(at.left + EDGE + i as f32 * CELL, at.top + NAMES, CELL, 18.0), faded(WHITE, 0.5))?;
            }
            self.month(c, at, accent)
        })
    }

    /// The days, on their way in from the side they come from.
    fn month(&self, c: &Canvas, at: D2D_RECT_F, accent: D2D1_COLOR_F) -> Result<()> {
        let (year, month) = self.month;
        let lead = (starts(year, month) - self.first).rem_euclid(7);
        let before = later(self.month, -1);
        let (long, last) = (days(year, month), days(before.0, before.1));
        let away = self.slide.at.clamp(-1.0, 1.0);
        for i in 0..42 {
            let d = i - lead + 1;
            let (text, own) = if d < 1 { (last + d, false) } else if d > long { (d - long, false) } else { (d, true) };
            let x = at.left + EDGE + (i % 7) as f32 * CELL + away * 24.0;
            let y = at.top + WEEKS + (i / 7) as f32 * CELL;
            let clear = 1.0 - away.abs() * 0.8;
            let r = rect(x, y, CELL, CELL);
            let today = own && (year, month, d) == self.today;
            if today {
                c.pill(rect(x + 2.0, y + 2.0, CELL - 4.0, CELL - 4.0), 18.0, faded(accent, clear))?;
            }
            // Dark on a light accent, white on a dark one.
            let light = accent.r * 0.3 + accent.g * 0.59 + accent.b * 0.11 > 0.55;
            let ink = match (today, own) {
                (true, _) if light => D2D1_COLOR_F { r: 0.06, g: 0.06, b: 0.07, a: clear },
                (true, _) => faded(WHITE, clear),
                (_, true) => faded(WHITE, 0.92 * clear),
                _ => faded(WHITE, 0.28 * clear),
            };
            c.line(&text.to_string(), 13.0, if today { 600 } else { 400 }, Align::Center, r, ink)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_days() {
        // Tuesday, Friday and Saturday.
        assert_eq!((starts(2026, 12), starts(2027, 1), starts(2000, 1)), (2, 5, 6));
        assert_eq!((days(2024, 2), days(2100, 2), days(2000, 2), days(2026, 9)), (29, 28, 29, 30));
        assert_eq!((later((2026, 12), 1), later((2026, 1), -1), later((2026, 5), -17)), ((2027, 1), (2025, 12), (2024, 12)));
        assert!((0..7).contains(&first_day()));
    }

    #[test]
    fn leads_back_to_today() {
        let mut c = Calendar::new();
        c.show();
        let now = c.month;
        c.press(Part::On);
        c.turn(3);
        assert_eq!(c.month, later(now, 4));
        c.press(Part::Title);
        assert_eq!(c.month, now);
        assert_eq!(Calendar::at(rect(0.0, 0.0, WIDE, TALL), WIDE - EDGE - 10.0, 30.0), Part::On);
    }
}
