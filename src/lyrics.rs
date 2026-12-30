//! The words of the song that plays, line by line, from lrclib.net. The site
//! learns the name of each song, which is why this is off until asked for.
//! What it answered is kept, so it is asked only once for each.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Result, ensure};
use serde_json::Value;
use windows_core::w;

use crate::{
    config, library,
    media::{self, Track},
    widgets,
};

/// Shown a little early, as reading takes a moment.
const EARLY: f64 = 0.25;
const MOST: usize = 2 << 20;
/// Then a song without words is asked for again.
const AGAIN: Duration = Duration::from_secs(14 * 24 * 3600);

type Lines = Arc<Vec<(f64, String)>>;

#[derive(Default)]
struct Kept {
    song: Option<(String, String)>,
    lines: Lines,
    /// The connection failed; when to try again.
    later: Option<Instant>,
}

static ON: AtomicBool = AtomicBool::new(false);
static ISLAND: AtomicBool = AtomicBool::new(true);
static NOW: LazyLock<Mutex<Kept>> = LazyLock::new(Default::default);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Where the song is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verse {
    /// Counts the lines.
    pub n: usize,
    pub line: String,
    pub next: String,
    /// Seconds until the next one.
    pub left: f64,
}

pub fn configure(c: &config::Lyrics) {
    ISLAND.store(c.island, SeqCst);
    if ON.swap(c.on, SeqCst) && !c.on {
        *NOW.lock().unwrap() = Kept::default();
    }
}

pub fn on() -> bool {
    ON.load(SeqCst)
}

pub fn in_island() -> bool {
    on() && ISLAND.load(SeqCst)
}

/// The line for this moment of a song. Looks for the words when it is a new
/// one, and is silent until they are there.
pub fn of(t: &Track) -> Option<Verse> {
    if !on() || t.title.is_empty() {
        return None;
    }
    let song = (t.title.clone(), t.artist.clone());
    let mut kept = NOW.lock().unwrap();
    let retry = kept.later.is_some_and(|l| l < Instant::now());
    if kept.song.as_ref() != Some(&song) || retry {
        if !BUSY.swap(true, SeqCst) {
            *kept = Kept { song: Some(song), ..Default::default() };
            let t = t.clone();
            std::thread::spawn(move || {
                fetch(&t);
                BUSY.store(false, SeqCst);
                widgets::poke();
            });
        }
        return None;
    }
    at(&kept.lines, t.at())
}

fn at(lines: &[(f64, String)], now: f64) -> Option<Verse> {
    let n = lines.iter().take_while(|l| l.0 <= now + EARLY).count();
    let text = |i: usize| lines.get(i).map(|l| l.1.clone()).unwrap_or_default();
    if lines.is_empty() {
        return None;
    }
    let left = lines.get(n).map_or(f64::MAX, |l| (l.0 - EARLY - now).max(0.0));
    Some(Verse { n, line: n.checked_sub(1).map(text).unwrap_or_default(), next: text(n), left })
}

fn fetch(t: &Track) {
    let file = place(&t.title, &t.artist);
    if let Some(lines) = saved(&file) {
        return put(t, lines, false);
    }
    // Whoever skips through songs does not want the words of each.
    std::thread::sleep(Duration::from_millis(900));
    if media::now().is_none_or(|n| (&n.title, &n.artist) != (&t.title, &t.artist)) {
        // Asked again for the one that plays now.
        NOW.lock().unwrap().song = None;
        return;
    }
    match ask(&t.title, &t.artist, t.length) {
        Ok(lines) => {
            if let Err(e) = keep(&file, &lines) {
                log::debug!("lyrics: {e:#}");
            }
            put(t, lines, false);
        }
        Err(e) => {
            log::debug!("lyrics: {e:#}");
            put(t, Vec::new(), true);
        }
    }
}

fn put(t: &Track, lines: Vec<(f64, String)>, failed: bool) {
    let mut kept = NOW.lock().unwrap();
    if kept.song.as_ref().is_some_and(|s| (&s.0, &s.1) == (&t.title, &t.artist)) {
        kept.lines = Arc::new(lines);
        kept.later = failed.then(|| Instant::now() + Duration::from_secs(60));
    }
}

fn place(title: &str, artist: &str) -> PathBuf {
    let mut h = DefaultHasher::new();
    (title, artist).hash(&mut h);
    config::local_dir().join("lyrics").join(format!("{:016x}.json", h.finish()))
}

fn saved(file: &PathBuf) -> Option<Vec<(f64, String)>> {
    let lines: Vec<(f64, String)> = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let old = || SystemTime::now().duration_since(file.metadata().ok()?.modified().ok()?).ok();
    (!lines.is_empty() || old().is_some_and(|o| o < AGAIN)).then_some(lines)
}

fn keep(file: &PathBuf, lines: &[(f64, String)]) -> Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(std::fs::write(file, serde_json::to_vec(lines)?)?)
}

/// For a link.
fn safe(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Titles from videos say more than the name of the song.
fn tidy(title: &str, artist: &str) -> (String, String) {
    const EXTRA: [&str; 11] = ["official", "video", "audio", "lyric", "visuali", "remaster", "hd", "4k", "hq", "feat", "ft."];
    let mut name = String::new();
    let mut rest = title;
    while let Some(i) = rest.find(['(', '[']) {
        let Some(end) = rest[i..].find([')', ']']).map(|e| i + e + 1) else { break };
        let inside = rest[i + 1..end - 1].to_lowercase();
        name += &rest[..i];
        if !EXTRA.iter().any(|e| inside.contains(e)) {
            name += &rest[i..end];
        }
        rest = &rest[end..];
    }
    name += rest;
    let artist = artist.trim_end_matches(" - Topic").trim_end_matches("VEVO").trim();
    let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    match name.split_once(" - ") {
        // `Artist - Song`, by a channel that may be called anything.
        Some((a, n)) if !n.to_lowercase().contains("remaster") && !n.trim().is_empty() => (one(n), one(a)),
        Some((n, _)) => (one(n), one(artist)),
        None => (one(&name), one(artist)),
    }
}

/// `None` if there is none like that.
fn get(path: &str) -> Result<Option<Value>> {
    let mut body = Vec::new();
    let done = library::get(w!("lrclib.net"), path, |part| {
        ensure!(body.len() + part.len() <= MOST, "too much");
        body.extend_from_slice(part);
        Ok(())
    });
    match done {
        Ok(_) => Ok(serde_json::from_slice(&body)?),
        Err(e) if format!("{e}").ends_with("error 404") => Ok(None),
        Err(e) => Err(e),
    }
}

fn ask(title: &str, artist: &str, length: f64) -> Result<Vec<(f64, String)>> {
    let (name, by) = tidy(title, artist);
    let link = format!("track_name={}&artist_name={}", safe(&name), safe(&by));
    let found = get(&format!("/api/search?{link}"))?;
    let lines = found.as_ref().and_then(Value::as_array).and_then(|a| best(a, length)).unwrap_or_default();
    Ok(lines)
}

/// The one that is as long as the song: others have another beginning.
fn best(all: &[Value], length: f64) -> Option<Vec<(f64, String)>> {
    let off = |v: &Value| if length > 0.0 { (v["duration"].as_f64().unwrap_or(0.0) - length).abs() } else { 0.0 };
    let good = all.iter().filter(|v| off(v) <= 4.0).filter_map(|v| Some((off(v), lrc(v["syncedLyrics"].as_str()?)))).filter(|v| !v.1.is_empty());
    good.min_by(|a, b| a.0.total_cmp(&b.0)).map(|b| b.1)
}

/// Lines like `[01:02.50]Words`, some with more than one time.
fn lrc(text: &str) -> Vec<(f64, String)> {
    let mut all = Vec::new();
    for line in text.lines().take(2000) {
        let (mut rest, mut times) = (line.trim(), Vec::new());
        while let Some((stamp, more)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let time = stamp.split_once(':').and_then(|(m, s)| Some(m.parse::<u32>().ok()? as f64 * 60.0 + s.parse::<f64>().ok().filter(|s| (0.0..60.0).contains(s))?));
            let Some(time) = time else { break };
            times.push(time);
            rest = more.trim_start();
        }
        let words: String = rest.chars().filter(|c| !c.is_control()).take(200).collect();
        all.extend(times.into_iter().map(|t| (t, words.trim().to_string())));
    }
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lines_come_in_time() {
        let l = lrc("[ar:Somebody]\n[00:10.00]One\n[00:12.50][00:20.00]Two\n\n[00:15.00]\nnothing");
        assert_eq!(l, [(10.0, "One".into()), (12.5, "Two".into()), (15.0, String::new()), (20.0, "Two".to_string())]);
        let v = |t| at(&l, t).map(|v| (v.line, v.next));
        assert_eq!(v(0.0), Some((String::new(), "One".into())));
        assert_eq!(v(10.0), Some(("One".into(), "Two".into())));
        assert_eq!(v(16.0), Some((String::new(), "Two".into())));
        assert_eq!(v(25.0), Some(("Two".into(), String::new())), "the last one stays");
        assert_eq!(at(&[], 3.0), None);
        assert!((at(&l, 10.0).unwrap().left - (12.5 - EARLY - 10.0)).abs() < 1e-9);
    }

    #[test]
    fn titles_of_videos() {
        for ((t, a), to) in [
            (("Weightless", "Marconi Union"), ("Weightless", "Marconi Union")),
            (("Some Band - A Song (Official Video) [4K]", "SomeBandVEVO"), ("A Song", "Some Band")),
            (("A Song (Live)", "Some Band - Topic"), ("A Song (Live)", "Some Band")),
            (("A Song - 2011 Remaster", "Some Band"), ("A Song", "Some Band")),
            (("Half (open", "X"), ("Half (open", "X")),
        ] {
            assert_eq!(tidy(t, a), (to.0.to_string(), to.1.to_string()));
        }
        assert_eq!(safe("a b&\u{e9}"), "a%20b%26%C3%A9");
    }

    #[test]
    fn only_one_of_the_same_length() {
        let song = |d: f64, t: &str| json!({ "duration": d, "syncedLyrics": t });
        let all = [song(300.0, "[00:01.00]Long"), json!({ "duration": 200.0, "syncedLyrics": null }), song(203.0, "[00:01.00]Near"), song(200.5, "[00:01.00]Best")];
        assert_eq!(best(&all, 200.0).unwrap()[0].1, "Best");
        assert_eq!(best(&all, 100.0), None);
    }

    /// Asks the site for one well-known song and prints only numbers.
    #[test]
    #[ignore]
    fn asks_the_site() {
        let l = ask("Bohemian Rhapsody - Remastered 2011", "Queen", 354.0).unwrap();
        println!("{} lines, from {:.1} to {:.1} s", l.len(), l[0].0, l.last().unwrap().0);
        assert!(l.len() > 20);
        assert!(ask("no song has this name qzx", "nobody qzx", 10.0).unwrap().is_empty());
    }
}
