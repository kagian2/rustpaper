//! What the speakers are playing, as 64 loudness bands. The capture thread
//! only exists while a visible wallpaper listens.

use std::{
    f32::consts::PI,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use windows::Win32::{Media::Audio::*, System::Com::*};

pub type Bands = [f32; 64];
pub const SILENCE: Bands = [0.0; 64];

/// Who is listening, as bits.
pub const WALLPAPER: u8 = 1;
pub const ISLAND: u8 = 2;
pub const WIDGETS: u8 = 4;
static WANTED: AtomicU8 = AtomicU8::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static BANDS: Mutex<Bands> = Mutex::new(SILENCE);
const N: usize = 2048;

pub fn bands() -> Bands {
    *BANDS.lock().unwrap()
}

pub fn listen(who: u8, on: bool) {
    if on {
        WANTED.fetch_or(who, SeqCst);
    } else {
        WANTED.fetch_and(!who, SeqCst);
    }
    if on && !RUNNING.swap(true, SeqCst) {
        crate::load::spawn(|| {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            while WANTED.load(SeqCst) != 0 {
                // Fails when the output device changes; the next try finds the new one.
                if let Err(e) = capture() {
                    log::warn!("audio capture: {e:#}");
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            *BANDS.lock().unwrap() = SILENCE;
            RUNNING.store(false, SeqCst);
        });
    }
}

fn capture() -> Result<()> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = client.GetMixFormat()?;
        let (rate, channels, bits) =
            ((*format).nSamplesPerSec as f32, (*format).nChannels as usize, (*format).wBitsPerSample);
        let ready =
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, format, None);
        CoTaskMemFree(Some(format as _));
        ready?;
        if bits != 32 {
            bail!("unexpected {bits}-bit mix format");
        }
        let input: IAudioCaptureClient = client.GetService()?;
        client.Start()?;

        let mut ring = vec![0f32; N];
        let mut level = SILENCE;
        while WANTED.load(SeqCst) != 0 {
            std::thread::sleep(Duration::from_millis(30));
            let mut fresh = false;
            while input.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                input.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    ring.extend(std::iter::repeat_n(0.0, frames as usize));
                } else {
                    let s = std::slice::from_raw_parts(data as *const f32, frames as usize * channels);
                    ring.extend(s.chunks_exact(channels).map(|c| c.iter().sum::<f32>() / channels as f32));
                    fresh = true;
                }
                input.ReleaseBuffer(frames)?;
            }
            ring.drain(..ring.len() - N);
            let now = if fresh { analyse(&ring, rate) } else { SILENCE };
            for (l, n) in level.iter_mut().zip(now) {
                // Jump up, fall back slowly.
                *l = if n > *l { *l * 0.4 + n * 0.6 } else { *l * 0.82 + n * 0.18 };
            }
            *BANDS.lock().unwrap() = level;
        }
        Ok(())
    }
}

/// Spectrum in 64 bands from 40 Hz to 16 kHz, evenly spaced by pitch.
fn analyse(samples: &[f32], rate: f32) -> Bands {
    let mut re: Vec<f32> = samples
        .iter()
        .enumerate()
        .map(|(i, s)| s * (0.5 - 0.5 * (2.0 * PI * i as f32 / N as f32).cos()))
        .collect();
    let mut im = vec![0.0; N];
    fft(&mut re, &mut im);
    let bin = |f: f32| (f * N as f32 / rate) as usize;
    std::array::from_fn(|b| {
        let edge = |i: usize| 40.0 * 400f32.powf(i as f32 / 64.0);
        let lo = bin(edge(b)).clamp(1, N / 2 - 1);
        let hi = bin(edge(b + 1)).clamp(lo + 1, N / 2);
        let peak = (lo..hi).map(|i| re[i].hypot(im[i])).fold(0.0, f32::max) * 4.0 / N as f32;
        // -60 dB is 0, full scale is 1.
        (1.0 + 20.0 * peak.max(1e-9).log10() / 60.0).clamp(0.0, 1.0)
    })
}

fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let shift = usize::BITS - n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> shift;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        for k in 0..len / 2 {
            let (s, c) = (-2.0 * PI * k as f32 / len as f32).sin_cos();
            for a in (k..n).step_by(len) {
                let b = a + len / 2;
                let (x, y) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                re[a] += x;
                im[a] += y;
            }
        }
        len *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_lands_in_its_band() {
        let tone: Vec<f32> = (0..N).map(|i| (2.0 * PI * 1000.0 * i as f32 / 48000.0).sin()).collect();
        let b = analyse(&tone, 48000.0);
        let loudest = (0..64).max_by(|&x, &y| b[x].total_cmp(&b[y])).unwrap();
        let expected = (64.0 * (1000f32 / 40.0).ln() / 400f32.ln()) as usize;
        assert!(loudest.abs_diff(expected) <= 1, "band {loudest}, expected {expected}");
        assert!(b[loudest] > 0.95 && b[5] < 0.3 && b[60] < 0.3);
        assert_eq!(analyse(&vec![0.0; N], 48000.0), SILENCE);
    }
}
