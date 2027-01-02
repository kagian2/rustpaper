//! The small icons programs put beside the clock.
//!
//! Programs hand them to the window named `Shell_TrayWnd`. While the dock is
//! on, a hidden one of ours lies above Windows' own: it notes the icons and
//! passes every message on, so Windows knows them all too and has them when
//! ours is gone, however that happens.

use std::{
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::Duration,
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW},
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_core::w;

use crate::{icons::Icon, platform};

#[derive(Clone)]
pub struct Small {
    window: u32,
    id: u32,
    callback: u32,
    version: u32,
    pub tip: String,
    pub icon: Option<Arc<Icon>>,
    pub hidden: bool,
}

static ALL: Mutex<Vec<Small>> = Mutex::new(Vec::new());
static ON: AtomicBool = AtomicBool::new(false);
/// Drawn at 1x to 2x, from pictures of this size.
const SIZE: i32 = 32;

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if on {
        START.call_once(|| {
            crate::load::spawn(|| {
                if let Err(e) = run() {
                    log::error!("tray: {e:#}");
                }
            });
        });
    }
}

/// The icons there are now.
pub fn all() -> Vec<Small> {
    let mut all = ALL.lock().unwrap();
    // Programs that crash leave theirs behind.
    all.retain(|s| unsafe { IsWindow(Some(HWND(s.window as usize as _))) }.as_bool());
    all.iter().filter(|s| !s.hidden && s.icon.is_some()).cloned().collect()
}

/// The programs with icons, by file, and what they call themselves.
pub fn programs() -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = all().iter().map(|s| (s.program(), s.tip.lines().next().unwrap_or("").to_string())).filter(|p| !p.0.is_empty()).collect();
    all.sort();
    all.dedup_by(|a, b| a.0 == b.0);
    all
}

#[derive(Clone, Copy, PartialEq)]
pub enum Press {
    Left,
    Right,
    Double,
}

impl Small {
    /// The file of its program, without the folder.
    pub fn program(&self) -> String {
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(HWND(self.window as usize as _), Some(&mut process)) };
        let file = crate::status::file_of(process).unwrap_or_default();
        file.rsplit('\\').next().unwrap_or("").to_lowercase()
    }

    /// Tell the program, the way Windows does.
    pub fn press(&self, how: Press, (x, y): (i32, i32)) {
        let window = HWND(self.window as usize as _);
        let send = |what: u32| {
            let (wp, lp) = if self.version >= 4 {
                ((x as u16 as usize) | (y as u16 as usize) << 16, (what & 0xffff | self.id << 16) as isize)
            } else {
                (self.id as usize, what as isize)
            };
            let _ = unsafe { SendNotifyMessageW(window, self.callback, WPARAM(wp), LPARAM(lp)) };
        };
        unsafe {
            // Its menu only closes again if it may take the keyboard.
            let mut process = 0;
            GetWindowThreadProcessId(window, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
        }
        match how {
            Press::Left => {
                send(WM_LBUTTONDOWN);
                send(WM_LBUTTONUP);
                if self.version >= 3 {
                    send(NIN_SELECT);
                }
            }
            Press::Double => {
                send(WM_LBUTTONDBLCLK);
                send(WM_LBUTTONUP);
            }
            Press::Right => {
                send(WM_RBUTTONDOWN);
                send(WM_RBUTTONUP);
                if self.version >= 3 {
                    send(WM_CONTEXTMENU);
                }
            }
        }
    }

    pub fn same(&self, other: &Small) -> bool {
        (self.window, self.id) == (other.window, other.id)
    }
}

/// What `Shell_NotifyIcon` sends, in the 32-bit form that all programs use.
struct Note<'a>(&'a [u8]);

impl Note<'_> {
    fn number(&self, at: usize) -> u32 {
        self.0.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    }

    fn text(&self, at: usize, long: usize) -> String {
        let bytes = self.0.get(at..at + long * 2).unwrap_or_default();
        let all: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&all)
    }
}

/// Take in one message. `draw` turns an icon into pixels.
fn note(all: &mut Vec<Small>, bytes: &[u8], draw: impl Fn(u32) -> Option<Icon>) {
    let n = Note(bytes);
    if n.number(0) != 0x3475_3423 {
        return;
    }
    // After the mark and what to do: size, window, id, flags, callback, icon.
    let (what, window, id, flags) = (n.number(4), n.number(12), n.number(16), NOTIFY_ICON_DATA_FLAGS(n.number(20)));
    let at = all.iter().position(|s| (s.window, s.id) == (window, id));
    if what == NIM_DELETE.0 {
        if let Some(i) = at {
            all.remove(i);
        }
        return;
    }
    if !matches!(NOTIFY_ICON_MESSAGE(what), NIM_ADD | NIM_MODIFY | NIM_SETVERSION) {
        return;
    }
    let i = at.unwrap_or_else(|| {
        all.push(Small { window, id, callback: 0, version: 0, tip: String::new(), icon: None, hidden: false });
        all.len() - 1
    });
    let s = &mut all[i];
    if what == NIM_SETVERSION.0 {
        s.version = n.number(808);
        return;
    }
    if flags.contains(NIF_MESSAGE) {
        s.callback = n.number(24);
    }
    if flags.contains(NIF_ICON) {
        s.icon = draw(n.number(28)).map(Arc::new);
    }
    if flags.contains(NIF_TIP) {
        s.tip = n.text(32, 128);
    }
    if flags.contains(NIF_STATE) && n.number(292) & NIS_HIDDEN.0 != 0 {
        s.hidden = n.number(288) & NIS_HIDDEN.0 != 0;
    }
}

/// The pixels of an icon that belongs to another program.
pub fn pixels(icon: HICON, size: i32) -> Option<Icon> {
    if icon.is_invalid() {
        return None;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size, biHeight: -size, biPlanes: 1, biBitCount: 32, ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old = SelectObject(dc, bitmap.into());
        let drawn = DrawIconEx(dc, 0, 0, icon, size, size, 0, None, DI_NORMAL).is_ok();
        let _ = GdiFlush();
        let mut px = std::slice::from_raw_parts(bits as *const u8, (size * size * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            // Drawn without alpha, by an old program: black is nothing.
            px.as_chunks_mut::<4>().0.iter_mut().filter(|p| p[..3] != [0, 0, 0]).for_each(|p| p[3] = 255);
        }
        drawn.then_some(Icon { px, w: size as u32, h: size as u32 })
    }
}

fn run() -> Result<()> {
    unsafe {
        let me = GetModuleHandleW(None)?.into();
        let class = w!("Shell_TrayWnd");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: me, lpszClassName: class, ..Default::default() });
        let mut msg = MSG::default();
        loop {
            while !ON.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
            }
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(ex, class, None, WS_POPUP, 0, 0, 0, 0, None, None, Some(me), None)?;
            crate::admin::open_window(hwnd);
            raise(hwnd);
            SetTimer(Some(hwnd), 1, 1000, None);
            // Everyone puts their icon there again, as after a crash of Explorer.
            let _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(w!("TaskbarCreated")), WPARAM(0), LPARAM(0));
            while ON.load(SeqCst) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
            ALL.lock().unwrap().clear();
        }
    }
}

/// Programs find the upper one of two windows with the same name.
fn raise(hwnd: HWND) {
    unsafe {
        if FindWindowW(w!("Shell_TrayWnd"), None).ok() != Some(hwnd) {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let pass = || -> LRESULT {
            let Some(bar) = platform::taskbar() else { return LRESULT(0) };
            let mut answer = 0;
            SendMessageTimeoutW(bar, msg, wp, lp, SMTO_ABORTIFHUNG, 2000, Some(&mut answer));
            LRESULT(answer as isize)
        };
        match msg {
            WM_COPYDATA if lp.0 != 0 => {
                let d = &*(lp.0 as *const COPYDATASTRUCT);
                let icons = d.dwData == 1 && !d.lpData.is_null();
                if icons {
                    let bytes = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
                    note(&mut ALL.lock().unwrap(), bytes, |icon| pixels(HICON(icon as usize as _), SIZE));
                }
                let answer = pass();
                // Windows knows most of them already and would say no.
                if icons { LRESULT(1) } else { answer }
            }
            WM_TIMER => {
                raise(hwnd);
                LRESULT(0)
            }
            _ if msg >= WM_USER => pass(),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(what: u32, id: u32, flags: u32, tip: &str, extra: &[(usize, u32)]) -> Vec<u8> {
        let mut b = vec![0u8; 8 + 956];
        let mut put = |at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        for (at, v) in [(0, 0x3475_3423), (4, what), (8, 956), (12, 77), (16, id), (20, flags), (24, 0x401), (28, 5)] {
            put(at, v);
        }
        for (at, v) in extra {
            put(*at, *v);
        }
        for (i, c) in tip.encode_utf16().enumerate() {
            b[32 + i * 2..34 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        b
    }

    #[test]
    fn follows_what_programs_say() {
        let mut all = Vec::new();
        let icon = |_| Some(Icon { px: vec![0; 4], w: 1, h: 1 });
        note(&mut all, &message(0, 1, 7, "Discord", &[]), icon);
        note(&mut all, &message(4, 1, 0, "", &[(808, 4)]), icon);
        note(&mut all, &message(1, 1, 4, "Discord, 2 new", &[]), icon);
        assert_eq!((all.len(), all[0].tip.as_str(), all[0].callback, all[0].version), (1, "Discord, 2 new", 0x401, 4));
        note(&mut all, &message(1, 1, 8, "", &[(288, 1), (292, 1)]), icon);
        assert!(all[0].hidden && all[0].icon.is_some());
        note(&mut all, &message(2, 1, 0, "", &[]), icon);
        note(&mut all, &[1, 2, 3], icon);
        assert!(all.is_empty());
    }
}
