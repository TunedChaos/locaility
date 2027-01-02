// crates/locaility-server/src/bench/speed_served_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for served-mode throughput benchmarking (`speed_served.rs`).

use super::*;
use crate::config::SlotConfig;
use crate::state::build_backend_client;
use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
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
    assert!(build_warmup_prompt().starts_with("[locaility-bench-warmup]"));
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
async fn stub_gateway_measures_reasoning_deltas_warmup_and_timings() {
    let seen_agents = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = Arc::clone(&seen_agents);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| {
            let seen_clone = Arc::clone(&seen_clone);
            let calls_clone = Arc::clone(&calls_clone);
            async move {
                let n = calls_clone.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Simulate cold model load on warmup; timed reps should not pay this.
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                }
                if let Some(a) = headers.get("x-locaility-agent").and_then(|v| v.to_str().ok()) {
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
                    .header("x-locaility-slot", "slot1")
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
        slots: vec![SlotConfig {
            name: "slot1".to_string(),
            node: Some("local".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.defaults.insert("flash-attn".to_string(), json!("on"));
    cfg.defaults.insert("device".to_string(), json!("Vulkan0"));
    let spec = ModelSpec {
        source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".to_string()),
        context: Some(131072),
        ..Default::default()
    };
    let meta = ServedLocalMeta {
        file_bytes: Some(32_036_540_704),
        backend_build: Some("13146".to_string()),
        gpu_class: Some("RDNA3".to_string()),
        gpu_memory_gib: Some(24.0),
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
        &meta,
    )
    .await
    .unwrap();
    assert_eq!(row.mode, "served");
    assert_eq!(row.pp_tok_s, Some(2400.5));
    assert_eq!(row.tg_tok_s, Some(152.3));
    assert_eq!(row.tg_stddev, Some(0.0));
    assert_eq!(row.active_params_b, Some(3.0));
    assert_eq!(row.backend.as_deref(), Some("Vulkan"));
    assert_eq!(row.device.as_deref(), Some("Vulkan0"));
    assert_eq!(row.backend_build.as_deref(), Some("13146"));
    assert_eq!(row.gpu_class.as_deref(), Some("RDNA3"));
    assert_eq!(row.gpu_memory_gib, Some(24.0));
    assert_eq!(row.file_bytes, Some(32_036_540_704));
    assert_eq!(row.details["served_locality"], "local");
    assert_eq!(row.details["served_slot"], "slot1");
    assert!(row.details["warmup_ms"].as_f64().unwrap() >= 50.0);
    assert!(row.details["pp_ttft_ms"].as_f64().unwrap() < 50.0);
    assert_eq!(row.details["settings"]["flash-attn"], "on");
    assert_eq!(row.details["settings"]["ctx-size"], 131072);
    assert_eq!(row.details["agent"], "locaility-bench");
    assert_eq!(row.details["rep_samples"].as_array().unwrap().len(), 4);
    assert_eq!(seen_agents.lock().unwrap().len(), 5);
    assert!(seen_agents
        .lock()
        .unwrap()
        .iter()
        .all(|a| a == "locaility-bench"));
}

#[tokio::test]
async fn remote_slot_omits_local_device_and_marks_remote_backend() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":64,\"completion_tokens\":32},\"timings\":{\"prompt_per_second\":800.0,\"predicted_per_second\":90.0}}\n\n",
                "data: [DONE]\n\n"
            );
            Response::builder()
                .header("content-type", "text/event-stream")
                .header("x-locaility-slot", "worker-gpu")
                .body(Body::from(sse))
                .unwrap()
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
        slots: vec![SlotConfig {
            name: "worker-gpu".to_string(),
            node: Some("worker-node".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.defaults.insert("device".to_string(), json!("Vulkan0"));
    let spec = ModelSpec {
        source: Some("Qwen/Qwen3-0.6B-GGUF:Q8_0".to_string()),
        context: Some(32768),
        ..Default::default()
    };
    let meta = ServedLocalMeta {
        file_bytes: Some(639_446_688),
        backend_build: Some("13146".to_string()),
        gpu_class: Some("RDNA3".to_string()),
        gpu_memory_gib: Some(24.0),
    };
    let client = build_backend_client();
    let row = measure_model_served(
        &client,
        &format!("http://{addr}"),
        &[],
        &cfg,
        "qwen3-0.6b",
        &spec,
        64,
        32,
        1,
        "2026-12-26T08:00:00Z",
        &meta,
    )
    .await
    .unwrap();
    assert_eq!(row.backend.as_deref(), Some("remote"));
    assert!(row.device.is_none());
    assert!(row.gpu_class.is_none());
    assert!(row.gpu_memory_gib.is_none());
    assert!(row.file_bytes.is_none());
    assert!(row.backend_build.is_none());
    assert_eq!(row.details["served_locality"], "remote");
    assert_eq!(row.details["served_slot"], "worker-gpu");
}
