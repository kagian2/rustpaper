//! All windows of a program, live and side by side above its icon in the dock.

use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::{
    Foundation::HWND,
    Graphics::{Direct2D::Common::*, DirectComposition::*},
};
use windows_core::Interface;
use windows_numerics::Matrix3x2;

use crate::{
    glass::{self, Dwm, Picture},
    island::Spring,
    paint::{Align, Canvas, Layer, WHITE, faded, rect},
    popup::inside,
    switcher,
};

/// How tall the pictures are at most, and the line with the name above them.
const HIGH: f32 = 124.0;
const NAME: f32 = 30.0;
const PAD: f32 = 8.0;
const EDGE: f32 = 6.0;

/// The mouse rests on a picture for this long before its window shows itself.
const LOOK: Duration = Duration::from_millis(220);

struct Card {
    window: isize,
    title: String,
    at: D2D_RECT_F,
    /// The visual that holds the picture, what is on it, and where its corner
    /// is in pixels.
    live: Option<(IDCompositionVisual2, Vec<Picture>, (f32, f32))>,
}

pub struct Peek {
    pub open: bool,
    pub seen: Spring,
    /// The program it is about.
    pub of: String,
    pub place: D2D_RECT_F,
    cards: Vec<Card>,
    /// The window under the mouse and since when, and the one shown in full.
    on: Option<(isize, Instant)>,
    full: isize,
}

/// How wide each card is for pictures of these shapes (width by height), and
/// how tall the pictures, so that all of them fit into `room`.
fn sizes(shapes: &[f32], room: f32) -> (Vec<f32>, f32) {
    let mut tall = HIGH;
    loop {
        let wide: Vec<f32> = shapes.iter().map(|s| (tall * s).clamp(tall * 0.8, tall * 1.9) + 2.0 * PAD).collect();
        if wide.iter().sum::<f32>() + 2.0 * EDGE <= room || tall < 40.0 {
            return (wide, tall);
        }
        tall *= 0.92;
    }
}

impl Peek {
    pub fn new() -> Self {
        Self { open: false, seen: Spring::new(0.0), of: String::new(), place: rect(0.0, 0.0, 0.0, 0.0), cards: Vec::new(), on: None, full: 0 }
    }

    pub fn close(&mut self) {
        (self.open, self.seen.to) = (false, 0.0);
    }

    /// Show the window under the mouse where it is, and the others as glass,
    /// as Windows' taskbar does. `above` stays in sight.
    pub fn look(&mut self, over: Option<usize>, above: HWND) {
        let window = over.filter(|_| self.open).and_then(|i| self.window(i));
        self.on = window.map(|w| self.on.filter(|o| o.0 == w).unwrap_or((w, Instant::now())));
        // From one to the next at once.
        let due = self.on.filter(|o| self.full != 0 || o.1.elapsed() >= LOOK).map_or(0, |o| o.0);
        if due != self.full {
            let old = std::mem::replace(&mut self.full, due);
            if due != 0 {
                glass::reveal(HWND(due as _), above, true);
            } else {
                glass::reveal(HWND(old as _), above, false);
            }
        }
    }

    /// Whether these are the windows it shows.
    pub fn shows(&self, of: &str, windows: &[isize]) -> bool {
        self.open && self.of == of && self.cards.len() == windows.len() && self.cards.iter().all(|c| windows.contains(&c.window))
    }

    pub fn window(&self, i: usize) -> Option<isize> {
        self.cards.get(i).map(|c| c.window)
    }

    /// Show windows of a program, with the middle at `x` and the lower edge at
    /// `bottom`, on a screen this `wide`.
    pub fn show(&mut self, of: &str, windows: &[isize], (x, bottom): (f32, f32), wide: f32, on: HWND, layer: &Layer) -> Result<()> {
        self.clear();
        // In the order they were opened, or they would swap places at each click.
        let mut windows = windows.to_vec();
        windows.sort();
        let views: Vec<_> = windows.iter().map(|w| switcher::view(on, HWND(*w as _))).collect();
        let shapes: Vec<f32> = views.iter().map(|v| v.map_or(1.5, |r| (r.right - r.left) as f32 / (r.bottom - r.top).max(1) as f32)).collect();
        let (sizes, tall) = sizes(&shapes, wide - 16.0);
        let all = sizes.iter().sum::<f32>() + 2.0 * EDGE;
        let high = tall + NAME + 2.0 * EDGE + PAD;
        self.place = rect((x - all / 2.0).clamp(8.0, (wide - all - 8.0).max(8.0)), bottom - high, all, high);
        let (k, dev) = (layer.canvas.scale, &layer.dev);
        let make3: IDCompositionDevice3 = dev.cast()?;
        let dwm = Dwm::get()?;
        let mut left = self.place.left + EDGE;
        for ((window, view), w) in windows.into_iter().zip(views).zip(sizes) {
            let at = rect(left, self.place.top + EDGE, w, high - 2.0 * EDGE);
            left += w;
            let live = view.and_then(|from| {
                let (fw, fh) = ((from.right - from.left) as f32, (from.bottom - from.top) as f32);
                let (bw, bh) = ((w - 2.0 * PAD) * k, tall * k);
                let k2 = (bw / fw).min(bh / fh);
                // Sharp only in the size it is seen at, and on whole pixels.
                let (pw, ph) = ((fw * k2).round(), (fh * k2).round());
                let (p, small) = dwm.small(on, HWND(window as _), from, (pw as i32, ph as i32), dev).ok()?;
                let corner = (((at.left + PAD) * k + (bw - pw) / 2.0).round(), ((at.top + NAME) * k + (bh - ph) / 2.0).round());
                unsafe {
                    let holder = dev.CreateVisual().ok()?;
                    let clip = make3.CreateRectangleClip().ok()?;
                    switcher::round(&clip, pw, ph, 6.0 * k).ok()?;
                    holder.SetClip(&clip).ok()?;
                    holder.AddVisual(&small, true, None).ok()?;
                    layer.root.AddVisual(&holder, true, &layer.back).ok()?;
                    Some((holder, p, corner))
                }
            });
            self.cards.push(Card { window, title: switcher::title(HWND(window as _)), at, live });
        }
        self.of = of.into();
        (self.open, self.seen.to) = (true, 1.0);
        self.pose(layer)
    }

    /// Take the pictures away; they cost something for as long as they exist.
    pub fn clear(&mut self) {
        for c in self.cards.drain(..) {
            if let Some((holder, ..)) = &c.live {
                let _ = unsafe { holder.RemoveAllVisuals() };
            }
        }
    }

    pub fn is_clear(&self) -> bool {
        self.cards.is_empty()
    }

    fn down(&self) -> f32 {
        (1.0 - self.seen.at) * 8.0
    }

    /// The pictures go where the drawing is.
    pub fn pose(&self, layer: &Layer) -> Result<()> {
        let down = self.down() * layer.canvas.scale;
        for (holder, _, (x, y)) in self.cards.iter().filter_map(|c| c.live.as_ref()) {
            unsafe {
                holder.SetTransform2(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: *x, M32: y + down })?;
                holder.cast::<IDCompositionVisual3>()?.SetOpacity2((self.seen.at * 1.8).clamp(0.0, 1.0))?;
            }
        }
        Ok(unsafe { layer.dev.Commit()? })
    }

    fn cross(at: D2D_RECT_F) -> D2D_RECT_F {
        rect(at.right - 28.0, at.top + 3.0, 24.0, 24.0)
    }

    /// Which window is there, and whether it is the cross that closes it.
    pub fn at(&self, x: f32, y: f32) -> Option<(usize, bool)> {
        let i = self.cards.iter().position(|c| inside(c.at, x, y)).filter(|_| self.open)?;
        Some((i, inside(Self::cross(self.cards[i].at), x, y)))
    }

    pub fn draw(&self, c: &Canvas, over: Option<(usize, bool)>, front: isize, sheet: D2D1_COLOR_F) -> Result<()> {
        if self.seen.at < 0.01 || self.cards.is_empty() {
            return Ok(());
        }
        c.veil((self.seen.at * 1.8).min(1.0), self.down(), || {
            c.pill(self.place, 14.0, sheet)?;
            c.outline(self.place, 14.0, 1.0, faded(WHITE, 0.11))?;
            for (i, card) in self.cards.iter().enumerate() {
                let on = over.filter(|o| o.0 == i);
                if on.is_some() || card.window == front {
                    c.pill(card.at, 10.0, faded(WHITE, if on.is_some() { 0.11 } else { 0.05 }))?;
                }
                let room = card.at.right - card.at.left - 2.0 * PAD - if on.is_some() { 24.0 } else { 0.0 };
                c.line(&card.title, 12.0, 400, Align::Left, rect(card.at.left + PAD + 1.0, card.at.top, room, NAME), faded(WHITE, 0.92))?;
                if let Some((_, cross)) = on {
                    let r = Self::cross(card.at);
                    if cross {
                        c.pill(r, 7.0, D2D1_COLOR_F { r: 0.77, g: 0.17, b: 0.11, a: 1.0 })?;
                    }
                    c.glyph('\u{E8BB}', 8.5, r, faded(WHITE, 0.9))?;
                }
                if card.live.is_none() {
                    let r = rect(card.at.left + PAD, card.at.top + NAME, card.at.right - card.at.left - 2.0 * PAD, card.at.bottom - card.at.top - NAME - PAD);
                    c.pill(r, 6.0, faded(WHITE, 0.05))?;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_windows_get_smaller() {
        let (two, tall) = sizes(&[16.0 / 9.0; 2], 1900.0);
        assert_eq!((two.len(), tall), (2, HIGH));
        let (many, tall) = sizes(&[16.0 / 9.0; 14], 1900.0);
        assert!(tall < HIGH && many.iter().sum::<f32>() <= 1900.0);
        // Neither thin nor endless.
        let (odd, _) = sizes(&[0.1, 9.0], 1900.0);
        assert!(odd[0] > 90.0 && odd[1] < 260.0);
    }
}
