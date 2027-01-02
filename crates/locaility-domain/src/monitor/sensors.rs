// crates/locaility-domain/src/monitor/sensors.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Linux-first CPU, memory, GPU, process, and OOM sensor reads for `crate::monitor`.

use std::path::Path;

use rusqlite::{params, Connection};

use super::{now_epoch, Proc, Sample};

// ---------------------------------------------------------------------------
// Sensor reads (Linux-first; every read returns None elsewhere)
// ---------------------------------------------------------------------------

/// (total jiffies, idle jiffies) from the aggregate "cpu" line of /proc/stat.
pub fn cpu_snapshot() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    if !line.starts_with("cpu ") {
        return None;
    }
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse().ok())
        .collect();
    if nums.len() < 5 {
        return None;
    }
    // idle + iowait both count as idle time.
    Some((nums.iter().sum(), nums[3] + nums[4]))
}

/// CPU percent busy between two snapshots, clamped to 0..100. None when the
/// snapshots are identical (no measurable delta yet).
pub fn cpu_pct_between(prev: (u64, u64), cur: (u64, u64)) -> Option<f64> {
    let dt = cur.0.saturating_sub(prev.0) as f64;
    if dt <= 0.0 {
        return None;
    }
    let di = cur.1.saturating_sub(prev.1) as f64;
    Some(((1.0 - di / dt) * 100.0).clamp(0.0, 100.0))
}

pub(super) fn meminfo_gib(text: &str, key: &str) -> Option<f64> {
    text.lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<f64>().ok())
        .map(|kb| kb / 1024.0 / 1024.0)
}

/// (ram_total, ram_used, ram_avail, swap_total, swap_used) in GiB from
/// /proc/meminfo. None when /proc/meminfo is unavailable (non-Linux).
pub fn sample_mem() -> Option<(f64, f64, f64, f64, f64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let total = meminfo_gib(&text, "MemTotal:")?;
    let avail = meminfo_gib(&text, "MemAvailable:").unwrap_or(0.0);
    let swap_total = meminfo_gib(&text, "SwapTotal:").unwrap_or(0.0);
    let swap_free = meminfo_gib(&text, "SwapFree:").unwrap_or(0.0);
    Some((
        total,
        total - avail,
        avail,
        swap_total,
        swap_total - swap_free,
    ))
}

/// GPU sensor readings, all optional.
#[derive(Debug, Clone, Default)]
pub struct GpuReadings {
    pub vram_total_gib: Option<f64>,
    pub vram_used_gib: Option<f64>,
    pub util_pct: Option<f64>,
    pub power_w: Option<f64>,
}

fn read_gib_file(path: &Path) -> Option<f64> {
    let s = std::fs::read_to_string(path).ok()?;
    let bytes: f64 = s.trim().parse().ok()?;
    Some(bytes / 1024.0 / 1024.0 / 1024.0)
}

/// AMD sysfs GPU sensors under /sys/class/drm/cardN/device. VRAM is summed
/// across cards; utilization comes from the first card that reports it.
pub fn gpu_sysfs() -> Option<GpuReadings> {
    let entries = std::fs::read_dir("/sys/class/drm").ok()?;
    let mut total = 0.0;
    let mut used = 0.0;
    let mut any = false;
    let mut util = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.len() <= 4 {
            continue;
        }
        if !name[4..].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let dev = entry.path().join("device");
        if let Some(v) = read_gib_file(&dev.join("mem_info_vram_total")) {
            total += v;
            any = true;
        }
        if let Some(v) = read_gib_file(&dev.join("mem_info_vram_used")) {
            used += v;
            any = true;
        }
        if util.is_none() {
            if let Ok(s) = std::fs::read_to_string(dev.join("gpu_busy_percent")) {
                util = s.trim().parse::<f64>().ok();
            }
        }
    }
    if !any {
        return None;
    }
    Some(GpuReadings {
        vram_total_gib: Some(total),
        vram_used_gib: Some(used),
        util_pct: util,
        power_w: None,
    })
}

/// GPU power from amdgpu hwmon sensors (power1_average is in microwatts).
pub fn gpu_power_w() -> Option<f64> {
    let entries = std::fs::read_dir("/sys/class/hwmon").ok()?;
    let mut sum = 0.0;
    let mut any = false;
    for entry in entries.flatten() {
        let dir = entry.path();
        let name = std::fs::read_to_string(dir.join("name")).unwrap_or_default();
        if name.trim() != "amdgpu" {
            continue;
        }
        if let Ok(s) = std::fs::read_to_string(dir.join("power1_average")) {
            if let Ok(uw) = s.trim().parse::<f64>() {
                sum += uw / 1_000_000.0;
                any = true;
            }
        }
    }
    any.then_some(sum)
}

/// NVIDIA fallback via nvidia-smi (query values are MiB, percent, watts).
pub fn gpu_nvidia_smi() -> Option<GpuReadings> {
    let out = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=memory.total,memory.used,utilization.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut acc = GpuReadings::default();
    let mut n = 0;
    for line in text.lines() {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        if f.len() < 4 {
            continue;
        }
        let total: f64 = f[0].parse::<f64>().ok()? / 1024.0;
        let used: f64 = f[1].parse::<f64>().ok()? / 1024.0;
        let util: f64 = f[2].parse::<f64>().ok()?;
        let power: f64 = f[3].parse::<f64>().ok()?;
        acc.vram_total_gib = Some(acc.vram_total_gib.unwrap_or(0.0) + total);
        acc.vram_used_gib = Some(acc.vram_used_gib.unwrap_or(0.0) + used);
        acc.util_pct = Some(acc.util_pct.unwrap_or(0.0) + util);
        acc.power_w = Some(acc.power_w.unwrap_or(0.0) + power);
        n += 1;
    }
    (n > 0).then_some(acc)
}

/// Top processes by resident memory from /proc/<pid>/statm and comm. Linux
/// only; empty elsewhere. Page size is assumed 4 KiB (x86_64 standard); this
/// only feeds a display list, so exactness does not matter.
pub fn read_top_procs(limit: usize) -> Vec<Proc> {
    let limit = limit.max(1);
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut procs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<i64>() else {
            continue;
        };
        let Ok(statm) = std::fs::read_to_string(entry.path().join("statm")) else {
            continue;
        };
        let Some(pages) = statm
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        let comm = comm.trim();
        procs.push(Proc {
            name: if comm.is_empty() {
                format!("pid-{pid}")
            } else {
                comm.to_string()
            },
            pid,
            rss_mib: (pages * 4096) as f64 / 1_048_576.0,
        });
    }
    procs.sort_by(|a, b| b.rss_mib.total_cmp(&a.rss_mib));
    procs.truncate(limit);
    procs
}

/// oom_kill counter from /proc/vmstat, or None when unavailable.
pub fn oom_kill_count() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/vmstat").ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("oom_kill "))
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// Take one sample. `cpu_prev` is the previous CPU snapshot (the first sample
/// has no delta, so cpu_pct is None). Returns the sample plus the current CPU
/// snapshot to feed the next call.
pub fn sample_once(cpu_prev: Option<(u64, u64)>, top_procs: usize) -> (Sample, Option<(u64, u64)>) {
    let ts = now_epoch();
    let cur = cpu_snapshot();
    let cpu_pct = match (cpu_prev, cur) {
        (Some(p), Some(c)) => cpu_pct_between(p, c),
        _ => None,
    };
    let mut s = Sample {
        ts,
        cpu_pct,
        ..Default::default()
    };
    if let Some((total, used, avail, swap_total, swap_used)) = sample_mem() {
        s.ram_total_gib = Some(total);
        s.ram_used_gib = Some(used);
        s.ram_avail_gib = Some(avail);
        s.swap_total_gib = Some(swap_total);
        s.swap_used_gib = Some(swap_used);
    }
    // sysfs first (AMD), nvidia-smi as fallback, hwmon power if still missing.
    let mut gpu = gpu_sysfs().or_else(gpu_nvidia_smi);
    if gpu.as_ref().is_none_or(|g| g.power_w.is_none()) {
        if let Some(w) = gpu_power_w() {
            match &mut gpu {
                Some(g) => g.power_w = Some(w),
                None => {
                    gpu = Some(GpuReadings {
                        power_w: Some(w),
                        ..Default::default()
                    })
                }
            }
        }
    }
    if let Some(g) = gpu {
        s.vram_total_gib = g.vram_total_gib;
        s.vram_used_gib = g.vram_used_gib;
        s.gpu_util_pct = g.util_pct;
        s.gpu_power_w = g.power_w;
    }
    s.top_procs = read_top_procs(top_procs);
    (s, cur)
}

/// Insert one sample. `resolution_s` is the configured sample interval, so
/// downsampled 60 s buckets are told apart from raw rows.
pub fn insert_sample(conn: &Connection, s: &Sample, resolution_s: i64) -> Result<(), String> {
    let procs_json = serde_json::to_string(&s.top_procs).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT OR REPLACE INTO monitor_samples (ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            s.ts,
            resolution_s,
            s.cpu_pct,
            s.ram_total_gib,
            s.ram_used_gib,
            s.ram_avail_gib,
            s.swap_total_gib,
            s.swap_used_gib,
            s.vram_total_gib,
            s.vram_used_gib,
            s.gpu_util_pct,
            s.gpu_power_w,
            procs_json,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
