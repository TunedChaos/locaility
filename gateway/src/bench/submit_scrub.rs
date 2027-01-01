// gateway/src/bench/submit_scrub.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Numbers-only benchmark run scrubber and schema validator for `locaility bench submit`.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::clock;
use crate::kit;
use crate::model_display::sanitize_source_str;

pub const CANONICAL_AB_TASKS_SHA256: &str =
    "7c137ebd0a95e339dcc0757461de4683777b26acd12c8e69229c97760f3612c8";

/// Return `(tasks_sha256, default_facet)` for known deterministic benchmark suites.
pub fn canonical_suite_meta(suite_version: &str) -> (&'static str, Option<&'static str>) {
    const TABLE: &[(&str, &str, &str)] = &[
        (
            "openusd-3d-v1",
            "1a0d541c6ef7a5c8bb5d28e23b9e0ca5306e846ae6e1707d72bc53dd31c081f4",
            "spatial-3d/scene/openusd",
        ),
        (
            "gui-control-v1",
            "76e68621962050486e45ba9adb6f411c7d23c4a2b32ad6eddaa322fe40634d51",
            "control/gui/desktop",
        ),
        (
            "vector-2d-v1",
            "cc4062bb2c7e2d45a0865a57cebf4b913f6b3eafa0140d75adf0a53f8e6dbf90",
            "art-2d/vector/svg",
        ),
        (
            "analytics-v1",
            "1684ab7852e7998e9522c18110a71303fc0fbce0616b1ba4c780ba9a5a6f02c8",
            "analytics/data/statistics",
        ),
        (
            "accounting-v1",
            "61a2e28b1fac9b5b38e4e438caa5d0b39362b099170df3e3a2edc7d03a47737c",
            "business/accounting/reconciliation",
        ),
        (
            "code-rust-v1",
            "cdb1fe59c8361f57c4826040fdaae32894f8373d92ece9ebaf6bc342cfb285ba",
            "code/systems/rust",
        ),
        (
            "code-typescript-v1",
            "5bcbf37683e1c1a35023a8e7119cf563e2ec69add0834a765345f093f3d3a95d",
            "code/web/typescript",
        ),
        (
            "research-synthesis-v1",
            "b1a1bf5da55a3d31c59dcbf38bbb38d8b5863fe54d429695eebcd9d23b7f935d",
            "research/synthesis/literature",
        ),
        (
            "vision-vqa-v1",
            "28ea7a349ac485e657c041311d00df6567ff8964a33d39750ffefb864fb88940",
            "vision/understanding/vqa",
        ),
        (
            "audio-speech-v1",
            "c39099b1f8d9490ab3a1e33b12dad423ef80a7d84e784cdfb9e5711765dc92e7",
            "audio/speech/stt",
        ),
        (
            "audio-stt-v1",
            "4fd2361f0e38c2b9358c09ea38a5e0ef5a730b78a4e935f39dc20f22a09b3f11",
            "audio/speech/stt",
        ),
        (
            "audio-tts-v1",
            "9d771a83e0c259b201948cf94c1258e9b71e1650f2964018b3c4602875e3c1a2",
            "audio/speech/tts",
        ),
        (
            "image-gen-v1",
            "6e19b385a204d912f7384c05e82a16b30f92c8415d07a39b4816c2f05e9a37d4",
            "art-2d/raster/illustration",
        ),
        (
            "dcc-3d-v1",
            "fd6e23e38406010184e3e60f21945fb5ec72a61277cf153a616beb6fb770e148",
            "spatial-3d/dcc",
        ),
        (
            "shaders-render-v1",
            "403cfaa08e29f2b0f7dd1b33e314f3410809a5e7b8cf3c914fe47f55cbb6eece",
            "spatial-3d/render/shaders",
        ),
        (
            "cad-eda-v1",
            "954bfcfb0962ccbe3ce49e23783557cee784868358ade5b0eb7414405af7120e",
            "engineering/cad/parametric",
        ),
        (
            "game-engines-v1",
            "bb159a58c6500bd7bffcfee00c8c9c5c7590aab5056021b5266120f00808bbee",
            "code/game",
        ),
        (
            "science-gis-quantum-v1",
            "2fe9cc61c982692707d08f62fd25b8075dd38efeb70f37ac654e723d15d15f4b",
            "research/science/domain",
        ),
        (
            "systems-security-re-v1",
            "fe492522f29d3ea301c4e5084b03b866ebca4d8ff4e24b1a8c232920c87b2116",
            "code/security/reverse-engineering",
        ),
        (
            "office-data-v1",
            "823df2d5034b0b43f640ddc11e8eb0c920d5ab903accd1c7e05c03536cddfaf9",
            "office/document/automation",
        ),
    ];
    TABLE
        .iter()
        .find(|(id, _, _)| *id == suite_version)
        .map_or((CANONICAL_AB_TASKS_SHA256, None), |(_, sha, facet)| {
            (*sha, Some(*facet))
        })
}

const ALLOWED_PROVIDERS: &[&str] = &[
    "local",
    "anthropic",
    "openai",
    "gemini",
    "openrouter",
    "deepseek",
    "mistral",
    "xai",
    "cohere",
    "groq",
    "together",
    "fireworks",
    "bedrock",
    "vertex",
    "azure",
    "perplexity",
];

const ALLOWED_BACKENDS: &[&str] = &["vulkan", "cuda", "metal", "rocm", "sycl", "cpu", "cloud"];
const ALLOWED_RUNTIMES: &[&str] = &["llamacpp", "vllm", "ollama", "mlx", "cloud"];

fn is_lower_alnum(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// Validate `suite_version` against `^[a-z0-9][a-z0-9._-]{2,31}$` with no `..`.
pub fn validate_suite_version(s: &str) -> Result<(), String> {
    let b = s.as_bytes();
    if (3..=32).contains(&b.len())
        && is_lower_alnum(b[0])
        && b[1..]
            .iter()
            .all(|&c| is_lower_alnum(c) || matches!(c, b'.' | b'_' | b'-'))
        && !s.contains("..")
    {
        Ok(())
    } else {
        Err(format!(
            "invalid suite version '{s}' (expected 3..32 chars matching [a-z0-9._-] without '..')"
        ))
    }
}

/// Validate `quantization` against `^(cloud|[A-Za-z0-9][A-Za-z0-9._-]{1,23})$` with no `..`.
pub fn validate_quantization(q: &str) -> Result<(), String> {
    if q == "cloud" {
        return Ok(());
    }
    let b = q.as_bytes();
    if (2..=24).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        && !q.contains("..")
    {
        Ok(())
    } else {
        Err(format!(
            "invalid quantization '{q}' (expected 'cloud' or 2..24 chars matching [A-Za-z0-9._-] without '..')"
        ))
    }
}

/// Validate task `id` against `^[a-z0-9][a-z0-9_-]{2,63}$`.
pub fn validate_task_id(id: &str) -> Result<(), String> {
    let b = id.as_bytes();
    if (3..=64).contains(&b.len())
        && is_lower_alnum(b[0])
        && b[1..]
            .iter()
            .all(|&c| is_lower_alnum(c) || matches!(c, b'_' | b'-'))
    {
        Ok(())
    } else {
        Err(format!(
            "invalid task id '{id}' (expected 3..64 chars matching [a-z0-9_-])"
        ))
    }
}

/// Validate `locaility_version` against `^[0-9]+\.[0-9]+\.[0-9]+([.-][a-z0-9]+)*$`.
pub fn is_valid_semver(s: &str) -> bool {
    let mut main_and_pre = s.splitn(2, ['-', '.']);
    let _ = main_and_pre.next();
    let b = s.as_bytes();
    let mut i = 0;
    let take_digits = |idx: &mut usize| -> bool {
        let start = *idx;
        while *idx < b.len() && b[*idx].is_ascii_digit() {
            *idx += 1;
        }
        *idx > start
    };
    if !take_digits(&mut i) || i >= b.len() || b[i] != b'.' {
        return false;
    }
    i += 1;
    if !take_digits(&mut i) || i >= b.len() || b[i] != b'.' {
        return false;
    }
    i += 1;
    if !take_digits(&mut i) {
        return false;
    }
    while i < b.len() {
        if !matches!(b[i], b'.' | b'-') {
            return false;
        }
        i += 1;
        let start = i;
        while i < b.len() && is_lower_alnum(b[i]) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    true
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(idx, c)| matches!(idx, 4 | 7) || c.is_ascii_digit())
}

/// Sanitize and validate a model identifier against `^[a-z0-9][a-z0-9._:/-]{1,96}$` (no `..`).
pub fn sanitize_model_id(raw: &str) -> Result<String, String> {
    let base = sanitize_source_str(raw).unwrap_or_else(|| raw.trim().to_string());
    let mut out = String::new();
    for ch in base.to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase()
            || ch.is_ascii_digit()
            || matches!(ch, '.' | '_' | ':' | '/' | '-')
        {
            if !(ch == '.' && out.ends_with('.')) {
                out.push(ch);
            }
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 97 {
            break;
        }
    }
    let trimmed = out
        .trim_start_matches(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .trim_end_matches(['-', '.', '_', ':', '/'])
        .to_string();
    let b = trimmed.as_bytes();
    if (2..=97).contains(&b.len()) && is_lower_alnum(b[0]) && !trimmed.contains("..") {
        Ok(trimmed)
    } else {
        Err(format!("invalid model identifier '{raw}'"))
    }
}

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
        .trim_start_matches(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .trim_end_matches(['-', '.', '_'])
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

fn round2(v: f64) -> f64 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}

fn round4(v: f64) -> f64 {
    if v.is_finite() {
        (v * 10_000.0).round() / 10_000.0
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

fn opt_f64_clamped(v: &Value, key: &str, max: f64) -> Option<f64> {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite() && *f >= 0.0)
        .map(|f| f.min(max))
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
    default_backend: &str,
) -> Result<(String, Value), String> {
    validate_suite_version(suite_version)?;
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
    let sanitized_model = sanitize_model_id(raw_model)?;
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
        .trim()
        .to_ascii_lowercase();
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) {
        return Err(format!("unsupported provider '{provider}'"));
    }

    let measured_date = raw
        .get("measured_date")
        .or_else(|| entry.get("measured_date"))
        .and_then(Value::as_str)
        .filter(|s| is_iso_date(s))
        .map(str::to_string)
        .unwrap_or_else(clock::utc_today_iso);

    let locaility_version = raw
        .get("locaility_version")
        .or_else(|| entry.get("locaility_version"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_semver(s))
        .unwrap_or(kit::VERSION);

    let (default_sha, default_facet) = canonical_suite_meta(suite_version);
    let tasks_sha256 = raw
        .get("tasks_sha256")
        .or_else(|| entry.get("tasks_sha256"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| default_sha.to_string());

    let raw_tasks = entry
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing tasks array in benchmark report".to_string())?;
    if raw_tasks.is_empty() || raw_tasks.len() > 200 {
        return Err("benchmark report must contain between 1 and 200 tasks".to_string());
    }

    let mut tasks = Vec::with_capacity(raw_tasks.len());
    let mut seen_ids = BTreeSet::new();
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
            .map(str::trim)
            .ok_or_else(|| "task entry missing id".to_string())?;
        validate_task_id(id)?;
        if !seen_ids.insert(id.to_string()) {
            return Err(format!("duplicate task id '{id}' in benchmark report"));
        }
        let tier = t.get("tier").and_then(Value::as_str).unwrap_or("routine");
        let passed = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let fp = t
            .get("passed_first_pass")
            .and_then(Value::as_bool)
            .unwrap_or(passed)
            && passed;
        let esc = t.get("escalated").and_then(Value::as_bool).unwrap_or(false);
        let rounds = u64_field(t, "rounds").clamp(1, 10);
        let ttft_ms = round1(f64_field(t, "ttft_ms")).min(600_000.0);
        let wall_ms = u64_field(t, "wall_ms").min(3_600_000);
        let tokens_out = t
            .get("tokens_out")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                u64_field(t, "local_fp_out")
                    .saturating_add(u64_field(t, "local_retry_out"))
                    .saturating_add(u64_field(t, "cloud_out"))
            })
            .min(10_000_000);
        let tokens_thinking = t
            .get("tokens_thinking")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                u64_field(t, "local_fp_thinking")
                    .saturating_add(u64_field(t, "local_retry_thinking"))
                    .saturating_add(u64_field(t, "cloud_thinking"))
            })
            .min(10_000_000);
        let cost_usd = if kind == "local" {
            0.0
        } else {
            round6(f64_field(t, "cost_usd")).min(100.0)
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

        let mut task_obj = json!({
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
        });
        if kind != "cloud" {
            if let Some(m) = task_obj.as_object_mut() {
                if let Some(v) = opt_f64_clamped(t, "mean_wall_w", 10_000.0) {
                    m.insert("mean_wall_w".to_string(), json!(round2(v)));
                }
                if let Some(v) = opt_f64_clamped(t, "active_wall_w", 10_000.0) {
                    m.insert("active_wall_w".to_string(), json!(round2(v)));
                }
                if let Some(v) = opt_f64_clamped(t, "wall_joules", 36_000_000.0) {
                    m.insert("wall_joules".to_string(), json!(round2(v)));
                }
            }
        }
        tasks.push(task_obj);
    }

    let s = entry.get("summary").unwrap_or(&Value::Null);
    let tokens_in = u64_field(s, "tokens_in").min(100_000_000);
    let tokens_visible = u64_field(s, "tokens_visible").min(100_000_000);
    let tokens_thinking = u64_field(s, "tokens_thinking").min(100_000_000);
    let tokens_out_total = u64_field(s, "tokens_out_total")
        .max(tokens_visible.saturating_add(tokens_thinking))
        .min(100_000_000);
    let total_cost_usd = if kind == "local" {
        0.0
    } else {
        round6(f64_field(s, "total_cost_usd")).min(500.0)
    };

    let eff_bracket = if kind == "cloud" {
        "cloud"
    } else {
        hardware_bracket
    };
    let quant = quant_override
        .map(|q| q.trim().to_string())
        .unwrap_or_else(|| {
            if kind == "cloud" {
                "cloud".to_string()
            } else {
                "Q4_K_M".to_string()
            }
        });
    validate_quantization(&quant)?;

    let run_id = slugify(&format!("{measured_date}-{model_slug}-{eff_bracket}"), 72);
    if run_id.len() < 6 {
        return Err(format!("generated run_id '{run_id}' is too short"));
    }

    let effort_raw = entry
        .get("effort_effective")
        .or_else(|| entry.get("reasoning_effort"))
        .and_then(Value::as_str)
        .unwrap_or(if kind == "local" { "local" } else { "medium" });
    let reasoning_effort = match effort_raw {
        "none" | "minimal" | "low" | "medium" | "high" | "local" | "default" => effort_raw,
        _ => "medium",
    };

    let raw_max_tokens = u64_field(entry, "max_tokens");
    let max_tokens = if raw_max_tokens == 0 {
        4096
    } else {
        raw_max_tokens.clamp(64, 131_072)
    };

    let backend = if kind == "cloud" {
        "cloud".to_string()
    } else {
        entry
            .get("backend")
            .or_else(|| raw.get("backend"))
            .and_then(Value::as_str)
            .map(|b| b.trim().to_ascii_lowercase())
            .filter(|b| b != "cloud" && ALLOWED_BACKENDS.contains(&b.as_str()))
            .unwrap_or_else(|| {
                if ALLOWED_BACKENDS.contains(&default_backend) && default_backend != "cloud" {
                    default_backend.to_string()
                } else {
                    "vulkan".to_string()
                }
            })
    };

    let runtime = if kind == "cloud" {
        "cloud".to_string()
    } else {
        entry
            .get("runtime")
            .or_else(|| raw.get("runtime"))
            .and_then(Value::as_str)
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| r != "cloud" && ALLOWED_RUNTIMES.contains(&r.as_str()))
            .unwrap_or_else(|| "llamacpp".to_string())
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
        "max_tokens": max_tokens,
        "max_rounds": u64_field(entry, "max_rounds").clamp(1, 10),
        "thinking_model": tokens_thinking > 0,
        "hardware_bracket": eff_bracket,
        "backend": backend,
        "runtime": runtime,
        "verified_maintainer": false,
        "summary": {
            "routine_passed": routine_passed,
            "routine_total": routine_total,
            "hard_passed": hard_passed,
            "hard_total": hard_total,
            "first_pass_passed": first_pass_passed,
            "escalated_count": escalated_count,
            "median_ttft_ms": round1(f64_field(s, "median_ttft_ms")).min(600_000.0),
            "median_ttft_visible_ms": round1(f64_field(s, "median_ttft_visible_ms")).min(600_000.0),
            "median_eff_tok_per_sec": round1(f64_field(s, "median_eff_tok_per_sec")).min(100_000.0),
            "median_overall_tok_per_sec": round1(f64_field(s, "median_overall_tok_per_sec")).min(100_000.0),
            "total_wall_ms": u64_field(s, "total_wall_ms").min(86_400_000),
            "tokens_in": tokens_in,
            "tokens_out_total": tokens_out_total,
            "tokens_visible": tokens_visible,
            "tokens_thinking": tokens_thinking,
            "total_cost_usd": total_cost_usd,
        },
        "tasks": tasks,
    });

    if kind != "cloud" {
        if let Some(sum_obj) = doc.get_mut("summary").and_then(Value::as_object_mut) {
            let idle_w = opt_f64_clamped(s, "idle_wall_w", 10_000.0).map(round2);
            let median_w = opt_f64_clamped(s, "median_wall_w", 10_000.0).map(round2);
            let peak_w = opt_f64_clamped(s, "peak_wall_w", 15_000.0).map(round2);
            let active_w = opt_f64_clamped(s, "active_wall_w", 10_000.0)
                .map(|v| round2(peak_w.map_or(v, |pk| v.min(pk))));
            let wall_wh = opt_f64_clamped(s, "wall_wh", 100_000.0).map(round6);
            let active_wh = opt_f64_clamped(s, "active_wall_wh", 100_000.0)
                .map(|v| round6(wall_wh.map_or(v, |wh| v.min(wh))));
            let j_per_tok = opt_f64_clamped(s, "joules_per_token", 100_000.0).map(round4);

            for (k, val) in [
                ("idle_wall_w", idle_w),
                ("median_wall_w", median_w),
                ("active_wall_w", active_w),
                ("peak_wall_w", peak_w),
                ("wall_wh", wall_wh),
                ("active_wall_wh", active_wh),
                ("joules_per_token", j_per_tok),
            ] {
                if let Some(n) = val {
                    sum_obj.insert(k.to_string(), json!(n));
                }
            }
        }
    }

    if let Some(ep) = entry.get("escalate_provider").and_then(Value::as_str) {
        let low_ep = ep.trim().to_ascii_lowercase();
        if low_ep == "local" || !ALLOWED_PROVIDERS.contains(&low_ep.as_str()) {
            return Err(format!("unsupported escalate_provider '{ep}'"));
        }
        if let Some(obj) = doc.as_object_mut() {
            obj.insert("escalate_provider".to_string(), json!(low_ep));
        }
    }
    if let Some(em) = entry
        .get("escalate_model")
        .or_else(|| entry.get("escalate_model_id"))
        .and_then(Value::as_str)
    {
        let clean_em = sanitize_model_id(em)?;
        if let Some(obj) = doc.as_object_mut() {
            obj.insert("escalate_model_id".to_string(), json!(clean_em));
        }
    }

    if let Some(f_raw) = entry
        .get("facet")
        .or_else(|| raw.get("facet"))
        .and_then(Value::as_str)
        .or(default_facet)
    {
        let fp = crate::facets::FacetPath::parse(f_raw)
            .ok_or_else(|| format!("invalid facet path '{f_raw}'"))?;
        if fp.as_str() != f_raw.trim() {
            return Err(format!(
                "facet '{f_raw}' must use canonical lowercase slug segments (e.g. '{}')",
                fp.as_str()
            ));
        }
        if let Some(obj) = doc.as_object_mut() {
            obj.insert("facet".to_string(), json!(fp.as_str()));
        }
    }

    let rel_path = format!("runs/{suite_version}/{kind}/{model_slug}/{run_id}.json");
    Ok((rel_path, doc))
}
