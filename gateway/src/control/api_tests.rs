// gateway/src/control/api_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end HTTP router tests for `/admin/control/*` endpoints, `409`
//! execution-phase lock guards, stage-for-idle queueing, backup restore,
//! model removal/download confirmation gates, and host-privilege `403` guards.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use axum::extract::connect_info::ConnectInfo;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::controller::Controller;
use crate::http_client;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::{TaskHolds, TaskRequest};
use crate::usage::UsageDb;

static API_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct ApiFixture {
    dir: PathBuf,
    config_path: PathBuf,
    state: AppState,
    base_url: String,
    server: JoinHandle<()>,
}

impl Drop for ApiFixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn start_fixture(
    tag: &str,
    extra_cfg: Option<Value>,
    peer_override: Option<SocketAddr>,
) -> ApiFixture {
    let seq = API_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("locaility-control-api-{tag}-{pid}-{seq}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp state dir");

    let mut initial_cfg = json!({
        "schema_version": 1,
        "runtime": "static",
        "gateway": {
            "host": "127.0.0.1", "port": 18765,
            "admin_token_env": format!("LOCAILITY_TEST_UNSET_TOKEN_{pid}_{seq}"),
            "idle_timeout_s": 900, "queue_timeout_s": 30, "max_queue": 8
        },
        "slots": [{"name": "slot1", "role": "general", "memory_gib": 16.0, "max_concurrency": 1}],
        "nodes": {"worker-1": {"url": "http://192.0.2.10:18770", "allow_plaintext": true, "weight": 1.0}},
        "models": {
            "alpha": {"memory_gib": 8.0, "url": "http://127.0.0.1:18766"},
            "beta": {"memory_gib": 8.0, "url": "http://127.0.0.1:18766"}
        },
        "default_model": "alpha"
    });
    if let Some(extra) = extra_cfg {
        if let (Some(base_obj), Some(extra_obj)) = (initial_cfg.as_object_mut(), extra.as_object())
        {
            for (k, v) in extra_obj {
                base_obj.insert(k.clone(), v.clone());
            }
        }
    }

    let config_path = dir.join("config.json");
    let rendered = serde_json::to_string_pretty(&initial_cfg).unwrap();
    fs::write(&config_path, format!("{rendered}\n")).expect("write initial config.json");

    let parsed = Config::load(&config_path).expect("load initial config");
    let cfg = Arc::new(RwLock::new(parsed));
    let scheduler = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    let usage = Arc::new(UsageDb::new(&dir).expect("open usage db"));
    let task_holds =
        TaskHolds::new(&dir.join("locaility.db"), 3600, 60, 120, 300, 5).expect("open task holds");
    let state = AppState::new(
        cfg,
        scheduler,
        Controller::Static,
        usage,
        task_holds,
        Some(config_path.clone()),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    let app = crate::router(state.clone());
    let server = if let Some(peer) = peer_override {
        let wrapped = app.layer(axum::middleware::from_fn(
            move |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut().insert(ConnectInfo(peer));
                next.run(req).await
            },
        ));
        tokio::spawn(async move {
            let _ = axum::serve(listener, wrapped).await;
        })
    } else {
        tokio::spawn(async move {
            let svc = app.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(listener, svc).await;
        })
    };

    ApiFixture {
        dir,
        config_path,
        state,
        base_url: format!("http://127.0.0.1:{port}"),
        server,
    }
}

async fn get_json(base_url: &str, path: &str) -> (u16, Value) {
    http_client::http_json("GET", &format!("{base_url}{path}"), &[], None, 10.0)
        .await
        .expect("GET request")
}

async fn post_json(base_url: &str, path: &str, body: &Value) -> (u16, Value) {
    http_client::http_json("POST", &format!("{base_url}{path}"), &[], Some(body), 10.0)
        .await
        .expect("POST request")
}

async fn hold_slot1(state: &AppState, task_id: &str, model: &str) {
    state
        .scheduler
        .claim_idle_slots(task_id, Some(&["slot1".to_string()]), true)
        .expect("claim slot1");
    let req = TaskRequest {
        id: task_id.to_string(),
        pid: Some(std::process::id()),
        steps_declared: Some(3),
        step: Some(1),
    };
    state
        .task_holds
        .bind(task_id, "slot1", model, &req)
        .await
        .expect("bind task hold");
}

async fn release_slot1(state: &AppState, task_id: &str) {
    state
        .task_holds
        .release(task_id)
        .await
        .expect("release hold");
    state.scheduler.release_task_hold(task_id);
}

#[tokio::test]
async fn control_state_scrubs_secrets_and_lists_options_preferences_and_backups() {
    let fx = start_fixture("state-scrub", None, None).await;

    let mut raw_cfg: Value =
        serde_json::from_str(&fs::read_to_string(&fx.config_path).unwrap()).unwrap();
    raw_cfg["gateway"]["admin_token"] = json!("leaked-admin-secret-value");
    raw_cfg["nodes"]["worker-1"]["token"] = json!("leaked-worker-secret-value");
    fs::write(
        &fx.config_path,
        format!("{}\n", serde_json::to_string_pretty(&raw_cfg).unwrap()),
    )
    .unwrap();

    fs::write(
        fx.dir.join("config.json.locaility-bak-20260101T000000Z"),
        "{}\n",
    )
    .unwrap();
    fs::write(
        fx.dir.join("config.json.locaility-bak-20261230T000000Z"),
        "{\"schema_version\":1}\n",
    )
    .unwrap();

    let (status, body) = get_json(&fx.base_url, "/admin/control/state").await;
    assert_eq!(status, 200, "unexpected response: {body}");

    let serialized = body.to_string();
    assert!(!serialized.contains("leaked-admin-secret-value"));
    assert!(!serialized.contains("leaked-worker-secret-value"));
    assert!(body["config"]["gateway"].get("admin_token").is_none());
    assert!(body["config"]["nodes"]["worker-1"].get("token").is_none());

    let opts = body["setup_options"]
        .as_array()
        .expect("setup_options array");
    assert!(opts
        .iter()
        .any(|o| o["id"] == "idle_timeout_s" && o["current"] == 900));
    assert!(!body["setup_features"].as_array().unwrap().is_empty());

    let prefs = body["preferences"].as_array().expect("preferences array");
    assert!(prefs
        .iter()
        .any(|p| p["id"] == "cloud_fallback" && p["status"] == "pending"));

    assert_eq!(
        body["field_tiers"]["gateway.idle_timeout_s"],
        json!("hot_reload")
    );
    assert_eq!(
        body["field_tiers"]["gateway.port"],
        json!("restart_required")
    );
    assert_eq!(body["restart_required"], json!(false));

    let backups = body["backups"].as_array().expect("backups array");
    assert_eq!(backups.len(), 2);
    for b in backups {
        let name = b["name"].as_str().expect("backup name");
        assert!(name.starts_with("config.json.locaility-bak-"));
        assert!(!name.contains(['/', '\\']));
        assert!(b["size_bytes"].as_u64().is_some());
        assert!(b["modified_ts"].as_u64().is_some() || b["modified_ts"].as_i64().is_some());
    }
}

#[tokio::test]
async fn control_config_dry_run_previews_diff_without_writing_disk() {
    let fx = start_fixture("cfg-dry-run", None, None).await;
    let before_raw = fs::read_to_string(&fx.config_path).unwrap();

    let (status, resp) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({
            "patch": {"gateway.idle_timeout_s": 600, "energy.cost_per_kwh": 0.16},
            "setup_set": {"ups_enabled": "true"},
            "preferences_set": {"cloud_fallback": "never"}
        }),
    )
    .await;
    assert_eq!(status, 200, "unexpected dry-run response: {resp}");
    assert_eq!(resp["dry_run"], json!(true));
    assert_eq!(resp["restart_needed"], json!(false));

    let changes = resp["changes"].as_array().expect("changes array");
    assert!(changes.iter().any(|c| c["path"] == "gateway.idle_timeout_s"
        && c["before"] == 900
        && c["after"] == 600
        && c["tier"] == "hot_reload"));
    assert!(changes.iter().any(|c| c["path"] == "energy.ups.enabled"
        && c["after"] == true
        && c["tier"] == "execution_locked"));
    assert!(changes
        .iter()
        .any(|c| c["path"] == "preferences.cloud_fallback"
            && c["after"] == "never"
            && c["tier"] == "hot_reload"));
    assert_eq!(before_raw, fs::read_to_string(&fx.config_path).unwrap());

    // Invalid types or literal secrets fail-closed with 400 before touching disk.
    for bad in [
        json!({"patch": {"gateway.port": "not-a-port"}, "dry_run": false}),
        json!({"patch": {"gateway.admin_token": "raw-secret"}, "dry_run": false}),
    ] {
        let (bad_st, _) = post_json(&fx.base_url, "/admin/control/config", &bad).await;
        assert_eq!(bad_st, 400);
    }
    assert_eq!(before_raw, fs::read_to_string(&fx.config_path).unwrap());
}

#[tokio::test]
async fn control_config_immediate_returns_409_when_locked_and_stages_when_requested() {
    let fx = start_fixture("cfg-409-stage", None, None).await;
    hold_slot1(&fx.state, "active-task-1", "alpha").await;

    // 1. Hot-reload fields apply immediately (200 OK) even while slot1 is held.
    let (hot_st, hot_resp) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"gateway.idle_timeout_s": 450}, "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(hot_st, 200, "hot-reload failed: {hot_resp}");
    assert_eq!(hot_resp["applied"], json!(true));
    assert_eq!(fx.state.config.read().unwrap().gateway.idle_timeout_s, 450);

    // 2. Execution-locked field (`threads`, LocalHost scope) in `immediate` mode -> 409 Conflict!
    let before_409_disk = fs::read_to_string(&fx.config_path).unwrap();
    let (st_409, resp_409) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"threads": 12}, "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(st_409, 409, "expected 409 Conflict: {resp_409}");
    assert_eq!(resp_409["error"]["code"], json!("execution_in_progress"));
    assert_eq!(resp_409["error"]["type"], json!("gateway"));
    assert!(!resp_409["blocking_locks"].as_array().unwrap().is_empty());
    assert_eq!(
        before_409_disk,
        fs::read_to_string(&fx.config_path).unwrap()
    );

    // 3. `stage_when_idle` mode -> 202 Accepted and queues StagedAction::ConfigWrite in FIFO order!
    let (st_202, resp_202) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"threads": 12}, "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    assert_eq!(st_202, 202, "expected 202 Accepted: {resp_202}");
    let first_id = resp_202["staged"]["id"].as_str().unwrap().to_string();

    let (s2_st, s2_resp) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"threads": 16, "gateway.idle_timeout_s": 300}, "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    assert_eq!(s2_st, 202);
    let second_id = s2_resp["staged"]["id"].as_str().unwrap().to_string();

    let (_, cancel_queued) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"threads": 99}, "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    let cancel_id = cancel_queued["staged"]["id"].as_str().unwrap();
    let (c_st, c_body) = post_json(
        &fx.base_url,
        &format!("/admin/control/staged/{cancel_id}/cancel"),
        &json!({}),
    )
    .await;
    assert_eq!(c_st, 200);
    assert_eq!(c_body["cancelled"], json!(true));

    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 0);

    release_slot1(&fx.state, "active-task-1").await;
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 2);
    let outcomes = fx.state.control.recent_outcomes();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].id, first_id);
    assert_eq!(outcomes[1].id, second_id);
    assert_eq!(fx.state.config.read().unwrap().threads, Some(16));
    assert_eq!(fx.state.config.read().unwrap().gateway.idle_timeout_s, 300);
}

#[tokio::test]
async fn control_backups_restore_validates_filename_and_restores_previous_config() {
    let fx = start_fixture("backups-restore", None, None).await;

    let (apply_st, _) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"default_model": "beta", "gateway.idle_timeout_s": 120}, "dry_run": false}),
    )
    .await;
    assert_eq!(apply_st, 200);
    assert_eq!(
        fx.state.config.read().unwrap().default_model.as_deref(),
        Some("beta")
    );

    let (_, state_body) = get_json(&fx.base_url, "/admin/control/state").await;
    let backup_name = state_body["backups"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();

    for bad in [
        "../config.json.locaility-bak-20260101T000000Z",
        "config.json",
        "config.json.locaility-bak-../../etc/passwd",
        "sub/config.json.locaility-bak-20260101T000000Z",
    ] {
        let (st, _) = post_json(
            &fx.base_url,
            "/admin/control/backups/restore",
            &json!({"name": bad, "dry_run": false}),
        )
        .await;
        assert_eq!(st, 400, "expected 400 for bad backup name '{bad}'");
    }

    let (dry_st, dry_body) = post_json(
        &fx.base_url,
        "/admin/control/backups/restore",
        &json!({"name": backup_name, "dry_run": true}),
    )
    .await;
    assert_eq!(dry_st, 200);
    assert_eq!(dry_body["dry_run"], json!(true));
    assert_eq!(
        fx.state.config.read().unwrap().default_model.as_deref(),
        Some("beta")
    );

    hold_slot1(&fx.state, "restore-lock-1", "beta").await;
    let (lock_st, lock_body) = post_json(
        &fx.base_url,
        "/admin/control/backups/restore",
        &json!({"name": backup_name, "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(lock_st, 409);
    assert_eq!(lock_body["error"]["code"], json!("execution_in_progress"));

    release_slot1(&fx.state, "restore-lock-1").await;
    let (ok_st, ok_body) = post_json(
        &fx.base_url,
        "/admin/control/backups/restore",
        &json!({"name": backup_name, "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(ok_st, 200);
    assert_eq!(ok_body["applied"], json!(true));
    assert_eq!(
        fx.state.config.read().unwrap().default_model.as_deref(),
        Some("alpha")
    );
    assert_eq!(fx.state.config.read().unwrap().gateway.idle_timeout_s, 900);
}

#[tokio::test]
async fn control_system_and_ssh_reject_unauthenticated_non_loopback_peer_with_403() {
    let lan_peer = SocketAddr::from(([192, 0, 2, 50], 54321));
    let lan_fx = start_fixture(
        "lan-host-priv",
        Some(json!({
            "gateway": {
                "host": "0.0.0.0", "port": 18765, "allow_insecure_lan": true,
                "admin_token_env": "LOCAILITY_TEST_LAN_UNSET_TOKEN", "idle_timeout_s": 900
            }
        })),
        Some(lan_peer),
    )
    .await;

    let (sys_get_st, sys_get_body) = get_json(&lan_fx.base_url, "/admin/control/system").await;
    assert_eq!(sys_get_st, 403);
    assert_eq!(
        sys_get_body["error"]["code"],
        json!("control_host_forbidden")
    );
    assert_eq!(sys_get_body["error"]["type"], json!("gateway"));

    let (sys_post_st, sys_post_body) = post_json(
        &lan_fx.base_url,
        "/admin/control/system",
        &json!({"action": "rules_audit", "dry_run": true}),
    )
    .await;
    assert_eq!(sys_post_st, 403);
    assert_eq!(
        sys_post_body["error"]["code"],
        json!("control_host_forbidden")
    );

    for ssh_payload in [
        json!({"action": "add", "name": "w2", "ssh_target": "ops@192.0.2.20", "dry_run": true}),
        json!({"action": "remove", "name": "worker-1", "purge_remote": true, "dry_run": true}),
        json!({"action": "rotate_token", "name": "worker-1", "dry_run": true}),
        json!({"action": "update", "name": "worker-1", "dry_run": true}),
    ] {
        let (st, body) = post_json(&lan_fx.base_url, "/admin/control/nodes", &ssh_payload).await;
        assert_eq!(st, 403, "expected 403 for {ssh_payload}: {body}");
        assert_eq!(body["error"]["code"], json!("control_host_forbidden"));
    }

    let (dl_st, dl_body) = post_json(
        &lan_fx.base_url,
        "/admin/control/models",
        &json!({"action": "download", "repo": "org/model-gguf", "capability": "code", "confirmed": true}),
    )
    .await;
    assert_eq!(dl_st, 403);
    assert_eq!(dl_body["error"]["code"], json!("control_host_forbidden"));

    let loop_fx = start_fixture("loop-host-priv", None, None).await;
    let (loop_st, loop_body) = get_json(&loop_fx.base_url, "/admin/control/system").await;
    assert_eq!(loop_st, 200);
    for k in ["doctor", "services", "rules", "hooks", "harnesses"] {
        assert!(loop_body.get(k).is_some(), "missing '{k}'");
    }

    let (tok_st, _) = post_json(
        &loop_fx.base_url,
        "/admin/control/nodes",
        &json!({"action": "add", "name": "w3", "url": "http://127.0.0.1:18770", "token": "raw-tok"}),
    )
    .await;
    assert_eq!(tok_st, 400);

    hold_slot1(&loop_fx.state, "svc-lock-1", "alpha").await;
    let (svc_409, svc_body) = post_json(
        &loop_fx.base_url,
        "/admin/control/system",
        &json!({"action": "service", "service_action": "restart", "target": "gateway", "dry_run": false}),
    )
    .await;
    assert_eq!(svc_409, 409);
    assert_eq!(svc_body["error"]["code"], json!("execution_in_progress"));
    release_slot1(&loop_fx.state, "svc-lock-1").await;
}

#[tokio::test]
async fn control_models_refuses_removing_held_model_with_409_and_requires_confirmed_download() {
    let fx = start_fixture("models-guard", None, None).await;

    let (inv_st, inv_body) = get_json(&fx.base_url, "/admin/control/models").await;
    assert_eq!(inv_st, 200);
    assert_eq!(inv_body["models"].as_array().unwrap().len(), 2);

    let (dl_st, dl_body) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "download", "repo": "org/test-gguf", "capability": "code"}),
    )
    .await;
    assert_eq!(dl_st, 400);
    assert_eq!(dl_body["error"]["code"], json!("confirmation_required"));

    hold_slot1(&fx.state, "model-hold-1", "alpha").await;
    let (rm_409_st, rm_409_body) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "remove", "name": "alpha", "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(rm_409_st, 409);
    assert_eq!(rm_409_body["error"]["code"], json!("execution_in_progress"));
    assert!(fx.state.config.read().unwrap().models.contains_key("alpha"));

    let (rm_beta_st, _) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "remove", "name": "beta", "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(rm_beta_st, 200);
    assert!(!fx.state.config.read().unwrap().models.contains_key("beta"));

    let (rm_stage_st, _) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "remove", "name": "alpha", "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    assert_eq!(rm_stage_st, 202);
    assert!(fx.state.config.read().unwrap().models.contains_key("alpha"));

    release_slot1(&fx.state, "model-hold-1").await;
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 1);
    assert!(!fx.state.config.read().unwrap().models.contains_key("alpha"));
}
