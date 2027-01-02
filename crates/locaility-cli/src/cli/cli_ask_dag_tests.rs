// crates/locaility-cli/src/cli/cli_ask_dag_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and concurrent execution tests for `cli_ask_dag`.

use super::*;
use crate::runtime::NativeRuntime;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

#[test]
fn detects_dag_vs_legacy_sequential_chain_specs() {
    let legacy = json!({
        "steps": [
            {"model": "m1", "prompt": "draft"},
            {"model": "m2", "prompt": "revise"}
        ]
    });
    assert!(!is_dag_spec(&legacy));

    let with_deps = json!({
        "steps": [
            {"id": "a", "model": "m1", "prompt": "draft a", "depends_on": []},
            {"id": "b", "model": "m2", "prompt": "join", "depends_on": ["a"]}
        ]
    });
    assert!(is_dag_spec(&with_deps));

    let mode_parallel = json!({
        "mode": "parallel",
        "steps": [
            {"prompt": "task 1"},
            {"prompt": "task 2"}
        ]
    });
    assert!(is_dag_spec(&mode_parallel));
}

#[test]
fn parses_subtask_shorthands_and_validates_cycles() {
    let s1 = parse_subtask_shorthand("code=coding:Write parser", 1).unwrap();
    assert_eq!(s1.id, "code");
    assert_eq!(s1.role.as_deref(), Some("coding"));
    assert_eq!(s1.prompt, "Write parser");

    let s2 = parse_subtask_shorthand("triage:Summarize logs", 2).unwrap();
    assert_eq!(s2.id, "subtask-2");
    assert_eq!(s2.role.as_deref(), Some("triage"));
    assert_eq!(s2.prompt, "Summarize logs");

    let s3 = parse_subtask_shorthand(r#"{"id":"j","node":"worker-a","prompt":"Hi"}"#, 3).unwrap();
    assert_eq!(s3.id, "j");
    assert_eq!(s3.node.as_deref(), Some("worker-a"));

    let mut cyclic = DagSpec {
        steps: vec![
            DagStep {
                id: "a".into(),
                prompt: "p1".into(),
                depends_on: vec!["b".into()],
                ..DagStep::default()
            },
            DagStep {
                id: "b".into(),
                prompt: "p2".into(),
                depends_on: vec!["a".into()],
                ..DagStep::default()
            },
        ],
        ..DagSpec::default()
    };
    assert!(validate_dag(&mut cyclic).unwrap_err().contains("cycle"));

    let mut missing = DagSpec {
        steps: vec![DagStep {
            id: "a".into(),
            prompt: "p1".into(),
            depends_on: vec!["ghost".into()],
            ..DagStep::default()
        }],
        ..DagSpec::default()
    };
    assert!(validate_dag(&mut missing)
        .unwrap_err()
        .contains("unknown step"));
}

#[derive(Clone)]
struct MockGwState {
    active: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
}

async fn mock_plan() -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "task_id": "batch-test",
        "plan": {
            "mode": "multi-node",
            "split_strategy": "multi-node-split",
            "parallel_slots_used": 2,
            "estimated_speedup": 1.8,
            "assignments": [
                {"subtask_id": "left", "role": "coding", "model": "coder-lg", "node": "local", "device": "gpu", "slot": "slot1", "action": "reuse_warm", "estimated_swap_s": 0.0, "estimated_transfer_s": 0.0, "estimated_tok_s": 100.0, "memory_gib": 18.0, "reason": "ok"},
                {"subtask_id": "right", "role": "triage", "model": "helper-sm", "node": "worker-a", "device": "gpu", "slot": "slot2", "action": "reuse_warm", "estimated_swap_s": 0.0, "estimated_transfer_s": 0.0, "estimated_tok_s": 150.0, "memory_gib": 4.0, "reason": "ok"}
            ],
            "staging_actions": [],
            "download_approvals_required": [],
            "override_warnings": []
        }
    }))
}

async fn mock_release() -> impl IntoResponse {
    Json(json!({"ok": true, "released_count": 0}))
}

async fn mock_chat(
    State(st): State<MockGwState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let cur = st.active.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = st.max_concurrent.fetch_max(cur, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    st.active.fetch_sub(1, Ordering::SeqCst);

    let node = headers
        .get("x-locaility-node")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("local")
        .to_string();
    let slot = headers
        .get("x-locaility-slot")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("slot1")
        .to_string();
    let prompt = body
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    if prompt.contains("CANCEL_ME") {
        let mut resp = (
            StatusCode::GONE,
            Json(json!({
                "error": {
                    "code": "prompt_cancelled_by_user",
                    "message": "cancelled in queue",
                    "do_not_resubmit": true
                }
            })),
        )
            .into_response();
        resp.headers_mut()
            .insert("X-LOCAILITY-Cancelled", HeaderValue::from_static("true"));
        return resp;
    }
    if prompt.contains("FAIL_ME") {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": {"message": "upstream boom"}})),
        )
            .into_response();
    }
    let model = body.get("model").and_then(Value::as_str).unwrap_or("m");
    let mut resp = Json(json!({
        "choices": [{"message": {"content": format!("ans:{model}@{node}:{prompt}")}}]
    }))
    .into_response();
    resp.headers_mut()
        .insert("X-LOCAILITY-Node", HeaderValue::from_str(&node).unwrap());
    resp.headers_mut()
        .insert("X-LOCAILITY-Slot", HeaderValue::from_str(&slot).unwrap());
    resp.headers_mut()
        .insert("X-LOCAILITY-Model", HeaderValue::from_str(model).unwrap());
    resp
}

async fn spawn_mock_gw() -> (u16, Arc<AtomicUsize>) {
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let st = MockGwState {
        active: Arc::new(AtomicUsize::new(0)),
        max_concurrent: Arc::clone(&max_concurrent),
    };
    let app = Router::new()
        .route("/admin/plan", post(mock_plan))
        .route("/admin/plan/{id}/release", post(mock_release))
        .route("/v1/chat/completions", post(mock_chat))
        .with_state(st);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, max_concurrent)
}

#[tokio::test]
async fn executes_parallel_wave_across_nodes_and_feeds_join_step() {
    let (port, max_conc) = spawn_mock_gw().await;
    let mut cfg = Config::default();
    cfg.gateway.host = "127.0.0.1".into();
    cfg.gateway.port = port;
    let dir = crate::kit::test_env::unique_temp_dir("dag-ok");
    let rt = NativeRuntime::new(cfg.clone(), dir.clone());

    let spec = DagSpec {
        mode: Some("dag".into()),
        task_id: Some("batch-test".into()),
        steps: vec![
            DagStep {
                id: "left".into(),
                role: Some("coding".into()),
                prompt: "build A".into(),
                ..DagStep::default()
            },
            DagStep {
                id: "right".into(),
                role: Some("triage".into()),
                prompt: "check B".into(),
                ..DagStep::default()
            },
            DagStep {
                id: "join".into(),
                model: "coder-lg".into(),
                node: Some("local".into()),
                depends_on: vec!["left".into(), "right".into()],
                prompt: "combine".into(),
                ..DagStep::default()
            },
        ],
        ..DagSpec::default()
    };
    let ctx = DagExecContext {
        shared_files_txt: String::new(),
        task_input: None,
        shared_system: None,
        default_max_tokens: None,
        default_temp: None,
        json_mode: false,
        agent: "test".into(),
        tag: None,
    };
    let rep = execute_dag(&cfg, &rt, true, &dir, spec, ctx).await.unwrap();
    assert!(rep.ok);
    assert_eq!(rep.exit_code, 0);
    assert!(max_conc.load(Ordering::SeqCst) >= 2);
    assert_eq!(rep.parallel_nodes_used, vec!["local", "worker-a"]);
    assert!(rep.steps[2].output.contains("Dependency left"));
    assert!(rep.steps[2].output.contains("Dependency right"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn settles_independent_siblings_skips_dependents_and_propagates_410_cancel() {
    let (port, _) = spawn_mock_gw().await;
    let mut cfg = Config::default();
    cfg.gateway.host = "127.0.0.1".into();
    cfg.gateway.port = port;
    let dir = crate::kit::test_env::unique_temp_dir("dag-cancel");
    let rt = NativeRuntime::new(cfg.clone(), dir.clone());

    let spec = DagSpec {
        mode: Some("dag".into()),
        steps: vec![
            DagStep {
                id: "good".into(),
                model: "coder-lg".into(),
                node: Some("local".into()),
                prompt: "succeeds".into(),
                ..DagStep::default()
            },
            DagStep {
                id: "bad".into(),
                model: "helper-sm".into(),
                node: Some("worker-a".into()),
                prompt: "CANCEL_ME".into(),
                ..DagStep::default()
            },
            DagStep {
                id: "after_bad".into(),
                model: "coder-lg".into(),
                depends_on: vec!["bad".into()],
                prompt: "must skip".into(),
                ..DagStep::default()
            },
        ],
        ..DagSpec::default()
    };
    let ctx = DagExecContext {
        shared_files_txt: String::new(),
        task_input: None,
        shared_system: None,
        default_max_tokens: None,
        default_temp: None,
        json_mode: false,
        agent: "test".into(),
        tag: None,
    };
    let rep = execute_dag(&cfg, &rt, true, &dir, spec, ctx).await.unwrap();
    assert!(!rep.ok);
    assert!(rep.cancelled);
    assert!(rep.do_not_retry);
    assert_eq!(rep.exit_code, 6);
    assert_eq!(rep.steps[0].status, "ok");
    assert!(!rep.steps[0].output.is_empty());
    assert_eq!(rep.steps[1].status, "cancelled");
    assert!(rep.steps[1].do_not_retry);
    assert_eq!(rep.steps[2].status, "skipped_dependency_failed");
    let _ = std::fs::remove_dir_all(&dir);
}
