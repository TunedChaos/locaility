// crates/locaility-domain/src/db/usage_roi.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! ROI estimation, usage report aggregation, and legacy JSONL import for `crate::usage`.

use std::path::Path;

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::clock;

use super::{UsageDb, UsageRecord};

impl UsageDb {
    pub fn conn_handle(&self) -> std::sync::Arc<std::sync::Mutex<Connection>> {
        self.conn.clone()
    }
}

/// Token/latency totals over ok local rows, feeding the ROI estimates.
/// Separates first-pass local work from fix-loop retry churn and cloud
/// escalations so retry tokens never inflate cloud-savings figures (issue #56).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoiTotals {
    pub ok: i64,
    pub prompt: i64,
    pub completion: i64,
    pub latency_ms: i64,
    pub warm: i64,
    /// Prompt tokens served from the backend prompt cache (issue #18).
    pub cached: i64,
    /// First-pass local work (`rounds <= 1` and `is_retry = 0`).
    pub first_pass_requests: i64,
    pub first_pass_prompt: i64,
    pub first_pass_cached: i64,
    pub first_pass_completion: i64,
    /// Fix-loop retry churn (`rounds > 1` or `is_retry = 1`).
    pub retry_requests: i64,
    pub retry_prompt: i64,
    pub retry_cached: i64,
    pub retry_completion: i64,
    /// Benchmark traffic (locaility-bench, bench-cloud, bench-* task ids).
    /// Counted in usage totals, kept out of savings and retry stats, and
    /// reported on its own line at cloud rates.
    pub benchmark_requests: i64,
    pub benchmark_prompt: i64,
    pub benchmark_cached: i64,
    pub benchmark_completion: i64,
    /// Recorded cloud-side usage rows (issue #18), for the dashboard's
    /// "cloud tokens alongside local tokens" figures.
    pub cloud_requests: i64,
    pub cloud_tokens_in: i64,
    pub cloud_tokens_out: i64,
    pub cloud_cached: i64,
    /// Subset of `cloud_usage` attributed to escalations (explicitly marked,
    /// reason mentioning escalation, or matching a local `task_id`).
    pub escalation_requests: i64,
    pub escalation_tokens_in: i64,
    pub escalation_tokens_out: i64,
    pub escalation_cached: i64,
}

/// Aggregated cloud usage and escalation counts from `cloud_usage` (issue #56).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloudTotals {
    pub requests: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cached: i64,
    pub escalation_requests: i64,
    pub escalation_tokens_in: i64,
    pub escalation_tokens_out: i64,
    pub escalation_cached: i64,
}

/// Query total recorded cloud usage and escalation subset since an optional
/// UTC ISO timestamp.
pub fn query_cloud_totals(conn: &Connection, since: Option<&str>) -> CloudTotals {
    let (where_sql, args): (&str, Vec<String>) = match since {
        Some(s) => (" AND c.ts >= ?", vec![s.to_string()]),
        None => ("", vec![]),
    };
    let esc_expr = "(COALESCE(c.escalation, 0) = 1 \
        OR LOWER(COALESCE(c.reason, '')) LIKE '%escalat%' \
        OR (c.task_id <> '' AND EXISTS (\
            SELECT 1 FROM usage u WHERE u.task_id = c.task_id \
            AND u.kind = 'local' AND (u.outcome IS NULL OR u.outcome = 'ok'))))";
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(c.tokens_in), 0), COALESCE(SUM(c.tokens_out), 0), \
         COALESCE(SUM(c.cached_tokens), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN c.tokens_in ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN c.tokens_out ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN c.cached_tokens ELSE 0 END), 0) \
         FROM cloud_usage c WHERE 1=1{where_sql}",
        esc = esc_expr,
    );
    conn.query_row(&sql, rusqlite::params_from_iter(args.iter()), |row| {
        Ok(CloudTotals {
            requests: row.get(0)?,
            tokens_in: row.get(1)?,
            tokens_out: row.get(2)?,
            cached: row.get(3)?,
            escalation_requests: row.get(4)?,
            escalation_tokens_in: row.get(5)?,
            escalation_tokens_out: row.get(6)?,
            escalation_cached: row.get(7)?,
        })
    })
    .unwrap_or_default()
}

/// Query per-model cloud spend and escalation spend in USD using per-model
/// catalog/config pricing (`profiles::resolve_pricing`), falling back to
/// `(fallback_in, fallback_out)` when a model is unnamed or has no pricing entry.
pub fn query_cloud_spend_usd(
    conn: &Connection,
    since: Option<&str>,
    state_dir: Option<&Path>,
    fallback_in: f64,
    fallback_out: f64,
) -> (f64, f64) {
    let cfg = state_dir
        .and_then(|d| crate::config::Config::load(&d.join("config.json")).ok())
        .unwrap_or_default();
    let (where_sql, args): (&str, Vec<String>) = match since {
        Some(s) => (" AND c.ts >= ?", vec![s.to_string()]),
        None => ("", vec![]),
    };
    let esc_expr = "(COALESCE(c.escalation, 0) = 1 \
        OR LOWER(COALESCE(c.reason, '')) LIKE '%escalat%' \
        OR (c.task_id <> '' AND EXISTS (\
            SELECT 1 FROM usage u WHERE u.task_id = c.task_id \
            AND u.kind = 'local' AND (u.outcome IS NULL OR u.outcome = 'ok'))))";
    let sql = format!(
        "SELECT c.model, \
         COALESCE(SUM(c.tokens_in), 0), COALESCE(SUM(c.tokens_out), 0), \
         COALESCE(SUM(c.cached_tokens), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN c.tokens_in ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN c.tokens_out ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {esc} THEN c.cached_tokens ELSE 0 END), 0) \
         FROM cloud_usage c WHERE 1=1{where_sql} GROUP BY c.model",
        esc = esc_expr,
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return (0.0, 0.0);
    };
    let rows = match stmt.query_map(rusqlite::params_from_iter(args.iter()), |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
        ))
    }) {
        Ok(r) => r,
        Err(_) => return (0.0, 0.0),
    };
    let mut cloud_usd = 0.0;
    let mut esc_usd = 0.0;
    for row in rows.filter_map(Result::ok) {
        let (model, tin, tout, tcached, etin, etout, etcached) = row;
        let (in_r, out_r, cached_r) = crate::profiles::resolve_pricing(
            &cfg,
            state_dir,
            model.as_deref(),
            fallback_in,
            fallback_out,
        );
        let c_cached = tcached.min(tin.max(0));
        let c_new = (tin - c_cached).max(0);
        cloud_usd += (c_new as f64 / 1_000_000.0) * in_r
            + (c_cached as f64 / 1_000_000.0) * cached_r
            + (tout as f64 / 1_000_000.0) * out_r;
        let e_cached = etcached.min(etin.max(0));
        let e_new = (etin - e_cached).max(0);
        esc_usd += (e_new as f64 / 1_000_000.0) * in_r
            + (e_cached as f64 / 1_000_000.0) * cached_r
            + (etout as f64 / 1_000_000.0) * out_r;
    }
    (cloud_usd, esc_usd)
}

/// Price one span of local work at cloud rates (the shared savings calc,
/// issue #18): new prompt tokens at the full input rate, cached prompt tokens
/// at 10% of it (the cache-hit discount), completion tokens at the output
/// rate. Returns USD.
pub fn price_local_savings(
    new_prompt: i64,
    cached: i64,
    completion: i64,
    in_rate: f64,
    out_rate: f64,
) -> f64 {
    (new_prompt as f64 / 1_000_000.0) * in_rate
        + (cached as f64 / 1_000_000.0) * in_rate * 0.1
        + (completion as f64 / 1_000_000.0) * out_rate
}

/// Additive ROI fields shared by GET /admin/usage and `llm-ask usage`.
/// Rates are USD per 1M tokens. avg_tok_s is 0 without latency data;
/// warm_hit_pct counts ok local rows whose queue_ms is under 500 (or NULL).
/// est_cloud_saved_usd / est_gross_cloud_saved_usd price first-pass local work
/// only (excluding fix-loop retry churn) with cached prompt tokens at 10% of
/// the input rate, and are explicitly marked as gross upper-bound estimates.
#[cfg(test)]
pub fn roi_fields(t: &RoiTotals, in_rate: f64, out_rate: f64) -> Value {
    roi_fields_with_cloud_spend(t, in_rate, out_rate, None)
}

/// Same as [`roi_fields`], accepting optional per-model priced `(cloud_spend_usd,
/// escalation_spend_usd)` computed from `cloud_usage` grouped by `model`.
pub fn roi_fields_with_cloud_spend(
    t: &RoiTotals,
    in_rate: f64,
    out_rate: f64,
    cloud_spend_override: Option<(f64, f64)>,
) -> Value {
    let avg_tok_s = if t.latency_ms > 0 {
        t.completion as f64 / (t.latency_ms as f64 / 1000.0)
    } else {
        0.0
    };
    let warm_hit_pct = if t.ok > 0 {
        100.0 * t.warm as f64 / t.ok as f64
    } else {
        0.0
    };
    let cached = t.cached.min(t.prompt.max(0));
    let new_prompt = (t.prompt - cached).max(0);

    // Back-compat: if a caller populates aggregate `ok/prompt/completion`
    // without explicit first-pass/retry splits, treat all work as first-pass.
    let (
        fp_req,
        fp_prompt,
        fp_cached_raw,
        fp_comp,
        retry_req,
        retry_prompt,
        retry_cached_raw,
        retry_comp,
    ) = if t.first_pass_requests == 0
        && t.retry_requests == 0
        && t.benchmark_requests == 0
        && t.ok > 0
    {
        (t.ok, t.prompt, cached, t.completion, 0, 0, 0, 0)
    } else {
        (
            t.first_pass_requests,
            t.first_pass_prompt,
            t.first_pass_cached,
            t.first_pass_completion,
            t.retry_requests,
            t.retry_prompt,
            t.retry_cached,
            t.retry_completion,
        )
    };
    let fp_cached = fp_cached_raw.min(fp_prompt.max(0));
    let fp_new_prompt = (fp_prompt - fp_cached).max(0);
    let retry_cached = retry_cached_raw.min(retry_prompt.max(0));
    let retry_new_prompt = (retry_prompt - retry_cached).max(0);

    let first_pass_saved =
        price_local_savings(fp_new_prompt, fp_cached, fp_comp, in_rate, out_rate);
    let retry_churn_usd = price_local_savings(
        retry_new_prompt,
        retry_cached,
        retry_comp,
        in_rate,
        out_rate,
    );

    let (cloud_spend_usd, escalation_spend_usd) = match cloud_spend_override {
        Some(pair) => pair,
        None => {
            let cloud_cached = t.cloud_cached.min(t.cloud_tokens_in.max(0));
            let cloud_new_in = (t.cloud_tokens_in - cloud_cached).max(0);
            let cloud_usd = price_local_savings(
                cloud_new_in,
                cloud_cached,
                t.cloud_tokens_out,
                in_rate,
                out_rate,
            );
            let esc_cached = t.escalation_cached.min(t.escalation_tokens_in.max(0));
            let esc_new_in = (t.escalation_tokens_in - esc_cached).max(0);
            let esc_usd = price_local_savings(
                esc_new_in,
                esc_cached,
                t.escalation_tokens_out,
                in_rate,
                out_rate,
            );
            (cloud_usd, esc_usd)
        }
    };

    let net_saved_usd = first_pass_saved - cloud_spend_usd;
    // Retry ratio is over non-benchmark local work only.
    let total_local = fp_req + retry_req;
    let bench_cached = t.benchmark_cached.min(t.benchmark_prompt.max(0));
    let bench_new_prompt = (t.benchmark_prompt - bench_cached).max(0);
    let benchmark_usd = price_local_savings(
        bench_new_prompt,
        bench_cached,
        t.benchmark_completion,
        in_rate,
        out_rate,
    );
    let retry_ratio = if total_local > 0 {
        retry_req as f64 / total_local as f64
    } else {
        0.0
    };
    let retry_pct = retry_ratio * 100.0;

    json!({
        "prompt_tokens": t.prompt,
        "completion_tokens": t.completion,
        "new_prompt_tokens": new_prompt,
        "cached_prompt_tokens": cached,
        "first_pass_requests": fp_req,
        "first_pass_prompt_tokens": fp_prompt,
        "first_pass_completion_tokens": fp_comp,
        "retry_requests": retry_req,
        "retry_prompt_tokens": retry_prompt,
        "retry_completion_tokens": retry_comp,
        "retry_ratio": round3(retry_ratio),
        "retry_pct": round1(retry_pct),
        "avg_tok_s": round2(avg_tok_s),
        "warm_hit_pct": round1(warm_hit_pct),
        "est_cloud_saved_usd": round4(first_pass_saved),
        "est_first_pass_saved_usd": round4(first_pass_saved),
        "est_gross_cloud_saved_usd": round4(first_pass_saved),
        "est_retry_churn_usd": round4(retry_churn_usd),
        "benchmark_requests": t.benchmark_requests,
        "benchmark_prompt_tokens": t.benchmark_prompt,
        "benchmark_completion_tokens": t.benchmark_completion,
        "benchmark_tokens": t.benchmark_prompt + t.benchmark_completion,
        "est_benchmark_usd": round4(benchmark_usd),
        "benchmark_note": "benchmark traffic is counted in usage totals and power cost, not in savings or retry stats",
        "est_cloud_spend_usd": round4(cloud_spend_usd),
        "est_escalation_spend_usd": round4(escalation_spend_usd),
        "est_net_saved_usd": round4(net_saved_usd),
        "savings_basis": "gross_upper_bound_first_pass",
        "is_estimate": true,
        "cloud_requests": t.cloud_requests,
        "cloud_tokens_in": t.cloud_tokens_in,
        "cloud_tokens_out": t.cloud_tokens_out,
        "cloud_cached_tokens": t.cloud_cached,
        "escalation_requests": t.escalation_requests,
        "escalation_tokens_in": t.escalation_tokens_in,
        "escalation_tokens_out": t.escalation_tokens_out,
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1_000.0).round() / 1_000.0
}

pub fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub(super) fn build_report(
    conn: &Connection,
    state_dir: Option<&Path>,
    key: &str,
    since: Option<&str>,
    in_rate: f64,
    out_rate: f64,
) -> Value {
    let (where_sql, args): (&str, Vec<String>) = match since {
        Some(s) => (" AND ts >= ?", vec![s.to_string()]),
        None => ("", vec![]),
    };
    let local_sql = format!(
        "SELECT COUNT(*) FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){}",
        where_sql
    );
    let skipped_sql = format!(
        "SELECT COUNT(*) FROM usage WHERE kind = 'skip'{}",
        where_sql
    );
    let loop_aborted_sql = format!(
        "SELECT COUNT(*) FROM usage WHERE kind = 'local' AND outcome = 'loop_aborted'{}",
        where_sql
    );
    let loop_by_model_sql = format!(
        "SELECT COALESCE(model, 'unknown'), COUNT(*) FROM usage \
         WHERE kind = 'local' AND outcome = 'loop_aborted'{} GROUP BY 1 ORDER BY 1",
        where_sql
    );
    let group_sql = format!(
        "SELECT {}, COUNT(*), SUM(prompt_tokens), SUM(completion_tokens), AVG(queue_ms), AVG(latency_ms) \
         FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){} GROUP BY 1 ORDER BY 1",
        key, where_sql
    );

    let local: i64 = conn
        .query_row(&local_sql, rusqlite::params_from_iter(args.iter()), |r| {
            r.get(0)
        })
        .unwrap_or(0);
    let skipped: i64 = conn
        .query_row(&skipped_sql, rusqlite::params_from_iter(args.iter()), |r| {
            r.get(0)
        })
        .unwrap_or(0);
    let loop_aborted: i64 = conn
        .query_row(
            &loop_aborted_sql,
            rusqlite::params_from_iter(args.iter()),
            |r| r.get(0),
        )
        .unwrap_or(0);
    let mut loop_aborted_by_model = serde_json::Map::new();
    if loop_aborted > 0 {
        if let Ok(mut stmt) = conn.prepare(&loop_by_model_sql) {
            if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            }) {
                for (m, count) in rows.filter_map(Result::ok) {
                    loop_aborted_by_model.insert(m, json!(count));
                }
            }
        }
    }

    let groups = match conn.prepare(&group_sql) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |row| {
                let key_val: Option<String> = row.get(0)?;
                let requests: i64 = row.get(1)?;
                let prompt: Option<i64> = row.get(2)?;
                let completion: Option<i64> = row.get(3)?;
                let avg_queue: Option<f64> = row.get(4)?;
                let avg_latency: Option<f64> = row.get(5)?;
                Ok((
                    key_val,
                    requests,
                    prompt,
                    completion,
                    avg_queue,
                    avg_latency,
                ))
            })
            .map(|rows| rows.filter_map(Result::ok).collect::<Vec<_>>())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let groups: Vec<Value> = groups
        .into_iter()
        .map(
            |(key_val, requests, prompt, completion, avg_queue, avg_latency)| {
                json!({
                    "key": key_val.map_or(Value::Null, Value::String),
                    "requests": requests,
                    "prompt_tokens": prompt.unwrap_or(0),
                    "completion_tokens": completion.unwrap_or(0),
                    "avg_queue_ms": python_round(avg_queue.unwrap_or(0.0)),
                    "avg_latency_ms": python_round(avg_latency.unwrap_or(0.0)),
                })
            },
        )
        .collect();

    let retry_expr = "(COALESCE(rounds, 1) > 1 OR COALESCE(is_retry, 0) = 1)";
    let bench_expr = crate::usage::BENCHMARK_SQL;
    let roi_sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0), \
         COALESCE(SUM(latency_ms), 0), \
         COALESCE(SUM(CASE WHEN queue_ms < 500 THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(cached_prompt_tokens), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND NOT {r} THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND NOT {r} THEN COALESCE(prompt_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND NOT {r} THEN COALESCE(cached_prompt_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND NOT {r} THEN COALESCE(completion_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND {r} THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND {r} THEN COALESCE(prompt_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND {r} THEN COALESCE(cached_prompt_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN NOT {b} AND {r} THEN COALESCE(completion_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {b} THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {b} THEN COALESCE(prompt_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {b} THEN COALESCE(cached_prompt_tokens, 0) ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN {b} THEN COALESCE(completion_tokens, 0) ELSE 0 END), 0) \
         FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){where_sql}",
        r = retry_expr,
        b = bench_expr,
    );
    let mut roi = conn
        .query_row(&roi_sql, rusqlite::params_from_iter(args.iter()), |row| {
            Ok(RoiTotals {
                ok: row.get(0)?,
                prompt: row.get(1)?,
                completion: row.get(2)?,
                latency_ms: row.get(3)?,
                warm: row.get(4)?,
                cached: row.get(5)?,
                first_pass_requests: row.get(6)?,
                first_pass_prompt: row.get(7)?,
                first_pass_cached: row.get(8)?,
                first_pass_completion: row.get(9)?,
                retry_requests: row.get(10)?,
                retry_prompt: row.get(11)?,
                retry_cached: row.get(12)?,
                retry_completion: row.get(13)?,
                benchmark_requests: row.get(14)?,
                benchmark_prompt: row.get(15)?,
                benchmark_cached: row.get(16)?,
                benchmark_completion: row.get(17)?,
                ..Default::default()
            })
        })
        .unwrap_or_default();
    roi.cached = roi.cached.min(roi.prompt.max(0));
    let cloud = query_cloud_totals(conn, since);
    roi.cloud_requests = cloud.requests;
    roi.cloud_tokens_in = cloud.tokens_in;
    roi.cloud_tokens_out = cloud.tokens_out;
    roi.cloud_cached = cloud.cached;
    roi.escalation_requests = cloud.escalation_requests;
    roi.escalation_tokens_in = cloud.escalation_tokens_in;
    roi.escalation_tokens_out = cloud.escalation_tokens_out;
    roi.escalation_cached = cloud.escalation_cached;

    let cloud_spend = (cloud.requests > 0)
        .then(|| query_cloud_spend_usd(conn, since, state_dir, in_rate, out_rate));

    let total = local + skipped;
    let actor_breakdown = crate::usage_actors::query_actor_breakdown(conn, since);
    let mut report = json!({
        "local_requests": local,
        "skipped": skipped,
        "local_ratio": if total > 0 { local as f64 / total as f64 } else { 0.0 },
        "loop_aborted": loop_aborted,
        "loop_aborted_by_model": loop_aborted_by_model,
        "actor_breakdown": actor_breakdown,
        "groups": groups,
    });
    merge_roi(&mut report, &roi, in_rate, out_rate, cloud_spend);
    if let Some(dir) = state_dir {
        let ecfg = crate::energy::load_config(Some(&dir.join("config.json")));
        let since_epoch = since.and_then(clock::parse_since).map(|f| f as i64);
        let now = crate::energy::now_epoch();
        if let Some((kwh, power_cost)) =
            crate::energy::power_cost_for_window(conn, &ecfg, since_epoch, now)
        {
            let net_saved = report["est_net_saved_usd"].as_f64().unwrap_or(0.0);
            if let Some(obj) = report.as_object_mut() {
                obj.insert("energy_kwh".to_string(), json!(round4(kwh)));
                obj.insert(
                    "cost_per_kwh".to_string(),
                    json!(ecfg.cost_per_kwh.unwrap_or(0.0)),
                );
                obj.insert("electricity_currency".to_string(), json!(ecfg.currency));
                obj.insert(
                    "est_electricity_cost_usd".to_string(),
                    json!(round4(power_cost)),
                );
                obj.insert(
                    "est_net_after_power_usd".to_string(),
                    json!(round4(net_saved - power_cost)),
                );
            }
        }
    }
    report
}

/// Copy the ROI fields into an existing report object (additive only).
pub(super) fn merge_roi(
    report: &mut Value,
    roi: &RoiTotals,
    in_rate: f64,
    out_rate: f64,
    cloud_spend_override: Option<(f64, f64)>,
) {
    let fields = roi_fields_with_cloud_spend(roi, in_rate, out_rate, cloud_spend_override);
    if let (Some(dst), Some(src)) = (report.as_object_mut(), fields.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
}

pub(super) fn empty_report(local: i64, skipped: i64) -> Value {
    let total = local + skipped;
    let mut report = json!({
        "local_requests": local,
        "skipped": skipped,
        "local_ratio": if total > 0 { local as f64 / total as f64 } else { 0.0 },
        "loop_aborted": 0,
        "loop_aborted_by_model": {},
        "actor_breakdown": crate::usage_actors::empty_actor_breakdown(),
        "groups": [],
    });
    merge_roi(&mut report, &RoiTotals::default(), 0.0, 0.0, None);
    report
}

/// Python's round(): ties round to the nearest even integer, not away from
/// zero like f64::round. AVG values are non-negative here.
pub(super) fn python_round(value: f64) -> i64 {
    let frac = value.fract();
    if (frac - 0.5).abs() < f64::EPSILON {
        let floor = value.floor();
        if (floor / 2.0).fract().abs() < f64::EPSILON {
            floor as i64
        } else {
            (floor + 1.0) as i64
        }
    } else {
        value.round() as i64
    }
}

/// Import a legacy usage.jsonl once, then rename it to usage.jsonl.imported.
/// Lines that cannot be parsed (or lack a usable ts) are skipped.
pub(super) fn import_jsonl(conn: &Connection, state_dir: &Path) {
    let src = state_dir.join("usage.jsonl");
    if !src.exists() {
        return;
    }
    let text = match std::fs::read_to_string(&src) {
        Ok(t) => t,
        Err(_) => return,
    };
    let mut rows: Vec<UsageRecord> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(obj) = value.as_object() else {
            continue;
        };
        let mut record = UsageRecord::default();
        // ts is required and must parse; Python skips the line otherwise.
        let ts_raw = obj.get("ts").and_then(Value::as_str);
        record.ts = ts_raw.and_then(clock::normalize_ts);
        if record.ts.is_none() {
            continue;
        }
        record.kind = match obj.get("kind").and_then(Value::as_str) {
            Some(k) => k.to_string(),
            None => {
                if obj.get("local").and_then(Value::as_bool) == Some(false) {
                    "skip".to_string()
                } else {
                    "local".to_string()
                }
            }
        };
        record.agent = obj.get("agent").and_then(Value::as_str).map(str::to_string);
        record.tag = obj.get("tag").and_then(Value::as_str).map(str::to_string);
        record.model = obj.get("model").and_then(Value::as_str).map(str::to_string);
        record.reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        record.latency_ms = obj.get("latency_ms").and_then(Value::as_i64);
        if record.latency_ms.is_none() {
            if let Some(seconds) = obj.get("seconds").and_then(Value::as_f64) {
                record.latency_ms = Some((seconds * 1000.0) as i64);
            }
        }
        rows.push(record);
    }
    for record in &rows {
        let _ = super::insert_record(conn, record);
    }
    // os.replace semantics: overwrite any existing target.
    let _ = std::fs::rename(&src, state_dir.join("usage.jsonl.imported"));
}
