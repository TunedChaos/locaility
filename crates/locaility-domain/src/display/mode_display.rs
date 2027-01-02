// crates/locaility-domain/src/display/mode_display.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Display and enrichment helpers for 4-tier execution modes, specialized
//! runtime engines, and request urgency across HTTP, WebSocket, and CLI views.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::config::{Config, ExecutionMode, RequestUrgency, SlotConfig};
use crate::device::{effective_device, resolve_arm_mode};
use crate::runtime::engines::{canonical_runtime, resolve_effective_runtime};

/// Resolve the effective runtime string for a slot, falling back to the global
/// runtime and finally to `"llamacpp"`.
pub fn default_slot_runtime(cfg: &Config, cfg_slot: Option<&SlotConfig>) -> String {
    let raw = cfg_slot
        .and_then(|s| s.runtime.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.runtime.trim());
    let raw = if raw.is_empty() { "llamacpp" } else { raw };
    canonical_runtime(raw)
        .map(str::to_string)
        .unwrap_or_else(|| raw.to_ascii_lowercase())
}

/// Resolve the `(execution_mode, runtime)` pair for a slot and its optional loaded model.
pub fn slot_mode_and_runtime(
    cfg: &Config,
    slot_name: &str,
    slot_device: &str,
    model_name: Option<&str>,
) -> (String, String) {
    let cfg_slot = cfg.slots.iter().find(|s| s.name == slot_name);
    if cfg_slot.is_some_and(SlotConfig::is_sharded) {
        let rt = model_name
            .and_then(|m| cfg.models.get(m))
            .map(|sp| resolve_effective_runtime(cfg, cfg_slot, sp).0)
            .unwrap_or_else(|| default_slot_runtime(cfg, cfg_slot));
        return ("sharded".to_string(), rt);
    }
    let eff_slot_dev = if !slot_device.trim().is_empty() {
        slot_device
    } else if let Some(cs) = cfg_slot {
        effective_device(cs, cfg.profile.as_deref().unwrap_or(""))
    } else {
        "gpu"
    };
    if let Some(spec) = model_name.and_then(|m| cfg.models.get(m)) {
        return (
            resolve_arm_mode(spec, eff_slot_dev).as_str().to_string(),
            resolve_effective_runtime(cfg, cfg_slot, spec).0,
        );
    }
    (
        ExecutionMode::parse(eff_slot_dev)
            .unwrap_or(ExecutionMode::Gpu)
            .as_str()
            .to_string(),
        default_slot_runtime(cfg, cfg_slot),
    )
}

/// Resolve the `(execution_mode, runtime)` pair for a configured model name.
pub fn model_mode_and_runtime(
    cfg: &Config,
    model_name: &str,
    fallback_device: Option<&str>,
) -> (String, String) {
    let fallback_dev = fallback_device.unwrap_or_else(|| {
        if cfg
            .profile
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("cpu"))
        {
            "cpu"
        } else {
            "gpu"
        }
    });
    if let Some(spec) = cfg.models.get(model_name) {
        return (
            resolve_arm_mode(spec, fallback_dev).as_str().to_string(),
            resolve_effective_runtime(cfg, None, spec).0,
        );
    }
    (
        ExecutionMode::parse(fallback_dev)
            .unwrap_or(ExecutionMode::Gpu)
            .as_str()
            .to_string(),
        default_slot_runtime(cfg, None),
    )
}

/// Read the urgency hint from `X-LOCAILITY-Urgency`, falling back to `router.default_urgency`.
pub fn extract_request_urgency(headers: &axum::http::HeaderMap, cfg: &Config) -> String {
    headers
        .get("X-LOCAILITY-Urgency")
        .and_then(|v| v.to_str().ok())
        .and_then(RequestUrgency::parse)
        .unwrap_or(cfg.router.default_urgency)
        .as_str()
        .to_string()
}

/// True when `rt` is a specialized non-default backend engine worth surfacing beside the tier.
pub fn is_specialized_runtime(rt: &str) -> bool {
    !rt.trim().is_empty()
        && !matches!(
            rt.trim().to_ascii_lowercase().as_str(),
            "llamacpp" | "llama.cpp" | "static"
        )
}

/// Build a compact `[mode]` or `[mode/runtime]` tag for CLI status and top output.
pub fn format_cli_mode_tag(mode: Option<&str>, runtime: Option<&str>) -> String {
    let Some(mode) = mode.map(str::trim).filter(|m| !m.is_empty()) else {
        return String::new();
    };
    let m = mode.to_ascii_lowercase();
    match runtime.map(str::trim).filter(|rt| !rt.is_empty()) {
        Some(rt) if is_specialized_runtime(rt) => format!("[{m}/{rt}]"),
        _ => format!("[{m}]"),
    }
}

/// Attach `execution_mode` and `runtime` to FIFO `task_queue` entries.
pub fn enrich_task_queue_entries(cfg: &Config, entries: &mut [Value]) {
    for entry in entries.iter_mut() {
        let Some(model) = entry
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let (mode, runtime) = model_mode_and_runtime(cfg, &model, None);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("execution_mode".to_string(), json!(mode));
            obj.insert("runtime".to_string(), json!(runtime));
        }
    }
}

/// Attach `model_detail`, `execution_mode`, `runtime`, and fallback `urgency`
/// to `upcoming` and `interrupted` prompt entries.
pub fn enrich_queued_prompt_entries(
    cfg: &Config,
    entries: &mut [Value],
    details: &BTreeMap<String, String>,
) {
    let hw_profile = cfg.profile.as_deref().unwrap_or("");
    for entry in entries.iter_mut() {
        let Some(model) = entry
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let slot_opt = entry
            .get("slot")
            .and_then(Value::as_str)
            .map(str::to_string);
        let (mode, runtime) = match slot_opt
            .as_deref()
            .and_then(|name| cfg.slots.iter().find(|s| s.name == name))
        {
            Some(cs) => slot_mode_and_runtime(
                cfg,
                &cs.name,
                effective_device(cs, hw_profile),
                Some(&model),
            ),
            None => model_mode_and_runtime(cfg, &model, None),
        };
        if let Some(obj) = entry.as_object_mut() {
            if let Some(detail) = details.get(&model) {
                obj.insert("model_detail".to_string(), json!(detail));
            }
            obj.insert("execution_mode".to_string(), json!(mode));
            obj.insert("runtime".to_string(), json!(runtime));
            let has_urgency = obj
                .get("urgency")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_urgency {
                obj.insert(
                    "urgency".to_string(),
                    json!(cfg.router.default_urgency.as_str()),
                );
            }
        }
    }
}

/// Extract an explicit zero-token prompt UUID or idempotency token from headers.
pub fn extract_prompt_id_header(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get("X-LOCAILITY-Prompt-Id")
        .or_else(|| headers.get("Idempotency-Key"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ModelSpec;
    use axum::http::{HeaderMap, HeaderValue};

    fn base_cfg() -> Config {
        let mut moe = ModelSpec {
            memory_gib: 16.0,
            execution_mode: ExecutionMode::Hybrid,
            runtime: Some("ktransformers".to_string()),
            ..Default::default()
        };
        moe.source = Some("unsloth/Qwen3-MoE-GGUF:Q4_K_M".to_string());

        let mut models = BTreeMap::new();
        models.insert("moe".to_string(), moe);

        let mut cpu_slot = SlotConfig {
            name: "cpu0".to_string(),
            device: Some("cpu".to_string()),
            memory_gib: 32.0,
            ..Default::default()
        };
        cpu_slot.runtime = Some("ik_llamacpp".to_string());

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            slots: vec![
                SlotConfig {
                    name: "gpu0".to_string(),
                    memory_gib: 24.0,
                    ..Default::default()
                },
                cpu_slot,
            ],
            models,
            ..Default::default()
        };
        cfg.router.default_urgency = RequestUrgency::Normal;
        cfg
    }

    #[test]
    fn slot_and_model_mode_and_runtime_resolve_cleanly() {
        let cfg = base_cfg();
        assert_eq!(
            slot_mode_and_runtime(&cfg, "gpu0", "gpu", Some("moe")),
            ("hybrid".to_string(), "ktransformers".to_string())
        );
        assert_eq!(
            slot_mode_and_runtime(&cfg, "cpu0", "cpu", None),
            ("cpu".to_string(), "ik_llamacpp".to_string())
        );
        assert_eq!(
            model_mode_and_runtime(&cfg, "moe", None),
            ("hybrid".to_string(), "ktransformers".to_string())
        );
        assert_eq!(
            model_mode_and_runtime(&cfg, "unknown", Some("nvme")),
            ("nvme".to_string(), "llamacpp".to_string())
        );
    }

    #[test]
    fn extract_request_urgency_and_cli_tag_formatting() {
        let mut cfg = base_cfg();
        cfg.router.default_urgency = RequestUrgency::Background;

        let mut headers = HeaderMap::new();
        headers.insert(
            "X-LOCAILITY-Urgency",
            HeaderValue::from_static("interactive"),
        );
        assert_eq!(extract_request_urgency(&headers, &cfg), "interactive");
        assert_eq!(
            extract_request_urgency(&HeaderMap::new(), &cfg),
            "background"
        );

        assert_eq!(format_cli_mode_tag(Some("gpu"), Some("llamacpp")), "[gpu]");
        assert_eq!(
            format_cli_mode_tag(Some("hybrid"), Some("ktransformers")),
            "[hybrid/ktransformers]"
        );
        assert_eq!(format_cli_mode_tag(None, Some("vllm")), "");
    }

    #[test]
    fn enrich_queued_and_task_queue_entries_populate_all_fields() {
        let cfg = base_cfg();
        let mut details = BTreeMap::new();
        details.insert("moe".to_string(), "Qwen3-MoE-GGUF:Q4_K_M".to_string());

        let mut entries = vec![
            json!({"model": "moe", "slot": "gpu0"}),
            json!({"model": "other", "slot": "cpu0", "urgency": "interactive"}),
        ];
        enrich_queued_prompt_entries(&cfg, &mut entries, &details);
        assert_eq!(entries[0]["model_detail"], json!("Qwen3-MoE-GGUF:Q4_K_M"));
        assert_eq!(entries[0]["execution_mode"], json!("hybrid"));
        assert_eq!(entries[0]["runtime"], json!("ktransformers"));
        assert_eq!(entries[0]["urgency"], json!("normal"));
        assert_eq!(entries[1]["execution_mode"], json!("cpu"));
        assert_eq!(entries[1]["runtime"], json!("ik_llamacpp"));
        assert_eq!(entries[1]["urgency"], json!("interactive"));

        let mut tq = vec![json!({"task": "t1", "model": "moe", "wait_s": 3})];
        enrich_task_queue_entries(&cfg, &mut tq);
        assert_eq!(tq[0]["execution_mode"], json!("hybrid"));
        assert_eq!(tq[0]["runtime"], json!("ktransformers"));
    }
}
