//! Sound, network and battery, as the dock shows them.

use std::ffi::c_void;

use windows::{
    Networking::Connectivity::NetworkInformation,
    Win32::{
        Foundation::{HWND, LPARAM, PROPERTYKEY},
        UI::WindowsAndMessaging::{EnumWindows, GW_OWNER, GetWindow, IsWindowVisible},
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        System::{Com::*, Power::*, Threading::*},
    },
};
use windows_core::{BOOL, Interface, PWSTR};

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
    /// The device it was sent to, empty for the one that all use.
    pub out: String,
}

pub const SYSTEM: &str = "system";

/// A device for sound, and whether it is the one in use.
#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub on: bool,
}

/// Where sound comes from, or where it goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    In,
    Out,
}

impl Way {
    fn flow(self) -> EDataFlow {
        if self == Self::In { eCapture } else { eRender }
    }
}

const NAME: PROPERTYKEY = PROPERTYKEY { fmtid: windows_core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

pub fn devices(way: Way) -> Vec<Device> {
    (|| -> windows_core::Result<Vec<Device>> {
        unsafe {
            let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let id = |d: &IMMDevice| -> windows_core::Result<String> {
                let p = d.GetId()?;
                let id = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as _));
                Ok(id)
            };
            let used = all.GetDefaultAudioEndpoint(way.flow(), eConsole).and_then(|d| id(&d)).unwrap_or_default();
            let list = all.EnumAudioEndpoints(way.flow(), DEVICE_STATE_ACTIVE)?;
            let mut found = Vec::new();
            for i in 0..list.GetCount()? {
                let Ok(d) = list.Item(i) else { continue };
                let Ok(id) = id(&d) else { continue };
                let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&NAME)).map(|v| v.to_string()).unwrap_or_default();
                found.push(Device { on: id == used, name: if name.is_empty() { "Unnamed".into() } else { name }, id });
            }
            Ok(found)
        }
    })()
    .unwrap_or_default()
}

/// The one way there is to choose the device that programs use. It is what
/// Windows' own settings call, and nowhere described; the first ten are never
/// called here.
#[windows_core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: windows_core::IUnknown {
    fn a(&self) -> windows_core::HRESULT;
    fn b(&self) -> windows_core::HRESULT;
    fn c(&self) -> windows_core::HRESULT;
    fn d(&self) -> windows_core::HRESULT;
    fn e(&self) -> windows_core::HRESULT;
    fn f(&self) -> windows_core::HRESULT;
    fn g(&self) -> windows_core::HRESULT;
    fn h(&self) -> windows_core::HRESULT;
    fn i(&self) -> windows_core::HRESULT;
    fn j(&self) -> windows_core::HRESULT;
    fn set_default_endpoint(&self, id: windows_core::PCWSTR, role: i32) -> windows_core::HRESULT;
}

/// Use this device from now on, for calls too.
pub fn choose(id: &str) -> windows_core::Result<()> {
    unsafe {
        let p: IPolicyConfig = CoCreateInstance(&windows_core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9), None, CLSCTX_ALL)?;
        let id = windows_core::HSTRING::from(id);
        for role in [eConsole, eMultimedia, eCommunications] {
            p.set_default_endpoint(windows_core::PCWSTR(id.as_ptr()), role.0).ok()?;
        }
    }
    Ok(())
}

fn microphone() -> windows_core::Result<IAudioEndpointVolume> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        devices.GetDefaultAudioEndpoint(eCapture, eConsole)?.Activate(CLSCTX_ALL, None)
    }
}

/// How loud the microphone in use is, in percent.
pub fn mic_level() -> Option<u32> {
    unsafe { microphone().and_then(|m| m.GetMasterVolumeLevelScalar()).ok().map(|v| (v * 100.0).round() as u32) }
}

pub fn set_mic_level(to: u32) -> windows_core::Result<()> {
    unsafe { microphone()?.SetMasterVolumeLevelScalar(to.min(100) as f32 / 100.0, &crate::volume::OURS) }
}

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

/// The file of a program that runs.
pub fn file_of(process: u32) -> Option<String> {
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
fn streams() -> windows_core::Result<Vec<Stream>> {
    let mut all = Vec::new();
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let first = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        // Programs may have been sent to another device.
        let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let others = (0..list.GetCount()?).filter_map(|i| list.Item(i).ok()).filter(|d| same(d, &first) != Some(true));
        for (n, d) in std::iter::once(first.clone()).chain(others).enumerate() {
            let Ok(sessions) = d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None).and_then(|m| m.GetSessionEnumerator()) else { continue };
            for i in 0..sessions.GetCount()? {
                let Ok(s) = sessions.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                if s.GetState().is_ok_and(|s| s == AudioSessionStateExpired) {
                    continue;
                }
                let system = s.IsSystemSoundsSession().0 == 0;
                if system && n > 0 {
                    continue;
                }
                let process = s.GetProcessId().unwrap_or(0);
                let file = if system { Some(SYSTEM.to_string()) } else { file_of(process) };
                let (Some(file), Ok(volume)) = (file, s.cast()) else { continue };
                all.push(Stream { file, process, volume });
            }
        }
    }
    Ok(all)
}

struct Stream {
    file: String,
    process: u32,
    volume: ISimpleAudioVolume,
}

fn same(a: &IMMDevice, b: &IMMDevice) -> Option<bool> {
    Some(id_of(a).ok()? == id_of(b).ok()?)
}

fn id_of(d: &IMMDevice) -> windows_core::Result<String> {
    unsafe {
        let p = d.GetId()?;
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok(id)
    }
}

/// What Windows' own page with the sound of each program calls. It remembers
/// the device for the program, also when it is started again. Nowhere
/// described either; the first ones are never called here.
#[windows_core::interface("ab3d4648-e242-459f-b02f-541c70306324")]
unsafe trait IAudioPolicyConfig: windows_core::IUnknown {
    // Three that each object of this kind has, and nineteen others.
    fn a(&self); fn b(&self); fn c(&self); fn d(&self); fn e(&self); fn f(&self); fn g(&self); fn h(&self);
    fn i(&self); fn j(&self); fn k(&self); fn l(&self); fn m(&self); fn n(&self); fn o(&self); fn p(&self);
    fn q(&self); fn r(&self); fn s(&self); fn t(&self); fn u(&self); fn v(&self);
    fn set_persisted_default_audio_endpoint(&self, process: u32, flow: i32, role: i32, id: *mut c_void) -> windows_core::HRESULT;
    fn get_persisted_default_audio_endpoint(&self, process: u32, flow: i32, role: i32, id: *mut *mut c_void) -> windows_core::HRESULT;
}

fn policy() -> windows_core::Result<IAudioPolicyConfig> {
    let name = windows_core::HSTRING::from("Windows.Media.Internal.AudioPolicyConfig");
    unsafe { windows::Win32::System::WinRT::RoGetActivationFactory(&name) }
}

const PATH: (&str, &str) = (r"\\?\SWD#MMDEVAPI#", "#{e6327cad-dcec-4949-ae8a-991e976a9ba9}");

/// Where a program was sent, empty for nowhere.
fn sent(p: &IAudioPolicyConfig, process: u32) -> String {
    let mut id = windows_core::HSTRING::new();
    let r = unsafe { p.get_persisted_default_audio_endpoint(process, eRender.0, eMultimedia.0, &mut id as *mut _ as _) };
    if r.is_err() {
        return String::new();
    }
    let id = id.to_string();
    id.strip_prefix(PATH.0).and_then(|i| i.strip_suffix(PATH.1)).unwrap_or_default().into()
}

/// Let all of a program be heard on this device, or for an empty one where
/// the others are.
pub fn send(file: &str, device: &str) -> windows_core::Result<()> {
    let p = policy()?;
    let mut all: Vec<u32> = streams()?.into_iter().filter(|s| s.file.to_lowercase() == file).map(|s| s.process).collect();
    all.sort_unstable();
    all.dedup();
    all.into_iter().try_for_each(|process| place(&p, process, device))
}

fn place(p: &IAudioPolicyConfig, process: u32, device: &str) -> windows_core::Result<()> {
    let id = if device.is_empty() { windows_core::HSTRING::new() } else { windows_core::HSTRING::from(format!("{}{device}{}", PATH.0, PATH.1)) };
    for role in [eConsole, eMultimedia] {
        unsafe { p.set_persisted_default_audio_endpoint(process, eRender.0, role.0, std::mem::transmute_copy(&id)).ok()? };
    }
    Ok(())
}

/// Many games and programs run inside one of these, whose name says nothing.
/// The title of their window does.
fn what_runs(stem: &str, file: &str) -> Option<String> {
    let host = ["java", "javaw", "python", "pythonw", "electron", "wscript", "applicationframehost"];
    if !host.iter().any(|h| h.eq_ignore_ascii_case(stem)) {
        return None;
    }
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(h).as_bool() && GetWindow(h, GW_OWNER).map_or(true, |o| o.is_invalid()) {
                (*(out.0 as *mut Vec<HWND>)).push(h);
            }
        }
        true.into()
    }
    // Those on other desktops too.
    let mut all: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)) };
    let mut titles = all.into_iter().map(|w| (w, crate::switcher::title(w))).filter(|(_, t)| !t.is_empty());
    titles.find(|(w, _)| crate::icons::program(*w).is_some_and(|p| p.to_lowercase() == file)).map(|t| t.1)
}

/// The speakers, and then all programs with sound.
pub fn voices() -> Vec<Voice> {
    (|| -> windows_core::Result<Vec<Voice>> {
        let percent = |v: f32| (v * 100.0).round() as u32;
        let mut all: Vec<Voice> = Vec::new();
        let s = speakers()?;
        unsafe {
            all.push(Voice {
                name: "Speakers".into(), file: String::new(), icon: String::new(), volume: percent(s.GetMasterVolumeLevelScalar()?), quiet: s.GetMute()?.as_bool(), out: String::new(),
            });
            let policy = policy().ok();
            for Stream { file, process, volume: v } in streams()? {
                let low = file.to_lowercase();
                if all.iter().any(|a| a.file == low) {
                    continue;
                }
                let stem = file.rsplit('\\').next().unwrap_or(&file);
                let stem = stem.strip_suffix(".exe").unwrap_or(stem);
                let name = if low == SYSTEM {
                    "System sounds".into()
                } else if stem.eq_ignore_ascii_case("rustpaper") {
                    "Wallpapers".into()
                } else if let Some(title) = what_runs(stem, &low) {
                    title
                } else {
                    stem.chars().take(1).flat_map(char::to_uppercase).chain(stem.chars().skip(1)).collect()
                };
                all.push(Voice { name, file: low, icon: file, volume: percent(v.GetMasterVolume()?), quiet: v.GetMute()?.as_bool(), out: policy.as_ref().map(|p| sent(p, process)).unwrap_or_default() });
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
                s.SetMasterVolumeLevelScalar(to, &crate::volume::OURS)?;
                s.SetMute(quiet, &crate::volume::OURS)?;
                return Ok(Some((to * 100.0).round() as u32));
            }
            let mut to = None;
            for v in streams()?.into_iter().filter(|s| files.contains(&s.file.to_lowercase())).map(|s| s.volume) {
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

    /// Sends this program, which makes no sound, to each device and back.
    #[test]
    #[ignore]
    fn sends_a_program_elsewhere() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let (p, me) = (policy().unwrap(), std::process::id());
        let all = devices(Way::Out);
        println!("{} devices", all.len());
        assert_eq!(sent(&p, me), "");
        for d in &all {
            place(&p, me, &d.id).unwrap();
            assert_eq!(sent(&p, me), d.id);
        }
        place(&p, me, "").unwrap();
        assert_eq!(sent(&p, me), "");
    }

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
