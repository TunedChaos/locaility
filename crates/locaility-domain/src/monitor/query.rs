// crates/locaility-domain/src/monitor/query.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Time-window forensics queries and `locaility monitor` CLI subcommands.

use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::{iso_prefix_epoch, load_config_state, now_epoch, MonitorConfig};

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
    match conn.query_row(
        &format!("SELECT {SAMPLE_COLS} FROM monitor_samples ORDER BY ts DESC LIMIT 1"),
        [],
        sample_row_json,
    ) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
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
