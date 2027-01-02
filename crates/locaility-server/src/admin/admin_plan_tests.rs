// crates/locaility-server/src/admin/admin_plan_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for remote worker inventory resolution and parallel slot spin-up in `admin_plan`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::*;
use crate::placement::{PlacementAction, PlacementRequest, SubtaskSpec};

#[tokio::test]
async fn remote_inventory_resolves_live_worker_models_and_config_fallback_for_unloaded_slots() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/models",
        get(|| async {
            Json(json!({
                "node_id": "w1",
                "models": [
                    {
                        "name": "qwen3-0.6b",
                        "installed": true,
                        "size_gib": 0.6,
                        "memory_gib": 2.65
                    }
                ]
            }))
        }),
    );
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = Config::from_value(&json!({
        "runtime": "static",
        "models": {
            "qwen3-0.6b": {
                "source": "Qwen/Qwen3-0.6B-GGUF:Q8_0",
                "size_gib": 0.6,
                "memory_gib": 2.65,
                "tier": "small",
                "roles": ["triage"]
            },
            "qwen3-coder": {
                "source": "unsloth/Qwen3-Coder-30B-A3B-GGUF:Q4_K_M",
                "size_gib": 16.45,
                "memory_gib": 18.95,
                "tier": "large",
                "roles": ["code"]
            }
        },
        "nodes": {
            "w1": {
                "url": format!("http://{addr}"),
                "node_id": "w1",
                "allow_plaintext": true,
                "models": ["qwen3-coder"]
            }
        },
        "slots": [
            {"name": "worker-gpu", "node": "w1", "device": "gpu", "memory_gib": 6.0},
            {"name": "worker-cpu", "node": "w1", "device": "cpu", "execution_mode": "cpu", "memory_gib": 26.6}
        ]
    }))
    .unwrap();

    let slots = vec![
        SlotSnapshot {
            name: "worker-gpu".into(),
            node: "w1".into(),
            device: "gpu".into(),
            memory_gib: 6.0,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "worker-cpu".into(),
            node: "w1".into(),
            device: "cpu".into(),
            memory_gib: 26.6,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
    ];

    let live_inv = crate::admin_node_models::fetch_worker_installed_inventory(
        "w1",
        cfg.nodes.get("w1").unwrap(),
        2.0,
    )
    .await
    .expect("live worker inventory");
    let merged = merge_remote_inventory(&cfg, "w1", &slots, Some(live_inv));
    let names: Vec<&str> = merged.iter().map(|m| m.name.as_str()).collect();
    assert!(names.contains(&"qwen3-0.6b"));
    assert!(names.contains(&"qwen3-coder"));

    let profiles = vec![NodeProfile {
        name: "w1".into(),
        healthy: true,
        enabled: true,
        cpu_count: 24,
        ram_total_gib: 32.0,
        gpu_budget_gib: 6.0,
        cpu_budget_gib: 26.6,
        disk_free_gib: 500.0,
        disk_reserve_gib: 20.0,
        installed_models: merged,
        throughput: Vec::new(),
    }];
    let req = PlacementRequest {
        subtasks: vec![
            SubtaskSpec {
                id: "sub-1".into(),
                role: "triage".into(),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "sub-2".into(),
                role: "code".into(),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &profiles, &req).unwrap();
    assert_eq!(plan.assignments.len(), 2);
    for a in &plan.assignments {
        assert_eq!(
            a.action,
            PlacementAction::LoadEmpty,
            "expected LoadEmpty on simultaneous remote slots, got: {a:?}"
        );
    }
    srv.abort();
}

#[tokio::test]
async fn admin_load_parallel_runs_distinct_remote_and_local_slots_simultaneously() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let active_cl = Arc::clone(&active);
    let peak_cl = Arc::clone(&peak);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/load",
        post(move |Json(body): Json<Value>| {
            let a = Arc::clone(&active_cl);
            let p = Arc::clone(&peak_cl);
            async move {
                let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                p.fetch_max(cur, Ordering::SeqCst);
                for _ in 0..25 {
                    if p.load(Ordering::SeqCst) >= 2 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                a.fetch_sub(1, Ordering::SeqCst);
                let slot = body.get("slot").and_then(Value::as_str).unwrap_or("s");
                let model = body.get("model").and_then(Value::as_str).unwrap_or("m");
                Json(json!({
                    "node_id": "w1",
                    "url": format!("http://{addr}"),
                    "api_model": model,
                    "model": model,
                    "slot": slot
                }))
            }
        }),
    );
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = crate::kit::test_env::unique_temp_dir("parallel-admin-load");
    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "models": {
            "m-small": {"source": "org/m-small:Q8_0", "size_gib": 0.6, "memory_gib": 2.5},
            "m-code":  {"source": "org/m-code:Q4_K_M", "size_gib": 8.0, "memory_gib": 11.0}
        },
        "nodes": {
            "w1": {
                "url": format!("http://{addr}"),
                "node_id": "w1",
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "worker-gpu", "node": "w1", "device": "gpu", "memory_gib": 6.0},
            {"name": "worker-cpu", "node": "w1", "device": "cpu", "execution_mode": "cpu", "memory_gib": 26.6}
        ]
    }))
    .unwrap();
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let ctrl = crate::controller::Controller::Native {
        cfg: Arc::clone(&cfg_arc),
        state_dir: dir.clone(),
    };
    let sched = Scheduler::new(cfg_arc, ctrl);

    let results = sched
        .admin_load_parallel(&[
            ("m-small".to_string(), "worker-gpu".to_string()),
            ("m-code".to_string(), "worker-cpu".to_string()),
        ])
        .await;
    assert_eq!(results.len(), 2);
    for (_, _, r) in &results {
        assert!(r.is_ok(), "parallel load failed: {r:?}");
    }
    assert!(
        peak.load(Ordering::SeqCst) >= 2,
        "expected peak_concurrent_loads >= 2 (simultaneous spin-up), got {}",
        peak.load(Ordering::SeqCst)
    );
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
