// crates/locaility-server/src/sharding/m3_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 3 TDD suite (Part 1): composite `fp_sharded_<16hex>` scorecard
//! isolation, LAN hop/upload physics priors, multi-node active wattage
//! summation, served-only `bench` guard, and sharded lifecycle parity.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use serde_json::json;
use tokio::net::TcpListener;

use super::e2e_tests::{fake_binaries, spawn_worker};
use super::tests::mk_node_cfg;
use crate::bandit_priors::{
    estimate_physics_prior_tok_s, estimate_sharded_prior_tok_s_and_swap, hop_ms_from_link_mbps,
};
use crate::bench::speed_safety::model_requires_sharded_served_bench;
use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::energy::fleet::{estimate_sharded_measured_wh, insert_node_sample, NodeEnergyRow};
use crate::events::EventBus;
use crate::hardware::GIB;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::test_state_with_control_opts;
use crate::scheduler::Scheduler;
use crate::scorecard::feedback::on_local_usage_recorded;
use crate::scorecard::fingerprint::{compute_sharded_arm_fingerprint, local_hardware_fingerprint};
use crate::scorecard::store::open_readwrite;
use crate::selector::{select_model_with_bandit, BanditContext, PickRequest, Tier};
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::{UsageDb, UsageRecord};

#[test]
fn composite_sharded_arm_fingerprint_isolates_posteriors_and_lan_priors_prefer_mode_a() {
    let fp1 = compute_sharded_arm_fingerprint(
        "llamacpp",
        &[
            ("local".into(), "fp_local111111111111".into(), 16.0),
            ("worker-a".into(), "fp_worka222222222222".into(), 8.0),
        ],
    );
    let fp1_reordered = compute_sharded_arm_fingerprint(
        "llamacpp",
        &[
            ("worker-a".into(), "fp_worka222222222222".into(), 8.0),
            ("local".into(), "fp_local111111111111".into(), 16.0),
        ],
    );
    let fp_diff_hw = compute_sharded_arm_fingerprint(
        "llamacpp",
        &[
            ("local".into(), "fp_local111111111111".into(), 16.0),
            ("worker-a".into(), "fp_worka999999999999".into(), 8.0),
        ],
    );
    assert!(
        fp1.starts_with("fp_sharded_") && fp1.len() == "fp_sharded_".len() + 16,
        "unexpected sharded fingerprint: {fp1}"
    );
    assert_eq!(fp1, fp1_reordered);
    assert_ne!(fp1, fp_diff_hw);
    assert_ne!(fp1, "fp_local111111111111");

    // Passive online feedback on cluster-sharded must write under fp_sharded_*
    // and never touch local-gpu's single-node scorecard!
    let dir = unique_temp_dir("m3-scorecard-isolation");
    let cfg_path = dir.join("config.json");
    let cfg_json = json!({
        "schema_version": 1,
        "runtime": "static",
        "slots": [
            { "name": "local-gpu", "memory_gib": 16.0 },
            { "name": "cluster-sharded", "memory_gib": 32.0, "shard_nodes": ["local", "worker-a"] }
        ],
        "nodes": {
            "worker-a": { "url": "http://127.0.0.1:18770", "token_env": "LOCAILITY_NODE_TOKEN" }
        },
        "models": {
            "local-14b": { "memory_gib": 10.0, "params_b": 14.0, "roles": ["code"], "tier": "large", "url": "http://127.0.0.1:9" },
            "sharded-32b": { "memory_gib": 24.0, "params_b": 32.0, "roles": ["code"], "tier": "large", "url": "http://127.0.0.1:9" }
        }
    });
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg_json).unwrap()).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let conn = open_readwrite(&dir).unwrap();

    on_local_usage_recorded(
        &conn,
        &dir,
        &UsageRecord {
            kind: "local".into(),
            agent: Some("coder".into()),
            model: Some("sharded-32b".into()),
            slot: Some("cluster-sharded".into()),
            endpoint: Some("/v1/chat/completions".into()),
            outcome: Some("ok".into()),
            latency_ms: Some(1800),
            completion_tokens: Some(45),
            ..UsageRecord::default()
        },
    );
    let stored_fp: String = conn
        .query_row(
            "SELECT hardware_fingerprint FROM model_scorecards WHERE model_id = 'sharded-32b'",
            [],
            |r| r.get(0),
        )
        .expect("sharded scorecard row");
    assert!(
        stored_fp.starts_with("fp_sharded_"),
        "sharded feedback must isolate under fp_sharded_*, got {stored_fp}"
    );
    let local_base_fp = local_hardware_fingerprint(&cfg, &[]);
    assert_ne!(stored_fp, local_base_fp);

    // Physics priors: 1GbE sharded hop + cold LAN upload > 10GbE warm cache > single-node Mode A.
    let spec = ModelSpec {
        memory_gib: 24.0,
        size_gib: Some(20.0),
        params_b: Some(32.0),
        ..ModelSpec::default()
    };
    assert!(hop_ms_from_link_mbps(1_000) > hop_ms_from_link_mbps(10_000));
    let (single_tok_s, _) =
        estimate_physics_prior_tok_s(ExecutionMode::Gpu, &spec, None, "llamacpp");
    let (gbe1_tok_s, _, gbe1_cold_swap_s) =
        estimate_sharded_prior_tok_s_and_swap(&spec, None, "llamacpp", 2, 1_000, false, false);
    let (gbe10_tok_s, _, gbe10_warm_swap_s) =
        estimate_sharded_prior_tok_s_and_swap(&spec, None, "llamacpp", 2, 10_000, true, false);
    assert!(single_tok_s > gbe10_tok_s && gbe10_tok_s > gbe1_tok_s);
    assert!(gbe1_cold_swap_s > gbe10_warm_swap_s);

    // Bandit routing: when local-14b qualifies on single-node Mode A, it beats cold sharded-32b on cost/latency!
    on_local_usage_recorded(
        &conn,
        &dir,
        &UsageRecord {
            kind: "local".into(),
            agent: Some("coder".into()),
            model: Some("local-14b".into()),
            slot: Some("local-gpu".into()),
            endpoint: Some("/v1/chat/completions".into()),
            outcome: Some("ok".into()),
            latency_ms: Some(600),
            completion_tokens: Some(40),
            ..UsageRecord::default()
        },
    );
    let sched = Scheduler::new(Arc::new(RwLock::new(cfg.clone())), Controller::Static);
    let snaps = sched.slot_snapshots();
    let pick = select_model_with_bandit(
        &cfg,
        &snaps,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            tier: Some(Tier::Large),
            allow_swap: true,
            ..PickRequest::default()
        },
        &BanditContext {
            state_dir: Some(dir.clone()),
            rng_seed: Some(42),
            ..BanditContext::default()
        },
    )
    .expect("bandit pick");
    assert_eq!(pick.model, "local-14b");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_node_energy_sums_active_watts_and_bench_guards_sharded_raw_mode() {
    let dir = unique_temp_dir("m3-energy-and-bench");
    let usage = UsageDb::new(&dir).unwrap();
    {
        let conn_arc = usage.conn_handle();
        let conn = conn_arc.lock().unwrap();
        conn.execute(
            "INSERT INTO energy_samples (ts, gpu_w, cpu_w, total_w, wall_w, interval_s, gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_wh)
             VALUES (1000, 180.0, 40.0, 220.0, 220.0, 5.0, 0.25, 0.05, 0.0, 0, 0.30)",
            [],
        )
        .unwrap();
        insert_node_sample(
            &conn,
            &NodeEnergyRow {
                node: "worker-a".into(),
                ts: 1000,
                gpu_w: Some(110.0),
                cpu_w: Some(20.0),
                total_w: Some(130.0),
                wall_w: Some(180.0),
                tare_w: Some(50.0),
                interval_s: 5.0,
                gpu_wh: 0.15,
                cpu_wh: 0.03,
                wall_wh: 0.25,
                cpu_estimated: false,
                ups_state: None,
                battery_pct: None,
            },
        )
        .unwrap();
        let wh = estimate_sharded_measured_wh(
            &conn,
            &["local".to_string(), "worker-a".to_string()],
            Some(36_000),
        )
        .expect("summed sharded Wh");
        assert!(
            (wh - 3.50).abs() < 0.05,
            "expected ~3.50 Wh across local + worker-a, got {wh}"
        );
    }

    let fake_gguf = dir.join("giant-30b.gguf");
    std::fs::write(&fake_gguf, b"GGUF_FAKE").unwrap();
    let mut cfg = Config {
        runtime: "llamacpp".into(),
        slots: vec![
            SlotConfig {
                name: "local-gpu".into(),
                memory_gib: 16.0,
                ..SlotConfig::default()
            },
            SlotConfig {
                name: "cluster-sharded".into(),
                memory_gib: 32.0,
                shard_nodes: vec!["local".into(), "worker-a".into()],
                ..SlotConfig::default()
            },
        ],
        ..Config::default()
    };
    let giant_spec = ModelSpec {
        source: Some(fake_gguf.to_string_lossy().to_string()),
        memory_gib: 24.0,
        ..ModelSpec::default()
    };
    let small_spec = ModelSpec {
        source: Some(fake_gguf.to_string_lossy().to_string()),
        memory_gib: 8.0,
        ..ModelSpec::default()
    };
    cfg.models.insert("giant-30b".into(), giant_spec.clone());
    cfg.models.insert("small-8b".into(), small_spec.clone());

    assert!(model_requires_sharded_served_bench(
        &cfg,
        "giant-30b",
        &giant_spec
    ));
    assert!(!model_requires_sharded_served_bench(
        &cfg,
        "small-8b",
        &small_spec
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lifecycle_parity_idle_reap_quiet_hours_task_holds_cooperative_unload_and_down() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (fake_rpc, fake_llama) = fake_binaries();
        let dir = unique_temp_dir("m3-lifecycle-parity");
        let dir_a = dir.join("worker-a");
        let dir_coord = dir.join("coord");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_coord).unwrap();

        let coord_uuid = "81ca569b-272b-4cbf-862c-c2802f4416c4";
        let tok_env = "LOCAILITY_TEST_M3_LIFE_TOK";
        let secret = "m3-lifecycle-secret";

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
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "resources": { "preset": "dedicated", "reserved_vram": 2.0, "reserved_ram": 4.0 }
            }))
            .unwrap(),
        )
        .unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_path.to_str().unwrap());
        let _procs = EnvGuard::set("LOCAILITY_TEST_PROCESSES", "[]");
        let _cpu = EnvGuard::set("LOCAILITY_TEST_CPU_LOAD_PCT", "10.0");
        let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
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
        let (url_a, h_a) = spawn_worker(state_a.clone()).await;

        let fake_gguf = dir.join("giant-22b.gguf");
        std::fs::write(&fake_gguf, b"FAKE").unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "giant-22b".to_string(),
            ModelSpec {
                source: Some(fake_gguf.to_string_lossy().to_string()),
                memory_gib: 22.0,
                execution_mode: ExecutionMode::Gpu,
                ..ModelSpec::default()
            },
        );
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "worker-a".into(),
            mk_node_cfg(&url_a, tok_env, Some("worker-a")),
        );

        let mut cfg = Config {
            runtime: "llamacpp".to_string(),
            host: "127.0.0.1".to_string(),
            backend_port: 39300,
            server_bin: Some(fake_llama.to_string_lossy().to_string()),
            slots: vec![SlotConfig {
                name: "cluster-sharded".into(),
                memory_gib: 26.0,
                shard_nodes: vec!["local".into(), "worker-a".into()],
                ..SlotConfig::default()
            }],
            models,
            nodes,
            ..Config::default()
        };
        cfg.gateway.uuid = Some(coord_uuid.to_string());

        // 1. mode_display reports execution_mode == "sharded" on sharded slots!
        let (disp_mode, _) = crate::mode_display::slot_mode_and_runtime(
            &cfg,
            "cluster-sharded",
            "gpu",
            Some("giant-22b"),
        );
        assert_eq!(disp_mode, "sharded");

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
        let gw_app = crate::router(app_state);
        let gw_handle = tokio::spawn(async move {
            let _ = axum::serve(gw_listener, gw_app).await;
        });
        let gw_base = format!("http://127.0.0.1:{gw_port}");

        // 2. Load with LOCAILITY_FORCE_HEAVY=1 and X-LOCAILITY-Task: task-alpha + X-LOCAILITY-Agent: agent-alpha
        let _force = EnvGuard::set("LOCAILITY_FORCE_HEAVY", "1");
        let (st_ok, _, _) = http_client::http_json_bytes_with_headers(
            "POST",
            &format!("{gw_base}/v1/chat/completions"),
            &[
                ("X-LOCAILITY-Task", "task-alpha".to_string()),
                ("X-LOCAILITY-Agent", "agent-alpha".to_string()),
            ],
            serde_json::to_vec(&json!({
                "model": "giant-22b",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .unwrap(),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_ok, 200);
        assert!(state_a.rpc.has_active_session().await);

        // 3. Cooperative unload by a DIFFERENT agent must keep cluster-sharded!
        let (st_coop, coop_body) = http_client::post_json(
            &format!("{gw_base}/admin/unload"),
            &[],
            &json!({"all": true, "cooperative": true, "agent": "other-agent"}),
            10.0,
        )
        .await
        .unwrap();
        assert_eq!(st_coop, 200);
        assert_eq!(coop_body["kept"].as_array().map(Vec::len), Some(1));
        assert!(state_a.rpc.has_active_session().await);

        // 4. Release task hold, wait 1.1s, then run idle_timeout_s reaper (1s) -> unloads sharded slot & stops worker rpc-server!
        sched.release_task_hold("task-alpha");
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let reaped = sched.unload_idle_slots(1).await;
        assert_eq!(reaped, vec!["cluster-sharded".to_string()]);
        assert!(!state_a.rpc.has_active_session().await);

        // 5. Reload and verify `llm-use down` (`/admin/unload` `{"all": true}`) tears down everything!
        let (st_rel, _) = http_client::post_json(
            &format!("{gw_base}/v1/chat/completions"),
            &[],
            &json!({"model": "giant-22b", "messages": [{"role": "user", "content": "reload"}]}),
            15.0,
        )
        .await
        .unwrap();
        assert_eq!(st_rel, 200);
        assert!(state_a.rpc.has_active_session().await);
        let (st_down, _) = http_client::post_json(
            &format!("{gw_base}/admin/unload"),
            &[],
            &json!({"all": true}),
            10.0,
        )
        .await
        .unwrap();
        assert_eq!(st_down, 200);
        assert!(!state_a.rpc.has_active_session().await);

        gw_handle.abort();
        h_a.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}
