// crates/locaility-server/src/bench/speed_served.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Served-mode throughput benchmark (`locaility bench speed --mode served`, issue #85).
//!
//! Measures prompt processing (PP), decode-only token generation (TG), and
//! TTFT against the live gateway using the model's effective serving settings
//! from `models.ini` (`defaults` + `preset` + `context`). Reuses `stream.rs`.

use serde_json::{json, Map, Value};

use crate::bench::speed_parse::{extract_active_params_b, infer_arch};
use crate::bench::speed_store::SpeedBenchRow;
use crate::bench::stream::{estimate_tokens, round1, round2, run_raw_stream_probe, StreamSample};
use crate::config::{Config, ModelSpec};
use crate::finder::hf::find_quant_label;
use crate::state::BackendClient;

pub const BENCH_AGENT: &str = "locaility-bench";
pub const SERVED_MODE: &str = "served";

const AGENT_HEADER: &str = "X-LOCAILITY-Agent";
const WARMUP_MARKER: &str = "locaility-bench-warmup";
const PP_MARKER: &str = "locaility-bench-pp-rep-";
const TG_MARKER: &str = "locaility-bench-tg-rep-";
const PROBE_TIMEOUT_S: f64 = 300.0;

/// Optional local host metadata attached to a served benchmark row when the
/// request executed on a local slot (omitted when served by a remote worker).
#[derive(Debug, Default, Clone)]
pub struct ServedLocalMeta {
    pub file_bytes: Option<i64>,
    pub backend_build: Option<String>,
    pub gpu_class: Option<String>,
    pub gpu_memory_gib: Option<f64>,
}

const PP_WORDS: [&str; 24] = [
    "gateway",
    "stream",
    "token",
    "prompt",
    "batch",
    "latency",
    "throughput",
    "queue",
    "socket",
    "buffer",
    "kernel",
    "tensor",
    "matrix",
    "vector",
    "sample",
    "decode",
    "prefill",
    "schedule",
    "worker",
    "cache",
    "context",
    "window",
    "round",
    "frame",
];

const TG_WORDS: [&str; 12] = [
    "alpha", "brisk", "cedar", "delta", "ember", "fleet", "gale", "harbor", "ivory", "juncto",
    "kite", "lumen",
];

/// True when the model declares capabilities and all are embedding-only.
pub fn is_embedding_only(spec: &ModelSpec) -> bool {
    if spec.capabilities.is_empty() {
        return false;
    }
    spec.capabilities.iter().all(|cap| {
        let lower = cap.trim().to_ascii_lowercase();
        lower == "embed" || lower == "embeddings"
    })
}

/// Merge runtime-specific effective serving settings (`llamacpp`, `cpu`, `vllm`,
/// `sglang`, or `mlx`), matching `runtime::builders`.
pub fn effective_serving_settings(cfg: &Config, spec: &ModelSpec) -> Value {
    let mut out = Map::new();
    match cfg.runtime.as_str() {
        "vllm" => {
            out.insert("runtime".to_string(), json!("vllm"));
            if let Some(tp) = spec.tensor_parallel_size {
                out.insert("tensor-parallel-size".to_string(), json!(tp));
            }
            if let Some(pp) = spec.pipeline_parallel_size {
                out.insert("pipeline-parallel-size".to_string(), json!(pp));
            }
            if let Some(ctx) = spec.context {
                out.insert("max-model-len".to_string(), json!(ctx));
            }
            if let Some(b) = &spec.distributed_executor_backend {
                out.insert("distributed-executor-backend".to_string(), json!(b));
            }
            if !spec.args.is_empty() {
                out.insert("args".to_string(), json!(spec.args));
            }
        }
        "sglang" => {
            out.insert("runtime".to_string(), json!("sglang"));
            if let Some(tp) = spec.tensor_parallel_size {
                out.insert("tp-size".to_string(), json!(tp));
            }
            if let Some(pp) = spec.pipeline_parallel_size {
                out.insert("pp-size".to_string(), json!(pp));
            }
            if let Some(ctx) = spec.context {
                out.insert("context-length".to_string(), json!(ctx));
            }
            if !spec.args.is_empty() {
                out.insert("args".to_string(), json!(spec.args));
            }
        }
        "mlx" => {
            out.insert("runtime".to_string(), json!("mlx"));
            if let Some(ctx) = spec.context {
                out.insert("ctx-size".to_string(), json!(ctx));
            }
            if !spec.args.is_empty() {
                out.insert("args".to_string(), json!(spec.args));
            }
        }
        _ => {
            for (k, v) in &cfg.defaults {
                out.insert(k.clone(), v.clone());
            }
            for (k, v) in &spec.preset {
                out.insert(k.clone(), v.clone());
            }
            if cfg.profile.as_deref() == Some("cpu") || spec.device.eq_ignore_ascii_case("cpu") {
                out.remove("device");
                out.insert("n-gpu-layers".to_string(), json!(0));
            }
            if let Some(ctx) = spec.context {
                out.insert("ctx-size".to_string(), json!(ctx));
            }
        }
    }
    Value::Object(out)
}

/// Build a minimal untimed warmup prompt so model load latency and shader
/// compilation happen before repetition 0 is timed.
pub fn build_warmup_prompt() -> String {
    format!("[{WARMUP_MARKER}] Reply with one word: ready.")
}

/// Build a deterministic PP prompt starting with a per-repetition cache-busting
/// nonce and rotated word order so no prefix is shared across repetitions.
pub fn build_pp_prompt(target_tokens: u32, rep: u32) -> String {
    if target_tokens == 0 {
        return format!("[{PP_MARKER}{rep}]");
    }
    let mut out = format!("[{PP_MARKER}{rep}] ");
    let mut cursor = (rep.wrapping_mul(7) as usize) % PP_WORDS.len();
    let mut guard = 0u32;
    while (estimate_tokens(&out) as u32) < target_tokens && guard < 2_000_000 {
        out.push_str(PP_WORDS[cursor]);
        out.push(' ');
        cursor = (cursor + 1) % PP_WORDS.len();
        guard += 1;
    }
    out
}

/// Build a deterministic TG prompt with a per-repetition cache-busting nonce.
pub fn build_tg_prompt(rep: u32) -> String {
    let offset = (rep as usize) % TG_WORDS.len();
    let mut seed = String::new();
    for i in 0..6 {
        if i > 0 {
            seed.push(' ');
        }
        seed.push_str(TG_WORDS[(offset + i) % TG_WORDS.len()]);
    }
    format!(
        "[{TG_MARKER}{rep}] Write one continuous unbroken sequence of lowercase words \
         separated by single spaces starting with \"{seed}\" until the token limit is reached."
    )
}

/// Build a streaming chat-completions probe body with prefix caching disabled.
pub fn build_probe_body(model: &str, prompt: &str, max_tokens: u32, ignore_eos: bool) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "stream": true,
        "temperature": 0.0,
        "cache_prompt": false,
        "max_tokens": max_tokens,
        "ignore_eos": ignore_eos,
        "stream_options": { "include_usage": true },
    })
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

/// Sample standard deviation (`n - 1` denominator). `None` for `< 2` values.
pub fn sample_stddev(vals: &[f64]) -> Option<f64> {
    if vals.len() < 2 {
        return None;
    }
    let mu = mean(vals);
    let var = vals.iter().map(|v| (v - mu) * (v - mu)).sum::<f64>() / (vals.len() as f64 - 1.0);
    Some(var.sqrt())
}

/// Prompt processing throughput: prefer backend `timings.prompt_per_second`,
/// else `prompt_tokens / (ttft_ms / 1000)`.
pub fn calc_pp_tok_s(prompt_tokens: u64, ttft_ms: f64, timings: Option<&Value>) -> Option<f64> {
    if let Some(rate) = timings
        .and_then(|t| t.get("prompt_per_second"))
        .and_then(Value::as_f64)
    {
        if rate > 0.0 {
            return Some(rate);
        }
    }
    if ttft_ms > 0.0 && prompt_tokens > 0 {
        return Some(prompt_tokens as f64 / (ttft_ms / 1000.0));
    }
    None
}

/// Decode-only token generation throughput: prefer backend
/// `timings.predicted_per_second`, else `(tokens - 1) / ((elapsed - ttft) / 1000)`.
pub fn calc_tg_tok_s(
    completion_tokens: u64,
    ttft_ms: f64,
    elapsed_ms: f64,
    timings: Option<&Value>,
) -> f64 {
    if let Some(rate) = timings
        .and_then(|t| t.get("predicted_per_second"))
        .and_then(Value::as_f64)
    {
        if rate > 0.0 {
            return rate;
        }
    }
    let tokens = completion_tokens as f64;
    if tokens <= 0.0 {
        return 0.0;
    }
    if completion_tokens > 1 && elapsed_ms > ttft_ms && ttft_ms > 0.0 {
        (tokens - 1.0) / ((elapsed_ms - ttft_ms) / 1000.0)
    } else if elapsed_ms > 0.0 {
        tokens / (elapsed_ms / 1000.0)
    } else {
        0.0
    }
}

fn rep_sample(kind: &str, rep: u32, sample: &StreamSample) -> Value {
    let rate = if kind == "pp" {
        calc_pp_tok_s(
            sample.prompt_tokens,
            sample.ttft_ms,
            sample.timings.as_ref(),
        )
    } else {
        Some(calc_tg_tok_s(
            sample.completion_tokens,
            sample.ttft_ms,
            sample.elapsed_ms,
            sample.timings.as_ref(),
        ))
    };
    json!({
        "kind": kind,
        "rep": rep,
        "prompt_tokens": sample.prompt_tokens,
        "completion_tokens": sample.completion_tokens,
        "ttft_ms": round2(sample.ttft_ms),
        "elapsed_ms": round2(sample.elapsed_ms),
        "tok_s": rate.map(round2),
        "timings": sample.timings,
    })
}

fn probe_headers(extra_headers: &[(String, String)]) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = extra_headers
        .iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case(AGENT_HEADER)
                && !k.eq_ignore_ascii_case(crate::profiles::PROFILE_HEADER)
        })
        .cloned()
        .collect();
    headers.push((AGENT_HEADER.to_string(), BENCH_AGENT.to_string()));
    headers.push((
        crate::profiles::PROFILE_HEADER.to_string(),
        "off".to_string(),
    ));
    headers
}

fn infer_backend_label(cfg: &Config) -> Option<String> {
    match cfg.runtime.as_str() {
        "llamacpp" => {
            if cfg.profile.as_deref() == Some("cpu") {
                Some("CPU".to_string())
            } else {
                cfg.defaults
                    .get("device")
                    .and_then(Value::as_str)
                    .map(|d| {
                        let low = d.to_ascii_lowercase();
                        if low.contains("vulkan") {
                            "Vulkan".to_string()
                        } else if low.contains("cuda") {
                            "CUDA".to_string()
                        } else if low.contains("rocm") || low.contains("hip") {
                            "ROCm".to_string()
                        } else if low.contains("metal") {
                            "Metal".to_string()
                        } else {
                            d.to_string()
                        }
                    })
                    .or_else(|| Some("llamacpp".to_string()))
            }
        }
        "vllm" => Some("vLLM".to_string()),
        "sglang" => Some("SGLang".to_string()),
        "mlx" => Some("MLX".to_string()),
        other if !other.trim().is_empty() => Some(other.to_string()),
        _ => None,
    }
}

fn slot_node_is_remote(cfg: &Config, slot_name: Option<&str>) -> bool {
    let Some(name) = slot_name else {
        return false;
    };
    cfg.slots
        .iter()
        .find(|s| s.name == name)
        .and_then(|s| s.node.as_deref())
        .map(str::trim)
        .is_some_and(|n| !n.is_empty() && !n.eq_ignore_ascii_case("local"))
}

/// Run served PP and TG probes for one model against the live gateway.
#[allow(clippy::too_many_arguments)]
pub async fn measure_model_served(
    client: &BackendClient,
    gateway_url: &str,
    extra_headers: &[(String, String)],
    cfg: &Config,
    model_name: &str,
    spec: &ModelSpec,
    pp: u32,
    tg: u32,
    repeats: u32,
    measured_at: &str,
    local_meta: &ServedLocalMeta,
) -> Result<SpeedBenchRow, String> {
    if is_embedding_only(spec) {
        return Err(format!(
            "model '{model_name}' is embedding-only; skipping served mode"
        ));
    }
    let reps = repeats.max(1);
    let headers = probe_headers(extra_headers);
    let settings = effective_serving_settings(cfg, spec);

    // Untimed 1-token warmup ensures the model is loaded and warm before rep 0
    // is timed, preventing cold-load latency from skewing pp_ttft_ms or pp_tok_s.
    let warmup_body = build_probe_body(model_name, &build_warmup_prompt(), 1, false);
    let warmup_sample =
        run_raw_stream_probe(client, gateway_url, &headers, &warmup_body, PROBE_TIMEOUT_S).await?;
    let mut served_slot = warmup_sample.slot.clone();

    let mut pp_rates = Vec::with_capacity(reps as usize);
    let mut pp_ttfts = Vec::with_capacity(reps as usize);
    let mut pp_server_ms = Vec::with_capacity(reps as usize);
    let mut queue_waits = Vec::with_capacity((reps * 2) as usize);
    let mut rep_samples = Vec::with_capacity((reps * 2) as usize);
    let mut pp_last: Option<StreamSample> = None;

    for rep in 0..reps {
        let prompt = build_pp_prompt(pp, rep);
        let body = build_probe_body(model_name, &prompt, 1, false);
        let sample =
            run_raw_stream_probe(client, gateway_url, &headers, &body, PROBE_TIMEOUT_S).await?;
        if served_slot.is_none() {
            served_slot = sample.slot.clone();
        }
        if let Some(rate) = calc_pp_tok_s(
            sample.prompt_tokens,
            sample.ttft_ms,
            sample.timings.as_ref(),
        ) {
            pp_rates.push(rate);
        }
        if sample.ttft_ms > 0.0 {
            pp_ttfts.push(sample.ttft_ms);
        }
        if let Some(pms) = sample
            .timings
            .as_ref()
            .and_then(|t| t.get("prompt_ms"))
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0)
        {
            pp_server_ms.push(pms);
            queue_waits.push((sample.ttft_ms - pms).max(0.0));
        }
        rep_samples.push(rep_sample("pp", rep, &sample));
        pp_last = Some(sample);
    }

    let mut tg_rates = Vec::with_capacity(reps as usize);
    let mut tg_ttfts = Vec::with_capacity(reps as usize);
    let mut tg_server_ms = Vec::with_capacity(reps as usize);
    let mut tg_last: Option<StreamSample> = None;

    for rep in 0..reps {
        let prompt = build_tg_prompt(rep);
        let body = build_probe_body(model_name, &prompt, tg, true);
        let sample =
            run_raw_stream_probe(client, gateway_url, &headers, &body, PROBE_TIMEOUT_S).await?;
        if served_slot.is_none() {
            served_slot = sample.slot.clone();
        }
        tg_rates.push(calc_tg_tok_s(
            sample.completion_tokens,
            sample.ttft_ms,
            sample.elapsed_ms,
            sample.timings.as_ref(),
        ));
        if sample.ttft_ms > 0.0 {
            tg_ttfts.push(sample.ttft_ms);
        }
        if let Some(pms) = sample
            .timings
            .as_ref()
            .and_then(|t| t.get("prompt_ms"))
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0)
        {
            tg_server_ms.push(pms);
            queue_waits.push((sample.ttft_ms - pms).max(0.0));
        }
        rep_samples.push(rep_sample("tg", rep, &sample));
        tg_last = Some(sample);
    }

    let pp_mean = mean(&pp_rates);
    let tg_mean = mean(&tg_rates);
    let client_ttft_ms = if tg_ttfts.is_empty() {
        mean(&pp_ttfts)
    } else {
        mean(&tg_ttfts)
    };
    let server_pp_ttft_ms = (!pp_server_ms.is_empty()).then(|| round2(mean(&pp_server_ms)));
    let server_tg_ttft_ms = (!tg_server_ms.is_empty()).then(|| round2(mean(&tg_server_ms)));
    let queue_wait_ms = (!queue_waits.is_empty()).then(|| round2(mean(&queue_waits)));
    let contended = queue_wait_ms.is_some_and(|w| w > 2000.0);
    let ttft_ms = client_ttft_ms;
    let is_remote = slot_node_is_remote(cfg, served_slot.as_deref());
    let timings_crosscheck = json!({
        "pp_timings": pp_last.as_ref().and_then(|s| s.timings.clone()),
        "tg_timings": tg_last.as_ref().and_then(|s| s.timings.clone()),
        "pp_mean_tok_s": round1(pp_mean),
        "tg_mean_tok_s": round1(tg_mean),
    });

    let details = json!({
        "agent": BENCH_AGENT,
        "served_locality": if is_remote { "remote" } else { "local" },
        "served_slot": served_slot,
        "warmup_ms": round2(warmup_sample.elapsed_ms),
        "settings": settings,
        "timings_crosscheck": timings_crosscheck,
        "rep_samples": rep_samples,
        "pp_target_tokens": pp,
        "tg_target_tokens": tg,
        "pp_ttft_ms": round2(mean(&pp_ttfts)),
        "tg_ttft_ms": round2(mean(&tg_ttfts)),
        "client_ttft_ms": round2(client_ttft_ms),
        "server_pp_ttft_ms": server_pp_ttft_ms,
        "server_tg_ttft_ms": server_tg_ttft_ms,
        "queue_wait_ms": queue_wait_ms,
        "contended": contended,
    });

    let hf_repo = spec.source.as_deref().and_then(|s| {
        let repo = s.split(':').next().unwrap_or("").trim();
        repo.contains('/').then(|| repo.to_string())
    });
    let quant = spec.source.as_deref().and_then(find_quant_label);
    let src_str = spec.source.as_deref().unwrap_or("");
    let arch = infer_arch(model_name, src_str);
    let active_params_b = extract_active_params_b(&format!("{model_name} {src_str}"));
    let (backend, device, file_bytes, backend_build, gpu_class, gpu_memory_gib) = if is_remote {
        (Some("remote".to_string()), None, None, None, None, None)
    } else {
        let dev = spec
            .preset
            .get("device")
            .or_else(|| cfg.defaults.get("device"))
            .and_then(Value::as_str)
            .map(str::to_string);
        (
            infer_backend_label(cfg),
            dev,
            local_meta.file_bytes,
            local_meta.backend_build.clone(),
            local_meta.gpu_class.clone(),
            local_meta.gpu_memory_gib,
        )
    };

    Ok(SpeedBenchRow {
        id: None,
        measured_at: measured_at.to_string(),
        mode: SERVED_MODE.to_string(),
        model: model_name.to_string(),
        hf_repo,
        quant,
        file_bytes,
        arch: Some(arch),
        active_params_b,
        ctx: spec.context.map(|c| c as i64),
        backend,
        device,
        backend_build,
        profile: cfg.profile.clone(),
        gpu_class,
        gpu_memory_gib,
        pp_tok_s: Some(round1(pp_mean)),
        tg_tok_s: Some(round1(tg_mean)),
        tg_stddev: sample_stddev(&tg_rates).map(round2),
        ttft_ms: Some(round2(ttft_ms)),
        repeats: i64::from(reps),
        details,
    })
}

#[cfg(test)]
#[path = "speed_served_tests.rs"]
mod tests;
