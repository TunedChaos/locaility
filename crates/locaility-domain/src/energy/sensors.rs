// crates/locaility-domain/src/energy/sensors.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! GPU/CPU power sensors, RAPL integration, generation endpoints, and CPU watt estimation.

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::EnergyConfig;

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
    /// Whole-system wall draw from an optional UPS sensor (issue #65).
    pub wall_w: Option<f64>,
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
            wall_w: None,
            cpu_estimated: false,
        };
    }
    EnergyReading {
        gpu_w: gpu_power_w(),
        cpu_w: rapl.read(now),
        generation_w: None,
        wall_w: None,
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
