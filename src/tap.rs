//! Listens to the keyboard for Alt+Tab and the Windows key alone, when
//! RustPaper's own switcher or Start menu takes their place.
//!
//! Windows asks here before it passes any key on, so nothing in this file may
//! take time: it only notes what happened and wakes someone else. No key is
//! stored or passed anywhere.

use std::{
    sync::{
        Once, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    thread::Thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{clips, config::Config, genie, grab, overview, platform, shell, start, switcher, tile::{self, Way, Word}};

static TAB: AtomicBool = AtomicBool::new(false);
static START: AtomicBool = AtomicBool::new(false);
/// Anything at all needs the keys.
static WANTED: AtomicBool = AtomicBool::new(false);
/// A game was in front when the Windows key went down: its keys are its own.
static GAME: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// The Windows key is down, and nothing else was pressed since.
static ALONE: AtomicBool = AtomicBool::new(false);
/// A game had the screen for itself when Alt or the Windows key went down.
static EXCLUSIVE: AtomicBool = AtomicBool::new(false);
static LOOKER: OnceLock<Thread> = OnceLock::new();
/// The last key kept from Windows, which does not know that it is down.
static KEPT: AtomicU32 = AtomicU32::new(0);
/// Marks the keys we send ourselves.
const OURS: usize = 0x5250_4B59;

pub fn configure(c: &Config) {
    static BEGIN: Once = Once::new();
    TAB.store(c.switcher.on, SeqCst);
    START.store(c.start.on, SeqCst);
    let any = c.switcher.on || c.start.on || c.tiling.on || c.overview.on || c.clipboard.on || grab::on();
    WANTED.store(any, SeqCst);
    if any {
        BEGIN.call_once(|| {
            let looker = std::thread::spawn(|| loop {
                std::thread::park();
                EXCLUSIVE.store(platform::exclusive_game(), SeqCst);
            });
            let _ = LOOKER.set(looker.thread().clone());
            std::thread::spawn(run);
        });
    }
    wake();
}

fn wake() {
    unsafe {
        let _ = PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// A window is pulled with the Windows key down, or was let go.
pub fn busy() {
    if grab::is_key(VK_LWIN) {
        ALONE.store(false, SeqCst);
    }
    wake();
}

/// The switcher cannot work here.
pub fn no_tab() {
    TAB.store(false, SeqCst);
}

fn run() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let mut hook: Option<HHOOK> = None;
        let mut mouse: Option<HHOOK> = None;
        let mut msg = MSG::default();
        loop {
            let want = WANTED.load(SeqCst);
            match hook {
                None if want => {
                    let me = GetModuleHandleW(None).unwrap_or_default();
                    hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key), Some(me.into()), 0).ok();
                }
                Some(h) if !want => {
                    let _ = UnhookWindowsHookEx(h);
                    hook = None;
                }
                _ => {}
            }
            let pull = want && grab::wanted() && !GAME.load(SeqCst);
            if pull != mouse.is_some() {
                let me = GetModuleHandleW(None).unwrap_or_default();
                match mouse.take() {
                    Some(h) => drop(UnhookWindowsHookEx(h)),
                    None => mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(grab::mouse), Some(me.into()), 0).ok(),
                }
            }
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                return;
            }
        }
    }
}

/// Press an unused key: the menu of a window and the Start menu of Windows
/// only open for Alt and the Windows key alone. It also makes this the
/// program that was used last, which may bring windows to the front.
pub fn nothing() {
    for flags in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
        let key = KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), dwFlags: flags, dwExtraInfo: OURS, ..Default::default() };
        let input = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } };
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    }
}

/// Close the panel of Windows that has the keyboard.
pub fn escape() {
    for flags in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
        let key = KEYBDINPUT { wVk: VK_ESCAPE, dwFlags: flags, dwExtraInfo: OURS, ..Default::default() };
        let input = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } };
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    }
}

/// Ctrl and V, for the window in use.
pub fn paste() {
    let press = |vk, flags| {
        let key = KEYBDINPUT { wVk: vk, dwFlags: flags, dwExtraInfo: OURS, ..Default::default() };
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } }
    };
    let up = KEYEVENTF_KEYUP;
    let all = [press(VK_CONTROL, KEYBD_EVENT_FLAGS(0)), press(VK_V, KEYBD_EVENT_FLAGS(0)), press(VK_V, up), press(VK_CONTROL, up)];
    unsafe { SendInput(&all, size_of::<INPUT>() as i32) };
}

/// Ours would not be seen, so Windows gets the keys. `game_in_front` is asked
/// again, for the answer about the game may be from an earlier one.
fn step_aside() -> bool {
    EXCLUSIVE.load(SeqCst) && platform::game_in_front()
}

/// Put a window in front and give it the keyboard.
pub fn activate(window: HWND) {
    unsafe {
        nothing();
        if IsIconic(window).as_bool() {
            genie::veil(window);
            let _ = ShowWindowAsync(window, SW_RESTORE);
            // Bringing it to the front while it still counts as minimized
            // restores it once more, and a maximized window would shrink.
            let began = Instant::now();
            while IsIconic(window).as_bool() && began.elapsed() < Duration::from_millis(300) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        // A window that waits for its dialog cannot take the keyboard.
        let popup = GetLastActivePopup(window);
        let window = if IsWindowVisible(popup).as_bool() && !IsWindowEnabled(window).as_bool() { popup } else { window };
        if (!SetForegroundWindow(window).as_bool() || GetForegroundWindow() != window) && !IsIconic(window).as_bool() {
            SwitchToThisWindow(window, true);
        }
    }
}

unsafe extern "system" fn key(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let info = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if code != HC_ACTION as i32 || info.dwExtraInfo == OURS {
            return CallNextHookEx(None, code, wp, lp);
        }
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let vk = VIRTUAL_KEY(info.vkCode as u16);
        let held = |k: VIRTUAL_KEY| GetAsyncKeyState(k.0 as i32) < 0;
        let swallow = LRESULT(1);
        // Asked now, the answer is there before the next key.
        if down && matches!(vk, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN) && !held(vk) {
            if platform::game_in_front() {
                if let Some(l) = LOOKER.get() {
                    l.unpark();
                }
            } else {
                // An answer about a game that is gone.
                EXCLUSIVE.store(false, SeqCst);
                if matches!(vk, VK_LMENU | VK_RMENU) && TAB.load(SeqCst) {
                    switcher::soon();
                }
            }
        }
        if grab::is_key(vk) && down != held(vk) {
            grab::key(down);
            if down {
                GAME.store(platform::game_in_front(), SeqCst);
            } else if grab::pulled_once() {
                // Alone, these keys open a menu.
                nothing();
            }
            wake();
        }

        if switcher::open() {
            match vk {
                VK_LMENU | VK_RMENU | VK_MENU if !down => switcher::tell(switcher::Word::Take),
                VK_TAB | VK_RIGHT | VK_LEFT | VK_UP | VK_DOWN | VK_ESCAPE | VK_RETURN | VK_DELETE => {
                    if down {
                        switcher::tell(match vk {
                            VK_TAB if held(VK_SHIFT) => switcher::Word::Previous,
                            VK_LEFT => switcher::Word::Previous,
                            VK_UP => switcher::Word::Up,
                            VK_DOWN => switcher::Word::Down,
                            VK_ESCAPE => switcher::Word::Close,
                            VK_RETURN => switcher::Word::Take,
                            VK_DELETE => switcher::Word::Quit,
                            _ => switcher::Word::Next,
                        });
                    }
                    return swallow;
                }
                // Alt is down: these would close the window in front or open its menu.
                VK_F4 | VK_SPACE if down => return swallow,
                _ => {}
            }
        } else if vk == VK_TAB && TAB.load(SeqCst) && info.flags.contains(LLKHF_ALTDOWN) && !held(VK_CONTROL) && !held(VK_LWIN) {
            if down && !step_aside() {
                switcher::begin(held(VK_SHIFT));
                nothing();
                return swallow;
            }
        }

        if !down && KEPT.load(SeqCst) == info.vkCode {
            KEPT.store(0, SeqCst);
        }
        if down && held(VK_LWIN) | held(VK_RWIN) && !matches!(vk, VK_LWIN | VK_RWIN) && !platform::game_in_front() {
            let (shift, ctrl, alt) = (held(VK_SHIFT), held(VK_CONTROL), held(VK_MENU));
            let way = match vk {
                VK_LEFT => Some(Way::Left),
                VK_RIGHT => Some(Way::Right),
                VK_UP => Some(Way::Up),
                VK_DOWN => Some(Way::Down),
                _ => None,
            };
            let word = match (way, shift, ctrl, alt) {
                (Some(w), false, false, false) => Some(Word::Go(w)),
                (Some(w), true, false, false) => Some(Word::Carry(w)),
                (Some(w), false, false, true) => Some(Word::Push(w)),
                (None, false, false, false) if vk == VK_T => Some(Word::Float),
                (None, false, false, false) if vk == VK_Y => Some(Word::Monitor),
                _ => None,
            };
            // Holding a key repeats it, which only makes sense for sizes.
            let first = KEPT.load(SeqCst) != info.vkCode;
            let ours = if let Some(w) = word.filter(|_| tile::on()) {
                if first || matches!(w, Word::Push(_)) {
                    tile::tell(w);
                }
                true
            } else if vk == VK_TAB && !ctrl && !alt && overview::on() {
                if first {
                    overview::toggle();
                }
                true
            } else if vk == VK_V && !shift && !ctrl && !alt && clips::on() {
                if first {
                    clips::open();
                }
                true
            } else {
                false
            };
            if ours {
                KEPT.store(info.vkCode, SeqCst);
                ALONE.store(false, SeqCst);
                nothing();
                return swallow;
            }
        }

        if matches!(vk, VK_LWIN | VK_RWIN) {
            if down {
                // Holding it repeats.
                if !held(vk) {
                    ALONE.store(true, SeqCst);
                    if START.load(SeqCst) {
                        start::soon();
                    }
                    shell::key_down();
                }
            } else if ALONE.swap(false, SeqCst) && START.load(SeqCst) && !step_aside() {
                nothing();
                start::toggle();
            }
        } else if down {
            ALONE.store(false, SeqCst);
        }
        CallNextHookEx(None, code, wp, lp)
    }
}
