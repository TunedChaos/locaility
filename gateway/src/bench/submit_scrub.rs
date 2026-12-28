// gateway/src/bench/submit_scrub.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Numbers-only benchmark run scrubber for `locaility bench submit`.

use serde_json::{json, Value};

use crate::clock;
use crate::kit;
use crate::model_display::sanitize_source_str;

pub const CANONICAL_AB_TASKS_SHA256: &str =
    "7c137ebd0a95e339dcc0757461de4683777b26acd12c8e69229c97760f3612c8";

fn slugify(raw: &str, max_len: usize) -> String {
    let cleaned = sanitize_source_str(raw).unwrap_or_else(|| raw.to_string());
    let mut out = String::new();
    for ch in cleaned.to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            if !(ch == '.' && out.ends_with('.')) {
                out.push(ch);
            }
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out
        .trim_matches(|c| matches!(c, '-' | '.' | '_'))
        .to_string();
    if trimmed.len() >= 2 {
        trimmed
    } else {
        "model-run".to_string()
    }
}

fn round1(v: f64) -> f64 {
    if v.is_finite() {
        (v * 10.0).round() / 10.0
    } else {
        0.0
    }
}

fn round6(v: f64) -> f64 {
    if v.is_finite() {
        (v * 1_000_000.0).round() / 1_000_000.0
    } else {
        0.0
    }
}

fn u64_field(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_f64().map(|f| f.max(0.0).round() as u64))
        })
        .unwrap_or(0)
}

fn f64_field(v: &Value, key: &str) -> f64 {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite() && *f >= 0.0)
        .unwrap_or(0.0)
}

/// Scrub a raw benchmark report (either a single model entry or a multi-model
/// `cloud-comparison-*.json` report) into a strict numbers-only v1 run document.
pub fn build_scrubbed_run(
    raw: &Value,
    model_filter: Option<&str>,
    suite_version: &str,
    quant_override: Option<&str>,
    posture: &str,
    hardware_bracket: &str,
) -> Result<(String, Value), String> {
    if !matches!(posture, "off" | "eco" | "balanced" | "quality") {
        return Err(format!(
            "invalid posture '{posture}' (expected off|eco|balanced|quality)"
        ));
    }

    let entry = if let Some(models) = raw.get("models").and_then(Value::as_array) {
        if models.is_empty() {
            return Err("report has an empty models array".to_string());
        }
        if let Some(wanted) = model_filter {
            models
                .iter()
                .find(|m| {
                    m.get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
                })
                .ok_or_else(|| format!("model '{wanted}' not found in report"))?
        } else if models.len() == 1 {
            &models[0]
        } else {
            return Err(format!(
                "report contains {} models; pass --model <NAME> to select one",
                models.len()
            ));
        }
    } else {
        raw
    };

    let raw_model = entry
        .get("model")
        .or_else(|| entry.get("model_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| "missing model name in benchmark report".to_string())?;
    let sanitized_model = sanitize_source_str(raw_model)
        .unwrap_or_else(|| raw_model.to_string())
        .to_ascii_lowercase();
    let model_slug = slugify(&sanitized_model, 48);

    let kind = entry
        .get("arm")
        .or_else(|| entry.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_ascii_lowercase();
    if !matches!(kind.as_str(), "local" | "cloud" | "hybrid") {
        return Err(format!("unsupported benchmark kind '{kind}'"));
    }

    let provider = entry
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or(if kind == "cloud" {
            "openrouter"
        } else {
            "local"
        })
        .to_ascii_lowercase();

    let measured_date = raw
        .get("measured_date")
        .or_else(|| entry.get("measured_date"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-')
        .map(str::to_string)
        .unwrap_or_else(clock::utc_today_iso);

    let locaility_version = raw
        .get("locaility_version")
        .or_else(|| entry.get("locaility_version"))
        .and_then(Value::as_str)
        .unwrap_or(kit::VERSION);

    let tasks_sha256 = raw
        .get("tasks_sha256")
        .or_else(|| entry.get("tasks_sha256"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| CANONICAL_AB_TASKS_SHA256.to_string());

    let raw_tasks = entry
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing tasks array in benchmark report".to_string())?;
    if raw_tasks.is_empty() {
        return Err("benchmark report has zero tasks".to_string());
    }

    let mut tasks = Vec::with_capacity(raw_tasks.len());
    let mut routine_passed: u64 = 0;
    let mut routine_total: u64 = 0;
    let mut hard_passed: u64 = 0;
    let mut hard_total: u64 = 0;
    let mut first_pass_passed: u64 = 0;
    let mut escalated_count: u64 = 0;

    for t in raw_tasks {
        let id = t
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "task entry missing id".to_string())?;
        let tier = t.get("tier").and_then(Value::as_str).unwrap_or("routine");
        let passed = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let fp = t
            .get("passed_first_pass")
            .and_then(Value::as_bool)
            .unwrap_or(passed);
        let esc = t.get("escalated").and_then(Value::as_bool).unwrap_or(false);
        let rounds = u64_field(t, "rounds").clamp(1, 10);
        let ttft_ms = round1(f64_field(t, "ttft_ms"));
        let wall_ms = u64_field(t, "wall_ms");
        let tokens_out = t
            .get("tokens_out")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                u64_field(t, "local_fp_out")
                    + u64_field(t, "local_retry_out")
                    + u64_field(t, "cloud_out")
            });
        let tokens_thinking = t
            .get("tokens_thinking")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                u64_field(t, "local_fp_thinking")
                    + u64_field(t, "local_retry_thinking")
                    + u64_field(t, "cloud_thinking")
            });
        let cost_usd = if kind == "local" {
            0.0
        } else {
            round6(f64_field(t, "cost_usd"))
        };

        if tier == "hard" {
            hard_total += 1;
            if passed {
                hard_passed += 1;
            }
        } else {
            routine_total += 1;
            if passed {
                routine_passed += 1;
            }
        }
        if fp {
            first_pass_passed += 1;
        }
        if esc {
            escalated_count += 1;
        }

        tasks.push(json!({
            "id": id,
            "tier": if tier == "hard" { "hard" } else { "routine" },
            "passed": passed,
            "passed_first_pass": fp,
            "escalated": esc,
            "rounds": rounds,
            "ttft_ms": ttft_ms,
            "wall_ms": wall_ms,
            "tokens_out": tokens_out,
            "tokens_thinking": tokens_thinking,
            "cost_usd": cost_usd,
        }));
    }

    let s = entry.get("summary").unwrap_or(&Value::Null);
    let tokens_in = u64_field(s, "tokens_in");
    let tokens_visible = u64_field(s, "tokens_visible");
    let tokens_thinking = u64_field(s, "tokens_thinking");
    let tokens_out_total = u64_field(s, "tokens_out_total").max(tokens_visible + tokens_thinking);
    let total_cost_usd = if kind == "local" {
        0.0
    } else {
        round6(f64_field(s, "total_cost_usd"))
    };

    let eff_bracket = if kind == "cloud" {
        "cloud"
    } else {
        hardware_bracket
    };
    let quant = quant_override.map(str::to_string).unwrap_or_else(|| {
        if kind == "cloud" {
            "cloud".to_string()
        } else {
            "Q4_K_M".to_string()
        }
    });
    let run_id = slugify(&format!("{measured_date}-{model_slug}-{eff_bracket}"), 72);

    let effort_raw = entry
        .get("effort_effective")
        .or_else(|| entry.get("reasoning_effort"))
        .and_then(Value::as_str)
        .unwrap_or(if kind == "local" { "local" } else { "medium" });
    let reasoning_effort = match effort_raw {
        "none" | "minimal" | "low" | "medium" | "high" | "local" | "default" => effort_raw,
        _ => "medium",
    };

    let mut doc = json!({
        "schema_version": 1,
        "run_id": run_id,
        "suite_version": suite_version,
        "tasks_sha256": tasks_sha256,
        "measured_date": measured_date,
        "locaility_version": locaility_version,
        "kind": kind,
        "model_id": sanitized_model,
        "quantization": quant,
        "provider": provider,
        "posture": posture,
        "reasoning_effort": reasoning_effort,
        "max_tokens": u64_field(entry, "max_tokens").clamp(64, 131_072).max(4096),
        "max_rounds": u64_field(entry, "max_rounds").clamp(1, 10),
        "thinking_model": tokens_thinking > 0,
        "hardware_bracket": eff_bracket,
        "backend": if kind == "cloud" { "cloud" } else { "vulkan" },
        "runtime": if kind == "cloud" { "cloud" } else { "llamacpp" },
        "verified_maintainer": false,
        "summary": {
            "routine_passed": routine_passed,
            "routine_total": routine_total,
            "hard_passed": hard_passed,
            "hard_total": hard_total,
            "first_pass_passed": first_pass_passed,
            "escalated_count": escalated_count,
            "median_ttft_ms": round1(f64_field(s, "median_ttft_ms")),
            "median_ttft_visible_ms": round1(f64_field(s, "median_ttft_visible_ms")),
            "median_eff_tok_per_sec": round1(f64_field(s, "median_eff_tok_per_sec")),
            "median_overall_tok_per_sec": round1(f64_field(s, "median_overall_tok_per_sec")),
            "total_wall_ms": u64_field(s, "total_wall_ms"),
            "tokens_in": tokens_in,
            "tokens_out_total": tokens_out_total,
            "tokens_visible": tokens_visible,
            "tokens_thinking": tokens_thinking,
            "total_cost_usd": total_cost_usd,
        },
        "tasks": tasks,
    });

    if let (Some(obj), Some(ep)) = (
        doc.as_object_mut(),
        entry.get("escalate_provider").and_then(Value::as_str),
    ) {
        obj.insert(
            "escalate_provider".to_string(),
            json!(ep.to_ascii_lowercase()),
        );
    }
    if let (Some(obj), Some(em)) = (
        doc.as_object_mut(),
        entry.get("escalate_model").and_then(Value::as_str),
    ) {
        let clean_em = sanitize_source_str(em)
            .unwrap_or_else(|| em.to_string())
            .to_ascii_lowercase();
        obj.insert("escalate_model_id".to_string(), json!(clean_em));
    }

    let rel_path = format!("runs/{suite_version}/{kind}/{model_slug}/{run_id}.json");
    Ok((rel_path, doc))
}
