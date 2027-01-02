// crates/locaility-cli/src/bench/submit_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `locaility bench submit` free-text scrubbing, traversal
//! rejection, and CLI flag validation.

use super::*;

#[test]
fn build_scrubbed_run_strips_free_text_and_sets_unverified() {
    let fake_home = concat!("/", "home", "/alice");
    let raw = json!({
        "measured_date": "2026-12-28",
        "locaility_version": "0.11.4",
        "models": [{
            "arm": "local",
            "provider": "local",
            "model": format!("{fake_home}/models/Qwen3.5-27B-GGUF:Q4_K_M"),
            "effort_effective": "local",
            "max_tokens": 2048,
            "max_rounds": 5,
            "backend": "metal",
            "runtime": "mlx",
            "summary": {
                "median_ttft_ms": 120.5,
                "median_ttft_visible_ms": 400.2,
                "median_eff_tok_per_sec": 62.4,
                "median_overall_tok_per_sec": 55.1,
                "total_wall_ms": 12000,
                "tokens_in": 1000,
                "tokens_out_total": 2000,
                "tokens_visible": 1500,
                "tokens_thinking": 500,
                "total_cost_usd": 99.99
            },
            "tasks": [{
                "id": "code-semver",
                "tier": "routine",
                "passed": false,
                "passed_first_pass": true,
                "escalated": false,
                "rounds": 1,
                "ttft_ms": 120.5,
                "wall_ms": 5000,
                "local_fp_out": 800,
                "local_fp_thinking": 200,
                "cost_usd": 1.23,
                "error": format!("secret stack trace {fake_home}/secret")
            }]
        }]
    });

    let (rel, doc) = build_scrubbed_run(
        &raw,
        None,
        "ab-v0.11",
        Some("Q4_K_M"),
        "balanced",
        "unified-32g",
        "vulkan",
    )
    .expect("scrub succeeds");
    assert!(rel.starts_with("runs/ab-v0.11/local/"));
    assert_eq!(doc["verified_maintainer"], false);
    assert_eq!(doc["model_id"], "qwen3.5-27b-gguf:q4_k_m");
    assert_eq!(doc["max_tokens"], 2048);
    assert_eq!(doc["backend"], "metal");
    assert_eq!(doc["runtime"], "mlx");
    assert_eq!(doc["tasks"][0]["passed_first_pass"], false);
    assert_eq!(doc["summary"]["total_cost_usd"], 0.0);
    assert!(doc["tasks"][0].get("error").is_none());
    let text = serde_json::to_string_pretty(&doc).unwrap();
    assert!(!text.contains(fake_home));
    assert!(!text.contains("secret stack trace"));
    assert!(speed_export::verify_scrubbed(&text, None, &[]).is_ok());
}

#[test]
fn rejects_path_traversal_flag_injection_and_free_text_ids() {
    let base = json!({
        "model": "qwen3-8b",
        "tasks": [{"id": "code-semver", "passed": true}]
    });
    assert!(build_scrubbed_run(
        &base,
        None,
        "../../evil",
        None,
        "balanced",
        "gpu-24g",
        "vulkan"
    )
    .is_err());
    assert!(build_scrubbed_run(
        &base,
        None,
        "ab-v0.11",
        Some("../bad"),
        "balanced",
        "gpu-24g",
        "vulkan"
    )
    .is_err());

    let bad_task = json!({
        "model": "qwen3-8b",
        "tasks": [{"id": "free text / secret", "passed": true}]
    });
    assert!(
        build_scrubbed_run(&bad_task, None, "ab-v0.11", None, "balanced", "gpu-24g", "vulkan")
            .is_err()
    );

    let dup_task = json!({
        "model": "qwen3-8b",
        "tasks": [
            {"id": "code-semver", "passed": true},
            {"id": "code-semver", "passed": false}
        ]
    });
    assert!(
        build_scrubbed_run(&dup_task, None, "ab-v0.11", None, "balanced", "gpu-24g", "vulkan")
            .is_err()
    );

    for bad_repo in [
        "",
        "-flag/repo",
        "owner/-flag",
        "../evil",
        "a/b/c",
        "owner/..",
    ] {
        assert!(
            validate_repo_slug(bad_repo).is_err(),
            "expected reject: {bad_repo}"
        );
    }
    assert!(validate_repo_slug("TunedChaos/locaility-benchmarks").is_ok());
}

#[test]
fn cmd_bench_submit_dry_run_succeeds_and_requires_report() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-submit");
    assert_eq!(cmd_bench_submit(&["--help".to_string()], dir.clone()), 0);
    assert_eq!(cmd_bench_submit(&["--dry-run".to_string()], dir.clone()), 2);
    assert_eq!(
        cmd_bench_submit(
            &["--repo=-evil/repo".to_string(), "missing.json".to_string()],
            dir.clone()
        ),
        2
    );
    let _ = fs::remove_dir_all(&dir);
}
