//! How loud the speakers are and whether the microphone is on, told by
//! Windows the moment it changes. Also turns the microphone off and on.

use std::sync::{
    LazyLock, Mutex,
    atomic::{AtomicBool, Ordering::SeqCst},
    mpsc::{Sender, channel},
};

use windows::Win32::{
    Foundation::PROPERTYKEY,
    Media::Audio::{Endpoints::*, *},
    System::Com::*,
};
use windows_core::{GUID, PCWSTR, Result, implement};

use crate::island;

/// Marks changes made in the mixer of the dock, which shows them itself.
pub const OURS: GUID = GUID::from_u128(0x6f0c2a51_3d0e_4d0b_9f0a_52b1f6c7a9d4);

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum About {
    #[default]
    Speakers,
    Mic,
    /// Somebody wanted to turn it off, but there is none.
    NoMic,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Sound {
    /// Percent.
    pub level: u32,
    pub quiet: bool,
    pub mic_off: bool,
    /// Counts the changes that are worth showing, and what the last was about.
    pub news: u32,
    pub about: About,
}

impl Sound {
    /// Take what the speakers say. True if anything is different.
    fn hear(&mut self, level: u32, quiet: bool, shown: bool) -> bool {
        if (self.level, self.quiet) == (level, quiet) {
            return false;
        }
        (self.level, self.quiet) = (level, quiet);
        if shown {
            self.tell(About::Speakers);
        }
        true
    }

    fn tell(&mut self, about: About) {
        self.news = self.news.wrapping_add(1);
        self.about = about;
    }
}

static NOW: Mutex<Sound> = Mutex::new(Sound { level: 0, quiet: false, mic_off: false, news: 0, about: About::Speakers });

pub fn now() -> Sound {
    *NOW.lock().unwrap()
}

/// Change what is known, and wake the island if that is news.
fn update(change: impl FnOnce(&mut Sound)) {
    let mut now = NOW.lock().unwrap();
    let before = *now;
    change(&mut now);
    if *now != before {
        drop(now);
        island::poke();
    }
}

enum Ask {
    Follow(bool),
    /// Another device is the usual one now.
    Devices,
    /// A microphone was turned off or on.
    Mics,
    Toggle,
}

/// All of it happens on one thread, which sleeps until it is needed.
static ASK: LazyLock<Mutex<Sender<Ask>>> = LazyLock::new(|| {
    let (send, asks) = channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut ears: Option<Ears> = None;
        for a in asks {
            let done = match a {
                Ask::Follow(true) if ears.is_none() => Ears::new().map(|e| ears = Some(e)),
                Ask::Follow(on) => {
                    if !on {
                        ears = None;
                        update(|s| *s = Sound { news: s.news, ..Default::default() });
                    }
                    Ok(())
                }
                Ask::Devices => {
                    ears.iter_mut().for_each(Ears::attach);
                    Ok(())
                }
                Ask::Mics => {
                    let off = ears.as_ref().is_some_and(|e| off(&e.mics.iter().map(|m| m.volume.clone()).collect::<Vec<_>>()));
                    update(|s| {
                        if std::mem::replace(&mut s.mic_off, off) != off {
                            s.tell(About::Mic);
                        }
                    });
                    Ok(())
                }
                Ask::Toggle => toggle(),
            };
            if let Err(e) = done {
                log::warn!("volume: {e:#}");
            }
        }
    });
    Mutex::new(send)
});

fn ask(a: Ask) {
    let _ = ASK.lock().unwrap().send(a);
}

/// Know what happens, or stop listening.
pub fn follow(on: bool) {
    static ON: AtomicBool = AtomicBool::new(false);
    if ON.swap(on, SeqCst) != on {
        ask(Ask::Follow(on));
    }
}

/// Turn the microphone off, or on again.
pub fn toggle_mic() {
    ask(Ask::Toggle);
}

/// Programs for talking may use another microphone than the others do. Both
/// go off together: one that is still open would be a nasty surprise.
fn microphones(devices: &IMMDeviceEnumerator) -> Vec<IAudioEndpointVolume> {
    let mut seen = Vec::new();
    let mut all = Vec::new();
    for role in [eConsole, eCommunications] {
        unsafe {
            let Ok(d) = devices.GetDefaultAudioEndpoint(eCapture, role) else { continue };
            let id = d.GetId().map(|id| {
                let text = id.to_string().unwrap_or_default();
                CoTaskMemFree(Some(id.0 as _));
                text
            });
            if let (Ok(id), Ok(volume)) = (id, d.Activate(CLSCTX_ALL, None))
                && !seen.contains(&id)
            {
                seen.push(id);
                all.push(volume);
            }
        }
    }
    all
}

fn off(mics: &[IAudioEndpointVolume]) -> bool {
    !mics.is_empty() && mics.iter().all(|m| unsafe { m.GetMute() }.is_ok_and(|m| m.as_bool()))
}

fn toggle() -> Result<()> {
    let devices: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let mics = microphones(&devices);
    let to = !off(&mics);
    for m in &mics {
        unsafe { m.SetMute(to, std::ptr::null())? };
    }
    update(|s| {
        s.mic_off = to && !mics.is_empty();
        s.tell(if mics.is_empty() { About::NoMic } else { About::Mic });
    });
    Ok(())
}

/// A device that tells about itself until this is dropped.
struct Ear {
    volume: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl Ear {
    fn new(volume: IAudioEndpointVolume, callback: IAudioEndpointVolumeCallback) -> Result<Self> {
        unsafe { volume.RegisterControlChangeNotify(&callback)? };
        Ok(Self { volume, callback })
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        let _ = unsafe { self.volume.UnregisterControlChangeNotify(&self.callback) };
    }
}

struct Ears {
    devices: IMMDeviceEnumerator,
    changes: IMMNotificationClient,
    speakers: Option<Ear>,
    mics: Vec<Ear>,
}

impl Ears {
    fn new() -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let changes: IMMNotificationClient = Changes.into();
            devices.RegisterEndpointNotificationCallback(&changes)?;
            let mut e = Self { devices, changes, speakers: None, mics: Vec::new() };
            e.attach();
            Ok(e)
        }
    }

    /// Listen to the devices that are the usual ones now.
    fn attach(&mut self) {
        self.speakers = (|| unsafe {
            let d = self.devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            Ear::new(d.Activate(CLSCTX_ALL, None)?, Speakers.into())
        })()
        .ok();
        let mics = microphones(&self.devices);
        self.mics = mics
            .into_iter()
            .filter_map(|v| {
                let muted = unsafe { v.GetMute() }.is_ok_and(|m| m.as_bool());
                Ear::new(v, Mic { off: AtomicBool::new(muted) }.into()).ok()
            })
            .collect();
        // A device with another volume is not a change of the volume.
        let loud = self.speakers.as_ref().and_then(|s| unsafe {
            Some((percent(s.volume.GetMasterVolumeLevelScalar().ok()?), s.volume.GetMute().ok()?.as_bool()))
        });
        let off = off(&self.mics.iter().map(|m| m.volume.clone()).collect::<Vec<_>>());
        update(|s| {
            if let Some((level, quiet)) = loud {
                s.hear(level, quiet, false);
            }
            s.mic_off = off;
        });
    }
}

impl Drop for Ears {
    fn drop(&mut self) {
        let _ = unsafe { self.devices.UnregisterEndpointNotificationCallback(&self.changes) };
    }
}

fn percent(v: f32) -> u32 {
    (v * 100.0).round() as u32
}

// These run on threads of Windows' sound, which must not wait.

#[implement(IAudioEndpointVolumeCallback)]
struct Speakers;

impl IAudioEndpointVolumeCallback_Impl for Speakers_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if let Some(d) = unsafe { data.as_ref() } {
            update(|s| {
                s.hear(percent(d.fMasterVolume), d.bMuted.as_bool(), d.guidEventContext != OURS);
            });
        }
        Ok(())
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct Mic {
    off: AtomicBool,
}

impl IAudioEndpointVolumeCallback_Impl for Mic_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // Programs for talking change how sensitive it is all the time.
        if let Some(d) = unsafe { data.as_ref() }
            && self.off.swap(d.bMuted.as_bool(), SeqCst) != d.bMuted.as_bool()
        {
            ask(Ask::Mics);
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct Changes;

impl IMMNotificationClient_Impl for Changes_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if role != eMultimedia {
            ask(Ask::Devices);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_changes_by_others_are_news() {
        let mut s = Sound::default();
        assert!(s.hear(40, false, false) && s.news == 0, "it just learned how loud it is");
        assert!(!s.hear(40, false, true) && s.news == 0);
        assert!(s.hear(42, false, true) && s.news == 1);
        assert!(s.hear(50, false, false) && (s.level, s.news) == (50, 1), "the mixer shows it itself");
        assert!(s.hear(50, true, true) && (s.quiet, s.news, s.about) == (true, 2, About::Speakers));
    }

    /// Only listens; changes nothing.
    #[test]
    #[ignore]
    fn knows_the_devices() {
        follow(true);
        std::thread::sleep(std::time::Duration::from_secs(1));
        println!("{:?}", now());
        follow(false);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(now(), Sound::default());
    }
}
