//! The color that stands for a picture.

use std::path::Path;

pub type Rgb = [u8; 3];

fn light(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// The liveliest color in a picture, light enough to stand out on dark.
/// The settings page does the same for its own accent.
pub fn accent(px: impl Iterator<Item = Rgb>) -> Rgb {
    let mut bins = [[0f32; 4]; 24];
    for p in px {
        let [r, g, b] = p.map(|v| v as f32);
        let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
        let d = hi - lo;
        if d < 24.0 {
            continue;
        }
        let hue = if hi == r { (g - b) / d } else if hi == g { 2.0 + (b - r) / d } else { 4.0 + (r - g) / d };
        let w = d * d / 255.0 * (hi / 255.0);
        let bin = &mut bins[(hue * 4.0 + 24.0) as usize % 24];
        for (s, v) in bin.iter_mut().zip([r * w, g * w, b * w, w]) {
            *s += v;
        }
    }
    let best = bins.into_iter().max_by(|a, b| a[3].total_cmp(&b[3])).unwrap_or_default();
    if best[3] < 60.0 {
        return [200, 200, 205];
    }
    let mut c = [best[0], best[1], best[2]].map(|v| v / best[3]);
    for _ in 0..20 {
        if light(c) >= 135.0 {
            break;
        }
        c = c.map(|v| v + (255.0 - v) * 0.08 + v * 0.04);
    }
    c.map(|v| v.clamp(0.0, 255.0) as u8)
}

pub fn of_file(path: &Path) -> Option<Rgb> {
    let i = image::open(path).ok()?.thumbnail_exact(48, 27).into_rgb8();
    Some(accent(i.pixels().map(|p| p.0)))
}

/// `#rrggbb`.
pub fn parse(text: &str) -> Option<Rgb> {
    let n = u32::from_str_radix(text.strip_prefix('#').filter(|t| t.len() == 6 && t.bytes().all(|b| b.is_ascii_hexdigit()))?, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// The way Windows writes colors, blue first.
pub fn bgr([r, g, b]: Rgb) -> u32 {
    (b as u32) << 16 | (g as u32) << 8 | r as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_lively_color() {
        let grey = std::iter::repeat_n([90, 90, 92], 900);
        let [r, g, b] = accent(grey.clone().chain(std::iter::repeat_n([20, 40, 200], 60)));
        assert!(b > r && b > g && light([r as f32, g as f32, b as f32]) >= 130.0);
        assert_eq!(accent(grey), [200, 200, 205]);
        assert_eq!((parse("#ff8000"), parse("#ff80"), parse("auto")), (Some([255, 128, 0]), None, None));
        assert_eq!((parse("#+f8000"), parse("#\u{e9}\u{e9}\u{e9}")), (None, None));
        assert_eq!(bgr([1, 2, 3]), 0x030201);
    }
}
