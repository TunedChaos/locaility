// gateway/src/energy/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Energy tracking: GPU/CPU watts, generation input, net draw, and surplus
//! scheduling hints (issue #24). A background sampler reads the power sensors
//! every `interval_s` seconds, integrates watts into Wh between consecutive
//! samples, and stores one row per sample in `energy_samples`. The HTTP
//! endpoint and CLI expose the latest reading, a range summary (today / 24h /
//! 7d / 30d) with cost estimates, and a scheduling hint derived from the net
//! draw against local generation.
//!
//! Sensors: GPU via amdgpu hwmon `power1_average` (microwatts, summed across
//! matching entries) with an nvidia-smi `power.draw` fallback; CPU via RAPL
//! (`/sys/class/powercap/intel-rapl:*/energy_uj`, package domains only,
//! wraparound handled via `max_energy_range_uj`). Any missing sensor reads as
//! `None`, never a panic.
//!
//! Deterministic testing: `LOCAILITY_TEST_ENERGY` holds JSON like
//! `{"gpu_w": 12.5, "cpu_w": 8.0, "generation_w": 100.0}` and short-circuits
//! all sensor and generation reads when set.

use std::fs;
use std::path::Path;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// A generation source: either a local file with a bare watt number or an
/// http(s) endpoint returning a bare number or JSON (`watts` or `kw`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GenerationConfig {
    /// `"file"` or `"url"`.
    pub kind: String,
    /// File path (kind `"file"`).
    pub path: Option<String>,
    /// Endpoint URL (kind `"url"`).
    pub url: Option<String>,
    /// `"w"` (default) or `"kw"`: the unit the source reports.
    pub unit: String,
}

/// The `"energy"` object in the state config.json. All fields optional.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergyConfig {
    /// Whether the sampler runs. Default true.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Seconds between samples. Default 10, minimum 1.
    #[serde(default = "default_interval_s")]
    pub interval_s: u64,
    /// Days of samples to keep. Default 31.
    #[serde(default = "default_retention_days")]
    pub retention_days: i64,
    /// Cost per kWh for estimates. None when unset.
    #[serde(default)]
    pub cost_per_kwh: Option<f64>,
    /// Currency label for cost output. Default "USD".
    #[serde(default = "default_currency")]
    pub currency: String,
    /// Local generation source. None when unset.
    #[serde(default)]
    pub generation: Option<GenerationConfig>,
    /// Net draw at or below this (watts) counts as a surplus window.
    #[serde(default)]
    pub surplus_threshold_w: f64,
    /// Idle baseline watts, reported only (no scheduling effect).
    #[serde(default)]
    pub idle_baseline_w: Option<f64>,
    /// Estimate CPU watts from utilization when RAPL is not readable.
    /// Default true.
    #[serde(default = "default_enabled")]
    pub cpu_estimate: bool,
    /// CPU package power budget in watts used by the estimate. None means
    /// detect it (RAPL power limit when readable, else a default).
    #[serde(default)]
    pub cpu_tdp_w: Option<f64>,
    /// Hold new model loads while local generation data shows no surplus,
    /// up to surplus_max_wait_s. Default true; has no effect without
    /// generation data.
    #[serde(default = "default_enabled")]
    pub prefer_surplus_windows: bool,
    /// Longest time a model load waits for a surplus window. Default 300 s.
    #[serde(default = "default_surplus_max_wait_s")]
    pub surplus_max_wait_s: f64,
    /// Optional USB HID UPS telemetry and on-battery model protection (issue #65).
    #[serde(default)]
    pub ups: UpsConfig,
}

fn default_enabled() -> bool {
    true
}
fn default_interval_s() -> u64 {
    10
}
fn default_retention_days() -> i64 {
    31
}
fn default_currency() -> String {
    "USD".to_string()
}
fn default_surplus_max_wait_s() -> f64 {
    300.0
}

impl Default for EnergyConfig {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            interval_s: default_interval_s(),
            retention_days: default_retention_days(),
            cost_per_kwh: None,
            currency: default_currency(),
            generation: None,
            surplus_threshold_w: 0.0,
            idle_baseline_w: None,
            cpu_estimate: true,
            cpu_tdp_w: None,
            prefer_surplus_windows: true,
            surplus_max_wait_s: default_surplus_max_wait_s(),
            ups: UpsConfig::default(),
        }
    }
}

/// Read the `"energy"` object from a config.json path. Missing file, bad
/// JSON, or missing keys all fall back to the defaults. `interval_s` is
/// clamped to a minimum of 1.
pub fn load_config(config_path: Option<&Path>) -> EnergyConfig {
    let mut cfg = EnergyConfig::default();
    let Some(path) = config_path else {
        return cfg;
    };
    let raw: Value = match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
        Err(_) => return cfg,
    };
    let Some(m) = raw.get("energy").filter(|v| v.is_object()) else {
        return cfg;
    };
    if let Some(v) = m.get("enabled").and_then(Value::as_bool) {
        cfg.enabled = v;
    }
    if let Some(v) = m.get("interval_s").and_then(Value::as_u64) {
        cfg.interval_s = v.max(1);
    }
    if let Some(v) = m.get("retention_days").and_then(Value::as_i64) {
        cfg.retention_days = v.max(1);
    }
    if let Some(v) = m.get("cost_per_kwh").and_then(Value::as_f64) {
        cfg.cost_per_kwh = Some(v);
    }
    if let Some(v) = m
        .get("currency")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cfg.currency = v.to_string();
    }
    if let Some(g) = m.get("generation").filter(|v| v.is_object()) {
        let kind = g
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let path = g.get("path").and_then(Value::as_str).map(str::to_string);
        let url = g.get("url").and_then(Value::as_str).map(str::to_string);
        let unit = g
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or("w")
            .to_string();
        let unit = if unit.eq_ignore_ascii_case("kw") {
            "kw"
        } else {
            "w"
        }
        .to_string();
        // A generation source needs both a known kind and its target.
        match kind.as_str() {
            "file" if path.is_some() => {
                cfg.generation = Some(GenerationConfig {
                    kind,
                    path,
                    url,
                    unit,
                })
            }
            "url" if url.is_some() => {
                cfg.generation = Some(GenerationConfig {
                    kind,
                    path,
                    url,
                    unit,
                })
            }
            _ => {}
        }
    }
    if let Some(v) = m.get("surplus_threshold_w").and_then(Value::as_f64) {
        cfg.surplus_threshold_w = v;
    }
    if let Some(v) = m.get("idle_baseline_w").and_then(Value::as_f64) {
        cfg.idle_baseline_w = Some(v);
    }
    if let Some(v) = m.get("cpu_estimate").and_then(Value::as_bool) {
        cfg.cpu_estimate = v;
    }
    if let Some(v) = m
        .get("cpu_tdp_w")
        .and_then(Value::as_f64)
        .filter(|v| *v > 0.0)
    {
        cfg.cpu_tdp_w = Some(v);
    }
    if let Some(v) = m.get("prefer_surplus_windows").and_then(Value::as_bool) {
        cfg.prefer_surplus_windows = v;
    }
    if let Some(v) = m
        .get("surplus_max_wait_s")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        cfg.surplus_max_wait_s = v;
    }
    cfg.ups = ups::parse_ups_config(m);
    cfg
}

/// The config.json path for the gateway state (same file the monitor uses).
pub(super) fn config_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join("config.json")
}

pub mod config_api;
pub mod fleet;
pub mod live_sample;
mod report;
mod sensors;
mod store;
pub mod ups;
pub mod ups_setup;

#[cfg(test)]
pub(crate) use report::summarize;
pub use report::{build_payload, cmd_energy, power_cost_for_window};
#[cfg(test)]
use report::{local_day_start, range_start, scheduling_hint};
#[cfg(test)]
use sensors::{
    cpu_budget_w, estimate_cpu_watts, gpu_power_w, parse_generation_value, rapl_delta,
    read_generation, read_sensors, test_override,
};
pub use sensors::{now_epoch, read_reading, EnergyReading, Rapl};
pub use store::{
    build_sample, insert_sample, integrate, latest_sample, migrate, prune, sample_before,
    samples_in_range, EnergySample, WhState,
};
pub use ups::{
    latest_ups_snapshot, publish_ups_snapshot, read_ups, ups_load_block_reason, UpsConfig,
    UpsTracker, UpsTransition,
};

// ---------------------------------------------------------------------------
// HTTP: GET /admin/energy
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct EnergyQuery {
    range: Option<String>,
}

/// GET /admin/energy?range=today|24h|7d|30d: latest reading, range summary,
/// config summary, and the scheduling hint. Admin-authed like /admin/monitor.
pub async fn handle(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    Query(q): Query<EnergyQuery>,
) -> axum::response::Response {
    if !crate::admin::authorized(&state, &headers) {
        return crate::error::unauthorized_response();
    }
    let cfg = load_config(Some(&gateway_config_path(&state)));
    let range = q.range.unwrap_or_else(|| "today".to_string());
    let state_dir = crate::resources::state_dir();
    let usage = state.usage.conn_handle();
    let payload = tokio::task::spawn_blocking(move || {
        let conn = usage.lock().unwrap_or_else(|e| e.into_inner());
        build_payload(&conn, &cfg, &range, now_epoch(), &state_dir)
    })
    .await
    // A JoinError means the blocking task panicked; treat it as a query error.
    .unwrap_or_else(|_| Err("energy query failed".to_string()));
    match payload {
        Ok(v) => crate::error::json_response(StatusCode::OK, &v),
        Err(e) => crate::error::json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": e, "type": "invalid_request_error"}}),
        ),
    }
}

pub(crate) fn gateway_config_path(state: &crate::state::AppState) -> std::path::PathBuf {
    state
        .config_path
        .clone()
        .unwrap_or_else(|| crate::resources::state_dir().join("config.json"))
}

// ---------------------------------------------------------------------------
// Background sampler
// ---------------------------------------------------------------------------

/// Spawn the background energy sampler. Re-reads the config each tick, so
/// "energy.enabled": false pauses sampling until the file changes again.
/// Samples every `interval_s` and prunes about every 600 s.
pub fn spawn_sampler(state: crate::state::AppState) {
    let cfg_path = gateway_config_path(&state);
    tokio::spawn(async move {
        let mut rapl = Rapl::default();
        let mut ups_tracker = UpsTracker::default();
        let mut prev: Option<(i64, EnergyReading, WhState)> = None;
        let mut remote_prev = std::collections::BTreeMap::new();
        let mut last_prune = 0i64;
        let mut seen_reset_gen = ENERGY_RESET_GEN.load(std::sync::atomic::Ordering::Acquire);
        loop {
            let cfg = load_config(Some(&cfg_path));
            if !cfg.enabled {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            let interval = cfg.interval_s.max(1);
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let cur_reset_gen = ENERGY_RESET_GEN.load(std::sync::atomic::Ordering::Acquire);
            if cur_reset_gen != seen_reset_gen {
                seen_reset_gen = cur_reset_gen;
                prev = None;
                remote_prev.clear();
            }
            let now = now_epoch();
            let mut reading = read_reading(&cfg, &mut rapl, now).await;
            let ups_reading = if cfg.ups.enabled {
                let ups_cfg = cfg.ups.clone();
                tokio::task::spawn_blocking(move || read_ups(&ups_cfg))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            if let Some(ref ur) = ups_reading {
                reading.wall_w = ur.wall_w;
            }
            if cfg.ups.enabled {
                let transition = ups_tracker.update(&cfg.ups, ups_reading.as_ref(), now);
                let block = ups_tracker.block_reason(&cfg.ups);
                publish_ups_snapshot(
                    ups_reading.clone(),
                    ups_tracker.is_on_battery_active(),
                    block.clone(),
                    now,
                );
                match transition {
                    UpsTransition::EnteredBattery { immediate, reason } => {
                        eprintln!("locaility-gateway: UPS on battery: {reason}");
                        let unloaded = if cfg.ups.unload_on_battery {
                            state.scheduler.unload_local_for_ups(immediate).await
                        } else {
                            Vec::new()
                        };
                        state.events.emit(
                            crate::events::ENERGY_UPS_ON_BATTERY,
                            json!({
                                "reason": reason,
                                "immediate": immediate,
                                "unloaded_slots": unloaded,
                                "ups": ups_reading,
                            }),
                        );
                    }
                    UpsTransition::RestoredOnline { reason } => {
                        eprintln!("locaility-gateway: UPS line power restored: {reason}");
                        state.events.emit(
                            crate::events::ENERGY_UPS_ON_LINE,
                            json!({
                                "reason": reason,
                                "ups": ups_reading,
                            }),
                        );
                        state.scheduler.notify_waiters();
                    }
                    UpsTransition::None => {}
                }
            } else {
                publish_ups_snapshot(None, false, None, now);
            }
            let (wh, elapsed) = integrate(prev.take(), now, reading, interval);
            prev = Some((now, reading, wh));
            let sample = build_sample(now, &reading, wh, elapsed.max(0.0));
            publish_latest(&sample);
            fleet::publish_local_sample(&sample);
            fleet::poll_and_store_remote_nodes(&state, now, interval, &mut remote_prev).await;
            let usage = state.usage.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let conn = usage.conn_handle();
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let _ = insert_sample(&conn, &sample);
            })
            .await;
            if now - last_prune >= 600 {
                last_prune = now;
                let usage = state.usage.clone();
                let days = cfg.retention_days;
                let _ = tokio::task::spawn_blocking(move || {
                    let conn = usage.conn_handle();
                    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = prune(&conn, now, days);
                })
                .await;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Surplus-window scheduling (issue: energy follow-up)
// ---------------------------------------------------------------------------

/// Latest sampled generation and net watts, published by the sampler.
type LatestNet = (i64, Option<f64>, Option<f64>);
static LATEST_NET: std::sync::Mutex<Option<LatestNet>> = std::sync::Mutex::new(None);
static ENERGY_RESET_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Reset live in-memory integrated `WhState` accumulators and cached energy snapshots
/// when `locaility db reset` clears `energy_samples` and `node_energy_samples`.
pub fn reset_runtime_baselines() {
    ENERGY_RESET_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
    if let Ok(mut g) = LATEST_NET.lock() {
        *g = None;
    }
    fleet::clear_runtime_snapshots();
}

fn publish_latest(s: &EnergySample) {
    let mut g = LATEST_NET.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some((s.ts, s.generation_w, s.net_w));
}

/// Pure decision: hold a new model load when surplus scheduling is on, the
/// latest sample has generation data and shows no surplus, the sample is
/// fresh, and the load has waited less than the max-wait cap.
pub fn surplus_hold(
    cfg: &EnergyConfig,
    latest: Option<(i64, Option<f64>, Option<f64>)>,
    now: i64,
    waited_s: f64,
) -> bool {
    if !cfg.enabled || !cfg.prefer_surplus_windows || cfg.generation.is_none() {
        return false;
    }
    if waited_s >= cfg.surplus_max_wait_s {
        return false;
    }
    let Some((ts, generation_w, net_w)) = latest else {
        return false;
    };
    let fresh_s = (cfg.interval_s.max(1) * 3) as i64;
    if now - ts > fresh_s {
        return false;
    }
    match (generation_w, net_w) {
        (Some(_), Some(net)) => net > cfg.surplus_threshold_w,
        _ => false,
    }
}

/// Whether the scheduler should hold a new model load right now to wait
/// for a surplus window. waited_s is how long the head request has queued.
pub fn defer_load_for_surplus(waited_s: f64) -> bool {
    let dir = crate::resources::state_dir();
    let cfg = load_config(Some(&dir.join("config.json")));
    if !cfg.prefer_surplus_windows || cfg.generation.is_none() {
        return false;
    }
    let latest = *LATEST_NET.lock().unwrap_or_else(|e| e.into_inner());
    let hold = surplus_hold(&cfg, latest, now_epoch(), waited_s);
    if hold {
        eprintln!(
            "locaility-gateway: holding a model load for a surplus window (waited {waited_s:.0}s of max {:.0}s)",
            cfg.surplus_max_wait_s
        );
    }
    hold
}

#[cfg(test)]
mod phase2_tests;
#[cfg(test)]
mod tests;
