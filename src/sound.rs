//! Sound in and out of this PC, always as 48 kHz stereo, and sound files.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::*,
    Media::{Audio::*, KernelStreaming::WAVE_FORMAT_EXTENSIBLE, MediaFoundation::*, Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT},
    System::{Com::*, Threading::*},
};
use windows_core::{HSTRING, PCWSTR};

pub const RATE: u32 = 48_000;
/// In units of 100 ns.
pub const SECOND: i64 = 10_000_000;

fn format() -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: 3,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// Tells when a device wants something.
struct Bell(HANDLE);

impl Bell {
    fn new() -> Result<Self> {
        Ok(Self(unsafe { CreateEventW(None, false, false, None)? }))
    }
}

impl Drop for Bell {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Where sound comes from.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum From<'a> {
    /// What the speakers in use play.
    Speakers,
    /// The microphone with this id, or the one in use.
    Mic(Option<&'a str>),
}

fn client(id: Option<&str>, flow: EDataFlow, more: u32) -> Result<(IAudioClient, Bell)> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = match id {
            Some(id) => all.GetDevice(PCWSTR(HSTRING::from(id).as_ptr())),
            None => all.GetDefaultAudioEndpoint(flow, eConsole),
        }
        .context("the sound device is not there")?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let how = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | more;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, how, 0, 0, &format().Format, None)?;
        let bell = Bell::new()?;
        client.SetEventHandle(bell.0)?;
        Ok((client, bell))
    }
}

pub struct Out {
    client: IAudioClient,
    to: IAudioRenderClient,
    bell: Bell,
    size: u32,
}

impl Out {
    /// The device with this id, or the one in use.
    pub fn open(id: Option<&str>) -> Result<Self> {
        let (client, bell) = client(id, eRender, 0)?;
        unsafe {
            let (to, size) = (client.GetService()?, client.GetBufferSize()?);
            client.Start()?;
            Ok(Self { client, to, bell, size })
        }
    }

    /// Wait until it wants more, and give it that: pairs of left and right.
    pub fn fill(&mut self, give: impl FnOnce(&mut [f32])) -> Result<()> {
        unsafe {
            // A device that is taken away stops ringing.
            ensure!(WaitForSingleObject(self.bell.0, 500) == WAIT_OBJECT_0, "the sound device stopped");
            let n = self.size - self.client.GetCurrentPadding()?;
            if n > 0 {
                let p = self.to.GetBuffer(n)?;
                let room = std::slice::from_raw_parts_mut(p as *mut f32, n as usize * 2);
                room.fill(0.0);
                give(room);
                self.to.ReleaseBuffer(n, 0)?;
            }
        }
        Ok(())
    }
}

impl Drop for Out {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

pub struct In {
    client: IAudioClient,
    from: IAudioCaptureClient,
    bell: Bell,
}

impl In {
    pub fn open(from: From) -> Result<Self> {
        let (client, bell) = match from {
            From::Speakers => client(None, eRender, AUDCLNT_STREAMFLAGS_LOOPBACK)?,
            From::Mic(id) => client(id, eCapture, 0)?,
        };
        unsafe {
            let from = client.GetService()?;
            client.Start()?;
            Ok(Self { client, from, bell })
        }
    }

    /// Hand over all that came, waiting this long for something. Each piece
    /// comes with the time it was heard, counted like Windows' fine clock.
    pub fn take(&mut self, ms: u32, mut each: impl FnMut(&[f32], i64)) -> Result<()> {
        unsafe {
            if ms > 0 {
                WaitForSingleObject(self.bell.0, ms);
            }
            while self.from.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags, mut when) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                self.from.GetBuffer(&mut data, &mut n, &mut flags, None, Some(&mut when))?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    each(&vec![0.0; n as usize * 2], when as i64);
                } else {
                    each(std::slice::from_raw_parts(data as *const f32, n as usize * 2), when as i64);
                }
                self.from.ReleaseBuffer(n)?;
            }
        }
        Ok(())
    }
}

impl Drop for In {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// All of a sound file, or a film's sound, but no more than so many seconds.
pub fn decode(path: &Path, longest: u32) -> Result<Vec<f32>> {
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let r = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None).context("Windows cannot play this file")?;
        let sound = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(sound, true).context("There is no sound in this file")?;
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 8)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * 8)?;
        r.SetCurrentMediaType(sound, None, &t).context("Windows cannot play this sound")?;
        let (mut all, most) = (Vec::new(), (longest * RATE * 2) as usize);
        while all.len() < most {
            let (mut flags, mut sample) = (0, None);
            r.ReadSample(sound, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if let Some(s) = sample {
                let b = s.ConvertToContiguousBuffer()?;
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n))?;
                all.extend_from_slice(std::slice::from_raw_parts(p as *const f32, n as usize / 4));
                b.Unlock()?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        all.truncate(most);
        ensure!(!all.is_empty(), "There is no sound in this file");
        Ok(all)
    }
}

/// A file of 16 bits that every program can read.
#[cfg(test)]
pub fn wav(all: &[f32]) -> Vec<u8> {
    let n = all.len() as u32 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + n).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 2].iter().flat_map(|v| v.to_le_bytes()));
    out.extend([RATE, RATE * 4].iter().flat_map(|v| v.to_le_bytes()));
    out.extend([4u16, 16].iter().flat_map(|v| v.to_le_bytes()));
    out.extend(b"data");
    out.extend(n.to_le_bytes());
    out.extend(all.iter().flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()));
    out
}
