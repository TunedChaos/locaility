// gateway/src/bench/speed_served.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Served-mode throughput benchmark (`locaility bench speed --mode served`, issue #85).
//!
//! Measures prompt processing (PP), decode-only token generation (TG), and
//! TTFT against the live gateway using the model's effective serving settings
//! from `models.ini` (`defaults` + `preset` + `context`). Reuses `stream.rs`.

use serde_json::{json, Map, Value};

use crate::bench::speed_parse::infer_arch;
use crate::bench::speed_store::SpeedBenchRow;
use crate::bench::stream::{estimate_tokens, round1, round2, run_raw_stream_probe, StreamSample};
use crate::config::{Config, ModelSpec};
use crate::finder::hf::find_quant_label;
use crate::state::BackendClient;

pub const BENCH_AGENT: &str = "locaility-bench";
pub const SERVED_MODE: &str = "served";

const AGENT_HEADER: &str = "X-LOCAILITY-Agent";
const PP_MARKER: &str = "locaility-bench-pp-rep-";
const TG_MARKER: &str = "locaility-bench-tg-rep-";
const PROBE_TIMEOUT_S: f64 = 300.0;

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
        .filter(|(k, _)| !k.eq_ignore_ascii_case(AGENT_HEADER))
        .cloned()
        .collect();
    headers.push((AGENT_HEADER.to_string(), BENCH_AGENT.to_string()));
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
) -> Result<SpeedBenchRow, String> {
    if is_embedding_only(spec) {
        return Err(format!(
            "model '{model_name}' is embedding-only; skipping served mode"
        ));
    }
    let reps = repeats.max(1);
    let headers = probe_headers(extra_headers);
    let settings = effective_serving_settings(cfg, spec);

    let mut pp_rates = Vec::with_capacity(reps as usize);
    let mut pp_ttfts = Vec::with_capacity(reps as usize);
    let mut rep_samples = Vec::with_capacity((reps * 2) as usize);
    let mut pp_last: Option<StreamSample> = None;

    for rep in 0..reps {
        let prompt = build_pp_prompt(pp, rep);
        let body = build_probe_body(model_name, &prompt, 1, false);
        let sample =
            run_raw_stream_probe(client, gateway_url, &headers, &body, PROBE_TIMEOUT_S).await?;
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
        rep_samples.push(rep_sample("pp", rep, &sample));
        pp_last = Some(sample);
    }

    let mut tg_rates = Vec::with_capacity(reps as usize);
    let mut tg_ttfts = Vec::with_capacity(reps as usize);
    let mut tg_last: Option<StreamSample> = None;

    for rep in 0..reps {
        let prompt = build_tg_prompt(rep);
        let body = build_probe_body(model_name, &prompt, tg, true);
        let sample =
            run_raw_stream_probe(client, gateway_url, &headers, &body, PROBE_TIMEOUT_S).await?;
        tg_rates.push(calc_tg_tok_s(
            sample.completion_tokens,
            sample.ttft_ms,
            sample.elapsed_ms,
            sample.timings.as_ref(),
        ));
        if sample.ttft_ms > 0.0 {
            tg_ttfts.push(sample.ttft_ms);
        }
        rep_samples.push(rep_sample("tg", rep, &sample));
        tg_last = Some(sample);
    }

    let pp_mean = mean(&pp_rates);
    let tg_mean = mean(&tg_rates);
    let ttft_ms = if tg_ttfts.is_empty() {
        mean(&pp_ttfts)
    } else {
        mean(&tg_ttfts)
    };
    let timings_crosscheck = json!({
        "pp_timings": pp_last.as_ref().and_then(|s| s.timings.clone()),
        "tg_timings": tg_last.as_ref().and_then(|s| s.timings.clone()),
        "pp_mean_tok_s": round1(pp_mean),
        "tg_mean_tok_s": round1(tg_mean),
    });

    let details = json!({
        "agent": BENCH_AGENT,
        "settings": settings,
        "timings_crosscheck": timings_crosscheck,
        "rep_samples": rep_samples,
        "pp_target_tokens": pp,
        "tg_target_tokens": tg,
        "pp_ttft_ms": round2(mean(&pp_ttfts)),
        "tg_ttft_ms": round2(mean(&tg_ttfts)),
    });

    let hf_repo = spec.source.as_deref().and_then(|s| {
        let repo = s.split(':').next().unwrap_or("").trim();
        repo.contains('/').then(|| repo.to_string())
    });
    let quant = spec.source.as_deref().and_then(find_quant_label);
    let arch = infer_arch(model_name, spec.source.as_deref().unwrap_or(""));
    let device = spec
        .preset
        .get("device")
        .or_else(|| cfg.defaults.get("device"))
        .and_then(Value::as_str)
        .map(str::to_string);

    Ok(SpeedBenchRow {
        id: None,
        measured_at: measured_at.to_string(),
        mode: SERVED_MODE.to_string(),
        model: model_name.to_string(),
        hf_repo,
        quant,
        file_bytes: None,
        arch: Some(arch),
        active_params_b: None,
        ctx: spec.context.map(|c| c as i64),
        backend: infer_backend_label(cfg),
        device,
        backend_build: None,
        profile: cfg.profile.clone(),
        gpu_class: None,
        gpu_memory_gib: None,
        pp_tok_s: Some(round1(pp_mean)),
        tg_tok_s: Some(round1(tg_mean)),
        tg_stddev: sample_stddev(&tg_rates).map(round2),
        ttft_ms: Some(round2(ttft_ms)),
        repeats: i64::from(reps),
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::build_backend_client;
    use axum::body::Body;
    use axum::http::HeaderMap;
    use axum::response::Response;
    use axum::routing::post;
    use axum::Router;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    fn spec_with_caps(caps: &[&str]) -> ModelSpec {
        ModelSpec {
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn embedding_only_detection() {
        assert!(is_embedding_only(&spec_with_caps(&["embed"])));
        assert!(is_embedding_only(&spec_with_caps(&["embeddings"])));
        assert!(!is_embedding_only(&spec_with_caps(&["embed", "code"])));
        assert!(!is_embedding_only(&spec_with_caps(&[])));
    }

    #[test]
    fn cache_busting_and_probe_body() {
        let p0 = build_pp_prompt(128, 0);
        let p1 = build_pp_prompt(128, 1);
        assert_ne!(p0, p1);
        assert!(p0.starts_with("[locaility-bench-pp-rep-0]"));
        assert!(p1.starts_with("[locaility-bench-pp-rep-1]"));
        let body = build_probe_body("qwen4", &p0, 128, true);
        assert_eq!(body["cache_prompt"], false);
        assert_eq!(body["ignore_eos"], true);
        assert_eq!(body["stream"], true);
        assert_eq!(body["temperature"], 0.0);
        assert_eq!(body["max_tokens"], 128);
    }

    #[test]
    fn effective_settings_merges_defaults_preset_and_context() {
        let mut defaults = BTreeMap::new();
        defaults.insert("flash-attn".to_string(), json!("on"));
        defaults.insert("threads".to_string(), json!(8));
        let cfg = Config {
            defaults,
            ..Default::default()
        };
        let mut preset = BTreeMap::new();
        preset.insert("threads".to_string(), json!(12));
        preset.insert("spec-type".to_string(), json!("draft-mtp"));
        let spec = ModelSpec {
            context: Some(131072),
            preset,
            ..Default::default()
        };
        let eff = effective_serving_settings(&cfg, &spec);
        assert_eq!(eff["flash-attn"], "on");
        assert_eq!(eff["threads"], 12);
        assert_eq!(eff["spec-type"], "draft-mtp");
        assert_eq!(eff["ctx-size"], 131072);
    }

    #[test]
    fn effective_settings_covers_vllm_sglang_mlx_and_cpu() {
        let vllm_cfg = Config {
            runtime: "vllm".to_string(),
            profile: Some("multi-gpu".to_string()),
            ..Default::default()
        };
        let vllm_spec = ModelSpec {
            tensor_parallel_size: Some(2),
            pipeline_parallel_size: Some(2),
            context: Some(65536),
            distributed_executor_backend: Some("ray".to_string()),
            ..Default::default()
        };
        let ve = effective_serving_settings(&vllm_cfg, &vllm_spec);
        assert_eq!(ve["runtime"], "vllm");
        assert_eq!(ve["tensor-parallel-size"], 2);
        assert_eq!(ve["max-model-len"], 65536);
        assert_eq!(ve["distributed-executor-backend"], "ray");

        let sg_cfg = Config {
            runtime: "sglang".to_string(),
            profile: Some("multi-gpu".to_string()),
            ..Default::default()
        };
        let se = effective_serving_settings(&sg_cfg, &vllm_spec);
        assert_eq!(se["runtime"], "sglang");
        assert_eq!(se["tp-size"], 2);
        assert_eq!(se["pp-size"], 2);
        assert_eq!(se["context-length"], 65536);

        let mlx_cfg = Config {
            runtime: "mlx".to_string(),
            profile: Some("mlx-apple".to_string()),
            ..Default::default()
        };
        let me = effective_serving_settings(&mlx_cfg, &vllm_spec);
        assert_eq!(me["runtime"], "mlx");
        assert_eq!(me["ctx-size"], 65536);

        let mut cpu_cfg = Config {
            runtime: "llamacpp".to_string(),
            profile: Some("cpu".to_string()),
            ..Default::default()
        };
        cpu_cfg
            .defaults
            .insert("device".to_string(), json!("Vulkan0"));
        let ce = effective_serving_settings(&cpu_cfg, &ModelSpec::default());
        assert_eq!(ce["n-gpu-layers"], 0);
        assert!(ce.get("device").is_none());
    }

    #[test]
    fn decode_tg_and_stddev_math() {
        assert!((calc_tg_tok_s(128, 100.0, 1100.0, None) - 127.0).abs() < 1e-6);
        let timings = json!({"predicted_per_second": 152.4, "prompt_per_second": 2400.0});
        assert!((calc_tg_tok_s(128, 100.0, 1100.0, Some(&timings)) - 152.4).abs() < 1e-6);
        assert!((calc_pp_tok_s(512, 200.0, Some(&timings)).unwrap() - 2400.0).abs() < 1e-6);
        assert!((calc_pp_tok_s(512, 200.0, None).unwrap() - 2560.0).abs() < 1e-6);
        assert!(sample_stddev(&[10.0]).is_none());
        let sd = sample_stddev(&[10.0, 12.0]).unwrap();
        assert!((sd - std::f64::consts::SQRT_2).abs() < 1e-6);
    }

    #[tokio::test]
    async fn stub_gateway_measures_reasoning_deltas_and_timings() {
        let seen_agents = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&seen_agents);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let seen_clone = Arc::clone(&seen_clone);
                async move {
                    if let Some(a) = headers.get("x-locaility-agent").and_then(|v| v.to_str().ok())
                    {
                        seen_clone.lock().unwrap().push(a.to_string());
                    }
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\" word\"}}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":512,\"completion_tokens\":128},\"timings\":{\"prompt_per_second\":2400.5,\"predicted_per_second\":152.3}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            profile: Some("llamacpp-single".to_string()),
            ..Default::default()
        };
        cfg.defaults.insert("flash-attn".to_string(), json!("on"));
        let spec = ModelSpec {
            source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".to_string()),
            context: Some(131072),
            ..Default::default()
        };
        let client = build_backend_client();
        let row = measure_model_served(
            &client,
            &format!("http://{addr}"),
            &[],
            &cfg,
            "qwen4",
            &spec,
            512,
            128,
            2,
            "2026-12-26T08:00:00Z",
        )
        .await
        .unwrap();
        assert_eq!(row.mode, "served");
        assert_eq!(row.pp_tok_s, Some(2400.5));
        assert_eq!(row.tg_tok_s, Some(152.3));
        assert_eq!(row.tg_stddev, Some(0.0));
        assert!(row.ttft_ms.unwrap() >= 0.0);
        assert_eq!(row.details["settings"]["flash-attn"], "on");
        assert_eq!(row.details["settings"]["ctx-size"], 131072);
        assert_eq!(row.details["agent"], "locaility-bench");
        assert_eq!(row.details["rep_samples"].as_array().unwrap().len(), 4);
        assert_eq!(seen_agents.lock().unwrap().len(), 4);
        assert!(seen_agents
            .lock()
            .unwrap()
            .iter()
            .all(|a| a == "locaility-bench"));
    }
}
