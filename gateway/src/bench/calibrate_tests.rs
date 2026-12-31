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
