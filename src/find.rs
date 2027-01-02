//! What the Start menu finds besides programs: tools and settings of Windows,
//! files from Windows' own search index, and what others ask Google.
//!
//! What one types only leaves this PC on the page for Google.

use anyhow::{Context, Result};
use windows::Win32::System::{Com::*, Variant::VARIANT};
use windows_core::{BSTR, GUID, HSTRING, PCWSTR, w};

/// Name and id, as in `start.rs`.
type App = (String, String);

/// Marks the answer to a sum, before what is to be copied.
pub const SUM: &str = "=";
const GOOGLE: &str = "https://www.google.com/search?q=";
/// Whose icon the pages of the settings get.
pub const SETTINGS: &str = r"shell:AppsFolder\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";

/// Names people type for programs that are called something else.
const NICK: [(&str, &str); 12] = [
    ("cmd", "command prompt"), ("terminal", "command prompt"), ("console", "command prompt"), ("regedit", "registry editor"), ("taskmgr", "task manager"),
    ("explorer", "file explorer"), ("ps", "windows powershell"), ("mspaint", "paint"), ("calc", "calculator"), ("word pad", "wordpad"),
    ("browser", "microsoft edge"), ("vs code", "visual studio code"),
];

/// Name, what to start, and other words for it.
const TOOLS: [(&str, &str, &str); 34] = [
    ("Command Prompt", "cmd.exe", "cmd console shell terminal"),
    ("Windows PowerShell", "powershell.exe", "ps shell terminal"),
    ("Task Manager", "taskmgr.exe", "taskmgr processes"),
    ("Registry Editor", "regedit.exe", "regedit"),
    ("Control Panel", "control.exe", "control"),
    ("Device Manager", "devmgmt.msc", "devmgmt drivers hardware"),
    ("Disk Management", "diskmgmt.msc", "diskmgmt partitions"),
    ("Services", "services.msc", ""),
    ("Event Viewer", "eventvwr.msc", "eventvwr logs"),
    ("Computer Management", "compmgmt.msc", ""),
    ("System Information", "msinfo32.exe", "msinfo"),
    ("DirectX Diagnostic Tool", "dxdiag.exe", "dxdiag graphics"),
    ("Resource Monitor", "resmon.exe", "resmon"),
    ("Disk Cleanup", "cleanmgr.exe", "cleanmgr"),
    ("Environment variables", "SystemPropertiesAdvanced.exe", "path env advanced system"),
    ("Volume mixer", "ms-settings:apps-volume", "sound audio"),
    ("Sound", "ms-settings:sound", "audio volume speakers microphone"),
    ("Display", "ms-settings:display", "screen resolution monitor hdr"),
    ("Refresh rate", "ms-settings:display-advanced", "hz monitor"),
    ("Graphics settings", "ms-settings:display-advancedgraphics", "gpu"),
    ("Night light", "ms-settings:nightlight", ""),
    ("Bluetooth and devices", "ms-settings:bluetooth", ""),
    ("Mouse settings", "ms-settings:mousetouchpad", "sensitivity pointer cursor"),
    ("Keyboard and typing", "ms-settings:typing", ""),
    ("Network and internet", "ms-settings:network-status", "wifi ethernet"),
    ("VPN", "ms-settings:network-vpn", ""),
    ("Installed apps", "ms-settings:appsfeatures", "uninstall programs remove add"),
    ("Startup apps", "ms-settings:startupapps", "autostart"),
    ("Default apps", "ms-settings:defaultapps", ""),
    ("Storage", "ms-settings:storagesense", "disk space"),
    ("Windows Update", "ms-settings:windowsupdate", ""),
    ("Power and battery", "ms-settings:powersleep", "sleep"),
    ("Date and time", "ms-settings:dateandtime", "clock timezone"),
    ("About this PC", "ms-settings:about", "specs system name"),
];

/// Its file, without the ending: `cmd` for `{1AC1...}\cmd.exe`.
fn stem(id: &str) -> Option<String> {
    let name = id.rsplit(['\\', '/']).next()?.to_lowercase();
    name.strip_suffix(".exe").or(name.strip_suffix(".msc")).map(Into::into)
}

/// How well something fits what was typed, 0 is best.
fn rank(name: &str, id: &str, typed: &str) -> Option<u32> {
    let n = name.to_lowercase();
    let stem = stem(id);
    if n == typed || stem.as_deref() == Some(typed) || NICK.iter().any(|(k, full)| *k == typed && *full == n) {
        return Some(0);
    }
    if n.starts_with(typed) {
        return Some(1);
    }
    if n.split([' ', '-', '.', '(']).any(|w| w.starts_with(typed)) {
        return Some(2);
    }
    if n.split(' ').filter_map(|w| w.chars().next()).collect::<String>().starts_with(typed) {
        return Some(3);
    }
    if typed.len() > 1 && (stem.is_some_and(|s| s.starts_with(typed)) || NICK.iter().any(|(k, full)| k.starts_with(typed) && *full == n)) {
        return Some(4);
    }
    // Several words may be in any place.
    if typed.contains(' ') && typed.split_whitespace().all(|t| n.contains(t)) {
        return Some(5);
    }
    n.contains(typed).then_some(6)
}

/// Programs for what was typed, best first, and then what Windows has.
pub fn programs(all: &[App], pins: &[String], typed: &str) -> Vec<App> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u32, bool, App)> = all.iter().filter_map(|a| Some((rank(&a.0, &a.1, &typed)?, !pins.contains(&a.1), a.clone()))).collect();
    for (name, id, words) in TOOLS {
        // Most of them are in the list of programs too.
        let twice = all.iter().any(|a| a.0.eq_ignore_ascii_case(name) || stem(id).is_some_and(|s| stem(&a.1) == Some(s)));
        let by_word = || typed.len() > 1 && words.split(' ').any(|w| w.starts_with(&typed));
        if let Some(r) = rank(name, id, &typed).or_else(|| by_word().then_some(4)).filter(|_| !twice) {
            hits.push((r + 1, true, (name.into(), id.into())));
        }
    }
    // Stable, so names stay in order.
    hits.sort_by_key(|h| (h.0, h.1));
    hits.into_iter().map(|h| h.2).collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    App,
    /// Of Windows: a tool, or a page of its settings.
    Tool,
    File,
    Sum,
    Web,
    /// Something that was copied, see `clips.rs`.
    Clip,
    /// See `games.rs`.
    Game,
    /// To start or stop one, see `timer.rs`.
    Timer,
}

pub fn kind(id: &str) -> Kind {
    if id.starts_with(SUM) {
        Kind::Sum
    } else if id.starts_with(GOOGLE) {
        Kind::Web
    } else if id.starts_with(crate::clips::CLIP) {
        Kind::Clip
    } else if crate::games::is(id) {
        Kind::Game
    } else if id.starts_with(crate::timer::TIMER) || id.starts_with(crate::todo::TODO) {
        Kind::Timer
    } else if id.as_bytes().get(1..3) == Some(br":\") || id.starts_with(r"\\") {
        Kind::File
    } else if TOOLS.iter().any(|t| t.1 == id) {
        Kind::Tool
    } else {
        Kind::App
    }
}

/// What [`crate::icons::load`] takes for it.
pub fn icon(id: &str) -> String {
    if id.starts_with("ms-settings:") {
        SETTINGS.into()
    } else if kind(id) == Kind::Tool {
        std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into()) + r"\System32\" + id
    } else {
        id.into()
    }
}

/// The page with results for something.
pub fn google(what: &str) -> String {
    GOOGLE.to_string() + &escape(what.trim())
}

fn escape(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".into(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// What others ask that begins like this. Google gets what was typed.
pub fn suggestions(typed: &str) -> Result<Vec<String>> {
    let mut body = Vec::new();
    let path = format!("/complete/search?client=firefox&ie=utf-8&oe=utf-8&q={}", escape(typed.trim()));
    crate::library::get(w!("www.google.com"), &path, |part| {
        anyhow::ensure!(body.len() < 1 << 20, "too long");
        body.extend_from_slice(part);
        Ok(())
    })?;
    let all: serde_json::Value = serde_json::from_slice(&body)?;
    let words = all.get(1).and_then(|w| w.as_array()).context("no suggestions")?;
    Ok(words.iter().filter_map(|w| w.as_str().map(Into::into)).filter(|w: &String| w.chars().count() < 120).collect())
}

/// Windows' search index. Belongs to one thread.
pub struct Files(IDispatch);

fn call(on: &IDispatch, name: &str, args: &[VARIANT]) -> Result<VARIANT> {
    let name = HSTRING::from(name);
    let mut id = 0;
    let mut args: Vec<VARIANT> = args.iter().rev().cloned().collect();
    let p = DISPPARAMS { rgvarg: args.as_mut_ptr(), cArgs: args.len() as u32, ..Default::default() };
    let mut out = VARIANT::default();
    unsafe {
        on.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(name.as_ptr()), 1, 0x409, &mut id)?;
        on.Invoke(id, &GUID::zeroed(), 0x409, DISPATCH_METHOD, &p, Some(&mut out), None, None)?;
    }
    Ok(out)
}

/// The question for the index: names with words that begin like the typed ones,
/// somewhere below `scope`.
fn question(typed: &str, scope: &str, most: u32) -> Option<String> {
    let words: Vec<String> = typed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(6)
        .map(|w| format!("CONTAINS(System.FileName, '\"{w}*\"')"))
        .collect();
    (!words.is_empty()).then(|| {
        format!(
            "SELECT TOP {most} System.ItemPathDisplay FROM SYSTEMINDEX WHERE SCOPE='file:{}' AND {} ORDER BY System.DateModified DESC",
            scope.replace('\\', "/").replace('\'', "''"),
            words.join(" AND ")
        )
    })
}

/// Folders full of files nobody looks for by name.
pub fn dull(path: &str) -> bool {
    let p = path.to_lowercase();
    let system = ["windir", "ProgramData"].iter().filter_map(|v| std::env::var(v).ok());
    system.into_iter().any(|d| p.starts_with(&format!(r"{}\", d.to_lowercase())))
        || [r"\appdata\", r"\node_modules\", r"\.git\", r"\target\", r"\__pycache__\", r"\start menu\", r"\$recycle", r"\.cargo\", r"\site-packages\", r"\windows.old\"]
            .iter()
            .any(|d| p.contains(d))
}

impl Files {
    pub fn open() -> Result<Self> {
        let c: IDispatch = unsafe { CoCreateInstance(&CLSIDFromProgID(w!("ADODB.Connection"))?, None, CLSCTX_INPROC_SERVER)? };
        call(&c, "Open", &[VARIANT::from("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';")])?;
        Ok(Self(c))
    }

    /// Name and path of the best few, those with the typed name first.
    /// What is in the user's own folder goes before all else.
    pub fn find(&self, typed: &str) -> Result<Vec<App>> {
        const MOST: usize = 8;
        let own = std::env::var("USERPROFILE").unwrap_or_default();
        let mut found = self.below(typed, &own, 200)?;
        if found.len() < MOST {
            for f in self.below(typed, "", 200)? {
                if !found.contains(&f) {
                    found.push(f);
                }
            }
        }
        found.truncate(MOST);
        Ok(found)
    }

    fn below(&self, typed: &str, scope: &str, most: u32) -> Result<Vec<App>> {
        let Some(sql) = question(typed, scope, most) else { return Ok(Vec::new()) };
        let rows = windows::Win32::System::Com::IDispatch::try_from(&call(&self.0, "Execute", &[VARIANT::from(sql.as_str())])?)?;
        let text = [VARIANT::from(2i32), VARIANT::from(-1i32), VARIANT::from("\t"), VARIANT::from("\n"), VARIANT::from("")];
        // Without any row it refuses.
        let all = call(&rows, "GetString", &text).ok().and_then(|v| BSTR::try_from(&v).ok()).unwrap_or_default().to_string();
        let start = typed.trim().to_lowercase();
        let mut found: Vec<App> = all
            .lines()
            .filter(|p| !dull(p))
            .filter_map(|p| Some((p.rsplit('\\').next()?.to_string(), p.to_string())))
            .collect();
        found.sort_by_key(|f| !f.0.to_lowercase().starts_with(&start));
        Ok(found)
    }
}

/// Put text where Ctrl+V takes it from.
pub fn copy(text: &str) {
    use windows::Win32::{Foundation::*, System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT}};
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(None).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let to = GlobalLock(m) as *mut u16;
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), to, wide.len());
                let _ = GlobalUnlock(m);
                if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(m.0))).is_err() {
                    let _ = GlobalFree(Some(m));
                }
            }
        }
        let _ = CloseClipboard();
    }
}

/// Whether the first word is a program or a path, as in the Run window.
pub fn runs(typed: &str) -> bool {
    let first = typed.split_whitespace().next().unwrap_or("");
    if first.contains('\\') || first.contains(":/") || first.starts_with("ms-") || first.starts_with("shell:") {
        return true;
    }
    let mut out = [0u16; 512];
    unsafe {
        windows::Win32::Storage::FileSystem::SearchPathW(None, &HSTRING::from(first), w!(".exe"), Some(&mut out), None) > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Vec<App> {
        [("Command Prompt", r"shell:AppsFolder\{1AC14E77}\cmd.exe"), ("Paint", r"shell:AppsFolder\Microsoft.Paint!App"), ("CMake", r"shell:AppsFolder\x\cmake-gui.exe"), ("Discord", "shell:AppsFolder\\com.squirrel")]
            .map(|(n, i)| (n.into(), i.into()))
            .to_vec()
    }

    #[test]
    fn finds_by_other_names() {
        let first = |typed: &str| programs(&some(), &[], typed).first().map(|a| a.0.clone()).unwrap_or_default();
        assert_eq!(first("cmd"), "Command Prompt");
        assert_eq!(first("cm"), "CMake");
        assert_eq!(first("mspaint"), "Paint");
        assert_eq!(first("devmgmt"), "Device Manager");
        assert_eq!(first("hz"), "Refresh rate");
        assert_eq!(first("uninst"), "Installed apps");
        assert_eq!(first("prompt com"), "Command Prompt");
        // Not twice, as Windows lists it already.
        assert_eq!(programs(&some(), &[], "command prompt").len(), 1);
        assert!(programs(&some(), &[], " ").is_empty());
    }

    #[test]
    fn knows_what_is_what() {
        assert_eq!((kind("=42"), kind(r"C:\a.txt"), kind("devmgmt.msc"), kind(r"shell:AppsFolder\x")), (Kind::Sum, Kind::File, Kind::Tool, Kind::App));
        assert_eq!(google("a b&c\u{e9}"), "https://www.google.com/search?q=a+b%26c%C3%A9");
        assert_eq!((kind(&google("x")), kind("steam://rungameid/7"), kind("timer:60")), (Kind::Web, Kind::Game, Kind::Timer));
        assert!(runs("cmd /k dir") && runs(r"C:\Windows") && !runs("how to tie a tie"));
    }

    #[test]
    fn questions_are_safe() {
        assert_eq!(question("' \" *", "", 9), None);
        let q = question("it's \"x\"').y", "", 9).unwrap();
        assert!(q.contains("'\"it*\"'") && q.contains("'\"s*\"'") && !q.contains("it's"));
        assert!(dull(r"C:\Users\a\AppData\Local\x.txt") && !dull(r"C:\Users\a\Documents\x.txt"));
    }

    /// Asks the real index and Google.
    #[test]
    #[ignore]
    fn asks_the_index() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let f = Files::open().unwrap();
        for typed in ["read", "readme", "png", "cmd", "task man", "zzqqzz"] {
            let began = std::time::Instant::now();
            let found = f.find(typed).unwrap();
            println!("{typed}: {} in {:?}", found.len(), began.elapsed());
            assert!(found.iter().all(|f| !dull(&f.1)));
        }
        let began = std::time::Instant::now();
        println!("{:?} in {:?}", suggestions("minecraft s").unwrap(), began.elapsed());
    }
}
