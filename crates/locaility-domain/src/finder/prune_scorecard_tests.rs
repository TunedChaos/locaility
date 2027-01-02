// crates/locaility-domain/src/finder/prune_scorecard_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for tier-scoped, Pareto-aware, and multi-node scorecard pruning.

use std::collections::BTreeMap;
use std::fs;

use serde_json::{json, Value};

use super::*;
use crate::config::Config;
use crate::finder::prune::{cmd_prune, plan_prune_with_scorecards};
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{apply_task_outcome, open_readwrite};
use crate::scorecard::{ModelScorecard, ScorecardKey, TaskOutcome};
use crate::selector::Tier;

fn card(
    model: &str,
    tier: Tier,
    alpha: f64,
    beta: f64,
    runs: u64,
    escalations: u64,
    wh: f64,
) -> ModelScorecard {
    card_full(
        "local",
        "fp_t",
        model,
        tier,
        alpha,
        beta,
        95.0,
        runs,
        escalations,
        wh,
    )
}

#[allow(clippy::too_many_arguments)]
fn card_full(
    node: &str,
    fp: &str,
    model: &str,
    tier: Tier,
    alpha: f64,
    beta: f64,
    tok_s: f64,
    runs: u64,
    escalations: u64,
    wh: f64,
) -> ModelScorecard {
    ModelScorecard {
        key: ScorecardKey::new(node, fp, model, tier),
        alpha,
        beta,
        ewma_latency_ms: 800.0,
        ewma_tok_s: tok_s,
        ewma_wh: wh,
        ewma_cloud_reviews: 0.0,
        total_runs: runs,
        escalations,
        is_seeded: true,
        prior_source: "empirical".into(),
        last_used_at: Some("2026-12-30T00:00:00Z".into()),
        updated_at: "2026-12-30T00:00:00Z".into(),
    }
}

#[test]
fn scorecard_prune_protects_tier_leader_and_sole_provider_and_ranks_dominated_first() {
    let cfg = json!({
        "default_model": "default-coder",
        "models_cleanup": {
            "prune_unused": true,
            "window_days": 30,
            "min_requests": 1,
            "keep_models": []
        },
        "models": {
            "default-coder": {"size_gib": 14.0, "capabilities": ["code", "reasoning"]},
            "tier-leader-idle": {"size_gib": 16.0, "capabilities": ["code", "reasoning"]},
            "high-esc-challenger": {"size_gib": 9.0, "capabilities": ["code"]},
            "dominated-challenger": {"size_gib": 11.0, "capabilities": ["code"]},
            "sole-vision-flaky": {"size_gib": 7.0, "capabilities": ["vision"]},
            "idle-unscored": {"size_gib": 22.0, "capabilities": ["code"]}
        }
    });
    let mut usage = BTreeMap::new();
    usage.insert(
        "high-esc-challenger".to_string(),
        (6, Some("2026-12-29T00:00:00Z".into())),
    );
    usage.insert(
        "dominated-challenger".to_string(),
        (4, Some("2026-12-29T00:00:00Z".into())),
    );

    let cards = vec![
        card("tier-leader-idle", Tier::Large, 14.0, 2.0, 10, 0, 0.28),
        card("high-esc-challenger", Tier::Large, 3.0, 7.0, 8, 5, 0.35),
        card("dominated-challenger", Tier::Large, 5.0, 5.0, 6, 1, 0.32),
        card("sole-vision-flaky", Tier::Medium, 2.0, 8.0, 8, 6, 0.20),
    ];

    let report = plan_prune_with_scorecards(&cfg, &usage, &cards, None, None);
    let kept_names: Vec<&str> = report.kept.iter().map(|k| k.name.as_str()).collect();
    assert!(kept_names.contains(&"default-coder"));
    assert!(kept_names.contains(&"tier-leader-idle"));
    assert!(kept_names.contains(&"sole-vision-flaky"));

    let leader_entry = report
        .kept
        .iter()
        .find(|k| k.name == "tier-leader-idle")
        .unwrap();
    assert!(leader_entry.reason.contains("top empirical performer"));

    let cand_names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        cand_names,
        vec![
            "high-esc-challenger",
            "dominated-challenger",
            "idle-unscored"
        ]
    );
    assert!(report.candidates[0].dominated);
    assert!(report.candidates[0]
        .reason
        .contains("high cloud escalation"));
    assert!(report.candidates[1].dominated);
    assert!(report.candidates[1]
        .reason
        .contains("dominated by tier-leader-idle"));
    assert!(!report.candidates[2].dominated);
}

#[test]
fn low_wattage_helper_is_not_dominated_by_higher_wattage_peer() {
    let models = vec![
        ("helper".to_string(), vec!["code".to_string()]),
        ("power-peer".to_string(), vec!["code".to_string()]),
    ];
    let cards = vec![
        card("helper", Tier::Large, 7.0, 3.0, 10, 0, 0.05),
        card("power-peer", Tier::Large, 9.0, 1.0, 10, 0, 0.30),
    ];
    let out = evaluate_prune_scorecards(&models, &cards);
    let helper = &out["helper"];
    assert!(!helper.dominated);
    assert!(helper.dominated_reason.is_none());
    assert!(out["power-peer"].top_tier_kept.is_some());
    assert!(!out["power-peer"].dominated);
}

#[test]
fn small_tier_leader_is_never_marked_dominated_on_large_tier() {
    let models = vec![
        ("small-leader".to_string(), vec!["code".to_string()]),
        ("large-peer".to_string(), vec!["code".to_string()]),
    ];
    let cards = vec![
        card("small-leader", Tier::Small, 9.0, 1.0, 10, 0, 0.20),
        card("small-leader", Tier::Large, 4.5, 5.5, 10, 0, 0.20),
        card("large-peer", Tier::Large, 9.0, 1.0, 10, 0, 0.20),
    ];
    let out = evaluate_prune_scorecards(&models, &cards);
    let entry = &out["small-leader"];
    assert!(entry
        .top_tier_kept
        .as_deref()
        .is_some_and(|r| r.contains("small tier")));
    assert!(!entry.dominated);
    assert!(entry.dominated_reason.is_none());
}

#[test]
fn cmd_prune_reads_sqlite_scorecards_and_enforces_yes_consent() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-prune-scorecard-cli");
    let cfg_val = json!({
        "runtime": "static",
        "default_model": "default-coder",
        "models_cleanup": {"prune_unused": true, "window_days": 30, "min_requests": 1},
        "models": {
            "default-coder": {"size_gib": 12.0, "capabilities": ["code"]},
            "leader-coder": {"size_gib": 14.0, "capabilities": ["code"]},
            "bad-challenger": {"size_gib": 9.0, "capabilities": ["code"]}
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();
    let mut parsed = Config::from_value(&cfg_val).unwrap();
    parsed.source_path = Some(dir.join("config.json"));
    let fp = local_hardware_fingerprint(&parsed, &[]);
    let conn = open_readwrite(&dir).unwrap();
    for _ in 0..6 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "leader-coder", Tier::Large),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(450.0),
                tok_s: Some(110.0),
                measured_wh: Some(0.22),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &parsed.router,
        )
        .unwrap();
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &fp, "bad-challenger", Tier::Large),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(900.0),
                tok_s: Some(55.0),
                measured_wh: Some(0.41),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &parsed.router,
        )
        .unwrap();
    }
    drop(conn);

    assert_eq!(cmd_prune(&["--apply".into()], &dir).unwrap(), 2);
    assert_eq!(
        cmd_prune(&["--apply".into(), "--yes".into()], &dir).unwrap(),
        0
    );
    let after: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    let models = after["models"].as_object().unwrap();
    assert!(models.contains_key("default-coder"));
    assert!(models.contains_key("leader-coder"));
    assert!(!models.contains_key("bad-challenger"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cross_tier_calibration_does_not_dominate_small_or_large_specialists_or_remote_leaders() {
    let cfg = json!({
        "models_cleanup": {
            "prune_unused": true,
            "window_days": 30,
            "min_requests": 1
        },
        "models": {
            "qwen": {
                "size_gib": 15.9,
                "memory_gib": 18.5
            },
            "qwen3-0.6b": {
                "size_gib": 0.6,
                "memory_gib": 2.65,
                "tier": "small",
                "capabilities": ["triage"],
                "roles": ["triage", "writing"]
            },
            "qwen3-4b": {
                "size_gib": 2.33,
                "memory_gib": 4.61,
                "tier": "small",
                "capabilities": ["code", "writing", "triage"],
                "roles": ["triage", "writing"]
            },
            "qwen3-14b": {
                "size_gib": 8.38,
                "memory_gib": 11.58,
                "tier": "medium",
                "capabilities": ["writing", "code", "reasoning"],
                "roles": ["writing"]
            },
            "qwen3-coder": {
                "size_gib": 16.45,
                "memory_gib": 18.95,
                "tier": "large",
                "roles": ["code"]
            },
            "qwen4": {
                "size_gib": 30.1,
                "memory_gib": 32.5
            },
            "swift-qwen4": {
                "size_gib": 30.1,
                "memory_gib": 32.5,
                "roles": ["code"]
            }
        }
    });
    let usage = BTreeMap::from([
        ("qwen".into(), (1312, Some("2026-12-31T00:00:00Z".into()))),
        (
            "qwen3-0.6b".into(),
            (441, Some("2026-12-31T00:00:00Z".into())),
        ),
        (
            "qwen3-4b".into(),
            (108, Some("2026-12-31T00:00:00Z".into())),
        ),
        (
            "qwen3-14b".into(),
            (59, Some("2026-12-31T00:00:00Z".into())),
        ),
        (
            "qwen3-coder".into(),
            (261, Some("2026-12-31T00:00:00Z".into())),
        ),
        (
            "qwen4".into(),
            (20_250, Some("2026-12-31T00:00:00Z".into())),
        ),
        (
            "swift-qwen4".into(),
            (201, Some("2026-12-31T00:00:00Z".into())),
        ),
    ]);
    let cards = vec![
        // qwen: Large leader (98.6%), 83.3% on Medium
        card_full(
            "local",
            "fp_l",
            "qwen",
            Tier::Large,
            90.7,
            1.3,
            37.7,
            92,
            0,
            0.38,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen",
            Tier::Medium,
            10.0,
            2.0,
            36.8,
            10,
            0,
            0.0,
        ),
        // qwen3-0.6b: Small Pareto specialist (267 tok/s, 2.65 GiB, 77% on Small), weak on Large (43%, 0.0 Wh)
        card_full(
            "local",
            "fp_l",
            "qwen3-0.6b",
            Tier::Small,
            16.5,
            4.9,
            267.3,
            19,
            0,
            0.02,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen3-0.6b",
            Tier::Medium,
            10.0,
            2.0,
            207.9,
            10,
            0,
            0.0,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen3-0.6b",
            Tier::Large,
            10.3,
            13.7,
            210.9,
            24,
            0,
            0.0,
        ),
        // qwen3-4b: Small accuracy leader (90%), 68% on Large (0.0 Wh)
        card_full(
            "local",
            "fp_l",
            "qwen3-4b",
            Tier::Small,
            38.0,
            4.1,
            149.1,
            41,
            0,
            0.35,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen3-4b",
            Tier::Medium,
            5.5,
            2.0,
            157.6,
            5,
            0,
            0.0,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen3-4b",
            Tier::Large,
            9.8,
            4.7,
            205.0,
            12,
            0,
            0.0,
        ),
        // qwen3-14b: Medium accuracy leader (94%)
        card_full(
            "local",
            "fp_l",
            "qwen3-14b",
            Tier::Medium,
            36.8,
            2.3,
            81.3,
            37,
            0,
            0.97,
        ),
        // qwen3-coder: Large coder (66% on Small with 0.0 Wh, 87% on Large, #1 leader on worker-cpu!)
        card_full(
            "local",
            "fp_l",
            "qwen3-coder",
            Tier::Small,
            12.5,
            6.5,
            88.1,
            17,
            0,
            0.0,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen3-coder",
            Tier::Large,
            89.0,
            13.5,
            147.6,
            100,
            0,
            0.02,
        ),
        card_full(
            "worker-3900x",
            "fp_w:cpu",
            "qwen3-coder",
            Tier::Large,
            12.5,
            4.5,
            18.4,
            12,
            0,
            0.04,
        ),
        // qwen4: unannotated 30.1 GiB Large workhorse (72% on Medium with 0.0 Wh, 96.1% at 138.6 tok/s on Large!)
        card_full(
            "local",
            "fp_l",
            "qwen4",
            Tier::Medium,
            12.5,
            4.8,
            143.6,
            15,
            0,
            0.0,
        ),
        card_full(
            "local",
            "fp_l",
            "qwen4",
            Tier::Large,
            280.0,
            11.4,
            138.6,
            289,
            0,
            0.11,
        ),
        // swift-qwen4: Large coder (57% on Medium with 0.0 Wh, 97.5% at 191.6 tok/s on Large!)
        card_full(
            "local",
            "fp_l",
            "swift-qwen4",
            Tier::Medium,
            6.8,
            5.2,
            130.3,
            10,
            0,
            0.0,
        ),
        card_full(
            "local",
            "fp_l",
            "swift-qwen4",
            Tier::Large,
            95.5,
            2.5,
            191.6,
            96,
            0,
            0.05,
        ),
    ];

    let report = plan_prune_with_scorecards(&cfg, &usage, &cards, None, None);
    assert!(
        report.candidates.is_empty(),
        "expected zero false dominated candidates, got: {:?}",
        report.candidates
    );
    assert_eq!(report.kept.len(), 7);
}

#[test]
fn load_local_scorecards_for_prune_includes_remote_worker_heartbeat_fingerprints() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-prune-remote-cards");
    let cfg_val = json!({
        "runtime": "static",
        "models": {
            "qwen3-coder": {"size_gib": 16.45, "tier": "large", "roles": ["code"]}
        },
        "nodes": {
            "worker-3900x": {
                "url": "http://127.0.0.1:18770",
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "slot1", "node": "local", "device": "gpu", "memory_gib": 20.4},
            {"name": "worker-cpu", "node": "worker-3900x", "device": "cpu", "execution_mode": "cpu", "memory_gib": 26.6}
        ]
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();
    let mut parsed = Config::from_value(&cfg_val).unwrap();
    parsed.source_path = Some(dir.join("config.json"));
    let local_fp = local_hardware_fingerprint(&parsed, &[]);
    let conn = open_readwrite(&dir).unwrap();
    apply_task_outcome(
        &conn,
        &TaskOutcome {
            key: ScorecardKey::new("local", &local_fp, "qwen3-coder", Tier::Large),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(200.0),
            tok_s: Some(150.0),
            measured_wh: Some(0.01),
            is_bootstrap_seed: true,
            prior_source: Some("bench_calibrate".into()),
        },
        &parsed.router,
    )
    .unwrap();
    apply_task_outcome(
        &conn,
        &TaskOutcome {
            key: ScorecardKey::new(
                "worker-3900x",
                "fp_live_worker:cpu",
                "qwen3-coder",
                Tier::Large,
            ),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(1400.0),
            tok_s: Some(18.4),
            measured_wh: Some(0.04),
            is_bootstrap_seed: true,
            prior_source: Some("bench_calibrate".into()),
        },
        &parsed.router,
    )
    .unwrap();
    drop(conn);

    let loaded = load_local_scorecards_for_prune(&dir, &cfg_val);
    assert!(
        loaded.iter().any(|c| c.key.node_id == "worker-3900x"),
        "expected remote worker-3900x scorecards to be loaded, got: {loaded:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}
