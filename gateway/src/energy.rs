// gateway/src/energy.rs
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
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use rusqlite::Connection;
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
    cfg
}

/// The config.json path for the gateway state (same file the monitor uses).
fn config_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join("config.json")
}

// ---------------------------------------------------------------------------
// Sensors
// ---------------------------------------------------------------------------

/// Current epoch seconds (UTC).
pub fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `LOCAILITY_TEST_ENERGY` override: JSON `{"gpu_w":..,"cpu_w":..,
/// "generation_w":..}`. When the var is set and parses, all sensor and
/// generation reads short-circuit to these values (missing keys read as
/// None). Garbage values fall through to the real sensors.
pub fn test_override() -> Option<(Option<f64>, Option<f64>, Option<f64>)> {
    let raw = std::env::var("LOCAILITY_TEST_ENERGY").ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    if !v.is_object() {
        return None;
    }
    Some((
        v.get("gpu_w").and_then(Value::as_f64),
        v.get("cpu_w").and_then(Value::as_f64),
        v.get("generation_w").and_then(Value::as_f64),
    ))
}

/// True when `nvidia-smi` is on PATH. Cached: once missing, never re-checked.
fn nvidia_smi_available() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static MISSING: AtomicBool = AtomicBool::new(false);
    if MISSING.load(Ordering::Relaxed) {
        return false;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path).any(|dir| dir.join("nvidia-smi").is_file());
    if !found {
        MISSING.store(true, Ordering::Relaxed);
    }
    found
}

/// GPU power in watts: amdgpu hwmon first (summed `power1_average`), then the
/// nvidia-smi `power.draw` fallback (skipped entirely when the binary is
/// missing). None when no GPU sensor is readable.
pub fn gpu_power_w() -> Option<f64> {
    if let Some(w) = crate::monitor::gpu_power_w() {
        return Some(w);
    }
    if !nvidia_smi_available() {
        return None;
    }
    crate::monitor::gpu_nvidia_smi().and_then(|g| g.power_w)
}

/// RAPL counter delta in joules between two `energy_uj` readings, handling
/// wraparound at `max_energy_range_uj`. A wrapped counter with no known range
/// reads as 0 J for that step (never negative).
pub fn rapl_delta(prev: f64, cur: f64, range: Option<f64>) -> f64 {
    let mut delta = cur - prev;
    if delta < 0.0 {
        match range {
            Some(r) => delta += r,
            None => return 0.0,
        }
    }
    delta / 1_000_000.0
}

#[derive(Default)]
pub struct Rapl {
    last: std::collections::HashMap<String, (i64, f64)>,
}

impl Rapl {
    /// Read all package domains and return total watts since the previous
    /// call, or None on the first call (no baseline yet) or when nothing is
    /// readable.
    pub fn read(&mut self, now: i64) -> Option<f64> {
        let entries = fs::read_dir("/sys/class/powercap").ok()?;
        let mut sum = 0.0;
        let mut any = false;
        for entry in entries.flatten() {
            let dir = entry.path();
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Package domains only: the `name` file says "package" (or
            // "package_0"/"package_N"); cores/uncores/DRAM are excluded.
            let domain = fs::read_to_string(dir.join("name")).unwrap_or_default();
            let domain = domain.trim();
            if !domain.starts_with("package") {
                continue;
            }
            let energy = fs::read_to_string(dir.join("energy_uj"))
                .ok()?
                .trim()
                .parse::<f64>()
                .ok()?;
            let range = fs::read_to_string(dir.join("max_energy_range_uj"))
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|r| *r > 0.0);
            if let Some(&(prev_ts, prev_uj)) = self.last.get(name) {
                let dt = now - prev_ts;
                if dt > 0 {
                    sum += rapl_delta(prev_uj, energy, range) / dt as f64;
                    any = true;
                }
            }
            self.last.insert(name.to_string(), (now, energy));
        }
        any.then_some(sum)
    }
}

/// One raw sensor reading before integration.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnergyReading {
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub generation_w: Option<f64>,
    /// True when cpu_w is an estimate from utilization, not a sensor.
    pub cpu_estimated: bool,
}

/// Read GPU + CPU watts (no generation; that may be async). The test
/// override wins when set.
pub fn read_sensors(rapl: &mut Rapl, now: i64) -> EnergyReading {
    if let Some((gpu, cpu, _gen)) = test_override() {
        return EnergyReading {
            gpu_w: gpu,
            cpu_w: cpu,
            generation_w: None,
            cpu_estimated: false,
        };
    }
    EnergyReading {
        gpu_w: gpu_power_w(),
        cpu_w: rapl.read(now),
        generation_w: None,
        cpu_estimated: false,
    }
}

// ---------------------------------------------------------------------------
// Generation sources
// ---------------------------------------------------------------------------

/// Parse a generation payload. Bare numbers are watts as-is; JSON objects
/// may carry `watts` or `kw` (kilowatts, scaled up). `unit` is the unit the
/// source reports: "kw" scales the value up to watts. None when unparseable.
pub fn parse_generation_value(v: &Value, unit: &str) -> Option<f64> {
    let raw = if let Some(n) = v.as_f64() {
        Some(n)
    } else if let Some(obj) = v.as_object() {
        obj.get("watts")
            .and_then(Value::as_f64)
            .or_else(|| obj.get("kw").and_then(Value::as_f64).map(|kw| kw * 1000.0))
    } else {
        None
    };
    let watts = raw?;
    if !watts.is_finite() || watts < 0.0 {
        return None;
    }
    Some(if unit.eq_ignore_ascii_case("kw") {
        watts * 1000.0
    } else {
        watts
    })
}

/// Read the configured generation source (file or url) and return watts.
/// Unreachable, invalid, or unconfigured sources read as None.
pub async fn read_generation(cfg: &EnergyConfig) -> Option<f64> {
    if let Some((_, _, gen)) = test_override() {
        return gen;
    }
    let g = cfg.generation.as_ref()?;
    match g.kind.as_str() {
        "file" => {
            let path = g.path.as_deref()?;
            let text = fs::read_to_string(path).ok()?;
            let v: Value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
            parse_generation_value(&v, &g.unit)
        }
        "url" => {
            let url = g.url.as_deref()?;
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return None;
            }
            let (status, body) = crate::http_client::get_json(url, &[], 3.0).await.ok()?;
            if !(200..300).contains(&status) {
                return None;
            }
            parse_generation_value(&body, &g.unit)
        }
        _ => None,
    }
}

/// Full reading including generation. Each half honours the test override,
/// so a set `LOCAILITY_TEST_ENERGY` short-circuits sensors and network.
pub async fn read_reading(cfg: &EnergyConfig, rapl: &mut Rapl, now: i64) -> EnergyReading {
    let mut r = read_sensors(rapl, now);
    if r.cpu_w.is_none() && cfg.cpu_estimate && test_override().is_none() {
        if let Some(w) = estimated_cpu_w(cfg) {
            r.cpu_w = Some(w);
            r.cpu_estimated = true;
        }
    }
    r.generation_w = read_generation(cfg).await;
    r
}

// ---------------------------------------------------------------------------
// CPU watt estimate (non-root fallback)
// ---------------------------------------------------------------------------

/// Default CPU power budget when nothing better is known.
const DEFAULT_CPU_TDP_W: f64 = 65.0;
/// Share of the budget drawn at idle in the linear estimate.
const CPU_IDLE_SHARE: f64 = 0.15;

/// Linear estimate: idle share of the budget plus the rest scaled by CPU
/// utilization. Pure, for tests.
pub fn estimate_cpu_watts(cpu_pct: f64, tdp_w: f64) -> f64 {
    let load = (cpu_pct / 100.0).clamp(0.0, 1.0);
    tdp_w * (CPU_IDLE_SHARE + (1.0 - CPU_IDLE_SHARE) * load)
}

/// CPU power budget: configured cpu_tdp_w, else a readable RAPL package
/// power limit, else DEFAULT_CPU_TDP_W.
pub fn cpu_budget_w(cfg: &EnergyConfig) -> f64 {
    if let Some(t) = cfg.cpu_tdp_w {
        return t;
    }
    if let Ok(entries) = fs::read_dir("/sys/class/powercap") {
        for entry in entries.flatten() {
            let dir = entry.path();
            let name = fs::read_to_string(dir.join("name")).unwrap_or_default();
            if !name.trim().starts_with("package") {
                continue;
            }
            if let Some(uw) = fs::read_to_string(dir.join("constraint_0_power_limit_uw"))
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|v| *v > 0.0)
            {
                return uw / 1_000_000.0;
            }
        }
    }
    DEFAULT_CPU_TDP_W
}

static CPU_PREV: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);

/// Estimated CPU watts from /proc/stat utilization since the previous call.
/// None on the first call or off Linux.
pub fn estimated_cpu_w(cfg: &EnergyConfig) -> Option<f64> {
    let cur = crate::monitor::cpu_snapshot()?;
    let mut prev = CPU_PREV.lock().unwrap_or_else(|e| e.into_inner());
    let pct = prev.and_then(|p| crate::monitor::cpu_pct_between(p, cur));
    *prev = Some(cur);
    pct.map(|p| estimate_cpu_watts(p, cpu_budget_w(cfg)))
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS energy_samples (
  ts INTEGER PRIMARY KEY,
  gpu_w REAL,
  cpu_w REAL,
  total_w REAL,
  generation_w REAL,
  net_w REAL,
  interval_s REAL,
  gpu_wh REAL,
  cpu_wh REAL,
  generation_wh REAL,
  cpu_estimated INTEGER NOT NULL DEFAULT 0
);";

/// Additive migration, called next to `monitor::migrate` in `UsageDb::new`.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA)
        .map_err(|e| format!("energy migration failed: {e}"))?;
    let has: bool = conn
        .prepare("PRAGMA table_info(energy_samples)")
        .and_then(|mut st| {
            let names: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            Ok(names.iter().any(|n| n == "cpu_estimated"))
        })
        .unwrap_or(false);
    if !has {
        conn.execute(
            "ALTER TABLE energy_samples ADD COLUMN cpu_estimated INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("energy migration add cpu_estimated: {e}"))?;
    }
    Ok(())
}

/// Delete samples older than the retention window.
pub fn prune(conn: &Connection, now: i64, retention_days: i64) -> Result<u64, String> {
    let cutoff = now - retention_days.max(1) * 86_400;
    let n = conn
        .execute("DELETE FROM energy_samples WHERE ts < ?1", [cutoff])
        .map_err(|e| e.to_string())?;
    Ok(n as u64)
}

/// Integrated energy state: cumulative Wh per sensor since boot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WhState {
    pub gpu_wh: f64,
    pub cpu_wh: f64,
    pub generation_wh: f64,
}

/// A stored sample row.
#[derive(Debug, Clone, Copy)]
pub struct EnergySample {
    pub ts: i64,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub total_w: Option<f64>,
    pub generation_w: Option<f64>,
    pub net_w: Option<f64>,
    pub interval_s: f64,
    pub gpu_wh: f64,
    pub cpu_wh: f64,
    pub generation_wh: f64,
    /// True when cpu_w came from the utilization estimate.
    pub cpu_estimated: bool,
}

/// Integrate one reading into the cumulative Wh state. `prev` is the prior
/// `(ts, reading, wh)`; gaps longer than 10x the interval skip that step's
/// accumulation (the counter carries over unchanged), and the first reading
/// only seeds the counters.
pub fn integrate(
    prev: Option<(i64, EnergyReading, WhState)>,
    ts: i64,
    cur: EnergyReading,
    interval_s: u64,
) -> (WhState, f64) {
    let Some((prev_ts, prev_r, mut wh)) = prev else {
        return (WhState::default(), interval_s as f64);
    };
    let elapsed = (ts - prev_ts).max(0) as f64;
    let gap = elapsed > (interval_s.max(1) as f64) * 10.0;
    let hours = elapsed / 3600.0;
    if !gap && elapsed > 0.0 {
        let avg = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(x), Some(y)) => Some((x + y) / 2.0),
            _ => None,
        };
        if let Some(w) = avg(prev_r.gpu_w, cur.gpu_w) {
            wh.gpu_wh += w * hours;
        }
        if let Some(w) = avg(prev_r.cpu_w, cur.cpu_w) {
            wh.cpu_wh += w * hours;
        }
        if let Some(w) = avg(prev_r.generation_w, cur.generation_w) {
            wh.generation_wh += w * hours;
        }
    }
    (wh, elapsed)
}

/// Insert one sample row (latest-wins on the ts primary key).
pub fn insert_sample(conn: &Connection, s: &EnergySample) -> Result<(), String> {
    conn.execute(
        "INSERT INTO energy_samples
           (ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
            gpu_wh, cpu_wh, generation_wh, cpu_estimated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(ts) DO UPDATE SET
           gpu_w=excluded.gpu_w, cpu_w=excluded.cpu_w, total_w=excluded.total_w,
           generation_w=excluded.generation_w, net_w=excluded.net_w,
           interval_s=excluded.interval_s, gpu_wh=excluded.gpu_wh,
           cpu_wh=excluded.cpu_wh, generation_wh=excluded.generation_wh,
           cpu_estimated=excluded.cpu_estimated",
        rusqlite::params![
            s.ts,
            s.gpu_w,
            s.cpu_w,
            s.total_w,
            s.generation_w,
            s.net_w,
            s.interval_s,
            s.gpu_wh,
            s.cpu_wh,
            s.generation_wh,
            s.cpu_estimated as i64
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Build the row (and net fields) from a reading plus integrated counters.
pub fn build_sample(ts: i64, r: &EnergyReading, wh: WhState, interval_s: f64) -> EnergySample {
    let total_w = match (r.gpu_w, r.cpu_w) {
        (Some(g), Some(c)) => Some(g + c),
        (Some(g), None) => Some(g),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    };
    let net_w = match (total_w, r.generation_w) {
        (Some(t), Some(g)) => Some(t - g),
        _ => None,
    };
    EnergySample {
        ts,
        gpu_w: r.gpu_w,
        cpu_w: r.cpu_w,
        total_w,
        generation_w: r.generation_w,
        net_w,
        interval_s,
        gpu_wh: wh.gpu_wh,
        cpu_wh: wh.cpu_wh,
        generation_wh: wh.generation_wh,
        cpu_estimated: r.cpu_estimated,
    }
}

/// Latest stored row, newest first.
pub fn latest_sample(conn: &Connection) -> Result<Option<EnergySample>, String> {
    let row = conn
        .query_row(
            "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                    gpu_wh, cpu_wh, generation_wh, cpu_estimated
             FROM energy_samples ORDER BY ts DESC LIMIT 1",
            [],
            |row| {
                Ok(EnergySample {
                    ts: row.get(0)?,
                    gpu_w: row.get(1)?,
                    cpu_w: row.get(2)?,
                    total_w: row.get(3)?,
                    generation_w: row.get(4)?,
                    net_w: row.get(5)?,
                    interval_s: row.get(6)?,
                    gpu_wh: row.get(7)?,
                    cpu_wh: row.get(8)?,
                    generation_wh: row.get(9)?,
                    cpu_estimated: row.get::<_, i64>(10).unwrap_or(0) != 0,
                })
            },
        )
        .ok();
    Ok(row)
}

/// Rows in `[from, to]`, oldest first.
pub fn samples_in_range(
    conn: &Connection,
    from: i64,
    to: i64,
    limit: Option<usize>,
) -> Result<Vec<EnergySample>, String> {
    let mut sql = String::from(
        "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                gpu_wh, cpu_wh, generation_wh, cpu_estimated
         FROM energy_samples WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts ASC",
    );
    if let Some(l) = limit {
        sql.push_str(&format!(" LIMIT {l}"));
    }
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![from, to], |row| {
            Ok(EnergySample {
                ts: row.get(0)?,
                gpu_w: row.get(1)?,
                cpu_w: row.get(2)?,
                total_w: row.get(3)?,
                generation_w: row.get(4)?,
                net_w: row.get(5)?,
                interval_s: row.get(6)?,
                gpu_wh: row.get(7)?,
                cpu_wh: row.get(8)?,
                generation_wh: row.get(9)?,
                cpu_estimated: row.get::<_, i64>(10).unwrap_or(0) != 0,
            })
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

/// Last row at or before `ts` (the integration baseline for a range summary).
pub fn sample_before(conn: &Connection, ts: i64) -> Result<Option<EnergySample>, String> {
    let row = conn
        .query_row(
            "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                    gpu_wh, cpu_wh, generation_wh, cpu_estimated
             FROM energy_samples WHERE ts <= ?1 ORDER BY ts DESC LIMIT 1",
            [ts],
            |row| {
                Ok(EnergySample {
                    ts: row.get(0)?,
                    gpu_w: row.get(1)?,
                    cpu_w: row.get(2)?,
                    total_w: row.get(3)?,
                    generation_w: row.get(4)?,
                    net_w: row.get(5)?,
                    interval_s: row.get(6)?,
                    gpu_wh: row.get(7)?,
                    cpu_wh: row.get(8)?,
                    generation_wh: row.get(9)?,
                    cpu_estimated: row.get::<_, i64>(10).unwrap_or(0) != 0,
                })
            },
        )
        .ok();
    Ok(row)
}

// ---------------------------------------------------------------------------
// Ranges, summaries, and the scheduling hint
// ---------------------------------------------------------------------------

/// Valid `?range=` values, oldest first.
pub const RANGES: [&str; 4] = ["today", "24h", "7d", "30d"];

/// Start of the local day containing now, given the local offset east of
/// UTC in seconds. Falls back to midnight UTC when the offset is unknown.
pub fn local_day_start(now: i64, offset_secs: Option<i64>) -> i64 {
    let off = offset_secs.unwrap_or(0);
    let local = now + off;
    local - local.rem_euclid(86_400) - off
}

/// Start epoch of a named range, or None for an unknown name. today
/// starts at local midnight in the system timezone.
pub fn range_start(name: &str, now: i64) -> Option<i64> {
    match name {
        "today" => Some(local_day_start(now, crate::clock::local_utc_offset_secs())),
        "24h" => Some(now - 86_400),
        "7d" => Some(now - 7 * 86_400),
        "30d" => Some(now - 30 * 86_400),
        _ => None,
    }
}

/// Energy in kWh accumulated by one cumulative Wh counter across the rows.
/// Positive increments are summed. A decrease means the gateway restarted
/// and the in-memory counter began again at 0, so the new value is the
/// energy since the restart. With no row before the range, counting starts
/// at 0, so a fresh install still reports the energy recorded in the range.
/// None when the range has no rows.
fn segment_kwh(
    baseline: Option<f64>,
    rows: &[EnergySample],
    pick: fn(&EnergySample) -> f64,
) -> Option<f64> {
    if rows.is_empty() {
        return None;
    }
    let mut prev = baseline.unwrap_or(0.0);
    let mut total_wh = 0.0;
    for r in rows {
        let v = pick(r);
        total_wh += if v >= prev { v - prev } else { v };
        prev = v;
    }
    Some(total_wh / 1000.0)
}

/// Range summary: energy in kWh, cost when configured, and surplus stats.
#[derive(Debug, Clone, Serialize)]
pub struct RangeSummary {
    pub range: String,
    pub samples: usize,
    pub covered_seconds: f64,
    pub gpu_kwh: Option<f64>,
    pub cpu_kwh: Option<f64>,
    pub total_kwh: Option<f64>,
    pub generation_kwh: Option<f64>,
    pub net_kwh: Option<f64>,
    pub cost: Option<f64>,
    pub net_cost: Option<f64>,
    pub currency: String,
    pub surplus_seconds: f64,
    pub surplus_share: Option<f64>,
}

/// Summarise one range from stored rows. The baseline is the last row at or
/// before the range start; without one, the first row in range seeds the
/// counters (its own interval is not counted toward the deltas).
pub fn summarize(
    conn: &Connection,
    cfg: &EnergyConfig,
    range: &str,
    now: i64,
) -> Result<RangeSummary, String> {
    let start = range_start(range, now).ok_or_else(|| format!("unknown range '{range}'"))?;
    let baseline = sample_before(conn, start)?;
    let rows = samples_in_range(conn, start, now, None)?;
    let mut surplus_seconds = 0.0;
    let mut covered = 0.0;
    for r in &rows {
        covered += r.interval_s.max(0.0);
        if let Some(net) = r.net_w {
            if net <= cfg.surplus_threshold_w {
                surplus_seconds += r.interval_s.max(0.0);
            }
        }
    }
    let gpu_kwh = segment_kwh(baseline.as_ref().map(|b| b.gpu_wh), &rows, |r| r.gpu_wh);
    let cpu_kwh = segment_kwh(baseline.as_ref().map(|b| b.cpu_wh), &rows, |r| r.cpu_wh);
    // Generation is only reported when a generation reading was seen.
    let generation_seen = rows.iter().any(|r| r.generation_w.is_some())
        || baseline.as_ref().is_some_and(|b| b.generation_w.is_some());
    let generation_kwh = if generation_seen {
        segment_kwh(baseline.as_ref().map(|b| b.generation_wh), &rows, |r| {
            r.generation_wh
        })
    } else {
        None
    };
    let total_kwh = match (gpu_kwh, cpu_kwh) {
        (Some(g), Some(c)) => Some(g + c),
        (Some(g), None) => Some(g),
        (None, Some(c)) => Some(c),
        _ => None,
    };
    let net_kwh = match (total_kwh, generation_kwh) {
        (Some(t), Some(g)) => Some(t - g),
        _ => None,
    };
    let cost = cfg
        .cost_per_kwh
        .zip(total_kwh)
        .map(|(rate, kwh)| kwh * rate);
    let net_cost = cfg.cost_per_kwh.zip(net_kwh).map(|(rate, kwh)| kwh * rate);
    let surplus_share = if covered > 0.0 {
        Some(surplus_seconds / covered)
    } else {
        None
    };
    Ok(RangeSummary {
        range: range.to_string(),
        samples: rows.len(),
        covered_seconds: covered,
        gpu_kwh,
        cpu_kwh,
        total_kwh,
        generation_kwh,
        net_kwh,
        cost,
        net_cost,
        currency: cfg.currency.clone(),
        surplus_seconds,
        surplus_share,
    })
}

/// The scheduling hint. `hint` is exactly one of three strings; `preferred`
/// is true/false when a generation source is configured and the latest net
/// draw is known, null otherwise. When the app guard (#22) says to defer
/// heavy jobs, that is mentioned separately so the hint text stays exact.
#[derive(Debug, Clone, Serialize)]
pub struct SchedulingHint {
    pub heavy_jobs_preferred: Option<bool>,
    pub hint: &'static str,
    pub defer_heavy_jobs: bool,
}

const HINT_SURPLUS: &str = "surplus window: good time for heavy jobs";
const HINT_DEFER: &str = "drawing more than local generation: prefer deferring heavy jobs";
const HINT_NO_GEN: &str = "no generation source configured";

pub fn scheduling_hint(
    cfg: &EnergyConfig,
    latest: Option<&EnergySample>,
    defer: bool,
) -> SchedulingHint {
    if cfg.generation.is_none() {
        return SchedulingHint {
            heavy_jobs_preferred: None,
            hint: HINT_NO_GEN,
            defer_heavy_jobs: defer,
        };
    }
    let preferred = latest
        .and_then(|s| s.net_w)
        .map(|net| net <= cfg.surplus_threshold_w);
    let hint = match preferred {
        Some(true) => HINT_SURPLUS,
        // Generation configured but the latest net draw is unknown: do not
        // recommend heavy jobs.
        _ => HINT_DEFER,
    };
    SchedulingHint {
        heavy_jobs_preferred: preferred,
        hint,
        defer_heavy_jobs: defer,
    }
}

/// Whether the app guard currently says to defer heavy jobs (never panics).
fn app_guard_defer(state_dir: &Path) -> bool {
    crate::app_guard::assess_from_state(state_dir).defer_heavy_jobs
}

/// Config summary for the payload (no secrets).
fn config_summary(cfg: &EnergyConfig) -> Value {
    json!({
        "enabled": cfg.enabled,
        "interval_s": cfg.interval_s,
        "retention_days": cfg.retention_days,
        "cost_per_kwh": cfg.cost_per_kwh,
        "currency": cfg.currency,
        "generation": cfg.generation.as_ref().map(|g| json!({
            "kind": g.kind,
            "unit": g.unit,
        })),
        "surplus_threshold_w": cfg.surplus_threshold_w,
        "idle_baseline_w": cfg.idle_baseline_w,
        "cpu_estimate": cfg.cpu_estimate,
        "cpu_tdp_w": cfg.cpu_tdp_w,
        "prefer_surplus_windows": cfg.prefer_surplus_windows,
        "surplus_max_wait_s": cfg.surplus_max_wait_s,
    })
}

fn sample_json(s: &EnergySample) -> Value {
    json!({
        "ts": s.ts,
        "gpu_w": s.gpu_w,
        "cpu_w": s.cpu_w,
        "total_w": s.total_w,
        "generation_w": s.generation_w,
        "net_w": s.net_w,
        "interval_s": s.interval_s,
        "gpu_wh": s.gpu_wh,
        "cpu_wh": s.cpu_wh,
        "generation_wh": s.generation_wh,
        "cpu_estimated": s.cpu_estimated,
    })
}

fn summary_json(s: &RangeSummary) -> Value {
    json!({
        "range": s.range,
        "samples": s.samples,
        "covered_seconds": s.covered_seconds,
        "gpu_kwh": s.gpu_kwh,
        "cpu_kwh": s.cpu_kwh,
        "total_kwh": s.total_kwh,
        "generation_kwh": s.generation_kwh,
        "net_kwh": s.net_kwh,
        "cost": s.cost,
        "net_cost": s.net_cost,
        "currency": s.currency,
        "surplus_seconds": s.surplus_seconds,
        "surplus_share": s.surplus_share,
    })
}

/// The `/admin/energy` payload: latest reading, range summary, config
/// summary, and the scheduling hint.
pub fn build_payload(
    conn: &Connection,
    cfg: &EnergyConfig,
    range: &str,
    now: i64,
    state_dir: &Path,
) -> Result<Value, String> {
    if range_start(range, now).is_none() {
        return Err(format!(
            "unknown range '{range}' (expected one of: {})",
            RANGES.join(", ")
        ));
    }
    let latest = latest_sample(conn)?;
    let summary = summarize(conn, cfg, range, now)?;
    let hint = scheduling_hint(cfg, latest.as_ref(), app_guard_defer(state_dir));
    Ok(json!({
        "now": now,
        "range": range,
        "latest": latest.as_ref().map(sample_json),
        "summary": summary_json(&summary),
        "config": config_summary(cfg),
        "hint": {
            "heavy_jobs_preferred": hint.heavy_jobs_preferred,
            "hint": hint.hint,
            "defer_heavy_jobs": hint.defer_heavy_jobs,
        },
    }))
}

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

fn gateway_config_path(state: &crate::state::AppState) -> std::path::PathBuf {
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
        let mut prev: Option<(i64, EnergyReading, WhState)> = None;
        let mut last_prune = 0i64;
        loop {
            let cfg = load_config(Some(&cfg_path));
            if !cfg.enabled {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            let interval = cfg.interval_s.max(1);
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let now = now_epoch();
            let reading = read_reading(&cfg, &mut rapl, now).await;
            let (wh, elapsed) = integrate(prev.take(), now, reading, interval);
            prev = Some((now, reading, wh));
            let sample = build_sample(now, &reading, wh, elapsed.max(0.0));
            publish_latest(&sample);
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

// ---------------------------------------------------------------------------
// CLI: locaility energy
// ---------------------------------------------------------------------------

const USAGE_ENERGY: &str = "usage: locaility energy [command] [options]

Commands:
  status [--range RANGE] [--json]     latest reading and range summary
  history [--range RANGE] [--json]   stored energy samples, newest first
  help | -h | --help                 show this help

Ranges: today (default), 24h, 7d, 30d";

fn parse_range(argv: &[String]) -> String {
    arg_value(argv, "--range").unwrap_or_else(|| "today".to_string())
}

fn arg_value(argv: &[String], key: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == key)
        .and_then(|i| argv.get(i + 1).cloned())
}

fn fmt_w(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.1} W"))
        .unwrap_or_else(|| "-".to_string())
}

fn fmt_kwh(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.3} kWh"))
        .unwrap_or_else(|| "-".to_string())
}

fn cmd_energy_status(
    conn: &Connection,
    cfg: &EnergyConfig,
    argv: &[String],
    now: i64,
    state_dir: &Path,
) -> i32 {
    let range = parse_range(argv);
    let as_json = argv.iter().any(|a| a == "--json");
    let payload = match build_payload(conn, cfg, &range, now, state_dir) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("locaility energy: {e}");
            return 2;
        }
    };
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        return 0;
    }
    println!(
        "energy range: {}",
        payload["range"].as_str().unwrap_or(&range)
    );
    match payload["latest"].as_object() {
        Some(l) => {
            println!(
                "latest sample: {} ({}s resolution)",
                crate::clock::epoch_to_utc_iso(l["ts"].as_i64().unwrap_or(0)),
                l["interval_s"].as_f64().unwrap_or(0.0)
            );
            println!(
                "  gpu {}   cpu {}   total {}",
                fmt_w(l["gpu_w"].as_f64()),
                fmt_w(l["cpu_w"].as_f64()),
                fmt_w(l["total_w"].as_f64())
            );
            if l["cpu_estimated"].as_bool() == Some(true) {
                println!("  cpu watts are estimated from CPU utilization (RAPL not readable)");
            }
            println!(
                "  generation {}   net {}",
                fmt_w(l["generation_w"].as_f64()),
                fmt_w(l["net_w"].as_f64())
            );
        }
        None => println!("no energy samples recorded yet"),
    }
    let s = &payload["summary"];
    println!(
        "  {} total {}   generation {}   net {}",
        s["range"].as_str().unwrap_or(&range),
        fmt_kwh(s["total_kwh"].as_f64()),
        fmt_kwh(s["generation_kwh"].as_f64()),
        fmt_kwh(s["net_kwh"].as_f64()),
    );
    if let Some(cost) = s["cost"].as_f64() {
        let cur = s["currency"].as_str().unwrap_or("USD");
        println!("  cost {cost:.2} {cur}");
    }
    if let Some(h) = payload["hint"]["hint"].as_str() {
        let mut line = format!("hint: {h}");
        if payload["hint"]["defer_heavy_jobs"]
            .as_bool()
            .unwrap_or(false)
        {
            line.push_str(" (app guard: defer heavy jobs)");
        }
        println!("{line}");
    }
    0
}

fn cmd_energy_history(conn: &Connection, argv: &[String], _now: i64) -> i32 {
    let range = parse_range(argv);
    let as_json = argv.iter().any(|a| a == "--json");
    let now = now_epoch();
    let Some(start) = range_start(&range, now) else {
        eprintln!("locaility energy history: unknown range '{range}'");
        return 2;
    };
    let rows = match samples_in_range(conn, start, now, Some(500)) {
        Ok(mut r) => {
            r.reverse();
            r
        }
        Err(e) => {
            eprintln!("locaility energy history: {e}");
            return 2;
        }
    };
    if as_json {
        let arr: Vec<Value> = rows.iter().map(sample_json).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!(arr)).unwrap_or_default()
        );
        return 0;
    }
    if rows.is_empty() {
        println!("no energy samples in range '{range}'");
        return 0;
    }
    for r in &rows {
        println!(
            "{}  gpu {:>7}  cpu {:>7}  total {:>7}  gen {:>7}  net {:>7}",
            crate::clock::epoch_to_utc_iso(r.ts),
            fmt_w(r.gpu_w),
            fmt_w(r.cpu_w),
            fmt_w(r.total_w),
            fmt_w(r.generation_w),
            fmt_w(r.net_w),
        );
    }
    0
}

/// `locaility energy [status] [--range R] [--json]` and
/// `locaility energy history [--range R] [--json]`.
pub fn cmd_energy(argv: &[String], state_dir: &Path) -> i32 {
    let sub = argv.first().map(String::as_str).unwrap_or("status");
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{USAGE_ENERGY}");
        return 0;
    }
    // Bare `locaility energy [--json]` defaults to status; only "history"
    // is a real subcommand.
    let (sub, rest): (&str, &[String]) = if sub == "history" {
        ("history", &argv[1..])
    } else if sub == "status" {
        ("status", &argv[1..])
    } else if sub.starts_with("--") {
        ("status", argv)
    } else {
        eprintln!("locaility energy: unknown command '{sub}'\n{USAGE_ENERGY}");
        return 2;
    };
    let db = match crate::usage::UsageDb::new(state_dir) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let conn = db.conn.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = load_config(Some(&config_path(state_dir)));
    let now = now_epoch();
    match sub {
        "status" => cmd_energy_status(&conn, &cfg, rest, now, state_dir),
        _ => cmd_energy_history(&conn, rest, now),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

    fn mem_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        migrate(&conn).unwrap();
        conn
    }

    fn write_config(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("config.json");
        fs::write(&path, body).unwrap();
        path
    }

    fn reading(gpu: Option<f64>, cpu: Option<f64>, gen: Option<f64>) -> EnergyReading {
        EnergyReading {
            gpu_w: gpu,
            cpu_w: cpu,
            generation_w: gen,
            cpu_estimated: false,
        }
    }

    #[test]
    fn migration_creates_energy_samples() {
        let conn = mem_db();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='energy_samples'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        // Idempotent.
        migrate(&conn).unwrap();
    }

    #[test]
    fn config_defaults_when_missing() {
        let cfg = load_config(None);
        assert!(cfg.enabled);
        assert_eq!(cfg.interval_s, 10);
        assert_eq!(cfg.retention_days, 31);
        assert_eq!(cfg.cost_per_kwh, None);
        assert_eq!(cfg.currency, "USD");
        assert!(cfg.generation.is_none());
        assert_eq!(cfg.surplus_threshold_w, 0.0);
        assert_eq!(cfg.idle_baseline_w, None);
    }

    #[test]
    fn config_overrides_and_clamps() {
        let dir = unique_temp_dir("locaility-energy-config");
        let path = write_config(
            &dir,
            r#"{"energy": {"enabled": false, "interval_s": 0, "retention_days": 7,
                "cost_per_kwh": 0.12, "currency": "EUR",
                "surplus_threshold_w": 50.0, "idle_baseline_w": 25.0}}"#,
        );
        let cfg = load_config(Some(&path));
        assert!(!cfg.enabled);
        assert_eq!(cfg.interval_s, 1, "interval_s clamps to a minimum of 1");
        assert_eq!(cfg.retention_days, 7);
        assert_eq!(cfg.cost_per_kwh, Some(0.12));
        assert_eq!(cfg.currency, "EUR");
        assert_eq!(cfg.surplus_threshold_w, 50.0);
        assert_eq!(cfg.idle_baseline_w, Some(25.0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_generation_requires_kind_and_target() {
        let dir = unique_temp_dir("locaility-energy-gen");
        // kind without target: ignored.
        let path = write_config(
            &dir,
            r#"{"energy": {"generation": {"kind": "file", "unit": "w"}}}"#,
        );
        assert!(load_config(Some(&path)).generation.is_none());
        // url kind with a url: kept, unit normalised.
        let path = write_config(
            &dir,
            r#"{"energy": {"generation": {"kind": "url", "url": "http://x.invalid/p", "unit": "KW"}}}"#,
        );
        let g = load_config(Some(&path)).generation.unwrap();
        assert_eq!(g.kind, "url");
        assert_eq!(g.unit, "kw");
        // file kind with a path: kept.
        let path = write_config(
            &dir,
            r#"{"energy": {"generation": {"kind": "file", "path": "/tmp/gen.txt"}}}"#,
        );
        let g = load_config(Some(&path)).generation.unwrap();
        assert_eq!(g.kind, "file");
        assert_eq!(g.unit, "w", "missing unit defaults to w");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_override_parses_json() {
        let lock = lock_env();
        let _g = EnvGuard::remove("LOCAILITY_TEST_ENERGY");
        assert_eq!(test_override(), None);
        let _g = EnvGuard::set("LOCAILITY_TEST_ENERGY", r#"{"gpu_w": 12.5, "cpu_w": 8.0}"#);
        assert_eq!(test_override(), Some((Some(12.5), Some(8.0), None)));
        let _g = EnvGuard::set("LOCAILITY_TEST_ENERGY", "not json");
        assert_eq!(test_override(), None, "garbage falls through");
        drop(_g);
        drop(lock);
    }

    #[test]
    fn integrate_seeds_then_accumulates() {
        // A 3600 s step needs an interval whose 10x gap threshold covers it,
        // so use 400 s (gap threshold 4000 s).
        let interval = 400;
        // First reading only seeds the counters.
        let (wh, elapsed) = integrate(None, 1000, reading(Some(10.0), Some(5.0), None), interval);
        assert_eq!(wh, WhState::default());
        assert_eq!(elapsed, 400.0);
        // 10 W average over 3600 s = 10 Wh.
        let prev = (
            1000,
            reading(Some(10.0), Some(5.0), None),
            WhState::default(),
        );
        let (wh, elapsed) = integrate(
            Some(prev),
            4600,
            reading(Some(10.0), Some(5.0), None),
            interval,
        );
        assert_eq!(elapsed, 3600.0);
        assert!((wh.gpu_wh - 10.0).abs() < 1e-9);
        assert!((wh.cpu_wh - 5.0).abs() < 1e-9);
        // Midpoint averaging: 0 -> 20 W over an hour is 10 Wh.
        let prev = (1000, reading(Some(0.0), None, None), WhState::default());
        let (wh, _) = integrate(Some(prev), 4600, reading(Some(20.0), None, None), interval);
        assert!((wh.gpu_wh - 10.0).abs() < 1e-9);
    }

    #[test]
    fn integrate_skips_gaps_over_ten_intervals() {
        let prev = (
            1000,
            reading(Some(10.0), Some(5.0), None),
            WhState::default(),
        );
        // 10x interval (100 s) is still integrated; 10x+1 s is skipped.
        let (wh, elapsed) = integrate(
            Some(prev),
            1000 + 100,
            reading(Some(10.0), Some(5.0), None),
            10,
        );
        assert_eq!(elapsed, 100.0);
        assert!(wh.gpu_wh > 0.0);
        let prev = (
            1000,
            reading(Some(10.0), Some(5.0), None),
            WhState::default(),
        );
        let (wh, elapsed) = integrate(
            Some(prev),
            1000 + 101,
            reading(Some(10.0), Some(5.0), None),
            10,
        );
        assert_eq!(elapsed, 101.0);
        assert_eq!(wh, WhState::default(), "gap skips accumulation");
    }

    #[test]
    fn rapl_delta_handles_wraparound() {
        // Simple forward delta in joules.
        assert!((rapl_delta(100.0, 300.0, None) - 0.0002).abs() < 1e-12);
        // Wraparound: range 1e6, prev 900k, cur 100k -> 200k uJ = 0.2 J.
        let d = rapl_delta(900_000.0, 100_000.0, Some(1_000_000.0));
        assert!((d - 0.2).abs() < 1e-9);
        // Wrapped with no range: 0 J for that step, never negative.
        assert_eq!(rapl_delta(900_000.0, 100_000.0, None), 0.0);
    }

    #[test]
    fn parse_generation_variants() {
        // Bare number.
        assert_eq!(parse_generation_value(&json!(123.4), "w"), Some(123.4));
        // JSON watts field.
        assert_eq!(
            parse_generation_value(&json!({"watts": 50.0}), "w"),
            Some(50.0)
        );
        // JSON kw field scales to watts.
        assert_eq!(
            parse_generation_value(&json!({"kw": 1.5}), "w"),
            Some(1500.0)
        );
        // unit "kw" scales a bare number too.
        assert_eq!(parse_generation_value(&json!(2.0), "kw"), Some(2000.0));
        // Invalid: strings, negatives, non-finite, null.
        assert_eq!(parse_generation_value(&json!("abc"), "w"), None);
        assert_eq!(parse_generation_value(&json!(-5.0), "w"), None);
        assert_eq!(parse_generation_value(&Value::Null, "w"), None);
    }

    #[tokio::test]
    async fn generation_file_read() {
        let dir = unique_temp_dir("locaility-energy-file");
        let path = dir.join("gen.txt");
        fs::write(&path, "123.4\n").unwrap();
        let cfg = EnergyConfig {
            generation: Some(GenerationConfig {
                kind: "file".into(),
                path: Some(path.to_string_lossy().into_owned()),
                url: None,
                unit: "w".into(),
            }),
            ..Default::default()
        };
        assert_eq!(read_generation(&cfg).await, Some(123.4));
        // JSON file with a watts field.
        fs::write(&path, "{\"watts\": 42}").unwrap();
        assert_eq!(read_generation(&cfg).await, Some(42.0));
        // Missing file: None, no panic.
        fs::remove_file(&path).unwrap();
        assert_eq!(read_generation(&cfg).await, None);
        // Unconfigured: None.
        assert_eq!(read_generation(&EnergyConfig::default()).await, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn net_and_surplus_from_sample() {
        // Generation known: net = total - generation.
        let s = build_sample(
            1000,
            &reading(Some(100.0), Some(20.0), Some(50.0)),
            WhState::default(),
            10.0,
        );
        assert_eq!(s.total_w, Some(120.0));
        assert_eq!(s.net_w, Some(70.0));
        // Generation unknown: net is null.
        let s = build_sample(
            1000,
            &reading(Some(100.0), None, None),
            WhState::default(),
            10.0,
        );
        assert_eq!(s.total_w, Some(100.0));
        assert_eq!(s.net_w, None);
        // No sensors at all.
        let s = build_sample(1000, &reading(None, None, None), WhState::default(), 10.0);
        assert_eq!(s.total_w, None);
        assert_eq!(s.net_w, None);
    }

    fn insert_at(conn: &Connection, ts: i64, net: Option<f64>, gen: Option<f64>, gpu_wh: f64) {
        let s = EnergySample {
            ts,
            gpu_w: Some(100.0),
            cpu_w: Some(20.0),
            total_w: Some(120.0),
            generation_w: gen,
            net_w: net,
            interval_s: 10.0,
            gpu_wh,
            cpu_wh: gpu_wh / 5.0,
            generation_wh: gpu_wh / 2.0,
            cpu_estimated: false,
        };
        insert_sample(conn, &s).unwrap();
    }

    #[test]
    fn summarize_counts_fresh_ranges_and_restarts() {
        let conn = mem_db();
        let now = 1_000_000;
        let start = range_start("24h", now).unwrap();
        // No row before the range: energy inside the range still counts.
        insert_at(&conn, start + 10, Some(70.0), None, 0.0);
        insert_at(&conn, start + 20, Some(70.0), None, 10.0);
        // Restart: the counter drops back and climbs to 4 Wh.
        insert_at(&conn, start + 30, Some(70.0), None, 4.0);
        let cfg = EnergyConfig::default();
        let s = summarize(&conn, &cfg, "24h", now).unwrap();
        assert!((s.gpu_kwh.unwrap() - 0.014).abs() < 1e-9);
        // No generation reading anywhere: generation and net stay unknown.
        assert!(s.generation_kwh.is_none());
        assert!(s.net_kwh.is_none());
    }

    #[test]
    fn summarize_energy_and_cost() {
        let conn = mem_db();
        let now = 1_000_000;
        let start = range_start("24h", now).unwrap();
        // Baseline before the range plus two rows inside it.
        insert_at(&conn, start - 100, Some(70.0), Some(50.0), 1000.0);
        insert_at(&conn, start + 10, Some(70.0), Some(50.0), 1010.0);
        insert_at(&conn, start + 20, None, None, 1020.0);
        let cfg = EnergyConfig {
            cost_per_kwh: Some(0.30),
            ..Default::default()
        };
        let s = summarize(&conn, &cfg, "24h", now).unwrap();
        assert_eq!(s.samples, 2);
        // gpu_wh delta 20 Wh = 0.02 kWh; cpu 4 Wh = 0.004; generation 10 Wh.
        assert!((s.gpu_kwh.unwrap() - 0.02).abs() < 1e-9);
        assert!((s.cpu_kwh.unwrap() - 0.004).abs() < 1e-9);
        assert!((s.total_kwh.unwrap() - 0.024).abs() < 1e-9);
        assert!((s.generation_kwh.unwrap() - 0.01).abs() < 1e-9);
        assert!((s.net_kwh.unwrap() - 0.014).abs() < 1e-9);
        assert!((s.cost.unwrap() - 0.024 * 0.30).abs() < 1e-9);
        assert!((s.net_cost.unwrap() - 0.014 * 0.30).abs() < 1e-9);
        assert_eq!(s.currency, "USD");
        // Surplus: one row net 70 > threshold 0, one row net unknown.
        assert_eq!(s.surplus_seconds, 0.0);
        assert_eq!(s.surplus_share, Some(0.0));
        // Unknown range errors.
        assert!(summarize(&conn, &cfg, "9d", now).is_err());
    }

    #[test]
    fn summarize_surplus_share() {
        let conn = mem_db();
        let now = 1_000_000;
        let start = range_start("24h", now).unwrap();
        insert_at(&conn, start + 10, Some(-10.0), Some(130.0), 1000.0);
        insert_at(&conn, start + 20, Some(80.0), Some(40.0), 1010.0);
        let cfg = EnergyConfig {
            surplus_threshold_w: 0.0,
            ..Default::default()
        };
        let s = summarize(&conn, &cfg, "24h", now).unwrap();
        assert_eq!(s.surplus_seconds, 10.0);
        assert!((s.surplus_share.unwrap() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn prune_removes_old_rows() {
        let conn = mem_db();
        let now = 1_000_000;
        insert_at(&conn, now - 40 * 86_400, None, None, 0.0);
        insert_at(&conn, now - 10, None, None, 0.0);
        let n = prune(&conn, now, 31).unwrap();
        assert_eq!(n, 1);
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM energy_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn hint_texts_and_preferred() {
        // No generation source configured.
        let cfg = EnergyConfig::default();
        let h = scheduling_hint(&cfg, None, false);
        assert_eq!(h.hint, "no generation source configured");
        assert_eq!(h.heavy_jobs_preferred, None);
        // Generation configured, surplus net.
        let cfg = EnergyConfig {
            generation: Some(GenerationConfig {
                kind: "file".into(),
                path: Some("/tmp/x".into()),
                url: None,
                unit: "w".into(),
            }),
            ..Default::default()
        };
        let s = build_sample(
            1,
            &reading(Some(10.0), None, Some(50.0)),
            WhState::default(),
            10.0,
        );
        let h = scheduling_hint(&cfg, Some(&s), false);
        assert_eq!(h.hint, "surplus window: good time for heavy jobs");
        assert_eq!(h.heavy_jobs_preferred, Some(true));
        // Generation configured, net draw above threshold.
        let s = build_sample(
            1,
            &reading(Some(200.0), None, Some(50.0)),
            WhState::default(),
            10.0,
        );
        let h = scheduling_hint(&cfg, Some(&s), false);
        assert_eq!(
            h.hint,
            "drawing more than local generation: prefer deferring heavy jobs"
        );
        assert_eq!(h.heavy_jobs_preferred, Some(false));
        // App guard defer is mentioned via the flag, hint text stays exact.
        let h = scheduling_hint(&cfg, Some(&s), true);
        assert!(h.defer_heavy_jobs);
        assert_eq!(
            h.hint,
            "drawing more than local generation: prefer deferring heavy jobs"
        );
    }

    #[test]
    fn payload_shape_and_bad_range() {
        let conn = mem_db();
        let dir = unique_temp_dir("locaility-energy-payload");
        let now = 1_000_000;
        let cfg = EnergyConfig::default();
        let v = build_payload(&conn, &cfg, "today", now, &dir).unwrap();
        assert_eq!(v["now"], json!(now));
        assert!(v["latest"].is_null());
        assert_eq!(v["summary"]["range"], json!("today"));
        assert_eq!(v["config"]["currency"], json!("USD"));
        assert!(v["config"]["generation"].is_null());
        assert_eq!(v["hint"]["hint"], json!("no generation source configured"));
        let err = build_payload(&conn, &cfg, "9d", now, &dir);
        assert!(err.is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_and_latest_roundtrip() {
        let conn = mem_db();
        assert!(latest_sample(&conn).unwrap().is_none());
        let s = build_sample(
            42,
            &reading(Some(1.5), Some(2.5), Some(0.5)),
            WhState {
                gpu_wh: 1.0,
                cpu_wh: 2.0,
                generation_wh: 0.5,
            },
            10.0,
        );
        insert_sample(&conn, &s).unwrap();
        // Same ts replaces (latest-wins).
        let s2 = build_sample(42, &reading(Some(9.0), None, None), WhState::default(), 5.0);
        insert_sample(&conn, &s2).unwrap();
        let latest = latest_sample(&conn).unwrap().unwrap();
        assert_eq!(latest.ts, 42);
        assert_eq!(latest.gpu_w, Some(9.0));
        assert_eq!(latest.interval_s, 5.0);
        let rows = samples_in_range(&conn, 0, 100, None).unwrap();
        assert_eq!(rows.len(), 1);
        let _ = sample_before(&conn, 41).unwrap();
    }

    #[test]
    fn today_starts_at_local_midnight() {
        let now: i64 = 1_797_667_200;
        let utc_midnight = now - now.rem_euclid(86_400);
        assert_eq!(
            local_day_start(now, Some(-5 * 3600)),
            utc_midnight + 5 * 3600
        );
        assert_eq!(
            local_day_start(now, Some(9 * 3600)),
            utc_midnight - 9 * 3600
        );
        assert_eq!(local_day_start(now, None), utc_midnight);
        // Just before local midnight still belongs to the previous local day.
        let before = utc_midnight + 5 * 3600 - 1;
        assert_eq!(
            local_day_start(before, Some(-5 * 3600)),
            utc_midnight + 5 * 3600 - 86_400
        );
    }

    #[test]
    fn range_start_values() {
        let now = 90_000; // 25:00:00 UTC day 2 (not midnight-aligned)
                          // today starts at local midnight. Check the alignment
                          // through the pure helper with fixed offsets so the
                          // test does not depend on the system timezone or the
                          // wall clock (the live offset is read at minute
                          // precision and can change between two reads).
        for off in [0, -5 * 3600, 9 * 3600, 5 * 3600 + 1800, -3 * 3600 - 1800] {
            let today = local_day_start(now, Some(off));
            assert!(today <= now && today > now - 86_400, "offset {off}");
            assert_eq!((today + off).rem_euclid(86_400), 0, "offset {off}");
        }
        let today = range_start("today", now).unwrap();
        assert_eq!(Some(today), range_start("today", now));
        assert!(today <= now && today > now - 86_400);
        assert_eq!(range_start("24h", now), Some(now - 86_400));
        assert_eq!(range_start("7d", now), Some(now - 7 * 86_400));
        assert_eq!(range_start("30d", now), Some(now - 30 * 86_400));
        assert_eq!(range_start("nope", now), None);
    }

    #[test]
    fn sensors_never_panic_when_missing() {
        // On a machine without the sensors these simply read None; the
        // important part is that nothing panics.
        let _ = gpu_power_w();
        let mut rapl = Rapl::default();
        let _ = rapl.read(now_epoch());
        let _ = read_sensors(&mut rapl, now_epoch());
    }

    #[test]
    fn cpu_watt_estimate_scales_with_utilization() {
        assert!((estimate_cpu_watts(0.0, 100.0) - 15.0).abs() < 1e-9);
        assert!((estimate_cpu_watts(100.0, 100.0) - 100.0).abs() < 1e-9);
        assert!((estimate_cpu_watts(50.0, 100.0) - 57.5).abs() < 1e-9);
        // Out-of-range utilization is clamped.
        assert!((estimate_cpu_watts(250.0, 100.0) - 100.0).abs() < 1e-9);
        let cfg = EnergyConfig {
            cpu_tdp_w: Some(170.0),
            ..Default::default()
        };
        assert_eq!(cpu_budget_w(&cfg), 170.0);
    }

    fn gen_cfg() -> EnergyConfig {
        EnergyConfig {
            generation: Some(GenerationConfig {
                kind: "file".into(),
                path: Some("gen.txt".into()),
                url: None,
                unit: "w".into(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn surplus_hold_waits_only_with_fresh_generation_data_and_is_capped() {
        let cfg = gen_cfg();
        let now = 10_000;
        // No surplus: hold.
        assert!(surplus_hold(
            &cfg,
            Some((now, Some(100.0), Some(50.0))),
            now,
            5.0
        ));
        // Surplus: do not hold.
        assert!(!surplus_hold(
            &cfg,
            Some((now, Some(100.0), Some(-20.0))),
            now,
            5.0
        ));
        // No generation reading: unchanged behavior.
        assert!(!surplus_hold(&cfg, Some((now, None, None)), now, 5.0));
        assert!(!surplus_hold(&cfg, None, now, 5.0));
        // Stale sample: do not hold.
        assert!(!surplus_hold(
            &cfg,
            Some((now - 1000, Some(100.0), Some(50.0))),
            now,
            5.0
        ));
        // Max-wait cap: never starve.
        assert!(!surplus_hold(
            &cfg,
            Some((now, Some(100.0), Some(50.0))),
            now,
            300.0
        ));
        // No generation source configured: unchanged behavior.
        let plain = EnergyConfig::default();
        assert!(!surplus_hold(
            &plain,
            Some((now, Some(100.0), Some(50.0))),
            now,
            5.0
        ));
        // Toggle off.
        let off = EnergyConfig {
            prefer_surplus_windows: false,
            ..gen_cfg()
        };
        assert!(!surplus_hold(
            &off,
            Some((now, Some(100.0), Some(50.0))),
            now,
            5.0
        ));
    }
}
