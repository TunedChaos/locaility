// crates/locaility-domain/src/bench/energy_window.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! High-resolution (`1 Hz`) auto-tared benchmark wall-power and component sensor
//! sampling windows for `locaility bench speed` and `locaility bench`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::energy::{live_sample::sample_local_live, EnergyConfig};

/// Standard USD electricity rate (`$0.16/kWh`) used across LocAIlity benchmarks
/// and progressive setup when no explicit user tariff override is configured.
pub const DEFAULT_BENCH_COST_PER_KWH: f64 = 0.16;

/// Resolve the effective `$/kWh` benchmark rate and provenance tag
/// (`"configured"` for an explicit finite `>= 0.0` rate, else `"default_reference_usd"`).
pub fn effective_bench_cost_per_kwh(configured: Option<f64>) -> (f64, &'static str) {
    match configured {
        Some(v) if v.is_finite() && v >= 0.0 => (v, "configured"),
        _ => (DEFAULT_BENCH_COST_PER_KWH, "default_reference_usd"),
    }
}

/// Format an inline benchmark electricity cost suffix (for example
/// `", $0.000040 @ $0.16/kWh ref"`) when `electricity_cost_usd` is present.
pub fn format_electricity_cost_note(en: &serde_json::Map<String, Value>) -> String {
    let Some(cost) = en.get("electricity_cost_usd").and_then(Value::as_f64) else {
        return String::new();
    };
    let rate = en
        .get("cost_per_kwh")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_BENCH_COST_PER_KWH);
    let is_ref = en
        .get("cost_per_kwh_source")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "default_reference_usd");
    let rate_str = if (rate * 100.0 - (rate * 100.0).round()).abs() < 1e-6 {
        format!("{rate:.2}")
    } else {
        format!("{rate}")
    };
    let suffix = if is_ref { " ref" } else { "" };
    format!(", ${cost:.6} @ ${rate_str}/kWh{suffix}")
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PowerPoint {
    pub wall_w: Option<f64>,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
}

impl PowerPoint {
    pub fn sanitized(self) -> Self {
        Self {
            wall_w: self.wall_w.filter(|x| x.is_finite() && *x >= 0.0),
            gpu_w: self.gpu_w.filter(|x| x.is_finite() && *x >= 0.0),
            cpu_w: self.cpu_w.filter(|x| x.is_finite() && *x >= 0.0),
        }
    }

    pub fn has_any(&self) -> bool {
        let s = self.sanitized();
        s.wall_w.is_some() || s.gpu_w.is_some() || s.cpu_w.is_some()
    }

    pub fn from_json(v: &Value) -> Self {
        Self {
            wall_w: v
                .get("wall_w")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite() && *x >= 0.0),
            gpu_w: v
                .get("gpu_w")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite() && *x >= 0.0),
            cpu_w: v
                .get("cpu_w")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite() && *x >= 0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct IdleTare {
    pub wall_w: Option<f64>,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BenchEnergySummary {
    pub node: String,
    pub sample_count: usize,
    pub duration_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_wall_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median_wall_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_wall_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_wall_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_wall_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wall_joules: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_wall_joules: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wall_wh: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_wall_wh: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joules_per_token: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_gpu_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_cpu_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_per_kwh: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_per_kwh_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub electricity_cost_usd: Option<f64>,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn median_opt(mut vals: Vec<f64>) -> Option<f64> {
    vals.retain(|v| v.is_finite());
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        Some((vals[mid - 1] + vals[mid]) / 2.0)
    }
}

fn mean_opt(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    Some(vals.iter().sum::<f64>() / vals.len() as f64)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const MAX_SAMPLE_GAP_S: f64 = 15.0;

pub fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Trapezoidal integration over `(ts_ms, PowerPoint)` samples with per-interval
/// non-negative active-delta clamping (`max(0.0, avg_wall_w - idle_wall_w)`).
pub fn integrate_power_window(
    node: &str,
    idle_tare: &IdleTare,
    raw_samples: &[(u64, PowerPoint)],
    tokens_out: u64,
    cost_per_kwh: Option<f64>,
) -> Option<BenchEnergySummary> {
    let mut samples: Vec<(u64, PowerPoint)> = raw_samples
        .iter()
        .map(|&(ts, p)| (ts, p.sanitized()))
        .filter(|(_, p)| p.has_any())
        .collect();
    if samples.is_empty() {
        return None;
    }
    samples.sort_by_key(|(ts, _)| *ts);

    let wall_vals: Vec<f64> = samples.iter().filter_map(|(_, p)| p.wall_w).collect();
    let gpu_vals: Vec<f64> = samples.iter().filter_map(|(_, p)| p.gpu_w).collect();
    let cpu_vals: Vec<f64> = samples.iter().filter_map(|(_, p)| p.cpu_w).collect();

    let median_wall = median_opt(wall_vals.clone());
    let mean_wall = mean_opt(&wall_vals);
    let peak_wall = wall_vals.iter().copied().fold(None, |acc: Option<f64>, v| {
        Some(acc.map_or(v, |m| m.max(v)))
    });
    let idle_wall = idle_tare.wall_w.filter(|w| w.is_finite() && *w >= 0.0);
    let active_wall = median_wall.map(|med| {
        let delta = (med - idle_wall.unwrap_or(0.0)).max(0.0);
        peak_wall.map_or(delta, |pk| delta.min(pk))
    });

    let mut total_dt_s = 0.0;
    for pair in samples.windows(2) {
        let (t0, _) = pair[0];
        let (t1, _) = pair[1];
        if t1 > t0 {
            total_dt_s += (((t1 - t0) as f64) / 1000.0).min(MAX_SAMPLE_GAP_S);
        }
    }

    let wall_points: Vec<(u64, f64)> = samples
        .iter()
        .filter_map(|&(ts, p)| p.wall_w.map(|w| (ts, w)))
        .collect();
    let mut wall_j = 0.0;
    let mut active_wall_j = 0.0;
    let mut any_wall_interval = false;
    for pair in wall_points.windows(2) {
        let (t0, w0) = pair[0];
        let (t1, w1) = pair[1];
        if t1 <= t0 {
            continue;
        }
        let dt_s = (((t1 - t0) as f64) / 1000.0).min(MAX_SAMPLE_GAP_S);
        let avg_w = (w0 + w1) / 2.0;
        wall_j += avg_w * dt_s;
        let active_w = (avg_w - idle_wall.unwrap_or(0.0)).max(0.0);
        active_wall_j += active_w * dt_s;
        any_wall_interval = true;
    }

    let wall_wh = any_wall_interval.then(|| round6(wall_j / 3600.0));
    let active_wall_wh = any_wall_interval.then(|| {
        let raw_active = round6(active_wall_j / 3600.0);
        wall_wh.map_or(raw_active, |wh| raw_active.min(wh))
    });
    let joules_per_token = if any_wall_interval && tokens_out > 0 {
        let j = if idle_wall.is_some() {
            active_wall_j
        } else {
            wall_j
        };
        Some(round4((j / tokens_out as f64).max(0.0)))
    } else {
        None
    };
    let (rate, rate_source) = effective_bench_cost_per_kwh(cost_per_kwh);
    let ref_wh = active_wall_wh.or(wall_wh);
    let electricity_cost_usd = ref_wh.map(|wh| round6((wh / 1000.0) * rate));

    Some(BenchEnergySummary {
        node: node.to_string(),
        sample_count: samples.len(),
        duration_s: round2(total_dt_s),
        idle_wall_w: idle_wall.map(round2),
        median_wall_w: median_wall.map(round2),
        mean_wall_w: mean_wall.map(round2),
        active_wall_w: active_wall.map(round2),
        peak_wall_w: peak_wall.map(round2),
        wall_joules: any_wall_interval.then(|| round2(wall_j)),
        active_wall_joules: any_wall_interval.then(|| round2(active_wall_j)),
        wall_wh,
        active_wall_wh,
        joules_per_token,
        mean_gpu_w: mean_opt(&gpu_vals).map(round2),
        mean_cpu_w: mean_opt(&cpu_vals).map(round2),
        cost_per_kwh: ref_wh.map(|_| rate),
        cost_per_kwh_source: ref_wh.map(|_| rate_source.to_string()),
        electricity_cost_usd,
    })
}

/// Resolve which node (`"local"` or remote worker name) is configured to serve `model`.
pub fn resolve_target_node(cfg: &Config, model: &str) -> String {
    if let Some(spec) = cfg.models.get(model) {
        if let Some(pin_str) = spec.pin.as_ref().and_then(|v| {
            v.as_str()
                .or_else(|| v.as_array().and_then(|a| a.first()).and_then(Value::as_str))
        }) {
            let p = pin_str.trim();
            if let Some(node) = p.strip_prefix("node:") {
                let clean = node.trim();
                if !clean.is_empty() {
                    return clean.to_string();
                }
            }
            if let Some(slot) = cfg.slots.iter().find(|s| s.name == p) {
                return slot.node.clone().unwrap_or_else(|| "local".to_string());
            }
        }
    }
    let mem = cfg.model_mem(model);
    if let Some(slot) = cfg
        .slots
        .iter()
        .find(|s| s.memory_gib >= mem && s.node.as_deref().unwrap_or("local") == "local")
    {
        return slot.node.clone().unwrap_or_else(|| "local".to_string());
    }
    cfg.slots
        .iter()
        .find(|s| s.memory_gib >= mem)
        .and_then(|s| s.node.clone())
        .unwrap_or_else(|| "local".to_string())
}

/// Measure a pre-run idle tare locally. Bails out immediately in 0 ms if the
/// first reading has no wall/sensor power (keeps offline tests instant).
pub fn measure_local_idle_tare(ecfg: &EnergyConfig, ticks: usize) -> IdleTare {
    if !ecfg.enabled || ticks == 0 {
        return IdleTare::default();
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return IdleTare::default();
    };
    rt.block_on(async {
        let first = PowerPoint::from_json(&sample_local_live(ecfg).await);
        if first.wall_w.is_none() {
            return IdleTare {
                wall_w: None,
                gpu_w: first.gpu_w,
                cpu_w: first.cpu_w,
            };
        }
        let mut walls = Vec::new();
        let mut gpus = Vec::new();
        let mut cpus = Vec::new();
        if let Some(w) = first.wall_w {
            walls.push(w);
        }
        if let Some(g) = first.gpu_w {
            gpus.push(g);
        }
        if let Some(c) = first.cpu_w {
            cpus.push(c);
        }
        for _ in 1..ticks {
            tokio::time::sleep(Duration::from_millis(900)).await;
            let pt = PowerPoint::from_json(&sample_local_live(ecfg).await);
            if let Some(w) = pt.wall_w {
                walls.push(w);
            }
            if let Some(g) = pt.gpu_w {
                gpus.push(g);
            }
            if let Some(c) = pt.cpu_w {
                cpus.push(c);
            }
        }
        IdleTare {
            wall_w: median_opt(walls),
            gpu_w: median_opt(gpus),
            cpu_w: median_opt(cpus),
        }
    })
}

/// Measure a pre-run idle tare via `GET /admin/energy/sample?node=<node>`.
/// Bails out immediately if `/admin/energy/sample` is unreachable or lacks `wall_w`.
pub async fn measure_http_idle_tare(
    gateway: &str,
    headers: &[(&str, String)],
    node: &str,
    ticks: usize,
) -> (IdleTare, Option<f64>) {
    if ticks == 0 {
        return (IdleTare::default(), None);
    }
    let url = format!(
        "{}/admin/energy/sample?node={}",
        gateway.trim_end_matches('/'),
        encode_query_component(node)
    );
    let Ok((200, first_val)) = crate::http_client::get_json(&url, headers, 3.0).await else {
        return (IdleTare::default(), None);
    };
    let rate = first_val.get("cost_per_kwh").and_then(Value::as_f64);
    let first = PowerPoint::from_json(&first_val);
    if first.wall_w.is_none() {
        return (
            IdleTare {
                wall_w: None,
                gpu_w: first.gpu_w,
                cpu_w: first.cpu_w,
            },
            rate,
        );
    }
    let mut walls = Vec::new();
    let mut gpus = Vec::new();
    let mut cpus = Vec::new();
    if let Some(w) = first.wall_w {
        walls.push(w);
    }
    if let Some(g) = first.gpu_w {
        gpus.push(g);
    }
    if let Some(c) = first.cpu_w {
        cpus.push(c);
    }
    for _ in 1..ticks {
        tokio::time::sleep(Duration::from_millis(900)).await;
        if let Ok((200, val)) = crate::http_client::get_json(&url, headers, 3.0).await {
            let pt = PowerPoint::from_json(&val);
            if let Some(w) = pt.wall_w {
                walls.push(w);
            }
            if let Some(g) = pt.gpu_w {
                gpus.push(g);
            }
            if let Some(c) = pt.cpu_w {
                cpus.push(c);
            }
        }
    }
    (
        IdleTare {
            wall_w: median_opt(walls),
            gpu_w: median_opt(gpus),
            cpu_w: median_opt(cpus),
        },
        rate,
    )
}

/// Thread-backed `1 Hz` local sampler for synchronous `llama-bench` raw mode.
pub struct LocalRawPowerWindow {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<(u64, PowerPoint)>>>,
    handle: Option<std::thread::JoinHandle<()>>,
    tare: IdleTare,
    cost_per_kwh: Option<f64>,
}

impl LocalRawPowerWindow {
    pub fn start(ecfg: EnergyConfig, tare: IdleTare) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        let cost_per_kwh = ecfg.cost_per_kwh;
        if !ecfg.enabled {
            return Self {
                stop,
                samples,
                handle: None,
                tare,
                cost_per_kwh,
            };
        }
        let stop_bg = Arc::clone(&stop);
        let samples_bg = Arc::clone(&samples);
        let handle = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                loop {
                    let pt = PowerPoint::from_json(&sample_local_live(&ecfg).await);
                    if pt.has_any() {
                        samples_bg
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((now_ms(), pt));
                    }
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        });
        Self {
            stop,
            samples,
            handle: Some(handle),
            tare,
            cost_per_kwh,
        }
    }

    pub fn finish(mut self, ecfg: &EnergyConfig, tokens_out: u64) -> Option<BenchEnergySummary> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if ecfg.enabled {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                let end_pt =
                    rt.block_on(async { PowerPoint::from_json(&sample_local_live(ecfg).await) });
                if end_pt.has_any() {
                    self.samples
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((now_ms(), end_pt));
                }
            }
        }
        let collected = self
            .samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        integrate_power_window(
            "local",
            &self.tare,
            &collected,
            tokens_out,
            self.cost_per_kwh,
        )
    }
}

/// Async `1 Hz` HTTP power sampler for served benchmarks (local or remote worker).
pub struct HttpPowerWindow {
    node: String,
    url: String,
    headers: Vec<(String, String)>,
    tare: IdleTare,
    cost_per_kwh: Option<f64>,
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<(u64, PowerPoint)>>>,
    task: tokio::task::JoinHandle<()>,
}

impl HttpPowerWindow {
    pub async fn start(
        gateway: &str,
        headers: &[(&str, String)],
        node: &str,
        tare: IdleTare,
        cost_per_kwh: Option<f64>,
    ) -> Self {
        let url = format!(
            "{}/admin/energy/sample?node={}",
            gateway.trim_end_matches('/'),
            encode_query_component(node)
        );
        let owned_headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        if let Ok((200, v)) = crate::http_client::get_json(&url, headers, 2.5).await {
            let pt = PowerPoint::from_json(&v);
            if pt.has_any() {
                samples
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((now_ms(), pt));
            }
        }
        let stop_bg = Arc::clone(&stop);
        let samples_bg = Arc::clone(&samples);
        let url_bg = url.clone();
        let hdrs_bg = owned_headers.clone();
        let task = tokio::spawn(async move {
            while !stop_bg.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let refs: Vec<(&str, String)> = hdrs_bg
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.clone()))
                    .collect();
                if let Ok((200, v)) = crate::http_client::get_json(&url_bg, &refs, 2.5).await {
                    let pt = PowerPoint::from_json(&v);
                    if pt.has_any() {
                        samples_bg
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((now_ms(), pt));
                    }
                }
            }
        });
        Self {
            node: node.to_string(),
            url,
            headers: owned_headers,
            tare,
            cost_per_kwh,
            stop,
            samples,
            task,
        }
    }

    pub async fn finish(self, tokens_out: u64) -> Option<BenchEnergySummary> {
        self.stop.store(true, Ordering::Relaxed);
        self.task.abort();
        let _ = self.task.await;
        let refs: Vec<(&str, String)> = self
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        if let Ok((200, v)) = crate::http_client::get_json(&self.url, &refs, 2.5).await {
            let pt = PowerPoint::from_json(&v);
            if pt.has_any() {
                self.samples
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((now_ms(), pt));
            }
        }
        let collected = self
            .samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        integrate_power_window(
            &self.node,
            &self.tare,
            &collected,
            tokens_out,
            self.cost_per_kwh,
        )
    }
}
