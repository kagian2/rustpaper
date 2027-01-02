//! What goes on right now and is worth a look: downloads, calls, recordings
//! and the battery of headsets. The island shows it.
//!
//! One thread looks, and sleeps in between: folders wake it when something in
//! them changes, the rest it asks for every few seconds. With the island off
//! nothing of this runs.

use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;
use windows::Win32::{
    Devices::{DeviceAndDriverInstallation::*, Properties::*},
    Foundation::*,
    Media::Audio::*,
    Storage::FileSystem::*,
    System::{Com::*, Threading::*},
    UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
};
use windows_core::{GUID, Interface, PCWSTR};

use crate::{games, island, sensors, status};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Call,
    Recording,
    Download,
    Headset,
    /// Something RustPaper does for the user.
    Work,
    /// The way to the internet.
    Net,
}

/// Something that goes on.
#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    pub about: String,
    /// How far it is, 0 to 1, if that is known.
    pub part: Option<f32>,
    /// What a click opens.
    pub open: String,
}

impl Item {
    /// For the small pill, where only the most telling part has room.
    pub fn short(&self) -> String {
        match self.part {
            Some(p) => format!("{:.0}%", p * 100.0),
            None => self.about.rsplit(", ").next().unwrap_or_default().into(),
        }
    }
}

/// Something that just happened.
#[derive(Clone, PartialEq, Debug)]
pub struct News {
    pub kind: Kind,
    pub title: String,
    pub about: String,
    pub part: Option<f32>,
    pub at: Instant,
}

static NOW: Mutex<Vec<Item>> = Mutex::new(Vec::new());
static NEWS: Mutex<Option<News>> = Mutex::new(None);
static ON: AtomicBool = AtomicBool::new(false);
/// How long something new stays in sight.
pub const STAYS: Duration = Duration::from_secs(5);

pub fn configure(on: bool) {
    static START: Once = Once::new();
    if ON.swap(on, SeqCst) == on {
        return;
    }
    if on {
        START.call_once(|| drop(crate::load::spawn(run)));
    } else {
        NOW.lock().unwrap().clear();
        *NEWS.lock().unwrap() = None;
    }
}

pub fn now() -> Vec<Item> {
    let mut all = NOW.lock().unwrap().clone();
    all.extend(WORK.lock().unwrap().iter().map(|w| w.1.clone()));
    all
}

/// What we are doing ourselves. It shows whether the rest is on or not.
static WORK: Mutex<Vec<(u32, Item)>> = Mutex::new(Vec::new());

/// Something that takes a while, in the island for as long as this lives.
pub struct Work(u32);

impl Work {
    pub fn new(name: impl Into<String>, about: impl Into<String>) -> Self {
        Self::of(Kind::Work, name, about)
    }

    pub fn of(kind: Kind, name: impl Into<String>, about: impl Into<String>) -> Self {
        static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let id = LAST.fetch_add(1, SeqCst);
        WORK.lock().unwrap().push((id, Item { kind, name: name.into(), about: about.into(), part: None, open: String::new() }));
        island::poke();
        Self(id)
    }

    pub fn at(&self, about: impl Into<String>, part: Option<f32>) {
        if let Some(w) = WORK.lock().unwrap().iter_mut().find(|w| w.0 == self.0) {
            (w.1.about, w.1.part) = (about.into(), part);
        }
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        WORK.lock().unwrap().retain(|w| w.0 != self.0);
        island::poke();
    }
}

pub fn news() -> Option<News> {
    NEWS.lock().unwrap().clone().filter(|n| n.at.elapsed() < STAYS)
}

/// Seen.
pub fn hush() {
    *NEWS.lock().unwrap() = None;
}

pub fn tell(kind: Kind, title: impl Into<String>, about: impl Into<String>, part: Option<f32>) {
    *NEWS.lock().unwrap() = Some(News { kind, title: title.into(), about: about.into(), part, at: Instant::now() });
    island::poke();
}

/// `4:31`, or with hours.
pub fn long(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

// ---- Downloads

/// The folder for them.
pub fn downloads() -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string()?;
        CoTaskMemFree(Some(p.0 as _));
        Ok(s.into())
    }
}

/// One that is on its way, by its unfinished file.
struct Load {
    size: u64,
    since: Instant,
    /// Bytes a second, calmed.
    speed: f64,
    quiet: u32,
}

/// The name a download will have, if this is one that is not finished.
fn unfinished(file: &str) -> Option<String> {
    let dot = file.rfind('.')?;
    let ending = file[dot + 1..].to_lowercase();
    if !["crdownload", "opdownload", "part", "partial", "download"].contains(&ending.as_str()) {
        return None;
    }
    let name = &file[..dot];
    Some(if name.is_empty() || name.starts_with("Unconfirmed ") { "A file".into() } else { name.into() })
}

struct Downloads {
    folder: PathBuf,
    all: HashMap<String, Load>,
}

impl Downloads {
    /// The names, and their sizes now.
    fn files(&self) -> Vec<(String, u64)> {
        let Ok(list) = fs::read_dir(&self.folder) else { return Vec::new() };
        let all = list.flatten().filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            unfinished(&name)?;
            // What the folder says about an open file is old.
            let size = fs::File::open(e.path()).and_then(|f| f.metadata()).or_else(|_| e.metadata()).ok()?.len();
            Some((name, size))
        });
        all.take(8).collect()
    }

    fn look(&mut self, out: &mut Vec<Item>) {
        let files = self.files();
        let gone: Vec<String> = self.all.keys().filter(|k| !files.iter().any(|f| &f.0 == *k)).cloned().collect();
        for g in gone {
            let was = self.all.remove(&g);
            let name = unfinished(&g).unwrap_or_default();
            let there = fs::metadata(self.folder.join(&name)).is_ok_and(|m| was.as_ref().is_some_and(|w| m.len() >= w.size));
            if there {
                tell(Kind::Download, name, "Downloaded", Some(1.0));
            }
        }
        for (file, size) in files {
            let new = !self.all.contains_key(&file);
            let l = self.all.entry(file.clone()).or_insert(Load { size, since: Instant::now(), speed: 0.0, quiet: 0 });
            let time = l.since.elapsed().as_secs_f64();
            if !new && time > 0.4 {
                let grown = size.saturating_sub(l.size);
                l.quiet = if grown > 0 { 0 } else { l.quiet + 1 };
                let speed = grown as f64 / time;
                l.speed = if l.speed == 0.0 { speed } else { l.speed * 0.6 + speed * 0.4 };
                (l.size, l.since) = (size, Instant::now());
            }
            // One that was left behind long ago says nothing.
            if l.quiet > 20 || l.speed == 0.0 && l.quiet > 0 {
                continue;
            }
            let about = if l.speed > 1000.0 { format!("{}, {}", sensors::room(size), sensors::speed(l.speed)) } else { sensors::room(size) };
            out.push(Item { kind: Kind::Download, name: unfinished(&file).unwrap_or_default(), about, part: None, open: self.folder.to_string_lossy().into_owned() });
        }
    }

    /// Whether one is going on, so that it is worth looking often.
    fn busy(&self) -> bool {
        self.all.values().any(|l| l.quiet < 20)
    }
}

/// What Steam is getting: name, and how far it is. Its file says so every now
/// and then.
#[derive(Default)]
struct Steam {
    seen: HashMap<PathBuf, (u64, Instant)>,
}

impl Steam {
    fn look(&mut self, folders: &[PathBuf], out: &mut Vec<Item>) {
        for dir in folders {
            let Ok(list) = fs::read_dir(dir.join("downloading")) else { continue };
            // A folder for each game that is being loaded.
            for id in list.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).take(8) {
                let file = dir.join(format!("appmanifest_{id}.acf"));
                let Some((name, got, all)) = fs::read_to_string(&file).ok().and_then(|t| progress(&t)) else { continue };
                let old = self.seen.get(&file).copied();
                if old.is_none_or(|o| o.0 != got) {
                    self.seen.insert(file.clone(), (got, Instant::now()));
                }
                // One that waits is not going on. What was there first is not new.
                let moves = self.seen[&file].1.elapsed() < Duration::from_secs(90) && old.is_some();
                if got < all && moves {
                    let part = got as f32 / all as f32;
                    out.push(Item { kind: Kind::Download, name, about: format!("{:.0}% of {}", part * 100.0, sensors::room(all)), part: Some(part), open: "steam://open/downloads".into() });
                }
            }
        }
    }
}

/// Name, bytes that are here, and all of them.
fn progress(manifest: &str) -> Option<(String, u64, u64)> {
    let get = |key: &str| {
        let line = manifest.lines().find(|l| l.trim().to_lowercase().starts_with(&format!("\"{key}\"")))?;
        line.split('"').nth(3).map(str::to_string)
    };
    let number = |key| get(key)?.parse::<u64>().ok();
    Some((get("name")?, number("bytesdownloaded")?, number("bytestodownload")?)).filter(|p| p.2 > 0)
}

// ---- Calls

/// Programs that only listen to the microphone while one talks to somebody.
const TALK: [(&str, &str); 12] = [
    ("discord.exe", "Discord"), ("discordptb.exe", "Discord"), ("discordcanary.exe", "Discord"), ("ms-teams.exe", "Teams"), ("teams.exe", "Teams"), ("zoom.exe", "Zoom"),
    ("skype.exe", "Skype"), ("whatsapp.exe", "WhatsApp"), ("telegram.exe", "Telegram"), ("slack.exe", "Slack"), ("signal.exe", "Signal"), ("teamspeak.exe", "TeamSpeak"),
];

/// Who listens to a microphone now, of those.
fn talking() -> windows_core::Result<Option<(&'static str, String)>> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let Ok(manager) = all.Item(i).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)) else { continue };
            let sessions = manager.GetSessionEnumerator()?;
            for j in 0..sessions.GetCount()? {
                let Ok(s) = sessions.GetSession(j).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                if s.GetState() != Ok(AudioSessionStateActive) {
                    continue;
                }
                let Some(file) = s.GetProcessId().ok().and_then(status::file_of) else { continue };
                let exe = file.rsplit('\\').next().unwrap_or_default().to_lowercase();
                if let Some(t) = TALK.iter().find(|t| t.0 == exe) {
                    return Ok(Some((t.1, file)));
                }
            }
        }
    }
    Ok(None)
}

// ---- Recordings

/// OBS writes into its log when it begins and ends to record or stream.
#[derive(Default)]
struct Obs {
    file: PathBuf,
    read: u64,
    /// Since when it records, and streams.
    on: [Option<Instant>; 2],
}

impl Obs {
    fn newest(folder: &Path) -> Option<(PathBuf, SystemTime)> {
        let list = fs::read_dir(folder).ok()?.flatten();
        list.filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?))).max_by_key(|f| f.1)
    }

    fn look(&mut self, folder: &Path, out: &mut Vec<Item>) {
        let Some((file, _)) = Self::newest(folder) else { return };
        let first = file != self.file;
        if first {
            *self = Self { file, ..Default::default() };
        }
        let size = fs::metadata(&self.file).map_or(0, |m| m.len());
        if size > self.read {
            let mut new = Vec::new();
            let done = fs::File::open(&self.file).and_then(|mut f| f.seek(SeekFrom::Start(self.read)).and_then(|_| f.take(4 << 20).read_to_end(&mut new)));
            if done.is_ok() {
                // A half line is read again with its other half.
                let whole = new.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
                self.read += whole as u64;
                self.hear(&String::from_utf8_lossy(&new[..whole]));
            }
        }
        // It may have ended without a word.
        if self.on.iter().any(Option::is_some) && !open_now(&self.file) {
            self.on = [None; 2];
        }
        for (since, name) in self.on.iter().zip(["Recording", "Live"]) {
            if let Some(t) = since {
                out.push(Item { kind: Kind::Recording, name: format!("{name} with OBS"), about: long(t.elapsed()), part: None, open: String::new() });
            }
        }
    }

    fn hear(&mut self, text: &str) {
        for line in text.lines().filter(|l| l.contains("==== ")) {
            for (i, what) in ["Recording", "Streaming"].into_iter().enumerate() {
                if line.contains(&format!("==== {what} Start")) {
                    self.on[i] = Some(Instant::now());
                } else if line.contains(&format!("==== {what} Stop")) {
                    self.on[i] = None;
                }
            }
        }
    }
}

/// Whether a program has this file open to write, as one that lives does.
fn open_now(file: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    // Nobody else may write while we have it: refused if somebody does.
    fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(file).is_err()
}

// ---- Headsets

/// A Bluetooth device that says how full its battery is.
#[derive(Clone, PartialEq, Debug)]
struct Battery {
    address: String,
    name: String,
    percent: u8,
}

const BATTERY: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5), pid: 2 };
const CONNECTED: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29), pid: 15 };
const NAME: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

fn property(id: &[u16], key: &DEVPROPKEY) -> Option<Vec<u8>> {
    unsafe {
        let mut node = 0;
        if CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        let (mut kind, mut data, mut size) = (DEVPROPTYPE::default(), [0u8; 512], 512);
        let done = CM_Get_DevNode_PropertyW(node, key, &mut kind, Some(data.as_mut_ptr()), &mut size, 0);
        (done == CR_SUCCESS && size > 0).then(|| data[..size as usize].to_vec())
    }
}

fn devices(bus: &str) -> Vec<String> {
    let wide: Vec<u16> = bus.encode_utf16().chain([0]).collect();
    // Together with "present" Windows finds none. Whether one is connected is asked later.
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR;
    unsafe {
        let mut n = 0;
        if CM_Get_Device_ID_List_SizeW(&mut n, PCWSTR(wide.as_ptr()), flags) != CR_SUCCESS || n < 2 {
            return Vec::new();
        }
        let mut all = vec![0u16; n as usize];
        if CM_Get_Device_ID_ListW(PCWSTR(wide.as_ptr()), &mut all, flags) != CR_SUCCESS {
            return Vec::new();
        }
        all.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }
}

/// The address in the name of a Bluetooth service, `…&241153417543_C00000000`.
fn address(id: &str) -> Option<&str> {
    let last = id.rsplit('\\').next()?.rsplit('&').next()?;
    let a = last.split('_').next()?;
    (a.len() == 12 && a.bytes().all(|b| b.is_ascii_hexdigit())).then_some(a)
}

/// Those that are connected.
fn batteries() -> Vec<Battery> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let all = devices("BTHENUM");
    let mut out = Vec::<Battery>::new();
    // Headsets are the ones with the service "hands-free"; a phone has the
    // other end of it.
    for id in all.iter().filter(|i| i.to_uppercase().starts_with(r"BTHENUM\{0000111E")) {
        let Some(a) = address(id) else { continue };
        let Some(&[percent]) = property(&wide(id), &BATTERY).as_deref() else { continue };
        let Some(main) = all.iter().find(|i| i.to_uppercase().starts_with(&format!(r"BTHENUM\DEV_{}\", a.to_uppercase()))) else { continue };
        let main = wide(main);
        if property(&main, &CONNECTED).and_then(|c| c.first().copied()).unwrap_or(0) == 0 || out.iter().any(|b| b.address == a) {
            continue;
        }
        let name = property(&main, &NAME).map(|n| String::from_utf16_lossy(&n.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()));
        let name = name.map(|n| n.trim_end_matches('\0').to_string()).filter(|n| !n.is_empty()).unwrap_or("Headset".into());
        out.push(Battery { address: a.into(), name, percent: percent.min(100) });
    }
    out
}

/// What to say about it, compared with the last time.
fn battery_news(old: &[Battery], new: &[Battery], first: bool) -> Option<(String, String, f32)> {
    new.iter().find_map(|b| {
        let part = b.percent as f32 / 100.0;
        match old.iter().find(|o| o.address == b.address) {
            None if !first => Some((b.name.clone(), format!("Connected, {}%", b.percent), part)),
            Some(o) if [20, 10].iter().any(|n| o.percent > *n && b.percent <= *n) => Some((b.name.clone(), format!("Battery low, {}%", b.percent), part)),
            _ => None,
        }
    })
}

// ----

/// Wakes the thread when something in a folder changes.
fn bell(folder: &Path, what: FILE_NOTIFY_CHANGE) -> Option<HANDLE> {
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    unsafe { FindFirstChangeNotificationW(PCWSTR(wide.as_ptr()), false, what) }.ok().filter(|h| !h.is_invalid())
}

fn run() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut loads = Downloads { folder: downloads().unwrap_or_default(), all: HashMap::new() };
    let mut steam = Steam::default();
    let folders = games::steam_folders();
    let obs_logs = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(r"obs-studio\logs")).filter(|p| p.is_dir());
    let mut obs = Obs::default();
    let bell = bell(&loads.folder, FILE_NOTIFY_CHANGE_FILE_NAME);
    let (mut call, mut cells) = (None::<(&str, String, Instant)>, Vec::<Battery>::new());
    let mut first = true;
    // When each of the slower ones is due.
    let (mut next_steam, mut next_cells) = (Instant::now(), Instant::now());
    let mut loading = Vec::new();
    loop {
        if !ON.load(SeqCst) {
            std::thread::sleep(Duration::from_secs(2));
            first = true;
            continue;
        }
        let mut new = Vec::new();
        match talking() {
            Ok(Some((name, file))) => {
                let since = call.take().filter(|c| c.0 == name).map_or_else(Instant::now, |c| c.2);
                new.push(Item { kind: Kind::Call, name: format!("In a call on {name}"), about: long(since.elapsed()), part: None, open: file.clone() });
                call = Some((name, file, since));
            }
            Ok(None) => call = None,
            Err(e) => log::debug!("live: microphones: {e}"),
        }
        if let Some(dir) = &obs_logs {
            obs.look(dir, &mut new);
        }
        loads.look(&mut new);
        if Instant::now() >= next_steam {
            loading.clear();
            steam.look(&folders, &mut loading);
            next_steam = Instant::now() + Duration::from_secs(if loading.is_empty() { 15 } else { 4 });
        }
        new.extend(loading.iter().cloned());
        if Instant::now() >= next_cells {
            let now = batteries();
            if let Some((name, about, part)) = battery_news(&cells, &now, first) {
                tell(Kind::Headset, name, about, Some(part));
            }
            cells = now;
            next_cells = Instant::now() + Duration::from_secs(20);
        }
        new.extend(cells.iter().map(|b| Item { kind: Kind::Headset, name: b.name.clone(), about: format!("{}%", b.percent), part: Some(b.percent as f32 / 100.0), open: String::new() }));
        first = false;
        let mut now = NOW.lock().unwrap();
        if ON.load(SeqCst) && *now != new {
            *now = new;
        }
        let counts = now.iter().any(|i| matches!(i.kind, Kind::Call | Kind::Recording));
        drop(now);
        let wait = if counts || loads.busy() { 1000 } else { 4000 };
        match bell {
            Some(b) => unsafe {
                if WaitForSingleObject(b, wait) == WAIT_OBJECT_0 {
                    let _ = FindNextChangeNotification(b);
                    // It is given its name a moment after it is there.
                    std::thread::sleep(Duration::from_millis(300));
                }
            },
            None => std::thread::sleep(Duration::from_millis(wait as u64)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_unfinished_files() {
        assert_eq!(unfinished("a b.zip.crdownload").as_deref(), Some("a b.zip"));
        assert_eq!(unfinished("Unconfirmed 1234.crdownload").as_deref(), Some("A file"));
        assert_eq!(unfinished("film.mp4.opdownload").as_deref(), Some("film.mp4"));
        assert_eq!(unfinished("part.zip"), None);
        assert_eq!(unfinished("part"), None);
    }

    #[test]
    fn a_download_comes_and_goes() {
        let d = std::env::temp_dir().join(format!("rp-live-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (half, whole) = (d.join("a.zip.part"), d.join("a.zip"));
        fs::write(&half, vec![0; 1000]).unwrap();
        let mut l = Downloads { folder: d.clone(), all: HashMap::new() };
        let look = |l: &mut Downloads| { let mut out = Vec::new(); l.look(&mut out); out };
        assert_eq!(look(&mut l).len(), 1);
        std::thread::sleep(Duration::from_millis(450));
        fs::write(&half, vec![0; 4_000_000]).unwrap();
        let now = look(&mut l);
        assert!(now[0].name == "a.zip" && now[0].about.contains("/s"), "{now:?}");
        fs::rename(&half, &whole).unwrap();
        assert!(look(&mut l).is_empty());
        let n = news().unwrap();
        assert_eq!((n.title.as_str(), n.about.as_str()), ("a.zip", "Downloaded"));
        hush();
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn reads_what_steam_gets() {
        let text = "\"AppState\"\n{\n\t\"appid\"\t\t\"10\"\n\t\"name\"\t\t\"A game\"\n\t\"BytesToDownload\"\t\t\"400\"\n\t\"BytesDownloaded\"\t\t\"100\"\n}";
        assert_eq!(progress(text), Some(("A game".into(), 100, 400)));
        assert_eq!(progress(&text.replace("400", "0")), None);
    }

    #[test]
    fn hears_obs() {
        let mut o = Obs::default();
        o.hear("1: ==== Replay Buffer Start ====\n2: ==== Recording Start ====\n");
        assert!(o.on[0].is_some() && o.on[1].is_none());
        o.hear("3: ==== Streaming Start ====\n4: ==== Recording Stop ====\n");
        assert!(o.on[0].is_none() && o.on[1].is_some());
    }

    #[test]
    fn says_when_a_headset_comes_or_runs_low() {
        let b = |p| vec![Battery { address: "1".into(), name: "Buds".into(), percent: p }];
        assert_eq!(battery_news(&[], &b(80), true), None);
        assert_eq!(battery_news(&[], &b(80), false).unwrap().1, "Connected, 80%");
        assert_eq!(battery_news(&b(21), &b(20), false).unwrap().1, "Battery low, 20%");
        assert_eq!(battery_news(&b(20), &b(19), false), None);
        assert_eq!(address(r"BTHENUM\{0000111E-0000-1000-8000-00805F9B34FB}_LOCALMFG&000F\9&38158D2B&0&64687699F8DC_C00000000"), Some("64687699F8DC"));
    }

    /// What there is on this PC: `cargo test what_goes_on -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn what_goes_on() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let t = Instant::now();
        println!("call {:?} {:?}", talking(), t.elapsed());
        let t = Instant::now();
        println!("batteries {:?} {:?}", batteries(), t.elapsed());
        for id in devices("BTHENUM").iter().filter(|i| i.to_uppercase().contains("0000111E")) {
            println!("{id} {:?}", property(&id.encode_utf16().chain([0]).collect::<Vec<_>>(), &BATTERY));
        }
        println!("steam {:?}", games::steam_folders());
    }
}
