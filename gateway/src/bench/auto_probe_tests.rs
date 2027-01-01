// gateway/src/bench/auto_probe_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for cooperative idle micro-calibration, Challenger Radar pain
//! signals, and specialty facet idle arm discovery.

use super::*;
use crate::bench::auto_probe_facets::{
    bench_role_required_modalities, bench_role_to_canonical_facet, find_uncalibrated_specialty_arms,
};
use crate::bench::calibrate::record_bench_cases_with_role;
use crate::bench::stream::CaseResult;
use crate::config::ModelSpec;
use crate::facets::Modality;
use crate::scorecard::facet_store::{get_facet_scorecard, FacetScorecardKey};
use crate::scorecard::store::{apply_task_outcome, get_scorecard, open_readonly, open_readwrite};
use crate::scorecard::TaskOutcome;

#[test]
fn eligibility_pauses_on_battery_and_traffic_and_boosts_in_quiet_hours() {
    let cfg = Config::default();
    assert_eq!(
        check_idle_probe_eligibility(&cfg, 0, 0, 0, 500, true, true, 2000, 0, false),
        Err("ups_on_battery")
    );
    assert_eq!(
        check_idle_probe_eligibility(&cfg, 1, 0, 0, 500, false, false, 2000, 0, false),
        Err("traffic_active")
    );
    assert_eq!(
        check_idle_probe_eligibility(&cfg, 0, 0, 0, 200, false, false, 2000, 1500, false),
        Err("cooldown_active")
    );
    assert_eq!(
        check_idle_probe_eligibility(&cfg, 0, 0, 0, 200, false, false, 2500, 1500, false),
        Ok(1)
    );
    assert_eq!(
        check_idle_probe_eligibility(&cfg, 0, 0, 0, 100, false, true, 1650, 1500, false),
        Ok(2)
    );
}

#[test]
fn pain_signals_detect_missing_medium_tier_and_underutilized_worker() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-radar-pain");
    let mut cfg = Config {
        runtime: "static".into(),
        ..Config::default()
    };
    cfg.models.insert(
        "tiny-1b".into(),
        ModelSpec {
            params_b: Some(1.0),
            memory_gib: 1.5,
            roles: vec!["triage".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "big-35b".into(),
        ModelSpec {
            params_b: Some(35.0),
            memory_gib: 19.5,
            roles: vec!["code".into(), "writing".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "worker-gpu".into(),
            node: "worker-3900x".into(),
            memory_gib: 6.0,
            ..SlotSnapshot::default()
        },
    ];
    let sigs = detect_pain_signals(&cfg, &slots, &dir);
    assert!(sigs
        .iter()
        .any(|s| s.kind == "missing_tier" && s.tier == "medium"));
    assert!(sigs.iter().any(|s| s.kind == "worker_slot_underutilized"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pain_signals_ignore_out_of_tier_benchmarks_when_tier_has_strong_incumbent() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-radar-tier-scoped");
    let mut cfg = Config {
        runtime: "static".into(),
        ..Config::default()
    };
    cfg.models.insert(
        "tiny-0.6b".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 2.65,
            roles: vec!["triage".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "writer-14b".into(),
        ModelSpec {
            tier: Some("medium".into()),
            memory_gib: 11.5,
            roles: vec!["writing".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "coder-30b".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 18.9,
            roles: vec!["code".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        ..SlotSnapshot::default()
    }];
    let hw_fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();
    for i in 0..10 {
        for (m, t, pass) in [
            ("tiny-0.6b", Tier::Small, true),
            ("tiny-0.6b", Tier::Large, i < 3),
            ("writer-14b", Tier::Medium, true),
            ("coder-30b", Tier::Large, true),
            ("coder-30b", Tier::Small, i < 5),
        ] {
            apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: ScorecardKey::new("local", &hw_fp, m, t),
                    local_passed: pass,
                    cloud_reviews: 0,
                    escalated_to_cloud: false,
                    latency_ms: Some(500.0),
                    tok_s: Some(120.0),
                    measured_wh: Some(0.05),
                    is_bootstrap_seed: true,
                    prior_source: Some("bench_calibrate".into()),
                },
                &cfg.router,
            )
            .unwrap();
        }
    }
    drop(conn);

    let sigs = detect_pain_signals(&cfg, &slots, &dir);
    assert!(
        sigs.is_empty(),
        "healthy native-tier leaders must not emit out-of-tier high_escalation noise: {sigs:?}"
    );

    let conn = open_readwrite(&dir).unwrap();
    for _ in 0..20 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &hw_fp, "coder-30b", Tier::Large),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(900.0),
                tok_s: Some(90.0),
                measured_wh: Some(0.08),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }
    drop(conn);
    let degraded = detect_pain_signals(&cfg, &slots, &dir);
    assert!(
        degraded
            .iter()
            .any(|s| s.kind == "high_escalation" && s.tier == "large"),
        "degraded native-tier leader must emit high_escalation: {degraded:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn specialty_role_mapping_and_idle_arm_discovery_populate_facet_scorecards() {
    assert_eq!(
        bench_role_to_canonical_facet("openusd-3d-v1").as_deref(),
        Some("spatial-3d/scene/openusd")
    );
    assert_eq!(
        bench_role_to_canonical_facet("accounting").as_deref(),
        Some("business/accounting/reconciliation")
    );
    assert_eq!(
        bench_role_required_modalities("vision-v1"),
        &[Modality::Text, Modality::ImageIn]
    );
    assert_eq!(
        bench_role_required_modalities("vision-vqa-v1"),
        &[Modality::Text, Modality::ImageIn]
    );
    assert_eq!(
        bench_role_to_canonical_facet("code-rust-v1").as_deref(),
        Some("code/systems/rust")
    );
    assert_eq!(
        bench_role_to_canonical_facet("code-typescript").as_deref(),
        Some("code/web/typescript")
    );
    assert_eq!(
        bench_role_to_canonical_facet("research-synthesis").as_deref(),
        Some("research/synthesis/literature")
    );
    assert_eq!(
        bench_role_to_canonical_facet("audio-speech").as_deref(),
        Some("audio/speech/postprocess")
    );
    assert_eq!(
        bench_role_to_canonical_facet("audio-stt").as_deref(),
        Some("audio/speech/stt")
    );

    let dir = crate::kit::test_env::unique_temp_dir("locaility-specialty-probe");
    let mut cfg = Config {
        runtime: "static".into(),
        ..Config::default()
    };
    cfg.models.insert(
        "tiny-triage".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 2.0,
            roles: vec!["triage".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "usd-coder".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 18.0,
            roles: vec!["code".into()],
            facets: vec!["spatial-3d/scene/openusd".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        ready: true,
        model: Some("usd-coder".into()),
        ..SlotSnapshot::default()
    }];

    let (cal_before, total, uncal) = find_uncalibrated_specialty_arms(&cfg, &slots, &dir);
    assert_eq!(cal_before, 0);
    assert_eq!(total, 10); // tiny-triage skipped; text-only usd-coder excludes vision-vqa (11 - 1 = 10)
    assert_eq!(uncal[0].0, "usd-coder");
    assert_eq!(uncal[0].1, "openusd-3d"); // warm + explicit facet affinity prioritized first!

    let mut vlm_cfg = cfg.clone();
    vlm_cfg
        .models
        .get_mut("usd-coder")
        .unwrap()
        .modalities
        .extend(["text".into(), "image_in".into()]);
    let (_, vlm_total, _) = find_uncalibrated_specialty_arms(&vlm_cfg, &slots, &dir);
    assert_eq!(vlm_total, 11); // vision-capable model unlocks vision-vqa too

    let hw_fp = local_hardware_fingerprint(&cfg, &slots);
    let base_key = ScorecardKey::new("local", &hw_fp, "usd-coder", Tier::Large);
    let sample_results = vec![CaseResult {
        case_id: "usd-stage-header".into(),
        model: "usd-coder".into(),
        passed: true,
        detail: "ok".into(),
        ttft_ms: 25.0,
        elapsed_ms: 120.0,
        completion_tokens: 8,
        tok_s: 66.7,
        error: None,
    }];
    record_bench_cases_with_role(
        &dir,
        &cfg,
        &base_key,
        Some("openusd-3d"),
        &sample_results,
        None,
    );

    let conn = open_readonly(&dir).unwrap().unwrap();
    let leaf = get_facet_scorecard(
        &conn,
        &FacetScorecardKey::new(
            "local",
            &hw_fp,
            "usd-coder",
            "spatial-3d/scene/openusd",
            Tier::Large,
        ),
    )
    .unwrap()
    .expect("leaf facet scorecard recorded");
    assert_eq!(leaf.total_runs, 1);
    assert!(leaf.posterior_mean() > 0.55);

    let (cal_after, _, _) = find_uncalibrated_specialty_arms(&cfg, &slots, &dir);
    assert_eq!(cal_after, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pre_inference_transport_errors_do_not_penalize_model_or_facet_scorecards() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-probe-transport-err");
    let cfg = Config::default();
    let key = ScorecardKey::new("local", "fp_test", "qwen4", Tier::Large);
    drop(open_readwrite(&dir).unwrap());

    let transport_err = vec![CaseResult {
        case_id: "usd-stage-header".into(),
        model: "qwen4".into(),
        passed: false,
        detail: "transport".into(),
        ttft_ms: 0.0,
        elapsed_ms: 40.0,
        completion_tokens: 0,
        tok_s: 0.0,
        error: Some("HTTP 413 hardware_capacity_exceeded".into()),
    }];

    record_bench_cases_with_role(&dir, &cfg, &key, Some("openusd-3d"), &transport_err, None);
    crate::bench::calibrate::record_facet_only_cases(
        &dir,
        &cfg,
        &key,
        "openusd-3d",
        &transport_err,
    );

    let conn = open_readonly(&dir).unwrap().unwrap();
    assert!(
        get_scorecard(&conn, &key).unwrap().is_none(),
        "pre-inference transport errors must not create or penalize a model scorecard row"
    );
    assert!(
        get_facet_scorecard(
            &conn,
            &FacetScorecardKey::new(
                "local",
                "fp_test",
                "qwen4",
                "spatial-3d/scene/openusd",
                Tier::Large,
            ),
        )
        .unwrap()
        .is_none(),
        "pre-inference transport errors must not create or penalize a facet scorecard row"
    );
    drop(conn);

    let real_failure = vec![CaseResult {
        case_id: "usd-stage-header".into(),
        model: "qwen4".into(),
        passed: false,
        detail: "wrong header".into(),
        ttft_ms: 30.0,
        elapsed_ms: 400.0,
        completion_tokens: 12,
        tok_s: 45.0,
        error: None,
    }];
    record_bench_cases_with_role(&dir, &cfg, &key, Some("openusd-3d"), &real_failure, None);

    let conn = open_readonly(&dir).unwrap().unwrap();
    let leaf = get_facet_scorecard(
        &conn,
        &FacetScorecardKey::new(
            "local",
            "fp_test",
            "qwen4",
            "spatial-3d/scene/openusd",
            Tier::Large,
        ),
    )
    .unwrap()
    .expect("real model failure records a facet scorecard row");
    assert_eq!(leaf.total_runs, 1);
    assert!(leaf.beta > leaf.alpha);
    drop(conn);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn slot_transition_guard_detects_loading_or_unloading_slots() {
    let ready: Vec<serde_json::Value> = serde_json::from_str(r#"[{"state":"ready"}]"#).unwrap();
    assert!(!any_slot_transitioning(&ready));

    let loading: Vec<serde_json::Value> = serde_json::from_str(r#"[{"state":"loading"}]"#).unwrap();
    assert!(any_slot_transitioning(&loading));

    let unloading: Vec<serde_json::Value> =
        serde_json::from_str(r#"[{"state":"unloading"}]"#).unwrap();
    assert!(any_slot_transitioning(&unloading));
}

#[test]
fn facet_pain_signals_ignore_uninstalled_and_dominated_non_escalating_models() {
    use crate::scorecard::facet_store::record_facet_lineage_outcome;

    let dir = crate::kit::test_env::unique_temp_dir("locaility-radar-facet-filter");
    let mut cfg = Config {
        runtime: "static".into(),
        ..Config::default()
    };
    cfg.models.insert(
        "qwen4".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 18.0,
            roles: vec!["code".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "qwen3-4b".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 4.5,
            roles: vec!["triage".into(), "writing".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![SlotSnapshot {
        name: "local-gpu".into(),
        memory_gib: 22.0,
        ..SlotSnapshot::default()
    }];
    let hw_fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();

    // 1. Deleted/uninstalled model with poor historical probes and 0 escalations -> must be ignored.
    for _ in 0..6 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            &hw_fp,
            "deleted-swift-qwen4",
            Some("analytics/data/statistics"),
            Tier::Medium,
            false,
            false,
            Some(200.0),
            Some(40.0),
            Some(0.01),
            &cfg.router,
        )
        .unwrap();
    }

    // 2. Dominated secondary model (`qwen3-4b` 2/7 pass, 0 escalations) while `qwen4` passes 6/6 -> no signal.
    for i in 0..7 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            &hw_fp,
            "qwen3-4b",
            Some("research/synthesis/literature"),
            Tier::Large,
            i < 2,
            false,
            Some(200.0),
            Some(80.0),
            Some(0.01),
            &cfg.router,
        )
        .unwrap();
    }
    for _ in 0..6 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            &hw_fp,
            "qwen4",
            Some("research/synthesis/literature"),
            Tier::Large,
            true,
            false,
            Some(300.0),
            Some(60.0),
            Some(0.03),
            &cfg.router,
        )
        .unwrap();
    }

    // 3. Genuine uncovered weak facet (best installed model < 75% across >= 5 runs) -> must emit signal.
    for _ in 0..6 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            &hw_fp,
            "qwen4",
            Some("code/formal/proof"),
            Tier::Large,
            false,
            false,
            Some(350.0),
            Some(55.0),
            Some(0.03),
            &cfg.router,
        )
        .unwrap();
    }

    // 4. Installed model actively escalating (> 20% escalations) -> must emit signal.
    for i in 0..5 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            &hw_fp,
            "qwen3-4b",
            Some("research/synthesis/literature"),
            Tier::Medium,
            i < 2,
            i >= 2,
            Some(220.0),
            Some(75.0),
            Some(0.01),
            &cfg.router,
        )
        .unwrap();
    }
    drop(conn);

    let signals = detect_pain_signals(&cfg, &slots, &dir);
    let facet_sigs: Vec<_> = signals
        .iter()
        .filter(|s| s.kind == "facet_high_escalation")
        .collect();
    assert!(
        !facet_sigs
            .iter()
            .any(|s| s.summary.contains("deleted-swift-qwen4")),
        "uninstalled model must not trigger radar pain signal: {facet_sigs:?}"
    );
    assert!(
        !facet_sigs
            .iter()
            .any(|s| s.role.starts_with("research/synthesis") && s.tier == "large"),
        "facet covered >=75% by installed leader with 0 escalations must not alert: {facet_sigs:?}"
    );
    assert!(
        facet_sigs
            .iter()
            .any(|s| s.role == "code/formal/proof" && s.tier == "large"),
        "genuine weak facet must alert: {facet_sigs:?}"
    );
    assert!(
        facet_sigs
            .iter()
            .any(|s| s.role == "research/synthesis/literature" && s.tier == "medium"),
        "actively escalating installed model (>20%) must alert: {facet_sigs:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dedicated_media_runtimes_skip_chat_base_arms_and_match_only_binary_media_suites() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-media-probe-routing");
    let mut cfg = Config {
        runtime: "static".into(),
        ..Config::default()
    };
    cfg.models.insert(
        "whisper-turbo".into(),
        ModelSpec {
            runtime: Some("whispercpp".into()),
            memory_gib: 0.7,
            modalities: vec!["audio_in".into(), "text".into()],
            facets: vec!["audio/speech/stt".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "piper-lessac".into(),
        ModelSpec {
            runtime: Some("piper".into()),
            memory_gib: 0.25,
            modalities: vec!["audio_out".into()],
            facets: vec!["audio/speech/tts".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "sd15-q4".into(),
        ModelSpec {
            runtime: Some("sdcpp".into()),
            memory_gib: 2.65,
            modalities: vec!["image_out".into()],
            facets: vec!["art-2d/raster/illustration".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![SlotSnapshot {
        name: "local-gpu".into(),
        memory_gib: 22.0,
        ..SlotSnapshot::default()
    }];

    let (base_cal, base_total, base_uncal) = find_uncalibrated_arms(&cfg, &slots, &dir);
    assert_eq!((base_cal, base_total), (0, 0));
    assert!(base_uncal.is_empty());

    let (spec_cal, spec_total, mut spec_uncal) =
        find_uncalibrated_specialty_arms(&cfg, &slots, &dir);
    assert_eq!((spec_cal, spec_total), (0, 3));
    spec_uncal.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(spec_uncal[0].0, "piper-lessac");
    assert_eq!(spec_uncal[0].1, "audio-tts");
    assert_eq!(spec_uncal[1].0, "sd15-q4");
    assert_eq!(spec_uncal[1].1, "image-gen");
    assert_eq!(spec_uncal[2].0, "whisper-turbo");
    assert_eq!(spec_uncal[2].1, "audio-stt");

    // Add a Small chat LLM and verify live auto chat selection and bench calibrate
    // strictly separate chat LLMs from dedicated media runtimes.
    cfg.default_model = Some("qwen3-4b".into());
    cfg.models.insert(
        "qwen3-4b".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 4.5,
            roles: vec!["triage".into()],
            ..ModelSpec::default()
        },
    );
    let pick_chat = crate::selector::select_model(
        &cfg,
        &slots,
        &|_| true,
        &crate::selector::PickRequest {
            tier: Some(Tier::Small),
            ..crate::selector::PickRequest::default()
        },
    )
    .expect("chat auto selection succeeds");
    assert_eq!(
        pick_chat.model, "qwen3-4b",
        "chat selector must never pick smaller piper/whisper/sdcpp media runtimes"
    );

    let tts_cal =
        crate::bench::calibrate::pick_calibration_models(&cfg, "audio-tts", &[], 3, 22.0).unwrap();
    assert_eq!(tts_cal, vec!["piper-lessac".to_string()]);
    let stt_cal =
        crate::bench::calibrate::pick_calibration_models(&cfg, "audio-stt", &[], 3, 22.0).unwrap();
    assert_eq!(stt_cal, vec!["whisper-turbo".to_string()]);
    let img_cal =
        crate::bench::calibrate::pick_calibration_models(&cfg, "image-gen", &[], 3, 22.0).unwrap();
    assert_eq!(img_cal, vec!["sd15-q4".to_string()]);
    let triage_cal =
        crate::bench::calibrate::pick_calibration_models(&cfg, "triage", &[], 3, 22.0).unwrap();
    assert_eq!(triage_cal, vec!["qwen3-4b".to_string()]);

    let hw_fp = local_hardware_fingerprint(&cfg, &slots);
    let tts_key = ScorecardKey::new("local", &hw_fp, "piper-lessac", Tier::Small);
    record_bench_cases_with_role(
        &dir,
        &cfg,
        &tts_key,
        Some("audio-tts"),
        &[CaseResult {
            case_id: "tts-wav-short-status".into(),
            model: "piper-lessac".into(),
            passed: true,
            detail: "valid WAV".into(),
            ttft_ms: 45.0,
            elapsed_ms: 45.0,
            completion_tokens: 8,
            tok_s: 177.0,
            error: None,
        }],
        None,
    );
    let conn = open_readonly(&dir).unwrap().unwrap();
    assert!(
        get_scorecard(&conn, &tts_key).unwrap().is_none(),
        "dedicated media runtime must not seed base chat model_scorecards"
    );
    assert!(
        get_facet_scorecard(
            &conn,
            &FacetScorecardKey::new(
                "local",
                &hw_fp,
                "piper-lessac",
                "audio/speech/tts",
                Tier::Small
            ),
        )
        .unwrap()
        .is_some(),
        "dedicated media runtime must seed facet_scorecards"
    );
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir);
}
