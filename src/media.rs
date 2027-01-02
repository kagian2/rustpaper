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
    Foundation::TypedEventHandler,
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
static BUTTONS: Mutex<Option<Sender<Option<Button>>>> = Mutex::new(None);
/// How soon a player's news are read when it does not send any itself.
const SELDOM: Duration = Duration::from_secs(5);
/// Who wants to know, as bits.
pub const ISLAND: u8 = 1;
pub const WALLPAPER: u8 = 2;
pub const STRIP: u8 = 4;
pub const WIDGETS: u8 = 8;
pub const PLUGINS: u8 = 16;
pub const DOCK: u8 = 32;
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
        crate::widgets::poke();
    }
    if let Some(s) = &*BUTTONS.lock().unwrap() {
        let _ = s.send(Some(b));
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
    let news = sender.clone();
    *BUTTONS.lock().unwrap() = Some(sender);
    crate::load::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Err(e) = follow(&news, &buttons) {
            log::warn!("now playing: {e:#}");
        }
        *NOW.lock().unwrap() = None;
        RUNNING.store(false, SeqCst);
    });
}

/// Has the player say when something changes, for as long as this exists.
struct Ears {
    session: Option<GlobalSystemMediaTransportControlsSession>,
    tokens: [i64; 3],
}

impl Ears {
    fn new(session: Option<GlobalSystemMediaTransportControlsSession>, news: &Sender<Option<Button>>) -> Self {
        let mut tokens = [0; 3];
        if let Some(s) = &session {
            // One closure per kind of news, as each has a type of its own.
            macro_rules! tell {
                () => {{
                    let news = news.clone();
                    TypedEventHandler::new(move |_, _| {
                        let _ = news.send(None);
                        Ok(())
                    })
                }};
            }
            tokens = [
                s.MediaPropertiesChanged(&tell!()).unwrap_or(0),
                s.PlaybackInfoChanged(&tell!()).unwrap_or(0),
                s.TimelinePropertiesChanged(&tell!()).unwrap_or(0),
            ];
        }
        Self { session, tokens }
    }
}

impl Drop for Ears {
    fn drop(&mut self) {
        if let Some(s) = &self.session {
            let _ = s.RemoveMediaPropertiesChanged(self.tokens[0]);
            let _ = s.RemovePlaybackInfoChanged(self.tokens[1]);
            let _ = s.RemoveTimelinePropertiesChanged(self.tokens[2]);
        }
    }
}

fn follow(news: &Sender<Option<Button>>, buttons: &Receiver<Option<Button>>) -> Result<()> {
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?;
    let other = news.clone();
    let token = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        let _ = other.send(None);
        Ok(())
    }))?;
    let done = listen(&manager, news, buttons);
    let _ = manager.RemoveCurrentSessionChanged(token);
    done
}

fn listen(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    news: &Sender<Option<Button>>,
    buttons: &Receiver<Option<Button>>,
) -> Result<()> {
    // Covers often arrive a little after the title.
    let mut tries = 0;
    let mut ears = Ears::new(None, news);
    while WANTED.load(SeqCst) != 0 {
        let session = manager.GetCurrentSession().ok();
        if session != ears.session {
            ears = Ears::new(session.clone(), news);
        }
        let old = now();
        let new = session.as_ref().and_then(|s| read(s, old.as_ref(), &mut tries).ok()).filter(|t| !t.title.is_empty());
        let waiting = new.as_ref().is_some_and(|t| t.cover.is_none()) && tries < 5;
        let told = |t: &Option<Track>| t.as_ref().map(|t| (t.playing, t.cover_id, t.title.clone(), t.artist.clone()));
        let other = told(&old) != told(&new);
        *NOW.lock().unwrap() = new;
        if other {
            crate::widgets::poke();
        }
        match buttons.recv_timeout(if waiting { Duration::from_millis(700) } else { SELDOM }) {
            Ok(Some(b)) => {
                if let Some(s) = &session {
                    let _ = match b {
                        Button::Previous => s.TrySkipPreviousAsync()?.join(),
                        Button::Toggle => s.TryTogglePlayPauseAsync()?.join(),
                        Button::Next => s.TrySkipNextAsync()?.join(),
                    };
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
            // Players send several at once; read them together.
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(100));
                let mut later = None;
                while let Ok(b) = buttons.try_recv() {
                    later = later.or(b);
                }
                if let Some(b) = later {
                    let _ = news.send(Some(b));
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
