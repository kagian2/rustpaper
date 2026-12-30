//! How busy the PC is, for wallpapers that show it; see `sensors.rs`.

use std::sync::LazyLock;

use serde::Serialize;
use windows::Win32::System::Registry::*;
use windows_core::{PCWSTR, w};

use crate::sensors;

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

/// The latest numbers. Asking keeps them coming.
pub fn load() -> Option<Load> {
    static CPU: LazyLock<String> =
        LazyLock::new(|| registry(w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"), w!("ProcessorNameString")));
    let r = sensors::now()?;
    Some(Load {
        name_cpu: CPU.clone(),
        name_gpu: r.card,
        name_net_card: "Network".into(),
        cpu: r.cpu as f64,
        gpu: r.gpu.unwrap_or(0.0) as f64,
        down: r.down,
        up: r.up,
        free: (r.memory.1 - r.memory.0) >> 20,
        total_ram: r.memory.1 >> 20,
    })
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
