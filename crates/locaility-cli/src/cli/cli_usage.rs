// crates/locaility-cli/src/cli/cli_usage.rs
//! Native Rust `llm-ask skip`, `llm-ask cloud`, and `llm-ask usage` subcommands.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::clock;
use crate::usage::{CloudUsageRecord, UsageDb, UsageRecord};

const SKIP_REASONS: &[&str] = &[
    "trivial",
    "live-call",
    "voice",
    "current-facts",
    "model-unavailable",
    "other",
];

pub fn parse_since_spec(value: &str) -> Result<i64, String> {
    if value.len() < 2 {
        return Err(format!(
            "bad --since value '{value}' (use e.g. 30m, 12h, 7d, 2w)"
        ));
    }
    let (num_s, unit) = value.split_at(value.len() - 1);
    let n: i64 = num_s
        .parse()
        .map_err(|_| format!("bad --since value '{value}' (use e.g. 30m, 12h, 7d, 2w)"))?;
    let mult = match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 7 * 86_400,
        _ => {
            return Err(format!(
                "bad --since value '{value}' (use e.g. 30m, 12h, 7d, 2w)"
            ))
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok(now - n * mult)
}

pub fn cmd_skip(argv: &[String], db: &UsageDb) -> i32 {
    let mut agent = "unknown".to_string();
    let mut reason = "other".to_string();
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < argv.len() {
        let (key, inline) = match argv[i].split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (argv[i].as_str(), None),
        };
        let mut take = || -> Option<String> {
            if let Some(v) = inline.clone() {
                return Some(v);
            }
            if i + 1 < argv.len() {
                i += 1;
                return Some(argv[i].clone());
            }
            None
        };
        match key {
            "--agent" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    agent = v;
                }
            }
            "--reason" => {
                if let Some(v) = take().filter(|s| SKIP_REASONS.contains(&s.as_str())) {
                    reason = v;
                }
            }
            "--tag" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    tag = Some(v);
                }
            }
            _ => {}
        }
        i += 1;
    }
    let rec = UsageRecord {
        ts: Some(clock::utc_now_iso()),
        kind: "skip".to_string(),
        agent: Some(agent),
        tag,
        reason: Some(reason),
        ..UsageRecord::default()
    };
    let _ = db.append_sync(&rec);
    0
}

/// Parse a non-negative integer argument value.
fn parse_count(v: Option<String>) -> Option<i64> {
    v.and_then(|s| s.parse::<i64>().ok()).filter(|n| *n >= 0)
}

/// `llm-ask cloud` (issue #18): record cloud-side token usage for one task.
/// Mirrors the gateway's POST /admin/usage/cloud endpoint; writes straight to
/// the local usage database, like `llm-ask skip`.
pub fn cmd_cloud(argv: &[String], db: &UsageDb) -> i32 {
    let mut agent = "unknown".to_string();
    let mut task_id: Option<String> = None;
    let mut tokens_in: Option<i64> = None;
    let mut tokens_out: Option<i64> = None;
    let mut cached: i64 = 0;
    let mut model: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut escalation = false;
    let mut i = 0;
    while i < argv.len() {
        let (key, inline) = match argv[i].split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (argv[i].as_str(), None),
        };
        let mut take = || -> Option<String> {
            if let Some(v) = inline.clone() {
                return Some(v);
            }
            if i + 1 < argv.len() {
                i += 1;
                return Some(argv[i].clone());
            }
            None
        };
        match key {
            "--agent" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    agent = v;
                }
            }
            "--task-id" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    task_id = Some(v);
                }
            }
            "--tokens-in" => tokens_in = parse_count(take()),
            "--tokens-out" => tokens_out = parse_count(take()),
            "--cached" => {
                if let Some(v) = parse_count(take()) {
                    cached = v;
                }
            }
            "--model" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    model = Some(v);
                }
            }
            "--tag" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    tag = Some(v);
                }
            }
            "--reason" => {
                if let Some(v) = take().filter(|s| !s.is_empty()) {
                    reason = Some(v);
                }
            }
            "--escalation" => {
                escalation = true;
            }
            _ => {}
        }
        i += 1;
    }
    let (Some(task_id), Some(tokens_in), Some(tokens_out)) = (task_id, tokens_in, tokens_out)
    else {
        eprintln!("llm-ask cloud: --task-id, --tokens-in and --tokens-out are required");
        return 2;
    };
    let rec = CloudUsageRecord {
        ts: Some(clock::utc_now_iso()),
        agent: Some(agent),
        task_id: Some(task_id),
        model,
        tag,
        tokens_in,
        tokens_out,
        // Cached tokens are a subset of the input tokens; clamp to keep rows honest.
        cached_tokens: cached.min(tokens_in),
        reason,
        escalation,
    };
    let cloud_pref = crate::setup::enforce::pref_str(&db.state_dir, "cloud_fallback");
    if cloud_pref == "never" {
        eprintln!("llm-ask cloud: warning: preferences.cloud_fallback is never; this cloud use goes against the saved preference");
    }
    if !db.append_cloud_sync(&rec) {
        eprintln!("llm-ask cloud: could not record cloud usage");
        return 1;
    }
    0
}

fn print_table(head: &[&str], rows: Vec<Vec<String>>) {
    let mut all = vec![head.iter().map(|s| (*s).to_string()).collect::<Vec<_>>()];
    all.extend(rows);
    let widths: Vec<usize> = (0..head.len())
        .map(|col| all.iter().map(|r| r[col].len()).max().unwrap_or(0))
        .collect();
    for r in all {
        let line: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(col, val)| {
                if col == 0 {
                    format!("{:<width$}", val, width = widths[col])
                } else {
                    format!("{:>width$}", val, width = widths[col])
                }
            })
            .collect();
        println!("{}", line.join("  "));
    }
    println!();
}

struct UsageSummary {
    by_model: BTreeMap<String, (i64, i64, i64, f64)>,
    by_tag: BTreeMap<String, (i64, i64, i64, f64)>,
    local: i64,
    nonlocal: i64,
    agents: BTreeMap<String, (i64, i64)>,
    reasons: BTreeMap<String, i64>,
    roi: crate::usage::RoiTotals,
}

fn summarize_rows(rows: &[UsageRecord]) -> UsageSummary {
    let mut by_model: BTreeMap<String, (i64, i64, i64, f64)> = BTreeMap::new();
    let mut by_tag: BTreeMap<String, (i64, i64, i64, f64)> = BTreeMap::new();
    let mut agents: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut reasons: BTreeMap<String, i64> = BTreeMap::new();
    let (mut local, mut nonlocal) = (0_i64, 0_i64);
    let mut roi = crate::usage::RoiTotals::default();

    for r in rows {
        if r.kind == "local" && !matches!(r.outcome.as_deref(), None | Some("ok")) {
            continue;
        }
        let agent = r
            .agent
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string();
        let ag = agents.entry(agent).or_insert((0, 0));
        if r.kind == "local" {
            local += 1;
            ag.0 += 1;
            let pt = r.prompt_tokens.unwrap_or(0);
            let ct = r.completion_tokens.unwrap_or(0);
            let latency = r.latency_ms.unwrap_or(0);
            let secs = latency as f64 / 1000.0;
            let cached = r.cached_prompt_tokens.unwrap_or(0);
            roi.ok += 1;
            roi.prompt += pt;
            roi.completion += ct;
            roi.latency_ms += latency;
            roi.cached += cached;
            if crate::usage::is_benchmark_traffic(r.agent.as_deref(), r.task_id.as_deref()) {
                roi.benchmark_requests += 1;
                roi.benchmark_prompt += pt;
                roi.benchmark_cached += cached;
                roi.benchmark_completion += ct;
            } else if r.rounds.unwrap_or(1) > 1 || r.is_retry.unwrap_or(0) != 0 {
                roi.retry_requests += 1;
                roi.retry_prompt += pt;
                roi.retry_cached += cached;
                roi.retry_completion += ct;
            } else {
                roi.first_pass_requests += 1;
                roi.first_pass_prompt += pt;
                roi.first_pass_cached += cached;
                roi.first_pass_completion += ct;
            }
            if r.queue_ms.is_some_and(|q| q < 500) {
                roi.warm += 1;
            }
            for (map, key) in [
                (&mut by_model, r.model.as_deref().unwrap_or("?").to_string()),
                (
                    &mut by_tag,
                    r.tag.as_deref().unwrap_or("(none)").to_string(),
                ),
            ] {
                let e = map.entry(key).or_insert((0, 0, 0, 0.0));
                e.0 += 1;
                e.1 += pt;
                e.2 += ct;
                e.3 += secs;
            }
        } else {
            nonlocal += 1;
            ag.1 += 1;
            let reason = r.reason.as_deref().unwrap_or("other").to_string();
            *reasons.entry(reason).or_insert(0) += 1;
        }
    }
    UsageSummary {
        by_model,
        by_tag,
        local,
        nonlocal,
        agents,
        reasons,
        roi,
    }
}

pub fn cmd_usage(argv: &[String], db: &UsageDb) -> i32 {
    let mut since_str: Option<String> = None;
    let mut days: Option<i64> = None;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--since" if i + 1 < argv.len() => {
                since_str = Some(argv[i + 1].clone());
                i += 1;
            }
            "--days" if i + 1 < argv.len() => {
                let Ok(d) = argv[i + 1].parse::<i64>() else {
                    eprintln!("llm-ask: --days must be an integer");
                    return 2;
                };
                days = Some(d);
                i += 1;
            }
            other => {
                eprintln!("llm-ask: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days_eff = days.unwrap_or(7);
    let dcut = now - days_eff * 86_400;
    let mut cutoff = match since_str.as_deref() {
        Some(s) => match parse_since_spec(s) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("llm-ask: {e}");
                return 2;
            }
        },
        None => None,
    };
    if days.is_some() && cutoff.is_none_or(|c| dcut > c) {
        cutoff = Some(dcut);
    }
    let summary = summarize_rows(&db.raw_rows_since(cutoff));
    if summary.by_model.is_empty() {
        println!("no local usage in that period\n");
    }
    for (title, groups) in [("model", &summary.by_model), ("tag", &summary.by_tag)] {
        if !groups.is_empty() {
            let rows = groups
                .iter()
                .map(|(k, v)| {
                    vec![
                        k.clone(),
                        v.0.to_string(),
                        v.1.to_string(),
                        v.2.to_string(),
                        format!("{:.1}", v.3),
                    ]
                })
                .collect();
            print_table(&[title, "calls", "prompt", "completion", "seconds"], rows);
        }
    }
    let window_rows = db.raw_rows_since(Some(dcut));
    let (parent_slice, subagent_slice) =
        crate::usage_actors::summarize_records_actors(&window_rows);
    let mut window = summarize_rows(&window_rows);
    let cloud = db.cloud_totals_since(Some(dcut));
    window.roi.cloud_requests = cloud.requests;
    window.roi.cloud_tokens_in = cloud.tokens_in;
    window.roi.cloud_tokens_out = cloud.tokens_out;
    window.roi.cloud_cached = cloud.cached;
    window.roi.escalation_requests = cloud.escalation_requests;
    window.roi.escalation_tokens_in = cloud.escalation_tokens_in;
    window.roi.escalation_tokens_out = cloud.escalation_tokens_out;
    window.roi.escalation_cached = cloud.escalation_cached;
    let total = window.local + window.nonlocal;
    let share = if total > 0 {
        100.0 * window.local as f64 / total as f64
    } else {
        0.0
    };
    println!("Local vs non-local (last {days_eff} days):");
    println!(
        "local calls {}, non-local (skipped) {}, local share {share:.1}%",
        window.local, window.nonlocal
    );
    println!(
        "parent vs subagents: parent {} local / {} skipped ({:.1}%), subagents {} local / {} skipped ({:.1}%)\n",
        parent_slice.local_requests,
        parent_slice.skipped,
        parent_slice.local_ratio() * 100.0,
        subagent_slice.local_requests,
        subagent_slice.skipped,
        subagent_slice.local_ratio() * 100.0,
    );
    let gw = crate::config::GatewayConfig::default();
    let cloud_spend = (cloud.requests > 0).then(|| {
        db.cloud_spend_since(
            Some(dcut),
            gw.cloud_input_usd_per_1m,
            gw.cloud_output_usd_per_1m,
        )
    });
    let roi = crate::usage::roi_fields_with_cloud_spend(
        &window.roi,
        gw.cloud_input_usd_per_1m,
        gw.cloud_output_usd_per_1m,
        cloud_spend,
    );
    println!(
        "Estimated gross cloud saved (upper bound, first-pass only, last {days_eff} days): ${:.4} at {:.1}/{:.1} USD per 1M in/out tokens, net est. ${:.4}, cloud spend ${:.4} ({} escalations), retry ratio {:.1}% ({} retries, ${:.4} churn), local avg {:.1} tok/s, {:.0}% warm-hit",
        roi["est_cloud_saved_usd"].as_f64().unwrap_or(0.0),
        gw.cloud_input_usd_per_1m,
        gw.cloud_output_usd_per_1m,
        roi["est_net_saved_usd"].as_f64().unwrap_or(0.0),
        roi["est_cloud_spend_usd"].as_f64().unwrap_or(0.0),
        roi["escalation_requests"].as_i64().unwrap_or(0),
        roi["retry_pct"].as_f64().unwrap_or(0.0),
        roi["retry_requests"].as_i64().unwrap_or(0),
        roi["est_retry_churn_usd"].as_f64().unwrap_or(0.0),
        roi["avg_tok_s"].as_f64().unwrap_or(0.0),
        roi["warm_hit_pct"].as_f64().unwrap_or(0.0),
    );
    println!(
        "benchmarks: {} requests, ${:.4} at cloud rates (not counted)",
        roi["benchmark_requests"].as_i64().unwrap_or(0),
        roi["est_benchmark_usd"].as_f64().unwrap_or(0.0),
    );
    println!();
    if !window.agents.is_empty() {
        let rows = window
            .agents
            .iter()
            .map(|(a, v)| vec![a.clone(), v.0.to_string(), v.1.to_string()])
            .collect();
        print_table(&["agent", "local", "non-local"], rows);
    }
    if !window.reasons.is_empty() {
        let mut items: Vec<_> = window.reasons.into_iter().collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let rows = items
            .into_iter()
            .map(|(k, v)| vec![k, v.to_string()])
            .collect();
        print_table(&["skip reason", "count"], rows);
    }
    println!("(local counts are model calls made through llm-ask or the gateway; non-local counts are logged skips)");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn skip_and_usage_roundtrip_in_temp_db() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-rust-usage-test");
        let db = UsageDb::new(&dir).unwrap();
        assert_eq!(
            cmd_skip(
                &["--agent", "tester", "--reason", "trivial", "--tag", "smoke"].map(str::to_string),
                &db
            ),
            0
        );
        let rows = db.raw_rows_since(None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "skip");
        assert_eq!(rows[0].agent.as_deref(), Some("tester"));
        assert_eq!(rows[0].reason.as_deref(), Some("trivial"));
        assert_eq!(cmd_usage(&["--days".into(), "7".into()], &db), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_since_units() {
        assert!(parse_since_spec("7d").is_ok());
        assert!(parse_since_spec("30m").is_ok());
        assert!(parse_since_spec("bad").is_err());
    }

    #[test]
    fn summarize_rows_tracks_roi_totals() {
        let rows = vec![
            UsageRecord {
                kind: "local".into(),
                outcome: Some("ok".into()),
                prompt_tokens: Some(10),
                completion_tokens: Some(5),
                queue_ms: Some(100),
                latency_ms: Some(500),
                ..Default::default()
            },
            UsageRecord {
                kind: "local".into(),
                outcome: None,
                prompt_tokens: Some(4),
                completion_tokens: Some(1),
                queue_ms: Some(900),
                latency_ms: Some(250),
                ..Default::default()
            },
            UsageRecord {
                kind: "local".into(),
                outcome: Some("backend_error".into()),
                prompt_tokens: Some(99),
                completion_tokens: Some(99),
                latency_ms: Some(5000),
                ..Default::default()
            },
            UsageRecord {
                kind: "skip".into(),
                reason: Some("trivial".into()),
                ..Default::default()
            },
        ];
        let s = summarize_rows(&rows);
        assert_eq!(s.roi.ok, 2);
        assert_eq!(s.roi.prompt, 14);
        assert_eq!(s.roi.completion, 6);
        assert_eq!(s.roi.latency_ms, 750);
        assert_eq!(s.roi.warm, 1);
    }
}
