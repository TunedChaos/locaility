// crates/locaility-cli/src/bench/cloud_providers_alt.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Google Gemini and Anthropic direct SSE streaming clients for `locaility bench cloud`.

use serde_json::{json, Value};

use crate::bench::cloud_http::{stream_sse_with_retry, truncate_utf8};
use crate::bench::cloud_providers::{finalize_metrics, ProviderCallOpts, ProviderMetrics};

pub fn call_gemini(opts: &ProviderCallOpts<'_>) -> Result<ProviderMetrics, String> {
    let key = opts
        .api_key_override
        .map(str::to_string)
        .or_else(|| std::env::var("GEMINI_API_KEY").ok())
        .filter(|s| !s.is_empty())
        .ok_or("GEMINI_API_KEY is not set")?;
    let base = opts
        .gemini_base_url
        .unwrap_or("https://generativelanguage.googleapis.com")
        .trim_end_matches('/');
    let url = format!(
        "{base}/v1beta/models/{}:streamGenerateContent?alt=sse",
        opts.model
    );
    let headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("x-goog-api-key".into(), key),
    ];
    let contents: Vec<Value> = opts
        .messages
        .iter()
        .map(|m| {
            let role = if m["role"].as_str() == Some("assistant") {
                "model"
            } else {
                "user"
            };
            json!({"role": role, "parts": [{"text": m["content"]}]})
        })
        .collect();
    let mut cands = Vec::new();
    if !opts.effort.is_empty() && opts.effort != "none" {
        cands.push((
            opts.effort.to_string(),
            json!({
                "contents": contents,
                "generationConfig": {
                    "maxOutputTokens": opts.max_tokens,
                    "thinkingConfig": {"thinkingLevel": opts.effort.to_ascii_uppercase(), "includeThoughts": true},
                },
            }),
        ));
    }
    cands.push((
        "default".to_string(),
        json!({"contents": contents, "generationConfig": {"maxOutputTokens": opts.max_tokens}}),
    ));

    for (idx, (eff, body)) in cands.iter().enumerate() {
        let mut text = String::new();
        let mut first_any_ms = None;
        let mut first_vis_ms = None;
        let mut meta: Option<Value> = None;
        let body_bytes = serde_json::to_vec(body).unwrap_or_default();
        let resp = stream_sse_with_retry(
            &url,
            "POST",
            &headers,
            Some(&body_bytes),
            240,
            |_ev, raw, elapsed_ms| {
                let Ok(chunk) = serde_json::from_str::<Value>(raw) else {
                    return;
                };
                if let Some(m) = chunk.get("usageMetadata") {
                    meta = Some(m.clone());
                }
                if let Some(parts) = chunk
                    .pointer("/candidates/0/content/parts")
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        let Some(pt) = part
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        if first_any_ms.is_none() {
                            first_any_ms = Some(elapsed_ms);
                        }
                        if part.get("thought").and_then(Value::as_bool) == Some(true) {
                            continue;
                        }
                        if first_vis_ms.is_none() {
                            first_vis_ms = Some(elapsed_ms);
                        }
                        text.push_str(pt);
                    }
                }
            },
        )?;
        if resp.status == 400 && idx + 1 < cands.len() {
            continue;
        }
        if !(200..300).contains(&resp.status) {
            let snippet = truncate_utf8(&resp.raw_error_body, 400);
            return Err(format!("HTTP {}: {snippet}", resp.status));
        }
        let in_tok = meta
            .as_ref()
            .and_then(|m| m.get("promptTokenCount").and_then(Value::as_u64))
            .unwrap_or(0);
        let cached = meta
            .as_ref()
            .and_then(|m| m.get("cachedContentTokenCount").and_then(Value::as_u64))
            .unwrap_or(0);
        let vis_out = meta
            .as_ref()
            .and_then(|m| m.get("candidatesTokenCount").and_then(Value::as_u64))
            .unwrap_or(0);
        let think_tok = meta
            .as_ref()
            .and_then(|m| m.get("thoughtsTokenCount").and_then(Value::as_u64))
            .unwrap_or(0);
        return Ok(finalize_metrics(
            ProviderMetrics {
                text,
                input_tokens: in_tok,
                cached_tokens: cached,
                visible_output_tokens: vis_out,
                thinking_tokens: think_tok,
                thinking_estimated: false,
                billed_output_tokens: vis_out + think_tok,
                ttft_ms: first_any_ms.unwrap_or(resp.wall_ms),
                ttft_visible_ms: first_vis_ms.unwrap_or(resp.wall_ms),
                wall_ms: 0,
                predicted_tps: None,
                eff_tok_per_sec: 0.0,
                visible_stream_tok_per_sec: 0.0,
                overall_tok_per_sec: 0.0,
                effective_effort: eff.clone(),
                served_slot: None,
                queue_ms: 0,
            },
            resp.wall_ms,
        ));
    }
    Err("Gemini attempts exhausted".into())
}

pub fn call_anthropic(opts: &ProviderCallOpts<'_>) -> Result<ProviderMetrics, String> {
    let key = opts
        .api_key_override
        .map(str::to_string)
        .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
        .filter(|s| !s.is_empty())
        .ok_or("ANTHROPIC_API_KEY is not set")?;
    let headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("x-api-key".into(), key),
        ("anthropic-version".into(), "2023-06-01".into()),
    ];
    let mut cands = Vec::new();
    if !opts.effort.is_empty() && opts.effort != "none" && !opts.model.contains("haiku") {
        cands.push((
            opts.effort.to_string(),
            json!({
                "model": opts.model,
                "messages": opts.messages,
                "max_tokens": opts.max_tokens,
                "stream": true,
                "thinking": {"type": "adaptive"},
                "output_config": {"effort": opts.effort},
            }),
        ));
        let budget = (opts.max_tokens / 2).min(2048);
        cands.push((
            format!("budget-{budget}"),
            json!({
                "model": opts.model,
                "messages": opts.messages,
                "max_tokens": opts.max_tokens,
                "stream": true,
                "thinking": {"type": "enabled", "budget_tokens": budget},
            }),
        ));
    }
    cands.push((
        "default".to_string(),
        json!({"model": opts.model, "messages": opts.messages, "max_tokens": opts.max_tokens, "stream": true}),
    ));

    for (idx, (eff, body)) in cands.iter().enumerate() {
        let mut text = String::new();
        let mut think_chars = 0usize;
        let mut first_any_ms = None;
        let mut first_vis_ms = None;
        let (mut in_tok, mut cached, mut billed_out) = (0u64, 0u64, 0u64);
        let body_bytes = serde_json::to_vec(body).unwrap_or_default();
        let resp = stream_sse_with_retry(
            "https://api.anthropic.com/v1/messages",
            "POST",
            &headers,
            Some(&body_bytes),
            240,
            |ev, raw, elapsed_ms| {
                let Ok(chunk) = serde_json::from_str::<Value>(raw) else {
                    return;
                };
                let ty = chunk.get("type").and_then(Value::as_str).unwrap_or(ev);
                if ty == "message_start" {
                    in_tok = chunk
                        .pointer("/message/usage/input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    cached = chunk
                        .pointer("/message/usage/cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                } else if ty == "content_block_delta" {
                    let d_ty = chunk
                        .pointer("/delta/type")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if d_ty == "thinking_delta" {
                        if let Some(t) = chunk
                            .pointer("/delta/thinking")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            if first_any_ms.is_none() {
                                first_any_ms = Some(elapsed_ms);
                            }
                            think_chars += t.len();
                        }
                    } else if d_ty == "text_delta" {
                        if let Some(t) = chunk
                            .pointer("/delta/text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            if first_any_ms.is_none() {
                                first_any_ms = Some(elapsed_ms);
                            }
                            if first_vis_ms.is_none() {
                                first_vis_ms = Some(elapsed_ms);
                            }
                            text.push_str(t);
                        }
                    }
                } else if ty == "message_delta" {
                    if let Some(o) = chunk
                        .pointer("/usage/output_tokens")
                        .and_then(Value::as_u64)
                    {
                        billed_out = o;
                    }
                }
            },
        )?;
        if resp.status == 400 && idx + 1 < cands.len() {
            continue;
        }
        if !(200..300).contains(&resp.status) {
            let snippet = truncate_utf8(&resp.raw_error_body, 400);
            return Err(format!("HTTP {}: {snippet}", resp.status));
        }
        let think_est = think_chars > 0;
        let think_tok = if think_est && billed_out > 0 {
            ((billed_out as f64) * (think_chars as f64 / (think_chars + text.len()) as f64)).round()
                as u64
        } else {
            0
        };
        return Ok(finalize_metrics(
            ProviderMetrics {
                text,
                input_tokens: in_tok,
                cached_tokens: cached,
                visible_output_tokens: billed_out.saturating_sub(think_tok),
                thinking_tokens: think_tok,
                thinking_estimated: think_est,
                billed_output_tokens: billed_out,
                ttft_ms: first_any_ms.unwrap_or(resp.wall_ms),
                ttft_visible_ms: first_vis_ms.unwrap_or(resp.wall_ms),
                wall_ms: 0,
                predicted_tps: None,
                eff_tok_per_sec: 0.0,
                visible_stream_tok_per_sec: 0.0,
                overall_tok_per_sec: 0.0,
                effective_effort: eff.clone(),
                served_slot: None,
                queue_ms: 0,
            },
            resp.wall_ms,
        ));
    }
    Err("Anthropic attempts exhausted".into())
}
