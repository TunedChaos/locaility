// gateway/src/history.rs
//! Dashboard history: additive schema migration, resource samples, and the
//! GET /admin/history endpoint that feeds the dashboard graphs.
//!
//! Migration (schema_version 1 -> 2), additive only:
//! - usage gains nullable columns ttft_ms, rounds, task_id, clean_first_pass
//!   and cached_prompt_tokens.
//! - new table resource_samples (one row every 10 s: queue depth, RAM, VRAM, CPU).
//! - new table effort_events (task rounds and first-pass results, filled by clients later).
//! - new table cloud_usage (cloud-side usage recorded per task, issue #18).
//!
//! Nothing existing is dropped or rewritten, so older binaries keep working.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::clock;
use crate::error::{json_response, unauthorized_response};
use crate::state::AppState;
use crate::usage::UsageDb;

pub const SCHEMA_VERSION: i64 = 2;
const SAMPLE_EVERY: Duration = Duration::from_secs(10);
const KEEP_DAYS: i64 = 31;
/// At most this many points per series, so 30d stays light.
const MAX_POINTS: i64 = 240;

/// (name, seconds, bucket seconds). Short ranges use raw rows or small buckets.
pub const RANGES: &[(&str, i64, i64)] = &[
    ("1m", 60, 1),
    ("5m", 300, 5),
    ("15m", 900, 10),
    ("30m", 1800, 15),
    ("1h", 3600, 30),
    ("24h", 86_400, 600),
    ("7d", 604_800, 3_600),
    ("30d", 2_592_000, 21_600),
];

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut st| {
            let names: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            Ok(names.iter().any(|n| n == column))
        })
        .unwrap_or(false)
}

/// Apply the additive migration. Safe to run on every start.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    for (col, ty) in [
        ("ttft_ms", "INTEGER"),
        ("rounds", "INTEGER"),
        ("task_id", "TEXT"),
        ("clean_first_pass", "INTEGER"),
        ("cached_prompt_tokens", "INTEGER"),
        ("is_retry", "INTEGER"),
    ] {
        if !has_column(conn, "usage", col) {
            conn.execute(&format!("ALTER TABLE usage ADD COLUMN {col} {ty}"), [])
                .map_err(|e| format!("migration add usage.{col}: {e}"))?;
        }
    }
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS usage_task ON usage (task_id)",
        [],
    );
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS resource_samples (
  ts INTEGER PRIMARY KEY,
  queue_depth INTEGER NOT NULL DEFAULT 0,
  in_flight INTEGER NOT NULL DEFAULT 0,
  ram_total_gib REAL, ram_avail_gib REAL,
  vram_total_gib REAL, vram_free_gib REAL,
  cpu_pct REAL
);
CREATE TABLE IF NOT EXISTS effort_events (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  task_id TEXT,
  agent TEXT,
  rounds INTEGER,
  clean_first_pass INTEGER,
  tokens INTEGER,
  wall_ms INTEGER
);
CREATE INDEX IF NOT EXISTS effort_ts ON effort_events (ts);",
    )
    .map_err(|e| format!("migration tables: {e}"))?;
    // Cloud-side usage metering (issue #18 / #56). CREATE TABLE IF NOT EXISTS keeps
    // this additive and idempotent, like the tables above; no version bump.
    conn.execute_batch(crate::usage::CLOUD_USAGE_DDL)
        .map_err(|e| format!("migration cloud_usage: {e}"))?;
    if !has_column(conn, "cloud_usage", "escalation") {
        conn.execute(
            "ALTER TABLE cloud_usage ADD COLUMN escalation INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("migration add cloud_usage.escalation: {e}"))?;
    }
    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if current < SCHEMA_VERSION {
        conn.execute("DELETE FROM schema_version", [])
            .and_then(|_| {
                conn.execute(
                    "INSERT INTO schema_version (version) VALUES (?)",
                    params![SCHEMA_VERSION],
                )
            })
            .map_err(|e| format!("migration version: {e}"))?;
    }
    Ok(())
}

fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn cpu_totals() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse().ok())
        .collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    Some((vals.iter().sum(), idle))
}

fn meminfo_gib(key: &str) -> Option<f64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    text.lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<f64>().ok())
        .map(|kb| kb / 1024.0 / 1024.0)
}

/// Background sampler: one lightweight row every SAMPLE_EVERY seconds.
pub fn spawn_sampler(state: AppState) {
    tokio::spawn(async move {
        let mut prev = cpu_totals();
        let mut n: u64 = 0;
        loop {
            tokio::time::sleep(SAMPLE_EVERY).await;
            let cur = cpu_totals();
            let cpu_pct = match (prev, cur) {
                (Some((t0, i0)), Some((t1, i1))) if t1 > t0 => {
                    let dt = (t1 - t0) as f64;
                    let di = i1.saturating_sub(i0) as f64;
                    Some(((1.0 - di / dt) * 100.0).clamp(0.0, 100.0))
                }
                _ => None,
            };
            prev = cur;
            let queue = state.scheduler.snapshot_queue();
            let (mut depth, mut inflight) = (0i64, 0i64);
            if let Some(models) = queue.get("models").and_then(Value::as_object) {
                for m in models.values() {
                    depth += m.get("waiting").and_then(Value::as_i64).unwrap_or(0);
                    inflight += m.get("in_flight").and_then(Value::as_i64).unwrap_or(0);
                }
            }
            let ram_total = meminfo_gib("MemTotal:");
            let ram_avail = meminfo_gib("MemAvailable:");
            // GPU detection may shell out; do it once a minute and reuse.
            let cached_vram = *LAST_VRAM.lock().unwrap_or_else(|e| e.into_inner());
            let vram = if n.is_multiple_of(6) {
                tokio::task::spawn_blocking(|| {
                    let info = crate::hardware::detect(None);
                    let accel: Vec<_> = info
                        .gpus
                        .iter()
                        .filter(|g| g.vendor == "nvidia" || g.vendor == "amd")
                        .collect();
                    if accel.is_empty() {
                        None
                    } else {
                        Some((
                            accel.iter().map(|g| g.vram_total_mib as f64).sum::<f64>() / 1024.0,
                            accel.iter().map(|g| g.vram_free_mib as f64).sum::<f64>() / 1024.0,
                        ))
                    }
                })
                .await
                .ok()
                .flatten()
            } else {
                cached_vram
            };
            *LAST_VRAM.lock().unwrap_or_else(|e| e.into_inner()) = vram;
            n += 1;
            let ts = now_epoch();
            let usage = state.usage.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let conn = usage.conn_handle();
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO resource_samples (ts, queue_depth, in_flight, ram_total_gib, ram_avail_gib, vram_total_gib, vram_free_gib, cpu_pct) VALUES (?,?,?,?,?,?,?,?)",
                    params![
                        ts,
                        depth,
                        inflight,
                        ram_total,
                        ram_avail,
                        vram.map(|v| v.0),
                        vram.map(|v| v.1),
                        cpu_pct
                    ],
                );
                if ts % 3600 < SAMPLE_EVERY.as_secs() as i64 {
                    let cutoff = clock::epoch_to_utc_iso(ts - KEEP_DAYS * 86_400);
                    let _ = conn.execute(
                        "DELETE FROM resource_samples WHERE ts < ?",
                        params![ts - KEEP_DAYS * 86_400],
                    );
                    let _ = conn.execute("DELETE FROM effort_events WHERE ts < ?", params![cutoff]);
                }
            })
            .await;
        }
    });
}

static LAST_VRAM: Mutex<Option<(f64, f64)>> = Mutex::new(None);

#[derive(serde::Deserialize)]
pub struct HistoryQuery {
    range: Option<String>,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Build the history payload for one range.
pub fn build(conn: &Connection, range: &str, rates: (f64, f64)) -> Option<Value> {
    let (_, span, mut bucket) = *RANGES.iter().find(|r| r.0 == range)?;
    while span / bucket > MAX_POINTS {
        bucket *= 2;
    }
    let end = now_epoch();
    let start = end - span;
    let start_iso = clock::epoch_to_utc_iso(start);
    let n_buckets = (span / bucket) as usize;
    let idx = |ts: i64| -> Option<usize> {
        if ts < start || ts > end {
            return None;
        }
        Some((((ts - start) / bucket) as usize).min(n_buckets.saturating_sub(1)))
    };

    // Cloud share and savings per bucket.
    let mut local_req = vec![0i64; n_buckets];
    let mut skip_req = vec![0i64; n_buckets];
    let mut local_tok = vec![0i64; n_buckets];
    let mut skip_tok = vec![0i64; n_buckets];
    let mut wait_sum = vec![0i64; n_buckets];
    let mut wait_n = vec![0i64; n_buckets];
    // Range-level splits for the shared savings calc (issue #18 / #56):
    // separate first-pass local work from fix-loop retry churn.
    let (mut local_prompt, mut local_cached) = (0i64, 0i64);
    let (mut fp_req, mut fp_prompt, mut fp_completion, mut fp_cached) = (0i64, 0i64, 0i64, 0i64);
    let (mut retry_req, mut retry_prompt, mut retry_completion, mut retry_cached) =
        (0i64, 0i64, 0i64, 0i64);
    let (mut bench_req, mut bench_prompt, mut bench_completion, mut bench_cached) =
        (0i64, 0i64, 0i64, 0i64);
    let mut rows_seen = 0usize;
    if let Ok(mut st) = conn.prepare(
        "SELECT CAST(strftime('%s', ts) AS INTEGER), kind, COALESCE(prompt_tokens, 0), COALESCE(completion_tokens, 0), COALESCE(cached_prompt_tokens, 0), queue_ms, COALESCE(rounds, 1), COALESCE(is_retry, 0), COALESCE(agent, ''), COALESCE(task_id, '') FROM usage WHERE ts >= ? AND (kind = 'skip' OR outcome IS NULL OR outcome = 'ok') ORDER BY ts",
    ) {
        if let Ok(rows) = st.query_map(params![start_iso], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        }) {
            for (ts, kind, prompt, completion, cached, q, rounds, is_retry, agent, task_id) in rows.flatten() {
                let Some(i) = ts.and_then(idx) else { continue };
                rows_seen += 1;
                if kind == "skip" {
                    skip_req[i] += 1;
                    skip_tok[i] += prompt + completion;
                } else {
                    local_req[i] += 1;
                    local_tok[i] += prompt + completion;
                    local_prompt += prompt;
                    local_cached += cached;
                    if crate::usage::is_benchmark_traffic(Some(&agent), Some(&task_id)) {
                        bench_req += 1;
                        bench_prompt += prompt;
                        bench_completion += completion;
                        bench_cached += cached;
                    } else if rounds > 1 || is_retry != 0 {
                        retry_req += 1;
                        retry_prompt += prompt;
                        retry_completion += completion;
                        retry_cached += cached;
                    } else {
                        fp_req += 1;
                        fp_prompt += prompt;
                        fp_completion += completion;
                        fp_cached += cached;
                    }
                }
                if let Some(q) = q {
                    wait_sum[i] += q;
                    wait_n[i] += 1;
                }
            }
        }
    }
    local_cached = local_cached.min(local_prompt.max(0));

    // Model performance over the range.
    let mut models = Vec::new();
    if let Ok(mut st) = conn.prepare(
        "SELECT COALESCE(model, '(unknown)'), COUNT(*), COALESCE(SUM(completion_tokens), 0), COALESCE(SUM(latency_ms), 0), AVG(ttft_ms) FROM usage WHERE ts >= ? AND kind = 'local' GROUP BY 1 ORDER BY 2 DESC LIMIT 20",
    ) {
        if let Ok(rows) = st.query_map(params![start_iso], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<f64>>(4)?,
            ))
        }) {
            for (model, reqs, comp, lat, ttft) in rows.flatten() {
                let tok_s = if lat > 0 { comp as f64 / (lat as f64 / 1000.0) } else { 0.0 };
                models.push(json!({
                    "model": model,
                    "requests": reqs,
                    "completion_tokens": comp,
                    "tok_s": round2(tok_s),
                    "ttft_ms": ttft.map(round2),
                }));
            }
        }
    }

    // Effort events (recorded by clients once they report rounds).
    let effort = conn
        .query_row(
            "SELECT COUNT(*), AVG(rounds), AVG(clean_first_pass), AVG(tokens), AVG(wall_ms) FROM effort_events WHERE ts >= ?",
            params![start_iso],
            |r| {
                Ok(json!({
                    "tasks": r.get::<_, i64>(0)?,
                    "avg_rounds": r.get::<_, Option<f64>>(1)?.map(round2),
                    "clean_first_pass_pct": r.get::<_, Option<f64>>(2)?.map(|v| round2(v * 100.0)),
                    "avg_tokens": r.get::<_, Option<f64>>(3)?.map(round2),
                    "avg_wall_ms": r.get::<_, Option<f64>>(4)?.map(round2),
                }))
            },
        )
        .unwrap_or(json!({"tasks": 0}));

    // Resource samples.
    let mut q_depth = vec![Vec::<f64>::new(); n_buckets];
    let mut ram_used = vec![Vec::<f64>::new(); n_buckets];
    let mut vram_used = vec![Vec::<f64>::new(); n_buckets];
    let mut cpu = vec![Vec::<f64>::new(); n_buckets];
    let mut sample_count = 0usize;
    let mut totals = (None::<f64>, None::<f64>);
    if let Ok(mut st) = conn.prepare(
        "SELECT ts, queue_depth, ram_total_gib, ram_avail_gib, vram_total_gib, vram_free_gib, cpu_pct FROM resource_samples WHERE ts >= ? ORDER BY ts",
    ) {
        if let Ok(rows) = st.query_map(params![start], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, Option<f64>>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, Option<f64>>(6)?,
            ))
        }) {
            for (ts, depth, rt, ra, vt, vf, c) in rows.flatten() {
                let Some(i) = idx(ts) else { continue };
                sample_count += 1;
                q_depth[i].push(depth as f64);
                if let (Some(t), Some(a)) = (rt, ra) {
                    ram_used[i].push(t - a);
                    totals.0 = Some(t);
                }
                if let (Some(t), Some(f)) = (vt, vf) {
                    vram_used[i].push(t - f);
                    totals.1 = Some(t);
                }
                if let Some(c) = c {
                    cpu[i].push(c);
                }
            }
        }
    }
    let avg = |v: &Vec<f64>| -> Value {
        if v.is_empty() {
            Value::Null
        } else {
            json!(round2(v.iter().sum::<f64>() / v.len() as f64))
        }
    };

    let t: Vec<i64> = (0..n_buckets)
        .map(|i| start + (i as i64) * bucket)
        .collect();
    let local_total: i64 = local_tok.iter().sum();
    // Recorded cloud-side usage and escalations in this range (issue #18 / #56).
    let cloud = crate::usage::query_cloud_totals(conn, Some(&start_iso));
    // Shared savings calc (issue #18 / #56): only first-pass local work counts
    // toward gross upper-bound cloud savings; retry churn and recorded cloud
    // spend/escalations are priced separately for transparency.
    let new_prompt = (local_prompt - local_cached).max(0);
    let fp_cached_clamped = fp_cached.min(fp_prompt.max(0));
    let fp_new_prompt = (fp_prompt - fp_cached_clamped).max(0);
    let retry_cached_clamped = retry_cached.min(retry_prompt.max(0));
    let retry_new_prompt = (retry_prompt - retry_cached_clamped).max(0);
    let cloud_cached_clamped = cloud.cached.min(cloud.tokens_in.max(0));
    let cloud_new_in = (cloud.tokens_in - cloud_cached_clamped).max(0);
    let esc_cached_clamped = cloud
        .escalation_cached
        .min(cloud.escalation_tokens_in.max(0));
    let esc_new_in = (cloud.escalation_tokens_in - esc_cached_clamped).max(0);

    let saved = crate::usage::price_local_savings(
        fp_new_prompt,
        fp_cached_clamped,
        fp_completion,
        rates.0,
        rates.1,
    );
    let retry_churn_usd = crate::usage::price_local_savings(
        retry_new_prompt,
        retry_cached_clamped,
        retry_completion,
        rates.0,
        rates.1,
    );
    let bench_cached_clamped = bench_cached.min(bench_prompt.max(0));
    let bench_new_prompt = (bench_prompt - bench_cached_clamped).max(0);
    let benchmark_usd = crate::usage::price_local_savings(
        bench_new_prompt,
        bench_cached_clamped,
        bench_completion,
        rates.0,
        rates.1,
    );
    let cloud_spend_usd = crate::usage::price_local_savings(
        cloud_new_in,
        cloud_cached_clamped,
        cloud.tokens_out,
        rates.0,
        rates.1,
    );
    let escalation_spend_usd = crate::usage::price_local_savings(
        esc_new_in,
        esc_cached_clamped,
        cloud.escalation_tokens_out,
        rates.0,
        rates.1,
    );
    let net_saved_usd = saved - cloud_spend_usd;
    let first_pass_tokens = fp_prompt + fp_completion;
    let retry_tokens = retry_prompt + retry_completion;
    let total_local_reqs = fp_req + retry_req;
    let retry_ratio = if total_local_reqs > 0 {
        retry_req as f64 / total_local_reqs as f64
    } else {
        0.0
    };
    let _ = local_total;
    let reserves = crate::resources::load(&crate::resources::state_dir());
    let ram_reserve = totals.0.map(|t| reserves.ram.gib(t));
    let vram_reserve = totals.1.map(|t| reserves.vram.gib(t));
    // Current app-guard state (issue #22): the history endpoint reports what
    // the guard sees right now, next to the sampled resource curves.
    let app_guard = crate::app_guard::assess_from_state(&crate::resources::state_dir());
    let enough = rows_seen + sample_count >= 2;
    let mut out = json!({
        "range": range,
        "bucket_s": bucket,
        "start": start,
        "end": end,
        "enough": enough,
        "t": t,
        "cloud_share": {
            "local_requests": local_req,
            "cloud_requests": skip_req,
            "local_tokens": local_tok,
            "cloud_tokens": skip_tok,
        },
        "routing": crate::history_routing::query_routing_history(
            conn, &start_iso, start, end, bucket, n_buckets,
        ),
        "models": models,
        "effort": effort,
        "queue": {
            "depth": q_depth.iter().map(avg).collect::<Vec<_>>(),
            "avg_wait_ms": (0..n_buckets).map(|i| if wait_n[i] > 0 { json!(wait_sum[i] / wait_n[i]) } else { Value::Null }).collect::<Vec<_>>(),
        },
        "resources": {
            "ram_used_gib": ram_used.iter().map(avg).collect::<Vec<_>>(),
            "vram_used_gib": vram_used.iter().map(avg).collect::<Vec<_>>(),
            "cpu_pct": cpu.iter().map(avg).collect::<Vec<_>>(),
            "ram_total_gib": totals.0,
            "vram_total_gib": totals.1,
            "ram_reserve_gib": ram_reserve.map(round2),
            "vram_reserve_gib": vram_reserve.map(round2),
            "preset": reserves.preset,
            "app_reason": app_guard.reason,
            "app_extra_ram_gib": app_guard.extra_ram_gib,
            "app_extra_vram_gib": app_guard.extra_vram_gib,
        },
        "savings": {
            "cloud_tokens_avoided": first_pass_tokens,
            "first_pass_tokens": first_pass_tokens,
            "first_pass_requests": fp_req,
            "retry_tokens": retry_tokens,
            "retry_requests": retry_req,
            "retry_ratio": (retry_ratio * 1000.0).round() / 1000.0,
            "retry_pct": (retry_ratio * 1000.0).round() / 10.0,
            "new_prompt_tokens": new_prompt,
            "cached_prompt_tokens": local_cached,
            "est_cloud_saved_usd": crate::usage::round4(saved),
            "est_first_pass_saved_usd": crate::usage::round4(saved),
            "est_gross_cloud_saved_usd": crate::usage::round4(saved),
            "est_retry_churn_usd": crate::usage::round4(retry_churn_usd),
            "est_cloud_spend_usd": crate::usage::round4(cloud_spend_usd),
            "est_escalation_spend_usd": crate::usage::round4(escalation_spend_usd),
            "est_net_saved_usd": crate::usage::round4(net_saved_usd),
            "savings_basis": "gross_upper_bound_first_pass",
            "is_estimate": true,
            "cloud_requests": cloud.requests,
            "cloud_tokens_in": cloud.tokens_in,
            "cloud_tokens_out": cloud.tokens_out,
            "cloud_cached_tokens": cloud.cached,
            "escalation_requests": cloud.escalation_requests,
            "escalation_tokens_in": cloud.escalation_tokens_in,
            "escalation_tokens_out": cloud.escalation_tokens_out,
            "note": "gross upper-bound cloud equivalent of first-pass local work only; retry churn and cloud escalations are reported separately",
        },
        "rates": {"input_usd_per_1m": rates.0, "output_usd_per_1m": rates.1},
    });
    // Benchmark line (always present): benchmark traffic is kept out of the
    // savings and retry stats above and reported separately at cloud rates.
    if let Some(sv) = out.get_mut("savings").and_then(Value::as_object_mut) {
        sv.insert("benchmark_requests".into(), json!(bench_req));
        sv.insert(
            "benchmark_tokens".into(),
            json!(bench_prompt + bench_completion),
        );
        sv.insert(
            "est_benchmark_usd".into(),
            json!(crate::usage::round4(benchmark_usd)),
        );
        sv.insert(
            "benchmark_note".into(),
            json!("benchmark traffic is counted in usage totals and power cost, not in savings or retry stats"),
        );
    }
    Some(out)
}

impl UsageDb {
    pub fn conn_handle(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }
}

pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let range = q.range.unwrap_or_else(|| "1h".to_string());
    let rates = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.gateway.cloud_input_usd_per_1m,
            cfg.gateway.cloud_output_usd_per_1m,
        )
    };
    let conn = state.usage.conn_handle();
    let payload = tokio::task::spawn_blocking(move || {
        let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
        build(&conn, &range, rates)
    })
    .await
    .ok()
    .flatten();
    match payload {
        Some(v) => json_response(StatusCode::OK, &v),
        None => json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "range must be one of 1m, 5m, 15m, 30m, 1h, 24h, 7d, 30d", "type": "invalid_request_error"}}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_is_additive_and_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO usage (ts, kind) VALUES ('2026-01-01T00:00:00+00:00', 'local')",
            [],
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        assert!(has_column(&conn, "usage", "ttft_ms"));
        assert!(has_column(&conn, "usage", "cached_prompt_tokens"));
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'cloud_usage'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
        let v: i64 = conn
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn savings_use_shared_calc_and_recorded_cloud_usage() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        migrate(&conn).unwrap();
        // Rows must fall inside the queried range, so use the current time.
        let now_iso = clock::utc_now_iso();
        // One ok local row: 2000 prompt (1000 cached), 1000 completion.
        conn.execute(
            "INSERT INTO usage (ts, kind, prompt_tokens, completion_tokens, cached_prompt_tokens) \
             VALUES (?1, 'local', 2000, 1000, 1000)",
            params![now_iso],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cloud_usage (ts, agent, task_id, tokens_in, tokens_out, cached_tokens) \
             VALUES (?1, 'tester', 'task-a', 1200, 300, 200)",
            params![now_iso],
        )
        .unwrap();
        let v = build(&conn, "30d", (3.0, 15.0)).unwrap();
        let s = &v["savings"];
        assert_eq!(s["new_prompt_tokens"], 1000);
        assert_eq!(s["cached_prompt_tokens"], 1000);
        // (1000/1e6)*3 + (1000/1e6)*3*0.1 + (1000/1e6)*15 = 0.0183
        assert!((s["est_cloud_saved_usd"].as_f64().unwrap() - 0.0183).abs() < 1e-9);
        assert_eq!(s["is_estimate"], true);
        assert_eq!(s["cloud_requests"], 1);
        assert_eq!(s["cloud_tokens_in"], 1200);
        assert_eq!(s["cloud_tokens_out"], 300);
        assert_eq!(s["cloud_cached_tokens"], 200);
        assert_eq!(s["savings_basis"], "gross_upper_bound_first_pass");
        assert_eq!(s["retry_requests"], 0);

        // Add a round-2 fix-loop retry row and an escalation cloud row on the same task_id.
        conn.execute(
            "INSERT INTO usage (ts, kind, task_id, rounds, is_retry, prompt_tokens, completion_tokens) \
             VALUES (?1, 'local', 'task-a', 2, 1, 5000, 2000)",
            params![now_iso],
        )
        .unwrap();
        let v2 = build(&conn, "30d", (3.0, 15.0)).unwrap();
        let s2 = &v2["savings"];
        // First-pass est_cloud_saved_usd MUST stay 0.0183 even after 7000 retry tokens.
        assert!((s2["est_cloud_saved_usd"].as_f64().unwrap() - 0.0183).abs() < 1e-9);
        assert_eq!(s2["retry_requests"], 1);
        assert_eq!(s2["retry_tokens"], 7000);
        assert!((s2["retry_ratio"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        assert!(s2["est_retry_churn_usd"].as_f64().unwrap() > 0.04);
        assert_eq!(s2["escalation_requests"], 1);
    }

    #[test]
    fn ranges_are_bounded() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        migrate(&conn).unwrap();
        for (name, _, _) in RANGES {
            let v = build(&conn, name, (3.0, 15.0)).unwrap();
            assert!(
                v["t"].as_array().unwrap().len() as i64 <= MAX_POINTS,
                "{name}"
            );
            assert_eq!(v["enough"], false);
        }
        assert!(build(&conn, "2h", (3.0, 15.0)).is_none());
    }
}
