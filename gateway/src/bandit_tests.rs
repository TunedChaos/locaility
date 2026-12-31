// gateway/src/bandit_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic fixed-seed unit and integration tests for `crate::bandit` and
//! `crate::selector::select_model_with_bandit` 4-tier failover.

use std::path::Path;

use rusqlite::params;
use serde_json::json;

use super::{
    sample_beta, try_select_feasible, ArmPlacement, BanditOutcome, FeasibleArm, SeededRng,
};
use crate::config::{Config, CostProfile};
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{apply_task_outcome, open_readwrite, seed_prior_if_absent};
use crate::scorecard::{ModelScorecard, RoutingSource, ScorecardKey, TaskOutcome};
use crate::selector::{select_model_with_bandit, BanditContext, PickRequest, SlotSnapshot, Tier};

fn base_slots() -> Vec<SlotSnapshot> {
    vec![SlotSnapshot {
        name: "gpu0".into(),
        memory_gib: 24.0,
        model: None,
        ready: false,
        device: "gpu".into(),
        node: "local".into(),
        in_flight: 0,
        max_concurrency: 1,
        node_healthy: true,
        node_tags: Vec::new(),
    }]
}

fn bctx(dir: &Path, seed: Option<u64>) -> BanditContext {
    BanditContext {
        state_dir: Some(dir.to_path_buf()),
        input_tokens: None,
        rng_seed: seed,
        remote_fingerprints: None,
    }
}

fn two_model_config(state_dir: &Path, enabled: bool, profile: &str) -> Config {
    let val = json!({
        "runtime": "static",
        "router": {
            "enabled": enabled,
            "cost_profile": profile,
            "exploration_max_tier": "medium",
            "exploration_budget_ratio": 0.0,
            "min_bypass_samples": 5
        },
        "gateway": {
            "cloud_input_usd_per_1m": 3.0,
            "cloud_output_usd_per_1m": 15.0
        },
        "slots": [
            {"name": "gpu0", "device": "gpu", "memory_gib": 24.0}
        ],
        "models": {
            "hyped-baseline": {
                "tier": "large",
                "memory_gib": 20.0,
                "size_gib": 18.0,
                "context": 32768,
                "capabilities": ["code", "coding"]
            },
            "lean-challenger": {
                "tier": "large",
                "memory_gib": 12.0,
                "size_gib": 10.0,
                "context": 32768,
                "capabilities": ["code", "coding"]
            },
            "giant-infeasible": {
                "tier": "large",
                "memory_gib": 48.0,
                "size_gib": 44.0,
                "context": 65536,
                "capabilities": ["code", "coding"]
            }
        }
    });
    let mut cfg = Config::from_value(&val).unwrap();
    cfg.source_path = Some(state_dir.join("config.json"));
    cfg
}

#[test]
fn marsaglia_tsang_beta_sampler_matches_analytical_moments_and_rejects_bad_params() {
    let mut rng = SeededRng::new(0xDEAD_BEEF_CAFE_2026);
    assert!(sample_beta(&mut rng, 0.0, 2.0).is_none());
    assert!(sample_beta(&mut rng, 2.0, -1.0).is_none());
    assert!(sample_beta(&mut rng, f64::NAN, 2.0).is_none());
    assert!(sample_beta(&mut rng, 2.0, f64::INFINITY).is_none());

    for (a, b) in [(0.4, 0.6), (2.5, 2.5), (12.0, 4.0)] {
        let n = 4_000;
        let mut sum = 0.0;
        for _ in 0..n {
            let p = sample_beta(&mut rng, a, b).unwrap();
            assert!((0.0..=1.0).contains(&p));
            sum += p;
        }
        let emp_mean = sum / (n as f64);
        let true_mean = a / (a + b);
        assert!(
            (emp_mean - true_mean).abs() < 0.025,
            "Beta({a},{b}) mean {emp_mean} drifted from {true_mean}"
        );
    }
}

#[test]
fn seeded_beta_convergence_challenger_overtakes_overhyped_baseline_and_never_picks_infeasible() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-bandit-converge");
    let slots = base_slots();
    let cfg = two_model_config(&dir, true, "balanced");
    let fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();

    seed_prior_if_absent(
        &conn,
        &ModelScorecard::weak_prior_from_score(
            ScorecardKey::new("local", &fp, "hyped-baseline", Tier::Large),
            0.88,
            5.0,
            "leaderboard",
            "2026-12-30T00:00:00Z",
        ),
    )
    .unwrap();
    seed_prior_if_absent(
        &conn,
        &ModelScorecard::weak_prior_from_score(
            ScorecardKey::new("local", &fp, "lean-challenger", Tier::Large),
            0.60,
            5.0,
            "leaderboard",
            "2026-12-30T00:00:00Z",
        ),
    )
    .unwrap();
    apply_task_outcome(
        &conn,
        &TaskOutcome {
            key: ScorecardKey::new("local", &fp, "giant-infeasible", Tier::Large),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(100.0),
            tok_s: Some(500.0),
            measured_wh: Some(0.01),
            is_bootstrap_seed: true,
            prior_source: None,
        },
        &cfg.router,
    )
    .unwrap();

    for _ in 0..8 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "hyped-baseline", Tier::Large),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(8000.0),
                tok_s: Some(22.0),
                measured_wh: Some(0.40),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "lean-challenger", Tier::Large),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(900.0),
                tok_s: Some(135.0),
                measured_wh: Some(0.04),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }

    let req = PickRequest {
        task: Some("coding".into()),
        tier: Some(Tier::Large),
        allow_swap: true,
        ..PickRequest::default()
    };
    let mut challenger_wins = 0usize;
    for seed in 1..=25_u64 {
        let pick = select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx(&dir, Some(seed)))
            .unwrap();
        assert_ne!(
            pick.model, "giant-infeasible",
            "infeasible 48 GiB model must never be sampled onto 24 GiB slot"
        );
        assert_eq!(pick.routing_source, Some(RoutingSource::BanditPrimary));
        assert_eq!(pick.cloud_bypass, Some(false));
        if pick.model == "lean-challenger" {
            challenger_wins += 1;
        }
    }
    assert!(
        challenger_wins >= 23,
        "expected cheaper/faster challenger to overtake hyped baseline (>=23/25), got {challenger_wins}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn warm_vram_swap_preference_missing_energy_fallback_and_mixed_unscored_prior() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-bandit-warm");
    let mut slots = base_slots();
    slots[0].model = Some("hyped-baseline".into());
    slots[0].ready = true;

    let mut cfg = two_model_config(&dir, true, "fastest");
    cfg.router.cost_profile = CostProfile::Fastest;
    let fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();

    for _ in 0..8 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "hyped-baseline", Tier::Large),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(1000.0),
                tok_s: Some(90.0),
                measured_wh: None,
                is_bootstrap_seed: true,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }

    let req = PickRequest {
        task: Some("coding".into()),
        tier: Some(Tier::Large),
        allow_swap: true,
        ..PickRequest::default()
    };
    let pick =
        select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx(&dir, Some(42))).unwrap();
    assert_eq!(pick.model, "hyped-baseline");
    assert!(!pick.would_swap);
    assert_eq!(pick.routing_source, Some(RoutingSource::BanditPrimary));
    assert!(pick.expected_cost_usd.unwrap().is_finite());

    // Mixed scored/unscored on Small tier: unscored sibling gets ephemeral (2.5, 2.5) prior.
    let small_cfg_val = json!({
        "runtime": "static",
        "router": {"enabled": true, "min_bypass_samples": 5},
        "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}],
        "models": {
            "bad-small": {"tier": "small", "memory_gib": 4.0, "capabilities": ["triage"]},
            "fresh-small": {"tier": "small", "memory_gib": 4.0, "capabilities": ["triage"]}
        }
    });
    let mut small_cfg = Config::from_value(&small_cfg_val).unwrap();
    small_cfg.source_path = Some(dir.join("config.json"));
    let small_slots = base_slots();
    let s_fp = local_hardware_fingerprint(&small_cfg, &small_slots);
    for _ in 0..6 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &s_fp, "bad-small", Tier::Small),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(2500.0),
                tok_s: Some(20.0),
                measured_wh: None,
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &small_cfg.router,
        )
        .unwrap();
    }
    let s_req = PickRequest {
        task: Some("triage".into()),
        tier: Some(Tier::Small),
        allow_swap: true,
        ..PickRequest::default()
    };
    let s_pick = select_model_with_bandit(
        &small_cfg,
        &small_slots,
        &|_| true,
        &s_req,
        &bctx(&dir, Some(7)),
    )
    .unwrap();
    assert_eq!(
        s_pick.model, "fresh-small",
        "unscored sibling with ephemeral (2.5, 2.5) prior must not be starved by bad-small"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn decoupled_cloud_bypass_requires_min_samples_and_uses_posterior_mean() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-bandit-bypass");
    let slots = base_slots();
    let val = json!({
        "runtime": "static",
        "router": {
            "enabled": true,
            "cost_profile": "balanced",
            "cloud_bypass_enabled": true,
            "min_bypass_samples": 5
        },
        "gateway": {
            "cloud_input_usd_per_1m": 3.0,
            "cloud_output_usd_per_1m": 15.0
        },
        "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}],
        "models": {
            "doomed-local": {"tier": "large", "memory_gib": 14.0, "capabilities": ["coding"]}
        }
    });
    let mut cfg = Config::from_value(&val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));
    let fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();

    for _ in 0..3 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "doomed-local", Tier::Large),
                local_passed: false,
                cloud_reviews: 2,
                escalated_to_cloud: true,
                latency_ms: Some(12_000.0),
                tok_s: Some(12.0),
                measured_wh: Some(0.8),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }
    let req = PickRequest {
        task: Some("coding".into()),
        tier: Some(Tier::Large),
        ..PickRequest::default()
    };
    let early_pick =
        select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx(&dir, Some(99))).unwrap();
    assert_eq!(early_pick.cloud_bypass, Some(false));
    assert_eq!(
        early_pick.routing_source,
        Some(RoutingSource::BanditPrimary)
    );

    for _ in 0..3 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "doomed-local", Tier::Large),
                local_passed: false,
                cloud_reviews: 2,
                escalated_to_cloud: true,
                latency_ms: Some(12_000.0),
                tok_s: Some(12.0),
                measured_wh: Some(0.8),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }
    let bypass_pick =
        select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx(&dir, Some(99))).unwrap();
    assert_eq!(bypass_pick.cloud_bypass, Some(true));
    assert_eq!(
        bypass_pick.routing_source,
        Some(RoutingSource::BanditCloudBypass)
    );
    assert!(bypass_pick.expected_cost_usd.unwrap() > bypass_pick.direct_cloud_cost_usd.unwrap());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_failover_trigger_degrades_cleanly_to_legacy_benchmark_selector() {
    let _env = crate::kit::test_env::lock_env();
    let slots = base_slots();
    let req = PickRequest {
        task: Some("coding".into()),
        ..PickRequest::default()
    };

    // 1. `fallback_disabled`: router.enabled = false.
    let dir_dis = unique_temp_dir("locaility-failover-dis");
    let cfg_dis = two_model_config(&dir_dis, false, "balanced");
    let p_dis =
        select_model_with_bandit(&cfg_dis, &slots, &|_| true, &req, &bctx(&dir_dis, None)).unwrap();
    assert_eq!(p_dis.routing_source, Some(RoutingSource::FallbackDisabled));

    // 2. `fallback_cold_start`: router.enabled = true, no locaility.db / no scorecard rows.
    let dir_cold = unique_temp_dir("locaility-failover-cold");
    let cfg_cold = two_model_config(&dir_cold, true, "balanced");
    let p_cold =
        select_model_with_bandit(&cfg_cold, &slots, &|_| true, &req, &bctx(&dir_cold, None))
            .unwrap();
    assert_eq!(
        p_cold.routing_source,
        Some(RoutingSource::FallbackColdStart)
    );
    assert_eq!(p_cold.model, p_dis.model);

    // 3. `fallback_stale_hardware`: scorecard exists only under an older fingerprint.
    let dir_stale = unique_temp_dir("locaility-failover-stale");
    let cfg_stale = two_model_config(&dir_stale, true, "balanced");
    let conn_stale = open_readwrite(&dir_stale).unwrap();
    apply_task_outcome(
        &conn_stale,
        &TaskOutcome {
            key: ScorecardKey::new("local", "fp_ancient_gpu", "hyped-baseline", Tier::Large),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(500.0),
            tok_s: Some(100.0),
            measured_wh: None,
            is_bootstrap_seed: true,
            prior_source: None,
        },
        &cfg_stale.router,
    )
    .unwrap();
    let p_stale =
        select_model_with_bandit(&cfg_stale, &slots, &|_| true, &req, &bctx(&dir_stale, None))
            .unwrap();
    assert_eq!(
        p_stale.routing_source,
        Some(RoutingSource::FallbackStaleHardware)
    );
    assert_eq!(p_stale.model, p_dis.model);

    // 4. `fallback_invalid_posterior`: alpha <= 0.0 in SQLite.
    let fp_cur = local_hardware_fingerprint(&cfg_stale, &slots);
    conn_stale
        .execute(
            "INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, updated_at)
             VALUES ('local', ?1, 'lean-challenger', 'large', 0.0, 2.5, '2026-12-30T00:00:00Z')",
            params![fp_cur],
        )
        .unwrap();
    let p_bad =
        select_model_with_bandit(&cfg_stale, &slots, &|_| true, &req, &bctx(&dir_stale, None))
            .unwrap();
    assert_eq!(
        p_bad.routing_source,
        Some(RoutingSource::FallbackInvalidPosterior)
    );
    assert_eq!(p_bad.model, p_dis.model);

    // 5. `fallback_store_error`: `locaility.db` is corrupt.
    let dir_err = unique_temp_dir("locaility-failover-err");
    std::fs::write(dir_err.join("locaility.db"), b"NOT-A-VALID-SQLITE-HEADER").unwrap();
    let cfg_err = two_model_config(&dir_err, true, "balanced");
    let p_err =
        select_model_with_bandit(&cfg_err, &slots, &|_| true, &req, &bctx(&dir_err, None)).unwrap();
    assert_eq!(
        p_err.routing_source,
        Some(RoutingSource::FallbackStoreError)
    );
    assert_eq!(p_err.model, p_dis.model);

    let _ = std::fs::remove_dir_all(&dir_dis);
    let _ = std::fs::remove_dir_all(&dir_cold);
    let _ = std::fs::remove_dir_all(&dir_stale);
    let _ = std::fs::remove_dir_all(&dir_err);
}

#[test]
fn multinode_bandit_routes_to_synced_remote_worker_and_preserves_coordinator_escalations() {
    use crate::scorecard::store::{list_for_node_fingerprint, merge_remote_worker_summaries};
    use crate::scorecard::TierScorecardSummary;
    use std::collections::BTreeMap;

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

    // Local model has mediocre pass rate (50%).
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

    // Remote worker reports strong empirical scorecard via /health summary sync.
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

    // Coordinator now observes 4 cloud escalations on worker-fast, then worker re-syncs
    // its local telemetry. Coordinator escalations and beta penalty must stay authoritative!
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
    // Immature weak priors (total_runs = 0): fast-lean is quicker but less certain.
    for (model, a, b) in [("fast-lean", 3.6, 1.4), ("slow-reliable", 4.4, 0.6)] {
        conn.execute("INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, updated_at)
             VALUES ('local', ?1, ?2, 'large', ?3, ?4, '2026-12-30T00:00:00Z')", params![fp, model, a, b]).unwrap();
    }
    // Mature, energy-heavy anchor keeps exploration restricted yet never wins on cost.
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
