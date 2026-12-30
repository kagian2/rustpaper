//! A timer, started by typing `timer 10` or `10 min` in the Start menu. The
//! island shows what is left of it.
//!
//! It goes by the clock on the wall, so sleep does not hold it up. Windows
//! wakes one waiting thread at its end; nothing runs until then.

use std::{
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use windows::Win32::{
    Foundation::*,
    Media::Audio::*,
    System::Threading::*,
};
use windows_core::w;

use crate::island;

/// The id of the entry in the Start menu, before the seconds or `stop`.
pub const TIMER: &str = "timer:";
const LONGEST: Duration = Duration::from_secs(24 * 3600);
/// How long it says that it is over.
const RING: Duration = Duration::from_secs(8);

struct Now {
    /// When it ends, and how long it took in all.
    end: Option<(SystemTime, Duration)>,
    /// When it ended.
    over: Option<(Instant, Duration)>,
}

static NOW: Mutex<Now> = Mutex::new(Now { end: None, over: None });
/// Which one it is: a thread only cares about its own.
static TURN: AtomicU32 = AtomicU32::new(0);
/// Tells the thread that another one was started, or none.
static STOP: LazyLock<usize> = LazyLock::new(|| unsafe { CreateEventW(None, true, false, None).map_or(0, |e| e.0 as usize) });

/// Start one, in place of the last.
pub fn start(long: Duration) {
    let long = long.clamp(Duration::from_secs(1), LONGEST);
    let mut now = NOW.lock().unwrap();
    let end = SystemTime::now() + long;
    *now = Now { end: Some((end, long)), over: None };
    let turn = TURN.fetch_add(1, SeqCst) + 1;
    unsafe {
        let _ = SetEvent(HANDLE(*STOP as _));
    }
    std::thread::spawn(move || {
        if wait(end, turn) {
            finish(turn);
        }
    });
}

pub fn stop() {
    let mut now = NOW.lock().unwrap();
    *now = Now { end: None, over: None };
    TURN.fetch_add(1, SeqCst);
    unsafe {
        let _ = SetEvent(HANDLE(*STOP as _));
    }
}

/// What is left of it, if there is one.
pub fn left() -> Option<Duration> {
    let end = NOW.lock().unwrap().end?.0;
    Some(end.duration_since(SystemTime::now()).unwrap_or_default())
}

/// How long the timer was that ended just now.
pub fn over() -> Option<Duration> {
    NOW.lock().unwrap().over.filter(|o| o.0.elapsed() < RING).map(|o| o.1)
}

/// It was seen.
pub fn hush() {
    NOW.lock().unwrap().over = None;
}

/// Sleep until then by the clock. False if it is no longer wanted.
fn wait(end: SystemTime, turn: u32) -> bool {
    // Windows counts in 100 ns since 1601.
    let at = end.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() / 100 + 116_444_736_000_000_000;
    unsafe {
        let Ok(timer) = CreateWaitableTimerW(None, true, None) else { return false };
        let mut on = SetWaitableTimer(timer, &(at as i64), 0, None, None, false).is_ok();
        while on && TURN.load(SeqCst) == turn {
            let stop = HANDLE(*STOP as _);
            if WaitForMultipleObjects(&[timer, stop], false, INFINITE) == WAIT_OBJECT_0 {
                break;
            }
            // Meant for the one before.
            on = ResetEvent(stop).is_ok();
        }
        let _ = CloseHandle(timer);
        on && TURN.load(SeqCst) == turn
    }
}

fn finish(turn: u32) {
    {
        let mut now = NOW.lock().unwrap();
        if TURN.load(SeqCst) != turn {
            return;
        }
        now.over = now.end.take().map(|e| (Instant::now(), e.1));
    }
    island::ring();
    unsafe {
        // One of Windows' own sounds, as the user set it up.
        let _ = PlaySoundW(w!("Notification.Reminder"), None, SND_ALIAS | SND_ASYNC);
    }
}

/// How long a timer somebody asks for. The word itself may be left out if
/// what is meant is clear without it.
pub fn read(typed: &str) -> Option<Duration> {
    let typed = typed.trim().to_lowercase();
    let (rest, named) = match typed.strip_prefix("timer") {
        Some(r) if r.is_empty() || r.starts_with(' ') || r.starts_with(|c: char| c.is_ascii_digit()) => (r.trim(), true),
        _ => (typed.as_str(), false),
    };
    let seconds = if rest.contains(':') { clock(rest).filter(|_| named)? } else { words(rest, named)? };
    (1.0..=LONGEST.as_secs_f64()).contains(&seconds).then(|| Duration::from_secs(seconds.round() as u64))
}

/// `1:30` or `1:00:00`.
fn clock(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.split(':').collect();
    let good = |(i, p): (usize, &&str)| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) && (i == 0 || p.len() == 2 && **p < *"60");
    if !(2..=3).contains(&parts.len()) || !parts.iter().enumerate().all(good) {
        return None;
    }
    Some(parts.iter().fold(0.0, |all, p| all * 60.0 + p.parse::<f64>().unwrap_or(0.0)))
}

/// `10`, `10 min`, `1h 30m`.
fn words(text: &str, named: bool) -> Option<f64> {
    let mut rest = text;
    let (mut all, mut any) = (0.0, false);
    while !rest.is_empty() {
        let n = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
        let number: f64 = rest[..n].parse().ok()?;
        rest = rest[n..].trim_start();
        let n = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        let unit = match &rest[..n] {
            // Alone these could be anything.
            "" if named && !any && rest.is_empty() => 60.0,
            "s" if named => 1.0,
            "m" if named => 60.0,
            "h" if named => 3600.0,
            "sec" | "secs" | "second" | "seconds" => 1.0,
            "min" | "mins" | "minute" | "minutes" => 60.0,
            "hour" | "hours" => 3600.0,
            _ => return None,
        };
        rest = rest[n..].trim_start();
        all += number * unit;
        any = true;
    }
    any.then_some(all)
}

/// `1 hour 5 minutes`.
pub fn say(long: Duration) -> String {
    let s = long.as_secs();
    let part = |n: u64, unit: &str| (n > 0).then(|| format!("{n} {unit}{}", if n == 1 { "" } else { "s" }));
    [part(s / 3600, "hour"), part(s / 60 % 60, "minute"), part(s % 60, "second")].into_iter().flatten().collect::<Vec<_>>().join(" ")
}

/// `4:31`. The last second is one until it is over.
pub fn short(left: Duration) -> String {
    let s = left.as_secs() + (left.subsec_nanos() > 0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// What the Start menu offers for what was typed: names and ids.
pub fn offers(typed: &str) -> Vec<(String, String)> {
    let word = typed.trim().eq_ignore_ascii_case("timer");
    let mut all = Vec::new();
    // Just the word: something to begin with.
    if let Some(long) = read(typed).or((word && left().is_none()).then_some(Duration::from_secs(300))) {
        all.push((format!("Start a timer for {}", say(long)), format!("{TIMER}{}", long.as_secs())));
    }
    if let Some(left) = left().filter(|_| word || !all.is_empty()) {
        all.push((format!("Stop the timer, {} left", short(left)), format!("{TIMER}stop")));
    }
    all
}

/// One of those was chosen.
pub fn choose(id: &str) {
    match id.strip_prefix(TIMER).map(str::parse) {
        Some(Ok(s)) => start(Duration::from_secs(s)),
        Some(Err(_)) => stop(),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_people_type() {
        let s = |t: &str| read(t).map(|d| d.as_secs());
        for (typed, seconds) in [
            ("timer 10", 600), ("Timer 10", 600), ("timer10", 600), ("10 min", 600), ("10min", 600), ("timer 1:30", 90), ("timer 1:00:00", 3600),
            ("timer 90 s", 90), ("timer 1h 30m", 5400), ("1 hour 5 minutes", 3900), ("timer 1.5 h", 5400), ("30 seconds", 30), ("timer 24 h", 86400),
        ] {
            assert_eq!(s(typed), Some(seconds), "{typed}");
        }
        for typed in ["", "10", "timer", "timers 10", "10 m", "1:30", "10 min walk", "minecraft", "timer 0", "timer 25 h", "timer 1:75", "timer 1:3", "timer 1..2", "timer 10 5", "timer :", "timer 5 min 3", "5 h", "timer x", "timer 9999999999999999999999"] {
            assert_eq!(s(typed), None, "{typed}");
        }
    }

    #[test]
    fn says_it_well() {
        assert_eq!(say(Duration::from_secs(3661)), "1 hour 1 minute 1 second");
        assert_eq!(say(Duration::from_secs(600)), "10 minutes");
        assert_eq!(short(Duration::from_millis(599_100)), "10:00");
        assert_eq!((short(Duration::from_secs(3725)), short(Duration::from_millis(1))), ("1:02:05".into(), "0:01".into()));
    }

    /// All in one, as there is only one timer.
    #[test]
    fn runs_and_stops() {
        assert_eq!(offers("timer")[0].1, "timer:300");
        choose("timer:600");
        assert!((599..=600).contains(&left().unwrap().as_secs()));
        assert_eq!(offers("timer")[0].1, "timer:stop");
        assert_eq!(offers("5 min").iter().map(|o| o.1.as_str()).collect::<Vec<_>>(), ["timer:300", "timer:stop"]);
        assert!(offers("minecraft").is_empty());
        choose("timer:stop");
        assert!(left().is_none() && over().is_none());
        // The waiting itself, without the sound at its end.
        let turn = TURN.fetch_add(1, SeqCst) + 1;
        let began = Instant::now();
        assert!(wait(SystemTime::now() + Duration::from_millis(300), turn));
        assert!((250..2000).contains(&began.elapsed().as_millis()), "{:?}", began.elapsed());
        let far = SystemTime::now() + Duration::from_secs(600);
        let waiting = std::thread::spawn(move || wait(far, turn));
        std::thread::sleep(Duration::from_millis(50));
        stop();
        assert!(!waiting.join().unwrap());
    }
}
