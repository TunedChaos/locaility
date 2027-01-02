// crates/locaility-domain/src/scorecard/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `crate::scorecard`: idempotent SQLite migrations, Valkey queue
//! decoupling, weak-prior override within 5-10 runs, non-stationarity decay cap,
//! NaN/inf parameter guards, stale hardware detection, and retroactive escalation.

use std::collections::BTreeMap;

use rusqlite::{params, Connection};

use super::fingerprint::compute_hardware_fingerprint;
use super::store::{
    apply_task_outcome, get_scorecard, load_for_feasible, merge_remote_worker_summaries, migrate,
    open_readonly, open_readwrite, record_retroactive_cloud_feedback, record_retry_telemetry,
    seed_prior_if_absent, top_summaries_for_node, LoadScorecardsError,
};
use super::{ModelScorecard, ScorecardKey, TaskOutcome, TierScorecardSummary};
use crate::config::RouterConfig;
use crate::hardware::{GpuInfo, HardwareInfo, GIB};
use crate::kit::test_env::unique_temp_dir;
use crate::queue_store::{QueueBackendKind, QueueStore, QueueStoreConfig};
use crate::selector::{SlotSnapshot, Tier};

#[test]
fn scorecard_migration_idempotent_and_valkey_decoupled() {
    let dir = unique_temp_dir("locaility-scorecard-mig");
    let conn = open_readwrite(&dir).unwrap();
    // Re-running migrate is completely idempotent.
    migrate(&conn).unwrap();
    migrate(&conn).unwrap();

    // Opening a memory-backed (non-SQLite queue.db) QueueStore in the same state_dir
    // leaves `queue.db` uncreated while `locaility.db` scorecards work independently
    // (same decoupling holds when `QueueBackendKind::Valkey` is configured).
    let q_cfg = QueueStoreConfig {
        persist_queued_prompts: false,
        backend: QueueBackendKind::Memory,
        ..QueueStoreConfig::default()
    };
    let q_store = QueueStore::open(&q_cfg, &dir).unwrap();
    assert_eq!(q_store.backend_name(), "memory");
    assert!(!dir.join("queue.db").exists());

    let key = ScorecardKey::new("local", "fp_test01", "qwen4", Tier::Large);
    let outcome = TaskOutcome {
        key: key.clone(),
        local_passed: true,
        cloud_reviews: 0,
        escalated_to_cloud: false,
        latency_ms: Some(1200.0),
        tok_s: Some(140.0),
        measured_wh: Some(0.08),
        is_bootstrap_seed: true,
        prior_source: None,
    };
    let saved = apply_task_outcome(&conn, &outcome, &RouterConfig::default()).unwrap();
    assert!(saved.is_seeded);
    assert_eq!(saved.total_runs, 1);
    assert!((saved.alpha - 3.5).abs() < 1e-6);
    assert!((saved.beta - 2.5).abs() < 1e-6);

    let ro = open_readonly(&dir).unwrap().expect("db exists");
    let loaded = get_scorecard(&ro, &key).unwrap().expect("card exists");
    assert_eq!(loaded.total_runs, 1);
    assert!((loaded.ewma_tok_s - 140.0).abs() < 1e-6);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn weak_prior_overridden_within_eight_local_runs() {
    let conn = Connection::open_in_memory().unwrap();
    migrate(&conn).unwrap();
    let rcfg = RouterConfig::default();

    let key = ScorecardKey::new("local", "fp_a", "overhyped-32b", Tier::Large);
    let prior = ModelScorecard::weak_prior_from_score(
        key.clone(),
        0.90,
        rcfg.prior_strength,
        "leaderboard",
        "2026-12-30T00:00:00Z",
    );
    assert!((prior.alpha + prior.beta - 5.0).abs() < 1e-9);
    assert!(prior.posterior_mean() > 0.85);
    assert!(seed_prior_if_absent(&conn, &prior).unwrap());
    // Second seed is a no-op so existing posteriors are never wiped.
    assert!(!seed_prior_if_absent(&conn, &prior).unwrap());

    // Record 7 local escalation failures on this hardware.
    for _ in 0..7 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: key.clone(),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(9000.0),
                tok_s: Some(18.0),
                measured_wh: Some(0.45),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &rcfg,
        )
        .unwrap();
    }
    let after = get_scorecard(&conn, &key).unwrap().unwrap();
    assert_eq!(after.total_runs, 7);
    assert_eq!(after.escalations, 7);
    // 4.5 / (4.5 + 7.5) = 0.375 < 0.40: weak leaderboard bias completely overridden.
    assert!(
        after.posterior_mean() < 0.40,
        "expected mean < 0.40, got {}",
        after.posterior_mean()
    );
}

#[test]
fn proportional_decay_caps_effective_sample_size_and_adapts_to_drift() {
    let conn = Connection::open_in_memory().unwrap();
    migrate(&conn).unwrap();
    let rcfg = RouterConfig {
        max_effective_samples: 100.0,
        ..RouterConfig::default()
    };
    let key = ScorecardKey::new("local", "fp_decay", "steady-coder", Tier::Large);

    for _ in 0..250 {
        let c = apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: key.clone(),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(800.0),
                tok_s: Some(90.0),
                measured_wh: Some(0.05),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &rcfg,
        )
        .unwrap();
        assert!(
            c.effective_samples() <= 100.0 + 1e-6,
            "effective samples exceeded 100: {}",
            c.effective_samples()
        );
    }
    let peak = get_scorecard(&conn, &key).unwrap().unwrap();
    assert!(peak.posterior_mean() > 0.98);

    // Simulate quantization/workload regression: 80 consecutive failures must pull
    // the capped posterior well below 0.50 (impossible without non-stationarity decay).
    for _ in 0..80 {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: key.clone(),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(3000.0),
                tok_s: Some(25.0),
                measured_wh: Some(0.20),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &rcfg,
        )
        .unwrap();
    }
    let adapted = get_scorecard(&conn, &key).unwrap().unwrap();
    assert!(adapted.effective_samples() <= 100.0 + 1e-6);
    assert!(
        adapted.posterior_mean() < 0.50,
        "decayed posterior should adapt below 0.50, got {}",
        adapted.posterior_mean()
    );
}

#[test]
fn detects_stale_hardware_and_invalid_posteriors_and_preserves_coordinator_escalations() {
    let conn = Connection::open_in_memory().unwrap();
    migrate(&conn).unwrap();
    let rcfg = RouterConfig::default();

    let hw1 = HardwareInfo {
        profile: "llamacpp-single".into(),
        ram_total_bytes: 64 * GIB,
        gpus: vec![GpuInfo {
            vendor: "nvidia".into(),
            index: 0,
            name: "RTX 4090".into(),
            vram_total_mib: 24564,
            vram_free_mib: 24000,
            unified: Some(false),
        }],
        ..HardwareInfo::default()
    };
    let mut hw2 = hw1.clone();
    hw2.gpus[0].name = "RTX 3060".into();
    hw2.gpus[0].vram_total_mib = 12288;

    let fp_old = compute_hardware_fingerprint("llamacpp", Some(&hw1), &[]);
    let fp_new = compute_hardware_fingerprint("llamacpp", Some(&hw2), &[]);
    let fp_vllm = compute_hardware_fingerprint("vllm", Some(&hw1), &[]);
    assert_ne!(fp_old, fp_new);
    assert_ne!(fp_old, fp_vllm);

    let _ = apply_task_outcome(
        &conn,
        &TaskOutcome {
            key: ScorecardKey::new("local", &fp_old, "qwen4", Tier::Large),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(500.0),
            tok_s: Some(120.0),
            measured_wh: None,
            is_bootstrap_seed: true,
            prior_source: None,
        },
        &rcfg,
    )
    .unwrap();

    // Querying under `fp_new` must surface StaleHardware.
    let mut fps = BTreeMap::new();
    fps.insert("local".to_string(), fp_new.clone());
    let pairs = vec![("local".to_string(), "qwen4".to_string())];
    assert_eq!(
        load_for_feasible(&conn, &fps, Tier::Large, &pairs),
        Err(LoadScorecardsError::StaleHardware)
    );

    // Inject corrupt alpha <= 0.0 under `fp_new` and verify InvalidPosterior is caught.
    conn.execute(
        "INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, updated_at)
         VALUES ('local', ?1, 'qwen4', 'large', -1.0, 2.0, '2026-12-30T00:00:00Z')",
        params![fp_new],
    )
    .unwrap();
    assert!(matches!(
        load_for_feasible(&conn, &fps, Tier::Large, &pairs),
        Err(LoadScorecardsError::InvalidPosterior(_))
    ));

    // Verify retroactive escalation and coordinator authority on remote worker sync.
    let w_key = ScorecardKey::new("worker-a", "fp_worker", "coder-7b", Tier::Medium);
    apply_task_outcome(
        &conn,
        &TaskOutcome {
            key: w_key.clone(),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(900.0),
            tok_s: Some(75.0),
            measured_wh: Some(0.03),
            is_bootstrap_seed: false,
            prior_source: None,
        },
        &rcfg,
    )
    .unwrap();
    assert!(record_retroactive_cloud_feedback(&conn, &w_key, 2, true, &rcfg).unwrap());
    let after_esc = get_scorecard(&conn, &w_key).unwrap().unwrap();
    assert_eq!(after_esc.escalations, 1);
    assert!(after_esc.ewma_cloud_reviews > 0.0);

    // Worker sync updates tok_s/Wh without wiping coordinator-recorded escalations.
    let summaries = vec![TierScorecardSummary {
        task_tier: Tier::Medium,
        model_id: "coder-7b".into(),
        alpha: 8.5,
        beta: 2.5,
        mean_p_success: 0.773,
        ewma_latency_ms: 620.0,
        ewma_tok_s: 96.0,
        ewma_wh: 0.025,
        ewma_cloud_reviews: 0.0,
        total_runs: 6,
        is_seeded: true,
    }];
    assert_eq!(
        merge_remote_worker_summaries(&conn, "worker-a", "fp_worker", &summaries).unwrap(),
        1
    );
    let merged = get_scorecard(&conn, &w_key).unwrap().unwrap();
    assert_eq!(merged.escalations, 1);
    assert!(merged.ewma_cloud_reviews > 0.0);
    assert!((merged.ewma_tok_s - 96.0).abs() < 1e-6);

    let top = top_summaries_for_node(&conn, "worker-a", "fp_worker", 3).unwrap();
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].model_id, "coder-7b");

    // Slot-only fingerprint helper stays deterministic.
    let s1 = SlotSnapshot {
        name: "gpu0".into(),
        memory_gib: 24.0,
        device: "gpu".into(),
        ..SlotSnapshot::default()
    };
    assert_eq!(
        compute_hardware_fingerprint("static", None, &[&s1]),
        compute_hardware_fingerprint("static", None, &[&s1])
    );
}

#[test]
fn non_finite_and_negative_telemetry_never_corrupt_stored_ewma_and_weak_prior_clamps() {
    let conn = Connection::open_in_memory().unwrap();
    migrate(&conn).unwrap();
    let rcfg = RouterConfig::default();
    let key = ScorecardKey::new("local", "fp_guards", "guard-model", Tier::Large);

    // Seed a valid card so EWMA updates have a well-formed baseline.
    apply_task_outcome(
        &conn,
        &TaskOutcome {
            key: key.clone(),
            local_passed: true,
            cloud_reviews: 0,
            escalated_to_cloud: false,
            latency_ms: Some(1_000.0),
            tok_s: Some(100.0),
            measured_wh: Some(0.10),
            is_bootstrap_seed: true,
            prior_source: None,
        },
        &rcfg,
    )
    .unwrap();
    let before = get_scorecard(&conn, &key).unwrap().unwrap();
    assert!(before.is_valid());

    // NaN, +INFINITY, and negative observations must be ignored by both write paths.
    let poison = [f64::NAN, f64::INFINITY, -50.0];
    for bad in poison {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: key.clone(),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(bad),
                tok_s: Some(bad),
                measured_wh: Some(bad),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &rcfg,
        )
        .unwrap();
        record_retry_telemetry(&conn, &key, Some(bad), Some(bad), Some(bad), &rcfg).unwrap();
        let card = get_scorecard(&conn, &key).unwrap().unwrap();
        assert!(
            card.is_valid(),
            "stored card corrupted by poison {bad}: {card:?}"
        );
        assert!(card.ewma_latency_ms.is_finite() && card.ewma_latency_ms >= 0.0);
        assert!(card.ewma_tok_s.is_finite() && card.ewma_tok_s >= 0.0);
        assert!(card.ewma_wh.is_finite() && card.ewma_wh >= 0.0);
        // EWMA fields must be unchanged because every observation was rejected.
        assert!((card.ewma_latency_ms - before.ewma_latency_ms).abs() < 1e-9);
        assert!((card.ewma_tok_s - before.ewma_tok_s).abs() < 1e-9);
        assert!((card.ewma_wh - before.ewma_wh).abs() < 1e-9);
    }

    // weak_prior_from_score clamps external scores into [0.10, 0.90].
    let low = ModelScorecard::weak_prior_from_score(
        key.clone(),
        0.0,
        rcfg.prior_strength,
        "leaderboard",
        "2026-12-30T00:00:00Z",
    );
    assert!(
        (low.alpha / (low.alpha + low.beta) - 0.10).abs() < 1e-9,
        "score 0.0 must clamp to 0.10, got mean {}",
        low.posterior_mean()
    );
    let high = ModelScorecard::weak_prior_from_score(
        key.clone(),
        1.0,
        rcfg.prior_strength,
        "leaderboard",
        "2026-12-30T00:00:00Z",
    );
    assert!(
        (high.alpha / (high.alpha + high.beta) - 0.90).abs() < 1e-9,
        "score 1.0 must clamp to 0.90, got mean {}",
        high.posterior_mean()
    );
    // Non-finite scores degrade to the neutral 0.50 prior instead of poisoning alpha/beta.
    let nan_prior = ModelScorecard::weak_prior_from_score(
        key,
        f64::NAN,
        rcfg.prior_strength,
        "leaderboard",
        "2026-12-30T00:00:00Z",
    );
    assert!((nan_prior.posterior_mean() - 0.50).abs() < 1e-9);
    assert!(nan_prior.alpha.is_finite() && nan_prior.beta.is_finite());
}

#[test]
fn passive_media_usage_records_facet_scorecards_only_and_honors_custom_tag() {
    use crate::kit::test_env::unique_temp_dir;
    use crate::scorecard::facet_store::list_for_node_fingerprint as list_facets;
    use crate::scorecard::fingerprint::{compute_arm_fingerprint, local_hardware_fingerprint};
    use crate::scorecard::store::list_for_node_fingerprint as list_base;
    use crate::usage::UsageRecord;

    let dir = unique_temp_dir("locaility-passive-media-feedback");
    let cfg_json = serde_json::json!({
        "runtime": "llamacpp",
        "slots": [{"name": "local-cpu", "device": "cpu", "memory_gib": 16.0}],
        "models": {
            "piper-lessac": {
                "runtime": "piper",
                "tier": "small",
                "memory_gib": 0.5,
                "modalities": ["audio_out"],
                "facets": ["audio/speech/tts"]
            },
            "qwen3-4b": {
                "tier": "small",
                "memory_gib": 3.5
            }
        }
    });
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&cfg_json).unwrap(),
    )
    .unwrap();
    let cfg = crate::config::Config::from_value(&cfg_json).unwrap();
    let base_fp = local_hardware_fingerprint(&cfg, &[]);
    let piper_arm_fp = compute_arm_fingerprint(
        &base_fp,
        crate::config::ExecutionMode::Cpu,
        "piper",
        "llamacpp",
    );

    let conn = crate::scorecard::store::open_readwrite(&dir).unwrap();
    let tts_rec = UsageRecord {
        model: Some("piper-lessac".into()),
        slot: Some("local-cpu".into()),
        endpoint: Some("/v1/audio/speech".into()),
        status: Some(200),
        outcome: Some("ok".into()),
        completion_tokens: Some(26),
        latency_ms: Some(500),
        ..UsageRecord::default()
    };
    crate::scorecard::feedback::on_local_usage_recorded(&conn, &dir, &tts_rec);

    let base_rows = list_base(&conn, "local", &piper_arm_fp).unwrap();
    assert!(
        base_rows.is_empty(),
        "dedicated media runtime must not write base model_scorecards: {base_rows:?}"
    );
    let facet_rows = list_facets(&conn, "local", &piper_arm_fp).unwrap();
    assert!(
        facet_rows.iter().any(|r| {
            r.key.model_id == "piper-lessac"
                && r.key.facet == "audio/speech/tts"
                && r.total_runs == 1
                && r.alpha > r.beta
                && r.ewma_tok_s > 0.0
        }),
        "passive /v1/audio/speech must record passing audio/speech/tts facet scorecard: {facet_rows:?}"
    );

    // Caller-provided `tag` must take precedence over the default endpoint facet.
    let custom_rec = UsageRecord {
        model: Some("piper-lessac".into()),
        slot: Some("local-cpu".into()),
        endpoint: Some("/v1/audio/speech".into()),
        tag: Some("audio/speech/postprocess".into()),
        status: Some(200),
        outcome: Some("ok".into()),
        completion_tokens: Some(12),
        latency_ms: Some(400),
        ..UsageRecord::default()
    };
    crate::scorecard::feedback::on_local_usage_recorded(&conn, &dir, &custom_rec);
    let facet_after = list_facets(&conn, "local", &piper_arm_fp).unwrap();
    assert!(
        facet_after
            .iter()
            .any(|r| r.key.facet == "audio/speech/postprocess" && r.total_runs == 1),
        "explicit caller tag must override endpoint default facet: {facet_after:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn worker_health_facet_summaries_round_trip_additively_and_preserve_coordinator_escalations() {
    use crate::scorecard::parse_health_report;
    use crate::scorecard::facet_store::{
        get_facet_scorecard, merge_remote_worker_facet_summaries, record_facet_lineage_outcome,
        record_retroactive_facet_escalation, FacetScorecardKey,
    };
    use crate::scorecard::FacetScorecardSummary;

    // 1. Legacy worker `/health` JSON without `facet_scorecard_summaries` parses cleanly.
    let legacy = parse_health_report(&serde_json::json!({
        "status": "ok",
        "version": "0.33.0",
        "hardware_fingerprint": "fp_worker1"
    }));
    assert!(legacy.facet_scorecard_summaries.is_empty());

    // 2. New worker `/health` JSON parses valid facet summaries and drops NaN/control-char entries.
    let modern = parse_health_report(&serde_json::json!({
        "status": "ok",
        "version": "0.34.1",
        "hardware_fingerprint": "fp_worker1",
        "facet_scorecard_summaries": [
            {
                "facet": "audio/speech/tts",
                "task_tier": "small",
                "model_id": "piper-lessac",
                "alpha": 5.5,
                "beta": 2.5,
                "mean_p_success": 0.688,
                "ewma_latency_ms": 540.0,
                "ewma_tok_s": 81.2,
                "ewma_wh": 0.008,
                "total_runs": 3
            },
            {
                "facet": "not-a-valid-facet///",
                "task_tier": "small",
                "model_id": "bad",
                "alpha": -1.0,
                "beta": 2.0,
                "mean_p_success": 0.5
            }
        ]
    }));
    assert_eq!(modern.facet_scorecard_summaries.len(), 1);
    assert_eq!(
        modern.facet_scorecard_summaries[0].facet,
        "audio/speech/tts"
    );

    // 3. Coordinator merge keeps coordinator-recorded escalations authoritative.
    let conn = Connection::open_in_memory().unwrap();
    let rcfg = RouterConfig::default();
    record_facet_lineage_outcome(
        &conn,
        "worker-a",
        "fp_worker1",
        "piper-lessac",
        Some("audio/speech/tts"),
        Tier::Small,
        true,
        false,
        Some(600.0),
        Some(70.0),
        Some(0.01),
        &rcfg,
    )
    .unwrap();
    record_retroactive_facet_escalation(
        &conn,
        "worker-a",
        "fp_worker1",
        "piper-lessac",
        Some("audio/speech/tts"),
        Tier::Small,
        true,
        &rcfg,
    )
    .unwrap();

    let incoming = vec![FacetScorecardSummary {
        facet: "audio/speech/tts".into(),
        task_tier: Tier::Small,
        model_id: "piper-lessac".into(),
        alpha: 8.5,
        beta: 2.5,
        mean_p_success: 0.773,
        ewma_latency_ms: 510.0,
        ewma_tok_s: 84.0,
        ewma_wh: 0.007,
        total_runs: 6,
    }];
    let merged =
        merge_remote_worker_facet_summaries(&conn, "worker-a", "fp_worker1", &incoming).unwrap();
    assert_eq!(merged, 1);
    let saved = get_facet_scorecard(
        &conn,
        &FacetScorecardKey::new(
            "worker-a",
            "fp_worker1",
            "piper-lessac",
            "audio/speech/tts",
            Tier::Small,
        ),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        saved.escalations, 1,
        "coordinator escalations must not be wiped"
    );
    assert_eq!(saved.total_runs, 6);
    assert!((saved.ewma_tok_s - 84.0).abs() < 1e-6);
}

#[test]
fn merge_remote_worker_facet_summaries_sets_initial_last_used_at_and_preserves_existing() {
    use crate::scorecard::facet_store::{
        get_facet_scorecard, merge_remote_worker_facet_summaries, FacetScorecardKey,
    };
    use crate::scorecard::FacetScorecardSummary;

    let conn = Connection::open_in_memory().unwrap();
    let incoming = vec![
        FacetScorecardSummary {
            facet: "audio/speech/stt".into(),
            task_tier: Tier::Small,
            model_id: "whisper-turbo".into(),
            alpha: 6.5,
            beta: 2.5,
            mean_p_success: 0.722,
            ewma_latency_ms: 4200.0,
            ewma_tok_s: 12.0,
            ewma_wh: 0.04,
            total_runs: 4,
        },
        FacetScorecardSummary {
            facet: "audio/speech/tts".into(),
            task_tier: Tier::Small,
            model_id: "piper-seed".into(),
            alpha: 2.5,
            beta: 2.5,
            mean_p_success: 0.5,
            ewma_latency_ms: 0.0,
            ewma_tok_s: 0.0,
            ewma_wh: 0.0,
            total_runs: 0,
        },
    ];
    let merged =
        merge_remote_worker_facet_summaries(&conn, "worker-a", "fp_w1", &incoming).unwrap();
    assert_eq!(merged, 2);

    let stt_key = FacetScorecardKey::new(
        "worker-a",
        "fp_w1",
        "whisper-turbo",
        "audio/speech/stt",
        Tier::Small,
    );
    let stt = get_facet_scorecard(&conn, &stt_key).unwrap().unwrap();
    assert!(
        stt.last_used_at.as_deref().is_some_and(|s| !s.is_empty()),
        "initial remote facet summary insert with total_runs > 0 must populate last_used_at, got None"
    );

    let seed_key = FacetScorecardKey::new(
        "worker-a",
        "fp_w1",
        "piper-seed",
        "audio/speech/tts",
        Tier::Small,
    );
    let seed = get_facet_scorecard(&conn, &seed_key).unwrap().unwrap();
    assert_eq!(
        seed.last_used_at, None,
        "zero-run remote summary must leave last_used_at as None"
    );

    conn.execute(
        "UPDATE facet_scorecards SET last_used_at = '2026-12-30T12:00:00Z'
         WHERE node_id = 'worker-a' AND model_id = 'whisper-turbo'",
        [],
    )
    .unwrap();
    merge_remote_worker_facet_summaries(
        &conn,
        "worker-a",
        "fp_w1",
        &[FacetScorecardSummary {
            total_runs: 5,
            ..incoming[0].clone()
        }],
    )
    .unwrap();
    let stt_after = get_facet_scorecard(&conn, &stt_key).unwrap().unwrap();
    assert_eq!(
        stt_after.last_used_at.as_deref(),
        Some("2026-12-30T12:00:00Z"),
        "subsequent remote summary merge must preserve existing coordinator last_used_at"
    );
}
