// crates/locaility-server/src/sharding/m6_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 6 TDD suite: leak-free public `GET /health` `sharded_models`,
//! authenticated `/admin/slots`, `/admin/nodes`, and `/dashboard/ws` layer-range
//! enrichment, and width-bounded `locaility tui` `[SHARDED]` badges.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::e2e_tests::fake_binaries;
use super::orchestrator::unload_sharded_slot;
use super::tests::mk_node_cfg;
use crate::cli_top::Snapshot;
use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::events::EventBus;
use crate::hardware::GIB;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, test_state_with_control_opts, NodeState};
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::tui::render::render_frame;
use crate::tui::{TuiData, TuiState};
use crate::usage::UsageDb;

fn write_fake_gguf_with_block_count(path: &std::path::Path, arch: &str, block_count: u32) {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"GGUF");
    buf.extend_from_slice(&3u32.to_le_bytes()); // version 3
    buf.extend_from_slice(&0u64.to_le_bytes()); // tensor_count = 0
    buf.extend_from_slice(&2u64.to_le_bytes()); // kv_count = 2

    // KV 1: general.architecture = arch (type 8 = STRING)
    let k1 = b"general.architecture";
    buf.extend_from_slice(&(k1.len() as u64).to_le_bytes());
    buf.extend_from_slice(k1);
    buf.extend_from_slice(&8u32.to_le_bytes());
    buf.extend_from_slice(&(arch.len() as u64).to_le_bytes());
    buf.extend_from_slice(arch.as_bytes());

    // KV 2: <arch>.block_count = block_count (type 4 = UINT32)
    let k2 = format!("{arch}.block_count");
    buf.extend_from_slice(&(k2.len() as u64).to_le_bytes());
    buf.extend_from_slice(k2.as_bytes());
    buf.extend_from_slice(&4u32.to_le_bytes());
    buf.extend_from_slice(&block_count.to_le_bytes());

    std::fs::write(path, buf).unwrap();
}

async fn spawn_rpc_worker(state: NodeState) -> (String, tokio::task::JoinHandle<()>) {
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
fn public_health_and_admin_views_expose_sharded_layers_without_leaking_endpoints_or_paths() {
    let _env_lock = lock_env();
    let (fake_rpc, fake_llama) = fake_binaries();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let dir = unique_temp_dir("m6-health-views");
        let dir_a = dir.join("worker-a");
        let dir_b = dir.join("worker-b");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "00000000-0000-4000-8000-000000000601";
        let secret = "m6-cluster-secret-0123456789abcdef";
        let tok_env = "LOCAILITY_M6_TOKEN";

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
                "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":16384}],
                "gpu_count": 1,
                "disk_free_bytes": 120 * GIB,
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
        std::fs::write(dir_b.join("config.json"), &worker_cfg).unwrap();
        std::fs::write(
            dir_coord.join("config.json"),
            r#"{"schema_version":1,"resources":{"preset":"dedicated","reserved_vram":2.0,"reserved_ram":4.0}}"#,
        )
        .unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "8.0");
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
        let _force_heavy = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _net = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "1000:ethernet");
        let _tok = EnvGuard::set(tok_env, secret);

        let state_a = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-a"),
            dir_a,
            false,
            false,
            true,
        );
        let state_b = test_state_with_control_opts(
            Arc::new(EventBus::new()),
            Some(secret),
            Some("worker-b"),
            dir_b,
            false,
            false,
            true,
        );
        let (url_a, h_a) = spawn_rpc_worker(state_a).await;
        let (url_b, h_b) = spawn_rpc_worker(state_b).await;

        let fake_gguf = dir.join("secret-internal-model-64L.gguf");
        write_fake_gguf_with_block_count(&fake_gguf, "llama", 64);

        let base_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };

        let mut models = BTreeMap::new();
        models.insert(
            "giant-64l".to_string(),
            ModelSpec {
                source: Some(fake_gguf.to_string_lossy().to_string()),
                memory_gib: 24.0,
                execution_mode: ExecutionMode::Gpu,
                ..ModelSpec::default()
            },
        );
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "worker-a".to_string(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );
        nodes.insert(
            "worker-b".to_string(),
            mk_node_cfg(&url_b, tok_env, Some("worker-b")),
        );

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: base_port,
            server_bin: Some(fake_llama.to_string_lossy().to_string()),
            slots: vec![SlotConfig {
                name: "cluster-sharded".to_string(),
                memory_gib: 36.0,
                shard_nodes: vec![
                    "local".to_string(),
                    "worker-a".to_string(),
                    "worker-b".to_string(),
                ],
                ..SlotConfig::default()
            }],
            models,
            nodes,
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());

        let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
        let controller = Controller::Native {
            cfg: Arc::clone(&cfg_arc),
            state_dir: dir_coord.clone(),
        };
        let sched = Scheduler::new(Arc::clone(&cfg_arc), controller.clone());
        let usage = Arc::new(UsageDb::new(&dir_coord).unwrap());
        let holds =
            TaskHolds::new(&dir_coord.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
        let app_state = AppState::new(cfg_arc, sched, controller, usage, holds, None);

        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_port = gw_listener.local_addr().unwrap().port();
        let gw_app = crate::router(app_state.clone());
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        // Warm the sharded slot via /v1/chat/completions.
        let (chat_code, _) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-64l", "messages": [{"role": "user", "content": "hi"}]}),
            20.0,
        )
        .await
        .unwrap();
        assert_eq!(chat_code, 200);

        // 1. Unauthenticated GET /health exposes leak-free sharded_models!
        let (h_code, h_body) = http_client::get_json(&format!("{gw_base}/health"), &[], 5.0)
            .await
            .unwrap();
        assert_eq!(h_code, 200);
        let raw_health = serde_json::to_string(&h_body).unwrap();
        for forbidden in [
            "127.0.0.1",
            "http://",
            "https://",
            ".gguf",
            "secret-internal-model",
            "rpc_arg",
            "session_id",
        ] {
            assert!(
                !raw_health.contains(forbidden),
                "GET /health leaked '{forbidden}' in payload: {raw_health}"
            );
        }
        let sharded_arr = h_body["sharded_models"]
            .as_array()
            .expect("GET /health sharded_models array");
        assert_eq!(sharded_arr.len(), 1);
        let sm = &sharded_arr[0];
        assert_eq!(sm["model"], json!("giant-64l"));
        assert_eq!(sm["slot"], json!("cluster-sharded"));
        assert_eq!(sm["state"], json!("ready"));
        assert_eq!(sm["runtime"], json!("llamacpp"));
        assert_eq!(sm["experimental"], json!(false));
        assert_eq!(sm["total_layers"], json!(64));
        let shards = sm["shards"].as_array().expect("shards array");
        assert_eq!(shards.len(), 3);
        assert_eq!(shards[0]["node"], json!("local"));
        assert_eq!(shards[0]["layer_start"], json!(0));
        assert_eq!(shards[2]["node"], json!("worker-b"));
        assert_eq!(shards[2]["layer_end"], json!(63));
        assert_eq!(shards[2]["state"], json!("healthy"));

        // 2. Authenticated GET /admin/slots includes link_speed_mbps, link_badge, link_warning, and per-slice state!
        let (_, slots_body) = http_client::get_json(&format!("{gw_base}/admin/slots"), &[], 5.0)
            .await
            .unwrap();
        let slot_json = &slots_body["slots"][0];
        assert_eq!(slot_json["execution_mode"], json!("sharded"));
        assert_eq!(slot_json["shard_plan"]["link_badge"], json!("1GbE"));
        assert_eq!(slot_json["shard_plan"]["link_speed_mbps"], json!(1000));
        assert!(slot_json["shard_plan"]["link_warning"]
            .as_str()
            .is_some_and(|w| w.contains("1GbE")));

        // 3. Authenticated GET /admin/nodes attaches active_shards to host and participating workers!
        let (_, nodes_body) = http_client::get_json(&format!("{gw_base}/admin/nodes"), &[], 5.0)
            .await
            .unwrap();
        assert_eq!(nodes_body["host"]["active_shards"][0]["model"], json!("giant-64l"));
        let wa_entry = nodes_body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == json!("worker-a"))
            .expect("worker-a entry");
        assert_eq!(wa_entry["active_shards"][0]["model"], json!("giant-64l"));

        // 4. /dashboard/ws snapshot carries health.sharded_models too!
        let ws_txt = crate::dashboard_ws::snapshot(&app_state, json!({"enabled": false})).await;
        let ws_val: Value = serde_json::from_str(&ws_txt).unwrap();
        assert_eq!(ws_val["health"]["sharded_models"].as_array().unwrap().len(), 1);

        unload_sharded_slot(&cfg, &dir_coord, "cluster-sharded").await;
        gw_handle.abort();
        h_a.abort();
        h_b.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn tui_slots_tab_renders_width_bounded_sharded_and_experimental_badges() {
    let state = TuiState::default();
    let data = TuiData {
        top: Snapshot {
            health: Some(json!({ "status": "ok", "version": "0.40.0", "queued": 0 })),
            slots: Some(json!({
                "slots": [
                    {
                        "name": "cluster-sharded",
                        "uuid": "12345678-1234-4000-8000-1234567890ab",
                        "model": "giant-64l",
                        "state": "ready",
                        "execution_mode": "sharded",
                        "sharded": true,
                        "in_flight": 1,
                        "idle_for_s": 0,
                        "shard_plan": {
                            "runtime": "llamacpp",
                            "experimental": false,
                            "total_layers": 64,
                            "slices": [
                                { "node": "local", "layer_start": 0, "layer_end": 47, "share_pct": 75.0 },
                                { "node": "worker-a", "layer_start": 48, "layer_end": 63, "share_pct": 25.0 }
                            ]
                        }
                    },
                    {
                        "name": "sglang-exp",
                        "uuid": "87654321-1234-4000-8000-1234567890ab",
                        "model": "deepseek-exp",
                        "state": "ready",
                        "execution_mode": "sharded",
                        "sharded": true,
                        "in_flight": 0,
                        "idle_for_s": 12,
                        "shard_plan": {
                            "runtime": "sglang",
                            "experimental": true,
                            "slices": [
                                { "node": "local", "share_pct": 50.0 },
                                { "node": "worker-a", "share_pct": 50.0 }
                            ]
                        }
                    }
                ]
            })),
            queue: Some(json!({ "models": {} })),
            usage: None,
        },
        default_model: "auto".into(),
        top_model_challenger: None,
        configured_models: Vec::new(),
        model_facets: Default::default(),
        facet_leaders: Vec::new(),
        default_harness: "auto".into(),
        auto_pool: Vec::new(),
        recommended_harness: None,
        harnesses: Vec::new(),
        secret_names: Vec::new(),
    };

    let wide = render_frame(&state, &data, 100);
    assert!(
        wide.contains("[SHARDED]"),
        "missing [SHARDED] in TUI:\n{wide}"
    );
    assert!(
        wide.contains("[SHARDED:EXP]"),
        "missing [SHARDED:EXP] in TUI:\n{wide}"
    );
    assert!(
        wide.contains("local L0-47") && wide.contains("worker-a L48-63"),
        "missing shard layer breakdown in TUI:\n{wide}"
    );
    for line in wide.lines() {
        assert!(line.chars().count() <= 100);
    }

    let narrow = render_frame(&state, &data, 52);
    for line in narrow.lines() {
        assert!(
            line.chars().count() <= 52,
            "narrow TUI line overflowed 52 cols: '{line}'"
        );
    }
}

#[test]
fn single_node_drift_and_slot_rollup_do_not_double_count_pooled_sharded_slots() {
    use crate::hardware::HardwareInfo;
    use crate::hardware_caps::{capability_from_info, evaluate_node_drift};
    use crate::node_view::slot_rollup;

    let info: HardwareInfo = serde_json::from_value(json!({
        "os": "linux",
        "arch": "x86_64",
        "cpu": "Test",
        "cpu_count": 16,
        "ram_total_bytes": 64 * GIB,
        "ram_available_bytes": 48 * GIB,
        "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":16384}],
        "gpu_count": 1,
        "disk_free_bytes": 120 * GIB,
        "profile": "llamacpp-single"
    }))
    .unwrap();
    let cap = capability_from_info(info);
    let reserves = Config::default().reserves();
    let local_gpu = SlotConfig {
        name: "local-gpu".into(),
        memory_gib: 13.6,
        ..SlotConfig::default()
    };
    let sharded = SlotConfig {
        name: "cluster-sharded".into(),
        memory_gib: 27.2,
        shard_nodes: vec!["local".into(), "worker-a".into()],
        ..SlotConfig::default()
    };
    let warnings = evaluate_node_drift("local", None, &[&local_gpu, &sharded], &cap, &reserves);
    assert!(
        warnings.is_empty(),
        "pooled sharded slot must not trigger single-node GPU downgrade warning: {warnings:?}"
    );

    let coexisting_slots = vec![
        json!({ "name": "local-gpu", "node": "local", "memory_gib": 13.6, "max_concurrency": 2, "in_flight": 0, "sharded": false }),
        json!({ "name": "cluster-sharded", "node": "local", "memory_gib": 27.2, "max_concurrency": 1, "in_flight": 1, "sharded": true, "shard_nodes": ["local", "worker-a"] }),
    ];
    let (names, mem, conc, inflight, _) = slot_rollup(&coexisting_slots, "local");
    assert_eq!(names, vec!["local-gpu", "cluster-sharded"]);
    assert_eq!(mem, 13.6);
    assert_eq!(conc, 2);
    assert_eq!(inflight, 1);
}

#[test]
fn doctor_and_rpc_discovery_accept_ggml_rpc_server_and_llama_rpc_server() {
    let _env_lock = lock_env();
    let dir = unique_temp_dir("m6-ggml-rpc-bin");
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bin_name = if cfg!(windows) {
        "ggml-rpc-server.exe"
    } else {
        "ggml-rpc-server"
    };
    let fake_bin = bin_dir.join(bin_name);
    std::fs::write(&fake_bin, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        dir.join("config.json"),
        r#"{"schema_version":1,"node":{"allowed_coordinators":["00000000-0000-4000-8000-000000000601"]}}"#,
    )
    .unwrap();
    let filtered_path = std::env::join_paths(std::iter::once(bin_dir.clone()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).filter(|d| {
            !d.join(bin_name).exists()
                && !d
                    .join(if cfg!(windows) {
                        "llama-rpc-server.exe"
                    } else {
                        "llama-rpc-server"
                    })
                    .exists()
        }),
    ))
    .unwrap();
    let _path = EnvGuard::set("PATH", filtered_path.to_str().unwrap());
    let _home = EnvGuard::set("HOME", dir.to_str().unwrap());
    let _net = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "10000:ethernet");
    let check = crate::planner_sharded::doctor_sharding_check(&dir, &Config::default()).unwrap();
    assert_eq!(
        check.status, "ok",
        "doctor must accept ggml-rpc-server on PATH: {:?}",
        check
    );
    assert_eq!(
        crate::node_rpc::find_rpc_server_on_host(&[], None),
        Some(fake_bin)
    );

    // Also verify ~/.local/bin/llama-rpc-server fallback when systemd --user PATH omits ~/.local/bin.
    std::fs::remove_dir_all(&bin_dir).unwrap();
    let user_local = dir.join(".local").join("bin");
    std::fs::create_dir_all(&user_local).unwrap();
    let alt_name = if cfg!(windows) {
        "llama-rpc-server.exe"
    } else {
        "llama-rpc-server"
    };
    let alt_bin = user_local.join(alt_name);
    std::fs::write(&alt_bin, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&alt_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        crate::node_rpc::find_rpc_server_on_host(&[], None),
        Some(alt_bin)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
