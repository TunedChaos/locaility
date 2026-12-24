// gateway/src/usage_roi.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! ROI estimation, usage report aggregation, and legacy JSONL import for `crate::usage`.

use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::clock;

use super::{UsageRecord, COLUMNS};

/// Token/latency totals over ok local rows, feeding the ROI estimates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoiTotals {
    pub ok: i64,
    pub prompt: i64,
    pub completion: i64,
    pub latency_ms: i64,
    pub warm: i64,
    /// Prompt tokens served from the backend prompt cache (issue #18).
    pub cached: i64,
    /// Recorded cloud-side usage rows (issue #18), for the dashboard's
    /// "cloud tokens alongside local tokens" figures.
    pub cloud_requests: i64,
    pub cloud_tokens_in: i64,
    pub cloud_tokens_out: i64,
    pub cloud_cached: i64,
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
/// est_cloud_saved_usd prices cached prompt tokens at 10% of the input rate
/// and is always an estimate (is_estimate: true).
pub fn roi_fields(t: &RoiTotals, in_rate: f64, out_rate: f64) -> Value {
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
    let saved = price_local_savings(new_prompt, cached, t.completion, in_rate, out_rate);
    json!({
        "prompt_tokens": t.prompt,
        "completion_tokens": t.completion,
        "new_prompt_tokens": new_prompt,
        "cached_prompt_tokens": cached,
        "avg_tok_s": round2(avg_tok_s),
        "warm_hit_pct": round1(warm_hit_pct),
        "est_cloud_saved_usd": round4(saved),
        "is_estimate": true,
        "cloud_requests": t.cloud_requests,
        "cloud_tokens_in": t.cloud_tokens_in,
        "cloud_tokens_out": t.cloud_tokens_out,
        "cloud_cached_tokens": t.cloud_cached,
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub(crate) fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

pub(super) fn build_report(
    conn: &Connection,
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

    let roi_sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0), \
         COALESCE(SUM(latency_ms), 0), \
         COALESCE(SUM(CASE WHEN queue_ms < 500 THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(cached_prompt_tokens), 0) \
         FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){}",
        where_sql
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
                ..Default::default()
            })
        })
        .unwrap_or_default();
    roi.cached = roi.cached.min(roi.prompt.max(0));
    let cloud_sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0), \
         COALESCE(SUM(cached_tokens), 0) FROM cloud_usage WHERE 1=1{}",
        where_sql
    );
    if let Ok(row) = conn.query_row(&cloud_sql, rusqlite::params_from_iter(args.iter()), |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    }) {
        roi.cloud_requests = row.0;
        roi.cloud_tokens_in = row.1;
        roi.cloud_tokens_out = row.2;
        roi.cloud_cached = row.3;
    }

    let total = local + skipped;
    let mut report = json!({
        "local_requests": local,
        "skipped": skipped,
        "local_ratio": if total > 0 { local as f64 / total as f64 } else { 0.0 },
        "groups": groups,
    });
    merge_roi(&mut report, &roi, in_rate, out_rate);
    report
}

/// Copy the ROI fields into an existing report object (additive only).
pub(super) fn merge_roi(report: &mut Value, roi: &RoiTotals, in_rate: f64, out_rate: f64) {
    let fields = roi_fields(roi, in_rate, out_rate);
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
        "groups": [],
    });
    merge_roi(&mut report, &RoiTotals::default(), 0.0, 0.0);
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
    let placeholders = vec!["?"; 20].join(", ");
    let sql = format!("INSERT INTO usage ({}) VALUES ({})", COLUMNS, placeholders);
    for record in &rows {
        let ts = record.ts.clone().unwrap_or_default();
        let kind = if record.kind == "skip" {
            "skip"
        } else {
            "local"
        };
        let agent = match record.agent.as_deref() {
            Some(a) if !a.is_empty() => a.to_string(),
            _ => "unknown".to_string(),
        };
        let _ = conn.execute(
            &sql,
            params![
                ts,
                kind,
                agent,
                record.tag.as_deref(),
                record.model.as_deref(),
                record.slot.as_deref(),
                record.endpoint.as_deref(),
                record.status,
                record.outcome.as_deref(),
                record.prompt_tokens,
                record.completion_tokens,
                record.queue_ms,
                record.latency_ms,
                record.stream as i64,
                record.reason.as_deref(),
                record.ttft_ms,
                record.rounds,
                record.task_id.as_deref(),
                record.clean_first_pass,
                record.cached_prompt_tokens,
            ],
        );
    }
    // os.replace semantics: overwrite any existing target.
    let _ = std::fs::rename(&src, state_dir.join("usage.jsonl.imported"));
}
