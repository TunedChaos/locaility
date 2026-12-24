// gateway/src/energy/report.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Energy range summaries, scheduling hints, JSON payload building, and `locaility energy` CLI.

use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};

use super::{
    config_path, latest_sample, load_config, now_epoch, sample_before, samples_in_range,
    EnergyConfig, EnergySample,
};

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
