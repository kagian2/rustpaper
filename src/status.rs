//! Sound, network and battery, as the dock shows them.

use windows::{
    Networking::Connectivity::NetworkInformation,
    Win32::{
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        System::{Com::*, Power::*, Threading::*},
    },
};
use windows_core::{Interface, PWSTR};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Net {
    None,
    Cable,
    /// How many of four bars.
    Wifi(u8),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Status {
    /// Percent, or `None` without any sound device. Muted is 0.
    pub volume: Option<u32>,
    pub net: Net,
    /// Percent, and whether it is charging.
    pub battery: Option<(u8, bool)>,
}

pub const NONE: Status = Status { volume: None, net: Net::None, battery: None };

fn speakers() -> windows_core::Result<IAudioEndpointVolume> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)
    }
}

fn volume() -> windows_core::Result<u32> {
    unsafe {
        let s = speakers()?;
        if s.GetMute()?.as_bool() { Ok(0) } else { Ok((s.GetMasterVolumeLevelScalar()? * 100.0).round() as u32) }
    }
}

/// Louder or quieter by this many percent.
pub fn turn(by: i32) {
    let _ = (|| -> windows_core::Result<()> {
        unsafe {
            let s = speakers()?;
            let to = (s.GetMasterVolumeLevelScalar()? + by as f32 / 100.0).clamp(0.0, 1.0);
            s.SetMasterVolumeLevelScalar(to, std::ptr::null())?;
            if by > 0 {
                s.SetMute(false, std::ptr::null())?;
            }
            Ok(())
        }
    })();
}

/// A program with sound, or the speakers: those have no `file`.
#[derive(Clone, PartialEq, Debug)]
pub struct Voice {
    pub name: String,
    /// In lower case.
    pub file: String,
    /// What `icons.rs` takes.
    pub icon: String,
    /// Percent.
    pub volume: u32,
    pub quiet: bool,
}

const SYSTEM: &str = "system";

/// What one does to a voice.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tune {
    By(i32),
    To(u32),
    /// Quiet, or not any more.
    Quiet,
}

impl Tune {
    /// The new volume from 0 to 1, and whether it is quiet.
    fn on(self, volume: f32, quiet: bool) -> (f32, bool) {
        match self {
            Self::By(n) => {
                // From whole steps, so one gets back to where one was.
                let to = ((volume * 100.0).round() + n as f32).clamp(0.0, 100.0) / 100.0;
                (to, quiet && n < 0)
            }
            Self::To(n) => (n.min(100) as f32 / 100.0, false),
            Self::Quiet => (volume, !quiet),
        }
    }
}

fn file_of(process: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let (mut name, mut n) = ([0u16; 1024], 1024);
        let done = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut n);
        let _ = windows::Win32::Foundation::CloseHandle(p);
        done.ok()?;
        Some(String::from_utf16_lossy(&name[..n as usize]))
    }
}

/// Every stream of sound there is, with the file of its program.
fn streams() -> windows_core::Result<Vec<(String, ISimpleAudioVolume)>> {
    let mut all = Vec::new();
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let manager: IAudioSessionManager2 = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;
        for i in 0..sessions.GetCount()? {
            let Ok(s) = sessions.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
            if s.GetState().is_ok_and(|s| s == AudioSessionStateExpired) {
                continue;
            }
            let system = s.IsSystemSoundsSession().0 == 0;
            let file = if system { Some(SYSTEM.to_string()) } else { s.GetProcessId().ok().and_then(file_of) };
            let (Some(file), Ok(volume)) = (file, s.cast()) else { continue };
            all.push((file, volume));
        }
    }
    Ok(all)
}

/// The speakers, and then all programs with sound.
pub fn voices() -> Vec<Voice> {
    (|| -> windows_core::Result<Vec<Voice>> {
        let percent = |v: f32| (v * 100.0).round() as u32;
        let mut all: Vec<Voice> = Vec::new();
        let s = speakers()?;
        unsafe {
            all.push(Voice {
                name: "Speakers".into(), file: String::new(), icon: String::new(), volume: percent(s.GetMasterVolumeLevelScalar()?), quiet: s.GetMute()?.as_bool(),
            });
            for (file, v) in streams()? {
                let low = file.to_lowercase();
                if all.iter().any(|a| a.file == low) {
                    continue;
                }
                let stem = file.rsplit('\\').next().unwrap_or(&file);
                let stem = stem.strip_suffix(".exe").unwrap_or(stem);
                let name = if low == SYSTEM { "System sounds".into() } else { stem.chars().take(1).flat_map(char::to_uppercase).chain(stem.chars().skip(1)).collect() };
                all.push(Voice { name, file: low, icon: file, volume: percent(v.GetMasterVolume()?), quiet: v.GetMute()?.as_bool() });
            }
        }
        // Always in the same order.
        all[1..].sort_by(|a, b| (a.file == SYSTEM, &a.name).cmp(&(b.file == SYSTEM, &b.name)));
        Ok(all)
    })()
    .unwrap_or_default()
}

/// Change programs by their files, or the speakers for an empty name. How
/// loud they are now, or `None` for those without sound.
pub fn tune(files: &[String], how: Tune) -> Option<u32> {
    (|| -> windows_core::Result<Option<u32>> {
        let mut now = None;
        unsafe {
            if files.iter().any(String::is_empty) {
                let s = speakers()?;
                let (to, quiet) = how.on(s.GetMasterVolumeLevelScalar()?, s.GetMute()?.as_bool());
                s.SetMasterVolumeLevelScalar(to, std::ptr::null())?;
                s.SetMute(quiet, std::ptr::null())?;
                return Ok(Some((to * 100.0).round() as u32));
            }
            let mut to = None;
            for (_, v) in streams()?.into_iter().filter(|s| files.contains(&s.0.to_lowercase())) {
                // All of them the same as the first.
                let (volume, quiet) = match to {
                    Some(t) => t,
                    None => *to.insert(how.on(v.GetMasterVolume()?, v.GetMute()?.as_bool())),
                };
                v.SetMasterVolume(volume, std::ptr::null())?;
                v.SetMute(quiet, std::ptr::null())?;
                now = Some(if quiet { 0 } else { (volume * 100.0).round() as u32 });
            }
        }
        Ok(now)
    })()
    .unwrap_or_else(|e| {
        log::debug!("volume: {e:#}");
        None
    })
}

fn net() -> windows_core::Result<Net> {
    let p = NetworkInformation::GetInternetConnectionProfile()?;
    Ok(if p.IsWlanConnectionProfile()? { Net::Wifi(p.GetSignalBars().and_then(|b| b.Value()).unwrap_or(4)) } else { Net::Cable })
}

/// Takes some milliseconds.
pub fn read() -> Status {
    let mut p = SYSTEM_POWER_STATUS::default();
    let known = unsafe { GetSystemPowerStatus(&mut p) }.is_ok() && p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100;
    Status { volume: volume().ok(), net: net().unwrap_or(Net::None), battery: known.then_some((p.BatteryLifePercent, p.ACLineStatus == 1)) }
}

impl Status {
    /// Symbols of Windows' icon font, from left to right.
    pub fn symbols(&self) -> Vec<char> {
        let mut all = vec![match self.net {
            Net::None => '\u{F384}',
            Net::Cable => '\u{E839}',
            Net::Wifi(0 | 1) => '\u{E872}',
            Net::Wifi(2) => '\u{E873}',
            Net::Wifi(3) => '\u{E874}',
            Net::Wifi(_) => '\u{E701}',
        }];
        if let Some(v) = self.volume {
            all.push(match v {
                0 => '\u{E74F}',
                1..=33 => '\u{E993}',
                34..=66 => '\u{E994}',
                _ => '\u{E995}',
            });
        }
        if let Some((percent, charging)) = self.battery {
            let tenth = (percent as u32 + 5) / 10;
            let from = if charging { 0xE85A } else { 0xE850 };
            // The full ones are elsewhere.
            all.push(match (tenth, charging) {
                (10, true) => '\u{EA93}',
                (10, false) => '\u{E83F}',
                (9, true) => '\u{E83E}',
                (t, _) => char::from_u32(from + t).unwrap_or('\u{E83F}'),
            });
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_changes_in_whole_steps() {
        assert_eq!(Tune::By(5).on(0.98, false), (1.0, false));
        assert_eq!(Tune::By(-5).on(0.300001, true), (0.25, true));
        assert_eq!(Tune::By(5).on(0.3, true), (0.35, false), "louder means one wants to hear it");
        assert_eq!(Tune::Quiet.on(0.4, false), (0.4, true));
        assert_eq!(Tune::To(140).on(0.4, true), (1.0, false));
    }

    /// Only looks.
    #[test]
    #[ignore]
    fn lists_what_has_sound() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        for v in voices() {
            println!("{v:?}");
        }
    }

    #[test]
    fn has_a_symbol_for_everything() {
        let s = Status { volume: Some(0), net: Net::Cable, battery: Some((100, false)) };
        assert_eq!(s.symbols(), ['\u{E839}', '\u{E74F}', '\u{E83F}']);
        assert_eq!(NONE.symbols().len(), 1);
    }
}
