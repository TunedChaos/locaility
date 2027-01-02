// crates/locaility-server/src/sharding/m3_pool_failover_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 3 TDD suite (Part 3): virtual pool single-retry failover from a
//! dropped sharded member to a single-node member and lazy recovery on return.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::json;
use tokio::net::TcpListener;

use super::e2e_tests::{fake_binaries, spawn_worker};
use super::m3_drop_tests::blocking_llama_bin;
use super::tests::mk_node_cfg;
use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::events::EventBus;
use crate::hardware::GIB;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::test_state_with_control_opts;
use crate::pools::{PoolConfig, PoolStrategy};
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

#[test]
fn virtual_pool_fails_over_once_from_dropped_sharded_member_to_single_node_member_and_recovers() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (fake_rpc, _) = fake_binaries();
        let blocking_llama = blocking_llama_bin();
        let dir = unique_temp_dir("m3-pool-failover");
        let dir_a = dir.join("worker-a");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let tok_env = "LOCAILITY_TEST_M3_POOL_TOK";
        let secret = "m3-pool-failover-secret";

        let hw_path = dir.join("hw.json");
        std::fs::write(
            &hw_path,
            serde_json::to_string(&json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "Test CPU",
                "cpu_count": 16,
                "ram_total_bytes": 64 * GIB,
                "ram_available_bytes": 48 * GIB,
                "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":14336,"unified":false}],
                "gpu_count": 1,
                "disk_free_bytes": 60 * GIB,
                "profile": "llamacpp-single"
            }))
            .unwrap(),
        )
        .unwrap();
        let worker_cfg = serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "resources": { "preset": "dedicated", "reserved_vram": 2.0, "reserved_ram": 4.0 },
            "node": { "allowed_coordinators": [coord_uuid] }
        }))
        .unwrap();
        std::fs::write(dir_a.join("config.json"), &worker_cfg).unwrap();
        std::fs::write(
            dir_coord.join("config.json"),
            r#"{"schema_version":1,"resources":{"preset":"dedicated","reserved_vram":2.0,"reserved_ram":4.0}}"#,
        )
        .unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "10.0");
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
        let _hold = EnvGuard::set("LOCAILITY_FAKE_LLAMA_HOLD_RPC", "1");
        let _hb_ms = EnvGuard::set("LOCAILITY_RPC_HEARTBEAT_MS", "80");
        let _dead_ms = EnvGuard::set("LOCAILITY_RPC_DEAD_PEER_MS", "240");
        let _force_heavy = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _tok = EnvGuard::set(tok_env, secret);

        let fb_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fb_port = fb_listener.local_addr().unwrap().port();
        let fb_handle = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/v1/chat/completions",
                axum::routing::post(|| async {
                    axum::Json(json!({
                        "id": "chatcmpl-fb",
                        "object": "chat.completion",
                        "created": 1,
                        "model": "local-8b",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "POOL_FALLBACK_LOCAL_8B"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 3, "completion_tokens": 3, "total_tokens": 6}
                    }))
                }),
            );
            let _ = axum::serve(fb_listener, app).await;
        });

        let state_a = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_a.clone(),
            false,
            false,
            true,
        );
        let (url_a, h_a) = spawn_worker(state_a.clone()).await;

        let fake_gguf = dir.join("giant-22b.gguf");
        std::fs::write(&fake_gguf, b"FAKE").unwrap();

        let mut models = BTreeMap::new();
        models.insert(
            "giant-22b".to_string(),
            ModelSpec {
                source: Some(fake_gguf.to_string_lossy().to_string()),
                memory_gib: 20.0,
                execution_mode: ExecutionMode::Gpu,
                ..ModelSpec::default()
            },
        );
        models.insert(
            "local-8b".to_string(),
            ModelSpec {
                url: Some(format!("http://127.0.0.1:{fb_port}")),
                memory_gib: 8.0,
                ..ModelSpec::default()
            },
        );
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "worker-a".into(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );
        let mut pools = BTreeMap::new();
        pools.insert(
            "pool:code".into(),
            PoolConfig {
                models: vec!["giant-22b".into(), "local-8b".into()],
                strategy: PoolStrategy::QualityFirst,
                overflow_wait_ms: 60_000,
                advertise_in_models: true,
            },
        );

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: 39200,
            server_bin: Some(blocking_llama.to_string_lossy().to_string()),
            slots: vec![
                SlotConfig {
                    name: "local-gpu".into(),
                    memory_gib: 12.0,
                    ..SlotConfig::default()
                },
                SlotConfig {
                    name: "cluster-sharded".into(),
                    memory_gib: 24.0,
                    shard_nodes: vec!["local".into(), "worker-a".into()],
                    ..SlotConfig::default()
                },
            ],
            models,
            nodes,
            pools,
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());

        let cfg_arc = Arc::new(RwLock::new(cfg));
        let controller = Controller::Native {
            cfg: Arc::clone(&cfg_arc),
            state_dir: dir_coord.clone(),
        };
        let sched = Scheduler::new(Arc::clone(&cfg_arc), controller.clone());
        let usage = Arc::new(UsageDb::new(&dir_coord).unwrap());
        let holds =
            TaskHolds::new(&dir_coord.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
        let app_state = AppState::new(cfg_arc, sched.clone(), controller, usage, holds, None);

        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_port = gw_listener.local_addr().unwrap().port();
        let gw_app = crate::router(app_state.clone());
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        let (st_w, _) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-22b", "messages": [{"role": "user", "content": "warm"}]}),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_w, 200);

        let state_a_drop = state_a.clone();
        let drop_trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            h_a.abort();
            state_a_drop.rpc.stop_all().await;
        });
        let (st_fb, fb_val, fb_hdrs) = http_client::http_json_bytes_with_headers(
            "POST",
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            serde_json::to_vec(&json!({
                "model": "pool:code",
                "messages": [{"role": "user", "content": "TRIGGER_DROP_HOLD"}]
            }))
            .unwrap(),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(
            st_fb, 200,
            "pool failover should succeed on local-8b: {fb_val}"
        );
        assert_eq!(
            fb_val["choices"][0]["message"]["content"],
            json!("POOL_FALLBACK_LOCAL_8B")
        );
        assert!(
            fb_hdrs
                .get("x-locaility-failover")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("cluster-sharded->local-gpu")),
            "expected X-LOCAILITY-Failover header: {fb_hdrs:?}"
        );
        let _ = drop_trigger.await;
        let mut stopped = false;
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if !state_a.rpc.has_active_session().await {
                stopped = true;
                break;
            }
        }
        assert!(
            stopped,
            "surviving worker-a rpc-server must be stopped before restart"
        );

        let state_a2 = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_a,
            false,
            false,
            true,
        );
        let (url_a2, h_a2) = spawn_worker(state_a2).await;
        app_state
            .config
            .write()
            .unwrap()
            .nodes
            .get_mut("worker-a")
            .unwrap()
            .url = url_a2;
        app_state.node_health.record_probe_ok("worker-a");
        sched.mark_node_up("worker-a");

        let (st_rec, rec_val) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-22b", "messages": [{"role": "user", "content": "recover"}]}),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_rec, 200, "lazy reload after recovery failed: {rec_val}");

        gw_handle.abort();
        fb_handle.abort();
        h_a2.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}
