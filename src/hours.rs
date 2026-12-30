//! How long games are played. A look at the window in use every few seconds,
//! nothing more; all of it stays in one file on this PC.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows::Win32::{Foundation::HWND, System::SystemInformation::GetLocalTime, System::Time::SystemTimeToFileTime, UI::WindowsAndMessaging::GetWindowTextW};

use crate::{config, games, icons, platform, rules, saver, toast, ui};

const EVERY: Duration = Duration::from_secs(5);
/// Nobody plays when nothing is touched for this long.
const IDLE: u32 = 10 * 60 * 1000;
/// Days are kept this long, the sums for good.
const DAYS: u32 = 62;
const MOST: usize = 1000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Played {
    name: String,
    /// Seconds.
    total: u64,
    /// Since 1970.
    last: u64,
    /// Seconds by day.
    days: BTreeMap<u32, u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Book {
    /// By the id of a game, or by its program.
    games: BTreeMap<String, Played>,
    /// The Monday of the week whose summary was shown last.
    told: u32,
}

static ON: AtomicBool = AtomicBool::new(false);
static WEEKLY: AtomicBool = AtomicBool::new(true);
static DIRTY: AtomicBool = AtomicBool::new(false);
static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(|| Mutex::new(read()));
static WAKE: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

fn file() -> PathBuf {
    config::local_dir().join("hours.json")
}

fn read() -> Book {
    let Ok(text) = std::fs::read(file()) else { return Book::default() };
    serde_json::from_slice(&text).unwrap_or_else(|e| {
        // Never written over: it may be worth something to somebody.
        log::warn!("hours: {e}");
        let _ = std::fs::rename(file(), file().with_extension("broken.json"));
        Book::default()
    })
}

fn save() {
    let text = serde_json::to_vec(&*BOOK.lock().unwrap());
    let new = file().with_extension("new");
    let done = text.map_err(anyhow::Error::from).and_then(|t| Ok(std::fs::write(&new, t).and_then(|()| std::fs::rename(&new, file()))?));
    if let Err(e) = done {
        log::warn!("hours: {e:#}");
    }
}

/// Write down what is not written yet, also when RustPaper ends.
pub fn flush() {
    if DIRTY.swap(false, SeqCst) {
        save();
    }
}

pub fn configure(c: &config::Hours) {
    WEEKLY.store(c.weekly, SeqCst);
    if ON.swap(c.on, SeqCst) == c.on || !c.on {
        return;
    }
    static START: Once = Once::new();
    START.call_once(|| drop(std::thread::Builder::new().name("hours".into()).spawn(run)));
    WAKE.1.notify_all();
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

/// The day by the clock on the wall. Days that divide by seven are Mondays.
fn today() -> u32 {
    let mut t = Default::default();
    let _ = unsafe { SystemTimeToFileTime(&GetLocalTime(), &mut t) };
    (((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) / 864_000_000_000) as u32
}

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Programs that fill the screen and are no games.
fn other(exe: &str) -> bool {
    const NONE: [&str; 34] = [
        "chrome", "msedge", "firefox", "opera", "opera_gx", "brave", "vivaldi", "arc", "zen", "vlc", "mpv", "mpvnet", "mpc-hc64", "mpc-be64", "potplayermini64", "wmplayer",
        "microsoft.media.player", "video.ui", "applicationframehost", "explorer", "powerpnt", "obs64", "discord", "spotify", "code", "windowsterminal", "steamwebhelper", "steam",
        "photos", "acrobat", "mstsc", "parsecd", "stremio", "plex",
    ];
    NONE.contains(&exe)
}

/// `Minecraft 1.21.4 - Singleplayer` is Minecraft: what stands before the
/// version, or before a dash.
fn plain(title: &str) -> String {
    let end = title.char_indices().find(|(i, c)| *i > 0 && (c.is_ascii_digit() || matches!(c, '*' | '|' | '\u{2013}'))).map_or(title.len(), |c| c.0);
    let short = title[..end].split(" - ").next().unwrap_or("").trim();
    if short.chars().count() < 2 { title.trim().chars().take(60).collect() } else { short.chars().take(60).collect() }
}

fn title(h: HWND) -> String {
    let mut text = [0u16; 200];
    let n = unsafe { GetWindowTextW(h, &mut text) } as usize;
    String::from_utf16_lossy(&text[..n])
}

/// The game with this program: its key and name.
fn whose(path: &str, h: HWND) -> Option<(String, String)> {
    let low = path.to_lowercase();
    if let Some(g) = games::with(&low) {
        return Some((g.id, g.name));
    }
    let exe = low.rsplit('\\').next()?.trim_end_matches(".exe").to_string();
    let class = platform::class_name(h);
    // Java is not the game.
    if exe == "javaw" || exe == "java" {
        if !class.starts_with("GLFW") && class != "LWJGL" && class != "SunAwtFrame" {
            return None;
        }
        let name = plain(&title(h));
        return (!name.is_empty()).then(|| (format!("java:{}", name.to_lowercase()), name));
    }
    if other(&exe) || !(rules::game(h) || platform::game_in_front()) {
        return None;
    }
    let name = crate::apps::described(path).unwrap_or(exe);
    Some((format!("exe:{low}"), name))
}

/// What is played right now.
fn now() -> Option<(String, String)> {
    if ui::away() {
        return None;
    }
    let h = platform::front();
    let path = icons::program(h).filter(|_| !h.is_invalid())?;
    if std::env::current_exe().is_ok_and(|e| e == std::path::Path::new(&path)) {
        return None;
    }
    whose(&path, h)
}

/// The name of the game in use.
pub fn playing() -> Option<String> {
    now().map(|g| g.1)
}

/// A piece of time, added to a book.
fn add(book: &mut Book, (key, name): &(String, String), secs: u32, day: u32, at: u64) {
    if book.games.len() >= MOST && !book.games.contains_key(key) {
        return;
    }
    let g = book.games.entry(key.clone()).or_default();
    g.name.clone_from(name);
    g.total += secs as u64;
    g.last = at;
    *g.days.entry(day).or_default() += secs;
    g.days.retain(|d, _| d + DAYS > day);
}

fn run() {
    let mut before: Option<(String, String)> = None;
    let (mut last, mut saved) = (Instant::now(), Instant::now());
    let mut pad: Option<Instant> = None;
    loop {
        if !ON.load(SeqCst) {
            flush();
            before = None;
            let guard = WAKE.0.lock().unwrap();
            drop(WAKE.1.wait_while(guard, |_| !ON.load(SeqCst)).unwrap());
        }
        std::thread::sleep(EVERY);
        let mut here = now();
        if here.is_some() {
            let (tick, touched) = saver::clock();
            if tick.wrapping_sub(touched) > 60_000 {
                // Games with a controller send no input to Windows.
                if saver::pad() {
                    pad = Some(Instant::now());
                }
                let quiet = pad.is_none_or(|p| p.elapsed().as_millis() > IDLE as u128);
                here = here.filter(|_| tick.wrapping_sub(touched) < IDLE || !quiet);
            }
        }
        // After sleep the clock went on without anybody.
        let step = last.elapsed().min(EVERY * 2).as_secs_f32().round() as u32;
        last = Instant::now();
        if let Some(g) = here.as_ref().filter(|g| before.as_ref() == Some(g)) {
            add(&mut BOOK.lock().unwrap(), g, step, today(), seconds());
            DIRTY.store(true, SeqCst);
        } else if let Some(g) = &here {
            games::started(&g.0);
        }
        if here != before || saved.elapsed() > Duration::from_secs(120) {
            flush();
            saved = Instant::now();
        }
        if here.is_none() && WEEKLY.load(SeqCst) && !ui::away() {
            tell();
        }
        before = here;
    }
}

/// Once a week, how much it was.
fn tell() {
    let day = today();
    let monday = day - day % 7;
    let text = {
        let mut b = BOOK.lock().unwrap();
        if b.told == monday {
            return;
        }
        // Not in the week in which it was turned on.
        let first = b.told == 0;
        b.told = monday;
        if first { None } else { summary(&b, monday - 7) }
    };
    save();
    if let Some(t) = text {
        toast::say(t);
    }
}

fn week(b: &Book, monday: u32) -> [u32; 7] {
    std::array::from_fn(|i| b.games.values().filter_map(|g| g.days.get(&(monday + i as u32))).sum())
}

fn within(g: &Played, monday: u32) -> u32 {
    g.days.range(monday..monday + 7).map(|d| d.1).sum()
}

fn summary(b: &Book, monday: u32) -> Option<String> {
    let all: u32 = week(b, monday).iter().sum();
    let most = b.games.values().max_by_key(|g| within(g, monday))?;
    (all >= 60).then(|| format!("Last week you played {}, most of it {}", long(all as u64), most.name))
}

/// `2 h 5 min`
pub fn long(secs: u64) -> String {
    let minutes = secs / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "under a minute".into(),
        (0, m) => format!("{m} min"),
        (h, _) if h >= 100 => format!("{h} h"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// For the desktop: the days of this week, which one is today, and what was
/// played the most.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Week {
    pub days: [u32; 7],
    pub today: usize,
    pub top: Vec<(String, u32)>,
}

pub fn this_week() -> Week {
    let day = today();
    let monday = day - day % 7;
    let b = BOOK.lock().unwrap();
    let mut top: Vec<_> = b.games.values().map(|g| (g.name.clone(), within(g, monday))).filter(|g| g.1 >= 60).collect();
    top.sort_by_key(|g| std::cmp::Reverse(g.1));
    top.truncate(3);
    Week { days: week(&b, monday), today: (day % 7) as usize, top }
}

/// What Steam counted itself, for some time.
fn steam() -> HashMap<String, u64> {
    static KEPT: Mutex<Option<(Instant, HashMap<String, u64>)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap();
    if kept.as_ref().is_none_or(|k| k.0.elapsed() > Duration::from_secs(120)) {
        *kept = Some((Instant::now(), games::steam_minutes().into_iter().map(|(id, m)| (id, m * 60)).collect()));
    }
    kept.as_ref().map(|k| k.1.clone()).unwrap_or_default()
}

/// How long one was played in all, for the Start menu.
pub fn all_totals() -> HashMap<String, u64> {
    if !on() {
        return HashMap::new();
    }
    let mut all = steam();
    for (id, g) in &BOOK.lock().unwrap().games {
        let e = all.entry(id.clone()).or_default();
        *e = g.total.max(*e);
    }
    all
}

/// For the settings.
pub fn report() -> Value {
    if !on() {
        return Value::Null;
    }
    let day = today();
    let monday = day - day % 7;
    let mut steam = steam();
    let b = BOOK.lock().unwrap();
    let mut all: Vec<_> = b.games.iter().map(|(id, g)| {
        let counted = steam.remove(id).unwrap_or(0);
        (g.last, json!({ "id": id, "name": g.name, "total": long(g.total.max(counted)), "week": within(g, monday), "last": g.last, "own": true }))
    }).collect();
    all.extend(games::all().iter().filter_map(|g| {
        let t = steam.get(&g.id).filter(|t| **t >= 60)?;
        Some((g.played, json!({ "id": g.id, "name": g.name, "total": long(*t), "week": 0, "last": g.played, "own": false })))
    }));
    all.sort_by_key(|g| std::cmp::Reverse(g.0));
    all.truncate(100);
    let days = week(&b, monday);
    let sum = |w: [u32; 7]| w.iter().sum::<u32>() as u64;
    json!({ "days": days, "texts": days.map(|d| long(d as u64)), "today": day % 7, "week": long(sum(days)), "before": long(sum(week(&b, monday - 7))), "games": all.into_iter().map(|a| a.1).collect::<Vec<_>>() })
}

pub fn forget(id: &str) {
    BOOK.lock().unwrap().games.remove(id);
    save();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_adds_up() {
        let mut b = Book::default();
        let (a, c) = (("steam://rungameid/7".to_string(), "A".to_string()), ("exe:c".to_string(), "C".to_string()));
        let monday = 7 * 1000;
        add(&mut b, &a, 3600, monday, 5);
        add(&mut b, &a, 1800, monday + 6, 6);
        add(&mut b, &c, 600, monday + 6, 7);
        add(&mut b, &c, 600, monday + 7, 8);
        assert_eq!(week(&b, monday), [3600, 0, 0, 0, 0, 0, 2400]);
        assert_eq!(week(&b, monday + 7), [600, 0, 0, 0, 0, 0, 0]);
        assert_eq!(summary(&b, monday).unwrap(), "Last week you played 1 h 40 min, most of it A");
        assert_eq!(summary(&b, monday + 14), None, "nothing played, nothing said");
        add(&mut b, &a, 1, monday + 6 + DAYS, 9);
        assert_eq!((b.games[&a.0].days.len(), b.games[&a.0].total), (1, 5401), "old days go, the sum stays");
        let text = serde_json::to_string(&b).unwrap();
        assert_eq!(serde_json::from_str::<Book>(&text).unwrap().games, b.games);
    }

    #[test]
    fn a_week_begins_on_monday() {
        let t = unsafe { GetLocalTime() };
        assert_eq!(today() % 7, (t.wDayOfWeek as u32 + 6) % 7);
    }

    #[test]
    fn names_from_titles() {
        for (from, to) in [("Minecraft 1.21.4 - Singleplayer", "Minecraft"), ("Minecraft* 1.20", "Minecraft"), ("Lunar Client 1.8.9 (abc)", "Lunar Client"), ("7 Days", "7 Days"), ("Osu - x", "Osu")] {
            assert_eq!(plain(from), to);
        }
        assert_eq!([long(20), long(300), long(7200), long(7500), long(500_000)], ["under a minute", "5 min", "2 h", "2 h 5 min", "138 h"]);
    }

    /// Only reads what Steam counted, and names nothing: `cargo test steam_counts -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn steam_counts() {
        let all = games::steam_minutes();
        println!("{} games, {} hours", all.len(), all.values().sum::<u64>() / 60);
        assert!(!all.is_empty());
        println!("now: {:?}", now());
    }
}
