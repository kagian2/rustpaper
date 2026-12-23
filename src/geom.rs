//! Screen rectangles and the "how much of this monitor can you see" maths.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { l, t, r, b }
    }
    pub fn w(self) -> i32 {
        self.r - self.l
    }
    pub fn h(self) -> i32 {
        self.b - self.t
    }
    pub fn area(self) -> i64 {
        self.w().max(0) as i64 * self.h().max(0) as i64
    }
    pub fn contains(self, o: Rect) -> bool {
        self.l <= o.l && self.t <= o.t && self.r >= o.r && self.b >= o.b
    }
    pub fn union(self, o: Rect) -> Rect {
        Rect::new(self.l.min(o.l), self.t.min(o.t), self.r.max(o.r), self.b.max(o.b))
    }
    pub fn intersect(self, o: Rect) -> Option<Rect> {
        let r = Rect::new(self.l.max(o.l), self.t.max(o.t), self.r.min(o.r), self.b.min(o.b));
        (r.l < r.r && r.t < r.b).then_some(r)
    }
    /// Push the parts of `self` not covered by `o` (at most four pieces).
    fn subtract(self, o: Rect, out: &mut Vec<Rect>) {
        let Some(i) = self.intersect(o) else {
            out.push(self);
            return;
        };
        for piece in [
            Rect::new(self.l, self.t, self.r, i.t),
            Rect::new(self.l, i.b, self.r, self.b),
            Rect::new(self.l, i.t, i.l, i.b),
            Rect::new(i.r, i.t, self.r, i.b),
        ] {
            if piece.area() > 0 {
                out.push(piece);
            }
        }
    }
}

/// Fraction (0..=1) of `area` left uncovered by all `covers` together.
pub fn visible_fraction(area: Rect, covers: &[Rect]) -> f64 {
    let mut left = vec![area];
    let mut next = Vec::new();
    for &c in covers {
        for r in left.drain(..) {
            r.subtract(c, &mut next);
        }
        std::mem::swap(&mut left, &mut next);
        if left.is_empty() {
            return 0.0;
        }
    }
    left.iter().map(|r| r.area()).sum::<i64>() as f64 / area.area().max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    const MON: Rect = Rect { l: 1920, t: 0, r: 3840, b: 1080 };

    #[test]
    fn uncovered_is_fully_visible() {
        assert_eq!(visible_fraction(MON, &[]), 1.0);
        assert_eq!(visible_fraction(MON, &[Rect::new(0, 0, 1920, 1080)]), 1.0);
    }

    #[test]
    fn maximized_window_plus_taskbar_hides_everything() {
        let covers = [Rect::new(1912, -8, 3848, 1040), Rect::new(1920, 1032, 3840, 1080)];
        assert_eq!(visible_fraction(MON, &covers), 0.0);
    }

    #[test]
    fn snapped_halves_hide_everything_but_one_half_does_not() {
        let left = Rect::new(1920, 0, 2880, 1080);
        let right = Rect::new(2880, 0, 3840, 1080);
        assert_eq!(visible_fraction(MON, &[left]), 0.5);
        assert_eq!(visible_fraction(MON, &[left, right]), 0.0);
    }

    #[test]
    fn overlapping_windows_are_not_counted_twice() {
        let a = Rect::new(1920, 0, 2880, 1080);
        assert_eq!(visible_fraction(MON, &[a, a, a]), 0.5);
        let hole = Rect::new(2400, 270, 3360, 810); // a quarter, centred
        assert_eq!(visible_fraction(MON, &[hole]), 0.75);
    }
}
