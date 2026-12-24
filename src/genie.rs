//! Windows pour into the taskbar, rise out of it, and glide when maximized.
//!
//! The desktop compositor can show live pictures of any window in ours, also
//! of one that is made invisible. So the real window hides for a moment while
//! its picture, cut into thin strips, moves in a clear window above. The
//! compositor does all the drawing.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicIsize, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::*,
    Graphics::{Direct3D11::ID3D11Device, DirectComposition::*, Dwm::*, Dxgi::IDXGIDevice, Gdi::*},
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::WindowsAndMessaging::*,
};
use windows_core::{Interface, w};
use windows_numerics::Matrix3x2;

use crate::glass::{Dwm, Picture, unseen};

const LENGTH: f32 = 0.36;
/// Width of what arrives at the taskbar.
const NECK: f32 = 44.0;

/// The window that is moving, or 0.
static MOVING: AtomicIsize = AtomicIsize::new(0);

pub fn moving() -> isize {
    MOVING.load(SeqCst)
}

#[derive(Clone, Copy, Debug)]
pub enum Move {
    /// From where the window was, into this point of the taskbar.
    Pour(Place, (i32, i32)),
    /// Out of that point, to wherever the window comes back.
    Rise((i32, i32)),
    /// From where it was to where it is now.
    Glide(Place),
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Where the row of a window that is `y` pixels below its top is at time `t`
/// of 0 to 1: left edge, right edge, and how far down.
fn row(y: f32, t: f32, from: [f32; 4], to: (f32, f32)) -> (f32, f32, f32) {
    let [l, top, r, _] = from;
    let reach = (to.1 - top).max(1.0);
    // First the lower part narrows, then everything slides down that funnel.
    let bend = smooth(t / 0.45);
    let slide = ((t - 0.18) / 0.82).clamp(0.0, 1.0);
    let at = top + y + slide * slide * reach;
    let pull = smooth((at - top) / reach) * bend;
    let mix = |a: f32, b: f32| a + (b - a) * pull;
    (mix(l, to.0 - NECK / 2.0), mix(r, to.0 + NECK / 2.0), at)
}

type Job = (isize, Move, u32);
static JOBS: Mutex<Option<Sender<Job>>> = Mutex::new(None);

/// Make what takes long to make, so the first animation starts at once.
pub fn prepare() {
    let mut jobs = JOBS.lock().unwrap();
    if jobs.is_none() {
        let (send, get) = channel();
        *jobs = Some(send);
        std::thread::spawn(move || {
            if let Err(e) = run(get) {
                log::warn!("window animations: {e:#}");
            }
        });
    }
}

/// Animate a window in the background, `speed` percent as fast as usual.
pub fn play(window: isize, what: Move, speed: u32) {
    prepare();
    if MOVING.compare_exchange(0, window, SeqCst, SeqCst).is_err() {
        return;
    }
    let sent = JOBS.lock().unwrap().as_ref().is_some_and(|j| j.send((window, what, speed)).is_ok());
    if !sent {
        MOVING.store(0, SeqCst);
    }
    crate::glass::wake();
}

fn run(jobs: Receiver<Job>) -> Result<()> {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut stage = Stage::new()?;
    for (window, what, speed) in jobs {
        let start = Instant::now();
        let r = unsafe { stage.perform(HWND(window as _), what, speed.clamp(30, 300) as f32 / 100.0) };
        MOVING.store(0, SeqCst);
        crate::glass::wake();
        match r {
            Ok((ready, pictures)) => log::debug!("{what:?}: ready after {ready:?}, {pictures} pictures in {:?}", start.elapsed()),
            Err(e) => log::debug!("{what:?}: {e:#}"),
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            // The driver restarted; everything made with it is void.
            if stage.device.GetDeviceRemovedReason().is_err() {
                stage = Stage::new()?;
            }
        }
    }
    Ok(())
}

/// Keeps a window invisible for as long as this lives.
struct Hidden {
    window: HWND,
    /// Its own see-through setting, if it had one.
    before: Option<(COLORREF, u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS)>,
    /// Stay able to hide at once: a minimized window that comes back is busy,
    /// and would only take on the style after it has been seen.
    ready: bool,
}

const READY: windows_core::PCWSTR = w!("RustPaperReady");

impl Hidden {
    fn new(window: HWND) -> Result<Self> {
        unsafe {
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE);
            let ours = !RemovePropW(window, READY).unwrap_or_default().is_invalid();
            let before = if ours {
                None
            } else if ex as u32 & WS_EX_LAYERED.0 != 0 {
                let (mut key, mut alpha, mut flags) = Default::default();
                // Fails for windows that draw their own transparency.
                GetLayeredWindowAttributes(window, Some(&mut key), Some(&mut alpha), Some(&mut flags))?;
                Some((key, alpha, flags))
            } else {
                SetWindowLongPtrW(window, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
                None
            };
            let hidden = Self { window, before, ready: false };
            SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA)?;
            Ok(hidden)
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        unsafe {
            if let Some((key, alpha, flags)) = self.before {
                let _ = SetLayeredWindowAttributes(self.window, key, alpha, flags);
                return;
            }
            let _ = SetLayeredWindowAttributes(self.window, COLORREF(0), 255, LWA_ALPHA);
            if self.ready && SetPropW(self.window, READY, Some(HANDLE(1 as _))).is_ok() {
                return;
            }
            let ex = GetWindowLongPtrW(self.window, GWL_EXSTYLE);
            SetWindowLongPtrW(self.window, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
        }
    }
}

/// Take back what keeps a minimized window ready.
pub fn forget(window: HWND) {
    unsafe {
        if MOVING.load(SeqCst) != window.0 as isize && !RemovePropW(window, READY).unwrap_or_default().is_invalid() {
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE);
            SetWindowLongPtrW(window, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
        }
    }
}

/// Where one sees a window, and how wide the invisible border is that it has
/// on the left and at the top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub seen: RECT,
    /// With that border. Up to date at once, while the other one lags.
    pub all: RECT,
    border: (i32, i32),
}

pub fn place(window: HWND) -> Option<Place> {
    let (mut r, mut all) = (RECT::default(), RECT::default());
    unsafe {
        if IsIconic(window).as_bool() {
            return None;
        }
        DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32).ok()?;
        GetWindowRect(window, &mut all).ok()?;
    }
    let border = ((r.left - all.left).clamp(0, 40), (r.top - all.top).clamp(0, 40));
    (r.right - r.left > 40 && r.bottom - r.top > 40 && r.left > -30000).then_some(Place { seen: r, all, border })
}

/// The clear window everything moves in.
struct Stage {
    device: ID3D11Device,
    dwm: Dwm,
    dev: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    over: HWND,
}

impl Drop for Stage {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.over);
        }
    }
}

impl Stage {
    fn new() -> Result<Self> {
        unsafe {
            let me = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc), hInstance: me.into(), lpszClassName: w!("RustPaperGenie"), ..Default::default()
            });
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let over = CreateWindowExW(ex, w!("RustPaperGenie"), None, WS_POPUP, 0, 0, 1, 1, None, None, Some(me.into()), None)?;
            let _ = SetLayeredWindowAttributes(over, COLORREF(0), 255, LWA_ALPHA);
            unseen(over);
            let device = crate::paint::device()?;
            let dev: IDCompositionDesktopDevice = DCompositionCreateDevice3(&device.cast::<IDXGIDevice>()?)?;
            let target = dev.CreateTargetForHwnd(over, true)?;
            let root = dev.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Self { device, dwm: Dwm::get()?, dev, _target: target, root, over })
        }
    }

    /// How long it took to begin, and how many pictures were shown.
    unsafe fn perform(&mut self, window: HWND, what: Move, speed: f32) -> Result<(Duration, u32)> {
        let mut strips = Vec::new();
        let mut hidden = None;
        let result = unsafe { self.show(window, what, speed, &mut strips, &mut hidden) };
        if let Some(h) = &mut hidden {
            h.ready = matches!(what, Move::Pour(..)) && unsafe { IsIconic(window) }.as_bool();
        }
        // The real one is back before its picture goes.
        drop(hidden);
        unsafe {
            if result.is_ok() && !matches!(what, Move::Pour(..)) {
                let _ = DwmFlush();
            }
            let _ = ShowWindow(self.over, SW_HIDE);
            let _ = self.root.RemoveAllVisuals();
            let _ = self.dev.Commit();
        }
        result
    }

    unsafe fn show(
        &mut self, window: HWND, what: Move, speed: f32, strips: &mut Vec<(Picture, IDCompositionVisual2, i32)>, hidden: &mut Option<Hidden>,
    ) -> Result<(Duration, u32)> {
        let began = Instant::now();
        // In its new place it would flash up before it gets there.
        if !matches!(what, Move::Pour(..)) {
            *hidden = Some(Hidden::new(window)?);
        }
        let here = |not: Option<Place>| -> Result<Place> {
            loop {
                if let Some(r) = place(window).filter(|r| Some(r.seen) != not.map(|n| n.seen)) {
                    return Ok(r);
                }
                ensure!(began.elapsed() < Duration::from_millis(80), "the window did not appear");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let (from, to, point) = match what {
            Move::Pour(r, p) => (r, r, p),
            Move::Rise(p) => {
                let r = here(None)?;
                (r, r, p)
            }
            Move::Glide(old) => {
                let r = here(Some(old))?;
                (old, r, (0, 0))
            }
        };
        let (x, y) = to.border;
        let (from, to) = (from.seen, to.seen);
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: (to.left + to.right) / 2, y: (to.top + to.bottom) / 2 }, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            ensure!(GetMonitorInfoW(monitor, &mut info).as_bool(), "no monitor");
            let m = info.rcMonitor;
            // The picture is as large as the window is now.
            let (w, h) = (to.right - to.left, to.bottom - to.top);
            let count = if matches!(what, Move::Glide(_)) { 1 } else { (h / 6).clamp(16, 180) };
            for i in 0..count {
                let (y0, y1) = (h * i / count, h * (i + 1) / count);
                let p = self.dwm.picture(self.over, window, RECT { left: x, top: y + y0, right: x + w, bottom: y + y1 }, &self.dev).context("no picture")?;
                let holder = self.dev.CreateVisual()?;
                holder.AddVisual(&p.visual, true, None)?;
                self.root.AddVisual(&holder, true, None)?;
                strips.push((p, holder, y0));
            }
            let local = |r: RECT| [r.left - m.left, r.top - m.top, r.right - m.left, r.bottom - m.top].map(|v| v as f32);
            let (from, to) = (local(from), local(to));
            let point = ((point.0 - m.left) as f32, (point.1 - m.top) as f32);
            let start = Instant::now();
            let (mut count, mut ready) = (0, Duration::ZERO);
            loop {
                let t = (start.elapsed().as_secs_f32() * speed / LENGTH).min(1.0);
                for (_, v, y) in strips.iter() {
                    let y = *y as f32;
                    let (l, r, top, tall) = match what {
                        Move::Glide(_) => {
                            let [l, top, r, b] = glide(t, from, to);
                            (l, r, top, (b - top) / h as f32)
                        }
                        // Whole pixels, or lines show between the strips.
                        _ => {
                            let t = if let Move::Rise(_) = what { (1.0 - t).powi(2) } else { t };
                            let (l, r, at) = row(y, t, from, point);
                            (l, r, at.round(), 1.0)
                        }
                    };
                    v.SetTransform2(&Matrix3x2 { M11: (r - l) / w as f32, M12: 0.0, M21: 0.0, M22: tall, M31: l, M32: top })?;
                }
                self.dev.Commit()?;
                if count == 0 {
                    let _ = SetWindowPos(
                        self.over, Some(HWND_TOPMOST), m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    ready = began.elapsed();
                    if hidden.is_none() {
                        *hidden = Hidden::new(window).ok();
                    }
                }
                count += 1;
                if DwmFlush().is_err() {
                    std::thread::sleep(Duration::from_millis(16));
                }
                if t >= 1.0 {
                    return Ok((ready, count));
                }
            }
        }
    }
}

/// Between two places, quick at first and soft at the end.
fn glide(t: f32, from: [f32; 4], to: [f32; 4]) -> [f32; 4] {
    let at = 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4);
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * at)
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_start_in_place_and_end_in_the_taskbar() {
        let from = [100.0, 50.0, 900.0, 650.0];
        let to = (300.0, 1080.0);
        assert_eq!(row(0.0, 0.0, from, to), (100.0, 900.0, 50.0));
        assert_eq!(row(600.0, 0.0, from, to).2, 650.0);
        let (l, r, y) = row(0.0, 1.0, from, to);
        assert!(y >= to.1 && (l - 278.0).abs() < 0.01 && (r - 322.0).abs() < 0.01);
        // Rows stay in order.
        assert!((0..20).all(|t| row(10.0, t as f32 / 20.0, from, to).2 > row(4.0, t as f32 / 20.0, from, to).2));
    }

    #[test]
    fn gliding_starts_and_ends_in_place() {
        let (a, b) = ([10.0, 20.0, 300.0, 200.0], [0.0, 0.0, 1920.0, 1032.0]);
        assert_eq!((glide(0.0, a, b), glide(1.0, a, b)), (a, b));
    }
}
