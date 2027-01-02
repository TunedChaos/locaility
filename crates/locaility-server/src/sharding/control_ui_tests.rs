// crates/locaility-server/src/sharding/control_ui_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! TDD suite for Mode B Control Panel & Finder HTTP contracts:
//! 1. Coordinator `GET /admin/control/state` exposes `sharding_plan` (`coordinator_uuid`,
//!    `pooled_vram_gib`, `shard_nodes`, `per_node_vram_gib`, `link_badge`, `link_warning`).
//! 2. Worker `GET /control/state` (proxied via `GET /admin/nodes/{name}/control/state`)
//!    exposes scrubbed `sharding` security/capability state (`allowed_coordinators`,
//!    `allow_experimental_distributed`, `rpc_server_available`, `rpc_server_bin`,
//!    `rpc_cache_bytes`, `protected_processes`).
//! 3. Coordinator `POST /admin/control/nodes` `action = "authorize_sharding"` supports
//!    dry-run preview and BatchMode SSH `allowed_coordinators` authorization with backup.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use serde_json::json;
use tokio::net::TcpListener;

use super::e2e_tests::fake_binaries;
use super::tests::mk_node_cfg;
use crate::config::{Config, SlotConfig};
use crate::controller::Controller;
use crate::events::EventBus;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, test_state_with_control_opts, NodeState};
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

async fn spawn_worker(state: NodeState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = node_router(state, "127.0.0.1".to_string());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

#[test]
fn control_state_exposes_coordinator_sharding_plan_and_worker_sharding_security() {
    let _env_lock = lock_env();
    let (fake_rpc, _) = fake_binaries();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let dir = unique_temp_dir("m6-ctrl-ui");
        let dir_w = dir.join("worker-a");
        let dir_c = dir.join("coord");
        std::fs::create_dir_all(dir_w.join("cache").join("rpc")).unwrap();
        std::fs::create_dir_all(&dir_c).unwrap();
        std::fs::write(dir_w.join("cache/rpc/tensor.bin"), vec![0u8; 4096]).unwrap();

        let coord_uuid = "00000000-0000-4000-8000-000000000701";
        let secret = "ctrl-ui-secret-0123456789abcdef";
        let tok_env = "LOCAILITY_CTRL_UI_TOK";

        std::fs::write(
            dir_w.join("config.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "node": {
                    "allowed_coordinators": [coord_uuid],
                    "allow_experimental_distributed": true,
                    "protected_processes": ["base-bot"]
                },
                "slots": [{ "name": "worker-gpu", "memory_gib": 8.0 }]
            }))
            .unwrap(),
        )
        .unwrap();

        let _tok = EnvGuard::set(tok_env, secret);
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
        let _net = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "2500:ethernet");

        let w_state = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_w,
            false,
            false,
            true,
        );
        let (w_url, w_handle) = spawn_worker(w_state).await;

        let mut nodes = BTreeMap::new();
        nodes.insert(
            "worker-a".to_string(),
            mk_node_cfg(&w_url, tok_env, Some("worker-a")),
        );

        let coord_cfg_json = json!({
            "schema_version": 1,
            "runtime": "llamacpp",
            "gateway": { "uuid": coord_uuid },
            "nodes": {
                "worker-a": {
                    "url": w_url,
                    "token_env": tok_env,
                    "signing_key_env": tok_env,
                    "node_id": "worker-a",
                    "ssh_target": "ops@198.51.100.20"
                }
            },
            "slots": [
                { "name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 22.0 },
                { "name": "worker-gpu", "node": "worker-a", "device": "gpu", "memory_gib": 6.0 }
            ]
        });
        let cfg_path = dir_c.join("config.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&coord_cfg_json).unwrap(),
        )
        .unwrap();

        let mut cfg = Config {
            runtime: "llamacpp".into(),
            slots: vec![
                SlotConfig {
                    name: "local-gpu".into(),
                    node: Some("local".into()),
                    memory_gib: 22.0,
                    ..SlotConfig::default()
                },
                SlotConfig {
                    name: "worker-gpu".into(),
                    node: Some("worker-a".into()),
                    memory_gib: 6.0,
                    ..SlotConfig::default()
                },
            ],
            nodes,
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());

        let cfg_arc = Arc::new(RwLock::new(cfg));
        let controller = Controller::Native {
            cfg: Arc::clone(&cfg_arc),
            state_dir: dir_c.clone(),
        };
        let sched = Scheduler::new(Arc::clone(&cfg_arc), controller.clone());
        let usage = Arc::new(UsageDb::new(&dir_c).unwrap());
        let holds = TaskHolds::new(&dir_c.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
        let app_state = AppState::new(cfg_arc, sched, controller, usage, holds, Some(cfg_path));

        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_port = gw_listener.local_addr().unwrap().port();
        let gw_app = crate::router(app_state)
            .into_make_service_with_connect_info::<SocketAddr>();
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        // 1. Coordinator GET /admin/control/state exposes sharding_plan!
        let (c_code, c_body) =
            http_client::get_json(&format!("{gw_base}/admin/control/state"), &[], 5.0)
                .await
                .unwrap();
        assert_eq!(c_code, 200);
        let plan = &c_body["sharding_plan"];
        assert_eq!(plan["coordinator_uuid"], json!(coord_uuid));
        assert_eq!(plan["pooled_vram_gib"], json!(28.0));
        assert_eq!(plan["shard_nodes"], json!(["local", "worker-a"]));
        assert_eq!(plan["per_node_vram_gib"]["local"], json!(22.0));
        assert_eq!(plan["per_node_vram_gib"]["worker-a"], json!(6.0));
        assert_eq!(plan["link_badge"], json!("2.5GbE"));

        // 2. Proxied worker GET /admin/nodes/worker-a/control/state exposes sharding security!
        let (w_code, w_body) = http_client::get_json(
            &format!("{gw_base}/admin/nodes/worker-a/control/state"),
            &[],
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(w_code, 200);
        let sh = &w_body["sharding"];
        assert_eq!(sh["allowed_coordinators"], json!([coord_uuid]));
        assert_eq!(sh["allow_experimental_distributed"], json!(true));
        assert_eq!(sh["rpc_server_available"], json!(true));
        assert_eq!(sh["rpc_cache_bytes"], json!(4096));
        assert_eq!(sh["protected_processes"], json!(["base-bot"]));

        // 3. POST /admin/control/nodes action="authorize_sharding" dry_run=true!
        let (n_code, n_body) = http_client::post_json(
            &format!("{gw_base}/admin/control/nodes"),
            &[],
            &json!({
                "action": "authorize_sharding",
                "name": "worker-a",
                "dry_run": true
            }),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(n_code, 200, "authorize_sharding dry_run failed: {n_body}");
        assert_eq!(n_body["dry_run"], json!(true));
        assert_eq!(n_body["coordinator_uuid"], json!(coord_uuid));
        assert_eq!(n_body["ssh_target"], json!("ops@198.51.100.20"));

        // 4. On Unix, test real mock-SSH apply (`dry_run: false`) creating backup + allowed_coordinators!
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let remote_home = dir.join("remote-home");
            let remote_state = remote_home.join(".local/state/locaility");
            std::fs::create_dir_all(&remote_state).unwrap();
            std::fs::write(
                remote_state.join("config.json"),
                r#"{"schema_version":1,"slots":[{"name":"w-gpu","memory_gib":6.0}]}"#,
            )
            .unwrap();
            let mock_ssh = dir.join("mock-ssh");
            let script = format!(
                "#!/bin/sh\nset -eu\nlast=''\nfor a in \"$@\"; do last=\"$a\"; done\nexport HOME='{}'\neval \"$last\"\n",
                remote_home.display()
            );
            std::fs::write(&mock_ssh, script).unwrap();
            std::fs::set_permissions(&mock_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ssh_env = EnvGuard::set("LOCAILITY_SSH_BIN", mock_ssh.to_str().unwrap());

            let (ap_code, ap_body) = http_client::post_json(
                &format!("{gw_base}/admin/control/nodes"),
                &[],
                &json!({
                    "action": "authorize_sharding",
                    "name": "worker-a",
                    "dry_run": false
                }),
                5.0,
            )
            .await
            .unwrap();
            assert_eq!(ap_code, 200, "authorize_sharding apply failed: {ap_body}");
            assert_eq!(ap_body["already_present"], json!(false));
            assert_eq!(ap_body["allowed_coordinators"], json!([coord_uuid]));
            let saved: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(remote_state.join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(saved["node"]["allowed_coordinators"], json!([coord_uuid]));
            let has_backup = std::fs::read_dir(&remote_state)
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().contains(".locaility-bak-"));
            assert!(has_backup, "expected timestamped backup in remote state dir");
        }

        gw_handle.abort();
        w_handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}
