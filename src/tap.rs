//! Listens to the keyboard for Alt+Tab and the Windows key alone, when
//! RustPaper's own switcher or Start menu takes their place.
//!
//! Windows asks here before it passes any key on, so nothing in this file may
//! take time: it only notes what happened and wakes someone else. No key is
//! stored or passed anywhere.

use std::sync::{
    Once,
    atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
};

use windows::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{platform, start, switcher};

static TAB: AtomicBool = AtomicBool::new(false);
static START: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// The Windows key is down, and nothing else was pressed since.
static ALONE: AtomicBool = AtomicBool::new(false);
/// Marks the keys we send ourselves.
const OURS: usize = 0x5250_4B59;

pub fn configure(tab: bool, menu: bool) {
    static BEGIN: Once = Once::new();
    TAB.store(tab, SeqCst);
    START.store(menu, SeqCst);
    if tab || menu {
        BEGIN.call_once(|| drop(std::thread::spawn(run)));
    }
    unsafe {
        let _ = PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0));
    }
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
        let mut msg = MSG::default();
        loop {
            let want = TAB.load(SeqCst) || START.load(SeqCst);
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

/// Put a window in front and give it the keyboard.
pub fn activate(window: HWND) {
    unsafe {
        nothing();
        if IsIconic(window).as_bool() {
            let _ = ShowWindowAsync(window, SW_RESTORE);
        }
        if !SetForegroundWindow(window).as_bool() || GetForegroundWindow() != window {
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
                _ => {}
            }
        } else if vk == VK_TAB && TAB.load(SeqCst) && info.flags.contains(LLKHF_ALTDOWN) && !held(VK_CONTROL) && !held(VK_LWIN) {
            // A game that fills the screen would hide ours.
            if down && !platform::game_in_front() {
                switcher::begin(held(VK_SHIFT));
                nothing();
                return swallow;
            }
        }

        if matches!(vk, VK_LWIN | VK_RWIN) {
            if down {
                // Holding it repeats.
                if !held(vk) {
                    ALONE.store(true, SeqCst);
                }
            } else if ALONE.swap(false, SeqCst) && START.load(SeqCst) && !platform::game_in_front() {
                nothing();
                start::toggle();
            }
        } else if down {
            ALONE.store(false, SeqCst);
        }
        CallNextHookEx(None, code, wp, lp)
    }
}
