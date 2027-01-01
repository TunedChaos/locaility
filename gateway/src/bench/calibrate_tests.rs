// gateway/src/bench/calibrate_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and mock-gateway integration tests for `locaility bench calibrate`.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::*;
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::store::{list_for_node_fingerprint, open_readonly};
use crate::scorecard::RoutingSource;
use crate::selector::{select_model_with_bandit, BanditContext, PickRequest, SlotSnapshot};

#[test]
fn parse_args_enforces_challenger_cap_and_dry_run_never_downloads() {
    let opts = parse_calibrate_args(&[
        "--role".into(),
        "triage".into(),
        "--max-challengers".into(),
        "2".into(),
        "--cases".into(),
        "2".into(),
        "--dry-run".into(),
        "--json".into(),
    ])
    .unwrap();
    assert_eq!(opts.role, "triage");
    assert_eq!(opts.max_challengers, 2);
    assert_eq!(opts.max_cases, Some(2));
    assert!(opts.dry_run);
    assert!(opts.json_out);

    // Challenger count > 3 or 0 is rejected.
    assert!(parse_calibrate_args(&["--max-challengers".into(), "4".into()]).is_err());
    assert!(parse_calibrate_args(&["--max-challengers".into(), "0".into()]).is_err());

    let dir = unique_temp_dir("locaility-calibrate-dryrun");
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "runtime": "static",
            "default_model": "base-coder",
            "slots": [{"name": "gpu0", "memory_gib": 24.0}],
            "models": {
                "base-coder": {"memory_gib": 14.0, "capabilities": ["code"]},
                "lean-coder": {"memory_gib": 10.0, "capabilities": ["code"]},
                "too-huge": {"memory_gib": 64.0, "capabilities": ["code"]}
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let rc = cmd_bench_calibrate(
        &[
            "--role".into(),
            "code".into(),
            "--dry-run".into(),
            "--json".into(),
        ],
        dir.clone(),
    );
    assert_eq!(rc, 0);
    // Dry-run must not write any scorecard rows or download anything.
    assert!(!dir.join("locaility.db").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[derive(Clone)]
struct MockGwState {
    busy: Arc<AtomicBool>,
}

async fn mock_chat(Json(body): Json<Value>) -> impl IntoResponse {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    // 'fast-challenger' returns exact answer "42"; 'weak-baseline' returns wrong answer.
    let answer = if model == "fast-challenger" {
        "42"
    } else {
        "wrong"
    };
    let sse = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices": [{"delta": {"content": answer}}]}),
        json!({"choices": [{"delta": {}}], "usage": {"prompt_tokens": 12, "completion_tokens": 4}})
    );
    ([("content-type", "text/event-stream")], sse)
}

async fn mock_slots(State(st): State<MockGwState>) -> Json<Value> {
    let inflight = usize::from(st.busy.load(Ordering::Relaxed));
    Json(json!([{
        "name": "gpu0",
        "node": "local",
        "state": "ready",
        "model": "weak-baseline",
        "in_flight": inflight
    }]))
}

async fn mock_queue(State(st): State<MockGwState>) -> Json<Value> {
    let inflight = usize::from(st.busy.load(Ordering::Relaxed));
    Json(json!({
        "models": {"weak-baseline": {"waiting": 0, "in_flight": inflight}},
        "holds": []
    }))
}

#[test]
fn live_calibration_seeds_scorecards_respects_contention_and_drives_bandit_selection() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-calibrate-live");
    let suite_path = dir.join("suite.json");
    fs::write(
        &suite_path,
        serde_json::to_string_pretty(&json!({
            "roles": {
                "code": [
                    {"id": "c1", "prompt": "Return 42", "verifier": {"type": "exact", "expected": "42"}},
                    {"id": "c2", "prompt": "Return 42 again", "verifier": {"type": "exact", "expected": "42"}}
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let busy_flag = Arc::new(AtomicBool::new(true));
    let st = MockGwState {
        busy: busy_flag.clone(),
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (port, srv) = rt.block_on(async move {
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
            .route("/admin/slots", get(mock_slots))
            .route("/admin/queue", get(mock_queue))
            .route(
                "/admin/tasks/{id}/hold",
                post(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/admin/tasks/{id}/release",
                post(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/admin/energy/sample",
                get(|| async { Json(json!({"total_w": 180.0})) }),
            )
            .route(
                "/events/wait",
                get(|| async { Json(json!({"events": []})) }),
            )
            .route("/v1/chat/completions", post(mock_chat))
            .with_state(st);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (port, handle)
    });

    let cfg_val = json!({
        "runtime": "static",
        "default_model": "weak-baseline",
        "gateway": {"host": "127.0.0.1", "port": port},
        "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}],
        "models": {
            "weak-baseline": {
                "tier": "large",
                "memory_gib": 16.0,
                "size_gib": 14.0,
                "capabilities": ["code", "coding"]
            },
            "fast-challenger": {
                "tier": "large",
                "memory_gib": 12.0,
                "size_gib": 10.0,
                "capabilities": ["code", "coding"]
            }
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();

    // 1. While gateway slot is busy (in_flight == 1), calibration respects contention and aborts with code 4.
    let busy_rc = cmd_bench_calibrate(
        &[
            "--role".into(),
            "code".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--busy-timeout".into(),
            "0".into(),
            "--now".into(),
            "--json".into(),
        ],
        dir.clone(),
    );
    assert_eq!(busy_rc, 4);

    // 2. Once idle, calibration runs both models, marks `is_seeded = true`, and bandit picks fast-challenger.
    busy_flag.store(false, Ordering::Relaxed);
    let ok_rc = cmd_bench_calibrate(
        &[
            "--role".into(),
            "code".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--busy-timeout".into(),
            "5".into(),
            "--now".into(),
            "--json".into(),
        ],
        dir.clone(),
    );
    assert_eq!(ok_rc, 0);

    let mut parsed_cfg = Config::from_value(&cfg_val).unwrap();
    parsed_cfg.source_path = Some(dir.join("config.json"));
    let fp = local_hardware_fingerprint(&parsed_cfg, &[]);
    let conn = open_readonly(&dir).unwrap().unwrap();
    let rows = list_for_node_fingerprint(&conn, "local", &fp).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.is_seeded && r.total_runs == 2));

    let slots = vec![SlotSnapshot {
        name: "gpu0".into(),
        memory_gib: 24.0,
        model: None,
        ready: false,
        device: "gpu".into(),
        node: "local".into(),
        in_flight: 0,
        max_concurrency: 1,
        node_healthy: true,
        node_tags: Vec::new(),
    }];
    let pick = select_model_with_bandit(
        &parsed_cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("coding".into()),
            ..PickRequest::default()
        },
        &BanditContext {
            state_dir: Some(dir.clone()),
            input_tokens: Some(1_000),
            rng_seed: Some(42),
            remote_fingerprints: None,
        },
    )
    .unwrap();
    assert_eq!(pick.routing_source, Some(RoutingSource::BanditPrimary));
    assert_eq!(pick.model, "fast-challenger");

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn calibrate_forwards_task_hold_and_node_headers_to_chat_and_media_cases() {
    use axum::extract::Path as AxumPath;
    use axum::http::{HeaderMap, StatusCode};
    use std::sync::Mutex;

    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-calibrate-hold-headers");
    let suite_path = dir.join("suite-hold.json");
    fs::write(
        &suite_path,
        serde_json::to_string_pretty(&json!({
            "roles": {
                "code": [
                    {"id": "c1", "prompt": "Return 42", "verifier": {"type": "exact", "expected": "42"}}
                ],
                "audio-tts": [
                    {
                        "id": "tts1",
                        "prompt": "System ready.",
                        "endpoint": "/v1/audio/speech",
                        "verifier": {"type": "wav_audio", "min_duration_ms": 100, "min_sample_rate": 16000, "min_rms": 0.05}
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let held_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let held_chat = held_id.clone();
    let held_tts = held_id.clone();
    let hold_store = held_id.clone();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (port, srv) = rt.block_on(async move {
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
            .route("/admin/slots", get(|| async { Json(json!([])) }))
            .route(
                "/admin/queue",
                get(|| async { Json(json!({"models": {}, "holds": []})) }),
            )
            .route(
                "/admin/tasks/{id}/hold",
                post(move |AxumPath(id): AxumPath<String>| {
                    let store = hold_store.clone();
                    async move {
                        *store.lock().unwrap() = Some(id);
                        Json(json!({"ok": true}))
                    }
                }),
            )
            .route(
                "/admin/tasks/{id}/release",
                post(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/admin/energy/sample",
                get(|| async { Json(json!({"total_w": 120.0})) }),
            )
            .route(
                "/v1/chat/completions",
                post(move |hdrs: HeaderMap| {
                    let expected = held_chat.lock().unwrap().clone();
                    async move {
                        let got_task = hdrs
                            .get("x-locaility-task")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let got_pid = hdrs
                            .get("x-locaility-task-pid")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let got_node = hdrs
                            .get("x-locaility-node")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got_task != expected || got_pid.is_empty() || got_node != "local" {
                            return (
                                StatusCode::CONFLICT,
                                [("content-type", "text/plain")],
                                format!(
                                    "missing hold headers: task={got_task:?} expected={expected:?} pid={got_pid} node={got_node}"
                                ),
                            )
                                .into_response();
                        }
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            json!({"choices": [{"delta": {"content": "42"}}]}),
                            json!({"choices": [{"delta": {}}], "usage": {"prompt_tokens": 8, "completion_tokens": 2}})
                        );
                        ([("content-type", "text/event-stream")], sse).into_response()
                    }
                }),
            )
            .route(
                "/v1/audio/speech",
                post(move |hdrs: HeaderMap| {
                    let expected = held_tts.lock().unwrap().clone();
                    async move {
                        let got_task = hdrs
                            .get("x-locaility-task")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let got_node = hdrs
                            .get("x-locaility-node")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got_task != expected || got_node != "local" {
                            return (StatusCode::CONFLICT, "slot held by another task")
                                .into_response();
                        }
                        let wav = crate::bench::media_probe::synthesize_sine_wav_16k_mono(
                            440.0, 220, 0.4,
                        );
                        ([("content-type", "audio/wav")], wav).into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (port, handle)
    });

    let cfg_val = json!({
        "runtime": "static",
        "default_model": "local-coder",
        "gateway": {"host": "127.0.0.1", "port": port},
        "slots": [
            {"name": "gpu0", "device": "gpu", "memory_gib": 24.0},
            {"name": "cpu0", "device": "cpu", "memory_gib": 16.0}
        ],
        "models": {
            "local-coder": {
                "tier": "large",
                "memory_gib": 10.0,
                "capabilities": ["code"]
            },
            "piper-test": {
                "runtime": "piper",
                "url": format!("http://127.0.0.1:{port}"),
                "tier": "small",
                "memory_gib": 0.5,
                "modalities": ["audio_out"],
                "facets": ["audio/speech/tts"]
            }
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();

    let rc_chat = cmd_bench_calibrate(
        &[
            "--role".into(),
            "code".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--now".into(),
            "--json".into(),
        ],
        dir.clone(),
    );
    assert_eq!(rc_chat, 0);

    let rc_tts = cmd_bench_calibrate(
        &[
            "--role".into(),
            "audio-tts".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--now".into(),
            "--json".into(),
        ],
        dir.clone(),
    );
    assert_eq!(rc_tts, 0);

    let conn = open_readonly(&dir).unwrap().unwrap();
    let mut parsed_cfg = Config::from_value(&cfg_val).unwrap();
    parsed_cfg.source_path = Some(dir.join("config.json"));
    let fp = local_hardware_fingerprint(&parsed_cfg, &[]);
    let base_rows = list_for_node_fingerprint(&conn, "local", &fp).unwrap();
    assert_eq!(
        base_rows.len(),
        1,
        "chat calibration must pass 200 OK with task-hold headers and record 1 base row (skipping HTTP 409 pre-inference transport errors)"
    );
    assert!(base_rows[0].alpha > base_rows[0].beta);

    let facet_rows =
        crate::scorecard::facet_store::list_for_node_fingerprint(&conn, "local", &fp).unwrap();
    assert!(
        facet_rows
            .iter()
            .any(|r| r.key.model_id == "piper-test" && r.total_runs == 1 && r.alpha > r.beta),
        "media calibration must pass 200 OK with task-hold headers and record passing facet scorecard row, got: {facet_rows:?}"
    );

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn calibrate_remote_nodes_flag_skips_local_hold_pins_strict_and_records_worker_fingerprint() {
    use axum::http::{HeaderMap, StatusCode};
    use std::sync::atomic::AtomicUsize;

    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-calibrate-remote-node");
    let suite_path = dir.join("suite-remote.json");
    fs::write(
        &suite_path,
        serde_json::to_string_pretty(&json!({
            "roles": {
                "audio-tts": [
                    {
                        "id": "tts-rem-1",
                        "prompt": "Remote worker ready.",
                        "endpoint": "/v1/audio/speech",
                        "verifier": {"type": "wav_audio", "min_duration_ms": 100, "min_sample_rate": 16000, "min_rms": 0.05}
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let local_holds_called = Arc::new(AtomicUsize::new(0));
    let holds_counter = local_holds_called.clone();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (port, srv) = rt.block_on(async move {
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
            .route("/admin/slots", get(|| async { Json(json!([])) }))
            .route(
                "/admin/queue",
                get(|| async { Json(json!({"models": {}, "holds": []})) }),
            )
            .route(
                "/admin/nodes",
                get(|| async {
                    Json(json!({
                        "nodes": [{
                            "name": "worker-a",
                            "state": "healthy",
                            "hardware_fingerprint": "fp_worker_gtx1080"
                        }]
                    }))
                }),
            )
            .route(
                "/admin/tasks/{id}/hold",
                post(move || {
                    let ctr = holds_counter.clone();
                    async move {
                        ctr.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"ok": true}))
                    }
                }),
            )
            .route(
                "/admin/tasks/{id}/release",
                post(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/admin/energy/sample",
                get(|| async { Json(json!({"total_w": 95.0})) }),
            )
            .route(
                "/v1/audio/speech",
                post(|hdrs: HeaderMap| async move {
                    let got_node = hdrs
                        .get("x-locaility-node")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let got_pin = hdrs
                        .get("x-locaility-pin-mode")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !matches!(got_node, "worker-a" | "local") || got_pin != "strict" {
                        return (
                            StatusCode::BAD_REQUEST,
                            format!("expected strict node pin, got node={got_node} pin={got_pin}"),
                        )
                            .into_response();
                    }
                    let wav =
                        crate::bench::media_probe::synthesize_sine_wav_16k_mono(440.0, 220, 0.4);
                    ([("content-type", "audio/wav")], wav).into_response()
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (port, handle)
    });

    let cfg_val = json!({
        "runtime": "llamacpp",
        "gateway": {"host": "127.0.0.1", "port": port},
        "nodes": {
            "worker-a": {
                "url": "https://worker-a.example.test:18770",
                "models": ["piper-test"]
            }
        },
        "slots": [
            {"name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 24.0},
            {"name": "worker-cpu", "node": "worker-a", "device": "cpu", "memory_gib": 2.0}
        ],
        "models": {
            "local-giant-1": {"runtime": "piper", "url": format!("http://127.0.0.1:{port}"), "memory_gib": 20.0, "modalities": ["audio_out"]},
            "local-giant-2": {"runtime": "piper", "url": format!("http://127.0.0.1:{port}"), "memory_gib": 20.0, "modalities": ["audio_out"]},
            "local-giant-3": {"runtime": "piper", "url": format!("http://127.0.0.1:{port}"), "memory_gib": 20.0, "modalities": ["audio_out"]},
            "local-giant-4": {"runtime": "piper", "url": format!("http://127.0.0.1:{port}"), "memory_gib": 20.0, "modalities": ["audio_out"]},
            "worker-disallowed": {"runtime": "piper", "source": "rhasspy/unlisted-voice", "memory_gib": 0.5, "modalities": ["audio_out"]},
            "piper-test": {
                "runtime": "piper",
                "source": "rhasspy/remote-only-voice",
                "tier": "small",
                "memory_gib": 0.5,
                "modalities": ["audio_out"],
                "facets": ["audio/speech/tts"]
            }
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();

    // `--nodes worker-a --modes gpu,cpu` WITHOUT `--dry-run` must emit the 4-tier matrix and exit 0
    // without running live probes against the mock server.
    let offline_dir = unique_temp_dir("locaility-calibrate-modes-only");
    let mut offline_cfg = cfg_val.clone();
    offline_cfg["gateway"]["port"] = json!(9);
    fs::write(offline_dir.join("config.json"), offline_cfg.to_string()).unwrap();
    let modes_rc = cmd_bench_calibrate(
        &[
            "--role".into(),
            "audio-tts".into(),
            "--nodes".into(),
            "worker-a".into(),
            "--modes".into(),
            "gpu,cpu".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--json".into(),
        ],
        offline_dir.clone(),
    );
    let _ = fs::remove_dir_all(&offline_dir);
    assert_eq!(
        modes_rc, 0,
        "--modes without --dry-run must emit fleet_matrix and return 0"
    );

    let rc = cmd_bench_calibrate(
        &[
            "--role".into(),
            "audio-tts".into(),
            "--nodes".into(),
            "worker-a".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--now".into(),
            "--json".into(),
        ],
        dir.clone(),
    );
    assert_eq!(rc, 0);
    assert_eq!(
        local_holds_called.load(Ordering::SeqCst),
        0,
        "remote-only --nodes calibration must not acquire a local slot hold"
    );

    let conn = open_readonly(&dir).unwrap().unwrap();
    let worker_facets = crate::scorecard::facet_store::list_for_node_fingerprint(
        &conn,
        "worker-a",
        "fp_worker_gtx1080",
    )
    .unwrap();
    assert!(
        worker_facets.iter().any(|r| {
            r.key.model_id == "piper-test"
                && r.key.facet == "audio/speech/tts"
                && r.total_runs == 1
                && r.alpha > r.beta
        }),
        "expected remote worker-a facet scorecard under fp_worker_gtx1080, got: {worker_facets:?}"
    );

    // Multi-node `--nodes worker-a,local` with a giant remote model listed before a small local
    // model must size local `reserve_gate` against the first `"local"` work pair (not `worker-a`).
    let prev_hw = std::env::var_os("LOCAILITY_HARDWARE_JSON");
    std::env::set_var(
        "LOCAILITY_HARDWARE_JSON",
        r#"{"ram_total_gib":32.0,"ram_available_gib":16.0,"gpus":[{"vendor":"amd","name":"RX","vram_total_gib":12.0,"vram_free_gib":8.0,"unified":false}]}"#,
    );
    let multi_cfg = json!({
        "runtime": "llamacpp",
        "gateway": {"host": "127.0.0.1", "port": port},
        "resources": {"preset": "shared", "reserved_vram": 2.0},
        "nodes": {"worker-a": {"url": "https://worker-a.example.test:18770", "models": ["piper-test"]}},
        "slots": [
            {"name": "local-cpu", "node": "local", "device": "cpu", "memory_gib": 2.0},
            {"name": "worker-gpu", "node": "worker-a", "device": "gpu", "memory_gib": 80.0}
        ],
        "models": {
            "piper-test": {"runtime": "piper", "source": "rhasspy/remote-giant", "memory_gib": 64.0, "modalities": ["audio_out"]},
            "local-piper": {"runtime": "piper", "url": format!("http://127.0.0.1:{port}"), "memory_gib": 0.5, "modalities": ["audio_out"]}
        }
    });
    let multi_dir = unique_temp_dir("locaility-calibrate-multi-node-reserve");
    fs::write(multi_dir.join("config.json"), multi_cfg.to_string()).unwrap();

    assert!(
        super::CALIBRATE_USAGE.contains("--nodes") && super::CALIBRATE_USAGE.contains("--modes"),
        "CALIBRATE_USAGE must document --nodes and --modes flags"
    );
    let multi_rc = cmd_bench_calibrate(
        &[
            "--role".into(),
            "audio-tts".into(),
            "--nodes".into(),
            "worker-a,local".into(),
            "--suite".into(),
            suite_path.display().to_string(),
            "--now".into(),
            "--json".into(),
        ],
        multi_dir.clone(),
    );
    assert_eq!(
        multi_rc, 0,
        "--nodes worker-a,local must size reserve_gate from first local model"
    );
    assert_eq!(local_holds_called.load(Ordering::SeqCst), 1);
    let mut fps = std::collections::BTreeMap::new();
    fps.insert("worker-a".into(), "fp_worker_gtx1080".into());
    assert_eq!(
        super::report_hardware_fingerprint(&["worker-a".into()], &fps, "fp_local"),
        "fp_worker_gtx1080"
    );
    let line = super::format_calibrated_summary_line(&super::CalibratedModelSummary {
        model: "piper-test".into(),
        node: "worker-a".into(),
        hardware_fingerprint: "fp_worker_gtx1080".into(),
        task_tier: "small".into(),
        cases_run: 3,
        cases_passed: 3,
        pass_rate: 1.0,
        avg_latency_ms: 825.2,
        tok_s: 56.6,
        measured_wh: Some(0.01),
        is_seeded: true,
    });
    assert!(line.contains("node=worker-a") && line.contains("fp=fp_worker_gtx1080"));

    srv.abort();
    match prev_hw {
        Some(v) => std::env::set_var("LOCAILITY_HARDWARE_JSON", v),
        None => std::env::remove_var("LOCAILITY_HARDWARE_JSON"),
    }
    let _ = fs::remove_dir_all(&multi_dir);
    let _ = fs::remove_dir_all(&dir);
}
