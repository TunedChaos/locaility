// crates/locaility-server/src/scheduler/hardware_caps_sched_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration tests for live capability updates in the scheduler, model
//! selector, and multi-node fail-fast failover (issue #60).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::config::{Config, ModelSpec, NodeConfig, SlotConfig};
use crate::controller::Controller;
use crate::hardware::{GpuInfo, HardwareInfo, GIB};
use crate::hardware_caps::{capability_from_info, NodeCapability};
use crate::scheduler::Scheduler;
use crate::selector::{self, PickRequest};

fn verified_gpu_cap(vram_gib: u64, ram_gib: u64) -> NodeCapability {
    capability_from_info(HardwareInfo {
        os: "linux".into(),
        arch: "x86_64".into(),
        cpu: "test-cpu".into(),
        cpu_count: 8,
        ram_total_bytes: ram_gib * GIB,
        ram_available_bytes: (ram_gib / 2) * GIB,
        gpus: vec![GpuInfo {
            vendor: "nvidia".into(),
            index: 0,
            name: "test-gpu".into(),
            vram_total_mib: vram_gib * 1024,
            vram_free_mib: vram_gib * 1024,
            unified: Some(false),
        }],
        gpu_count: 1,
        disk_free_bytes: 200 * GIB,
        models_dir: None,
        profile: "llamacpp-single".into(),
        reasons: Vec::new(),
        probed_at_ms: 1_730_000_000_000,
        ..Default::default()
    })
}

fn slot_cfg(name: &str, node: Option<&str>, mem_gib: f64) -> SlotConfig {
    SlotConfig {
        name: name.to_string(),
        role: "general".to_string(),
        memory_gib: mem_gib,
        max_concurrency: 1,
        tensor_parallel_size: 1,
        pipeline_parallel_size: 1,
        node: node.map(str::to_string),
        gpus: Vec::new(),
        device: Some("gpu".to_string()),
        keep_warm: false,
        idle_timeout_s: None,
        distributed: None,
        distributed_executor_backend: None,
        ..Default::default()
    }
}

fn model_spec(mem_gib: f64, url: Option<&str>) -> ModelSpec {
    ModelSpec {
        memory_gib: mem_gib,
        url: url.map(str::to_string),
        roles: vec!["code".to_string()],
        ..ModelSpec::default()
    }
}

fn node_cfg(url: String) -> NodeConfig {
    NodeConfig {
        url,
        uuid: None,
        token_env: "LOCAILITY_TEST_UNUSED_NODE_TOKEN".to_string(),
        timeout_s: 5.0,
        node_id: None,
        allow_plaintext: true,
        ca_cert: None,
        signing_key_env: None,
        tags: Vec::new(),
        models: Vec::new(),
        weight: 1.0,
        priority: 0,
        enabled: true,
    }
}

async fn spawn_mock_worker(
    fail_capacity: bool,
    hits: Arc<AtomicUsize>,
    backend_url: &'static str,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock worker");
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/load",
            post({
                let hits = Arc::clone(&hits);
                move |Json(body): Json<Value>| {
                    let hits = Arc::clone(&hits);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let model = body
                            .get("model")
                            .and_then(Value::as_str)
                            .unwrap_or("big")
                            .to_string();
                        let slot = body
                            .get("slot")
                            .and_then(Value::as_str)
                            .unwrap_or("slot1")
                            .to_string();
                        if fail_capacity {
                            (
                                StatusCode::PAYLOAD_TOO_LARGE,
                                Json(json!({
                                    "error": {
                                        "message": "hardware capacity exceeded: model needs 18.0 GiB VRAM, live total is 12.0 GiB",
                                        "code": "hardware_capacity_exceeded",
                                        "type": "gateway",
                                        "capacity": {
                                            "need_gib": 18.0,
                                            "live_total_gib": 12.0,
                                            "reserve_gib": 2.0,
                                            "device": "gpu",
                                            "message": "hardware capacity exceeded: model needs 18.0 GiB VRAM, live total is 12.0 GiB"
                                        }
                                    }
                                })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "url": backend_url,
                                    "api_model": model,
                                    "model": model,
                                    "slot": slot
                                })),
                            )
                        }
                    }
                }
            }),
        )
        .route("/unload", post(|| async { (StatusCode::OK, Json(json!({"ok": true}))) }));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn upgraded_live_capability_unlocks_larger_model_in_scheduler_and_selector() {
    let mut cfg = Config {
        runtime: "static".into(),
        slots: vec![slot_cfg("slot1", None, 10.0)],
        models: BTreeMap::from([("big".into(), model_spec(18.0, Some("http://127.0.0.1:1")))]),
        ..Config::default()
    };
    cfg.gateway.queue_timeout_s = 5.0;
    let shared_cfg = Arc::new(RwLock::new(cfg));
    let sched = Scheduler::new(Arc::clone(&shared_cfg), Controller::Static);

    // Before live hardware upgrade: rejected by scheduler and selector.
    let err = sched
        .acquire("big", None)
        .await
        .err()
        .expect("should reject before upgrade");
    assert_eq!(err.code, "model_too_large");
    let before = {
        let c = shared_cfg.read().unwrap();
        let req = PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        };
        selector::select_model(&c, &sched.slot_snapshots(), &|_| true, &req)
    };
    assert!(before.is_err());

    // Live 24 GiB GPU probe (shared reserve 15% = 3.6 GiB -> 20.4 GiB budget).
    sched.update_node_capability("local", verified_gpu_cap(24, 64));

    let snaps = sched.slot_snapshots();
    assert!(snaps[0].memory_gib >= 20.0, "got {}", snaps[0].memory_gib);
    let after = {
        let c = shared_cfg.read().unwrap();
        let req = PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        };
        selector::select_model(&c, &snaps, &|_| true, &req)
    };
    assert_eq!(after.expect("fits after upgrade").model, "big");

    let (dispatch, _guard) = sched
        .acquire("big", None)
        .await
        .expect("fits after upgrade");
    assert_eq!(dispatch.slot_name, "slot1");
    sched.release("slot1");

    // Guardrail: config.json / in-memory configured slot budget is untouched.
    assert!((shared_cfg.read().unwrap().slots[0].memory_gib - 10.0).abs() < 1e-9);
}

#[tokio::test]
async fn downgraded_live_capability_rejects_oversized_model() {
    let mut cfg = Config {
        runtime: "static".into(),
        slots: vec![slot_cfg("slot1", None, 20.0)],
        models: BTreeMap::from([("mid".into(), model_spec(14.0, Some("http://127.0.0.1:1")))]),
        ..Config::default()
    };
    cfg.gateway.queue_timeout_s = 5.0;
    let shared_cfg = Arc::new(RwLock::new(cfg));
    let sched = Scheduler::new(Arc::clone(&shared_cfg), Controller::Static);

    // Live 8 GiB GPU probe (shared reserve 2.0 GiB -> 6.0 GiB live budget).
    sched.update_node_capability("local", verified_gpu_cap(8, 32));
    let err = sched
        .acquire("mid", None)
        .await
        .err()
        .expect("should reject after downgrade");
    assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(err.code, "model_too_large");
}

#[tokio::test]
async fn coordinator_fails_over_on_hardware_capacity_without_retrying_failing_node() {
    let hits_a = Arc::new(AtomicUsize::new(0));
    let hits_b = Arc::new(AtomicUsize::new(0));
    let (url_a, srv_a) =
        spawn_mock_worker(true, Arc::clone(&hits_a), "http://127.0.0.1:19991").await;
    let (url_b, srv_b) =
        spawn_mock_worker(false, Arc::clone(&hits_b), "http://127.0.0.1:19992").await;

    let mut cfg = Config {
        runtime: "llamacpp".into(),
        nodes: BTreeMap::from([
            ("worker-a".into(), node_cfg(url_a)),
            ("worker-b".into(), node_cfg(url_b)),
        ]),
        // slot-a is smaller so pick_slot chooses worker-a first.
        slots: vec![
            slot_cfg("slot-a", Some("worker-a"), 18.0),
            slot_cfg("slot-b", Some("worker-b"), 24.0),
        ],
        models: BTreeMap::from([
            ("big".into(), model_spec(18.0, None)),
            ("big2".into(), model_spec(18.0, None)),
        ]),
        ..Config::default()
    };
    cfg.gateway.queue_timeout_s = 600.0;

    let dir = crate::kit::test_env::unique_temp_dir("locaility-cap-failover");
    let shared_cfg = Arc::new(RwLock::new(cfg));
    let ctrl = Controller::Native {
        cfg: Arc::clone(&shared_cfg),
        state_dir: dir.clone(),
    };
    let sched = Scheduler::new(Arc::clone(&shared_cfg), ctrl);

    let started = Instant::now();
    let (dispatch, _guard) = sched
        .acquire("big", None)
        .await
        .expect("should fail over to worker-b");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "failover took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(dispatch.slot_name, "slot-b");
    assert_eq!(dispatch.base_url, "http://127.0.0.1:19992");
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);
    assert_eq!(hits_b.load(Ordering::SeqCst), 1);
    assert!(sched
        .node_capabilities()
        .is_node_capacity_blocked("worker-a"));
    sched.release("slot-b");

    // Second request for another 18 GiB model skips blocked worker-a directly.
    let (dispatch2, _guard2) = sched
        .acquire("big2", None)
        .await
        .expect("second model should go straight to worker-b");
    assert_eq!(dispatch2.slot_name, "slot-b");
    assert_eq!(
        hits_a.load(Ordering::SeqCst),
        1,
        "blocked node worker-a must not be blindly retried"
    );
    assert_eq!(hits_b.load(Ordering::SeqCst), 2);
    sched.release("slot-b");

    // Fresh verified capability probe clears the capacity block on worker-a.
    sched.update_node_capability("worker-a", verified_gpu_cap(24, 64));
    assert!(!sched
        .node_capabilities()
        .is_node_capacity_blocked("worker-a"));

    srv_a.abort();
    srv_b.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn single_node_hardware_capacity_fails_fast_with_413() {
    let hits_a = Arc::new(AtomicUsize::new(0));
    let (url_a, srv_a) =
        spawn_mock_worker(true, Arc::clone(&hits_a), "http://127.0.0.1:19991").await;

    let mut cfg = Config {
        runtime: "llamacpp".into(),
        nodes: BTreeMap::from([("worker-a".into(), node_cfg(url_a))]),
        slots: vec![slot_cfg("slot-a", Some("worker-a"), 18.0)],
        models: BTreeMap::from([("big".into(), model_spec(18.0, None))]),
        ..Config::default()
    };
    cfg.gateway.queue_timeout_s = 600.0;

    let dir = crate::kit::test_env::unique_temp_dir("locaility-cap-single");
    let shared_cfg = Arc::new(RwLock::new(cfg));
    let ctrl = Controller::Native {
        cfg: Arc::clone(&shared_cfg),
        state_dir: dir.clone(),
    };
    let sched = Scheduler::new(Arc::clone(&shared_cfg), ctrl);

    let started = Instant::now();
    let err = sched
        .acquire("big", None)
        .await
        .err()
        .expect("should fail fast on single worker");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "single-node capacity error took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(err.code, "hardware_capacity_exceeded");
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);

    // Subsequent call while blocked fails immediately at admission without
    // hitting worker-a again.
    let err2 = sched
        .acquire("big", None)
        .await
        .err()
        .expect("second acquire should stay blocked");
    assert_eq!(err2.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(err2.code, "hardware_capacity_exceeded");
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);

    srv_a.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn disk_offload_and_external_url_bypass_slot_memory_while_honoring_pin_and_device() {
    let mut cfg = Config {
        runtime: "llamacpp".into(),
        slots: vec![
            SlotConfig {
                name: "gpu0".into(),
                memory_gib: 8.0,
                device: Some("gpu".into()),
                ..SlotConfig::default()
            },
            SlotConfig {
                name: "cpu0".into(),
                memory_gib: 16.0,
                device: Some("cpu".into()),
                ..SlotConfig::default()
            },
        ],
        models: BTreeMap::from([
            ("too-big".into(), model_spec(48.0, None)),
            (
                "offload-cpu".into(),
                ModelSpec {
                    source: Some("org/Huge-70B-GGUF:Q4_K_M".into()),
                    memory_gib: 48.0,
                    allow_disk_offload: true,
                    device: "cpu".into(),
                    pin: Some(json!("cpu0")),
                    ..ModelSpec::default()
                },
            ),
            (
                "ext-ollama".into(),
                ModelSpec {
                    url: Some("http://127.0.0.1:11434".into()),
                    api_model: Some("qwen2.5-coder:32b".into()),
                    memory_gib: 64.0,
                    pin: Some(json!("gpu0")),
                    ..ModelSpec::default()
                },
            ),
            (
                "offload-bad-pin".into(),
                ModelSpec {
                    source: Some("org/Huge-70B-GGUF:Q4_K_M".into()),
                    memory_gib: 48.0,
                    allow_disk_offload: true,
                    device: "gpu".into(),
                    pin: Some(json!("cpu0")),
                    ..ModelSpec::default()
                },
            ),
        ]),
        ..Config::default()
    };
    cfg.gateway.queue_timeout_s = 10.0;
    let dir = crate::kit::test_env::unique_temp_dir("locaility-offload-sched");
    let shared_cfg = Arc::new(RwLock::new(cfg));
    let ctrl = Controller::Native {
        cfg: Arc::clone(&shared_cfg),
        state_dir: dir.clone(),
    };
    let sched = Scheduler::new(Arc::clone(&shared_cfg), ctrl);

    // Normal oversized model still fails with 413 model_too_large.
    let err = sched
        .acquire("too-big", None)
        .await
        .err()
        .expect("normal 48 GiB model must not fit 8/16 GiB slots");
    assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);

    // Disk-offload model still respects device + pin constraints.
    let bad_pin = sched
        .acquire("offload-bad-pin", None)
        .await
        .err()
        .expect("gpu model pinned to cpu slot must still be rejected");
    assert_eq!(bad_pin.status, StatusCode::PAYLOAD_TOO_LARGE);

    // Queue snapshot reports cpu0's node as eligible for offload-cpu and gpu0 for ext-ollama.
    let q = sched.snapshot_queue();
    assert_eq!(
        q["models"]["offload-cpu"]["eligible_nodes"],
        json!(["local"])
    );
    assert!(q["models"]["too-big"]["eligible_nodes"]
        .as_array()
        .is_some_and(Vec::is_empty));

    // External URL model acquires gpu0 cleanly under native runtime and passes api_model.
    let (dispatch, _guard) = sched
        .acquire("ext-ollama", None)
        .await
        .expect("external URL model should acquire pinned slot cleanly");
    assert_eq!(dispatch.slot_name, "gpu0");
    assert_eq!(dispatch.base_url, "http://127.0.0.1:11434");
    assert_eq!(dispatch.api_model.as_deref(), Some("qwen2.5-coder:32b"));
    sched.release("gpu0");

    std::fs::remove_dir_all(&dir).ok();
}

fn cap_error(
    need_gib: f64,
    live_total_gib: f64,
    reserve_gib: f64,
    device: &str,
) -> crate::resources::HardwareCapacityError {
    crate::resources::HardwareCapacityError {
        need_gib,
        live_total_gib,
        reserve_gib,
        device: device.to_string(),
        message: format!(
            "need {need_gib} GiB, live cap {live_total_gib} GiB minus {reserve_gib} GiB reserve"
        ),
    }
}

#[test]
fn fits_model_live_honors_device_scoped_capacity_blocks_even_for_disk_offload() {
    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "slots": [
            {"name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 22.0},
            {"name": "local-cpu", "node": "local", "device": "cpu", "execution_mode": "cpu", "memory_gib": 25.7},
            {"name": "local-nvme", "node": "local", "device": "nvme", "execution_mode": "nvme", "memory_gib": 0.0}
        ],
        "models": {
            "qwen4": {
                "source": "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
                "allow_disk_offload": true,
                "memory_gib": 32.5,
                "pin": "node:local"
            }
        }
    }))
    .expect("valid config");
    let shared_cfg = Arc::new(RwLock::new(cfg.clone()));
    let sched = Scheduler::new(shared_cfg, Controller::Static);
    let caps = sched.node_capabilities();
    {
        let st = sched.inner.state.lock().expect("state lock");
        assert!(crate::hardware_caps_fleet::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[0],
            "qwen4"
        ));
        assert!(crate::hardware_caps_fleet::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[1],
            "qwen4"
        ));
        assert!(crate::hardware_caps_fleet::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[2],
            "qwen4"
        ));
    }

    caps.record_capacity_failure("local", &cap_error(32.5, 30.2, 4.5, "cpu"));
    {
        let st = sched.inner.state.lock().expect("state lock");
        assert!(crate::hardware_caps_fleet::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[0],
            "qwen4"
        ));
        assert!(
            !crate::hardware_caps_fleet::fits_model_live(&cfg, &caps, &st, &st.slots[1], "qwen4"),
            "recorded CPU capacity failure must block local-cpu even when allow_disk_offload is true"
        );
        assert!(crate::hardware_caps_fleet::fits_model_live(
            &cfg,
            &caps,
            &st,
            &st.slots[2],
            "qwen4"
        ));
        assert!(crate::hardware_caps_fleet::has_other_fitting_slot(
            &cfg, &caps, &st, "qwen4", 1
        ));
    }

    caps.record_capacity_failure("local", &cap_error(0.0, 500.0, 0.0, "nvme"));
    caps.record_capacity_failure("local", &cap_error(32.5, 22.0, 2.0, "vram"));
    let st = sched.inner.state.lock().expect("state lock");
    assert!(!crate::hardware_caps_fleet::fits_model_live(
        &cfg,
        &caps,
        &st,
        &st.slots[0],
        "qwen4"
    ));
    assert!(!crate::hardware_caps_fleet::fits_model_live(
        &cfg,
        &caps,
        &st,
        &st.slots[2],
        "qwen4"
    ));
    assert!(!crate::hardware_caps_fleet::has_other_fitting_slot(
        &cfg, &caps, &st, "qwen4", 1
    ));
}
