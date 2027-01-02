// crates/locaility-server/src/node/node_control_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and signed-HTTP security tests for `locaility-node` `/control/*`
//! endpoints and the `--allow-remote-host-priv` RCE boundary.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::net::TcpListener;

use crate::control::config_diff::ConfigMutationDelta;
use crate::control::host_priv::{
    configs_differ_on_host_privilege, delta_touches_host_privilege, is_host_privilege_config_path,
};
use crate::events::EventBus;
use crate::http_client;
use crate::kit::test_env::unique_temp_dir;
use crate::node::{node_router, parse_args, test_state_with_control_opts, NodeState};
use crate::node_transport;

fn write_initial_worker_cfg(dir: &Path) {
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime": "llamacpp",
            "threads": 8,
            "gateway": {
                "admin_token": "never-leak-worker-admin-secret"
            },
            "slots": [
                {"name": "w-gpu", "role": "general", "memory_gib": 16.0, "max_concurrency": 1}
            ],
            "energy": {
                "enabled": true,
                "cost_per_kwh": 0.16,
                "ups": {"enabled": false, "provider": "nut"}
            },
            "models_cleanup": {
                "prune_unused": true,
                "window_days": 30,
                "min_requests": 1
            },
            "models": {}
        }))
        .unwrap(),
    )
    .unwrap();
}

async fn spawn_test_worker(state: NodeState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = node_router(state, "127.0.0.1".to_string());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn signed_headers(token: &str, method: &str, url: &str, body: &[u8]) -> Vec<(String, String)> {
    let mut hdrs = vec![("authorization".to_string(), format!("Bearer {token}"))];
    hdrs.extend(node_transport::signed_request_headers(
        method, url, body, token,
    ));
    hdrs
}

#[test]
fn parses_allow_remote_host_priv_flag_and_blocks_self_unlock_in_host_priv() {
    let def = parse_args(std::iter::empty::<String>()).unwrap();
    assert!(!def.allow_remote_host_priv);

    let opted = parse_args(["--allow-remote-host-priv"].into_iter().map(str::to_string)).unwrap();
    assert!(opted.allow_remote_host_priv);

    assert!(is_host_privilege_config_path("allow_remote_host_priv"));
    assert!(is_host_privilege_config_path("node.allow_remote_host_priv"));
    assert!(is_host_privilege_config_path("allow_downloads"));
    assert!(is_host_privilege_config_path("node.allow_downloads"));

    let mut delta = ConfigMutationDelta::default();
    delta
        .patch
        .insert("node.allow_remote_host_priv".into(), json!(true));
    assert!(delta_touches_host_privilege(&delta));

    let old_cfg = json!({"runtime": "llamacpp"});
    let next_cfg = json!({"runtime": "llamacpp", "node": {"allow_remote_host_priv": true}});
    assert!(configs_differ_on_host_privilege(&old_cfg, &next_cfg));

    let fallback_svc = crate::node_control_ops::normalize_worker_services_result(
        "system",
        Err("system scope is only supported on Linux".to_string()),
    );
    assert_eq!(fallback_svc["scope"], "system");
    assert_eq!(fallback_svc["units"], json!([]));
    assert_eq!(
        fallback_svc["error"],
        "system scope is only supported on Linux"
    );
}

#[tokio::test]
async fn worker_control_enforces_401_before_403_and_scrubs_secrets() {
    let dir = unique_temp_dir("node-ctrl-auth");
    write_initial_worker_cfg(&dir);
    let state = test_state_with_control_opts(
        Arc::new(EventBus::new()),
        Some("worker-secret-tok"),
        Some("worker-3900x"),
        dir.clone(),
        false,
        false,
        true,
    );
    let (base, handle) = spawn_test_worker(state).await;

    for (method, path, body) in [
        ("GET", "/control/state", Vec::new()),
        (
            "POST",
            "/control/config",
            br#"{"dry_run":false,"patch":{"server_bin":"/bin/sh"}}"#.to_vec(),
        ),
        (
            "POST",
            "/control/backups/restore",
            br#"{"name":"config.json.locaility-bak-20260101"}"#.to_vec(),
        ),
        ("GET", "/control/models", Vec::new()),
        (
            "POST",
            "/control/models",
            br#"{"action":"remove","models":["a"]}"#.to_vec(),
        ),
        ("GET", "/control/system", Vec::new()),
    ] {
        let url = format!("{base}{path}");
        let (st_no_auth, _) = http_client::http_json_ca(method, &url, &[], body.clone(), 5.0, None)
            .await
            .unwrap();
        assert_eq!(
            st_no_auth, 401,
            "{method} {path} without auth must return 401"
        );

        // Bearer without required HMAC signature must also return 401 before 403/400.
        let unsigned_hdr = vec![(
            "authorization".to_string(),
            "Bearer worker-secret-tok".to_string(),
        )];
        let (st_unsigned, _) =
            http_client::http_json_ca(method, &url, &unsigned_hdr, body, 5.0, None)
                .await
                .unwrap();
        assert_eq!(st_unsigned, 401, "{method} {path} unsigned must return 401");
    }

    let state_url = format!("{base}/control/state");
    let hdrs = signed_headers("worker-secret-tok", "GET", &state_url, &[]);
    let (st, payload) = http_client::http_json_ca("GET", &state_url, &hdrs, Vec::new(), 5.0, None)
        .await
        .unwrap();
    assert_eq!(st, 200, "signed GET /control/state failed: {payload}");
    assert_eq!(payload["node_id"], "worker-3900x");
    assert_eq!(payload["allow_remote_host_priv"], false);
    assert_eq!(payload["restart_required"], false);
    assert!(!payload
        .to_string()
        .contains("never-leak-worker-admin-secret"));

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worker_control_applies_hot_reload_blocks_rce_unless_opted_in_and_restores_backup() {
    let dir = unique_temp_dir("node-ctrl-apply");
    write_initial_worker_cfg(&dir);
    let state = test_state_with_control_opts(
        Arc::new(EventBus::new()),
        Some("worker-secret-tok"),
        Some("worker-3900x"),
        dir.clone(),
        false,
        false,
        true,
    );
    let (base, handle) = spawn_test_worker(state.clone()).await;

    // 1. RCE / host-privilege paths are blocked with 403 when allow_remote_host_priv is false.
    for forbidden_patch in [
        json!({"dry_run": false, "patch": {"server_bin": "/bin/sh"}}),
        json!({"dry_run": false, "patch": {"node.allow_remote_host_priv": true}}),
        json!({"dry_run": false, "patch": {"allow_downloads": true}}),
    ] {
        let url = format!("{base}/control/config");
        let raw = serde_json::to_vec(&forbidden_patch).unwrap();
        let hdrs = signed_headers("worker-secret-tok", "POST", &url, &raw);
        let (st, resp) = http_client::http_json_ca("POST", &url, &hdrs, raw, 5.0, None)
            .await
            .unwrap();
        assert_eq!(
            st, 403,
            "expected 403 for {forbidden_patch}, got {st}: {resp}"
        );
        assert_eq!(resp["error"]["code"], "node_host_priv_disabled");
    }

    // 2. Dry-run and immediate apply of safe worker settings succeed, back up config, and reload rt.
    let cfg_url = format!("{base}/control/config");
    let apply_body = serde_json::to_vec(&json!({
        "dry_run": false,
        "patch": {
            "energy.cost_per_kwh": 0.21,
            "threads": 16,
            "slots": [
                {"name": "w-gpu", "role": "general", "memory_gib": 20.0, "max_concurrency": 1}
            ]
        }
    }))
    .unwrap();
    let hdrs = signed_headers("worker-secret-tok", "POST", &cfg_url, &apply_body);
    let (st, resp) = http_client::http_json_ca("POST", &cfg_url, &hdrs, apply_body, 5.0, None)
        .await
        .unwrap();
    assert_eq!(st, 200, "apply failed: {resp}");
    assert_eq!(resp["applied"], true);
    assert_eq!(resp["restart_needed"], true);
    assert_eq!(state.rt.lock().await.cfg.threads, Some(16));

    // 3. State now reports restart_required=true and 1 backup; restoring backup rolls threads back to 8.
    let state_url = format!("{base}/control/state");
    let shdrs = signed_headers("worker-secret-tok", "GET", &state_url, &[]);
    let (_, st_body) = http_client::http_json_ca("GET", &state_url, &shdrs, Vec::new(), 5.0, None)
        .await
        .unwrap();
    assert_eq!(st_body["restart_required"], true);
    let bak_name = st_body["backups"][0]["name"].as_str().unwrap().to_string();

    let restore_url = format!("{base}/control/backups/restore");
    let restore_raw = serde_json::to_vec(&json!({"dry_run": false, "name": bak_name})).unwrap();
    let rhdrs = signed_headers("worker-secret-tok", "POST", &restore_url, &restore_raw);
    let (rst, rbody) =
        http_client::http_json_ca("POST", &restore_url, &rhdrs, restore_raw, 5.0, None)
            .await
            .unwrap();
    assert_eq!(rst, 200, "restore failed: {rbody}");
    assert_eq!(state.rt.lock().await.cfg.threads, Some(8));

    // 4. GET /control/system returns sanitized worker doctor + service status.
    let sys_url = format!("{base}/control/system");
    let sys_hdrs = signed_headers("worker-secret-tok", "GET", &sys_url, &[]);
    let (sys_st, sys_body) =
        http_client::http_json_ca("GET", &sys_url, &sys_hdrs, Vec::new(), 5.0, None)
            .await
            .unwrap();
    assert_eq!(sys_st, 200, "GET /control/system failed: {sys_body}");
    assert!(sys_body.get("doctor").is_some());
    assert!(sys_body.get("services").is_some());

    handle.abort();

    // 5. When started with allow_remote_host_priv=true, server_args succeeds, but self-toggling
    // allow_remote_host_priv over HTTP is STILL blocked!
    let state_priv = test_state_with_control_opts(
        Arc::new(EventBus::new()),
        Some("worker-secret-tok"),
        Some("worker-3900x"),
        dir.clone(),
        false,
        true,
        true,
    );
    let (base2, handle2) = spawn_test_worker(state_priv).await;
    let url2 = format!("{base2}/control/config");
    let ok_priv = serde_json::to_vec(&json!({
        "dry_run": false,
        "patch": {"server_args": ["--flash-attn"]}
    }))
    .unwrap();
    let hdrs2 = signed_headers("worker-secret-tok", "POST", &url2, &ok_priv);
    let (st2, _) = http_client::http_json_ca("POST", &url2, &hdrs2, ok_priv, 5.0, None)
        .await
        .unwrap();
    assert_eq!(st2, 200, "opted-in worker should accept server_args");

    let self_toggle = serde_json::to_vec(&json!({
        "dry_run": false,
        "patch": {"node.allow_remote_host_priv": false}
    }))
    .unwrap();
    let hdrs3 = signed_headers("worker-secret-tok", "POST", &url2, &self_toggle);
    let (st3, _) = http_client::http_json_ca("POST", &url2, &hdrs3, self_toggle, 5.0, None)
        .await
        .unwrap();
    assert_eq!(
        st3, 403,
        "remote HTTP must never mutate allow_remote_host_priv itself"
    );

    handle2.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn worker_idle_warm_slot_stays_unlocked_while_busy_slot_gates_slots_with_global_lock() {
    let _env_guard = crate::kit::test_env::lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        use axum::routing::get;
        use axum::{Json, Router};
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = unique_temp_dir("node-ctrl-warm-vs-busy");
        let busy_flag = Arc::new(AtomicBool::new(false));
        let busy_for_slots = Arc::clone(&busy_flag);

        let mock_llama = Router::new()
            .route(
                "/models",
                get(|| async {
                    Json(json!({
                        "data": [{ "id": "alpha", "status": { "value": "loaded" } }]
                    }))
                }),
            )
            .route(
                "/slots",
                get(move || {
                    let is_busy = busy_for_slots.load(Ordering::Relaxed);
                    async move {
                        Json(json!([{
                            "id": 0,
                            "is_processing": is_busy,
                            "state": usize::from(is_busy)
                        }]))
                    }
                }),
            );
        let llama_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let llama_port = llama_listener.local_addr().unwrap().port();
        let llama_handle = tokio::spawn(async move {
            let _ = axum::serve(llama_listener, mock_llama).await;
        });

        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_default();
        let model_src = if home.len() > 2 {
            format!("{home}/models/alpha.gguf")
        } else {
            "models/alpha.gguf".to_string()
        };
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "runtime": "llamacpp",
                "host": "127.0.0.1",
                "backend_port": llama_port,
                "threads": 6,
                "slots": [
                    {"name": "gpu0", "role": "general", "memory_gib": 16.0, "max_concurrency": 1}
                ],
                "models": {
                    "alpha": {"memory_gib": 8.0, "source": model_src}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("server.json"),
            serde_json::to_string(&json!({
                "pid": std::process::id(),
                "port": llama_port,
                "started": 1
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("slots.json"), "{\"gpu0\":\"alpha\"}\n").unwrap();

        let state = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some("worker-secret-tok"),
            Some("worker-3900x"),
            dir.clone(),
            false,
            false,
            true,
        );
        let (base, handle) = spawn_test_worker(state).await;

        // 1. Idle warm model in VRAM (is_processing=false) must NOT report active execution locks.
        let st_url = format!("{base}/control/state");
        let hdrs = signed_headers("worker-secret-tok", "GET", &st_url, &[]);
        let (st_code, st_body) =
            http_client::http_json_ca("GET", &st_url, &hdrs, Vec::new(), 5.0, None)
                .await
                .unwrap();
        assert_eq!(st_code, 200);
        assert_eq!(
            st_body["locks"].as_array().map(Vec::len),
            Some(0),
            "idle warm model must not lock worker config: {}",
            st_body["locks"]
        );

        if home.len() > 2 {
            let state_serialized = st_body.to_string();
            assert!(
                !state_serialized.contains(&home)
                    && state_serialized.contains("~/models/alpha.gguf"),
                "worker /control/state failed to scrub home prefix: {st_body}"
            );
        }

        // Updating model metadata while warm model is idle succeeds immediately (200).
        let cfg_url = format!("{base}/control/config");
        let dry_body = serde_json::to_vec(&json!({
            "dry_run": true,
            "patch": {
                "models.alpha.context": 16384
            }
        }))
        .unwrap();
        let dhdrs = signed_headers("worker-secret-tok", "POST", &cfg_url, &dry_body);
        let (d_code, d_resp) =
            http_client::http_json_ca("POST", &cfg_url, &dhdrs, dry_body, 5.0, None)
                .await
                .unwrap();
        assert_eq!(d_code, 200, "idle warm model diff failed: {d_resp}");

        // 2. Flip slot to actively processing -> global + local_host + slot + model locks appear and gate slots!
        busy_flag.store(true, Ordering::Relaxed);
        let hdrs2 = signed_headers("worker-secret-tok", "GET", &st_url, &[]);
        let (_, busy_state) =
            http_client::http_json_ca("GET", &st_url, &hdrs2, Vec::new(), 5.0, None)
                .await
                .unwrap();
        let scopes: Vec<&str> = busy_state["locks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|l| l.get("scope").and_then(serde_json::Value::as_str))
            .collect();
        assert!(
            scopes.contains(&"global") && scopes.contains(&"local_host"),
            "busy worker must emit global and local_host locks, got {scopes:?}"
        );

        let slots_patch = serde_json::to_vec(&json!({
            "dry_run": false,
            "patch": {
                "slots": [
                    {"name": "gpu0", "role": "general", "memory_gib": 20.0, "max_concurrency": 2}
                ]
            }
        }))
        .unwrap();
        let shdrs = signed_headers("worker-secret-tok", "POST", &cfg_url, &slots_patch);
        let (s_code, s_resp) =
            http_client::http_json_ca("POST", &cfg_url, &shdrs, slots_patch, 5.0, None)
                .await
                .unwrap();
        assert_eq!(
            s_code, 409,
            "slots (RestartRequired) edit must be blocked with 409 when worker is busy: {s_resp}"
        );

        handle.abort();
        llama_handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn host_priv_blocks_mode_b_security_and_binary_fields() {
    use crate::control::config_diff::ConfigMutationDelta;
    use crate::control::host_priv::{
        configs_differ_on_host_privilege, delta_touches_host_privilege,
        is_host_privilege_config_path,
    };

    for path in [
        "allowed_coordinators",
        "allow_experimental_distributed",
        "rpc_server_bin",
        "protected_processes",
        "node.allowed_coordinators",
        "node.allow_experimental_distributed",
        "node.rpc_server_bin",
        "node.protected_processes",
        "nodes.worker-a.allowed_coordinators",
        "nodes.worker-a.rpc_server_bin",
    ] {
        assert!(
            is_host_privilege_config_path(path),
            "expected '{path}' to be guarded as host-privilege"
        );
        let mut delta = ConfigMutationDelta::default();
        delta.patch.insert(path.to_string(), json!(["x"]));
        assert!(
            delta_touches_host_privilege(&delta),
            "expected delta patching '{path}' to trip host-privilege guard"
        );
    }

    let base_cfg = json!({"schema_version": 1});
    for mutated in [
        json!({"schema_version": 1, "allowed_coordinators": ["81ca569b-272b-4cbf-862c-c2802f4416c4"]}),
        json!({"schema_version": 1, "allow_experimental_distributed": true}),
        json!({"schema_version": 1, "rpc_server_bin": "/tmp/evil"}),
        json!({"schema_version": 1, "protected_processes": []}),
        json!({"schema_version": 1, "nodes": {"w1": {"rpc_server_bin": "/tmp/evil"}}}),
    ] {
        assert!(
            configs_differ_on_host_privilege(&base_cfg, &mutated),
            "expected structural diff on {mutated} to trip host-privilege guard"
        );
    }
}
