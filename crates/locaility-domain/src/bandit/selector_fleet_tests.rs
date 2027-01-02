// crates/locaility-domain/src/bandit/selector_fleet_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node health, busy reuse, pin enforcement, deterministic tie-breaking,
//! and disk-offload fallback tests for `crate::selector`.

use super::{app_test_env, base_cfg, mk_spec, select_model, Config, PickRequest, SlotSnapshot};

#[test]
fn busy_single_slot_reuses_warm_model_without_thrashing() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        node: "local".into(),
        memory_gib: 20.4,
        model: Some("qwen4".into()),
        ready: true,
        in_flight: 1,
        max_concurrency: 1,
        ..SlotSnapshot::default()
    }];
    let reuse = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(reuse.model, "qwen4");
    assert_eq!(reuse.node.as_deref(), Some("local"));
    assert_eq!(reuse.slot.as_deref(), Some("slot1"));
    assert_eq!(reuse.in_flight, 1);
    assert_eq!(reuse.max_concurrency, 1);
    assert!(reuse.busy);
    assert!(!reuse.parallel_ready);
    assert!(!reuse.would_swap);
}

#[test]
fn unhealthy_node_is_excluded_when_healthy_candidate_exists() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = base_cfg();
    let mut pinned_worker = mk_spec("org/Worker-32B-GGUF:Q4_K_M", 18.0, &["code"]);
    pinned_worker.pin = Some(serde_json::json!("node:worker-down"));
    cfg.models.insert("worker-32b".into(), pinned_worker);

    let slots = vec![
        SlotSnapshot {
            name: "slot-w".into(),
            node: "worker-down".into(),
            memory_gib: 24.0,
            model: Some("worker-32b".into()),
            ready: true,
            node_healthy: false,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
            node_healthy: true,
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick.model, "qwen4");
    assert_eq!(pick.node.as_deref(), Some("local"));
    assert_eq!(pick.slot.as_deref(), Some("slot1"));
    assert!(pick.parallel_ready);
}

#[test]
fn model_pins_slot_node_and_tag_are_strictly_enforced() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = Config::default();
    let mut tagged = mk_spec("org/Tagged-7B-GGUF:Q4_K_M", 5.0, &["triage"]);
    tagged.pin = Some(serde_json::json!("tag:fast-pool"));
    cfg.models.insert("tagged-7b".into(), tagged);

    let mut local_only = mk_spec("org/Local-7B-GGUF:Q4_K_M", 5.0, &["triage"]);
    local_only.pin = Some(serde_json::json!("node:local"));
    cfg.models.insert("local-7b".into(), local_only);

    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            memory_gib: 16.0,
            model: Some("local-7b".into()),
            ready: true,
            in_flight: 1,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            node: "worker-fast".into(),
            memory_gib: 16.0,
            model: None,
            ready: false,
            node_tags: vec!["fast-pool".into()],
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick.model, "tagged-7b");
    assert_eq!(pick.node.as_deref(), Some("worker-fast"));
    assert_eq!(pick.slot.as_deref(), Some("slot2"));

    let mut unreachable_cfg = Config::default();
    let mut impossible = mk_spec("org/Impossible-7B-GGUF:Q4_K_M", 5.0, &["triage"]);
    impossible.pin = Some(serde_json::json!("slot-missing"));
    unreachable_cfg
        .models
        .insert("impossible".into(), impossible);
    assert!(select_model(
        &unreachable_cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .is_err());
}

#[test]
fn selection_tie_breaking_and_json_shape_are_deterministic() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = Config::default();
    cfg.models.insert(
        "m-alpha".into(),
        mk_spec("org/Alpha-7B-GGUF:Q4_K_M", 5.0, &["triage"]),
    );
    cfg.models.insert(
        "m-beta".into(),
        mk_spec("org/Beta-7B-GGUF:Q4_K_M", 5.0, &["triage"]),
    );
    let slots = vec![
        SlotSnapshot {
            name: "slot-b".into(),
            node: "worker-b".into(),
            memory_gib: 12.0,
            model: Some("m-beta".into()),
            ready: true,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot-a".into(),
            node: "worker-a".into(),
            memory_gib: 12.0,
            model: Some("m-alpha".into()),
            ready: true,
            ..SlotSnapshot::default()
        },
    ];
    let req = PickRequest {
        task: Some("triage".into()),
        ..PickRequest::default()
    };
    let p1 = select_model(&cfg, &slots, &|_| true, &req).unwrap();
    let p2 = select_model(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(p1.model, "m-alpha");
    assert_eq!(p1.slot.as_deref(), Some("slot-a"));
    assert_eq!(p1.node.as_deref(), Some("worker-a"));
    assert_eq!(
        serde_json::to_value(&p1).unwrap(),
        serde_json::to_value(&p2).unwrap()
    );
    let json = serde_json::to_value(&p1).unwrap();
    for key in [
        "model",
        "tier",
        "loaded_slot",
        "would_swap",
        "reason",
        "node",
        "slot",
        "in_flight",
        "max_concurrency",
        "busy",
        "parallel_ready",
    ] {
        assert!(json.get(key).is_some(), "missing key {key}: {json}");
    }
}

#[test]
fn disk_offload_models_are_skipped_by_auto_pick_unless_sole_option() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = Config::default();
    cfg.models.insert(
        "resident-14b".into(),
        mk_spec("org/Coder-14B-GGUF:Q4_K_M", 10.0, &["coding"]),
    );
    let mut offload = mk_spec("org/Huge-70B-GGUF:Q4_K_M", 45.0, &["coding"]);
    offload.allow_disk_offload = true;
    cfg.models.insert("offload-70b".into(), offload.clone());
    let slots = vec![SlotSnapshot {
        name: "gpu0".into(),
        memory_gib: 16.0,
        ..SlotSnapshot::default()
    }];
    let req = PickRequest {
        task: Some("coding".into()),
        ..PickRequest::default()
    };
    let picked = select_model(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(picked.model, "resident-14b");

    let mut only_offload = Config::default();
    only_offload.models.insert("offload-70b".into(), offload);
    let fallback = select_model(&only_offload, &slots, &|_| true, &req).unwrap();
    assert_eq!(fallback.model, "offload-70b");
}
