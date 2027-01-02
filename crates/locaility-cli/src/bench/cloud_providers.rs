// crates/locaility-cli/src/bench/cloud_providers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming SSE provider clients for `locaility bench cloud` across the local
//! LocAIlity gateway, Google Gemini, OpenAI (Chat + Responses), Anthropic, and
//! OpenRouter, using `cloud_http` stdin-header `curl -K -` calls.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::bench::cloud_http::{request_json, stream_sse_with_retry, truncate_utf8};
use crate::bench::cloud_profiles::step_down_max_tokens;
use crate::node_transport::sha256;

fn responses_only_models() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn bench_run_id() -> &'static str {
    static RUN_ID: OnceLock<String> = OnceLock::new();
    RUN_ID.get_or_init(|| crate::kit::random_hex(6))
}

pub fn bench_task_tag(task_id: &str) -> String {
    format!("bench-{}-{task_id}", bench_run_id())
}

pub struct ProviderCallOpts<'a> {
    pub provider: &'a str,
    pub gateway_url: &'a str,
    pub gemini_base_url: Option<&'a str>,
    pub api_key_override: Option<&'a str>,
    pub model: &'a str,
    pub messages: &'a [Value],
    pub max_tokens: u64,
    pub effort: &'a str,
    pub task_id: &'a str,
    pub profile_header: &'a str,
    pub task_kind: &'a str,
}

#[derive(Debug, Clone)]
pub struct ProviderMetrics {
    pub text: String,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub visible_output_tokens: u64,
    pub thinking_tokens: u64,
    pub thinking_estimated: bool,
    pub billed_output_tokens: u64,
    pub ttft_ms: f64,
    pub ttft_visible_ms: f64,
    pub wall_ms: u64,
    pub predicted_tps: Option<f64>,
    pub eff_tok_per_sec: f64,
    pub visible_stream_tok_per_sec: f64,
    pub overall_tok_per_sec: f64,
    pub effective_effort: String,
    pub served_slot: Option<String>,
    pub queue_ms: u64,
}

fn round1(n: f64) -> f64 {
    (n * 10.0).round() / 10.0
}

pub(crate) fn finalize_metrics(mut m: ProviderMetrics, raw_wall_ms: f64) -> ProviderMetrics {
    let total_sec = (raw_wall_ms / 1000.0).max(0.001);
    let vis_win_sec = (raw_wall_ms - m.ttft_visible_ms) / 1000.0;
    let any_win_sec = (raw_wall_ms - m.ttft_ms) / 1000.0;
    let hidden_thinking = m.thinking_tokens > 0 && (m.ttft_ms - m.ttft_visible_ms).abs() < 5.0;
    let visible_tps = if m.visible_output_tokens > 0 {
        if vis_win_sec > 0.05 {
            m.visible_output_tokens as f64 / vis_win_sec
        } else {
            m.visible_output_tokens as f64 / total_sec
        }
    } else {
        0.0
    };
    let overall_tps = if m.billed_output_tokens > 0 {
        m.billed_output_tokens as f64 / total_sec
    } else {
        0.0
    };
    let eff_tps = if hidden_thinking {
        visible_tps
    } else if m.billed_output_tokens > 0 {
        if any_win_sec > 0.05 {
            m.billed_output_tokens as f64 / any_win_sec
        } else {
            overall_tps
        }
    } else {
        0.0
    };
    m.ttft_ms = round1(m.ttft_ms);
    m.ttft_visible_ms = round1(m.ttft_visible_ms);
    m.wall_ms = raw_wall_ms.round().max(0.0) as u64;
    m.eff_tok_per_sec = round1(eff_tps);
    m.visible_stream_tok_per_sec = round1(visible_tps);
    m.overall_tok_per_sec = round1(overall_tps);
    m
}

fn deterministic_prompt_uuid(task_tag: &str) -> String {
    let mut digest = sha256(format!("prompt-task:{task_tag}").as_bytes());
    digest[6] = (digest[6] & 0x0f) | 0x50;
    digest[8] = (digest[8] & 0x3f) | 0x80;
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub fn release_local_task(gateway_url: &str, task_id: &str) {
    let mut hdrs = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Ok(tok) = std::env::var("LOCAILITY_ADMIN_TOKEN") {
        if !tok.is_empty() {
            hdrs.push(("Authorization".into(), format!("Bearer {tok}")));
        }
    }
    let tag = bench_task_tag(task_id);
    let url = format!(
        "{}/admin/tasks/{tag}/release",
        gateway_url.trim_end_matches('/')
    );
    let _ = request_json(&url, "POST", &hdrs, Some(&json!({})), 5);
}

pub fn build_openai_responses_candidates(
    model: &str,
    messages: &[Value],
    max_tokens: u64,
    effort: &str,
) -> Vec<(String, Value)> {
    let input: Vec<Value> = messages
        .iter()
        .map(|m| json!({"role": m["role"], "content": m["content"]}))
        .collect();
    let mut list = Vec::new();
    if !effort.is_empty() && effort != "none" {
        list.push((
            effort.to_string(),
            json!({
                "model": model,
                "input": input,
                "max_output_tokens": max_tokens,
                "reasoning": {"effort": effort},
                "stream": true,
            }),
        ));
    }
    list.push((
        "default".to_string(),
        json!({
            "model": model,
            "input": input,
            "max_output_tokens": max_tokens,
            "stream": true,
        }),
    ));
    list
}

fn build_openai_candidates(
    model: &str,
    messages: &[Value],
    max_tokens: u64,
    effort: &str,
) -> Vec<(String, Value)> {
    let mut list = Vec::new();
    if !effort.is_empty() && effort != "none" {
        list.push((
            effort.to_string(),
            json!({
                "model": model,
                "messages": messages,
                "max_completion_tokens": max_tokens,
                "reasoning_effort": effort,
                "stream": true,
                "stream_options": {"include_usage": true},
            }),
        ));
    }
    list.push((
        "default".to_string(),
        json!({
            "model": model,
            "messages": messages,
            "max_completion_tokens": max_tokens,
            "stream": true,
            "stream_options": {"include_usage": true},
        }),
    ));
    list
}

fn build_openrouter_candidates(
    model: &str,
    messages: &[Value],
    max_tokens: u64,
    effort: &str,
) -> Vec<(String, Value)> {
    let mut list = Vec::new();
    if !effort.is_empty() && effort != "none" {
        list.push((
            effort.to_string(),
            json!({
                "model": model,
                "messages": messages,
                "temperature": 0.0,
                "max_tokens": max_tokens,
                "reasoning": {"effort": effort},
                "stream": true,
                "stream_options": {"include_usage": true},
            }),
        ));
    } else if effort == "none" {
        list.push((
            "none".to_string(),
            json!({
                "model": model,
                "messages": messages,
                "temperature": 0.0,
                "max_tokens": max_tokens,
                "reasoning": {"enabled": false},
                "stream": true,
                "stream_options": {"include_usage": true},
            }),
        ));
    }
    list.push((
        "default".to_string(),
        json!({
            "model": model,
            "messages": messages,
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "stream": true,
            "stream_options": {"include_usage": true},
        }),
    ));
    list
}

pub fn call_provider(opts: &ProviderCallOpts<'_>) -> Result<ProviderMetrics, String> {
    match opts.provider {
        "local" => call_openai_compat(opts, true, false),
        "openai" => call_openai_compat(opts, false, false),
        "openrouter" => call_openai_compat(opts, false, true),
        "gemini" => crate::bench::cloud_providers_alt::call_gemini(opts),
        "anthropic" => crate::bench::cloud_providers_alt::call_anthropic(opts),
        other => Err(format!("unsupported provider: {other}")),
    }
}

fn call_openai_compat(
    opts: &ProviderCallOpts<'_>,
    is_local: bool,
    is_openrouter: bool,
) -> Result<ProviderMetrics, String> {
    if !is_local && !is_openrouter && responses_only_models().lock().unwrap().contains(opts.model) {
        return call_openai_responses(opts);
    }

    let url = if is_local {
        format!(
            "{}/v1/chat/completions",
            opts.gateway_url.trim_end_matches('/')
        )
    } else if is_openrouter {
        "https://openrouter.ai/api/v1/chat/completions".to_string()
    } else {
        "https://api.openai.com/v1/chat/completions".to_string()
    };

    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if is_local {
        let task_tag = bench_task_tag(opts.task_id);
        headers.push(("X-LOCAILITY-Agent".into(), "bench-cloud".into()));
        headers.push(("X-LOCAILITY-Task".into(), task_tag.clone()));
        headers.push((
            "X-LOCAILITY-Prompt-Id".into(),
            deterministic_prompt_uuid(&task_tag),
        ));
        let prof_hdr = if opts.profile_header.is_empty() {
            "off"
        } else {
            opts.profile_header
        };
        headers.push(("X-LOCAILITY-Profile".into(), prof_hdr.into()));
        if !opts.task_kind.is_empty() {
            headers.push(("X-LOCAILITY-Task-Kind".into(), opts.task_kind.into()));
        }
    } else if is_openrouter {
        let key = opts
            .api_key_override
            .map(str::to_string)
            .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
            .filter(|s| !s.is_empty())
            .ok_or("OPENROUTER_API_KEY is not set")?;
        headers.push(("Authorization".into(), format!("Bearer {key}")));
        headers.push((
            "HTTP-Referer".into(),
            "https://github.com/TunedChaos/locaility".into(),
        ));
        headers.push(("X-Title".into(), "LocAIlity Benchmark".into()));
    } else {
        let key = opts
            .api_key_override
            .map(str::to_string)
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .filter(|s| !s.is_empty())
            .ok_or("OPENAI_API_KEY is not set")?;
        headers.push(("Authorization".into(), format!("Bearer {key}")));
    }

    let token_steps = if is_openrouter {
        step_down_max_tokens(opts.max_tokens)
    } else {
        vec![opts.max_tokens]
    };

    for (s_idx, &cur_max) in token_steps.iter().enumerate() {
        let attempts = if is_local {
            let mut body = json!({
                "model": opts.model,
                "messages": opts.messages,
                "max_tokens": cur_max,
                "stream": true,
                "stream_options": {"include_usage": true},
            });
            if opts.profile_header.is_empty() || opts.profile_header == "off" {
                body["temperature"] = json!(0.0);
            }
            vec![("local".to_string(), body)]
        } else if is_openrouter {
            build_openrouter_candidates(opts.model, opts.messages, cur_max, opts.effort)
        } else {
            build_openai_candidates(opts.model, opts.messages, cur_max, opts.effort)
        };

        for (a_idx, (eff, body)) in attempts.iter().enumerate() {
            let mut text = String::new();
            let mut think_chars = 0usize;
            let mut first_any_ms: Option<f64> = None;
            let mut first_vis_ms: Option<f64> = None;
            let mut usage: Option<Value> = None;
            let mut timings: Option<Value> = None;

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
                    if let Some(u) = chunk.get("usage") {
                        usage = Some(u.clone());
                    }
                    if let Some(t) = chunk.get("timings") {
                        timings = Some(t.clone());
                    }
                    let Some(delta) = chunk.pointer("/choices/0/delta") else {
                        return;
                    };
                    let reasoning = delta
                        .get("reasoning_content")
                        .or_else(|| delta.get("reasoning"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let content = delta.get("content").and_then(Value::as_str).unwrap_or("");
                    if !reasoning.is_empty() {
                        if first_any_ms.is_none() {
                            first_any_ms = Some(elapsed_ms);
                        }
                        think_chars += reasoning.len();
                    }
                    if !content.is_empty() {
                        if first_any_ms.is_none() {
                            first_any_ms = Some(elapsed_ms);
                        }
                        if first_vis_ms.is_none() {
                            first_vis_ms = Some(elapsed_ms);
                        }
                        text.push_str(content);
                    }
                },
            )?;

            if resp.status == 400 && a_idx + 1 < attempts.len() {
                continue;
            }
            if is_openrouter && resp.status == 402 && s_idx + 1 < token_steps.len() {
                break;
            }
            if !(200..300).contains(&resp.status) {
                if !is_local
                    && !is_openrouter
                    && resp.status == 404
                    && resp.raw_error_body.contains("v1/responses")
                {
                    responses_only_models()
                        .lock()
                        .unwrap()
                        .insert(opts.model.to_string());
                    return call_openai_responses(opts);
                }
                let snippet = truncate_utf8(&resp.raw_error_body, 400);
                return Err(format!("HTTP {}: {snippet}", resp.status));
            }

            let in_tok = usage
                .as_ref()
                .and_then(|u| u.get("prompt_tokens").and_then(Value::as_u64))
                .unwrap_or(0);
            let cached_tok = usage
                .as_ref()
                .and_then(|u| {
                    u.pointer("/prompt_tokens_details/cached_tokens")
                        .and_then(Value::as_i64)
                })
                .or_else(|| {
                    timings
                        .as_ref()
                        .and_then(|t| t.get("cache_n").and_then(Value::as_i64))
                })
                .unwrap_or(0)
                .max(0) as u64;
            let billed_out = usage
                .as_ref()
                .and_then(|u| u.get("completion_tokens").and_then(Value::as_u64))
                .unwrap_or(0);
            let mut think_tok = usage
                .as_ref()
                .and_then(|u| {
                    u.pointer("/completion_tokens_details/reasoning_tokens")
                        .and_then(Value::as_u64)
                })
                .unwrap_or(0);
            let mut think_est = false;
            if think_tok == 0 && think_chars > 0 && billed_out > 0 {
                think_tok = ((billed_out as f64)
                    * (think_chars as f64 / (think_chars + text.len()) as f64))
                    .round() as u64;
                think_est = true;
            }
            let vis_out = billed_out.saturating_sub(think_tok);
            let pred_tps = timings
                .as_ref()
                .and_then(|t| t.get("predicted_per_second").and_then(Value::as_f64));
            let served_slot = if is_local {
                resp.headers.get("x-locaility-slot").cloned()
            } else {
                None
            };
            let queue_ms = if is_local {
                resp.headers
                    .get("x-locaility-queue-ms")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
            } else {
                0
            };

            return Ok(finalize_metrics(
                ProviderMetrics {
                    text,
                    input_tokens: in_tok,
                    cached_tokens: cached_tok,
                    visible_output_tokens: vis_out,
                    thinking_tokens: think_tok,
                    thinking_estimated: think_est,
                    billed_output_tokens: billed_out,
                    ttft_ms: first_any_ms.unwrap_or(resp.wall_ms),
                    ttft_visible_ms: first_vis_ms.unwrap_or(resp.wall_ms),
                    wall_ms: 0,
                    predicted_tps: pred_tps,
                    eff_tok_per_sec: 0.0,
                    visible_stream_tok_per_sec: 0.0,
                    overall_tok_per_sec: 0.0,
                    effective_effort: eff.clone(),
                    served_slot,
                    queue_ms,
                },
                resp.wall_ms,
            ));
        }
    }
    Err("all OpenAI/OpenRouter attempts exhausted".into())
}

fn call_openai_responses(opts: &ProviderCallOpts<'_>) -> Result<ProviderMetrics, String> {
    let key = opts
        .api_key_override
        .map(str::to_string)
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .filter(|s| !s.is_empty())
        .ok_or("OPENAI_API_KEY is not set")?;
    let headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("Authorization".into(), format!("Bearer {key}")),
    ];
    let attempts =
        build_openai_responses_candidates(opts.model, opts.messages, opts.max_tokens, opts.effort);
    for (idx, (eff, body)) in attempts.iter().enumerate() {
        let mut text = String::new();
        let mut think_chars = 0usize;
        let mut first_any_ms = None;
        let mut first_vis_ms = None;
        let mut usage: Option<Value> = None;
        let body_bytes = serde_json::to_vec(body).unwrap_or_default();
        let resp = stream_sse_with_retry(
            "https://api.openai.com/v1/responses",
            "POST",
            &headers,
            Some(&body_bytes),
            240,
            |ev, raw, elapsed_ms| {
                let Ok(chunk) = serde_json::from_str::<Value>(raw) else {
                    return;
                };
                let ty = chunk.get("type").and_then(Value::as_str).unwrap_or(ev);
                if ty == "response.output_text.delta" {
                    if let Some(d) = chunk
                        .get("delta")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        if first_any_ms.is_none() {
                            first_any_ms = Some(elapsed_ms);
                        }
                        if first_vis_ms.is_none() {
                            first_vis_ms = Some(elapsed_ms);
                        }
                        text.push_str(d);
                    }
                } else if matches!(
                    ty,
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta"
                ) {
                    if let Some(d) = chunk
                        .get("delta")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        if first_any_ms.is_none() {
                            first_any_ms = Some(elapsed_ms);
                        }
                        think_chars += d.len();
                    }
                } else if matches!(ty, "response.completed" | "response.incomplete") {
                    if let Some(u) = chunk.pointer("/response/usage") {
                        usage = Some(u.clone());
                    }
                }
            },
        )?;
        if resp.status == 400 && idx + 1 < attempts.len() {
            continue;
        }
        if !(200..300).contains(&resp.status) {
            let snippet = truncate_utf8(&resp.raw_error_body, 400);
            return Err(format!("HTTP {}: {snippet}", resp.status));
        }
        let in_tok = usage
            .as_ref()
            .and_then(|u| u.get("input_tokens").and_then(Value::as_u64))
            .unwrap_or(0);
        let cached = usage
            .as_ref()
            .and_then(|u| {
                u.pointer("/input_tokens_details/cached_tokens")
                    .and_then(Value::as_u64)
            })
            .unwrap_or(0);
        let billed_out = usage
            .as_ref()
            .and_then(|u| u.get("output_tokens").and_then(Value::as_u64))
            .unwrap_or(0);
        let mut think_tok = usage
            .as_ref()
            .and_then(|u| {
                u.pointer("/output_tokens_details/reasoning_tokens")
                    .and_then(Value::as_u64)
            })
            .unwrap_or(0);
        let mut think_est = false;
        if think_tok == 0 && think_chars > 0 && billed_out > 0 {
            think_tok = ((billed_out as f64)
                * (think_chars as f64 / (think_chars + text.len()) as f64))
                .round() as u64;
            think_est = true;
        }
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
    Err("OpenAI responses attempts exhausted".into())
}
