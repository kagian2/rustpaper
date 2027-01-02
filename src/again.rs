//! Opens again what was just closed: folders with their place, and programs.
//! What is open is looked at when another window comes to the front or a
//! folder changes its name, never on a clock.

use std::{
    collections::HashMap,
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::Win32::{
    Foundation::*,
    System::{Com::*, Threading::*},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

use crate::{here, icons, platform::{self, class_name}, toast};

static ON: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// Somebody wants the last one back.
const WM_BACK: u32 = WM_APP + 1;
const WM_LOOK: u32 = WM_APP + 2;
const MOST: usize = 40;

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    Folder(String),
    /// What to start, and its name.
    Program(String, String),
}

/// What is open, and what was closed, the last one at the end.
#[derive(Default)]
struct Book {
    folders: HashMap<isize, String>,
    programs: HashMap<isize, (String, String)>,
    closed: Vec<What>,
}

impl Book {
    fn close(&mut self, what: What) {
        // Each only once, where it was closed last.
        self.closed.retain(|c| *c != what);
        self.closed.push(what);
        if self.closed.len() > MOST {
            self.closed.remove(0);
        }
    }

    /// `now`: every tab with a folder there is.
    fn folders(&mut self, now: HashMap<isize, String>) {
        let gone: Vec<String> = self.folders.iter().filter(|(t, _)| !now.contains_key(t)).map(|(_, f)| f.clone()).collect();
        self.folders = now;
        gone.into_iter().for_each(|f| self.close(What::Folder(f)));
    }

    fn programs(&mut self, there: impl Fn(isize) -> bool) {
        let gone: Vec<isize> = self.programs.keys().copied().filter(|h| !there(*h)).collect();
        for h in gone {
            let (start, name) = self.programs.remove(&h).unwrap();
            self.close(What::Program(start, name));
        }
    }
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if on {
        START.call_once(|| platform::keep("closed windows", run, || {}));
    }
    wake(WM_LOOK);
}

fn wake(what: u32) {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), what, WPARAM(0), LPARAM(0)) };
}

type Undo = Box<dyn FnOnce() -> Result<()> + Send>;
/// Things of ours that can be taken back, and when they were done.
static UNDO: Mutex<Vec<(Instant, String, Undo)>> = Mutex::new(Vec::new());
/// After that the key is for closed windows again.
const FRESH: Duration = Duration::from_secs(300);

/// The same key takes this back, for a while. What to say about it: how.
pub fn offer(done: &str, back: impl FnOnce() -> Result<()> + Send + 'static) -> String {
    let mut all = UNDO.lock().unwrap();
    all.push((Instant::now(), done.into(), Box::new(back)));
    if all.len() > 20 {
        drop(all.remove(0));
    }
    let key = KEY.lock().unwrap();
    if key.is_empty() { String::new() } else { format!(". {} takes it back", key.replace('+', " + ")) }
}

/// The shortcut for it, to tell people.
static KEY: Mutex<String> = Mutex::new(String::new());

pub fn set_key(key: &str) {
    *KEY.lock().unwrap() = key.into();
}

fn undo() -> bool {
    let last = UNDO.lock().unwrap().pop().filter(|u| u.0.elapsed() < FRESH);
    let Some((_, text, back)) = last else { return false };
    crate::load::spawn(move || match back() {
        Ok(()) => toast::say(text),
        Err(e) => toast::say(format!("That cannot be taken back: {e:#}")),
    });
    true
}

/// The one closed last is opened again.
pub fn back() {
    if undo() {
        return;
    }
    if !ON.load(SeqCst) {
        return toast::say("Reopening is turned off in the settings");
    }
    wake(WM_BACK);
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, event: u32, h: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && (event == EVENT_SYSTEM_FOREGROUND || class_name(h) == "CabinetWClass") {
        let _ = unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_LOOK, WPARAM(h.0 as usize), LPARAM(0)) };
    }
}

/// The program of a window that can be started again.
fn program(h: HWND) -> Option<(String, String)> {
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        let own = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        if !IsWindowVisible(h).as_bool() || own || ex.contains(WS_EX_TOOLWINDOW) || !style.contains(WS_CAPTION) && !style.contains(WS_MINIMIZEBOX) {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(h, Some(&mut process));
        if process == GetCurrentProcessId() {
            return None;
        }
    }
    let (id, file) = icons::identity(h);
    let base = file.rsplit('\\').next()?.to_lowercase();
    // Hosts show something of somebody else, and setups are over.
    let not = ["explorer.exe", "rundll32.exe", "dllhost.exe", "conhost.exe", "msiexec.exe", "werfault.exe", "consent.exe", "openwith.exe"];
    if not.contains(&base.as_str()) || base.contains("setup") || base.contains("unins") || file.to_lowercase().contains(r"\temp\") {
        return None;
    }
    if id.contains('!') {
        let start = format!(r"shell:AppsFolder\{id}");
        return Some((start.clone(), icons::title(&start)?));
    }
    // What belongs to Windows or Java alone does not know what it showed.
    if ["applicationframehost.exe", "java.exe", "javaw.exe", "python.exe", "pythonw.exe"].contains(&base.as_str()) {
        return None;
    }
    let name = crate::apps::described(&file).unwrap_or_else(|| file.rsplit('\\').next().unwrap_or_default().trim_end_matches(".exe").into());
    Some((file, name))
}

fn look(front: HWND, explorers: bool) -> Result<()> {
    let seen = program(front);
    let folders = if explorers {
        Some(here::all()?.into_iter().filter_map(|o| Some((o.tab, o.view.place().ok()?))).collect())
    } else {
        None
    };
    let mut book = BOOK.lock().unwrap();
    let book = book.get_or_insert_default();
    if let Some(f) = folders {
        book.folders(f);
    }
    book.programs(|h| unsafe { IsWindow(Some(HWND(h as _))) }.as_bool());
    if let Some(p) = seen {
        book.programs.insert(front.0 as isize, p);
    }
    Ok(())
}

fn open(what: &What) {
    let (start, name) = match what {
        What::Folder(f) if f.starts_with("::") => (format!("shell:{f}"), icons::title(f).unwrap_or("Folder".into())),
        What::Folder(f) => (f.clone(), f.trim_end_matches('\\').rsplit('\\').next().unwrap_or(f).to_string()),
        What::Program(s, n) => (s.clone(), n.clone()),
    };
    icons::launch(&start);
    toast::say(format!("{name} is back"));
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
        let mut front: Option<HWINEVENTHOOK> = None;
        let mut names: HashMap<u32, HWINEVENTHOOK> = HashMap::new();
        // Windows that came to the front, and whether folders may be others.
        let (mut new, mut folders) = (Vec::<isize>::new(), true);
        let mut msg = MSG::default();
        let mut timer = 0;
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_LOOK, WPARAM(platform::front().0 as usize), LPARAM(0));
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let mut now = false;
            match msg.message {
                WM_LOOK if msg.hwnd.is_invalid() => {
                    let on = ON.load(SeqCst);
                    if on && front.is_none() {
                        front = Some(SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
                        folders = true;
                    } else if !on {
                        front.take().into_iter().chain(names.drain().map(|n| n.1)).for_each(|h| _ = UnhookWinEvent(h));
                        *BOOK.lock().unwrap() = None;
                        continue;
                    }
                    let h = HWND(msg.wParam.0 as _);
                    if class_name(h) == "CabinetWClass" {
                        folders = true;
                        let mut process = 0;
                        GetWindowThreadProcessId(h, Some(&mut process));
                        // Another folder in the same window, or a tab less.
                        names.entry(process).or_insert_with(|| {
                            SetWinEventHook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE, None, Some(event), process, 0, WINEVENT_OUTOFCONTEXT)
                        });
                    } else if !h.is_invalid() {
                        new.push(h.0 as isize);
                    }
                    // One that is gone had a folder.
                    folders |= !BOOK.lock().unwrap().as_ref().is_none_or(|b| b.folders.is_empty());
                    if timer == 0 {
                        timer = SetTimer(None, 0, 250, None);
                    }
                }
                WM_TIMER if msg.wParam.0 == timer => now = true,
                WM_BACK => now = true,
                _ => drop(DispatchMessageW(&msg)),
            }
            if !now {
                continue;
            }
            if timer != 0 {
                let _ = KillTimer(None, std::mem::take(&mut timer));
            }
            let mut all = std::mem::take(&mut new);
            if all.is_empty() {
                all.push(0);
            }
            for (i, h) in all.into_iter().enumerate() {
                let explorers = i == 0 && std::mem::take(&mut folders) || msg.message == WM_BACK && i == 0;
                if let Err(e) = look(HWND(h as _), explorers) {
                    log::debug!("closed windows: {e:#}");
                }
            }
            if msg.message == WM_BACK {
                let last = BOOK.lock().unwrap().as_mut().and_then(|b| b.closed.pop());
                match last {
                    Some(w) => open(&w),
                    None => toast::say("Nothing was closed since RustPaper started"),
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_what_was_closed() {
        let mut b = Book::default();
        let f = |all: &[(isize, &str)]| all.iter().map(|(t, n)| (*t, n.to_string())).collect::<HashMap<_, _>>();
        b.folders(f(&[(1, "a"), (2, "b")]));
        // Gone on to another folder is not closed.
        b.folders(f(&[(1, "c"), (2, "b")]));
        assert!(b.closed.is_empty());
        b.folders(f(&[(2, "b")]));
        b.programs.insert(7, ("x.exe".into(), "X".into()));
        b.programs(|_| true);
        assert_eq!(b.closed, [What::Folder("c".into())]);
        b.programs(|_| false);
        b.folders(f(&[(2, "b"), (3, "c")]));
        b.folders(f(&[(2, "b")]));
        assert_eq!(b.closed, [What::Program("x.exe".into(), "X".into()), What::Folder("c".into())]);
    }
}
