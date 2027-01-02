// crates/locaility-cli/src/bench/cloud_energy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! 1 Hz auto-tared UPS wall-power and sensor window helpers plus tier summary
//! rollup for `locaility bench cloud`.

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::bench::cloud_http::request_json;

pub const DEFAULT_BENCH_COST_PER_KWH: f64 = 0.16;

fn round2(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}
fn round4(n: f64) -> f64 {
    (n * 10_000.0).round() / 10_000.0
}
fn round6(n: f64) -> f64 {
    (n * 1_000_000.0).round() / 1_000_000.0
}

pub fn resolve_bench_cost_per_kwh(
    cli_override: Option<f64>,
    gateway_cfg: Option<f64>,
) -> (f64, &'static str) {
    if let Some(c) = cli_override.filter(|v| v.is_finite() && *v >= 0.0) {
        return (c, "cli_override");
    }
    if let Some(g) = gateway_cfg.filter(|v| v.is_finite() && *v >= 0.0) {
        return (g, "gateway_config");
    }
    (DEFAULT_BENCH_COST_PER_KWH, "default_reference_usd")
}

fn median_finite(vals: &[Option<f64>]) -> Option<f64> {
    let mut clean: Vec<f64> = vals
        .iter()
        .copied()
        .flatten()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    if clean.is_empty() {
        return None;
    }
    clean.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let mid = clean.len() / 2;
    if clean.len() % 2 == 1 {
        Some(clean[mid])
    } else {
        Some((clean[mid - 1] + clean[mid]) / 2.0)
    }
}

fn admin_headers() -> Vec<(String, String)> {
    let mut h = vec![("Accept".to_string(), "application/json".to_string())];
    if let Ok(tok) = std::env::var("LOCAILITY_ADMIN_TOKEN") {
        if !tok.is_empty() {
            h.push(("Authorization".into(), format!("Bearer {tok}")));
        }
    }
    h
}

pub fn summarize_tier(results: &[Value], tier_filter: Option<&str>) -> Value {
    let subset: Vec<&Value> = results
        .iter()
        .filter(|r| match tier_filter {
            Some(t) => r.get("tier").and_then(Value::as_str) == Some(t),
            None => true,
        })
        .collect();
    let passed = subset.iter().filter(|r| r["passed"] == true).count();
    let fp = subset
        .iter()
        .filter(|r| r["passed_first_pass"] == true)
        .count();
    let esc = subset.iter().filter(|r| r["escalated"] == true).count();
    let wall_ms: u64 = subset
        .iter()
        .filter_map(|r| r.get("wall_ms").and_then(Value::as_u64))
        .sum();
    let cost: f64 = subset
        .iter()
        .filter_map(|r| r.get("cost_usd").and_then(Value::as_f64))
        .sum();
    json!({
        "total": subset.len(),
        "passed": passed,
        "first_pass_passed": fp,
        "escalated": esc,
        "wall_ms": wall_ms,
        "cost_usd": round4(cost),
    })
}

pub fn resolve_target_node_for_slot(gateway_url: &str, expect_slot: &str, model: &str) -> String {
    let base = gateway_url.trim_end_matches('/');
    if base.is_empty() {
        return "local".into();
    }
    let url = format!("{base}/admin/slots");
    let Ok((200, raw)) = request_json(&url, "GET", &admin_headers(), None, 2) else {
        return "local".into();
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return "local".into();
    };
    let Some(slots) = data.get("slots").and_then(Value::as_array) else {
        return "local".into();
    };
    if !expect_slot.is_empty() {
        if let Some(n) = slots
            .iter()
            .find(|s| s.get("name").and_then(Value::as_str) == Some(expect_slot))
            .and_then(|s| s.get("node").and_then(Value::as_str))
        {
            return n.to_string();
        }
    }
    if !model.is_empty() {
        if let Some(n) = slots
            .iter()
            .find(|s| {
                s.get("loaded_model").and_then(Value::as_str) == Some(model)
                    || s.get("model").and_then(Value::as_str) == Some(model)
            })
            .and_then(|s| s.get("node").and_then(Value::as_str))
        {
            return n.to_string();
        }
    }
    "local".into()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EnergyTare {
    pub wall_w: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct EnergySample {
    pub ts_ms: f64,
    pub wall_w: Option<f64>,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub cost_per_kwh: Option<f64>,
}

fn fetch_one_energy_sample(gateway_url: &str, node: &str) -> Option<EnergySample> {
    let base = gateway_url.trim_end_matches('/');
    let n = if node.is_empty() { "local" } else { node };
    let url = format!("{base}/admin/energy/sample?node={n}");
    let (status, raw) = request_json(&url, "GET", &admin_headers(), None, 3).ok()?;
    if status != 200 {
        return None;
    }
    let j: Value = serde_json::from_str(&raw).ok()?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let non_neg = |k: &str| {
        j.get(k)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    Some(EnergySample {
        ts_ms: j
            .get("ts_ms")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(now_ms),
        wall_w: non_neg("wall_w"),
        gpu_w: non_neg("gpu_w"),
        cpu_w: non_neg("cpu_w"),
        cost_per_kwh: non_neg("cost_per_kwh"),
    })
}

pub struct IdleEnergyProbe {
    pub available: bool,
    pub tare: EnergyTare,
    pub cost_per_kwh: Option<f64>,
}

pub fn probe_idle_energy_tare(
    gateway_url: &str,
    node: &str,
    ticks: usize,
    sleep_ms: u64,
) -> IdleEnergyProbe {
    let Some(first) = fetch_one_energy_sample(gateway_url, node) else {
        return IdleEnergyProbe {
            available: false,
            tare: EnergyTare::default(),
            cost_per_kwh: None,
        };
    };
    if first.wall_w.is_none() || ticks <= 1 {
        return IdleEnergyProbe {
            available: true,
            tare: EnergyTare {
                wall_w: first.wall_w,
            },
            cost_per_kwh: first.cost_per_kwh,
        };
    }
    let mut samples = vec![first];
    for _ in 1..ticks {
        thread::sleep(Duration::from_millis(sleep_ms));
        if let Some(s) = fetch_one_energy_sample(gateway_url, node) {
            samples.push(s);
        }
    }
    IdleEnergyProbe {
        available: true,
        tare: EnergyTare {
            wall_w: median_finite(&samples.iter().map(|s| s.wall_w).collect::<Vec<_>>()),
        },
        cost_per_kwh: first.cost_per_kwh,
    }
}

#[derive(Debug, Clone)]
pub struct TaskEnergySummary {
    pub mean_wall_w: f64,
    pub median_wall_w: f64,
    pub active_wall_w: f64,
    pub peak_wall_w: f64,
    pub wall_joules: f64,
    pub active_wall_joules: f64,
    pub wall_wh: f64,
    pub active_wall_wh: f64,
    pub joules_per_token: Option<f64>,
    pub electricity_cost_usd: Option<f64>,
}

pub fn integrate_energy_samples(
    tare: EnergyTare,
    raw_samples: &[EnergySample],
    tokens_out: u64,
    cost_per_kwh: Option<f64>,
) -> Option<TaskEnergySummary> {
    let mut samples: Vec<EnergySample> = raw_samples
        .iter()
        .copied()
        .filter(|s| s.wall_w.is_some() || s.gpu_w.is_some() || s.cpu_w.is_some())
        .collect();
    samples.sort_by(|a, b| a.ts_ms.partial_cmp(&b.ts_ms).unwrap_or(Ordering::Equal));
    let walls: Vec<Option<f64>> = samples.iter().map(|s| s.wall_w).collect();
    let clean_walls: Vec<f64> = walls.iter().copied().flatten().collect();
    if clean_walls.is_empty() {
        return None;
    }
    let idle_w = tare.wall_w.filter(|v| v.is_finite() && *v >= 0.0);
    let med_w = median_finite(&walls).unwrap_or(0.0);
    let mean_w = clean_walls.iter().sum::<f64>() / clean_walls.len() as f64;
    let peak_w = clean_walls.iter().copied().fold(0.0f64, f64::max);
    let active_w = (med_w - idle_w.unwrap_or(0.0)).max(0.0).min(peak_w);

    let (mut wall_j, mut active_wall_j, mut any_interval) = (0.0, 0.0, false);
    for pair in samples.windows(2) {
        let dt_s = (pair[1].ts_ms - pair[0].ts_ms) / 1000.0;
        if dt_s <= 0.0 {
            continue;
        }
        if let (Some(w0), Some(w1)) = (pair[0].wall_w, pair[1].wall_w) {
            let avg_w = (w0 + w1) / 2.0;
            wall_j += avg_w * dt_s;
            active_wall_j += (avg_w - idle_w.unwrap_or(0.0)).max(0.0) * dt_s;
            any_interval = true;
        }
    }

    let wall_wh = if any_interval {
        round6(wall_j / 3600.0)
    } else {
        0.0
    };
    let active_wall_wh = if any_interval {
        round6(active_wall_j / 3600.0).min(wall_wh)
    } else {
        0.0
    };
    let ref_j = if idle_w.is_some() {
        active_wall_j
    } else {
        wall_j
    };
    let j_per_tok = if any_interval && tokens_out > 0 {
        Some(round4((ref_j / tokens_out as f64).max(0.0)))
    } else {
        None
    };
    let (rate, _) = resolve_bench_cost_per_kwh(cost_per_kwh, None);
    let ref_wh = if idle_w.is_some() {
        active_wall_wh
    } else {
        wall_wh
    };
    let elec_usd = if any_interval {
        Some(round6((ref_wh / 1000.0) * rate))
    } else {
        None
    };

    Some(TaskEnergySummary {
        mean_wall_w: round2(mean_w),
        median_wall_w: round2(med_w),
        active_wall_w: round2(active_w),
        peak_wall_w: round2(peak_w),
        wall_joules: round2(wall_j),
        active_wall_joules: round2(active_wall_j),
        wall_wh,
        active_wall_wh,
        joules_per_token: j_per_tok,
        electricity_cost_usd: elec_usd,
    })
}

pub struct TaskEnergyWindow {
    enabled: bool,
    gateway_url: String,
    node: String,
    tare: EnergyTare,
    cost_per_kwh: Option<f64>,
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<EnergySample>>>,
    handle: Option<JoinHandle<()>>,
}

impl TaskEnergyWindow {
    pub fn start(
        gateway_url: &str,
        node: &str,
        tare: EnergyTare,
        cost_per_kwh: Option<f64>,
        interval_ms: u64,
        enabled: bool,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        if !enabled {
            return Self {
                enabled: false,
                gateway_url: String::new(),
                node: String::new(),
                tare,
                cost_per_kwh,
                stop,
                samples,
                handle: None,
            };
        }
        if let Some(first) = fetch_one_energy_sample(gateway_url, node) {
            samples.lock().unwrap().push(first);
        }
        let gw = gateway_url.to_string();
        let nd = node.to_string();
        let stop_bg = Arc::clone(&stop);
        let samples_bg = Arc::clone(&samples);
        let handle = thread::spawn(move || {
            while !stop_bg.load(AtomicOrdering::Relaxed) {
                thread::sleep(Duration::from_millis(interval_ms.max(1)));
                if stop_bg.load(AtomicOrdering::Relaxed) {
                    break;
                }
                if let Some(s) = fetch_one_energy_sample(&gw, &nd) {
                    if !stop_bg.load(AtomicOrdering::Relaxed) {
                        samples_bg.lock().unwrap().push(s);
                    }
                }
            }
        });
        Self {
            enabled: true,
            gateway_url: gateway_url.to_string(),
            node: node.to_string(),
            tare,
            cost_per_kwh,
            stop,
            samples,
            handle: Some(handle),
        }
    }

    pub fn finish(mut self, tokens_out: u64) -> Option<TaskEnergySummary> {
        if !self.enabled {
            return None;
        }
        self.stop.store(true, AtomicOrdering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Some(last) = fetch_one_energy_sample(&self.gateway_url, &self.node) {
            self.samples.lock().unwrap().push(last);
        }
        let collected = self.samples.lock().unwrap().clone();
        integrate_energy_samples(self.tare, &collected, tokens_out, self.cost_per_kwh)
    }
}

pub fn summarize_run_energy(
    task_energies: &[TaskEnergySummary],
    tare: EnergyTare,
    total_tokens_out: u64,
    cost_per_kwh: Option<f64>,
    source_override: Option<&str>,
) -> Map<String, Value> {
    let mut out = Map::new();
    if task_energies.is_empty() {
        return out;
    }
    let idle_w = tare
        .wall_w
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(round2);
    let med_vals: Vec<Option<f64>> = task_energies
        .iter()
        .map(|e| Some(e.median_wall_w))
        .collect();
    let med_w = round2(median_finite(&med_vals).unwrap_or(0.0));
    let peak_w = round2(
        task_energies
            .iter()
            .map(|e| e.peak_wall_w)
            .fold(0.0f64, f64::max),
    );
    let active_w = round2((med_w - idle_w.unwrap_or(0.0)).max(0.0).min(peak_w));
    let wall_j: f64 = task_energies.iter().map(|e| e.wall_joules).sum();
    let active_j: f64 = task_energies.iter().map(|e| e.active_wall_joules).sum();
    let wall_wh = round6(wall_j / 3600.0);
    let active_wh = round6(active_j / 3600.0).min(wall_wh);
    let ref_j = if idle_w.is_some() { active_j } else { wall_j };
    let (rate, resolved_src) = resolve_bench_cost_per_kwh(cost_per_kwh, None);
    let src = source_override.unwrap_or(resolved_src);
    let ref_wh = if idle_w.is_some() { active_wh } else { wall_wh };
    let elec_usd = round6((ref_wh / 1000.0) * rate);

    if let Some(iw) = idle_w {
        out.insert("idle_wall_w".into(), json!(iw));
    }
    out.insert("median_wall_w".into(), json!(med_w));
    out.insert("active_wall_w".into(), json!(active_w));
    out.insert("peak_wall_w".into(), json!(peak_w));
    out.insert("wall_wh".into(), json!(wall_wh));
    out.insert("active_wall_wh".into(), json!(active_wh));
    if total_tokens_out > 0 {
        out.insert(
            "joules_per_token".into(),
            json!(round4((ref_j / total_tokens_out as f64).max(0.0))),
        );
    }
    out.insert("cost_per_kwh".into(), json!(rate));
    out.insert("cost_per_kwh_source".into(), json!(src));
    out.insert("electricity_cost_usd".into(), json!(elec_usd));
    out
}
