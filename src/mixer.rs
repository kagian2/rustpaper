//! How loud each program is, in a small panel above the sound sign of the
//! dock: one line for the speakers, and one for every program with sound.

use anyhow::Result;
use windows::Win32::Graphics::Direct2D::Common::*;

use crate::{
    island::Spring,
    paint::{Align, Canvas, WHITE, faded, rect},
    popup::inside,
    status::Voice,
};

pub const WIDE: f32 = 320.0;
const ROW: f32 = 46.0;
const EDGE: f32 = 12.0;
const HEAD: f32 = 40.0;
/// More would not fit above the dock.
const MOST: usize = 7;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    /// Quiet or not.
    Sign(usize),
    Line(usize),
    /// To Windows' settings for sound.
    Settings,
    Free,
}

pub struct Mixer {
    pub open: bool,
    pub seen: Spring,
    /// The speakers come first.
    pub voices: Vec<Voice>,
}

impl Mixer {
    pub fn new() -> Self {
        Self { open: false, seen: Spring::new(0.0), voices: Vec::new() }
    }

    pub fn show(&mut self) {
        (self.open, self.seen.to) = (true, 1.0);
    }

    pub fn close(&mut self) {
        (self.open, self.seen.to) = (false, 0.0);
    }

    pub fn tall(&self) -> f32 {
        HEAD + self.voices.len().clamp(1, MOST) as f32 * ROW + EDGE
    }

    /// Take what there is now, except what the hand is on. True if new.
    pub fn take(&mut self, mut voices: Vec<Voice>, held: Option<usize>) -> bool {
        voices.truncate(MOST);
        if let Some(v) = held.and_then(|i| self.voices.get(i))
            && let Some(n) = voices.iter_mut().find(|n| n.file == v.file)
        {
            n.volume = v.volume;
        }
        let new = voices != self.voices;
        // Its place must not change under the hand.
        if held.is_none() || voices.len() == self.voices.len() {
            self.voices = voices;
        }
        new
    }

    fn row(at: D2D_RECT_F, i: usize) -> D2D_RECT_F {
        rect(at.left + EDGE, at.top + HEAD + i as f32 * ROW, WIDE - 2.0 * EDGE, ROW)
    }

    fn line(at: D2D_RECT_F, i: usize) -> D2D_RECT_F {
        let r = Self::row(at, i);
        rect(r.left + 46.0, r.top + 25.0, r.right - r.left - 46.0 - 6.0, 6.0)
    }

    fn settings(at: D2D_RECT_F) -> D2D_RECT_F {
        rect(at.right - EDGE - 28.0, at.top + 8.0, 28.0, 28.0)
    }

    pub fn at(&self, at: D2D_RECT_F, x: f32, y: f32) -> Part {
        if inside(Self::settings(at), x, y) {
            return Part::Settings;
        }
        let row = (0..self.voices.len()).find(|i| inside(Self::row(at, *i), x, y));
        match row {
            Some(i) if x < Self::line(at, i).left - 6.0 => Part::Sign(i),
            Some(i) => Part::Line(i),
            None => Part::Free,
        }
    }

    /// How loud it is with the hand at `x`, in percent.
    pub fn loud_at(at: D2D_RECT_F, i: usize, x: f32) -> u32 {
        let l = Self::line(at, i);
        (((x - l.left) / (l.right - l.left)).clamp(0.0, 1.0) * 100.0).round() as u32
    }

    /// `icon` draws the one of a program, if it has it.
    pub fn draw(
        &self, c: &Canvas, at: D2D_RECT_F, over: Option<Part>, held: Option<usize>, accent: D2D1_COLOR_F, sheet: D2D1_COLOR_F,
        icon: impl Fn(&str, D2D_RECT_F) -> bool,
    ) -> Result<()> {
        if self.seen.at < 0.01 {
            return Ok(());
        }
        c.veil((self.seen.at * 1.8).min(1.0), (1.0 - self.seen.at) * 14.0, || {
            c.pill(at, 18.0, sheet)?;
            c.outline(at, 18.0, 1.0, faded(WHITE, 0.1))?;
            c.line("Sound", 14.0, 600, Align::Left, rect(at.left + EDGE + 8.0, at.top + 10.0, 160.0, 24.0), WHITE)?;
            let gear = Self::settings(at);
            if over == Some(Part::Settings) {
                c.pill(gear, 8.0, faded(WHITE, 0.09))?;
            }
            c.glyph('\u{E713}', 13.0, gear, faded(WHITE, 0.75))?;
            for (i, v) in self.voices.iter().enumerate() {
                let r = Self::row(at, i);
                let sign = rect(r.left + 4.0, r.top + 6.0, 34.0, 34.0);
                if over == Some(Part::Sign(i)) {
                    c.pill(sign, 9.0, faded(WHITE, 0.09))?;
                }
                let quiet = v.quiet || v.volume == 0;
                let small = rect(sign.left + 6.0, sign.top + 6.0, 22.0, 22.0);
                let drawn = !v.file.is_empty() && !quiet && icon(&v.icon, small);
                if !drawn {
                    c.glyph(if quiet { '\u{E74F}' } else { '\u{E767}' }, 15.0, sign, faded(WHITE, if quiet { 0.5 } else { 0.9 }))?;
                }
                let l = Self::line(at, i);
                let ink = faded(WHITE, if quiet { 0.5 } else { 0.92 });
                c.line(&v.name, 12.5, 400, Align::Left, rect(l.left, r.top + 3.0, l.right - l.left - 44.0, 18.0), ink)?;
                let text = if v.quiet { "Off".to_string() } else { v.volume.to_string() };
                c.line(&text, 12.0, 400, Align::Right, rect(l.right - 40.0, r.top + 3.0, 40.0, 18.0), faded(WHITE, 0.6))?;
                c.pill(l, 3.0, faded(WHITE, 0.14))?;
                let to = l.left + (l.right - l.left) * v.volume as f32 / 100.0;
                if to > l.left + 1.0 {
                    let color = if quiet { faded(WHITE, 0.3) } else if i == 0 { faded(WHITE, 0.9) } else { accent };
                    c.pill(D2D_RECT_F { right: to.max(l.left + 6.0), ..l }, 3.0, color)?;
                }
                // The handle shows where the hand is near it.
                if held == Some(i) || held.is_none() && over == Some(Part::Line(i)) {
                    c.pill(rect(to - 7.0, l.top - 4.0, 14.0, 14.0), 7.0, WHITE)?;
                }
            }
            if self.voices.is_empty() {
                c.line("No sound device", 12.5, 400, Align::Center, Self::row(at, 0), faded(WHITE, 0.55))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(file: &str, volume: u32) -> Voice {
        Voice { name: file.into(), file: file.into(), icon: String::new(), volume, quiet: false }
    }

    #[test]
    fn the_hand_sets_the_volume() {
        let at = rect(100.0, 100.0, WIDE, 200.0);
        let mut m = Mixer { voices: vec![voice("", 50), voice("a", 30)], ..Mixer::new() };
        let l = Mixer::line(at, 1);
        assert_eq!(m.at(at, l.left + 5.0, l.top), Part::Line(1));
        assert_eq!(m.at(at, l.left - 20.0, l.top), Part::Sign(1));
        assert_eq!(Mixer::loud_at(at, 1, (l.left + l.right) / 2.0), 50);
        assert_eq!((Mixer::loud_at(at, 1, 0.0), Mixer::loud_at(at, 1, 999.0)), (0, 100));
        // News that is late does not pull the line out of the hand.
        m.voices[1].volume = 80;
        m.take(vec![voice("", 50), voice("a", 31)], Some(1));
        assert_eq!(m.voices[1].volume, 80);
        m.take(vec![voice("", 50)], None);
        assert_eq!(m.voices.len(), 1);
    }
}
