// crates/locaility-domain/src/monitor/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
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

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};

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

const MONITOR_SAMPLE_COLUMNS: [(&str, &str); 12] = [
    ("resolution_s", "INTEGER NOT NULL DEFAULT 5"),
    ("cpu_pct", "REAL"),
    ("ram_total_gib", "REAL"),
    ("ram_used_gib", "REAL"),
    ("ram_avail_gib", "REAL"),
    ("swap_total_gib", "REAL"),
    ("swap_used_gib", "REAL"),
    ("vram_total_gib", "REAL"),
    ("vram_used_gib", "REAL"),
    ("gpu_util_pct", "REAL"),
    ("gpu_power_w", "REAL"),
    ("top_procs_json", "TEXT"),
];

fn monitor_sample_columns(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(monitor_samples)")
        .map_err(|e| format!("monitor table_info failed: {e}"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| format!("monitor table_info read failed: {e}"))?
        .filter_map(Result::ok)
        .collect();
    Ok(cols)
}

fn upgrade_existing_monitor_samples(conn: &Connection) -> Result<(), String> {
    let cols = monitor_sample_columns(conn)?;
    if cols.is_empty() {
        return Ok(());
    }
    if cols.iter().any(|c| c == "sample_json") {
        let legacy_rows: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare("SELECT ts, sample_json FROM monitor_samples ORDER BY ts")
                .map_err(|e| format!("read legacy monitor_samples failed: {e}"))?;
            let mapped = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })
                .map_err(|e| format!("scan legacy monitor_samples failed: {e}"))?;
            mapped.filter_map(Result::ok).collect()
        };

        conn.execute_batch("BEGIN IMMEDIATE; DROP TABLE IF EXISTS monitor_samples_v2;")
            .map_err(|e| format!("begin monitor_samples rebuild failed: {e}"))?;
        let rebuild = (|| -> Result<(), String> {
            conn.execute_batch(
                "CREATE TABLE monitor_samples_v2 (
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
                 );",
            )
            .map_err(|e| format!("create monitor_samples_v2 failed: {e}"))?;

            for (ts, raw_json) in legacy_rows {
                let parsed = serde_json::from_str::<Value>(&raw_json).ok();
                let obj = parsed.as_ref().and_then(Value::as_object);
                let res_s = obj
                    .and_then(|o| o.get("resolution_s"))
                    .and_then(Value::as_i64)
                    .filter(|&n| n > 0)
                    .unwrap_or(5);
                let f = |k: &str| obj.and_then(|o| o.get(k)).and_then(Value::as_f64);
                let procs_json = obj.and_then(|o| {
                    o.get("top_procs_json")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            o.get("top_procs")
                                .filter(|v| v.is_array())
                                .and_then(|v| serde_json::to_string(v).ok())
                        })
                });
                conn.execute(
                    "INSERT OR REPLACE INTO monitor_samples_v2 (
                       ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib,
                       swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib,
                       gpu_util_pct, gpu_power_w, top_procs_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    rusqlite::params![
                        ts,
                        res_s,
                        f("cpu_pct"),
                        f("ram_total_gib"),
                        f("ram_used_gib"),
                        f("ram_avail_gib"),
                        f("swap_total_gib"),
                        f("swap_used_gib"),
                        f("vram_total_gib"),
                        f("vram_used_gib"),
                        f("gpu_util_pct"),
                        f("gpu_power_w"),
                        procs_json,
                    ],
                )
                .map_err(|e| format!("backfill monitor_samples_v2 failed: {e}"))?;
            }

            conn.execute_batch(
                "DROP TABLE monitor_samples;
                 ALTER TABLE monitor_samples_v2 RENAME TO monitor_samples;",
            )
            .map_err(|e| format!("swap monitor_samples_v2 failed: {e}"))?;
            Ok(())
        })();

        match rebuild {
            Ok(()) => conn
                .execute_batch("COMMIT;")
                .map_err(|e| format!("commit monitor_samples rebuild failed: {e}"))?,
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                return Err(err);
            }
        }
        return Ok(());
    }

    for (col, ddl) in MONITOR_SAMPLE_COLUMNS {
        if !cols.iter().any(|c| c == col) {
            conn.execute(
                &format!("ALTER TABLE monitor_samples ADD COLUMN {col} {ddl}"),
                [],
            )
            .map_err(|e| format!("monitor_samples add column {col} failed: {e}"))?;
        }
    }
    Ok(())
}

/// Apply the additive monitor migration. Safe to run on every start.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    upgrade_existing_monitor_samples(conn)?;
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

mod crash;
mod query;
mod sensors;

use crash::iso_prefix_epoch;
#[cfg(test)]
use crash::{extract_process, parse_crash_lines};
pub use crash::{insert_events, prune_and_downsample, record_oom_delta, scan_crash_sources};
pub use query::{build_payload, cmd_monitor};
#[cfg(test)]
use query::{latest_sample, parse_time_spec, query_around};
pub use sensors::{
    cpu_pct_between, cpu_snapshot, gpu_nvidia_smi, gpu_power_w, insert_sample, oom_kill_count,
    sample_once,
};
#[cfg(test)]
use sensors::{meminfo_gib, read_top_procs};

#[cfg(test)]
mod tests;
