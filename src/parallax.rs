//! Pictures and films move a little with the mouse, as if seen through a
//! window. Windows says when the mouse begins to move, so nothing here runs
//! while it rests, or while no picture is in sight.

use std::{cell::Cell, time::{Duration, Instant}};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::geom::Rect;

/// Seconds until most of the way is done.
const SOFT: f32 = 0.22;
/// Closer than this, in shares of the whole way, nobody sees a difference.
const CLOSE: f32 = 0.004;

/// Where the picture of one screen is, from -1 to 1 each way.
#[derive(Clone, Copy, Debug, Default)]
pub struct Drift {
    pub at: [f32; 2],
    to: [f32; 2],
    speed: [f32; 2],
    last: Option<Instant>,
}

impl Drift {
    /// The mouse is here on this screen. True if that starts a movement.
    pub fn aim(&mut self, (x, y): (i32, i32), (w, h): (i32, i32)) -> bool {
        let part = |v: i32, size: i32| (v as f32 / size.max(1) as f32 * 2.0 - 1.0).clamp(-1.0, 1.0);
        self.to = [part(x, w), part(y, h)];
        self.moving()
    }

    pub fn moving(&self) -> bool {
        (0..2).any(|i| (self.to[i] - self.at[i]).abs() > CLOSE || self.speed[i].abs() > CLOSE)
    }

    pub fn step(&mut self, now: Instant) {
        // After a rest there is no time to catch up with.
        let dt = self.last.map_or(0.016, |l| now.duration_since(l).as_secs_f32().min(0.05));
        self.last = Some(now);
        for i in 0..2 {
            // A spring that never swings over.
            let pull = 2.0 / SOFT;
            let away = self.at[i] - self.to[i];
            let push = (self.speed[i] + pull * away) * dt;
            let fade = (-pull * dt).exp();
            self.speed[i] = (self.speed[i] - pull * push) * fade;
            self.at[i] = self.to[i] + (away + push) * fade;
        }
        if !self.moving() {
            (self.speed, self.last) = ([0.0; 2], None);
        }
    }
}

/// The part of a picture to show, `scale` and `offset` as in `place`, moved by
/// `drift`. It never leaves what would be shown without: that is cut a little
/// smaller, except where bars leave room.
pub fn moved((mut scale, mut offset): ([f32; 2], [f32; 2]), strength: u32, drift: [f32; 2], whole: bool) -> ([f32; 2], [f32; 2]) {
    let most = strength.min(100) as f32 / 100.0 * 0.04;
    for i in 0..2 {
        let to = drift[i].clamp(-1.0, 1.0);
        if whole {
            offset[i] += to * (most * scale[i]).min(((scale[i] - 1.0) / 2.0).max(0.0));
        } else {
            let less = scale[i] * (1.0 - 1.0 / (1.0 + 2.0 * most));
            offset[i] += less / 2.0 * (1.0 + to);
            scale[i] -= less;
        }
    }
    (scale, offset)
}

thread_local! {
    /// The mouse moved since somebody asked last.
    static STIRRED: Cell<bool> = const { Cell::new(false) };
    static LISTENS: Cell<bool> = const { Cell::new(false) };
}

fn listen(window: Option<HWND>) -> Result<()> {
    // Mice, wherever they are used. Without a window: not any more.
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if window.is_some() { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: window.unwrap_or_default(),
    };
    Ok(unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32)? })
}

extern "system" fn ear_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        // Once is enough: a mouse says a thousand times a second that it moves.
        if LISTENS.replace(false) {
            let _ = listen(None);
        }
        STIRRED.set(true);
    }
    unsafe { DefWindowProcW(h, msg, w, l) }
}

/// Waits for the mouse to move, for the thread it belongs to.
#[derive(Default)]
pub struct Ear {
    window: Option<HWND>,
    /// The mouse moved, but not over a picture: ask again only then.
    later: Option<Instant>,
}

impl Ear {
    /// Wake this thread when the mouse moves. Until then it costs nothing.
    pub fn open(&mut self) {
        if LISTENS.get() || self.later.is_some_and(|t| t > Instant::now()) {
            return;
        }
        self.later = None;
        if let Err(e) = self.try_open() {
            log::warn!("the mouse is not heard: {e:#}");
            self.later = Some(Instant::now() + Duration::from_secs(60));
        }
    }

    fn try_open(&mut self) -> Result<()> {
        let window = match self.window {
            Some(w) => w,
            None => unsafe {
                let instance = GetModuleHandleW(None)?.into();
                let class = w!("RustPaperEar");
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(ear_proc), hInstance: instance, lpszClassName: class, ..Default::default() });
                let w = CreateWindowExW(WINDOW_EX_STYLE(0), class, None, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance), None)?;
                *self.window.insert(w)
            },
        };
        listen(Some(window))?;
        LISTENS.set(true);
        Ok(())
    }

    /// Nobody can see a picture, or this is off.
    pub fn close(&mut self) {
        self.later = None;
        STIRRED.set(false);
        if LISTENS.replace(false) {
            let _ = listen(None);
        }
    }

    pub fn heard(&self) -> bool {
        STIRRED.replace(false)
    }

    /// What was heard was of no use. Somebody works in a window, and the next
    /// thousand would not be either.
    pub fn wait(&mut self) {
        self.later = Some(Instant::now() + Duration::from_millis(250));
    }

    /// When to call `open` again.
    pub fn next(&self) -> Option<Instant> {
        self.later
    }
}

/// Where the mouse is on this screen.
pub fn inside(area: Rect, at: Option<(i32, i32)>) -> Option<(i32, i32)> {
    let (x, y) = at?;
    ((area.l..area.r).contains(&x) && (area.t..area.b).contains(&y)).then_some((x - area.l, y - area.t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glides_there_and_rests() {
        let (mut d, start) = (Drift::default(), Instant::now());
        assert!(!d.moving());
        assert!(d.aim((1920, 540), (1920, 1080)));
        let (mut steps, mut was) = (0, 0.0);
        while d.moving() {
            steps += 1;
            d.step(start + Duration::from_millis(33 * steps));
            assert!(d.at[0] >= was && d.at[0] <= 1.0, "{} after {was}", d.at[0]);
            was = d.at[0];
            assert!(steps < 60, "never rests");
        }
        assert!(d.at[0] > 0.99 && d.at[1] == 0.0);
        // The mouse did not go anywhere else.
        assert!(!d.aim((1920, 540), (1920, 1080)));
    }

    #[test]
    fn a_rest_is_not_made_up_for() {
        let (mut d, start) = (Drift::default(), Instant::now());
        d.aim((0, 0), (100, 100));
        d.step(start);
        d.step(start + Duration::from_secs(60));
        assert!(d.at[0] > -0.5, "{}", d.at[0]);
    }

    #[test]
    fn stays_inside_the_picture() {
        let shown = ([0.5, 1.0], [0.5, 0.0]);
        for to in [-1.0, 0.0, 1.0] {
            let (s, o) = moved(shown, 100, [to, to], false);
            for i in 0..2 {
                assert!(o[i] >= shown.1[i] - 1e-6 && o[i] + s[i] <= shown.1[i] + shown.0[i] + 1e-6, "{s:?} {o:?}");
            }
            // The shape stays.
            assert!((s[0] / s[1] - 0.5).abs() < 1e-6);
        }
        let (s, o) = moved(shown, 100, [0.0, 0.0], false);
        assert!((o[1] + s[1] / 2.0 - 0.5).abs() < 1e-6);
        assert_eq!(moved(shown, 0, [1.0, 1.0], false), shown);
    }

    #[test]
    fn bars_are_room_to_move() {
        // Bars at the sides, none above.
        let shown = ([2.0, 1.0], [-0.5, 0.0]);
        let (s, o) = moved(shown, 100, [1.0, 1.0], true);
        assert_eq!((s, o[1]), (shown.0, 0.0));
        assert!((o[0] + 0.42).abs() < 1e-6);
        // All of the picture is still there.
        assert!(o[0] <= 0.0 && o[0] + s[0] >= 1.0);
        let (_, o) = moved(([1.02, 1.0], [-0.01, 0.0]), 100, [1.0, 0.0], true);
        assert!(o[0].abs() < 1e-6);
    }

    /// Asks Windows, and hears nothing without a window of ours in sight.
    #[test]
    fn listens_and_stops() {
        let mut ear = Ear::default();
        ear.open();
        assert!(LISTENS.get(), "Windows refused");
        ear.close();
        assert!(!LISTENS.get() && !ear.heard() && ear.next().is_none());
    }
}
