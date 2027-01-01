// gateway/src/control/remote_node_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end integration tests for coordinator `/admin/nodes/{name}/control/*`
//! proxy routes, worker identity verification, dual coordinator+worker `409`
//! execution locks, per-node `stage_when_idle` queueing, legacy `404`
//! detection, BatchMode SSH worker service restart, and MCP `locaility_config`
//! remote node parity.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use axum::extract::connect_info::ConnectInfo;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::controller::Controller;
use crate::events::EventBus;
use crate::http_client;
use crate::node::{node_router, test_state_with_control_opts, NodeState};
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::{TaskHolds, TaskRequest};
use crate::usage::UsageDb;

static RN_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct RemoteClusterFixture {
    pub(super) root_dir: PathBuf,
    pub(super) coord_dir: PathBuf,
    pub(super) worker_dir: PathBuf,
    token_env: String,
    pub(super) coord_state: AppState,
    pub(super) worker_state: NodeState,
    pub(super) coord_url: String,
    coord_task: JoinHandle<()>,
    worker_task: JoinHandle<()>,
    legacy_task: JoinHandle<()>,
}

impl Drop for RemoteClusterFixture {
    fn drop(&mut self) {
        self.coord_task.abort();
        self.worker_task.abort();
        self.legacy_task.abort();
        std::env::remove_var(&self.token_env);
        let _ = fs::remove_dir_all(&self.root_dir);
    }
}

pub(super) async fn start_cluster(
    tag: &str,
    peer_override: Option<SocketAddr>,
    worker_host_priv: bool,
) -> RemoteClusterFixture {
    let seq = RN_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let root_dir = std::env::temp_dir().join(format!("locaility-rn-ctrl-{tag}-{pid}-{seq}"));
    let _ = fs::remove_dir_all(&root_dir);
    let coord_dir = root_dir.join("coord");
    let worker_dir = root_dir.join("worker");
    fs::create_dir_all(&coord_dir).expect("create coord dir");
    fs::create_dir_all(&worker_dir).expect("create worker dir");

    let token_env = format!("LOCAILITY_RN_TEST_TOK_{pid}_{seq}");
    let secret = format!("worker-secret-{pid}-{seq}");
    std::env::set_var(&token_env, &secret);

    let worker_cfg = json!({
        "schema_version": 1,
        "runtime": "static",
        "threads": 6,
        "energy": {
            "enabled": true,
            "cost_per_kwh": 0.14,
            "ups": { "enabled": false, "nominal_watts": 810.0 }
        },
        "models_cleanup": { "prune_unused": true, "window_days": 30 },
        "slots": [
            { "name": "gpu0", "role": "general", "memory_gib": 16.0, "max_concurrency": 1 }
        ],
        "models": {
            "alpha": { "memory_gib": 8.0, "url": "http://127.0.0.1:18766" }
        }
    });
    fs::write(
        worker_dir.join("config.json"),
        format!("{}\n", serde_json::to_string_pretty(&worker_cfg).unwrap()),
    )
    .expect("write worker config.json");

    let worker_events = Arc::new(EventBus::new());
    let worker_state = test_state_with_control_opts(
        worker_events,
        Some(&secret),
        Some("w1-node-id"),
        worker_dir.clone(),
        false,
        worker_host_priv,
        true,
    );
    let worker_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind worker");
    let worker_port = worker_listener.local_addr().unwrap().port();
    let worker_app = node_router(worker_state.clone(), "127.0.0.1".to_string());
    let worker_task = tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_app).await;
    });

    let legacy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind legacy");
    let legacy_port = legacy_listener.local_addr().unwrap().port();
    let legacy_app = Router::new().route(
        "/health",
        get(|| async { Json(json!({"status": "ok", "version": "0.15.0"})) }),
    );
    let legacy_task = tokio::spawn(async move {
        let _ = axum::serve(legacy_listener, legacy_app).await;
    });

    let unset_admin_env = format!("LOCAILITY_RN_UNSET_ADMIN_{pid}_{seq}");
    let coord_cfg = json!({
        "schema_version": 1,
        "runtime": "static",
        "gateway": {
            "host": "127.0.0.1",
            "port": 18765,
            "admin_token_env": unset_admin_env,
            "idle_timeout_s": 900,
            "queue_timeout_s": 30,
            "max_queue": 8
        },
        "slots": [
            { "name": "slot1", "role": "general", "memory_gib": 16.0, "max_concurrency": 1 },
            { "name": "w1-slot1", "node": "w1", "role": "general", "memory_gib": 16.0, "max_concurrency": 1 }
        ],
        "nodes": {
            "w1": {
                "url": format!("http://127.0.0.1:{worker_port}"),
                "token_env": token_env,
                "signing_key_env": token_env,
                "node_id": "w1-node-id",
                "allow_plaintext": true,
                "ssh_target": "ops@127.0.0.1",
                "service_scope": "user"
            },
            "w1-bad-id": {
                "url": format!("http://127.0.0.1:{worker_port}"),
                "token_env": token_env,
                "signing_key_env": token_env,
                "node_id": "wrong-node-id",
                "allow_plaintext": true
            },
            "no-ssh": {
                "url": format!("http://127.0.0.1:{worker_port}"),
                "token_env": token_env,
                "signing_key_env": token_env,
                "node_id": "w1-node-id",
                "allow_plaintext": true
            },
            "legacy": {
                "url": format!("http://127.0.0.1:{legacy_port}"),
                "token_env": token_env,
                "signing_key_env": token_env,
                "allow_plaintext": true
            }
        },
        "models": {
            "alpha": { "memory_gib": 8.0, "url": "http://127.0.0.1:18766" }
        },
        "default_model": "alpha"
    });
    let coord_cfg_path = coord_dir.join("config.json");
    fs::write(
        &coord_cfg_path,
        format!("{}\n", serde_json::to_string_pretty(&coord_cfg).unwrap()),
    )
    .expect("write coord config.json");

    let parsed = Config::load(&coord_cfg_path).expect("load coord config");
    let cfg = Arc::new(RwLock::new(parsed));
    let scheduler = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    let usage = Arc::new(UsageDb::new(&coord_dir).expect("open usage db"));
    let task_holds = TaskHolds::new(&coord_dir.join("locaility.db"), 3600, 60, 120, 300, 5)
        .expect("open task holds");
    let coord_state = AppState::new(
        cfg,
        scheduler,
        Controller::Static,
        usage,
        task_holds,
        Some(coord_cfg_path),
    );

    let coord_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind coord");
    let coord_port = coord_listener.local_addr().unwrap().port();
    let app = crate::router(coord_state.clone());
    let coord_task = if let Some(peer) = peer_override {
        let wrapped = app.layer(axum::middleware::from_fn(
            move |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut().insert(ConnectInfo(peer));
                next.run(req).await
            },
        ));
        tokio::spawn(async move {
            let _ = axum::serve(coord_listener, wrapped).await;
        })
    } else {
        tokio::spawn(async move {
            let svc = app.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(coord_listener, svc).await;
        })
    };

    RemoteClusterFixture {
        root_dir,
        coord_dir,
        worker_dir,
        token_env,
        coord_state,
        worker_state,
        coord_url: format!("http://127.0.0.1:{coord_port}"),
        coord_task,
        worker_task,
        legacy_task,
    }
}

pub(super) async fn get_json(base_url: &str, path: &str) -> (u16, Value) {
    http_client::http_json("GET", &format!("{base_url}{path}"), &[], None, 30.0)
        .await
        .expect("GET request")
}

pub(super) async fn post_json(base_url: &str, path: &str, body: &Value) -> (u16, Value) {
    http_client::http_json("POST", &format!("{base_url}{path}"), &[], Some(body), 30.0)
        .await
        .expect("POST request")
}

async fn hold_worker_slot(state: &AppState, task_id: &str) {
    state
        .scheduler
        .claim_idle_slots(task_id, Some(&["w1-slot1".to_string()]), false)
        .expect("claim w1-slot1");
    let req = TaskRequest {
        id: task_id.to_string(),
        pid: Some(std::process::id()),
        steps_declared: Some(2),
        step: Some(1),
    };
    state
        .task_holds
        .bind(task_id, "w1-slot1", "alpha", &req)
        .await
        .expect("bind w1-slot1 hold");
}

async fn release_worker_slot(state: &AppState, task_id: &str) {
    state
        .task_holds
        .release(task_id)
        .await
        .expect("release task hold");
    state.scheduler.release_task_hold(task_id);
}

#[tokio::test]
async fn proxy_state_verifies_worker_identity_and_detects_legacy_404() {
    let fx = start_cluster("state", None, false).await;

    let (status, body) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(status, 200, "unexpected state response: {body}");
    assert_eq!(body.get("node").and_then(Value::as_str), Some("w1"));
    assert_eq!(
        body.pointer("/node_meta/has_ssh_target")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        body.pointer("/config/threads").and_then(Value::as_u64),
        Some(6)
    );
    assert_eq!(
        body.get("allow_remote_host_priv").and_then(Value::as_bool),
        Some(false)
    );

    // Mismatched node_id fails closed with 502 worker_identity_mismatch.
    let (bad_status, bad_body) =
        get_json(&fx.coord_url, "/admin/nodes/w1-bad-id/control/state").await;
    assert_eq!(bad_status, 502, "expected 502 mismatch: {bad_body}");
    assert_eq!(
        bad_body.pointer("/error/code").and_then(Value::as_str),
        Some("worker_identity_mismatch")
    );

    // Legacy v0.15.x worker without /control/* returns structured 404 worker_control_unsupported.
    let (leg_status, leg_body) = get_json(&fx.coord_url, "/admin/nodes/legacy/control/state").await;
    assert_eq!(leg_status, 404, "expected 404 legacy: {leg_body}");
    assert_eq!(
        leg_body.pointer("/error/code").and_then(Value::as_str),
        Some("worker_control_unsupported")
    );

    // Worker models & system proxy endpoints also work over signed transport.
    let (m_status, m_body) = get_json(&fx.coord_url, "/admin/nodes/w1/control/models").await;
    assert_eq!(m_status, 200, "models response: {m_body}");
    assert_eq!(m_body.get("node").and_then(Value::as_str), Some("w1"));

    let (sys_status, sys_body) = get_json(&fx.coord_url, "/admin/nodes/w1/control/system").await;
    assert_eq!(sys_status, 200, "system response: {sys_body}");
    assert!(sys_body.get("doctor").is_some());
}

#[tokio::test]
async fn busy_node_lock_blocks_immediate_config_with_409_and_stages_for_idle() {
    let fx = start_cluster("locks", None, false).await;
    hold_worker_slot(&fx.coord_state, "task-w1").await;

    // Coordinator lock on w1 is surfaced in worker control state.
    let (st_code, st_body) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(st_code, 200);
    let locks = st_body
        .get("locks")
        .and_then(Value::as_array)
        .expect("locks array");
    assert!(
        locks.iter().any(|l| {
            l.get("scope").and_then(Value::as_str) == Some("node")
                && l.get("target").and_then(Value::as_str) == Some("w1")
        }),
        "expected coordinator node lock on w1, got {locks:?}"
    );

    // HotReload field (energy.cost_per_kwh) succeeds immediately even while w1 is held.
    let (hot_code, hot_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/config",
        &json!({
            "patch": { "energy.cost_per_kwh": 0.22 },
            "dry_run": false,
            "mode": "immediate"
        }),
    )
    .await;
    assert_eq!(hot_code, 200, "hot reload should succeed: {hot_body}");

    // ExecutionLocked field (threads) returns 409 execution_in_progress in immediate mode.
    let (lock_code, lock_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/config",
        &json!({
            "patch": { "threads": 12 },
            "dry_run": false,
            "mode": "immediate"
        }),
    )
    .await;
    assert_eq!(lock_code, 409, "expected 409 lock: {lock_body}");
    assert_eq!(
        lock_body.pointer("/error/code").and_then(Value::as_str),
        Some("execution_in_progress")
    );

    // Host-privilege field (server_bin) fails closed with 403 before enqueueing into stage_when_idle.
    let (priv_code, priv_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/config",
        &json!({
            "patch": { "server_bin": "/tmp/evil" },
            "dry_run": false,
            "mode": "stage_when_idle"
        }),
    )
    .await;
    assert_eq!(priv_code, 403, "expected 403 RCE gate: {priv_body}");
    assert_eq!(
        priv_body.pointer("/error/code").and_then(Value::as_str),
        Some("node_host_priv_disabled")
    );

    // Valid ExecutionLocked field (threads) stages cleanly with 202 in stage_when_idle mode.
    let (stg_code, stg_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/config",
        &json!({
            "patch": { "threads": 12 },
            "dry_run": false,
            "mode": "stage_when_idle"
        }),
    )
    .await;
    assert_eq!(stg_code, 202, "expected 202 staged: {stg_body}");

    let (_, st_queued) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(
        st_queued
            .get("staged")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    // Release w1 hold and drain staged actions -> worker config updates over signed HTTP.
    release_worker_slot(&fx.coord_state, "task-w1").await;
    let drained = fx.coord_state.control.drain_unlocked(&fx.coord_state).await;
    assert_eq!(drained, 1, "expected 1 staged item drained");

    let (_, after_state) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(
        after_state
            .pointer("/config/threads")
            .and_then(Value::as_u64),
        Some(12)
    );
    let disk_worker: Value =
        serde_json::from_str(&fs::read_to_string(fx.worker_dir.join("config.json")).unwrap())
            .unwrap();
    assert_eq!(disk_worker.get("threads").and_then(Value::as_u64), Some(12));
    assert!(
        !fx.coord_state.control.restart_pending(),
        "remote worker mutation must not mark local coordinator restart_required"
    );

    // Restoring the worker backup rolls threads back to 6.
    let backup_name = after_state
        .pointer("/backups/0/name")
        .and_then(Value::as_str)
        .expect("worker backup created")
        .to_string();
    let (rest_code, rest_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/backups/restore",
        &json!({ "name": backup_name, "dry_run": false, "mode": "immediate" }),
    )
    .await;
    assert_eq!(rest_code, 200, "restore backup failed: {rest_body}");
    let (_, restored_state) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(
        restored_state
            .pointer("/config/threads")
            .and_then(Value::as_u64),
        Some(6)
    );
}

#[tokio::test]
async fn remote_service_restart_and_mcp_node_parity() {
    let fx = start_cluster("restart", None, false).await;

    // Missing ssh_target returns 400 ssh_target_required.
    let (no_ssh_code, no_ssh_body) = post_json(
        &fx.coord_url,
        "/admin/nodes/no-ssh/control/service/restart",
        &json!({ "dry_run": false }),
    )
    .await;
    assert_eq!(
        no_ssh_code, 400,
        "expected 400 missing ssh_target: {no_ssh_body}"
    );
    assert_eq!(
        no_ssh_body.pointer("/error/code").and_then(Value::as_str),
        Some("ssh_target_required")
    );

    // Non-loopback peer without admin token is rejected with 403 control_host_forbidden.
    let lan_peer: SocketAddr = "192.0.2.55:54321".parse().unwrap();
    let lan_fx = start_cluster("lan-forbid", Some(lan_peer), false).await;
    let (lan_code, lan_body) = post_json(
        &lan_fx.coord_url,
        "/admin/nodes/w1/control/service/restart",
        &json!({ "dry_run": false }),
    )
    .await;
    assert_eq!(lan_code, 403, "expected 403 non-loopback: {lan_body}");
    assert_eq!(
        lan_body.pointer("/error/code").and_then(Value::as_str),
        Some("control_host_forbidden")
    );

    // Active hold on w1 blocks immediate service restart with 409.
    hold_worker_slot(&fx.coord_state, "task-restart").await;
    let (busy_code, _) = post_json(
        &fx.coord_url,
        "/admin/nodes/w1/control/service/restart",
        &json!({ "dry_run": false, "mode": "immediate" }),
    )
    .await;
    assert_eq!(busy_code, 409);
    release_worker_slot(&fx.coord_state, "task-restart").await;

    // Fake SSH binary records command arguments when unlocked restart executes.
    fx.worker_state
        .restart_required
        .store(true, Ordering::Relaxed);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ssh_log = fx.root_dir.join("ssh-invocations.log");
        let fake_ssh = fx.root_dir.join("fake-ssh.sh");
        fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
                ssh_log.display()
            ),
        )
        .expect("write fake ssh");
        fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).expect("chmod fake ssh");

        let coord_url = fx.coord_url.clone();
        let fake_ssh_owned = fake_ssh.clone();
        let (rs_code, rs_body) = tokio::task::spawn_blocking(move || {
            let _env_lock = crate::kit::test_env::lock_env();
            let _ssh_guard =
                crate::kit::test_env::EnvGuard::set("LOCAILITY_SSH_BIN", &fake_ssh_owned);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("mini runtime");
            rt.block_on(post_json(
                &coord_url,
                "/admin/nodes/w1/control/service/restart",
                &json!({ "dry_run": false }),
            ))
        })
        .await
        .expect("join blocking ssh test");
        assert_eq!(rs_code, 200, "expected 200 ssh restart: {rs_body}");
        let logged = fs::read_to_string(&ssh_log).expect("read ssh log");
        assert!(logged.contains("BatchMode=yes"), "ssh log: {logged}");
        assert!(
            logged.contains("service restart --node --user"),
            "ssh log: {logged}"
        );
    }

    // MCP locaility_config node_show and node_set parity.
    let show_res = crate::mcp::tools_config::call(
        "locaility_config",
        &json!({ "action": "node_show", "node": "w1" }),
        &fx.coord_dir,
    )
    .await
    .expect("locaility_config tool");
    assert_ne!(show_res.get("isError").and_then(Value::as_bool), Some(true));
    let show_txt = show_res
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    let show_parsed: Value = serde_json::from_str(show_txt).expect("parse node_show json");
    assert_eq!(show_parsed.get("node").and_then(Value::as_str), Some("w1"));

    let set_res = crate::mcp::tools_config::call(
        "locaility_config",
        &json!({
            "action": "node_set",
            "node": "w1",
            "key": "energy.cost_per_kwh",
            "value": "0.31",
            "apply": true
        }),
        &fx.coord_dir,
    )
    .await
    .expect("locaility_config node_set");
    assert_ne!(
        set_res.get("isError").and_then(Value::as_bool),
        Some(true),
        "node_set error: {set_res}"
    );
    let (_, after_mcp) = get_json(&fx.coord_url, "/admin/nodes/w1/control/state").await;
    assert_eq!(
        after_mcp
            .pointer("/config/energy/cost_per_kwh")
            .and_then(Value::as_f64),
        Some(0.31)
    );
    assert_eq!(
        after_mcp
            .pointer("/config/energy/ups/nominal_watts")
            .and_then(Value::as_f64),
        Some(810.0),
        "dotted leaf patch must preserve sibling energy.ups fields"
    );
    let _ = AtomicBool::new(false);
}
