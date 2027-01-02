// crates/locaility-domain/src/profiles/contribute.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-telemetry, opt-in local model benchmark contribution workflow
//! (`locaility profile contribute <MODEL>`).
//!
//! Security & privacy invariants:
//! - Never runs automatically or sends background telemetry.
//! - Skips cleanly if the model family is already covered in the built-in
//!   catalog or verified remote cache (unless `--force` is passed).
//! - Anonymizes local hardware to a coarse VRAM/RAM bracket only (`gpu-24g`,
//!   `gpu-16g`, `gpu-8g`, `unified-32g`, `cpu-only`).
//! - Runs fail-closed PII (`speed_export::verify_scrubbed`) and anti-poisoning
//!   (`sanitize::validate_family_submission`) gates before displaying the exact
//!   verbatim JSON payload and requiring explicit `[y/N]` user confirmation.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::cli_use;
use crate::config::Config;
use crate::hardware::{self, HardwareInfo};
use crate::http_client;
use crate::kit;

use super::calibrate::recommended_max_rounds_for_speed;
use super::catalog::Catalog;
use super::sanitize::validate_family_slug;

#[derive(Debug, Clone, Default)]
pub struct LocalProbeResult {
    pub probed: bool,
    pub thinking_detected: bool,
    pub truncated_at_4k: bool,
    pub measured_tg_tok_s: Option<f64>,
    pub sample_count: u32,
}

/// Map local hardware to a coarse anonymous bracket string (`gpu-24g`,
/// `unified-32g`, `cpu-only`, etc.) without leaking GPU names, serials, or hosts.
pub fn classify_hardware_bracket(info: &HardwareInfo) -> &'static str {
    let max_vram_mib = info
        .gpus
        .iter()
        .map(|g| g.vram_total_mib)
        .max()
        .unwrap_or(0);
    let unified = info.gpus.iter().any(|g| g.unified == Some(true));
    if unified {
        let ram_gib = info.ram_total_bytes / hardware::GIB;
        if ram_gib >= 60 {
            "unified-64g+"
        } else if ram_gib >= 28 {
            "unified-32g"
        } else if ram_gib >= 14 {
            "unified-16g"
        } else {
            "cpu-only"
        }
    } else if max_vram_mib >= 46_000 {
        "gpu-48g+"
    } else if max_vram_mib >= 22_000 {
        "gpu-24g"
    } else if max_vram_mib >= 15_000 {
        "gpu-16g"
    } else if max_vram_mib >= 11_000 {
        "gpu-12g"
    } else if max_vram_mib >= 7_000 {
        "gpu-8g"
    } else {
        "cpu-only"
    }
}

/// Derive a safe family slug (`^[a-z0-9][a-z0-9._-]{2,63}$`) from a local model
/// name or HuggingFace repo basename.
pub fn derive_family_slug(model: &str, source: Option<&str>) -> String {
    let raw = source
        .map(|s| s.split(':').next().unwrap_or(s))
        .and_then(|s| s.rsplit(['/', '\\']).next())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(model);
    let lower = raw
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches(".gguf")
        .trim_end_matches("-gguf")
        .trim_end_matches("-instruct")
        .trim_end_matches("-chat")
        .to_string();
    let mut slug = String::new();
    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            if !(ch == '.' && slug.ends_with('.')) {
                slug.push(ch);
            }
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug
        .trim_matches(|c| matches!(c, '-' | '.' | '_'))
        .to_string();
    if validate_family_slug(&trimmed).is_ok() {
        trimmed
    } else {
        format!(
            "local-{}",
            trimmed
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(40)
                .collect::<String>()
        )
        .trim_end_matches('-')
        .to_string()
    }
}

/// Post-download status helper called by `finder/get.rs` after a GGUF model is
/// registered. Returns `(matched_family, optional_contribute_hint)` with zero
/// unsolicited benchmarks or network uploads.
pub fn post_download_profile_status(
    state_dir: &Path,
    model_name: &str,
    repo: &str,
) -> (Option<String>, Option<String>) {
    let catalog = Catalog::load(Some(state_dir));
    if let Some(fam) = catalog.has_non_wildcard_family(model_name, None, Some(repo)) {
        return (Some(fam), None);
    }
    let hint = format!(
        "No community profile found for '{model_name}'. Optional: run \
         'locaility profile contribute {model_name}' to benchmark locally and preview \
         a scrubbed GitHub PR (nothing is sent automatically)."
    );
    (None, Some(hint))
}

pub(super) fn probe_local_gateway_best_effort(cfg: &Config, model: &str) -> LocalProbeResult {
    let mut out = LocalProbeResult::default();
    let lower = model.to_ascii_lowercase();
    if lower.contains("r1") || lower.contains("think") || lower.contains("qwq") {
        out.thinking_detected = true;
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        return out;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return out;
    };
    rt.block_on(async {
        if !cli_use::gateway_is_up(cfg).await {
            return;
        }
        let url = format!("{}/v1/chat/completions", cli_use::gateway_url(cfg));
        let headers = vec![("X-LOCAILITY-Profile", "off".to_string())];
        let payload = json!({
            "model": model,
            "temperature": 0.0,
            "max_tokens": 4096,
            "messages": [{
                "role": "user",
                "content": "Write a tiny Rust function `fn add(a: i32, b: i32) -> i32` and a unit test."
            }]
        });
        if let Ok((200..=299, body)) = http_client::post_json(&url, &headers, &payload, 120.0).await
        {
            out.probed = true;
            let choice = body.pointer("/choices/0");
            let reasoning = choice
                .and_then(|c| c.pointer("/message/reasoning_content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let content = choice
                .and_then(|c| c.pointer("/message/content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !reasoning.trim().is_empty() || content.contains("<think>") {
                out.thinking_detected = true;
            }
            if choice.and_then(|c| c.get("finish_reason")).and_then(Value::as_str) == Some("length")
            {
                out.truncated_at_4k = true;
            }
        }
    });
    out
}

/// Build a schema-valid, sanitized per-family JSON payload ready for fail-closed
/// validation and verbatim user review.
pub fn synthesize_family_doc(
    family: &str,
    match_patterns: Vec<String>,
    probe: &LocalProbeResult,
    hardware_bracket: &str,
    measured_date: &str,
) -> Value {
    let thinking = probe.thinking_detected;
    let max_tokens = if thinking { 8192 } else { 4096 };
    let max_rounds = probe
        .measured_tg_tok_s
        .map(|tg| recommended_max_rounds_for_speed(tg, thinking))
        .unwrap_or(4)
        .clamp(1, 10);

    let mut defaults = Map::new();
    defaults.insert("max_tokens".to_string(), json!(max_tokens));
    defaults.insert(
        "temperature".to_string(),
        json!(if thinking { 0.2 } else { 0.15 }),
    );
    defaults.insert("top_p".to_string(), json!(0.95));
    defaults.insert("max_rounds".to_string(), json!(max_rounds));

    let mut doc = Map::new();
    doc.insert("schema_version".to_string(), json!(1));
    doc.insert("family".to_string(), json!(family));
    doc.insert("kind".to_string(), json!("local"));
    doc.insert("match_patterns".to_string(), json!(match_patterns));
    doc.insert("thinking_model".to_string(), json!(thinking));
    doc.insert("policy".to_string(), json!("fill_missing"));
    doc.insert("defaults".to_string(), Value::Object(defaults));

    if thinking {
        doc.insert(
            "bounds".to_string(),
            json!({
                "max_tokens_min": 8192,
                "max_tokens_floor_above": 256
            }),
        );
    }

    doc.insert(
        "by_task".to_string(),
        json!({
            "triage": { "max_tokens": if thinking { 2048 } else { 1024 }, "temperature": 0.1 },
            "extract": { "max_tokens": if thinking { 2048 } else { 1536 }, "temperature": 0.0 },
            "code": { "max_tokens": if thinking { 8192 } else { 6144 }, "temperature": 0.15 }
        }),
    );
    doc.insert(
        "by_posture".to_string(),
        json!({
            "eco": { "max_tokens": if thinking { 6144 } else { 3072 }, "max_rounds": (max_rounds - 1).max(2) },
            "quality": { "max_tokens": if thinking { 16384 } else { 8192 }, "max_rounds": (max_rounds + 1).min(5) }
        }),
    );

    let mut quirks: Vec<&str> = Vec::new();
    if probe.truncated_at_4k {
        quirks.push("truncates_at_4k_thinking");
    }
    if !quirks.is_empty() {
        doc.insert("quirks".to_string(), json!(quirks));
    }

    if let Some(tg) = probe
        .measured_tg_tok_s
        .filter(|v| v.is_finite() && *v >= 0.1)
    {
        let rounded = (tg * 10.0).round() / 10.0;
        let mut brackets = Map::new();
        brackets.insert(
            hardware_bracket.to_string(),
            json!({
                "median_tg_tok_s": rounded,
                "recommended_max_rounds": max_rounds,
                "samples": probe.sample_count.max(1)
            }),
        );
        doc.insert("hardware_brackets".to_string(), Value::Object(brackets));
    }

    doc.insert(
        "evidence".to_string(),
        json!({
            "suite_version": "local-probe-v1",
            "truncated_at_4k": probe.truncated_at_4k,
            "measured_date": measured_date
        }),
    );
    let builtin_cat = super::Catalog::from_json_str(kit::EMBEDDED_MODEL_PROFILES_JSON);
    let lic_val = if let Some(existing) = builtin_cat
        .lookup(family, None, None)
        .and_then(|(_, s, k)| (k != super::catalog::MatchKind::Wildcard).then_some(s))
        .and_then(|s| s.licensing.as_ref())
    {
        serde_json::to_value(existing).unwrap_or_else(|_| {
            json!({
                "license_id": "custom-review",
                "commercial_use": "custom_review",
                "redistribution": "restricted",
                "attribution_required": true
            })
        })
    } else {
        let inferred_id =
            crate::licensing::infer_family_license_from_text(family).unwrap_or("custom-review");
        let meta = crate::licensing::canonical_license_meta(inferred_id);
        json!({
            "license_id": meta.id,
            "commercial_use": meta.commercial_use,
            "redistribution": meta.redistribution,
            "attribution_required": meta.attribution_required
        })
    };
    doc.insert("licensing".to_string(), lic_val);
    Value::Object(doc)
}

#[path = "contribute_cli.rs"]
mod contribute_cli;
pub use contribute_cli::cmd_contribute;
