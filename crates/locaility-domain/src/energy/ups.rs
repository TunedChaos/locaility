// crates/locaility-domain/src/energy/ups.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! USB HID UPS telemetry and on-battery model auto-unload (issue #65).
//!
//! Supports NUT (`upsc`) and `upower` (`upower -i`), or `"auto"` which tries
//! NUT first and falls back to `upower`. Readings feed [`UpsTracker`], which
//! debounces short line sags over `on_battery_grace_s`, triggers immediate
//! unload on low battery (`LB` or `<= low_battery_pct`), and optionally waits
//! until `resume_min_battery_pct` before allowing GPU loads to resume.
//!
//! Deterministic offline testing: `LOCAILITY_TEST_UPS` holds JSON such as
//! `{"status":"OB","wall_w":185.0,"battery_pct":82.0,"runtime_s":900}` and
//! short-circuits subprocess calls when set.

use std::process::Command;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// The `"ups"` object inside `"energy"` in `config.json`. Opt-in (disabled by
/// default).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct UpsConfig {
    /// Whether UPS telemetry and on-battery protection run. Default false.
    pub enabled: bool,
    /// `"nut"`, `"upower"`, or `"auto"` (try nut, then upower).
    pub provider: String,
    /// Optional NUT target (e.g. `"ups@localhost"`) or upower device path.
    pub target: Option<String>,
    /// Unload loaded local models and block new local GPU loads while on battery.
    pub unload_on_battery: bool,
    /// Debounce seconds on battery before triggering auto-unload. Default 8 s.
    pub on_battery_grace_s: u64,
    /// Optional minimum charge percent required before resuming GPU loads on OL.
    pub resume_min_battery_pct: Option<f64>,
    /// Battery charge at or below this percent triggers immediate unload.
    pub low_battery_pct: f64,
    /// Optional UPS real-power nameplate rating in watts (e.g. 810.0) used with
    /// `ups.load` when NUT omits both `ups.realpower` and `ups.realpower.nominal`.
    pub nominal_watts: Option<f64>,
    /// Optional static non-PC background load in watts sharing the UPS.
    pub tare_w: Option<f64>,
}

impl Default for UpsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "auto".to_string(),
            target: None,
            unload_on_battery: true,
            on_battery_grace_s: 8,
            resume_min_battery_pct: None,
            low_battery_pct: 20.0,
            nominal_watts: None,
            tare_w: None,
        }
    }
}

const MAX_GRACE_S: u64 = 3600;

/// Parse the `"ups"` object out of an `"energy"` config object. Missing or
/// invalid values fall back to safe defaults.
pub fn parse_ups_config(energy_obj: &Value) -> UpsConfig {
    let mut cfg = UpsConfig::default();
    let Some(obj) = energy_obj.get("ups").filter(|v| v.is_object()) else {
        return cfg;
    };
    if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
        cfg.enabled = v;
    }
    if let Some(v) = obj.get("provider").and_then(Value::as_str) {
        let provider = v.trim().to_ascii_lowercase();
        cfg.provider = match provider.as_str() {
            "nut" | "upower" => provider,
            _ => "auto".to_string(),
        };
    }
    if let Some(v) = obj
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cfg.target = Some(v.to_string());
    }
    if let Some(v) = obj.get("unload_on_battery").and_then(Value::as_bool) {
        cfg.unload_on_battery = v;
    }
    if let Some(v) = obj.get("on_battery_grace_s").and_then(Value::as_u64) {
        cfg.on_battery_grace_s = v.min(MAX_GRACE_S);
    }
    if let Some(v) = obj
        .get("resume_min_battery_pct")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        cfg.resume_min_battery_pct = Some(v.clamp(0.0, 100.0));
    }
    if let Some(v) = obj
        .get("low_battery_pct")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        cfg.low_battery_pct = v.clamp(0.0, 100.0);
    }
    if let Some(v) = obj
        .get("nominal_watts")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        cfg.nominal_watts = Some(v.clamp(1.0, 20_000.0));
    }
    if let Some(v) = obj
        .get("tare_w")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        cfg.tare_w = Some(v.clamp(0.0, 5_000.0));
    }
    cfg
}

// ---------------------------------------------------------------------------
// Readings
// ---------------------------------------------------------------------------

/// Mains power state reported by the UPS.
#[derive(Serialize, Deserialize, PartialEq, Eq, Copy, Clone, Debug, Default)]
pub enum UpsPowerState {
    #[serde(rename = "OL")]
    Online,
    #[serde(rename = "OB")]
    OnBattery,
    #[default]
    #[serde(rename = "UNKNOWN")]
    Unknown,
}

impl UpsPowerState {
    /// `"OL"`, `"OB"`, or `"UNKNOWN"`.
    pub fn as_str(self) -> &'static str {
        match self {
            UpsPowerState::Online => "OL",
            UpsPowerState::OnBattery => "OB",
            UpsPowerState::Unknown => "UNKNOWN",
        }
    }
}

/// One parsed UPS poll. Never stores `ups.serial` or `device.serial`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UpsReading {
    /// `"nut"`, `"upower"`, or `"test"`.
    pub provider: String,
    /// Target name or device path, when known.
    pub target: Option<String>,
    /// Raw status string as reported by the provider.
    pub status_raw: String,
    /// Normalized power state.
    pub state: UpsPowerState,
    /// True when the provider explicitly flags low battery (`LB`).
    pub low_battery: bool,
    /// Whole-UPS raw wall draw in watts, when reported or derivable.
    pub wall_w: Option<f64>,
    /// Host wall draw in watts after subtracting optional static `tare_w` (`>= 0`).
    pub host_wall_w: Option<f64>,
    /// Battery charge percent (`0..=100`).
    pub battery_pct: Option<f64>,
    /// UPS load percent (`0..=100`).
    pub load_pct: Option<f64>,
    /// Estimated remaining runtime in seconds.
    pub runtime_s: Option<u64>,
}

pub fn derive_host_wall_w(wall_w: Option<f64>, tare_w: Option<f64>) -> Option<f64> {
    let w = wall_w?;
    let tare = tare_w.filter(|t| t.is_finite() && *t > 0.0).unwrap_or(0.0);
    Some((w - tare).max(0.0))
}

// ---------------------------------------------------------------------------
// Pure parsers (NUT upsc and upower)
// ---------------------------------------------------------------------------

fn parse_key_values(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_string();
        if key.is_empty() {
            continue;
        }
        out.push((key, value.trim().to_string()));
    }
    out
}

fn kv<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn leading_number(s: &str) -> Option<f64> {
    let s = s.trim();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '+' || c == '-'))
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    s[..end].parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Classify a NUT `ups.status` string (whitespace-separated tokens).
fn classify_status(raw: &str) -> (UpsPowerState, bool) {
    let upper = raw.to_ascii_uppercase();
    let tokens: Vec<&str> = upper.split_whitespace().collect();
    let low_battery = tokens.contains(&"LB");
    let state = if tokens.contains(&"OB") {
        UpsPowerState::OnBattery
    } else if tokens.contains(&"OL") {
        UpsPowerState::Online
    } else {
        UpsPowerState::Unknown
    };
    (state, low_battery)
}

/// Parse `upsc <target>` output. Returns `None` if no `ups.status` is present.
#[cfg(test)]
pub fn parse_upsc_output(text: &str, target: Option<&str>) -> Option<UpsReading> {
    parse_upsc_output_with_cfg(text, target, None, None)
}

/// Parse `upsc <target>` output with optional `nominal_watts` fallback and
/// static `tare_w` subtraction. Deliberately ignores `ups.serial`/`device.serial`.
pub fn parse_upsc_output_with_cfg(
    text: &str,
    target: Option<&str>,
    nominal_watts: Option<f64>,
    tare_w: Option<f64>,
) -> Option<UpsReading> {
    let pairs = parse_key_values(text);
    let raw = kv(&pairs, "ups.status")?.trim().to_string();
    let (state, low_battery) = classify_status(&raw);
    let load_pct = kv(&pairs, "ups.load")
        .and_then(leading_number)
        .map(|v| v.clamp(0.0, 100.0));
    let wall_w = kv(&pairs, "ups.realpower")
        .and_then(leading_number)
        .filter(|v| *v >= 0.0)
        .or_else(|| {
            let nominal = kv(&pairs, "ups.realpower.nominal")
                .and_then(leading_number)
                .filter(|v| *v > 0.0)
                .or_else(|| nominal_watts.filter(|v| v.is_finite() && *v > 0.0))?;
            let load = load_pct?;
            Some((load / 100.0) * nominal)
        });
    let host_wall_w = derive_host_wall_w(wall_w, tare_w);
    Some(UpsReading {
        provider: "nut".to_string(),
        target: target.map(str::to_string),
        status_raw: raw,
        state,
        low_battery,
        wall_w,
        host_wall_w,
        battery_pct: kv(&pairs, "battery.charge")
            .and_then(leading_number)
            .map(|v| v.clamp(0.0, 100.0)),
        load_pct,
        runtime_s: kv(&pairs, "battery.runtime")
            .and_then(leading_number)
            .filter(|v| *v >= 0.0)
            .map(|v| v.round() as u64),
    })
}

fn parse_duration_seconds(value: &str) -> Option<u64> {
    let n = leading_number(value)?;
    if n < 0.0 {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    let scale = if lower.contains("hour") {
        3600.0
    } else if lower.contains("min") {
        60.0
    } else {
        1.0
    };
    Some((n * scale).round() as u64)
}

/// Parse `upower -i <device>` output. Returns `None` if no `state:` line exists.
pub fn parse_upower_output(text: &str, target: Option<&str>) -> Option<UpsReading> {
    let pairs = parse_key_values(text);
    let raw = kv(&pairs, "state")?.trim().to_string();
    let lower = raw.to_ascii_lowercase();
    let state = match lower.as_str() {
        "discharging" | "empty" => UpsPowerState::OnBattery,
        "charging" | "fully-charged" | "pending-charge" => UpsPowerState::Online,
        _ => UpsPowerState::Unknown,
    };
    let wall_w = kv(&pairs, "energy-rate")
        .and_then(|v| leading_number(v.trim_end_matches(['W', 'w', ' '])))
        .map(f64::abs);
    Some(UpsReading {
        provider: "upower".to_string(),
        target: target.map(str::to_string),
        status_raw: raw,
        state,
        low_battery: lower == "empty",
        wall_w,
        host_wall_w: wall_w,
        battery_pct: kv(&pairs, "percentage")
            .and_then(|v| leading_number(v.trim_end_matches(['%', ' '])))
            .map(|v| v.clamp(0.0, 100.0)),
        load_pct: None,
        runtime_s: kv(&pairs, "time to empty").and_then(parse_duration_seconds),
    })
}

// ---------------------------------------------------------------------------
// Deterministic test override & live provider readers
// ---------------------------------------------------------------------------

/// `LOCAILITY_TEST_UPS` JSON override for offline tests and CI.
pub fn test_ups_override() -> Option<UpsReading> {
    let raw = std::env::var("LOCAILITY_TEST_UPS").ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    if !v.is_object() {
        return None;
    }
    let status_raw = v
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            v.get("state")
                .and_then(Value::as_str)
                .and_then(|s| match s.trim().to_ascii_uppercase().as_str() {
                    "OL" | "ONLINE" | "CHARGING" | "FULLY-CHARGED" => Some("OL".to_string()),
                    "OB" | "ONBATTERY" | "ON_BATTERY" | "DISCHARGING" => Some("OB".to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| "UNKNOWN".to_string())
        });
    let (state, mut low_battery) = classify_status(&status_raw);
    if let Some(lb) = v.get("low_battery").and_then(Value::as_bool) {
        low_battery = lb;
    }
    let clamp_pct = |key: &str| {
        v.get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
            .map(|n| n.clamp(0.0, 100.0))
    };
    Some(UpsReading {
        provider: v
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("test")
            .to_string(),
        target: v
            .get("target")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        status_raw,
        state,
        low_battery,
        wall_w: v
            .get("wall_w")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0),
        host_wall_w: v
            .get("host_wall_w")
            .or_else(|| v.get("wall_w"))
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0),
        battery_pct: clamp_pct("battery_pct"),
        load_pct: clamp_pct("load_pct"),
        runtime_s: v.get("runtime_s").and_then(Value::as_u64),
    })
}

fn run_stdout(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    (!text.trim().is_empty()).then_some(text)
}

fn first_token(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .and_then(|l| l.split_whitespace().next())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

fn nut_target(cfg: &UpsConfig) -> Option<String> {
    if let Some(t) = cfg
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(t.to_string());
    }
    run_stdout("upsc", &["-l"]).and_then(|text| first_token(&text))
}

fn upower_target(cfg: &UpsConfig) -> Option<String> {
    if let Some(t) = cfg
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(t.to_string());
    }
    let text = run_stdout("upower", &["-e"])?;
    text.lines()
        .map(str::trim)
        .find(|l| l.to_ascii_lowercase().contains("ups"))
        .map(str::to_string)
}

fn read_nut(cfg: &UpsConfig) -> Option<UpsReading> {
    let target = nut_target(cfg)?;
    let text = run_stdout("upsc", &[target.as_str()])?;
    parse_upsc_output_with_cfg(&text, Some(target.as_str()), cfg.nominal_watts, cfg.tare_w)
}

fn read_upower(cfg: &UpsConfig) -> Option<UpsReading> {
    let target = upower_target(cfg)?;
    let text = run_stdout("upower", &["-i", target.as_str()])?;
    let mut r = parse_upower_output(&text, Some(target.as_str()))?;
    r.host_wall_w = derive_host_wall_w(r.wall_w, cfg.tare_w);
    Some(r)
}

/// Poll the configured UPS provider (blocking; call inside `spawn_blocking`).
pub fn read_ups(cfg: &UpsConfig) -> Option<UpsReading> {
    if !cfg.enabled {
        return None;
    }
    if let Some(mut r) = test_ups_override() {
        if r.host_wall_w == r.wall_w && cfg.tare_w.is_some() {
            r.host_wall_w = derive_host_wall_w(r.wall_w, cfg.tare_w);
        }
        return Some(r);
    }
    match cfg.provider.trim().to_ascii_lowercase().as_str() {
        "nut" => read_nut(cfg),
        "upower" => read_upower(cfg),
        _ => read_nut(cfg).or_else(|| read_upower(cfg)),
    }
}

// ---------------------------------------------------------------------------
// On-battery state machine
// ---------------------------------------------------------------------------

/// Transition emitted by [`UpsTracker::update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsTransition {
    None,
    EnteredBattery { immediate: bool, reason: String },
    RestoredOnline { reason: String },
}

/// Debounced UPS state machine tracking `OL -> OB -> OL` transitions.
#[derive(Debug, Default)]
pub struct UpsTracker {
    first_ob_ts: Option<i64>,
    on_battery_active: bool,
    last_reading: Option<UpsReading>,
}

impl UpsTracker {
    /// Advance the state machine with one reading at epoch seconds `now`.
    pub fn update(
        &mut self,
        cfg: &UpsConfig,
        reading: Option<&UpsReading>,
        now: i64,
    ) -> UpsTransition {
        if !cfg.enabled {
            return UpsTransition::None;
        }
        let Some(reading) = reading else {
            return UpsTransition::None;
        };
        self.last_reading = Some(reading.clone());
        match reading.state {
            UpsPowerState::OnBattery => {
                let first_ts = *self.first_ob_ts.get_or_insert(now);
                if self.on_battery_active {
                    return UpsTransition::None;
                }
                if reading.low_battery {
                    self.on_battery_active = true;
                    return UpsTransition::EnteredBattery {
                        immediate: true,
                        reason: "UPS reports low battery (LB)".to_string(),
                    };
                }
                if let Some(pct) = reading.battery_pct {
                    if pct <= cfg.low_battery_pct {
                        self.on_battery_active = true;
                        return UpsTransition::EnteredBattery {
                            immediate: true,
                            reason: format!(
                                "UPS battery at {pct:.0}% is at or below {:.0}% threshold",
                                cfg.low_battery_pct
                            ),
                        };
                    }
                }
                let waited = now.saturating_sub(first_ts);
                if waited >= cfg.on_battery_grace_s as i64 {
                    self.on_battery_active = true;
                    return UpsTransition::EnteredBattery {
                        immediate: false,
                        reason: format!(
                            "UPS on battery for {waited}s (grace {}s)",
                            cfg.on_battery_grace_s
                        ),
                    };
                }
                UpsTransition::None
            }
            UpsPowerState::Online => {
                self.first_ob_ts = None;
                if !self.on_battery_active {
                    return UpsTransition::None;
                }
                if let (Some(min), Some(pct)) = (cfg.resume_min_battery_pct, reading.battery_pct) {
                    if pct < min {
                        return UpsTransition::None;
                    }
                }
                self.on_battery_active = false;
                let reason = match reading.battery_pct {
                    Some(pct) => format!("UPS line power restored ({pct:.0}% battery)"),
                    None => "UPS line power restored".to_string(),
                };
                UpsTransition::RestoredOnline { reason }
            }
            UpsPowerState::Unknown => UpsTransition::None,
        }
    }

    pub fn is_on_battery_active(&self) -> bool {
        self.on_battery_active
    }

    /// Clear operator-facing reason why local GPU loads are currently blocked.
    pub fn block_reason(&self, cfg: &UpsConfig) -> Option<String> {
        if !cfg.enabled || !cfg.unload_on_battery || !self.on_battery_active {
            return None;
        }
        let Some(reading) = self.last_reading.as_ref() else {
            return Some("UPS on battery: local GPU loads paused".to_string());
        };
        if reading.state == UpsPowerState::Online {
            if let (Some(min), Some(pct)) = (cfg.resume_min_battery_pct, reading.battery_pct) {
                return Some(format!(
                    "UPS recharging ({pct:.0}% < {min:.0}% resume threshold): local GPU loads paused"
                ));
            }
        }
        match reading.battery_pct {
            Some(pct) => Some(format!(
                "UPS on battery ({}, {pct:.0}% charge): local GPU loads paused until line power returns",
                reading.state.as_str()
            )),
            None => Some(format!(
                "UPS on battery ({}): local GPU loads paused until line power returns",
                reading.state.as_str()
            )),
        }
    }

    #[cfg(test)]
    pub fn last_reading(&self) -> Option<&UpsReading> {
        self.last_reading.as_ref()
    }
}

// ---------------------------------------------------------------------------
// Global snapshot shared with /admin/energy and the scheduler
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct UpsSnapshot {
    pub reading: Option<UpsReading>,
    pub on_battery_active: bool,
    pub block_reason: Option<String>,
    pub updated_ts: i64,
}

static UPS_SNAPSHOT: Mutex<Option<UpsSnapshot>> = Mutex::new(None);

pub fn publish_ups_snapshot(
    reading: Option<UpsReading>,
    on_battery_active: bool,
    block_reason: Option<String>,
    now: i64,
) {
    let mut g = UPS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(UpsSnapshot {
        reading,
        on_battery_active,
        block_reason,
        updated_ts: now,
    });
}

pub fn latest_ups_snapshot() -> UpsSnapshot {
    let g = UPS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    g.clone().unwrap_or_default()
}

/// Non-empty reason when local GPU model loads must be blocked for UPS battery
/// protection. Returns `None` when UPS is disabled, online, or `unload_on_battery`
/// is false.
pub fn ups_load_block_reason() -> Option<String> {
    let g = UPS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|s| s.block_reason.clone())
}

#[cfg(test)]
pub fn clear_ups_snapshot() {
    let mut g = UPS_SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    *g = None;
}

#[cfg(test)]
#[path = "ups_tests.rs"]
mod tests;
