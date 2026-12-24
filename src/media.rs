//! What is playing, from Windows' own media controls (Spotify, browsers and
//! most players take part), and the buttons for it.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use image::{RgbaImage, imageops::FilterType};
use windows::{
    Media::Control::*,
    Storage::Streams::{DataReader, IRandomAccessStreamReference},
    Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Button {
    Previous,
    Toggle,
    Next,
}

#[derive(Clone)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Seconds, as of `seen`. A length of 0 is unknown.
    pub position: f64,
    pub length: f64,
    pub seen: Instant,
    /// Counts covers, so the reader knows when to load one again.
    pub cover_id: u32,
    pub cover: Option<std::sync::Arc<RgbaImage>>,
}

impl Track {
    pub fn at(&self) -> f64 {
        let on = if self.playing { self.seen.elapsed().as_secs_f64() } else { 0.0 };
        (self.position + on).min(self.length)
    }
}

static NOW: Mutex<Option<Track>> = Mutex::new(None);
static BUTTONS: Mutex<Option<Sender<Button>>> = Mutex::new(None);
/// Who wants to know, as bits.
pub const ISLAND: u8 = 1;
pub const WALLPAPER: u8 = 2;
pub const STRIP: u8 = 4;
static WANTED: AtomicU8 = AtomicU8::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);

pub fn now() -> Option<Track> {
    NOW.lock().unwrap().clone()
}

pub fn press(b: Button) {
    if let Some(t) = NOW.lock().unwrap().as_mut().filter(|_| b == Button::Toggle) {
        // Shown at once; the player confirms a moment later.
        (t.position, t.seen) = (t.at(), Instant::now());
        t.playing = !t.playing;
    }
    if let Some(s) = &*BUTTONS.lock().unwrap() {
        let _ = s.send(b);
    }
}

pub fn watch(who: u8, on: bool) {
    if !on {
        WANTED.fetch_and(!who, SeqCst);
        return;
    }
    WANTED.fetch_or(who, SeqCst);
    if RUNNING.swap(true, SeqCst) {
        return;
    }
    let (sender, buttons) = channel();
    *BUTTONS.lock().unwrap() = Some(sender);
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Err(e) = follow(&buttons) {
            log::warn!("now playing: {e:#}");
        }
        *NOW.lock().unwrap() = None;
        RUNNING.store(false, SeqCst);
    });
}

fn follow(buttons: &Receiver<Button>) -> Result<()> {
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?;
    // Covers often arrive a little after the title.
    let mut tries = 0;
    while WANTED.load(SeqCst) != 0 {
        let session = manager.GetCurrentSession().ok();
        let old = now();
        let new = session.as_ref().and_then(|s| read(s, old.as_ref(), &mut tries).ok()).filter(|t| !t.title.is_empty());
        *NOW.lock().unwrap() = new;
        match buttons.recv_timeout(Duration::from_millis(700)) {
            Ok(b) => {
                if let Some(s) = &session {
                    let _ = match b {
                        Button::Previous => s.TrySkipPreviousAsync()?.join(),
                        Button::Toggle => s.TryTogglePlayPauseAsync()?.join(),
                        Button::Next => s.TrySkipNextAsync()?.join(),
                    };
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn read(s: &GlobalSystemMediaTransportControlsSession, old: Option<&Track>, tries: &mut u32) -> Result<Track> {
    let about = s.TryGetMediaPropertiesAsync()?.join()?;
    let (title, artist) = (about.Title()?.to_string_lossy(), about.Artist()?.to_string_lossy());
    let playing = s.GetPlaybackInfo()?.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let time = s.GetTimelineProperties()?;
    let seconds = |t: windows::Foundation::TimeSpan| t.Duration as f64 / 1e7;
    let length = seconds(time.EndTime()?).max(0.0);
    let mut position = seconds(time.Position()?);
    // Players report now and then; add the time since. Both count in 100 ns from 1601.
    let clock = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    let clock = (clock.dwHighDateTime as i64) << 32 | clock.dwLowDateTime as i64;
    let age = (clock - time.LastUpdatedTime()?.UniversalTime) as f64 / 1e7;
    if playing && (0.0..86400.0).contains(&age) {
        position += age;
    }
    let same = old.filter(|o| o.title == title && o.artist == artist);
    if same.is_none() {
        *tries = 0;
    }
    let (mut cover, mut cover_id) = match same {
        Some(o) => (o.cover.clone(), o.cover_id),
        None => (None, old.map_or(0, |o| o.cover_id) + 1),
    };
    if cover.is_none() && *tries < 5 {
        *tries += 1;
        cover = about.Thumbnail().map_err(Into::into).and_then(|t| picture(&t)).ok().map(Into::into);
        cover_id += cover.is_some() as u32;
    }
    Ok(Track { title, artist, playing, position: position.min(length), length, seen: Instant::now(), cover_id, cover })
}

fn picture(from: &IRandomAccessStreamReference) -> Result<RgbaImage> {
    let stream = from.OpenReadAsync()?.join()?;
    let size = stream.Size()?.min(16 << 20) as u32;
    let reader = DataReader::CreateDataReader(&stream)?;
    reader.LoadAsync(size)?.join()?;
    let mut bytes = vec![0; reader.UnconsumedBufferLength()? as usize];
    reader.ReadBytes(&mut bytes)?;
    // Always square, cut from the middle.
    Ok(image::load_from_memory(&bytes)?.resize_to_fill(192, 192, FilterType::Triangle).into_rgba8())
}
