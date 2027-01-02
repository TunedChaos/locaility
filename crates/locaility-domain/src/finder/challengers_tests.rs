// crates/locaility-domain/src/finder/challengers_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Offline unit tests for external challenger discovery (`llm-find challengers`).

use std::fs;

use serde_json::json;

use super::*;
use crate::bench::store::{insert_run, open as open_bench_store, BenchRow};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn run_async<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

#[test]
fn fixture_discovery_ranks_fitting_challengers_and_compares_incumbent_and_bench() {
    let lock = lock_env();
    let dir = unique_temp_dir("locaility-challengers-fixture");

    let cfg = json!({
        "finder": {
            "disk_margin_gib": 0.0
        },
        "slots": [
            {"name": "slot1", "role": "code", "memory_gib": 20.0}
        ],
        "models": {
            "qwen-coder-7b": {
                "source": "bartowski/Qwen2.5-Coder-7B-Instruct-GGUF:Q4_K_M",
                "memory_gib": 6.2,
                "size_gib": 4.7,
                "capabilities": ["code"]
            }
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    // Seed local bench history for incumbent.
    let conn = open_bench_store(&dir).unwrap();
    insert_run(
        &conn,
        &BenchRow {
            ts: "2026-12-20T00:00:00Z".to_string(),
            role: "code".to_string(),
            incumbent: "qwen-coder-7b".to_string(),
            challenger: "old-challenger".to_string(),
            incumbent_pass_rate: 0.75,
            challenger_pass_rate: 0.50,
            incumbent_tok_s: 62.0,
            challenger_tok_s: 40.0,
            incumbent_ttft_ms: 95.0,
            challenger_ttft_ms: 140.0,
            winner: "incumbent".to_string(),
            promoted: false,
            details: json!({}),
        },
    )
    .unwrap();
    drop(conn);

    // Offline fixture with:
    // 1. incumbent entry (gives external baseline score = 70.0 and is excluded as already_installed)
    // 2. a fitting stronger challenger (score 84.0, est 16.0 GiB <= 20.0 GiB)
    // 3. an oversized model (score 95.0, est 48.0 GiB > 20.0 GiB)
    // 4. an Ollama candidate (score 76.0, est 12.0 GiB)
    let fixture_path = dir.join("fixture.json");
    fs::write(
        &fixture_path,
        serde_json::to_string_pretty(&json!({
            "leaderboard": [
                {
                    "id": "lb/incumbent-7b",
                    "role": "code",
                    "hf_repo": "bartowski/Qwen2.5-Coder-7B-Instruct-GGUF",
                    "download_gib": 4.7,
                    "est_memory_gib": 6.2,
                    "external_score": 70.0,
                    "benchmark_label": "EvalPlus"
                },
                {
                    "id": "lb/challenger-22b",
                    "role": "code",
                    "hf_repo": "org/FastCoder-22B-Instruct-GGUF",
                    "quant": "Q4_K_M",
                    "download_gib": 1.5,
                    "est_memory_gib": 16.0,
                    "external_score": 84.0,
                    "benchmark_label": "LiveCodeBench"
                },
                {
                    "id": "lb/giant-70b",
                    "role": "code",
                    "hf_repo": "org/GiantCoder-70B-GGUF",
                    "download_gib": 40.0,
                    "est_memory_gib": 48.0,
                    "external_score": 95.0,
                    "benchmark_label": "LiveCodeBench"
                }
            ],
            "ollama": [
                {
                    "id": "ollama/coder-14b",
                    "name": "coder-14b",
                    "role": "code",
                    "download_gib": 1.2,
                    "est_memory_gib": 11.0,
                    "external_score": 76.0,
                    "benchmark_label": "Ollama library"
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let _g1 = EnvGuard::set(
        "LOCAILITY_CHALLENGER_FIXTURE",
        fixture_path.to_str().unwrap(),
    );
    let _g2 = EnvGuard::remove("LOCAILITY_BENCHMARK_FEED");

    let opts = ChallengerOpts {
        role: Some("code".to_string()),
        source: "all".to_string(),
        node: None,
        limit: 5,
        max_gb: None,
        seed_priors: true,
    };
    let report = run_async(discover_challengers(&opts, &dir)).unwrap();
    assert_eq!(report.target_node, "local");
    assert_eq!(report.sources, vec!["fixture"]);
    assert_eq!(report.roles.len(), 1);

    let role_rep = &report.roles[0];
    assert_eq!(role_rep.role, "code");
    assert_eq!(role_rep.incumbents.len(), 1);
    let inc = &role_rep.incumbents[0];
    assert_eq!(inc.name, "qwen-coder-7b");
    assert_eq!(inc.bench_pass_rate, Some(0.75));
    assert_eq!(inc.bench_tok_s, Some(62.0));
    assert_eq!(inc.bench_runs, 1);
    assert_eq!(inc.external_score, Some(70.0));
    assert!(role_rep.best_local_bench.is_some());

    // Already-installed incumbent should be excluded from challenger candidates.
    assert!(!role_rep
        .candidates
        .iter()
        .any(|c| c.hf_repo.as_deref() == Some("bartowski/Qwen2.5-Coder-7B-Instruct-GGUF")));

    // Fitting stronger challenger must sort ahead of both smaller ollama and oversized 70B model.
    assert_eq!(role_rep.candidates.len(), 3);
    let first = &role_rep.candidates[0];
    assert_eq!(first.id, "lb/challenger-22b");
    assert!(first.fits_memory);
    assert_eq!(first.fits_slot.as_deref(), Some("slot1"));
    assert!(first.beats_incumbent_claim);
    assert_eq!(first.score_delta, Some(14.0));
    assert_eq!(
        first.dry_run_command,
        "llm-find get org/FastCoder-22B-Instruct-GGUF --capability code"
    );
    assert_eq!(
        first.bench_command.as_deref(),
        Some("locaility bench qwen-coder-7b fastcoder-22b-instruct --role code --promote")
    );

    let giant = role_rep
        .candidates
        .iter()
        .find(|c| c.id == "lb/giant-70b")
        .unwrap();
    assert!(!giant.fits_memory);

    // CLI invocation with --json succeeds cleanly.
    let code = run_async(cmd_challengers(
        &["--role".into(), "code".into(), "--json".into()],
        &dir,
    ))
    .unwrap();
    assert_eq!(code, 0);

    drop(_g2);
    drop(_g1);
    drop(lock);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn benchmark_feed_merges_and_rejects_bad_source_flag() {
    let lock = lock_env();
    let dir = unique_temp_dir("locaility-challengers-feed");
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "slots": [{"name": "s1", "role": "reasoning", "memory_gib": 24.0}],
            "models": {}
        }))
        .unwrap(),
    )
    .unwrap();

    let feed_path = dir.join("feed.json");
    fs::write(
        &feed_path,
        serde_json::to_string_pretty(&json!([
            {
                "id": "feed/super-reasoner-14b",
                "role": "reasoning",
                "hf_repo": "org/SuperReasoner-14B-GGUF",
                "download_gib": 9.0,
                "est_memory_gib": 11.5,
                "external_score": 89.5,
                "benchmark_label": "GPQA Custom Feed"
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    let _g1 = EnvGuard::remove("LOCAILITY_CHALLENGER_FIXTURE");
    let _g2 = EnvGuard::set("LOCAILITY_BENCHMARK_FEED", feed_path.to_str().unwrap());

    let opts = ChallengerOpts {
        role: Some("reasoning".to_string()),
        source: "leaderboard".to_string(),
        node: None,
        limit: 3,
        max_gb: None,
        seed_priors: true,
    };
    let report = run_async(discover_challengers(&opts, &dir)).unwrap();
    assert_eq!(report.sources, vec!["leaderboard"]);
    assert_eq!(report.roles[0].candidates[0].id, "feed/super-reasoner-14b");

    let err = run_async(cmd_challengers(&["--source".into(), "bogus".into()], &dir));
    assert!(err.is_err());

    drop(_g2);
    drop(_g1);
    drop(lock);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn model_speed_summary_prefers_measured_rows() {
    let rows = vec![
        SpeedBenchRow {
            id: None,
            measured_at: "2026-12-26T05:00:00Z".to_string(),
            mode: "raw".to_string(),
            model: "qwen4".to_string(),
            hf_repo: None,
            quant: Some("IQ4_XS".to_string()),
            file_bytes: None,
            arch: Some("moe".to_string()),
            active_params_b: None,
            ctx: None,
            backend: Some("Vulkan".to_string()),
            device: None,
            backend_build: None,
            profile: None,
            gpu_class: None,
            gpu_memory_gib: None,
            pp_tok_s: Some(2899.0),
            tg_tok_s: Some(128.7),
            tg_stddev: None,
            ttft_ms: None,
            repeats: 5,
            details: serde_json::json!({}),
        },
        SpeedBenchRow {
            id: None,
            measured_at: "2026-12-26T06:00:00Z".to_string(),
            mode: "served".to_string(),
            model: "qwen4".to_string(),
            hf_repo: None,
            quant: Some("IQ4_XS".to_string()),
            file_bytes: None,
            arch: Some("moe".to_string()),
            active_params_b: None,
            ctx: None,
            backend: Some("Vulkan".to_string()),
            device: None,
            backend_build: None,
            profile: None,
            gpu_class: None,
            gpu_memory_gib: None,
            pp_tok_s: Some(2400.0),
            tg_tok_s: Some(152.3),
            tg_stddev: None,
            ttft_ms: Some(18.0),
            repeats: 5,
            details: serde_json::json!({}),
        },
    ];
    let (served, raw, ts, src) = model_speed_summary(&rows, "qwen4");
    assert_eq!(served, Some(152.3));
    assert_eq!(raw, Some(128.7));
    assert_eq!(ts.as_deref(), Some("2026-12-26T06:00:00Z"));
    assert_eq!(src, "measured");

    let (s2, r2, t2, src2) = model_speed_summary(&rows, "other");
    assert!(s2.is_none() && r2.is_none() && t2.is_none());
    assert_eq!(src2, "none");
}

#[test]
fn openrouter_seeds_weak_priors_never_emits_weight_downloads_and_blocks_bad_domains() {
    let lock = lock_env();
    let dir = unique_temp_dir("locaility-challengers-openrouter");
    let cfg = json!({
        "runtime": "static",
        "router": {"enabled": true, "prior_strength": 5.0},
        "slots": [{"name": "s1", "role": "code", "memory_gib": 24.0}],
        "models": {
            "qwen3-coder": {
                "source": "qwen/qwen3-coder",
                "memory_gib": 14.0,
                "size_gib": 12.0,
                "capabilities": ["code"]
            }
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    let or_fixture = dir.join("openrouter.json");
    fs::write(
        &or_fixture,
        serde_json::to_string_pretty(&json!({
            "data": [
                {
                    "id": "qwen/qwen3-coder",
                    "context_length": 131072,
                    "supported_parameters": ["tools", "tool_choice", "temperature"],
                    "pricing": {"prompt": "0.0000003", "completion": "0.0000012"}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let _g_fix = EnvGuard::remove("LOCAILITY_CHALLENGER_FIXTURE");
    let _g_feed = EnvGuard::remove("LOCAILITY_BENCHMARK_FEED");
    let _g_or = EnvGuard::set("LOCAILITY_OPENROUTER_FIXTURE", or_fixture.to_str().unwrap());
    let _g_bad_ollama = EnvGuard::set("LOCAILITY_OLLAMA_API", "https://evil.example/api/tags");

    let opts = ChallengerOpts {
        role: Some("code".to_string()),
        source: "ollama,openrouter".to_string(),
        node: None,
        limit: 5,
        max_gb: None,
        seed_priors: true,
    };
    let report = run_async(discover_challengers(&opts, &dir)).unwrap();
    // Non-allowlisted Ollama URL must be blocked fail-closed.
    assert!(report
        .source_errors
        .iter()
        .any(|e| e.contains("ollama:") && e.contains("not in the local artifact allowlist")));
    // OpenRouter must NEVER appear as a local weight download candidate.
    assert!(report.roles[0].candidates.is_empty());

    // Weak prior (alpha + beta == 5.0, is_seeded == false) must be seeded for installed qwen3-coder.
    let conn = crate::scorecard::store::open_readonly(&dir)
        .unwrap()
        .unwrap();
    let mut parsed = crate::config::Config::from_value(&cfg).unwrap();
    parsed.source_path = Some(dir.join("config.json"));
    let fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&parsed, &[]);
    let cards = crate::scorecard::store::list_for_node_fingerprint(&conn, "local", &fp).unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].key.model_id, "qwen3-coder");
    assert!(!cards[0].is_seeded);
    assert!(((cards[0].alpha + cards[0].beta) - 5.0).abs() < 1e-6);

    drop(_g_bad_ollama);
    drop(_g_or);
    drop(_g_feed);
    drop(_g_fix);
    drop(lock);
    let _ = fs::remove_dir_all(&dir);
}
