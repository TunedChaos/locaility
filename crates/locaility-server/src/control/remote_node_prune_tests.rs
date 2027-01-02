// crates/locaility-server/src/control/remote_node_prune_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Regression tests for worker-only `409` staged deferral, remote `slots`
//! restart-flag isolation from the local coordinator, and worker/coordinator
//! `locaility.db` usage-history model pruning (`action: "prune"`).

use std::fs;

use serde_json::{json, Value};

use super::remote_node_tests::{get_json, post_json, start_cluster};
use crate::usage::UsageDb;

#[tokio::test]
async fn staged_remote_slots_defers_on_worker_409_and_keeps_coordinator_restart_clean() {
    let fx = start_cluster("worker-only-lock", None, false).await;

    // Hold ONLY the worker-local download_gate (coordinator LockScope::Node("w1") is empty!).
    let dl_guard = fx.worker_state.download_gate.lock().await;

    let (stg_code, stg_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/config",
        &json!({
            "patch": {
                "slots": [
                    { "name": "gpu0", "role": "general", "memory_gib": 20.0, "max_concurrency": 2 }
                ]
            },
            "dry_run": false,
            "mode": "stage_when_idle"
        }),
    )
    .await;
    assert_eq!(
        stg_code, 202,
        "expected 202 staged on worker lock: {stg_body}"
    );

    // Draining while worker download_gate is STILL held must defer (keep pending), NOT fail with 409!
    let _ = fx.coord_state.control.drain_unlocked(&fx.coord_state).await;
    let (_, mid_state) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(
        mid_state
            .get("staged")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "staged item must remain pending while worker returns 409: {mid_state}"
    );
    assert_eq!(
        mid_state
            .get("recent")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "worker 409 must not record terminal failure in recent outcomes: {mid_state}"
    );

    // Release worker download_gate and drain -> applies slots change, sets worker restart_required,
    // and keeps coordinator restart_required == false!
    drop(dl_guard);
    let _ = fx.coord_state.control.drain_unlocked(&fx.coord_state).await;
    let (_, final_state) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(
        final_state
            .pointer("/config/slots/0/memory_gib")
            .and_then(Value::as_f64),
        Some(20.0)
    );
    assert_eq!(
        final_state.get("restart_required").and_then(Value::as_bool),
        Some(true),
        "worker restart_required should be true after slots mutation"
    );
    assert!(
        !fx.coord_state.control.restart_pending(),
        "staged remote slots mutation must never set local coordinator restart_required"
    );
}

#[tokio::test]
async fn remote_and_local_model_prune_reads_usage_db_and_prunes_unused_models() {
    let fx = start_cluster("prune-usage", None, false).await;

    for dir in [&fx.worker_dir, &fx.coord_dir] {
        let p = dir.join("config.json");
        let mut cfg: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        cfg["models"]["alpha"] = json!({
            "memory_gib": 8.0,
            "url": "http://127.0.0.1:18766",
            "roles": ["general"]
        });
        cfg["models"]["unused-beta"] = json!({
            "memory_gib": 8.0,
            "url": "http://127.0.0.1:18766",
            "roles": ["general"]
        });
        fs::write(
            &p,
            format!("{}\n", serde_json::to_string_pretty(&cfg).unwrap()),
        )
        .unwrap();
    }
    let _ = crate::admin::reload_from_disk(&fx.coord_state).await;
    let _ = &fx.root_dir;

    let worker_usage = UsageDb::new(&fx.worker_dir).expect("open worker usage db");
    let rec = crate::usage::UsageRecord {
        model: Some("alpha".to_string()),
        slot: Some("gpu0".to_string()),
        status: Some(200),
        outcome: Some("ok".to_string()),
        prompt_tokens: Some(32),
        completion_tokens: Some(16),
        ..crate::usage::UsageRecord::default()
    };
    worker_usage.append_sync(&rec);
    fx.coord_state.usage.append_sync(&rec);

    let (c_code, c_prune) = get_json(&fx.coord_url, "/admin/control/models?view=prune").await;
    assert_eq!(c_code, 200);
    assert_eq!(
        c_prune
            .pointer("/report/candidates/0/name")
            .and_then(Value::as_str),
        Some("unused-beta"),
        "coordinator prune must read <state_dir>/locaility.db: {c_prune}"
    );

    let (p_code, p_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/models",
        &json!({
            "action": "prune",
            "dry_run": true,
            "window_days": 30,
            "min_requests": 1
        }),
    )
    .await;
    assert_eq!(p_code, 200, "worker prune dry-run failed: {p_body}");
    assert_eq!(
        p_body
            .pointer("/report/candidates/0/name")
            .and_then(Value::as_str),
        Some("unused-beta"),
        "worker prune must read <worker_dir>/locaility.db: {p_body}"
    );

    let (ap_code, ap_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/models",
        &json!({
            "action": "prune",
            "dry_run": false,
            "mode": "immediate",
            "window_days": 30,
            "min_requests": 1
        }),
    )
    .await;
    assert_eq!(ap_code, 200, "worker prune apply failed: {ap_body}");
    assert_eq!(
        ap_body
            .get("removed")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str),
        Some("unused-beta")
    );

    // System-scoped worker unit forwards ?scope=system from coordinator NodeSshMeta to worker /control/system
    let coord_cfg_path = fx.coord_dir.join("config.json");
    let mut coord_cfg: Value =
        serde_json::from_str(&fs::read_to_string(&coord_cfg_path).unwrap()).unwrap();
    coord_cfg["nodes"]["w1"]["service_scope"] = json!("system");
    fs::write(
        &coord_cfg_path,
        format!("{}\n", serde_json::to_string_pretty(&coord_cfg).unwrap()),
    )
    .unwrap();
    let (sys_code, sys_body) = get_json(&fx.coord_url, "/admin/nodes/w1/control/system").await;
    assert_eq!(sys_code, 200, "worker system failed: {sys_body}");
    assert_eq!(
        sys_body.pointer("/services/scope").and_then(Value::as_str),
        Some("system"),
        "worker /control/system must honor coordinator service_scope: {sys_body}"
    );
}
