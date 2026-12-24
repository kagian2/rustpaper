//! How busy the PC is, for wallpapers that show it. Counts once a second, and
//! only while one of them is in sight.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::SeqCst},
};
use std::time::Duration;

use anyhow::{Result, ensure};
use serde::Serialize;
use windows::Win32::System::{Performance::*, Registry::*, SystemInformation::*};
use windows_core::{HSTRING, PCWSTR, w};

/// Named as Lively's pages expect.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Load {
    name_cpu: String,
    name_gpu: String,
    name_net_card: String,
    #[serde(rename = "CurrentCpu")]
    cpu: f64,
    #[serde(rename = "CurrentGpu3D")]
    gpu: f64,
    /// Bytes a second.
    #[serde(rename = "CurrentNetDown")]
    down: f64,
    #[serde(rename = "CurrentNetUp")]
    up: f64,
    /// Megabytes.
    #[serde(rename = "CurrentRamAvail")]
    free: u64,
    total_ram: u64,
}

static NOW: Mutex<Option<Load>> = Mutex::new(None);
static ASKED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The latest numbers. Asking keeps them coming.
pub fn load() -> Option<Load> {
    ASKED.store(true, SeqCst);
    if !RUNNING.swap(true, SeqCst) {
        std::thread::spawn(|| {
            if let Err(e) = count() {
                log::warn!("system load: {e:#}");
            }
            *NOW.lock().unwrap() = None;
            RUNNING.store(false, SeqCst);
        });
    }
    NOW.lock().unwrap().clone()
}

fn registry(key: PCWSTR, name: PCWSTR) -> String {
    let mut buf = [0u16; 256];
    let mut size = size_of_val(&buf) as u32;
    let read = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size))
    };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if read.is_ok() { String::from_utf16_lossy(&buf[..n]).trim().to_string() } else { String::new() }
}

struct Query(PDH_HQUERY);

impl Drop for Query {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.0) };
    }
}

fn count() -> Result<()> {
    unsafe {
        let mut q = PDH_HQUERY::default();
        ensure!(PdhOpenQueryW(None, 0, &mut q) == 0, "no performance counters");
        let q = Query(q);
        let add = |path: &str| {
            let mut c = PDH_HCOUNTER::default();
            (PdhAddEnglishCounterW(q.0, &HSTRING::from(path), 0, &mut c) == 0).then_some(c)
        };
        let cpu = add(r"\Processor(_Total)\% Processor Time");
        let gpu = add(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
        let down = add(r"\Network Interface(*)\Bytes Received/sec");
        let up = add(r"\Network Interface(*)\Bytes Sent/sec");
        let card = w!(r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0000");
        let mut l = Load {
            name_cpu: registry(w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"), w!("ProcessorNameString")),
            name_gpu: registry(card, w!("DriverDesc")),
            name_net_card: "Network".into(),
            ..Default::default()
        };
        PdhCollectQueryData(q.0);
        while ASKED.swap(false, SeqCst) {
            std::thread::sleep(Duration::from_secs(1));
            PdhCollectQueryData(q.0);
            l.cpu = cpu.map_or(0.0, |c| sum(c));
            l.gpu = gpu.map_or(0.0, |c| sum(c)).min(100.0);
            l.down = down.map_or(0.0, |c| sum(c));
            l.up = up.map_or(0.0, |c| sum(c));
            let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut m).is_ok() {
                (l.free, l.total_ram) = (m.ullAvailPhys >> 20, m.ullTotalPhys >> 20);
            }
            *NOW.lock().unwrap() = Some(l.clone());
        }
    }
    Ok(())
}

/// Everything a counter found, added up.
fn sum(c: PDH_HCOUNTER) -> f64 {
    unsafe {
        let (mut size, mut n) = (0, 0);
        PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut n, None);
        if size == 0 {
            return 0.0;
        }
        // The names are stored behind the items; u64 keeps it all aligned.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut n, Some(items)) != 0 {
            return 0.0;
        }
        let items = std::slice::from_raw_parts(items, n as usize);
        items.iter().filter(|i| i.FmtValue.CStatus == 0).map(|i| i.FmtValue.Anonymous.doubleValue).sum()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_something() {
        // Windows takes a moment to start its counters.
        let mut tries = (0..100).filter_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            super::load()
        });
        let l = tries.next().expect("numbers after some seconds");
        assert!(l.total_ram > 1000 && l.free > 0 && l.free < l.total_ram && !l.name_cpu.is_empty());
        assert!((0.0..=100.0).contains(&l.cpu) && l.gpu >= 0.0);
        assert!(serde_json::to_string(&l).unwrap().contains("\"CurrentGpu3D\""));
    }
}
