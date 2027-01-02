// crates/locaility-server/src/bench/auto_probe_media_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Facet pain-signal filtering and dedicated media runtime routing tests for
//! `auto_probe`.

use super::*;
use crate::scorecard::facet_store::record_facet_lineage_outcome;

#[test]
fn facet_pain_signals_ignore_uninstalled_and_dominated_non_escalating_models() {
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
