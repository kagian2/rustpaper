//! Installed games, from the files and registry keys that Steam, Epic, GOG
//! and Ubisoft leave on this PC. Nothing is asked over the network.
//!
//! None of these formats is promised by anybody, so whatever does not look as
//! expected is left out. Games always start through their launcher, never by
//! their own file, so that copy protection and anti-cheat start as usual.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use image::{RgbaImage, imageops};
use windows::Win32::{
    Foundation::{ERROR_SUCCESS, FILETIME},
    System::{Registry::*, Threading::*},
};
use windows_core::{HSTRING, PWSTR};

use crate::{
    config, dock,
    icons::{self, Icon},
    platform, start,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Game {
    /// What starts it: a link for its launcher, or `gog:` and a number.
    pub id: String,
    pub name: String,
    /// In lower case with a `\` at the end, or empty.
    pub folder: String,
    /// A file with its icon, or empty.
    pub icon: String,
    /// In seconds since 1970, or 0.
    pub played: u64,
}

const STEAM: &str = "steam://rungameid/";
const EPIC: &str = "com.epicgames.launcher://apps/";
const EPIC_END: &str = "?action=launch&silent=true";
const UBISOFT: &str = "uplay://launch/";
/// Not a link: that of GOG only shows a game and does not start it.
const GOG: &str = "gog:";

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
/// No file of theirs comes near this.
const MOST: u64 = 1 << 20;
const PICTURE: u64 = 12 << 20;

fn number(text: &str) -> Option<&str> {
    ((1..=20).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())).then_some(text)
}

/// A name inside a link: nothing that could end it or add to it.
fn word(text: &str) -> Option<&str> {
    let fits = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
    ((1..=100).contains(&text.len()) && text.bytes().all(fits)).then_some(text)
}

/// Where a game is from. `None` for anything that is not the id of a game.
pub fn store(id: &str) -> Option<&'static str> {
    if let Some(n) = id.strip_prefix(STEAM) {
        return number(n).map(|_| "Steam");
    }
    if let Some(n) = id.strip_prefix(GOG) {
        return number(n).map(|_| "GOG");
    }
    if let Some(n) = id.strip_prefix(UBISOFT) {
        return number(n.strip_suffix("/0")?).map(|_| "Ubisoft");
    }
    let parts = id.strip_prefix(EPIC)?.strip_suffix(EPIC_END)?;
    parts.split("%3A").all(|p| word(p).is_some()).then_some("Epic")
}

pub fn is(id: &str) -> bool {
    store(id).is_some()
}

// ---- What is there now

static ON: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
/// Counts up with every new list.
static VERSION: AtomicU32 = AtomicU32::new(0);
/// The list, and what the folders looked like when it was made.
static ALL: Mutex<(u64, Option<Arc<Vec<Game>>>)> = Mutex::new((0, None));

pub fn all() -> Arc<Vec<Game>> {
    ALL.lock().unwrap().1.clone().unwrap_or_default()
}

pub fn find(id: &str) -> Option<Game> {
    all().iter().find(|g| g.id == id).cloned()
}

/// The game that has this program, a path in lower case.
pub fn with(path: &str) -> Option<Game> {
    all().iter().find(|g| !g.folder.is_empty() && path.starts_with(&g.folder)).cloned()
}

/// How many minutes each game was played, as Steam counted them on this PC.
pub fn steam_minutes() -> HashMap<String, u64> {
    let mut out = HashMap::new();
    let Some(users) = platform::steam_path().and_then(|s| std::fs::read_dir(s.join("userdata")).ok()) else { return out };
    for u in users.flatten().take(20) {
        let Some(text) = small(&u.path().join(r"config\localconfig.vdf"), PICTURE) else { continue };
        for (n, m) in minutes(&String::from_utf8_lossy(&text)) {
            let e = out.entry(format!("{STEAM}{n}")).or_default();
            *e = m.max(*e);
        }
    }
    out
}

/// Only the numbers wanted from a file that also holds all kinds of others.
fn minutes(text: &str) -> Vec<(String, u64)> {
    let (mut out, mut last, mut open) = (Vec::new(), String::new(), String::new());
    for line in text.lines() {
        let words: Vec<&str> = line.trim().split('"').filter(|w| !w.trim().is_empty()).collect();
        match words[..] {
            [one] if one != "{" && one != "}" => last = one.into(),
            ["{"] => open = std::mem::take(&mut last),
            ["}"] => open.clear(),
            [name, m] if name.eq_ignore_ascii_case("Playtime") && number(&open).is_some() => out.extend(m.parse().ok().map(|m| (open.clone(), m))),
            _ => {}
        }
    }
    out
}

/// The list, if it is a newer one than was seen before.
pub fn news(seen: &mut u32) -> Option<Arc<Vec<Game>>> {
    let now = VERSION.load(SeqCst);
    (std::mem::replace(seen, now) != now).then(all)
}

fn put(stamp: u64, new: Vec<Game>) {
    {
        let mut all = ALL.lock().unwrap();
        // Switched off in the meantime.
        let (stamp, new) = if ON.load(SeqCst) { (stamp, new) } else { (0, Vec::new()) };
        all.0 = stamp;
        if all.1.as_ref().map_or(new.is_empty(), |a| **a == new) {
            return;
        }
        all.1 = Some(Arc::new(new));
        VERSION.fetch_add(1, SeqCst);
    }
    start::wake();
    dock::wake();
}

/// `used` when there is somebody to show them.
pub fn configure(on: bool, used: bool) {
    match (ON.swap(on, SeqCst), on) {
        (true, false) => put(0, Vec::new()),
        (false, true) if used => look(),
        _ => {}
    }
}

/// See whether games came or went, on a thread of its own: a disk may have to
/// wake up first. Only reads the dates of files when nothing changed.
pub fn look() {
    if !ON.load(SeqCst) || BUSY.swap(true, SeqCst) {
        return;
    }
    crate::load::spawn(|| {
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        let began = std::time::Instant::now();
        let steam = platform::steam_path();
        let epic = PathBuf::from(std::env::var("ProgramData").unwrap_or(r"C:\ProgramData".into())).join(r"Epic\EpicGamesLauncher\Data\Manifests");
        let there = There::look(steam.as_deref(), &epic);
        let stamp = there.stamp();
        if stamp != ALL.lock().unwrap().0 {
            let new = there.read(&log());
            log::debug!("{} games, read in {:?}", new.len(), began.elapsed());
            put(stamp, new);
        }
        BUSY.store(false, SeqCst);
    });
}

/// The files and keys there are, with the times they changed.
#[derive(Hash, Default)]
struct There {
    steam: Vec<(PathBuf, u64)>,
    epic: Vec<(PathBuf, u64)>,
    gog: Vec<(String, u64)>,
    ubisoft: Vec<(String, u64)>,
}

const GOG_KEY: &str = r"SOFTWARE\GOG.com\Games";
const UBISOFT_KEY: &str = r"SOFTWARE\Ubisoft\Launcher\Installs";

impl There {
    fn look(steam: Option<&Path>, epic: &Path) -> Self {
        let libraries = steam.map(libraries).unwrap_or_default();
        Self {
            steam: libraries.iter().flat_map(|l| files(&l.join("steamapps"), "appmanifest_", ".acf")).collect(),
            epic: files(epic, "", ".item"),
            // They start through Galaxy, so without it there are none.
            gog: if galaxy().is_some() { keys(GOG_KEY) } else { Vec::new() },
            ubisoft: keys(UBISOFT_KEY),
        }
    }

    /// 0 means that nobody looked yet.
    fn stamp(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish().max(1)
    }

    fn read(&self, log: &HashMap<String, u64>) -> Vec<Game> {
        let text = |f: &(PathBuf, u64)| small(&f.0, MOST);
        let mut all: Vec<Game> = Vec::new();
        all.extend(self.steam.iter().filter_map(|f| steam(&String::from_utf8_lossy(&text(f)?), f.0.parent()?)).map(|(n, mut g)| {
            // Steam registers each game with Windows, along with its icon.
            g.icon = value(&format!(r"{UNINSTALL}\Steam App {n}"), "DisplayIcon", false).map(icon_file).unwrap_or_default();
            g
        }));
        all.extend(self.epic.iter().filter_map(|f| epic(&text(f)?)));
        all.extend(self.gog.iter().filter_map(|k| gog(&k.0, |v| value(&format!(r"{GOG_KEY}\{}", k.0), v, true))));
        all.extend(self.ubisoft.iter().filter_map(|k| {
            let entry = |v: &str| value(&format!(r"{UNINSTALL}\Uplay Install {}", k.0), v, true);
            ubisoft(&k.0, &entry("DisplayName")?, value(&format!(r"{UBISOFT_KEY}\{}", k.0), "InstallDir", true), entry("DisplayIcon"))
        }));
        for g in &mut all {
            g.played = g.played.max(log.get(&g.id).copied().unwrap_or(0));
        }
        arrange(all)
    }
}

/// Last played first, then by name, and each only once.
fn arrange(mut all: Vec<Game>) -> Vec<Game> {
    all.sort_by_cached_key(|g| (std::cmp::Reverse(g.played), g.name.to_lowercase(), g.id.clone()));
    let mut seen = std::collections::HashSet::new();
    all.retain(|g| seen.insert(g.id.clone()));
    all
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn files(dir: &Path, start: &str, end: &str) -> Vec<(PathBuf, u64)> {
    let named = |f: &std::fs::DirEntry| f.file_name().to_str().is_some_and(|n| n.starts_with(start) && n.ends_with(end));
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(named).take(5000);
    let mut all: Vec<_> = all.filter_map(|f| Some((f.path(), f.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64))).collect();
    all.sort();
    all
}

/// A file that is no larger than it should be.
fn small(file: &Path, most: u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    std::fs::File::open(file).ok()?.take(most + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= most).then_some(data)
}

/// As people write it.
fn title(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control() && !matches!(c, '\u{2122}' | '\u{ae}' | '\u{a9}')).take(120).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

/// A folder that can only belong to one game; empty for all others. Folders
/// on other PCs are left alone: asking for them would tell who asks.
fn folder(path: &str) -> String {
    let p = path.trim().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let mut parts = p.split('\\');
    let drive = parts.next().is_some_and(|d| d.len() == 2 && d.ends_with(':') && d.as_bytes()[0].is_ascii_alphabetic());
    let rest: Vec<&str> = parts.collect();
    let shared = ["windows", "users", "program files", "program files (x86)", "programdata", "games"];
    let own = match rest[..] {
        [] => false,
        [one] => !shared.contains(&one),
        _ => rest[0] != "windows",
    };
    let odd = rest.iter().any(|r| r.is_empty() || r.trim_matches('.').is_empty() || r.contains([':', '"', '*', '?', '<', '>', '|']));
    if drive && own && !odd { p + "\\" } else { String::new() }
}

/// `C:\a.exe,0` is a way to name an icon, too.
fn icon_file(path: String) -> String {
    let path = path.trim().trim_matches('"');
    let path = path.rsplit_once(',').filter(|p| p.1.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit())).map_or(path, |p| p.0);
    let path = path.trim_matches('"').replace('/', "\\");
    if folder(&path).is_empty() { String::new() } else { path }
}

// ---- Steam

/// Steam's own text format: what each name stands for, with the names around
/// it, like `appstate/name`. `None` if it is something else.
fn vdf(text: &str) -> Option<Vec<(String, String)>> {
    const DEEP: usize = 8;
    const LONG: usize = 128;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut around: Vec<String> = Vec::new();
    let mut name: Option<String> = None;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        let word = match c {
            _ if c.is_whitespace() => continue,
            '/' if chars.peek() == Some(&'/') => {
                chars.by_ref().find(|c| *c == '\n');
                continue;
            }
            '{' => {
                let n = name.take()?;
                if around.len() == DEEP || n.len() > LONG {
                    return None;
                }
                around.push(n.to_lowercase());
                continue;
            }
            '}' => {
                around.pop().filter(|_| name.is_none())?;
                continue;
            }
            '"' => {
                let mut word = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            'n' => word.push('\n'),
                            't' => word.push('\t'),
                            c => word.push(c),
                        },
                        c => word.push(c),
                    }
                }
                word
            }
            c => {
                let mut word = c.to_string();
                while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !matches!(c, '"' | '{' | '}')) {
                    word.push(c);
                }
                word
            }
        };
        match name.take() {
            None => name = Some(word),
            Some(n) => {
                if n.len() > LONG || out.len() == 20_000 {
                    return None;
                }
                out.push((around.iter().map(|a| format!("{a}/")).collect::<String>() + &n.to_lowercase(), word));
            }
        }
    }
    (around.is_empty() && name.is_none()).then_some(out)
}

/// The folders with what Steam installed, and what it is loading.
pub fn steam_folders() -> Vec<PathBuf> {
    platform::steam_path().map(|s| libraries(&s)).unwrap_or_default().into_iter().map(|l| l.join("steamapps")).collect()
}

/// Every folder Steam keeps games in.
fn libraries(steam: &Path) -> Vec<PathBuf> {
    let mut all = vec![steam.to_path_buf()];
    let list = ["config", "steamapps"].iter().find_map(|d| small(&steam.join(d).join("libraryfolders.vdf"), MOST));
    let list = list.and_then(|t| vdf(&String::from_utf8_lossy(&t))).unwrap_or_default();
    for (name, path) in list {
        // Long ago the folder stood right behind its number.
        let Some(n) = name.strip_prefix("libraryfolders/") else { continue };
        let drive = path.as_bytes().get(1..3).is_some_and(|b| b == b":\\" || b == b":/");
        if drive && number(n.strip_suffix("/path").unwrap_or(n)).is_some() {
            all.push(path.into());
        }
    }
    // The first one is in the list as well, often written in another way.
    let mut seen = Vec::new();
    all.retain(|p| {
        let plain = p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
        !seen.contains(&plain) && seen.len() < 64 && { seen.push(plain); true }
    });
    all
}

/// Steam also lists things that are no games.
fn is_tool(number: &str, name: &str) -> bool {
    // What games share, and Wallpaper Engine.
    ["228980", "431960"].contains(&number)
        || ["Proton ", "Steam Linux Runtime", "Steamworks "].iter().any(|t| name.starts_with(t))
        || [" Dedicated Server", " SDK"].iter().any(|t| name.ends_with(t))
}

/// A game and its number, from its `appmanifest` in the folder `apps`.
fn steam(text: &str, apps: &Path) -> Option<(String, Game)> {
    let all = vdf(text)?;
    let get = |n: &str| all.iter().find(|a| a.0.strip_prefix("appstate/") == Some(n)).map(|a| a.1.as_str());
    let (n, name) = (number(get("appid")?)?, title(get("name")?)?);
    // 4 is for fully installed; it stays while an update waits.
    let whole = get("stateflags").and_then(|s| s.parse::<u32>().ok()).is_none_or(|s| s & 4 != 0);
    if !whole || is_tool(n, &name) {
        return None;
    }
    let dir = get("installdir").filter(|d| !d.is_empty() && !d.contains(['\\', '/']));
    let folder = dir.map(|d| folder(&apps.join("common").join(d).to_string_lossy())).unwrap_or_default();
    let played = get("lastplayed").and_then(|t| t.parse().ok()).unwrap_or(0);
    Some((n.into(), Game { id: format!("{STEAM}{n}"), name, folder, played, ..Default::default() }))
}

// ---- Epic, GOG and Ubisoft

/// A game from one of Epic's `.item` files.
fn epic(text: &[u8]) -> Option<Game> {
    let v: serde_json::Value = serde_json::from_slice(text).ok()?;
    let get = |n: &str| v[n].as_str().unwrap_or("");
    let app = word(get("AppName"))?;
    let kinds = v["AppCategories"].as_array();
    let game = kinds.is_none_or(|k| k.iter().any(|k| k.as_str().is_some_and(|k| k.eq_ignore_ascii_case("games"))));
    let main = get("MainGameAppName");
    if !game || v["bIsIncompleteInstall"] == true || v["bIsApplication"] == false || !main.is_empty() && main != app {
        return None;
    }
    // Newer launchers want all three to tell games apart.
    let whole = word(get("CatalogNamespace")).zip(word(get("CatalogItemId")));
    let link = whole.map_or(app.to_string(), |(n, i)| format!("{n}%3A{i}%3A{app}"));
    let at = folder(get("InstallLocation"));
    let exe = get("LaunchExecutable").replace('/', "\\");
    let icon = if at.is_empty() || exe.is_empty() || exe.contains("..") { String::new() } else { icon_file(format!("{at}{}", exe.trim_start_matches('\\'))) };
    Some(Game { id: format!("{EPIC}{link}{EPIC_END}"), name: title(get("DisplayName"))?, folder: at, icon, played: 0 })
}

/// A game from its key in the registry.
fn gog(n: &str, get: impl Fn(&str) -> Option<String>) -> Option<Game> {
    let n = number(n)?;
    // Extras belong to a game.
    if get("dependsOn").is_some_and(|d| !d.trim().is_empty()) {
        return None;
    }
    let icon = get("exe").map(icon_file).unwrap_or_default();
    Some(Game { id: format!("{GOG}{n}"), name: title(&get("gameName")?)?, folder: folder(&get("path").unwrap_or_default()), icon, played: 0 })
}

fn ubisoft(n: &str, name: &str, dir: Option<String>, icon: Option<String>) -> Option<Game> {
    let n = number(n)?;
    let folder = folder(&dir.unwrap_or_default());
    Some(Game { id: format!("{UBISOFT}{n}/0"), name: title(name)?, folder, icon: icon.map(icon_file).unwrap_or_default(), played: 0 })
}

/// GOG's launcher.
fn galaxy() -> Option<PathBuf> {
    let dir = value(r"SOFTWARE\GOG.com\GalaxyClient\paths", "client", true)?;
    Some(PathBuf::from(dir).join("GalaxyClient.exe")).filter(|f| f.is_file())
}

/// Program and arguments that start a game which has no link for that, as in
/// the shortcuts GOG makes.
pub fn command(id: &str) -> Option<(String, String)> {
    let n = number(id.strip_prefix(GOG)?)?;
    let at = find(id)?.folder;
    let path = if at.is_empty() { String::new() } else { format!(" /path=\"{}\"", at.trim_end_matches('\\')) };
    Some((galaxy()?.to_string_lossy().into_owned(), format!("/command=runGame /gameId={n}{path}")))
}

// ---- The registry

/// The keys in a key of the 32-bit part, and when each changed.
fn keys(path: &str) -> Vec<(String, u64)> {
    let mut all = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(path), None, KEY_READ | KEY_WOW64_32KEY, &mut key) != ERROR_SUCCESS {
            return all;
        }
        for i in 0..5000 {
            let (mut name, mut n, mut time) = ([0u16; 256], 256, FILETIME::default());
            if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, Some(&mut time)) != ERROR_SUCCESS {
                break;
            }
            all.push((String::from_utf16_lossy(&name[..n as usize]), (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64));
        }
        let _ = RegCloseKey(key);
    }
    all
}

fn value(path: &str, name: &str, half: bool) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    let view = if half { RRF_SUBKEY_WOW6432KEY } else { RRF_SUBKEY_WOW6464KEY };
    let (path, name) = (HSTRING::from(path), HSTRING::from(name));
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &path, &name, RRF_RT_REG_SZ | view, None, Some(buf.as_mut_ptr() as _), Some(&mut size)) };
    let end = buf.iter().position(|c| *c == 0)?;
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..end]))
}

// ---- When they were played

/// Only Steam says when a game was played, so keep in mind what was started
/// from here.
fn log_file() -> PathBuf {
    config::local_dir().join("games.json")
}

fn log() -> HashMap<String, u64> {
    small(&log_file(), MOST).and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default()
}

/// A game was started just now.
pub fn started(id: &str) {
    if !is(id) || platform::tested() {
        return;
    }
    let mut all = log();
    all.insert(id.into(), seconds(SystemTime::now()));
    if all.len() > 500
        && let Some(old) = all.iter().min_by_key(|a| a.1).map(|a| a.0.clone())
    {
        all.remove(&old);
    }
    if let Err(e) = serde_json::to_vec(&all).map_err(anyhow::Error::from).and_then(|t| Ok(std::fs::write(log_file(), t)?)) {
        log::debug!("games: {e:#}");
    }
    // The order is another one now.
    ALL.lock().unwrap().0 = 0;
}

// ---- Pictures

/// Pictures of a game in Steam's own store of them, best first. Where they
/// lie changed twice so far: `<n>_name.jpg`, `<n>\name.jpg` and
/// `<n>\<hash>\name.jpg`.
fn art(cache: &Path, n: &str) -> Vec<PathBuf> {
    let rank = |f: &Path| {
        let name = f.file_name()?.to_str()?.to_lowercase();
        let name = name.strip_prefix(&format!("{n}_")).unwrap_or(&name);
        name.ends_with(".jpg").then_some(())?;
        ["library_600x900", "library_capsule", "library_header", "header"].iter().position(|k| name.starts_with(k))
    };
    let within = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().take(200).map(|f| f.path()).collect::<Vec<_>>();
    let own = within(&cache.join(n));
    let mut all: Vec<PathBuf> = own.iter().filter(|p| p.is_dir()).flat_map(|p| within(p)).collect();
    all.extend(own);
    all.extend(["library_600x900", "header"].iter().map(|k| cache.join(format!("{n}_{k}.jpg"))).filter(|f| f.is_file()));
    let mut all: Vec<_> = all.into_iter().filter_map(|f| Some((rank(&f)?, f))).collect();
    // Of two the newer one: Steam keeps the old for a while.
    all.sort_by_cached_key(|(r, f)| (*r, std::cmp::Reverse(f.metadata().and_then(|m| m.modified()).ok())));
    all.into_iter().map(|a| a.1).collect()
}

fn art_of(id: &str) -> Vec<PathBuf> {
    let n = id.strip_prefix(STEAM).and_then(number);
    n.zip(platform::steam_path()).map(|(n, s)| art(&s.join(r"appcache\librarycache"), n)).unwrap_or_default()
}

fn picture(file: &Path) -> Result<RgbaImage> {
    let data = small(file, PICTURE).context("too large")?;
    let mut r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
    let mut most = image::Limits::default();
    (most.max_image_width, most.max_image_height, most.max_alloc) = (Some(4096), Some(4096), Some(96 << 20));
    r.limits(most);
    let p = r.decode()?.into_rgba8();
    ensure!(p.width() > 15 && p.height() > 15, "too small");
    Ok(p)
}

/// The middle of a picture, so that it fills `w` by `h`.
fn fill(p: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let (pw, ph) = (p.width() as u64, p.height() as u64);
    let cw = (ph * w as u64 / h as u64).clamp(1, pw) as u32;
    let ch = (pw * h as u64 / w as u64).clamp(1, ph) as u32;
    let part = imageops::crop_imm(p, (p.width() - cw) / 2, (p.height() - ch) / 2, cw, ch).to_image();
    imageops::resize(&part, w, h, imageops::FilterType::CatmullRom)
}

/// An upright cover. A wide picture stands whole in front of its own colors.
fn upright(p: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    if p.height() > p.width() {
        return fill(p, w, h);
    }
    let faint = imageops::resize(p, 4, 6, imageops::FilterType::Triangle);
    let mut out = imageops::resize(&faint, w, h, imageops::FilterType::CatmullRom);
    out.pixels_mut().for_each(|p| p.0 = [p[0] / 2, p[1] / 2, p[2] / 2, 255]);
    let tall = (p.height() as u64 * w as u64 / p.width() as u64).max(1) as u32;
    imageops::overlay(&mut out, &imageops::resize(p, w, tall, imageops::FilterType::CatmullRom), 0, (h as i64 - tall as i64) / 2);
    out
}

fn icon_from(p: RgbaImage) -> Icon {
    let (w, h) = p.dimensions();
    let mut px = p.into_raw();
    for [r, g, b, a] in px.as_chunks_mut::<4>().0 {
        let of = |c: u8| ((c as u32 * *a as u32 + 127) / 255) as u8;
        (*r, *g, *b) = (of(*b), of(*g), of(*r));
    }
    Icon { px, w, h }
}

/// The cover of a game, two thirds as wide as `h` is tall. Without one, its
/// icon in the middle of nothing.
pub fn cover(id: &str, h: i32) -> Result<Icon> {
    let h = h.clamp(48, 1024) as u32;
    let w = h * 2 / 3;
    if let Some(p) = art_of(id).iter().find_map(|f| picture(f).ok()) {
        return Ok(icon_from(upright(&p, w, h)));
    }
    let i = icons::trim(icon(id, (h / 3) as i32)?);
    let size = h / 3;
    let mut out = vec![0u8; (w * h * 4) as usize];
    let (left, top) = ((w - size) / 2, (h - size) / 2);
    let from = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(i.w, i.h, i.px).context("bad icon")?;
    let from = if (i.w, i.h) == (size, size) { from } else { imageops::resize(&from, size, size, imageops::FilterType::CatmullRom) };
    for (y, row) in from.as_raw().chunks_exact(size as usize * 4).enumerate() {
        let at = ((top as usize + y) * w as usize + left as usize) * 4;
        out[at..at + row.len()].copy_from_slice(row);
    }
    Ok(Icon { px: out, w, h })
}

/// The largest program right in a folder, which most often is the game.
fn largest(dir: &str) -> Option<String> {
    let all = std::fs::read_dir(dir).ok()?.flatten().take(1000).filter(|f| f.path().extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")));
    let best = all.filter_map(|f| Some((f.metadata().ok()?.len(), f.path()))).max()?;
    Some(best.1.to_string_lossy().into_owned())
}

/// A square icon.
pub fn icon(id: &str, size: i32) -> Result<Icon> {
    let g = find(id).context("no such game")?;
    // Windows would show a blank page for a file that is gone.
    let from = |f: &str| if !f.is_empty() && Path::new(f).is_file() { icons::load(f, size).ok() } else { None };
    if let Some(i) = from(&g.icon).or_else(|| from(&largest(&g.folder)?)) {
        return Ok(i);
    }
    let p = art_of(id).iter().find_map(|f| picture(f).ok()).context("no picture")?;
    let size = size.clamp(16, 512) as u32;
    Ok(icon_from(fill(&p, size, size)))
}

/// Whether a program of the Start menu is this game: Steam and others put
/// their games there too.
pub fn same(game: &(String, String), program: &(String, String)) -> bool {
    let plain = |n: &str| n.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    program.1.strip_prefix(r"shell:AppsFolder\") == Some(&game.1) || {
        let p = plain(&game.0);
        !p.is_empty() && p == plain(&program.0)
    }
}

/// Made-up games, with covers that Steam has here for some others.
#[cfg(test)]
pub fn examples() -> Vec<Game> {
    let names = [
        "Tin Robots 2", "Paper Boats", "The Long Road to the Lighthouse: Definitive Edition", "Fern", "Counterweights: Global Assembly", "PLAYERUNKNOWNS ISLANDS",
        "Sand Ship", "Moss & Fern", "A Short Walk", "Orbit Mechanic Simulator 2026", "Glasshouse", "Dark Harbour III", "Under Ice",
    ];
    let cache = platform::steam_path().unwrap_or_default().join(r"appcache\librarycache");
    let mut ids: Vec<String> = std::fs::read_dir(cache).into_iter().flatten().flatten().filter_map(|f| f.file_name().into_string().ok()).filter(|n| number(n).is_some()).collect();
    ids.sort();
    let mut ids = ids.into_iter();
    let all = names.iter().enumerate().map(|(i, n)| {
        let id = if i % 5 == 3 { None } else { ids.next() };
        let notepad = r"C:\Windows\System32\notepad.exe".to_string();
        let folder = r"c:\windows\system32\".to_string();
        Game { id: id.map_or(format!("{GOG}{i}"), |n| format!("{STEAM}{n}")), name: n.to_string(), folder, icon: notepad, played: 0 }
    });
    let all: Vec<Game> = all.collect();
    ON.store(true, SeqCst);
    put(1, all.clone());
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
"AppState"
{
	"appid"		"1234560"
	"universe"		"1"
	"name"		"Tin Robots™ 2"
	"StateFlags"		"4"
	"installdir"		"Tin Robots 2"
	"LastPlayed"		"1700000000"
	"UserConfig"
	{
		"name"		"not this"
	}
}
"#;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rustpaper-games-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn reads_steams_text() {
        let all = vdf("\"A\" { b \"x \\\"y\\\" \\\\z\" // no\n \"C\" { \"D\" \"1\" } }").unwrap();
        assert_eq!(all, [("a/b".to_string(), "x \"y\" \\z".to_string()), ("a/c/d".into(), "1".into())]);
        for bad in ["\"a", "\"a\" {", "}", "{", "\"a\" \"b", "\"a\" \"b\" \"c\"", "\"a\\", "/"] {
            assert_eq!(vdf(bad), None, "{bad}");
        }
        assert_eq!(vdf(&"\"a\" {".repeat(100_000)), None);
        assert_eq!(vdf(&format!("\"{}\" \"b\"", "a".repeat(999))), None);
        assert_eq!(vdf("").unwrap().len(), 0);
    }

    #[test]
    fn reads_a_game_of_steam() {
        let apps = Path::new(r"D:\Steam Library\steamapps");
        let (n, g) = steam(MANIFEST, apps).unwrap();
        assert_eq!((n.as_str(), g.id.as_str(), g.name.as_str(), g.played), ("1234560", "steam://rungameid/1234560", "Tin Robots 2", 1_700_000_000));
        assert_eq!(g.folder, r"d:\steam library\steamapps\common\tin robots 2\");
        assert!(steam(&MANIFEST.replace("\"4\"", "\"1026\""), apps).is_none());
        assert!(steam(&MANIFEST.replace("\"4\"", "\"6\""), apps).is_some());
        assert!(steam(&MANIFEST.replace("1234560", "12 /x"), apps).is_none());
        assert!(steam(&MANIFEST.replace("1234560", "228980"), apps).is_none());
        assert!(steam(&MANIFEST.replace("Tin Robots™ 2", "Proton 9.0"), apps).is_none());
        // One that wants out of its folder starts, but matches no window.
        assert_eq!(steam(&MANIFEST.replace("\"Tin Robots 2\"", "\"..\\\\..\""), apps).unwrap().1.folder, "");
        assert_eq!(steam(&MANIFEST.replace("\"Tin Robots 2\"", "\"..\""), apps).unwrap().1.folder, "");
    }

    #[test]
    fn finds_every_library() {
        let d = dir("libraries");
        std::fs::create_dir_all(d.join("config")).unwrap();
        let own = d.to_string_lossy().replace('\\', "\\\\").to_uppercase();
        let list = format!(
            r#""libraryfolders" {{ "0" {{ "path" "{own}" "apps" {{ "10" "5" }} }} "1" {{ "path" "E:\\Games" }} "2" "F:\\Old" "3" {{ "path" "\\\\pc\\share" }} "contentstatsid" "G:\\No" }}"#
        );
        std::fs::write(d.join(r"config\libraryfolders.vdf"), list).unwrap();
        assert_eq!(libraries(&d)[1..], [PathBuf::from(r"E:\Games"), PathBuf::from(r"F:\Old")]);
        std::fs::write(d.join(r"config\libraryfolders.vdf"), vec![b'"'; MOST as usize + 1]).unwrap();
        assert_eq!(libraries(&d).len(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn notices_changes() {
        let d = dir("changes");
        std::fs::create_dir_all(d.join("steamapps")).unwrap();
        let look = || There { gog: Vec::new(), ubisoft: Vec::new(), ..There::look(Some(&d), &d.join("epic")) };
        let none = look();
        assert!(none.steam.is_empty() && none.stamp() == look().stamp());
        std::fs::write(d.join(r"steamapps\appmanifest_1234560.acf"), MANIFEST).unwrap();
        std::fs::write(d.join(r"steamapps\appmanifest_7.acf"), [0xff, 0, b'"']).unwrap();
        std::fs::write(d.join(r"steamapps\other.txt"), "").unwrap();
        let some = look();
        assert_ne!(none.stamp(), some.stamp());
        assert_eq!(some.steam.len(), 2);
        let log = HashMap::from([("steam://rungameid/1234560".to_string(), 1_800_000_000)]);
        let all = some.read(&log);
        assert_eq!((all.len(), all[0].played), (1, 1_800_000_000));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn reads_games_of_the_others() {
        let item = r#"{"AppName":"Fern","CatalogNamespace":"ab12","CatalogItemId":"cd34","DisplayName":"Moss & Fern","InstallLocation":"C:/Epic/MossFern","LaunchExecutable":"Bin/Fern.exe","AppCategories":["public","games"],"bIsApplication":true,"MainGameAppName":"Fern"}"#;
        let g = epic(item.as_bytes()).unwrap();
        assert_eq!(g.id, "com.epicgames.launcher://apps/ab12%3Acd34%3AFern?action=launch&silent=true");
        assert_eq!((g.folder.as_str(), g.icon.as_str()), (r"c:\epic\mossfern\", r"c:\epic\mossfern\Bin\Fern.exe"));
        assert_eq!(epic(item.replace("cd34", "").as_bytes()).unwrap().id, "com.epicgames.launcher://apps/Fern?action=launch&silent=true");
        for (a, b) in [("\"AppName\":\"Fern\"", "\"AppName\":\"Fern?x&y\""), ("\"games\"", "\"engines\""), ("\"MainGameAppName\":\"Fern\"", "\"MainGameAppName\":\"Moss\""), ("Moss & Fern", ""), ("}", "")] {
            assert_eq!(epic(item.replace(a, b).as_bytes()), None, "{b}");
        }
        let key = |v: &str| Some(match v { "gameName" => "Paper Boats", "path" => r"C:\GOG\Boats", "exe" => r"C:\GOG\Boats\b.exe", _ => return None }.to_string());
        let g = gog("1207658924", key).unwrap();
        assert_eq!((g.id.as_str(), g.folder.as_str(), g.icon.as_str()), ("gog:1207658924", r"c:\gog\boats\", r"C:\GOG\Boats\b.exe"));
        assert!(gog("12a", key).is_none() && gog("5", |v| if v == "dependsOn" { Some("7".into()) } else { key(v) }).is_none());
        let g = ubisoft("55", "Sand Ship", Some("C:/Ubi/games/Sand Ship/".into()), Some("C:/Ubi/data/a.ico".into())).unwrap();
        assert_eq!((g.id.as_str(), g.folder.as_str(), g.icon.as_str()), ("uplay://launch/55/0", r"c:\ubi\games\sand ship\", r"C:\Ubi\data\a.ico"));
    }

    #[test]
    fn only_clean_links_are_games() {
        assert_eq!(store("steam://rungameid/10"), Some("Steam"));
        assert_eq!(store("gog:10"), Some("GOG"));
        assert_eq!(store("com.epicgames.launcher://apps/a%3Ab%3Ac?action=launch&silent=true"), Some("Epic"));
        for bad in ["steam://rungameid/", "steam://rungameid/1/2", "steam://run/10", "gog:1 /x", "uplay://launch/1/1", "com.epicgames.launcher://apps/a b?action=launch&silent=true", "cmd.exe", ""] {
            assert!(!is(bad), "{bad}");
        }
    }

    #[test]
    fn folders_belong_to_one_game() {
        assert_eq!(folder("D:/Games/Robots/"), r"d:\games\robots\");
        for bad in ["", r"C:\", r"C:\Program Files", r"C:\Windows\System32", r"\\pc\share\game", r"C:\a\..\b", r"C:\a\\b", "relative"] {
            assert_eq!(folder(bad), "", "{bad}");
        }
        assert_eq!(icon_file(r#""C:\a\b.exe",0"#.into()), r"C:\a\b.exe");
        assert_eq!(icon_file(r"C:\a, b\c.ico".into()), r"C:\a, b\c.ico");
        assert_eq!(icon_file(r"\\pc\share\x.ico".into()), "");
    }

    #[test]
    fn the_last_played_comes_first() {
        let g = |n: &str, played| Game { id: format!("gog:{n}"), name: n.into(), played, ..Default::default() };
        let names: Vec<_> = arrange(vec![g("3", 0), g("1", 5), g("2", 0), g("4", 9), g("4", 9)]).into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["4", "1", "2", "3"]);
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        let game = pair("Tin Robots: 2", "steam://rungameid/7");
        assert!(same(&game, &pair("TIN ROBOTS\u{2122} 2", "x")) && same(&game, &pair("Other", r"shell:AppsFolder\steam://rungameid/7")));
        assert!(!same(&game, &pair("Tin Robots", "x")) && !same(&pair("\u{2605}", "a"), &pair("!", "b")));
    }

    #[test]
    fn covers_are_found_wherever_they_lie() {
        let d = dir("covers");
        let put = |name: &str, w, h| {
            let f = d.join(name);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            RgbaImage::from_pixel(w, h, image::Rgba([200, 100, 50, 255])).save_with_format(f, image::ImageFormat::Png).unwrap();
        };
        let names = |n: &str| art(&d, n).iter().map(|f| f.strip_prefix(&d).unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        put("7_library_600x900.jpg", 60, 90);
        put("8/header.jpg", 92, 43);
        put("8/0123/library_capsule.jpg", 60, 90);
        put("8/0123/logo.png", 60, 90);
        put("9/header.jpg", 92, 43);
        assert_eq!(names("7"), ["7_library_600x900.jpg"]);
        assert_eq!(names("8"), [r"8\0123\library_capsule.jpg", r"8\header.jpg"]);
        assert!(names("10").is_empty());
        // Both kinds end up upright, the wide one uncut in the middle.
        for n in ["8", "9"] {
            let p = upright(&picture(&art(&d, n)[0]).unwrap(), 40, 60);
            assert_eq!((p.dimensions(), p.get_pixel(20, 30)[0].abs_diff(200) < 3), ((40, 60), true));
        }
        assert_eq!(upright(&picture(&art(&d, "9")[0]).unwrap(), 40, 60).get_pixel(20, 2)[0], 100);
        std::fs::write(d.join(r"9\header.jpg"), b"\xff\xd8\xff nothing").unwrap();
        assert!(picture(&d.join(r"9\header.jpg")).is_err());
        let i = icon_from(RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 100, 128])));
        assert_eq!(i.px, [50, 0, 128, 128]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn minutes_from_steam() {
        let text = "\"apps\"\n{\n\"7\"\n{\n\"LastPlayed\" \"99\"\n\"Playtime\"\t\t\"297\"\n\"cloud\"\n{\n\"Playtime\" \"1\"\n}\n}\n\"8\"\n{\n\"Playtime\" \"x\"\n}\n}";
        assert_eq!(minutes(text), [("7".to_string(), 297)]);
    }

    /// Only reads, and only counts: `cargo test counts_games -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn counts_games() {
        ON.store(true, SeqCst);
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let began = std::time::Instant::now();
        let epic = Path::new(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests");
        let there = There::look(platform::steam_path().as_deref(), epic);
        println!("steam {}, epic {}, gog {}, ubisoft {}, in {:?}", there.steam.len(), there.epic.len(), there.gog.len(), there.ubisoft.len(), began.elapsed());
        put(there.stamp(), there.read(&HashMap::new()));
        for g in all().iter() {
            println!("{}: folder {}, icon {}, cover {}", store(&g.id).unwrap(), Path::new(&g.folder).is_dir(), icon(&g.id, 88).is_ok(), cover(&g.id, 264).is_ok());
        }
        // Steam keeps pictures of games that are not installed as well.
        let cache = platform::steam_path().unwrap().join(r"appcache\librarycache");
        let ids: Vec<String> = std::fs::read_dir(&cache).unwrap().flatten().filter_map(|f| f.file_name().into_string().ok()).filter(|n| number(n).is_some()).collect();
        let began = std::time::Instant::now();
        let good = ids.iter().take(60).filter(|n| art(&cache, n).iter().find_map(|f| picture(f).ok()).map(|p| upright(&p, 176, 264)).is_some()).count();
        println!("covers for {good} of {} in {:?}", ids.len().min(60), began.elapsed());
    }
}
