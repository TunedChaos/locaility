// crates/locaility-domain/src/scorecard/community_priors_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for verified community benchmark prior syncing and hardware-bracket seeding.

use std::collections::BTreeMap;
use std::fs;

use serde_json::json;

use super::*;
use crate::config::{ModelSpec, SlotConfig};
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::store::{apply_task_outcome, get_scorecard};
use crate::scorecard::TaskOutcome;
use crate::selector::Tier;

fn slot(mem_gib: f64, device: &str, node: Option<&str>) -> SlotConfig {
    SlotConfig {
        name: "s0".to_string(),
        node: node.map(str::to_string),
        device: Some(device.to_string()),
        memory_gib: mem_gib,
        max_concurrency: 1,
        ..Default::default()
    }
}

fn model_spec(source: &str, tier: &str, mem_gib: f64) -> ModelSpec {
    ModelSpec {
        source: Some(source.to_string()),
        tier: Some(tier.to_string()),
        memory_gib: mem_gib,
        ..Default::default()
    }
}

fn sample_bundle_json() -> String {
    serde_json::to_string_pretty(&json!({
        "schema_version": 1,
        "bundle_version": "2026.12.29",
        "entries": [
            {
                "kind": "cloud",
                "model_id": "claude-sonnet-5-6",
                "family": "claude-sonnet-5",
                "hardware_bracket": "cloud",
                "quantization": "cloud",
                "median_pass_pct": 100.0,
                "sample_count": 1
            },
            {
                "kind": "hybrid",
                "model_id": "qwen4",
                "family": "qwen3.5-27b",
                "hardware_bracket": "gpu-24g",
                "quantization": "Q4_K_M",
                "median_pass_pct": 100.0,
                "sample_count": 1
            },
            {
                "kind": "local",
                "model_id": "qwen4",
                "family": "qwen3.5-27b",
                "hardware_bracket": "gpu-24g",
                "quantization": "Q4_K_M",
                "median_pass_pct": 80.0,
                "sample_count": 2
            },
            {
                "kind": "local",
                "model_id": "qwen3-0.6b",
                "family": "qwen3-0.6b",
                "hardware_bracket": "gpu-8g",
                "quantization": "Q8_0",
                "median_pass_pct": 60.0,
                "sample_count": 3
            }
        ]
    }))
    .unwrap()
}

#[test]
fn infer_hardware_bracket_maps_local_gpu_slots() {
    let mut cfg = Config {
        slots: vec![slot(20.4, "gpu", None)],
        ..Default::default()
    };
    assert_eq!(infer_hardware_bracket(&cfg), "gpu-24g");

    cfg.slots = vec![slot(7.5, "gpu", None), slot(32.0, "cpu", None)];
    assert_eq!(infer_hardware_bracket(&cfg), "gpu-8g");

    // Remote GPU slot does not inflate local hardware bracket.
    cfg.slots = vec![slot(48.0, "gpu", Some("worker-a")), slot(16.0, "cpu", None)];
    assert_eq!(infer_hardware_bracket(&cfg), "cpu");
}

#[test]
fn validate_and_parse_bundle_filters_local_and_rejects_invalid_entries() {
    let raw = sample_bundle_json();
    let board = validate_and_parse_bundle(&raw).expect("valid bundle");
    assert_eq!(board.bundle_version, "2026.12.29");
    assert_eq!(board.entries.len(), 2);
    assert!(board.entries.iter().all(|e| e.kind == "local"));

    // Wrong schema_version rejected fail-closed.
    let bad_schema = json!({"schema_version": 2, "bundle_version": "1", "entries": []}).to_string();
    assert!(validate_and_parse_bundle(&bad_schema).is_err());

    // Out-of-bounds median_pass_pct rejected fail-closed.
    let bad_pct = json!({
        "schema_version": 1,
        "bundle_version": "2026.12.29",
        "entries": [{
            "kind": "local",
            "model_id": "qwen4",
            "family": "qwen",
            "hardware_bracket": "gpu-24g",
            "quantization": "Q4_K_M",
            "median_pass_pct": 120.0,
            "sample_count": 1
        }]
    })
    .to_string();
    assert!(validate_and_parse_bundle(&bad_pct).is_err());
}

#[test]
fn sync_verifies_sha256_and_seeding_preserves_empirical_and_calibrated_rows() {
    let _env = crate::kit::test_env::lock_env();
    let src_dir = unique_temp_dir("locaility-comm-src");
    let state_dir = unique_temp_dir("locaility-comm-state");
    let bundle_path = src_dir.join(BUNDLE_ASSET);
    fs::write(&bundle_path, sample_bundle_json()).unwrap();
    let (sha, _) = sha256_file(&bundle_path).unwrap();

    // Tampered SHA256SUMS must fail closed without writing cache.
    fs::write(
        src_dir.join(SUMS_ASSET),
        format!(
            "0000000000000000000000000000000000000000000000000000000000000000  {BUNDLE_ASSET}\n"
        ),
    )
    .unwrap();
    let tamper_err = sync_community_leaderboard(&state_dir, Some(&src_dir), true).unwrap_err();
    assert!(tamper_err.contains("SHA-256 mismatch"), "{tamper_err}");
    assert!(!state_dir.join(CACHE_FILE).exists());

    // Valid SHA256SUMS succeeds and writes cache.
    fs::write(src_dir.join(SUMS_ASSET), format!("{sha}  {BUNDLE_ASSET}\n")).unwrap();
    let outcome = sync_community_leaderboard(&state_dir, Some(&src_dir), true).unwrap();
    assert!(outcome.synced);
    assert_eq!(outcome.entry_count, 2);

    let mut models = BTreeMap::new();
    models.insert(
        "qwen4".to_string(),
        model_spec("unsloth/Qwen3.5-35B-A3B-GGUF", "large", 18.2),
    );
    models.insert(
        "qwen3-0.6b".to_string(),
        model_spec("Qwen/Qwen3-0.6B-GGUF", "small", 1.2),
    );
    let cfg = Config {
        slots: vec![slot(20.4, "gpu", None)],
        models,
        ..Default::default()
    };
    let fp = local_hardware_fingerprint(&cfg, &[]);
    let conn = open_readwrite(&state_dir).unwrap();

    // Pre-seed qwen4 with a generic challengers_weak_prior (total_runs=0, is_seeded=false):
    // community sync MUST upgrade it to community_leaderboard_matched (gpu-24g, 80% -> alpha=4.0, beta=1.0).
    let old_weak = ModelScorecard::weak_prior_from_score(
        ScorecardKey::new("local", &fp, "qwen4", Tier::Large),
        0.50,
        5.0,
        "challengers_weak_prior",
        "2026-12-30T00:00:00Z",
    );
    assert!(seed_prior_if_absent(&conn, &old_weak).unwrap());

    let seeded = seed_priors_from_cached_bundle(&state_dir, &cfg, false).unwrap();
    assert_eq!(seeded.len(), 2);
    let q4 = get_scorecard(
        &conn,
        &ScorecardKey::new("local", &fp, "qwen4", Tier::Large),
    )
    .unwrap()
    .unwrap();
    assert_eq!(q4.prior_source, "community_leaderboard_matched");
    assert!((q4.alpha - 4.0).abs() < 1e-6);
    assert!((q4.beta - 1.0).abs() < 1e-6);

    // Cross-bracket match (qwen3-0.6b measured on gpu-8g, node is gpu-24g) uses 0.7 * 5.0 = 3.5 strength.
    let q06 = get_scorecard(
        &conn,
        &ScorecardKey::new("local", &fp, "qwen3-0.6b", Tier::Small),
    )
    .unwrap()
    .unwrap();
    assert_eq!(q06.prior_source, "community_leaderboard_cross_bracket");
    assert!((q06.effective_samples() - 3.5).abs() < 1e-6);

    // Once qwen4 records a real empirical/calibrated run, re-running community sync MUST NOT overwrite it.
    let real_run = TaskOutcome {
        key: ScorecardKey::new("local", &fp, "qwen4", Tier::Large),
        local_passed: true,
        cloud_reviews: 0,
        escalated_to_cloud: false,
        latency_ms: Some(900.0),
        tok_s: Some(155.0),
        measured_wh: Some(0.05),
        is_bootstrap_seed: true,
        prior_source: None,
    };
    let after_run = apply_task_outcome(&conn, &real_run, &cfg.router).unwrap();
    assert_eq!(after_run.total_runs, 1);
    assert!(after_run.is_seeded);

    let reseeded = seed_priors_from_cached_bundle(&state_dir, &cfg, false).unwrap();
    let q4_summary = reseeded.iter().find(|s| s.model_name == "qwen4").unwrap();
    assert!(!q4_summary.applied);
    let q4_after = get_scorecard(
        &conn,
        &ScorecardKey::new("local", &fp, "qwen4", Tier::Large),
    )
    .unwrap()
    .unwrap();
    assert_eq!(q4_after.total_runs, 1);
    assert!(q4_after.is_seeded);
    assert!((q4_after.alpha - 5.0).abs() < 1e-6);

    let _ = fs::remove_dir_all(&src_dir);
    let _ = fs::remove_dir_all(&state_dir);
}
