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
    System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{clips, config::Config, focus, genie, grab, guard, handy, overview, platform, shell, snip, spaces::{self, Hop}, start, switcher, tile::{self, Way, Word}};

static TAB: AtomicBool = AtomicBool::new(false);
static START: AtomicBool = AtomicBool::new(false);
/// Anything at all needs the keys.
/// Keys that stay on until they are pressed again.
const LOCKS: [VIRTUAL_KEY; 3] = [VK_CAPITAL, VK_NUMLOCK, VK_SCROLL];
static WANTED: AtomicBool = AtomicBool::new(false);
/// A game was in front when the Windows key went down: its keys are its own.
static GAME: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// The Windows key is down, and nothing else was pressed since.
static ALONE: AtomicBool = AtomicBool::new(false);
/// A game had the screen for itself when Alt or the Windows key went down.
static EXCLUSIVE: AtomicBool = AtomicBool::new(false);
static LOOKER: OnceLock<Thread> = OnceLock::new();
/// The keys may not arrive any more: listen anew.
static MISSED: AtomicBool = AtomicBool::new(false);
/// When a key was last pressed together with the Windows key, in milliseconds
/// since Windows started.
static COMBO: AtomicU32 = AtomicU32::new(0);
/// The last key kept from Windows, which does not know that it is down.
static KEPT: AtomicU32 = AtomicU32::new(0);
/// Print Screen is down.
static PRINT: AtomicBool = AtomicBool::new(false);
/// Marks the keys we send ourselves.
const OURS: usize = 0x5250_4B59;

/// Windows takes the listener away without a word when it was too slow once,
/// as while a game loads. So it is renewed this often.
const RENEW: u32 = 10_000;

/// What the keys ask for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Say {
    /// Alt+Tab, or backwards.
    Begin(bool),
    Tell(switcher::Word),
    /// Alt went down.
    Ready,
    Menu,
    MenuSoon,
    Tile(Word),
    Overview,
    Clips,
    Snip,
    /// To another workspace, or with the window in use.
    Space(Hop),
    /// Caps Lock, Num Lock or Scroll Lock changed.
    Locks(u16),
    /// The Windows key went down.
    Key,
}

const TELLS: [switcher::Word; 7] = {
    use switcher::Word::*;
    [Next, Previous, Up, Down, Take, Close, Quit]
};
const TILES: [Word; 15] = {
    use Way::*;
    use Word::*;
    [
        Go(Left), Go(Right), Go(Up), Go(Down), Carry(Left), Carry(Right), Carry(Up), Carry(Down), Push(Left), Push(Right), Push(Up), Push(Down),
        Float, Monitor, Fill,
    ]
};

impl Say {
    /// As the helper sends it. An older helper may be installed, so a number
    /// never changes its meaning.
    pub fn number(self) -> usize {
        match self {
            Say::Begin(back) => 1 + back as usize,
            Say::Ready => 3,
            Say::Menu => 4,
            Say::MenuSoon => 5,
            Say::Overview => 6,
            Say::Clips => 7,
            Say::Key => 8,
            Say::Snip => 9,
            Say::Tell(w) => 10 + TELLS.iter().position(|t| *t == w).unwrap_or(0),
            Say::Space(h) => 40 + h.number(),
            Say::Locks(vk) => 80 + LOCKS.iter().position(|k| k.0 == vk).unwrap_or(0),
            Say::Tile(w) => 20 + TILES.iter().position(|t| *t == w).unwrap_or(0),
        }
    }

    pub fn from(number: usize) -> Option<Self> {
        Some(match number {
            1 | 2 => Say::Begin(number == 2),
            3 => Say::Ready,
            4 => Say::Menu,
            5 => Say::MenuSoon,
            6 => Say::Overview,
            7 => Say::Clips,
            8 => Say::Key,
            9 => Say::Snip,
            10..20 => Say::Tell(*TELLS.get(number - 10)?),
            40..80 => Say::Space(Hop::from(number - 40)?),
            80.. => Say::Locks(LOCKS.get(number - 80)?.0),
            _ => Say::Tile(*TILES.get(number.checked_sub(20)?)?),
        })
    }

    pub fn act(self) {
        if !matches!(self, Say::Tell(_) | Say::Tile(_) | Say::Key | Say::Ready | Say::Locks(_)) {
            platform::hurry();
        }
        match self {
            Say::Begin(back) => switcher::begin(back),
            Say::Tell(w) => switcher::tell(w),
            Say::Ready => {
                look();
                if TAB.load(SeqCst) {
                    switcher::soon();
                }
            }
            Say::Menu => start::toggle(),
            Say::MenuSoon => start::soon(),
            Say::Tile(w) => tile::tell(w),
            Say::Overview => overview::toggle(),
            Say::Clips => clips::open(),
            Say::Snip => snip::open(),
            Say::Space(h) => spaces::hop(h),
            Say::Locks(vk) => handy::lock_changed(VIRTUAL_KEY(vk)),
            Say::Key => shell::key_down(),
        }
    }
}

/// Do it, or have the RustPaper that called this helper do it.
fn say(what: Say) {
    if guard::helping() {
        return guard::pass(what);
    }
    if matches!(what, Say::Begin(_)) {
        // Its keys come from here, and not from the helper.
        guard::near();
    }
    what.act();
}

/// What is turned on.
#[derive(Clone, Copy)]
pub enum Part {
    Tab = 1,
    Start = 2,
    Tile = 4,
    Overview = 8,
    Clips = 16,
    Snip = 32,
    Spaces = 64,
    Locks = 128,
}

fn has(part: Part) -> bool {
    parts() & part as usize != 0
}

pub fn parts() -> usize {
    if guard::helping() {
        return guard::parts();
    }
    let all = [
        (TAB.load(SeqCst), Part::Tab), (START.load(SeqCst), Part::Start), (tile::on(), Part::Tile), (overview::on(), Part::Overview),
        (clips::on(), Part::Clips), (snip::on(), Part::Snip), (spaces::on(), Part::Spaces), (handy::tells_locks(), Part::Locks),
    ];
    // What cannot open leaves its keys to Windows.
    let off = (Part::Tab as usize | Part::Start as usize) & !(ALIVE.load(SeqCst) as usize);
    all.iter().filter(|a| a.0).map(|a| a.1 as usize).sum::<usize>() & !off
}

fn switching() -> bool {
    if guard::helping() { guard::round() } else { switcher::open() }
}

/// Find out whether a game has the screen for itself.
fn look() {
    if !platform::game_in_front() {
        // An answer about a game that is gone.
        EXCLUSIVE.store(false, SeqCst);
    } else if let Some(l) = LOOKER.get() {
        l.unpark();
    }
}

/// Nothing is seen above the game in front, unless it loses the keyboard.
pub fn exclusive() -> bool {
    EXCLUSIVE.load(SeqCst) && platform::game_in_front()
}

/// Whether this is Windows' own Start menu or its search.
fn theirs(window: HWND) -> bool {
    platform::class_name(window) == "Windows.UI.Core.CoreWindow" && {
        let file = crate::icons::program(window).unwrap_or_default().to_lowercase();
        ["startmenuexperiencehost.exe", "searchhost.exe"].iter().any(|f| file.ends_with(f))
    }
}

/// A window came to the front. When it is Windows' own Start menu, the key
/// passed us by: put ours in its place.
pub fn fronted(window: HWND) {
    /// The user opened theirs, and may go on from there to its search.
    static MEANT: AtomicBool = AtomicBool::new(false);
    static BUSY: AtomicBool = AtomicBool::new(false);
    if !has(Part::Start) || platform::tested() {
        return;
    }
    if !theirs(window) {
        MEANT.store(false, SeqCst);
        return;
    }
    // Win+S and a click on the taskbar are meant for Windows.
    let combo = unsafe { GetTickCount() }.wrapping_sub(COMBO.load(SeqCst)) < 1500;
    let search = [VK_S, VK_Q].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
    let clicked = platform::cursor().is_some_and(|(x, y)| {
        let there = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
        matches!(platform::class_name(there).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    });
    if combo || search || clicked {
        MEANT.store(true, SeqCst);
    }
    // It comes to the front twice, first the menu and then its search.
    if MEANT.load(SeqCst) || BUSY.swap(true, SeqCst) {
        return;
    }
    crate::load::spawn(move || {
        let began = Instant::now();
        MISSED.store(true, SeqCst);
        // Escape would be for somebody else once it is gone.
        if theirs(platform::front()) {
            nothing();
            escape();
            while theirs(platform::front()) && began.elapsed() < Duration::from_millis(400) {
                std::thread::sleep(Duration::from_millis(3));
            }
        }
        // The key that was meant to close ours opened theirs. Asked only now,
        // as ours takes a moment to notice.
        if !start::just_left() {
            start::toggle();
        }
        wake();
        log::debug!("keys: Windows' Start menu came up, replaced after {:?}", began.elapsed());
        BUSY.store(false, SeqCst);
    });
}

/// Listen for the program that called this one, as the helper does.
pub fn listen() {
    WANTED.store(true, SeqCst);
    run();
}

pub fn configure(c: &Config) {
    static BEGIN: Once = Once::new();
    TAB.store(c.switcher.on, SeqCst);
    START.store(c.start.on, SeqCst);
    let any = c.switcher.on || c.start.on || c.tiling.on || c.overview.on || c.clipboard.on || c.snip.on || c.spaces.on || c.handy.caps || c.handy.peek || c.handy.paste || c.handy.again || c.handy.find || c.handy.stay || c.handy.kill || grab::on();
    WANTED.store(any, SeqCst);
    if any {
        BEGIN.call_once(|| {
            let looker = crate::load::spawn(|| loop {
                std::thread::park();
                EXCLUSIVE.store(platform::exclusive_game(), SeqCst);
            });
            let _ = LOOKER.set(looker.thread().clone());
            crate::load::spawn(run);
        });
    }
    guard::configure();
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

/// The parts that are running, and not only turned on.
static ALIVE: AtomicU32 = AtomicU32::new(0);

pub fn alive(part: Part, yes: bool) {
    if yes {
        ALIVE.fetch_or(part as u32, SeqCst);
    } else {
        ALIVE.fetch_and(!(part as u32), SeqCst);
    }
    guard::mark();
}

fn run() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let mut hook: Option<HHOOK> = None;
        let mut mouse: Option<HHOOK> = None;
        let mut msg = MSG::default();
        // To try what happens when the keys do not arrive.
        let deaf = std::env::var_os("RUSTPAPER_DEAF").is_some();
        SetTimer(None, 0, RENEW, None);
        loop {
            let want = WANTED.load(SeqCst) && !deaf;
            let me = GetModuleHandleW(None).unwrap_or_default();
            let listen = || SetWindowsHookExW(WH_KEYBOARD_LL, Some(key), Some(me.into()), 0).ok();
            let due = msg.message == WM_TIMER || MISSED.load(SeqCst);
            msg = MSG::default();
            match hook {
                None if want => hook = listen(),
                // Not in the middle of something.
                Some(h) if want && due && !switching() && ![VK_LWIN, VK_RWIN, VK_MENU].iter().any(|k| GetAsyncKeyState(k.0 as i32) < 0) => {
                    // These may be waiting for a key that went by.
                    ALONE.store(false, SeqCst);
                    KEPT.store(0, SeqCst);
                    MISSED.store(false, SeqCst);
                    if let Some(new) = listen() {
                        let _ = UnhookWindowsHookEx(h);
                        hook = Some(new);
                    }
                }
                Some(h) if !want => {
                    let _ = UnhookWindowsHookEx(h);
                    hook = None;
                }
                _ => {}
            }
            let pull = want && grab::wanted() && !GAME.load(SeqCst);
            if pull != mouse.is_some() {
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

/// Press these together, for whoever listens.
pub fn press(keys: &[u16]) {
    let key = |vk: u16, flags| {
        // Otherwise those of the number pad are meant.
        let apart = if (0x21..=0x2E).contains(&vk) { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
        let key = KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: flags | apart, dwExtraInfo: OURS, ..Default::default() };
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } }
    };
    let down = keys.iter().map(|k| key(*k, KEYBD_EVENT_FLAGS(0)));
    let all: Vec<_> = down.chain(keys.iter().rev().map(|k| key(*k, KEYEVENTF_KEYUP))).collect();
    unsafe { SendInput(&all, size_of::<INPUT>() as i32) };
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

/// Put a window in front and give it the keyboard.
pub fn activate(window: HWND) {
    focus::ours();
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
        if guard::helping() && !guard::needed() {
            // Pressed there and let go here: it is over all the same.
            if !down {
                match vk {
                    VK_LMENU | VK_RMENU | VK_MENU => guard::end(),
                    VK_LWIN | VK_RWIN => ALONE.store(false, SeqCst),
                    _ => drop(KEPT.compare_exchange(info.vkCode, 0, SeqCst, SeqCst)),
                }
            }
            return CallNextHookEx(None, code, wp, lp);
        }
        let held = |k: VIRTUAL_KEY| GetAsyncKeyState(k.0 as i32) < 0;
        let swallow = LRESULT(1);
        // Asked now, the answer is there before the next key.
        if down && matches!(vk, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN) && !held(vk) {
            if matches!(vk, VK_LMENU | VK_RMENU) {
                say(Say::Ready);
            }
        }
        if !guard::helping() && grab::is_key(vk) && down != held(vk) {
            grab::key(down);
            if down {
                GAME.store(platform::game_in_front(), SeqCst);
            } else if grab::pulled_once() {
                // Alone, these keys open a menu.
                nothing();
            }
            wake();
        }

        // The helper does not hear when a click ended it.
        if guard::helping() && !info.flags.contains(LLKHF_ALTDOWN) && !matches!(vk, VK_LMENU | VK_RMENU | VK_MENU) {
            guard::end();
        }
        if switching() {
            match vk {
                VK_LMENU | VK_RMENU | VK_MENU if !down => say(Say::Tell(switcher::Word::Take)),
                VK_TAB | VK_RIGHT | VK_LEFT | VK_UP | VK_DOWN | VK_ESCAPE | VK_RETURN | VK_DELETE => {
                    if down {
                        say(Say::Tell(match vk {
                            VK_TAB if held(VK_SHIFT) => switcher::Word::Previous,
                            VK_LEFT => switcher::Word::Previous,
                            VK_UP => switcher::Word::Up,
                            VK_DOWN => switcher::Word::Down,
                            VK_ESCAPE => switcher::Word::Close,
                            VK_RETURN => switcher::Word::Take,
                            VK_DELETE => switcher::Word::Quit,
                            _ => switcher::Word::Next,
                        }));
                    }
                    return swallow;
                }
                // Alt is down: these would close the window in front or open its menu.
                VK_F4 | VK_SPACE if down => return swallow,
                _ => {}
            }
        } else if vk == VK_TAB && has(Part::Tab) && info.flags.contains(LLKHF_ALTDOWN) && !held(VK_CONTROL) && !held(VK_LWIN) {
            if down {
                say(Say::Begin(held(VK_SHIFT)));
                nothing();
                return swallow;
            }
        }

        if !guard::helping() && handy::in_folders() {
            if down {
                let (shift, ctrl, other) = (held(VK_SHIFT), held(VK_CONTROL), held(VK_MENU) || held(VK_LWIN) || held(VK_RWIN));
                let first = KEPT.load(SeqCst) != info.vkCode;
                if handy::folder_key(vk, shift, ctrl, other, first) {
                    KEPT.store(info.vkCode, SeqCst);
                    return swallow;
                }
            } else if KEPT.load(SeqCst) == info.vkCode && matches!(vk, VK_SPACE | VK_V | VK_T | VK_F | VK_E | VK_F3 | VK_ESCAPE) {
                KEPT.store(0, SeqCst);
                return swallow;
            }
        }
        if !down && LOCKS.contains(&vk) && has(Part::Locks) {
            say(Say::Locks(vk.0));
        }
        if down && vk == VK_F4 && info.flags.contains(LLKHF_ALTDOWN) && !guard::helping() {
            let first = !held(vk) && KEPT.load(SeqCst) != info.vkCode;
            if first {
                shell::closing();
            }
            if focus::ends() {
                if first {
                    KEPT.store(info.vkCode, SeqCst);
                    focus::end();
                }
                return swallow;
            }
        }
        if down && !guard::helping() {
            focus::key(vk, info.flags.contains(LLKHF_ALTDOWN) || held(VK_CONTROL) || held(VK_LWIN) || held(VK_RWIN));
        }
        if !down && KEPT.load(SeqCst) == info.vkCode {
            KEPT.store(0, SeqCst);
        }
        if down && held(VK_LWIN) | held(VK_RWIN) && !matches!(vk, VK_LWIN | VK_RWIN) {
            COMBO.store(GetTickCount(), SeqCst);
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
                (None, false, false, false) if vk == VK_F => Some(Word::Fill),
                _ => None,
            };
            // Holding a key repeats it, which only makes sense for sizes.
            let first = KEPT.load(SeqCst) != info.vkCode;
            let ours = if let Some(w) = word.filter(|_| has(Part::Tile) && !platform::game_in_front()) {
                if first || matches!(w, Word::Push(_)) {
                    say(Say::Tile(w));
                }
                true
            } else if let Some(h) = Hop::keys(vk.0, shift, ctrl, alt).filter(|_| has(Part::Spaces) && !platform::game_in_front()) {
                if first {
                    say(Say::Space(h));
                }
                true
            } else if vk == VK_TAB && !ctrl && !alt && has(Part::Overview) {
                if first {
                    say(Say::Overview);
                }
                true
            } else if vk == VK_V && !shift && !ctrl && !alt && has(Part::Clips) {
                if first {
                    say(Say::Clips);
                }
                true
            } else if vk == VK_S && shift && !ctrl && !alt && has(Part::Snip) {
                if first {
                    say(Say::Snip);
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

        // With Alt or the Windows key it is still Windows'.
        if vk == VK_SNAPSHOT && has(Part::Snip) && ![VK_MENU, VK_CONTROL, VK_LWIN, VK_RWIN].iter().any(|k| held(*k)) {
            // Some keyboards only tell when it is let go.
            if !PRINT.swap(down, SeqCst) {
                say(Say::Snip);
            }
            return swallow;
        }
        if vk == VK_SNAPSHOT {
            PRINT.store(false, SeqCst);
        }

        if matches!(vk, VK_LWIN | VK_RWIN) {
            if down {
                // Holding it repeats.
                if !held(vk) {
                    ALONE.store(true, SeqCst);
                    if has(Part::Start) {
                        say(Say::MenuSoon);
                    }
                    say(Say::Key);
                }
            } else if ALONE.swap(false, SeqCst) && has(Part::Start) {
                nothing();
                say(Say::Menu);
            }
        } else if down {
            ALONE.store(false, SeqCst);
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_and_the_app_mean_the_same() {
        let mut all = vec![Say::Begin(false), Say::Begin(true), Say::Ready, Say::Menu, Say::MenuSoon, Say::Overview, Say::Clips, Say::Key, Say::Snip];
        all.extend(TELLS.map(Say::Tell));
        all.extend(TILES.map(Say::Tile));
        all.extend((0..40).filter_map(Hop::from).map(Say::Space));
        all.extend(LOCKS.map(|k| Say::Locks(k.0)));
        for s in &all {
            assert_eq!(Say::from(s.number()), Some(*s));
        }
        assert_eq!((0..200).filter(|n| Say::from(*n).is_some()).count(), all.len());
        // These are in copies that are installed already.
        assert_eq!((Say::Menu.number(), Say::Tell(switcher::Word::Take).number(), Say::Tile(Word::Float).number()), (4, 14, 32));
        assert_eq!(Say::Tile(Word::Fill).number(), 34);
    }
}
