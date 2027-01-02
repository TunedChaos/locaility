// crates/locaility-server/src/control/staged_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dashboard WebSocket control snapshot, staged cancel/backup-restore/remove,
//! restart flag propagation, and router host-privilege path tests.

use super::*;

#[tokio::test]
async fn dashboard_ws_snapshot_includes_control_locks_and_staged_items() {
    let fx = build_fixture("ws-snap");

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
