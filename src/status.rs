//! Sound, network and battery, as the dock shows them.

use windows::{
    Networking::Connectivity::NetworkInformation,
    Win32::{
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        System::{Com::*, Power::*},
    },
};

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
    fn has_a_symbol_for_everything() {
        let s = Status { volume: Some(0), net: Net::Cable, battery: Some((100, false)) };
        assert_eq!(s.symbols(), ['\u{E839}', '\u{E74F}', '\u{E83F}']);
        assert_eq!(NONE.symbols().len(), 1);
    }
}
