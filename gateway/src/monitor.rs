// gateway/src/monitor.rs
//! Local usage monitor and crash forensics (issue #23).
//!
//! A background sampler writes one monitor_samples row per interval (default
//! 5 s): CPU from /proc/stat deltas, RAM and swap from /proc/meminfo, VRAM,
//! GPU utilization and power from /sys/class/drm and /sys/class/hwmon (with
//! an optional nvidia-smi fallback), plus the top processes by resident
//! memory. Crash forensics watch the /proc/vmstat oom_kill counter and scan
//! kernel logs (journalctl, then dmesg) for OOM, segfault, and core-dump
//! lines, recording them in monitor_events.
//!
//! Retention: raw samples older than raw_retention_hours are averaged into
//! 60-second buckets (keeping the peak-RAM top_procs_json); everything older
//! than retention_days is deleted.
//!
//! Every sensor read is best-effort: a missing sensor is NULL, never an
//! error, and non-Linux platforms simply record NULLs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::state::AppState;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Monitor settings from the optional "monitor" object in config.json.
/// All keys are optional; the defaults are the issue #23 values.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorConfig {
    pub enabled: bool,
    pub interval_s: u64,
    pub raw_retention_hours: i64,
    pub retention_days: i64,
    pub top_procs: usize,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_s: 5,
            raw_retention_hours: 24,
            retention_days: 7,
            top_procs: 8,
        }
    }
}

impl MonitorConfig {
    fn summary(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "interval_s": self.interval_s,
            "raw_retention_hours": self.raw_retention_hours,
            "retention_days": self.retention_days,
            "top_procs": self.top_procs,
        })
    }
}

/// Read the "monitor" object from a config.json path. Missing file, bad JSON,
/// or missing keys all fall back to the defaults.
pub fn load_config(config_path: &Path) -> MonitorConfig {
    let mut cfg = MonitorConfig::default();
    let Ok(raw) = std::fs::read_to_string(config_path) else {
        return cfg;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return cfg;
    };
    let Some(m) = v.get("monitor").and_then(Value::as_object) else {
        return cfg;
    };
    if let Some(b) = m.get("enabled").and_then(Value::as_bool) {
        cfg.enabled = b;
    }
    if let Some(n) = m.get("interval_s").and_then(Value::as_u64) {
        cfg.interval_s = n.max(1);
    }
    if let Some(n) = m.get("raw_retention_hours").and_then(Value::as_i64) {
        cfg.raw_retention_hours = n.max(1);
    }
    if let Some(n) = m.get("retention_days").and_then(Value::as_i64) {
        cfg.retention_days = n.max(1);
    }
    if let Some(n) = m.get("top_procs").and_then(Value::as_u64) {
        cfg.top_procs = (n as usize).max(1);
    }
    cfg
}

/// Monitor config from the standard state directory (LOCAILITY_STATE-aware).
pub fn load_config_state(state_dir: &Path) -> MonitorConfig {
    load_config(&state_dir.join("config.json"))
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS monitor_samples (
  ts INTEGER PRIMARY KEY,
  resolution_s INTEGER NOT NULL DEFAULT 5,
  cpu_pct REAL,
  ram_total_gib REAL,
  ram_used_gib REAL,
  ram_avail_gib REAL,
  swap_total_gib REAL,
  swap_used_gib REAL,
  vram_total_gib REAL,
  vram_used_gib REAL,
  gpu_util_pct REAL,
  gpu_power_w REAL,
  top_procs_json TEXT
);
CREATE TABLE IF NOT EXISTS monitor_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  kind TEXT NOT NULL,
  process TEXT,
  pid INTEGER,
  source TEXT NOT NULL,
  summary TEXT NOT NULL,
  UNIQUE(ts, kind, summary)
);
CREATE INDEX IF NOT EXISTS idx_monitor_events_ts ON monitor_events (ts);
";

/// Apply the additive monitor migration. Safe to run on every start.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA)
        .map_err(|e| format!("monitor migration failed: {e}"))
}

// ---------------------------------------------------------------------------
// Sample types
// ---------------------------------------------------------------------------

/// One process entry in a sample's top_procs_json.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Proc {
    pub name: String,
    pub pid: i64,
    pub rss_mib: f64,
}

/// One monitor sample. Every sensor is optional; a missing sensor stays None
/// and is stored as SQL NULL.
#[derive(Debug, Clone, Default)]
pub struct Sample {
    pub ts: i64,
    pub cpu_pct: Option<f64>,
    // The resolution is a property of the insert, not the sample: raw rows
    // carry the configured interval, downsampled rows carry 60.
    pub ram_total_gib: Option<f64>,
    pub ram_used_gib: Option<f64>,
    pub ram_avail_gib: Option<f64>,
    pub swap_total_gib: Option<f64>,
    pub swap_used_gib: Option<f64>,
    pub vram_total_gib: Option<f64>,
    pub vram_used_gib: Option<f64>,
    pub gpu_util_pct: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub top_procs: Vec<Proc>,
}

pub fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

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

fn meminfo_gib(text: &str, key: &str) -> Option<f64> {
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

// ---------------------------------------------------------------------------
// Crash and OOM capture
// ---------------------------------------------------------------------------

/// One parsed crash/OOM event from a kernel log line.
#[derive(Debug, Clone)]
pub struct CrashEvent {
    pub ts: i64,
    pub kind: String,
    pub process: Option<String>,
    pub pid: Option<i64>,
    pub source: String,
    pub summary: String,
}

fn iso_prefix_epoch(line: &str) -> Option<i64> {
    if line.len() < 19 {
        return None;
    }
    let year: i64 = line.get(0..4)?.parse().ok()?;
    let month: u32 = line.get(5..7)?.parse().ok()?;
    let day: u32 = line.get(8..10)?.parse().ok()?;
    let sep = line.as_bytes().get(10)?;
    if *sep != b'T' && *sep != b't' && *sep != b' ' {
        return None;
    }
    let hour: i64 = line.get(11..13)?.parse().ok()?;
    let minute: i64 = line.get(14..16)?.parse().ok()?;
    let second: i64 = line.get(17..19)?.parse().ok()?;
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Days since the Unix epoch (Howard Hinnant's algorithm, same as clock.rs).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m as i64 - 3 } else { m as i64 + 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Pull "(name, pid)" out of a kernel log line. Handles the two shapes the
/// kernel emits: "Killed process 1234 (name)" and "name[1234]: ...".
fn extract_process(line: &str) -> (Option<String>, Option<i64>) {
    if let Some(idx) = line.to_lowercase().find("killed process ") {
        let rest = &line[idx + "killed process ".len()..];
        let pid_s: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pid) = pid_s.parse::<i64>() {
            let name = rest.find('(').and_then(|o| {
                let c = o + 1;
                rest[c..].find(')').map(|e| rest[c..c + e].to_string())
            });
            return (name, Some(pid));
        }
    }
    if let Some(rb) = line.find("]:") {
        if let Some(lb) = line[..rb].rfind('[') {
            let pid_s = &line[lb + 1..rb];
            if !pid_s.is_empty() && pid_s.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(pid) = pid_s.parse::<i64>() {
                    let head = line[..lb].trim_end();
                    let name = head
                        .rsplit_once(|c: char| c.is_whitespace())
                        .map_or(head, |(_, t)| t);
                    if !name.is_empty() {
                        return (Some(name.to_string()), Some(pid));
                    }
                }
            }
        }
    }
    (None, None)
}

/// Pure parser over kernel-log text: OOM ("Out of memory", "oom-kill",
/// "Killed process"), crashes ("segfault at", "core dumped", "traps:").
/// Deterministic and platform-independent, so tests can feed it fixtures.
/// Lines with a leading "YYYY-MM-DDTHH:MM:SS" (journalctl short-iso) get that
/// timestamp; everything else gets `fallback_ts`.
pub fn parse_crash_lines(text: &str, source: &str, fallback_ts: i64) -> Vec<CrashEvent> {
    let mut out = Vec::new();
    for line in text.lines() {
        let lower = line.to_lowercase();
        let kind = if lower.contains("out of memory")
            || lower.contains("oom-kill")
            || lower.contains("killed process")
        {
            "oom"
        } else if lower.contains("segfault at")
            || lower.contains("core dumped")
            || lower.contains("general protection")
        {
            "crash"
        } else if lower.contains("traps:") {
            // Breakpoint traps (int3, often from Chromium and similar apps)
            // are routine and not crashes. Other traps, such as invalid
            // opcode or divide error, are recorded as crashes.
            if lower.contains("trap int3") || lower.contains("trap bp") {
                continue;
            }
            "crash"
        } else {
            continue;
        };
        let ts = iso_prefix_epoch(line).unwrap_or(fallback_ts);
        let (process, pid) = extract_process(line);
        let trimmed = line.trim();
        let summary: String = trimmed.chars().take(300).collect();
        out.push(CrashEvent {
            ts,
            kind: kind.to_string(),
            process,
            pid,
            source: source.to_string(),
            summary,
        });
    }
    out
}

/// Scan kernel logs without root: journalctl's kernel ring first (ISO
/// timestamps), dmesg as fallback when journalctl is missing or fails.
pub fn scan_crash_sources(now_ts: i64) -> Vec<CrashEvent> {
    if let Ok(out) = std::process::Command::new("journalctl")
        .args(["-k", "--no-pager", "-n", "400", "-o", "short-iso"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_crash_lines(&text, "journal", now_ts);
        }
    }
    if let Ok(out) = std::process::Command::new("dmesg").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_crash_lines(&text, "dmesg", now_ts);
        }
    }
    Vec::new()
}

/// Insert events, ignoring duplicates (UNIQUE(ts, kind, summary)).
pub fn insert_events(conn: &Connection, events: &[CrashEvent]) -> Result<usize, String> {
    let mut n = 0;
    for e in events {
        n += conn
            .execute(
                "INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary) VALUES (?,?,?,?,?,?)",
                params![e.ts, e.kind, e.process, e.pid, e.source, e.summary],
            )
            .map_err(|err| err.to_string())?;
    }
    Ok(n)
}

/// Record an oom_kill counter increase, tagging the top memory process.
pub fn record_oom_delta(
    conn: &Connection,
    now_ts: i64,
    delta: u64,
    top: Option<&Proc>,
) -> Result<(), String> {
    let summary = format!("oom_kill counter increased by {delta}");
    conn.execute(
        "INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary) VALUES (?,?,?,?,?,?)",
        params![
            now_ts,
            "oom",
            top.map(|p| p.name.clone()),
            top.map(|p| p.pid),
            "proc",
            summary,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Retention: prune and downsample
// ---------------------------------------------------------------------------

struct Bucket {
    sums: [f64; 10],
    counts: [u64; 10],
    peak_ram: Option<f64>,
    peak_procs: Option<String>,
}

impl Bucket {
    fn new() -> Self {
        Self {
            sums: [0.0; 10],
            counts: [0; 10],
            peak_ram: None,
            peak_procs: None,
        }
    }
}

/// Metric columns in table order (cpu, ram_total, ram_used, ram_avail,
/// swap_total, swap_used, vram_total, vram_used, gpu_util, gpu_power).
const METRICS: [&str; 10] = [
    "cpu_pct",
    "ram_total_gib",
    "ram_used_gib",
    "ram_avail_gib",
    "swap_total_gib",
    "swap_used_gib",
    "vram_total_gib",
    "vram_used_gib",
    "gpu_util_pct",
    "gpu_power_w",
];

/// Prune and downsample in one pass:
/// 1. delete samples and events older than retention_days;
/// 2. average raw samples (resolution_s < 60) older than raw_retention_hours
///    into 60-second buckets, keeping the peak-RAM top_procs_json;
/// 3. delete the raw rows that were folded into buckets.
pub fn prune_and_downsample(
    conn: &Connection,
    now_ts: i64,
    raw_retention_hours: i64,
    retention_days: i64,
) -> Result<(), String> {
    let hard_cut = now_ts - retention_days.max(1) * 86_400;
    let raw_cut = now_ts - raw_retention_hours.max(1) * 3600;

    // Scope the statement so its borrow of conn ends before the inserts.
    let buckets: BTreeMap<i64, Bucket> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT ts, {}, top_procs_json FROM monitor_samples WHERE ts < ?1 AND resolution_s < 60 ORDER BY ts",
                METRICS.join(", ")
            ))
            .map_err(|e| e.to_string())?;
        let mut buckets: BTreeMap<i64, Bucket> = BTreeMap::new();
        let rows = stmt
            .query_map(params![raw_cut], |r| {
                let ts: i64 = r.get(0)?;
                let mut vals: Vec<Option<f64>> = Vec::with_capacity(METRICS.len());
                for i in 0..METRICS.len() {
                    vals.push(r.get(i + 1)?);
                }
                let procs: Option<String> = r.get(METRICS.len() + 1)?;
                Ok((ts, vals, procs))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (ts, vals, procs) = row.map_err(|e| e.to_string())?;
            let b = buckets.entry(ts / 60 * 60).or_insert_with(Bucket::new);
            for (i, v) in vals.iter().enumerate() {
                if let Some(v) = v {
                    b.sums[i] += v;
                    b.counts[i] += 1;
                }
            }
            let ram = vals[2];
            if ram.is_some_and(|v| b.peak_ram.is_none_or(|p| v > p)) {
                b.peak_ram = ram;
                b.peak_procs = procs;
            }
        }
        buckets
    };

    for (bucket_ts, b) in &buckets {
        let avg = |i: usize| {
            if b.counts[i] > 0 {
                Some(b.sums[i] / b.counts[i] as f64)
            } else {
                None
            }
        };
        conn.execute(
            "INSERT OR REPLACE INTO monitor_samples (ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json) VALUES (?,60,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                bucket_ts,
                avg(0),
                avg(1),
                avg(2),
                avg(3),
                avg(4),
                avg(5),
                avg(6),
                avg(7),
                avg(8),
                avg(9),
                b.peak_procs.clone(),
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    conn.execute(
        "DELETE FROM monitor_samples WHERE ts < ?1 AND resolution_s < 60",
        params![raw_cut],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM monitor_samples WHERE ts < ?1",
        params![hard_cut],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM monitor_events WHERE ts < ?1",
        params![hard_cut],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Time specs and queries
// ---------------------------------------------------------------------------

/// Parse a time spec into epoch seconds:
/// - "now": the current time;
/// - "latest": the latest crash/OOM event time (caller passes now when there
///   are no events, which is the fallback);
/// - relative offsets: "-10m", "-2h", "-30s", "5m" (all mean "ago");
/// - unix epoch seconds;
/// - ISO 8601: "YYYY-MM-DDTHH:MM:SS" or "YYYY-MM-DD HH:MM:SS" (UTC).
pub fn parse_time_spec(spec: &str, now_ts: i64, latest_event_ts: i64) -> Result<i64, String> {
    let s = spec.trim();
    if s.is_empty() {
        return Err("empty time spec".to_string());
    }
    if s == "now" {
        return Ok(now_ts);
    }
    if s == "latest" {
        return Ok(latest_event_ts);
    }
    // Relative: optional leading "-", digits, unit s/m/h/d.
    let rest = s.strip_prefix('-').unwrap_or(s);
    if rest.len() >= 2 {
        let (num_s, unit) = rest.split_at(rest.len() - 1);
        let mult = match unit {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 86_400,
            _ => 0,
        };
        if mult > 0 {
            if let Ok(n) = num_s.parse::<i64>() {
                return Ok(now_ts - n * mult);
            }
        }
    }
    if let Ok(epoch) = s.parse::<i64>() {
        return Ok(epoch);
    }
    if let Some(epoch) = iso_prefix_epoch(s) {
        return Ok(epoch);
    }
    Err(format!(
        "bad time spec '{spec}' (use now, latest, -10m, 5m, 1700000000, or 2026-12-19T12:00:00)"
    ))
}

fn sample_row_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let procs: Option<String> = r.get(12)?;
    let top_procs: Vec<Value> = procs
        .and_then(|p| serde_json::from_str(&p).ok())
        .unwrap_or_default();
    Ok(json!({
        "ts": r.get::<_, i64>(0)?,
        "resolution_s": r.get::<_, i64>(1)?,
        "cpu_pct": r.get::<_, Option<f64>>(2)?,
        "ram_total_gib": r.get::<_, Option<f64>>(3)?,
        "ram_used_gib": r.get::<_, Option<f64>>(4)?,
        "ram_avail_gib": r.get::<_, Option<f64>>(5)?,
        "swap_total_gib": r.get::<_, Option<f64>>(6)?,
        "swap_used_gib": r.get::<_, Option<f64>>(7)?,
        "vram_total_gib": r.get::<_, Option<f64>>(8)?,
        "vram_used_gib": r.get::<_, Option<f64>>(9)?,
        "gpu_util_pct": r.get::<_, Option<f64>>(10)?,
        "gpu_power_w": r.get::<_, Option<f64>>(11)?,
        "top_procs": top_procs,
    }))
}

const SAMPLE_COLS: &str = "ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json";

/// Samples, events, and peak summary in [target - before, target + after].
pub fn query_around(
    conn: &Connection,
    target_ts: i64,
    before_s: i64,
    after_s: i64,
) -> Result<Value, String> {
    let from = target_ts - before_s.max(0);
    let to = target_ts + after_s.max(0);
    let samples: Vec<Value> = conn
        .prepare(&format!(
            "SELECT {SAMPLE_COLS} FROM monitor_samples WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts"
        ))
        .map_err(|e| e.to_string())?
        .query_map(params![from, to], sample_row_json)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    let events: Vec<Value> = conn
        .prepare(
            "SELECT id, ts, kind, process, pid, source, summary FROM monitor_events WHERE ts >= ?1 AND ts <= ?2 AND NOT (lower(summary) LIKE '%traps:%' AND (lower(summary) LIKE '%trap int3%' OR lower(summary) LIKE '%trap bp%')) ORDER BY ts",
        )
        .map_err(|e| e.to_string())?
        .query_map(params![from, to], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "ts": r.get::<_, i64>(1)?,
                "kind": r.get::<_, String>(2)?,
                "process": r.get::<_, Option<String>>(3)?,
                "pid": r.get::<_, Option<i64>>(4)?,
                "source": r.get::<_, String>(5)?,
                "summary": r.get::<_, String>(6)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    let peak = conn
        .query_row(
            "SELECT MAX(ram_used_gib), MAX(swap_used_gib), MAX(vram_used_gib), MAX(cpu_pct), MAX(gpu_power_w) FROM monitor_samples WHERE ts >= ?1 AND ts <= ?2",
            params![from, to],
            |r| {
                Ok(json!({
                    "max_ram_used_gib": r.get::<_, Option<f64>>(0)?,
                    "max_swap_used_gib": r.get::<_, Option<f64>>(1)?,
                    "max_vram_used_gib": r.get::<_, Option<f64>>(2)?,
                    "max_cpu_pct": r.get::<_, Option<f64>>(3)?,
                    "max_gpu_power_w": r.get::<_, Option<f64>>(4)?,
                }))
            },
        )
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "from": from,
        "to": to,
        "target": target_ts,
        "samples": samples,
        "events": events,
        "peak": peak,
    }))
}

/// The most recent sample overall, or None when no samples exist.
pub fn latest_sample(conn: &Connection) -> Result<Option<Value>, String> {
    let v = conn
        .query_row(
            &format!("SELECT {SAMPLE_COLS} FROM monitor_samples ORDER BY ts DESC LIMIT 1"),
            [],
            sample_row_json,
        )
        .map_err(|e| e.to_string())?;
    Ok(Some(v))
}

/// The most recent events, newest first.
pub fn recent_events(conn: &Connection, limit: usize) -> Result<Vec<Value>, String> {
    let events = conn
        .prepare(
            "SELECT id, ts, kind, process, pid, source, summary FROM monitor_events WHERE NOT (lower(summary) LIKE '%traps:%' AND (lower(summary) LIKE '%trap int3%' OR lower(summary) LIKE '%trap bp%')) ORDER BY ts DESC, id DESC LIMIT ?1",
        )
        .map_err(|e| e.to_string())?
        .query_map(params![limit.max(1) as i64], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "ts": r.get::<_, i64>(1)?,
                "kind": r.get::<_, String>(2)?,
                "process": r.get::<_, Option<String>>(3)?,
                "pid": r.get::<_, Option<i64>>(4)?,
                "source": r.get::<_, String>(5)?,
                "summary": r.get::<_, String>(6)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    Ok(events)
}

/// Latest crash/OOM event time, or None when no events exist.
pub fn latest_event_ts(conn: &Connection) -> Result<Option<i64>, String> {
    let v: Option<i64> = conn
        .query_row("SELECT MAX(ts) FROM monitor_events WHERE NOT (lower(summary) LIKE '%traps:%' AND (lower(summary) LIKE '%trap int3%' OR lower(summary) LIKE '%trap bp%'))", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    Ok(v)
}

/// Full GET /admin/monitor payload.
pub fn build_payload(
    conn: &Connection,
    cfg: &MonitorConfig,
    around: &str,
    before_s: i64,
    after_s: i64,
    events_limit: usize,
    now_ts: i64,
) -> Result<Value, String> {
    let latest_event = latest_event_ts(conn)?.unwrap_or(now_ts);
    let target = parse_time_spec(around, now_ts, latest_event)?;
    let window = query_around(conn, target, before_s, after_s)?;
    Ok(json!({
        "config": cfg.summary(),
        "now": now_ts,
        "latest_sample": latest_sample(conn)?,
        "events": recent_events(conn, events_limit)?,
        "window": window,
    }))
}

// ---------------------------------------------------------------------------
// HTTP endpoint
// ---------------------------------------------------------------------------

/// The config path monitor settings are read from: the startup config when
/// the gateway was given one, otherwise <state-dir>/config.json.
fn gateway_config_path(state: &AppState) -> PathBuf {
    state
        .config_path
        .clone()
        .unwrap_or_else(|| crate::resources::state_dir().join("config.json"))
}

#[derive(Debug, Deserialize)]
pub struct MonitorQuery {
    around: Option<String>,
    before: Option<i64>,
    after: Option<i64>,
    events_limit: Option<usize>,
}

/// GET /admin/monitor: latest sample, recent events, and a forensics window
/// around a selected time (default: the latest crash/OOM event).
pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MonitorQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return crate::error::unauthorized_response();
    }
    let cfg = load_config(&gateway_config_path(&state));
    let around = q.around.unwrap_or_else(|| "latest".to_string());
    let before = q.before.unwrap_or(300);
    let after = q.after.unwrap_or(60);
    let events_limit = q.events_limit.unwrap_or(20);
    let usage = state.usage.conn_handle();
    let payload = tokio::task::spawn_blocking(move || {
        let conn = usage.lock().unwrap_or_else(|e| e.into_inner());
        build_payload(
            &conn,
            &cfg,
            &around,
            before,
            after,
            events_limit,
            now_epoch(),
        )
    })
    .await
    // A JoinError means the blocking task panicked; treat it as a query error.
    .unwrap_or_else(|_| Err("monitor query failed".to_string()));
    match payload {
        Ok(v) => crate::error::json_response(StatusCode::OK, &v),
        Err(e) => crate::error::json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": e, "type": "invalid_request_error"}}),
        ),
    }
}

// ---------------------------------------------------------------------------
// Background sampler
// ---------------------------------------------------------------------------

/// Spawn the background sampler. Samples every `interval_s`, checks crash/OOM
/// sources about every 30 s, and prunes/downsamples about every 600 s. Config
/// is re-read each tick, so "monitor.enabled": false pauses sampling until the
/// file changes again.
pub fn spawn_sampler(state: AppState) {
    let cfg_path = gateway_config_path(&state);
    tokio::spawn(async move {
        let mut cpu_prev: Option<(u64, u64)> = None;
        let mut oom_prev: Option<u64> = None;
        let mut last_crash = 0i64;
        let mut last_prune = 0i64;
        loop {
            let cfg = load_config(&cfg_path);
            if !cfg.enabled {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            let interval = cfg.interval_s.max(1);
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let (sample, cur) = sample_once(cpu_prev.take(), cfg.top_procs);
            cpu_prev = cur;
            let top = sample.top_procs.first().cloned();
            let usage = state.usage.clone();
            let resolution = cfg.interval_s as i64;
            let _ = tokio::task::spawn_blocking(move || {
                let conn = usage.conn_handle();
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let _ = insert_sample(&conn, &sample, resolution);
            })
            .await;

            let now = now_epoch();
            if now - last_crash >= 30 {
                last_crash = now;
                // Read the oom_kill counter here and move the delta into the
                // blocking task (spawn_blocking closures must be 'static).
                let cur_oom = oom_kill_count();
                let oom_delta = match (cur_oom, oom_prev) {
                    (Some(cur), Some(prev)) if cur > prev => Some(cur - prev),
                    _ => None,
                };
                if let Some(cur) = cur_oom {
                    oom_prev = Some(cur);
                }
                let usage = state.usage.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let conn = usage.conn_handle();
                    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                    let events = scan_crash_sources(now);
                    let _ = insert_events(&conn, &events);
                    if let Some(delta) = oom_delta {
                        let _ = record_oom_delta(&conn, now, delta, top.as_ref());
                    }
                })
                .await;
            }
            if now - last_prune >= 600 {
                last_prune = now;
                let usage = state.usage.clone();
                let (raw_hours, days) = (cfg.raw_retention_hours, cfg.retention_days);
                let _ = tokio::task::spawn_blocking(move || {
                    let conn = usage.conn_handle();
                    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = prune_and_downsample(&conn, now, raw_hours, days);
                })
                .await;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// CLI: locaility monitor
// ---------------------------------------------------------------------------

const USAGE_MONITOR: &str = "usage: locaility monitor <command> [options]

Commands:
  around <time> [--before SECS] [--after SECS] [--json]
          samples, events, and peaks around a time
          (time: now, latest, -10m, -2h, 5m, epoch seconds, or ISO 8601)
  events [--limit N] [--json]        recent OOM/crash events, newest first
  status [--json]                    latest sample, latest event, and config
  help | -h | --help                show this help";

/// The first positional argument, skipping flag values for `flags`.
fn first_positional(argv: &[String], flags: &[&str]) -> Option<String> {
    let mut skip_next = false;
    for a in argv {
        if skip_next {
            skip_next = false;
            continue;
        }
        if flags.contains(&a.as_str()) {
            skip_next = true;
            continue;
        }
        // Skip long flags (--json) but keep single-dash time specs like
        // "-10m" as the positional <time>.
        if a.starts_with("--") {
            continue;
        }
        return Some(a.clone());
    }
    None
}

fn arg_value(argv: &[String], key: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == key)
        .and_then(|i| argv.get(i + 1).cloned())
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn fmt_opt(v: &Value, unit: &str) -> String {
    v.as_f64()
        .map(|n| format!("{n:.1}{unit}"))
        .unwrap_or_else(|| "-".to_string())
}

fn print_event_line(e: &Value) {
    let ts = e["ts"].as_i64().unwrap_or(0);
    let kind = e["kind"].as_str().unwrap_or("?");
    let proc = e["process"].as_str().unwrap_or("?");
    let summary = e["summary"].as_str().unwrap_or("");
    println!(
        "  {} [{}] {} {}",
        crate::clock::epoch_to_utc_iso(ts),
        kind,
        proc,
        summary
    );
}

/// `locaility monitor around <time> [--before SECS] [--after SECS] [--json]`
fn cmd_monitor_around(conn: &Connection, argv: &[String], now: i64) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let Some(spec) = first_positional(argv, &["--before", "--after"]) else {
        eprintln!("locaility monitor around: missing <time>\n{USAGE_MONITOR}");
        return 2;
    };
    let before = arg_value(argv, "--before")
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let after = arg_value(argv, "--after")
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let latest = latest_event_ts(conn).ok().flatten().unwrap_or(now);
    let target = match parse_time_spec(&spec, now, latest) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("locaility monitor around: {e}");
            return 2;
        }
    };
    match query_around(conn, target, before, after) {
        Ok(window) => {
            if as_json {
                print_json(&window);
            } else {
                let samples = window["samples"].as_array().map_or(0, Vec::len);
                let events = window["events"].as_array().map_or(0, Vec::len);
                println!(
                    "window: {} .. {} ({} samples, {} events)",
                    crate::clock::epoch_to_utc_iso(window["from"].as_i64().unwrap_or(0)),
                    crate::clock::epoch_to_utc_iso(window["to"].as_i64().unwrap_or(0)),
                    samples,
                    events
                );
                if window["peak"].is_object() {
                    println!(
                        "peaks: ram {} swap {} vram {} cpu {} gpu power {}",
                        fmt_opt(&window["peak"]["max_ram_used_gib"], " GiB"),
                        fmt_opt(&window["peak"]["max_swap_used_gib"], " GiB"),
                        fmt_opt(&window["peak"]["max_vram_used_gib"], " GiB"),
                        fmt_opt(&window["peak"]["max_cpu_pct"], "%"),
                        fmt_opt(&window["peak"]["max_gpu_power_w"], " W"),
                    );
                }
                for e in window["events"].as_array().into_iter().flatten() {
                    print_event_line(e);
                }
            }
            0
        }
        Err(e) => {
            eprintln!("locaility monitor around: {e}");
            2
        }
    }
}

/// `locaility monitor events [--limit N] [--json]`
fn cmd_monitor_events(conn: &Connection, argv: &[String]) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let limit = arg_value(argv, "--limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    match recent_events(conn, limit) {
        Ok(events) => {
            if as_json {
                print_json(&json!({"events": events}));
            } else if events.is_empty() {
                println!("no events recorded");
            } else {
                for e in &events {
                    print_event_line(e);
                }
            }
            0
        }
        Err(e) => {
            eprintln!("locaility monitor events: {e}");
            2
        }
    }
}

/// `locaility monitor status [--json]`
fn cmd_monitor_status(conn: &Connection, cfg: &MonitorConfig, argv: &[String], now: i64) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let latest = latest_sample(conn).ok().flatten();
    let latest_event = latest_event_ts(conn).ok().flatten();
    let events = recent_events(conn, 5).unwrap_or_default();
    if as_json {
        print_json(&json!({
            "now": now,
            "config": cfg.summary(),
            "latest_sample": latest,
            "latest_event_ts": latest_event,
            "recent_events": events,
        }));
        return 0;
    }
    match &latest {
        Some(s) => {
            println!(
                "latest sample: {} ({}s resolution)",
                crate::clock::epoch_to_utc_iso(s["ts"].as_i64().unwrap_or(0)),
                s["resolution_s"].as_i64().unwrap_or(0)
            );
            println!(
                "  cpu {}   ram {}/{}   swap {}",
                fmt_opt(&s["cpu_pct"], "%"),
                fmt_opt(&s["ram_used_gib"], " GiB"),
                fmt_opt(&s["ram_total_gib"], " GiB"),
                fmt_opt(&s["swap_used_gib"], " GiB"),
            );
            println!(
                "  vram {}/{}   gpu util {}   gpu power {}",
                fmt_opt(&s["vram_used_gib"], " GiB"),
                fmt_opt(&s["vram_total_gib"], " GiB"),
                fmt_opt(&s["gpu_util_pct"], "%"),
                fmt_opt(&s["gpu_power_w"], " W"),
            );
            for p in s["top_procs"].as_array().into_iter().flatten().take(5) {
                println!(
                    "    {:<20} {:>6}  {:.0}",
                    p["name"].as_str().unwrap_or("?"),
                    p["pid"].as_i64().unwrap_or(0),
                    p["rss_mib"].as_f64().unwrap_or(0.0),
                );
            }
        }
        None => println!("no samples recorded yet"),
    }
    match latest_event {
        Some(ts) => println!("latest event: {}", crate::clock::epoch_to_utc_iso(ts)),
        None => println!("latest event: none"),
    }
    for e in &events {
        print_event_line(e);
    }
    0
}

pub fn cmd_monitor(argv: &[String], state_dir: &Path) -> i32 {
    let Some(sub) = argv.first().map(String::as_str) else {
        println!("{USAGE_MONITOR}");
        return 0;
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{USAGE_MONITOR}");
        return 0;
    }
    let db = match crate::usage::UsageDb::new(state_dir) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let conn = db.conn.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = load_config_state(state_dir);
    let now = now_epoch();
    match sub {
        "around" => cmd_monitor_around(&conn, &argv[1..], now),
        "events" => cmd_monitor_events(&conn, &argv[1..]),
        "status" => cmd_monitor_status(&conn, &cfg, &argv[1..], now),
        other => {
            eprintln!("locaility monitor: unknown command '{other}'\n{USAGE_MONITOR}");
            2
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::unique_temp_dir;

    fn mem_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        migrate(&conn).unwrap();
        conn
    }

    fn sample_at(ts: i64, ram_used: Option<f64>, procs: Option<&str>) -> Sample {
        Sample {
            ts,
            cpu_pct: Some(10.0),
            ram_total_gib: Some(16.0),
            ram_used_gib: ram_used,
            ram_avail_gib: Some(8.0),
            swap_total_gib: Some(0.0),
            swap_used_gib: Some(0.0),
            vram_total_gib: None,
            vram_used_gib: None,
            gpu_util_pct: None,
            gpu_power_w: None,
            top_procs: procs
                .map(|p| serde_json::from_str(p).unwrap_or_default())
                .unwrap_or_default(),
        }
    }

    #[test]
    fn migration_creates_tables_and_is_idempotent() {
        let conn = mem_db();
        migrate(&conn).unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('monitor_samples', 'monitor_events')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 2);
        // Existing usage data survives the additive migration.
        let u: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(u, 0);
    }

    #[test]
    fn insert_sample_round_trips_procs_and_nulls() {
        let conn = mem_db();
        let s = sample_at(
            1000,
            Some(4.5),
            Some(r#"[{"name":"llama-server","pid":42,"rss_mib":1024.0}]"#),
        );
        insert_sample(&conn, &s, 5).unwrap();
        let latest = latest_sample(&conn).unwrap().expect("sample");
        assert_eq!(latest["ts"], 1000);
        assert_eq!(latest["resolution_s"], 5);
        assert_eq!(latest["cpu_pct"], 10.0);
        assert_eq!(latest["ram_used_gib"], 4.5);
        assert!(latest["vram_used_gib"].is_null());
        let procs = latest["top_procs"].as_array().unwrap();
        assert_eq!(procs.len(), 1);
        assert_eq!(procs[0]["name"], "llama-server");
        assert_eq!(procs[0]["pid"], 42);
    }

    #[test]
    fn insert_sample_replaces_same_ts() {
        let conn = mem_db();
        insert_sample(&conn, &sample_at(500, Some(1.0), None), 5).unwrap();
        insert_sample(&conn, &sample_at(500, Some(2.0), None), 5).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM monitor_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn downsample_averages_raw_rows_into_60s_buckets() {
        let conn = mem_db();
        // Two raw samples in the 60 s bucket starting at 600, and one recent
        // raw sample that must stay raw.
        let s1 = sample_at(605, Some(4.0), None);
        let s2 = sample_at(630, Some(8.0), None);
        let recent = sample_at(9000, Some(2.0), None);
        for s in [&s1, &s2, &recent] {
            insert_sample(&conn, s, 5).unwrap();
        }
        // now = 10000, raw retention 1 h (raw_cut = 6400), keep 1 day.
        prune_and_downsample(&conn, 10_000, 1, 1).unwrap();

        let bucket: (i64, f64, f64) = conn
            .query_row(
                "SELECT ts, cpu_pct, ram_used_gib FROM monitor_samples WHERE resolution_s = 60",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(bucket.0, 600);
        assert!((bucket.1 - 10.0).abs() < 1e-9);
        assert!((bucket.2 - 6.0).abs() < 1e-9);

        // Raw rows older than raw_cut are folded into the bucket and deleted.
        let raw: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM monitor_samples WHERE resolution_s = 5 AND ts < 6400",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw, 0);
        let recent_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM monitor_samples WHERE resolution_s = 5",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(recent_count, 1);
    }

    #[test]
    fn downsample_keeps_peak_ram_procs_json() {
        let conn = mem_db();
        let low = sample_at(
            610,
            Some(1.0),
            Some(r#"[{"name":"small","pid":1,"rss_mib":10.0}]"#),
        );
        let high = sample_at(
            620,
            Some(9.0),
            Some(r#"[{"name":"hog","pid":2,"rss_mib":900.0}]"#),
        );
        insert_sample(&conn, &low, 5).unwrap();
        insert_sample(&conn, &high, 5).unwrap();
        prune_and_downsample(&conn, 10_000, 1, 1).unwrap();
        let procs: String = conn
            .query_row(
                "SELECT top_procs_json FROM monitor_samples WHERE resolution_s = 60",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(procs.contains("hog"), "peak-RAM procs must win: {procs}");
    }

    #[test]
    fn prune_removes_old_samples_and_events() {
        let conn = mem_db();
        insert_sample(&conn, &sample_at(100, None, None), 5).unwrap();
        insert_sample(&conn, &sample_at(200_000, None, None), 5).unwrap();
        conn.execute(
            "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (100, 'oom', 'proc', 'old')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (200_000, 'oom', 'proc', 'new')",
            [],
        )
        .unwrap();
        // now = 300_000, keep 1 day: everything here is older than the cut.
        prune_and_downsample(&conn, 300_000, 1, 1).unwrap();
        let samples: i64 = conn
            .query_row("SELECT COUNT(*) FROM monitor_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(samples, 0);
        let events: i64 = conn
            .query_row("SELECT COUNT(*) FROM monitor_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(events, 0);
    }

    #[test]
    fn cpu_pct_between_is_a_simple_delta() {
        assert_eq!(cpu_pct_between((100, 50), (200, 100)), Some(50.0));
        assert_eq!(cpu_pct_between((100, 100), (200, 200)), Some(0.0));
        assert_eq!(cpu_pct_between((50, 50), (50, 50)), None);
    }

    #[test]
    fn meminfo_gib_converts_kib() {
        let text = "MemTotal:       16384000 kB\nMemFree:        1000 kB\n";
        assert!((meminfo_gib(text, "MemTotal:").unwrap() - 16384000.0 / 1048576.0).abs() < 1e-9);
        assert!(meminfo_gib(text, "SwapTotal:").is_none());
    }

    #[test]
    fn sample_once_first_call_has_no_cpu_delta() {
        let (s, _) = sample_once(None, 4);
        assert!(s.cpu_pct.is_none());
        assert!(s.ts > 0);
        // Top-process list respects the limit (empty on non-Linux).
        assert!(s.top_procs.len() <= 4);
    }

    #[test]
    fn crash_lines_classify_and_extract() {
        let text = "\
2026-12-19T12:00:01.123456+00:00 host kernel: Out of memory: Killed process 1234 (bigbin) total-vm:1000kB
2026-12-19T12:00:02.000000+00:00 host kernel: myproc[4321]: segfault at 0 ip 0000 sp 0000 error 4
Dec 19 12:00:03 host kernel: something[9]: traps: bad instruction
random noise line that matches nothing
2026-12-19T12:00:05+00:00 host kernel: python3[55]: core dumped
";
        let events = parse_crash_lines(text, "journal", 999);
        assert_eq!(events.len(), 4);
        let oom = &events[0];
        assert_eq!(oom.kind, "oom");
        assert_eq!(oom.process.as_deref(), Some("bigbin"));
        assert_eq!(oom.pid, Some(1234));
        // ISO prefix parsed, not the fallback.
        assert!(oom.ts != 999);
        let crash = &events[1];
        assert_eq!(crash.kind, "crash");
        assert_eq!(crash.process.as_deref(), Some("myproc"));
        assert_eq!(crash.pid, Some(4321));
        // No ISO prefix on this line: fallback timestamp.
        assert_eq!(events[2].ts, 999);
        assert_eq!(events[2].kind, "crash");
        assert_eq!(events[2].source, "journal");
        // The core-dump line keeps its ISO prefix and its process.
        assert_eq!(events[3].kind, "crash");
        assert!(events[3].ts != 999);
        assert_eq!(events[3].process.as_deref(), Some("python3"));
        assert_eq!(events[3].pid, Some(55));
    }

    #[test]
    fn extract_process_handles_both_kernel_shapes() {
        let (name, pid) = extract_process("kernel: Killed process 77 (zed) total-vm");
        assert_eq!(name.as_deref(), Some("zed"));
        assert_eq!(pid, Some(77));
        let (name, pid) = extract_process("kernel: llama-server[88]: segfault at 0");
        assert_eq!(name.as_deref(), Some("llama-server"));
        assert_eq!(pid, Some(88));
        let (name, pid) = extract_process("nothing here");
        assert!(name.is_none() && pid.is_none());
    }

    #[test]
    fn insert_events_dedupes_on_ts_kind_summary() {
        let conn = mem_db();
        let e = parse_crash_lines("Out of memory: Killed process 1 (x)", "dmesg", 500);
        insert_events(&conn, &e).unwrap();
        insert_events(&conn, &e).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM monitor_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn record_oom_delta_tags_top_process_and_dedupes() {
        let conn = mem_db();
        let top = Proc {
            name: "hog".to_string(),
            pid: 5,
            rss_mib: 1.0,
        };
        record_oom_delta(&conn, 700, 2, Some(&top)).unwrap();
        record_oom_delta(&conn, 700, 2, Some(&top)).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM monitor_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let (kind, proc, source): (String, Option<String>, String) = conn
            .query_row(
                "SELECT kind, process, source FROM monitor_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(kind, "oom");
        assert_eq!(proc.as_deref(), Some("hog"));
        assert_eq!(source, "proc");
    }

    #[test]
    fn parse_time_spec_covers_all_forms() {
        let now = 1_700_000_600;
        assert_eq!(parse_time_spec("now", now, 0).unwrap(), now);
        assert_eq!(parse_time_spec("latest", now, 123).unwrap(), 123);
        assert_eq!(parse_time_spec("-10m", now, 0).unwrap(), now - 600);
        assert_eq!(parse_time_spec("-2h", now, 0).unwrap(), now - 7200);
        assert_eq!(parse_time_spec("-30s", now, 0).unwrap(), now - 30);
        assert_eq!(parse_time_spec("5m", now, 0).unwrap(), now - 300);
        assert_eq!(
            parse_time_spec("1700000000", now, 0).unwrap(),
            1_700_000_000
        );
        // 2023-11-14T22:13:20Z == 1700000000
        assert_eq!(
            parse_time_spec("2023-11-14T22:13:20", now, 0).unwrap(),
            1_700_000_000
        );
        assert_eq!(
            parse_time_spec("2023-11-14 22:13:20", now, 0).unwrap(),
            1_700_000_000
        );
        assert!(parse_time_spec("not-a-time", now, 0).is_err());
        assert!(parse_time_spec("", now, 0).is_err());
    }

    #[test]
    fn query_around_windows_and_peaks() {
        let conn = mem_db();
        // Samples outside, at, and after the target.
        insert_sample(&conn, &sample_at(500, Some(1.0), None), 5).unwrap();
        insert_sample(&conn, &sample_at(900, Some(7.0), None), 5).unwrap();
        insert_sample(&conn, &sample_at(1030, Some(3.0), None), 5).unwrap();
        conn.execute(
            "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (1000, 'oom', 'proc', 'boom')",
            [],
        )
        .unwrap();
        let w = query_around(&conn, 1000, 300, 60).unwrap();
        assert_eq!(w["from"], 700);
        assert_eq!(w["to"], 1060);
        let samples = w["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0]["ts"], 900);
        assert_eq!(samples[1]["ts"], 1030);
        assert_eq!(w["events"].as_array().unwrap().len(), 1);
        assert_eq!(w["peak"]["max_ram_used_gib"], 7.0);
        assert_eq!(w["peak"]["max_cpu_pct"], 10.0);
    }

    #[test]
    fn build_payload_latest_targets_the_newest_event() {
        let conn = mem_db();
        insert_sample(&conn, &sample_at(2000, Some(2.0), None), 5).unwrap();
        conn.execute(
            "INSERT INTO monitor_events (ts, kind, source, summary) VALUES (1900, 'crash', 'journal', 'x')",
            [],
        )
        .unwrap();
        let cfg = MonitorConfig::default();
        let payload = build_payload(&conn, &cfg, "latest", 100, 50, 10, 2100).unwrap();
        assert_eq!(payload["window"]["target"], 1900);
        assert_eq!(payload["latest_sample"]["ts"], 2000);
        assert_eq!(payload["events"].as_array().unwrap().len(), 1);
        assert_eq!(payload["config"]["interval_s"], 5);
        // Bad spec is an error, not a panic.
        assert!(build_payload(&conn, &cfg, "??", 100, 50, 10, 2100).is_err());
    }

    #[test]
    fn config_load_reads_overrides_and_clamps() {
        let dir = unique_temp_dir("locaility-monitor-config");
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"monitor": {"enabled": false, "interval_s": 0, "raw_retention_hours": 48, "retention_days": 14, "top_procs": 3}}"#,
        )
        .unwrap();
        let cfg = load_config(&path);
        assert!(!cfg.enabled);
        assert_eq!(cfg.interval_s, 1, "interval_s clamps to a minimum of 1");
        assert_eq!(cfg.raw_retention_hours, 48);
        assert_eq!(cfg.retention_days, 14);
        assert_eq!(cfg.top_procs, 3);
        // Missing file and missing keys fall back to defaults.
        assert_eq!(
            load_config(&dir.join("nope.json")),
            MonitorConfig::default()
        );
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(load_config(&path), MonitorConfig::default());
    }

    #[test]
    fn read_top_procs_respects_limit() {
        let procs = read_top_procs(3);
        assert!(procs.len() <= 3);
        for w in procs.windows(2) {
            assert!(w[0].rss_mib >= w[1].rss_mib);
        }
    }

    #[test]
    fn breakpoint_traps_are_ignored_but_real_faults_stay_crashes() {
        let text = "\
2026-12-18T22:23:18-05:00 host kernel: traps: chrome[694727] trap int3 ip:0000556c sp:00007fffa error:0 in chrome[c6cac2a]
2026-12-19T12:00:02.000000+00:00 host kernel: traps: app[12] general protection fault ip:1 sp:2 error:0
2026-12-19T12:00:03.000000+00:00 host kernel: traps: bad[13] invalid opcode ip:1 sp:2 error:0
2026-12-19T12:00:04.000000+00:00 host kernel: app[14]: segfault at 0 ip 0 sp 0 error 4
2026-12-19T12:00:05.000000+00:00 host kernel: oom-kill:constraint=CONSTRAINT_NONE
";
        let events = parse_crash_lines(text, "journal", 999);
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|e| !e.summary.contains("int3")));
        assert_eq!(events[0].kind, "crash");
        assert!(events[0].summary.contains("general protection"));
        assert_eq!(events[1].kind, "crash");
        assert_eq!(events[3].kind, "oom");
    }
}
