// crates/locaility-domain/src/harness/recommend_tests.rs
//! Unit tests for hardware-paired multi-axis harness recommendations,
//! Complementary Pair `auto` onboarding, open-source filtering, graveyard
//! warnings in side-by-side comparisons, and walk-away portability scoring.

use super::*;
use crate::harness::load_harnesses;
use serde_json::json;

#[test]
fn cpu_and_7b_profiles_boost_edit_diff_while_24gib_unattended_hooks_select_tool_loop() {
    let dir = std::env::temp_dir().join("locaility-recommend-hw");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let cpu_cfg = json!({
        "profile": "cpu",
        "slots": [{"name": "local-cpu", "device": "cpu", "memory_gib": 16.0}],
        "models": {"qwen3-7b": {"params_b": 7.0, "memory_gib": 5.5}}
    });
    let cpu_rep = recommend_harness(
        &dir,
        &cpu_cfg,
        &RecommendReq {
            profile_hint: Some("cpu".to_string()),
            model_hint: Some("qwen3-7b".to_string()),
            max_vram_gib: Some(0.0),
            ..RecommendReq::default()
        },
    );
    let cpu_pick = cpu_rep.recommendation.expect("cpu recommendation");
    assert!(
        matches!(cpu_pick.id.as_str(), "cecli" | "aider" | "oh-my-pi"),
        "expected edit-diff/hash-anchored harness on CPU/7B, got {}",
        cpu_pick.id
    );

    let gpu_cfg = json!({
        "profile": "llamacpp-single",
        "slots": [{"name": "slot1", "device": "gpu", "memory_gib": 24.0}],
        "models": {"qwen3-coder-30b": {"params_b": 30.0, "memory_gib": 18.5}}
    });
    let gpu_rep = recommend_harness(
        &dir,
        &gpu_cfg,
        &RecommendReq {
            need: Some("unattended headless coding agent".to_string()),
            min_autonomy: Some(AutonomyTier::Headless),
            require_full_hooks: true,
            max_vram_gib: Some(24.0),
            open_source_only: true,
            ..RecommendReq::default()
        },
    );
    let gpu_pick = gpu_rep
        .recommendation
        .expect("gpu unattended recommendation");
    assert!(
        matches!(
            gpu_pick.id.as_str(),
            "opencode" | "codewhale" | "oh-my-pi" | "kilocode"
        ),
        "expected headless full-hook OSS harness on 24 GiB GPU, got {}",
        gpu_pick.id
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_source_only_filters_out_source_available_crush_and_proprietary_claude_code() {
    let dir = std::env::temp_dir().join("locaility-recommend-oss");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let rep = recommend_harness(
        &dir,
        &json!({}),
        &RecommendReq {
            open_source_only: true,
            ..RecommendReq::default()
        },
    );
    let mut all_ids: Vec<String> = rep.alternatives.iter().map(|c| c.id.clone()).collect();
    if let Some(ref top) = rep.recommendation {
        all_ids.push(top.id.clone());
    }
    assert!(!all_ids.is_empty());
    assert!(!all_ids.contains(&"crush".to_string()));
    assert!(!all_ids.contains(&"claude-code".to_string()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn complementary_auto_pair_combines_tool_loop_and_edit_diff_harnesses() {
    let dir = std::env::temp_dir().join("locaility-recommend-pair");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let rep = recommend_harness(&dir, &json!({}), &RecommendReq::default());
    let pair = rep
        .complementary_auto_pair
        .expect("expected complementary auto pair");
    assert_ne!(pair.tool_loop_id, pair.edit_diff_id);
    let entries = load_harnesses(&dir).unwrap();
    let tool_e = entries.iter().find(|e| e.id == pair.tool_loop_id).unwrap();
    let diff_e = entries.iter().find(|e| e.id == pair.edit_diff_id).unwrap();
    assert_eq!(tool_e.pairing_hints.edit_format, "tool_call");
    assert!(
        matches!(
            diff_e.pairing_hints.edit_format.as_str(),
            "edit_diff" | "hash_anchored"
        ) || diff_e.capabilities.weak_tool_call_fallback
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compare_surfaces_graveyard_warnings_for_ecc_and_roo_code_and_computes_axis_leaders() {
    let dir = std::env::temp_dir().join("locaility-compare-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let ids = vec![
        "opencode".to_string(),
        "cecli".to_string(),
        "codex".to_string(),
        "everything-claude-code".to_string(),
        "roo-code".to_string(),
    ];
    let cmp = compare_harnesses(&dir, &ids, Some("qwen3-coder"));
    assert_eq!(cmp.rows.len(), 3);
    assert_eq!(cmp.graveyard_warnings.len(), 2);
    assert!(cmp
        .graveyard_warnings
        .iter()
        .any(|g| g.id == "everything-claude-code" && g.status == "integrity_flagged"));
    assert!(cmp
        .graveyard_warnings
        .iter()
        .any(|g| g.id == "roo-code" && g.replacement_id.as_deref() == Some("kilocode")));
    assert_eq!(
        cmp.axis_leaders
            .get("strongest_sandbox")
            .map(String::as_str),
        Some("codex")
    );
    assert_eq!(
        cmp.axis_leaders
            .get("best_weak_model_diff")
            .map(String::as_str),
        Some("cecli")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn walk_away_score_ranks_open_agents_md_mcp_oss_harnesses_above_proprietary() {
    let dir = std::env::temp_dir().join("locaility-walk-away");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let entries = load_harnesses(&dir).unwrap();
    let opencode = entries.iter().find(|e| e.id == "opencode").unwrap();
    let crush = entries.iter().find(|e| e.id == "crush").unwrap();
    let claude = entries.iter().find(|e| e.id == "claude-code").unwrap();

    let s_open = walk_away_score(opencode);
    let s_crush = walk_away_score(crush);
    let s_claude = walk_away_score(claude);

    assert!(
        s_open >= 90,
        "expected opencode walk_away_score >= 90, got {s_open}"
    );
    assert!(s_open > s_crush);
    assert!(s_open > s_claude);
    assert!(s_claude <= 70);

    let _ = std::fs::remove_dir_all(&dir);
}
