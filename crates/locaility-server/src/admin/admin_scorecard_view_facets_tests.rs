// crates/locaility-server/src/admin/admin_scorecard_view_facets_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for multi-node arm-suffixed coalescing, worker `/health`
//! heartbeat synthesis, SQL wildcard safety, and unprobed remote fallback in `view_facets`.

use super::*;
use crate::node_health::{parse_health_report, NodeHealth};
use crate::scorecard::facet_store::record_facet_lineage_outcome;
use crate::selector::Tier;

#[test]
fn view_facets_coalesces_arm_suffixed_rows_preserves_wh_and_separates_distinct_modes() {
    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "slots": [
            {"name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 24.0},
            {"name": "worker-cpu", "node": "worker-3900x", "device": "cpu", "memory_gib": 26.0}
        ],
        "models": {
            "piper-lessac": {
                "runtime": "piper",
                "tier": "small",
                "memory_gib": 0.5,
                "modalities": ["audio_out", "text"],
                "facets": ["audio/speech/tts"]
            },
            "qwen3-4b": {
                "tier": "small",
                "memory_gib": 3.5,
                "facets": ["code/systems/rust"]
            }
        }
    }))
    .unwrap();

    let conn = Connection::open_in_memory().unwrap();
    for _ in 0..9 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            "fp_l",
            "piper-lessac",
            Some("audio/speech/tts"),
            Tier::Small,
            true,
            false,
            Some(600.0),
            Some(160.0),
            Some(0.0),
            &cfg.router,
        )
        .unwrap();
    }
    record_facet_lineage_outcome(
        &conn,
        "local",
        "fp_l:cpu:piper",
        "piper-lessac",
        Some("audio/speech/tts"),
        Tier::Small,
        true,
        false,
        Some(240.0),
        Some(260.0),
        Some(0.01686),
        &cfg.router,
    )
    .unwrap();

    for _ in 0..4 {
        record_facet_lineage_outcome(
            &conn,
            "worker-3900x",
            "fp_w:cpu:piper",
            "piper-lessac",
            Some("audio/speech/tts"),
            Tier::Small,
            true,
            false,
            Some(1300.0),
            Some(12.0),
            Some(0.024),
            &cfg.router,
        )
        .unwrap();
    }

    for _ in 0..3 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            "fp_l",
            "qwen3-4b",
            Some("code/systems/rust"),
            Tier::Small,
            true,
            false,
            Some(320.0),
            Some(145.0),
            Some(0.05),
            &cfg.router,
        )
        .unwrap();
        record_facet_lineage_outcome(
            &conn,
            "local",
            "fp_l:cpu",
            "qwen3-4b",
            Some("code/systems/rust"),
            Tier::Small,
            true,
            false,
            Some(1100.0),
            Some(28.0),
            Some(0.08),
            &cfg.router,
        )
        .unwrap();
    }

    let fps = BTreeMap::from([
        ("local".to_string(), "fp_l".to_string()),
        ("worker-3900x".to_string(), "fp_w".to_string()),
    ]);
    let (rows, leaders) =
        build_facet_leaderboard_slice_with_remote(Some(&conn), &cfg, &fps, &BTreeMap::new());

    let local_tts: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            r["node_id"] == "local"
                && r["model_id"] == "piper-lessac"
                && r["facet"] == "audio/speech/tts"
        })
        .collect();
    assert_eq!(
        local_tts.len(),
        1,
        "bare fp_l and fp_l:cpu:piper must coalesce into one cpu/piper row: {local_tts:?}"
    );
    assert_eq!(local_tts[0]["total_runs"], json!(10));
    assert_eq!(local_tts[0]["execution_mode"], json!("cpu"));
    assert_eq!(local_tts[0]["runtime"], json!("piper"));
    assert_eq!(local_tts[0]["ewma_wh"], json!(0.0169));

    let worker_tts: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            r["node_id"] == "worker-3900x"
                && r["model_id"] == "piper-lessac"
                && r["facet"] == "audio/speech/tts"
        })
        .collect();
    assert_eq!(worker_tts.len(), 1);
    assert_eq!(worker_tts[0]["total_runs"], json!(4));

    let qwen_rust: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            r["node_id"] == "local"
                && r["model_id"] == "qwen3-4b"
                && r["facet"] == "code/systems/rust"
        })
        .collect();
    assert_eq!(
        qwen_rust.len(),
        2,
        "distinct gpu vs cpu arms must remain separate rows: {qwen_rust:?}"
    );

    let tts_leader = leaders
        .iter()
        .find(|l| l["facet"] == "audio/speech/tts")
        .expect("audio/speech/tts leader present");
    assert_eq!(tts_leader["nodes"], json!(["local", "worker-3900x"]));
    assert_eq!(tts_leader["runtime"], json!("piper"));
    assert_eq!(tts_leader["ewma_wh"], json!(0.0169));
}

#[test]
fn view_facets_synthesizes_worker_heartbeat_rows_and_resolves_worker_only_model_specs() {
    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "nodes": {
            "worker-3900x": {
                "url": "http://127.0.0.1:18770",
                "allow_plaintext": true,
                "models": ["sd15-worker-only"]
            }
        },
        "slots": [
            {"name": "worker-gpu", "node": "worker-3900x", "device": "gpu", "memory_gib": 8.0}
        ],
        "models": {}
    }))
    .unwrap();

    let health = NodeHealth::new();
    let report = parse_health_report(&json!({
        "version": "0.40.0",
        "hardware_fingerprint": "fp_ea280a3be3225214",
        "facet_scorecard_summaries": [{
            "facet": "art-2d/raster/illustration",
            "task_tier": "medium",
            "model_id": "sd15-worker-only",
            "alpha": 5.5,
            "beta": 2.5,
            "mean_p_success": 0.6875,
            "ewma_latency_ms": 4253.41239,
            "ewma_tok_s": 15.01234,
            "ewma_wh": 0.08234,
            "total_runs": 4
        }]
    }));
    health.record_probe_report("worker-3900x", &report);
    let (cached_fp, cached_facets) = health.facet_scorecards_for("worker-3900x");
    assert_eq!(cached_fp.as_deref(), Some("fp_ea280a3be3225214"));
    assert_eq!(cached_facets.len(), 1);

    let conn = Connection::open_in_memory().unwrap();
    let fps = BTreeMap::from([
        ("local".to_string(), "fp_l".to_string()),
        (
            "worker-3900x".to_string(),
            "fp_ea280a3be3225214".to_string(),
        ),
    ]);
    let remote_map = BTreeMap::from([("worker-3900x".to_string(), cached_facets)]);
    let (rows, leaders) =
        build_facet_leaderboard_slice_with_remote(Some(&conn), &cfg, &fps, &remote_map);

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["node_id"], json!("worker-3900x"));
    assert_eq!(rows[0]["model_id"], json!("sd15-worker-only"));
    assert_eq!(rows[0]["prior_source"], json!("worker_heartbeat"));
    assert_eq!(rows[0]["runtime"], json!("sdcpp"));
    assert_eq!(rows[0]["execution_mode"], json!("gpu"));
    assert_eq!(rows[0]["ewma_latency_ms"], json!(4253.4124));
    assert_eq!(rows[0]["ewma_wh"], json!(0.0823));

    assert_eq!(leaders.len(), 1);
    assert_eq!(leaders[0]["leader_model"], json!("sd15-worker-only"));
    assert_eq!(leaders[0]["prior_source"], json!("worker_heartbeat"));
    assert_eq!(leaders[0]["source"], json!("worker_heartbeat"));
    assert_eq!(
        leaders[0]["leader_modalities"],
        json!(["image_out", "text"])
    );
}

#[test]
fn list_for_node_base_fingerprint_treats_sql_like_wildcards_literally() {
    let cfg = Config::default();
    let conn = Connection::open_in_memory().unwrap();
    for fp in ["fp_aaaa", "fp_aaaa:cpu", "fpXaaaa:cpu", "fp_bbbb:gpu"] {
        record_facet_lineage_outcome(
            &conn,
            "local",
            fp,
            "qwen3-4b",
            Some("code/systems/rust"),
            Tier::Small,
            true,
            false,
            Some(200.0),
            Some(100.0),
            Some(0.02),
            &cfg.router,
        )
        .unwrap();
    }
    assert!(
        list_for_node_base_fingerprint(&conn, "local", "fp____")
            .unwrap()
            .is_empty(),
        "underscore in base_fingerprint must not act as SQL LIKE single-char wildcard"
    );
    assert!(
        list_for_node_base_fingerprint(&conn, "local", "fp%")
            .unwrap()
            .is_empty(),
        "percent in base_fingerprint must not act as SQL LIKE prefix wildcard"
    );
    let exact = list_for_node_base_fingerprint(&conn, "local", "fp_aaaa").unwrap();
    assert!(
        exact.iter().all(|c| c.key.hardware_fingerprint == "fp_aaaa"
            || c.key.hardware_fingerprint == "fp_aaaa:cpu")
            && exact.len() == 6,
        "expected only fp_aaaa and fp_aaaa:cpu (3 lineage rows each), got: {exact:?}"
    );
}

#[test]
fn view_facets_unconfigured_worker_media_lineage_consistent_runtime_no_sd_overmatch_and_remote_slot_fp_fallback(
) {
    let cfg = Config::from_value(&json!({
        "runtime": "llamacpp",
        "nodes": {
            "worker-3900x": {
                "url": "http://127.0.0.1:18770",
                "allow_plaintext": true
            },
            "worker-unprobed": {
                "url": "http://127.0.0.1:18771",
                "allow_plaintext": true
            }
        },
        "slots": [
            {"name": "w-gpu", "node": "worker-3900x", "device": "gpu", "memory_gib": 8.0}
        ],
        "models": {}
    }))
    .unwrap();

    let conn = Connection::open_in_memory().unwrap();
    record_facet_lineage_outcome(
        &conn,
        "worker-3900x",
        "fp_slots_w",
        "lessac-en",
        Some("audio/speech/tts"),
        Tier::Small,
        true,
        false,
        Some(310.0),
        Some(190.0),
        Some(0.015),
        &cfg.router,
    )
    .unwrap();
    record_facet_lineage_outcome(
        &conn,
        "worker-3900x",
        "fp_hw_w:cpu",
        "sdk-coder-7b",
        Some("code/systems/rust"),
        Tier::Large,
        true,
        false,
        Some(950.0),
        Some(22.0),
        Some(0.09),
        &cfg.router,
    )
    .unwrap();
    record_facet_lineage_outcome(
        &conn,
        "worker-unprobed",
        "fp_unprobed",
        "flux1-schnell-q4",
        Some("art-2d/raster/illustration"),
        Tier::Medium,
        true,
        false,
        Some(2100.0),
        Some(45.0),
        Some(0.14),
        &cfg.router,
    )
    .unwrap();

    let fps = BTreeMap::from([
        ("local".to_string(), "fp_l".to_string()),
        ("worker-3900x".to_string(), "fp_hw_w".to_string()),
    ]);
    let (rows, _) =
        build_facet_leaderboard_slice_with_remote(Some(&conn), &cfg, &fps, &BTreeMap::new());

    let lessac_rows: Vec<&Value> = rows
        .iter()
        .filter(|r| r["node_id"] == "worker-3900x" && r["model_id"] == "lessac-en")
        .collect();
    assert_eq!(
        lessac_rows.len(),
        3,
        "coordinator-proxied remote slot fingerprint rows must be loaded: {lessac_rows:?}"
    );
    for lr in &lessac_rows {
        assert_eq!(
            lr["runtime"],
            json!("piper"),
            "ancestor roll-ups must share inferred piper runtime with leaf: {lr}"
        );
        assert_eq!(
            lr["execution_mode"],
            json!("cpu"),
            "ancestor roll-ups must share cpu mode with leaf: {lr}"
        );
    }

    let sdk_rust = rows
        .iter()
        .find(|r| {
            r["node_id"] == "worker-3900x"
                && r["model_id"] == "sdk-coder-7b"
                && r["facet"] == "code/systems/rust"
        })
        .expect("sdk-coder-7b row present");
    assert_eq!(sdk_rust["runtime"], json!("llamacpp"));
    assert_eq!(sdk_rust["execution_mode"], json!("cpu"));

    let flux = rows
        .iter()
        .find(|r| {
            r["node_id"] == "worker-unprobed"
                && r["model_id"] == "flux1-schnell-q4"
                && r["facet"] == "art-2d/raster/illustration"
        })
        .expect("unprobed remote node SQLite row present");
    assert_eq!(flux["runtime"], json!("sdcpp"));
}
