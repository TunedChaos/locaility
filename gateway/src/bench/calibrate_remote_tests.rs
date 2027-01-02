// gateway/src/bench/calibrate_remote_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node `--nodes` and 4-tier `--modes` integration tests for `locaility bench calibrate`.

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use super::*;
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::store::open_readonly;

#[test]
fn calibrate_remote_nodes_flag_skips_local_hold_pins_strict_and_records_worker_fingerprint() {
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
    let hw_file = dir.join("hw_fixture.json");
    fs::write(
        &hw_file,
        serde_json::to_string(&crate::hardware::HardwareInfo {
            os: "linux".to_string(),
            ram_total_bytes: 32 * 1024 * 1024 * 1024,
            ram_available_bytes: 16 * 1024 * 1024 * 1024,
            ram_total_gib: 32.0,
            gpus: vec![crate::hardware::GpuInfo {
                vendor: "amd".to_string(),
                index: 0,
                name: "RX".to_string(),
                vram_total_mib: 12288,
                vram_free_mib: 8192,
                unified: Some(false),
            }],
            gpu_count: 1,
            ..crate::hardware::HardwareInfo::default()
        })
        .unwrap(),
    )
    .unwrap();
    let _hw_guard = crate::kit::test_env::EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw_file);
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
    drop(_hw_guard);
    let _ = fs::remove_dir_all(&multi_dir);
    let _ = fs::remove_dir_all(&dir);
}
