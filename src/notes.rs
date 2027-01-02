//! Notifications in our own look, in place of those of Windows.
//!
//! Windows lets programs that the user allows read what others notify about.
//! Its own window for that goes on doing its work, sound and all, but is made
//! clear. When it opens is also the only time anything is read here, so do not
//! disturb and full screen games stay as quiet as Windows keeps them.

use std::{
    collections::HashSet,
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::{
    UI::Notifications::{Management::*, *},
    Win32::{
        Foundation::*,
        Graphics::{Direct2D::ID2D1Bitmap, Dwm::*},
        System::{Com::*, Threading::GetCurrentThreadId},
        UI::{Accessibility::*, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
};
use windows_core::{Interface, PCWSTR, w};

use crate::{
    config::{self, Corner},
    float::{self, Touch},
    icons,
    island::Spring,
    paint::{self, Align, Canvas, Layer, faded, rect},
    platform, popup::inside, start, switcher, tap, theme,
};

static WISH: Mutex<Option<config::Notes>> = Mutex::new(None);
static ON: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// Why it does not work, for the settings page.
static WRONG: Mutex<String> = Mutex::new(String::new());
/// Nothing of Windows is changed.
static DONE: AtomicBool = AtomicBool::new(true);

pub fn configure(c: &config::Notes) {
    static START: Once = Once::new();
    static LOOK: AtomicBool = AtomicBool::new(true);
    *WISH.lock().unwrap() = Some(c.clone());
    ON.store(c.on, SeqCst);
    // One that crashed may have left the window of Windows clear.
    if LOOK.swap(false, SeqCst) && !c.on {
        theirs().into_iter().for_each(|h| clear(h, false));
    }
    if c.on {
        START.call_once(|| platform::keep("notifications", run, || {}));
    }
    wake();
}

pub fn problem() -> String {
    WRONG.lock().unwrap().clone()
}

fn wake() {
    let _ = unsafe { PostThreadMessageW(THREAD.load(SeqCst), WM_NULL, WPARAM(0), LPARAM(0)) };
}

/// Windows shows its own again. RustPaper ends.
pub fn leave() {
    ON.store(false, SeqCst);
    wake();
    let until = Instant::now() + Duration::from_millis(400);
    while !DONE.load(SeqCst) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(3));
    }
}

const MARK: PCWSTR = w!("RustPaperNotes");

/// The windows Windows shows notifications in. They are always there, and
/// cloaked while they are empty.
fn theirs() -> Vec<HWND> {
    let (mut all, mut last) = (Vec::new(), None);
    while let Ok(h) = unsafe { FindWindowExW(None, last, w!("Windows.UI.Core.CoreWindow"), None) } {
        if is_theirs(h) {
            all.push(h);
        }
        last = Some(h);
    }
    all
}

fn is_theirs(h: HWND) -> bool {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
        let k = GetDpiForWindow(h).max(96) as i32;
        // Its name depends on the language, but not its width.
        (300 * k / 96..520 * k / 96).contains(&(r.right - r.left))
            && platform::class_name(h) == "Windows.UI.Core.CoreWindow"
            && icons::program(h).is_some_and(|p| p.to_lowercase().ends_with(r"\shellexperiencehost.exe"))
    }
}

/// Make it clear and let clicks through, or take that back.
fn clear(h: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let bits = (WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
        let marked = !GetPropW(h, MARK).is_invalid();
        if on && !marked && SetPropW(h, MARK, Some(HANDLE(1 as _))).is_ok() {
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex | bits);
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        } else if !on && marked {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !bits);
            let _ = RemovePropW(h, MARK);
        }
    }
}

fn is_open(h: HWND) -> bool {
    let mut v = 1u32;
    let _ = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut _ as _, 4) };
    v == 0
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Note {
    id: u32,
    /// The way Windows names the program.
    app: String,
    name: String,
    title: String,
    text: String,
}

/// Everything that waits in Windows' own list.
fn read(l: &UserNotificationListener) -> Result<Vec<UserNotification>> {
    Ok(l.GetNotificationsAsync(NotificationKinds::Toast)?.join()?.into_iter().collect())
}

fn understand(n: &UserNotification) -> Result<Note> {
    // Programs that are not installed properly have no name.
    let info = n.AppInfo().ok();
    let name = info.as_ref().and_then(|i| i.DisplayInfo().ok()?.DisplayName().ok()).unwrap_or_default().to_string();
    let app = info.and_then(|i| i.AppUserModelId().ok()).unwrap_or_default().to_string();
    let bindings = n.Notification()?.Visual()?.Bindings()?;
    let mut lines = Vec::new();
    for b in bindings {
        for t in b.GetTextElements()? {
            let t = t.Text()?.to_string();
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if !t.is_empty() {
                lines.push(t);
            }
        }
    }
    let mut lines = lines.into_iter();
    let title = lines.next().unwrap_or_else(|| name.clone());
    Ok(Note { id: n.Id()?, app, name, title, text: lines.collect::<Vec<_>>().join("\n") })
}

static STIR: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn event(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && is_theirs(h) {
        clear(h, true);
        STIR.store(true, SeqCst);
    }
}

const WIDE: f32 = 364.0;
const GAP: f32 = 10.0;
const MOST: usize = 4;

struct Card {
    note: Note,
    icon: Option<ID2D1Bitmap>,
    tall: f32,
    seen: Spring,
    y: Spring,
    left: Duration,
}

fn draw(c: &Canvas, card: &Card, x: f32, over: bool) -> Result<()> {
    let skin = theme::skin(start::SHEET);
    let r = rect(x, card.y.at, WIDE, card.tall);
    c.pill(r, 18.0, faded(skin.base, skin.pill(0.96)))?;
    if over {
        c.pill(r, 18.0, skin.mark(0.05))?;
    }
    c.outline(r, 18.0, 1.0, skin.mark(0.1))?;
    let icon = rect(r.left + 14.0, r.top + 14.0, 36.0, 36.0);
    match &card.icon {
        Some(i) => c.show(i, icon, 1.0),
        None => {
            c.pill(icon, 10.0, skin.mark(0.09))?;
            c.glyph('\u{EA8F}', 17.0, icon, skin.text)?;
        }
    }
    let (left, wide) = (r.left + 62.0, WIDE - 62.0 - 16.0);
    let n = &card.note;
    let named = n.title != n.name;
    c.line(&n.title, 13.5, 600, Align::Left, rect(left, r.top + 11.0, wide - if over { 24.0 } else { 0.0 }, 20.0), skin.text)?;
    let text = if named && n.text.is_empty() { &n.name } else { &n.text };
    c.para(text, 12.5, rect(left, r.top + 32.0, wide, card.tall - 42.0), skin.ink(0.74))?;
    if over {
        c.glyph('\u{E711}', 10.0, close(r), skin.ink(0.7))?;
    }
    Ok(())
}

fn close(r: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F) -> windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
    rect(r.right - 34.0, r.top + 6.0, 28.0, 28.0)
}

/// Press the notification that Windows shows below ours. Only that tells the
/// program which one it was, so that it opens the right chat or page. False if
/// it is gone already.
fn press(title: &str) -> bool {
    let pressed = || -> windows_core::Result<bool> {
        unsafe {
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(ui) = ui.cast::<IUIAutomation2>() {
                let _ = (ui.SetConnectionTimeout(600), ui.SetTransactionTimeout(600));
            }
            let yes = ui.CreatePropertyCondition(UIA_IsInvokePatternAvailablePropertyId, &true.into())?;
            let button = ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_ButtonControlTypeId.0.into())?;
            // The notification as a whole, and not one of its buttons.
            let whole = ui.CreateAndCondition(&yes, &ui.CreateNotCondition(&button)?)?;
            let words = ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_TextControlTypeId.0.into())?;
            let plain = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
            for h in theirs().into_iter().filter(|h| is_open(*h)) {
                let all = ui.ElementFromHandle(h)?.FindAll(TreeScope_Descendants, &whole)?;
                for i in 0..all.Length()? {
                    let e = all.GetElement(i)?;
                    let texts = e.FindAll(TreeScope_Descendants, &words)?;
                    let says = |t: &str| plain(t) == title;
                    let mut ours = false;
                    for i in 0..texts.Length()? {
                        ours |= says(&texts.GetElement(i)?.CurrentName()?.to_string());
                    }
                    if ours {
                        e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?.Invoke()?;
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
    };
    pressed().inspect_err(|e| log::debug!("a notification could not be pressed: {e}")).unwrap_or(false)
}

/// What it is about, or the window of its program, or the program started.
fn open(note: &Note) {
    let (app, title, id) = (note.app.clone(), note.title.clone(), note.id);
    crate::load::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // The program may bring itself to the front then.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let pressed = press(&title);
        log::debug!("a notification was clicked: {}", if pressed { "pressed" } else { "its program is opened" });
        // Only now: what is gone cannot be pressed.
        if let Ok(l) = UserNotificationListener::Current() {
            let _ = l.RemoveNotification(id);
        }
        if pressed {
            return;
        }
        match switcher::shown().into_iter().find(|h| !app.is_empty() && icons::identity(*h).0.eq_ignore_ascii_case(&app)) {
            Some(h) => tap::activate(h),
            None if app.is_empty() => {}
            // The part of Phone Link that notifies has no window.
            None if app.starts_with("MicrosoftWindows.CrossDevice_") => icons::launch("shell:AppsFolder\\Microsoft.YourPhone_8wekyb3d8bbwe!App"),
            None => icons::launch(&format!("shell:AppsFolder\\{app}")),
        }
    });
}

fn run() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        THREAD.store(GetCurrentThreadId(), SeqCst);
        // The answer to a question comes back on this thread only if it listens.
        let mut hook: Option<HWINEVENTHOOK> = None;
        let mut listener = None;
        let mut known: HashSet<u32> = HashSet::new();
        loop {
            float::touches();
            let c = WISH.lock().unwrap().clone().unwrap_or_default();
            if ON.load(SeqCst) != hook.is_some() {
                match hook.take() {
                    Some(h) => {
                        let _ = UnhookWinEvent(h);
                        listener = None;
                        theirs().into_iter().for_each(|h| clear(h, false));
                        DONE.store(true, SeqCst);
                    }
                    None => match listen() {
                        Ok(l) => {
                            known = read(&l)?.iter().filter_map(|n| n.Id().ok()).collect();
                            listener = Some(l);
                            WRONG.lock().unwrap().clear();
                            DONE.store(false, SeqCst);
                            theirs().into_iter().for_each(|h| clear(h, true));
                            hook = Some(SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
                        }
                        Err(e) => {
                            log::warn!("notifications: {e:#}");
                            *WRONG.lock().unwrap() = format!("{e:#}");
                            platform::rest(u32::MAX);
                            continue;
                        }
                    },
                }
            }
            if let Some(l) = listener.as_ref().filter(|_| STIR.swap(false, SeqCst)) {
                session(l, &mut known, &c)?;
                continue;
            }
            platform::rest(u32::MAX);
        }
    }
}

fn listen() -> Result<UserNotificationListener> {
    let l = UserNotificationListener::Current()?;
    let mut access = l.GetAccessStatus()?;
    if access == UserNotificationListenerAccessStatus::Unspecified {
        access = l.RequestAccessAsync()?.join()?;
    }
    anyhow::ensure!(
        access == UserNotificationListenerAccessStatus::Allowed,
        "Windows does not let apps read notifications. Allow it in Windows Settings, under Privacy & security, Notifications."
    );
    Ok(l)
}

/// Lines a text needs, at most three.
fn tall(c: &Canvas, n: &Note) -> f32 {
    let lines: f32 = n.text.lines().map(|l| (c.line_width(l, 12.5, 400).unwrap_or(0.0) / (WIDE - 84.0)).ceil().max(1.0)).sum();
    64.0f32.max(44.0 + lines.clamp(1.0, 3.0) * 17.0)
}

/// From the first notification until the last one is gone.
fn session(l: &UserNotificationListener, known: &mut HashSet<u32>, c: &config::Notes) -> Result<()> {
    let hwnd = float::window(w!("RustPaper notifications"), false)?;
    struct Gone(HWND);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    let _gone = Gone(hwnd);
    let (_, k) = float::main_monitor();
    let k = k * c.size.clamp(80, 150) as f32 / 100.0;
    let layer = Layer::new(paint::device()?, hwnd, (((WIDE + 2.0) * k).ceil() as u32, (MOST as f32 * 110.0 * k) as u32), k)?;
    layer.pose(1.0, 0.0, 1.0)?;
    let mut cards: Vec<Card> = Vec::new();
    let (mut asked, mut last) = (Instant::now() - Duration::from_secs(1), Instant::now());
    let mut mouse: Option<(f32, f32)> = None;
    let mut shown = false;
    let mut placed = 0;
    let began = Instant::now();
    loop {
        for t in float::touches() {
            match t {
                Touch::Move(x, y) | Touch::Down(x, y) => mouse = Some((x as f32 / k, y as f32 / k)),
                Touch::Leave => mouse = None,
                Touch::Up(x, y) => {
                    let (x, y) = (x as f32 / k, y as f32 / k);
                    if let Some(i) = cards.iter().position(|c| c.seen.to > 0.0 && inside(rect(0.0, c.y.at, WIDE, c.tall), x, y)) {
                        let card = &mut cards[i];
                        card.seen.to = 0.0;
                        if !inside(close(rect(0.0, card.y.at, WIDE, card.tall)), x, y) {
                            open(&card.note);
                        } else {
                            let _ = l.RemoveNotification(card.note.id);
                        }
                    }
                }
                Touch::Right => {
                    if let Some(card) = mouse.and_then(|(x, y)| cards.iter_mut().find(|c| inside(rect(0.0, c.y.at, WIDE, c.tall), x, y))) {
                        card.seen.to = 0.0;
                        let _ = l.RemoveNotification(card.note.id);
                    }
                }
                Touch::Wheel(_) => {}
            }
        }
        // More may come while Windows still shows the one before.
        let stirred = STIR.swap(false, SeqCst);
        if (stirred || asked.elapsed() > Duration::from_millis(350)) && theirs().into_iter().any(is_open) {
            asked = Instant::now();
            let quiet = !c.games && platform::game_in_front() || crate::ui::away();
            for n in read(l)? {
                let id = n.Id()?;
                if !known.insert(id) || quiet {
                    continue;
                }
                let Ok(note) = understand(&n) else { continue };
                log::debug!("a notification of {}", note.name);
                let icon = Some(&note.app).filter(|a| !a.is_empty());
                let icon = icon.and_then(|a| icons::load(&format!("shell:AppsFolder\\{a}"), (36.0 * k) as i32).ok()).map(icons::trim);
                let icon = icon.and_then(|i| layer.canvas.bitmap(&i.px, i.w, i.h).ok());
                let tall = tall(&layer.canvas, &note);
                let left = Duration::from_secs(c.seconds.clamp(2, 60) as u64);
                cards.insert(0, Card { note, icon, tall, seen: Spring { to: 1.0, ..Spring::new(0.0) }, y: Spring::new(0.0), left });
                if let Some(old) = cards.get_mut(MOST - 1) {
                    old.left = old.left.min(Duration::from_millis(1));
                }
            }
        }
        let now = Instant::now();
        let step = now.duration_since(std::mem::replace(&mut last, now));
        let bottom = matches!(c.corner, Corner::BottomRight | Corner::BottomLeft);
        // The newest is nearest to the edge of the screen.
        let mut y = 0.0;
        let whole: f32 = cards.iter().filter(|c| c.seen.to > 0.0).map(|c| c.tall + GAP).sum::<f32>();
        let height = cards.iter().map(|c| c.tall + GAP).sum::<f32>().max(whole);
        for card in cards.iter_mut() {
            if mouse.is_none() {
                card.left = card.left.saturating_sub(step);
            }
            if card.left.is_zero() {
                card.seen.to = 0.0;
            }
            let to = if bottom { height - GAP - y - card.tall } else { y };
            if card.seen.at == 0.0 && card.seen.to > 0.0 {
                card.y = Spring::new(to);
            }
            card.y.to = to;
            if card.seen.to > 0.0 {
                y += card.tall + GAP;
            }
            card.seen.step(step.as_secs_f32().min(0.03));
            card.y.step(step.as_secs_f32().min(0.03));
        }
        let many = cards.len();
        cards.retain(|c| c.seen.to > 0.0 || c.seen.at > 0.03);
        if cards.len() != many {
            // What is left moves up from where it is seen, in a smaller window.
            let less = height - cards.iter().map(|c| c.tall + GAP).sum::<f32>();
            if bottom {
                cards.iter_mut().for_each(|c| (c.y.at, c.y.to) = (c.y.at - less, c.y.to - less));
            }
        }
        if cards.is_empty() {
            if shown {
                float::show(hwnd, false);
            }
            // Its text may take a moment longer than its window.
            if shown || began.elapsed() > Duration::from_millis(1500) || !ON.load(SeqCst) {
                return Ok(());
            }
            platform::rest(60);
            continue;
        }
        let tall = (cards.iter().map(|c| c.tall + GAP).sum::<f32>() * k).ceil() as i32;
        if tall != placed {
            placed = tall;
            let info = work();
            let (w, edge) = (((WIDE + 2.0) * k).ceil() as i32, (14.0 * k) as i32);
            let x = match c.corner {
                Corner::TopLeft | Corner::BottomLeft => info.left + edge,
                Corner::Top => (info.left + info.right - w) / 2,
                _ => info.right - edge - w,
            };
            let y = if bottom { info.bottom - tall - 4 } else { info.top + edge + if c.corner == Corner::Top { (52.0 * k) as i32 } else { 0 } };
            unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, tall, SWP_NOACTIVATE)? };
        }
        let left = matches!(c.corner, Corner::TopLeft | Corner::BottomLeft);
        layer.canvas.frame(|| {
            for card in cards.iter().rev() {
                let s = card.seen.at;
                let x = match c.corner {
                    Corner::Top => 0.0,
                    _ => (1.0 - s) * 60.0 * if left { -1.0 } else { 1.0 },
                };
                let over = mouse.is_some_and(|(x, y)| inside(rect(0.0, card.y.at, WIDE, card.tall), x, y));
                layer.canvas.veil((s * 1.5).min(1.0), if c.corner == Corner::Top { (s - 1.0) * 30.0 } else { 0.0 }, || draw(&layer.canvas, card, x, over))?;
            }
            Ok(())
        })?;
        if !std::mem::replace(&mut shown, true) {
            float::show(hwnd, true);
        }
        if cards.iter().all(|c| c.seen.still() && c.y.still()) {
            // Until the next one goes, or something else happens.
            let next = cards.iter().map(|c| c.left).min().unwrap_or_default().as_millis() as u32;
            platform::rest(next.clamp(1, 350));
            if mouse.is_some() {
                last = Instant::now();
            }
        } else {
            let _ = unsafe { DwmFlush() };
        }
    }
}

/// The main monitor without its taskbar.
fn work() -> RECT {
    use windows::Win32::Graphics::Gdi::*;
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut info) };
    info.rcWork
}

/// One of ours, to see how they look.
pub fn example() -> Result<()> {
    use windows::Data::Xml::Dom::XmlDocument;
    let x = XmlDocument::new()?;
    x.LoadXml(&"<toast><visual><binding template=\"ToastGeneric\"><text>This is how they look</text><text>Click one to open its app, right click to remove it</text></binding></visual><audio silent=\"true\"/></toast>".into())?;
    // Windows only takes them from programs it knows, like Explorer.
    ToastNotificationManager::CreateToastNotifierWithId(&"Microsoft.Windows.Explorer".into())?.Show(&ToastNotification::CreateToastNotification(&x)?).context("Windows did not take it")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads what is there now, without showing any of its text.
    #[test]
    #[ignore]
    fn reads_what_waits() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let l = listen().unwrap();
        let began = Instant::now();
        let all = read(&l).unwrap();
        let took = began.elapsed();
        let notes: Vec<_> = all.iter().map(|n| understand(n).map(|n| (n.title.len(), n.text.len()))).collect();
        notes.iter().filter_map(|n| n.as_ref().err()).for_each(|e| println!("why: {e:?}"));
        println!("{} in {took:?}, {} understood; windows: {:?}", all.len(), notes.iter().filter(|n| n.is_ok()).count(), theirs());
        assert!(!theirs().is_empty() && notes.iter().all(|n| n.is_ok()));
    }

    /// A real one: Windows' own window is clear meanwhile, and as before after.
    #[test]
    #[ignore]
    fn a_real_one_is_shown() {
        theme::wear();
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let before = unsafe { GetWindowLongPtrW(theirs()[0], GWL_EXSTYLE) };
        configure(&config::Notes { on: true, seconds: 2, ..Default::default() });
        std::thread::sleep(Duration::from_millis(500));
        example().unwrap();
        let ours = || unsafe { FindWindowW(None, w!("RustPaper notifications")) }.ok().filter(|h| unsafe { IsWindowVisible(*h) }.as_bool());
        let began = Instant::now();
        while ours().is_none() && began.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("ours after {:?}, theirs open {}", began.elapsed(), is_open(theirs()[0]));
        std::thread::sleep(Duration::from_millis(500));
        let ex = unsafe { GetWindowLongPtrW(theirs()[0], GWL_EXSTYLE) };
        if let Some(h) = ours() {
            let mut r = RECT::default();
            let _ = unsafe { GetWindowRect(h, &mut r) };
            let (w, t) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            println!("at {r:?}");
            let mut px = crate::snip::copy(r.into()).unwrap();
            px.chunks_exact_mut(4).for_each(|p| (p.swap(0, 2), p[3] = 255).1);
            let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
            image::RgbaImage::from_raw(w, t, px).unwrap().save(dir.join("notes-live.png")).unwrap();
        }
        let shown = ours().is_some();
        let began = Instant::now();
        while ours().is_some() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("gone after {:?}", began.elapsed());
        leave();
        let after = unsafe { GetWindowLongPtrW(theirs()[0], GWL_EXSTYLE) };
        println!("{before:#x} {ex:#x} {after:#x} {}", problem());
        assert!(shown && ours().is_none() && after == before && ex & WS_EX_TRANSPARENT.0 as isize != 0);
        let l = listen().unwrap();
        for n in read(&l).unwrap() {
            if understand(&n).is_ok_and(|n| n.title == "This is how they look" || n.title == "RustPaper test") {
                l.RemoveNotification(n.Id().unwrap()).unwrap();
            }
        }
    }

    #[test]
    #[ignore]
    fn picture_of_notifications() {
        theme::wear();
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dir = std::path::PathBuf::from(std::env::var("RP_SHOTS").unwrap());
        let c = Canvas::bare(paint::device().unwrap(), (1160, 900), 3.0).unwrap();
        let texts = [
            ("Discord", "Mia", "are you on tonight? we need one more for ranked", "shell:AppsFolder\\Chrome"),
            ("Steam", "Your friend is now playing Hades II", "", "shell:AppsFolder\\Microsoft.Windows.Explorer"),
            ("Windows Security", "No threats found", "Microsoft Defender Antivirus scanned your device at 14:02. No new threats were found since the last scan, and nothing needs your attention.", ""),
        ];
        let mut y = 4.0;
        let cards: Vec<Card> = texts.iter().map(|(name, title, text, icon)| {
            let note = Note { name: name.to_string(), title: title.to_string(), text: text.to_string(), ..Default::default() };
            let icon = icons::load(icon, 128).ok().and_then(|i| c.bitmap(&i.px, i.w, i.h).ok());
            let tall = tall(&c, &note);
            let card = Card { note, icon, tall, seen: Spring::new(1.0), y: Spring::new(y), left: Duration::ZERO };
            y += tall + GAP;
            card
        }).collect();
        c.frame(|| cards.iter().enumerate().try_for_each(|(i, card)| draw(&c, card, 8.0, i == 1))).unwrap();
        c.snapshot().unwrap().save(dir.join("notes.png")).unwrap();
    }
}
