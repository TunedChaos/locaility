// crates/locaility-domain/src/profiles/model_intel_sources.rs
//! Parsers and compactor for external model intelligence feeds:
//! OpenRouter `/api/v1/models`, `yyh-001/llm-value-rankings`, optional BYOK
//! Artificial Analysis (`ARTIFICIAL_ANALYSIS_API_KEY` env only), unified HF Hub
//! sizing metadata, and opt-in `ai-model-directory` / `free-ai-models`.

use serde_json::Value;

use super::model_intel::{
    canonicalize_model_key, ModelIntelBundle, ModelIntelEntry, ModelIntelSourceAttribution,
};

fn record_source(bundle: &mut ModelIntelBundle, name: &str, url: &str, license: &str, now: u64) {
    if let Some(existing) = bundle.sources.iter_mut().find(|s| s.name == name) {
        existing.fetched_at_epoch = now;
        existing.url = url.to_string();
    } else {
        bundle.sources.push(ModelIntelSourceAttribution {
            name: name.to_string(),
            url: url.to_string(),
            license: license.to_string(),
            fetched_at_epoch: now,
        });
    }
}

fn parse_num(val: Option<&Value>) -> Option<f64> {
    val.and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
    .filter(|v| v.is_finite())
}

fn clamp_quality(raw: Option<f64>) -> Option<f64> {
    raw.filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| if v <= 1.0 { v * 100.0 } else { v }.clamp(0.0, 100.0))
}

fn upsert_entry<'a>(
    bundle: &'a mut ModelIntelBundle,
    raw_id: &str,
) -> Option<&'a mut ModelIntelEntry> {
    let key = canonicalize_model_key(raw_id);
    if key.is_empty() {
        return None;
    }
    Some(
        bundle
            .models
            .entry(key.clone())
            .or_insert_with(|| ModelIntelEntry {
                canonical_id: key,
                ..ModelIntelEntry::default()
            }),
    )
}

pub fn merge_openrouter_json(bundle: &mut ModelIntelBundle, val: &Value, now_epoch: u64) {
    record_source(
        bundle,
        "openrouter",
        "https://openrouter.ai/api/v1/models",
        "Public API Metadata",
        now_epoch,
    );
    let Some(arr) = val
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
    else {
        return;
    };
    for item in arr {
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let Some(entry) = upsert_entry(bundle, id) else {
            continue;
        };
        entry.openrouter_id = Some(id.to_string());
        if let Some(ctx) = item.get("context_length").and_then(Value::as_u64) {
            if ctx > 0 {
                entry.context_length = Some(ctx as usize);
            }
        }
        if let Some(params) = item.get("supported_parameters").and_then(Value::as_array) {
            for p in params.iter().filter_map(Value::as_str) {
                let s = p.trim().to_string();
                if !s.is_empty() && !entry.supported_parameters.contains(&s) {
                    entry.supported_parameters.push(s);
                }
            }
        }
        let raw_p = parse_num(item.pointer("/pricing/prompt"));
        let raw_c = parse_num(item.pointer("/pricing/completion"));
        if id.ends_with(":free")
            || (raw_p.is_some_and(|v| v == 0.0) && raw_c.is_some_and(|v| v == 0.0))
        {
            entry.is_free_tier = true;
        }
        if let Some(p) = raw_p.filter(|v| *v > 0.0) {
            entry.prompt_price_per_mtok = Some(p * 1_000_000.0);
        }
        if let Some(c) = raw_c.filter(|v| *v > 0.0) {
            entry.completion_price_per_mtok = Some(c * 1_000_000.0);
        }
        if let Some(hf) = item
            .get("hugging_face_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.contains('/'))
        {
            if entry.hf_repo_id.is_none() {
                entry.hf_repo_id = Some(hf.to_string());
            }
        }
    }
}

pub fn merge_llm_value_rankings_json(bundle: &mut ModelIntelBundle, val: &Value, now_epoch: u64) {
    record_source(
        bundle,
        "llm-value-rankings",
        "https://github.com/yyh-001/llm-value-rankings",
        "MIT",
        now_epoch,
    );
    let Some(arr) = val
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| val.get("data").and_then(Value::as_array))
        .or_else(|| val.as_array())
    else {
        return;
    };
    for item in arr {
        let Some(id) = item
            .get("id")
            .or_else(|| item.get("slug"))
            .or_else(|| item.get("model_id"))
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(entry) = upsert_entry(bundle, id) else {
            continue;
        };
        if let Some(hf) = item
            .get("hf_repo")
            .or_else(|| item.get("hugging_face_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.contains('/'))
        {
            if entry.hf_repo_id.is_none() {
                entry.hf_repo_id = Some(hf.to_string());
            }
        }
        if entry.context_length.is_none() {
            if let Some(ctx) = item.get("context_length").and_then(Value::as_u64) {
                if ctx > 0 {
                    entry.context_length = Some(ctx as usize);
                }
            }
        }
        if entry.prompt_price_per_mtok.is_none() {
            if let Some(p) = parse_num(item.pointer("/pricing/prompt")).filter(|v| *v > 0.0) {
                entry.prompt_price_per_mtok = Some(p);
            }
        }
        if entry.completion_price_per_mtok.is_none() {
            if let Some(c) = parse_num(item.pointer("/pricing/completion")).filter(|v| *v > 0.0) {
                entry.completion_price_per_mtok = Some(c);
            }
        }
        if let Some(v) = clamp_quality(
            parse_num(item.get("coding_index"))
                .or_else(|| parse_num(item.get("quality_coding")))
                .or_else(|| parse_num(item.pointer("/evaluations/coding"))),
        ) {
            entry.quality_coding = Some(v);
        }
        if let Some(v) = clamp_quality(
            parse_num(item.get("reasoning_index"))
                .or_else(|| parse_num(item.get("quality_reasoning")))
                .or_else(|| parse_num(item.pointer("/evaluations/math"))),
        ) {
            entry.quality_reasoning = Some(v);
        }
        if let Some(v) = clamp_quality(
            parse_num(item.get("intelligence_index"))
                .or_else(|| parse_num(item.get("intelligence_score")))
                .or_else(|| parse_num(item.get("quality_intelligence")))
                .or_else(|| parse_num(item.get("quality_score"))),
        ) {
            entry.quality_intelligence = Some(v);
        }
        if let Some(tps) = parse_num(item.get("median_tps"))
            .or_else(|| parse_num(item.get("speed")))
            .or_else(|| parse_num(item.get("output_tokens_per_second")))
            .filter(|v| *v > 0.0)
        {
            entry.median_tps = Some(tps);
        }
        if let Some(ttft_ms) = parse_num(item.get("ttft_ms"))
            .or_else(|| parse_num(item.get("time_to_first_token_ms")))
            .filter(|v| *v > 0.0)
            .or_else(|| {
                parse_num(item.get("ttft")).filter(|v| *v > 0.0).map(|s| {
                    if s < 120.0 {
                        s * 1000.0
                    } else {
                        s
                    }
                })
            })
        {
            entry.ttft_ms = Some(ttft_ms);
        }
    }
}

pub fn merge_artificial_analysis_json(bundle: &mut ModelIntelBundle, val: &Value, now_epoch: u64) {
    record_source(
        bundle,
        "artificial-analysis-byok",
        "https://artificialanalysis.ai",
        "BYOK API (env ARTIFICIAL_ANALYSIS_API_KEY)",
        now_epoch,
    );
    merge_llm_value_rankings_json(bundle, val, now_epoch);
}

pub fn merge_hf_sizing_json(bundle: &mut ModelIntelBundle, val: &Value, now_epoch: u64) {
    record_source(
        bundle,
        "huggingface-hub",
        "https://huggingface.co",
        "Public Hub Metadata",
        now_epoch,
    );
    let single_buf: [Value; 1];
    let items: &[Value] = if let Some(arr) = val
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
    {
        arr.as_slice()
    } else if val.is_object()
        && (val.get("id").is_some()
            || val.get("modelId").is_some()
            || val.get("hf_repo_id").is_some()
            || val.get("canonical_id").is_some())
    {
        single_buf = [val.clone()];
        &single_buf
    } else {
        return;
    };
    for item in items {
        let Some(id) = item
            .get("canonical_id")
            .or_else(|| item.get("hf_repo_id"))
            .or_else(|| item.get("id"))
            .or_else(|| item.get("modelId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(entry) = upsert_entry(bundle, id) else {
            continue;
        };
        if let Some(hf) = item
            .get("hf_repo_id")
            .or_else(|| item.get("id"))
            .or_else(|| item.get("modelId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.contains('/'))
        {
            entry.hf_repo_id = Some(hf.to_string());
        }
        let raw_total_params = parse_num(item.pointer("/safetensors/total"))
            .or_else(|| parse_num(item.pointer("/gguf/total")))
            .filter(|v| *v > 10_000_000.0)
            .map(|v| v / 1_000_000_000.0);
        if let Some(pb) = parse_num(item.get("param_count_b"))
            .filter(|v| *v > 0.0)
            .or(raw_total_params)
            .or_else(|| crate::selector::parse_params_b_from_text(id))
        {
            entry.param_count_b = Some(pb);
        }
        if let Some(ab) = parse_num(item.get("active_param_b")).filter(|v| *v > 0.0) {
            entry.active_param_b = Some(ab);
        }
        if let Some(q) = item
            .get("default_quant")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            entry.default_quant = Some(q.to_string());
        }
    }
}

fn merge_directory_item(
    bundle: &mut ModelIntelBundle,
    provider_prefix: Option<&str>,
    fallback_key: Option<&str>,
    item: &Value,
    added: &mut usize,
    max_entries: usize,
) {
    if *added >= max_entries {
        return;
    }
    let raw_id = item
        .get("id")
        .or_else(|| item.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(fallback_key);
    let Some(rid) = raw_id else {
        return;
    };
    let full_id = match provider_prefix {
        Some(p) if !p.is_empty() && !rid.contains('/') => format!("{p}/{rid}"),
        _ => rid.to_string(),
    };
    let key = canonicalize_model_key(&full_id);
    let already = bundle.models.contains_key(&key);
    let Some(entry) = upsert_entry(bundle, &full_id) else {
        return;
    };
    if !already {
        *added += 1;
    }
    if entry.context_length.is_none() {
        if let Some(ctx) = item
            .get("context_length")
            .or_else(|| item.pointer("/limit/context"))
            .and_then(Value::as_u64)
        {
            if ctx > 0 {
                entry.context_length = Some(ctx as usize);
            }
        }
    }
    if entry.prompt_price_per_mtok.is_none() {
        if let Some(p) = parse_num(item.get("input_cost_per_1m"))
            .or_else(|| parse_num(item.pointer("/pricing/input")))
            .filter(|v| *v > 0.0)
        {
            entry.prompt_price_per_mtok = Some(p);
        }
    }
    if entry.completion_price_per_mtok.is_none() {
        if let Some(c) = parse_num(item.get("output_cost_per_1m"))
            .or_else(|| parse_num(item.pointer("/pricing/output")))
            .filter(|v| *v > 0.0)
        {
            entry.completion_price_per_mtok = Some(c);
        }
    }
    if item.pointer("/features/tool_call").and_then(Value::as_bool) == Some(true)
        && !entry.supported_parameters.iter().any(|p| p == "tools")
    {
        entry.supported_parameters.push("tools".to_string());
    }
    if item
        .pointer("/features/structured_output")
        .and_then(Value::as_bool)
        == Some(true)
        && !entry
            .supported_parameters
            .iter()
            .any(|p| p == "structured_outputs")
    {
        entry
            .supported_parameters
            .push("structured_outputs".to_string());
    }
}

pub fn merge_ai_model_directory_compacted(
    bundle: &mut ModelIntelBundle,
    val: &Value,
    max_entries: usize,
    now_epoch: u64,
) {
    record_source(
        bundle,
        "ai-model-directory",
        "https://github.com/The-Best-Codes/ai-model-directory",
        "MIT",
        now_epoch,
    );
    let mut added = 0usize;
    if let Some(arr) = val
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
    {
        for item in arr {
            if added >= max_entries {
                break;
            }
            merge_directory_item(bundle, None, None, item, &mut added, max_entries);
        }
        return;
    }
    if let Some(providers) = val.as_object() {
        for (prov_key, prov_obj) in providers {
            if added >= max_entries {
                break;
            }
            let Some(models_obj) = prov_obj.get("models").and_then(Value::as_object) else {
                continue;
            };
            let prov_id = prov_obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(prov_key.as_str());
            for (m_key, item) in models_obj {
                if added >= max_entries {
                    break;
                }
                merge_directory_item(
                    bundle,
                    Some(prov_id),
                    Some(m_key.as_str()),
                    item,
                    &mut added,
                    max_entries,
                );
            }
        }
    }
}

pub fn merge_free_ai_models_json(bundle: &mut ModelIntelBundle, val: &Value, now_epoch: u64) {
    record_source(
        bundle,
        "free-ai-models",
        "https://github.com/ClawLabsAI/free-ai-models",
        "MIT",
        now_epoch,
    );
    let Some(arr) = val
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
    else {
        return;
    };
    for item in arr {
        let Some(id) = item
            .get("id")
            .or_else(|| item.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let free_id = if id.ends_with(":free") {
            id.to_string()
        } else {
            format!("{id}:free")
        };
        if let Some(entry) = upsert_entry(bundle, &free_id) {
            entry.is_free_tier = true;
            if entry.context_length.is_none() {
                if let Some(ctx) = item
                    .get("context_window")
                    .or_else(|| item.get("context_length"))
                    .and_then(Value::as_u64)
                    .filter(|&c| c > 0)
                {
                    entry.context_length = Some(ctx as usize);
                }
            }
            if item.get("supports_tools").and_then(Value::as_bool) == Some(true)
                && !entry.supported_parameters.iter().any(|p| p == "tools")
            {
                entry.supported_parameters.push("tools".to_string());
            }
            if item
                .get("supports_structured_outputs")
                .and_then(Value::as_bool)
                == Some(true)
                && !entry
                    .supported_parameters
                    .iter()
                    .any(|p| p == "structured_outputs")
            {
                entry
                    .supported_parameters
                    .push("structured_outputs".to_string());
            }
            if entry.quality_intelligence.is_none() {
                if let Some(q) = clamp_quality(
                    parse_num(item.get("quality")).or_else(|| parse_num(item.get("score"))),
                ) {
                    entry.quality_intelligence = Some(q);
                }
            }
            if entry.param_count_b.is_none() {
                if let Some(pb) = parse_num(item.pointer("/hf/paramsB")).filter(|v| *v > 0.0) {
                    entry.param_count_b = Some(pb);
                }
            }
        }
    }
}
