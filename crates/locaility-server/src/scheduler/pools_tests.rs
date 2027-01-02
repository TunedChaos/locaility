// crates/locaility-server/src/scheduler/pools_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `crate::pools`: config validation, `quality_first`,
//! `fastest`, and `weighted` strategies, overflow thresholds, down-node
//! fallback, and runtime summary formatting.

use std::collections::BTreeMap;

use super::*;
use crate::config::ModelSpec;

fn models_map(names: &[&str]) -> BTreeMap<String, ModelSpec> {
    names
        .iter()
        .map(|n| (n.to_string(), ModelSpec::default()))
        .collect()
}

fn cand(
    model: &str,
    healthy: bool,
    ready: bool,
    wait_ms: Option<f64>,
    completion_ms: Option<f64>,
    free_capacity: f64,
) -> PoolCandidate {
    PoolCandidate {
        model: model.to_string(),
        healthy,
        ready,
        est_wait_ms: wait_ms,
        est_completion_ms: completion_ms,
        free_capacity,
    }
}

#[test]
fn validate_rejects_collisions_empty_and_unknown_members() {
    let models = models_map(&["big", "small"]);

    // Valid pool passes.
    let mut pools = BTreeMap::new();
    pools.insert(
        "pool:code".into(),
        PoolConfig {
            models: vec!["big".into(), "small".into()],
            ..PoolConfig::default()
        },
    );
    assert!(validate_pools(&models, &pools).is_ok());

    // Name collision with existing model fails.
    let mut bad = BTreeMap::new();
    bad.insert(
        "big".into(),
        PoolConfig {
            models: vec!["small".into()],
            ..PoolConfig::default()
        },
    );
    let err = validate_pools(&models, &bad).unwrap_err();
    assert!(err.contains("collides"));

    // Empty member list fails.
    let mut empty = BTreeMap::new();
    empty.insert("pool:empty".into(), PoolConfig::default());
    assert!(validate_pools(&models, &empty)
        .unwrap_err()
        .contains("empty"));

    // Unknown member fails.
    let mut unk = BTreeMap::new();
    unk.insert(
        "pool:bad".into(),
        PoolConfig {
            models: vec!["big".into(), "ghost".into()],
            ..PoolConfig::default()
        },
    );
    assert!(validate_pools(&models, &unk).unwrap_err().contains("ghost"));
}

#[test]
fn quality_first_picks_primary_then_overflows_on_wait_or_outage() {
    let pool = PoolConfig {
        models: vec!["primary".into(), "secondary".into()],
        strategy: PoolStrategy::QualityFirst,
        overflow_wait_ms: 2000,
        advertise_in_models: true,
    };

    // Idle primary wins without overflow.
    let cands = vec![
        cand("primary", true, true, Some(500.0), Some(1200.0), 1.0),
        cand("secondary", true, true, Some(0.0), Some(300.0), 2.0),
    ];
    let pick = select_member(&pool, &cands, 0).unwrap();
    assert_eq!(pick.model, "primary");
    assert!(!pick.overflowed);

    // Primary saturated past overflow_wait_ms overflows to secondary.
    let cands = vec![
        cand("primary", true, true, Some(6500.0), Some(8000.0), 0.0),
        cand("secondary", true, true, Some(100.0), Some(400.0), 2.0),
    ];
    let pick = select_member(&pool, &cands, 0).unwrap();
    assert_eq!(pick.model, "secondary");
    assert!(pick.overflowed);

    // Primary unhealthy/offline overflows to secondary.
    let cands = vec![
        cand("primary", false, false, None, None, 0.0),
        cand("secondary", true, true, Some(200.0), Some(500.0), 1.0),
    ];
    let pick = select_member(&pool, &cands, 0).unwrap();
    assert_eq!(pick.model, "secondary");
    assert!(pick.overflowed);

    // Both exceed overflow_wait_ms -> still returns lowest-wait healthy member (never 503).
    let cands = vec![
        cand("primary", true, true, Some(9000.0), Some(11000.0), 0.0),
        cand("secondary", true, true, Some(4000.0), Some(5000.0), 0.0),
    ];
    let pick = select_member(&pool, &cands, 0).unwrap();
    assert_eq!(pick.model, "secondary");
    assert!(pick.overflowed);
}

#[test]
fn fastest_picks_lowest_completion_eta() {
    let pool = PoolConfig {
        models: vec!["big".into(), "fast".into()],
        strategy: PoolStrategy::Fastest,
        overflow_wait_ms: 5000,
        advertise_in_models: true,
    };
    let cands = vec![
        cand("big", true, true, Some(100.0), Some(2200.0), 1.0),
        cand("fast", true, true, Some(50.0), Some(350.0), 1.0),
    ];
    let pick = select_member(&pool, &cands, 0).unwrap();
    assert_eq!(pick.model, "fast");
    assert!(!pick.overflowed);
}

#[test]
fn weighted_distributes_proportionally_and_handles_full_saturation() {
    let pool = PoolConfig {
        models: vec!["a".into(), "b".into()],
        strategy: PoolStrategy::Weighted,
        overflow_wait_ms: 5000,
        advertise_in_models: true,
    };
    // 3:1 free capacity ratio -> ~75% to "a", ~25% to "b".
    let cands = vec![
        cand("a", true, true, Some(0.0), Some(500.0), 3.0),
        cand("b", true, true, Some(0.0), Some(500.0), 1.0),
    ];
    let mut count_a = 0usize;
    let mut count_b = 0usize;
    for seq in 0..100u64 {
        match select_member(&pool, &cands, seq).unwrap().model.as_str() {
            "a" => count_a += 1,
            "b" => count_b += 1,
            other => panic!("unexpected member {other}"),
        }
    }
    assert!((65..=85).contains(&count_a), "a={count_a}, b={count_b}");
    assert_eq!(count_a + count_b, 100);

    // Zero free capacity falls back to lowest wait instead of returning None.
    let sat = vec![
        cand("a", true, true, Some(3000.0), Some(4000.0), 0.0),
        cand("b", true, true, Some(800.0), Some(1200.0), 0.0),
    ];
    assert_eq!(select_member(&pool, &sat, 0).unwrap().model, "b");
}

#[test]
fn failover_candidates_skip_failed_and_unhealthy_members() {
    let pool = PoolConfig {
        models: vec!["m1".into(), "m2".into(), "m3".into()],
        ..PoolConfig::default()
    };
    let cands = vec![
        cand("m1", true, true, Some(0.0), Some(200.0), 1.0),
        cand("m2", false, false, None, None, 0.0),
        cand("m3", true, true, Some(100.0), Some(400.0), 1.0),
    ];
    assert_eq!(failover_candidates(&pool, &cands, "m1"), vec!["m3"]);
}

#[test]
fn runtime_summary_shapes_pool_members() {
    let mut pools = BTreeMap::new();
    pools.insert(
        "pool:code".into(),
        PoolConfig {
            models: vec!["m1".into(), "m2".into()],
            strategy: PoolStrategy::QualityFirst,
            overflow_wait_ms: 4000,
            advertise_in_models: true,
        },
    );
    let summary = runtime_summary(&pools, |_| {
        vec![
            cand("m1", true, true, Some(125.4), Some(500.0), 2.0),
            cand("m2", true, false, Some(2400.0), Some(3000.0), 1.0),
        ]
    });
    let entry = &summary["pool:code"];
    assert_eq!(entry["strategy"], "quality_first");
    assert_eq!(entry["overflow_wait_ms"], 4000);
    assert_eq!(entry["members"][0]["model"], "m1");
    assert_eq!(entry["members"][0]["ready"], true);
    assert_eq!(entry["members"][0]["est_wait_ms"], 125);
    assert_eq!(entry["members"][1]["ready"], false);
    assert_eq!(entry["members"][1]["est_wait_ms"], 2400);
}
