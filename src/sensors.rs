//! How busy and how warm the PC is. Read once a second on one thread, and
//! only while somebody asks. Needs no rights and no driver of its own; what
//! cannot be read that way, like the heat of the processor, is not here.

use std::{
    collections::HashMap,
    ffi::{CString, c_char, c_void},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use windows::{
    Wdk::Graphics::Direct3D::*,
    Win32::{
        Foundation::{HMODULE, LUID},
        Graphics::Dxgi::*,
        System::{LibraryLoader::*, Performance::*, SystemInformation::*},
    },
};
use windows_core::{HSTRING, PCSTR, s, w};

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Reading {
    /// Percent.
    pub cpu: f32,
    /// Of the graphics card that does the most.
    pub gpu: Option<f32>,
    pub card: String,
    /// Degrees Celsius.
    pub heat: Option<f32>,
    /// Bytes used, and all of it.
    pub video: Option<(u64, u64)>,
    pub memory: (u64, u64),
    /// Bytes a second.
    pub down: f64,
    pub up: f64,
}

static NOW: Mutex<Option<Reading>> = Mutex::new(None);
static ASKED: Mutex<Option<Instant>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// So long after the last question it stops. Those who ask do it once a second.
const PATIENCE: Duration = Duration::from_millis(2500);

/// The latest numbers, or nothing in the first moment. Asking keeps them coming.
pub fn now() -> Option<Reading> {
    *ASKED.lock().unwrap() = Some(Instant::now());
    if !RUNNING.swap(true, SeqCst) {
        crate::load::spawn(|| {
            let mut meter = Meter::new();
            // The first numbers should not take a whole second.
            let mut wait = Duration::from_millis(300);
            while ASKED.lock().unwrap().is_some_and(|t| t.elapsed() < PATIENCE) {
                std::thread::sleep(wait);
                let new = meter.read();
                *NOW.lock().unwrap() = Some(new);
                wait = Duration::from_secs(1);
            }
            *NOW.lock().unwrap() = None;
            RUNNING.store(false, SeqCst);
        });
    }
    NOW.lock().unwrap().clone()
}

/// The most telling numbers, short: names and values.
pub fn cells(r: Option<&Reading>) -> Vec<(&'static str, String)> {
    let Some(r) = r else {
        return ["CPU", "GPU", "RAM", "Download"].map(|n| (n, "–".to_string())).to_vec();
    };
    let mut all = vec![("CPU", format!("{:.0}%", r.cpu))];
    all.extend(r.gpu.map(|g| ("GPU", format!("{g:.0}%"))));
    all.extend(r.heat.map(|h| ("GPU heat", format!("{h:.0}°"))));
    all.push(("RAM", room(r.memory.0)));
    all.extend(r.video.map(|v| ("VRAM", room(v.0))));
    all.push(("Download", speed(r.down)));
    all
}

/// Like `14.2 GB`.
pub fn room(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

/// Like `340 KB/s`.
pub fn speed(bytes: f64) -> String {
    let k = bytes / 1000.0;
    match k {
        ..999.5 => format!("{k:.0} KB/s"),
        ..9950.0 => format!("{:.1} MB/s", k / 1000.0),
        ..999_500.0 => format!("{:.0} MB/s", k / 1000.0),
        _ => format!("{:.1} GB/s", k / 1e6),
    }
}

struct Meter {
    counters: Option<Counters>,
    cards: Vec<Card>,
    /// The card shown, so that two equally busy ones do not take turns.
    chosen: usize,
}

impl Meter {
    fn new() -> Self {
        let failed = |what: &str, e: anyhow::Error| log::warn!("{what}: {e:#}");
        Self {
            counters: Counters::new().inspect_err(|_| log::warn!("no performance counters")).ok(),
            cards: cards().map_err(|e| failed("graphics cards", e)).unwrap_or_default(),
            chosen: 0,
        }
    }

    fn read(&mut self) -> Reading {
        let mut r = Reading::default();
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
            r.memory = (m.ullTotalPhys - m.ullAvailPhys, m.ullTotalPhys);
        }
        let Some(c) = &self.counters else { return r };
        unsafe { PdhCollectQueryData(c.query) };
        r.cpu = most(&all(c.cpu)) as f32;
        (r.down, r.up) = (most(&all(c.down)), most(&all(c.up)));
        let loads = loads(&all(c.gpu));
        let load = |c: &Card| loads.get(&c.name).copied().unwrap_or(0.0) as f32;
        self.chosen = choose(&self.cards.iter().map(load).collect::<Vec<_>>(), self.chosen);
        if let Some(card) = self.cards.get_mut(self.chosen) {
            r.gpu = c.gpu.map(|_| load(card));
            r.card.clone_from(&card.title);
            r.heat = card.heat();
            let used = all(c.video).iter().filter(|(n, _)| n.to_lowercase().starts_with(&card.name)).map(|v| v.1).sum::<f64>();
            // The part of a graphics chip in the processor says nothing: it
            // uses the memory of the PC.
            r.video = (card.memory >= 1 << 30 && used > 0.0).then_some((used as u64, card.memory));
        }
        r
    }
}

/// The busiest one, but only when it is clearly busier than the one before.
fn choose(loads: &[f32], before: usize) -> usize {
    let best = (0..loads.len()).max_by(|a, b| loads[*a].total_cmp(&loads[*b])).unwrap_or(0);
    match loads.get(before) {
        Some(old) if loads[best] < old + 10.0 => before,
        _ => best,
    }
}

struct Counters {
    query: PDH_HQUERY,
    cpu: Option<PDH_HCOUNTER>,
    gpu: Option<PDH_HCOUNTER>,
    video: Option<PDH_HCOUNTER>,
    down: Option<PDH_HCOUNTER>,
    up: Option<PDH_HCOUNTER>,
}

impl Counters {
    fn new() -> Result<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            ensure!(PdhOpenQueryW(None, 0, &mut query) == 0, "no performance counters");
            let add = |path: &str| {
                let mut c = PDH_HCOUNTER::default();
                (PdhAddEnglishCounterW(query, &HSTRING::from(path), 0, &mut c) == 0).then_some(c)
            };
            let all = Self {
                cpu: add(r"\Processor(_Total)\% Processor Time"),
                gpu: add(r"\GPU Engine(*engtype_3D)\Utilization Percentage"),
                video: add(r"\GPU Adapter Memory(*)\Dedicated Usage"),
                down: add(r"\Network Interface(*)\Bytes Received/sec"),
                up: add(r"\Network Interface(*)\Bytes Sent/sec"),
                query,
            };
            PdhCollectQueryData(query);
            Ok(all)
        }
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// Everything a counter found, by name.
fn all(c: Option<PDH_HCOUNTER>) -> Vec<(String, f64)> {
    let Some(c) = c else { return Vec::new() };
    unsafe {
        let (mut size, mut n) = (0, 0);
        PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut n, None);
        if size == 0 {
            return Vec::new();
        }
        // The names are stored behind the items; u64 keeps it all aligned.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut n, Some(items)) != 0 {
            return Vec::new();
        }
        let items = std::slice::from_raw_parts(items, n as usize);
        let good = items.iter().filter(|i| i.FmtValue.CStatus == 0);
        good.map(|i| (i.szName.to_string().unwrap_or_default(), i.FmtValue.Anonymous.doubleValue)).collect()
    }
}

/// The largest. What goes through a VPN or to a virtual machine is counted
/// again at the real network card, so adding up would be too much.
fn most(all: &[(String, f64)]) -> f64 {
    all.iter().map(|a| a.1).fold(0.0, f64::max)
}

/// How busy each card is, from the shares of all programs in each of its
/// engines, named like `pid_1234_luid_0x00000000_0x0000D5C4_phys_0_eng_0_engtype_3D`.
fn loads(all: &[(String, f64)]) -> HashMap<String, f64> {
    let mut engines: HashMap<&str, f64> = HashMap::new();
    for (name, v) in all {
        if let Some(at) = name.find("luid_") {
            *engines.entry(&name[at..]).or_default() += v;
        }
    }
    let mut cards = HashMap::new();
    for (engine, v) in engines {
        let card = engine.split("_phys").next().unwrap_or(engine).to_lowercase();
        let most = cards.entry(card).or_insert(0.0);
        *most = f64::max(*most, v.min(100.0));
    }
    cards
}

struct Card {
    /// The way the counters call it.
    name: String,
    title: String,
    memory: u64,
    adapter: u32,
    nvidia: bool,
    /// Asked when Windows does not know how warm it is.
    nvml: Option<Nvml>,
}

fn cards() -> Result<Vec<Card>> {
    let mut all = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let Ok(d) = factory.EnumAdapters1(i).and_then(|a| a.GetDesc1()) else { break };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let LUID { LowPart: low, HighPart: high } = d.AdapterLuid;
            let end = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
            let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: d.AdapterLuid, ..Default::default() };
            let _ = D3DKMTOpenAdapterFromLuid(&mut open);
            let card = Card {
                name: format!("luid_0x{high:08x}_0x{low:08x}"),
                title: String::from_utf16_lossy(&d.Description[..end]),
                memory: d.DedicatedVideoMemory as u64,
                adapter: open.hAdapter,
                nvidia: d.VendorId == 0x10de,
                nvml: None,
            };
            // Screens that are only software, as for streaming, show up as
            // the same card again, in no slot.
            let at: Option<D3DKMT_ADAPTERADDRESS> = card.ask(KMTQAITYPE_ADAPTERADDRESS);
            if at.is_none_or(|a| a.BusNumber != u32::MAX) {
                all.push(card);
            }
        }
    }
    Ok(all)
}

impl Card {
    fn ask<T: Default>(&self, what: KMTQUERYADAPTERINFOTYPE) -> Option<T> {
        let mut out = T::default();
        let mut q = D3DKMT_QUERYADAPTERINFO {
            hAdapter: self.adapter,
            Type: what,
            pPrivateDriverData: &mut out as *mut T as *mut c_void,
            PrivateDriverDataSize: size_of::<T>() as u32,
        };
        (self.adapter != 0 && unsafe { D3DKMTQueryAdapterInfo(&mut q) }.is_ok()).then_some(out)
    }

    fn heat(&mut self) -> Option<f32> {
        let real = |c: &f32| (5.0..130.0).contains(c);
        let tenths = self.ask::<D3DKMT_ADAPTER_PERFDATA>(KMTQAITYPE_ADAPTERPERFDATA).map(|p| p.Temperature as f32 / 10.0);
        if let Some(c) = tenths.filter(real) {
            return Some(c);
        }
        if std::mem::take(&mut self.nvidia) {
            let at: Option<D3DKMT_ADAPTERADDRESS> = self.ask(KMTQAITYPE_ADAPTERADDRESS);
            self.nvml = at.and_then(|a| Nvml::new(a.BusNumber, a.DeviceNumber).inspect_err(|e| log::debug!("nvml: {e:#}")).ok());
        }
        self.nvml.as_ref()?.heat().filter(real)
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        if self.adapter != 0 {
            let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.adapter }) };
        }
    }
}

/// NVIDIA's own library, which comes with the driver.
struct Nvml {
    library: HMODULE,
    device: *mut c_void,
}

impl Nvml {
    fn new(bus: u32, slot: u32) -> Result<Self> {
        unsafe {
            // Only the one of the driver, never one that lies around elsewhere.
            let library = LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let mut it = Self { library, device: std::ptr::null_mut() };
            let init: extern "C" fn() -> i32 = std::mem::transmute(it.function(s!("nvmlInit_v2"))?);
            let find: extern "C" fn(*const c_char, *mut *mut c_void) -> i32 =
                std::mem::transmute(it.function(s!("nvmlDeviceGetHandleByPciBusId_v2"))?);
            ensure!(init() == 0, "it does not start");
            let at = CString::new(format!("0000:{bus:02x}:{slot:02x}.0"))?;
            ensure!(find(at.as_ptr(), &mut it.device) == 0, "no card at {at:?}");
            Ok(it)
        }
    }

    fn function(&self, name: PCSTR) -> Result<unsafe extern "system" fn() -> isize> {
        unsafe { GetProcAddress(self.library, name) }.context("a function is missing")
    }

    fn heat(&self) -> Option<f32> {
        let mut c = 0u32;
        let get: extern "C" fn(*mut c_void, i32, *mut u32) -> i32 =
            unsafe { std::mem::transmute(self.function(s!("nvmlDeviceGetTemperature")).ok()?) };
        (get(self.device, 0, &mut c) == 0).then_some(c as f32)
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            if let Ok(f) = self.function(s!("nvmlShutdown")) {
                let shutdown: extern "C" fn() -> i32 = std::mem::transmute(f);
                shutdown();
            }
            let _ = windows::Win32::Foundation::FreeLibrary(self.library);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(all: &[(&str, f64)]) -> Vec<(String, f64)> {
        all.iter().map(|(n, v)| (n.to_string(), *v)).collect()
    }

    #[test]
    fn two_cards_are_not_added_up() {
        let l = loads(&named(&[
            ("pid_1_luid_0x00000000_0x0000D5C4_phys_0_eng_0_engtype_3D", 40.0),
            ("pid_2_luid_0x00000000_0x0000D5C4_phys_0_eng_0_engtype_3D", 20.0),
            ("pid_2_luid_0x00000000_0x0000D5C4_phys_0_eng_5_engtype_3D", 30.0),
            ("pid_2_luid_0x00000000_0x0000AAAA_phys_0_eng_0_engtype_3D", 55.0),
            ("nonsense", 99.0),
        ]));
        assert_eq!((l.len(), l["luid_0x00000000_0x0000d5c4"], l["luid_0x00000000_0x0000aaaa"]), (2, 60.0, 55.0));
        assert_eq!(most(&named(&[("a", 3.0), ("b", 7.0)])), 7.0);
    }

    #[test]
    fn stays_with_a_card_until_another_is_clearly_busier() {
        assert_eq!(choose(&[20.0, 25.0], 0), 0);
        assert_eq!(choose(&[20.0, 31.0], 0), 1);
        assert_eq!((choose(&[20.0], 7), choose(&[], 0)), (0, 0));
    }

    #[test]
    fn numbers_stay_short() {
        assert_eq!((speed(0.0), speed(340_400.0), speed(999_600.0)), ("0 KB/s".into(), "340 KB/s".into(), "1.0 MB/s".into()));
        assert_eq!((speed(24_300_000.0), speed(1.21e9), room(3 << 29)), ("24 MB/s".into(), "1.2 GB/s".into(), "1.5 GB".into()));
        assert_eq!(cells(Some(&Reading { cpu: 7.6, ..Default::default() }))[0], ("CPU", "8%".into()));
    }

    /// To compare with `nvidia-smi` and the task manager.
    #[test]
    #[ignore]
    fn what_it_reads() {
        let began = Instant::now();
        let mut m = Meter::new();
        println!("starting took {:?}", began.elapsed());
        for c in &mut m.cards {
            println!("{} {} {} MB, nvidia {}", c.name, c.title, c.memory >> 20, c.nvidia);
            println!("  {:?}", c.ask::<D3DKMT_ADAPTER_PERFDATA>(KMTQAITYPE_ADAPTERPERFDATA));
            if let Some(a) = c.ask::<D3DKMT_ADAPTERADDRESS>(KMTQAITYPE_ADAPTERADDRESS) {
                println!("  {a:?}, nvml says {:?}", Nvml::new(a.BusNumber, a.DeviceNumber).map(|n| n.heat()));
            }
        }
        for _ in 0..5 {
            std::thread::sleep(Duration::from_secs(1));
            let began = Instant::now();
            let r = m.read();
            let took = began.elapsed();
            let smi = std::process::Command::new("nvidia-smi")
                .args(["--query-gpu=utilization.gpu,temperature.gpu,memory.used,memory.total", "--format=csv,noheader"])
                .output();
            println!("{r:?}\n  in {took:?}, video {:?} MB", r.video.map(|v| (v.0 >> 20, v.1 >> 20)));
            println!("  nvidia-smi: {}", smi.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default());
        }
    }
}
