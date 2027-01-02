// crates/locaility-server/src/sharding/m5_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 5 TDD suite: fail-closed `--allow-experimental-distributed`,
//! all-node weight presence preflight + RAII rollback, experimental `SGLang`
//! rank `0..N-1` orchestration + synchronized rank-drop teardown, and
//! experimental `vLLM` + Ray head/worker lifecycle with fake binaries.

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::health::probe_active_worker_rpc_sessions;
use super::m5_fixtures::{fake_m5_binaries, spawn_m5_worker, write_hw_fixture};
use super::orchestrator::{load_sharded_slot, unload_sharded_slot};
use super::tests::mk_node_cfg;
use crate::cli_completions::render_completions;
use crate::config::{Config, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::parse_args;
use crate::node_transport::coordinator_headers;
use crate::rpc_tunnel::protocol::HEADER_COORDINATOR_ID;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

#[test]
fn cli_contract_parses_allow_experimental_distributed_and_fails_closed_by_default() {
    let _env_lock = lock_env();
    let def_args = parse_args(Vec::<String>::new().into_iter()).expect("default node args");
    assert!(!def_args.allow_experimental_distributed);
    let exp_args = parse_args(vec!["--allow-experimental-distributed".to_string()].into_iter())
        .expect("parse --allow-experimental-distributed");
    assert!(exp_args.allow_experimental_distributed);

    for sh in ["bash", "zsh", "powershell"] {
        let script = render_completions(sh).unwrap();
        assert!(
            script.contains("--allow-experimental-distributed"),
            "{sh} completion missing --allow-experimental-distributed"
        );
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("m5-fail-closed");
        let weights = dir.join("weights-dir");
        std::fs::create_dir_all(&weights).unwrap();
        let token = "m5-secret-token-0123456789abcdef";
        let coord_uuid = "coord-m5-0000-0000-000000000001";
        let _tok = EnvGuard::set("LOCAILITY_NODE_TOKEN", token);
        let (addr, _st, srv) = spawn_m5_worker(
            dir.join("worker-closed"),
            token,
            "worker-a",
            coord_uuid,
            false,
            Some(&weights),
        )
        .await;

        let url = format!("http://{addr}/distributed/start");
        let body = serde_json::to_vec(&json!({
            "session_id": "sess_exp_closed_0001",
            "coordinator_id": coord_uuid,
            "runtime": "sglang",
            "model": "exp-model",
            "source": weights.to_string_lossy(),
            "nnodes": 2,
            "node_rank": 1,
            "dist_init_addr": "127.0.0.1:29500"
        }))
        .unwrap();
        let mut hdrs = coordinator_headers("LOCAILITY_NODE_TOKEN", None, "POST", &url, &body);
        hdrs.push((HEADER_COORDINATOR_ID.to_string(), coord_uuid.to_string()));
        let (status, resp) = http_client::http_json_ca("POST", &url, &hdrs, body, 5.0, None)
            .await
            .unwrap();
        assert_eq!(status, 403);
        assert_eq!(
            resp.pointer("/error/code").and_then(Value::as_str),
            Some("experimental_distributed_disabled")
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn preflight_rejects_missing_worker_weights_with_lan_stage_hint_and_rolls_back_started_ranks() {
    let _env_lock = lock_env();
    let (fake_sglang, _, _) = fake_m5_binaries();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("m5-missing-weights");
        let hw_path = write_hw_fixture(&dir);
        let wa_weights = dir.join("wa-weights");
        std::fs::create_dir_all(&wa_weights).unwrap();

        let token = "m5-weights-token-0123456789abcdef";
        let _tok = EnvGuard::set("LOCAILITY_NODE_TOKEN", token);
        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _proc = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _load = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "4.0");
        let _force = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _sgl_bin = EnvGuard::set("LOCAILITY_SGLANG_BIN", fake_sglang.to_str().unwrap());

        let mut cfg = Config {
            runtime: "sglang".to_string(),
            ..Config::default()
        };
        let coord_uuid = cfg.host_uuid();

        let (addr_a, _st_a, srv_a) = spawn_m5_worker(
            dir.join("worker-a"),
            token,
            "worker-a",
            &coord_uuid,
            true,
            Some(&wa_weights),
        )
        .await;
        let (addr_b, _st_b, srv_b) = spawn_m5_worker(
            dir.join("worker-b"),
            token,
            "worker-b",
            &coord_uuid,
            true,
            None,
        )
        .await;

        cfg.nodes.insert(
            "worker-a".into(),
            mk_node_cfg(
                &format!("http://{addr_a}"),
                "LOCAILITY_NODE_TOKEN",
                Some("worker-a"),
            ),
        );
        cfg.nodes.insert(
            "worker-b".into(),
            mk_node_cfg(
                &format!("http://{addr_b}"),
                "LOCAILITY_NODE_TOKEN",
                Some("worker-b"),
            ),
        );
        let slot = SlotConfig {
            name: "sglang-sharded".into(),
            runtime: Some("sglang".into()),
            memory_gib: 36.0,
            shard_nodes: vec!["local".into(), "worker-a".into(), "worker-b".into()],
            ..SlotConfig::default()
        };
        cfg.slots = vec![slot.clone()];

        let coord_hf = dir.join("coord-hf");
        std::fs::create_dir_all(
            coord_hf
                .join("models--org--exp-sglang")
                .join("snapshots")
                .join("main"),
        )
        .unwrap();
        let _hf = EnvGuard::set("HF_HUB_CACHE", coord_hf.to_str().unwrap());

        let model = ModelSpec {
            source: Some("org/exp-sglang".into()),
            runtime: Some("sglang".into()),
            memory_gib: 30.0,
            ..ModelSpec::default()
        };
        cfg.models.insert("exp-model".into(), model.clone());

        let coord_dir = dir.join("coord");
        std::fs::create_dir_all(&coord_dir).unwrap();
        let err = load_sharded_slot(
            &cfg,
            &coord_dir,
            None,
            "exp-model",
            &model,
            "sglang-sharded",
            &slot,
        )
        .await
        .expect_err("worker-b missing weights must fail preflight");
        let msg = err.to_string();
        assert!(
            msg.contains("worker-b") && msg.contains("stage"),
            "expected actionable LAN stage hint for worker-b, got: {msg}"
        );

        let status_url_a = format!("http://{addr_a}/distributed/status");
        let mut shdrs =
            coordinator_headers("LOCAILITY_NODE_TOKEN", None, "GET", &status_url_a, &[]);
        shdrs.push((HEADER_COORDINATOR_ID.to_string(), coord_uuid));
        let (st_code, st_body) =
            http_client::http_json_ca("GET", &status_url_a, &shdrs, Vec::new(), 3.0, None)
                .await
                .unwrap();
        assert_eq!(st_code, 200);
        assert_eq!(st_body["active"], json!(false));

        srv_a.abort();
        srv_b.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn experimental_sglang_multinode_serves_chat_and_synchronizes_teardown_on_rank_drop() {
    let _env_lock = lock_env();
    let (fake_sglang, _, _) = fake_m5_binaries();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("m5-sglang-e2e");
        let hw_path = write_hw_fixture(&dir);
        let shared_weights = dir.join("shared-sglang-weights");
        std::fs::create_dir_all(&shared_weights).unwrap();

        let token = "m5-sglang-token-0123456789abcdef";
        let _tok = EnvGuard::set("LOCAILITY_NODE_TOKEN", token);
        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _proc = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _load = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "4.0");
        let _force = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _sgl_bin = EnvGuard::set("LOCAILITY_SGLANG_BIN", fake_sglang.to_str().unwrap());

        let dist_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let base_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };

        let mut cfg = Config {
            runtime: "sglang".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: base_port,
            ..Config::default()
        };
        let coord_uuid = cfg.host_uuid();
        let (addr_a, st_a, srv_a) = spawn_m5_worker(
            dir.join("worker-a"),
            token,
            "worker-a",
            &coord_uuid,
            true,
            Some(&shared_weights),
        )
        .await;

        cfg.nodes.insert(
            "worker-a".into(),
            mk_node_cfg(
                &format!("http://{addr_a}"),
                "LOCAILITY_NODE_TOKEN",
                Some("worker-a"),
            ),
        );
        let slot = SlotConfig {
            name: "sglang-cluster".into(),
            runtime: Some("sglang".into()),
            memory_gib: 28.0,
            shard_nodes: vec!["local".into(), "worker-a".into()],
            distributed: Some(json!({
                "nnodes": 2,
                "node_rank": 0,
                "dist_init_addr": format!("127.0.0.1:{dist_port}")
            })),
            ..SlotConfig::default()
        };
        cfg.slots = vec![slot.clone()];
        cfg.models.insert(
            "exp-model".into(),
            ModelSpec {
                source: Some(shared_weights.to_string_lossy().to_string()),
                runtime: Some("sglang".into()),
                memory_gib: 22.0,
                ..ModelSpec::default()
            },
        );

        let coord_dir = dir.join("coord");
        std::fs::create_dir_all(&coord_dir).unwrap();
        let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
        let controller = Controller::Native {
            cfg: Arc::clone(&cfg_arc),
            state_dir: coord_dir.clone(),
        };
        let scheduler = Scheduler::new(Arc::clone(&cfg_arc), controller.clone());
        let usage = Arc::new(UsageDb::new(&coord_dir).unwrap());
        let holds = TaskHolds::new(&coord_dir.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
        let app_state = AppState::new(cfg_arc, scheduler.clone(), controller, usage, holds, None);
        let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_addr = gw_listener.local_addr().unwrap();
        let gw_app = crate::router(app_state.clone());
        let gw_srv = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });

        let chat_url = format!("http://{gw_addr}/v1/chat/completions");
        let req_val = json!({
            "model": "exp-model",
            "messages": [{"role": "user", "content": "test experimental sglang"}]
        });
        let (code, resp) = http_client::post_json(&chat_url, &[], &req_val, 20.0)
            .await
            .unwrap();
        assert_eq!(code, 200, "SGLang chat failed: {resp}");
        let content = resp["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("");
        assert!(content.contains("sglang-exp-ok:nnodes=2"), "got: {content}");

        let st_url = format!("http://{addr_a}/distributed/status");
        let mut shdrs = coordinator_headers("LOCAILITY_NODE_TOKEN", None, "GET", &st_url, &[]);
        shdrs.push((HEADER_COORDINATOR_ID.to_string(), coord_uuid));
        let (_, dist_st) = http_client::http_json_ca("GET", &st_url, &shdrs, Vec::new(), 3.0, None)
            .await
            .unwrap();
        assert_eq!(dist_st["active"], json!(true));
        assert_eq!(dist_st["experimental"], json!(true));

        st_a.distributed.stop_all().await;
        let t0 = Instant::now();
        app_state
            .node_health
            .mark_node_down_now("worker-a", "rank1 exited");
        probe_active_worker_rpc_sessions(&cfg, &app_state.scheduler, &app_state.node_health).await;
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "expected fast rank-drop teardown, took {elapsed:?}"
        );
        srv_a.abort();

        let (code2, err_resp) = http_client::post_json(&chat_url, &[], &req_val, 5.0)
            .await
            .unwrap();
        assert_eq!(code2, 503);
        assert_eq!(
            err_resp.pointer("/error/code").and_then(Value::as_str),
            Some("shard_node_unavailable")
        );

        unload_sharded_slot(&cfg, &coord_dir, "sglang-cluster").await;
        gw_srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn experimental_vllm_ray_manages_head_and_worker_and_tears_down_cleanly() {
    let _env_lock = lock_env();
    let (_, fake_ray, fake_vllm) = fake_m5_binaries();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("m5-vllm-ray");
        let hw_path = write_hw_fixture(&dir);
        let shared_weights = dir.join("shared-vllm-weights");
        std::fs::create_dir_all(&shared_weights).unwrap();

        let token = "m5-vllm-token-0123456789abcdef";
        let _tok = EnvGuard::set("LOCAILITY_NODE_TOKEN", token);
        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _proc = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _load = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "4.0");
        let _force = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let _ray_bin = EnvGuard::set("LOCAILITY_RAY_BIN", fake_ray.to_str().unwrap());
        let _vllm_bin = EnvGuard::set("LOCAILITY_VLLM_BIN", fake_vllm.to_str().unwrap());

        let base_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut cfg = Config {
            runtime: "vllm".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: base_port,
            server_bin: Some(fake_vllm.to_string_lossy().to_string()),
            ..Config::default()
        };
        let coord_uuid = cfg.host_uuid();
        let (addr_a, _st_a, srv_a) = spawn_m5_worker(
            dir.join("worker-a"),
            token,
            "worker-a",
            &coord_uuid,
            true,
            Some(&shared_weights),
        )
        .await;
        cfg.nodes.insert(
            "worker-a".into(),
            mk_node_cfg(
                &format!("http://{addr_a}"),
                "LOCAILITY_NODE_TOKEN",
                Some("worker-a"),
            ),
        );

        let slot = SlotConfig {
            name: "vllm-ray-cluster".into(),
            runtime: Some("vllm".into()),
            memory_gib: 28.0,
            pipeline_parallel_size: 2,
            distributed_executor_backend: Some("ray".into()),
            shard_nodes: vec!["local".into(), "worker-a".into()],
            ..SlotConfig::default()
        };
        let model = ModelSpec {
            source: Some(shared_weights.to_string_lossy().to_string()),
            runtime: Some("vllm".into()),
            memory_gib: 22.0,
            ..ModelSpec::default()
        };
        cfg.slots = vec![slot.clone()];
        cfg.models.insert("exp-model".into(), model.clone());

        let coord_dir = dir.join("coord");
        std::fs::create_dir_all(&coord_dir).unwrap();
        let (target, plan) = load_sharded_slot(
            &cfg,
            &coord_dir,
            None,
            "exp-model",
            &model,
            "vllm-ray-cluster",
            &slot,
        )
        .await
        .expect("load experimental vllm+ray slot");
        assert!(plan.experimental);
        assert_eq!(plan.runtime, "vllm");

        let chat_url = format!("{}/v1/chat/completions", target.url.trim_end_matches('/'));
        let req_val = json!({
            "model": "exp-model",
            "messages": [{"role": "user", "content": "test vllm ray"}]
        });
        let (code, resp) = http_client::post_json(&chat_url, &[], &req_val, 10.0)
            .await
            .unwrap();
        assert_eq!(code, 200);
        assert!(
            resp["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .contains("vllm-ray-ok:pp=2:workers=1"),
            "unexpected reply: {resp}"
        );

        unload_sharded_slot(&cfg, &coord_dir, "vllm-ray-cluster").await;
        let st_url = format!("http://{addr_a}/distributed/status");
        let mut shdrs = coordinator_headers("LOCAILITY_NODE_TOKEN", None, "GET", &st_url, &[]);
        shdrs.push((HEADER_COORDINATOR_ID.to_string(), coord_uuid));
        let (_, dist_st) = http_client::http_json_ca("GET", &st_url, &shdrs, Vec::new(), 3.0, None)
            .await
            .unwrap();
        assert_eq!(dist_st["active"], json!(false));

        srv_a.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}
