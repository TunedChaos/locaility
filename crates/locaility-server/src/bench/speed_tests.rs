// crates/locaility-server/src/bench/speed_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `locaility bench speed` CLI parsing, config defaults,
//! dry-run JSON output, and batch execution.

use super::*;
use std::collections::BTreeMap;

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parse_defaults_and_config_resolution() {
    let d = parse_args(&[]).unwrap();
    let resolved_default = d.resolve(&BenchSpeedConfig::default()).unwrap();
    assert_eq!(resolved_default.mode, "both");
    assert_eq!(resolved_default.repeats, 5);
    assert_eq!(resolved_default.pp, 512);
    assert_eq!(resolved_default.tg, 128);
    assert!(!resolved_default.now);
    assert!(!resolved_default.dry_run);
    assert!(!resolved_default.json_out);

    let custom_cfg = BenchSpeedConfig {
        modes: "raw".to_string(),
        repeats: 3,
        pp: 256,
        tg: 64,
        ..Default::default()
    };
    let from_cfg = d.resolve(&custom_cfg).unwrap();
    assert_eq!(from_cfg.mode, "raw");
    assert_eq!(from_cfg.repeats, 3);
    assert_eq!(from_cfg.pp, 256);
    assert_eq!(from_cfg.tg, 64);

    let o = parse_args(&args(&[
        "qwen4",
        "--mode=served",
        "--repeats",
        "7",
        "--pp=1024",
        "--tg",
        "256",
        "--now",
        "--dry-run",
        "--json",
    ]))
    .unwrap();
    let overridden = o.resolve(&custom_cfg).unwrap();
    assert_eq!(overridden.models, vec!["qwen4"]);
    assert_eq!(overridden.mode, "served");
    assert_eq!(overridden.repeats, 7);
    assert_eq!(overridden.pp, 1024);
    assert_eq!(overridden.tg, 256);
    assert!(overridden.now);
    assert!(overridden.dry_run);
    assert!(overridden.json_out);
}

#[test]
fn parse_rejects_bad_flags() {
    assert_eq!(parse_args(&args(&["--help"])), Err(0));
    assert_eq!(
        parse_args(&args(&["--mode", "served"]))
            .unwrap()
            .mode
            .as_deref(),
        Some("served")
    );
    assert_eq!(
        parse_args(&args(&["--mode", "both"]))
            .unwrap()
            .mode
            .as_deref(),
        Some("both")
    );
    assert_eq!(parse_args(&args(&["--mode", "invalid"])), Err(2));
    assert_eq!(parse_args(&args(&["--repeats", "0"])), Err(2));
    assert_eq!(parse_args(&args(&["--nope"])), Err(2));
}

#[test]
fn dry_run_json_is_structured() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-speed-dry-json");
    let gguf = dir.join("qwen4-IQ4_XS.gguf");
    std::fs::write(&gguf, b"gguf-bytes").unwrap();
    let mut models = BTreeMap::new();
    models.insert(
        "qwen4".to_string(),
        ModelSpec {
            source: Some(gguf.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    let cfg = Config {
        models,
        ..Default::default()
    };
    let opts = parse_args(&args(&["--dry-run", "--json"]))
        .unwrap()
        .resolve(&cfg.bench.speed)
        .unwrap();
    let selected = select_models(&cfg, &[]).unwrap();
    let out: Value = serde_json::from_str(&render_dry_run_json(
        &opts,
        &cfg.bench.speed,
        "02:00..08:00",
        &Ok(()),
        &selected,
        &dir,
    ))
    .unwrap();
    assert_eq!(out["schema"], 1);
    assert_eq!(out["dry_run"], true);
    assert_eq!(out["window"]["allowed"], true);
    assert_eq!(out["models"][0]["model"], "qwen4");
    assert_eq!(out["models"][0]["raw_ready"], true);
    assert_eq!(out["models"][0]["file_bytes"], 10);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batch_isolates_failures_and_renders_output() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-speed-batch");
    let gguf = dir.join("qwen4-IQ4_XS.gguf");
    std::fs::write(&gguf, b"gguf-bytes").unwrap();
    let mut models = BTreeMap::new();
    models.insert(
        "qwen4".to_string(),
        ModelSpec {
            source: Some(gguf.to_string_lossy().into_owned()),
            context: Some(131072),
            ..Default::default()
        },
    );
    models.insert(
        "missing".to_string(),
        ModelSpec {
            source: Some("org/missing:Q4_K_M".to_string()),
            ..Default::default()
        },
    );
    let cfg = Config {
        models,
        profile: Some("llamacpp-single".to_string()),
        ..Default::default()
    };
    let opts = parse_args(&args(&["--mode", "raw"]))
        .unwrap()
        .resolve(&cfg.bench.speed)
        .unwrap();
    let selected = select_models(&cfg, &[]).unwrap();
    let fake_json = json!([
        {
            "build_number": 13146,
            "backends": "Vulkan",
            "gpu_info": "Generic RDNA3 GPU",
            "model_type": "qwen4 35B-A3B IQ4_XS",
            "model_filename": "qwen4-IQ4_XS.gguf",
            "n_prompt": 512,
            "n_gen": 0,
            "avg_ts": 2899.1
        },
        {
            "build_number": 13146,
            "backends": "Vulkan",
            "gpu_info": "Generic RDNA3 GPU",
            "model_type": "qwen4 35B-A3B IQ4_XS",
            "model_filename": "qwen4-IQ4_XS.gguf",
            "n_prompt": 0,
            "n_gen": 128,
            "avg_ts": 128.7,
            "stddev_ts": 0.19
        }
    ])
    .to_string();

    let local_hw = (Some("RDNA3".to_string()), Some(24.0));
    let (rows, skipped) = run_raw_batch_with_energy(
        &cfg,
        &opts,
        &selected,
        &dir,
        "2026-12-26T07:32:00Z",
        &local_hw,
        None,
        &mut |_p, _a| Ok(fake_json.clone()),
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(skipped.len(), 1);
    assert_eq!(rows[0].active_params_b, Some(3.0));
    assert_eq!(rows[0].gpu_memory_gib, Some(24.0));
    let table = render_table(&rows, &skipped);
    assert!(table.contains("raw"));
    assert!(table.contains("qwen4"));
    assert!(table.contains("MoE"));
    assert!(table.contains("128.7"));
    assert!(table.contains("skipped missing"));

    let out_json: Value = serde_json::from_str(&render_json(&rows, &skipped)).unwrap();
    assert_eq!(out_json["schema"], 1);
    assert_eq!(out_json["results"][0]["model"], "qwen4");
    assert_eq!(out_json["results"][0]["active_params_b"], 3.0);
    assert_eq!(out_json["results"][0]["hardware"]["gpu_class"], "RDNA3");
    assert_eq!(out_json["results"][0]["hardware"]["gpu_memory_gib"], 24.0);
    assert_eq!(out_json["skipped"][0]["model"], "missing");

    let _ = std::fs::remove_dir_all(&dir);
}
