// crates/locaility-domain/src/bandit/bandit_fleet_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node worker summary sync and `CostProfile` preference tests for `crate::bandit`.

use std::collections::BTreeMap;

use rusqlite::params;
use serde_json::json;

use super::{
    apply_task_outcome, base_slots, bctx, local_hardware_fingerprint, open_readwrite,
    select_model_with_bandit, try_select_feasible, unique_temp_dir, ArmPlacement, BanditContext,
    BanditOutcome, Config, CostProfile, FeasibleArm, PickRequest, RoutingSource, ScorecardKey,
    SlotSnapshot, TaskOutcome, Tier,
};
use crate::scorecard::store::{list_for_node_fingerprint, merge_remote_worker_summaries};
use crate::scorecard::TierScorecardSummary;

#[test]
fn multinode_bandit_routes_to_synced_remote_worker_and_preserves_coordinator_escalations() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-bandit-multinode");
    let val = json!({
        "runtime": "static",
        "router": {
            "enabled": true,
            "cost_profile": "balanced",
            "exploration_max_tier": "medium",
            "exploration_budget_ratio": 0.0,
            "min_bypass_samples": 5
        },
        "gateway": {
            "cloud_input_usd_per_1m": 3.0,
            "cloud_output_usd_per_1m": 15.0
        },
        "slots": [
            {"name": "local-gpu0", "node": "local", "device": "gpu", "memory_gib": 24.0},
            {"name": "worker-gpu0", "node": "worker-1", "device": "gpu", "memory_gib": 24.0}
        ],
        "models": {
            "local-coder": {
                "tier": "large",
                "memory_gib": 14.0,
                "size_gib": 12.0,
                "context": 32768,
                "capabilities": ["code", "coding"]
            },
            "worker-fast": {
                "tier": "large",
                "memory_gib": 14.0,
                "size_gib": 12.0,
                "context": 32768,
                "capabilities": ["code", "coding"],
                "pin": {"node": "worker-1"}
            }
        }
    });
    let mut cfg = Config::from_value(&val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));
    let slots = vec![
        SlotSnapshot {
            name: "local-gpu0".into(),
            memory_gib: 24.0,
            model: Some("local-coder".into()),
            ready: true,
            device: "gpu".into(),
            node: "local".into(),
            in_flight: 0,
            max_concurrency: 1,
            node_healthy: true,
            node_tags: Vec::new(),
        },
        SlotSnapshot {
            name: "worker-gpu0".into(),
            memory_gib: 24.0,
            model: Some("worker-fast".into()),
            ready: true,
            device: "gpu".into(),
            node: "worker-1".into(),
            in_flight: 0,
            max_concurrency: 1,
            node_healthy: true,
            node_tags: Vec::new(),
        },
    ];

    let local_fp = local_hardware_fingerprint(&cfg, &slots);
    let worker_fp = "fp_worker1_rtx4090";
    let conn = open_readwrite(&dir).unwrap();

    for ok in [true, false, true, false, true, false] {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &local_fp, "local-coder", Tier::Large),
                local_passed: ok,
                cloud_reviews: u32::from(!ok),
                escalated_to_cloud: !ok,
                latency_ms: Some(1_600.0),
                tok_s: Some(50.0),
                measured_wh: Some(0.40),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }

    let worker_summaries = vec![TierScorecardSummary {
        task_tier: Tier::Large,
        model_id: "worker-fast".into(),
        alpha: 18.0,
        beta: 2.0,
        mean_p_success: 0.90,
        ewma_latency_ms: 350.0,
        ewma_tok_s: 160.0,
        ewma_wh: 0.18,
        ewma_cloud_reviews: 0.0,
        total_runs: 15,
        is_seeded: true,
    }];
    merge_remote_worker_summaries(&conn, "worker-1", worker_fp, &worker_summaries).unwrap();

    let mut remote_fps = BTreeMap::new();
    remote_fps.insert("worker-1".to_string(), worker_fp.to_string());
    let ctx = BanditContext {
        state_dir: Some(dir.clone()),
        input_tokens: Some(1_200),
        rng_seed: Some(0x2026_0002),
        remote_fingerprints: Some(remote_fps),
    };
    let req = PickRequest {
        task: Some("coding".into()),
        ..PickRequest::default()
    };

    let pick = select_model_with_bandit(&cfg, &slots, &|_| true, &req, &ctx).unwrap();
    assert_eq!(pick.routing_source, Some(RoutingSource::BanditPrimary));
    assert_eq!(pick.model, "worker-fast");
    assert_eq!(pick.node.as_deref(), Some("worker-1"));

    for _ in 0..4 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("worker-1", worker_fp, "worker-fast", Tier::Large),
                local_passed: false,
                cloud_reviews: 2,
                escalated_to_cloud: true,
                latency_ms: Some(400.0),
                tok_s: Some(155.0),
                measured_wh: Some(0.20),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }
    merge_remote_worker_summaries(
        &conn,
        "worker-1",
        worker_fp,
        &[TierScorecardSummary {
            ewma_latency_ms: 330.0,
            ewma_tok_s: 165.0,
            ewma_wh: 0.17,
            ..worker_summaries[0].clone()
        }],
    )
    .unwrap();

    let rows = list_for_node_fingerprint(&conn, "worker-1", worker_fp).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].escalations, 4);
    assert!(rows[0].ewma_cloud_reviews > 1.0);
    assert!((rows[0].ewma_tok_s - 165.0).abs() < 1e-6);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cost_profile_fastest_prefers_fast_lean_warm_model_cheapest_prefers_certain_slow() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-bandit-profile");
    let slots = base_slots();
    let mut cfg = Config::from_value(&json!({
        "runtime": "static",
        "router": {"enabled": true, "exploration_max_tier": "small", "exploration_budget_ratio": 0.0,
                   "min_bypass_samples": 5, "default_kwh_usd": 0.16},
        "gateway": {"cloud_input_usd_per_1m": 3.0, "cloud_output_usd_per_1m": 15.0},
        "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}]
    }))
    .unwrap();
    cfg.source_path = Some(dir.join("config.json"));
    let fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();
    for (model, a, b) in [("fast-lean", 3.6, 1.4), ("slow-reliable", 4.4, 0.6)] {
        conn.execute("INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, updated_at)
             VALUES ('local', ?1, ?2, 'large', ?3, ?4, '2026-12-30T00:00:00Z')", params![fp, model, a, b]).unwrap();
    }
    conn.execute("INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, ewma_tok_s, ewma_wh, total_runs, is_seeded, updated_at)
         VALUES ('local', ?1, 'anchor-heavy', 'large', 2.5, 2.5, 10.0, 500.0, 1, 1, '2026-12-30T00:00:00Z')", params![fp]).unwrap();
    let warm = |idx: usize, model: &'static str, tok_s: f64| FeasibleArm {
        cand_idx: idx,
        model_name: model,
        cap_score: 0,
        history_tok_s: Some(tok_s),
        history_ttft_ms: None,
        mem_gib: 12.0,
        slot: Some(&slots[0]),
        placement: ArmPlacement::WarmIdle,
    };
    let arms = [
        warm(0, "fast-lean", 200.0),
        warm(1, "slow-reliable", 50.0),
        warm(2, "anchor-heavy", 10.0),
    ];
    let ctx = bctx(&dir, Some(7));
    cfg.router.cost_profile = CostProfile::Fastest;
    let fast = match try_select_feasible(&cfg, &slots, &arms, Tier::Large, &ctx) {
        BanditOutcome::Selected(c) => c,
        other => panic!("expected a selection, got {other:?}"),
    };
    assert_eq!(
        fast.cand_idx, 0,
        "Fastest must prefer the faster lean model"
    );
    assert!(!fast.cloud_bypass);
    cfg.router.cost_profile = CostProfile::Cheapest;
    let cheap = match try_select_feasible(&cfg, &slots, &arms, Tier::Large, &ctx) {
        BanditOutcome::Selected(c) => c,
        other => panic!("expected a selection, got {other:?}"),
    };
    assert_eq!(
        cheap.cand_idx, 1,
        "Cheapest must prefer the more certain slower model"
    );
    assert!(!cheap.cloud_bypass);
    let _ = std::fs::remove_dir_all(&dir);
}
