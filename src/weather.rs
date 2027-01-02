//! The weather on the bar, from Open-Meteo. Only asked for while a bar shows
//! it, and with the place rounded to about ten kilometers.

use std::{
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Globalization::{GetLocaleInfoEx, LOCALE_IMEASURE},
    Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F},
};
use windows_core::w;

use crate::{
    icons, library,
    paint::{Canvas, rect},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Sun,
    Moon,
    /// Sun or moon behind a cloud.
    Partly(bool),
    Cloud,
    Fog,
    Rain,
    Snow,
    Storm,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Sky {
    pub kind: Kind,
    /// Degrees, and how they feel.
    pub now: i32,
    feels: i32,
}

impl Sky {
    pub fn text(&self) -> String {
        let what = match self.kind {
            Kind::Sun | Kind::Moon => "Clear",
            Kind::Partly(_) => "Partly cloudy",
            Kind::Cloud => "Cloudy",
            Kind::Fog => "Fog",
            Kind::Rain => "Rain",
            Kind::Snow => "Snow",
            Kind::Storm => "Thunderstorm",
        };
        if self.feels == self.now { what.into() } else { format!("{what}, feels like {}\u{B0}", self.feels) }
    }
}

const OFTEN: Duration = Duration::from_secs(20 * 60);
static ON: AtomicBool = AtomicBool::new(false);
/// Where, as `48.1, 11.6`.
static PLACE: Mutex<String> = Mutex::new(String::new());
static NOW: Mutex<Option<(Sky, Instant)>> = Mutex::new(None);

/// What it is like, unless that was hours ago.
pub fn now() -> Option<Sky> {
    NOW.lock().unwrap().as_ref().filter(|n| n.1.elapsed() < OFTEN * 9).map(|n| n.0.clone())
}

/// More about it, in the browser.
pub fn open() {
    icons::launch("https://www.google.com/search?q=weather");
}

pub fn place(new: &str) {
    let mut p = PLACE.lock().unwrap();
    if *p != new {
        *p = new.into();
        *NOW.lock().unwrap() = None;
    }
}

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if !on {
        return;
    }
    START.call_once(|| {
        crate::load::spawn(|| {
            let (mut asked, mut of) = (None::<Instant>, String::new());
            let mut wait = OFTEN;
            loop {
                let place = PLACE.lock().unwrap().clone();
                if ON.load(SeqCst) && !place.is_empty() && (place != of || asked.is_none_or(|a| a.elapsed() >= wait)) {
                    (asked, of) = (Some(Instant::now()), place.clone());
                    // Without internet sooner again.
                    wait = match ask(&place) {
                        Ok(s) => {
                            *NOW.lock().unwrap() = Some((s, Instant::now()));
                            crate::dock::wake();
                            OFTEN
                        }
                        Err(e) => {
                            log::debug!("weather: {e:#}");
                            Duration::from_secs(120)
                        }
                    };
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    });
}

fn path(place: &str, fahrenheit: bool) -> Option<String> {
    let (lat, lon) = place.split_once(',')?;
    let (lat, lon): (f64, f64) = (lat.trim().parse().ok()?, lon.trim().parse().ok()?);
    let unit = if fahrenheit { "&temperature_unit=fahrenheit" } else { "" };
    Some(format!("/v1/forecast?latitude={lat:.1}&longitude={lon:.1}&current=temperature_2m,apparent_temperature,weather_code,is_day{unit}"))
}

fn ask(place: &str) -> Result<Sky> {
    let mut miles = [0u16; 4];
    unsafe { GetLocaleInfoEx(None, LOCALE_IMEASURE, Some(&mut miles)) };
    let path = path(place, miles[0] == b'1' as u16).context("no place")?;
    let mut text = Vec::new();
    library::get(w!("api.open-meteo.com"), &path, |part| {
        anyhow::ensure!(text.len() < 64 << 10, "too much");
        text.extend_from_slice(part);
        Ok(())
    })?;
    read(&text).context("an answer nobody understands")
}

fn read(text: &[u8]) -> Option<Sky> {
    let v: serde_json::Value = serde_json::from_slice(text).ok()?;
    let c = &v["current"];
    let day = c["is_day"].as_i64() != Some(0);
    let kind = match c["weather_code"].as_i64()? {
        0 => if day { Kind::Sun } else { Kind::Moon },
        1 | 2 => Kind::Partly(day),
        3 => Kind::Cloud,
        45 | 48 => Kind::Fog,
        71..=77 | 85 | 86 => Kind::Snow,
        95..=99 => Kind::Storm,
        _ => Kind::Rain,
    };
    let round = |k: &str| Some(c[k].as_f64()?.round() as i32);
    Some(Sky { kind, now: round("temperature_2m")?, feels: round("apparent_temperature")? })
}

/// Its sign, in a square.
pub fn draw(c: &Canvas, kind: Kind, r: D2D_RECT_F, ink: D2D1_COLOR_F, accent: D2D1_COLOR_F) -> Result<()> {
    let k = (r.right - r.left) / 22.0;
    let part = |x: f32, y: f32, w: f32, h: f32| rect(r.left + x * k, r.top + y * k, w * k, h * k);
    let dot = |x: f32, y: f32, s: f32, color| c.pill(part(x - s / 2.0, y - s / 2.0, s, s), s * k / 2.0, color);
    let sun = |x: f32, y: f32, s: f32| {
        for i in 0..8 {
            let (b, a) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
            dot(x + a * s, y + b * s, 2.0, accent)?;
        }
        dot(x, y, s * 1.15, accent)
    };
    // Windows' own sign for the night.
    let moon = |r| c.glyph('\u{E708}', 15.0 * k, r, ink);
    let cloud = |down: f32| {
        dot(8.0, 11.5 + down, 7.5, ink)?;
        dot(13.0, 9.5 + down, 9.0, ink)?;
        c.pill(part(3.0, 10.5 + down, 16.5, 6.0), 3.0 * k, ink)
    };
    match kind {
        Kind::Sun => sun(11.0, 11.0, 8.0),
        Kind::Moon => moon(r),
        Kind::Partly(day) => {
            if day { sun(7.0, 7.0, 5.5)? } else { moon(part(-2.0, -3.0, 17.0, 17.0))? }
            cloud(2.0)
        }
        Kind::Cloud => cloud(0.5),
        Kind::Fog => {
            for (i, (x, w)) in [(4.0, 14.0), (2.0, 16.0), (5.0, 15.0), (3.0, 12.0)].into_iter().enumerate() {
                c.pill(part(x, 4.5 + i as f32 * 4.0, w, 1.8), 0.9 * k, ink)?;
            }
            Ok(())
        }
        Kind::Rain | Kind::Storm => {
            cloud(-3.0)?;
            if kind == Kind::Storm {
                return c.glyph('\u{E945}', 10.0 * k, part(6.0, 12.0, 10.0, 10.0), accent);
            }
            (0..3).try_for_each(|i| c.pill(part(6.0 + i as f32 * 4.5, 15.5 + (i % 2) as f32, 1.6, 4.0), 0.8 * k, accent))
        }
        Kind::Snow => {
            cloud(-3.0)?;
            (0..3).try_for_each(|i| dot(6.5 + i as f32 * 4.5, 17.0 + (i % 2) as f32 * 2.0, 2.2, accent))
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn some() -> Sky {
        Sky { kind: Kind::Partly(true), now: 12, feels: 9 }
    }

    #[test]
    fn reads_an_answer() {
        let s = read(br#"{"current":{"temperature_2m":11.6,"apparent_temperature":9.2,"weather_code":2,"is_day":0}}"#).unwrap();
        assert_eq!((s.now, s.kind), (12, Kind::Partly(false)));
        assert_eq!(s.text(), "Partly cloudy, feels like 9\u{B0}");
        assert!(read(b"{}").is_none() && read(b"<html>").is_none());
        // Nobody needs to know the street.
        let p = path("48.13743, 11.57549", false).unwrap();
        assert!(p.contains("latitude=48.1&longitude=11.6&"), "{p}");
        assert!(path("somewhere", false).is_none());
    }

    /// Asks for the weather in the middle of Berlin.
    #[test]
    #[ignore]
    fn asks_for_real() {
        println!("{:?}", ask("52.5, 13.4").unwrap());
    }
}
