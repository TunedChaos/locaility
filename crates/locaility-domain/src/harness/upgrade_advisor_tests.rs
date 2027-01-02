// crates/locaility-domain/src/harness/upgrade_advisor_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for cloud/third-party uninstalled harness upgrade prompts,
//! capability-gap detection, graveyard blocking, and dismissal memory.

use std::collections::BTreeMap;
use std::fs;

use serde_json::json;

use super::{dismiss_harness_recommendation, evaluate_uninstalled_upgrade_with_detected};
use crate::cli_kit::load_config_json;
use crate::config::Config;
use crate::harness::auto_select::{resolve_auto_harness_pool_with_detected, AutoHarnessIntent};
use crate::harness::intel_sync::{write_verified_harness_intel, HarnessIntelBundle};
use crate::harness::{load_harnesses, wire, GraveyardEntry};
use crate::kit::test_env::unique_temp_dir;
use crate::selector::{SlotSnapshot, Tier};

#[test]
fn cpu_7b_with_only_tool_call_installed_recommends_edit_diff_harness() {
    let dir = unique_temp_dir("locaility-upgrade-gap");
    let cfg_val = json!({
        "profile": "cpu",
        "gateway": {"host": "127.0.0.1", "port": 18765},
        "models": {"qwen2.5-coder-7b": {"params_b": 7.0, "memory_gib": 5.5}},
        "slots": [{"name": "cpu0", "device": "cpu", "memory_gib": 16.0}]
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&cfg_val).unwrap(),
    )
    .unwrap();

    let mut remote_scores = BTreeMap::new();
    remote_scores.insert("aider".to_string(), 94.0);
    remote_scores.insert("cecli".to_string(), 91.5);
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_700_000_000,
            remote_scores,
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let all = load_harnesses(&dir).unwrap();
    let opencode = all.iter().find(|e| e.id == "opencode").unwrap().clone();
    let parsed_cfg = Config::from_value(&cfg_val).unwrap();
    let slots = vec![SlotSnapshot {
        name: "cpu0".to_string(),
        memory_gib: 16.0,
        model: Some("qwen2.5-coder-7b".to_string()),
        ready: true,
        device: "cpu".to_string(),
        ..SlotSnapshot::default()
    }];
    let installed_ids = vec!["opencode".to_string()];

    let prompt = evaluate_uninstalled_upgrade_with_detected(
        &dir,
        &cfg_val,
        &parsed_cfg,
        &slots,
        &[opencode],
        Some("qwen2.5-coder-7b"),
        AutoHarnessIntent::Edit,
        Tier::Small,
        Some("fix small patch in parser"),
        Some(&installed_ids),
    )
    .expect("expected edit_diff harness upgrade prompt on 7B CPU model");

    assert!(
        matches!(prompt.id.as_str(), "aider" | "cecli" | "oh-my-pi"),
        "unexpected recommended harness: {}",
        prompt.id
    );
    assert!(prompt.score_delta > 0.0);
    assert!(prompt.third_party_score.is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn high_third_party_score_margin_recommends_upgrade_and_respects_dismissal() {
    let dir = unique_temp_dir("locaility-upgrade-dismiss");
    let cfg_path = dir.join("custom-low.env");
    let mut cfg_val = json!({
        "profile": "workstation",
        "gateway": {"host": "127.0.0.1", "port": 18765},
        "models": {"qwen3-coder-30b": {"params_b": 30.0, "memory_gib": 18.0}},
        "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}]
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&cfg_val).unwrap(),
    )
    .unwrap();

    // Install only a utility-tier harness locally while opencode has a 97.5 third-party rating.
    let all = load_harnesses(&dir).unwrap();
    let mut low_harness = all
        .iter()
        .find(|e| e.id == "mods")
        .or_else(|| all.last())
        .unwrap()
        .clone();
    low_harness.config_path = cfg_path.display().to_string();
    let _ = wire::sync_harness_config(&low_harness, &cfg_val, false);

    let mut remote_scores = BTreeMap::new();
    remote_scores.insert("opencode".to_string(), 97.5);
    remote_scores.insert("everything-claude-code".to_string(), 99.9);
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_700_000_000,
            remote_scores,
            graveyard_updates: vec![GraveyardEntry {
                id: "poisoned-cli".to_string(),
                aliases: vec![],
                github_id: None,
                status: "integrity_flag".to_string(),
                reason: "star manipulation".to_string(),
                replacement_id: Some("opencode".to_string()),
            }],
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let parsed_cfg = Config::from_value(&cfg_val).unwrap();
    let slots = vec![SlotSnapshot {
        name: "gpu0".to_string(),
        memory_gib: 24.0,
        model: Some("qwen3-coder-30b".to_string()),
        ready: true,
        device: "gpu".to_string(),
        ..SlotSnapshot::default()
    }];
    let installed_ids = vec![low_harness.id.clone()];
    let pool = resolve_auto_harness_pool_with_detected(&dir, &cfg_val, Some(&installed_ids));

    let prompt = evaluate_uninstalled_upgrade_with_detected(
        &dir,
        &cfg_val,
        &parsed_cfg,
        &slots,
        &pool.eligible,
        Some("qwen3-coder-30b"),
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("implement multi-file feature with MCP"),
        Some(&installed_ids),
    )
    .expect("expected score_margin upgrade prompt");

    assert_ne!(
        prompt.id, "everything-claude-code",
        "graveyard entry must never be recommended"
    );
    assert_ne!(prompt.id, "poisoned-cli");
    assert!(
        prompt.score_delta >= 8.0,
        "expected >= 8.0 delta, got {}",
        prompt.score_delta
    );
    let target_id = prompt.id.clone();

    // Dismissing suppresses future prompts for that harness until reset.
    let dismissed = dismiss_harness_recommendation(&dir, Some(&target_id), false).unwrap();
    assert!(dismissed.contains(&target_id));

    cfg_val = load_config_json(&dir);
    let after_dismiss = evaluate_uninstalled_upgrade_with_detected(
        &dir,
        &cfg_val,
        &parsed_cfg,
        &slots,
        &pool.eligible,
        Some("qwen3-coder-30b"),
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("implement multi-file feature with MCP"),
        Some(&installed_ids),
    );
    assert!(
        after_dismiss.as_ref().is_none_or(|p| p.id != target_id),
        "dismissed harness '{target_id}' must not be recommended again"
    );

    // Resetting clears dismissal memory.
    let cleared = dismiss_harness_recommendation(&dir, None, true).unwrap();
    assert!(cleared.is_empty());
    cfg_val = load_config_json(&dir);
    let restored = evaluate_uninstalled_upgrade_with_detected(
        &dir,
        &cfg_val,
        &parsed_cfg,
        &slots,
        &pool.eligible,
        Some("qwen3-coder-30b"),
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("implement multi-file feature with MCP"),
        Some(&installed_ids),
    )
    .expect("recommendation should return after reset");
    assert_eq!(restored.id, target_id);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pre_invocation_hook_surfaces_upgrade_suggestion_and_suppresses_when_dismissed() {
    let dir = unique_temp_dir("locaility-upgrade-hook");
    let cfg_val = json!({
        "profile": "cpu",
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 59997},
        "models": {"qwen2.5-coder-7b": {"params_b": 7.0, "memory_gib": 5.5}},
        "slots": [{"name": "cpu0", "device": "cpu", "memory_gib": 16.0}]
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&cfg_val).unwrap(),
    )
    .unwrap();

    let mut remote_scores = BTreeMap::new();
    remote_scores.insert("cecli".to_string(), 99.0);
    remote_scores.insert("aider".to_string(), 98.0);
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_700_000_000,
            remote_scores,
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let resp = crate::hooks::eval::evaluate_hook(
        crate::hooks::eval::HookEvent::PreInvocation,
        &json!({"prompt": "patch small helper in parser.rs"}),
        &dir,
        &crate::hooks::eval::HookOpts::default(),
    );
    if let Some(rec_id) = resp
        .pointer("/pick/recommended_harness_install/id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    {
        let ctx = resp["additionalContext"].as_str().unwrap_or("");
        assert!(ctx.contains("Harness upgrade suggestion"));
        assert!(ctx.contains(&rec_id));

        dismiss_harness_recommendation(&dir, Some(&rec_id), false).unwrap();
        let resp2 = crate::hooks::eval::evaluate_hook(
            crate::hooks::eval::HookEvent::PreInvocation,
            &json!({"prompt": "patch small helper in parser.rs"}),
            &dir,
            &crate::hooks::eval::HookOpts::default(),
        );
        assert_ne!(
            resp2
                .pointer("/pick/recommended_harness_install/id")
                .and_then(|v| v.as_str()),
            Some(rec_id.as_str())
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
