// crates/locaility-core/src/hardware/hardware_live.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live OS memory probing (issue #60, milestone 0.7.1 pass 1).
//!
//! Cross-platform RAM total/available detection so the pre-load reserve gate
//! checks live capacity on every load, not just at install time:
//! Linux reads `/proc/meminfo`, macOS reads `sysctl hw.memsize` plus `vm_stat`,
//! and Windows calls `GlobalMemoryStatusEx` through a minimal FFI binding.
//! The pure parsers live here so tests run on every OS.

use crate::hardware::{parse_meminfo, run_cmd, GpuInfo, GIB, MIB};

/// Parse `vm_stat` output (macOS): sum the reclaimable page classes
/// (free, inactive, speculative, purgeable) times the page size from the
/// header line `page size of N bytes`. None when the header is missing.
pub fn parse_macos_vm_stat(text: &str) -> Option<u64> {
    let mut page_size: Option<u64> = None;
    let mut pages: u64 = 0;
    for line in text.lines() {
        let line = line.trim();
        if let Some((_, rest)) = line.split_once("page size of ") {
            page_size = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok());
            continue;
        }
        for key in [
            "Pages free",
            "Pages inactive",
            "Pages speculative",
            "Pages purgeable",
        ] {
            if let Some(rest) = line.strip_prefix(key) {
                let n: u64 = rest
                    .trim()
                    .trim_start_matches(':')
                    .trim()
                    .trim_end_matches('.')
                    .trim()
                    .parse()
                    .unwrap_or(0);
                pages = pages.saturating_add(n);
                break;
            }
        }
    }
    let size = page_size?;
    Some(pages.saturating_mul(size))
}

/// Live available RAM in bytes on macOS: `vm_stat` reclaimable pages,
/// clamped to the total when the total is known.
pub fn macos_available_bytes() -> u64 {
    let total: u64 = run_cmd("sysctl", &["-n", "hw.memsize"])
        .trim()
        .parse()
        .unwrap_or(0);
    let avail = parse_macos_vm_stat(&run_cmd("vm_stat", &[])).unwrap_or(0);
    if total > 0 {
        avail.min(total)
    } else {
        avail
    }
}

/// Pure macOS GPU builder with live available memory (issue #60): the
/// Apple Silicon `vram_free_mib` reflects live available unified memory
/// `(avail_bytes * gpu_fraction / MIB)` clamped to `vram_total_mib` when
/// `avail_bytes > 0`, else the full unified pool as before.
pub fn parse_macos_with_avail(
    mem_bytes: &str,
    avail_bytes: u64,
    chip: &str,
    gpu_fraction: f64,
) -> Option<GpuInfo> {
    let mut gpu = crate::hardware::parse_macos(mem_bytes, chip, gpu_fraction)?;
    if avail_bytes > 0 {
        let free_mib = ((avail_bytes as f64) * gpu_fraction / (MIB as f64)) as u64;
        gpu.vram_free_mib = free_mib.min(gpu.vram_total_mib);
    }
    Some(gpu)
}

/// Normalize a (total, available) RAM pair: available never exceeds total.
/// Pure so tests run on every OS.
pub fn normalize_ram_bytes(total: u64, avail: u64) -> (u64, u64) {
    (total, avail.min(total))
}

/// Live RAM probing for one OS name. Returns (total_bytes, available_bytes);
/// (0, 0) when the platform cannot report memory.
pub fn detect_ram_live(os_name: &str) -> (u64, u64) {
    if os_name == "linux" {
        return std::fs::read_to_string("/proc/meminfo")
            .map(|t| parse_meminfo(&t))
            .unwrap_or((0, 0));
    }
    if os_name == "darwin" {
        let total: u64 = run_cmd("sysctl", &["-n", "hw.memsize"])
            .trim()
            .parse()
            .unwrap_or(0);
        let avail = macos_available_bytes();
        return normalize_ram_bytes(total, avail);
    }
    #[cfg(windows)]
    {
        if os_name == "windows" {
            if let Some((total, avail)) = windows_memory_status() {
                return normalize_ram_bytes(total, avail);
            }
        }
    }
    (0, 0)
}

/// Minimal `GlobalMemoryStatusEx` binding (issue #60): returns
/// (ull_total_phys, ull_avail_phys) when the call succeeds.
#[cfg(windows)]
#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
}

#[cfg(windows)]
pub fn windows_memory_status() -> Option<(u64, u64)> {
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some((status.ull_total_phys, status.ull_avail_phys))
}

/// Live (total, available) RAM in GiB (issue #60). `LOCAILITY_HARDWARE_JSON`
/// wins when it is set and readable with a positive `ram_total_bytes`;
/// otherwise the live OS probe runs. None (with an explicit stderr warning)
/// when no total can be determined at all.
pub fn live_ram_gib() -> Option<(f64, f64)> {
    if let Ok(path) = std::env::var("LOCAILITY_HARDWARE_JSON") {
        if !path.trim().is_empty() {
            if let Ok(txt) = std::fs::read_to_string(path.trim()) {
                if let Ok(info) = serde_json::from_str::<crate::hardware::HardwareInfo>(&txt) {
                    if info.ram_total_bytes > 0 {
                        return Some((
                            (info.ram_total_bytes as f64) / (GIB as f64),
                            (info.ram_available_bytes as f64) / (GIB as f64),
                        ));
                    }
                }
            }
        }
    }
    let os = crate::hardware::detect_os_name();
    let (total, avail) = detect_ram_live(&os);
    if total == 0 {
        eprintln!(
            "locaility-gateway: warning: unable to determine live RAM on {os}; pre-load memory checks may pass unchecked"
        );
        return None;
    }
    Some(((total as f64) / (GIB as f64), (avail as f64) / (GIB as f64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_vm_stat_reclaimable_pages() {
        let text = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
Pages free:                              12345.\n\
Pages active:                           999999.\n\
Pages inactive:                         200000.\n\
Pages speculative:                      10000.\n\
Pages throttled:                           0.\n\
Pages wired down:                       500000.\n\
Pages purgeable:                         5000.\n";
        // (12345 + 200000 + 10000 + 5000) * 16384 bytes.
        let expect = 227345_u64.saturating_mul(16384);
        assert_eq!(parse_macos_vm_stat(text), Some(expect));
        assert_eq!(parse_macos_vm_stat("no header here"), None);
    }

    #[test]
    fn macos_gpu_uses_live_available_unified_memory() {
        let total = 64_u64 * GIB;
        let avail = 24_u64 * GIB;
        let gpu = parse_macos_with_avail(&total.to_string(), avail, "Apple M3 Max", 0.75)
            .expect("apple gpu");
        assert_eq!(gpu.vendor, "apple");
        assert_eq!(gpu.unified, Some(true));
        let total_mib = (total as f64 * 0.75 / (MIB as f64)) as u64;
        let free_mib = (avail as f64 * 0.75 / (MIB as f64)) as u64;
        assert_eq!(gpu.vram_total_mib, total_mib);
        assert_eq!(gpu.vram_free_mib, free_mib);
        // Unknown available memory keeps the full pool as free.
        let gpu = parse_macos_with_avail(&total.to_string(), 0, "Apple M3 Max", 0.75).unwrap();
        assert_eq!(gpu.vram_free_mib, gpu.vram_total_mib);
        // Available larger than the pool clamps to total.
        let gpu =
            parse_macos_with_avail(&total.to_string(), u64::MAX, "Apple M3 Max", 0.75).unwrap();
        assert_eq!(gpu.vram_free_mib, gpu.vram_total_mib);
        // Non-Apple chip: no GPU.
        assert!(parse_macos_with_avail(&total.to_string(), avail, "Xeon", 0.75).is_none());
    }

    #[test]
    fn normalize_ram_bytes_clamps_available_to_total() {
        assert_eq!(normalize_ram_bytes(16 * GIB, 8 * GIB), (16 * GIB, 8 * GIB));
        assert_eq!(
            normalize_ram_bytes(16 * GIB, 99 * GIB),
            (16 * GIB, 16 * GIB)
        );
        assert_eq!(normalize_ram_bytes(0, 0), (0, 0));
    }
}
