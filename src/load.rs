//! What each part of RustPaper costs the processor. Every thread is named
//! after the line that began it, and `rustpaper load` measures all of them.

use std::{
    collections::HashMap,
    panic::Location,
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

use windows::{
    Wdk::System::Threading::{NtQueryInformationThread, THREADINFOCLASS},
    Win32::{
        Foundation::*,
        System::{Diagnostics::ToolHelp::*, LibraryLoader::*, ProcessStatus::*, Threading::*},
    },
};
use windows_core::PCWSTR;

windows_core::link!("kernel32.dll" "system" fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> windows_core::BOOL);

/// Like `std::thread::spawn`, with a name one can find it by.
#[track_caller]
pub fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    let at = Location::caller();
    let file = at.file().rsplit(['\\', '/']).next().unwrap_or_default().trim_end_matches(".rs");
    Builder::new().name(format!("{file} {}", at.line())).spawn(f).expect("starting a thread")
}

/// The library a thread began in, for those that are not ours.
unsafe fn module(h: HANDLE) -> Option<String> {
    unsafe {
        let mut at = 0usize;
        // ThreadQuerySetWin32StartAddress
        NtQueryInformationThread(h, THREADINFOCLASS(9), &mut at as *mut _ as _, 8, std::ptr::null_mut()).ok().ok()?;
        let mut m = HMODULE::default();
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, PCWSTR(at as _), &mut m).ok()?;
        let mut name = [0u16; 260];
        let n = GetModuleFileNameW(Some(m), &mut name) as usize;
        String::from_utf16_lossy(&name[..n]).rsplit('\\').next().map(Into::into)
    }
}

/// Processor cycles of each thread so far, and its name.
fn all() -> HashMap<u32, (u64, String)> {
    let mut out = HashMap::new();
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return out };
        let mut t = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(list, &mut t).is_ok();
        while more {
            if t.th32OwnerProcessID == GetCurrentProcessId()
                && let Ok(h) = OpenThread(THREAD_QUERY_INFORMATION, false, t.th32ThreadID)
            {
                let mut cycles = 0;
                let _ = QueryThreadCycleTime(h, &mut cycles);
                let name = GetThreadDescription(h).ok().and_then(|n| {
                    let s = n.to_string().ok();
                    LocalFree(Some(HLOCAL(n.0 as _)));
                    s
                });
                let name = name.filter(|n| !n.is_empty()).or_else(|| module(h)).unwrap_or_default();
                out.insert(t.th32ThreadID, (cycles, name));
                let _ = CloseHandle(h);
            }
            more = Thread32Next(list, &mut t).is_ok();
        }
        let _ = CloseHandle(list);
    }
    out
}

/// Milliseconds of one core per second for each part, the largest first.
fn measure(time: Duration) -> Vec<(f64, String)> {
    let spin = || {
        // How many cycles a millisecond has here.
        let (t, mut a, mut b) = (Instant::now(), 0, 0);
        unsafe {
            let me = GetCurrentThread();
            let _ = QueryThreadCycleTime(me, &mut a);
            while t.elapsed() < Duration::from_millis(20) {
                std::hint::spin_loop();
            }
            let _ = QueryThreadCycleTime(me, &mut b);
        }
        (b - a) as f64 / t.elapsed().as_secs_f64() / 1000.0
    };
    let (per, began, before) = (spin(), Instant::now(), all());
    std::thread::sleep(time);
    let (after, s) = (all(), began.elapsed().as_secs_f64());
    let mut sum = HashMap::<String, f64>::new();
    for (id, (cycles, name)) in after {
        let old = before.get(&id).map_or(0, |b| b.0);
        *sum.entry(name).or_default() += cycles.saturating_sub(old) as f64 / per / s;
    }
    let mut list: Vec<_> = sum.into_iter().map(|(n, ms)| (ms, n)).collect();
    list.sort_by(|a, b| b.0.total_cmp(&a.0));
    list
}

/// Measure for ten seconds and put the result into the log.
pub fn report() {
    spawn(|| {
        let all = measure(Duration::from_secs(10));
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        unsafe {
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m as *mut _ as _, size_of_val(&m) as u32);
        }
        let parts: Vec<_> = all.iter().filter(|a| a.0 >= 0.05).map(|(ms, n)| format!("{n} {ms:.1}")).collect();
        log::info!("load: {:.1} ms of a core per second, {} MB. {}", all.iter().map(|a| a.0).sum::<f64>(), m.PrivateUsage >> 20, parts.join(", "));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_who_works() {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        let busy = spawn(move || while !s.load(std::sync::atomic::Ordering::SeqCst) { std::hint::spin_loop() });
        let all = measure(Duration::from_millis(200));
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        busy.join().unwrap();
        let (ms, _) = all.iter().find(|a| a.1.starts_with("load ")).unwrap();
        assert!(*ms > 200.0, "{all:?}");
    }
}
