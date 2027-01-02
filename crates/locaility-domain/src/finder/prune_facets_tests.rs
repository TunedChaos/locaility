// crates/locaility-domain/src/finder/prune_facets_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for facet-aware and media-runtime model pruning.

use std::collections::BTreeMap;
use std::fs;

use serde_json::{json, Value};

use crate::config::Config;
use crate::finder::prune::{cmd_prune, plan_prune_from_state_dir, plan_prune_with_all_scorecards};
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::facet_store::{
    record_facet_lineage_outcome, FacetScorecard, FacetScorecardKey,
};
use crate::scorecard::store::open_readwrite;
use crate::scorecard::{ModelScorecard, ScorecardKey};
use crate::selector::Tier;

#[allow(clippy::too_many_arguments)]
fn base_card(
    node: &str,
    fp: &str,
    model: &str,
    tier: Tier,
    alpha: f64,
    beta: f64,
    runs: u64,
    escalations: u64,
    wh: f64,
) -> ModelScorecard {
    ModelScorecard {
        key: ScorecardKey::new(node, fp, model, tier),
        alpha,
        beta,
        ewma_latency_ms: 600.0,
        ewma_tok_s: 95.0,
        ewma_wh: wh,
        ewma_cloud_reviews: 0.0,
        total_runs: runs,
        escalations,
        is_seeded: true,
        prior_source: "empirical".into(),
        last_used_at: Some("2027-01-01T00:00:00Z".into()),
        updated_at: "2027-01-01T00:00:00Z".into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn facet_lineage_cards(
    node: &str,
    fp: &str,
    model: &str,
    leaf_facet: &str,
    tier: Tier,
    alpha: f64,
    beta: f64,
    tok_s: f64,
    runs: u64,
    escalations: u64,
    wh: f64,
) -> Vec<FacetScorecard> {
    let parsed = crate::facets::FacetPath::parse(leaf_facet).expect("valid facet");
    parsed
        .ancestors_leaf_to_root()
        .into_iter()
        .map(|anc| FacetScorecard {
            key: FacetScorecardKey::new(node, fp, model, anc.as_str(), tier),
            alpha,
            beta,
            ewma_latency_ms: 420.0,
            ewma_tok_s: tok_s,
            ewma_wh: wh,
            total_runs: runs,
            escalations,
            last_used_at: Some("2027-01-01T00:00:00Z".into()),
            updated_at: "2027-01-01T00:00:00Z".into(),
        })
        .collect()
}

#[test]
fn media_models_without_base_scorecards_protect_tts_leader_populate_wh_and_rank_flaky_peer_dominated(
) {
    let cfg = json!({
        "default_model": "default-coder",
        "models_cleanup": {
            "prune_unused": true,
            "window_days": 30,
            "min_requests": 1,
            "keep_models": []
        },
        "models": {
            "default-coder": {"size_gib": 14.0, "capabilities": ["code"]},
            "piper-fast": {"size_gib": 0.12, "runtime": "piper"},
            "piper-flaky": {"size_gib": 0.15, "runtime": "piper"},
            "whisper-sole": {"size_gib": 1.50, "runtime": "whispercpp"}
        }
    });

    let mut fcards = Vec::new();
    // piper-fast has 2 calibrate runs (0.0 Wh) on bare fp_l + 6 live proxy runs (0.018 Wh) on fp_l:cpu:piper.
    fcards.extend(facet_lineage_cards(
        "local",
        "fp_l",
        "piper-fast",
        "audio/speech/tts",
        Tier::Small,
        4.5,
        2.5,
        180.0,
        2,
        0,
        0.0,
    ));
    fcards.extend(facet_lineage_cards(
        "local",
        "fp_l:cpu:piper",
        "piper-fast",
        "audio/speech/tts",
        Tier::Small,
        8.5,
        2.5,
        240.0,
        6,
        0,
        0.018,
    ));
    // piper-flaky fails 5/6 runs on audio/speech/tts.
    fcards.extend(facet_lineage_cards(
        "local",
        "fp_l:cpu:piper",
        "piper-flaky",
        "audio/speech/tts",
        Tier::Small,
        3.5,
        7.5,
        110.0,
        6,
        0,
        0.025,
    ));
    // whisper-sole is the only STT model; shares audio/speech and audio roll-up ancestors with piper-fast.
    fcards.extend(facet_lineage_cards(
        "local",
        "fp_l:cpu:whispercpp",
        "whisper-sole",
        "audio/speech/stt",
        Tier::Small,
        3.5,
        7.5,
        1.2,
        6,
        0,
        0.040,
    ));

    let report = plan_prune_with_all_scorecards(&cfg, &BTreeMap::new(), &[], &fcards, None, None);

    let whisper = report
        .kept
        .iter()
        .find(|k| k.name == "whisper-sole")
        .expect("sole whispercpp model must be kept");
    assert!(whisper.sole_provider);
    assert!(
        whisper.reason.contains("sole provider") && whisper.reason.contains("audio/speech/stt"),
        "unexpected whisper-sole reason: {}",
        whisper.reason
    );

    let piper_fast = report
        .kept
        .iter()
        .find(|k| k.name == "piper-fast")
        .expect("top TTS facet performer must be kept");
    assert!(!piper_fast.dominated);
    assert!(
        piper_fast.reason.contains("audio/speech/tts"),
        "expected audio/speech/tts in reason, got: {}",
        piper_fast.reason
    );
    assert_eq!(piper_fast.avg_wh, Some(0.018));

    assert_eq!(report.candidates.len(), 1);
    let flaky = &report.candidates[0];
    assert_eq!(flaky.name, "piper-flaky");
    assert!(flaky.dominated);
    assert!(flaky.reason.contains("audio/speech/tts"));
    assert!(flaky.empirical_pass_rate.is_some());
    assert_eq!(flaky.escalation_rate, Some(0.0));
    assert_eq!(flaky.avg_wh, Some(0.025));
}

#[test]
fn leaf_specialty_leader_is_protected_even_when_trailing_generalist_on_coarse_large_tier() {
    let cfg = json!({
        "default_model": "qwen-generalist",
        "models_cleanup": {
            "prune_unused": true,
            "window_days": 30,
            "min_requests": 1,
            "keep_models": []
        },
        "models": {
            "qwen-generalist": {"size_gib": 30.0, "roles": ["code"]},
            "rust-specialist-lora": {
                "size_gib": 26.0,
                "roles": ["code"],
                "facets": ["code/systems/rust"]
            },
            "dominated-coder": {"size_gib": 14.0, "roles": ["code"]}
        }
    });

    let bcards = vec![
        base_card(
            "local",
            "fp_l",
            "qwen-generalist",
            Tier::Large,
            24.0,
            1.0,
            20,
            0,
            0.30,
        ),
        base_card(
            "local",
            "fp_l",
            "rust-specialist-lora",
            Tier::Large,
            12.0,
            3.0,
            10,
            0,
            0.28,
        ),
        base_card(
            "local",
            "fp_l",
            "dominated-coder",
            Tier::Large,
            7.5,
            7.5,
            10,
            0,
            0.32,
        ),
    ];

    let mut fcards = Vec::new();
    fcards.extend(facet_lineage_cards(
        "local",
        "fp_l",
        "rust-specialist-lora",
        "code/systems/rust",
        Tier::Large,
        10.5,
        1.0,
        130.0,
        8,
        0,
        0.12,
    ));
    fcards.extend(facet_lineage_cards(
        "local",
        "fp_l",
        "qwen-generalist",
        "code/systems/rust",
        Tier::Large,
        7.2,
        2.8,
        70.0,
        5,
        0,
        0.25,
    ));

    let without_facets =
        plan_prune_with_all_scorecards(&cfg, &BTreeMap::new(), &bcards, &[], None, None);
    let rust_without_facets = without_facets
        .candidates
        .iter()
        .find(|c| c.name == "rust-specialist-lora")
        .expect("without facets, 26 GiB specialist must be dominated on coarse large tier");
    assert!(rust_without_facets.dominated);

    let report =
        plan_prune_with_all_scorecards(&cfg, &BTreeMap::new(), &bcards, &fcards, None, None);

    let rust_spec = report
        .kept
        .iter()
        .find(|k| k.name == "rust-specialist-lora")
        .expect("leaf specialty leader must be kept");
    assert!(!rust_spec.dominated);
    assert!(
        rust_spec.reason.contains("code/systems/rust"),
        "expected code/systems/rust specialty protection, got: {}",
        rust_spec.reason
    );

    let cand_names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(cand_names, vec!["dominated-coder"]);
    assert!(report.candidates[0].dominated);
}

#[test]
fn plan_prune_from_state_dir_reads_remote_worker_facet_scorecards_and_enforces_consent() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("locaility-prune-remote-facets");
    let cfg_val = json!({
        "runtime": "static",
        "default_model": "default-coder",
        "models_cleanup": {"prune_unused": true, "window_days": 30, "min_requests": 1},
        "nodes": {
            "worker-3900x": {
                "url": "http://127.0.0.1:18770",
                "allow_plaintext": true
            }
        },
        "models": {
            "default-coder": {"size_gib": 12.0, "capabilities": ["code"]},
            "sd-xl-good": {"size_gib": 4.5, "runtime": "sdcpp"},
            "sd-bad": {"size_gib": 2.2, "runtime": "sdcpp"}
        }
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_val).unwrap(),
    )
    .unwrap();
    let parsed = Config::from_value(&cfg_val).unwrap();
    let conn = open_readwrite(&dir).unwrap();
    for _ in 0..6 {
        record_facet_lineage_outcome(
            &conn,
            "worker-3900x",
            "fp_w:gpu:sdcpp",
            "sd-xl-good",
            Some("art-2d/raster/illustration"),
            Tier::Medium,
            true,
            false,
            Some(1800.0),
            Some(90.0),
            Some(0.11),
            &parsed.router,
        )
        .unwrap();
        record_facet_lineage_outcome(
            &conn,
            "worker-3900x",
            "fp_w:gpu:sdcpp",
            "sd-bad",
            Some("art-2d/raster/illustration"),
            Tier::Medium,
            false,
            true,
            Some(3200.0),
            Some(30.0),
            Some(0.24),
            &parsed.router,
        )
        .unwrap();
    }
    drop(conn);

    let report = plan_prune_from_state_dir(&dir, &cfg_val, None, None);
    let sd_good = report
        .kept
        .iter()
        .find(|k| k.name == "sd-xl-good")
        .expect("remote worker art-2d leader must be kept");
    assert!(sd_good.reason.contains("art-2d/raster/illustration"));
    assert!(sd_good.reason.contains("worker-3900x"));

    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.candidates[0].name, "sd-bad");
    assert!(report.candidates[0].dominated);

    assert_eq!(cmd_prune(&["--apply".into()], &dir).unwrap(), 2);
    assert_eq!(
        cmd_prune(&["--apply".into(), "--yes".into()], &dir).unwrap(),
        0
    );
    let after: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    let models = after["models"].as_object().unwrap();
    assert!(models.contains_key("sd-xl-good"));
    assert!(!models.contains_key("sd-bad"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mixed_cli_tts_aliases_and_multi_base_fp_preserve_arm_suffix_and_compete_cleanly() {
    let cfg = json!({
        "default_model": "default-coder",
        "models_cleanup": {"prune_unused": true, "window_days": 30, "min_requests": 1},
        "models": {
            "default-coder": {"size_gib": 14.0, "capabilities": ["code"]},
            "piper-cli": {
                "size_gib": 0.10,
                "runtime": "piper",
                "capabilities": ["text-to-speech"],
                "roles": ["text-to-speech"]
            },
            "piper-minimal": {
                "size_gib": 0.15,
                "runtime": "piper"
            }
        }
    });

    let mut fcards = Vec::new();
    // Stale hardware fingerprint fp_old had a lucky run, while current fp_new has 6 failures for piper-minimal.
    fcards.extend(facet_lineage_cards(
        "worker-3900x",
        "fp_old",
        "piper-minimal",
        "audio/speech/tts",
        Tier::Small,
        4.5,
        2.5,
        150.0,
        2,
        0,
        0.01,
    ));
    fcards.extend(facet_lineage_cards(
        "worker-3900x",
        "fp_new:cpu:piper",
        "piper-cli",
        "audio/speech/tts",
        Tier::Small,
        8.5,
        2.5,
        210.0,
        6,
        0,
        0.015,
    ));
    fcards.extend(facet_lineage_cards(
        "worker-3900x",
        "fp_new:cpu:piper",
        "piper-minimal",
        "audio/speech/tts",
        Tier::Small,
        3.5,
        7.5,
        95.0,
        6,
        0,
        0.022,
    ));

    let report = plan_prune_with_all_scorecards(&cfg, &BTreeMap::new(), &[], &fcards, None, None);
    let cli_kept = report
        .kept
        .iter()
        .find(|k| k.name == "piper-cli")
        .expect("piper-cli leader must be kept");
    assert!(
        !cli_kept.sole_provider,
        "CLI text-to-speech and minimal piper must share canonical TTS capability ownership"
    );
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.candidates[0].name, "piper-minimal");
    assert!(report.candidates[0].dominated);
}
