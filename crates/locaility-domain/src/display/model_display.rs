// crates/locaility-domain/src/display/model_display.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sanitized model-artifact display helpers for dashboard and admin views.
//!
//! Converts a configured `ModelSpec` (`source` or `api_model`) into a compact
//! basename/artifact label (for example `Qwen3.5-27B-GGUF:Q4_K_M` or
//! `qwen3-8b-q4_k_m.gguf`) by stripping local directory prefixes, home paths,
//! Windows drive prefixes, URL schemes/hosts, and query parameters.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::config::{Config, ModelSpec};

/// Extract a sanitized, PII-free basename/artifact identifier from a raw
/// model source or API model string. Strips local directory prefixes (`/home/...`,
/// `~/...`, `C:\Users\...`), URL prefixes (`https://...`), and organization
/// prefixes (`unsloth/Qwen3.5-27B-GGUF:Q4_K_M` -> `Qwen3.5-27B-GGUF:Q4_K_M`).
pub fn sanitize_source_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    // Drop any query string or fragment if a URL was passed.
    let no_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    let tail = no_query
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(no_query)
        .trim();
    if tail.is_empty() || tail == "." || tail == ".." {
        return None;
    }
    // Reject bare Windows drive roots like "C:".
    if tail.len() == 2 && tail.ends_with(':') && tail.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    Some(tail.to_string())
}

/// Resolve the sanitized underlying artifact label for a `ModelSpec`, falling
/// back from `source` to `api_model`. Returns `None` when no detail exists or
/// when it is case-insensitively identical to `alias`.
pub fn model_detail_for_spec(alias: &str, spec: &ModelSpec) -> Option<String> {
    let candidate = spec
        .source
        .as_deref()
        .and_then(sanitize_source_str)
        .or_else(|| spec.api_model.as_deref().and_then(sanitize_source_str))?;
    if candidate.eq_ignore_ascii_case(alias.trim()) {
        return None;
    }
    Some(candidate)
}

/// Build a sorted `{ alias -> sanitized_detail }` map for all configured models
/// whose sanitized artifact label differs from the alias.
pub fn model_display_map(cfg: &Config) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (alias, spec) in &cfg.models {
        if let Some(detail) = model_detail_for_spec(alias, spec) {
            out.insert(alias.clone(), detail);
        }
    }
    out
}

/// Attach `"model_detail"` to each JSON object in `entries` whose `"model"`
/// field matches an entry in `details`.
pub fn attach_model_details(entries: &mut [Value], details: &BTreeMap<String, String>) {
    if details.is_empty() {
        return;
    }
    for entry in entries {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        let Some(alias) = obj.get("model").and_then(Value::as_str) else {
            continue;
        };
        if let Some(detail) = details.get(alias) {
            obj.insert("model_detail".to_string(), json!(detail));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_with(source: Option<&str>, api_model: Option<&str>) -> ModelSpec {
        let mut s: ModelSpec = serde_json::from_value(json!({})).expect("default ModelSpec");
        s.source = source.map(str::to_string);
        s.api_model = api_model.map(str::to_string);
        s
    }

    #[test]
    fn sanitizes_hf_repo_with_quant() {
        assert_eq!(
            sanitize_source_str("unsloth/Qwen3.5-27B-GGUF:Q4_K_M").as_deref(),
            Some("Qwen3.5-27B-GGUF:Q4_K_M")
        );
    }

    #[test]
    fn strips_unix_home_and_tilde_paths() {
        let unix_path = concat!("/", "home", "/alice/models/qwen3-8b-q4_k_m.gguf");
        assert_eq!(
            sanitize_source_str(unix_path).as_deref(),
            Some("qwen3-8b-q4_k_m.gguf")
        );
        assert_eq!(
            sanitize_source_str("~/models/Qwen3-Coder-30B-A3B.gguf").as_deref(),
            Some("Qwen3-Coder-30B-A3B.gguf")
        );
    }

    #[test]
    fn strips_windows_paths_and_urls() {
        assert_eq!(
            sanitize_source_str(r"C:\Users\bob\models\qwen3-4b.gguf").as_deref(),
            Some("qwen3-4b.gguf")
        );
        assert_eq!(
            sanitize_source_str("https://internal.example/models/llama.gguf?token=secret")
                .as_deref(),
            Some("llama.gguf")
        );
    }

    #[test]
    fn handles_empty_and_falls_back_to_api_model() {
        assert_eq!(sanitize_source_str(""), None);
        assert_eq!(sanitize_source_str("   "), None);
        assert_eq!(sanitize_source_str("C:\\"), None);
        let s = spec_with(None, Some("qwen3:32b-instruct-q4_K_M"));
        assert_eq!(
            model_detail_for_spec("qwen", &s).as_deref(),
            Some("qwen3:32b-instruct-q4_K_M")
        );
    }

    #[test]
    fn omits_detail_when_identical_to_alias() {
        let s = spec_with(Some("qwen3-0.6b"), None);
        assert_eq!(model_detail_for_spec("qwen3-0.6b", &s), None);
        assert_eq!(model_detail_for_spec("QWEN3-0.6B", &s), None);
    }

    #[test]
    fn attach_model_details_enriches_matching_entries_only() {
        let mut map = BTreeMap::new();
        map.insert("qwen".to_string(), "Qwen3.5-27B-GGUF:Q4_K_M".to_string());
        let mut slots = vec![
            json!({"name": "slot1", "model": "qwen"}),
            json!({"name": "slot2", "model": null}),
            json!({"name": "slot3", "model": "other"}),
        ];
        attach_model_details(&mut slots, &map);
        assert_eq!(slots[0]["model_detail"], "Qwen3.5-27B-GGUF:Q4_K_M");
        assert!(slots[1].get("model_detail").is_none());
        assert!(slots[2].get("model_detail").is_none());
    }
}
