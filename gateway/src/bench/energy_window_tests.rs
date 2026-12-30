// gateway/src/bench/energy_window_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! TDD tests for Phase 4 `1 Hz` auto-tared benchmark wall-power integration,
//! clamping when active watts dip below pre-run tare, `GET /admin/energy/sample`,
//! and `locaility bench submit` physical energy scrubbing without tariff leaks.

use serde_json::json;

use crate::bench::energy_window::{integrate_power_window, IdleTare, PowerPoint};
use crate::bench::submit_scrub::build_scrubbed_run;

#[test]
fn trapezoidal_power_window_integrates_active_delta_and_joules_per_token() {
    let tare = IdleTare {
        wall_w: Some(160.0),
        gpu_w: Some(20.0),
        cpu_w: Some(15.0),
    };
    let samples = vec![
        (
            1_000,
            PowerPoint {
                wall_w: Some(460.0),
                gpu_w: Some(260.0),
                cpu_w: Some(55.0),
            },
        ),
        (
            2_000,
            PowerPoint {
                wall_w: Some(460.0),
                gpu_w: Some(260.0),
                cpu_w: Some(55.0),
            },
        ),
        (
            4_000,
            PowerPoint {
                wall_w: Some(460.0),
                gpu_w: Some(260.0),
                cpu_w: Some(55.0),
            },
        ),
    ];
    // 3 seconds at 460W raw (1380 J = 0.383333 Wh), 300W active delta (900 J = 0.25 Wh), 180 tokens -> 5.0 J/tok.
    let summary =
        integrate_power_window("local", &tare, &samples, 180, Some(0.20)).expect("integrated");
    assert_eq!(summary.idle_wall_w, Some(160.0));
    assert_eq!(summary.median_wall_w, Some(460.0));
    assert_eq!(summary.active_wall_w, Some(300.0));
    assert_eq!(summary.peak_wall_w, Some(460.0));
    assert!((summary.active_wall_joules.unwrap() - 900.0).abs() < 1e-3);
    assert!((summary.active_wall_wh.unwrap() - 0.25).abs() < 1e-4);
    assert!((summary.joules_per_token.unwrap() - 5.0).abs() < 1e-3);
    assert!(summary.electricity_cost_usd.unwrap() > 0.0);
}

#[test]
fn power_window_clamps_negative_delta_when_monitor_sleeps_mid_run() {
    let tare = IdleTare {
        wall_w: Some(220.0),
        gpu_w: None,
        cpu_w: None,
    };
    let samples = vec![
        (
            0,
            PowerPoint {
                wall_w: Some(190.0),
                gpu_w: None,
                cpu_w: None,
            },
        ),
        (
            2_000,
            PowerPoint {
                wall_w: Some(180.0),
                gpu_w: None,
                cpu_w: None,
            },
        ),
    ];
    let summary = integrate_power_window("local", &tare, &samples, 100, None).expect("clamped");
    assert_eq!(summary.active_wall_w, Some(0.0));
    assert_eq!(summary.active_wall_wh, Some(0.0));
    assert_eq!(summary.joules_per_token, Some(0.0));
}

#[test]
fn power_window_handles_single_sample_and_unsorted_timestamps() {
    let tare = IdleTare {
        wall_w: Some(100.0),
        gpu_w: None,
        cpu_w: None,
    };
    let single = vec![(
        5_000,
        PowerPoint {
            wall_w: Some(320.0),
            gpu_w: Some(180.0),
            cpu_w: None,
        },
    )];
    let one = integrate_power_window("local", &tare, &single, 50, None).expect("single sample");
    assert_eq!(one.sample_count, 1);
    assert_eq!(one.duration_s, 0.0);
    assert_eq!(one.median_wall_w, Some(320.0));
    assert_eq!(one.active_wall_w, Some(220.0));
    assert_eq!(one.wall_wh, None);
    assert_eq!(one.joules_per_token, None);

    let unsorted = vec![
        (
            3_000,
            PowerPoint {
                wall_w: Some(300.0),
                gpu_w: None,
                cpu_w: None,
            },
        ),
        (
            1_000,
            PowerPoint {
                wall_w: Some(300.0),
                gpu_w: None,
                cpu_w: None,
            },
        ),
    ];
    let sorted =
        integrate_power_window("worker-3900x", &tare, &unsorted, 100, None).expect("unsorted");
    assert_eq!(sorted.node, "worker-3900x");
    assert_eq!(sorted.duration_s, 2.0);
    assert_eq!(sorted.joules_per_token, Some(4.0));
}

#[test]
fn submit_scrub_preserves_physical_wall_power_and_strips_personal_tariffs() {
    let raw = json!({
        "measured_date": "2026-12-29",
        "locaility_version": "0.11.10",
        "models": [{
            "arm": "local",
            "provider": "local",
            "model": "qwen4",
            "effort_effective": "local",
            "max_tokens": 8192,
            "max_rounds": 4,
            "cost_per_kwh": 0.16,
            "currency": "USD",
            "summary": {
                "median_ttft_ms": 140.0,
                "median_ttft_visible_ms": 380.0,
                "median_eff_tok_per_sec": 124.2,
                "median_overall_tok_per_sec": 115.0,
                "total_wall_ms": 9000,
                "tokens_in": 500,
                "tokens_out_total": 1200,
                "tokens_visible": 800,
                "tokens_thinking": 400,
                "total_cost_usd": 0.0,
                "idle_wall_w": 155.0,
                "median_wall_w": 435.0,
                "active_wall_w": 280.0,
                "peak_wall_w": 480.0,
                "wall_wh": 1.0875,
                "active_wall_wh": 0.7,
                "joules_per_token": 2.1,
                "cost_per_kwh": 0.16,
                "electricity_cost_usd": 0.000174
            },
            "tasks": [{
                "id": "code-semver",
                "tier": "routine",
                "passed": true,
                "passed_first_pass": true,
                "escalated": false,
                "rounds": 1,
                "ttft_ms": 140.0,
                "wall_ms": 9000,
                "tokens_out": 1200,
                "tokens_thinking": 400,
                "cost_usd": 0.0,
                "mean_wall_w": 435.0,
                "active_wall_w": 280.0,
                "wall_joules": 3915.0,
                "cost_per_kwh": 0.16,
                "currency": "USD",
                "ups_serial": "ABC123456",
                "electricity_cost_usd": 0.000174
            }]
        }]
    });

    let (_rel, doc) = build_scrubbed_run(
        &raw,
        None,
        "ab-v0.11",
        Some("Q4_K_M"),
        "balanced",
        "gpu-24g",
        "vulkan",
    )
    .expect("scrub succeeds");
    assert_eq!(doc["summary"]["idle_wall_w"], 155.0);
    assert_eq!(doc["summary"]["median_wall_w"], 435.0);
    assert_eq!(doc["summary"]["active_wall_w"], 280.0);
    assert_eq!(doc["summary"]["peak_wall_w"], 480.0);
    assert_eq!(doc["summary"]["wall_wh"], 1.0875);
    assert_eq!(doc["summary"]["active_wall_wh"], 0.7);
    assert_eq!(doc["summary"]["joules_per_token"], 2.1);
    assert!(doc["summary"].get("cost_per_kwh").is_none());
    assert!(doc["summary"].get("electricity_cost_usd").is_none());
    assert!(doc.get("cost_per_kwh").is_none());
    assert!(doc.get("currency").is_none());
    assert_eq!(doc["tasks"][0]["mean_wall_w"], 435.0);
    assert_eq!(doc["tasks"][0]["active_wall_w"], 280.0);
    assert_eq!(doc["tasks"][0]["wall_joules"], 3915.0);
    assert!(doc["tasks"][0].get("electricity_cost_usd").is_none());
    assert!(doc["tasks"][0].get("cost_per_kwh").is_none());
    assert!(doc["tasks"][0].get("currency").is_none());
    assert!(doc["tasks"][0].get("ups_serial").is_none());
}

#[test]
fn speed_table_renders_wall_power_summary_line_when_energy_present() {
    use crate::bench::speed_store::SpeedBenchRow;
    let row = SpeedBenchRow {
        id: None,
        measured_at: "2026-12-29T22:00:00Z".to_string(),
        mode: "served".to_string(),
        model: "qwen4".to_string(),
        hf_repo: None,
        quant: Some("Q4_K_M".to_string()),
        file_bytes: None,
        arch: Some("dense".to_string()),
        active_params_b: None,
        ctx: Some(32768),
        backend: Some("vulkan".to_string()),
        device: None,
        backend_build: Some("b5100".to_string()),
        profile: Some("vulkan".to_string()),
        gpu_class: None,
        gpu_memory_gib: None,
        pp_tok_s: Some(1800.0),
        tg_tok_s: Some(124.2),
        tg_stddev: Some(1.1),
        ttft_ms: Some(135.0),
        repeats: 3,
        details: json!({
            "energy": {
                "node": "local",
                "median_wall_w": 438.5,
                "active_wall_w": 276.0,
                "wall_wh": 0.4872,
                "joules_per_token": 2.24
            }
        }),
    };
    let table = crate::bench::speed::render_table(&[row], &[]);
    assert!(
        table.contains("wall power: 438.5 W (active +276.0 W, 0.4872 Wh, 2.24 J/tok)"),
        "table output missing wall power line:\n{table}"
    );
}

#[test]
fn power_window_filters_nan_samples_clamps_stalled_gaps_and_guards_empty_node_pin() {
    let tare = IdleTare {
        wall_w: Some(100.0),
        gpu_w: None,
        cpu_w: None,
    };
    let samples = vec![
        (
            1_000,
            PowerPoint {
                wall_w: Some(300.0),
                gpu_w: Some(150.0),
                cpu_w: None,
            },
        ),
        (
            2_000,
            PowerPoint {
                wall_w: Some(f64::NAN),
                gpu_w: Some(150.0),
                cpu_w: None,
            },
        ),
        (
            122_000,
            PowerPoint {
                wall_w: Some(300.0),
                gpu_w: Some(150.0),
                cpu_w: None,
            },
        ),
    ];
    let summary =
        integrate_power_window("local", &tare, &samples, 100, None).expect("NaN-safe summary");
    assert!(
        summary.wall_joules.unwrap().is_finite(),
        "wall_joules poisoned by NaN"
    );
    // 120s stalled gap must be clamped (<= 15s * 300W = 4500 J, not 36000 J).
    assert!(
        summary.wall_joules.unwrap() <= 5_000.0,
        "stalled sampler gap was not clamped: {:?}",
        summary.wall_joules
    );

    let mut models = std::collections::BTreeMap::new();
    models.insert(
        "m".to_string(),
        crate::config::ModelSpec {
            pin: Some(json!("node:   ")),
            ..Default::default()
        },
    );
    let cfg = crate::config::Config {
        models,
        ..Default::default()
    };
    assert_eq!(
        crate::bench::energy_window::resolve_target_node(&cfg, "m"),
        "local",
        "empty 'node:' pin must fall back to 'local'"
    );
    assert_eq!(
        crate::bench::energy_window::encode_query_component("worker 1&evil=2"),
        "worker%201%26evil%3D2"
    );
}
