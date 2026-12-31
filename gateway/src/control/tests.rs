// gateway/src/control/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for execution-phase lock classification,
//! task-hold lock detection, staged-for-idle queue draining, and
//! `/dashboard/ws` control snapshot broadcasting.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{json, Value};

use super::{
    classify_config_path, compute_locks, matching_locks, LockScope, MutabilityTier, StagedAction,
};
use crate::config::Config;
use crate::controller::Controller;
use crate::events::{EventFilter, CONTROL_STAGED, CONTROL_STAGED_APPLIED};
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::{TaskHolds, TaskRequest};
use crate::usage::UsageDb;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TestFixture {
    dir: PathBuf,
    config_path: PathBuf,
    state: AppState,
}

impl Drop for TestFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn build_fixture(tag: &str) -> TestFixture {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "locaility-control-test-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp state dir");

    let initial_cfg = json!({
        "schema_version": 1,
        "runtime": "static",
        "gateway": {
            "host": "127.0.0.1",
            "port": 18765,
            "idle_timeout_s": 900,
            "queue_timeout_s": 30,
            "max_queue": 8
        },
        "slots": [
            {
                "name": "slot1",
                "role": "general",
                "memory_gib": 16.0,
                "max_concurrency": 1
            },
            {
                "name": "remote-slot",
                "role": "general",
                "node": "worker-1",
                "memory_gib": 16.0,
                "max_concurrency": 1
            }
        ],
        "nodes": {
            "worker-1": {
                "url": "http://192.0.2.10:18770",
                "allow_plaintext": true,
                "weight": 1.0
            }
        },
        "models": {
            "alpha": {
                "memory_gib": 8.0,
                "url": "http://127.0.0.1:18766"
            },
            "beta": {
                "memory_gib": 8.0,
                "url": "http://127.0.0.1:18766"
            }
        },
        "default_model": "alpha"
    });
    let config_path = dir.join("config.json");
    fs::write(
        &config_path,
        format!("{}\n", serde_json::to_string_pretty(&initial_cfg).unwrap()),
    )
    .expect("write initial config.json");

    let parsed = Config::load(&config_path).expect("load initial config");
    let cfg = Arc::new(RwLock::new(parsed));
    let controller = Controller::Static;
    let scheduler = Scheduler::new(Arc::clone(&cfg), controller.clone());
    let usage = Arc::new(UsageDb::new(&dir).expect("open usage db"));
    let task_holds =
        TaskHolds::new(&dir.join("locaility.db"), 3600, 60, 120, 300, 5).expect("open task holds");
    let state = AppState::new(
        cfg,
        scheduler,
        controller,
        usage,
        task_holds,
        Some(config_path.clone()),
    );
    TestFixture {
        dir,
        config_path,
        state,
    }
}

#[test]
fn classify_config_path_separates_hot_locked_and_restart_tiers() {
    // HotReload paths -> empty lock scopes.
    for path in [
        "preferences",
        "preferences.cloud_fallback",
        "setup",
        "setup.seen_options",
        "profile_posture",
        "model_profiles",
        "model_profiles.qwen4*",
        "models_cleanup",
        "models_cleanup.prune_unused",
        "rules",
        "rules.level",
        "dashboard",
        "dashboard.live_content",
        "webhooks",
        "webhooks.0.url",
        "bench",
        "bench.speed.prompt_tokens",
        "discovery",
        "discovery.refresh_s",
        "gateway.idle_timeout_s",
        "gateway.secret_guard",
        "gateway.load_balancing",
        "gateway.load_balancing.mode",
        "energy.enabled",
        "energy.cost_per_kwh",
        "energy.prefer_surplus_windows",
        "energy.ups.nominal_watts",
        "energy.ups.tare_w",
    ] {
        let (tier, scopes) = classify_config_path(path);
        assert_eq!(
            tier,
            MutabilityTier::HotReload,
            "expected HotReload for {path}"
        );
        assert!(
            scopes.is_empty(),
            "expected empty scopes for HotReload path {path}, got {scopes:?}"
        );
    }

    // ExecutionLocked paths -> scoped locks.
    assert_eq!(
        classify_config_path("energy.ups.enabled"),
        (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost])
    );
    assert_eq!(
        classify_config_path("energy.ups"),
        (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost])
    );
    assert_eq!(
        classify_config_path("resources.preset"),
        (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost])
    );
    assert_eq!(
        classify_config_path("threads"),
        (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost])
    );
    assert_eq!(
        classify_config_path("pools.fast"),
        (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost])
    );
    assert_eq!(
        classify_config_path("default_model"),
        (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost])
    );
    for (path, expected_model) in [
        ("models.qwen4", "qwen4"),
        ("models.qwen4.context", "qwen4"),
        ("models.qwen3-0.6b", "qwen3-0.6b"),
        ("models.qwen3-0.6b.context", "qwen3-0.6b"),
        ("models.my-model.gguf", "my-model.gguf"),
        ("models.my-model.gguf.context", "my-model.gguf"),
        ("models.phi-3.mini", "phi-3.mini"),
    ] {
        assert_eq!(
            classify_config_path(path),
            (
                MutabilityTier::ExecutionLocked,
                vec![LockScope::Model(expected_model.to_string())]
            ),
            "unexpected model scope for {path}"
        );
    }
    for (path, expected_node) in [
        ("nodes.worker-1", "worker-1"),
        ("nodes.worker-1.weight", "worker-1"),
        ("nodes.worker.lan", "worker.lan"),
        ("nodes.worker.lan.weight", "worker.lan"),
        ("nodes.worker-1.0.timeout_s", "worker-1.0"),
        ("nodes.worker-1.node_id", "worker-1"),
        ("nodes.worker-1.service_scope", "worker-1"),
    ] {
        assert_eq!(
            classify_config_path(path),
            (
                MutabilityTier::ExecutionLocked,
                vec![LockScope::Node(expected_node.to_string())]
            ),
            "unexpected node scope for {path}"
        );
    }

    // Unknown or malformed paths default fail-safe to ExecutionLocked + Global.
    for unknown in ["mystery.setting", "", "nodes.", "models..bad"] {
        assert_eq!(
            classify_config_path(unknown),
            (MutabilityTier::ExecutionLocked, vec![LockScope::Global]),
            "expected fail-safe Global ExecutionLocked for '{unknown}'"
        );
    }

    // RestartRequired paths -> Global lock scope.
    for path in [
        "slots",
        "slots.0.memory_gib",
        "gpus",
        "layout",
        "layout.preset",
        "gateway.host",
        "gateway.port",
        "gateway.admin_token_env",
        "gateway.allow_insecure_lan",
        "gateway.event_socket",
        "gateway.coordinator_event_url",
        "backend_port",
        "queue_store.backend",
        "queue_store.persist_queued_prompts",
    ] {
        assert_eq!(
            classify_config_path(path),
            (MutabilityTier::RestartRequired, vec![LockScope::Global]),
            "expected RestartRequired + Global for {path}"
        );
    }
}

#[tokio::test]
async fn compute_locks_captures_active_task_holds_between_rounds() {
    let fx = build_fixture("holds");
    assert!(
        compute_locks(&fx.state).await.is_empty(),
        "idle gateway must report zero execution locks"
    );

    // Acquire a multi-round task hold on slot1 for model alpha with 0 in-flight requests.
    let claimed = fx
        .state
        .scheduler
        .claim_idle_slots("fix-loop-1", Some(&["slot1".to_string()]), true)
        .expect("claim slot1");
    assert_eq!(claimed.len(), 1);
    fx.state
        .task_holds
        .bind(
            "fix-loop-1",
            "slot1",
            "alpha",
            &TaskRequest {
                id: "fix-loop-1".to_string(),
                pid: Some(std::process::id()),
                steps_declared: Some(5),
                step: Some(1),
            },
        )
        .await
        .expect("bind task hold");

    let locks = compute_locks(&fx.state).await;
    let has_lock = |scope: &str, target: Option<&str>| {
        locks
            .iter()
            .any(|l| l.scope == scope && l.target.as_deref() == target && l.holds >= 1)
    };
    assert!(
        has_lock("slot", Some("slot1")),
        "expected slot:slot1 lock, got {locks:?}"
    );
    assert!(
        has_lock("model", Some("alpha")),
        "expected model:alpha lock, got {locks:?}"
    );
    assert!(
        has_lock("local_host", None),
        "expected local_host lock, got {locks:?}"
    );
    assert!(
        has_lock("global", None),
        "expected global lock, got {locks:?}"
    );

    // Verify matching_locks behavior across scopes, including Node("local") -> local_host
    // and unrelated remote Node("worker-1") remaining unlocked.
    assert_eq!(
        matching_locks(&[LockScope::Slot("slot1".to_string())], &locks).len(),
        1
    );
    assert_eq!(
        matching_locks(&[LockScope::Model("alpha".to_string())], &locks).len(),
        1
    );
    assert_eq!(matching_locks(&[LockScope::LocalHost], &locks).len(), 1);
    assert_eq!(
        matching_locks(&[LockScope::Node("local".to_string())], &locks).len(),
        1
    );
    assert_eq!(matching_locks(&[LockScope::Global], &locks).len(), 1);
    assert!(
        matching_locks(&[LockScope::Node("worker-1".to_string())], &locks).is_empty(),
        "unrelated idle worker-1 must not match local task hold locks"
    );
    assert!(
        matching_locks(&[LockScope::Model("beta".to_string())], &locks).is_empty(),
        "unrelated model beta must not match alpha task hold locks"
    );

    // Release the hold -> locks return to empty.
    fx.state
        .task_holds
        .release("fix-loop-1")
        .await
        .expect("release hold");
    fx.state.scheduler.release_task_hold("fix-loop-1");

    let after = compute_locks(&fx.state).await;
    assert!(
        after.is_empty(),
        "releasing task hold must clear all locks, got {after:?}"
    );
}

#[tokio::test]
async fn staged_config_write_waits_for_hold_release_then_applies_and_reloads() {
    let fx = build_fixture("staged-cfg");

    // Hold slot1 on local host.
    fx.state
        .scheduler
        .claim_idle_slots("hold-cfg-1", Some(&["slot1".to_string()]), true)
        .expect("claim slot1");
    fx.state
        .task_holds
        .bind(
            "hold-cfg-1",
            "slot1",
            "alpha",
            &TaskRequest {
                id: "hold-cfg-1".to_string(),
                pid: Some(std::process::id()),
                steps_declared: None,
                step: None,
            },
        )
        .await
        .expect("bind hold");

    let staged = fx.state.control.enqueue(
        &fx.state,
        "Set default_model to beta and threads to 8".to_string(),
        vec![LockScope::LocalHost],
        false,
        StagedAction::ConfigWrite {
            delta: super::config_diff::ConfigMutationDelta {
                patch: serde_json::from_value(json!({
                    "default_model": "beta",
                    "threads": 8,
                }))
                .unwrap(),
                setup_set: serde_json::from_value(json!({
                    "secret_guard": "redact",
                }))
                .unwrap(),
                preferences_set: serde_json::from_value(json!({
                    "cloud_fallback": "ask",
                }))
                .unwrap(),
                ..Default::default()
            },
        },
    );
    assert!(!staged.id.is_empty());
    assert_eq!(staged.kind, "config_write");
    assert_eq!(fx.state.control.snapshot_staged().len(), 1);

    // CONTROL_STAGED event emitted on enqueue.
    let staged_events = fx.state.events.replay_since(
        0,
        &EventFilter::from_query(Some(CONTROL_STAGED), None, None, None, None),
    );
    assert_eq!(staged_events.len(), 1);

    // While hold is active, drain_unlocked must leave the item pending and disk unchanged.
    let drained_while_locked = fx.state.control.drain_unlocked(&fx.state).await;
    assert_eq!(drained_while_locked, 0);
    assert_eq!(fx.state.control.snapshot_staged().len(), 1);
    let during_disk: Value =
        serde_json::from_str(&fs::read_to_string(&fx.config_path).unwrap()).unwrap();
    assert_eq!(during_disk["default_model"], json!("alpha"));

    // Release hold and verify reactive drain via spawn_idle_worker + event bus.
    let worker = fx.state.control.spawn_idle_worker(fx.state.clone());
    fx.state
        .task_holds
        .release("hold-cfg-1")
        .await
        .expect("release hold");
    fx.state.scheduler.release_task_hold("hold-cfg-1");
    fx.state.events.emit(
        crate::events::TASK_HOLD_RELEASED,
        json!({"task": "hold-cfg-1"}),
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !fx.state.control.snapshot_staged().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for idle worker to apply staged config write"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    worker.abort();

    // Verify config.json on disk updated, backup created, live state.config reloaded,
    // outcomes recorded, and CONTROL_STAGED_APPLIED emitted.
    let after_disk: Value =
        serde_json::from_str(&fs::read_to_string(&fx.config_path).unwrap()).unwrap();
    assert_eq!(after_disk["default_model"], json!("beta"));
    assert_eq!(after_disk["threads"], json!(8));
    assert_eq!(after_disk["schema_version"], json!(1));

    {
        let live_cfg = fx.state.config.read().unwrap();
        assert_eq!(live_cfg.default_model.as_deref(), Some("beta"));
        assert_eq!(live_cfg.threads, Some(8));
    }

    let outcomes = fx.state.control.recent_outcomes();
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].ok, "outcome error: {:?}", outcomes[0].error);
    assert_eq!(outcomes[0].id, staged.id);

    let applied_events = fx.state.events.replay_since(
        0,
        &EventFilter::from_query(Some(CONTROL_STAGED_APPLIED), None, None, None, None),
    );
    assert_eq!(applied_events.len(), 1);

    let seen = crate::setup::options::load_seen_options(&fx.dir, &after_disk);
    assert!(seen.contains("secret_guard"));
    let answers = crate::setup::preferences::load_answers(&fx.dir);
    assert!(answers.answered.contains("cloud_fallback"));
}

#[tokio::test]
async fn dashboard_ws_snapshot_includes_control_locks_and_staged_items() {
    let fx = build_fixture("ws-snap");

    // Hold slot1 and enqueue a staged item so both locks and staged arrays are populated.
    fx.state
        .scheduler
        .claim_idle_slots("ws-hold-1", Some(&["slot1".to_string()]), true)
        .expect("claim slot1");
    fx.state
        .task_holds
        .bind(
            "ws-hold-1",
            "slot1",
            "alpha",
            &TaskRequest {
                id: "ws-hold-1".to_string(),
                pid: Some(std::process::id()),
                steps_declared: None,
                step: None,
            },
        )
        .await
        .expect("bind hold");

    let item = fx.state.control.enqueue(
        &fx.state,
        "Remove unused model beta".to_string(),
        vec![LockScope::Model("alpha".to_string())],
        false,
        StagedAction::ModelRemove {
            models: vec!["beta".to_string()],
        },
    );

    let raw = crate::dashboard_ws::snapshot(
        &fx.state,
        crate::dashboard_ws::live_payload(&fx.state, false),
    )
    .await;
    let snap: Value = serde_json::from_str(&raw).expect("parse snapshot json");

    // Existing top-level keys remain intact.
    for key in [
        "type",
        "health",
        "slots",
        "model_details",
        "queue",
        "host",
        "nodes",
        "holds",
        "task_queue",
        "usage",
        "live",
        "resources",
        "control",
    ] {
        assert!(
            snap.get(key).is_some(),
            "missing top-level key '{key}' in dashboard_ws::snapshot"
        );
    }

    let control = &snap["control"];
    assert_eq!(control["restart_required"], json!(false));
    assert!(control["recent"].as_array().is_some_and(Vec::is_empty));

    let locks = control["locks"].as_array().expect("control.locks array");
    assert!(
        locks
            .iter()
            .any(|l| l["scope"] == "slot" && l["target"] == "slot1"),
        "expected slot1 lock in control.locks, got {locks:?}"
    );
    assert!(
        locks.iter().any(|l| l["scope"] == "global"),
        "expected global lock in control.locks, got {locks:?}"
    );

    let staged = control["staged"].as_array().expect("control.staged array");
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0]["id"], json!(item.id));
    assert_eq!(staged[0]["kind"], json!("model_remove"));
    assert_eq!(staged[0]["summary"], json!("Remove unused model beta"));
}

#[tokio::test]
async fn staged_cancel_backup_restore_model_remove_and_restart_flag() {
    let fx = build_fixture("actions");

    // 1. Cancel removes pending item and returns false if already absent.
    let to_cancel = fx.state.control.enqueue(
        &fx.state,
        "Cancel me".to_string(),
        vec![LockScope::Global],
        false,
        StagedAction::ModelRemove {
            models: vec!["beta".to_string()],
        },
    );
    assert!(fx.state.control.cancel(&fx.state, &to_cancel.id));
    assert!(!fx.state.control.cancel(&fx.state, &to_cancel.id));
    assert!(fx.state.control.snapshot_staged().is_empty());

    // 2. ModelRemove removes "beta", creates a .locaility-bak- backup, reloads live config,
    //    and propagates restart_needed -> restart_pending().
    let _rm = fx.state.control.enqueue(
        &fx.state,
        "Remove beta and mark restart".to_string(),
        vec![LockScope::Model("beta".to_string())],
        true,
        StagedAction::ModelRemove {
            models: vec!["beta".to_string()],
        },
    );
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 1);
    assert!(fx.state.control.restart_pending());
    assert!(
        !fx.state.config.read().unwrap().models.contains_key("beta"),
        "beta should be removed from live config"
    );

    let backup_name = fs::read_dir(&fx.dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .find(|n| n.starts_with("config.json.locaility-bak-"))
        .expect("backup file created");

    // 3. Path traversal in RestoreBackup must fail cleanly and emit CONTROL_STAGED_FAILED.
    let bad = fx.state.control.enqueue(
        &fx.state,
        "Bad backup path".to_string(),
        Vec::new(),
        false,
        StagedAction::RestoreBackup {
            backup_name: "../config.json.locaility-bak-evil".to_string(),
        },
    );
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 1);
    let bad_outcome = fx
        .state
        .control
        .recent_outcomes()
        .into_iter()
        .find(|o| o.id == bad.id)
        .expect("failed outcome recorded");
    assert!(!bad_outcome.ok);
    assert!(bad_outcome.error.is_some());

    // 4. Valid RestoreBackup restores beta into config.json and reloads live state.
    let _restore = fx.state.control.enqueue(
        &fx.state,
        format!("Restore {backup_name}"),
        vec![LockScope::Global],
        false,
        StagedAction::RestoreBackup { backup_name },
    );
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 1);
    assert!(
        fx.state.config.read().unwrap().models.contains_key("beta"),
        "beta should be restored in live config"
    );
}

#[tokio::test]
async fn restore_backup_propagates_reload_restart_needed_when_enqueued_false() {
    let fx = build_fixture("restore-restart");
    assert!(!fx.state.control.restart_pending());

    let mut altered: Value =
        serde_json::from_str(&fs::read_to_string(&fx.config_path).unwrap()).unwrap();
    altered["gateway"]["port"] = json!(19999);
    altered["slots"][0]["memory_gib"] = json!(24.0);
    let backup_name = "config.json.locaility-bak-20261230T000000Z";
    fs::write(
        fx.dir.join(backup_name),
        format!("{}\n", serde_json::to_string_pretty(&altered).unwrap()),
    )
    .expect("write altered backup");

    fx.state.control.enqueue(
        &fx.state,
        "Restore backup with changed port and slot budget".to_string(),
        vec![LockScope::Global],
        false,
        StagedAction::RestoreBackup {
            backup_name: backup_name.to_string(),
        },
    );
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 1);

    assert!(
        fx.state.control.restart_pending(),
        "reload_from_disk restart_needed diff must flip restart_pending() even when enqueued false"
    );
    let outcomes = fx.state.control.recent_outcomes();
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].ok);
    assert!(outcomes[0].restart_needed);

    let applied_events = fx.state.events.replay_since(
        0,
        &EventFilter::from_query(Some(CONTROL_STAGED_APPLIED), None, None, None, None),
    );
    assert_eq!(applied_events.len(), 1);
    assert_eq!(applied_events[0].detail["restart_needed"], json!(true));

    let raw = crate::dashboard_ws::snapshot(
        &fx.state,
        crate::dashboard_ws::live_payload(&fx.state, false),
    )
    .await;
    let snap: Value = serde_json::from_str(&raw).expect("parse snapshot json");
    assert_eq!(snap["control"]["restart_required"], json!(true));
}

#[test]
fn router_paths_hot_reload_and_discovery_requires_host_privilege() {
    assert_eq!(
        classify_config_path("router.enabled"),
        (MutabilityTier::HotReload, Vec::new())
    );
    assert_eq!(
        classify_config_path("router.cost_profile"),
        (MutabilityTier::HotReload, Vec::new())
    );
    assert_eq!(
        classify_config_path("router.discovery.trusted_hf_orgs"),
        (MutabilityTier::HotReload, Vec::new())
    );
    assert!(!crate::control::host_priv::is_host_privilege_config_path(
        "router.enabled"
    ));
    assert!(!crate::control::host_priv::is_host_privilege_config_path(
        "router.cost_profile"
    ));
    assert!(crate::control::host_priv::is_host_privilege_config_path(
        "router.discovery.trusted_hf_orgs"
    ));
    assert!(crate::control::host_priv::is_host_privilege_config_path(
        "router.discovery.allowed_mirror_hosts"
    ));
}
