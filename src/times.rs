//! When the entries of the schedule begin: at a time of day, or with the sun.
//! Counted in minutes since 1970, in world time, so the hour that comes twice
//! in autumn does not start anything twice. Nothing here asks a network.

use windows::Win32::{Foundation::{FILETIME, SYSTEMTIME}, System::{SystemInformation::GetSystemTime, Time::*}};

use crate::config::Slot;

const DAY: i64 = 1440;

/// Latitude and longitude, both in degrees; north and east are positive.
pub type Place = (f64, f64);

/// Reads `52.52, 13.40`, and what maps and encyclopedias give: `52.52° N,
/// 13.40° E`, or with commas as in `52,52; 13,40`.
pub fn place(text: &str) -> Option<Place> {
    let text = text.trim();
    let commas: Vec<usize> = text.match_indices(',').map(|c| c.0).collect();
    let (a, b) = match commas.len() {
        _ if text.contains(';') => text.split_once(';')?,
        1 if !text.contains('.') && text.contains(char::is_whitespace) && !text.contains(", ") => text.split_once(char::is_whitespace)?,
        1 => text.split_once(',')?,
        // Two of the three belong to the numbers.
        3 => (&text[..commas[1]], &text[commas[1] + 1..]),
        _ => text.split_once(char::is_whitespace)?,
    };
    let number = |t: &str, plus: char, minus: char, most: f64| {
        let t = t.trim().to_uppercase().replace(',', ".");
        let bare = t.trim_end_matches(|c: char| c == plus || c == minus || c == '°' || c.is_whitespace());
        let n: f64 = bare.parse().ok()?;
        let n = if t.ends_with(minus) { -n.abs() } else { n };
        (n.abs() <= most).then_some(n)
    };
    Some((number(a, 'N', 'S', 90.0)?, number(b, 'E', 'W', 180.0)?))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    /// Minutes since midnight.
    Clock(i64),
    /// Minutes after it.
    Sunrise(i64),
    Sunset(i64),
}

fn read(at: &str) -> Option<At> {
    let at = at.trim().to_lowercase();
    for (name, kind) in [("sunrise", At::Sunrise as fn(i64) -> At), ("sunset", At::Sunset)] {
        if let Some(rest) = at.strip_prefix(name) {
            let rest: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
            let by = match rest.as_str() {
                "" => 0,
                r if r.starts_with(['+', '-']) => r.parse::<i64>().ok()?,
                _ => return None,
            };
            return (by.abs() <= 720).then(|| kind(by));
        }
    }
    let (h, m) = at.split_once(':')?;
    let (h, m) = (h.parse::<u8>().ok()?, m.parse::<u8>().ok()?);
    (h < 24 && m < 60).then_some(At::Clock(h as i64 * 60 + m as i64))
}

/// How far the sun leans north, in radians, and how much a sundial is ahead,
/// in minutes. After Jean Meeus, the way NOAA's tables are made.
fn sun(minute: f64) -> (f64, f64) {
    // Centuries since noon of the first day of 2000.
    let t = (minute / DAY as f64 - 10957.5) / 36525.0;
    let long = (280.46646 + t * (36000.76983 + t * 0.0003032)).rem_euclid(360.0).to_radians();
    let turn = (357.52911 + t * (35999.05029 - t * 0.0001537)).to_radians();
    let oval = 0.016708634 - t * (0.000042037 + t * 0.0000001267);
    let more = turn.sin() * (1.914602 - t * (0.004817 + t * 0.000014)) + (2.0 * turn).sin() * (0.019993 - t * 0.000101) + (3.0 * turn).sin() * 0.000289;
    let node = (125.04 - 1934.136 * t).to_radians();
    let seen = long + (more - 0.00569 - 0.00478 * node.sin()).to_radians();
    let tilt = (23.439291 - t * 0.0130042 + 0.00256 * node.cos()).to_radians();
    let y = (tilt / 2.0).tan().powi(2);
    let ahead = y * (2.0 * long).sin() - 2.0 * oval * turn.sin() + 4.0 * oval * y * turn.sin() * (2.0 * long).cos()
        - 0.5 * y * y * (4.0 * long).sin() - 1.25 * oval * oval * (2.0 * turn).sin();
    ((tilt.sin() * seen.sin()).asin(), ahead.to_degrees() * 4.0)
}

/// Sunrise and sunset of the day whose noon, by the clock, is at `noon`. Where
/// the sun stays up, it rose when it was lowest and does not set, and where it
/// stays down the other way round.
fn sun_times(noon: i64, (lat, long): Place) -> (Option<i64>, Option<i64>) {
    // At noon by the sun, it is in the south or north.
    let mut top = noon as f64;
    for _ in 0..2 {
        let clock = top.rem_euclid(DAY as f64) + long * 4.0 + sun(top).1;
        top -= clock.rem_euclid(DAY as f64) - 720.0;
    }
    // Close to noon by the clock, also where the two are far apart.
    let side = |sign: f64| {
        let mut at = top;
        for _ in 0..3 {
            let lean = sun(at).0;
            // The upper edge counts, and air bends the light.
            let high = (-0.833f64).to_radians().sin();
            let lat = lat.clamp(-89.9, 89.9).to_radians();
            let angle = (high - lat.sin() * lean.sin()) / (lat.cos() * lean.cos());
            if !(-1.0..=1.0).contains(&angle) {
                return Err(angle < -1.0);
            }
            at = top + sign * angle.acos().to_degrees() * 4.0;
        }
        Ok(at.round() as i64)
    };
    let lowest = Some(top.round() as i64 - DAY / 2);
    match (side(-1.0), side(1.0)) {
        (Ok(up), Ok(down)) => (Some(up), Some(down)),
        (Err(true), _) | (_, Err(true)) => (lowest, None),
        _ => (None, lowest),
    }
}

/// Monday is 1 and Sunday 7. The first day of 1970 was a Thursday.
fn weekday(day: i64) -> u8 {
    ((day + 3).rem_euclid(7) + 1) as u8
}

/// The entry that began last within a day, and the date it did, in days since
/// 1970. `world` turns a time by the clock on the wall into world time.
pub fn due(slots: &[Slot], place: Option<Place>, now: i64, today: i64, world: impl Fn(i64) -> i64) -> Option<(&Slot, i64)> {
    let read: Vec<(At, &Slot)> = slots.iter().filter_map(|s| Some((read(&s.at)?, s))).collect();
    // An offset can move an entry into the day before or after.
    let all = (today - 2..=today + 1).flat_map(|day| {
        let noon = world(day * DAY + DAY / 2);
        let sun = place.filter(|_| read.iter().any(|r| !matches!(r.0, At::Clock(_)))).map(|p| sun_times(noon, p));
        let world = &world;
        read.iter().filter_map(move |(at, slot)| {
            if !slot.days.is_empty() && !slot.days.contains(&weekday(day)) {
                return None;
            }
            let begins = match at {
                At::Clock(m) => world(day * DAY + m),
                At::Sunrise(by) => sun?.0? + by,
                At::Sunset(by) => sun?.1? + by,
            };
            Some((begins, day, *slot))
        })
    });
    // Two at the same time: the one further down in the list, as ever.
    let past = all.filter(|a| a.0 <= now && now - a.0 < DAY + 120);
    past.max_by_key(|a| a.0).map(|a| (a.2, a.1))
}

fn minutes(t: &SYSTEMTIME) -> i64 {
    let mut f = FILETIME::default();
    unsafe {
        let _ = SystemTimeToFileTime(t, &mut f);
    }
    ((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64) / 600_000_000 - 194_074_560
}

fn parts(minute: i64) -> SYSTEMTIME {
    let ticks = (minute + 194_074_560) * 600_000_000;
    let f = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut t = SYSTEMTIME::default();
    unsafe {
        let _ = FileTimeToSystemTime(&f, &mut t);
    }
    t
}

/// What Windows is set to.
fn world(clock: i64) -> i64 {
    let mut t = SYSTEMTIME::default();
    match unsafe { TzSpecificLocalTimeToSystemTime(None, &parts(clock), &mut t) } {
        Ok(()) => minutes(&t),
        Err(_) => clock,
    }
}

fn wall(minute: i64) -> i64 {
    let mut t = SYSTEMTIME::default();
    match unsafe { SystemTimeToTzSpecificLocalTime(None, &parts(minute), &mut t) } {
        Ok(()) => minutes(&t),
        Err(_) => minute,
    }
}

/// [`due`] for this moment.
pub fn due_now(slots: &[Slot], at: &str) -> Option<(Slot, i64)> {
    if slots.is_empty() {
        return None;
    }
    let now = minutes(&unsafe { GetSystemTime() });
    due(slots, place(at), now, wall(now).div_euclid(DAY), world).map(|(s, day)| (s.clone(), day))
}

/// Sunrise and sunset of today by the clock, for the settings window.
pub fn today(at: &str) -> Option<[Option<String>; 2]> {
    let place = place(at)?;
    let now = wall(minutes(&unsafe { GetSystemTime() }));
    let (up, down) = sun_times(world(now.div_euclid(DAY) * DAY + DAY / 2), place);
    // One that does not happen has no time worth showing.
    let whole = up.is_some() && down.is_some();
    Some([up, down].map(|t| t.filter(|_| whole).map(|t| wall(t).rem_euclid(DAY)).map(|t| format!("{:02}:{:02}", t / 60, t % 60))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Days since 1970.
    fn day(y: i64, m: i64, d: i64) -> i64 {
        let t = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, ..Default::default() };
        minutes(&t) / DAY
    }

    fn slot(at: &str, list: &str, days: &[u8]) -> Slot {
        Slot { at: at.into(), list: list.into(), days: days.into() }
    }

    #[test]
    fn reads_places() {
        for text in ["52.52, 13.4", "52.52,13.4", "52.52 13.4", "52,52; 13,4", "52,52, 13,4", "52,52,13,4", "52.52° N, 13.4° E", " 52.52N 13.4E "] {
            assert_eq!(place(text), Some((52.52, 13.4)), "{text}");
        }
        assert_eq!(place("33.87 S, 151.21 E"), Some((-33.87, 151.21)));
        assert_eq!(place("-33.87, -70.5"), Some((-33.87, -70.5)));
        assert_eq!(place("52, 13"), Some((52.0, 13.0)));
        for bad in ["", "Berlin", "52.52", "91, 0", "0, 181", "nan, 0", "inf, 1", "1, 2, 3", ",", ";", "°, °"] {
            assert_eq!(place(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_times() {
        assert_eq!((read("07:05"), read("7:05"), read("24:00"), read("7")), (Some(At::Clock(425)), Some(At::Clock(425)), None, None));
        assert_eq!((read("sunrise"), read("Sunset + 30"), read("sunset-15")), (Some(At::Sunrise(0)), Some(At::Sunset(30)), Some(At::Sunset(-15))));
        for bad in ["sunset30", "sunset+", "sunset+9999", "sunny", "", "-1:30", "sunrise+-3"] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }

    /// Against published times, by the clock there.
    #[test]
    fn knows_the_sun() {
        let near = |date: i64, place: Place, zone: i64, up: (i64, i64), down: (i64, i64)| {
            let (a, b) = sun_times(date * DAY + 720 - zone * 60, place);
            let clock = |t: Option<i64>| t.unwrap() + zone * 60 - date * DAY;
            let (want_a, want_b) = (up.0 * 60 + up.1, down.0 * 60 + down.1);
            assert!((clock(a) - want_a).abs() <= 2 && (clock(b) - want_b).abs() <= 2, "{place:?}: {} {want_a}, {} {want_b}", clock(a), clock(b));
        };
        let summer = day(2024, 6, 21);
        near(summer, (52.52, 13.405), 2, (4, 43), (21, 33));
        near(summer, (40.713, -74.006), -4, (5, 25), (20, 31));
        near(summer, (-33.87, 151.21), 10, (7, 0), (16, 54));
        near(day(2024, 12, 21), (51.507, -0.128), 0, (8, 4), (15, 53));
        near(day(2024, 3, 20), (0.0, 0.0), 0, (6, 4), (18, 11));
    }

    #[test]
    fn the_poles_have_long_days() {
        let tromso = (69.65, 18.96);
        let (up, down) = sun_times(day(2024, 6, 21) * DAY + 600, tromso);
        assert!(up.is_some() && down.is_none());
        let (up, down) = sun_times(day(2024, 12, 21) * DAY + 660, tromso);
        assert!(up.is_none() && down.is_some());
        for lat in [90.0, -90.0] {
            let (up, down) = sun_times(day(2024, 6, 21) * DAY, (lat, 0.0));
            assert_eq!((up.is_some(), down.is_some()), (lat > 0.0, lat < 0.0));
        }
        // All day long it is the list of the day, and all winter the other.
        let all = [slot("sunrise", "day", &[]), slot("sunset", "night", &[])];
        for (date, list) in [(day(2024, 6, 21), "day"), (day(2024, 12, 21), "night")] {
            for hour in 0..24 {
                let now = date * DAY + hour * 60;
                assert_eq!(due(&all, Some(tromso), now, date, |t| t).unwrap().0.list, list, "{hour}");
            }
        }
    }

    #[test]
    fn follows_the_sun() {
        let all = [slot("sunrise+30", "day", &[]), slot("sunset-60", "night", &[]), slot("nonsense", "bad", &[])];
        let berlin = Some((52.52, 13.405));
        let date = day(2024, 6, 21);
        // Two hours ahead of world time.
        let at = |h: i64, m: i64| due(&all, berlin, date * DAY + h * 60 + m - 120, date, |t| t - 120).map(|d| (d.0.list.as_str(), d.1 - date));
        assert_eq!(at(0, 0), Some(("night", -1)));
        assert_eq!((at(5, 9), at(5, 17)), (Some(("night", -1)), Some(("day", 0))));
        assert_eq!((at(20, 29), at(20, 37)), (Some(("day", 0)), Some(("night", 0))));
        // Without a place nothing begins with the sun.
        assert_eq!(due(&all, None, date * DAY, date, |t| t), None);
    }

    #[test]
    fn wraps_around_midnight() {
        let all = [slot("19:30", "night", &[]), slot("07:00", "day", &[]), slot("25:00", "bad", &[])];
        let at = |m| due(&all, None, 20000 * DAY + m, 20000, |t| t).map(|d| (d.0.list.as_str(), d.1));
        assert_eq!((at(0), at(420)), (Some(("night", 19999)), Some(("day", 20000))));
        assert_eq!((at(1169), at(1170)), (Some(("day", 20000)), Some(("night", 20000))));
        assert_eq!(due(&[], None, 5, 0, |t| t), None);
        // The same entry starts anew each day.
        let one = [slot("08:00", "a", &[])];
        let began = |now| due(&one, None, now, now / DAY, |t| t).unwrap().1;
        assert_eq!((began(20000 * DAY + 479), began(20000 * DAY + 480)), (19999, 20000));
    }

    #[test]
    fn keeps_to_its_days() {
        // A Monday.
        let monday = day(2024, 1, 1);
        assert_eq!((weekday(monday), weekday(monday - 1), weekday(0)), (1, 7, 4));
        let all = [slot("08:00", "work", &[1, 2, 3, 4, 5]), slot("10:00", "rest", &[6, 7])];
        let at = |d: i64, h: i64| due(&all, None, (monday + d) * DAY + h * 60, monday + d, |t| t).map(|d| d.0.list.as_str());
        assert_eq!((at(0, 7), at(0, 8), at(4, 23), at(5, 9), at(5, 10)), (Some("rest"), Some("work"), Some("work"), Some("work"), Some("rest")));
        // Nothing begins on a Wednesday, so nothing is due then.
        let all = [slot("10:00", "rest", &[6, 7, 99])];
        let at = |d: i64, h: i64| due(&all, None, (monday + d) * DAY + h * 60, monday + d, |t| t).map(|d| d.0.list.as_str());
        assert_eq!((at(2, 12), at(5, 12), at(6, 9)), (None, Some("rest"), Some("rest")));
    }

    #[test]
    fn the_hour_that_comes_twice_starts_nothing_twice() {
        // In Berlin, 3:00 became 2:00 on this day, at 1:00 world time.
        let date = day(2024, 10, 27);
        let change = date * DAY + 60;
        let world = |t: i64| if t - 60 >= change + 60 { t - 60 } else { t - 120 };
        let wall = |t: i64| if t >= change { t + 60 } else { t + 120 };
        let all = [slot("02:30", "late", &[]), slot("01:00", "early", &[])];
        let mut seen = Vec::new();
        for now in date * DAY - 120..date * DAY + 600 {
            let list = due(&all, None, now, wall(now).div_euclid(DAY), world).unwrap().0.list.clone();
            if seen.last() != Some(&list) {
                seen.push(list);
            }
        }
        assert_eq!(seen, ["late", "early", "late"]);
    }

    #[test]
    fn windows_agrees() {
        for t in [day(2024, 1, 15) * DAY + 700, day(2024, 7, 15) * DAY + 700] {
            assert_eq!((minutes(&parts(t)), world(wall(t))), (t, t));
            assert!((wall(t) - t).abs() <= 14 * 60);
        }
        assert!(today("Berlin").is_none());
        assert!(today("52.52, 13.4").unwrap().iter().all(|t| t.as_ref().is_some_and(|t| t.len() == 5)));
    }
}
