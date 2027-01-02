// crates/locaility-server/src/scheduler/placement_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for dynamic per-task model placement and lease tracking (issue #48).

use super::*;

fn test_cfg() -> Config {
    let mut cfg = Config::default();
    cfg.models.insert(
        "coder-32b".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 18.0,
            size_gib: Some(18.0),
            source: Some("hf:org/coder-32b".into()),
            capabilities: vec!["coding".into(), "reasoning".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "helper-4b".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 3.0,
            size_gib: Some(3.0),
            source: Some("hf:org/helper-4b".into()),
            capabilities: vec!["triage".into(), "review".into()],
            ..ModelSpec::default()
        },
    );
    cfg
}

fn slot(name: &str, node: &str, device: &str, mem: f64, model: Option<&str>) -> SlotSnapshot {
    SlotSnapshot {
        name: name.into(),
        node: node.into(),
        device: device.into(),
        memory_gib: mem,
        model: model.map(str::to_string),
        ready: model.is_some(),
        node_healthy: true,
        ..SlotSnapshot::default()
    }
}

#[test]
fn single_device_splits_heavy_gpu_and_light_cpu() {
    let cfg = test_cfg();
    let slots = vec![
        slot("gpu0", "local", "gpu", 24.0, Some("coder-32b")),
        slot("cpu0", "local", "cpu", 16.0, None),
    ];
    let req = PlacementRequest {
        subtasks: vec![
            SubtaskSpec {
                id: "t1".into(),
                role: "coding".into(),
                model: Some("coder-32b".into()),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "t2".into(),
                role: "helper".into(),
                model: Some("helper-4b".into()),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &[], &req).unwrap();
    assert_eq!(plan.mode, "single-device");
    assert_eq!(plan.split_strategy, "gpu-cpu-split");
    assert_eq!(plan.parallel_slots_used, 2);
    assert_eq!(plan.assignments[0].device, "gpu");
    assert_eq!(plan.assignments[0].action, PlacementAction::ReuseWarm);
    assert_eq!(plan.assignments[1].device, "cpu");
    assert_eq!(plan.assignments[1].action, PlacementAction::LoadEmpty);
}

#[test]
fn multi_node_plans_lan_staging_when_installed_on_peer() {
    let cfg = test_cfg();
    let slots = vec![
        slot("gpu0", "local", "gpu", 24.0, Some("coder-32b")),
        slot("w-cpu0", "worker-a", "cpu", 16.0, None),
    ];
    let nodes = vec![
        NodeProfile {
            name: "local".into(),
            healthy: true,
            enabled: true,
            disk_free_gib: 200.0,
            disk_reserve_gib: 20.0,
            installed_models: vec![
                ModelInventoryEntry {
                    name: "coder-32b".into(),
                    installed: true,
                    size_gib: 18.0,
                    memory_gib: 18.0,
                    checksum_sha256: Some("abc123".into()),
                },
                ModelInventoryEntry {
                    name: "helper-4b".into(),
                    installed: true,
                    size_gib: 3.0,
                    memory_gib: 3.0,
                    checksum_sha256: Some("def456".into()),
                },
            ],
            ..NodeProfile::default()
        },
        NodeProfile {
            name: "worker-a".into(),
            healthy: true,
            enabled: true,
            disk_free_gib: 80.0,
            disk_reserve_gib: 10.0,
            installed_models: vec![],
            ..NodeProfile::default()
        },
    ];
    let req = PlacementRequest {
        allow_lan_stage: true,
        subtasks: vec![
            SubtaskSpec {
                id: "t1".into(),
                role: "coding".into(),
                model: Some("coder-32b".into()),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "t2".into(),
                role: "triage".into(),
                model: Some("helper-4b".into()),
                preferred_node: Some("worker-a".into()),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &nodes, &req).unwrap();
    assert_eq!(plan.mode, "multi-node");
    assert_eq!(plan.split_strategy, "multi-node-split");
    assert_eq!(plan.staging_actions.len(), 1);
    assert_eq!(plan.staging_actions[0].source_node, "local");
    assert_eq!(plan.staging_actions[0].target_node, "worker-a");
    assert!(plan.download_approvals_required.is_empty());
}

#[test]
fn missing_cluster_model_requires_user_download_approval() {
    let cfg = test_cfg();
    let slots = vec![slot("gpu0", "local", "gpu", 24.0, None)];
    let nodes = vec![NodeProfile {
        name: "local".into(),
        healthy: true,
        enabled: true,
        disk_free_gib: 120.0,
        disk_reserve_gib: 20.0,
        installed_models: vec![ModelInventoryEntry {
            name: "helper-4b".into(),
            installed: true,
            size_gib: 3.0,
            memory_gib: 3.0,
            checksum_sha256: None,
        }],
        ..NodeProfile::default()
    }];
    let req = PlacementRequest {
        allow_lan_stage: true,
        subtasks: vec![SubtaskSpec {
            id: "t1".into(),
            role: "coding".into(),
            model: Some("coder-32b".into()),
            ..SubtaskSpec::default()
        }],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &nodes, &req).unwrap();
    assert_eq!(
        plan.assignments[0].action,
        PlacementAction::ApprovalRequired
    );
    assert_eq!(plan.download_approvals_required.len(), 1);
    assert!(plan.download_approvals_required[0].requires_user_approval);
}

#[test]
fn validates_bad_overrides_and_tracks_lease_expiry() {
    let cfg = test_cfg();
    let slots = vec![slot("gpu0", "local", "gpu", 24.0, Some("coder-32b"))];
    let req = PlacementRequest {
        overrides: Some(PlacementOverrides {
            max_parallel: Some(0),
            ..PlacementOverrides::default()
        }),
        subtasks: vec![SubtaskSpec {
            id: "t1".into(),
            role: "coding".into(),
            model: Some("coder-32b".into()),
            preferred_node: Some("ghost-node".into()),
            preferred_device: Some("tpu".into()),
            ..SubtaskSpec::default()
        }],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &[], &req).unwrap();
    assert!(plan.override_warnings.len() >= 3);

    let tracker = PlacementLeaseTracker::new();
    let lease = tracker.record("task-1", "cpu0", "local", None, "helper-4b", Some(10));
    assert!(tracker.expired_leases(lease.expires_at_ms - 1).is_empty());
    let expired = tracker.expired_leases(lease.expires_at_ms + 1);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, "task-1");
}

#[test]
fn asymmetric_fleet_splits_auto_large_and_small_without_warm_collapse() {
    let cfg = test_cfg();
    let slots = vec![
        slot("slot1", "local", "gpu", 24.0, Some("coder-32b")),
        slot("slot-w1", "worker-a", "gpu", 6.0, Some("helper-4b")),
    ];
    // Even if the small subtask is listed FIRST, most-constrained-first ordering
    // places the large subtask on local and the small subtask on worker-a in parallel.
    let req = PlacementRequest {
        task_id: Some("batch-42".into()),
        subtasks: vec![
            SubtaskSpec {
                id: "docs-check".into(),
                role: "triage".into(),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "core-impl".into(),
                role: "coding".into(),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &[], &req).unwrap();
    assert_eq!(plan.mode, "multi-node");
    assert_eq!(plan.split_strategy, "multi-node-split");
    assert_eq!(plan.parallel_slots_used, 2);
    assert!(plan.estimated_speedup > 1.3);
    // Original order preserved: docs-check first (worker-a), core-impl second (local).
    assert_eq!(plan.assignments[0].subtask_id, "docs-check");
    assert_eq!(plan.assignments[0].node, "worker-a");
    assert_eq!(plan.assignments[0].model, "helper-4b");
    assert_eq!(
        plan.assignments[0].task_id.as_deref(),
        Some("batch-42:docs-check")
    );
    assert_eq!(plan.assignments[1].subtask_id, "core-impl");
    assert_eq!(plan.assignments[1].node, "local");
    assert_eq!(plan.assignments[1].model, "coder-32b");
    assert_eq!(
        plan.assignments[1].task_id.as_deref(),
        Some("batch-42:core-impl")
    );
}

#[test]
fn asymmetric_fleet_enforces_tier_floor_and_queues_on_capable_node() {
    let cfg = test_cfg();
    let slots = vec![
        slot("slot1", "local", "gpu", 24.0, Some("coder-32b")),
        slot("slot-w1", "worker-a", "gpu", 6.0, Some("helper-4b")),
    ];
    // Two large coding tasks: worker-a (6 GiB, small) cannot meet large tier floor,
    // so both route to local (coder-32b) instead of downgrading task 2 onto helper-4b.
    let req = PlacementRequest {
        subtasks: vec![
            SubtaskSpec {
                id: "mod-a".into(),
                role: "coding".into(),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "mod-b".into(),
                role: "reasoning".into(),
                parallelizable: true,
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &[], &req).unwrap();
    assert_eq!(plan.parallel_slots_used, 1);
    assert_eq!(plan.assignments[0].node, "local");
    assert_eq!(plan.assignments[0].model, "coder-32b");
    assert_eq!(plan.assignments[1].node, "local");
    assert_eq!(plan.assignments[1].model, "coder-32b");
    assert!(plan.assignments[1].estimated_total_s > plan.assignments[0].estimated_total_s);

    // Adding a second large-capable remote node (worker-b, 24 GiB) automatically fans out!
    let expanded_slots = vec![
        slot("slot1", "local", "gpu", 24.0, Some("coder-32b")),
        slot("slot-w1", "worker-a", "gpu", 6.0, Some("helper-4b")),
        slot("slot-w2", "worker-b", "gpu", 24.0, Some("coder-32b")),
    ];
    let plan_expanded = compute_placement(&cfg, &expanded_slots, &[], &req).unwrap();
    assert_eq!(plan_expanded.split_strategy, "multi-node-split");
    assert_eq!(plan_expanded.parallel_slots_used, 2);
    let nodes: BTreeSet<&str> = plan_expanded
        .assignments
        .iter()
        .map(|a| a.node.as_str())
        .collect();
    assert!(nodes.contains("local") && nodes.contains("worker-b"));
    assert!(!nodes.contains("worker-a"));
}

#[test]
fn five_node_heterogeneous_fleet_water_fills_six_subtasks() {
    let mut cfg = test_cfg();
    cfg.models.insert(
        "mid-14b".into(),
        ModelSpec {
            tier: Some("medium".into()),
            memory_gib: 10.0,
            size_gib: Some(10.0),
            source: Some("hf:org/mid-14b".into()),
            capabilities: vec!["writing".into(), "docs".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![
        slot("s-local", "local", "gpu", 24.0, Some("coder-32b")),
        slot("s-wa", "worker-a", "gpu", 24.0, Some("coder-32b")),
        slot("s-wb", "worker-b", "gpu", 12.0, Some("mid-14b")),
        slot("s-wc", "worker-c", "gpu", 12.0, Some("mid-14b")),
        slot("s-wd", "worker-d", "gpu", 6.0, Some("helper-4b")),
    ];
    let req = PlacementRequest {
        subtasks: vec![
            SubtaskSpec {
                id: "s1".into(),
                role: "triage".into(),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "l1".into(),
                role: "coding".into(),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "m1".into(),
                role: "docs".into(),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "l2".into(),
                role: "reasoning".into(),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "m2".into(),
                role: "writing".into(),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "l3".into(),
                role: "coding".into(),
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let plan = compute_placement(&cfg, &slots, &[], &req).unwrap();
    // All 5 distinct nodes participate concurrently for the first 5 tier-matched tasks,
    // and the 3rd large task (l3) water-fills onto one of the 2 large nodes (local or worker-a).
    assert_eq!(plan.parallel_slots_used, 5);
    assert_eq!(plan.assignments[0].node, "worker-d"); // s1 -> small node
    assert!(matches!(
        plan.assignments[1].node.as_str(),
        "local" | "worker-a"
    ));
    assert!(matches!(
        plan.assignments[2].node.as_str(),
        "worker-b" | "worker-c"
    ));
    assert!(matches!(
        plan.assignments[3].node.as_str(),
        "local" | "worker-a"
    ));
    assert_ne!(plan.assignments[1].node, plan.assignments[3].node);
    assert!(matches!(
        plan.assignments[4].node.as_str(),
        "worker-b" | "worker-c"
    ));
    assert_ne!(plan.assignments[2].node, plan.assignments[4].node);
    assert!(matches!(
        plan.assignments[5].node.as_str(),
        "local" | "worker-a"
    ));
}

#[test]
fn compute_placement_prefers_gpu_and_cpu_over_nvme_and_honors_preferred_slot() {
    let cfg = Config::from_value(&serde_json::json!({
        "runtime": "llamacpp",
        "models": {
            "m-small": {"source": "org/m-small:Q8_0", "size_gib": 0.6, "memory_gib": 2.6, "tier": "small", "roles": ["triage"]},
            "m-large": {"source": "org/m-large:Q4_K_M", "size_gib": 15.4, "memory_gib": 18.0, "tier": "large", "roles": ["code"]}
        }
    }))
    .unwrap();
    let slots = vec![
        SlotSnapshot {
            name: "local-nvme".into(),
            node: "local".into(),
            device: "nvme".into(),
            memory_gib: 20.4,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "local-cpu".into(),
            node: "local".into(),
            device: "cpu".into(),
            memory_gib: 25.7,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 20.4,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
    ];

    // 1. Unpinned parallel batch: large code -> slot1 (gpu), small triage -> local-cpu (cpu), NEVER local-nvme!
    let unpinned_req = PlacementRequest {
        subtasks: vec![
            SubtaskSpec {
                id: "code-1".into(),
                role: "code".into(),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "triage-1".into(),
                role: "triage".into(),
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let unpinned = compute_placement(&cfg, &slots, &[], &unpinned_req).unwrap();
    assert_eq!(unpinned.assignments[0].slot, "slot1");
    assert_eq!(unpinned.assignments[1].slot, "local-cpu");

    // 2. Explicit preferred_slot pins must bind exact slots without spilling onto local-nvme.
    let pinned_req = PlacementRequest {
        subtasks: vec![
            SubtaskSpec {
                id: "pin-cpu".into(),
                role: "triage".into(),
                model: Some("m-small".into()),
                preferred_node: Some("local".into()),
                preferred_slot: Some("local-cpu".into()),
                ..SubtaskSpec::default()
            },
            SubtaskSpec {
                id: "pin-gpu".into(),
                role: "triage".into(),
                model: Some("m-small".into()),
                preferred_node: Some("local".into()),
                preferred_slot: Some("slot1".into()),
                ..SubtaskSpec::default()
            },
        ],
        ..PlacementRequest::default()
    };
    let pinned = compute_placement(&cfg, &slots, &[], &pinned_req).unwrap();
    assert_eq!(pinned.assignments[0].slot, "local-cpu");
    assert_eq!(pinned.assignments[1].slot, "slot1");
}
