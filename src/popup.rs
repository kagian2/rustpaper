//! A small menu, as the Start menu and the dock draw it inside their window.

use anyhow::Result;
use windows::Win32::Graphics::Direct2D::Common::*;

use crate::{
    island::Spring,
    paint::{Align, Canvas, WHITE, faded, rect},
};

const ROW: f32 = 36.0;
const EDGE: f32 = 6.0;
/// The line that says what a menu belongs to.
pub const HEAD: f32 = 42.0;
const INK: D2D1_COLOR_F = D2D1_COLOR_F { r: 0.135, g: 0.135, b: 0.145, a: 1.0 };

pub struct Row<T> {
    pub what: T,
    pub icon: char,
    pub text: String,
}

pub fn row<T>(what: T, icon: char, text: &str) -> Row<T> {
    Row { what, icon, text: text.into() }
}

pub struct Popup<T> {
    pub rows: Vec<Row<T>>,
    /// Name and id of the program it is about.
    pub head: Option<(String, String)>,
    pub place: D2D_RECT_F,
    /// Closed, it is still seen fading.
    pub open: bool,
    pub seen: Spring,
}

pub fn inside(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}

pub fn tall(rows: usize) -> f32 {
    rows as f32 * ROW + 2.0 * EDGE
}

impl<T> Popup<T> {
    pub fn none() -> Self {
        Self { rows: Vec::new(), head: None, place: rect(0.0, 0.0, 0.0, 0.0), open: false, seen: Spring::new(0.0) }
    }

    /// Its corner at `x` and `y`, but all of it within `room`.
    pub fn show(&mut self, head: Option<(String, String)>, rows: Vec<Row<T>>, wide: f32, (x, y): (f32, f32), room: D2D_RECT_F) {
        let h = tall(rows.len()) + if head.is_some() { HEAD } else { 0.0 };
        self.head = head;
        let x = x.min(room.right - wide).max(room.left);
        let y = y.min(room.bottom - h).max(room.top);
        (self.rows, self.place, self.open) = (rows, rect(x, y, wide, h), true);
        self.seen = Spring { to: 1.0, ..Spring::new(0.0) };
    }

    pub fn close(&mut self) {
        (self.open, self.seen.to) = (false, 0.0);
    }

    pub fn row(&self, i: usize) -> D2D_RECT_F {
        let p = self.place;
        let head = if self.head.is_some() { HEAD } else { 0.0 };
        rect(p.left + EDGE, p.top + EDGE + head + i as f32 * ROW, p.right - p.left - 2.0 * EDGE, ROW)
    }

    pub fn at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.rows.len()).find(|i| self.open && inside(self.row(*i), x, y))
    }

    /// `icon` draws that of a program.
    pub fn draw(&self, c: &Canvas, chosen: Option<usize>, pressed: bool, icon: impl FnOnce(&str, D2D_RECT_F) -> Result<()>) -> Result<()> {
        if self.seen.at < 0.01 {
            return Ok(());
        }
        c.veil((self.seen.at * 1.8).min(1.0), (1.0 - self.seen.at) * 6.0, || {
            c.pill(self.place, 12.0, INK)?;
            c.outline(self.place, 12.0, 1.0, faded(WHITE, 0.1))?;
            if let Some((name, id)) = &self.head {
                let p = self.place;
                icon(id, rect(p.left + EDGE + 9.0, p.top + EDGE + 8.0, 22.0, 22.0))?;
                c.line(name, 13.0, 600, Align::Left, rect(p.left + EDGE + 40.0, p.top + EDGE, p.right - p.left - 58.0, 38.0), faded(WHITE, 0.96))?;
                c.pill(rect(p.left + EDGE + 4.0, p.top + EDGE + 38.0, p.right - p.left - 20.0, 1.0), 0.0, faded(WHITE, 0.08))?;
            }
            for (i, row) in self.rows.iter().enumerate() {
                let r = self.row(i);
                let on = chosen == Some(i);
                if on {
                    c.pill(r, 8.0, faded(WHITE, if pressed { 0.13 } else { 0.08 }))?;
                }
                let ink = faded(WHITE, if on { 1.0 } else { 0.84 });
                c.glyph(row.icon, 14.0, rect(r.left + 10.0, r.top, 20.0, ROW), ink)?;
                c.line(&row.text, 13.0, 400, Align::Left, rect(r.left + 40.0, r.top, r.right - r.left - 46.0, ROW), ink)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_in_its_window_and_closes() {
        let mut p = Popup::none();
        p.show(Some(("App".into(), "id".into())), vec![row(1, 'a', "a"), row(2, 'b', "b")], 200.0, (590.0, 440.0), rect(8.0, 8.0, 600.0, 436.0));
        assert_eq!((p.place.right, p.place.bottom), (608.0, 444.0));
        assert_eq!(p.at(p.place.left + 20.0, p.place.top + 20.0), None);
        let r = p.row(1);
        assert_eq!(p.at(r.left + 1.0, r.top + 1.0), Some(1));
        p.close();
        assert_eq!(p.at(r.left + 1.0, r.top + 1.0), None);
    }
}
