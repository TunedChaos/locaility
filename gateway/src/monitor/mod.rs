// gateway/src/monitor/mod.rs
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

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use rusqlite::Connection;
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
    let mon_state_dir = cfg_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::resources::state_dir);
    tokio::spawn(async move {
        let mut cpu_prev: Option<(u64, u64)> = None;
        let mut oom_prev: Option<u64> = None;
        let mut swap_baseline: Option<f64> = None;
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
            let evicted = crate::runtime::thrash_guard::evict_nvme_slots_on_swap_spike(
                &mon_state_dir,
                &mut swap_baseline,
                sample.ram_total_gib,
                sample.ram_avail_gib,
                sample.swap_used_gib,
            );
            let top = sample.top_procs.first().cloned();
            let usage = state.usage.clone();
            let resolution = cfg.interval_s as i64;
            let _ = tokio::task::spawn_blocking(move || {
                let conn = usage.conn_handle();
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let _ = insert_sample(&conn, &sample, resolution);
                for (slot, pid, summary) in evicted {
                    crate::reserve_gate::release_drive_slot(&slot);
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary)
                         VALUES (?1, 'drive_thrash_evict', ?2, ?3, 'thrash_guard', ?4)",
                        rusqlite::params![sample.ts, slot, pid, summary],
                    );
                }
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

#[cfg(test)]
mod tests;
