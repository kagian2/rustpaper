//! What there is to know about this PC. All of it from Windows at once,
//! without asking WMI, which takes seconds.

use std::{collections::HashMap, path::PathBuf};

use windows::Win32::{
    Foundation::*,
    Graphics::{Dxgi::*, Gdi::*},
    Storage::FileSystem::*,
    System::{Diagnostics::ToolHelp::*, Power::*, Registry::*, SystemInformation::*, Threading::*},
    UI::HiDpi::*,
};
use windows_core::{BOOL, HSTRING, PCWSTR, w};

use crate::Rgb;

fn text(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    let (mut b, mut n) = ([0u16; 1024], 2048u32);
    unsafe { RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) }.ok().ok()?;
    let t = String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]).trim().to_string();
    (!t.is_empty()).then_some(t)
}

fn number(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    unsafe { RegGetValueW(root, key, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) }.ok().ok()?;
    Some(v)
}

fn keys(root: HKEY, key: PCWSTR) -> Vec<String> {
    let mut all = Vec::new();
    unsafe {
        let mut k = HKEY::default();
        if RegOpenKeyExW(root, key, None, KEY_READ, &mut k).is_ok() {
            for i in 0.. {
                let (mut b, mut n) = ([0u16; 256], 256);
                if RegEnumKeyExW(k, i, Some(windows_core::PWSTR(b.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                    break;
                }
                all.push(String::from_utf16_lossy(&b[..n as usize]));
            }
            let _ = RegCloseKey(k);
        }
    }
    all
}

/// The color of Windows.
pub fn accent() -> Option<Rgb> {
    let c = number(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor"))?;
    Some([c as u8, (c >> 8) as u8, (c >> 16) as u8])
}

const NT: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");

fn system() -> Option<String> {
    let at = |n| text(HKEY_LOCAL_MACHINE, NT, n);
    let build: u32 = at(w!("CurrentBuild"))?.parse().ok()?;
    // It still calls itself 10 there.
    let name = at(w!("ProductName"))?;
    let name = if build >= 22000 { name.replace("Windows 10", "Windows 11") } else { name };
    let part = number(HKEY_LOCAL_MACHINE, NT, w!("UBR")).map(|u| format!(".{u}")).unwrap_or_default();
    Some(format!("{name} {} ({build}{part})", at(w!("DisplayVersion")).unwrap_or_default()))
}

fn machine() -> Option<String> {
    const BIOS: PCWSTR = w!(r"HARDWARE\DESCRIPTION\System\BIOS");
    let at = |n| text(HKEY_LOCAL_MACHINE, BIOS, n).filter(|t| !["system product name", "to be filled by o.e.m.", "default string", "system manufacturer"].contains(&t.to_lowercase().as_str()));
    at(w!("SystemProductName")).map(|n| format!("{} {n}", at(w!("SystemManufacturer")).unwrap_or_default()).trim().to_string()).or_else(|| at(w!("BaseBoardProduct")))
}

fn uptime() -> String {
    let m = unsafe { GetTickCount64() } / 60_000;
    let one = |n: u64, w: &str| (n > 0).then(|| format!("{n} {w}{}", if n == 1 { "" } else { "s" }));
    let all: Vec<String> = [one(m / 1440, "day"), one(m / 60 % 24, "hour"), one(m % 60, "minute")].into_iter().flatten().collect();
    if all.is_empty() { "Just started".into() } else { all.join(", ") }
}

fn processor() -> Option<String> {
    let mut i = SYSTEM_INFO::default();
    unsafe { GetNativeSystemInfo(&mut i) };
    let key = w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let name = text(HKEY_LOCAL_MACHINE, key, w!("ProcessorNameString"))?;
    let name = ["(R)", "(TM)", "(tm)", "CPU ", " Processor"].iter().fold(name, |n, w| n.replace(w, ""));
    let name = name.split(" @").next().unwrap_or_default().split(" with ").next().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    let mhz = number(HKEY_LOCAL_MACHINE, key, w!("~MHz")).map(|m| format!(" at {:.1} GHz", m as f32 / 1000.0)).unwrap_or_default();
    Some(format!("{name} ({}){mhz}", i.dwNumberOfProcessors))
}

fn room(b: u64) -> String {
    let g = b as f64 / (1u64 << 30) as f64;
    if g >= 1000.0 { format!("{:.2} TB", g / 1024.0) } else if g >= 100.0 { format!("{g:.0} GB") } else { format!("{g:.1} GB") }
}

fn cards() -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return all };
        for i in 0.. {
            let Ok(d) = f.EnumAdapters1(i).and_then(|a| a.GetDesc1()) else { break };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let end = d.Description.iter().position(|c| *c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&d.Description[..end]);
            let t = if d.DedicatedVideoMemory > 1 << 30 { format!("{name} ({} GB)", (d.DedicatedVideoMemory as f64 / (1u64 << 30) as f64).round()) } else { name };
            if !all.contains(&t) {
                all.push(t);
            }
        }
    }
    all
}

fn memory() -> Option<String> {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m).ok()? };
    Some(format!("{} of {} ({}%)", room(m.ullTotalPhys - m.ullAvailPhys), room(m.ullTotalPhys), m.dwMemoryLoad))
}

fn drives() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask >> i & 1 != 0)
        .filter_map(|i| {
            let root = HSTRING::from(format!("{}:\\", (b'A' + i) as char));
            // The one of a network may take long to answer. 3 is one inside.
            if unsafe { GetDriveTypeW(&root) } != 3 {
                return None;
            }
            let (mut free, mut all) = (0, 0);
            unsafe { GetDiskFreeSpaceExW(&root, None, Some(&mut all), Some(&mut free)).ok()? };
            (all > 0).then(|| format!("{} {} of {} ({}%)", root.to_string().trim_end_matches('\\'), room(all - free), room(all), (all - free) * 100 / all))
        })
        .collect()
}

fn monitors() -> Vec<String> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, all: LPARAM) -> BOOL {
        unsafe {
            let mut i = MONITORINFOEXW::default();
            i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let mut d = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            if GetMonitorInfoW(m, &mut i as *mut _ as _).as_bool() && EnumDisplaySettingsW(PCWSTR(i.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut d).as_bool() {
                (*(all.0 as *mut Vec<(bool, String)>)).push((i.monitorInfo.dwFlags & 1 == 0, format!("{}x{} at {} Hz", d.dmPelsWidth, d.dmPelsHeight, d.dmDisplayFrequency)));
            }
        }
        true.into()
    }
    let mut all: Vec<(bool, String)> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut all as *mut _ as isize)) };
    all.sort_by_key(|m| m.0);
    all.into_iter().map(|m| m.1).collect()
}

fn battery() -> Option<String> {
    let mut p = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut p).ok()? };
    (p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100).then(|| format!("{}%{}", p.BatteryLifePercent, if p.ACLineStatus == 1 { ", plugged in" } else { "" }))
}

/// Each program: who started it, and its name.
fn programs() -> HashMap<u32, (u32, String)> {
    let mut all = HashMap::new();
    unsafe {
        let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return all };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(s, &mut e).is_ok();
        while more {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            all.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase()));
            more = Process32NextW(s, &mut e).is_ok();
        }
        let _ = CloseHandle(s);
    }
    all
}

/// The shell this was typed in, and the terminal around it.
fn places(all: &HashMap<u32, (u32, String)>) -> (Option<String>, Option<String>) {
    let (mut shell, mut terminal) = (None, None);
    let mut at = unsafe { GetCurrentProcessId() };
    for _ in 0..12 {
        let Some((up, name)) = all.get(&at) else { break };
        let s = match name.as_str() {
            "pwsh.exe" => "PowerShell 7",
            "powershell.exe" => "Windows PowerShell",
            "cmd.exe" => "Command Prompt",
            "bash.exe" => "Bash",
            "nu.exe" => "Nushell",
            "fish.exe" => "Fish",
            "zsh.exe" => "Zsh",
            _ => "",
        };
        let t = match name.as_str() {
            "windowsterminal.exe" => "Windows Terminal",
            "alacritty.exe" => "Alacritty",
            "wezterm-gui.exe" => "WezTerm",
            "kitty.exe" => "Kitty",
            "ghostty.exe" => "Ghostty",
            "rio.exe" => "Rio",
            "tabby.exe" => "Tabby",
            "hyper.exe" => "Hyper",
            "warp.exe" => "Warp",
            "mintty.exe" => "Mintty",
            "code.exe" => "Visual Studio Code",
            "cursor.exe" => "Cursor",
            _ => "",
        };
        if !s.is_empty() && shell.is_none() {
            shell = Some(s.to_string());
        }
        if !t.is_empty() {
            terminal = Some(t.to_string());
            break;
        }
        at = *up;
    }
    if terminal.is_none() && std::env::var_os("WT_SESSION").is_some() {
        terminal = Some("Windows Terminal".into());
    }
    (shell, terminal.or_else(|| Some("Windows Console".into())))
}

fn packages() -> Option<String> {
    let dirs = |p: PathBuf| std::fs::read_dir(p).map_or(0, |d| d.flatten().filter(|e| e.path().is_dir()).count());
    let home = PathBuf::from(std::env::var_os("USERPROFILE")?);
    let var = |n: &str| std::env::var_os(n).map(PathBuf::from);
    let apps = [
        (HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall")),
        (HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall")),
        (HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall")),
    ];
    let count: usize = apps
        .iter()
        .map(|(root, key)| {
            let base = unsafe { key.to_string() }.unwrap_or_default();
            keys(*root, *key).iter().filter(|k| {
                let k = HSTRING::from(format!("{base}\\{k}"));
                let k = PCWSTR(k.as_ptr());
                text(*root, k, w!("DisplayName")).is_some() && number(*root, k, w!("SystemComponent")) != Some(1)
            }).count()
        })
        .sum();
    let scoop = dirs(var("SCOOP").unwrap_or(home.join("scoop")).join("apps")).saturating_sub(1);
    let choco = var("ChocolateyInstall").map_or(0, |c| dirs(c.join("lib")));
    let all: Vec<String> = [(count, "installed"), (scoop, "scoop"), (choco, "choco")].iter().filter(|a| a.0 > 0).map(|a| format!("{} {}", a.0, a.1)).collect();
    (!all.is_empty()).then(|| all.join(", "))
}

/// How the desktop looks: RustPaper with its theme, if it runs.
fn look(all: &HashMap<u32, (u32, String)>) -> Option<String> {
    let light = number(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme")) != Some(0);
    let mode = if light { "Light" } else { "Dark" };
    let runs = all.values().any(|p| p.1 == "rustpaper.exe");
    if !runs {
        return Some(mode.into());
    }
    let theme = std::env::var_os("APPDATA").and_then(|a| std::fs::read_to_string(PathBuf::from(a).join(r"RustPaper\config.toml")).ok()).and_then(|t| theme(&t));
    Some(match theme {
        Some(t) if t == "Wallpaper" => format!("RustPaper, colors of the wallpaper, {}", mode.to_lowercase()),
        Some(t) => format!("RustPaper, {t}, {}", mode.to_lowercase()),
        None => format!("RustPaper, {}", mode.to_lowercase()),
    })
}

/// The name of the colors in the settings of RustPaper.
fn theme(settings: &str) -> Option<String> {
    let part = settings.lines().skip_while(|l| l.trim() != "[look]").skip(1).take_while(|l| !l.trim().starts_with('['));
    let t = part.filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "colors")?.1.trim().trim_matches(['"', '\'']);
    let t = t.trim_start_matches("file:").replace(['-', '_'], " ");
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect())
}

pub fn all() -> Vec<(&'static str, String)> {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let programs = programs();
    let (shell, terminal) = places(&programs);
    let var = |n: &str| std::env::var(n).unwrap_or_default();
    let mut all = vec![("", format!("{}@{}", var("USERNAME"), var("COMPUTERNAME")))];
    let mut add = |name, text: Option<String>| all.extend(text.map(|t| (name, t)));
    add("System", system());
    add("PC", machine());
    add("Uptime", Some(uptime()));
    add("Apps", packages());
    add("Shell", shell);
    add("Terminal", terminal);
    add("Look", look(&programs));
    add("Processor", processor());
    cards().into_iter().for_each(|c| add("Graphics", Some(c)));
    add("Memory", memory());
    drives().into_iter().for_each(|d| add("Drive", Some(d)));
    monitors().into_iter().for_each(|m| add("Display", Some(m)));
    add("Battery", battery());
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_theme() {
        assert_eq!(theme("[look]\ntheme = \"graphite\"\ncolors = \"black-metal\"\n[dock]\n").as_deref(), Some("Black metal"));
        assert_eq!(theme("[look]\ncolors = \"\"\n"), None);
        assert_eq!(theme("[dock]\ncolors = \"x\"\n"), None);
        assert_eq!((room(16 << 30), room(2000 << 30)), ("16.0 GB".into(), "1.95 TB".into()));
    }
}
