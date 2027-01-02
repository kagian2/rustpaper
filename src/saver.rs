//! The screensaver: after some minutes without anybody, the wallpaper fills
//! every monitor. `engine.rs` draws it; here is when it begins and ends, and
//! the windows it is in. Nothing keeps the display on, so it goes off when
//! Windows is set to.

use std::{cell::Cell, time::Duration};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH},
    Media::Audio::{Endpoints::IAudioMeterInformation, *},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Power::*, Shutdown::LockWorkStation, SystemInformation::GetTickCount},
    UI::{
        Input::{KeyboardAndMouse::*, XboxController::*},
        WindowsAndMessaging::*,
    },
};
use windows_core::{BOOL, w};

use crate::{geom::Rect, media, platform};

/// With nobody there for less than this, it is not worth asking around.
const SOON: u32 = 20_000;
/// Sound that goes on for this long is not just a message that came in.
const LONG: u32 = 3_000;
/// The key or click that started it by hand is let go meanwhile.
const DEAF: u32 = 700;
/// Whoever comes back this early was only reading, and is not locked out.
const GRACE: u32 = 5_000;

/// Milliseconds since Windows started, and when the last key was pressed or
/// the mouse moved. Both start over after 49 days.
pub fn clock() -> (u32, u32) {
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        // In this order, or a key in between would be from the future.
        let _ = GetLastInputInfo(&mut last);
        (GetTickCount(), last.dwTime)
    }
}

/// How long nobody has been there.
#[derive(Default)]
pub struct Idle {
    /// When something last went on that needs the screen.
    busy: Option<u32>,
    /// Since when there is sound.
    loud: Option<u32>,
}

/// Something that needs the screen though nobody touches the PC.
#[derive(Clone, Copy, Default)]
pub struct Signs {
    pub busy: bool,
    pub sound: bool,
}

impl Idle {
    /// Whether it is time. `signs` is only asked when nobody has been there
    /// for a while.
    pub fn due(&mut self, (now, input): (u32, u32), minutes: u32, signs: impl FnOnce() -> Signs) -> bool {
        let alone = now.wrapping_sub(input);
        if alone < SOON {
            *self = Self::default();
            return false;
        }
        let s = signs();
        self.loud = s.sound.then(|| self.loud.unwrap_or(now));
        if s.busy || self.loud.is_some_and(|t| now.wrapping_sub(t) >= LONG) {
            self.busy = Some(now);
        }
        // Like for a key, all of the minutes begin again after a film.
        let quiet = self.busy.map_or(alone, |b| alone.min(now.wrapping_sub(b)));
        quiet >= minutes.clamp(1, 600) * 60_000 && self.loud.is_none()
    }
}

/// A program asked Windows to keep the display on, as players and games do.
fn kept_awake() -> bool {
    let mut state = 0u32;
    let asked = unsafe { CallNtPowerInformation(SystemExecutionState, None, 0, Some(&mut state as *mut _ as _), 4) };
    asked.is_ok() && state & ES_DISPLAY_REQUIRED.0 != 0
}

/// Somebody holds a controller. Windows does not count that as being there.
pub fn pad() -> bool {
    (0..4).any(|i| {
        let mut s = XINPUT_STATE::default();
        unsafe { XInputGetState(i, &mut s) == 0 && used(&s.Gamepad) }
    })
}

/// Sticks never rest in the very middle.
fn used(g: &XINPUT_GAMEPAD) -> bool {
    let sticks = [g.sThumbLX, g.sThumbLY, g.sThumbRX, g.sThumbRY];
    g.wButtons.0 != 0 || g.bLeftTrigger > 40 || g.bRightTrigger > 40 || sticks.iter().any(|s| s.unsigned_abs() > 9000)
}

/// Something can be heard.
fn sound() -> bool {
    (|| -> windows_core::Result<bool> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let meter: IAudioMeterInformation = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
            Ok(meter.GetPeakValue()? > 0.0005)
        }
    })()
    .unwrap_or(false)
}

/// `fullscreen` is known already. `ours`: a wallpaper makes sound itself.
pub fn signs(fullscreen: bool, ours: bool) -> Signs {
    let mut running = BOOL(0);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETSCREENSAVERRUNNING, 0, Some(&mut running as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    Signs {
        busy: fullscreen || running.as_bool() || platform::game_in_front() || kept_awake() || pad() || filled() || media::now().is_some_and(|t| t.playing),
        sound: !ours && sound(),
    }
}

/// Somebody may be back whom Windows does not notice: with a controller, or
/// with a game that took the screen.
pub fn look() {
    if platform::game_in_front() || pad() {
        BACK.set(true);
    }
}

/// A game or film fills a monitor while another window is in use.
fn filled() -> bool {
    platform::monitors().iter().any(|m| {
        let r = m.rect;
        platform::filled(RECT { left: r.l, top: r.t, right: r.r, bottom: r.b })
    })
}

thread_local! {
    /// Where the mouse was when it began, and that somebody came back.
    static MOUSE: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    static BACK: Cell<bool> = const { Cell::new(false) };
    /// Who had the keyboard before.
    static FRONT: Cell<Option<HWND>> = const { Cell::new(None) };
}

extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_SETCURSOR => {
            unsafe { SetCursor(None) };
            return LRESULT(1);
        }
        // Windows sends one of these for every new window, too.
        WM_MOUSEMOVE => {
            let far = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs().max((a.1 - b.1).abs()) > 2;
            if let (Some(was), Some(now)) = (MOUSE.get(), platform::cursor())
                && far(was, now)
            {
                BACK.set(true);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => BACK.set(true),
        // Alt+F4 and what else would close it: the engine does that.
        WM_CLOSE | WM_SYSCOMMAND => return LRESULT(0),
        _ => {}
    }
    unsafe { DefWindowProcW(h, msg, w, l) }
}

/// One that is shown.
pub struct Show {
    began: u32,
    /// The last key or movement that does not count.
    input: u32,
    by_hand: bool,
    /// Locks however short it was there.
    pub at_once: bool,
    /// Has asked Windows to lock, and since when.
    locking: Option<u32>,
}

impl Show {
    /// From here on, whoever moves the mouse is back.
    pub fn new(by_hand: bool) -> Self {
        MOUSE.set(platform::cursor());
        BACK.set(false);
        FRONT.set(None);
        let (now, input) = clock();
        Self { began: now, input, by_hand, at_once: false, locking: None }
    }

    /// Take the keyboard from the window in use, so the key that ends it does
    /// nothing there.
    pub fn front(&mut self, window: Option<HWND>) {
        let Some(w) = window.filter(|w| !w.is_invalid()) else { return };
        unsafe {
            FRONT.set(Some(GetForegroundWindow()).filter(|w| !w.is_invalid()));
            // Windows allows it after minutes without a key.
            let _ = SetForegroundWindow(w);
        }
    }

    pub fn age(&self) -> Duration {
        Duration::from_millis(clock().0.wrapping_sub(self.began) as u64)
    }

    /// Whether somebody is back.
    pub fn ended(&mut self) -> bool {
        let (now, input) = clock();
        if self.by_hand && now.wrapping_sub(self.began) < DEAF {
            self.input = input;
            BACK.set(false);
            MOUSE.set(platform::cursor());
            return false;
        }
        BACK.get() || input != self.input
    }

    /// Lock the PC, if wanted. True once the windows may go: only then, or
    /// everybody would see the desktop for a moment.
    pub fn lock(&mut self, wanted: bool) -> bool {
        let now = clock().0;
        if !wanted || !self.at_once && self.locking.is_none() && now.wrapping_sub(self.began) < GRACE {
            return true;
        }
        match self.locking {
            Some(t) => now.wrapping_sub(t) > 3000,
            None => {
                self.locking = Some(now);
                if let Err(e) = unsafe { LockWorkStation() } {
                    log::warn!("could not lock the PC: {e}");
                    return true;
                }
                false
            }
        }
    }

    pub fn locking(&self) -> bool {
        self.locking.is_some()
    }
}

/// Give the keyboard back. Before the windows go.
pub fn leave() {
    if let Some(w) = FRONT.take() {
        unsafe {
            let mut process = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
            if process == std::process::id() && IsWindowVisible(w).as_bool() {
                let _ = SetForegroundWindow(w);
            }
        }
    }
}

/// An empty window over all others on one monitor. It is black, or lets the
/// desktop through until there is a picture in it.
pub fn window(area: Rect, black: bool) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = w!("RustPaperSaver");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance, lpszClassName: class, hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0), ..Default::default() });
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | if black { WINDOW_EX_STYLE(0) } else { WS_EX_NOREDIRECTIONBITMAP };
        CreateWindowExW(ex, class, w!("RustPaper screensaver"), WS_POPUP | WS_CLIPCHILDREN, area.l, area.t, area.w(), area.h(), None, None, Some(instance), None)
            .context("creating the screensaver's window")
    }
}

/// Above what else is above everything, like the dock and the island.
pub fn raise(window: HWND) {
    unsafe {
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let front = crate::curtain::window();
        if let Some(c) = front {
            let _ = SetWindowPos(c, Some(HWND_TOPMOST), 0, 0, 0, 0, keep);
        }
        let _ = SetWindowPos(window, Some(front.unwrap_or(HWND_TOPMOST)), 0, 0, 0, 0, keep | SWP_SHOWWINDOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u32 = 60_000;
    const QUIET: Signs = Signs { busy: false, sound: false };

    /// The first second since the last key, up to an hour, at which it begins.
    fn begins(start: u32, minutes: u32, signs: impl Fn(u32) -> Signs) -> Option<u32> {
        let mut i = Idle::default();
        (0..3600).find(|s| i.due((start.wrapping_add(s * 1000), start), minutes, || signs(*s)))
    }

    #[test]
    fn begins_after_its_minutes() {
        assert_eq!(begins(0, 10, |_| QUIET), Some(600));
        // The clock of Windows starts over in between.
        assert_eq!(begins(u32::MAX - 5 * MINUTE, 10, |_| QUIET), Some(600));
        assert_eq!(begins(0, 0, |_| QUIET), Some(60));
        let mut i = Idle::default();
        assert!(!i.due((MINUTE, MINUTE - 5000), 1, || panic!("asked too early")));
    }

    #[test]
    fn waits_for_films_and_games() {
        let busy = Signs { busy: true, sound: false };
        assert_eq!(begins(0, 10, |_| busy), None);
        // One that ends after a quarter of an hour.
        assert_eq!(begins(0, 10, |s| if s <= 900 { busy } else { QUIET }), Some(1500));
        // One that began while nobody was there, and is over long since.
        assert_eq!(begins(0, 10, |s| if s == 100 { busy } else { QUIET }), Some(700));
    }

    #[test]
    fn a_message_is_not_music() {
        let loud = Signs { busy: false, sound: true };
        assert_eq!(begins(0, 10, |s| if s % 60 < 3 { loud } else { QUIET }), Some(603));
        assert_eq!(begins(0, 10, |s| if s % 60 < 50 { loud } else { QUIET }), None);
    }

    #[test]
    fn a_pad_on_the_table_is_not_a_player() {
        let rest = XINPUT_GAMEPAD { sThumbLX: 1800, sThumbRY: -2100, bLeftTrigger: 3, ..Default::default() };
        assert!(!used(&rest));
        assert!(used(&XINPUT_GAMEPAD { sThumbLX: i16::MIN, ..rest }));
        assert!(used(&XINPUT_GAMEPAD { wButtons: XINPUT_GAMEPAD_A, ..rest }));
    }

    /// Asks Windows to keep the display on for a moment, the way players do.
    #[test]
    #[ignore]
    fn sees_what_keeps_the_display_on() {
        unsafe {
            println!("before: {}", kept_awake());
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED);
            let on = kept_awake();
            SetThreadExecutionState(ES_CONTINUOUS);
            println!("asked: {on}, after: {}", kept_awake());
            assert!(on);
        }
    }

    #[test]
    #[ignore]
    fn cost_of_asking() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let time = |name: &str, f: &dyn Fn() -> bool| {
            let began = std::time::Instant::now();
            let yes = (0..50).filter(|_| f()).count();
            println!("{name}: {:.0} us, {yes} of 50 times yes", began.elapsed().as_secs_f64() / 50.0 * 1e6);
        };
        time("kept awake", &kept_awake);
        time("pads", &pad);
        time("sound", &sound);
        time("filled", &filled);
        time("all", &|| signs(false, false).busy);
    }
}
