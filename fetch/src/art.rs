//! Pictures of small colored squares. Two of them, one above the other, are
//! one letter: the upper half block in the color of the first on the second.

use crate::Rgb;

pub type Picture = Vec<Vec<Option<Rgb>>>;

const HEART: (&[&str], &[(char, u32)]) = (
    &[
        "...kkk....kkk...",
        "..krrrk..krrrk..",
        ".krwwrrkkrrrrrk.",
        ".krwrrrrrrrrrrk.",
        ".krrrrrrrrrrrdk.",
        ".krrrrrrrrrrrdk.",
        "..krrrrrrrrrdk..",
        "...krrrrrrrdk...",
        "....krrrrrdk....",
        ".....krrrdk.....",
        "......krdk......",
        ".......kk.......",
    ],
    &[('k', 0x4a0d1a), ('r', 0xff3355), ('d', 0xc21d42), ('w', 0xffd9e0)],
);

const SKULL: (&[&str], &[(char, u32)]) = (
    &[
        "....wwwwwwww....",
        "..wwwwwwwwwwww..",
        ".wwwwwwwwwwwwws.",
        ".wwwwwwwwwwwwws.",
        ".wwkkkwwwwkkkws.",
        ".wkkkkkwwkkkkks.",
        ".wkkrkkwwkkrkks.",
        ".wwkkkwkkwkkkws.",
        ".swwwwwkkwwwwss.",
        "..sswwwwwwwwss..",
        "....wwwwwwww....",
        "....wkwkkwkw....",
        "....wkwkkwkw....",
        "....ssssssss....",
    ],
    &[('w', 0xece7da), ('s', 0xa59d8c), ('k', 0x1a1216), ('r', 0xff2d3d)],
);

const ALIEN: (&[&str], &[(char, u32)]) = (
    &[
        "..g..........g..",
        "...g........g...",
        "..gggggggggggg..",
        ".gggggggggggggg.",
        ".ggkkggggggkkgg.",
        ".ggkwggggggkwgg.",
        "gggggggggggggggg",
        "dd.gggggggggg.dd",
        "dd.dd.d..d.dd.dd",
        "...dd......dd...",
        "..dd........dd..",
    ],
    &[('g', 0x5dff8f), ('d', 0x27b35c), ('k', 0x0c2416), ('w', 0xffffff)],
);

const CAT: (&[&str], &[(char, u32)]) = (
    &[
        "..oo........oo..",
        "..opo......opo..",
        "..oppooooooppo..",
        "..oooodoodoooo..",
        ".oooooodoooooo..",
        ".oeekooooookeeo.",
        ".oeekooooookeeo.",
        ".oooooccccooooo.",
        "w.oooccppccooo.w",
        ".wooocckkccooow.",
        "..ooooccccoooo..",
        "...oooooooooo...",
    ],
    &[('o', 0xf59a3c), ('d', 0xb8611c), ('p', 0xff9db0), ('e', 0x7ee06a), ('k', 0x24170f), ('c', 0xffe9cf), ('w', 0xd8d2c8)],
);

const CRAB: (&[&str], &[(char, u32)]) = (
    &[
        "rr............rr",
        "rrr..........rrr",
        "r.rr........rr.r",
        "rrrr........rrrr",
        ".rr...w..w...rr.",
        ".rr..wk..kw..rr.",
        "..rrrrrrrrrrrr..",
        ".rlllrrrrrrrrrr.",
        "rrllrrrrrrrrrrrr",
        "rrrrrkrrrrkrrrrr",
        "drrrrrkkkkrrrrrd",
        ".dddddddddddddd.",
        "..d.dd....dd.d..",
        ".d.d........d.d.",
    ],
    &[('r', 0xf74c00), ('l', 0xff9a5c), ('d', 0xb13500), ('k', 0x241008), ('w', 0xffffff)],
);

fn rgb(c: u32) -> Rgb {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

fn mix(a: u32, b: u32, t: f32) -> Rgb {
    let (a, b, t) = (rgb(a), rgb(b), t.clamp(0.0, 1.0));
    [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t) as u8)
}

/// Always the same for the same number, 0 to 1.
fn dice(n: u32) -> f32 {
    let x = (n.wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995).wrapping_mul(0x85eb_ca6b);
    ((x ^ x >> 15) & 0xffff) as f32 / 65535.0
}

/// Twice as large as it is written.
fn drawn((rows, colors): (&[&str], &[(char, u32)])) -> Picture {
    let one = |c: char| colors.iter().find(|k| k.0 == c).map(|k| rgb(k.1));
    rows.iter().flat_map(|r| { let row: Vec<_> = r.chars().flat_map(|c| [one(c); 2]).collect(); [row.clone(), row] }).collect()
}

/// A picture of this size, every square by itself.
fn made(w: i32, h: i32, f: impl Fn(i32, i32) -> Option<Rgb>) -> Picture {
    (0..h).map(|y| (0..w).map(|x| f(x, y)).collect()).collect()
}

/// The mountain before the evening sun, and its picture in the water.
fn fuji() -> Picture {
    let land = |x: i32, y: i32| -> Option<Rgb> {
        let off = (x - 18).abs();
        let top = if off < 3 { 9 } else { 9 + ((off - 3) as f32 * 0.95) as i32 };
        if y < top {
            return None;
        }
        // Snow reaches down in tongues.
        let snow = 14 + [0, 2, 1, 3, 0, 2, 3, 1][(x & 7) as usize];
        Some(if y < snow { mix(0xffffff, 0xc9cdf0, (x - 12) as f32 / 14.0) } else { mix(0x5a4b86, 0x2a2450, (y - 14) as f32 / 10.0) })
    };
    let sky = |x: i32, y: i32| {
        let far = (((x - 27) * (x - 27) + (y - 8) * (y - 8)) as f32).sqrt();
        if far < 5.4 { mix(0xfff0b8, 0xff8a5c, (y - 3) as f32 / 10.0) } else { mix(0x3b2a6b, 0xff7a6e, y as f32 / 24.0) }
    };
    made(38, 34, |x, y| {
        Some(if y < 25 {
            land(x, y).unwrap_or_else(|| sky(x, y))
        } else {
            let up = 24 - (y - 25) * 2;
            let wave = x + [0, 1, 0, -1][(y & 3) as usize];
            let c = land(wave, up).unwrap_or_else(|| sky(wave, up));
            let c = c.map(|v| (v as f32 * 0.55) as u8);
            if dice((x * 7 + y * 131) as u32) > 0.93 { [255, 190, 160] } else { [c[0], c[1], c[2].saturating_add(40)] }
        })
    })
}

/// A blade, drawn from the lower left to the upper right.
fn katana() -> Picture {
    made(34, 34, |x, y| {
        // Along the blade, and across it. It is bent a little.
        let (a, b) = ((x + 33 - y) as f32 / 2.0, (x - (33 - y)) as f32 / 2.0);
        let b = b + ((a - 20.0) / 14.0).powi(2) * 1.6 - 0.8;
        match a {
            a if (10.0..33.0).contains(&a) && b.abs() < 1.5 => Some(if b < -0.4 { mix(0x8d9bb0, 0xdfe8f5, (a - 10.0) / 22.0) } else if b < 0.6 { rgb(0xffffff) } else { mix(0xff3b5c, 0xffa3b4, (a - 10.0) / 22.0) }),
            a if (8.4..10.0).contains(&a) && b.abs() < 3.8 => Some(rgb(0xe8b84a)),
            a if (0.5..8.4).contains(&a) && b.abs() < 1.5 => Some(if ((a * 1.3) as i32 + (b > 0.0) as i32) % 2 == 0 { rgb(0xb3122e) } else { rgb(0x2a0d14) }),
            _ => None,
        }
    })
}

/// A city at night, with light in some of its windows.
fn city() -> Picture {
    const HIGH: [i32; 10] = [13, 20, 9, 24, 16, 27, 12, 22, 17, 11];
    made(38, 34, |x, y| {
        let (i, in_it) = ((x / 4).min(9) as usize, x % 4);
        let top = 34 - HIGH[i];
        let moon = (((x - 9) * (x - 9) + (y - 7) * (y - 7)) as f32).sqrt();
        Some(if y >= top {
            let lit = in_it != 3 && (y - top) % 3 == 1 && dice((x * 31 + y * 977) as u32) > 0.42;
            if y == top { mix(0xff3df0, 0x22e6ff, x as f32 / 37.0) } else if lit { mix(0x22e6ff, 0xffd166, dice((x + y * 53) as u32).round()) } else { mix(0x1a1036, 0x0b0718, (y - top) as f32 / 20.0) }
        } else if moon < 4.5 {
            mix(0xfff3c9, 0xffb7d9, (y - 3) as f32 / 9.0)
        } else if dice((x * 131 + y * 17) as u32) > 0.975 {
            [255; 3]
        } else {
            mix(0x120a2e, 0xa02c88, y as f32 / 30.0)
        })
    })
}

/// A gray picture in colors: what is half bright shows them best, and black
/// and white stay what they are.
pub fn dipped(p: Picture, ink: impl Fn(f32) -> Option<Rgb>) -> Picture {
    let high = p.len().max(1) as f32;
    let one = |y: usize, c: Rgb| {
        let light = (c[0] as f32 * 0.3 + c[1] as f32 * 0.6 + c[2] as f32 * 0.1) / 255.0;
        let Some(i) = ink(y as f32 / high) else { return c };
        i.map(|v| if light < 0.6 { v as f32 * light / 0.6 } else { v as f32 + (255.0 - v as f32) * (light - 0.6) / 0.4 } as u8)
    };
    p.into_iter().enumerate().map(|(y, r)| r.into_iter().map(|c| c.map(|c| one(y, c))).collect()).collect()
}

pub const NAMES: [&str; 8] = ["fuji", "katana", "city", "skull", "crab", "cat", "alien", "heart"];

pub fn find(name: &str) -> Option<Picture> {
    Some(match name {
        "fuji" => fuji(),
        "katana" => katana(),
        "city" => city(),
        "skull" => drawn(SKULL),
        "crab" => drawn(CRAB),
        "cat" => drawn(CAT),
        "alien" => drawn(ALIEN),
        "heart" => drawn(HEART),
        _ => return None,
    })
}

/// As lines of letters. Without colors only the shape is left.
pub fn lines(p: &Picture, plain: bool) -> Vec<(String, usize)> {
    p.chunks(2)
        .map(|two| {
            let (mut out, n) = (String::new(), two[0].len());
            let mut was = (None, None);
            for x in 0..n {
                let (up, low) = (two[0][x], two.get(1).and_then(|r| r[x]));
                if plain {
                    out.push(match (up, low) { (None, None) => ' ', (Some(_), None) => '\u{2580}', (None, _) => '\u{2584}', _ => '\u{2588}' });
                    continue;
                }
                let (front, back, c) = match (up, low) {
                    (None, None) => (None, None, ' '),
                    (Some(u), l) => (Some(u), l, '\u{2580}'),
                    (None, l) => (l, None, '\u{2584}'),
                };
                if (front, back) != was {
                    out.push_str("\x1b[0m");
                    front.iter().for_each(|[r, g, b]| out.push_str(&format!("\x1b[38;2;{r};{g};{b}m")));
                    back.iter().for_each(|[r, g, b]| out.push_str(&format!("\x1b[48;2;{r};{g};{b}m")));
                    was = (front, back);
                }
                out.push(c);
            }
            if !plain {
                out.push_str("\x1b[0m");
            }
            (out, n)
        })
        .collect()
}

/// The same with letters in place of squares, darker ones for darker places.
pub fn letters(p: &Picture, plain: bool) -> Vec<(String, usize)> {
    const INK: &[u8] = b" .,:;+*oxOX#%@";
    p.chunks(2)
        .map(|two| {
            let mut out = String::new();
            for x in 0..two[0].len() {
                let both: Vec<Rgb> = [two[0][x], two.get(1).and_then(|r| r[x])].into_iter().flatten().collect();
                if both.is_empty() {
                    out.push(' ');
                    continue;
                }
                let c: Rgb = [0, 1, 2].map(|i| (both.iter().map(|b| b[i] as u32).sum::<u32>() / both.len() as u32) as u8);
                let light = (c[0] as usize * 3 + c[1] as usize * 6 + c[2] as usize) / 10;
                let l = INK[((light as f32 / 255.0).powf(0.7) * (INK.len() - 1) as f32).round() as usize] as char;
                if plain { out.push(l) } else { let [r, g, b] = crate::lift(c); out.push_str(&format!("\x1b[38;2;{r};{g};{b}m{l}")) }
            }
            if !plain {
                out.push_str("\x1b[0m");
            }
            (out, two[0].len())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_are_drawn_well() {
        for n in NAMES {
            let p = find(n).unwrap();
            assert!(p.len() >= 20 && p.iter().all(|r| r.len() == p[0].len() && r.len() <= 40), "{n}");
            let (plain, color) = (lines(&p, true), lines(&p, false));
            assert!(plain.iter().all(|l| l.0.chars().count() == l.1) && plain.len() == p.len().div_ceil(2), "{n}");
            assert!(color.iter().all(|l| l.0.ends_with("\x1b[0m")), "{n}");
            assert_eq!(letters(&p, true).len(), plain.len());
        }
        for (rows, colors) in [HEART, SKULL, ALIEN, CAT, CRAB] {
            assert!(rows.iter().all(|r| r.len() == 16 && r.chars().all(|c| c == '.' || colors.iter().any(|k| k.0 == c))), "{rows:?}");
        }
    }
}
