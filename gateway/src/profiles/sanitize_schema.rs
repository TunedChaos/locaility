// gateway/src/profiles/sanitize_schema.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Structured schema and numeric-range validation for remote profile bundle
//! entries (`validate_remote_entry`) and opt-in community family submissions
//! (`validate_family_submission`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::bench::speed_export;

use super::sanitize::{
    check_allowed_keys, render_quirk_notes, scan_value_recursive, validate_family_slug,
    validate_glob_pattern, ALLOWED_AVOID_TASKS, ALLOWED_BRACKETS, ALLOWED_EFFORTS,
    ALLOWED_POSTURES, ALLOWED_PROVIDERS, ALLOWED_QUIRKS, ALLOWED_TASKS,
};
use super::{
    ExecutionHints, ModelPricing, ModelProfileSpec, ParamBounds, ParamValues, ProfilePolicy,
};

const REMOTE_ENTRY_KEYS: &[&str] = &[
    "family",
    "kind",
    "provider",
    "thinking_model",
    "policy",
    "defaults",
    "bounds",
    "by_task",
    "by_posture",
    "pricing",
    "quirks",
    "avoid_tasks",
    "execution_hints",
    "hardware_brackets",
    "evidence",
];

const SUBMISSION_TOP_KEYS: &[&str] = &[
    "schema_version",
    "family",
    "kind",
    "provider",
    "openrouter_id",
    "match_patterns",
    "thinking_model",
    "policy",
    "defaults",
    "bounds",
    "by_task",
    "by_posture",
    "pricing",
    "quirks",
    "avoid_tasks",
    "execution_hints",
    "hardware_brackets",
    "variants",
    "evidence",
];

const PARAM_KEYS: &[&str] = &[
    "max_tokens",
    "temperature",
    "top_p",
    "reasoning_effort",
    "max_rounds",
    "presence_penalty",
    "frequency_penalty",
];

const BOUNDS_KEYS: &[&str] = &[
    "max_tokens_min",
    "max_tokens_max",
    "max_tokens_floor_above",
    "temperature_min",
    "temperature_max",
    "top_p_min",
    "top_p_max",
];

const EVIDENCE_KEYS: &[&str] = &[
    "suite_version",
    "routine_passed",
    "routine_total",
    "hard_passed",
    "hard_total",
    "truncated_at_4k",
    "measured_date",
];

fn parse_u32_range(v: &Value, lo: u32, hi: u32, field: &str) -> Result<u32, String> {
    v.as_u64()
        .and_then(|x| u32::try_from(x).ok())
        .filter(|x| (lo..=hi).contains(x))
        .ok_or_else(|| format!("{field}: integer in {lo}..={hi} required"))
}

fn parse_f64_range(v: &Value, lo: f64, hi: f64, field: &str) -> Result<f64, String> {
    v.as_f64()
        .filter(|x| x.is_finite() && *x >= lo && *x <= hi)
        .ok_or_else(|| format!("{field}: finite number in {lo}..={hi} required"))
}

fn parse_param_values(val: &Value, where_path: &str) -> Result<ParamValues, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(obj, PARAM_KEYS, where_path)?;
    let mut out = ParamValues::default();
    if let Some(v) = obj.get("max_tokens") {
        out.max_tokens = Some(parse_u32_range(
            v,
            64,
            131_072,
            &format!("{where_path}.max_tokens"),
        )?);
    }
    if let Some(v) = obj.get("temperature") {
        out.temperature = Some(parse_f64_range(
            v,
            0.0,
            2.0,
            &format!("{where_path}.temperature"),
        )?);
    }
    if let Some(v) = obj.get("top_p") {
        out.top_p = Some(parse_f64_range(
            v,
            0.05,
            1.0,
            &format!("{where_path}.top_p"),
        )?);
    }
    if let Some(v) = obj.get("reasoning_effort") {
        let s = v
            .as_str()
            .filter(|s| ALLOWED_EFFORTS.contains(s))
            .ok_or_else(|| format!("{where_path}.reasoning_effort: invalid allowlisted effort"))?;
        out.reasoning_effort = Some(s.to_string());
    }
    if let Some(v) = obj.get("max_rounds") {
        let n = parse_u32_range(v, 1, 10, &format!("{where_path}.max_rounds"))?;
        out.max_rounds = Some(i64::from(n));
    }
    if let Some(v) = obj.get("presence_penalty") {
        out.presence_penalty = Some(parse_f64_range(
            v,
            -2.0,
            2.0,
            &format!("{where_path}.presence_penalty"),
        )?);
    }
    if let Some(v) = obj.get("frequency_penalty") {
        out.frequency_penalty = Some(parse_f64_range(
            v,
            -2.0,
            2.0,
            &format!("{where_path}.frequency_penalty"),
        )?);
    }
    Ok(out)
}

fn parse_bounds(val: &Value, where_path: &str) -> Result<ParamBounds, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(obj, BOUNDS_KEYS, where_path)?;
    let mut b = ParamBounds::default();
    if let Some(v) = obj.get("max_tokens_min") {
        b.max_tokens_min = Some(parse_u32_range(
            v,
            64,
            131_072,
            &format!("{where_path}.max_tokens_min"),
        )?);
    }
    if let Some(v) = obj.get("max_tokens_max") {
        b.max_tokens_max = Some(parse_u32_range(
            v,
            64,
            131_072,
            &format!("{where_path}.max_tokens_max"),
        )?);
    }
    if let Some(v) = obj.get("max_tokens_floor_above") {
        b.max_tokens_floor_above = Some(parse_u32_range(
            v,
            64,
            2048,
            &format!("{where_path}.max_tokens_floor_above"),
        )?);
    }
    if let Some(v) = obj.get("temperature_min") {
        b.temperature_min = Some(parse_f64_range(
            v,
            0.0,
            2.0,
            &format!("{where_path}.temperature_min"),
        )?);
    }
    if let Some(v) = obj.get("temperature_max") {
        b.temperature_max = Some(parse_f64_range(
            v,
            0.0,
            2.0,
            &format!("{where_path}.temperature_max"),
        )?);
    }
    if let Some(v) = obj.get("top_p_min") {
        b.top_p_min = Some(parse_f64_range(
            v,
            0.05,
            1.0,
            &format!("{where_path}.top_p_min"),
        )?);
    }
    if let Some(v) = obj.get("top_p_max") {
        b.top_p_max = Some(parse_f64_range(
            v,
            0.05,
            1.0,
            &format!("{where_path}.top_p_max"),
        )?);
    }
    if let (Some(lo), Some(hi)) = (b.max_tokens_min, b.max_tokens_max) {
        if lo > hi {
            return Err(format!("{where_path}: max_tokens_min > max_tokens_max"));
        }
    }
    if let (Some(lo), Some(hi)) = (b.temperature_min, b.temperature_max) {
        if lo > hi {
            return Err(format!("{where_path}: temperature_min > temperature_max"));
        }
    }
    if let (Some(lo), Some(hi)) = (b.top_p_min, b.top_p_max) {
        if lo > hi {
            return Err(format!("{where_path}: top_p_min > top_p_max"));
        }
    }
    Ok(b)
}

fn parse_pricing(val: &Value, where_path: &str) -> Result<ModelPricing, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(
        obj,
        &[
            "input_usd_per_1m",
            "output_usd_per_1m",
            "cached_input_usd_per_1m",
        ],
        where_path,
    )?;
    let mut p = ModelPricing::default();
    if let Some(v) = obj.get("input_usd_per_1m") {
        p.input_usd_per_1m = Some(parse_f64_range(
            v,
            0.0,
            500.0,
            &format!("{where_path}.input_usd_per_1m"),
        )?);
    }
    if let Some(v) = obj.get("output_usd_per_1m") {
        p.output_usd_per_1m = Some(parse_f64_range(
            v,
            0.0,
            500.0,
            &format!("{where_path}.output_usd_per_1m"),
        )?);
    }
    if let Some(v) = obj.get("cached_input_usd_per_1m") {
        p.cached_input_usd_per_1m = Some(parse_f64_range(
            v,
            0.0,
            500.0,
            &format!("{where_path}.cached_input_usd_per_1m"),
        )?);
    }
    Ok(p)
}

fn parse_enum_list(
    val: &Value,
    allowed: &[&str],
    max_items: usize,
    where_path: &str,
) -> Result<Vec<String>, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{where_path}: expected array"))?;
    if arr.len() > max_items {
        return Err(format!("{where_path}: exceeds max {max_items} items"));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = BTreeSet::new();
    for item in arr {
        let s = item
            .as_str()
            .filter(|s| allowed.contains(s))
            .ok_or_else(|| format!("{where_path}: token not allowlisted"))?;
        if !seen.insert(s) {
            return Err(format!("{where_path}: duplicate token '{s}'"));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_execution_hints(val: &Value, where_path: &str) -> Result<ExecutionHints, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(
        obj,
        &[
            "architecture",
            "active_params_b",
            "total_params_b",
            "recommended_modes",
            "moe_expert_tensor_pattern",
            "preferred_cpu_quants",
        ],
        where_path,
    )?;
    let mut out = ExecutionHints::default();
    if let Some(v) = obj.get("architecture") {
        let arch = v
            .as_str()
            .filter(|a| matches!(*a, "dense" | "moe" | "ternary"))
            .ok_or_else(|| format!("{where_path}.architecture: expected dense, moe, or ternary"))?;
        out.architecture = Some(arch.to_string());
    }
    if let Some(v) = obj.get("active_params_b") {
        out.active_params_b = Some(parse_f64_range(
            v,
            0.05,
            2000.0,
            &format!("{where_path}.active_params_b"),
        )?);
    }
    if let Some(v) = obj.get("total_params_b") {
        out.total_params_b = Some(parse_f64_range(
            v,
            0.05,
            5000.0,
            &format!("{where_path}.total_params_b"),
        )?);
    }
    if let (Some(a), Some(t)) = (out.active_params_b, out.total_params_b) {
        if a > t {
            return Err(format!("{where_path}: active_params_b > total_params_b"));
        }
    }
    if let Some(v) = obj.get("recommended_modes") {
        let modes = parse_enum_list(
            v,
            &["gpu", "hybrid", "cpu", "nvme"],
            4,
            &format!("{where_path}.recommended_modes"),
        )?;
        if modes.is_empty() {
            return Err(format!(
                "{where_path}.recommended_modes: non-empty array (1..=4) required"
            ));
        }
        out.recommended_modes = modes;
    }
    if let Some(v) = obj.get("moe_expert_tensor_pattern") {
        let pat = v
            .as_str()
            .ok_or_else(|| format!("{where_path}.moe_expert_tensor_pattern: string required"))?;
        let valid_chars = (3..=64).contains(&pat.len())
            && !pat.contains("..")
            && pat.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'.' | b'_' | b'*' | b'+' | b'^' | b'(' | b')' | b'\\' | b'[' | b']' | b'-'
                    )
            });
        if !valid_chars {
            return Err(format!(
                "{where_path}.moe_expert_tensor_pattern: invalid safe tensor pattern"
            ));
        }
        out.moe_expert_tensor_pattern = Some(pat.to_string());
    }
    if let Some(v) = obj.get("preferred_cpu_quants") {
        let arr = v
            .as_array()
            .ok_or_else(|| format!("{where_path}.preferred_cpu_quants: expected array"))?;
        if arr.is_empty() || arr.len() > 8 {
            return Err(format!(
                "{where_path}.preferred_cpu_quants: non-empty array (1..=8) required"
            ));
        }
        let mut seen = BTreeSet::new();
        for item in arr {
            let tok = item.as_str().ok_or_else(|| {
                format!("{where_path}.preferred_cpu_quants: entries must be strings")
            })?;
            let ok = (2..=24).contains(&tok.len())
                && !tok.contains("..")
                && tok.as_bytes()[0].is_ascii_alphanumeric()
                && tok
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if !ok {
                return Err(format!(
                    "{where_path}.preferred_cpu_quants: invalid quant token '{tok}'"
                ));
            }
            if !seen.insert(tok) {
                return Err(format!(
                    "{where_path}.preferred_cpu_quants: duplicate token '{tok}'"
                ));
            }
            out.preferred_cpu_quants.push(tok.to_string());
        }
    }
    Ok(out)
}

fn validate_hardware_brackets(val: &Value, where_path: &str) -> Result<(), String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    for (k, entry) in obj {
        if !ALLOWED_BRACKETS.contains(&k.as_str()) {
            return Err(format!("{where_path}.{k}: unknown hardware bracket"));
        }
        let eobj = entry
            .as_object()
            .ok_or_else(|| format!("{where_path}.{k}: expected object"))?;
        check_allowed_keys(
            eobj,
            &["median_tg_tok_s", "recommended_max_rounds", "samples"],
            &format!("{where_path}.{k}"),
        )?;
        let tg = eobj
            .get("median_tg_tok_s")
            .ok_or_else(|| format!("{where_path}.{k}.median_tg_tok_s: required"))?;
        parse_f64_range(
            tg,
            0.1,
            10_000.0,
            &format!("{where_path}.{k}.median_tg_tok_s"),
        )?;
        let rounds = eobj
            .get("recommended_max_rounds")
            .ok_or_else(|| format!("{where_path}.{k}.recommended_max_rounds: required"))?;
        parse_u32_range(
            rounds,
            1,
            10,
            &format!("{where_path}.{k}.recommended_max_rounds"),
        )?;
        let samples = eobj
            .get("samples")
            .ok_or_else(|| format!("{where_path}.{k}.samples: required"))?;
        parse_u32_range(samples, 1, 100_000, &format!("{where_path}.{k}.samples"))?;
    }
    Ok(())
}

fn validate_evidence(val: &Value, where_path: &str) -> Result<(), String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(obj, EVIDENCE_KEYS, where_path)?;
    let suite = obj
        .get("suite_version")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{where_path}.suite_version: string required"))?;
    validate_family_slug(suite).map_err(|_| format!("{where_path}.suite_version: invalid slug"))?;
    let date = obj
        .get("measured_date")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{where_path}.measured_date: YYYY-MM-DD required"))?;
    let b = date.as_bytes();
    let date_ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !date_ok {
        return Err(format!("{where_path}.measured_date: YYYY-MM-DD required"));
    }
    let mut vals = [None; 4];
    for (idx, k) in [
        "routine_passed",
        "routine_total",
        "hard_passed",
        "hard_total",
    ]
    .iter()
    .enumerate()
    {
        if let Some(v) = obj.get(*k) {
            vals[idx] = Some(parse_u32_range(v, 0, 500, &format!("{where_path}.{k}"))?);
        }
    }
    if let (Some(p), Some(t)) = (vals[0], vals[1]) {
        if p > t {
            return Err(format!("{where_path}: routine_passed > routine_total"));
        }
    }
    if let (Some(p), Some(t)) = (vals[2], vals[3]) {
        if p > t {
            return Err(format!("{where_path}: hard_passed > hard_total"));
        }
    }
    if let Some(v) = obj.get("truncated_at_4k") {
        if !v.is_boolean() {
            return Err(format!("{where_path}.truncated_at_4k: boolean required"));
        }
    }
    Ok(())
}

/// Validate a single compiled entry from `profiles-v1.json` (or cache) and
/// materialize a safe `ModelProfileSpec` with deterministically rendered notes.
pub fn validate_remote_entry(pattern: &str, raw: &Value) -> Result<ModelProfileSpec, String> {
    validate_glob_pattern(pattern)?;
    scan_value_recursive(raw, pattern)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| format!("{pattern}: entry must be a JSON object"))?;
    check_allowed_keys(obj, REMOTE_ENTRY_KEYS, pattern)?;

    let family = obj
        .get("family")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{pattern}.family: required"))?;
    validate_family_slug(family)?;

    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| matches!(*k, "local" | "cloud"))
        .ok_or_else(|| format!("{pattern}.kind: must be 'local' or 'cloud'"))?;
    let is_cloud = kind == "cloud";

    let provider = match obj.get("provider") {
        Some(v) if is_cloud => {
            let p = v
                .as_str()
                .filter(|p| ALLOWED_PROVIDERS.contains(p))
                .ok_or_else(|| format!("{pattern}.provider: not allowlisted"))?;
            Some(p.to_string())
        }
        Some(_) => return Err(format!("{pattern}.provider: forbidden on local profile")),
        None if is_cloud => return Err(format!("{pattern}.provider: required on cloud profile")),
        None => None,
    };

    let thinking_model = obj
        .get("thinking_model")
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{pattern}.thinking_model: boolean required"))?;

    let policy = match obj.get("policy").and_then(Value::as_str) {
        None | Some("fill_missing") => Some(ProfilePolicy::FillMissing),
        Some("clamp") => Some(ProfilePolicy::Clamp),
        Some("enforce") => {
            return Err(format!(
                "{pattern}.policy: 'enforce' is forbidden on remote profiles"
            ))
        }
        Some(other) => return Err(format!("{pattern}.policy: invalid policy '{other}'")),
    };

    let defaults = match obj.get("defaults") {
        Some(v) => parse_param_values(v, &format!("{pattern}.defaults"))?,
        None => return Err(format!("{pattern}.defaults: required")),
    };
    let bounds = match obj.get("bounds") {
        Some(v) => Some(parse_bounds(v, &format!("{pattern}.bounds"))?),
        None => None,
    };

    let mut by_task = BTreeMap::new();
    if let Some(v) = obj.get("by_task") {
        let map = v
            .as_object()
            .ok_or_else(|| format!("{pattern}.by_task: expected object"))?;
        for (tk, tv) in map {
            if !ALLOWED_TASKS.contains(&tk.as_str()) {
                return Err(format!("{pattern}.by_task.{tk}: unknown task"));
            }
            by_task.insert(
                tk.clone(),
                parse_param_values(tv, &format!("{pattern}.by_task.{tk}"))?,
            );
        }
    }

    let mut by_posture = BTreeMap::new();
    if let Some(v) = obj.get("by_posture") {
        let map = v
            .as_object()
            .ok_or_else(|| format!("{pattern}.by_posture: expected object"))?;
        for (pk, pv) in map {
            if !ALLOWED_POSTURES.contains(&pk.as_str()) {
                return Err(format!("{pattern}.by_posture.{pk}: unknown posture"));
            }
            by_posture.insert(
                pk.clone(),
                parse_param_values(pv, &format!("{pattern}.by_posture.{pk}"))?,
            );
        }
    }

    let pricing = match obj.get("pricing") {
        Some(v) if is_cloud => Some(parse_pricing(v, &format!("{pattern}.pricing"))?),
        Some(_) => return Err(format!("{pattern}.pricing: forbidden on local profile")),
        None => None,
    };

    let quirk_tokens: Vec<&str> = ALLOWED_QUIRKS.iter().map(|(k, _)| *k).collect();
    let quirks = match obj.get("quirks") {
        Some(v) => parse_enum_list(v, &quirk_tokens, 12, &format!("{pattern}.quirks"))?,
        None => Vec::new(),
    };
    let avoid_tasks = match obj.get("avoid_tasks") {
        Some(v) => parse_enum_list(
            v,
            ALLOWED_AVOID_TASKS,
            10,
            &format!("{pattern}.avoid_tasks"),
        )?,
        None => Vec::new(),
    };

    let execution_hints = match obj.get("execution_hints") {
        Some(_) if is_cloud => {
            return Err(format!(
                "{pattern}.execution_hints: only valid on local profiles"
            ))
        }
        Some(v) => Some(parse_execution_hints(
            v,
            &format!("{pattern}.execution_hints"),
        )?),
        None => None,
    };

    if let Some(v) = obj.get("hardware_brackets") {
        if is_cloud {
            return Err(format!(
                "{pattern}.hardware_brackets: only valid on local profiles"
            ));
        }
        validate_hardware_brackets(v, &format!("{pattern}.hardware_brackets"))?;
    }
    if let Some(v) = obj.get("evidence") {
        validate_evidence(v, &format!("{pattern}.evidence"))?;
    }

    let notes = render_quirk_notes(thinking_model, bounds.as_ref(), &quirks, &avoid_tasks);
    Ok(ModelProfileSpec {
        family: Some(family.to_string()),
        kind: Some(kind.to_string()),
        provider,
        thinking_model: Some(thinking_model),
        policy,
        defaults,
        flat: ParamValues::default(),
        bounds,
        by_task,
        by_posture,
        pricing,
        avoid_tasks,
        execution_hints,
        notes,
    })
}

/// Fail-closed validation of a complete per-family JSON file before preview or
/// GitHub PR submission in `locaility profile contribute`.
pub fn validate_family_submission(
    raw: &Value,
    hostname: Option<&str>,
    extra: &[String],
) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(raw)
        .map_err(|e| format!("failed to serialize submission JSON: {e}"))?;
    if let Err(violations) = speed_export::verify_scrubbed(&serialized, hostname, extra) {
        return Err(format!("PII scrub check failed: {}", violations.join(", ")));
    }
    scan_value_recursive(raw, "submission")?;
    let obj = raw
        .as_object()
        .ok_or("submission root must be a JSON object")?;
    check_allowed_keys(obj, SUBMISSION_TOP_KEYS, "submission")?;
    if obj.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err("submission.schema_version: must be 1".to_string());
    }
    let patterns = obj
        .get("match_patterns")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= 24)
        .ok_or("submission.match_patterns: non-empty array (1..=24) required")?;
    if !obj.contains_key("evidence") {
        return Err("submission.evidence: required".to_string());
    }
    let mut entry_map = obj.clone();
    entry_map.remove("schema_version");
    entry_map.remove("match_patterns");
    entry_map.remove("openrouter_id");
    entry_map.remove("variants");
    let entry_val = Value::Object(entry_map);
    let mut seen = BTreeSet::new();
    for p in patterns {
        let pat = p
            .as_str()
            .ok_or("submission.match_patterns: entries must be strings")?;
        if !seen.insert(pat) {
            return Err(format!("submission.match_patterns: duplicate '{pat}'"));
        }
        validate_remote_entry(pat, &entry_val)?;
    }
    Ok(())
}
