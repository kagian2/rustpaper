//! Clicks for web wallpapers. The desktop belongs to Explorer, which gets
//! every click as before; one that lands on nothing, neither an icon nor a
//! window, is passed on to the page behind it too.

use std::{
    sync::{
        Mutex,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    System::{Com::*, Variant::{VT_DISPATCH, VT_I4}},
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::Interface;

use crate::platform;

type Point = (i32, i32);

/// A press or a release, and where on the screen.
pub type Tap = (bool, Point);

/// Without an answer after this long, there was something.
const PATIENCE: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Up,
    /// Pressed on the desktop, maybe on an icon. `released`: over already.
    Asking { at: Point, since: Instant, released: bool },
    /// The page has the press.
    Down { last: Point },
    /// Pressed somewhere else.
    Elsewhere,
}

/// What the mouse button does, told to a page. Asks nobody by itself.
struct Finger(State);

impl Finger {
    /// `down` now, `brief`: it was in between. `at` is the mouse while it is
    /// over the desktop. `ask` is called for a press, and `empty` its answer.
    fn step(&mut self, now: Instant, down: bool, brief: bool, at: Option<Point>, ask: impl FnOnce(Point), empty: impl FnOnce() -> Option<bool>) -> Vec<Tap> {
        let mut out = Vec::new();
        self.0 = match self.0 {
            State::Up if down || brief => match at {
                Some(at) => {
                    ask(at);
                    State::Asking { at, since: now, released: !down }
                }
                None if down => State::Elsewhere,
                None => State::Up,
            },
            State::Up => State::Up,
            State::Asking { at, since, released } => {
                let released = released || !down;
                match empty() {
                    Some(true) => {
                        out.push((true, at));
                        if released {
                            out.push((false, at));
                        }
                    }
                    None if now.duration_since(since) < PATIENCE => {
                        self.0 = State::Asking { at, since, released };
                        return out;
                    }
                    _ => {
                        self.0 = if down { State::Elsewhere } else { State::Up };
                        return out;
                    }
                }
                if released && down {
                    // Pressed again meanwhile; that one goes by.
                    State::Elsewhere
                } else if released {
                    State::Up
                } else {
                    State::Down { last: at }
                }
            }
            State::Down { last } => {
                let last = at.unwrap_or(last);
                if down {
                    State::Down { last }
                } else {
                    out.push((false, last));
                    State::Up
                }
            }
            State::Elsewhere if down => State::Elsewhere,
            State::Elsewhere => State::Up,
        };
        out
    }
}

pub struct Clicks {
    finger: Finger,
    looked: Option<Instant>,
    questions: Option<SyncSender<(Point, u64)>>,
    /// Counts presses, so a late answer is not taken for another one's.
    count: u64,
}

/// The last answer: to which press, and whether nothing was there.
static ANSWER: Mutex<(u64, bool)> = Mutex::new((0, false));

impl Default for Clicks {
    fn default() -> Self {
        Self { finger: Finger(State::Up), looked: None, questions: None, count: 0 }
    }
}

impl Clicks {
    /// Look at the button, as often as the page is drawn.
    pub fn look(&mut self, at: Option<Point>) -> Vec<Tap> {
        let now = Instant::now();
        let fresh = self.looked.replace(now).is_some_and(|t| now.duration_since(t) < Duration::from_millis(250));
        let state = unsafe {
            let left = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
            GetAsyncKeyState(left.0 as i32)
        };
        // Windows remembers a press from any time ago.
        let brief = fresh && state & 1 != 0 && state >= 0;
        if !fresh {
            // Pressed while nobody looked, so nobody knows where.
            self.finger.0 = if state < 0 { State::Elsewhere } else { State::Up };
        }
        let sender = self.questions.get_or_insert_with(|| {
            let (tx, rx) = sync_channel(4);
            crate::load::spawn(move || answer(rx));
            tx
        });
        let count = &mut self.count;
        let asked = *count;
        let ask = |p: Point| {
            *count += 1;
            // A thread that hangs with Explorer takes no more questions.
            let _ = sender.try_send((p, *count));
        };
        let empty = || {
            let a = *ANSWER.lock().unwrap();
            (a.0 == asked).then_some(a.1)
        };
        self.finger.step(now, state < 0, brief, at, ask, empty)
    }

    /// No page wants to know any more.
    pub fn stop(&mut self) {
        if self.questions.is_some() {
            *self = Self { count: self.count, ..Default::default() };
        }
    }
}

/// Explorer may take its time, so it is asked from a thread of its own.
fn answer(questions: Receiver<(Point, u64)>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    for ((x, y), count) in questions {
        let nothing = empty(x, y);
        *ANSWER.lock().unwrap() = (count, nothing);
    }
}

fn empty(x: i32, y: i32) -> bool {
    let window = unsafe { WindowFromPoint(POINT { x, y }) };
    match platform::class_name(window).as_str() {
        // Icons are turned off.
        "Progman" | "WorkerW" | "SHELLDLL_DefView" => true,
        "SysListView32" => on_icon(window, x, y) == Some(false),
        _ => false,
    }
}

/// Whether there is an icon, or its name, at this point of a list of them.
fn on_icon(list: HWND, x: i32, y: i32) -> Option<bool> {
    unsafe {
        let mut found = std::ptr::null_mut();
        AccessibleObjectFromWindow(list, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut found).ok()?;
        let icons = IAccessible::from_raw(found);
        let hit = icons.accHitTest(x, y).ok()?;
        let hit = &hit.Anonymous.Anonymous;
        match hit.vt {
            // 0 is the list itself.
            VT_I4 => Some(hit.Anonymous.lVal != 0),
            VT_DISPATCH => Some(true),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Hand {
        finger: Finger,
        asked: u32,
        now: Instant,
    }

    impl Hand {
        fn new() -> Self {
            Self { finger: Finger(State::Up), asked: 0, now: Instant::now() }
        }

        /// A frame later.
        fn see(&mut self, down: bool, brief: bool, at: Option<Point>, empty: Option<bool>) -> Vec<Tap> {
            self.now += Duration::from_millis(33);
            let asked = &mut self.asked;
            self.finger.step(self.now, down, brief, at, |_| *asked += 1, || empty)
        }
    }

    #[test]
    fn a_click_on_nothing_arrives() {
        let mut h = Hand::new();
        assert_eq!(h.see(false, false, Some((5, 5)), None), []);
        assert_eq!(h.see(true, false, Some((5, 5)), None), []);
        assert_eq!(h.see(true, false, Some((6, 5)), Some(true)), [(true, (5, 5))]);
        assert_eq!(h.see(true, false, Some((9, 9)), None), []);
        // Let go over a window: where it was last.
        assert_eq!(h.see(false, false, None, None), [(false, (9, 9))]);
        assert_eq!((h.asked, h.finger.0), (1, State::Up));
    }

    #[test]
    fn a_short_one_does_too() {
        let mut h = Hand::new();
        assert_eq!(h.see(false, true, Some((5, 5)), None), []);
        assert_eq!(h.see(false, false, Some((7, 7)), Some(true)), [(true, (5, 5)), (false, (5, 5))]);
        // Let go before the answer.
        h.see(true, false, Some((1, 1)), None);
        h.see(false, false, Some((1, 1)), None);
        assert_eq!(h.see(false, false, None, Some(true)), [(true, (1, 1)), (false, (1, 1))]);
        assert_eq!(h.finger.0, State::Up);
    }

    #[test]
    fn icons_and_windows_keep_theirs() {
        let mut h = Hand::new();
        h.see(true, false, Some((5, 5)), None);
        assert_eq!(h.see(true, false, Some((5, 5)), Some(false)), []);
        assert_eq!(h.finger.0, State::Elsewhere);
        h.see(false, false, Some((5, 5)), None);
        // Pressed on a window that closed, and pulled over the desktop.
        h.see(true, false, None, None);
        assert_eq!(h.see(true, false, Some((5, 5)), None), []);
        assert_eq!((h.asked, h.finger.0), (1, State::Elsewhere));
        h.see(false, false, Some((5, 5)), None);
        assert_eq!(h.finger.0, State::Up);
    }

    #[test]
    fn no_answer_is_no_click() {
        let mut h = Hand::new();
        h.see(true, false, Some((5, 5)), None);
        for _ in 0..20 {
            assert_eq!(h.see(true, false, Some((5, 5)), None), []);
        }
        assert_eq!(h.finger.0, State::Elsewhere);
    }

    /// Asks the real desktop about each of its icons. Only looks.
    #[test]
    #[ignore]
    fn finds_the_icons() {
        use windows::Win32::System::Variant::VARIANT;
        use windows_core::w;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut view = HWND::default();
            for class in [w!("Progman"), w!("WorkerW")] {
                let mut top = None;
                while let Ok(h) = FindWindowExW(None, top, class, None) {
                    if let Ok(v) = FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), None) {
                        view = v;
                    }
                    top = Some(h);
                }
            }
            let list = FindWindowExW(Some(view), None, w!("SysListView32"), None).unwrap();
            if !windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(list).as_bool() {
                return println!("icons are turned off, so every click is on nothing");
            }
            let mut found = std::ptr::null_mut();
            AccessibleObjectFromWindow(list, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut found).unwrap();
            let icons = IAccessible::from_raw(found);
            let count = icons.accChildCount().unwrap();
            let (mut hit, mut right, mut bottom) = (0, 0, 0);
            for i in 1..=count {
                let (mut l, mut t, mut w, mut h) = (0, 0, 0, 0);
                icons.accLocation(&mut l, &mut t, &mut w, &mut h, &VARIANT::from(i)).unwrap();
                hit += (on_icon(list, l + w / 2, t + h / 3) == Some(true)) as i32;
                (right, bottom) = (right.max(l + w), bottom.max(t + h));
            }
            let began = Instant::now();
            let beside = on_icon(list, right + 3, bottom + 3);
            println!("{hit} of {count} icons, beside them {beside:?}, {:?}", began.elapsed());
            assert!(hit == count && beside == Some(false));
        }
    }
}
