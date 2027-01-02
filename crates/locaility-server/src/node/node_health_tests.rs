// crates/locaility-server/src/node/node_health_tests.rs
//! Unit tests for the node health monitor and the Scheduler failover methods
//! that live in node_health.rs (issue #2). Covers probe thresholding, the
//! immediate down-mark used by the proxy, snapshot/prune/sync bookkeeping,
//! and the scheduler's down-node exclusion and fail-fast placement.

use super::*;
use crate::config::{ModelSpec, SlotConfig};
use crate::controller::Controller;

use axum::http::StatusCode;

fn test_cfg(slots: Vec<SlotConfig>, models: BTreeMap<String, ModelSpec>) -> Arc<RwLock<Config>> {
    Arc::new(RwLock::new(Config {
        runtime: "static".to_string(),
        slots,
        models,
        ..Default::default()
    }))
}

fn slot_cfg(name: &str, node: Option<&str>, mem: f64, conc: usize) -> SlotConfig {
    SlotConfig {
        name: name.to_string(),
        node: node.map(str::to_string),
        memory_gib: mem,
        max_concurrency: conc,
        ..Default::default()
    }
}

fn model_spec(mem: f64, pin: Option<Value>, max_replicas: usize) -> ModelSpec {
    ModelSpec {
        url: Some("http://192.0.2.10:19999".to_string()),
        memory_gib: mem,
        pin,
        max_replicas,
        ..Default::default()
    }
}

fn node_cfg(url: &str) -> NodeConfig {
    NodeConfig {
        url: url.to_string(),
        uuid: None,
        token_env: "LOCAILITY_NODE_TOKEN".to_string(),
        timeout_s: 900.0,
        node_id: None,
        allow_plaintext: false,
        ca_cert: None,
        signing_key_env: None,
        tags: Vec::new(),
        models: Vec::new(),
        weight: 1.0,
        priority: 0,
        enabled: true,
    }
}

fn models_with_m() -> BTreeMap<String, ModelSpec> {
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), model_spec(10.0, None, 2));
    models
}

// -- NodeHealth probe bookkeeping ------------------------------------------

#[test]
fn probe_failure_threshold_goes_down_at_threshold() {
    let health = NodeHealth::new();
    health.ensure_node("worker-a", "http://192.0.2.11:8080");
    // First failure is below the threshold: still healthy, counter at 1.
    assert!(!health.record_probe_failure("worker-a", "timeout", 2));
    assert!(!health.is_node_down("worker-a"));
    // Second consecutive failure reaches the threshold: down.
    assert!(health.record_probe_failure("worker-a", "timeout", 2));
    assert!(health.is_node_down("worker-a"));
}

#[test]
fn failure_threshold_below_one_is_immediate() {
    let health = NodeHealth::new();
    // threshold 0 is clamped to 1: the very first failure marks the node down.
    assert!(health.record_probe_failure("worker-b", "refused", 0));
    assert!(health.is_node_down("worker-b"));
}

#[test]
fn probe_ok_recovers_and_resets_counters() {
    let health = NodeHealth::new();
    health.record_probe_failure("worker-a", "timeout", 1);
    assert!(health.is_node_down("worker-a"));
    // A successful probe returns the down -> healthy transition and resets.
    assert!(health.record_probe_ok("worker-a"));
    assert!(!health.is_node_down("worker-a"));
    // A second ok is not a transition and keeps the counter at zero.
    assert!(!health.record_probe_ok("worker-a"));
}

#[test]
fn mark_node_down_now_is_immediate_and_idempotent() {
    let health = NodeHealth::new();
    health.ensure_node("worker-a", "http://192.0.2.11:8080");
    // The proxy path marks down immediately, ignoring any probe threshold.
    assert!(health.mark_node_down_now("worker-a", "mid-request failure"));
    assert!(health.is_node_down("worker-a"));
    // A second mark is not a new transition.
    assert!(!health.mark_node_down_now("worker-a", "mid-request failure"));
}

#[test]
fn snapshot_reports_state_failures_and_slots() {
    let health = NodeHealth::new();
    health.ensure_node("worker-a", "http://192.0.2.11:8080");
    health.record_probe_failure("worker-a", "timeout", 1);
    let slots = vec![
        ("slot1".to_string(), "worker-a".to_string()),
        ("slot2".to_string(), "worker-b".to_string()),
    ];
    let snap = health.snapshot(&slots);
    assert_eq!(snap.len(), 1);
    let entry = &snap[0];
    assert_eq!(entry["name"], json!("worker-a"));
    assert_eq!(entry["url"], json!("http://192.0.2.11:8080"));
    assert_eq!(entry["state"], json!("down"));
    assert_eq!(entry["consecutive_failures"], json!(1));
    assert_eq!(entry["last_error"], json!("timeout"));
    // Only the slot on this node is listed, and it is sorted.
    assert_eq!(entry["slots"], json!(["slot1"]));
    assert!(entry["down_since"].is_string());
}

#[test]
fn prune_drops_nodes_no_longer_configured() {
    let health = NodeHealth::new();
    health.ensure_node("worker-a", "http://192.0.2.11:8080");
    health.ensure_node("worker-b", "http://192.0.2.12:8080");
    health.prune(&["worker-a".to_string()]);
    let snap = health.snapshot(&[]);
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0]["name"], json!("worker-a"));
}

#[test]
fn sync_config_registers_remote_nodes_and_skips_local() {
    let health = NodeHealth::new();
    let mut nodes = BTreeMap::new();
    nodes.insert("local".to_string(), node_cfg("http://127.0.0.1:8080"));
    nodes.insert("worker-a".to_string(), node_cfg("http://192.0.2.11:8080"));
    // A stale entry for a removed node is present before the sync.
    health.ensure_node("ghost", "http://198.51.100.5:8080");
    health.sync_config(&nodes);
    let names: Vec<String> = health
        .snapshot(&[])
        .iter()
        .map(|e| e["name"].as_str().unwrap_or_default().to_string())
        .collect();
    // "local" is never tracked, "ghost" is pruned, only worker-a remains.
    assert_eq!(names, vec!["worker-a".to_string()]);
}

// -- Scheduler failover methods --------------------------------------------

#[test]
fn slot_node_reports_configured_node_or_local() {
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("worker-a"), 20.0, 1),
            slot_cfg("slot2", None, 20.0, 1),
        ],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    assert_eq!(sched.slot_node("slot1"), "worker-a");
    // A slot with no configured node belongs to "local".
    assert_eq!(sched.slot_node("slot2"), "local");
    // An unknown slot also reports "local" rather than panicking.
    assert_eq!(sched.slot_node("missing"), "local");
}

#[test]
fn mark_node_down_empties_idle_slots_and_blocks_new_work() {
    let cfg = test_cfg(
        vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[0].base_url = Some("http://192.0.2.11:19999".to_string());
    }
    sched.mark_node_down("worker-a");
    let st = sched.inner.state.lock().unwrap();
    assert!(st.down_nodes.contains("worker-a"));
    // The idle slot on the dead node is emptied so a sibling can reload clean.
    assert_eq!(st.slots[0].state, SlotState::Empty);
    assert!(st.slots[0].model.is_none());
    assert!(st.slots[0].base_url.is_none());
    // The node is no longer placeable.
    assert!(!crate::scheduler::placeable(&st, &st.slots[0], &[]));
}

#[test]
fn mark_node_down_keeps_inflight_slots_until_release() {
    let cfg = test_cfg(
        vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[0].base_url = Some("http://192.0.2.11:19999".to_string());
        st.slots[0].in_flight = 1;
    }
    sched.mark_node_down("worker-a");
    {
        let st = sched.inner.state.lock().unwrap();
        // In-flight work keeps serving; the slot is not emptied yet.
        assert_eq!(st.slots[0].state, SlotState::Ready);
        assert_eq!(st.slots[0].in_flight, 1);
    }
    // When the last request releases, the down-node slot goes Empty.
    sched.release("slot1");
    let st = sched.inner.state.lock().unwrap();
    assert_eq!(st.slots[0].state, SlotState::Empty);
    assert!(st.slots[0].model.is_none());
}

#[test]
fn mark_node_up_makes_slots_placeable_again() {
    let cfg = test_cfg(
        vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    sched.mark_node_down("worker-a");
    {
        let st = sched.inner.state.lock().unwrap();
        assert!(st.down_nodes.contains("worker-a"));
    }
    sched.mark_node_up("worker-a");
    let st = sched.inner.state.lock().unwrap();
    assert!(!st.down_nodes.contains("worker-a"));
    // With the node healthy again, its (now empty) slot is placeable.
    assert!(crate::scheduler::placeable(&st, &st.slots[0], &[]));
}

#[test]
fn invalidate_slot_empties_idle_slot() {
    let cfg = test_cfg(
        vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[0].base_url = Some("http://192.0.2.11:19999".to_string());
    }
    sched.invalidate_slot("slot1");
    let st = sched.inner.state.lock().unwrap();
    assert_eq!(st.slots[0].state, SlotState::Empty);
    assert!(st.slots[0].model.is_none());
}

#[test]
fn invalidate_slot_waits_in_error_while_inflight() {
    let cfg = test_cfg(
        vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Ready;
        st.slots[0].model = Some("m".to_string());
        st.slots[0].base_url = Some("http://192.0.2.11:19999".to_string());
        st.slots[0].in_flight = 1;
    }
    sched.invalidate_slot("slot1");
    {
        let st = sched.inner.state.lock().unwrap();
        // In-flight work parks the slot in Error instead of Emptying it.
        assert_eq!(st.slots[0].state, SlotState::Error);
    }
    // The last release empties the Error slot so a sibling can reload.
    sched.release("slot1");
    let st = sched.inner.state.lock().unwrap();
    assert_eq!(st.slots[0].state, SlotState::Empty);
}

#[test]
fn health_slot_pairs_lists_every_slot() {
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("worker-a"), 20.0, 1),
            slot_cfg("slot2", None, 20.0, 1),
        ],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    let pairs = sched.health_slot_pairs();
    assert_eq!(pairs.len(), 2);
    assert!(pairs.contains(&("slot1".to_string(), "worker-a".to_string())));
    assert!(pairs.contains(&("slot2".to_string(), "local".to_string())));
}

// -- scheduler placement with down nodes (async) ----------------------------

#[tokio::test]
async fn acquire_excluding_skips_failed_slot() {
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("local"), 20.0, 1),
            slot_cfg("slot2", Some("worker-b"), 20.0, 1),
        ],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        for slot in &mut st.slots {
            slot.state = SlotState::Ready;
            slot.model = Some("m".to_string());
            slot.base_url = Some("http://192.0.2.10:19999".to_string());
        }
    }
    // The failed slot (slot1) is excluded; the retry lands on the sibling.
    let (dispatch, _guard) = sched
        .acquire_excluding("m", None, &["slot1".to_string()])
        .await
        .unwrap();
    assert_eq!(dispatch.slot_name, "slot2");
}

#[tokio::test]
async fn acquire_fails_fast_when_model_only_fits_down_node() {
    let cfg = test_cfg(
        vec![slot_cfg("slot1", Some("worker-a"), 20.0, 1)],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    sched.mark_node_down("worker-a");
    // The model fits only on the down node: fail immediately with 503
    // node_unavailable instead of queueing behind the dead node.
    let err = match sched.acquire("m", None).await {
        Err(e) => e,
        Ok(_) => panic!("expected node_unavailable, got a dispatch"),
    };
    assert_eq!(err.code, "node_unavailable");
    assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(err.err_type, "server_error");
}

#[tokio::test]
async fn acquire_prefers_healthy_sibling_over_down_node() {
    let cfg = test_cfg(
        vec![
            slot_cfg("slot1", Some("worker-a"), 20.0, 1),
            slot_cfg("slot2", Some("worker-b"), 20.0, 1),
        ],
        models_with_m(),
    );
    let sched = Scheduler::new(cfg, Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        // Only the healthy sibling is Ready; the down node's slot is empty.
        st.slots[1].state = SlotState::Ready;
        st.slots[1].model = Some("m".to_string());
        st.slots[1].base_url = Some("http://192.0.2.12:19999".to_string());
    }
    sched.mark_node_down("worker-a");
    let (dispatch, _guard) = sched.acquire("m", None).await.unwrap();
    assert_eq!(dispatch.slot_name, "slot2");
}

#[test]
fn snapshot_tracks_version_and_preserves_across_failures() {
    let health = NodeHealth::new();
    health.ensure_node("worker-a", "http://192.0.2.11:8080");
    assert_eq!(health.snapshot(&[])[0]["version"], Value::Null);

    assert!(!health.record_probe_ok_with_version("worker-a", Some(" 0.9.5 ")));
    assert_eq!(health.snapshot(&[])[0]["version"], json!("0.9.5"));

    // Failures keep the last known version visible for diagnostics.
    assert!(health.record_probe_failure("worker-a", "timeout", 1));
    assert_eq!(health.snapshot(&[])[0]["version"], json!("0.9.5"));

    // Legacy readiness events without version preserve the probed version.
    assert!(health.record_event_ok("worker-a", None));
    assert_eq!(health.snapshot(&[])[0]["version"], json!("0.9.5"));

    // Readiness events carrying a valid version update immediately.
    assert!(!health.record_event_ok("worker-a", Some("0.9.6")));
    assert_eq!(health.snapshot(&[])[0]["version"], json!("0.9.6"));

    // Control characters and overly long values are rejected.
    assert_eq!(sanitize_version(Some("0.9.5\n")), None);
    assert_eq!(sanitize_version(Some(&"a".repeat(65))), None);
    assert_eq!(sanitize_version(Some("   ")), None);

    // A full /health probe omitting version clears a rolled-back worker's stale version.
    assert!(!health.record_probe_ok_with_version("worker-a", None));
    assert_eq!(health.snapshot(&[])[0]["version"], Value::Null);
}

#[tokio::test]
async fn probe_once_extracts_optional_version_from_worker_health() {
    use axum::{routing::get, Json, Router};

    let app_with_ver = Router::new().route(
        "/health",
        get(|| async { Json(json!({"status": "ok", "version": "0.9.5", "node_id": "w1"})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app_with_ver).await;
    });
    let mut node = node_cfg(&format!("http://{addr}"));
    node.node_id = Some("w1".to_string());
    let ver = probe_once("w1", &node, 3.0).await.unwrap();
    assert_eq!(ver.as_deref(), Some("0.9.5"));
    srv.abort();

    let app_legacy = Router::new().route(
        "/health",
        get(|| async { Json(json!({"status": "ok", "slots": 1})) }),
    );
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let srv2 = tokio::spawn(async move {
        let _ = axum::serve(listener2, app_legacy).await;
    });
    let legacy_node = node_cfg(&format!("http://{addr2}"));
    let ver2 = probe_once("legacy", &legacy_node, 3.0).await.unwrap();
    assert_eq!(ver2, None);
    srv2.abort();
}

#[test]
fn parse_health_report_roundtrips_legacy_and_scorecard_payloads_and_sanitizes_bad_entries() {
    let legacy = parse_health_report(&json!({"status": "ok", "slots": 1}));
    assert_eq!(legacy, NodeHealthReport::default());

    let modern_json = json!({
        "status": "ok",
        "version": "0.11.10",
        "hardware_fingerprint": "fp_worker_rtx4090",
        "scorecard_summaries": [
            {
                "task_tier": "large",
                "model_id": "worker-fast",
                "alpha": 14.0,
                "beta": 2.0,
                "mean_p_success": 0.875,
                "ewma_latency_ms": 420.0,
                "ewma_tok_s": 135.0,
                "ewma_wh": 0.21,
                "total_runs": 11,
                "is_seeded": true
            },
            {
                "task_tier": "medium",
                "model_id": "bad\ncontrol",
                "alpha": 5.0,
                "beta": 2.0,
                "mean_p_success": 0.71,
                "ewma_latency_ms": 100.0,
                "ewma_tok_s": 80.0,
                "ewma_wh": 0.1,
                "total_runs": 3,
                "is_seeded": true
            },
            {
                "task_tier": "small",
                "model_id": "bad-alpha",
                "alpha": 0.0,
                "beta": 2.0,
                "mean_p_success": 0.0,
                "ewma_latency_ms": 100.0,
                "ewma_tok_s": 80.0,
                "ewma_wh": -1.0,
                "total_runs": 3,
                "is_seeded": false
            }
        ]
    });
    let report = parse_health_report(&modern_json);
    assert_eq!(report.version.as_deref(), Some("0.11.10"));
    assert_eq!(
        report.hardware_fingerprint.as_deref(),
        Some("fp_worker_rtx4090")
    );
    assert_eq!(report.scorecard_summaries.len(), 1);
    assert_eq!(report.scorecard_summaries[0].model_id, "worker-fast");

    // Round-trip serde preserves additive fields and omits empty ones on default.
    let minimal_val = serde_json::to_value(NodeHealthReport::default()).unwrap();
    assert_eq!(minimal_val, json!({}));

    let health = NodeHealth::new();
    health.ensure_node("worker-a", "http://192.0.2.11:8080");
    health.record_probe_report("worker-a", &report);
    assert_eq!(
        health
            .remote_fingerprints()
            .get("worker-a")
            .map(String::as_str),
        Some("fp_worker_rtx4090")
    );
    let (fp, summaries) = health.scorecards_for("worker-a");
    assert_eq!(fp.as_deref(), Some("fp_worker_rtx4090"));
    assert_eq!(summaries.len(), 1);

    // Down nodes are excluded from remote_fingerprints() so bandit ignores dead workers.
    health.mark_node_down_now("worker-a", "unreachable");
    assert!(!health.remote_fingerprints().contains_key("worker-a"));

    // Invalid fingerprint strings are rejected cleanly.
    let bad_fp = parse_health_report(&json!({"hardware_fingerprint": "bad space!"}));
    assert!(bad_fp.hardware_fingerprint.is_none());
}

#[tokio::test]
async fn probe_once_report_reads_scorecard_summaries_from_worker_health() {
    use axum::{routing::get, Json, Router};

    let app = Router::new().route(
        "/health",
        get(|| async {
            Json(json!({
                "status": "ok",
                "version": "0.11.10",
                "node_id": "w1",
                "hardware_fingerprint": "fp_w1_a100",
                "scorecard_summaries": [{
                    "task_tier": "large",
                    "model_id": "qwen-coder",
                    "alpha": 10.5,
                    "beta": 2.5,
                    "mean_p_success": 0.807,
                    "ewma_latency_ms": 380.0,
                    "ewma_tok_s": 145.0,
                    "ewma_wh": 0.19,
                    "total_runs": 8,
                    "is_seeded": true
                }]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut node = node_cfg(&format!("http://{addr}"));
    node.node_id = Some("w1".to_string());
    let report = probe_once_report("w1", &node, 3.0).await.unwrap();
    assert_eq!(report.version.as_deref(), Some("0.11.10"));
    assert_eq!(report.hardware_fingerprint.as_deref(), Some("fp_w1_a100"));
    assert_eq!(report.scorecard_summaries.len(), 1);
    assert_eq!(report.scorecard_summaries[0].model_id, "qwen-coder");
    srv.abort();
}

#[tokio::test]
async fn spawn_prune_re_reads_live_config_after_in_flight_probes() {
    use axum::{routing::get, Json, Router};
    use tokio::sync::Notify;

    let in_probe = Arc::new(Notify::new());
    let release_probe = Arc::new(Notify::new());
    let probes_finished = Arc::new(Notify::new());
    let hw_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let in_probe_h = in_probe.clone();
    let release_probe_h = release_probe.clone();
    let hw_hits_h = hw_hits.clone();
    let probes_finished_h = probes_finished.clone();

    let app = Router::new()
        .route(
            "/health",
            get(move || {
                let in_probe = in_probe_h.clone();
                let release_probe = release_probe_h.clone();
                async move {
                    in_probe.notify_one();
                    release_probe.notified().await;
                    Json(json!({"status": "ok", "version": "0.42.2"}))
                }
            }),
        )
        .route(
            "/hardware",
            get(move || {
                let hw_hits = hw_hits_h.clone();
                let probes_finished = probes_finished_h.clone();
                async move {
                    if hw_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 >= 1 {
                        probes_finished.notify_one();
                    }
                    Json(json!({"cpu_cores": 8, "ram_gib": 32.0, "gpus": []}))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}");
    let cfg = test_cfg(Vec::new(), BTreeMap::new());
    {
        let mut c = cfg.write().unwrap();
        c.gateway.node_health_interval_s = 30.0;
        c.gateway.node_health_timeout_s = 3.0;
        c.nodes.insert("existing".to_string(), node_cfg(&url));
        c.nodes.insert("stale-removed".to_string(), node_cfg(&url));
    }
    let sched = Scheduler::new(cfg.clone(), Controller::Static);
    let health = Arc::new(NodeHealth::new());
    let task = spawn(cfg.clone(), sched.clone(), health.clone());

    // Wait until the health loop is mid-cycle (after snapshotting initial nodes).
    tokio::time::timeout(Duration::from_secs(3), in_probe.notified())
        .await
        .expect("health loop entered first /health probe");

    // Simulate concurrent POST /admin/nodes/discover + config reload mid-cycle.
    {
        let mut c = cfg.write().unwrap();
        c.nodes.remove("stale-removed");
        c.nodes
            .insert("discovered-mid-cycle".to_string(), node_cfg(&url));
        health.sync_config(&c.nodes);
    }

    release_probe.notify_waiters();
    // Release the second pre-snapshotted node ("stale-removed") when it enters /health.
    tokio::time::timeout(Duration::from_secs(3), in_probe.notified())
        .await
        .expect("health loop entered second /health probe");
    release_probe.notify_waiters();

    tokio::time::timeout(Duration::from_secs(3), probes_finished.notified())
        .await
        .expect("both pre-snapshotted nodes finished /hardware probes");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let names: Vec<String> = health
        .snapshot(&[])
        .iter()
        .map(|e| e["name"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "discovered-mid-cycle".to_string(),
            "existing".to_string()
        ],
        "end-of-cycle prune must preserve nodes discovered mid-cycle and prune nodes removed mid-cycle"
    );

    task.abort();
    srv.abort();
}
